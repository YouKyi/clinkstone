use super::*;

fn track(v: &Value) -> Option<Track> {
    let url = text(&v["url"]).filter(|s| !s.is_empty())?;
    let album = &v["album"];
    let identifier = format!("{}_{}", text(&v["owner_id"])?, text(&v["id"])?);
    let artist_url =
        text(&v["main_artists"][0]["domain"]).map(|s| format!("https://vk.com/artist/{s}"));
    let album_url = (!album.is_null()).then(|| {
        format!(
            "https://vk.com/music/album/{}_{}",
            nullable(&album["owner_id"]),
            nullable(&album["id"])
        )
    });
    Details {
        album: text(&album["title"]),
        album_url,
        artist_url,
        preview_url: Some(url),
        ..Default::default()
    }
    .track(
        "vkmusic",
        TrackInfo {
            title: text(&v["title"])?,
            author: text(&v["artist"])?,
            length: seconds(&v["duration"]),
            is_stream: false,
            uri: Some(format!("https://vk.com/audio{identifier}")),
            identifier,
            artwork_url: text(&album["thumb"]["photo_600"]),
            isrc: None,
        },
    )
}
pub(super) fn list(v: &Value) -> Vec<Track> {
    tracks(values(&v["items"]).map(track))
}
impl Api {
    pub(super) async fn vk_json(&self, method: &str, query: &str) -> Result<Value> {
        let mut req = Request::get(format!(
            "https://api.vk.com/method/audio.{method}?v=5.199&{query}&access_token={}",
            enc(self.option("usertoken", ""))
        ));
        header(&mut req, "content-type", "application/json")?;
        let mut v = self.json(req).await?;
        Ok(v.get_mut("response").map(Value::take).unwrap_or_default())
    }
    pub(super) async fn vk_stream(&self, id: &str) -> Result<String> {
        let resp = self
            .vk_json("getById", &format!("audios={}", enc(id)))
            .await?;
        if resp[0].is_null() {
            return Err(crate::playing(format!(
                "java.lang.IllegalStateException: Empty response for track {id}"
            )));
        }
        text(&resp[0]["url"])
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                crate::playing(format!(
                    "java.lang.IllegalStateException: No download url found for track {id}"
                ))
            })
    }
    pub(super) async fn vk(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        if let Some(q) = s.strip_prefix("vksearch:") {
            return Ok(search(list(
                &self
                    .vk_json("search", &format!("q={}&sort=2", enc(q)))
                    .await?,
            )));
        }
        if let Some(q) = s.strip_prefix("vkrec:") {
            let v = self
                .vk_json(
                    "getRecommendations",
                    &format!(
                        "target_audio={}&count={}",
                        enc(q),
                        self.limit("recommendationloadlimit", 1)
                    ),
                )
                .await?;
            return Ok(recommendations("Vk Music", list(&v), None, None));
        }
        let address = pattern!(
            r"(?:https?://)?(?:www\.)?vk\.(?:com|ru)/(?:audios[0-9]+\?q=[^&]+&z=audio_playlist|music/(?:playlist|album)/)(-?[A-Za-z0-9]+)_(-?[A-Za-z0-9]+)(_[^/?#]*)?"
        );
        if let Some(c) = address.captures(s) {
            let owner = &c[1];
            let id = &c[2];
            let mut query = format!("owner_id={owner}");
            if let Some(key) = c.get(3) {
                query.push_str(&format!("&access_key={}", enc(key.as_str())));
            }
            let range = page.as_ref().map_or_else(
                || format!("count={}", self.limit("playlistloadlimit", 1) * 50),
                |p| format!("count={}&offset={}", p.size.min(100), p.current.offset),
            );
            let data = self
                .vk_json("get", &format!("{query}&album_id={id}&{range}"))
                .await?;
            let mut rows = list(&data);
            if let Some(p) = page {
                p.advance(
                    &mut rows,
                    values(&data["items"]).count(),
                    number(&data["count"], 0),
                );
            }
            if rows.is_empty() {
                return Ok(empty());
            }
            let meta = self
                .vk_json("getPlaylistById", &format!("{query}&playlist_id={id}"))
                .await?;
            let kind = if number(&meta["type"], 0) == 1 {
                "album"
            } else {
                "playlist"
            };
            let author = names(&meta["main_artists"]);
            let art =
                text(&meta["photo"]["photo_600"]).or_else(|| text(&meta["thumbs"][0]["photo_600"]));
            let count = rows.len() as i64;
            return Ok(playlist(
                kind,
                string(&meta["title"]),
                rows,
                Some(format!("https://vk.com/music/{kind}/{owner}_{id}")),
                art,
                (!author.is_empty()).then_some(author),
                Some(count),
            ));
        }
        if let Some(c) =
            pattern!(r"(?:https?://)?(?:www\.)?vk\.(?:com|ru)/audio(-?[0-9]+_-?[0-9]+)").captures(s)
        {
            let v = self
                .vk_json("getById", &format!("audios={}", &c[1]))
                .await?;
            return Ok(track(&v[0]).map_or_else(empty, |t| one(Some(t))));
        }
        let Some(c) =
            pattern!(r"(?:https?://)?(?:www\.)?vk\.(?:com|ru)/artist/([^/?#]+)").captures(s)
        else {
            return Ok(None);
        };
        let query = format!("artist_id={}", enc(&c[1]));
        let range = page.as_ref().map_or_else(
            || format!("count={}", self.limit("artistloadlimit", 1) * 20),
            |p| format!("count={}&offset={}", p.size.min(100), p.current.offset),
        );
        let data = self
            .vk_json("getAudiosByArtist", &format!("{query}&{range}"))
            .await?;
        let mut rows = list(&data);
        if let Some(p) = page {
            p.advance(
                &mut rows,
                values(&data["items"]).count(),
                number(&data["count"], 0),
            );
        }
        if rows.is_empty() {
            return Ok(empty());
        }
        let meta = self.vk_json("getArtistById", &query).await?;
        if meta.is_null() {
            return Ok(empty());
        }
        let author = string(&meta["name"]);
        let count = rows.len() as i64;
        Ok(playlist(
            "artist",
            format!("{author}'s Top Tracks"),
            rows,
            Some(format!(
                "https://vk.com/artist/{}",
                nullable(&meta["domain"])
            )),
            None,
            Some(author),
            Some(count),
        ))
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"items":[{"url":"https://a.com/1","id":9,"owner_id":-2,"title":"😀","artist":"b","duration":5}]}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                list(&v);
            }
        },
    );
}
