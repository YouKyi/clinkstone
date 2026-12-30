//! Types shared by all crates: a track, its information, the errors the client sees.

use std::fmt;

mod codec;
pub use codec::{CodecError, EncodedTrack};

/// Unknown duration, as the API shows it (`Long.MAX_VALUE` in Java).
pub const UNKNOWN_LENGTH: i64 = i64::MAX;

/// Information of a track (CHG-007, SRC-016). Durations in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub identifier: String,
    pub title: String,
    pub author: String,
    pub length: i64,
    pub is_stream: bool,
    pub uri: Option<String>,
    pub artwork_url: Option<String>,
    pub isrc: Option<String>,
}

/// Severity of an error, written in lowercase in the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Common,
    Suspicious,
    Fault,
}

/// Diagnostic independent of the lavaplayer compatibility texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Missing,
    Denied,
    Limited,
    Unavailable,
    Changed,
    Network,
}

impl Reason {
    pub fn name(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Denied => "denied",
            Self::Limited => "limited",
            Self::Unavailable => "unavailable",
            Self::Changed => "changed",
            Self::Network => "network",
        }
    }

    pub fn http(status: u16) -> Self {
        match status {
            404 | 410 => Self::Missing,
            408 | 504 => Self::Network,
            429 => Self::Limited,
            400..=499 => Self::Denied,
            500..=599 => Self::Unavailable,
            _ => Self::Changed,
        }
    }
}

/// Load or playback error, shown to the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackError {
    /// Source that actually rejected the load, never serialized.
    pub source: Option<String>,
    pub reason: Option<Reason>,
    pub message: String,
    pub severity: Severity,
    /// From the direct cause to the root cause. Each text starts with the class name that
    /// lavaplayer would give, for example `java.net.SocketTimeoutException: Read timed out`:
    /// clients search for words in it (EVT-009).
    pub causes: Vec<String>,
}

impl TrackError {
    pub fn new(severity: Severity, message: impl Into<String>) -> Self {
        Self {
            source: None,
            reason: None,
            message: message.into(),
            severity,
            causes: Vec::new(),
        }
    }

    #[must_use]
    pub fn because(mut self, reason: Reason) -> Self {
        self.reason = Some(reason);
        self
    }

    /// Adds a cause deeper than the previous ones.
    #[must_use]
    pub fn caused_by(mut self, cause: impl Into<String>) -> Self {
        self.causes.push(cause.into());
        self
    }
}

impl fmt::Display for TrackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TrackError {}
