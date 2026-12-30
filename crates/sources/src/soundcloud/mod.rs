//! SoundCloud source with the additional formats (docs/inventory/70-additions.md).
mod client;
mod play;
mod track_data;

use crate::{
    Item, LoadResult, Playback, Reference, Source, Track,
    http::{Client, MAX_IDENTIFIER, Response, data},
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;
use track::{Reason, Severity, TrackError};
use track_data::track;
use url::Url;

type Result<T> = std::result::Result<T, TrackError>;
const API: &str = "https://api-v2.soundcloud.com";
const MAX_PAGE: usize = 8 << 20;
const MAX_TRACKS: usize = 5000;
const MAX_PLAYLIST_BYTES: usize = 16 << 20;
const BATCH: usize = 50;
const TRACK: &str = "Loading track from SoundCloud failed.";
const PLAYLIST: &str = "Loading playlist from SoundCloud failed.";
const LIKES: &str = "Loading liked tracks from SoundCloud failed.";
const SEARCH: &str = "Loading search results from SoundCloud failed.";

tokio::task_local! {
    pub(crate) static MIRROR: ();
}

fn preview(v: &Value) -> bool {
    v["monetization_model"] == "SUB_HIGH_TIER" || v["policy"] == "SNIP"
}

fn mirrored_preview(v: &Value) -> bool {
    preview(v) && MIRROR.try_with(|_| ()).is_ok()
}

#[test]
fn mirrors_skip_previews_even_when_search_includes_them() {
    let mut sc = SoundCloud {
        client: Client::new(crate::tls_roots().unwrap(), Default::default()),
        config: Config::default(),
        id: Arc::default(),
    };
    let mut song = serde_json::json!({"full_duration":320000,"artwork_url":"a",
        "media":{"transcodings":[{"url":"audio","format":{"protocol":"progressive","mime_type":"audio/mpeg"}}]}});
    let mut excerpt = song.clone();
    excerpt["monetization_model"] = "SUB_HIGH_TIER".into();
    song["title"] = "complete".into();
    let body = serde_json::json!({"collection":[excerpt,song]});
    for filter in [false, true] {
        sc.config.filter_out_preview_tracks = filter;
        let tracks = || match sc.collection(&body, None) {
            LoadResult::Search(tracks) => tracks,
            _ => panic!("empty search"),
        };
        let selected = MIRROR.sync_scope((), tracks);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].info.title, "complete");
        assert_eq!(tracks().len(), if filter { 1 } else { 2 });
    }
}

#[derive(Clone, Copy)]
pub struct Config {
    pub search_enabled: bool,
    pub filter_out_preview_tracks: bool,
    pub frame_buffer_duration_ms: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            search_enabled: true,
            filter_out_preview_tracks: false,
            frame_buffer_duration_ms: 5000,
        }
    }
}

pub fn new(client: Client, config: Config) -> Box<dyn Source> {
    Box::new(SoundCloud {
        client,
        config,
        id: Arc::default(),
    })
}

#[derive(Clone)]
struct SoundCloud {
    client: Client,
    config: Config,
    id: Arc<Mutex<client::ClientId>>,
}

impl Source for SoundCloud {
    fn name(&self) -> &str {
        "soundcloud"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>>> {
        Box::pin(async move { Ok(self.lookup(&r.identifier, None).await?.map(Item::Result)) })
    }
    fn load_page<'a>(
        &'a self,
        r: &'a Reference,
        page: &'a mut crate::Page,
    ) -> BoxFuture<'a, Result<Option<Item>>> {
        Box::pin(async move {
            Ok(self
                .lookup(&r.identifier, Some(page))
                .await?
                .map(Item::Result))
        })
    }
    fn open(&self, track: &Track, on: &Playback) -> Result<Box<dyn media::Reader>> {
        self.play(track, on)
    }
}

fn fault(cause: &str) -> TrackError {
    TrackError::new(Severity::Fault, "").caused_by(cause)
}
fn runtime(mut e: TrackError) -> TrackError {
    if let Some(first) = e.causes.first() {
        e.causes
            .insert(0, format!("java.lang.RuntimeException: {first}"));
        e.message.clear();
    }
    e
}
fn context(message: &'static str) -> impl Fn(TrackError) -> TrackError {
    move |mut e| {
        e.message = message.into();
        e.severity = Severity::Suspicious;
        e
    }
}
async fn json(r: Response) -> Result<Value> {
    let reason = Reason::http(r.status);
    let b = r.bytes(MAX_PAGE).await?;
    data::json(&b).ok_or_else(|| {
        if b.iter().find(|c|!c.is_ascii_whitespace()) == Some(&b'<') {
            fault("com.fasterxml.jackson.core.JsonParseException: Unexpected character ('<' (code 60)): expected a valid value (JSON String, Number, Array, Object or token 'null', 'true' or 'false')")
        } else {
            fault("com.fasterxml.jackson.core.JsonParseException: Invalid JSON")
        }
    }).map_err(|e| e.because(reason))
}

fn slug_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')
}
fn slug(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(slug_byte)
}

fn path(id: &str) -> &str {
    let url = id
        .strip_prefix("https://")
        .or_else(|| id.strip_prefix("http://"))
        .unwrap_or(id);
    url.split_once('?').map_or(url, |p| p.0)
}

#[derive(PartialEq, Eq, Debug)]
enum Kind {
    Track,
    Set,
    Likes,
}

fn kind(id: &str) -> Option<Kind> {
    let p = path(id);
    let p = p.strip_prefix("www.").unwrap_or(p);
    let p = p
        .strip_prefix("m.")
        .unwrap_or(p)
        .strip_prefix("soundcloud.com/")?;
    let mut parts = p.split('/');
    let user = parts.next()?;
    let name = parts.next()?;
    let extra = parts.next();
    let end = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if slug(user) && slug(name) && end.is_none() {
        if extra.is_none_or(str::is_empty) {
            return Some(if name == "likes" {
                Kind::Likes
            } else {
                Kind::Track
            });
        }
        if extra?.strip_prefix("s-").is_some_and(slug) {
            return Some(Kind::Track);
        }
    }
    let valid = |s: &str| !s.is_empty() && s.bytes().all(|b| slug_byte(b) || b == b':');
    (name == "sets" && valid(user) && valid(extra?) && end.is_none_or(|s| s.is_empty() || valid(s)))
        .then_some(Kind::Set)
}

fn search(id: &str) -> Option<(&str, u32, u32)> {
    let rest = id.strip_prefix("scsearch")?;
    if let Some(q) = rest.strip_prefix(':') {
        return Some((q.trim_matches(|c| c <= ' '), 0, 10));
    }
    let (page, query) = rest.strip_prefix('[')?.split_once("]:")?;
    let (offset, limit) = page.split_once(',')?;
    let parse = |s: &str| {
        (s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let query = query.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{b}');
    let query = query.trim_end_matches(['\n', '\r']);
    (!query.contains(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}'])).then_some((
        query,
        parse(offset)?,
        parse(limit)?.min(200),
    ))
}

fn liked_user(html: &str) -> Option<(&str, &str)> {
    html.split("\"urn\":\"soundcloud:users:")
        .skip(1)
        .find_map(|s| {
            let (id, rest) = s.split_once("\",\"username\":\"")?;
            let name = rest.split_once('"')?.0;
            (!id.is_empty() && !name.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                .then_some((id, name))
        })
}

fn api(endpoint: &str, params: &[(&str, &str)]) -> String {
    let mut url = Url::parse(API).expect("fixed URL");
    url.set_path(endpoint);
    url.query_pairs_mut().extend_pairs(params);
    url.into()
}

impl SoundCloud {
    async fn lookup(
        &self,
        input: &str,
        page: Option<&mut crate::Page>,
    ) -> Result<Option<LoadResult>> {
        if !input.starts_with("scsearch:")
            && input.contains(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}'])
        {
            return Ok(None);
        }
        let mobile;
        let short;
        let desktop;
        let simple = |s: &str| slug(s.strip_suffix('/').unwrap_or(s));
        let id = if path(input)
            .strip_prefix("soundcloud.app.goo.gl/")
            .is_some_and(simple)
        {
            mobile = self.mobile(input).await?;
            &mobile
        } else {
            input
        };
        let id = if id.starts_with("https://")
            && path(id)
                .strip_prefix("on.soundcloud.com/")
                .is_some_and(simple)
        {
            short = self.short(id).await?;
            &short
        } else {
            id
        };
        let id = if let Some(rest) = id.strip_prefix("https://m.") {
            desktop = format!("https://{rest}");
            &desktop
        } else {
            id
        };
        if self.config.search_enabled
            && let Some((q, offset, limit)) = search(id)
        {
            let url = api(
                "search/tracks",
                &[
                    ("q", q),
                    ("offset", &offset.to_string()),
                    ("limit", &limit.to_string()),
                ],
            );
            // SRC-125: even an HTTP error may contain a collection.
            let body = json(self.get(&url).await.map_err(context(SEARCH))?)
                .await
                .map_err(context(SEARCH))?;
            return Ok(Some(self.collection(&body, None)));
        }
        Ok(Some(match kind(id) {
            Some(Kind::Track) => self
                .single(id, true)
                .await?
                .map_or(LoadResult::Empty, LoadResult::Track),
            Some(Kind::Set) => self.playlist(id, page).await?,
            Some(Kind::Likes) => {
                client::require_host(id)?;
                self.likes(id, page).await.map_err(context(LIKES))?
            }
            None => return Ok(None),
        }))
    }
    async fn resolve(&self, id: &str) -> Result<Value> {
        let r = self.get(&api("resolve", &[("url", id)])).await?;
        if r.status == 404 {
            return Ok(Value::Null);
        }
        r.require_success("video page response")?;
        json(r).await
    }
    fn filtered(&self, v: &Value) -> bool {
        (self.config.filter_out_preview_tracks && v["monetization_model"] == "SUB_HIGH_TIER")
            || mirrored_preview(v)
    }
    async fn single(&self, id: &str, filter: bool) -> Result<Option<Track>> {
        let v = self.resolve(id).await.map_err(context(TRACK))?;
        if v["kind"] != "track" {
            return Err(
                TrackError::new(Severity::Common, "This track is not available").because(
                    if v.is_null() || v.get("kind").is_some() {
                        Reason::Missing
                    } else {
                        Reason::Changed
                    },
                ),
            );
        }
        if preview(&v) {
            let _ = crate::CHECK
                .try_with(|s| s.preview.store(true, std::sync::atomic::Ordering::Relaxed));
        }
        if filter && self.filtered(&v) {
            return Ok(None);
        }
        track(&v).map(Some)
    }
    async fn likes(&self, id: &str, page: Option<&mut crate::Page>) -> Result<LoadResult> {
        let r = self.get(id).await?;
        if r.status == 404 {
            return Ok(LoadResult::Empty);
        }
        r.require_success("track list response")?;
        let html = r.bytes(MAX_PAGE).await?;
        let html = String::from_utf8_lossy(&html);
        let Some((user, name)) = liked_user(&html) else {
            return Ok(LoadResult::Empty);
        };
        let offset = page
            .as_ref()
            .and_then(|p| p.current.token.as_deref())
            .unwrap_or("0");
        let url = api(
            &format!("users/{user}/likes"),
            &[("limit", "200"), ("offset", offset)],
        );
        let r = self.get(&url).await?;
        r.require_success("liked tracks response")?;
        let body = json(r).await?;
        let mut result = self.collection(&body, Some(name));
        if let Some(page) = page
            && let LoadResult::Playlist { tracks, .. } = &mut result
        {
            let token = body["next_href"]
                .as_str()
                .and_then(|s| Url::parse(s).ok())
                .and_then(|u| {
                    u.query_pairs()
                        .find(|(k, _)| k == "offset")
                        .map(|(_, v)| v.into_owned())
                });
            page.slice(tracks, token.as_ref().map(|_| page.current.offset + 1));
            if let Some(next) = &mut page.next {
                next.token = if next.offset == page.current.offset {
                    page.current.token.clone()
                } else {
                    token
                };
            }
        }
        Ok(result)
    }
    fn collection(&self, body: &Value, liked: Option<&str>) -> LoadResult {
        let mut tracks = Vec::new();
        for entry in data::values(&body["collection"]).take(200) {
            let v = if liked.is_some() {
                &entry["track"]
            } else {
                entry
            };
            if v.is_null() || (liked.is_some() && v["policy"] == "BLOCK") || self.filtered(v) {
                continue;
            }
            if let Some(t) = track_data::playable(v, None) {
                tracks.push(t);
            }
        }
        if tracks.is_empty() {
            LoadResult::Empty
        } else if let Some(name) = liked {
            LoadResult::Playlist {
                name: format!("Liked by {name}"),
                selected_track: -1,
                plugin_info: serde_json::json!({}),
                tracks,
            }
        } else {
            LoadResult::Search(tracks)
        }
    }
    async fn batch(&self, ids: &[String]) -> Result<Value> {
        let url = api("tracks", &[("ids", &ids.join(","))]);
        let response = self.get(&url).await.map_err(context(PLAYLIST))?;
        response
            .require_success("track list response")
            .map_err(context(PLAYLIST))?;
        json(response).await.map_err(context(PLAYLIST))
    }
    async fn playlist(&self, id: &str, page: Option<&mut crate::Page>) -> Result<LoadResult> {
        let root = self.resolve(id).await.map_err(context(PLAYLIST))?;
        if root.is_null() {
            return Err(fault(
                "java.lang.NullPointerException: Cannot invoke \"com.sedmelluq.discord.lavaplayer.tools.JsonBrowser.get(String)\" because \"playlistData\" is null",
            ));
        }
        let name = data::text(&root["title"]).unwrap_or_default();
        let permalink = root["permalink"]
            .as_str()
            .filter(|s| s.len() <= 256 && slug(s))
            .unwrap_or_default();
        let ids = data::values(&root["tracks"])
            .take(MAX_TRACKS + 1)
            .map(|t| data::text(&t["id"]).unwrap_or_default())
            .collect::<Vec<_>>();
        let too_large = || context(PLAYLIST)(fault("java.io.IOException: Response too large"));
        if ids.len() > MAX_TRACKS {
            return Err(too_large());
        }
        if let Some(page) = page {
            let mut tracks = Vec::new();
            let mut bytes = 0;
            let mut end = page.current.offset.min(ids.len());
            'batches: while end < ids.len() {
                let batch = &ids[end..ids.len().min(end + BATCH.min(page.size + 1 - tracks.len()))];
                let body = self.batch(batch).await?;
                let mut found = HashMap::new();
                for v in data::values(&body) {
                    if v["policy"] != "BLOCK"
                        && let Some(t) = track_data::playable(v, Some(permalink))
                    {
                        found.insert(data::text(&v["id"]).unwrap_or_default(), t);
                    }
                }
                for id in batch {
                    if let Some(t) = found.get(id) {
                        // The rest may contain only blocked titles.
                        if tracks.len() == page.size {
                            break 'batches;
                        }
                        bytes += crate::loads::track_size(t);
                        if bytes > MAX_PLAYLIST_BYTES {
                            return Err(too_large());
                        }
                        tracks.push(t.clone());
                    }
                    end += 1;
                }
            }
            page.slice(&mut tracks, (end < ids.len()).then_some(end));
            return Ok(LoadResult::Playlist {
                name,
                selected_track: -1,
                plugin_info: serde_json::json!({}),
                tracks,
            });
        }
        let positions = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect::<HashMap<_, _>>();
        let mut tracks = Vec::new();
        let mut bytes = 0;
        for batch in ids.chunks(BATCH) {
            let body = self.batch(batch).await?;
            for v in data::values(&body) {
                if v["policy"] == "BLOCK" || mirrored_preview(v) {
                    continue;
                }
                if let Some(t) = track_data::playable(v, Some(permalink)) {
                    bytes += crate::loads::track_size(&t);
                    if tracks.len() >= MAX_TRACKS || bytes > MAX_PLAYLIST_BYTES {
                        return Err(too_large());
                    }
                    let id = data::text(&v["id"]).unwrap_or_default();
                    tracks.push((positions.get(id.as_str()).copied().unwrap_or(usize::MAX), t));
                }
            }
        }
        tracks.sort_by_key(|(index, _)| *index);
        Ok(LoadResult::Playlist {
            name,
            selected_track: -1,
            plugin_info: serde_json::json!({}),
            tracks: tracks.into_iter().map(|(_, t)| t).collect(),
        })
    }
}

#[cfg(all(test, feature = "soundcloud-tests"))]
#[path = "../../reference/soundcloud/live.rs"]
mod live;

#[cfg(fuzzing)]
pub(crate) fn fuzz(kind: u8, text: &str) {
    match kind % 5 {
        0 => {
            let _ = (self::kind(text), search(text));
        }
        1 => {
            let _ = liked_user(text);
        }
        2 => client::fuzz(text),
        3 => play::fuzz(text),
        _ => {
            if let Some(v) = data::json(text.as_bytes()) {
                for v in std::iter::once(&v).chain(data::values(&v["collection"])) {
                    let _ = track_data::playable(v, None);
                }
            }
        }
    }
}
