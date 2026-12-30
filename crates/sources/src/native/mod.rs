//! WebAssembly sources. Only the server transports and decodes the audio.
mod engine;
mod net;
#[cfg(test)]
mod tests;
mod wire;

use crate::{Item, LoadResult, Playback, Reference, Source, Sources, Track, http, lavasrc};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout_at},
};
use track::{CodecError, Reason, Severity, TrackError};
pub use wire::Manifest;

#[cfg(fuzzing)]
pub fn fuzz(data: &[u8]) {
    let _ = Manifest::parse(data);
    let _ = wire::loaded(data, "fixture");
    let _ = serde_json::from_slice::<wire::Opening>(data);
}

pub const MAX_FILE: usize = engine::FILE;
pub const LOGGER: &str = "lavalink.server.plugins.Source";
const DEADLINE: Duration = Duration::from_secs(15);
const PARALLEL: u32 = 4;
static ACTIVE: Semaphore = Semaphore::const_new(8);
static WAITING: Semaphore = Semaphore::const_new(64);

#[derive(Debug)]
enum Failure {
    Fault,
    Network,
}
use Failure::{Fault, Network};
type Result<T> = std::result::Result<T, Failure>;
type Outcome<T> = std::result::Result<T, TrackError>;

struct Services {
    manifest: Manifest,
    client: http::Client,
    config: Vec<u8>,
    cache: Mutex<VecDeque<(String, String)>>,
}

impl Services {
    fn cache(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        #[derive(Deserialize)]
        struct Entry {
            key: String,
            value: Option<String>,
        }
        if bytes.len() > 32 << 10 {
            return Err(Fault);
        }
        let Entry { key, value } = serde_json::from_slice(bytes).map_err(|_| Fault)?;
        if key.is_empty() || key.len() > 128 || value.as_ref().is_some_and(|v| v.len() > 4096) {
            return Err(Fault);
        }
        let mut entries = self.cache.lock().map_err(|_| Fault)?;
        if let Some(value) = value {
            entries.retain(|(k, _)| k != &key);
            if entries.len() == 32 {
                entries.pop_front();
            }
            entries.push_back((key, value));
            return Ok(b"null".to_vec());
        }
        let value = entries.iter().find(|(k, _)| k == &key).map(|(_, v)| v);
        serde_json::to_vec(&value).map_err(|_| Fault)
    }
}

#[derive(Default)]
struct Health {
    failures: u8,
    until: Option<Instant>,
}

impl Health {
    fn admit(&self) -> Outcome<u32> {
        match self.until {
            Some(until) if Instant::now() < until => Err(unavailable()),
            // Reserve all the slots for the single attempt, including if the client disconnects.
            Some(_) => Ok(PARALLEL),
            None => Ok(1),
        }
    }

    fn complete(&mut self, failed: bool, permits: u32, name: &str) {
        if self.until.is_some() && permits != PARALLEL {
            return;
        }
        if !failed {
            *self = Self::default();
            return;
        }
        self.failures = self.failures.saturating_add(1);
        if self.failures >= 5 {
            self.until = Some(Instant::now() + Duration::from_secs(60));
            tracing::warn!(target: LOGGER, plugin = name, "Plugin suspended for one minute");
        }
    }
}

fn unavailable() -> TrackError {
    TrackError::new(Severity::Suspicious, "Plugin source unavailable.").because(Reason::Unavailable)
}

fn reserved(name: &str) -> bool {
    name == "plugin-template"
        || Track::has_builtin_format(name)
        || lavasrc::LavaSrc::known_source(name)
        || crate::KNOWN_PLUGINS
            .iter()
            .any(|&plugin| plugin == name || plugin.strip_suffix("-plugin") == Some(name))
}

pub struct Plugin {
    program: engine::Program,
    services: Arc<Services>,
    slots: Semaphore,
    health: Mutex<Health>,
    sources: OnceLock<Weak<Sources>>,
    buffer: u64,
}

enum Target {
    Audio(net::Audio),
    Mirror(Option<String>),
}

impl Plugin {
    pub async fn new(
        bytes: &[u8],
        client: http::Client,
        config: &Value,
        buffer: u64,
    ) -> std::result::Result<Arc<Self>, &'static str> {
        let program = engine::Program::new(bytes).map_err(|_| "Invalid Wasm module or contract")?;
        let description = program
            .call(None, "describe", b"{}".to_vec(), Instant::now() + DEADLINE)
            .await
            .map_err(|_| "describe failed")?;
        let manifest = Manifest::parse(&description).map_err(|_| "Invalid manifest or domains")?;
        if reserved(&manifest.plugin_name) || reserved(&manifest.source) {
            return Err("Plugin or source name already reserved");
        }
        let section = config
            .get(&manifest.plugin_name)
            .cloned()
            .unwrap_or_else(|| json!({}));
        let config = serde_json::to_vec(&section).map_err(|_| "Invalid plugin configuration")?;
        if config.len() > 64 << 10 {
            return Err("Plugin configuration too large");
        }
        let services = Arc::new(Services {
            manifest,
            client,
            config,
            cache: Mutex::default(),
        });
        Ok(Arc::new(Self {
            program,
            services,
            buffer,
            health: Mutex::default(),
            sources: OnceLock::new(),
            slots: Semaphore::new(PARALLEL as usize),
        }))
    }

    pub fn manifest(&self) -> &Manifest {
        &self.services.manifest
    }

    pub fn bind(&self, sources: &Arc<Sources>) -> std::result::Result<(), &'static str> {
        self.sources
            .set(Arc::downgrade(sources))
            .map_err(|_| "Plugin already linked")
    }

    async fn invoke<T>(
        &self,
        op: &str,
        input: Vec<u8>,
        parse: impl FnOnce(&[u8]) -> Result<Outcome<T>>,
    ) -> Outcome<T> {
        let deadline = Instant::now() + DEADLINE;
        let permits = self.health.lock().map_err(|_| unavailable())?.admit()?;
        let (_slot, _global) = timeout_at(deadline, async {
            let _waiting = WAITING.try_acquire().map_err(|_| unavailable())?;
            // A busy plugin must not freeze the slots of the others.
            let slot = self
                .slots
                .acquire_many(permits)
                .await
                .map_err(|_| unavailable())?;
            let global = ACTIVE.acquire().await.map_err(|_| unavailable())?;
            Ok::<_, TrackError>((slot, global))
        })
        .await
        .map_err(|_| crate::load_timeout())??;
        if Instant::now() >= deadline {
            return Err(crate::load_timeout());
        }
        // During the wait the plugin may have been suspended, or the attempt may have succeeded.
        let permits = self.health.lock().map_err(|_| unavailable())?.admit()?;
        let result = self
            .program
            .call(Some(self.services.clone()), op, input, deadline)
            .await
            .and_then(|bytes| parse(&bytes));
        self.health.lock().map_err(|_| unavailable())?.complete(
            matches!(&result, Err(Fault)),
            permits,
            &self.manifest().plugin_name,
        );
        result.map_err(|error| match error {
            Fault => unavailable(),
            Network => crate::load_timeout(),
        })?
    }

    async fn target(&self, track: &Track) -> Outcome<Target> {
        let input = wire::open_input(track).map_err(|_| unavailable())?;
        self.invoke("open", input, |bytes| {
            if bytes.len() > 64 << 10 {
                return Err(Fault);
            }
            match serde_json::from_slice(bytes).map_err(|_| Fault)? {
                wire::Opening::Url {
                    url,
                    headers,
                    format,
                } => Ok(Ok(Target::Audio(
                    self.services.audio(url, headers, format)?,
                ))),
                wire::Opening::Mirror { identifier }
                    if identifier.as_deref().is_none_or(|id| {
                        id.len() <= http::MAX_IDENTIFIER && provider(id).is_some()
                    }) =>
                {
                    Ok(Ok(Target::Mirror(identifier)))
                }
                wire::Opening::Error { reason } => Ok(Err(wire::failure(&reason)?)),
                _ => Err(Fault),
            }
        })
        .await
    }

    async fn mirror(sources: &Sources, id: &str) -> Outcome<Track> {
        let name = provider(id).ok_or_else(unavailable)?;
        let reference = Reference::new(id);
        // A search cannot bounce to a plugin, a file or an arbitrary URL.
        for source in sources.active().filter(|s| s.name() == name) {
            let item = match crate::soundcloud::MIRROR
                .scope((), source.load(&reference))
                .await?
            {
                Some(Item::Result(LoadResult::Track(t))) => Some(t),
                Some(Item::Result(
                    LoadResult::Search(v) | LoadResult::Playlist { tracks: v, .. },
                )) => v.into_iter().next(),
                _ => None,
            };
            if let Some(t) = item
                && t.source_name == name
            {
                return Ok(t);
            }
        }
        Err(lavasrc::mirror::missing())
    }
}

fn provider(id: &str) -> Option<&'static str> {
    match id.split_once(':')?.0 {
        "ytsearch" | "ytmsearch" => Some("youtube"),
        "scsearch" => Some("soundcloud"),
        _ => None,
    }
}

impl Source for Arc<Plugin> {
    fn name(&self) -> &str {
        &self.manifest().source
    }

    fn decode(&self, t: Track, _: &str) -> std::result::Result<Track, CodecError> {
        wire::validate(&t).map_err(|_| CodecError::MissingSource)?;
        Ok(t)
    }

    fn accepts(&self, r: &Reference) -> bool {
        self.manifest().accepts(&r.identifier)
    }

    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Outcome<Option<Item>>> {
        Box::pin(async move {
            let input = serde_json::to_vec(&json!({"identifier":r.identifier}))
                .map_err(|_| unavailable())?;
            self.invoke("load", input, |bytes| wire::loaded(bytes, self.name()))
                .await
        })
    }

    fn open(&self, track: &Track, on: &Playback) -> Outcome<Box<dyn media::Reader>> {
        match on.wait(self.target(track))? {
            Target::Audio(audio) => audio.play(on, track, self.buffer),
            Target::Mirror(id) => {
                let sources = self
                    .sources
                    .get()
                    .and_then(Weak::upgrade)
                    .ok_or_else(unavailable)?;
                if let Some(id) = id {
                    let on = on.mirror()?;
                    let t = on.wait(Plugin::mirror(&sources, &id))?;
                    sources.open(&t, &on)
                } else {
                    sources
                        .mirrors
                        .as_ref()
                        .ok_or_else(unavailable)?
                        .open(track, on)
                }
            }
        }
    }
}
