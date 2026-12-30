use super::*;
use ruaac::{AacDecoder, AudioSpecificConfig, ChannelPosition};
use rusty_vorbis::decode::Decoder as Vorbis;
use std::io::Result;

const MAX_CHANNELS: usize = 16;
const MAX_ASC: usize = 8;
const AAC_SAMPLES: usize = ruaac::MAX_CHANNELS * ruaac::FRAME_LENGTH * 2;
const MAX_ERRORS: usize = 32;

pub(super) struct Aac {
    config: AudioSpecificConfig,
    decoder: Option<AacDecoder>,
    planar: Vec<f32>,
    pcm: Vec<f32>,
    format: Format,
    errors: usize,
    used: usize,
}
impl Aac {
    pub(super) fn new(config: AudioSpecificConfig) -> Self {
        let format = Format {
            sample_rate: config.output_sample_rate(),
            channels: config.channels() as u8,
        };
        Self {
            config,
            decoder: None,
            planar: vec![0.; AAC_SAMPLES],
            pcm: vec![0.; AAC_SAMPLES],
            format,
            errors: 0,
            used: 0,
        }
    }
    pub(super) fn config(data: &[u8], rate: u32, channels: u8) -> Result<Self> {
        if data.len() > MAX_ASC {
            return Err(java(
                "java.lang.IllegalArgumentException: Cannot process a header larger than size 8",
            ));
        }
        let config = AudioSpecificConfig::parse(data)
            .or_else(|_| AudioSpecificConfig::lc(rate, channels))
            .map_err(|_| state("Native library failed to detect stream info."))?;
        Ok(Self::new(config))
    }
    #[cfg(feature = "he-aac")]
    fn detect(
        &self,
        packet: &[u8],
    ) -> std::result::Result<AudioSpecificConfig, ruaac::ConfigError> {
        self.config.detect_sbr([packet])
    }
    /// Without HE-AAC, a stream that uses it plays its AAC-LC core, without the highs.
    #[cfg(not(feature = "he-aac"))]
    fn detect(&self, _: &[u8]) -> std::result::Result<AudioSpecificConfig, ruaac::ConfigError> {
        match self.config.sbr() {
            ruaac::SbrSignal::Present { .. } => AudioSpecificConfig::lc(
                self.config.sample_rate(),
                self.config.channel_configuration(),
            ),
            _ => Ok(self.config.clone()),
        }
    }
    pub(super) fn reset(&mut self) {
        self.decoder = None;
        self.used = 0;
        self.errors = 0
    }
    pub(super) fn format(&self) -> Format {
        self.format
    }
    pub(super) fn decode(&mut self, packet: &[u8]) -> Result<bool> {
        // An initial ID_END carries no audio element. FDK rejects it at format
        // detection whereas ruaac fills the channels with silence.
        if self.used == 0 && packet.first().is_some_and(|b| b >> 5 == 7) {
            return Err(state("Expected decoding to halt, got: 5"));
        }
        if self.decoder.is_none() {
            let cfg = self
                .detect(packet)
                .map_err(|_| state("Native library failed to detect stream info."))?;
            self.decoder = Some(
                AacDecoder::new(&cfg)
                    .map_err(|_| state("Native library failed to detect stream info."))?,
            );
            self.config = cfg;
        }
        let decoder = self.decoder.as_mut().ok_or_else(invalid)?;
        let frame = match decoder.decode(packet, &mut self.planar) {
            Ok(frame) => frame,
            Err(_) if self.used == 0 => return Err(state("Expected decoding to halt, got: 16386")),
            Err(_) => {
                self.errors += 1;
                if self.errors > MAX_ERRORS {
                    return Err(state("Error from decoder 16386"));
                }
                self.decoder = None;
                return Ok(false);
            }
        };
        self.errors = 0;
        let n = frame.channels;
        require((1..=MAX_CHANNELS).contains(&n) && frame.samples <= self.pcm.len() / n)?;
        self.format = Format {
            sample_rate: frame.sample_rate,
            channels: n as u8,
        };
        self.used = n * frame.samples;
        let layout = decoder.channel_layout();
        let mut order = std::array::from_fn::<_, MAX_CHANNELS, _>(|i| i);
        // AAC places the center before the left/right pair.
        if n > 2
            && layout.starts_with(&[
                ChannelPosition::FrontCenter,
                ChannelPosition::FrontLeft,
                ChannelPosition::FrontRight,
            ])
        {
            order[..3].rotate_left(1);
            if let Some(lfe) = layout.iter().position(|&p| p == ChannelPosition::Lfe)
                && lfe > 3
                && lfe < n
            {
                order[3..=lfe].rotate_right(1);
            }
        }
        for (i, dst) in self.pcm[..self.used].chunks_exact_mut(n).enumerate() {
            for (p, &ch) in dst.iter_mut().zip(&order) {
                *p = self.planar[ch * frame.samples + i]
            }
        }
        Ok(self.used != 0)
    }
    pub(super) fn output(&self) -> Block<'_> {
        Block::F32(&self.pcm[..self.used])
    }
}

pub(super) enum Codec {
    Opus(Format),
    InvalidVorbis(Format),
    Vorbis {
        decoder: Box<Vorbis>,
        pcm: Vec<f32>,
        used: usize,
    },
    Aac(Box<Aac>),
    Flac(flac::Decoder),
}
/// An encoder declares a few thousand.
const MAX_ENTRIES: u64 = 1 << 18;
/// Codebook entries of a Vorbis header. rusty_vorbis accepts 2^22 of them, which an ordered
/// book announces in ten bytes, for 650 ms of computation and 140 MiB. `None` when the header is
/// truncated or wrong: the decoder then stops at the same place.
fn codebook_entries(setup: &[u8]) -> Option<u64> {
    let mut at = 7 * 8;
    let mut total = 0;
    let read = |at: &mut usize, width: u32| {
        (0..width).try_fold(0, |value, i| {
            let bit = setup.get(*at / 8)? >> (*at % 8) & 1;
            *at += 1;
            Some(value | u64::from(bit) << i)
        })
    };
    for _ in 0..=read(&mut at, 8)? {
        read(&mut at, 24)?;
        let dim = read(&mut at, 16)?;
        let entries = read(&mut at, 24)?;
        total += entries;
        if total > MAX_ENTRIES {
            break;
        }
        if read(&mut at, 1)? == 1 {
            read(&mut at, 5)?;
            let mut left = entries;
            while left > 0 {
                left = left.checked_sub(read(&mut at, 64 - left.leading_zeros())?)?;
            }
        } else {
            let sparse = read(&mut at, 1)? == 1;
            for _ in 0..entries {
                if !sparse || read(&mut at, 1)? == 1 {
                    read(&mut at, 5)?;
                }
            }
        }
        let lookup = read(&mut at, 4)?;
        if lookup > 0 {
            read(&mut at, 64)?;
            let width = read(&mut at, 4)? + 1;
            read(&mut at, 1)?;
            let values = if lookup > 1 {
                entries * dim
            } else if dim > 0 {
                let fits = |n: &u64| n.checked_pow(dim as u32).is_some_and(|p| p <= entries);
                (1..).take_while(fits).count() as u64
            } else {
                return None;
            };
            at = at.checked_add((values * width) as usize)?;
        }
    }
    Some(total)
}
impl Codec {
    pub(super) fn vorbis(id: &[u8], comments: &[u8], setup: &[u8]) -> Result<Self> {
        require(
            id.get(11)
                .is_some_and(|&ch| (1..=MAX_CHANNELS).contains(&(ch as usize))),
        )?;
        // COD-004: the native decoder reports the header rejection
        // only at the first audio packet.
        let few = codebook_entries(setup).is_none_or(|n| n <= MAX_ENTRIES);
        let Some(decoder) = few.then(|| Vorbis::new(id, comments, setup).ok()).flatten() else {
            return Ok(Self::InvalidVorbis(Format {
                channels: id[11],
                sample_rate: le32(&mut id.get(12..).ok_or_else(invalid)?)?,
            }));
        };
        let pcm = vec![0.; decoder.channels() * decoder.max_frames_per_packet()];
        Ok(Self::Vorbis {
            decoder: Box::new(decoder),
            pcm,
            used: 0,
        })
    }
    pub(super) fn format(&self) -> Format {
        match self {
            Self::Opus(f) | Self::InvalidVorbis(f) => *f,
            Self::Vorbis { decoder, .. } => Format {
                channels: decoder.channels() as u8,
                sample_rate: decoder.sample_rate(),
            },
            Self::Aac(a) => a.format(),
            Self::Flac(f) => f.format,
        }
    }
    pub(super) fn reset(&mut self) {
        match self {
            Self::Vorbis { decoder, .. } => decoder.reset(),
            Self::Aac(a) => a.reset(),
            _ => {}
        }
    }
    pub(super) fn decode(&mut self, packet: &[u8]) -> Result<bool> {
        match self {
            Self::Opus(f) => {
                if !matches!(f.channels, 1 | 2)
                    || !matches!(f.sample_rate, 8000 | 12000 | 16000 | 24000 | 48000)
                {
                    return Err(state(format!(
                        "Failed to create a decoder instance with sample rate {} and channel count {}",
                        f.sample_rate, f.channels
                    )));
                }
                Ok(opus_samples(packet) > 0)
            }
            Self::Vorbis { decoder, pcm, used } => {
                let frames = decoder
                    .decode_interleaved(packet, pcm)
                    .map_err(|_| state("Passing input failed with error -136."))?;
                let n = decoder.channels();
                require(n != 0 && frames <= pcm.len() / n)?;
                *used = frames * n;
                if matches!(n, 3 | 5..=8) {
                    for frame in pcm[..*used].chunks_exact_mut(n) {
                        frame.swap(1, 2)
                    }
                }
                Ok(*used != 0)
            }
            Self::InvalidVorbis(_) => Err(state("Passing input failed with error -136.")),
            Self::Aac(a) => a.decode(packet),
            Self::Flac(f) => f.frame(&mut &packet[..]),
        }
    }
    pub(super) fn output<'b>(&'b self, packet: &'b [u8]) -> Block<'b> {
        match self {
            Self::Opus(_) => Block::Opus(packet),
            Self::InvalidVorbis(_) => Block::F32(&[]),
            Self::Vorbis { pcm, used, .. } => Block::F32(&pcm[..*used]),
            Self::Aac(a) => a.output(),
            Self::Flac(f) => f.output(),
        }
    }
}

/// A codec alone, without the container framing that would reject almost everything.
#[cfg(fuzzing)]
pub(super) fn fuzz(vorbis: bool, packets: &[&[u8]]) {
    let (codec, packets) = match packets {
        [id, comments, setup, rest @ ..] if vorbis => (Codec::vorbis(id, comments, setup), rest),
        [config, rest @ ..] if !vorbis => (
            Aac::config(config, 48000, 2).map(|a| Codec::Aac(Box::new(a))),
            rest,
        ),
        _ => return,
    };
    let Ok(mut codec) = codec else { return };
    for packet in packets {
        if packet.is_empty() {
            codec.reset();
        }
        if matches!(codec.decode(packet), Ok(true)) {
            crate::check(codec.format(), codec.output(packet));
        }
    }
}

/// Packet duration at 48 kHz, including one-byte DTX frames.
pub(super) fn opus_samples(packet: &[u8]) -> usize {
    let Some(&toc) = packet.first() else { return 0 };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).copied().unwrap_or(0) as usize & 63,
    };
    let size = match toc >> 3 {
        0..=11 => [480, 960, 1920, 2880][(toc >> 3 & 3) as usize],
        12..=15 => 480 << (toc >> 3 & 1),
        _ => 120 << (toc >> 3 & 3),
    };
    if count * size > 5760 { 0 } else { count * size }
}

#[test]
fn opus_duration_includes_dtx_and_rejects_overlong_packets() {
    assert_eq!(opus_samples(&[]), 0);
    assert_eq!(opus_samples(&[0xf8]), 960);
    assert_eq!(opus_samples(&[0xfb]), 0);
    assert_eq!(opus_samples(&[0xfb, 0]), 0);
    assert_eq!(opus_samples(&[0xfb, 6]), 5760);
    assert_eq!(opus_samples(&[0xfb, 7]), 0);
    assert_eq!(opus_samples(&[0x80]), 120);
    assert_eq!(opus_samples(&[0x19]), 5760);
}

#[test]
fn asc_limit() {
    let err = Aac::config(&[0; 9], 48000, 2).err().unwrap();
    assert_eq!(
        err.to_string(),
        "java.lang.IllegalArgumentException: Cannot process a header larger than size 8"
    );
    for n in [2, 5, 8] {
        let config = [0x11, 0x90, 0, 0, 0, 0, 0, 0];
        let decoder = Aac::config(&config[..n], 48000, 2).unwrap();
        assert_eq!(
            decoder.format(),
            Format {
                sample_rate: 48000,
                channels: 2
            }
        );
    }
}

#[test]
fn vorbis_setup_cost_is_bounded() {
    let mut id = b"\x01vorbis\0\0\0\0\x02\x44\xac\0\0".to_vec();
    id.extend([0; 12]);
    id.extend([0xb8, 1]);
    const SYNC: (u64, usize) = (0x564342, 24);
    // The giant book fits in ten bytes, behind two ordinary books.
    let setup = |log: u64| {
        let plain = [SYNC, (1, 16), (2, 24), (0, 2), (0, 10), (0, 4)];
        let table = [
            SYNC,
            (2, 16),
            (4, 24),
            (2, 2),
            (0b11, 6),
            (0b11, 6),
            (0b11, 6),
            (0b11, 6),
        ];
        let values = [(1, 4), (0, 64), (3, 4), (0, 1), (0, 8)];
        let size = log as usize + 1;
        let giant = [
            SYNC,
            (1, 16),
            (1 << log, 24),
            (1, 1),
            (log - 1, 5),
            (1 << log, size),
            (0, 4),
        ];
        let mut b = b"\x05vorbis\x02".to_vec();
        let mut at = 64;
        for (value, width) in plain.into_iter().chain(table).chain(values).chain(giant) {
            for i in 0..width {
                b.resize(at / 8 + 1, 0);
                b[at / 8] |= ((value >> i & 1) as u8) << (at % 8);
                at += 1;
            }
        }
        b
    };
    assert_eq!(codebook_entries(&setup(10)), Some(2 + 4 + (1 << 10)));
    assert!(codebook_entries(&setup(22)).unwrap() > MAX_ENTRIES);
    let start = std::time::Instant::now();
    let codec = Codec::vorbis(&id, b"\x03vorbis\0\0\0\0\0\0\0\0\x01", &setup(22)).unwrap();
    assert!(matches!(codec, Codec::InvalidVorbis(_)));
    assert!(start.elapsed() < std::time::Duration::from_millis(300));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn he_aac_plays_its_core_without_the_feature() {
        // A mono core at 22,050 Hz, doubled by SBR (type 5), then in parametric stereo (type 29).
        for (config, channels) in [([0x2b, 0x8a, 0x08, 0], 1), ([0xeb, 0x8a, 0x08, 0], 2)] {
            let mut aac = Aac::config(&config, 44100, 2).unwrap();
            assert!(aac.decode(&[0, 0, 0, 7]).unwrap());
            let format = aac.format();
            if cfg!(feature = "he-aac") {
                assert_eq!((format.sample_rate, format.channels), (44100, channels));
            } else {
                assert_eq!((format.sample_rate, format.channels), (22050, 1));
            }
        }
    }
}
