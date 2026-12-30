//! Messages of lavalink:plugin/1. Additional fields are ignored.
use super::{Fault, Result};
use crate::{Item, LoadResult, Track, http};
use serde::Deserialize;
use serde_json::json;
use track::{Reason, Severity, TrackError, TrackInfo};

pub(super) const MESSAGE: usize = 1 << 20;
const DATA: usize = 4096;
const TEXT: usize = 1024;

#[derive(Deserialize)]
pub struct Manifest {
    #[serde(rename = "name")]
    pub plugin_name: String,
    pub version: String,
    pub source: String,
    pub prefixes: Vec<String>,
    pub domains: Vec<String>,
}

fn slug(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

fn dns_name(s: &str) -> bool {
    s.len() <= 253
        && s.contains('.')
        && !s.ends_with(".localhost")
        && s.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
}

fn domain(pattern: &str) -> bool {
    let s = pattern.strip_prefix("*.").unwrap_or(pattern);
    pattern.len() <= 253
        && dns_name(s)
        && matches!(url::Host::parse(s), Ok(url::Host::Domain(host)) if host == s)
}

impl Manifest {
    pub fn valid_source(name: &str) -> bool {
        slug(name) && !super::reserved(name)
    }

    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > 16 << 10 {
            return Err(Fault);
        }
        let m: Self = serde_json::from_slice(bytes).map_err(|_| Fault)?;
        if !slug(&m.plugin_name)
            || !slug(&m.source)
            || !(1..=64).contains(&m.version.len())
            || !m
                .version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
            || m.domains.len() > 32
            || m.prefixes.len() > 16
            || m.domains.is_empty() && m.prefixes.is_empty()
            || !m.domains.iter().all(|d| domain(d))
            || !m.prefixes.iter().all(|s| {
                s.strip_suffix(':').is_some_and(slug)
                    && !matches!(s.as_str(), "http:" | "https:" | "file:" | "icy:")
            })
        {
            return Err(Fault);
        }
        Ok(m)
    }

    pub(super) fn permits(&self, url: &url::Url) -> bool {
        url.domain().is_some_and(|host| {
            dns_name(host)
                && self
                    .domains
                    .iter()
                    .any(|pattern| match pattern.strip_prefix('*') {
                        // The dot stays in the suffix. The bare domain and its neighbors are excluded.
                        Some(suffix) => host.ends_with(suffix),
                        None => host == pattern,
                    })
        })
    }

    pub(super) fn accepts(&self, id: &str) -> bool {
        id.len() <= http::MAX_IDENTIFIER
            && (self.prefixes.iter().any(|s| id.starts_with(s))
                || (id.contains("://") && http::parse_url(id).is_ok_and(|url| self.permits(&url))))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Song {
    identifier: String,
    title: String,
    author: String,
    length: i64,
    #[serde(default)]
    is_stream: bool,
    uri: Option<String>,
    artwork_url: Option<String>,
    isrc: Option<String>,
    #[serde(default)]
    data: String,
}

pub(super) fn validate(track: &Track) -> Result<&str> {
    let i = &track.info;
    if i.identifier.is_empty()
        || i.identifier.len() > http::MAX_IDENTIFIER
        || i.length < 0
        || i.title.len() > TEXT
        || i.author.len() > TEXT
        || i.isrc.as_ref().is_some_and(|s| s.len() > 64)
        || [&i.uri, &i.artwork_url]
            .into_iter()
            .flatten()
            .any(|s| http::parse_url(s).is_err())
        || track.source_data.len() > DATA
    {
        return Err(Fault);
    }
    std::str::from_utf8(&track.source_data).map_err(|_| Fault)
}

impl Song {
    fn track(self, source: &str) -> Result<Track> {
        let t = Track {
            source_name: source.to_owned(),
            source_data: self.data.into_bytes(),
            position: 0,
            info: TrackInfo {
                identifier: self.identifier,
                title: self.title,
                author: self.author,
                length: self.length,
                is_stream: self.is_stream,
                uri: self.uri,
                artwork_url: self.artwork_url,
                isrc: self.isrc,
            },
        };
        validate(&t)?;
        Ok(t)
    }
}

pub(super) fn open_input(t: &Track) -> Result<Vec<u8>> {
    let data = validate(t)?;
    let i = &t.info;
    serde_json::to_vec(&json!({
        "identifier":i.identifier, "title":i.title, "author":i.author,
        "length":i.length, "isStream":i.is_stream, "uri":i.uri,
        "artworkUrl":i.artwork_url, "isrc":i.isrc, "data":data
    }))
    .map_err(|_| Fault)
}

fn songs<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Vec<Song>>, D::Error> {
    struct List;
    impl<'de> serde::de::Visitor<'de> for List {
        type Value = Option<Vec<Song>>;

        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("at most 500 tracks")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut list = Vec::new();
            while let Some(song) = seq.next_element()? {
                if list.len() == 500 {
                    return Err(serde::de::Error::invalid_length(501, &self));
                }
                list.push(song);
            }
            Ok(Some(list))
        }
    }
    d.deserialize_seq(List)
}

#[derive(Deserialize)]
struct Answer {
    #[serde(rename = "type")]
    kind: String,
    track: Option<Song>,
    #[serde(default, deserialize_with = "songs")]
    tracks: Option<Vec<Song>>,
    name: Option<String>,
    #[serde(rename = "selectedTrack")]
    selected: Option<i32>,
    reason: Option<String>,
}

pub(super) fn failure(reason: &str) -> Result<TrackError> {
    if reason == "too_large" {
        return Ok(
            TrackError::new(Severity::Common, "Plugin HTTP response exceeds 1 MiB.")
                .because(Reason::Changed),
        );
    }
    let reason = [
        Reason::Missing,
        Reason::Denied,
        Reason::Limited,
        Reason::Unavailable,
        Reason::Changed,
        Reason::Network,
    ]
    .into_iter()
    .find(|r| r.name() == reason)
    .ok_or(Fault)?;
    Ok(TrackError::new(Severity::Common, "Plugin source failed.").because(reason))
}

pub(super) fn loaded(
    bytes: &[u8],
    source: &str,
) -> Result<std::result::Result<Option<Item>, TrackError>> {
    if bytes.len() > MESSAGE {
        return Err(Fault);
    }
    let reply: Answer = serde_json::from_slice(bytes).map_err(|_| Fault)?;
    let result = match reply.kind.as_str() {
        "pass" => return Ok(Ok(None)),
        "empty" => LoadResult::Empty,
        "track" => LoadResult::Track(reply.track.ok_or(Fault)?.track(source)?),
        "search" | "playlist" => {
            let songs = reply.tracks.ok_or(Fault)?;
            let tracks = songs
                .into_iter()
                .map(|t| t.track(source))
                .collect::<Result<Vec<_>>>()?;
            if reply.kind == "search" {
                LoadResult::Search(tracks)
            } else {
                let name = reply.name.ok_or(Fault)?;
                let selected_track = reply.selected.unwrap_or(-1);
                if name.len() > TEXT || !(-1..tracks.len() as i32).contains(&selected_track) {
                    return Err(Fault);
                }
                LoadResult::Playlist {
                    name,
                    selected_track,
                    tracks,
                    plugin_info: json!({}),
                }
            }
        }
        "error" => return Ok(Err(failure(&reply.reason.ok_or(Fault)?)?)),
        _ => return Err(Fault),
    };
    Ok(Ok(Some(Item::Result(result))))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(super) enum Opening {
    Url {
        url: String,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
        format: Option<String>,
    },
    Mirror {
        identifier: Option<String>,
    },
    Error {
        reason: String,
    },
}
