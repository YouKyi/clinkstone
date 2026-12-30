use crate::{
    App, audio,
    logging::RequestLog,
    player::{self, Patch},
    seats::Seat,
    stats, ws,
};
use http_body_util::{BodyExt, Either, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
    header::{self, HeaderValue},
};
use serde_json::{Value, json};
use sources::youtube::{Account, RestError, YouTube};
use std::{
    convert::Infallible,
    fmt::Write,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::{sleep, timeout},
};
use track::CodecError;

pub type Reply = Response<Either<Full<Bytes>, UnsyncBoxBody<Bytes, std::io::Error>>>;
pub type Result<T> = std::result::Result<T, Fault>;
const MAX_BODY: usize = 16 * 1024 * 1024;
/// A JSON body takes up to sixteen times its size once parsed. Beyond this threshold, only
/// one at a time: four 16 MiB bodies took 458 MiB.
const SMALL_BODY: usize = 64 * 1024;
static LARGE_BODY: Semaphore = Semaphore::const_new(1);
/// A response waits as long as the connection has not given the password. Otherwise 64 strangers
/// take a whole processor away from the sound, 404 and 405 included.
const STRANGER_PAUSE: Duration = Duration::from_millis(100);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
const JSON: &str = "application/json";
const LAVASRC_CONFIG: &str = "/v4/lavasrc/config";

pub struct Fault {
    pub(crate) status: u16,
    message: String,
    trace: String,
}
impl Fault {
    pub(crate) fn session_missing(&self) -> bool {
        self.status == 404 && self.message == "Session not found"
    }
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        let message = message.into();
        let reason = StatusCode::from_u16(status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or_default();
        let reason = reason.replace(' ', "_").to_ascii_uppercase();
        let trace = format!(
            "org.springframework.web.server.ResponseStatusException: {status} {reason} \"{message}\""
        );
        Self {
            status,
            message,
            trace,
        }
    }
    pub fn bad() -> Self {
        Self::new(400, "Bad Request")
    }
    pub fn unexpected(cause: impl Into<String>) -> Self {
        let cause = cause.into();
        let message = format!("Request processing failed: {cause}");
        let trace = cause;
        Self {
            status: 500,
            message,
            trace,
        }
    }
    fn reply(self, path: &str, trace: bool) -> Reply {
        let error = StatusCode::from_u16(self.status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or_default();
        let mut value = json!({"timestamp": stats::now(), "status": self.status, "error": error});
        if trace {
            value["trace"] = json!(self.trace)
        }
        // The modified Lavalink image (70-additions.md) omits the message field on plugin errors.
        if path != "/youtube" && !path.starts_with("/youtube/") {
            value["message"] = self.message.into();
        }
        value["path"] = public_path(path).into();
        let mut r = json_reply(self.status, value);
        if self.status == 415 {
            r.headers_mut().insert(
                header::ACCEPT,
                HeaderValue::from_static("application/json, application/*+json"),
            );
        }
        r
    }
}
fn public_path(path: &str) -> &str {
    if path.starts_with("/youtube/oauth/") {
        "/youtube/oauth/***"
    } else {
        path
    }
}

impl From<RestError> for Fault {
    fn from(error: RestError) -> Self {
        Self::new(error.status, error.message)
    }
}
impl From<CodecError> for Fault {
    fn from(e: CodecError) -> Self {
        if matches!(
            e,
            CodecError::EndOfInput
                | CodecError::InvalidUtf(_)
                | CodecError::PartialUtf
                | CodecError::Skip { .. }
                | CodecError::TooLong
        ) {
            let trace = e.to_string();
            let message = trace
                .split_once(": ")
                .map_or("No message available", |(_, m)| m)
                .to_owned();
            return Self {
                status: 500,
                message,
                trace,
            };
        }
        Self::unexpected(e.to_string())
    }
}

async fn track(app: &App, s: &str) -> Result<Value> {
    let t = app.decode(s).await?;
    if let Some(data) = t.data {
        return Ok(*data);
    }
    Ok(audio::track(&t.track, Some(s), None, None)?)
}

pub fn empty(code: u16) -> Reply {
    let mut r = Response::new(Either::Left(Full::new(Bytes::new())));
    *r.status_mut() = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    r
}
pub(crate) fn reply(code: u16, mime: &'static str, data: Bytes) -> Reply {
    let mut r = empty(code);
    r.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    *r.body_mut() = Either::Left(Full::new(data));
    r
}
pub(crate) fn json_reply(code: u16, body: Value) -> Reply {
    reply(code, JSON, body.to_string().into())
}

pub(crate) fn query(q: &str, name: &str) -> Option<String> {
    form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

type Large = Option<SemaphorePermit<'static>>;
/// The token handed out with a large body is kept as long as its value.
async fn body(req: Request<Incoming>, log: &mut RequestLog<'_>) -> Result<(Value, Large)> {
    let private = req.uri().path() == LAVASRC_CONFIG;
    let mime = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .unwrap_or("application/octet-stream");
    let base = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if base != JSON && !(base.starts_with("application/") && base.ends_with("+json")) {
        let mime = if base.starts_with("text/") && !mime.contains(';') {
            format!("{mime};charset=UTF-8")
        } else {
            mime.into()
        };
        return Err(Fault::new(
            415,
            format!("Content-Type '{mime}' is not supported."),
        ));
    }
    let (bytes, large) = raw(req).await?;
    let value = serde_json::from_slice(&bytes);
    if !private {
        log.payload(&bytes, value.as_ref().ok());
    }
    value.map(|v| (v, large)).map_err(|err| {
        let mut fault = Fault::bad();
        let msg = if err.is_eof() && bytes.trim_ascii_start().starts_with(b"{") {
            "Expected end of the object '}', but had 'EOF' instead at path: $"
        } else {
            "Invalid JSON"
        };
        fault.trace = format!(
            "org.springframework.http.converter.HttpMessageNotReadableException: Could not read \
             kotlinx.serialization.json.JsonImpl: {msg}\n\
             Caused by: kotlinx.serialization.json.internal.JsonDecodingException: {msg}"
        );
        fault
    })
}

pub(crate) async fn raw(req: Request<Incoming>) -> Result<(Vec<u8>, Large)> {
    if req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|n| n > MAX_BODY as u64)
    {
        return Err(Fault::new(413, "Payload Too Large"));
    }
    timeout(BODY_TIMEOUT, async {
        let mut body = Limited::new(req.into_body(), MAX_BODY);
        let (mut bytes, mut large) = (Vec::new(), None);
        while let Some(frame) = body.frame().await {
            let Ok(data) = frame?.into_data() else {
                continue;
            };
            // Depending on what is received: a small body without an announced size does not wait.
            if large.is_none() && bytes.len() + data.len() > SMALL_BODY {
                large = LARGE_BODY.acquire().await.ok();
            }
            bytes.extend_from_slice(&data);
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((bytes, large))
    })
    .await
    .map_err(|_| Fault::new(408, "Request Timeout"))?
    .map_err(|_| Fault::new(413, "Payload Too Large"))
}

fn methods(path: &[&str], youtube: bool) -> Option<&'static str> {
    match path {
        ["youtube"] | ["youtube", "vr"] if youtube => Some("GET, POST"),
        ["youtube", "oauth" | "stream", id] | ["youtube", "oauth", "vr", id]
            if youtube && !id.is_empty() =>
        {
            Some("GET")
        }
        [""]
        | ["version"]
        | ["error"]
        | ["v3", "websocket"]
        | [
            "v4",
            "info" | "stats" | "loadtracks" | "decodetrack" | "websocket",
        ]
        | ["v4", "routeplanner", "status"] => Some("GET"),
        ["v4", "decodetracks"] | ["v4", "routeplanner", "free", "address" | "all"] => Some("POST"),
        ["v4", "sessions", s] if !s.is_empty() => Some("PATCH"),
        ["v4", "sessions", s, "players"] if !s.is_empty() => Some("GET"),
        ["v4", "sessions", s, "players", g] if !s.is_empty() && !g.is_empty() => {
            Some("DELETE, GET, PATCH")
        }
        _ => None,
    }
}

fn auth_log(missing: bool, ip: IpAddr, method: &str, path: &str) -> String {
    let why = if missing { "missing" } else { "failed" };
    format!("Authorization {why} for {ip} on {method} {path}")
}

pub async fn handle(
    app: Arc<App>,
    remote: SocketAddr,
    seat: Arc<Seat>,
    req: Request<Incoming>,
) -> std::result::Result<Reply, Infallible> {
    let mut log = RequestLog::new(&app.config, &req, remote.ip());
    let uri = req.uri().clone();
    let method = req.method().clone();
    let trace = query(uri.query().unwrap_or_default(), "trace")
        .is_some_and(|s| s.eq_ignore_ascii_case("true"));
    let mut response = route(
        &app,
        remote,
        seat.clone(),
        req,
        method.as_str(),
        &uri,
        &mut log,
    )
    .await
    .unwrap_or_else(|e| e.reply(uri.path(), trace));
    if !seat.trusted() {
        sleep(STRANGER_PAUSE).await;
    }
    response
        .headers_mut()
        .insert("lavalink-api-version", HeaderValue::from_static("4"));
    Ok(response)
}

async fn route(
    app: &Arc<App>,
    remote: SocketAddr,
    seat: Arc<Seat>,
    req: Request<Incoming>,
    m: &str,
    uri: &hyper::Uri,
    log: &mut RequestLog<'_>,
) -> Result<Reply> {
    let path = uri.path();
    let q = uri.query().unwrap_or_default();
    let parts: Vec<_> = path.strip_prefix('/').unwrap_or(path).split('/').collect();
    let cfg = &app.config;
    let endpoint = if cfg.prometheus_endpoint.is_empty() {
        "/metrics"
    } else {
        &cfg.prometheus_endpoint
    };
    let lava = app
        .audio
        .lavasrc
        .as_ref()
        .filter(|_| path == LAVASRC_CONFIG);
    let known = app.audio.known.as_deref().and_then(|k| k.methods(&parts));
    let metrics = app
        .metrics
        .as_ref()
        .filter(|_| path == endpoint && lava.is_none() && known.is_none());
    let Some(allowed) = lava
        .map(|_| "PATCH")
        .or(known)
        .or_else(|| metrics.map(|_| "GET"))
        .or_else(|| methods(&parts, app.audio.youtube.is_some()))
    else {
        if let Some(host) = &app.host
            && parts.first() != Some(&"bridge")
        {
            let auth = req.headers().get(header::AUTHORIZATION);
            if !auth.is_some_and(|h| app.authorized(h.as_bytes())) {
                return Ok(empty(if auth.is_none() { 401 } else { 403 }));
            }
            seat.trust();
            return Box::pin(host.relay(app, req)).await;
        }
        let path = public_path(path);
        let mut e = Fault::new(404, format!("No endpoint {m} {path}."));
        e.trace = format!(
            "org.springframework.web.servlet.NoHandlerFoundException: {}",
            e.message
        );
        return Err(e);
    };
    let method = if m == "HEAD" { "GET" } else { m };
    if method != "OPTIONS" && !allowed.split(", ").any(|s| s == method) {
        let mut e = Fault::new(405, format!("Method '{m}' is not supported."));
        e.trace = format!(
            "org.springframework.web.HttpRequestMethodNotSupportedException: Request method '{m}' is not supported"
        );
        let mut r = e.reply(path, query(q, "trace").as_deref() == Some("true"));
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(allowed));
        return Ok(r);
    }
    let auth = req.headers().get(header::AUTHORIZATION);
    let socket = path == "/v4/websocket";
    // A plugin route stays protected even if the operator places their metrics there.
    let open = path == "/error"
        || path == cfg.prometheus_endpoint
            && parts.first() != Some(&"youtube")
            && lava.is_none()
            && known.is_none();
    if auth.is_some_and(|h| app.authorized(h.as_bytes())) {
        seat.trust();
    } else if socket || !open {
        if socket {
            tracing::error!(target: ws::HANDSHAKE,"Authentication failed from /{remote}");
        } else {
            tracing::warn!(target: "lavalink.server.config.RequestAuthorizationFilter","{}", auth_log(auth.is_none(), remote.ip(), m, crate::logging::path(path)));
        }
        return Ok(empty(if auth.is_none() || socket { 401 } else { 403 }));
    }
    if method == "OPTIONS" {
        let mut r = empty(200);
        let list = format!(
            "{},OPTIONS",
            allowed.replace(' ', "").replace("GET", "GET,HEAD")
        );
        r.headers_mut()
            .insert(header::ALLOW, list.parse().map_err(|_| Fault::bad())?);
        return Ok(r);
    }
    if let Some(metrics) = metrics {
        return Ok(reply(
            200,
            crate::metrics::CONTENT_TYPE,
            metrics.render(&app.stats, q).into(),
        ));
    }
    if socket {
        return Ok(ws::upgrade(app.clone(), req, seat, remote).await);
    }
    if known.is_some() {
        let payload = if method == "PUT" {
            Some(body(req, log).await?)
        } else {
            None
        };
        // Do not reserve space for the provider futures on ordinary routes.
        return Box::pin(crate::known::route(
            app,
            method,
            &parts,
            q,
            payload.as_ref().map(|p| &p.0),
        ))
        .await;
    }
    if let Some(plugin) = lava {
        let payload = body(req, log).await?;
        plugin.patch(&payload.0).map_err(|message| {
            let class = match message {
                sources::lavasrc::INVALID => return Fault::bad(),
                "Deezer arl must be set" | sources::lavasrc::MISSING_SEARCH_LIMIT => {
                    "NullPointerException"
                }
                "Failed to update token" => "RuntimeException",
                _ => "IllegalArgumentException",
            };
            Fault::unexpected(format!("java.lang.{class}: {message}"))
        })?;
        return Ok(empty(200));
    }
    if let ["youtube", tail @ ..] = parts.as_slice()
        && let Some(yt) = &app.audio.youtube
    {
        return timeout(Duration::from_secs(30), youtube(yt, tail, q, req, log))
            .await
            .map_err(|_| Fault::new(504, "Gateway Timeout"))?;
    }
    let json = match (method, parts.as_slice()) {
        (_, ["version"]) => {
            return Ok(reply(
                200,
                "text/plain;charset=ISO-8859-1",
                Bytes::from_static(stats::VERSION.as_bytes()),
            ));
        }
        (_, ["error"]) => {
            return Ok(json_reply(
                500,
                json!({"timestamp":stats::now(),"status":999,"error":"None","message":"No message available"}),
            ));
        }
        (_, [""] | ["v3", "websocket"]) => {
            tracing::warn!(target:"lavalink.server.config.WebsocketConfig", "Old WebSocket route, use /v4/websocket");
            return Ok(empty(200));
        }
        (_, ["v4", "info"]) => return Ok(reply(200, JSON, app.info.clone())),
        (_, ["v4", "stats"]) => app.stats.get(false),
        (_, ["v4", "loadtracks"]) => {
            let Some(identifier) = query(q, "identifier") else {
                let mut e = Fault::new(400, "Required parameter 'identifier' is not present.");
                e.trace = concat!(
                    "org.springframework.web.bind.MissingServletRequestParameterException: ",
                    "Required request parameter 'identifier' for method parameter type String is not present"
                ).into();
                return Err(e);
            };
            if let Some(size) = query(q, "pageSize") {
                Box::pin(app.audio.page(
                    &identifier,
                    &size,
                    query(q, "page").as_deref(),
                    app.metrics.as_ref(),
                ))
                .await?
            } else {
                let item = app.audio.sources.load(&identifier).await;
                let data = crate::audio::Audio::loaded(&item, app.metrics.as_ref());
                Box::pin(app.host_load(&identifier, &item))
                    .await?
                    .unwrap_or(data)
            }
        }
        (_, ["v4", "decodetrack"]) => {
            let encoded = query(q, "encodedTrack")
                .or_else(|| query(q, "track"))
                .ok_or_else(|| Fault::new(400, "No track to decode provided"))?;
            track(app, &encoded).await?
        }
        (_, ["v4", "decodetracks"]) => {
            let (data, _large) = body(req, log).await?;
            let arr = data.as_array().ok_or_else(Fault::bad)?;
            if arr.is_empty() {
                return Err(Fault::new(400, "No tracks to decode provided"));
            }
            if !arr.iter().all(Value::is_string) {
                return Err(Fault::bad());
            }
            // Written one by one: a JSON tree per track would take twenty times their size.
            let mut out = String::from("[");
            for (i, x) in arr.iter().enumerate() {
                // 16 MiB of tracks take two seconds: let the sound and the API through.
                if i % 256 == 255 {
                    sleep(Duration::from_millis(1)).await;
                }
                if out.len() > 1 {
                    out.push(',');
                }
                let entry = track(app, x.as_str().ok_or_else(Fault::bad)?).await?;
                let _ = write!(out, "{}", entry);
                if app.host.is_some() && out.len() > MAX_BODY * 4 {
                    return Err(Fault::new(413, "Payload Too Large"));
                }
            }
            out.push(']');
            return Ok(reply(200, JSON, out.into()));
        }
        (_, ["v4", "routeplanner", "status"]) => {
            let Some(plan) = &app.audio.planner else {
                return Ok(empty(204));
            };
            plan.status().map_err(|e| Fault::new(500, e))?
        }
        (_, ["v4", "routeplanner", "free", kind]) => {
            let address = if *kind == "address" {
                Some(
                    body(req, log).await?.0["address"]
                        .as_str()
                        .ok_or_else(Fault::bad)?
                        .to_owned(),
                )
            } else {
                None
            };
            let plan = app
                .audio
                .planner
                .as_ref()
                .ok_or_else(|| Fault::new(500, "Can't access disabled route planner"))?;
            if let Some(address) = address {
                plan.free(&address).map_err(|e| Fault::new(400, e))?
            } else {
                plan.free_all()
            }
            return Ok(empty(204));
        }
        ("PATCH", ["v4", "sessions", id]) => {
            let (b, _large) = body(req, log).await?;
            if !b.is_object() {
                return Err(Fault::bad());
            }
            let resuming = b.get("resuming").map(player::boolean).transpose()?;
            let seconds = b.get("timeout").map(player::integer).transpose()?;
            app.sessions.active(id, |s| {
                if let Some(v) = resuming {
                    s.resuming = v
                }
                if let Some(v) = seconds {
                    if v <= 0 {
                        return Err(Fault::new(400, "Timeout must be greater than 0"));
                    }
                    s.timeout = v as u64;
                }
                Ok(json!({"resuming":s.resuming,"timeout":s.timeout}))
            })?
        }
        (_, ["v4", "sessions", id, "players"]) => {
            let players = app
                .sessions
                .active(id, |s| Ok(s.players.values().cloned().collect::<Vec<_>>()))?;
            Value::Array(
                players
                    .iter()
                    .map(|p| p.data(false))
                    .collect::<Result<_>>()?,
            )
        }
        (_, ["v4", "sessions", id, "players", guild]) => {
            let guild = guild.parse::<i64>().map_err(|_| Fault::bad())?;
            match method {
                "PATCH" => {
                    let (b, large) = body(req, log).await?;
                    let no_replace = match query(q, "noReplace")
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "true" | "1" | "yes" | "on" => true,
                        "" | "false" | "0" | "no" | "off" => false,
                        _ => return Err(Fault::bad()),
                    };
                    let app = app.clone();
                    let id = id.to_string();
                    // Once the body is received, an HTTP disconnect must not abandon
                    // the PATCH. Only the destruction of the player cancels its execution.
                    tokio::spawn(async move {
                        let _held = (seat, large);
                        ws::Sessions::patch(&app, &id, guild, Patch::parse(&b)?, no_replace).await
                    })
                    .await
                    .map_err(|_| Fault::new(500, "Internal Server Error"))??
                }
                "DELETE" => {
                    use std::sync::atomic::Ordering;
                    let (player, deletion) = app.sessions.active(id, |s| {
                        let player = s.players.remove(&guild);
                        if let Some(settings) = s.plugins.as_mut() {
                            settings.remove(&guild);
                        }
                        if let Some(p) = &player {
                            app.stats.players.fetch_sub(1, Ordering::Relaxed);
                            if p.playing.load(Ordering::Relaxed) {
                                app.stats.playing.fetch_sub(1, Ordering::Relaxed);
                            }
                        }
                        Ok((player, s.host.as_ref().and_then(|host| host.destroy(guild))))
                    })?;
                    if let Some(p) = player {
                        tokio::spawn(p.close())
                            .await
                            .map_err(|_| Fault::new(500, "Internal Server Error"))?;
                    }
                    if let Some(deletion) = deletion {
                        let _ = deletion.await;
                    }
                    return Ok(empty(204));
                }
                _ => app
                    .sessions
                    .active(id, |s| {
                        s.players
                            .get(&guild)
                            .cloned()
                            .ok_or_else(|| Fault::new(404, "Player not found"))
                    })?
                    .data(query(q, "diagnostic").as_deref() == Some("true"))?,
            }
        }
        _ => return Err(Fault::bad()),
    };
    Ok(json_reply(200, json))
}

async fn youtube(
    yt: &YouTube,
    path: &[&str],
    q: &str,
    req: Request<Incoming>,
    log: &mut RequestLog<'_>,
) -> Result<Reply> {
    let account = if matches!(path, ["vr"] | ["oauth", "vr", _]) {
        Account::Vr
    } else {
        Account::Tv
    };
    match path {
        [] | ["vr"] if req.method() == "POST" => {
            yt.post_config(account, &body(req, log).await?.0).await?;
            Ok(empty(204))
        }
        [] | ["vr"] => Ok(json_reply(200, yt.get_config(account).await?)),
        ["oauth", token] | ["oauth", "vr", token] => {
            let token = percent_encoding::percent_decode_str(token)
                .decode_utf8()
                .map_err(|_| Fault::bad())?;
            let result = yt.exchange_token(account, &token).await?;
            let mime = if req
                .headers()
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with(JSON))
            {
                JSON
            } else {
                "text/plain;charset=ISO-8859-1"
            };
            Ok(reply(200, mime, result.to_string().into()))
        }
        ["stream", id] => {
            let itag = query(q, "itag")
                .filter(|s| !s.is_empty())
                .map(|s| s.trim().parse())
                .transpose()
                .map_err(|_| Fault::bad())?;
            let client = query(q, "withClient");
            let stream = yt.stream(id, itag, client.as_deref()).await?;
            let mut response = empty(200);
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(stream.content_type()).map_err(|_| Fault::bad())?,
            );
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, stream.content_length().into());
            // Hyper drives the reads. Dropping the body also releases the upstream connection.
            let frames = futures_util::stream::try_unfold(stream, |mut stream| async move {
                let mut buf = vec![0; 32 * 1024];
                let n = timeout(BODY_TIMEOUT, stream.read(&mut buf))
                    .await
                    .map_err(|_| std::io::ErrorKind::TimedOut)?
                    .map_err(std::io::Error::other)?;
                buf.truncate(n);
                Ok::<_, std::io::Error>((n != 0).then(|| (Frame::data(Bytes::from(buf)), stream)))
            });
            *response.body_mut() = Either::Right(StreamBody::new(frames).boxed_unsync());
            Ok(response)
        }
        _ => Err(Fault::bad()),
    }
}

#[test]
fn auth_messages() {
    let ip = "127.0.0.1".parse().unwrap();
    assert_eq!(
        auth_log(true, ip, "GET", "/version"),
        "Authorization missing for 127.0.0.1 on GET /version"
    );
    assert_eq!(
        auth_log(false, ip, "GET", "/version"),
        "Authorization failed for 127.0.0.1 on GET /version"
    );
}

#[cfg(test)]
async fn exchange(app: &Arc<App>, request: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut client, server) = tokio::io::duplex(1 << 17);
    let app = app.clone();
    let service = hyper::service::service_fn(move |req| {
        handle(app.clone(), ([127, 0, 0, 1], 1).into(), Arc::default(), req)
    });
    tokio::spawn(
        hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(server), service),
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let mut out = String::new();
    client.read_to_string(&mut out).await.unwrap();
    out[9..12].to_owned()
}
#[cfg(test)]
async fn fixture() -> Arc<App> {
    let config = crate::Config::parse("lavalink.server.password: fixture", &Default::default());
    Arc::new(App::new(config.unwrap()).await.unwrap())
}

#[tokio::test(start_paused = true)]
async fn strangers_are_slowed_down() {
    let app = fixture().await;
    for (path, password, status, pause) in [
        ("/version", "", "401", 100),
        ("/version", "a", "403", 100),
        ("/a", "", "404", 100),
        ("/error", "", "500", 100),
        ("/version", "fixture", "200", 0),
    ] {
        let start = tokio::time::Instant::now();
        let auth = if password.is_empty() {
            "x"
        } else {
            "authorization"
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nhost: a\r\n{auth}: {password}\r\nconnection: close\r\n\r\n"
        );
        assert_eq!(exchange(&app, &request).await, status);
        assert_eq!(start.elapsed().as_millis() / 10 * 10, pause);
    }
}

#[tokio::test(start_paused = true)]
async fn lavasrc_requires_plugin_and_password() {
    let request = |auth: &str, size: usize| {
        format!(
            "PATCH {LAVASRC_CONFIG} HTTP/1.1\r\nhost: a\r\n{auth}content-type: application/json\r\n\
         connection: close\r\ncontent-length: {size}\r\n\r\n{{}}"
        )
    };
    let valid = "authorization: fixture\r\n";
    assert_eq!(exchange(&fixture().await, &request(valid, 2)).await, "404");
    let config = crate::Config::parse(
        &format!(
            "lavalink.server.password: fixture\n\
            lavalink.plugins: [{{dependency: 'com.github.topi314.lavasrc:lavasrc-plugin:4.8.3'}}]\n\
            metrics.prometheus.enabled: true\nmetrics.prometheus.endpoint: {LAVASRC_CONFIG}"
        ),
        &Default::default(),
    )
    .unwrap();
    let app = Arc::new(App::new(config).await.unwrap());
    assert_eq!(exchange(&app, &request("", 2)).await, "401");
    assert_eq!(exchange(&app, &request(valid, 2)).await, "200");
    assert_eq!(exchange(&app, &request(valid, MAX_BODY + 1)).await, "413");
}

#[tokio::test(start_paused = true)]
async fn large_bodies_wait_their_turn() {
    let app = fixture().await;
    let status = async |head: &str| {
        let head = format!(
            "POST /v4/decodetracks HTTP/1.1\r\nhost: a\r\nauthorization: fixture\r\n\
             content-type: application/json\r\nconnection: close\r\n{head}"
        );
        exchange(&app, &head).await
    };
    let small = "content-length: 2\r\n\r\n[]";
    let large = format!("content-length: 65537\r\n\r\n[{}]", " ".repeat(65535));
    let chunked = |body: &str| {
        let size = body.len();
        format!("transfer-encoding: chunked\r\n\r\n{size:x}\r\n{body}\r\n0\r\n\r\n")
    };
    let unknown = chunked(&format!("[{}]", " ".repeat(65535)));
    assert_eq!(status(&large).await, "400");
    assert_eq!(status(&unknown).await, "400");
    let busy = LARGE_BODY.acquire().await.unwrap();
    assert_eq!(status(small).await, "400", "a small body does not wait");
    assert_eq!(status(&chunked("[]")).await, "400");
    assert_eq!(status(&large).await, "408");
    assert_eq!(status(&unknown).await, "408");
    drop(busy);
    assert_eq!(status(&large).await, "400");
}
