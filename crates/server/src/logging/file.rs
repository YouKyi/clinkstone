use crate::config::Logging;
use flate2::{Compression, write::GzEncoder};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};
use time::{Date, Month, OffsetDateTime};

const RETRY: Duration = Duration::from_secs(60);

fn size(value: &str) -> io::Result<u64> {
    let v = value.trim().to_ascii_uppercase();
    let (n, unit) = v.split_at(v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len()));
    let multiplier = match unit.trim() {
        "" | "B" => 1,
        "KB" => 1024,
        "MB" => 1024 * 1024,
        "GB" => 1024 * 1024 * 1024,
        _ => return Err(io::Error::other("Unknown rotation unit")),
    };
    n.parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .ok_or_else(|| io::Error::other("Incorrect rotation size"))
}

pub struct Rolling {
    file: File,
    current: PathBuf,
    pattern: PathBuf,
    day: Date,
    written: u64,
    maximum: u64,
    history: i32,
    cap: u64,
    index: u32,
    retry_at: Instant,
    compression: Option<Receiver<io::Result<()>>>,
}

impl Logging {
    pub(crate) fn file_path(&self) -> Option<PathBuf> {
        if !self.name.is_empty() {
            Some(PathBuf::from(&self.name))
        } else if !self.path.is_empty() {
            Some(Path::new(&self.path).join("spring.log"))
        } else {
            None
        }
    }
}

impl Rolling {
    pub fn open(cfg: &Logging) -> io::Result<Option<Self>> {
        let Some(current) = cfg.file_path() else {
            return Ok(None);
        };
        let pattern = if cfg.file_name_pattern.is_empty() {
            format!("{}.%d{{yyyy-MM-dd}}.%i.gz", current.display())
        } else {
            cfg.file_name_pattern
                .replace("${LOG_FILE}", &current.to_string_lossy())
        }
        .replace("%d{yyyy-MM-dd}", "%d");
        let pattern = PathBuf::from(pattern);
        let template = pattern
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if !template.contains("%d") || !template.contains("%i") {
            return Err(io::Error::other("Rotation pattern without date or index"));
        }
        let maximum = size(&cfg.max_file_size)?;
        let cap = size(&cfg.total_size_cap)?;
        if maximum == 0 || cfg.max_history < 0 {
            return Err(io::Error::other("Invalid rotation limits"));
        }
        for path in [&current, &pattern] {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&current)?;
        let meta = file.metadata()?;
        let mut roll = Self {
            file,
            current,
            pattern,
            maximum,
            cap,
            history: cfg.max_history,
            written: meta.len(),
            index: 0,
            retry_at: Instant::now(),
            compression: None,
            day: OffsetDateTime::from(meta.modified()?).date(),
        };
        if cfg.clean_history {
            roll.prune(OffsetDateTime::now_utc().date())?;
        }
        Ok(Some(roll))
    }

    fn prune(&mut self, now: Date) -> io::Result<()> {
        if self.history == 0 {
            return Ok(());
        }
        let Some(template) = self.pattern.file_name().and_then(|s| s.to_str()) else {
            return Ok(());
        };
        let Some((prefix, suffix)) = template.split_once("%d") else {
            return Ok(());
        };
        let Some((separator, end)) = suffix.split_once("%i") else {
            return Ok(());
        };
        let path = self
            .pattern
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut archives = Vec::new();
        // Never delete another file from the operator's directory.
        for item in fs::read_dir(path)?.take(100_000).flatten() {
            let name = item.file_name();
            let Some(name) = name.to_str().and_then(|s| s.strip_prefix(prefix)) else {
                continue;
            };
            let Some((date, rest)) = name.split_at_checked(10) else {
                continue;
            };
            let Some(index) = rest
                .strip_prefix(separator)
                .and_then(|s| s.strip_suffix(end))
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let Some(day) = parse_day(date) else { continue };
            if !item.file_type()?.is_file() || item.path() == self.current {
                continue;
            }
            if day == self.day {
                self.index = self.index.max(index.saturating_add(1));
            }
            if (now - day).whole_days() > i64::from(self.history) {
                fs::remove_file(item.path())?;
            } else if self.cap != 0 {
                archives.push((day, index, item.path(), item.metadata()?.len()));
            }
        }
        archives.sort_unstable();
        let mut used = 0u64;
        for (_, _, name, length) in archives.into_iter().rev() {
            used = used.saturating_add(length);
            if used > self.cap {
                fs::remove_file(name)?;
            }
        }
        Ok(())
    }

    fn rotate(&mut self, today: Date) -> io::Result<()> {
        let template = self
            .pattern
            .to_string_lossy()
            .replace("%d", &self.day.to_string());
        for _ in 0..100_000 {
            let archive = PathBuf::from(template.replace("%i", &self.index.to_string()));
            let gzip = archive.extension().is_some_and(|ext| ext == "gz");
            let raw = if gzip {
                archive.with_extension("")
            } else {
                archive.clone()
            };
            // Never overwrite an archive, including if a shutdown interrupted its compression.
            if archive.try_exists()? || raw.try_exists()? {
                self.index = self
                    .index
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("Index exhausted"))?;
                continue;
            }
            File::create_new(&raw)?;
            if let Err(e) = fs::rename(&self.current, &raw) {
                let _ = fs::remove_file(&raw);
                return Err(e);
            }
            self.file = match OpenOptions::new()
                .append(true)
                .create_new(true)
                .open(&self.current)
            {
                Ok(f) => f,
                Err(e) => {
                    // The initial descriptor stays open and usable even if the directory has changed.
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        let _ = fs::rename(&raw, &self.current);
                    }
                    return Err(e);
                }
            };
            self.written = 0;
            self.index = if self.day == today {
                self.index.saturating_add(1)
            } else {
                0
            };
            self.day = today;
            if gzip {
                let (tx, rx) = mpsc::sync_channel(1);
                std::thread::Builder::new()
                    .name("log-compressor".into())
                    .spawn(move || {
                        let _ = tx.send(compress(&raw, &archive));
                    })?;
                self.compression = Some(rx);
                return Ok(());
            }
            return self.prune(today);
        }
        Err(io::Error::other("Too many archives"))
    }

    fn finish(&mut self, wait: Duration) -> io::Result<()> {
        let Some(rx) = &self.compression else {
            return Ok(());
        };
        let result = match rx.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => return Ok(()),
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("Compression interrupted")),
            Ok(result) => result,
        };
        self.compression = None;
        result?;
        self.prune(OffsetDateTime::now_utc().date())
    }
}

fn compress(raw: &Path, archive: &Path) -> io::Result<()> {
    let partial = archive.with_extension("gz.part");
    let mut src = File::open(raw)?;
    let len = src.metadata()?.len();
    let mut gz = GzEncoder::new(File::create_new(&partial)?, Compression::fast());
    let result = (|| {
        let written = io::copy(&mut (&mut src).take(len), &mut gz)?;
        if written != len {
            return Err(io::Error::other("Incomplete archive"));
        }
        gz.finish()?.sync_data()?;
        // Publish only a finished gzip, without overwriting a file created in the meantime.
        fs::hard_link(&partial, archive)
    })();
    let _ = fs::remove_file(partial);
    result?;
    fs::remove_file(raw)
}

fn parse_day(date: &str) -> Option<Date> {
    let (y, md) = date.split_once('-')?;
    let (m, d) = md.split_once('-')?;
    Date::from_calendar_date(
        y.parse().ok()?,
        Month::try_from(m.parse::<u8>().ok()?).ok()?,
        d.parse().ok()?,
    )
    .ok()
}

impl Write for Rolling {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let today = OffsetDateTime::now_utc().date();
        // While a job is in progress, keep writing. No queue of archives in memory.
        if self.finish(Duration::ZERO).is_err()
            || (self.compression.is_none()
                && self.written > 0
                && (today != self.day || self.written >= self.maximum)
                && Instant::now() >= self.retry_at
                && self.rotate(today).is_err())
        {
            self.retry_at = Instant::now() + RETRY;
            tracing::warn!(target: super::LAUNCHER,"Cannot rotate the log, retrying in one minute");
        }
        if self.written == 0 {
            self.day = today;
        }
        let n = self.file.write(data)?;
        self.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.finish(super::DRAIN)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permission_denied_then_recovery() {
        use std::os::unix::{
            fs::{MetadataExt, PermissionsExt},
            process::CommandExt,
        };
        // Cargo runs as root in the container. Check chmod with an ordinary user.
        if fs::metadata("/proc/self").unwrap().uid() == 0 {
            let child = std::process::Command::new("timeout")
                .uid(65534)
                .arg("15")
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "logging::file::tests::permission_denied_then_recovery",
                ])
                .output()
                .unwrap();
            assert!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "{child:?}"
            );
            return;
        }
        let dir = std::env::temp_dir().join(format!("lvrs-readonly-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut cfg =
            crate::config::Config::parse("lavalink.server.password: unit", &Default::default())
                .unwrap()
                .logging;
        cfg.path = dir.to_string_lossy().into();
        cfg.max_file_size = "1B".into();
        let mut log = Rolling::open(&cfg).unwrap().unwrap();
        log.write_all(b"a").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let before = Instant::now();
        log.write_all(b"b").unwrap();
        assert!(log.retry_at >= before + Duration::from_secs(60));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        log.write_all(b"c").unwrap();
        assert_eq!(fs::read(&log.current).unwrap(), b"abc");
        log.retry_at = Instant::now();
        log.write_all(b"d").unwrap();
        log.flush().unwrap();
        assert_eq!(fs::read(&log.current).unwrap(), b"d");
        let archive = File::open(dir.join(format!("spring.log.{}.0.gz", log.day))).unwrap();
        let mut text = String::new();
        flate2::read::GzDecoder::new(archive)
            .take(100)
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "abc");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn failed_compression_keeps_raw_archive() {
        let dir = std::env::temp_dir().join(format!("lvrs-archive-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("old");
        let packed = dir.join("old.gz");
        fs::write(&raw, "journal").unwrap();
        fs::write(&packed, "existing").unwrap();
        assert!(compress(&raw, &packed).is_err());
        assert_eq!(fs::read_to_string(raw).unwrap(), "journal");
        assert_eq!(fs::read_to_string(packed).unwrap(), "existing");
        assert!(!dir.join("old.gz.part").exists());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn rotation_and_history() {
        let dir = std::env::temp_dir().join(format!("lvrs-logs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let cfg =
            crate::config::Config::parse("lavalink.server.password: unit", &Default::default())
                .unwrap();
        let mut options = cfg.logging;
        assert!(Rolling::open(&options).unwrap().is_none());
        options.path = dir.to_string_lossy().into();
        options.max_file_size = "3B".into();
        let old = dir.join("spring.log.1999-02-01.3.gz");
        let other = dir.join("keep.1999-02-01.3.gz");
        for name in [&old, &other] {
            fs::write(name, "old").unwrap();
        }
        let mut file = Rolling::open(&options).unwrap().unwrap();
        file.write_all(b"old").unwrap();
        file.write_all(b"new").unwrap();
        file.flush().unwrap();
        let day = OffsetDateTime::now_utc().date();
        let packed = fs::read(dir.join(format!("spring.log.{day}.0.gz"))).unwrap();
        let mut data = String::new();
        flate2::read::GzDecoder::new(packed.as_slice())
            .read_to_string(&mut data)
            .unwrap();
        assert_eq!(data, "old");
        assert_eq!(fs::read_to_string(dir.join("spring.log")).unwrap(), "new");
        assert!(!old.exists() && other.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
