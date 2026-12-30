#![cfg(any(test, target_arch = "wasm32"))]
use serde_json::{Value, json};
use std::fmt::Write;

#[cfg(target_arch = "wasm32")]
plugin_sdk::plugin!();

const API: &str = "https://api.audius.co/v1";
type Result = std::result::Result<Value, &'static str>;

fn describe() -> Value {
    json!({"name":"audius","source":"audius","version":"1.0.0",
        "domains":["audius.co","api.audius.co","creatornode.audius.co",
            "validator.eeba4a6ca56a0d87af802270217c2a51.r2.cloudflarestorage.com"],
        "prefixes":["ausearch:"]})
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn text(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
}

fn id(v: &Value) -> Option<&str> {
    text(v).filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn public(v: &Value) -> bool {
    v["is_delete"] == false
        && v["is_stream_gated"] == false
        && v["access"]["stream"] == true
        && v["stream_conditions"].is_null()
        && v["is_scheduled_release"] != true
        && v["is_private"] != true
}

fn playable(v: &Value) -> bool {
    public(v) && v["is_streamable"] == true && v["is_unlisted"] == false
}

fn track(row: &Value) -> Result {
    if !playable(row) {
        return Err("denied");
    }
    let uri = text(&row["permalink"])
        .filter(|p| p.starts_with('/'))
        .map(|p| format!("https://audius.co{p}"));
    let artwork = text(&row["artwork"]["480x480"]).filter(|s| s.starts_with("https://"));
    let duration = row["duration"]
        .as_i64()
        .filter(|s| *s > 0)
        .and_then(|s| s.checked_mul(1000));
    Ok(json!({"identifier":id(&row["id"]).ok_or("changed")?,
        "title":text(&row["title"]).ok_or("changed")?,
        "author":text(&row["user"]["name"]).unwrap_or("unknown"),
        "length":duration.unwrap_or(0),"uri":uri,"artworkUrl":artwork,
        "isrc":text(&row["isrc"]).filter(|s| s.len()==12 && s.bytes().all(|b| b.is_ascii_alphanumeric()))}))
}

fn collection(data: &Value, name: Option<&str>) -> Result {
    let rows = data.as_array().ok_or("changed")?;
    let tracks = rows
        .iter()
        .take(500)
        .filter_map(|row| track(row).ok())
        .collect::<Vec<_>>();
    if tracks.is_empty() {
        return Ok(json!({"type":"empty"}));
    }
    Ok(match name {
        Some(name) => json!({"type":"playlist","name":name,"tracks":tracks}),
        None => json!({"type":"search","tracks":tracks}),
    })
}

fn lookup(input: &str, get: impl Fn(&str) -> Result) -> Result {
    if let Some(q) = input.strip_prefix("ausearch:") {
        if q.trim().is_empty() {
            return Ok(json!({"type":"empty"}));
        }
        return collection(
            &get(&format!(
                "tracks/search?query={}&limit=10",
                encode(q.trim())
            ))?,
            None,
        );
    }
    let Some(path) = input
        .strip_prefix("https://audius.co/")
        .or_else(|| input.strip_prefix("http://audius.co/"))
    else {
        return Ok(json!({"type":"pass"}));
    };
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let parts: Vec<_> = path.split('/').collect();
    if !matches!(parts.as_slice(), [_, _] | [_, "album" | "playlist", _])
        || parts.iter().any(|s| {
            matches!(*s, "" | "." | "..") || s.contains('\\') || s.chars().any(char::is_control)
        })
    {
        return Ok(json!({"type":"empty"}));
    }
    let data = get(&format!(
        "resolve?url={}",
        encode(&format!("https://audius.co/{path}"))
    ))?;
    let row = if let Some(list) = data.as_array() {
        list.first().ok_or("missing")?
    } else {
        &data
    };
    if parts.len() == 2 {
        return Ok(json!({"type":"track","track":track(row)?}));
    }
    if !public(row) || row["is_unlisted"] == true {
        return Err("denied");
    }
    let id = id(&row["id"]).ok_or("changed")?;
    collection(
        &get(&format!("playlists/{id}/tracks"))?,
        Some(text(&row["playlist_name"]).ok_or("changed")?),
    )
}

fn playback(input: &Value, get: impl Fn(&str) -> Result) -> Result {
    // A track encoded by the client may be old or may have been fabricated.
    let id = id(&input["identifier"]).ok_or("denied")?;
    let row = get(&format!("tracks/{id}"))?;
    if row["id"] != id || !playable(&row) {
        return Err("denied");
    }
    Ok(json!({"type":"url","url":format!("{API}/tracks/{id}/stream"),"format":"mp3"}))
}

fn response(status: u16, body: &[u8]) -> Result {
    match status {
        200 => {
            let mut answer: Value = serde_json::from_slice(body).map_err(|_| "changed")?;
            Ok(answer.get_mut("data").ok_or("changed")?.take())
        }
        404 | 410 => Err("missing"),
        401..=403 => Err("denied"),
        413 => Err("too_large"),
        429 => Err("limited"),
        _ => Err("unavailable"),
    }
}

#[cfg(target_arch = "wasm32")]
fn api(path: &str) -> Result {
    let request = json!({"url":format!("{API}/{path}"),"reportSize":true});
    let (status, body) = plugin_sdk::http(&request).ok_or("network")?;
    response(status, &body)
}

#[cfg(target_arch = "wasm32")]
fn load(input: Value) -> Value {
    lookup(input["identifier"].as_str().unwrap_or_default(), api).unwrap_or_else(|reason| {
        if reason == "missing" {
            json!({"type":"empty"})
        } else {
            json!({"type":"error","reason":reason})
        }
    })
}

#[cfg(target_arch = "wasm32")]
fn open(input: Value) -> Value {
    playback(&input, api).unwrap_or_else(|reason| json!({"type":"error","reason":reason}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Value {
        json!({"id":"AB123","title":"Test","user":{"name":"Studio"},"permalink":"/studio/test","duration":12,
            "is_streamable":true,"is_delete":false,"is_unlisted":false,"is_stream_gated":false,"access":{"stream":true}})
    }

    #[test]
    fn catalogue() {
        assert_eq!(describe()["prefixes"], json!(["ausearch:"]));
        assert!(
            describe()["domains"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| !s.as_str().unwrap().contains('*'))
        );
        let t = lookup("https://audius.co/studio/test?share=private", |path| {
            assert_eq!(path, "resolve?url=https%3A%2F%2Faudius.co%2Fstudio%2Ftest");
            Ok(song())
        })
        .unwrap();
        let song_info = &t["track"];
        assert_eq!(song_info["length"], 12000);
        assert_eq!(song_info["author"], "Studio");
        let search = lookup("ausearch:été & ?", |path| {
            assert_eq!(
                path,
                "tracks/search?query=%C3%A9t%C3%A9%20%26%20%3F&limit=10"
            );
            Ok(json!([{"is_stream_gated":true},song()]))
        })
        .unwrap();
        assert_eq!(search["tracks"], json!([song_info]));
        for kind in ["album", "playlist"] {
            let list = lookup(&format!("https://audius.co/studio/{kind}/demo"), |path| {
                if path.starts_with("resolve?") {
                    Ok(json!([{"id":"abc","playlist_name":"Demo","is_delete":false,"is_stream_gated":false,"access":{"stream":true}}]))
                } else {
                    assert_eq!(path, "playlists/abc/tracks");
                    Ok(json!([song()]))
                }
            }).unwrap();
            assert_eq!(
                list,
                json!({"type":"playlist","name":"Demo","tracks":[song_info]})
            );
        }
        let opening = playback(song_info, |path| {
            assert_eq!(path, "tracks/AB123");
            Ok(song())
        })
        .unwrap();
        assert_eq!(
            opening,
            json!({"type":"url","url":"https://api.audius.co/v1/tracks/AB123/stream","format":"mp3"})
        );
    }

    #[test]
    fn restrictions_apply_again_when_opening() {
        let input = track(&song()).unwrap();
        for (field, blocked) in [
            ("is_streamable", json!(false)),
            ("is_stream_gated", json!(true)),
            ("is_delete", json!(true)),
            ("is_unlisted", json!(true)),
            ("access", json!({"stream":false})),
            ("access", Value::Null),
            ("stream_conditions", json!({"usdc_purchase":{}})),
        ] {
            let mut row = song();
            row[field] = blocked;
            assert_eq!(track(&row), Err("denied"));
            assert_eq!(playback(&input, |_| Ok(row.clone())), Err("denied"));
        }
        assert_eq!(
            playback(&json!({"identifier":"../test"}), |_| unreachable!()),
            Err("denied")
        );
        assert_eq!(playback(&input, |_| Ok(json!({"id":"X"}))), Err("denied"));
        assert_eq!(response(200, b"{}"), Err("changed"));
        assert_eq!(response(403, b""), Err("denied"));
        assert_eq!(response(404, b""), Err("missing"));
        assert_eq!(response(413, b""), Err("too_large"));
        assert_eq!(response(429, b""), Err("limited"));
    }
}
