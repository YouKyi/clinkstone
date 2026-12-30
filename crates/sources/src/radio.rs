//! Only the directory answers searches. The HTTP probe waits for playback.
use super::{
    http::{Client, Request, data},
    *,
};
use serde_json::Value;
use std::time::Duration;
use track::Reason;

const API: &str = "https://all.api.radio-browser.info/json";
const MAX_REPLY: usize = 256 << 10;

pub fn new(client: Client, duration: u64) -> Box<dyn Source> {
    at(client, duration, API)
}

pub(super) fn at(client: Client, duration: u64, api: &str) -> Box<dyn Source + '_> {
    Box::new(Radio {
        http: Http { client, duration },
        api,
    })
}

struct Radio<'a> {
    http: Http,
    api: &'a str,
}

fn error(reason: Reason) -> TrackError {
    TrackError::new(Severity::Common, "Radio station unavailable.").because(reason)
}

fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn clean(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .trim_matches(|c: char| c.is_whitespace() || c.is_control())
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}

// No station DNS at search time. The client also checks resolution and redirects.
fn public(raw: &str) -> Option<String> {
    let url = http::parse_url(raw).ok()?;
    let host = url
        .host_str()?
        .trim_matches(['[', ']'])
        .trim_end_matches('.');
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.parse().is_ok_and(|ip| !address_allowed(host, ip, &[]))
    {
        return None;
    }
    Some(url.into())
}

fn station(v: &Value) -> Option<Track> {
    let id = v["stationuuid"].as_str()?;
    if !uuid(id) || data::number(&v["lastcheckok"], 0) != 1 {
        return None;
    }
    let codec = v["codec"].as_str().unwrap_or_default().to_ascii_uppercase();
    let hls = data::number(&v["hls"], 0) == 1;
    // The HLS reader can open MPEG-TS segments with an AAC track.
    match codec.as_str() {
        "AAC" | "AAC+" | "HE-AAC" => (),
        "" | "UNKNOWN" if hls => (),
        "MP3" | "OPUS" | "OGG" | "VORBIS" | "OGG VORBIS" | "OGG OPUS" | "FLAC" if !hls => (),
        _ => return None,
    }
    let title = clean(&v["name"]);
    if title.is_empty() {
        return None;
    }
    let raw = v["url_resolved"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| v["url"].as_str())?;
    Some(sites::track(
        "radio",
        TrackInfo {
            identifier: id.to_ascii_lowercase(),
            title,
            author: clean(&v["country"]),
            uri: Some(public(raw)?),
            artwork_url: v["favicon"]
                .as_str()
                .and_then(public)
                .filter(|s| s.starts_with("https://")),
            length: UNKNOWN_LENGTH,
            is_stream: true,
            isrc: None,
        },
    ))
}

fn stations(mut response: Value, id: Option<&str>) -> Result<LoadResult, TrackError> {
    let entries = response
        .as_array_mut()
        .ok_or_else(|| error(Reason::Changed))?;
    if let Some(id) = id {
        return Ok(entries
            .iter()
            .filter_map(station)
            .find(|t| t.info.identifier.eq_ignore_ascii_case(id))
            .map_or(LoadResult::Empty, LoadResult::Track));
    }
    entries.sort_by_key(|v| std::cmp::Reverse(data::number(&v["clickcount"], 0)));
    let mut tracks = Vec::<Track>::new();
    for t in entries.iter().filter_map(station) {
        if !tracks
            .iter()
            .any(|old| old.info.identifier == t.info.identifier)
        {
            tracks.push(t);
            if tracks.len() == 20 {
                break;
            }
        }
    }
    Ok(if tracks.is_empty() {
        LoadResult::Empty
    } else {
        LoadResult::Search(tracks)
    })
}

fn stream_url(t: &Track, reply: Result<Value, TrackError>) -> Result<String, TrackError> {
    let url = match reply {
        Ok(v) => {
            if !data::boolean(&v["ok"], false)
                || !v["stationuuid"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&t.info.identifier))
            {
                return Err(error(Reason::Missing));
            }
            v["url"].as_str().and_then(public)
        }
        Err(e)
            if t.info.uri.is_some()
                && matches!(
                    e.reason,
                    Some(Reason::Network | Reason::Unavailable | Reason::Limited)
                ) =>
        {
            t.info.uri.as_deref().and_then(public)
        }
        Err(e) => return Err(e),
    };
    url.ok_or_else(|| error(Reason::Denied))
}

pub(super) async fn directory(client: &Client, url: &str) -> Result<Value, TrackError> {
    let start = rand::random();
    for next in [false, true] {
        let mut r = Request::get(url);
        r.cookies = false;
        r.mirror = Some((start, next));
        let result = timeout(Duration::from_secs(3), async {
            let res = client.without_redirects(r).await?;
            if !res.success() {
                return Err(error(Reason::http(res.status)));
            }
            serde_json::from_slice(&res.bytes(MAX_REPLY).await?).map_err(|_| error(Reason::Changed))
        })
        .await
        .unwrap_or_else(|_| Err(error(Reason::Network)));
        match result {
            Err(e) if !next && matches!(e.reason, Some(Reason::Network | Reason::Unavailable)) => {
                continue;
            }
            other => return other,
        }
    }
    Err(error(Reason::Unavailable))
}

impl Source for Radio<'_> {
    fn name(&self) -> &str {
        "radio"
    }
    fn public_stream(&self) -> bool {
        true
    }
    fn accepts(&self, r: &Reference) -> bool {
        r.identifier.starts_with("radiosearch:") || r.identifier.starts_with("radio:")
    }

    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(async move {
            let api = self.api;
            let (url, id) = if let Some(query) = r.identifier.strip_prefix("radiosearch:") {
                let name = query.trim();
                if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                    return Ok(Some(Item::Result(LoadResult::Empty)));
                }
                let name: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
                let url = format!(
                    "{api}/stations/search?name={name}&order=clickcount&reverse=true&hidebroken=true&limit=40"
                );
                (url, None)
            } else if let Some(id) = r.identifier.strip_prefix("radio:") {
                if !uuid(id) {
                    return Ok(Some(Item::Result(LoadResult::Empty)));
                }
                (format!("{api}/stations/byuuid?uuids={id}"), Some(id))
            } else {
                return Ok(None);
            };
            let result = match directory(&self.http.client, &url).await {
                Err(e) if e.reason == Some(Reason::Missing) => LoadResult::Empty,
                response => stations(response?, id)?,
            };
            Ok(Some(Item::Result(result)))
        })
    }

    fn open(&self, t: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        let id = &t.info.identifier;
        if !uuid(id) {
            return Err(error(Reason::Missing));
        }
        let track = on.wait(async {
            let reply = directory(&self.http.client, &format!("{}/url/{id}", self.api)).await;
            let mut r = Reference::new(stream_url(t, reply)?);
            for _ in 0..5 {
                match self.http.lookup(&r).await? {
                    Some(Item::Reference(next)) => r = next,
                    Some(Item::Result(LoadResult::Track(track))) => return Ok(track),
                    _ => return Err(error(Reason::Missing)),
                }
            }
            Err(error(Reason::Changed))
        })?;
        self.http.open(&track, on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "9617a958-0601-11e8-ae97-52543be04c81";
    const LIST: &str = r#"[
      {"stationuuid":"11111111-1234-1234-1234-123456789012","name":"Locale","country":"FR","codec":"AAC+","lastcheckok":1,"clickcount":3,"url":"http://a.example/live","favicon":"http://a.example/icon"},
      {"stationuuid":"9617a958-0601-11e8-ae97-52543be04c81","name":" \u0000Fi\rp\n ","country":"France","codec":"MP3","lastcheckok":1,"clickcount":30,"url":"https://b.example/list","url_resolved":"https://b.example/live","favicon":"https://b.example/icon"},
      {"stationuuid":"22222222-1234-1234-1234-123456789012","name":"Hors ligne","codec":"MP3","lastcheckok":0,"url":"https://c.example"},
      {"stationuuid":"33333333-1234-1234-1234-123456789012","name":"Inconnue","codec":"WMA","lastcheckok":1,"url":"https://d.example"},
      {"stationuuid":"44444444-1234-1234-1234-123456789012","name":"Interne","codec":"OPUS","lastcheckok":1,"url":"http://127.0.0.1/secret"}
    ]"#;

    #[test]
    fn radio_search_and_uuid() {
        let list: Value = serde_json::from_str(LIST).unwrap();
        let LoadResult::Search(found) = stations(list.clone(), None).unwrap() else {
            panic!("search expected")
        };
        assert_eq!(found.len(), 2);
        assert!(found[1].info.artwork_url.is_none());
        let t = &found[0];
        assert_eq!(t.source_name, "radio");
        assert_eq!(t.info.title, "Fip");
        assert_eq!(t.info.author, "France");
        assert_eq!(t.info.identifier, ID);
        assert_eq!(t.info.uri.as_deref(), Some("https://b.example/live"));
        assert_eq!(
            t.info.artwork_url.as_deref(),
            Some("https://b.example/icon")
        );
        assert!(t.info.is_stream && !t.is_seekable());
        assert_eq!(Track::decode(&t.encode().unwrap()).unwrap(), *t);
        assert_eq!(
            stations(list, Some(ID)).unwrap(),
            LoadResult::Track(t.clone())
        );
        assert_eq!(stations(json!([]), Some(ID)).unwrap(), LoadResult::Empty);
        assert!(!uuid("../url/invalid"));
        let many = (0..35)
            .map(|i| {
                json!({
                    "stationuuid": format!("{i:08}-1234-1234-1234-123456789012"),
                    "name": "x", "codec": "OPUS", "url": "https://e.example/run",
                    "lastcheckok": 1, "clickcount": i
                })
            })
            .collect();
        assert!(matches!(
            stations(Value::Array(many), None).unwrap(),
            LoadResult::Search(v) if v.len() == 20 && v[0].info.identifier.starts_with("00000034")
        ));
    }

    #[test]
    fn radio_filters_formats_before_opening() {
        let mut item = serde_json::from_str::<Value>(LIST).unwrap()[0].clone();
        for (codec, hls, supported) in [
            ("Ogg Vorbis", 0, true),
            ("AAC", 1, true),
            ("UNKNOWN", 1, true),
            ("UNKNOWN", 0, false),
            ("WMA", 1, false),
            ("OPUS", 1, false),
        ] {
            item["codec"] = json!(codec);
            item["hls"] = json!(hls);
            assert_eq!(station(&item).is_some(), supported, "{codec}, HLS {hls}");
        }
    }

    #[test]
    fn radio_click_follows_a_move_and_rejects_internal_addresses() {
        let mut t = station(&serde_json::from_str::<Value>(LIST).unwrap()[1]).unwrap();
        let click = |url: &str| Ok(json!({"ok":"true","stationuuid":ID,"url":url}));
        assert_eq!(
            stream_url(&t, Err(error(Reason::Network))).unwrap(),
            "https://b.example/live"
        );
        assert!(stream_url(&t, click("http://[::1]:8000")).is_err());
        assert!(stream_url(&t, Ok(json!({"ok":false}))).is_err());
        t.info.uri = Some("http://169.254.169.254/".into());
        assert!(stream_url(&t, Err(error(Reason::Network))).is_err());
        t.info.uri = None;
        assert_eq!(
            stream_url(&t, Err(error(Reason::Network)))
                .unwrap_err()
                .reason,
            Some(Reason::Network)
        );
        assert_eq!(
            stream_url(&t, click("https://new.example/live")).unwrap(),
            "https://new.example/live"
        );
    }
}
