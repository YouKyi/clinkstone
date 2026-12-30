//! The local host is only compiled for the java Docker target.
use crate::{Config, host::Options};
use hyper::header::HeaderValue;
use landlock::{
    ABI, Access, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
    RulesetStatus,
};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    net::TcpListener,
    os::unix::{
        fs::{DirBuilderExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

const JAVA: &str = "/opt/jre/bin/java";
const HOST: &str = "/opt/host/Lavalink.jar";
const BRIDGE: &str = "/opt/host/bridge.jar";

pub struct Settings {
    pub heap: u16,
    pub logs: bool,
    pub deadline: Duration,
    pub all: bool,
}

pub struct Local {
    pub dir: PathBuf,
    pub auth: watch::Sender<HeaderValue>,
    heap: u16,
    port: u16,
    names: Vec<String>,
    logs: bool,
    jars: Vec<PathBuf>,
}

fn random() -> Result<String, String> {
    let mut n = [0; 32];
    getrandom::fill(&mut n).map_err(|_| "Randomness unavailable")?;
    use base64::Engine;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(n))
}

const ROOT: &str = "/tmp/lvrs-plugin-host";

pub fn clean() -> Result<(), String> {
    match fs::remove_dir_all(ROOT) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Cannot remove the old host directory ({e})")),
    }
}

pub struct Artifact {
    pub group: String,
    pub name: String,
    version: String,
    url: String,
}

impl Artifact {
    pub fn new(
        c: &Config,
        plugin: &crate::config::Plugin,
        group: &str,
        name: &str,
        version: &str,
    ) -> Result<Self, String> {
        let repo = plugin.repository.as_ref().unwrap_or(if plugin.snapshot {
            &c.default_plugin_snapshot_repository
        } else {
            &c.default_plugin_repository
        });
        if ![group, name, version].into_iter().all(|s| {
            s.len() <= 200
                && s.split('.').all(|part| !part.is_empty())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
        }) || repo.len() > 8192
            || !url::Url::parse(repo).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.has_host()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
            })
            || repo.chars().any(char::is_control)
        {
            return Err("Invalid Maven repository or coordinates".into());
        }
        let url = format!(
            "{}/{}/{name}/{version}/{name}-{version}.jar",
            repo.trim_end_matches('/'),
            group.replace('.', "/")
        );
        Ok(Self {
            group: group.into(),
            name: name.into(),
            version: version.into(),
            url,
        })
    }
}

fn contains_password(value: &Value, password: &str) -> bool {
    use subtle::ConstantTimeEq;
    match value {
        Value::String(s) => bool::from(s.as_bytes().ct_eq(password.as_bytes())),
        Value::Array(a) => a.iter().any(|v| contains_password(v, password)),
        Value::Object(o) => o.values().any(|v| contains_password(v, password)),
        _ => false,
    }
}

fn configuration(
    config: &Config,
    names: &[String],
    wasm: &[&str],
    port: u16,
    logs: bool,
) -> Result<Value, String> {
    let mut plugins = json!({});
    if let Some(fields) = config.plugin_config.as_object() {
        for (key, value) in fields {
            let known = sources::KNOWN_PLUGINS.iter().find(|name| {
                key.eq_ignore_ascii_case(name)
                    || name
                        .strip_suffix("-plugin")
                        .is_some_and(|s| key.eq_ignore_ascii_case(s))
            });
            if wasm.contains(&key.as_str()) || known.is_some_and(|n| !names.iter().any(|s| s == n))
            {
                continue;
            }
            if contains_password(value, &config.password) {
                return Err("Client password present in the JAR configuration".into());
            }
            plugins[key] = value.clone();
        }
    }
    let mut data = json!({
        "spring":{"cloud":{"config":{"enabled":false}}},
        "server": {"address":"127.0.0.1","port":port},
        "lavalink":{"server":{"playerUpdateInterval":1,"gc-warnings":false,
          "sources":{"youtube":false,"soundcloud":false,"bandcamp":false,"twitch":false,
                     "vimeo":false,"nico":false,"local":false,"http":false}}},
        "plugins":plugins,
        "logging":{"request":{"enabled":false}},
        "metrics":{"prometheus":{"enabled":false}}
    });
    if !logs {
        data["logging"]["level"] = json!({"root":"OFF"});
    }
    Ok(data)
}

type Jar = (PathBuf, Vec<(String, String)>);

impl Settings {
    pub async fn prepare(
        self,
        config: &Config,
        mut jars: Vec<Jar>,
        declarations: &[Artifact],
    ) -> Result<Arc<Options>, String> {
        let mut reserved = Vec::new();
        let port = loop {
            let socket =
                TcpListener::bind(("127.0.0.1", 0)).map_err(|_| "Local port unavailable")?;
            let port = socket
                .local_addr()
                .map_err(|_| "Local port unavailable")?
                .port();
            if port != config.port && port != 2333 {
                break port;
            }
            reserved.push(socket);
        };
        let dir = PathBuf::from(ROOT);
        let plugins = dir.join("plugins");
        let install = || -> io::Result<()> {
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            fs::create_dir(&plugins)?;
            fs::create_dir(dir.join("tmp"))?;
            symlink(BRIDGE, plugins.join("bridge.jar"))?;
            fs::File::create_new(dir.join("application.yml"))?;
            Ok(())
        };
        install().map_err(|e| format!("Cannot prepare the host, check /tmp ({e})"))?;
        if !declarations.is_empty() {
            let client = crate::config::plugin_client(&config.allowed_hosts)?;
            for d in declarations {
                let exact = jars
                    .iter()
                    .any(|(_, entries)| entries.iter().any(|(n, _)| n == &d.name));
                let mut present = false;
                // Like PluginManager, try the file name if the manifest differs.
                jars.retain(|(path, entries)| {
                    let file = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();
                    let stem = file
                        .split(|c: char| c.is_ascii_digit())
                        .next()
                        .unwrap_or_default();
                    let stem = stem.strip_suffix("-v").unwrap_or(stem);
                    let alias = !exact && stem.strip_suffix('-').unwrap_or(stem) == d.name;
                    if let Some((_, v)) = entries.iter().find(|(n, _)| n == &d.name || alias) {
                        present |= v == &d.version;
                        return v == &d.version;
                    }
                    true
                });
                if present {
                    continue;
                }
                let bytes =
                    crate::config::download(&client, &d.url, 64 << 20, Duration::from_secs(120))
                        .await
                        .map_err(|e| format!("Cannot download {} ({e})", d.url))?;
                let path = plugins.join(format!("{}-{}.jar", d.name, d.version));
                use std::io::Write;
                fs::File::create_new(&path)
                    .and_then(|mut file| file.write_all(&bytes))
                    .map_err(|e| format!("Cannot write the JAR ({e})"))?;
                let entries = crate::config::jar(&path, true)
                    .map_err(|e| format!("Invalid JAR of {} ({e})", d.url))?;
                use sha2::{Digest, Sha256};
                eprintln!(
                    "Downloaded JAR {} SHA-256 {:x}",
                    d.url,
                    Sha256::digest(&bytes)
                );
                jars.push((path, entries));
            }
        }
        let mut files = vec![];
        let mut names = vec![];
        for (index, (path, entries)) in jars.into_iter().enumerate() {
            let file = path.canonicalize().map_err(|_| "JAR inaccessible")?;
            if !file.starts_with(&plugins) {
                symlink(&file, plugins.join(format!("local-{index}.jar")))
                    .map_err(|e| e.to_string())?;
            }
            files.push(file);
            names.extend(entries.into_iter().map(|(name, _)| name));
        }
        let url = url::Url::parse(&format!("http://127.0.0.1:{port}"))
            .map_err(|_| "Invalid local port")?;
        let auth = HeaderValue::from_static("inactive");
        Ok(Arc::new(Options {
            url,
            auth: auth.clone(),
            deadline: self.deadline,
            all: self.all,
            local: Some(Local {
                dir,
                port,
                names,
                logs: self.logs,
                heap: self.heap,
                jars: files,
                auth: watch::channel(auth).0,
            }),
        }))
    }
}

pub struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    pub fn exited(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }
}

impl Local {
    pub fn configure(
        &self,
        config: &Config,
        modules: &[Arc<sources::native::Plugin>],
    ) -> Result<(), String> {
        // The Wasm manifests are only available after the server is confined.
        let wasm = modules
            .iter()
            .map(|m| m.manifest().plugin_name.as_str())
            .collect::<Vec<_>>();
        let data = configuration(config, &self.names, &wasm, self.port, self.logs)?;
        fs::write(self.dir.join("application.yml"), data.to_string())
            .map_err(|e| format!("Cannot configure Java ({e})"))
    }

    pub fn launch(&self) -> Result<Running, String> {
        let clear = || -> io::Result<()> {
            // The directory itself carries the Landlock rules and must keep its inode.
            for entry in fs::read_dir(self.dir.join("tmp"))? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    fs::remove_dir_all(entry.path())?;
                } else {
                    fs::remove_file(entry.path())?;
                }
            }
            Ok(())
        };
        clear().map_err(|e| format!("Cannot clean up the Java temporary files ({e})"))?;
        let password = random()?;
        let mut auth = HeaderValue::from_str(&password).map_err(|_| "Invalid host password")?;
        auth.set_sensitive(true);
        self.auth.send_replace(auth);
        for path in &self.jars {
            tracing::warn!(target: "lavalink.server.PluginHost",
                "Starting Java for {:?}, maximum heap {} MiB excluding native memory",
                path.file_name().unwrap_or_default(),
                self.heap
            );
        }
        Command::new(env::current_exe().map_err(|_| "Binary unavailable")?)
            .arg("--plugin-host")
            .arg(std::process::id().to_string())
            .arg(self.heap.to_string())
            .arg(self.logs.to_string())
            .current_dir(&self.dir)
            .env_clear()
            .env("LAVALINK_SERVER_PASSWORD", password)
            .stdin(Stdio::null())
            .spawn()
            .map(Running)
            .map_err(|e| format!("Cannot start Java ({e})"))
    }
}

pub fn exec() -> Result<(), Box<dyn std::error::Error>> {
    use rustix::process::{Signal, getppid, set_parent_process_death_signal};
    // PDEATHSIG follows the thread that creates the child. The main thread and the Tokio
    // threads live here as long as the server, without block_in_place.
    set_parent_process_death_signal(Some(Signal::KILL))?;
    let parent: u32 = env::args().nth(2).ok_or("Parent missing")?.parse()?;
    if getppid().is_none_or(|pid| pid.as_raw_pid() as u32 != parent) {
        return Err("Parent stopped".into());
    }
    let heap: u16 = env::args().nth(3).ok_or("Heap missing")?.parse()?;
    let dir = env::current_dir()?;
    use AccessFs::*;
    let mut rules = Ruleset::default()
        .handle_access(AccessFs::from_all(ABI::V5))?
        .create()?;
    for path in ["/opt/jre", "/lib", "/lib64"] {
        if let Ok(fd) = PathFd::new(path) {
            rules = rules.add_rule(PathBeneath::new(fd, ReadFile | ReadDir | Execute))?;
        }
    }
    for path in [
        HOST,
        "/etc/hosts",
        "/etc/resolv.conf",
        "/dev/random",
        "/dev/urandom",
    ] {
        if let Ok(fd) = PathFd::new(path) {
            rules = rules.add_rule(PathBeneath::new(fd, ReadFile))?;
        }
    }
    // XNIO also opens /dev/null for writing for its channels.
    rules = rules.add_rule(PathBeneath::new(
        PathFd::new("/dev/null")?,
        ReadFile | WriteFile,
    ))?;
    for jar in fs::read_dir(dir.join("plugins"))? {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(jar?.path())?, ReadFile))?;
    }
    rules = rules
        .add_rule(PathBeneath::new(PathFd::new(&dir)?, ReadFile | ReadDir))?
        .add_rule(PathBeneath::new(
            PathFd::new(dir.join("tmp"))?,
            WriteFile | Truncate | MakeReg | RemoveFile | MakeDir | RemoveDir,
        ))?;
    check_landlock(rules.restrict_self()?.ruleset)?;
    let mut cmd = Command::new(Path::new(JAVA));
    if env::args().nth(4).as_deref() != Some("true") {
        // The launcher errors stay visible until the replacement by Java.
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    cmd.arg(format!("-Xmx{heap}m"))
        .args([
            "-Xms24m",
            "-Xss512k",
            "-XX:MaxMetaspaceSize=256m",
            "-XX:+UseSerialGC",
            "-XX:TieredStopAtLevel=1",
            "-XX:+ExitOnOutOfMemoryError",
            "-XX:+DisableAttachMechanism",
            "-XX:-UsePerfData",
            "-Dfile.encoding=UTF-8",
            "-Dspring.config.location=file:./application.yml",
        ])
        .arg(format!("-Djava.io.tmpdir={}/tmp", dir.display()))
        .args(["-jar", HOST]);
    Err(cmd.exec().into())
}

fn check_landlock(status: RulesetStatus) -> Result<(), &'static str> {
    match status {
        RulesetStatus::FullyEnforced => (),
        RulesetStatus::PartiallyEnforced => {
            eprintln!("WARNING: partial Landlock on this kernel.")
        }
        RulesetStatus::NotEnforced => {
            return Err("Landlock unavailable for Java, use pluginHost.url");
        }
    }
    Ok(())
}

#[test]
fn required_landlock() {
    assert!(check_landlock(RulesetStatus::FullyEnforced).is_ok());
    assert!(check_landlock(RulesetStatus::PartiallyEnforced).is_ok());
    assert!(check_landlock(RulesetStatus::NotEnforced).is_err());
}

#[test]
fn only_selected_plugin_settings_are_forwarded() {
    let c = Config::parse("lavalink.server.password: music\nplugins.demo.limit: 4\nplugins.other.name: ytmusic\nplugins.youtube.enabled: true\nplugins.wasm.key: private", &Default::default()).unwrap();
    let data = configuration(&c, &["demo-plugin".into()], &["wasm"], 3456, false).unwrap();
    assert_eq!(
        data["plugins"],
        json!({"demo":{"limit":4},"other":{"name":"ytmusic"}})
    );
    assert_eq!(data["server"]["address"], "127.0.0.1");
    assert_eq!(data["lavalink"]["server"]["playerUpdateInterval"], 1);
    let fallback = configuration(&c, &["youtube-plugin".into()], &["wasm"], 3456, true).unwrap();
    assert_eq!(fallback["plugins"]["youtube"]["enabled"], true);
    assert!(fallback["logging"]["level"].is_null());
    let c = Config::parse(
        "lavalink.server.password: client-secret\nplugins.demo.key: ${lavalink.server.password}",
        &Default::default(),
    )
    .unwrap();
    assert!(configuration(&c, &[], &[], 3456, false).is_err());
}

#[test]
fn maven_repository() {
    for (extra, base) in [
        ("", "releases"),
        (", snapshot: true", "snapshots"),
        (
            ", snapshot: true, repository: 'https://example.test/other/'",
            "other",
        ),
    ] {
        let c = Config::parse(&format!("lavalink.server.password: test\nlavalink.defaultPluginRepository: https://example.test/releases\nlavalink.defaultPluginSnapshotRepository: https://example.test/snapshots\nlavalink.plugins: [{{dependency: 'org.demo:test:1.0'{extra}}}]"), &Default::default()).unwrap();
        let d = Artifact::new(&c, &c.plugins[0], "org.demo", "test", "1.0").unwrap();
        assert_eq!(
            d.url,
            format!("https://example.test/{base}/org/demo/test/1.0/test-1.0.jar")
        );
    }
}
