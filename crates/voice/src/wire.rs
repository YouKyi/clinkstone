use crate::{Config, Error, Result, Settings};
use std::{
    io::{self, Cursor},
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpStream, UdpSocket, lookup_host},
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{
        self, DigitallySignedStruct, RootCertStore, SignatureScheme,
        client::{
            danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
            verify_server_cert_signed_by_trust_anchor,
        },
        crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
        pki_types::{CertificateDer, ServerName, UnixTime},
        server::ParsedCertificate,
    },
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        handshake::{
            client::{Response, generate_key},
            derive_accept_key,
            machine::TryParse,
        },
        http::uri::Authority,
        protocol::{
            Role, WebSocketConfig,
            frame::{
                Frame, FrameHeader,
                coding::{Control, OpCode},
            },
        },
    },
};

pub(crate) const MAX_FRAME: usize = 1_280_000;
pub(crate) const IO: Duration = Duration::from_secs(2);
const MAX_HEADERS: usize = 65_536;
const MAX_DNS: usize = 32;
const DISCOVERY_ATTEMPTS: usize = 10;
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(1);
const MAX_DISCOVERY_PACKETS: usize = 256;
pub(crate) type Socket = WebSocketStream<GatewayStream>;

// VOX-038/041. Tungstenite replaces 1014 and the reserved codes with the same
// 1002, losing the reason. Only keep the Close from before this conversion.
#[derive(Default)]
struct CloseReader {
    header: Vec<u8>,
    remaining: usize,
    closing: bool,
    payload: Vec<u8>,
}
impl CloseReader {
    fn observe(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            if self.remaining == 0 {
                if self.closing {
                    break;
                }
                self.header.push(data[0]);
                data = &data[1..];
                if let Some((header, len)) = FrameHeader::parse(&mut Cursor::new(&self.header))
                    .map_err(|_| io::ErrorKind::InvalidData)?
                {
                    self.header.clear();
                    self.closing = header.opcode == OpCode::Control(Control::Close);
                    if self.closing && len > 125 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    self.remaining =
                        usize::try_from(len).map_err(|_| io::ErrorKind::InvalidData)?;
                } else if self.header.len() >= 14 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            } else {
                let n = data.len().min(self.remaining);
                if self.closing {
                    self.payload.extend_from_slice(&data[..n]);
                }
                self.remaining -= n;
                data = &data[n..];
            }
        }
        Ok(())
    }
}
pub(crate) struct GatewayStream {
    tls: TlsStream<TcpStream>,
    close: CloseReader,
}
impl GatewayStream {
    pub fn close_payload(&self) -> &[u8] {
        &self.close.payload
    }
    // If the peer still sends a rejected frame, abandoning the socket here
    // loses the Close 4000 in a TCP reset. Bound the draining in size and time.
    pub async fn discard_rejected(&mut self) {
        let n = self.close.remaining.min(MAX_FRAME);
        if n > 0 {
            let _ = tokio::time::timeout(
                Duration::from_millis(250),
                tokio::io::copy(&mut (&mut self.tls).take(n as u64), &mut tokio::io::sink()),
            )
            .await;
        }
    }

    pub async fn echo_close(&mut self) -> io::Result<()> {
        let header = FrameHeader {
            opcode: OpCode::Control(Control::Close),
            mask: Some(rand::random()),
            ..FrameHeader::default()
        };
        let frame = Frame::from_payload(header, self.close.payload.clone().into());
        let mut reply = Vec::new();
        frame
            .format(&mut reply)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        self.tls.write_all(&reply).await?;
        self.tls.flush().await
    }
}
impl AsyncRead for GatewayStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let at = buf.filled().len();
        std::task::ready!(Pin::new(&mut self.tls).poll_read(cx, buf))?;
        Poll::Ready(self.close.observe(&buf.filled()[at..]))
    }
}
impl AsyncWrite for GatewayStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.tls).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tls).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tls).poll_shutdown(cx)
    }
}

// VOX-004. Disabling the name check changes neither the roots,
// nor the chain validation, nor the signature verification.
#[derive(Debug)]
struct ChainOnly {
    roots: Arc<RootCertStore>,
    algorithms: WebPkiSupportedAlgorithms,
}
impl ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        verify_server_cert_signed_by_trust_anchor(
            &ParsedCertificate::try_from(end)?,
            &self.roots,
            chain,
            now,
            self.algorithms.all,
        )?;
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, sig, &self.algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, sig, &self.algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

pub(crate) fn connector(config: &Config) -> Result<TlsConnector> {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let builder = rustls::ClientConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .map_err(|_| Error::Connect)?;
    let tls = if config.verify_hostname {
        builder.with_root_certificates(config.roots.clone())
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(ChainOnly {
                roots: config.roots.clone(),
                algorithms,
            }))
    }
    .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(tls)))
}

pub(crate) struct Endpoint {
    host: String,
    authority: String,
    port: u16,
    path: String,
}
impl Endpoint {
    pub fn parse(raw: &str) -> Result<Self> {
        let raw = raw.split_once("://").map_or(raw, |x| x.1);
        if raw.is_empty()
            || !raw
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"#?@\\".contains(&b))
        {
            return Err(Error::Endpoint);
        }
        let (name, path) = raw.split_once('/').unwrap_or((raw, ""));
        let authority = name.parse::<Authority>().map_err(|_| Error::Endpoint)?;
        let host = authority
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        ServerName::try_from(host.as_str()).map_err(|_| Error::Endpoint)?;
        let port = if name.len() == authority.host().len() {
            443
        } else {
            authority
                .port_u16()
                .filter(|n| *n != 0)
                .ok_or(Error::Endpoint)?
        };
        Ok(Self {
            host,
            authority: name.into(),
            port,
            path: format!("/{path}?v=8"),
        })
    }

    pub async fn open(&self, settings: &Settings) -> Result<Socket> {
        // Never let a second resolution choose the connection address.
        let mut addrs = lookup_host((&*self.host, self.port))
            .await
            .map_err(|_| Error::Connect)?;
        let mut tcp = None;
        for addr in addrs.by_ref().take(MAX_DNS) {
            if !(settings.config.allowed)(addr.ip().to_canonical()) {
                continue;
            }
            if let Ok(stream) = TcpStream::connect(addr).await {
                tcp = Some(stream);
                break;
            }
        }
        let tcp = tcp.ok_or(Error::Connect)?;
        tcp.set_nodelay(true).map_err(|_| Error::Connect)?;
        let name = ServerName::try_from(self.host.clone()).map_err(|_| Error::Endpoint)?;
        let mut tls = settings
            .tls
            .connect(name, tcp)
            .await
            .map_err(|_| Error::Connect)?;
        let key = generate_key();
        let authority = &self.authority;
        let request = format!(
            "GET {} HTTP/1.1\r\n\
             user-agent: DiscordBot (https://github.com/KyokoBot/koe, 3.2.0)\r\n\
             host: {authority}\r\n\
             upgrade: websocket\r\n\
             connection: upgrade\r\n\
             sec-websocket-key: {key}\r\n\
             origin: https://{authority}\r\n\
             sec-websocket-version: 13\r\n\r\n",
            self.path
        );
        tls.write_all(request.as_bytes())
            .await
            .map_err(|_| Error::Connect)?;
        tls.flush().await.map_err(|_| Error::Connect)?;
        let mut head = Vec::new();
        // The first frame can follow the 101 in the same TLS record.
        while head.len() < MAX_HEADERS {
            head.push(tls.read_u8().await.map_err(|_| Error::Connect)?);
            if head.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        validate_upgrade(&head, &key)?;
        let limits = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(0)
            .max_frame_size(Some(MAX_FRAME))
            .max_message_size(Some(MAX_FRAME))
            .max_write_buffer_size(MAX_FRAME * 2);
        Ok(WebSocketStream::from_raw_socket(
            GatewayStream {
                tls,
                close: CloseReader::default(),
            },
            Role::Client,
            Some(limits),
        )
        .await)
    }
}

fn validate_upgrade(head: &[u8], key: &str) -> Result<()> {
    if head.len() > MAX_HEADERS {
        return Err(Error::Connect);
    }
    let (_, reply) = Response::try_parse(head)
        .map_err(|_| Error::Connect)?
        .ok_or(Error::Connect)?;
    let h = reply.headers();
    let has = |field: &str, value: &str| {
        h.get(field)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.split(',').any(|p| p.trim().eq_ignore_ascii_case(value)))
    };
    if reply.status() != 101
        || !has("upgrade", "websocket")
        || !has("connection", "upgrade")
        || h.contains_key("sec-websocket-protocol")
        || h.contains_key("sec-websocket-extensions")
        || !h
            .get("sec-websocket-accept")
            .is_some_and(|a| a == derive_accept_key(key.as_bytes()).as_str())
    {
        return Err(Error::Connect);
    }

    Ok(())
}

pub(crate) struct Discovered {
    pub external: SocketAddr,
    pub socket: Arc<std::net::UdpSocket>,
    pub mode: String,
}

pub(crate) fn discovery_response(bytes: &[u8]) -> Option<SocketAddr> {
    if bytes.len() != 74 {
        return None;
    }
    let host = &bytes[8..72];
    let end = host.iter().position(|b| *b == 0)?;
    let ip = std::str::from_utf8(&host[..end]).ok()?.parse().ok()?;
    Some(SocketAddr::new(
        ip,
        u16::from_be_bytes([bytes[72], bytes[73]]),
    ))
}

pub(crate) async fn discover(
    remote: SocketAddr,
    ssrc: u32,
    mode: String,
) -> std::io::Result<Option<Discovered>> {
    use socket2::{Domain, Socket, Type};
    let raw = Socket::new(Domain::for_address(remote), Type::DGRAM, None)?;
    raw.set_nonblocking(true)?;
    raw.set_reuse_address(true)?;
    if remote.is_ipv4() {
        raw.set_tos_v4(0x18)?;
    }
    let udp = UdpSocket::from_std(raw.into())?;
    timeout(IO, udp.connect(remote)).await??;
    let mut query = [0; 74];
    query[..4].copy_from_slice(&[0, 1, 0, 70]);
    query[4..8].copy_from_slice(&ssrc.to_be_bytes());
    let mut response = [0u8; 75];
    let mut next = Instant::now();
    for _ in 0..DISCOVERY_ATTEMPTS {
        next += DISCOVERY_INTERVAL;
        let _ = timeout_at(next, udp.send(&query)).await;
        for _ in 0..MAX_DISCOVERY_PACKETS {
            let Ok(Ok(n)) = timeout_at(next, udp.recv(&mut response)).await else {
                break;
            };
            if let Some(external) = discovery_response(&response[..n]) {
                let socket = udp.into_std()?;
                // RTP-070. After discovery this socket is no longer read. The
                // kernel imposes its minimum, even in the presence of incoming audio.
                socket2::SockRef::from(&socket).set_recv_buffer_size(0)?;
                return Ok(Some(Discovered {
                    external,
                    socket: Arc::new(socket),
                    mode,
                }));
            }
        }
        tokio::time::sleep_until(next).await;
    }
    Ok(None)
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(kind: u8, data: &[u8]) {
    use tokio_tungstenite::tungstenite::{Message, WebSocket};
    match kind % 4 {
        0 => {
            let _ = discovery_response(data);
        }
        1 => {
            let _ = validate_upgrade(data, "dGhlIHNhbXBsZSBub25jZQ==");
        }
        2 => {
            if let Ok(e) = std::str::from_utf8(data)
                .map_err(|_| ())
                .and_then(|s| Endpoint::parse(s).map_err(|_| ()))
            {
                assert!(e.port != 0 && !e.host.is_empty() && !e.path.contains(['\r', '\n', ' ']));
            }
        }
        _ => {
            // Both readers see the same bytes and must find the same Close.
            let mut close = CloseReader::default();
            let mut ok = true;
            for part in data.chunks(7) {
                ok = ok && close.observe(part).is_ok();
            }
            assert!(close.header.len() <= 14 && close.payload.len() <= 125);
            let limits = WebSocketConfig::default()
                .read_buffer_size(8192)
                .max_frame_size(Some(MAX_FRAME))
                .max_message_size(Some(MAX_FRAME));
            struct Wire<'a>(&'a [u8]);
            impl io::Read for Wire<'_> {
                fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                    io::Read::read(&mut self.0, out)
                }
            }
            impl io::Write for Wire<'_> {
                fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                    Ok(data.len())
                }
                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let mut ws = WebSocket::from_raw_socket(Wire(data), Role::Client, Some(limits));
            while let Ok(message) = ws.read() {
                if let Message::Close(Some(frame)) = message {
                    assert!(ok && close.payload.len() >= 2);
                    assert!(
                        close.payload[2..] == *frame.reason.as_bytes()
                            || frame.reason.is_empty()
                            || u16::from(frame.code) == 1002
                    );
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn minimum_receive_buffer_after_discovery() -> anyhow::Result<()> {
        let server = UdpSocket::bind("127.0.0.1:0").await?;
        let addr = server.local_addr()?;
        let reply = async {
            let mut query = [0; 74];
            let (_, peer) = timeout(IO, server.recv_from(&mut query)).await??;
            server
                .send_to(&fake_discord::discovery_response(123, peer), peer)
                .await?;
            Ok::<_, anyhow::Error>(())
        };
        let (found, sent) = tokio::join!(discover(addr, 123, String::new()), reply);
        sent?;
        let socket = found?.ok_or(Error::Connect)?.socket;
        let reference = socket2::SockRef::from(&server);
        reference.set_recv_buffer_size(0)?;
        assert_eq!(
            socket2::SockRef::from(&*socket).recv_buffer_size()?,
            reference.recv_buffer_size()?
        );
        Ok(())
    }

    #[test]
    fn endpoints() -> Result<()> {
        for (raw, port, path) in [
            ("voice.test", 443, "/?v=8"),
            ("ws://voice.test:80/stream", 80, "/stream?v=8"),
            ("[::1]:2100/a/b", 2100, "/a/b?v=8"),
        ] {
            let e = Endpoint::parse(raw)?;
            assert_eq!(e.port, port);
            assert_eq!(e.path, path);
        }
        for raw in [
            "",
            "void host",
            ":80",
            "wss://",
            "test:65536",
            "host:0",
            "a@b",
            "v.test/path\r\nX-Header:a",
            "v.test/?x",
            "v.test#f",
        ] {
            assert!(Endpoint::parse(raw).is_err(), "endpoint accepted");
        }
        Ok(())
    }

    #[test]
    fn mutations() -> Result<()> {
        let key = generate_key();
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            derive_accept_key(key.as_bytes())
        );
        validate_upgrade(reply.as_bytes(), &key)?;
        assert!(validate_upgrade(reply.as_bytes(), "other").is_err());
        let addr = SocketAddr::from(([192, 0, 2, 1], 8080));
        let udp = fake_discord::discovery_response(123, addr);
        assert_eq!(discovery_response(&udp), Some(addr));
        let ws = [0x81, 1, b'1', 0x89, 0, 0x88, 4, 0x03, 0xf6, b'o', b'k'];
        for split in 0..=ws.len() {
            let mut reader = CloseReader::default();
            reader.observe(&ws[..split]).map_err(|_| Error::Protocol)?;
            reader.observe(&ws[split..]).map_err(|_| Error::Protocol)?;
            assert_eq!(reader.payload, ws[7..]);
        }
        for sample in [reply.as_bytes(), udp.as_slice(), &ws] {
            for i in 0..sample.len() {
                let mut bytes = sample.to_vec();
                bytes[i] ^= 0xff;
                for data in [&sample[..i], bytes.as_slice()] {
                    let _ = validate_upgrade(data, &key);
                    let _ = discovery_response(data);
                    let mut reader = CloseReader::default();
                    let _ = reader.observe(data);
                    assert!(reader.header.len() <= 14 && reader.payload.len() <= 125);
                }
            }
        }
        Ok(())
    }
}
