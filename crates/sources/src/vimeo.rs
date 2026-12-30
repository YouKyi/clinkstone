//! Vimeo, progressive MP4 or HLS audio list.
use super::{
    http::{Client, Request, data, header},
    sites::*,
    *,
};
use serde_json::Value;

pub fn new(client: Client, frame_buffer_duration_ms: u64) -> Box<dyn Source> {
    Box::new(Vimeo {
        client,
        duration: frame_buffer_duration_ms,
    })
}

struct Vimeo {
    client: Client,
    duration: u64,
}

fn identifier(url: &str) -> Option<&str> {
    let id = url
        .strip_prefix("https://vimeo.com/")
        .or_else(|| url.strip_prefix("http://vimeo.com/"))?
        .split('?')
        .next()?;
    (!id.is_empty() && id.bytes().all(|c| c.is_ascii_digit())).then_some(id)
}

fn metadata(id: &str, v: &Value) -> Result<Item, TrackError> {
    let length = data::seconds_to_ms(data::number(&v["duration"], UNKNOWN_LENGTH))
        .map_err(|e| fault(format!("java.lang.RuntimeException: {e}")))?;
    let Some(title) = data::text(&v["name"]) else {
        return Ok(null_text());
    };
    Ok(Item::Result(LoadResult::Track(track(
        "vimeo",
        TrackInfo {
            title,
            author: data::text(&v["uploader"]["name"]).unwrap_or_else(|| "Unknown artist".into()),
            identifier: id.into(),
            length,
            is_stream: false,
            uri: Some(format!("https://vimeo.com/{id}")),
            artwork_url: data::text(&v["pictures"]["base_link"]),
            isrc: None,
        },
    ))))
}

fn format(v: &Value) -> Result<(String, bool), TrackError> {
    let files = &v["request"]["files"];
    if let Some(url) = data::text(&files["progressive"][0]["url"]) {
        return Ok((url, false));
    }
    let hls = &files["hls"];
    if let Some(cdn) = hls["default_cdn"].as_str()
        && let Some(url) = data::text(&hls["cdns"][cdn]["url"])
    {
        return Ok((url, true));
    }
    Err(playing("java.lang.RuntimeException: No supported formats"))
}

fn audio(master: &str, body: &str) -> Result<String, TrackError> {
    let mut uri = hls::lines(body)
        .filter_map(|s| s.strip_prefix("#EXT-X-MEDIA:"))
        .find(|args| hls::attribute(args, "TYPE") == Some("AUDIO"))
        .and_then(|args| hls::attribute(args, "URI"))
        .ok_or_else(|| {
            TrackError::new(Severity::Suspicious, "Failed to find audio playlist URL.")
                .caused_by("java.lang.IllegalStateException: Valid audio directive was not found")
        })?;
    // SRC-187 appends even an absolute URI to the master's path.
    let mut base = master.rsplit_once('/').map_or(master, |p| p.0);
    while let Some(rest) = uri.strip_prefix("../") {
        base = base
            .rsplit_once('/')
            .filter(|p| p.0.contains("://"))
            .map_or(base, |p| p.0);
        uri = rest;
    }
    Ok(format!(
        "{}/{}",
        base,
        uri.trim_start_matches('/').replace("//", "/")
    ))
}

impl Vimeo {
    async fn get(&self, request: Request, what: &str) -> Result<Value, TrackError> {
        let r = self.client.request(request).await?;
        r.require_success(what)?;
        json(&r.bytes(MAX_PAGE).await?)
    }

    async fn video(&self, id: &str) -> Result<Value, TrackError> {
        let viewer = self
            .get(Request::get("https://vimeo.com/_next/viewer"), "fetch jwt")
            .await?;
        let jwt = data::text(&viewer["jwt"]).unwrap_or_else(|| "null".into());
        let mut r = Request::get(format!(
            "https://api.vimeo.com/videos/{}?fields=config_url%2Cname%2Cuploader.name%2Cduration%2Cpictures",
            id.replace("//", "/")
        ));
        r.headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/json"),
        );
        let mut auth = header::HeaderValue::from_str(&format!("jwt {jwt}"))
            .map_err(|_| fault("java.io.IOException"))?;
        auth.set_sensitive(true);
        r.headers.insert(header::AUTHORIZATION, auth);
        self.get(r, "fetch video api").await
    }

    async fn playlist(&self, url: &str) -> Result<hls::Segments<hls::Live>, TrackError> {
        let response = self
            .client
            .request(Request::get(url))
            .await
            .map_err(playback)?;
        if !response.success() {
            return Err(TrackError::new(Severity::Suspicious,"Server responded with an error.")
                .caused_by(format!("java.lang.IllegalStateException: Response code for track access info is {}",response.status)));
        }
        let bytes = response.bytes(1 << 20).await.map_err(playback)?;
        let url = audio(url, &String::from_utf8_lossy(&bytes))?;
        hls::Segments::new(self.client.clone(), url, false).await
    }
}

impl Source for Vimeo {
    fn name(&self) -> &str {
        "vimeo"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(async move {
            let Some(id) = identifier(&r.identifier) else {
                return Ok(None);
            };
            let v = self.video(id).await.map_err(|e| {
                context(
                    e,
                    Severity::Suspicious,
                    "Loading Vimeo track information failed.",
                )
            })?;
            metadata(id, &v).map(Some)
        })
    }

    fn open(&self, t: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        let video = on.wait(self.video(&t.info.identifier)).map_err(playback)?;
        let config = data::text(&video["config_url"])
            .ok_or_else(|| playing("java.lang.NullPointerException"))?;
        let v = on
            .wait(self.get(Request::get(config), "fetch playback formats"))
            .map_err(playback)?;
        let (url, hls) = format(&v)?;
        if hls {
            let parts = on.wait(self.playlist(&url))?;
            hls::open(HttpInput::from_source(on, parts, self.duration))
        } else {
            media::open(
                "mp4",
                HttpInput::open(on, self.client.clone(), &url, self.duration, t.info.length)?,
            )
        }
    }
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(kind: u8, text: &str) {
    match kind % 3 {
        0 => {
            let _ = identifier(text);
        }
        1 => {
            let _ = audio("https://cdn.example.invalid/a/b", text);
        }
        _ => {
            if let Ok(v) = json(text.as_bytes()) {
                let _ = metadata("1", &v);
                let _ = format(&v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages() {
        assert_eq!(identifier("http://vimeo.com/42?a"), Some("42"));
        for url in [
            "https://vimeo.com.e/42",
            "https://vimeoXcom/42",
            "https://user@vimeo.com/42",
            "https://vimeo.com/42/",
        ] {
            assert!(identifier(url).is_none());
        }
        mutate(
            r#"{"name":"ab","duration":9,"request":{"files":{"progressive":[{"url":"u"}]}}}"#,
            |s| {
                if let Ok(v) = json(s.as_bytes()) {
                    let _ = metadata("1", &v);
                    let _ = format(&v);
                }
            },
        );
        mutate(
            r#"#EXT-X-MEDIA:GROUP-ID="lo,fi",TYPE=AUDIO,URI="../music.m3u8""#,
            |s| {
                let _ = audio("https://cdn/a/b", s);
            },
        );
    }
}
