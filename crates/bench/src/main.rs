//! Differential bench for HTTP/1, HTTP/2 and WebSocket. Both runs have their own sessions.
mod compare;
mod h2;
mod logs;
mod measure;
mod metrics;
mod scenario;
mod tracks;

use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Error, Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Socket = WebSocketStream<TcpStream>;
const LIMIT: usize = 16 * 1024 * 1024;
const WAIT: Duration = Duration::from_secs(10);

struct Client {
    host: String,
    password: String,
    native: bool,
    inspect_logs: bool,
    sid: String,
    steps: Vec<compare::Step>,
}

impl Client {
    async fn request(
        &self,
        method: &str,
        path: &str,
        auth: Option<&str>,
        mime: &str,
        body: String,
    ) -> Result<Value> {
        let io = TokioIo::new(TcpStream::connect(&self.host).await?);
        let (mut tx, conn) = http1::handshake(io).await?;
        tokio::spawn(async move {
            let _ = timeout(WAIT, conn).await;
        });
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", &self.host);
        if let Some(p) = auth {
            req = req.header("authorization", p)
        }
        if !mime.is_empty() {
            req = req.header("content-type", mime)
        }
        let response = tx
            .send_request(req.body(Full::new(Bytes::from(body)))?)
            .await?;
        let status = response.status().as_u16();
        let headers = compare::headers(status, response.headers(), self.native)?;
        let raw = Limited::new(response.into_body(), LIMIT)
            .collect()
            .await?
            .to_bytes();
        let body = if headers["content-type"] == "application/json" && !raw.is_empty() {
            serde_json::from_slice(&raw)?
        } else {
            json!(std::str::from_utf8(&raw)?)
        };
        if self.inspect_logs {
            // The Java filter writes the end line after returning the response. Isolate the
            // requests so that the next one does not start before that last line.
            sleep(Duration::from_millis(100)).await;
        }
        Ok(json!({"status":status,"headers":headers,"body":body}))
    }

    async fn rest(
        &mut self,
        ids: &'static str,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<()> {
        let (auth, method) = match method.split_once(' ') {
            Some(("no", m)) => (None, m),
            Some(("wrong", m)) => (Some("wrong"), m),
            _ => (Some(self.password.as_str()), method),
        };
        let (mime, body) = match body {
            "" => ("", ""),
            "text/plain" => ("text/plain", "[]"),
            _ => ("application/json", body),
        };
        let url = path.replace("{id}", &self.sid);
        let name = format!("{method} {path}");
        let mut data = timeout(
            WAIT,
            self.request(method, &url, auth, mime, body.to_owned()),
        )
        .await?
        .map_err(|e| format!("{ids} {name} : {e}"))?;
        if matches!(path.split('?').next(), Some("/metrics" | "/probe")) {
            metrics::normalize(&mut data)?;
        }
        if path == "/v4/info" && method == "GET" && data["status"] == 200 {
            self.native = data["body"]["jvm"]
                .as_str()
                .is_some_and(|s| s.starts_with("rust "));
        }
        self.record(ids, &name, data)
    }
    async fn ws(&mut self, ids: &'static str, case: &str) -> Result<Option<Socket>> {
        let mut req = format!("ws://{}/v4/websocket", self.host).into_client_request()?;
        let h = req.headers_mut();
        if case != "no auth" {
            h.insert(
                "authorization",
                if case == "wrong" {
                    "wrong"
                } else {
                    &self.password
                }
                .parse()?,
            );
        }
        if case != "no user" {
            h.insert(
                "user-id",
                match case {
                    "empty" => "",
                    "zero" => "0",
                    "text" => "abc",
                    _ => "1",
                }
                .parse()?,
            );
        }
        if case != "no client" {
            h.insert("client-name", "bench/1".parse()?);
        }
        match case {
            "origin" => {
                h.insert("origin", "http://example.invalid".parse()?);
            }
            "compression" => {
                h.insert(
                    "sec-websocket-extensions",
                    "permessage-deflate; client_max_window_bits".parse()?,
                );
            }
            "unknown" => {
                h.insert("session-id", "unknown".parse()?);
            }
            "resume" | "active" | "expired" => {
                h.insert("session-id", self.sid.parse()?);
            }
            _ => (),
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(LIMIT))
            .max_frame_size(Some(LIMIT));
        let stream = timeout(WAIT, TcpStream::connect(&self.host)).await??;
        let (socket, res) =
            match timeout(WAIT, client_async_with_config(req, stream, Some(config))).await? {
                Ok((s, r)) => (Some(s), r),
                Err(Error::Http(r)) => (None, *r),
                Err(_) => return Err(format!("invalid handshake {case}").into()),
            };
        let code = res.status().as_u16();
        self.record(
            ids,
            case,
            json!({
                "status": code,
                "headers": compare::headers(code, res.headers(), self.native)?,
                "body": res.body().as_deref().unwrap_or_default()
            }),
        )?;
        Ok(socket)
    }
    async fn open(&mut self, ids: &'static str, case: &str) -> Result<Socket> {
        let mut ws = self
            .ws(ids, case)
            .await?
            .ok_or_else(|| format!("{ids} {case} rejected"))?;
        let resume = case == "resume";
        let mut ready = read(&mut ws).await?;
        let mut stats = if resume {
            None
        } else {
            Some(read(&mut ws).await?)
        };
        if !self.native
            && ready["op"] == "stats"
            && let Some(s) = stats.as_mut()
        {
            std::mem::swap(&mut ready, s)
        }
        let sid = ready["sessionId"].as_str().ok_or("session missing")?;
        if ready["op"] != "ready" || ready["resumed"] != resume || resume != (sid == self.sid) {
            return Err(format!("{ids} inconsistent ready ({case})").into());
        }
        if case != "active" {
            self.sid = sid.to_owned()
        }
        self.record("WSK-008", case, ready)?;
        if let Some(s) = stats {
            if s["op"] != "stats" {
                return Err("stats missing".into());
            }
            self.record("WSK-009 INF-005 INF-006 INF-007", case, s)?;
        }
        Ok(ws)
    }
}

async fn read(ws: &mut Socket) -> Result<Value> {
    Ok(
        match timeout(WAIT, ws.next())
            .await?
            .ok_or("WebSocket interrupted")??
        {
            Message::Text(s) => serde_json::from_str(&s)?,
            Message::Close(Some(c)) => {
                json!({"close":u16::from(c.code),"reason":c.reason.as_str()})
            }
            Message::Pong(p) => json!({"pong":p.as_ref()}),
            _ => return Err("unexpected frame".into()),
        },
    )
}

async fn connect(host: &str, profile: &str) -> Result<Client> {
    let c = Client {
        host: host
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .into(),
        password: std::env::var("BENCH_PASSWORD")?,
        sid: String::new(),
        native: false,
        inspect_logs: profile.starts_with("logs"),
        steps: vec![],
    };
    timeout(Duration::from_secs(90), async {
        loop {
            if let Ok(Ok(v)) = timeout(
                WAIT,
                c.request("GET", "/version", Some(&c.password), "", String::new()),
            )
            .await
            {
                if v["status"] != 200 {
                    return Err("authentication rejected");
                }
                return Ok(());
            }
            sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .map_err(|_| format!("{host} unavailable"))??;
    Ok(c)
}

async fn run(mut c: Client, profile: &str) -> Result<Vec<compare::Step>> {
    c.scenario(profile)
        .await
        .map_err(|e| format!("{}, step {}: {e}", c.host, c.steps.len() + 1))?;
    Ok(c.steps)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    if std::env::args().nth(1).as_deref() == Some("--measure") {
        return measure::run();
    }
    let (mut reference, mut candidate, mut profile) = (None, None, "api".to_owned());
    while let Some(k) = args.next() {
        let value = args.next().ok_or("missing value")?;
        match k.as_str() {
            "--reference" => reference = Some(value),
            "--candidate" => candidate = Some(value),
            "--profile" => profile = value,
            "--logs" => return logs::compare(&value, args.next().as_deref() == Some("rust")),
            _ => {
                return Err(concat!(
                    "usage: bench --reference host:port --candidate host:port ",
                    "[--profile api|tracks|filters|defaults|lifetime|logs|logs-all|logs-min|logs-off|logs-level|",
                    "metrics|metrics-default|metrics-off|h2|h2-off]"
                )
                .into());
            }
        }
    }
    let a = reference.ok_or("--reference missing")?;
    let b = candidate.ok_or("--candidate missing")?;
    // The WSK-009 minute starts after both startups, however long the first one takes.
    let (a, b) = tokio::try_join!(connect(&a, &profile), connect(&b, &profile))?;
    let (a, b) = tokio::try_join!(run(a, &profile), run(b, &profile))?;
    compare::compare(a, b)
}
