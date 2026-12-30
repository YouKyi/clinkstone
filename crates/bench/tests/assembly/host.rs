use super::*;
use futures_util::SinkExt;
use tokio_tungstenite::{WebSocketStream, tungstenite::Error};

type Bridge = WebSocketStream<TcpStream>;

#[tokio::test]
#[ignore = "tools/bench host"]
async fn routes() -> Result<()> {
    let c = Client::open(RUST).await?;
    let password = env::var(PASSWORD)?;
    let encoded = password
        .as_bytes()
        .iter()
        .map(|b| format!("%{b:02x}"))
        .collect::<Vec<_>>()
        .concat();
    for (path, auth, status) in [
        ("/fixture", false, 401),
        ("/fixture/redirect", true, 302),
        ("/fixture/echo?query=one+%2B+two", true, 201),
        (&format!("/fixture?secret={password}"), true, 400),
        (&format!("/fixture/{encoded}"), true, 400),
        ("/%62ridge/v1/frames", true, 404),
        ("/fixture/%2e.", true, 400),
        ("/fixture/%2F", true, 400),
        ("/fixture/%5c", true, 400),
        ("/fixture/%3B", true, 400),
        ("/fixture/%25", true, 400),
        ("/fixture/%00", true, 400),
    ] {
        timeout(IO, async {
            let (mut client, conn) =
                http1::handshake(TokioIo::new(TcpStream::connect(c.host).await?)).await?;
            tokio::spawn(async move {
                let _ = timeout(IO, conn).await;
            });
            let mut req = Request::builder()
                .method(if status == 201 { "POST" } else { "GET" })
                .uri(path)
                .header("host", c.host)
                .header("x-client-secret", &password)
                .header("cookie", "client=1")
                .header("content-type", "application/octet-stream");
            if auth {
                req = req.header("authorization", &password)
            }
            let data = Bytes::from_static(b"\0\xffpayload");
            let reply = client
                .send_request(req.body(Full::new(data.clone()))?)
                .await?;
            ensure!(
                reply.status().as_u16() == status,
                "relay status {}, expected {status}",
                reply.status()
            );
            if status == 302 {
                ensure!(reply.headers()["location"] == "/fixture")
            }
            if status == 201 {
                ensure!(
                    reply.headers()["x-fixture"] == "intercepted"
                        && reply.headers()["content-type"] == "application/octet-stream"
                );
                ensure!(
                    Limited::new(reply.into_body(), 1024)
                        .collect()
                        .await
                        .map_err(|_| anyhow::anyhow!("body"))?
                        .to_bytes()
                        == data
                );
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    }
    let song = rest(
        RUST,
        "GET",
        "/fixture/lyrics/%C3%89t%C3%A9%20bleu",
        Value::Null,
        200,
    )
    .await?;
    ensure!(song.as_str().is_some_and(|s| s.len() == 3 << 20));
    let list = c.load("fixture:playlist").await?;
    ensure!(
        list["data"]["tracks"]
            .as_array()
            .is_some_and(|a| a.len() == 8000)
    );
    let create = format!("{}/fixture/create", c.url(GUILD)).replace("sessions", "%73essions");
    ensure!(rest(RUST, "POST", &create, Value::Null, 200).await? == true);
    counts(1, 0).await?;
    c.delete().await?;
    counts(0, 0).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn unread() -> Result<()> {
    let c = Client::open(REF).await?;
    c.patch(json!({})).await?;
    let tcp = tokio::net::TcpSocket::new_v4()?;
    tcp.set_recv_buffer_size(4096)?;
    let addr = timeout(IO, tokio::net::lookup_host(REF))
        .await??
        .find(|a| a.is_ipv4())
        .context("address")?;
    let tcp = timeout(IO, tcp.connect(addr)).await??;
    let mut req = format!("ws://{REF}/bridge/v1/frames").into_client_request()?;
    req.headers_mut()
        .insert("authorization", env::var(PASSWORD)?.parse()?);
    let (mut socket, _) =
        timeout(IO, client_async_with_config(req, tcp, Some(ws_config()))).await??;
    timeout(IO, socket.send(Message::binary(open(&c, 1)))).await??;
    let channels = async || -> Result<u64> {
        rest(REF, "GET", "/fixture", Value::Null, 200).await?["channels"]
            .as_u64()
            .context("channels")
    };
    timeout(IO, async {
        while channels().await? != 1 {
            sleep(20 * MS).await
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    // A control channel stays open. Each request on the other one produces a five-byte GONE.
    let send = async {
        for _ in 0..800_000 {
            socket.feed(Message::binary(vec![2, 0, 0, 0, 2, 1])).await?;
        }
        socket.flush().await
    };
    let _ = timeout(IO, send).await;
    timeout(2 * IO, async {
        while channels().await? != 0 {
            sleep(200 * MS).await
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("the bridge keeps a client that no longer reads")??;
    c.delete().await
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn close() -> Result<()> {
    let c = Client::open(RUST).await?;
    c.patch(json!({"track":{"identifier":"fixture:markers"}}))
        .await?;
    counts(1, 1).await?;
    let mut cursor = c.log.mark();
    command(&c, "close").await?;
    let frame = c
        .log
        .wait(&mut cursor, IO, |e| e.kind == Kind::Close)
        .await?;
    ensure!(frame.bytes[..2] == 4003u16.to_be_bytes() && &frame.bytes[2..] == b"fixture");
    counts(0, 0).await?;
    Ok(())
}

async fn checkpoint(name: &str) -> Result<()> {
    let signal = format!("/result/{name}");
    std::fs::write(&signal, b"")?;
    timeout(IO, async {
        while Path::new(&signal).exists() {
            sleep(50 * MS).await
        }
    })
    .await
    .context("bench synchronization")
}

#[tokio::test]
#[ignore = "tools/bench host fallback"]
async fn fallback() -> Result<()> {
    for (case, id) in [
        ("host-cut", "0123456789A"),
        ("host-open", "0123456789B"),
        ("host-load", "0123456789C"),
    ] {
        std::fs::write("/result/host-case", case)?;
        let c = Client::open(RUST).await?;
        let mut call = c.voice().await?;
        let song = c.load(id).await?;
        ensure!(
            song["loadType"] == "track",
            "{case} load {}",
            song["loadType"]
        );
        let mut cur = c.log.mark();
        let start = cur;
        let track = if case == "host-load" {
            json!({"identifier":id})
        } else {
            json!({"encoded":song["data"]["encoded"]})
        };
        c.patch(json!({"track":track})).await?;
        c.event(&mut cur, "TrackStartEvent").await?;
        if case == "host-cut" {
            for _ in 0..50 {
                ensure!(call.packet().await?.1.opus != SILENCE)
            }
            let ms = check_track(&c.get().await?["track"])?;
            ensure!((900..4000).contains(&ms), "before the cut {ms}");
            std::fs::write("/result/cut", "")?;
        }
        let end = c
            .log
            .wait(&mut cur, 3 * IO, |e| {
                e.channel == Channel::Client && e.json().is_some_and(|v| v["op"] == "event")
            })
            .await
            .context("track end")?
            .json()
            .context("event")?;
        ensure!(
            end["type"] == "TrackEndEvent",
            "unexpected event {case} {}",
            end["type"]
        );
        ensure!(end["reason"] == "finished" && c.events(start)?.len() == 2);
        // The end is announced as soon as the remainder fits in the voice queue.
        // Also count its draining, until the first silence after the event.
        let tail = call.server.journal.mark();
        let mut heard = if case == "host-cut" { 50 } else { 0 };
        for _ in 0..500 {
            if call.packet().await?.1.opus != SILENCE {
                heard += 1;
            } else if call.cur > tail {
                break;
            }
        }
        ensure!(c.events(start)?.len() == 2);
        ensure!((388..=409).contains(&heard), "{case} {heard} frames");
        eprintln!("{case} {heard} frames, one start and one end");
        c.delete().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host image"]
async fn real_image() -> Result<()> {
    let c = Client::open(RUST).await?;
    let info = rest(RUST, "GET", "/v4/info", Value::Null, 200).await?;
    ensure!(
        info["filters"]
            .as_array()
            .context("filters")?
            .contains(&json!("high-pass"))
    );
    let song = c.load("0123456789A").await?;
    ensure!(song["loadType"] == "track" && song["data"]["info"]["sourceName"] == "youtube");
    let mut levels = vec![];
    for filters in [
        json!({}),
        json!({"pluginFilters":{"high-pass":{"cutoffFrequency":700,"boostFactor":1.0}}}),
    ] {
        let mut call = c.voice().await?;
        let mut cur = c.log.mark();
        let start = Instant::now();
        c.patch(json!({"track":{"encoded":song["data"]["encoded"]},"filters":filters}))
            .await?;
        c.event(&mut cur, "TrackStartEvent").await?;
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Mono)?;
        let mut level = 0f64;
        let mut silent = 0;
        let mut frames = 0;
        for _ in 0..180 {
            let packet = call.packet().await?.1;
            if packet.opus == SILENCE {
                silent += 1;
                continue;
            }
            if frames == 0 {
                eprintln!("first audio {} ms", start.elapsed().as_millis())
            }
            let mut pcm = [0i16; 960];
            let n = decoder.decode(&packet.opus, &mut pcm, false)?;
            level += pcm[..n].iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
            frames += 1;
            if frames == 120 {
                break;
            }
        }
        ensure!(frames == 120);
        let rms = (level / (frames as f64 * 960.)).sqrt();
        eprintln!("{frames} frames, {silent} silences, RMS {rms:.2}");
        levels.push(rms);
        c.delete().await?;
    }
    ensure!(levels[1] > 10. && levels[1] < levels[0] * 0.75);
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host image"]
async fn image() -> Result<()> {
    let c = Client::open(RUST).await?;
    ensure!(rest(RUST, "GET", "/fixture/isolation", Value::Null, 200).await? == true);
    let mut call = c.voice().await?;
    let track = c.load("fixture:markers").await?["data"]["encoded"].clone();
    let mut cur = c.log.mark();
    c.patch(json!({"track":{"encoded":track}})).await?;
    c.event(&mut cur, "TrackStartEvent").await?;
    for index in 0..25 {
        ensure!(position(&call.packet().await?.1.opus)? == index)
    }
    counts(1, 1).await?;
    command(&c, "message").await?;
    ensure!(c.event(&mut cur, "fixtureMessage").await?["value"] == 42);
    command(&c, "stop").await?;
    ensure!(c.event(&mut cur, "TrackEndEvent").await?["reason"] == "stopped");
    c.delete().await?;
    counts(0, 0).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn costs() -> Result<()> {
    let c = Client::open(RUST).await?;
    let (_track, url) = markers(3000).await?;
    let local = c.load(&url).await?["data"]["encoded"].clone();
    let plugin = c.load("fixture:markers").await?["data"]["encoded"].clone();
    for (name, t) in [("native", local), ("host", plugin.clone())] {
        let mut times = vec![];
        for _ in 0..6 {
            let mut voice = c.voice().await?;
            let start = Instant::now();
            c.patch(json!({"track":{"encoded":t}})).await?;
            ensure!(position(&voice.packet().await?.1.opus)? == 0);
            times.push(start.elapsed().as_micros());
            c.delete().await?;
            counts(0, 0).await?;
        }
        times.remove(0);
        times.sort();
        eprintln!("Start {name}, PATCH to first packet, µs {times:?}");
    }
    for n in [0, 1, 25] {
        let mut calls = players(&c, n, &[json!({"track":{"encoded":plugin}})]).await?;
        for call in &mut calls {
            ensure!(position(&call.packet().await?.1.opus)? == 0)
        }
        counts(n as u64, n as u64).await?;
        sleep(1500 * MS).await;
        checkpoint(&format!("measure{n}")).await?;
        for call in &mut calls {
            for i in 1..220 {
                ensure!(
                    position(&call.packet().await?.1.opus)
                        .with_context(|| format!("{n} tracks, frame {i}"))?
                        == i,
                    "{n} tracks, frame {i}"
                )
            }
        }
        remove_players(&c, n).await?;
        counts(0, 0).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn failures() -> Result<()> {
    let native = Client::open(RUST).await?;
    let mut voice = native.voice().await?;
    let (_track, url) = markers(3500).await?;
    native.patch(json!({"track":{"identifier":url}})).await?;
    ensure!(position(&voice.packet().await?.1.opus)? == 0);
    counts(0, 0).await?;
    let c = Client::open(RUST).await?;
    let encoded = c.load("fixture:markers").await?["data"]["encoded"].clone();
    let mut packets = 1;
    let check = async |voice: &mut Call, packets: &mut u32| -> Result<()> {
        for _ in 0..3200 {
            ensure!(
                position(&voice.packet().await?.1.opus)? == *packets,
                "native frame {}",
                *packets
            );
            *packets += 1;
        }
        Ok(())
    };
    let outages = async {
        for step in ["kill", "mute"] {
            let mut other = c.voice().await?;
            let mut mark = c.log.mark();
            c.patch(json!({"track":{"encoded":encoded}})).await?;
            ensure!(position(&other.packet().await?.1.opus)? == 0);
            counts(1, 1).await?;
            if step == "kill" {
                let slow = async {
                    let start = Instant::now();
                    rest(RUST, "GET", "/fixture/slow", Value::Null, 503).await?;
                    ensure!(start.elapsed() < 5_000 * MS);
                    Ok::<_, anyhow::Error>(())
                };
                tokio::try_join!(slow, async {
                    sleep(200 * MS).await;
                    checkpoint(step).await
                })?;
            } else {
                checkpoint(step).await?;
            }
            c.event(&mut mark, "TrackExceptionEvent").await?;
            ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "loadFailed");
            rest(RUST, "GET", "/fixture", Value::Null, 503).await?;
            c.delete().await?;
            checkpoint(&format!("restart-{step}")).await?;
            timeout(3 * IO, async {
                loop {
                    if rest(RUST, "GET", "/fixture", Value::Null, 200)
                        .await
                        .is_ok()
                    {
                        break;
                    }
                    sleep(300 * MS).await;
                }
            })
            .await
            .context("host return")?;
        }
        let mut other = c.voice().await?;
        c.patch(json!({"track":{"encoded":encoded}})).await?;
        ensure!(position(&other.packet().await?.1.opus)? == 0);
        command(&c, "block").await?;
        ensure!(rest(RUST, "GET", "/fixture/slow", Value::Null, 200).await? == true);
        c.delete().await?;
        counts(0, 0).await?;
        Ok::<(), anyhow::Error>(())
    };
    tokio::try_join!(check(&mut voice, &mut packets), outages)?;
    eprintln!("{packets} consecutive native frames during the failures");
    native.delete().await
}

async fn sample(c: &Client, track: &Value, filters: Value) -> Result<(usize, f64, f64)> {
    let mut call = c.join(GUILD).await?;
    let mut mark = c.log.mark();
    let item = c
        .patch(json!({"track":{"encoded":track["encoded"]},"filters":filters}))
        .await?;
    let start = c.event(&mut mark, "TrackStartEvent").await?;
    ensure!(
        start["track"]["pluginInfo"] == track["pluginInfo"]
            && item["track"]["pluginInfo"] == track["pluginInfo"]
    );
    ensure!(item["filters"] == filters);
    let result = signal(&mut call, c.host).await?;
    ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "finished");
    c.delete().await?;
    Ok(result)
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn jars() -> Result<()> {
    let reference = Client::open(REF).await?;
    let rust = Client::open(RUST).await?;
    let mut results = Vec::new();
    for c in [&reference, &rust] {
        let loaded = c.load("spprev:spsearch:test").await?;
        ensure!(
            loaded["loadType"] == "search",
            "{} LavaSrc result {}",
            c.host,
            loaded["loadType"]
        );
        let song = &loaded["data"][0];
        ensure!(
            song["info"]["sourceName"] == "spotify"
                && song["pluginInfo"].get("albumName").is_some()
        );
        let decoded = rest(
            c.host,
            "POST",
            "/v4/decodetracks",
            json!([song["encoded"]]),
            200,
        )
        .await?;
        ensure!(decoded[0] == *song);
        // Prime the MP3 decoder and the voice on both JVMs before
        // comparing the full signal, as for the session profile.
        let mut warm = c.join(GUILD).await?;
        c.patch(json!({"track":{"encoded":song["encoded"]}}))
            .await?;
        let mut heard = false;
        for silence in 0..25 {
            if warm.packet().await?.1.opus != SILENCE {
                eprintln!("{} cold MP3 {silence} silences", c.host);
                heard = true;
                break;
            }
        }
        ensure!(heard, "no LavaSrc audio at startup");
        c.delete().await?;
        drop(warm);
        let source = sample(c, song, json!({})).await?;
        let wav = c.load(&format!("{BASE}/wav")).await?;
        let dsp = sample(
            c,
            &wav["data"],
            json!({"pluginFilters":{"high-pass":{"cutoffFrequency":700,"boostFactor":1.0}}}),
        )
        .await?;
        eprintln!("{} LavaSrc {:?}, LavaDSPX {:?}", c.host, source, dsp);
        results.push((loaded, source, dsp));

        let mut call = c.join(GUILD).await?;
        let sb = format!("{}/sponsorblock/categories", c.url(GUILD));
        rest(c.host, "PUT", &sb, json!(["sponsor"]), 200).await?;
        let t = EncodedTrack {
            info: track::TrackInfo {
                title: "title".into(),
                identifier: "0123456789A".into(),
                author: "author".into(),
                length: 8008,
                is_stream: false,
                uri: Some("https://www.youtube.com/watch?v=0123456789A".into()),
                artwork_url: None,
                isrc: None,
            },
            source_name: "youtube".into(),
            source_data: vec![],
            position: 0,
        }
        .encode()?;
        let mut mark = c.log.mark();
        c.patch(json!({"track":{"encoded":t}})).await?;
        c.event(&mut mark, "SegmentsLoaded").await?;
        c.event(&mut mark, "SegmentSkipped").await?;
        c.patch(json!({"track":{"encoded":null}})).await?;
        c.event(&mut mark, "TrackEndEvent").await?;
        if c.host == RUST {
            counts(1, 0).await?;
        }
        c.patch(json!({"track":{"encoded":t}})).await?;
        c.event(&mut mark, "SegmentsLoaded").await?;
        let event = c.event(&mut mark, "SegmentSkipped").await?;
        ensure!(event["segment"] == json!({"category":"sponsor","start":0,"end":1250}));
        let start = Instant::now();
        for _ in 0..75 {
            let _ = call.packet().await?;
        }
        let position = check_track(&c.get().await?["track"])?;
        ensure!(
            position >= 1250
                && position.abs_diff(1250 + start.elapsed().as_millis() as i64) <= 1000,
            "{} seek, {position} ms",
            c.host
        );
        let encoded = c.get().await?["track"]["encoded"].clone();
        let resume = EncodedTrack::decode(encoded.as_str().context("resume")?)?.position;
        // With the player kept, SponsorBlock rearms the marker at launch.
        c.patch(json!({"track":{"encoded":encoded}})).await?;
        c.event(&mut mark, "SegmentSkipped").await?;
        sleep(1200 * MS).await;
        let kept = check_track(&c.get().await?["track"])?;
        eprintln!(
            "{} SponsorBlock, same player {resume} then {kept} ms",
            c.host
        );
        ensure!(
            kept.abs_diff(2450) <= 1000,
            "position after second seek {kept}"
        );
        c.delete().await?;
        if c.host == RUST {
            counts(0, 0).await?;
        }
        let mut next = c.join(GUILD).await?;
        let saved = c.patch(json!({"track":{"encoded":encoded}})).await?;
        ensure!(check_track(&saved["track"])? == resume);
        let _ = next.packet().await?;
        sleep(1200 * MS).await;
        let after = check_track(&c.get().await?["track"])?;
        ensure!(
            after >= resume + 200 && after <= resume + 2200,
            "{} resume {resume}, got {after}",
            c.host
        );
        eprintln!("{} SponsorBlock, resume {resume} then {after} ms", c.host);
        c.delete().await?;
    }
    let mut call = rust.join(GUILD).await?;
    let mark = rust.log.mark();
    rust.patch(json!({"track":{"identifier":format!("{BASE}/wav")}}))
        .await?;
    let _ = call.packet().await?;
    // The channel opening and the TrackStartEvent go through two sockets.
    // Count from before the first filter to tell a late start from a second one.
    let starts = counts(0, 0).await?["starts"].as_u64().context("starts")?;
    let before = check_track(&rust.get().await?["track"])?;
    rust.patch(json!({"filters":{"pluginFilters":{"high-pass":{"cutoffFrequency":700}}}}))
        .await?;
    counts(1, 1).await?;
    rust.patch(json!({"filters":{"pluginFilters":{"high-pass":{"cutoffFrequency":800}}}}))
        .await?;
    sleep(400 * MS).await;
    ensure!(
        counts(1, 1).await?["starts"] == starts + 1,
        "the switch to Java then the filter setting must produce a single start"
    );
    let during = check_track(&rust.get().await?["track"])?;
    rust.patch(json!({"filters":{}})).await?;
    counts(1, 0).await?;
    sleep(300 * MS).await;
    let after = check_track(&rust.get().await?["track"])?;
    ensure!(
        before < during && during < after,
        "engine change {before} {during} {after}"
    );
    ensure!(
        rust.events(mark)?
            .iter()
            .filter(|v| matches!(
                v["type"].as_str(),
                Some("TrackStartEvent" | "TrackEndEvent")
            ))
            .count()
            == 1
    );
    rust.delete().await?;
    counts(0, 0).await?;
    let mut local = rust.join(GUILD).await?;
    rust.patch(json!({"track":{"identifier":"/fixture/tone.wav"},"filters":{"pluginFilters":{"high-pass":{"cutoffFrequency":700}}}})).await?;
    let _ = local.packet().await?;
    counts(0, 0).await?;
    rust.delete().await?;
    let [(a, s1, d1), (b, s2, d2)] = results.as_slice() else {
        anyhow::bail!("witnesses")
    };
    ensure!(a == b);
    for (a, b) in [(s1, s2), (d1, d2)] {
        ensure!(
            a.0.abs_diff(b.0) <= 1 && (a.1 - b.1).abs() < 15. && (a.2 - b.2).abs() < 1.,
            "different audio {a:?} {b:?}"
        );
    }
    Ok(())
}

async fn bridge(password: Option<&str>) -> Result<Option<Bridge>> {
    let mut req = format!("ws://{REF}/bridge/v1/frames").into_client_request()?;
    if let Some(password) = password {
        req.headers_mut().insert("authorization", password.parse()?);
    }
    let tcp = timeout(IO, TcpStream::connect(REF)).await??;
    match timeout(IO, client_async_with_config(req, tcp, Some(ws_config()))).await? {
        Ok((ws, _)) => Ok(Some(ws)),
        Err(Error::Http(r)) if r.status() == 401 => Ok(None),
        Err(_) => anyhow::bail!("bridge handshake failed"),
    }
}

fn open(c: &Client, id: u32) -> Vec<u8> {
    let mut data = vec![1];
    data.extend(id.to_be_bytes());
    data.extend(GUILD.parse::<u64>().expect("guild").to_be_bytes());
    data.extend(c.sid.as_bytes());
    data
}

async fn receive(ws: &mut Bridge) -> Result<Message> {
    Ok(timeout(IO, ws.next()).await?.context("bridge closed")??)
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn protocol() -> Result<()> {
    let c = Client::open(REF).await?;
    ensure!(bridge(None).await?.is_none());
    ensure!(bridge(Some("incorrect")).await?.is_none());
    let mut ws = bridge(Some(&env::var(PASSWORD)?))
        .await?
        .context("authentication")?;
    let send = async |ws: &mut Bridge, data: Vec<u8>| -> Result<()> {
        timeout(IO, ws.send(Message::binary(data))).await??;
        Ok(())
    };
    send(&mut ws, open(&c, 1)).await?;
    ensure!(receive(&mut ws).await?.into_data()[..] == [0x83, 0, 0, 0, 1]);
    c.request("GET", GUILD, Value::Null, 404).await?;
    let (_track, url) = markers(120).await?;
    let mut mark = c.log.mark();
    c.patch(json!({"track":{"identifier":url},"paused":true}))
        .await?;
    send(&mut ws, open(&c, 2)).await?;
    send(&mut ws, vec![2, 0, 0, 0, 2, 3]).await?;
    ensure!(receive(&mut ws).await?.into_data()[..] == [0x82, 0, 0, 0, 2]);
    c.patch(json!({"paused":false})).await?;
    let mut frames = 0;
    for _ in 0..250 {
        send(&mut ws, vec![2, 0, 0, 0, 2, 8]).await?;
        for _ in 0..8 {
            let bytes = receive(&mut ws).await?.into_data();
            if bytes[..] == [0x82, 0, 0, 0, 2] {
                sleep(10 * MS).await;
                break;
            }
            ensure!(bytes.starts_with(&[0x81, 0, 0, 0, 2]));
            ensure!(position(&bytes[5..])? == frames);
            frames += 1;
        }
        if frames >= 120 {
            send(&mut ws, vec![2, 0, 0, 0, 2, 1]).await?;
            ensure!(receive(&mut ws).await?.into_data()[..] == [0x82, 0, 0, 0, 2]);
            break;
        }
        if frames == 40 {
            ensure!(c.get().await?["state"]["position"] == 800);
        }
    }
    ensure!(frames == 120, "{frames} frames");
    ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "finished");
    c.delete().await?;
    c.patch(json!({})).await?;
    send(&mut ws, vec![2, 0, 0, 0, 2, 1]).await?;
    ensure!(receive(&mut ws).await?.into_data()[..] == [0x83, 0, 0, 0, 2]);
    c.delete().await?;
    eprintln!("Bridge: 120 identical Opus frames, pause, end, GONE");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn commands() -> Result<()> {
    let c = Client::open(REF).await?;
    let t = c.load("fixture:markers").await?;
    ensure!(t["data"]["info"]["sourceName"] == "fixture");
    let mut mark = c.log.mark();
    c.patch(json!({"track":{"encoded":t["data"]["encoded"]}}))
        .await?;
    c.event(&mut mark, "TrackStartEvent").await?;
    c.event(&mut mark, "playerUpdate").await?;
    let url = format!("{}/fixture/controls", c.url(GUILD));
    let mut mark = c.log.mark();
    ensure!(rest(REF, "POST", &url, Value::Null, 200).await? == true);
    let state = c.get().await?;
    ensure!(state["paused"] == true && state["volume"] == 73);
    let mut update = Value::Null;
    for _ in 0..4 {
        update = c.event(&mut mark, "playerUpdate").await?;
        if update["state"]["position"] == 1240 {
            break;
        }
    }
    eprintln!(
        "PLG-022 REST pause={} volume={} position={}, WS {}",
        state["paused"], state["volume"], state["state"]["position"], update
    );
    c.delete().await
}

async fn counts(players: u64, channels: u64) -> Result<Value> {
    timeout(IO, async {
        loop {
            let stats = rest(RUST, "GET", "/fixture", Value::Null, 200).await?;
            if stats["players"] == players && stats["channels"] == channels {
                return Ok(stats);
            }
            sleep(25 * MS).await;
        }
    })
    .await
    .context("number of host players")?
}

async fn command(c: &Client, action: &str) -> Result<()> {
    let url = format!("{}/fixture/{action}", c.url(GUILD));
    ensure!(
        rest(c.host, "POST", &url, Value::Null, 200).await? == true,
        "command {action}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn unknown() -> Result<()> {
    let c = Client::open(RUST).await?;
    let (_track, url) = markers(120).await?;
    let native = c.load(&url).await?;
    let mut probed = EncodedTrack::decode(native["data"]["encoded"].as_str().context("Ogg")?)?;
    probed.source_data = EncodedTrack::probe_data("fixture-ogg")?;
    let mut probe_call = c.join("22").await?;
    c.request(
        "PATCH",
        "22",
        json!({"track":{"encoded":probed.encode()?}}),
        200,
    )
    .await?;
    ensure!(position(&probe_call.packet().await?.1.opus)? == 0);
    c.request("DELETE", "22", Value::Null, 204).await?;
    counts(0, 0).await?;
    let info = rest(RUST, "GET", "/v4/info", Value::Null, 200).await?;
    let plugins = info["plugins"].as_array().context("plugins")?;
    ensure!(plugins.iter().any(|p| p["name"] == "fixture"));
    ensure!(!plugins.iter().any(|p| p["name"] == "clinkstone-bridge"));
    ensure!(
        info["sourceManagers"]
            .as_array()
            .context("sources")?
            .contains(&json!("fixture"))
    );
    rest(RUST, "GET", "/bridge/v1/frames", Value::Null, 404).await?;
    rest(RUST, "GET", "/fixture/missing", Value::Null, 404).await?;
    let t = c.load("fixture:markers").await?["data"].take();
    ensure!(t["info"]["sourceName"] == "fixture");
    let decoded = rest(RUST, "POST", "/v4/decodetracks", json!([t["encoded"]]), 200).await?;
    ensure!(decoded[0] == t);
    let mut voice = c.voice().await?;
    let mut mark = c.log.mark();
    c.patch(json!({"track":{"encoded":t["encoded"],"userData":{"id":12}},"nextTrack":{"identifier":"fixture:markers"}})).await?;
    ensure!(c.event(&mut mark, "TrackStartEvent").await?["track"]["userData"]["id"] == 12);
    for expected in 0..20 {
        ensure!(
            position(&voice.packet().await?.1.opus)
                .with_context(|| format!("first track, frame {expected}"))?
                == expected
        )
    }
    let stats = counts(1, 1).await?;
    ensure!(
        stats["messages"].as_u64().unwrap_or_default() > 0
            && stats["requests"].as_u64().unwrap_or_default() > 0
            && stats["refreshed"].as_u64().unwrap_or_default() > 0
    );
    c.patch(json!({"skipToNext":true})).await?;
    ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "replaced");
    c.event(&mut mark, "TrackStartEvent").await?;
    let mut restarted = false;
    for _ in 0..10 {
        let packet = voice.packet().await?.1;
        if packet.opus == SILENCE {
            continue;
        } // The previous player has just been destroyed.
        if position(&packet.opus)? == 0 {
            restarted = true;
            break;
        }
    }
    ensure!(restarted, "start of the next track");
    command(&c, "controls").await?;
    let mark0 = c.log.mark();
    sleep(1200 * MS).await;
    ensure!(c.events(mark0)?.is_empty(), "JAR pause");
    let data = c.get().await?;
    ensure!(data["paused"] == false && data["volume"] == 100);
    c.patch(json!({"paused":false})).await?;
    sleep(1300 * MS).await;
    ensure!(
        check_track(&c.get().await?["track"])? >= 1250,
        "resume after the seek"
    );
    for reason in ["stopped", "replaced"] {
        mark = c.log.mark();
        command(
            &c,
            if reason == "stopped" {
                "stop"
            } else {
                "replace"
            },
        )
        .await?;
        ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == reason);
        counts(1, 0).await?;
        c.patch(json!({"track":{"identifier":"fixture:markers"}}))
            .await?;
        counts(1, 1).await?;
    }
    c.patch(json!({"track":{"encoded":null}})).await?;
    counts(1, 0).await?;
    c.patch(json!({"track":{"identifier":"fixture:markers"}}))
        .await?;
    counts(1, 1).await?;
    c.delete().await?;
    counts(0, 0).await?;
    c.patch(json!({"track":{"identifier":"fixture:markers"}}))
        .await?;
    counts(1, 1).await?;
    drop(c);
    counts(0, 0).await?;
    eprintln!("Unknown source, JAR commands and player destruction checked");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn blocked_listener() -> Result<()> {
    let c = Client::open(REF).await?;
    let other = Client::open(REF).await?;
    let mut ws = bridge(Some(&env::var(PASSWORD)?))
        .await?
        .context("authentication")?;
    for (client, id) in [(&c, 1), (&other, 2)] {
        client
            .patch(json!({"track":{"identifier":"fixture:markers"}}))
            .await?;
        timeout(IO, ws.send(Message::binary(open(client, id)))).await??;
    }
    command(&c, "block").await?;
    sleep(150 * MS).await;
    for id in [1, 2] {
        timeout(IO, ws.send(Message::binary(vec![2, 0, 0, 0, id, 1]))).await??
    }
    ensure!(
        timeout(800 * MS, receive(&mut ws))
            .await??
            .into_data()
            .starts_with(&[0x81, 0, 0, 0, 2])
    );
    ensure!(
        receive(&mut ws)
            .await?
            .into_data()
            .starts_with(&[0x81, 0, 0, 0, 1])
    );
    for data in [
        vec![3, 0, 0, 0, 2],
        vec![3, 0, 0, 0, 2],
        vec![2, 0, 0, 0, 2, 1],
    ] {
        timeout(IO, ws.send(Message::binary(data))).await??;
    }
    ensure!(receive(&mut ws).await?.into_data()[..] == [0x83, 0, 0, 0, 2]);
    c.patch(json!({"track":{"identifier":"fixture:markers"}}))
        .await?;
    command(&c, "block").await?;
    sleep(150 * MS).await;
    for _ in 0..2 {
        timeout(IO, ws.send(Message::binary(vec![2, 0, 0, 0, 1, 1]))).await??;
    }
    let Message::Close(Some(status)) = receive(&mut ws).await? else {
        anyhow::bail!("second PULL accepted")
    };
    ensure!(u16::from(status.code) == 1002);
    c.delete().await?;
    other.delete().await
}

#[tokio::test]
#[ignore = "tools/bench host"]
async fn limits() -> Result<()> {
    let c = Client::open(REF).await?;
    c.patch(json!({})).await?;
    let password = env::var(PASSWORD)?;
    for (frames, code) in [
        (vec![vec![2, 0, 0, 0]], 1002),
        (vec![vec![9, 0, 0, 0, 1]], 1002),
        (vec![vec![2, 0, 0, 0, 1, 0]], 1002),
        (vec![vec![1; 257]], 1009),
        (vec![open(&c, 1), open(&c, 1)], 1002),
        ((0..=4096).map(|id| open(&c, id)).collect(), 1008),
    ] {
        let mut ws = bridge(Some(&password)).await?.context("authentication")?;
        for data in frames {
            timeout(IO, ws.send(Message::binary(data))).await??;
        }
        let Message::Close(Some(status)) = receive(&mut ws).await? else {
            anyhow::bail!("expected close {code}")
        };
        ensure!(
            u16::from(status.code) == code,
            "expected {code}, got {}",
            status.code
        );
    }
    c.delete().await
}
