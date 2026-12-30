use crate::{AES, Bytes, Channel, Entry, Journal, Kind, Message, Transport, XCHACHA};
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    io,
    net::SocketAddr,
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context as TaskContext, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        handshake::{
            machine::TryParse,
            server::{Request, create_response, write_response},
        },
        protocol::{CloseFrame, Role, WebSocketConfig},
    },
};

const IO: Duration = Duration::from_secs(12); // The ten discovery attempts last 10 s.
const IDLE: Duration = Duration::from_secs(120);
const MAX_WS: usize = 2 << 20;
pub const SSRC: u32 = 0xdeadbeef;

pub fn identity(dir: &Path, name: &str) -> Result<TlsAcceptor> {
    let cert = CertificateDer::from_pem_file(dir.join(format!("{name}.crt")))?;
    let key = PrivateKeyDer::from_pem_file(dir.join(format!("{name}.key")))?;
    // This local peer mimics the classic negotiation of the reference JVM.
    #[allow(deprecated)]
    let provider = tokio_rustls::rustls::crypto::ring::default_provider();
    let config = ServerConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

pub fn ws_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_frame_size(Some(MAX_WS))
        .max_message_size(Some(MAX_WS))
        .max_write_buffer_size(MAX_WS * 2)
}

pub enum Handshake {
    Upgrade,
    Forbidden,
    Unavailable,
    Silent,
}

/// Returns the delay before sending, or None to suppress the automatic response.
pub type Edit = Arc<dyn Fn(usize, &mut Value) -> Option<Duration> + Send + Sync>;
pub type Discovery = Arc<dyn Fn(usize, SocketAddr, &mut Vec<u8>) -> Option<Duration> + Send + Sync>;

pub struct Config {
    pub tls: TlsAcceptor,
    pub path: String,
    pub handshake: Arc<dyn Fn(usize) -> (Duration, Handshake) + Send + Sync>,
    pub modes: Vec<String>,
    pub secondary_ip: Option<std::net::IpAddr>,
    pub dave: u16,
    pub edit: Edit,
    /// Called for each discovery request, starting from zero per socket.
    pub discovery: Discovery,
}

impl Config {
    pub fn new(tls: TlsAcceptor) -> Self {
        Self {
            tls,
            path: "/".into(),
            handshake: Arc::new(|_| (Duration::ZERO, Handshake::Upgrade)),
            modes: vec![AES.into(), XCHACHA.into()],
            secondary_ip: None,
            dave: 0,
            edit: Arc::new(|_, _| Some(Duration::ZERO)),
            discovery: Arc::new(|_, _, _| Some(Duration::ZERO)),
        }
    }
}

pub struct Server {
    pub addr: SocketAddr,
    pub journal: Journal,
    pub udp: [Option<Arc<UdpSocket>>; 2],
    peers: mpsc::Receiver<Peer>,
    tasks: JoinSet<()>,
    udp_tasks: [tokio::task::AbortHandle; 2],
    listener: tokio::task::AbortHandle,
}

impl Server {
    pub async fn bind(addr: SocketAddr, config: Config, journal: Journal) -> Result<Self> {
        let tcp = TcpListener::bind(addr).await?;
        let addr = tcp.local_addr()?;
        let a = Arc::new(UdpSocket::bind((addr.ip(), 0)).await?);
        let b = Arc::new(UdpSocket::bind((config.secondary_ip.unwrap_or(addr.ip()), 0)).await?);
        let (tx, peers) = mpsc::channel(32);
        let mut tasks = JoinSet::new();
        let config = Arc::new(config);
        let udp = a.local_addr()?;
        let udp_tasks = [a.clone(), b.clone()].map(|socket| {
            let (cfg, log) = (config.clone(), journal.clone());
            tasks.spawn(async move {
                if let Err(e) = datagrams(socket, cfg, &log).await {
                    let _ = log.record(Channel::UdpError, false, Kind::Error, e.to_string());
                }
            })
        });
        let log = journal.clone();
        let listener = tasks.spawn(async move {
            let mut active = JoinSet::new();
            for id in 0..256 {
                while active.try_join_next().is_some() {}
                let Ok(Ok((stream, _))) = timeout(IDLE, tcp.accept()).await else {
                    break;
                };
                if active.len() >= 32 {
                    continue;
                }
                let (cfg, tx, log) = (config.clone(), tx.clone(), log.clone());
                active.spawn(async move {
                    let result = connection(stream, id, cfg, &log, udp, tx).await;
                    let kind = if result.is_err() {
                        Kind::Error
                    } else {
                        Kind::End
                    };
                    let _ = log.record(
                        Channel::Voice(id),
                        false,
                        kind,
                        result.err().map(|e| e.to_string()).unwrap_or_default(),
                    );
                });
            }
            // A gateway must stay reachable for the thirty minutes of the bench.
            while let Ok(Some(_)) = timeout(Duration::from_secs(1900), active.join_next()).await {}
        });
        Ok(Self {
            addr,
            journal,
            udp: [Some(a), Some(b)],
            peers,
            tasks,
            udp_tasks,
            listener,
        })
    }

    pub async fn peer(&mut self) -> Result<Peer> {
        timeout(IO, self.peers.recv())
            .await?
            .context("gateway stopped")
    }

    pub fn close_udp(&mut self, index: usize) -> Result<()> {
        self.udp.get_mut(index).context("index UDP")?.take();
        self.udp_tasks[index].abort();
        Ok(())
    }

    pub async fn datagram(&self, index: usize, peer: SocketAddr, data: &[u8]) -> Result<()> {
        let socket = self
            .udp
            .get(index)
            .and_then(Option::as_ref)
            .context("socket closed")?;
        send_udp(socket, peer, data, &self.journal).await
    }

    pub fn stop_gateway(&self) {
        self.listener.abort();
    }
    pub async fn shutdown(mut self) {
        self.tasks.shutdown().await;
    }
}

struct Command {
    message: Option<Message>,
    done: oneshot::Sender<()>,
}

pub struct Peer {
    pub id: usize,
    pub journal: Journal,
    pub key: [u8; 32],
    pub udp: SocketAddr,
    commands: mpsc::Sender<Command>,
    cursor: usize,
}

impl Peer {
    pub async fn wait(&mut self, op: u8) -> Result<Entry> {
        let chan = Channel::Voice(self.id);
        self.journal
            .wait(&mut self.cursor, IO, |e| {
                e.channel == chan && !e.sent && e.op() == Some(op)
            })
            .await
            .with_context(|| format!("op {op} expected on connection {}", self.id))
    }

    pub async fn transport(&mut self) -> Result<Transport> {
        let chan = Channel::Voice(self.id);
        let entry = self
            .journal
            .wait(&mut self.cursor, IO, |e| {
                e.channel == chan && e.sent && e.op() == Some(4)
            })
            .await?;
        let msg = entry.json().context("op 4")?;
        Transport::new(msg["d"]["mode"].as_str().context("mode")?, self.key, SSRC)
    }

    async fn command(&self, message: Option<Message>) -> Result<()> {
        let (done, result) = oneshot::channel();
        self.commands
            .try_send(Command { message, done })
            .map_err(|_| anyhow::anyhow!("queue full or connection closed"))?;
        timeout(IO, result).await??;
        Ok(())
    }

    pub async fn send(&self, msg: Message) -> Result<()> {
        self.command(Some(msg)).await
    }
    pub async fn json(&self, msg: Value) -> Result<()> {
        self.send(Message::text(msg.to_string())).await
    }
    pub async fn binary(&self, seq: u16, op: u8, body: &[u8]) -> Result<()> {
        let mut bytes = seq.to_be_bytes().to_vec();
        bytes.push(op);
        bytes.extend_from_slice(body);
        self.send(Message::binary(bytes)).await
    }
    pub async fn close(&self, code: Option<u16>, reason: &str) -> Result<()> {
        self.send(Message::Close(code.map(|c| CloseFrame {
            code: c.into(),
            reason: reason.to_owned().into(),
        })))
        .await
    }
    pub async fn cut(&self) -> Result<()> {
        self.command(None).await
    }
}

/// Keeps the TLS records in order, even if the ClientHello
/// arrives in several reads or the peer rejects the certificate.
struct Capture(TcpStream, Journal, Channel);
impl AsyncRead for Capture {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let n = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if buf.filled().len() > n {
            self.1
                .record(
                    self.2,
                    false,
                    Kind::Raw,
                    Bytes::copy_from_slice(&buf.filled()[n..]),
                )
                .map_err(io::Error::other)?;
        }
        result
    }
}
impl AsyncWrite for Capture {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.0).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = result {
            self.1
                .record(self.2, true, Kind::Raw, Bytes::copy_from_slice(&buf[..n]))
                .map_err(io::Error::other)?;
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

pub(crate) async fn headers(stream: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    timeout(IO, async {
        let mut buf = Vec::new();
        while buf.len() < 16 * 1024 {
            buf.push(stream.read_u8().await?);
            if buf.ends_with(b"\r\n\r\n") {
                return Ok(buf);
            }
        }
        bail!("headers too long")
    })
    .await?
}

pub fn ready(udp: SocketAddr, ssrc: u32, modes: &[String]) -> Value {
    json!({"op":2,"d":{"ip":udp.ip().to_string(),"port":udp.port(),"ssrc":ssrc,"modes":modes}})
}
pub fn description(mode: &str, key: [u8; 32], dave: u16) -> Value {
    json!({"op":4,"d":{"audio_codec":"opus","mode":mode,"secret_key":key,"dave_protocol_version":dave}})
}

async fn connection(
    stream: TcpStream,
    id: usize,
    cfg: Arc<Config>,
    log: &Journal,
    udp: SocketAddr,
    peers: mpsc::Sender<Peer>,
) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut tls = timeout(
        IO,
        cfg.tls
            .accept(Capture(stream, log.clone(), Channel::Tls(id))),
    )
    .await??;
    let raw = headers(&mut tls).await?;
    let (_, request) = Request::try_parse(&raw)?.context("incomplete request")?;
    ensure!(
        !request.headers().contains_key("authorization")
            && !request.headers().contains_key("cookie"),
        "unexpected HTTP authentication"
    );
    log.record(Channel::Upgrade(id), false, Kind::Raw, raw)?;
    let (delay, status) = (cfg.handshake)(id);
    sleep(delay.min(IDLE)).await;
    let mut response = Vec::new();
    let mut upgrade = false;
    match status {
        Handshake::Silent => {
            sleep(IDLE).await;
            return Ok(());
        }
        Handshake::Forbidden => {
            response.extend(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
        }
        Handshake::Unavailable => {
            response.extend(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
        }
        Handshake::Upgrade if request.uri().path() != cfg.path => {
            response.extend(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
        }
        Handshake::Upgrade => {
            write_response(&mut response, &create_response(&request)?)?;
            upgrade = true;
        }
    }
    timeout(IO, tls.write_all(&response)).await??;
    timeout(IO, tls.flush()).await??;
    log.record(Channel::Upgrade(id), true, Kind::Raw, response)?;
    if !upgrade {
        return Ok(());
    }
    let mut ws = WebSocketStream::from_raw_socket(tls, Role::Server, Some(ws_config())).await;
    let mut key = [0; 32];
    OsRng
        .try_fill_bytes(&mut key)
        .map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
    let (commands, mut rx) = mpsc::channel(32);
    peers
        .try_send(Peer {
            id,
            journal: log.clone(),
            key,
            udp,
            commands,
            cursor: log.mark(),
        })
        .map_err(|_| anyhow::anyhow!("too many connections"))?;
    let channel = Channel::Voice(id);
    let mut queued = JoinSet::new();
    loop {
        let (msg, done) = tokio::select! {
            Some(cmd) = rx.recv() => {
                let Some(msg) = cmd.message else {
                    let _ = cmd.done.send(());
                    break;
                };
                (msg, Some(cmd.done))
            }
            Some(result) = queued.join_next() => (result?, None),
            incoming = timeout(IDLE, ws.next()) => {
                let Some(incoming) = incoming? else { break };
                let msg = incoming?;
                log.message(channel, false, &msg)?;
                if matches!(msg, Message::Close(_)) { break; }
                let Message::Text(text) = msg else { continue };
                for mut reply in replies(&text, &cfg, udp, key)? {
                    let Some(delay) = (cfg.edit)(id, &mut reply) else { continue };
                    let m = Message::text(reply.to_string());
                    ensure!(m.len() <= MAX_WS, "response too long");
                    if delay.is_zero() {
                        timeout(IO, ws.send(m.clone())).await??;
                        log.message(channel, true, &m)?;
                    } else {
                        ensure!(queued.len() < 32, "too many deferred responses");
                        queued.spawn(async move {
                            sleep(delay.min(IDLE)).await;
                            m
                        });
                    }
                }
                continue;
            }
        };
        ensure!(msg.len() <= MAX_WS, "frame too long");
        timeout(IO, ws.send(msg.clone())).await??;
        log.message(channel, true, &msg)?;
        if let Some(tx) = done {
            let _ = tx.send(());
        }
    }
    Ok(())
}

fn replies(text: &str, cfg: &Config, udp: SocketAddr, key: [u8; 32]) -> Result<Vec<Value>> {
    let v: Value = serde_json::from_str(text)?;
    Ok(match v["op"].as_u64() {
        Some(op @ (0 | 7)) => vec![
            json!({"op":8,"d":{"v":8,"heartbeat_interval":1000}}),
            if op == 0 {
                ready(udp, SSRC, &cfg.modes)
            } else {
                json!({"op":9,"d":{}})
            },
        ],
        Some(1) => vec![description(
            v["d"]["mode"].as_str().context("mode missing")?,
            key,
            cfg.dave,
        )],
        Some(3) => vec![json!({"op":6,"d":v["d"]})],
        _ => vec![],
    })
}

pub fn discovery_response(ssrc: u32, addr: SocketAddr) -> Vec<u8> {
    let mut response = vec![0; 74];
    response[..4].copy_from_slice(&[0, 2, 0, 70]);
    response[4..8].copy_from_slice(&ssrc.to_be_bytes());
    let ip = addr.ip().to_string();
    response[8..8 + ip.len()].copy_from_slice(ip.as_bytes());
    response[72..].copy_from_slice(&addr.port().to_be_bytes());
    response
}

async fn send_udp(socket: &UdpSocket, peer: SocketAddr, data: &[u8], log: &Journal) -> Result<()> {
    timeout(IO, socket.send_to(data, peer)).await??;
    log.record(
        Channel::Udp {
            local: socket.local_addr()?,
            peer,
        },
        true,
        Kind::Raw,
        Bytes::copy_from_slice(data),
    )
}

async fn datagrams(socket: Arc<UdpSocket>, cfg: Arc<Config>, log: &Journal) -> Result<()> {
    let local = socket.local_addr()?;
    let mut buf = [0; 65536];
    let mut count = 0;
    let mut pending = JoinSet::new();
    loop {
        let (n, peer) = tokio::select! {
            Some(r) = pending.join_next() => { r??; continue; }
            result = timeout(IDLE, socket.recv_from(&mut buf)) => result??,
        };
        let packet = &buf[..n];
        log.record(
            Channel::Udp { local, peer },
            false,
            Kind::Raw,
            Bytes::copy_from_slice(packet),
        )?;
        if n == 74 && packet.starts_with(&[0, 1, 0, 70]) {
            let mut response =
                discovery_response(u32::from_be_bytes(packet[4..8].try_into()?), peer);
            let delay = (cfg.discovery)(count, peer, &mut response);
            count += 1;
            if let Some(delay) = delay {
                ensure!(pending.len() < 32, "too many deferred UDP responses");
                let (s, l) = (socket.clone(), log.clone());
                pending.spawn(async move {
                    if !delay.is_zero() {
                        sleep(delay.min(IDLE)).await;
                    }
                    send_udp(&s, peer, &response, &l).await
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_rustls::rustls::server::ResolvesServerCertUsingSni;

    #[tokio::test]
    async fn discovery_on_two_addresses() -> Result<()> {
        // The test opens no TLS connection and therefore needs no CA.
        #[allow(deprecated)]
        let provider = tokio_rustls::rustls::crypto::ring::default_provider();
        let tls = ServerConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(ResolvesServerCertUsingSni::new()));
        let mut cfg = Config::new(TlsAcceptor::from(Arc::new(tls)));
        cfg.secondary_ip = Some("127.0.0.2".parse()?);
        cfg.discovery = Arc::new(|count, _, bytes| {
            if count == 0 {
                return None;
            }
            bytes.resize(if count == 1 { 73 } else { 75 }, 0);
            Some(Duration::ZERO)
        });
        let log = Journal::default();
        let mut server = Server::bind("127.0.0.1:0".parse()?, cfg, log.clone()).await?;
        let bot = UdpSocket::bind("127.0.0.1:0").await?;
        let peer = bot.local_addr()?;
        let mut request = [0; 74];
        request[..4].copy_from_slice(&[0, 1, 0, 70]);
        request[4..8].copy_from_slice(&SSRC.to_be_bytes());
        let mut cursor = 0;
        for (i, socket) in server.udp.iter().enumerate() {
            let local = socket.as_ref().context("UDP")?.local_addr()?;
            assert_eq!(local.ip().to_string(), format!("127.0.0.{}", i + 1));
            let chan = Channel::Udp { local, peer };
            for len in [0, 73, 75] {
                timeout(IO, bot.send_to(&request, local)).await??;
                let received = log.wait(&mut cursor, IO, |_| true).await?;
                assert_eq!((received.channel, received.sent), (chan, false));
                if len == 0 {
                    continue;
                }
                let mut buf = [0; 76];
                assert_eq!(timeout(IO, bot.recv_from(&mut buf)).await??, (len, local));
                let sent = log.wait(&mut cursor, IO, |_| true).await?;
                assert_eq!((sent.channel, sent.sent), (chan, true));
                assert_eq!(sent.bytes, buf[..len]);
            }
        }
        server.close_udp(1)?;
        assert!(server.datagram(1, peer, &request).await.is_err());
        server.shutdown().await;
        Ok(())
    }
}
