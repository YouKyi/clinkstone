//! Synthetic AAC served by outage.py on the bench's isolated network.
use super::*;
use player::{Event, Player};
use std::{fs, path::Path, sync::mpsc};
use tokio::time::{sleep, sleep_until, timeout};

fn memory() {
    let field = |path, key: &str| {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    println!(
        "KiB current={} sock={} RssAnon={}",
        field("/sys/fs/cgroup/memory.current", "") / 1024,
        field("/sys/fs/cgroup/memory.stat", "sock ") / 1024,
        field("/proc/self/status", "RssAnon:")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "fake YouTube HTTPS with outage.py"]
async fn files() {
    timeout(Duration::from_secs(70), run()).await.unwrap();
}

async fn run() {
    let case = std::env::var("LVRS_CASE").unwrap();
    let quiet = case.starts_with("quiet");
    let compare = quiet || matches!(case.as_str(), "cut" | "flaky");
    let permanent = matches!(case.as_str(), "denied" | "offline");
    let count = match case.as_str() {
        "burst" | "memory25" => 25,
        _ if case.ends_with("x25") => 26,
        _ if compare => 2,
        _ => 1,
    };
    let mut config = http::Config {
        allowed_hosts: [
            "youtubei.googleapis.com",
            "www.youtube.com",
            "rr.googlevideo.com",
        ]
        .map(String::from)
        .into(),
        source: "youtube",
        ..Default::default()
    };
    if case == "quiet12" {
        config.timeouts.socket = Duration::from_secs(25);
    }
    let yt = new(
        Client::new(crate::tls_roots().unwrap(), config),
        Options {
            clients: Some(
                [
                    "TVHTML5_SIMPLY",
                    "MWEB",
                    "WEB",
                    "ANDROID_VR",
                    "WEBEMBEDDED",
                    "IOS",
                    "ANDROID_MUSIC",
                    "ANDROID",
                ]
                .map(String::from)
                .into(),
            ),
            frame_buffer_duration_ms: 5000,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (tx, rx) = mpsc::sync_channel(256);
    let start = Instant::now();
    let mut players = vec![];
    let mut reports = vec![];
    for i in 1..=count {
        let t = Track {
            info: TrackInfo {
                identifier: format!("{i:011}"),
                title: "test".into(),
                author: "test".into(),
                length: 120_000,
                is_stream: false,
                uri: None,
                artwork_url: None,
                isrc: None,
            },
            source_name: "youtube".into(),
            source_data: vec![],
            position: 0,
        };
        let p = Player::new(Default::default()).unwrap();
        let tx = tx.clone();
        p.listen(move |event| {
            tx.try_send((start.elapsed(), event.clone())).unwrap();
        });
        let (on, guard) = Playback::new(tokio::runtime::Handle::current());
        let source = yt.clone();
        let report = (quiet || case == "offline" || case == "flaky")
            .then(|| Arc::new(crate::PlaybackStats::default()));
        if let Some(stats) = &report {
            reports.push(stats.clone());
        }
        p.play(
            player::Track::new(Arc::new(t.info.clone()), Default::default(), move || {
                if let Some(stats) = &report {
                    crate::CHECK.sync_scope(stats.clone(), || source.open(&t, &on))
                } else {
                    source.open(&t, &on)
                }
            })
            .with_guard(guard),
        )
        .unwrap();
        players.push(p);
    }
    let mut first = None;
    while players.iter().any(|p| p.status().buffered < 5) {
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "{:?}",
            rx.try_iter().collect::<Vec<_>>()
        );
        sleep(Duration::from_millis(2)).await;
    }
    println!("ready {:?}", start.elapsed());
    let mut decoders: Vec<_> = (0..count)
        .map(|_| opus::Decoder::new(48000, opus::Channels::Stereo).unwrap())
        .collect();
    let mut tick = Instant::now();
    let mut frames = 0;
    let mut errors = 0;
    let mut moved = false;
    let mut holes = 0;
    loop {
        if matches!(case.as_str(), "stop" | "seek")
            && !moved
            && Path::new("/probe/refused").exists()
        {
            moved = true;
            if case == "stop" {
                players[0].stop();
                sleep(Duration::from_secs(2)).await;
                break;
            }
            players[0].seek(90_000);
        }
        let mut reference = [0i16; 1920];
        for (i, p) in players.iter().enumerate() {
            let mut packet = [0; player::MAX_PACKET];
            if let Some((n, ms)) = p.provide(&mut packet) {
                first.get_or_insert(start.elapsed());
                if i == 0 {
                    frames += 1;
                }
                if compare {
                    let mut pcm = [0i16; 1920];
                    assert_eq!(
                        decoders[i].decode(&packet[..n], &mut pcm, false).unwrap(),
                        960
                    );
                    if i == 0 {
                        reference = pcm;
                    } else {
                        assert!(pcm == reference, "PCM of player {i} at {ms} ms");
                    }
                }
            } else if compare || p.status().track.is_some() && !moved {
                if permanent && holes == 0 {
                    assert!(frames >= if case == "offline" { 1390 } else { 1200 });
                }
                holes += 1;
            }
        }
        for (at, event) in rx.try_iter() {
            if let Event::Exception(_, e) = event {
                errors += 1;
                println!("exception at {at:?} after {frames} frames: {:?}", e.reason);
                if case == "offline" {
                    assert_eq!(e.reason, Some(Reason::Network));
                    assert!((1390..=1490).contains(&frames));
                    assert!((54..=60).contains(&at.as_secs()));
                } else {
                    assert!(matches!(case.as_str(), "denied" | "private"));
                    assert_eq!(e.reason, Some(Reason::Denied));
                    assert!((1200..=1250).contains(&frames));
                    if case == "private" {
                        assert!((24..=26).contains(&at.as_secs()));
                    }
                }
            }
        }
        if case.starts_with("memory") && frames == 250 {
            memory();
            break;
        }
        if case == "burst" && frames == 420 {
            break;
        }
        if compare && frames == 1550 {
            break;
        }
        if moved
            && players[0]
                .status()
                .track
                .is_some_and(|t| t.position > 91_000)
        {
            break;
        }
        if players.iter().all(|p| p.status().track.is_none()) {
            break;
        }
        tick += Duration::from_millis(20);
        sleep_until(tick).await;
    }
    println!("{case} first={first:?} frames={frames} holes={holes} errors={errors}");
    assert_eq!(errors, usize::from(permanent || case == "private"));
    if !permanent {
        assert_eq!(holes, 0);
    }
    if matches!(case.as_str(), "seek" | "stop") {
        assert!(moved);
    }
    if compare {
        assert_eq!(frames, 1550);
    }
    for (i, stats) in reports.iter().enumerate() {
        let events = stats.interruptions.lock().unwrap();
        if case.starts_with("quiet8") || case == "quiet12" || compare && i == count - 1 {
            assert!(events.is_empty(), "{events:?}");
            continue;
        }
        assert_eq!(events.len(), 1, "{events:?}");
        let event = &events[0];
        if case == "flaky" {
            assert_eq!(event["status"], 503);
        } else {
            assert_eq!(event["cause"], "timeout");
            assert!(event["status"].is_null());
        }
        if case == "offline" {
            assert_eq!(event["outcome"], "failed");
            assert!((44_900..=46_000).contains(&event["durationMs"].as_u64().unwrap()));
        } else {
            assert_eq!(event["outcome"], "success");
        }
    }
    for p in players {
        p.stop();
    }
    if !case.starts_with("memory") {
        let mut attempts = vec![vec![]; count];
        for line in fs::read_to_string("/probe/attempts").unwrap().lines() {
            let values = line
                .split_whitespace()
                .map(|s| s.parse::<usize>().unwrap())
                .collect::<Vec<_>>();
            let [id, n, version, offset, at] = values[..] else {
                panic!("unreadable attempt")
            };
            assert_eq!(version, n);
            let cut = if quiet || case == "offline" {
                490000
            } else {
                420000
            };
            assert_eq!(offset, cut);
            attempts[id - 1].push(at);
        }
        let n = attempts[0].len();
        match case.as_str() {
            "cut" | "flaky" => assert_eq!(n, 3),
            "denied" | "offline" => assert!((4..=12).contains(&n)),
            "quiet8" | "quiet8x25" | "quiet12" => assert!(attempts.iter().all(Vec::is_empty)),
            "quiet20" | "quiet20x25" => {
                assert!(attempts[count - 1].is_empty());
                assert!(
                    attempts[..count - 1]
                        .iter()
                        .all(|v| (3..=12).contains(&v.len()))
                );
            }
            "private" => assert_eq!(n, 1),
            "stop" | "seek" => assert!((1..=2).contains(&n)),
            "burst" => {
                assert!(attempts.iter().all(|v| v.len() == 3));
                for round in 0..3 {
                    let times = attempts.iter().map(|a| a[round]);
                    let span = times.clone().max().unwrap() - times.min().unwrap();
                    println!("run {round} spread over {} ms", span / 1_000_000);
                    assert!(span >= 150_000_000);
                }
            }
            _ => panic!("unknown case"),
        }
    }
}
