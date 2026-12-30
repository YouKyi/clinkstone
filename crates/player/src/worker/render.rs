use super::*;
use audio::Pcm;

#[derive(Clone)]
pub(crate) struct Sample {
    frame: Frame,
    pcm: Option<Arc<Pcm>>,
}

impl Sample {
    pub(crate) fn packet(frame: Frame) -> Self {
        Self { frame, pcm: None }
    }

    fn from_raw(mut frame: Frame, raw: &Raw<'_>) -> Self {
        frame.level = 100;
        match raw {
            Raw::Pcm(p) => Self {
                frame,
                pcm: Some(Arc::new(**p)),
            },
            Raw::Opus(p) => {
                frame.packet[..p.len()].copy_from_slice(p);
                frame.len = p.len() as u16;
                Self::packet(frame)
            }
            Raw::Checkpoint => Self::packet(frame),
        }
    }

    fn decode(&mut self, dec: &mut Option<opus::Decoder>) -> Result<()> {
        if self.pcm.is_none()
            && let Some(chunk) = &self.frame.shared
        {
            self.pcm = Some(Arc::new(*chunk.samples()?));
        }
        if self.pcm.is_none() {
            if dec.is_none() {
                *dec = Some(decoder(2)?)
            }
            let mut pcm = [0; 1920];
            if let Some(dec) = dec {
                decode(dec, self.frame.bytes(), &mut pcm)?;
            }
            apply_volume(&mut pcm, self.frame.level, 100);
            self.pcm = Some(Arc::new(pcm));
        }
        Ok(())
    }
}

pub(super) enum Job {
    Restore(Box<Sample>, Option<Transition>, usize),
    Ramp(Box<RampJob>),
}

impl State {
    pub(crate) fn encoder_for(&self, frame: &Frame) -> u64 {
        self.mix()
            .filter(|m| !m.cancelling && m.outgoing == frame.id)
            .map_or(frame.id, |m| m.incoming)
    }

    pub(crate) fn output_room(&self) -> bool {
        if let Some(r) = self.effects.as_ref().and_then(|e| e.ramp.as_ref()) {
            return r.halt.is_none()
                && r.input.len() < self.capacity.max(5) + 4
                && self.queue.len() < self.capacity.min(4);
        }
        let mut capacity = self.capacity;
        if let Some(m) = self
            .mix()
            .filter(|m| m.reason == EndReason::Replaced && !m.cancelling)
        {
            // Rebuild the reserve over several ticks, without launching twenty encodes at once per player.
            capacity = capacity.min(5 + m.offset.max(0) as usize / (3 * 960));
        }
        self.queue.len() < capacity
    }

    fn output(&mut self, mut sample: Sample) {
        if let Some(r) = self.effects.as_mut().and_then(|e| e.ramp.as_mut()) {
            r.input.push_back(sample);
        } else {
            sample.frame.sequence = self.sent + self.queue.len() as u64 + 1;
            self.queue.push_back(sample.frame);
        }
    }

    pub(crate) fn cut(&mut self, paused: bool) {
        if let Some(current) = self.current.take() {
            self.events
                .push_back(Event::End(current.playing, EndReason::Replaced));
        }
        self.queue.clear();
        self.reset_effects();
        if let Some(mut slot) = self.next.take() {
            slot.paused = paused;
            self.start(slot);
        }
    }
}

impl Worker<'_> {
    pub(super) fn job(&mut self, s: &mut State) -> Option<Job> {
        if s.mix()
            .is_some_and(|m| m.cancelling && m.outgoing == self.id)
            && let Some(job) = s.ramp_job()
        {
            return Some(job);
        }
        let sent = s
            .effects
            .as_ref()?
            .ramp
            .as_ref()
            .map_or(s.sent, |r| r.first - 1);
        let paused = s.paused;
        if let Some(m) = s.mix_mut() {
            while m.history.front().is_some_and(|(n, _)| *n <= sent) {
                m.history.pop_front();
            }
            if m.cancelling && m.outgoing == self.id {
                if !s.output_room() {
                    return None;
                }
                let m = s.mix_mut()?;
                if let Some(old) = m.old.pop_front() {
                    let offset = std::mem::take(&mut m.offset).max(0) as usize;
                    return Some(Job::Restore(Box::new(old), Some(m.transition), offset));
                }
                s.effects.as_mut()?.mix = None;
                self.player.monitor.unpark();
            } else if m.incoming == self.id && m.finished() && m.tail.is_some() {
                // Even a fade shorter than 60 ms must finish the reserve with the same encoder.
                if !s.current.as_ref()?.first.is_empty() {
                    return s.ramp_job();
                }
                s.effects.as_mut()?.mix = None;
                self.decoder = None;
                self.player.monitor.unpark();
                self.player.wake.notify_all();
            } else if m.outgoing == self.id
                && !paused
                && m.started.elapsed()
                    > Duration::from_millis(u64::from(m.transition.duration) + 1000)
                && !m.abandoned
            {
                m.abandoned = true;
                s.slot_mut(self.id)?._guard.take();
            }
        }
        let producer = s
            .mix()
            .filter(|m| !m.cancelling)
            .map_or(s.current.as_ref()?.id, |m| m.incoming);
        if producer == self.id {
            if let Some(job) = s.ramp_job() {
                return Some(job);
            }
            if s.queue.len() < s.capacity
                && let Some(mut sample) = s.effects.as_mut()?.rest.pop_front()
            {
                let level = s.level(s.sent + s.queue.len() as u64 + 1);
                if sample.frame.len > 0 && sample.frame.level == level {
                    sample.pcm = None;
                }
                sample.frame.level = level;
                return Some(Job::Restore(Box::new(sample), None, 0));
            }
        }
        None
    }

    pub(super) fn render(&mut self, job: Job) -> Result<()> {
        match job {
            Job::Restore(mut sample, t, offset) => {
                if t.is_some() && offset == 0 && sample.frame.len > 0 {
                    sample.pcm = None;
                }
                if offset != 0 || sample.pcm.is_some() {
                    sample.decode(&mut self.decoder)?;
                    if let Some(pcm) = &mut sample.pcm {
                        if let Some(t) = t {
                            t.recover(offset, Arc::make_mut(pcm))
                        }
                        self.encode_pcm(&mut sample.frame, pcm)?;
                    }
                }
                self.player.control(|s| {
                    if s.slot(self.id).is_some_and(|slot| slot.seek == self.seek) {
                        s.output(*sample);
                    }
                });
                Ok(())
            }
            Job::Ramp(job) => self.render_ramp(*job),
        }
    }

    fn encode_pcm(&mut self, f: &mut Frame, pcm: &Pcm) -> Result<()> {
        f.shared = None;
        let mut data = *pcm;
        if f.level != 0 {
            apply_volume(&mut data, 100, f.level)
        }
        f.len = encode(&mut self.encoder, &self.player.config, &data, &mut f.packet)? as u16;
        Ok(())
    }

    // The first frame stays borrowed from the next track's chain while the fade is possible.
    fn stage_next(&mut self) -> Result<()> {
        let mut s = self.player.state();
        loop {
            let Some(n) = s.next.as_ref().filter(|n| n.id == self.id) else {
                return Ok(());
            };
            if n.seek != self.seek {
                return Err(interrupted());
            }
            if s.mix().is_some_and(|m| m.incoming == self.id) {
                return Ok(());
            }
            let pending = s.effects.as_ref().and_then(|e| e.skip);
            if pending.is_some() {
                drop(s);
                self.player.control(|s| {
                    if s.mix().is_none() && s.next.as_ref().is_some_and(|n| n.id == self.id) {
                        s.mix_on_skip();
                    }
                });
                self.player.wake.notify_all();
                return Ok(());
            }
            if s.eligible().is_none() || s.current.as_ref().is_none_or(|a| a.eof) {
                return Ok(());
            }
            if let Some(n) = &mut s.next {
                n.produced = true;
            }
            s = self
                .player
                .wake
                .wait_timeout(s, Duration::from_secs(10))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    #[inline(never)]
    pub(super) fn effect_frame(&mut self, f: &mut Frame, raw: &Raw<'_>) -> Result<bool> {
        let mut s = self.player.state();
        if s.next.as_ref().is_some_and(|n| n.id == self.id) {
            drop(s);
            self.stage_next()?;
            s = self.player.state();
        }
        if s.slot(self.id).is_none_or(|slot| slot.seek != self.seek) {
            return Err(interrupted());
        }
        if s.mix().is_none()
            && s.current.as_ref().is_some_and(|a| a.id == self.id)
            && let Some(t) = s.eligible()
        {
            let Some(a) = s.current.as_ref() else {
                return Ok(false);
            };
            let direct = if matches!(raw, Raw::Opus(_)) { 20. } else { 0. };
            let remaining =
                ((a.playing.duration as f64 - f.source_time as f64) / s.speed() + direct).min(
                    a.end
                        .map_or(f64::INFINITY, |e| e as f64 - f.time as f64 + direct),
                );
            let duration = f64::from(t.duration);
            if remaining < duration + 20. {
                if remaining > duration - 20.
                    && s.next.as_ref().is_some_and(|b| b.produced && !b.failed)
                {
                    s.begin_mix(t, false);
                    if let Some(m) = s.mix_mut() {
                        m.encoder = self.encoder.take();
                        // The start can fall between two samples of the first frame.
                        m.offset = ((duration - remaining) * 48.).round() as isize;
                    }
                } else if let Some(e) = &mut s.effects {
                    e.missed = true;
                }
                self.player.wake.notify_all();
            } else if remaining <= duration + 80.
                && let Raw::Opus(bytes) = raw
            {
                drop(s);
                if self.decoder.is_none() {
                    self.decoder = Some(decoder(2)?)
                }
                if let Some(d) = &mut self.decoder {
                    // Without priming, the Opus internal delay cuts the beginning of the first mixed packet.
                    let mut pcm = [0; 1920];
                    decode(d, bytes, &mut pcm)?;
                    encode(
                        &mut self.encoder,
                        &self.player.config,
                        &pcm,
                        &mut [0; MAX_PACKET],
                    )?;
                }
                return Ok(false);
            }
        }
        if let Some(m) = s.mix_mut() {
            if m.outgoing == self.id {
                // A cancellation between ready and this frame put the previous ones
                // back into old. The in-flight frame must go after them.
                if m.cancelling {
                    m.old.push_back(Sample::from_raw(f.clone(), raw));
                    return Ok(true);
                }
                if !m.abandoned && !m.finished() {
                    let mut sample = Sample::from_raw(f.clone(), raw);
                    if sample.pcm.is_none() {
                        let prime = self
                            .decoder
                            .is_none()
                            .then(|| m.old.iter().rev().take(4).cloned().collect::<Vec<_>>());
                        drop(s);
                        if let Some(packets) = prime {
                            for mut packet in packets.into_iter().rev() {
                                packet.decode(&mut self.decoder)?;
                            }
                        }
                        sample.decode(&mut self.decoder)?;
                        s = self.player.state();
                    }
                    let Some(m) = s.mix_mut().filter(|m| m.outgoing == self.id) else {
                        return Err(interrupted());
                    };
                    let wake = m.old.is_empty();
                    m.old.push_back(sample);
                    self.encoder = None;
                    if wake {
                        self.player.wake.notify_all();
                    }
                }
                return Ok(true);
            }
            if m.incoming == self.id {
                drop(s);
                return self
                    .mix_frame(Sample::from_raw(f.clone(), raw))
                    .map(|_| true);
            }
        }
        if s.current.as_ref().is_some_and(|a| a.id == self.id)
            && let Some(r) = s.effects.as_mut().and_then(|e| e.ramp.as_mut())
        {
            r.input.push_back(Sample::from_raw(f.clone(), raw));
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn mix_frame(&mut self, mut new: Sample) -> Result<()> {
        let mut s = self.player.state();
        // PCM, even already encoded in reserve, is dated at the start of the frame.
        if new.frame.pcm {
            new.frame.time = new.frame.time.saturating_add(20);
            new.frame.source_time = new
                .frame
                .source_time
                .saturating_add((20. * s.speed()) as u64);
        }
        let (mut old, mut dec, t, start, outgoing, warm) = loop {
            let Some(m) = s.mix().filter(|m| m.incoming == self.id && !m.cancelling) else {
                return Err(interrupted());
            };
            let id = m.outgoing;
            if !m.finished()
                && m.old.is_empty()
                && !m.abandoned
                && s.slot(id).is_some_and(|slot| !slot.eof)
            {
                // Keep at least two frames available for the pacing.
                if s.queue.len() > 2 {
                    s = self
                        .player
                        .wake
                        .wait_timeout(s, Duration::from_millis(20))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                    continue;
                }
                if let Some(slot) = s.slot_mut(id) {
                    slot._guard.take();
                }
                if let Some(m) = s.mix_mut() {
                    m.abandoned = true;
                }
            }
            let Some(m) = s.mix_mut() else {
                return Err(interrupted());
            };
            if let Some(encoder) = m.encoder.take() {
                self.encoder = Some(encoder);
            }
            break (
                m.old.front().cloned(),
                m.decoder.take(),
                m.transition,
                m.offset,
                id,
                m.warm.take(),
            );
        };
        let level = s.level(s.sent + s.queue.len() as u64 + 1);
        let ramp = s.effects.as_ref().is_some_and(|e| e.ramp.is_some());
        drop(s);
        if let Some(warm) = warm {
            // The prediction of the prepared frames must not survive the priming.
            self.encoder = None;
            let mut pcm = [0; 1920];
            let mut d = decoder(2)?;
            decode(&mut d, warm.bytes(), &mut pcm)?;
            dec = Some(d);
            encode(
                &mut self.encoder,
                &self.player.config,
                &pcm,
                &mut [0; MAX_PACKET],
            )?;
        }
        if let Some(old) = &mut old {
            old.decode(&mut dec)?;
        }
        new.decode(&mut self.decoder)?;
        let Some(pcm) = &mut new.pcm else {
            return Err(interrupted());
        };
        t.blend(
            start,
            old.as_ref().and_then(|o| o.pcm.as_deref()),
            Arc::make_mut(pcm),
        );
        if (start + 960) * 2 < t.samples() as isize {
            new.frame.id = outgoing;
            if let Some(o) = &old {
                new.frame.time = o.frame.time;
                new.frame.source_time = o.frame.source_time;
            } else if let Some(a) = &self.player.state().current {
                new.frame.time = a.playing.position;
                new.frame.source_time = a.source_position;
            }
        }
        new.frame.level = level;
        if !ramp {
            self.encode_pcm(&mut new.frame, pcm)?;
        }
        let mut s = self.player.state();
        {
            let seq = s
                .effects
                .as_ref()
                .and_then(|e| e.ramp.as_ref())
                .map_or(s.sent + s.queue.len() as u64 + 1, |r| {
                    r.first + r.input.len() as u64
                });
            let Some(m) = s
                .mix_mut()
                .filter(|m| m.incoming == self.id && !m.cancelling && m.offset == start)
            else {
                return Ok(());
            };
            m.decoder = dec;
            if old.is_some() {
                m.old.pop_front();
                if m.old.len() <= 2 {
                    self.player.wake.notify_all();
                }
            }
            if let Some(old) = old
                && m.tail.is_none()
            {
                m.history.push_back((seq, old))
            }
            m.offset += 960;
            m.started = Instant::now();
            let done = m.finished();
            if done
                && m.tail.is_some()
                && let Some(slot) = s.slot_mut(outgoing)
            {
                slot._guard.take();
            }
            if let Some(slot) = s.slot_mut(self.id) {
                slot.produced = true
            }
            s.output(new);
            if s.queue.len() == 1 {
                lock(&self.player.head).refresh(&s);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cursor {
    pub gain: usize,
    pub at: f64,
    pub align: bool,
    pub delay: usize,
}

impl Cursor {
    // An inversion can leave a fraction of a packet to catch up. The speed
    // returns to one at both edges of the correction and its integral is exact.
    pub(crate) fn advance(
        &mut self,
        effect: PauseEffect,
        down: bool,
        mut sample: impl FnMut(usize, f64, f64),
    ) {
        let n = usize::from(effect.duration) * 48;
        let tape = effect.kind == PauseType::Tape;
        let correction = if self.align {
            (self.at / 960.).round() * 960. - self.at
        } else {
            0.
        };
        let base = self.at;
        for i in 0..960 {
            let from = self.gain;
            if self.delay > 0 {
                self.delay -= 1
            } else if down {
                self.gain = self.gain.saturating_sub(1)
            } else {
                self.gain = (self.gain + 1).min(n)
            }
            let gain = (from + self.gain) as f64 / (2 * n) as f64;
            sample(i, self.at, gain);
            if self.align {
                let t = (i + 1) as f64 / 960.;
                self.at = base + (i + 1) as f64 + correction * t * t * (3. - 2. * t);
            } else {
                self.at += if tape { gain } else { 1. };
            }
        }
        if self.align {
            self.at = (self.at / 960.).round() * 960.;
            self.align = false;
        }
        if !down && self.gain == n {
            let aligned = (self.at / 960.).round() * 960.;
            if (self.at - aligned).abs() < 0.00001 {
                self.at = aligned;
            } else {
                self.align = true;
            }
        }
    }
}

pub(crate) struct Ramp {
    effect: PauseEffect,
    generation: u64,
    // Number of the unconsumed input. The tape does not advance at the rate of the emitted packets.
    pub(crate) first: u64,
    input_offset: usize,
    pub(crate) input: VecDeque<Sample>,
    delivered: Cursor,
    pending: VecDeque<(u64, Cursor)>,
    pub(crate) decoder: Option<opus::Decoder>,
    halt: Option<u64>,
}

impl Ramp {
    pub(crate) fn stopped(&self, sent: u64) -> bool {
        self.halt.is_some_and(|at| sent >= at)
    }

    fn confirm(&mut self, sent: u64) {
        while let Some(&(seq, cursor)) = self.pending.front() {
            if seq > sent {
                break;
            }
            self.delivered = cursor;
            self.pending.pop_front();
        }
        while self.input_offset + 960 <= self.delivered.at as usize
            && self.input.pop_front().is_some()
        {
            self.input_offset += 960;
            self.first += 1;
        }
    }

    pub(crate) fn rewind(&mut self, sent: u64, generation: u64, queue: &mut VecDeque<Frame>) {
        self.confirm(sent);
        self.generation = generation;
        if let Some(&(seq, _)) = self.pending.front() {
            queue.truncate((seq - sent - 1) as usize);
        }
        self.pending.clear();
        if !self.stopped(sent) {
            self.halt = None;
        }
    }
}

pub(super) struct RampJob {
    generation: u64,
    sequence: u64,
    level: i32,
    effect: PauseEffect,
    down: bool,
    cursor: Cursor,
    decoder: Option<opus::Decoder>,
    data: Vec<Sample>,
    offset: usize,
}

impl State {
    pub(crate) fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        let Some(e) = &mut self.effects else { return };
        if self
            .current
            .as_ref()
            .is_none_or(|slot| slot.failed && self.queue.is_empty() && e.ramp.is_none())
        {
            return;
        }
        self.generation += 1;
        if let Some(r) = &mut e.ramp {
            r.rewind(self.sent, self.generation, &mut self.queue);
            r.delivered.delay = 0;
            r.halt = None;
        } else if let Some(effect) = e.pause_effect {
            let n = usize::from(effect.duration) * 48;
            let keep = usize::from(paused && self.queue.len() > 1);
            let delay = if paused && effect.kind == PauseType::Fade {
                (960 - n % 960) % 960
            } else {
                0
            };
            let mut input: VecDeque<_> = self.queue.drain(keep..).map(Sample::packet).collect();
            input.append(&mut e.rest);
            e.ramp = Some(Box::new(Ramp {
                effect,
                generation: self.generation,
                first: self.sent + keep as u64 + 1,
                input_offset: 0,
                input,
                delivered: Cursor {
                    gain: if paused { n } else { 0 },
                    at: 0.,
                    align: false,
                    delay,
                },
                pending: VecDeque::new(),
                decoder: None,
                halt: None,
            }));
        }
    }

    fn ramp_job(&mut self) -> Option<Job> {
        let seq = self.sent + self.queue.len() as u64 + 1;
        let level = self.level(seq);
        let e = self.effects.as_mut()?;
        let r = e.ramp.as_mut()?;
        r.confirm(self.sent);
        if self.queue.len() >= self.capacity.min(4) || r.halt.is_some() {
            return None;
        }
        let cursor = r.pending.back().map_or(r.delivered, |&(_, c)| c);
        if !self.paused && cursor.gain == usize::from(r.effect.duration) * 48 && !cursor.align {
            let used = (cursor.at as usize - r.input_offset) / 960;
            if let Some(m) = &mut e.mix {
                let first = r.first + used as u64;
                m.history.retain_mut(|(n, _)| {
                    if *n < first {
                        return false;
                    }
                    *n = seq + (*n - first);
                    true
                });
            }
            r.input.drain(..used.min(r.input.len()));
            e.rest = std::mem::take(&mut r.input);
            e.ramp = None;
            return None;
        }
        let first = (cursor.at as usize - r.input_offset) / 960;
        let avail = r.input.len().saturating_sub(first);
        let eof = self.current.as_ref().is_some_and(|slot| slot.eof) && e.mix.is_none();
        if avail == 0 {
            if eof && self.queue.is_empty() {
                e.ramp = None;
            }
            return None;
        }
        if avail < 3 && !eof && r.effect.kind == PauseType::Tape {
            return None;
        }
        Some(Job::Ramp(Box::new(RampJob {
            generation: r.generation,
            sequence: seq,
            level,
            effect: r.effect,
            down: self.paused,
            cursor,
            decoder: r.decoder.take(),
            data: r.input.iter().skip(first).take(3).cloned().collect(),
            offset: r.input_offset + first * 960,
        })))
    }
}

impl Worker<'_> {
    fn render_ramp(&mut self, mut j: RampJob) -> Result<()> {
        for input in &mut j.data {
            input.decode(&mut j.decoder)?
        }
        let mut frame = j.data[0].frame.clone();
        let mut pcm = [0; 1920];
        let value = |k: usize, ch: usize| {
            j.data
                .get(k / 960)
                .and_then(|v| v.pcm.as_ref())
                .map_or(0., |p| f64::from(p[(k % 960) * 2 + ch]))
        };
        j.cursor.advance(j.effect, j.down, |i, pos, gain| {
            let pos = pos - j.offset as f64;
            let k = pos as usize;
            let t = pos.fract();
            for ch in 0..2 {
                pcm[2 * i + ch] =
                    ((value(k, ch) * (1. - t) + value(k + 1, ch) * t) * gain).round() as i16;
            }
        });
        let consumed = (j.cursor.at as usize - j.offset).saturating_sub(1);
        if let Some(v) = j.data.get(consumed / 960) {
            frame.id = v.frame.id;
            let left = (959 - consumed % 960) / 48;
            frame.time = v.frame.time.saturating_sub(left as u64);
            frame.source_time = v.frame.source_time.saturating_sub(left as u64);
        }
        frame.sequence = j.sequence;
        frame.level = j.level;
        self.encode_pcm(&mut frame, &pcm)?;
        self.player.control(|s| {
            let Some(r) = s
                .effects
                .as_mut()
                .and_then(|e| e.ramp.as_mut())
                .filter(|r| r.generation == j.generation)
            else {
                return;
            };
            let first = (j.offset - r.input_offset) / 960;
            for (dst, src) in r.input.iter_mut().skip(first).zip(j.data) {
                dst.pcm = src.pcm;
            }
            r.decoder = j.decoder;
            r.pending.push_back((j.sequence, j.cursor));
            if j.down && j.cursor.gain == 0 {
                r.halt = Some(j.sequence);
            }
            s.queue.push_back(frame);
        });
        Ok(())
    }
}

#[test]
fn cancellation_after_ready_keeps_the_outgoing_frame_in_order() {
    let player = Player::new(Config::default()).unwrap();
    let mut worker = Worker {
        player: &player.0,
        id: 1,
        seek: 0,
        volume_version: 0,
        encoder: None,
        decoder: None,
        phase: DECODE,
    };
    let packet = &[0xfc, 0xff, 0xfe];
    player.0.state().current = Some(Slot::new(1, &mut tests::track("old", 100)));
    for time in [20, 40, 60, 80] {
        worker.submit(time, time, Raw::Opus(packet), None).unwrap();
    }
    let transition = Transition::new(1000, "linear").unwrap();
    player.set_transition(Some(transition));
    {
        let mut s = player.0.state();
        s.next = Some(Slot::new(2, &mut tests::track("new", 4)));
        s.begin_mix(transition, true);
    }
    // Three frames remain in the queue and the fade holds the 80 ms one.
    worker.ready().unwrap().unwrap();
    let mut frame = player.0.state().queue.back().unwrap().clone();
    frame.time = 100;
    frame.source_time = 100;
    player.0.state().incoming_ended(2);
    if !worker.effect_frame(&mut frame, &Raw::Opus(packet)).unwrap() {
        player.0.state().queue.push_back(frame);
    }
    worker.ready().unwrap().unwrap();
    let state = player.0.state();
    assert_eq!(
        state.queue.iter().map(|f| f.time).collect::<Vec<_>>(),
        [20, 40, 60, 80, 100]
    );
}
