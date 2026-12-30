use super::*;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpSocket, TcpStream};
use tokio_rustls::rustls::pki_types::ServerName;

const PREFIX: u8 = 0;
const HTTP: u8 = 1;
const GARBAGE: u8 = 2;

trait Socket: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Socket for T {}

// Normalization limited to the preamble. Hyper remains solely responsible for HTTP framing.
struct Radio {
    socket: Box<dyn Socket>,
    state: Arc<AtomicU8>,
    pending: Bytes,
    line: Vec<u8>,
    skipped: usize,
}
impl AsyncRead for Radio {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        while this.state.load(Ordering::Acquire) == PREFIX {
            let mut raw = [0; 4096];
            let mut buf = ReadBuf::new(&mut raw);
            ready!(Pin::new(&mut this.socket).poll_read(cx, &mut buf))?;
            if buf.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
            for (i, &byte) in buf.filled().iter().enumerate() {
                this.line.push(byte);
                if this.line == b"HTTP/" || this.line == b"ICY " {
                    if this.line == b"ICY " {
                        this.line = b"HTTP/1.0 ".to_vec()
                    }
                    this.line.extend_from_slice(&buf.filled()[i + 1..]);
                    this.pending = Bytes::from(std::mem::take(&mut this.line));
                    this.state.store(HTTP, Ordering::Release);
                    this.skipped = 0;
                    break;
                }
                if byte == b'\n' {
                    this.skipped += 1;
                    this.line.clear();
                }
                if this.line.len() >= 8192 || this.skipped > 11 {
                    this.state.store(GARBAGE, Ordering::Release);
                    return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
                }
            }
        }
        if !this.pending.is_empty() {
            let n = this.pending.len().min(out.remaining());
            out.put_slice(&this.pending.split_to(n));
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.socket).poll_read(cx, out)
    }
}
impl AsyncWrite for Radio {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Key {
    pub host: String,
    pub target: SocketAddr,
    pub tls: bool,
    pub buffered_file: bool,
}

pub(super) struct Connection {
    pub key: Key,
    pub sender: http1::SendRequest<Full<Bytes>>,
    state: Arc<AtomicU8>,
    driver: tokio::task::JoinHandle<()>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}
impl Connection {
    pub async fn send(
        &mut self,
        req: hyper::Request<Full<Bytes>>,
        idle: Duration,
    ) -> Result<hyper::Response<hyper::body::Incoming>, Error> {
        self.state.store(PREFIX, Ordering::Release);
        timeout(idle, self.sender.send_request(req))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| match self.state.load(Ordering::Acquire) {
                GARBAGE => Error::Garbage,
                PREFIX if !e.is_parse() => Error::NoResponse,
                _ if e.is_incomplete_message() || e.is_closed() => Error::NoResponse,
                _ => Error::Protocol,
            })
    }

    pub async fn open(
        client: &Client,
        key: Key,
        local: Option<IpAddr>,
        deadline: Duration,
    ) -> Result<Self, Error> {
        let proxy = client.0.config.proxy.as_ref();
        let remote = proxy.map_or(key.target, |p| p.address);
        let socket = if remote.is_ipv6() {
            TcpSocket::new_v6()
        } else {
            TcpSocket::new_v4()
        }
        .map_err(|_| Error::Connect)?;
        if key.buffered_file {
            // Keep the lead in the player's reserve to see the closing earlier.
            let _ = socket.set_recv_buffer_size(16 << 10);
        }
        if let Some(ip) = local {
            if ip.is_ipv6() != remote.is_ipv6() {
                return Err(Error::NoRoute);
            }
            socket
                .bind(SocketAddr::new(ip, 0))
                .map_err(|_| Error::Bind(ip))?;
        }
        let mut tcp = timeout(deadline, socket.connect(remote))
            .await
            .map_err(|_| Error::ConnectTimeout)?
            .map_err(|_| Error::Connect)?;
        let _ = tcp.set_nodelay(true);
        let socket: Box<dyn Socket> = if key.tls {
            if let Some(proxy) = proxy {
                timeout(deadline, tunnel(&mut tcp, proxy, key.target))
                    .await
                    .map_err(|_| Error::Timeout)??;
            }
            let name = ServerName::try_from(key.host.clone()).map_err(|_| Error::Tls)?;
            Box::new(
                timeout(deadline, client.0.tls.connect(name, tcp))
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(|_| Error::Tls)?,
            )
        } else {
            Box::new(tcp)
        };
        let state = Arc::new(AtomicU8::new(PREFIX));
        let radio = Radio {
            socket,
            state: state.clone(),
            pending: Bytes::new(),
            line: vec![],
            skipped: 0,
        };
        let (sender, connection) = http1::Builder::new()
            .max_headers(100)
            .max_buf_size(64 << 10)
            .title_case_headers(true)
            .handshake(TokioIo::new(radio))
            .await
            .map_err(|_| Error::Protocol)?;
        let driver = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self {
            key,
            sender,
            state,
            driver,
        })
    }
}

// The proxy receives the checked IP, the TLS server receives the original name.
async fn tunnel(tcp: &mut TcpStream, proxy: &Proxy, target: SocketAddr) -> Result<(), Error> {
    let auth = proxy
        .authorization
        .as_ref()
        .map_or_else(String::new, |v| format!("Proxy-Authorization: {v}\r\n"));
    let request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n");
    tcp.write_all(request.as_bytes())
        .await
        .map_err(|_| Error::Connect)?;
    let mut buf = [0; 8192];
    let mut len = 0;
    while len < buf.len() {
        let n = tcp
            .read(&mut buf[len..])
            .await
            .map_err(|_| Error::Connect)?;
        if n == 0 {
            break;
        }
        len += n;
        if buf[..len].ends_with(b"\r\n\r\n") {
            if buf[..len].starts_with(b"HTTP/1.1 200 ") || buf[..len].starts_with(b"HTTP/1.0 200 ")
            {
                return Ok(());
            }
            break;
        }
    }
    Err(Error::Connect)
}
