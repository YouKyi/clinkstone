use crate::{
    Error, MAX_OPUS, Result, Source,
    crypto::{HEADER, MTU, Ratchet, SILENCE, Transport},
};
use std::{
    net::UdpSocket,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Poll, ready},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc as async_queue;

pub(crate) const PERIOD: Duration = Duration::from_millis(20);
const MAX_VOICES: usize = 16_384;
// Gives op 11 time to announce those present, so as not to lose the start of a track.
const ALONE: Duration = Duration::from_secs(2);
const NOTICE_QUEUE: usize = 8;
static COUNT: AtomicUsize = AtomicUsize::new(0);
static THREAD: OnceLock<Option<mpsc::SyncSender<Weak<Audio>>>> = OnceLock::new();

pub(crate) enum Notice {
    Speaking(u32),
    Failed,
}
pub(crate) enum Key {
    Off,
    Waiting,
    Ready(Box<Ratchet>),
}

pub(crate) struct Audio {
    source: Source,
    tx: async_queue::Sender<Notice>,
    pub(crate) state: Mutex<Stream>,
}
#[derive(Default)]
pub(crate) struct Stream {
    socket: Option<Arc<UdpSocket>>,
    transport: Option<Transport>,
    dave: Option<Box<Ratchet>>,
    encrypted: bool,
    waiting: bool,
    pub(crate) alone: bool,
    ssrc: u32,
    seq: u16,
    timestamp: u32,
    silences: u8,
    pub(crate) failed: bool,
    started: Option<Instant>,
    stage: Option<(&'static str, Instant)>,
    sent: u64,
    last: Option<Instant>,
}

impl Stream {
    pub fn stage(&mut self, stage: &'static str) {
        if self.stage.is_none_or(|(name, _)| name != stage) {
            self.stage = Some((stage, Instant::now()));
        }
    }

    pub fn diagnostic(&self) -> crate::Diagnostic {
        let (stage, age) = self
            .stage
            .map_or(("none", None), |(stage, at)| (stage, Some(at.elapsed())));
        crate::Diagnostic {
            stage,
            age,
            sent: self.sent,
            last: self.last.map(|at| at.elapsed()),
        }
    }

    pub fn stop_transport(&mut self) {
        self.transport = None;
        self.socket = None;
        self.waiting = true;
    }
    pub fn ready(&mut self, socket: Arc<UdpSocket>, ssrc: u32, seq: u16) {
        self.stop_transport();
        self.stage("udp");
        self.ssrc = ssrc;
        self.seq = seq;
        self.socket = Some(socket);
    }
    pub fn install(&mut self, transport: Transport, key: Key) {
        self.transport = Some(transport);
        self.key(key);
        self.started.get_or_insert_with(Instant::now);
    }
    pub fn key(&mut self, key: Key) {
        self.waiting = matches!(key, Key::Waiting);
        if self.transport.is_some() {
            self.stage(if self.waiting { "dave" } else { "ready" });
        }
        self.encrypted = matches!(key, Key::Ready(_));
        if let Key::Ready(new) = key
            && !self.dave.as_ref().is_some_and(|old| old.same(&new))
        {
            self.dave = Some(new);
        }
    }
    pub fn speaking(&self) -> bool {
        self.silences > 0
    }

    fn send(
        &mut self,
        source: &Source,
        tx: &async_queue::Sender<Notice>,
        now: Instant,
    ) -> Poll<Result<()>> {
        let (Some(socket), Some(transport), Some(started)) =
            (&self.socket, &mut self.transport, self.started)
        else {
            return Poll::Ready(Ok(()));
        };
        if self.waiting {
            // DAVE-049, deliberate difference. Without a listener there is no key: the track
            // advances anyway, and the listener's return finds it where it should be.
            if self.alone
                && self
                    .stage
                    .is_some_and(|(_, at)| now.saturating_duration_since(at) >= ALONE)
            {
                ready!(source(&mut [0; MAX_OPUS]));
            }
            return Poll::Ready(Ok(()));
        }
        if now.saturating_duration_since(started) < PERIOD {
            return Poll::Ready(Ok(()));
        }
        let mut data = [0u8; MTU];
        let frame = &mut data[HEADER..];
        let mut len = ready!(source(&mut frame[..MAX_OPUS]));
        let speaking = len != 0 && self.silences == 0;
        if len > MAX_OPUS {
            return Poll::Ready(Err(Error::Protocol));
        }
        if len == 0 {
            if self.silences == 0 {
                return Poll::Ready(Ok(()));
            }
            self.silences -= 1;
            frame[..3].copy_from_slice(&SILENCE);
            len = 3;
        } else {
            self.silences = 5;
            if self.encrypted {
                // DAVE-066. Even in an inconsistent state, never send
                // the voice in cleartext in place of the encrypted packet.
                if let Some(key) = self.dave.as_mut() {
                    len = key.seal(frame, len)?;
                } else {
                    frame[..3].copy_from_slice(&SILENCE);
                    len = 3;
                }
            }
        }
        self.seq = self.seq.wrapping_add(1);
        data[..2].copy_from_slice(&[0x80, 120]);
        data[2..4].copy_from_slice(&self.seq.to_be_bytes());
        data[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
        data[8..12].copy_from_slice(&self.ssrc.to_be_bytes());
        self.timestamp = self.timestamp.wrapping_add(960);
        let packet = transport.seal(&mut data, len)?;
        // RTP-049. A late or rejected datagram is never put back in the queue.
        // The RTP number advances even on rejection and wraps to zero after 65,536 packets.
        if socket.send(&data[..packet]).is_ok_and(|n| n == packet) {
            self.sent = self.sent.saturating_add(1);
            self.last = Some(now);
        }
        if speaking {
            let _ = tx.try_send(Notice::Speaking(self.ssrc));
        }
        Poll::Ready(Ok(()))
    }
}

impl Audio {
    pub fn register(source: Source) -> Result<(Arc<Self>, async_queue::Receiver<Notice>)> {
        let thread = THREAD
            .get_or_init(|| {
                let (tx, rx) = mpsc::sync_channel(MAX_VOICES);
                thread::Builder::new()
                    .name("voice-cadence".into())
                    .spawn(move || run(rx))
                    .ok()
                    .map(|_| tx)
            })
            .as_ref()
            .ok_or(Error::Busy)?;
        let (tx, rx) = async_queue::channel(NOTICE_QUEUE);
        COUNT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_VOICES).then_some(n + 1)
            })
            .map_err(|_| Error::Busy)?;
        let audio = Arc::new(Self {
            source,
            tx,
            state: Mutex::default(),
        });
        thread
            .try_send(Arc::downgrade(&audio))
            .map_err(|_| Error::Busy)?;
        Ok((audio, rx))
    }
    fn tick(&self, now: Instant) -> Poll<()> {
        let Ok(mut state) = self.state.try_lock() else {
            return Poll::Pending;
        };
        if state.failed {
            return Poll::Ready(());
        }
        match catch_unwind(AssertUnwindSafe(|| state.send(&self.source, &self.tx, now))) {
            Ok(Poll::Pending) => return Poll::Pending,
            Ok(Poll::Ready(Ok(()))) => (),
            _ => {
                state.failed = true;
                state.stop_transport();
                let _ = self.tx.try_send(Notice::Failed);
            }
        }
        Poll::Ready(())
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        COUNT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Same pacing, transport and DAVE as for a voice channel, without gateway or negotiation.
pub struct Loopback(Arc<Audio>);

impl Loopback {
    pub fn new(
        port: u16,
        source: impl Fn(&mut [u8]) -> Poll<usize> + Send + Sync + 'static,
    ) -> Result<Self> {
        let socket = UdpSocket::bind("127.0.0.1:0").map_err(|_| Error::Busy)?;
        socket.set_nonblocking(true).map_err(|_| Error::Busy)?;
        socket
            .connect((std::net::Ipv4Addr::LOCALHOST, port))
            .map_err(|_| Error::Connect)?;
        let mode = crate::CipherPolicy::default().preferences()?;
        let (audio, _) = Audio::register(Arc::new(source))?;
        let mut state = audio.state.lock().map_err(|_| Error::Busy)?;
        state.ready(Arc::new(socket), rand::random(), 0);
        state.install(
            Transport::new(mode.first().ok_or(Error::Protocol)?, rand::random())?,
            Key::Ready(Box::new(Ratchet::new(rand::random::<[u8; 16]>().into())?)),
        );
        drop(state);
        Ok(Self(audio))
    }

    pub fn sent(&self) -> u64 {
        self.0.state.lock().map_or(0, |s| s.sent)
    }
}

fn deadline(next: Instant, now: Instant) -> Instant {
    if now.saturating_duration_since(next) >= 2 * PERIOD {
        now + PERIOD
    } else {
        next + PERIOD
    }
}

fn run(rx: mpsc::Receiver<Weak<Audio>>) {
    let mut list = Vec::new();
    let mut busy = Vec::new();
    let mut next = Instant::now();
    loop {
        if list.is_empty() {
            let Ok(a) = rx.recv() else { return };
            list.push(a);
            next = Instant::now() + PERIOD;
        }
        thread::sleep(next.saturating_duration_since(Instant::now()));
        list.extend(rx.try_iter().take(MAX_VOICES));
        let now = Instant::now();
        next = deadline(next, now);
        list.retain(|a| {
            if let Some(audio) = a.upgrade() {
                if audio.tick(now).is_pending() {
                    busy.push(audio);
                }
                true
            } else {
                false
            }
        });
        // RTP-053. A command can hold back an already ready frame. Come back
        // after the other voices, without starting the next tick or forcing silence.
        if !busy.is_empty() {
            let until = next.min(now + Duration::from_millis(4));
            while Instant::now() < until {
                busy.retain(|audio| Instant::now() < until && audio.tick(now).is_pending());
                if busy.is_empty() {
                    break;
                }
                thread::sleep(
                    Duration::from_micros(250).min(until.saturating_duration_since(Instant::now())),
                );
            }
            busy.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::AES;
    use anyhow::Context;
    use std::fs;

    #[test]
    fn late_tick() {
        let t = Instant::now();
        assert_eq!(deadline(t, t + Duration::from_millis(39)), t + PERIOD);
        assert_eq!(deadline(t, t + 2 * PERIOD), t + 3 * PERIOD);
        for ms in [30, 50, 60, 100] {
            let now = t + Duration::from_millis(ms);
            assert_eq!(
                deadline(t, now),
                if ms < 40 { t + PERIOD } else { now + PERIOD }
            );
        }
    }

    #[test]
    fn waits_for_keys() -> anyhow::Result<()> {
        let sink = UdpSocket::bind("127.0.0.1:0")?;
        sink.set_read_timeout(Some(Duration::from_secs(2)))?;
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_nonblocking(true)?;
        socket.connect(sink.local_addr()?)?;
        let mut s = Stream::default();
        let now = Instant::now() + 2 * PERIOD;
        let (tx, rx) = async_queue::channel(NOTICE_QUEUE);
        let never: Source = Arc::new(|_| panic!("playback without a key"));
        assert!(s.send(&never, &tx, now)?.is_ready());
        s.ready(Arc::new(socket), 123, u16::MAX);
        assert_eq!(s.diagnostic().stage, "udp");
        assert!(s.send(&never, &tx, now)?.is_ready());
        s.install(Transport::new(AES, [0; 32])?, Key::Waiting);
        assert_eq!(s.diagnostic().stage, "dave");
        assert_eq!(s.diagnostic().sent, 0);
        assert!(s.send(&never, &tx, now)?.is_ready());
        // DAVE-049. Alone, the track advances without emitting anything, but never right away.
        let read = Arc::new(AtomicUsize::new(0));
        let count = read.clone();
        let unheard: Source = Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Poll::Ready(MAX_OPUS)
        });
        s.alone = true;
        assert!(s.send(&never, &tx, now)?.is_ready());
        let later = now + ALONE;
        assert!(s.send(&unheard, &tx, later)?.is_ready());
        assert_eq!((read.load(Ordering::Relaxed), s.diagnostic().sent), (1, 0));
        s.alone = false;
        assert!(s.send(&never, &tx, later)?.is_ready());
        s.encrypted = true;
        s.waiting = false;
        drop(rx); // VOX-020. The gateway is already closed.
        let source: Source = Arc::new(|b| {
            b.fill(0x42);
            Poll::Ready(MAX_OPUS)
        });
        assert!(s.send(&source, &tx, now)?.is_ready());
        let mut data = [0; MTU];
        let mut t = fake_discord::Transport::new(AES, [0; 32], 123)?;
        let size = sink.recv(&mut data)?;
        assert_eq!(t.open(&data[..size])?.opus, SILENCE);
        assert_eq!(s.seq, 0);
        assert_eq!(s.diagnostic().sent, 1);
        let install = || -> Result<Key> { Ok(Key::Ready(Box::new(Ratchet::new([1; 16].into())?))) };
        for n in 1..=2 {
            s.key(install()?);
            assert_eq!(s.diagnostic().stage, "ready");
            assert!(s.send(&source, &tx, now)?.is_ready());
            let size = sink.recv(&mut data)?;
            let packet = t.open(&data[..size])?;
            assert_eq!(packet.opus.len(), MAX_OPUS + 12);
            assert_eq!(packet.opus[MAX_OPUS + 8..], [n, 12, 250, 250]);
        }
        Ok(())
    }

    fn media(
        n: usize,
        dave: bool,
        remote: std::net::SocketAddr,
        source: Source,
    ) -> anyhow::Result<Arc<Audio>> {
        let (a, _) = Audio::register(source)?;
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_nonblocking(true)?;
        socket.connect(remote)?;
        let mut state = a.state.lock().map_err(|_| Error::Busy)?;
        state.ready(Arc::new(socket), n as u32, 0);
        let mode = if dave {
            Key::Ready(Box::new(Ratchet::new(rand::random::<[u8; 16]>().into())?))
        } else {
            Key::Off
        };
        state.install(Transport::new(AES, rand::random())?, mode);
        drop(state);
        Ok(a)
    }

    #[test]
    fn busy_source_preserves_audio_and_silences() -> anyhow::Result<()> {
        let sink = UdpSocket::bind("127.0.0.1:0")?;
        sink.set_read_timeout(Some(Duration::from_secs(2)))?;
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_nonblocking(true)?;
        socket.connect(sink.local_addr()?)?;
        let gate = Arc::new(Mutex::new(0u32));
        let source = gate.clone();
        let (blocked, noticed) = mpsc::sync_channel(1);
        let (audio, _rx) = Audio::register(Arc::new(move |buf| {
            let Ok(mut n) = source.try_lock() else {
                let _ = blocked.try_send(());
                return Poll::Pending;
            };
            if *n == 12 {
                return Poll::Ready(0);
            }
            buf[..160].copy_from_slice(&fake_discord::marker(*n));
            *n += 1;
            Poll::Ready(160)
        }))?;
        let mut transport = fake_discord::Transport::new(AES, [0; 32], 123)?;
        let mut data = [0; MTU];
        let mut read = || -> anyhow::Result<_> {
            let n = sink.recv(&mut data)?;
            transport.open(&data[..n])
        };
        {
            let mut s = audio.state.lock().unwrap();
            s.ready(Arc::new(socket), 123, 0);
            s.install(Transport::new(AES, [0; 32])?, Key::Off);
        }
        assert_eq!(read()?.opus, fake_discord::marker(0));
        for n in 1..12 {
            let guard = gate.lock().unwrap();
            let _ = noticed.try_recv();
            noticed.recv_timeout(Duration::from_secs(2))?;
            thread::sleep(Duration::from_millis(if n == 7 { 55 } else { 1 + n % 3 }));
            drop(guard);
            let packet = read()?;
            assert_eq!(packet.opus, fake_discord::marker(n as u32));
            assert_eq!(packet.timestamp, n as u32 * 960);
        }
        for _ in 0..5 {
            assert_eq!(read()?.opus, SILENCE);
        }
        assert!(!audio.state.lock().unwrap().speaking());
        Ok(())
    }

    #[test]
    fn isolated_panic() -> anyhow::Result<()> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        let remote = socket.local_addr()?;
        let a = media(1, false, remote, Arc::new(|_| panic!("failing source")))?;
        let _b = media(
            2,
            true,
            remote,
            Arc::new(|b| {
                b[..3].copy_from_slice(&[0xfc, 255, 254]);
                Poll::Ready(3)
            }),
        )?;
        let mut packet = [0u8; MTU];
        for _ in 0..3 {
            let n = socket.recv(&mut packet)?;
            assert_eq!(n, HEADER + 3 + 12 + 20);
            assert_eq!(&packet[8..12], &2u32.to_be_bytes());
        }
        assert!(a.state.lock().map_err(|_| Error::Busy)?.failed);
        Ok(())
    }

    // The first field of schedstat counts the ns actually spent on a CPU
    // by this thread alone. The waits and the harness work are not included.
    fn thread_time() -> anyhow::Result<Duration> {
        for task in fs::read_dir("/proc/self/task")? {
            let path = task?.path();
            if fs::read_to_string(path.join("comm"))
                .unwrap_or_default()
                .trim()
                == "voice-cadence"
            {
                let line = fs::read_to_string(path.join("schedstat"))?;
                return Ok(Duration::from_nanos(
                    line.split_whitespace()
                        .next()
                        .context("schedstat")?
                        .parse()?,
                ));
            }
        }
        anyhow::bail!("cadence thread missing")
    }

    #[test]
    #[ignore = "crates/voice/check, Linux release"]
    fn cpu() -> anyhow::Result<()> {
        let sink = UdpSocket::bind("127.0.0.1:0")?;
        let addr = sink.local_addr()?;
        for size in [1, 100, 1000] {
            for dave in [false, true] {
                let mut players = Vec::with_capacity(size);
                let mut counts = Vec::with_capacity(size);
                for i in 0..size {
                    let calls = Arc::new(AtomicUsize::new(0));
                    counts.push(calls.clone());
                    let source = Arc::new(move |buf: &mut [u8]| {
                        let n = calls.fetch_add(1, Ordering::Relaxed);
                        buf[..160].copy_from_slice(&fake_discord::marker(n as u32));
                        Poll::Ready(160)
                    });
                    players.push(media(i, dave, addr, source)?);
                }
                thread::sleep(Duration::from_millis(250));
                let count = || {
                    counts
                        .iter()
                        .map(|n| n.load(Ordering::Relaxed))
                        .sum::<usize>()
                };
                let first = count();
                let start = Instant::now();
                let initial = thread_time()?;
                thread::sleep(Duration::from_secs(5));
                let cpu = thread_time()? - initial;
                let wall = start.elapsed();
                let frames = count() - first;
                anyhow::ensure!(
                    frames >= size * 220 && cpu > Duration::ZERO,
                    "insufficient pacing {frames}"
                );
                eprintln!(
                    "CPU voice={size} DAVE={dave} frames={frames} duration={wall:?} CPU={cpu:?} {:.3}% of one core",
                    100. * cpu.as_secs_f64() / wall.as_secs_f64()
                );
                drop(players);
            }
        }
        Ok(())
    }
}
