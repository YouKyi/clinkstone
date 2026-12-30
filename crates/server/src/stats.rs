use crate::config::{Config, FILTERS};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::FileExt,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub const VERSION: &str = "4.3.0";
pub const PLAYER_VERSION: &str = "2.2.7";
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn info(config: &Config, versions: &[(String, String)], sources: &sources::Sources) -> Value {
    let managers: Vec<_> = sources.active().map(sources::Source::name).collect();
    let mut filters: Vec<_> = FILTERS.into_iter().filter(|s| config.enabled(s)).collect();
    if versions.iter().any(|(name, _)| name == "lavadspx-plugin") {
        filters.extend(
            crate::known::FILTERS
                .into_iter()
                .filter(|s| config.enabled(s)),
        );
    }
    let plugins: Vec<_> = versions
        .iter()
        .map(|(name, version)| json!({"name":name, "version":version}))
        .collect();
    json!({"version":{"semver":VERSION,"major":4,"minor":3,"patch":0,"preRelease":""},
        "buildTime":env!("BUILD_TIME").parse::<u64>().unwrap_or_default(),
        "git":{"branch":env!("LVRS_BRANCH"),"commit":env!("LVRS_COMMIT"),"commitTime":env!("LVRS_COMMIT_TIME").parse::<u64>().unwrap_or_default().saturating_mul(1000)},
        "jvm":concat!("rust ",env!("COMPILER")),"lavaplayer":PLAYER_VERSION,
        "sourceManagers":managers,"filters":filters,"plugins":plugins})
}
// When memory runs short, Linux forgets the idle files of /proc and later gives them a new inode, unknown
// to the Landlock rules: every figure then fell to zero. Opened before the confinement, they stay readable.
static KEPT: LazyLock<Vec<(&str, File)>> = LazyLock::new(|| {
    ["/proc/stat", "/proc/self/stat", "/proc/self/status"]
        .into_iter()
        .filter_map(|path| Some((path, File::open(path).ok()?)))
        .collect()
});
pub fn keep_open() {
    LazyLock::force(&KEPT);
}
pub fn read(path: &str) -> String {
    let mut text = String::new();
    if let Some((_, file)) = KEPT.iter().find(|(kept, _)| *kept == path) {
        let (mut bytes, mut size) = (vec![0; 16384], 0);
        while let Ok(n @ 1..) = file.read_at(&mut bytes[size..], size as u64) {
            size += n;
        }
        text = String::from_utf8_lossy(&bytes[..size]).into_owned();
    } else if let Ok(file) = File::open(path) {
        let _ = file.take(16384).read_to_string(&mut text);
    }
    text
}
pub fn memory(path: &str, key: &str) -> u64 {
    read(path)
        .lines()
        .find_map(|s| {
            s.strip_prefix(key)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .unwrap_or_default()
        .saturating_mul(1024)
}

pub fn process_ticks() -> u64 {
    let proc = read("/proc/self/stat");
    proc.rsplit_once(')')
        .map(|(_, s)| {
            s.split_whitespace()
                .skip(11)
                .take(2)
                .filter_map(|x| x.parse::<u64>().ok())
                .sum()
        })
        .unwrap_or_default()
}

pub(crate) struct Cpu {
    total: u64,
    idle: u64,
    process: u64,
    load: f64,
    own: f64,
}
impl Cpu {
    pub(crate) fn overloaded(&self) -> bool {
        self.total == 0 || self.load - self.own >= 0.85
    }

    pub(crate) fn sample(prev: Option<&Self>) -> Self {
        let stat = read("/proc/stat");
        let ticks: Vec<u64> = stat
            .lines()
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .skip(1)
            .take(8)
            .filter_map(|s| s.parse().ok())
            .collect();
        let total = ticks.iter().sum::<u64>();
        let idle = ticks.iter().skip(3).take(2).sum::<u64>();
        let process = process_ticks();
        let mut cpu = Self {
            total,
            idle,
            process,
            load: 0.,
            own: 0.,
        };
        if let Some(p) = prev
            && total > p.total
        {
            // The machine's ticks already add up all the cores.
            let delta = (total - p.total) as f64;
            cpu.load = (1. - idle.saturating_sub(p.idle) as f64 / delta).clamp(0., 1.);
            cpu.own = (process.saturating_sub(p.process) as f64 / delta).min(1.);
        }
        cpu
    }
}
pub struct Stats {
    start: Instant,
    pub players: AtomicUsize,
    pub playing: AtomicUsize,
    cpu: Mutex<Option<Cpu>>,
    next_sample: AtomicU64,
    system_load: AtomicU64,
    process_load: AtomicU64,
    cores: usize,
    limit: u64,
}
impl Stats {
    pub fn new() -> Self {
        let limit = read("/sys/fs/cgroup/memory.max")
            .trim()
            .parse()
            .or_else(|_| {
                read("/sys/fs/cgroup/memory/memory.limit_in_bytes")
                    .trim()
                    .parse()
            })
            .unwrap_or_else(|_| memory("/proc/meminfo", "MemTotal:"));
        Self {
            start: Instant::now(),
            players: AtomicUsize::new(0),
            playing: AtomicUsize::new(0),
            cpu: Mutex::new(None),
            next_sample: AtomicU64::new(0),
            system_load: AtomicU64::new(0),
            process_load: AtomicU64::new(0),
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            limit,
        }
    }
    pub fn get(&self, ws: bool) -> Value {
        // Only the task that refreshes the sample touches the previous counters.
        let uptime = self.start.elapsed().as_millis() as u64;
        if uptime >= self.next_sample.load(Ordering::Acquire)
            && let Ok(mut prev) = self.cpu.try_lock()
            && uptime >= self.next_sample.load(Ordering::Relaxed)
        {
            let cpu = Cpu::sample(prev.as_ref());
            self.system_load
                .store(cpu.load.to_bits(), Ordering::Relaxed);
            self.process_load
                .store(cpu.own.to_bits(), Ordering::Relaxed);
            *prev = Some(cpu);
            self.next_sample.store(uptime + 30_000, Ordering::Release);
        }
        let load = f64::from_bits(self.system_load.load(Ordering::Relaxed));
        let own = f64::from_bits(self.process_load.load(Ordering::Relaxed));
        let rss = memory("/proc/self/status", "VmRSS:");
        let mut data = json!({});
        if ws {
            data["op"] = json!("stats")
        }
        data["frameStats"] = Value::Null;
        data["players"] = json!(self.players.load(Ordering::Relaxed));
        data["playingPlayers"] = json!(self.playing.load(Ordering::Relaxed));
        data["uptime"] = json!(uptime);
        data["memory"] = json!({"free":0,"used":rss,"allocated":rss,"reservable":self.limit});
        data["cpu"] = json!({"cores":self.cores,"systemLoad":load,"lavalinkLoad":own});
        data
    }
}

#[test]
fn first_sample_and_memory() {
    let s = Stats::new();
    let v = s.get(false);
    assert_eq!(v["cpu"]["systemLoad"], 0.0);
    assert_eq!(v["cpu"]["lavalinkLoad"], 0.0);
    assert_eq!(s.get(true)["cpu"], v["cpu"]);
    assert_eq!(v["memory"]["free"], 0);
    assert_eq!(v["memory"]["allocated"], v["memory"]["used"]);
    assert!(v["memory"]["used"].as_u64().unwrap() > 0 && s.limit > 0);
}

// A single producer, the pacing thread. The two one-minute counters
// are published together so that two windows are never mixed.
#[derive(Default)]
pub struct Frames {
    since: AtomicU64,
    ended: AtomicU64,
    minute: AtomicU64,
    current: AtomicU64,
    last: AtomicU64,
}
impl Frames {
    pub fn record(&self, sent: bool, ms: u64) {
        let minute = ms / 60_000;
        if self.minute.load(Ordering::Relaxed) != minute {
            self.last
                .store(self.current.swap(0, Ordering::Relaxed), Ordering::Relaxed);
            self.minute.store(minute, Ordering::Relaxed);
        }
        self.current
            .fetch_add(if sent { 1 << 32 } else { 1 }, Ordering::Relaxed);
    }
    pub fn transition(&self, playing: bool, ms: u64) {
        if !playing {
            self.ended.store(ms, Ordering::Relaxed);
        } else if ms.saturating_sub(self.ended.load(Ordering::Relaxed)) > 100
            || self.since.load(Ordering::Relaxed) == 0
        {
            self.since.store(ms, Ordering::Relaxed);
        }
    }
    fn sample(&self, cutoff: u64) -> Option<(i64, i64)> {
        let since = self.since.load(Ordering::Relaxed);
        let packed = self.last.load(Ordering::Relaxed);
        (since != 0 && since < cutoff).then_some(((packed >> 32) as i64, packed as u32 as i64))
    }
}
pub fn frame_stats<'a>(players: impl Iterator<Item = &'a Frames>, ms: u64) -> Value {
    let cutoff = (ms / 60_000).saturating_sub(1) * 60_000;
    let (n, s, l) = players
        .filter_map(|p| p.sample(cutoff))
        .fold((0, 0, 0), |(n, s, l), (sent, lost)| {
            (n + 1, s + sent, l + lost)
        });
    if n == 0 {
        Value::Null
    } else {
        json!({"sent":s/n,"nulled":l/n,"deficit":(3000*n-s-l)/n})
    }
}

#[test]
fn previous_minute_and_gaps() {
    let f = Frames::default();
    let g = Frames::default();
    for player in [&f, &g] {
        player.transition(true, 59999);
        player.record(true, 60_000);
        player.record(false, 61_000);
        player.record(false, 120_000);
    }
    let sample = |ms| frame_stats([&f, &g].into_iter(), ms);
    assert_eq!(sample(119_999), Value::Null);
    assert_eq!(sample(120_000), json!({"sent":1,"nulled":1,"deficit":2998}));
    f.transition(false, 120_000);
    f.transition(true, 120_100);
    g.transition(false, 120_000);
    g.transition(true, 120_101);
    assert!(g.sample(60_000).is_none());
    assert_eq!(sample(120_102)["sent"], 1);
    f.transition(false, 120_110);
    f.transition(true, 120_211);
    assert_eq!(sample(120_212), Value::Null);
}
