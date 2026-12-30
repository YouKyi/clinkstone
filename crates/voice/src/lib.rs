//! Voice connection v8 and shared pacing.
mod cadence;
mod crypto;
mod dave;
mod gateway;
mod wire;

pub use cadence::Loopback;
pub use crypto::CipherPolicy;
use futures_util::FutureExt;
use std::{
    fmt,
    net::IpAddr,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore, oneshot},
    task::JoinHandle,
    time::timeout,
};
pub use tokio_rustls::rustls::RootCertStore;

pub const MAX_OPUS: usize = 1568;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Connect,
    Endpoint,
    Protocol,
    InvalidVoice,
    Busy,
}
pub type Result<T> = std::result::Result<T, Error>;

const MAX_REQUESTS: usize = 32;
const MAX_FIELD: usize = 4096;
const MAX_CONNECT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "Failed to connect to voice server",
            Self::InvalidVoice => {
                "token, endpoint, sessionId and channelId must be provided in voice state"
            }
            Self::Protocol => "Internal error",
            Self::Endpoint => "Invalid voice endpoint",
            Self::Busy => "Voice capacity exceeded",
        })
    }
}
impl std::error::Error for Error {}

#[derive(Clone)]
pub struct Config {
    pub roots: Arc<RootCertStore>,
    pub allowed: Arc<dyn Fn(IpAddr) -> bool + Send + Sync>,
    pub connect_timeout: Duration,
    pub gateway_timeout: Duration,
    pub verify_hostname: bool,
    pub ciphers: CipherPolicy,
    pub dave_logging: bool,
}

impl Config {
    pub fn new(
        roots: Arc<RootCertStore>,
        allowed: impl Fn(IpAddr) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            roots,
            allowed: Arc::new(allowed),
            connect_timeout: Duration::from_secs(3),
            gateway_timeout: Duration::from_secs(10),
            verify_hostname: true,
            ciphers: CipherPolicy::default(),
            dave_logging: true,
        }
    }
    fn deadline(&self) -> Duration {
        if self.gateway_timeout.is_zero() {
            MAX_CONNECT
        } else {
            self.gateway_timeout.min(MAX_CONNECT)
        }
    }
}

/// Prepared once at startup, notably for the Benchmark policy.
#[derive(Clone)]
pub struct Service(Arc<Settings>);
struct Settings {
    config: Config,
    tls: tokio_rustls::TlsConnector,
    prefs: Vec<String>,
}

impl Service {
    pub fn new(config: Config) -> Result<Self> {
        let name = match &config.ciphers {
            CipherPolicy::Heuristic => "HEURISTIC",
            CipherPolicy::ServerOrder => "SERVER_ORDER",
            CipherPolicy::Preferring(_) => "PREFERRING",
            CipherPolicy::Benchmark => "BENCHMARK",
        };
        tracing::info!(target: "lavalink.server.config.KoeConfiguration", "Using {name} cipher preference policy");
        if matches!(&config.ciphers,CipherPolicy::Preferring(v) if v.is_empty()) {
            tracing::warn!(
                target: "lavalink.server.config.KoeConfiguration",
                "No ciphers specified for the preferring cipher preference policy, falling back to server order"
            );
        }
        let tls = wire::connector(&config)?;
        let prefs = config.ciphers.preferences()?;
        Ok(Self(Arc::new(Settings { config, tls, prefs })))
    }
    /// Both callbacks must be non-blocking. The source writes at most
    /// MAX_OPUS bytes and returns their number, or zero if it has nothing ready.
    /// If the player is busy, it can return Poll::Pending for this tick.
    pub fn player<T: Into<Poll<usize>>>(
        &self,
        user: u64,
        guild: u64,
        source: impl Fn(&mut [u8]) -> T + Send + Sync + 'static,
        events: impl Fn(Event) + Send + Sync + 'static,
    ) -> Voice {
        Voice {
            shared: Arc::new(Shared {
                settings: self.0.clone(),
                user,
                guild,
                events: Box::new(events),
                snapshot: Mutex::new(Snapshot::default()),
            }),
            source: Arc::new(move |frame| source(frame).into()),
            current: AsyncMutex::new(None),
            requests: Semaphore::new(MAX_REQUESTS),
        }
    }
}

#[derive(Clone)]
pub struct VoiceState {
    pub token: String,
    pub session_id: String,
    pub endpoint: String,
    pub channel_id: u64,
}

impl VoiceState {
    fn same(&self, other: &Self) -> bool {
        bool::from(self.token.as_bytes().ct_eq(other.token.as_bytes()))
            && self.session_id == other.session_id
            && self.endpoint == other.endpoint
            && self.channel_id == other.channel_id
    }
}
#[derive(Clone)]
pub struct Snapshot {
    pub connected: bool,
    pub ping: i64,
    pub voice: Option<VoiceState>,
}
impl Default for Snapshot {
    fn default() -> Self {
        Self {
            connected: false,
            ping: -1,
            voice: None,
        }
    }
}
pub enum Event {
    Ready {
        ping: i64,
    },
    Closed {
        code: i32,
        reason: String,
        by_remote: bool,
        ping: i64,
    },
}
type Source = Arc<dyn Fn(&mut [u8]) -> Poll<usize> + Send + Sync>;

struct Shared {
    settings: Arc<Settings>,
    user: u64,
    guild: u64,
    snapshot: Mutex<Snapshot>,
    events: Box<dyn Fn(Event) + Send + Sync>,
}
impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, Snapshot> {
        self.snapshot.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn closed(&self, code: i32, reason: String, by_remote: bool) {
        let ping = {
            let mut s = self.state();
            s.connected = false;
            s.ping
        };
        (self.events)(Event::Closed {
            code,
            reason,
            by_remote,
            ping,
        });
    }
}
pub struct Voice {
    shared: Arc<Shared>,
    source: Source,
    current: AsyncMutex<Option<Running>>,
    requests: Semaphore,
}
pub struct Diagnostic {
    pub stage: &'static str,
    pub age: Option<Duration>,
    pub sent: u64,
    pub last: Option<Duration>,
}
struct Running {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
    audio: Arc<cadence::Audio>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
        if let Ok(mut s) = self.audio.state.lock() {
            s.stop_transport();
        }
    }
}

// A cancellation of the future by its caller leaves neither a provisional ping
// nor the address of the old connection in the snapshot.
struct Reset<'a>(Option<&'a Shared>);
impl Drop for Reset<'_> {
    fn drop(&mut self) {
        if let Some(shared) = self.0 {
            *shared.state() = Snapshot::default();
        }
    }
}

impl Voice {
    pub fn diagnostic(&self) -> Diagnostic {
        if let Ok(current) = self.current.try_lock()
            && let Some(running) = current.as_ref()
            && let Ok(audio) = running.audio.state.lock()
        {
            return audio.diagnostic();
        }
        cadence::Stream::default().diagnostic()
    }

    pub fn state(&self) -> Snapshot {
        self.shared.state().clone()
    }

    /// VOX-064. Success means that the gateway has accepted the handshake.
    pub async fn connect(&self, voice: VoiceState) -> Result<()> {
        if [&voice.token, &voice.session_id, &voice.endpoint]
            .iter()
            .any(|s| s.len() > MAX_FIELD || s.trim().is_empty())
        {
            return Err(Error::InvalidVoice);
        }
        let _request = self.requests.try_acquire().map_err(|_| Error::Busy)?;
        let mut current = timeout(MAX_CONNECT, self.current.lock())
            .await
            .map_err(|_| Error::Busy)?;
        let old = self.state();
        if old.connected && old.voice.as_ref().is_some_and(|s| voice.same(s)) {
            return Ok(());
        }
        let mut reset = Reset(Some(&self.shared));
        self.destroy(current.take()).await;
        let endpoint = wire::Endpoint::parse(&voice.endpoint)?;
        let shared = &self.shared;
        let limit = shared
            .settings
            .config
            .connect_timeout
            .min(shared.settings.config.deadline());
        let (audio, notices) = cadence::Audio::register(self.source.clone())?;
        *shared.state() = Snapshot {
            connected: false,
            ping: 0,
            voice: Some(voice.clone()),
        };
        let Ok(Ok(Ok(ws))) = timeout(
            limit,
            std::panic::AssertUnwindSafe(endpoint.open(&shared.settings)).catch_unwind(),
        )
        .await
        else {
            return Err(Error::Connect);
        };
        reset.0 = None;
        shared.state().connected = true;
        let (stop, rx) = oneshot::channel();
        let runner = gateway::Gateway::new(shared.clone(), voice, endpoint, audio.clone(), notices);
        let task = tokio::spawn(runner.run(ws, rx));
        *current = Some(Running {
            stop: Some(stop),
            task,
            audio,
        });
        Ok(())
    }

    /// Interrupts the audio before requesting the Close 1000 from the gateway.
    pub async fn close(&self) -> Result<()> {
        let _request = self.requests.try_acquire().map_err(|_| Error::Busy)?;
        let mut guard = timeout(MAX_CONNECT + 2 * STOP_TIMEOUT, self.current.lock())
            .await
            .map_err(|_| Error::Busy)?;
        let _reset = Reset(Some(&self.shared));
        self.destroy(guard.take()).await;
        Ok(())
    }

    async fn destroy(&self, current: Option<Running>) {
        if let Some(mut old) = current {
            if let Ok(mut audio) = old.audio.state.lock() {
                audio.stop_transport();
            }
            if let Some(stop) = old.stop.take() {
                let _ = stop.send(());
            }
            if timeout(STOP_TIMEOUT, &mut old.task).await.is_err() {
                old.task.abort();
                self.shared.state().ping = -1;
                self.shared.closed(1000, String::new(), false);
            }
        }
        *self.shared.state() = Snapshot::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::{
        Metadata, Subscriber,
        field::{Field, Visit},
        span::{Attributes, Id, Record},
    };

    // S33 only collects the startup text, never the network fields.
    #[derive(Clone, Default)]
    struct Startup(Arc<Mutex<Vec<String>>>);

    impl Visit for Startup {
        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            if field.name() == "message" {
                self.0.lock().expect("journal").push(format!("{value:?}"));
            }
        }
    }

    impl Subscriber for Startup {
        fn enabled(&self, m: &Metadata<'_>) -> bool {
            matches!(
                m.target(),
                "lavalink.server.config.KoeConfiguration"
                    | "moe.kyokobot.koe.internal.handler.HolepunchHandler"
            )
        }
        fn event(&self, event: &tracing::Event<'_>) {
            event.record(&mut self.clone());
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    #[test]
    fn startup_messages() -> Result<()> {
        let log = Startup::default();
        for policy in [
            CipherPolicy::Heuristic,
            CipherPolicy::ServerOrder,
            CipherPolicy::Preferring(Vec::new()),
            CipherPolicy::Benchmark,
        ] {
            let mut cfg = Config::new(Arc::new(RootCertStore::empty()), |_| false);
            cfg.ciphers = policy;
            tracing::subscriber::with_default(log.clone(), || Service::new(cfg))?;
        }
        tracing::subscriber::with_default(log.clone(), gateway::discovery_failed);
        assert_eq!(
            *log.0.lock().expect("journal"),
            [
                "Using HEURISTIC cipher preference policy",
                "Using SERVER_ORDER cipher preference policy",
                "Using PREFERRING cipher preference policy",
                "No ciphers specified for the preferring cipher preference policy, falling back to server order",
                "Using BENCHMARK cipher preference policy",
                "Discovery failed.",
            ]
        );
        Ok(())
    }
}

/// The private parsers, visible only to the `fuzz/` targets.
#[cfg(fuzzing)]
pub mod fuzz {
    pub use crate::dave::Fuzz as Mls;
    pub fn wire(kind: u8, data: &[u8]) {
        crate::wire::fuzz(kind, data)
    }
    pub fn gateway(data: &[u8]) {
        crate::gateway::fuzz(data)
    }
}
