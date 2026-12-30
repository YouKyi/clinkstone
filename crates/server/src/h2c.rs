//! Cleartext HTTP/2, either directly or after an HTTP/1.1 negotiation.
use crate::{
    App, HEADER_TIMEOUT, MAX_HEADERS,
    api::{self, Reply},
    seats::Seat,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hyper::{
    Request, Version,
    body::Incoming,
    header::{self, HeaderValue},
    service::service_fn,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
};
use std::{
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{self, AsyncReadExt},
    net::TcpStream,
    sync::Notify,
    time::timeout,
};

const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const MAX_STREAMS: u32 = 64;
const MAX_SETTINGS: usize = 16 * 1024;
fn builder() -> Builder<TokioExecutor> {
    let mut b = Builder::new(TokioExecutor::new());
    b.http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_buf_size(MAX_HEADERS);
    b.http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(Duration::from_secs(30))
        .keep_alive_timeout(HEADER_TIMEOUT)
        .max_concurrent_streams(MAX_STREAMS)
        .max_header_list_size(MAX_HEADERS as u32)
        .max_send_buf_size(256 * 1024);
    b
}
pub async fn serve(socket: TcpStream, remote: SocketAddr, app: Arc<App>, seat: Arc<Seat>) {
    let first = Arc::new(Notify::new());
    let signal = first.clone();
    let service = service_fn(move |req| {
        signal.notify_one();
        dispatch(req, remote, app.clone(), seat.clone())
    });
    let b = builder();
    let conn = b.serve_connection_with_upgrades(TokioIo::new(socket), service);
    tokio::pin!(conn);
    // Preface detection precedes Hyper's HTTP/1 timer.
    tokio::select! {
        _ = &mut conn => (),
        _ = first.notified() => {let _ = conn.await;}
        _ = tokio::time::sleep(HEADER_TIMEOUT) => (),
    }
}

async fn dispatch(
    mut req: Request<Incoming>,
    remote: SocketAddr,
    app: Arc<App>,
    seat: Arc<Seat>,
) -> Result<Reply, Infallible> {
    if req.version() != Version::HTTP_11
        || !req
            .headers()
            .get(header::UPGRADE)
            .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"h2c"))
    {
        return api::handle(app, remote, seat, req).await;
    }
    let mut values = req.headers().get_all("http2-settings").iter();
    let Some(mut settings) = values
        .next()
        .and_then(|s| URL_SAFE_NO_PAD.decode(s.as_bytes()).ok())
        .filter(|s| s.len() <= MAX_SETTINGS && s.len() % 6 == 0 && values.next().is_none())
    else {
        return Ok(api::empty(400));
    };
    let upgrade = hyper::upgrade::on(&mut req);
    let response = api::handle(app.clone(), remote, seat.clone(), req).await?;
    tokio::spawn(async move {
        let Ok(Ok(stream)) = timeout(HEADER_TIMEOUT, upgrade).await else {
            return;
        };
        let mut io = TokioIo::new(stream);
        // The 101 already acknowledges HTTP2-Settings. Merging with the first frame
        // avoids the second ACK, which nghttp2 rejects (RFC 7540 §3.2.1).
        let initial = async {
            let mut first = [0; 33];
            io.read_exact(&mut first).await?;
            let size = u32::from_be_bytes([0, first[24], first[25], first[26]]) as usize;
            if first[..24] != *PREFACE
                || first[27..] != [4, 0, 0, 0, 0, 0]
                || !size.is_multiple_of(6)
                || size + settings.len() > MAX_SETTINGS
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let start = settings.len();
            settings.resize(start + size, 0);
            io.read_exact(&mut settings[start..]).await
        };
        if !matches!(timeout(HEADER_TIMEOUT, initial).await, Ok(Ok(_))) {
            return;
        }
        // RFC 7540 §3.2. The HTTP/1 request becomes stream 1, already handled above.
        // Hyper only knows the direct startup. We present it with the SETTINGS of the
        // HTTP2-Settings field and a static block without modifying the peer's HPACK dynamic table.
        let mut prefix = PREFACE.to_vec();
        prefix.extend_from_slice(&(settings.len() as u32).to_be_bytes()[1..]);
        prefix.extend_from_slice(&[4, 0, 0, 0, 0, 0]);
        prefix.extend_from_slice(&settings);
        const STREAM_ONE: &[u8] = b"\x82\x86\x84\x01\x09localhost";
        prefix.extend_from_slice(&[0, 0, STREAM_ONE.len() as u8, 1, 5, 0, 0, 0, 1]);
        prefix.extend_from_slice(STREAM_ONE);
        let (reader, writer) = io::split(io);
        let io = io::join(std::io::Cursor::new(prefix).chain(reader), writer);
        let first = Mutex::new(Some(response));
        let own = seat.clone();
        let service = service_fn(move |req| {
            let response = first.lock().ok().and_then(|mut r| r.take());
            let app = app.clone();
            let seat = seat.clone();
            async move {
                match response {
                    Some(r) => Ok(r),
                    None => api::handle(app, remote, seat, req).await,
                }
            }
        });
        let b = builder().http2_only();
        own.hold(b.serve_connection(TokioIo::new(io), service))
            .await;
    });
    let mut switching = api::empty(101);
    switching
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    switching
        .headers_mut()
        .insert(header::UPGRADE, HeaderValue::from_static("h2c"));
    Ok(switching)
}
