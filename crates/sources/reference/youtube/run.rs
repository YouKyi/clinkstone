#[path = "journal.rs"]
mod journal;
use crate as sources;
use media::Block;
use serde_json::{Value, json};
use sources::{
    Item, LoadResult, Playback, Reference, Source, Track, http,
    youtube::{self, Account, Options, YouTube},
};
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::runtime::Handle;
use track::TrackError;

const ID: &str = "0123456789A";
const PROD: [&str; 8] = [
    "TVHTML5_SIMPLY",
    "MWEB",
    "WEB",
    "ANDROID_VR",
    "WEBEMBEDDED",
    "IOS",
    "ANDROID_MUSIC",
    "ANDROID",
];
const HOSTS: [&str; 6] = [
    "script.test",
    "service.test",
    "youtubei.googleapis.com",
    "www.youtube.com",
    "music.youtube.com",
    "rr.googlevideo.com",
];

fn fixture_client() -> http::Client {
    http::Client::new(
        sources::tls_roots().expect("bench CA"),
        http::Config {
            allowed_hosts: HOSTS.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        },
    )
}
fn options(names: &[&str]) -> Options {
    Options {
        clients: Some(names.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    }
}
async fn load(y: &YouTube, raw: &str) -> Result<LoadResult, TrackError> {
    match tokio::time::timeout(Duration::from_secs(30), y.load(&Reference::new(raw)))
        .await
        .expect("bounded loading")?
    {
        Some(Item::Result(v)) => Ok(v),
        _ => Ok(LoadResult::Empty),
    }
}
async fn track(y: &YouTube) -> Track {
    let LoadResult::Track(t) = load(y, ID).await.expect("video loading") else {
        panic!("video expected")
    };
    t
}

fn result(r: Result<LoadResult, TrackError>) -> Value {
    let encode = |t: &Track| t.encode().expect("encoding");
    match r {
        Ok(LoadResult::Empty) => json!(["empty"]),
        Ok(LoadResult::Track(t)) => json!(["track", encode(&t)]),
        Ok(LoadResult::Search(tracks)) => {
            json!(["search", tracks.iter().map(encode).collect::<Vec<_>>()])
        }
        Ok(LoadResult::Playlist {
            name,
            selected_track,
            tracks,
            ..
        }) => json!([
            "playlist",
            name,
            selected_track,
            tracks.iter().map(encode).collect::<Vec<_>>()
        ]),
        Err(e) => {
            assert_eq!(e.message, sources::LOAD_MESSAGE);
            let mut messages = vec![];
            for s in e.causes {
                if s.contains("Client [") {
                    assert!(s.contains(&format!(
                        "(yts.version: {}) All clients failed to load the item.",
                        youtube::VERSION
                    )));
                }
                messages.extend(
                    s.lines()
                        .filter(|l| l.starts_with("Client ["))
                        .map(str::to_owned),
                );
                for m in [
                    "This is a private video.",
                    "Unable to process youtube watch_videos link",
                ] {
                    if s.contains(m) {
                        messages.push(m.into())
                    }
                }
            }
            json!(["error", e.message, "fault", sources::LOAD_CAUSE, messages])
        }
    }
}

fn scenario(name: &str) {
    fs::write("/work/active", format!("rust/{name}")).expect("scenario");
}
async fn play(
    y: YouTube,
    t: Track,
    user: Option<Value>,
    limit: usize,
) -> Result<(u128, usize, Vec<u8>), TrackError> {
    let (mut on, guard) = Playback::new(Handle::current());
    if let Some(user) = user {
        on = on.with_user_data(Arc::new(user));
    }
    let task = tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        let mut reader = y.open(&t, &on)?;
        if t.position > 0 {
            reader.seek(t.position as u64)?;
        }
        let mut first = 0;
        let mut count = 0;
        let mut packets = Vec::new();
        while count < limit {
            let Some(b) = reader.next_block()? else { break };
            if count == 0 {
                first = start.elapsed().as_nanos()
            }
            if let Block::Opus(p) = b {
                packets.extend((p.len() as u32).to_be_bytes());
                packets.extend(p);
            }
            count += 1;
        }
        Ok((first, count, packets))
    });
    let outcome = tokio::time::timeout(Duration::from_secs(20), task).await;
    drop(guard);
    outcome.expect("bounded playback").expect("track thread")
}

async fn rest(y: &YouTube) {
    for a in [Account::Tv, Account::Vr] {
        assert_eq!(
            y.get_config(a).await.expect("GET"),
            json!({"refreshToken":null})
        )
    }
    scenario("raw");
    let mut stream = y
        .stream(ID, Some(251), Some("android_vr"))
        .await
        .expect("stream");
    let sample = fs::read("/work/tone.webm").expect("fixture");
    assert_eq!(stream.content_type(), "audio/webm");
    assert_eq!(stream.content_length(), sample.len() as u64);
    let mut bytes = Vec::new();
    let mut buf = [0; 8192];
    loop {
        let n = stream.read(&mut buf).await.expect("playback");
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        assert!(bytes.len() <= sample.len());
    }
    assert!(bytes == sample, "REST stream body");
    for (name, client, tag) in [
        ("partial", "ANDROID_VR", None),
        ("unknown", "unknown", None),
        ("itag", "ANDROID_VR", Some(999)),
        ("tv-refused", "TVHTML5", None),
    ] {
        scenario(name);
        let e = y
            .stream(ID, tag, Some(client))
            .await
            .err()
            .expect("rejection");
        assert_eq!(e.status, 400);
        assert_eq!(
            e.message,
            if matches!(name, "unknown" | "tv-refused") {
                "Could not find formats for the requested videoId."
            } else {
                "No formats found with the requested itag."
            }
        );
    }
}
fn directory() -> PathBuf {
    let dir = PathBuf::from("/work/data");
    fs::create_dir_all(&dir).expect("directory");
    for name in ["clients.json", "api.json", "oauth.json"] {
        fs::copy(
            format!("{}/src/youtube/data/{name}", env!("CARGO_MANIFEST_DIR")),
            dir.join(name),
        )
        .expect("data copy");
    }
    for name in ["api.json", "oauth.json", "clients.json"] {
        let path = dir.join(name);
        let mut data: Value =
            serde_json::from_slice(&fs::read(&path).expect("data")).expect("json");
        if name == "api.json" {
            data["blockBytes"] = json!(65536)
        } else if name == "clients.json" {
            data["ANDROID_VR"]["client"]["clientVersion"] = json!("1.2.test");
        } else {
            for key in ["tv", "vr"] {
                data[key]["clientId"] = json!("fake");
                data[key]["clientSecret"] = json!("fake");
            }
        }
        fs::write(path, data.to_string()).expect("write");
    }
    dir
}

async fn failures() {
    let dir = directory();
    let mut opts = options(&["ANDROID_VR"]);
    opts.directory = Some(dir.clone());
    let y = youtube::new(fixture_client(), opts)
        .await
        .expect("external set");
    y.reload().await.expect("replay");
    fs::write(dir.join("clients.json"), "!!(").expect("broken data");
    assert!(y.reload().await.is_err());
    let reference = fs::read("/work/java.opus").expect("Java packets");
    for name in ["refused", "middle", "expired", "unavailable", "cut"] {
        scenario(name);
        let (_, count, data) = play(y.clone(), track(&y).await, None, 600)
            .await
            .expect("resume");
        assert!(
            count > 0 && data == reference,
            "resume {name}, {count} packets"
        );
    }
    {
        scenario("busy");
        y.session().profiles[0].availability.refused();
        // Keep the first load in flight during the second one and its whole playback.
        let mut first = std::pin::pin!(track(&y));
        assert!(futures_util::poll!(&mut first).is_pending());
        let second = track(&y).await;
        // With a track token, opening does not restore the profile before the resume.
        let (_, _, data) = play(
            y.clone(),
            second.clone(),
            Some(json!({"vr-oauth-token":"per-track"})),
            600,
        )
        .await
        .expect("concurrent read");
        assert!(data == reference, "concurrent retry at the byte");
        assert_eq!(first.await, second);
    }

    {
        // The direct profiles are refused. The address only works once restored, and after the ad.
        let mut opts = options(&["ANDROID_VR", "IOS"]);
        opts.backup_clients = youtube::BACKUP.iter().map(ToString::to_string).collect();
        let y = youtube::new(fixture_client(), opts).await.expect("backup");
        scenario("sealed");
        for _ in 0..2 {
            let (first, _, data) = play(y.clone(), track(&y).await, None, 600)
                .await
                .expect("protected address");
            assert!(data == reference, "protected address");
            assert!(first > 1_000_000_000, "{first}");
        }
    }

    async fn pair() -> YouTube {
        let mut opts = options(&["ANDROID_VR", "IOS"]);
        opts.directory = Some(directory());
        youtube::new(fixture_client(), opts)
            .await
            .expect("two clients")
    }
    for name in ["fallback", "switch"] {
        let pair = pair().await;
        scenario(name);
        let (_, count, data) = play(pair.clone(), track(&pair).await, None, 600)
            .await
            .expect("switch");
        assert!(data == reference, "switch {name}, {count} packets");
        scenario(&format!("{name}-next"));
        play(pair.clone(), track(&pair).await, None, 1)
            .await
            .expect("fallback profile");
    }
    let source = pair().await;
    scenario("gate-token");
    play(
        source.clone(),
        track(&source).await,
        Some(json!({"vr-oauth-token":"per-track"})),
        1,
    )
    .await
    .expect("rejection specific to the track");
    for name in ["gate-once", "gate", "gate-next"] {
        scenario(name);
        let (ns, _, _) = play(source.clone(), track(&source).await, None, 1)
            .await
            .expect("rejection");
        println!("{name}: first packet in {:.3} ms", ns as f64 / 1e6);
    }
    scenario("gate-diagnostics");
    let e = load(&source, ID).await.expect_err("error order");
    assert!(e.message.find("[ANDROID_VR]").expect("VR") < e.message.find("[IOS]").expect("IOS"));
    scenario("gate-all");
    let t = track(&source).await;
    let e = play(source.clone(), t, None, 1)
        .await
        .expect_err("two rejections");
    assert!(e.message.find("[ANDROID_VR]").expect("VR") < e.message.find("[IOS]").expect("IOS"));
    scenario("gate-busy");
    let session = source.session();
    let busy = session.profiles[0]
        .availability
        .probe()
        .expect("VR attempt");
    let (_, _, data) = play(
        source.clone(),
        track(&source).await,
        Some(json!({"vr-oauth-token":"per-track"})),
        600,
    )
    .await
    .expect("retry on the deferred profile");
    assert!(data == reference);
    drop(busy);
    scenario("gate-reset");
    play(source.clone(), track(&source).await, None, 1)
        .await
        .expect("all rejected");
    scenario("cross");
    crossover(pair().await).await;
    let pair = pair().await;
    let mut expected = Vec::new();
    for name in ["seek-base", "seek"] {
        scenario(name);
        let mut t = track(&pair).await;
        t.position = 4000;
        let (_, count, data) = play(pair.clone(), t, None, 600)
            .await
            .expect("resume after seek");
        assert!((190..210).contains(&count), "seek {count}");
        if expected.is_empty() {
            expected = data
        } else {
            assert!(data == expected, "bytes after seek")
        }
    }
    scenario("echo");
    let err = play(
        y.clone(),
        track(&y).await,
        Some(json!({"vr-oauth-token":"per-track"})),
        1,
    )
    .await
    .expect_err("reflection");
    assert!(err.message.contains("<redacted>") && !err.message.contains("per-track"));
    for case in ["original", "descriptive"] {
        scenario(case);
        let (_, _, bytes) = play(y.clone(), track(&y).await, None, 600)
            .await
            .expect("original track");
        assert!(bytes == reference);
    }
    for case in ["live", "live-rn"] {
        scenario(case);
        let (_, blocks, _) = play(y.clone(), track(&y).await, None, 600)
            .await
            .expect("direct");
        assert!((60..120).contains(&blocks), "direct {blocks}");
        println!("{case}: Rust read {blocks} AAC blocks");
    }
    scenario("reuse");
    let t = track(&y).await;
    for _ in 0..2 {
        play(y.clone(), t.clone(), None, 1)
            .await
            .expect("anonymous reuse");
    }
    scenario("token");
    let t = track(&y).await;
    play(
        y.clone(),
        t.clone(),
        Some(json!({"vr-oauth-token":"per-track"})),
        1,
    )
    .await
    .expect("token per track");
    directory();
    y.reload().await.expect("invalidate the anonymous cache");
    play(y.clone(), t, None, 1)
        .await
        .expect("no inherited token");
    scenario("oauth");
    y.post_config(Account::Vr, &json!({"refreshToken":"ok"}))
        .await
        .expect("auth");
    assert_eq!(
        y.get_config(Account::Vr).await.expect("renewal")["refreshToken"],
        "refresh-fake"
    );
    let _ = track(&y).await;
    assert_eq!(
        y.exchange_token(Account::Tv, "exchange")
            .await
            .expect("exchange")["token_type"],
        "Bearer"
    );
    assert_eq!(
        y.exchange_token(Account::Tv, "invalid/path")
            .await
            .expect_err("route")
            .status,
        404
    );
    assert_eq!(
        y.get_config(Account::Tv).await.expect("separation")["refreshToken"],
        Value::Null
    );
    assert_eq!(
        y.post_config(Account::Vr, &json!({"refreshToken":"denied"}))
            .await
            .expect_err("rejection")
            .status,
        500
    );
    assert_eq!(
        y.get_config(Account::Vr).await.expect("rejection")["refreshToken"],
        "denied"
    );
    scenario("device");
    y.post_config(
        Account::Tv,
        &json!({"refreshToken":null,"skipInitialization":false}),
    )
    .await
    .expect("device");
    assert!(y.device_prompt(Account::Tv).await.expect("guest").is_some());
    y.reload().await.expect("reread during the connection");
    tokio::time::timeout(Duration::from_secs(4), async {
        while y.device_prompt(Account::Tv).await.expect("wait").is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("code accepted");
    assert_eq!(
        y.get_config(Account::Tv).await.expect("account")["refreshToken"],
        "refresh-fake"
    );
    for case in ["expired_token", "access_denied", "bad-device"] {
        scenario(case);
        y.post_config(
            Account::Vr,
            &json!({"refreshToken":null, "skipInitialization":false}),
        )
        .await
        .expect("VR guest");
        tokio::time::timeout(Duration::from_secs(3), async {
            while y.device_prompt(Account::Vr).await.expect("wait").is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("end of the wait");
        assert_eq!(
            y.get_config(Account::Vr).await.expect("rejection")["refreshToken"],
            Value::Null
        );
    }
    scenario("blocked");
    let t = track(&y).await;
    let (on, guard) = Playback::new(Handle::current());
    let task = tokio::task::spawn_blocking(move || y.open(&t, &on).is_err());
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(guard);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("cancellation")
            .expect("thread")
    );
}

async fn performance() {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for i in 0..6 {
        let y = youtube::new(fixture_client(), options(&PROD))
            .await
            .expect("production");
        for (case, results) in [("denied", &mut before), ("demoted", &mut after)] {
            scenario(&format!("{case}{i}"));
            let (time, count, _) = play(y.clone(), track(&y).await, None, 1)
                .await
                .expect("playback");
            assert_eq!(count, 1);
            if i > 0 {
                results.push(time);
            }
        }
    }
    for (case, mut samples) in [
        ("Double VR rejection", before),
        ("Rejection remembered", after),
    ] {
        samples.sort_unstable();
        println!(
            "{case}, first packet median of {:.3} ms over five starts",
            samples[2] as f64 / 1e6
        );
    }
    for mode in ["cache", "fresh", "prod", "old"] {
        let mut opts = if matches!(mode, "old" | "prod") {
            options(&PROD)
        } else {
            options(&["ANDROID_VR"])
        };
        if mode == "old" {
            // The reference load used TVHTML5_SIMPLY, the player will use VR.
            for name in ["ANDROID_VR", "IOS", "ANDROID_MUSIC", "ANDROID"] {
                opts.client_options
                    .entry(name.into())
                    .or_default()
                    .video_loading = false;
            }
        }
        let y = youtube::new(fixture_client(), opts).await.expect("client");
        let mut timings = String::new();
        for i in 0..6 {
            scenario(&format!("{mode}{i}"));
            let t = track(&y).await;
            let wall = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let (time, count, bytes) = play(y.clone(), t, None, 600).await.expect("playback");
            assert!(
                bytes == fs::read("/work/java.opus").expect("Java packets"),
                "{mode} {count} packets, {} bytes",
                bytes.len()
            );
            timings.push_str(&format!("{time}\t{count}\t{wall}\n"));
        }
        fs::write(format!("/work/{mode}.time"), timings).expect("measurement");
    }
}

// Compare the requests in equal order, then check the playback priority separately.
fn metadata_options(names: &[&str]) -> Options {
    let mut opts = options(names);
    for &name in names {
        opts.client_options.entry(name.into()).or_default().playback = false;
    }
    opts
}

async fn replay() {
    let events = http::journal::Journal::default();
    tracing::subscriber::set_global_default(events.clone()).expect("test log");
    let opts = serde_json::from_value(json!({
        "clients":["unknown","WEB"],
        "remoteCipher":{"url":"https://example.invalid/"},
        "oauth":{"enabled":true, "tv":{}, "vr":{"refreshToken":"refresh-fake"}}
    }))
    .expect("configuration");
    youtube::new(fixture_client(), opts)
        .await
        .expect("startup with the old configuration");
    let mut names = PROD.to_vec();
    names.extend(["MUSIC", "TV"]);
    let client = fixture_client();
    let y = youtube::new(client.clone(), metadata_options(&names))
        .await
        .expect("source");
    let mut sources = sources::Sources::new(
        client,
        sources::Config {
            http: false,
            coalesce: false,
            ..Default::default()
        },
    )
    .expect("registry");
    sources.plugins.push(Box::new(y.clone()));
    let cases: Vec<(String, String)> =
        serde_json::from_slice(&fs::read("/work/cases.json").expect("case")).expect("json");
    let mut records = json!({});
    for (name, id) in cases {
        scenario(&name);
        let outcome = sources.load(&id).await;
        if let Ok(LoadResult::Track(t)) = &outcome {
            assert_eq!(
                sources
                    .decode(&t.encode().expect("encoding"))
                    .expect("decoding"),
                *t
            );
        }
        records[name] = result(outcome);
    }
    fs::write(
        "/work/rust.json",
        serde_json::to_string_pretty(&records).expect("json"),
    )
    .expect("write");
    assert!(y.metrics()[0]["http"].as_u64().unwrap_or_default() > 0);
    let y = youtube::new(fixture_client(), options(&names))
        .await
        .expect("playback");
    scenario("priority-error");
    let e = load(&y, ID).await.expect_err("eight rejections");
    let messages: Vec<_> = e
        .message
        .lines()
        .filter(|l| l.starts_with("Client ["))
        .collect();
    assert_eq!(json!(messages), records["http"][4]);
    scenario("priority-next");
    let _ = track(&y).await;
    scenario("visitor-copy");
    let _ = track(&y).await;
    scenario("empty-post");
    let _ = track(&y).await;
    rest(&y).await;
    scenario("concurrent");
    let y = youtube::new(fixture_client(), options(&["MWEB"]))
        .await
        .expect("sharing");
    let tracks = futures_util::future::join_all((0..8).map(|_| track(&y))).await;
    assert_eq!(tracks.len(), 8);
    let y = youtube::new(fixture_client(), options(&["WEB"]))
        .await
        .expect("web");
    y.post_config(
        Account::Tv,
        &json!({"poToken":"pot-fake","visitorData":"visitor-fake"}),
    )
    .await
    .expect("pot");
    scenario("pot");
    let t = track(&y).await;
    let err = play(y.clone(), t, None, 1)
        .await
        .expect_err("profile without playback");
    assert_eq!(err.message, "This video cannot be played");
    assert_eq!(
        y.stream(ID, None, None)
            .await
            .err()
            .expect("no format")
            .status,
        400
    );
    scenario("pot-copy");
    let e = load(&y, ID).await.expect_err("masked error");
    assert!(e.message.contains("<redacted>") && !e.message.contains("pot-fake"));
    scenario("badjs");
    let y = youtube::new(fixture_client(), metadata_options(&["MWEB", "ANDROID_VR"]))
        .await
        .expect("fallback");
    let _ = futures_util::future::join_all((0..4).map(|_| track(&y))).await;
    assert_eq!(y.metrics()[0]["script"], 4);
    assert_eq!(y.metrics()[0]["alert"], true);
    for name in ["foreign", "redirect", "allowed"] {
        scenario(name);
        let mut opts = metadata_options(&["MWEB", "ANDROID_VR"]);
        if name == "allowed" {
            opts.script_hosts.push("script.test".to_owned());
        }
        let source = youtube::new(fixture_client(), opts)
            .await
            .expect("host list");
        let _ = track(&source).await;
    }
    performance().await;
    failures().await;
    events.check();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "fake YouTube HTTPS and bot 4.3.0 through reference/youtube/check"]
async fn reference() {
    tokio::time::timeout(Duration::from_secs(150), replay())
        .await
        .expect("bounded replay");
}

// A ramp from 300 to 1,100 Hz makes any return to the start audible and measurable.
async fn crossover(y: YouTube) {
    let t = track(&y).await;
    let (on, guard) = Playback::new(Handle::current());
    let player = player::Player::new(Default::default()).expect("player");
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    player.listen(move |event| {
        let _ = tx.try_send(event.clone());
    });
    let item = player::Track::new(Arc::new(t.info.clone()), Default::default(), move || {
        y.open(&t, &on)
    });
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo).expect("Opus");
    let mut packet = [0; player::MAX_PACKET];
    let mut pcm = [0i16; 1920];
    let start = tokio::time::Instant::now();
    let mut tick = start;
    let mut missed = 0;
    let mut signal = Vec::new();
    let mut positions = Vec::new();
    let mut finished = false;
    player.play(item.with_guard(guard)).expect("set");
    loop {
        assert!(start.elapsed() < Duration::from_secs(16), "endless read");
        if let Some((n, time)) = player.provide(&mut packet) {
            assert_eq!(
                decoder
                    .decode(&packet[..n], &mut pcm, false)
                    .expect("decoding"),
                960
            );
            signal.extend(pcm.iter().step_by(2).copied());
            positions.push(time);
            if positions.len() == 1 {
                tick = tokio::time::Instant::now();
            }
        } else if !positions.is_empty() && player.status().track.is_some() {
            eprintln!("wait at packet {}", positions.len());
            missed += 1;
        }
        if let Ok(event) = rx.try_recv() {
            match event {
                player::Event::Start(_) => {}
                player::Event::End(_, player::EndReason::Finished) => finished = true,
                _ => panic!("switch interrupted {event:?}"),
            }
        }
        // The event precedes the last packets kept for the voice queue.
        if finished && player.status().buffered == 0 {
            break;
        }
        tick += Duration::from_millis(if positions.is_empty() { 1 } else { 20 });
        tokio::time::sleep_until(tick).await;
    }
    let jumps: Vec<_> = positions
        .windows(2)
        .filter(|pair| pair[1] < pair[0] || pair[1] > pair[0] + 20)
        .collect();
    let mut max_error = 0;
    for (i, samples) in signal.as_chunks::<4800>().0.iter().enumerate() {
        // A hysteresis keeps quantization noise from counting several zero crossings.
        let mut rising = false;
        let mut hz = 0usize;
        for &s in samples {
            if s < -500 {
                rising = true;
            }
            if rising && s > 500 {
                rising = false;
                hz += 10;
            }
        }
        if hz.abs_diff(305 + 10 * i) > 35 {
            eprintln!("frequency at tenth {i}: {hz} Hz");
        }
        max_error = max_error.max(hz.abs_diff(305 + 10 * i));
    }
    println!(
        "Opus → AAC 44.1 kHz, {} packets, end {:?} ms, missed {missed}, breaks {jumps:?}, maximum error {max_error} Hz",
        positions.len(),
        positions.last()
    );
    assert!((399..=403).contains(&positions.len()));
    assert_eq!(missed, 0);
    assert!(max_error <= 45, "shifted signal");
    assert!(jumps.is_empty(), "player clock");
}
