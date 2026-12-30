//! Reproducible outages on the bench sites only.
use super::*;

pub(super) fn encoded(source: &str, id: String, length: i64) -> Result<String> {
    let (source_name, source_data) = match source {
        "mp3" => ("http", EncodedTrack::probe_data("mp3")?),
        "ts" => ("http", EncodedTrack::probe_data("m3u|hls-inner")?),
        _ => ("soundcloud", Vec::new()),
    };
    Ok(EncodedTrack {
        source_name: source_name.into(),
        source_data,
        position: 0,
        info: track::TrackInfo {
            identifier: id,
            title: "fixture".into(),
            author: "fixture".into(),
            length,
            is_stream: source == "ts",
            uri: None,
            artwork_url: None,
            isrc: None,
        },
    }
    .encode()?)
}

async fn pcm(item: Value) -> Result<Vec<i16>> {
    let c = Client::open(RUST).await?;
    let mut call = c.voice().await?;
    let mut mark = c.log.mark();
    c.patch(json!({"track":item})).await?;
    let end = c.event(&mut mark, "TrackEndEvent").await?;
    ensure!(
        end["reason"] == "finished"
            && !c
                .events(0)?
                .iter()
                .any(|e| e["type"] == "TrackExceptionEvent"),
        "end {end}"
    );
    // The player can announce the end up to a 400 ms queue before the last RTP.
    sleep(650 * MS).await;
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
    let mut samples = Vec::new();
    let mut buf = [0i16; 1920];
    for entry in call.server.journal.since(0)?.iter().filter(|e| e.rtp()) {
        let p = call.transport.open(&entry.bytes)?;
        if p.opus != SILENCE {
            let n = decoder.decode(&p.opus, &mut buf, false)?;
            samples.extend_from_slice(&buf[..2 * n]);
        }
    }
    c.delete().await?;
    ensure!(
        samples.len() > 48000 && samples.iter().any(|&v| v != 0),
        "signal missing"
    );
    Ok(samples)
}

#[tokio::test]
#[ignore = "tools/bench playback outages::audio"]
async fn audio() -> Result<()> {
    for source in ["A", "U", "O", "ts", "mp3"] {
        let play = async |mode: &str| {
            let url = match source {
                "ts" | "mp3" => format!("{BASE}/outage/{source}/{mode}"),
                _ => format!("{source}:https://audio.sndcdn.com/outage/{source}/{mode}/lookup"),
            };
            pcm(json!({"encoded":encoded(source,url,3000)?})).await
        };
        let clean = play("clean").await?;
        let cut = play("cut").await?;
        ensure!(
            cut == clean,
            "{source} {} versus {} samples, first difference {:?}",
            cut.len(),
            clean.len(),
            cut.iter().zip(&clean).position(|(a, b)| a != b)
        );
        eprintln!("{source} {} identical samples", clean.len());
    }
    let c = Client::open(RUST).await?;
    let _call = c.voice().await?;
    let mut mark = c.log.mark();
    let id = "U:https://audio.sndcdn.com/outage/U/redirect/lookup".to_string();
    c.patch(json!({"track":{"encoded":encoded("U",id,3000)?}}))
        .await?;
    let ex = c.event(&mut mark, "TrackExceptionEvent").await?;
    let cause = ex["exception"]["cause"].as_str().context("cause")?;
    ensure!(cause.contains("/redirect/body1 URL: 400") && !cause.contains("signature"));
    c.delete().await
}

#[cfg(feature = "youtube")]
#[tokio::test]
#[ignore = "tools/bench youtube"]
async fn live() -> Result<()> {
    let play = async |mode: &str| {
        std::fs::write("/work/yt-case", mode)?;
        pcm(json!({"identifier":"0123456789B"})).await
    };
    let clean = play("live").await?;
    let cut = play("live-cut").await?;
    ensure!(
        clean == cut,
        "live stream {} versus {} samples",
        clean.len(),
        cut.len()
    );
    eprintln!("Live stream {} identical samples", clean.len());
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench session outages::rejoin"]
async fn rejoin() -> Result<()> {
    let c = Client::open(RUST).await?;
    let (_track, url) = markers(120).await?;
    let mut max = Duration::ZERO;
    let mut call = c.voice().await?;
    for _ in 0..100 {
        let mut next = server(config()?).await?;
        let start = Instant::now();
        c.delete().await?;
        let gap = start.elapsed();
        max = max.max(gap);
        ensure!(gap < 50 * MS, "gap {gap:?}");
        c.patch(json!({"voice":voice(&next)})).await?;
        let mut peer = next.peer().await?;
        let transport = peer.transport().await?;
        call.server
            .journal
            .wait(&mut 0, IO, |e| !e.sent && e.kind == Kind::Close)
            .await?;
        call = Call {
            server: next,
            peer,
            transport,
            cur: 0,
        };
    }
    c.patch(json!({"track":{"identifier":url}})).await?;
    for n in 0..20 {
        ensure!(position(&call.packet().await?.1.opus)? == n);
    }
    ensure!(c.get().await?["state"]["connected"] == true);
    eprintln!("100 returns, maximum interval {max:?}, 20 markers");
    c.delete().await
}

#[tokio::test]
#[ignore = "tools/bench playback outages::pause"]
async fn pause() -> Result<()> {
    let test = async |host: &'static str, dave: u16| {
        // At the +67 s reading, the player without a key has already been deleted.
        if dave == 0 {
            sleep(Duration::from_secs(12)).await;
        }
        let c = Client::open(host).await?;
        let mut cfg = config()?;
        cfg.dave = dave;
        let mut gateway = server(cfg).await?;
        c.patch(json!({"voice":voice(&gateway)})).await?;
        let mut peer = gateway.peer().await?;
        let transport = peer.transport().await?;
        let mut call = Call {
            server: gateway,
            peer,
            transport,
            cur: 0,
        };
        let id = format!(
            "U:https://audio.sndcdn.com/outage/U/pause-{}-{dave}/lookup",
            if host == RUST { "rust" } else { "ref" }
        );
        let mut mark = c.log.mark();
        c.patch(json!({"track":{"encoded":encoded("U",id,6_180_000)?},"paused":dave!=0}))
            .await?;
        c.event(&mut mark, "TrackStartEvent").await?;
        if dave == 0 {
            for _ in 0..25 {
                ensure!(call.packet().await?.1.opus != SILENCE);
            }
            c.patch(json!({"paused":true})).await?;
        }
        let state = c.get().await?;
        let pos = state["state"]["position"].clone();
        ensure!(state["paused"] == true);
        if dave == 0 {
            std::fs::write(
                format!(
                    "/result/paused-{}",
                    if host == RUST { "rust" } else { "ref" }
                ),
                "",
            )?;
        }
        sleep(Duration::from_secs(75)).await;
        let after = c.get().await?;
        let events = c.events(0)?;
        let reason = events
            .iter()
            .find(|e| e["type"] == "TrackEndEvent")
            .map(|e| e["reason"].clone());
        eprintln!(
            "{host} DAVE {dave} at 75 s, position {pos} then {}, end {reason:?}",
            after["state"]["position"]
        );
        if host == RUST {
            ensure!(
                reason.is_none() && !after["track"].is_null() && after["state"]["position"] == pos
            );
        }
        if dave == 0 && !after["track"].is_null() {
            // Keep the RTP sequence, including the five end-of-speech silences.
            let before = call.server.journal.mark();
            while call
                .server
                .journal
                .since(call.cur)?
                .iter()
                .take(before - call.cur)
                .any(Entry::rtp)
            {
                call.packet().await?;
            }
            c.patch(json!({"paused":false})).await?;
            let first = call.packet().await?;
            ensure!(first.1.opus != SILENCE);
            sleep(Duration::from_secs(12)).await;
            let state = c.get().await?;
            let delta = state["state"]["position"]
                .as_u64()
                .unwrap_or_default()
                .saturating_sub(pos.as_u64().unwrap_or_default());
            let events = c.events(0)?;
            let reason = events
                .iter()
                .find(|e| e["type"] == "TrackEndEvent")
                .map(|e| &e["reason"]);
            eprintln!("{host} resume +{delta} ms in 12 s, end {reason:?}");
            if host == RUST {
                ensure!(reason.is_none() && (11000..=12600).contains(&delta));
            }
        }
        c.delete().await
    };
    tokio::try_join!(test(RUST, 0), test(REF, 0), test(RUST, 1), test(REF, 1))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback outages::radio"]
async fn radio() -> Result<()> {
    // PLY-020. After a long pause, the radio comes back to the present, without the old sound.
    let test = async |host: &'static str| {
        let side = if host == RUST { "rust" } else { "ref" };
        let ages = || -> Result<Vec<u64>> {
            std::fs::read_to_string(format!("/run/voice/media/live-{side}"))?
                .lines()
                .map(|l| Ok(l.parse()?))
                .collect()
        };
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let track = c
            .patch(json!({"track":{"identifier":format!("http://site.test:18088/live-{side}")}}))
            .await?;
        ensure!(track["track"]["info"]["isStream"] == true, "{track}");
        for _ in 0..100 {
            call.packet().await?;
        }
        c.patch(json!({"paused":true})).await?;
        sleep(Duration::from_secs(1)).await;
        let position = c.get().await?["state"]["position"]
            .as_u64()
            .context("position")?;
        let before = ages()?.len();
        sleep(Duration::from_secs(14)).await;
        let idle = ages()?.len() - before;
        let mark = c.log.mark();
        // The last frames and the five silences of the pause keep the RTP sequence.
        let sent = call.server.journal.mark() - call.cur;
        for _ in call
            .server
            .journal
            .since(call.cur)?
            .iter()
            .take(sent)
            .filter(|e| e.rtp())
        {
            call.packet().await?;
        }
        let start = Instant::now();
        c.patch(json!({"paused":false})).await?;
        while call.packet().await?.1.opus == SILENCE {}
        let gap = start.elapsed();
        sleep(Duration::from_secs(8)).await;
        let state = c.get().await?;
        let after = state["state"]["position"].as_u64().unwrap_or_default();
        let resumed = ages()?.split_off(before + idle);
        let events = c.events(mark)?;
        eprintln!(
            "{host} {idle} segments during the pause, audio in {gap:?}, {position} then {after} ms, ages {resumed:?}, events {}",
            events.len()
        );
        if host == RUST {
            ensure!(events.is_empty(), "{events:?}");
            ensure!(resumed.first().is_some_and(|age| *age <= 3), "old segment");
            ensure!(gap < Duration::from_secs(1));
            ensure!((position + 7000..=position + 8500).contains(&after));
        }
        c.delete().await
    };
    tokio::try_join!(test(RUST), test(REF))?;
    Ok(())
}
