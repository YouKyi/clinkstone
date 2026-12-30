//! Server settings and 48 kHz stereo chain. The effect bounds
//! apply when the chain is opened, after the start event.
//! Computations adapted from lavadsp (Copyright 2018–2020 natanbc) and lavaplayer,
//! Apache-2.0, see licenses/lavaplayer-Apache-2.0.txt.

use crate::stretch::Stretch;
use crate::{Stereo, fault};
use media::TrackError;
use std::f64::consts::TAU;
mod dsp;
pub use dsp::Dsp;

// At −600 dBFS, prevent a feedback loop from sustaining
// subnormals on the silence that follows. Cleaning the state at the end of a block
// avoids paying for a test per sample and per band during playback.
fn flush(value: f32) -> f32 {
    if value.abs() < 1e-30 { 0. } else { value }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Filters {
    pub volume: Option<f32>,
    pub equalizer: Option<[f32; 15]>,
    pub karaoke: Option<Karaoke>,
    pub timescale: Option<Timescale>,
    pub tremolo: Option<Modulation>,
    pub vibrato: Option<Modulation>,
    pub distortion: Option<Distortion>,
    pub rotation_hz: Option<f64>,
    pub channel_mix: Option<ChannelMix>,
    pub low_pass: Option<LowPass>,
    pub dsp: Option<Dsp>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Karaoke {
    pub level: f32,
    pub mono_level: f32,
    pub filter_band: f32,
    pub filter_width: f32,
}

impl Default for Karaoke {
    fn default() -> Self {
        Self {
            level: 1.,
            mono_level: 1.,
            filter_band: 220.,
            filter_width: 100.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timescale {
    pub speed: f64,
    pub pitch: f64,
    pub rate: f64,
}

impl Default for Timescale {
    fn default() -> Self {
        Self {
            speed: 1.,
            pitch: 1.,
            rate: 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Modulation {
    pub frequency: f32,
    pub depth: f32,
}

impl Default for Modulation {
    fn default() -> Self {
        Self {
            frequency: 2.,
            depth: 0.5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Distortion {
    pub sin_offset: f32,
    pub sin_scale: f32,
    pub cos_offset: f32,
    pub cos_scale: f32,
    pub tan_offset: f32,
    pub tan_scale: f32,
    pub offset: f32,
    pub scale: f32,
}

impl Default for Distortion {
    fn default() -> Self {
        Self {
            sin_offset: 0.,
            sin_scale: 1.,
            cos_offset: 0.,
            cos_scale: 1.,
            tan_offset: 0.,
            tan_scale: 1.,
            offset: 0.,
            scale: 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChannelMix {
    pub left_to_left: f32,
    pub left_to_right: f32,
    pub right_to_left: f32,
    pub right_to_right: f32,
}

impl Default for ChannelMix {
    fn default() -> Self {
        Self {
            left_to_left: 1.,
            left_to_right: 0.,
            right_to_left: 0.,
            right_to_right: 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LowPass {
    pub smoothing: f32,
}

impl Default for LowPass {
    fn default() -> Self {
        Self { smoothing: 20. }
    }
}

impl Filters {
    /// Builds the gains in the order received. A repeated band overwrites
    /// its old value, without bounding the gain (COD-049).
    pub fn bands(bands: impl IntoIterator<Item = (i32, f32)>) -> Result<[f32; 15], String> {
        let mut gains = [0.; 15];
        for (index, gain) in bands {
            let Some(value) = gains.get_mut(index as usize) else {
                return Err(format!(
                    "Request processing failed: java.lang.ArrayIndexOutOfBoundsException: Index {index} out of bounds for length 15"
                ));
            };
            *value = gain;
        }
        Ok(gains)
    }

    /// To be checked as soon as the numbers of the request are read (FLT-021).
    pub fn is_finite(&self) -> bool {
        let k = self.karaoke.unwrap_or_default();
        let m = self.channel_mix.unwrap_or_default();
        let d = self.distortion.unwrap_or_default();
        let t = self.timescale.unwrap_or_default();
        [
            t.speed,
            t.pitch,
            t.rate,
            self.rotation_hz.unwrap_or_default(),
        ]
        .into_iter()
        .all(f64::is_finite)
            && [
                k.level,
                k.mono_level,
                k.filter_band,
                k.filter_width,
                m.left_to_left,
                m.left_to_right,
                m.right_to_left,
                m.right_to_right,
                d.sin_offset,
                d.sin_scale,
                d.cos_offset,
                d.cos_scale,
                d.tan_offset,
                d.tan_scale,
                d.offset,
                d.scale,
                self.volume.unwrap_or_default(),
                self.low_pass.unwrap_or_default().smoothing,
            ]
            .into_iter()
            .all(f32::is_finite)
            && self.equalizer.iter().flatten().all(|v| v.is_finite())
            && self.dsp.is_none_or(Dsp::finite)
            && [self.tremolo, self.vibrato]
                .into_iter()
                .flatten()
                .all(|m| m.frequency.is_finite() && m.depth.is_finite())
    }

    pub fn active(&self) -> bool {
        self.volume.is_some_and(|v| v != 1.)
            || self.equalizer.is_some_and(|g| g != [0.; 15])
            || self.karaoke.is_some()
            || self.timescale.is_some_and(|s| s != Timescale::default())
            || self.tremolo.is_some_and(|m| m.depth != 0.)
            || self.vibrato.is_some_and(|m| m.depth != 0.)
            || self.distortion.is_some_and(|d| d != Distortion::default())
            || self.rotation_hz.is_some_and(|f| f != 0.)
            || self.channel_mix.is_some_and(|m| m != ChannelMix::default())
            || self.low_pass.is_some_and(|l| l.smoothing > 1.)
            || self.dsp.is_some()
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.is_finite() {
            return Err("Non-finite filter value");
        }
        if !self.active() {
            return Ok(());
        }
        if self.dsp.is_some_and(|d| d.enabled() != Some(d)) {
            return Err("Invalid plugin settings");
        }
        if let Some(v) = self.volume {
            if v < 0. {
                return Err("Volume < 0.0");
            }
            if v > 5. {
                return Err("Volume > 5.0");
            }
        }
        if let Some(t) = self.timescale {
            if t.speed <= 0. {
                return Err("speed <= 0");
            }
            if t.pitch <= 0. {
                return Err("pitch <= 0");
            }
            if t.rate <= 0. {
                return Err("rate <= 0");
            }
        }
        for (m, vibrato) in [(self.tremolo, false), (self.vibrato, true)] {
            if let Some(m) = m {
                if m.frequency <= 0. {
                    return Err("Frequency <= 0");
                }
                if vibrato && m.frequency > 14. {
                    return Err("Frequency > max (14.0)");
                }
                if m.depth <= 0. {
                    return Err("Depth <= 0");
                }
                if m.depth > 1. {
                    return Err("Depth > 1");
                }
            }
        }
        Ok(())
    }
}

pub(crate) struct Chain {
    pub settings: Filters,
    effects: Option<Box<dsp::Effects>>,
    low: Option<Stereo>,
    angle: f64,
    tremolo_phase: f32,
    vibrato: Option<Box<Vibrato>>,
    pub stretch: Option<Stretch>,
    karaoke: Option<Center>,
    equalizer: [Equalizer; 2],
    volume: Option<f32>,
}

impl Chain {
    pub fn seek(&mut self) {
        // Unlike a replacement, a seek keeps the phases,
        // the vibrato delay and the karaoke resonator in the JAR.
        self.low = None;
        self.equalizer = Default::default();
        if self.stretch.is_some() {
            self.stretch = self.settings.timescale.map(Stretch::new);
        }
    }

    pub fn new(f: Filters) -> Result<Self, TrackError> {
        f.validate().map_err(|why| {
            fault(
                crate::OPEN,
                format!("java.lang.IllegalArgumentException: {why}"),
            )
        })?;
        let f = if f.active() { f } else { Filters::default() };
        Ok(Self {
            settings: f,
            effects: f.dsp.map(|d| Box::new(dsp::Effects::new(d))),
            low: None,
            angle: 0.,
            tremolo_phase: 0.,
            vibrato: f.vibrato.map(|m| {
                Box::new(Vibrato {
                    m,
                    phase: 0.,
                    ring: [[0.; 2]; 195],
                    cursor: 0,
                })
            }),
            stretch: f
                .timescale
                .filter(|s| *s != Timescale::default())
                .map(Stretch::new),
            karaoke: f.karaoke.map(Center::new),
            equalizer: Default::default(),
            // VolumePcmAudioFilter short-circuits the tangent around 1.
            volume: f
                .volume
                .filter(|v| (1. - f64::from(*v)).abs() >= 0.02)
                .map(|v| {
                    if v <= 1.5 {
                        (f64::from(v * 0.79).tan() * 10000.) as f32
                    } else {
                        24612. * (v * 100.) / 150.
                    }
                }),
        })
    }

    pub fn before_timescale(&mut self, data: &mut [Stereo]) {
        let f = &self.settings;
        if let (Some(effects), Some(dsp)) = (&mut self.effects, f.dsp) {
            effects.process(dsp, data);
        }
        if let Some(low) = f.low_pass {
            for pair in &mut *data {
                let v = self.low.get_or_insert(*pair);
                for i in 0..2 {
                    v[i] += (pair[i] - v[i]) / low.smoothing;
                }
                *pair = *v;
            }
            if let Some(last) = &mut self.low {
                *last = last.map(flush);
            }
        }
        if let Some(m) = f.channel_mix {
            for pair in &mut *data {
                let [l, r] = *pair;
                *pair = [
                    (m.left_to_left * l + m.right_to_left * r).clamp(-1., 1.),
                    (m.left_to_right * l + m.right_to_right * r).clamp(-1., 1.),
                ];
            }
        }
        if let Some(hz) = f.rotation_hz {
            let step = (hz % 48000.) * TAU / 48000.;
            for [l, r] in &mut *data {
                let sin = self.angle.sin();
                *l *= (1. + sin) as f32 * 0.5;
                *r *= (1. - sin) as f32 * 0.5;
                self.angle += step;
            }
        }
        if let Some(d) = f.distortion {
            for x in data.as_flattened_mut() {
                let sin = d.sin_offset + (*x * d.sin_scale).sin();
                let cos = d.cos_offset + (*x * d.cos_scale).cos();
                let tan = d.tan_offset + (*x * d.tan_scale).tan();
                *x = (d.offset + d.scale * sin * cos * tan).clamp(-1., 1.);
            }
        }
        if let Some(v) = &mut self.vibrato {
            for pair in &mut *data {
                *pair = v.process(*pair);
            }
        }
        if let Some(m) = f.tremolo {
            let step = TAU / 48000. * (f64::from(m.frequency) % 48000.);
            let depth = m.depth * 0.5;
            for [l, r] in data {
                let gain = (1. - depth) + depth * self.tremolo_phase.sin();
                *l *= gain;
                *r *= gain;
                self.tremolo_phase = (f64::from(self.tremolo_phase) + step) as f32;
                if f64::from(self.tremolo_phase) > TAU {
                    self.tremolo_phase = (f64::from(self.tremolo_phase) - TAU) as f32;
                }
            }
        }
    }

    pub fn after_timescale(&mut self, data: &mut [Stereo]) {
        if let Some(k) = &mut self.karaoke {
            for pair in &mut *data {
                *pair = k.process(*pair);
            }
            k.last = flush(k.last);
            k.older = flush(k.older);
        }
        if let Some(gains) = &self.settings.equalizer {
            for pair in &mut *data {
                for (eq, x) in self.equalizer.iter_mut().zip(pair) {
                    *x = eq.process(*x, gains);
                }
            }
            for eq in &mut self.equalizer {
                eq.y1 = eq.y1.map(flush);
                eq.y2 = eq.y2.map(flush);
            }
        }
        if let Some(m) = self.volume {
            for x in data.as_flattened_mut() {
                *x = (*x * m / 10000.).clamp(-1., 1.);
            }
        }
    }
}

struct Center {
    k: Karaoke,
    a: f32,
    b: f32,
    c: f32,
    last: f32,
    older: f32,
}

impl Center {
    fn new(k: Karaoke) -> Self {
        let c = (-TAU * f64::from(k.filter_width) / 48000.).exp() as f32;
        let b = (f64::from(-4. * c / (1. + c)) * (TAU * f64::from(k.filter_band) / 48000.).cos())
            as f32;
        let a = (f64::from(1. - b * b / (4. * c)).sqrt() * f64::from(1. - c)) as f32;
        Self {
            k,
            a,
            b,
            c,
            last: 0.,
            older: 0.,
        }
    }

    fn process(&mut self, [l, r]: Stereo) -> Stereo {
        let y = self.a * ((l + r) * 0.5) - self.b * self.last - self.c * self.older;
        self.older = self.last;
        self.last = y;
        let out = y * self.k.mono_level * self.k.level;
        [l - r * self.k.level + out, r - l * self.k.level + out]
    }
}

struct Vibrato {
    m: Modulation,
    phase: f32,
    ring: [Stereo; 195],
    cursor: usize,
}

impl Vibrato {
    fn process(&mut self, pair: Stereo) -> Stereo {
        let lfo = ((f64::from(self.phase).sin() + 1.) * 0.5) as f32;
        self.phase += std::f32::consts::TAU * self.m.frequency / 48000.;
        if f64::from(self.phase) > TAU {
            self.phase = (f64::from(self.phase) - TAU) as f32;
        }
        let delay = lfo * self.m.depth * 96. + 3.;
        let mut read = self.cursor as f32 - 1. - delay;
        if read < 0. {
            read += 192.;
        }
        // Adding 192 to a slightly negative index can round to 192.
        let i = read as usize % 192;
        let t = read.fract();
        let out = std::array::from_fn(|ch| {
            let [a, b, c, d] = std::array::from_fn(|j| self.ring[i + j][ch]);
            let p = (c - a) * 0.5;
            let q = (a - 2.5 * b) + (2. * c - 0.5 * d);
            let r = 0.5 * (d - a) + 1.5 * (b - c);
            ((r * t + q) * t + p) * t + b
        });
        self.ring[self.cursor] = pair;
        if self.cursor < 3 {
            self.ring[self.cursor + 192] = pair;
        }
        self.cursor = (self.cursor + 1) % 192;
        out
    }
}

#[derive(Default)]
struct Equalizer {
    previous: f32,
    older: f32,
    y1: [f32; 15],
    y2: [f32; 15],
}

impl Equalizer {
    fn process(&mut self, x: f32, gain: &[f32; 15]) -> f32 {
        let delta = x - self.older;
        self.older = self.previous;
        self.previous = x;
        let mut sum = x * 0.25;
        for (i, [beta, alpha, gamma]) in BANDS.iter().enumerate() {
            let y = alpha * delta + gamma * self.y1[i] - beta * self.y2[i];
            self.y2[i] = self.y1[i];
            self.y1[i] = y;
            sum += y * gain[i];
        }
        (4. * sum).clamp(-1., 1.)
    }
}

// Coefficients of lavaplayer 2.2.7 at 48 kHz (COD-047).
#[allow(clippy::excessive_precision)]
const BANDS: [[f32; 3]; 15] = [
    [9.9847546664e-01, 7.6226668143e-04, 1.9984647656e+00],
    [9.9756184654e-01, 1.2190767289e-03, 1.9975344645e+00],
    [9.9616261379e-01, 1.9186931041e-03, 1.9960947369e+00],
    [9.9391578543e-01, 3.0421072865e-03, 1.9937449618e+00],
    [9.9028307215e-01, 4.8584639242e-03, 1.9898465702e+00],
    [9.8485897264e-01, 7.5705136795e-03, 1.9837962543e+00],
    [9.7588512657e-01, 1.2057436715e-02, 1.9731772447e+00],
    [9.6228521814e-01, 1.8857390928e-02, 1.9556164694e+00],
    [9.4080933132e-01, 2.9595334338e-02, 1.9242054384e+00],
    [9.0702059196e-01, 4.6489704022e-02, 1.8653476166e+00],
    [8.5868004289e-01, 7.0659978553e-02, 1.7600401337e+00],
    [7.8409610788e-01, 1.0795194606e-01, 1.5450725522e+00],
    [6.8332861002e-01, 1.5833569499e-01, 1.1426447155e+00],
    [5.5267518228e-01, 2.2366240886e-01, 4.0186190803e-01],
    [4.1811888447e-01, 2.9094055777e-01, -7.0905944223e-01],
];

#[cfg(all(test, target_os = "linux"))]
#[test]
#[ignore = "CPU measurement in release"]
fn silence_cpu() {
    use std::hint::black_box;
    fn cpu() -> i64 {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        t.tv_sec * 1_000_000_000 + t.tv_nsec
    }
    let dsp = |dsp| Filters {
        dsp: Some(dsp),
        ..Default::default()
    };
    for (name, filters) in [
        (
            "high-pass",
            dsp(Dsp {
                high: Some((500, 1.)),
                ..Default::default()
            }),
        ),
        (
            "low-pass",
            dsp(Dsp {
                low: Some((700, 1.)),
                ..Default::default()
            }),
        ),
        (
            "echo",
            dsp(Dsp {
                echo: Some((0.001, 0.9)),
                ..Default::default()
            }),
        ),
        (
            "equalizer",
            Filters {
                equalizer: Some([0.3; 15]),
                ..Default::default()
            },
        ),
        (
            "lowPass",
            Filters {
                low_pass: Some(LowPass::default()),
                ..Default::default()
            },
        ),
        (
            "karaoke",
            Filters {
                karaoke: Some(Karaoke::default()),
                ..Default::default()
            },
        ),
    ] {
        let mut chain = Chain::new(filters).unwrap();
        let mut measure = |block: [Stereo; 960]| {
            let mut run = || {
                let mut data = black_box(block);
                chain.before_timescale(&mut data);
                chain.after_timescale(&mut data);
                black_box(data);
            };
            // Also let the lowest band of the equalizer decay.
            for _ in 0..180 {
                run();
            }
            let mut samples: [i64; 5] = std::array::from_fn(|_| {
                let start = cpu();
                for _ in 0..64 {
                    run();
                }
                (cpu() - start) / 64
            });
            samples.sort_unstable();
            samples[2]
        };
        let sound = measure(std::array::from_fn(|i| {
            [
                ((i * 37 % 199) as f32 - 99.) / 128.,
                ((i * 71 % 157) as f32 - 78.) / 128.,
            ]
        }));
        let silence = measure([[0.; 2]; 960]);
        eprintln!("CPU {name} signal={sound} ns silence={silence} ns");
        assert!(silence <= 2 * sound, "{name}");
    }
}
