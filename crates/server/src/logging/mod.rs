//! One thread and one queue per destination. A full pipe must not freeze the file.
mod file;
mod redact;
mod sentry;
use crate::config::{Config, LogFormat};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fmt::{self, Write as _},
    fs::File,
    io::{self, Write},
    os::fd::AsFd,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    level_filters::LevelFilter,
    span::{Attributes, Id, Record},
};

pub use redact::{RequestLog, path};
const CAPACITY: usize = 512;
const MAX_MESSAGE: usize = 64 * 1024;
const DRAIN: Duration = Duration::from_secs(2);
const REQUEST: &str = "lavalink.server.io.RequestLoggingFilter";
const LAUNCHER: &str = "lavalink.server.Launcher";

struct Line {
    at: OffsetDateTime,
    level: tracing::Level,
    target: &'static str,
    thread: String,
    message: String,
}
fn abbreviated(name: &str) -> String {
    let mut name = name.to_owned();
    let mut start = 0;
    while name.len() >= 39 {
        let Some(end) = name[start..].find('.') else {
            break;
        };
        let prefix = &name[start..start + end];
        let n = prefix.chars().next().map_or(0, char::len_utf8);
        name.replace_range(start + n..start + end, "");
        start += n + 1;
    }
    name[name.ceil_char_boundary(name.len().saturating_sub(40))..].to_string()
}

impl Line {
    fn format(&self, console: bool, format: LogFormat) -> String {
        let at = self.at;
        if format != LogFormat::Text {
            let timestamp = format!(
                "{}T{:02}:{:02}:{:02}.{:09}Z",
                at.date(),
                at.hour(),
                at.minute(),
                at.second(),
                at.nanosecond()
            );
            let level = self.level.as_str();
            let mut value = if format == LogFormat::Ecs {
                json!({"@timestamp":timestamp,"log":{"level":level,"logger":self.target},
                    "process":{"pid":std::process::id(),"thread":{"name":self.thread}},
                    "service":{"name":"Lavalink"},"message":self.message,"ecs":{"version":"8.11"}})
            } else {
                let number = match self.level {
                    tracing::Level::TRACE => 5000,
                    tracing::Level::DEBUG => 10000,
                    tracing::Level::INFO => 20000,
                    tracing::Level::WARN => 30000,
                    tracing::Level::ERROR => 40000,
                };
                json!({"@timestamp":timestamp,"@version":"1","message":self.message,
                    "logger_name":self.target,"thread_name":self.thread,"level":level,"level_value":number})
            };
            let mut line = value.to_string();
            if line.len() >= MAX_MESSAGE {
                value["message"] = "[message too long, masked]".into();
                line = value.to_string();
            }
            line.push('\n');
            return line;
        }
        let width = if console { 15 } else { 0 };
        format!(
            "{}T{:02}:{:02}:{:02}.{:03}Z {:>5} {} --- [Lavalink] [{:>width$}] {:<40} : {}\n",
            at.date(),
            at.hour(),
            at.minute(),
            at.second(),
            at.millisecond(),
            self.level.as_str(),
            std::process::id(),
            self.thread,
            abbreviated(self.target),
            self.message
        )
    }
}

#[derive(Clone)]
struct Sink {
    tx: SyncSender<Option<Arc<Line>>>,
    lost: Arc<AtomicU64>,
    stopping: Arc<AtomicBool>,
}
pub struct Guard {
    sinks: Vec<(Sink, Receiver<()>)>,
    sentry: Option<sentry::Worker>,
}
impl Guard {
    pub async fn shutdown(mut self) {
        if let Some(worker) = self.sentry.take() {
            worker.shutdown().await;
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        let start = Instant::now();
        for (sink, _) in &self.sinks {
            sink.stopping.store(true, Ordering::Release);
            let _ = sink.tx.try_send(None);
        }
        for (_, rx) in &self.sinks {
            let _ = rx.recv_timeout(DRAIN.saturating_sub(start.elapsed()));
        }
    }
}

impl Sink {
    fn send(&self, line: Arc<Line>) {
        if self.tx.try_send(Some(line)).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
    fn start(
        mut out: impl Write + Send + 'static,
        console: bool,
        format: LogFormat,
        guard: &mut Guard,
    ) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Option<Arc<Line>>>(CAPACITY);
        let (done, wait) = mpsc::channel();
        let lost = Arc::new(AtomicU64::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let sink = Self {
            tx,
            lost: lost.clone(),
            stopping: stopping.clone(),
        };
        std::thread::Builder::new()
            .name("log-writer".into())
            .spawn(move || {
                loop {
                    let item = if stopping.load(Ordering::Acquire) {
                        rx.try_recv().ok()
                    } else {
                        rx.recv().ok()
                    };
                    let n = lost.swap(0, Ordering::Relaxed);
                    if n > 0 {
                        let notice = Line {
                            at: OffsetDateTime::now_utc(),
                            level: tracing::Level::WARN,
                            thread: "log-writer".into(),
                            target: LAUNCHER,
                            message: format!("{n} log messages lost"),
                        };
                        if out
                            .write_all(notice.format(console, format).as_bytes())
                            .is_err()
                        {
                            lost.fetch_add(n, Ordering::Relaxed);
                        }
                    }
                    let Some(Some(line)) = item else { break };
                    if out
                        .write_all(line.format(console, format).as_bytes())
                        .is_err()
                    {
                        lost.fetch_add(1, Ordering::Relaxed);
                    }
                }
                let _ = out.flush();
                let _ = done.send(());
            })?;
        guard.sinks.push((sink.clone(), wait));
        Ok(sink)
    }
}

struct Logger {
    sinks: Vec<Sink>,
    levels: BTreeMap<String, LevelFilter>,
    secrets: Vec<String>,
    sentry: Option<sentry::Sender>,
}
impl Logger {
    fn enabled_for(&self, target: &str, level: &tracing::Level) -> bool {
        // The libraries' protocol traces may contain raw request bytes.
        if !target.contains('.') {
            return false;
        }
        let name = target.to_ascii_lowercase();
        let mut path = name.as_str();
        loop {
            if let Some(max) = self.levels.get(path) {
                return *level <= *max;
            }
            let Some((parent, _)) = path.rsplit_once('.') else {
                break;
            };
            path = parent;
        }
        *level
            <= self
                .levels
                .get("root")
                .copied()
                .unwrap_or(LevelFilter::INFO)
    }
}

#[derive(Default)]
struct Message {
    text: String,
    full: bool,
}
impl fmt::Write for Message {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.text.len().saturating_add(s.len()) > MAX_MESSAGE {
            self.full = true;
            return Ok(());
        }
        if !self.full {
            self.text.push_str(s);
        }
        Ok(())
    }
}
impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if !self.text.is_empty() {
            let _ = self.write_char(' ');
        }
        if field.name() != "message" {
            let _ = write!(self, "{}=", field.name());
            if redact::sensitive(field.name()) {
                let _ = self.write_str("***");
                return;
            }
        }
        let _ = write!(self, "{value:?}");
    }
}
impl Subscriber for Logger {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        !m.is_span() && self.enabled_for(m.target(), m.level())
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
    fn event(&self, e: &Event<'_>) {
        let meta = e.metadata();
        let mut msg = Message::default();
        e.record(&mut msg);
        let message = redact::finish(msg, meta.target(), &self.secrets);
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("worker");
        let line = Arc::new(Line {
            at: OffsetDateTime::now_utc(),
            level: *meta.level(),
            target: meta.target(),
            thread: name[name.ceil_char_boundary(name.len().saturating_sub(15))..].to_owned(),
            message,
        });
        for sink in &self.sinks {
            sink.send(line.clone())
        }
        if let Some(tx) = &self.sentry {
            tx.send(line)
        }
    }
}
pub fn install(config: &Config) -> Result<Guard, String> {
    let mut secrets: Vec<_> = redact::secrets(config).map(str::to_owned).collect();
    redact::plugin_secrets(&config.plugin_config, &mut secrets);
    let mut guard = Guard {
        sinks: Vec::new(),
        sentry: sentry::Worker::start(config, &secrets)?,
    };
    let mut sinks = Vec::new();
    let mut levels = BTreeMap::new();
    for (name, level) in &config.logging.level {
        let level = match level.to_ascii_uppercase().as_str() {
            "FATAL" => LevelFilter::ERROR,
            "INHERITED" | "NULL" => continue,
            _ => level
                .parse::<LevelFilter>()
                .map_err(|_| "Invalid log level")?,
        };
        levels.insert(name.to_ascii_lowercase(), level);
    }
    // The global stdout lock must not block the end of the process either.
    if let Ok(fd) = io::stdout().as_fd().try_clone_to_owned() {
        sinks.push(
            Sink::start(
                File::from(fd),
                true,
                config.logging.console_format,
                &mut guard,
            )
            .map_err(|_| "Console write unavailable")?,
        );
    }
    let file_error = match file::Rolling::open(&config.logging) {
        Ok(Some(file)) => {
            sinks.push(
                Sink::start(file, false, config.logging.file_format, &mut guard)
                    .map_err(|_| "File write unavailable")?,
            );
            false
        }
        Ok(None) => false,
        Err(_) => true,
    };
    tracing::subscriber::set_global_default(Logger {
        sentry: guard.sentry.as_ref().map(|w| w.sender.clone()),
        sinks,
        levels,
        secrets,
    })
    .map_err(|_| "Logger already installed")?;
    if file_error {
        tracing::warn!(target: LAUNCHER,"File log unavailable, continuing on the console");
    }
    for msg in &config.warnings {
        tracing::warn!(target: LAUNCHER,"{msg}");
    }
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn columns_and_levels() {
        let log = Logger {
            sinks: vec![],
            secrets: vec![],
            sentry: None,
            levels: BTreeMap::from([
                ("root".into(), LevelFilter::WARN),
                ("moe.kyokobot.koe".into(), LevelFilter::TRACE),
            ]),
        };
        assert!(log.enabled_for("moe.kyokobot.koe.gateway", &tracing::Level::DEBUG));
        assert!(!log.enabled_for(REQUEST, &tracing::Level::INFO));
        assert!(log.enabled_for("dev.lavalink.youtube.plugin", &tracing::Level::WARN));
        assert!(log.enabled_for("com.github.topi314.Plugin", &tracing::Level::ERROR));
        assert!(!log.enabled_for("hyper::proto::h1", &tracing::Level::ERROR));
        assert_eq!(abbreviated(REQUEST), "l.server.io.RequestLoggingFilter");
        assert_eq!(
            abbreviated("lavalink.server.config.RequestAuthorizationFilter"),
            "l.s.config.RequestAuthorizationFilter"
        );
        let mut l = Line {
            at: OffsetDateTime::UNIX_EPOCH,
            level: tracing::Level::INFO,
            target: REQUEST,
            thread: "main".into(),
            message: "GET /version".into(),
        };
        assert!(l.format(true, LogFormat::Text).contains(
            "[Lavalink] [           main] l.server.io.RequestLoggingFilter         : GET /version"
        ));
        assert!(
            l.format(false, LogFormat::Text)
                .contains("[Lavalink] [main]")
        );
        let parse = |s: String| serde_json::from_str::<serde_json::Value>(&s).unwrap();
        let ecs = parse(l.format(true, LogFormat::Ecs));
        assert_eq!(ecs["log"]["logger"], REQUEST);
        assert_eq!(ecs["process"]["thread"]["name"], "main");
        let ls = parse(l.format(false, LogFormat::Logstash));
        assert_eq!(ls["logger_name"], REQUEST);
        assert_eq!(ls["level_value"], 20000);
        assert_eq!(ls["message"], ecs["message"]);
        l.message = "\x01".repeat(MAX_MESSAGE);
        let line = l.format(false, LogFormat::Logstash);
        assert!(line.len() <= MAX_MESSAGE);
        assert_eq!(parse(line)["message"], "[message too long, masked]");
    }
}
