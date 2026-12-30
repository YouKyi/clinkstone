//! NicoNico without an account. The session belongs to the track, independently of Range requests.
use super::{
    http::{Client, Method, Request, data, header},
    sites::*,
    *,
};
use quick_xml::{Reader as Xml, events::Event};
use serde_json::{Value, json};
use std::sync::Mutex;
use tokio::time::{Duration, Instant, MissedTickBehavior, interval_at};

const SESSIONS: &str = "https://api.dmc.nico/api/sessions";

pub fn new(client: Client, frame_buffer_duration_ms: u64) -> Box<dyn Source> {
    Box::new(Nico {
        client,
        duration: frame_buffer_duration_ms,
        action: Mutex::new("S1G2fKdzOl_1702504390263".into()),
    })
}

struct Nico {
    client: Client,
    duration: u64,
    action: Mutex<String>,
}

fn identifier(url: &str) -> Option<&str> {
    let s = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let s = s
        .strip_prefix("www.")
        .unwrap_or(s)
        .strip_prefix("nicovideo.jp/watch/")?;
    let mut chars = s.chars();
    for _ in 0..2 {
        if matches!(
            chars.next()?,
            '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}'
        ) {
            return None;
        }
    }
    let digits = chars.as_str().split('?').next()?;
    (!digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()))
        .then(|| &s[..s.len() - chars.as_str().len() + digits.len()])
}

fn thumb(id: &str, body: &str) -> Result<Option<Item>, TrackError> {
    let mut xml = Xml::from_str(body);
    xml.config_mut().expand_empty_elements = true;
    let mut depth = 0usize;
    let mut found = false;
    let mut fields: [Option<String>; 4] = Default::default();
    let mut active: Option<(usize, usize)> = None;
    while let Ok(ev) = xml.read_event() {
        let text = active.and_then(|(i, _)| fields[i].as_mut());
        match ev {
            Event::Start(tag) => {
                depth += 1;
                if depth > 128 {
                    break;
                }
                if depth == 2 && tag.name().0 == "thumb" {
                    found = true;
                }
                if found
                    && active.is_none()
                    && let Some(i) = ["title", "user_nickname", "thumbnail_url", "length"]
                        .iter()
                        .position(|v| *v == tag.name().0)
                    && fields[i].is_none()
                {
                    fields[i] = Some(String::new());
                    active = Some((i, depth));
                }
            }
            Event::Text(s) => {
                if let Some(t) = text {
                    t.push_str(&s);
                }
            }
            Event::CData(s) => {
                if let Some(t) = text {
                    t.push_str(&s);
                }
            }
            Event::GeneralRef(s) => {
                if let Some(t) = text {
                    entity(t, &s);
                }
            }
            Event::End(_) => {
                if found && depth == 2 {
                    break;
                }
                if active.is_some_and(|(_, d)| d == depth) {
                    active = None;
                }
                depth = depth.saturating_sub(1);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !found {
        return Ok(None);
    }
    let [Some(title), Some(author), Some(art), Some(duration)] = fields else {
        return Err(fault(
            r#"java.lang.NullPointerException: Cannot invoke "org.jsoup.nodes.Element.text()" because the return value of "org.jsoup.nodes.Element.selectFirst(String)" is null"#,
        ));
    };
    let length = data::duration_ms(duration.trim()).map_err(|e| {
        let bad = duration
            .trim()
            .split([':', '.'])
            .find(|s| s.parse::<i32>().is_err())
            .unwrap_or_default();
        if bad.len() <= 32 && bad.chars().all(char::is_alphanumeric) {
            fault(format!("{e}: For input string: \"{bad}\""))
        } else {
            fault(e)
        }
    })?;
    Ok(Some(Item::Result(LoadResult::Track(track(
        "niconico",
        TrackInfo {
            title: title.trim().into(),
            author: author.trim().into(),
            artwork_url: Some(art.trim().into()),
            identifier: id.into(),
            uri: Some(format!("https://www.nicovideo.jp/watch/{id}")),
            length,
            is_stream: false,
            isrc: None,
        },
    )))))
}

fn watch(html: &str) -> Result<Value, TrackError> {
    let value = data::between(html, "data-api-data=\"", "\"")
        .ok_or_else(|| fault(format!("java.lang.NullPointerException: {NULL_TEXT}")))?;
    let value = quick_xml::escape::unescape(value).map_err(|_| fault("java.io.IOException"))?;
    json(value.as_bytes())
}

fn payload(v: &Value) -> Result<Value, TrackError> {
    let s = &v["media"]["delivery"]["movie"]["session"];
    if s.is_null() {
        return Err(fault(
            "java.lang.IllegalStateException: Invalid response received from NicoNico when loading video details",
        ));
    }
    let flag = |name: &str| {
        if data::boolean(&s["urls"][0][name], false) {
            "yes"
        } else {
            "no"
        }
    };
    let ids = |name: &str| data::values(&s[name]).map(data::text).collect::<Vec<_>>();
    let mut body = json!({"session":{
        "content_type":"movie","timing_constraint":"unlimited",
        "recipe_id":data::text(&s["recipeId"]),"content_id":data::text(&s["contentId"]),
        "keep_method":{"heartbeat":{"lifetime":data::number(&s["heartbeatLifetime"],120000)}},
        "content_src_id_sets":[{"content_src_ids":[{"src_id_to_mux":{"video_src_ids":ids("videos"),"audio_src_ids":ids("audios")}}]}],
        "protocol":{"name":"http","parameters":{"http_parameters":{"parameters":{"http_output_download_parameters":{
            "use_well_known_port":flag("isWellKnownPort"),"use_ssl":flag("isSsl")
        }}}}},
        "session_operation_auth":{"session_operation_auth_by_signature":{"token":data::text(&s["token"]),"signature":data::text(&s["signature"])}},
        "content_auth":{"auth_type":data::text(&s["authTypes"]["http"]),"content_key_timeout":data::number(&s["contentKeyTimeout"],120000),
            "service_id":"nicovideo","service_user_id":data::text(&s["serviceUserId"])},
        "client_info":{"player_id":data::text(&s["playerId"])}
    }});
    // JSONObject.put removes a text field whose value is null.
    for path in [
        "/session",
        "/session/session_operation_auth/session_operation_auth_by_signature",
        "/session/content_auth",
        "/session/client_info",
    ] {
        if let Some(fields) = body.pointer_mut(path).and_then(Value::as_object_mut) {
            fields.retain(|_, v| !v.is_null());
        }
    }
    Ok(body)
}

fn response(bytes: &[u8]) -> Result<Value, TrackError> {
    Ok(json(bytes)?
        .get_mut("data")
        .map(Value::take)
        .unwrap_or_default())
}

async fn post(client: &Client, url: &str, body: &Value, create: bool) -> Result<Value, TrackError> {
    let mut req = Request::get(url);
    req.method = Method::POST;
    for (name, value) in [
        (header::CONNECTION, "keep-alive"),
        (header::CONTENT_TYPE, "application/json"),
        (header::ORIGIN, "https://www.nicovideo.jp"),
    ] {
        req.headers
            .insert(name, header::HeaderValue::from_static(value));
    }
    req.body = latin1(&body.to_string());
    let r = client.request(req).await?;
    if create {
        if r.status != 201 {
            return Err(fault(format!(
                "java.io.IOException: Unexpected status code from playback parameters page: {}",
                r.status
            )));
        }
    } else {
        r.require_success("heartbeat page")?;
    }
    response(&r.bytes(MAX_PAGE).await?)
}

impl Nico {
    async fn info(&self, id: &str) -> Result<Vec<u8>, TrackError> {
        let r = self
            .client
            .request(Request::get(format!(
                "http://ext.nicovideo.jp/api/getthumbinfo/{id}"
            )))
            .await?;
        if !r.success() {
            return Err(fault(format!(
                "java.io.IOException: Unexpected response code from video info: {}",
                r.status
            )));
        }
        r.bytes(MAX_PAGE).await
    }

    async fn session(&self, t: &Track) -> Result<Value, TrackError> {
        let action = self
            .action
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let id = &t.info.identifier;
        let url = format!(
            "https://www.nicovideo.jp/api/watch/v3_guest/{id}?_frontendId=6&_frontendVersion=0&actionTrackId={action}&i18nLanguage=en-us"
        );
        let r = self.client.request(Request::get(url)).await?;
        r.require_success("api response")?;
        let mut v = response(&r.bytes(MAX_PAGE).await?)?;
        if v.is_null() {
            tracing::warn!(
                target: "com.sedmelluq.discord.lavaplayer.source.nico.NicoAudioTrack",
                "Couldn't retrieve NicoNico video details from API, falling back to HTML page..."
            );
            let uri = t
                .info
                .uri
                .as_deref()
                .ok_or_else(|| fault("java.lang.NullPointerException"))?;
            let r = self.client.request(Request::get(uri)).await?;
            r.require_success("video main page")?;
            v = watch(&String::from_utf8_lossy(&r.bytes(MAX_PAGE).await?))?;
        }
        if let Some(next) = data::text(&v["client"]["watchTrackId"])
            && next.len() <= http::MAX_IDENTIFIER
            && next
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
        {
            *self.action.lock().unwrap_or_else(|e| e.into_inner()) = next;
        }
        post(
            &self.client,
            &format!("{SESSIONS}?_format=json"),
            &payload(&v)?,
            true,
        )
        .await
    }
}

// The HTTP producer is replaced on seek. Its playback context stays the same.
// The last receiver disappears when the opening fails or the decoder is dropped.
fn heartbeats(on: &Playback, client: Client, mut data: Value) -> Playback {
    let id = data::text(&data["session"]["id"]).unwrap_or_else(|| "null".into());
    let url = format!("{SESSIONS}/{id}?_format=json&_method=PUT");
    let lifetime = data::number(
        &data["session"]["keep_method"]["heartbeat"]["lifetime"],
        120000,
    );
    // An absurd duration supplied by the service must not create a loop of POSTs.
    let period =
        Duration::from_millis(lifetime.saturating_sub(5000).clamp(100, i32::MAX as i64) as u64);
    let (guard, stop) = watch::channel(());
    let mut parent = on.stop.clone();
    on.handle.spawn(async move {
        let mut interval = interval_at(Instant::now() + period, period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let result = tokio::select! {
                biased;
                _ = parent.changed() => return,
                _ = guard.closed() => return,
                result = async {
                    interval.tick().await;
                    timeout(http::TOTAL, post(&client, &url, &data, false))
                        .await.unwrap_or_else(|_| Err(timed_out()))
                } => result,
            };
            match result {
                Ok(next) => data = next,
                Err(e) => {
                    tracing::error!(
                        target: "com.sedmelluq.discord.lavaplayer.source.nico.HeartbeatingHttpStream",
                        cause = ?e.causes.first(), "Heartbeat error!"
                    );
                    return;
                }
            }
        }
    });
    Playback { stop, ..on.clone() }
}

impl Source for Nico {
    fn name(&self) -> &str {
        "niconico"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(async move {
            let Some(id) = identifier(&r.identifier) else {
                return Ok(None);
            };
            let body = self.info(id).await.map_err(|e| {
                context(
                    e,
                    Severity::Suspicious,
                    "Error occurred when extracting video info.",
                )
            })?;
            thumb(id, &String::from_utf8_lossy(&body))
        })
    }

    fn open(&self, t: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        let data = on.wait(self.session(t)).map_err(playback)?;
        let url = data::text(&data["session"]["content_uri"])
            .ok_or_else(|| playing("java.lang.NullPointerException"))?;
        let session = heartbeats(on, self.client.clone(), data);
        media::open(
            "mp4",
            HttpInput::open(
                &session,
                self.client.clone(),
                &url,
                self.duration,
                t.info.length,
            )?,
        )
    }
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(kind: u8, text: &str) {
    match kind % 4 {
        0 => {
            let _ = identifier(text);
        }
        1 => {
            let _ = thumb("sm9", text);
        }
        2 => {
            if let Ok(v) = watch(text) {
                let _ = payload(&v);
            }
        }
        _ => {
            if let Ok(v) = response(text.as_bytes()) {
                let _ = payload(&v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages() {
        assert_eq!(identifier("nicovideo.jp/watch/123?x"), Some("123"));
        assert!(identifier("https://nicovideoXjp/watch/sm123").is_none());
        for s in ["[]", "true", "42", "null", "{}"] {
            assert!(response(s.as_bytes()).expect("API").is_null());
        }
        mutate(
            r#"{"data":{"media":{"delivery":{"movie":{"session":{"videos":[1]}}}}}}"#,
            |s| {
                if let Ok(v) = response(s.as_bytes()) {
                    let _ = payload(&v);
                }
            },
        );
        let xml = "<r><thumb><title>A &amp; B</title><thumbnail_url/><user_nickname>me</user_nickname><length>1:09</length></thumb></r>";
        assert!(matches!(thumb("sm9", xml), Ok(Some(_))));
        mutate(xml, |s| {
            let _ = thumb("sm9", s);
        });
        mutate(
            r#"data-api-data="{&quot;media&quot;:{delivery:{movie:{session:{urls:[]}}}}}""#,
            |s| {
                if let Ok(v) = watch(s) {
                    let _ = payload(&v);
                }
            },
        );
    }
}
