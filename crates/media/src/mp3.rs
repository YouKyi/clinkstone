use super::*;
use nanomp3::{DecodeError, Decoder, MAX_SAMPLES_PER_FRAME, VbrTag};
use std::io::Result;

const MAX_FRAME: usize = 1441;
const AFTER_ID3: usize = 2048;
const V1: [u32; 14] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const V2: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

#[derive(Clone, Copy)]
struct Header {
    format: Format,
    samples: u64,
    average: f64,
    length: usize,
}
fn header([a, b, c, d]: [u8; 4]) -> Option<Header> {
    if a != 255 || b & 0xe6 != 0xe2 {
        return None;
    }
    let (scale, table, n) = match b >> 3 & 3 {
        3 => (4, &V1, 1152),
        2 => (2, &V2, 576),
        0 => (1, &V2, 576),
        _ => return None,
    };
    let kbps = *table.get((c as usize >> 4).checked_sub(1)?)?;
    let sample_rate = [11025, 12000, 8000].get((c as usize >> 2) & 3)? * scale;
    let average = (kbps * 1000) as f64 * (n / 8) as f64 / sample_rate as f64;
    let length = average as usize + ((c >> 1) & 1) as usize;
    Some(Header {
        format: Format {
            sample_rate,
            channels: if d >> 6 == 3 { 1 } else { 2 },
        },
        samples: n,
        average,
        length,
    })
}

fn syncsafe(data: &[u8]) -> usize {
    data.iter().fold(0, |v, &b| v << 7 | b as usize)
}
fn text(bytes: &[u8]) -> Option<String> {
    let (&encoding, mut raw) = bytes.split_first()?;
    match encoding {
        0 | 3 => {
            raw = raw.strip_suffix(&[0]).unwrap_or(raw);
            Some(if encoding == 0 {
                raw.iter().copied().map(char::from).collect()
            } else {
                String::from_utf8_lossy(raw).into_owned()
            })
        }
        1 | 2 => {
            raw = raw.strip_suffix(&[0, 0]).unwrap_or(raw);
            let little = encoding == 1 && raw.starts_with(&[255, 254]);
            if encoding == 1 && (little || raw.starts_with(&[254, 255])) {
                raw = &raw[2..]
            }
            let words = raw.as_chunks::<2>().0.iter().map(|p| {
                if little {
                    u16::from_le_bytes(*p)
                } else {
                    u16::from_be_bytes(*p)
                }
            });
            let mut s: String = char::decode_utf16(words)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            if raw.len() % 2 != 0 {
                s.push(char::REPLACEMENT_CHARACTER)
            }
            Some(s)
        }
        _ => None,
    }
}
fn tags(mut data: &[u8], version: u8, flags: u8, info: &mut TrackInfo) -> Result<()> {
    if flags & 64 != 0 {
        let n = syncsafe(data.get(..4).ok_or_else(invalid)?);
        part(&mut data, n)?;
    }
    for _ in 0..MAX_ELEMENTS {
        if data.len() < 10 || data[0] == 0 {
            return Ok(());
        }
        let (id, n, flags) = if version == 2 {
            (part(&mut data, 3)?, syncsafe(part(&mut data, 3)?), 0)
        } else {
            let id = part(&mut data, 4)?;
            let n = if version == 3 {
                be32(&mut data)? as usize
            } else {
                syncsafe(part(&mut data, 4)?)
            };
            (id, n, u16::from_be_bytes(take(&mut data)?))
        };
        let raw = part(&mut data, n)?;
        if flags & 15 != 0 || !matches!(id, b"TIT2" | b"TT2" | b"TPE1" | b"TP1" | b"TSRC") {
            continue;
        }
        require(n > 0)?;
        if let Some(value) = text(raw) {
            match id {
                b"TIT2" | b"TT2" => info.title = value,
                b"TPE1" | b"TP1" => info.author = value,
                _ => info.isrc = Some(value),
            }
        }
    }
    Err(invalid())
}

struct Frame {
    raw: [u8; MAX_FRAME],
    h: Header,
}
impl Frame {
    fn read(
        s: &mut Stream<'_>,
        prefix: &[u8],
        limit: usize,
        expected: Option<Format>,
    ) -> Result<Option<Self>> {
        let mut b = [0; 4];
        b[4 - prefix.len()..].copy_from_slice(prefix);
        for _ in prefix.len()..limit {
            b.rotate_left(1);
            if s.read(&mut b[3..])? == 0 {
                return Ok(None);
            }
            if let Some(h) = header(b)
                && expected.is_none_or(|fmt| fmt == h.format)
            {
                let mut raw = [0; MAX_FRAME];
                raw[..4].copy_from_slice(&b);
                s.read_exact(&mut raw[4..h.length])?;
                return Ok(Some(Self { raw, h }));
            }
        }
        Err(state("Mp3 frame not found."))
    }
    fn first(s: &mut Stream<'_>, mut info: Option<&mut TrackInfo>) -> Result<Self> {
        for i in 0..=2 {
            let prefix = s.bytes::<3>()?;
            if &prefix != b"ID3" {
                let limit = if i == 0 && info.is_some() {
                    SCAN
                } else {
                    AFTER_ID3
                };
                return Self::read(s, &prefix, limit, None)?
                    .ok_or_else(|| state("File ended before the first frame was found."));
            }
            if i == 2 {
                return Err(java(
                    "java.lang.RuntimeException: Read more than 3 IDv3 blocks, file is possibly invalid",
                ));
            }
            let b = s.bytes::<7>()?;
            let n = syncsafe(&b[3..]);
            if !(2..=5).contains(&b[0]) {
                return Self::read(s, &b[4..], AFTER_ID3, None)?.ok_or_else(invalid);
            }
            if let Some(t) = info.as_deref_mut()
                && b[0] != 5
            {
                tags(&sized(s, n, MAX_METADATA)?, b[0], b[2], t)?;
            } else {
                require(n <= MAX_METADATA)?;
                s.skip(n as u64)?;
            }
        }
        Err(invalid())
    }
    fn tag(&self) -> &[u8] {
        &self.raw[36..40]
    }
    /// Mixed block at 8 kHz. nanomp3 0.2 gives it the minimp3 table, longer than its
    /// buffer, and panics. No common encoder produces one.
    fn overflows(&self) -> bool {
        let channels = self.h.format.channels as usize;
        let crc = if self.raw[1] & 1 == 0 { 16 } else { 0 };
        self.h.format.sample_rate == 8000
            && (0..channels).any(|ch| {
                // MPEG 2 information: 8 bits, one per channel, then 63 per channel.
                let at = 32 + crc + 8 + channels + 63 * ch + 38;
                let bit = |i: usize| self.raw[i / 8] >> (7 - i % 8) & 1;
                [bit(at), bit(at + 1), bit(at + 2), bit(at + 3)] == [1, 1, 0, 1]
            })
    }
    fn index(&self, s: &Stream<'_>) -> Index {
        let first = s.pos - self.h.length as u64;
        let count = u32::from_be_bytes(self.raw[44..48].try_into().unwrap_or_default()) as u64;
        let size = u32::from_be_bytes(self.raw[48..52].try_into().unwrap_or_default()) as u64;
        // An interrupted encoder can leave the Xing counters at zero.
        let frames = (self.tag() == b"Xing" && self.raw[43] & 7 == 7 && count > 0 && size > 0)
            .then_some(count);
        let mut toc = [0; 100];
        toc.copy_from_slice(&self.raw[52..152]);
        Index {
            first,
            size,
            toc,
            frames,
            h: self.h,
        }
    }
}
struct Index {
    first: u64,
    size: u64,
    toc: [u8; 100],
    frames: Option<u64>,
    h: Header,
}
impl Index {
    fn count(&self, size: Option<u64>) -> Option<u64> {
        self.frames.or_else(|| {
            size.map(|n| {
                (n.saturating_sub(self.first).saturating_add(8) as f64 / self.h.average) as u64
            })
        })
    }
    fn time(&self, i: u64) -> u64 {
        millis(i.saturating_mul(self.h.samples), self.h.format.sample_rate)
    }
}
pub(super) fn probe(s: &mut Stream<'_>, info: &mut TrackInfo) -> Result<()> {
    let mut f = Frame::first(s, Some(info))?;
    let mut index = f.index(s);
    if index.frames.is_none() && s.size.is_some() {
        for _ in 0..2 {
            if !matches!(f.tag(), b"Info" | b"LAME") {
                break;
            }
            let Some(next) = Frame::read(s, &[], AFTER_ID3, None)? else {
                break;
            };
            f = next;
            index.h = f.h;
        }
    }
    if let Some(n) = index.count(s.size) {
        duration(info, index.time(n))
    }
    Ok(())
}
pub(super) fn open(mut s: Stream<'_>) -> Result<Box<dyn Reader + '_>> {
    let first = Frame::first(&mut s, None)?;
    let index = first.index(&s);
    let tag = VbrTag::parse(&first.raw[..first.h.length]);
    // The LAME extension describes the encoder. Layer III synthesis adds 529 samples.
    let (delay, length) = tag
        .and_then(|t| Some((t.frames?, t.encoder_delay_padding?)))
        .and_then(|(n, (d, p))| {
            let length = (n as u64 * first.h.samples).checked_sub(d as u64 + p as u64)?;
            (length > 0).then_some((d as usize + 529, length))
        })
        .unwrap_or((0, u64::MAX));
    Ok(Box::new(Mp3 {
        s,
        index,
        pending: tag.is_none().then_some(first),
        delay,
        length,
        syncing: false,
        decoder: Decoder::new(),
        pcm: [0; MAX_SAMPLES_PER_FRAME],
    }))
}
struct Mp3<'a> {
    s: Stream<'a>,
    index: Index,
    pending: Option<Frame>,
    delay: usize,
    length: u64,
    syncing: bool,
    decoder: Decoder,
    pcm: [i16; MAX_SAMPLES_PER_FRAME],
}
impl Reader for Mp3<'_> {
    fn format(&self) -> Format {
        self.index.h.format
    }
    fn next_block(&mut self) -> std::result::Result<Option<Block<'_>>, TrackError> {
        for _ in 0..MAX_ELEMENTS {
            let f = if let Some(first) = self.pending.take() {
                first
            } else {
                let Some(f) = Frame::read(&mut self.s, &[], MAX_PACKET, Some(self.index.h.format))
                    .map_err(decoding)?
                else {
                    return Ok(None);
                };
                f
            };
            let decoded = if f.overflows() {
                Err(DecodeError::NoFrame)
            } else {
                self.decoder.decode(&f.raw[..f.h.length], &mut self.pcm).1
            };
            match decoded {
                Ok(frame)
                    if frame.channels.num() == self.index.h.format.channels
                        && frame.samples_produced > 0 =>
                {
                    self.syncing = false;
                    let start = self.delay.min(frame.samples_produced);
                    self.delay -= start;
                    let n = (frame.samples_produced - start).min(self.length as usize);
                    if n == 0 {
                        continue;
                    }
                    self.length -= n as u64;
                    let ch = frame.channels.num() as usize;
                    return Ok(Some(Block::I16(&self.pcm[start * ch..(start + n) * ch])));
                }
                Ok(_) | Err(DecodeError::ReservoirUnavailable(_)) => continue,
                Err(_) if self.syncing => {
                    // A Xing percentile can point to the middle of a frame.
                    self.s
                        .goto(self.s.pos - f.h.length as u64 + 1)
                        .map_err(decoding)?;
                }
                Err(_) => return Err(decoding(state("Decoding failed with error -1"))),
            }
        }
        Err(decoding(invalid()))
    }
    fn seek(&mut self, ms: u64) -> std::result::Result<u64, TrackError> {
        let idx = &self.index;
        let (pos, frame) = if let Some(n) = idx.frames {
            let pct = ms.saturating_mul(100) / idx.time(n).max(1);
            let v = idx.toc.get(pct as usize).ok_or_else(|| {
                seeking(java(format!(
                    "java.lang.ArrayIndexOutOfBoundsException: Index {pct} out of bounds for length 100"
                )))
            })?;
            (
                idx.first.saturating_add(idx.size * (*v as u64) / 256),
                n * pct / 100,
            )
        } else {
            let n = idx.count(self.s.size).ok_or_else(|| seeking(invalid()))?;
            let i = (samples(ms, idx.h.format.sample_rate) / idx.h.samples).min(n);
            (
                idx.first
                    .saturating_add((i as f64 * idx.h.average) as u64)
                    .saturating_sub(8),
                i,
            )
        };
        self.s
            .goto(pos.min(self.s.size.unwrap_or(u64::MAX)))
            .map_err(seeking)?;
        self.pending = None;
        self.delay = 0;
        self.length = u64::MAX;
        self.syncing = true;
        Ok(idx.time(frame))
    }
}

#[test]
fn invalid_xing_counts_do_not_discard_audio() {
    // Silent MPEG-1 stereo frame, 320 kbit/s at 48 kHz, followed by two frames of sound.
    let mut frame = [0; 960];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0xe4, 0]);
    let mut data = frame.repeat(3);
    data[36..40].copy_from_slice(b"Xing");
    data[43] = 15;
    data[156..165].copy_from_slice(b"Lavc58.54");
    for (frames, size, padding) in [(0u32, 0u32, 0u16), (0, 2880, 0), (1, 0, 1152)] {
        data[44..48].copy_from_slice(&frames.to_be_bytes());
        data[48..52].copy_from_slice(&size.to_be_bytes());
        data[178..180].copy_from_slice(&padding.to_be_bytes());
        let stream = || Stream::new(Box::new(Cursor::new(&data)));
        let mut reader = open(stream()).unwrap();
        for _ in 0..2 {
            assert!(
                matches!(reader.next_block().unwrap(), Some(Block::I16(pcm)) if pcm.len() == 2304)
            );
        }
        assert!(reader.next_block().unwrap().is_none());
        let mut s = stream();
        let index = Frame::first(&mut s, None).unwrap().index(&s);
        assert!(index.frames.is_none());
        assert_eq!(index.count(s.size), Some(3));
    }
}

#[test]
fn id3_encodings_remove_only_one_terminator() {
    assert_eq!(text(&[0, 0xe9, 0]).as_deref(), Some("é"));
    assert_eq!(text(&[1, 255, 254, 0xe9, 0, 0, 0]).as_deref(), Some("é"));
    assert_eq!(text(&[2, 0, 0xe9, 0, 0]).as_deref(), Some("é"));
    assert_eq!(text(&[3, 0xc3, 0xa9, 0, 0]).as_deref(), Some("é\0"));
    assert_eq!(text(&[3]).as_deref(), Some(""));
    assert_eq!(text(&[4, 1]), None);
}

#[test]
fn all_accepted_frames_fit() {
    for version in 0xe0..=0xff {
        for rate in 0..=255 {
            if let Some(h) = header([255, version, rate, 0]) {
                assert!((4..=MAX_FRAME).contains(&h.length));
                assert_eq!(version & 6, 2);
                assert_ne!(version >> 3 & 3, 1);
            }
        }
    }
}

#[test]
fn mixed_blocks_at_8_khz_are_refused_without_panic() {
    // MPEG 2.5, 8 kHz, mono, 216 bytes. Short window and mixed block, the rest is zero.
    let mut frame = [0; 216];
    frame[..4].copy_from_slice(&[0xff, 0xe3, 0x38, 0xc0]);
    (frame[9], frame[10]) = (1, 0xa0);
    let data = std::io::Cursor::new(frame.repeat(4));
    let mut reader = open(Stream::new(Box::new(data))).unwrap();
    let error = reader.next_block().err().unwrap();
    assert_eq!(
        error.message,
        "Something went wrong when decoding the track."
    );
}
