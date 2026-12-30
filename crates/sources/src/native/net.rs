//! Opening and each stream resume follow the same rules as search.
use super::{Fault, Network, Outcome, Result, Services};
use crate::{
    HttpInput, Playback, Track,
    http::{self, HeaderMap, Method, Request, Response, header},
    stream::Fetch,
};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout_at};
use track::{Reason, Severity, TrackError};

#[derive(Deserialize)]
struct Query {
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    method: Option<String>,
    body: Option<String>,
    #[serde(default, rename = "reportSize")]
    report_size: bool,
}

fn fields(headers: BTreeMap<String, String>) -> Result<HeaderMap> {
    if headers.len() > 16 {
        return Err(Fault);
    }
    let mut result = HeaderMap::new();
    for (name, value) in headers {
        if name.len() > 64 || value.len() > 4096 {
            return Err(Fault);
        }
        let name = header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| Fault)?;
        if !matches!(
            name.as_str(),
            "accept"
                | "accept-language"
                | "authorization"
                | "content-type"
                | "cookie"
                | "origin"
                | "referer"
                | "user-agent"
        ) && !name.as_str().starts_with("x-")
        {
            return Err(Fault);
        }
        if result
            .insert(name, value.parse().map_err(|_| Fault)?)
            .is_some()
        {
            return Err(Fault);
        }
    }
    Ok(result)
}

fn denied() -> TrackError {
    TrackError::new(Severity::Common, "Not a valid URL.").because(Reason::Denied)
}

pub(super) fn redirect_headers(headers: &mut HeaderMap) {
    headers.retain(|name, _| {
        matches!(
            name.as_str(),
            "range" | "accept" | "user-agent" | "accept-language"
        )
    });
}

pub(super) async fn receive(
    deadline: Instant,
    response: impl Future<Output = Outcome<(i32, Vec<u8>)>>,
) -> Result<(i32, Vec<u8>)> {
    let limit = deadline.min(Instant::now() + Duration::from_secs(5));
    let result = timeout_at(limit, response).await;
    // At the end of the call there is no time left to return −1 to the module.
    if Instant::now() >= deadline {
        return Err(Network);
    }
    match result {
        Ok(Ok(reply)) => Ok(reply),
        _ => Ok((-1, Vec::new())),
    }
}

impl Services {
    fn check(&self, raw: &str) -> Result<url::Url> {
        let url = http::parse_url(raw).map_err(|_| Fault)?;
        if !self.manifest.permits(&url) {
            return Err(Fault);
        }
        Ok(url)
    }

    async fn request(&self, mut req: Request) -> std::result::Result<Response, TrackError> {
        req.cookies = false;
        for _ in 0..=5 {
            let from = self.check(&req.url).map_err(|_| denied())?;
            let res = self.client.without_redirects(req.clone()).await?;
            let next = if res.status == 308 {
                res.header("location")
                    .map(|loc| http::resolve(&req.url, &loc))
                    .transpose()?
            } else {
                res.redirect()?
            };
            let Some(next) = next else { return Ok(res) };
            let to = self.check(&next).map_err(|_| denied())?;
            if from.scheme() == "https" && to.scheme() != "https" {
                return Err(denied());
            }
            if res.status == 303 || (req.method == Method::POST && matches!(res.status, 301 | 302))
            {
                req.method = Method::GET;
                req.body = http::Bytes::new();
                req.headers.remove(header::CONTENT_TYPE);
            }
            if from.origin() != to.origin() {
                if !req.body.is_empty() {
                    return Err(denied());
                }
                redirect_headers(&mut req.headers);
            }
            req.url = next;
        }
        Err(denied())
    }

    pub(super) async fn http(&self, message: &[u8], deadline: Instant) -> Result<(i32, Vec<u8>)> {
        if message.len() > 64 << 10 {
            return Err(Fault);
        }
        let q: Query = serde_json::from_slice(message).map_err(|_| Fault)?;
        self.check(&q.url)?;
        let mut req = Request::get(q.url);
        req.headers = fields(q.headers)?;
        match q.method.as_deref().unwrap_or("GET") {
            "POST" => {
                req.method = Method::POST;
                req.body = q.body.unwrap_or_default().into();
            }
            "GET" if q.body.is_none() => (),
            _ => return Err(Fault),
        }
        receive(deadline, async {
            let res = self.request(req).await?;
            let status = i32::from(res.status);
            match res.bytes(super::wire::MESSAGE).await {
                Ok(body) => Ok((status, body)),
                // Old modules expect −1 when the response exceeds the cap.
                Err(e) if q.report_size && e.causes == http::too_large().causes => {
                    Ok((413, Vec::new()))
                }
                Err(e) => Err(e),
            }
        })
        .await
    }

    pub(super) fn audio(
        self: &Arc<Self>,
        url: String,
        headers: BTreeMap<String, String>,
        format: Option<String>,
    ) -> Result<Audio> {
        self.check(&url)?;
        if let Some(fmt) = format.as_deref()
            && !matches!(
                fmt,
                "wav"
                    | "mp3"
                    | "mp4"
                    | "flac"
                    | "ogg"
                    | "matroska/webm"
                    | "adts"
                    | "mpegts-adts"
                    | "hls"
            )
        {
            return Err(Fault);
        }
        Ok(Audio {
            site: self.clone(),
            url,
            headers: fields(headers)?,
            format,
        })
    }
}

#[derive(Clone)]
pub(super) struct Audio {
    site: Arc<Services>,
    url: String,
    headers: HeaderMap,
    format: Option<String>,
}

impl Fetch for Audio {
    const PLUGIN_HLS: bool = true;
    fn client(&self) -> &crate::http::Client {
        &self.site.client
    }
    async fn fetch(&self, mut req: Request) -> std::result::Result<Response, TrackError> {
        let mut headers = self.headers.clone();
        if req.url != self.url {
            let from = self.site.check(&self.url).map_err(|_| denied())?;
            let to = self.site.check(&req.url).map_err(|_| denied())?;
            if from.scheme() == "https" && to.scheme() != "https" {
                return Err(denied());
            }
            if from.origin() != to.origin() {
                redirect_headers(&mut headers);
            }
        }
        req.headers.extend(headers);
        self.site.request(req).await
    }
}

impl Audio {
    pub(super) fn play(
        &self,
        on: &Playback,
        track: &Track,
        buffer: u64,
    ) -> std::result::Result<Box<dyn media::Reader>, TrackError> {
        if self.format.as_deref() == Some("hls") {
            let segments = on.wait(crate::hls::Segments::new(
                self.clone(),
                self.url.clone(),
                true,
            ))?;
            return crate::hls::open(HttpInput::from_source(on, segments, buffer));
        }
        let response = on.wait(self.fetch(Request::get(&self.url)))?;
        if !response.success() {
            return Err(
                TrackError::new(Severity::Common, "That URL is not playable.")
                    .because(Reason::http(response.status)),
            );
        }
        let mut stream = HttpInput::http(
            on,
            self.clone(),
            &self.url,
            response,
            buffer,
            track.info.length,
        );
        let format = match self.format.as_deref() {
            Some(fmt) => fmt,
            None => {
                let hints = media::Hints {
                    identifier: &self.url,
                    ..Default::default()
                };
                let media::Detection::Track { probe, .. } = media::detect(&mut stream, hints)?
                else {
                    return Err(denied());
                };
                std::io::Seek::rewind(&mut stream).map_err(|_| denied())?;
                probe
            }
        };
        media::open(format, stream)
    }
}
