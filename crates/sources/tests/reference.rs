use serde_json::{Value, json};
use sources::{Config, LOAD_CAUSE, LoadResult, Sources, Track, http, tls_roots};
use std::fs;
use track::TrackError;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn play(
    sources: &Sources,
    track: &Track,
    name: &str,
) -> std::result::Result<&'static str, TrackError> {
    let (on, _guard) = sources::Playback::new(tokio::runtime::Handle::current());
    let path = format!("/work/rust-{}.pcm", name.replace('/', "_"));
    tokio::task::block_in_place(|| {
        let mut reader = sources.open(track, &on)?;
        let mut pcm = Vec::new();
        while let Some(block) = reader.next_block()? {
            match block {
                media::Block::I16(s) => pcm.extend(s.iter().flat_map(|x| x.to_le_bytes())),
                media::Block::F32(s) => {
                    pcm.extend(s.iter().flat_map(|x| ((x * 32768.0) as i16).to_le_bytes()))
                }
                media::Block::Opus(_) => panic!("unexpected Opus"),
            }
            assert!(pcm.len() < 1 << 20, "signal too long");
        }
        fs::write(path, &pcm).expect("PCM Rust");
        Ok(if !pcm.is_empty() { "audio" } else { "empty" })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "crates/sources/check: Docker site and reference"]
async fn reference() -> Result<()> {
    let roots = tls_roots()?;
    let client = http::Client::new(
        roots,
        http::Config {
            allowed_hosts: vec!["127.0.0.1".into(), "localhost".into()],
            ..Default::default()
        },
    );
    let sources = Sources::new(
        client.clone(),
        Config {
            local_root: Some("/work".into()),
            ..Default::default()
        },
    )?;
    let (missing, trace): (String, String) =
        serde_json::from_slice(&fs::read("/work/disabled.json")?)?;
    let error = sources.decode(&missing).expect_err("Vimeo disabled");
    assert_eq!(error, track::CodecError::MissingSource);
    assert!(trace.contains(&error.to_string()), "{trace}");
    let java = fs::read_to_string("/work/encoded.tsv")?;
    let encoded_java = java
        .lines()
        .filter_map(|s| s.split_once('\t'))
        .collect::<std::collections::HashMap<_, _>>();
    let cases: serde_json::Map<String, Value> =
        serde_json::from_slice(&fs::read("/work/cases.json")?)?;
    let mut records = json!({});
    let mut played = String::new();
    for (name, id) in cases {
        fs::write("/work/active", format!("rust/{name}"))?;
        let loaded = sources.load(id.as_str().expect("identifier")).await;
        records[&name] = match loaded {
            Ok(LoadResult::Empty) => json!(["empty", null]),
            Ok(LoadResult::Track(t)) => {
                let encoded = t.encode()?;
                if !matches!(name.as_str(), "m3u-radio" | "pls11" | "drip") {
                    assert_eq!(
                        encoded_java.get(name.as_str()),
                        Some(&encoded.as_str()),
                        "{name}"
                    );
                }
                let t = sources.decode(&encoded)?;
                let info = &t.info;
                let result = match play(&sources, &t, &name) {
                    Ok(s) => s.to_owned(),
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
                played.push_str(&format!(
                    "{name}\t{}\t{result}\n",
                    t.probe_info()?.expect("probe")
                ));
                json!(["track",{"identifier":info.identifier,"title":info.title,"author":info.author,"length":info.length,"isStream":info.is_stream,
                    "isSeekable":t.is_seekable(),"position":t.position,"uri":info.uri,"artworkUrl":info.artwork_url,"isrc":info.isrc,"sourceName":t.source_name}])
            }
            Err(e) => {
                json!(["error",{"message":e.message,"severity":format!("{:?}",e.severity).to_lowercase(),"cause":LOAD_CAUSE,"causes":e.causes}])
            }
            _ => panic!("unexpected result: {name}"),
        };
    }
    fs::write("/work/rust.json", serde_json::to_vec_pretty(&records)?)?;
    fs::write("/work/rust.tsv", played)?;
    fs::write("/work/active", "tls")?;
    let r = client
        .request(http::Request::get("https://localhost:18089/wav"))
        .await?;
    assert_eq!(r.bytes(100_000).await?, fs::read("/work/tone.wav")?);
    assert_eq!(fs::read_to_string("/work/sni")?, "localhost");
    assert!(
        client
            .request(http::Request::get("https://127.0.0.1:18089/wav"))
            .await
            .is_err()
    );
    fs::write("/work/active", "tunnel")?;
    let proxy = http::Proxy::new("127.0.0.1", 18088, "x", "y").await?;
    let proxied = http::Client::new(
        tls_roots()?,
        http::Config {
            allowed_hosts: vec!["localhost".into()],
            proxy: Some(proxy),
            ..Default::default()
        },
    );
    let r = proxied
        .request(http::Request::get("https://localhost:18089/wav"))
        .await?;
    assert_eq!(r.bytes(100_000).await?, fs::read("/work/tone.wav")?);
    assert_eq!(fs::read_to_string("/work/sni")?, "localhost");
    Ok(())
}
