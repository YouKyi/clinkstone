use super::*;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

const S: &str = "/v4/sessions/{id}";
const P: &str = "/v4/sessions/{id}/players";
const G: &str = "/v4/sessions/{id}/players/123";
const BAD: &str = "/v4/sessions/absent/players/123";

impl Client {
    pub async fn scenario(&mut self, profile: &str) -> Result<()> {
        self.rest("SRV-001 SRV-002 INF-001 CFG-005", "GET", "/version", "")
            .await?;
        self.rest(
            "INF-002 INF-003 INF-004 CFG-001 CFG-007 CFG-008",
            "GET",
            "/v4/info",
            "",
        )
        .await?;
        match profile {
            "h2" | "h2-off" => return timeout(WAIT, self.http2(profile == "h2")).await?,
            "metrics" | "metrics-default" | "metrics-off" => return self.metrics(profile).await,
            "logs" | "logs-all" | "logs-min" | "logs-off" | "logs-level" => {
                self.rest(
                    "LOG-001",
                    "PATCH",
                    "/v4/sessions/fake?test=1",
                    r#"{"volume":123,"paused":true}"#,
                )
                .await?;
                for method in ["no GET", "wrong GET"] {
                    self.rest("AUT-004", method, "/version", "").await?;
                }
                return Ok(());
            }
            "lifetime" => return self.lifetime().await,
            "tracks" => return self.tracks().await,
            "defaults" => return Ok(()),
            "filters" => {
                self.rest("AUT-002", "no GET", "/version", "").await?;
                self.rest("CFG-002 CFG-003 CFG-004 CFG-008", "GET", "/v4/info", "")
                    .await?;
                let _ws = self.open("WSK-001", "normal").await?;
                self.validation().await?;
                return Ok(());
            }
            "api" => (),
            _ => return Err("unknown profile".into()),
        }
        for (ids, m, p, b) in [
            ("AUT-001", "no GET", "/version", ""),
            ("AUT-001", "wrong GET", "/version", ""),
            ("AUT-001", "no GET", "/", ""),
            ("AUT-001", "no GET", "/v3/websocket", ""),
            ("SRV-003 SRV-005", "no GET", "/unknown?a=b", ""),
            ("SRV-005", "GET", "/unknown", ""),
            ("SRV-004", "GET", "/unknown?trace=true", ""),
            ("SRV-006", "GET", "/v4/info/", ""),
            ("SRV-007", "POST", "/v4/info", ""),
            ("SRV-008", "OPTIONS", "/v4/info", ""),
            ("SRV-008", "HEAD", "/v4/info", ""),
            ("SRV-008", "HEAD", "/version", ""),
            ("SRV-014", "GET", "/", ""),
            ("SRV-014", "GET", "/v3/websocket", ""),
            ("SRV-015 AUT-002", "no GET", "/error", ""),
            ("WSK-007", "GET", "/v4/websocket", ""),
            ("WSK-007", "no GET", "/v4/websocket", ""),
            ("WSK-007", "wrong GET", "/v4/websocket", ""),
            ("INF-005 INF-006 INF-008", "GET", "/v4/stats", ""),
            ("SRV-011", "GET", "/v4/loadtracks", ""),
            ("CHG-001", "GET", "/v4/loadtracks?identifier=", ""),
            ("CHG-001", "GET", "/v4/loadtracks?identifier=none", ""),
            ("CHG-009 TRK-028", "GET", "/v4/decodetrack", ""),
            (
                "CHG-009 TRK-026 SRV-012",
                "GET",
                "/v4/decodetrack?encodedTrack=x-y",
                "",
            ),
            ("CHG-009 TRK-024", "GET", "/v4/decodetrack?track=QUJD", ""),
            ("CHG-010 TRK-028", "POST", "/v4/decodetracks", "[]"),
            ("CHG-010", "POST", "/v4/decodetracks", r#"["xx"]"#),
            ("SRV-009", "POST", "/v4/decodetracks", "{"),
            ("SRV-009", "POST", "/v4/decodetracks", "{}"),
            ("SRV-009", "POST", "/v4/decodetracks", "[null]"),
            ("SRV-010", "POST", "/v4/decodetracks", "text/plain"),
            ("SES-003", "GET", "/v4/sessions/absent/players", ""),
            ("SES-003", "PATCH", "/v4/sessions/absent", "{}"),
            ("SES-003", "GET", BAD, ""),
            ("SES-003", "DELETE", BAD, ""),
            ("SES-003", "PATCH", BAD, "{}"),
            (
                "SRV-009",
                "PATCH",
                "/v4/sessions/absent",
                r#"{"resuming":"x"}"#,
            ),
            ("JOU-002", "PATCH", "/v4/sessions/absent/players/x", "{}"),
            ("SRV-004 SRV-011", "GET", "/v4/loadtracks?trace=true", ""),
            (
                "SRV-004 SES-003",
                "GET",
                "/v4/sessions/absent/players?trace=true",
                "",
            ),
            ("SRV-004 SRV-007", "POST", "/v4/info?trace=true", ""),
            (
                "SRV-004 SRV-012",
                "GET",
                "/v4/decodetrack?track=QUJD&trace=true",
                "",
            ),
            (
                "SRV-004 CHG-009",
                "GET",
                "/v4/decodetrack?track=a-b&trace=true",
                "",
            ),
            (
                "SRV-009 SRV-004",
                "PATCH",
                "/v4/sessions/absent?trace=true",
                "{",
            ),
            ("SRV-008", "OPTIONS", "/v4/sessions/absent/players/123", ""),
            ("SRV-007", "POST", "/v4/sessions/absent/players/123", ""),
            ("RTE-001", "GET", "/v4/routeplanner/status", ""),
            ("RTE-003 RTE-004", "POST", "/v4/routeplanner/free/all", ""),
            (
                "RTE-002 RTE-004",
                "POST",
                "/v4/routeplanner/free/address",
                r#"{"address":"1.2.3.4"}"#,
            ),
            ("RTE-002", "POST", "/v4/routeplanner/free/address", "{}"),
        ] {
            self.rest(ids, m, p, b).await?
        }
        self.decode("TRK-019 CHG-009", tracks::examples()?[3])
            .await?;
        for (ids, case) in [
            ("AUT-003", "no auth"),
            ("AUT-003", "wrong"),
            ("WSK-002", "no user"),
            ("WSK-002", "empty"),
            ("WSK-002", "zero"),
            ("WSK-005", "origin"),
        ] {
            self.ws(ids, case).await?;
        }
        let mut invalid = self.ws("WSK-003", "text").await?.ok_or("101 missing")?;
        self.record("WSK-003", "close", read(&mut invalid).await?)?;
        drop(self.open("WSK-001", "no client").await?);
        drop(self.open("SES-007", "unknown").await?);
        let mut ws = self.open("WSK-004 WSK-006", "compression").await?;
        timeout(WAIT, ws.send(Message::text("ignored"))).await??;
        self.ping(&mut ws).await?;
        self.rest("JOU-001", "GET", P, "").await?;
        self.rest("JOU-002", "GET", G, "").await?;
        self.rest("JOU-003", "DELETE", G, "").await?;
        self.validation().await?;
        self.rest("JOU-005", "GET", G, "").await?;
        self.rest("JOU-004 JOU-005", "PATCH", G, "{}").await?;
        self.rest("JOU-001", "GET", P, "").await?;
        for (ids, b) in [
            (
                "JOU-007",
                r#"{"voice":{"token":"t","endpoint":"127.0.0.1:1","sessionId":"s","channelId":null}}"#,
            ),
            (
                "JOU-007",
                r#"{"voice":{"token":"t","endpoint":"127.0.0.1:1","sessionId":"s","channelId":"bogus"}}"#,
            ),
            ("JOU-009", r#"{"volume":-1}"#),
            ("JOU-009", r#"{"volume":1001}"#),
            ("SRV-013", r#"{"volume":"50","ignored":true}"#),
            ("SRV-013", r#"{"volume":50.5}"#),
            ("SRV-013", r#"{"paused":null}"#),
            (
                "JOU-008",
                r#"{"paused":true,"position":1000,"endTime":null}"#,
            ),
            ("SRV-013", r#"{"volume":50.0}"#),
            ("SRV-013", r#"{"volume":1e2}"#),
            ("SRV-013", r#"{"paused":"true"}"#),
            ("SRV-013", r#"{"volume":2147483648}"#),
            ("SRV-013", r#"{"position":null}"#),
            ("SRV-013", r#"{"track":null}"#),
            ("JOU-018", r#"{"track":{"userData":null}}"#),
            ("JOU-018", r#"{"track":{"userData":[]}}"#),
            ("JOU-016", r#"{"track":{"encoded":123}}"#),
            ("JOU-021", r#"{"identifier":null}"#),
            ("JOU-018", r#"{"track":{"userData":{}}}"#),
            ("JOU-018", r#"{"track":{"userData":1}}"#),
            ("JOU-016", r#"{"track":{"encoded":null}}"#),
            ("JOU-016", r#"{"track":{"encoded":"invalide"}}"#),
            ("JOU-021", r#"{"encodedTrack":null}"#),
            ("JOU-021", r#"{"encodedTrack":"a-b"}"#),
            ("JOU-021", r#"{"identifier":"rien"}"#),
            (
                "JOU-008",
                r#"{"track":{"identifier":"rien"},"paused":true,"volume":24}"#,
            ),
        ] {
            self.rest(ids, "PATCH", G, b).await?
        }
        self.rest("JOU-008", "GET", G, "").await?;
        for f in [
            json!({"volume":6}),
            json!({"equalizer":[{"band":0,"gain":9},{"band":2}]}),
            json!({"karaoke":{},"vibrato":{},"tremolo":{},"timescale":{"speed":1.2}}),
            json!({"rotation":{},"distortion":{},"channelMix":{},"lowPass":{}}),
            json!({"karaoke":null,"pluginFilters":{"x":1}}),
            json!({}),
        ] {
            self.rest(
                "JOU-013 JOU-014",
                "PATCH",
                G,
                &json!({"filters":f}).to_string(),
            )
            .await?;
            self.record("JOU-013 EVT-007", "filters", read(&mut ws).await?)?;
        }
        for b in [
            r#"{"filters":{"volume":null}}"#,
            r#"{"filters":{"equalizer":null}}"#,
            r#"{"filters":{"equalizer":[{}]}}"#,
            r#"{"filters":{"timescale":{"speed":null}}}"#,
            r#"{"filters":{"pluginFilters":null}}"#,
        ] {
            self.rest("JOU-014 SRV-009", "PATCH", G, b).await?;
        }
        self.rest(
            "JOU-014",
            "PATCH",
            G,
            r#"{"filters":{"equalizer":[{"band":15,"gain":0.2}]}}"#,
        )
        .await?;
        self.rest("JOU-014", "GET", G, "").await?;
        self.rest("JOU-003", "DELETE", G, "").await?;
        self.rest("JOU-007 JOU-008","PATCH",G,r#"{"voice":{"token":"t","endpoint":"127.0.0.1:1","sessionId":"s","channelId":"5"},"volume":17,"paused":true}"#).await?;
        self.rest("JOU-007 JOU-008", "GET", G, "").await?;
        self.rest("INF-006", "GET", "/v4/stats", "").await?;
        for b in [
            "{}",
            r#"{"timeout":null}"#,
            r#"{"resuming":null}"#,
            r#"{"timeout":"4","resuming":"true"}"#,
            r#"{"resuming":false}"#,
            r#"{"timeout":-1}"#,
            r#"{"resuming":true,"timeout":0}"#,
            "{}",
            r#"{"timeout":2}"#,
        ] {
            self.rest("SES-001 SES-002", "PATCH", S, b).await?;
        }
        drop(ws);
        sleep(Duration::from_millis(200)).await;
        self.rest("SES-003 SES-005", "GET", P, "").await?;
        self.rest("SES-003", "PATCH", G, "{}").await?;
        self.rest("INF-006", "GET", "/v4/stats", "").await?;
        let mut resumed = self.open("WSK-004 SES-006", "resume").await?;
        self.record("SES-006", "resumed player", read(&mut resumed).await?)?;
        self.ping(&mut resumed).await?;
        drop(self.open_active("SES-007", &mut resumed).await?);
        self.rest("SES-006 SES-007", "GET", P, "").await?;
        drop(resumed);
        sleep(Duration::from_millis(2300)).await;
        let mut expired = self.open("SES-007", "expired").await?;
        timeout(
            WAIT,
            expired.send(Message::Close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: "".into(),
            }))),
        )
        .await??;
        self.record("WSK-010", "normal close", read(&mut expired).await?)?;
        sleep(Duration::from_millis(150)).await;
        self.rest("SES-004", "GET", P, "").await?;
        Ok(())
    }
    // SES-007 assumes the connection is alive. Without reading, Tungstenite
    // would not answer the ping and we would exercise SES-007a instead.
    async fn open_active(&mut self, ids: &'static str, current: &mut Socket) -> Result<Socket> {
        let mut opening = std::pin::pin!(self.open(ids, "active"));
        loop {
            tokio::select! {
                result = &mut opening => return result,
                frame = current.next() => match frame.ok_or("active link closed")?? {
                    Message::Ping(_) => timeout(WAIT, current.flush()).await??,
                    Message::Text(_) => (),
                    _ => return Err("unexpected frame on the active link".into()),
                }
            }
        }
    }

    async fn lifetime(&mut self) -> Result<()> {
        let mut session = self.open("WSK-001", "normal").await?;
        self.rest("SES-005", "PATCH", S, r#"{"timeout":90,"resuming":true}"#)
            .await?;
        self.rest("JOU-005", "PATCH", G, "{}").await?;
        let mut observer = self.open_active("SES-007 INF-006", &mut session).await?;
        drop(session);
        let start = tokio::time::Instant::now();
        let next = timeout(Duration::from_secs(68), observer.next())
            .await?
            .ok_or("periodic stats missing")??;
        if start.elapsed() < Duration::from_secs(54) {
            return Err("stats too early".into());
        }
        let stats: Value = serde_json::from_str(next.to_text()?)?;
        if stats["op"] != "stats" || stats["players"] != 0 {
            return Err("paused session counter".into());
        }
        self.record("WSK-009 INF-006", "minute", stats)?;
        let mut resumed = self.open("SES-005 SES-006", "resume").await?;
        self.record(
            "SES-005 SES-006",
            "pending stats",
            read(&mut resumed).await?,
        )?;
        self.record("SES-006", "resumed player", read(&mut resumed).await?)?;
        self.ping(&mut resumed).await?;
        // The launcher signals the two servers only after receiving both markers.
        println!("WSK-012 ready");
        for ws in [&mut observer, &mut resumed] {
            let frame = read(ws).await?;
            if frame["close"] != 1001 {
                return Err(format!("WSK-012 unexpected close: {frame}").into());
            }
            self.record("WSK-012", "shutdown", frame)?;
        }
        Ok(())
    }
    async fn ping(&mut self, ws: &mut Socket) -> Result<()> {
        timeout(WAIT, ws.send(Message::Ping(Bytes::from_static(b"ping")))).await??;
        self.record("WSK-010", "pong", read(ws).await?)
    }
    async fn validation(&mut self) -> Result<()> {
        // Eliminate one error at a time, before and then after the session lookup.
        let mut body = json!({"track":{},"encodedTrack":null,"identifier":"x","filters":{"channelMix":{},"karaoke":null},"voice":{"token":"","endpoint":"","sessionId":"","channelId":""},"endTime":0,"volume":1.5});
        for field in [
            "volume",
            "track",
            "identifier",
            "filters",
            "voice",
            "endTime",
        ] {
            for path in [BAD, G] {
                self.rest("SRV-009 SES-003 JOU-006", "PATCH", path, &body.to_string())
                    .await?
            }
            body.as_object_mut().ok_or("fixture")?.shift_remove(field);
        }
        for b in [
            r#"{"voice":{"token":"t"}}"#,
            r#"{"voice":{"token":"t","endpoint":"e","sessionId":"s"}}"#,
            r#"{"track":{"encoded":null,"identifier":"x"}}"#,
            r#"{"endTime":-1}"#,
            "{",
        ] {
            for p in [BAD, G] {
                self.rest("SRV-009 SES-003 JOU-006 JOU-007", "PATCH", p, b)
                    .await?
            }
        }
        Ok(())
    }
}
