//! Containers and codecs: from the bytes of a media to decoded sound.
//!
//! Everything is blocking and runs on the track thread. The bytes come from the network: a parser
//! returns an error, it does not panic and does not allocate from an announced size without
//! bounding it.

use std::io::{Read, Seek};

pub use track::{Severity, TrackError, TrackInfo};

/// Bytes of a media, local or remote.
pub trait Input: Read + Seek + Send {
    /// Total size in bytes, if known.
    fn size(&self) -> Option<u64>;

    /// False for a live stream: we can only move forward.
    fn is_seekable(&self) -> bool;
}

/// Sound produced by a media, before conversion to stereo and resampling.
/// In multichannel PCM the front left and right channels are at indices 0 and 1.
/// FLAC 5.1 keeps left, right, center, bass, rear left and rear right.
/// The AAC and Vorbis decoders move the front pair to the head without removing any channel.
/// In mono the only channel is to be used on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u8,
}

/// Chunk of sound. The samples are interleaved, with the channel count of [`Format`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Block<'a> {
    I16(&'a [i16]),
    F32(&'a [f32]),
    /// An Opus packet, not decoded: the player passes it through as is when it can (COD-021).
    Opus(&'a [u8]),
}

/// Open media.
pub trait Reader: Send {
    /// Can change during playback, in a chained stream: re-read after each block.
    fn format(&self) -> Format;

    /// Duration read from the file, in milliseconds, when it replaces `length` (PLY-048).
    fn duration(&self) -> Option<u64> {
        None
    }

    /// Next block, or `None` at the end of the media.
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError>;

    /// Seeks to `ms` and returns the time of the next block. If it is before `ms`, the player
    /// discards the difference (COD-036).
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError>;
}

mod adts;
mod codec;
mod flac;
mod matroska;
mod mp3;
mod mp4;
mod ogg;
mod playlist;
mod stream;
mod wav;

use std::io::{self, Cursor, SeekFrom};
use stream::*;
use track::UNKNOWN_LENGTH;

impl<T: AsRef<[u8]> + Send> Input for Cursor<T> {
    fn size(&self) -> Option<u64> {
        Some(self.get_ref().as_ref().len() as u64)
    }
    fn is_seekable(&self) -> bool {
        true
    }
}

impl<T: Input + ?Sized> Input for Box<T> {
    fn size(&self) -> Option<u64> {
        (**self).size()
    }
    fn is_seekable(&self) -> bool {
        (**self).is_seekable()
    }
}

/// The sources work package provides the final identifier and a single hint, without parameters
/// removed from the MIME type.
#[derive(Clone, Copy, Default, Debug)]
pub struct Hints<'a> {
    pub identifier: &'a str,
    pub mime: Option<&'a str>,
    pub extension: Option<&'a str>,
    pub title: Option<&'a str>,
    pub icy_description: Option<&'a str>,
    pub icy_url: Option<&'a str>,
    pub icy_name: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detection {
    Track {
        probe: &'static str,
        parameters: Option<&'static str>,
        info: TrackInfo,
    },
    Reference {
        identifier: String,
        title: Option<String>,
        /// For a local master list only.
        probe_info: Option<&'static str>,
    },
}

const TITLE: &str = "Unknown title";
const ARTIST: &str = "Unknown artist";
const HEAD: usize = 1024;
const SCAN: usize = 1000;
const PROBES: [&str; 11] = [
    "wav",
    "matroska/webm",
    "mp4",
    "flac",
    "ogg",
    "m3u",
    "pls",
    "plain",
    "mp3",
    "adts",
    "mpegts-adts",
];

impl Hints<'_> {
    fn matches(self, name: &str) -> bool {
        let (mime, ext) = match name {
            "mp3" => ("audio/mpeg", "mp3"),
            "adts" => ("audio/aac", "aac"),
            "mpegts-adts" => return self.extension.is_some_and(|s| s.eq_ignore_ascii_case("ts")),
            _ => return false,
        };
        (self.mime.is_some() || self.extension.is_some())
            && self.mime.is_none_or(|s| s.eq_ignore_ascii_case(mime))
            && self.extension.is_none_or(|s| s.eq_ignore_ascii_case(ext))
    }

    fn info(self, name: &str) -> TrackInfo {
        let title = match name {
            "wav" => self.title,
            "matroska/webm" => None,
            _ => self.icy_description.or(self.icy_url).or(self.title),
        };
        let author = if matches!(name, "wav" | "matroska/webm") {
            None
        } else {
            self.icy_name
        };
        let id = self
            .identifier
            .strip_prefix("icy://")
            .map_or_else(|| self.identifier.to_owned(), |s| format!("http://{s}"));
        TrackInfo {
            identifier: id.clone(),
            uri: Some(id),
            title: title.unwrap_or(TITLE).to_owned(),
            author: author.unwrap_or(ARTIST).to_owned(),
            length: UNKNOWN_LENGTH,
            is_stream: true,
            isrc: None,
            artwork_url: None,
        }
    }
}

fn duration(info: &mut TrackInfo, ms: u64) {
    info.length = ms.min(i64::MAX as u64) as i64;
    info.is_stream = false;
}

fn common(message: &str) -> TrackError {
    TrackError::new(Severity::Common, message)
}
fn detecting(e: io::Error) -> TrackError {
    failure(
        e,
        Severity::Suspicious,
        "Could not read the file for detecting file type.",
    )
}

/// Tries the probes in the order of CNT-001, then lets the source follow the redirects.
/// The stream is consumed. Later playback receives a new stream at byte zero.
pub fn detect(input: &mut dyn Input, hints: Hints<'_>) -> Result<Detection, TrackError> {
    let mut head = [0; HEAD];
    let len = input.read(&mut head).map_err(detecting)?;
    let mut replay = Replay::new(input, &head[..len]);
    for preferred in [true, false] {
        for name in PROBES {
            if hints.matches(name) != preferred {
                continue;
            }
            replay.rewind().map_err(detecting)?;
            let mut s = Stream::new(Box::new(&mut replay));
            match probe(name, &mut s, &head[..len], hints) {
                Ok(found) => return Ok(found),
                Err(e) => {
                    if let Ok(reason) = e.downcast::<TrackError>() {
                        return Err(reason);
                    }
                }
            }
        }
    }
    Err(common("Unknown file format."))
}

fn probe(
    name: &'static str,
    s: &mut Stream<'_>,
    head: &[u8],
    hints: Hints<'_>,
) -> io::Result<Detection> {
    let mut info = hints.info(name);
    match name {
        "wav" => duration(&mut info, wav::header(s)?.duration()),
        "matroska/webm" => matroska::probe(s, &mut info)?,
        "mp4" => mp4::probe(s, &mut info)?,
        "flac" => flac::probe(s, &mut info)?,
        "ogg" => {
            require(s.bytes::<4>()? == *b"OggS")?;
            if let Ok(metadata) = ogg::probe(s, info.clone()) {
                info = metadata;
            }
        }
        "m3u" | "pls" | "plain" => return playlist::probe(name, s, info),
        "mp3" => mp3::probe(s, &mut info)?,
        "adts" => adts::probe(s)?,
        "mpegts-adts" => adts::probe_ts(head, &mut info)?,
        _ => return Err(invalid()),
    }
    Ok(Detection::Track {
        probe: name,
        parameters: None,
        info,
    })
}

/// Name recorded in probeInfo, split at the first "|" only.
pub fn parse_probe(value: &str) -> Option<(&str, Option<&str>)> {
    let (name, parameters) = value
        .split_once('|')
        .map_or((value, None), |(n, p)| (n, Some(p)));
    PROBES.contains(&name).then_some((name, parameters))
}

/// Opens exactly the recorded probe, without redoing detection. The sources work package
/// handles HLS parameters and redirects before calling this function.
pub fn open<'a>(probe: &str, input: impl Input + 'a) -> Result<Box<dyn Reader + 'a>, TrackError> {
    let s = Stream::new(Box::new(input));
    let reader: io::Result<Box<dyn Reader + 'a>> = match probe.split('|').next() {
        Some("wav") => wav::open(s),
        Some("matroska/webm") => matroska::open(s),
        Some("mp4") => mp4::open(s),
        Some("flac") => flac::open(s),
        Some("ogg") => ogg::open(s),
        Some("mp3") => mp3::open(s),
        Some("adts") => adts::open(s, false),
        Some("mpegts-adts") => adts::open(s, true),
        Some("m3u") => Err(java(format!(
            "java.lang.IllegalArgumentException: Unsupported parameters: {}",
            probe.split_once('|').map_or("null", |v| v.1)
        ))),
        _ => return Err(common("Unknown file format.")),
    };
    reader.map_err(opening)
}

#[cfg(fuzzing)]
fn check(format: Format, block: Block<'_>) {
    let n = match block {
        Block::I16(s) => s.len(),
        Block::F32(s) => s.len(),
        Block::Opus(p) => return assert!(!p.is_empty()),
    };
    assert!(format.channels != 0 && n.is_multiple_of(usize::from(format.channels)));
}

/// The parsers, visible only to the `fuzz/` targets.
#[cfg(fuzzing)]
pub mod fuzz {
    use super::*;
    pub fn codec(vorbis: bool, packets: &[&[u8]]) {
        crate::codec::fuzz(vorbis, packets)
    }
    /// Opens, seeks then reads. The real player stops when its buffer is full, hence the bound.
    pub fn container(probe: &str, seek: Option<u64>, data: &[u8]) {
        let Ok(mut reader) = open(probe, Cursor::new(data)) else {
            return;
        };
        for seek in [None, seek] {
            if let Some(ms) = seek
                && reader.seek(ms).is_err()
            {
                return;
            }
            for _ in 0..64 {
                let Ok(Some(block)) = reader.next_block() else {
                    break;
                };
                let block = match block {
                    Block::I16(s) => Block::I16(&s.to_vec()),
                    Block::F32(s) => Block::F32(&s.to_vec()),
                    Block::Opus(p) => Block::Opus(&p.to_vec()),
                };
                check(reader.format(), block);
            }
        }
    }
}
