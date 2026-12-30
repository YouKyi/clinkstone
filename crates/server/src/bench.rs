//! Local sizing, without loading the configuration or opening a gateway.
use crate::{metrics::clock_ticks, stats};
use player::{
    Player, Track,
    filters::{Filters, LowPass},
};
use serde_json::{Value, json};
use std::{
    io::Cursor,
    net::UdpSocket,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};
use voice::Loopback;

const OPUS: &[u8] = include_bytes!("samples/tone.ogg");
const AAC: &[u8] = include_bytes!("samples/tone.aac");
const _: () = assert!(OPUS.len() + AAC.len() <= 65536);
const MS: Duration = Duration::from_millis(1);
const CASES: [&str; 3] = ["opus", "aac", "aacFilters"];
const DIRECT: &[usize] = &[1, 25, 50, 80, 120, 160, 220, 300, 400, 530, 700, 930, 1024];
const ENCODE: &[usize] = &[1, 8, 16, 25, 32, 40, 50, 64, 80, 100, 125, 160, 200];

fn room(
    port: u16,
    case: &str,
    data: Arc<[u8]>,
    empty: Arc<AtomicUsize>,
) -> Result<Loopback, Box<dyn std::error::Error>> {
    let player = Player::new(Default::default())?;
    if case == "aacFilters" {
        player.set_filters(Filters {
            equalizer: Some(Filters::bands([(2, 0.2)])?),
            rotation_hz: Some(0.2),
            low_pass: Some(LowPass { smoothing: 5. }),
            ..Default::default()
        })?;
    }
    let probe = if case == "opus" { "ogg" } else { "adts" };
    let info = track::TrackInfo {
        identifier: case.into(),
        author: String::new(),
        title: String::new(),
        length: track::UNKNOWN_LENGTH,
        is_stream: true,
        uri: None,
        artwork_url: None,
        isrc: None,
    };
    player.play(Track::new(Arc::new(info), Default::default(), move || {
        media::open(probe, Cursor::new(data))
    }))?;
    Ok(Loopback::new(port, move |packet| {
        player.try_provide(packet).map(|frame| match frame {
            Some((size, _)) => size,
            None => {
                empty.fetch_add(1, Relaxed);
                0
            }
        })
    })?)
}

fn headroom() -> bool {
    // Keep enough to finish the batch of eight openings in progress and release the players.
    for (resource, margin) in [("memory", 32 << 20), ("pids", 12)] {
        let path = format!("/sys/fs/cgroup/{resource}");
        if let Ok(limit) = stats::read(&format!("{path}.max")).trim().parse::<u64>()
            && let Ok(used) = stats::read(&format!("{path}.current"))
                .trim()
                .parse::<u64>()
            && limit.saturating_sub(used) < margin
        {
            return false;
        }
    }
    stats::memory("/proc/meminfo", "MemAvailable:") >= 32 << 20
}

struct Level {
    rooms: usize,
    cpu: f64,
    rss: u64,
    lower_bound: bool,
}

async fn measure(case: &str) -> Option<Level> {
    let idle = stats::Cpu::sample(None);
    sleep(400 * MS).await;
    if stats::Cpu::sample(Some(&idle)).overloaded() || !headroom() {
        return None;
    }
    let sink = UdpSocket::bind("127.0.0.1:0").ok()?;
    let port = sink.local_addr().ok()?.port();
    // Ogg accepts chained streams, ADTS concatenation. A single copy per case.
    let sample = if case == "opus" { OPUS } else { AAC };
    let data: Arc<[u8]> = sample.repeat(16).into();
    let empty = Arc::new(AtomicUsize::new(0));
    let mut rooms = Vec::new();
    let mut held = Vec::new();
    let mut lower_bound = true;
    let steps = if case == "opus" { DIRECT } else { ENCODE };
    'ramp: for &goal in steps {
        while rooms.len() < goal {
            if rooms.len().is_multiple_of(8) {
                tokio::task::yield_now().await;
                if !headroom() {
                    break 'ramp;
                }
            }
            let Ok(r) = room(port, case, data.clone(), empty.clone()) else {
                break 'ramp;
            };
            rooms.push(r);
        }
        if window(&rooms, &empty, 600 * MS).await?.missed {
            lower_bound = false;
            break;
        }
        held.push(goal);
    }
    // A full reserve can hide a shortfall on the short window.
    while let Some(n) = held.pop() {
        rooms.truncate(n);
        let result = window(&rooms, &empty, 2500 * MS).await?;
        if !result.missed {
            return Some(Level {
                rooms: n,
                cpu: result.cpu,
                rss: stats::memory("/proc/self/status", "VmRSS:"),
                lower_bound,
            });
        }
        lower_bound = false;
    }
    None
}

struct Window {
    missed: bool,
    cpu: f64,
}

async fn window(rooms: &[Loopback], empty: &AtomicUsize, duration: Duration) -> Option<Window> {
    // The opening and the first fill are not part of the steady state.
    sleep(400 * MS).await;
    let before: Vec<_> = rooms.iter().map(Loopback::sent).collect();
    let host = stats::Cpu::sample(None);
    let ticks = stats::process_ticks();
    empty.store(0, Relaxed);
    let from = Instant::now();
    sleep(duration).await;
    let elapsed = from.elapsed();
    let used = stats::process_ticks().saturating_sub(ticks);
    // A window edge can cut a frame. An empty queue is always a shortfall.
    let expected = (elapsed.as_millis() / 20) as u64;
    let ok = empty.load(Relaxed) == 0
        && rooms
            .iter()
            .zip(before)
            .all(|(r, n)| r.sent().saturating_sub(n) + 1 >= expected);
    if stats::Cpu::sample(Some(&host)).overloaded() {
        return None;
    }
    Some(Window {
        missed: !ok,
        cpu: 100. * used as f64 / clock_ticks() / elapsed.as_secs_f64(),
    })
}

async fn report(machine: bool) {
    let mut out = json!({"discordNetworkTested":false});
    for (case, name) in CASES
        .into_iter()
        .zip(["Opus direct", "AAC", "AAC with filters"])
    {
        let result = timeout(19_000 * MS, measure(case)).await.ok().flatten();
        if let Some(level) = result {
            out[case] = json!({"rooms":level.rooms,"cpuPercent":level.cpu,
                "rssBytes":level.rss,"lowerBound":level.lower_bound});
            if !machine {
                let min = if level.lower_bound { "at least " } else { "" };
                println!(
                    "{name}: {min}{} voice channels, CPU {:.1}% of one core, RSS {:.1} MiB",
                    level.rooms,
                    level.cpu,
                    level.rss as f64 / 1048576.
                );
            }
        } else {
            out[case] = Value::Null;
            if !machine {
                println!("{name}: undetermined");
            }
        }
    }
    if machine {
        println!("{out}");
    } else {
        println!("Local UDP only. Discord network not tested.");
    }
}

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(2);
    let machine = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--json" => true,
        _ => return Err("Usage: clinkstone bench [--json]".into()),
    };
    tokio::select! {
        _ = report(machine) => (),
        signal = tokio::signal::ctrl_c() => signal?,
    }
    Ok(())
}

#[test]
fn chained_samples() {
    for (probe, bytes) in [("ogg", OPUS), ("adts", AAC)] {
        let mut reader = media::open(probe, Cursor::new(bytes.repeat(2))).expect("open");
        for _ in 0..120 {
            let block = reader.next_block().expect("playback").expect("audio");
            assert_eq!(matches!(block, media::Block::Opus(_)), probe == "ogg");
        }
    }
}
