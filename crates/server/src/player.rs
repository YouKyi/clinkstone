use crate::{
    App,
    api::{Fault, Result},
    audio,
    stats::{Frames, now},
    ws::Session,
};
use ::player::{EndReason, Event, Options, Playing, Status, Track};
use serde_json::{Value, json};
use sources::Playback;
use std::{
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{runtime::Handle, sync::watch, task::AbortHandle};
use track::{EncodedTrack, TrackInfo};

mod markers;
mod patch;
pub use patch::{Patch, boolean, integer};

// The track identity notably distinguishes two playbacks of the same encoding.
struct Meta {
    data: Option<Box<Value>>,
    settings: Option<watch::Sender<crate::host::Settings>>,
    fallback: bool,
    hooks: Option<Box<markers::Hooks>>,
    reading: Option<Arc<AtomicBool>>,
    key: Weak<TrackInfo>,
    track: Arc<EncodedTrack>,
    user: Option<Arc<Value>>,
}
impl Meta {
    fn matches(&self, id: &Arc<TrackInfo>) -> bool {
        self.key.as_ptr() == Arc::as_ptr(id)
    }
    fn data(&self, current: Option<&Playing>) -> Result<Value> {
        let mut track = self.track.as_ref().clone();
        if let Some(p) = current {
            track.position = p.position as i64
        }
        if let Some(value) = &self.data {
            let mut t = (**value).clone();
            t["encoded"] = track.encode()?.into();
            t["info"]["position"] = track.position.into();
            t["userData"] = self.user.as_deref().cloned().unwrap_or_else(|| json!({}));
            return Ok(t);
        }
        Ok(audio::track(
            &track,
            None,
            current.map(|p| p.duration),
            self.user.as_deref(),
        )?)
    }
}

pub struct Player {
    guild: i64,
    app: Weak<App>,
    session: Weak<Mutex<Session>>,
    engine: Arc<::player::Player>,
    voice: voice::Voice,
    runtime: Handle,
    timer: Mutex<Option<AbortHandle>>,
    commands: Mutex<()>,
    removed: watch::Sender<bool>,
    metadata: Mutex<Vec<Meta>>,
    filters: Mutex<Value>,
    pub playing: AtomicBool,
    pub frames: Arc<Frames>,
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn missing() -> Fault {
    Fault::new(404, "Player not found")
}
impl Player {
    pub fn new(
        app: &Arc<App>,
        session: &Arc<Mutex<Session>>,
        user: i64,
        guild: i64,
    ) -> Result<Arc<Self>> {
        let engine = Arc::new(
            ::player::Player::new(app.audio.player)
                .map_err(|_| Fault::new(500, "Failed to create player"))?,
        );
        let frames = Arc::new(Frames::default());
        if app.config.transition.is_some() {
            engine.set_transition(app.config.transition);
        }
        let this = Arc::new_cyclic(|weak: &Weak<Self>| {
            let events = weak.clone();
            let output = engine.clone();
            let counts = frames.clone();
            let voice = app.audio.voice.player(
                user as u64,
                guild as u64,
                move |packet| {
                    output.try_provide(packet).map(|frame| {
                        counts.record(frame.is_some(), now());
                        frame.map_or(0, |(n, _)| n)
                    })
                },
                move |e| {
                    if let Some(player) = events.upgrade() {
                        player.voice_event(e)
                    }
                },
            );
            let events = weak.clone();
            engine.listen(move |event| {
                if let Some(player) = events.upgrade() {
                    player.event(event)
                }
            });
            Self {
                guild,
                app: Arc::downgrade(app),
                session: Arc::downgrade(session),
                engine,
                voice,
                frames,
                runtime: Handle::current(),
                timer: Mutex::default(),
                commands: Mutex::default(),
                removed: watch::channel(false).0,
                metadata: Mutex::default(),
                filters: Mutex::new(json!({})),
                playing: AtomicBool::new(false),
            }
        });
        Ok(this)
    }
    fn command(&self) -> Result<MutexGuard<'_, ()>> {
        let guard = lock(&self.commands);
        if *self.removed.borrow() {
            Err(missing())
        } else {
            Ok(guard)
        }
    }
    // Invalidate the PATCHes before handing the voice closing to a task.
    pub fn close(self: Arc<Self>) -> impl Future<Output = ()> + Send + 'static {
        self.removed.send_replace(true);
        {
            let _guard = lock(&self.commands);
            self.engine.stop();
            self.cancel_timer();
        }
        async move {
            let _ = self.voice.close().await;
        }
    }

    fn state(status: &Status, connected: bool, ping: i64) -> Value {
        let position = status.track.as_ref().map_or(0, |t| t.position);
        json!({"time":now(),"position":position,"connected":connected,"ping":ping})
    }
    pub fn data(&self, diagnostic: bool) -> Result<Value> {
        let _guard = self.command()?;
        let status = self.engine.status();
        let snapshot = self.voice.state();
        let state = Self::state(&status, snapshot.connected, snapshot.ping);
        let voice = match snapshot.voice {
            None => json!({"token":"","endpoint":"","sessionId":"","channelId":null}),
            Some(v) => {
                json!({"token":v.token,"endpoint":v.endpoint,"sessionId":v.session_id,"channelId":(v.channel_id as i64).to_string()})
            }
        };
        let metadata = lock(&self.metadata);
        let track = status
            .track
            .as_ref()
            .and_then(|p| {
                metadata
                    .iter()
                    .find(|m| m.matches(&p.info))
                    .map(|m| m.data(Some(p)))
            })
            .transpose()?;
        let mut out = json!({"guildId":self.guild.to_string(),"track":track,"volume":status.volume,"paused":status.paused,
            "state":state,"voice":voice,"filters":*lock(&self.filters)});
        if let Some(id) = &status.next
            && let Some(m) = metadata.iter().find(|m| m.matches(id))
        {
            out["nextTrack"] = m.data(None)?;
        }
        if let Some(t) = status.transition {
            out["transition"] = json!({"duration":t.duration,"curve":t.curve.name()});
        }
        if let Some(effect) = status.pause_effect {
            let kind = match effect.kind {
                ::player::PauseType::Fade => "fade",
                ::player::PauseType::Tape => "tape",
            };
            out["pauseEffect"] = json!({"type":kind,"duration":effect.duration});
        }
        if status.skip_to_next {
            out["skipToNext"] = json!(true);
        }
        if diagnostic {
            let audio = if status.track.is_none() {
                "idle"
            } else if status.paused {
                "paused"
            } else if status.buffered != 0 {
                "ready"
            } else if status.opening {
                "opening"
            } else {
                "buffering"
            };
            let d = self.voice.diagnostic();
            out["diagnostic"] = json!({
                "voice":{"stage":d.stage, "ageMs":d.age.map(|age| age.as_millis())},
                "audio":audio,
                "sent":{"packets":d.sent, "lastMs":d.last.map(|age| age.as_millis())}
            });
        }
        Ok(out)
    }
    fn host_filters(&self, filters: &Value) -> Value {
        let mut out = json!({});
        if let Some(app) = self.app.upgrade()
            && let Some(host) = &app.host
            && let Some(plugins) = filters["pluginFilters"].as_object()
        {
            for (name, value) in plugins {
                if host.filter(name) {
                    out[name] = value.clone()
                }
            }
        }
        out
    }

    fn reopen(&self) -> Result<()> {
        let app = self.app.upgrade().ok_or_else(missing)?;
        let Some(host) = &app.host else { return Ok(()) };
        let filters = self.host_filters(&lock(&self.filters));
        let status = self.engine.status();
        let Some(current) = status.track else {
            return Ok(());
        };
        for (next, id) in
            std::iter::once((false, &current.info)).chain(status.next.as_ref().map(|n| (true, n)))
        {
            let (resolved, user) = {
                let metadata = lock(&self.metadata);
                let Some(m) = metadata.iter().find(|m| m.matches(id)) else {
                    continue;
                };
                let external = host.handles(&m.track, m.data.is_some(), &filters);
                let active = m.settings.as_ref().is_some_and(|tx| !tx.borrow().standby);
                if external == active || m.fallback && active {
                    if let Some(tx) = &m.settings {
                        tx.send_modify(|s| s.filters = filters.clone());
                    }
                    continue;
                }
                let mut track = (*m.track).clone();
                if !next {
                    track.position = current.position as i64;
                }
                (
                    crate::host::Resolved {
                        track,
                        data: m.data.clone(),
                    },
                    m.user.clone(),
                )
            };
            self.play(resolved, user.as_deref(), None, next, Some(id))?;
        }
        Ok(())
    }
    /// Resume of a live stream after a long pause: reopen at the present, without event.
    fn rejoin(&self, id: &Arc<TrackInfo>) -> Result<()> {
        let found = lock(&self.metadata)
            .iter()
            .find(|m| m.matches(id))
            .map(|m| {
                let resolved = crate::host::Resolved {
                    track: (*m.track).clone(),
                    data: m.data.clone(),
                };
                (resolved, m.user.clone())
            });
        if let Some((resolved, user)) = found {
            self.play(resolved, user.as_deref(), None, false, Some(id))?;
        }
        let _guard = self.command()?;
        self.pause(false);
        Ok(())
    }
    fn play(
        &self,
        resolved: crate::host::Resolved,
        user: Option<&Value>,
        end_time: Option<i64>,
        next: bool,
        previous: Option<&Arc<TrackInfo>>,
    ) -> Result<()> {
        let _guard = self.command()?;
        let crate::host::Resolved { track, data } = resolved;
        let app = self.app.upgrade().ok_or_else(missing)?;
        let sources = app.audio.sources.clone();
        let (mut on, guard) = Playback::new(self.runtime.clone());
        let user = user.cloned().map(Arc::new);
        if let Some(data) = &user {
            on = on.with_user_data(data.clone());
        }
        let info = Arc::new(track.info.clone());
        let seekable = data
            .as_ref()
            .and_then(|v| v["info"]["isSeekable"].as_bool())
            .unwrap_or_else(|| track.is_seekable());
        let options = Options {
            end_time,
            position: track.position,
            paused: !next && self.engine.status().paused,
        };
        let track = Arc::new(track);
        let guild = self.guild;
        let mut settings = None;
        let mut remote = None;
        let mut fallback = None;
        if let Some(host) = &app.host {
            let filters = self.host_filters(&lock(&self.filters));
            let external = host.handles(&track, data.is_some(), &filters);
            if external || app.config.fallback && host.supports(&track) {
                let session = self
                    .session
                    .upgrade()
                    .and_then(|s| lock(&s).host.clone())
                    .ok_or_else(missing)?;
                let (tx, control) = crate::host::Control::new(
                    &self.engine,
                    &info,
                    filters,
                    options.paused,
                    !external,
                );
                if external {
                    remote = Some((session, control));
                } else {
                    let (retry, permit) = Playback::new(self.runtime.clone());
                    fallback = Some((session, control, tx.clone(), track.clone(), retry, permit));
                }
                settings = Some(tx);
            }
        }
        let external = remote.is_some();
        let shared = app
            .audio
            .stations
            .as_ref()
            .filter(|_| {
                remote.is_none()
                    && fallback.is_none()
                    && track.info.is_stream
                    && track.position == 0
                    && !seekable
                    && sources
                        .active()
                        .find(|s| s.name() == track.source_name)
                        .is_some_and(|s| s.public_stream())
            })
            .map(|stations| (stations.clone(), track.clone()));
        let observed = app
            .metrics
            .as_ref()
            .and_then(|m| m.playback(&sources, &track.source_name))
            .map(|counter| (counter, Arc::new(AtomicBool::new(false))));
        {
            let mut list = lock(&self.metadata);
            list.retain(|m| m.key.strong_count() > 0);
            list.push(Meta {
                data,
                settings,
                fallback: fallback.is_some(),
                hooks: None,
                reading: observed.as_ref().map(|(_, reading)| reading.clone()),
                key: Arc::downgrade(&info),
                track: track.clone(),
                user,
            });
        }
        let delay = on.delay();
        let mut item = Track::new(info, options, move || {
            let result = if let Some((remote, control)) = remote {
                remote.open(guild, &track, &on, control)
            } else {
                sources.open(&track, &on)
            };
            if let Some((counter, reading)) = observed
                && !on.stopped()
            {
                counter.outcome(
                    &track.source_name,
                    "open",
                    result
                        .as_ref()
                        .err()
                        .map(|e| e.reason.unwrap_or(track::Reason::Unavailable)),
                );
                reading.store(result.is_ok(), Ordering::Relaxed);
            }
            result
        })
        .with_guard(guard)
        .with_delay(delay);
        if let Some((session, control, tx, track, on, permit)) = fallback {
            item = item.fallback(permit, move |position, failure, error| {
                if on.stopped() {
                    return Err(error);
                }
                tx.send_modify(|s| s.standby = false);
                let mut track = (*track).clone();
                track.position = position as i64;
                tracing::warn!(target: "lavalink.server.PluginHost",
                    "Java fallback after native playback failed at {position} ms ({failure:?}, {:?}) for {:?}",
                    error.reason, track.source_name);
                session.open(guild, &track, &on, control)
            });
        }
        if let Some((stations, original)) = shared {
            item = item.share(stations, &original.source_name, &original.source_data);
        }
        item.seekable = seekable;
        item.external = external;
        if let Some(previous) = previous {
            if !next {
                self.engine.reopen(previous, item);
                return Ok(());
            }
            if self
                .engine
                .status()
                .next
                .is_none_or(|id| !Arc::ptr_eq(previous, &id))
            {
                return Ok(());
            }
        }
        if next {
            self.engine.set_next(Some(item))
        } else {
            self.engine.play(item)
        }
        .map_err(|e| Fault::new(400, e))
    }
    fn publish_playing(&self) {
        let s = self.engine.status();
        let playing = s.track.is_some() && !s.paused;
        if let (Some(session), Some(app)) = (self.session.upgrade(), self.app.upgrade()) {
            let session = lock(&session);
            if let Some(p) = session.players.get(&self.guild)
                && std::ptr::eq(p.as_ref(), self)
                && self.playing.swap(playing, Ordering::Relaxed) != playing
            {
                self.frames.transition(playing, now());
                if session.active {
                    if playing {
                        app.stats.playing.fetch_add(1, Ordering::Relaxed);
                    } else {
                        app.stats.playing.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }
    fn pause(&self, paused: bool) {
        if self.app.upgrade().is_some_and(|app| app.host.is_some())
            && let Some(t) = self.engine.status().track
            && let Some(m) = lock(&self.metadata).iter().find(|m| m.matches(&t.info))
            && let Some(control) = &m.settings
        {
            // A client can explicitly lift a pause set by a JAR.
            control.send_modify(|s| {
                s.paused = paused;
                s.pause_revision = s.pause_revision.wrapping_add(1);
            });
        }
        self.engine.pause(paused);
        self.publish_playing();
    }
    fn send(&self, text: String, update: bool) {
        if let Some(session) = self.session.upgrade() {
            lock(&session).enqueue(text, update)
        }
    }
    fn update_for(&self, connected: bool, ping: i64) -> String {
        json!({"op":"playerUpdate","state":Self::state(&self.engine.status(),connected,ping),"guildId":self.guild.to_string()}).to_string()
    }
    pub fn update(&self) -> String {
        let v = self.voice.state();
        self.update_for(v.connected, v.ping)
    }
    fn voice_event(&self, event: voice::Event) {
        let state = match event {
            voice::Event::Ready { ping } => self.update_for(true, ping),
            voice::Event::Closed {
                code,
                reason,
                by_remote,
                ping,
            } => {
                self.send(json!({"op":"event","type":"WebSocketClosedEvent","guildId":self.guild.to_string(),
                    "code":code,"reason":reason,"byRemote":by_remote}).to_string(),false);
                self.update_for(false, ping)
            }
        };
        self.send(state, true);
    }
    fn cancel_timer(&self) {
        if let Some(t) = lock(&self.timer).take() {
            t.abort()
        }
    }
    fn start_timer(self: &Arc<Self>, interval: i32) {
        self.cancel_timer();
        let weak = Arc::downgrade(self);
        let delay = Duration::from_secs(interval.max(1) as u64);
        *lock(&self.timer) = Some(
            self.runtime
                .spawn(async move {
                    loop {
                        tokio::time::sleep(delay).await;
                        let Some(p) = weak.upgrade() else { break };
                        p.send(p.update(), true);
                    }
                })
                .abort_handle(),
        );
    }
    fn event(self: &Arc<Self>, event: &Event) {
        let (name, p) = match event {
            Event::Marker(p, state) => return self.marker(p, *state),
            Event::Start(p) => ("TrackStartEvent", p),
            Event::End(p, _) => ("TrackEndEvent", p),
            Event::Exception(p, _) => ("TrackExceptionEvent", p),
            Event::Stuck(p, _) => ("TrackStuckEvent", p),
        };
        let mut out = json!({"op":"event","type":name,"guildId":self.guild.to_string()});
        {
            let mut list = lock(&self.metadata);
            let Some(m) = list.iter().find(|m| m.matches(&p.info)) else {
                return;
            };
            let start = matches!(event, Event::Start(_));
            let Ok(t) = m.data(
                (!start || p.position != 0 && p.position != m.track.position.max(0) as u64)
                    .then_some(p),
            ) else {
                return;
            };
            out["track"] = t;
            // A late exception may be followed by Finished when the reserve empties.
            if let Some(reading) = &m.reading
                && matches!(
                    event,
                    Event::Exception(..) | Event::End(_, EndReason::Finished)
                )
                && reading.swap(false, Ordering::Relaxed)
                && let Some(app) = self.app.upgrade()
                && let Some(metrics) = &app.metrics
            {
                let reason = match event {
                    Event::Exception(_, e) => Some(e.reason.unwrap_or(track::Reason::Unavailable)),
                    _ => None,
                };
                metrics
                    .outcomes()
                    .outcome(&m.track.source_name, "play", reason);
            }
            if start && let Some(app) = self.app.upgrade() {
                if let Some(metrics) = &app.metrics {
                    metrics.record_play(&m.track.source_name, &self.guild.to_string())
                }
                self.start_timer(app.config.player_update_interval);
            }
            if matches!(event, Event::End(..)) {
                list.retain(|m| !m.matches(&p.info) && m.key.strong_count() > 0);
            }
        }
        match event {
            Event::Start(_) => self.publish_playing(),
            Event::Marker(..) => return,
            Event::End(_, reason) => {
                self.cancel_timer();
                self.publish_playing();
                out["reason"] = json!(match reason {
                    EndReason::Finished => "finished",
                    EndReason::LoadFailed => "loadFailed",
                    EndReason::Stopped => "stopped",
                    EndReason::Replaced => "replaced",
                    EndReason::Cleanup => "cleanup",
                });
            }
            Event::Exception(_, e) => {
                const LOGGER: &str =
                    "com.sedmelluq.discord.lavaplayer.track.playback.LocalAudioTrackExecutor";
                // A signed URL may carry short-lived credentials.
                let id = p
                    .info
                    .identifier
                    .split(['?', '#'])
                    .next()
                    .unwrap_or_default();
                match e.severity {
                    track::Severity::Common => {
                        tracing::debug!(target: LOGGER, "Common failure for playback of {id}: {}", e.message)
                    }
                    track::Severity::Suspicious => {
                        tracing::warn!(target: LOGGER, "Suspicious exception for playback of {id}")
                    }
                    track::Severity::Fault => {
                        tracing::error!(target: LOGGER, "Error in playback of {id}")
                    }
                }
                out["exception"] = audio::exception(e, false);
                if let Some(reason) = e.reason {
                    out["reason"] = reason.name().into();
                }
            }
            Event::Stuck(_, ms) => {
                tracing::warn!(target:"lavalink.server.player.EventEmitter","Track got stuck! Threshold surpassed: {ms}ms");
                out["thresholdMs"] = json!(ms);
            }
        }
        self.send(out.to_string(), false);
        if matches!(event, Event::Start(_))
            && self
                .app
                .upgrade()
                .is_some_and(|app| app.audio.known.as_ref().is_some_and(|k| k.client.is_some()))
        {
            self.start_plugins(p);
        }
        if matches!(event, Event::Start(_) | Event::Stuck(..)) {
            self.send(self.update(), true)
        }
        if matches!(event, Event::Start(_)) {
            self.send(self.update(), true)
        }
    }
}
