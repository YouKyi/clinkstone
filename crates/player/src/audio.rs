use crate::{
    DECODE, OPEN, Stereo, fault,
    filters::{Chain, Filters},
};
use media::{Block, Format, TrackError};
use opus::{Application, Channels, Decoder, Encoder};
use samplerate::{ConverterType, Samplerate};

pub const MAX_PACKET: usize = 1568;
const RATE: u32 = 48000;
const SAMPLES: usize = 960;
const STEREO: Format = Format {
    sample_rate: RATE,
    channels: 2,
};
pub(crate) type Pcm = [i16; 2 * SAMPLES];
pub(crate) type Result<T> = std::result::Result<T, TrackError>;

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub enum Quality {
    #[default]
    Low,
    Medium,
    High,
}

pub(crate) fn multiplier(v: i32) -> i64 {
    match v {
        100 => 10000,
        0..=150 => (f64::from(v as f32 * 0.0079).tan() as f32 * 10000.) as i64,
        _ => 24621 * i64::from(v) / 150,
    }
}

pub(crate) fn apply_volume(pcm: &mut [i16], from: i32, to: i32) {
    if from == to {
        return;
    }
    let old = multiplier(from);
    let new = multiplier(to);
    for sample in pcm {
        let mut x = i64::from(*sample);
        if old != 0 && old != 10000 {
            x = (x * 10000 / old).clamp(-32768, 32767);
        }
        *sample = (x * new / 10000).clamp(-32768, 32767) as i16;
    }
}

pub(crate) enum Raw<'a> {
    Opus(&'a [u8]),
    Pcm(&'a Pcm),
    // Even the samples discarded after a seek must remain interruptible.
    Checkpoint,
}

pub(crate) fn decoder(channels: u8) -> Result<Decoder> {
    let error = || {
        fault(
            OPEN,
            format!(
                "java.lang.IllegalStateException: Failed to create a decoder instance with sample rate 48000 and channel count {channels}"
            ),
        )
    };
    let layout = match channels {
        1 => Channels::Mono,
        2 => Channels::Stereo,
        _ => return Err(error()),
    };
    Decoder::new(RATE, layout).map_err(|_| error())
}

pub(crate) fn decode(dec: &mut Decoder, packet: &[u8], pcm: &mut [i16]) -> Result<usize> {
    dec.decode(packet, pcm, false).map_err(|e| {
        fault(
            DECODE,
            format!(
                "java.lang.IllegalStateException: Decoding failed with error {}",
                e.code() as i32
            ),
        )
    })
}

pub(crate) fn encode(
    enc: &mut Option<Encoder>,
    config: &crate::Config,
    pcm: &Pcm,
    packet: &mut [u8],
) -> Result<usize> {
    let encoder = match enc {
        Some(e) => e,
        None => {
            let error = |_| {
                fault(
                    OPEN,
                    "java.lang.IllegalStateException: Failed to create an encoder instance",
                )
            };
            let mut e = Encoder::new(RATE, Channels::Stereo, Application::Audio).map_err(error)?;
            e.set_complexity(config.opus_encoding_quality)
                .map_err(error)?;
            if let Some(rate) = config.opus_bitrate {
                e.set_bitrate(opus::Bitrate::Bits(rate)).map_err(error)?;
            }
            enc.insert(e)
        }
    };
    encoder.encode(pcm, packet).map_err(|e| {
        fault(
            DECODE,
            format!(
                "java.lang.IllegalStateException: Encoding failed with error {}",
                e.code() as i32
            ),
        )
    })
}

#[derive(Default)]
struct Linear {
    last: Option<Stereo>,
    phase: u32,
}

impl Linear {
    // libsamplerate primes LOW with the first sample doubled.
    // The phase in units of 1/48000 avoids drift at block boundaries.
    fn process(&mut self, data: &[Stereo], rate: u32, dst: &mut Vec<Stereo>) {
        dst.clear();
        for &pair in data {
            let prev = self.last.replace(pair).unwrap_or(pair);
            while self.phase < RATE {
                let t = f64::from(self.phase) / f64::from(RATE);
                dst.push(std::array::from_fn(|ch| {
                    (f64::from(prev[ch]) + t * f64::from(pair[ch] - prev[ch])) as f32
                }));
                self.phase += rate;
            }
            self.phase -= RATE;
        }
    }
}

enum Converter {
    Linear(Linear, Vec<Stereo>),
    Sinc(Samplerate, u64),
}

impl Converter {
    fn new(rate: u32, quality: Quality) -> Result<Option<Self>> {
        let error = || {
            fault(
                OPEN,
                "java.lang.IllegalStateException: Could not create an instance of sample rate converter.",
            )
        };
        if rate == RATE {
            return Ok(None);
        }
        if !(188..=RATE * 256).contains(&rate) {
            return Err(error());
        }
        let kind = match quality {
            Quality::Low => return Ok(Some(Self::Linear(Linear::default(), Vec::new()))),
            Quality::Medium => ConverterType::SincFastest,
            Quality::High => ConverterType::SincMediumQuality,
        };
        Ok(Some(Self::Sinc(
            Samplerate::new(kind, rate, RATE, 2).map_err(|_| error())?,
            0,
        )))
    }
}

type Sink<'a> = dyn FnMut(u64, Raw<'_>) -> Result<()> + 'a;

struct Assembly {
    pcm: Pcm,
    filled: usize,
    skip: u64,
    time: u64,
}

impl Assembly {
    fn seek(&mut self, requested: u64, provided: u64) {
        self.filled = 0;
        self.skip = requested.saturating_sub(provided).saturating_mul(48);
        self.time = requested.max(provided);
    }

    fn send(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        self.pcm[self.filled..].fill(0);
        sink(self.time, Raw::Pcm(&self.pcm))?;
        self.time = self.time.saturating_add(20);
        self.filled = 0;
        Ok(())
    }

    fn push(&mut self, data: &[i16], sink: &mut Sink<'_>) -> Result<()> {
        let skip = self.skip.min((data.len() / 2) as u64);
        self.skip -= skip;
        let mut data = &data[skip as usize * 2..];
        while !data.is_empty() {
            let n = data.len().min(self.pcm.len() - self.filled);
            self.pcm[self.filled..self.filled + n].copy_from_slice(&data[..n]);
            self.filled += n;
            data = &data[n..];
            if self.filled == self.pcm.len() {
                self.send(sink)?;
            }
        }
        Ok(())
    }

    fn floats(&mut self, data: &[Stereo], sink: &mut Sink<'_>) -> Result<()> {
        let mut pcm = [0; 2 * SAMPLES];
        for chunk in data.as_flattened().chunks(pcm.len()) {
            for (dst, x) in pcm.iter_mut().zip(chunk) {
                *dst = (x * 32768.) as i16;
            }
            self.push(&pcm[..chunk.len()], sink)?;
        }
        Ok(())
    }

    fn drain(
        &mut self,
        chain: &mut Chain,
        eof: bool,
        limit: usize,
        sink: &mut Sink<'_>,
    ) -> Result<()> {
        let mut out = [[0.; 2]; SAMPLES];
        for step in 0..limit {
            let Some(stretch) = &mut chain.stretch else {
                break;
            };
            let n = stretch.pull(&mut out, eof);
            if n == 0 {
                break;
            }
            if step > 0 || self.skip != 0 {
                sink(self.time, Raw::Checkpoint)?;
            }
            chain.after_timescale(&mut out[..n]);
            self.floats(&out[..n], sink)?;
        }
        Ok(())
    }

    fn filtered(
        &mut self,
        chain: &mut Option<Chain>,
        data: &mut [Stereo],
        sink: &mut Sink<'_>,
    ) -> Result<()> {
        if let Some(chain) = chain {
            chain.before_timescale(data);
            if chain.stretch.is_some() {
                for part in data.chunks(SAMPLES) {
                    if let Some(stretch) = &mut chain.stretch {
                        stretch.push(part);
                    }
                    self.drain(chain, false, usize::MAX, sink)?;
                }
                return Ok(());
            }
            chain.after_timescale(data);
        }
        self.floats(data, sink)
    }
}

pub(crate) struct Pipeline {
    quality: Quality,
    // An Opus packet and PCM can announce the same frequency and the same channels.
    format: Option<(Format, bool)>,
    convert: Option<Converter>,
    chain: Option<Chain>,
    decoder: Option<Decoder>,
    decoded: Vec<i16>,
    requested: u64,
    packet_time: u64,
    out: Assembly,
}

impl Pipeline {
    pub fn new(quality: Quality) -> Self {
        Self {
            quality,
            format: None,
            convert: None,
            chain: None,
            decoder: None,
            decoded: Vec::new(),
            requested: 0,
            packet_time: 0,
            out: Assembly {
                pcm: [0; SAMPLES * 2],
                filled: 0,
                skip: 0,
                time: 0,
            },
        }
    }

    pub fn seek(&mut self, requested: u64, provided: u64) {
        // The router keeps its decoder active on seek. Only a new
        // decoder would shift the first timestamp by the packet duration.
        if self.decoder.is_none() {
            self.format = None;
        }
        self.convert = None;
        if let Some(chain) = &mut self.chain {
            chain.seek();
        }
        self.requested = requested;
        self.packet_time = provided;
        self.out.seek(requested, provided);
    }

    pub fn filters(&mut self, f: Filters, free_frames: usize, sink: &mut Sink<'_>) -> Result<()> {
        if let Some(mut chain) = self.chain.take() {
            // A tiny tempo can have years of sound pending.
            // A hot flush does not exceed the free space of the buffer.
            self.out.drain(&mut chain, true, free_frames, sink)?;
        }
        self.replace_filters(f)
    }

    pub fn aligned(&self) -> bool {
        self.out.filled == 0
    }

    pub fn replace_filters(&mut self, f: Filters) -> Result<()> {
        self.chain = if f.active() || !f.is_finite() {
            Some(Chain::new(f)?)
        } else {
            None
        };
        Ok(())
    }

    fn sinc(&mut self, data: &[f32], eof: bool, sink: &mut Sink<'_>) -> Result<()> {
        if let Some(Converter::Sinc(src, owed)) = &mut self.convert {
            let mut out = if eof {
                src.process_last(data)
            } else {
                src.process(data)
            }
            .map_err(|e| {
                fault(
                    DECODE,
                    format!(
                        "java.lang.IllegalStateException: Failed to convert sample rate, error {}.",
                        e.code() as i32
                    ),
                )
            })?;
            // A fraction rounded up too much by the flush must not create
            // a 20 ms frame of silence.
            *owed += (data.len() / 2) as u64 * u64::from(RATE);
            let rate = u64::from(src.from_rate());
            out.truncate(2 * owed.div_ceil(rate) as usize);
            *owed = owed.saturating_sub((out.len() / 2) as u64 * rate);
            self.out
                .filtered(&mut self.chain, out.as_chunks_mut::<2>().0, sink)?;
        }
        Ok(())
    }

    pub fn finish(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        self.sinc(&[], true, sink)?;
        if let Some(chain) = &mut self.chain {
            self.out.drain(chain, true, usize::MAX, sink)?;
        }
        if self.out.filled != 0 {
            self.out.send(sink)?;
        }
        Ok(())
    }

    pub fn process(
        &mut self,
        format: Format,
        block: Block<'_>,
        unity: bool,
        sink: &mut Sink<'_>,
    ) -> Result<()> {
        let channels = usize::from(format.channels);
        if channels == 0 {
            return Err(fault(
                DECODE,
                "java.lang.IllegalArgumentException: Invalid channel count",
            ));
        }
        let opus = matches!(block, Block::Opus(_));
        let changed = self.format.is_some() && self.format != Some((format, opus));
        if self.format != Some((format, opus)) {
            if let Some((_, was_opus)) = self.format {
                self.finish(sink)?;
                // Only the direct passthrough has not advanced the output clock. With
                // timescale, the emitted time can differ from that of the decoder.
                if was_opus && self.decoder.is_none() {
                    self.out.seek(self.requested, self.packet_time);
                } else {
                    self.packet_time = self.out.time.saturating_sub(self.out.skip.div_ceil(48));
                }
                let filters = self.chain.take().map(|chain| chain.settings);
                self.decoder = None;
                self.convert = None;
                if let Some(filters) = filters {
                    self.replace_filters(filters)?;
                }
            }
            self.format = Some((format, opus));
            if !opus {
                self.convert = Converter::new(format.sample_rate, self.quality)?;
            }
        }
        match block {
            Block::Opus(packet) => {
                if packet.is_empty() {
                    return Ok(());
                }
                let Ok(n @ 1..=5760) = opus::packet::get_nb_samples(packet, RATE) else {
                    return Ok(());
                };
                self.packet_time = self.packet_time.saturating_add(n as u64 / 48);
                if n == SAMPLES
                    && format == STEREO
                    && unity
                    && self.chain.is_none()
                    && packet.len() <= MAX_PACKET
                {
                    if self.decoder.take().is_some() && self.out.filled != 0 {
                        self.out.send(sink)?;
                    }
                    if self.packet_time > self.requested {
                        sink(self.packet_time, Raw::Opus(packet))?;
                    }
                    return Ok(());
                }
                // COD-024 dates the first re-encoded packet from its end. On a
                // change, do not count twice a frame still to be skipped.
                if self.decoder.is_none() && (!changed || self.out.skip == 0) {
                    self.out.seek(self.requested, self.packet_time);
                }
                self.opus(packet, format.channels, n, sink)
            }
            Block::I16(data)
                if self.chain.is_none() && format == STEREO && data.len().is_multiple_of(2) =>
            {
                self.out.push(data, sink)
            }
            Block::I16(data) => self.pcm(
                data,
                channels,
                format.sample_rate,
                |x| f32::from(x) / 32768.,
                sink,
            ),
            Block::F32(data) => self.pcm(data, channels, format.sample_rate, |x| x, sink),
        }
    }

    fn opus(
        &mut self,
        packet: &[u8],
        channels: u8,
        samples: usize,
        sink: &mut Sink<'_>,
    ) -> Result<()> {
        let dec = match &mut self.decoder {
            Some(dec) => dec,
            None => self.decoder.insert(decoder(channels)?),
        };
        let mut pcm = std::mem::take(&mut self.decoded);
        pcm.resize(samples * usize::from(channels), 0);
        let n = decode(dec, packet, &mut pcm)? * usize::from(channels);
        let result = if channels == 2 && self.chain.is_none() {
            self.out.push(&pcm[..n], sink)
        } else {
            self.pcm(
                &pcm[..n],
                usize::from(channels),
                RATE,
                |x| f32::from(x) / 32768.,
                sink,
            )
        };
        self.decoded = pcm;
        result
    }

    fn pcm<T: Copy>(
        &mut self,
        data: &[T],
        channels: usize,
        rate: u32,
        to_float: impl Fn(T) -> f32,
        sink: &mut Sink<'_>,
    ) -> Result<()> {
        if !data.len().is_multiple_of(channels) {
            return Err(fault(DECODE, "java.io.EOFException"));
        }
        let mut pairs = [[0.; 2]; SAMPLES];
        let frames = SAMPLES.min((4096_u64 * u64::from(rate) / u64::from(RATE)).max(1) as usize);
        for chunk in data.chunks(channels * frames) {
            let buf = &mut pairs[..chunk.len() / channels];
            for (pair, input) in buf.iter_mut().zip(chunk.chunks_exact(channels)) {
                *pair = [to_float(input[0]), to_float(input[1.min(channels - 1)])];
            }
            match &mut self.convert {
                Some(Converter::Linear(linear, out)) => {
                    linear.process(buf, rate, out);
                    self.out.filtered(&mut self.chain, out, sink)?;
                }
                Some(Converter::Sinc(..)) => self.sinc(buf.as_flattened(), false, sink)?,
                None => self.out.filtered(&mut self.chain, buf, sink)?,
            }
        }
        Ok(())
    }
}

/// A player's blocks go through the same chain as a real track, without thread or pacing.
#[cfg(fuzzing)]
pub(crate) fn fuzz<'a>(
    quality: Quality,
    filters: Filters,
    seek: u64,
    blocks: impl Iterator<Item = (Format, Block<'a>)>,
) {
    let mut encoder = None;
    let mut frames = 0;
    let mut sink = |_: u64, raw: Raw<'_>| {
        match raw {
            Raw::Opus(p) => assert!(!p.is_empty() && p.len() <= MAX_PACKET),
            Raw::Pcm(pcm) => {
                let mut packet = [0; MAX_PACKET];
                let n = encode(
                    &mut encoder,
                    &crate::Config {
                        opus_encoding_quality: 0,
                        ..Default::default()
                    },
                    pcm,
                    &mut packet,
                )?;
                assert!(n <= MAX_PACKET);
                frames += 1;
            }
            Raw::Checkpoint => {}
        }
        // The real player stops when its buffer is full.
        if frames > 100 {
            return Err(fault(DECODE, "end"));
        }
        Ok(())
    };
    let mut line = Pipeline::new(quality);
    if line.replace_filters(filters).is_err() {
        return;
    }
    line.seek(seek, 0);
    for (format, block) in blocks {
        if line.process(format, block, true, &mut sink).is_err() {
            return;
        }
    }
    let _ = line.finish(&mut sink);
}
