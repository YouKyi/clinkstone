use super::*;
use crate::{
    http::{Method, Request, Response, header, parse_url},
    stream::Fetch,
};
use tokio::time::{Duration, Instant};
use url::Url;

const SITE: &str = "https://soundcloud.com";
const AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/76.0.3809.100 Safari/537.36";
const RETRY: Duration = Duration::from_secs(60);
const REFRESH: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub(super) struct ClientId {
    value: Option<String>,
    last: Option<(Instant, bool)>,
}

fn script(page: &str) -> Option<&str> {
    page.match_indices("https://")
        .filter_map(|(start, _)| {
            let s = &page[start + 8..];
            let host = s
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                .count();
            let name = s[host..].strip_prefix("/assets/")?;
            let n = name
                .bytes()
                .take_while(|c| matches!(c, b'0'..=b'9'|b'a'..=b'f'|b'-'))
                .count();
            (host != 0 && n != 0 && name[n..].starts_with(".js"))
                .then(|| &page[start..start + 8 + host + 8 + n + 3])
        })
        .take(9)
        .last()
}

fn extract(js: &str) -> Option<&str> {
    const PREFIX: &str = "client_id:\"";
    js.match_indices(PREFIX).find_map(|(i, _)| {
        if i == 0 || js.as_bytes()[i - 1] == b'_' {
            return None;
        }
        let rest = &js[i + PREFIX.len()..];
        let n = rest.bytes().take_while(|&b| slug_byte(b)).count();
        (n > 0 && n <= 1024 && rest[n..].starts_with('"')).then(|| &rest[..n])
    })
}

fn agent(req: &mut Request) {
    req.headers
        .insert(header::USER_AGENT, header::HeaderValue::from_static(AGENT));
}

impl SoundCloud {
    async fn page(&self, url: &str, context: &str) -> Result<String> {
        let mut req = Request::get(url);
        agent(&mut req);
        let r = self.client.request(req).await?;
        r.require_success(context)?;
        Ok(String::from_utf8_lossy(&r.bytes(MAX_PAGE).await?).into_owned())
    }
    async fn discover(&self) -> Result<String> {
        let page = self.page(SITE, "main page response").await?;
        let script = script(&page).ok_or_else(|| fault("java.lang.IllegalStateException: Could not find application script from main page."))?;
        let js = self.page(script, "application script response").await?;
        extract(&js).map(str::to_owned).ok_or_else(|| fault("java.lang.IllegalStateException: Could not find client ID from application script."))
    }
    async fn client_id(&self, unauthorized: bool) -> Option<String> {
        let mut id = self.id.lock().await;
        let due = match id.last {
            None => true,
            Some((time, false)) => time.elapsed() >= RETRY,
            Some((time, true)) => unauthorized && time.elapsed() >= REFRESH,
        };
        if due {
            let now = Instant::now();
            let update = self.discover().await;
            id.last = Some((now, update.is_ok()));
            match update {
                Ok(value) => id.value = Some(value),
                Err(e) => {
                    tracing::error!(target: "com.sedmelluq.discord.lavaplayer.source.soundcloud.SoundCloudClientIdTracker", cause = ?e.causes.first(), "SoundCloud client ID update failed.")
                }
            }
        }
        id.value.clone()
    }

    async fn send(&self, mut req: Request, follow: bool) -> Result<Response> {
        let mut url = parse_url(&req.url)?;
        let host = url.host_str().unwrap_or_default();
        let signed =
            host.contains("sndcdn.com") || host.ends_with("media-streaming.soundcloud.cloud");
        agent(&mut req);
        let mut retry = false;
        loop {
            if !signed || retry {
                let id = self.client_id(retry).await;
                if !signed {
                    set_id(&mut url, id.as_deref());
                    req.url = url.to_string();
                }
            }
            let mut response = if follow {
                self.client.request(req.clone()).await?
            } else {
                self.client.without_redirects(req.clone()).await?
            };
            if retry || response.status != 401 {
                // HttpStreamTools names the initial request even after a redirect.
                if req.media && !response.success() {
                    response.url = req.url;
                }
                return Ok(response);
            }
            retry = true;
        }
    }

    pub(super) async fn get(&self, url: &str) -> Result<Response> {
        self.fetch(Request::get(url)).await
    }
    pub(super) async fn short(&self, url: &str) -> Result<String> {
        let mut req = Request::get(url);
        req.method = Method::HEAD;
        self.send(req, false)
            .await?
            .headers
            .get_all(header::LOCATION)
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| {
                TrackError::new(
                    Severity::Suspicious,
                    "Unable to resolve Soundcloud short URL",
                )
                .caused_by("java.lang.IllegalStateException: Unable to locate canonical URL")
            })
    }
    pub(super) async fn mobile(&self, url: &str) -> Result<String> {
        require_host(url).map_err(runtime)?;
        let first = self.send(Request::get(url), false).await?;
        let Some(target) = first.redirect()? else {
            first
                .require_success("mobile redirect response")
                .map_err(runtime)?;
            return Err(TrackError::new(
                Severity::Suspicious,
                "Unable to process soundcloud mobile link"
            ).caused_by(
                "java.lang.IllegalStateException: Expected soundcloud to redirect soundcloud.app.goo.gl link to a valid track/playlist link, but it did not redirect at all"
            ));
        };
        drop(first);
        let mut req = Request::get(&target);
        agent(&mut req);
        self.client
            .request(req)
            .await?
            .require_success("mobile redirect response")
            .map_err(runtime)?;
        Ok(target)
    }
}
impl Fetch for SoundCloud {
    fn client(&self) -> &crate::http::Client {
        &self.client
    }
    async fn fetch(&self, request: Request) -> Result<Response> {
        self.send(request, true).await
    }
}

pub(super) fn require_host(url: &str) -> Result<()> {
    if url.starts_with("https://") || url.starts_with("http://") {
        return Ok(());
    }
    Err(fault(
        "java.lang.NullPointerException: Cannot invoke \"String.contains(java.lang.CharSequence)\" because \"<parameter1>\" is null",
    ))
}

fn set_id(url: &mut Url, id: Option<&str>) {
    let mut result = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in url.query_pairs() {
        if name != "client_id" {
            result.append_pair(&name, &value);
        }
    }
    if let Some(value) = id {
        result.append_pair("client_id", value);
    } else {
        result.append_key_only("client_id");
    }
    url.set_query(Some(&result.finish()));
}

#[cfg(fuzzing)]
pub(super) fn fuzz(text: &str) {
    let _ = (script(text), extract(text));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_selection() {
        let page = (1..=12)
            .map(|i| format!("https://a.sndcdn.com/assets/{i}.js "))
            .collect::<String>();
        assert_eq!(script(&page), Some("https://a.sndcdn.com/assets/9.js"));
        assert_eq!(script("https://x/assets/main.js"), None);
        assert_eq!(
            extract("client_id:\"a\",_client_id:\"b\",client_id:\"3-a_A\""),
            Some("3-a_A")
        );
    }
}
