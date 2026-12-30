use super::{BOT, GUILD};
use anyhow::{Context, Result, ensure};
use fake_discord::*;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
};
use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject};
use voice::{CipherPolicy, Event, RootCertStore, Service, Voice, VoiceState};

#[derive(Default)]
struct Source {
    position: AtomicU32,
    end: AtomicU32,
    paused: AtomicBool,
    gap: AtomicU32,
    calls: AtomicU32,
}
impl Source {
    fn pull(&self, buf: &mut [u8]) -> usize {
        self.calls.fetch_add(1, SeqCst);
        let n = self.position.load(SeqCst);
        if self.paused.load(SeqCst) || n >= self.end.load(SeqCst) {
            return 0;
        }
        if self.gap.compare_exchange(n + 1, 0, SeqCst, SeqCst).is_ok() {
            return 0;
        }
        let data = marker(n);
        buf[..data.len()].copy_from_slice(&data);
        self.position.fetch_add(1, SeqCst);
        data.len()
    }
}
pub(super) struct Native {
    pub voice: Voice,
    source: Arc<Source>,
}

pub(crate) fn config() -> Result<voice::Config> {
    let dir = std::env::var("LVRS_TLS")?;
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(format!("{dir}/ca.crt"))?)?;
    let mut cfg = voice::Config::new(Arc::new(roots), |_| true);
    cfg.verify_hostname = std::env::var("LVRS_VERIFY").as_deref() != Ok("false");
    if !cfg.verify_hostname {
        cfg.dave_logging = false;
        cfg.connect_timeout = 500 * super::MS;
        cfg.gateway_timeout = 500 * super::MS;
    }
    cfg.ciphers = match std::env::var("LVRS_POLICY").as_deref() {
        Ok("serverOrder") => CipherPolicy::ServerOrder,
        Ok("preferring") => CipherPolicy::Preferring(vec![XCHACHA.into()]),
        Ok("empty") => CipherPolicy::Preferring(vec![]),
        Ok("benchmark") => CipherPolicy::Benchmark,
        _ => CipherPolicy::Heuristic,
    };
    Ok(cfg)
}

impl Native {
    pub fn new(log: Journal, cfg: Option<voice::Config>) -> Result<Self> {
        static SHARED: std::sync::OnceLock<Service> = std::sync::OnceLock::new();
        let service = match cfg {
            Some(cfg) => Service::new(cfg)?,
            None => {
                if let Some(s) = SHARED.get() {
                    s.clone()
                } else {
                    let s = Service::new(config()?)?;
                    let _ = SHARED.set(s.clone());
                    s
                }
            }
        };
        let source = Arc::new(Source::default());
        let src = source.clone();
        let voice=service.player(BOT,GUILD.parse()?,move|b|src.pull(b),move |event|{
            let (connected,ping)=match event{
                Event::Ready{ping}=>(true,ping),
                Event::Closed{code,reason,by_remote,ping}=>{
                    let _=log.record(Channel::Client,false,Kind::Text,json!({"type":"WebSocketClosedEvent","guildId":GUILD,"code":code,"reason":reason,"byRemote":by_remote}).to_string());
                    (false,ping)
                }
            };
            let _=log.record(Channel::Client,false,Kind::Text,json!({"op":"playerUpdate","guildId":GUILD,"state":{"connected":connected,"ping":ping}}).to_string());
        });
        Ok(Self { voice, source })
    }
    pub fn play(&self, frames: u32, gate: Option<Gate>) {
        self.source
            .gap
            .store(gate.map_or(0, |g| g.after + 1), SeqCst);
        self.source.position.store(0, SeqCst);
        self.source.end.store(frames, SeqCst);
    }
    pub fn calls(&self) -> u32 {
        self.source.calls.load(SeqCst)
    }
    pub async fn request(&self, method: &str, body: &Value, status: u16) -> Result<Value> {
        if method == "DELETE" {
            self.voice.close().await?;
            return Ok(Value::Null);
        }
        if let Some(data) = body.get("voice") {
            let string = |key: &str| {
                data[key]
                    .as_str()
                    .map(str::to_owned)
                    .context("test field missing")
            };
            let r = self
                .voice
                .connect(VoiceState {
                    token: string("token")?,
                    session_id: string("sessionId")?,
                    endpoint: string("endpoint")?,
                    channel_id: string("channelId")?.parse()?,
                })
                .await;
            if status == 500 {
                ensure!(
                    r == Err(voice::Error::Connect),
                    "connection failure expected"
                );
                return Ok(json!({"message":"Failed to connect to voice server"}));
            }
            r?;
        }
        if let Some(paused) = body["paused"].as_bool() {
            self.source.paused.store(paused, SeqCst);
        }
        if let Some(pos) = body["position"].as_u64() {
            self.source.position.store((pos / 20) as u32, SeqCst);
        }
        if body.get("track").is_some() {
            self.source.end.store(0, SeqCst);
        }
        let s = self.voice.state();
        let v=s.voice.map(|v|json!({"token":v.token,"sessionId":v.session_id,"endpoint":v.endpoint,"channelId":v.channel_id.to_string()}));
        Ok(
            json!({"voice":v,"state":{"position":20*self.source.position.load(SeqCst),"connected":s.connected,"ping":s.ping}}),
        )
    }
}
