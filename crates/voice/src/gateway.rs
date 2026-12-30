use crate::{
    Error, Event, Result, Shared, VoiceState,
    cadence::{Audio, Notice},
    crypto::{self, Transport},
    dave::{Dave, Input, MAX_MEMBERS, Output},
    wire::{self, Discovered, Endpoint, IO, Socket},
};
use futures_util::{FutureExt, SinkExt, StreamExt};
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    panic::AssertUnwindSafe,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::tungstenite::{self, Message, protocol::CloseFrame};

const MAX_TEXT: usize = 32_768;
const MAX_MODES: usize = 64;
const MAX_STREAMS: usize = 16;
const MAX_KEYS: usize = 4096;
const MAX_BEAT: Duration = Duration::from_secs(60);
const IDLE: Duration = Duration::from_secs(125);
const MAX_RETRIES: u8 = 3;
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const MLS_QUEUE_TIMEOUT: Duration = Duration::from_secs(30);
const MLS_TIMEOUT: Duration = Duration::from_secs(4);
// Let the pacing run during grouped reconnections (work package 23a).
const MAX_MLS_JOBS: usize = 4;
static MLS_JOBS: Semaphore = Semaphore::const_new(MAX_MLS_JOBS);

struct Closed {
    code: i32,
    reason: String,
    remote: bool,
}
impl Closed {
    fn lost() -> Self {
        Self {
            code: 1006,
            reason: "Abnormal closure".into(),
            remote: false,
        }
    }
    fn received(data: &[u8]) -> Result<Self> {
        let (code, reason) = match data {
            [] => (-1, String::new()),
            [a, b, reason @ ..] => {
                let code = u16::from_be_bytes([*a, *b]);
                if !matches!(code,1000..=1003|1007..=1014|3000..=4999) {
                    return Err(Error::Protocol);
                }
                (
                    i32::from(code),
                    std::str::from_utf8(reason)
                        .map_err(|_| Error::Protocol)?
                        .to_owned(),
                )
            }
            _ => return Err(Error::Protocol),
        };
        Ok(Self {
            code,
            reason,
            remote: true,
        })
    }
    fn retry(&self, resume: &mut bool) -> bool {
        match self.code {
            4006 if *resume => {
                *resume = false;
                true
            }
            1001 | 1006 | 4000 | 4001 | 4002 | 4003 | 4005 | 4009 | 4012 | 4015 | 4016 | 4020
            | 4900 => true,
            _ => false,
        }
    }
}

struct Beat {
    period: Duration,
    next: Instant,
    last: Option<Instant>,
    pending: u8,
}
impl Default for Beat {
    fn default() -> Self {
        Self {
            period: Duration::ZERO,
            next: Instant::now() + IDLE,
            last: None,
            pending: 0,
        }
    }
}

pub(crate) struct Gateway {
    shared: Arc<Shared>,
    voice: VoiceState,
    endpoint: Endpoint,
    audio: Arc<Audio>,
    notices: mpsc::Receiver<Notice>,
    seq: i64,
    attempts: u8,
    resume: bool,
    ssrc: u32,
    selected: bool,
    keys: HashSet<[u8; 32]>,
    streams: HashMap<u64, Vec<u32>>,
    discovery: JoinSet<std::io::Result<Option<Discovered>>>,
    dave: Option<Dave>,
    beat: Beat,
}

impl Gateway {
    pub fn new(
        shared: Arc<Shared>,
        voice: VoiceState,
        endpoint: Endpoint,
        audio: Arc<Audio>,
        notices: mpsc::Receiver<Notice>,
    ) -> Self {
        let dave = Dave::new(
            shared.user,
            voice.channel_id,
            shared.settings.config.dave_logging,
        );
        Self {
            shared,
            voice,
            endpoint,
            audio,
            notices,
            seq: -1,
            attempts: 0,
            resume: false,
            ssrc: 0,
            selected: false,
            keys: HashSet::new(),
            streams: HashMap::new(),
            discovery: JoinSet::new(),
            dave: Some(dave),
            beat: Beat::default(),
        }
    }
    pub async fn run(mut self, first: Socket, mut stop: oneshot::Receiver<()>) {
        let mut ws = Some(first);
        let done = tokio::select! {
            biased;
            _=&mut stop=>None,
            result=AssertUnwindSafe(self.connections(&mut ws)).catch_unwind()=>Some(result),
        };
        match done {
            None => {
                if let Some(socket) = &mut ws {
                    close(socket, 1000, "").await;
                }
                self.shared.state().ping = -1;
                self.shared.closed(1000, String::new(), false);
            }
            Some(Ok(end)) => self.shared.closed(end.code, end.reason, end.remote),
            Some(Err(_)) => {
                self.audio
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop_transport();
                self.shared.closed(4000, "Internal error".to_owned(), false);
            }
        }
    }

    async fn connections(&mut self, ws: &mut Option<Socket>) -> Closed {
        let mut next_retry = Instant::now();
        loop {
            let end = if let Some(socket) = ws.as_mut() {
                self.shared.state().connected = true;
                match self.session(socket).await {
                    Ok(reason) => reason,
                    Err(Error::Connect) => Closed::lost(),
                    Err(Error::Busy) => {
                        self.audio
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .stop_transport();
                        return Closed::lost();
                    }
                    Err(_) => {
                        tracing::error!(
                            target: "lavalink.server.io.SocketContext",
                            "Koe encountered a voice gateway exception for guild {}",
                            self.shared.guild
                        );
                        close(socket, 4000, "Internal error").await;
                        socket.get_mut().discard_rejected().await;
                        Closed {
                            code: 4000,
                            reason: "Internal error".into(),
                            remote: false,
                        }
                    }
                }
            } else {
                Closed::lost()
            };
            self.shared.state().connected = false;
            *ws = None;
            if self.attempts >= MAX_RETRIES || !end.retry(&mut self.resume) {
                return end;
            }
            self.attempts += 1;
            // Op 4 and op 9 rearm the three attempts, without allowing a TLS
            // loop if the server accepts then immediately closes each resume.
            if Instant::now() < next_retry {
                sleep_until(next_retry).await;
            }
            next_retry = Instant::now() + RETRY_INTERVAL;
            let settings = &self.shared.settings;
            *ws = timeout(settings.config.deadline(), self.endpoint.open(settings))
                .await
                .ok()
                .and_then(Result::ok);
        }
    }

    async fn session(&mut self, ws: &mut Socket) -> Result<Closed> {
        if !self.resume {
            self.audio
                .state
                .lock()
                .map_err(|_| Error::Busy)?
                .stage("gateway");
        }
        tracing::debug!(
            target: "moe.kyokobot.koe.internal.gateway.AbstractMediaGatewayConnection",
            resume = self.resume,
            "Voice gateway connected"
        );
        self.beat = Beat::default();
        let mut data = json!({
            "server_id":self.shared.guild.to_string(),
            "video":true,
            "session_id":self.voice.session_id,
            "token":self.voice.token
        });
        let op = if self.resume {
            data["seq_ack"] = json!(self.seq);
            7
        } else {
            self.dave.as_mut().ok_or(Error::Busy)?.identify();
            data["user_id"] = json!(self.shared.user.to_string());
            data["channel_id"] = json!(self.voice.channel_id.to_string());
            data["max_dave_protocol_version"] = json!(1);
            0
        };
        send(ws, op, data).await?;
        loop {
            tokio::select! {
                incoming = ws.next() => {
                    if let Some(end) = self.receive(ws, incoming).await? {
                        return Ok(end);
                    }
                }
                _ = sleep_until(self.beat.next) => self.send_heartbeat(ws).await?,
                Some(notice) = self.notices.recv() => {
                    if self.audio.state.lock().map_err(|_| Error::Busy)?.failed {
                        return Err(Error::Busy);
                    }
                    match notice {
                        Notice::Speaking(ssrc) if ssrc == self.ssrc => self.speaking(ws, true).await?,
                        Notice::Speaking(_) => {}
                        Notice::Failed => return Err(Error::Busy),
                    }
                }
                Some(result) = self.discovery.join_next() => {
                    if let Some(found) = result.map_err(|_| Error::Busy)?.map_err(|_| Error::Protocol)? {
                        self.select(ws, found).await?;
                    } else {
                        discovery_failed();
                    }
                }
            }
        }
    }

    async fn receive(
        &mut self,
        ws: &mut Socket,
        msg: Option<tungstenite::Result<Message>>,
    ) -> Result<Option<Closed>> {
        match msg {
            Some(Ok(Message::Close(_))) => {
                let end = Closed::received(ws.get_ref().close_payload())?;
                let _ = timeout(IO, ws.get_mut().echo_close()).await;
                return Ok(Some(end));
            }
            Some(Ok(Message::Text(text))) => {
                let v = parse_text(&text)?;
                if let Some(seq) = v.get("seq") {
                    self.seq = seq.as_i64().ok_or(Error::Protocol)?;
                }
                let op = v["op"].as_u64().ok_or(Error::Protocol)?;
                if let Ok(op) = u8::try_from(op) {
                    self.json(ws, op, &v["d"]).await?;
                }
            }
            Some(Ok(Message::Binary(bytes))) => {
                let (seq, op, body) = parse_binary(&bytes)?;
                self.seq = seq;
                if matches!(op, 25 | 27 | 29 | 30) {
                    self.mls(ws, Input::Binary(op, body.to_vec()), None).await?;
                }
            }
            Some(Ok(Message::Ping(_))) => {
                timeout(IO, ws.flush())
                    .await
                    .map_err(|_| Error::Connect)?
                    .map_err(|_| Error::Connect)?;
            }
            Some(Ok(_)) => {}
            Some(Err(tungstenite::Error::Capacity(_))) => {
                return Err(Error::Protocol);
            }
            _ => return Err(Error::Connect),
        }
        Ok(None)
    }
    async fn send_heartbeat(&mut self, ws: &mut Socket) -> Result<()> {
        if self.beat.pending >= 2 || self.beat.period.is_zero() {
            return Err(Error::Connect);
        }
        let now = Instant::now();
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        send(ws, 3, json!({"t":t,"seq_ack":self.seq})).await?;
        self.beat.last = Some(now);
        self.beat.pending += 1;
        self.beat.next += self.beat.period;
        if self.beat.next < now {
            self.beat.next = now + self.beat.period;
        }

        Ok(())
    }

    async fn speaking(&self, ws: &mut Socket, active: bool) -> Result<()> {
        send(
            ws,
            5,
            json!({"speaking":u8::from(active),"delay":0,"ssrc":self.ssrc}),
        )
        .await
    }

    async fn sinks(&self, ws: &mut Socket) -> Result<()> {
        let mut data = json!({"any":0});
        for s in self.streams.values().flatten() {
            data[s.to_string()] = json!(0);
        }
        send(ws, 15, data).await
    }

    async fn select(&mut self, ws: &mut Socket, found: Discovered) -> Result<()> {
        self.audio.state.lock().map_err(|_| Error::Busy)?.ready(
            found.socket,
            self.ssrc,
            rand::random(),
        );
        self.selected = true;
        let addr = found.external.ip().to_string();
        let port = found.external.port();
        let mode = found.mode;
        let mut uuid = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut uuid);
        uuid[6] = 0x40 | (uuid[6] & 15);
        uuid[8] = 0x80 | (uuid[8] & 63);
        let u = format!("{:032x}", u128::from_be_bytes(uuid));
        let id = format!(
            "{}-{}-{}-{}-{}",
            &u[..8],
            &u[8..12],
            &u[12..16],
            &u[16..20],
            &u[20..]
        );
        // VOX-016. Discord expects the address, port and mode at both levels.
        let selection = json!({
            "rtc_connection_id": id,
            "protocol": "udp",
            "mode": mode, "address": addr, "port": port,
            "data": {"address": addr, "port": port, "mode": mode},
            "codecs":[{"payload_type":120, "name":"opus", "priority":1000, "type":"audio"}]
        });
        send(ws, 1, selection).await?;
        self.speaking(ws, self.is_speaking()?).await?;
        send(
            ws,
            12,
            json!({"audio_ssrc":self.ssrc,"video_ssrc":0,"rtx_ssrc":0}),
        )
        .await
    }
    fn is_speaking(&self) -> Result<bool> {
        Ok(self.audio.state.lock().map_err(|_| Error::Busy)?.speaking())
    }

    fn audience(&self) -> Result<()> {
        let members = &self.dave.as_ref().ok_or(Error::Busy)?.members;
        self.audio.state.lock().map_err(|_| Error::Busy)?.alone = members.len() == 1;
        Ok(())
    }

    async fn ready(&mut self, ws: &mut Socket, d: &Value) -> Result<()> {
        self.resume = true;
        // A voice channel can be empty on arrival: op 11 will then never come.
        self.audience()?;
        self.selected = false;
        {
            let mut audio = self.audio.state.lock().map_err(|_| Error::Busy)?;
            audio.stop_transport();
            audio.stage("gateway");
        }
        self.discovery.shutdown().await;
        let ip = d["ip"]
            .as_str()
            .ok_or(Error::Protocol)?
            .parse::<IpAddr>()
            .map_err(|_| Error::Protocol)?;
        if !(self.shared.settings.config.allowed)(ip.to_canonical()) {
            return Err(Error::Busy);
        }
        let port = number(&d["port"])?;
        if port == 0 {
            return Err(Error::Protocol);
        }
        self.ssrc = number(&d["ssrc"])?;
        let modes = array(&d["modes"], MAX_MODES)?
            .iter()
            .map(|m| m.as_str().ok_or(Error::Protocol))
            .collect::<Result<Vec<_>>>()?;
        let ping = self.shared.state().ping;
        (self.shared.events)(Event::Ready { ping });
        self.sinks(ws).await?;
        send(ws, 16, json!({})).await?;
        let mode = crypto::select(&self.shared.settings.prefs, &modes)?.to_owned();
        self.discovery
            .spawn(wire::discover(SocketAddr::new(ip, port), self.ssrc, mode));
        Ok(())
    }

    async fn json(&mut self, ws: &mut Socket, op: u8, d: &Value) -> Result<()> {
        match op {
            8 => {
                let interval = heartbeat(d)?;
                self.beat = Beat {
                    period: interval,
                    next: Instant::now() + interval,
                    ..Beat::default()
                };
            }
            2 => self.ready(ws, d).await?,
            4 => {
                self.attempts = 0;
                if !self.selected {
                    return Ok(());
                }
                if self.is_speaking()? {
                    self.speaking(ws, true).await?;
                }
                self.audio
                    .state
                    .lock()
                    .map_err(|_| Error::Busy)?
                    .key(crate::cadence::Key::Waiting);
                let (mode, key, v) = description(d)?;
                let identity: [u8; 32] = Sha256::digest(key).into();
                if self.keys.len() >= MAX_KEYS || !self.keys.insert(identity) {
                    return Err(Error::Protocol);
                }
                self.mls(ws, Input::Description(v), Some(Transport::new(mode, key)?))
                    .await?;
            }
            6 => {
                if let Some(last) = self.beat.last {
                    self.shared.state().ping = last.elapsed().as_millis() as i64;
                }
                self.beat.pending = 0;
            }
            9 => self.attempts = 0,
            11 => {
                let dave = self.dave.as_mut().ok_or(Error::Busy)?;
                let announced = array(&d["user_ids"], MAX_MEMBERS)?
                    .iter()
                    .map(user)
                    .collect::<Result<HashSet<_>>>()?;
                if dave.members.union(&announced).count() > MAX_MEMBERS {
                    return Err(Error::Protocol);
                }
                dave.members.extend(announced);
                self.audience()?;
            }
            12 | 13 => {
                let id = user(&d["user_id"])?;
                self.streams.remove(&id);
                if op == 12 && d["video_ssrc"].as_u64().unwrap_or_default() != 0 {
                    if self.streams.len() >= MAX_MEMBERS {
                        return Err(Error::Protocol);
                    }
                    let streams = array(&d["streams"], MAX_STREAMS)?
                        .iter()
                        .map(|s| number(&s["ssrc"]))
                        .collect::<Result<Vec<_>>>()?;
                    self.streams.insert(id, streams);
                }
                if op == 13 && id != self.shared.user {
                    self.dave.as_mut().ok_or(Error::Busy)?.members.remove(&id);
                    self.audience()?;
                }
                self.sinks(ws).await?;
                if op == 12 && self.is_speaking()? {
                    self.speaking(ws, true).await?;
                }
            }
            21 => {
                self.mls(
                    ws,
                    Input::Prepare(
                        number(&d["transition_id"])?,
                        number(&d["protocol_version"])?,
                    ),
                    None,
                )
                .await?
            }
            22 => {
                self.mls(ws, Input::Execute(number(&d["transition_id"])?), None)
                    .await?
            }
            24 if d["epoch"] == 1 => {
                self.mls(ws, Input::Epoch(number(&d["protocol_version"])?), None)
                    .await?
            }
            _ => {}
        }
        Ok(())
    }

    async fn mls(
        &mut self,
        ws: &mut Socket,
        input: Input,
        transport: Option<Transport>,
    ) -> Result<()> {
        let mut dave = self.dave.take().ok_or(Error::Busy)?;
        // No group computation under the pacing thread lock. The permit
        // stays with the computation if its task is canceled by the voice change.
        // A single requester per voice. Waiting for its turn does not consume
        // the computation timeout, notably at the reconnection of a whole region.
        let permit = timeout(MLS_QUEUE_TIMEOUT, MLS_JOBS.acquire())
            .await
            .map_err(|_| Error::Busy)?
            .map_err(|_| Error::Busy)?;
        let job = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = dave.handle(input);
            (dave, result)
        });
        let (dave, result) = timeout(MLS_TIMEOUT, job)
            .await
            .map_err(|_| Error::Busy)?
            .map_err(|_| Error::Busy)?;
        self.dave = Some(dave);
        let Output { key, messages, .. } = result?;
        if let Some(key) = key {
            let mut audio = self.audio.state.lock().map_err(|_| Error::Busy)?;
            if let Some(transport) = transport {
                audio.install(transport, key);
            } else {
                audio.key(key);
            }
        }
        for m in messages {
            write(ws, m).await?;
        }
        Ok(())
    }
}

pub(super) fn discovery_failed() {
    tracing::debug!(target: "moe.kyokobot.koe.internal.handler.HolepunchHandler", "Discovery failed.");
}

fn parse_text(text: &str) -> Result<Value> {
    if text.len() > MAX_TEXT {
        return Err(Error::Protocol);
    }
    let v: Value = serde_json::from_str(text).map_err(|_| Error::Protocol)?;
    if !v.is_object() {
        return Err(Error::Protocol);
    }
    Ok(v)
}
fn parse_binary(buf: &[u8]) -> Result<(i64, u8, &[u8])> {
    if buf.len() < 3 || buf.len() > wire::MAX_FRAME {
        return Err(Error::Protocol);
    }
    Ok((
        i64::from(u16::from_be_bytes([buf[0], buf[1]])),
        buf[2],
        &buf[3..],
    ))
}
fn heartbeat(d: &Value) -> Result<Duration> {
    let period =
        Duration::from_millis(d["heartbeat_interval"].as_f64().ok_or(Error::Protocol)? as u64);
    if period.is_zero() || period > MAX_BEAT {
        return Err(Error::Protocol);
    }
    Ok(period)
}
fn user(v: &Value) -> Result<u64> {
    v.as_str()
        .ok_or(Error::Protocol)?
        .parse()
        .map_err(|_| Error::Protocol)
}
fn number<T: TryFrom<u64>>(v: &Value) -> Result<T> {
    v.as_u64()
        .ok_or(Error::Protocol)?
        .try_into()
        .map_err(|_| Error::Protocol)
}
fn array(v: &Value, limit: usize) -> Result<&[Value]> {
    v.as_array()
        .filter(|a| a.len() <= limit)
        .map(Vec::as_slice)
        .ok_or(Error::Protocol)
}
fn description(d: &Value) -> Result<(&str, [u8; 32], u16)> {
    let key = array(&d["secret_key"], 32)?;
    if key.len() != 32 {
        return Err(Error::Protocol);
    }
    let mut bytes = [0; 32];
    for (out, v) in bytes.iter_mut().zip(key) {
        *out = number(v)?;
    }
    Ok((
        d["mode"].as_str().ok_or(Error::Protocol)?,
        bytes,
        d.get("dave_protocol_version")
            .map(number)
            .transpose()?
            .unwrap_or(0),
    ))
}

async fn close(ws: &mut Socket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code: code.into(),
        reason: reason.into(),
    };
    let _ = timeout(IO, ws.close(Some(frame))).await;
}
async fn send(ws: &mut Socket, op: u8, d: Value) -> Result<()> {
    write(ws, Message::text(json!({"op":op,"d":d}).to_string())).await
}
async fn write(ws: &mut Socket, message: Message) -> Result<()> {
    if message.len() > wire::MAX_FRAME {
        return Err(Error::Protocol);
    }
    timeout(IO, ws.send(message))
        .await
        .map_err(|_| Error::Connect)?
        .map_err(|_| Error::Connect)
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(data: &[u8]) {
    let _ = parse_binary(data);
    if let Ok(end) = Closed::received(data) {
        let _ = end.retry(&mut true);
    }
    let Ok(v) = std::str::from_utf8(data)
        .map_err(|_| Error::Protocol)
        .and_then(parse_text)
    else {
        return;
    };
    let d = &v["d"];
    if let Ok(period) = heartbeat(d) {
        assert!(!period.is_zero() && period <= MAX_BEAT);
    }
    if let Ok((mode, key, _)) = description(d) {
        let _ = Transport::new(mode, key);
    }
    let _ = (user(&d["user_id"]), number::<u16>(&d["transition_id"]));
    for (name, limit) in [
        ("modes", MAX_MODES),
        ("streams", MAX_STREAMS),
        ("user_ids", MAX_MEMBERS),
    ] {
        let Ok(list) = array(&d[name], limit) else {
            continue;
        };
        let modes = list.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        let _ = crypto::select(&[], &modes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decode() {
        for n in 0..=u16::MAX {
            let [hi, lo] = n.to_be_bytes();
            let bytes = [hi, lo, 29];
            assert_eq!(parse_binary(&bytes), Ok((i64::from(n), 29, &[][..])));
            let _ = Closed::received(&bytes);
        }
        assert!(parse_binary(&[1, 2]).is_err());
        assert!(parse_binary(&vec![0; wire::MAX_FRAME + 1]).is_err());
        assert_eq!(
            heartbeat(&json!({"heartbeat_interval":13750.5})),
            Ok(Duration::from_millis(13750))
        );
        for interval in [json!(-1), json!(0), json!(1e80), Value::Null] {
            assert!(heartbeat(&json!({"heartbeat_interval":interval})).is_err());
        }
        assert!(parse_text(&"[".repeat(MAX_TEXT)).is_err());
        assert!(parse_text(&" ".repeat(MAX_TEXT + 1)).is_err());
    }
}
