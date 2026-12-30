use super::*;
use std::collections::BTreeMap;
use tokio_rustls::rustls::RootCertStore;

type Settings = Arc<RwLock<Arc<Api>>>;
type Binding<T> = std::result::Result<T, &'static str>;
pub const INVALID: &str = "Invalid LavaSrc configuration";
pub const MISSING_SEARCH_LIMIT: &str = r#"Cannot invoke "java.lang.Integer.intValue()" because the return value of "com.github.topi314.lavasrc.protocol.YtdlpConfig.getSearchLimit()" is null"#;
const ORDER: [(&str, &str); 12] = [
    ("spotify", "spotify"),
    ("applemusic", "applemusic"),
    ("deezer", "deezer"),
    ("yandexmusic", "yandexmusic"),
    ("flowerytts", "flowery-tts"),
    ("vkmusic", "vkmusic"),
    ("tidal", "tidal"),
    ("qobuz", "qobuz"),
    ("ytdlp", "youtube"),
    ("jiosaavn", "jiosaavn"),
    ("youtube", "youtube"),
    ("lrclib", "lrclib"),
];

pub struct LavaSrc {
    settings: BTreeMap<&'static str, Settings>,
    lyrics: Value,
    search: Value,
}

fn normalize(v: &Value) -> Value {
    match v {
        Value::Object(obj) => Value::Object(
            obj.iter()
                .map(|(k, v)| (k.to_ascii_lowercase().replace(['-', '_'], ""), normalize(v)))
                .collect(),
        ),
        _ => v.clone(),
    }
}
fn enabled(v: &Value) -> bool {
    v == true
        || v.as_str().is_some_and(|s| {
            matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "on" | "yes" | "true" | "1"
            )
        })
}
fn formats(v: &Value) -> Binding<()> {
    let list = v.as_array().ok_or(INVALID)?;
    if list.is_empty() {
        return Err("Deezer track formats must not be empty");
    }
    if list.iter().any(|f| {
        !matches!(
            f.as_str(),
            Some("FLAC" | "MP3_320" | "MP3_256" | "MP3_128" | "MP3_64" | "AAC_64")
        )
    }) {
        return Err(INVALID);
    }
    Ok(())
}
fn validate(key: &str, v: &Value) -> Binding<()> {
    let (field, msg) = match key {
        "flowerytts" => ("voice", "Default voice must be set"),
        "vkmusic" => ("usertoken", "Vk Music user token must be set"),
        "yandexmusic" => ("accesstoken", "Yandex Music accessToken must be set"),
        "tidal" => ("token", "Tidal token must be provided"),
        "qobuz" => (
            "useroauthtoken",
            "User Oauth token cannot be null or empty.",
        ),
        "deezer" if !v["formats"].is_null() => return formats(&v["formats"]),
        "applemusic" if v["mediaapitoken"].as_str().is_some_and(|s| !s.is_empty()) => {
            apple::token(&string(&v["mediaapitoken"]))?;
            return Ok(());
        }
        _ => return Ok(()),
    };
    if v[field].as_str().is_none_or(str::is_empty) {
        return Err(msg);
    }
    Ok(())
}

pub(super) fn strings(v: &Value) -> Binding<Vec<String>> {
    match v {
        Value::Null => Ok(vec![]),
        Value::Array(a) if a.len() <= 128 => a
            .iter()
            .map(|s| {
                s.as_str()
                    .filter(|s| s.len() <= http::MAX_IDENTIFIER)
                    .map(str::to_owned)
                    .ok_or(INVALID)
            })
            .collect(),
        Value::String(s) if s.len() <= http::MAX_IDENTIFIER => Ok(s
            .split(',')
            .take(128)
            .map(|p| p.trim().to_owned())
            .collect()),
        _ => Err(INVALID),
    }
}

/// Modules can use the providers without enabling the LavaSrc sources.
pub fn with_providers(mut sources: Sources, config: &Value) -> Binding<Arc<Sources>> {
    let patterns = strings(&normalize(config)["providers"])?;
    Ok(Arc::new_cyclic(|weak| {
        sources.mirrors = Some(Arc::new(mirror::Providers::new(weak.clone(), patterns)));
        sources
    }))
}

/// Last construction step. The server keeps the second value for the PATCH.
pub async fn install(
    sources: Sources,
    config: &Value,
    roots: Arc<RootCertStore>,
    network: http::Config,
    buffer_ms: u64,
) -> Binding<(Arc<Sources>, LavaSrc)> {
    let index = sources.plugins.iter().count();
    install_at(sources, config, roots, network, buffer_ms, index).await
}

/// The order of the manifests notably decides the priority between YouTube and yt-dlp.
pub async fn install_at(
    mut sources: Sources,
    config: &Value,
    roots: Arc<RootCertStore>,
    network: http::Config,
    buffer_ms: u64,
    index: usize,
) -> Binding<(Arc<Sources>, LavaSrc)> {
    if !config.is_null() && !config.is_object() {
        return Err(INVALID);
    }
    let mut cfg = normalize(config);
    let search = cfg["sources"].clone();
    let lyrics = cfg["lyricssources"].clone();
    let patterns = strings(&cfg["providers"])?;
    let mut settings = BTreeMap::new();
    let mut active = Vec::new();
    for (key, name) in ORDER {
        if !cfg[key]["masterdecryptionkey"].is_null()
            || !cfg[key]["decryption"]["secretkey"].is_null()
        {
            tracing::warn!(target: LOG,source=name,"Decryption key ignored. Playback through providers.");
        }
        if key == "applemusic"
            && ["musickitkey", "teamid", "keyid"]
                .iter()
                .any(|k| !cfg[key][k].is_null())
        {
            tracing::warn!(target: LOG,"Apple Music will ignore musicKitKey, teamID and keyID. Provide mediaAPIToken.");
        }
        if key == "deezer" && (!cfg[key]["arl"].is_null() || !cfg[key]["formats"].is_null()) {
            tracing::warn!(target: LOG,"Deezer will ignore arl and formats for playback through providers.");
        }
        if key == "spotify" && !cfg[key]["spdc"].is_null() && !enabled(&lyrics[key]) {
            tracing::warn!(target: LOG,"Spotify will ignore spDc for loading. Provide clientId and clientSecret or customTokenEndpoint.");
        }
        let audio = !matches!(key, "youtube" | "lrclib") && enabled(&search[key])
            || (matches!(key, "yandexmusic" | "vkmusic") && enabled(&lyrics[key]));
        if !audio && !enabled(&lyrics[key]) && !(key == "youtube" && enabled(&search[key])) {
            continue;
        }
        let mut v = cfg[key].take();
        if v.is_null() {
            v = json!({})
        }
        if !v.is_object() {
            return Err(INVALID);
        }
        if let Some(obj) = v.as_object_mut() {
            obj.remove("masterdecryptionkey");
            obj.remove("decryption");
        }
        validate(key, &v)?;
        if key == "ytdlp" {
            strings(&v["customloadargs"])?;
            strings(&v["customplaybackargs"])?;
        }
        let mut net = network.clone();
        let proxy = &v["proxy"];
        if matches!(key, "yandexmusic" | "vkmusic" | "jiosaavn")
            && let Some(s) = proxy["url"].as_str().filter(|s| !s.is_empty())
        {
            let u = Url::parse(s).map_err(|_| INVALID)?;
            if u.scheme() != "http" {
                return Err(INVALID);
            }
            net.proxy = Some(
                http::Proxy::new(
                    u.host_str().ok_or(INVALID)?,
                    u.port_or_known_default().ok_or(INVALID)?,
                    &string(&proxy["username"]),
                    &string(&proxy["password"]),
                )
                .await
                .map_err(|_| INVALID)?,
            );
        }
        let api = Api::new(name, Client::new(roots.clone(), net), v);
        let state = Arc::new(RwLock::new(Arc::new(api)));
        if audio {
            active.push((name, state.clone()));
        }
        settings.insert(key, state);
    }
    let sources = Arc::new_cyclic(|weak| {
        let mirrors = Arc::new(mirror::Providers::new(weak.clone(), patterns));
        sources.mirrors = Some(mirrors.clone());
        for (offset, (name, settings)) in active.into_iter().enumerate() {
            sources.plugins.insert(
                index.saturating_add(offset),
                Box::new(Manager {
                    name,
                    settings,
                    mirrors: mirrors.clone(),
                    buffer: buffer_ms,
                }),
            );
        }
        sources
    });
    Ok((
        sources,
        LavaSrc {
            settings,
            lyrics,
            search,
        },
    ))
}

impl LavaSrc {
    pub fn known_source(id: &str) -> bool {
        ORDER.iter().any(|&(key, name)| id == key || id == name)
    }

    pub(super) fn api(&self, key: &str) -> Option<Arc<Api>> {
        Some(
            self.settings
                .get(key)?
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        )
    }
    pub fn lrclib_fallback(config: &Value, installed: bool) -> bool {
        let value = &normalize(config)["lyricssources"]["lrclib"];
        value.is_null() || (!installed && enabled(value))
    }

    pub fn lyrics_enabled(&self, name: &str) -> bool {
        enabled(&self.lyrics[name.to_ascii_lowercase()])
    }
    pub fn source_enabled(&self, name: &str) -> bool {
        enabled(&self.search[name.to_ascii_lowercase()])
    }

    /// The protocol's JSON names are case-sensitive, unlike the YAML.
    pub fn patch(&self, body: &Value) -> Binding<()> {
        if !body.is_object() {
            return Err(INVALID);
        }
        let mut changes = Vec::new();
        for name in [
            "spotify",
            "appleMusic",
            "deezer",
            "yandexMusic",
            "vkMusic",
            "qobuz",
            "ytdlp",
        ] {
            let part = &body[name];
            if part.is_null() {
                continue;
            }
            // Kotlin checks the types before knowing whether the manager is active.
            let mut updates = serde_json::Map::new();
            for (field, val) in part.as_object().ok_or(INVALID)? {
                if val.is_null() {
                    continue;
                }
                let value = match (name, field.as_str()) {
                    ("spotify", "preferPartnerApi" | "preferV1SearchApi") => {
                        json!(
                            val.as_bool()
                                .or_else(|| val.as_str()?.to_ascii_lowercase().parse().ok())
                                .ok_or(INVALID)?
                        )
                    }
                    ("spotify", "clientId" | "clientSecret" | "spDc" | "customTokenEndpoint")
                    | ("appleMusic", "mediaAPIToken")
                    | ("yandexMusic", "accessToken")
                    | ("vkMusic", "userToken")
                    | ("deezer", "arl")
                    | ("qobuz", "userOauthToken" | "appId" | "appSecret") => Value::String(
                        val.as_str()
                            .filter(|s| s.len() <= http::MAX_IDENTIFIER)
                            .ok_or(INVALID)?
                            .to_owned(),
                    ),
                    ("deezer", "formats") => {
                        if !val.as_array().ok_or(INVALID)?.is_empty()
                            || self.settings.contains_key("deezer")
                        {
                            formats(val)?;
                        }
                        // The player goes through providers. Do not keep a list from the REST body.
                        continue;
                    }
                    ("ytdlp", "searchLimit" | "mixPlaylistLoadLimit" | "playlistLoadLimit") => {
                        let n = val
                            .as_i64()
                            .and_then(|i| i32::try_from(i).ok())
                            .or_else(|| val.as_str()?.parse().ok())
                            .ok_or(INVALID)?;
                        if n <= 0 {
                            continue;
                        }
                        json!(n)
                    }
                    // The executable and its arguments remain reserved for startup.
                    ("ytdlp", "path") => {
                        val.as_str().ok_or(INVALID)?;
                        continue;
                    }
                    ("ytdlp", "customLoadArgs" | "customPlaybackArgs") => {
                        if !val.as_array().ok_or(INVALID)?.iter().all(Value::is_string) {
                            return Err(INVALID);
                        }
                        continue;
                    }
                    _ => continue,
                };
                updates.insert(field.to_ascii_lowercase(), value);
            }
            let key = name.to_ascii_lowercase();
            let Some(state) = self.settings.get(key.as_str()) else {
                continue;
            };
            if name == "ytdlp" && part["searchLimit"].is_null() {
                return Err(MISSING_SEARCH_LIMIT);
            }
            if updates.remove("arl").is_some_and(|v| v == "") {
                return Err("Deezer arl must be set");
            }
            if updates.get("mediaapitoken").is_some_and(|v| v == "") {
                return Err("Invalid token provided.");
            }
            for (id, secret) in [("clientid", "clientsecret"), ("appid", "appsecret")] {
                if !updates.contains_key(id) || !updates.contains_key(secret) {
                    updates.remove(id);
                    updates.remove(secret);
                }
            }
            if updates.is_empty() {
                continue;
            }
            let slot = state.write().unwrap_or_else(|e| e.into_inner());
            let mut cfg = slot.config.clone();
            cfg.as_object_mut().ok_or(INVALID)?.extend(updates);
            if name != "qobuz" {
                validate(&key, &cfg)?;
            }
            let api = Api::new(slot.name, slot.client.clone(), cfg);
            changes.push((slot, api));
        }
        for (mut slot, api) in changes {
            *slot = Arc::new(api);
        }
        Ok(())
    }
}
