#![cfg(any(test, target_arch = "wasm32"))]
use serde_json::{Deserializer, Value, json};

#[cfg(target_arch = "wasm32")]
plugin_sdk::plugin!();

fn describe() -> Value {
    json!({"name":"audiomack","source":"audiomack","version":"1.0.0",
        "domains":["audiomack.com","www.audiomack.com"],"prefixes":[]})
}

fn path(id: &str) -> Option<(&str, &str)> {
    let url = id
        .strip_prefix("https://")
        .or_else(|| id.strip_prefix("http://"))?;
    let path = url
        .strip_prefix("www.")
        .unwrap_or(url)
        .strip_prefix("audiomack.com/")?
        .split(['?', '#'])
        .next()?
        .trim_end_matches('/');
    let mut parts = path.split('/');
    let (artist, kind, slug) = (parts.next()?, parts.next()?, parts.next()?);
    let valid = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    (parts.next().is_none()
        && valid(artist)
        && valid(slug)
        && matches!(kind, "song" | "playlist" | "album"))
    .then_some((path, kind))
}

fn text(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && *s != "$undefined" && s.len() <= 1024)
}

fn track(row: &Value) -> Option<Value> {
    if row["type"] != "song" {
        return None;
    }
    let uri = text(&row["href"])
        .and_then(|v| v.strip_prefix('/'))
        .map(|s| format!("https://audiomack.com/{s}"))
        .filter(|s| matches!(path(s), Some((_, "song"))));
    let image = text(&row["image"]).filter(|s| s.starts_with("https://i.audiomack.com/"));
    let isrc = text(&row["isrc"])
        .filter(|s| s.len() == 12 && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    let length = row["duration"]
        .as_i64()
        .filter(|s| *s > 0)
        .and_then(|s| s.checked_mul(1000));
    Some(
        json!({"identifier":text(&row["id"])?, "title":text(&row["title"])?,
        "author":text(&row["artistName"]).unwrap_or("unknown"), "length":length.unwrap_or(0),
        "uri":uri,"artworkUrl":image,"isrc":isrc}),
    )
}

fn parse(body: &[u8], kind: &str) -> Option<Value> {
    // The title page also contains the recommendations, sometimes much larger.
    let chunk = std::str::from_utf8(body)
        .ok()?
        .split("self.__next_f.push([1,")
        .skip(1)
        .find(|s| s.contains(r#"\"music\":{"#))?;
    let data = Deserializer::from_str(chunk)
        .into_iter::<String>()
        .next()?
        .ok()?;
    let (_, value) = data.split_once("\"music\":")?;
    let row = Deserializer::from_str(value)
        .into_iter::<Value>()
        .next()?
        .ok()?;
    if row["type"] != kind {
        return None;
    }
    if kind == "song" {
        return Some(json!({"type":"track","track":track(&row)?}));
    }
    let tracks = row["tracks"].as_array()?;
    if tracks.is_empty() {
        return Some(json!({"type":"empty"}));
    }
    let tracks = tracks
        .iter()
        .take(500)
        .map(track)
        .collect::<Option<Vec<_>>>()?;
    Some(json!({"type":"playlist","name":text(&row["title"]).unwrap_or_default(),"tracks":tracks}))
}

fn response(status: u16, body: &[u8], kind: &str) -> Value {
    let reason = match status {
        200 => {
            return parse(body, kind).unwrap_or_else(|| json!({"type":"error","reason":"changed"}));
        }
        404 | 410 => return json!({"type":"empty"}),
        401 | 403 => "denied",
        413 => "too_large",
        429 => "limited",
        _ => "unavailable",
    };
    json!({"type":"error","reason":reason})
}

#[cfg(target_arch = "wasm32")]
fn load(input: Value) -> Value {
    let Some((slug, kind)) = input["identifier"].as_str().and_then(path) else {
        return json!({"type":"pass"});
    };
    let request = json!({"url":format!("https://audiomack.com/{slug}"),"reportSize":true});
    match plugin_sdk::http(&request) {
        Some((status, body)) => response(status, &body, kind),
        None => json!({"type":"error","reason":"network"}),
    }
}

fn open(_: Value) -> Value {
    json!({"type":"mirror"})
}

#[cfg(test)]
mod tests {
    use super::*;
    const SONG: &[u8] = include_bytes!("../tests/song.html");

    #[test]
    fn catalogue() {
        assert_eq!(describe()["prefixes"], json!([]));
        let t = &response(200, SONG, "song")["track"];
        assert_eq!(t["title"], "Last Last");
        assert_eq!(t["length"], 173000);
        assert_eq!(t["isrc"], "USAT22204901");
        assert!(t["artworkUrl"].is_string());
        assert_eq!(open(t.clone()), json!({"type":"mirror"}));
        let album = response(200, include_bytes!("../tests/album.html"), "album");
        assert_eq!(album["tracks"][1]["title"], "Science");
        let list = response(200, include_bytes!("../tests/playlist.html"), "playlist");
        assert_eq!(&list["tracks"][0], t);
        assert_eq!(list["tracks"][1]["identifier"], "18375365");
        assert_eq!(
            path("https://www.audiomack.com/a/song/b?share=1"),
            Some(("a/song/b", "song"))
        );
        assert!(path("https://audiomack.com/a").is_none());
        assert!(path("https://audiomack.com/../song/b").is_none());
    }

    #[test]
    fn missing_and_changed() {
        let t = track(&json!({"type":"song","id":"7","title":"Test"})).unwrap();
        assert_eq!(t["length"], 0);
        assert!(t["isrc"].is_null());
        assert_eq!(response(404, b"", "song")["type"], "empty");
        assert_eq!(response(413, b"", "song")["reason"], "too_large");
        assert_eq!(response(200, SONG, "album")["reason"], "changed");
        assert_eq!(response(200, b"<html/>", "song")["reason"], "changed");
        let empty = br#"<script>self.__next_f.push([1,"{\"music\":{\"type\":\"playlist\",\"tracks\":[]}}"])</script>"#;
        assert_eq!(response(200, empty, "playlist")["type"], "empty");
    }
}
