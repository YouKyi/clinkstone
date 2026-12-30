use super::*;
use http::Client;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::block_in_place, time::sleep};

const ROOT: &str = "/work/rust";

fn sources(scenario: &str) -> Sources {
    active(scenario);
    let allowed_hosts: Vec<String> = fs::read_to_string("/work/hosts")
        .expect("hosts")
        .lines()
        .filter_map(|line| line.strip_prefix("127.0.0.1 "))
        .map(str::to_owned)
        .collect();
    let client = || {
        Client::new(
            tls_roots().expect("TLS"),
            http::Config {
                allowed_hosts: allowed_hosts.clone(),
                ..Default::default()
            },
        )
    };
    let mut m = Sources::new(
        client(),
        Config {
            coalesce: false,
            ..Default::default()
        },
    )
    .expect("sources");
    m.builtins.push(bandcamp::new(client(), 5000));
    m.builtins.push(twitch::new(client(), 5000));
    m.builtins.push(vimeo::new(client(), 5000));
    m.builtins.push(niconico::new(client(), 5000));
    m
}
fn active(name: &str) {
    fs::write(format!("{ROOT}/active"), name).expect("scenario");
}
fn encoded(t: Track) -> Value {
    let encoded = t.encode().expect("encoded track");
    assert_eq!(Track::decode(&encoded).expect("playback"), t);
    let i = &t.info;
    let plugin = t
        .probe_info()
        .expect("probe")
        .map_or_else(|| json!({}), |p| json!({"probeInfo":p}));
    json!({"encoded":encoded,"userData":{},"pluginInfo":plugin,"info":{
        "identifier":i.identifier,"isSeekable":t.is_seekable(),"author":i.author,
        "length":i.length,"isStream":i.is_stream,"position":0,"title":i.title,
        "uri":i.uri,"sourceName":t.source_name,"artworkUrl":i.artwork_url,"isrc":i.isrc}})
}
fn record(r: Result<LoadResult, TrackError>) -> Value {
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
            json!(["error",{"message":e.message,"severity":format!("{:?}",e.severity).to_lowercase(),"cause":format!("com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {}",e.message),"causes":e.causes}])
        }
    }
}

fn fixture(source: &str, id: &str) -> Track {
    let uri = if source == "niconico" {
        format!("https://www.nicovideo.jp/watch/{id}")
    } else {
        id.into()
    };
    sites::track(
        source,
        TrackInfo {
            identifier: id.into(),
            title: "test".into(),
            author: "a".into(),
            length: 3000,
            is_stream: source == "twitch",
            uri: Some(uri),
            artwork_url: None,
            isrc: None,
        },
    )
}

fn play(m: &Sources, t: &Track, ms: u64, pcm: &mut Vec<i16>) -> Result<(), TrackError> {
    let (on, _guard) = Playback::new(Handle::current());
    let t = m.decode(&t.encode().expect("encoding")).expect("decoding");
    block_in_place(|| {
        let mut reader = m.open(&t, &on)?;
        let ms = if t.is_seekable() { ms } else { 0 };
        let start = if ms > 0 { reader.seek(ms)? } else { 0 };
        while let Some(block) = reader.next_block()? {
            match block {
                media::Block::I16(s) => pcm.extend(s),
                media::Block::F32(s) => pcm.extend(s.iter().map(|x| (x * 32768.0) as i16)),
                media::Block::Opus(_) => panic!("Opus"),
            }
            assert!(pcm.len() < 48000 * 2 * 10);
        }
        let skip = ms.saturating_sub(start) as usize * 96;
        pcm.drain(..skip.min(pcm.len()));
        Ok(())
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "reference/sites/check provides the TLS sites"]
async fn replay() {
    let m = sources("startup");
    let mut records = json!({});
    let cases: Vec<(String, String)> =
        serde_json::from_slice(&fs::read("/work/cases.json").expect("case")).expect("JSON");
    for (name, id) in cases {
        active(&name);
        records[&name] = record(m.load(&id).await);
    }
    fs::write(format!("{ROOT}/loads.json"), records.to_string()).expect("results");
    let m = sources("play-keys");
    let mut results = String::new();
    for case in fs::read_to_string("/work/play.tsv").expect("reads").lines() {
        let [name, source, id, ms] = case.split('\t').collect::<Vec<_>>()[..] else {
            panic!("case")
        };
        active(&format!("play-{name}"));
        let t = fixture(source, id);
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

    private_addresses(&m).await;
    beats(&m).await;
}

async fn private_addresses(m: &Sources) {
    const PRIVATE: &str = "http://127.0.0.1:19090/private";
    let listener = TcpListener::bind("127.0.0.1:19090")
        .await
        .expect("internal service");
    let probe = tokio::spawn(async move { listener.accept().await.is_ok() });
    for (name, source, id) in [
        (
            "private-bc-file",
            "bandcamp",
            "https://a.bandcamp.com/track/private",
        ),
        ("private-bc-id", "bandcamp", PRIVATE),
        ("private-vi-config", "vimeo", "1"),
        ("private-vi-progressive", "vimeo", "1"),
        ("private-vi-cdn", "vimeo", "1"),
        ("vi-private-part", "vimeo", "1"),
        ("private-tw-list", "twitch", "https://twitch.tv/test"),
        ("tw-private-part", "twitch", "https://twitch.tv/test"),
        ("private-ni-content", "niconico", "sm9"),
        ("private-ni-page", "niconico", "sm9"),
    ] {
        active(name);
        let mut t = fixture(source, id);
        if name == "private-ni-page" {
            t.info.uri = Some(PRIVATE.into())
        }
        let err = play(m, &t, 0, &mut Vec::new()).expect_err(name);
        assert!(
            err.causes.iter().any(|e| e.contains("Connection refused")),
            "{name} {err:?}"
        );
    }
    tokio::task::yield_now().await;
    assert!(!probe.is_finished(), "local connection");
    probe.abort();
    assert!(probe.await.is_err());
}

fn requests(name: &str) -> Vec<Value> {
    fs::read_to_string(format!("{ROOT}/requests"))
        .expect("journal")
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v[0] == name)
        .collect()
}

async fn until(mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(2), "timed out");
        sleep(Duration::from_millis(20)).await;
    }
}

async fn beats(m: &Sources) {
    for name in [
        "heartbeat",
        "heartbeat-fail",
        "heartbeat-cancel",
        "heartbeat-drop",
    ] {
        active(name);
        let path = Path::new("/work/rust/closed");
        if path.exists() {
            fs::remove_file(path).expect("marker");
        }
        let (on, guard) = Playback::new(Handle::current());
        let mut t = fixture("niconico", "sm9");
        t.info.length = 54000;
        let mut reader = block_in_place(|| m.open(&t, &on)).expect("session");
        assert!(
            block_in_place(|| reader.next_block())
                .expect("block")
                .is_some()
        );
        let count = || {
            requests(name)
                .iter()
                .filter(|v| v[2].as_str().is_some_and(|s| s.contains("_method=PUT")))
                .count()
        };
        until(|| count() >= 1).await;
        match name {
            "heartbeat" => {
                block_in_place(|| {
                    reader.seek(42000).expect("seek");
                    assert!(reader.next_block().expect("playback").is_some());
                });
                assert!(
                    requests(name).iter().any(|v| v[3]["Range"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("bytes="))),
                    "seek without Range"
                );
                let before = count();
                until(|| count() >= before + 2).await;
                drop(guard);
                let before = count();
                sleep(Duration::from_millis(400)).await;
                assert_eq!(count(), before);
            }
            "heartbeat-fail" => {
                sleep(Duration::from_millis(120)).await;
                assert!(
                    block_in_place(|| reader.seek(42000).and_then(|_| reader.next_block()))
                        .is_err()
                );
                assert_eq!(count(), 1);
            }
            _ => {
                let start = Instant::now();
                if name == "heartbeat-cancel" {
                    drop(guard);
                } else {
                    drop(reader);
                }
                until(|| path.exists()).await;
                assert!(start.elapsed() < Duration::from_secs(1));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "only through reference/sites/live, public metadata"]
async fn live() {
    assert!(std::env::var_os("SITES_LIVE").is_some());
    let client = Client::new(tls_roots().expect("TLS"), http::Config::default());
    let mut m = Sources::new(
        client.clone(),
        Config {
            http: false,
            ..Default::default()
        },
    )
    .expect("sources");
    m.builtins.push(bandcamp::new(client.clone(), 5000));
    m.builtins.push(twitch::new(client.clone(), 5000));
    m.builtins.push(vimeo::new(client.clone(), 5000));
    m.builtins.push(niconico::new(client, 5000));
    for (name, id) in [
        ("Bandcamp", "bcsearch:field recording"),
        ("Twitch", "https://www.twitch.tv/nasa"),
        ("Vimeo", "https://vimeo.com/76979871"),
        ("NicoNico", "https://www.nicovideo.jp/watch/sm9"),
    ] {
        let start = Instant::now();
        let result = match m.load(id).await {
            Ok(LoadResult::Track(_)) => "track".into(),
            Ok(LoadResult::Search(v)) => format!("{} tracks", v.len()),
            Ok(LoadResult::Empty) => "empty".into(),
            Ok(LoadResult::Playlist { .. }) => "list".into(),
            Err(e) => e.causes.join(" / "),
        };
        println!("{name} {result} ({:?})", start.elapsed());
    }
}
