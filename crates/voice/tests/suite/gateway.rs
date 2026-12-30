use super::*;
use std::net::SocketAddr;

async fn failed(case: &Case) -> Result<()> {
    let v = case
        .request("PATCH", json!({"voice":case.voice}), 500)
        .await?;
    ensure!(
        v["message"] == "Failed to connect to voice server",
        "connection text"
    );
    let state = case.get().await?;
    ensure!(
        state["state"]["connected"] == false,
        "connection still active"
    );
    ensure!(
        !case
            .log
            .since(0)?
            .iter()
            .filter_map(Entry::json)
            .any(|v| v["type"] == "WebSocketClosedEvent"),
        "close before 101"
    );
    Ok(())
}

compare!(s02, endpoints);
async fn endpoints() -> Result<()> {
    for scheme in ["", "ws://", "wss://", "http://"] {
        let mut cfg = config()?;
        cfg.path = "/audio/test".into();
        let mut case = Case::start(cfg).await?;
        case.voice["endpoint"] = json!(format!(
            "{scheme}voice.test:{}/audio/test",
            case.server.addr.port()
        ));
        case.connect().await?;
        ensure!(
            case.log
                .since(0)?
                .iter()
                .any(|e| matches!(e.channel, Channel::Upgrade(_))
                    && !e.sent
                    && e.bytes.starts_with(b"GET /audio/test?v=8 HTTP/1.1")),
            "URL v8"
        );
        case.delete().await?;
    }
    static PORTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _ports = tokio::time::timeout(Duration::from_secs(60), PORTS.lock()).await?;
    for (endpoint, port) in [("voice.test", 443), ("voice.test:80", 80)] {
        let mut case = Case::with_config(config()?, None, port).await?;
        case.voice["endpoint"] = json!(endpoint);
        case.connect()
            .await
            .with_context(|| format!("port {port}"))?;
        case.delete().await?;
    }
    Ok(())
}

compare!(s03, tls);
async fn tls() -> Result<()> {
    // Initialize TLS with the chain to be rejected before timing a
    // valid connection in the 500 ms profile. The ClientHello is still required.
    for cert in ["unknown", "wrong"] {
        let mut cfg = config()?;
        cfg.tls = identity(Path::new(&std::env::var("LVRS_TLS")?), cert)?;
        let mut case = Case::start(cfg).await?;
        if cert == "wrong" && std::env::var("LVRS_VERIFY").as_deref() == Ok("false") {
            case.connect().await?;
        } else {
            failed(&case).await?;
        }
        ensure!(
            case.log
                .since(0)?
                .iter()
                .any(|e| e.channel == Channel::Tls(0) && !e.sent),
            "ClientHello missing"
        );
        case.delete().await?;
    }
    Ok(())
}
compare!(s04, handshakes);
async fn handshakes() -> Result<()> {
    let mut warm = Case::start(config()?).await?;
    warm.connect().await?;
    warm.delete().await?;
    for fault in 0..6 {
        let mut cfg = config()?;
        cfg.handshake = Arc::new(move |_| match fault {
            0 => (2500 * MS, Handshake::Upgrade),
            1 => (3500 * MS, Handshake::Upgrade),
            2 => (Duration::ZERO, Handshake::Silent),
            3 => (Duration::ZERO, Handshake::Forbidden),
            _ => (Duration::ZERO, Handshake::Unavailable),
        });
        let mut c = Case::start(cfg).await?;
        if fault == 5 {
            c.server.stop_gateway();
            sleep(30 * MS).await;
        }
        if fault == 0 {
            let start = c.log.elapsed();
            c.connect().await.context("101 delayed by 2500 ms")?;
            ensure!(c.log.elapsed() - start >= 2500 * MS, "premature 101");
        } else {
            failed(&c).await?;
        }
        c.delete().await?;
    }
    Ok(())
}

compare!(s07, heartbeats);
async fn heartbeats() -> Result<()> {
    let mut cfg = config()?;
    cfg.edit = Arc::new(|_, v| match v["op"].as_u64() {
        Some(8) => {
            v["d"]["heartbeat_interval"] = json!(200);
            Some(2000 * MS)
        }
        Some(6) => {
            v["d"]["t"] = json!(0);
            Some(150 * MS)
        }
        _ => Some(Duration::ZERO),
    });
    let mut case = Case::start(cfg).await?;
    let (mut peer, _) = case.connect().await?;
    let first = peer.wait(3).await?;
    let second = peer.wait(3).await?;
    ensure!(
        first.at >= 2100 * MS && (140 * MS..300 * MS).contains(&(second.at - first.at)),
        "HELLO delayed"
    );
    let ping = case.get().await?["state"]["ping"]
        .as_u64()
        .context("ping")?;
    ensure!((130..=300).contains(&ping), "ping {ping}");
    let mark = case.log.mark();
    peer.json(json!({"op":8,"d":{"heartbeat_interval":13750.5}}))
        .await?;
    sleep(660 * MS).await;
    let count = case
        .log
        .since(mark)?
        .iter()
        .filter(|e| e.op() == Some(3))
        .count();
    ensure!(
        if rust() { count == 0 } else { count >= 2 },
        "VOX-037, HELLO doubled, {count}"
    );
    peer.json(json!({"op":8,"d":{"heartbeat_interval":0}}))
        .await?;
    let mut next = case.server.peer().await?;
    next.wait(7).await?;
    case.delete().await?;
    let mut cfg = config()?;
    cfg.edit = Arc::new(|_, v| {
        if v["op"] == 6 {
            return None;
        }
        if v["op"] == 8 {
            v["d"]["heartbeat_interval"] = json!(200);
        }
        Some(Duration::ZERO)
    });
    let mut case = Case::start(cfg).await?;
    let (mut peer, _) = case.connect().await?;
    peer.wait(3).await?;
    peer.wait(3).await?;
    sleep(330 * MS).await;
    let resumes = case
        .log
        .since(0)?
        .iter()
        .filter(|e| e.op() == Some(7))
        .count();
    ensure!(
        resumes == usize::from(rust()),
        "VOX-036, two missing ACKs, {resumes}"
    );
    case.delete().await
}

compare!(s08, sequences);
async fn sequences() -> Result<()> {
    let mut case = Case::start(config()?).await?;
    let (mut p, _) = case.connect().await?;
    for seq in [None, Some(12), Some(8)] {
        let mut v = json!({"op":180,"d":{}});
        if let Some(seq) = seq {
            v["seq"] = json!(seq);
        }
        p.json(v).await?;
        let beat = p.wait(3).await?.json().context("op 3")?;
        ensure!(beat["d"]["seq_ack"] == seq.unwrap_or(-1), "seq JSON");
    }
    p.binary(40000, 199, &[]).await?;
    p.close(Some(4015), "").await?;
    let mut next = case.server.peer().await?;
    let v = next.wait(7).await?.json().context("op 7")?;
    ensure!(
        v["d"]["seq_ack"] == if rust() { 40000 } else { -25536 },
        "VOX-031"
    );
    case.delete().await
}

compare!(s09, malformed);
async fn malformed() -> Result<()> {
    for fault in 0..7 {
        let mut c = Case::start(config()?).await?;
        let (p, _) = c.connect().await?;
        let msg = match fault {
            0 => Message::text("{"),
            1 => Message::text(json!({"op":18,"d":"x".repeat(40000)}).to_string()),
            2 => Message::binary(vec![0; 1_280_001]),
            3 => Message::binary(vec![0, 1]),
            4 => Message::text(
                json!({"op":2,"d":{"ip":p.udp.ip(),"port":p.udp.port(),"ssrc":1}}).to_string(),
            ),
            5 => {
                Message::text(json!({"op":4,"d":{"secret_key":vec![1;31],"mode":AES}}).to_string())
            }
            _ => Message::text(description("absent", [42; 32], 0).to_string()),
        };
        let delivery = p.send(msg).await;
        if fault != 2 {
            delivery?;
        }
        let mut n = c
            .server
            .peer()
            .await
            .with_context(|| format!("resume S09 case {fault}"))?;
        n.wait(7).await?;
        let entries = c.log.since(0)?;
        let code = entries
            .iter()
            .find(|e| !e.sent && e.kind == Kind::Close)
            .and_then(|e| e.bytes.get(..2))
            .map(|d| u16::from_be_bytes([d[0], d[1]]));
        // VOX-006/033. Beyond 1,280,000 bytes, Netty may cut
        // before the gateway has sent its Close 4000.
        ensure!(
            code == Some(4000) || (!rust() && fault == 2 && code.is_none()),
            "Close S09 case {fault}, code {code:?}"
        );
        c.delete().await?;
    }
    Ok(())
}

compare!(s10, closes);
async fn closes() -> Result<()> {
    let mut c = Case::start(config()?).await?;
    let (p, _) = c.connect().await?;
    p.send(Message::Ping(vec![42].into())).await?;
    sleep(Duration::from_secs(5)).await;
    let pong = c
        .log
        .since(0)?
        .iter()
        .any(|e| e.kind == Kind::Pong && !e.sent && e.bytes[..] == [42]);
    ensure!(pong == rust(), "VOX-040, Pong {pong}");
    p.cut().await?;
    c.server.peer().await?.wait(7).await?;
    c.delete().await?;
    let codes = (1000..=4022).chain([4999, 0]).collect::<Vec<_>>();
    for block in codes.chunks(48) {
        // The fake server accepts at most 256 sockets, resumes included.
        let mut case = Case::start(config()?).await?;
        for &code in block {
            for reason in ["", "test"] {
                close_code(&mut case, code, reason)
                    .await
                    .with_context(|| format!("code {code}, reason {reason}"))?;
            }
        }
        case.delete().await?;
    }
    Ok(())
}

async fn close_code(case: &mut Case, code: u16, reason: &str) -> Result<()> {
    let (p, _) = case.connect().await?;
    let mut at = case.log.mark();
    p.close((code != 0).then_some(code), reason).await?;
    let retry =
        matches!(code,1001|1004..=1006|1015..=2999|4000..=4003|4005|4006|4009|4012|4015|4016|4020);
    if retry {
        let mut n = case.server.peer().await?;
        n.wait(if code == 4006 { 0 } else { 7 }).await?;
        at = case.log.mark();
        n.close(Some(4014), "").await?;
    }
    let v = event(&case.log, &mut at, "WebSocketClosedEvent").await?;
    if rust() && !retry {
        let close = case
            .log
            .wait(&mut 0, IO, |e| {
                e.channel == Channel::Voice(p.id) && !e.sent && e.kind == Kind::Close
            })
            .await?;
        if code == 0 {
            ensure!(close.bytes.is_empty(), "echo without a code");
        } else {
            ensure!(
                close.bytes.starts_with(&code.to_be_bytes())
                    && &close.bytes[2..] == reason.as_bytes(),
                "Close echo"
            );
        }
    }
    let expected = if retry {
        4014
    } else if code == 0 {
        -1
    } else {
        i32::from(code)
    };
    ensure!(
        v["code"] == expected
            && v["byRemote"] == true
            && v["reason"] == if retry || code == 0 { "" } else { reason },
        "close event, code received {}",
        v["code"]
    );
    let update = event(&case.log, &mut at, "playerUpdate").await?;
    ensure!(
        update["state"]["connected"] == false,
        "connection still active"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn s20() -> Result<()> {
    let loaded = std::env::var("LVRS_LOAD").as_deref() == Ok("1");
    let worker = loaded.then(|| {
        std::thread::spawn(|| {
            let end = std::time::Instant::now() + Duration::from_secs(140);
            while std::time::Instant::now() < end {
                std::hint::spin_loop();
            }
        })
    });
    let participants = if std::env::var("LVRS_SIDE").as_deref() == Ok("both") {
        2
    } else {
        1
    };
    let barrier = tokio::sync::Barrier::new(participants);
    let result = pair(async || timing(&barrier).await).await;
    drop(worker);
    result
}

async fn timing(barrier: &tokio::sync::Barrier) -> Result<()> {
    let buffer = std::env::var("LVRS_BUFFER")?.parse::<u32>()?;
    let mut c = Case::start(config()?).await?;
    let (_, mut transport) = c.connect().await?;
    tokio::time::timeout(Duration::from_secs(60), barrier.wait()).await?;
    let _track = c.play(3400, None).await?;
    let mut cursor = 0;
    let mut last = None;
    let mut gaps = Vec::with_capacity(3000);
    for expected in 0..=3000 {
        let entry = c.log.wait(&mut cursor, IO, Entry::rtp).await?;
        ensure!(
            position(&transport.open(&entry.bytes)?.opus).with_context(|| format!(
                "marker {expected}, last intervals {:?}",
                &gaps[gaps.len().saturating_sub(3)..]
            ))? == expected,
            "RTP order at {expected}"
        );
        if let Some(t) = last {
            gaps.push(entry.at - t);
        }
        last = Some(entry.at);
    }
    // RTP-043/047. The pause takes effect between the request and its response.
    // The markers received in this interval do not prove the size of the queue.
    let request = c.log.mark();
    c.patch(json!({"paused":true})).await?;
    let response = c.log.mark();
    let mut after_request = 0;
    let mut after_response = 0;
    for n in 3001..=3400 {
        let p = packet(&c.log, &mut cursor, &mut transport).await?;
        if p.opus == SILENCE {
            break;
        }
        ensure!(position(&p.opus)? == n, "marker after pause");
        after_request += u32::from(cursor > request);
        after_response += u32::from(cursor > response);
    }
    for _ in 0..4 {
        ensure!(
            packet(&c.log, &mut cursor, &mut transport).await?.opus == SILENCE,
            "silence"
        );
    }
    let capacity = if rust() || buffer == 0 {
        0
    } else if buffer < 40 {
        20
    } else {
        buffer / 20
    };
    const IN_FLIGHT: u32 = 5;
    ensure!(
        after_response <= capacity + IN_FLIGHT && after_request + IN_FLIGHT >= capacity,
        "buffer {buffer}, {after_request} markers after request, {after_response} after response"
    );
    gaps.sort_unstable();
    eprintln!(
        "S20 Rust={} buffer={buffer} load={} median={:?} p99={:?} max={:?} after_pause={after_request} after_response={after_response}",
        rust(),
        std::env::var("LVRS_LOAD")?,
        (gaps[1499] + gaps[1500]) / 2,
        gaps[2969],
        gaps[2999]
    );
    c.delete().await
}

compare!(s11, resume);
async fn resume() -> Result<()> {
    for replace in [false, true] {
        let mut cfg = config()?;
        cfg.handshake = Arc::new(|id| {
            (
                if id == 1 { 1000 * MS } else { Duration::ZERO },
                Handshake::Upgrade,
            )
        });
        let mut c = Case::start(cfg).await?;
        let (p, mut t) = c.connect().await?;
        let _track = c.play(200, None).await?;
        let mut cur = 0;
        markers(&c.log, &mut cur, &mut t, None, 0..10).await?;
        let mut at = c.log.mark();
        p.close(Some(4015), "").await?;
        c.log
            .wait(&mut at, IO, |e| e.channel == Channel::Upgrade(1) && !e.sent)
            .await?;
        let before = c.get().await?;
        ensure!(before["state"]["connected"] == false, "VOX-084");
        if replace {
            // VOX-063. The first socket to open may be Koe's late resume
            // of the old session. Look for the new IDENTIFY.
            c.patch(json!({"voice":c.voice})).await?;
            let mut pos = at;
            let id = c
                .log
                .wait(&mut pos, IO, |e| !e.sent && e.op() == Some(0))
                .await
                .context("IDENTIFY during resume")?;
            ensure!(
                matches!(id.channel,Channel::Voice(i) if i>=2),
                "new identification"
            );
            c.log
                .wait(&mut pos, IO, |e| {
                    e.channel == id.channel && e.sent && e.op() == Some(4)
                })
                .await?;
            sleep(1050 * MS).await;
            let events = c.log.since(at)?;
            let ghosts = events
                .iter()
                .filter(|e| !e.sent && e.op() == Some(7))
                .count();
            let closes = events
                .iter()
                .filter(|e| {
                    e.json()
                        .is_some_and(|j| j["type"] == "WebSocketClosedEvent")
                })
                .count();
            eprintln!(
                "S11 Rust={} during resume, late RESUME {ghosts}, closes {closes}",
                rust()
            );
            ensure!(!rust() || ghosts == 0, "phantom RESUME");
            closed(&c.log, &mut at, 1000, "").await.context("VOX-098")?;
        } else {
            let mut n = c.server.peer().await?;
            let resume = n.wait(7).await?.json().context("op 7")?;
            ensure!(
                resume["d"]
                    == json!({"server_id":GUILD,"session_id":"session","token":"<masked>","video":true,"seq_ack":-1}),
                "op 7 fields"
            );
            markers(&c.log, &mut cur, &mut t, None, 10..75).await?;
            let after = c.get().await?;
            ensure!(
                after["state"]["connected"] == true
                    && before["state"]["ping"] == after["state"]["ping"],
                "VOX-085"
            );
            ensure!(
                !c.log.since(at)?.iter().any(|e| e
                    .json()
                    .is_some_and(|j| j["type"] == "WebSocketClosedEvent")),
                "close during RESUME"
            );
        }
        c.delete().await?;
    }
    for ready in [false, true] {
        let mut cfg = config()?;
        cfg.edit = Arc::new(move |_, v| {
            (!matches!(v["op"].as_u64(), Some(4 | 9)) && (ready || v["op"] != 2))
                .then_some(Duration::ZERO)
        });
        let mut c = Case::start(cfg).await?;
        c.patch(json!({"voice":c.voice})).await?;
        let mut at = 0;
        for i in 0..4 {
            let mut p = c.server.peer().await?;
            ensure!(p.id == i, "connection number");
            p.wait(if ready && i > 0 { 7 } else { 0 })
                .await
                .with_context(|| format!("4015 repeated, READY={ready}, socket {i}"))?;
            if ready {
                if i > 0 {
                    p.json(fake_discord::ready(p.udp, SSRC, &[AES.into()]))
                        .await?;
                }
                p.wait(1).await?;
            }
            at = c.log.mark();
            p.close(Some(4015), "end").await?;
        }
        closed(&c.log, &mut at, 4015, "end").await?;
        c.delete().await?;
    }
    let mut c = Case::start(config()?).await?;
    c.connect().await?;
    let _track = c.play(120, None).await?;
    c.log.wait(&mut 0, IO, Entry::rtp).await?;
    c.server.stop_gateway();
    let end = event(&c.log, &mut 0, "WebSocketClosedEvent").await?;
    ensure!(
        end["code"] == 1006
            && end["byRemote"] == false
            && end["reason"].as_str().is_some_and(|s| !s.is_empty()),
        "VOX-046"
    );
    c.delete().await
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn retry_spacing() -> Result<()> {
    play_case(
        &|| async {
            let mut c = Case::start(config()?).await?;
            let (mut peer, mut t) = c.connect().await?;
            let _track = c.play(300, None).await?;
            let start = c.log.elapsed();
            let mut last = start;
            // VOX-044. RESUMED rearms the attempts but must not lift the rate limit.
            for n in 0..5 {
                peer.close(Some(4015), "").await?;
                peer = c.server.peer().await?;
                let resume = peer.wait(7).await?;
                let delay = resume.at - last;
                if n == 0 {
                    ensure!(delay < 900 * MS, "first resume delayed by {delay:?}");
                } else {
                    // Measured at reception, after DNS, TLS and the sending of RESUME.
                    ensure!(delay >= 900 * MS, "resumes too close together, {delay:?}");
                }
                last = resume.at;
                c.log
                    .wait(&mut 0, IO, |e| {
                        e.sent && e.channel == Channel::Voice(peer.id) && e.op() == Some(9)
                    })
                    .await?;
            }
            ensure!(last - start >= 4000 * MS, "five resumes in under 4 s");
            markers(&c.log, &mut 0, &mut t, None, 0..200).await?;
            ensure!(
                !c.log.since(0)?.iter().any(|e| e
                    .json()
                    .is_some_and(|v| v["type"] == "WebSocketClosedEvent")),
                "visible resume"
            );
            c.delete().await
        },
        true,
    )
    .await?;
    Ok(())
}

compare!(s12, invalid_session);
async fn invalid_session() -> Result<()> {
    let mut cfg = config()?;
    cfg.edit = Arc::new(|_, v| (v["op"] != 2).then_some(Duration::ZERO));
    let mut c = Case::start(cfg).await?;
    c.patch(json!({"voice":c.voice})).await?;
    let mut p = c.server.peer().await?;
    p.wait(0).await?;
    p.close(Some(4006), "").await?;
    closed(&c.log, &mut 0, 4006, "").await?;
    c.delete().await?;
    let mut cfg = config()?;
    cfg.edit = Arc::new(|id, v| {
        if id == 1 && v["op"] == 2 {
            v["d"]["ssrc"] = json!(123);
        }
        Some(if id == 1 && v["op"] == 4 {
            200 * MS
        } else {
            Duration::ZERO
        })
    });
    let mut c = Case::start(cfg).await?;
    let (p, mut t) = c.connect().await?;
    let _track = c.play(500, None).await?;
    let mut cursor = 0;
    markers(&c.log, &mut cursor, &mut t, None, 0..10).await?;
    let mut at = c.log.mark();
    p.close(Some(4006), "").await?;
    let mut n = c.server.peer().await?;
    n.wait(0).await?;
    n.wait(1).await?;
    ensure!(
        event(&c.log, &mut at, "playerUpdate").await?["state"]["connected"] == true,
        "READY missing"
    );
    let calls = c.calls();
    sleep(120 * MS).await;
    ensure!(c.calls() == calls, "RTP-058, call during renegotiation");
    n.transport().await?;
    for expected in 10..50 {
        let entry = c.log.wait(&mut cursor, IO, Entry::rtp).await?;
        if entry.bytes[8..12] == 123u32.to_be_bytes() {
            t.ready(123);
            t.rekey(AES, n.key)?;
            if rust() {
                ensure!(
                    position(&t.open(&entry.bytes)?.opus)? == expected,
                    "first marker after 4006"
                );
                markers(&c.log, &mut cursor, &mut t, None, expected + 1..60).await?;
            } else {
                let timestamp = u32::from_be_bytes(entry.bytes[4..8].try_into()?);
                eprintln!("S12 Java before 4006 {expected} markers, next timestamp {timestamp}");
                ensure!(
                    timestamp > expected * 960 && timestamp % 960 == 0,
                    "loss expected during op 4"
                );
                let resumed = timestamp / 960;
                t.skip_before_first(resumed - expected)?;
                ensure!(
                    position(&t.open(&entry.bytes)?.opus)? == resumed,
                    "marker after the RTP-058 loss"
                );
                markers(&c.log, &mut cursor, &mut t, None, resumed + 1..resumed + 10).await?;
            }
            return c.delete().await;
        }
        ensure!(
            position(&t.open(&entry.bytes)?.opus)? == expected,
            "pending marker"
        );
    }
    bail!("SSRC after 4006")
}

compare!(s15, video);
async fn video() -> Result<()> {
    let mut c = Case::start(config()?).await?;
    let (mut p, mut t) = c.connect().await?;
    let _track = c.play(300, None).await?;
    let mut cur = 0;
    markers(&c.log, &mut cur, &mut t, None, 0..5).await?;
    p.wait(5).await?;
    for playing in [true, false] {
        if !playing {
            let buffered = c.log.since(cur)?.iter().filter(|e| e.rtp()).count() as u32;
            markers(&c.log, &mut cur, &mut t, None, 5..5 + buffered).await?;
            c.patch(json!({"paused":true})).await?;
            paused(&c.log, &mut cur, &mut t, None, 5 + buffered).await?;
        }
        p.json(json!({"op":11,"d":{"user_ids":[MEMBER.to_string()]}}))
            .await?;
        let at = c.log.mark();
        for camera in [true, false] {
            let mut d = json!({"user_id":MEMBER.to_string(),"audio_ssrc":89});
            if camera {
                d["video_ssrc"] = json!(97);
                d["streams"] = json!([{"ssrc":98},{"ssrc":99}]);
            }
            p.json(json!({"op":12,"d":d})).await?;
            let sink = p.wait(15).await?.json().context("op 15")?;
            ensure!(
                sink["d"]
                    == if camera {
                        json!({"any":0,"98":0,"99":0})
                    } else {
                        json!({"any":0})
                    },
                "video stream {camera}"
            );
            if playing {
                ensure!(
                    p.wait(5).await?.json().context("op 5")?["d"]["speaking"] == 1,
                    "speaking"
                );
            }
        }
        p.json(json!({"op":13,"d":{"user_id":"998"}})).await?;
        ensure!(
            p.wait(15).await?.json().context("op 15")?["d"] == json!({"any":0}),
            "unknown start"
        );
        p.json(json!({"op":18,"seq":90,"d":{}})).await?;
        let beat = p.wait(3).await?.json().context("op 3")?;
        ensure!(beat["d"]["seq_ack"] == 90, "op 18");
        ensure!(
            c.log
                .since(at)?
                .iter()
                .filter(|e| !e.sent && e.op() == Some(5))
                .count()
                == if playing { 2 } else { 0 },
            "RTP-051"
        );
    }
    c.delete().await
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn mutations() -> Result<()> {
    if std::env::var("LVRS_SIDE").as_deref() == Ok("reference") {
        return Ok(());
    }
    play_case(&mutate_json, true).await?;
    Ok(())
}

async fn mutate_json() -> Result<()> {
    let mut c = Case::start(config()?).await?;
    let (p, _) = c.connect().await?;
    let samples = [
        ready(p.udp, SSRC, &[AES.into()]),
        description(AES, [0; 32], 1),
        json!({"op":6,"d":{"t":42}}),
        json!({"op":8,"d":{"heartbeat_interval":1000}}),
        json!({"op":9,"d":{}}),
        json!({"op":11,"d":{"user_ids":["1"]}}),
        json!({"op":12,"d":{"user_id":"2","video_ssrc":2,"streams":[{"ssrc":1}]}}),
        json!({"op":13,"d":{"user_id":"2"}}),
        json!({"op":18,"seq":5,"d":{}}),
        json!({"op":21,"d":{"transition_id":1,"protocol_version":1}}),
        json!({"op":22,"d":{"transition_id":1}}),
        json!({"op":24,"d":{"epoch":1,"protocol_version":1}}),
    ];
    c.delete().await?;
    let mut mutations = Vec::new();
    for v in samples {
        for key in v["d"].as_object().context("body")?.keys() {
            for value in [Value::Null, json!(-1), json!([{}, 1]), json!(u64::MAX)] {
                let mut msg = v.clone();
                msg["d"][key] = value;
                mutations.push(Message::text(msg.to_string()));
            }
        }
        let mut msg = v.clone();
        msg["seq"] = json!({});
        mutations.push(Message::text(msg.to_string()));
        let text = v.to_string();
        mutations.push(Message::text(text[..text.len() / 2].to_owned()));
    }
    mutations.push(Message::text(
        json!({"op":11,"d":{"user_ids":vec!["1";1025]}}).to_string(),
    ));
    mutations.push(Message::text(
        json!({"op":12,"d":{"user_id":"1","video_ssrc":1,"streams":vec![json!({"ssrc":0});17]}})
            .to_string(),
    ));
    for (i, msg) in mutations.into_iter().enumerate() {
        let (p, _) = c.connect().await?;
        let mut at = c.log.mark();
        p.send(msg).await?;
        let _ = p.send(Message::Ping(vec![42].into())).await;
        let response = c
            .log
            .wait(&mut at, IO, |e| {
                !e.sent
                    && e.channel == Channel::Voice(p.id)
                    && matches!(e.kind, Kind::Pong | Kind::Close)
            })
            .await
            .with_context(|| format!("mutation {i}"))?;
        ensure!(
            response.kind == Kind::Pong || response.bytes.starts_with(&4000u16.to_be_bytes()),
            "mutation {i}"
        );
        c.delete().await?;
        // A rejected message may already have triggered a resume.
        if response.kind == Kind::Close {
            c = Case::start(config()?).await?;
        }
    }
    Ok(())
}

compare!(s16, replace_transport);
async fn replace_transport() -> Result<()> {
    for delay in [Duration::ZERO, 60 * MS] {
        second_ready(delay).await?;
    }
    Ok(())
}

async fn second_ready(delay: Duration) -> Result<()> {
    let mut cfg = config()?;
    cfg.secondary_ip = Some(
        tokio::time::timeout(IO, tokio::net::lookup_host("second.test:443"))
            .await??
            .next()
            .context("secondary address")?
            .ip(),
    );
    let count = std::sync::atomic::AtomicU32::new(0);
    cfg.edit = Arc::new(move |_, v| {
        if v["op"] == 4 && count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0 {
            v["d"]["secret_key"] = json!([77u8; 32].to_vec());
            return Some(delay);
        }
        Some(Duration::ZERO)
    });
    let mut c = Case::start(cfg).await?;
    let (mut p, mut t) = c.connect().await?;
    let _track = c.play(200, None).await?;
    let mut cur = 0;
    markers(&c.log, &mut cur, &mut t, None, 0..10).await?;
    p.wait(5).await?;
    p.json(description(XCHACHA, [54; 32], 0)).await?;
    ensure!(
        p.wait(5).await?.json().context("op 5")?["d"]["speaking"] == 1,
        "op 5 after op 4"
    );
    let mut changed = false;
    for n in 10..42 {
        let e = c.log.wait(&mut cur, IO, Entry::rtp).await?;
        let packet = match t.open(&e.bytes) {
            Ok(p) => p,
            Err(_) if !changed => {
                changed = true;
                t.rekey(XCHACHA, [54; 32])?;
                t.open(&e.bytes)?
            }
            Err(e) => return Err(e),
        };
        ensure!(position(&packet.opus)? == n, "marker after op 4");
    }
    ensure!(changed, "transport change");
    let udp = c.server.udp[1]
        .as_ref()
        .context("secondary socket")?
        .local_addr()?;
    ensure!(
        udp.ip() != p.udp.ip() && udp.port() != p.udp.port(),
        "UDP address unchanged"
    );
    p.json(ready(udp, 1122, &[AES.into()])).await?;
    p.wait(1).await?;
    ensure!(
        p.wait(5).await?.json().context("op 5")?["d"]["ssrc"] == 1122,
        "new SSRC"
    );
    ensure!(
        p.wait(12).await?.json().context("op 12")?["d"]["audio_ssrc"] == 1122,
        "op 12"
    );
    // RTP-046. The reference's queues can drain in parallel.
    // Check every packet up to the end, without sorting an arbitrary window.
    let mut old_end = 42;
    let mut first_new = None;
    let mut new = Transport::new(AES, [77; 32], 1122)?;
    for _ in 42..200 {
        let e = c.log.wait(&mut cur, IO, Entry::rtp).await?;
        let Channel::Udp { local, .. } = e.channel else {
            bail!("socket UDP")
        };
        let packet = if local == udp {
            if first_new.is_none() {
                let timestamp = u32::from_be_bytes(e.bytes[4..8].try_into()?);
                ensure!(timestamp % 960 == 0, "timestamp after READY");
                first_new = Some(timestamp / 960);
                new.skip_before_first(timestamp / 960)?;
            }
            new.open(&e.bytes)?
        } else {
            ensure!(
                local == p.udp && (!rust() || first_new.is_none()),
                "old socket"
            );
            old_end += 1;
            t.open(&e.bytes)?
        };
        let n = position(&packet.opus)?;
        ensure!(n < 200 && n * 960 == packet.timestamp, "S16 marker {n}");
        if n == 199 {
            break;
        }
    }
    silence(&c.log, &mut cur, &mut new).await?;
    let first_new = first_new.context("no packet on the new port")?;
    // RTP-031 and 058. Koe can consume frames between READY and op 4,
    // even without a new IDENTIFY. In Rust we must never lose a marker.
    let skipped = first_new
        .checked_sub(old_end)
        .context("duplicated markers")?;
    eprintln!(
        "S16 Rust={} op 4 at {delay:?}, old until {}, new at {first_new}, {skipped} markers skipped",
        rust(),
        old_end - 1
    );
    if rust() {
        ensure!(skipped == 0, "RTP-058");
    } else {
        ensure!(old_end > 42, "RTP-046, old queue empty");
        ensure!(delay.is_zero() || skipped > 0, "RTP-058, loss expected");
    }
    c.delete().await
}

compare!(s17, discover);
async fn discover() -> Result<()> {
    let mut cfg = config()?;
    let addr: SocketAddr = "192.0.2.7:3860".parse()?;
    cfg.discovery = Arc::new(move |i, _, reply| {
        match i {
            0..=2 => return None,
            3 => reply.truncate(73),
            4 => reply.push(0),
            _ => {
                *reply = discovery_response(123, addr);
                reply[..8].fill(42);
            }
        }
        Some(Duration::ZERO)
    });
    let mut c = Case::start(cfg).await?;
    c.connect().await?;
    let entries = c.log.since(0)?;
    let v = entries
        .iter()
        .find(|e| e.op() == Some(1))
        .and_then(Entry::json)
        .context("op 1")?;
    ensure!(
        v["d"]["address"] == addr.ip().to_string() && v["d"]["port"] == addr.port(),
        "made-up external address"
    );
    let times = |log: &Journal| -> Result<Vec<_>> {
        Ok(log
            .since(0)?
            .iter()
            .filter(|e| matches!(e.channel, Channel::Udp { .. }) && !e.sent)
            .map(|e| e.at)
            .collect())
    };
    let sent = times(&c.log)?;
    ensure!(
        sent.len() == 6
            && sent
                .windows(2)
                .all(|w| (850 * MS..1200 * MS).contains(&(w[1] - w[0]))),
        "UDP discovery {sent:?}"
    );
    c.delete().await?;
    let mut cfg = config()?;
    cfg.discovery = Arc::new(|_, _, _| None);
    let mut c = Case::start(cfg).await?;
    c.patch(json!({"voice":c.voice})).await?;
    c.server.peer().await?.wait(16).await?;
    let _track = c.play(150, None).await?;
    sleep(Duration::from_secs(75)).await;
    ensure!(
        times(&c.log)?.len() == 10 && !c.log.since(0)?.iter().any(|e| e.op() == Some(1) || e.rtp()),
        "UDP trials"
    );
    ensure!(
        c.calls().unwrap_or_default() == 0 && c.get().await?["state"]["connected"] == true,
        "RTP-005"
    );
    if !native_only() {
        ensure!(
            event(&c.log, &mut 0, "TrackEndEvent").await?["reason"] == "cleanup",
            "VOX-099"
        );
    }
    c.delete().await
}

compare!(s21, datagrams);
async fn datagrams() -> Result<()> {
    let mut c = Case::start(config()?).await?;
    let (_, mut t) = c.connect().await?;
    let _track = c.play(250, None).await?;
    let mut cur = 0;
    let entry = c.log.wait(&mut cur, IO, Entry::rtp).await?;
    ensure!(position(&t.open(&entry.bytes)?.opus)? == 0, "first packet");
    let Channel::Udp { peer, .. } = entry.channel else {
        bail!("port RTP")
    };
    for port in [discovery(&c.log)?, peer] {
        for _ in 0..256 {
            c.server.datagram(0, port, &entry.bytes).await?;
            c.server.datagram(0, port, b"udp").await?;
        }
    }
    // RTP-070. Keep receiving valid and stray packets throughout
    // playback, even after the receive buffer is saturated.
    let flood = async {
        let mut interval = tokio::time::interval(2 * MS);
        for _ in 0..300 {
            interval.tick().await;
            c.server.datagram(0, peer, &entry.bytes).await?;
            c.server.datagram(0, peer, b"udp").await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(flood, markers(&c.log, &mut cur, &mut t, None, 1..30))?;
    c.server.close_udp(0)?;
    let start = c.get().await?["state"]["position"]
        .as_u64()
        .context("position")?;
    sleep(800 * MS).await;
    let state = c.get().await?;
    ensure!(
        state["state"]["connected"] == true
            && state["state"]["position"].as_u64().context("position")? > start + 450,
        "RTP-049"
    );
    c.delete().await
}

compare!(s31, waiting_for_dave);
async fn waiting_for_dave() -> Result<()> {
    for seconds in [5, 75] {
        let mut cfg = config()?;
        cfg.dave = 1;
        let mut c = Case::start(cfg).await?;
        let (mut p, mut t) = c.connect().await?;
        // A listener is there: the track waits for them, unlike in S34.
        p.json(json!({"op":11,"d":{"user_ids":[MEMBER.to_string()]}}))
            .await?;
        let _track = c.play(200, None).await?;
        let at = c.log.mark();
        sleep(Duration::from_secs(seconds)).await;
        ensure!(
            !c.log
                .since(at)?
                .iter()
                .any(|e| e.rtp() || e.op() == Some(5)),
            "RTP-059, activity without a key"
        );
        ensure!(
            c.calls().unwrap_or_default() == 0,
            "source called without a key"
        );
        if seconds == 5 {
            let mut member = Authority::new(CHANNEL)?
                .prepare(&mut p, BOT, MEMBER, Creator::Bot, 0, true)
                .await?;
            markers(&c.log, &mut 0, &mut t, Some(&mut member), 0..20).await?;
        } else if !native_only() {
            ensure!(
                event(&c.log, &mut 0, "TrackEndEvent").await?["reason"] == "cleanup",
                "VOX-099"
            );
        }
        c.delete().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "crates/voice/check"]
async fn addresses() -> Result<()> {
    play_case(
        &|| async {
            use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
            for allow in 0..=2 {
                let checks = Arc::new(AtomicUsize::new(0));
                let mut settings = client::native::config()?;
                let n = checks.clone();
                settings.allowed = Arc::new(move |_| n.fetch_add(1, SeqCst) < allow);
                let mut c = Case::with_config(config()?, Some(settings), 0).await?;
                if allow == 0 {
                    failed(&c).await?;
                    ensure!(
                        !c.log
                            .since(0)?
                            .iter()
                            .any(|e| matches!(e.channel, Channel::Tls(_))),
                        "TLS to a rejected address"
                    );
                } else {
                    let mut at = 0;
                    if allow == 1 {
                        c.patch(json!({"voice":c.voice})).await?;
                        c.server.peer().await?.wait(0).await?;
                        ensure!(
                            !c.log
                                .since(0)?
                                .iter()
                                .any(|e| matches!(e.channel, Channel::Udp { .. })),
                            "UDP to a rejected address"
                        );
                    } else {
                        let (p, _) = c.connect().await?;
                        at = c.log.mark();
                        p.close(Some(4015), "").await?;
                    }
                    let v = event(&c.log, &mut at, "WebSocketClosedEvent").await?;
                    ensure!(
                        v["code"] == 1006 && v["byRemote"] == false,
                        "address rejected"
                    );
                }
                ensure!(
                    checks.load(SeqCst) >= if allow == 2 { 5 } else { allow + 1 },
                    "address check not called again"
                );
                c.delete().await?;
            }
            Ok(())
        },
        true,
    )
    .await?;
    Ok(())
}

compare!(s33, settings);
async fn settings() -> Result<()> {
    let policy = std::env::var("LVRS_POLICY")?;
    let fast = std::env::var("LVRS_VERIFY").as_deref() == Ok("false");
    let mut cfg = config()?;
    cfg.modes = vec!["unknown".into(), XCHACHA.into(), AES.into()];
    cfg.handshake = Arc::new(move |i| {
        if i > 0 && fast {
            (Duration::ZERO, Handshake::Silent)
        } else {
            (Duration::ZERO, Handshake::Upgrade)
        }
    });
    let mut c = Case::start(cfg).await?;
    let (p, t) = c.connect().await?;
    if matches!(&*policy, "serverOrder" | "empty" | "preferring") {
        ensure!(t.mode == XCHACHA, "mode order {policy}");
    }
    if fast {
        let at = c.log.elapsed();
        p.close(Some(4015), "").await?;
        let end = event(&c.log, &mut 0, "WebSocketClosedEvent").await?;
        let delay = c.log.elapsed() - at;
        ensure!(
            end["code"] == 1006 && (1300 * MS..3400 * MS).contains(&delay),
            "VCF-006, three 500 ms delays, got {delay:?}"
        );
        let mut cfg = config()?;
        cfg.handshake = Arc::new(|_| (1000 * MS, Handshake::Upgrade));
        let short = Case::start(cfg).await?;
        failed(&short).await?;
        short.delete().await?;
    }
    c.delete().await
}
