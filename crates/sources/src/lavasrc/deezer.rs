use super::*;
const API: &str = "https://api.deezer.com/2.0";
const GW: &str = "https://www.deezer.com/ajax/gw-light.php";
fn image(v: &Value) -> String {
    format!(
        "https://cdn-images.dzcdn.net/images/cover/{}/1000x1000-000000-80-0-0.jpg",
        nullable(v)
    )
}
fn track(v: &Value, preview: bool, artist_art: Option<&Value>) -> Option<Track> {
    let id = text(&v["id"])?;
    let artist = &v["artist"];
    let album = &v["album"];
    Details {
        album: text(&album["title"]),
        album_url: Some(format!(
            "https://www.deezer.com/album/{}",
            nullable(&album["id"])
        )),
        artist_url: Some(format!(
            "https://www.deezer.com/artist/{}",
            nullable(&artist["id"])
        )),
        artist_art: text(artist_art.unwrap_or(&artist["picture_xl"])),
        preview_url: text(&v["preview"]),
        preview,
    }
    .track(
        "deezer",
        TrackInfo {
            title: string(&v["title"]),
            author: string(&artist["name"]),
            length: if preview {
                30000
            } else {
                seconds(&v["duration"])
            },
            uri: Some(format!("https://deezer.com/track/{id}")),
            identifier: id,
            is_stream: false,
            artwork_url: Some(text(&album["cover_xl"]).unwrap_or_else(|| image(&v["md5_image"]))),
            isrc: text(&v["isrc"]),
        },
    )
}
fn recommendation(v: &Value, preview: bool) -> Option<Track> {
    let id = text(&v["SNG_ID"])?;
    Details {
        album: text(&v["ALB_TITLE"]),
        album_url: Some(format!(
            "https://www.deezer.com/album/{}",
            nullable(&v["ALB_ID"])
        )),
        artist_url: Some(format!(
            "https://www.deezer.com/artist/{}",
            nullable(&v["ART_ID"])
        )),
        artist_art: Some(image(&v["ARTISTS"][0]["ART_PICTURE"])),
        preview_url: text(&v["MEDIA"][0]["HREF"]),
        preview,
    }
    .track(
        "deezer",
        TrackInfo {
            title: text(&v["SNG_TITLE"])?,
            author: text(&v["ART_NAME"])?,
            length: if preview {
                30000
            } else {
                seconds(&v["DURATION"])
            },
            uri: Some(format!("https://deezer.com/track/{id}")),
            identifier: id,
            is_stream: false,
            artwork_url: Some(image(&v["ALB_PICTURE"])),
            isrc: text(&v["ISRC"]),
        },
    )
}
pub(super) fn list(v: &Value, preview: bool, art: Option<&Value>) -> Vec<Track> {
    tracks(
        values(&v["data"])
            .filter(|t| t["type"] == "track")
            .map(|t| track(t, preview, art)),
    )
}
impl Api {
    pub(super) async fn dz(&self, path: &str) -> Result<Value> {
        let mut r = Request::get(format!("{API}/{path}"));
        header(&mut r, "accept", "application/json")?;
        self.json(r).await
    }
    pub(super) async fn dz_private(&self, method: &str, payload: &Value) -> Result<Value> {
        let mut state = self.token.lock().await;
        if state.as_ref().is_none_or(|t| t.until <= now()) {
            let mut r = Request::get(format!(
                "{GW}?method=deezer.getUserData&input=3&api_version=1.0&api_token="
            ));
            r.method = Method::POST;
            r.cookies = false;
            let response = self.client.without_redirects(r).await?;
            response.require_success("deezer.getUserData")?;
            let cookie = |key: &str| {
                response
                    .headers
                    .get_all("set-cookie")
                    .iter()
                    .filter_map(|s| s.to_str().ok())
                    .filter_map(|s| s.split(';').next())
                    .find_map(|s| s.strip_prefix(key))
                    .map(str::to_owned)
            };
            let sid = cookie("sid=")
                .ok_or_else(|| fault("java.io.IOException: Failed to find sid cookie"))?;
            let uniq = cookie("dzr_uniq_id=")
                .ok_or_else(|| fault("java.io.IOException: Failed to find dzr uniq id cookie"))?;
            let v = sites::json(&response.bytes(sites::MAX_PAGE).await?)?;
            let value = text(&v["results"]["checkForm"]).ok_or_else(|| {
                fault("java.lang.IllegalStateException: Failed to get user token")
            })?;
            *state = Some(Token {
                value,
                extra: Some(format!("sid={sid}; dzr_uniq_id={uniq}")),
                until: now() + 3600,
            });
        }
        let t = state.as_ref().ok_or_else(crate::timed_out)?;
        let token = enc(&t.value);
        let mut r = if method == "song.getLyrics" {
            // The 4.8.3 JAR passes the identifier by GET for the lyrics.
            Request::get(format!(
                "{GW}?method=song.getLyrics&api_version=1.0&api_token={token}&sng_id={}",
                enc(&string(&payload["sng_id"]))
            ))
        } else {
            post(
                &format!("{GW}?method={method}&input=3&api_version=1.0&api_token={token}"),
                payload.to_string(),
                "application/json",
            )?
        };
        header(&mut r, "cookie", t.extra.as_deref().unwrap_or_default())?;
        drop(state);
        self.json(r).await
    }
    pub(super) async fn deezer(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        let preview = s.starts_with("dzprev:");
        let s = s.strip_prefix("dzprev:").unwrap_or(s);
        if let Some(q) = s.strip_prefix("dzsearch:") {
            let v = self.dz(&format!("search?q={}", enc(q))).await?;
            return Ok(search(list(&v, preview, None)));
        }
        if let Some(q) = s.strip_prefix("dzisrc:") {
            let v = self.dz(&format!("track/isrc:{}", enc(q))).await?;
            return Ok(if v["id"].is_null() {
                empty()
            } else {
                one(track(&v, preview, None))
            });
        }
        if let Some(q) = s.strip_prefix("dzrec:") {
            let (method, payload) = if let Some(seed) = q.strip_prefix("artist=") {
                let Ok(id) = seed.parse::<i64>() else {
                    return Ok(empty());
                };
                ("song.getSmartRadio", json!({"art_id":id}))
            } else {
                let Ok(id) = q.strip_prefix("track=").unwrap_or(q).parse::<i64>() else {
                    return Ok(empty());
                };
                (
                    "song.getSearchTrackMix",
                    json!({"sng_id":id,"start_with_input_track":"true"}),
                )
            };
            let v = self.dz_private(method, &payload).await?;
            let rows = tracks(values(&v["results"]["data"]).map(|t| recommendation(t, preview)));
            return Ok(recommendations("Deezer", rows, None, None));
        }
        let shared;
        let s = if s.starts_with("https://deezer.page.link/")
            || s.starts_with("https://link.deezer.com/")
        {
            let mut req = Request::get(s);
            req.cookies = false;
            let res = self.client.without_redirects(req).await?;
            if !matches!(res.status, 301 | 302) {
                return Ok(None);
            }
            let Some(u) = res.header("location").and_then(|u| Url::parse(&u).ok()) else {
                return Ok(None);
            };
            let target = u
                .query_pairs()
                .find(|(k, _)| k == "dest")
                .and_then(|(_, v)| Url::parse(&v).ok())
                .unwrap_or(u);
            if target.path().ends_with("/404") {
                return Ok(None);
            }
            shared = target;
            shared.as_str()
        } else {
            s
        };
        let address = pattern!(
            r"(?:https?://)?(?:www\.)?deezer\.com/(?:[a-zA-Z]{2}/)?(track|album|playlist|artist)/([0-9]+)"
        );
        let Some(c) = address.captures(s) else {
            return Ok(None);
        };
        let (kind, id) = (&c[1], &c[2]);
        let v = self.dz(&format!("{kind}/{id}")).await?;
        if v.is_null() {
            return Ok(empty());
        }
        if kind == "track" {
            return Ok(one(track(&v, preview, None)));
        }
        if kind != "artist" && v["tracks"]["data"][0].is_null() {
            return Ok(empty());
        }
        let (path, art, author, artist) = match kind {
            "album" => (
                "tracks?limit=10000",
                &v["cover_xl"],
                &v["contributors"][0]["name"],
                Some(&v["artist"]["picture_xl"]),
            ),
            "artist" => (
                "top?limit=50",
                &v["picture_xl"],
                &v["name"],
                Some(&v["picture_xl"]),
            ),
            _ => (
                "tracks?limit=10000",
                &v["picture_xl"],
                &v["creator"]["name"],
                None,
            ),
        };
        let address = match &page {
            Some(p) => format!(
                "{kind}/{id}/{}?limit={}&index={}",
                if kind == "artist" { "top" } else { "tracks" },
                p.size.min(100),
                p.current.offset
            ),
            None => format!("{kind}/{id}/{path}"),
        };
        let data = self.dz(&address).await?;
        let mut rows = list(&data, preview, artist);
        if let Some(p) = page {
            let count = values(&data["data"]).count();
            let more = !data["next"].is_null()
                || number(&data["total"], 0) > (p.current.offset + count) as i64;
            p.slice(
                &mut rows,
                (count > 0 && more).then_some(p.current.offset + count),
            );
        }
        let (title, n) = if kind == "artist" {
            if rows.is_empty() {
                return Ok(empty());
            }
            (
                format!("{}'s Top Tracks", nullable(author)),
                rows.len() as i64,
            )
        } else {
            (string(&v["title"]), number(&v["nb_tracks"], 0))
        };
        Ok(playlist(
            kind,
            title,
            rows,
            text(&v["link"]),
            text(art),
            text(author),
            Some(n),
        ))
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"data":[{"type":"track","id":9,"title":"s","artist":{"name":"A"},"duration":2}]}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                list(&v, true, None);
            }
        },
    );
    sites::mutate(r#"{"SNG_ID":1,"SNG_TITLE":"s","ART_NAME":"a"}"#, |s| {
        if let Ok(v) = sites::json(s.as_bytes()) {
            recommendation(&v, false);
        }
    });
}
