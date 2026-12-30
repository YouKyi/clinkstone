use super::*;
use codec::Aac;
use std::fmt::Write;
use std::io::{Error, Result};

const MAX_MOVIE: usize = 16 << 20;
const MAX_SAMPLES: usize = 2_000_000;
// Some files have one chunk per sample: about six hours at 44.1 kHz.
const MAX_CHUNKS: usize = 1 << 20;
const MAX_SAMPLE: usize = 65536;
const MAX_FRAGMENT: usize = MAX_METADATA;
type Kind = [u8; 4];

fn atom(r: &mut impl Read) -> Result<(Kind, u64)> {
    let size = be32(r)? as u64;
    let kind = take(r)?;
    let len = match size {
        1 => be64(r)?.checked_sub(16),
        n => n.checked_sub(8),
    }
    .ok_or_else(invalid)?;
    Ok((kind, len))
}
fn next<'a>(b: &mut &'a [u8]) -> Result<(Kind, &'a [u8])> {
    let (kind, n) = atom(b)?;
    Ok((kind, part(b, n as usize)?))
}
fn find<'a>(mut b: &'a [u8], name: &Kind) -> Result<&'a [u8]> {
    while !b.is_empty() {
        let (k, v) = next(&mut b)?;
        if &k == name {
            return Ok(v);
        }
    }
    Err(invalid())
}
fn at(data: &[u8], offset: usize) -> Result<&[u8]> {
    data.get(offset..).ok_or_else(invalid)
}
fn word(data: &[u8], offset: usize) -> Result<u32> {
    be32(&mut at(data, offset)?)
}
fn time_field(data: &[u8]) -> Result<u32> {
    word(data, if byte(&mut &data[..])? == 1 { 20 } else { 12 })
}
fn descriptor<'a>(data: &mut &'a [u8], tag: u8) -> Result<&'a [u8]> {
    require(byte(data)? == tag)?;
    let mut n = 0;
    for _ in 0..4 {
        let b = byte(data)?;
        n = n << 7 | (b & 127) as usize;
        if b & 128 == 0 {
            return part(data, n);
        }
    }
    Err(invalid())
}
fn asc(entry: &[u8]) -> Result<&[u8]> {
    let esds = find(at(entry, 28)?, b"esds")?;
    let es = descriptor(&mut at(esds, 4)?, 3)?;
    let cfg = descriptor(&mut at(es, 3)?, 4)?;
    let config = descriptor(&mut at(cfg, 13)?, 5)?;
    require(config.len() <= 8)?;
    Ok(config)
}
fn tags(moov: &[u8], info: &mut TrackInfo) -> Result<()> {
    let meta = find(find(moov, b"udta")?, b"meta")?;
    let mut list = find(at(meta, 4)?, b"ilst")?;
    while !list.is_empty() {
        let (key, v) = next(&mut list)?;
        if !matches!(&key, b"\xa9nam" | b"\xa9ART") {
            continue;
        }
        let data = find(v, b"data")?;
        if word(data, 0)? == 1 {
            let value = String::from_utf8_lossy(at(data, 8)?).into_owned();
            if &key == b"\xa9nam" {
                info.title = value
            } else {
                info.author = value
            }
        }
    }
    Ok(())
}
fn unsupported(options: &str) -> Error {
    Error::other(TrackError::new(
        Severity::Suspicious,
        format!("The audio codec used in the track is not supported, options:\n{options}"),
    ))
}
#[derive(Default)]
struct Audio {
    id: u32,
    scale: u32,
    rate: u32,
    channels: u8,
    config: Vec<u8>,
}
struct Chunk {
    pos: u64,
    time: u64,
    start: usize,
    end: usize,
}
#[derive(Default)]
struct Movie {
    audio: Audio,
    fragmented: bool,
    duration: Option<u64>,
    chunks: Vec<Chunk>,
    sizes: Vec<u32>,
}
fn table(data: &[u8], width: usize, limit: usize) -> Result<&[u8]> {
    let n = word(data, 4)? as usize;
    require(n <= limit)?;
    part(&mut at(data, 8)?, n * width)
}
impl Movie {
    fn standard(&mut self, stbl: &[u8], probing: bool) -> Result<()> {
        let scale = self.audio.scale;
        let entries = [b"stts", b"stsc", b"stsz", b"stco", b"co64"];
        if !entries.iter().any(|k| find(stbl, k).is_ok()) {
            return Err(if probing {
                refused("MP4 file uses an unsupported format.")
            } else {
                Error::other(TrackError::new(Severity::Suspicious, "Unknown MP4 format."))
            });
        }
        let mut durations = table(find(stbl, b"stts")?, 8, MAX_SAMPLES)?;
        let mut mapping = table(find(stbl, b"stsc")?, 12, MAX_CHUNKS)?;
        let sizes = find(stbl, b"stsz")?;
        let fixed = word(sizes, 4)?;
        let count = word(sizes, 8)? as usize;
        require(count <= MAX_SAMPLES && scale > 0)?;
        if fixed != 0 {
            require(fixed as usize <= MAX_SAMPLE)?;
            self.sizes.resize(count, fixed)
        } else {
            let mut raw = part(&mut at(sizes, 12)?, count * 4)?;
            self.sizes.reserve(count);
            while !raw.is_empty() {
                let size = be32(&mut raw)?;
                require(size as usize <= MAX_SAMPLE)?;
                self.sizes.push(size);
            }
        }
        let (mut offsets, width) = if let Ok(b) = find(stbl, b"stco") {
            (table(b, 4, MAX_CHUNKS)?, 4)
        } else {
            (table(find(stbl, b"co64")?, 8, MAX_CHUNKS)?, 8)
        };
        let mut tick = 0u64;
        let mut index = 0;
        let mut samples = 0;
        let mut until = 0;
        let mut delta = 0;
        while !offsets.is_empty() {
            let chunk = self.chunks.len() + 1;
            if !mapping.is_empty() && word(mapping, 0)? as usize == chunk {
                samples = word(mapping, 4)? as usize;
                part(&mut mapping, 12)?;
            }
            require(samples > 0 && index + samples <= count)?;
            let pos = if width == 4 {
                be32(&mut offsets)? as u64
            } else {
                be64(&mut offsets)?
            };
            self.chunks.push(Chunk {
                pos,
                time: tick,
                start: index,
                end: index + samples,
            });
            for _ in 0..samples {
                // CNT-053: the lavaplayer counter is absolute, even at the third entry.
                if index >= until && (!durations.is_empty() || index == 0) {
                    until = be32(&mut durations)? as usize;
                    delta = be32(&mut durations)? as u64;
                }
                tick += delta;
                index += 1;
            }
        }
        require(index == count)?;
        self.duration = Some(millis(tick, scale));
        Ok(())
    }
    fn parse(mut data: &[u8], probing: bool) -> Result<Self> {
        let mut movie = Self {
            fragmented: find(data, b"mvex").and_then(|b| find(b, b"trex")).is_ok(),
            ..Self::default()
        };
        let mut options = String::new();
        while !data.is_empty() {
            let (kind, t) = next(&mut data)?;
            if &kind != b"trak" {
                continue;
            }
            let mdia = find(t, b"mdia")?;
            let handler = part(&mut at(find(mdia, b"hdlr")?, 8)?, 4)?;
            let stbl = find(find(mdia, b"minf")?, b"stbl")?;
            let stsd = find(stbl, b"stsd")?;
            if word(stsd, 4)? == 0 {
                continue;
            }
            let (codec, entry) = next(&mut at(stsd, 8)?)?;
            if handler != b"soun" || &codec != b"mp4a" {
                require(options.len() < MAX_PACKET)?;
                let _ = writeln!(
                    options,
                    "{}|{}",
                    String::from_utf8_lossy(handler),
                    String::from_utf8_lossy(&codec)
                );
                continue;
            }
            let version = word(entry, 8)? >> 16;
            let (rate, channels) = if version == 2 {
                (
                    f64::from_bits(be64(&mut at(entry, 32)?)?) as u32,
                    word(entry, 40)?,
                )
            } else {
                (word(entry, 24)? >> 16, word(entry, 16)? >> 16)
            };
            let config = if version == 0 {
                asc(entry).unwrap_or_default().to_vec()
            } else {
                vec![]
            };
            movie.audio = Audio {
                id: time_field(find(t, b"tkhd")?)?,
                scale: time_field(find(mdia, b"mdhd")?)?,
                rate,
                channels: u8::try_from(channels).map_err(|_| invalid())?,
                config,
            };
            if !movie.fragmented {
                movie.standard(stbl, probing)?
            }
            return Ok(movie);
        }
        Err(if probing {
            refused("No supported audio format in the MP4 file.")
        } else {
            unsupported(&options)
        })
    }
    fn sidx(&mut self, b: &[u8], mut pos: u64) -> Result<()> {
        let scale = word(b, 8)?;
        require(scale > 0)?;
        self.audio.scale = scale;
        let mut a = at(b, if b[0] == 0 { 22 } else { 30 })?;
        let n = u16::from_be_bytes(take(&mut a)?) as usize;
        let mut tick = 0u64;
        for _ in 0..n {
            self.chunks.push(Chunk {
                pos,
                time: tick,
                start: 0,
                end: 0,
            });
            pos = pos
                .checked_add((be32(&mut a)? & 0x7fffffff) as u64)
                .ok_or_else(invalid)?;
            tick += be32(&mut a)? as u64;
            part(&mut a, 4)?;
        }
        self.duration = Some(millis(tick, scale));
        Ok(())
    }
    fn fragment(&mut self, mut b: &[u8], start: u64) -> Result<(u64, u64)> {
        while !b.is_empty() {
            let (kind, mut traf) = next(&mut b)?;
            if &kind != b"traf" {
                continue;
            }
            let mut h = find(traf, b"tfhd")?;
            let flags = be32(&mut h)?;
            if be32(&mut h)? != self.audio.id {
                continue;
            }
            for (mask, len) in [(1, 8), (2, 4), (8, 4)] {
                if flags & mask != 0 {
                    part(&mut h, len)?;
                }
            }
            let default = if flags & 16 != 0 {
                Some(be32(&mut h)?)
            } else {
                None
            };
            let mut tick = 0;
            let mut trun = None;
            while !traf.is_empty() {
                let (id, mut data) = next(&mut traf)?;
                match &id {
                    b"tfdt" => {
                        let v = be32(&mut data)? >> 24;
                        tick = if v == 1 {
                            be64(&mut data)?
                        } else {
                            be32(&mut data)? as u64
                        }
                    }
                    b"trun" => trun = Some(data),
                    _ => {}
                }
            }
            let mut run = trun.ok_or_else(invalid)?;
            let flags = be32(&mut run)?;
            let count = be32(&mut run)? as usize;
            require(count <= MAX_CHUNKS && flags & 1 != 0)?;
            let pos = start
                .checked_add_signed(be32(&mut run)? as i32 as i64)
                .ok_or_else(invalid)?;
            if flags & 4 != 0 {
                part(&mut run, 4)?;
            }
            self.sizes.clear();
            self.sizes.reserve(count);
            for _ in 0..count {
                if flags & 256 != 0 {
                    part(&mut run, 4)?;
                }
                let size = if flags & 512 != 0 {
                    be32(&mut run)?
                } else {
                    default.ok_or_else(|| java(
                        r#"java.lang.NullPointerException: Cannot read the array length because "fragment.sampleSizes" is null"#,
                    ))?
                };
                require(size as usize <= MAX_SAMPLE)?;
                self.sizes.push(size);
                if flags & 1024 != 0 {
                    part(&mut run, 4)?;
                }
                if flags & 2048 != 0 {
                    part(&mut run, 4)?;
                }
            }
            return Ok((pos, millis(tick, self.audio.scale)));
        }
        Err(java(
            r#"java.lang.NullPointerException: Cannot read field "baseTimecode" because "fragment" is null"#,
        ))
    }
}
fn header(
    s: &mut Stream<'_>,
    mut info: Option<&mut TrackInfo>,
) -> Result<(Movie, Option<(u64, u64)>)> {
    // Only the probe requires ftyp at the start. Playback by probeInfo walks
    // the boxes directly, even if the content has changed since loading.
    if info.is_some() {
        let (kind, n) = atom(s)?;
        require(&kind == b"ftyp" && n < 248)?;
        s.skip(n)?;
    }
    let mut movie = None;
    let mut pending = None;
    for _ in 0..MAX_ELEMENTS {
        if s.size.is_some_and(|size| s.pos >= size) {
            break;
        }
        let start = s.pos;
        let (kind, n) = match atom(s) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && s.pos == start => break,
            a => a?,
        };
        match &kind {
            b"moov" => {
                let data = sized(s, n as usize, MAX_MOVIE)?;
                if let Some(t) = info.as_deref_mut() {
                    let _ = tags(&data, t);
                }
                let m = Movie::parse(&data, info.is_some())?;
                let fragmented = m.fragmented;
                movie = Some(m);
                if !fragmented {
                    break;
                }
            }
            b"sidx" if movie.is_some() => {
                let data = sized(s, n as usize, MAX_METADATA)?;
                movie.as_mut().ok_or_else(invalid)?.sidx(&data, s.pos)?;
                break;
            }
            b"moof" if movie.is_some() => {
                // Keep the first fragment, even without sidx and on an input that cannot seek backward.
                pending = Some((start, n));
                break;
            }
            b"free" | b"emsg" | b"mdat" if movie.is_some() => {
                s.skip(n)?;
                break;
            }
            _ => s.skip(n)?,
        }
    }
    Ok((
        movie.ok_or_else(|| {
            if info.is_some() {
                invalid()
            } else {
                unsupported("")
            }
        })?,
        pending,
    ))
}
pub(super) fn probe(s: &mut Stream<'_>, info: &mut TrackInfo) -> Result<()> {
    let (movie, _) = header(s, Some(info))?;
    if let Some(ms) = movie.duration {
        duration(info, ms)
    }
    Ok(())
}
struct Mp4<'a> {
    s: Stream<'a>,
    movie: Movie,
    aac: Aac,
    chunk: usize,
    sample: usize,
    end: usize,
    pending: Option<(u64, u64)>,
    next_atom: Option<u64>,
    packet: Vec<u8>,
    moof: Vec<u8>,
}
pub(super) fn open(mut s: Stream<'_>) -> Result<Box<dyn Reader + '_>> {
    let (movie, pending) = header(&mut s, None)?;
    let a = &movie.audio;
    let aac = Aac::config(&a.config, a.rate, a.channels).map_err(|e| {
        Error::other(failure(
            e,
            Severity::Fault,
            "Something went wrong when loading an MP4 format track.",
        ))
    })?;
    Ok(Box::new(Mp4 {
        s,
        movie,
        aac,
        chunk: 0,
        sample: 0,
        end: 0,
        pending,
        next_atom: None,
        packet: Vec::with_capacity(MAX_SAMPLE),
        moof: Vec::with_capacity(65536),
    }))
}
impl Mp4<'_> {
    fn load(&mut self) -> Result<Option<u64>> {
        if !self.movie.fragmented {
            let Some(c) = self.movie.chunks.get(self.chunk) else {
                return Ok(None);
            };
            self.s.goto(c.pos)?;
            self.sample = c.start;
            self.end = c.end;
            self.chunk += 1;
            return Ok(Some(millis(c.time, self.movie.audio.scale)));
        }
        if let Some(at) = self.next_atom.take() {
            self.s.goto(at)?
        }
        for _ in 0..MAX_ELEMENTS {
            let (start, n) = if let Some(first) = self.pending.take() {
                first
            } else {
                let pos = self.s.pos;
                if self.s.size.is_some_and(|size| pos >= size) {
                    return Ok(None);
                }
                let (kind, n) = match atom(&mut self.s) {
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && self.s.pos == pos => {
                        return Ok(None);
                    }
                    a => a?,
                };
                if &kind != b"moof" {
                    self.s.skip(n)?;
                    continue;
                }
                (pos, n)
            };
            require(n as usize <= MAX_FRAGMENT)?;
            self.moof.resize(n as usize, 0);
            self.s.read_exact(&mut self.moof)?;
            let (pos, time) = self.movie.fragment(&self.moof, start)?;
            let (kind, len) = atom(&mut self.s)?;
            require(&kind == b"mdat")?;
            let end = self.s.pos.checked_add(len).ok_or_else(invalid)?;
            require(pos >= self.s.pos && pos <= end)?;
            let total: u64 = self.movie.sizes.iter().map(|&v| v as u64).sum();
            require(total <= end - pos)?;
            self.next_atom = Some(end);
            self.s.goto(pos)?;
            self.sample = 0;
            self.end = self.movie.sizes.len();
            return Ok(Some(time));
        }
        Err(invalid())
    }
    fn advance(&mut self) -> Result<bool> {
        for _ in 0..MAX_ELEMENTS {
            if self.sample == self.end {
                if self.load()?.is_none() {
                    return Ok(false);
                }
                if self.sample == self.end {
                    continue;
                }
            }
            let n = self.movie.sizes[self.sample] as usize;
            self.sample += 1;
            self.packet.resize(n, 0);
            let mut done = 0;
            while done < n {
                let read = self.s.read(&mut self.packet[done..])?;
                if read == 0 {
                    return Err(java(format!(
                        "java.io.EOFException: Length to read: {n} actual: {done}"
                    )));
                }
                done += read;
            }
            if n > 0 && self.aac.decode(&self.packet)? {
                return Ok(true);
            }
        }
        Err(invalid())
    }
    fn jump(&mut self, ms: u64) -> Result<u64> {
        let m = &self.movie;
        let duration = m.duration.ok_or_else(invalid)?;
        let tick = samples(ms, m.audio.scale);
        let i = m
            .chunks
            .partition_point(|c| c.time <= tick)
            .saturating_sub(1);
        self.aac.reset();
        self.sample = 0;
        self.end = 0;
        if m.fragmented {
            self.next_atom = None;
            self.pending = None;
            self.s.goto(m.chunks.get(i).ok_or_else(invalid)?.pos)?;
            Ok(self.load()?.unwrap_or(duration))
        } else if ms >= duration {
            self.chunk = m.chunks.len();
            Ok(duration)
        } else {
            self.chunk = i;
            Ok(millis(
                m.chunks.get(i).ok_or_else(invalid)?.time,
                m.audio.scale,
            ))
        }
    }
}
impl Reader for Mp4<'_> {
    fn format(&self) -> Format {
        self.aac.format()
    }
    fn duration(&self) -> Option<u64> {
        Some(self.movie.duration.unwrap_or(UNKNOWN_LENGTH as u64))
    }
    fn next_block(&mut self) -> std::result::Result<Option<Block<'_>>, TrackError> {
        Ok(self.advance().map_err(decoding)?.then(|| self.aac.output()))
    }
    fn seek(&mut self, ms: u64) -> std::result::Result<u64, TrackError> {
        self.jump(ms).map_err(seeking)
    }
}
