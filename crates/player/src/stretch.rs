//! WSOLA, after Verhelst and Roelands (ICASSP 1993). The analysis step
//! sets the duration. The spacing of the reads within a window sets the pitch.

use crate::{Stereo, filters::Timescale};

const HOP: usize = 960;
const OVERLAP: usize = 480;
const SEARCH: usize = 384;

pub(crate) struct Stretch {
    data: Vec<Stereo>,
    stride: f64,
    skip: f64,
    pitch: f64,
    advance: f64,
    center: f64,
    tail: Option<Box<[Stereo; OVERLAP]>>,
    total: u64,
    emitted: u64,
    speed: f64,
}

impl Stretch {
    pub fn new(t: Timescale) -> Self {
        let pitch = (t.pitch * t.rate).clamp(f64::MIN_POSITIVE, f64::MAX);
        let speed = (t.speed * t.rate).clamp(f64::MIN_POSITIVE, f64::MAX);
        // An extreme pitch must not make the window grow in memory.
        let stride = (pitch.max(speed) / 4.).ceil().max(1.);
        Self {
            data: Vec::new(),
            stride,
            skip: 0.,
            pitch: pitch / stride,
            advance: speed / stride,
            center: 0.,
            tail: None,
            total: 0,
            emitted: 0,
            speed,
        }
    }

    pub fn push(&mut self, data: &[Stereo]) {
        self.total = self.total.saturating_add(data.len() as u64);
        if self.stride == 1. {
            self.data.extend_from_slice(data);
        } else {
            while self.skip < data.len() as f64 {
                self.data.push(data[self.skip as usize]);
                self.skip += self.stride;
            }
            self.skip -= data.len() as f64;
        }
    }

    fn sample(&self, pos: f64) -> Stereo {
        let index = pos as usize;
        let Some(&[l, r]) = self.data.get(index) else {
            return [0.; 2];
        };
        let &[a, b] = self.data.get(index + 1).unwrap_or(&[l, r]);
        let t = pos.fract() as f32;
        [l + (a - l) * t, r + (b - r) * t]
    }

    fn best(&self, tail: &[Stereo; OVERLAP], max: usize) -> f64 {
        // Normalized correlation on both channels. Decimated coarse
        // search, then one-sample precision around the maximum.
        let center = (self.center.round() as usize).min(max);
        let lo = center.saturating_sub(SEARCH);
        let hi = (center + SEARCH).min(max);
        let score = |start: usize, step: usize| {
            let mut cross = 0.;
            let mut energy = 1e-20;
            for i in (0..OVERLAP).step_by(step) {
                let [l, r] = if self.pitch == 1. && start + i < self.data.len() {
                    self.data[start + i]
                } else {
                    self.sample(start as f64 + self.pitch * i as f64)
                };
                cross += l * tail[i][0] + r * tail[i][1];
                energy += l * l + r * r;
            }
            cross / energy.sqrt()
        };
        let mut best = center;
        for (start, end, step, decimate) in [(lo, hi, 4, 12), (0, 0, 1, 3)] {
            let (start, end) = if step == 1 {
                (best.saturating_sub(4).max(lo), (best + 4).min(hi))
            } else {
                (start, end)
            };
            let mut peak = score(best, decimate);
            for k in (start..=end).step_by(step) {
                let value = score(k, decimate);
                if value > peak {
                    peak = value;
                    best = k;
                }
            }
        }
        best as f64
    }

    /// A single step per call, even for speed=1e-9. The output queue
    /// sets the pace and the player checks the commands again between two steps.
    pub fn pull(&mut self, out: &mut [Stereo; HOP], eof: bool) -> usize {
        let span = ((HOP + OVERLAP) as f64 * self.pitch).ceil() as usize + 1;
        let keep = span + 2 * SEARCH;
        let discard = (self.center as usize)
            .saturating_sub(keep)
            .min(self.data.len());
        self.data.drain(..discard);
        self.center -= discard as f64;
        let available = (self.total as f64 / self.speed).round() as u64;
        let n = available.saturating_sub(self.emitted).min(HOP as u64) as usize;
        if n == 0
            || (!eof && (n < HOP || self.center + (span + SEARCH) as f64 > self.data.len() as f64))
        {
            return 0;
        }
        let max_start = self.data.len().saturating_sub(span);
        let start = match &self.tail {
            Some(tail) if self.advance != self.pitch => self.best(tail, max_start),
            _ => self.center,
        };
        for (i, pair) in out[..n].iter_mut().enumerate() {
            *pair = self.sample(start + self.pitch * i as f64);
            if i < OVERLAP
                && let Some(tail) = &self.tail
            {
                let t = i as f32 / OVERLAP as f32;
                for ch in 0..2 {
                    pair[ch] = tail[i][ch] + (pair[ch] - tail[i][ch]) * t;
                }
            }
        }
        if self.advance != self.pitch {
            let mut tail = self
                .tail
                .take()
                .unwrap_or_else(|| Box::new([[0.; 2]; OVERLAP]));
            for (i, pair) in tail.iter_mut().enumerate() {
                *pair = self.sample(start + self.pitch * (HOP + i) as f64);
            }
            self.tail = Some(tail);
        }
        self.emitted += n as u64;
        self.center += self.advance * n as f64;
        n
    }
}
