use super::*;
use tokio::runtime::Handle;

#[test]
fn lrclib_fallback() {
    for installed in [true, false] {
        assert!(LavaSrc::lrclib_fallback(&json!({}), installed));
        assert!(!LavaSrc::lrclib_fallback(
            &json!({"lyrics-sources":{"lrclib":false}}),
            installed
        ));
        assert_eq!(
            LavaSrc::lrclib_fallback(&json!({"lyricsSources":{"lrclib":"true"}}), installed),
            !installed
        );
    }
}

pub(super) fn sample() -> Track {
    Details {
        album: Some("É\u{0}😀".into()),
        artist_url: Some("https://a.com".into()),
        ..Default::default()
    }
    .track(
        "spotify",
        TrackInfo {
            title: "X".into(),
            author: "A".into(),
            identifier: "1".into(),
            length: 45,
            is_stream: false,
            uri: None,
            artwork_url: None,
            isrc: Some("US-123".into()),
        },
    )
    .expect("track")
}

#[test]
fn legacy_and_extended() {
    let mut t = sample();
    t.position = 98765;
    let v = plugin_info(&t).expect("extension");
    assert_eq!(v["albumName"], "É\u{0}😀");
    assert_eq!(v["isLocal"], false);
    for n in 1..t.source_data.len() {
        assert!(Details::read(&t.source_data[..n]).is_err());
    }
    for name in [
        "spotify",
        "applemusic",
        "deezer",
        "tidal",
        "jiosaavn",
        "qobuz",
        "yandexmusic",
        "vkmusic",
        "youtube",
    ] {
        t.source_name = name.into();
        for data in [vec![], vec![0; 6]] {
            t.source_data = data;
            let s = t.encode().expect("encoding");
            let decoded = extra::decode(Track::decode(&s).expect("track"), &s).expect("decoding");
            assert_eq!(decoded, t);
        }
    }
}

async fn setup(cfg: Value) -> (Arc<Sources>, LavaSrc) {
    let roots = crate::tls_roots().expect("TLS");
    let s = Sources::new(
        Client::new(roots.clone(), http::Config::default()),
        crate::Config {
            http: false,
            ..Default::default()
        },
    )
    .expect("sources");
    install(s, &cfg, roots, http::Config::default(), 5000)
        .await
        .expect("installation")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_provider() {
    let (s,_)=setup(json!({"sources":{"spotify":true},"providers":["spsearch:%QUERY%","amsearch:%ISRC%","absent:%QUERY%"]})).await;
    let (on, _guard) = Playback::new(Handle::current());
    let e = tokio::task::block_in_place(|| s.open(&sample(), &on))
        .err()
        .expect("failure");
    assert_eq!(e.message, "No mirror found for track");
    assert_eq!(e.severity, Severity::Common);
}

#[tokio::test]
async fn only_ytdlp_decodes_the_youtube_extension() {
    let mut t = sample();
    t.source_name = "youtube".into();
    t.source_data = vec![0; 6];
    t.position = 98765;
    let encoded = t.encode().unwrap();
    let (lava, _) = setup(json!({"sources":{"ytdlp":true}})).await;
    assert_eq!(lava.decode(&encoded).unwrap(), t);

    let client = Client::new(crate::tls_roots().unwrap(), http::Config::default());
    let mut plain = Sources::new(client.clone(), Default::default()).unwrap();
    let yt = crate::youtube::new(client, Default::default())
        .await
        .unwrap();
    plain.builtins.push(Box::new(yt));
    let track = plain.decode(&encoded).unwrap();
    assert_eq!(plugin_info(&track).unwrap(), json!({}));
    assert_eq!(track, Track::decode(&encoded).unwrap());
}

use tokio::{
    sync::Semaphore,
    time::{Duration, timeout},
};

struct Probe {
    seen: Arc<Mutex<Vec<String>>>,
    started: Arc<Semaphore>,
}
impl Source for Probe {
    fn name(&self) -> &str {
        "probe"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Outcome> {
        Box::pin(async move {
            let id = &r.identifier;
            if id.starts_with("busy:") {
                self.started.add_permits(1);
                return std::future::pending().await;
            }
            self.seen.lock().await.push(id.clone());
            let mut first = sample();
            first.source_name = "probe".into();
            let mut last = first.clone();
            last.info.identifier = "2".into();
            last.info.length = 400_000;
            match id.split(':').next() {
                Some("bad") => Err(fault("test")),
                Some("loop") => Ok(one(Some(sample()))),
                Some("empty") => Ok(item(LoadResult::Search(vec![]))),
                Some("ytsearch") if id.contains("US123") => {
                    Ok(item(LoadResult::Search(vec![first])))
                }
                Some("ytsearch" | "scsearch") => Ok(item(LoadResult::Search(vec![first, last]))),
                Some("find") => Ok(item(LoadResult::Playlist {
                    name: "test".into(),
                    selected_track: 1,
                    tracks: vec![first, last],
                    plugin_info: json!({}),
                })),
                _ => Ok(None),
            }
        })
    }
    fn open(&self, t: &Track, _: &Playback) -> Result<Box<dyn media::Reader>> {
        Err(TrackError::new(Severity::Common, t.info.identifier.clone()))
    }
}

pub(super) async fn probe(
    patterns: Value,
) -> (Arc<Sources>, Arc<Mutex<Vec<String>>>, Arc<Semaphore>) {
    let roots = crate::tls_roots().expect("TLS");
    let mut m = Sources::new(
        Client::new(roots.clone(), http::Config::default()),
        crate::Config {
            http: false,
            ..Default::default()
        },
    )
    .expect("sources");
    let seen = Arc::default();
    let started = Arc::new(Semaphore::new(0));
    m.builtins.push(Box::new(Probe {
        seen: Arc::clone(&seen),
        started: started.clone(),
    }));
    let (m, _) = install(
        m,
        &json!({"sources":{"spotify":true},"providers":patterns}),
        roots,
        http::Config::default(),
        5000,
    )
    .await
    .expect("sources");
    (m, seen, started)
}

#[tokio::test(start_paused = true)]
async fn count_total_timeout_once() {
    let client = Client::new(crate::tls_roots().unwrap(), http::Config::default());
    for coalesce in [true, false] {
        let mut sources = Sources::new(
            client.clone(),
            crate::Config {
                coalesce,
                ..Default::default()
            },
        )
        .unwrap();
        sources.builtins.push(Box::new(Probe {
            seen: Arc::default(),
            started: Arc::new(Semaphore::new(0)),
        }));
        let (send, mut received) = tokio::sync::mpsc::channel(2);
        sources.observe_loads(move |source, stage, reason| {
            assert_eq!((source, stage), ("probe", "load"));
            send.try_send(reason).unwrap();
        });
        assert!(
            timeout(Duration::from_secs(1), sources.load("busy:cancel"))
                .await
                .is_err()
        );
        assert!(received.try_recv().is_err());
        let first = sources.load("busy:timeout");
        let second = async {
            if coalesce {
                tokio::time::sleep(Duration::from_secs(1)).await;
                assert!(sources.load("busy:timeout").await.is_err());
            }
        };
        let start = tokio::time::Instant::now();
        let (result, ()) = tokio::join!(first, second);
        assert_eq!(start.elapsed(), http::TOTAL);
        assert_eq!(result.unwrap_err().reason, Some(track::Reason::Network));
        assert_eq!(received.try_recv(), Ok(Some(track::Reason::Network)));
        assert!(received.try_recv().is_err());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saturated_providers() {
    let (m, seen, started) = probe(json!([
        "spsearch:%QUERY%",
        "amsearch:%QUERY%",
        "bad:%ISRC%",
        "loop:%QUERY%",
        "empty:%QUERY%",
        "find:%QUERY%"
    ]))
    .await;
    let mut jobs = tokio::task::JoinSet::new();
    for i in 0..64 {
        let m = m.clone();
        jobs.spawn(async move { m.load(&format!("busy:{i}")).await });
    }
    timeout(Duration::from_secs(3), started.acquire_many(64))
        .await
        .expect("64 loads")
        .expect("places")
        .forget();
    let (on, _guard) = Playback::new(Handle::current());
    let mut t = sample();
    let mut expected = vec!["bad:US123", "loop:X A", "empty:X A", "find:X A"];
    for n in 0..3 {
        if n == 2 {
            t.info.author = "unknown".into();
            t.info.isrc = None;
            expected.extend(["loop:X", "empty:X", "find:X"]);
        }
        let m = m.clone();
        let on = on.clone();
        let original = t.clone();
        let result = tokio::task::spawn_blocking(move || {
            m.open(&original, &on).err().expect("witness opening")
        });
        assert_eq!(
            timeout(Duration::from_secs(3), result)
                .await
                .expect("independent queue")
                .expect("track")
                .message,
            "1"
        );
        assert_eq!(*seen.lock().await, expected);
    }
    jobs.abort_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_provider() {
    let (m, _, started) = probe(json!(["busy:%QUERY%"])).await;
    let (on, guard) = Playback::new(Handle::current());
    let job = tokio::task::spawn_blocking(move || m.open(&sample(), &on).err());
    timeout(Duration::from_secs(3), started.acquire())
        .await
        .expect("startup")
        .expect("place")
        .forget();
    drop(guard);
    assert_eq!(
        timeout(Duration::from_secs(3), job)
            .await
            .expect("shutdown")
            .expect("track"),
        Some(crate::stopped())
    );
}

#[tokio::test(start_paused = true)]
async fn parallel_pages() {
    use std::cell::Cell;
    let active = Cell::new(0);
    let peak = Cell::new(0);
    let result = pages(6, 1, 6, None, |n| {
        let (active, peak) = (&active, &peak);
        async move {
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            tokio::time::sleep(Duration::from_millis(6 - n as u64)).await;
            active.set(active.get() - 1);
            let mut t = sample();
            t.info.identifier = n.to_string();
            Ok((vec![t], n != 4))
        }
    })
    .await
    .expect("pages");
    assert_eq!(peak.get(), 3);
    assert_eq!(
        result
            .iter()
            .map(|t| t.info.identifier.as_str())
            .collect::<Vec<_>>(),
        ["0", "1", "2", "3", "4"]
    );
}

#[tokio::test]
async fn program_limits_and_patch() {
    use std::{fs, path::Path};
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = root.join("../../target/lavasrc");
    fs::create_dir_all(&dir).expect("test directory");
    let file = dir.join(format!(
        "pids-{}",
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let (m, plugin) = setup(json!({"sources":{"ytdlp":true},"ytdlp":{
        "path":root.join("reference/lavasrc/fixture-dlp"),"customLoadArgs":["limits",file]}}))
    .await;
    for id in ["ytsearch:oversize", "ytsearch:failed"] {
        let Err(e) = m.load(id).await else {
            panic!("unexpected success")
        };
        assert!(!format!("{e:?}").contains("fake-secret"));
        assert!(
            e.causes
                .iter()
                .any(|s| s.contains(if id.ends_with("failed") {
                    "<redacted>"
                } else {
                    "Failed to run yt-dlp"
                }))
        );
    }
    let child = m.clone();
    let job = tokio::spawn(async move { child.load("ytsearch:wait").await });
    let ids = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(p) = fs::read_to_string(&file)
                && p.contains(' ')
            {
                break p;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("process and child");
    job.abort();
    let _ = job.await;
    fs::remove_file(file).expect("test file");
    timeout(Duration::from_secs(3), async {
        for id in ids.split_whitespace() {
            while let Ok(status) = fs::read_to_string(format!("/proc/{id}/status")) {
                if status.contains("State:\tZ") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .expect("end of both processes");
    plugin
        .patch(&json!({"ytdlp":{"searchLimit":3,"path":"/absent","customLoadArgs":[]}}))
        .expect("patch");
    assert!(matches!(
        m.load("ytsearch:--flag $HOME").await,
        Ok(LoadResult::Track(_))
    ));
}

#[tokio::test]
async fn atomic_patch() {
    let (_, plugin) =
        setup(json!({"sources":{"spotify":true,"vkMusic":true},"vkMusic":{"userToken":"fixture"}}))
            .await;
    assert!(
        plugin
            .patch(&json!({"spotify":{"preferPartnerApi":true},"vkMusic":{"userToken":""}}))
            .is_err()
    );
    let spotify = plugin.api("spotify").expect("Spotify");
    assert!(spotify.config["preferpartnerapi"].is_null());
    let vk = plugin.api("vkmusic").expect("VK");
    plugin
        .patch(&json!({"vkMusic":{"userToken":"fixture2"},"spotify":{"clientId":"alone"}}))
        .expect("patch");
    assert_eq!(vk.option("usertoken", ""), "fixture");
    assert_eq!(
        plugin.api("vkmusic").expect("VK").option("usertoken", ""),
        "fixture2"
    );
    assert!(plugin.api("spotify").expect("Spotify").config["clientid"].is_null());
}

#[test]
fn no_credentials_in_track() {
    for s in [
        "https://a.com/?access_token=secret",
        "https://user:secret@a.com",
        "https://a.com/?%73ig=secret",
        "https://a.com/?Set-Cookie=secret",
        "https://a.com/#access_token=secret",
        "https://a.com/?X-Amz-Signature=secret",
    ] {
        let mut info = sample().info;
        info.uri = Some(s.into());
        let details = Details {
            preview_url: Some(s.into()),
            ..Default::default()
        };
        let t = details.track("spotify", info).expect("track");
        assert!(t.info.uri.is_none());
        assert_eq!(t.source_data, vec![0; 6]);
    }
}

#[tokio::test]
async fn private_token_endpoint_error() {
    let (_, plugin) = setup(json!({"sources":{"spotify":true}})).await;
    plugin
        .patch(&json!({"spotify":{"customTokenEndpoint":"https://fixture.invalid/private key"}}))
        .unwrap();
    let error = plugin
        .api("spotify")
        .unwrap()
        .sp_token(true)
        .await
        .unwrap_err();
    assert!(!format!("{error:?}").contains("private key"));
}
