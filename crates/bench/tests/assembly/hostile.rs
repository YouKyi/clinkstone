//! Hostile load against the image while ten players are playing. Run by tools/bench hostile.
use super::*;
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::Write,
    sync::atomic,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::watch,
};

const PLAYERS: usize = 10;
const PHASE: Duration = Duration::from_secs(7);
/// A normal client gives up after this timeout.
const PATIENCE: Duration = Duration::from_secs(5);
/// Witness thread lag beyond which a phase says nothing about the server, and maximum attempts.
pub(super) const MAX_NOISE: f64 = 40.;
pub(super) const TRIES: usize = 6;

static TRACK: std::sync::OnceLock<String> = std::sync::OnceLock::new();
/// Address resolved once. Three thousand resolutions at once make Docker's DNS lose
/// responses, and the normal client waited five seconds through no fault of the server.
static SERVER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
fn server_address() -> &'static str {
    SERVER.get().map_or(RUST, String::as_str)
}

type Stop = watch::Receiver<bool>;

/// Server cgroup counters, socket buffers included.
pub(super) fn cgroup(file: &str) -> Result<BTreeMap<String, u64>> {
    counters(&env::var("LVRS_CGROUP")?, file)
}
fn counters(dir: &str, file: &str) -> Result<BTreeMap<String, u64>> {
    Ok(fs::read_to_string(format!("{dir}/{file}"))?
        .lines()
        .filter_map(|s| {
            let (k, v) = s.rsplit_once(' ').unwrap_or(("", s));
            Some((k.to_owned(), v.parse().ok()?))
        })
        .collect())
}
/// Milliseconds of waiting imposed on the bench: beyond a few, it skews the intervals.
fn own_throttling() -> Result<u64> {
    let path = fs::read_to_string("/proc/self/cgroup")?;
    let path = path.trim().strip_prefix("0::").context("cgroup v2")?;
    Ok(counters(&format!("/sys/fs/cgroup{path}"), "cpu.stat")?["throttled_usec"] / 1000)
}
/// Memory the kernel cannot reclaim: without the file cache.
fn memory() -> Result<f64> {
    let used = cgroup("memory.current")?[""];
    let stat = cgroup("memory.stat")?;
    Ok(used.saturating_sub(stat["file"]) as f64 / f64::from(1 << 20))
}

async fn connect() -> Option<TcpStream> {
    timeout(PATIENCE, TcpStream::connect(server_address()))
        .await
        .ok()?
        .ok()
}
/// Reads until the server closes or the phase ends.
async fn drain(tcp: &mut TcpStream) {
    let mut data = [0; 4096];
    while tcp.read(&mut data).await.is_ok_and(|n| n != 0) {}
}
fn head(line: &str, password: bool) -> Result<String> {
    let password = if password {
        format!("Authorization: {}\r\n", env::var(PASSWORD)?)
    } else {
        String::new()
    };
    Ok(format!("{line} HTTP/1.1\r\nHost: {RUST}\r\n{password}"))
}
fn frame(kind: u8, flags: u8, stream: u32, data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes()[1..].to_vec();
    out.extend([kind, flags]);
    out.extend(stream.to_be_bytes());
    out.extend(data);
    out
}
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0";
/// GET http://a/version, without Huffman or dynamic table.
const HEADERS: &[u8] = b"\x82\x86\x04\x08/version\x01\x01a";

/// A hostile connection. It is relaunched until the phase ends.
async fn attack(name: &str, id: usize) -> Result<()> {
    let Some(mut tcp) = connect().await else {
        return Ok(());
    };
    match name {
        // Rejected requests, back to back on each connection.
        "no-password" => {
            let path = [
                "/v4/info",
                "/v4/websocket",
                "/v4/loadtracks?identifier=a",
                "/a",
            ][id % 4];
            let req = head(&format!("GET {path}"), false)? + "\r\n";
            let mut data = [0; 4096];
            loop {
                tcp.write_all(req.as_bytes()).await?;
                if tcp.read(&mut data).await? == 0 {
                    return Ok(());
                }
            }
        }
        // One byte per second, in the headers or in the body.
        "slow" => {
            let req = if id.is_multiple_of(2) {
                head("GET /version", false)?
            } else {
                head("POST /v4/decodetracks", false)? + "Content-Length: 9999\r\n\r\n"
            };
            tcp.write_all(req.as_bytes()).await?;
            loop {
                sleep(1000 * MS).await;
                tcp.write_all(b"a").await?;
            }
        }
        // Nothing is sent.
        "connections" => drain(&mut tcp).await,
        "headers" => {
            tcp.write_all(head("GET /version", false)?.as_bytes())
                .await?;
            let line = if id.is_multiple_of(2) {
                "a: b\r\n".repeat(2000)
            } else {
                "a".repeat(12000)
            };
            loop {
                tcp.write_all(line.as_bytes()).await?;
            }
        }
        // Endless bodies then expensive JSON, without and then with password.
        "body" => {
            let req = head("POST /v4/decodetracks", false)?
                + "Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
            tcp.write_all(req.as_bytes()).await?;
            let chunk = format!("10000\r\n{}\r\n", "[],".repeat(21846).split_at(65536).0);
            loop {
                tcp.write_all(chunk.as_bytes()).await?;
            }
        }
        "authenticated-body" | "tracks" => {
            let size = 16 << 20;
            let req = head("POST /v4/decodetracks", true)?
                + &format!("Content-Type: application/json\r\nContent-Length: {size}\r\n\r\n");
            tcp.write_all(req.as_bytes()).await?;
            // The smallest entry repeated: empty lists, or valid tracks that are almost empty.
            let item = if name == "tracks" {
                format!("\"{}\",", TRACK.get().context("track")?)
            } else {
                "[],".into()
            };
            let mut body = item.repeat(size / item.len() - 1);
            body.insert(0, '[');
            body.pop();
            body.push(']');
            body.push_str(&" ".repeat(size - body.len()));
            tcp.write_all(body.as_bytes()).await?;
            let _ = tcp.read(&mut [0; 4096]).await?;
        }
        // Responses that nobody reads.
        "unread-responses" => {
            let req = (head("GET /v4/info", false)? + "\r\n").repeat(100);
            loop {
                tcp.write_all(req.as_bytes()).await?;
            }
        }
        // PINGs without reading the PONGs, with a session open.
        "unread-websocket" => {
            let req = head("GET /v4/websocket", true)?
                + "User-Id: 1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                   Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
            tcp.write_all(req.as_bytes()).await?;
            let mut ping = vec![0x89, 0x80 | 125, 0, 0, 0, 0];
            ping.extend([b'a'; 125]);
            let pings = ping.repeat(500);
            loop {
                tcp.write_all(&pings).await?;
            }
        }
        // Rapid Reset: the stream is canceled as soon as it opens.
        "cancellations" => {
            tcp.write_all(PREFACE).await?;
            let (mut reader, mut writer) = tcp.split();
            let send = async {
                for first in (1u32..).step_by(200) {
                    let mut data = Vec::new();
                    for id in (first..first + 200).step_by(2) {
                        data.extend(frame(1, 5, id, HEADERS));
                        data.extend(frame(3, 0, id, &[0, 0, 0, 8]));
                    }
                    writer.write_all(&data).await?;
                }
                Ok::<_, std::io::Error>(())
            };
            let read = async {
                let mut data = [0; 4096];
                while reader.read(&mut data).await.is_ok_and(|n| n != 0) {}
            };
            tokio::select! { r = send => r?, _ = read => () }
        }
        // Endless headers, SETTINGS and PING without reading the acknowledgments.
        "frames" => {
            tcp.write_all(PREFACE).await?;
            let data = match id % 3 {
                0 => {
                    tcp.write_all(&frame(1, 0, 1, HEADERS)).await?;
                    frame(9, 0, 1, &b"\0\x01a\x01b".repeat(1000))
                }
                1 => frame(4, 0, 0, &[]).repeat(1000),
                _ => frame(6, 0, 0, &[0; 8]).repeat(500),
            };
            loop {
                tcp.write_all(&data).await?;
            }
        }
        _ => anyhow::bail!("unknown attack {name}"),
    }
    Ok(())
}

/// Attacks have their own thread: they do not delay the measurement clock.
fn launch(name: &'static str, count: usize, stop: Stop) -> std::thread::JoinHandle<usize> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("attack thread");
        let opened = Arc::new(atomic::AtomicUsize::new(0));
        let total = opened.clone();
        runtime.block_on(async move {
            let mut tasks = JoinSet::new();
            for id in 0..count {
                let mut stop = stop.clone();
                let opened = opened.clone();
                tasks.spawn(async move {
                    let attacks = async {
                        loop {
                            let _ = attack(name, id).await;
                            opened.fetch_add(1, atomic::Ordering::Relaxed);
                            sleep(200 * MS).await;
                        }
                    };
                    tokio::select! { _ = attacks => (), _ = stop.wait_for(|v| *v) => () }
                });
            }
            tasks.join_all().await;
        });
        total.load(atomic::Ordering::Relaxed)
    })
}

/// Worst lag of a thread that only sleeps: the machine's jitter, without the server.
pub(super) fn sleeper(stop: Stop) -> std::thread::JoinHandle<f64> {
    std::thread::spawn(move || {
        let mut worst = 0f64;
        while !*stop.borrow() {
            let start = Instant::now();
            std::thread::sleep(20 * MS);
            worst = worst.max(start.elapsed().as_secs_f64() * 1000. - 20.);
        }
        worst
    })
}

/// Timeouts and rejections of a normal client, on new connections.
async fn visitor(mut stop: Stop) -> (Vec<f64>, usize) {
    let (mut delays, mut lost) = (vec![], 0);
    while !*stop.borrow() {
        let start = Instant::now();
        let r = timeout(
            PATIENCE,
            rest(server_address(), "GET", "/v4/info", Value::Null, 200),
        )
        .await;
        match r {
            Ok(Ok(_)) => delays.push(start.elapsed().as_secs_f64() * 1000.),
            _ => lost += 1,
        }
        tokio::select! { _ = sleep(100 * MS) => (), _ = stop.wait_for(|v| *v) => () }
    }
    delays.sort_by(f64::total_cmp);
    (delays, lost)
}

#[tokio::test]
#[ignore = "tools/bench hostile"]
async fn hostile() -> Result<()> {
    let client = Client::open(RUST).await?;
    let address = tokio::net::lookup_host(RUST).await?.next();
    SERVER.get_or_init(|| address.map_or(RUST.into(), |a| a.to_string()));
    let mut tracks = vec![];
    // A fake site serves only eight clients at a time.
    for _ in 0..PLAYERS / 5 {
        tracks.push(markers(30000).await?);
    }
    let mut calls = vec![];
    for id in 0..PLAYERS {
        let loaded = client.load(&tracks[id / 5].1).await?;
        let track = json!({"encoded":loaded["data"]["encoded"]});
        let mut call = client.join(&(id + 1).to_string()).await?;
        // One player in two decodes and re-encodes, the others relay the packets.
        let volume = if id.is_multiple_of(2) { 100 } else { 50 };
        let data = json!({"track":track,"volume":volume});
        client
            .request("PATCH", &(id + 1).to_string(), data, 200)
            .await?;
        call.packet().await?;
        calls.push(call);
    }
    let loaded = client.load(&tracks[0].1).await?;
    let mut tiny = EncodedTrack::decode(loaded["data"]["encoded"].as_str().context("track")?)?;
    tiny.info.title.clear();
    tiny.info.author.clear();
    tiny.info.identifier.clear();
    tiny.info.uri = None;
    (tiny.info.artwork_url, tiny.info.isrc) = (None, None);
    TRACK.get_or_init(|| tiny.encode().unwrap_or_default());
    sleep(1200 * MS).await;
    let mut out = std::io::stderr();
    writeln!(
        out,
        "LOAD attack connections | frames_min frames_max p50_ms p99_ms max_ms silences | memory_MiB | requests lost p50_ms p99_ms | CPU_% throttling_ms bench_throttling_ms machine_jitter_ms"
    )?;
    let mut bad = vec![];
    let attacks = env::var("LVRS_ATTACKS")?;
    let mut steps = VecDeque::from_iter(attacks.split_whitespace().map(|s| (s, 1)));
    while let Some((step, tries)) = steps.pop_front() {
        let (name, count) = step.split_once(':').context("attack:connections")?;
        let name: &'static str = String::leak(name.to_owned());
        let (stop, stopped) = watch::channel(false);
        let marks = calls
            .iter()
            .map(|c| c.server.journal.mark())
            .collect::<Vec<_>>();
        let cpu = cgroup("cpu.stat")?;
        let own = own_throttling()?;
        let start = Instant::now();
        let thread = launch(name, count.parse()?, stopped.clone());
        let witness = sleeper(stopped.clone());
        let visits = tokio::spawn(visitor(stopped));
        let mut peak = 0f64;
        while start.elapsed() < PHASE {
            peak = peak.max(memory()?);
            sleep(50 * MS).await;
        }
        let spent =
            |key: &str| Ok::<_, anyhow::Error>((cgroup("cpu.stat")?[key] - cpu[key]) as f64);
        let usage = spent("usage_usec")? / 1e4 / start.elapsed().as_secs_f64();
        let throttled = spent("throttled_usec")? / 1e3;
        let own = own_throttling()? - own;
        stop.send_replace(true);
        let (delays, lost) = visits.await?;
        let opened = tokio::task::spawn_blocking(move || thread.join())
            .await?
            .map_err(|_| anyhow::anyhow!("attack thread"))?;
        let noise = tokio::task::spawn_blocking(move || witness.join())
            .await?
            .map_err(|_| anyhow::anyhow!("witness thread"))?;
        let (mut intervals, mut counts, mut silences) = (vec![], vec![], 0);
        for (call, mark) in calls.iter_mut().zip(marks) {
            // Decryption follows the sequence: nothing is skipped, even outside measurement.
            let from = std::mem::replace(&mut call.cur, call.server.journal.mark());
            let mut last = None;
            let mut count = 0;
            for (i, p) in (from..call.cur).zip(call.server.journal.since(from)?) {
                if !p.rtp() {
                    continue;
                }
                let silent = call.transport.open(&p.bytes)?.opus == SILENCE;
                if i < mark {
                    continue;
                }
                if silent {
                    silences += 1;
                    writeln!(
                        out,
                        "SILENCE {name}, player {}, frame {count}",
                        counts.len() + 1
                    )?;
                }
                count += 1;
                if let Some(t) = last.replace(p.at) {
                    intervals.push((p.at - t).as_secs_f64() * 1000.);
                }
            }
            counts.push(count);
        }
        intervals.sort_by(f64::total_cmp);
        let q = |v: &[f64], x: usize| {
            v.get((v.len().max(1) - 1) * x / 100)
                .copied()
                .unwrap_or(f64::NAN)
        };
        writeln!(
            out,
            "LOAD {name} {count} (+{opened}) | {} {} {:.1} {:.1} {:.1} {silences} | {peak:.0} | {} {lost} {:.1} {:.1} | {usage:.0} {throttled:.0} {own} {noise:.0}",
            counts.iter().min().context("players")?,
            counts.iter().max().context("players")?,
            q(&intervals, 50),
            q(&intervals, 99),
            q(&intervals, 100),
            delays.len() + lost,
            q(&delays, 50),
            q(&delays, 99),
        )?;
        // The witness does not know the server: discarding the phase does not choose the result.
        if noise > MAX_NOISE && tries < TRIES {
            writeln!(out, "DISCARDED: the machine itself took {noise:.0} ms")?;
            steps.push_front((step, tries + 1));
            sleep(1500 * MS).await;
            continue;
        }
        // Discord's jitter buffer covers 60 ms, a silence is always heard. What the
        // machine delays on its own is not blamed on the server.
        if silences != 0 || q(&intervals, 100) > 80. + noise || lost != 0 || peak > 700. {
            bad.push(name);
        }
        // Let the server close what remains before the next measurement.
        sleep(1500 * MS).await;
    }
    writeln!(out, "LOAD at rest {:.0} MiB", memory()?)?;
    ensure!(
        bad.is_empty(),
        "audio, memory or service affected during {bad:?}"
    );
    Ok(())
}
