use super::*;
use codec::Aac;
use std::io::{ErrorKind, Result};

const MAX_ADTS: usize = (1 << 13) - 1;
const TS: usize = 188;
const MAX_TS_PACKETS: usize = 8192;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Header {
    config: [u8; 3],
    size: usize,
}
fn find(r: &mut impl Read, limit: usize) -> Result<Option<Header>> {
    let mut b = [0; 7];
    for _ in 0..limit {
        b.rotate_left(1);
        if r.read(&mut b[6..])? == 0 {
            return Ok(None);
        }
        if b[0] != 255 || b[1] & 0xf6 != 0xf0 || b[6] & 3 != 0 {
            continue;
        }
        let freq = b[2] >> 2 & 15;
        let channels = (b[2] & 1) << 2 | b[3] >> 6;
        if freq > 12 || channels == 0 {
            continue;
        }
        let size = ((b[3] as usize & 3) << 11) | (b[4] as usize) << 3 | (b[5] as usize >> 5);
        let crc = b[1] & 1 == 0;
        if crc {
            take::<2>(r)?;
        }
        return Ok(Some(Header {
            config: [b[2] >> 6, freq, channels],
            size: size.saturating_sub(if crc { 9 } else { 7 }),
        }));
    }
    Err(invalid())
}

pub(super) fn probe(s: &mut Stream<'_>) -> Result<()> {
    require(find(s, SCAN)?.is_some())
}

struct Transport<R> {
    source: R,
    packet: [u8; TS],
    offset: usize,
    end: usize,
    pmt: Option<u16>,
    audio: Option<u16>,
    remaining: usize,
    service: Option<(String, String)>,
}
fn word(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}
fn service(mut b: &[u8]) -> Result<(String, String)> {
    fn ascii(b: &mut &[u8]) -> Result<String> {
        let len = byte(b)? as usize;
        Ok(part(b, len)?
            .iter()
            .map(|&x| if x < 128 { char::from(x) } else { '\u{fffd}' })
            .collect())
    }
    require(part(&mut b, 19)?[16] == 0x48)?;
    let author = ascii(&mut b)?;
    Ok((ascii(&mut b)?, author))
}
impl<R: Read> Transport<R> {
    fn new(source: R) -> Self {
        Self {
            source,
            packet: [0; TS],
            offset: 0,
            end: 0,
            pmt: None,
            audio: None,
            remaining: 0,
            service: None,
        }
    }

    fn next(&mut self) -> Result<bool> {
        for _ in 0..MAX_TS_PACKETS {
            let p = &mut self.packet;
            if let Err(e) = self.source.read_exact(p) {
                return if e.kind() == ErrorKind::UnexpectedEof {
                    Ok(false)
                } else {
                    Err(e)
                };
            }
            if p[0] != 0x47 || p[3] & 0xc0 != 0 {
                return Ok(false);
            }
            if p[3] & 0x10 == 0 {
                continue;
            }
            let pid = word(&p[1..]) & 0x1fff;
            let start = p[1] & 0x40 != 0;
            let offset = if p[3] & 0x20 != 0 {
                5 + p[4] as usize
            } else {
                4
            };
            let Some(mut payload) = p.get(offset..) else {
                return Err(invalid());
            };
            if Some(pid) == self.audio {
                if start && self.remaining == 0 {
                    let pes = part(&mut payload, 9)?;
                    require(pes.starts_with(&[0, 0, 1]))?;
                    let length = word(&pes[4..]) as usize;
                    let extra = pes[8] as usize;
                    self.remaining = if length < 32768 {
                        length.saturating_sub(3 + extra)
                    } else {
                        0
                    };
                    part(&mut payload, extra)?;
                }
                let n = payload.len().min(self.remaining);
                if n > 0 {
                    self.remaining -= n;
                    self.offset = TS - payload.len();
                    self.end = self.offset + n;
                    return Ok(true);
                }
            } else if start && (pid == 0 || Some(pid) == self.pmt || pid == 17) {
                let pointer = byte(&mut payload)? as usize;
                part(&mut payload, pointer)?;
                if pid == 17 {
                    if self.service.is_none() {
                        self.service = service(payload).ok()
                    }
                    continue;
                }
                let info = part(&mut payload, 3)?;
                require(info[1] & 0xfc == 0xb0)?;
                let len = (word(&info[1..]) & 1023) as usize;
                let table = part(&mut payload, len)?;
                let mut entries = table.get(..len.saturating_sub(4)).ok_or_else(invalid)?;
                part(&mut entries, 5)?;
                if info[0] == 0 {
                    let program = part(&mut entries, 4)?;
                    self.pmt = (word(program) != 0).then(|| word(&program[2..]) & 8191);
                } else if info[0] == 2 {
                    let n = (word(&part(&mut entries, 4)?[2..]) & 1023) as usize;
                    part(&mut entries, n)?;
                    self.audio = None;
                    while !entries.is_empty() {
                        let item = part(&mut entries, 5)?;
                        if item[0] == 15 {
                            self.audio = Some(word(&item[1..]) & 8191)
                        }
                        part(&mut entries, (word(&item[3..]) & 1023) as usize)?;
                    }
                }
            }
        }
        Err(invalid())
    }
}
impl<R: Read> Read for Transport<R> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        // Like GreedyInputStream, return the bytes already copied if an isolated
        // packet is damaged. The requester can then finish its frame (CNT-097).
        let mut done = 0;
        while done < b.len() {
            if self.offset == self.end && !self.next()? {
                break;
            }
            let n = (&self.packet[self.offset..self.end]).read(&mut b[done..])?;
            self.offset += n;
            done += n;
        }
        Ok(done)
    }
}
pub(super) fn probe_ts(head: &[u8], info: &mut TrackInfo) -> Result<()> {
    let mut ts = Transport::new(head);
    require(find(&mut ts, SCAN)?.is_some())?;
    if let Some((title, author)) = ts.service {
        if !title.is_empty() {
            info.title = title
        }
        if !author.is_empty() {
            info.author = author
        }
    }
    Ok(())
}
struct Adts<R> {
    input: R,
    packet: [u8; MAX_ADTS],
    header: Option<Header>,
    current: [u8; 3],
    aac: Aac,
}
fn decoder(h: Header) -> Result<Aac> {
    let [profile, index, channels] = h.config;
    Ok(Aac::new(
        ruaac::AudioSpecificConfig::from_adts(profile, index, channels)
            .map_err(|_| state("Native library failed to detect stream info."))?,
    ))
}
fn reader<'a, R: Read + Send + 'a>(mut input: R) -> Result<Box<dyn Reader + 'a>> {
    let header = find(&mut input, MAX_PACKET)?.ok_or_else(invalid)?;
    Ok(Box::new(Adts {
        input,
        packet: [0; MAX_ADTS],
        header: Some(header),
        current: header.config,
        aac: decoder(header)?,
    }))
}
pub(super) fn open(s: Stream<'_>, ts: bool) -> Result<Box<dyn Reader + '_>> {
    if ts {
        reader(Transport::new(s))
    } else {
        reader(s)
    }
}

impl<R: Read + Send> Reader for Adts<R> {
    fn format(&self) -> Format {
        self.aac.format()
    }
    fn seek(&mut self, _: u64) -> std::result::Result<u64, TrackError> {
        Err(seeking(invalid()))
    }
    fn next_block(&mut self) -> std::result::Result<Option<Block<'_>>, TrackError> {
        for _ in 0..MAX_ELEMENTS {
            let h = match self.header.take() {
                Some(h) => h,
                None => match find(&mut self.input, MAX_PACKET) {
                    Ok(Some(h)) => h,
                    Ok(None) => return Ok(None),
                    Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
                    Err(e) => return Err(decoding(e)),
                },
            };
            if h.config != self.current {
                self.aac = decoder(h).map_err(decoding)?;
                self.current = h.config;
            }
            if let Err(e) = self.input.read_exact(&mut self.packet[..h.size]) {
                return if e.kind() == ErrorKind::UnexpectedEof {
                    Ok(None)
                } else {
                    Err(decoding(e))
                };
            }
            let valid = self.aac.decode(&self.packet[..h.size]).map_err(decoding)?;
            if valid {
                return Ok(Some(self.aac.output()));
            }
        }
        Err(decoding(invalid()))
    }
}
