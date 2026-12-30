use super::*;
use audio::{Pipeline, Raw, Result, apply_volume, decode, decoder, encode};
use media::{Block, Format};
use opus::Encoder;
use std::sync::atomic::{AtomicU64, Ordering};
mod radio;
mod render;
pub(crate) use radio::Input;
pub use radio::Stations;
#[cfg(test)]
pub(super) use render::Cursor;
pub(super) use render::{Ramp, Sample};

#[derive(Clone)]
pub(super) struct Frame {
    pub id: u64,
    pub time: u64,
    pub source_time: u64,
    pub sequence: u64,
    pub level: i32,
    pcm: bool,
    shared: Option<Arc<radio::Chunk>>,
    packet: [u8; MAX_PACKET],
    len: u16,
}

const _: () = assert!(MAX_PACKET <= u16::MAX as usize);

impl Frame {
    fn bytes(&self) -> &[u8] {
        &self.packet[..usize::from(self.len)]
    }

    pub fn write(&self, packet: &mut [u8]) -> Option<(usize, u64)> {
        let bytes = if self.level == 0 {
            &[0xfc, 0xff, 0xfe]
        } else {
            self.bytes()
        };
        packet.get_mut(..bytes.len())?.copy_from_slice(bytes);
        Some((bytes.len(), self.time))
    }
}

pub(super) fn launch(player: &Arc<Shared>, id: u64, open: Open) {
    let owner = player.clone();
    let result = thread::Builder::new()
        .name("player-track".into())
        .spawn(move || {
            // On Linux, nice is per thread. A rejection must not prevent playback.
            #[cfg(target_os = "linux")]
            if let Ok(nice) = rustix::process::getpriority_process(None) {
                let _ = rustix::process::setpriority_process(None, (nice + 5).min(19));
            }
            let mut worker = Worker {
                player: &owner,
                id,
                seek: 0,
                volume_version: 0,
                encoder: None,
                decoder: None,
                phase: OPEN,
            };
            let result = catch_unwind(AssertUnwindSafe(|| worker.play(open)));
            let error = match result {
                Ok(Ok(())) => return,
                Ok(Err(error)) => error,
                Err(_) => fault(worker.phase, "java.lang.RuntimeException"),
            };
            fail(&owner, id, error);
            // A late error leaves sound to play, still adjustable.
            let pending = {
                let s = owner.state();
                s.queue.iter().any(|frame| frame.id == id)
                    || s.current.as_ref().is_some_and(|a| a.id == id)
                        && s.effects
                            .as_ref()
                            .is_some_and(|e| e.ramp.is_some() || !e.rest.is_empty())
            };
            if pending {
                let _ = worker.ready();
            }
        });
    if result.is_err() {
        fail(
            player,
            id,
            fault(
                OPEN,
                "java.lang.IllegalStateException: Failed to start track",
            ),
        );
    }
}

fn fail(player: &Shared, id: u64, mut error: TrackError) {
    if error.causes.is_empty() {
        error.causes.push(format!(
            "com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {}",
            error.message
        ));
    }
    player.control(|s| {
        if s.mix()
            .is_some_and(|m| m.outgoing == id && (m.abandoned || m.finished()))
        {
            return;
        }
        let current = s.current.as_ref().is_some_and(|slot| slot.id == id);
        let Some(slot) = s.slot_mut(id) else { return };
        slot.eof = true;
        slot.failed = true;
        let clear = slot.ghost;
        slot.ghost = false;
        if current {
            let playing = slot.playing.clone();
            if slot.external {
                s.events.push_back(Event::Exception(playing, error));
                s.end(EndReason::LoadFailed, false);
                return;
            }
            if clear {
                s.queue.clear();
            }
            s.events.push_back(Event::Exception(playing, error));
        } else {
            slot.error = Some(error);
            s.incoming_ended(id);
            if let Some(paused) = s.effects.as_ref().and_then(|e| e.skip)
                && s.next.as_ref().is_some_and(|n| n.id == id)
            {
                s.cut(paused);
            }
        }
    });
    player.monitor.unpark();
    player.wake.notify_all();
    player.dispatch();
}

// Media clock before resampling and timescale. Keeping the remainder
// avoids losing a fraction of a millisecond on each packet.
#[derive(Default)]
struct SourceTime {
    ms: u64,
    rate: u32,
    remainder: u64,
}

impl SourceTime {
    fn advance(&mut self, format: Format, block: Block<'_>) {
        let channels = usize::from(format.channels);
        if channels == 0 {
            return;
        }
        let (samples, rate) = match block {
            Block::Opus(p) => {
                if p.is_empty() {
                    return;
                }
                let Ok(n @ 1..=5760) = opus::packet::get_nb_samples(p, 48000) else {
                    return;
                };
                (n, 48000)
            }
            Block::I16(p) => (p.len() / channels, format.sample_rate),
            Block::F32(p) => (p.len() / channels, format.sample_rate),
        };
        if rate == 0 {
            return;
        }
        if self.rate != rate {
            self.rate = rate;
            self.remainder = 0;
        }
        let value = samples as u64 * 1000 + self.remainder;
        self.ms = self.ms.saturating_add(value / u64::from(rate));
        self.remainder = value % u64::from(rate);
    }
}

// The block borrows the Reader exclusively. Copying it into a
// reused space allows re-reading format() after next_block(), even
// on the first block of a new link.
#[derive(Default)]
struct Scratch {
    opus: Vec<u8>,
    i16: Vec<i16>,
    f32: Vec<f32>,
}

impl Scratch {
    fn read<'a>(&'a mut self, reader: &mut dyn Reader) -> Result<Option<Block<'a>>> {
        let Some(block) = reader.next_block()? else {
            return Ok(None);
        };
        let out = match block {
            Block::Opus(data) if data.len() <= 65536 => {
                self.opus.clear();
                self.opus.extend_from_slice(data);
                Block::Opus(&self.opus)
            }
            Block::I16(data) if data.len() <= 1 << 20 => {
                self.i16.clear();
                self.i16.extend_from_slice(data);
                Block::I16(&self.i16)
            }
            Block::F32(data) if data.len() <= 1 << 20 => {
                self.f32.clear();
                self.f32.extend_from_slice(data);
                Block::F32(&self.f32)
            }
            _ => {
                return Err(fault(
                    DECODE,
                    "java.lang.IllegalArgumentException: Frame is too big for buffer.",
                ));
            }
        };
        Ok(Some(out))
    }
}

pub const FULL_LIMIT_MS: u64 = 15 * 60 * 1000;

/// Ten seconds without pacing, or until the end in real time with a counter in ms.
pub fn decode_sample(
    reader: &mut dyn Reader,
    quality: Quality,
    full: Option<&AtomicU64>,
) -> Result<bool> {
    let mut scratch = Scratch::default();
    let mut pipe = Pipeline::new(quality);
    let mut ms = 0;
    let mut tick = Instant::now();
    let limit = if full.is_some() {
        FULL_LIMIT_MS
    } else {
        10_000
    };
    for _ in 0..limit * 5 {
        let mut sink = |_: u64, raw: Raw<'_>| {
            if matches!(raw, Raw::Pcm(_)) {
                if ms == FULL_LIMIT_MS {
                    return Err(fault(DECODE, "Track exceeds check duration limit"));
                }
                ms += 20;
                if let Some(progress) = full {
                    tick += Duration::from_millis(20);
                    // After an outage, do not drain the reserve at accelerated speed.
                    let now = Instant::now();
                    if tick < now {
                        tick = now;
                    } else {
                        thread::sleep(tick - now);
                    }
                    progress.store(ms, Ordering::Relaxed);
                }
            }
            Ok(())
        };
        let Some(block) = scratch.read(reader)? else {
            if full.is_some() {
                pipe.finish(&mut sink)?;
            }
            return Ok(full.is_some());
        };
        pipe.process(reader.format(), block, false, &mut sink)?;
        if full.is_none() && ms >= 10_000 {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Worker<'a> {
    player: &'a Shared,
    id: u64,
    seek: u64,
    volume_version: u64,
    encoder: Option<Encoder>,
    decoder: Option<opus::Decoder>,
    phase: &'static str,
}

impl Worker<'_> {
    fn play(&mut self, open: Open) -> Result<()> {
        let Err(error) = self.run(open) else {
            return Ok(());
        };
        // Commit the last frame already returned before discarding the native reserve.
        let retry = self.player.control(|s| {
            let current = s.current.as_ref().is_some_and(|t| t.id == self.id);
            let slot = if current {
                s.current.as_mut()?
            } else {
                s.next.as_mut().filter(|t| t.id == self.id)?
            };
            let fallback = slot.fallback.take()?;
            let failure = if slot._guard.is_none() {
                Failure::Stuck
            } else if slot.opened {
                Failure::Reading
            } else {
                Failure::Opening
            };
            slot._guard = Some(fallback.guard);
            let position = slot.playing.position;
            slot.external = true;
            slot.opened = false;
            slot.produced = false;
            slot.ghost = false;
            slot.first.clear();
            slot.seek = u64::from(position != 0);
            if current {
                s.reset_effects();
                s.queue.clear();
                s.last_frame = Instant::now();
                s.stuck = false;
            }
            Some((fallback.open, position, failure))
        });
        let Some((fallback, position, failure)) = retry else {
            return Err(error);
        };
        self.seek = 0;
        self.encoder = None;
        self.decoder = None;
        self.phase = OPEN;
        self.run(Box::new(move |_| {
            fallback(position, failure, error).map(Input::Single)
        }))
    }

    fn run(&mut self, open: Open) -> Result<()> {
        {
            let mut s = self.player.state();
            if s.slot(self.id).is_none() {
                return Ok(());
            }
            // A backward seek can precede the first tick of the new thread.
            if !s.open_next()
                && let Some(next) = s.next.as_mut().filter(|slot| slot.id == self.id)
            {
                next.pending = Some(open);
                return Ok(());
            }
        }
        let mut input = open(self.player.config)?;
        let reader = input.reader();
        let mut scratch = Scratch::default();
        let mut source = SourceTime::default();
        let mut pipe = Pipeline::new(self.player.config.resampling_quality);
        let duration = reader.duration();
        let (initial, revision, wake) = {
            let mut s = self.player.state();
            let lead = s.lead();
            let Some(slot) = s.slot_mut(self.id) else {
                return Ok(());
            };
            slot.opened = true;
            if let Some(duration) = duration.filter(|&v| v > 0) {
                slot.playing.duration = duration.min(i64::MAX as u64) as i64;
            }
            let wake = slot.advance_source(0, lead);
            (s.filters, s.filter_version, wake)
        };
        if wake {
            self.player.monitor.unpark();
        }
        pipe.replace_filters(initial)?;
        let mut version = revision;
        // The output clock advances by 20 ms, the source by 20 × speed × rate.
        let mut clock = (0_u64, 0_f64, 1_f64);
        loop {
            let Some((seek, target)) = self.ready()? else {
                return Ok(());
            };
            if self.seek != seek {
                self.phase = SEEK;
                self.seek = seek;
                let provided = input.reader().seek(target);
                if !self.valid() {
                    continue;
                }
                source = SourceTime {
                    ms: provided?,
                    ..Default::default()
                };
                pipe.seek(target, source.ms);
                clock = (target, target as f64, 1.);
                self.decoder = None;
                let mut s = self.player.state();
                let lead = s.lead();
                if let Some(slot) = s.slot_mut(self.id).filter(|s| s.seek == self.seek)
                    && slot.advance_source(source.ms, lead)
                {
                    drop(s);
                    self.player.monitor.unpark();
                }
            }
            self.phase = DECODE;
            let reader = input.reader();
            let block = match scratch.read(reader) {
                Err(_) if !self.valid() => continue,
                result => result?,
            };
            let format = reader.format();
            if let Some(block) = block {
                source.advance(format, block);
            }
            let (filters, revision, unity, free_frames, wake) = {
                let mut s = self.player.state();
                let lead = s.lead();
                let Some(slot) = s.slot_mut(self.id).filter(|slot| slot.seek == self.seek) else {
                    continue;
                };
                let wake = slot.advance_source(source.ms, lead);
                (
                    s.filters,
                    s.filter_version,
                    s.volume == 100 && s.level(s.sent + s.queue.len() as u64 + 1) == 100,
                    s.capacity.saturating_sub(s.queue.len()),
                    wake,
                )
            };
            if wake {
                self.player.monitor.unpark();
            }
            let current = match &input {
                Input::Radio(sub) => sub.current.as_ref(),
                _ => None,
            };
            let block = match (current, block) {
                (Some(chunk), Some(Block::Opus(_))) if filters.active() => {
                    Some(Block::I16(chunk.samples()?))
                }
                _ => block,
            };
            // The flush of an old filter does not correspond to the block just read.
            let shared =
                current.filter(|_| version == revision && !filters.active() && pipe.aligned());
            let mut refresh = false;
            let mut sink = |time: u64, raw: Raw<'_>| {
                if matches!(raw, Raw::Checkpoint) {
                    refresh = self.player.state().filter_version != revision;
                    if refresh || !self.valid() {
                        return Err(interrupted());
                    }
                    return Ok(());
                }
                clock.1 += time.saturating_sub(clock.0) as f64 * clock.2;
                clock.0 = time;
                clock.2 = filters.timescale.map_or(1., |t| t.speed * t.rate);
                self.submit(time, (clock.1 as u64).min(i64::MAX as u64), raw, shared)
            };
            let result = (|| {
                if version != revision {
                    pipe.filters(filters, free_frames, &mut sink)?;
                    version = revision;
                }
                if let Some(block) = block {
                    pipe.process(format, block, unity || shared.is_some(), &mut sink)
                } else {
                    pipe.finish(&mut sink)
                }
            })();
            if result.is_err() && !self.valid() {
                continue;
            }
            if refresh {
                // Do not flush years of sound with an old tiny tempo.
                let (filters, revision) = {
                    let s = self.player.state();
                    (s.filters, s.filter_version)
                };
                pipe.replace_filters(filters)?;
                version = revision;
                continue;
            }
            result?;
            if block.is_none() {
                let wake = self.player.control(|s| {
                    if let Some(slot) = s.slot_mut(self.id).filter(|slot| slot.seek == self.seek) {
                        slot.eof = true;
                        if slot.ghost {
                            slot.ghost = false;
                            s.queue.clear();
                        }
                    } else {
                        return false;
                    }
                    s.incoming_ended(self.id);
                    if let Some(paused) = s.effects.as_ref().and_then(|e| e.skip)
                        && s.next
                            .as_ref()
                            .is_some_and(|n| n.id == self.id && !n.produced)
                    {
                        s.cut(paused);
                    }
                    true
                });
                self.player.notify(wake, false);
            }
        }
    }

    fn valid(&self) -> bool {
        self.player
            .state()
            .slot(self.id)
            .is_some_and(|s| s.seek == self.seek)
    }

    // No lock spans a read, a conversion or an Opus call.
    fn ready(&mut self) -> Result<Option<(u64, u64)>> {
        let mut s = self.player.state();
        loop {
            if let Some(slot) = s.slot(self.id)
                && slot.seek != self.seek
            {
                return Ok(Some((slot.seek, slot.playing.position)));
            }
            if s.effects.is_some() && s.slot(self.id).is_some() {
                if s.mix()
                    .is_some_and(|m| m.incoming == self.id && !m.cancelling)
                    && s.output_room()
                    && let Some(slot) = s.slot_mut(self.id)
                    && !slot.first.is_empty()
                {
                    let f = slot.first.remove(0);
                    if slot.first.is_empty() {
                        slot.first = Vec::new();
                    }
                    drop(s);
                    self.mix_frame(Sample::packet(f))?;
                    s = self.player.state();
                    continue;
                }
                if let Some(job) = self.job(&mut s) {
                    drop(s);
                    self.render(job)?;
                    s = self.player.state();
                    continue;
                }
                if s.mix().is_some_and(|m| {
                    m.outgoing == self.id && (m.abandoned || m.finished()) && m.tail.is_some()
                }) {
                    return Ok(None);
                }
            }
            if self.volume_version != s.volume_version {
                self.volume_version = s.volume_version;
                if s.queue
                    .iter()
                    .any(|f| s.encoder_for(f) == self.id && s.level(f.sequence) != f.level)
                {
                    drop(s);
                    self.rebuild()?;
                    s = self.player.state();
                    continue;
                }
            }
            match s.slot(self.id) {
                Some(slot) => {
                    let is_next = s.next.as_ref().is_some_and(|slot| slot.id == self.id);
                    let room = if let Some(m) = s.mix().filter(|m| m.outgoing == self.id) {
                        !m.abandoned && !m.finished() && !m.cancelling && m.old.len() < 4
                    } else if let Some(m) = s.mix().filter(|m| m.incoming == self.id) {
                        !m.finished()
                            && s.output_room()
                            && m.history.len() < s.capacity.max(5)
                            && !m.cancelling
                    } else if is_next {
                        slot.first.is_empty()
                            || self.encoder.is_some()
                                && s.effects.is_none()
                                && s.queue.len() <= s.capacity
                                && slot.first.len() < s.capacity.min(3)
                    } else {
                        slot.ghost || s.output_room()
                    };
                    // The host already has a reserve. Pulling too early shifts its markers and its end.
                    if !slot.eof && room && (!slot.external || s.queue.len() < EXTERNAL_FRAMES) {
                        return Ok(Some((slot.seek, slot.playing.position)));
                    }
                }
                None if !s.queue.iter().any(|f| f.id == self.id) => return Ok(None),
                None => (),
            }
            let timeout = if s.mix().is_some() && !s.silent() {
                Duration::from_millis(20)
            } else {
                Duration::from_secs(10)
            };
            s = self
                .player
                .wake
                .wait_timeout(s, timeout)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn submit(
        &mut self,
        time: u64,
        source_time: u64,
        raw: Raw<'_>,
        shared: Option<&Arc<radio::Chunk>>,
    ) -> Result<()> {
        let Some((seek, _)) = self.ready()? else {
            return Err(interrupted());
        };
        if seek != self.seek {
            return Err(interrupted());
        }
        let (sequence, level, effects) = {
            let s = self.player.state();
            let buffered = if s.slot(self.id).is_some_and(|slot| slot.ghost) {
                0
            } else {
                s.queue.len()
            };
            let sequence = s.sent + buffered as u64 + 1;
            (sequence, s.level(sequence), s.effects.is_some())
        };
        let mut f = Frame {
            id: self.id,
            time,
            source_time,
            sequence,
            level,
            pcm: matches!(raw, Raw::Pcm(_)),
            shared: shared.cloned(),
            packet: [0; MAX_PACKET],
            len: 0,
        };
        if effects && self.effect_frame(&mut f, &raw)? {
            return Ok(());
        }
        match raw {
            _ if let Some(chunk) = &f.shared => {
                f.len = chunk.render(level, &self.player.config, &mut f.packet)?;
            }
            Raw::Opus(p) if level == 100 => {
                if self.decoder.is_none() {
                    self.encoder = None;
                }
                f.len = p.len() as u16;
                f.packet[..p.len()].copy_from_slice(p);
            }
            _ => {
                let mut buffer = [0; 1920];
                let pcm = match raw {
                    Raw::Pcm(data) if level == 0 || level == 100 => data,
                    Raw::Pcm(data) => {
                        buffer.copy_from_slice(data);
                        apply_volume(&mut buffer, 100, level);
                        &buffer
                    }
                    Raw::Opus(p) => {
                        decode(&mut decoder(2)?, p, &mut buffer)?;
                        if level != 0 {
                            apply_volume(&mut buffer, 100, level);
                        }
                        &buffer
                    }
                    Raw::Checkpoint => return Ok(()),
                };
                f.len = encode(&mut self.encoder, &self.player.config, pcm, &mut f.packet)? as u16;
            }
        }
        let mut s = self.player.state();
        let current = s.current.as_ref().is_some_and(|slot| slot.id == self.id);
        let Some(slot) = s.slot_mut(self.id).filter(|slot| slot.seek == self.seek) else {
            return Ok(());
        };
        slot.produced = true;
        if current {
            if slot.ghost {
                slot.ghost = false;
                s.queue.clear();
            }
            f.sequence = s.sent + s.queue.len() as u64 + 1;
            if let Some(r) = s.effects.as_mut().and_then(|e| e.ramp.as_mut()) {
                r.input.push_back(Sample::packet(f));
                return Ok(());
            }
            s.queue.push_back(f);
            if s.queue.len() == 1 {
                lock(&self.player.head).refresh(&s);
            }
        } else {
            slot.first.push(f);
            if slot.first.len() == 2 {
                // An early end keeps the last frames of the previous
                // track. Reserve the space here, off the pacing thread.
                let spare = (s.capacity + 2).saturating_sub(s.queue.len());
                s.queue.reserve_exact(spare);
            }
            let mut events = false;
            if let Some(paused) = s.effects.as_ref().and_then(|e| e.skip)
                && s.mix().is_none()
            {
                let mut head = lock(&self.player.head);
                (events, _) = Shared::commit_head(&mut s, &mut head);
                if s.next.as_ref().is_some_and(|n| n.id == self.id) {
                    s.cut(paused);
                    head.refresh(&s);
                    events = true;
                }
            }
            drop(s);
            self.player.notify(events, true);
        }
        Ok(())
    }

    fn rebuild(&self) -> Result<()> {
        let mut decoder = decoder(2)?;
        let mut encoder = None;
        let mut cursor = 0_u64;
        loop {
            let (mut f, level) = {
                let s = self.player.state();
                if s.volume_version != self.volume_version {
                    return Ok(());
                }
                let start = cursor.saturating_sub(s.sent) as usize;
                let Some(f) = s
                    .queue
                    .iter()
                    .skip(start)
                    .find(|f| s.encoder_for(f) == self.id && s.level(f.sequence) != f.level)
                else {
                    return Ok(());
                };
                (f.clone(), s.level(f.sequence))
            };
            cursor = f.sequence;
            if let Some(chunk) = &f.shared {
                f.len = chunk.render(level, &self.player.config, &mut f.packet)?;
            } else {
                let mut pcm = [0; 1920];
                decode(&mut decoder, f.bytes(), &mut pcm)?;
                apply_volume(&mut pcm, f.level, if level == 0 { 100 } else { level });
                f.len = encode(&mut encoder, &self.player.config, &pcm, &mut f.packet)? as u16;
            }
            f.level = level;
            let mut s = self.player.state();
            if s.volume_version != self.volume_version {
                return Ok(());
            }
            let index = cursor.wrapping_sub(s.sent + 1) as usize;
            if let Some(dst) = s
                .queue
                .get_mut(index)
                .filter(|old| old.id == f.id && old.sequence == cursor)
            {
                *dst = f;
                if index == 0 {
                    lock(&self.player.head).refresh(&s);
                }
            }
        }
    }
}

// The generation change is checked before publishing any error.
fn interrupted() -> TrackError {
    TrackError::new(Severity::Common, "")
}
