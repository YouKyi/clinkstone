use super::*;
use http::{
    data::between,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, REFERER, USER_AGENT},
};

fn header_value(s: &str) -> Result<HeaderValue, TrackError> {
    if s.len() > 8192 {
        return Err(fail("Invalid HTTP header"));
    }
    HeaderValue::from_str(s).map_err(|_| fail("Invalid HTTP header"))
}
fn sensitive(s: &str) -> Result<HeaderValue, TrackError> {
    let mut h = header_value(s)?;
    h.set_sensitive(true);
    Ok(h)
}
fn rejected() -> TrackError {
    fail("Invalid YouTube destination")
}
pub(super) fn connection(e: TrackError) -> TrackError {
    match e.causes.first() {
        Some(c) if c.starts_with("java.net.SocketTimeoutException") => {
            fail("java.net.SocketTimeoutException: Read timed out")
        }
        Some(c) if c.starts_with("java.net.UnknownHostException") => {
            fail("java.net.UnknownHostException")
        }
        _ => fail("Connecting to the URL failed."),
    }
    .because(e.reason.unwrap_or(Reason::Network))
}

// The remote player stays text, bounded to 8 MiB before this search.
fn public_timestamp(script: &str) -> Option<&str> {
    for name in ["signatureTimestamp", "sts"] {
        for (i, _) in script.match_indices(name) {
            if i != 0
                && matches!(script.as_bytes()[i-1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'$')
            {
                continue;
            }
            let tail = script[i + name.len()..]
                .trim_start_matches(['\'', '"'])
                .trim_start();
            if let Some(value) = tail.strip_prefix(':') {
                let digits = value.trim_start();
                let n = digits
                    .bytes()
                    .take(17)
                    .take_while(u8::is_ascii_digit)
                    .count();
                if (1..=16).contains(&n) {
                    return Some(&digits[..n]);
                }
            }
        }
    }
    None
}

pub(super) fn safe_error(
    mut error: TrackError,
    authorization: Option<&str>,
    pot: Option<&str>,
) -> TrackError {
    let access = authorization.map(|s| s.split_once(' ').map_or(s, |(_, v)| v));
    if [access, pot]
        .into_iter()
        .flatten()
        .any(|token| !token.is_empty() && error.message.contains(token))
    {
        error.message = "<redacted>".to_owned();
        error.causes.clear();
    }
    error
}

pub(super) fn request(url: &str, agent: &str) -> Result<Request, TrackError> {
    let mut r = Request::get(url);
    r.cookies = false;
    r.headers.insert(USER_AGENT, header_value(agent)?);
    Ok(r)
}
impl Session {
    pub fn request(&self, url: &str) -> Result<Request, TrackError> {
        request(url, &self.data.api.agent)
    }
    pub async fn send(
        &self,
        r: Request,
        time: Option<http::Timeouts>,
    ) -> Result<Response, TrackError> {
        self.client.single(r, time).await.map_err(connection)
    }

    async fn get(
        &self,
        mut req: Request,
        allow: impl Fn(&str) -> bool,
    ) -> Result<(Response, Option<String>), TrackError> {
        let mut first = None;
        for _ in 0..=10 {
            if !allow(&req.url) {
                return Err(rejected());
            }
            let res = self.send(req, None).await?;
            let Some(url) = res.redirect().map_err(|_| rejected())? else {
                return Ok((res, first));
            };
            if first.is_none() {
                first = Some(url.clone())
            }
            req = self.request(&url)?;
        }
        Err(rejected())
    }
    async fn web(&self, req: Request) -> Result<Response, TrackError> {
        Ok(self
            .get(req, |s| config::host(s, "www.youtube.com"))
            .await?
            .0)
    }
    pub async fn watch_videos(&self, ids: &str) -> Result<String, TrackError> {
        let req = self.request(&format!(
            "https://www.youtube.com/watch_videos?video_ids={ids}"
        ))?;
        let (response, first) = self
            .get(req, |s| config::host(s, "www.youtube.com"))
            .await?;
        response.require_success("playlist response")?;
        first.ok_or_else(||suspicious("Unable to process youtube watch_videos link").caused_by(
            "java.lang.IllegalStateException: Expected youtube to redirect watch_videos link to a watch?v={id}&list={list_id} link, but it did not redirect at all"))
    }

    async fn version(&self) -> Result<Option<String>, TrackError> {
        let mut cached = self.cache.version.lock().await;
        if let Some(value) = cached.as_ref() {
            return Ok(value.clone());
        }
        let api = &self.data.api;
        let response = self.web(self.request(&api.home)?).await?;
        response.require_success("client config fetch")?;
        let page = response.bytes(4 << 20).await.map_err(connection)?;
        *cached = Some(None);
        let html = String::from_utf8_lossy(&page);
        let Some(config) = html.lines().find_map(|line| {
            let (_, rest) = line.split_once(&api.config_start)?;
            rest.rsplit_once(");").map(|(s, _)| s)
        }) else {
            tracing::warn!(target: "dev.lavalink.youtube.clients.Web", "Unable to find youtube client config in base page, html: <redacted>");
            return Ok(None);
        };
        let body: Value =
            serde_json::from_str(config).map_err(|_| fail("Invalid YouTube client config"))?;
        if body["INNERTUBE_API_KEY"].is_null() {
            return Err(fail("null"));
        }
        let version = body["INNERTUBE_CONTEXT"]["client"]["clientVersion"]
            .as_str()
            .ok_or_else(|| fail("null"))?;
        let version = (!version.is_empty() && version.len() <= 256).then(|| version.to_owned());
        *cached = Some(version.clone());
        Ok(version)
    }

    async fn visitor(&self) -> String {
        let mut cached = self.cache.visitor.lock().await;
        let now = Instant::now();
        if let Some((until, id)) = cached.as_ref()
            && now < *until
        {
            return id.clone();
        }
        let api = &self.data.api;
        let fetch = async {
            let mut r = self.request(&api.visitor)?;
            Self::payload(&mut r, self.data.clients["ANDROID"].body(), false)?;
            let res = self.send(r, None).await?;
            res.require_success("youtube visitor id")?;
            res.json(1 << 20)
                .await?
                .and_then(|v| {
                    v["responseContext"]["visitorData"]
                        .as_str()
                        .filter(|s| header_value(s).is_ok())
                        .map(str::to_owned)
                })
                .ok_or_else(|| fail("Missing visitor id"))
        };
        const TRACKER: &str = "dev.lavalink.youtube.http.YoutubeAccessTokenTracker";
        let value = match fetch.await {
            Ok(id) => {
                tracing::info!(target: TRACKER, "Updating YouTube visitor id succeeded, new one is <redacted>, next update will be after {} seconds.", api.visitor_seconds);
                id
            }
            Err(_) => {
                tracing::error!(target: TRACKER, "YouTube visitor id update failed.");
                cached.take().map(|(_, v)| v).unwrap_or_default()
            }
        };
        *cached = Some((
            now + Duration::from_secs(api.visitor_seconds),
            value.clone(),
        ));
        value
    }

    async fn headers(&self, p: &Profile, r: &mut Request) -> Result<(), TrackError> {
        if let Some(agent) = self.identity(p).agent.as_deref() {
            r.headers.insert(USER_AGENT, header_value(agent)?);
            r.headers
                .insert("x-goog-visitor-id", sensitive(&self.visitor().await)?);
        }
        if p.name == "MUSIC" {
            r.headers
                .insert(REFERER, HeaderValue::from_static("music.youtube.com"));
        }
        Ok(())
    }

    async fn timestamp(&self, p: &Profile) -> Result<String, TrackError> {
        let joined = Instant::now();
        let mut cache = self.cache.timestamp.lock().await;
        if let Some((until, stamp)) = cache.as_ref()
            && *until > joined
        {
            return stamp.clone();
        }
        let result = self.fetch_timestamp(p).await;
        // On failure, only the calls that were already waiting share this result.
        let ttl = if result.is_ok() {
            self.data.api.script_seconds
        } else {
            0
        };
        *cache = Some((Instant::now() + Duration::from_secs(ttl), result.clone()));
        result
    }
    async fn fetch_timestamp(&self, p: &Profile) -> Result<String, TrackError> {
        Ok(self.fetch_script(p).await?.1)
    }
    pub async fn fetch_script(&self, p: &Profile) -> Result<(String, String), TrackError> {
        const CIPHER: &str = "dev.lavalink.youtube.cipher.LocalSignatureCipherManager";
        let api = &self.data.api;
        let mut req = self.request(&api.embed)?;
        if p.name == "TV" {
            self.headers(p, &mut req).await?
        }
        let res = self.web(req).await?;
        res.require_success("fetch player script (embed)")?;
        let html = res.bytes(4 << 20).await.map_err(connection)?;
        let page = String::from_utf8_lossy(&html);
        let path = between(&page, &api.script_marker, "\"").ok_or_else(|| {
            let id = http::data::error_id();
            tracing::warn!(target: CIPHER, "no jsUrl found EID: {id}, html: <redacted>");
            fail(format!("no jsUrl found EID: {id}, html<redacted>"))
        })?;
        let url = if path.starts_with("//") {
            format!("https:{path}")
        } else if path.starts_with('/') {
            format!("https://www.youtube.com{path}")
        } else {
            path.to_owned()
        };
        let (response, _) = self
            .get(self.request(&url)?, |s| {
                self.options.script_hosts.iter().any(|h| config::host(s, h))
            })
            .await?;
        if !response.success() {
            return Err(fail(format!(
                "java.io.IOException: Received non-success response code {} from script url <redacted>",
                response.status
            )).because(Reason::http(response.status)));
        }
        let code = response.bytes(8 << 20).await.map_err(connection)?;
        let script = String::from_utf8(code).map_err(|_| fail("Invalid player script"))?;
        let stamp = public_timestamp(&script).map(str::to_owned).ok_or_else(|| {
            tracing::error!(target: CIPHER, "Problematic YouTube player script <redacted> detected (issue detected with script: must find timestamp). (Source version: {VERSION})");
            fail("Must find timestamp from script: <redacted>")
        })?;
        Ok((script, stamp))
    }

    pub async fn body(&self, p: &Profile) -> Result<Value, TrackError> {
        let mut body = self.identity(p).body();
        if p.name == "WEB"
            && let Some(v) = self.version().await?
        {
            body["context"]["client"]["clientVersion"] = Value::String(v);
        }
        if matches!(p.name, "WEB" | "WEBEMBEDDED") {
            let pot = self.auth.pot();
            if let (Some(t), Some(v)) = (pot.token, pot.visitor_data) {
                body["serviceIntegrityDimensions"] = json!({"poToken":t});
                body["context"]["client"]["visitorData"] = Value::String(v);
            }
        }
        Ok(body)
    }

    pub fn payload(r: &mut Request, body: Value, oauth: bool) -> Result<(), TrackError> {
        r.method = http::Method::POST;
        r.retry_on_no_response = !oauth;
        r.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static(if oauth {
                "application/json; charset=UTF-8"
            } else {
                "text/plain; charset=UTF-8"
            }),
        );
        let data = serde_json::to_vec(&body).map_err(|_| fail("Invalid JSON"))?;
        if data.len() > 128 << 10 {
            return Err(fail("Request too large"));
        }
        r.body = data.into();
        Ok(())
    }
    pub async fn post(
        &self,
        p: &Profile,
        url: &str,
        body: Value,
        context: &str,
        token: Option<&str>,
    ) -> Result<Value, TrackError> {
        let mut r = self.request(url)?;
        self.headers(p, &mut r).await?;
        if let Some(token) = token {
            r.headers.insert(AUTHORIZATION, sensitive(token)?);
        }
        Self::payload(&mut r, body, false)?;
        let api = &self.data.api;
        let time = (url == api.search || url == api.music).then(|| {
            let usual = self.client.timeouts();
            http::Timeouts {
                socket: usual.socket.max(super::SEARCH_WAIT),
                ..usual
            }
        });
        let res = self.send(r, time).await?;
        if !res.success() {
            let prefix = if context == "player api response" {
                ""
            } else {
                "java.io.IOException: "
            };
            return Err(fail(format!(
                "{prefix}Invalid status code for {context}: {}",
                res.status
            ))
            .because(Reason::http(res.status)));
        }
        if p.name != "MUSIC" {
            res.require_json_type().map_err(|e| {
                let mut msg = e
                    .causes
                    .first()
                    .and_then(|c| c.strip_prefix("java.lang.RuntimeException: "))
                    .unwrap_or("Expected JSON content type")
                    .to_owned();
                if let Some((_, suffix)) = msg.rsplit_once(" EID: ")
                    && !matches!(
                        res.header("content-type").as_deref(),
                        Some("text/html" | "text/plain" | "application/octet-stream") | None
                    )
                {
                    msg = format!("Expected JSON content type, got <redacted> EID: {suffix}");
                }
                tracing::warn!(target: "com.sedmelluq.discord.lavaplayer.tools.io.HttpClientTools", "{msg}");
                fail(msg).because(Reason::Changed)
            })?;
        }
        res.json(4 << 20)
            .await
            .map_err(|e| fail("Invalid JSON").because(e.reason.unwrap_or(Reason::Changed)))?
            .ok_or_else(|| fail("Invalid JSON").because(Reason::Changed))
    }

    pub async fn player(
        &self,
        p: &Profile,
        id: &str,
        play: bool,
        user: Option<&Value>,
    ) -> Result<Value, TrackError> {
        if !id::video_id(id) {
            return Err(suspicious(MISMATCH));
        }
        let api = &self.data.api;
        let mut first_missing = false;
        for retry in [false, true] {
            let mut body = self.body(p).await?;
            if !retry && p.account().is_none() {
                body["context"]["client"]["clientScreen"] = json!("EMBED");
                body["context"]["thirdParty"] = json!({"embedUrl":api.embed_url});
            }
            body["videoId"] = json!(id);
            body["racyCheckOk"] = json!(true);
            body["contentCheckOk"] = json!(true);
            if let Some(params) = &self.identity(p).params {
                body["params"] = json!(params);
            }
            if p.embedded() {
                let mut r = self.request(&format!("{}{id}", api.embed))?;
                r.headers
                    .insert(USER_AGENT, header_value(&api.embed_agent)?);
                if let Ok(res) = self.web(r).await
                    && let Ok(html) = res.bytes(2 << 20).await
                    && let Some(flags) = between(
                        &String::from_utf8_lossy(&html),
                        "\"encryptedHostFlags\":\"",
                        "\"",
                    )
                    && !flags.is_empty()
                    && flags.len() <= 8192
                {
                    body["playbackContext"]["contentPlaybackContext"]["encryptedHostFlags"] =
                        json!(flags);
                }
            }
            if p.script() {
                body["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"] =
                    Value::String(self.timestamp(p).await?);
            } else if p.sealed() {
                body["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"] =
                    Value::String(self.script(p).await?.stamp.clone());
            }
            let token = match p.account() {
                Some(account) => self.authorization(account, user).await,
                None => None,
            };
            let pot = body["serviceIntegrityDimensions"]["poToken"]
                .as_str()
                .map(str::to_owned);
            let v = self
                .post(
                    p,
                    &api.player,
                    body,
                    "player api response",
                    token.as_deref(),
                )
                .await?;
            let details = &v["videoDetails"];
            if (retry || play || details.is_null())
                && metadata::status(&v["playabilityStatus"], retry)
                    .map_err(|e| safe_error(e, token.as_deref(), pot.as_deref()))?
            {
                if p.embedded() {
                    return Err(fail("Loading information for video failed"));
                }
                first_missing = details.is_null();
                continue;
            }
            if first_missing || details.is_null() {
                return Err(
                    suspicious("Loading information for video failed").because(Reason::Changed)
                );
            }
            if details["videoId"] != id {
                return Err(suspicious(MISMATCH).because(Reason::Changed));
            }
            return Ok(v);
        }
        Err(suspicious("Loading information for video failed"))
    }
}

#[cfg(fuzzing)]
pub(super) fn fuzz(text: &str) {
    if let Some(stamp) = public_timestamp(text) {
        assert!((1..=16).contains(&stamp.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamp_is_data() {
        for (page, expected) in [
            ("var cfg={signatureTimestamp:20403};", Some("20403")),
            (r#"{"sts": 4096}"#, Some("4096")),
            ("const tests:123", None),
            ("sts:12345678901234567", None),
            ("sts:;for(;;){}", None),
            ("signatureTimestamp:-1", None),
        ] {
            assert_eq!(public_timestamp(page), expected);
        }
        for i in 0..=17 {
            let text = format!("sts:{}", "1".repeat(i));
            assert_eq!(public_timestamp(&text).is_some(), (1..=16).contains(&i));
        }
    }

    #[test]
    fn redact_only_secrets_in_errors() {
        for s in ["a fake-access b", "a fake-pot b"] {
            let e = safe_error(fail(s), Some("Bearer fake-access"), Some("fake-pot"));
            assert_eq!(e.message, "<redacted>");
        }
        let e = safe_error(fail("denied"), Some("Bearer abc"), Some("def"));
        assert_eq!(e.message, "denied");
    }
}
