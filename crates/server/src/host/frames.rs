use super::*;
use media::{Block, Format, Reader};
use player::{EndReason, ExternalEvent};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tokio::{
    runtime::Handle,
    sync::{OwnedMutexGuard, oneshot},
};

use std::collections::VecDeque;

const BATCH: u8 = 16;
type Answer = oneshot::Sender<Result<VecDeque<Bytes>, TrackError>>;

pub(super) enum Command {
    Open(Vec<u8>),
    Pull(u32, Answer),
    Close(u32),
}

pub(super) struct Bridge {
    capacity: Arc<tokio::sync::Semaphore>,
    next: AtomicU32,
    tx: mpsc::Sender<Command>,
}

impl Bridge {
    pub fn new() -> (Arc<Self>, mpsc::Receiver<Command>) {
        let (tx, rx) = mpsc::channel(4096 * 3);
        (
            Arc::new(Self {
                capacity: Arc::new(tokio::sync::Semaphore::new(4096)),
                next: AtomicU32::new(1),
                tx,
            }),
            rx,
        )
    }
}

pub(super) async fn run(mut socket: Socket, mut commands: mpsc::Receiver<Command>) {
    let mut pending = HashMap::<u32, (Answer, VecDeque<Bytes>)>::new();
    let mut tick = tokio::time::interval(IO);
    let mut ping = false;
    loop {
        let message = tokio::select! {
            command=commands.recv()=>match command {
                Some(Command::Open(data))=>Message::binary(data),
                Some(Command::Pull(id,answer))=>{
                    if pending.insert(id,(answer,VecDeque::with_capacity(BATCH.into()))).is_some(){return;}
                    let mut data=vec![2];data.extend(id.to_be_bytes());data.push(BATCH);
                    Message::binary(data)
                }
                Some(Command::Close(id))=>{
                    pending.remove(&id);
                    let mut data=vec![3];data.extend(id.to_be_bytes());
                    Message::binary(data)
                }
                None=>return,
            },
            _=tick.tick()=>{
                if ping {return;}
                ping=true;
                Message::Ping(Bytes::new())
            },
            frame=socket.next()=>match frame{
                Some(Ok(Message::Pong(_)))=>{ping=false;continue}
                Some(Ok(Message::Ping(data)))=>Message::Pong(data),
                Some(Ok(Message::Binary(data))) if data.len()>=5 =>{
                    let Ok(bytes)=data[1..5].try_into() else{return};
                    let id=u32::from_be_bytes(bytes);
                    let Some((_,batch))=pending.get_mut(&id) else{continue};
                    let result=match data[0]{
                        0x81 if data.len()>5=>{
                            batch.push_back(data.slice(5..));
                            if batch.len()<BATCH.into(){continue}
                            Ok(std::mem::take(batch))
                        }
                        0x82 if data.len()==5=>Ok(std::mem::take(batch)),
                        0x83 if data.len()==5=>Err(failed()),
                        _=>return,
                    };
                    if let Some((answer,_))=pending.remove(&id){let _=answer.send(result);}
                    continue;
                }
                _=>return,
            }
        };
        if !matches!(timeout(IO, socket.send(message)).await, Ok(Ok(()))) {
            return;
        }
    }
}

#[derive(Clone)]
pub struct Settings {
    pub paused: bool,
    pub pause_revision: u64,
    pub standby: bool,
    pub filters: Value,
}

pub struct Control {
    engine: Weak<player::Player>,
    info: Weak<track::TrackInfo>,
    settings: watch::Receiver<Settings>,
    buffered: std::sync::atomic::AtomicUsize,
    closed: tokio::sync::Notify,
    started: AtomicBool,
    finished: AtomicBool,
}

impl Control {
    pub fn new(
        engine: &Arc<player::Player>,
        info: &Arc<track::TrackInfo>,
        filters: Value,
        paused: bool,
        standby: bool,
    ) -> (watch::Sender<Settings>, Self) {
        let (tx, rx) = watch::channel(Settings {
            paused,
            pause_revision: 0,
            standby,
            filters,
        });
        (
            tx,
            Self {
                engine: Arc::downgrade(engine),
                info: Arc::downgrade(info),
                settings: rx,
                started: false.into(),
                finished: false.into(),
                buffered: 0.into(),
                closed: Default::default(),
            },
        )
    }

    pub(super) fn fail(&self) {
        if let (Some(engine), Some(info)) = (self.engine.upgrade(), self.info.upgrade())
            && !self.finished.swap(true, Ordering::Relaxed)
        {
            engine.external_event(&info, ExternalEvent::Exception(failed()));
            engine.external_event(&info, ExternalEvent::End(EndReason::LoadFailed));
        }
    }

    pub(super) fn event(&self, data: &Value) {
        let (Some(engine), Some(info)) = (self.engine.upgrade(), self.info.upgrade()) else {
            return;
        };
        if data["type"] == "TrackStartEvent" {
            self.started.store(true, Ordering::Relaxed);
            return;
        }
        if !self.started.load(Ordering::Relaxed) || self.finished.load(Ordering::Relaxed) {
            return;
        }
        let event = match data["type"].as_str() {
            None if data["op"] == "playerUpdate" => {
                if let Some(position) = data["state"]["position"].as_i64().filter(|ms| *ms >= 0) {
                    engine.external_position(
                        &info,
                        (position as u64)
                            .saturating_sub(self.buffered.load(Ordering::Relaxed) as u64 * 20),
                    );
                }
                return;
            }
            Some("TrackEndEvent") => {
                self.finished.store(true, Ordering::Relaxed);
                ExternalEvent::End(match data["reason"].as_str() {
                    Some("finished") => return, // Drain the last frames before the local end.
                    Some("replaced") => {
                        tracing::warn!(
                            "A JAR replaced the track of the host player, stopping its new track"
                        );
                        EndReason::Replaced
                    }
                    Some("stopped") => EndReason::Stopped,
                    Some("cleanup") => EndReason::Cleanup,
                    _ => EndReason::LoadFailed,
                })
            }
            Some("TrackExceptionEvent") => {
                let e = &data["exception"];
                let severity = match e["severity"].as_str() {
                    Some("common") => Severity::Common,
                    Some("fault") => Severity::Fault,
                    _ => Severity::Suspicious,
                };
                ExternalEvent::Exception(
                    TrackError::new(
                        severity,
                        e["message"].as_str().unwrap_or("Plugin host error"),
                    )
                    .caused_by(e["cause"].as_str().unwrap_or("Plugin host error")),
                )
            }
            Some("TrackStuckEvent") => {
                ExternalEvent::Stuck(data["thresholdMs"].as_u64().unwrap_or_default())
            }
            _ => return,
        };
        engine.external_event(&info, event);
    }
}

struct Stream {
    on: Playback,
    runtime: Handle,
    host: Arc<Host>,
    remote: Arc<Remote>,
    guild: i64,
    path: String,
    id: u32,
    guard: Option<(Guild, OwnedMutexGuard<()>)>,
    _capacity: tokio::sync::OwnedSemaphorePermit,
    close: Option<mpsc::OwnedPermit<Command>>,
    control: Arc<Control>,
    updates: Option<tokio::task::JoinHandle<()>>,
    initial_position: Option<u64>,
    packet: Bytes,
    batch: VecDeque<Bytes>,
}

impl Session {
    pub fn open(
        &self,
        guild: i64,
        track: &Track,
        on: &Playback,
        control: Control,
    ) -> Result<Box<dyn Reader>, TrackError> {
        let encoded = track.encode().map_err(|_| failed())?;
        let stream = on.wait(async {
            let remote = self.remote().await?;
            let access = remote.enter(guild).await?;
            let guard = timeout(IO, access.clone().lock_owned())
                .await
                .map_err(|_| failed())?;
            let bridge = &remote.bridge;
            let capacity = bridge
                .capacity
                .clone()
                .try_acquire_owned()
                .map_err(|_| failed())?;
            let id = bridge
                .next
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .map_err(|_| failed())?;
            let close = bridge
                .tx
                .clone()
                .try_reserve_owned()
                .map_err(|_| failed())?;
            let path = format!("/v4/sessions/{}/players/{guild}", remote.id);
            let mut settings = control.settings.clone();
            let initial = settings.borrow_and_update().clone();
            let patch = json!({
                "track":{"encoded":encoded}, "position":track.position,
                "paused":initial.paused,"filters":{"pluginFilters":initial.filters}
            });
            let control = Arc::new(control);
            remote
                .events
                .lock()
                .map_err(|_| failed())?
                .insert(guild, control.clone());
            let mut stream = Stream {
                on: on.clone(),
                runtime: Handle::current(),
                host: self.host.clone(),
                remote: remote.clone(),
                guild,
                path,
                id,
                guard: Some((access, guard)),
                close: Some(close),
                control,
                updates: None,
                initial_position: (track.position > 0).then_some(track.position as u64),
                _capacity: capacity,
                packet: Bytes::new(),
                batch: VecDeque::new(),
            };
            // The PATCH already sent must finish before the stop, even if the caller cancels.
            tokio::spawn(async move {
                stream.patch(patch).await?;
                let mut data = vec![1];
                data.extend(id.to_be_bytes());
                data.extend(guild.to_be_bytes());
                data.extend(stream.remote.id.as_bytes());
                stream
                    .remote
                    .bridge
                    .tx
                    .try_send(Command::Open(data))
                    .map_err(|_| failed())?;
                stream.updates = Some(stream.watch_settings(settings, initial));
                Ok(stream)
            })
            .await
            .map_err(|_| failed())?
        })?;
        Ok(Box::new(stream))
    }
}
impl Stream {
    // A pause can fill the reserve and suspend the PULLs until playback resumes.
    fn watch_settings(
        &self,
        mut settings: watch::Receiver<Settings>,
        mut sent: Settings,
    ) -> tokio::task::JoinHandle<()> {
        let host = self.host.clone();
        let path = self.path.clone();
        let target = self.control.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = target.closed.notified() => return,
                    change = settings.changed() => if change.is_err() {return}
                }
                let current = settings.borrow_and_update().clone();
                let mut patch = Value::Null;
                if current.pause_revision != sent.pause_revision {
                    patch["paused"] = json!(current.paused);
                }
                if current.filters != sent.filters {
                    patch["filters"] = json!({"pluginFilters":current.filters});
                }
                if patch.is_null() {
                    continue;
                }
                sent = current;
                if !matches!(
                    host.request(Method::PATCH, &path, patch).await,
                    Ok((200, _))
                ) {
                    target.fail();
                    return;
                }
            }
        })
    }

    async fn patch(&self, patch: Value) -> Result<(), TrackError> {
        let (code, body) = self.host.request(Method::PATCH, &self.path, patch).await?;
        if code != 200 {
            return Err(failed());
        }
        let value: Value = serde_json::from_slice(&body).map_err(|_| failed())?;
        if value["guildId"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            != Some(self.guild)
        {
            return Err(failed());
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.control.closed.notify_one();
        if let Some(close) = self.close.take() {
            close.send(Command::Close(self.id));
        }
        if let Ok(mut map) = self.remote.events.lock() {
            map.remove(&self.guild);
        }
        let guard = self.guard.take();
        let remote = self.remote.clone();
        let host = self.host.clone();
        let path = std::mem::take(&mut self.path);
        let updates = self.updates.take();
        self.runtime.spawn(async move {
            // Stop before the next track without losing the Java player's settings.
            let _guard = guard;
            if let Some(mut updates) = updates
                && timeout(IO, &mut updates).await.is_err()
            {
                updates.abort();
            }
            if !matches!(
                host.request(Method::PATCH, &path, json!({"track":{"encoded":null}}))
                    .await,
                Ok((200 | 404, _))
            ) {
                remote.reset.notify_one();
            }
        });
    }
}
impl Reader for Stream {
    fn format(&self) -> Format {
        Format {
            sample_rate: 48_000,
            channels: 2,
        }
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        // The opening PATCH has already placed the track. A second seek
        // would cancel the one SponsorBlock just made on its marker.
        if self.initial_position.take() == Some(ms) {
            return Ok(ms);
        }
        self.batch.clear();
        self.control.buffered.store(0, Ordering::Relaxed);
        self.on.wait(self.patch(json!({"position":ms})))?;
        Ok(ms)
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        loop {
            if let Some(packet) = self.batch.pop_front() {
                self.packet = packet;
                self.control
                    .buffered
                    .store(self.batch.len(), Ordering::Relaxed);
                return Ok(Some(Block::Opus(&self.packet)));
            }
            if self.control.finished.load(Ordering::Relaxed) {
                return Ok(None);
            }
            self.batch = self.on.wait(async {
                let (reply, rx) = oneshot::channel();
                self.remote
                    .bridge
                    .tx
                    .try_send(Command::Pull(self.id, reply))
                    .map_err(|_| failed())?;
                let packet = timeout(IO, rx)
                    .await
                    .map_err(|_| failed())?
                    .map_err(|_| failed())??;
                if packet.is_empty() {
                    sleep(Duration::from_millis(10)).await
                }
                Ok(packet)
            })?;
        }
    }
}
