//! Prometheus 0.0.4 exposition. The counters keep no unbounded label.
use crate::stats::{self, Stats};
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    fs::{self, File},
    io::Read,
    sync::{Arc, Mutex},
};
const MAX_SERIES: usize = 16_384;
const MAX_LABEL: usize = 128;
const OVERFLOW: &str = "__other__";
const OUTCOMES: &str = "lavalink_source_requests_total";
pub const CONTENT_TYPE: &str = "text/plain;version=0.0.4;charset=utf-8";

#[derive(Clone)]
pub struct Counter {
    name: &'static str,
    help: &'static str,
    labels: &'static [&'static str],
    values: Arc<Mutex<BTreeMap<Vec<String>, Sample>>>,
}
#[derive(Clone, Copy)]
struct Sample {
    count: u64,
    since: u64,
}

impl Counter {
    pub(crate) fn outcome(&self, source: &str, stage: &str, reason: Option<track::Reason>) {
        self.increment(&[source, stage, reason.map_or("success", track::Reason::name)]);
    }
    pub fn increment(&self, labels: &[&str]) {
        if labels.len() != self.labels.len() {
            return;
        }
        let Ok(mut values) = self.values.lock() else {
            return;
        };
        let mut key = if labels.iter().any(|s| s.len() > MAX_LABEL) {
            vec![OVERFLOW.to_owned(); labels.len()]
        } else {
            labels.iter().map(|s| s.to_string()).collect()
        };
        // An overflow series keeps the total even with a flood of distinct guilds.
        if values.len() >= MAX_SERIES && !values.contains_key(&key) {
            key = vec![OVERFLOW.to_owned(); labels.len()];
        }
        let sample = values.entry(key).or_insert_with(|| Sample {
            count: 0,
            since: stats::now(),
        });
        sample.count = sample.count.saturating_add(1);
    }
    fn expose(&self, out: &mut String, filter: &HashSet<String>) {
        let Some(base) = self.name.strip_suffix("_total") else {
            return;
        };
        let created = format!("{base}_created");
        if !filter.is_empty() && !filter.contains(self.name) && !filter.contains(&created) {
            return;
        }
        let Ok(values) = self.values.lock() else {
            return;
        };
        if values.is_empty() {
            return;
        }
        for (name, kind) in [(self.name, "counter"), (&created, "gauge")] {
            if self.name == OUTCOMES && kind == "gauge" {
                continue;
            }
            // The Java collector also emits the counter descriptors for the _created filter.
            let include = filter.is_empty() || filter.contains(name);
            if include || kind == "counter" {
                let _ = writeln!(out, "# HELP {name} {}\n# TYPE {name} {kind}", self.help);
            }
            if !include {
                continue;
            }
            for (labels, v) in values.iter() {
                out.push_str(name);
                if !labels.is_empty() {
                    out.push('{');
                    for (key, value) in self.labels.iter().zip(labels) {
                        out.push_str(key);
                        out.push_str("=\"");
                        let mut rest = value.as_str();
                        while let Some(i) = rest.find(['\\', '"', '\n']) {
                            out.push_str(&rest[..i]);
                            out.push_str(match rest.as_bytes()[i] {
                                b'\\' => "\\\\",
                                b'"' => "\\\"",
                                _ => "\\n",
                            });
                            rest = &rest[i + 1..];
                        }
                        out.push_str(rest);
                        out.push_str("\",");
                    }
                    out.push('}');
                }
                if kind == "counter" {
                    let _ = writeln!(out, " {}.0", v.count);
                } else {
                    let _ = writeln!(out, " {}.{:03}", v.since / 1000, v.since % 1000);
                }
            }
        }
    }
}

pub struct Metrics {
    counters: Vec<Counter>,
    pub(crate) youtube: [Option<sources::youtube::YouTube>; 2],
    ticks: f64,
    started: f64,
}
impl Metrics {
    pub(crate) fn new() -> Self {
        let mut m = Self {
            counters: Vec::new(),
            youtube: [None, None],
            ticks: clock_ticks(),
            started: stats::now() as f64 / 1000.,
        };
        m.register(
            "lavalink_tracks_played_total",
            "Total number of tracks played by source",
            &["source", "guild_id"],
        );
        m.register(
            "lavalink_item_load_results_total",
            "Total number of audio item load results by source and result type",
            &["source", "result"],
        );
        m.register(
            OUTCOMES,
            "Source operations by stage and outcome",
            &["source", "stage", "result"],
        );
        m.register(
            "lavalink_source_recoveries_total",
            "Source recoveries by outcome",
            &["source", "result"],
        );
        m
    }
    pub(crate) fn recovery(&self) -> sources::http::Recovery {
        let counter = self.counters[3].clone();
        Arc::new(move |source, result| counter.increment(&[source, result]))
    }
    pub(crate) fn outcomes(&self) -> &Counter {
        &self.counters[2]
    }
    pub(crate) fn playback(&self, sources: &sources::Sources, name: &str) -> Option<Counter> {
        sources
            .active()
            .any(|s| s.name() == name)
            .then(|| self.outcomes().clone())
    }
    /// At module initialization. The Prometheus name ends with "_total".
    pub fn register(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: &'static [&'static str],
    ) -> Counter {
        if let Some(c) = self.counters.iter().find(|c| c.name == name) {
            return c.clone();
        }
        let counter = Counter {
            name,
            help,
            labels,
            values: Arc::default(),
        };
        self.counters.push(counter.clone());
        counter
    }
    pub fn record_play(&self, source: &str, guild_id: &str) {
        self.counters[0].increment(&[source, guild_id]);
    }
    pub fn record_load_result(&self, source: &str, result: &str) {
        self.counters[1].increment(&[source, result]);
    }

    pub(crate) fn render(&self, stats: &Stats, query: &str) -> String {
        let filter = names(query);
        let mut out = String::with_capacity(1800);
        let mut metric = |name: &str, help: &str, kind: &str, n: f64| {
            if filter.is_empty() || filter.contains(name) {
                let _ = writeln!(
                    out,
                    "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {n:?}"
                );
            }
        };
        let data = stats.get(false);
        for (name, help, section, key) in [
            (
                "lavalink_players_total",
                "Total number of players connected.",
                "",
                "players",
            ),
            (
                "lavalink_playing_players_total",
                "Number of players currently playing audio.",
                "",
                "playingPlayers",
            ),
            (
                "lavalink_uptime_milliseconds",
                "Uptime of the node in milliseconds.",
                "",
                "uptime",
            ),
            (
                "lavalink_memory_free_bytes",
                "Memory statistics in bytes. (Free)",
                "memory",
                "free",
            ),
            (
                "lavalink_memory_used_bytes",
                "Memory statistics in bytes. (Used)",
                "memory",
                "used",
            ),
            (
                "lavalink_memory_allocated_bytes",
                "Memory statistics in bytes. (Allocated)",
                "memory",
                "allocated",
            ),
            (
                "lavalink_memory_reservable_bytes",
                "Memory statistics in bytes. (Reservable)",
                "memory",
                "reservable",
            ),
            (
                "lavalink_cpu_cores",
                "CPU statistics. (Cores)",
                "cpu",
                "cores",
            ),
            (
                "lavalink_cpu_system_load_percentage",
                "CPU statistics. (System Load)",
                "cpu",
                "systemLoad",
            ),
            (
                "lavalink_cpu_lavalink_load_percentage",
                "CPU statistics. (LL Load)",
                "cpu",
                "lavalinkLoad",
            ),
        ] {
            let value = if section.is_empty() {
                &data[key]
            } else {
                &data[section][key]
            };
            metric(name, help, "gauge", value.as_f64().unwrap_or_default());
        }
        if filter.is_empty() || filter.iter().any(|name| name.starts_with("process_")) {
            let open = fs::read_dir("/proc/self/fd")
                .map_or(0, |f| f.take(1 << 20).count().saturating_sub(1));
            let max = stats::read("/proc/self/limits")
                .lines()
                .find_map(|s| {
                    s.strip_prefix("Max open files")?
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or_default();
            metric(
                "process_cpu_seconds_total",
                "Total user and system CPU time spent in seconds.",
                "counter",
                stats::process_ticks() as f64 / self.ticks,
            );
            metric(
                "process_start_time_seconds",
                "Start time of the process since unix epoch in seconds.",
                "gauge",
                self.started,
            );
            metric(
                "process_open_fds",
                "Number of open file descriptors.",
                "gauge",
                open as f64,
            );
            metric(
                "process_max_fds",
                "Maximum number of open file descriptors.",
                "gauge",
                max as f64,
            );
            metric(
                "process_virtual_memory_bytes",
                "Virtual memory size in bytes.",
                "gauge",
                stats::memory("/proc/self/status", "VmSize:") as f64,
            );
            metric(
                "process_resident_memory_bytes",
                "Resident memory size in bytes.",
                "gauge",
                data["memory"]["used"].as_f64().unwrap_or_default(),
            );
        }
        for counter in &self.counters {
            counter.expose(&mut out, &filter)
        }
        const CLIENTS: &str = "lavalink_youtube_client_results_total";
        const ALERT: &str = "lavalink_youtube_client_alert";
        if !filter.is_empty() && !filter.contains(CLIENTS) && !filter.contains(ALERT) {
            return out;
        }
        let snapshots = self
            .youtube
            .each_ref()
            .map(|yt| yt.as_ref().map(|yt| yt.metrics()));
        for (name, kind, help) in [
            (CLIENTS, "counter", "YouTube attempts by client and result"),
            (
                ALERT,
                "gauge",
                "Last attempt on the first YouTube client failed",
            ),
        ] {
            if !filter.is_empty() && !filter.contains(name) {
                continue;
            }
            let mut first = true;
            for (source, clients) in ["builtin", "plugin"].into_iter().zip(&snapshots) {
                let Some(serde_json::Value::Array(clients)) = clients else {
                    continue;
                };
                for (i, row) in clients.iter().enumerate() {
                    if first {
                        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
                        first = false;
                    }
                    // The same profile can be declared several times.
                    let labels =
                        format!("source=\"{source}\",client={},index=\"{i}\"", row["client"]);
                    if name == CLIENTS {
                        for result in ["success", "empty", "denied", "login", "script", "http"] {
                            let _ = writeln!(
                                out,
                                "{name}{{{labels},result=\"{result}\",}} {}.0",
                                row[result]
                            );
                        }
                    } else if i == 0 {
                        let _ = writeln!(
                            out,
                            "{name}{{{labels},}} {}.0",
                            u8::from(row["alert"] == true)
                        );
                    }
                }
            }
        }
        out
    }
}

fn names(query: &str) -> HashSet<String> {
    let mut list: Vec<_> = form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k == "name[]")
        .map(|(_, v)| v.into_owned())
        .collect();
    if list.len() == 1 {
        return list
            .remove(0)
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    list.into_iter().collect()
}

// AT_CLKTCK is the frequency of the /proc/self/stat counters, independent of the CPU frequency.
pub(crate) fn clock_ticks() -> f64 {
    let mut bytes = [0u8; 2 * size_of::<usize>()];
    if let Ok(mut f) = File::open("/proc/self/auxv") {
        for _ in 0..128 {
            if f.read_exact(&mut bytes).is_err() {
                break;
            }
            let (a, b) = bytes.split_at(size_of::<usize>());
            if a == 17usize.to_ne_bytes()
                && let Ok(v) = b.try_into()
            {
                let hz = usize::from_ne_bytes(v);
                if hz != 0 {
                    return hz as f64;
                }
            }
        }
    }
    100.
}

#[cfg(test)]
mod tests {
    use super::*;
    // In release, time the bytes received on the loopback, HTTP headers included.
    #[tokio::test]
    async fn full_exposition() {
        use crate::{App, api, config::Config};
        use hyper::{server::conn::http1, service::service_fn};
        use hyper_util::rt::TokioIo;
        use std::time::{Duration, Instant};
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::{TcpListener, TcpStream},
            time::timeout,
        };
        let cfg=Config::parse("lavalink.server.password: unit\nmetrics.prometheus: {enabled: true, endpoint: /metrics}",&Default::default()).unwrap();
        let app = Arc::new(App::new(cfg).await.unwrap());
        let m = app.metrics.as_ref().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        for i in 0..MAX_SERIES {
            m.record_play(
                "youtube",
                &(100_000_000_000_000_000u64 + i as u64).to_string(),
            );
        }
        for counters in [1, 2] {
            if counters == 2 {
                for i in 0..MAX_SERIES {
                    m.record_load_result(&format!("source-{i:05}"), "track");
                }
            }
            let mut timings = Vec::new();
            let mut lengths = Vec::new();
            for _ in 0..if cfg!(debug_assertions) { 1 } else { 21 } {
                let app = app.clone();
                let (size,elapsed)=timeout(Duration::from_secs(15),async{
                    let mut stream=TcpStream::connect(addr).await.unwrap();
                    let (conn,peer)=listener.accept().await.unwrap();
                    let seat=Arc::<crate::seats::Seat>::default();
                    let service=service_fn(move |req|api::handle(app.clone(),peer,seat.clone(),req));
                    let task=tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(conn),service));
                    let mut raw=Vec::new();
                    let start=Instant::now();
                    stream.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
                    stream.take(16*1024*1024).read_to_end(&mut raw).await.unwrap();
                    let elapsed=start.elapsed().as_micros();
                    task.await.unwrap().unwrap();
                    assert!(raw.starts_with(b"HTTP/1.1 200 "));
                    let header=raw.windows(4).position(|w|w==b"\r\n\r\n").unwrap()+4;
                    let content=std::str::from_utf8(&raw[header..]).unwrap();
                    assert_eq!(content.lines().filter(|l|l.starts_with("lavalink_tracks_played_total{")).count(),MAX_SERIES);
                    assert_eq!(content.lines().filter(|l|l.starts_with("lavalink_item_load_results_total{")).count(),(counters-1)*MAX_SERIES);
                    (content.len(),elapsed)
                }).await.unwrap();
                timings.push(elapsed);
                lengths.push(size);
            }
            timings.sort_unstable();
            lengths.sort_unstable();
            println!(
                "{counters} × {MAX_SERIES} series, body {}–{} bytes, {} GET /metrics, median {} µs, p95 {} µs",
                lengths[0],
                lengths[lengths.len() - 1],
                timings.len(),
                timings[timings.len() / 2],
                timings[timings.len() * 95 / 100]
            );
        }
    }

    #[test]
    fn recovery_counter_only_after_a_retry() {
        let metrics = Metrics::new();
        let stats = Stats::new();
        let query = "name[]=lavalink_source_recoveries_total";
        assert!(!metrics.render(&stats, query).contains("recoveries_total"));
        let record = metrics.recovery();
        record("soundcloud", "success");
        record("soundcloud", "success");
        assert!(metrics.render(&stats, query).contains(
            "lavalink_source_recoveries_total{source=\"soundcloud\",result=\"success\",} 2.0"
        ));
    }

    #[test]
    fn source_counters_only() {
        let metrics = Metrics::new();
        let client = sources::http::Client::new(sources::tls_roots().unwrap(), Default::default());
        let sources = sources::Sources::new(client, Default::default()).unwrap();
        assert!(metrics.playback(&sources, "invented").is_none());
        assert!(metrics.playback(&sources, "http").is_some());
        let counter = metrics.outcomes();
        counter.outcome("youtube", "search", None);
        counter.outcome("youtube", "open", Some(track::Reason::Denied));
        counter.outcome("soundcloud", "play", Some(track::Reason::Network));
        let out = metrics.render(&Stats::new(), "name[]=lavalink_source_requests_total");
        assert_eq!(out.lines().count(), 5);
        assert!(out.contains("result=\"denied\"") && out.contains("result=\"network\""));
        assert!(!out.contains("guild_id") && !out.contains("_created"));
    }

    #[test]
    fn bounded_and_escaped() {
        let mut m = Metrics::new();
        let stats = Stats::new();
        let extra = m.register("example_total", "Example", &["name"]);
        extra.increment(&["x\"\\y\nz"]);
        assert!(
            m.render(&stats, "name[]=example_total")
                .contains("name=\"x\\\"\\\\y\\nz\",} 1.0")
        );
        for i in 0..MAX_SERIES + 5 {
            m.record_play("test", &i.to_string());
        }
        m.record_play("test", &"a".repeat(200));
        let out = m.render(&stats, "name[]=lavalink_tracks_played_total");
        assert_eq!(out.lines().count(), 2 + MAX_SERIES + 1);
        assert!(out.contains("guild_id=\"__other__\",} 6.0"));
        assert!(!out.contains("process_"));
        assert!(m.render(&stats, "name[]=absent").is_empty());
    }
}
