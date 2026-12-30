use super::*;
use crate::{
    ByteSource, HttpInput, hls,
    http::{Bytes, Failure, Request, Retry},
    playing,
    stream::Fetch,
};
use media::{Block, Format, Reader};

use tokio::time::{Duration, Instant};

const RENEW: Duration = Duration::from_secs(600);
const MAX_INIT: usize = 4 << 20;
const NO_OGG: &str = "java.io.IOException: No OGG track detected in the stream.";

fn playback(mut e: TrackError) -> TrackError {
    e.severity = Severity::Fault;
    e.message = crate::PLAY_MESSAGE.into();
    e
}
impl SoundCloud {
    async fn stream_request(
        &self,
        url: &str,
        fresh: bool,
    ) -> std::result::Result<Response, Failure> {
        let mut req = Request::get(url);
        req.fresh = fresh;
        req.media = true;
        let r = self.fetch(req).await?;
        r.require_success("soundcloud stream")
            .map_err(|e| Failure::status(&r, e, false))?;
        Ok(r)
    }
    async fn address(&self, url: &str, fresh: bool) -> std::result::Result<String, Failure> {
        let response = self.stream_request(url, fresh).await?;
        data::text(&json(response).await?["url"]).ok_or_else(|| {
            fault("java.lang.NullPointerException")
                .because(Reason::Changed)
                .into()
        })
    }
    async fn playlist_for_playback(
        &self,
        url: &str,
        fresh: bool,
    ) -> std::result::Result<List, Failure> {
        let url = self.address(url, fresh).await?;
        let mut req = Request::get(url);
        req.fresh = fresh;
        req.media = true;
        let (_, body) = hls::playback_list(self.fetch(req).await?, "stream segments list").await?;
        Ok(List::parse(&body)?)
    }
    async fn part(&self, req: Request) -> std::result::Result<Response, Failure> {
        let r = self.fetch(req).await.map_err(playback)?;
        if !r.success() {
            let name = r.url.split(['?', '#']).next().unwrap_or_default();
            return Err(Failure::status(
                &r,
                hls::segment_error(&format!(
                    "java.io.IOException: Invalid status code from {name} URL: {}",
                    r.status
                ))
                .because(Reason::http(r.status)),
                true,
            ));
        }
        Ok(r)
    }
    pub(super) fn play(&self, t: &Track, on: &Playback) -> Result<Box<dyn Reader>> {
        let original = &t.info.identifier;
        let old;
        let id = if format_of(original).is_some() {
            original
        } else {
            let uri = t
                .info
                .uri
                .as_deref()
                .ok_or_else(|| playing("java.lang.NullPointerException"))?;
            old = on
                .wait(self.single(uri, false))?
                .ok_or_else(|| playing("java.lang.NullPointerException"))?;
            &old.info.identifier
        };
        let Some((probe, lookup)) = format_of(id) else {
            return Ok(Box::new(hls::Empty));
        };
        let duration = self.config.frame_buffer_duration_ms;
        if id.starts_with("M:") {
            let (url, r) = on
                .wait(Retry::open(&self.client, |fresh| async move {
                    let url = self.address(lookup, fresh).await?;
                    let mut r = self.stream_request(&url, fresh).await?;
                    if fresh {
                        r.confirm()
                            .await
                            .map_err(|e| Failure::interrupted(crate::stream::body_error(e)))?;
                    }
                    Ok((url, r))
                }))
                .map_err(playback)?;
            return media::open(
                "mp3",
                HttpInput::http(on, self.clone(), &url, r, duration, t.info.length),
            );
        }
        let list = on
            .wait(Retry::open(&self.client, |fresh| {
                self.playlist_for_playback(lookup, fresh)
            }))
            .map_err(playback)?;
        let init = list.init.clone();
        let times = list
            .segments
            .iter()
            .map(|(_, duration)| *duration)
            .collect();
        let list = Arc::new(Mutex::new(list));
        let parts = Parts {
            source: self.clone(),
            lookup: lookup.into(),
            list: list.clone(),
            index: Some(0),
        };
        let mut prefix = Bytes::new();
        if let Some(init) = init {
            let mut map = hls::Segments::single(
                Parts {
                    index: None,
                    ..parts.clone()
                },
                init,
            );
            prefix = on.wait(async {
                let mut data = Vec::new();
                let mut buf = vec![0; 16384];
                loop {
                    let n = map.read(&mut buf).await?;
                    if n == 0 {
                        return Ok(data.into());
                    }
                    if data.len() + n > MAX_INIT {
                        return Err(crate::http::too_large());
                    }
                    data.extend_from_slice(&buf[..n]);
                }
            })?;
        }
        let mut pending = hls::Segments::from_playlist(parts, prefix.clone());
        let inline_headers = probe == "ogg" && prefix.is_empty();
        if inline_headers {
            prefix = on.wait(ogg_headers(&mut pending))?;
            pending.prefix = prefix.clone();
        }
        Ok(Box::new(SegmentReader {
            on: on.clone(),
            source: self.clone(),
            lookup: lookup.into(),
            probe,
            times,
            prefix,
            inline_headers,
            list,
            pending: Some(pending),
            current: Box::new(hls::Empty),
            end_error: false,
        }))
    }
}

fn format_of(id: &str) -> Option<(&'static str, &str)> {
    let (kind, url) = id.split_once(':')?;
    let probe = match kind {
        "O" => "ogg",
        "A" => "mp4",
        "U" | "M" => "mp3",
        _ => return None,
    };
    Some((probe, url))
}

struct List {
    segments: Vec<(String, Option<i64>)>,
    init: Option<String>,
    checked: Instant,
}
impl List {
    fn parse(body: &str) -> Result<Self> {
        let init = hls::lines(body)
            .find_map(|line| line.strip_prefix("#EXT-X-MAP:"))
            .and_then(|s| data::between(s, "URI=\"", "\""))
            .map(str::to_owned);
        let segments = hls::entries(body)
            .map(|part| part.map(|(url, d)| (url.to_owned(), d)))
            .collect::<Result<_>>()?;
        Ok(Self {
            segments,
            init,
            checked: Instant::now(),
        })
    }
    fn update(&mut self, fresh: Result<Self>) -> bool {
        self.checked = Instant::now();
        if let Ok(new) = fresh
            && self
                .segments
                .iter()
                .map(|s| s.1)
                .eq(new.segments.iter().map(|s| s.1))
        {
            *self = new;
            true
        } else {
            tracing::error!(target: "com.sedmelluq.discord.lavaplayer.source.soundcloud.SoundCloudM3uAudioTrack", "Failed to update SoundCloud segment list, skipping.");
            false
        }
    }
}

#[derive(Clone)]
struct Parts {
    source: SoundCloud,
    lookup: String,
    list: Arc<Mutex<List>>,
    // None denotes EXT-X-MAP, which does not count in the durations.
    index: Option<usize>,
}
impl hls::Playlist for Parts {
    const MPEG_TS: bool = false;
    fn client(&self) -> &Client {
        &self.source.client
    }
    async fn advance(&mut self, fresh: bool) -> std::result::Result<Option<String>, Failure> {
        let Some(index) = self.index else {
            return Ok(None);
        };
        let mut list = self.list.lock().await;
        if index >= list.segments.len() {
            return Ok(None);
        }
        if list.checked.elapsed() > RENEW {
            list.update(
                self.source
                    .playlist_for_playback(&self.lookup, fresh)
                    .await
                    .map_err(|e| e.error),
            );
        }
        self.index = Some(index + 1);
        Ok(Some(list.segments[index].0.clone()))
    }
    async fn fetch(&self, req: Request) -> std::result::Result<Response, Failure> {
        self.source.part(req).await
    }
    async fn refresh(&self) -> std::result::Result<String, Failure> {
        let mut list = self.list.lock().await;
        let fresh = self
            .source
            .playlist_for_playback(&self.lookup, true)
            .await?;
        if !list.update(Ok(fresh)) {
            return Err(playing("java.io.IOException: SoundCloud segment list changed").into());
        }
        match self.index {
            Some(next) => next
                .checked_sub(1)
                .and_then(|i| list.segments.get(i))
                .map(|s| s.0.clone()),
            None => list.init.clone(),
        }
        .ok_or_else(|| playing("java.io.IOException: SoundCloud segment missing").into())
    }
}

struct SegmentReader {
    on: Playback,
    source: SoundCloud,
    lookup: String,
    probe: &'static str,
    times: Vec<Option<i64>>,
    prefix: Bytes,
    list: Arc<Mutex<List>>,
    inline_headers: bool,
    pending: Option<hls::Segments<Parts>>,
    current: Box<dyn Reader>,
    end_error: bool,
}
impl SegmentReader {
    fn open(&mut self, parts: hls::Segments<Parts>) -> Result<()> {
        let input =
            HttpInput::from_source(&self.on, parts, self.source.config.frame_buffer_duration_ms);
        self.current = media::open(self.probe, input).map_err(|e| {
            if self.probe == "mp4"
                && e.message
                    .starts_with("The audio codec used in the track is not supported")
            {
                TrackError::new(
                    Severity::Suspicious,
                    "No AAC audio track found in SoundCloud stream.",
                )
            } else if self.probe == "mp4"
                && (e.message == "Unknown MP4 format." || e.causes == ["java.io.IOException"])
            {
                TrackError::new(
                    Severity::Suspicious,
                    "Unknown MP4 format in SoundCloud stream.",
                )
            } else {
                e
            }
        })?;
        Ok(())
    }
}
impl Reader for SegmentReader {
    fn format(&self) -> Format {
        self.current.format()
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>> {
        // The player may request a seek before the first block. Do not start a useless download.
        if let Some(parts) = self.pending.take() {
            self.open(parts)?;
        }
        if std::mem::take(&mut self.end_error) {
            return Err(TrackError::new(
                Severity::Fault,
                "Something went wrong when decoding the track.",
            )
            .caused_by("java.io.EOFException"));
        }
        self.current.next_block()
    }
    fn seek(&mut self, ms: u64) -> Result<u64> {
        self.current = Box::new(hls::Empty);
        self.pending = None;
        self.end_error = false;
        let mut start = 0u64;
        for (index, duration) in self.times.iter().enumerate() {
            let Some(d) = duration.and_then(|d| u64::try_from(d).ok()) else {
                break;
            };
            let end = start.saturating_add(d);
            if ms < end {
                let source = Parts {
                    source: self.source.clone(),
                    lookup: self.lookup.clone(),
                    list: self.list.clone(),
                    index: Some(index),
                };
                let prefix = if index == 0 && self.inline_headers {
                    Bytes::new()
                } else {
                    self.prefix.clone()
                };
                self.pending = Some(hls::Segments::from_playlist(source, prefix));
                // The player discards the samples between this point and the target.
                return Ok(start);
            }
            start = end;
        }
        // SRC-134: the reference's MP3 decoder looks for a header even after the end.
        self.end_error = self.probe == "mp3";
        Ok(ms)
    }
}

// The intermediate segments start with audio pages, without OpusHead or OpusTags.
async fn ogg_headers(input: &mut impl ByteSource) -> Result<Bytes> {
    async fn read(input: &mut impl ByteSource, mut dst: &mut [u8]) -> Result<()> {
        while !dst.is_empty() {
            let n = input.read(dst).await?;
            if n == 0 {
                return Err(playing(NO_OGG));
            }
            dst = &mut dst[n..];
        }
        Ok(())
    }
    let mut headers = Vec::new();
    let mut packets = 0;
    while packets < 2 {
        let mut page = [0; 27];
        read(input, &mut page).await?;
        if !page.starts_with(b"OggS") {
            return Err(playing(NO_OGG));
        }
        let mut sizes = [0; 255];
        let laces = &mut sizes[..page[26] as usize];
        read(input, laces).await?;
        packets += laces.iter().filter(|&&b| b < 255).count();
        headers.extend(page);
        headers.extend_from_slice(laces);
        let start = headers.len();
        let end = start + laces.iter().map(|&v| v as usize).sum::<usize>();
        if end > MAX_INIT {
            return Err(playing(NO_OGG));
        }
        headers.resize(end, 0);
        read(input, &mut headers[start..]).await?;
    }

    Ok(headers.into())
}

#[cfg(fuzzing)]
pub(super) fn fuzz(text: &str) {
    if let Ok(mut list) = List::parse(text) {
        list.update(List::parse(text));
        for (url, _) in &list.segments {
            let _ = format_of(url);
        }
    }
}

#[cfg(all(test, feature = "soundcloud-tests"))]
#[path = "../../reference/soundcloud/replay.rs"]
mod replay;
