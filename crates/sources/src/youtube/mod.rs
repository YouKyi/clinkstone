//! YouTube source, also usable as a built-in source.
mod api;
mod cipher;
mod config;
mod format;
mod id;
mod live;
mod metadata;
mod oauth;
#[cfg(test)]
#[path = "../../reference/youtube/outage.rs"]
mod outage;
mod playback;
#[cfg(test)]
#[path = "../../reference/youtube/real.rs"]
mod real;
#[cfg(all(test, feature = "youtube-tests"))]
#[path = "../../reference/youtube/run.rs"]
mod replay;
#[cfg(test)]
mod tests;

use crate::{
    Item, LoadResult, Playback, Reference, Source, Track,
    http::{self, Client, Request, Response, header},
};
pub use config::{AccountOptions, BACKUP, ClientOptions, OAuth, Options, Pot, RemoteCipher};
use config::{Data, Profile};
use futures_util::future::BoxFuture;
use id::Target;
use media::Reader;
use metadata::Extract;
pub use oauth::{Account, DevicePrompt, RestError};
pub use playback::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Mutex, time::Instant};
use track::{Reason, Severity, TrackError, TrackInfo, UNKNOWN_LENGTH};
use url::Url;

pub const VERSION: &str = "7e11ffa8e378047f92cf6f61306be769d3bddb80";
pub const PLUGIN: &str = "youtube-plugin";
const MANAGER: &str = "dev.lavalink.youtube.YoutubeAudioSourceManager";
const LOADER: &str = "dev.lavalink.youtube.plugin.YoutubePluginLoader";
const PRIVATE: &str = "This is a private video.";
/// YouTube takes about 3.5 s to answer a broad search such as "music", more than the
/// usual 3 s. Every client waits for the same answer, so a second silence is enough.
const SEARCH_WAIT: Duration = Duration::from_secs(6);
const SEARCH_LIMIT: Duration = Duration::from_secs(12);
const MISMATCH: &str = "The video returned is not what was requested.";

fn fail(msg: impl Into<String>) -> TrackError {
    TrackError::new(Severity::Common, msg)
}
fn suspicious(msg: impl Into<String>) -> TrackError {
    TrackError::new(Severity::Suspicious, msg)
}

// A profile that understands the rejection takes precedence over one that cannot read the response.
fn diagnostic(failures: &[(usize, TrackError)]) -> Option<Reason> {
    failures
        .iter()
        .filter_map(|(_, e)| e.reason)
        .min_by_key(|r| match r {
            Reason::Missing => 0,
            Reason::Denied => 1,
            Reason::Limited => 2,
            Reason::Network => 3,
            Reason::Unavailable => 4,
            Reason::Changed => 5,
        })
}

#[derive(Default)]
struct Counters {
    success: AtomicU64,
    empty: AtomicU64,
    denied: AtomicU64,
    login: AtomicU64,
    script: AtomicU64,
    http: AtomicU64,
    failed: AtomicBool,
}
impl Counters {
    fn record(&self, err: Option<&TrackError>, empty: bool) {
        let number = match err.map(|e| e.message.as_str()) {
            None if empty => &self.empty,
            None => &self.success,
            Some(s) if s.contains("requires login") || s.contains("age verification") => {
                &self.login
            }
            Some(s) if s.contains("script") || s.contains("jsUrl") => &self.script,
            Some(s)
                if s.contains("status code")
                    || s.contains("Connecting")
                    || s.contains("HTTP")
                    || s.contains("java.io.") =>
            {
                &self.http
            }
            _ => &self.denied,
        };
        number.fetch_add(1, Ordering::Relaxed);
        self.failed.store(err.is_some(), Ordering::Relaxed);
    }
}

// A /player failure may concern the video alone. Only a second HTTP rejection
// from the audio server, after renewal, changes the profile's priority.
#[derive(Default)]
struct Availability {
    retry_at: std::sync::Mutex<Option<Instant>>,
    trial: Mutex<()>,
}
impl Availability {
    fn retry_at(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.retry_at.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn refused(&self) {
        *self.retry_at() = Some(Instant::now() + Duration::from_secs(600));
    }
    fn ready(&self) {
        *self.retry_at() = None;
    }
    fn probe(&self) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>, tokio::sync::TryLockError> {
        self.retry_at()
            .is_some()
            .then(|| self.trial.try_lock())
            .transpose()
    }
}

#[derive(Default)]
struct Cache {
    visitor: Mutex<Option<(Instant, String)>>,
    version: Mutex<Option<Option<String>>>,
    timestamp: Mutex<Option<(Instant, Result<String, TrackError>)>>,
    script: Mutex<Option<Arc<cipher::Script>>>,
    players: std::sync::Mutex<VecDeque<format::Cached>>,
}

struct Session {
    client: Client,
    options: Arc<Options>,
    profiles: Arc<Vec<Profile>>,
    data: Data,
    auth: Arc<oauth::Auth>,
    cache: Cache,
}

#[derive(Clone)]
pub struct YouTube(Arc<RwLock<Arc<Session>>>);

async fn read_data(options: &Options) -> Result<Data, TrackError> {
    let Some(dir) = options.directory.clone() else {
        return Data::read(None);
    };
    crate::blocking(move || Data::read(Some(&dir))).await
}

pub async fn new(client: Client, mut options: Options) -> Result<YouTube, TrackError> {
    if options
        .remote_cipher
        .take()
        .as_ref()
        .and_then(|c| c.url.as_deref())
        .is_some_and(|s| !s.is_empty())
    {
        tracing::warn!(target: LOADER, "Ignoring plugins.youtube.remoteCipher.url because only direct playback URLs are supported.");
    }
    if options.clients.as_ref().is_some_and(|c| c.len() > 64) {
        return Err(fail("Too many YouTube clients."));
    }
    let data = read_data(&options).await?;
    let profiles = if options.enabled {
        options.profiles()
    } else {
        vec![]
    };
    let auth = oauth::Auth::new(options.pot.take().unwrap_or_default());
    let oauth = std::mem::take(&mut options.oauth);
    let s = Arc::new(Session {
        client,
        options: Arc::new(options),
        profiles: Arc::new(profiles),
        data,
        auth: Arc::new(auth),
        cache: Cache::default(),
    });
    if s.options.enabled {
        if !s.profiles.iter().any(Profile::playable) {
            tracing::warn!(target: LOADER, "No YouTube client can play direct URLs. Add ANDROID_VR, IOS, ANDROID_MUSIC or ANDROID to plugins.youtube.clients with playback enabled.");
        }
        s.initialize(oauth).await?;
        let ids = s
            .profiles
            .iter()
            .map(|p| s.identity(p).id())
            .collect::<Vec<_>>()
            .join(", ");
        tracing::info!(target: LOADER, "YouTube source initialised with clients: {ids} ");
    }
    Ok(YouTube(Arc::new(RwLock::new(s))))
}

impl YouTube {
    fn session(&self) -> Arc<Session> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn enabled(&self) -> bool {
        self.session().options.enabled
    }
    /// The tracks in progress keep a consistent generation until they stop.
    pub async fn reload(&self) -> Result<(), TrackError> {
        let s = self.session();
        let data = read_data(&s.options).await.inspect_err(
            |_| tracing::warn!(target: LOADER, "YouTube data rejected, previous version kept"),
        )?;
        let next = Session {
            client: s.client.clone(),
            options: s.options.clone(),
            profiles: s.profiles.clone(),
            auth: s.auth.clone(),
            data,
            cache: Cache::default(),
        };
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
        Ok(())
    }
    /// Registry names, independent of the operator's replaceable data.
    pub fn attempts(&self) -> Vec<(&'static str, u64, u64)> {
        self.session()
            .profiles
            .iter()
            .map(|p| {
                let c = &p.counters;
                let failures = [&c.empty, &c.denied, &c.login, &c.script, &c.http]
                    .into_iter()
                    .map(|v| v.load(Ordering::Relaxed))
                    .sum();
                (p.name, c.success.load(Ordering::Relaxed), failures)
            })
            .collect()
    }
    pub fn metrics(&self) -> Value {
        let s = self.session();
        let read = |v: &AtomicU64| v.load(Ordering::Relaxed);
        let values = s
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let c = &p.counters;
                json!({
                    "client":s.identity(p).id(),
                    "success":read(&c.success),
                    "empty":read(&c.empty),
                    "denied":read(&c.denied),
                    "login":read(&c.login),
                    "script":read(&c.script),
                    "http":read(&c.http),
                    "alert":i==0 && c.failed.load(Ordering::Relaxed)
                })
            })
            .collect();
        Value::Array(values)
    }
}
impl Source for YouTube {
    fn name(&self) -> &str {
        "youtube"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        let s = self.session();
        Box::pin(async move {
            s.load(&r.identifier, None).await.inspect_err(|e| {
                let id = if id::video_id(&r.identifier) { &r.identifier } else { "<redacted>" };
                tracing::error!(target: "lavalink.server.player.AudioLoaderRestHandler", "Failed to load track for identifier {id} ({})", e.reason.unwrap_or(Reason::Unavailable).name());
            })
        })
    }
    fn load_page<'a>(
        &'a self,
        r: &'a Reference,
        page: &'a mut crate::Page,
    ) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        let session = self.session();
        Box::pin(async move { session.load(&r.identifier, Some(page)).await })
    }
    fn open(&self, track: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        self.session().open(track, on).inspect_err(|error| {
            const EXECUTOR: &str = "com.sedmelluq.discord.lavaplayer.track.playback.LocalAudioTrackExecutor";
            let id = if id::video_id(&track.info.identifier) { &track.info.identifier } else { "<redacted>" };
            match error.severity {
                Severity::Common => tracing::debug!(target: EXECUTOR, "Common failure for playback of {id}: <redacted>"),
                Severity::Suspicious => tracing::warn!(target: EXECUTOR, "Suspicious exception for playback of {id}"),
                Severity::Fault => tracing::error!(target: EXECUTOR, "Error in playback of {id}"),
            }
        })
    }
}
impl Session {
    fn identity(&self, p: &Profile) -> &config::Identity {
        &self.data.clients[p.name]
    }
    fn append_error(&self, p: &Profile, e: &TrackError, errors: &mut String) {
        if errors.is_empty() {
            *errors = format!("(yts.version: {VERSION}) All clients failed to load the item.")
        }
        let msg = if e.message.is_empty() {
            e.causes.first().map_or("null", String::as_str)
        } else {
            &e.message
        };
        let msg = if msg.len() > 2048 || msg.contains("://") || msg.contains("Bearer ") {
            "<redacted>"
        } else {
            msg
        };
        errors.push_str(&format!(
            "\n\nClient [{}] failed: {msg}",
            self.identity(p).id()
        ));
    }

    fn video_profiles(&self, load: Option<&str>) -> Vec<usize> {
        let now = Instant::now();
        let mut order = Vec::new();
        for (i, p) in self.profiles.iter().enumerate() {
            if !load.map_or_else(|| p.playable(), |raw| p.accepts(raw)) {
                continue;
            }
            let delayed = p.availability.retry_at().is_some_and(|until| now < until);
            order.push((!p.playable(), delayed, i));
        }
        order.sort_unstable();
        order.into_iter().map(|(_, _, i)| i).collect()
    }

    fn probe_next(&self, remaining: &mut [usize]) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        // Keep the busy profiles in reserve, in their order, in case the others fail.
        for i in 0..remaining.len() {
            if let Ok(trial) = self.profiles[remaining[i]].availability.probe() {
                remaining[..=i].rotate_right(1);
                return trial;
            }
        }
        // All busy: try the first one without waiting for another playback to end.
        None
    }

    async fn load(
        &self,
        raw: &str,
        mut page: Option<&mut crate::Page>,
    ) -> Result<Option<Item>, TrackError> {
        if !self.options.enabled {
            return Ok(None);
        }
        let mut target = id::parse(raw, &self.options)?;
        for _ in 0..5 {
            let Some(Target::Videos(ref ids)) = target else {
                break;
            };
            target = id::parse(&self.watch_videos(ids).await?, &self.options)?;
        }
        let Some(target) = target else {
            return Ok(None);
        };
        if matches!(target, Target::Empty) {
            return Ok(Some(Item::Result(LoadResult::Empty)));
        }
        let video = matches!(target, Target::Video(_));
        let search = matches!(target, Target::Search(_));
        let start = Instant::now();
        let mut candidates = if video {
            self.video_profiles(Some(raw))
        } else {
            (0..self.profiles.len())
                .filter(|&i| self.profiles[i].accepts(raw))
                .collect()
        };
        let mut failures = Vec::new();
        let mut empty = false;
        for i in 0..candidates.len() {
            if search && start.elapsed() >= SEARCH_LIMIT {
                break;
            }
            let _trial = video.then(|| self.probe_next(&mut candidates[i..]));
            let index = candidates[i];
            let p = &self.profiles[index];
            if page.as_ref().is_some_and(|page| {
                !page.current.client.is_empty() && page.current.client != p.name
            }) {
                continue;
            }
            let client = self.identity(p).id();
            let id = if id::video_id(raw) { raw } else { "<redacted>" };
            tracing::debug!(target: MANAGER, "Attempting to load {id} with client \"{client}\"");
            let result = self.attempt(p, &target, page.as_deref_mut()).await;
            crate::PlaybackStats::youtube(p.name, result.is_ok());
            p.counters.record(
                result.as_ref().err(),
                matches!(result, Ok(LoadResult::Empty)),
            );
            match result {
                Ok(LoadResult::Empty) => empty = true,
                Ok(item) => return Ok(Some(Item::Result(item))),
                Err(e) if e.message == PRIVATE => return Err(e),
                Err(e) => {
                    tracing::debug!(target: MANAGER, "Client \"{client}\" threw a non-fatal exception, storing and proceeding...");
                    failures.push((index, e));
                }
            }
        }
        if empty {
            return Ok(Some(Item::Result(LoadResult::Empty)));
        }
        // The order of the diagnostics is part of the plugin's response.
        failures.sort_unstable_by_key(|(index, _)| *index);
        let reason = diagnostic(&failures);
        let mut errors = String::new();
        for (index, e) in failures {
            self.append_error(&self.profiles[index], &e, &mut errors);
        }
        if errors.is_empty() {
            Ok(None)
        } else {
            let mut error = suspicious(errors);
            error.reason = reason;
            Err(error)
        }
    }

    async fn attempt(
        &self,
        p: &Profile,
        target: &Target,
        mut request: Option<&mut crate::Page>,
    ) -> Result<LoadResult, TrackError> {
        let extract = Extract {
            client: p.name,
            art: self.options.clients.is_some(),
        };
        let api = &self.data.api;
        match target {
            Target::Video(id) => {
                if !p.options.video_loading {
                    return Err(fail("Video loading is disabled for this client"));
                }
                self.forget(p, id);
                let revision = self.auth.revision.load(Ordering::SeqCst);
                let result = self.player(p, id, false, None).await?;
                let track = extract.video(&result, id)?;
                self.remember(p, id, &result, revision);
                Ok(LoadResult::Track(track))
            }
            Target::Search(q) => {
                if !p.options.searching {
                    return Err(fail("Searching is disabled for this client"));
                }
                let (url, params, context) = if p.name == "MUSIC" {
                    (&api.music, &api.music_params, "search music response")
                } else {
                    (&api.search, &api.search_params, "search response")
                };
                let mut body = self.body(p).await?;
                body["query"] = json!(q);
                body["params"] = json!(params);
                extract.search(&self.post(p, url, body, context, None).await?)
            }
            Target::Mix(list, id) => {
                if !p.options.playlist_loading {
                    return Err(fail("Mix loading is disabled for this client"));
                }
                let mut body = self.body(p).await?;
                body["playlistId"] = json!(list);
                body["videoId"] = json!(id);
                let result = self
                    .post(p, &api.next, body, "mix response", None)
                    .await
                    .map_err(|_| suspicious("Could not read mix page."))?;
                extract.mix(&result, id)
            }
            Target::Playlist(list, selected) => {
                if matches!(p.name, "WEBEMBEDDED" | "ANDROID_MUSIC") {
                    return Err(fail("This client cannot load playlists"));
                }
                if !p.options.playlist_loading {
                    return Err(fail("Playlist loading is disabled for this client"));
                }
                let mut tracks = Vec::new();
                let cursor = request.as_ref().map(|r| &r.current);
                let mut token = cursor.and_then(|c| c.token.clone());
                let mut title = cursor.map_or_else(String::new, |c| c.title.clone());
                let selected = selected
                    .as_deref()
                    .filter(|_| cursor.is_none_or(|c| !c.selected));
                let start = cursor.map_or(0, |c| c.offset);
                let limit = if request.is_some() {
                    start.saturating_add(100)
                } else {
                    self.options.playlist_load_limit.clamp(1, 100)
                };
                for page in start..limit {
                    let before = request.as_ref().and_then(|_| token.clone());
                    let mut body = self.body(p).await?;
                    if let Some(value) = token {
                        body["continuation"] = Value::String(value)
                    } else {
                        body["browseId"] = json!(format!("VL{list}"))
                    }
                    let result = self
                        .post(p, &api.browse, body, "playlist response", None)
                        .await?;
                    if page == 0 {
                        title = extract.title(&result).map_err(|e| {
                            api::safe_error(e, None, self.auth.pot().token.as_deref())
                        })?
                    }
                    token = extract.page(&result, page == 0, &mut tracks)?;
                    if let Some(req) = request.as_deref_mut() {
                        let following = token.as_ref().map(|_| page + 1);
                        if page != start {
                            req.current.skip = 0;
                        }
                        req.current.offset = page;
                        req.slice(&mut tracks, following);
                        if let Some(next) = &mut req.next {
                            next.token = if next.offset == page {
                                before
                            } else {
                                token.clone()
                            };
                            next.title = title.clone();
                            next.client = p.name.into();
                            next.selected = req.current.selected
                                || tracks
                                    .iter()
                                    .any(|t| Some(t.info.identifier.as_str()) == selected);
                        }
                        if !tracks.is_empty() {
                            break;
                        }
                    }
                    if token.is_none() {
                        break;
                    }
                }
                if tracks.is_empty() {
                    return Err(suspicious("Could not find tracks from playlist."));
                }
                Ok(metadata::playlist(title, tracks, selected))
            }
            Target::Empty | Target::Videos(_) => {
                Err(suspicious("Unable to process youtube watch_videos link"))
            }
        }
    }
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(kind: u8, data: &[u8]) {
    static DATA: std::sync::LazyLock<Data> =
        std::sync::LazyLock::new(|| Data::read(None).unwrap_or_else(|e| panic!("{}", e.message)));
    let text = String::from_utf8_lossy(data);
    let client = config::NAMES[usize::from(kind >> 4) % config::NAMES.len()];
    match kind % 8 {
        0 => {
            let _ = id::parse(&text, &Options::default());
        }
        1 => live::fuzz(data),
        2 => api::fuzz(&text),
        n => {
            let Some(v) = http::data::json(data) else {
                return;
            };
            let extract = Extract { client, art: true };
            match n {
                3 => {
                    let _ = extract.search(&v);
                }
                4 => {
                    let _ = extract.mix(&v, "dQw4w9WgXcQ");
                }
                5 => {
                    let _ = extract.title(&v);
                    let mut tracks = Vec::new();
                    let _ = extract.page(&v, true, &mut tracks);
                    let _ = extract.page(&v, false, &mut tracks);
                }
                6 => {
                    let _ = metadata::status(&v["playabilityStatus"], false);
                    let _ = extract.video(&v, "dQw4w9WgXcQ");
                }
                _ => {
                    for itag in [None, Some(251)] {
                        if let Ok(Some(f)) = format::choose(&DATA.api, &v, itag, true) {
                            assert!(format::media_url(f.url.as_str()).is_ok());
                            let _ = (f.expired(), f.live(false), f.compatible(&f));
                        }
                    }
                }
            }
        }
    }
}
