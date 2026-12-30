use super::{BOT, CHANNEL, GUILD, IO, MS};
use anyhow::{Context, Result, ensure};
use fake_discord::*;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{net::IpAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_tungstenite::{client_async_with_config, tungstenite::client::IntoClientRequest};

pub(super) mod native;

const TARGET: &str = "reference:2333";

pub(super) struct Case {
    pub(super) server: Server,
    pub(super) log: Journal,
    pub(super) voice: Value,
    target: String,
    _client: JoinSet<Result<()>>,
    ip: IpAddr,
    native: Option<native::Native>,
}

impl Drop for Case {
    fn drop(&mut self) {
        super::capture(&self.log);
    }
}

impl Case {
    pub(super) async fn start(cfg: Config) -> Result<Self> {
        Self::with_config(cfg, None, 0).await
    }
    pub(super) fn calls(&self) -> Option<u32> {
        self.native.as_ref().map(native::Native::calls)
    }
    pub(super) async fn with_config(
        cfg: Config,
        settings: Option<voice::Config>,
        port: u16,
    ) -> Result<Self> {
        if super::native_only() {
            let log = Journal::default();

            let ip = timeout(IO, tokio::net::lookup_host("voice.test:443"))
                .await??
                .next()
                .context("local IP")?
                .ip();
            let path = cfg.path.clone();
            let server = Server::bind((ip, port).into(), cfg, log.clone()).await?;
            let voice = json!({"endpoint":format!("voice.test:{}{path}",server.addr.port()),"sessionId":"session","token":"test","channelId":CHANNEL.to_string()});
            let native = Some(native::Native::new(log.clone(), settings)?);
            return Ok(Self {
                server,
                log,
                voice,
                target: String::new(),
                _client: JoinSet::new(),
                ip,
                native,
            });
        }
        let mut req = "ws://reference:2333/v4/websocket".into_client_request()?;
        req.headers_mut().insert(
            "Authorization",
            std::env::var("LAVALINK_SERVER_PASSWORD")?.parse()?,
        );
        req.headers_mut()
            .insert("User-Id", BOT.to_string().parse()?);
        req.headers_mut().insert("Client-Name", "test/1".parse()?);
        let (mut client, ip) = timeout(Duration::from_secs(55), async {
            loop {
                if let Ok(tcp) = TcpStream::connect(TARGET).await {
                    let ip = tcp.local_addr()?.ip();
                    if let Ok((ws, _)) =
                        client_async_with_config(req.clone(), tcp, Some(ws_config())).await
                    {
                        return Ok::<_, anyhow::Error>((ws, ip));
                    }
                }
                sleep(250 * MS).await;
            }
        })
        .await
        .context("reference startup")??;
        let log = Journal::default();

        let mut tasks = JoinSet::new();
        let journal = log.clone();
        tasks.spawn(async move {
            while let Some(msg) = timeout(Duration::from_secs(90), client.next()).await? {
                journal.message(Channel::Client, false, &msg?)?;
            }
            Ok(())
        });
        // WSK-009. The first stats is scheduled before sending ready.
        let ready = super::event(&log, &mut 0, "ready").await?;
        ensure!(ready["resumed"] == false, "resumed session");
        let id = ready["sessionId"].as_str().context("session")?;
        ensure!(
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "invalid session"
        );
        let target = format!("/v4/sessions/{id}/players/{GUILD}");
        let path = cfg.path.clone();
        let server = Server::bind((ip, port).into(), cfg, log.clone()).await?;
        let voice = json!({
            "endpoint":format!("voice.test:{}{path}",server.addr.port()),
            "sessionId":"session", "token":"test", "channelId":CHANNEL.to_string()
        });
        Ok(Self {
            server,
            log,
            voice,
            target,
            _client: tasks,
            native: None,
            ip,
        })
    }

    pub(super) async fn request(&self, method: &str, body: Value, status: u16) -> Result<Value> {
        if let Some(n) = &self.native {
            self.log.record(
                Channel::Rest,
                true,
                Kind::Text,
                json!({"method":method,"body":body}).to_string(),
            )?;
            let response = n.request(method, &body, status).await?;
            self.log.record(
                Channel::Rest,
                false,
                Kind::Text,
                json!({"status":status,"body":response}).to_string(),
            )?;
            return Ok(response);
        }
        timeout(IO, async {
            let mut socket = TcpStream::connect(TARGET).await?;
            let payload = if body.is_null() {
                String::new()
            } else {
                body.to_string()
            };
            let password = std::env::var("LAVALINK_SERVER_PASSWORD")?;
            let req = format!(
                "{method} {} HTTP/1.1\r\nHost: {TARGET}\r\nAuthorization: {password}\r\n\
                Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
                self.target, payload.len()
            );
            self.log.record(
                Channel::Rest, true, Kind::Text,
                json!({"method":method,"body":body}).to_string(),
            )?;
            socket.write_all(req.as_bytes()).await?;
            let mut raw = Vec::new();
            socket.take(1024 * 1024).read_to_end(&mut raw).await?;
            ensure!(raw.len() < 1024 * 1024, "REST response too large");
            let (code, response) = response(&raw)?;
            self.log.record(
                Channel::Rest, false, Kind::Text,
                json!({"status":code,"body":response}).to_string(),
            )?;
            ensure!(status == code, "{method} expected {status}, got {code}");
            Ok(response)
        }).await?
    }

    pub(super) async fn patch(&self, body: Value) -> Result<Value> {
        self.request("PATCH", body, 200).await
    }
    pub(super) async fn get(&self) -> Result<Value> {
        self.request("GET", Value::Null, 200).await
    }
    pub(super) async fn delete(&self) -> Result<()> {
        self.request("DELETE", Value::Null, 204).await?;
        Ok(())
    }
    pub(super) async fn play(&self, frames: u32, gate: Option<Gate>) -> Result<Option<Track>> {
        if let Some(n) = &self.native {
            n.play(frames, gate);
            return Ok(None);
        }
        let track = Track::serve(self.ip, frames, gate, self.log.clone()).await?;
        let url = format!("http://voice.test:{}/test.ogg", track.addr.port());
        let result = self.patch(json!({"track":{"identifier":url}})).await?;
        ensure!(
            result["volume"] == 100 && result["track"]["info"]["sourceName"] == "http",
            "HTTP track"
        );
        Ok(Some(track))
    }

    pub(super) async fn connect(&mut self) -> Result<(Peer, Transport)> {
        let res = self.patch(json!({"voice":self.voice})).await?;
        ensure!(
            res["state"]["connected"] == true && res["state"]["ping"] == 0,
            "state at 101"
        );
        let mut peer = self.server.peer().await?;
        let identify = peer.wait(0).await?.json().context("IDENTIFY")?;
        ensure!(
            identify
                == json!({"op":0,"d":{"user_id":BOT.to_string(),"server_id":GUILD,"session_id":"session","channel_id":CHANNEL.to_string(),"token":"<masked>","video":true,"max_dave_protocol_version":1}}),
            "unexpected IDENTIFY"
        );
        let transport = peer.transport().await?;
        Ok((peer, transport))
    }
}

fn response(raw: &[u8]) -> Result<(u16, Value)> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("truncated HTTP")?;
    let head = std::str::from_utf8(&raw[..end])?;
    let code = head
        .split_ascii_whitespace()
        .nth(1)
        .context("HTTP status")?
        .parse()?;
    let mut data = &raw[end + 4..];
    let mut decoded = Vec::new();
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        loop {
            let end = data
                .windows(2)
                .position(|w| w == b"\r\n")
                .context("HTTP size")?;
            let n = usize::from_str_radix(std::str::from_utf8(&data[..end])?, 16)?;
            if n == 0 {
                break;
            }
            let rest = &data[end + 2..];
            decoded.extend_from_slice(rest.get(..n).context("fragment HTTP")?);
            data = rest
                .get(n..)
                .and_then(|s| s.strip_prefix(b"\r\n"))
                .context("HTTP end")?;
        }
        data = &decoded;
    }
    let body = if data.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(data)?
    };
    Ok((code, body))
}

#[test]
fn chunked_response() -> Result<()> {
    let response_bytes = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{\"\r\n5\r\na\":1}\r\n0\r\n\r\n";
    assert_eq!(response(response_bytes)?, (200, json!({"a": 1})));
    assert!(response(&response_bytes[..response_bytes.len() - 9]).is_err());
    Ok(())
}
