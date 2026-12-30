use super::*;
use http::data::{boolean, duration_ms, number, seconds_to_ms, text, values};

fn first(v: &Value) -> Option<String> {
    text(&v["runs"][0]["text"])
}
fn nonempty<'a>(fields: &[&'a Value]) -> Option<&'a str> {
    fields
        .iter()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
}
fn label(v: &Value) -> Option<String> {
    first(v).or_else(|| text(&v["simpleText"]))
}
fn joined(v: &Value, sep: &str) -> Option<String> {
    text(&v["simpleText"]).or_else(|| {
        v["runs"].as_array().map(|runs| {
            runs.iter()
                .filter_map(|s| text(&s["text"]))
                .collect::<Vec<_>>()
                .join(sep)
        })
    })
}
pub(super) fn status(v: &Value, retry: bool) -> Result<bool, TrackError> {
    let reason = v["reason"].as_str().unwrap_or_default();
    let detail = || {
        joined(
            &v["errorScreen"]["playerErrorMessageRenderer"]["subreason"],
            "\n",
        )
        .or_else(|| text(&v["reason"]))
    };
    let err = match v["status"].as_str() {
        Some("OK") => return Ok(false),
        None => fail("No playability status block."),
        Some("ERROR") => fail(text(&v["reason"]).unwrap_or_else(|| "null".into())),
        Some("UNPLAYABLE") => match detail() {
            Some(s)
                if !retry
                    && s.contains(
                        "Playback on other websites has been disabled by the video owner",
                    ) =>
            {
                return Ok(true);
            }
            Some(s) => fail(s),
            None => suspicious("This video is unplayable."),
        },
        Some("LOGIN_REQUIRED") if reason.contains("This video is private") => fail(PRIVATE),
        Some("LOGIN_REQUIRED")
            if reason.contains("This video may be inappropriate for some users") =>
        {
            suspicious("This video requires age verification.")
        }
        Some("LOGIN_REQUIRED") => fail("This video requires login."),
        Some("LIVE_STREAM_OFFLINE") if !v["errorScreen"]["ypcTrailerRenderer"].is_null() => {
            fail("This trailer cannot be loaded.")
        }
        Some("CONTENT_CHECK_REQUIRED" | "LIVE_STREAM_OFFLINE") => {
            fail(detail().unwrap_or_else(|| "null".into()))
        }
        _ => fail("This video cannot be viewed anonymously."),
    };
    Err(err.because(match v["status"].as_str() {
        Some("ERROR" | "LIVE_STREAM_OFFLINE") => Reason::Missing,
        Some("LOGIN_REQUIRED" | "UNPLAYABLE" | "CONTENT_CHECK_REQUIRED" | "AGE_CHECK_REQUIRED") => {
            Reason::Denied
        }
        _ => Reason::Changed,
    }))
}

fn artwork(item: &Value, id: &str) -> String {
    let thumb = &item["thumbnail"];
    if let Some(s) = thumb["musicThumbnailRenderer"]["thumbnail"]["thumbnails"][0]["url"].as_str() {
        return s
            .split_once('=')
            .map_or_else(|| s.into(), |(base, _)| format!("{base}=w1000-h1000"));
    }
    thumb["thumbnails"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|v| v["url"].as_str())
        .filter(|s| s.contains("maxresdefault"))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"))
}
fn missing() -> TrackError {
    fail("Loading information for video failed").because(Reason::Changed)
}
fn millis(t: Option<String>) -> Result<i64, TrackError> {
    duration_ms(&t.ok_or_else(missing)?).map_err(fail)
}

pub(super) struct Extract<'a> {
    pub client: &'a str,
    pub art: bool,
}
impl Extract<'_> {
    fn track(
        &self,
        item: &Value,
        id: &str,
        title: Option<String>,
        author: Option<String>,
        length: i64,
        is_stream: bool,
    ) -> Result<Track, TrackError> {
        if !id::video_id(id) {
            return Err(suspicious(MISMATCH));
        }
        let info = TrackInfo {
            identifier: id.into(),
            title: title.ok_or_else(missing)?,
            author: author.unwrap_or_else(|| "Unknown artist".into()),
            length,
            is_stream,
            uri: Some(format!("https://www.youtube.com/watch?v={id}")),
            isrc: None,
            artwork_url: self.art.then(|| artwork(item, id)),
        };
        Ok(Track {
            info,
            source_name: "youtube".into(),
            source_data: vec![],
            position: 0,
        })
    }
    pub fn video(&self, response: &Value, id: &str) -> Result<Track, TrackError> {
        let item = &response["videoDetails"];
        let micro = &response["microformat"]["playerMicroformatRenderer"];
        let title = nonempty(&[
            &item["title"],
            &item["title"]["simpleText"],
            &item["title"]["runs"][0]["text"],
            &micro["title"]["simpleText"],
            &micro["title"]["title"],
        ])
        .unwrap_or("Unknown title");
        let author = nonempty(&[
            &item["author"],
            &micro["ownerChannelName"],
            &micro["pageOwnerDetails"]["name"],
        ]);
        let live = boolean(&item["isLive"], false);
        let seconds = number(&item["lengthSeconds"], 0);
        let duration = if seconds == 0 || live {
            UNKNOWN_LENGTH
        } else {
            seconds_to_ms(seconds).map_err(fail)?
        };
        self.track(
            item,
            id,
            Some(title.into()),
            author.map(str::to_owned),
            duration,
            live,
        )
    }
    fn result(&self, v: &Value, tracks: &mut Vec<Track>) -> Result<(), TrackError> {
        if v.is_null() || !v["unplayableText"].is_null() {
            return Ok(());
        }
        let title = if v["headline"].is_null() {
            &v["title"]
        } else {
            &v["headline"]
        };
        let (id, author, duration) = if !v["lengthText"].is_null() {
            (
                &v["videoId"],
                first(&v["longBylineText"]).or_else(|| first(&v["shortBylineText"])),
                label(&v["lengthText"]),
            )
        } else if self.client == "ANDROID_MUSIC" {
            let runs = &v["menu"]["menuRenderer"]["title"]["musicMenuTitleRenderer"]["secondaryText"]
                ["runs"];
            (
                &v["onTap"]["watchEndpoint"]["videoId"],
                text(&runs[0]["text"]),
                text(&runs[2]["text"]).or_else(|| first(&runs[2])),
            )
        } else {
            return Ok(());
        };
        if let Some(id) = id.as_str() {
            tracks.push(self.track(v, id, label(title), author, millis(duration)?, false)?);
        }
        Ok(())
    }
    fn music(&self, v: &Value, tracks: &mut Vec<Track>) -> Result<(), TrackError> {
        let columns = &v["flexColumns"];
        let meta = &columns[0]["musicResponsiveListItemFlexColumnRenderer"]["text"]["runs"][0];
        let Some(id) = meta["navigationEndpoint"]["watchEndpoint"]["videoId"].as_str() else {
            return Ok(());
        };
        let runs = &columns[1]["musicResponsiveListItemFlexColumnRenderer"]["text"]["runs"];
        let last = runs
            .as_array()
            .and_then(|a| a.last())
            .ok_or_else(|| fail("Index 0 out of bounds for length 0"))?;
        if last["navigationEndpoint"].is_null() {
            tracks.push(self.track(
                v,
                id,
                text(&meta["text"]),
                text(&runs[0]["text"]),
                millis(text(&last["text"]))?,
                false,
            )?);
        }
        Ok(())
    }
    pub fn search(&self, v: &Value) -> Result<LoadResult, TrackError> {
        let mut tracks = Vec::new();
        let contents = &v["contents"];
        let absent = || fail("Failed to extract search results").because(Reason::Changed);
        if matches!(self.client, "MUSIC" | "ANDROID_MUSIC") {
            let tabs = contents["tabbedSearchResultsRenderer"]["tabs"]
                .as_array()
                .ok_or_else(absent)?;
            for tab in tabs.iter().take(if self.client == "MUSIC" {
                1
            } else {
                tabs.len()
            }) {
                let sections = tab["tabRenderer"]["content"]["sectionListRenderer"]["contents"]
                    .as_array()
                    .ok_or_else(absent)?;
                for section in sections {
                    if self.client == "ANDROID_MUSIC" {
                        self.result(&section["musicCardShelfRenderer"], &mut tracks)?;
                    } else if !section["musicShelfRenderer"].is_null() {
                        for row in section["musicShelfRenderer"]["contents"]
                            .as_array()
                            .ok_or_else(absent)?
                        {
                            self.music(&row["musicResponsiveListItemRenderer"], &mut tracks)?;
                        }
                        break;
                    }
                }
            }
        } else {
            let (root, key) = match self.client {
                "WEB" => (
                    &contents["twoColumnSearchResultsRenderer"]["primaryContents"],
                    "videoRenderer",
                ),
                "MWEB" => (contents, "videoWithContextRenderer"),
                _ => (contents, "compactVideoRenderer"),
            };
            for section in root["sectionListRenderer"]["contents"]
                .as_array()
                .ok_or_else(absent)?
            {
                for row in values(&section["itemSectionRenderer"]["contents"]) {
                    self.result(&row[key], &mut tracks)?;
                }
            }
        }
        Ok(if tracks.is_empty() {
            LoadResult::Empty
        } else {
            LoadResult::Search(tracks)
        })
    }
    pub fn mix(&self, v: &Value, video: &str) -> Result<LoadResult, TrackError> {
        let c = &v["contents"];
        let list = match self.client {
            "WEB" => &c["twoColumnWatchNextResults"]["playlist"]["playlist"],
            "ANDROID_MUSIC" => {
                let tabs = &c["singleColumnMusicWatchNextResultsRenderer"]["tabbedRenderer"]["watchNextTabbedResultsRenderer"]
                    ["tabs"];
                let tab = values(tabs)
                    .find(|t| {
                        t["tabRenderer"]["title"]
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case("Up next"))
                    })
                    .unwrap_or(&Value::Null);
                &tab["tabRenderer"]["content"]["musicQueueRenderer"]["content"]["playlistPanelRenderer"]
            }
            _ => &c["singleColumnWatchNextResults"]["playlist"]["playlist"],
        };
        let mut tracks = Vec::new();
        for row in values(&list["contents"]) {
            self.result(&row["playlistPanelVideoRenderer"], &mut tracks)?
        }
        if tracks.is_empty() {
            return Err(suspicious("Could not find tracks from mix."));
        }
        Ok(playlist(
            text(&list["title"]).unwrap_or_else(|| "YouTube mix".into()),
            tracks,
            Some(video),
        ))
    }
    pub fn title(&self, v: &Value) -> Result<String, TrackError> {
        for alert in values(&v["alerts"]) {
            let renderer = &alert["alertRenderer"];
            if renderer["type"] == "ERROR" {
                return Err(fail(joined(&renderer["text"], "").unwrap_or_default()));
            }
        }
        let h = &v["header"];
        let title = match self.client {
            "ANDROID" => {
                &h["pageHeaderRenderer"]["content"]["elementRenderer"]["newElement"]["type"]["componentType"]
                    ["model"]["youtubeModel"]["viewModel"]["pageHeaderViewModel"]["title"]["dynamicTextViewModel"]
                    ["text"]["content"]
            }
            "IOS" | "MWEB" => &h["pageHeaderRenderer"]["pageTitle"],
            "WEB" => &v["metadata"]["playlistMetadataRenderer"]["title"],
            _ => &h["playlistHeaderRenderer"]["title"]["runs"][0]["text"],
        };
        nonempty(&[
            title,
            &h["playlistHeaderRenderer"]["title"]["runs"][0]["text"],
            &h["pageHeaderRenderer"]["pageTitle"],
            &v["metadata"]["playlistMetadataRenderer"]["title"],
        ])
        .map(str::to_owned)
        .ok_or_else(|| fail("Failed to extract playlist name"))
    }
    fn lockup(&self, v: &Value) -> Result<Option<Track>, TrackError> {
        let Some(id) = nonempty(&[
            &v["contentId"],
            &v["rendererContext"]["commandContext"]["onTap"]["innertubeCommand"]["watchEndpoint"]["videoId"],
        ]) else {
            return Ok(None);
        };
        let meta = &v["metadata"]["lockupMetadataViewModel"];
        let title = nonempty(&[&meta["title"]["content"]]).unwrap_or("Unknown track");
        let author = values(&meta["metadataRows"])
            .find_map(|row| nonempty(&[&row["metadataParts"][0]["text"]["content"]]));
        let duration = values(&v["contentImage"]["thumbnailViewModel"]["overlays"])
            .find_map(|overlay| {
                let badge = &overlay["thumbnailOverlayTimeStatusRenderer"]["text"];
                nonempty(&[&badge["simpleText"], &badge["runs"][0]["text"]])
            })
            .map(duration_ms)
            .transpose()
            .map_err(fail)?
            .unwrap_or(UNKNOWN_LENGTH);
        self.track(
            v,
            id,
            Some(title.into()),
            author.map(str::to_owned),
            duration,
            false,
        )
        .map(Some)
    }
    pub fn page(
        &self,
        v: &Value,
        initial: bool,
        tracks: &mut Vec<Track>,
    ) -> Result<Option<String>, TrackError> {
        let web = matches!(self.client, "WEB" | "MWEB");
        let tv = self.client == "TVHTML5_SIMPLY";
        let list = if !initial {
            if web {
                &v["onResponseReceivedActions"][0]["appendContinuationItemsAction"]["continuationItems"]
            } else {
                &v["continuationContents"]["playlistVideoListContinuation"]
            }
        } else {
            let c = &v["contents"];
            let root = if tv {
                c
            } else {
                let render = if self.client == "WEB" {
                    "twoColumnBrowseResultsRenderer"
                } else {
                    "singleColumnBrowseResultsRenderer"
                };
                &c[render]["tabs"][0]["tabRenderer"]["content"]
            };
            let first = &root["sectionListRenderer"]["contents"][0];
            let inner = if web || self.client == "IOS" {
                &first["itemSectionRenderer"]["contents"][0]
            } else {
                first
            };
            let list = &inner["playlistVideoListRenderer"];
            if self.client == "WEB" && list.is_null() {
                &first["itemSectionRenderer"]["contents"]
            } else {
                list
            }
        };
        let rows = if list["contents"].is_null() {
            list
        } else {
            &list["contents"]
        };
        let mut token = None;
        for row in values(rows) {
            if web && token.is_none() && !row["continuationItemRenderer"].is_null() {
                let e = &row["continuationItemRenderer"]["continuationEndpoint"];
                token =
                    text(&e["continuationCommand"]["token"])
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            text(
                                &e["commandExecutorCommand"]["commands"][1]["continuationCommand"]
                                    ["token"],
                            )
                        });
            }
            let item = &row[if tv {
                "videoRenderer"
            } else {
                "playlistVideoRenderer"
            }];
            if !tv && item.is_null() {
                if let Some(track) = self.lockup(&row["lockupViewModel"])? {
                    if tracks.len() >= 10000 {
                        return Err(fail("Playlist too large"));
                    }
                    tracks.push(track);
                }
                continue;
            }
            let author = if tv && item["shortBylineText"].is_null() {
                &item["longBylineText"]
            } else {
                &item["shortBylineText"]
            };
            if author.is_null() || (!tv && item["isPlayable"].is_null()) {
                continue;
            }
            let Some(id) = item["videoId"].as_str() else {
                continue;
            };
            let title = text(&item["title"]["simpleText"]).or_else(|| first(&item["title"]));
            let duration = if tv {
                label(&item["lengthText"])
                    .map(|s| duration_ms(&s))
                    .transpose()
                    .map_err(fail)?
                    .unwrap_or(UNKNOWN_LENGTH)
            } else {
                seconds_to_ms(number(&item["lengthSeconds"], UNKNOWN_LENGTH)).map_err(fail)?
            };
            if tracks.len() >= 10000 {
                return Err(fail("Playlist too large"));
            }
            tracks.push(self.track(item, id, title, first(author), duration, false)?);
        }
        if !web {
            token = text(&list["continuations"][0]["nextContinuationData"]["continuation"])
        }
        Ok(token.filter(|s| !s.is_empty()))
    }
}

pub(super) fn playlist(name: String, tracks: Vec<Track>, selected: Option<&str>) -> LoadResult {
    let selected_track = tracks
        .iter()
        .position(|t| Some(t.info.identifier.as_str()) == selected)
        .map_or(-1, |i| i as i32);
    LoadResult::Playlist {
        name,
        selected_track,
        plugin_info: json!({}),
        tracks,
    }
}
