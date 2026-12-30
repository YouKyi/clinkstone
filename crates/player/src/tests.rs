use super::*;
use audio::{Pipeline, Raw};
use filters::*;
use media::{Block, Format};
use std::sync::mpsc::{self, Receiver};

mod cadence;
mod effects;
mod reference;

const STEREO: Format = Format {
    sample_rate: 48000,
    channels: 2,
};
const WAIT: Duration = Duration::from_secs(5);

pub(super) fn info(id: &str) -> Arc<TrackInfo> {
    Arc::new(TrackInfo {
        identifier: id.into(),
        title: id.into(),
        author: String::new(),
        length: 1000,
        is_stream: false,
        uri: None,
        artwork_url: None,
        isrc: None,
    })
}

#[track_caller]
pub(super) fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "test timed out");
        thread::sleep(Duration::from_micros(100));
    }
}

pub(super) fn listen(player: &Player) -> Receiver<Event> {
    let (tx, rx) = mpsc::sync_channel(32);
    player.listen(move |event| {
        let _ = tx.try_send(event.clone());
    });
    rx
}

#[track_caller]
pub(super) fn received(rx: &Receiver<Event>) -> Event {
    rx.recv_timeout(WAIT).unwrap()
}

pub(super) struct Packets {
    index: u64,
    count: u64,
    packet: [u8; 3],
}

impl Reader for Packets {
    fn format(&self) -> Format {
        STEREO
    }
    fn duration(&self) -> Option<u64> {
        Some(self.count * 20)
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        if self.index >= self.count {
            return Ok(None);
        }
        self.index += 1;
        Ok(Some(Block::Opus(&self.packet)))
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        self.index = ms / 20;
        Ok(self.index * 20)
    }
}

pub(super) fn packets(n: u64) -> Packets {
    Packets {
        index: 0,
        count: n,
        packet: [0xfc, 0xff, 0xfe],
    }
}

#[test]
fn full_sample_waits_for_the_last_frame() {
    let ms = std::sync::atomic::AtomicU64::default();
    let start = Instant::now();
    assert!(decode_sample(&mut packets(3), Quality::Low, Some(&ms)).unwrap());
    assert!(start.elapsed() >= Duration::from_millis(60));
    assert_eq!(ms.into_inner(), 60);
    assert!(!decode_sample(&mut packets(3), Quality::Low, None).unwrap());
    assert!(decode_sample(&mut packets(500), Quality::Low, None).unwrap());
}

pub(super) fn track(id: &str, n: u64) -> Track {
    Track::new(info(id), Options::default(), move || {
        Ok(Box::new(packets(n)))
    })
}

pub(super) fn read(player: &Player) -> (u64, Vec<u8>) {
    let mut packet = [0; MAX_PACKET];
    let mut result = None;
    until(|| {
        result = player.provide(&mut packet);
        result.is_some()
    });
    let (n, time) = result.unwrap();
    (time, packet[..n].to_vec())
}

// Like the pacing, repeat only the requests that did not get the lock.
#[track_caller]
pub(super) fn expect_empty(player: &Player) {
    let mut packet = [0; MAX_PACKET];
    let mut result = Poll::Pending;
    until(|| {
        result = player.try_provide(&mut packet);
        result.is_ready()
    });
    assert_eq!(result, Poll::Ready(None));
}

fn eof(player: &Player) {
    until(|| player.0.state().current.as_ref().is_some_and(|s| s.eof));
}

#[cfg(target_os = "linux")]
#[test]
fn decoding_priority_is_local_to_the_track() {
    fn nice() -> i32 {
        let task = std::fs::read_link("/proc/thread-self").unwrap();
        let stat = std::path::Path::new("/proc/self/task")
            .join(task.file_name().unwrap())
            .join("stat");
        // The name in parentheses may contain spaces. nice is field 19.
        let line = std::fs::read_to_string(stat).unwrap();
        let (_, fields) = line.rsplit_once(')').unwrap();
        fields.split_whitespace().nth(16).unwrap().parse().unwrap()
    }

    let player = Player::new(Config::default()).unwrap();
    let caller = nice();
    let (tx, rx) = mpsc::sync_channel(1);
    let track = Track::new(info("priority"), Options::default(), move || {
        tx.try_send(nice()).unwrap();
        Ok(Box::new(packets(30)))
    });
    player.play(track).unwrap();
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), (caller + 5).min(19));
    assert_eq!(nice(), caller);
    player.stop();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "CPU profile of the long.m4a from tools/measure, in release"]
fn aac_cpu() {
    fn cpu_ns() -> i64 {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        t.tv_sec * 1_000_000_000 + t.tv_nsec
    }

    let data = std::fs::read(std::env::var("LVRS_AAC").unwrap()).unwrap();
    let mut reader = media::open("mp4", io::Cursor::new(data)).unwrap();
    let format = reader.format();
    assert_eq!((format.sample_rate, format.channels), (44100, 2));
    let cfg = Config::default();
    let mut pipe = Pipeline::new(cfg.resampling_quality);
    let mut encoder = None;
    let (mut decode, mut encode, mut frames) = (0, 0, 0);
    let mut sink = |_, raw: Raw<'_>| {
        if let Raw::Pcm(pcm) = raw {
            let start = cpu_ns();
            audio::encode(&mut encoder, &cfg, pcm, &mut [0; MAX_PACKET])?;
            encode += cpu_ns() - start;
            frames += 1;
        }
        Ok(())
    };
    let start = cpu_ns();
    loop {
        let block_start = cpu_ns();
        let Some(block) = reader.next_block().unwrap() else {
            break;
        };
        decode += cpu_ns() - block_start;
        pipe.process(format, block, true, &mut sink).unwrap();
    }
    pipe.finish(&mut sink).unwrap();
    let pcm = cpu_ns() - start - decode - encode;
    assert!((2999..=3004).contains(&frames));
    println!("AAC frames={frames} mp4_aac_ns={decode} pcm_ns={pcm} opus_ns={encode}");
}

#[test]
#[ignore = "tools/bench plugins, PCM from LavaDSPX-Plugin 0.0.5"]
fn dsp_jar_pcm() {
    let dir = std::path::PathBuf::from(std::env::var_os("LVRS_PCM").unwrap());
    for mask in [1, 2, 4, 8, 15, 31] {
        let expected = std::fs::read(dir.join(format!("pcm-{mask}"))).unwrap();
        assert_eq!(expected.len(), 9600 * 8);
        let mut chain = Chain::new(Filters {
            dsp: Some(Dsp {
                low: (mask & 1 != 0).then_some((700, 1.1)),
                high: (mask & 2 != 0).then_some((500, 0.9)),
                echo: (mask & 4 != 0).then_some((0.03, 0.5)),
                normalization: (mask & 8 != 0).then_some((0.25, true)),
            }),
            low_pass: (mask == 31).then_some(LowPass { smoothing: 4. }),
            ..Default::default()
        })
        .unwrap();
        let mut error = [0f64; 2];
        let mut changed = false;
        for block in 0..10 {
            let mut data: [Stereo; 960] = std::array::from_fn(|i| {
                let j = block * 960 + i;
                [
                    if j == 0 { 0.8 } else { 0. },
                    ((j * 37 % 199) as f32 - 99.) / 128.,
                ]
            });
            let raw = data;
            chain.before_timescale(&mut data);
            for (i, pair) in data.iter().enumerate() {
                let j = block * 960 + i;
                for c in 0..2 {
                    let k = j * 8 + c * 4;
                    let want = f32::from_be_bytes(expected[k..k + 4].try_into().unwrap());
                    assert_eq!(
                        (want * 32768.) as i16,
                        (pair[c] * 32768.) as i16,
                        "PCM {mask} {j} {c}"
                    );
                    changed |= (want - raw[i][c]).abs() > 0.01;
                    error[c] += f64::from(want - pair[c]).powi(2);
                    if mask == 4 && c == 0 && (1..=1440).contains(&j) {
                        assert_eq!(pair[c], want);
                        assert_eq!(want, if j == 1440 { 0.4 } else { 0. });
                    }
                }
            }
        }
        let rms = error.map(|v| (v / 9600.).sqrt());
        println!("LavaDSPX {mask} RMS {rms:?}");
        assert!(changed && rms.into_iter().all(|v| v <= 0.001));
    }
}

#[test]
fn marker_lifetime_and_source_clock() {
    let player = Player::new(Default::default()).unwrap();
    let events = listen(&player);
    player
        .set_filters(Filters {
            timescale: Some(Timescale {
                speed: 2.,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    let item = track("one", 500);
    let key = item.info.clone();
    player.play(item).unwrap();
    assert!(matches!(received(&events), Event::Start(_)));
    player.marker(&key, Some(0));
    assert!(matches!(
        received(&events),
        Event::Marker(_, MarkerState::Late)
    ));
    player.marker(&key, Some(200));
    let mut time = 0;
    for _ in 0..6 {
        time = read(&player).0;
    }
    assert!(time < 200);
    assert!(matches!(received(&events),Event::Marker(p,MarkerState::Reached) if p.position>=200));
    player.marker(&key, Some(300));
    player.seek(350);
    assert!(matches!(
        received(&events),
        Event::Marker(_, MarkerState::Bypassed)
    ));
    player.marker(&key, Some(400));
    player.play(track("one", 500)).unwrap();
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Replaced)
    ));
    assert!(matches!(received(&events), Event::Start(_)));
    player.seek_for(Some(&key), 550);
    player.marker(&key, Some(0));
    assert_eq!(player.status().track.unwrap().position, 0);
    player.stop();
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Stopped)
    ));
}

#[test]
fn old_live_is_reopened_without_an_event() {
    let live = |seekable| {
        let mut i = info("direct");
        let t = Arc::make_mut(&mut i);
        t.is_stream = true;
        t.length = i64::MAX;
        let mut t = Track::new(i, Options::default(), || Ok(Box::new(packets(1000))));
        t.seekable = seekable;
        t
    };
    let aged = |p: &Player| p.0.state().last_frame -= LIVE_GAP + Duration::from_secs(1);
    let p = Player::new(Config::default()).unwrap();
    let rx = listen(&p);
    p.play(live(false)).unwrap();
    assert!(matches!(received(&rx), Event::Start(_)));
    let first = read(&p).0;
    for i in 1..10 {
        assert_eq!(read(&p).0, first + i * 20);
    }
    aged(&p);
    assert!(p.stale().is_none(), "no pause");
    assert_eq!(read(&p).0, first + 200);
    p.pause(true);
    assert!(p.stale().is_none(), "short pause");
    aged(&p);
    let old = p.stale().unwrap();
    p.reopen(&old, live(false));
    until(|| p.status().buffered == 20);
    assert!(p.status().paused && p.provide(&mut [0; MAX_PACKET]).is_none());
    p.pause(false);
    // The new live stream starts from its beginning, the listening time continues.
    assert_eq!(read(&p).0, first);
    assert_eq!(p.status().track.unwrap().position, first + 200 + first);
    assert!(rx.try_recv().is_err());
    // A title and a live stream where seeking back is possible resume where they were.
    for t in [track("title", 1000), live(true)] {
        p.play(t).unwrap();
        read(&p);
        p.pause(true);
        aged(&p);
        assert!(p.stale().is_none());
        p.pause(false);
    }
}

#[test]
fn start_before_open_and_synchronous_listeners() {
    let p = Player::new(Config::default()).unwrap();
    let rx = listen(&p);
    p.listen(|_| panic!("listener"));
    let last = listen(&p);
    let mut t = track("a", 30);
    t.options.position = 120;
    t.options.paused = true;
    t.open = Box::new(move |_| {
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::Start(Playing { position: 120, .. }))
        ));
        Ok(Input::Single(Box::new(packets(30))))
    });
    p.play(t).unwrap();
    assert!(matches!(last.try_recv(), Ok(Event::Start(_))));
    until(|| p.status().buffered == 20);
    assert_eq!(p.status().track.unwrap().duration, 600);
    assert!(p.provide(&mut [0; MAX_PACKET]).is_none());
    p.stop();
    assert!(matches!(
        last.try_recv(),
        Ok(Event::End(_, EndReason::Stopped))
    ));
    p.stop();
    assert!(last.try_recv().is_err());
}

#[test]
fn pause_seek_after_eof_and_end_marker() {
    let p = Player::new(Config::default()).unwrap();
    let events = listen(&p);
    let mut t = track("a", 10);
    t.options.paused = true;
    p.play(t).unwrap();
    eof(&p);
    p.seek(110);
    eof(&p);
    assert_eq!(p.status().buffered, 5);
    assert_eq!(p.status().track.unwrap().position, 110);
    assert_eq!(p.set_end_time(Some(0)), Err(INVALID_END));
    p.set_end_time(Some(160)).unwrap();
    p.set_end_time(None).unwrap();
    p.pause(false);
    assert!(p.provide(&mut [0; 2]).is_none());
    assert_eq!(read(&p).0, 120);
    assert_eq!(read(&p).0, 140);
    assert_eq!(read(&p).0, 160);
    assert_eq!(p.status().buffered, 0);
    assert!(matches!(received(&events), Event::Start(_)));
    assert!(matches!(
        received(&events),
        Event::End(Playing { position: 140, .. }, EndReason::Finished)
    ));
}

#[test]
fn marker_in_tail_or_after_last_frame() {
    for (at, inside) in [(60, true), (61, false)] {
        let p = Player::new(Config::default()).unwrap();
        let events = listen(&p);
        let item = track("tail", 3);
        let id = item.info.clone();
        p.play(item).unwrap();
        eof(&p);
        p.marker(&id, Some(at));
        assert!(matches!(received(&events), Event::Start(_)));
        assert_eq!(read(&p).0, 20);
        if inside {
            assert!(p.status().track.is_some());
            assert_eq!(read(&p).0, 40);
            assert_eq!(read(&p).0, 60);
            assert!(matches!(
                received(&events),
                Event::Marker(Playing { position: 60, .. }, MarkerState::Reached)
            ));
            expect_empty(&p);
        } else {
            assert!(p.status().track.is_none());
            assert_eq!(p.status().buffered, 2);
        }
        assert!(matches!(
            received(&events),
            Event::End(_, EndReason::Finished)
        ));
    }
}

#[test]
fn gapless_and_early_end_preserve_the_tail() {
    let p = Player::new(Config::default()).unwrap();
    let events = listen(&p);
    p.play(track("a", 3)).unwrap();
    p.set_next(Some(track("b", 3))).unwrap();
    until(|| {
        p.0.state()
            .next
            .as_ref()
            .is_some_and(|s| !s.first.is_empty())
    });
    eof(&p);
    assert_eq!(read(&p).0, 20);
    assert!(matches!(received(&events), Event::Start(_)));
    assert!(matches!(
        received(&events),
        Event::End(Playing { position: 60, .. }, EndReason::Finished)
    ));
    assert!(matches!(received(&events),Event::Start(t) if t.info.identifier=="b"));
    eof(&p);
    assert_eq!(
        (0..5).map(|_| read(&p).0).collect::<Vec<_>>(),
        [40, 60, 20, 40, 60]
    );
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Finished)
    ));
}

#[test]
fn transcoded_handoff_has_audio_while_the_producer_wakes() {
    let p = Player::new(Config::default()).unwrap();
    p.set_volume(70);
    p.play(track("old", 100)).unwrap();
    until(|| p.status().buffered == 20);
    p.set_end_time(Some(40)).unwrap();
    p.set_next(Some(track("next", 100))).unwrap();
    until(|| {
        p.0.state()
            .next
            .as_ref()
            .is_some_and(|s| s.first.len() == 3)
    });
    let mut state = p.0.state();
    let mut packet = [0; MAX_PACKET];
    let now = Instant::now();
    for time in [20, 40, 20, 40, 60] {
        assert_eq!(state.provide(&mut packet, now, 10000).unwrap().1, time);
    }
}

#[test]
fn skip_uses_the_entire_short_transcoded_track() {
    let p = Player::new(Config::default()).unwrap();
    p.set_volume(70);
    p.play(track("old", 100)).unwrap();
    until(|| p.status().buffered == 20);
    p.set_next(Some(track("short", 2))).unwrap();
    until(|| p.0.state().next.as_ref().is_some_and(|s| s.eof));
    p.skip_to_next(false).unwrap();
    assert_eq!(read(&p).0, 20);
    assert_eq!(read(&p).0, 40);
}

fn queued_track() -> (Track, Receiver<()>) {
    let (opened, rx) = mpsc::sync_channel(1);
    let t = Track::new(info("b"), Options::default(), move || {
        opened.send(()).unwrap();
        Ok(Box::new(packets(4)))
    });
    (t, rx)
}

#[test]
fn next_uses_the_source_clock_and_keeps_the_open_reader_after_seek() {
    struct Gate(Packets, mpsc::SyncSender<u64>, Receiver<()>);
    impl Reader for Gate {
        fn format(&self) -> Format {
            STEREO
        }
        fn duration(&self) -> Option<u64> {
            self.0.duration()
        }
        fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
            if matches!(self.0.index, 99 | 100) {
                self.1.send(self.0.index).unwrap();
                self.2.recv_timeout(WAIT).unwrap();
            }
            self.0.next_block()
        }
        fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
            self.0.seek(ms)
        }
    }

    let p = Player::new(Config {
        buffer_duration_ms: 4000,
        ..Default::default()
    })
    .unwrap();
    p.set_filters(Filters {
        timescale: Some(Timescale {
            speed: 1.3,
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let (step, at) = mpsc::sync_channel(1);
    let (resume, permit) = mpsc::sync_channel(1);
    p.play(Track::new(info("a"), Options::default(), move || {
        Ok(Box::new(Gate(packets(600), step, permit)))
    }))
    .unwrap();
    let (next, opened) = queued_track();
    p.set_next(Some(next)).unwrap();
    assert_eq!(at.recv_timeout(WAIT).unwrap(), 99);
    assert_eq!(p.status().track.unwrap().duration, 12000);
    assert!(!p.0.state().current.as_ref().unwrap().near_end);
    assert!(opened.try_recv().is_err());
    resume.send(()).unwrap();
    assert_eq!(at.recv_timeout(WAIT).unwrap(), 100);
    opened.recv_timeout(WAIT).unwrap();
    assert_eq!(p.status().track.unwrap().position, 0);
    assert!(p.status().buffered < 80);
    until(|| !p.0.state().next.as_ref().unwrap().first.is_empty());
    p.seek(0);
    resume.send(()).unwrap();
    assert_eq!(at.recv_timeout(WAIT).unwrap(), 99);
    assert!(!p.0.state().next.as_ref().unwrap().first.is_empty());
    p.stop();
    resume.send(()).unwrap();
}

#[test]
fn distant_next_stays_on_the_calling_thread_until_cancelled() {
    struct Pending(mpsc::SyncSender<thread::ThreadId>);
    impl Drop for Pending {
        fn drop(&mut self) {
            let _ = self.0.try_send(thread::current().id());
        }
    }
    let p = Player::new(Config::default()).unwrap();
    p.play(track("a", 9000)).unwrap();
    until(|| p.status().buffered == 20);
    let (tx, rx) = mpsc::sync_channel(1);
    let pending = Pending(tx);
    let next = Track::new(info("b"), Options::default(), move || {
        drop(pending);
        panic!("early opening")
    });
    p.set_next(Some(next)).unwrap();
    p.set_next(None).unwrap();
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), thread::current().id());
}

#[test]
fn seek_past_end_opens_only_the_last_pending_track() {
    let p = Player::new(Config::default()).unwrap();
    let events = listen(&p);
    let mut current = track("a", 9000);
    current.options.end_time = Some(60_000);
    p.play(current).unwrap();
    until(|| p.status().buffered == 20);
    let (first, replaced) = queued_track();
    let (last, opened) = queued_track();
    p.set_next(Some(first)).unwrap();
    p.set_next(Some(last)).unwrap();
    p.seek(60_000);
    assert_eq!(
        replaced.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    opened.recv_timeout(WAIT).unwrap();
    assert!(matches!(received(&events), Event::Start(_)));
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Finished)
    ));
    assert!(matches!(received(&events), Event::Start(t) if t.info.identifier == "b"));
    assert!(events.try_recv().is_err());
    assert_eq!(read(&p).0, 20);
}

#[test]
fn late_next_opens_immediately_and_cancelled_next_never_opens() {
    let p = Player::new(Config::default()).unwrap();
    p.play(track("a", 9000)).unwrap();
    until(|| p.status().buffered == 20);
    let (next, opened) = queued_track();
    p.set_next(Some(next)).unwrap();
    assert!(p.status().next.is_some());
    p.set_next(None).unwrap();
    assert_eq!(
        opened.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    p.seek(170000);
    until(|| p.0.state().current.as_ref().unwrap().near_end);
    let (next, opened) = queued_track();
    p.set_next(Some(next)).unwrap();
    opened.recv_timeout(WAIT).unwrap();
    assert!(!p.0.state().current.as_ref().unwrap().eof);
}

#[test]
fn end_time_opens_next_ten_seconds_before() {
    // Three minutes of source, cut at one minute then at nine seconds.
    for (end, early) in [(60000, false), (9000, true)] {
        let p = Player::new(Config::default()).unwrap();
        let mut current = track("a", 9000);
        current.options.end_time = Some(end);
        p.play(current).unwrap();
        until(|| p.status().buffered == 20);
        let (next, opened) = queued_track();
        p.set_next(Some(next)).unwrap();
        let wait = if early {
            WAIT
        } else {
            Duration::from_millis(20)
        };
        assert_eq!(opened.recv_timeout(wait).is_ok(), early);
        assert!(!p.0.state().current.as_ref().unwrap().eof);
    }
}

#[test]
fn unknown_or_overstated_duration_opens_next_at_decoder_eof() {
    for duration in [0, i64::MAX, 180000] {
        let p = Player::new(Config {
            buffer_duration_ms: 40,
            ..Default::default()
        })
        .unwrap();
        let mut metadata = info("wav");
        Arc::make_mut(&mut metadata).length = duration;
        // Three PCM frames in a real WAV reader. The third does not fit
        // in the buffer before the first two requests.
        let mut wav = b"RIFF\x24\x2d\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xbb\0\0\0\xee\x02\0\x04\0\x10\0data\0\x2d\0\0".to_vec();
        wav.resize(44 + 3 * 3840, 0);
        p.play(Track::new(metadata, Options::default(), move || {
            media::open("wav", std::io::Cursor::new(wav))
        }))
        .unwrap();
        until(|| p.status().buffered == 2);
        let (next, opened) = queued_track();
        p.set_next(Some(next)).unwrap();
        assert_eq!(
            opened.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        assert_eq!(read(&p).0, 0);
        assert_eq!(read(&p).0, 20);
        eof(&p);
        opened.recv_timeout(WAIT).unwrap();
        assert_eq!(p.status().buffered, 1);
    }
}

#[test]
fn late_play_after_end_keeps_audio_but_stop_discards_it() {
    let p = Player::new(Config::default()).unwrap();
    p.play(track("a", 4)).unwrap();
    eof(&p);
    assert_eq!(read(&p).0, 20);
    assert!(p.status().track.is_none());
    p.play(track("b", 7)).unwrap();
    eof(&p);
    assert_eq!(read(&p).0, 40);
    p.stop();
    assert_eq!(p.status().buffered, 0);
}

#[test]
fn expected_delay_is_not_a_stall() {
    let p = Player::new(Config::default()).unwrap();
    let events = listen(&p);
    let delay = Arc::new(AtomicBool::new(true));
    let (release, gate) = mpsc::sync_channel(1);
    let item = Track::new(info("a"), Options::default(), move || {
        gate.recv_timeout(WAIT).unwrap();
        Ok(Box::new(packets(4)))
    })
    .with_delay(delay.clone());
    p.play(item).unwrap();
    assert!(matches!(received(&events), Event::Start(_)));
    let start = Instant::now();
    for (seconds, expected, stuck) in [
        (11, true, false),
        (25, true, false),
        // The usual threshold applies again from the end of the expected wait.
        (34, false, false),
        (36, false, true),
    ] {
        delay.store(expected, Ordering::Relaxed);
        let mut state = p.0.state();
        let now = start + Duration::from_secs(seconds);
        state.provide(&mut [0; MAX_PACKET], now, 10000);
        assert_eq!(state.stuck, stuck, "{seconds} s");
    }
    release.send(()).unwrap();
}

#[test]
fn stalled_fallback_reports_a_second_deadline() {
    let p = Player::new(Config::default()).unwrap();
    let events = listen(&p);
    let (release, gate) = mpsc::sync_channel(1);
    let item = Track::new(info("a"), Options::default(), move || {
        gate.recv_timeout(WAIT).unwrap();
        Ok(Box::new(packets(4)))
    })
    .with_guard(())
    .fallback((), |_, _, e| Err(e));
    p.play(item).unwrap();
    assert!(matches!(received(&events), Event::Start(_)));
    let start = Instant::now();
    for seconds in [11, 19, 22] {
        let mut state = p.0.state();
        state.provide(
            &mut [0; MAX_PACKET],
            start + Duration::from_secs(seconds),
            10000,
        );
        assert_eq!(state.stuck, seconds == 22);
    }
    p.0.monitor.unpark();
    assert!(matches!(received(&events), Event::Stuck(_, 10000)));
    release.send(()).unwrap();
}

#[test]
fn fallback_restarts_once_at_the_delivered_position() {
    struct Cut(Packets, Receiver<()>);
    impl Reader for Cut {
        fn format(&self) -> Format {
            STEREO
        }
        fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
            if self.0.index < 3 {
                return self.0.next_block();
            }
            assert_ne!(
                self.1.recv_timeout(WAIT),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            Err(TrackError::new(Severity::Fault, "cut"))
        }
        fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
            self.0.seek(ms)
        }
    }
    for at in [0, 20, 60] {
        let p = Player::new(Config::default()).unwrap();
        let events = listen(&p);
        let (release, gate) = mpsc::sync_channel(1);
        let item = Track::new(info("a"), Options::default(), move || {
            if at == 0 {
                return Err(TrackError::new(Severity::Fault, "open"));
            }
            Ok(Box::new(Cut(packets(4), gate)))
        })
        .with_guard(release.clone())
        .fallback((), move |ms, failure, e| {
            assert!(matches!(
                (at, failure),
                (0, Failure::Opening) | (20, Failure::Reading) | (60, Failure::Stuck)
            ));
            assert_eq!(ms, at);
            assert_eq!(e.message, if at == 0 { "open" } else { "cut" });
            Ok(Box::new(packets(4)))
        });
        p.play(item).unwrap();
        assert!(matches!(received(&events), Event::Start(_)));
        if at > 0 {
            until(|| p.status().buffered == 3);
            for i in 1..=at / 20 {
                assert_eq!(read(&p).0, i * 20);
            }
            if at == 60 {
                drop(release);
                p.0.state().provide(
                    &mut [0; MAX_PACKET],
                    Instant::now() + Duration::from_secs(11),
                    10000,
                );
            } else {
                release.send(()).unwrap();
            }
        }
        eof(&p);
        for i in at / 20 + 1..=4 {
            assert_eq!(read(&p).0, i * 20)
        }
        assert!(matches!(
            received(&events),
            Event::End(_, EndReason::Finished)
        ));
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn outage_last_frame_exception_precedes_only_end_even_at_handoff() {
    struct Last(Packets, Receiver<()>);
    impl Reader for Last {
        fn format(&self) -> Format {
            STEREO
        }
        fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
            if self.0.index == 0 {
                return self.0.next_block();
            }
            self.1.recv_timeout(WAIT).unwrap();
            Err(TrackError::new(Severity::Fault, "last frame"))
        }
        fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
            self.0.seek(ms)
        }
    }
    for next in [false, true] {
        for consumed in [false, true] {
            let p = Player::new(Config::default()).unwrap();
            let rx = listen(&p);
            let (release, gate) = mpsc::sync_channel(1);
            p.play(Track::new(info("a"), Options::default(), move || {
                Ok(Box::new(Last(packets(1), gate)))
            }))
            .unwrap();
            assert!(matches!(received(&rx), Event::Start(_)));
            if next {
                p.set_next(Some(track("b", 1))).unwrap();
            }
            until(|| !p.0.state().queue.is_empty());
            if consumed {
                read(&p);
            }
            release.send(()).unwrap();
            assert!(matches!(received(&rx),Event::Exception(_,e) if e.message=="last frame"));
            if !consumed {
                eof(&p);
                read(&p);
            }
            if next {
                read(&p);
            }
            until(|| {
                p.provide(&mut [0; MAX_PACKET]);
                p.0.state().current.is_none()
            });
            assert!(
                matches!(received(&rx),Event::End(a,EndReason::Finished) if a.info.identifier=="a")
            );
            if next {
                assert!(matches!(received(&rx),Event::Start(b) if b.info.identifier=="b"));
                assert!(
                    matches!(received(&rx),Event::End(b,EndReason::Finished) if b.info.identifier=="b")
                );
            }
            assert!(rx.try_recv().is_err());
        }
    }
}

#[test]
fn failure_before_next_and_no_event_on_the_clock() {
    let p = Player::new(Config::default()).unwrap();
    let caller = thread::current().id();
    let (tx, rx) = mpsc::sync_channel(8);
    p.listen(move |e| tx.try_send((e.clone(), thread::current().id())).unwrap());
    p.play(Track::new(info("a"), Options::default(), || {
        panic!("decoder")
    }))
    .unwrap();
    assert!(matches!(rx.recv_timeout(WAIT).unwrap().0, Event::Start(_)));
    assert!(matches!(
        rx.recv_timeout(WAIT).unwrap().0,
        Event::Exception(
            _,
            TrackError {
                severity: Severity::Fault,
                ..
            }
        )
    ));
    p.set_next(Some(track("b", 5))).unwrap();
    until(|| {
        p.0.state()
            .next
            .as_ref()
            .is_some_and(|s| !s.first.is_empty())
    });
    assert_eq!(read(&p).0, 20);
    let (end, from) = rx.recv_timeout(WAIT).unwrap();
    assert_ne!(from, caller);
    assert!(matches!(end, Event::End(_, EndReason::LoadFailed)));
    assert!(matches!(rx.recv_timeout(WAIT).unwrap().0, Event::Start(_)));
}

#[test]
fn last_seek_wins_even_if_first_fails() {
    struct Slow(Packets, mpsc::SyncSender<u64>, Receiver<()>);
    impl Reader for Slow {
        fn format(&self) -> Format {
            STEREO
        }
        fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
            self.0.next_block()
        }
        fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
            self.1.send(ms).unwrap();
            if ms == 40 {
                self.2.recv_timeout(WAIT).unwrap();
                return Err(fault(SEEK, "java.io.EOFException"));
            }
            self.0.seek(ms)
        }
    }
    for ghost in [false, true] {
        let p = Player::new(Config {
            use_seek_ghosting: ghost,
            ..Config::default()
        })
        .unwrap();
        let (tx, rx) = mpsc::sync_channel(4);
        let (release, allow) = mpsc::sync_channel(1);
        p.play(Track::new(info("a"), Options::default(), move || {
            Ok(Box::new(Slow(packets(10), tx, allow)))
        }))
        .unwrap();
        eof(&p);
        p.seek(40);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), 40);
        p.seek(60);
        p.seek(140);
        if ghost {
            assert_eq!(read(&p).0, 20);
        } else {
            assert_eq!(p.status().buffered, 0);
        }
        assert_eq!(p.status().track.unwrap().position, 140);
        release.send(()).unwrap();
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), 140);
        eof(&p);
        assert_eq!(read(&p).0, 160);
    }
}

#[test]
fn volume_in_an_already_full_queue_and_saturation() {
    let p = Player::new(Config::default()).unwrap();
    p.play(track("a", 10)).unwrap();
    eof(&p);
    p.set_volume(-2);
    until(|| p.0.state().queue.back().is_some_and(|f| f.level == 80));
    assert_eq!(p.status().volume, 0);
    assert_eq!(p.0.state().queue.front().unwrap().level, 98);
    p.set_volume(1100);
    assert_eq!(p.status().volume, 1000);
    let mut pcm = [i16::MIN, -100, 100, i16::MAX];
    audio::apply_volume(&mut pcm, 100, 1000);
    assert_eq!(pcm, [i16::MIN, -1641, 1641, i16::MAX]);
}

#[test]
fn finite_and_neutral_filters() {
    let mut f = Filters {
        vibrato: Some(Modulation {
            depth: 0.,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!f.active());
    assert!(f.validate().is_ok());
    f.volume = Some(0.5);
    assert_eq!(f.validate(), Err("Depth <= 0"));
    f.vibrato = Some(Modulation {
        frequency: 15.,
        depth: 1.,
    });
    assert_eq!(f.validate(), Err("Frequency > max (14.0)"));
    f.rotation_hz = Some(f64::INFINITY);
    assert!(!f.is_finite());
    assert!(
        Filters {
            karaoke: Some(Karaoke::default()),
            ..Default::default()
        }
        .active()
    );
    for (v, error) in [(-0.2, "Volume < 0.0"), (5.1, "Volume > 5.0")] {
        assert_eq!(
            Filters {
                volume: Some(v),
                ..Default::default()
            }
            .validate(),
            Err(error)
        );
    }
}

#[test]
fn mono_multichannel_clipping_resample_and_padding() {
    for (channels, input, expected) in [
        (1, vec![-1., 1.5], [-32768, -32768, 32767, 32767]),
        (
            3,
            vec![0.5, -0.5, 0.2, 0.25, 1., 0.],
            [16384, -16384, 8192, 32767],
        ),
    ] {
        let mut p = Pipeline::new(Quality::Low);
        let mut pcm = Vec::new();
        let mut sink = |_: u64, raw: Raw<'_>| {
            if let Raw::Pcm(data) = raw {
                pcm.extend_from_slice(data);
            }
            Ok(())
        };
        p.process(
            Format {
                sample_rate: 48000,
                channels,
            },
            Block::F32(&input),
            true,
            &mut sink,
        )
        .unwrap();
        p.finish(&mut sink).unwrap();
        assert_eq!(&pcm[..4], expected);
        assert!(pcm[4..].iter().all(|&x| x == 0));
    }
    for q in [Quality::Low, Quality::Medium, Quality::High] {
        let mut p = Pipeline::new(q);
        let mut times = Vec::new();
        let mut sink = |t, raw: Raw<'_>| {
            assert!(matches!(raw, Raw::Pcm(_)));
            times.push(t);
            Ok(())
        };
        for _ in 0..10 {
            p.process(
                Format {
                    sample_rate: 44100,
                    channels: 1,
                },
                Block::I16(&[100; 882]),
                true,
                &mut sink,
            )
            .unwrap();
        }
        p.finish(&mut sink).unwrap();
        assert_eq!(times, (0..10).map(|n| n * 20).collect::<Vec<_>>());
    }
}

#[test]
fn opus_conditions_and_timestamps() {
    let mut p = Pipeline::new(Quality::Low);
    let packet = [0xf8, 0xff, 0xfe];
    p.seek(30, 0);
    let mut frames = Vec::new();
    let mut sink = |t, raw: Raw<'_>| {
        frames.push((t, matches!(raw, Raw::Opus(_))));
        Ok(())
    };
    for unity in [true, true, false, true] {
        p.process(STEREO, Block::Opus(&packet), unity, &mut sink)
            .unwrap();
    }
    p.process(STEREO, Block::Opus(&[]), true, &mut sink)
        .unwrap();
    p.process(STEREO, Block::Opus(&[0xf8]), true, &mut sink)
        .unwrap();
    p.process(
        Format {
            sample_rate: 44100,
            ..STEREO
        },
        Block::Opus(&packet),
        true,
        &mut sink,
    )
    .unwrap();
    assert_eq!(
        frames,
        [
            (40, true),
            (60, false),
            (80, true),
            (100, true),
            (120, false)
        ]
    );
}

#[test]
fn timescale_is_bounded_and_interruptible() {
    let p = Player::new(Config {
        buffer_duration_ms: 40,
        ..Default::default()
    })
    .unwrap();
    p.set_filters(Filters {
        timescale: Some(Timescale {
            speed: 1e-9,
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    p.play(track("a", 5)).unwrap();
    until(|| p.status().buffered == 2);
    p.seek(200);
    eof(&p);
    assert_eq!(p.status().buffered, 0);
    p.stop();
    let mut stretch = stretch::Stretch::new(Timescale {
        rate: 1000.,
        ..Default::default()
    });
    stretch.push(&[[0.1, 0.2]; 960]);
    let mut out = [[0.; 2]; 960];
    assert_eq!(stretch.pull(&mut out, true), 1);
}

#[test]
fn band_indices_and_configuration() {
    assert_eq!(Filters::bands([(14, 0.2), (14, 9.)]).unwrap()[14], 9.);
    assert!(Filters::bands([(-1, 0.)]).is_err());
    assert_eq!(
        Filters::bands([(15, 0.)]).unwrap_err(),
        "Request processing failed: java.lang.ArrayIndexOutOfBoundsException: Index 15 out of bounds for length 15"
    );
    let player = Player::new(Config {
        track_stuck_threshold_ms: -1,
        opus_encoding_quality: -1,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(player.0.config.track_stuck_threshold_ms, 0);
    assert_eq!(player.0.config.opus_encoding_quality, 0);
    for (ms, capacity) in [(0, 1), (20, 1), (50, 2), (400, 20), (i32::MAX, 3000)] {
        let p = Player::new(Config {
            buffer_duration_ms: ms,
            opus_encoding_quality: 11,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(p.0.config.opus_encoding_quality, 10);
        assert_eq!(p.0.state().capacity, capacity);
    }
}

#[test]
fn virtual_clock_cleanup_and_stuck_are_driven_by_requests() {
    let p = Player::new(Config::default()).unwrap();
    let (release, allow) = mpsc::sync_channel(1);
    let events = listen(&p);
    p.play(Track::new(info("a"), Options::default(), move || {
        allow.recv_timeout(WAIT).unwrap();
        Ok(Box::new(packets(2)))
    }))
    .unwrap();
    assert!(matches!(received(&events), Event::Start(_)));
    p.pause(true);
    let start = p.0.state().last_request;
    let mut packet = [0; MAX_PACKET];
    p.0.state()
        .provide(&mut packet, start + Duration::from_secs(50), 10000);
    p.0.maintain(start + Duration::from_secs(1800));
    assert!(events.try_recv().is_err());
    p.0.state().last_request = start - Duration::from_secs(1800);
    p.pause(false);
    p.0.maintain(Instant::now());
    assert!(events.try_recv().is_err());
    for offset in [101, 112] {
        p.0.state()
            .provide(&mut packet, start + Duration::from_secs(offset), 10000);
    }
    p.0.maintain(start + Duration::from_secs(173));
    assert!(matches!(received(&events), Event::Stuck(_, 10000)));
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Cleanup)
    ));
    let _ = release.send(());
}

#[test]
fn loading_seek_and_late_error_from_replaced_track() {
    let p = Player::new(Config::default()).unwrap();
    let (release, allow) = mpsc::sync_channel(1);
    let events = listen(&p);
    p.play(Track::new(info("a"), Options::default(), move || {
        allow.recv_timeout(WAIT).unwrap();
        Ok(Box::new(packets(8)))
    }))
    .unwrap();
    p.seek(10);
    p.seek(100);
    release.send(()).unwrap();
    eof(&p);
    assert_eq!(p.status().buffered, 3);
    p.set_next(Some(Track::new(info("b"), Options::default(), || {
        Err(fault(OPEN, "java.io.EOFException"))
    })))
    .unwrap();
    until(|| p.0.state().next.as_ref().is_some_and(|s| s.failed));
    p.play(track("c", 2)).unwrap();
    eof(&p);
    assert_eq!(read(&p).0, 20);
    assert_eq!(read(&p).0, 40);
    assert!(matches!(received(&events), Event::Start(_)));
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Replaced)
    ));
    assert!(matches!(received(&events),Event::Start(t) if t.info.identifier=="c"));
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Finished)
    ));
    assert!(events.try_recv().is_err());
}

#[test]
fn stream_ignores_seek_and_end_skipped_by_seek_finishes() {
    let p = Player::new(Config::default()).unwrap();
    let mut live = track("radio", 10);
    live.options.position = 100;
    live.seekable = false;
    p.play(live).unwrap();
    p.seek(200);
    eof(&p);
    assert_eq!(p.status().track.unwrap().position, 0);
    assert_eq!(p.status().buffered, 10);
    let events = listen(&p);
    p.play(track("a", 10)).unwrap();
    p.set_end_time(Some(80)).unwrap();
    p.seek(140);
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Replaced)
    ));
    assert!(matches!(received(&events), Event::Start(_)));
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Finished)
    ));
    assert_eq!(p.status().buffered, 0);
}

#[test]
fn vibrato_wraps_at_the_rounded_edge_and_large_blocks_do_not_repeat() {
    let mut chain = Chain::new(Filters {
        vibrato: Some(Modulation::default()),
        ..Default::default()
    })
    .unwrap();
    let mut data = [[0.; 2]; 8192];
    data[5600] = [0.5, -0.5];
    chain.before_timescale(&mut data);
    assert!(data[5601..].iter().any(|&p| p[0] != 0.));
    for _ in 0..50 {
        chain.before_timescale(&mut data);
    }
}

#[test]
fn extreme_speed_changes_can_be_cancelled_before_the_first_frame() {
    struct Early(Packets, mpsc::SyncSender<()>, Receiver<()>);
    impl Reader for Early {
        fn format(&self) -> Format {
            STEREO
        }
        fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
            if self.0.index == 1 {
                self.1.send(()).unwrap();
                self.2.recv_timeout(WAIT).unwrap();
            }
            self.0.next_block()
        }
        fn seek(&mut self, _: u64) -> Result<u64, TrackError> {
            Ok(0)
        }
    }
    let p = Player::new(Config::default()).unwrap();
    p.set_filters(Filters {
        timescale: Some(Timescale {
            speed: 1e-12,
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let (started, rx) = mpsc::sync_channel(1);
    let (release, allow) = mpsc::sync_channel(1);
    let t = Track::new(
        info("a"),
        Options {
            position: i64::MAX,
            ..Default::default()
        },
        move || Ok(Box::new(Early(packets(5), started, allow))),
    );
    p.play(t).unwrap();
    rx.recv_timeout(WAIT).unwrap();
    p.set_filters(Filters::default()).unwrap();
    release.send(()).unwrap();
    eof(&p);
    assert_eq!(p.status().buffered, 0);
}

#[test]
fn provide_never_waits_for_the_control_thread() {
    let p = Player::new(Config::default()).unwrap();
    let events = listen(&p);
    p.play(track("a", 2)).unwrap();
    eof(&p);
    {
        let _held = p.0.state();
        assert_eq!(p.provide(&mut [0; MAX_PACKET]), Some((3, 20)));
        assert!(p.provide(&mut [0; MAX_PACKET]).is_none());
    }
    assert!(matches!(received(&events), Event::Start(_)));
    assert!(matches!(
        received(&events),
        Event::End(Playing { position: 40, .. }, EndReason::Finished)
    ));
    assert_eq!(read(&p).0, 40);
}

#[test]
fn contended_head_is_served_once_and_invalidated_by_controls() {
    let p = Player::new(Config::default()).unwrap();
    p.play(track("a", 100)).unwrap();
    until(|| p.status().buffered == 20);
    let mut packet = [0; MAX_PACKET];
    {
        let _held = lock(&p.0.head);
        assert!(p.try_provide(&mut packet).is_pending());
    }
    {
        let _held = p.0.state();
        assert_eq!(p.provide(&mut [0; 2]), None);
        assert_eq!(p.provide(&mut packet), Some((3, 20)));
        assert!(p.try_provide(&mut packet).is_pending());
        // A volume change rewrites the head without confirming its departure.
        lock(&p.0.head).refresh(&_held);
        assert_eq!(p.provide(&mut packet), None);
    }
    let status = p.status();
    assert_eq!(status.track.unwrap().position, 20);
    assert_eq!(p.0.state().sent, 1);
    {
        let _held = p.0.state();
        assert_eq!(p.provide(&mut packet), Some((3, 40)));
    }
    p.pause(true);
    {
        let _held = p.0.state();
        assert!(p.provide(&mut packet).is_none());
    }
    p.pause(false);
    {
        let _held = p.0.state();
        assert_eq!(p.provide(&mut packet), Some((3, 60)));
    }
    p.set_end_time(Some(100)).unwrap();
    {
        let _held = p.0.state();
        assert_eq!(p.provide(&mut packet), Some((3, 80)));
    }
    assert_eq!(read(&p).0, 100);
    assert!(p.status().track.is_none());
    expect_empty(&p);
}

#[test]
fn direct_rejects_long_or_bad_packets_and_rechecks_neutral_filters() {
    let mut p = Pipeline::new(Quality::Low);
    let mut frames = Vec::new();
    let mut sink = |t, raw: Raw<'_>| {
        frames.push((t, matches!(raw, Raw::Opus(_))));
        Ok(())
    };
    let packet = [0xfc, 0xff, 0xfe];
    p.process(STEREO, Block::Opus(&[0xff, 63]), true, &mut sink)
        .unwrap();
    p.process(STEREO, Block::Opus(&packet), true, &mut sink)
        .unwrap();
    p.filters(
        Filters {
            karaoke: Some(Karaoke::default()),
            ..Default::default()
        },
        20,
        &mut sink,
    )
    .unwrap();
    p.process(STEREO, Block::Opus(&packet), true, &mut sink)
        .unwrap();
    p.filters(
        Filters {
            volume: Some(1.),
            ..Default::default()
        },
        20,
        &mut sink,
    )
    .unwrap();
    p.process(STEREO, Block::Opus(&packet), true, &mut sink)
        .unwrap();
    p.process(
        Format {
            channels: 1,
            ..STEREO
        },
        Block::Opus(&packet),
        true,
        &mut sink,
    )
    .unwrap();
    assert_eq!(frames, [(20, true), (40, false), (60, true), (80, false)]);
    let mut large = [0; 2000];
    large[0] = 0xfc;
    let mut direct = false;
    let result = p.process(STEREO, Block::Opus(&large), true, &mut |_, raw| {
        direct = matches!(raw, Raw::Opus(_));
        Ok(())
    });
    assert!(!direct);
    if let Err(e) = result {
        assert_eq!(e.message, DECODE);
    }
}

#[test]
fn configured_opus_bitrate() {
    for rate in [16_000, 64_000, 96_000, 128_000, 192_000, 256_000] {
        let mut encoder = None;
        let cfg = Config {
            opus_bitrate: Some(rate),
            ..Default::default()
        };
        audio::encode(&mut encoder, &cfg, &[1; 1920], &mut [0; MAX_PACKET]).unwrap();
        assert_eq!(
            encoder.unwrap().get_bitrate().unwrap(),
            opus::Bitrate::Bits(rate)
        );
    }
}

#[test]
fn opus_audio_defaults_and_errors() {
    for quality in [0, 10] {
        let mut encoder = None;
        let mut bytes = [0; MAX_PACKET];
        let n = audio::encode(
            &mut encoder,
            &Config {
                opus_encoding_quality: quality,
                ..Config::default()
            },
            &[1; 1920],
            &mut bytes,
        )
        .unwrap();
        assert_eq!(
            opus::packet::get_nb_samples(&bytes[..n], 48000).unwrap(),
            960
        );
        let mut enc = encoder.unwrap();
        assert_eq!(enc.get_complexity().unwrap(), quality);
        assert_eq!(enc.get_application().unwrap(), opus::Application::Audio);
        assert!(enc.get_vbr().unwrap());
        assert!(!enc.get_inband_fec().unwrap());
        assert!(!enc.get_dtx().unwrap());
        assert_eq!(enc.get_bitrate().unwrap(), opus::Bitrate::Bits(99000));
    }
    let failure = audio::encode(&mut None, &Config::default(), &[0; 1920], &mut []).unwrap_err();
    assert!(
        failure.causes[0]
            .starts_with("java.lang.IllegalStateException: Encoding failed with error ")
    );
    assert_eq!(
        audio::decoder(3).err().unwrap().causes[0],
        "java.lang.IllegalStateException: Failed to create a decoder instance with sample rate 48000 and channel count 3"
    );
}

#[test]
fn thousand_empty_errors_are_delivered_before_the_end() {
    let p = Player::new(Config::default()).unwrap();
    let events = listen(&p);
    for _ in 0..1000 {
        p.play(Track::new(info("a"), Options::default(), || {
            Err(TrackError::new(Severity::Suspicious, "Already formatted"))
        }))
        .unwrap();
        let limit = Instant::now() + WAIT;
        while p.status().track.is_some() {
            assert!(p.provide(&mut [0; MAX_PACKET]).is_none());
            assert!(Instant::now() < limit);
            thread::yield_now();
        }
        assert!(matches!(received(&events), Event::Start(_)));
        assert!(
            matches!(received(&events),Event::Exception(_,e) if e.severity==Severity::Suspicious && e.causes[0]=="com.sedmelluq.discord.lavaplayer.tools.FriendlyException: Already formatted")
        );
        assert!(matches!(
            received(&events),
            Event::End(_, EndReason::LoadFailed)
        ));
    }
}

#[test]
fn guard_follows_the_slot_until_its_end() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Guard(Arc<AtomicUsize>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let current = Arc::new(AtomicUsize::new(0));
    let next = Arc::new(AtomicUsize::new(0));
    let p = Player::new(Config::default()).unwrap();
    let a = || track("a", 3).with_guard(Guard(current.clone()));
    let b = || track("b", 3).with_guard(Guard(next.clone()));
    let counts = || (current.load(Ordering::SeqCst), next.load(Ordering::SeqCst));

    p.play(a()).unwrap();
    p.set_next(Some(b())).unwrap();
    eof(&p);
    p.pause(true);
    assert_eq!(counts(), (0, 0));
    p.set_next(None).unwrap();
    assert_eq!(counts(), (0, 1));
    p.set_next(Some(b())).unwrap();
    p.set_next(Some(b())).unwrap();
    assert_eq!(counts(), (0, 2));
    p.pause(false);
    read(&p);
    assert_eq!(p.status().track.unwrap().info.identifier, "b");
    assert_eq!(counts(), (1, 2));
    p.stop();
    p.stop();
    assert_eq!(counts(), (1, 3));
    p.play(a()).unwrap();
    p.set_next(Some(b())).unwrap();
    p.play(a()).unwrap();
    assert_eq!(counts(), (2, 4));
    p.set_next(Some(b())).unwrap();
    drop(p);
    assert_eq!(counts(), (3, 5));
}

#[test]
fn continuous_format_changes() {
    let cd = Format {
        sample_rate: 44100,
        ..STEREO
    };
    let direct = (STEREO, Block::Opus(&[0xfc, 0xff, 0xfe]));
    let pcm = (STEREO, Block::I16(&[100; 1920]));
    let resampled = (cd, Block::F32(&[0.1; 1764]));
    // COD-024 announces the end of a direct packet and the start of a PCM frame.
    // The intervals they represent must follow each other exactly.
    for (before, after) in [
        (direct, resampled),
        (direct, pcm),
        (pcm, direct),
        (resampled, pcm),
    ] {
        for target in [0, 100] {
            let mut pipe = Pipeline::new(Quality::Low);
            pipe.seek(target, 0);
            let mut frames = vec![];
            let mut sink = |time: u64, raw: Raw<'_>| {
                frames.push((
                    time,
                    if matches!(raw, Raw::Opus(_)) {
                        time - 20
                    } else {
                        time
                    },
                ));
                Ok(())
            };
            for (count, (format, block)) in [(3, before), (8, after)] {
                for _ in 0..count {
                    pipe.process(format, block, true, &mut sink).unwrap();
                }
            }
            pipe.finish(&mut sink).unwrap();
            assert!(frames.windows(2).all(|w| w[0].0 <= w[1].0));
            assert_eq!(
                frames.iter().map(|&(_, start)| start).collect::<Vec<_>>(),
                (target..220).step_by(20).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn timescale_keeps_the_output_clock_between_formats() {
    let mut pipe = Pipeline::new(Quality::Low);
    pipe.replace_filters(Filters {
        timescale: Some(Timescale {
            speed: 2.,
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let mut frames = Vec::new();
    let mut sink = |time, raw: Raw<'_>| {
        if matches!(raw, Raw::Pcm(_)) {
            frames.push(time)
        }
        Ok(())
    };
    for _ in 0..100 {
        pipe.process(STEREO, Block::Opus(&[0xfc, 0xff, 0xfe]), true, &mut sink)
            .unwrap();
    }
    for _ in 0..100 {
        pipe.process(
            Format {
                sample_rate: 44100,
                ..STEREO
            },
            Block::F32(&[0.1; 1764]),
            true,
            &mut sink,
        )
        .unwrap();
    }
    pipe.finish(&mut sink).unwrap();
    assert!(
        (95..=105).contains(&frames.len()),
        "{} frames",
        frames.len()
    );
    assert!(frames.windows(2).all(|w| w[1] == w[0] + 20));
}
