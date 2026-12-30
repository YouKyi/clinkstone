//! The ring advances on demand. Neither the pacing nor the registry takes
//! the codec lock. The subscriber that asks for a level first produces it.
use super::*;
use audio::Pcm;
use std::collections::HashMap;

const HISTORY: usize = 50;
const LEAD: u64 = 10;
type Key = (String, String, Vec<u8>);

#[derive(Default)]
pub struct Stations {
    entries: Mutex<HashMap<Arc<Key>, Weak<Station>>>,
}

pub(crate) enum Input {
    Single(Box<dyn Reader>),
    Radio(Subscriber),
}

impl Input {
    pub(super) fn reader(&mut self) -> &mut dyn Reader {
        match self {
            Self::Single(reader) => reader.as_mut(),
            Self::Radio(sub) => sub,
        }
    }
}

impl Track {
    pub fn share(mut self, stations: Arc<Stations>, source: &str, data: &[u8]) -> Self {
        if !self.info.is_stream || self.options.position != 0 {
            return self;
        }
        self.shared = true;
        let key = Arc::new((
            source.to_owned(),
            self.info.identifier.clone(),
            data.to_vec(),
        ));
        let alive = Arc::new(());
        let client = Arc::downgrade(&alive);
        let guard = self.guard.replace(Box::new(alive));
        let open = self.open;
        self.open = Box::new(move |config| {
            // Keep the old station alive until the registry is unlocked.
            let mut entries = lock(&stations.entries);
            let previous = entries.get(&key).and_then(Weak::upgrade);
            let station = if let Some(station) = previous.as_ref().filter(|s| {
                let ring = lock(&s.feed.ring);
                // All paused: its reserve has aged, the first return reopens the live stream.
                ring.end.is_none() && ring.last.is_none_or(|at| at.elapsed() <= LIVE_GAP)
            }) {
                station.clone()
            } else {
                let feed = Arc::new(Feed::default());
                let producer = feed.clone();
                if thread::Builder::new()
                    .name("radio".into())
                    .spawn(move || {
                        let result = catch_unwind(AssertUnwindSafe(|| producer.run(open, config)))
                            .unwrap_or_else(|_| Err(fault(DECODE, "java.lang.RuntimeException")));
                        lock(&producer.ring).end = Some(result);
                        producer.available.notify_all();
                    })
                    .is_err()
                {
                    drop(entries);
                    return Err(fault(
                        OPEN,
                        "java.lang.IllegalStateException: Failed to start track",
                    ));
                }
                let station = Arc::new(Station {
                    stations: stations.clone(),
                    key: key.clone(),
                    feed,
                    _guard: Mutex::new(guard),
                });
                entries.insert(key, Arc::downgrade(&station));
                station
            };
            drop(entries);
            let cursor = lock(&station.feed.ring)
                .demand
                .saturating_sub(capacity(config));
            Ok(Input::Radio(Subscriber {
                station,
                client,
                cursor,
                current: None,
            }))
        });
        self
    }
}

fn capacity(config: Config) -> u64 {
    (config.buffer_duration_ms / 20).clamp(1, 20) as u64
}

struct Station {
    stations: Arc<Stations>,
    key: Arc<Key>,
    feed: Arc<Feed>,
    // The Playback guard belongs to the station, never to the first voice channel.
    _guard: Mutex<Option<Box<dyn Send>>>,
}

impl Drop for Station {
    fn drop(&mut self) {
        lock(&self.feed.ring).stopped = true;
        self.feed.request.notify_one();
        let mut entries = lock(&self.stations.entries);
        if entries
            .get(&self.key)
            .is_some_and(|s| std::ptr::eq(s.as_ptr(), self))
        {
            entries.remove(&self.key);
        }
    }
}

#[derive(Default)]
struct Feed {
    ring: Mutex<Ring>,
    request: Condvar,
    available: Condvar,
}

#[derive(Default)]
struct Ring {
    frames: VecDeque<Arc<Chunk>>,
    next: u64,
    demand: u64,
    stopped: bool,
    end: Option<Result<()>>,
    duration: Option<u64>,
    last: Option<Instant>,
}

impl Feed {
    fn run(&self, open: Open, config: Config) -> Result<()> {
        let mut input = open(config)?;
        let reader = input.reader();
        lock(&self.ring).duration = reader.duration();
        let mut scratch = Scratch::default();
        let mut pipe = Pipeline::new(config.resampling_quality);
        let codecs = Arc::new(Mutex::new(Codecs::default()));
        let mut previous = Weak::new();
        let mut publish = |_, raw: Raw<'_>| {
            let (opus, pcm) = match raw {
                Raw::Pcm(p) => (None, OnceLock::from(Ok(Arc::new(*p)))),
                Raw::Opus(p) => (Some(Box::from(p)), OnceLock::new()),
                Raw::Checkpoint => return Ok(()),
            };
            let mut ring = self.room()?;
            if ring.frames.len() == HISTORY {
                ring.frames.pop_front();
            }
            let index = ring.next;
            let frame = Arc::new(Chunk {
                index,
                opus,
                pcm,
                codecs: codecs.clone(),
                packets: Mutex::default(),
                previous: previous.clone(),
            });
            previous = Arc::downgrade(&frame);
            ring.frames.push_back(frame);
            ring.next += 1;
            ring.last = Some(Instant::now());
            drop(ring);
            self.available.notify_all();
            Ok(())
        };
        loop {
            drop(self.room()?);
            let Some(block) = scratch.read(reader)? else {
                return pipe.finish(&mut publish);
            };
            pipe.process(reader.format(), block, true, &mut publish)?;
        }
    }

    fn room(&self) -> Result<MutexGuard<'_, Ring>> {
        let mut ring = lock(&self.ring);
        while !ring.stopped && ring.next >= ring.demand + LEAD {
            ring = self
                .request
                .wait_timeout(ring, Duration::from_secs(10))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if ring.stopped {
            Err(interrupted())
        } else {
            Ok(ring)
        }
    }
}

pub(crate) struct Subscriber {
    station: Arc<Station>,
    client: Weak<()>,
    cursor: u64,
    pub(super) current: Option<Arc<Chunk>>,
}

impl Reader for Subscriber {
    fn format(&self) -> Format {
        Format {
            channels: 2,
            sample_rate: 48000,
        }
    }

    fn duration(&self) -> Option<u64> {
        lock(&self.station.feed.ring).duration
    }

    fn seek(&mut self, ms: u64) -> Result<u64> {
        // Cancellation of a fade before the switch: the next track goes back to live.
        self.cursor = lock(&self.station.feed.ring).demand;
        Ok(ms)
    }

    fn next_block(&mut self) -> Result<Option<Block<'_>>> {
        let feed = &self.station.feed;
        let mut ring = lock(&feed.ring);
        loop {
            if self.client.strong_count() == 0 {
                return Err(interrupted());
            }
            let first = ring.next - ring.frames.len() as u64;
            if self.cursor < first {
                self.cursor = ring.demand.max(first).min(ring.next);
            }
            if self.cursor >= ring.demand {
                ring.demand = self.cursor + 1;
                feed.request.notify_one();
            }
            if let Some(chunk) = ring.frames.get((self.cursor - first) as usize) {
                self.cursor += 1;
                let chunk = self.current.insert(chunk.clone());
                drop(ring);
                return Ok(Some(match &chunk.opus {
                    Some(p) => Block::Opus(p),
                    None => Block::I16(chunk.samples()?),
                }));
            }
            if let Some(end) = &ring.end {
                return end.clone().map(|_| None);
            }
            // Even when blocked upstream, the last player must release the Playback guard.
            ring = feed
                .available
                .wait_timeout(ring, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

#[derive(Default)]
struct Codecs {
    decoder: Option<opus::Decoder>,
    next: u64,
    encoders: HashMap<i32, (u64, Option<Encoder>)>,
}

// 20 ms, 1,920 i16 at most and one packet of MAX_PACKET bytes at most
// per requested level (0..=1000). No per-voice-channel entry in the ring.
pub(super) struct Chunk {
    index: u64,
    previous: Weak<Chunk>,
    opus: Option<Box<[u8]>>,
    pcm: OnceLock<Result<Arc<Pcm>>>,
    codecs: Arc<Mutex<Codecs>>,
    packets: Mutex<Vec<(i32, Box<[u8]>)>>,
}

impl Chunk {
    pub(super) fn samples(&self) -> Result<&Pcm> {
        self.pcm
            .get_or_init(|| {
                let mut codecs = lock(&self.codecs);
                // An old packet requested late does not rewind the live stream decoder.
                let mut late;
                let dec = if self.index < codecs.next {
                    late = decoder(2)?;
                    &mut late
                } else {
                    if self.index != codecs.next || codecs.decoder.is_none() {
                        codecs.decoder = Some(decoder(2)?);
                    }
                    codecs.next = self.index + 1;
                    codecs.decoder.as_mut().ok_or_else(interrupted)?
                };
                let mut pcm = [0; 1920];
                decode(dec, self.opus.as_deref().ok_or_else(interrupted)?, &mut pcm)?;
                Ok(Arc::new(pcm))
            })
            .as_ref()
            .map(Arc::as_ref)
            .map_err(Clone::clone)
    }

    pub(super) fn render(&self, level: i32, config: &Config, dst: &mut [u8]) -> Result<u16> {
        let copy = |dst: &mut [u8], packet: &[u8]| {
            dst[..packet.len()].copy_from_slice(packet);
            Ok(packet.len() as u16)
        };
        if level == 0 {
            return copy(dst, &[0xfc, 0xff, 0xfe]);
        }
        if level == 100
            && let Some(p) = &self.opus
        {
            return copy(dst, p);
        }
        let mut packets = lock(&self.packets);
        if let Some((_, p)) = packets.iter().find(|(v, _)| *v == level) {
            return copy(dst, p);
        }
        // Priming a new level with the previous block avoids the silence
        // of the Opus internal delay, including during the player ramp.
        let warm = if lock(&self.codecs)
            .encoders
            .get(&level)
            .is_none_or(|(n, _)| *n != self.index)
        {
            self.previous
                .upgrade()
                .map(|p| p.samples().copied())
                .transpose()?
        } else {
            None
        };
        let mut pcm = *self.samples()?;
        apply_volume(&mut pcm, 100, level);
        let mut codecs = lock(&self.codecs);
        codecs.encoders.retain(|_, (i, _)| *i + 2 >= self.index);
        let (next, encoder) = codecs.encoders.entry(level).or_default();
        let mut late = None;
        let encoder = if self.index < *next {
            &mut late
        } else {
            *next = self.index + 1;
            encoder
        };
        if let Some(mut data) = warm {
            *encoder = None;
            apply_volume(&mut data, 100, level);
            encode(encoder, config, &data, dst)?;
        }
        let len = encode(encoder, config, &pcm, dst)?;
        packets.push((level, Box::from(&dst[..len])));
        Ok(len as u16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{expect_empty, info, listen, packets, read, received, until};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Signal {
        n: Arc<AtomicUsize>,
        pcm: Pcm,
        stop: usize,
    }

    impl Reader for Signal {
        fn format(&self) -> Format {
            Format {
                sample_rate: 48000,
                channels: 2,
            }
        }
        fn next_block(&mut self) -> Result<Option<Block<'_>>> {
            let at = self.n.fetch_add(1, Ordering::SeqCst);
            if at == self.stop {
                return Err(fault(DECODE, "radio"));
            }
            Ok(Some(Block::I16(&self.pcm)))
        }
        fn seek(&mut self, _: u64) -> Result<u64> {
            Err(interrupted())
        }
    }

    fn live(id: &str) -> Arc<TrackInfo> {
        let mut info = info(id);
        let t = Arc::make_mut(&mut info);
        t.is_stream = true;
        t.length = i64::MAX;
        info
    }

    fn signal(stations: &Arc<Stations>, n: &Arc<AtomicUsize>, stop: usize) -> Track {
        let n = n.clone();
        Track::new(live("station"), Options::default(), move || {
            let pcm = std::array::from_fn(|i| {
                (6000. * (std::f64::consts::TAU * (i / 2) as f64 / 80.).sin()) as i16
            });
            Ok(Box::new(Signal { n, pcm, stop }))
        })
        .share(stations.clone(), "http", &[])
    }

    #[test]
    fn subscribers_release_the_source() {
        let stations = Arc::new(Stations::default());
        let reads = Arc::new(AtomicUsize::new(0));
        let player = || {
            let p = Player::new(Config::default()).unwrap();
            p.play(signal(&stations, &reads, usize::MAX)).unwrap();
            until(|| p.status().buffered == 20);
            p
        };
        let first = player();
        let other = player();
        let late = player();
        first.stop();
        late.pause(true);
        other.pause(true);
        until(|| reads.load(Ordering::SeqCst) == 30);
        other.pause(false);
        for i in 0..100 {
            assert_eq!(read(&other).0, i * 20);
        }
        let live = reads.load(Ordering::SeqCst);
        assert!(live >= 100);
        late.pause(false);
        for i in 0..45 {
            assert_eq!(read(&late).0, i * 20);
        }
        assert!(reads.load(Ordering::SeqCst) > live);
        other.stop();
        late.stop();
        until(|| lock(&stations.entries).is_empty());
    }

    #[test]
    fn stale_station_is_replaced_by_the_present() {
        let stations = Arc::new(Stations::default());
        let reads = Arc::new(AtomicUsize::new(0));
        let start = || {
            let p = Player::new(Config::default()).unwrap();
            p.play(signal(&stations, &reads, usize::MAX)).unwrap();
            until(|| p.status().buffered == 20);
            p
        };
        let paused = start();
        paused.pause(true);
        until(|| reads.load(Ordering::SeqCst) == 30);
        let old = lock(&stations.entries).values().next().unwrap().clone();
        lock(&old.upgrade().unwrap().feed.ring).last = Instant::now().checked_sub(LIVE_GAP * 2);
        let fresh = start();
        let new = lock(&stations.entries).values().next().unwrap().clone();
        assert!(!Weak::ptr_eq(&old, &new));
        // The departure of the old one does not remove the new one from the registry.
        paused.stop();
        until(|| old.strong_count() == 0);
        assert!(Weak::ptr_eq(
            &new,
            lock(&stations.entries).values().next().unwrap()
        ));
        fresh.stop();
        until(|| lock(&stations.entries).is_empty());
    }

    #[test]
    fn error_is_delivered_after_the_same_prefix() {
        let stations = Arc::new(Stations::default());
        let reads = Arc::new(AtomicUsize::new(0));
        let pair = [(); 2].map(|_| {
            let p = Player::new(Config::default()).unwrap();
            let rx = listen(&p);
            p.play(signal(&stations, &reads, 36)).unwrap();
            assert!(matches!(received(&rx), Event::Start(_)));
            until(|| p.status().buffered == 20);
            (p, rx)
        });
        for i in 0..36 {
            for (p, _) in &pair {
                assert_eq!(read(p).0, i * 20);
            }
        }
        for (p, rx) in &pair {
            assert!(matches!(received(rx), Event::Exception(_, _)));
            expect_empty(p);
            assert!(matches!(received(rx), Event::End(_, EndReason::Finished)));
            assert!(rx.try_recv().is_err());
        }
        assert_eq!(reads.load(Ordering::SeqCst), 37);
        until(|| lock(&stations.entries).is_empty());
    }

    #[test]
    fn opus_volume_primes_in_source_order() {
        let mut bytes = [0; MAX_PACKET];
        let mut encoder = None;
        let mut reference = decoder(2).unwrap();
        let mut expected = [0; 1920];
        let codecs = Arc::new(Mutex::new(Codecs::default()));
        let mut previous = Weak::new();
        let mut frames = Vec::new();
        let config = Config {
            opus_encoding_quality: 5,
            ..Config::default()
        };
        for index in 0..3 {
            let input =
                std::array::from_fn(|i| (4500. * (i as f64 / (7. + index as f64)).sin()) as i16);
            let n = encode(&mut encoder, &config, &input, &mut bytes).unwrap();
            decode(&mut reference, &bytes[..n], &mut expected).unwrap();
            let frame = Arc::new(Chunk {
                index,
                previous,
                opus: Some(Box::from(&bytes[..n])),
                pcm: OnceLock::new(),
                codecs: codecs.clone(),
                packets: Mutex::default(),
            });
            previous = Arc::downgrade(&frame);
            frames.push(frame);
        }
        frames[1].render(50, &config, &mut bytes).unwrap();
        assert!(frames[2].samples().unwrap() == &expected);
    }

    #[test]
    fn direct_and_churn() {
        let stations = Arc::new(Stations::default());
        let open = |i| {
            let p = Player::new(Config::default()).unwrap();
            let id = live(&format!("{}", i % 3));
            let t = Track::new(id, Options::default(), || Ok(Box::new(packets(100_000))));
            p.play(t.share(stations.clone(), "http", &[])).unwrap();
            assert_eq!(read(&p).1, [0xfc, 0xff, 0xfe]);
            p
        };
        let anchors = [0, 1, 2].map(open);
        {
            let entries = lock(&stations.entries);
            assert_eq!(entries.len(), 3);
            for station in entries.values() {
                let station = station.upgrade().unwrap();
                let ring = lock(&station.feed.ring);
                let frame = ring.frames.front().unwrap();
                assert!(frame.pcm.get().is_none());
                assert!(lock(&frame.codecs).encoders.is_empty());
            }
        }
        thread::scope(|scope| {
            for j in 0..8 {
                let open = &open;
                scope.spawn(move || {
                    for i in 0..125 {
                        open(i + j).stop();
                    }
                });
            }
        });
        drop(anchors);
        until(|| lock(&stations.entries).is_empty());
    }
    #[test]
    fn independent_mix_volume_and_pause() {
        let stations = Arc::new(Stations::default());
        let reads = Arc::new(AtomicUsize::new(0));
        let play = |volume, filter| {
            let p = Player::new(Config::default()).unwrap();
            p.set_volume(volume);
            p.set_filters(Filters {
                volume: filter,
                ..Default::default()
            })
            .unwrap();
            p.play(signal(&stations, &reads, usize::MAX)).unwrap();
            until(|| p.status().buffered == 20);
            p
        };
        let constant = play(100, None);
        let changing = play(50, None);
        let filtered = play(100, Some(0.5));
        let mut decoders = [(); 3].map(|_| decoder(2).unwrap());
        let mut energies = [0.; 3];
        let mut totals = [0.; 3];
        for i in 0..105 {
            if i == 30 {
                changing.set_volume(100);
                until(|| changing.0.state().queue.iter().all(|f| f.level > 50));
            }
            let mut reference = Vec::new();
            for (j, p) in [&constant, &changing, &filtered].into_iter().enumerate() {
                let (time, bytes) = read(p);
                assert_eq!(time, 20 * i);
                if j == 0 {
                    reference.clone_from(&bytes);
                }
                if j == 1 && i >= 80 {
                    assert_eq!(bytes, reference);
                }
                let mut pcm = [0; 1920];
                assert_eq!(decode(&mut decoders[j], &bytes, &mut pcm).unwrap(), 960);
                energies[j] = pcm.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>();
                assert!(energies[j] > 1e9);
            }
            // The energy of a single packet depends on the Opus prediction.
            if (10..30).contains(&i) {
                for (sum, energy) in totals.iter_mut().zip(energies) {
                    *sum += energy;
                }
            }
        }
        let expected = (0.5_f64 * 0.79).tan().powi(2);
        for energy in &totals[1..] {
            assert!((energy / totals[0] - expected).abs() < 0.02, "{totals:?}");
        }
        let events = listen(&changing);
        changing.set_pause_effect(Some(PauseEffect {
            kind: PauseType::Fade,
            duration: 100,
        }));
        // With an empty reserve, pausing or skipping is immediate: there is nothing to fade.
        let full = || until(|| changing.status().buffered == 20);
        full();
        changing.pause(true);
        for _ in 0..6 {
            read(&changing);
        }
        expect_empty(&changing);
        changing.pause(false);
        for _ in 0..16 {
            read(&changing);
        }
        changing.set_transition(Some(Transition::new(100, "linear").unwrap()));
        changing
            .set_next(Some(crate::tests::track("next", 250)))
            .unwrap();
        full();
        changing.skip_to_next(false).unwrap();
        until(|| changing.0.state().mix().is_some());
        for _ in 0..12 {
            read(&changing);
        }
        assert!(matches!(
            received(&events),
            Event::End(_, EndReason::Replaced)
        ));
        assert!(matches!(received(&events), Event::Start(_)));
        assert_eq!(read(&constant).0, 2100);
        drop((constant, filtered, changing));
        until(|| lock(&stations.entries).is_empty());
    }
}
