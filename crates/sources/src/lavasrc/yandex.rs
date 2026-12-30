use super::*;

pub(super) fn cover(v: &Value) -> Option<String> {
    [
        &v["ogImage"],
        &v["coverUri"],
        &v["cover"]["uri"],
        &v["cover"]["itemsUri"][0],
    ]
    .into_iter()
    .find_map(text)
    .map(|s| format!("https://{}", s.replace("%%", "400x400")))
}
pub(super) fn track(v: &Value, domain: &str) -> Option<Track> {
    let v = v.get("track").filter(|t| !t.is_null()).unwrap_or(v);
    if !boolean(&v["available"], false) {
        return None;
    }
    let id = text(&v["id"])?;
    let base = format!("https://music.yandex.{domain}");
    let artist = &v["artists"][0];
    let album = &v["albums"][0];
    let author = if v["major"]["name"] == "PODCASTS" {
        text(&album["title"])?
    } else if !artist.is_null() {
        names(&v["artists"])
    } else if !v["matchedTrack"].is_null() {
        names(&v["matchedTrack"]["artists"])
    } else {
        "Unknown".into()
    };
    Details {
        album: text(&album["title"]),
        album_url: text(&album["id"]).map(|s| format!("{base}/album/{s}")),
        artist_url: text(&artist["id"]).map(|s| format!("{base}/artist/{s}")),
        artist_art: cover(artist),
        ..Default::default()
    }
    .track(
        "yandexmusic",
        TrackInfo {
            uri: Some(format!("{base}/track/{id}")),
            identifier: id,
            title: text(&v["title"])?,
            author,
            length: number(&v["durationMs"], 0),
            is_stream: false,
            artwork_url: cover(v),
            isrc: None,
        },
    )
}
impl Api {
    pub(super) async fn ym(&self, path: &str) -> Result<Value> {
        let mut r = Request::get(format!("https://api.music.yandex.net/{path}"));
        header(&mut r, "accept", "application/json")?;
        header(
            &mut r,
            "authorization",
            &format!("OAuth {}", self.option("accesstoken", "")),
        )?;
        header(&mut r, "user-agent", "Yandex-Music-API")?;
        header(
            &mut r,
            "x-yandex-music-client",
            "YandexMusicAndroid/24023621",
        )?;
        let mut v = self.json(r).await?;
        Ok(v.get_mut("result").map(Value::take).unwrap_or_default())
    }
    pub(super) async fn ym_stream(&self, id: &str) -> Result<Option<String>> {
        let id = id
            .parse::<u64>()
            .map_err(|_| crate::playing("java.lang.IllegalArgumentException: Invalid track"))?;
        let v = self.ym(&format!("tracks/{id}/download-info")).await?;
        if values(&v).next().is_none() {
            return Err(crate::playing(format!(
                "java.lang.IllegalStateException: No download URL found for track {id}"
            )));
        }
        let entry = values(&v)
            .filter(|v| v["codec"] == "mp3")
            .max_by_key(|v| number(&v["bitrateInKbps"], 0))
            .ok_or_else(|| {
                crate::playing(format!(
                    "java.lang.IllegalStateException: No download Mp3 item URL found for track {id}"
                ))
            })?;
        if let Some(url) = text(&entry["directLink"]).or_else(|| text(&entry["url"])) {
            return Ok(Some(url));
        }
        let Some(info) = text(&entry["downloadInfoUrl"]) else {
            return Ok(None);
        };
        let res = self.client.request(Request::get(info)).await?;
        res.require_success("downloadinfo-xml-page")?;
        let body = res.bytes(64 << 10).await?;
        let xml = std::str::from_utf8(&body).unwrap_or_default();
        if xml.is_empty() {
            return Err(crate::playing(format!(
                "java.lang.IllegalStateException: No downloadInfo found for track {id}"
            )));
        }
        Ok(download_url(xml))
    }
    pub(super) async fn yandex(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        if let Some(q) = s.strip_prefix("ymsearch:") {
            let v = self
                .ym(&format!("search?text={}&type=track&page=0", enc(q)))
                .await?;
            return Ok(search(tracks(
                values(&v["tracks"]["results"]).map(|t| track(t, "com")),
            )));
        }
        if let Some(id) = s.strip_prefix("ymrec:") {
            if id.parse::<i64>().is_err() {
                return Err(fault(
                    "java.lang.IllegalArgumentException: The yandex music track identifier must be a number",
                ));
            }
            let v = self.ym(&format!("tracks/{id}/similar")).await?;
            return Ok(recommendations(
                "Yandex Music",
                tracks(values(&v["similarTracks"]).map(|t| track(t, "com"))),
                None,
                None,
            ));
        }
        let address = pattern!(
            r"(?:https?://)?music\.yandex\.(ru|com|kz|by)/(?:(artist|album|track)/([0-9]+)(?:/track/([0-9]+))?|(users/[0-9A-Za-z@.-]+/playlists/[0-9]+)|playlists/([0-9A-Za-z.-]+))"
        );
        let Some(c) = address.captures(s) else {
            return Ok(None);
        };
        let domain = &c[1];
        let base = format!("https://music.yandex.{domain}");
        let mut kind = c.get(2).map_or("playlist", |m| m.as_str());
        let mut id = c.get(3).map_or("", |m| m.as_str());
        if kind == "album"
            && let Some(n) = c.get(4)
        {
            kind = "track";
            id = n.as_str();
        }
        let range = |step: usize, limit| match &page {
            Some(p) => format!("page-size={step}&page={}", p.current.offset / step),
            None => format!("page-size={}", step * self.limit(limit, 1)),
        };
        let mut following = None;
        let (mut rows, title, url, art, author) = match kind {
            "track" => {
                let v = self.ym(&format!("tracks/{id}")).await?;
                return Ok(if boolean(&v[0]["available"], false) {
                    one(track(&v[0], domain))
                } else {
                    empty()
                });
            }
            "album" => {
                let v = self
                    .ym(&format!(
                        "albums/{id}/with-tracks?{}",
                        range(50, "albumloadlimit")
                    ))
                    .await?;
                if let Some(p) = &page {
                    let end = p.current.offset + 50;
                    following = ((end as i64)
                        < number(&v["pager"]["total"], number(&v["trackCount"], 0)))
                    .then_some(end);
                }
                (
                    tracks(
                        values(&v["volumes"])
                            .flat_map(values)
                            .map(|t| track(t, domain)),
                    ),
                    string(&v["title"]),
                    format!("{base}/album/{id}"),
                    cover(&v),
                    text(&v["artists"][0]["name"]),
                )
            }
            "artist" => {
                let v = self
                    .ym(&format!(
                        "artists/{id}/tracks?{}",
                        range(10, "artistloadlimit")
                    ))
                    .await?;
                if let Some(p) = &page {
                    let end = p.current.offset + 10;
                    following = ((end as i64)
                        < number(&v["pager"]["total"], number(&v["trackCount"], 0)))
                    .then_some(end);
                }
                let rows = tracks(values(&v["tracks"]).map(|t| track(t, domain)));
                if rows.is_empty() {
                    return Ok(empty());
                }
                let meta = self.ym(&format!("artists/{id}")).await?;
                if meta.is_null() {
                    return Ok(empty());
                }
                let a = &meta["artist"];
                let author = string(&a["name"]);
                (
                    rows,
                    format!("{author}'s Top Tracks"),
                    format!("{base}/artist/{id}"),
                    cover(a),
                    Some(author),
                )
            }
            _ => {
                let (path, url) = if let Some(p) = c.get(5) {
                    (p.as_str().to_owned(), format!("{base}/{}", p.as_str()))
                } else if let Some(uuid) = c.get(6) {
                    (
                        format!("playlist/{}", uuid.as_str()),
                        format!("{base}/playlists/{}", uuid.as_str()),
                    )
                } else {
                    return Ok(None);
                };
                let v = self
                    .ym(&format!(
                        "{path}?{}&rich-tracks=true",
                        range(100, "playlistloadlimit")
                    ))
                    .await?;
                if let Some(p) = &page {
                    let end = p.current.offset + 100;
                    following = ((end as i64)
                        < number(&v["pager"]["total"], number(&v["trackCount"], 0)))
                    .then_some(end);
                }
                let author = text(&v["owner"]["name"]);
                let title = if number(&v["kind"], 0) == 3 {
                    format!(
                        "{}'s liked songs",
                        author
                            .clone()
                            .unwrap_or_else(|| string(&v["owner"]["login"]))
                    )
                } else {
                    string(&v["title"])
                };
                (
                    tracks(values(&v["tracks"]).map(|t| track(t, domain))),
                    title,
                    url,
                    cover(&v),
                    author,
                )
            }
        };
        if let Some(p) = page {
            p.slice(&mut rows, following);
        }
        let n = rows.len() as i64;
        Ok(if n == 0 {
            empty()
        } else {
            playlist(kind, title, rows, Some(url), art, author, Some(n))
        })
    }
}
fn download_url(xml: &str) -> Option<String> {
    let url = http::data::between(xml, "<url>", "</url>")?;
    Some(quick_xml::escape::unescape(url).ok()?.into_owned())
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"available":true,"id":5,"title":"b","artists":[{"name":"a"}],"coverUri":"x/%%"}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                track(&v, "ru");
            }
        },
    );
    sites::mutate("<url>https://audio.test/x</url>", |s| {
        download_url(s);
    });
}
