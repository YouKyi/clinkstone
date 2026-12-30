//! Twitch, metadata and renewal of the live stream.
use super::{
    http::{Bytes, Client, HeaderMap, Method, Request, Response, data, header},
    sites::*,
    *,
};
use serde_json::Value;
use tokio::{
    sync::Mutex,
    time::{Duration, Instant},
};

const META: &str = r#"{"operationName":"StreamMetadata","variables":{"channelLogin":"%s"},"extensions":{"persistedQuery":{"version":1,"sha256Hash":"ad022ca32220d5523d03a23cbcb5beaa1e0999889c1f8f78f9f2520dafb5cae6"}}}"#;
const TOKEN: &str = r#"{"operationName":"PlaybackAccessToken_Template","query":"query PlaybackAccessToken_Template($login: String!,$isLive:Boolean!,$vodID:ID!,$isVod:Boolean!,$playerType:String!){streamPlaybackAccessToken(channelName:$login,params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:$playerType})@include(if:$isLive){value signature __typename}videoPlaybackAccessToken(id:$vodID,params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:$playerType})@include(if:$isVod){value signature __typename}}","variables":{"isLive":true,"login":"%s","isVod":false,"vodID":"","playerType":"site"}}"#;

pub fn new(client: Client, frame_buffer_duration_ms: u64) -> Box<dyn Source> {
    Box::new(Twitch {
        client,
        duration: frame_buffer_duration_ms,
        keys: Mutex::default(),
    })
}

struct Twitch {
    client: Client,
    duration: u64,
    keys: Mutex<Option<HeaderMap>>,
}

fn channel(url: &str) -> Option<String> {
    let (host, name) = url.strip_prefix("https://")?.split_once('/')?;
    if !matches!(
        host,
        "twitch.tv" | "www.twitch.tv" | "m.twitch.tv" | "go.twitch.tv"
    ) || name.is_empty()
        || name.contains('/')
    {
        return None;
    }
    Some(name.to_lowercase())
}

fn keys(html: &str, cookies: &HeaderMap) -> Result<HeaderMap, TrackError> {
    let client = data::between(html, "clientId=\"", "\"");
    let device = cookies
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|s| data::between(s.to_str().ok()?, "unique_id=", ";"))
        .next_back();
    let mut keys = HeaderMap::new();
    for (name, value) in [("client-id", client), ("x-device-id", device)] {
        let mut v = header::HeaderValue::from_str(value.unwrap_or_default())
            .map_err(|_| fault("java.io.IOException"))?;
        v.set_sensitive(true);
        keys.insert(name, v);
    }
    Ok(keys)
}

impl Twitch {
    async fn home(&self) -> Result<HeaderMap, TrackError> {
        let mut req = Request::get("https://www.twitch.tv");
        req.headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("text/html"),
        );
        let mut r = self.client.request(req).await?;
        r.require_success("twitch main page")?;
        let headers = std::mem::take(&mut r.headers);
        keys(
            &String::from_utf8_lossy(&r.bytes(MAX_PAGE).await?),
            &headers,
        )
    }

    async fn headers(&self) -> Result<HeaderMap, TrackError> {
        let mut keys = self.keys.lock().await;
        if let Some(keys) = keys.as_ref() {
            return Ok(keys.clone());
        }
        let current = self
            .home()
            .await
            .map_err(|e| context(e, Severity::Suspicious, "Loading Twitch main page failed."))?;
        if !current["client-id"].is_empty() {
            *keys = Some(current.clone());
        }
        Ok(current)
    }
}

async fn gql(
    client: &Client,
    headers: &HeaderMap,
    name: &str,
    payload: &str,
) -> Result<Option<Value>, TrackError> {
    let mut req = Request::get("https://gql.twitch.tv/gql");
    req.method = Method::POST;
    req.headers.clone_from(headers);
    req.headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=ISO-8859-1"),
    );
    // The name comes from the client: it remains a JSON string, whatever it contains.
    req.body = latin1(&payload.replace("\"%s\"", &Value::from(name).to_string()));
    let error = |e| {
        context(
            e,
            Severity::Suspicious,
            if payload == META {
                "Loading Twitch channel information failed."
            } else {
                "Loading Twitch channel access token failed."
            },
        )
    };
    let r = client.request(req).await.map_err(error)?;
    if !r.success() {
        return r.json(MAX_PAGE).await;
    }
    json(&r.bytes(MAX_PAGE).await.map_err(error)?)
        .map(Some)
        .map_err(error)
}

fn metadata(id: &str, name: String, v: &Value) -> Item {
    let user = &v["data"]["user"];
    if user["stream"]["type"].is_null() {
        return Item::Result(LoadResult::Empty);
    }
    let Some(title) = data::text(&user["lastBroadcast"]["title"]) else {
        return null_text();
    };
    Item::Result(LoadResult::Track(track(
        "twitch",
        TrackInfo {
            title,
            identifier: id.into(),
            artwork_url: Some(format!(
                "https://static-cdn.jtvnw.net/previews-ttv/live_user_{name}-440x248.jpg"
            )),
            author: name,
            uri: Some(id.into()),
            isrc: None,
            is_stream: true,
            length: UNKNOWN_LENGTH,
        },
    )))
}

impl Source for Twitch {
    fn public_stream(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "twitch"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(async move {
            let Some(name) = channel(&r.identifier) else {
                return Ok(None);
            };
            let keys = self.headers().await?;
            let v = gql(&self.client, &keys, &name, META).await?.ok_or_else(|| {
                fault(r#"java.lang.NullPointerException: Cannot invoke "com.sedmelluq.discord.lavaplayer.tools.JsonBrowser.get(String)" because the return value of "com.sedmelluq.discord.lavaplayer.source.twitch.TwitchStreamAudioSourceManager.fetchStreamChannelInfo(String)" is null"#)
            })?;
            Ok(Some(metadata(&r.identifier, name, &v)))
        })
    }

    fn open(&self, t: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        let name = channel(&t.info.identifier)
            .ok_or_else(|| playing("java.lang.IllegalArgumentException: Invalid track"))?;
        let mut live = hls::Live::new(self.client.clone(), String::new());
        live.segment_headers = on.wait(self.headers())?;
        let channel = Channel {
            client: self.client.clone(),
            live,
            name,
            renew: Instant::now(),
        };
        let parts = hls::Segments::from_playlist(channel, Bytes::new());
        hls::open(HttpInput::from_source(on, parts, self.duration))
    }
}

fn master(name: &str, v: &Value) -> Result<(String, i64), TrackError> {
    let token = &v["data"]["streamPlaybackAccessToken"];
    let raw = token["value"]
        .as_str()
        .ok_or_else(|| hls::decoding("java.lang.NullPointerException"))?;
    let signature = token["signature"].as_str().unwrap_or_default();
    // Only the expiry is read as JSON. The signature covers the bytes received.
    let parsed = json(raw.as_bytes())
        .map_err(|e| hls::decoding(e.causes.into_iter().next().unwrap_or_default()))?;
    let expires = data::number(&parsed["expires"], 0).saturating_mul(1000);
    let params = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("token", raw)
        .append_pair("sig", signature)
        .append_pair("allow_source", "true")
        .append_pair("allow_spectre", "true")
        .append_pair("allow_audio_only", "true")
        .append_pair("player_backend", "html5")
        .append_pair("expgroup", "regular")
        .finish();
    Ok((
        format!("https://usher.ttvnw.net/api/channel/hls/{name}.m3u8?{params}"),
        expires,
    ))
}

fn quality(body: &str) -> Result<(&str, i64), TrackError> {
    let mut server = None;
    let mut pending = false;
    let mut selected = None;
    for line in hls::lines(body) {
        if let Some(args) = line.strip_prefix("#EXT-X-TWITCH-INFO:") {
            server = hls::attribute(args, "SERVER-TIME");
        } else if let Some(args) = line
            .strip_prefix("#EXT-X-STREAM-INF:")
            .or_else(|| line.strip_prefix("#EXTINF:"))
        {
            pending = hls::attribute(args, "VIDEO").is_some();
        } else if !line.starts_with('#') && pending {
            selected = Some(line);
            pending = false;
        }
    }
    let time = server
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite())
        .ok_or_else(|| {
            hls::decoding(
                "java.lang.IllegalStateException: Required server time information not available.",
            )
        })?;
    let url = selected.ok_or_else(|| {
        hls::decoding("java.lang.IllegalStateException: No streams available on channel.")
    })?;
    Ok((url, (time * 1000.0) as i64))
}

struct Channel {
    client: Client,
    live: hls::Live,
    name: String,
    renew: Instant,
}

impl hls::Playlist for Channel {
    const MPEG_TS: bool = true;
    fn client(&self) -> &Client {
        &self.client
    }
    async fn fetch(&self, req: Request) -> Result<Response, http::Failure> {
        self.live.fetch(req).await
    }
    async fn advance(&mut self, fresh: bool) -> Result<Option<String>, http::Failure> {
        if Instant::now() >= self.renew {
            let v = gql(&self.client, &self.live.segment_headers, &self.name, TOKEN).await?.ok_or_else(|| {
                hls::decoding(r#"java.lang.NullPointerException: Cannot invoke "com.sedmelluq.discord.lavaplayer.tools.JsonBrowser.get(String)" because "tokenJson" is null"#)
            })?;
            let (master, expires) = master(&self.name, &v)?;
            let response = self.client.hls(&master).await.map_err(hls::as_list_error)?;
            let (_, body) = hls::list(response, "channel streams list").await?;
            let (url, time) = quality(&body)?;
            self.live.url = url.to_owned();
            let remaining = expires.saturating_sub(time).saturating_sub(5000).max(0);
            self.renew = Instant::now()
                .checked_add(Duration::from_millis(remaining as u64))
                .ok_or_else(|| {
                    hls::decoding("java.lang.IllegalArgumentException: Invalid expiration")
                })?;
        }
        self.live.advance(fresh).await
    }
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(kind: u8, text: &str) {
    match kind % 4 {
        0 => {
            let _ = channel(text);
        }
        1 => {
            let _ = keys(text, &HeaderMap::new());
        }
        2 => {
            let _ = quality(text);
        }
        _ => {
            if let Ok(v) = json(text.as_bytes()) {
                let _ = metadata("https://twitch.tv/a", "a".into(), &v);
                let _ = master("a", &v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages() {
        for u in [
            "http://twitch.tv/c",
            "https://twitchXtv/c",
            "https://twitch.tv.example/c",
            "https://twitch.tv/c/",
            "https://on/soundcloud.com/abc",
        ] {
            assert!(channel(u).is_none());
        }
        mutate(r#"clientId="x""#, |s| {
            let _ = keys(s, &HeaderMap::new());
        });
        mutate(
            r#"{"data":{"user":{"stream":{"type":"live"}},"streamPlaybackAccessToken":{"value":"{\"expires\":1}"}}}"#,
            |s| {
                if let Ok(v) = json(s.as_bytes()) {
                    metadata("id", String::new(), &v);
                    let _ = master("c", &v);
                }
            },
        );
        mutate(
            "#EXT-X-TWITCH-INFO:SERVER-TIME=\"5.1\"\n#EXT-X-STREAM-INF:VIDEO=\"low\"\nhttps://c",
            |s| {
                let _ = quality(s);
            },
        );
    }
}
