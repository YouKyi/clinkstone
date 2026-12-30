use super::*;
use audio::Pcm;
use worker::Sample;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Curve {
    Linear,
    #[default]
    EqualPower,
    Smooth,
}

impl Curve {
    pub fn parse(name: &str) -> Result<Self, &'static str> {
        match name {
            "linear" => Ok(Self::Linear),
            "equalPower" => Ok(Self::EqualPower),
            "smooth" => Ok(Self::Smooth),
            _ => Err("transition.curve must be linear, equalPower or smooth"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::EqualPower => "equalPower",
            Self::Smooth => "smooth",
        }
    }

    fn gains(self, t: f64) -> (f64, f64) {
        let b = match self {
            Self::Linear => t,
            Self::Smooth => t * t * (3. - 2. * t),
            Self::EqualPower => {
                let (b, a) = (t * std::f64::consts::FRAC_PI_2).sin_cos();
                return (a, b);
            }
        };
        (1. - b, b)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    pub duration: u16,
    pub curve: Curve,
}

impl Transition {
    pub fn new(duration: u64, curve: &str) -> Result<Self, &'static str> {
        if duration > 15000 {
            return Err("transition.duration must be an integer from 0 to 15000 ms");
        }
        Ok(Self {
            duration: duration as u16,
            curve: Curve::parse(curve)?,
        })
    }

    pub(super) fn samples(self) -> usize {
        usize::from(self.duration) * 48
    }

    pub(super) fn blend(self, start: isize, old: Option<&Pcm>, pcm: &mut Pcm) {
        let last = (self.samples() - 1) as f64;
        // Re-priming the rotation at each frame limits the drift to 960 steps.
        let mut gains = self.curve.gains(start.max(0) as f64 / last);
        let (cos, sin) = self.curve.gains(1. / last);
        for (i, pair) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let sample = start + i as isize;
            if sample >= self.samples() as isize {
                break;
            }
            let (a, b) = gains;
            if sample >= 0 {
                gains = match self.curve {
                    Curve::EqualPower => (a * cos - b * sin, b * cos + a * sin),
                    _ => self.curve.gains((sample + 1) as f64 / last),
                };
            }
            for (ch, sample) in pair.iter_mut().enumerate() {
                let x = old.map_or(0, |p| p[2 * i + ch]);
                // Two in-phase signals at constant power can exceed full scale.
                *sample = (a * f64::from(x) + b * f64::from(*sample))
                    .round()
                    .clamp(-32768., 32767.) as i16;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseType {
    Fade,
    Tape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PauseEffect {
    pub duration: u16,
    pub kind: PauseType,
}

#[derive(Default)]
pub(super) struct Effects {
    pub transition: Option<Transition>,
    pub pause_effect: Option<PauseEffect>,
    pub skip: Option<bool>,
    pub mix: Option<Box<Mix>>,
    pub ramp: Option<Box<worker::Ramp>>,
    pub rest: VecDeque<Sample>,
    pub missed: bool,
}

pub(super) struct Mix {
    pub decoder: Option<opus::Decoder>,
    pub encoder: Option<opus::Encoder>,
    pub warm: Option<Box<Frame>>,
    pub outgoing: u64,
    pub incoming: u64,
    pub transition: Transition,
    pub reason: EndReason,
    pub offset: isize,
    pub tail: Option<Slot>,
    pub old: VecDeque<Sample>,
    pub history: VecDeque<(u64, Sample)>,
    pub abandoned: bool,
    pub cancelling: bool,
    pub started: Instant,
}

impl Mix {
    pub fn finished(&self) -> bool {
        self.offset >= self.transition.samples() as isize
    }
}
impl Transition {
    pub(super) fn recover(self, offset: usize, pcm: &mut Pcm) {
        let t = offset.min(self.samples() - 1) as f64 / (self.samples() - 1) as f64;
        let (level, _) = self.curve.gains(t);
        for (i, pair) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let gain = level + (1. - level) * i as f64 / 959.;
            for x in pair {
                *x = (f64::from(*x) * gain).round() as i16;
            }
        }
    }
}

impl State {
    fn release_unused(&mut self) {
        if self.effects.as_ref().is_some_and(|e| {
            e.transition.is_none()
                && e.pause_effect.is_none()
                && e.skip.is_none()
                && e.ramp.is_none()
                && e.rest.is_empty()
                && e.mix.is_none()
        }) {
            self.effects = None;
        }
    }

    pub(super) fn mix(&self) -> Option<&Mix> {
        self.effects.as_ref()?.mix.as_deref()
    }

    pub(super) fn mix_mut(&mut self) -> Option<&mut Mix> {
        self.effects.as_mut()?.mix.as_deref_mut()
    }

    fn external(&self) -> bool {
        self.current.iter().chain(&self.next).any(|s| s.external)
    }
    pub(super) fn open_next(&self) -> bool {
        !self.external()
            && self.mix().is_none()
            && (self.current.as_ref().is_some_and(Slot::ready_for_next)
                || self.effects.as_ref().is_some_and(|e| e.skip.is_some()))
    }

    pub(super) fn speed(&self) -> f64 {
        self.filters.timescale.map_or(1., |t| t.speed * t.rate)
    }

    pub(super) fn lead(&self) -> u64 {
        match self.effects.as_ref().and_then(|e| e.transition) {
            Some(t) if t.duration != 0 => {
                ((10_000. + f64::from(t.duration)) * self.speed()).ceil() as u64
            }
            _ => 10_000,
        }
    }

    pub(super) fn refresh_lead(&mut self) -> bool {
        let lead = self.lead();
        if let Some(s) = &mut self.current {
            let at = self
                .queue
                .back()
                .map_or(s.source_position, |f| f.source_time);
            return s.advance_source(at, lead)
                && self.next.as_ref().is_some_and(|n| n.pending.is_some());
        }
        false
    }

    pub(super) fn eligible(&self) -> Option<Transition> {
        if self.external() {
            return None;
        }
        let e = self.effects.as_ref()?;
        let t = e.transition.filter(|t| t.duration > 0)?;
        if e.missed && e.skip.is_none() || self.paused && e.skip.is_some() || e.skip == Some(true) {
            return None;
        }
        let speed = self.speed();
        let duration = f64::from(t.duration);
        let length = |slot: &Slot| {
            let n = slot.playing.duration;
            // Sharing is optional. Without it, a live stream keeps the cut of work package 20.
            if slot.shared {
                let end = slot.end.map_or(f64::INFINITY, |x| x as f64);
                return (end >= 2. * duration).then_some(end);
            }
            if slot.playing.info.is_stream || !(1..i64::MAX).contains(&n) {
                return None;
            }
            let end = (n as f64 / speed).min(slot.end.map_or(f64::INFINITY, |x| x as f64));
            (end >= 2. * duration).then_some(end)
        };
        let current = self.current.as_ref()?;
        length(self.next.as_ref()?)?;
        let remaining = ((current.playing.duration as f64 - current.source_position as f64)
            / speed)
            .min(current.end.map_or(f64::INFINITY, |e| {
                e.saturating_sub(current.playing.position) as f64
            }));
        length(current)?;
        (remaining >= duration).then_some(t)
    }

    pub(super) fn mix_on_skip(&mut self) -> bool {
        if let Some(t) = self.eligible()
            && !self.queue.is_empty()
        {
            self.begin_mix(t, true);
            return true;
        }
        false
    }

    pub(super) fn begin_mix(&mut self, t: Transition, immediate: bool) {
        let (Some(a), Some(b), Some(e)) = (&self.current, &self.next, &mut self.effects) else {
            return;
        };
        let mut old = VecDeque::new();
        if immediate {
            // Keep two frames in reserve plus the one the pacing may already request.
            let keep = self.queue.len().min(3);
            old.extend(self.queue.drain(keep..).map(Sample::packet));
        }
        e.mix = Some(Box::new(Mix {
            outgoing: a.id,
            incoming: b.id,
            transition: t,
            offset: 0,
            reason: if immediate {
                EndReason::Replaced
            } else {
                EndReason::Finished
            },
            tail: None,
            old,
            history: VecDeque::new(),
            abandoned: false,
            cancelling: false,
            decoder: None,
            encoder: None,
            warm: if immediate {
                self.queue.back().cloned().map(Box::new)
            } else {
                None
            },
            started: Instant::now(),
        }));
    }

    pub(super) fn midpoint(&mut self, frame: &Frame) {
        let Some(mut next) = self.next.take() else {
            return;
        };
        let Some(old) = self.current.take() else {
            return;
        };
        let Some(e) = &mut self.effects else { return };
        let Some(m) = &mut e.mix else { return };
        self.events
            .push_back(Event::End(old.playing.clone(), m.reason));
        m.tail = Some(old);
        e.skip = None;
        e.missed = false;
        next.playing.position = frame.time;
        next.source_position = frame.source_time;
        self.events.push_back(Event::Start(next.playing.clone()));
        if let Some(error) = next.error.take() {
            self.events
                .push_back(Event::Exception(next.playing.clone(), error));
        }
        self.current = Some(next);
        self.stuck = false;
    }

    pub(super) fn reset_effects(&mut self) {
        if let Some(e) = &mut self.effects {
            e.mix = None;
            e.ramp = None;
            e.rest = VecDeque::new();
            e.skip = None;
            e.missed = false;
            if e.transition.is_none() && e.pause_effect.is_none() {
                self.effects = None;
            }
        }
    }

    pub(super) fn abort_for_seek(&mut self) -> bool {
        let active = self
            .effects
            .as_ref()
            .is_some_and(|e| e.mix.is_some() || e.ramp.is_some() || !e.rest.is_empty());
        if self
            .mix()
            .is_some_and(|m| m.tail.is_none() && !m.cancelling)
            && let Some(n) = &mut self.next
        {
            n.first.clear();
            n.seek += 1;
            n.eof = false;
            n.produced = false;
            n.near_end = false;
        }
        self.reset_effects();
        active
    }

    pub(super) fn cancel_next(&mut self) {
        let Some(e) = &mut self.effects else { return };
        e.missed = false;
        e.skip = None;
        if let Some(m) = e.mix.as_mut().filter(|m| m.tail.is_none() && !m.cancelling) {
            m.cancelling = true;
            if let Some(r) = &mut e.ramp {
                self.generation += 1;
                r.rewind(self.sent, self.generation, &mut self.queue);
                // The Opus prediction of the ramp still contains the canceled track.
                r.decoder = None;
            }
            while let Some((seq, old)) = m.history.pop_back() {
                if let Some(r) = &mut e.ramp {
                    if seq < r.first {
                        break;
                    }
                    r.input.truncate((seq - r.first) as usize);
                } else {
                    if seq <= self.sent {
                        break;
                    }
                    let keep = (seq - self.sent - 1) as usize;
                    e.rest.truncate(keep.saturating_sub(self.queue.len()));
                    self.queue.truncate(keep);
                }
                m.old.push_front(old);
                m.offset -= 960;
            }
        }
    }

    pub(super) fn incoming_ended(&mut self, id: u64) {
        if self
            .mix()
            .is_some_and(|m| m.incoming == id && m.tail.is_none())
        {
            self.cancel_next();
            if let Some(e) = &mut self.effects {
                e.missed = true;
            }
            if let Some(n) = &mut self.next {
                n.produced = false;
            }
        }
    }

    pub(super) fn silent(&self) -> bool {
        self.paused
            && self
                .effects
                .as_ref()
                .and_then(|e| e.ramp.as_ref())
                .is_none_or(|r| r.stopped(self.sent))
    }
}

impl Player {
    pub fn set_transition(&self, value: Option<Transition>) {
        let wake = self.0.control(|s| {
            if value.is_none() && s.effects.is_none() {
                return false;
            }
            s.effects.get_or_insert_with(Default::default).transition = value;
            s.release_unused();
            s.refresh_lead()
        });
        self.0.notify(wake, true);
    }

    pub fn set_pause_effect(&self, value: Option<PauseEffect>) {
        self.0.control(|s| {
            if value.is_none() && s.effects.is_none() {
                return;
            }
            s.effects.get_or_insert_with(Default::default).pause_effect =
                value.filter(|v| (1..=2000).contains(&v.duration));
            s.release_unused();
        });
        self.0.wake.notify_all();
    }

    pub fn skip_to_next(&self, paused: bool) -> Result<(), &'static str> {
        self.0.control(|s| {
            if s.next.is_none() {
                return Err("skipToNext requires nextTrack");
            }
            if s.paused && s.mix().is_some_and(|m| m.tail.is_none()) {
                s.abort_for_seek();
            }
            if s.external()
                || s.next
                    .as_ref()
                    .is_some_and(|n| n.failed || n.eof && (!n.produced || !n.first.is_empty()))
            {
                s.cut(paused);
                return Ok(());
            }
            let e = s.effects.get_or_insert_with(Default::default);
            e.skip = Some(paused);
            if let Some(m) = &mut e.mix {
                m.reason = EndReason::Replaced
            } else if s.next.as_ref().is_some_and(|n| !n.first.is_empty()) && !s.mix_on_skip() {
                s.cut(paused);
            }
            Ok(())
        })?;
        self.0.monitor.unpark();
        self.0.wake.notify_all();
        Ok(())
    }
}
