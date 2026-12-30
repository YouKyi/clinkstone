//! One-off check without listening, without logs and without media persistence.
use crate::{App, Config, healthcheck};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use sources::{CHECK, Item, LoadResult, Playback, PlaybackStats, Reference, Source, Sources};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::spawn_blocking,
    time::{Instant, timeout, timeout_at},
};
use track::{Reason, TrackError};

struct Site {
    name: String,
    query: &'static str,
    tracks: Vec<String>,
}

impl Site {
    fn parse(arg: &str, full: bool) -> Option<Self> {
        let (site, ids) = arg.split_once('=').unwrap_or((arg, ""));
        let (query, prefix, defaults) = match site {
            "youtube" => (
                "ytsearch:time machine audiobook",
                "https://www.youtube.com/watch?v=",
                "LlRS-4Ad10Q,Cyu6on6oLQU",
            ),
            "soundcloud" => (
                "scsearch[0,1]:delta iv launch",
                "https://soundcloud.com/",
                "nasa/delta-iv-launch,nasa/apollo-11-we-have-a-lift-off",
            ),
            "radio" => {
                let name = ids.trim();
                if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                    return None;
                }
                return Some(Self {
                    name: site.into(),
                    query: "",
                    tracks: vec![format!("radiosearch:{name}")],
                });
            }
            _ if sources::native::Manifest::valid_source(site) && !ids.is_empty() => {
                let tracks = if full {
                    ids.split(',').map(String::from).collect()
                } else {
                    vec![ids.into()]
                };
                if tracks.iter().any(String::is_empty) {
                    return None;
                }
                return Some(Self {
                    name: site.to_owned(),
                    query: "",
                    tracks,
                });
            }
            _ => return None,
        };
        let ids = if ids.is_empty() { defaults } else { ids };
        if !ids.split(',').all(|id| {
            let valid = |s: &str| {
                !s.is_empty()
                    && s.len() <= 256
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            };
            if site == "youtube" {
                id.len() == 11 && valid(id)
            } else {
                id.split_once('/')
                    .is_some_and(|(user, title)| valid(user) && valid(title))
            }
        }) {
            return None;
        }
        let tracks: Vec<_> = ids.split(',').map(|id| format!("{prefix}{id}")).collect();
        if !full && (tracks.len() != 2 || tracks[0] == tracks[1]) {
            return None;
        }
        Some(Self {
            name: site.into(),
            query,
            tracks,
        })
    }

    async fn load(&self, sources: &Sources, id: &str) -> Result<sources::Track, Reason> {
        if self.query.is_empty() {
            let source = sources
                .active()
                .find(|m| m.name() == self.name)
                .ok_or(Reason::Missing)?;
            return first(source, id).await;
        }
        match sources.load(id).await.map_err(failure)? {
            LoadResult::Track(t) if t.source_name == self.name => Ok(t),
            _ => Err(Reason::Missing),
        }
    }
}

fn code(stage: &str, reason: Option<Reason>) -> i32 {
    match reason {
        None => 0,
        Some(Reason::Denied) if matches!(stage, "open" | "play") => 1,
        Some(Reason::Changed | Reason::Unavailable) => 1,
        Some(_) => 2,
    }
}

fn failure(error: TrackError) -> Reason {
    error.reason.unwrap_or(Reason::Unavailable)
}

pub fn plugin(runtime: tokio::runtime::Runtime) -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    if !(2..=3).contains(&args.len()) || args[0] != "check" {
        eprintln!("Usage: clinkstone plugin check file.wasm [identifier]");
        return 2;
    }
    let path = crate::config::Module::File(args[1].clone().into());
    let id = args.get(2).map(|s| s.to_string_lossy());
    let result = runtime.block_on(timeout_plugin(path, id.as_deref()));
    runtime.shutdown_background();
    match result {
        Ok(status) => status,
        Err(message) => {
            eprintln!("{message}");
            2
        }
    }
}

// A check URL must never fall back to HTTP or another source.
async fn first(module: &dyn Source, id: &str) -> Result<sources::Track, Reason> {
    let request = Reference::new(id);
    if !module.accepts(&request) {
        return Err(Reason::Missing);
    }
    match module.load(&request).await.map_err(failure)? {
        Some(Item::Result(LoadResult::Track(t))) => Ok(t),
        Some(Item::Result(LoadResult::Search(v) | LoadResult::Playlist { tracks: v, .. })) => {
            v.into_iter().next().ok_or(Reason::Missing)
        }
        _ => Err(Reason::Missing),
    }
}

async fn timeout_plugin(file: crate::config::Module, id: Option<&str>) -> Result<i32, String> {
    let cfg = Config::for_plugin_check()?;
    let module = file.load(&cfg).await?;
    let m = module.manifest();
    let mut stage = "describe";
    let result = timeout(Duration::from_secs(55), async {
        let Some(id) = id else { return Ok(()) };
        stage = "load";
        let track = first(&module, id).await?;
        stage = "open";
        let audio = crate::audio::Audio::new(&cfg, None, &[], std::slice::from_ref(&module), None)
            .await
            .map_err(|_| Reason::Unavailable)?;
        let encoded = track.encode().map_err(|_| Reason::Changed)?;
        let track = audio
            .sources
            .decode(&encoded)
            .map_err(|_| Reason::Changed)?;
        let (on, _guard) = Playback::new(tokio::runtime::Handle::current());
        spawn_blocking(move || audio.sources.open(&track, &on))
            .await
            .map_err(|_| Reason::Unavailable)?
            .map_err(failure)?;
        Ok(())
    })
    .await
    .unwrap_or(Err(Reason::Network));
    let reason = result.err();
    let status = code(stage, reason);
    println!(
        "{}",
        json!({"name":m.plugin_name,"version":m.version,"source":m.source,
        "domains":m.domains,"prefixes":m.prefixes,"stage":stage,"code":status,
        "reason":reason.map(Reason::name)})
    );
    Ok(status)
}

async fn sample(
    sources: &Arc<Sources>,
    quality: player::Quality,
    site: &Site,
    mut step: impl FnMut(&'static str),
) -> Result<(), Reason> {
    if !site.query.is_empty() {
        step("search");
        if !matches!(
            sources.load(site.query).await.map_err(failure)?,
            LoadResult::Search(items) if items.first().is_some_and(|t| t.source_name == site.name)
        ) {
            return Err(Reason::Missing);
        }
    }
    for (index, id) in site.tracks.iter().enumerate() {
        let result = async {
            step("load");
            let track = site.load(sources, id).await?;
            step("open");
            let (on, _guard) = Playback::new(tokio::runtime::Handle::current());
            let registry = sources.clone();
            let mut reader = spawn_blocking(move || registry.open(&track, &on))
                .await
                .map_err(|_| Reason::Unavailable)?
                .map_err(failure)?;
            step("play");
            let complete =
                spawn_blocking(move || player::decode_sample(reader.as_mut(), quality, None))
                    .await
                    .map_err(|_| Reason::Unavailable)?
                    .map_err(failure)?;
            complete.then_some(()).ok_or(Reason::Unavailable)
        }
        .await;
        if index + 1 == site.tracks.len()
            || !matches!(result, Err(Reason::Missing | Reason::Denied))
        {
            return result;
        }
    }
    Err(Reason::Missing)
}

async fn probe(app: &App, site: &Site, deadline: Instant) -> (Value, i32) {
    let audio = &app.audio;
    if !audio.sources.active().any(|s| s.name() == site.name) {
        return invalid(&site.name);
    }
    let mut stage = "search";
    let attempts = || {
        audio
            .builtin
            .iter()
            .chain(&audio.youtube)
            .flat_map(sources::youtube::YouTube::attempts)
            .collect::<Vec<_>>()
    };
    let mut before = Vec::new();
    let step = |name| {
        stage = name;
        if name != "play" && site.name == "youtube" {
            before = attempts();
        }
    };
    let reason = timeout_at(
        deadline,
        sample(&audio.sources, audio.player.resampling_quality, site, step),
    )
    .await
    .unwrap_or(Err(Reason::Network))
    .err();
    let profile = if site.name == "youtube" {
        let mut tried = Vec::new();
        for ((name, ok, err), (_, old_ok, old_err)) in attempts().into_iter().zip(before) {
            if ok > old_ok {
                tried = vec![name];
                break;
            }
            if err > old_err {
                tried.push(name)
            }
        }
        (!tried.is_empty()).then(|| tried.join(","))
    } else {
        Some(site.name.clone())
    };
    let status = code(stage, reason);
    (
        json!({"site":site.name, "stage":stage,"profile":profile,"reason":reason.map(Reason::name),"code":status}),
        status,
    )
}

fn invalid(site: &str) -> (Value, i32) {
    (
        json!({"site":site,"stage":"config","profile":null,"reason":null,"code":2}),
        2,
    )
}

fn matches_length(ms: u64, expected: u64) -> bool {
    ms > 0 && ms.abs_diff(expected) <= 2000.max(expected / 100)
}

async fn full_track(app: Option<&App>, site: &Site, id: &str) -> (Value, i32) {
    let Some(app) = app.filter(|a| a.audio.sources.active().any(|s| s.name() == site.name)) else {
        let (mut line, code) = invalid(&site.name);
        line["seconds"] = 0.into();
        line["expected"] = Value::Null;
        line["recoveries"] = 0.into();
        line["interruptions"] = json!([]);
        return (line, code);
    };
    let stats = Arc::new(PlaybackStats::default());
    let mut stage = "load";
    let mut expected = None;
    let play = async {
        let sources = app.audio.sources.clone();
        // The load cache does not keep SoundCloud's preview indication.
        let track = if site.name == "soundcloud" {
            let source = sources
                .active()
                .find(|s| s.name() == "soundcloud")
                .ok_or(Reason::Missing)?;
            first(source, id).await?
        } else {
            site.load(&sources, id).await?
        };
        let length = track.info.length;
        if length > 0 && length != track::UNKNOWN_LENGTH {
            expected = Some(length as u64);
        }
        if track.info.is_stream || !matches!(expected, Some(1..=player::FULL_LIMIT_MS)) {
            return Err(Reason::Denied);
        }
        stage = "open";
        stats.take_profiles();
        let (on, _guard) = Playback::new(tokio::runtime::Handle::current());
        let opening = stats.clone();
        let mut reader =
            spawn_blocking(move || CHECK.sync_scope(opening, || sources.open(&track, &on)))
                .await
                .map_err(|_| Reason::Unavailable)?
                .map_err(failure)?;
        stage = "play";
        let quality = app.audio.player.resampling_quality;
        let playing = stats.clone();
        let eof = spawn_blocking(move || {
            CHECK.sync_scope(playing.clone(), || {
                player::decode_sample(reader.as_mut(), quality, Some(&playing.elapsed))
            })
        })
        .await
        .map_err(|_| Reason::Unavailable)?
        .map_err(failure)?;
        if stats.preview.load(Ordering::Relaxed) {
            return Err(Reason::Missing);
        }
        (eof && matches_length(stats.elapsed.load(Ordering::Relaxed), length as u64))
            .then_some(())
            .ok_or(Reason::Unavailable)
    };
    let reason = timeout(
        Duration::from_millis(player::FULL_LIMIT_MS + 90_000),
        CHECK.scope(stats.clone(), play),
    )
    .await
    .unwrap_or(Err(Reason::Network))
    .err();
    let profile = if site.name == "youtube" {
        let tried = stats.take_profiles();
        (!tried.is_empty()).then(|| tried.join(","))
    } else {
        Some(site.name.clone())
    };
    let status = code(stage, reason);
    let seconds = |ms: u64| ms as f64 / 1000.;
    (
        json!({"site":site.name, "stage":stage,"profile":profile,"reason":reason.map(Reason::name),"code":status,
        "seconds": seconds(stats.elapsed.load(Ordering::Relaxed)), "expected": expected.map(seconds),
        "interruptions":*stats.interruptions.lock().unwrap_or_else(|e| e.into_inner()),
        "recoveries":stats.recoveries.load(Ordering::Relaxed)}),
        status,
    )
}

async fn installation(app: &App) -> i32 {
    let cfg = &app.config;
    let port = timeout(Duration::from_secs(2), async {
        let mut socket =
            match TcpStream::connect((healthcheck::address(&cfg.address), cfg.port)).await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return Some("free"),
                Ok(s) => s,
                _ => return None,
            };
        socket
            .write_all(b"GET /version HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .ok()?;
        let mut response = Vec::new();
        socket.take(8192).read_to_end(&mut response).await.ok()?;
        String::from_utf8_lossy(&response)
            .lines()
            .any(|s| s.eq_ignore_ascii_case("lavalink-api-version: 4"))
            .then_some("server")
    })
    .await
    .ok()
    .flatten();
    let default = bool::from(cfg.password.as_bytes().ct_eq(b"youshallnotpass"));
    let active: Vec<_> = app
        .audio
        .sources
        .active()
        .map(sources::Source::name)
        .collect();
    let status = if port.is_none() || default || active.is_empty() {
        2
    } else {
        0
    };
    println!(
        "{}",
        json!({"config":true,"port":port.unwrap_or("unknown"),"defaultPassword":default,"sources":active,"code":status})
    );
    status
}

pub fn run(runtime: tokio::runtime::Runtime) -> i32 {
    let full = std::env::args_os().skip(2).any(|s| s == "--full");
    let mut sites = Vec::new();
    for arg in std::env::args_os().skip(2) {
        if arg.as_encoded_bytes().starts_with(b"--") {
            continue;
        }
        let Some(site) = arg.to_str().and_then(|s| Site::parse(s, full)) else {
            println!("{}", invalid("unknown").0);
            return 2;
        };
        if !full && sites.iter().any(|s: &Site| s.name == site.name) {
            println!("{}", invalid(&site.name).0);
            return 2;
        }
        sites.push(site);
    }
    let start = Instant::now();
    let cfg = runtime.block_on(async {
        timeout(Duration::from_secs(5), Config::load())
            .await
            .ok()?
            .ok()
    });
    runtime.shutdown_background();
    // As at server startup, only the new threads inherit the confinement.
    let cfg = cfg.and_then(|mut cfg| {
        cfg.youtube.oauth = Default::default();
        cfg.youtube.pot = None;
        cfg.prometheus_enabled = false;
        #[cfg(target_os = "linux")]
        crate::hardening::restrict(&cfg).ok()?;
        Some(cfg)
    });
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 2;
    };
    let result = runtime.block_on(check(start, cfg, &sites, full));
    // An expired blocking wait must not prolong the life of the process.
    runtime.shutdown_background();
    result
}

async fn check(start: Instant, cfg: Option<Config>, sites: &[Site], full: bool) -> i32 {
    let app = timeout_at(start + Duration::from_secs(9), async {
        App::new(cfg?).await.ok()
    })
    .await
    .ok()
    .flatten();
    if sites.is_empty() {
        if let Some(app) = app {
            return installation(&app).await;
        }
        println!("{}", json!({"config":false,"code":2}));
        return 2;
    }
    let mut result = 0;
    if full {
        let app = app.as_ref();
        let tracks = sites
            .iter()
            .flat_map(|site| site.tracks.iter().map(move |id| full_track(app, site, id)));
        // The line order identifies the tracks without printing any address.
        let mut lines = stream::iter(tracks).buffered(8);
        while let Some((line, status)) = lines.next().await {
            println!("{line}");
            if result == 0 || status == 1 {
                result = status;
            }
        }
        return result;
    }
    for (i, site) in sites.iter().enumerate() {
        let deadline = start + Duration::from_secs(8 + 50 * (i as u64 + 1) / sites.len() as u64);
        let (line, status) = match &app {
            Some(app) => probe(app, site, deadline).await,
            None => invalid(&site.name),
        };
        println!("{line}");
        if result == 0 || status == 1 {
            result = status;
        }
    }
    result
}

#[tokio::test]
async fn full_refuses_radio_before_open() {
    struct Station;
    impl Source for Station {
        fn name(&self) -> &str {
            "radio"
        }
        fn load<'a>(
            &'a self,
            request: &'a Reference,
        ) -> futures_util::future::BoxFuture<'a, Result<Option<Item>, TrackError>> {
            assert_eq!(request.identifier, "radiosearch:fixture");
            let track = sources::Track {
                source_name: self.name().into(),
                source_data: vec![],
                position: 0,
                info: track::TrackInfo {
                    identifier: "00000000-0000-0000-0000-000000000001".into(),
                    title: "Test".into(),
                    author: "France".into(),
                    length: 10_000, // Even an announced duration does not make a live stream eligible.
                    is_stream: true,
                    uri: None,
                    artwork_url: None,
                    isrc: None,
                },
            };
            Box::pin(async move { Ok(Some(Item::Result(LoadResult::Search(vec![track])))) })
        }
        fn open(
            &self,
            _: &sources::Track,
            _: &Playback,
        ) -> Result<Box<dyn media::Reader>, TrackError> {
            panic!("unexpected live stream opening")
        }
    }
    let config = Config::parse("lavalink.server.password: test", &Default::default()).unwrap();
    let mut app = App::new(config).await.unwrap();
    let client = sources::http::Client::new(sources::tls_roots().unwrap(), Default::default());
    let mut sources = Sources::new(client, Default::default()).unwrap();
    sources.builtins.push(Box::new(Station));
    app.audio.sources = Arc::new(sources);
    let site = Site::parse("radio=fixture", true).unwrap();
    let (line, status) = full_track(Some(&app), &site, &site.tracks[0]).await;
    assert_eq!(status, 2);
    assert_eq!(line["stage"], "load");
    assert_eq!(line["reason"], "denied");
    assert_eq!(line["seconds"], 0.0);
}

#[test]
fn full_tracks_and_duration() {
    for (arg, count) in [
        ("youtube=LlRS-4Ad10Q", 1),
        ("youtube=LlRS-4Ad10Q,Cyu6on6oLQU,0123456789A", 3),
        ("soundcloud=a/b", 1),
        (
            "audiomack=https://audiomack.com/a/song/b,https://audiomack.com/b/song/c",
            2,
        ),
    ] {
        assert_eq!(Site::parse(arg, true).unwrap().tracks.len(), count);
    }
    for arg in [
        "youtube=x",
        "soundcloud=a/b,",
        "audiomack=,b",
        "http=https://example.com",
    ] {
        assert!(Site::parse(arg, true).is_none());
    }
    assert!(matches_length(8_000, 10_000));
    assert!(!matches_length(7_999, 10_000));
    assert!(matches_length(505_000, 500_000));
    assert!(!matches_length(505_001, 500_000));
    assert!(!matches_length(0, 1000));
}

#[test]
fn closed_inputs_and_statuses() {
    assert!(Site::parse("audiomack=https://audiomack.com/a/song/b", false).is_some());
    assert_eq!(
        Site::parse("radio=fip", false).unwrap().tracks,
        ["radiosearch:fip"]
    );
    assert!(Site::parse("radio= ", false).is_none());
    assert!(Site::parse("http=https://example.com", false).is_none());
    assert!(Site::parse("audiomack=", false).is_none());
    for site in ["youtube", "soundcloud"] {
        assert!(Site::parse(site, false).is_some());
    }
    for id in [
        "youtube=password",
        "youtube=LlRS-4Ad10Q,LlRS-4Ad10Q",
        "youtube=LlRS-4Ad10Q,Cyu6on6oLQU,0123456789A",
        "soundcloud=a/b,../x",
        "http",
    ] {
        assert!(Site::parse(id, false).is_none());
    }
    for stage in ["search", "load", "open", "play"] {
        let denied = if matches!(stage, "open" | "play") {
            1
        } else {
            2
        };
        assert_eq!(code(stage, Some(Reason::http(403))), denied);
        for status in [404, 410, 429, 504] {
            assert_eq!(code(stage, Some(Reason::http(status))), 2);
        }
        assert_eq!(code(stage, Some(Reason::Changed)), 1);
        assert_eq!(code(stage, Some(Reason::http(503))), 1);
        assert_eq!(code(stage, None), 0);
    }
}
