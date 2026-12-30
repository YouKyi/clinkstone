use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Tone {
    packet: Arc<[u8]>,
    reads: Arc<AtomicUsize>,
}

impl Reader for Tone {
    fn format(&self) -> Format {
        STEREO
    }

    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        // One packet = one frame. The player only asks for the next one
        // after queuing the previous one.
        self.reads.fetch_add(1, Ordering::Release);
        Ok(Some(Block::Opus(&self.packet)))
    }

    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        Ok(ms)
    }
}

#[test]
#[ignore = "crates/player/check cadence, in release on one then two processors"]
fn clock() {
    let players_count = std::env::var("PLAYER_COUNT").map_or(64, |v| v.parse::<usize>().unwrap());
    assert!((1..=128).contains(&players_count));
    const TICKS: usize = 750;
    const PERIOD: Duration = Duration::from_millis(20);

    let pcm = std::array::from_fn(|i| {
        let hz = if i % 2 == 0 { 450. } else { 650. };
        ((std::f64::consts::TAU * hz * (i / 2) as f64 / 48000.).sin() * 12000.) as i16
    });
    let mut buffer = [0; MAX_PACKET];
    let len = audio::encode(&mut None, &Config::default(), &pcm, &mut buffer).unwrap();
    let packet: Arc<[u8]> = Arc::from(&buffer[..len]);
    let mut players = Vec::new();
    for i in 0..players_count {
        let player = Player::new(Config::default()).unwrap();
        player.set_volume(75);
        let reads = Arc::new(AtomicUsize::new(0));
        let tone = Tone {
            packet: packet.clone(),
            reads: reads.clone(),
        };
        player
            .play(Track::new(info("tone"), Options::default(), move || {
                Ok(Box::new(tone))
            }))
            .unwrap();
        players.push((player, reads, i % 5));
    }
    until(|| players.iter().all(|(p, _, _)| p.status().buffered == 20));
    // Offset the producer wakeups across the five filling phases.
    for (p, _, offset) in &players {
        for _ in 0..*offset {
            assert_ne!(read(p).1.as_slice(), packet.as_ref());
        }
    }

    let mut longest = Duration::ZERO;
    let mut longest_retry = Duration::ZERO;
    let mut retries = 0;
    let mut missed = 0;
    let mut unconfirmed = 0;
    let mut empty = 0;
    let mut late = 0;
    CLOCK_RETRIED.set(false);
    let mut deadline = Instant::now();
    for _ in 0..TICKS {
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        deadline += PERIOD;
        for (player, reads, sent) in &mut players {
            let ready = reads.load(Ordering::Acquire) > *sent + 1;
            let start = Instant::now();
            let result = player.provide(&mut buffer);
            let elapsed = start.elapsed();
            longest = longest.max(elapsed);
            let retried = CLOCK_RETRIED.replace(false);
            if retried {
                retries += 1;
                longest_retry = longest_retry.max(elapsed);
            }
            if let Some((_, time)) = result {
                *sent += 1;
                assert_eq!(time, *sent as u64 * 20);
            } else if ready {
                missed += 1;
            } else if retried {
                unconfirmed += 1;
            } else {
                empty += 1;
            }
        }
        late += usize::from(Instant::now() > deadline);
    }
    println!(
        "{players_count} players, {} requests, {missed} misses with a frame ready, {empty} empty queues, {unconfirmed} undetermined, maximum {longest:?}, {retries} contentions (max {longest_retry:?}), {late} late rounds",
        players_count * TICKS
    );
    // Outside the timing of the pacing, reproduce a preemption even
    // when the scheduler has not interrupted any producer under lock.
    until(|| players.iter().all(|(p, _, _)| p.status().buffered >= 15));
    let mut forced = 0;
    let mut worst = Duration::ZERO;
    for (p, _, sent) in &players {
        assert_eq!(read(p).0, (*sent as u64 + 1) * 20);
        let held = p.0.state();
        let expected = held.queue.front().unwrap().time;
        let start = Instant::now();
        let result = p.provide(&mut buffer);
        worst = worst.max(start.elapsed());
        drop(held);
        match result {
            Some((_, time)) => assert_eq!(time, expected),
            None => forced += 1,
        }
    }
    println!("Lock held, {forced} misses out of {players_count}, maximum {worst:?}");
    assert_eq!((missed, unconfirmed, forced), (0, 0, 0));
}
