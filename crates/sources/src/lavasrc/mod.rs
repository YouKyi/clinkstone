//! LavaSrc 4.8.3. Provider searches only happen on the playback thread.
mod apple;
mod config;
mod deezer;
mod direct;
mod extra;
mod jiosaavn;
mod lyrics;
pub(crate) mod mirror;
mod partner;
mod qobuz;
#[cfg(all(test, feature = "lavasrc-tests"))]
#[path = "../../reference/lavasrc/replay.rs"]
mod replay;
mod search;
mod spotify;
#[cfg(test)]
mod tests;
mod tidal;
mod vk;
mod yandex;
mod ytdlp;

use crate::{
    HttpInput, Item, LoadResult, Playback, Reference, Source, Sources, Track,
    http::{
        self, Client, Method, Request,
        data::{boolean, number, values},
    },
    sites::{self, fault},
};
pub use config::{INVALID, LavaSrc, MISSING_SEARCH_LIMIT, install, install_at, with_providers};
use extra::Details;
pub use extra::plugin_info;
use futures_util::{StreamExt, future::BoxFuture, stream};
pub use lyrics::lrclib;
pub use search::Search;
use serde_json::{Value, json};
use std::sync::{Arc, RwLock, Weak};
use tokio::sync::Mutex;
use track::{Severity, TrackError, TrackInfo};
use url::Url;

type Result<T> = std::result::Result<T, TrackError>;
pub const PLUGIN: &str = "lavasrc-plugin";
type Outcome = Result<Option<Item>>;
const MAX_TRACKS: usize = 10000;
const MAX_LIST: usize = 16 << 20;
const LOG: &str = "com.github.topi314.lavasrc.plugin.LavaSrcPlugin";

// The expressions are constant and compiled only once.
macro_rules! pattern {
    ($s:literal) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($s).expect("constant expression"));
        &*RE
    }};
}
use pattern;

struct Api {
    name: &'static str,
    client: Client,
    config: Value,
    token: Mutex<Option<Token>>,
    anonymous: Mutex<Option<Token>>,
}

struct Token {
    value: String,
    extra: Option<String>,
    until: i64,
}

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

struct Manager {
    name: &'static str,
    settings: Arc<RwLock<Arc<Api>>>,
    mirrors: Arc<mirror::Providers>,
    buffer: u64,
}

impl Manager {
    fn api(&self) -> Arc<Api> {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Source for Manager {
    fn name(&self) -> &str {
        self.name
    }
    fn decode(&self, track: Track, encoded: &str) -> std::result::Result<Track, track::CodecError> {
        extra::decode(track, encoded)
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Outcome> {
        self.lookup(r, None)
    }
    fn load_page<'a>(
        &'a self,
        r: &'a Reference,
        page: &'a mut crate::Page,
    ) -> BoxFuture<'a, Outcome> {
        self.lookup(r, Some(page))
    }
    fn open(&self, track: &Track, on: &Playback) -> Result<Box<dyn media::Reader>> {
        self.play(track, on)
    }
}

impl Manager {
    fn lookup<'a>(
        &'a self,
        r: &'a Reference,
        page: Option<&'a mut crate::Page>,
    ) -> BoxFuture<'a, Outcome> {
        Box::pin(async move {
            let api = self.api();
            let id = r.identifier.as_str();
            match self.name {
                "spotify" => api.spotify(id, page).await,
                "applemusic" => api.apple(id, page).await,
                "deezer" => api.deezer(id, page).await,
                "jiosaavn" => api.jio(id, page).await,
                "tidal" => api.tidal(id, page).await,
                "youtube" => api.ytdlp(id).await,
                "flowery-tts" => direct::flowery(id),
                "vkmusic" => api.vk(id, page).await,
                "yandexmusic" => api.yandex(id, page).await,
                "qobuz" => api.qobuz(id, page).await,
                _ => Ok(None),
            }
        })
    }

    fn play(&self, track: &Track, on: &Playback) -> Result<Box<dyn media::Reader>> {
        let api = self.api();
        let info = &track.info;
        let (url, probe) = match self.name {
            "flowery-tts" => api.tts(info)?,
            "youtube" => {
                let (url, probe, size) = on.wait(api.youtube_stream(info))?;
                if !info.is_stream && !url.contains("rn=") && !is_hls(&url) {
                    let input =
                        ytdlp::input(on, api.client.clone(), &url, size, self.buffer, info.length)?;
                    return media::open(probe, input);
                }
                (url, probe)
            }
            "vkmusic" => (on.wait(api.vk_stream(&info.identifier))?, "mp3"),
            "qobuz" => (on.wait(api.qb_stream(&info.identifier))?, "mp3"),
            "yandexmusic" => match on.wait(api.ym_stream(&info.identifier))? {
                Some(url) => (url, "mp3"),
                None => return self.mirrors.open(track, on),
            },
            _ => {
                let details =
                    Details::read(&track.source_data).map_err(|e| crate::playing(e.to_string()))?;
                if !details.preview
                    || !matches!(self.name, "spotify" | "applemusic" | "deezer" | "jiosaavn")
                {
                    return self.mirrors.open(track, on);
                }
                (
                    details.preview_url.ok_or_else(|| {
                        TrackError::new(Severity::Common, "No preview url found")
                            .caused_by("java.lang.IllegalArgumentException")
                    })?,
                    if matches!(self.name, "applemusic" | "jiosaavn") {
                        "mp4"
                    } else {
                        "mp3"
                    },
                )
            }
        };
        if is_hls(&url) {
            let segments = on.wait(crate::hls::Segments::new(api.client.clone(), url, true))?;
            return crate::hls::open(HttpInput::from_source(on, segments, self.buffer));
        }
        let input = HttpInput::open(on, api.client.clone(), &url, self.buffer, info.length)?;
        media::open(probe, input)
    }
}

fn is_hls(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| u.path().ends_with(".m3u8"))
}

impl Api {
    fn new(name: &'static str, client: Client, config: Value) -> Self {
        Self {
            name,
            client,
            config,
            token: Mutex::default(),
            anonymous: Mutex::default(),
        }
    }
    fn option<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.config[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(default)
    }
    fn limit(&self, key: &str, default: usize) -> usize {
        usize::try_from(number(&self.config[key], 0))
            .ok()
            .filter(|&n| n > 0)
            .unwrap_or(default)
            .min(MAX_TRACKS)
    }
    async fn json(&self, mut req: Request) -> Result<Value> {
        req.cookies = false;
        let res = self.client.request(req).await?;
        if matches!(res.status, 404 | 204) {
            return Ok(Value::Null);
        }
        if !res.success() {
            return Err(
                TrackError::new(Severity::Suspicious, "Server responded with an error.").caused_by(
                    format!(
                        "java.lang.IllegalStateException: Response code from channel info is {}",
                        res.status
                    ),
                ),
            );
        }
        sites::json(&res.bytes(sites::MAX_PAGE).await?).map_err(|mut e| {
            if let Some(first) = e.causes.first() {
                e.causes
                    .insert(0, format!("java.lang.RuntimeException: {first}"));
            }
            e
        })
    }
}

fn header(req: &mut Request, name: &'static str, value: &str) -> Result<()> {
    let v = value
        .parse()
        .map_err(|_| fault("java.lang.IllegalArgumentException: Invalid HTTP header"))?;
    req.headers.insert(name, v);
    Ok(())
}

fn post(url: &str, body: String, kind: &str) -> Result<Request> {
    let mut r = Request::get(url);
    r.method = Method::POST;
    r.body = body.into();
    header(&mut r, "content-type", kind)?;
    Ok(r)
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
fn text(v: &Value) -> Option<String> {
    if v.is_object() || v.is_array() || v.as_str().is_some_and(|s| s.len() > http::MAX_IDENTIFIER) {
        return None;
    }
    http::data::text(v)
}
fn string(v: &Value) -> String {
    text(v).unwrap_or_default()
}
fn nullable(v: &Value) -> String {
    text(v).unwrap_or_else(|| "null".into())
}
fn names(v: &Value) -> String {
    values(v)
        .take(100)
        .filter_map(|a| text(&a["name"]))
        .collect::<Vec<_>>()
        .join(", ")
}
fn seconds(v: &Value) -> i64 {
    number(v, 0).wrapping_mul(1000)
}
fn item(v: LoadResult) -> Option<Item> {
    Some(Item::Result(v))
}
fn empty() -> Option<Item> {
    item(LoadResult::Empty)
}
fn one(track: Option<Track>) -> Option<Item> {
    track.map_or_else(|| Some(sites::null_text()), |t| item(LoadResult::Track(t)))
}

fn tracks(input: impl Iterator<Item = Option<Track>>) -> Vec<Track> {
    let mut bytes = 0;
    input
        .take(MAX_TRACKS)
        .filter_map(|t| {
            if t.is_none() {
                tracing::warn!(target: LOG,"Incomplete track ignored during loading");
            }
            t
        })
        .take_while(|t| {
            bytes += crate::loads::track_size(t);
            bytes <= MAX_LIST
        })
        .collect()
}
fn search(list: Vec<Track>) -> Option<Item> {
    if list.is_empty() {
        empty()
    } else {
        item(LoadResult::Search(list))
    }
}

fn playlist(
    kind: &str,
    name: String,
    list: Vec<Track>,
    url: Option<String>,
    art: Option<String>,
    author: Option<String>,
    total: Option<i64>,
) -> Option<Item> {
    let plugin_info = if kind.is_empty() {
        json!({})
    } else {
        json!({"type":kind,"url":extra::public_url(url),"artworkUrl":extra::public_url(art),"author":author,"totalTracks":total})
    };
    item(LoadResult::Playlist {
        name,
        selected_track: -1,
        tracks: list,
        plugin_info,
    })
}
fn recommendations(
    name: &str,
    list: Vec<Track>,
    url: Option<String>,
    author: Option<&str>,
) -> Option<Item> {
    if list.is_empty() {
        return empty();
    }
    let count = list.len();
    playlist(
        "recommendations",
        format!("{name} Recommendations"),
        list,
        url,
        None,
        author.map(str::to_owned),
        Some(count as i64),
    )
}

// Only pages whose number is announced are fetched ahead. "next" remains the stop criterion.
async fn pages<F, Fut>(
    total: i64,
    step: usize,
    limit: usize,
    page: Option<&mut crate::Page>,
    fetch: F,
) -> Result<Vec<Track>>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<(Vec<Track>, bool)>>,
{
    if let Some(page) = page {
        for _ in 0..100 {
            let offset = page.current.offset;
            let (mut rows, more) = fetch(offset).await?;
            if !rows.is_empty() || !more {
                page.slice(&mut rows, more.then_some(offset + step));
                return Ok(rows);
            }
            page.current.offset += step;
            page.current.skip = 0;
        }
        return Err(TrackError::new(
            Severity::Suspicious,
            "Too many empty pages.",
        ));
    }
    let count = limit.min(MAX_TRACKS.div_ceil(step));
    let known = usize::try_from(total)
        .unwrap_or_default()
        .div_ceil(step)
        .min(count);
    let mut all = Vec::new();
    let mut bytes = 0;
    let mut start = 0;
    while start < count {
        let end = known.max(start + 1).min(count);
        let mut jobs = stream::iter(start..end)
            .map(|p| fetch(p * step))
            .buffered(3);
        while let Some(page) = jobs.next().await {
            let (rows, next) = page?;
            for track in rows {
                bytes += crate::loads::track_size(&track);
                if all.len() >= MAX_TRACKS || bytes > MAX_LIST {
                    return Ok(all);
                }
                all.push(track);
            }
            if !next {
                return Ok(all);
            }
        }
        start = end;
    }
    Ok(all)
}
