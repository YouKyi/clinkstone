//! Audio player and filters, from the output of a media to 20 ms Opus packets.
//! One thread per track. The pacing only takes a ready frame.
//! Opening and read timeouts belong to the source.

mod audio;
mod effects;
pub mod filters;
mod stretch;
mod worker;

pub use audio::{MAX_PACKET, Quality};
use effects::Effects;
pub use effects::{Curve, PauseEffect, PauseType, Transition};
use filters::Filters;
use media::{Reader, Severity, TrackError, TrackInfo};
use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::task::Poll;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};
use worker::Frame;
use worker::Input;
pub use worker::{FULL_LIMIT_MS, Stations, decode_sample};

type Stereo = [f32; 2];
const OPEN: &str = "Something broke when playing the track.";
const DECODE: &str = "Something went wrong when decoding the track.";
const SEEK: &str = "Something went wrong when seeking to a position.";
const INVALID_END: &str = "End time must be greater than 0";

fn fault(message: &str, cause: impl Into<String>) -> TrackError {
    TrackError::new(Severity::Fault, message).caused_by(cause)
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub buffer_duration_ms: i32,
    pub track_stuck_threshold_ms: i32,
    pub use_seek_ghosting: bool,
    pub opus_encoding_quality: i32,
    pub opus_bitrate: Option<i32>,
    pub resampling_quality: Quality,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            buffer_duration_ms: 400,
            track_stuck_threshold_ms: 10000,
            use_seek_ghosting: true,
            opus_encoding_quality: 10,
            opus_bitrate: None,
            resampling_quality: Quality::Low,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Options {
    pub position: i64,
    pub end_time: Option<i64>,
    pub paused: bool,
}

#[derive(Debug)]
pub enum Failure {
    Opening,
    Reading,
    Stuck,
}
type Retry =
    Box<dyn FnOnce(u64, Failure, TrackError) -> Result<Box<dyn Reader>, TrackError> + Send>;
struct Fallback {
    open: Retry,
    guard: Box<dyn Send>,
}
type Open = Box<dyn FnOnce(Config) -> Result<Input, TrackError> + Send>;

/// The opening is consumed once. The server can attach its own
/// metadata to the track's Arc, kept in each event.
pub struct Track {
    pub info: Arc<TrackInfo>,
    pub options: Options,
    pub seekable: bool,
    pub external: bool,
    shared: bool,
    open: Open,
    fallback: Option<Box<Fallback>>,
    guard: Option<Box<dyn Send>>,
    delay: Option<Arc<AtomicBool>>,
}

impl Track {
    pub fn new(
        info: Arc<TrackInfo>,
        options: Options,
        open: impl FnOnce() -> Result<Box<dyn Reader>, TrackError> + Send + 'static,
    ) -> Self {
        Self {
            seekable: !info.is_stream,
            external: false,
            shared: false,
            info,
            options,
            open: Box::new(move |_| open().map(Input::Single)),
            fallback: None,
            guard: None,
            delay: None,
        }
    }

    pub fn fallback(
        mut self,
        guard: impl Send + 'static,
        open: impl FnOnce(u64, Failure, TrackError) -> Result<Box<dyn Reader>, TrackError>
        + Send
        + 'static,
    ) -> Self {
        self.fallback = Some(Box::new(Fallback {
            open: Box::new(open),
            guard: Box::new(guard),
        }));
        self
    }

    /// Dropped as soon as the track is removed, even if its thread is blocked.
    /// Its destructor may run under the pacing lock, without waiting or allocating.
    pub fn with_guard(mut self, guard: impl Send + 'static) -> Self {
        self.guard = Some(Box::new(guard));
        self
    }

    /// While the source sets it, a long opening is expected and is not announced as a stall.
    /// The source must bound this wait itself.
    pub fn with_delay(mut self, delay: Arc<AtomicBool>) -> Self {
        self.delay = Some(delay);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Finished,
    LoadFailed,
    Stopped,
    Replaced,
    Cleanup,
}

pub enum ExternalEvent {
    Stuck(u64),
    Exception(TrackError),
    End(EndReason),
}

impl EndReason {
    pub fn may_start_next(self) -> bool {
        matches!(self, Self::Finished | Self::LoadFailed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playing {
    pub info: Arc<TrackInfo>,
    pub position: u64,
    pub duration: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Start(Playing),
    End(Playing, EndReason),
    Exception(Playing, TrackError),
    Stuck(Playing, u64),
    Marker(Playing, MarkerState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerState {
    Reached,
    Late,
    Bypassed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub track: Option<Playing>,
    pub next: Option<Arc<TrackInfo>>,
    pub paused: bool,
    pub volume: i32,
    pub buffered: usize,
    pub opening: bool,
    pub transition: Option<Transition>,
    pub pause_effect: Option<PauseEffect>,
    pub skip_to_next: bool,
}

const EXTERNAL_FRAMES: usize = 20;
// A live stream's reserve covers about this duration. Beyond it, resuming the reserve
// would play old sound before a jump.
const LIVE_GAP: Duration = Duration::from_secs(5);

struct Slot {
    id: u64,
    pending: Option<Open>,
    fallback: Option<Box<Fallback>>,
    _guard: Option<Box<dyn Send>>,
    delay: Option<Arc<AtomicBool>>,
    playing: Playing,
    source_position: u64,
    external: bool,
    offset: i64,
    marker: u64,
    seekable: bool,
    shared: bool,
    seek: u64,
    ghost: bool,
    paused: bool,
    end: Option<u64>,
    produced: bool,
    opened: bool,
    near_end: bool,
    eof: bool,
    failed: bool,
    error: Option<TrackError>,
    // At the splice, the transcoders may all wake up on the same tick.
    // The first three frames give them 60 ms to resume.
    first: Vec<Frame>,
}

impl Slot {
    fn new(id: u64, track: &mut Track) -> Self {
        let position = if track.seekable {
            track.options.position.max(0) as u64
        } else {
            0
        };
        Self {
            id,
            pending: None,
            fallback: track.fallback.take(),
            _guard: track.guard.take(),
            delay: track.delay.take(),
            playing: Playing {
                info: track.info.clone(),
                position,
                duration: track.info.length,
            },
            seekable: track.seekable,
            shared: track.shared,
            source_position: position,
            external: track.external,
            offset: 0,
            marker: u64::MAX,
            seek: u64::from(position != 0),
            ghost: false,
            paused: track.options.paused,
            end: track
                .options
                .end_time
                .map(|t| t as u64)
                .filter(|&t| t > position),
            produced: false,
            opened: false,
            near_end: false,
            eof: false,
            failed: false,
            error: None,
            first: Vec::new(),
        }
    }

    fn ready_for_next(&self) -> bool {
        self.near_end || self.eof
    }

    fn check_marker(&mut self, state: MarkerState, events: &mut VecDeque<Event>) {
        if self.source_position >= self.marker {
            self.marker = u64::MAX;
            let mut p = self.playing.clone();
            p.position = self.source_position;
            events.push_back(Event::Marker(p, state));
        }
    }

    fn take_open(&mut self) -> Option<(u64, Open)> {
        Some((self.id, self.pending.take()?))
    }

    fn advance_source(&mut self, ms: u64, lead: u64) -> bool {
        let duration = Some(self.playing.duration).filter(|d| (1..i64::MAX).contains(d));
        // `endTime` cuts the track before its end, and also bounds a live stream.
        let last = self.end.into_iter().chain(duration.map(|d| d as u64)).min();
        if !self.near_end && last.is_some_and(|last| ms.saturating_add(lead) >= last) {
            self.near_end = true;
            return true;
        }
        false
    }
}

struct State {
    effects: Option<Box<Effects>>,
    current: Option<Slot>,
    next: Option<Slot>,
    generation: u64,
    queue: VecDeque<Frame>,
    capacity: usize,
    sent: u64,
    volume: i32,
    volume_version: u64,
    ramp_from: i32,
    ramp_start: u64,
    filters: Filters,
    filter_version: u64,
    paused: bool,
    stuck: bool,
    last_frame: Instant,
    last_request: Instant,
    events: VecDeque<Event>,
}

impl State {
    fn slot(&self, id: u64) -> Option<&Slot> {
        self.current
            .iter()
            .chain(&self.next)
            .find(|s| s.id == id)
            .or_else(|| self.mix()?.tail.as_ref().filter(|s| s.id == id))
    }

    fn slot_mut(&mut self, id: u64) -> Option<&mut Slot> {
        self.current
            .iter_mut()
            .chain(&mut self.next)
            .find(|s| s.id == id)
            .or_else(|| {
                self.effects
                    .as_mut()?
                    .mix
                    .as_mut()?
                    .tail
                    .as_mut()
                    .filter(|s| s.id == id)
            })
    }

    fn level(&self, sequence: u64) -> i32 {
        let i = sequence.saturating_sub(self.ramp_start).min(50) as i32;
        (self.ramp_from * (50 - i) + self.volume * i) / 50
    }

    fn needs_refill(&self) -> bool {
        self.queue.is_empty()
            || self.queue.len() == self.capacity * 3 / 4
            || self.queue.len() == EXTERNAL_FRAMES * 3 / 4
                && self.current.as_ref().is_some_and(|s| s.external)
            || self
                .effects
                .as_ref()
                .is_some_and(|e| e.ramp.is_some() || e.mix.is_some() && self.queue.len() <= 4)
    }

    fn start(&mut self, mut slot: Slot) {
        self.stuck = false;
        self.last_frame = Instant::now();
        self.last_request = self.last_frame;
        self.paused = slot.paused;
        self.events.push_back(Event::Start(slot.playing.clone()));
        if let Some(error) = slot.error.take() {
            self.events
                .push_back(Event::Exception(slot.playing.clone(), error));
        }
        if !slot.first.is_empty() {
            for mut f in std::mem::take(&mut slot.first) {
                f.sequence = self.sent + self.queue.len() as u64 + 1;
                self.queue.push_back(f);
            }
            self.volume_version += 1;
        }
        self.current = Some(slot);
    }

    fn end(&mut self, reason: EndReason, keep_audio: bool) {
        self.reset_effects();
        if !keep_audio {
            self.queue.clear();
        }
        if !reason.may_start_next() {
            self.next = None;
        }
        if let Some(mut slot) = self.current.take() {
            // The client receives the end position that the voice queue would have read.
            if keep_audio && let Some(last) = self.queue.back().filter(|f| f.id == slot.id) {
                slot.playing.position = last.time.saturating_add_signed(slot.offset);
            }
            self.events.push_back(Event::End(slot.playing, reason));
            if let Some(next) = self.next.take() {
                self.start(next);
            }
        }
    }

    fn consume(&mut self, now: Instant) {
        let Some(frame) = self.queue.pop_front() else {
            return;
        };
        self.sent += 1;
        self.last_request = now;
        self.last_frame = now;
        if self
            .mix()
            .is_some_and(|m| m.incoming == frame.id && m.tail.is_none())
        {
            self.midpoint(&frame);
        }
        let mixing = self.mix().is_some();
        let ramping = self
            .effects
            .as_ref()
            .is_some_and(|e| e.ramp.is_some() || !e.rest.is_empty());
        if let Some(slot) = &mut self.current
            && frame.id == slot.id
            && !slot.ghost
        {
            if !mixing
                && slot
                    .end
                    .is_some_and(|end| frame.time.saturating_add_signed(slot.offset) >= end)
            {
                self.end(EndReason::Finished, false);
            } else {
                slot.playing.position = frame.time.saturating_add_signed(slot.offset);
                slot.source_position = frame.source_time;
                // A line located after the last sample must not
                // push back the early end event until the queue is empty.
                let armed = slot.eof
                    && slot.marker != u64::MAX
                    && self.queue.back().unwrap_or(&frame).source_time >= slot.marker;
                slot.check_marker(MarkerState::Reached, &mut self.events);
                if slot.eof
                    && !mixing
                    && !ramping
                    && !armed
                    && !slot
                        .end
                        .is_some_and(|end| self.queue.back().is_some_and(|f| f.time >= end))
                {
                    self.end(EndReason::Finished, true);
                }
            }
        }
    }

    fn provide(&mut self, packet: &mut [u8], now: Instant, threshold: u64) -> Option<(usize, u64)> {
        self.last_request = now;
        if self.silent() {
            return None;
        }
        // At most one transition to the pre-opened track during this request.
        for _ in 0..2 {
            if let Some(frame) = self.queue.front() {
                let output = frame.write(packet)?;
                self.consume(now);
                return Some(output);
            }
            let slot = self.current.as_ref()?;
            if !slot.eof
                || self.mix().is_some_and(|m| m.outgoing == slot.id)
                || self
                    .effects
                    .as_ref()
                    .is_some_and(|e| e.ramp.is_some() || !e.rest.is_empty())
            {
                if !slot.external
                    && !self.stuck
                    && now.duration_since(self.last_frame) > Duration::from_millis(threshold)
                {
                    let delay = slot.delay.as_ref().filter(|_| !slot.opened);
                    if delay.is_some_and(|d| d.load(Ordering::Relaxed)) {
                        self.last_frame = now;
                        return None;
                    }
                    // Releasing the guard wakes the source. Its thread can then resume
                    // in the host without announcing a stall to the client.
                    if slot.fallback.is_some() && slot._guard.is_some() && self.mix().is_none() {
                        self.last_frame = now;
                        self.current.as_mut()?._guard.take();
                        return None;
                    }
                    let playing = slot.playing.clone();
                    if let Some(m) = self.mix_mut() {
                        m.abandoned = true;
                        let old = m.outgoing;
                        if let Some(a) = self.slot_mut(old) {
                            a._guard.take();
                        }
                    }
                    self.stuck = true;
                    self.events.push_back(Event::Stuck(playing, threshold));
                }
                return None;
            }
            let reason = if slot.failed && !slot.produced {
                EndReason::LoadFailed
            } else {
                EndReason::Finished
            };
            self.end(reason, true);
            if self.paused {
                break;
            }
        }
        None
    }
}

type Listener = Arc<dyn Fn(&Event) + Send + Sync>;

// A copy of the head, without extra lead. After delivery,
// the first access to the state confirms the removal and any markers.
#[derive(Default)]
struct Head {
    frame: Option<Frame>,
    delivered: Option<Instant>,
}

impl Head {
    fn refresh(&mut self, s: &State) {
        // A sent frame stays at the head of the queue until it is confirmed.
        // Republishing it would play it twice.
        if self.delivered.is_some() {
            return;
        }
        self.frame = s
            .queue
            .front()
            .filter(|f| {
                !s.silent()
                    && !s.current.as_ref().is_some_and(|slot| slot.ghost)
                    && s.events.capacity() - s.events.len() >= 5
                    && f.level == s.level(f.sequence)
            })
            .cloned();
    }

    fn take(&mut self, packet: &mut [u8]) -> Option<(usize, u64)> {
        let output = self.frame.as_ref()?.write(packet)?;
        self.frame = None;
        self.delivered = Some(Instant::now());
        Some(output)
    }
}

struct Shared {
    config: Config,
    state: Mutex<State>,
    head: Mutex<Head>,
    wake: Condvar,
    listeners: Mutex<Vec<Listener>>,
    delivery: Mutex<()>,
    monitor: Thread,
}

#[cfg(test)]
thread_local! { static CLOCK_RETRIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    // Single lock order, state then head. The pacing never takes
    // the first while holding the second. A command accounts for
    // the frame already emitted and republishes the head, even without effect.
    fn control<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let mut s = self.state();
        let mut head = lock(&self.head);
        let (events, refill) = Self::commit_head(&mut s, &mut head);
        let result = change(&mut s);
        head.refresh(&s);
        drop(head);
        drop(s);
        self.notify(events, refill);
        result
    }

    fn commit_head(s: &mut State, head: &mut Head) -> (bool, bool) {
        if let Some(now) = head.delivered.take() {
            let count = s.events.len();
            s.consume(now);
            head.refresh(s);
            return (count != s.events.len(), s.needs_refill());
        }
        (false, false)
    }

    // A wakeup may yield to the monitor, which immediately requests
    // the state and the head. Release them before waking it.
    fn notify(&self, events: bool, refill: bool) {
        if events {
            self.monitor.unpark();
        }
        if events || refill {
            self.wake.notify_all();
        }
    }

    fn tracks_changed(&self) {
        self.wake.notify_all();
    }

    fn clock_state(&self) -> Option<MutexGuard<'_, State>> {
        if let Ok(state) = self.state.try_lock() {
            return Some(state);
        }
        #[cfg(test)]
        CLOCK_RETRIED.set(true);
        // On another core, the producer may already have finished. On
        // the same core, we must yield to it so that it releases the lock.
        for _ in 0..8 {
            std::hint::spin_loop();
            if let Ok(state) = self.state.try_lock() {
                return Some(state);
            }
        }
        None
    }

    fn dispatch(&self) {
        // A listener can start the next track from End, as in Java.
        thread_local! { static ACTIVE: std::cell::Cell<*const Shared> = const { std::cell::Cell::new(std::ptr::null()) }; }
        let previous = ACTIVE.replace(self);
        let _guard = (!std::ptr::eq(previous, self)).then(|| lock(&self.delivery));
        loop {
            let Some(event) = self.state().events.pop_front() else {
                break;
            };
            let listeners = lock(&self.listeners).clone();
            for listener in listeners {
                if catch_unwind(AssertUnwindSafe(|| listener(&event))).is_err() {
                    // The whole event could contain a signed URL.
                    let name = match event {
                        Event::Start(_) => "TrackStartEvent",
                        Event::End(..) => "TrackEndEvent",
                        Event::Exception(..) => "TrackExceptionEvent",
                        Event::Stuck(..) => "TrackStuckEvent",
                        Event::Marker(..) => "TrackMarker",
                    };
                    tracing::error!(
                        target: "com.sedmelluq.discord.lavaplayer.player.DefaultAudioPlayer",
                        "Handler of event {name} threw an exception."
                    );
                }
            }
        }
        ACTIVE.set(previous);
    }

    fn maintain(self: &Arc<Self>, now: Instant) {
        let (open, events, wake) = {
            let mut state = self.state();
            let mut head = lock(&self.head);
            let (changed, refill) = Self::commit_head(&mut state, &mut head);
            let mut wake = changed || refill;
            if !state.paused
                && (state.current.is_some() || !state.queue.is_empty())
                && now.saturating_duration_since(state.last_request) > Duration::from_secs(60)
            {
                head.frame = None;
                state.end(EndReason::Cleanup, false);
                wake = true;
            }
            // An end or a seek may already have promoted the pending track.
            let open = if state.open_next() {
                state.next.as_mut().and_then(Slot::take_open)
            } else {
                state.current.as_mut().and_then(Slot::take_open)
            };
            (open, !state.events.is_empty(), wake)
        };
        if wake {
            self.tracks_changed();
        }
        if let Some((id, open)) = open {
            worker::launch(self, id, open);
        }
        if events {
            self.dispatch();
        }
    }
}

// A shared wakeup is also enough when the track thread is waiting for its media.
struct Monitor {
    players: Arc<Mutex<Vec<Weak<Shared>>>>,
    thread: Thread,
}

impl Monitor {
    fn get() -> io::Result<&'static Self> {
        static INSTANCE: OnceLock<Result<Monitor, io::ErrorKind>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| {
                let players = Arc::new(Mutex::new(Vec::<Weak<Shared>>::new()));
                let list = players.clone();
                let handle = thread::Builder::new()
                    .name("player-events".into())
                    .spawn(move || {
                        let mut live = Vec::new();
                        loop {
                            thread::park_timeout(Duration::from_secs(10));
                            lock(&list).retain(|w| {
                                if let Some(p) = w.upgrade() {
                                    live.push(p);
                                    true
                                } else {
                                    false
                                }
                            });
                            let now = Instant::now();
                            for player in live.drain(..) {
                                player.maintain(now);
                            }
                        }
                    })
                    .map_err(|e| e.kind())?;
                Ok(Monitor {
                    players,
                    thread: handle.thread().clone(),
                })
            })
            .as_ref()
            .map_err(|e| io::Error::from(*e))
    }
}

pub struct Player(Arc<Shared>);

impl Player {
    pub fn new(mut config: Config) -> io::Result<Self> {
        config.opus_encoding_quality = config.opus_encoding_quality.clamp(0, 10);
        config.track_stuck_threshold_ms = config.track_stuck_threshold_ms.max(0);
        let monitor = Monitor::get()?;
        let capacity = (config.buffer_duration_ms / 20).clamp(1, 3000) as usize;
        let now = Instant::now();
        let shared = Arc::new(Shared {
            config,
            state: Mutex::new(State {
                effects: None,
                current: None,
                next: None,
                generation: 0,
                queue: VecDeque::with_capacity(capacity),
                capacity,
                sent: 0,
                volume: 100,
                volume_version: 0,
                ramp_from: 100,
                ramp_start: 0,
                filters: Filters::default(),
                filter_version: 0,
                paused: false,
                stuck: false,
                last_request: now,
                last_frame: now,
                // At most two tracks can end from the pacing.
                events: VecDeque::with_capacity(12),
            }),
            wake: Condvar::new(),
            head: Mutex::default(),
            listeners: Mutex::new(Vec::new()),
            delivery: Mutex::new(()),
            monitor: monitor.thread.clone(),
        });
        lock(&monitor.players).push(Arc::downgrade(&shared));
        Ok(Self(shared))
    }

    pub fn listen(&self, listener: impl Fn(&Event) + Send + Sync + 'static) {
        lock(&self.0.listeners).push(Arc::new(listener));
    }

    pub fn play(&self, track: Track) -> Result<(), &'static str> {
        self.launch(track, false)
    }

    pub fn set_next(&self, track: Option<Track>) -> Result<(), &'static str> {
        if let Some(track) = track {
            return self.launch(track, true);
        }
        self.0.control(|s| {
            s.cancel_next();
            s.next = None;
        });
        self.0.tracks_changed();
        Ok(())
    }

    fn launch(&self, mut track: Track, next: bool) -> Result<(), &'static str> {
        if track.options.end_time.is_some_and(|end| end <= 0) {
            return Err(INVALID_END);
        }
        let open = self.0.control(|s| {
            s.generation += 1;
            let mut slot = Slot::new(s.generation, &mut track);
            if next && s.current.is_some() {
                s.cancel_next();
                if slot.external || !s.open_next() {
                    slot.pending = Some(track.open);
                    s.next = Some(slot);
                    return None;
                }
                s.next = Some(slot);
            } else {
                if s.current.is_some() {
                    s.end(EndReason::Replaced, false);
                }
                s.start(slot);
            }
            Some((s.generation, track.open))
        });
        self.0.tracks_changed();
        self.0.dispatch();
        if let Some((id, open)) = open {
            worker::launch(&self.0, id, open);
        }
        Ok(())
    }

    /// Engine change in the middle of a track, without a new start event.
    pub fn reopen(&self, previous: &Arc<TrackInfo>, mut track: Track) {
        let open = self.0.control(|s| {
            let current = s
                .current
                .as_ref()
                .filter(|slot| Arc::ptr_eq(previous, &slot.playing.info))?;
            let position = current.playing.position;
            track.options.position = position as i64;
            track.options.end_time = current.end.map(|ms| ms as i64);
            s.generation += 1;
            s.reset_effects();
            s.queue.clear();
            s.last_frame = Instant::now();
            s.stuck = false;
            let mut slot = Slot::new(s.generation, &mut track);
            if !slot.seekable && !slot.external {
                // A live stream restarts from zero, not the listening time seen by the client.
                slot.playing.position = position;
                slot.offset = position as i64;
            }
            s.current = Some(slot);
            Some((s.generation, track.open))
        });
        if let Some((id, open)) = open {
            self.0.tracks_changed();
            worker::launch(&self.0, id, open);
        }
    }

    /// A plugin can move the track forward or backward between two updates.
    pub fn external_position(&self, info: &Arc<TrackInfo>, ms: u64) {
        self.0.control(|s| {
            let Some(slot) = s.current.as_mut().filter(|slot| {
                slot.external && slot.produced && Arc::ptr_eq(info, &slot.playing.info)
            }) else {
                return;
            };
            let position = ms.saturating_sub(s.queue.len() as u64 * 20);
            if position.abs_diff(slot.playing.position) > 80 {
                slot.offset = slot
                    .offset
                    .saturating_add((position as i64).saturating_sub(slot.playing.position as i64));
                slot.playing.position = position;
            }
        });
    }

    pub fn external_event(&self, info: &Arc<TrackInfo>, event: ExternalEvent) {
        self.0.control(|s| {
            let Some(slot) = s
                .current
                .as_ref()
                .filter(|slot| slot.external && Arc::ptr_eq(info, &slot.playing.info))
            else {
                return;
            };
            match event {
                ExternalEvent::Stuck(ms) => {
                    s.events.push_back(Event::Stuck(slot.playing.clone(), ms))
                }
                ExternalEvent::Exception(e) => s
                    .events
                    .push_back(Event::Exception(slot.playing.clone(), e)),
                ExternalEvent::End(reason) => s.end(reason, false),
            }
        });
        self.0.tracks_changed();
        self.0.dispatch();
    }

    pub fn stop(&self) {
        self.0.control(|s| s.end(EndReason::Stopped, false));
        self.0.tracks_changed();
        self.0.dispatch();
    }

    /// The live stream paused for too long for its reserve to still make sense.
    pub fn stale(&self) -> Option<Arc<TrackInfo>> {
        let s = self.0.state();
        let slot = s.current.as_ref()?;
        (s.paused
            && slot.playing.info.is_stream
            && !(slot.seekable || slot.external || slot.failed)
            && s.last_frame.elapsed() > LIVE_GAP)
            .then(|| slot.playing.info.clone())
    }

    pub fn pause(&self, paused: bool) {
        self.0.control(|s| {
            if s.paused && !paused {
                s.last_frame = Instant::now();
                s.last_request = s.last_frame;
                if let Some(m) = s.mix_mut() {
                    m.started = Instant::now();
                }
            }
            s.set_paused(paused);
        });
        self.0.wake.notify_all();
    }

    /// The sorted queue stays with the listener. The pacing only sees the next deadline.
    pub fn marker(&self, info: &Arc<TrackInfo>, at: Option<u64>) {
        let wake = self.0.control(|s| {
            if let Some(slot) = s
                .current
                .as_mut()
                .filter(|slot| Arc::ptr_eq(&slot.playing.info, info))
            {
                slot.marker = at.unwrap_or(u64::MAX);
                slot.check_marker(MarkerState::Late, &mut s.events);
                return !s.events.is_empty();
            }
            false
        });
        if wake {
            self.0.monitor.unpark();
        }
    }

    pub fn seek(&self, position: i64) {
        self.seek_for(None, position);
    }

    pub fn seek_for(&self, info: Option<&Arc<TrackInfo>>, position: i64) {
        let mut ended = false;
        let changed = self.0.control(|s| {
            let Some(slot) = s.current.as_mut().filter(|s| s.seekable && !s.failed) else {
                return false;
            };
            if info.is_some_and(|id| !Arc::ptr_eq(id, &slot.playing.info)) {
                return false;
            }
            let position = position.max(0) as u64;
            let mixing = s.abort_for_seek();
            let Some(slot) = s.current.as_mut() else {
                return false;
            };
            slot.playing.position = position;
            slot.offset = 0;
            slot.source_position = position;
            slot.check_marker(MarkerState::Bypassed, &mut s.events);
            if slot.end.is_some_and(|end| position >= end) {
                s.end(EndReason::Finished, false);
                ended = true;
            } else {
                slot.seek += 1;
                slot.eof = false;
                slot.near_end = false;
                slot.ghost = !slot.external && !mixing && self.0.config.use_seek_ghosting;
                if !slot.ghost {
                    s.queue.clear();
                }
            }
            true
        });
        if changed {
            self.0.tracks_changed();
            if ended || info.is_some() {
                self.0.monitor.unpark();
            }
            if info.is_none() {
                self.0.dispatch();
            }
        }
    }

    pub fn set_end_time(&self, end: Option<i64>) -> Result<(), &'static str> {
        if let Some(end) = end {
            if end <= 0 {
                return Err(INVALID_END);
            }
            let wake = self.0.control(|s| {
                if let Some(slot) = &mut s.current {
                    slot.end = Some(end as u64).filter(|&n| n > slot.playing.position);
                    slot.near_end = false;
                }
                s.refresh_lead()
            });
            if wake {
                self.0.monitor.unpark();
            }
        }
        Ok(())
    }

    pub fn set_volume(&self, volume: i32) {
        let volume = volume.clamp(0, 1000);
        let changed = self.0.control(|s| {
            if volume == s.volume {
                return false;
            }
            s.ramp_from = if s.current.is_none() && s.queue.is_empty() {
                volume
            } else {
                s.level(s.sent)
            };
            s.ramp_start = s.sent;
            s.volume = volume;
            s.volume_version += 1;
            true
        });
        if changed {
            self.0.wake.notify_all();
        }
    }

    pub fn set_filters(&self, filters: Filters) -> Result<(), &'static str> {
        if !filters.is_finite() {
            return Err("Non-finite filter value");
        }
        let mut s = self.0.state();
        s.filters = filters;
        s.filter_version += 1;
        let wake = s.effects.is_some() && s.refresh_lead();
        drop(s);
        self.0.notify(wake, true);
        Ok(())
    }

    pub fn status(&self) -> Status {
        let mut s = self.0.state();
        let (events, refill) = Shared::commit_head(&mut s, &mut lock(&self.0.head));
        let status = Status {
            track: s.current.as_ref().map(|slot| slot.playing.clone()),
            next: s.next.as_ref().map(|slot| slot.playing.info.clone()),
            paused: s.paused,
            volume: s.volume,
            buffered: s.queue.len(),
            opening: s.current.as_ref().is_some_and(|slot| !slot.opened),
            transition: s.effects.as_ref().and_then(|e| e.transition),
            pause_effect: s.effects.as_ref().and_then(|e| e.pause_effect),
            skip_to_next: s.effects.as_ref().is_some_and(|e| e.skip.is_some()),
        };
        drop(s);
        self.0.notify(events, refill);
        status
    }

    /// Size and position in ms of the frame, or nothing. Allow for MAX_PACKET bytes. A buffer that is
    /// too small consumes nothing. No decoder, encoder or listener call here.
    pub fn provide(&self, packet: &mut [u8]) -> Option<(usize, u64)> {
        match self.try_provide(packet) {
            Poll::Ready(frame) => frame,
            Poll::Pending => None,
        }
    }

    /// The pacing retries a busy read after the other voices.
    pub fn try_provide(&self, packet: &mut [u8]) -> Poll<Option<(usize, u64)>> {
        let start = Instant::now();
        let mut s = match self.0.clock_state() {
            Some(s) => s,
            None => {
                if let Ok(mut head) = self.0.head.try_lock()
                    && head.frame.is_some()
                {
                    let output = head.take(packet);
                    drop(head);
                    if output.is_some() {
                        self.0.monitor.unpark();
                    }
                    return Poll::Ready(output);
                }
                return Poll::Pending;
            }
        };
        let Ok(mut head) = self.0.head.try_lock() else {
            return Poll::Pending;
        };
        let (events, refill) = Shared::commit_head(&mut s, &mut head);
        let count = s.events.len();
        // A burst of concurrent commands must never cause
        // a reallocation on the pacing thread.
        if s.events.capacity() - count < 5 {
            drop(head);
            drop(s);
            self.0.notify(true, refill);
            return Poll::Pending;
        }
        let n = s.provide(packet, start, self.0.config.track_stuck_threshold_ms as u64);
        let events = events || s.events.len() != count;
        let refill = refill || n.is_some() && s.needs_refill();
        head.refresh(&s);
        drop(head);
        drop(s);
        self.0.notify(events, refill);
        Poll::Ready(n)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let mut s = self.0.state();
        s.current = None;
        s.next = None;
        s.effects = None;
        s.queue.clear();
        drop(s);
        self.0.tracks_changed();
    }
}

#[cfg(test)]
mod tests;

/// The private audio chain, visible only to the `fuzz/` targets.
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn pipeline<'a>(
        quality: crate::Quality,
        filters: crate::filters::Filters,
        seek: u64,
        blocks: impl Iterator<Item = (media::Format, media::Block<'a>)>,
    ) {
        crate::audio::fuzz(quality, filters, seek, blocks)
    }
}
