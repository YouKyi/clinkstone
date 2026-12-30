//! Bandcamp, search by HTML page and tracks or albums in data-tralbum.
use super::{
    http::{Client, Request, data},
    sites::*,
    *,
};
use quick_xml::{Reader as Xml, events::Event};
use serde_json::Value;
use std::io::BufRead;

const MAX_ENTRIES: usize = 8192;
const MAX_PLAYLIST_BYTES: usize = 16 << 20;
const NO_INFO: &str = "Track information not found on the Bandcamp page.";

pub fn new(client: Client, frame_buffer_duration_ms: u64) -> Box<dyn Source> {
    Box::new(Bandcamp {
        client,
        duration: frame_buffer_duration_ms,
    })
}

struct Bandcamp {
    client: Client,
    duration: u64,
}

fn page(id: &str) -> Option<(&str, bool)> {
    let id = id.split('?').next()?;
    let (scheme, rest) = id.split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    let label = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    };
    if !matches!(scheme, "http" | "https")
        || !(host == "bandcamp.com" || host.strip_suffix(".bandcamp.com").is_some_and(label))
    {
        return None;
    }
    let (kind, slug) = path.split_once('/')?;
    if !matches!(kind, "track" | "album") || !label(slug.strip_suffix('/').unwrap_or(slug)) {
        return None;
    }
    Some((&id[..id.len() - path.len() - 1], kind == "album"))
}

fn tralbum(html: &str) -> Result<Value, TrackError> {
    let s = data::between(html, "data-tralbum=\"", "\"")
        .ok_or_else(|| TrackError::new(Severity::Suspicious, NO_INFO))?;
    json(s.replace("&quot;", "\"").as_bytes())
}

fn song(
    base: &str,
    v: &Value,
    artist: &str,
    art: Option<String>,
    isrc: Option<String>,
) -> Result<Track, TrackError> {
    let duration = v["duration"].as_f64().or_else(||v["duration"].as_str()?.parse().ok())
        .ok_or_else(|| {
            fault(r#"java.lang.NullPointerException: Cannot invoke "java.lang.Double.doubleValue()" because the return value of "com.sedmelluq.discord.lavaplayer.tools.JsonBrowser.as(java.lang.Class)" is null"#)
        })?;
    let identifier = format!(
        "{}{}",
        base,
        data::text(&v["title_link"]).as_deref().unwrap_or("null")
    );
    Ok(track(
        "bandcamp",
        TrackInfo {
            uri: Some(identifier.clone()),
            identifier,
            title: data::text(&v["title"]).unwrap_or_default(),
            author: artist.into(),
            length: (duration * 1000.0) as i64,
            is_stream: false,
            artwork_url: art,
            isrc,
        },
    ))
}

fn encodable(t: &Track) -> bool {
    // Modified UTF takes at most twice the UTF-8 size.
    let ok = t.info.identifier.len() <= http::MAX_IDENTIFIER
        && (loads::track_size(t) <= u16::MAX as usize / 2 || t.encode().is_ok());
    if !ok {
        skip();
    }
    ok
}

fn skip() {
    tracing::warn!(
        target:"com.sedmelluq.discord.lavaplayer.source.bandcamp.BandcampAudioSourceManager",
        "Skipping an unplayable Bandcamp track."
    );
}

fn metadata(base: &str, album: bool, v: &Value) -> Result<Item, TrackError> {
    let artist = data::text(&v["artist"]);
    let art =
        data::text(&v["art_id"]).map(|id| format!("https://f4.bcbits.com/img/a{id:0>10}_1.png"));
    let entries = &v["trackinfo"];
    if !album {
        let t = song(
            base,
            &entries[0],
            artist.as_deref().unwrap_or_default(),
            art,
            data::text(&v["current"]["isrc"]),
        )?;
        if entries[0]["title"].is_null() {
            return Ok(null_text());
        }
        return Ok(Item::Result(LoadResult::Track(t)));
    }
    // The common fields are duplicated in each encoded track.
    let mut budget = MAX_PLAYLIST_BYTES;
    let mut tracks = Vec::new();
    for row in data::values(entries).take(MAX_ENTRIES) {
        let Some(artist) = artist.as_deref() else {
            skip();
            break;
        };
        if row["title"].is_null() {
            skip();
            continue;
        }
        // Also count the copies made for the rows that will fail at encoding.
        let common = artist.len() + art.as_ref().map_or(0, String::len);
        if common > budget {
            break;
        }
        budget -= common;
        let Ok(t) = song(base, row, artist, art.clone(), None) else {
            skip();
            continue;
        };
        let size = loads::track_size(&t) - common;
        if size > budget {
            break;
        }
        budget -= size;
        if encodable(&t) {
            tracks.push(t);
        }
    }
    Ok(Item::Result(LoadResult::Playlist {
        name: data::text(&v["current"]["title"]).unwrap_or_default(),
        selected_track: -1,
        plugin_info: serde_json::json!({}),
        tracks,
    }))
}

#[derive(Default)]
struct Row {
    kind: String,
    title: String,
    url: String,
    artist: String,
    art: Option<String>,
}

impl Row {
    fn finish(self) -> Option<Track> {
        if !self.kind.trim().eq_ignore_ascii_case("track") {
            return None;
        }
        let text = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let artist = text(&self.artist);
        let artist = artist.strip_prefix("by ").unwrap_or(&artist);
        let id = text(self.url.split('?').next()?);
        let t = track(
            "bandcamp",
            TrackInfo {
                uri: Some(id.clone()),
                identifier: id,
                title: text(&self.title),
                author: artist.split(',').next()?.trim().into(),
                length: UNKNOWN_LENGTH,
                is_stream: false,
                artwork_url: Some(self.art.unwrap_or_default()),
                isrc: None,
            },
        );
        encodable(&t).then_some(t)
    }
}

// Only the descendants of a result row. The parser does not keep the DOM.
fn search(html: &str) -> LoadResult {
    let mut xml = Xml::from_str(html);
    let config = xml.config_mut();
    config.check_end_names = false;
    config.allow_dangling_amp = true;
    config.allow_unmatched_ends = true;
    let mut rows = Vec::new();
    let mut row = Row::default();
    let mut stack: Vec<(String, &str)> = Vec::new();
    while rows.len() < MAX_ENTRIES && stack.len() < 128 {
        let Ok(ev) = xml.read_event() else { break };
        let field = stack.last().map_or("", |t| t.1);
        let text = match field {
            "itemtype" => Some(&mut row.kind),
            "title" => Some(&mut row.title),
            "url" => Some(&mut row.url),
            "subhead" => Some(&mut row.artist),
            _ => None,
        };
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let tag = e.name().0.to_ascii_lowercase();
                // In HTML, the content of these tags is raw text, not markup.
                if matches!(ev, Event::Start(_))
                    && matches!(tag.as_str(), "script" | "style" | "title" | "textarea")
                {
                    let mut raw = xml.stream();
                    let rest = raw.fill_buf().unwrap_or_default();
                    let end = rest
                        .windows(tag.len() + 2)
                        .position(|w| {
                            w.starts_with(b"</") && w[2..].eq_ignore_ascii_case(tag.as_bytes())
                        })
                        .unwrap_or(rest.len());
                    raw.consume(end);
                    continue;
                }
                let mut next = match (field, tag.as_str()) {
                    ("heading", "a") => "title",
                    ("itemurl", "a") => "url",
                    _ => field,
                };
                for a in e.html_attributes().with_checks(false).flatten() {
                    if a.key.0.eq_ignore_ascii_case("class") {
                        for class in a.value.split_ascii_whitespace() {
                            if let Some(name) = [
                                "searchresult",
                                "itemtype",
                                "heading",
                                "itemurl",
                                "subhead",
                                "art",
                            ]
                            .into_iter()
                            .find(|&v| v == class)
                            {
                                next = name;
                                break;
                            }
                        }
                    } else if tag == "img"
                        && field == "art"
                        && a.key.0.eq_ignore_ascii_case("src")
                        && row.art.is_none()
                    {
                        row.art = Some(
                            quick_xml::escape::unescape(&a.value)
                                .unwrap_or_else(|_| a.value.as_ref().into())
                                .into_owned(),
                        );
                    }
                }
                if (stack.is_empty() && next != "searchresult")
                    || matches!(ev, Event::Empty(_))
                    || matches!(
                        tag.as_str(),
                        "img"
                            | "br"
                            | "hr"
                            | "input"
                            | "source"
                            | "wbr"
                            | "area"
                            | "meta"
                            | "link"
                            | "embed"
                            | "track"
                            | "col"
                            | "param"
                            | "base"
                    )
                {
                    continue;
                }
                stack.push((tag, next));
            }
            Event::End(e) => {
                if let Some(i) = stack
                    .iter()
                    .rposition(|(tag, _)| tag.eq_ignore_ascii_case(e.name().0))
                {
                    stack.truncate(i);
                    if i == 0
                        && let Some(t) = std::mem::take(&mut row).finish()
                    {
                        rows.push(t);
                    }
                }
            }
            Event::Text(s) => {
                if let Some(t) = text {
                    t.push_str(&s);
                }
            }
            Event::CData(s) => {
                if let Some(t) = text {
                    t.push_str(&s);
                }
            }
            Event::GeneralRef(s) => {
                if let Some(t) = text {
                    entity(t, &s);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if rows.is_empty() {
        LoadResult::Empty
    } else {
        LoadResult::Search(rows)
    }
}

impl Bandcamp {
    async fn lookup(&self, id: &str) -> Result<Option<Item>, TrackError> {
        let target;
        let (url, info) = if let Some(query) = id.strip_prefix("bcsearch:") {
            let params = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("q", query)
                .append_pair("item_type", "t")
                .finish();
            target = format!("https://bandcamp.com/search?{params}");
            (target.as_str(), None)
        } else if let Some(info) = page(id) {
            (id, Some(info))
        } else {
            return Ok(None);
        };
        let response = self.client.request(Request::get(url)).await?;
        if response.status == 404 {
            return Ok(Some(Item::Result(LoadResult::Empty)));
        }
        response.require_success("track page")?;
        let body = response.bytes(MAX_PAGE).await?;
        let html = String::from_utf8_lossy(&body);
        Ok(Some(match info {
            Some((base, album)) => metadata(base, album, &tralbum(&html)?)?,
            None => Item::Result(search(&html)),
        }))
    }
}

impl Source for Bandcamp {
    fn name(&self) -> &str {
        "bandcamp"
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(async move {
            self.lookup(&r.identifier).await.map_err(|e| {
                if e.message == NO_INFO {
                    e
                } else {
                    context(
                        e,
                        Severity::Fault,
                        "Loading information for a Bandcamp resource failed.",
                    )
                }
            })
        })
    }
    fn open(&self, t: &Track, on: &Playback) -> Result<Box<dyn Reader>, TrackError> {
        let body = on
            .wait(async {
                let r = self
                    .client
                    .request(Request::get(&t.info.identifier))
                    .await?;
                r.require_success("track page")?;
                r.bytes(MAX_PAGE).await
            })
            .map_err(playback)?;
        let v = tralbum(&String::from_utf8_lossy(&body))
            .map_err(|e| if e.message.is_empty() { playback(e) } else { e })?;
        let url=data::text(&v["trackinfo"][0]["file"]["mp3-128"]).ok_or_else(||playing(r#"java.lang.NullPointerException: Cannot invoke "String.length()" because "this.input" is null"#))?;
        media::open(
            "mp3",
            HttpInput::open(on, self.client.clone(), &url, self.duration, t.info.length)?,
        )
    }
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(kind: u8, text: &str) {
    match kind % 4 {
        0 => {
            let _ = page(text);
        }
        1 => {
            let _ = search(text);
        }
        n => {
            if let Ok(v) = tralbum(text).or_else(|_| json(text.as_bytes())) {
                let _ = metadata("https://a.bandcamp.com", n == 2, &v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages() {
        for id in [
            "http://localhost:9000/a.bandcamp.com/track/b",
            "http://2130706433/x.bandcamp.com/track/b",
            "http://[::1]:80/x.bandcamp.com/album/b",
            "https://redis:6379/x.bandcamp.com/album/y",
            "https://e@a.bandcamp.com/album/b",
            "https://a.bandcamp.com.e/track/b",
        ] {
            assert!(page(id).is_none());
        }
        let html = r#"<li class="searchresult"><b class="itemtype">track</b><a class="subhead">by Toby Smith, album</a><p class="heading"><a>A &amp; B</a></p></li>"#;
        let LoadResult::Search(v) = search(html) else {
            panic!()
        };
        assert_eq!(v[0].info.author, "Toby Smith");
        assert_eq!(v[0].info.title, "A & B");
        // An apostrophe in a script must not swallow the results.
        let page = format!(
            "<!DOCTYPE html><html><head><SCRIPT>if (a<b) {{ // don't\n}}</script>\
             <style>a>b{{content:'\"'}}</style></head><ul>{html}</ul></html>"
        );
        assert!(matches!(search(&page), LoadResult::Search(v) if v.len() == 1));
        mutate(html, |s| {
            search(s);
        });
        mutate(
            r#"data-tralbum="{&quot;trackinfo&quot;:[{duration:2,title:3}]}" "#,
            |s| {
                if let Ok(v) = tralbum(s) {
                    let _ = metadata("base", true, &v);
                    let _ = metadata("base", false, &v);
                }
            },
        );
    }
}
