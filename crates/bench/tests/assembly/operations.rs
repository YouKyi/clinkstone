use super::*;
use futures_util::future::try_join_all;

#[tokio::test]
#[ignore = "tools/bench session operations::diagnostic"]
async fn diagnostic() -> Result<()> {
    let c = Client::open(RUST).await?;
    let read = async || {
        let v = c
            .request("GET", &format!("{GUILD}?diagnostic=true"), Value::Null, 200)
            .await?;
        Ok::<_, anyhow::Error>(v["diagnostic"].clone())
    };
    c.patch(json!({})).await?;
    ensure!(c.get().await?.get("diagnostic").is_none());
    let d = read().await?;
    ensure!(
        d["voice"]["stage"] == "none" && d["audio"] == "idle",
        "diagnostic initial {d}"
    );
    ensure!(d["sent"] == json!({"packets":0,"lastMs":null}));
    let mut call = c.join(GUILD).await?;
    let (_track, url) = markers(500).await?;
    c.patch(json!({"track":{"identifier":url}})).await?;
    for _ in 0..10 {
        call.packet().await?;
    }
    let d = read().await?;
    ensure!(
        d["voice"]["stage"] == "ready" && d["voice"]["ageMs"].is_number() && d["audio"] == "ready",
        "{d}"
    );
    ensure!(
        d["sent"]["packets"].as_u64().unwrap_or_default() >= 10 && d["sent"]["lastMs"].is_number()
    );
    ensure!(!d.to_string().contains("fixture") && !d.to_string().contains("voice.test"));
    c.patch(json!({"paused":true})).await?;
    ensure!(read().await?["audio"] == "paused");
    c.delete().await
}

#[tokio::test]
#[ignore = "tools/bench session operations::takeover"]
async fn takeover() -> Result<()> {
    let mut c = Client::open(RUST).await?;
    let mut req = format!("ws://{RUST}/v4/websocket").into_client_request()?;
    let h = req.headers_mut();
    h.insert("Authorization", env::var(PASSWORD)?.parse()?);
    h.insert("User-Id", "111111111111111111".parse()?);
    h.insert("Client-Name", "bench/7".parse()?);
    let (mut old, _) = timeout(IO, async {
        client_async_with_config(req, TcpStream::connect(RUST).await?, Some(ws_config())).await
    })
    .await??;
    let ready = timeout(IO, old.next()).await?.context("ready")??;
    c.sid = serde_json::from_slice::<Value>(&ready.into_data())?["sessionId"]
        .as_str()
        .context("session")?
        .into();
    rest(
        RUST,
        "PATCH",
        &format!("/v4/sessions/{}", c.sid),
        json!({"resuming":true,"timeout":10}),
        200,
    )
    .await?;
    let mut call = c.join(GUILD).await?;
    let (_track, url) = markers(500).await?;
    c.patch(json!({"track":{"identifier":url}})).await?;
    ensure!(position(&call.packet().await?.1.opus)? == 0);
    // After receiving the ping, no longer read or flush the socket (automatic pong).
    let path = c.url("777");
    let mark = c.log.mark();
    let start = Instant::now();
    tokio::try_join!(c.connect(true), async {
        timeout(IO, async {
            while !old.next().await.context("ping")??.is_ping() {}
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        rest(
            RUST,
            "PATCH",
            &path,
            json!({"track":{"identifier":url}}),
            200,
        )
        .await?;
        Ok::<_, anyhow::Error>(())
    })?;
    ensure!(start.elapsed() >= 2 * Duration::from_secs(1));
    for n in 1..=110 {
        ensure!(position(&call.packet().await?.1.opus)? == n);
    }
    let events = c.events(mark)?;
    ensure!(
        events
            .iter()
            .filter(|e| e["type"] == "TrackStartEvent" && e["guildId"] == "777")
            .count()
            == 1
    );
    c.request("DELETE", "777", Value::Null, 204).await?;
    c.delete().await
}

#[tokio::test]
#[ignore = "tools/bench session operations::burst"]
async fn burst() -> Result<()> {
    let c = Client::open(RUST).await?;
    let (_track, url) = markers(3000).await?;
    let t = c.load(&url).await?;
    let mut calls = Vec::new();
    for id in 1..=10 {
        let guild = id.to_string();
        let mut call = c.join(&guild).await?;
        c.request(
            "PATCH",
            &guild,
            json!({"track":{"encoded":t["data"]["encoded"]}}),
            200,
        )
        .await?;
        call.packet().await?;
        calls.push(call);
    }
    for n in [50, 200] {
        let mut servers = Vec::new();
        for _ in 0..n {
            let mut cfg = config()?;
            cfg.dave = 1;
            servers.push(server(cfg).await?);
        }
        let marks: Vec<_> = calls
            .iter()
            .map(|call| call.server.journal.mark().saturating_sub(1))
            .collect();
        let start = Instant::now();
        let groups = try_join_all(servers.iter_mut().enumerate().map(|(i, server)| {
            let c = &c;
            async move {
                c.request(
                    "PATCH",
                    &(11 + i).to_string(),
                    json!({"voice":voice(server)}),
                    200,
                )
                .await?;
                let mut peer = server.peer().await?;
                peer.transport().await?;
                let member = Authority::new(333333333333333333)?
                    .prepare(
                        &mut peer,
                        111111111111111111,
                        222222222222222222,
                        Creator::Bot,
                        1,
                        true,
                    )
                    .await?;
                peer.execute(1).await?;
                // The next acknowledgment proves that the server has processed the key.
                peer.json(json!({"op":13,"d":{"user_id":"42"}})).await?;
                peer.wait(15).await?;
                Ok::<_, anyhow::Error>((peer, member))
            }
        }))
        .await?;
        let elapsed = start.elapsed();
        sleep(300 * MS).await;
        let mut gap = Duration::ZERO;
        let mut silence = 0;
        let mut packets = 0;
        for (call, mark) in calls.iter_mut().zip(marks) {
            let mut last = None;
            let mut previous = None;
            let entries = call.server.journal.since(call.cur)?;
            for (index, entry) in entries.iter().enumerate().filter(|(_, e)| e.rtp()) {
                let packet = call.transport.open(&entry.bytes)?;
                check_rtp(&mut previous, &packet)?;
                if index + call.cur < mark {
                    continue;
                }
                if let Some(at) = last.replace(entry.at) {
                    gap = gap.max(entry.at - at);
                }
                silence += usize::from(packet.opus == SILENCE);
                packets += 1;
            }
            call.cur += entries.len();
            ensure!(last.is_some());
        }
        eprintln!(
            "DAVE {} in {elapsed:?}, {packets} packets, {silence} silences, max gap {gap:?}",
            groups.len()
        );
        ensure!(silence == 0);
        for id in 11..11 + n {
            c.request("DELETE", &id.to_string(), Value::Null, 204)
                .await?;
        }
    }
    remove_players(&c, 10).await
}
