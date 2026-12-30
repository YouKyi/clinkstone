use super::*;
use codec::{Aac, Codec};
use std::io::Result;
use std::ops::Range;

const CLUSTER: u64 = 0x1f43b675;
const CUES: u64 = 0x1c53bb6b;
const MAX_LACES: usize = 256;
const MAX_TAG_DEPTH: usize = 5;

fn vint(r: &mut impl Read, id: bool) -> Result<(u64, u32)> {
    let first = byte(r)?;
    let n = first.leading_zeros() + 1;
    if n > if id { 4 } else { 8 } {
        return Err(state("More than 4 bytes for length, probably invalid data"));
    }
    let mut v = if id { first } else { first ^ (0x80 >> (n - 1)) } as u64;
    for _ in 1..n {
        v = v << 8 | byte(r)? as u64
    }
    Ok((v, n * 7))
}
fn element(r: &mut impl Read) -> Result<(u64, u64)> {
    let id = vint(r, true)?.0;
    let (size, bits) = vint(r, false)?;
    if size == (1 << bits) - 1 || size > i32::MAX as u64 {
        return Err(state("Current position is beyond this element"));
    }
    Ok((id, size))
}
fn next<'a>(b: &mut &'a [u8]) -> Result<(u64, &'a [u8])> {
    let (id, n) = element(b)?;
    Ok((id, part(b, n as usize)?))
}
fn int(b: &[u8]) -> Result<u64> {
    require(b.len() <= 8)?;
    Ok(b.iter().fold(0, |v, &c| v << 8 | c as u64))
}
fn float(mut b: &[u8]) -> Result<f64> {
    let f = match b.len() {
        4 => f32::from_be_bytes(take(&mut b)?) as f64,
        8 => f64::from_be_bytes(take(&mut b)?),
        _ => return Err(invalid()),
    };
    require(f.is_finite() && f >= 0.)?;
    Ok(f)
}
fn string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}
fn field(mut b: &[u8], id: u64) -> Result<Option<&[u8]>> {
    while !b.is_empty() {
        let (k, v) = next(&mut b)?;
        if k == id {
            return Ok(Some(v));
        }
    }
    Ok(None)
}
fn xiph(b: &mut &[u8]) -> Result<usize> {
    let mut n = 0;
    loop {
        let v = byte(b)?;
        n += v as usize;
        if v != 255 {
            return Ok(n);
        }
    }
}

struct Track {
    number: u64,
    name: String,
    private: Vec<u8>,
    format: Format,
}
fn track(data: &[u8]) -> Result<Option<Track>> {
    if field(data, 0x83)? != Some(&[2][..]) {
        return Ok(None);
    }
    let name = field(data, 0x86)?.unwrap_or_default();
    if !matches!(name, b"A_OPUS" | b"A_VORBIS" | b"A_AAC") {
        return Ok(None);
    }
    let number = int(field(data, 0xd7)?.ok_or_else(invalid)?)?;
    let audio = field(data, 0xe1)?.unwrap_or_default();
    let channels =
        u8::try_from(int(field(audio, 0x9f)?.unwrap_or_default())?).map_err(|_| invalid())?;
    let sample_rate = field(audio, 0xb5)?
        .map(float)
        .transpose()?
        .unwrap_or_default() as u32;
    let private = field(data, 0x63a2)?.unwrap_or_default().to_vec();
    Ok(Some(Track {
        number,
        name: string(name),
        private,
        format: Format {
            sample_rate,
            channels,
        },
    }))
}
impl Track {
    fn decoder(&self) -> Result<Codec> {
        let mut b = self.private.as_slice();
        match self.name.as_str() {
            "A_OPUS" => Ok(Codec::Opus(self.format)),
            "A_VORBIS" => {
                if byte(&mut b)? != 2 {
                    return Err(state("Unexpected lacing count."));
                }
                let a = xiph(&mut b)?;
                let c = xiph(&mut b)?;
                Codec::vorbis(part(&mut b, a)?, part(&mut b, c)?, b)
            }
            "A_AAC" => Ok(Codec::Aac(Box::new(Aac::config(b, 0, 0)?))),
            _ => Err(invalid()),
        }
    }
}

#[derive(Default)]
struct Tags {
    title: Option<String>,
    artist: Option<String>,
    isrc: Option<String>,
}
impl Tags {
    fn parse(&mut self, mut b: &[u8], depth: usize) -> Result<()> {
        require(depth <= MAX_TAG_DEPTH)?;
        let mut name = &[][..];
        while !b.is_empty() {
            let (k, v) = next(&mut b)?;
            match k {
                0x7373 | 0x67c8 => self.parse(v, depth + 1)?,
                0x45a3 => name = v,
                0x4487 if name.eq_ignore_ascii_case(b"title") && self.title.is_none() => {
                    self.title = Some(string(v))
                }
                0x4487 if name.eq_ignore_ascii_case(b"artist") => self.artist = Some(string(v)),
                0x4487 if name.eq_ignore_ascii_case(b"isrc") => self.isrc = Some(string(v)),
                _ => {}
            }
        }
        Ok(())
    }
}
struct Header {
    start: u64,
    end: u64,
    first: u64,
    first_end: u64,
    scale: u64,
    duration: u64,
    track: Track,
    tracks: u64,
    cues_at: Option<u64>,
    points: Vec<(u64, u64)>,
}
impl Header {
    fn cues(&mut self, mut b: &[u8]) -> Result<()> {
        while !b.is_empty() {
            let (id, p) = next(&mut b)?;
            if id != 0xbb {
                continue;
            }
            let Some(time) = field(p, 0xb3)? else {
                continue;
            };
            let Some(pos) = field(p, 0xb7)? else { continue };
            let Some(track) = field(pos, 0xf7)? else {
                continue;
            };
            let number = int(track)?;
            if number > self.tracks {
                return Err(java(format!(
                    "java.lang.ArrayIndexOutOfBoundsException: Index {number} out of bounds for length {}",
                    self.tracks + 1
                )));
            }
            if number == self.track.number
                && let Some(offset) = field(pos, 0xf1)?
            {
                require(self.points.len() < MAX_ELEMENTS)?;
                let at = self.start.checked_add(int(offset)?).ok_or_else(invalid)?;
                require(at < self.end)?;
                self.points.push((self.ms(int(time)?), at))
            }
        }
        Ok(())
    }
    fn ms(&self, ticks: u64) -> u64 {
        ticks.saturating_mul(self.scale) / 1_000_000
    }
}
fn header(s: &mut Stream<'_>, info: Option<&mut TrackInfo>) -> Result<Header> {
    let (id, n) = element(s)?;
    require(id == 0x1a45dfa3)?;
    let ebml = sized(s, n as usize, MAX_METADATA)?;
    require(matches!(field(&ebml, 0x4282)?, Some(b"matroska" | b"webm")))?;
    let (id, size) = element(s)?;
    require(id == 0x18538067)?;
    let start = s.pos;
    let end = start + size;
    let mut scale = 1_000_000;
    let mut ticks = 0.;
    let mut selected: Option<Track> = None;
    let mut tags = Tags::default();
    let mut cues_at = None;
    let mut cues = Vec::new();
    let mut tracks = 0;
    let mut first = end;
    let mut first_end = end;
    for _ in 0..MAX_ELEMENTS {
        if s.pos == end {
            break;
        }
        let at = s.pos;
        let (id, n) = element(s)?;
        require(s.pos + n <= end)?;
        if id == CLUSTER {
            first = at;
            first_end = s.pos + n;
            break;
        }
        if !matches!(id, 0x1549a966 | 0x1654ae6b | 0x1254c367 | 0x114d9b74 | CUES) {
            s.skip(n)?;
            continue;
        }
        let data = sized(s, n as usize, MAX_METADATA)?;
        let mut b = data.as_slice();
        match id {
            0x1549a966 => {
                if let Some(v) = field(b, 0x2ad7b1)? {
                    scale = int(v)?;
                    require(scale > 0)?
                }
                if let Some(v) = field(b, 0x4489)? {
                    ticks = float(v)?
                }
                if tags.title.is_none() {
                    tags.title = field(b, 0x7ba9)?.map(string)
                }
            }
            0x1654ae6b => {
                while !b.is_empty() {
                    let (k, t) = next(&mut b)?;
                    if k == 0xae {
                        tracks += 1;
                        if selected.as_ref().is_none_or(|t| t.name != "A_OPUS")
                            && let Some(t) = track(t)?
                        {
                            selected = Some(t)
                        }
                    }
                }
            }
            0x1254c367 => tags.parse(b, 0)?,
            0x114d9b74 => {
                while !b.is_empty() {
                    let (k, v) = next(&mut b)?;
                    if k == 0x4dbb
                        && field(v, 0x53ab)? == Some(&CUES.to_be_bytes()[4..])
                        && let Some(offset) = field(v, 0x53ac)?
                    {
                        cues_at = start.checked_add(int(offset)?).filter(|&p| p < end)
                    }
                }
            }
            CUES => cues = data,
            _ => {}
        }
    }
    let track = selected.ok_or_else(|| {
        if info.is_some() {
            refused("No supported audio tracks present in the file.")
        } else {
            state("No supported audio tracks in the file.")
        }
    })?;
    let mut h = Header {
        start,
        end,
        first,
        first_end,
        scale,
        duration: (ticks * scale as f64 / 1e6) as u64,
        track,
        tracks,
        cues_at,
        points: vec![],
    };
    if !cues.is_empty() {
        h.cues(&cues)?;
        h.cues_at = None
    }
    if let Some(t) = info {
        if let Some(v) = tags.title.filter(|s| !s.is_empty()) {
            t.title = v
        }
        if let Some(v) = tags.artist.filter(|s| !s.is_empty()) {
            t.author = v
        }
        t.isrc = tags.isrc.filter(|s| !s.is_empty());
        duration(t, h.duration)
    }
    Ok(h)
}
pub(super) fn probe(s: &mut Stream<'_>, info: &mut TrackInfo) -> Result<()> {
    header(s, Some(info)).map(|_| ())
}

fn lace(mut b: &[u8], kind: u8, frames: &mut [usize; MAX_LACES + 1]) -> Result<usize> {
    let full = b.len();
    let count = if kind == 0 {
        1
    } else {
        byte(&mut b)? as usize + 1
    };
    let mut previous = 0usize;
    for (i, size) in frames[..count - 1].iter_mut().enumerate() {
        *size = match kind {
            1 => xiph(&mut b)?,
            2 => {
                require(b.len().is_multiple_of(count))?;
                b.len() / count
            }
            _ => {
                let (v, bits) = vint(&mut b, false)?;
                if i == 0 {
                    v as usize
                } else {
                    let delta = v as i64 - ((1i64 << (bits - 1)) - 1);
                    previous
                        .checked_add_signed(delta as isize)
                        .ok_or_else(invalid)?
                }
            }
        };
        require(*size <= full)?;
        previous = *size;
    }
    let mut start = full - b.len();
    for size in &mut frames[..count - 1] {
        let n = *size;
        *size = start;
        start += n;
        require(start <= full)?;
    }
    frames[count - 1] = start;
    frames[count] = full;
    Ok(count)
}

struct Matroska<'a> {
    s: Stream<'a>,
    h: Header,
    decoder: Codec,
    cluster_end: u64,
    time: u64,
    block: Vec<u8>,
    frames: [usize; MAX_LACES + 1],
    next: usize,
    count: usize,
    payload: usize,
}
pub(super) fn open(mut s: Stream<'_>) -> Result<Box<dyn Reader + '_>> {
    let h = header(&mut s, None)?;
    let decoder = h.track.decoder()?;
    Ok(Box::new(Matroska {
        s,
        cluster_end: h.first_end,
        h,
        decoder,
        time: 0,
        block: Vec::with_capacity(65536),
        frames: [0; MAX_LACES + 1],
        next: 0,
        count: 0,
        payload: 0,
    }))
}
impl Matroska<'_> {
    fn load(&mut self, target: u64) -> Result<Option<u64>> {
        for _ in 0..MAX_ELEMENTS {
            if self.s.pos >= self.h.end {
                return Ok(None);
            }
            let outer = self.s.pos >= self.cluster_end;
            let (id, n) = element(&mut self.s)?;
            let end = self.s.pos + n;
            require(end <= if outer { self.h.end } else { self.cluster_end })?;
            if outer {
                if id == CLUSTER {
                    self.cluster_end = end;
                    self.time = 0
                } else {
                    self.s.goto(end)?
                }
                continue;
            }
            if id == 0xe7 {
                require(n <= 8)?;
                let mut b = [0; 8];
                self.s.read_exact(&mut b[8 - n as usize..])?;
                self.time = u64::from_be_bytes(b);
                continue;
            }
            if !matches!(id, 0xa3 | 0xa0) {
                self.s.goto(end)?;
                continue;
            }
            require(n as usize <= MAX_PACKET)?;
            self.block.resize(n as usize, 0);
            self.s.read_exact(&mut self.block)?;
            let mut b = self.block.as_slice();
            let mut offset = 0;
            if id == 0xa0 {
                let mut group = b;
                while !group.is_empty() {
                    let (key, v) = next(&mut group)?;
                    if key == 0xa1 {
                        offset = b.len() - group.len() - v.len();
                        b = v;
                        break;
                    }
                }
                if offset == 0 {
                    continue;
                }
            }
            let len = b.len();
            if vint(&mut b, false)?.0 != self.h.track.number {
                continue;
            }
            let relative = i16::from_be_bytes(take(&mut b)?);
            let Some(time) = self.time.checked_add_signed(relative as i64) else {
                continue;
            };
            let ms = self.h.ms(time);
            if ms < target {
                continue;
            }
            let kind = byte(&mut b)? >> 1 & 3;
            self.payload = offset + len - b.len();
            self.count = lace(b, kind, &mut self.frames)?;
            self.next = 0;
            return Ok(Some(ms));
        }
        Err(invalid())
    }
    fn jump(&mut self, ms: u64) -> Result<u64> {
        if let Some(pos) = self.h.cues_at.take() {
            self.s.goto(pos)?;
            let (id, n) = element(&mut self.s)?;
            if id != CUES {
                return Err(state("The element here should be cue."));
            }
            self.h
                .cues(&sized(&mut self.s, n as usize, MAX_METADATA)?)?;
        }
        let i = self.h.points.partition_point(|(t, _)| *t <= ms);
        let at = self.h.points[..i].last().map_or(self.h.first, |p| p.1);
        self.s.goto(at)?;
        self.cluster_end = at;
        self.count = 0;
        self.next = 0;
        self.decoder.reset();
        Ok(self.load(ms)?.unwrap_or(ms))
    }
    fn advance(&mut self) -> Result<Option<Range<usize>>> {
        for _ in 0..MAX_ELEMENTS {
            if self.next == self.count && self.load(0)?.is_none() {
                return Ok(None);
            }
            let range =
                self.payload + self.frames[self.next]..self.payload + self.frames[self.next + 1];
            self.next += 1;
            if self.decoder.decode(&self.block[range.clone()])? {
                return Ok(Some(range));
            }
        }
        Err(invalid())
    }
}
impl Reader for Matroska<'_> {
    fn format(&self) -> Format {
        self.decoder.format()
    }
    fn duration(&self) -> Option<u64> {
        Some(self.h.duration)
    }
    fn next_block(&mut self) -> std::result::Result<Option<Block<'_>>, TrackError> {
        Ok(self
            .advance()
            .map_err(decoding)?
            .map(|range| self.decoder.output(&self.block[range])))
    }
    fn seek(&mut self, ms: u64) -> std::result::Result<u64, TrackError> {
        self.jump(ms).map_err(seeking)
    }
}

#[test]
fn laces_split_without_copying_packets() {
    let mut frames = [0; MAX_LACES + 1];
    let mut xiph = vec![2, 255, 0, 255, 45];
    xiph.resize(5 + 255 + 300 + 600, 0);
    assert_eq!(lace(&xiph, 1, &mut frames).unwrap(), 3);
    assert_eq!(frames[..4], [5, 260, 560, 1160]);
    assert_eq!(lace(&[2, 1, 2, 3, 4, 5, 6], 2, &mut frames).unwrap(), 3);
    assert_eq!(frames[..4], [1, 3, 5, 7]);
    assert_eq!(
        lace(&[2, 0x82, 0xbe, 1, 2, 3, 4], 3, &mut frames).unwrap(),
        3
    );
    assert_eq!(frames[..4], [3, 5, 6, 7]);
    assert!(lace(&[1, 255], 1, &mut frames).is_err());
    assert!(lace(&[1, 0], 2, &mut frames).is_err());
    assert!(lace(&[2, 0x81, 0x80], 3, &mut frames).is_err());
}
