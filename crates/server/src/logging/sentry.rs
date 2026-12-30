//! Envelopes sent after redaction. Sentry failures stay in the local log.
use super::{Config, DRAIN, Line, redact};
use flate2::{Compression, write::GzEncoder};
use hyper::{
    Method,
    header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderValue},
};
use serde_json::{Value, json};
use sources::http::{Client, Request};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::{collections::VecDeque, io::Write};
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};
use url::Url;

const TARGET: &str = "lavalink.server.config.SentryConfiguration";
const INVALID: &str = "invalid sentry.dsn";
const QUEUE: usize = 64;
const MAX_CRUMBS: usize = 100;
const CRUMB_BYTES: usize = 1024;

#[derive(Clone)]
pub(super) struct Sender {
    tx: mpsc::Sender<Option<Arc<Line>>>,
    lost: Arc<AtomicU64>,
}
impl Sender {
    pub fn send(&self, line: Arc<Line>) {
        if line.level <= tracing::Level::WARN
            && line.target != TARGET
            && self.tx.try_send(Some(line)).is_err()
        {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct Worker {
    pub sender: Sender,
    task: JoinHandle<()>,
}
impl Worker {
    pub fn start(config: &Config, secrets: &[String]) -> Result<Option<Self>, String> {
        if config.sentry_dsn.trim().is_empty() {
            return Ok(None);
        }
        let target = Endpoint::new(config, secrets)?;
        let (tx, mut rx) = mpsc::channel::<Option<Arc<Line>>>(QUEUE);
        let lost = Arc::new(AtomicU64::default());
        let sender = Sender {
            tx,
            lost: lost.clone(),
        };
        let task = tokio::spawn(async move {
            // The Java appender keeps the warnings in the history of the next error.
            let mut crumbs = VecDeque::new();
            while let Some(Some(line)) = rx.recv().await {
                let error = line.level == tracing::Level::ERROR;
                if error
                    && !matches!(
                        timeout(DRAIN, target.post(&line, &crumbs)).await,
                        Ok(Ok(()))
                    )
                {
                    lost.fetch_add(1, Ordering::Relaxed);
                }
                if crumbs.len() == MAX_CRUMBS {
                    crumbs.pop_front();
                }
                crumbs.push_back(json!({
                    "timestamp":line.at.unix_timestamp_nanos() as f64/1e9,
                    "category":line.target,
                    "level":if error {"error"}else{"warning"},
                    "message":&line.message[..line.message.floor_char_boundary(CRUMB_BYTES.min(line.message.len()))]
                }));
                let n = lost.swap(0, Ordering::Relaxed);
                if n > 0 {
                    tracing::warn!(target:TARGET,"{n} Sentry events not sent");
                }
            }
        });
        Ok(Some(Self { sender, task }))
    }
    pub async fn shutdown(mut self) {
        if timeout(DRAIN, async {
            let _ = self.sender.tx.send(None).await;
            let _ = (&mut self.task).await;
        })
        .await
        .is_err()
        {
            self.task.abort();
        }
    }
}

struct Endpoint {
    client: Client,
    url: String,
    auth: HeaderValue,
    extra: Value,
}
impl Endpoint {
    fn new(cfg: &Config, secrets: &[String]) -> Result<Self, String> {
        let mut u = Url::parse(&cfg.sentry_dsn).map_err(|_| INVALID)?;
        let key = u.username();
        if key.is_empty()
            || !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(INVALID.into());
        }
        let mut auth = HeaderValue::from_str(&format!(
            "Sentry sentry_version=7, sentry_key={key}, sentry_client=lvrs/{}",
            crate::stats::VERSION
        ))
        .map_err(|_| INVALID)?;
        auth.set_sensitive(true);
        u.set_password(None).map_err(|_| INVALID)?;
        u.set_username("").map_err(|_| INVALID)?;
        u.set_query(None);
        u.set_fragment(None);
        let id = u
            .path()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty() && s.bytes().all(|n| n.is_ascii_digit()))
            .ok_or(INVALID)?
            .to_owned();
        u.path_segments_mut()
            .map_err(|_| INVALID)?
            .pop_if_empty()
            .pop()
            .extend(["api", &id, "envelope", ""]);
        let client = crate::operator_client(&u)?;
        let mut extra = json!({"platform":"native","tags":{}});
        let safe =
            |v: &str| redact::path(v) == v && !secrets.iter().any(|secret| v.contains(secret));
        for (k, v) in &cfg.sentry_tags {
            if !redact::sensitive(k) && safe(k) && safe(v) {
                extra["tags"][k] = json!(v);
            }
        }
        if !cfg.sentry_environment.trim().is_empty() && safe(&cfg.sentry_environment) {
            extra["environment"] = json!(cfg.sentry_environment);
        }
        let commit = env!("LVRS_COMMIT");
        if !matches!(commit, "" | "unknown") {
            extra["release"] = json!(commit);
        }
        Ok(Self {
            client,
            url: u.into(),
            auth,
            extra,
        })
    }

    async fn post(&self, line: &Line, crumbs: &VecDeque<Value>) -> Result<(), ()> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| ())?;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        let mut event = self.extra.clone();
        event["event_id"] = json!(id);
        event["timestamp"] = json!(line.at.unix_timestamp_nanos() as f64 / 1e9);
        event["level"] = json!("error");
        event["logger"] = json!(line.target);
        event["message"] = json!({"formatted":line.message});
        event["breadcrumbs"] = json!(crumbs);
        let data = event.to_string();
        let envelope = json!({"event_id":id});
        let item = json!({"type":"event","length":data.len()});
        let mut req = Request::get(&self.url);
        req.method = Method::POST;
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        writeln!(gz, "{envelope}\n{item}\n{data}").map_err(|_| ())?;
        req.body = gz.finish().map_err(|_| ())?.into();
        req.headers
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        req.cookies = false;
        req.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-sentry-envelope"),
        );
        req.headers.insert("x-sentry-auth", self.auth.clone());
        let resp = self.client.request(req).await.map_err(|_| ())?;
        if !(200..300).contains(&resp.status) {
            return Err(());
        }
        resp.bytes(64 * 1024).await.map_err(|_| ())?;
        Ok(())
    }
}

#[tokio::test]
async fn envelopes_after_redaction() {
    use super::Logger;
    use crate::fixture::stub;
    let (url, mut received) = stub(200, "{}").await;
    let dsn = url.replace("http://", "http://public:private@");
    let cfg=Config::parse(&format!("lavalink.server.password: hidden\nsentry.dsn: {dsn}/prefix/123\nsentry.environment: staging\nsentry.tags: {{region: local, token: sentinel}}"),&Default::default()).unwrap();
    let secrets: Vec<_> = redact::secrets(&cfg).map(str::to_owned).collect();
    let worker = Worker::start(&cfg, &secrets).unwrap().unwrap();
    let log = Logger {
        sinks: vec![],
        levels: Default::default(),
        secrets,
        sentry: Some(worker.sender.clone()),
    };
    tracing::subscriber::with_default(log, || {
        tracing::info!(target:"moe.kyokobot.koe.gateway","info");
        tracing::warn!(target:"moe.kyokobot.koe.gateway",token="never-send","warning hidden");
        tracing::error!(target:"dev.lavalink.youtube.plugin","failure");
        tracing::error!(target:"com.github.topi314.plugin","another failure");
    });
    worker.shutdown().await;
    assert_eq!(received.len(), 2);
    for (count, message) in [(1, "failure"), (2, "another failure")] {
        let req = received.try_recv().unwrap();
        assert_eq!(req.method(), "POST");
        assert_eq!(req.uri(), "/prefix/api/123/envelope/");
        assert_eq!(req.headers()[CONTENT_TYPE], "application/x-sentry-envelope");
        assert!(
            req.headers()["x-sentry-auth"]
                .to_str()
                .unwrap()
                .contains("sentry_key=public")
        );
        assert!(!req.headers().contains_key("authorization"));
        use std::io::Read;
        assert_eq!(req.headers()[CONTENT_ENCODING], "gzip");
        let mut text = String::new();
        flate2::read::GzDecoder::new(req.body().as_ref())
            .take(128 * 1024)
            .read_to_string(&mut text)
            .unwrap();
        for secret in ["never-send", "private", "hidden", "sentinel"] {
            assert!(!text.contains(secret));
        }
        let parts: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["event_id"], parts[2]["event_id"]);
        assert_eq!(parts[1]["type"], "event");
        assert_eq!(parts[1]["length"], text.lines().nth(2).unwrap().len());
        assert_eq!(parts[2]["environment"], "staging");
        assert_eq!(parts[2]["tags"], json!({"region":"local"}));
        assert_eq!(parts[2]["level"], "error");
        assert_eq!(parts[2]["message"]["formatted"], message);
        assert_eq!(parts[2]["breadcrumbs"].as_array().unwrap().len(), count);
        assert_eq!(parts[2]["breadcrumbs"][0]["level"], "warning");
    }
}
