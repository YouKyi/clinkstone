use super::*;
use std::fs;

#[tokio::test]
#[ignore = "tools/bench transitions"]
async fn continuity() -> Result<()> {
    let c = Client::open(RUST).await?;
    let mut jumps = Vec::new();
    let t = c.load(&format!("{BASE}/long.ogg")).await?;
    let track = json!({"encoded":t["data"]["encoded"]});
    for mode in ["gapless", "linear", "skip", "fade", "tape"] {
        let mut call = c.voice().await?;
        let mut mark = c.log.mark();
        let pause = matches!(mode, "fade" | "tape");
        let mut patch = json!({"track":track});
        if pause {
            patch["pauseEffect"] = json!({"type":mode,"duration":300});
        } else {
            if mode != "gapless" {
                patch["transition"] = json!({"duration":600,"curve":"linear"});
            }
            if mode != "skip" {
                patch["endTime"] = json!(2400);
                patch["nextTrack"] = track.clone();
            }
        }
        c.patch(patch).await?;
        c.event(&mut mark, "TrackStartEvent").await?;
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
        let mut pcm = [0; 1920];
        let mut last = [0i16; 2];
        let mut prev = None;
        let mut silent = 0;
        let mut baseline = 0u16;
        let mut step = 0u16;
        let mut at = (0, 0);
        let mut sent = None;
        let mut delay = None;
        let mut reference = 0.;
        let mut frames = 0;
        for i in 0..165 {
            if i == 40 {
                if pause {
                    sent = Some(Instant::now());
                    ensure!(c.patch(json!({"paused":true})).await?["paused"] == true);
                } else if mode == "skip" {
                    c.patch(json!({"nextTrack":track,"skipToNext":true}))
                        .await?;
                }
            }
            let (_, packet) = call.packet().await?;
            check_rtp(&mut prev, &packet)?;
            if packet.opus == SILENCE {
                ensure!(pause && i >= 40 && silent < 5, "{mode} silence at {i}");
                silent += 1;
                if silent == 5 {
                    let stopped = c.get().await?["state"]["position"].clone();
                    sleep(100 * MS).await;
                    ensure!(c.get().await?["state"]["position"] == stopped);
                    c.patch(json!({"paused":false})).await?;
                }
                continue;
            }
            frames += 1;
            ensure!(decoder.decode(&packet.opus, &mut pcm, false)? == 960);
            let mut energy = 0.;
            for (index, pair) in pcm.as_chunks::<2>().0.iter().enumerate() {
                for ch in 0..2 {
                    let jump = last[ch].abs_diff(pair[ch]);
                    if i < 40 {
                        baseline = baseline.max(jump)
                    } else if jump > step {
                        step = jump;
                        at = (i, index);
                    }
                    last[ch] = pair[ch];
                    energy += f64::from(pair[ch]).powi(2);
                }
            }
            if (20..40).contains(&i) {
                reference += energy / 20.;
            }
            if let Some(at) = sent
                && delay.is_none()
                && energy < 0.9 * reference
            {
                delay = Some(at.elapsed().as_micros());
            }
        }
        eprintln!(
            "RTP {mode} audio={frames} silences={silent} step={step} at={at:?} witness={baseline} energy_drop_10pct_us={delay:?}"
        );
        if baseline == 0 || step > baseline.saturating_mul(2) {
            jumps.push(mode)
        }
        if pause {
            ensure!(silent == 5 && delay.is_some());
        } else {
            let end = c.event(&mut mark, "TrackEndEvent").await?;
            ensure!(
                end["reason"]
                    == if mode == "skip" {
                        "replaced"
                    } else {
                        "finished"
                    }
            );
            let start = c.event(&mut mark, "TrackStartEvent").await?;
            if mode != "gapless" {
                ensure!(check_track(&start["track"])? >= 280);
            }
        }
        c.delete().await?;
    }
    ensure!(jumps.is_empty(), "jump beyond both signals {jumps:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench radios"]
async fn radio() -> Result<()> {
    let count = env::var("PLAYERS")?.parse::<usize>()?;
    let shared = env::var("LAVALINK_SERVER_SHAREDSTREAMS")?.parse::<bool>()?;
    let codec = env::var("CODEC")?;
    let c = Client::open(RUST).await?;
    let before = resources()?;
    let opened = || fs::read("/signals/connections").map(|v| v.len());
    let initial = opened()?;
    let id = format!("{BASE}/radio.{codec}");
    let track = EncodedTrack {
        source_name: "http".into(),
        source_data: EncodedTrack::probe_data(if codec == "aac" {
            "adts"
        } else {
            codec.as_str()
        })?,
        position: 0,
        info: track::TrackInfo {
            identifier: id,
            title: "radio".into(),
            author: "fixture".into(),
            length: track::UNKNOWN_LENGTH,
            is_stream: true,
            uri: None,
            artwork_url: None,
            isrc: None,
        },
    };
    let patch = json!({"track":{"encoded":track.encode()?},"paused":true});
    let mut calls = players(&c, count, &[patch]).await?;
    sleep(600 * MS).await;
    for id in 1..=count {
        c.request("PATCH", &id.to_string(), json!({"paused":false}), 200)
            .await?;
    }
    for call in &calls {
        call.server.journal.wait(&mut 0, IO, Entry::rtp).await?;
    }
    sleep(800 * MS).await;
    let label = format!("{codec}-{count}-{shared}");
    window(&label, "radio", env::var("HZ")?.parse()?).await?;
    let connections = opened()? - initial;
    ensure!(
        connections == if shared { 1 } else { count },
        "{label}, {connections} connections"
    );
    let path = Path::new("/result/pcm");
    let mut samples = 0;
    for (id, call) in calls.iter_mut().enumerate() {
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
        let mut buf = [0; 1920];
        let mut pcm = Vec::new();
        let mut prev = None;
        for entry in call
            .server
            .journal
            .since(0)?
            .iter()
            .filter(|e| e.rtp())
            .take(200)
        {
            let packet = call.transport.open(&entry.bytes)?;
            check_rtp(&mut prev, &packet)?;
            ensure!(packet.opus != SILENCE, "{label} silence {id}");
            ensure!(decoder.decode(&packet.opus, &mut buf, false)? == 960);
            pcm.extend(buf.iter().flat_map(|x| x.to_le_bytes()));
        }
        samples = pcm.len() / 2;
        ensure!(samples == 200 * 1920 && pcm.iter().any(|&v| v != 0));
        if path.exists() {
            ensure!(pcm == fs::read(path)?, "PCM {label} voice {id}");
        } else {
            ensure!(!shared && count == 1);
            fs::write(path, &pcm)?;
        }
    }
    if shared && codec == "mp3" && count == 5 {
        c.request("DELETE", "1", Value::Null, 204).await?;
        c.request("PATCH", "2", json!({"paused":true}), 200).await?;
        let pos = |state: &Value| state["state"]["position"].as_u64().unwrap_or(0);
        let state = async |id| c.request("GET", id, Value::Null, 200).await;
        let paused = pos(&state("2").await?);
        let playing = pos(&state("3").await?);
        sleep(30_000 * MS).await;
        ensure!(pos(&state("2").await?) == paused);
        ensure!(pos(&state("3").await?) >= playing + 28_000);
        c.request("PATCH", "2", json!({"paused":false}), 200)
            .await?;
        sleep(1200 * MS).await;
        let resumed = pos(&state("2").await?);
        ensure!(resumed >= paused + 800 && opened()? == initial + 1);
        eprintln!("PAUSE 30 s position={paused} resume={resumed}");
        for id in 2..=count {
            c.request("DELETE", &id.to_string(), Value::Null, 204)
                .await?;
        }
    } else {
        remove_players(&c, count).await?;
    }
    drop(calls);
    if shared && codec == "mp3" && count == 2 {
        shared_outage(&c).await?;
    }
    sleep(500 * MS).await;
    let after = resources()?;
    eprintln!(
        "RADIO {label} connections={connections} pcm={samples} before={before:?} after={after:?}"
    );
    ensure!(after.0 == 0);
    if count == 25 {
        // Tokio worker threads expire after the players are destroyed.
        sleep(11_000 * MS).await;
        let idle = resources()?;
        ensure!(idle.0 == 0 && idle.2 <= before.2);
        let mut names = std::collections::BTreeMap::new();
        for task in fs::read_dir("/proc/1/task")? {
            let name = fs::read_to_string(task?.path().join("comm"))?;
            *names.entry(name.trim().to_owned()).or_insert(0) += 1;
        }
        eprintln!("IDLE {label} {idle:?} {names:?}");
    }
    Ok(())
}

async fn shared_outage(c: &Client) -> Result<()> {
    for mode in ["shared", "failed"] {
        let id = format!("{BASE}/outage/ts/{mode}");
        let mut mark = c.log.mark();
        let encoded = super::outages::encoded("ts", id, 3000)?;
        let mut calls = players(c, 2, &[json!({"track":{"encoded":encoded}})]).await?;
        let mut end = 0;
        timeout(IO, async {
            while end < 2 {
                c.event(&mut mark, "TrackEndEvent").await?;
                end += 1;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        sleep(600 * MS).await;
        let events = c.events(0)?;
        let mut reference = None;
        for (i, call) in calls.iter_mut().enumerate() {
            let id = (i + 1).to_string();
            let kinds = events
                .iter()
                .filter(|v| v["guildId"] == id && v["op"] == "event")
                .filter_map(|v| v["type"].as_str())
                .collect::<Vec<_>>();
            if mode == "failed" {
                ensure!(
                    kinds.ends_with(&["TrackStartEvent", "TrackExceptionEvent", "TrackEndEvent"]),
                    "{kinds:?}"
                );
            } else {
                ensure!(
                    kinds.ends_with(&["TrackStartEvent", "TrackEndEvent"]),
                    "{kinds:?}"
                );
                let mut pcm = Vec::new();
                let mut buf = [0; 1920];
                let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
                for e in call.server.journal.since(0)?.iter().filter(|e| e.rtp()) {
                    let p = call.transport.open(&e.bytes)?;
                    if p.opus != SILENCE {
                        let n = decoder.decode(&p.opus, &mut buf, false)?;
                        pcm.extend_from_slice(&buf[..2 * n]);
                    }
                }
                ensure!(pcm.len() > 200_000);
                if let Some(other) = &reference {
                    ensure!(&pcm == other);
                }
                reference = Some(pcm);
            }
            eprintln!("OUTAGE {mode} voice={id} events={kinds:?}");
        }
        remove_players(c, 2).await?;
    }
    Ok(())
}

fn resources() -> Result<(usize, usize, usize)> {
    let tasks = fs::read_dir("/proc/1/task")?.collect::<std::io::Result<Vec<_>>>()?;
    let readers = tasks
        .iter()
        .filter_map(|t| fs::read_to_string(t.path().join("comm")).ok())
        .filter(|s| matches!(s.trim(), "player-track" | "radio"))
        .count();
    Ok((readers, tasks.len(), fs::read_dir("/proc/1/fd")?.count()))
}

fn busy() -> Result<u64> {
    let data = fs::read_to_string("/proc/stat")?;
    data.lines()
        .next()
        .context("cpu")?
        .split_whitespace()
        .skip(1)
        .take(8)
        .enumerate()
        .filter(|(i, _)| !matches!(i, 3 | 4))
        .try_fold(0, |n, (_, v)| Ok(n + v.parse::<u64>()?))
}

fn switches() -> Result<u64> {
    let mut count = 0;
    for tid in fs::read_dir("/proc/1/task")? {
        let Ok(data) = fs::read_to_string(tid?.path().join("status")) else {
            continue;
        };
        if data
            .lines()
            .next()
            .is_some_and(|s| s.ends_with("player-track"))
        {
            count += data
                .lines()
                .find_map(|s| s.strip_prefix("voluntary_ctxt_switches:"))
                .context("ctxt")?
                .trim()
                .parse::<u64>()?;
        }
    }
    Ok(count)
}

async fn window(label: &str, phase: &str, hz: f64) -> Result<()> {
    let from = switches()?;
    let (ticks, _) = usage()?;
    let host = busy()?;
    let start = Instant::now();
    sleep(4000 * MS).await;
    let (end, rss) = usage()?;
    let elapsed = start.elapsed().as_secs_f64();
    let cpu = (end - ticks) as f64 / hz / elapsed;
    let other = (busy()? - host) as f64 / hz / elapsed - cpu;
    let switches = (switches()? as i64 - from as i64) as f64 / elapsed;
    let status = fs::read_to_string("/proc/1/status")?;
    let kb = |name: &str| {
        status
            .lines()
            .find(|line| line.starts_with(name))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
    };
    eprintln!(
        "WINDOW {}",
        json!({"label":label,"phase":phase,"cpu":cpu*100.,"rss":rss,"anon":kb("RssAnon:"),"file":kb("RssFile:"),"other":other,"retry":other>2.,"switches":switches})
    );
    Ok(())
}

#[tokio::test]
#[ignore = "LVRS_BEFORE=... tools/bench transitions"]
async fn cost() -> Result<()> {
    let hz = env::var("HZ")?.parse::<f64>()?;
    let codec = env::var("CODEC")?;
    let label = env::var("LVRS_EFFECTS")?;
    sleep(1000 * MS).await;
    window(&label, "idle", hz).await?;
    let c = Client::open(RUST).await?;
    let t = c.load(&format!("{BASE}/long.{codec}")).await?;
    ensure!(t["loadType"] == "track");
    let track = json!({"encoded":t["data"]["encoded"]});
    let count = env::var("PLAYERS")?.parse::<usize>()?;
    ensure!((1..=25).contains(&count));
    let mut calls = players(&c, count, &[json!({"track":track})]).await?;
    for call in &calls {
        call.server.journal.wait(&mut 0, IO, Entry::rtp).await?;
    }
    sleep(2100 * MS).await;
    window(&label, "playing", hz).await?;
    let passes = match label.as_str() {
        "repeat" => 5,
        "plain" | "active" => 1,
        _ => 0,
    };
    for _ in 0..passes {
        use futures_util::{TryStreamExt, stream};
        let mark = c.log.mark();
        let patch = if label == "plain" {
            json!({"nextTrack":track,"endTime":9200})
        } else {
            json!({"nextTrack":track,"skipToNext":true,"transition":{"duration":6000}})
        };
        stream::iter(1..=count)
            .map(Ok::<_, anyhow::Error>)
            .try_for_each_concurrent(16, |id| {
                let c = &c;
                let patch = patch.clone();
                async move {
                    c.request("PATCH", &id.to_string(), patch, 200).await?;
                    Ok(())
                }
            })
            .await?;
        sleep(900 * MS).await;
        window(&label, "mix", hz).await?;
        let events = c.events(mark)?;
        ensure!(
            events
                .iter()
                .filter(|v| v["type"] == "TrackStartEvent"
                    && (label == "plain"
                        || v["track"]["info"]["position"].as_u64().unwrap_or(0) >= 2980))
                .count()
                == count
        );
        sleep(2300 * MS).await;
        window(&label, "after", hz).await?;
    }
    let mut min = usize::MAX;
    let mut bytes = Vec::new();
    for (id, call) in calls.iter_mut().enumerate() {
        let mut prev = None;
        let mut n = 0;
        for e in call.server.journal.since(0)?.iter().filter(|e| e.rtp()) {
            let p = call.transport.open(&e.bytes)?;
            check_rtp(&mut prev, &p)?;
            ensure!(p.opus != SILENCE, "silence {label} {codec} {id} {n}");
            if id == 0 && n < 300 {
                bytes.extend_from_slice(&(p.opus.len() as u16).to_be_bytes());
                bytes.extend_from_slice(&p.opus);
            }
            n += 1;
        }
        min = min.min(n);
    }
    ensure!(min >= 300);
    let path = Path::new("/result/opus");
    if path.exists() {
        ensure!(fs::read(path)? == bytes, "different packets");
    } else {
        fs::write(path, &bytes)?;
    }
    eprintln!(
        "PACKETS {codec} {label} voices={count} min={min} first_300={}",
        bytes.len()
    );
    remove_players(&c, count).await?;
    Ok(())
}
