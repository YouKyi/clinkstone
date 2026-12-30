#![cfg_attr(fuzzing, no_main)]
mod api;
mod audio;
mod bench;
mod check;
pub mod config;
#[cfg(test)]
mod fixture;
#[cfg(fuzzing)]
mod fuzz;
mod h2c;
#[cfg(target_os = "linux")]
mod hardening;
mod healthcheck;
mod host;
#[cfg(all(feature = "java", target_os = "linux"))]
mod java;
mod known;
mod logging;
pub mod metrics;
mod pages;
mod player;
mod seats;
mod stats;
mod ws;

use config::Config;
use hyper::{body::Bytes, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, watch},
    time::{sleep, timeout},
};

const MAX_CONNECTIONS: usize = 1024;
const MAX_HEADERS: usize = 64 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

// One client per service. The network exception does not follow a redirect to another host.
fn operator_client(url: &url::Url) -> Result<sources::http::Client, String> {
    let host = url
        .host_str()
        .filter(|_| matches!(url.scheme(), "http" | "https"))
        .ok_or("HTTP or HTTPS address required")?
        .trim_matches(['[', ']']);
    let roots = sources::tls_roots().map_err(|_| "TLS certificates unavailable")?;
    Ok(sources::http::Client::new(
        roots,
        sources::http::Config {
            allowed_hosts: vec![host.to_owned()],
            timeouts: sources::http::Timeouts::millis(3000),
            ..Default::default()
        },
    ))
}

struct App {
    config: Config,
    host: Option<Arc<host::Host>>,
    info: Bytes,
    sessions: ws::Sessions,
    audio: audio::Audio,
    stats: stats::Stats,
    metrics: Option<metrics::Metrics>,
    shutdown: watch::Sender<bool>,
    padded: Vec<u8>,
    paused: Semaphore,
}
impl App {
    async fn new(mut config: Config) -> Result<Self, Box<dyn std::error::Error>> {
        let plugins = config.plugins().await?;
        #[cfg(all(feature = "java", target_os = "linux"))]
        if let Some(local) = config.host.as_ref().and_then(|host| host.local.as_ref()) {
            local.configure(&config, &plugins.modules)?;
        }
        // An Audius track can come back encoded in the request of any client.
        if plugins
            .modules
            .iter()
            .any(|m| m.manifest().source == "audius")
        {
            config.logging.include_query_string = false;
            config.logging.include_payload = false;
        }
        let index = |name: &str| plugins.versions.iter().position(|(n, _)| n == name);
        let youtube = index(sources::youtube::PLUGIN).map(|_| std::mem::take(&mut config.youtube));
        let mut metrics = config.prometheus_enabled.then(metrics::Metrics::new);
        let audio = audio::Audio::new(
            &config,
            youtube,
            &plugins.versions,
            &plugins.modules,
            metrics.as_ref(),
        )
        .await?;
        let mut info = stats::info(&config, &plugins.versions, &audio.sources);
        let host = match &config.host {
            Some(options) => Some(host::Host::start(options.clone(), &mut info).await?),
            None => None,
        };
        let info = info.to_string().into();
        if let Some(metrics) = &mut metrics {
            metrics.youtube = [audio.builtin.clone(), audio.youtube.clone()];
        }
        let mut padded = config.password.as_bytes().to_vec();
        padded.resize(MAX_HEADERS, 0);
        Ok(Self {
            host,
            audio,
            metrics,
            info,
            config,
            sessions: ws::Sessions::default(),
            stats: stats::Stats::new(),
            shutdown: watch::channel(false).0,
            padded,
            paused: Semaphore::new(MAX_CONNECTIONS),
        })
    }
    fn authorized(&self, provided: &[u8]) -> bool {
        // Only the caller's already known length determines the number of bytes examined.
        let Some(expected) = self.padded.get(..provided.len()) else {
            return false;
        };
        bool::from(expected.ct_eq(provided) & self.config.password.len().ct_eq(&provided.len()))
    }
}

#[cfg_attr(fuzzing, allow(dead_code))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    hardening::protect_memory()?;
    clinkstone_js::run_if_child();
    #[cfg(all(feature = "java", target_os = "linux"))]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "--plugin-host")
    {
        return java::exec();
    }
    if std::env::args_os()
        .nth(1)
        .and_then(|arg| arg.into_string().ok())
        .is_some_and(|s| s.eq_ignore_ascii_case("-v") || s.eq_ignore_ascii_case("--version"))
    {
        use std::io::Write;
        let _ = writeln!(
            std::io::stdout(),
            "Clinkstone:     {}\nVersion:        {}\nJVM:            rust {}\nLavaplayer      {}",
            env!("CARGO_PKG_VERSION"),
            stats::VERSION,
            env!("COMPILER"),
            stats::PLAYER_VERSION
        );
        return Ok(());
    }
    // Spring Cloud loading can create its own DNS resolution threads.
    // We destroy this runtime before confining the thread that will create all the server's threads.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    if std::env::args_os().nth(1).is_some_and(|s| s == "bench") {
        return runtime.block_on(bench::run());
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "healthcheck")
    {
        std::process::exit(i32::from(!runtime.block_on(healthcheck::ready())));
    }
    if std::env::args_os().nth(1).is_some_and(|s| s == "check") {
        std::process::exit(check::run(runtime));
    }
    if std::env::args_os().nth(1).is_some_and(|s| s == "plugin") {
        std::process::exit(check::plugin(runtime));
    }
    let config = runtime.block_on(Config::load())?;
    #[cfg(all(feature = "java", target_os = "linux"))]
    let config = runtime.block_on(config.prepare_host())?;
    drop(runtime);
    if bool::from(config.password.as_bytes().ct_eq(b"youshallnotpass")) {
        eprintln!(
            "WARNING: default Lavalink password. Change LAVALINK_SERVER_PASSWORD before any network exposure."
        );
    }
    #[cfg(target_os = "linux")]
    hardening::restrict(&config)?;
    serve(config)
}

#[tokio::main]
async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let logs = logging::install(&config)?;
    let app = Arc::new(App::new(config).await?);
    let listener = timeout(
        HEADER_TIMEOUT,
        TcpListener::bind((app.config.address.as_str(), app.config.port)),
    )
    .await??;
    tracing::info!(target:"lavalink.server.Launcher", "Lavalink is ready to accept connections on port {}", listener.local_addr()?.port());
    let mut seats = seats::Seats::new(MAX_CONNECTIONS);
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = interrupt.recv() => break,
            result = listener.accept() => {
                // Aborted connection or no free descriptor left: transient, the server continues.
                let Ok((socket, remote)) = result else {
                    sleep(ACCEPT_PAUSE).await;
                    continue;
                };
                let _ = socket.set_nodelay(true);
                let Some(seat) = seats.take() else { continue };
                let app = app.clone();
                tokio::spawn(async move {
                    let own = seat.clone();
                    if app.config.http2 {return own.hold(h2c::serve(socket,remote,app,seat)).await;}
                    let service = service_fn(move |req| {
                        api::handle(app.clone(), remote, seat.clone(), req)
                    });
                    let connection = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(HEADER_TIMEOUT)
                        .max_buf_size(MAX_HEADERS)
                        .serve_connection(TokioIo::new(socket), service)
                        .with_upgrades();
                    own.hold(connection).await;
                });
            }
        }
    }
    app.shutdown.send_replace(true);
    let _ = timeout(HEADER_TIMEOUT, app.shutdown.closed()).await;
    logs.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn password_comparison() {
    let app =
        App::new(Config::parse("lavalink.server.password: fixture", &Default::default()).unwrap())
            .await
            .unwrap();
    assert!(app.authorized(b"fixture"));
    for wrong in [
        b"".as_slice(),
        b"fixtur",
        b"fixture\0",
        b"fixturE",
        b"Bearer fixture",
    ] {
        assert!(!app.authorized(wrong))
    }
}

#[tokio::test]
async fn operations_proxy_tunnel() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = format!(
        "lavalink.server.password: fixture\nlavalink.server.allowedHosts: [127.0.0.1]\nlavalink.server.httpConfig.sources.http: {{proxyHost: 127.0.0.1, proxyPort: {}, proxyUser: x, proxyPassword: 'y'}}",
        proxy.local_addr().unwrap().port()
    );
    let app = App::new(Config::parse(&options, &Default::default()).unwrap())
        .await
        .unwrap();
    let target = origin.local_addr().unwrap();
    let url = format!("https://{target}/private");
    let check = async {
        let (mut socket, _) = tokio::select! {
            r = proxy.accept() => r.unwrap(),
            _ = origin.accept() => panic!("direct connection"),
        };
        let mut data = Vec::new();
        while !data.ends_with(b"\r\n\r\n") {
            assert!(data.len() < 1024);
            data.push(socket.read_u8().await.unwrap());
        }
        assert_eq!(
            String::from_utf8(data).unwrap(),
            format!(
                "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: Basic eDp5\r\n\r\n"
            )
        );
        socket
            .write_all(b"HTTP/1.1 407 Refused\r\n\r\n")
            .await
            .unwrap();
    };
    let (result, observed) = tokio::join!(
        app.audio.sources.load(&url),
        timeout(Duration::from_secs(2), check)
    );
    observed.unwrap();
    let err = result.err().unwrap();
    assert!(err.causes.iter().any(|message| message.contains("proxy")));
    assert!(
        timeout(Duration::from_millis(50), origin.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn radio_is_opt_in_and_shareable_without_http() {
    let env = [("LAVALINK_SERVER_PASSWORD".into(), "fixture".into())].into();
    let disabled = App::new(Config::parse("", &env).unwrap()).await.unwrap();
    assert!(disabled.audio.stations.is_none());
    assert!(!disabled.audio.sources.active().any(|s| s.name() == "radio"));
    assert_eq!(
        disabled
            .audio
            .sources
            .load("radiosearch:fip")
            .await
            .unwrap(),
        sources::LoadResult::Empty
    );
    let cfg = Config::parse(
        "lavalink.server: {sharedStreams: true, sources: {http: false, radio: true}}",
        &env,
    )
    .unwrap();
    let enabled = App::new(cfg).await.unwrap();
    assert!(enabled.audio.stations.is_some());
    let sources = &enabled.audio.sources;
    assert!(!sources.active().any(|s| s.name() == "http"));
    let radio = sources.active().find(|s| s.name() == "radio").unwrap();
    assert!(radio.public_stream());
    assert!(!radio.accepts(&sources::Reference::new("https://example.com")));
    assert_eq!(
        sources.load("radio:invalid").await.unwrap(),
        sources::LoadResult::Empty
    );
}

#[tokio::test]
async fn plugin_registration() {
    let parse = |dependency: &str, enabled: &str| {
        Config::parse(
            &format!("lavalink.plugins: [{{dependency: '{dependency}'}}]\nlavalink.server.pluginHost.enabled: false\nlavalink.server.sources: {{twitch: false, local: true}}"),
            &[
                ("LAVALINK_SERVER_PASSWORD".into(), "fixture".into()),
                ("PLUGINS_YOUTUBE_ENABLED".into(), enabled.into()),
            ].into(),
        ).unwrap()
    };
    for enabled in ["true", "false"] {
        let app = App::new(parse(
            "dev.lavalink.youtube:youtube-plugin:fixture",
            enabled,
        ))
        .await
        .unwrap();
        let info: serde_json::Value = serde_json::from_slice(&app.info).unwrap();
        assert_eq!(
            info["plugins"],
            serde_json::json!([{"name":"youtube-plugin","version":"fixture"}])
        );
        let mut names = vec!["youtube", "soundcloud", "bandcamp", "vimeo", "local"];
        if enabled == "true" {
            names.push("youtube");
        }
        names.push("http");
        assert_eq!(info["sourceManagers"], serde_json::json!(names));
    }
    let error = App::new(parse("example:unknown:1", "true"))
        .await
        .err()
        .expect("unknown plugin");
    assert!(error.to_string().contains("unknown"));
}

#[tokio::test]
async fn lavasrc_registration() {
    let env = [
        ("PLUGINS_LAVASRC_SOURCES_DEEZER".into(), "TRUE".into()),
        (
            "PLUGINS_LAVASRC_SPOTIFY_CLIENT_SECRET".into(),
            "from-env".into(),
        ),
        ("PLUGINS_LAVASRC_SOURCES_VK_MUSIC".into(), "yes".into()),
        ("PLUGINS_LAVASRC_VKMUSIC_USERTOKEN".into(), "fixture".into()),
        (
            "PLUGINS_LAVASRC_PROVIDERS_0".into(),
            "scsearch:%QUERY%".into(),
        ),
        ("SP_ID".into(), "fixture".into()),
    ]
    .into();
    let settings = r#"
lavalink.server.password: unit
lavalink.server.sources: {youtube: false, twitch: false, vimeo: false, bandcamp: false}
plugins.lavasrc:
  sources: {spotify: true, deezer: false}
  spotify: {clientId: "${SP_ID}", clientSecret: fallback}
  vkMusic: {artistLoadLimit: 2}
"#;
    let app = App::new(Config::parse(settings, &env).unwrap())
        .await
        .unwrap();
    assert!(app.audio.lavasrc.is_none());
    let settings = format!(
        "{settings}\nlavalink.plugins: [{{dependency: 'com.github.topi314.lavasrc:lavasrc-plugin:fixture'}}]"
    );
    let app = App::new(Config::parse(&settings, &env).unwrap())
        .await
        .unwrap();
    let cfg = &app.config.plugin_config["lavasrc"];
    assert!(
        cfg["spotify"]["clientId"] == "fixture" && cfg["spotify"]["clientSecret"] == "from-env"
    );
    assert!(cfg["vkMusic"]["artistLoadLimit"] == 2);
    assert_eq!(cfg["providers"][0], "scsearch:%QUERY%");
    let info: serde_json::Value = serde_json::from_slice(&app.info).unwrap();
    assert_eq!(
        info["plugins"],
        serde_json::json!([{"name":"lavasrc-plugin","version":"fixture"}])
    );
    assert_eq!(
        info["sourceManagers"],
        serde_json::json!(["soundcloud", "spotify", "deezer", "vkmusic", "http"])
    );
}
