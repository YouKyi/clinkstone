use super::spotify::{AGENT, CLIENT};
use super::*;

fn avatar(v: &Value) -> Option<String> {
    let a = &v["visuals"]["avatarImage"]["sources"];
    let sources = if a.is_null() {
        &v["visuals"]["avatar"]["sources"]
    } else {
        a
    };
    text(&values(sources).max_by_key(|s| number(&s["height"], 0))?["url"])
}
fn image(v: &Value) -> Option<String> {
    text(&v["images"]["items"][0]["sources"][0]["url"])
        .or_else(|| text(&values(&v["coverArt"]["sources"]).last()?["url"]))
}
fn track(v: &Value, preview: bool, art: Option<&str>) -> Option<Track> {
    let id = text(&v["uri"])
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches("spotify:track:").to_owned())
        .or_else(|| text(&v["id"]))?;
    let artists = if v["artists"]["items"][0].is_null() {
        &v["firstArtist"]["items"]
    } else {
        &v["artists"]["items"]
    };
    let author = values(artists)
        .take(100)
        .filter_map(|a| text(&a["profile"]["name"]).filter(|s| !s.is_empty()))
        .collect::<Vec<_>>()
        .join(", ");
    let a = &artists[0];
    let album = &v["albumOfTrack"];
    let length = [
        &v["duration"]["totalMilliseconds"],
        &v["trackDuration"]["totalMilliseconds"],
        &v["duration_ms"],
    ]
    .into_iter()
    .map(|n| number(n, 0))
    .find(|&n| n != 0)
    .unwrap_or_default();
    Details {
        artist_art: avatar(a),
        artist_url: text(&a["uri"]).map(|s| {
            format!(
                "https://open.spotify.com/artist/{}",
                s.trim_start_matches("spotify:artist:")
            )
        }),
        album: Some(string(&album["name"])),
        album_url: Some(
            text(&album["uri"])
                .map(|s| {
                    format!(
                        "https://open.spotify.com/album/{}",
                        s.trim_start_matches("spotify:album:")
                    )
                })
                .unwrap_or_default(),
        ),
        preview,
        preview_url: text(&v["previews"]["audioPreviews"]["items"][0]["url"]),
    }
    .track(
        "spotify",
        TrackInfo {
            title: text(&v["name"])
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown Title".into()),
            author: if author.is_empty() {
                "Unknown Artist".into()
            } else {
                author
            },
            uri: Some(format!("https://open.spotify.com/track/{id}")),
            identifier: id,
            length: if preview { 30000 } else { length },
            is_stream: false,
            artwork_url: art.map(str::to_owned).or_else(|| image(album)),
            isrc: text(&v["externalIds"]["isrc"]).or_else(|| text(&v["external_ids"]["isrc"])),
        },
    )
}

impl Api {
    async fn isrc(&self, id: &str) -> Option<String> {
        let mut gid = 0u128;
        for b in id.bytes() {
            let index = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"
                .iter()
                .position(|&n| b == n)?;
            gid = gid.wrapping_mul(62).wrapping_add(index as u128);
        }
        let mut req = Request::get(format!(
            "{CLIENT}metadata/4/track/{gid:032x}?market=from_token"
        ));
        header(
            &mut req,
            "authorization",
            &format!("Bearer {}", self.sp_token(true).await.ok()?),
        )
        .ok()?;
        header(&mut req, "accept", "application/json").ok()?;
        header(&mut req, "user-agent", AGENT).ok()?;
        header(&mut req, "content-type", "application/json").ok()?;
        let data = self.json(req).await.ok()?;
        let id = values(&data["external_id"])
            .find(|v| string(&v["type"]).eq_ignore_ascii_case("isrc"))?;
        text(&id["id"])
    }
    pub(super) async fn partner(
        &self,
        kind: &str,
        id: &str,
        preview: bool,
        page: Option<&mut crate::Page>,
    ) -> Option<Item> {
        if !boolean(&self.config["preferpartnerapi"], false) {
            return None;
        }
        let (op, hash, mut vars) = match kind {
            "search" => (
                "searchDesktop",
                "fcad5a3e0d5af727fb76966f06971c19cfa2275e6ff7671196753e008611873c",
                json!({"searchTerm":id,"offset":0,"limit":10,"numberOfTopResults":5,"includeAudiobooks":true,"includeArtistHasConcertsField":false,"includePreReleases":true,"includeAuthors":false}),
            ),
            "track" => (
                "getTrack",
                "612585ae06ba435ad26369870deaae23b5c8800a256cd8a57e08eddc25a37294",
                json!({"uri":format!("spotify:track:{id}")}),
            ),
            "recommendations" => (
                "internalLinkRecommenderTrack",
                "c77098ee9d6ee8ad3eb844938722db60570d040b49f41f5ec6e7be9160a7c86b",
                json!({"uri":format!("spotify:track:{id}")}),
            ),
            "playlist" => (
                "fetchPlaylist",
                "bb67e0af06e8d6f52b531f97468ee4acd44cd0f82b988e15c2ea47b1148efc77",
                json!({"uri":format!("spotify:playlist:{id}"),"offset":0,"limit":self.limit("playlistloadlimit",6)*100,"enableWatchFeedEntrypoint":false}),
            ),
            "album" => (
                "getAlbum",
                "b9bfabef66ed756e5e13f68a942deb60bd4125ec1f1be8cc42769dc0259b4b10",
                json!({"uri":format!("spotify:album:{id}"),"offset":0,"limit":self.limit("albumloadlimit",6)*50}),
            ),
            _ => (
                "queryArtistOverview",
                "35648a112beb1794e39ab931365f6ae4a8d45e65396d641eeda94e4003d41497",
                json!({"uri":format!("spotify:artist:{id}"),"locale":"en","includePrerelease":true}),
            ),
        };
        if let Some(p) = &page
            && matches!(kind, "album" | "playlist")
        {
            vars["offset"] = json!(p.current.offset);
            vars["limit"] = json!(p.size.min(100));
        }
        let body = json!({"operationName":op,"variables":vars,"extensions":{"persistedQuery":{"version":1,"sha256Hash":hash}}});
        let mut r = post(
            "https://api-partner.spotify.com/pathfinder/v1/query",
            body.to_string(),
            "application/json",
        )
        .ok()?;
        header(
            &mut r,
            "authorization",
            &format!("Bearer {}", self.sp_token(true).await.ok()?),
        )
        .ok()?;
        header(&mut r, "user-agent", AGENT).ok()?;
        header(&mut r, "spotify-app-version", "1.2.80.289.gd6b01cc3").ok()?;
        header(&mut r, "referer", "https://open.spotify.com/").ok()?;
        let data = self.json(r).await.ok()?;
        let d = &data["data"];
        if kind == "track" {
            let mut t = track(&d["trackUnion"], preview, None)?;
            if t.info.isrc.is_none() {
                t.info.isrc = self.isrc(&t.info.identifier).await;
            }
            return one(Some(t));
        }
        let meta = match kind {
            "artist" => &d["artistUnion"],
            "album" => &d["albumUnion"],
            "playlist" => &d["playlistV2"],
            _ => d,
        };
        let items = match kind {
            "artist" => &meta["discography"]["topTracks"]["items"],
            "album" if meta["tracksV2"]["items"].is_null() => &meta["tracks"]["items"],
            "album" => &meta["tracksV2"]["items"],
            "playlist" => &meta["content"]["items"],
            "search" => &d["searchV2"]["tracksV2"]["items"],
            _ if d[op]["items"].is_null() => &d["seoRecommendedTrack"]["items"],
            _ => &d[op]["items"],
        };
        let art = if kind == "artist" {
            avatar(meta)
        } else {
            image(meta)
        };
        let rows = tracks(values(items).filter_map(|v| {
            let t = [
                &v["item"]["data"],
                &v["track"],
                &v["itemV2"]["data"],
                &v["content"]["data"],
                &v["data"],
            ]
            .into_iter()
            .find(|t| !t.is_null())?;
            if !boolean(&t["playability"]["playable"], true)
                || (kind == "playlist" && !string(&t["__typename"]).eq_ignore_ascii_case("track"))
            {
                return None;
            }
            Some(track(
                t,
                preview,
                if kind == "album" {
                    art.as_deref()
                } else {
                    None
                },
            ))
        }));
        if rows.is_empty() {
            return None;
        }
        let mut rows = rows;
        if let Some(page) = page
            && matches!(kind, "album" | "playlist")
        {
            let count = values(items).count();
            let total = if kind == "playlist" {
                &meta["content"]["totalCount"]
            } else {
                &meta["tracksV2"]["totalCount"]
            };
            page.advance(&mut rows, count, number(total, 0));
        }
        let rows = stream::iter(rows)
            .map(|mut t| async move {
                if t.info.isrc.is_none() {
                    t.info.isrc = self.isrc(&t.info.identifier).await;
                }
                t
            })
            .buffered(3)
            .collect::<Vec<_>>()
            .await;
        let (title, author) = match kind {
            "search" => return search(rows),
            "recommendations" => return recommendations("Spotify", rows, None, None),
            "artist" => {
                let author = string(&meta["profile"]["name"]);
                (format!("{author}'s Top Tracks"), Some(author))
            }
            "album" => (
                string(&meta["name"]),
                text(&meta["artists"]["items"][0]["profile"]["name"]),
            ),
            _ => (
                string(&meta["name"]),
                text(&meta["ownerV2"]["data"]["name"]),
            ),
        };
        let n = rows.len() as i64;
        playlist(
            kind,
            title,
            rows,
            Some(format!("https://open.spotify.com/{kind}/{id}")),
            art,
            author,
            Some(n),
        )
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"uri":"spotify:track:abc","albumOfTrack":{"coverArt":{"sources":[{"url":"x"}]}},"duration":{"totalMilliseconds":5}}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                track(&v, true, None);
            }
        },
    );
}
