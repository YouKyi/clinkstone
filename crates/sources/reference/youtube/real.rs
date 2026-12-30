//! Voluntary public test. No body, token, site message or URL in the trace.
use super::*;
use player::{EndReason, Event, Player};
use std::sync::mpsc;

// The Time Machine, version 7 from LibriVox. We never play the result of a search.
const BOOK: &str = "LlRS-4Ad10Q";
const PRODUCTION: [&str; 8] = [
    "TVHTML5_SIMPLY",
    "MWEB",
    "WEB",
    "ANDROID_VR",
    "WEBEMBEDDED",
    "IOS",
    "ANDROID_MUSIC",
    "ANDROID",
];

fn observe(label: &str, position: u64, req: &Request, status: Option<u16>) {
    let Ok(url) = Url::parse(&req.url) else {
        return;
    };
    let route = url
        .path()
        .rsplit('/')
        .next()
        .filter(|r| {
            matches!(
                *r,
                "player" | "search" | "visitor_id" | "base.js" | "videoplayback"
            )
        })
        .unwrap_or("page");
    let range = url
        .query_pairs()
        .find(|(k, _)| k == "range")
        .map(|(_, v)| v.into_owned())
        .filter(|v| v.len() < 48 && v.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
    let body = serde_json::from_slice::<Value>(&req.body).unwrap_or_default();
    let client = body["context"]["client"]["clientName"]
        .as_str()
        .filter(|v| config::NAMES.contains(v))
        .unwrap_or("-");
    eprintln!(
        "{label} t={position} ms {route} client={client} range={} HTTP={}",
        range.as_deref().unwrap_or("-"),
        status.unwrap_or(0)
    );
}

async fn run(label: &'static str, clients: &[&str], long: bool) -> bool {
    let position = Arc::new(AtomicU64::default());
    let last = position.clone();
    let client = Client::new(
        crate::tls_roots().expect("CA"),
        http::Config {
            observe: Some(Arc::new(move |req, status| {
                observe(label, last.load(Ordering::Relaxed), req, status)
            })),
            ..Default::default()
        },
    );
    let y = new(
        client,
        Options {
            clients: Some(clients.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        },
    )
    .await
    .expect("source");
    let mut search_ok = true;
    if !long {
        let n = match y
            .load(&Reference::new("ytsearch:time machine audiobook"))
            .await
        {
            Ok(Some(Item::Result(LoadResult::Search(items)))) => items.len(),
            _ => 0,
        };
        search_ok = n > 0;
        eprintln!("{label} search={n}");
    }
    let Ok(Some(Item::Result(LoadResult::Track(t)))) = y.load(&Reference::new(BOOK)).await else {
        eprintln!("{label} loading failed, counters={}", y.metrics());
        return false;
    };
    eprintln!("{label} duration={} ms", t.info.length);
    if t.info.length <= 600_000 || t.info.is_stream {
        return false;
    }
    let player = Player::new(Default::default()).expect("player");
    let (tx, rx) = mpsc::sync_channel(16);
    player.listen(move |event| {
        let _ = tx.try_send(event.clone());
    });
    let (on, guard) = Playback::new(tokio::runtime::Handle::current());
    let source = y.clone();
    let item = player::Track::new(Arc::new(t.info.clone()), Default::default(), move || {
        source.open(&t, &on)
    })
    .with_guard(guard);
    let mut packet = [0; player::MAX_PACKET];
    let mut frames = 0;
    let mut missed = 0;
    let mut waiting = 0;
    let mut target = None;
    let mut jumped = false;
    let start = Instant::now();
    player.play(item).expect("playback");
    let mut clock = start;
    let mut ok = true;
    let mut ended = None;
    loop {
        while let Ok(event) = rx.try_recv() {
            match event {
                Event::End(p, reason) => ended = Some((p, reason)),
                Event::Exception(p, _) | Event::Stuck(p, _) => {
                    eprintln!("{label} failure or stall at {} ms", p.position);
                    ok = false;
                }
                Event::Start(_) | Event::Marker(..) => {}
            }
        }
        if let Some((ref p, reason)) = ended
            && player.status().buffered == 0
        {
            eprintln!(
                "{label} end={reason:?} position={} ms packets={frames} missed={missed} seek_wait={waiting} time={:?} counters={}",
                p.position,
                start.elapsed(),
                y.metrics()
            );
            return ok
                && search_ok
                && if long {
                    jumped && reason == EndReason::Finished
                } else {
                    frames == 500 && reason == EndReason::Stopped
                };
        }
        if let Some((_, ms)) = player.provide(&mut packet) {
            position.store(ms, Ordering::Relaxed);
            if frames == 0 {
                eprintln!("{label} first packet={:?}", start.elapsed());
                clock = Instant::now();
            }
            if !jumped && target.is_some_and(|t| ms + 100 >= t) {
                jumped = true;
                eprintln!("{label} resume at {ms} ms");
            }
            frames += 1;
            if long && frames == 9000 {
                let Some(t) = player.status().track else {
                    return false;
                };
                let end = t.duration - 10_000;
                target = Some(end as u64);
                eprintln!(
                    "{label} seek from {ms} to {end} ms after {:?}, missed={missed}",
                    start.elapsed()
                );
                player.seek(end);
            } else if !long && frames == 500 {
                player.stop();
            }
        } else if frames > 0 && player.status().track.is_some() {
            if target.is_some() && !jumped {
                waiting += 1;
            } else {
                missed += 1;
            }
        }
        clock += Duration::from_millis(if frames == 0 { 1 } else { 20 });
        tokio::time::sleep_until(clock).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Deliberate public access through reference/youtube/real"]
async fn public_book() {
    if std::env::var("YT_REAL").as_deref() != Ok("1") {
        return;
    }
    let (vr, ios) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(255), run("VR", &["ANDROID_VR"], true)),
        tokio::time::timeout(Duration::from_secs(255), run("IOS", &["IOS"], true)),
    );
    if std::env::var("YT_REAL_LONG_ONLY").as_deref() == Ok("1") {
        eprintln!("VR={vr:?} IOS={ios:?}");
        assert!(matches!((vr, ios), (Ok(true), Ok(true))));
        return;
    }
    let prod = tokio::time::timeout(Duration::from_secs(90), run("PROD", &PRODUCTION, false)).await;
    eprintln!("VR={vr:?} IOS={ios:?} PROD={prod:?}");
    assert!(matches!((vr, ios, prod), (Ok(true), Ok(true), Ok(true))));
}

/// Real starts, source kept from one track to the next as in production.
/// YT_REAL_IDS: free videos, separated by commas. YT_REAL_CLIENTS: a single list of profiles instead of the two below.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Deliberate public access through reference/youtube/real"]
async fn public_starts() {
    if std::env::var("YT_REAL").as_deref() != Ok("1") {
        return;
    }
    let ids = std::env::var("YT_REAL_IDS").unwrap_or_else(|_| BOOK.into());
    let ids: Vec<_> = ids.split(',').collect();
    let only = std::env::var("YT_REAL_CLIENTS").ok();
    let sets = match only.as_deref() {
        Some(list) => vec![(list, list.split(',').collect())],
        None => vec![("IOS", vec!["IOS"]), ("PROD", PRODUCTION.to_vec())],
    };
    for (label, clients) in sets {
        let y = new(
            Client::new(crate::tls_roots().expect("CA"), Default::default()),
            Options {
                clients: Some(clients.iter().map(|s| s.to_string()).collect()),
                // An explicit list is tried alone: a backup would hide its failures.
                backup_clients: BACKUP
                    .iter()
                    .filter(|_| only.is_none())
                    .map(ToString::to_string)
                    .collect(),
                ..Default::default()
            },
        )
        .await
        .expect("source");
        for i in 0..8 {
            let start = Instant::now();
            let Ok(Some(Item::Result(LoadResult::Track(t)))) =
                y.load(&Reference::new(ids[i % ids.len()])).await
            else {
                eprintln!("Rust {label} {i} load FAILED");
                continue;
            };
            let loaded = start.elapsed().as_millis();
            let player = Player::new(Default::default()).expect("player");
            let (on, guard) = Playback::new(tokio::runtime::Handle::current());
            let source = y.clone();
            let info = Arc::new(t.info.clone());
            let start = Instant::now();
            player
                .play(
                    player::Track::new(info, Default::default(), move || source.open(&t, &on))
                        .with_guard(guard),
                )
                .expect("playback");
            let mut packet = [0; player::MAX_PACKET];
            let first = loop {
                if player.provide(&mut packet).is_some() {
                    break start.elapsed().as_millis().to_string();
                }
                if player.status().track.is_none() || start.elapsed().as_secs() > 12 {
                    break "FAILED".into();
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            };
            eprintln!("Rust {label} {i} {loaded} {first}");
            player.stop();
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
    }
}

// The second book is The War of the Worlds, version 5 from LibriVox.
const BOOKS: [&str; 2] = [BOOK, "Cyu6on6oLQU"];

async fn sample(y: &YouTube, id: &str) -> (usize, u128) {
    let Ok(Some(Item::Result(LoadResult::Track(t)))) = y.load(&Reference::new(id)).await else {
        return (0, 0);
    };
    let player = Player::new(Default::default()).expect("player");
    let ended = Arc::new(AtomicBool::new(false));
    let finished = ended.clone();
    player.listen(move |event| {
        if matches!(event, Event::End(..)) {
            finished.store(true, Ordering::Release);
        }
    });
    let (on, guard) = Playback::new(tokio::runtime::Handle::current());
    let source = y.clone();
    let item = player::Track::new(Arc::new(t.info.clone()), Default::default(), move || {
        source.open(&t, &on)
    })
    .with_guard(guard);
    let mut packet = [0; player::MAX_PACKET];
    let mut frames = 0;
    let mut first = 0;
    let start = Instant::now();
    player.play(item).expect("playback");
    while frames < 500 {
        if player.provide(&mut packet).is_some() {
            if frames == 0 {
                first = start.elapsed().as_micros();
            }
            frames += 1;
        } else if ended.load(Ordering::Acquire) && player.status().buffered == 0 {
            break;
        } else {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    player.stop();
    (frames, first)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Deliberate public comparison through reference/youtube/real"]
async fn comparison() {
    if std::env::var("YT_COMPARE").as_deref() != Ok("1") {
        return;
    }
    tokio::time::timeout(Duration::from_secs(119), compare())
        .await
        .expect("comparison timeout");
}

async fn compare() {
    use std::fs;
    let mut specs: Vec<_> = config::NAMES.iter().map(std::slice::from_ref).collect();
    specs.push(&PRODUCTION);
    let cases: String = specs
        .iter()
        .map(|names| format!("{} {}\n", names.join(","), BOOKS.join(" ")))
        .collect();
    fs::write("/work/cases", cases).expect("scenarios");
    fs::write("/work/rust.0", "ready").expect("start");
    let mut step = 0;
    for names in specs {
        let response = Arc::new(std::sync::Mutex::new((0, 0, 0u32)));
        let last = response.clone();
        let client = Client::new(
            crate::tls_roots().expect("CA"),
            http::Config {
                observe: Some(Arc::new(move |r, code| {
                    if let Ok(url) = format::media_url(&r.url) {
                        let itag = url
                            .query_pairs()
                            .find(|(k, _)| k == "itag")
                            .and_then(|(_, v)| v.parse::<u16>().ok());
                        let mut observation = last.lock().expect("observation");
                        observation.0 = itag.unwrap_or(0);
                        observation.1 = code.unwrap_or(0);
                        observation.2 += u32::from(code == Some(403));
                    }
                })),
                ..Default::default()
            },
        );
        let y = new(
            client,
            Options {
                clients: Some(names.iter().map(|s| s.to_string()).collect()),
                ..Default::default()
            },
        )
        .await
        .expect("source");
        for book in BOOKS {
            step += 1;
            let go = format!("/work/go.{step}");
            while !std::path::Path::new(&go).exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            *response.lock().expect("observation") = (0, 0, 0);
            let (n, us) = if y.session().profiles.iter().any(Profile::playable) {
                tokio::time::timeout(Duration::from_secs(12), sample(&y, book))
                    .await
                    .unwrap_or_default()
            } else {
                (0, 0)
            };
            let (itag, status, denied) = *response.lock().expect("observation");
            fs::write(
                "/work/rust.tmp",
                format!("{itag} {status} {n} {us} {denied}"),
            )
            .expect("measurement");
            fs::rename("/work/rust.tmp", format!("/work/rust.{step}")).expect("publication");
        }
    }
}
