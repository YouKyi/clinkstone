use super::*;
use std::io::Result;

const FRAMES: usize = 4096;
const MAX_CHANNELS: usize = 16;
const MAX_PADDING: usize = 32;
const PCM: [u8; 16] = [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113];

pub(super) struct Header {
    format: Format,
    width: usize,
    align: usize,
    start: u64,
    frames: u64,
}
impl Header {
    pub(super) fn duration(&self) -> u64 {
        millis(self.frames, self.format.sample_rate)
    }
}
pub(super) fn header(s: &mut Stream<'_>) -> Result<Header> {
    let b = s.bytes::<12>()?;
    if &b[..4] != b"RIFF" || &b[8..] != b"WAVE" {
        return Err(state("Not a WAV header."));
    }
    let mut format = None;
    for _ in 0..MAX_ELEMENTS {
        let kind = s.bytes::<4>()?;
        let n = le32(s)? as u64;
        let end = s.pos.checked_add(n + (n % 2)).ok_or_else(invalid)?;
        match &kind {
            b"fmt " => {
                require(n >= 16)?;
                let code = u16::from_le_bytes(s.bytes()?);
                let channels = u16::from_le_bytes(s.bytes()?) as usize;
                let sample_rate = le32(s)?;
                s.skip(4)?;
                let align = u16::from_le_bytes(s.bytes()?) as usize;
                let bits = u16::from_le_bytes(s.bytes()?) as usize;
                if code == 65534 {
                    require(n >= 40)?;
                    s.skip(8)?;
                    let guid = s.bytes::<16>()?;
                    if guid != PCM {
                        return Err(state(format!(
                            "Invalid subformat {:?}",
                            guid.map(|x| x as i8)
                        )));
                    }
                } else if code != 1 {
                    return Err(state(format!(
                        "Invalid audio format {code}, must be 1 (PCM) or 65534 (WAVE_FORMAT_EXTENSIBLE)"
                    )));
                }
                if !(1..=MAX_CHANNELS).contains(&channels) {
                    return Err(state(format!("Invalid channel count: {channels}")));
                }
                if !(100..=384000).contains(&sample_rate) {
                    return Err(state(format!("Invalid sample rate: {sample_rate}")));
                }
                if !matches!(bits, 16 | 24 | 32) {
                    return Err(state(format!("Unsupported bits per sample: {bits}")));
                }
                let width = bits / 8;
                let min = width * channels;
                if !(min..=min + MAX_PADDING).contains(&align) {
                    return Err(state(format!("Block align is not valid: {align}")));
                }
                if !align.is_multiple_of(width) {
                    return Err(state(format!(
                        "Block align is not a multiple of bits per sample: {align}"
                    )));
                }
                format = Some((
                    Format {
                        sample_rate,
                        channels: channels as u8,
                    },
                    width,
                    align,
                ));
            }
            b"data" => {
                let (format, width, align) = format.ok_or_else(invalid)?;
                return Ok(Header {
                    format,
                    width,
                    align,
                    start: s.pos,
                    frames: n / align as u64,
                });
            }
            _ => {}
        }
        s.goto(end)?;
    }
    Err(invalid())
}

struct Wav<'a> {
    s: Stream<'a>,
    h: Header,
    remaining: u64,
    raw: Vec<u8>,
    pcm: Vec<i16>,
}
pub(super) fn open(s: Stream<'_>) -> Result<Box<dyn Reader + '_>> {
    let mut s = s;
    let h = header(&mut s)?;
    Ok(Box::new(Wav {
        s,
        remaining: h.frames,
        raw: vec![0; FRAMES * h.align],
        pcm: vec![0; FRAMES * h.format.channels as usize],
        h,
    }))
}
impl Reader for Wav<'_> {
    fn format(&self) -> Format {
        self.h.format
    }
    fn next_block(&mut self) -> std::result::Result<Option<Block<'_>>, TrackError> {
        let frames = self.remaining.min(FRAMES as u64) as usize;
        if frames == 0 {
            return Ok(None);
        }
        let w = self.h.width;
        let channels = self.h.format.channels as usize;
        let padding = self.h.align - w * channels;
        if w != 2 && padding != 0 {
            return Err(decoding(state(format!(
                "Cannot process {}-bit PCM with padding!",
                w * 8
            ))));
        }
        let raw = &mut self.raw[..frames * self.h.align];
        self.s.read_exact(raw).map_err(decoding)?;
        // CNT-029: the 16-bit reader skips only half of the padding.
        let stride = self.h.align - padding / 2;
        let out = &mut self.pcm[..frames * channels];
        for (src, dst) in raw.chunks_exact(stride).zip(out.chunks_exact_mut(channels)) {
            for (p, sample) in src.chunks_exact(w).zip(dst) {
                *sample = i16::from_le_bytes([p[w - 2], p[w - 1]]);
            }
        }
        self.remaining -= frames as u64;
        Ok(Some(Block::I16(out)))
    }
    fn seek(&mut self, ms: u64) -> std::result::Result<u64, TrackError> {
        let index = samples(ms, self.h.format.sample_rate).min(self.h.frames);
        if index < self.h.frames {
            self.s
                .goto(self.h.start + index * self.h.align as u64)
                .map_err(seeking)?
        }
        self.remaining = self.h.frames - index;
        Ok(ms)
    }
}
