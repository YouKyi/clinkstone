//! Lavaplayer envelope (TRK-001 to 030), independent of loading and of the player.

use super::TrackInfo;
use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD},
};
use std::fmt;

const VERSIONED: u32 = 1 << 30;
// The eight UTF fields of version 3 fit in 513 KiB, even at their maximum size.
const MAX_MESSAGE: usize = 1024 * 1024;
const JDK: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedTrack {
    pub info: TrackInfo,
    pub source_name: String,
    /// Opaque bytes between the source name and the position.
    pub source_data: Vec<u8>,
    pub position: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodecError {
    EndOfInput,
    NoMessage,
    InvalidUtf(usize),
    PartialUtf,
    Skip { expected: usize, actual: usize },
    TooLong,
    Base64(String),
    MissingSource,
}
impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EndOfInput => f.write_str("java.io.EOFException"),
            Self::NoMessage => f.write_str("java.lang.NullPointerException: Cannot read field \"decodedTrack\" because the return value of \"com.sedmelluq.discord.lavaplayer.player.AudioPlayerManager.decodeTrack(com.sedmelluq.discord.lavaplayer.tools.io.MessageInput)\" is null"),
            Self::PartialUtf => f.write_str("java.io.UTFDataFormatException: malformed input: partial character at end"),
            Self::Skip { expected, actual } => write!(f, "java.io.EOFException: Bytes to skip: {expected} actual: {actual}"),
            Self::InvalidUtf(n) => write!(f, "java.io.UTFDataFormatException: malformed input around byte {n}"),
            Self::TooLong => f.write_str("java.io.UTFDataFormatException: encoded string too long"),
            Self::Base64(msg) => write!(f, "java.lang.IllegalArgumentException: {msg}"),
            Self::MissingSource => f.write_str("java.lang.IllegalStateException: Failed to decode track due to a mismatching version or missing source manager"),
        }
    }
}
impl std::error::Error for CodecError {}
type Result<T> = std::result::Result<T, CodecError>;

// The JDK reports the first error in read order, including in the middle of the padding.
fn invalid_base64(s: &str) -> CodecError {
    let b = s.as_bytes();
    if b.len() == 1 {
        return CodecError::Base64(
            "Input byte[] should at least have 2 bytes for base64 bytes".into(),
        );
    }
    for (i, &c) in b.iter().enumerate() {
        if c == b'=' {
            let end = i + if i % 4 == 2 { 2 } else { 1 };
            if i % 4 == 0 || (i % 4 == 2 && b.get(i + 1) != Some(&b'=')) {
                return CodecError::Base64("Input byte array has wrong 4-byte ending unit".into());
            }
            if i % 4 == 1 {
                break;
            }
            return CodecError::Base64(format!(
                "Input byte array has incorrect ending byte at {end}"
            ));
        }
        if !(c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/')) {
            let byte = if c.is_ascii() {
                c as i8
            } else {
                s[i..]
                    .chars()
                    .next()
                    .and_then(|c| u8::try_from(c).ok())
                    .unwrap_or(b'?') as i8
            };
            return CodecError::Base64(format!("Illegal base64 character {byte:x}"));
        }
    }
    CodecError::Base64("Last unit does not have enough valid bits".into())
}

fn take<'a>(input: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    input.split_off(..size).ok_or(CodecError::EndOfInput)
}
fn number<const N: usize>(input: &mut &[u8]) -> Result<[u8; N]> {
    take(input, N)?
        .try_into()
        .map_err(|_| CodecError::EndOfInput)
}
fn utf(input: &mut &[u8]) -> Result<String> {
    let length = u16::from_be_bytes(number(input)?);
    let bytes = take(input, usize::from(length))?;
    if bytes.is_ascii() {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    let mut units = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let first = bytes[i];
        let (mut value, extra) = match first {
            0..=127 => (u16::from(first), 0),
            192..=223 => (u16::from(first & 31), 1),
            224..=239 => (u16::from(first & 15), 2),
            _ => return Err(CodecError::InvalidUtf(i)),
        };
        i += 1;
        if bytes.len() - i < extra {
            return Err(CodecError::PartialUtf);
        }
        let error_at = i + 1;
        for _ in 0..extra {
            let &c = bytes
                .get(i)
                .filter(|&&c| c & 192 == 128)
                .ok_or(CodecError::InvalidUtf(error_at))?;
            value = value << 6 | u16::from(c & 63);
            i += 1;
        }
        units.push(value);
    }
    // A lone half code unit has no representation in a Rust String.
    Ok(char::decode_utf16(units)
        .map(|c| c.unwrap_or('?'))
        .collect())
}
fn optional(input: &mut &[u8], present: bool) -> Result<Option<String>> {
    if present && number::<1>(input)?[0] != 0 {
        Ok(Some(utf(input)?))
    } else {
        Ok(None)
    }
}
fn write_utf(out: &mut Vec<u8>, s: &str) -> Result<()> {
    if s.len() > u16::MAX as usize {
        return Err(CodecError::TooLong);
    }
    let start = out.len();
    out.extend([0; 2]);
    for c in s.encode_utf16() {
        match c {
            1..=127 => out.push(c as u8),
            0..=2047 => out.extend([0xc0 | (c >> 6) as u8, 0x80 | (c & 63) as u8]),
            _ => out.extend([
                0xe0 | (c >> 12) as u8,
                0x80 | ((c >> 6) & 63) as u8,
                0x80 | (c & 63) as u8,
            ]),
        }
    }
    let len = u16::try_from(out.len() - start - 2).map_err(|_| CodecError::TooLong)?;
    out[start..start + 2].copy_from_slice(&len.to_be_bytes());
    Ok(())
}

impl EncodedTrack {
    fn has_probe(name: &str) -> bool {
        matches!(name, "http" | "local")
    }

    /// These names have an imposed track format, even if the server disables the source.
    pub fn has_builtin_format(name: &str) -> bool {
        Self::has_probe(name)
            || matches!(
                name,
                "youtube"
                    | "soundcloud"
                    | "bandcamp"
                    | "twitch"
                    | "radio"
                    | "vimeo"
                    | "niconico"
                    | "getyarn.io"
                    | "beam.pro"
                    | "yandex-music"
            )
    }

    pub fn encode(&self) -> Result<String> {
        let mut out = vec![0, 0, 0, 0, 3];
        let info = &self.info;
        write_utf(&mut out, &info.title)?;
        write_utf(&mut out, &info.author)?;
        out.extend(info.length.to_be_bytes());
        write_utf(&mut out, &info.identifier)?;
        out.push(info.is_stream.into());
        for text in [&info.uri, &info.artwork_url, &info.isrc] {
            out.push(text.is_some().into());
            if let Some(s) = text {
                write_utf(&mut out, s)?
            }
        }
        write_utf(&mut out, &self.source_name)?;
        if self.source_data.len() > MAX_MESSAGE - out.len() - 8 {
            return Err(CodecError::TooLong);
        }
        out.extend(&self.source_data);
        out.extend(self.position.to_be_bytes());
        let header = VERSIONED | (out.len() - 4) as u32;
        out[..4].copy_from_slice(&header.to_be_bytes());
        Ok(STANDARD.encode(out))
    }

    pub fn decode(encoded: &str) -> Result<Self> {
        Self::decode_with_sources(encoded, None)
    }

    /// Without a manager, lavaplayer reads the eight position bytes right from the source name.
    pub fn decode_with_sources(encoded: &str, sources: Option<&[&str]>) -> Result<Self> {
        if encoded.len() > MAX_MESSAGE.div_ceil(3) * 4 {
            return Err(CodecError::TooLong);
        }
        if encoded.ends_with('=') && !encoded.len().is_multiple_of(4) {
            return Err(invalid_base64(encoded));
        }
        let bytes = JDK.decode(encoded).map_err(|_| invalid_base64(encoded))?;
        let mut input = bytes.as_slice();
        let header = u32::from_be_bytes(number(&mut input)?);
        let len = (header & 0x3fff_ffff) as usize;
        if len == 0 {
            return Err(CodecError::NoMessage);
        }
        let available = input.len();
        input = &input[..len.min(available)];
        let version = if header & VERSIONED != 0 {
            number::<1>(&mut input)?[0]
        } else {
            1
        };
        let info = TrackInfo {
            title: utf(&mut input)?,
            author: utf(&mut input)?,
            length: i64::from_be_bytes(number(&mut input)?),
            identifier: utf(&mut input)?,
            is_stream: number::<1>(&mut input)?[0] != 0,
            uri: optional(&mut input, version >= 2)?,
            artwork_url: optional(&mut input, version >= 3)?,
            isrc: optional(&mut input, version >= 3)?,
        };
        let source_name = utf(&mut input)?;
        let start = input;
        let missing = sources.is_some_and(|names| !names.contains(&source_name.as_str()));
        match source_name.as_str() {
            _ if missing => (),
            name if Self::has_probe(name) => {
                let n = u16::from_be_bytes(number(&mut input)?);
                take(&mut input, n.into())?;
            }
            name if Self::has_builtin_format(name) => (),
            _ => {
                let n = input.len().saturating_sub(8);
                take(&mut input, n)?;
            }
        }
        let position = i64::from_be_bytes(number(&mut input)?);
        if len > available {
            return Err(CodecError::Skip {
                expected: len - available + input.len(),
                actual: input.len(),
            });
        }
        if missing {
            return Err(CodecError::MissingSource);
        }
        let source_data = start[..start.len() - input.len() - 8].to_vec();
        Ok(Self {
            info,
            source_name,
            source_data,
            position,
        })
    }
    /// Field specific to the HTTP and local sources, in DataOutput.writeUTF format.
    pub fn probe_data(probe: &str) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        write_utf(&mut data, probe)?;
        Ok(data)
    }

    pub fn probe_info(&self) -> Result<Option<String>> {
        if !Self::has_probe(&self.source_name) {
            return Ok(None);
        }
        let probe = utf(&mut self.source_data.as_slice())?;
        match probe.split('|').next() {
            Some(
                "wav" | "matroska/webm" | "mp4" | "flac" | "ogg" | "mp3" | "adts" | "mpegts-adts"
                | "m3u" | "pls" | "plain",
            ) => Ok(Some(probe)),
            _ => Err(CodecError::MissingSource),
        }
    }
    pub fn is_seekable(&self) -> bool {
        !self.info.is_stream || self.source_name == "youtube"
    }
}
