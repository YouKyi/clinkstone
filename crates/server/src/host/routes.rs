use super::*;
use crate::{
    App,
    api::{self, Fault, Reply},
};
use hyper::{Request, body::Incoming};
use track::CodecError;

fn unavailable() -> Fault {
    Fault::new(503, "Plugin host unavailable")
}

pub struct Resolved {
    pub track: Track,
    pub data: Option<Box<Value>>,
}
impl From<Track> for Resolved {
    fn from(track: Track) -> Self {
        Self { track, data: None }
    }
}

impl App {
    pub async fn decode(&self, s: &str) -> api::Result<Resolved> {
        match self.audio.sources.decode(s) {
            Ok(t) => Ok(t.into()),
            Err(CodecError::MissingSource) => {
                let host = self.host.as_ref().ok_or(CodecError::MissingSource)?;
                let t = Track::decode(s)?;
                if !host.supports(&t)
                    || self
                        .audio
                        .sources
                        .active()
                        .any(|a| a.name() == t.source_name)
                        && t.probe_info().is_ok()
                {
                    return Err(CodecError::MissingSource.into());
                }
                let data = self.plugin_query("decodetrack", "encodedTrack", s).await?;
                if data["encoded"] != s {
                    return Err(unavailable());
                }
                host.track(data)
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn plugin_query(&self, route: &str, key: &str, value: &str) -> api::Result<Value> {
        let host = self.host.as_ref().ok_or_else(unavailable)?;
        if value.contains(&self.config.password) || value.len() > 64 * 1024 {
            return Err(Fault::bad());
        }
        let q = url::form_urlencoded::Serializer::new(String::new())
            .append_pair(key, value)
            .finish();
        let path = format!("/v4/{route}?{q}");
        let (status, _, bytes) = host
            .send(
                Method::GET,
                &path,
                None,
                Bytes::new(),
                route == "loadtracks",
            )
            .await
            .map_err(|_| unavailable())?;
        if status != 200 {
            return Err(if status == 400 {
                Fault::bad()
            } else {
                unavailable()
            });
        }
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }

    pub async fn host_load(
        &self,
        id: &str,
        native: &Result<sources::LoadResult, TrackError>,
    ) -> api::Result<Option<Value>> {
        let Some(host) = &self.host else {
            return Ok(None);
        };
        match native {
            Ok(sources::LoadResult::Empty) => (),
            Err(e)
                if self.config.fallback
                    && e.source.as_ref().is_some_and(|s| host.sources.contains(s)) =>
            {
                tracing::warn!(target: "lavalink.server.PluginHost",
                    "Java fallback after native loading failed ({:?}) for {:?}", e.reason, e.source);
            }
            _ => return Ok(None),
        }
        let result = self.plugin_load(id).await;
        if native.is_err()
            && !matches!(&result, Ok(v) if matches!(v["loadType"].as_str(), Some("track" | "playlist" | "search")))
        {
            return Ok(None);
        }
        result.map(Some)
    }

    async fn plugin_load(&self, id: &str) -> api::Result<Value> {
        let host = self.host.as_ref().ok_or_else(unavailable)?;
        let value = self.plugin_query("loadtracks", "identifier", id).await?;
        let data = &value["data"];
        let valid = match value["loadType"].as_str() {
            Some("empty") => true,
            Some("error") => data["severity"].is_string() && data["message"].is_string(),
            Some("track") => host.validate(data).is_ok(),
            Some("playlist" | "search") => {
                let list = if value["loadType"] == "playlist" {
                    &data["tracks"]
                } else {
                    data
                };
                list.as_array()
                    .is_some_and(|a| a.iter().all(|t| host.validate(t).is_ok()))
            }
            _ => false,
        };
        if !valid {
            return Err(unavailable());
        }
        Ok(value)
    }
}

impl Host {
    pub fn handles(&self, track: &Track, external: bool, filters: &Value) -> bool {
        if self.supports(track) {
            return external || self.all() || filters.as_object().is_some_and(|f| !f.is_empty());
        }
        if let Some(filters) = filters.as_object().filter(|f| !f.is_empty()) {
            for name in filters.keys() {
                tracing::warn!(
                    "Host filter {name:?} ignored for native source {:?}",
                    track.source_name
                );
            }
        } else if self.all() {
            tracing::warn!(
                "allPlayers ignored for native source {:?}",
                track.source_name
            );
        }
        false
    }

    pub fn supports(&self, track: &Track) -> bool {
        self.sources.contains(&track.source_name)
    }
    pub fn filter(&self, name: &str) -> bool {
        self.filters.iter().any(|n| n == name)
    }
    fn validate(&self, data: &Value) -> api::Result<Track> {
        let t = Track::decode(data["encoded"].as_str().ok_or_else(unavailable)?)
            .map_err(|_| unavailable())?;
        let info = &data["info"];
        if !self.supports(&t)
            || info["sourceName"] != t.source_name
            || info["identifier"] != t.info.identifier
            || !info["isSeekable"].is_boolean()
            || !data["pluginInfo"].is_object()
        {
            return Err(unavailable());
        }
        Ok(t)
    }
    pub fn track(&self, data: Value) -> api::Result<Resolved> {
        let track = self.validate(&data)?;
        Ok(Resolved {
            track,
            data: Some(Box::new(data)),
        })
    }

    pub async fn relay(&self, app: &App, req: Request<Incoming>) -> api::Result<Reply> {
        let path = req.uri().path();
        let q = req.uri().query().unwrap_or_default();
        let password = &app.config.password;
        let mime = req.headers().get(header::CONTENT_TYPE).cloned();
        if q.contains(password)
            || path.contains("//")
            || !path.starts_with('/')
            || path.contains(password)
            || url::form_urlencoded::parse(q.as_bytes())
                .any(|(k, v)| k.contains(password) || v.contains(password))
            || mime
                .as_ref()
                .is_some_and(|m| m.to_str().map_or(true, |s| s.contains(password)))
        {
            return Err(Fault::bad());
        }
        let parts = path[1..]
            .split('/')
            .map(|raw| {
                let segment = percent_encoding::percent_decode_str(raw)
                    .decode_utf8()
                    .map_err(|_| Fault::bad())?;
                if matches!(segment.as_ref(), "." | "..")
                    || segment.contains(['/', '\\', ';', '%'])
                    || segment.chars().any(char::is_control)
                    || segment.contains(password)
                {
                    return Err(Fault::bad());
                }
                Ok(segment)
            })
            .collect::<api::Result<Vec<_>>>()?;
        if parts[0] == "bridge" {
            return Err(Fault::new(404, "Not Found"));
        }
        if self.bridge.borrow().is_none() {
            return Err(unavailable());
        }
        let mut target = path.to_owned();
        let mut _access = None;
        if parts[0] == "v4" && parts.get(1).is_some_and(|p| p == "sessions") {
            let id = parts.get(2).ok_or_else(Fault::bad)?;
            let session = app
                .sessions
                .active(id, |s| s.host.clone().ok_or_else(unavailable))?;
            let remote = session.remote().await.map_err(|_| unavailable())?;
            if parts.get(3).is_some_and(|p| p == "players") {
                let guild = parts
                    .get(4)
                    .and_then(|p| p.parse().ok())
                    .ok_or_else(Fault::bad)?;
                if parts.len() == 5 {
                    return Err(Fault::bad());
                }
                _access = Some(remote.enter(guild).await.map_err(|_| unavailable())?);
            }
            // Keep the exact writing of the JAR's segments and parameters.
            let mut raw = path.splitn(5, '/');
            let tail = raw.nth(4).ok_or_else(Fault::bad)?;
            let end = path.len() - tail.len() - 1;
            let begin = path[..end].rfind('/').ok_or_else(Fault::bad)? + 1;
            target.replace_range(begin..end, &remote.id);
        }
        if !q.is_empty() {
            target.push('?');
            target.push_str(q);
        }
        let method = req.method().clone();
        let (body, _permit) = api::raw(req).await?;
        if body
            .windows(password.len())
            .any(|s| s == password.as_bytes())
        {
            return Err(Fault::bad());
        }
        let (code, headers, data) = self
            .send(method, &target, mime, body.into(), true)
            .await
            .map_err(|_| unavailable())?;
        let mut reply = api::reply(code, "application/octet-stream", data.into());
        // The HTTP client has already decompressed the body. No cookies or authentication from the JVM.
        let auth = self.auth();
        for (name, value) in &headers {
            if (matches!(
                name.as_str(),
                "content-type"
                    | "content-language"
                    | "content-disposition"
                    | "cache-control"
                    | "etag"
                    | "last-modified"
                    | "retry-after"
                    | "allow"
                    | "location"
            ) || name.as_str().starts_with("x-"))
                && !value
                    .as_bytes()
                    .windows(auth.as_bytes().len())
                    .any(|s| s == auth.as_bytes())
            {
                reply.headers_mut().insert(name, value.clone());
            }
        }
        Ok(reply)
    }
}
