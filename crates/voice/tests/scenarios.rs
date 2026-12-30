macro_rules! compare {
    ($name:ident,$f:ident) => {
        #[tokio::test]
        #[ignore = "crates/voice/check"]
        async fn $name() -> Result<()> {
            pair($f).await
        }
    };
}

mod client;
#[path = "suite/dave.rs"]
mod dave;
#[path = "suite/gateway.rs"]
mod gateway;

use anyhow::{Context, Result, bail, ensure};
use client::Case;
use fake_discord::*;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::time::sleep;

struct HandshakeLog {
    identify: Option<Value>,
    select: Option<Value>,
    sinks: Option<Value>,
    backend: Option<Value>,
}

tokio::task_local! {
    static SIDE:bool;
    static LOGS:std::cell::RefCell<Vec<Result<HandshakeLog>>>;
}
fn native_only() -> bool {
    rust() && std::env::var_os("LVRS_API").is_none()
}
fn rust() -> bool {
    SIDE.with(|r| *r)
}
// S10 opens thousands of sockets. Between cases, keep only the
// neutralized controls, never the TLS records or the packets.
fn capture(log: &Journal) {
    let extract = || -> Result<HandshakeLog> {
        let entries = log.since(0)?;
        let first = |op| {
            entries
                .iter()
                .find(|e| !e.sent && e.op() == Some(op))
                .map(Entry::neutral)
                .transpose()
        };
        Ok(HandshakeLog {
            identify: first(0)?,
            select: first(1)?,
            sinks: first(15)?,
            backend: first(16)?,
        })
    };
    let _ = LOGS.try_with(|l| l.borrow_mut().push(extract()));
}
async fn play_case(f: &impl AsyncFn() -> Result<()>, native: bool) -> Result<Vec<HandshakeLog>> {
    LOGS.scope(
        Default::default(),
        SIDE.scope(native, async {
            f().await
                .context(if native { "Rust voice" } else { "Lavalink" })?;
            LOGS.with(|l| l.take().into_iter().collect())
        }),
    )
    .await
}
async fn pair(f: impl AsyncFn() -> Result<()>) -> Result<()> {
    if std::env::var("LVRS_SIDE").as_deref() == Ok("reference") {
        play_case(&f, false).await?;
        return Ok(());
    }
    if std::env::var("LVRS_SIDE").as_deref() == Ok("rust") {
        play_case(&f, true).await?;
        return Ok(());
    }
    let (a, b) = tokio::try_join!(play_case(&f, false), play_case(&f, true))?;
    ensure!(a.len() == b.len(), "different number of cases");
    for (java, native) in a.into_iter().zip(b) {
        // The scenarios check the sound and the resume differences separately.
        ensure!(java.identify == native.identify, "different IDENTIFY");
        match (java.select, native.select) {
            (None, None) => {}
            (Some(a), None) if a["d"]["mode"] == "plain" => {} // RTP-030
            (Some(a), Some(b)) => {
                // RTP-013. The measured ranking depends on the implementation.
                if std::env::var("LVRS_POLICY").as_deref() != Ok("benchmark") {
                    ensure!(a == b, "different SELECT_PROTOCOL");
                }
                ensure!(
                    java.sinks == native.sinks && java.backend == native.backend,
                    "different op 15 or 16"
                );
            }
            _ => bail!("SELECT_PROTOCOL missing"),
        }
    }
    Ok(())
}

const BOT: u64 = 111111111111111111;
const MEMBER: u64 = 222222222222222222;
const CHANNEL: u64 = 333333333333333333;
const GUILD: &str = "444444444444444444";
const IO: Duration = Duration::from_secs(8);
const MS: Duration = Duration::from_millis(1);

fn config() -> Result<Config> {
    let dir = std::env::var("LVRS_TLS")?;
    Ok(Config::new(identity(Path::new(&dir), "voice")?))
}

async fn event(log: &Journal, cursor: &mut usize, name: &str) -> Result<Value> {
    log.wait(cursor, IO, |e| {
        e.channel == Channel::Client
            && e.json()
                .is_some_and(|v| v["type"] == name || v["op"] == name)
    })
    .await
    .with_context(|| format!("event {name}"))?
    .json()
    .context("JSON client")
}

async fn packet(log: &Journal, cursor: &mut usize, transport: &mut Transport) -> Result<Packet> {
    let entry = log
        .wait(cursor, IO, Entry::rtp)
        .await
        .context("RTP packet expected")?;
    transport.open(&entry.bytes)
}

async fn markers(
    log: &Journal,
    cur: &mut usize,
    t: &mut Transport,
    mut member: Option<&mut Member>,
    range: std::ops::Range<u32>,
) -> Result<()> {
    for expected in range {
        let mut p = packet(log, cur, t)
            .await
            .with_context(|| format!("marker {expected}"))?;
        if let Some(m) = member.as_deref_mut() {
            m.decrypt(&mut p)?;
        }
        ensure!(
            position(&p.opus).with_context(|| format!("marker {expected}"))? == expected,
            "marker expected {expected}"
        );
        if expected > 0 && expected % 5000 == 0 {
            eprintln!("S23 — marker {expected} decrypted");
        }
    }
    Ok(())
}

async fn silence(log: &Journal, cur: &mut usize, t: &mut Transport) -> Result<()> {
    for _ in 0..5 {
        ensure!(
            packet(log, cur, t).await?.opus == SILENCE,
            "silence expected"
        );
    }
    Ok(())
}

async fn paused(
    log: &Journal,
    cursor: &mut usize,
    t: &mut Transport,
    mut member: Option<&mut Member>,
    mut next: u32,
) -> Result<u32> {
    for _ in 0..40 {
        let mut p = packet(log, cursor, t).await?;
        if p.opus == SILENCE {
            for _ in 0..4 {
                ensure!(
                    packet(log, cursor, t).await?.opus == SILENCE,
                    "five silences expected"
                );
            }
            return Ok(next);
        }
        if let Some(m) = member.as_deref_mut() {
            m.decrypt(&mut p)?;
        }
        ensure!(position(&p.opus)? == next, "order before pause");
        next += 1;
    }
    bail!("pause without silences")
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s23() -> Result<()> {
    pair(run_s23).await
}
async fn run_s23() -> Result<()> {
    let mut cfg = config()?;
    cfg.dave = 1;
    let mut case = Case::start(cfg).await?;
    let (mut peer, mut t) = case.connect().await?;
    let _track = case.play(20_000, None).await?;
    let mut member = Authority::new(CHANNEL)?
        .prepare(&mut peer, BOT, MEMBER, Creator::Bot, 7, true)
        .await?;
    sleep(200 * MS).await;
    ensure!(!case.log.since(0)?.iter().any(Entry::rtp), "RTP before key");
    ensure!(
        case.get().await?["state"]["position"] == 0,
        "the track advances without a DAVE key"
    );
    ensure!(
        case.calls().unwrap_or(0) == 0,
        "RTP-059, playback without a key"
    );
    peer.execute(7).await?;
    let mut cursor = 0;
    markers(&case.log, &mut cursor, &mut t, Some(&mut member), 0..10_000).await?;
    case.patch(json!({"paused":true})).await?;
    let next = paused(&case.log, &mut cursor, &mut t, Some(&mut member), 10_000).await?;
    sleep(500 * MS).await;
    ensure!(
        !case.log.since(cursor)?.iter().any(Entry::rtp),
        "paused RTP"
    );
    case.patch(json!({"paused":false})).await?;
    markers(
        &case.log,
        &mut cursor,
        &mut t,
        Some(&mut member),
        next..20_000,
    )
    .await?;
    silence(&case.log, &mut cursor, &mut t).await?;
    sleep(150 * MS).await;
    ensure!(
        case.log.since(0)?.iter().filter(|e| e.rtp()).count() == 20_010,
        "S23 packet count"
    );
    ensure!(
        native_only() || event(&case.log, &mut 0, "TrackEndEvent").await?["reason"] == "finished",
        "end of S23"
    );
    case.delete().await?;
    eprintln!("S23 — 20,000 markers in order, pause after {next}, ten silences");
    Ok(())
}

fn renewed_keys(log: &Journal, new_leaf: bool) -> Result<()> {
    let packages = log
        .since(0)?
        .iter()
        .filter(|e| !e.sent && e.op() == Some(26))
        .map(|e| validate_package(BOT, &e.bytes[1..]))
        .collect::<Result<Vec<_>>>()?;
    let [first, second] = packages.as_slice() else {
        bail!("two KeyPackages expected");
    };
    ensure!(
        first.hpke_init_key() != second.hpke_init_key(),
        "initial key reused"
    );
    let (a, b) = (first.leaf_node(), second.leaf_node());
    ensure!(
        (a.signature_key() != b.signature_key()) == new_leaf,
        "signature key"
    );
    ensure!(
        (a.encryption_key() != b.encryption_key()) == (new_leaf || rust()), // DAVE-045, OpenMLS creates a new leaf HPKE key
        "leaf HPKE key"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s24() -> Result<()> {
    pair(run_s24).await
}
async fn run_s24() -> Result<()> {
    for announced in [true, false] {
        let mut cfg = config()?;
        cfg.dave = 1;
        let mut case = Case::start(cfg).await?;
        let (mut peer, mut t) = case.connect().await?;
        let auth = Authority::new(CHANNEL)?;
        let mut member = auth
            .prepare(&mut peer, BOT, MEMBER, Creator::Member, 9, announced)
            .await?;
        if !announced {
            ensure!(
                peer.wait(31).await?.json().context("op31")?["d"]["transition_id"] == 9,
                "welcome rejection expected"
            );
            member = auth
                .prepare(&mut peer, BOT, MEMBER, Creator::Member, 10, true)
                .await?;
            renewed_keys(&case.log, false)?;
        }
        peer.execute(if announced { 9 } else { 10 }).await?;
        let _track = case.play(50, None).await?;
        let mut cursor = 0;
        markers(&case.log, &mut cursor, &mut t, Some(&mut member), 0..50).await?;
        silence(&case.log, &mut cursor, &mut t).await?;
        case.delete().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s27() -> Result<()> {
    pair(run_s27).await
}
async fn run_s27() -> Result<()> {
    for include_bot in [false, true] {
        let mut cfg = config()?;
        cfg.dave = 1;
        let mut case = Case::start(cfg).await?;
        let (mut peer, mut t) = case.connect().await?;
        let auth = Authority::new(CHANNEL)?;
        let mut first = auth
            .prepare(&mut peer, BOT, MEMBER, Creator::Bot, 6, true)
            .await?;
        peer.execute(6).await?;
        let _track = case.play(200, None).await?;
        let mut cur = 0;
        markers(&case.log, &mut cur, &mut t, Some(&mut first), 0..20).await?;
        if include_bot {
            peer.json(json!({"op":11,"seq":6,"d":{"user_ids":[BOT.to_string()]}}))
                .await?;
        }
        let epoch = case.log.mark();
        peer.json(json!({"op":24,"seq":7,"d":{"epoch":2,"protocol_version":1}}))
            .await?;
        peer.json(json!({"op":21,"seq":8,"d":{"transition_id":8,"protocol_version":0}}))
            .await?;
        let mut plain = None;
        for i in 20..60 {
            let mut p = packet(&case.log, &mut cur, &mut t).await?;
            if p.opus.ends_with(&[0xfa, 0xfa]) {
                ensure!(plain.is_none(), "DAVE return before op 24");
                first.decrypt(&mut p)?;
            } else {
                plain.get_or_insert(i);
            }
            ensure!(position(&p.opus)? == i, "order before op 22");
        }
        ensure!(
            plain.is_some() == (include_bot && !rust()),
            "DAVE state before op 22, bot announced {include_bot}"
        );
        ensure!(
            !case
                .log
                .since(epoch)?
                .iter()
                .any(|e| !e.sent && e.op() == Some(26)),
            "op 26 at epoch 2"
        );
        peer.execute(8).await?;
        for i in 60..100 {
            let mut p = packet(&case.log, &mut cur, &mut t).await?;
            if p.opus.ends_with(&[0xfa, 0xfa]) {
                ensure!(plain.is_none(), "unexpected DAVE return");
                first.decrypt(&mut p)?;
            } else {
                plain.get_or_insert(i);
            }
            ensure!(position(&p.opus)? == i, "downgrade order");
        }
        let at = plain.context("no switch to plaintext")?;
        ensure!(
            if rust() {
                (60..=62).contains(&at)
            } else {
                at > if include_bot { 20 } else { 60 }
            }, // DAVE-032, DAVE-047
            "packet queue missing"
        );
        peer.json(json!({"op":24,"seq":9,"d":{"epoch":1,"protocol_version":1}}))
            .await?;
        let mut second = auth
            .prepare(&mut peer, BOT, MEMBER, Creator::Bot, 10, true)
            .await?;
        renewed_keys(&case.log, true)?;
        markers(&case.log, &mut cur, &mut t, None, 100..115).await?;
        peer.execute(10).await?;
        let mut encrypted = None;
        for i in 115..200 {
            let mut p = packet(&case.log, &mut cur, &mut t).await?;
            if p.opus.ends_with(&[0xfa, 0xfa]) {
                encrypted.get_or_insert(i);
                second.decrypt(&mut p)?;
            } else {
                ensure!(encrypted.is_none(), "unexpected return to plaintext");
            }
            ensure!(position(&p.opus)? == i, "upgrade order");
        }
        ensure!(
            if rust() {
                (115..=117).contains(&encrypted.context("DAVE not restored")?)
            } else {
                encrypted.context("DAVE not restored")? > 115
            }, // DAVE-047
            "plaintext queue missing"
        );
        silence(&case.log, &mut cur, &mut t).await?;
        eprintln!("S27 — bot announced {include_bot}, plaintext at {at}, DAVE at {encrypted:?}");
        case.delete().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s18() -> Result<()> {
    pair(run_s18).await
}
async fn run_s18() -> Result<()> {
    for mode in MODES.into_iter().chain(["both", "other", "unknown"]) {
        let mut cfg = config()?;
        if mode == "other" {
            cfg.modes = vec![AES.into()];
            cfg.edit = Arc::new(|_, v| {
                if v["op"] == 4 {
                    v["d"]["mode"] = json!(XCHACHA);
                }
                Some(Duration::ZERO)
            });
        } else if mode != "both" {
            cfg.modes = vec![mode.into()];
        }
        let mut case = Case::start(cfg).await?;
        if mode == "unknown" || (rust() && mode == "plain") {
            // RTP-030
            case.patch(json!({"voice":case.voice})).await?;
            let mut cur = 0;
            let closed = case
                .log
                .wait(&mut cur, IO, |e| {
                    e.channel == Channel::Voice(0) && !e.sent && e.kind == Kind::Close
                })
                .await?;
            ensure!(
                closed.bytes.starts_with(&4000u16.to_be_bytes()),
                "code if no common mode"
            );
            case.log
                .wait(&mut cur, IO, |e| {
                    e.channel == Channel::Voice(1) && e.op() == Some(7)
                })
                .await?;
        } else {
            let (_, mut t) = case.connect().await?;
            let select = case
                .log
                .since(0)?
                .iter()
                .find(|e| e.op() == Some(1))
                .and_then(Entry::json)
                .context("op 1")?;
            let chosen = select["d"]["mode"].as_str().context("mode")?;
            ensure!(
                match mode {
                    "other" => chosen == AES && t.mode == XCHACHA,
                    "both" =>
                        t.mode == chosen
                            && match std::env::var("LVRS_POLICY").as_deref() {
                                Ok("preferring") => chosen == XCHACHA,
                                Ok("serverOrder" | "empty") => chosen == AES,
                                _ => matches!(chosen, AES | XCHACHA),
                            },
                    _ => chosen == mode && t.mode == chosen,
                },
                "selected mode {chosen} for {mode}"
            );
            let _track = case.play(15, None).await?;
            let mut cur = 0;
            markers(&case.log, &mut cur, &mut t, None, 0..15).await?;
            silence(&case.log, &mut cur, &mut t).await?;
            eprintln!("S18: offer {mode}, op 1 {chosen}, op 4 {}", t.mode);
        }
        case.delete().await?;
    }
    Ok(())
}

fn discovery(log: &Journal) -> Result<std::net::SocketAddr> {
    let entries = log.since(0)?;
    let e = entries
        .iter()
        .find(|e| matches!(e.channel, Channel::Udp { .. }) && !e.sent)
        .context("discovery")?;
    let Channel::Udp { peer, .. } = e.channel else {
        unreachable!()
    };
    let mut expected = vec![0; 74];
    expected[..4].copy_from_slice(&[0, 1, 0, 70]);
    expected[4..8].copy_from_slice(&SSRC.to_be_bytes());
    ensure!(e.bytes == expected, "discovery request");
    Ok(peer)
}

async fn closed(log: &Journal, cursor: &mut usize, code: u16, reason: &str) -> Result<()> {
    let e = event(log, cursor, "WebSocketClosedEvent").await?;
    ensure!(
        e["code"] == code
            && e["reason"] == reason
            && e["byRemote"] == (code != 1000)
            && e["guildId"] == GUILD,
        "unexpected close event"
    );
    let update = event(log, cursor, "playerUpdate").await?;
    ensure!(
        update["state"]["connected"] == false,
        "connection still active"
    );
    if code == 1000 {
        ensure!(update["state"]["ping"] == -1, "ping after destruction");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s01() -> Result<()> {
    pair(run_s01).await
}
async fn run_s01() -> Result<()> {
    let mut cfg = config()?;
    cfg.path = "/voice".into();
    cfg.edit = Arc::new(|_, v| {
        Some(if v["op"] == 2 {
            250 * MS
        } else {
            Duration::ZERO
        })
    });
    let mut case = Case::start(cfg).await?;
    let empty = case.patch(json!({})).await?;
    ensure!(
        empty["state"]["connected"] == false && empty["state"]["ping"] == -1,
        "state without voice"
    );
    let (_, mut transport) = case.connect().await?;
    let log = &case.log;
    let update = event(log, &mut 0, "playerUpdate").await?;
    ensure!(
        update["state"]["connected"] == true && update["state"]["ping"] == 0,
        "state after READY"
    );
    let address = discovery(log)?;
    let _track = case.play(500, None).await?;
    let mut cursor = 0;
    markers(log, &mut cursor, &mut transport, None, 0..500).await?;
    silence(log, &mut cursor, &mut transport).await?;
    sleep(250 * MS).await;
    ensure!(
        native_only() || event(log, &mut 0, "TrackEndEvent").await?["reason"] == "finished",
        "track end"
    );
    ensure!(case.get().await?["track"].is_null(), "track not finished");
    let mut delete = log.mark();
    let mut end = delete;
    case.delete().await?;
    closed(log, &mut end, 1000, "").await?;
    log.wait(&mut delete, IO, |e| {
        e.channel == Channel::Voice(0) && e.kind == Kind::Close
    })
    .await?;
    let entries = log.since(0)?;
    let ready = entries
        .iter()
        .position(|e| e.op() == Some(2))
        .context("READY")?;
    ensure!(
        entries[..ready].iter().any(|e| e.channel == Channel::Rest
            && !e.sent
            && e.json()
                .is_some_and(|v| v["body"]["state"]["connected"] == true)),
        "PATCH waiting for READY"
    );
    ensure!(
        entries
            .iter()
            .any(|e| e.channel == Channel::Tls(0) && !e.sent && e.bytes.starts_with(&[22, 3])),
        "ClientHello TLS"
    );
    let upgrade = entries
        .iter()
        .find(|e| e.channel == Channel::Upgrade(0) && !e.sent)
        .context("WSS request")?;
    let request = std::str::from_utf8(&upgrade.bytes)?;
    let headers: Vec<_> = request
        .lines()
        .skip(1)
        .filter_map(|s| s.split_once(':').map(|x| x.0))
        .collect();
    eprintln!("S01 — header order {headers:?}");
    ensure!(
        headers
            == [
                "user-agent",
                "host",
                "upgrade",
                "connection",
                "sec-websocket-key",
                "origin",
                "sec-websocket-version"
            ],
        "different Netty headers"
    );
    ensure!(
        request.starts_with("GET /voice?v=8 HTTP/1.1\r\n")
            && request.contains("DiscordBot (https://github.com/KyokoBot/koe, 3.2.0)"),
        "path or User-Agent"
    );
    ensure!(
        !request
            .to_ascii_lowercase()
            .contains("sec-websocket-extensions")
            && !request
                .to_ascii_lowercase()
                .contains("sec-websocket-protocol"),
        "options WSS"
    );
    let messages: Vec<_> = entries
        .iter()
        .filter(|e| e.channel == Channel::Voice(0) && !e.sent && e.kind == Kind::Text)
        .collect();
    let mut control = vec![];
    let mut beats = vec![];
    for e in messages {
        let v = e.neutral()?;
        ensure!(v.get("seq").is_none(), "seq in a client frame");
        if v["op"] == 3 {
            ensure!(
                v == json!({"op":3,"d":{"seq_ack":-1,"t":"<ms>"}}),
                "heartbeat"
            );
            let t = e
                .json()
                .and_then(|v| v["d"]["t"].as_u64())
                .context("heartbeat time")?;
            beats.push((e.at, t));
        } else {
            control.push(v);
        }
    }
    let ops: Vec<_> = control
        .iter()
        .map(|v| v["op"].as_u64())
        .collect::<Option<_>>()
        .context("op")?;
    ensure!(ops == [0, 15, 16, 1, 5, 12, 5], "control order {ops:?}");
    ensure!(
        control[1]["d"] == json!({"any":0}) && control[2]["d"] == json!({}),
        "op 15 or 16"
    );
    let select = entries
        .iter()
        .find(|e| e.op() == Some(1))
        .and_then(Entry::json)
        .context("UDP selection")?;
    let d = &select["d"];
    ensure!(
        d["address"] == address.ip().to_string()
            && d["port"] == address.port()
            && d["mode"] == transport.mode
            && d["protocol"] == "udp",
        "op 1 address"
    );
    ensure!(
        d["data"] == json!({"address":d["address"],"port":d["port"],"mode":d["mode"]}),
        "op 1 duplicates"
    );
    ensure!(
        d["codecs"] == json!([{"payload_type":120,"name":"opus","priority":1000,"type":"audio"}]),
        "codecs op 1"
    );
    for (index, speaking) in [(4, 0), (6, 1)] {
        ensure!(
            control[index]["d"] == json!({"speaking":speaking,"delay":0,"ssrc":SSRC}),
            "SPEAKING {speaking}"
        );
    }
    ensure!(
        control[5]["d"] == json!({"audio_ssrc":SSRC,"video_ssrc":0,"rtx_ssrc":0}),
        "VIDEO"
    );
    let hello = entries
        .iter()
        .find(|e| e.op() == Some(8))
        .context("HELLO")?;
    ensure!(
        beats.len() >= 9
            && beats[0].0.saturating_sub(hello.at) >= 900 * MS
            && beats
                .windows(2)
                .all(|p| (800 * MS..1200 * MS).contains(&(p[1].0 - p[0].0))
                    && (800..1200).contains(&p[1].1.saturating_sub(p[0].1))),
        "heartbeats {beats:?}"
    );
    let packets: Vec<_> = entries.iter().filter(|e| e.rtp()).collect();
    ensure!(
        packets.len() == 505,
        "{} packets instead of 505",
        packets.len()
    );
    ensure!(
        matches!(packets[0].channel,Channel::Udp{peer,..} if (peer.port()==address.port())==rust() // RTP-007
        ),
        "port source udpqueue"
    );
    let duration = packets[504].at - packets[0].at;
    ensure!(
        (9800 * MS..11000 * MS).contains(&duration),
        "cadence {duration:?}"
    );
    ensure!(
        entries.iter().any(|e| e.channel == Channel::Voice(0)
            && !e.sent
            && e.kind == Kind::Close
            && e.bytes == 1000u16.to_be_bytes()[..]),
        "Close 1000"
    );
    eprintln!(
        "S01 — 505 packets over {duration:?}, {} heartbeats",
        beats.len()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s13() -> Result<()> {
    pair(run_s13).await
}
async fn run_s13() -> Result<()> {
    let mut case = Case::start(config()?).await?;
    let (peer, mut t) = case.connect().await?;
    let _track = case.play(800, None).await?;
    let mut cur = 0;
    markers(&case.log, &mut cur, &mut t, None, 0..10).await?;
    let mut events = case.log.mark();
    peer.close(Some(4014), "start").await?;
    closed(&case.log, &mut events, 4014, "start").await?;
    let before = case.get().await?;
    let start = case.log.mark();
    sleep(Duration::from_secs(10)).await;
    let after = case.get().await?;
    same_voice(&after["voice"], &case.voice)?;
    ensure!(
        after["state"]["connected"] == false && after["state"]["ping"] == before["state"]["ping"],
        "connection after 4014"
    );
    ensure!(
        after["state"]["position"].as_u64().context("position")?
            > before["state"]["position"].as_u64().context("position")? + 9000,
        "playback stopped"
    );
    let observed = case.log.since(start)?;
    let n = observed.iter().filter(|e| e.rtp()).count();
    ensure!(
        (470..=530).contains(&n)
            && !observed
                .iter()
                .any(|e| e.op() == Some(0) || e.op() == Some(7)),
        "{n} packets after 4014 or spontaneous resume"
    );
    let count = case.log.since(cur)?.iter().filter(|e| e.rtp()).count() as u32;
    markers(&case.log, &mut cur, &mut t, None, 10..10 + count).await?;
    eprintln!("S13 — {n} packets during the 10 s after 4014");
    let (peer, _) = case.connect().await?;
    ensure!(peer.id == 1, "new IDENTIFY");
    peer.close(Some(4014), "").await?;
    closed(&case.log, &mut events, 4014, "").await?;
    case.delete().await?;
    sleep(300 * MS).await;
    let closes = case
        .log
        .since(0)?
        .iter()
        .filter_map(Entry::json)
        .filter(|v| v["type"] == "WebSocketClosedEvent")
        .count();
    ensure!(closes == 2, "{closes} client closes");
    Ok(())
}

fn same_voice(actual: &Value, expected: &Value) -> Result<()> {
    use subtle::ConstantTimeEq;
    for field in ["endpoint", "channelId", "sessionId"] {
        ensure!(
            actual[field] == expected[field],
            "different voice field {field}"
        );
    }
    let a = actual["token"]
        .as_str()
        .context("token missing")?
        .as_bytes();
    let b = expected["token"]
        .as_str()
        .context("expected token missing")?
        .as_bytes();
    ensure!(bool::from(a.ct_eq(b)), "different token");
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s05() -> Result<()> {
    pair(run_s05).await
}
async fn run_s05() -> Result<()> {
    let mut cfg = config()?;
    cfg.handshake = Arc::new(|_| (70 * MS, Handshake::Upgrade));
    // A distinct seq makes it possible to attribute a possible RESUME to the destroyed connection.
    cfg.edit = Arc::new(|id, v| {
        if v["op"] == 4 {
            v["seq"] = json!(id);
        }
        Some(Duration::ZERO)
    });
    let mut case = Case::start(cfg).await?;
    case.patch(json!({})).await?;
    for field in [
        "token",
        "endpoint",
        "sessionId",
        "channelId",
        "missing",
        "abc",
    ] {
        if native_only() {
            break;
        } // The JSON errors of VOX-060 and VOX-068 belong to the server.
        let mut v = case.voice.clone();
        let mut status = 400;
        match field {
            "missing" => {
                v.as_object_mut().context("voice")?.remove("channelId");
            }
            "abc" => {
                v["channelId"] = json!("abc");
                status = 500;
            }
            _ => v[field] = json!(""),
        }
        let error = case.request("PATCH", json!({"voice":v}), status).await?;
        let message = error["message"].as_str().unwrap_or_default();
        match field {
            "missing" => ensure!(message == "Bad Request", "channelId missing"),
            "abc" => ensure!(
                message
                    == r#"Request processing failed: java.lang.NumberFormatException: For input string: "abc""#,
                "non-numeric channelId message"
            ),
            _ => ensure!(
                message
                    == "token, endpoint, sessionId and channelId must be provided in voice state",
                "validation of {field}"
            ),
        }
        let got = case.get().await?;
        ensure!(
            got["state"]["connected"] == false,
            "connection after rejection of {field}"
        );
    }
    ensure!(
        !case
            .log
            .since(0)?
            .iter()
            .any(|e| matches!(e.channel, Channel::Tls(_))),
        "TLS after rejection"
    );
    let (first, _) = case.connect().await?;
    same_voice(&case.get().await?["voice"], &case.voice)?;
    let mark = case.log.mark();
    case.patch(json!({"voice":case.voice})).await?;
    same_voice(&case.get().await?["voice"], &case.voice)?;
    ensure!(
        !case
            .log
            .since(mark)?
            .iter()
            .any(|e| matches!(e.channel, Channel::Upgrade(_)) || e.kind == Kind::Close),
        "identical PATCH"
    );
    let mut changed = case.voice.clone();
    for (field, new_value) in [
        ("token", "test2"),
        (
            "endpoint",
            &format!("wss://voice.test:{}/", case.server.addr.port()),
        ),
        ("sessionId", "other"),
        ("channelId", "333333333333333334"),
        ("sessionId", "concurrent"),
    ] {
        changed[field] = json!(new_value);
        let mut cur = case.log.mark();
        let body = json!({"voice":changed});
        if new_value == "concurrent" {
            let (a, b) = tokio::try_join!(case.patch(body.clone()), case.patch(body))?;
            same_voice(&a["voice"], &changed)?;
            same_voice(&b["voice"], &changed)?;
        } else {
            let response = case.patch(body).await?;
            same_voice(&response["voice"], &changed)?;
        }
        closed(&case.log, &mut cur, 1000, "").await?;
        // Koe may also resume the old connection. We check its seq_ack further down.
        let (mut peer, id) = loop {
            let p = case.server.peer().await?;
            let first = case
                .log
                .wait(&mut 0, IO, |e| {
                    e.channel == Channel::Voice(p.id) && !e.sent && e.kind == Kind::Text
                })
                .await?;
            if first.op() == Some(0) {
                break (p, first.json().context("IDENTIFY")?);
            }
            ensure!(first.op() == Some(7), "first message after {field}");
        };
        ensure!(
            id["d"]["session_id"] == changed["sessionId"]
                && id["d"]["channel_id"] == changed["channelId"],
            "identification after {field}"
        );
        let mut t = peer.transport().await?;
        let got = case.get().await?;
        same_voice(&got["voice"], &changed)?;
        ensure!(
            got["state"]["connected"] == true,
            "reconnection after {field}"
        );
        let _track = case.play(3, None).await?;
        markers(&case.log, &mut cur, &mut t, None, 0..3).await?;
        silence(&case.log, &mut cur, &mut t).await?;
    }
    case.delete().await?;
    let entries = case.log.since(0)?;
    for resume in entries.iter().filter(|e| !e.sent && e.op() == Some(7)) {
        ensure!(!rust(), "VOX-063, phantom resume");
        let v = resume.json().context("RESUME")?;
        let old = usize::try_from(v["d"]["seq_ack"].as_u64().context("seq_ack without op 4")?)?;
        ensure!(
            entries.iter().any(|e| e.channel == Channel::Voice(old)
                && !e.sent
                && e.kind == Kind::Close
                && e.at < resume.at
                && e.bytes == 1000u16.to_be_bytes()[..]),
            "RESUME without a prior Close 1000"
        );
        eprintln!(
            "S05 — extra RESUME on {:?} after Close 1000 from peer {old}",
            resume.channel
        );
    }
    let uuids: std::collections::HashSet<_> = entries
        .iter()
        .filter(|e| e.op() == Some(1))
        .filter_map(Entry::json)
        .map(|v| v["d"]["rtc_connection_id"].clone())
        .collect();
    ensure!(
        first.id == 0
            && entries.iter().filter(|e| e.op() == Some(0)).count() == 6
            && uuids.len() == 6,
        "six identifications and distinct UUIDs expected"
    );
    Ok(())
}

async fn hole(case: &Case, cur: &mut usize, t: &mut Transport) -> Result<()> {
    let gate = Gate {
        after: 100,
        resume: Arc::default(),
    };
    let _track = case.play(155, Some(gate.clone())).await?;
    // Twenty frames ahead in udpqueue. The player is resupplied
    // during the five silences, before its second request.
    markers(&case.log, cur, t, None, 0..84).await?;
    // The Rust server does not have Koe's second queue of twenty packets.
    if !rust() || native_only() {
        gate.resume.notify_waiters();
    }
    markers(&case.log, cur, t, None, 84..100).await?;
    if rust() {
        // RTP-055, a single gap and no new SPEAKING
        ensure!(
            packet(&case.log, cur, t).await?.opus == SILENCE,
            "a single silence"
        );
        if !native_only() {
            gate.resume.notify_waiters();
        }
    } else {
        silence(&case.log, cur, t).await?;
    }
    markers(&case.log, cur, t, None, 100..155).await?;
    silence(&case.log, cur, t).await?;
    if rust() {
        ensure!(
            case.log
                .since(0)?
                .iter()
                .filter_map(Entry::json)
                .filter(|v| v["op"] == 5 && v["d"]["speaking"] == 1)
                .count()
                == 1,
            "RTP-055, one op 5 too many"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s19() -> Result<()> {
    pair(run_s19).await
}
async fn run_s19() -> Result<()> {
    let mut case = Case::start(config()?).await?;
    let (_, mut t) = case.connect().await?;
    let mut cur = 0;
    hole(&case, &mut cur, &mut t).await?;
    let _track = case.play(600, None).await?;
    let mut next = 0;
    for seconds in [5, 30] {
        markers(&case.log, &mut cur, &mut t, None, next..next + 20).await?;
        let sent = case.log.elapsed();
        case.patch(json!({"paused":true})).await?;
        let first = next + 20;
        next = paused(&case.log, &mut cur, &mut t, None, first).await?;
        ensure!(
            if rust() { next == first } else { next > first },
            "RTP-047, queue at pause"
        );
        let duration = Duration::from_secs(seconds);
        sleep(duration.saturating_sub(case.log.elapsed() - sent)).await;
        ensure!(
            !case
                .log
                .since(cur)?
                .iter()
                .any(|e| matches!(e.channel, Channel::Udp { .. })),
            "paused UDP"
        );
        let start = case.log.mark();
        case.patch(json!({"paused":false})).await?;
        markers(&case.log, &mut cur, &mut t, None, next..next + 10).await?;
        ensure!(
            case.log
                .since(start)?
                .iter()
                .filter_map(Entry::json)
                .any(|v| v["op"] == 5 && v["d"]["speaking"] == 1),
            "no SPEAKING on resume"
        );
        eprintln!(
            "S19 — pause {seconds} s, {} markers queued then five silences",
            next - first
        );
        next += 10;
    }
    case.patch(json!({"position":6000})).await?;
    let mut seek = None;
    for i in next..next + 60 {
        let p = packet(&case.log, &mut cur, &mut t).await?;
        if p.opus == SILENCE {
            continue;
        }
        let n = position(&p.opus)?;
        if n != i {
            seek = Some(n);
            break;
        }
    }
    let at = seek.context("seek missing")?;
    ensure!((298..=302).contains(&at), "seek at {at}");
    markers(&case.log, &mut cur, &mut t, None, at + 1..at + 11).await?;
    let mut events = case.log.mark();
    case.patch(json!({"track":{"encoded":null}})).await?;
    ensure!(
        native_only()
            || event(&case.log, &mut events, "TrackEndEvent").await?["reason"] == "stopped",
        "shutdown"
    );
    paused(&case.log, &mut cur, &mut t, None, at + 11).await?;
    let _short = case.play(30, None).await?;
    markers(&case.log, &mut cur, &mut t, None, 0..30).await?;
    silence(&case.log, &mut cur, &mut t).await?;
    ensure!(
        native_only()
            || event(&case.log, &mut events, "TrackEndEvent").await?["reason"] == "finished",
        "end"
    );
    let _last = case.play(250, None).await?;
    markers(&case.log, &mut cur, &mut t, None, 0..15).await?;
    case.delete().await?;
    let after = case.log.mark();
    let deleted = case.log.elapsed();
    ensure!(
        native_only()
            || event(&case.log, &mut events, "TrackEndEvent").await?["reason"] == "stopped",
        "DELETE during playback"
    );
    closed(&case.log, &mut events, 1000, "").await?;
    sleep(700 * MS).await;
    let tail = case.log.since(after)?;
    let n = tail.iter().filter(|e| e.rtp()).count();
    // udpqueue removes a packet before waiting for its deadline, freeing one slot among the twenty.
    ensure!(
        if rust() {
            n == 0
        } else {
            (1..=21).contains(&n)
        },
        "{n} packets after DELETE"
    );
    let count = case.log.since(cur)?.iter().filter(|e| e.rtp()).count() as u32;
    markers(&case.log, &mut cur, &mut t, None, 15..15 + count).await?;
    let off = case
        .log
        .since(0)?
        .iter()
        .filter_map(Entry::json)
        .filter(|v| v["op"] == 5 && v["d"]["speaking"] == 0)
        .count();
    ensure!(off == 1, "{off} SPEAKING 0");
    if rust() {
        return Ok(());
    }
    let last = tail
        .iter()
        .rfind(|e| e.rtp())
        .context("empty queue")?
        .at
        .saturating_sub(deleted);
    eprintln!("S19 — seek to marker {at}, {n} packets after DELETE, last at {last:?}");
    Ok(())
}
