use super::*;
use hyper::{Version, client::conn::http2};
use hyper_util::rt::TokioExecutor;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

impl Client {
    async fn upgrade_http2(&mut self, active: bool) -> Result<()> {
        let stream = TcpStream::connect(&self.host).await?;
        let (mut client, conn) = http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            let _ = timeout(WAIT, conn.with_upgrades()).await;
        });
        let req = Request::builder()
            .uri("/version")
            .header("host", &self.host)
            .header("authorization", &self.password)
            .header("connection", "Upgrade, HTTP2-Settings")
            .header("upgrade", "h2c")
            .header("http2-settings", "AAMAAABk")
            .body(Full::new(Bytes::new()))?;
        let res = client.send_request(req).await?;
        let status = res.status().as_u16();
        if !active {
            if status != 200 {
                return Err("HTTP/1.1 response expected".into());
            }
            return self.record("SRV-016", "h2c disabled", json!(status));
        }
        if status != 101 || res.headers().get("upgrade").is_none_or(|v| v != "h2c") {
            return Err("h2c negotiation rejected".into());
        }
        let mut io = TokioIo::new(hyper::upgrade::on(res).await?);
        // The 101 acknowledges HTTP2-Settings. Only the next frame still calls for an ACK.
        io.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0")
            .await?;
        io.write_all(&[0, 0, 8, 6, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8])
            .await?;
        let mut ack = 0;
        let mut done = false;
        let mut pong = false;
        let mut data = Vec::new();
        for _ in 0..16 {
            let mut h = [0; 9];
            io.read_exact(&mut h).await?;
            let n = u32::from_be_bytes([0, h[0], h[1], h[2]]) as usize;
            if n > 16384 {
                return Err("h2c frame too long".into());
            }
            let mut payload = vec![0; n];
            io.read_exact(&mut payload).await?;
            if h[3] == 4 {
                if h[4] & 1 == 0 {
                    io.write_all(&[0, 0, 0, 4, 1, 0, 0, 0, 0]).await?;
                } else {
                    ack += 1;
                }
            }
            if h[3] == 0 && h[5..] == [0, 0, 0, 1] {
                data.extend_from_slice(&payload);
                done |= h[4] & 1 != 0;
            }
            if h[3] == 6 && h[4] & 1 != 0 && payload == [1, 2, 3, 4, 5, 6, 7, 8] {
                pong = true;
            }
            if done && pong && ack > 0 {
                break;
            }
        }
        if !done || !pong || ack != 1 || data != b"4.3.0" {
            return Err(format!(
                "Incorrect h2c stream (ACK={ack}, FIN={done}, PONG={pong}, size={})",
                data.len()
            )
            .into());
        }
        self.record(
            "SRV-016",
            "h2c negotiation and stream 1",
            json!([status, ack, data]),
        )
    }
    pub async fn http2(&mut self, active: bool) -> Result<()> {
        self.upgrade_http2(active).await?;
        let stream = TcpStream::connect(&self.host).await?;
        let (mut client, conn) =
            http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            let _ = timeout(WAIT, conn).await;
        });
        for (method, path, auth, body) in [
            ("GET", "/version", true, ""),
            ("GET", "/version", false, ""),
            ("PATCH", "/v4/sessions/absent", true, "{}"),
            ("GET", "/v4/info", true, ""),
        ] {
            let mut r = Request::builder()
                .method(method)
                .version(Version::HTTP_2)
                .uri(format!("http://{}{path}", self.host));
            if auth {
                r = r.header("authorization", &self.password);
            }
            if !body.is_empty() {
                r = r.header("content-type", "application/json");
            }
            let res = client
                .send_request(r.body(Full::new(Bytes::from_static(body.as_bytes())))?)
                .await;
            if !active {
                if res.is_ok() {
                    return Err("HTTP/2 accepted although disabled".into());
                }
                return self.record("SRV-016", "HTTP/2 disabled", json!(false));
            }
            let res = res?;
            if res.version() != Version::HTTP_2 {
                return Err("HTTP/2 expected".into());
            }
            let status = res.status().as_u16();
            let headers = compare::headers(status, res.headers(), self.native)?;
            let raw = Limited::new(res.into_body(), LIMIT)
                .collect()
                .await?
                .to_bytes();
            let content = if headers["content-type"] == "application/json" {
                serde_json::from_slice(&raw)?
            } else {
                json!(std::str::from_utf8(&raw)?)
            };
            self.record(
                "SRV-016",
                &format!("h2 {method} {path}"),
                json!({"status":status,"headers":headers,"body":content}),
            )?;
        }
        Ok(())
    }
}
