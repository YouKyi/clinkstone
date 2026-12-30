//! The host is set by the operator. Neither its redirects nor the bot's headers are authoritative.
use futures_util::{SinkExt, StreamExt};
use hyper::{
    HeaderMap, Method,
    body::Bytes,
    header::{self, HeaderValue},
};
use serde_json::{Value, json};
use sources::{Playback, Track, http};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{OwnedRwLockReadGuard, RwLock, mpsc, watch},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use track::{Severity, TrackError};

mod frames;
mod routes;
pub use frames::{Control, Settings};
pub use routes::Resolved;

const IO: Duration = Duration::from_secs(5);
const LOAD: Duration = Duration::from_secs(60);
const BRIDGE: &str = "clinkstone-bridge";
type Socket = WebSocketStream<TcpStream>;
type Owner = Weak<Mutex<crate::ws::Session>>;

pub struct Options {
    pub url: url::Url,
    pub auth: HeaderValue,
    pub deadline: Duration,
    pub all: bool,
    #[cfg(all(feature = "java", target_os = "linux"))]
    pub local: Option<crate::java::Local>,
}

fn failed() -> TrackError {
    TrackError::new(Severity::Suspicious, "Plugin host unavailable")
        .because(track::Reason::Unavailable)
}

pub struct Host {
    sources: Vec<String>,
    filters: Vec<String>,
    options: Arc<Options>,
    http: http::Client,
    bridge: watch::Sender<Option<Arc<frames::Bridge>>>,
}

#[cfg(all(feature = "java", target_os = "linux"))]
type Instance = Option<crate::java::Running>;
#[cfg(not(all(feature = "java", target_os = "linux")))]
type Instance = ();

impl Host {
    fn auth(&self) -> HeaderValue {
        #[cfg(all(feature = "java", target_os = "linux"))]
        if let Some(local) = &self.options.local {
            return local.auth.borrow().clone();
        }
        self.options.auth.clone()
    }
    async fn establish(&self) -> Result<(Value, Socket, Instance), String> {
        #[cfg(all(feature = "java", target_os = "linux"))]
        let mut process = self
            .options
            .local
            .as_ref()
            .map(crate::java::Local::launch)
            .transpose()?;
        timeout(self.options.deadline, async {
            loop {
                #[cfg(all(feature = "java", target_os = "linux"))]
                if process.as_mut().is_some_and(crate::java::Running::exited) {
                    return Err("Java stopped before the bridge connected. For diagnostics, enable pluginHost.logs with a trusted JAR".into());
                }
                match self.connect().await {
                    Ok((info, socket)) => {
                        #[cfg(not(all(feature = "java", target_os = "linux")))]
                        return Ok((info, socket, ()));
                        #[cfg(all(feature = "java", target_os = "linux"))]
                        return Ok((info, socket, process));
                    }
                    Err("unavailable") => sleep(Duration::from_millis(250)).await,
                    Err(reason) => return Err(format!("Plugin host: {reason}")),
                }
            }
        })
        .await
        .map_err(|_| "Plugin host unavailable at startup (timed out)")?
    }

    pub fn all(&self) -> bool {
        self.options.all
    }

    pub async fn start(options: Arc<Options>, info: &mut Value) -> Result<Arc<Self>, String> {
        let http = crate::operator_client(&options.url)?;
        let mut this = Self {
            http,
            options,
            bridge: watch::channel(None).0,
            sources: Vec::new(),
            filters: Vec::new(),
        };
        let (data, socket, process) = this.establish().await?;
        for key in ["sourceManagers", "filters", "plugins"] {
            let array = info[key].as_array_mut().ok_or("Invalid info")?;
            for item in data[key]
                .as_array()
                .filter(|a| a.len() <= 1024)
                .ok_or("Plugin host: invalid list")?
            {
                let name = if key == "plugins" {
                    &item["name"]
                } else {
                    item
                };
                let name = name
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 256)
                    .ok_or("Plugin host: invalid name")?;
                if key == "sourceManagers" {
                    this.sources.push(name.to_owned())
                }
                if name == BRIDGE
                    || array
                        .iter()
                        .any(|v| v == item || key == "plugins" && v["name"] == name)
                {
                    continue;
                }
                if key == "filters" {
                    if crate::config::FILTERS.contains(&name) {
                        continue;
                    }
                    this.filters.push(name.to_owned());
                }
                if key == "plugins" && !item["version"].is_string() {
                    return Err("Plugin host: version missing".into());
                }
                array.push(item.clone());
            }
        }
        let this = Arc::new(this);
        if this.all() {
            tracing::warn!("pluginHost.allPlayers active for the sources available in Java");
        }
        let host = Arc::downgrade(&this);
        let mut current = (socket, process);
        tokio::spawn(async move {
            #[cfg(all(feature = "java", target_os = "linux"))]
            let mut delay = Duration::from_secs(1);
            loop {
                let Some(this) = host.upgrade() else { return };
                let (bridge, rx) = frames::Bridge::new();
                this.bridge.send_replace(Some(bridge));
                drop(this);
                #[cfg(all(feature = "java", target_os = "linux"))]
                let since = tokio::time::Instant::now();
                frames::run(current.0, rx).await;
                #[cfg(all(feature = "java", target_os = "linux"))]
                drop(current.1);
                #[cfg(all(feature = "java", target_os = "linux"))]
                if since.elapsed() >= Duration::from_secs(60) {
                    delay = Duration::from_secs(1);
                }
                let Some(this) = host.upgrade() else { return };
                this.bridge.send_replace(None);
                loop {
                    #[cfg(all(feature = "java", target_os = "linux"))]
                    if this.options.local.is_some() {
                        tracing::warn!(target: "lavalink.server.PluginHost", "Bridge lost, restarting Java in {} s", delay.as_secs());
                        sleep(delay).await;
                        delay = (delay * 2).min(Duration::from_secs(30));
                        match this.establish().await {
                            Ok((_, next, process)) => {
                                current = (next, process);
                                break;
                            }
                            Err(reason) => tracing::warn!(target: "lavalink.server.PluginHost",
                                "Cannot restart Java ({reason})"),
                        }
                        continue;
                    }
                    sleep(IO).await;
                    if let Ok((_, next)) = this.connect().await {
                        current.0 = next;
                        #[cfg(all(feature = "java", target_os = "linux"))]
                        {
                            current.1 = None;
                        }
                        break;
                    }
                }
            }
        });
        Ok(this)
    }

    async fn connect(&self) -> Result<(Value, Socket), &'static str> {
        let get = async |path: &str| {
            let (code, body) = self
                .request(Method::GET, path, Value::Null)
                .await
                .map_err(|_| "unavailable")?;
            match code {
                200 => Ok(body),
                401 | 403 => Err("password rejected"),
                _ => Err("unexpected response"),
            }
        };
        let version = get("/version").await?;
        if !version.starts_with(b"4.") || version.len() > 128 {
            return Err("incompatible Lavalink version");
        }
        let info: Value =
            serde_json::from_slice(&get("/v4/info").await?).map_err(|_| "invalid information")?;
        if !info["plugins"]
            .as_array()
            .is_some_and(|p| p.iter().any(|v| v["name"] == BRIDGE))
        {
            return Err("bridge missing");
        }
        let socket = self
            .socket("/bridge/v1/frames", None)
            .await
            .map_err(|_| "bridge unreachable")?;
        Ok((info, socket))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        mime: Option<HeaderValue>,
        body: Bytes,
        large: bool,
    ) -> Result<(u16, HeaderMap, Vec<u8>), TrackError> {
        let (deadline, limit) = if large {
            (LOAD, 16 << 20)
        } else {
            (IO, 2 << 20)
        };
        let mut bridge = self.bridge.subscribe();
        if large && bridge.borrow().is_none() {
            return Err(failed());
        }
        let mut req = http::Request::get(format!(
            "{}{path}",
            self.options.url.origin().ascii_serialization()
        ));
        req.cookies = false;
        let auth = self.auth();
        req.headers.insert(header::AUTHORIZATION, auth.clone());
        req.method = method;
        if let Some(mime) = mime {
            req.headers.insert(header::CONTENT_TYPE, mime);
        }
        req.body = body;
        let response = timeout(deadline, async {
            let mut response = self
                .http
                .direct_request(req, deadline)
                .await
                .map_err(|_| failed())?;
            let headers = std::mem::take(&mut response.headers);
            let status = response.status;
            let data = response
                .bytes_with_timeout(limit, deadline)
                .await
                .map_err(|_| failed())?;
            let key = auth.as_bytes();
            if data.windows(key.len()).any(|s| s == key) {
                return Err(failed());
            }
            Ok((status, headers, data))
        });
        tokio::select! {
            result = response => result.map_err(|_| failed())?,
            _ = bridge.changed() => Err(failed()),
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        data: Value,
    ) -> Result<(u16, Vec<u8>), TrackError> {
        let (mime, body) = if data.is_null() {
            (None, Bytes::new())
        } else {
            (
                Some(HeaderValue::from_static("application/json")),
                data.to_string().into(),
            )
        };
        let (status, _, data) = self.send(method, path, mime, body, false).await?;
        Ok((status, data))
    }

    async fn socket(
        &self,
        path: &str,
        user: Option<(i64, Option<&HeaderValue>)>,
    ) -> Result<Socket, TrackError> {
        let url = &self.options.url;
        let name = url.host_str().ok_or_else(failed)?.trim_matches(['[', ']']);
        let port = url.port_or_known_default().ok_or_else(failed)?;
        let mut req = format!(
            "ws://{}{path}",
            &url[url::Position::BeforeHost..url::Position::AfterPort]
        )
        .into_client_request()
        .map_err(|_| failed())?;
        let headers = req.headers_mut();
        headers.insert(header::AUTHORIZATION, self.auth());
        if let Some((id, client)) = user {
            headers.insert("user-id", id.into());
            if let Some(client) = client {
                headers.insert("client-name", client.clone());
            }
        }
        let limit = if user.is_none() {
            player::MAX_PACKET + 5
        } else {
            1 << 20
        };
        let cfg = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(0)
            .max_write_buffer_size(1 << 20)
            .max_frame_size(Some(limit))
            .max_message_size(Some(limit));
        timeout(IO, async {
            let tcp = TcpStream::connect((name, port))
                .await
                .map_err(|_| failed())?;
            let _ = tcp.set_nodelay(true);
            client_async_with_config(req, tcp, Some(cfg))
                .await
                .map(|p| p.0)
                .map_err(|_| failed())
        })
        .await
        .map_err(|_| failed())?
    }

    pub fn session(
        self: &Arc<Self>,
        user: i64,
        client: Option<HeaderValue>,
        owner: Owner,
    ) -> Arc<Session> {
        let (tx, rx) = watch::channel(None);
        let session = Arc::new(Session {
            host: self.clone(),
            ready: rx,
        });
        let host = self.clone();
        let mut bridges = self.bridge.subscribe();
        tokio::spawn(async move {
            loop {
                let current = bridges.borrow_and_update().clone();
                tokio::select! {
                    _=tx.closed()=>return,
                    _=bridges.changed()=>(),
                    _=async{
                        if let Some(bridge)=current{
                            let _=host.listen(user,client.as_ref(),&owner,&tx,bridge).await;
                            Remote::disconnect(&tx);
                        }
                        sleep(IO).await;
                    }=>()
                }
                Remote::disconnect(&tx);
            }
        });
        session
    }

    async fn listen(
        &self,
        user: i64,
        client: Option<&HeaderValue>,
        owner: &Owner,
        tx: &watch::Sender<Option<Arc<Remote>>>,
        bridge: Arc<frames::Bridge>,
    ) -> Result<(), TrackError> {
        let auth = self.auth();
        let mut socket = self.socket("/v4/websocket", Some((user, client))).await?;
        let connected = tokio::time::Instant::now();
        let mut remote: Option<Arc<Remote>> = None;
        loop {
            let delay = if remote.is_some() {
                Duration::from_secs(75)
            } else {
                IO.checked_sub(connected.elapsed()).ok_or_else(failed)?
            };
            let reset = async {
                if let Some(remote) = &remote {
                    remote.reset.notified().await
                } else {
                    std::future::pending::<()>().await
                }
            };
            let msg = tokio::select! {
                _=reset=>return Err(failed()),
                msg=timeout(delay,socket.next())=>msg.ok().flatten().and_then(Result::ok).ok_or_else(failed)?,
            };
            let Message::Text(text) = msg else {
                match msg {
                    Message::Close(frame) => {
                        if let Some(frame) = frame
                            && (3000..5000).contains(&u16::from(frame.code))
                            && !frame.reason.contains(auth.to_str().map_err(|_| failed())?)
                            && let Some(s) = owner.upgrade()
                            && let Ok(mut s) = s.lock()
                        {
                            s.host_close(frame);
                        }
                        return Err(failed());
                    }
                    Message::Ping(_) => timeout(IO, socket.flush())
                        .await
                        .map_err(|_| failed())?
                        .map_err(|_| failed())?,
                    Message::Pong(_) => (),
                    _ => return Err(failed()),
                }
                continue;
            };
            if text
                .as_bytes()
                .windows(auth.as_bytes().len())
                .any(|s| s == auth.as_bytes())
            {
                return Err(failed());
            }
            let data: Value = serde_json::from_str(&text).map_err(|_| failed())?;
            match data["op"].as_str() {
                Some("ready") if remote.is_none() => {
                    let id = data["sessionId"]
                        .as_str()
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 128
                                && s.bytes().all(|b| b.is_ascii_alphanumeric())
                        })
                        .ok_or_else(failed)?;
                    let live = Arc::new(Remote {
                        id: id.to_owned(),
                        bridge: bridge.clone(),
                        guilds: Mutex::default(),
                        events: Mutex::default(),
                        reset: Default::default(),
                    });
                    tx.send_replace(Some(live.clone()));
                    remote = Some(live);
                }
                // Lavalink 4.3.0 starts collecting the statistics before sending ready.
                Some("stats" | "ready") => (),
                _ if remote.is_none() => return Err(failed()),
                Some("playerUpdate") | Some("event")
                    if data["op"] == "playerUpdate"
                        || matches!(
                            data["type"].as_str(),
                            Some(
                                "TrackStartEvent"
                                    | "TrackEndEvent"
                                    | "TrackStuckEvent"
                                    | "TrackExceptionEvent"
                                    | "WebSocketClosedEvent"
                            )
                        ) =>
                {
                    let guild = data["guildId"]
                        .as_str()
                        .and_then(|s| s.parse::<i64>().ok())
                        .ok_or_else(failed)?;
                    let target = remote
                        .as_ref()
                        .and_then(|r| r.events.lock().ok()?.get(&guild).cloned());
                    if let Some(target) = target {
                        target.event(&data)
                    }
                }
                _ => {
                    if let Some(s) = owner.upgrade()
                        && let Ok(mut s) = s.lock()
                    {
                        s.enqueue(text.to_string(), false);
                    }
                }
            }
        }
    }
}

// A JAR route can create a player even without a PATCH from the bot. It can also
// act during a track. Only deletion requires exclusive access.
type PlayerLock = Arc<tokio::sync::Mutex<()>>;
type Guild = OwnedRwLockReadGuard<PlayerLock>;

struct Remote {
    id: String,
    bridge: Arc<frames::Bridge>,
    guilds: Mutex<HashMap<i64, Arc<RwLock<PlayerLock>>>>,
    events: Mutex<HashMap<i64, Arc<Control>>>,
    reset: tokio::sync::Notify,
}

impl Remote {
    async fn enter(&self, guild: i64) -> Result<Guild, TrackError> {
        let entry = {
            let mut map = self.guilds.lock().map_err(|_| failed())?;
            if map.len() >= 4096 && !map.contains_key(&guild) {
                return Err(failed());
            }
            map.entry(guild).or_default().clone()
        };
        timeout(IO, entry.read_owned()).await.map_err(|_| failed())
    }

    fn disconnect(tx: &watch::Sender<Option<Arc<Self>>>) {
        if let Some(remote) = tx.send_replace(None)
            && let Ok(mut map) = remote.events.lock()
        {
            let targets = std::mem::take(&mut *map);
            drop(map);
            for target in targets.into_values() {
                target.fail()
            }
        }
    }
}

pub struct Session {
    host: Arc<Host>,
    ready: watch::Receiver<Option<Arc<Remote>>>,
}

impl Session {
    pub fn destroy(&self, guild: i64) -> Option<tokio::task::JoinHandle<()>> {
        let remote = self.ready.borrow().clone()?;
        let entry = remote.guilds.lock().ok()?.get(&guild)?.clone();
        let host = self.host.clone();
        Some(tokio::spawn(async move {
            let Ok(guard) = timeout(LOAD + IO, entry.clone().write_owned()).await else {
                remote.reset.notify_one();
                return;
            };
            let path = format!("/v4/sessions/{}/players/{guild}", remote.id);
            if !matches!(
                host.request(Method::DELETE, &path, Value::Null).await,
                Ok((204 | 404, _))
            ) {
                remote.reset.notify_one();
            }
            // A reopening may already be waiting for the DELETE on this lock.
            if let Ok(mut map) = remote.guilds.lock() {
                drop(guard);
                if Arc::strong_count(&entry) == 2 {
                    map.remove(&guild);
                }
            }
        }))
    }

    async fn remote(&self) -> Result<Arc<Remote>, TrackError> {
        let mut ready = self.ready.clone();
        let value = timeout(IO, ready.wait_for(Option::is_some))
            .await
            .map_err(|_| failed())?
            .map_err(|_| failed())?;
        value.clone().ok_or_else(failed)
    }
}

#[tokio::test]
async fn stats_before_ready() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = format!(
        "lavalink.server.password: client\nlavalink.server.pluginHost.url: http://{addr}\nlavalink.server.pluginHost.password: java"
    );
    let options = crate::Config::parse(&config, &Default::default())
        .unwrap()
        .host
        .unwrap();
    let host = Host {
        http: crate::operator_client(&options.url).unwrap(),
        options,
        bridge: watch::channel(None).0,
        sources: vec![],
        filters: vec![],
    };
    let (tx, mut rx) = watch::channel(None);
    let owner = Weak::new();
    tokio::select! {
        _ = host.listen(1, None, &owner, &tx, frames::Bridge::new().0) => panic!("disconnected before ready"),
        _ = sleep(IO) => panic!("session unavailable"),
        _ = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket.send(Message::text(r#"{"op":"stats"}"#)).await.unwrap();
            socket.send(Message::text(r#"{"op":"ready","sessionId":"abc"}"#)).await.unwrap();
            let ready = rx.wait_for(Option::is_some).await.unwrap();
            assert_eq!(ready.as_ref().unwrap().id, "abc");
        } => (),
    }
}
