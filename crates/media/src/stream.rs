use super::*;
use std::io::{BufReader, Error, ErrorKind, Result};

pub(crate) const MAX_METADATA: usize = 4 << 20;
pub(crate) const MAX_PACKET: usize = 1 << 20;
pub(crate) const MAX_SKIP: u64 = 16 << 20;
pub(crate) const MAX_ELEMENTS: usize = 65536;
const BUFFER: usize = 32 << 10;

pub(crate) fn invalid() -> Error {
    ErrorKind::InvalidData.into()
}
pub(crate) fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(invalid()) }
}
#[derive(Debug)]
struct JavaCause(String);
impl std::fmt::Display for JavaCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for JavaCause {}
pub(crate) fn java(cause: impl Into<String>) -> Error {
    Error::other(JavaCause(cause.into()))
}
pub(crate) fn state(message: impl std::fmt::Display) -> Error {
    java(format!("java.lang.IllegalStateException: {message}"))
}
pub(crate) fn refused(message: &str) -> Error {
    Error::other(common(message))
}
pub(crate) fn failure(e: Error, severity: Severity, message: &str) -> TrackError {
    let e = match e.downcast::<TrackError>() {
        Ok(err) => return err,
        Err(e) => e,
    };
    let cause = match e.kind() {
        ErrorKind::UnexpectedEof => "java.io.EOFException".to_owned(),
        ErrorKind::TimedOut => "java.net.SocketTimeoutException: Read timed out".to_owned(),
        ErrorKind::ConnectionReset => "java.net.SocketException: Connection reset".to_owned(),
        _ if e.get_ref().is_some_and(|v| v.is::<JavaCause>()) => e.to_string(),
        _ => "java.io.IOException".to_owned(),
    };
    let error = TrackError::new(severity, message).caused_by(cause);
    match e.kind() {
        ErrorKind::TimedOut | ErrorKind::ConnectionReset => error.because(track::Reason::Network),
        ErrorKind::UnexpectedEof => error.because(track::Reason::Unavailable),
        _ => error,
    }
}
pub(crate) fn opening(e: Error) -> TrackError {
    failure(
        e,
        Severity::Fault,
        "Something broke when playing the track.",
    )
}
pub(crate) fn decoding(e: Error) -> TrackError {
    failure(
        e,
        Severity::Fault,
        "Something went wrong when decoding the track.",
    )
}
pub(crate) fn seeking(e: Error) -> TrackError {
    failure(
        e,
        Severity::Fault,
        "Something went wrong when seeking to a position.",
    )
}

pub(crate) fn millis(samples: u64, rate: u32) -> u64 {
    ((u128::from(samples) * 1000 / u128::from(rate.max(1))).min(u128::from(u64::MAX))) as u64
}
pub(crate) fn samples(ms: u64, rate: u32) -> u64 {
    ms.saturating_mul(rate as u64) / 1000
}

pub(crate) fn take<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b)?;
    Ok(b)
}
pub(crate) fn byte(r: &mut impl Read) -> Result<u8> {
    Ok(take::<1>(r)?[0])
}
pub(crate) fn sized(r: &mut impl Read, n: usize, limit: usize) -> Result<Vec<u8>> {
    require(n <= limit)?;
    let mut b = vec![0; n];
    r.read_exact(&mut b)?;
    Ok(b)
}
pub(crate) fn part<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (a, rest) = b.split_at_checked(n).ok_or_else(invalid)?;
    *b = rest;
    Ok(a)
}
pub(crate) fn be32(r: &mut impl Read) -> Result<u32> {
    Ok(u32::from_be_bytes(take(r)?))
}
pub(crate) fn be64(r: &mut impl Read) -> Result<u64> {
    Ok(u64::from_be_bytes(take(r)?))
}
pub(crate) fn le32(r: &mut impl Read) -> Result<u32> {
    Ok(u32::from_le_bytes(take(r)?))
}

/// Serves the signatures from the single head read, even if it is short.
pub(crate) struct Replay<'a> {
    source: &'a mut dyn Input,
    head: &'a [u8],
    pos: u64,
    physical: u64,
}
impl<'a> Replay<'a> {
    pub(crate) fn new(source: &'a mut dyn Input, head: &'a [u8]) -> Self {
        Self {
            source,
            head,
            pos: 0,
            physical: head.len() as u64,
        }
    }
}
impl Read for Replay<'_> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        if self.pos < self.head.len() as u64 {
            let n = (&self.head[self.pos as usize..]).read(out)?;
            self.pos += n as u64;
            return Ok(n);
        }
        let n = self.source.read(out)?;
        self.pos = self.pos.checked_add(n as u64).ok_or_else(invalid)?;
        self.physical = self.pos;
        Ok(n)
    }
}
impl Seek for Replay<'_> {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => n,
            SeekFrom::Current(n) => self.pos.checked_add_signed(n).ok_or_else(invalid)?,
            SeekFrom::End(n) => self
                .size()
                .and_then(|v| v.checked_add_signed(n))
                .ok_or_else(invalid)?,
        };
        let physical = target.max(self.head.len() as u64);
        if self.physical != physical {
            self.physical = self.source.seek(SeekFrom::Start(physical))?;
            require(self.physical == physical)?;
        }
        self.pos = target;
        Ok(target)
    }
}
impl Input for &mut Replay<'_> {
    fn size(&self) -> Option<u64> {
        self.source.size()
    }
    fn is_seekable(&self) -> bool {
        self.source.is_seekable()
    }
}

pub(crate) struct Stream<'a> {
    inner: BufReader<Box<dyn Input + 'a>>,
    pub(crate) pos: u64,
    pub(crate) size: Option<u64>,
    pub(crate) seekable: bool,
}
impl<'a> Stream<'a> {
    pub(crate) fn new(input: Box<dyn Input + 'a>) -> Self {
        Self {
            size: input.size(),
            seekable: input.is_seekable(),
            inner: BufReader::with_capacity(BUFFER, input),
            pos: 0,
        }
    }
    pub(crate) fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        take(self)
    }
    pub(crate) fn skip(&mut self, n: u64) -> Result<()> {
        self.goto(self.pos.checked_add(n).ok_or_else(invalid)?)
    }
    pub(crate) fn goto(&mut self, pos: u64) -> Result<()> {
        if pos == self.pos {
            return Ok(());
        }
        if pos > self.pos && pos - self.pos <= self.inner.buffer().len() as u64 {
            self.inner.seek_relative((pos - self.pos) as i64)?;
        } else if !self.seekable && pos > self.pos {
            let count = pos - self.pos;
            require(count <= MAX_SKIP)?;
            if io::copy(&mut self.inner.by_ref().take(count), &mut io::sink())? != count {
                return Err(java("java.io.EOFException: Cannot skip any further."));
            }
        } else {
            require(self.inner.seek(SeekFrom::Start(pos))? == pos)?;
        }
        self.pos = pos;
        Ok(())
    }
}
impl Read for Stream<'_> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let n = self.inner.read(b)?;
        self.pos = self.pos.checked_add(n as u64).ok_or_else(invalid)?;
        Ok(n)
    }
}
