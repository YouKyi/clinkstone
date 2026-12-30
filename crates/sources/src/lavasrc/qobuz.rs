use super::*;
use md5::{Digest, Md5};

const BASE: &str = "https://www.qobuz.com/api.json/0.2/";
fn track(v: &Value, album: Option<&Value>) -> Option<Track> {
    let id = text(&v["id"])?;
    let album = album.unwrap_or(&v["album"]);
    let (a, author) = if v["artist"].is_object() {
        (&v["artist"], text(&v["artist"]["name"]["display"])?)
    } else {
        (&album["artist"], text(&album["artist"]["name"])?)
    };
    Details {
        album: text(&album["title"]),
        album_url: text(&album["id"]).map(|id| format!("https://open.qobuz.com/album/{id}")),
        artist_url: Some(format!(
            "https://open.qobuz.com/artist/{}",
            nullable(&a["id"])
        )),
        artist_art: text(&album["artist"]["image"]),
        ..Default::default()
    }
    .track(
        "qobuz",
        TrackInfo {
            uri: Some(format!("https://open.qobuz.com/track/{id}")),
            identifier: id,
            title: text(&v["title"])?,
            author,
            length: seconds(&v["duration"]),
            is_stream: false,
            artwork_url: text(&album["image"]["large"]),
            isrc: text(&v["isrc"]),
        },
    )
}
fn list(v: &Value, album: bool) -> Vec<Track> {
    tracks(values(&v["tracks"]["items"]).map(|t| track(t, album.then_some(v))))
}
impl Api {
    async fn qb(&self, path: &str, payload: Option<String>) -> Result<Value> {
        let url = format!("{BASE}{path}");
        let mut r = if let Some(body) = payload {
            post(&url, body, "text/plain; charset=UTF-8")?
        } else {
            Request::get(url)
        };
        let app = self.option("appid", "");
        if app.is_empty() {
            return Err(fault(
                "java.lang.IllegalStateException: Qobuz appId must be set",
            ));
        }
        header(&mut r, "accept", "application/json")?;
        header(&mut r, "x-app-id", app)?;
        header(
            &mut r,
            "x-user-auth-token",
            self.option("useroauthtoken", ""),
        )?;
        self.json(r).await
    }
    pub(super) async fn qb_stream(&self, id: &str) -> Result<String> {
        let fail =
            || crate::playing("java.lang.IllegalStateException: Failed to get track media URI");
        let secret = self.option("appsecret", "");
        if secret.is_empty() {
            return Err(fail());
        }
        let ts = now();
        let n = id.parse::<i32>().map_err(|_| fail())?;
        let sig = Md5::digest(format!(
            "trackgetFileUrlformat_id5intentstreamtrack_id{n}{ts}{secret}"
        ));
        let sig = u128::from_be_bytes(sig.into());
        let v=self.qb(&format!("track/getFileUrl?request_ts={ts}&request_sig={sig:032x}&track_id={id}&format_id=5&intent=stream"),None).await?;
        let url = text(&v["url"]).ok_or_else(fail)?;
        if !v["sample"].is_null() && boolean(&v["sample"], true) {
            return Err(crate::playing(
                "java.lang.IllegalStateException: Premium account required to play the whole track",
            ));
        }
        Ok(url)
    }
    pub(super) async fn qobuz(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        if let Some(q) = s
            .strip_prefix("qbsearch:")
            .or_else(|| s.strip_prefix("qbisrc:"))
        {
            let v = self
                .qb(
                    &format!("catalog/search?query={}&limit=15&type=tracks", enc(q)),
                    None,
                )
                .await?;
            let first = &v["tracks"]["items"][0];
            return Ok(if first.is_null() {
                empty()
            } else if s.starts_with("qbisrc:") {
                one(track(first, None))
            } else {
                search(list(&v, false))
            });
        }
        if let Some(q) = s.strip_prefix("qbrec:") {
            let seed = self
                .qb(&format!("track/get?track_id={}", enc(q)), None)
                .await?;
            if seed.is_null() {
                return Ok(empty());
            }
            let Ok(id) = q.parse::<i64>() else {
                return Ok(empty());
            };
            let artist = number(&seed["performer"]["id"], 0);
            let payload = json!({"limit":50,"listened_tracks_ids":[id],"track_to_analysed":[{"track_id":id,"artist_id":artist}]});
            let v = self
                .qb("dynamic/suggest", Some(payload.to_string()))
                .await?;
            return Ok(recommendations(
                "Qobuz",
                list(&v, false),
                None,
                Some("Qobuz"),
            ));
        }
        let address = pattern!(
            r"https?://(?:www\.|play\.|open\.)?qobuz\.com/(?:[a-z]{2}-[a-z]{2}/)?(album|playlist|track|artist)/(?:.+?/)?([a-zA-Z0-9]+)"
        );
        let Some(c) = address.captures(s) else {
            return Ok(None);
        };
        let (kind, id) = (&c[1], &c[2]);
        let offset = page.as_ref().map_or(0, |p| p.current.offset);
        let limit = page
            .as_ref()
            .map_or(if kind == "album" { 500 } else { 1000 }, |p| p.size);
        let path = match kind {
            "album" => format!("album/get?album_id={id}&limit={limit}&offset={offset}"),
            "playlist" => {
                format!("playlist/get?playlist_id={id}&limit={limit}&offset={offset}&extra=tracks")
            }
            "artist" => format!("artist/page?artist_id={id}"),
            _ => format!("track/get?track_id={id}"),
        };
        let v = self.qb(&path, None).await?;
        if v.is_null() {
            return Ok(empty());
        }
        let link = Some(format!("https://open.qobuz.com/{kind}/{id}"));
        let (mut rows, title, url, art, author) = match kind {
            "album" => (
                list(&v, true),
                string(&v["title"]),
                link,
                text(&v["image"]["large"]),
                text(&v["artist"]["name"]),
            ),
            "playlist" => (
                list(&v, false),
                string(&v["name"]),
                text(&v["url"]),
                text(&v["images300"][0]),
                text(&v["owner"]["name"]),
            ),
            "artist" => {
                let author = string(&v["name"]["display"]);
                let art = text(&v["images"]["potrait"]["hash"])
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        format!("https://static.qobuz.com/images/artists/covers/large/{s}.jpg")
                    });
                (
                    tracks(values(&v["top_tracks"]).map(|t| track(t, None))),
                    format!("{author}'s Top Tracks"),
                    link,
                    art,
                    Some(author),
                )
            }
            _ => return Ok(one(track(&v, None))),
        };
        let mut n = rows.len() as i64;
        if let Some(page) = page
            && matches!(kind, "album" | "playlist")
        {
            n = number(&v["tracks"]["total"], n);
            page.advance(&mut rows, values(&v["tracks"]["items"]).count(), n);
        }
        Ok(if rows.is_empty() {
            empty()
        } else {
            playlist(kind, title, rows, url, art, author, Some(n))
        })
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"artist":{"name":"A"},"tracks":{"items":[{"id":7,"title":"B","duration":5}]}}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                list(&v, true);
                list(&v, false);
            }
        },
    );
}
