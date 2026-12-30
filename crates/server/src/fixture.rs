//! Local HTTP doubles for the two services configured by the operator.
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{io, time::Duration};
use tokio::{
    net::TcpListener,
    sync::mpsc::{self, Receiver},
    time::timeout,
};

pub async fn stub(status: u16, reply: &'static str) -> (String, Receiver<Request<Bytes>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("port local");
    let addr = listener.local_addr().expect("local address");
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        while let Ok(Ok((socket, _))) = timeout(Duration::from_secs(5), listener.accept()).await {
            let service = service_fn(|req: Request<Incoming>| async {
                let (parts, body) = req.into_parts();
                let data = Limited::new(body, 128 * 1024)
                    .collect()
                    .await
                    .map_err(io::Error::other)?
                    .to_bytes();
                tx.try_send(Request::from_parts(parts, data))
                    .map_err(io::Error::other)?;
                Response::builder()
                    .status(status)
                    .header("connection", "close")
                    .header("content-type", "application/json")
                    .body(Full::new(Bytes::from_static(reply.as_bytes())))
                    .map_err(io::Error::other)
            });
            let conn = http1::Builder::new().serve_connection(TokioIo::new(socket), service);
            let _ = timeout(Duration::from_secs(2), conn).await;
        }
    });
    (format!("http://{addr}"), rx)
}
