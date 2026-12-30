use super::*;
use base64ct::{Base64, Encoding};
const API: &str = "https://api.spotify.com/v1/";
pub(super) const CLIENT: &str = "https://spclient.wg.spotify.com/";
pub(super) const AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.6998.178 Spotify/1.2.65.255 Safari/537.36";

fn image(v: &Value) -> Option<String> {
    text(&v["images"][0]["url"])
}
fn link(v: &Value) -> Option<String> {
    text(&v["external_urls"]["spotify"])
}
pub(super) fn track(
    v: &Value,
    preview: bool,
    album: Option<&Value>,
    artist: Option<&Value>,
) -> Option<Track> {
    let a = &v["artists"][0];
    let album = album.unwrap_or(&v["album"]);
    Details {
        album: text(&album["name"]),
        album_url: link(album),
        artist_url: link(a),
        artist_art: image(artist.unwrap_or(a)),
        preview_url: text(&v["preview_url"]),
        preview,
    }
    .track(
        "spotify",
        TrackInfo {
            title: string(&v["name"]),
            author: text(&a["name"])
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown".into()),
            identifier: text(&v["id"]).unwrap_or_else(|| "local".into()),
            uri: link(v),
            artwork_url: image(album),
            isrc: text(&v["external_ids"]["isrc"]),
            length: if preview {
                30000
            } else {
                number(&v["duration_ms"], 0)
            },
            is_stream: false,
        },
    )
}
fn ids<'a>(input: impl Iterator<Item = &'a Value>) -> String {
    input
        .take(100)
        .filter_map(|v| text(&v["id"]))
        .map(|s| enc(&s))
        .collect::<Vec<_>>()
        .join(",")
}
impl Api {
    pub(super) async fn sp_token(&self, partner: bool) -> Result<String> {
        let id = self.option("clientid", "");
        let secret = self.option("clientsecret", "");
        let anonymous = partner || id.is_empty() || secret.is_empty();
        let mut state = if anonymous {
            self.anonymous.lock().await
        } else {
            self.token.lock().await
        };
        if let Some(t) = state.as_ref().filter(|t| t.until > now()) {
            return Ok(t.value.clone());
        }
        let (r, key, msg) = if anonymous {
            let endpoint = self.option("customtokenendpoint", "");
            // A URL syntax error can quote its path, which is reserved for the operator.
            if http::parse_url(endpoint).is_err() {
                return Err(fault(
                    "java.io.IOException: Failed to retrieve secret from Spotify.",
                ));
            }
            (
                Request::get(endpoint),
                "accessToken",
                "No response from Spotify API while fetching anonymous access token.",
            )
        } else {
            let mut r = post(
                "https://accounts.spotify.com/api/token",
                "grant_type=client_credentials".into(),
                "application/x-www-form-urlencoded; charset=UTF-8",
            )?;
            header(
                &mut r,
                "authorization",
                &format!(
                    "Basic {}",
                    Base64::encode_string(format!("{id}:{secret}").as_bytes())
                ),
            )?;
            (r, "access_token", "No response from Spotify API")
        };
        let v = self.json(r).await?;
        let value = text(&v[key])
            .filter(|t| !t.is_empty())
            .ok_or_else(|| fault(format!("java.lang.RuntimeException: {msg}")))?;
        let until = if anonymous {
            number(&v["accessTokenExpirationTimestampMs"], 0) / 1000
        } else {
            now().saturating_add(number(&v["expires_in"], 0))
        };
        *state = Some(Token {
            value: value.clone(),
            extra: None,
            until,
        });
        Ok(value)
    }
    async fn sp_get(&self, url: &str) -> Result<Value> {
        let mut req = Request::get(url);
        header(
            &mut req,
            "authorization",
            &format!("Bearer {}", self.sp_token(false).await?),
        )?;
        self.json(req).await
    }
    pub(super) async fn sp(&self, path: &str) -> Result<Value> {
        self.sp_get(&format!("{API}{path}")).await
    }
    async fn sp_search(&self, q: &str, preview: bool) -> Outcome {
        if !boolean(&self.config["preferv1searchapi"], false)
            && let Some(item) = self.partner("search", q, preview, None).await
        {
            return Ok(Some(item));
        }
        let v = self
            .sp(&format!("search?q={}&type=track&limit=10", enc(q)))
            .await?;
        let items = &v["tracks"]["items"];
        if items[0].is_null() {
            return Ok(empty());
        }
        let mut artists = Value::Null;
        if boolean(&self.config["resolveartistsinsearch"], true) {
            let ids = ids(values(items).map(|t| &t["artists"][0]));
            if !ids.is_empty() {
                artists = self.sp(&format!("artists?ids={ids}")).await?;
            }
        }
        let rows = tracks(
            values(items)
                .filter(|v| !boolean(&v["is_local"], false))
                .map(|t| {
                    let artist = values(&artists["artists"])
                        .take(100)
                        .find(|a| a["id"] == t["artists"][0]["id"]);
                    track(t, preview, None, artist)
                }),
        );
        Ok(search(rows))
    }
    async fn sp_collection(
        &self,
        kind: &str,
        id: &str,
        preview: bool,
        mut page: Option<&mut crate::Page>,
    ) -> Outcome {
        let partner = page.as_ref().is_some_and(|p| p.current.client == "partner");
        if page
            .as_ref()
            .is_none_or(|p| p.current.offset == 0 && p.current.skip == 0)
            || partner
        {
            if let Some(result) = self.partner(kind, id, preview, page.as_deref_mut()).await {
                if let Some(next) = page.and_then(|p| p.next.as_mut()) {
                    next.client = "partner".into();
                }
                return Ok(Some(result));
            }
            if partner {
                return Err(TrackError::new(
                    Severity::Suspicious,
                    "Server responded with an error.",
                ));
            }
        }
        if kind == "playlist" && id.starts_with("37i9dQZ") {
            return Err(TrackError::new(
                Severity::Common,
                "Spotify generated playlists are no longer accessible via anonymous tokens.",
            ));
        }
        let path = format!("{kind}s/{id}");
        let v = self.sp(&path).await?;
        if v.is_null() {
            return Ok(empty());
        }
        if kind == "artist" {
            let data = self
                .sp(&format!(
                    "{path}/top-tracks?market={}",
                    enc(self.option("countrycode", "US"))
                ))
                .await?;
            let rows = tracks(values(&data["tracks"]).map(|t| track(t, preview, None, Some(&v))));
            if rows.is_empty() {
                return Ok(empty());
            }
            return Ok(playlist(
                kind,
                format!("{}'s Top Tracks", string(&v["name"])),
                rows,
                link(&v),
                image(&v),
                text(&v["name"]),
                Some(number(&data["tracks"]["total"], 0)),
            ));
        }
        let artist = if matches!(kind, "track" | "album") {
            self.sp(&format!(
                "artists/{}",
                enc(&nullable(&v["artists"][0]["id"]))
            ))
            .await?
        } else {
            Value::Null
        };
        if kind == "track" {
            return Ok(one(track(
                &v,
                preview,
                None,
                (!artist.is_null()).then_some(&artist),
            )));
        }
        let album = kind == "album";
        let (size, total, author, limit, part) = if album {
            (
                50,
                number(&v["total_tracks"], 0),
                text(&v["artists"][0]["name"]),
                self.limit("albumloadlimit", 6),
                "tracks",
            )
        } else {
            (
                100,
                number(&v["tracks"]["total"], 0),
                text(&v["owner"]["display_name"]),
                self.limit("playlistloadlimit", 6),
                "items",
            )
        };
        let local = boolean(&self.config["localfiles"], false);
        let rows = pages(total, size, limit, page, |offset| {
            let p = format!("{path}/{part}?limit={size}&offset={offset}");
            let meta = &v;
            let artist = &artist;
            async move {
                let data = self.sp(&p).await?;
                let rows = if album {
                    let ids = ids(values(&data["items"]));
                    let full = self.sp(&format!("tracks/?ids={ids}")).await?;
                    tracks(
                        values(&full["tracks"])
                            .map(|t| track(t, preview, Some(meta), Some(artist))),
                    )
                } else {
                    tracks(
                        values(&data["items"])
                            .map(|i| &i["track"])
                            .filter(|t| {
                                !t.is_null()
                                    && t["type"] != "episode"
                                    && (local || !boolean(&t["is_local"], false))
                            })
                            .map(|t| track(t, preview, None, None)),
                    )
                };
                Ok((rows, !data["next"].is_null()))
            }
        })
        .await?;
        if album && rows.is_empty() {
            return Ok(empty());
        }
        Ok(playlist(
            kind,
            string(&v["name"]),
            rows,
            link(&v),
            image(&v),
            author,
            Some(total),
        ))
    }
    async fn sp_rec(&self, q: &str, preview: bool, page: Option<&mut crate::Page>) -> Outcome {
        if let Some(c) = pattern!(r"mix:(album|artist|track|isrc):([a-zA-Z0-9_-]+)").captures(q) {
            let mut kind = &c[1];
            let mut seed = c[2].to_owned();
            if kind == "isrc" {
                let Some(Item::Result(LoadResult::Search(tracks))) =
                    self.sp_search(&format!("isrc:{seed}"), preview).await?
                else {
                    return Ok(empty());
                };
                let Some(t) = tracks.first() else {
                    return Ok(empty());
                };
                seed = t.info.identifier.clone();
                kind = "track";
            }
            let v=self.sp_get(&format!("{CLIENT}inspiredby-mix/v2/seed_to_playlist/spotify:{kind}:{}?response-format=json",enc(&seed))).await?;
            let Some(id) = v["mediaItems"][0]["uri"]
                .as_str()
                .and_then(|s| s.split(':').nth(2))
            else {
                return Ok(empty());
            };
            return self
                .sp_collection("playlist", &enc(id), preview, page)
                .await;
        }
        if let Some(v) = self.partner("recommendations", q, preview, None).await {
            return Ok(Some(v));
        }
        let v = self
            .sp(&format!(
                "recommendations?seed_tracks={}&limit=20&market={}",
                enc(q),
                enc(self.option("countrycode", "US"))
            ))
            .await?;
        Ok(recommendations(
            "Spotify",
            tracks(values(&v["tracks"]).map(|t| track(t, preview, None, None))),
            None,
            None,
        ))
    }
    pub(super) async fn spotify(&self, s: &str, page: Option<&mut crate::Page>) -> Outcome {
        let preview = s.starts_with("spprev:");
        let s = s.strip_prefix("spprev:").unwrap_or(s);
        if let Some(q) = s.strip_prefix("spsearch:") {
            return self.sp_search(q.trim(), preview).await;
        }
        if let Some(q) = s.strip_prefix("sprec:") {
            return self.sp_rec(q.trim(), preview, page).await;
        }
        let target;
        let s = if pattern!(r"^https?://(?:open\.spotify\.com/s|spotify\.link)/[a-zA-Z0-9_-]+")
            .is_match(s)
        {
            let mut req = Request::get(s);
            req.method = Method::HEAD;
            req.cookies = false;
            let res = self.client.without_redirects(req).await?;
            if res.status != 307 {
                return Ok(None);
            }
            let Some(url) = res
                .header("location")
                .filter(|s| s.starts_with("https://open.spotify.com/"))
            else {
                return Ok(None);
            };
            target = url;
            &target
        } else {
            s
        };
        let address = pattern!(
            r"https?://(?:www\.)?open\.spotify\.com/(?:[A-Za-z-]+/)?(?:user/[A-Za-z0-9_-]+/)?(track|album|playlist|artist)/([A-Za-z0-9_-]+)"
        );
        let Some(c) = address.captures(s) else {
            return Ok(None);
        };
        self.sp_collection(&c[1], &c[2], preview, page).await
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"id":"7","name":"abc","artists":[{"name":"d"}],"album":{"images":[{"url":"x"}]}}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                track(&v, false, None, None);
            }
        },
    );
}
