//! The known plugins use the server's routes and sessions.
use crate::{
    App,
    api::{Fault, Reply, Result, empty, json_reply, query},
    audio,
    ws::Session,
};
use serde_json::{Value, json};
use sources::{LoadResult, Track, http, lavasrc};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout_at};

pub const FILTERS: [&str; 4] = ["low-pass", "high-pass", "echo", "normalization"];
const LOG: &str = "com.github.topi314.lavasrc.plugin.LavaSrcPlugin";

pub struct Known {
    search: bool,
    lyrics: bool,
    fallback: bool,
    sponsor: bool,
    pub dsp: bool,
    pub client: Option<http::Client>,
}

impl Known {
    pub fn new(
        versions: &[(String, String)],
        client: impl FnOnce() -> http::Client,
        config: &Value,
    ) -> Option<Box<Self>> {
        let has = |plugin: &str| versions.iter().any(|(name, _)| name == plugin);
        let search = has("lavasearch-plugin");
        let lyrics = has("lavalyrics-plugin");
        let sponsor = has("sponsorblock-plugin");
        let dsp = has("lavadspx-plugin");
        (search || lyrics || sponsor || dsp).then(|| {
            Box::new(Self {
                search,
                lyrics,
                fallback: lyrics && lavasrc::LavaSrc::lrclib_fallback(config, has(lavasrc::PLUGIN)),
                sponsor,
                dsp,
                client: (lyrics || sponsor).then(client),
            })
        })
    }
    pub fn methods(&self, path: &[&str]) -> Option<&'static str> {
        match path {
            ["v4", "loadsearch"] if self.search => Some("GET"),
            ["v4", "lyrics"] if self.lyrics => Some("GET"),
            ["v4", "sessions", s, "players", g, a, b] if !s.is_empty() && !g.is_empty() => {
                match (*a, *b) {
                    ("lyrics", "subscribe") if self.lyrics => Some("DELETE, POST"),
                    ("track", "lyrics") if self.lyrics => Some("GET"),
                    ("sponsorblock", "categories") if self.sponsor => Some("DELETE, GET, PUT"),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[derive(Default, Clone)]
pub struct Guild {
    pub lyrics: Option<bool>,
    pub categories: Option<Vec<String>>,
}
pub type Settings = BTreeMap<i64, Guild>;
impl Session {
    fn settings(&mut self, guild: i64) -> Result<&mut Guild> {
        let map = self.plugins.get_or_insert_with(Default::default);
        if map.len() >= 16_384 && !map.contains_key(&guild) {
            return Err(Fault::new(429, "Too Many Requests"));
        }
        Ok(map.entry(guild).or_default())
    }
    fn clear_setting(&mut self, guild: i64, lyrics: bool) {
        if let Some(map) = &mut self.plugins
            && let Some(s) = map.get_mut(&guild)
        {
            if lyrics {
                s.lyrics = None;
            } else {
                s.categories = None;
            }
            if s.lyrics.is_none() && s.categories.is_none() {
                map.remove(&guild);
            }
            if map.is_empty() {
                self.plugins = None;
            }
        }
    }
}

fn required(q: &str, key: &str) -> Result<String> {
    query(q, key)
        .ok_or_else(|| Fault::new(400, format!("Required parameter '{key}' is not present.")))
}
fn skip(q: &str) -> Result<bool> {
    match query(q, "skipTrackSource")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "true" | "1" | "yes" | "on" => Ok(true),
        "" | "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(Fault::bad()),
    }
}

pub async fn route(
    app: &Arc<App>,
    method: &str,
    path: &[&str],
    q: &str,
    payload: Option<&Value>,
) -> Result<Reply> {
    let (track, skip_source) = match path {
        ["v4", "loadsearch"] => return search(app, q).await,
        ["v4", "lyrics"] => {
            let encoded = required(q, "track")?;
            let skip_source = skip(q)?;
            (Arc::new(app.audio.sources.decode(&encoded)?), skip_source)
        }
        [
            "v4",
            "sessions",
            id,
            "players",
            g,
            "sponsorblock",
            "categories",
        ] => {
            let guild = g.parse::<i64>().map_err(|_| Fault::bad())?;
            if method == "DELETE" {
                let _ = app.sessions.active(id, |s| {
                    s.clear_setting(guild, false);
                    Ok(())
                });
                return Ok(empty(200));
            }
            if method == "PUT" {
                let values = payload
                    .and_then(Value::as_array)
                    .filter(|v| v.len() <= 32)
                    .ok_or_else(Fault::bad)?;
                let mut categories = Vec::new();
                for item in values {
                    let v = item
                        .as_str()
                        .filter(|s| s.len() <= 64)
                        .ok_or_else(Fault::bad)?
                        .to_owned();
                    if !categories.contains(&v) {
                        categories.push(v);
                    }
                }
                app.sessions.active(id, |s| {
                    s.settings(guild)?.categories = Some(categories);
                    Ok(())
                })?;
                return Ok(empty(200));
            }
            return app.sessions.active(id, |s| {
                let categories = s
                    .plugins
                    .as_ref()
                    .and_then(|m| m.get(&guild))
                    .and_then(|g| g.categories.as_ref())
                    .ok_or_else(|| Fault::new(404, "Guild not found"))?;
                Ok(json_reply(200, json!(categories)))
            });
        }
        ["v4", "sessions", id, "players", g, _, _] => {
            let skip_source = method != "DELETE" && skip(q)?;
            let player = app.sessions.active(id, |s| {
                let guild = g.parse::<i64>().map_err(|_| {
                    Fault::unexpected(format!(
                        "java.lang.NumberFormatException: For input string: \"{g}\""
                    ))
                })?;
                if method == "DELETE" {
                    s.clear_setting(guild, true);
                    return Ok(None);
                }
                if method == "POST" {
                    s.settings(guild)?.lyrics = Some(skip_source);
                }
                s.players
                    .get(&guild)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| Fault::new(404, "Player not found"))
            });
            let player = match player {
                Err(e) if method != "GET" && e.session_missing() => return Ok(empty(204)),
                other => other?,
            };
            let Some(player) = player else {
                return Ok(empty(204));
            };
            if method == "POST" {
                player.subscribe(skip_source).await?;
                return Ok(empty(204));
            }
            (
                player
                    .current_track()
                    .ok_or_else(|| Fault::new(404, "No track playing"))?
                    .1,
                skip_source,
            )
        }
        _ => return Err(Fault::bad()),
    };
    Ok(lyrics(app, &track, skip_source)
        .await?
        .map_or_else(|| empty(204), |v| json_reply(200, v)))
}

async fn search(app: &App, q: &str) -> Result<Reply> {
    let query_text = required(q, "query")?;
    let Some(src) = app.audio.lavasrc.as_ref().filter(|src| {
        [
            "spotify",
            "applemusic",
            "deezer",
            "youtube",
            "yandexmusic",
            "vkmusic",
            "jiosaavn",
        ]
        .into_iter()
        .any(|n| src.source_enabled(n))
    }) else {
        return Err(Fault::unexpected(
            "java.lang.IllegalStateException: No search managers registered",
        ));
    };
    let raw = query(q, "types").unwrap_or_default();
    let mut types = Vec::new();
    for (i, word) in raw.split(',').enumerate() {
        let word = if i == 0 { word } else { word.trim_start() };
        if matches!(word, "track" | "album" | "artist" | "playlist" | "text")
            && !types.contains(&word)
        {
            types.push(word);
        }
    }
    let Some(found) = src.search(&query_text, &types).await.map_err(|error| {
        provider_error(
            lavasrc::LavaSrc::search_source(&query_text).unwrap_or("LavaSearch"),
            error,
        )
    })?
    else {
        return Ok(empty(204));
    };
    let lists = |items: Vec<LoadResult>| {
        items.into_iter().filter_map(|item|{
        if let LoadResult::Playlist{name,selected_track,plugin_info,..}=item{
            Some(json!({"info":{"name":name,"selectedTrack":selected_track},"pluginInfo":plugin_info,"tracks":[]}))
        }else{None}
    }).collect::<Vec<_>>()
    };
    let tracks = found
        .tracks
        .iter()
        .map(|t| audio::track(t, None, None, None))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let texts = found
        .texts
        .into_iter()
        .map(|t| json!({"text":t,"plugin":{}}))
        .collect::<Vec<_>>();
    Ok(json_reply(
        200,
        json!({"tracks":tracks,"albums":lists(found.albums),"artists":lists(found.artists),
        "playlists":lists(found.playlists),"texts":texts,"plugin":{}}),
    ))
}

// The provider's free-form texts may contain a signed URL.
fn provider_error(name: &str, error: track::TrackError) -> Fault {
    if let Some(status) = error.causes.iter().find_map(|cause| {
        cause
            .strip_prefix("java.lang.IllegalStateException: Response code from channel info is ")?
            .parse::<u16>()
            .ok()
    }) {
        tracing::warn!(target: LOG,"{name} HTTP {status}");
        return Fault::unexpected(
            "com.sedmelluq.discord.lavaplayer.tools.FriendlyException: Server responded with an error.",
        );
    }
    if error
        .causes
        .iter()
        .any(|cause| cause == "java.net.SocketTimeoutException: Read timed out")
    {
        tracing::warn!(target: LOG,"{name} read timed out");
        return Fault::unexpected(
            "java.lang.RuntimeException: java.net.SocketTimeoutException: Read timed out",
        );
    }
    let cause = error.reason.map_or("invalid response", track::Reason::name);
    tracing::warn!(target: LOG,"{name} {cause}");
    Fault::new(500, "Internal Server Error")
}

pub async fn lyrics(app: &App, track: &Track, skip: bool) -> Result<Option<Value>> {
    let known = app.audio.known.as_ref().ok_or_else(Fault::bad)?;
    let client = known.client.as_ref().ok_or_else(Fault::bad)?;
    let src = app.audio.lavasrc.as_ref();
    let config = &app.config.plugin_config["lavalyrics"]["sources"];
    let mut names = [
        "spotify",
        "deezer",
        "youtube",
        "yandexmusic",
        "vkmusic",
        "lrclib",
    ];
    // 1.1.0 sorts on membership, missing names first.
    // The fallback outside LavaSrc always comes after the declared managers.
    let fallback = known.fallback;
    let count = names.len() - usize::from(fallback);
    names[..count].sort_by_key(|name| {
        config
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == *name))
            || config
                .as_str()
                .is_some_and(|s| s.split(',').any(|v| v.trim() == *name))
    });
    // PC-030. YouTube Source and the LavaSrc lyrics manager are
    // distinct. The JAR makes no priority attempt in this case.
    let first =
        (!skip && track.source_name != "youtube" && !(track.source_name == "lrclib" && fallback))
            .then(|| names.iter().copied().find(|&n| n == track.source_name))
            .flatten();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut attempted = false;
    for name in first.into_iter().chain(names) {
        let result = if let Some(provider) = src.filter(|x| x.lyrics_enabled(name)) {
            timeout_at(deadline, provider.lyrics(name, track)).await
        } else if name == "lrclib" && fallback {
            timeout_at(deadline, lavasrc::lrclib(client, track)).await
        } else {
            continue;
        };
        attempted = true;
        let result = result.map_err(|_| {
            tracing::warn!(target: LOG,"{name} global timeout exceeded");
            Fault::new(504, "Gateway Timeout")
        })?;
        if let Some(v) = result.map_err(|error| provider_error(name, error))? {
            return Ok(Some(v));
        }
    }
    if !attempted {
        tracing::warn!(target: LOG,"LavaLyrics without a lyrics provider");
        return Err(Fault::unexpected(
            "java.lang.IllegalStateException: No lyrics managers registered",
        ));
    }
    Ok(None)
}
