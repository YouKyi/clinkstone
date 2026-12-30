use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tokio::{net::lookup_host, time::timeout};

const SUBNET: u128 = 1 << 64;
const WEEK_MS: i64 = 7 * 24 * 3600 * 1000;
const MAX_FAILURES: usize = 65536;
pub(crate) const ABSTRACT: &str =
    "com.sedmelluq.lava.extensions.youtuberotator.planner.AbstractRoutePlanner";
const ROTATE: &str = "com.sedmelluq.lava.extensions.youtuberotator.planner.RotatingIpRoutePlanner";
const BALANCE: &str =
    "com.sedmelluq.lava.extensions.youtuberotator.planner.BalancingIpRoutePlanner";
const NANO: &str = "com.sedmelluq.lava.extensions.youtuberotator.planner.NanoIpRoutePlanner";
const ROTATING_NANO: &str =
    "com.sedmelluq.lava.extensions.youtuberotator.planner.RotatingNanoIpRoutePlanner";
const NO_IP: &str = "Can't find a free ip";

#[derive(Clone, Debug)]
pub struct RateLimit {
    pub ip_blocks: Vec<String>,
    pub excluded_ips: Vec<String>,
    pub strategy: String,
    pub retry_limit: i32,
    pub search_triggers_fail: bool,
}
impl Default for RateLimit {
    fn default() -> Self {
        Self {
            ip_blocks: vec![],
            excluded_ips: vec![],
            strategy: "RotateOnBan".into(),
            retry_limit: -1,
            search_triggers_fail: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Strategy {
    Rotate,
    Balance,
    Nano,
    RotatingNano,
}

struct Block {
    base: u128,
    // Inclusive rank so as to also represent the whole IPv6 space.
    last: u128,
    v6: bool,
}
impl Block {
    fn parse(value: &str) -> Result<Self, String> {
        let invalid =
            || format!("Invalid IP Block '{value}', make sure to provide a valid CIDR notation");
        let (addr, prefix) = value
            .split_once('/')
            .map_or((value, None), |(a, b)| (a, Some(b)));
        let v6 = addr.contains(':');
        let bits: u32 = if v6 { 128 } else { 32 };
        let prefix = match prefix {
            None => bits,
            Some(p)
                if p.len() <= (if v6 { 3 } else { 2 }) && p.bytes().all(|b| b.is_ascii_digit()) =>
            {
                p.parse::<u32>().map_err(|_| invalid())?
            }
            _ => return Err(invalid()),
        };
        let spare = bits.checked_sub(prefix).ok_or_else(invalid)?;
        let last = if spare == 128 {
            u128::MAX
        } else {
            (1u128 << spare) - 1
        };
        let base = if v6 {
            let ip = addr.parse::<Ipv6Addr>().map_err(|_| invalid())?;
            // The lavaplayer mask also keeps the first host bit (RP-041).
            u128::from(ip) & !(last >> 1)
        } else {
            let mut octets = [0u8; 4];
            let mut parts = addr.split('.');
            for octet in &mut octets {
                let s = parts.next().ok_or_else(invalid)?;
                if s.is_empty() || s.len() > 3 || !s.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid());
                }
                *octet = s
                    .parse()
                    .map_err(|_| format!("Value [{s}] not in range [0,255]"))?;
            }
            if parts.next().is_some() {
                return Err(invalid());
            }
            u32::from_be_bytes(octets).into()
        };
        if v6 {
            tracing::info!(target: "com.sedmelluq.lava.extensions.youtuberotator.tools.ip.Ipv6Block", "Using Ipv6Block with {} addresses", block_size(last));
        } else {
            tracing::info!(target: "com.sedmelluq.lava.extensions.youtuberotator.tools.ip.Ipv4Block", "Using Ipv4Block with {} addresses", block_size(last));
        }
        Ok(Self { base, last, v6 })
    }
}

struct State {
    failing: HashMap<IpAddr, i64>,
    current: Option<IpAddr>,
    last_failure: Option<IpAddr>,
    rotate: bool,
    rotations: u128,
    index: u128,
    nano_start: Instant,
    subnet: u128,
}

pub struct RoutePlanner {
    blocks: Vec<Block>,
    last: u128,
    v6: bool,
    strategy: Strategy,
    excluded: HashSet<IpAddr>,
    pub(crate) retries: u32,
    pub(crate) search_triggers_fail: bool,
    state: Mutex<State>,
}

fn timestamp() -> i64 {
    (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
fn date(ms: i64) -> String {
    let t = OffsetDateTime::from_unix_timestamp(ms / 1000).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:.3} {:.3} {:02} {:02}:{:02}:{:02} UTC {}",
        t.weekday().to_string(),
        t.month().to_string(),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.year()
    )
}
fn block_size(last: u128) -> String {
    last.checked_add(1)
        .map(|v| v.to_string())
        .unwrap_or_else(|| "340282366920938463463374607431768211456".into())
}

pub(crate) fn address(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v) => format!("/{v}"),
        IpAddr::V6(v) => format!("/{}", v.segments().map(|n| format!("{n:x}")).join(":")),
    }
}

impl RoutePlanner {
    pub async fn new(config: RateLimit) -> Result<Option<Arc<Self>>, String> {
        if config.ip_blocks.is_empty() {
            return Ok(None);
        }
        let strategy = match config
            .strategy
            .trim_matches(|c: char| c <= ' ')
            .to_ascii_lowercase()
            .as_str()
        {
            "rotateonban" => Strategy::Rotate,
            "loadbalance" => Strategy::Balance,
            "nanoswitch" => Strategy::Nano,
            "rotatingnanoswitch" => Strategy::RotatingNano,
            _ => return Err("Unknown strategy!".into()),
        };
        let mut blocks = Vec::new();
        let mut v6 = false;
        let mut last = None::<u128>;
        for s in config.ip_blocks {
            let mut block = Block::parse(&s)?;
            if let Some(end) = last {
                if v6 != block.v6 {
                    return Err("All Ip Blocks must have the same type for a combined block".into());
                }
                block.last = end
                    .checked_add(1)
                    .and_then(|n| n.checked_add(block.last))
                    .ok_or("Too many IP addresses")?;
            }
            v6 = block.v6;
            last = Some(block.last);
            blocks.push(block);
        }
        let last = last.ok_or(NO_IP)?;
        if strategy == Strategy::Nano && !v6 {
            return Err(
                "Nano IP Route planner requires an IPv6Block which is greater or equal to a /64"
                    .into(),
            );
        }
        if strategy == Strategy::RotatingNano && (!v6 || last < SUBNET - 1) {
            return Err("Please use a bigger IPv6 Block!".into());
        }
        let mut excluded = HashSet::new();
        for host in config.excluded_ips {
            let ip = timeout(Duration::from_secs(3), lookup_host((host.as_str(), 0)))
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|mut ips| ips.next())
                .ok_or("Failed to get excluded IP")?
                .ip();
            excluded.insert(ip);
        }
        let class = match strategy {
            Strategy::Rotate => ROTATE,
            Strategy::Balance => BALANCE,
            Strategy::Nano => NANO,
            Strategy::RotatingNano => ROTATING_NANO,
        };
        tracing::info!(target: ABSTRACT, "Active RoutePlanner: {class} using total of {} ips", block_size(last));
        Ok(Some(Arc::new(Self {
            blocks,
            last,
            v6,
            strategy,
            excluded,
            search_triggers_fail: config.search_triggers_fail,
            retries: match config.retry_limit {
                ..0 => 10,
                0 => i32::MAX as u32,
                n => n as u32,
            },
            state: Mutex::new(State {
                failing: HashMap::new(),
                current: None,
                last_failure: None,
                rotate: false,
                rotations: 0,
                index: 0,
                nano_start: Instant::now(),
                subnet: 0,
            }),
        })))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn at(&self, index: u128) -> IpAddr {
        let i = self.blocks.partition_point(|b| b.last < index);
        let start = if i == 0 {
            0
        } else {
            self.blocks[i - 1].last + 1
        };
        let b = &self.blocks[i];
        let mut offset = index - start;
        if self.strategy == Strategy::Balance && self.v6 && b.last - start >= u32::MAX as u128 {
            offset &= (b.last - start) >> 1;
        }
        let ip = b.base.wrapping_add(offset);
        if self.v6 {
            Ipv6Addr::from(ip).into()
        } else {
            Ipv4Addr::from(ip as u32).into()
        }
    }

    pub(crate) fn choose(
        &self,
        remote: &[IpAddr],
    ) -> Result<(Option<IpAddr>, IpAddr), &'static str> {
        let candidates: Vec<_> = remote
            .iter()
            .copied()
            .filter(|ip| ip.is_ipv6() == self.v6)
            .collect();
        if candidates.is_empty() {
            if self.v6 && !remote.is_empty() {
                // RP-023: RotateOnBan keeps the last address even without AAAA.
                let local = if self.strategy == Strategy::Rotate {
                    let mut state = self.state();
                    state.rotate = false;
                    state.current
                } else {
                    None
                };
                const FALLBACK: &str =
                    "Could not look up AAAA record for host. Falling back to unbalanced IPv4.";
                match self.strategy {
                    Strategy::Rotate => tracing::warn!(target: ROTATE, "{FALLBACK}"),
                    Strategy::Balance => tracing::warn!(target: BALANCE, "{FALLBACK}"),
                    Strategy::Nano => tracing::warn!(target: NANO, "{FALLBACK}"),
                    Strategy::RotatingNano => tracing::warn!(target: ROTATING_NANO, "{FALLBACK}"),
                }
                return Ok((local, remote[rand::random_range(0..remote.len())]));
            }
            return Err("Could not resolve host");
        }
        // Tracing subscribers can block. No emission under the plan lock.
        let mut skipped = Vec::new();
        let warn = tracing::enabled!(target: ABSTRACT, tracing::Level::WARN);
        let mut state = self.state();
        let changed = state.current.is_none() || state.rotate;
        let nanos = state.nano_start.elapsed().as_nanos();
        let result = self.select(
            &mut state,
            timestamp(),
            nanos,
            warn.then_some(&mut skipped),
            |last| rand::random_range(0..=last),
        );
        drop(state);
        for ip in skipped {
            tracing::warn!(target: ABSTRACT, "{} was chosen, but is marked as failing, retrying...",address(ip));
        }
        let local = result?;
        match self.strategy {
            Strategy::Rotate if changed => {
                tracing::info!(target: ROTATE, "Selected {} as new outgoing ip",address(local))
            }
            Strategy::Nano => {
                tracing::debug!(target: NANO, "Selected {} as new outgoing ip",address(local))
            }
            Strategy::RotatingNano => {
                tracing::debug!(target: ROTATING_NANO, "Selected {} as new outgoing ip",address(local))
            }
            _ => {}
        }
        Ok((
            Some(local),
            candidates[rand::random_range(0..candidates.len())],
        ))
    }
    fn select(
        &self,
        s: &mut State,
        now: i64,
        nanos: u128,
        mut skipped: Option<&mut Vec<IpAddr>>,
        mut draw: impl FnMut(u128) -> u128,
    ) -> Result<IpAddr, &'static str> {
        if self.strategy == Strategy::Rotate
            && !s.rotate
            && let Some(ip) = s.current
        {
            return Ok(ip);
        }
        let limit = self
            .last
            .saturating_add(1)
            .saturating_mul(2)
            .min(2 * MAX_FAILURES as u128);
        for attempt in 0..limit {
            let n = match self.strategy {
                Strategy::Rotate => {
                    let step = if self.last < 128 { 1 } else { 10 + draw(9) };
                    let Some(next) = s.index.checked_add(step).filter(|i| i - 1 <= self.last)
                    else {
                        s.index = 0;
                        continue;
                    };
                    s.index = next;
                    if self.last >= SUBNET && attempt % 129 == 128 {
                        s.rotations = s.rotations.saturating_add(
                            SUBNET.saturating_add_signed(rand::random::<i64>() as i128),
                        );
                    }
                    next - 1
                }
                Strategy::Balance => draw(self.last),
                Strategy::Nano | Strategy::RotatingNano => {
                    let subnet = if self.strategy == Strategy::Nano {
                        draw(self.last / SUBNET)
                    } else {
                        if s.subnet > self.last / SUBNET {
                            s.subnet = 0;
                        }
                        s.subnet
                    };
                    let start = subnet * SUBNET;
                    start + (nanos + attempt) % ((self.last - start).min(SUBNET - 1) + 1)
                }
            };
            let ip = self.at(n);
            if self.excluded.contains(&ip) {
                continue;
            }
            if let Some(&ms) = s.failing.get(&ip) {
                if now - ms <= WEEK_MS {
                    if let Some(log) = &mut skipped {
                        log.push(ip);
                    }
                    continue;
                }
                s.failing.remove(&ip);
            }
            s.current = Some(ip);
            s.rotate = false;
            return Ok(ip);
        }
        Err(NO_IP)
    }

    pub(crate) fn failed(&self, ip: IpAddr) -> Result<(), &'static str> {
        let mut s = self.state();
        let now = timestamp();
        if s.failing.len() >= MAX_FAILURES {
            s.failing.retain(|_, ms| now - *ms <= WEEK_MS);
            if s.failing.len() >= MAX_FAILURES {
                return Err(NO_IP);
            }
        }
        let repeated = s.last_failure.replace(ip) == Some(ip);
        let pending = s.rotate;
        s.failing.insert(ip, now);
        match self.strategy {
            Strategy::Rotate if s.current == Some(ip) && !s.rotate => {
                s.rotate = true;
                s.rotations = s.rotations.saturating_add(1);
            }
            Strategy::RotatingNano => {
                s.subnet += 1;
                s.nano_start = Instant::now();
            }
            _ => {}
        }
        drop(s);
        if self.strategy == Strategy::Rotate {
            if repeated {
                tracing::warn!(target: ROTATE, "Address {} was already failing, not triggering next()",address(ip));
            } else if pending {
                tracing::warn!(target: ROTATE, "Call to next() even when previous next() hasn't completed yet");
            }
        }
        Ok(())
    }

    /// NET-116: a literal address only. This route never resolves a name.
    pub fn free(&self, value: &str) -> Result<(), &'static str> {
        let ip = value
            .parse::<IpAddr>()
            .map_err(|_| "Invalid address: expected an IP literal")?;
        self.state().failing.remove(&ip);
        Ok(())
    }
    pub fn free_all(&self) {
        self.state().failing.clear()
    }
    /// RP-085: before the first RotateOnBan address, the 4.3.0 API answers 500.
    pub fn status(&self) -> Result<Value, &'static str> {
        let s = self.state();
        let failing: Vec<_> = s
            .failing
            .iter()
            .map(|(&ip, &ms)| {
                json!({
                    "failingAddress":address(ip),"failingTimestamp":ms,"failingTime":date(ms)
                })
            })
            .collect();
        let size = block_size(self.last);
        let mut details = json!({"ipBlock":{"type":if self.v6 {"Inet6Address"}else{"Inet4Address"},"size":size},"failingAddresses":failing});
        let class = match self.strategy {
            Strategy::Rotate => {
                details["rotateIndex"] = json!(s.rotations.to_string());
                details["ipIndex"] = json!(s.index.to_string());
                details["currentAddress"] = json!(address(
                    s.current
                        .ok_or("RotatingIpRoutePlanner.getCurrentAddress() is null")?
                ));
                "RotatingIpRoutePlanner"
            }
            Strategy::Balance => "BalancingIpRoutePlanner",
            Strategy::Nano | Strategy::RotatingNano => {
                details["currentAddressIndex"] =
                    json!(s.nano_start.elapsed().as_nanos().to_string());
                if self.strategy == Strategy::RotatingNano {
                    details["blockIndex"] = json!(s.subnet.to_string());
                    "RotatingNanoIpRoutePlanner"
                } else {
                    "NanoIpRoutePlanner"
                }
            }
        };
        Ok(json!({"class":class,"details":details}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(strategy: &str, block: &str) -> RateLimit {
        RateLimit {
            strategy: strategy.to_owned(),
            ip_blocks: vec![block.into()],
            ..Default::default()
        }
    }
    async fn plan(strategy: &str, block: &str) -> Arc<RoutePlanner> {
        RoutePlanner::new(config(strategy, block))
            .await
            .expect("config")
            .expect("active")
    }

    #[tokio::test]
    async fn settings() {
        assert!(
            RoutePlanner::new(RateLimit::default())
                .await
                .expect("empty")
                .is_none()
        );
        for cfg in [
            config("unknown", "127.0.0.1"),
            config("NanoSwitch", "10.0.0.1"),
            config("RotatingNanoSwitch", "::1/65"),
            config("LoadBalance", "300.0.0.7"),
            config("LoadBalance", "::1/129"),
            config("LoadBalance", "10.0.0.1/35"),
            RateLimit {
                ip_blocks: vec!["10.0.0.1".into(), "::1".into()],
                ..Default::default()
            },
        ] {
            assert!(RoutePlanner::new(cfg).await.is_err());
        }
        let p = plan("  rOtATEonban ", "127.0.0.1").await;
        assert!(p.status().is_err());
        let addr = IpAddr::from([127, 0, 0, 1]);
        assert_eq!(p.choose(&[addr]), Ok((Some(addr), addr)));
        p.failed(addr).expect("mark");
        p.failed(addr).expect("same address");
        let s = p.status().expect("active");
        assert_eq!(s["details"]["rotateIndex"], "1");
        assert_eq!(s["details"]["ipIndex"], "1");
        assert_eq!(s["details"]["currentAddress"], "/127.0.0.1");
        assert_eq!(
            s["details"]["failingAddresses"][0]["failingAddress"],
            "/127.0.0.1"
        );
        assert!(p.free("localhost").is_err());
        assert_eq!(p.choose(&[addr]), Err(NO_IP));
        assert_eq!(
            p.select(&mut p.state(), timestamp() + WEEK_MS + 1, 0, None, |_| 1),
            Ok(addr)
        );
        p.free("127.0.0.1").expect("release");
        assert_eq!(date(1798300000000), "Sat Dec 26 15:46:40 UTC 2026");
        let v6 = IpAddr::from(Ipv6Addr::LOCALHOST);
        for strategy in [
            "RotateOnBan",
            "LoadBalance",
            "NanoSwitch",
            "RotatingNanoSwitch",
        ] {
            let planner = plan(strategy, "2001:db8::/64").await;
            assert_eq!(planner.choose(&[addr]), Ok((None, addr)));
            let local = planner.choose(&[v6]).expect("IPv6").0.expect("source");
            assert!(local.is_ipv6());
            let expected = (strategy == "RotateOnBan").then_some(local);
            assert_eq!(planner.choose(&[addr]), Ok((expected, addr)));
        }
        let p = plan("NanoSwitch", "2001:DB8::/48").await;
        assert_eq!(
            p.status().expect("active")["details"]["ipBlock"]["size"],
            "1208925819614629174706176"
        );
        assert!(p.choose(&[v6]).expect("nano").0.is_some());
        assert_eq!(p.choose(&[addr]), Ok((None, addr)));
        assert_eq!(
            address("2001:db8::1".parse().expect("ip")),
            "/2001:db8:0:0:0:0:0:1"
        );
    }

    #[tokio::test]
    async fn exclusions_and_block_boundaries() {
        let p = RoutePlanner::new(RateLimit {
            ip_blocks: vec!["10.0.0.5/31".into(), "10.0.1.1".into()],
            excluded_ips: vec!["10.0.0.5".into()],
            ..Default::default()
        })
        .await
        .expect("config")
        .expect("active");
        let remote = IpAddr::from([1, 1, 1, 1]);
        for expected in [[10, 0, 0, 6], [10, 0, 1, 1]] {
            let ip = p.choose(&[remote]).expect("output").0.expect("ip");
            assert_eq!(ip, IpAddr::from(expected));
            p.failed(ip).expect("mark");
        }
        assert_eq!(p.choose(&[remote]), Err(NO_IP));
        p.free_all();
        assert_eq!(
            p.status().expect("state")["details"]["failingAddresses"],
            json!([])
        );
        assert!(p.choose(&[remote]).is_ok());
        let p = RoutePlanner::new(RateLimit {
            excluded_ips: vec!["2001:db8::a".into()],
            ..config("NanoSwitch", "2001:db8::/64")
        })
        .await
        .expect("config")
        .expect("active");
        assert_eq!(
            address(
                p.select(&mut p.state(), timestamp(), 10, None, |_| 0)
                    .expect("nano")
            ),
            "/2001:db8:0:0:0:0:0:b"
        );
    }

    #[tokio::test]
    #[ignore = "crates/sources/check: series from the real lavaplayer classes"]
    async fn java_routes() {
        let rows = std::fs::read_to_string("/work/routes.tsv").expect("series");
        let mut lines = rows
            .lines()
            .map(|line| line.split_once('\t').expect("columns"));
        let mut draws = lines
            .by_ref()
            .take(24)
            .enumerate()
            .map(|(i, (name, n))| {
                assert_eq!(name, if i < 12 { "step" } else { "offset" });
                n.parse::<u128>().expect("step")
            })
            .collect::<Vec<_>>()
            .into_iter();
        for (strategy, cidr, class) in [
            ("RotateOnBan", "10.0.0.5/24", "RotatingIpRoutePlanner"),
            ("LoadBalance", "10.0.0.7/24", "BalancingIpRoutePlanner"),
            ("NanoSwitch", "2001:db8::/64", "NanoIpRoutePlanner"),
            (
                "RotatingNanoSwitch",
                "2001:db8::/62",
                "RotatingNanoIpRoutePlanner",
            ),
        ] {
            let p = plan(strategy, cidr).await;
            for _ in 0..12 {
                let (name, expected) = lines.next().expect("Java address");
                assert_eq!(name, class);
                // Replay the JVM's random draws and nanoseconds, the only non-deterministic values.
                let nanos = if p.v6 {
                    u128::from(expected[1..].parse::<Ipv6Addr>().expect("address")) % SUBNET
                } else {
                    0
                };
                let actual = p
                    .select(&mut p.state(), timestamp(), nanos, None, |last| {
                        if last == 0 {
                            return 0;
                        }
                        let n = draws.next().expect("Java draw");
                        assert!(n <= last);
                        n
                    })
                    .expect("Rust address");
                assert_eq!(address(actual), expected);
                assert_eq!(p.status().expect("state")["class"], class);
                if matches!(p.strategy, Strategy::Rotate | Strategy::RotatingNano) {
                    p.failed(actual).expect("rotation")
                }
            }
        }
        assert_eq!(draws.next(), None);
        assert_eq!(lines.next(), Some(("error", NO_IP)));
        assert!(
            plan("RotateOnBan", "10.0.0.5/25")
                .await
                .choose(&[IpAddr::from([127, 0, 0, 1])])
                .is_ok()
        );
        assert_eq!(
            lines.next(),
            Some(("error", "Index out of bounds for the CombinedBlock"))
        );
        assert!(
            plan("NanoSwitch", "2001:db8::/48")
                .await
                .choose(&[Ipv6Addr::LOCALHOST.into()])
                .is_ok()
        );
        assert_eq!(lines.next(), None);
    }
}
