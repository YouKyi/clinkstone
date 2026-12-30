//! End-to-end tests. Run by tools/bench, on internal networks.
use anyhow::{Context, Result, ensure};
use fake_discord::*;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    env,
    net::IpAddr,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_tungstenite::{client_async_with_config, tungstenite::client::IntoClientRequest};
use track::EncodedTrack;

#[path = "assembly/host.rs"]
mod host;
#[path = "assembly/hostile.rs"]
mod hostile;
#[path = "assembly/measure.rs"]
mod measure;
#[path = "assembly/operations.rs"]
mod operations;
#[path = "assembly/outages.rs"]
mod outages;
#[path = "assembly/transitions.rs"]
mod transitions;

const IO: Duration = Duration::from_secs(12);
const MS: Duration = Duration::from_millis(1);
const REF: &str = "reference:2333";
const RUST: &str = "rust:2333";
const BASE: &str = "http://site.test:18088";
const GUILD: &str = "444444444444444444";
const PASSWORD: &str = "LAVALINK_SERVER_PASSWORD";
fn config() -> Result<Config> {
    Ok(Config::new(identity(
        Path::new(&env::var("LVRS_TLS")?),
        "voice",
    )?))
}
async fn ip() -> Result<IpAddr> {
    Ok(timeout(IO, tokio::net::lookup_host("voice.test:443"))
        .await??
        .next()
        .context("bench IP")?
        .ip())
}

async fn rest(host: &str, method: &str, url: &str, body: Value, expected: u16) -> Result<Value> {
    exchange(&mut None, host, method, url, body, expected).await
}

async fn exchange(
    connection: &mut Option<http1::SendRequest<Full<Bytes>>>,
    host: &str,
    method: &str,
    url: &str,
    body: Value,
    expected: u16,
) -> Result<Value> {
    timeout(IO, async {
        if connection.is_none() {
            let io = TokioIo::new(TcpStream::connect(host).await?);
            let (tx, conn) = http1::handshake(io).await?;
            tokio::spawn(async move {
                let _ = timeout(10 * IO, conn).await;
            });
            *connection = Some(tx);
        }
        let tx = connection.as_mut().context("HTTP connection")?;
        let req = Request::builder()
            .method(method)
            .uri(url)
            .header("host", host)
            .header("authorization", env::var(PASSWORD)?)
            .header("content-type", "application/json")
            .body(Full::new(if body.is_null() {
                Bytes::new()
            } else {
                Bytes::from(body.to_string())
            }))?;
        let r = tx.send_request(req).await?;
        let code = r.status().as_u16();
        let data = Limited::new(r.into_body(), 16 << 20)
            .collect()
            .await
            .map_err(|_| anyhow::anyhow!("body out of bounds"))?
            .to_bytes();
        let v: Value = if data.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&data)?
        };
        ensure!(
            code == expected,
            "{host} {method} {url}, expected {expected}, got {code}, {}",
            v["message"]
        );
        Ok(v)
    })
    .await?
}

fn check_rtp(prev: &mut Option<(u16, u32)>, packet: &Packet) -> Result<()> {
    if let Some((seq, ts)) = prev.replace((packet.sequence, packet.timestamp)) {
        ensure!(
            seq.wrapping_add(1) == packet.sequence && ts.wrapping_add(960) == packet.timestamp,
            "RTP discontinuity"
        );
    }
    Ok(())
}

struct Client {
    host: &'static str,
    sid: String,
    log: Journal,
    tasks: JoinSet<Result<()>>,
}
impl Client {
    async fn open(host: &'static str) -> Result<Self> {
        let mut c = Self {
            host,
            sid: String::new(),
            log: Journal::default(),
            tasks: JoinSet::new(),
        };
        c.connect(false).await?;
        Ok(c)
    }
    async fn connect(&mut self, resume: bool) -> Result<()> {
        let mut req = format!("ws://{}/v4/websocket", self.host).into_client_request()?;
        let h = req.headers_mut();
        h.insert("Authorization", env::var(PASSWORD)?.parse()?);
        h.insert("User-Id", "111111111111111111".parse()?);
        h.insert("Client-Name", "bench/7".parse()?);
        if resume {
            h.insert("Session-Id", self.sid.parse()?);
        }
        let mut cursor = self.log.mark();
        let (mut socket, response) = timeout(Duration::from_secs(70), async {
            loop {
                if let Ok(tcp) = TcpStream::connect(self.host).await
                    && let Ok(v) =
                        client_async_with_config(req.clone(), tcp, Some(ws_config())).await
                {
                    return v;
                }
                sleep(250 * MS).await;
            }
        })
        .await
        .context("API startup")?;
        if resume {
            ensure!(
                response
                    .headers()
                    .get("session-resumed")
                    .is_some_and(|v| v == "true"),
                "Session-Resumed"
            );
        }
        let log = self.log.clone();
        self.tasks.spawn(async move {
            while let Some(m) = timeout(Duration::from_secs(90), socket.next()).await? {
                log.message(Channel::Client, false, &m?)?;
            }
            Ok(())
        });
        let ready = self.event(&mut cursor, "ready").await?;
        ensure!(ready["resumed"] == resume, "resume");
        if resume {
            ensure!(ready["sessionId"] == self.sid)
        } else {
            self.sid = ready["sessionId"].as_str().context("session")?.to_owned()
        }
        Ok(())
    }
    fn url(&self, guild: &str) -> String {
        format!("/v4/sessions/{}/players/{guild}", self.sid)
    }
    async fn request(&self, method: &str, guild: &str, data: Value, status: u16) -> Result<Value> {
        rest(self.host, method, &self.url(guild), data, status).await
    }
    async fn patch(&self, data: Value) -> Result<Value> {
        self.request("PATCH", GUILD, data, 200).await
    }
    async fn get(&self) -> Result<Value> {
        self.request("GET", GUILD, Value::Null, 200).await
    }
    async fn delete(&self) -> Result<()> {
        self.request("DELETE", GUILD, Value::Null, 204).await?;
        Ok(())
    }
    async fn load(&self, id: &str) -> Result<Value> {
        rest(
            self.host,
            "GET",
            &format!("/v4/loadtracks?identifier={id}"),
            Value::Null,
            200,
        )
        .await
    }
    async fn event(&self, cur: &mut usize, name: &str) -> Result<Value> {
        self.log
            .wait(cur, IO, |e| {
                e.channel == Channel::Client
                    && e.json()
                        .is_some_and(|v| v["type"] == name || v["op"] == name)
            })
            .await
            .with_context(|| format!("{} {name}", self.host))?
            .json()
            .context("JSON")
    }
    fn events(&self, mark: usize) -> Result<Vec<Value>> {
        Ok(self
            .log
            .since(mark)?
            .iter()
            .filter(|e| e.channel == Channel::Client)
            .filter_map(Entry::json)
            .filter(|v| v["op"] == "event")
            .collect())
    }
    async fn join(&self, guild: &str) -> Result<Call> {
        let mut server = server(config()?).await?;
        self.request("PATCH", guild, json!({"voice":voice(&server)}), 200)
            .await?;
        let mut peer = server.peer().await?;
        let transport = peer.transport().await?;
        Ok(Call {
            server,
            peer,
            transport,
            cur: 0,
        })
    }
    async fn voice(&self) -> Result<Call> {
        let mut server = server(config()?).await?;
        let mut mark = self.log.mark();
        let player = self.patch(json!({"voice":voice(&server)})).await?;
        ensure!(player["state"]["connected"] == true);
        let mut peer = server.peer().await?;
        let transport = peer.transport().await?;
        self.event(&mut mark, "playerUpdate").await?;
        Ok(Call {
            server,
            peer,
            transport,
            cur: 0,
        })
    }
}
async fn server(cfg: Config) -> Result<Server> {
    Server::bind((ip().await?, 0).into(), cfg, Journal::default()).await
}
fn voice(server: &Server) -> Value {
    json!({"channelId":"333333333333333333","sessionId":"fixture","token":"fixture","endpoint":format!("voice.test:{}",server.addr.port())})
}
struct Call {
    server: Server,
    peer: Peer,
    transport: Transport,
    cur: usize,
}
impl Call {
    async fn packet(&mut self) -> Result<(Duration, Packet)> {
        let e = self
            .server
            .journal
            .wait(&mut self.cur, IO, Entry::rtp)
            .await
            .context("RTP")?;
        Ok((e.at, self.transport.open(&e.bytes)?))
    }
}
async fn markers(count: u32) -> Result<(Track, String)> {
    let t = Track::serve(ip().await?, count, None, Journal::default()).await?;
    let url = format!("http://voice.test:{}/test.ogg", t.addr.port());
    Ok((t, url))
}
fn check_track(t: &Value) -> Result<i64> {
    let d = EncodedTrack::decode(t["encoded"].as_str().context("encoded")?)?;
    ensure!(
        t["info"]["position"] == d.position
            && t["info"]["identifier"] == d.info.identifier
            && t["info"]["sourceName"] == d.source_name,
        "inconsistent track encoding, encoded at {} ms and info at {} ms",
        d.position,
        t["info"]["position"]
    );
    Ok(d.position)
}

#[tokio::test]
#[ignore = "tools/bench session and cross"]
async fn warmup() -> Result<()> {
    // Starts the two threads shared by the server and lets the DNS one expire.
    let c = Client::open(RUST).await?;
    let mut call = c.voice().await?;
    let (_t, url) = markers(10).await?;
    c.patch(json!({"track":{"identifier":url}})).await?;
    ensure!(position(&call.packet().await?.1.opus)? == 0);
    c.delete().await
}

#[tokio::test]
#[ignore = "tools/bench session"]
async fn s06() -> Result<()> {
    let (_t, url) = markers(150).await?;
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut mark = c.log.mark();
        let track = json!({"track":{"identifier":url}});
        let start = Instant::now();
        c.patch(track.clone()).await?;
        c.event(&mut mark, "TrackStartEvent").await?;
        let end = timeout(
            Duration::from_secs(73),
            c.log.wait(&mut mark, Duration::from_secs(72), |e| {
                e.json().is_some_and(|v| v["type"] == "TrackEndEvent")
            }),
        )
        .await??;
        ensure!(
            end.json().context("end")?["reason"] == "cleanup" && start.elapsed().as_secs() >= 59
        );
        ensure!(c.events(0)?.len() == 2 && c.get().await?["track"].is_null());
        eprintln!(
            "{host} S06 VOX-070/080/099 PLY-021/022 cleanup after {:.2}s",
            start.elapsed().as_secs_f64()
        );
        c.patch(track).await?;
        sleep(Duration::from_secs(3)).await;
        ensure!(c.get().await?["state"]["position"] == 0);
        let mut call = c.voice().await?;
        ensure!(position(&call.packet().await?.1.opus)? == 0);
        c.delete().await
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench session"]
async fn s22() -> Result<()> {
    let (_t, url) = markers(11_000).await?;
    let test = async |host| {
        let c = Client::open(host).await?;
        let call = c.voice().await?;
        let mut mark = c.log.mark();
        c.patch(json!({"track":{"identifier":url}})).await?;
        let mut stats = Value::Null;
        for i in 1..=3 {
            let v = c
                .log
                .wait(&mut mark, Duration::from_secs(67), |e| {
                    e.json().is_some_and(|v| v["op"] == "stats")
                })
                .await?
                .json()
                .context("stats")?;
            stats = v["frameStats"].clone();
            eprintln!("{host} S22 minute {i} {stats}");
            ensure!(v["playingPlayers"].as_u64().unwrap_or_default() > 0);
        }
        let count = |k: &str| stats[k].as_i64().context("counter");
        let journal = &call.server.journal;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
        let origin = now.saturating_sub(journal.elapsed());
        let minute = now.as_secs() / 60 - 1;
        let observed = journal
            .since(0)?
            .iter()
            .filter(|e| e.rtp() && (origin + e.at).as_secs() / 60 == minute)
            .count() as i64;
        // The Java send queue can shift each of the two bounds by 20 frames.
        eprintln!("{host} S22 wall-clock minute {minute}, {observed} RTP packets received");
        ensure!(observed > 0 && count("sent")?.abs_diff(observed) <= 42);
        ensure!(count("sent")? + count("nulled")? + count("deficit")? == 3000);
        c.patch(json!({"paused":true}))
            .await
            .with_context(|| format!("{host} pause"))?;
        let r = rest(host, "GET", "/v4/stats", Value::Null, 200)
            .await
            .with_context(|| format!("{host} statistics after pause"))?;
        ensure!(r["frameStats"].is_null() && r["playingPlayers"] == 0);
        c.delete().await.with_context(|| format!("{host} deletion"))
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench session"]
async fn s14() -> Result<()> {
    let (_t, url) = markers(125).await?;
    let test = async |host| {
        let mut c = Client::open(host).await?;
        let other = Client::open(host).await?;
        let mut first = c.voice().await?;
        let second = other.voice().await?;
        let opt = json!({"resuming":true,"timeout":10});
        rest(host, "PATCH", &format!("/v4/sessions/{}", c.sid), opt, 200).await?;
        c.patch(json!({"track":{"identifier":url,"userData":{"test":14}}}))
            .await?;
        ensure!(position(&first.packet().await?.1.opus)? == 0);
        c.tasks.shutdown().await;
        sleep(350 * MS).await;
        ensure!(other.get().await?["track"].is_null());
        first.peer.close(Some(4014), "test").await?;
        for i in 1..125 {
            ensure!(
                position(&first.packet().await?.1.opus)? == i,
                "S14 audio interrupted at {i}"
            );
        }
        let mut mark = c.log.mark();
        let replay = mark;
        c.connect(true).await?;
        let close = c.event(&mut mark, "WebSocketClosedEvent").await?;
        ensure!(close["code"] == 4014 && close["byRemote"] == true);
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        ensure!(end["reason"] == "finished" && end["track"]["userData"]["test"] == 14);
        ensure!(c.event(&mut mark, "playerUpdate").await?["state"]["connected"] == false);
        let replayed = c.events(replay)?;
        ensure!(
            replayed.len() == 2
                && replayed[0]["type"] == "WebSocketClosedEvent"
                && replayed[1]["type"] == "TrackEndEvent"
        );
        ensure!(other.get().await?["state"]["connected"] == true);
        drop(other);
        let closed = second
            .server
            .journal
            .wait(&mut 0, IO, |e| !e.sent && e.kind == Kind::Close)
            .await?;
        ensure!(closed.bytes.starts_with(&1000u16.to_be_bytes()));
        c.delete().await?;
        eprintln!(
            "{host} S14 SES-004/005/006 VOX-071/094/095/096 125 markers, resume, 4014 then finished"
        );
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_boundaries() -> Result<()> {
    let c = Client::open(RUST).await?;
    ensure!(c.load("/tmp/ca.crt").await?["loadType"] != "track");
    let mut cfg = config()?;
    cfg.edit = Arc::new(|_, v| {
        if v["op"] == 2 {
            v["d"]["ip"] = json!("127.0.0.1");
        }
        Some(Duration::ZERO)
    });
    let server = server(cfg).await?;
    let mut cursor = c.log.mark();
    c.patch(json!({"voice":voice(&server)})).await?;
    let closed = c.event(&mut cursor, "WebSocketClosedEvent").await?;
    ensure!(closed["code"] == 1006 && closed["byRemote"] == false);
    ensure!(
        !server
            .journal
            .since(0)?
            .iter()
            .any(|e| matches!(e.channel, Channel::Udp { .. }))
    );
    c.delete().await
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn controls() -> Result<()> {
    let (_t, url) = markers(350).await?;
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut mark = c.log.mark();
        let data = c.load(&url).await?;
        ensure!(data["loadType"] == "track");
        let encoded = &data["data"]["encoded"];
        let initial = c
            .patch(
                json!({"track":{"encoded":encoded,"userData":{"n":1}},"volume":230,"paused":true}),
            )
            .await?;
        let start = c.event(&mut mark, "TrackStartEvent").await?;
        ensure!(initial["track"] == start["track"] && start["track"]["userData"]["n"] == 1);
        for _ in 0..2 {
            let update = c.event(&mut mark, "playerUpdate").await?;
            ensure!(update["state"]["connected"] == false);
        }
        let again = c
            .request(
                "PATCH",
                &format!("{GUILD}?noReplace=true"),
                json!({"encodedTrack":"invalid","volume":-1,"position":1500,
            "paused":false,"filters":{"volume":0.55,"lowPass":{}}}),
                200,
            )
            .await?;
        ensure!(
            again["track"]["encoded"] == *encoded
                && again["paused"] == true
                && again["volume"] == 0
        );
        let mut after = mark;
        let update = c.event(&mut after, "playerUpdate").await?;
        eprintln!(
            "{host} JOU-015 position {} after noReplace",
            update["state"]["position"]
        );
        ensure!(update["state"]["position"] == 0);
        c.patch(json!({"track":{"userData":{"n":2}},"volume":1200,"filters":{}}))
            .await?;
        let p = c.patch(json!({"identifier":url})).await?;
        ensure!(p["volume"] == 1000 && p["paused"] == false && p["track"]["userData"] == json!({}));
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        ensure!(end["reason"] == "replaced" && end["track"]["userData"]["n"] == 2);
        c.event(&mut mark, "TrackStartEvent").await?;
        c.patch(json!({"track":{"encoded":null}})).await?;
        ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "stopped");
        c.patch(json!({"track":{"encoded":null}})).await?;
        let blank = c
            .request(
                "PATCH",
                GUILD,
                json!({"track":{"identifier":"invalid://none"},"paused":true}),
                400,
            )
            .await?;
        ensure!(
            blank["message"] == "No matches found for identifier"
                && c.get().await?["paused"] == true
        );
        let mut v = voice(&server(config()?).await?);
        v["endpoint"] = json!("bad endpoint:443");
        let bad = c.request("PATCH", GUILD, json!({"voice":v}), 500).await?;
        eprintln!("{host} S02/VOX-003 gap {}", bad["message"]);
        c.delete().await?;
        let events = c.events(0)?;
        ensure!(events.len() == 4);
        for e in &events {
            check_track(&e["track"])?;
        }
        Ok::<_, anyhow::Error>((data, events, bad["message"].clone()))
    };
    let (a, b) = tokio::try_join!(test(REF), test(RUST))?;
    ensure!(a == b, "JOU different event or track {a:?} {b:?}");
    eprintln!("JOU-003…010/013…021 EVT-001/002/003/007/008 PLY-012/014/015/020/047/070");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn chaining() -> Result<()> {
    let (_t, url) = markers(70).await?;
    let test = async |host, next: bool| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let mut mark = c.log.mark();
        let mut first = json!({"track":{"identifier":url,"userData":{"n":1}}});
        let second = json!({"identifier":url,"userData":{"n":2}});
        if next {
            first["nextTrack"] = second.clone()
        }
        let p = c.patch(first).await?;
        ensure!(p.get("nextTrack").is_some() == next);
        if next {
            ensure!(p["nextTrack"]["userData"] == second["userData"]);
            ensure!(
                p.as_object()
                    .and_then(|v| v.keys().next_back())
                    .map(String::as_str)
                    == Some("nextTrack")
            );
        }
        let mut timing = vec![];
        for i in 1..=2 {
            let start = c.event(&mut mark, "TrackStartEvent").await?;
            ensure!(start["track"]["userData"]["n"] == i && check_track(&start["track"])? == 0);
            let finish = c.event(&mut mark, "TrackEndEvent").await?;
            ensure!(finish["reason"] == "finished" && finish["track"]["userData"]["n"] == i);
            timing.push(check_track(&finish["track"])?);
            if i == 1 && !next {
                c.patch(json!({"track":second})).await?;
            }
        }
        let mut silence = 0;
        let mut last = Duration::ZERO;
        let mut gap = Duration::ZERO;
        for i in 0..140 {
            let (time, p) = loop {
                let (time, p) = call.packet().await?;
                if p.opus != SILENCE {
                    break (time, p);
                }
                ensure!(i == 70, "silence at marker {i}");
                silence += 1;
            };
            ensure!(position(&p.opus)? == i % 70, "marker lost at {i}");
            if i == 70 {
                gap = time - last;
            }
            last = time;
        }
        for _ in 0..5 {
            ensure!(call.packet().await?.1.opus == SILENCE)
        }
        ensure!(!next || silence == 0, "nextTrack added {silence} silences");
        ensure!(c.events(0)?.len() == 4 && c.get().await?.get("nextTrack").is_none());
        c.delete().await?;
        eprintln!(
            "{host} PLY-013/024 nextTrack={next}, 140/140 markers, interval {gap:?}, {silence} silences, ends {timing:?}"
        );
        Ok::<_, anyhow::Error>((silence, timing))
    };
    let (java, rust, auto) =
        tokio::try_join!(test(REF, false), test(RUST, false), test(RUST, true))?;
    ensure!(rust.0 <= java.0 && java.1 == rust.1 && rust.1 == auto.1);
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn next_track() -> Result<()> {
    let c = Client::open(RUST).await?;
    let mut call = c.voice().await?;
    let (_t, url) = markers(55).await?;
    let item = json!({"identifier":url});
    for reset in [Value::Null, json!({"encoded":null})] {
        let p = c
            .patch(json!({"track":item,"nextTrack":item,"paused":true}))
            .await?;
        ensure!(p["nextTrack"]["info"]["identifier"] == url);
        ensure!(
            c.patch(json!({"nextTrack":reset}))
                .await?
                .get("nextTrack")
                .is_none()
        );
    }
    let p = c
        .request(
            "PATCH",
            &format!("{GUILD}?noReplace=true"),
            json!({"track":{"encoded":"bad"},"nextTrack":item}),
            200,
        )
        .await?;
    ensure!(p.get("nextTrack").is_some());
    ensure!(
        c.patch(json!({"track":item,"paused":true}))
            .await?
            .get("nextTrack")
            .is_none()
    );
    c.patch(json!({"nextTrack":item})).await?;
    ensure!(
        c.patch(json!({"track":{"encoded":null}}))
            .await?
            .get("nextTrack")
            .is_none()
    );
    for (status, v) in [
        (400, json!(1)),
        (400, json!({"encoded":null,"identifier":"foo"})),
        (400, json!({"identifier":"noscheme"})),
        (500, json!({"encoded":"bad"})),
    ] {
        c.request("PATCH", GUILD, json!({"nextTrack":v}), status)
            .await?;
    }
    let mut mark = c.log.mark();
    let mut t = EncodedTrack::decode(
        c.load(&url).await?["data"]["encoded"]
            .as_str()
            .context("track")?,
    )?;
    t.info.identifier = format!("{BASE}/s/403");
    c.patch(json!({"track":item,"nextTrack":{"encoded":t.encode()?}}))
        .await?;
    for name in [
        "TrackStartEvent",
        "TrackEndEvent",
        "TrackStartEvent",
        "TrackExceptionEvent",
        "TrackEndEvent",
    ] {
        c.event(&mut mark, name).await?;
    }
    let events = c.events(0)?;
    ensure!(events.last().context("end missing")?["reason"] == "loadFailed");
    for i in 0..55 {
        ensure!(position(&call.packet().await?.1.opus)? == i)
    }
    let mut wav = EncodedTrack::decode(
        c.load(&format!("{BASE}/wav")).await?["data"]["encoded"]
            .as_str()
            .context("wav")?,
    )?;
    wav.position = 800;
    let mut cursor = c.log.mark();
    c.patch(
        json!({"track":item,"endTime":300, "filters":{"volume":0.8},"volume":60,
        "nextTrack":{"encoded":wav.encode()?,"userData":{"test":1}}}),
    )
    .await?;
    c.event(&mut cursor, "TrackStartEvent").await?;
    c.event(&mut cursor, "TrackEndEvent").await?;
    let start = c.event(&mut cursor, "TrackStartEvent").await?;
    ensure!(check_track(&start["track"])? == 800 && start["track"]["userData"]["test"] == 1);
    let p = c.get().await?;
    ensure!(p.get("nextTrack").is_none() && p["volume"] == 60 && p["filters"]["volume"] == 0.8);
    let end = c.event(&mut cursor, "TrackEndEvent").await?;
    ensure!(check_track(&end["track"])? >= 2960 && end["reason"] == "finished");
    c.delete().await
}

// Same 440 Hz signal, decoded after RTP transport, with two Opus encoders.
// We compare the level and frequency on the stable part, excluding priming.
async fn signal(call: &mut Call, host: &str) -> Result<(usize, f64, f64)> {
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Mono)?;
    let mut pcm = Vec::new();
    let mut buf = [0i16; 960];
    let mut silences = 0;
    for _ in 0..180 {
        let p = call.packet().await?.1;
        if p.opus == SILENCE {
            // Loading the next HLS segment can also trigger five silences.
            if pcm.len() >= 146 * 960 {
                break;
            }
            silences += 1;
            continue;
        }
        let n = decoder.decode(&p.opus, &mut buf, false)?;
        pcm.extend_from_slice(&buf[..n]);
    }
    if silences > 0 {
        eprintln!("{host} silences before the end of the signal {silences}");
        ensure!(host == REF && silences <= 10, "playback interrupted");
    }
    let frames = pcm.len() / 960;
    ensure!(
        (146..=157).contains(&frames),
        "signal duration {frames} frames"
    );
    let middle = &pcm[24000..120000];
    let rms =
        (middle.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / middle.len() as f64).sqrt();
    let hz = middle.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count() as f64 / 2.;
    ensure!(
        (438.0..442.0).contains(&hz) && rms > 500.,
        "signal {hz}Hz, RMS {rms}"
    );
    for _ in 0..4 {
        ensure!(call.packet().await?.1.opus == SILENCE)
    }
    Ok((frames, rms, hz))
}

#[tokio::test]
#[ignore = "tools/bench plugins"]
async fn plugin_playback() -> Result<()> {
    let host = if env::var("LVRS_SIDE")? == "rust" {
        RUST
    } else {
        REF
    };
    let c = Client::open(host).await?;
    let encoded = c.load(&format!("{BASE}/wav")).await?["data"]["encoded"].clone();
    ensure!(encoded.is_string());
    let mut call = c.voice().await?;
    for settings in [
        json!({"echo":{"echoLength":-1}}),
        json!({"low-pass":{"cutoffFrequency":0}}),
        json!({"high-pass":2}),
    ] {
        let start = c.log.mark();
        c.patch(json!({"track":{"encoded":encoded},"filters":{}}))
            .await?;
        let mut cursor = call.cur;
        call.server
            .journal
            .wait(&mut cursor, IO, Entry::rtp)
            .await?;
        let result = c
            .patch(json!({"filters":{"pluginFilters":settings}}))
            .await?;
        ensure!(result["filters"]["pluginFilters"] == settings);
        let mut mark = start;
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        let events = c.events(start)?;
        eprintln!(
            "{host} {settings} {:?}",
            events
                .iter()
                .map(|event| (
                    &event["type"],
                    &event["reason"],
                    &event["exception"]["message"]
                ))
                .collect::<Vec<_>>()
        );
        ensure!(
            events.len() == 2
                && events[0]["type"] == "TrackStartEvent"
                && end["reason"] == "finished"
        );
        let (frames, rms, hz) = signal(&mut call, host).await?;
        eprintln!("{host} {settings} {frames} frames {rms:.0} RMS {hz} Hz");
    }
    c.delete().await
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_signal() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let mut signals = vec![];
        for id in [
            format!("{BASE}/wav"),
            "https://soundcloud.com/a/first".into(),
            "/fixture/tone.wav".into(),
        ] {
            let loaded = c.load(&id).await?;
            ensure!(
                loaded["loadType"] == "track",
                "{host} {id} {}",
                loaded["loadType"]
            );
            let track = &loaded["data"];
            ensure!(check_track(track)? == 0);
            let mut mark = c.log.mark();
            let begin = Instant::now();
            c.patch(json!({"track":{"encoded":track["encoded"],"userData":{"item":id}}}))
                .await?;
            let start = c.event(&mut mark, "TrackStartEvent").await?;
            ensure!(start["track"]["userData"]["item"] == id);
            ensure!(begin.elapsed() < 1000 * MS, "start too late");
            let mut ended_at = mark;
            let (audio, elapsed) = tokio::try_join!(signal(&mut call, host), async {
                c.event(&mut ended_at, "TrackEndEvent").await?;
                Ok::<_, anyhow::Error>(begin.elapsed())
            })
            .with_context(|| format!("{host} {id}"))?;
            let end = c.event(&mut mark, "TrackEndEvent").await?;
            ensure!(end["reason"] == "finished" && c.events(mark)?.is_empty());
            let position = check_track(&end["track"])?;
            eprintln!(
                "{host} {id}, {} frames, RMS {:.1}, {:.1} Hz, position {position} ms, end at {elapsed:?}",
                audio.0, audio.1, audio.2
            );
            ensure!(
                (2300 * MS..5500 * MS).contains(&elapsed),
                "playback duration {elapsed:?}"
            );
            signals.push((audio, position, track.clone(), elapsed));
        }
        c.delete().await?;
        Ok::<_, anyhow::Error>(signals)
    };
    let (a, b) = tokio::try_join!(test(REF), test(RUST))?;
    for ((x, p, t, a), (y, q, u, b)) in a.into_iter().zip(b) {
        ensure!(a.abs_diff(b) <= 1500 * MS, "end times {a:?} {b:?}");
        ensure!(
            x.0.abs_diff(y.0) <= 3
                && (x.1 / y.1).log10().abs() * 20. <= 1.
                && (x.2 - y.2).abs() <= 1.
                && p.abs_diff(q) <= 60,
            "audio difference"
        );
        ensure!(t == u, "CHG-007 different metadata {t} {u}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_load() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut data = vec![];
        for (id, kind) in [
            (format!("{BASE}/s/404"), "empty"),
            (format!("{BASE}/s/410"), "error"),
            ("scsearch:fixture".into(), "search"),
            ("https://soundcloud.com/a/sets/demo".into(), "playlist"),
        ] {
            let mut r = c.load(&id).await?;
            ensure!(
                r["loadType"] == kind,
                "{host} {id} {} expected {kind}, cause {}",
                r["loadType"],
                r["data"]["cause"]
            );
            if kind == "error" {
                let trace = r["data"]["causeStackTrace"]
                    .as_str()
                    .context("trace")?
                    .lines()
                    .filter(|s| s.starts_with("Caused by:"))
                    .collect::<Vec<_>>()
                    .join("\n");
                ensure!(!trace.is_empty());
                r["data"]["causeStackTrace"] = json!(trace);
                // Our addition, missing from Lavalink.
                if let Some(data) = r["data"].as_object_mut() {
                    ensure!(data.remove("reason").is_some() == (host == RUST));
                }
            }
            let err = c
                .request("PATCH", GUILD, json!({"track":{"identifier":id}}), 400)
                .await?;
            data.push((r, err["message"].clone()));
        }
        c.delete().await?;
        Ok::<_, anyhow::Error>(data)
    };
    let (a, b) = tokio::try_join!(test(REF), test(RUST))?;
    for (a, b) in a.into_iter().zip(b) {
        ensure!(a == b, "CHG-001…008/011 JOU-017\n{a:?}\n{b:?}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_end() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let _call = c.voice().await?;
        let mut mark = c.log.mark();
        let data = c.load(&format!("{BASE}/long.mp3")).await?;
        let t = &data["data"]["encoded"];
        c.patch(json!({"track":{"encoded":t},"position":500,"endTime":2000}))
            .await?;
        ensure!(check_track(&c.event(&mut mark, "TrackStartEvent").await?["track"])? == 500);
        c.patch(json!({"endTime":null})).await?;
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        ensure!(end["reason"] == "finished");
        let p = check_track(&end["track"])?;
        ensure!((1900..2000).contains(&p), "PLY-023 {p}");
        c.patch(json!({"track":{"encoded":t},"paused":true,"endTime":4500}))
            .await?;
        c.event(&mut mark, "TrackStartEvent").await?;
        sleep(250 * MS).await;
        c.patch(json!({"position":5000})).await?;
        c.patch(json!({"paused":false})).await?;
        ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "finished");
        c.patch(json!({"track":{"encoded":t},"position":5000,"endTime":1000}))
            .await?;
        // The JVM serializes encoded and info separately. Freeze the position after
        // progress to compare the two representations at the same instant.
        timeout(IO, async {
            loop {
                let s = c.get().await?;
                if s["state"]["position"].as_u64().unwrap_or_default() > 5000 {
                    break;
                }
                sleep(50 * MS).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        c.patch(json!({"paused":true})).await?;
        let s = c.get().await?;
        ensure!(check_track(&s["track"])? > 5000);
        let mut last = c.log.mark();
        c.delete().await?;
        let update = c.event(&mut last, "WebSocketClosedEvent").await?;
        ensure!(update["code"] == 1000 && update["byRemote"] == false);
        ensure!(c.event(&mut last, "playerUpdate").await?["state"]["ping"] == -1);
        let events = c.events(0)?;
        ensure!(events[events.len() - 2]["reason"] == "stopped");
        eprintln!("{host} JOU-011/012 PLY-023/035/036/060/061/062 VOX-092 position endTime {p}");
        Ok::<_, anyhow::Error>(p)
    };
    let (p, q) = tokio::try_join!(test(REF), test(RUST))?;
    ensure!(p.abs_diff(q) <= 40);
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_failures() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let _call = c.voice().await?;
        let mut mark = c.log.mark();
        let id = format!("{BASE}/play-403");
        let t = c.load(&format!("{BASE}/wav")).await?;
        let mut encoded = EncodedTrack::decode(t["data"]["encoded"].as_str().context("track")?)?;
        encoded.info.identifier = format!("{BASE}/s/403");
        c.patch(json!({"track":{"encoded":encoded.encode()?,"userData":{"id":id}}}))
            .await?;
        let mut exception = mark;
        let ex = c.event(&mut exception, "TrackExceptionEvent").await?;
        eprintln!("{host} exception {}", ex["exception"]["cause"]);
        let cause = &ex["exception"]["cause"];
        ensure!(cause.as_str().is_some_and(|s| s.contains("403")));
        ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "loadFailed");
        let names = c
            .events(0)?
            .into_iter()
            .map(|e| e["type"].clone())
            .collect::<Vec<_>>();
        if host == REF && names == ["TrackStartEvent", "TrackEndEvent", "TrackExceptionEvent"] {
            eprintln!("PLY-018 reference, end observed before exception");
        } else {
            ensure!(
                names == ["TrackStartEvent", "TrackExceptionEvent", "TrackEndEvent"],
                "PLY-018 order {names:?}"
            );
        }
        c.patch(json!({"identifier":format!("{BASE}/slow-open-{host}")}))
            .await?;
        let stuck = c.event(&mut mark, "TrackStuckEvent").await?;
        ensure!(stuck["thresholdMs"] == 500);
        eprintln!("{host} stall reported");
        c.event(&mut mark, "playerUpdate").await?;
        ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "finished");
        c.delete().await?;
        eprintln!("{host} PLY-016/018/019 EVT-004/005/009 {cause}");
        Ok::<_, anyhow::Error>((
            ex["exception"]["message"].clone(),
            ex["exception"]["severity"].clone(),
            cause.clone(),
        ))
    };
    let (a, b) = tokio::try_join!(test(REF), test(RUST))?;
    ensure!(a == b, "exception {a:?} {b:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench cross"]
async fn cross() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let c = Client::open(RUST).await?;
    let slow = json!({"track":{"identifier":format!("{BASE}/slow-load")}});
    let mut cursor = c.log.mark();
    let (loaded, ()) = tokio::try_join!(c.patch(slow.clone()), async {
        sleep(180 * MS).await;
        let start = Instant::now();
        ensure!(c.patch(json!({"paused":true})).await?["paused"] == true);
        ensure!(c.get().await?["track"].is_null());
        ensure!(start.elapsed() < Duration::from_millis(650));
        Ok::<_, anyhow::Error>(())
    })?;
    ensure!(loaded["paused"] == true && !loaded["track"].is_null());
    // HTTP and WebSocket are two independent streams. The end of the previous track
    // may arrive after the 204, check it before judging the cancellations.
    let start = c.event(&mut cursor, "TrackStartEvent").await?;
    ensure!(start["track"]["info"]["identifier"] == slow["track"]["identifier"]);
    c.delete().await?;
    ensure!(c.event(&mut cursor, "TrackEndEvent").await?["reason"] == "stopped");
    let flag = c.log.mark();
    let mut cfg = config()?;
    cfg.handshake = Arc::new(|_| (Duration::from_millis(1200), Handshake::Upgrade));
    let server = server(cfg).await?;
    for pending in [slow, json!({"voice":voice(&server)})] {
        tokio::try_join!(c.request("PATCH", GUILD, pending, 404), async {
            sleep(160 * MS).await;
            let p = c.get().await?;
            ensure!(p["state"]["connected"] == false);
            if !p["voice"]["endpoint"]
                .as_str()
                .unwrap_or_default()
                .is_empty()
            {
                ensure!(p["state"]["ping"] == 0)
            }
            timeout(650 * MS, c.delete()).await??;
            Ok::<_, anyhow::Error>(())
        })?;
    }
    ensure!(c.events(flag)?.is_empty(), "event during cancellations");
    let opening = c.load(&format!("{BASE}/slow-open-delete")).await?;
    c.patch(json!({"track":{"encoded":opening["data"]["encoded"]}}))
        .await?;
    let start = c.event(&mut cursor, "TrackStartEvent").await?;
    ensure!(start["track"]["info"]["identifier"] == format!("{BASE}/slow-open-delete"));
    sleep(120 * MS).await;
    timeout(600 * MS, c.delete()).await??;
    ensure!(c.event(&mut cursor, "TrackEndEvent").await?["reason"] == "stopped");
    sleep(1400 * MS).await;
    // A single start and a single stop across the three DELETE, including if
    // the voice server and the site finish their response after the deletion.
    let events = c.events(flag)?;
    ensure!(
        events.len() == 2 && c.events(0)?.len() == 4,
        "events after DELETE {:?}",
        events.iter().map(|e| &e["type"]).collect::<Vec<_>>()
    );
    c.request("GET", GUILD, Value::Null, 404).await?;
    let v = json!({"voice":voice(&server)});
    tokio::try_join!(c.patch(v.clone()), c.patch(v))?;
    ensure!(
        server
            .journal
            .since(0)?
            .iter()
            .filter(|e| e.op() == Some(0))
            .count()
            == 1,
        "double connection"
    );
    c.delete().await?;
    eprintln!(
        "VOX-067/081 pause during loading, DELETE during loading, opening and connection, two simultaneous voice PATCHes"
    );
    let test = async |host| {
        let c = Client::open(host).await?;
        c.patch(json!({})).await?;
        let mut tcp = TcpStream::connect(host).await?;
        let payload = json!({"volume":172,"track":{"identifier":format!("{BASE}/slow-load-cut")}})
            .to_string();
        let request = format!(
            "PATCH {} HTTP/1.1\r\nHost: {host}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            c.url(GUILD),
            env::var(PASSWORD)?,
            payload.len()
        );
        tcp.write_all(request.as_bytes()).await?;
        timeout(IO, async {
            loop {
                let p = c.get().await?;
                if p["volume"] == 172 {
                    ensure!(p["track"].is_null());
                    break;
                }
                sleep(20 * MS).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        drop(tcp);
        // A cold JVM can add more than 200 ms to WAV detection.
        let started = c.event(&mut 0, "TrackStartEvent").await?;
        let played = c.get().await?["track"].is_object();
        ensure!(started["track"]["info"]["identifier"] == format!("{BASE}/slow-load-cut"));
        c.delete().await?;
        eprintln!("{host} PATCH cut off, track started {played}");
        Ok::<_, anyhow::Error>(played)
    };
    let (a, b) = tokio::try_join!(test(REF), test(RUST))?;
    ensure!(a && b);
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench cross"]
async fn cross_players() -> Result<()> {
    use futures_util::{TryStreamExt, stream};
    let c = Client::open(RUST).await?;
    for _ in 0..3 {
        for (method, status) in [("PATCH", 200), ("DELETE", 204)] {
            let client = &c;
            stream::iter(1..=200)
                .map(Ok::<_, anyhow::Error>)
                .try_for_each_concurrent(24, |i| async move {
                    client
                        .request(method, &i.to_string(), json!({}), status)
                        .await?;
                    Ok(())
                })
                .await?;
            let list = rest(
                RUST,
                "GET",
                &format!("/v4/sessions/{}/players", c.sid),
                Value::Null,
                200,
            )
            .await?;
            ensure!(
                list.as_array().context("players")?.len()
                    == if method == "PATCH" { 200 } else { 0 }
            );
        }
    }
    eprintln!("3 cycles of 200 players, list empty after each cycle");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench cross"]
async fn cross_term() -> Result<()> {
    let c = Client::open(RUST).await?;
    let mut call = c.voice().await?;
    let (_t, url) = markers(500).await?;
    c.patch(json!({"track":{"identifier":url}})).await?;
    ensure!(position(&call.packet().await?.1.opus)? == 0);
    std::fs::write("/result/terminate", "")?;
    let close = c
        .log
        .wait(&mut 0, IO, |e| {
            e.channel == Channel::Client && e.kind == Kind::Close
        })
        .await?;
    ensure!(close.bytes.starts_with(&1001u16.to_be_bytes()));
    let voice = call
        .server
        .journal
        .wait(&mut 0, IO, |e| {
            matches!(e.channel, Channel::Voice(_)) && !e.sent && e.kind == Kind::Close
        })
        .await?;
    ensure!(voice.bytes.starts_with(&1000u16.to_be_bytes()));
    eprintln!("WSK-012 SIGTERM during playback, closes 1001 and 1000");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench rotation"]
async fn rotation() -> Result<()> {
    let test = async |host| {
        let _c = Client::open(host).await?;
        let status = rest(host, "GET", "/v4/routeplanner/status", Value::Null, 200).await?;
        for address in ["10.0.0.1", "2001:db8::1"] {
            rest(
                host,
                "POST",
                "/v4/routeplanner/free/address",
                json!({"address":address}),
                204,
            )
            .await?;
        }
        let error = rest(
            host,
            "POST",
            "/v4/routeplanner/free/address",
            json!({"address":"not an ip"}),
            400,
        )
        .await?;
        ensure!(
            error["message"]
                .as_str()
                .is_some_and(|s| s.starts_with("Invalid address:"))
        );
        rest(host, "POST", "/v4/routeplanner/free/all", json!({}), 204).await?;
        Ok::<_, anyhow::Error>(status)
    };
    let (a, b) = tokio::try_join!(test(REF), test(RUST))?;
    ensure!(
        a == b && b["class"] == "BalancingIpRoutePlanner",
        "RTE-001 {a} {b}"
    );
    eprintln!("RTE-001…004 {a}");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench shoukaku"]
async fn shoukaku() -> Result<()> {
    let _ready = tokio::try_join!(Client::open(REF), Client::open(RUST))?;
    let test = async |host: &'static str| {
        let mut server = server(config()?).await?;
        let name = host.split(':').next().context("name")?;
        std::fs::write(
            format!("/result/{name}"),
            format!("voice.test:{}", server.addr.port()),
        )?;
        let mut peer = server.peer().await?;
        let mut transport = peer.transport().await?;
        let mut cur = 0;
        let mut frames = 0;
        loop {
            let e = server
                .journal
                .wait(&mut cur, IO, |e| {
                    e.rtp() || (!e.sent && e.kind == Kind::Close)
                })
                .await?;
            if !e.rtp() {
                ensure!(e.bytes.starts_with(&1000u16.to_be_bytes()));
                break;
            }
            if transport.open(&e.bytes)?.opus != SILENCE {
                frames += 1
            }
        }
        ensure!(
            frames >= 180,
            "{host} audio missing or incomplete {frames} frames"
        );
        eprintln!("{host} VOX-100…103 Shoukaku, {frames} audio frames");
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench listen"]
async fn listen() -> Result<()> {
    use std::io::Write;
    let c = Client::open(RUST).await?;
    let mut call = c.voice().await?;
    let source = c.load("/sample/audio").await?;
    ensure!(source["loadType"] == "track", "unreadable audio file");
    c.patch(json!({"track":{"encoded":source["data"]["encoded"]}}))
        .await?;
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
    let mut pcm = [0; 1920];
    let mut out = std::io::BufWriter::new(std::fs::File::create("/tmp/listen.pcm")?);
    let mut samples = 0;
    for _ in 0..500 {
        let (_, packet) = call.packet().await?;
        if packet.opus == SILENCE {
            break;
        }
        let n = 2 * decoder.decode(&packet.opus, &mut pcm, false)?;
        for sample in &pcm[..n] {
            out.write_all(&sample.to_le_bytes())?;
        }
        samples += n;
    }
    out.flush()?;
    ensure!(samples > 0, "no audio packet");
    eprintln!("{samples} samples received");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench shoukaku"]
async fn examples() -> Result<()> {
    let mut servers = Vec::new();
    let mut endpoints = Vec::new();
    for _ in 0..8 {
        let s = server(config()?).await?;
        endpoints.push(format!("voice.test:{}", s.addr.port()));
        servers.push(s);
    }
    std::fs::write("/result/endpoints", endpoints.join("\n"))?;
    // On restart, the Discord notification stays the same. The second
    // connection must therefore reach the same gateway, with a new transport.
    let mut peers = Vec::new();
    for (i, index) in [0, 1, 2, 3, 4, 4, 5, 6, 7].into_iter().enumerate() {
        let server = &mut servers[index];
        let mut peer = server.peer().await?;
        let mut transport = peer.transport().await?;
        let mut cursor = if i == 5 {
            server
                .journal
                .since(0)?
                .iter()
                .rposition(|e| e.sent && e.op() == Some(4))
                .context("new key")?
        } else {
            0
        };
        let mut frames = 0;
        timeout(IO, async {
            while frames < 10 {
                let e = server.journal.wait(&mut cursor, IO, Entry::rtp).await?;
                if transport.open(&e.bytes)?.opus != SILENCE {
                    frames += 1;
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        eprintln!("Voice example {i}, {frames} audio packets checked");
        std::fs::write(format!("/result/voice-{i}"), b"ok")?;
        peers.push(peer);
    }
    timeout(IO, async {
        while !Path::new("/result/done").exists() {
            sleep(20 * MS).await;
        }
    })
    .await?;
    Ok(())
}

// In the measurement profile only, /proc/1 is the isolated server. The fake
// Discord and the control decodes do not consume its quota.
fn usage() -> Result<(u64, u64)> {
    let stat = std::fs::read_to_string("/proc/1/stat")?;
    let fields = stat
        .rsplit_once(')')
        .context("stat")?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    let ticks = fields[11].parse::<u64>()? + fields[12].parse::<u64>()?;
    let rss = std::fs::read_to_string("/proc/1/status")?
        .lines()
        .find_map(|s| {
            s.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .context("RSS")?;
    Ok((ticks, rss))
}

async fn players(c: &Client, n: usize, patches: &[Value]) -> Result<Vec<Call>> {
    use futures_util::{TryStreamExt, stream};
    let calls = stream::iter(1..=n)
        .map(|id| async move { c.join(&id.to_string()).await })
        .buffer_unordered(12)
        .try_collect::<Vec<_>>()
        .await?;
    stream::iter(1..=n)
        .map(Ok::<_, anyhow::Error>)
        .try_for_each_concurrent(16, |id| async move {
            if env::var("LVRS_PAIR").as_deref() == Ok("active") {
                c.request("POST", &format!("{id}/lyrics/subscribe"), Value::Null, 204)
                    .await?;
            }
            c.request(
                "PATCH",
                &id.to_string(),
                patches[(id - 1) % patches.len()].clone(),
                200,
            )
            .await?;
            Ok(())
        })
        .await?;
    Ok(calls)
}

async fn remove_players(c: &Client, n: usize) -> Result<()> {
    use futures_util::{TryStreamExt, stream};
    stream::iter(1..=n)
        .map(Ok::<_, anyhow::Error>)
        .try_for_each_concurrent(16, |id| async move {
            c.request("DELETE", &id.to_string(), Value::Null, 204)
                .await?;
            Ok(())
        })
        .await
}

#[tokio::test]
#[ignore = "tools/bench perf"]
async fn perf() -> Result<()> {
    let host = if env::var("LVRS_SIDE")? == "rust" {
        RUST
    } else {
        REF
    };
    let ticks = env::var("HZ")?.parse::<f64>()?;
    let pair = env::var("LVRS_PAIR").ok();
    if let Some(label) = &pair {
        sleep(1000 * MS).await;
        let (cpu, _) = usage()?;
        let start = Instant::now();
        sleep(5000 * MS).await;
        let (end, rss) = usage()?;
        eprintln!(
            "IDLE {label} {:.2} {:.2}",
            rss as f64 / 1024.,
            100. * (end - cpu) as f64 / ticks / start.elapsed().as_secs_f64()
        );
    }
    let client = Client::open(host).await?;
    let c = &client;
    let n = env::var("PLAYERS")?.parse::<usize>()?;
    let codec = env::var("CODEC")?;
    let file = if codec == "filters" { "m4a" } else { &codec };
    let url = format!("{BASE}/long.{file}");
    let track = c.load(&url).await?;
    ensure!(track["loadType"] == "track");
    let track = &track["data"]["encoded"];
    let mut patch = json!({"track":{"encoded":track}});
    if codec == "filters" {
        patch["filters"] = json!({"equalizer":[{"band":2,"gain":0.2}],
            "rotation":{"rotationHz":0.2},"lowPass":{"smoothing":5.0}});
    }
    let passes = if pair.is_some() { 1 } else { 3 };
    for pass in 1..=passes {
        let mut calls = players(c, n, std::slice::from_ref(&patch)).await?;
        for call in &calls {
            call.server
                .journal
                .wait(&mut 0, IO, Entry::rtp)
                .await
                .context("first packet")?;
        }
        if host == RUST && env::var("LVRS_NICE").as_deref() == Ok("5") {
            let mut ids = Vec::new();
            for entry in std::fs::read_dir("/proc/1/task")? {
                let entry = entry?;
                if std::fs::read_to_string(entry.path().join("comm"))
                    .is_ok_and(|s| s.trim() == "player-track")
                {
                    ids.push(entry.file_name());
                }
            }
            ensure!(ids.len() == n, "playback threads {}/{n}", ids.len());
            ensure!(
                std::process::Command::new("renice")
                    .args(["-n", "5", "-p"])
                    .args(ids)
                    .output()?
                    .status
                    .success(),
                "renice"
            );
            eprintln!("Nice +5 on {n} decoding threads");
        }
        sleep(1200 * MS).await;
        let cursor = c.log.mark();
        let markers = calls
            .iter()
            .map(|c| c.server.journal.mark())
            .collect::<Vec<_>>();
        let beg = Instant::now();
        let (cpu, mut rss) = usage()?;
        for _ in 0..10 {
            sleep(500 * MS).await;
            rss = rss.max(usage()?.1);
        }
        let time = (usage()?.0 - cpu) as f64 / ticks;
        let elapsed = beg.elapsed().as_secs_f64();
        if pair.as_deref() == Some("active") {
            let mut lines = vec![0; n];
            for event in c.events(cursor)? {
                if event["type"] == "LyricsLineEvent" && event["skipped"] == false {
                    let id = event["guildId"]
                        .as_str()
                        .context("guild")?
                        .parse::<usize>()?;
                    lines[id - 1] += 1;
                }
            }
            ensure!(lines.iter().all(|count| *count >= 8), "markers {lines:?}");
            eprintln!("Markers reached {}", lines.iter().sum::<usize>());
        }
        let end = calls
            .iter()
            .map(|c| c.server.journal.mark())
            .collect::<Vec<_>>();
        let mut intervals = vec![];
        let mut counts = vec![];
        let mut silence = 0;
        for ((call, start), end) in calls.iter_mut().zip(markers).zip(end) {
            let mut last: Option<Duration> = None;
            let mut count = 0;
            for (i, p) in call
                .server
                .journal
                .since(0)?
                .into_iter()
                .take(end)
                .enumerate()
            {
                if !p.rtp() {
                    continue;
                }
                let packet = call.transport.open(&p.bytes)?;
                if i < start {
                    continue;
                }
                if packet.opus == SILENCE {
                    silence += 1;
                }
                if let Some(t) = last {
                    intervals.push((p.at - t).as_micros() as u64);
                }
                count += 1;
                last = Some(p.at);
            }
            counts.push(count);
        }
        intervals.sort_unstable();
        let q = |x: usize| intervals[(intervals.len() - 1) * x / 100] as f64 / 1000.;
        ensure!(!intervals.is_empty(), "no frame");
        eprintln!(
            "PERF {host} {codec} {n} {pass} {:.2} {:.2} {:.3} {:.3} {:.3} {} {} {}",
            rss as f64 / 1024.,
            100. * time / elapsed,
            q(50),
            q(99),
            q(100),
            counts.iter().sum::<usize>(),
            counts.iter().min().context("no track")?,
            silence
        );
        remove_players(c, n).await?;
        sleep(500 * MS).await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_seek() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let t = c.load(&format!("{BASE}/long.mp3")).await?;
        let mp3 = &t["data"]["encoded"];
        c.patch(json!({"track":{"encoded":mp3},"paused":true}))
            .await?;
        sleep(300 * MS).await;
        c.patch(json!({"position":7000})).await?;
        sleep(1000 * MS).await;
        let paused = check_track(&c.get().await?["track"])?;
        eprintln!("{host} PLY-037 paused position {paused}");
        // Inventory decision 8. The target stays displayed until playback resumes.
        ensure!(
            paused == if host == RUST { 7000 } else { 0 },
            "PLY-037 {paused}"
        );
        c.patch(json!({"position":-20})).await?;
        ensure!(c.get().await?["state"]["position"] == 0, "PLY-041");
        c.patch(json!({"paused":false})).await?;
        call.packet().await?;
        let mut cursor = c.log.mark();
        c.patch(json!({"identifier":format!("{BASE}/slow-open-seek-{host}")}))
            .await?;
        ensure!(c.event(&mut cursor, "TrackEndEvent").await?["reason"] == "replaced");
        c.event(&mut cursor, "TrackStartEvent").await?;
        for ms in [200, 1500] {
            c.patch(json!({"position":ms})).await?;
        }
        let mut silences = 0;
        for _ in 0..80 {
            if call.packet().await?.1.opus == SILENCE {
                silences += 1;
            } else if silences != 0 {
                break;
            }
        }
        let first = c.get().await?["state"]["position"]
            .as_u64()
            .context("position")?;
        eprintln!("{host} PLY-031/032/041/045 silences={silences} after the last seek={first}");
        ensure!(
            silences == 5 && first >= 1500,
            "replacement {silences} {first}"
        );
        ensure!(c.event(&mut cursor, "TrackEndEvent").await?["reason"] == "finished");
        let mut live = EncodedTrack::decode(mp3.as_str().context("MP3")?)?;
        live.info.is_stream = true;
        c.patch(json!({"track":{"encoded":live.encode()?},"paused":true}))
            .await?;
        let state = c.patch(json!({"position":1000})).await?;
        ensure!(
            state["track"]["info"]["isSeekable"] == false && state["state"]["position"] == 0,
            "PLY-046 {}",
            state["state"]
        );
        c.delete().await
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_container() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let t = c.load(&format!("{BASE}/tone.m4a")).await?;
        let mut mp4 = EncodedTrack::decode(t["data"]["encoded"].as_str().context("MP4")?)?;
        mp4.info.length = 180_000;
        c.patch(json!({"track":{"encoded":mp4.encode()?}})).await?;
        call.packet().await?;
        c.patch(json!({"paused":true})).await?;
        let state = c.get().await?;
        let track = &state["track"];
        let duration = track["info"]["length"].as_u64().context("MP4 duration")?;
        eprintln!("{host} PLY-048 advertised MP4 duration 180000 corrected {duration}");
        ensure!(
            (2900..3100).contains(&duration)
                && EncodedTrack::decode(track["encoded"].as_str().context("MP4")?)?
                    .info
                    .length
                    == 180_000,
            "PLY-048"
        );
        let mut cursor = c.log.mark();
        c.patch(json!({"identifier":format!("{BASE}/long.ogg"),"position":5000,"endTime":6100}))
            .await?;
        c.event(&mut cursor, "TrackStartEvent").await?;
        if host == REF {
            let mut exception = cursor;
            let e = c.event(&mut exception, "TrackExceptionEvent").await?;
            ensure!(
                e["exception"]["severity"] == "fault"
                    && e["exception"]["message"]
                        == "Something went wrong when seeking to a position.",
                "PLY-040 {}",
                e["exception"]
            );
            ensure!(c.event(&mut cursor, "TrackEndEvent").await?["reason"] == "loadFailed");
            eprintln!("{host} PLY-040 CNT-103 OGG at 5000 ms, exception then failure");
        } else {
            // Inventory decision 3. Opening the OGG takes the seek into account.
            let end = c.event(&mut cursor, "TrackEndEvent").await?;
            let pos = check_track(&end["track"])?;
            ensure!(
                end["reason"] == "finished" && (6000..6100).contains(&pos),
                "CNT-103 {pos}"
            );
            eprintln!("{host} CNT-103 OGG at 5000 ms, end at {pos}");
        }
        c.delete().await?;
        Ok::<_, anyhow::Error>(duration)
    };
    let (a, b) = tokio::try_join!(test(REF), test(RUST))?;
    ensure!(a.abs_diff(b) <= 40, "MP4 duration {a} {b}");
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_ghost() -> Result<()> {
    let ghost = env::var("LAVALINK_SERVER_USE_SEEK_GHOSTING")?.parse::<bool>()?;
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        c.patch(json!({"identifier":format!("{BASE}/slow-seek.wav")}))
            .await?;
        for _ in 0..5 {
            call.packet().await?;
        }
        let mark = call.server.journal.mark();
        c.patch(json!({"position":15000})).await?;
        sleep(50 * MS).await;
        c.patch(json!({"position":22000})).await?;
        sleep(900 * MS).await;
        // During the Range response delayed by 1.3 s, only the old sound may be received.
        let mut sound = 0;
        let mut silent = 0;
        for e in call.server.journal.since(mark)? {
            if e.rtp() {
                if call.transport.open(&e.bytes)?.opus == SILENCE {
                    silent += 1
                } else {
                    sound += 1
                }
            }
        }
        let pos = c.get().await?["state"]["position"].clone();
        eprintln!(
            "{host} PLY-038/039/044 ghost={ghost} old audio={sound} silences={silent} position={pos}"
        );
        // On Java, the twenty frames already in the UDP queue go out even without ghosting.
        let bound = if host == RUST { 5 } else { 30 };
        ensure!((sound > bound) == ghost, "old audio {sound} frames");
        sleep(2300 * MS).await;
        let after = c.get().await?["state"]["position"]
            .as_u64()
            .context("position")?;
        eprintln!("{host} PLY-044 after both seeks {after}");
        if host == RUST {
            ensure!(after > 22000 && after < 25000, "last seek lost");
        } else {
            ensure!(after >= 15000, "no seek");
        }
        c.delete().await
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_late_failure() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let t = c.load(&format!("{BASE}/wav")).await?;
        let mut wav = EncodedTrack::decode(t["data"]["encoded"].as_str().context("WAV")?)?;
        wav.info.identifier = format!("{BASE}/late-error-{host}");
        let mut mark = c.log.mark();
        c.patch(json!({"track":{"encoded":wav.encode()?}})).await?;
        ensure!(call.packet().await?.1.opus != SILENCE);
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        let names = c
            .events(0)?
            .into_iter()
            .map(|e| e["type"].clone())
            .collect::<Vec<_>>();
        eprintln!(
            "{host} PLY-017 after dropped connection {names:?} end {} position {}",
            end["reason"], end["track"]["info"]["position"]
        );
        ensure!(
            names == ["TrackStartEvent", "TrackExceptionEvent", "TrackEndEvent"]
                && end["reason"] == "finished"
        );
        c.delete().await
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench playback"]
async fn playback_short() -> Result<()> {
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let wav = c.load("/fixture/tone.wav").await?;
        let encoded = &wav["data"]["encoded"];
        let mut mark = c.log.mark();
        c.patch(json!({"track":{"encoded":encoded}})).await?;
        for _ in 0..15 {
            call.packet().await?;
        }
        c.patch(json!({"position":1000})).await?;
        sleep(450 * MS).await;
        let pos = c.get().await?["state"]["position"]
            .as_u64()
            .context("position")?;
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        let finish = check_track(&end["track"])?;
        eprintln!(
            "{host} PLY-043 short WAV after the seek {pos} ms at end of playback {finish} ms"
        );
        // Decision 2. Seeking remains possible even if the whole file fits in memory.
        if host == RUST {
            ensure!(pos > 1000 && finish == 2980);
        } else {
            ensure!(pos == 1000 && finish == 1000);
        }
        let mut cursor = c.log.mark();
        c.patch(json!({"track":{"encoded":encoded},"position":30000}))
            .await?;
        ensure!(check_track(&c.event(&mut cursor, "TrackStartEvent").await?["track"])? == 30000);
        let end = c.event(&mut cursor, "TrackEndEvent").await?;
        eprintln!(
            "{host} PLY-041/042 start beyond the local WAV {}",
            end["reason"]
        );
        ensure!(end["reason"] == "finished");
        c.delete().await
    };
    tokio::try_join!(test(REF), test(RUST))?;
    Ok(())
}

#[tokio::test]
#[ignore = "tools/bench lavasrc"]
async fn lavasrc() -> Result<()> {
    let play = async |host, original: &Value| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let mut mark = c.log.mark();
        let mut expected = original.clone();
        expected["userData"] = json!({"request":42});
        let player = c
            .patch(
                json!({"track":{"encoded":original["encoded"], "userData":expected["userData"]}}),
            )
            .await?;
        let start = c.event(&mut mark, "TrackStartEvent").await?;
        ensure!(
            start["track"] == expected && player["track"] == expected,
            "{host} initial track"
        );
        let mut packets = vec![];
        let mut length = None;
        for _ in 0..410 {
            let frame = call.packet().await?.1.opus;
            if frame == SILENCE && !packets.is_empty() {
                break;
            }
            if frame != SILENCE {
                packets.push(frame);
            }
            if packets.len() == 10 {
                let current = &c.get().await?["track"];
                length = current["info"]["length"].as_i64();
                ensure!(
                    current["pluginInfo"] == expected["pluginInfo"]
                        && current["info"]["sourceName"] == expected["info"]["sourceName"]
                );
            }
        }
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        ensure!(end["reason"] == "finished", "{host} end {}", end["reason"]);
        let position = check_track(&end["track"])?;
        let mut encoded = EncodedTrack::decode(original["encoded"].as_str().context("track")?)?;
        // DelegatedAudioTrack exposes the player duration. Encoding keeps the catalog one.
        let length = length.context("duration during playback")?;
        expected["info"]["length"] = length.into();
        encoded.position = position;
        expected["encoded"] = encoded.encode()?.into();
        expected["info"]["position"] = position.into();
        ensure!(end["track"] == expected, "{host} different final track");
        c.delete().await?;
        eprintln!(
            "{host} {} at {position} ms, duration {length} ms, {} Opus packets",
            encoded.source_name,
            packets.len()
        );
        Ok::<_, anyhow::Error>((packets, length, position))
    };
    let reference = Client::open(REF).await?;
    let spotify = reference.load("https://open.spotify.com/track/1").await?;
    ensure!(spotify["data"]["info"]["sourceName"] == "spotify");
    let (a, b) = tokio::try_join!(play(REF, &spotify["data"]), play(RUST, &spotify["data"]))?;
    ensure!(a.0 == b.0 && a.0.len() == 401, "different YouTube signal");
    ensure!(
        a.1 == b.1 && a.2.abs_diff(b.2) <= 40,
        "different duration or position"
    );
    // The JAR does not go through providers for Deezer. Its track is the input of the Rust player.
    let deezer = reference.load("https://www.deezer.com/fr/track/1").await?;
    ensure!(deezer["data"]["info"]["sourceName"] == "deezer");
    let (packets, _, _) = play(RUST, &deezer["data"]).await?;
    ensure!(
        (146..=157).contains(&packets.len()),
        "incomplete SoundCloud signal"
    );
    Ok(())
}

#[cfg(feature = "youtube")]
#[tokio::test]
#[ignore = "tools/bench youtube"]
async fn youtube() -> Result<()> {
    const DEFAULT: &str = "default:8080";
    let test = async |host| {
        let c = Client::open(host).await?;
        let mut call = c.voice().await?;
        let data = c.load("0123456789A").await?;
        ensure!(
            data["loadType"] == "track" && data["data"]["info"]["sourceName"] == "youtube",
            "{host} load"
        );
        let mut mark = c.log.mark();
        let user = if host == RUST {
            json!({"vr-oauth-token":"per-track"})
        } else {
            json!({})
        };
        c.patch(json!({"track":{"encoded":data["data"]["encoded"], "userData":user}}))
            .await?;
        let start = c.event(&mut mark, "TrackStartEvent").await?;
        ensure!(check_track(&start["track"])? == 0 && start["track"]["userData"] == user);
        let end = c.event(&mut mark, "TrackEndEvent").await?;
        ensure!(end["reason"] == "finished", "{host} end {}", end["reason"]);
        let position = check_track(&end["track"])?;
        ensure!(
            (7900..=8040).contains(&position),
            "{host} end at {position} ms"
        );
        let mut packets = vec![];
        for _ in 0..410 {
            let frame = call.packet().await?.1.opus;
            if frame == SILENCE {
                break;
            }
            packets.push(frame);
        }
        eprintln!(
            "{host} natural end at {position} ms, {} Opus packets",
            packets.len()
        );
        ensure!(packets.len() == 401, "{host} incomplete Opus track");
        if host == DEFAULT {
            let sc = c.load("https://soundcloud.com/a/first").await?;
            ensure!(sc["loadType"] == "track" && sc["data"]["info"]["sourceName"] == "soundcloud");
            c.patch(json!({"track":{"encoded":sc["data"]["encoded"]}}))
                .await?;
            c.event(&mut mark, "TrackStartEvent").await?;
            for _ in 0..4 {
                ensure!(call.packet().await?.1.opus == SILENCE);
            }
            signal(&mut call, host).await?;
            ensure!(c.event(&mut mark, "TrackEndEvent").await?["reason"] == "finished");
            eprintln!("Without a file, natural SoundCloud end and signal received");
        }
        c.delete().await?;
        Ok::<_, anyhow::Error>(packets)
    };
    let (reference, plugin, builtin) = tokio::try_join!(test(REF), test(RUST), test(DEFAULT))?;
    ensure!(
        reference == plugin && plugin == builtin,
        "Different Opus packets"
    );
    Ok(())
}
