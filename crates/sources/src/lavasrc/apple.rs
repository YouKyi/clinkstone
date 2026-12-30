use super::*;
use base64ct::{Base64, Base64Unpadded, Base64UrlUnpadded, Encoding};

pub(super) fn token(s: &str) -> std::result::Result<Token, &'static str> {
    const BAD: &str = "Invalid token provided.";
    if s.is_empty() {
        return Err(BAD);
    }
    let mut parts = s.split('.');
    let Some(payload) = parts.nth(1).filter(|_| parts.next().is_some()) else {
        return Err("Invalid token provided must have 3 parts separated by '.'");
    };
    if payload.len() == 1 {
        return Err("Input byte[] should at least have 2 bytes for base64 bytes");
    }
    let bytes = Base64UrlUnpadded::decode_vec(payload)
        .or_else(|_| Base64Unpadded::decode_vec(payload))
        .or_else(|_| Base64::decode_vec(payload))
        .map_err(|_| BAD)?;
    let v = http::data::json(&bytes).ok_or("Failed to update token")?;
    Ok(Token {
        value: s.into(),
        extra: text(&v["root_https_origin"][0]),
        until: number(&v["exp"], 0).saturating_sub(5),
    })
}

pub(super) fn art(v: &Value) -> Option<String> {
    let a = &v["artwork"];
    let mut s = text(&a["url"])?;
    for (marker, key) in [("{w}", "width"), ("{h}", "height")] {
        if s.contains(marker) {
            s = s.replace(marker, &number(&a[key], 0).to_string())
        }
    }
    Some(s)
}

pub(super) fn track(v: &Value, preview: bool, artist_art: Option<String>) -> Option<Track> {
    let a = &v["attributes"];
    let uri = direct::decode_url(&text(&a["url"])?);
    let artist_url = text(&v["artistUrl"]).filter(|s| {
        !s.is_empty()
            && !s.starts_with("https://music.apple.com/WebObjects/MZStore.woa/wa/viewCollaboration")
    });
    Details {
        album: text(&a["albumName"]),
        album_url: uri.split_once('?').map(|(s, _)| s.into()),
        artist_url,
        artist_art,
        // The 4.8.3 JAR reads hlsUrl even when the response also contains url.
        preview_url: text(&a["previews"][0]["hlsUrl"]),
        preview,
    }
    .track(
        "applemusic",
        TrackInfo {
            title: text(&a["name"])?,
            author: text(&a["artistName"])?,
            identifier: text(&v["id"])?,
            uri: Some(uri),
            is_stream: false,
            artwork_url: art(a),
            isrc: text(&a["isrc"]),
            length: if preview {
                30000
            } else {
                number(&a["durationInMillis"], 0)
            },
        },
    )
}
fn list(v: &Value, preview: bool) -> Vec<Track> {
    tracks(values(&v["data"]).map(|t| track(t, preview, None)))
}
impl Api {
    pub(super) async fn am(&self, country: &str, path: &str) -> Result<Value> {
        let mut r = Request::get(format!(
            "https://api.music.apple.com/v1/catalog/{}/{path}",
            enc(country)
        ));
        let mut state = self.token.lock().await;
        if state.as_ref().is_none_or(|t| t.until <= now()) {
            let token = token(self.option("mediaapitoken", ""))
                .map_err(|e| fault(format!("java.lang.IllegalArgumentException: {e}")))?;
            if token.until <= now() {
                return Err(fault(
                    "java.lang.IllegalArgumentException: Invalid token provided.",
                ));
            }
            *state = Some(token);
        }
        let t = state.as_ref().ok_or_else(crate::timed_out)?;
        header(&mut r, "authorization", &format!("Bearer {}", t.value))?;
        if let Some(origin) = &t.extra {
            header(&mut r, "origin", &format!("https://{origin}"))?;
        }
        drop(state);
        self.json(r).await
    }
    pub(super) async fn apple(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        let preview = s.starts_with("amprev:");
        let s = s.strip_prefix("amprev:").unwrap_or(s);
        let default = self.option("countrycode", "us");
        if let Some(q) = s.strip_prefix("amsearch:") {
            let v = self
                .am(
                    default,
                    &format!("search?term={}&limit=25&extend=artistUrl", enc(q.trim())),
                )
                .await?;
            return Ok(search(list(&v["results"]["songs"], preview)));
        }
        let address = pattern!(
            r"(?:https?://)?(?:www\.)?music\.apple\.com/(?:([a-zA-Z]{2})/)?(album|playlist|artist|song)(?:/[\p{L}0-9%-]+)?/([a-zA-Z0-9.-]+)(?:\?i=([0-9]+))?"
        );
        let Some(c) = address.captures(s) else {
            return Ok(None);
        };
        let country = c.get(1).map_or(default, |m| m.as_str());
        let (kind, id) = if &c[2] == "album"
            && let Some(n) = c.get(4)
        {
            ("song", n.as_str())
        } else {
            (&c[2], &c[3])
        };
        let path = format!("{kind}s/{id}");
        let detail = match kind {
            "song" | "album" => "?extend=artistUrl",
            "artist" => "/view/top-songs",
            _ => "",
        };
        let v = self.am(country, &format!("{path}{detail}")).await?;
        let first = &v["data"][0];
        if first.is_null() {
            return Ok(empty());
        }
        let a = &first["attributes"];
        if kind == "song" {
            let mut image = None;
            if let Some(s) = a["artistUrl"].as_str().filter(|s| {
                !s.is_empty()
                    && !s.starts_with(
                        "https://music.apple.com/WebObjects/MZStore.woa/wa/viewCollaboration",
                    )
            }) && let Some(id) = s.rsplit('/').next()
            {
                let response = self
                    .am(default, &format!("artists?ids={}", enc(id)))
                    .await?;
                image = art(&response["data"][0]["attributes"]);
            }
            return Ok(one(track(first, preview, image)));
        }
        if kind == "artist" {
            let meta = self.am(country, &path).await?;
            let artist = &meta["data"][0]["attributes"];
            let name = string(&artist["name"]);
            let rows = list(&v, preview);
            let n = rows.len() as i64;
            return Ok(playlist(
                kind,
                format!("{name}'s Top Tracks"),
                rows,
                text(&a["url"]),
                art(artist),
                Some(name),
                Some(n),
            ));
        }
        let album = kind == "album";
        let total = number(&a["trackCount"], 0);
        let limit = self.limit(
            if album {
                "albumloadlimit"
            } else {
                "playlistloadlimit"
            },
            6,
        );
        let extra = if album { "" } else { "&extend=artistUrl" };
        let rows = pages(total, 300, limit, page, |offset| {
            let p = format!("{path}/tracks?limit=300&offset={offset}{extra}");
            async move {
                let v = self.am(country, &p).await?;
                Ok((list(&v, preview), !v["next"].is_null()))
            }
        })
        .await?;
        if rows.is_empty() {
            return Ok(empty());
        }
        Ok(playlist(
            kind,
            string(&a["name"]),
            rows,
            text(&a["url"]),
            art(a),
            text(&a[if album { "artistName" } else { "curatorName" }]),
            Some(total),
        ))
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"data":[{"id":"7","attributes":{"name":"É","artistName":"Z","url":"https://a.com/%C3%A9?i=9","artwork":{"url":"a/{w}"}}}]}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                list(&v, false);
            }
        },
    );
    sites::mutate("a.eyJleHAiOjEwfQ.c", |s| {
        let _ = token(s);
    });
}
