use super::*;
use codec::Codec;
use std::io::{ErrorKind, Result};

const PAGE_LIMIT: usize = 65307;
const TAIL: usize = 10240;
const MISSING_END: &str =
    "Cannot load the next track while the previous one has not been consumed.";

#[derive(Clone)]
struct Page {
    laces: [u8; 255],
    next: usize,
    count: usize,
    granule: u64,
    flags: u8,
}
impl Page {
    fn new() -> Self {
        Self {
            laces: [0; 255],
            next: 0,
            count: 0,
            granule: 0,
            flags: 0,
        }
    }
    fn last(&self) -> bool {
        self.flags & 4 != 0
    }
    fn load(&mut self, s: &mut Stream<'_>, signature_read: bool) -> Result<bool> {
        if !signature_read {
            let mut first = [0];
            if s.read(&mut first)? == 0 {
                return Ok(false);
            }
            if first[0] != b'O' || &s.bytes::<3>()? != b"ggS" {
                return Err(state("Stream is not positioned at a page header."));
            }
        }
        let b = s.bytes::<23>()?;
        if b[0] != 0 {
            return Err(state("Unknown OGG stream version."));
        }
        self.flags = b[1];
        self.granule = u64::from_le_bytes(take(&mut &b[2..])?);
        self.next = 0;
        self.count = b[22] as usize;
        s.read_exact(&mut self.laces[..self.count])?;
        Ok(true)
    }
    fn packet(&mut self, s: &mut Stream<'_>, buf: &mut Vec<u8>, limit: usize) -> Result<bool> {
        buf.clear();
        for _ in 0..MAX_ELEMENTS {
            if self.next == self.count {
                if self.last() {
                    return if buf.is_empty() {
                        Ok(false)
                    } else {
                        Err(state("Track finished in the middle of a packet."))
                    };
                }
                if !self.load(s, false)? {
                    return Err(state(if buf.is_empty() {
                        MISSING_END
                    } else {
                        "Stream ended in the middle of a packet."
                    }));
                }
                if self.count == 0 {
                    continue;
                }
            }
            let mut n = 0;
            let mut complete = false;
            while self.next < self.count {
                let segment = self.laces[self.next] as usize;
                self.next += 1;
                n += segment;
                if segment < 255 {
                    complete = true;
                    break;
                }
            }
            let start = buf.len();
            require(start + n <= limit)?;
            buf.resize(start + n, 0);
            s.read_exact(&mut buf[start..]).map_err(|e| {
                if e.kind() == ErrorKind::UnexpectedEof {
                    java(
                        "java.io.EOFException: Underlying stream ended before the end of a packet.",
                    )
                } else {
                    e
                }
            })?;
            if complete {
                return Ok(true);
            }
        }
        Err(invalid())
    }
    fn header(&mut self, s: &mut Stream<'_>, buf: &mut Vec<u8>, message: &str) -> Result<()> {
        if self.packet(s, buf, MAX_METADATA)? {
            Ok(())
        } else {
            Err(state(message))
        }
    }
}

fn last_granule(s: &mut Stream<'_>) -> Result<Option<u64>> {
    let Some(size) = s.size.filter(|_| s.seekable) else {
        return Ok(None);
    };
    for max in [TAIL, PAGE_LIMIT] {
        let n = size.min(max as u64) as usize;
        s.goto(size - n as u64)?;
        let data = sized(s, n, PAGE_LIMIT)?;
        for (i, b) in data.windows(27).enumerate().rev() {
            if !b.starts_with(b"OggS\0") || b[5] & 4 == 0 {
                continue;
            }
            let start = i + 27;
            let Some(laces) = data.get(start..start + b[26] as usize) else {
                continue;
            };
            let len = laces.iter().map(|&v| v as usize).sum::<usize>();
            if start + laces.len() + len <= n {
                return Ok(Some(u64::from_le_bytes(take(&mut &b[6..])?)));
            }
        }
        if n as u64 == size {
            break;
        }
    }
    Ok(None)
}
fn flac_header(
    page: &mut Page,
    s: &mut Stream<'_>,
    id: &[u8],
    mut info: Option<&mut TrackInfo>,
) -> Result<flac::Header> {
    let mut f = flac::Header::read(&mut id.get(9..).ok_or_else(invalid)?)?;
    let mut buf = Vec::new();
    for _ in 0..MAX_ELEMENTS {
        if f.last {
            return Ok(f);
        }
        page.header(s, &mut buf, "Track ended when more metadata was expected.")?;
        f.metadata(&buf, info.as_deref_mut(), true)?;
    }
    Err(invalid())
}
pub(super) fn probe(s: &mut Stream<'_>, mut info: TrackInfo) -> Result<TrackInfo> {
    let mut page = Page::new();
    page.load(s, true)?;
    let mut id = vec![];
    page.header(s, &mut id, "Not enough bytes in packet.")?;
    let mut tags = vec![];
    let rate = if id.starts_with(b"OpusHead") {
        page.header(s, &mut tags, "No OpusTags packet in track.")?;
        if let Some(b) = tags.strip_prefix(b"OpusTags") {
            flac::comments(b, &mut info, true)?
        }
        48000
    } else if id.starts_with(b"\x01vor") {
        page.header(s, &mut tags, "No comments packet in track.")?;
        flac::comments(
            tags.strip_prefix(b"\x03vorbis").ok_or_else(invalid)?,
            &mut info,
            true,
        )?;
        le32(&mut id.get(12..).ok_or_else(invalid)?)?
    } else if id.starts_with(b"\x7fFLA") {
        let h = flac_header(&mut page, s, &id, Some(&mut info))?;
        if h.ms > 0 {
            duration(&mut info, h.ms);
            return Ok(info);
        }
        h.format.sample_rate
    } else {
        return Err(invalid());
    };
    if rate != 0
        && let Some(n) = last_granule(s)?
    {
        duration(&mut info, millis(n, rate))
    }
    Ok(info)
}

fn broken(e: io::Error) -> io::Error {
    io::Error::other(failure(
        e,
        Severity::Suspicious,
        "Stream broke when playing OGG track.",
    ))
}
fn headers(s: &mut Stream<'_>, page: &mut Page) -> Result<Option<Codec>> {
    if !page.load(s, false)? {
        return Ok(None);
    }
    let mut id = vec![];
    page.header(s, &mut id, "Not enough bytes in packet.")?;
    let mut tags = vec![];
    let decoder = if id.starts_with(b"Opus") {
        if !id.starts_with(b"OpusHead") {
            return Err(state("First packet is not an OpusHead."));
        }
        let channels = *id.get(9).ok_or_else(invalid)?;
        page.header(s, &mut tags, "No OpusTags packet in track.")?;
        Codec::Opus(Format {
            sample_rate: 48000,
            channels,
        })
    } else if id.starts_with(b"\x01vor") {
        page.header(s, &mut tags, "No comments packet in track.")?;
        let mut setup = vec![];
        page.header(s, &mut setup, "End of track before header setup header.")
            .map_err(broken)?;
        Codec::vorbis(&id, &tags, &setup)?
    } else if id.starts_with(b"\x7fFLA") {
        Codec::Flac(flac::Decoder::new(&flac_header(page, s, &id, None)?))
    } else {
        return Err(state("Unsupported track in OGG stream."));
    };
    Ok(Some(decoder))
}
struct Ogg<'a> {
    s: Stream<'a>,
    page: Page,
    decoder: Codec,
    buf: Vec<u8>,
    end: bool,
}
pub(super) fn open(mut s: Stream<'_>) -> Result<Box<dyn Reader + '_>> {
    let mut page = Page::new();
    let decoder = headers(&mut s, &mut page)?
        .ok_or_else(|| java("java.io.IOException: Stream terminated before the first packet."))?;
    Ok(Box::new(Ogg {
        s,
        page,
        decoder,
        buf: Vec::with_capacity(PAGE_LIMIT),
        end: false,
    }))
}
impl Ogg<'_> {
    fn advance(&mut self) -> Result<bool> {
        if self.end {
            return Ok(false);
        }
        for _ in 0..MAX_ELEMENTS {
            if self.page.packet(&mut self.s, &mut self.buf, MAX_PACKET)? {
                if self.decoder.decode(&self.buf)? {
                    return Ok(true);
                }
            } else if let Some(decoder) = headers(&mut self.s, &mut self.page).map_err(broken)? {
                self.decoder = decoder;
            } else {
                self.end = true;
                return Ok(false);
            }
        }
        Err(invalid())
    }
    fn jump(&mut self, ms: u64) -> Result<u64> {
        self.s.goto(0)?;
        self.end = false;
        self.decoder = headers(&mut self.s, &mut self.page)?.ok_or_else(invalid)?;
        let rate = self.decoder.format().sample_rate;
        let target = samples(ms, rate);
        // One overlap page for Vorbis. The pages are walked on demand
        // without a table proportional to the file size.
        let mut given = 0;
        let mut previous = None;
        for _ in 0..MAX_ELEMENTS {
            if self.page.next == self.page.count {
                if self.page.last() {
                    self.end = true;
                    return Ok(ms);
                }
                require(self.page.load(&mut self.s, false)?)?;
            }
            if self.page.granule > target && self.page.granule != u64::MAX {
                if let Some((pos, page, granule)) = previous {
                    self.s.goto(pos)?;
                    self.page = page;
                    given = granule;
                }
                return Ok(millis(given, rate));
            }
            if self.page.flags & 1 == 0
                && (matches!(self.decoder, Codec::Vorbis { .. })
                    || self.page.laces[..self.page.count].last() == Some(&255))
            {
                previous = Some((self.s.pos, self.page.clone(), given));
            } else if self.page.flags & 1 == 0 {
                previous = None
            }
            if self.page.granule != u64::MAX {
                given = self.page.granule
            }
            let n = self.page.laces[self.page.next..self.page.count]
                .iter()
                .map(|&v| v as u64)
                .sum();
            self.s.skip(n)?;
            self.page.next = self.page.count;
        }
        Err(invalid())
    }
}
impl Reader for Ogg<'_> {
    fn format(&self) -> Format {
        self.decoder.format()
    }
    fn next_block(&mut self) -> std::result::Result<Option<Block<'_>>, TrackError> {
        Ok(self
            .advance()
            .map_err(decoding)?
            .then(|| self.decoder.output(&self.buf)))
    }
    fn seek(&mut self, ms: u64) -> std::result::Result<u64, TrackError> {
        self.jump(ms).map_err(seeking)
    }
}
