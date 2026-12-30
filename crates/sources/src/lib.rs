//! Asynchronous loading, then a new opening for the track's decoder.
pub mod bandcamp;
mod hls;
pub mod http;
pub mod lavasrc;
mod loads;
mod page;
pub use page::{Cursor, Page};
mod local;
pub mod native;
pub mod niconico;
mod policy;
pub mod radio;
mod rotation;
mod sites;
#[cfg(all(test, feature = "sites-tests"))]
#[path = "../reference/sites/replay.rs"]
mod sites_tests;
pub mod soundcloud;
mod stream;
pub mod twitch;
pub mod vimeo;
pub mod youtube;
pub use loads::SourceList;
pub use policy::{address_allowed, tls_roots};
pub use rotation::{RateLimit, RoutePlanner};
pub use stream::{ByteSource, HttpInput, MAX_RESERVE, MIN_RESERVE};

use futures_util::future::BoxFuture;
use media::{Detection, Hints, Reader};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};
use tokio::{
    runtime::Handle,
    sync::{Semaphore, watch},
    task::spawn_blocking,
    time::{Instant, timeout, timeout_at},
};
use track::{CodecError, Severity, TrackError, TrackInfo, UNKNOWN_LENGTH};

pub const LOAD_MESSAGE: &str = "Something went wrong while looking up the track.";
pub const LOAD_CAUSE: &str = "com.sedmelluq.discord.lavaplayer.tools.FriendlyException: Something went wrong while looking up the track.";
pub const PLAY_MESSAGE: &str = "Something broke when playing the track.";
pub const KNOWN_PLUGINS: [&str; 6] = [
    youtube::PLUGIN,
    lavasrc::PLUGIN,
    "lavasearch-plugin",
    "lavalyrics-plugin",
    "sponsorblock-plugin",
    "lavadspx-plugin",
];

fn playing(cause: impl Into<String>) -> TrackError {
    TrackError::new(Severity::Fault, PLAY_MESSAGE).caused_by(cause)
}
fn load_timeout() -> TrackError {
    TrackError::new(Severity::Suspicious, "Connecting to the URL failed.")
        .because(track::Reason::Network)
        .caused_by("java.net.SocketTimeoutException: Read timed out")
}
fn wrap(e: TrackError) -> TrackError {
    let mut error = TrackError::new(Severity::Fault, LOAD_MESSAGE);
    error.source = e.source;
    error.reason = e.reason;
    if !e.message.is_empty() {
        error.causes.push(format!(
            "com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {}",
            e.message
        ));
    }
    error.causes.extend(e.causes);
    error
}

/// Same representation before and after passing through the lavaplayer envelope.
pub use track::EncodedTrack as Track;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadResult {
    Empty,
    Track(Track),
    Search(Vec<Track>),
    Playlist {
        name: String,
        selected_track: i32,
        plugin_info: serde_json::Value,
        tracks: Vec<Track>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Reference {
    pub identifier: String,
    pub title: Option<String>,
    pub probe_info: Option<&'static str>,
}
impl Reference {
    pub fn new(identifier: impl Into<String>) -> Self {
        Self {
            identifier: identifier.into(),
            title: None,
            probe_info: None,
        }
    }
}
#[derive(Clone)]
pub enum Item {
    Result(LoadResult),
    Reference(Reference),
    /// Failure after loading, at the encoding of a mandatory field (SRC-015).
    EncodingError(TrackError),
}

/// None hands over to the next source. Empty stops the search.
pub trait Source: Send + Sync {
    fn name(&self) -> &str;
    fn public_stream(&self) -> bool {
        false
    }
    fn accepts(&self, _reference: &Reference) -> bool {
        true
    }
    /// The first source with the same name decides the format, as at opening.
    fn decode(&self, track: Track, _encoded: &str) -> Result<Track, CodecError> {
        Ok(track)
    }
    fn load<'a>(
        &'a self,
        reference: &'a Reference,
    ) -> BoxFuture<'a, Result<Option<Item>, TrackError>>;
    fn load_page<'a>(
        &'a self,
        reference: &'a Reference,
        _page: &'a mut Page,
    ) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        self.load(reference)
    }
    /// On the track thread. Each network wait goes through Playback.
    fn open(&self, track: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError>;
}

pub struct Config {
    pub coalesce: bool,
    pub http: bool,
    pub local_root: Option<PathBuf>,
    pub frame_buffer_duration_ms: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            coalesce: true,
            http: true,
            local_root: None,
            frame_buffer_duration_ms: 5000,
        }
    }
}

pub struct Sources {
    local: Option<Box<dyn Source>>,
    http: Option<Box<dyn Source>>,
    pub builtins: SourceList,
    pub plugins: SourceList,
    mirrors: Option<Arc<lavasrc::mirror::Providers>>,
    queue: Semaphore,
    loads: loads::Loads,
}
impl Sources {
    pub fn new(client: http::Client, config: Config) -> io::Result<Self> {
        let root = config
            .local_root
            .as_deref()
            .map(local::Root::new)
            .transpose()?
            .map(Arc::new);
        Ok(Self {
            local: root.map(|r| Box::new(Local(r)) as Box<dyn Source>),
            http: config.http.then(|| {
                Box::new(Http {
                    client,
                    duration: config.frame_buffer_duration_ms,
                }) as Box<dyn Source>
            }),
            builtins: SourceList::default(),
            plugins: SourceList::default(),
            mirrors: None,
            queue: Semaphore::new(5000),
            loads: loads::Loads::new(config.coalesce),
        })
    }

    /// One measurement per real call, even if several requests share it.
    pub fn observe_loads(
        &mut self,
        record: impl Fn(&str, &str, Option<track::Reason>) + Send + Sync + 'static,
    ) {
        self.loads.observer = Some(Arc::new(record));
    }

    /// The REST cause is the FriendlyException of the returned message (LOAD_CAUSE except SRC-015).
    pub async fn load(&self, id: &str) -> Result<LoadResult, TrackError> {
        self.load_with(id, None).await
    }
    pub async fn load_with(
        &self,
        id: &str,
        page: Option<&mut Page>,
    ) -> Result<LoadResult, TrackError> {
        let _permit = self.queue.try_acquire().map_err(|_| {
            wrap(TrackError::new(
                Severity::Suspicious,
                "Cannot queue loading a track, queue is full.",
            ))
        })?;
        self.resolve(id, &self.loads, page).await
    }
    async fn resolve(
        &self,
        id: &str,
        loads: &loads::Loads,
        mut page: Option<&mut Page>,
    ) -> Result<LoadResult, TrackError> {
        let deadline = Instant::now() + http::TOTAL;
        if id.len() > http::MAX_IDENTIFIER {
            return Err(wrap(TrackError::new(Severity::Common, "Not a valid URL.")));
        }
        let mut reference = Reference::new(id);
        for _ in 0..5 {
            if reference.identifier.len() > http::MAX_IDENTIFIER {
                return Err(wrap(TrackError::new(Severity::Common, "Not a valid URL.")));
            }
            let item = if let Some(page) = page.as_deref_mut() {
                let sources = self.active().filter(|s| {
                    reference.probe_info.is_none() || matches!(s.name(), "http" | "local")
                });
                loads::attempt(
                    &loads.active,
                    sources,
                    &reference,
                    loads.observer.as_ref(),
                    deadline,
                    Some(page),
                )
                .await
            } else {
                self.find(&reference, loads, deadline).await
            };
            match item.map_err(wrap)? {
                Some(Item::EncodingError(error)) => return Err(error),
                None => break,
                Some(Item::Reference(next)) => reference = next,
                Some(Item::Result(item)) => return Ok(item),
            }
        }
        Ok(LoadResult::Empty)
    }
    pub fn active(&self) -> impl Iterator<Item = &dyn Source> {
        self.builtins
            .iter()
            .chain(self.local.as_deref())
            .chain(self.plugins.iter())
            .chain(self.http.as_deref())
    }

    async fn find(
        &self,
        r: &Reference,
        loads: &loads::Loads,
        deadline: Instant,
    ) -> Result<Option<Item>, TrackError> {
        let normal = r.probe_info.is_none();
        if normal
            && let Some(item) = loads
                .group(
                    r,
                    &self.builtins,
                    self.local.is_none().then_some(&self.plugins),
                    false,
                    deadline,
                )
                .await?
        {
            return Ok(Some(item));
        }
        if let Some(local) = &self.local {
            if let Some(item) = loads.single(r, local.as_ref(), deadline).await? {
                return Ok(Some(item));
            }
            if normal
                && let Some(item) = loads.group(r, &self.plugins, None, true, deadline).await?
            {
                return Ok(Some(item));
            }
        }
        if let Some(http) = &self.http {
            return loads.single(r, http.as_ref(), deadline).await;
        }
        Ok(None)
    }

    pub fn decode(&self, encoded: &str) -> Result<Track, CodecError> {
        let names = self.active().map(Source::name).collect::<Vec<_>>();
        let track = Track::decode_with_sources(encoded, Some(&names))?;
        track.probe_info()?;
        self.active()
            .find(|s| s.name() == track.source_name)
            .ok_or(CodecError::MissingSource)?
            .decode(track, encoded)
    }

    /// A decoded track goes through the same checks as a loaded track.
    pub fn open(&self, track: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        if on.stopped() {
            return Err(stopped());
        }
        if track.info.identifier.len() > http::MAX_IDENTIFIER {
            return Err(playing("java.lang.IllegalArgumentException: Invalid track"));
        }
        let source = self
            .active()
            .find(|s| s.name() == track.source_name)
            .ok_or_else(|| playing(CodecError::MissingSource.to_string()))?;
        source.open(track, on)
    }
}

// The global counters mix the simultaneous playbacks of check --full.
tokio::task_local! {
    pub static CHECK: Arc<PlaybackStats>;
}

#[derive(Default)]
pub struct PlaybackStats {
    pub recoveries: std::sync::atomic::AtomicU64,
    pub elapsed: std::sync::atomic::AtomicU64,
    pub preview: AtomicBool,
    pub interruptions: std::sync::Mutex<Vec<serde_json::Value>>,
    profiles: std::sync::Mutex<Vec<&'static str>>,
}

impl PlaybackStats {
    pub fn take_profiles(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.profiles.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn youtube(profile: &'static str, success: bool) {
        let _ = CHECK.try_with(|stats| {
            let mut profiles = stats.profiles.lock().unwrap_or_else(|e| e.into_inner());
            if success {
                profiles.clear();
            }
            if !profiles.contains(&profile) {
                profiles.push(profile);
            }
        });
    }
}

// A retry can fail through several paths or change decoder.
struct Interruption {
    started: Instant,
    position: u64,
    cause: &'static str,
    status: Option<u16>,
    recovered: bool,
}

impl Interruption {
    fn new(cause: &'static str, status: Option<u16>) -> Self {
        Self {
            started: Instant::now(),
            position: CHECK
                .try_with(|s| s.elapsed.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap_or_default(),
            cause,
            status,
            recovered: false,
        }
    }
}

impl Drop for Interruption {
    fn drop(&mut self) {
        let _ = CHECK.try_with(|stats| {
            if self.recovered {
                stats
                    .recoveries
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let mut events = stats
                .interruptions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if events.len() < 256 {
                events.push(serde_json::json!({
                    "seconds": self.position as f64 / 1000.,
                    "cause": self.cause, "status": self.status,
                    "outcome": if self.recovered { "success" } else { "failed" },
                    "durationMs": self.started.elapsed().as_millis(),
                }));
            }
        });
    }
}

/// Context of the track thread, shared by all its opening attempts.
#[derive(Clone)]
pub struct Playback {
    handle: Handle,
    stop: watch::Receiver<()>,
    user_data: Option<Arc<serde_json::Value>>,
    mirrored: bool,
    delay: Arc<AtomicBool>,
}

impl Playback {
    /// The second object belongs to the player. Dropping it interrupts the waits of this track.
    pub fn new(handle: Handle) -> (Self, impl Send + 'static) {
        let (guard, stop) = watch::channel(());
        (
            Self {
                handle,
                stop,
                user_data: None,
                mirrored: false,
                delay: Arc::default(),
            },
            guard,
        )
    }

    /// The private data stays tied to this playback, outside the encoded track.
    pub fn with_user_data(mut self, data: Arc<serde_json::Value>) -> Self {
        self.user_data = Some(data);
        self
    }

    /// Set while an opening is expected to take longer than the player usually tolerates.
    pub fn delay(&self) -> Arc<AtomicBool> {
        self.delay.clone()
    }

    pub fn stopped(&self) -> bool {
        self.stop.has_changed().is_err()
    }

    fn mirror(&self) -> Result<Self, TrackError> {
        if self.mirrored {
            return Err(lavasrc::mirror::missing());
        }
        Ok(Self {
            mirrored: true,
            ..self.clone()
        })
    }

    pub fn wait<T>(
        &self,
        future: impl Future<Output = Result<T, TrackError>>,
    ) -> Result<T, TrackError> {
        let mut stop = self.stop.clone();
        self.handle.block_on(async {
            tokio::select! {
                biased;
                _ = stop.changed() => Err(stopped()),
                result = timeout(http::TOTAL, future) => result.map_err(|_| timed_out())?,
            }
        })
    }
}

fn stopped() -> TrackError {
    playing("java.io.IOException: Playback stopped")
}

fn timed_out() -> TrackError {
    playing("java.net.SocketTimeoutException: Read timed out").because(track::Reason::Network)
}

// Leave Tokio's other blocking threads available, notably for DNS.
const MAX_DETECTIONS: usize = 32;
static DETECTIONS: Semaphore = Semaphore::const_new(MAX_DETECTIONS);

/// Reserved for detection. The slot stays occupied until the blocking work returns.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, TrackError> + Send + 'static,
) -> Result<T, TrackError> {
    timeout(http::TOTAL, async {
        let permit = DETECTIONS.acquire().await.map_err(|_| timed_out())?;
        spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
        .map_err(|_| playing("java.io.IOException"))?
    })
    .await
    .map_err(|_| timed_out())?
}

struct Local(Arc<local::Root>);

impl Source for Local {
    fn name(&self) -> &str {
        "local"
    }

    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        let root = self.0.clone();
        let r = r.clone();
        Box::pin(blocking(move || {
            let Ok(mut file) = root.open(&r.identifier) else {
                return Ok(None);
            };
            let hints = Hints {
                identifier: &r.identifier,
                title: r.title.as_deref(),
                extension: Path::new(&r.identifier)
                    .extension()
                    .and_then(|v| v.to_str()),
                ..Hints::default()
            };
            detected("local", media::detect(&mut file, hints)?)
        }))
    }

    fn open(&self, track: &Track, _on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        let probe = probe(track)?;
        let id = &track.info.identifier;
        let input = self.0.open(id).map_err(|_| {
            playing(format!(
                "java.io.FileNotFoundException: {id} (No such file or directory)"
            ))
        })?;
        media::open(&probe, input)
    }
}

struct Http {
    client: http::Client,
    duration: u64,
}

impl Source for Http {
    fn public_stream(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "http"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(self.lookup(r))
    }
    fn open(&self, track: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        let id = &track.info.identifier;
        let probe = probe(track)?;
        let client = self.client.clone();
        if let Some(("m3u", parameters)) = media::parse_probe(&probe) {
            let outer = match parameters {
                Some("hls-outer") => true,
                Some("hls-inner") => false,
                _ => {
                    return Err(playing(format!(
                        "java.lang.IllegalArgumentException: Unsupported parameters: {}",
                        parameters.unwrap_or("null")
                    )));
                }
            };
            let segments = on.wait(hls::Segments::new(client, id.clone(), outer))?;
            hls::open(HttpInput::from_source(on, segments, self.duration))
        } else {
            let input = HttpInput::open(on, client, id, self.duration, track.info.length)?;
            media::open(&probe, input)
        }
    }
}

impl Http {
    async fn lookup(&self, r: &Reference) -> Result<Option<Item>, TrackError> {
        let id = if let Some(rest) = r.identifier.strip_prefix("icy://") {
            format!("http://{rest}")
        } else if r.identifier.starts_with("http://") || r.identifier.starts_with("https://") {
            if let Some(probe) = r.probe_info {
                let info = TrackInfo {
                    identifier: r.identifier.clone(),
                    uri: Some(r.identifier.clone()),
                    title: r.title.clone().unwrap_or_else(|| "Unknown title".into()),
                    author: "Unknown artist".into(),
                    length: UNKNOWN_LENGTH,
                    is_stream: true,
                    isrc: None,
                    artwork_url: None,
                };
                return probed("http", info, probe).map(Some);
            }
            r.identifier.clone()
        } else {
            return Ok(None);
        };
        let response = self.client.probe(&id).await?;
        if let Some(next) = response.redirect()? {
            return Ok(Some(Item::Reference(Reference::new(next))));
        }
        if response.status == 404 {
            return Ok(None);
        }
        if !response.success() {
            return Err(
                TrackError::new(Severity::Common, "That URL is not playable.")
                    .because(track::Reason::http(response.status))
                    .caused_by(format!(
                        "java.lang.IllegalStateException: Status code {}",
                        response.status
                    )),
            );
        }
        let mime = response.header("content-type");
        let description = response.header("icy-description");
        let name = response.header("icy-name");
        let url = response.header("icy-url");
        let title = r.title.clone();
        let (on, _guard) = Playback::new(Handle::current());
        let mut stream = HttpInput::detection(&on, self.client.clone(), &id, response);
        blocking(move || {
            let hints = Hints {
                identifier: &id,
                mime: mime.as_deref(),
                title: title.as_deref(),
                icy_description: description.as_deref(),
                icy_name: name.as_deref(),
                icy_url: url.as_deref(),
                ..Hints::default()
            };
            detected("http", media::detect(&mut stream, hints)?)
        })
        .await
    }
}

fn probe(track: &Track) -> Result<String, TrackError> {
    track
        .probe_info()
        .map_err(|e| playing(e.to_string()))?
        .filter(|s| s.len() <= http::MAX_IDENTIFIER)
        .ok_or_else(|| playing(CodecError::MissingSource.to_string()))
}

fn probed(source: &str, info: TrackInfo, probe: &str) -> Result<Item, TrackError> {
    Ok(Item::Result(LoadResult::Track(Track {
        info,
        source_name: source.into(),
        source_data: Track::probe_data(probe).map_err(|e| playing(e.to_string()))?,
        position: 0,
    })))
}

fn detected(source: &str, detection: Detection) -> Result<Option<Item>, TrackError> {
    Ok(Some(match detection {
        Detection::Track {
            probe,
            parameters,
            info,
        } => {
            let probe = parameters.map_or_else(|| probe.to_owned(), |p| format!("{probe}|{p}"));
            probed(source, info, &probe)?
        }
        Detection::Reference {
            identifier,
            title,
            probe_info,
        } => Item::Reference(Reference {
            identifier,
            title,
            probe_info,
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn saturated_detections_wait_within_total_deadline() {
        let busy = DETECTIONS
            .acquire_many(MAX_DETECTIONS as u32)
            .await
            .expect("places");
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        assert_eq!(blocking(|| Ok(())).await, Err(timed_out()));
        assert!(start.elapsed() >= http::TOTAL);
        drop(busy);
        tokio::time::resume();
        assert_eq!(blocking(|| Ok(1)).await, Ok(1));
    }
}

/// The private parsers, visible only to the `fuzz/` targets.
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn url(text: &str) {
        crate::http::fuzz_url(text)
    }
    pub fn json(data: &[u8]) {
        crate::http::data::fuzz(data)
    }
    pub fn hls(text: &str) {
        crate::hls::fuzz(text)
    }
    pub fn bandcamp(kind: u8, text: &str) {
        crate::bandcamp::fuzz(kind, text)
    }
    pub fn niconico(kind: u8, text: &str) {
        crate::niconico::fuzz(kind, text)
    }
    pub fn twitch(kind: u8, text: &str) {
        crate::twitch::fuzz(kind, text)
    }
    pub fn vimeo(kind: u8, text: &str) {
        crate::vimeo::fuzz(kind, text)
    }
    pub fn soundcloud(kind: u8, text: &str) {
        crate::soundcloud::fuzz(kind, text)
    }
    pub fn youtube(kind: u8, data: &[u8]) {
        crate::youtube::fuzz(kind, data)
    }
}
