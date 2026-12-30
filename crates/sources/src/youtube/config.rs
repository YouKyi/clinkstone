use super::*;
use serde::de::DeserializeOwned;
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClientOptions {
    pub playback: bool,
    #[serde(alias = "video-loading")]
    pub video_loading: bool,
    pub searching: bool,
    #[serde(alias = "playlist-loading")]
    pub playlist_loading: bool,
}
impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            playback: true,
            video_loading: true,
            searching: true,
            playlist_loading: true,
        }
    }
}

#[derive(Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Pot {
    pub token: Option<String>,
    #[serde(alias = "visitor-data")]
    pub visitor_data: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AccountOptions {
    #[serde(alias = "refresh-token")]
    pub refresh_token: Option<String>,
    #[serde(alias = "skip-initialization")]
    pub skip_initialization: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct OAuth {
    pub enabled: bool,
    pub tv: Option<AccountOptions>,
    pub vr: Option<AccountOptions>,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Options {
    /// To be set by the registry for the LL and FL prefixes of the built-in source.
    #[serde(skip)]
    pub builtin: bool,
    pub enabled: bool,
    #[serde(alias = "allow-search", alias = "youtubeSearchEnabled")]
    pub allow_search: bool,
    #[serde(alias = "allow-direct-video-ids")]
    pub allow_direct_video_ids: bool,
    #[serde(alias = "allow-direct-playlist-ids")]
    pub allow_direct_playlist_ids: bool,
    pub clients: Option<Vec<String>>,
    #[serde(alias = "client-options")]
    pub client_options: HashMap<String, ClientOptions>,
    /// Tried after `clients`, to load and play videos only.
    #[serde(alias = "backup-clients")]
    pub backup_clients: Vec<String>,
    #[serde(alias = "youtubePlaylistLoadLimit")]
    pub playlist_load_limit: usize,
    pub pot: Option<Pot>,
    pub oauth: OAuth,
    pub directory: Option<PathBuf>,
    pub script_hosts: Vec<String>,
    pub frame_buffer_duration_ms: u64,
    pub remote_cipher: Option<RemoteCipher>,
}
#[derive(Deserialize)]
pub struct RemoteCipher {
    pub url: Option<String>,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            builtin: false,
            enabled: true,
            allow_search: true,
            allow_direct_video_ids: true,
            allow_direct_playlist_ids: true,
            clients: None,
            client_options: HashMap::new(),
            backup_clients: Vec::new(),
            playlist_load_limit: 6,
            pot: None,
            oauth: OAuth::default(),
            directory: None,
            script_hosts: vec!["www.youtube.com".into()],
            frame_buffer_duration_ms: 5000,
            remote_cipher: None,
        }
    }
}
/// Profiles the plugin does not have. The first gives direct URLs without any script. The second
/// needs seconds of isolated computation for its first video, so it comes last.
pub const BACKUP: &[&str] = if clinkstone_js::AVAILABLE {
    &["IOS_PRODUCER", "TV_SAMSUNG"]
} else {
    &["IOS_PRODUCER"]
};
pub(super) const NAMES: [&str; 12] = [
    "ANDROID",
    "ANDROID_MUSIC",
    "ANDROID_VR",
    "IOS",
    "IOS_PRODUCER",
    "MUSIC",
    "MWEB",
    "TV",
    "TVHTML5_SIMPLY",
    "TV_SAMSUNG",
    "WEB",
    "WEBEMBEDDED",
];
pub(super) struct Profile {
    pub name: &'static str,
    pub options: ClientOptions,
    pub counters: Counters,
    pub availability: Availability,
}
impl Profile {
    pub fn script(&self) -> bool {
        matches!(
            self.name,
            "TVHTML5_SIMPLY" | "MWEB" | "WEB" | "WEBEMBEDDED" | "TV"
        )
    }
    /// Its addresses go through the player script. The other profiles that depend on it also
    /// require a proof that only a real browser can produce.
    pub fn sealed(&self) -> bool {
        self.name == "TV_SAMSUNG"
    }
    pub fn embedded(&self) -> bool {
        matches!(self.name, "WEBEMBEDDED" | "TVHTML5_SIMPLY")
    }
    pub fn account(&self) -> Option<Account> {
        match self.name {
            "TV" => Some(Account::Tv),
            "ANDROID_VR" => Some(Account::Vr),
            _ => None,
        }
    }
    pub fn playable(&self) -> bool {
        self.options.playback && self.name != "MUSIC" && !self.script()
    }
    pub fn accepts(&self, raw: &str) -> bool {
        let music = raw.starts_with("ytmsearch:");
        if self.name == "MUSIC" {
            return music && self.options.searching;
        }
        if music {
            return false;
        }
        let list = raw.contains("list=");
        match self.name {
            "TV" => false,
            "TVHTML5_SIMPLY" => !list,
            "ANDROID_MUSIC" => !list || raw.contains("list=RD"),
            "WEBEMBEDDED" | "IOS_PRODUCER" | "TV_SAMSUNG" => !list && !raw.starts_with("ytsearch:"),
            _ => true,
        }
    }
}
impl Options {
    pub(super) fn profiles(&self) -> Vec<Profile> {
        let names = match &self.clients {
            Some(items) => items.iter().map(String::as_str).collect(),
            None => {
                tracing::warn!(target: LOADER,
                    "Missing \"youtube.clients\" or ClientProvider not initialised! Default clients will be used."
                );
                vec!["MUSIC", "ANDROID_VR", "WEB", "WEBEMBEDDED"]
            }
        };
        let mut profiles: Vec<Profile> = Vec::new();
        let backup = self.backup_clients.iter().map(|s| (s.as_str(), true));
        for (entry, backup) in names.into_iter().map(|s| (s, false)).chain(backup) {
            // An operator who turned playback off everywhere does not want it back.
            if backup
                && (profiles.iter().any(|p| p.name == entry)
                    || !profiles
                        .iter()
                        .any(|p| p.name != "MUSIC" && p.options.playback))
            {
                continue;
            }
            let Some(name) = NAMES.into_iter().find(|&n| n == entry) else {
                let entry = if entry.len() <= 64
                    && entry
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                {
                    entry
                } else {
                    "<redacted>"
                };
                tracing::warn!(target: "dev.lavalink.youtube.plugin.ClientProvider", "Failed to resolve {entry} into a Client");
                continue;
            };
            if name == "ANDROID" {
                tracing::warn!(target: "dev.lavalink.youtube.clients.Android",
                    "ANDROID is broken with no known fix. It is no longer advised to use this client."
                );
            }
            let options = self
                .clients
                .as_ref()
                .and_then(|_| self.client_options.get(name))
                .copied()
                .unwrap_or_default();
            profiles.push(Profile {
                name,
                options,
                counters: Counters::default(),
                availability: Availability::default(),
            });
        }
        profiles
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    pub client: Value,
    pub user: Option<Value>,
    pub root: Option<Value>,
    pub agent: Option<String>,
    pub params: Option<String>,
}
impl Identity {
    pub fn id(&self) -> &str {
        self.client["clientName"].as_str().unwrap_or_default()
    }
    pub fn body(&self) -> Value {
        let mut body = self.root.clone().unwrap_or_else(|| json!({}));
        body["context"] = json!({"client": self.client});
        if let Some(user) = &self.user {
            body["context"]["user"] = user.clone();
        }
        body
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Api {
    pub agent: String,
    pub player: String,
    pub search: String,
    pub music: String,
    pub next: String,
    pub browse: String,
    pub visitor: String,
    pub home: String,
    pub config_start: String,
    pub embed: String,
    pub embed_url: String,
    pub embed_agent: String,
    pub script_marker: String,
    pub search_params: String,
    pub music_params: String,
    pub script_seconds: u64,
    pub visitor_seconds: u64,
    pub block_bytes: u64,
    pub formats: Vec<(String, String)>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Application {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    pub scope: String,
    pub device_model: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Applications {
    pub token: String,
    pub device: String,
    pub tv: Application,
    pub vr: Application,
}
pub(super) struct Data {
    pub clients: HashMap<String, Identity>,
    pub api: Api,
    pub oauth: Applications,
}

pub(super) fn host(url: &str, expected: &str) -> bool {
    Url::parse(url).is_ok_and(|u| allowed(&u) && u.host_str() == Some(expected))
}
pub(super) fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
        && url.as_str().len() <= http::MAX_IDENTIFIER
}
fn invalid() -> TrackError {
    fail("Invalid YouTube data directory.")
}
fn file(dir: Option<&Path>, name: &str, embedded: &str) -> Result<String, TrackError> {
    let Some(dir) = dir else {
        return Ok(embedded.into());
    };
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let f = File::options()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(dir.join(name))
        .map_err(|_| invalid())?;
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return Err(invalid());
    }
    let mut s = String::new();
    f.take(65537)
        .read_to_string(&mut s)
        .map_err(|_| invalid())?;
    if s.len() > 65536 {
        return Err(invalid());
    }
    Ok(s)
}
fn parse<T: DeserializeOwned>(
    dir: Option<&Path>,
    name: &str,
    embedded: &str,
) -> Result<T, TrackError> {
    serde_json::from_str(&file(dir, name, embedded)?).map_err(|_| invalid())
}
impl Data {
    pub fn read(dir: Option<&Path>) -> Result<Self, TrackError> {
        let clients: HashMap<String, Identity> =
            parse(dir, "clients.json", include_str!("data/clients.json"))?;
        let api: Api = parse(dir, "api.json", include_str!("data/api.json"))?;
        let oauth: Applications = parse(dir, "oauth.json", include_str!("data/oauth.json"))?;
        let agent =
            |s: &str| !s.is_empty() && s.len() <= 1024 && header::HeaderValue::from_str(s).is_ok();
        if clients.len() != NAMES.len()
            || !NAMES.iter().all(|n| clients.contains_key(*n))
            || clients.values().any(|c| {
                c.id().is_empty()
                    || c.id().len() > 64
                    || !c
                        .id()
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    || c.client["clientVersion"].as_str().is_none_or(str::is_empty)
                    || c.agent.as_deref().is_some_and(|s| !agent(s))
                    || c.user.as_ref().is_some_and(|v| !v.is_object())
                    || c.root
                        .as_ref()
                        .is_some_and(|v| !v.is_object() || v.get("playbackContext").is_some())
            })
            || ![
                &api.player,
                &api.search,
                &api.browse,
                &api.next,
                &api.visitor,
            ]
            .into_iter()
            .all(|s| host(s, "youtubei.googleapis.com"))
            || ![&api.home, &api.embed, &oauth.device, &oauth.token]
                .into_iter()
                .all(|s| host(s, "www.youtube.com"))
            || !host(&api.music, "music.youtube.com")
            || !host(&api.embed_url, "google.com")
            || !agent(&api.agent)
            || !agent(&api.embed_agent)
            || api.script_marker.is_empty()
            || api.config_start.is_empty()
            || !(1..=86400).contains(&api.script_seconds)
            || !(1..=3600).contains(&api.visitor_seconds)
            || !(1..=16 << 20).contains(&api.block_bytes)
            || api.formats.is_empty()
            || api.formats.len() > 16
            || api.formats.iter().any(|(m, c)| {
                !matches!(
                    (m.as_str(), c.as_str()),
                    ("audio/webm", "opus" | "vorbis")
                        | ("video/webm", "vorbis")
                        | ("audio/mp4" | "video/mp4", "mp4a.40.2")
                )
            })
        {
            return Err(invalid());
        }
        Ok(Self {
            clients,
            api,
            oauth,
        })
    }
}
