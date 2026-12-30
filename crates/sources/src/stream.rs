//! The Tokio producer fills a byte reserve. The decoder never leaves its thread.
use crate::{
    PLAY_MESSAGE, Playback,
    http::{self, Client, Failure, Request, Response, header},
    playing, stopped,
};
use media::Input;
use std::{
    collections::VecDeque,
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::Notify, task::JoinHandle, time::timeout};
use track::TrackError;

pub const MIN_RESERVE: usize = 64 << 10;
pub const MAX_RESERVE: usize = 2 << 20;
const CHUNK: usize = 32 << 10;
const MAX_FORWARD: u64 = 512 << 10;
const MAX_DISCARD: u64 = 256 << 20;
const MAX_PROBE: u64 = 16 << 20;
const READ_WAIT: Duration = Duration::from_secs(65);
// A live stream can last for days. Bound the wait for each KiB, except on pause and full reserve.
const PROGRESS: usize = 1024;

// A resume keeps the source's request processing (headers, renewal).
pub(crate) trait Fetch: Clone + Send + Sync + 'static {
    const PLUGIN_HLS: bool = false;
    fn client(&self) -> &Client;
    fn fetch(&self, request: Request) -> impl Future<Output = Result<Response, TrackError>> + Send;
    fn fetch_hls(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<Response, TrackError>> + Send {
        self.fetch(request)
    }
}
impl Fetch for Client {
    fn client(&self) -> &Client {
        self
    }
    async fn fetch(&self, request: Request) -> Result<Response, TrackError> {
        self.request(request).await
    }
    async fn fetch_hls(&self, request: Request) -> Result<Response, TrackError> {
        self.hls_request(request).await
    }
}

#[derive(Clone)]
struct Resource<C> {
    client: C,
    url: String,
    range: Range,
    playback: bool,
    finite: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Range {
    pub size: Option<u64>,
    validator: Option<String>,
    compressed: bool,
}

fn validator(r: &Response) -> Option<String> {
    r.header("etag")
        .filter(|s| !s.starts_with("W/"))
        .or_else(|| r.header("last-modified"))
}
fn invalid() -> TrackError {
    playing("java.io.IOException: Invalid response to range request")
}

async fn get(client: &impl Fetch, req: Request) -> Result<Response, Failure> {
    let r = async {
        // NET-042: the probing keeps the second immediate request on a 5xx.
        if !req.media {
            let first = client.fetch(req.clone()).await?;
            if !matches!(first.status, 500..=599) {
                return Ok(first);
            }
        }
        client.fetch(req).await
    }
    .await
    .map_err(|mut e| {
        if !e.causes.is_empty() {
            e.message = PLAY_MESSAGE.into();
            e.severity = track::Severity::Fault
        }
        e
    })?;
    if r.success() {
        return Ok(r);
    }
    Err(Failure::status(
        &r,
        playing(format!(
            "java.lang.RuntimeException: Not success status code: {}",
            r.status
        ))
        .because(track::Reason::http(r.status)),
        false,
    ))
}

fn valid_range(r: &Response, start: u64, size: Option<u64>) -> bool {
    let Some(value) = r.header("content-range") else {
        return false;
    };
    let Some((range, total)) = value.strip_prefix("bytes ").and_then(|s| s.split_once('/')) else {
        return false;
    };
    let Some((first, last)) = range.split_once('-') else {
        return false;
    };
    let (Ok(first), Ok(last)) = (first.parse::<u64>(), last.parse::<u64>()) else {
        return false;
    };
    first == start
        && last >= first
        && last < u64::MAX
        && r.size.is_none_or(|n| n == last - first + 1)
        && ((total == "*" && size.is_none())
            || total
                .parse::<u64>()
                .is_ok_and(|n| n == last + 1 && size.is_none_or(|s| s == n)))
        && !r.compressed
}

impl Range {
    pub fn from_response(r: &Response) -> Self {
        Self {
            size: r.size,
            validator: validator(r),
            compressed: r.compressed,
        }
    }
    pub fn request(&self, url: &str, pos: u64, fresh: bool) -> Result<Request, TrackError> {
        let mut req = Request::get(url);
        self.apply(&mut req, pos, fresh)?;
        Ok(req)
    }
    pub fn apply(&self, req: &mut Request, pos: u64, fresh: bool) -> Result<(), TrackError> {
        req.media = true;
        req.fresh = fresh;
        if pos > 0 && !self.compressed {
            req.headers.insert(
                header::RANGE,
                format!("bytes={pos}-").parse().map_err(|_| invalid())?,
            );
            if let Some(tag) = &self.validator {
                req.headers
                    .insert(header::IF_RANGE, tag.parse().map_err(|_| invalid())?);
            }
        }
        Ok(())
    }

    pub async fn align(&self, r: &mut Response, pos: u64, finite: bool) -> Result<(), Failure> {
        if let (Some(a), Some(b)) = (&self.validator, validator(r))
            && a != &b
        {
            return Err(invalid().into());
        }
        if r.status == 206 {
            if self.compressed || !valid_range(r, pos, self.size) {
                return Err(invalid().into());
            }
        } else if finite || self.size.is_some() {
            // A radio without a length restarts at live. A segment is always finite.
            if r.size.zip(self.size).is_some_and(|(a, b)| a != b) || pos > MAX_DISCARD {
                return Err(invalid().into());
            }
            if pos == 0 {
                return Ok(());
            }
            let mut left = pos;
            let mut buf = vec![0; CHUNK];
            while left > 0 {
                let n = r
                    .read(&mut buf[..left.min(CHUNK as u64) as usize])
                    .await
                    .map_err(|e| Failure::interrupted(body_error(e)))?;
                if n == 0 {
                    return Err(Failure::interrupted(playing(
                        "java.io.EOFException: Cannot skip any further.",
                    )));
                }
                left -= n as u64;
            }
        }
        Ok(())
    }
}

impl<C: Fetch> Resource<C> {
    async fn resume(&self, pos: u64, fresh: bool) -> Result<Response, Failure> {
        let request = |offset, fresh| {
            let mut req = self.range.request(&self.url, offset, fresh)?;
            req.media = self.playback;
            Ok::<_, TrackError>(req)
        };
        let mut r = get(&self.client, request(pos, fresh)?).await?;
        if r.status == 206 && !valid_range(&r, pos, self.range.size) {
            drop(r);
            r = get(&self.client, request(0, true)?).await?;
            if r.status == 206 {
                return Err(invalid().into());
            }
        }
        self.range.align(&mut r, pos, self.finite).await?;
        Ok(r)
    }
}

pub(crate) fn body_error(e: io::Error) -> TrackError {
    playing(match e.kind() {
        io::ErrorKind::TimedOut => "java.net.SocketTimeoutException: Read timed out",
        io::ErrorKind::UnexpectedEof => "java.io.EOFException",
        io::ErrorKind::ConnectionReset => "java.net.SocketException: Connection reset",
        _ => "java.io.IOException",
    })
    .because(if e.kind() == io::ErrorKind::UnexpectedEof {
        track::Reason::Unavailable
    } else {
        track::Reason::Network
    })
}

/// Tokio producer of the reserve. Zero bytes marks the end of the track.
pub trait ByteSource: Send + 'static {
    const FIXED_BUFFER: bool = false;
    fn read_wait(&self) -> Duration {
        READ_WAIT
    }
    fn read(&mut self, buf: &mut [u8]) -> impl Future<Output = Result<usize, TrackError>> + Send;
}

struct HttpStream<C> {
    resource: Resource<C>,
    response: Option<Response>,
    position: u64,
}
impl<C: Fetch> HttpStream<C> {
    async fn read_once(&mut self, buf: &mut [u8], mut fresh: bool) -> Result<usize, Failure> {
        loop {
            if self.response.is_none() {
                if self.resource.range.size == Some(self.position) {
                    return Ok(0);
                }
                self.response = Some(Box::pin(self.resource.resume(self.position, fresh)).await?);
            }
            let r = self.response.as_mut().ok_or_else(invalid)?;
            let result = match r.read(buf).await {
                Ok(0) if self.resource.range.size.is_some_and(|n| n > self.position) => {
                    Err(io::ErrorKind::UnexpectedEof.into())
                }
                other => other,
            };
            match result {
                Ok(n) => {
                    self.position = self.position.checked_add(n as u64).ok_or_else(invalid)?;
                    return Ok(n);
                }
                Err(e) => {
                    self.response = None;
                    // NET-043: a single immediate retry of the read interrupted during detection.
                    if !self.resource.playback
                        && !fresh
                        && matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut
                                | io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::ConnectionReset
                        )
                    {
                        fresh = true;
                        continue;
                    }
                    return Err(Failure::interrupted(body_error(e)));
                }
            }
        }
    }
}

impl<C: Fetch> ByteSource for HttpStream<C> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, TrackError> {
        match self.read_once(buf, false).await {
            Ok(n) => Ok(n),
            Err(e) if !self.resource.playback => Err(e.error),
            Err(e) => {
                let mut retry = http::Retry::new(self.resource.client.client(), e)?;
                loop {
                    if let Some(n) = retry.run(self.read_once(buf, true)).await? {
                        return Ok(n);
                    }
                }
            }
        }
    }
}

struct Window {
    bytes: VecDeque<u8>,
    cursor: usize,
    target: usize,
    done: Option<Result<(), TrackError>>,
}
impl Window {
    fn available(&self) -> usize {
        self.bytes.len() - self.cursor
    }
}
struct Shared {
    window: Mutex<Window>,
    ready: Condvar,
    wait_ms: u32,
    space: Notify,
}
impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Window> {
        self.window.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn new(target: usize, wait: Duration) -> Arc<Self> {
        Arc::new(Self {
            window: Mutex::new(Window {
                bytes: VecDeque::new(),
                cursor: 0,
                target,
                done: None,
            }),
            ready: Condvar::new(),
            wait_ms: wait
                .max(READ_WAIT)
                .as_millis()
                .try_into()
                .unwrap_or(u32::MAX),
            space: Notify::new(),
        })
    }
    fn wait(&self) -> Duration {
        Duration::from_millis(self.wait_ms.into())
    }
    fn spawn(self: Arc<Self>, on: &Playback, source: impl ByteSource) -> JoinHandle<()> {
        let mut stop = on.stop.clone();
        let producer = async move {
            // Also cover the full reserve and the waits between two segments.
            tokio::select! {
                biased;
                _ = stop.changed() => {
                    self.lock().done = Some(Err(stopped()));
                    self.ready.notify_one();
                }
                _ = self.fill(source) => {}
            }
        };
        if let Ok(stats) = crate::CHECK.try_with(Arc::clone) {
            let producer: futures_util::future::BoxFuture<'static, ()> = Box::pin(producer);
            on.handle.spawn(crate::CHECK.scope(stats, producer))
        } else {
            on.handle.spawn(producer)
        }
    }

    async fn fill(&self, mut source: impl ByteSource) {
        let mut buf = vec![0; CHUNK];
        let mut received = 0;
        let mut remaining = self.wait();
        loop {
            let room = {
                let w = self.lock();
                w.target.saturating_sub(w.available()).min(CHUNK)
            };
            if room == 0 {
                self.space.notified().await;
                continue;
            }
            let start = Instant::now();
            let result = timeout(remaining, source.read(&mut buf[..room]))
                .await
                .unwrap_or_else(|_| Err(body_error(io::ErrorKind::TimedOut.into())));
            remaining = remaining.saturating_sub(start.elapsed());
            let mut w = self.lock();
            match result {
                Ok(n) if n > room => w.done = Some(Err(invalid())),
                Ok(n) if n > 0 => {
                    received += n;
                    if received >= PROGRESS {
                        received = 0;
                        remaining = self.wait();
                    }
                    let discard = w.cursor.saturating_sub(MIN_RESERVE);
                    w.bytes.drain(..discard);
                    w.cursor -= discard;
                    // Keep the history without doubling an almost full reserve.
                    let len = w.bytes.len();
                    if len + n > w.bytes.capacity() && w.bytes.capacity() >= MIN_RESERVE {
                        let limit = (w.target + MIN_RESERVE).next_multiple_of(CHUNK);
                        let wanted = (w.bytes.capacity() * 2).min(limit).max(len + n);
                        w.bytes.reserve_exact(wanted - len);
                    }
                    w.bytes.extend(&buf[..n]);
                }
                end => w.done = Some(end.map(|_| ())),
            }
            self.ready.notify_one();
            if w.done.is_some() {
                break;
            }
        }
    }
}

type Restart = Box<dyn Fn(&Playback, u64, Arc<Shared>) -> JoinHandle<()> + Send>;

pub struct HttpInput {
    on: Playback,
    restart: Option<Restart>,
    size: Option<u64>,
    shared: Arc<Shared>,
    producer: JoinHandle<()>,
    position: u64,
    duration_ms: u64,
    sample: Instant,
    consumed: u64,
    probe: Option<(Instant, u64)>,
}
impl Drop for HttpInput {
    fn drop(&mut self) {
        self.producer.abort()
    }
}
fn reserve(rate: u64, duration_ms: u64) -> usize {
    (rate.saturating_mul(duration_ms) / 1000).clamp(MIN_RESERVE as u64, MAX_RESERVE as u64) as usize
}

#[test]
fn read_wait_leaves_room_for_recovery() {
    for (requested, expected) in [(56, 65), (71, 71)] {
        let shared = Shared::new(MIN_RESERVE, Duration::from_secs(requested));
        assert_eq!(shared.wait(), Duration::from_secs(expected));
    }
}

#[test]
fn http_read_does_not_carry_the_reconnection() {
    let mut stream = HttpStream {
        resource: Resource {
            client: Client::new(crate::tls_roots().unwrap(), Default::default()),
            url: String::new(),
            range: Range::default(),
            playback: true,
            finite: true,
        },
        response: None,
        position: 0,
    };
    let bytes = std::mem::size_of_val(&stream.read(&mut [0]));
    assert!(bytes <= 2048, "HTTP future of {bytes} bytes");
    let client = &stream.resource.client;
    let open = http::Retry::open(client, |_| get(client, Request::get("")));
    let bytes = std::mem::size_of_val(&open);
    assert!(bytes <= 2048, "open future of {bytes} bytes");
}

#[tokio::test]
async fn refill_keeps_history_without_doubling_the_window() {
    struct Tail(&'static [u8]);
    impl ByteSource for Tail {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, TrackError> {
            Ok(self.0.read(buf).expect("playback"))
        }
    }

    let shared = Shared::new(reserve(20_000, 5000), READ_WAIT);
    {
        let mut w = shared.lock();
        w.bytes = vec![1; 128 << 10].into();
        w.cursor = 64 << 10;
    }
    shared.fill(Tail(&[2; 32 << 10])).await;
    let w = shared.lock();
    assert_eq!(w.cursor, 64 << 10);
    assert_eq!(w.available(), 96 << 10);
    assert!(w.bytes.iter().take(128 << 10).all(|&b| b == 1));
    assert!(w.bytes.iter().skip(128 << 10).all(|&b| b == 2));
    assert!(w.bytes.capacity() <= 192 << 10);
}

impl HttpInput {
    /// Opening, reading and seeking on the track thread.
    pub fn open(
        on: &Playback,
        client: Client,
        url: &str,
        duration_ms: u64,
        length_ms: i64,
    ) -> Result<Self, TrackError> {
        let source = &client;
        let first = on.wait(http::Retry::open(source, |fresh| async move {
            let mut r = get(source, Range::default().request(url, 0, fresh)?).await?;
            if fresh {
                r.confirm()
                    .await
                    .map_err(|e| Failure::interrupted(body_error(e)))?;
            }
            Ok(r)
        }))?;
        Ok(Self::http(on, client, url, first, duration_ms, length_ms))
    }
    pub(crate) fn detection(on: &Playback, client: Client, url: &str, first: Response) -> Self {
        let mut input = Self::start_http(on, client, url, first, 0, 0, false);
        input.probe = Some((Instant::now() + http::TOTAL, MAX_PROBE));
        input
    }
    pub(crate) fn http(
        on: &Playback,
        client: impl Fetch,
        url: &str,
        first: Response,
        duration_ms: u64,
        length_ms: i64,
    ) -> Self {
        Self::start_http(on, client, url, first, duration_ms, length_ms, true)
    }
    fn start_http(
        on: &Playback,
        client: impl Fetch,
        url: &str,
        first: Response,
        duration_ms: u64,
        length_ms: i64,
        playback: bool,
    ) -> Self {
        let size = first.size;
        let resource = Resource {
            client,
            url: url.to_owned(),
            range: Range::from_response(&first),
            playback,
            finite: length_ms > 0 && length_ms != track::UNKNOWN_LENGTH,
        };
        let source = HttpStream {
            resource: resource.clone(),
            response: Some(first),
            position: 0,
        };
        Self::with_seek(
            on,
            source,
            move |position| HttpStream {
                resource: resource.clone(),
                response: None,
                position,
            },
            size,
            duration_ms,
            length_ms,
        )
    }

    /// Sequential stream. Seeks within the reserve are always local.
    pub fn from_source(on: &Playback, source: impl ByteSource, duration_ms: u64) -> Self {
        Self::start(on, source, duration_ms, 24000)
    }

    /// The callback rebuilds the producer at the requested byte, without doing blocking I/O.
    pub fn with_seek<S: ByteSource>(
        on: &Playback,
        source: S,
        reopen: impl Fn(u64) -> S + Send + 'static,
        size: Option<u64>,
        duration_ms: u64,
        length_ms: i64,
    ) -> Self {
        let rate = match (size, length_ms) {
            (Some(bytes), ms) if ms > 0 && ms != track::UNKNOWN_LENGTH => {
                bytes.saturating_mul(1000) / length_ms as u64
            }
            _ => 24000,
        };
        let mut input = Self::start(on, source, duration_ms, rate);
        input.size = size;
        input.restart = Some(Box::new(move |on, pos, shared| {
            shared.spawn(on, reopen(pos))
        }));
        input
    }

    fn start<S: ByteSource>(on: &Playback, source: S, duration_ms: u64, rate: u64) -> Self {
        let mut target = reserve(rate, duration_ms);
        if S::FIXED_BUFFER {
            // The file's average bitrate avoids reallocations at each bitrate variation.
            target = target.min((1 << 20) - MIN_RESERVE);
        }
        let shared = Shared::new(target, source.read_wait());
        let producer = shared.clone().spawn(on, source);
        Self {
            on: on.clone(),
            restart: None,
            size: None,
            shared,
            producer,
            position: 0,
            duration_ms: if S::FIXED_BUFFER { 0 } else { duration_ms },
            sample: Instant::now(),
            consumed: 0,
            probe: None,
        }
    }

    fn skip(&mut self, n: u64) -> io::Result<()> {
        if n > MAX_DISCARD {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let until = Instant::now() + http::TOTAL;
        let mut left = n;
        let mut buf = vec![0; CHUNK];
        while left > 0 {
            if Instant::now() >= until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let len = self.read(&mut buf[..left.min(CHUNK as u64) as usize])?;
            if len == 0 {
                return Err(io::Error::other(playing(
                    "java.io.EOFException: Cannot skip any further.",
                )));
            }
            left -= len as u64;
        }
        self.sample = Instant::now();
        self.consumed = 0;
        Ok(())
    }
}
impl Input for HttpInput {
    fn size(&self) -> Option<u64> {
        self.size
    }
    fn is_seekable(&self) -> bool {
        self.size().is_some()
    }
}
impl Read for HttpInput {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut wait = self.shared.wait();
        if let Some((deadline, left)) = self.probe {
            wait = wait.min(deadline.saturating_duration_since(Instant::now()));
            if wait.is_zero() || left == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        let (mut w, status) = self
            .shared
            .ready
            .wait_timeout_while(self.shared.lock(), wait, |w| {
                w.available() == 0 && w.done.is_none()
            })
            .unwrap_or_else(|e| e.into_inner());
        if self.on.stopped() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if w.available() == 0 {
            if status.timed_out() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(Err(e)) = &w.done {
                let mut error = e.clone();
                if self.probe.is_some() {
                    error.severity = track::Severity::Suspicious;
                    error.message = "Could not read the file for detecting file type.".into();
                }
                return Err(io::Error::other(error));
            }
            return Ok(0);
        }
        let mut n = w.available().min(out.len());
        if let Some((_, left)) = &mut self.probe {
            n = n.min(*left as usize);
            *left -= n as u64;
        }
        let (a, b) = w.bytes.as_slices();
        let from_a = n.min(a.len().saturating_sub(w.cursor));
        if from_a > 0 {
            out[..from_a].copy_from_slice(&a[w.cursor..w.cursor + from_a]);
        }
        let start = w.cursor.saturating_sub(a.len());
        out[from_a..n].copy_from_slice(&b[start..start + n - from_a]);
        w.cursor += n;
        self.position = self
            .position
            .checked_add(n as u64)
            .ok_or(io::ErrorKind::InvalidInput)?;
        self.consumed += n as u64;
        let elapsed = self.sample.elapsed().as_millis() as u64;
        if elapsed >= 500 && self.duration_ms > 0 {
            // The decoder's bitrate measures the consumed sound, the socket's measures the network.
            let observed = reserve(self.consumed * 1000 / elapsed, self.duration_ms);
            w.target = (w.target * 3 + observed) / 4;
            self.sample = Instant::now();
            self.consumed = 0;
        }
        if w.available() + CHUNK <= w.target {
            self.shared.space.notify_one();
        }
        Ok(n)
    }
}
impl Seek for HttpInput {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if self.on.stopped() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.position.checked_add_signed(n),
            SeekFrom::End(n) => self.size().and_then(|size| size.checked_add_signed(n)),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        if target == self.position {
            return Ok(target);
        }
        {
            let mut w = self.shared.lock();
            let base = self.position - w.cursor as u64;
            if target >= base && target - base <= w.bytes.len() as u64 {
                w.cursor = (target - base) as usize;
                self.position = target;
                self.shared.space.notify_one();
                return Ok(target);
            }
        }
        if target > self.position && (target - self.position <= MAX_FORWARD || !self.is_seekable())
        {
            self.skip(target - self.position)?;
        } else {
            let start = if self.is_seekable() { target } else { 0 };
            let restart = self.restart.as_ref().ok_or(io::ErrorKind::Unsupported)?;
            self.producer.abort();
            let target_bytes = self.shared.lock().target;
            self.shared = Shared::new(target_bytes, self.shared.wait());
            self.producer = restart(&self.on, start, self.shared.clone());
            self.position = start;
            self.skip(target - start)?;
        }
        Ok(self.position)
    }
}
