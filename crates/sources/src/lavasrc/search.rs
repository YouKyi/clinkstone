//! Results for the search manager of work package 11a.
use super::*;

#[derive(Default)]
pub struct Search {
    pub tracks: Vec<Track>,
    pub albums: Vec<LoadResult>,
    pub artists: Vec<LoadResult>,
    pub playlists: Vec<LoadResult>,
    pub texts: Vec<String>,
}

fn wants(types: &[&str], kind: &str) -> bool {
    types.is_empty() || types.iter().any(|s| s.eq_ignore_ascii_case(kind))
}

impl LavaSrc {
    pub fn search_source(query: &str) -> Option<&'static str> {
        Some(match query.split_once(':')?.0 {
            "spsearch" => "spotify",
            "amsearch" => "applemusic",
            "dzsearch" => "deezer",
            "ymsearch" => "yandexmusic",
            "vksearch" => "vkmusic",
            "ytsearch" | "ytmsearch" => "youtube",
            _ => return None,
        })
    }

    /// None leaves the request to the next manager. An empty array asks for all types.
    pub async fn search(&self, query: &str, types: &[&str]) -> Result<Option<Search>> {
        let Some((prefix, q)) = query.split_once(':') else {
            return Ok(None);
        };
        let Some(name) = Self::search_source(query) else {
            return Ok(None);
        };
        if !self.source_enabled(name) {
            return Ok(None);
        }
        let Some(api) = self.api(name) else {
            return Ok(None);
        };
        if query.len() > http::MAX_IDENTIFIER || types.len() > 32 {
            return Err(fault("java.lang.IllegalArgumentException: Invalid search"));
        }
        tokio::time::timeout(http::TOTAL, api.suggestions(prefix, q, types))
            .await
            .map_err(|_| crate::timed_out())?
            .map(Some)
    }
}

impl Search {
    fn add(
        &mut self,
        kind: &str,
        mut name: String,
        url: Option<String>,
        art: Option<String>,
        author: Option<String>,
        total: Option<i64>,
    ) {
        let target = match kind {
            "artist" => {
                name.push_str("'s Top Tracks");
                &mut self.artists
            }
            "album" => &mut self.albums,
            "playlist" => &mut self.playlists,
            _ => return,
        };
        if target.len() < MAX_TRACKS
            && let Some(Item::Result(list)) = playlist(kind, name, vec![], url, art, author, total)
        {
            target.push(list);
        }
    }

    fn catalog(&mut self, source: &str, v: &Value, types: &[&str]) {
        if wants(types, "track") {
            let t = &v["tracks"];
            self.tracks = match source {
                "spotify" => tracks(
                    values(&t["items"])
                        .filter(|t| !boolean(&t["is_local"], false))
                        .map(|t| spotify::track(t, false, None, None)),
                ),
                "deezer" => deezer::list(t, false, None),
                _ => tracks(values(&t["results"]).map(|t| yandex::track(t, "com"))),
            };
        }
        for kind in ["artist", "album", "playlist"]
            .into_iter()
            .filter(|k| wants(types, k))
        {
            let artist = kind == "artist";
            let album = kind == "album";
            let key = match source {
                "deezer" => "data",
                "spotify" => "items",
                _ => "results",
            };
            for t in values(&v[format!("{kind}s")][key]).take(MAX_TRACKS) {
                match source {
                    "spotify" => self.add(
                        kind,
                        string(&t["name"]),
                        text(&t["external_urls"]["spotify"]),
                        text(&t["images"][0]["url"]),
                        text(if artist {
                            &t["name"]
                        } else if album {
                            &t["artists"][0]["name"]
                        } else {
                            &t["owner"]["display_name"]
                        }),
                        (!artist).then(|| {
                            number(
                                if album {
                                    &t["total_tracks"]
                                } else {
                                    &t["tracks"]["total"]
                                },
                                0,
                            )
                        }),
                    ),
                    "deezer" => self.add(
                        kind,
                        string(&t[if artist { "name" } else { "title" }]),
                        text(&t["link"]),
                        text(&t[if album { "cover_xl" } else { "picture_xl" }]),
                        text(if artist {
                            &t["name"]
                        } else if album {
                            &t["artist"]["name"]
                        } else {
                            &t["creator"]["name"]
                        }),
                        (!artist).then(|| number(&t["nb_tracks"], 0)),
                    ),
                    _ if boolean(&t["available"], false) => {
                        let owner = &t["owner"];
                        let (name, path, author, total) = match kind {
                            "artist" => (
                                string(&t["name"]),
                                format!("artist/{}", nullable(&t["id"])),
                                text(&t["name"]),
                                (!t["counts"].is_null()).then(|| number(&t["counts"]["tracks"], 0)),
                            ),
                            "album" => (
                                string(&t["title"]),
                                format!("album/{}", nullable(&t["id"])),
                                text(&t["artists"][0]["name"]),
                                Some(number(&t["trackCount"], 0)),
                            ),
                            _ => (
                                text(&owner["name"]).unwrap_or_else(|| string(&owner["login"])),
                                format!(
                                    "users/{}/playlists/{}",
                                    nullable(&owner["login"]),
                                    nullable(&t["kind"])
                                ),
                                text(&owner["name"]),
                                Some(number(&t["trackCount"], 0)),
                            ),
                        };
                        self.add(
                            kind,
                            name,
                            Some(format!("https://music.yandex.com/{path}")),
                            yandex::cover(t),
                            author,
                            total,
                        );
                    }
                    _ => {}
                }
            }
        }
    }
    fn apple(&mut self, v: &Value, types: &[&str]) {
        for s in values(&v["results"]["suggestions"]).take(MAX_TRACKS) {
            let c = &s["content"];
            let a = &c["attributes"];
            let kind = match c["type"].as_str() {
                Some("songs") => "track",
                Some("albums") => "album",
                Some("artists") => "artist",
                Some("playlists") => "playlist",
                _ if s["kind"] == "terms" => "text",
                _ => continue,
            };
            if !wants(types, kind) {
                continue;
            }
            match kind {
                "text" => self.texts.extend(text(&s["searchTerm"])),
                "track" => self.tracks.extend(apple::track(c, false, None)),
                _ => self.add(
                    kind,
                    string(&a["name"]),
                    text(&a["url"]),
                    apple::art(a),
                    text(match kind {
                        "artist" => &a["name"],
                        "album" => &a["artistName"],
                        _ => &a["data"][0]["attributes"]["curatorName"],
                    }),
                    (kind != "artist").then(|| number(&a["trackCount"], 0)),
                ),
            }
        }
    }
    fn vk(&mut self, kind: &str, v: &Value) {
        if kind == "track" {
            self.tracks = vk::list(v);
            return;
        }
        for t in values(&v["items"]).take(MAX_TRACKS) {
            if kind == "artist" {
                let art = values(&t["photo"])
                    .max_by_key(|t| number(&t["width"], 0))
                    .and_then(|v| text(&v["url"]));
                self.add(
                    kind,
                    string(&t["name"]),
                    Some(format!("https://vk.com/artist/{}", nullable(&t["domain"]))),
                    art,
                    text(&t["name"]),
                    Some(0),
                );
            } else {
                let url = format!(
                    "https://vk.com/music/{kind}/{}_{}",
                    nullable(&t["owner_id"]),
                    nullable(&t["id"])
                );
                self.add(
                    kind,
                    string(&t["title"]),
                    Some(url),
                    text(&t["photo"]["photo_600"]).or_else(|| text(&t["thumbs"][0]["photo_600"])),
                    Some(names(&t["main_artists"])),
                    Some(number(&t["count"], 0)),
                );
            }
        }
    }

    fn music(&mut self, v: &Value, types: &[&str]) {
        for r in values(&v["contents"])
            .flat_map(|x| values(&x["searchSuggestionsSectionRenderer"]["contents"]))
            .take(MAX_TRACKS)
        {
            if let Some(s) = runs(&r["searchSuggestionRenderer"]["suggestion"]) {
                if wants(types, "text") {
                    self.texts.push(s);
                }
                continue;
            }
            let item = &r["musicResponsiveListItemRenderer"];
            let cols = &item["flexColumns"];
            let Some(name) = runs(&cols[0]["musicResponsiveListItemFlexColumnRenderer"]["text"])
            else {
                continue;
            };
            let author = text(
                &cols[1]["musicResponsiveListItemFlexColumnRenderer"]["text"]["runs"][2]["text"],
            )
            .unwrap_or_else(|| "Unknown Author".into());
            let art = extra::public_url(text(
                &item["thumbnail"]["musicThumbnailRenderer"]["thumbnail"]["thumbnails"][0]["url"],
            ));
            let nav = &item["navigationEndpoint"];
            let browse = &nav["browseEndpoint"];
            if let Some(id) = text(&nav["watchEndpoint"]["videoId"]) {
                if wants(types, "track") {
                    self.tracks.push(sites::track(
                        "youtube",
                        TrackInfo {
                            title: name,
                            author,
                            uri: Some(format!("https://music.youtube.com/watch?v={}", enc(&id))),
                            identifier: id,
                            length: -1,
                            is_stream: false,
                            artwork_url: art,
                            isrc: None,
                        },
                    ));
                }
            } else if let Some(id) = text(&browse["browseId"]) {
                let kind=match browse["browseEndpointContextSupportedConfigs"]["browseEndpointContextMusicConfig"]["pageType"].as_str() {
                    Some("MUSIC_PAGE_TYPE_ALBUM")=>"album",Some("MUSIC_PAGE_TYPE_ARTIST")=>"artist",Some("MUSIC_PAGE_TYPE_PLAYLIST")=>"playlist",_=>continue,
                };
                if wants(types, kind) {
                    let path = if kind == "artist" {
                        "channel"
                    } else {
                        "browse"
                    };
                    self.add(
                        kind,
                        name,
                        Some(format!("https://music.youtube.com/{path}/{}", enc(&id))),
                        art,
                        Some(author),
                        None,
                    );
                }
            }
        }
    }
}

pub(super) fn runs(v: &Value) -> Option<String> {
    let mut s = String::new();
    for r in values(&v["runs"]).take(MAX_TRACKS) {
        if let Some(p) = r["text"].as_str() {
            s.push_str(p);
        }
    }
    (!s.is_empty()).then_some(s)
}

fn hints(page: &str) -> Vec<String> {
    pattern!(r#"\["([a-zA-Z0-9_ \t\r\n]+)",[ \t]*[0-9]+,[ \t]*\[(?:[0-9]+,?[ \t]*)+\]"#)
        .captures_iter(page)
        .take(MAX_TRACKS)
        .map(|c| c[1].to_owned())
        .collect()
}
impl Api {
    pub(super) async fn music_request(&self, path: &str, mut payload: Value) -> Result<Value> {
        let gl = self.option("countrycode", "US");
        let hl = self.option("language", "en");
        let suggestions = path == "music/get_search_suggestions";
        let mut client = if suggestions {
            json!({"clientName":"WEB_REMIX","clientVersion":"1.20230102.01.00"})
        } else {
            json!({"clientName":"ANDROID_MUSIC","clientVersion":"7.11.50"})
        };
        // The JAR's mobile client places the region in hl only for search.
        if path == "search" {
            client["hl"] = json!(gl);
        } else if suggestions && hl != "en" {
            client["hl"] = json!(hl);
        }
        if suggestions && gl != "US" {
            client["gl"] = json!(gl);
        }
        payload["context"] = json!({"client":client});
        let mut r = post(
            &format!("https://music.youtube.com/youtubei/v1/{path}?prettyPrint=false"),
            payload.to_string(),
            "application/json; charset=UTF-8",
        )?;
        header(&mut r, "referer", "https://music.youtube.com")?;
        if suggestions {
            header(&mut r, "accept-language", &format!("{hl}-{gl},{hl}"))?;
        }
        self.json(r).await
    }

    async fn suggestions(&self, prefix: &str, q: &str, types: &[&str]) -> Result<Search> {
        let mut out = Search::default();
        let wanted = |k: &&str| wants(types, k);
        let mut kinds = ["album", "artist", "playlist", "track"]
            .into_iter()
            .filter(wanted)
            .collect::<Vec<_>>();
        let term = enc(q);
        match prefix {
            "ytsearch" => {
                let url = format!(
                    "https://suggestqueries-clients6.youtube.com/complete/search?client=youtube&q={term}&gl={}&hl={}",
                    enc(self.option("countrycode", "US")),
                    enc(self.option("language", "en"))
                );
                let response = self.client.request(Request::get(url)).await?;
                if !response.success() {
                    tracing::warn!(target: LOG,"youtube HTTP {}",response.status);
                }
                let body = response.bytes(sites::MAX_PAGE).await?;
                out.texts = hints(&String::from_utf8_lossy(&body));
            }
            "ytmsearch" => out.music(
                &self
                    .music_request("music/get_search_suggestions", json!({"input":q}))
                    .await?,
                types,
            ),
            "vksearch" => {
                for kind in kinds {
                    let (method, suffix) = match kind {
                        "album" => ("searchAlbums", "count=20"),
                        "artist" => ("searchArtists", "count=20"),
                        "playlist" => ("searchPlaylists", "count=20"),
                        _ => ("search", "sort=2"),
                    };
                    out.vk(
                        kind,
                        &self.vk_json(method, &format!("q={term}&{suffix}")).await?,
                    );
                }
            }
            "amsearch" => {
                let mut groups = Vec::new();
                if wants(types, "text") {
                    groups.push("terms");
                }
                if !kinds.is_empty() {
                    groups.push("topResults");
                }
                let mut path = format!(
                    "search/suggestions?term={term}&extend=artistUrl&kinds={}",
                    enc(&groups.join(","))
                );
                if !kinds.is_empty() {
                    let values = kinds
                        .iter()
                        .map(|k| match *k {
                            "track" => "songs",
                            "album" => "albums",
                            "artist" => "artists",
                            _ => "playlists",
                        })
                        .collect::<Vec<_>>();
                    path.push_str(&format!("&types={}", enc(&values.join(","))));
                }
                out.apple(
                    &self.am(self.option("countrycode", "us"), &path).await?,
                    types,
                );
            }
            _ => {
                let v = match self.name {
                    "spotify" => {
                        if wants(types, "text") && !types.is_empty() {
                            kinds.push("text");
                        }
                        self.sp(&format!("search?q={term}&type={}", kinds.join(",")))
                            .await?
                    }
                    "deezer" => self.dz(&format!("search/autocomplete?q={term}")).await?,
                    _ => {
                        self.ym(&format!("search?text={term}&type=all&page=0"))
                            .await?
                    }
                };
                out.catalog(self.name, &v, types);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
#[test]
fn mutations() {
    assert_eq!(
        hints(r#"[["one two",0,[12,3]],["x",1,[8]]]"#),
        ["one two", "x"]
    );
    for input in [
        r#"{"contents":[{"searchSuggestionsSectionRenderer":{"contents":[{"searchSuggestionRenderer":{"suggestion":{"runs":[{"text":"X"}]}}}]}}]}"#,
        r#"{"results":{"suggestions":[{"kind":"terms","searchTerm":"ok"}]},"artists":{"items":[{"name":"A"}],"data":[{}],"results":[{}]},"items":[{}]}"#,
    ] {
        sites::mutate(input, |s| {
            hints(s);
            if let Ok(v) = sites::json(s.as_bytes()) {
                let mut out = Search::default();
                out.music(&v, &[]);
                out.apple(&v, &[]);
                for key in ["spotify", "deezer", "yandexmusic"] {
                    out.catalog(key, &v, &[]);
                }
                for kind in ["artist", "album", "playlist", "track"] {
                    out.vk(kind, &v);
                }
            }
        });
    }
}
