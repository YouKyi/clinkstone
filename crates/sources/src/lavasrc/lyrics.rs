//! The routes and the provider selection belong to work package 11a.
use super::*;

fn line(timestamp: i64, duration: Option<i64>, value: Option<&str>) -> Value {
    json!({"timestamp":timestamp,"duration":duration,"line":value,"plugin":{}})
}
fn lyrics(
    name: &str,
    provider: Option<&str>,
    text: Option<&str>,
    lines: Option<Vec<Value>>,
) -> Value {
    json!({"sourceName":name,"provider":provider,"text":text,"lines":lines,"plugin":{}})
}

pub async fn lrclib(client: &Client, track: &Track) -> Result<Option<Value>> {
    Api::new("lrclib", client.clone(), Value::Null)
        .lyrics(track)
        .await
}

fn timestamp(time: &str) -> Option<i64> {
    let (minutes, seconds) = time.split_once(':')?;
    let seconds = seconds.parse::<f64>().ok()?;
    if !seconds.is_finite() {
        return None;
    }
    Some((i64::from(minutes.parse::<i32>().ok()?) * 60000).saturating_add((seconds * 1000.) as i64))
}

fn timed_line(start: i64, text: &str, budget: &mut usize) -> Value {
    let plain = || line(start, None, Some(text));
    if !text.contains('<') {
        return plain();
    }
    let mut parts = text.split('<');
    let mut display = parts.next().unwrap_or_default().to_owned();
    let mut words = Vec::new();
    for part in parts {
        let Some((at, word)) = part.split_once('>') else {
            return plain();
        };
        let Some(at) = timestamp(at) else {
            return plain();
        };
        display.push_str(word);
        if !word.trim().is_empty() {
            if words.len() >= *budget {
                return plain();
            }
            words.push(json!({"timestamp":at,"word":word.trim()}));
        }
    }
    if words.is_empty() {
        return plain();
    }
    *budget -= words.len();
    let mut result = line(start, None, Some(display.trim()));
    result["words"] = Value::Array(words);
    result
}

fn lrc(v: &Value) -> Result<Option<Value>> {
    if v[0].is_null() {
        return Ok(None);
    }
    let mut lines = Vec::new();
    let mut word_budget = MAX_TRACKS;
    for row in v[0]["syncedLyrics"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .take(MAX_TRACKS)
    {
        let Some((time, words)) = row.strip_prefix('[').and_then(|s| s.split_once(']')) else {
            continue;
        };
        if time.matches(':').count() != 1 {
            continue;
        }
        let start = timestamp(time)
            .ok_or_else(|| fault("java.lang.RuntimeException: Invalid timestamp format"))?;
        lines.push(timed_line(start, words.trim(), &mut word_budget));
    }
    Ok(Some(lyrics(
        "LRCLIB",
        Some("LRCLIB"),
        v[0]["plainLyrics"].as_str(),
        Some(lines),
    )))
}

fn yandex(page: &str, duration: i64, provider: Option<&str>) -> Value {
    let re = pattern!(r"\[([0-9]{2}):([0-9]{2})\.([0-9]{2})\] ?(.*)");
    let mut text = String::new();
    let mut lines = vec![];
    let mut rows = page
        .lines()
        .take(MAX_TRACKS)
        .map(|s| {
            let c = re.captures(s)?;
            let n = |i: usize| c[i].parse::<i64>().ok();
            Some((
                n(1)? * 60000 + n(2)? * 1000 + n(3)? * 10,
                c.get(4)?.as_str(),
            ))
        })
        .peekable();
    while let Some(row) = rows.next() {
        let Some((stamp, words)) = row.filter(|(_, s)| !s.is_empty()) else {
            continue;
        };
        let end = rows.peek().copied().flatten().map_or(duration, |row| row.0);
        text.push_str(words);
        text.push('\n');
        lines.push(line(
            stamp,
            Some(end.saturating_sub(stamp).max(0)),
            Some(words),
        ));
    }
    lyrics("yandexmusic", provider, Some(&text), Some(lines))
}

fn music(v: &Value) -> Option<Value> {
    let contents = &v["contents"];
    let data = &contents["elementRenderer"]["newElement"]["type"]["componentType"]["model"]["timedLyricsModel"]
        ["lyricsData"];
    if let Some(rows) = data["timedLyricsData"].as_array() {
        let mut lines = vec![];
        let mut words = vec![];
        for r in rows.iter().take(MAX_TRACKS) {
            let time = &r["cueRange"];
            let start = number(&time["startTimeMilliseconds"], 0);
            let end = number(&time["endTimeMilliseconds"], 0);
            let s = r["lyricLine"].as_str()?;
            lines.push(line(start, Some(end.saturating_sub(start)), Some(s)));
            words.push(s);
        }
        let source = search::runs(&data["sourceMessage"]).or_else(|| text(&data["sourceMessage"]));
        return Some(lyrics(
            "youtube",
            source.as_deref(),
            Some(&words.join("\n")),
            Some(lines),
        ));
    }
    let shelf = &contents["sectionListRenderer"]["contents"][0]["musicDescriptionShelfRenderer"];
    Some(lyrics(
        "youtube",
        Some(&search::runs(&shelf["footer"])?),
        Some(&search::runs(&shelf["description"])?),
        None,
    ))
}

fn synced(name: &str, v: &Value) -> Option<Value> {
    if v.is_null() {
        return None;
    }
    if name == "deezer" {
        let result = &v["results"];
        if values(&v["error"]).next().is_some() || values(result).next().is_none() {
            return None;
        }
        let lines = values(&result["LYRICS_SYNC_JSON"])
            .take(MAX_TRACKS)
            .map(|r| {
                line(
                    number(&r["milliseconds"], 0),
                    Some(number(&r["duration"], 0)),
                    r["line"].as_str(),
                )
            })
            .collect();
        return Some(lyrics(
            name,
            Some("LyricFind"),
            result["LYRICS_TEXT"].as_str(),
            Some(lines),
        ));
    }
    let l = &v["lyrics"];
    let lines = values(&l["lines"])
        .take(MAX_TRACKS)
        .map(|r| line(number(&r["startTimeMs"], 0), None, r["words"].as_str()))
        .collect();
    Some(lyrics(
        name,
        Some(l["providerDisplayName"].as_str().unwrap_or("MusixMatch")),
        None,
        Some(lines),
    ))
}

impl LavaSrc {
    /// The name corresponds to an entry of lyrics-sources. Durations are in milliseconds.
    pub async fn lyrics(&self, name: &str, t: &Track) -> Result<Option<Value>> {
        let key = name.to_ascii_lowercase();
        let Some(api) = self.api(&key).filter(|_| self.lyrics_enabled(&key)) else {
            return Ok(None);
        };
        tokio::time::timeout(http::TOTAL, api.lyrics(t))
            .await
            .map_err(|_| crate::timed_out())?
    }
}

impl Api {
    async fn lookup(&self, t: &Track) -> Result<Option<String>> {
        if t.source_name == self.name && !t.info.identifier.is_empty() {
            return Ok(Some(t.info.identifier.clone()));
        }
        let spotify = self.name == "spotify";
        let code = t.info.isrc.as_ref().filter(|s| !s.is_empty()).map(|s| {
            if spotify {
                format!("spsearch:isrc:{s}")
            } else {
                format!("dzisrc:{s}")
            }
        });
        let query = format!(
            "{}search:{} {}",
            if spotify { "sp" } else { "dz" },
            t.info.title,
            t.info.author
        );
        for id in code.into_iter().chain([query]) {
            let item = if spotify {
                self.spotify(&id, None).await?
            } else {
                self.deezer(&id, None).await?
            };
            match item {
                Some(Item::Result(LoadResult::Track(t))) => return Ok(Some(t.info.identifier)),
                Some(Item::Result(LoadResult::Search(v))) if !v.is_empty() => {
                    return Ok(Some(v[0].info.identifier.clone()));
                }
                _ => {}
            }
        }
        Ok(None)
    }
    async fn lyrics(&self, t: &Track) -> Result<Option<Value>> {
        let i = &t.info;
        if [&i.title, &i.author, &i.identifier]
            .iter()
            .any(|s| s.len() > http::MAX_IDENTIFIER)
        {
            return Err(fault("java.lang.IllegalArgumentException: Invalid track"));
        }
        match self.name {
            "lrclib" => lrc(&self
                .json(Request::get(format!(
                    "https://lrclib.net/api/search?track_name={}&artist_name={}",
                    enc(&i.title),
                    enc(&i.author)
                )))
                .await?),
            "deezer" | "spotify" => {
                let Some(id) = self.lookup(t).await? else {
                    return Ok(None);
                };
                let response = if self.name == "deezer" {
                    self.dz_private("song.getLyrics", &json!({"sng_id":id}))
                        .await?
                } else {
                    if self.option("customtokenendpoint", "").is_empty()
                        && self.option("spdc", "").is_empty()
                    {
                        return Err(fault(
                            "java.lang.IllegalArgumentException: Spotify spDc must be set",
                        ));
                    }
                    // Never send an account cookie to a URL that PATCH can modify.
                    let mut r = Request::get(format!(
                        "{}color-lyrics/v2/track/{}?format=json&vocalRemoval=false",
                        spotify::CLIENT,
                        enc(&id)
                    ));
                    header(&mut r, "user-agent", spotify::AGENT)?;
                    header(&mut r, "app-platform", "WebPlayer")?;
                    header(
                        &mut r,
                        "authorization",
                        &format!("Bearer {}", self.sp_token(true).await?),
                    )?;
                    self.json(r).await?
                };
                Ok(synced(self.name, &response))
            }
            "vkmusic" if t.source_name == self.name => {
                // The guard of VkMusicSourceManager.loadLyrics returns null even if lyrics is present.
                self.vk_json("getLyrics", &format!("audio_id={}", enc(&i.identifier)))
                    .await?;
                Ok(None)
            }
            "yandexmusic" if t.source_name == self.name => {
                // shortcut: only a link handed to the account without a private signature is usable.
                let v = self
                    .ym(&format!("tracks/{}/lyrics?format=LRC", enc(&i.identifier)))
                    .await?;
                let Some(url) = text(&v["downloadUrl"]) else {
                    return Ok(None);
                };
                let res = self.client.request(Request::get(url)).await?;
                res.require_success("downloadinfo-text-page")?;
                let page = res.bytes(sites::MAX_PAGE).await?;
                Ok(Some(yandex(
                    &String::from_utf8_lossy(&page),
                    i.length,
                    v["major"]["name"].as_str(),
                )))
            }
            "youtube" => {
                let id = if t.source_name == self.name {
                    i.identifier.clone()
                } else {
                    let query = i
                        .isrc
                        .clone()
                        .unwrap_or_else(|| format!("{} - {}", i.title, i.author));
                    let params = "EgWKAQIIAWoQEAMQBBAJEAoQBRAREBAQFQ%3D%3D";
                    let v = self
                        .music_request("search", json!({"query":query,"params":params}))
                        .await?;
                    let sections = &v["contents"]["tabbedSearchResultsRenderer"]["tabs"][0]["tabRenderer"]
                        ["content"]["sectionListRenderer"]["contents"];
                    let Some(id) = values(sections)
                        .flat_map(|x| values(&x["musicShelfRenderer"]["contents"]))
                        .find_map(|s| {
                            let nav = &s["musicTwoColumnItemRenderer"]["navigationEndpoint"];
                            text(&nav["watchEndpoint"]["videoId"])
                        })
                    else {
                        return Ok(None);
                    };
                    id
                };
                let v = self.music_request("next", json!({"videoId":id})).await?;
                let tabs = &v["contents"]["singleColumnMusicWatchNextResultsRenderer"]["tabbedRenderer"]
                    ["watchNextTabbedResultsRenderer"]["tabs"];
                let Some(id) =
                    text(&tabs[1]["tabRenderer"]["endpoint"]["browseEndpoint"]["browseId"])
                else {
                    return Ok(None);
                };
                Ok(music(
                    &self.music_request("browse", json!({"browseId":id})).await?,
                ))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
#[test]
fn mutations() {
    let data = r#"[{"plainLyrics":"test","syncedLyrics":"[00:01.40] test"}]"#;
    let v = lrc(&json!([{"syncedLyrics":"[00:01.40] test"}]))
        .unwrap()
        .unwrap();
    assert_eq!(v["lines"][0]["timestamp"], 1400);
    assert!(v["lines"][0].get("words").is_none());
    let timed = timed_line(0, "<00:00.01>a <00:01.02>word<00:01.50>", &mut 2);
    assert_eq!(timed["line"], "a word");
    assert_eq!(
        timed["words"],
        json!([{"timestamp":10,"word":"a"},{"timestamp":1020,"word":"word"}])
    );
    assert_eq!(timed_line(0, "<text>", &mut 1)["line"], "<text>");
    assert_eq!(
        yandex("[00:00.01] test", 42, None)["lines"][0]["duration"],
        32
    );
    for seed in [
        data,
        "[00:00.12] test\n[00:00.15] ",
        r#"{"results":{"LYRICS_SYNC_JSON":[{}]},"lyrics":{"lines":[{}]}}"#,
        r#"{"contents":{"sectionListRenderer":{"contents":[{"musicDescriptionShelfRenderer":{"description":{"runs":[{"text":"X"}]}}}]}}}"#,
        r#"{"contents":{"elementRenderer":{"newElement":{"type":{"componentType":{"model":{"timedLyricsModel":{"lyricsData":{"timedLyricsData":[{"lyricLine":"x"}]}}}}}}}}}"#,
    ] {
        sites::mutate(seed, |s| {
            yandex(s, 1234, None);
            if let Ok(v) = sites::json(s.as_bytes()) {
                let _ = lrc(&v);
                music(&v);
                synced("deezer", &v);
                synced("spotify", &v);
            }
        });
    }
}
