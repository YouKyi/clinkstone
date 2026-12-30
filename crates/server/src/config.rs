//! Binding of the Spring options. Never display the values or YAML excerpts.
use serde_json::Value;
mod cloud;
mod input;
mod plugins;
pub(crate) use plugins::Module;
#[cfg(all(feature = "java", target_os = "linux"))]
pub(crate) use plugins::{download, jar, plugin_client};
use std::{collections::BTreeMap, net::IpAddr, str::FromStr};

pub const FILTERS: [&str; 10] = [
    "volume",
    "equalizer",
    "karaoke",
    "timescale",
    "tremolo",
    "vibrato",
    "distortion",
    "rotation",
    "channelMix",
    "lowPass",
];
const MAX_FILE: u64 = 4 * 1024 * 1024;
type Properties = BTreeMap<String, String>;
type Result<T> = std::result::Result<T, String>;

pub struct Config {
    pub warnings: Vec<String>,
    pub address: String,
    pub port: u16,
    pub http2: bool,
    pub password: String,
    pub(crate) host: Option<std::sync::Arc<crate::host::Options>>,
    pub(crate) fallback: bool,
    #[cfg(all(feature = "java", target_os = "linux"))]
    java: Option<crate::java::Settings>,
    #[cfg(all(feature = "java", target_os = "linux"))]
    scanned: Option<plugins::Inventory>,
    pub local_root: String,
    pub allowed_hosts: Vec<String>,
    pub sources: Vec<&'static str>,
    pub filters: BTreeMap<String, bool>,
    pub player_update_interval: i32,
    pub frame_buffer_duration_ms: i32,
    pub opus_encoding_quality: i32,
    pub opus_bitrate: Option<i32>,
    pub resampling_quality: Quality,
    pub track_stuck_threshold_ms: i64,
    pub use_seek_ghosting: bool,
    pub shared_streams: bool,
    pub non_allocating_frame_buffer: bool,
    pub buffer_duration_ms: i32,
    pub transition: Option<player::Transition>,
    pub koe: Koe,
    pub youtube_search_enabled: bool,
    pub youtube: sources::youtube::Options,
    pub soundcloud_search_enabled: bool,
    pub soundcloud_filter_out_preview_tracks: bool,
    pub youtube_playlist_load_limit: i32,
    pub youtube_email: String,
    pub youtube_password: String,
    pub timeouts: Timeouts,
    pub proxy: Proxy,
    pub source_proxies: BTreeMap<String, Proxy>,
    pub rate_limit: RateLimit,
    pub has_rate_limit: bool,
    pub gc_warnings: bool,
    pub plugins: Vec<Plugin>,
    pub plugin_config: Value,
    pub plugins_dir: String,
    pub default_plugin_repository: String,
    pub default_plugin_snapshot_repository: String,
    pub cloud_config_enabled: bool,
    pub cloud_config_uri: String,
    pub cloud_password: String,
    pub prometheus_enabled: bool,
    pub prometheus_endpoint: String,
    pub logging: Logging,
    pub sentry_dsn: String,
    pub sentry_environment: String,
    pub sentry_tags: Properties,
}
#[derive(Debug, PartialEq)]
pub enum Quality {
    Low,
    Medium,
    High,
}
#[derive(Debug, PartialEq)]
pub enum CipherPolicy {
    Heuristic,
    ServerOrder,
    Preferring,
    Benchmark,
}
pub struct Koe {
    pub cipher_preference_policy: CipherPolicy,
    pub ciphers: Vec<String>,
    pub dave_logging: bool,
    pub gateway_connect_timeout_ms: i64,
    pub verify_wss_hostname: bool,
}
pub struct Timeouts {
    pub connect_ms: i32,
    pub connection_request_ms: i32,
    pub socket_ms: i32,
}
pub struct Proxy {
    pub host: String,
    pub port: i32,
    pub user: String,
    pub password: String,
}
pub use sources::RateLimit;
pub struct Plugin {
    pub dependency: Option<String>,
    pub repository: Option<String>,
    pub snapshot: bool,
    pub url: Option<String>,
    pub sha256: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogFormat {
    Text,
    Ecs,
    Logstash,
}

#[derive(Clone)]
pub struct Logging {
    pub console_format: LogFormat,
    pub file_format: LogFormat,
    pub request_enabled: bool,
    pub include_client_info: bool,
    pub include_headers: bool,
    pub include_query_string: bool,
    pub include_payload: bool,
    pub max_payload_length: i32,
    pub before_request: bool,
    pub level: Properties,
    pub path: String,
    pub name: String,
    pub file_name_pattern: String,
    pub clean_history: bool,
    pub total_size_cap: String,
    pub max_file_size: String,
    pub max_history: i32,
}

fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '-' | '_'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}
// Spring tries the compact name first, then splits at each capital letter, even in WSS.
fn separated(key: &str) -> String {
    let mut name = String::new();
    for c in key.chars() {
        if c.is_ascii_uppercase() {
            name.push('.');
        }
        name.push(if c == '-' {
            '.'
        } else {
            c.to_ascii_lowercase()
        });
    }
    name
}

fn flatten(out: &mut Properties, key: &str, v: Value, depth: usize) -> Result<()> {
    if out.len() >= input::MAX_PROPERTIES || key.len() > 4096 {
        return Err("Too many properties or key too long".into());
    }
    if depth > 64 {
        return Err("YAML too deep".into());
    }
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                let name = if key.is_empty() {
                    k
                } else {
                    format!("{key}.{k}")
                };
                flatten(out, &name, val, depth + 1)?
            }
        }
        Value::Array(values) => {
            // YT-027 distinguishes an empty list from a missing configuration.
            if values.is_empty() && compact(key) == "lavalink.server.ratelimit.ipblocks" {
                out.insert(key.into(), String::new());
            }
            for (i, val) in values.into_iter().enumerate() {
                flatten(out, &format!("{key}.{i}"), val, depth + 1)?
            }
        }
        Value::Null => (),
        Value::String(s) => {
            out.insert(key.into(), s);
        }
        scalar => {
            out.insert(key.into(), scalar.to_string());
        }
    }
    Ok(())
}

fn flag(s: &str) -> Result<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err("Invalid boolean".into()),
    }
}
struct Settings {
    file: Properties,
    environment: Properties,
    values: Properties,
    args: Properties,
    plugins: Value,
}
impl Settings {
    fn raw(file: Properties, env: &Properties, args: Properties) -> Self {
        let environment: Properties = env
            .iter()
            .filter(|(k, _)| {
                [
                    "LAVALINK_",
                    "SERVER_",
                    "LOGGING_",
                    "METRICS_",
                    "SENTRY_",
                    "SPRING_",
                    "PLUGINS_",
                    "MANAGEMENT_",
                    "SECURITY_",
                ]
                .iter()
                .any(|p| k.starts_with(p))
            })
            .map(|(k, v)| (k.to_ascii_lowercase().replace('_', "."), v.clone()))
            .collect();
        let values = file.iter().map(|(k, v)| (compact(k), v.clone())).collect();
        Self {
            file,
            environment,
            values,
            args,
            plugins: Value::Null,
        }
    }
    fn get(&self, key: &str) -> Option<&str> {
        let name = compact(key);
        self.args
            .get(key)
            .or_else(|| {
                self.args
                    .iter()
                    .find(|(k, _)| compact(k) == name)
                    .map(|(_, v)| v)
            })
            .or_else(|| self.environment.get(&name))
            .or_else(|| self.environment.get(&separated(key)))
            .or_else(|| self.values.get(&name))
            .map(String::as_str)
    }
    fn text(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or(default).into()
    }
    fn read<T: FromStr>(&self, key: &str, default: T) -> Result<T> {
        match self.get(key) {
            None => Ok(default),
            Some(s) => s
                .trim()
                .parse()
                .map_err(|_| format!("Invalid type for {key}")),
        }
    }
    fn flag(&self, key: &str, default: bool) -> Result<bool> {
        self.get(key)
            .map_or(Ok(default), flag)
            .map_err(|_| format!("Invalid boolean for {key}"))
    }
    fn list(&self, key: &str) -> Vec<String> {
        let name = compact(key);
        let dotted = separated(key);
        for layer in [&self.args, &self.environment, &self.file] {
            let mut values = BTreeMap::new();
            for (k, v) in layer {
                if compact(k) == name || k == &dotted {
                    return v
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect();
                }
                if let Some((prefix, index)) = k.rsplit_once('.')
                    && (compact(prefix) == name || prefix == dotted)
                    && let Ok(i) = index.parse::<usize>()
                {
                    values.insert(i, v.clone());
                }
            }
            if !values.is_empty() {
                return values.into_values().collect();
            }
        }
        vec![]
    }
    fn table(&self, prefix: &str) -> Properties {
        self.file
            .iter()
            .chain(&self.environment)
            .chain(&self.args)
            .filter_map(|(k, v)| Some((k.strip_prefix(prefix)?.to_owned(), v.clone())))
            .collect()
    }

    fn log_format(&self, target: &str) -> Result<LogFormat> {
        let key = format!("logging.structured.format.{target}");
        match self.get(&key) {
            None => Ok(LogFormat::Text),
            Some("ecs") => Ok(LogFormat::Ecs),
            Some("logstash") => Ok(LogFormat::Logstash),
            _ => Err(format!("invalid {key}, accepted values ecs and logstash")),
        }
    }

    fn proxy(&self, prefix: &str) -> Result<Proxy> {
        Ok(Proxy {
            host: self.text(&format!("{prefix}.proxyHost"), ""),
            port: self.read(&format!("{prefix}.proxyPort"), 3128)?,
            user: self.text(&format!("{prefix}.proxyUser"), ""),
            password: self.text(&format!("{prefix}.proxyPassword"), ""),
        })
    }

    fn source_proxies(&self) -> Result<BTreeMap<String, Proxy>> {
        let mut proxies = BTreeMap::new();
        for key in self
            .values
            .keys()
            .chain(self.environment.keys())
            .chain(self.args.keys())
        {
            let key = compact(key).replace("http.config.", "httpconfig.");
            let Some(name) = key.strip_prefix("lavalink.server.httpconfig.sources.") else {
                continue;
            };
            let (source, field) = name.split_once('.').ok_or("Incomplete source proxy")?;
            if !matches!(
                source,
                "http"
                    | "youtube"
                    | "soundcloud"
                    | "bandcamp"
                    | "twitch"
                    | "vimeo"
                    | "nico"
                    | "niconico"
                    | "radio"
            ) || !matches!(
                field.replace('.', "").as_str(),
                "proxyhost" | "proxyport" | "proxyuser" | "proxypassword"
            ) {
                return Err("Unknown source or proxy property in httpConfig.sources".into());
            }
            if proxies.contains_key(source) {
                continue;
            }
            let prefix = format!("lavalink.server.httpConfig.sources.{source}");
            let proxy = self.proxy(&prefix)?;
            if proxy.host.trim().is_empty() || !(1..=65535).contains(&proxy.port) {
                return Err(format!("{prefix} requires proxyHost and a valid port"));
            }
            proxies.insert(source.to_owned(), proxy);
        }
        if let Some(proxy) = proxies.remove("nico")
            && proxies.insert("niconico".to_owned(), proxy).is_some()
        {
            return Err("Two proxies for niconico".into());
        }
        Ok(proxies)
    }
}

impl Config {
    pub(crate) fn for_plugin_check() -> Result<Self> {
        let mut settings = input::Input::local()?.bind()?;
        // This command opens no port and must work without a configured server.
        settings
            .args
            .insert("lavalink.server.password".into(), "unused".into());
        Self::from_settings(settings)
    }

    pub async fn load() -> Result<Self> {
        Self::with_cloud(input::Input::local()?).await
    }
    async fn with_cloud(mut data: input::Input) -> Result<Self> {
        let warning = cloud::import(&mut data).await?;
        let mut config = Self::from_settings(data.bind()?)?;
        config.warnings.extend(warning);
        Ok(config)
    }
    #[cfg(any(test, fuzzing))]
    pub(crate) fn parse(yml: &str, env: &Properties) -> Result<Self> {
        Self::from_settings(input::Input::fixture(yml, env)?.bind()?)
    }
    fn from_settings(p: Settings) -> Result<Self> {
        let mut warnings = input::check(&p)?;
        let server = |name: &str| format!("lavalink.server.{name}");
        let password = p
            .get("lavalink.server.password")
            .filter(|s| !s.is_empty())
            .ok_or("lavalink.server.password is required")?
            .to_owned();
        let enabled = p.flag(&server("pluginHost.enabled"), true)?;
        let ms = p.read(&server("pluginHost.startupTimeoutMs"), 120000u64)?;
        if !(1..=600_000).contains(&ms) {
            return Err("pluginHost.startupTimeoutMs out of range".into());
        }
        let deadline = std::time::Duration::from_millis(ms);
        let all = p.flag(&server("pluginHost.allPlayers"), false)?;
        let host = if let Some(raw) = p.get(&server("pluginHost.url")).filter(|_| enabled) {
            let url = url::Url::parse(raw)
                .ok()
                .filter(|url| {
                    url.scheme() == "http"
                        && url.has_host()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.path() == "/"
                        && url.query().is_none()
                        && url.fragment().is_none()
                        && url.port_or_known_default() != Some(0)
                })
                .ok_or("invalid lavalink.server.pluginHost.url")?;
            let key = p
                .get(&server("pluginHost.password"))
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 4096
                        && !bool::from(subtle::ConstantTimeEq::ct_eq(
                            s.as_bytes(),
                            password.as_bytes(),
                        ))
                })
                .ok_or("pluginHost.password required and different from the client password")?;
            let mut auth = hyper::header::HeaderValue::from_str(key)
                .map_err(|_| "invalid pluginHost.password")?;
            auth.set_sensitive(true);
            Some(std::sync::Arc::new(crate::host::Options {
                url,
                auth,
                deadline,
                all,
                #[cfg(all(feature = "java", target_os = "linux"))]
                local: None,
            }))
        } else {
            None
        };
        let mut sources = vec![];
        for s in [
            "youtube",
            "soundcloud",
            "bandcamp",
            "twitch",
            "vimeo",
            "nico",
            "radio",
            "local",
            "http",
        ] {
            if p.flag(
                &server(&format!("sources.{s}")),
                !matches!(s, "nico" | "local" | "radio"),
            )? {
                sources.push(if s == "nico" { "niconico" } else { s });
            }
        }
        let mut filters = BTreeMap::new();
        for (name, value) in p.table("lavalink.server.filters.") {
            let mut parts = name.split('.');
            let mut filter = parts.next().unwrap_or_default().to_owned();
            for word in parts {
                let mut chars = word.chars();
                if let Some(c) = chars.next() {
                    filter.push(c.to_ascii_uppercase());
                    filter.push_str(chars.as_str());
                }
            }
            filters.insert(filter, flag(&value)?);
        }
        let mut plugins = vec![];
        for i in 0..=p.file.len() + p.environment.len() + p.args.len() {
            let base = format!("lavalink.plugins.{i}");
            let dependency = p.get(&format!("{base}.dependency")).map(String::from);
            let repository = p.get(&format!("{base}.repository")).map(String::from);
            let snapshot = p.flag(&format!("{base}.snapshot"), false)?;
            let url = p.get(&format!("{base}.url")).map(String::from);
            let sha256 = p.get(&format!("{base}.sha256")).map(String::from);
            if dependency.is_none()
                && repository.is_none()
                && !snapshot
                && url.is_none()
                && sha256.is_none()
            {
                break;
            }
            plugins.push(Plugin {
                dependency,
                repository,
                snapshot,
                url,
                sha256,
            });
        }
        let rate_limit = RateLimit {
            ip_blocks: p.list(&server("ratelimit.ipBlocks")),
            excluded_ips: p.list(&server("ratelimit.excludedIps")),
            strategy: p.text(&server("ratelimit.strategy"), "RotateOnBan"),
            retry_limit: p.read(&server("ratelimit.retryLimit"), -1)?,
            search_triggers_fail: p.flag(&server("ratelimit.searchTriggersFail"), true)?,
        };
        let source_proxies = p.source_proxies()?;
        if !rate_limit.ip_blocks.is_empty() {
            if !source_proxies.is_empty() {
                return Err("httpConfig.sources incompatible with ratelimit.ipBlocks".into());
            }
            for block in &rate_limit.ip_blocks {
                let valid = block.split_once('/').is_some_and(|(ip, bits)| {
                    match (ip.parse::<IpAddr>(), bits.parse::<u8>()) {
                        (Ok(ip), Ok(n)) => n <= if ip.is_ipv4() { 32 } else { 128 },
                        _ => false,
                    }
                });
                if !valid {
                    return Err("Invalid IP Block".into());
                }
            }
            if !matches!(
                rate_limit.strategy.trim().to_ascii_lowercase().as_str(),
                "rotateonban" | "loadbalance" | "nanoswitch" | "rotatingnanoswitch"
            ) {
                return Err("Unknown strategy!".into());
            }
        }

        let transition = if p.get(&server("transition.duration")).is_some()
            || p.get(&server("transition.curve")).is_some()
        {
            let duration = p.read(&server("transition.duration"), 0u64)?;
            let curve = p.get(&server("transition.curve")).unwrap_or("equalPower");
            Some(player::Transition::new(duration, curve)?).filter(|t| t.duration > 0)
        } else {
            None
        };
        let mut frame_buffer_duration_ms = p.read(&server("frameBufferDurationMs"), 5000)?;
        if frame_buffer_duration_ms < 200 {
            warnings.push(format!(
                "Buffer size of {frame_buffer_duration_ms}ms is illegal. Defaulting to 5000ms"
            ));
            frame_buffer_duration_ms = 5000
        }
        let opus_bitrate = p
            .get(&server("opusBitrate"))
            .map(|v| {
                v.trim()
                    .parse::<i32>()
                    .ok()
                    .filter(|n| (16000..=256000).contains(n))
                    .ok_or("lavalink.server.opusBitrate expected between 16000 and 256000 bit/s")
            })
            .transpose()?;
        let mut opus_encoding_quality = p.read(&server("opusEncodingQuality"), 10)?;
        if !(0..=10).contains(&opus_encoding_quality) {
            warnings.push("invalid opusEncodingQuality, falling back to 10".to_owned());
            opus_encoding_quality = 10
        }
        let mut track_stuck_threshold_ms = p.read(&server("trackStuckThresholdMs"), 10000i64)?;
        if track_stuck_threshold_ms < 100 {
            warnings.push(format!("Track Stuck Threshold of {track_stuck_threshold_ms}ms is too small. Defaulting to 10000ms"));
            track_stuck_threshold_ms = 10000
        }
        let mut buffer_duration_ms = p.read(&server("bufferDurationMs"), 400)?;
        if (1..40).contains(&buffer_duration_ms) {
            warnings.push("bufferDurationMs too short, falling back to 400".to_owned());
            buffer_duration_ms = 400
        }
        let resampling_quality =
            match compact(&p.text(&server("resamplingQuality"), "LOW")).as_str() {
                "low" => Quality::Low,
                "medium" => Quality::Medium,
                "high" => Quality::High,
                _ => return Err("invalid resamplingQuality".into()),
            };
        let cipher_preference_policy =
            match compact(&p.text(&server("koe.cipherPreferencePolicy"), "heuristic")).as_str() {
                "heuristic" => CipherPolicy::Heuristic,
                "serverorder" => CipherPolicy::ServerOrder,
                "preferring" => CipherPolicy::Preferring,
                "benchmark" => CipherPolicy::Benchmark,
                _ => return Err("invalid cipherPreferencePolicy".into()),
            };
        let gateway_connect_timeout_ms =
            p.read(&server("koe.gatewayConnectTimeoutMs"), 10000i64)?;
        if gateway_connect_timeout_ms < 0 {
            return Err("gatewayConnectTimeout cannot be negative".into());
        }
        Ok(Self {
            warnings,
            fallback: enabled && p.flag(&server("pluginHost.fallback"), false)?,
            #[cfg(all(feature = "java", target_os = "linux"))]
            java: if enabled && host.is_none() {
                let heap = p.read(&server("pluginHost.heapMiB"), 192u16)?;
                if !(96..=4096).contains(&heap) {
                    return Err("pluginHost.heapMiB out of bounds (96 to 4096)".into());
                }
                Some(crate::java::Settings {
                    heap,
                    logs: p.flag(&server("pluginHost.logs"), false)?,
                    deadline,
                    all,
                })
            } else {
                None
            },
            #[cfg(all(feature = "java", target_os = "linux"))]
            scanned: None,
            host,
            port: p.read("server.port", 8080)?,
            address: p.text("server.address", "0.0.0.0"),
            http2: p.flag("server.http2.enabled", false)?,
            password,
            sources,
            local_root: p.text(&server("localRoot"), "/"),
            allowed_hosts: p.list(&server("allowedHosts")),
            filters,
            player_update_interval: p.read(&server("playerUpdateInterval"), 5)?,
            frame_buffer_duration_ms,
            opus_encoding_quality,
            opus_bitrate,
            resampling_quality,
            track_stuck_threshold_ms,
            buffer_duration_ms,
            transition,
            use_seek_ghosting: p.flag(&server("useSeekGhosting"), true)?,
            shared_streams: p.flag(&server("sharedStreams"), false)?,
            non_allocating_frame_buffer: p.flag(&server("nonAllocatingFrameBuffer"), false)?,
            koe: Koe {
                cipher_preference_policy,
                gateway_connect_timeout_ms,
                ciphers: p.list(&server("koe.ciphers")),
                dave_logging: p.flag(&server("koe.daveLogging"), true)?,
                verify_wss_hostname: p.flag(&server("koe.verifyWSSHostname"), true)?,
            },
            youtube_search_enabled: p.flag(&server("youtubeSearchEnabled"), true)?,
            youtube: p.youtube()?,
            soundcloud_search_enabled: p.flag(&server("soundcloudSearchEnabled"), true)?,
            soundcloud_filter_out_preview_tracks: p
                .flag(&server("soundcloudFilterOutPreviewTracks"), false)?,
            youtube_playlist_load_limit: p.read(&server("youtubePlaylistLoadLimit"), 6)?,
            youtube_email: p.text(&server("youtubeConfig.email"), ""),
            youtube_password: p.text(&server("youtubeConfig.password"), ""),
            timeouts: Timeouts {
                connect_ms: p.read(&server("timeouts.connectTimeoutMs"), 3000)?,
                connection_request_ms: p
                    .read(&server("timeouts.connectionRequestTimeoutMs"), 3000)?,
                socket_ms: p.read(&server("timeouts.socketTimeoutMs"), 3000)?,
            },
            proxy: p.proxy("lavalink.server.httpConfig")?,
            source_proxies,
            has_rate_limit: p
                .values
                .keys()
                .chain(p.environment.keys())
                .chain(p.args.keys())
                .any(|k| k.starts_with("lavalink.server.ratelimit."))
                || !rate_limit.ip_blocks.is_empty(),
            rate_limit,
            gc_warnings: p.flag(&server("gcWarnings"), true)?,
            plugins,
            plugins_dir: p.text("lavalink.pluginsDir", "./plugins"),
            default_plugin_repository: p.text(
                "lavalink.defaultPluginRepository",
                "https://maven.lavalink.dev/releases",
            ),
            default_plugin_snapshot_repository: p.text(
                "lavalink.defaultPluginSnapshotRepository",
                "https://maven.lavalink.dev/snapshots",
            ),
            cloud_config_enabled: p.flag("spring.cloud.config.enabled", false)?,
            cloud_config_uri: p.text("spring.cloud.config.uri", "http://localhost:8888"),
            cloud_password: p.text("spring.cloud.config.password", ""),
            prometheus_enabled: p.flag("metrics.prometheus.enabled", false)?,
            prometheus_endpoint: p.text("metrics.prometheus.endpoint", ""),
            logging: Logging {
                console_format: p.log_format("console")?,
                file_format: p.log_format("file")?,
                request_enabled: p.flag("logging.request.enabled", true)?,
                include_client_info: p.flag("logging.request.includeClientInfo", false)?,
                include_headers: p.flag("logging.request.includeHeaders", false)?,
                include_query_string: p.flag("logging.request.includeQueryString", true)?,
                include_payload: p.flag("logging.request.includePayload", true)?,
                max_payload_length: p.read("logging.request.maxPayloadLength", 10000)?,
                before_request: p.flag("logging.request.beforeRequest", false)?,
                level: p.table("logging.level."),
                path: p.text("logging.file.path", ""),
                name: p.text("logging.file.name", ""),
                file_name_pattern: p.text("logging.logback.rollingpolicy.file-name-pattern", ""),
                clean_history: p.flag(
                    "logging.logback.rollingpolicy.clean-history-on-start",
                    false,
                )?,
                total_size_cap: p.text("logging.logback.rollingpolicy.total-size-cap", "0"),
                max_file_size: p.text("logging.logback.rollingpolicy.max-file-size", "10MB"),
                max_history: p.read("logging.logback.rollingpolicy.max-history", 7)?,
            },
            sentry_dsn: p.text("sentry.dsn", ""),
            sentry_environment: p.text("sentry.environment", ""),
            sentry_tags: p.table("sentry.tags."),
            plugin_config: p.plugins,
        })
    }
    pub fn enabled(&self, name: &str) -> bool {
        self.filters.get(name).copied().unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn defaults() -> Properties {
        Properties::from([("LAVALINK_SERVER_PASSWORD".into(), "fixture".into())])
    }
    #[test]
    fn plugin_host() {
        let read = |extra: &str| {
            Config::parse(
                &format!("lavalink.server.password: client\n{extra}"),
                &Properties::new(),
            )
        };
        assert!(read("").unwrap().host.is_none());
        for uri in [
            "http://user:pass@fixture",
            "http://fixture/path",
            "http://fixture?q",
            "file:///tmp/test",
            "http://fixture:0",
        ] {
            assert!(read(&format!("lavalink.server.pluginHost.url: {uri}\nlavalink.server.pluginHost.password: java")).is_err());
        }
        assert!(read("lavalink.server.pluginHost.url: http://java\nlavalink.server.pluginHost.password: client").is_err());
        let env = Properties::from([
            (
                "LAVALINK_SERVER_PLUGINHOST_URL".into(),
                "http://java:2333".into(),
            ),
            (
                "LAVALINK_SERVER_PLUGINHOST_PASSWORD".into(),
                "server-only".into(),
            ),
        ]);
        let cfg = Config::parse("lavalink.server.password: client", &env).unwrap();
        let host = cfg.host.as_ref().unwrap();
        assert!(!host.all && host.auth.is_sensitive() && host.deadline.as_secs() == 120);
    }

    #[test]
    fn operations_bitrate() {
        assert_eq!(Config::parse("", &defaults()).unwrap().opus_bitrate, None);
        for rate in [16_000, 256_000] {
            let yml = format!("lavalink.server.opusBitrate: {rate}");
            assert_eq!(
                Config::parse(&yml, &defaults()).unwrap().opus_bitrate,
                Some(rate)
            );
        }
        for value in ["15999", "256001", "0", "16.5"] {
            let yml = format!("lavalink.server.opusBitrate: {value}");
            assert!(Config::parse(&yml, &defaults()).is_err(), "{value}");
        }
    }

    #[test]
    fn operations_logs() {
        for target in ["console", "file"] {
            let yml = format!("logging.structured.format.{target}: unknown");
            let err = Config::parse(&yml, &defaults()).err().unwrap();
            assert!(err.contains(target) && err.contains("ecs") && err.contains("logstash"));
        }
    }

    #[test]
    fn operations_proxy() {
        let proxy = "lavalink.server.httpConfig.sources.soundcloud.proxyHost: 127.0.0.1";
        assert!(
            Config::parse(
                &format!("{proxy}\nlavalink.server.ratelimit.ipBlocks: [192.0.2.0/24]"),
                &defaults()
            )
            .is_err()
        );
        for invalid in [
            "http.proxyPort: 3128",
            "twitch.proxyHost: ''",
            "typo.proxyHost: invalid",
        ] {
            assert!(
                Config::parse(
                    &format!("lavalink.server.httpConfig.sources.{invalid}"),
                    &defaults()
                )
                .is_err()
            );
        }
    }
    #[test]
    fn operator_media_access() {
        let c = Config::parse("", &defaults()).unwrap();
        assert_eq!(c.local_root, "/");
        assert!(c.allowed_hosts.is_empty());
        let c = Config::parse(
            "lavalink.server: {localRoot: /mnt/media, allowedHosts: [site.test, '::1']}",
            &defaults(),
        )
        .unwrap();
        assert_eq!(c.local_root, "/mnt/media");
        assert_eq!(c.allowed_hosts, ["site.test", "::1"]);
        let mut env = defaults();
        env.insert(
            "LAVALINK_SERVER_ALLOWEDHOSTS".into(),
            "site.test,10.10.0.5".into(),
        );
        let c = Config::parse("", &env).unwrap();
        assert_eq!(c.allowed_hosts, ["site.test", "10.10.0.5"]);
    }

    #[test]
    fn defaults_and_invalid_input() {
        assert!(Config::parse("", &Properties::new()).is_err());
        let c = Config::parse("", &defaults()).unwrap();
        assert_eq!(
            (
                c.port,
                c.player_update_interval,
                c.buffer_duration_ms,
                c.frame_buffer_duration_ms,
                c.opus_encoding_quality,
                c.track_stuck_threshold_ms
            ),
            (8080, 5, 400, 5000, 10, 10000)
        );
        assert_eq!(
            c.sources,
            [
                "youtube",
                "soundcloud",
                "bandcamp",
                "twitch",
                "vimeo",
                "http"
            ]
        );
        assert_eq!(c.resampling_quality, Quality::Low);
        assert_eq!(c.koe.cipher_preference_policy, CipherPolicy::Heuristic);
        assert!(
            c.koe.dave_logging && c.koe.verify_wss_hostname && c.use_seek_ghosting && c.gc_warnings
        );
        assert!(!c.non_allocating_frame_buffer && !c.prometheus_enabled && !c.cloud_config_enabled);
        assert_eq!(
            (
                c.timeouts.connect_ms,
                c.timeouts.connection_request_ms,
                c.timeouts.socket_ms,
                c.proxy.port,
                c.youtube_playlist_load_limit
            ),
            (3000, 3000, 3000, 3128, 6)
        );
        for v in [
            "ratelimit: {ipBlocks: [abc]}",
            "ratelimit: {ipBlocks: [10.0.0.0/8], strategy: abc}",
            "koe: {gatewayConnectTimeoutMs: -1}",
            "playerUpdateInterval: nope",
            "resamplingQuality: none",
        ] {
            assert!(Config::parse(&format!("lavalink:\n  server:\n    {v}"), &defaults()).is_err());
        }
    }
    // Values recorded with the Spring Binder and the configuration classes of the 4.3.0 JAR.
    #[test]
    fn spring_binding() {
        let vars: Properties = include_str!("../../bench/config/binding.env")
            .lines()
            .map(|line| {
                let (k, v) = line.split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect();
        let c = Config::parse(include_str!("../../bench/config/binding.yml"), &vars).unwrap();
        assert!(
            c.password == "fixture"
                && c.proxy.password == "fixture"
                && c.youtube_password == "fixture"
        );
        assert_eq!(
            (c.port, c.address.as_str(), c.http2),
            (2345, "127.0.0.1", true)
        );
        assert_eq!(c.sources, ["niconico"]);
        assert!(!c.enabled("channelMix") && !c.enabled("karaoke") && !c.enabled("lowPass"));
        assert_eq!(
            (
                c.buffer_duration_ms,
                c.frame_buffer_duration_ms,
                c.opus_encoding_quality,
                c.track_stuck_threshold_ms,
                c.player_update_interval
            ),
            (101, 1200, 4, 500, 8)
        );
        assert_eq!(c.resampling_quality, Quality::Medium);
        assert!(!c.use_seek_ghosting && !c.gc_warnings && c.non_allocating_frame_buffer);
        assert!(
            !c.youtube_search_enabled
                && !c.soundcloud_search_enabled
                && c.soundcloud_filter_out_preview_tracks
        );
        assert_eq!(
            (c.youtube_playlist_load_limit, c.youtube_email.as_str()),
            (2, "fake")
        );
        assert_eq!(
            (
                c.timeouts.connect_ms,
                c.timeouts.connection_request_ms,
                c.timeouts.socket_ms
            ),
            (50, 60, 70)
        );
        assert_eq!(
            (c.proxy.host.as_str(), c.proxy.port, c.proxy.user.as_str()),
            ("example.invalid", 3129, "test")
        );
        assert_eq!(c.rate_limit.ip_blocks, ["192.0.2.0/24"]);
        assert_eq!(c.rate_limit.excluded_ips, ["192.0.2.1"]);
        assert_eq!(
            (
                c.rate_limit.strategy.as_str(),
                c.rate_limit.retry_limit,
                c.rate_limit.search_triggers_fail
            ),
            ("LoadBalance", 3, false)
        );
        assert_eq!(c.koe.cipher_preference_policy, CipherPolicy::ServerOrder);
        assert_eq!(c.koe.ciphers, ["x", "y"]);
        assert_eq!(
            (
                c.koe.dave_logging,
                c.koe.gateway_connect_timeout_ms,
                c.koe.verify_wss_hostname
            ),
            (false, 2500, false)
        );
        assert_eq!(
            (
                c.plugins_dir.as_str(),
                c.default_plugin_repository.as_str(),
                c.default_plugin_snapshot_repository.as_str()
            ),
            ("./custom", "file:///releases", "file:///snapshots")
        );
        let plugin = &c.plugins[0];
        assert_eq!(
            (
                plugin.dependency.as_deref(),
                plugin.repository.as_deref(),
                plugin.snapshot
            ),
            (Some("demo:test:1"), Some("https://example.invalid"), true)
        );
        assert!(c.cloud_config_enabled && c.prometheus_enabled);
        assert_eq!(c.prometheus_endpoint, "/test");
        let l = c.logging;
        assert!(
            !l.request_enabled
                && l.include_client_info
                && l.include_headers
                && !l.include_query_string
                && !l.include_payload
                && l.before_request
        );
        assert_eq!(
            (
                l.max_payload_length,
                l.path.as_str(),
                l.max_file_size.as_str(),
                l.max_history
            ),
            (9000, "./custom", "15MB", 7)
        );
        assert_eq!(l.level["foo.bar"], "DEBUG");
        assert!(c.sentry_dsn == "disabled");
        assert_eq!(
            (
                c.sentry_environment.as_str(),
                c.sentry_tags["some.key"].as_str(),
                c.sentry_tags["project"].as_str()
            ),
            ("staging", "env", "test")
        );
    }
    #[test]
    fn spring_environment_spellings() {
        for (suffix, verify) in [
            ("VERIFYWSSHOSTNAME", false),
            ("VERIFY_WSS_HOSTNAME", true),
            ("VERIFY_W_S_S_HOSTNAME", false),
        ] {
            let mut env = defaults();
            env.insert(format!("LAVALINK_SERVER_KOE_{suffix}"), "false".into());
            env.insert("LAVALINK_SERVER_BUFFERDURATIONMS".into(), "235".into());
            env.insert("LAVALINK_SERVER_BUFFER_DURATION_MS".into(), "301".into());
            env.insert("LAVALINK_SERVER_HTTP_CONFIG_PROXYHOST".into(), "foo".into());
            env.insert(
                "LAVALINK_SERVER_HTTPCONFIG_PROXY_PORT".into(),
                "9182".into(),
            );
            env.insert(
                "LAVALINK_SERVER_RATELIMIT_IP_BLOCKS_0".into(),
                "192.0.2.0/24".into(),
            );
            let c = Config::parse("", &env).unwrap();
            assert_eq!(c.koe.verify_wss_hostname, verify);
            assert_eq!(c.buffer_duration_ms, 235);
            assert_eq!(c.rate_limit.ip_blocks, ["192.0.2.0/24"]);
            assert!(c.proxy.host.is_empty());
            assert_eq!(c.proxy.port, 3128);
        }
    }

    #[test]
    fn relaxed_names_and_lists() {
        for name in ["gcWarnings", "gc-warnings", "gc_warnings"] {
            for key in ["BUFFERDURATIONMS", "BUFFER_DURATION_MS"] {
                let mut env = defaults();
                env.insert(format!("LAVALINK_SERVER_{key}"), "100".into());
                env.insert("LAVALINK_SERVER_KOE_CIPHERS_0".into(), "x".into());
                env.insert("LAVALINK_SERVER_KOE_CIPHERS_1".into(), "y".into());
                env.insert("LAVALINK_SERVER_FILTERS_CHANNEL_MIX".into(), "false".into());
                env.insert("SENTRY_TAGS_SOME_KEY".into(), "ok".into());
                let c=Config::parse(&format!("lavalink:\n  server:\n    {name}: false\n    buffer-duration-ms: 200\n    koe:\n      ciphers: [a, b]"),&env).unwrap();
                assert!(!c.gc_warnings && !c.enabled("channelMix"));
                assert_eq!(c.buffer_duration_ms, 100);
                assert_eq!(c.koe.ciphers, ["x", "y"]);
                assert_eq!(c.sentry_tags["some.key"], "ok");
            }
        }
        let mut env = defaults();
        env.insert("BENCH_PASSWORD".into(), "test".into());
        env.insert("LAVALINK_SERVER_KOE_CIPHERS".into(), "a,b".into());
        let c = Config::parse(include_str!("../../bench/config/filters.yml"), &env).unwrap();
        assert_eq!(c.port, 2333);
        assert_eq!(c.koe.ciphers, ["a", "b"]);
        assert!(!c.enabled("karaoke"));
    }
}
