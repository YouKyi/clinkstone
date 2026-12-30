use super::*;
use std::fs;
use tokio::{runtime::Handle, task::block_in_place};

fn read(name: &str) -> Value {
    serde_json::from_slice(&fs::read(format!("/work/{name}.json")).expect("file")).expect("JSON")
}
fn encoded(m: &Sources, t: &Track) -> Value {
    let encoded = t.encode().expect("encoding");
    let decoded = m.decode(&encoded).expect("decoding");
    assert_eq!(&decoded, t);
    let i = &t.info;
    json!({"encoded":encoded,"userData":{},"pluginInfo":plugin_info(&decoded).expect("extension"),"info":{
        "identifier":i.identifier,"isSeekable":t.is_seekable(),"author":i.author,
        "length":i.length,"isStream":i.is_stream,"position":t.position,"title":i.title,
        "uri":i.uri,"sourceName":t.source_name,"artworkUrl":i.artwork_url,"isrc":i.isrc}})
}
fn record(m: &Sources, r: Result<LoadResult>) -> Value {
    match r {
        Ok(LoadResult::Empty) => json!(["empty", null]),
        Ok(LoadResult::Track(t)) => json!(["track", encoded(m, &t)]),
        Ok(LoadResult::Search(v)) => json!([
            "search",
            v.iter().map(|t| encoded(m, t)).collect::<Vec<_>>()
        ]),
        Ok(LoadResult::Playlist {
            name,
            selected_track,
            tracks,
            plugin_info,
        }) => json!(["playlist",{
            "info":{"name":name,"selectedTrack":selected_track},"pluginInfo":plugin_info,
            "tracks":tracks.iter().map(|t|encoded(m,t)).collect::<Vec<_>>()}]),
        Err(e) => {
            json!(["error",{"message":e.message,"severity":format!("{:?}",e.severity).to_lowercase(),
            "cause":format!("com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {}",e.message),"causes":e.causes}])
        }
    }
}
async fn build(cfg: &Value, net: http::Config) -> (Arc<Sources>, LavaSrc) {
    let roots = crate::tls_roots().expect("roots");
    let sources = Sources::new(
        Client::new(roots.clone(), net.clone()),
        crate::Config {
            coalesce: false,
            http: false,
            ..Default::default()
        },
    )
    .expect("sources");
    install(sources, cfg, roots, net, 5000)
        .await
        .expect("LavaSrc")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "reference/lavasrc/check provides the fake sites"]
async fn replay() {
    let allowed_hosts = fs::read_to_string("/work/hosts")
        .expect("hosts")
        .lines()
        .filter_map(|s| s.strip_prefix("127.0.0.1 "))
        .map(str::to_owned)
        .collect();
    let net = http::Config {
        allowed_hosts,
        ..Default::default()
    };
    let (m, plugin) = build(&read("config"), net.clone()).await;
    fs::write(
        "/work/rust/sources.json",
        json!(m.plugins.iter().map(Source::name).collect::<Vec<_>>()).to_string(),
    )
    .expect("names");
    let mut records = json!({});
    for case in values(&read("cases")) {
        let key = string(&case[0]);
        fs::write("/work/rust/active", &key).expect("case");
        if key == "patch-sp" {
            plugin.patch(&read("patch")).expect("PATCH");
        }
        records[&key] = record(&m, m.load(&string(&case[1])).await);
    }
    fs::write(
        "/work/rust/loads.json",
        serde_json::to_string_pretty(&records).expect("JSON"),
    )
    .expect("results");
    let mut old = json!({});
    for key in ["sp", "am", "dz", "ym", "vk", "qb", "td", "js"] {
        let mut t = m
            .decode(records[key][1]["encoded"].as_str().expect(key))
            .expect("track");
        t.source_data.clear();
        t.position = 98765;
        let v = encoded(&m, &t);
        old[key] = json!([v["encoded"], v["info"], v["pluginInfo"]]);
    }
    fs::write("/work/rust/legacy.json", old.to_string()).expect("old format");
    fs::write("/work/rust/active", "extensions").expect("case");
    let mut cfg = read("config");
    cfg["sources"]["youtube"] = json!(true);
    cfg["lyrics-sources"] =
        json!({"lrclib":true,"deezer":true,"spotify":true,"vkmusic":true,"youtube":true});
    let (_extra, ext) = build(&cfg, net.clone()).await;
    let mut lines = vec![];
    for q in [
        "ytsearch:x",
        "ytmsearch:x",
        "spsearch:x",
        "amsearch:x",
        "dzsearch:x",
        "ymsearch:x",
        "vksearch:x",
    ] {
        let types: &[&str] = if q.starts_with("yt") { &[] } else { &["track"] };
        let result = ext.search(q, types).await.expect(q).expect(q);
        lines.extend(result.tracks.into_iter().map(|t| t.info.identifier));
        lines.extend(result.texts);
    }
    let dz = m
        .decode(records["dz"][1]["encoded"].as_str().expect("Deezer"))
        .expect("track");
    let sp = m
        .decode(records["sp"][1]["encoded"].as_str().expect("Spotify"))
        .expect("track");
    let vk = m
        .decode(records["vk"][1]["encoded"].as_str().expect("VK"))
        .expect("track");
    for (name, t) in [
        ("lrclib", tests::sample()),
        ("deezer", dz.clone()),
        ("spotify", sp),
        ("vkmusic", vk),
        ("youtube", dz),
    ] {
        let Some(v) = ext.lyrics(name, &t).await.expect(name) else {
            lines.push("absent".into());
            continue;
        };
        for key in ["sourceName", "provider", "text"] {
            lines.push(nullable(&v[key]));
        }
        for row in values(&v["lines"]) {
            lines.push(format!(
                "{} {} {}",
                row["timestamp"],
                row["duration"],
                string(&row["line"])
            ));
        }
    }
    fs::write("/work/rust/extras.txt", lines.join("\n") + "\n").expect("batch 11a");
    let mut queries = vec![];
    for unknown in [false, true] {
        let mut t = tests::sample();
        if unknown {
            t.info.author = "unknown".into();
            t.info.isrc = None;
        }
        for patterns in [
            json!([]),
            json!([
                "spsearch:%QUERY%",
                "amsearch:%QUERY%",
                "bad:%ISRC%",
                "empty:%QUERY%",
                "find:%QUERY%",
                "unused:%QUERY%"
            ]),
        ] {
            let (m, seen, _) = tests::probe(patterns.clone()).await;
            let (on, _guard) = Playback::new(Handle::current());
            let err = block_in_place(|| m.open(&t, &on))
                .err()
                .expect("witness opening");
            assert_eq!(
                err.message,
                if patterns == json!([]) {
                    "No mirror found for track"
                } else {
                    "1"
                }
            );
            queries.extend(seen.lock().await.clone());
        }
    }
    fs::write("/work/rust/providers.txt", queries.join("\n") + "\n").expect("requests");
    fs::write("/work/rust/active", "play-refresh").expect("case");
    let (_new, refresh) = build(&cfg, net).await;
    let api = refresh.api("spotify").expect("Spotify");
    let tokens = futures_util::future::join_all((0..32).map(|_| api.sp_token(false))).await;
    assert!(tokens.into_iter().all(|t| t.as_deref() == Ok("fixture")));
    fs::write("/work/rust/active", "play-ranges").expect("case");
    let (on, _guard) = Playback::new(Handle::current());
    block_in_place(|| {
        use std::io::{Read, Seek, SeekFrom};
        let mut input = ytdlp::input(
            &on,
            api.client.clone(),
            "https://audio.test/ranges",
            Some(11862017),
            5000,
            90000,
        )
        .expect("ranges");
        let n = std::io::copy(&mut input.by_ref().take(11862014), &mut std::io::sink())
            .expect("playback");
        assert_eq!(n, 11862014);
        let mut bytes = [0; 3];
        input.read_exact(&mut bytes).expect("junction");
        assert_eq!(&bytes, b"ABC");
        input.seek(SeekFrom::Start(700000)).expect("backoff");
        input.read_exact(&mut bytes).expect("resume");
        assert_eq!(&bytes, b"DDD");
    });
    for key in [
        "tts",
        "dl",
        "sp",
        "am",
        "dz",
        "js",
        "ym",
        "ym-fallback",
        "vk",
        "qb",
        "td",
        "dz-prev",
        "js-prev",
        "am-prev",
        "sp-prev",
    ] {
        fs::write("/work/rust/active", format!("play-{key}")).expect("case");
        let key = key.strip_suffix("-fallback").unwrap_or(key);
        let data = &records[key][1];
        let track = if data.is_array() { &data[0] } else { data };
        let t = m
            .decode(track["encoded"].as_str().expect(key))
            .expect("track");
        let (on, _guard) = Playback::new(Handle::current());
        block_in_place(|| {
            let mut reader = m.open(&t, &on).expect(key);
            assert!(reader.next_block().expect("playback").is_some(), "{key}");
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "manual run without an account, outside the replay"]
async fn live() {
    let cfg = json!({"sources":{"deezer":true,"jiosaavn":true,"flowerytts":true},
        "flowerytts":{"voice":"en-US-AriaNeural"}});
    let (m, _) = build(&cfg, http::Config::default()).await;
    for (name, id) in [
        ("Deezer", "dzsearch:rain"),
        ("JioSaavn", "jssearch:rain"),
        ("Flowery", "ftts://Hello"),
    ] {
        match m.load(id).await {
            Ok(LoadResult::Search(v)) => println!("{name} {} results", v.len()),
            Ok(LoadResult::Track(t)) => {
                let (on, _guard) = Playback::new(Handle::current());
                let result = block_in_place(|| m.open(&t, &on)?.next_block().map(|b| b.is_some()));
                println!("{name} first block {result:?}");
            }
            Err(e) => println!("{name} {:?}", e.causes),
            _ => println!("{name} no result"),
        }
    }
}
