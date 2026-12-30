use crate::{
    config::{CipherPolicy, Config, Quality},
    metrics::Metrics,
};
use serde_json::{Value, json};
use sources::{
    LoadResult, RoutePlanner, Sources, Track, bandcamp, http, lavasrc, niconico, soundcloud,
    twitch, vimeo, youtube,
};
use std::{net::IpAddr, sync::Arc, time::Duration};
use track::{CodecError, Severity, TrackError};

const LOGGER: &str = "lavalink.server.config.AudioPlayerConfiguration";

const YT_LOADER: &str = "dev.lavalink.youtube.plugin.YoutubePluginLoader";

async fn plugin_planner(mut rate: sources::RateLimit) -> Result<Option<Arc<RoutePlanner>>, String> {
    if rate.ip_blocks.is_empty() {
        tracing::info!(target: YT_LOADER, "Ratelimit config present but no IP blocks were specified, route planner will not initialised.");
        return Ok(None);
    }
    // YT-029: the plugin keeps the exclusions that precede the first DNS error.
    for host in std::mem::take(&mut rate.excluded_ips) {
        let address = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.as_str(), 0)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|mut ips| ips.next());
        let Some(address) = address else {
            tracing::warn!(target: YT_LOADER, "Failed to get excluded IP");
            break;
        };
        rate.excluded_ips.push(address.ip().to_string());
    }
    rate.search_triggers_fail = true;
    RoutePlanner::new(rate).await
}

pub struct Audio {
    pub sources: Arc<Sources>,
    pub planner: Option<Arc<RoutePlanner>>,
    pub youtube: Option<youtube::YouTube>,
    pub lavasrc: Option<lavasrc::LavaSrc>,
    pub known: Option<Box<crate::known::Known>>,
    pub builtin: Option<youtube::YouTube>,
    pub voice: voice::Service,
    pub player: player::Config,
    pub pages: crate::pages::Pages,
    pub stations: Option<Arc<player::Stations>>,
}

impl Audio {
    pub async fn new(
        c: &Config,
        plugin: Option<youtube::Options>,
        versions: &[(String, String)],
        modules: &[Arc<sources::native::Plugin>],
        metrics: Option<&Metrics>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if c.sources.contains(&"youtube")
            && (!c.youtube_email.is_empty() || !c.youtube_password.is_empty())
        {
            return Err(
                "youtubeConfig rejected: these credentials would be sent to a third party".into(),
            );
        }
        let roots = sources::tls_roots()?;
        let rotation = if c.has_rate_limit && plugin.as_ref().is_some_and(|o| o.enabled) {
            plugin_planner(c.rate_limit.clone()).await?
        } else {
            None
        };
        let planner = RoutePlanner::new(c.rate_limit.clone()).await?;
        let duration = |n: i32| Duration::from_millis(n.max(0) as u64);
        let timeouts = http::Timeouts {
            connect: duration(c.timeouts.connect_ms),
            connection_request: duration(c.timeouts.connection_request_ms),
            socket: duration(c.timeouts.socket_ms),
        };
        let base = http::Config {
            recovery: metrics.map(Metrics::recovery),
            #[cfg(feature = "bench-soundcloud")]
            allowed_hosts: c.allowed_hosts.clone(),
            timeouts,
            planner: planner.clone(),
            ..Default::default()
        };
        let mut proxies = std::collections::BTreeMap::new();
        for (name, p) in &c.source_proxies {
            if c.sources.contains(&name.as_str()) || name == "youtube" && plugin.is_some() {
                let proxy = http::Proxy::new(&p.host, p.port.try_into()?, &p.user, &p.password)
                    .await
                    .map_err(|_| format!("Proxy of source {name} not found"))?;
                proxies.insert(name.as_str(), proxy.for_source());
            }
        }
        let proxy = if let Some(proxy) = proxies.remove("http") {
            Some(proxy)
        } else if c.sources.contains(&"http") && !c.proxy.host.is_empty() {
            Some(
                http::Proxy::new(
                    &c.proxy.host,
                    c.proxy.port.try_into()?,
                    &c.proxy.user,
                    &c.proxy.password,
                )
                .await?,
            )
        } else {
            None
        };
        let client = http::Client::new(
            roots.clone(),
            http::Config {
                proxy,
                allowed_hosts: c.allowed_hosts.clone(),
                ..base.clone()
            },
        );
        let local_root = c
            .sources
            .contains(&"local")
            .then(|| c.local_root.clone().into());
        if local_root.is_some() && c.local_root == "/" {
            tracing::warn!(target: LOGGER,"The local source can access the whole root. Set lavalink.server.localRoot to restrict it to the media directory.");
        }
        let frame_buffer_duration_ms = c.frame_buffer_duration_ms as u64;
        let mut sources = Sources::new(
            client,
            sources::Config {
                http: c.sources.contains(&"http"),
                local_root,
                frame_buffer_duration_ms,
                ..Default::default()
            },
        )?;
        if let Some(metrics) = metrics {
            let counter = metrics.outcomes().clone();
            sources
                .observe_loads(move |source, stage, reason| counter.outcome(source, stage, reason));
        }
        let client = || http::Client::new(roots.clone(), base.clone());
        let playlist_load_limit = c.youtube_playlist_load_limit.max(1) as usize;
        let mut builtin = None;
        for &name in &c.sources {
            let client = || {
                http::Client::new(
                    roots.clone(),
                    http::Config {
                        source: name,
                        proxy: proxies.get(name).cloned(),
                        ..base.clone()
                    },
                )
            };
            let source = match name {
                "youtube" => {
                    let yt = youtube::new(
                        client(),
                        youtube::Options {
                            builtin: true,
                            allow_search: c.youtube_search_enabled,
                            playlist_load_limit,
                            frame_buffer_duration_ms,
                            // IOS keeps a playback path if Android VR rejects the stream.
                            clients: Some(
                                ["MUSIC", "ANDROID_VR", "IOS", "WEB", "WEBEMBEDDED"]
                                    .map(String::from)
                                    .into(),
                            ),
                            backup_clients: youtube::BACKUP
                                .iter()
                                .map(ToString::to_string)
                                .collect(),
                            ..Default::default()
                        },
                    )
                    .await?;
                    builtin = Some(yt.clone());
                    Box::new(yt) as Box<dyn sources::Source>
                }
                "soundcloud" => soundcloud::new(
                    client(),
                    soundcloud::Config {
                        search_enabled: c.soundcloud_search_enabled,
                        filter_out_preview_tracks: c.soundcloud_filter_out_preview_tracks,
                        frame_buffer_duration_ms,
                    },
                ),
                "bandcamp" => bandcamp::new(client(), frame_buffer_duration_ms),
                "twitch" => twitch::new(client(), frame_buffer_duration_ms),
                "vimeo" => vimeo::new(client(), frame_buffer_duration_ms),
                "niconico" => niconico::new(client(), frame_buffer_duration_ms),
                "radio" => sources::radio::new(client(), frame_buffer_duration_ms),
                "http" | "local" => continue,
                _ => return Err(format!("Unknown source {name}").into()),
            };
            sources.builtins.push(source);
        }
        let youtube = if let Some(mut options) = plugin {
            options.playlist_load_limit = playlist_load_limit;
            options.frame_buffer_duration_ms = frame_buffer_duration_ms;
            let client = http::Client::new(
                roots.clone(),
                http::Config {
                    planner: rotation,
                    source: "youtube",
                    proxy: proxies.remove("youtube"),
                    ..base.clone()
                },
            );
            let yt = youtube::new(client, options).await?;
            if yt.enabled() {
                sources.plugins.push(Box::new(yt.clone()));
            }
            Some(yt)
        } else {
            None
        };
        for module in modules {
            sources.plugins.push(Box::new(module.clone()));
        }
        let known = crate::known::Known::new(versions, client, &c.plugin_config["lavasrc"]);
        let lavasrc_index = versions
            .iter()
            .position(|(name, _)| name == lavasrc::PLUGIN)
            .map(|index| {
                versions[..index]
                    .iter()
                    .filter(|(name, _)| {
                        name == youtube::PLUGIN && youtube.as_ref().is_some_and(|yt| yt.enabled())
                    })
                    .count()
            });
        let (sources, lavasrc) = if let Some(index) = lavasrc_index {
            let (sources, plugin) = lavasrc::install_at(
                sources,
                &c.plugin_config["lavasrc"],
                roots.clone(),
                base,
                frame_buffer_duration_ms,
                index,
            )
            .await?;
            if plugin.source_enabled("ytdlp") {
                tracing::warn!(target: LOGGER, "yt-dlp is enabled but missing from the shipped image. Landlock also blocks its execution. Disable plugins.lavasrc.sources.ytdlp and use the YouTube source.");
            }
            (sources, Some(plugin))
        } else if !modules.is_empty() {
            (
                lavasrc::with_providers(sources, &c.plugin_config["lavasrc"])?,
                None,
            )
        } else {
            (Arc::new(sources), None)
        };
        for module in modules {
            module.bind(&sources)?;
        }
        let allowed: Vec<IpAddr> = c
            .allowed_hosts
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        let mut v = voice::Config::new(roots, move |ip| {
            allowed.contains(&ip) || sources::address_allowed("", ip, &[])
        });
        v.connect_timeout = duration(c.timeouts.connect_ms);
        v.gateway_timeout = Duration::from_millis(c.koe.gateway_connect_timeout_ms as u64);
        v.verify_hostname = c.koe.verify_wss_hostname;
        v.dave_logging = c.koe.dave_logging;
        v.ciphers = match c.koe.cipher_preference_policy {
            CipherPolicy::Heuristic => voice::CipherPolicy::Heuristic,
            CipherPolicy::ServerOrder => voice::CipherPolicy::ServerOrder,
            CipherPolicy::Preferring => voice::CipherPolicy::Preferring(c.koe.ciphers.clone()),
            CipherPolicy::Benchmark => voice::CipherPolicy::Benchmark,
        };
        let player = player::Config {
            buffer_duration_ms: c.buffer_duration_ms,
            track_stuck_threshold_ms: c.track_stuck_threshold_ms.min(i32::MAX as i64) as i32,
            use_seek_ghosting: c.use_seek_ghosting,
            opus_encoding_quality: c.opus_encoding_quality,
            opus_bitrate: c.opus_bitrate,
            resampling_quality: match c.resampling_quality {
                Quality::Low => player::Quality::Low,
                Quality::Medium => player::Quality::Medium,
                Quality::High => player::Quality::High,
            },
        };
        Ok(Self {
            sources,
            known,
            lavasrc,
            youtube,
            builtin,
            planner,
            voice: voice::Service::new(v)?,
            player,
            pages: crate::pages::Pages::new()?,
            stations: c.shared_streams.then(Default::default),
        })
    }

    pub(crate) fn loaded(
        item: &Result<LoadResult, TrackError>,
        metrics: Option<&Metrics>,
    ) -> Value {
        let source = match item {
            Ok(LoadResult::Track(t)) => Some(t),
            Ok(LoadResult::Search(tracks) | LoadResult::Playlist { tracks, .. }) => tracks.first(),
            _ => None,
        }
        .map_or("", |t| &t.source_name);
        let encoded = |t: &Track| track(t, None, None, None);
        let list = |tracks: &[Track]| tracks.iter().map(encoded).collect::<Result<Vec<_>, _>>();
        let response = match item {
            Ok(LoadResult::Empty) => Ok(("empty", Value::Null)),
            Ok(LoadResult::Track(t)) => encoded(t).map(|t| ("track", t)),
            Ok(LoadResult::Playlist {
                name,
                selected_track,
                tracks,
                plugin_info,
            }) => list(tracks).map(|tracks| {
                let mut data =
                    json!({"info":{"name":name,"selectedTrack":selected_track},"pluginInfo":plugin_info});
                data["tracks"] = Value::Array(tracks);
                ("playlist", data)
            }),
            Ok(LoadResult::Search(tracks)) => list(tracks).map(|ts| ("search", Value::Array(ts))),
            Err(e) => Ok(("error", exception(e, true))),
        };
        let (kind, data) = response.unwrap_or_else(|e| {
            let message = e.to_string();
            (
                "error",
                exception(
                    &TrackError::new(
                        Severity::Fault,
                        message.split_once(": ").map_or(&message[..], |(_, s)| s),
                    )
                    .caused_by(message),
                    true,
                ),
            )
        });
        if let Some(m) = metrics {
            m.record_load_result(source, kind)
        }
        let mut result = json!({"loadType":kind});
        result["data"] = data;
        result
    }
}

// GET decoding preserves the original encoding. Events re-encode the
// current position, but never the duration corrected when the file was opened.
pub fn track(
    t: &Track,
    original: Option<&str>,
    duration: Option<i64>,
    user: Option<&Value>,
) -> Result<Value, CodecError> {
    let s = match original {
        Some(s) => s.to_owned(),
        None => t.encode()?,
    };
    let plugin = match t.probe_info()? {
        Some(p) => json!({"probeInfo":p}),
        None => lavasrc::plugin_info(t)?,
    };
    let i = &t.info;
    let mut result = json!({
        "encoded": null,
        "info": {
            "identifier": i.identifier, "isSeekable": t.is_seekable(), "author": i.author,
            "length": duration.unwrap_or(i.length), "isStream": i.is_stream, "position": t.position,
            "title": i.title, "uri": i.uri, "sourceName": t.source_name,
            "artworkUrl": i.artwork_url, "isrc": i.isrc
        },
        "pluginInfo": plugin
    });
    result["encoded"] = Value::String(s);
    result["userData"] = user.cloned().unwrap_or_else(|| json!({}));
    Ok(result)
}

pub fn exception(e: &TrackError, load: bool) -> Value {
    let severity = match e.severity {
        Severity::Common => "common",
        Severity::Suspicious => "suspicious",
        Severity::Fault => "fault",
    };
    let cause = if !load && let Some(root) = e.causes.last() {
        root.clone()
    } else {
        format!(
            "com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {}",
            e.message
        )
    };
    let mut trace = format!("{cause}\n");
    if load {
        for line in &e.causes {
            trace.push_str("Caused by: ");
            trace.push_str(line);
            trace.push('\n');
        }
    }
    let mut value =
        json!({"message":e.message,"severity":severity,"cause":cause,"causeStackTrace":trace});
    if load && let Some(reason) = e.reason {
        value["reason"] = reason.name().into();
    }
    value
}

#[test]
fn encoding_error_is_a_load_result() {
    let bad = Track {
        info: track::TrackInfo {
            identifier: "id".into(),
            title: "x".repeat(65536),
            author: "".into(),
            length: 10,
            is_stream: false,
            uri: None,
            artwork_url: None,
            isrc: None,
        },
        source_name: "soundcloud".into(),
        source_data: vec![],
        position: 0,
    };
    let metrics = Metrics::new();
    let v = Audio::loaded(&Ok(LoadResult::Track(bad)), Some(&metrics));
    assert_eq!(v["loadType"], "error");
    assert_eq!(v["data"]["message"], "encoded string too long");
    assert_eq!(v["data"]["severity"], "fault");
    assert!(
        v["data"]["causeStackTrace"]
            .as_str()
            .unwrap()
            .contains("java.io.UTFDataFormatException")
    );
    let text = metrics.render(&crate::stats::Stats::new(), "");
    assert!(text.contains("source=\"soundcloud\",result=\"error\""));
}

#[tokio::test]
async fn separate_youtube_planners() {
    let rate = sources::RateLimit {
        ip_blocks: vec!["192.0.2.0/24".into()],
        strategy: "LoadBalance".into(),
        ..Default::default()
    };
    let main = RoutePlanner::new(rate.clone()).await.unwrap().unwrap();
    let plugin = plugin_planner(rate.clone()).await.unwrap().unwrap();
    assert!(!Arc::ptr_eq(&main, &plugin));
    let invalid = sources::RateLimit {
        excluded_ips: vec![
            "192.0.2.2".into(),
            "invalid host".into(),
            "192.0.2.3".into(),
        ],
        ..rate
    };
    assert!(plugin_planner(invalid.clone()).await.unwrap().is_some());
    assert_eq!(
        RoutePlanner::new(invalid).await.err().as_deref(),
        Some("Failed to get excluded IP")
    );
}
