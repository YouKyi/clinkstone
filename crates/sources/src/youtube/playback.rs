use super::format::{Format, media_url};
use super::*;
use crate::{ByteSource, HttpInput, Interruption};
use media::Block;
use std::io;
use tokio::time::{sleep, timeout_at};

const REFUSED: &str = "Not success status code: 403";
const BODY_IDLE: Duration = Duration::from_secs(10);
const LIMIT: Duration = Duration::from_secs(45);
const ATTEMPTS: usize = 12;

type Replacement = Arc<std::sync::Mutex<Option<(Resource, Interruption)>>>;

pub(super) fn set(url: &mut Url, params: &[(&str, String)]) {
    let mut pairs = url
        .query_pairs()
        .filter(|(k, _)| !params.iter().any(|(name, _)| k == name))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect::<Vec<_>>();
    pairs.extend(params.iter().map(|(k, v)| ((*k).into(), v.clone())));
    url.set_query(None);
    url.query_pairs_mut().extend_pairs(pairs);
}

fn bad_range() -> TrackError {
    fail("Invalid response to range request")
}
fn not_playable() -> TrackError {
    fail("This video cannot be played").caused_by(
        "java.lang.RuntimeException: None of the registered clients supports loading of formats",
    )
}

#[derive(Clone)]
pub(super) struct Resource {
    pub session: Arc<Session>,
    // A retry must walk through the rest of the order chosen at opening.
    order: Arc<[usize]>,
    index: usize,
    pub format: Format,
    pub id: String,
    pub user: Option<Arc<Value>>,
}

impl Resource {
    pub fn url(&self) -> Url {
        self.format.url.clone()
    }
    pub fn range(&self, position: u64) -> (Url, u64) {
        let mut url = self.url();
        let end = position
            .saturating_add(self.session.data.api.block_bytes)
            .min(self.format.size.unwrap_or(u64::MAX));
        if !url.as_str().contains("rn=") {
            set(&mut url, &[("range", format!("{position}-{end}"))]);
        }
        (url, end)
    }
    pub async fn download(
        &self,
        mut url: Url,
        probe: bool,
        file_position: Option<u64>,
        live: Option<(&crate::stream::Range, u64, bool)>,
    ) -> Result<Response, TrackError> {
        for _ in 0..=10 {
            let mut r = self.session.request(url.as_str())?;
            r.buffered_file = file_position.is_some();
            r.media = file_position.is_some_and(|pos| pos > 0);
            if probe {
                r.headers
                    .insert(header::RANGE, header::HeaderValue::from_static("bytes=0-0"));
            }
            if let Some((range, pos, fresh)) = live {
                range.apply(&mut r, pos, fresh)?;
            }
            let mut res = self
                .session
                .send(r, live.is_some().then(http::Timeouts::default))
                .await?;
            match res.redirect().map_err(|_| bad_range())? {
                Some(next) => url = media_url(&next)?,
                None => {
                    // Do not keep the private parameters in the descriptor read by the caller.
                    if live.is_none() {
                        res.url.clear()
                    }
                    return Ok(res);
                }
            }
        }
        Err(bad_range())
    }
    async fn probe_size(&mut self) {
        if self.format.size.is_none()
            && self.format.itag == 18
            && let Ok(r) = self.download(self.url(), true, None, None).await
            && r.success()
        {
            self.format.size = r
                .header("content-range")
                .and_then(|s| s.rsplit_once('/')?.1.parse::<u64>().ok())
                .filter(|n| *n > 0 && *n < i64::MAX as u64);
        }
    }
}

pub struct Stream {
    resource: Resource,
    response: Option<Response>,
    end: u64,
    pos: u64,
    rest: bool,
    budget: Budget,
    validator: Option<String>,
    replacement: Replacement,
}

#[derive(Default)]
struct Budget {
    minute: u64,
    last: u64,
    attempts: usize,
    spent: Duration,
}

enum Pass {
    Connected(usize),
    Retry,
    Stop,
}

struct Repair {
    initial: usize,
    unavailable: Vec<usize>,
    failure: TrackError,
    event: Option<Interruption>,
}

fn status(error: &TrackError) -> Option<u16> {
    error
        .message
        .strip_prefix("Not success status code: ")
        .or_else(|| {
            error
                .message
                .strip_prefix("Invalid status code for player api response: ")
        })?
        .parse()
        .ok()
}

fn transient(error: &TrackError) -> bool {
    error.message == REFUSED || matches!(error.reason, Some(Reason::Network | Reason::Unavailable))
}

impl Repair {
    fn new(initial: usize, failure: TrackError) -> Self {
        let code = status(&failure);
        let cause = match failure.message.as_str() {
            _ if code.is_some() => "http",
            "java.io.EOFException" => "eof",
            "java.net.SocketTimeoutException: Read timed out" => "timeout",
            _ => "reset",
        };
        Self {
            initial,
            unavailable: Vec::new(),
            failure,
            event: Some(Interruption::new(cause, code)),
        }
    }

    fn failed(&mut self, e: TrackError) {
        if let Some(event) = &mut self.event {
            event.status = status(&e);
        }
        self.failure = e;
    }
}

impl Budget {
    fn interrupted(&mut self, pos: u64) {
        // Same average bitrate as the reserve: a pause or network wait rearms nothing.
        if self.minute != 0 && pos.saturating_sub(self.last) >= self.minute {
            self.attempts = 0;
            self.spent = Duration::ZERO;
        }
        self.last = pos;
    }
}

#[test]
fn minute_without_failure_rearms_both_limits() {
    let mut budget = Budget {
        minute: 900_000,
        last: 100,
        attempts: ATTEMPTS,
        spent: LIMIT,
    };
    budget.interrupted(900_099);
    assert_eq!(budget.attempts, ATTEMPTS);
    assert_eq!(budget.spent, LIMIT);
    budget.interrupted(1_800_099);
    assert_eq!(budget.attempts, 0);
    assert_eq!(budget.spent, Duration::ZERO);
}
impl Stream {
    pub fn content_type(&self) -> &str {
        &self.resource.format.mime
    }
    pub fn content_length(&self) -> u64 {
        self.resource.format.size.unwrap_or(i64::MAX as u64)
    }
    fn at(resource: Resource, pos: u64, replacement: Replacement, length: i64) -> Self {
        let minute = match (resource.format.size, length) {
            (Some(size), ms) if ms > 0 && ms != track::UNKNOWN_LENGTH => {
                size.saturating_mul(60_000).div_ceil(ms as u64)
            }
            _ => 0,
        };
        Self {
            resource,
            response: None,
            end: pos,
            pos,
            rest: false,
            budget: Budget {
                minute,
                ..Default::default()
            },
            validator: None,
            replacement,
        }
    }

    async fn connect(&mut self) -> Result<(), TrackError> {
        let (url, end) = self.resource.range(self.pos);
        let mut r = self
            .resource
            .download(url.clone(), false, (!self.rest).then_some(self.pos), None)
            .await?;
        if !self.rest && self.pos == 0 && r.status >= 500 {
            r = self.resource.download(url, false, Some(0), None).await?
        }
        if !r.success() || self.rest && self.pos == 0 && r.status != 200 {
            return Err(fail(format!("Not success status code: {}", r.status))
                .because(Reason::http(r.status)));
        }
        let max = self
            .resource
            .format
            .size
            .unwrap_or(u64::MAX)
            .min(end.saturating_add(1));
        if self.pos >= max || r.compressed || r.size.is_some_and(|n| n > max - self.pos) {
            return Err(bad_range());
        }
        if let Some(value) = r.header("content-range") {
            let (span, total) = value
                .strip_prefix("bytes ")
                .and_then(|s| s.split_once('/'))
                .ok_or_else(bad_range)?;
            let (first, last) = span.split_once('-').ok_or_else(bad_range)?;
            let last = last.parse::<u64>().map_err(|_| bad_range())?;
            if first.parse::<u64>() != Ok(self.pos)
                || last < self.pos
                || last >= max
                || r.size.is_some_and(|n| n != last - self.pos + 1)
                || self
                    .resource
                    .format
                    .size
                    .is_some_and(|n| total != "*" && total.parse::<u64>() != Ok(n))
            {
                return Err(bad_range());
            }
        }
        if let Some(tag) = r.header("etag").or_else(|| r.header("last-modified")) {
            if self.validator.as_ref().is_some_and(|old| *old != tag) {
                return Err(bad_range());
            }
            self.validator = Some(tag);
        }
        if !self.rest {
            r.idle = r.idle.max(BODY_IDLE);
        }
        self.end = end;
        self.response = Some(r);
        Ok(())
    }

    async fn resume(
        &mut self,
        failure: TrackError,
        retry_url: bool,
        out: &mut [u8],
    ) -> Result<usize, TrackError> {
        self.budget.interrupted(self.pos);
        let mut repair = Repair::new(self.resource.order[self.resource.index], failure);
        let start = Instant::now();
        let until = start + LIMIT.saturating_sub(self.budget.spent);
        let attempts = async {
            // Stagger the players before requesting the same byte again from the current address.
            if retry_url && self.budget.attempts < ATTEMPTS {
                sleep(Duration::from_millis(rand::random_range(100..=550))).await;
                self.budget.attempts += 1;
                match self.reconnect(out).await {
                    Ok(n) => return Some(n),
                    Err(e) => repair.failed(e),
                }
            }
            let mut delay = 0u64;
            while self.budget.attempts < ATTEMPTS && Instant::now() < until {
                if delay > 0 {
                    let ms = rand::random_range(delay..=delay * 5 / 4);
                    sleep(Duration::from_millis(ms)).await;
                    if Instant::now() >= until {
                        break;
                    }
                }
                delay = (delay * 2).clamp(500, 4000);
                self.budget.attempts += 1;
                match self.refresh(&mut repair, out).await {
                    Pass::Connected(n) => return Some(n),
                    Pass::Retry => continue,
                    Pass::Stop => break,
                }
            }
            None
        };
        let Some(n) = timeout_at(until, attempts).await.ok().flatten() else {
            return Err(repair.failure);
        };
        self.budget.spent += start.elapsed();
        if let Some(mut event) = repair.event {
            event.recovered = n > 0;
        }
        Ok(n)
    }

    // A fallback failure must not hide the failure of the current profile.
    async fn refresh(&mut self, repair: &mut Repair, out: &mut [u8]) -> Pass {
        let s = self.resource.session.clone();
        let initial = repair.initial;
        let denied = repair.failure.message == REFUSED && !self.resource.format.expired();
        s.forget(&s.profiles[initial], &self.resource.id);
        for index in self.resource.index..self.resource.order.len() {
            let order = Arc::make_mut(&mut self.resource.order);
            let _trial = s.probe_next(&mut order[index..]);
            let profile = order[index];
            if repair.unavailable.contains(&profile) {
                continue;
            }
            let p = &s.profiles[profile];
            let result = s
                .resolve_format(p, &self.resource.id, self.resource.user.as_deref())
                .await;
            match result {
                Ok(format) if format.compatible(&self.resource.format) => {
                    let old = std::mem::replace(&mut self.resource.format, format);
                    let had_validator = self.validator.is_some();
                    match self.reconnect(out).await {
                        Ok(n) => {
                            self.resource.index = index;
                            if !format::track_token(self.resource.user.as_deref()) {
                                p.availability.ready();
                            }
                            p.counters.record(None, false);
                            return Pass::Connected(n);
                        }
                        Err(e) => {
                            p.counters.record(Some(&e), false);
                            if profile == initial {
                                if denied
                                    && e.message == REFUSED
                                    && !self.resource.format.expired()
                                    && !format::track_token(self.resource.user.as_deref())
                                {
                                    p.availability.refused();
                                }
                                repair.failed(e);
                            } else {
                                self.resource.format = old;
                                if !had_validator {
                                    self.validator = None;
                                }
                            }
                        }
                    }
                }
                Ok(format) if profile != initial && !format.live(false) => {
                    // The bytes of two representations do not splice together. The track thread
                    // will reopen the container at the time of the samples already returned to the player.
                    let next = Resource {
                        index,
                        format,
                        ..self.resource.clone()
                    };
                    *self.replacement.lock().unwrap_or_else(|e| e.into_inner()) =
                        repair.event.take().map(|e| (next, e));
                    return Pass::Stop;
                }
                Ok(_) => continue,
                Err(e) => {
                    p.counters.record(Some(&e), false);
                    if profile == initial {
                        let stop = e.message == PRIVATE
                            || matches!(e.reason, Some(Reason::Denied | Reason::Missing));
                        if stop || transient(&e) {
                            repair.failed(e);
                        }
                        if stop {
                            return Pass::Stop;
                        }
                    } else if e.message == PRIVATE {
                        return Pass::Stop;
                    } else {
                        repair.unavailable.push(profile);
                    }
                }
            }
        }
        if transient(&repair.failure) {
            Pass::Retry
        } else {
            Pass::Stop
        }
    }

    // The headers alone do not prove that the server has resumed sending the file.
    async fn reconnect(&mut self, out: &mut [u8]) -> Result<usize, TrackError> {
        self.connect().await?;
        self.body(out).await
    }

    async fn body(&mut self, out: &mut [u8]) -> Result<usize, TrackError> {
        let r = self.response.as_mut().ok_or_else(bad_range)?;
        let left = self
            .resource
            .format
            .size
            .unwrap_or(u64::MAX)
            .min(self.end.saturating_add(1))
            .saturating_sub(self.pos);
        let take = out.len().min(left as usize);
        if take == 0 {
            return Err(bad_range());
        }
        let error = match r.read(&mut out[..take]).await {
            Ok(0) if self.resource.format.size.is_none() => return Ok(0),
            Ok(0) => io::ErrorKind::UnexpectedEof,
            Ok(n) => {
                self.pos += n as u64;
                if self
                    .resource
                    .format
                    .size
                    .is_some_and(|size| self.end < size)
                    && self.pos.saturating_add((take + take / 2) as u64) >= self.end
                {
                    self.response = None;
                }
                return Ok(n);
            }
            Err(e) => e.kind(),
        };
        self.response = None;
        let message = match error {
            io::ErrorKind::ConnectionReset => "java.net.SocketException: Connection reset",
            io::ErrorKind::UnexpectedEof => "java.io.EOFException",
            io::ErrorKind::TimedOut => "java.net.SocketTimeoutException: Read timed out",
            _ => return Err(fail("java.io.IOException").because(Reason::Network)),
        };
        if self.rest {
            return Err(fail("java.io.EOFException").because(Reason::Unavailable));
        }
        Err(fail(message).because(Reason::Network))
    }

    pub async fn read(&mut self, out: &mut [u8]) -> Result<usize, TrackError> {
        if out.is_empty() || self.resource.format.size.is_some_and(|n| self.pos >= n) {
            return Ok(0);
        }
        if self.response.is_none()
            && let Err(e) = Box::pin(self.connect()).await
        {
            if self.rest {
                return Err(e);
            }
            return Box::pin(self.resume(e, false, out)).await;
        }
        match self.body(out).await {
            Err(e) if !self.rest && transient(&e) => Box::pin(self.resume(e, true, out)).await,
            result => result,
        }
    }
}
impl ByteSource for Stream {
    const FIXED_BUFFER: bool = true;

    fn read_wait(&self) -> Duration {
        // If socketTimeoutMs is high, let the retry finish before the per-KiB guard.
        let idle = self.response.as_ref().map_or(BODY_IDLE, |r| r.idle);
        idle.saturating_add(LIMIT + Duration::from_secs(1))
    }

    async fn read(&mut self, out: &mut [u8]) -> Result<usize, TrackError> {
        self.read(out).await
    }
}

impl Session {
    async fn resolve_format(
        self: &Arc<Self>,
        p: &Profile,
        id: &str,
        user: Option<&Value>,
    ) -> Result<Format, TrackError> {
        let value = self.player(p, id, true, user).await?;
        self.select(p, &value, None).await?.ok_or_else(not_playable)
    }

    fn start(
        self: &Arc<Self>,
        track: &Track,
        on: &Playback,
        order: Arc<[usize]>,
        index: usize,
        format: Format,
    ) -> Result<Box<dyn Reader>, TrackError> {
        let can_switch = index + 1 < order.len();
        let resource = Resource {
            session: self.clone(),
            order,
            index,
            format,
            id: track.info.identifier.clone(),
            user: on.user_data.clone(),
        };
        if resource.format.live(track.info.is_stream) {
            return live::open(on, resource, track.info.is_stream);
        }
        let replacement = Replacement::default();
        let reader = Self::file(on, resource, track.info.length, replacement.clone())?;
        if can_switch {
            return Ok(Box::new(Recovering {
                reader,
                next: None,
                replacement,
                on: on.clone(),
                length: track.info.length,
                clock: Clock::default(),
                tail: Vec::new(),
            }));
        }
        Ok(reader)
    }

    fn file(
        on: &Playback,
        mut resource: Resource,
        length: i64,
        replacement: Replacement,
    ) -> Result<Box<dyn Reader>, TrackError> {
        if resource.format.size.is_none() {
            on.wait(async {
                resource.probe_size().await;
                Ok(())
            })?;
        }
        let size = resource.format.size;
        let webm = resource.format.mime.ends_with("/webm");
        let buffer = resource
            .session
            .options
            .frame_buffer_duration_ms
            .max(30_000);
        let mut stream = Stream::at(resource.clone(), 0, replacement.clone(), length);
        on.wait(stream.connect())?;
        let input = HttpInput::with_seek(
            on,
            stream,
            move |pos| Stream::at(resource.clone(), pos, replacement.clone(), length),
            size,
            buffer,
            length,
        );
        media::open(if webm { "matroska/webm" } else { "mp4" }, input)
    }

    pub fn open(
        self: &Arc<Self>,
        track: &Track,
        on: &Playback,
    ) -> Result<Box<dyn Reader>, TrackError> {
        let id = &track.info.identifier;
        if !id::video_id(id) {
            return Err(suspicious(MISMATCH));
        }
        let mut failures = Vec::new();
        let mut refused_profiles = Vec::new();
        let mut event: Option<Interruption> = None;
        for fresh in [false, true] {
            let mut order: Arc<[usize]> = self.video_profiles(None).into();
            for index in 0..order.len() {
                if on.stopped() {
                    return Err(crate::stopped());
                }
                let _trial = self.probe_next(&mut Arc::make_mut(&mut order)[index..]);
                let profile = order[index];
                if fresh && !refused_profiles.contains(&profile) {
                    continue;
                }
                let p = &self.profiles[profile];
                // The analysis of the script and the announced ads can exceed the stuck threshold.
                // Many bots would then skip a track that is about to start.
                on.delay.store(p.sealed(), Ordering::Relaxed);
                let mut cached = if fresh || track.info.is_stream {
                    None
                } else {
                    self.cached(p, id, on.user_data.as_deref())
                };
                let mut retry = true;
                let mut denied = false;
                let result = loop {
                    let from_cache = cached.is_some();
                    let format = match cached.take() {
                        Some(format) => format,
                        None => {
                            match on.wait(self.resolve_format(p, id, on.user_data.as_deref())) {
                                Ok(format) => format,
                                Err(e) => break Err(e),
                            }
                        }
                    };
                    let expired = format.expired();
                    let result = self.start(track, on, order.clone(), index, format);
                    let Err(e) = &result else {
                        if !format::track_token(on.user_data.as_deref()) {
                            p.availability.ready();
                        }
                        break result;
                    };
                    if from_cache {
                        self.forget(p, id);
                    }
                    let refused = e.message == REFUSED;
                    if !fresh && !retry && refused {
                        refused_profiles.push(profile);
                    }
                    if denied
                        && refused
                        && !expired
                        && !format::track_token(on.user_data.as_deref())
                    {
                        p.availability.refused();
                    }
                    if !retry || (!from_cache && !refused) {
                        break result;
                    }
                    denied = refused && !expired;
                    retry = false;
                };
                p.counters.record(result.as_ref().err(), false);
                crate::PlaybackStats::youtube(p.name, result.is_ok());
                match result {
                    Ok(reader) => {
                        if let Some(mut e) = event {
                            e.recovered = true;
                            self.client.report("denied", 1, true);
                        }
                        return Ok(reader);
                    }
                    Err(e) if e.message == PRIVATE => return Err(e),
                    Err(e) => failures.push((profile, e)),
                }
            }
            if fresh {
                self.client.report("denied", 1, false);
                break;
            }
            if refused_profiles.is_empty() {
                break;
            }
            failures.retain(|(profile, _)| !refused_profiles.contains(profile));
            event = Some(Interruption::new("http", Some(403)));
            on.wait(async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok(())
            })?;
        }
        failures.sort_unstable_by_key(|(i, _)| *i);
        let reason = diagnostic(&failures);
        let mut errors = String::new();
        for (profile, e) in failures {
            self.append_error(&self.profiles[profile], &e, &mut errors);
        }
        if errors.is_empty() {
            return Err(not_playable());
        }
        let mut error = suspicious(&errors).caused_by(format!(
            "dev.lavalink.youtube.AllClientsFailedException: {errors}"
        ));
        error.reason = reason;
        Err(error)
    }
}

impl YouTube {
    pub async fn stream(
        &self,
        id: &str,
        itag: Option<i32>,
        with_client: Option<&str>,
    ) -> Result<Stream, RestError> {
        let s = self.registered()?;
        if !s.profiles.iter().any(Profile::playable) {
            return Err(RestError::bad(
                "None of the registered clients supports format loading.",
            ));
        }
        if !id::video_id(id) {
            return Err(RestError::bad(MISMATCH));
        }
        let mut found = false;
        let mut failed = false;
        for (index, p) in s.profiles.iter().enumerate().filter(|(_, p)| p.playable()) {
            if with_client.is_some_and(|name| !name.eq_ignore_ascii_case(s.identity(p).id())) {
                continue;
            }
            let v = match s
                .player(p, id, true, None)
                .await
                .inspect_err(|e| p.counters.record(Some(e), false))
            {
                Ok(v) => v,
                Err(e) if e.message == PRIVATE => {
                    return Err(RestError::bad(
                        "This video cannot be loaded. Reason: This is a private video.",
                    ));
                }
                Err(_) => {
                    failed = true;
                    continue;
                }
            };
            let data = &v["streamingData"];
            if !http::data::values(&data["formats"])
                .chain(http::data::values(&data["adaptiveFormats"]))
                .any(|v| v.get("url").is_some() || p.sealed() && v.get("signatureCipher").is_some())
            {
                p.counters.record(None, true);
                continue;
            }
            found = true;
            let Some(format) = s
                .select(p, &v, itag)
                .await
                .inspect_err(|e| p.counters.record(Some(e), false))?
            else {
                p.counters.record(None, true);
                continue;
            };
            let mut stream = Stream::at(
                Resource {
                    session: s.clone(),
                    order: Arc::from([index]),
                    index: 0,
                    format,
                    id: id.into(),
                    user: None,
                },
                0,
                Replacement::default(),
                0,
            );
            stream.rest = true;
            let connected = stream.connect().await;
            p.counters.record(connected.as_ref().err(), false);
            match connected {
                Ok(()) => return Ok(stream),
                Err(e) if e.message.starts_with("Not success status code:") => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(if found {
            RestError::bad("No formats found with the requested itag.")
        } else if failed {
            RestError::server("This video cannot be loaded")
        } else {
            RestError::bad("Could not find formats for the requested videoId.")
        })
    }
}

// The HTTP producer is ahead. Only the delivered blocks count after a format change.
#[derive(Default)]
struct Clock {
    ms: u64,
    remainder: u64,
}
impl Clock {
    fn advance(&mut self, f: media::Format, block: Block<'_>) {
        let channels = u64::from(f.channels).max(1);
        let (samples, rate) = match block {
            Block::Opus(p) => {
                // Duration from the Opus TOC. The decoder of the media crate has already validated this packet.
                let Some(&toc) = p.first() else { return };
                let frames = match toc & 3 {
                    0 => 1,
                    1 | 2 => 2,
                    _ => u64::from(p.get(1).copied().unwrap_or(0) & 63),
                };
                let n = match toc >> 3 {
                    0..=11 => [480, 960, 1920, 2880][(toc >> 3 & 3) as usize],
                    12..=15 => 480 << (toc >> 3 & 1),
                    _ => 120 << (toc >> 3 & 3),
                };
                (n * frames, 48_000)
            }
            Block::I16(p) => (p.len() as u64 / channels, u64::from(f.sample_rate).max(1)),
            Block::F32(p) => (p.len() as u64 / channels, u64::from(f.sample_rate).max(1)),
        };
        let total = samples.saturating_mul(1000).saturating_add(self.remainder);
        self.ms = self.ms.saturating_add(total / rate);
        self.remainder = total % rate;
    }
}

struct Recovering {
    reader: Box<dyn Reader>,
    next: Option<Box<dyn Reader>>,
    on: Playback,
    length: i64,
    replacement: Replacement,
    clock: Clock,
    tail: Vec<f32>,
}
impl Recovering {
    // The first block of the new player can still be borrowed until the next call.
    fn adopt(&mut self) {
        if let Some(reader) = self.next.take() {
            self.reader = reader
        }
    }
}
impl Reader for Recovering {
    fn format(&self) -> media::Format {
        self.next.as_ref().unwrap_or(&self.reader).format()
    }
    fn duration(&self) -> Option<u64> {
        self.next.as_ref().unwrap_or(&self.reader).duration()
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        self.adopt();
        let at = self.reader.seek(ms)?;
        self.clock = Clock {
            ms: at,
            remainder: 0,
        };
        Ok(at)
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        self.adopt();
        let f = self.reader.format();
        let failure = match self.reader.next_block() {
            Ok(Some(block)) => {
                self.clock.advance(f, block);
                return Ok(Some(block));
            }
            other => other,
        };
        let Some((resource, mut event)) = self
            .replacement
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return failure;
        };
        let primary = |error| failure.as_ref().err().cloned().unwrap_or(error);
        let reader = self.next.insert(
            Session::file(&self.on, resource, self.length, self.replacement.clone())
                .map_err(primary)?,
        );
        let target = self.clock.ms;
        let at = if target == 0 {
            0
        } else {
            reader.seek(target).map_err(primary)?
        };
        self.clock = Clock {
            ms: at,
            remainder: 0,
        };
        // WebM seeks directly to the next packet. MP4 may go back to the start of the AAC chunk.
        for _ in 0..4096 {
            if self.clock.ms >= target {
                break;
            }
            if self.on.stopped() {
                return Err(crate::stopped());
            }
            let f = reader.format();
            let start = self.clock.ms;
            let Some(b) = reader.next_block().map_err(primary)? else {
                return failure;
            };
            self.clock.advance(f, b);
            if self.clock.ms > target
                && let Block::F32(p) = b
            {
                let skip = (target - start).saturating_mul(f.sample_rate as u64) / 1000;
                let skip = skip.saturating_mul(f.channels as u64).min(p.len() as u64) as usize;
                if skip < p.len() {
                    self.tail.clear();
                    self.tail.extend_from_slice(&p[skip..]);
                    event.recovered = true;
                    return Ok(Some(Block::F32(&self.tail)));
                }
            }
        }
        if self.clock.ms < target {
            return Err(primary(bad_range()));
        }
        let f = reader.format();
        let block = reader.next_block().map_err(primary)?;
        if let Some(b) = block {
            event.recovered = true;
            self.clock.advance(f, b);
            return Ok(Some(b));
        }
        failure
    }
}
