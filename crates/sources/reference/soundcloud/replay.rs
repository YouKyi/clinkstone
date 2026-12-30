use super::*;
use crate::{LOAD_CAUSE, Sources, http, tls_roots};
use serde_json::json;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, runtime::Handle, task::block_in_place};

const ROOT: &str = "/work/rust";

fn client() -> Client {
    let allowed_hosts = fs::read_to_string("/work/hosts")
        .expect("hosts")
        .lines()
        .filter_map(|line| line.strip_prefix("127.0.0.1 "))
        .filter(|name| name.contains("soundcloud") || name.contains("sndcdn"))
        .map(str::to_owned)
        .collect();
    Client::new(
        tls_roots().expect("TLS"),
        http::Config {
            allowed_hosts,
            ..Default::default()
        },
    )
}
fn sources(coalesce: bool) -> Sources {
    let mut m = Sources::new(
        client(),
        crate::Config {
            http: false,
            coalesce,
            ..Default::default()
        },
    )
    .expect("sources");
    m.builtins.push(new(
        client(),
        Config {
            filter_out_preview_tracks: true,
            ..Default::default()
        },
    ));
    m
}
fn active(name: &str) {
    fs::write(format!("{ROOT}/active"), name).expect("scenario");
}
fn encoded(t: Track) -> Value {
    let encoded = t.encode().expect("encoded track");
    assert_eq!(Track::decode(&encoded).expect("playback"), t);
    let i = &t.info;
    json!({"encoded":encoded,"userData":{},"pluginInfo":{},"info":{
        "identifier":i.identifier,"isSeekable":t.is_seekable(),"author":i.author,
        "length":i.length,"isStream":i.is_stream,"position":0,"title":i.title,
        "uri":i.uri,"sourceName":t.source_name,"artworkUrl":i.artwork_url,"isrc":i.isrc}})
}
fn record(r: Result<LoadResult>) -> Value {
    match r {
        Ok(LoadResult::Empty) => json!(["empty", null]),
        Ok(LoadResult::Track(t)) => json!(["track", encoded(t)]),
        Ok(LoadResult::Search(v)) => {
            json!(["search", v.into_iter().map(encoded).collect::<Vec<_>>()])
        }
        Ok(LoadResult::Playlist {
            name,
            selected_track,
            plugin_info,
            tracks,
        }) => json!(["playlist",{
            "info":{"name":name,"selectedTrack":selected_track},"pluginInfo":plugin_info,
            "tracks":tracks.into_iter().map(encoded).collect::<Vec<_>>()}]),
        Err(e) => {
            json!(["error",{"message":e.message,"severity":format!("{:?}",e.severity).to_lowercase(),"cause":LOAD_CAUSE,"causes":e.causes}])
        }
    }
}

fn fixture(prefix: &str, name: &str) -> Track {
    let identifier = if prefix == "old" {
        "12345".into()
    } else {
        format!("{prefix}:{API}/media/{name}")
    };
    Track {
        info: track::TrackInfo {
            identifier,
            title: name.into(),
            author: "a".into(),
            length: 3000,
            is_stream: false,
            uri: Some("https://soundcloud.com/a/legacy".into()),
            artwork_url: None,
            isrc: None,
        },
        source_name: "soundcloud".into(),
        source_data: Vec::new(),
        position: 0,
    }
}

fn play(m: &Sources, t: &Track, ms: u64, pcm: &mut Vec<i16>) -> Result<()> {
    let (on, _guard) = Playback::new(Handle::current());
    let t = m.decode(&t.encode().expect("encoding")).expect("decoding");
    block_in_place(|| {
        let mut reader = m.open(&t, &on)?;
        let start = if ms > 0 { reader.seek(ms)? } else { 0 };
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo).expect("decoder");
        let mut samples = [0i16; 11520];
        while let Some(block) = reader.next_block()? {
            match block {
                media::Block::I16(s) => pcm.extend(s),
                media::Block::F32(s) => pcm.extend(s.iter().map(|x| (x * 32768.0) as i16)),
                media::Block::Opus(p) => {
                    let n = decoder.decode(p, &mut samples, false).expect("Opus packet");
                    pcm.extend(&samples[..2 * n]);
                }
            }
            assert!(pcm.len() < 48000 * 2 * 10);
        }
        let skip = ms.saturating_sub(start) as usize * 96;
        pcm.drain(..skip.min(pcm.len()));
        Ok(())
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "reference/soundcloud/check provides both JARs and the TLS site"]
async fn replay() {
    let m = sources(false);
    let mut records = json!({});
    let cases: Vec<(String, String)> =
        serde_json::from_slice(&fs::read("/work/cases.json").expect("case")).expect("JSON");
    for (name, id) in cases {
        active(&name);
        records[&name] = record(m.load(&id).await);
    }
    fs::write(format!("{ROOT}/loads.json"), records.to_string()).expect("results");
    let m = sources(false);
    let mut results = String::new();
    for case in fs::read_to_string("/work/play.tsv").expect("reads").lines() {
        let [name, fmt, ms, path] = case.split('\t').collect::<Vec<_>>()[..] else {
            panic!("case")
        };
        active(&format!("play-{name}"));
        let t = fixture(fmt, path);
        let mut pcm = Vec::new();
        let error = match play(&m, &t, ms.parse().expect("position"), &mut pcm) {
            Ok(()) => "-".into(),
            Err(e) => format!(
                "{}\t{}\t{}",
                format!("{:?}", e.severity).to_uppercase(),
                e.message,
                if e.causes.is_empty() {
                    "-".to_owned()
                } else {
                    e.causes.join("\t")
                }
            ),
        };
        let pcm = pcm
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect::<Vec<_>>();
        fs::write(format!("{ROOT}/{name}.pcm"), pcm).expect("PCM");
        results.push_str(&format!("{name}\t{error}\n"));
    }
    fs::write(format!("{ROOT}/played.tsv"), results).expect("reads");
    smoke(&m).await;
    private_addresses(&m).await;
    uncached().await;
    bench().await;
}

async fn smoke(m: &Sources) {
    let version = std::num::NonZeroU16::new(davey::DAVE_PROTOCOL_VERSION).expect("DAVE");
    let session = davey::DaveSession::new(version, 1, 2, None).expect("native DAVE");
    assert!(session.protocol_version().get() >= 1);
    active("smoke");
    let Ok(LoadResult::Search(list)) = m.load("scsearch:smoke").await else {
        panic!("search")
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].info.title, "free");
    let m = Sources::new(
        client(),
        crate::Config {
            local_root: Some(Path::new("/work").to_owned()),
            ..Default::default()
        },
    )
    .expect("local source");
    let Ok(LoadResult::Track(t)) = m.load("/work/smoke.wav").await else {
        panic!("WAV")
    };
    let (on, guard) = Playback::new(Handle::current());
    let player = player::Player::new(Default::default()).expect("player");
    let item = player::Track::new(Arc::new(t.info.clone()), Default::default(), move || {
        m.open(&t, &on)
    });
    player.play(item.with_guard(guard)).expect("set");
    let mut packet = [0; player::MAX_PACKET];
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut frames = 0;
        while frames < 10 {
            if let Some((n, _)) = player.provide(&mut packet) {
                assert!(n > 0);
                frames += 1;
            } else {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    })
    .await
    .expect("10 frames");
    eprintln!("YK-SC-13 DAVE {version}, one free track, 10 Opus frames");
}

async fn private_addresses(m: &Sources) {
    active("private");
    let trap = TcpListener::bind("127.0.0.1:19090").await.expect("witness");
    for id in ["https://on/soundcloud.com/a", "https://on-soundcloud.com/b"] {
        assert_eq!(m.load(id).await, Ok(LoadResult::Empty));
    }
    assert!(
        m.load("https://soundcloud.app.goo.gl/private")
            .await
            .is_err()
    );
    let mut t = fixture("M", "M");
    t.info.identifier = "M:https://127.0.0.1:19090/".into();
    for t in [
        t,
        fixture("M", "private"),
        fixture("O", "via"),
        fixture("U", "private-part"),
        fixture("A", "private-init"),
    ] {
        assert!(play(m, &t, 0, &mut Vec::new()).is_err());
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
}

async fn uncached() {
    active("uncached");
    let m = Sources::new(
        client(),
        crate::Config {
            local_root: Some(Path::new("/work").to_owned()),
            ..Default::default()
        },
    )
    .expect("sources");
    let path = "/work/rust/temporary.wav";
    fs::copy("/work/smoke.wav", path).expect("copy");
    assert!(matches!(m.load(path).await, Ok(LoadResult::Track(_))));
    fs::remove_file(path).expect("deletion");
    assert_eq!(m.load(path).await, Ok(LoadResult::Empty));
    for _ in 0..2 {
        assert!(matches!(
            m.load("https://audio.sndcdn.com/all.mp3").await,
            Ok(LoadResult::Track(_))
        ));
    }
    assert_eq!(requests("uncached"), ["/all.mp3", "/all.mp3"]);
}

async fn bench() {
    for coalesce in [false, true] {
        let m = sources(coalesce);
        active("warm");
        m.load("scsearch:warm").await.expect("warm-up");
        let name = format!("bench-{coalesce}");
        let query = format!("scsearch:{name}");
        active(&name);
        let start = Instant::now();
        let responses = futures_util::future::join_all((0..50).map(|_| m.load(&query))).await;
        let elapsed = start.elapsed();
        assert!(
            responses
                .iter()
                .all(|r| matches!(r, Ok(LoadResult::Search(v)) if v.len()==1))
        );
        let hits = fs::read_to_string(format!("{ROOT}/requests"))
            .expect("journal")
            .lines()
            .filter(|l| l.starts_with(&format!("[\"{name}\",")))
            .count();
        eprintln!("50 searches, coalescing {coalesce}, {hits} request(s), {elapsed:?}");
        assert_eq!(hits, if coalesce { 1 } else { 50 });
    }
}

fn requests(name: &str) -> Vec<String> {
    fs::read_to_string(format!("{ROOT}/requests"))
        .expect("journal")
        .lines()
        .filter_map(|line| {
            let v: Value = serde_json::from_str(line).expect("event");
            (v[0] == name).then(|| v[2].as_str().expect("URL").to_owned())
        })
        .collect()
}

async fn advance(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

#[tokio::test]
#[ignore = "local TLS site from reference/soundcloud/check"]
async fn media_replay_renews_client_id_at_open_and_playlist_refresh() {
    let sc = SoundCloud {
        client: client(),
        config: Default::default(),
        id: Arc::default(),
    };
    // An old playback left the v3 identifier in cache. No loadtracks.
    active("three");
    sc.get(&format!("{API}/media/U")).await.unwrap();
    advance(3601).await;
    active("stale-play");
    let t = Track::decode(&fixture("U", "U").encode().unwrap()).unwrap();
    let (on, _guard) = Playback::new(Handle::current());
    let mut reader = tokio::task::spawn_blocking(move || sc.open(&t, &on))
        .await
        .unwrap()
        .unwrap();
    // The first segment is only requested at the first block. The list expired in the meantime.
    advance(3601).await;
    active("stale-list");
    tokio::task::spawn_blocking(move || assert!(reader.next_block().unwrap().is_some()))
        .await
        .unwrap();
    for (name, old, new) in [("stale-play", 3, 9), ("stale-list", 9, 10)] {
        let urls = requests(name)
            .into_iter()
            .filter(|s| s.starts_with("/media/U"))
            .collect::<Vec<_>>();
        assert_eq!(
            urls,
            [
                format!("/media/U?client_id=fixture-v{old}"),
                format!("/media/U?client_id=fixture-v{new}")
            ]
        );
    }
}

#[tokio::test]
#[ignore = "local TLS site from reference/soundcloud/check"]
async fn renewals() {
    use crate::hls::Playlist;
    let sc = SoundCloud {
        client: client(),
        config: Default::default(),
        id: Arc::default(),
    };
    active("three");
    let disabled = new(
        client(),
        Config {
            search_enabled: false,
            ..Default::default()
        },
    );
    assert!(
        disabled
            .load(&crate::Reference::new("scsearch:test"))
            .await
            .expect("search cut off")
            .is_none()
    );
    assert!(
        disabled
            .load(&crate::Reference::new("https://soundcloud.com/a/test"))
            .await
            .expect("URL")
            .is_some()
    );
    active("no-client");
    for _ in 0..2 {
        sc.single("https://soundcloud.com/a/test", true)
            .await
            .expect("no client");
    }
    let log = requests("no-client");
    assert_eq!(log.len(), 3);
    assert!(log[1].ends_with("&client_id"));
    advance(61).await;
    active("new-client");
    sc.single("https://soundcloud.com/a/test", true)
        .await
        .expect("client");
    assert_eq!(requests("new-client").len(), 3);
    advance(3601).await;
    active("new-401");
    sc.single("https://soundcloud.com/a/unauthorized", true)
        .await
        .expect("401");
    assert_eq!(requests("new-401").len(), 4);
    for scenario in ["refresh", "changed", "shorter", "renewfail"] {
        active(scenario);
        let lookup = format!("{API}/media/{scenario}");
        let list = sc
            .playlist_for_playback(&lookup, false)
            .await
            .map_err(|e| e.error)
            .expect("list");
        let mut parts = Parts {
            source: sc.clone(),
            lookup,
            list: Arc::new(Mutex::new(list)),
            index: Some(0),
        };
        for n in 0..3 {
            if n == 1 {
                advance(601).await;
            }
            let url = parts
                .advance(false)
                .await
                .map_err(|e| e.error)
                .expect("segment")
                .expect("present");
            let r = parts
                .fetch(Request::get(url))
                .await
                .map_err(|e| e.error)
                .expect("playback");
            let version = if n > 0 && scenario == "refresh" { 2 } else { 1 };
            assert!(r.url.ends_with(&format!("/U{n}?v={version}")));
            assert!(!r.bytes(64000).await.expect("body").is_empty());
        }
        let list = parts.list.lock().await;
        let version = if scenario == "refresh" { 2 } else { 1 };
        assert_eq!(
            list.init,
            Some(format!("https://audio.sndcdn.com/init?v={version}"))
        );
        let log = requests(scenario);
        assert_eq!(log.len(), 7, "{log:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local TLS site from reference/soundcloud/check"]
async fn init_once() {
    active("init-once");
    let m = sources(false);
    let (on, _guard) = Playback::new(Handle::current());
    block_in_place(|| {
        let mut reader = m.open(&fixture("A", "A"), &on).expect("AAC");
        for ms in [0, 1500, 2500, 0] {
            assert_eq!(reader.seek(ms).expect("seek"), ms / 1000 * 1000);
            assert!(reader.next_block().expect("block").is_some());
        }
        reader.seek(5000).expect("end");
        assert!(reader.next_block().expect("end").is_none());
    });
    let requests = requests("init-once");
    assert_eq!(requests.iter().filter(|s| s.as_str() == "/init").count(), 1);
}
