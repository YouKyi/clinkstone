use super::*;
use http::data::{boolean, number, values};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn media_url(s: &str) -> Result<Url, TrackError> {
    Url::parse(s)
        .ok()
        .filter(|u| {
            config::allowed(u)
                && u.host_str()
                    .is_some_and(|h| h.ends_with(".googlevideo.com"))
        })
        .ok_or_else(|| fail("Invalid YouTube media URL"))
}

#[derive(Clone)]
pub(super) struct Format {
    pub url: Url,
    pub mime: String,
    pub itag: i64,
    pub size: Option<u64>,
    modified: Option<String>,
    rank: Option<usize>,
    bitrate: i64,
    drc: bool,
    channels: i64,
    default: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
impl Format {
    pub fn compatible(&self, other: &Self) -> bool {
        self.itag >= 0
            && self.itag == other.itag
            && self.mime == other.mime
            && self.rank == other.rank
            && self.size.is_some()
            && self.size == other.size
            && self.modified == other.modified
    }
    pub fn expires(&self) -> Option<u64> {
        self.url
            .query_pairs()
            .find(|(k, _)| k == "expire")?
            .1
            .parse()
            .ok()
    }
    pub fn expired(&self) -> bool {
        self.expires().is_some_and(|t| t <= now())
    }
    pub fn live(&self, stream: bool) -> bool {
        stream || self.size.is_none() && !self.url.as_str().contains("itag=18")
    }
    fn better(&self, old: &Self) -> bool {
        if self.mime == "audio/webm" && self.channels > 2 {
            return false;
        }
        if self.rank != old.rank {
            return self.rank < old.rank;
        }
        (!self.drc || old.drc) && self.bitrate > old.bitrate
    }
    fn parse(api: &config::Api, v: &Value, live: bool) -> Option<Self> {
        let url = media_url(v["url"].as_str()?).ok()?;
        let itag = number(&v["itag"], -1);
        let modified = v["lastModified"].as_str();
        if modified.is_some_and(|s| s.len() > 128) {
            return None;
        }
        let size = u64::try_from(number(&v["contentLength"], -1))
            .ok()
            .filter(|&n| n > 0 && n < i64::MAX as u64);
        if size.is_none() && !live && itag != 18 {
            return None;
        }
        let mut fields = v["mimeType"].as_str()?.split(';');
        let mime = fields.next()?.trim().to_ascii_lowercase();
        if !matches!(
            mime.as_str(),
            "audio/webm" | "audio/mp4" | "video/webm" | "video/mp4"
        ) {
            return None;
        }
        let codecs = fields.find_map(|s| {
            let (k, v) = s.split_once('=')?;
            k.trim()
                .eq_ignore_ascii_case("codecs")
                .then(|| v.trim().trim_matches('"'))
        })?;
        let rank = api
            .formats
            .iter()
            .position(|(m, c)| m == &mime && codecs.contains(c));
        Some(Self {
            url,
            mime,
            itag,
            size,
            rank,
            modified: modified.map(str::to_owned),
            bitrate: number(&v["bitrate"], -1),
            channels: number(&v["audioChannels"], 2),
            default: boolean(&v["audioTrack"]["audioIsDefault"], true),
            drc: boolean(&v["isDrc"], false),
        })
    }
}
pub(super) fn choose(
    api: &config::Api,
    v: &Value,
    itag: Option<i32>,
) -> Result<Option<Format>, TrackError> {
    let live = boolean(&v["videoDetails"]["isLive"], false)
        || (v["playabilityStatus"]["status"] == "OK"
            && v["playabilityStatus"]["reason"]
                .as_str()
                .is_some_and(|r| r.contains("This live event has ended")));
    let data = &v["streamingData"];
    let mut best = None;
    let mut original_found = false;
    let mut types = Vec::new();
    let mut skipped = None;
    for item in values(&data["formats"])
        .chain(values(&data["adaptiveFormats"]))
        .take(1024)
    {
        let Some(f) = Format::parse(api, item, live) else {
            skipped = Some(number(&item["itag"], -1));
            continue;
        };
        if let Some(tag) = itag {
            if f.itag == i64::from(tag) {
                return Ok(Some(f));
            }
        } else {
            // The first original invalidates the default choice, even one with a better bitrate.
            let name = item["audioTrack"]["displayName"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let original = name.contains("original") && !name.contains("descriptive");
            if original && !original_found {
                original_found = true;
                best = None;
            }
            if (original || (!original_found && f.default))
                && f.rank.is_some()
                && best.as_ref().is_none_or(|old| f.better(old))
            {
                best = Some(f);
            }
        }
        if let Some(mime) = item["mimeType"].as_str().filter(|s| {
            s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" /;.,=\"_-".contains(&b))
        }) {
            types.push(mime)
        }
    }
    if best.is_none() && itag.is_none() {
        if let Some(tag) = skipped {
            tracing::warn!(target: "dev.lavalink.youtube.clients.skeleton.StreamingNonMusicClient", "Loading formats either failed to load or were skipped due to missing fields, itag: {tag}, incomplete format or unavailable URL");
        }
        return Err(fail(format!(
            "No supported audio streams available, available types: {}",
            types.join(", ")
        ))
        .because(if data.is_null() {
            Reason::Changed
        } else {
            Reason::Denied
        }));
    }
    Ok(best)
}

pub(super) struct Cached {
    client: &'static str,
    id: String,
    expires: u64,
    revision: u64,
    format: Format,
}

pub(super) fn track_token(user: Option<&Value>) -> bool {
    user.is_some_and(|v| v.get("oauth-token").is_some() || v.get("vr-oauth-token").is_some())
}

impl Session {
    pub fn remember(&self, p: &Profile, id: &str, v: &Value, revision: u64) {
        if !p.playable()
            || v["playabilityStatus"]["status"] != "OK"
            || revision != self.auth.revision.load(Ordering::SeqCst)
            || p.account().is_some() && revision != 0
        {
            return;
        }
        let Ok(Some(format)) = choose(&self.data.api, v, None) else {
            return;
        };
        let Some(expire) = format.expires() else {
            return;
        };
        let expires = expire.saturating_sub(30);
        let time = now();
        if expires <= time
            || format.live(boolean(&v["videoDetails"]["isLive"], false))
            || format
                .url
                .query_pairs()
                .any(|(k, _)| matches!(k.as_ref(), "pot" | "access_token" | "oauth-token"))
        {
            return;
        }
        let mut entries = self.cache.players.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|e| e.expires > time && (e.client != p.name || e.id != id));
        if entries.len() >= 64 {
            entries.pop_front();
        }
        entries.push_back(Cached {
            client: p.name,
            id: id.into(),
            expires,
            revision,
            format,
        });
    }
    pub fn cached(&self, p: &Profile, id: &str, user: Option<&Value>) -> Option<Format> {
        if track_token(user) {
            return None;
        }
        let revision = self.auth.revision.load(Ordering::SeqCst);
        let mut entries = self.cache.players.lock().unwrap_or_else(|e| e.into_inner());
        let time = now();
        entries.retain(|e| e.expires > time && e.revision == revision);
        entries
            .iter()
            .find(|e| e.client == p.name && e.id == id)
            .map(|e| e.format.clone())
    }
    pub fn forget(&self, p: &Profile, id: &str) {
        self.cache
            .players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|e| e.client != p.name || e.id != id);
    }
}
