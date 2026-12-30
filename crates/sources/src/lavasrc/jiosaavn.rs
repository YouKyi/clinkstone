use super::*;

const API: &str = "https://www.jiosaavn.com/api.php?__call=";
fn clean(v: &Value) -> Option<String> {
    Some(text(v)?.replace("&quot;", "").replace("&amp;", ""))
}
fn image(v: &Value) -> Option<String> {
    Some(text(&v["image"])?.replace("150x150", "500x500"))
}
fn track(v: &Value, preview: bool, meta: bool) -> Option<Track> {
    let d = if meta { &v["more_info"] } else { v };
    let artists = &d["artistMap"];
    let rows = if artists["primary_artists"][0].is_null() {
        &artists["artists"]
    } else {
        &artists["primary_artists"]
    };
    let author = if meta {
        if rows[0].is_null() {
            clean(&d["music"])?
        } else {
            names(rows)
        }
    } else {
        clean(&v["primary_artists"])
            .filter(|s| !s.is_empty())
            .or_else(|| clean(&v["singers"]))?
    };
    let preview_url = if meta {
        text(&d["vlink"])
    } else {
        text(&v["media_preview_url"])
    }
    .or_else(|| text(&v["vlink"]));
    Details {
        album: clean(&d["album"]),
        album_url: text(&d["album_url"]),
        artist_url: text(&rows[0]["perma_url"]),
        artist_art: image(&rows[0]),
        preview_url,
        preview,
    }
    .track(
        "jiosaavn",
        TrackInfo {
            title: clean(&v[if meta { "title" } else { "song" }])?,
            author,
            length: if preview {
                30000
            } else {
                number(&d["duration"], 30000).wrapping_mul(1000)
            },
            identifier: text(&v["id"])?,
            is_stream: false,
            uri: text(&v["perma_url"]),
            artwork_url: image(v),
            isrc: None,
        },
    )
}
impl Api {
    async fn js(&self, path: &str) -> Result<Value> {
        let mut r = Request::get(format!("{API}{path}"));
        header(&mut r, "accept", "application/json")?;
        self.json(r).await
    }
    async fn js_rec(&self, seed: &str) -> Outcome {
        let id = enc(&json!([seed]).to_string());
        let meta=self.js(&format!("webradio.createEntityStation&api_version=4&_format=json&_marker=0&ctx=android&entity_id={id}&entity_type=queue")).await?;
        if let Some(station) = text(&meta["stationid"]).filter(|s| !s.is_empty()) {
            let v=self.js(&format!("webradio.getSong&api_version=4&_format=json&_marker=0&ctx=android&stationid={}&k=20",enc(&station))).await?;
            let rows = tracks(
                values(&v)
                    .filter(|v| v.is_object())
                    .map(|v| track(&v["song"], false, true)),
            );
            if v["error"].is_null() && !rows.is_empty() {
                return Ok(recommendations(
                    "JioSaavn",
                    rows,
                    Some(seed.into()),
                    Some("Saavn Editor"),
                ));
            }
        }
        let v = self
            .js(&format!(
                "song.getDetails&cc=in&_marker=0%3F_marker%3D0&_format=json&pids={}",
                enc(seed)
            ))
            .await?;
        let Some(ids) = text(&v[seed]["primary_artists_id"]) else {
            return Ok(empty());
        };
        let v=self.js(&format!("search.artistOtherTopSongs&api_version=4&_format=json&_marker=0&ctx=wap6dot0&artist_ids={}&song_id={}&language=unknown",enc(&ids),enc(seed))).await?;
        Ok(recommendations(
            "JioSaavn",
            tracks(values(&v).map(|t| track(t, false, true))),
            Some(seed.into()),
            Some("Saavn Editor"),
        ))
    }
    pub(super) async fn jio(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        let preview = s.starts_with("jsprev:");
        let s = s.strip_prefix("jsprev:").unwrap_or(s);
        if let Some(q) = s.strip_prefix("jssearch:") {
            let v = self
                .js(&format!(
                    "search.getResults&_format=json&_marker=0&cc=in&includeMetaTags=1&q={}",
                    enc(q)
                ))
                .await?;
            return Ok(search(tracks(
                values(&v["results"]).map(|t| track(t, preview, false)),
            )));
        }
        if let Some(seed) = s.strip_prefix("jsrec:") {
            return self.js_rec(seed).await;
        }
        let address = pattern!(
            r"https://www\.jiosaavn\.com/(album|featured|song|s/playlist|artist)/[^/]+/([A-Za-z0-9_,-]+)"
        );
        let Some(c) = address.captures(s) else {
            return Ok(None);
        };
        let (kind, extra) = match &c[1] {
            "featured" | "s/playlist" => ("playlist", "&n=10000"),
            "artist" => ("artist", "&n_song=20"),
            k => (k, ""),
        };
        let id = if &c[1] == "s/playlist" {
            s.rsplit('/').next().unwrap_or_default()
        } else {
            &c[2]
        };
        let range;
        let extra = if kind == "playlist"
            && let Some(p) = &page
        {
            range = format!("&n=50&p={}", 1 + p.current.offset / 50);
            &range
        } else {
            extra
        };
        let v=self.js(&format!("webapi.get&api_version=4&_format=json&_marker=0&ctx=web6dot0&token={}&type={kind}{extra}",enc(id))).await?;
        if kind == "song" {
            if v["songs"][0].is_null() {
                return Ok(empty());
            }
            let t = track(&v["songs"][0], preview, true);
            if preview
                && t.as_ref().is_some_and(|t| {
                    Details::read(&t.source_data).is_ok_and(|d| d.preview_url.is_none())
                })
            {
                return Err(fault(
                    "java.lang.IllegalArgumentException: Attempt to create preview track with null preview URL",
                ));
            }
            return Ok(one(t));
        }
        let mut rows = tracks(
            values(&v[if kind == "artist" { "topSongs" } else { "list" }])
                .map(|t| track(t, preview, true)),
        );
        if kind == "playlist"
            && let Some(p) = page
        {
            let total = number(&v["list_count"], number(&v["more_info"]["song_count"], 0));
            let end = p.current.offset + 50;
            p.slice(&mut rows, ((end as i64) < total).then_some(end));
        }
        let Some(first) = rows.first() else {
            return Ok(empty());
        };
        let (title, url, author) = if kind == "artist" {
            let author = clean(&v["name"]).unwrap_or_default();
            (
                format!("{author}'s Top Tracks"),
                text(&v["urls"]["overview"]),
                Some(author),
            )
        } else {
            let author = if kind == "album" {
                Some(first.info.author.clone())
            } else {
                text(&v["more_info"]["firstname"])
                    .filter(|s| !s.is_empty())
                    .or_else(|| text(&v["more_info"]["username"]))
            };
            (
                clean(&v["title"]).unwrap_or_default(),
                text(&v["perma_url"]),
                author,
            )
        };
        let count = rows.len() as i64;
        Ok(playlist(
            kind,
            title,
            rows,
            url,
            image(&v),
            author,
            Some(count),
        ))
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"id":"x","title":"A","song":"B","primary_artists":"C","more_info":{"music":"D","duration":5}}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                track(&v, true, true);
                track(&v, false, false);
            }
        },
    );
}
