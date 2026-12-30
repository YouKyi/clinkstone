//! Run by crates/player/check in the build container.
use super::*;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::SyncSender;

fn path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("PLAYER_REFERENCE").expect("use crates/player/check")).join(name)
}

fn settings(key: &str) -> Filters {
    let all = key == "all";
    let mut gains = [0.; 15];
    for (band, value) in [(0, 0.12), (4, -0.1), (8, 0.23), (11, -0.2), (14, 0.3)] {
        gains[band] = value;
    }
    Filters {
        dsp: None,
        volume: match key {
            "all" | "volume" => Some(0.7),
            "neutral" | "one" => Some(1.),
            "near" => Some(1.01),
            "negative" => Some(-0.2),
            "invalid" => Some(6.),
            "depth" => Some(0.5),
            _ => None,
        },
        equalizer: (all || key == "eq").then_some(gains),
        karaoke: (all || key == "karaoke").then_some(Karaoke {
            level: 0.65,
            mono_level: 0.8,
            ..Default::default()
        }),
        timescale: match key {
            "all" | "tempo" => Some(Timescale {
                speed: 1.25,
                ..Default::default()
            }),
            "pitch" => Some(Timescale {
                pitch: 1.2,
                ..Default::default()
            }),
            "rate" => Some(Timescale {
                rate: 0.8,
                ..Default::default()
            }),
            "bad-speed" => Some(Timescale {
                speed: 0.,
                ..Default::default()
            }),
            "bad-pitch" => Some(Timescale {
                pitch: 0.,
                ..Default::default()
            }),
            "bad-rate" => Some(Timescale {
                rate: 0.,
                ..Default::default()
            }),
            _ => None,
        },
        tremolo: match key {
            "all" | "tremolo" => Some(Modulation::default()),
            "bad-hz" => Some(Modulation {
                frequency: 0.,
                depth: 0.5,
            }),
            "bad-depth" => Some(Modulation {
                frequency: 2.,
                depth: 1.1,
            }),
            _ => None,
        },
        vibrato: match key {
            "all" | "vibrato" => Some(Modulation::default()),
            "bad-vibrato" => Some(Modulation {
                frequency: 15.,
                depth: 0.5,
            }),
            "idle" | "depth" => Some(Modulation {
                depth: 0.,
                ..Default::default()
            }),
            _ => None,
        },
        distortion: (all || key == "distortion").then_some(Distortion {
            sin_offset: 0.2,
            sin_scale: 1.1,
            tan_offset: 0.15,
            offset: -0.03,
            scale: 1.5,
            ..Default::default()
        }),
        rotation_hz: matches!(key, "order" | "rotation" | "all").then_some(-1.5),
        channel_mix: matches!(key, "order" | "mix" | "all").then_some(ChannelMix {
            left_to_left: 0.75,
            left_to_right: 0.25,
            right_to_left: 0.3,
            right_to_right: 0.7,
        }),
        low_pass: (all || key == "lowpass" || key == "one").then_some(LowPass { smoothing: 4. }),
    }
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect()
}

struct Fixture {
    format: Format,
    wav: Vec<i16>,
    packets: Vec<Vec<u8>>,
    count: usize,
    fail: bool,
    broken: bool,
}

impl Fixture {
    fn new(row: &[&str]) -> Arc<Self> {
        let mut f = Self {
            format: STEREO,
            wav: Vec::new(),
            packets: Vec::new(),
            count: row[2].parse().unwrap(),
            fail: row[1] == "fail",
            broken: row[1] == "broken",
        };
        match row[1] {
            "opus" | "short" => {
                let data = fs::read(path(&format!("{}.bin", row[1]))).unwrap();
                let mut rest = &data[..];
                while !rest.is_empty() {
                    let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
                    f.packets.push(rest[2..2 + len].to_vec());
                    rest = &rest[2 + len..];
                }
            }
            key => {
                let name = if f.fail || f.broken { "wav" } else { key };
                let data = fs::read(path(&format!("{name}.wav"))).unwrap();
                assert_eq!(&data[36..40], b"data");
                f.format.sample_rate = u32::from_le_bytes(data[24..28].try_into().unwrap());
                f.wav = samples(&data[44..]);
            }
        }
        Arc::new(f)
    }

    fn block(&self, index: usize) -> Block<'_> {
        if self.packets.is_empty() {
            let size = self.format.sample_rate as usize / 25;
            let start = index * size % self.wav.len();
            Block::I16(&self.wav[start..start + size])
        } else {
            Block::Opus(&self.packets[index % self.packets.len()])
        }
    }

    fn play(self: &Arc<Self>, player: &Player, id: &str) -> SyncSender<usize> {
        let (feed, rx) = mpsc::sync_channel(16);
        let source = self.clone();
        let track = Track::new(info(id), Options::default(), move || {
            if source.fail {
                return Err(fault(OPEN, "java.io.EOFException"));
            }
            Ok(Box::new(Source {
                source,
                rx,
                index: 0,
                permitted: 0,
            }))
        });
        player.play(track).unwrap();
        feed
    }
}

struct Source {
    source: Arc<Fixture>,
    rx: Receiver<usize>,
    index: usize,
    permitted: usize,
}

impl Reader for Source {
    fn format(&self) -> Format {
        self.source.format
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        if self.permitted == 0 {
            self.permitted = self
                .rx
                .recv_timeout(WAIT)
                .map_err(|_| fault(DECODE, "java.io.IOException: feed"))?;
        }
        self.permitted -= 1;
        if self.index == self.source.count {
            if self.source.broken {
                return Err(fault(DECODE, "java.io.EOFException"));
            }
            return Ok(None);
        }
        let block = self.source.block(self.index);
        self.index += 1;
        Ok(Some(block))
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        self.index = ms as usize / 20;
        Ok(ms)
    }
}

fn event(e: &Event) -> String {
    match e {
        Event::Start(s) => format!("start {} {}", s.info.identifier, s.position),
        Event::End(s, why) => {
            let reason = match why {
                EndReason::Stopped => "STOPPED",
                EndReason::Finished => "FINISHED",
                EndReason::Replaced => "REPLACED",
                EndReason::LoadFailed => "LOAD_FAILED",
                EndReason::Cleanup => "CLEANUP",
            };
            format!("end {} {reason} {}", s.info.identifier, s.position)
        }
        Event::Stuck(_, ms) => format!("stuck {ms}"),
        Event::Marker(_, state) => format!("marker {state:?}"),
        Event::Exception(_, err) => format!(
            "error {} {} {}",
            format!("{:?}", err.severity).to_uppercase(),
            err.message,
            err.causes.last().unwrap()
        ),
    }
}

#[derive(Default)]
struct Output {
    positions: Vec<u64>,
    events: Vec<String>,
    decoded: Vec<i16>,
}

fn quality(name: &str) -> Quality {
    match name {
        "medium" => Quality::Medium,
        "high" => Quality::High,
        _ => Quality::Low,
    }
}

fn run(row: &[&str], fixture: &Arc<Fixture>, bench: bool) -> Output {
    let p = Player::new(Config {
        track_stuck_threshold_ms: if row[0] == "stuck" { 100 } else { 10000 },
        resampling_quality: quality(row[0]),
        opus_encoding_quality: if row[0] == "quality0" { 0 } else { 10 },
        ..Default::default()
    })
    .unwrap();
    let events = listen(&p);
    p.set_volume(row[4].parse().unwrap());
    p.set_filters(settings(row[3])).unwrap();
    let mut feed = fixture.play(&p, "a");
    let mut out = Output::default();
    let mut packet = [0; MAX_PACKET];
    let mut decoder = (!bench).then(|| audio::decoder(2).unwrap());
    let mut pcm = [0; 1920];
    for cmd in &row[5..] {
        let (action, arg) = cmd.split_once(':').unwrap_or((cmd, ""));
        match action {
            "feed" => feed.send(arg.parse().unwrap()).unwrap(),
            "stop" => p.stop(),
            "replace" => feed = fixture.play(&p, "b"),
            "pause" => {
                p.pause(true);
                assert!(p.provide(&mut packet).is_none());
            }
            "resume" => p.pause(false),
            "cleanup" => p.0.maintain(Instant::now() + Duration::from_secs(61)),
            "stall" => {
                thread::sleep(Duration::from_millis(150));
                assert!(p.provide(&mut packet).is_none());
            }
            "error" => until(|| p.0.state().current.as_ref().is_some_and(|s| s.failed)),
            "seek" => p.seek(arg.parse().unwrap()),
            "filter" => p.set_filters(settings(arg)).unwrap(),
            "end" => p.set_end_time(Some(arg.parse().unwrap())).unwrap(),
            "take" | "drain" => {
                let n = if action == "drain" {
                    let _ = feed.send(fixture.count + 1);
                    usize::MAX
                } else {
                    arg.parse().unwrap()
                };
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut taken = 0;
                while taken < n {
                    if let Some((bytes, t)) = p.provide(&mut packet) {
                        if let Some(dec) = &mut decoder {
                            if row[1] == "opus" && row[4] == "100" {
                                assert_eq!(packet[..bytes], fixture.packets[(t / 20) as usize - 1]);
                            }
                            if row[4] == "0" {
                                assert_eq!(packet[..bytes], [0xfc, 0xff, 0xfe]);
                            }
                            assert_eq!(
                                audio::decode(dec, &packet[..bytes], &mut pcm).unwrap(),
                                960
                            );
                            out.decoded.extend_from_slice(&pcm);
                            out.positions.push(t);
                        }
                        taken += 1;
                    } else {
                        let status = p.status();
                        if status.buffered == 0 && status.track.is_none() {
                            break;
                        }
                        assert!(Instant::now() < deadline, "{} {status:?}", row[0]);
                        thread::sleep(Duration::from_micros(100));
                    }
                }
                if bench {
                    assert!(taken > 0);
                }
                if action == "take" {
                    assert_eq!(taken, n);
                }
            }
            _ => panic!("{cmd}"),
        }
    }
    p.0.dispatch();
    out.events = events.try_iter().map(|e| event(&e)).collect();
    if bench {
        assert_eq!(out.events.len(), 2);
    }
    out
}

// Same chain, observed before the loss of precision introduced by the codec.
fn before_opus(row: &[&str], fixture: &Fixture) -> Vec<i16> {
    let mut out = Vec::new();
    let mut pipeline = Pipeline::new(quality(row[0]));
    let volume = row[4].parse().unwrap();
    let mut sink = |_: u64, raw: Raw<'_>| {
        let Raw::Pcm(data) = raw else {
            assert!(matches!(raw, Raw::Checkpoint));
            return Ok(());
        };
        let mut data = *data;
        audio::apply_volume(&mut data, 100, volume);
        out.extend_from_slice(&data);
        Ok(())
    };
    let mut filters = settings(row[3]);
    pipeline.replace_filters(filters).unwrap();
    let mut index = 0;
    for cmd in &row[5..] {
        let (act, arg) = cmd.split_once(':').unwrap_or((cmd, ""));
        match act {
            "take" | "drain" => {
                let end = if act == "drain" {
                    fixture.count
                } else {
                    index + arg.parse::<usize>().unwrap()
                };
                for i in index..end {
                    pipeline
                        .process(fixture.format, fixture.block(i), volume == 100, &mut sink)
                        .unwrap();
                }
                index = end;
                if act == "drain" {
                    pipeline.finish(&mut sink).unwrap();
                }
            }
            "seek" => {
                let ms = arg.parse().unwrap();
                index = ms as usize / 20;
                pipeline.seek(ms, ms);
            }
            "replace" => {
                index = 0;
                pipeline = Pipeline::new(quality(row[0]));
                pipeline.replace_filters(filters).unwrap();
            }
            "filter" => {
                filters = settings(arg);
                pipeline.filters(filters, 20, &mut sink).unwrap();
            }
            _ => (),
        }
    }
    out
}

fn energy(signal: &[i16]) -> f64 {
    signal.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / signal.len() as f64
}

fn pitch(signal: &[i16], hz: f64) -> f64 {
    // Correlation on the fundamental period, parabolic interpolation.
    let lag = (48000. / hz).round() as usize;
    let corr = |delay: usize| {
        let mut sum = 0.;
        for i in (48000..signal.len().min(48000 * 16) - 1024).step_by(4) {
            sum += f64::from(signal[i]) * f64::from(signal[i + 2 * delay]);
        }
        sum
    };
    let (best, _) = (lag - 6..=lag + 6)
        .map(|d| (d, corr(d)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    let (a, b, c) = (corr(best - 1), corr(best), corr(best + 1));
    48000. / (best as f64 + 0.5 * (a - c) / (a - 2. * b + c))
}

fn peak_step(signal: &[i16]) -> u16 {
    signal
        .iter()
        .zip(&signal[2..])
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap()
}

fn compare_audio(name: &str, ext: &str, actual: &[i16], stretched: bool) {
    let reference = samples(&fs::read(path(&format!("{name}.{ext}"))).unwrap());
    assert!(
        actual.len() >= reference.len(),
        "{name} {ext} {} < {}",
        actual.len(),
        reference.len()
    );
    if reference.is_empty() {
        assert!(actual.is_empty());
        return;
    }
    let level = 10. * (energy(actual) / energy(&reference)).log10();
    if stretched {
        let hz = match name {
            "pitch" => 528.,
            "rate" => 352.,
            "all" => 220.,
            _ => 440.,
        };
        let duration = (actual.len() as f64 / reference.len() as f64 - 1.).abs();
        let semitones = 12. * (pitch(actual, hz) / pitch(&reference, hz)).log2();
        let (step, ref_step) = (peak_step(actual), peak_step(&reference));
        println!(
            "{name}.{ext} duration {duration:.6}, pitch {semitones:.4} semitone, level {level:.3} dB, max step {step}/{ref_step}"
        );
        assert!(
            duration <= 0.001 && semitones.abs() <= 0.05 && level.abs() <= 1.,
            "{name}.{ext}"
        );
        assert!(
            f64::from(step) <= f64::from(ref_step) * 1.5,
            "click {name}.{ext}"
        );
    } else if ext == "pcm" {
        let max = actual
            .iter()
            .zip(&reference)
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap();
        println!("{name} max PCM {max}");
        assert!(max <= 2, "{name}: {max}");
    } else {
        let diff = actual
            .iter()
            .zip(&reference)
            .map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2))
            .sum::<f64>()
            / reference.len() as f64;
        if energy(&reference) == 0. {
            assert_eq!(diff, 0.);
            return;
        }
        let snr = 10. * (energy(&reference) / diff).log10();
        println!("{name} after Opus {snr:.2} dB, level {level:.3} dB");
        assert!(snr >= 24. && level.abs() <= 1., "{name}: {snr} dB");
    }
}

fn compare(row: &[&str]) {
    let name = row[0];
    let fixture = Fixture::new(row);
    let filters = settings(row[3]);
    let stretched = filters.timescale.is_some() && filters.validate().is_ok();
    let output = run(row, &fixture, false);
    let events = fs::read_to_string(path(&format!("{name}.opus.events"))).unwrap();
    let events: Vec<_> = events.lines().collect();
    let positions: Vec<u64> = fs::read_to_string(path(&format!("{name}.opus.positions")))
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    // Decision 24. The JAR does not flush the SINC and timescale tails.
    if stretched || quality(name) != Quality::Low {
        let extra = output.positions.len().checked_sub(positions.len()).unwrap();
        if !stretched {
            assert_eq!(extra, 1);
        }
        assert!(output.positions.windows(2).all(|p| p[1] == p[0] + 20));
        assert_eq!(
            output.events.last().unwrap(),
            &format!("end a FINISHED {}", output.positions.last().unwrap())
        );
        assert_eq!(
            *events.last().unwrap(),
            format!("end a FINISHED {}", positions.last().unwrap())
        );
        assert_eq!(
            output.events[..output.events.len() - 1],
            events[..events.len() - 1],
            "{name}"
        );
        println!("{name} full end +{extra} frames");
    } else {
        assert_eq!(output.positions.len(), positions.len(), "{name}");
        assert_eq!(output.events, events, "{name}");
    }
    assert_eq!(&output.positions[..positions.len()], positions, "{name}");
    if !positions.is_empty() && fixture.packets.is_empty() && row[4] != "0" {
        let pcm = before_opus(row, &fixture);
        compare_audio(name, "pcm", &pcm, stretched);
    }
    compare_audio(name, "opus", &output.decoded, stretched);
}

#[test]
#[ignore = "run by crates/player/check with the real JAR"]
fn differential() {
    for (v, m) in fs::read_to_string(path("volumes"))
        .unwrap()
        .lines()
        .enumerate()
    {
        assert_eq!(
            audio::multiplier(v as i32),
            m.parse::<i64>().unwrap(),
            "volume {v}"
        );
    }
    let cases = Mutex::new(
        include_str!("../../reference/scenarios")
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#')),
    );
    let failed = Mutex::new(Vec::new());
    // Two comparisons at most to bound the large PCM signals in memory.
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                for line in std::iter::from_fn(|| lock(&cases).next()) {
                    let row: Vec<_> = line.split_whitespace().collect();
                    if catch_unwind(|| compare(&row)).is_err() {
                        lock(&failed).push(row[0]);
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "differences: {failed:?}");
}

fn cpu_us() -> u64 {
    fs::read_to_string("/sys/fs/cgroup/cpu.stat")
        .unwrap()
        .lines()
        .find_map(|s| s.strip_prefix("usage_usec "))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
#[ignore = "measurement in release, alone in the container"]
fn cpu() {
    for line in [
        "direct opus 3000 - 100 drain",
        "recode short 6000 - 100 drain",
        "all opus 3000 all 100 drain",
    ] {
        let row: Vec<_> = line.split_whitespace().collect();
        let fixture = Fixture::new(&row);
        run(&row, &fixture, true);
        let repeat = if row[0] == "direct" { 20 } else { 3 };
        let start = cpu_us();
        for _ in 0..repeat {
            run(&row, &fixture, true);
        }
        println!(
            "Rust {} {:.2} ms CPU/min",
            row[0],
            (cpu_us() - start) as f64 / (1000. * f64::from(repeat))
        );
    }
}
