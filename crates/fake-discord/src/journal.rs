use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{sync::watch, time::timeout};
use tokio_tungstenite::tungstenite::{Bytes, Message};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    UdpError,
    Tls(usize),
    Upgrade(usize),
    Voice(usize),
    Udp { local: SocketAddr, peer: SocketAddr },
    Track,
    Client,
    Rest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Raw,
    Text,
    Binary,
    Ping,
    Pong,
    Close,
    End,
    Error,
}

/// The WebSocket bytes are those of the payload, after unmasking and before decoding.
#[derive(Clone)]
pub struct Entry {
    pub at: Duration,
    pub channel: Channel,
    /// True for messages sent by the bench (simulated client included).
    pub sent: bool,
    pub kind: Kind,
    pub bytes: Bytes,
}

impl Entry {
    pub fn json(&self) -> Option<Value> {
        (self.kind == Kind::Text).then(|| serde_json::from_slice(&self.bytes).ok())?
    }

    pub fn op(&self) -> Option<u8> {
        match self.kind {
            Kind::Text => self.json()?["op"].as_u64()?.try_into().ok(),
            Kind::Binary => self.bytes.get(if self.sent { 2 } else { 0 }).copied(),
            _ => None,
        }
    }

    pub fn rtp(&self) -> bool {
        !self.sent
            && matches!(self.channel, Channel::Udp { .. })
            && !self.bytes.starts_with(&[0, 1])
    }

    /// MLS payloads are verified by the member. Only the envelope, the proposal
    /// type and the transition number are stable between two groups.
    pub fn neutral(&self) -> Result<Value> {
        if self.kind == Kind::Binary {
            let op = self
                .op()
                .ok_or_else(|| anyhow::anyhow!("truncated binary envelope"))?;
            let mut v = json!({"op":op});
            let body = if self.sent {
                v["seq"] = json!(u16::from_be_bytes(self.bytes[..2].try_into()?));
                &self.bytes[3..]
            } else {
                &self.bytes[1..]
            };
            match op {
                27 => v["operation"] = json!(body.first()),
                29 | 30 => {
                    ensure!(body.len() >= 2, "truncated transition");
                    v["transition_id"] = json!(u16::from_be_bytes(body[..2].try_into()?));
                }
                25 | 26 | 28 => v["empty"] = json!(body.is_empty()),
                _ => v["data"] = json!(body),
            }
            return Ok(v);
        }
        let Some(mut v) = self.json() else {
            return Ok(json!(&self.bytes[..]));
        };
        if let Some(data) = v.get_mut("d").and_then(Value::as_object_mut) {
            if let Some(id) = data.get_mut("rtc_connection_id") {
                let s = id.as_str().unwrap_or_default().as_bytes();
                ensure!(
                    s.len() == 36
                        && s[14] == b'4'
                        && matches!(s[19], b'8' | b'9' | b'a' | b'b')
                        && s.iter()
                            .enumerate()
                            .all(|(i, c)| if [8, 13, 18, 23].contains(&i) {
                                *c == b'-'
                            } else {
                                c.is_ascii_hexdigit()
                            }),
                    "invalid rtc_connection_id"
                );
                *id = json!("<uuid>");
            }
            if let Some(t) = data.get_mut("t") {
                ensure!(t.as_u64().is_some(), "invalid heartbeat time");
                *t = json!("<ms>");
            }
            for field in ["address", "port", "ip"] {
                if let Some(value) = data.get_mut(field) {
                    *value = Value::Null;
                }
                if let Some(value) = data.get_mut("data").and_then(|d| d.get_mut(field)) {
                    *value = Value::Null;
                }
            }
        }
        Ok(v)
    }
}

struct Log {
    start: Instant,
    entries: Vec<Entry>,
    size: usize,
    full: bool,
}

/// The journal lock also orders the timestamps. One cursor per reader,
/// no broadcast channel that could lose an event.
#[derive(Clone)]
pub struct Journal(watch::Sender<Log>);

impl Default for Journal {
    fn default() -> Self {
        Self(
            watch::channel(Log {
                start: Instant::now(),
                entries: vec![],
                size: 0,
                full: false,
            })
            .0,
        )
    }
}

impl Journal {
    pub fn mark(&self) -> usize {
        self.0.borrow().entries.len()
    }
    pub fn elapsed(&self) -> Duration {
        self.0.borrow().start.elapsed()
    }

    pub fn since(&self, index: usize) -> Result<Vec<Entry>> {
        let log = self.0.borrow();
        ensure!(!log.full, "journal full");
        Ok(log.entries.get(index..).unwrap_or_default().to_vec())
    }

    pub async fn wait(
        &self,
        cursor: &mut usize,
        limit: Duration,
        matches: impl Fn(&Entry) -> bool,
    ) -> Result<Entry> {
        let mut rx = self.0.subscribe();
        timeout(limit, async {
            loop {
                {
                    let log = rx.borrow_and_update();
                    ensure!(!log.full, "journal full");
                    while let Some(e) = log.entries.get(*cursor) {
                        *cursor += 1;
                        if matches(e) {
                            return Ok(e.clone());
                        }
                    }
                }
                rx.changed().await?;
            }
        })
        .await?
    }

    pub fn record(
        &self,
        channel: Channel,
        sent: bool,
        kind: Kind,
        bytes: impl Into<Bytes>,
    ) -> Result<()> {
        let mut bytes = bytes.into();
        if kind == Kind::Text {
            if let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) {
                if redact(&mut v) {
                    bytes = serde_json::to_vec(&v)?.into();
                }
            } else if !sent {
                bail!("invalid JSON received");
            }
        }
        let mut full = false;
        self.0.send_modify(|log| {
            if log.entries.len() >= 150_000 || bytes.len() > (128 << 20) - log.size {
                log.full = true;
            }
            full = log.full;
            if !full {
                log.size += bytes.len();
                log.entries.push(Entry {
                    at: log.start.elapsed(),
                    channel,
                    sent,
                    kind,
                    bytes,
                });
            }
        });
        ensure!(!full, "journal full");
        Ok(())
    }

    pub fn message(&self, channel: Channel, sent: bool, msg: &Message) -> Result<()> {
        let kind = match msg {
            Message::Text(_) => Kind::Text,
            Message::Binary(_) => Kind::Binary,
            Message::Close(Some(frame)) => {
                let mut bytes = u16::from(frame.code).to_be_bytes().to_vec();
                bytes.extend_from_slice(frame.reason.as_bytes());
                return self.record(channel, sent, Kind::Close, bytes);
            }
            Message::Close(None) => Kind::Close,
            Message::Ping(_) => Kind::Ping,
            Message::Pong(_) => Kind::Pong,
            Message::Frame(_) => Kind::Raw,
        };
        self.record(channel, sent, kind, msg.clone().into_data())
    }
}

fn redact(value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                match k.as_str() {
                    "token" | "password" | "authorization" | "secret_key" => {
                        *v = json!("<masked>");
                        changed = true;
                    }
                    _ => changed |= redact(v),
                }
            }
        }
        Value::Array(values) => {
            for v in values {
                changed |= redact(v);
            }
        }
        _ => {}
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparable_controls() -> Result<()> {
        let log = Journal::default();
        let voice = Channel::Voice(0);
        for last in [1, 2] {
            log.message(
                voice,
                true,
                &Message::binary(vec![0x9c, 0x40, 29, 0, 7, last]),
            )?;
        }
        log.message(voice, true, &Message::binary(vec![0, 0]))?;
        log.message(
            voice,
            false,
            &Message::text(r#"{"op":1,"d":{"rtc_connection_id":"?"}}"#),
        )?;
        let entries = log.since(0)?;
        assert_eq!(
            entries[0].neutral()?,
            json!({"seq":40000,"op":29,"transition_id":7})
        );
        assert_eq!(entries[0].neutral()?, entries[1].neutral()?);
        assert_ne!(entries[0].bytes, entries[1].bytes);
        assert!(entries[2].neutral().is_err());
        assert!(entries[3].neutral().is_err());
        Ok(())
    }

    #[tokio::test]
    async fn shared_order_and_redaction() -> Result<()> {
        let log = Journal::default();
        log.record(
            Channel::Client,
            true,
            Kind::Text,
            r#"{"voice":{"token":"confidentiel"}}"#,
        )?;
        log.clone().record(
            Channel::Voice(1),
            false,
            Kind::Text,
            r#"{"op":3,"d":{"t":100}}"#,
        )?;
        let mut cursor = 0;
        let e = log
            .wait(&mut cursor, Duration::from_secs(1), |e| e.op() == Some(3))
            .await?;
        assert_eq!(cursor, 2);
        let first = &log.since(0)?[0];
        assert!(first.at <= e.at);
        assert_eq!(first.json().unwrap()["voice"]["token"], "<masked>");
        assert_eq!(e.neutral()?["d"]["t"], "<ms>");
        Ok(())
    }
}
