use super::*;

fn track(v: &Value) -> Option<Track> {
    let length = seconds(&v["duration"]);
    if length == 0 {
        return None;
    }
    let artwork_url = cover(&v["album"]["cover"], 1280)
        .or_else(|| Some("https://tidal.com/_nuxt/img/logos.d8ce10b.jpg".into()));
    Details::default().track(
        "tidal",
        TrackInfo {
            identifier: text(&v["id"])?,
            title: text(&v["title"])?,
            author: names(&v["artists"]),
            length,
            is_stream: false,
            uri: text(&v["url"]),
            artwork_url,
            isrc: text(&v["isrc"]),
        },
    )
}
fn cover(v: &Value, size: u32) -> Option<String> {
    Some(format!(
        "https://resources.tidal.com/images/{}/{size}x{size}.jpg",
        text(v)?.replace('-', "/")
    ))
}
fn list(v: &Value) -> Vec<Track> {
    tracks(values(&v["items"]).map(|a| track(a.get("item").filter(|i| !i.is_null()).unwrap_or(a))))
}
impl Api {
    async fn td(&self, path: &str) -> Result<Value> {
        let mut r = Request::get(format!("https://api.tidal.com/v1/{path}"));
        header(&mut r, "x-tidal-token", self.option("token", ""))?;
        header(
            &mut r,
            "user-agent",
            "TIDAL/3704 CFNetwork/1220.1 Darwin/20.3.0",
        )?;
        self.json(r).await
    }
    pub(super) async fn tidal(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        let country = enc(self.option("countrycode", "US"));
        if let Some(q) = s.strip_prefix("tdsearch:") {
            if q.is_empty() {
                return Err(fault(
                    "java.lang.IllegalArgumentException: No query provided for search",
                ));
            }
            let v = self
                .td(&format!(
                    "search?query={}&offset=0&limit={}&countryCode={country}",
                    enc(q),
                    self.limit("searchlimit", 6)
                ))
                .await?;
            return Ok(search(list(&v["tracks"])));
        }
        let (kind, mut id) = if let Some(seed) = s.strip_prefix("tdrec:") {
            if seed.is_empty() {
                return Err(fault(
                    "java.lang.IllegalArgumentException: No track ID provided for recommendations",
                ));
            }
            let v = self
                .td(&format!("tracks/{}?countryCode={country}", enc(seed)))
                .await?;
            let Some(mix) = text(&v["mixes"]["TRACK_MIX"]) else {
                return Ok(empty());
            };
            ("mix".to_owned(), mix)
        } else {
            let address = pattern!(
                r"^https?://(?:(?:listen|www)\.)?tidal\.com/(?:browse/)?(album|track|playlist|mix)/([a-zA-Z0-9-]+)(?:/.*)?(?:\?.*)?$"
            );
            let Some(c) = address.captures(s) else {
                return Ok(None);
            };
            (c[1].to_owned(), c[2].to_owned())
        };
        id = enc(&id);
        if kind == "track" {
            let v = self
                .td(&format!("tracks/{id}?countryCode={country}"))
                .await?;
            return Ok(if v.is_null() || seconds(&v["duration"]) == 0 {
                empty()
            } else {
                one(track(&v))
            });
        }
        if kind == "mix" {
            let v = self
                .td(&format!("mixes/{id}/items?countryCode={country}"))
                .await?;
            let rows = list(&v);
            return Ok(if rows.is_empty() {
                empty()
            } else {
                playlist("", format!("Mix: {id}"), rows, None, None, None, None)
            });
        }
        let (limit, art, artist) = if kind == "album" {
            (120, "cover", "artists")
        } else {
            (750, "squareImage", "promotedArtists")
        };
        let query = page.as_ref().map_or_else(
            || format!("limit={limit}"),
            |p| format!("limit={}&offset={}", p.size.min(100), p.current.offset),
        );
        let v = self
            .td(&format!(
                "{kind}s/{id}/tracks?countryCode={country}&{query}"
            ))
            .await?;
        let mut rows = list(&v);
        if rows.is_empty() {
            return Ok(empty());
        }
        let meta = self
            .td(&format!("{kind}s/{id}?countryCode={country}"))
            .await?;
        if meta["title"].is_null() || meta["url"].is_null() {
            return Ok(empty());
        }
        if let Some(p) = page {
            p.advance(
                &mut rows,
                values(&v["items"]).count(),
                number(&meta["numberOfTracks"], 0),
            );
        }
        Ok(playlist(
            &kind,
            string(&meta["title"]),
            rows,
            text(&meta["url"]),
            cover(&meta[art], 1080),
            text(&meta[artist][0]["name"]),
            Some(number(&meta["numberOfTracks"], 0)),
        ))
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"items":[{"item":{"id":1,"title":"A","duration":9,"artists":[{"name":"B"}],"album":{"cover":"a-b"}}}]}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                list(&v);
            }
        },
    );
}
