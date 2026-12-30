//! Computations adapted from the LavaDSPX library (Copyright 2023 devoxin, Apache-2.0).
use super::{Stereo, flush};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Dsp {
    pub high: Option<(i32, f32)>,
    pub low: Option<(i32, f32)>,
    pub normalization: Option<(f32, bool)>,
    pub echo: Option<(f32, f32)>,
}

impl Dsp {
    pub fn enabled(mut self) -> Option<Self> {
        let valid = |&(hz, gain): &(i32, f32)| (1..=24000).contains(&hz) && gain > 0.;
        self.low = self.low.filter(valid);
        self.high = self.high.filter(valid);
        self.echo = self.echo.filter(|(seconds, decay)| {
            (1. / 48000. ..=10.).contains(seconds) && (0. ..=1.).contains(decay)
        });
        (self != Self::default()).then_some(self)
    }

    pub(super) fn finite(self) -> bool {
        self.high
            .into_iter()
            .chain(self.low)
            .all(|(_, gain)| gain.is_finite())
            && self.normalization.is_none_or(|(peak, _)| peak.is_finite())
            && self
                .echo
                .is_none_or(|(length, decay)| length.is_finite() && decay.is_finite())
    }
}

struct Pass {
    b: f64,
    middle: f64,
    a1: f64,
    a2: f64,
    gain: f32,
    x: [Stereo; 2],
    y: [Stereo; 2],
}
impl Pass {
    fn new((cutoff, gain): (i32, f32), high: bool) -> Self {
        let (sin, cos) = (std::f64::consts::TAU * f64::from(cutoff) / 48000.).sin_cos();
        let alpha = sin / (2. * 0.707);
        let scale = 1. + alpha;
        let sign = if high { -1. } else { 1. };
        let b = (1. - sign * cos) / 2. / scale;
        Self {
            b,
            middle: sign * 2. * b,
            a1: -2. * cos / scale,
            a2: (1. - alpha) / scale,
            gain,
            x: [[0.; 2]; 2],
            y: [[0.; 2]; 2],
        }
    }
    fn process(&mut self, data: &mut [Stereo]) {
        for pair in data {
            for (c, x) in pair.iter_mut().enumerate() {
                let y = (self.b * f64::from(*x)
                    + self.middle * f64::from(self.x[0][c])
                    + self.b * f64::from(self.x[1][c])
                    - self.a1 * f64::from(self.y[0][c])
                    - self.a2 * f64::from(self.y[1][c])) as f32;
                self.x[1][c] = self.x[0][c];
                self.x[0][c] = *x;
                self.y[1][c] = self.y[0][c];
                self.y[0][c] = y;
                *x = (y * self.gain).clamp(-1., 1.);
            }
        }
        for pair in &mut self.y {
            *pair = pair.map(flush);
        }
    }
}

pub(super) struct Effects {
    high: Option<Pass>,
    low: Option<Pass>,
    peak: f32,
    ring: Vec<Stereo>,
    cursor: usize,
}

impl Effects {
    pub(super) fn new(f: Dsp) -> Self {
        let count = f.echo.map_or(0, |(seconds, _)| (seconds * 48000.) as usize);
        Self {
            high: f.high.map(|p| Pass::new(p, true)),
            low: f.low.map(|p| Pass::new(p, false)),
            peak: 0.,
            ring: vec![[0.; 2]; count],
            cursor: 0,
        }
    }
    pub(super) fn process(&mut self, f: Dsp, data: &mut [Stereo]) {
        if let Some((limit, adaptive)) = f.normalization {
            if !adaptive {
                self.peak = 0.;
            }
            for c in 0..2 {
                for sample in data.iter() {
                    self.peak = self.peak.max(sample[c].abs());
                }
                if self.peak > limit {
                    let scale = self.peak / limit;
                    for sample in data.iter_mut() {
                        sample[c] /= scale;
                    }
                }
            }
        }
        if let Some((_, decay)) = f.echo
            && !self.ring.is_empty()
        {
            for pair in data.iter_mut() {
                let delayed = &mut self.ring[self.cursor];
                for c in 0..2 {
                    pair[c] = flush(pair[c] + delayed[c] * decay);
                }
                *delayed = *pair;
                self.cursor += 1;
                if self.cursor == self.ring.len() {
                    self.cursor = 0;
                }
            }
        }
        if let Some(pass) = &mut self.high {
            pass.process(data);
        }
        if let Some(pass) = &mut self.low {
            pass.process(data);
        }
    }
}

#[test]
fn echo_and_peak() {
    let f = Dsp {
        echo: Some((0.01, 0.5)),
        normalization: Some((0.5, true)),
        ..Dsp::default()
    };
    let mut effects = Effects::new(f);
    let mut data = [[0.; 2]; 961];
    data[0] = [1., 0.];
    effects.process(f, &mut data);
    assert_eq!(data[0], [0.5, 0.]);
    assert!(data[1..480].iter().all(|s| *s == [0.; 2]));
    assert_eq!(data[480], [0.25, 0.]);
    assert_eq!(data[960], [0.125, 0.]);
}
