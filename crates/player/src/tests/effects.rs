use super::*;

#[test]
fn command_sequences() {
    let mut seed = 0x20af_0011_u64;
    eprintln!("seed={seed:#x}");
    let mut draw = |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let long = std::env::var_os("LVRS_STRESS").is_some();
    let start = Instant::now();
    let mut rounds = 0;
    let mut commands = 0;
    while if long {
        start.elapsed() < Duration::from_secs(60)
    } else {
        rounds < 6
    } {
        rounds += 1;
        let p = Player::new(Config {
            buffer_duration_ms: 120,
            ..Default::default()
        })
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        p.listen(move |event| lock(&log).push(event.clone()));
        transition(&p, 200);
        p.play(track("0", 90)).unwrap();
        let mut sent = 0;
        let mut pull = || {
            let ok = p.provide(&mut [0; MAX_PACKET]).is_some();
            sent += u64::from(ok);
            p.0.control(|s| {
                assert_eq!(s.sent, sent);
                for (i, f) in s.queue.iter().enumerate() {
                    assert_eq!(f.sequence, sent + i as u64 + 1);
                }
            });
        };
        for id in 1..=48 {
            commands += 1;
            let label = id.to_string();
            match draw(17) {
                0 => p.pause(true),
                1 => p.pause(false),
                2 => p.seek(draw(1700) as i64),
                3 => p.set_volume(draw(160) as i32),
                4 => p
                    .set_filters(Filters {
                        volume: (draw(2) == 1).then_some(0.7),
                        ..Default::default()
                    })
                    .unwrap(),
                5 => p.set_end_time(Some(500 + draw(1300) as i64)).unwrap(),
                6..=8 => {
                    let case = draw(5);
                    let count = if case == 0 { 4 } else { 90 };
                    p.set_next(Some(Track::new(
                        info(&label),
                        Options::default(),
                        move || {
                            if case == 1 {
                                thread::sleep(Duration::from_millis(2));
                            }
                            if case == 2 {
                                return Err(fault(OPEN, "test"));
                            }
                            Ok(Box::new(Declared {
                                packets: packets(count),
                                ms: Some(1800),
                                fail: case == 3,
                                gate: None,
                            }))
                        },
                    )))
                    .unwrap();
                }
                9 => p.set_next(None).unwrap(),
                10 | 11 => {
                    let _ = p.skip_to_next(draw(4) == 0);
                }
                12 => transition(&p, (draw(6) * 60) as u16),
                13 => p.set_pause_effect(Some(PauseEffect {
                    kind: if draw(2) == 0 {
                        PauseType::Tape
                    } else {
                        PauseType::Fade
                    },
                    duration: 1 + draw(220) as u16,
                })),
                14 => p.set_pause_effect(None),
                15 => p.play(track(&label, 90)).unwrap(),
                _ => p.stop(),
            }
            for _ in 0..=draw(5) {
                thread::sleep(Duration::from_micros(150));
                pull();
            }
        }
        // A next track started with paused=true starts paused, even after the outgoing one resumes.
        let deadline = Instant::now() + Duration::from_secs(2);
        until(|| {
            p.pause(false);
            pull();
            if Instant::now() > deadline {
                let slot = |s: &Slot| {
                    (
                        s.id,
                        s.playing.info.identifier.clone(),
                        s.eof,
                        s.failed,
                        s.produced,
                        s.pending.is_some(),
                        s.playing.position,
                    )
                };
                let s = p.0.state();
                panic!(
                    "round={rounds} old={:?} next={:?} mix={:?} ramp={:?} q={}",
                    s.current.as_ref().map(slot),
                    s.next.as_ref().map(slot),
                    s.mix().map(|m| (
                        m.offset,
                        m.old.len(),
                        m.history.len(),
                        m.cancelling,
                        m.abandoned
                    )),
                    s.effects.as_ref().map(|e| (
                        e.ramp.as_ref().map(|r| r.input.len()),
                        e.rest.len(),
                        e.skip
                    )),
                    s.queue.len()
                );
            }
            p.0.control(|s| s.current.is_none() && s.queue.is_empty())
        });
        p.0.dispatch();
        let mut current = None;
        let mut seen = std::collections::HashSet::new();
        let events = lock(&events);
        for e in events.iter() {
            match e {
                Event::Start(t) => {
                    assert!(seen.insert(&t.info.identifier));
                    assert!(current.replace(&t.info.identifier).is_none());
                }
                Event::End(t, _) => assert_eq!(current.take(), Some(&t.info.identifier)),
                Event::Exception(_, err) => {
                    assert!(!err.causes.iter().any(|e| e.contains("RuntimeException")))
                }
                _ => (),
            }
        }
        assert!(current.is_none());
        let owner = Arc::downgrade(&p.0);
        drop(p);
        until(|| owner.strong_count() == 0);
    }
    eprintln!(
        "{rounds} series, {commands} commands in {:?}",
        start.elapsed()
    );
}

fn transition(p: &Player, duration: u16) {
    p.set_transition(Some(Transition {
        duration,
        curve: Curve::EqualPower,
    }));
}

#[test]
fn markers_follow_the_visible_source_and_skip_at_end() {
    for skip in [false, true] {
        let p = Player::new(Default::default()).unwrap();
        transition(&p, 400);
        let rx = listen(&p);
        let mut a = track("a", 150);
        a.options.end_time = Some(2000);
        let b = track("b", 100);
        let (old, new) = (a.info.clone(), b.info.clone());
        p.play(a).unwrap();
        p.set_next(Some(b)).unwrap();
        p.marker(&old, Some(1660));
        until(|| p.0.state().next.as_ref().is_some_and(|s| s.produced));
        assert!(matches!(received(&rx), Event::Start(_)));
        for _ in 0..83 {
            // Reading without a clock would empty the reserve and simulate a failure of the outgoing track.
            until(|| p.status().buffered > 4);
            read(&p);
        }
        assert!(p.0.state().mix().is_some_and(|m| !m.abandoned));
        assert!(
            matches!(received(&rx),Event::Marker(t,MarkerState::Reached) if Arc::ptr_eq(&t.info,&old))
        );
        if skip {
            p.seek_for(Some(&old), 2000);
        } else {
            p.marker(&old, Some(1860));
            for _ in 0..7 {
                read(&p);
            }
        }
        assert!(matches!(received(&rx), Event::End(_, EndReason::Finished)));
        assert!(matches!(received(&rx),Event::Start(t) if Arc::ptr_eq(&t.info,&new)));
        p.marker(&new, Some(240));
        p.seek_for(Some(&old), 900);
        for _ in 0..if skip { 12 } else { 2 } {
            read(&p);
        }
        assert!(
            matches!(received(&rx),Event::Marker(t,MarkerState::Reached) if Arc::ptr_eq(&t.info,&new))
        );
    }
}

struct Declared {
    packets: Packets,
    fail: bool,
    ms: Option<u64>,
    gate: Option<(u64, Receiver<()>)>,
}

impl Reader for Declared {
    fn format(&self) -> Format {
        STEREO
    }
    fn duration(&self) -> Option<u64> {
        self.ms
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        if self.fail && self.packets.index == self.packets.count {
            return Err(fault(DECODE, "test"));
        }
        if let Some((at, gate)) = &self.gate
            && *at == self.packets.index
        {
            let _ = gate.recv_timeout(WAIT);
        }
        self.packets.next_block()
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        self.packets.seek(ms)
    }
}

fn declared(id: &str, n: u64, ms: i64, live: bool, gate: Option<(u64, Receiver<()>)>) -> Track {
    let mut meta = info(id);
    Arc::make_mut(&mut meta).length = ms;
    Arc::make_mut(&mut meta).is_stream = live;
    Track::new(meta, Options::default(), move || {
        Ok(Box::new(Declared {
            packets: packets(n),
            fail: false,
            ms: None,
            gate,
        }))
    })
}

#[test]
fn fallback_keeps_all_direct_packets() {
    for (a, b, live, seek) in [
        (0, 2000, false, 0),
        (2000, 0, false, 0),
        (2000, 2000, true, 0),
        (600, 2000, false, 0),
        (2000, 600, false, 0),
        (2000, 2000, false, 1800),
    ] {
        let p = Player::new(Default::default()).unwrap();
        transition(&p, 400);
        let mut current = declared("a", 100, a, live, None);
        current.options.position = seek;
        p.play(current).unwrap();
        p.set_next(Some(declared("b", 100, b, false, None)))
            .unwrap();
        for i in seek / 20 + 1..=100 {
            if i == 100 && p.status().track.unwrap().info.identifier == "a" {
                eof(&p);
            }
            assert_eq!(read(&p), (i as u64 * 20, vec![0xfc, 0xff, 0xfe]));
        }
        assert_eq!(read(&p), (20, vec![0xfc, 0xff, 0xfe]));
    }
}

#[test]
fn late_open_never_shortens_the_outgoing_track() {
    let p = Player::new(Default::default()).unwrap();
    transition(&p, 400);
    let (release, gate) = mpsc::sync_channel(1);
    p.play(track("a", 100)).unwrap();
    p.set_next(Some(declared("b", 100, 2000, false, Some((0, gate)))))
        .unwrap();
    for i in 1..=100 {
        if i == 100 && p.status().track.unwrap().info.identifier == "a" {
            eof(&p);
        }
        assert_eq!(read(&p), (i * 20, vec![0xfc, 0xff, 0xfe]));
        if i == 86 {
            release.send(()).unwrap();
        }
    }
    assert_eq!(read(&p).0, 20);
}

#[test]
fn early_eof_or_a_blocked_tail_does_not_stop_the_ascent() {
    for blocked in [false, true] {
        let p = Player::new(Default::default()).unwrap();
        transition(&p, 400);
        let (release, gate) = mpsc::sync_channel(1);
        struct Guard(mpsc::SyncSender<()>);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = self.0.try_send(());
            }
        }
        let (tx, dropped) = mpsc::sync_channel(1);
        let old = declared(
            "a",
            if blocked { 100 } else { 84 },
            2000,
            false,
            blocked.then_some((84, gate)),
        );
        p.play(old.with_guard((Guard(tx), Guard(release)))).unwrap();
        p.set_next(Some(track("b", 100))).unwrap();
        until(|| p.0.state().next.as_ref().is_some_and(|s| s.produced));
        for _ in 0..100 {
            read(&p);
        }
        dropped.recv_timeout(WAIT).unwrap();
        assert_eq!(p.status().track.unwrap().info.identifier, "b");
        assert_eq!(read(&p).0, 420);
    }
}

#[test]
fn stalled_incoming_uses_the_visible_track_for_stuck() {
    for (at, id) in [(4, "a"), (14, "b")] {
        let p = Player::new(Default::default()).unwrap();
        transition(&p, 400);
        let (release, gate) = mpsc::sync_channel(1);
        let events = listen(&p);
        p.play(track("a", 100)).unwrap();
        p.set_next(Some(declared("b", 100, 2000, false, Some((at, gate)))))
            .unwrap();
        until(|| p.0.state().next.as_ref().is_some_and(|s| s.produced));
        for _ in 0..80 + at {
            read(&p);
        }
        assert_eq!(p.status().track.unwrap().info.identifier, id);
        {
            let mut s = p.0.state();
            let when = s.last_frame + Duration::from_secs(12);
            assert!(s.provide(&mut [0; MAX_PACKET], when, 10000).is_none());
        }
        p.0.dispatch();
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e,Event::Stuck(t,_) if t.info.identifier==id))
        );
        release.send(()).unwrap();
        read(&p);
    }
}

struct Tone(audio::Pcm);
impl Reader for Tone {
    fn format(&self) -> Format {
        STEREO
    }
    fn duration(&self) -> Option<u64> {
        Some(10000)
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        Ok(Some(Block::I16(&self.0)))
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        Ok(ms)
    }
}

#[test]
fn shared_packet_keeps_its_level() {
    let signal = tone(600., 1.)[0].map(|x| x / 3);
    for level in [50, 150] {
        let stations = Arc::new(Stations::default());
        let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let play = |shared| {
            let p = Player::new(Config::default()).unwrap();
            p.set_volume(level);
            let mut id = info("radio");
            Arc::make_mut(&mut id).is_stream = true;
            let count = opens.clone();
            let mut t = Track::new(id, Options::default(), move || {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(Box::new(Tone(signal)))
            });
            if shared {
                t = t.share(stations.clone(), "http", &[]);
            }
            p.play(t).unwrap();
            until(|| p.status().buffered == 20);
            p
        };
        let control = play(false);
        let a = play(true);
        let b = play(true);
        assert_eq!(opens.load(std::sync::atomic::Ordering::Relaxed), 2);
        for _ in 0..60 {
            let expected = read(&control);
            assert_eq!(read(&a), expected);
            assert_eq!(read(&b), expected);
        }
    }
}

#[test]
fn prepared_pcm_keeps_its_level_and_clock() {
    let signal = tone(600., 1.)[0].map(|x| x / 3);
    let mut failures = Vec::new();
    for volume in [50, 150] {
        for (skip, fade) in [(true, 0), (true, 60), (false, 60), (false, 40)] {
            let p = Player::new(Default::default()).unwrap();
            p.set_volume(volume);
            p.play(track("old", 50)).unwrap();
            until(|| p.status().buffered == 20);
            p.set_next(Some(Track::new(
                info("new"),
                Options::default(),
                move || Ok(Box::new(Tone(signal))),
            )))
            .unwrap();
            until(|| {
                p.0.state()
                    .next
                    .as_ref()
                    .is_some_and(|s| s.first.len() == 3)
            });
            if fade != 0 {
                transition(&p, fade);
            }
            if skip {
                p.skip_to_next(false).unwrap();
                until(|| p.0.control(|s| s.next.is_none() || s.mix().is_some()));
            }

            let mut decoder = audio::decoder(2).unwrap();
            let mut times = Vec::new();
            let mut energy = Vec::new();
            while energy.len() < 9 {
                let (time, bytes) = read(&p);
                let mut pcm = [0; 1920];
                audio::decode(&mut decoder, &bytes, &mut pcm).unwrap();
                if p.0.control(|s| {
                    let slot = s.current.as_ref().unwrap();
                    assert_eq!((slot.playing.position, slot.source_position), (time, time));
                    slot.playing.info.identifier == "new"
                }) {
                    times.push(time);
                    energy.push(pcm.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>());
                }
            }
            // At 60 ms, only frames 2 and 3 are already under the name of the next track.
            // The equalPower rise and the Opus delay lower their average energy.
            let (expected, range): (&[u64], _) = match fade {
                0 => (&[0, 20, 40], 0.7..1.2),
                40 => (&[20, 40, 60], 0.4..0.8),
                _ => (&[40, 60], 0.4..0.8),
            };
            let n = expected.len();
            let ratio = energy[..n].iter().sum::<f64>() / energy[9 - n..].iter().sum::<f64>();
            if !range.contains(&ratio) || &times[..n] != expected {
                failures.push((volume, skip, fade, ratio, times[..n].to_vec()));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "(volume, skip, fade, energy, dates) = {failures:?}"
    );
}

#[test]
fn cancelling_while_tape_is_stopped_restores_only_the_old_track() {
    let p = Player::new(Default::default()).unwrap();
    transition(&p, 2000);
    p.set_pause_effect(Some(PauseEffect {
        kind: PauseType::Tape,
        duration: 300,
    }));
    p.play(track("old", 500)).unwrap();
    until(|| p.status().buffered == 20);
    let b = tone(600., 1.)[0];
    p.set_next(Some(Track::new(
        info("new"),
        Options::default(),
        move || Ok(Box::new(Tone(b))),
    )))
    .unwrap();
    p.skip_to_next(false).unwrap();
    until(|| p.0.state().mix().is_some_and(|m| m.offset > 0));
    for _ in 0..10 {
        until(|| p.status().buffered > 4);
        read(&p);
    }
    p.pause(true);
    for _ in 0..16 {
        read(&p);
    }
    p.set_next(None).unwrap();
    assert!(p.provide(&mut [0; MAX_PACKET]).is_none());
    p.pause(false);
    let mut dec = audio::decoder(2).unwrap();
    for i in 0..15 {
        let mut data = [0; 1920];
        audio::decode(&mut dec, &read(&p).1, &mut data).unwrap();
        if i > 0 {
            assert!(
                data.iter().all(|v| v.unsigned_abs() < 5),
                "audible continuation at frame {i}"
            );
        }
    }
    for i in 27..=80 {
        assert_eq!(read(&p), (i * 20, vec![0xfc, 0xff, 0xfe]));
    }
    assert_eq!(p.status().track.unwrap().info.identifier, "old");
}

#[test]
fn short_incoming_before_midpoint_preserves_the_outgoing_end() {
    for failed in [false, true] {
        short_incoming(failed, false);
    }
}

#[test]
fn eof_after_the_last_frame_needs_one_more_request() {
    short_incoming(false, true);
}

fn short_incoming(failed: bool, late_eof: bool) {
    let p = Player::new(Default::default()).unwrap();
    transition(&p, 1000);
    let events = listen(&p);
    let (release, gate) = mpsc::sync_channel(1);
    let old = if late_eof {
        declared("old", 200, 4000, false, Some((200, gate)))
    } else {
        track("old", 200)
    };
    p.play(old).unwrap();
    let next = Track::new(info("new"), Options::default(), move || {
        Ok(Box::new(Declared {
            packets: packets(4),
            ms: Some(4000),
            gate: None,
            fail: failed,
        }))
    });
    p.set_next(Some(next)).unwrap();
    until(|| p.0.state().next.as_ref().is_some_and(|n| n.produced));
    assert!(matches!(received(&events), Event::Start(_)));
    for i in 1..=200 {
        if i < 155 {
            until(|| p.status().buffered > 4);
        } else if i == 200 && !late_eof {
            eof(&p);
        }
        assert_eq!(read(&p).0, i * 20);
    }
    if late_eof {
        assert!(!p.0.state().current.as_ref().unwrap().eof);
        release.send(()).unwrap();
        eof(&p);
        assert!(events.try_recv().is_err());
        // The pacing would have asked for a frame again 20 ms later.
        expect_empty(&p);
    }
    assert!(
        matches!(received(&events),Event::End(t,EndReason::Finished) if t.info.identifier=="old")
    );
    assert!(matches!(received(&events),Event::Start(t) if t.info.identifier=="new"));
    if failed {
        assert!(matches!(received(&events), Event::Exception(..)));
    }
    expect_empty(&p);
    assert!(
        matches!(received(&events),Event::End(_,r) if r==if failed { EndReason::LoadFailed } else {EndReason::Finished})
    );
    assert!(events.try_recv().is_err());
}

#[test]
fn tape_freezes_the_mix_and_resumes_at_the_next_sample() {
    let p = Player::new(Default::default()).unwrap();
    transition(&p, 2000);
    p.set_pause_effect(Some(PauseEffect {
        kind: PauseType::Tape,
        duration: 300,
    }));
    p.play(track("old", 500)).unwrap();
    until(|| p.status().buffered == 20);
    p.set_next(Some(track("new", 500))).unwrap();
    p.skip_to_next(false).unwrap();
    until(|| p.0.state().mix().is_some_and(|m| m.offset > 0));
    for _ in 0..10 {
        until(|| p.status().buffered > 4);
        read(&p);
    }
    // The ramp prepares four frames. Below three, the mixer
    // may abandon the outgoing track if the decoder does not keep up with the test.
    p.pause(true);
    for left in (1..=16).rev() {
        until(|| p.status().buffered >= left.min(4));
        read(&p);
    }
    assert_eq!(p.status().track.unwrap().position, 370);
    expect_empty(&p);
    p.pause(false);
    for _ in 0..15 {
        until(|| p.status().buffered >= 4);
        read(&p);
    }
    assert_eq!(read(&p).0, 540);
    for _ in 0..26 {
        read(&p);
    }
    let actual = p.status().track.unwrap();
    assert_eq!(actual.info.identifier, "new");
    assert_eq!(actual.position, 1000);
}

#[test]
fn tape_consumes_a_whole_number_of_packets() {
    for duration in [1, 17, 20, 91, 300, 317, 2000] {
        let effect = PauseEffect {
            kind: PauseType::Tape,
            duration,
        };
        let frames = usize::from(duration).div_ceil(20);
        for down in 1..=frames {
            let mut cursor = worker::Cursor {
                gain: usize::from(duration) * 48,
                ..Default::default()
            };
            let mut last = 0.;
            for i in 0..2 * down + 1 {
                if i >= down && !cursor.align && cursor.gain == usize::from(duration) * 48 {
                    break;
                }
                cursor.advance(effect, i < down, |_, pos, _| {
                    assert!(pos >= last && pos - last < 2.);
                    last = pos;
                });
            }
            assert!(!cursor.align);
            assert_eq!(cursor.at % 960., 0.);
            assert!(cursor.at - last > 0. && cursor.at - last < 2.);
            if down == frames {
                assert_eq!(cursor.at, frames as f64 * 960.);
            }
        }
    }
}

#[test]
fn skip_waits_for_a_ready_successor_and_reports_failure() {
    for fail in [true, false] {
        let p = Player::new(Default::default()).unwrap();
        let rx = listen(&p);
        p.play(track("old", 10000)).unwrap();
        let (tx, open) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        p.set_next(Some(Track::new(
            info("new"),
            Options::default(),
            move || {
                tx.send(()).unwrap();
                gate.recv_timeout(WAIT).unwrap();
                if fail {
                    Err(fault(OPEN, "test"))
                } else {
                    Ok(Box::new(packets(80)))
                }
            },
        )))
        .unwrap();
        p.skip_to_next(false).unwrap();
        open.recv_timeout(WAIT).unwrap();
        assert!(matches!(received(&rx), Event::Start(_)));
        assert_eq!(read(&p).0, 20);
        assert_eq!(read(&p).0, 40);
        assert_eq!(p.status().track.unwrap().info.identifier, "old");
        release.send(()).unwrap();
        assert!(matches!(received(&rx), Event::End(_, EndReason::Replaced)));
        assert!(matches!(received(&rx),Event::Start(t) if t.info.identifier=="new"));
        if fail {
            assert!(matches!(received(&rx), Event::Exception(..)));
            expect_empty(&p);
            assert!(matches!(
                received(&rx),
                Event::End(_, EndReason::LoadFailed)
            ));
        } else {
            assert_eq!(read(&p).0, 20);
        }
    }
}

#[test]
fn controls_on_both_sides_of_the_midpoint() {
    for action in [
        "cancel", "seek", "later", "stop", "replace", "pause", "drop",
    ] {
        let p = Player::new(Default::default()).unwrap();
        transition(&p, 600);
        p.play(track("old", 5000)).unwrap();
        until(|| p.status().buffered == 20);
        p.set_next(Some(track("new", 500))).unwrap();
        p.skip_to_next(false).unwrap();
        until(|| p.0.state().mix().is_some_and(|m| m.offset > 0));
        for _ in 0..5 {
            read(&p);
        }
        assert_eq!(p.status().track.unwrap().info.identifier, "old");
        match action {
            "cancel" => {
                p.set_next(None).unwrap();
                for _ in 0..40 {
                    read(&p);
                }
                assert!(p.status().next.is_none());
                assert_eq!(p.status().track.unwrap().info.identifier, "old");
            }
            "seek" => {
                p.seek(400);
                assert_eq!(read(&p).0, 420);
                assert_eq!(p.status().next.unwrap().identifier, "new");
                assert!(p.0.state().mix().is_none());
            }
            "stop" => {
                p.stop();
                assert_eq!(p.status().buffered, 0);
                assert!(p.status().next.is_none());
            }
            "replace" => {
                p.play(track("third", 80)).unwrap();
                assert_eq!(read(&p).0, 20);
                assert_eq!(p.status().track.unwrap().info.identifier, "third");
                assert!(p.status().next.is_none());
            }
            "drop" => drop(p),
            _ => {
                if action == "pause" {
                    p.pause(true);
                    let pos = p.status().track.unwrap().position;
                    p.set_volume(70);
                    p.set_filters(Filters {
                        volume: Some(0.7),
                        ..Default::default()
                    })
                    .unwrap();
                    assert!(p.provide(&mut [0; MAX_PACKET]).is_none());
                    assert_eq!(p.status().track.unwrap().position, pos);
                    p.pause(false);
                }
                for _ in 0..13 {
                    read(&p);
                }
                assert_eq!(p.status().track.unwrap().info.identifier, "new");
                if action == "later" {
                    p.seek(400);
                    assert_eq!(read(&p).0, 420);
                    assert!(p.0.state().mix().is_none());
                } else {
                    for _ in 0..25 {
                        read(&p);
                    }
                    assert_eq!(p.status().volume, 70);
                }
            }
        }
    }
}

fn tone(hz: f64, speed: f64) -> Vec<audio::Pcm> {
    let mut pipe = Pipeline::new(Quality::Low);
    if speed != 1. {
        pipe.replace_filters(Filters {
            timescale: Some(Timescale {
                speed,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    }
    let mut result = Vec::new();
    let mut sink = |_, raw: Raw<'_>| {
        if let Raw::Pcm(p) = raw {
            result.push(*p)
        }
        Ok(())
    };
    for block in 0..50 {
        let input: audio::Pcm = std::array::from_fn(|i| {
            let time = (block * 960 + i / 2) as f64 / 48000.;
            ((time * std::f64::consts::TAU * (hz + (i % 2) as f64 * 20.)).sin() * 12000.) as i16
        });
        pipe.process(STEREO, Block::I16(&input), true, &mut sink)
            .unwrap();
    }
    pipe.finish(&mut sink).unwrap();
    result
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "CPU measurement in release"]
fn cost_per_frame() {
    fn ns() -> i64 {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        t.tv_sec * 1_000_000_000 + t.tv_nsec
    }
    let packets = |hz| {
        let mut enc = None;
        tone(hz, 1.)
            .into_iter()
            .map(|pcm| {
                let mut packet = [0; MAX_PACKET];
                let len = audio::encode(&mut enc, &Config::default(), &pcm, &mut packet).unwrap();
                packet[..len].to_vec()
            })
            .collect::<Vec<_>>()
    };
    let a = packets(440.);
    let b = packets(610.);
    let mut left = audio::decoder(2).unwrap();
    let mut right = audio::decoder(2).unwrap();
    let mut encoder = None;
    let mut packet = [0; MAX_PACKET];
    let mut old = [0; 1920];
    let mut new = [0; 1920];
    let transition = Transition {
        duration: 6000,
        curve: Curve::EqualPower,
    };
    let mut ns_frame = [0; 3];
    for i in 0..3050 {
        let start = ns();
        audio::decode(&mut left, &a[i % a.len()], &mut old).unwrap();
        audio::decode(&mut right, &b[i % b.len()], &mut new).unwrap();
        let decoded = ns();
        transition.blend(((i % 300) * 960) as isize, Some(&old), &mut new);
        let mixed = ns();
        std::hint::black_box(
            audio::encode(&mut encoder, &Config::default(), &new, &mut packet).unwrap(),
        );
        let end = ns();
        if i >= 50 {
            ns_frame[0] += decoded - start;
            ns_frame[1] += mixed - decoded;
            ns_frame[2] += end - mixed;
        }
    }
    eprintln!(
        "ns/frame, two decodes, mixing, encoding {:?}",
        ns_frame.map(|t| t / 3000)
    );
}

#[test]
fn formulas() {
    for speed in [1., 1.4] {
        let a = tone(440., speed);
        let b = tone(610., speed);
        for curve in [Curve::Linear, Curve::EqualPower, Curve::Smooth] {
            let fade = Transition {
                duration: 317,
                curve,
            };
            for (i, (left, right)) in a.iter().zip(&b).enumerate().take(16) {
                let mut out = *right;
                fade.blend((i * 960) as isize, Some(left), &mut out);
                for k in 0..1920 {
                    let t = ((i * 960 + k / 2) as f64 / (317. * 48. - 1.)).min(1.);
                    let (x, y) = match curve {
                        Curve::Linear => (1. - t, t),
                        Curve::Smooth => (
                            1. - 3. * t * t + 2. * t * t * t,
                            3. * t * t - 2. * t * t * t,
                        ),
                        Curve::EqualPower => (
                            (std::f64::consts::PI * t / 2.).cos(),
                            (std::f64::consts::PI * t / 2.).sin(),
                        ),
                    };
                    let expected =
                        (x * f64::from(left[k]) + y * f64::from(right[k])).round() as i16;
                    assert!(out[k].abs_diff(expected) <= 1, "{curve:?} {speed} {i} {k}");
                }
            }
        }
    }
    let mut peak = [i16::MAX; 1920];
    Transition {
        duration: 20,
        curve: Curve::EqualPower,
    }
    .blend(0, Some(&[i16::MAX; 1920]), &mut peak);
    assert!(peak.iter().all(|&x| x == i16::MAX));
    let mut frame = [-500; 1920];
    Transition {
        duration: 1,
        curve: Curve::Linear,
    }
    .blend(-912, Some(&[500; 1920]), &mut frame);
    assert!(frame[..1826].iter().all(|&x| x == 500));
    assert_eq!(frame[1919], -500);
}

#[test]
fn subframe_window_and_advance_in_heard_time() {
    let p = Player::new(Default::default()).unwrap();
    p.set_filters(Filters {
        timescale: Some(Timescale {
            speed: 2.,
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    transition(&p, 6000);
    assert_eq!(p.0.state().lead(), 32_000);
    p.set_filters(Filters::default()).unwrap();
    p.set_transition(None);
    let events = listen(&p);
    p.play(track("old", 100)).unwrap();
    p.set_next(Some(track("new", 100))).unwrap();
    until(|| {
        p.0.state()
            .next
            .as_ref()
            .is_some_and(|s| s.first.len() == 1)
    });
    transition(&p, 1);
    assert!(matches!(received(&events), Event::Start(_)));
    for _ in 0..99 {
        read(&p);
    }
    assert!(events.try_recv().is_err());
    read(&p);
    assert!(matches!(
        received(&events),
        Event::End(_, EndReason::Finished)
    ));
    assert!(matches!(received(&events), Event::Start(t) if t.position==20));
}

#[test]
fn midpoint_is_heard_before_promotion() {
    for capped in [false, true] {
        let p = Player::new(Default::default()).unwrap();
        transition(&p, 400);
        let rx = listen(&p);
        let mut a = track("a", if capped { 200 } else { 100 });
        if capped {
            a.options.end_time = Some(2000)
        }
        p.play(a).unwrap();
        p.set_next(Some(track("b", 120))).unwrap();
        until(|| p.0.state().next.as_ref().is_some_and(|s| s.produced));
        assert!(matches!(received(&rx), Event::Start(_)));
        for _ in 0..89 {
            read(&p);
            assert_eq!(p.status().track.unwrap().info.identifier, "a");
        }
        assert!(rx.try_recv().is_err());
        read(&p);
        assert!(matches!(received(&rx), Event::End(_, EndReason::Finished)));
        assert!(
            matches!(received(&rx),Event::Start(t) if t.position==200 && t.info.identifier=="b")
        );
        assert!(p.status().next.is_none());
        for _ in 0..12 {
            read(&p);
        }
        assert_eq!(read(&p), (460, vec![0xfc, 0xff, 0xfe]));
    }
}

#[test]
fn skip_paused_or_live_is_a_cut() {
    for paused in [false, true] {
        let p = Player::new(Default::default()).unwrap();
        transition(&p, 200);
        let rx = listen(&p);
        p.play(track("a", 1000)).unwrap();
        assert!(p.skip_to_next(false).is_err());
        p.pause(true);
        p.set_next(Some(track("b", 500))).unwrap();
        p.skip_to_next(paused).unwrap();
        assert!(matches!(received(&rx), Event::Start(_)));
        assert!(matches!(received(&rx), Event::End(_, EndReason::Replaced)));
        assert!(matches!(received(&rx),Event::Start(t) if t.info.identifier=="b"));
        assert_eq!(p.status().paused, paused);
        p.pause(false);
        assert_eq!(read(&p).0, 20);
    }
}

#[test]
fn pause_reverses_and_resumes_direct() {
    for kind in [PauseType::Tape, PauseType::Fade] {
        for duration in [1, 317, 2000] {
            let p = Player::new(Default::default()).unwrap();
            p.set_pause_effect(Some(PauseEffect { kind, duration }));
            p.play(track("a", 700)).unwrap();
            until(|| p.status().buffered == 20);
            p.pause(true);
            assert!(p.status().paused);
            let frames = (duration as usize).div_ceil(20);
            for _ in 0..=frames {
                read(&p);
            }
            let pos = p.status().track.unwrap().position;
            assert!(p.provide(&mut [0; MAX_PACKET]).is_none());
            assert_eq!(p.status().track.unwrap().position, pos);
            p.pause(false);
            for _ in 0..frames {
                read(&p);
            }
            let first = read(&p);
            assert_eq!(
                first.0,
                (2 + frames as u64 * if kind == PauseType::Tape { 1 } else { 2 }) * 20
            );
            assert_eq!(first.1, [0xfc, 0xff, 0xfe]);
            if frames > 5 {
                p.pause(true);
                for _ in 0..4 {
                    read(&p);
                }
                p.pause(false);
                for _ in 0..2 {
                    read(&p);
                }
                p.pause(true);
                read(&p);
                p.pause(false);
                for _ in 0..frames + 3 {
                    read(&p);
                }
                let a = read(&p);
                assert_eq!(read(&p).0, a.0 + 20);
            }
        }
    }
}
