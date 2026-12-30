//! Same client, same voices and same witness thread as perf and hostile.
use super::*;
use hostile::{MAX_NOISE, TRIES, cgroup, sleeper};
use tokio::sync::watch;

fn quantiles(sample: &mut [u64]) -> Value {
    sample.sort_unstable();
    let at = |q| {
        sample
            .get(sample.len().saturating_sub(1) * q / 100)
            .copied()
    };
    json!({"p50_us":at(50usize),"p99_us":at(99),"max_us":at(100)})
}

fn packets(calls: &mut [Call], marks: Vec<usize>, expected: usize) -> Result<Value> {
    let ends: Vec<_> = calls.iter().map(|c| c.server.journal.mark()).collect();
    let (mut intervals, mut counts) = (Vec::new(), Vec::new());
    let (mut missing, mut silence, mut unchecked, mut deficit) = (0usize, 0, 0, 0);
    for ((call, start), end) in calls.iter_mut().zip(marks).zip(ends) {
        let (mut last, mut seq, mut count) = (None, None, 0usize);
        let mut valid = true;
        for (i, p) in call.server.journal.since(0)?.iter().take(end).enumerate() {
            if !p.rtp() {
                continue;
            }
            let current = u16::from_be_bytes(p.bytes.get(2..4).context("short RTP")?.try_into()?);
            if let Some(previous) = seq.replace(current) {
                let gap = current.wrapping_sub(previous).wrapping_sub(1);
                ensure!(gap < 32768, "duplicated or out-of-order RTP");
                if i >= start {
                    missing += usize::from(gap);
                }
                // The nonce checker requires a continuous sequence from the first packet.
                valid &= gap == 0;
            }
            let silent = valid && call.transport.open(&p.bytes)?.opus == SILENCE;
            if i < start {
                continue;
            }
            unchecked += usize::from(!valid);
            silence += usize::from(silent);
            if let Some(t) = last.replace(p.at) {
                intervals.push((p.at - t).as_micros() as u64);
            }
            count += 1;
        }
        // A window edge can cut a frame. Do not confuse lateness with RTP loss.
        deficit += expected.saturating_sub(count + 1);
        counts.push(count);
    }
    Ok(
        json!({"interval":quantiles(&mut intervals),"packets":counts.iter().sum::<usize>(),
        "min":counts.iter().min(),"silent":silence,"lost":missing,"unchecked":unchecked,
        "deficit":deficit,"empty":counts.iter().filter(|&&n| n==0).count()}),
    )
}

async fn load(c: &Client, url: &str) -> Result<Value> {
    let v = c.load(url).await?;
    ensure!(
        v["loadType"] == "track" && v["data"]["encoded"].is_string(),
        "load {url}"
    );
    Ok(json!({"encoded":v["data"]["encoded"]}))
}

async fn playback(c: &Client, mode: &str) -> Result<Value> {
    let file = match mode {
        "mp3" => "long.mp3",
        "aac" => "long.m4a",
        "wav" => "seek.wav",
        _ => "long.ogg",
    };
    let track = load(c, &format!("{BASE}/{file}")).await?;
    let mut body = json!({"track":track});
    if mode == "volume" {
        body["volume"] = json!(50);
    }
    if mode == "filters" {
        body["filters"] = json!({"equalizer":[{"band":2,"gain":0.2}],
                "rotation":{"rotationHz":0.2},"lowPass":{"smoothing":5.0}});
    }
    Ok(body)
}

async fn heat(host: &'static str) -> Result<Value> {
    let c = Client::open(host).await?;
    let mut patches = vec![];
    for mode in ["opus", "volume", "mp3", "filters"] {
        patches.push(playback(&c, mode).await?);
    }
    let calls = players(&c, 12, &patches).await?;
    for call in &calls {
        call.server.journal.wait(&mut 0, IO, Entry::rtp).await?;
    }
    let mut cpu = Vec::new();
    let mut stable = false;
    let begin = Instant::now();
    for _ in 0..11 {
        let before = cgroup("cpu.stat")?["usage_usec"];
        let start = Instant::now();
        for i in 0u32..20 {
            match i % 3 {
                0 => {
                    load(&c, &format!("{BASE}/wav")).await?;
                }
                1 => {
                    c.patch(json!({"volume":50+i%2})).await?;
                }
                _ => {
                    rest(
                        host,
                        "POST",
                        "/v4/decodetracks",
                        json!([patches[0]["track"]["encoded"]]),
                        200,
                    )
                    .await?;
                }
            }
            sleep(((i + 1) * 250 * MS).saturating_sub(start.elapsed())).await;
        }
        let pct = (cgroup("cpu.stat")?["usage_usec"] - before) as f64
            / start.elapsed().as_secs_f64()
            / 1e4;
        cpu.push(pct);
        if cpu.len() >= 6 {
            let recent = &cpu[cpu.len() - 3..];
            if recent
                .iter()
                .all(|value| (value - pct).abs() <= 3.0f64.max(pct * 0.1))
            {
                stable = true;
                break;
            }
        }
    }
    let elapsed = begin.elapsed().as_secs_f64();
    remove_players(&c, 12).await?;
    c.delete().await?;
    Ok(json!({"cpu":cpu,"seconds":elapsed,"stable":stable}))
}

async fn audio(host: &'static str, mode: &str, n: usize, seconds: u64, warm: u64) -> Result<Value> {
    let mut calls = vec![];
    let mut client = None;
    if n > 0 {
        let c = Client::open(host).await?;
        calls = players(&c, n, &[playback(&c, mode).await?]).await?;
        // Keep silent voices in the denominator even under overload.
        let until = Instant::now() + Duration::from_secs(4);
        for call in &calls {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero()
                || call
                    .server
                    .journal
                    .wait(&mut 0, left, Entry::rtp)
                    .await
                    .is_err()
            {
                break;
            }
        }
        client = Some(c);
    }
    sleep(Duration::from_secs(warm)).await;
    let marks = calls.iter().map(|c| c.server.journal.mark()).collect();
    let cpu = cgroup("cpu.stat")?;
    let start = Instant::now();
    let duration = Duration::from_secs(seconds);
    let mut memory = Vec::new();
    let mut loads = JoinSet::new();
    let mut sent = 0;
    while start.elapsed() < duration {
        if mode == "mixed" && sent < seconds * 20 && start.elapsed() >= sent as u32 * 50 * MS {
            ensure!(loads.len() < 1000, "too many loads");
            loads.spawn(async move {
                let r = rest(
                    host,
                    "GET",
                    &format!("/v4/loadtracks?identifier={BASE}/wav"),
                    Value::Null,
                    200,
                )
                .await?;
                ensure!(r["loadType"] == "track");
                Ok::<_, anyhow::Error>(())
            });
            sent += 1;
        }
        memory.push(cgroup("memory.current")?[""]);
        let next = if mode == "mixed" {
            sent as u32 * 50 * MS
        } else {
            start.elapsed() + 100 * MS
        };
        sleep(next.min(duration).saturating_sub(start.elapsed())).await;
    }
    let elapsed = start.elapsed().as_secs_f64();
    let end = cgroup("cpu.stat")?;
    let stat = cgroup("memory.stat")?;
    let peak = cgroup("memory.peak")?[""];
    let mut out = packets(&mut calls, marks, seconds as usize * 50)?;
    let mut success = 0;
    while let Some(r) = loads.join_next().await {
        success += usize::from(r?.is_ok());
    }
    if let Some(c) = client {
        remove_players(&c, n).await?;
    }
    memory.sort_unstable();
    out["resources"] = json!({"seconds":elapsed,"cpu":(end["usage_usec"]-cpu["usage_usec"]) as f64/elapsed/1e4,
        "throttled_us":end["throttled_usec"]-cpu["throttled_usec"],"steady":memory[memory.len()/2],
        "peak":memory.last(),"lifetime_peak":peak,"anon":stat["anon"],"file":stat["file"],"kernel":stat["kernel"],"sock":stat["sock"]});
    out["loads"] = json!([sent, success]);
    Ok(out)
}

async fn api(host: &'static str, seconds: u64, warm: u64) -> Result<Value> {
    let c = Client::open(host).await?;
    let t = load(&c, &format!("{BASE}/wav")).await?;
    let addr = timeout(IO, tokio::net::lookup_host(host))
        .await??
        .next()
        .context("address")?
        .to_string();
    let mut out = json!({});
    for (name, method, path, body) in [
        (
            "decode",
            "POST",
            "/v4/decodetracks".into(),
            json!(vec![&t["encoded"]; 10]),
        ),
        (
            "load",
            "GET",
            format!("/v4/loadtracks?identifier={BASE}/wav"),
            Value::Null,
        ),
        ("patch", "PATCH", c.url(GUILD), json!({"volume":50})),
    ] {
        for reuse in [false, true] {
            if reuse && warm == 1 {
                continue;
            }
            for (measure, secs) in [(false, warm), (true, seconds)] {
                let mut connection = None;
                let mut sample = vec![];
                let start = Instant::now();
                while start.elapsed().as_secs() < secs
                    || (!measure && warm > 1 && sample.len() < 1000)
                {
                    // Same connection lifetime, below the limits of both servers.
                    if !reuse || sample.len().is_multiple_of(64) {
                        connection = None;
                    }
                    let mut data = body.clone();
                    if name == "patch" {
                        data["volume"] = json!(50 + sample.len() % 2);
                    }
                    let begin = Instant::now();
                    let result =
                        exchange(&mut connection, &addr, method, &path, data.clone(), 200).await?;
                    sample.push(begin.elapsed().as_micros() as u64);
                    ensure!(sample.len() <= 500_000);
                    match name {
                        "decode" => ensure!(result.as_array().is_some_and(|a| a.len() == 10)),
                        "load" => ensure!(result["loadType"] == "track"),
                        _ => ensure!(result["volume"] == data["volume"]),
                    }
                }
                if measure {
                    let elapsed = start.elapsed().as_secs_f64();
                    let key = if reuse {
                        format!("{name}_keep")
                    } else {
                        name.to_string()
                    };
                    out[key] = json!({"rate":sample.len() as f64/elapsed,"count":sample.len(),
                    "seconds":elapsed,"latency":quantiles(&mut sample)});
                }
            }
        }
    }
    c.delete().await?;
    Ok(out)
}

async fn delays(host: &'static str) -> Result<Value> {
    let mut c = Client::open(host).await?;
    let (_track, url) = markers(40).await?;
    let track = load(&c, &url).await?;
    let mut out = json!({});
    for next in [false, true] {
        let mut call = c.join(GUILD).await?;
        let mut mark = c.log.mark();
        let mut body = json!({"track":track});
        if next {
            body["nextTrack"] = track.clone();
        }
        let start = call.server.journal.elapsed();
        let p = c.patch(body).await?;
        if next && !p["nextTrack"].is_object() {
            ensure!(host == REF);
            c.delete().await?;
            break;
        }
        let finish = c.event(&mut mark, "TrackEndEvent").await?;
        ensure!(finish["reason"] == "finished");
        if !next {
            c.patch(json!({"track":track})).await?;
        }
        let mut last = start;
        for i in 0..=40 {
            let (at, p) = loop {
                let (at, p) = call.packet().await?;
                if p.opus != SILENCE {
                    break (at, p);
                }
            };
            ensure!(position(&p.opus)? == i % 40);
            if i == 0 && !next {
                out["first_us"] = json!((at - start).as_micros());
            }
            if i == 40 {
                out[if next { "next_us" } else { "client_us" }] = json!((at - last).as_micros());
            }
            last = at;
        }
        c.delete().await?;
    }
    let mut call = c.join(GUILD).await?;
    let track = load(&c, &format!("{BASE}/seek.wav")).await?;
    let start = call.server.journal.elapsed();
    c.patch(json!({"track":track})).await?;
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Mono)?;
    let mut pcm = [0i16; 960];
    for _ in 0..10 {
        let (at, p) = call.packet().await?;
        if out["wav_first_us"].is_null() && p.opus != SILENCE {
            out["wav_first_us"] = json!((at - start).as_micros());
        }
        decoder.decode(&p.opus, &mut pcm, false)?;
    }
    ensure!(out["wav_first_us"].is_number(), "first WAV audio missing");
    let start = call.server.journal.elapsed();
    c.patch(json!({"position":45000})).await?;
    for _ in 0..250 {
        let (at, p) = call.packet().await?;
        let len = decoder.decode(&p.opus, &mut pcm, false)?;
        let hz = pcm[..len]
            .windows(2)
            .filter(|w| w[0] < 0 && w[1] >= 0)
            .count()
            * 50;
        if at >= start && (750..=950).contains(&hz) {
            out["seek_us"] = json!((at - start).as_micros());
            break;
        }
    }
    ensure!(out["seek_us"].is_number(), "audio after seek missing");
    rest(
        host,
        "PATCH",
        &format!("/v4/sessions/{}", c.sid),
        json!({"resuming":true,"timeout":10}),
        200,
    )
    .await?;
    c.tasks.shutdown().await;
    sleep(350 * MS).await;
    let begin = Instant::now();
    c.connect(true).await?;
    out["resume_us"] = json!(begin.elapsed().as_micros());
    ensure!(c.get().await?["state"]["connected"] == true);
    c.delete().await?;
    Ok(out)
}

// A request always aligned with the arrival of a frame flips between 20 and 40 ms.
async fn block(host: &'static str, n: usize) -> Result<Value> {
    use std::hash::{BuildHasher, RandomState};
    let c = Client::open(host).await?;
    let load_calls = players(&c, n, &[playback(&c, "mp3").await?]).await?;
    for call in &load_calls {
        call.server.journal.wait(&mut 0, IO, Entry::rtp).await?;
    }
    let (_track, url) = markers(40).await?;
    let intro = load(&c, &url).await?;
    let random = RandomState::new();
    let offset = |i: u32| Duration::from_micros(random.hash_one(i) % 20_000);
    let mut starts = Vec::new();
    let mut seeks = Vec::new();
    for i in 0..65 {
        let mut call = c.join(GUILD).await?;
        sleep(20 * MS + offset(i)).await;
        let start = call.server.journal.elapsed();
        c.patch(json!({"track":intro})).await?;
        let (at, p) = call.packet().await?;
        ensure!(position(&p.opus)? == 0);
        if i >= 5 {
            starts.push((at - start).as_micros());
        }
        c.delete().await?;
    }

    let mut call = c.join(GUILD).await?;
    c.patch(playback(&c, "wav").await?).await?;
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Mono)?;
    let mut pcm = [0i16; 960];
    for i in 0..65 {
        // Stabilize the decoder on the old signal, then target the other frequency.
        for _ in 0..3 {
            decoder.decode(&call.packet().await?.1.opus, &mut pcm, false)?;
        }
        sleep(offset(i + 65)).await;
        let high = i % 2 == 0;
        let target = if high { 45000 } else { 5000 };
        let start = call.server.journal.elapsed();
        c.patch(json!({"position":target})).await?;
        let mut elapsed = None;
        for _ in 0..250 {
            let (at, p) = call.packet().await?;
            let len = decoder.decode(&p.opus, &mut pcm, false)?;
            let hz = pcm[..len]
                .windows(2)
                .filter(|w| w[0] < 0 && w[1] >= 0)
                .count()
                * 50;
            let band = if high { 750..=950 } else { 350..=550 };
            if at >= start && band.contains(&hz) {
                elapsed = Some((at - start).as_micros());
                break;
            }
        }
        let elapsed = elapsed.context("frequency after seek missing")?;
        if i >= 5 {
            seeks.push(elapsed);
        }
    }
    c.delete().await?;
    for call in &load_calls {
        let journal = &call.server.journal;
        journal.wait(&mut journal.mark(), IO, Entry::rtp).await?;
    }
    remove_players(&c, n).await?;
    ensure!(starts.len() == 60 && seeks.len() == 60);
    Ok(json!({"starts_us":starts,"seeks_us":seeks}))
}

async fn soak(host: &'static str, seconds: u64) -> Result<Value> {
    let c = Client::open(host).await?;
    let track = load(&c, &format!("{BASE}/long.ogg")).await?;
    let mut cur = c.log.mark();
    let mut calls = players(&c, 25, &[json!({"track":track,"nextTrack":track})]).await?;
    for call in &calls {
        call.server.journal.wait(&mut 0, IO, Entry::rtp).await?;
    }
    let marks = calls
        .iter()
        .map(|call| call.server.journal.mark())
        .collect();
    let start = Instant::now();
    let duration = Duration::from_secs(seconds);
    let mut ends = 0;
    while start.elapsed() < duration {
        let remaining = duration.saturating_sub(start.elapsed());
        let Ok(e) = c
            .log
            .wait(&mut cur, remaining.min(65 * Duration::from_secs(1)), |p| {
                p.json().is_some_and(|v| v["type"] == "TrackEndEvent")
            })
            .await
        else {
            ensure!(start.elapsed() >= duration, "track end missing");
            break;
        };
        let event = e.json().context("event")?;
        ensure!(event["reason"] == "finished");
        let p = c
            .request(
                "PATCH",
                event["guildId"].as_str().context("player")?,
                json!({"nextTrack":track}),
                200,
            )
            .await?;
        ensure!(p["nextTrack"].is_object());
        ends += 1;
    }
    let mut out = packets(&mut calls, marks, seconds as usize * 50)?;
    out["finished"] = json!(ends);
    remove_players(&c, 25).await?;
    Ok(out)
}

#[tokio::test]
#[ignore = "tools/measure"]
async fn run() -> Result<()> {
    let mode = env::var("CODEC")?;
    let host = if env::var("LVRS_SIDE")? == "rust" {
        RUST
    } else {
        REF
    };
    let n = env::var("PLAYERS")?.parse::<usize>()?;
    let seconds = env::var("SECONDS_MEASURE")?.parse::<u64>()?;
    let warm = env::var("WARM")?.parse::<u64>()?;
    ensure!(seconds > 0 && seconds <= 1800 && warm <= 30 && n <= 300);
    let (stop, rx) = watch::channel(false);
    let witness = sleeper(rx);
    let result = match mode.as_str() {
        "api" => api(host, seconds, warm).await,
        "delays" => delays(host).await,
        "block" => block(host, n).await,
        "soak" => soak(host, seconds).await,
        "heat" => heat(host).await,
        _ => audio(host, &mode, n, seconds, warm).await,
    };
    stop.send_replace(true);
    let noise = witness.join().map_err(|_| anyhow::anyhow!("witness"))?;
    eprintln!(
        "MEASURE {}",
        json!({"noise_ms":noise,"retry":noise>MAX_NOISE,"tries":TRIES,
        "result":result.as_ref().ok()})
    );
    result.map(|_| ())
}

#[test]
fn empty_and_tail() {
    assert_eq!(quantiles(&mut [])["max_us"], Value::Null);
    assert_eq!(
        quantiles(&mut [3, 1, 2, 99]),
        json!({"p50_us":2,"p99_us":3,"max_us":99})
    );
}
