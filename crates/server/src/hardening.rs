use crate::Config;
use landlock::{
    ABI, Access, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
    RulesetStatus,
};
use rustix::process::{DumpableBehavior, Resource, Rlimit, set_dumpable_behavior, setrlimit};
use std::{env, fs, path::Path};

pub fn protect_memory() -> std::io::Result<()> {
    set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )?;
    Ok(())
}

pub fn restrict(config: &Config) -> Result<RulesetStatus, Box<dyn std::error::Error>> {
    use AccessFs::*;
    let read = ReadFile | ReadDir;
    crate::stats::keep_open();
    // Only the static binary can relaunch itself for --js-sandbox. Its stderr goes to /dev/null.
    let mut rules = Ruleset::default()
        .handle_access(AccessFs::from_all(ABI::V5))?
        .create()?
        .add_rule(PathBeneath::new(
            PathFd::new(env::current_exe()?)?,
            Execute | ReadFile,
        ))?
        .add_rule(PathBeneath::new(
            PathFd::new("/dev/null")?,
            ReadFile | WriteFile,
        ))?;

    // The YAML is already loaded. The resolver, Tokio and the metrics re-read these files.
    for path in [
        "/etc/hosts",
        "/etc/resolv.conf",
        "/etc/nsswitch.conf",
        "/etc/gai.conf",
        "/proc/meminfo",
        "/proc/self/auxv",
        "/proc/self/cgroup",
        "/proc/self/mountinfo",
        "/sys/fs/cgroup/cpu.max",
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ] {
        if let Ok(fd) = PathFd::new(path) {
            rules = rules.add_rule(PathBeneath::new(fd, ReadFile))?;
        }
    }
    if let Ok(fd) = PathFd::new("/proc/self/fd") {
        rules = rules.add_rule(PathBeneath::new(fd, ReadDir))?;
    }
    if let Some(cert) = env::var_os("SSL_CERT_FILE")
        && Path::new(&cert).is_file()
    {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(cert)?, ReadFile))?;
    }
    if Path::new(&config.plugins_dir).is_dir() {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(&config.plugins_dir)?, read))?;
    }
    // The operator's YouTube data is re-read after the confinement.
    if let Some(dir) = config.youtube.directory.as_ref().filter(|d| d.is_dir()) {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(dir)?, read))?;
    }
    if config.sources.contains(&"local") {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(&config.local_root)?, read))?;
    }
    if let Some(log) = config.logging.file_path()
        && (!log.exists() || log.is_file())
        && let Some(parent) = log.parent()
    {
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        // In read-only mode the log knows how to fall back to the console.
        if fs::create_dir_all(dir).is_ok() && dir.canonicalize()? != Path::new("/") {
            rules = rules.add_rule(PathBeneath::new(
                PathFd::new(dir)?,
                read | WriteFile | Truncate | MakeReg | RemoveFile | MakeDir,
            ))?;
        }
    }
    #[cfg(all(feature = "java", target_os = "linux"))]
    if let Some(local) = config.host.as_ref().and_then(|o| o.local.as_ref()) {
        for path in ["/opt/jre", "/lib", "/lib64"] {
            if let Ok(fd) = PathFd::new(path) {
                rules = rules.add_rule(PathBeneath::new(fd, read | Execute))?;
            }
        }
        for path in [
            "/dev/random",
            "/dev/urandom",
            "/opt/host/Lavalink.jar",
            "/opt/host/bridge.jar",
        ] {
            rules = rules.add_rule(PathBeneath::new(PathFd::new(path)?, ReadFile))?;
        }
        rules = rules
            .add_rule(PathBeneath::new(PathFd::new(&local.dir)?, read))?
            .add_rule(PathBeneath::new(
                PathFd::new(local.dir.join("application.yml"))?,
                WriteFile | Truncate,
            ))?
            .add_rule(PathBeneath::new(
                PathFd::new(local.dir.join("tmp"))?,
                read | WriteFile | Truncate | MakeReg | RemoveFile | MakeDir | RemoveDir,
            ))?;
    }
    let status = rules.restrict_self()?.ruleset;
    match status {
        RulesetStatus::FullyEnforced => (),
        RulesetStatus::PartiallyEnforced => {
            eprintln!("WARNING: partial Landlock on this kernel.")
        }
        RulesetStatus::NotEnforced => {
            eprintln!("WARNING: Landlock unavailable, file access without additional confinement.")
        }
    }
    Ok(status)
}

#[test]
fn filesystem_is_inherited() {
    use std::{io::ErrorKind::PermissionDenied, process::Command, thread};
    let root = env::temp_dir().join(format!("lvrs-restrict-{}", std::process::id()));
    fs::create_dir_all(root.join("media")).unwrap();
    fs::write(root.join("media/track"), "test").unwrap();
    fs::create_dir_all(root.join("youtube")).unwrap();
    fs::write(root.join("youtube/api.json"), "{}").unwrap();
    fs::write(root.join("outside"), "test").unwrap();
    fs::File::open("/etc/hostname").unwrap();
    let config = Config::parse(&format!("lavalink.server.password: unit\nlavalink.server.sources.local: true\nlavalink.server.localRoot: {0}/media\nplugins.youtube.directory: {0}/youtube\nlogging.file.path: {0}/logs", root.display()), &Default::default()).unwrap();
    // The other test thread stays free to delete the directory after the attempt.
    thread::scope(|s| {
        s.spawn(|| {
            if restrict(&config).unwrap() == RulesetStatus::NotEnforced {
                return;
            }
            s.spawn(|| {
                fs::write(root.join("logs/active"), "test").unwrap();
                fs::File::open(root.join("media/track")).unwrap();
                // The figures do not depend on a rule that Linux could make obsolete.
                assert_eq!(
                    fs::File::open("/proc/self/status").unwrap_err().kind(),
                    PermissionDenied
                );
                assert!(crate::stats::memory("/proc/self/status", "VmRSS:") > 0);
                assert!(crate::stats::read("/proc/stat").starts_with("cpu "));
                fs::File::open(root.join("youtube/api.json")).unwrap();
                assert_eq!(
                    fs::write(root.join("outside"), "").unwrap_err().kind(),
                    PermissionDenied
                );
                assert_eq!(
                    fs::File::open("/etc/hostname").unwrap_err().kind(),
                    PermissionDenied
                );
                assert_eq!(
                    Command::new("/bin/true").status().unwrap_err().kind(),
                    PermissionDenied
                );
                #[cfg(target_env = "musl")]
                assert!(
                    Command::new(env::current_exe().unwrap())
                        .env_clear()
                        .current_dir("/")
                        .arg("--list")
                        .stderr(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .status()
                        .unwrap()
                        .success()
                );
            });
        });
    });
    fs::remove_dir_all(root).unwrap();
}
