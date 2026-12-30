use crate::{
    App,
    api::{self, Fault, Reply},
    player::{Patch, Player},
    seats::Seat,
};
use futures_util::{SinkExt, StreamExt};
use hyper::{
    Request,
    body::Incoming,
    header::{self, HeaderValue},
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::{Notify, oneshot, watch},
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message, Utf8Bytes,
        handshake::derive_accept_key,
        protocol::{CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode},
    },
};

pub(crate) const HANDSHAKE: &str = "lavalink.server.io.HandshakeInterceptorImpl";
const QUEUE_MESSAGES: usize = 10_000;
const QUEUE_BYTES: usize = 16 * 1024 * 1024;
const INPUT_BYTES: usize = 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const STATS_PERIOD: Duration = Duration::from_secs(60);
type Shared = Arc<Mutex<Session>>;
type Shard = Mutex<HashMap<String, Shared>>;

#[derive(Default)]
struct Queue {
    messages: VecDeque<(Utf8Bytes, bool)>,
    bytes: usize,
}
impl Queue {
    fn push(&mut self, text: String, update: bool) -> bool {
        if self.bytes.saturating_add(text.len()) > QUEUE_BYTES
            || self.messages.len() >= QUEUE_MESSAGES
        {
            return false;
        }
        self.bytes += text.len();
        self.messages.push_back((text.into(), update));
        true
    }
}

#[derive(Default)]
struct Link {
    wake: Notify,
    stop: Notify,
}

struct Probe {
    nonce: [u8; 8],
    sent: bool,
    pong: Option<oneshot::Sender<()>>,
}

// A canceled HTTP request must also give the queue back to the old client.
struct Probing<'a>(&'a Shared);
impl Drop for Probing<'_> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.0.lock() {
            s.probe = None;
            s.link.wake.notify_one();
        }
    }
}

pub struct Session {
    pub host: Option<Arc<crate::host::Session>>,
    host_close: Option<Box<CloseFrame>>,
    pub resuming: bool,
    pub timeout: u64,
    pub players: BTreeMap<i64, Arc<Player>>,
    pub plugins: Option<Box<crate::known::Settings>>,
    pub active: bool,
    user: i64,
    expires: Option<Instant>,
    pending: Queue,
    link: Arc<Link>,
    probe: Option<Box<Probe>>,
    overflow: bool,
    next_stats: Instant,
}
impl Session {
    fn new(user: i64) -> Self {
        Self {
            host: None,
            host_close: None,
            user,
            resuming: false,
            timeout: 60,
            players: BTreeMap::new(),
            plugins: None,
            active: false,
            expires: None,
            pending: Queue::default(),
            link: Arc::default(),
            probe: None,
            overflow: false,
            next_stats: Instant::now() + STATS_PERIOD,
        }
    }
    pub fn host_close(&mut self, frame: CloseFrame) {
        if self.active {
            self.host_close = Some(Box::new(frame));
            self.link.wake.notify_one();
        }
    }
    pub fn enqueue(&mut self, text: String, update: bool) {
        if self.overflow || (!self.active && update) {
            return;
        }
        self.overflow = !self.pending.push(text, update);
        if self.active || self.overflow {
            self.link.wake.notify_one();
        }
    }
    fn playing(&self) -> usize {
        self.players
            .values()
            .filter(|p| p.playing.load(Ordering::Relaxed))
            .count()
    }

    fn detach(&mut self, app: &App) {
        if self.active {
            app.stats
                .players
                .fetch_sub(self.players.len(), Ordering::Relaxed);
            app.stats
                .playing
                .fetch_sub(self.playing(), Ordering::Relaxed);
        }
        self.active = false;
        let Queue { messages, bytes } = &mut self.pending;
        messages.retain(|(text, update)| {
            if *update {
                *bytes -= text.len();
            }
            !*update
        });
    }

    fn replace_link(&mut self) {
        self.expires = None;
        self.link.stop.notify_one();
        self.link.wake.notify_one();
        self.link = Arc::default();
    }

    fn reserve_paused(&mut self) -> Option<()> {
        if self.overflow || self.expires? <= Instant::now() {
            return None;
        }
        self.replace_link();
        Some(())
    }
}
fn stats(app: &App, entry: &Shared) -> String {
    let mut value = app.stats.get(true);
    if let Ok(s) = entry.lock() {
        value["frameStats"] = crate::stats::frame_stats(
            s.players
                .values()
                .filter(|p| p.playing.load(Ordering::Relaxed))
                .map(|p| p.frames.as_ref()),
            crate::stats::now(),
        );
    }
    value.to_string()
}

#[derive(Default)]
pub struct Sessions([Shard; 32]);
impl Sessions {
    fn shard(&self, id: &str) -> &Shard {
        &self.0[id.as_bytes().first().copied().unwrap_or_default() as usize % self.0.len()]
    }
    fn lookup(&self, id: &str) -> Option<Shared> {
        self.shard(id).lock().ok()?.get(id).cloned()
    }
    pub fn active<T>(
        &self,
        id: &str,
        f: impl FnOnce(&mut Session) -> api::Result<T>,
    ) -> api::Result<T> {
        let missing = || Fault::new(404, "Session not found");
        let session = self.lookup(id).ok_or_else(missing)?;
        let mut s = session.lock().map_err(|_| missing())?;
        if !s.active || s.overflow {
            return Err(missing());
        }
        f(&mut s)
    }
    pub async fn patch(
        app: &Arc<App>,
        id: &str,
        guild: i64,
        patch: Patch<'_>,
        no_replace: bool,
    ) -> api::Result<Value> {
        let session = app
            .sessions
            .lookup(id)
            .ok_or_else(|| Fault::new(404, "Session not found"))?;
        let (user, existing) = app
            .sessions
            .active(id, |s| Ok((s.user, s.players.get(&guild).cloned())))?;
        patch.validate(&app.config)?;
        let player = match existing {
            Some(p) => p,
            None => {
                let new = Player::new(app, &session, user, guild)?;
                app.sessions.active(id, |s| {
                    Ok(s.players
                        .entry(guild)
                        .or_insert_with(|| {
                            app.stats.players.fetch_add(1, Ordering::Relaxed);
                            new
                        })
                        .clone())
                })?
            }
        };
        patch.apply(&player, no_replace).await
    }
    fn fresh(&self, user: i64) -> Option<(String, Shared)> {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
        for _ in 0..8 {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).ok()?;
            let id: String = bytes
                .into_iter()
                .filter(|b| *b < 252)
                .take(16)
                .map(|b| CHARS[b as usize % 36] as char)
                .collect();
            if id.len() != 16 {
                continue;
            }
            let mut shard = self.shard(&id).lock().ok()?;
            if !shard.contains_key(&id) {
                let session = Arc::new(Mutex::new(Session::new(user)));
                shard.insert(id.clone(), session.clone());
                return Some((id, session));
            }
        }
        None
    }
    async fn reserve(app: &App, id: &str, user: i64) -> Option<(String, Shared)> {
        let entry = app.sessions.lookup(id)?;
        let pong = {
            let mut s = entry.lock().ok()?;
            if s.probe.is_some() || s.overflow {
                return None;
            }
            if !s.active {
                s.reserve_paused()?;
                return Some((id.to_owned(), entry.clone()));
            }
            if !s.resuming || s.user != user {
                return None;
            }
            let mut nonce = [0; 8];
            getrandom::fill(&mut nonce).ok()?;
            let (tx, rx) = oneshot::channel();
            s.probe = Some(Box::new(Probe {
                nonce,
                sent: false,
                pong: Some(tx),
            }));
            s.link.wake.notify_one();
            rx
        };
        let _probing = Probing(&entry);
        let _ = timeout(Duration::from_secs(2), pong).await;
        let mut s = entry.lock().ok()?;
        if s.probe.as_ref()?.pong.is_none() || !s.resuming || s.overflow || *app.shutdown.borrow() {
            return None;
        }
        // If the connection closed during the ping, its deadline remains imperative.
        if s.active {
            s.detach(app);
            s.replace_link();
        } else {
            s.reserve_paused()?;
        }
        Some((id.to_owned(), entry.clone()))
    }
    async fn remove(&self, id: &str) {
        let Some(entry) = self
            .shard(id)
            .lock()
            .ok()
            .and_then(|mut map| map.remove(id))
        else {
            return;
        };
        let players = entry
            .lock()
            .map(|mut s| std::mem::take(&mut s.players))
            .unwrap_or_default();
        futures_util::future::join_all(players.into_values().map(Player::close)).await;
    }
}

/// An already connected session, without its WebSocket. Give it back to `close` after use.
#[cfg(fuzzing)]
pub mod fuzz {
    use super::Sessions;
    pub fn open(sessions: &Sessions) -> String {
        let (id, session) = sessions.fresh(1).expect("session");
        session.lock().expect("session").active = true;
        id
    }
    pub async fn close(sessions: &Sessions, id: &str) {
        sessions.remove(id).await
    }
}

pub async fn upgrade(
    app: Arc<App>,
    mut req: Request<Incoming>,
    seat: Arc<Seat>,
    remote: std::net::SocketAddr,
) -> Reply {
    let h = req.headers();
    let get = |name: &str| {
        h.get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    let user = get("user-id");
    let number = user.parse::<i64>();
    if user.is_empty() || number == Ok(0) {
        tracing::error!(target:HANDSHAKE,"Missing User-Id header from /{remote}");
        return api::empty(400);
    }
    tracing::info!(target:HANDSHAKE,"Incoming connection from /{remote}");
    let mut response = api::empty(101);
    let origin = get("origin");
    let forbidden = !origin.is_empty()
        && !["http://", "https://"].iter().any(|prefix| {
            origin
                .strip_prefix(prefix)
                .is_some_and(|s| s.eq_ignore_ascii_case(get("host")))
        });
    let key = get("sec-websocket-key");
    let valid = req.method() == "GET"
        && get("upgrade").eq_ignore_ascii_case("websocket")
        && get("connection")
            .split(',')
            .any(|v| v.trim().eq_ignore_ascii_case("upgrade"))
        && get("sec-websocket-version") == "13"
        && !key.is_empty();
    if forbidden || !valid {
        let mut r = api::empty(if forbidden { 403 } else { 400 });
        r.headers_mut()
            .insert("session-resumed", HeaderValue::from_static("false"));
        return r;
    }
    let Ok(accept) = HeaderValue::from_str(&derive_accept_key(key.as_bytes())) else {
        return api::empty(400);
    };
    let reserved = match number {
        Ok(user) => Sessions::reserve(&app, get("session-id"), user).await,
        Err(_) => None,
    };
    let out = response.headers_mut();
    out.insert(
        "session-resumed",
        HeaderValue::from_static(if reserved.is_some() { "true" } else { "false" }),
    );
    out.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    out.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    out.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
    if !h.contains_key("client-name") {
        tracing::warn!(target: "lavalink.server.io.SocketServer","Library developers: Please specify a 'Client-Name' header.")
    }
    let client = app.host.as_ref().and_then(|_| {
        h.get("client-name")
            .filter(|c| c.to_str().is_ok_and(|s| !s.contains(&app.config.password)))
            .cloned()
    });
    let upgrade = hyper::upgrade::on(&mut req);
    // Keep the same subscription until the voices are closed. Otherwise the last
    // WebSocket can release main between the exit of connected and the cleanup.
    let mut shutdown = app.shutdown.subscribe();
    tokio::spawn(async move {
        let Ok(Ok(stream)) = timeout(WRITE_TIMEOUT, upgrade).await else {
            if let Some((id, _)) = reserved {
                app.sessions.remove(&id).await
            }
            return;
        };
        let config = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(0)
            .max_write_buffer_size(QUEUE_BYTES + 32)
            .max_frame_size(Some(INPUT_BYTES))
            .max_message_size(Some(INPUT_BYTES));
        let mut ws =
            WebSocketStream::from_raw_socket(TokioIo::new(stream), Role::Server, Some(config))
                .await;
        if number.is_err() {
            close(&mut ws, CloseCode::Error).await;
            return;
        }
        let resumed = reserved.is_some();
        let Some((id, entry)) = reserved.or_else(|| app.sessions.fresh(number.unwrap_or_default()))
        else {
            close(&mut ws, CloseCode::Error).await;
            return;
        };
        if !resumed
            && let Some(host) = &app.host
            && let Ok(mut s) = entry.lock()
        {
            s.host = Some(host.session(s.user, client, Arc::downgrade(&entry)));
        }
        let Ok(link) = entry.lock().map(|s| s.link.clone()) else {
            return;
        };
        tokio::select! {
            biased;
            _ = link.stop.notified() => return,
            _ = connected(&app, &id, &entry, &mut ws, resumed, &mut shutdown) => (),
        }
        drop(ws);
        drop(seat);
        disconnected(&app, &id, &entry, &link, shutdown).await;
    });
    response
}

async fn close<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    code: CloseCode,
) {
    let _ = timeout(
        WRITE_TIMEOUT,
        ws.close(Some(CloseFrame {
            code,
            reason: "".into(),
        })),
    )
    .await;
}

async fn write<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    message: impl Into<Message>,
) -> bool {
    matches!(
        timeout(WRITE_TIMEOUT, ws.send(message.into())).await,
        Ok(Ok(()))
    )
}

async fn send_head<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    entry: &Shared,
    link: &Arc<Link>,
    ws: &mut WebSocketStream<S>,
) -> bool {
    let frame = {
        let Ok(mut s) = entry.lock() else {
            return false;
        };
        if s.overflow || !Arc::ptr_eq(link, &s.link) {
            return false;
        }
        // During the ping the bot may already have disappeared. Keep the queue for the winner.
        if let Some(frame) = s.host_close.take() {
            Message::Close(Some(*frame))
        } else if let Some(p) = &mut s.probe {
            if p.sent {
                return true;
            }
            p.sent = true;
            Message::Ping(p.nonce.to_vec().into())
        } else if let Some((text, _)) = s.pending.messages.front() {
            Message::Text(text.clone())
        } else {
            return true;
        }
    };
    // A single writer. The head stays counted and replayable until the write ends.
    let ping = frame.is_ping();
    let closing = frame.is_close();
    if !write(ws, frame).await || closing {
        return false;
    }
    if ping {
        return true;
    }
    let Ok(mut s) = entry.lock() else {
        return false;
    };
    if !Arc::ptr_eq(link, &s.link) {
        return false;
    }
    if let Some((text, _)) = s.pending.messages.pop_front() {
        s.pending.bytes -= text.len();
    }
    if !s.pending.messages.is_empty() {
        s.link.wake.notify_one();
    }
    true
}

async fn connected<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    app: &App,
    id: &str,
    entry: &Shared,
    ws: &mut WebSocketStream<S>,
    resumed: bool,
    shutdown: &mut watch::Receiver<bool>,
) {
    let (link, batch, updates, mut tick) = {
        let Ok(mut s) = entry.lock() else { return };
        s.active = true;
        if resumed {
            s.plugins = None;
        }
        app.stats
            .players
            .fetch_add(s.players.len(), Ordering::Relaxed);
        app.stats.playing.fetch_add(s.playing(), Ordering::Relaxed);
        let batch = s.pending.messages.len();
        let updates: Vec<_> = s.players.values().cloned().collect();
        (s.link.clone(), batch, updates, s.next_stats)
    };
    if !write(
        ws,
        json!({"op":"ready","resumed":resumed,"sessionId":id}).to_string(),
    )
    .await
    {
        return;
    }
    if !resumed && !write(ws, stats(app, entry)).await {
        return;
    }
    for _ in 0..batch {
        if *shutdown.borrow() {
            close(ws, CloseCode::Away).await;
            return;
        }
        if !send_head(entry, &link, ws).await {
            return;
        }
    }
    for player in updates {
        if !write(ws, player.update()).await {
            return;
        }
    }
    loop {
        if *shutdown.borrow() {
            close(ws, CloseCode::Away).await;
            return;
        }
        tokio::select! {
            _ = shutdown.changed() => {
                close(ws, CloseCode::Away).await;
                return;
            }
            _ = sleep_until(tick) => {
                tick += STATS_PERIOD;
                let message = stats(app,entry);
                if let Ok(mut s) = entry.lock() {
                    if !Arc::ptr_eq(&link,&s.link) { return; }
                    s.next_stats = tick;
                    s.enqueue(message,false);
                }
            }
            _ = link.wake.notified() => {
                if !send_head(entry,&link,ws).await {
                    return;
                }
            }
            frame = ws.next() => match frame {
                Some(Ok(Message::Pong(data))) => {
                    if let Ok(mut s) = entry.lock()
                        && let Some(p) = s.probe.as_mut()
                        && p.sent && *data == p.nonce
                        && let Some(tx) = p.pong.take() {
                        let _ = tx.send(());
                    }
                }
                Some(Ok(Message::Ping(_))) => {
                    if !matches!(timeout(WRITE_TIMEOUT, ws.flush()).await, Ok(Ok(()))) {
                        return;
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    let _ = timeout(WRITE_TIMEOUT, ws.flush()).await;
                    return;
                }
                Some(Ok(Message::Text(_))) => tracing::warn!(target: "lavalink.server.io.SocketServer",
                    "Lavalink v4 does not support websocket messages. Please use the REST api."
                ),
                Some(Ok(_)) => (),
                _ => return,
            }
        }
    }
}

async fn disconnected(
    app: &App,
    id: &str,
    entry: &Shared,
    link: &Arc<Link>,
    mut shutdown: watch::Receiver<bool>,
) {
    let pause_permit = app.paused.try_acquire();
    let pause = {
        let Ok(mut s) = entry.lock() else { return };
        if !Arc::ptr_eq(link, &s.link) {
            return;
        }
        s.detach(app);
        if s.resuming && !s.overflow && !*shutdown.borrow() && pause_permit.is_ok() {
            let expires = Instant::now() + Duration::from_secs(s.timeout.min(i32::MAX as u64));
            s.expires = Some(expires);
            Some((expires, s.next_stats))
        } else {
            None
        }
    };
    if let Some((expires, mut tick)) = pause {
        loop {
            tokio::select! {
                _=shutdown.changed()=>(),
                _=sleep_until(expires)=>(),
                _=link.wake.notified()=>(),
                _=sleep_until(tick)=>(),
            }
            let message = (Instant::now() >= tick).then(|| stats(app, entry));
            let Ok(mut s) = entry.lock() else { return };
            if !Arc::ptr_eq(link, &s.link) {
                return;
            }
            if Instant::now() >= expires || *shutdown.borrow() || s.overflow {
                s.expires = None;
                break;
            }
            if let Some(msg) = message {
                tick += STATS_PERIOD;
                s.next_stats = tick;
                s.enqueue(msg, false);
            }
        }
    }
    app.sessions.remove(id).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_bounds_order_and_no_player_updates() {
        let mut s = Session::new(1);
        s.enqueue("ignored".into(), true);
        for i in 0..QUEUE_MESSAGES {
            s.enqueue(i.to_string(), false)
        }
        assert!(!s.overflow);
        assert_eq!(s.pending.messages[0].0.as_str(), "0");
        assert_eq!(s.pending.messages[9999].0.as_str(), "9999");
        s.enqueue("x".into(), false);
        assert!(s.overflow);
        let mut s = Session::new(1);
        s.enqueue("a".repeat(QUEUE_BYTES), false);
        assert!(!s.overflow);
        s.enqueue("x".into(), false);
        assert!(s.overflow);
        let mut live = Session::new(1);
        live.active = true;
        live.enqueue("a".repeat(QUEUE_BYTES), true);
        assert!(!live.overflow);
        live.enqueue("x".into(), true);
        assert!(live.overflow);
    }
    #[tokio::test]
    async fn optional_effects() {
        let config = crate::config::Config::parse(
            "lavalink.server: {password: fixture, transition: {duration: 600, curve: smooth}}",
            &Default::default(),
        )
        .unwrap();
        let app = Arc::new(App::new(config).await.unwrap());
        let (id, session) = app.sessions.fresh(42).unwrap();
        session.lock().unwrap().active = true;
        let patch = async |v: Value| {
            let p = Patch::parse(&v)?;
            Sessions::patch(&app, &id, 8, p, false).await
        };
        for invalid in [
            json!({"transition":{"duration":-1}}),
            json!({"transition":{"duration":15001}}),
            json!({"transition":{"duration":1.5}}),
            json!({"transition":{"duration":100,"curve":"fast"}}),
            json!({"transition":true}),
            json!({"pauseEffect":{"type":"fade","duration":0}}),
            json!({"pauseEffect":{"type":"tape","duration":2001}}),
            json!({"pauseEffect":{"type":"bad","duration":1}}),
            json!({"skipToNext":"true"}),
            json!({"skipToNext":true}),
            json!({"nextTrack":null,"skipToNext":true}),
        ] {
            let err = patch(invalid).await.err().unwrap();
            assert_eq!(err.status, 400);
        }
        let defaults = json!({"duration":600,"curve":"smooth"});
        let data = patch(json!({})).await.ok().unwrap();
        assert_eq!(data["transition"], defaults);
        assert!(data.get("pauseEffect").is_none() && data.get("skipToNext").is_none());
        let effect = json!({"type":"tape","duration":2000});
        let data = patch(json!({"transition":{"duration":15000},"pauseEffect":effect}))
            .await
            .ok()
            .unwrap();
        assert_eq!(
            data["transition"],
            json!({"duration":15000,"curve":"equalPower"})
        );
        let data = patch(json!({"transition":{"duration":0}}))
            .await
            .ok()
            .unwrap();
        assert_eq!(data["transition"]["duration"], 0);
        assert_eq!(data["pauseEffect"], effect);
        let data = patch(json!({"transition":null,"pauseEffect":null}))
            .await
            .ok()
            .unwrap();
        assert_eq!(data["transition"], defaults);
        assert!(data.get("pauseEffect").is_none());
    }

    #[tokio::test]
    async fn track_metrics_count_starts_once_and_respect_pause() {
        let config = crate::config::Config::parse(
            "lavalink.server.password: fixture\nmetrics.prometheus.enabled: true",
            &Default::default(),
        )
        .unwrap();
        let app = Arc::new(App::new(config).await.unwrap());
        let (id, session) = app.sessions.fresh(42).unwrap();
        session.lock().unwrap().active = true;
        let track = track::EncodedTrack {
            info: track::TrackInfo {
                identifier: "http://127.0.0.1/blocked".into(),
                title: "Test".into(),
                author: "".into(),
                length: 10,
                is_stream: false,
                uri: None,
                artwork_url: None,
                isrc: None,
            },
            source_name: "http".into(),
            source_data: track::EncodedTrack::probe_data("wav").unwrap(),
            position: 0,
        }
        .encode()
        .unwrap();
        let patch = async |v: Value| {
            let p = Patch::parse(&v).ok().unwrap();
            Sessions::patch(&app, &id, 8, p, false).await.ok().unwrap()
        };
        let playing = || app.stats.get(false)["playingPlayers"].as_u64().unwrap();
        let t = json!({"encoded":track});
        let p = patch(json!({"track":t,"paused":true,"nextTrack":t})).await;
        assert_eq!(p["nextTrack"]["encoded"], track);
        assert_eq!(playing(), 0);
        patch(json!({"paused":false})).await;
        assert_eq!(playing(), 1);
        let p = patch(json!({"track":{"encoded":null}})).await;
        assert!(p.get("nextTrack").is_none());
        assert_eq!(playing(), 0);
        let metrics = app.metrics.as_ref().unwrap().render(&app.stats, "");
        assert!(
            metrics.contains("lavalink_tracks_played_total{source=\"http\",guild_id=\"8\",} 1.0")
        );
        let link = session.lock().unwrap().link.clone();
        disconnected(&app, &id, &session, &link, app.shutdown.subscribe()).await;
        assert_eq!(app.stats.get(false)["players"], 0);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_reader_times_out() {
        let (writer, _reader) = tokio::io::duplex(16);
        let mut socket = WebSocketStream::from_raw_socket(writer, Role::Server, None).await;
        let start = Instant::now();
        assert!(!write(&mut socket, "a".repeat(4096)).await);
        assert_eq!(start.elapsed(), WRITE_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn outage_slow_write_replays_failed_head_once() {
        let config =
            crate::config::Config::parse("lavalink.server.password: fixture", &Default::default())
                .unwrap();
        let app = App::new(config).await.unwrap();
        let (id, entry) = app.sessions.fresh(42).unwrap();
        entry.lock().unwrap().resuming = true;
        let (writer, _blocked) = tokio::io::duplex(128);
        let mut ws = WebSocketStream::from_raw_socket(writer, Role::Server, None).await;
        let mut shutdown = app.shutdown.subscribe();
        tokio::join!(
            connected(&app, &id, &entry, &mut ws, true, &mut shutdown),
            async {
                let mut s = entry.lock().unwrap();
                assert!(s.active);
                for i in 0..1000 {
                    s.enqueue(
                        json!({"type":"TrackEndEvent","reason":"stopped","track":i}).to_string(),
                        false,
                    );
                    s.enqueue("stale".into(), true);
                }
            }
        );
        let link = entry.lock().unwrap().link.clone();
        tokio::join!(disconnected(&app, &id, &entry, &link, shutdown), async {
            tokio::task::yield_now().await;
            assert!(Sessions::reserve(&app, &id, 42).await.is_some());
        });
        let (writer, reader) = tokio::io::duplex(128);
        let mut ws = WebSocketStream::from_raw_socket(writer, Role::Server, None).await;
        let mut rx = WebSocketStream::from_raw_socket(reader, Role::Client, None).await;
        let mut shutdown = app.shutdown.subscribe();
        tokio::join!(
            connected(&app, &id, &entry, &mut ws, true, &mut shutdown),
            async {
                let mut received = async || {
                    let msg = timeout(Duration::from_secs(1), rx.next())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap();
                    serde_json::from_str::<Value>(msg.to_text().unwrap()).unwrap()
                };
                assert_eq!(received().await["op"], "ready");
                // The first send went through, the next one exceeds the 128 bytes with ready.
                for i in 1..1000 {
                    assert_eq!(received().await["track"], i);
                }
                app.shutdown.send(true).unwrap();
            }
        );
        let s = entry.lock().unwrap();
        assert!(s.pending.messages.is_empty());
        assert_eq!(s.pending.bytes, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn paused_session_removed_on_overflow() {
        let app = App::new(
            crate::config::Config::parse("lavalink.server.password: fixture", &Default::default())
                .unwrap(),
        )
        .await
        .unwrap();
        let (id, s) = app.sessions.fresh(1).unwrap();
        s.lock().unwrap().resuming = true;
        let start = Instant::now();
        let link = s.lock().unwrap().link.clone();
        tokio::join!(
            disconnected(&app, &id, &s, &link, app.shutdown.subscribe()),
            async {
                tokio::task::yield_now().await;
                let mut session = s.lock().unwrap();
                assert!(session.expires.is_some());
                for _ in 0..=QUEUE_MESSAGES {
                    session.enqueue("event".to_owned(), false)
                }
            }
        );
        assert!(start.elapsed() < Duration::from_secs(60));
        assert!(app.sessions.lookup(&id).is_none());
    }

    #[test]
    fn reservation_cancels_expiry_once() {
        let sessions = Sessions::default();
        let (id, s) = sessions.fresh(1).unwrap();
        let mut s = s.lock().unwrap();
        let previous = s.link.clone();
        s.expires = Some(Instant::now() + STATS_PERIOD);
        assert!(s.reserve_paused().is_some());
        assert!(!Arc::ptr_eq(&previous, &s.link));
        assert!(s.reserve_paused().is_none());
        assert!(sessions.lookup(&id).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn operations_one_probe_and_expiry() {
        let app = App::new(
            crate::config::Config::parse("lavalink.server.password: fixture", &Default::default())
                .unwrap(),
        )
        .await
        .unwrap();
        let (id, entry) = app.sessions.fresh(42).unwrap();
        entry.lock().unwrap().active = true;
        let start = Instant::now();
        assert!(Sessions::reserve(&app, &id, 42).await.is_none());
        entry.lock().unwrap().resuming = true;
        assert!(Sessions::reserve(&app, &id, 43).await.is_none());
        assert_eq!(start.elapsed(), Duration::ZERO);
        let link = entry.lock().unwrap().link.clone();
        let (winner, other) = tokio::join!(Sessions::reserve(&app, &id, 42), async {
            tokio::task::yield_now().await;
            entry.lock().unwrap().enqueue("kept".into(), false);
            entry.lock().unwrap().enqueue("stale".into(), true);
            Sessions::reserve(&app, &id, 42).await
        });
        assert!(winner.is_some() && other.is_none());
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        disconnected(&app, &id, &entry, &link, app.shutdown.subscribe()).await;
        {
            let mut s = entry.lock().unwrap();
            assert_eq!(s.pending.messages.len(), 1);
            assert_eq!(s.pending.messages[0].0.as_str(), "kept");
            s.active = true;
            s.timeout = 1;
        }
        let link = entry.lock().unwrap().link.clone();
        let (expired, ()) = tokio::join!(Sessions::reserve(&app, &id, 42), async {
            tokio::task::yield_now().await;
            disconnected(&app, &id, &entry, &link, app.shutdown.subscribe()).await;
        });
        assert!(expired.is_none() && app.sessions.lookup(&id).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn operations_live_session() {
        let app = App::new(
            crate::config::Config::parse("lavalink.server.password: fixture", &Default::default())
                .unwrap(),
        )
        .await
        .unwrap();
        let (id, entry) = app.sessions.fresh(42).unwrap();
        entry.lock().unwrap().resuming = true;
        let (a, b) = tokio::io::duplex(8192);
        let mut ws = WebSocketStream::from_raw_socket(a, Role::Server, None).await;
        let mut rx = WebSocketStream::from_raw_socket(b, Role::Client, None).await;
        let mut shutdown = app.shutdown.subscribe();
        tokio::join!(
            connected(&app, &id, &entry, &mut ws, true, &mut shutdown),
            async {
                assert!(rx.next().await.unwrap().unwrap().is_text());
                let start = Instant::now();
                let (reserved, ()) = tokio::join!(Sessions::reserve(&app, &id, 42), async {
                    assert!(rx.next().await.unwrap().unwrap().is_ping());
                    entry.lock().unwrap().enqueue("queued".into(), false);
                    rx.flush().await.unwrap();
                });
                assert!(reserved.is_none());
                assert!(start.elapsed() < Duration::from_secs(2));
                assert_eq!(
                    rx.next().await.unwrap().unwrap().to_text().unwrap(),
                    "queued"
                );
                app.shutdown.send(true).unwrap();
            }
        );
        assert!(entry.lock().unwrap().pending.messages.is_empty());
    }
}
