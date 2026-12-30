use super::*;
use std::io::{ErrorKind, Result};

const MAX_BLOCK: usize = 65535;
const MAX_FRAME: u64 = 4 << 20;
const MAX_UNARY: u32 = 1 << 22;
const RATES: [i32; 12] = [
    0, 88200, 176400, 192000, 8000, 16000, 22050, 24000, 32000, 44100, 48000, 96000,
];

pub(super) fn comments(mut data: &[u8], info: &mut TrackInfo, isrc: bool) -> Result<()> {
    let vendor = le32(&mut data)? as usize;
    part(&mut data, vendor)?;
    let count = le32(&mut data)? as usize;
    require(count <= MAX_ELEMENTS)?;
    for _ in 0..count {
        let n = le32(&mut data)? as usize;
        let item = part(&mut data, n)?;
        let Some(i) = item.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = &item[..i];
        let value = || String::from_utf8_lossy(&item[i + 1..]).into_owned();
        if key.eq_ignore_ascii_case(b"title") {
            info.title = value()
        }
        if key.eq_ignore_ascii_case(b"artist") {
            info.author = value()
        }
        if isrc && key.eq_ignore_ascii_case(b"isrc") {
            info.isrc = Some(value())
        }
    }
    Ok(())
}

pub(super) struct Header {
    pub(super) format: Format,
    pub(super) ms: u64,
    pub(super) last: bool,
    max: usize,
    bits: u32,
    points: Vec<(u64, u64)>,
}
impl Header {
    pub(super) fn read(r: &mut impl Read) -> Result<Self> {
        if take::<4>(r)? != *b"fLaC" {
            return Err(state("Not a FLAC file"));
        }
        let typ = be32(r)?;
        if typ >> 24 & 127 != 0 {
            return Err(state("Wrong metadata block, should be stream info."));
        }
        if typ & 0xffffff != 34 {
            return Err(state("Invalid stream info block size."));
        }
        let b = take::<34>(r)?;
        let max = u16::from_be_bytes([b[2], b[3]]) as usize;
        let value = be64(&mut &b[10..])?;
        let sample_rate = (value >> 44) as u32;
        let channels = ((value >> 41) & 7) as u8 + 1;
        let bits = ((value >> 36) & 31) as u32 + 1;
        require(sample_rate != 0 && (4..=24).contains(&bits) && (1..=MAX_BLOCK).contains(&max))?;
        Ok(Self {
            format: Format {
                sample_rate,
                channels,
            },
            ms: millis(value & 0xfffffffff, sample_rate),
            last: typ >> 31 != 0,
            max,
            bits,
            points: vec![],
        })
    }
    pub(super) fn metadata(
        &mut self,
        mut b: &[u8],
        info: Option<&mut TrackInfo>,
        ogg: bool,
    ) -> Result<()> {
        let code = be32(&mut b)?;
        self.last = code >> 31 != 0;
        let mut data = part(&mut b, (code & 0xffffff) as usize)?;
        match code >> 24 & 127 {
            3 if !ogg && info.is_none() => {
                require(self.points.len() + data.len() / 18 <= MAX_ELEMENTS)?;
                while data.len() >= 18 {
                    let index = be64(&mut data)?;
                    let offset = be64(&mut data)?;
                    part(&mut data, 2)?;
                    if index != u64::MAX {
                        self.points.push((index, offset))
                    }
                }
            }
            4 => {
                if let Some(t) = info {
                    comments(data, t, ogg)?
                }
            }
            _ => {}
        }
        Ok(())
    }
}
fn header(s: &mut Stream<'_>, mut info: Option<&mut TrackInfo>) -> Result<Header> {
    let mut h = Header::read(s)?;
    for _ in 0..MAX_ELEMENTS {
        if h.last {
            return Ok(h);
        }
        let code = be32(s)?;
        let n = (code & 0xffffff) as usize;
        if matches!(code >> 24 & 127, 3 | 4) {
            require(n <= MAX_METADATA)?;
            let mut data = vec![0; n + 4];
            data[..4].copy_from_slice(&code.to_be_bytes());
            s.read_exact(&mut data[4..])?;
            h.metadata(&data, info.as_deref_mut(), false)?;
        } else {
            h.last = code >> 31 != 0;
            s.skip(n as u64)?;
        }
    }
    Err(invalid())
}
pub(super) fn probe(s: &mut Stream<'_>, info: &mut TrackInfo) -> Result<()> {
    let h = header(s, Some(info))?;
    duration(info, h.ms);
    Ok(())
}

// The CRCs are not part of lavaplayer's acceptance criteria (CNT-062).
struct Bits<R> {
    r: R,
    data: u64,
    left: u32,
}
impl<R: Read> Bits<R> {
    fn take(&mut self, n: u32) -> Result<u32> {
        while self.left < n {
            self.data = self.data << 8 | byte(&mut self.r)? as u64;
            self.left += 8;
        }
        self.left -= n;
        Ok(((self.data >> self.left) & ((1u64 << n) - 1)) as u32)
    }
    fn signed(&mut self, n: u32) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        Ok(((self.take(n)? << (32 - n)) as i32) >> (32 - n))
    }
    fn unary(&mut self) -> Result<u32> {
        let mut count = 0;
        while count <= MAX_UNARY {
            if self.left == 0 {
                self.data = byte(&mut self.r)? as u64;
                self.left = 8;
            }
            let n = (self.data << (64 - self.left))
                .leading_zeros()
                .min(self.left);
            count += n;
            self.left -= n;
            if self.left > 0 {
                self.left -= 1;
                return Ok(count);
            }
        }
        Err(invalid())
    }
    fn residuals(&mut self, dst: &mut [i32], order: usize) -> Result<()> {
        let method = self.take(2)?;
        if method > 1 {
            return Err(state(format!("Invalid residual coding method {method}")));
        }
        let width = 4 + method;
        let count = 1usize << self.take(4)?;
        require(
            dst.len().is_multiple_of(count) && dst.len() / count >= order && count <= dst.len(),
        )?;
        let n = dst.len() / count;
        for (i, p) in dst.chunks_exact_mut(n).enumerate() {
            let rice = self.take(width)?;
            let p = if i == 0 { &mut p[order..] } else { p };
            if rice == (1 << width) - 1 {
                let bits = self.take(5)?;
                for x in p {
                    *x = self.signed(bits)?
                }
            } else {
                for x in p {
                    let q = self.unary()?;
                    require(q <= u32::MAX >> rice)?;
                    let v = (q << rice) | self.take(rice)?;
                    *x = (v >> 1) as i32 ^ -(v as i32 & 1);
                }
            }
        }
        Ok(())
    }
    fn subframe(&mut self, dst: &mut [i32], bits: u32) -> Result<()> {
        if self.take(1)? != 0 {
            return Err(state("Subframe header must start with 0 bit."));
        }
        let kind = self.take(6)?;
        let wasted = if self.take(1)? != 0 {
            self.unary()? + 1
        } else {
            0
        };
        require(wasted < bits)?;
        let bits = bits - wasted;
        match kind {
            0 => dst.fill(self.signed(bits)?),
            1 => {
                for x in &mut *dst {
                    *x = self.signed(bits)?
                }
            }
            8..=12 | 32..=63 => {
                let mut coeff = [0i32; 32];
                let order = if kind < 32 { kind - 8 } else { kind - 31 } as usize;
                require(order <= dst.len())?;
                for x in &mut dst[..order] {
                    *x = self.signed(bits)?
                }
                let shift = if kind < 32 {
                    coeff[..4].copy_from_slice(
                        &[
                            [0; 4],
                            [1, 0, 0, 0],
                            [2, -1, 0, 0],
                            [3, -3, 1, 0],
                            [4, -6, 4, -1],
                        ][order],
                    );
                    0
                } else {
                    let width = self.take(4)? + 1;
                    require(width < 16)?;
                    let shift = self.signed(5)?;
                    for v in &mut coeff[..order] {
                        *v = self.signed(width)?
                    }
                    shift
                };
                self.residuals(dst, order)?;
                for i in order..dst.len() {
                    let sum = coeff[..order]
                        .iter()
                        .zip(dst[i - order..i].iter().rev())
                        .map(|(&a, &b)| a as i64 * b as i64)
                        .sum::<i64>();
                    let prediction = if shift < 0 {
                        sum << -shift
                    } else {
                        sum >> shift
                    };
                    dst[i] = dst[i].wrapping_add(prediction as i32);
                }
            }
            _ => return Err(state("Invalid subframe type.")),
        }
        if wasted > 0 {
            for x in dst {
                *x <<= wasted
            }
        }
        Ok(())
    }
}
pub(super) struct Decoder {
    pub(super) format: Format,
    bits: u32,
    raw: Vec<i32>,
    pcm: Vec<i16>,
    used: usize,
}
impl Decoder {
    pub(super) fn new(h: &Header) -> Self {
        let len = h.max * h.format.channels as usize;
        Self {
            format: h.format,
            bits: h.bits,
            raw: vec![0; len],
            pcm: vec![0; len],
            used: 0,
        }
    }
    pub(super) fn output(&self) -> Block<'_> {
        Block::I16(&self.pcm[..self.used])
    }
    pub(super) fn frame(&mut self, r: &mut impl Read) -> Result<bool> {
        let mut prev = 0;
        for _ in 0..MAX_PACKET {
            let mut b = [0];
            if r.read(&mut b)? == 0 {
                return Ok(false);
            }
            if prev == 255 && b[0] & 254 == 248 {
                return self
                    .body(&mut r.take(MAX_FRAME), b[0] & 1)
                    .map(|()| true)
                    .map_err(|e| {
                        if e.kind() == ErrorKind::UnexpectedEof {
                            java("java.io.EOFException: Bit stream needs more bytes")
                        } else {
                            e
                        }
                    });
            }
            prev = b[0];
        }
        Err(invalid())
    }
    fn body(&mut self, r: &mut impl Read, variable: u8) -> Result<()> {
        let [a, b, index] = take(r)?;
        let ones = index.leading_ones();
        if ones == 1 || ones > 6 + variable as u32 {
            return Err(state(
                "Invalid number of leading ones in UTF encoded integer",
            ));
        }
        for _ in 1..ones {
            if byte(r)? & 192 != 128 {
                return Err(state(
                    "Invalid content of payload byte, first bits must be 1 and 0.",
                ));
            }
        }
        let count = match a >> 4 {
            0 => return Err(state("Invalid value -2147483648 for block size")),
            1 => 192,
            code @ 2..=5 => 576 << (code - 2),
            6 => byte(r)? as usize + 1,
            7 => u16::from_be_bytes(take(r)?) as usize + 1,
            code => 256 << (code - 8),
        };
        let rate = match a & 15 {
            0 => self.format.sample_rate as i32,
            12 => byte(r)? as i32 * 1000,
            13 => u16::from_be_bytes(take(r)?) as i32,
            14 => u16::from_be_bytes(take(r)?) as i32 * 10,
            15 => i32::MIN,
            n => RATES[n as usize],
        };
        let mode = b >> 4;
        let channels = match mode {
            0..=7 => mode as i32 + 1,
            8..=10 => 2,
            _ => i32::MIN,
        };
        let bits = [self.bits as i32, 8, 12, i32::MIN, 16, 20, 24, i32::MIN][(b >> 1 & 7) as usize];
        for (field, got, expected) in [
            ("sample rate", rate, self.format.sample_rate as i32),
            ("channel count", channels, self.format.channels as i32),
            ("bits per sample", bits, self.bits as i32),
        ] {
            if got != expected {
                return Err(state(format!(
                    "Invalid value {got} for {field}, should match value {expected} in stream."
                )));
            }
        }
        byte(r)?;
        let channels = channels as usize;
        self.used = count * channels;
        require(self.used <= self.raw.len())?;
        let mut input = Bits {
            r,
            data: 0,
            left: 0,
        };
        for (ch, buf) in self.raw[..self.used].chunks_exact_mut(count).enumerate() {
            let side = matches!((mode, ch), (8 | 10, 1) | (9, 0));
            input.subframe(buf, self.bits + u32::from(side))?;
        }
        take::<2>(input.r)?;
        for (i, frame) in self.pcm[..self.used].chunks_exact_mut(channels).enumerate() {
            if mode >= 8 {
                let a = self.raw[i] as i64;
                let b = self.raw[count + i] as i64;
                let (l, r) = match mode {
                    8 => (a, a - b),
                    9 => (a + b, b),
                    _ => (a + ((b + 1) >> 1), a - (b >> 1)),
                };
                self.raw[i] = l as i32;
                self.raw[count + i] = r as i32;
            }
            for (ch, v) in frame.iter_mut().enumerate() {
                *v = ((self.raw[ch * count + i] << (32 - self.bits)) >> 16) as i16;
            }
        }
        Ok(())
    }
}
struct Flac<'a> {
    s: Stream<'a>,
    start: u64,
    points: Vec<(u64, u64)>,
    decoder: Decoder,
}
pub(super) fn open(mut s: Stream<'_>) -> Result<Box<dyn Reader + '_>> {
    let h = header(&mut s, None)?;
    let decoder = Decoder::new(&h);
    Ok(Box::new(Flac {
        start: s.pos,
        s,
        points: h.points,
        decoder,
    }))
}
impl Reader for Flac<'_> {
    fn format(&self) -> Format {
        self.decoder.format
    }
    fn next_block(&mut self) -> std::result::Result<Option<Block<'_>>, TrackError> {
        Ok(self
            .decoder
            .frame(&mut self.s)
            .map_err(decoding)?
            .then(|| self.decoder.output()))
    }
    fn seek(&mut self, ms: u64) -> std::result::Result<u64, TrackError> {
        let rate = self.format().sample_rate;
        let target = samples(ms, rate);
        let i = self.points.partition_point(|(n, _)| *n <= target);
        let (sample, pos) = self.points[..i].last().copied().unwrap_or_default();
        self.s
            .goto(
                self.start
                    .checked_add(pos)
                    .ok_or_else(|| seeking(invalid()))?,
            )
            .map_err(seeking)?;
        Ok(millis(sample, rate))
    }
}
