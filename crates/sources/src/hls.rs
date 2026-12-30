use crate::http::{Bytes, Client, HeaderMap, MAX_IDENTIFIER, Request, Response, TOTAL, resolve};
use crate::{
    http::{Failure, Retry},
    stream::{Fetch, Range},
};
use std::io::{Read, Seek};
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};
use track::{Severity, TrackError};

const MAX_LIST: usize = 1 << 20;
const MAX_ENTRIES: usize = 8192;
const MAX_SEGMENT: usize = 64 << 20;
const MAX_LISTS_PER_MINUTE: usize = 360;
const MAX_WAIT_MS: u64 = 30000;
const PACKET: usize = 188;

pub(crate) fn decoding(cause: impl Into<String>) -> TrackError {
    TrackError::new(
        Severity::Fault,
        "Something went wrong when decoding the track.",
    )
    .caused_by(cause)
}
pub(crate) fn segment_error(cause: &str) -> TrackError {
    decoding(format!("java.lang.RuntimeException: {cause}")).caused_by(cause)
}
fn list_error(cause: impl Into<String>) -> TrackError {
    TrackError::new(
        Severity::Suspicious,
        "Failed to get next part of the stream.",
    )
    .caused_by(cause)
}
fn unsupported() -> TrackError {
    TrackError::new(
        Severity::Common,
        "Unsupported HLS segment. Expected MPEG-TS with AAC (ADTS).",
    )
}
// A list exhausted without any segment is not a rejected format (PL-027).
pub(crate) struct Empty;
impl media::Reader for Empty {
    fn format(&self) -> media::Format {
        media::Format {
            sample_rate: 48000,
            channels: 2,
        }
    }
    fn next_block(&mut self) -> Result<Option<media::Block<'_>>, TrackError> {
        Ok(None)
    }
    fn seek(&mut self, _: u64) -> Result<u64, TrackError> {
        Ok(0)
    }
}
pub(super) fn open(mut input: crate::HttpInput) -> Result<Box<dyn media::Reader>, TrackError> {
    match input.read(&mut [0]) {
        Ok(0) => return Ok(Box::new(Empty)),
        Err(e) => {
            return Err(e
                .downcast::<TrackError>()
                .unwrap_or_else(|_| decoding("java.io.IOException")));
        }
        Ok(_) => input
            .rewind()
            .map_err(|_| decoding("java.io.IOException"))?,
    }
    media::open("mpegts-adts", input).map_err(|e| {
        if e.causes.first().is_some_and(|s| s == "java.io.IOException") {
            unsupported()
        } else {
            e
        }
    })
}
pub(crate) fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
        .map(|s| s.trim_matches(|c: char| c <= ' '))
        .filter(|s| !s.is_empty())
}
fn decimal(n: u64) -> String {
    let mut s = n.to_string();
    for i in (1..s.len()).rev().skip(2).step_by(3) {
        s.insert(i, ',');
    }
    s
}

/// Arguments of ExtendedM3uParser, commas within quotes included.
pub(crate) fn attribute<'a>(mut args: &'a str, key: &str) -> Option<&'a str> {
    let mut found = None;
    while let Some((name, rest)) = args.split_once('=') {
        let quoted = rest
            .strip_prefix('"')
            .and_then(|v| v.split_once('"'))
            .filter(|(_, end)| end.is_empty() || end.starts_with(','));
        let (value, tail) = quoted.unwrap_or_else(|| rest.split_once(',').unwrap_or((rest, "")));
        if name.trim() == key {
            found = Some(value);
        }
        args = tail.strip_prefix(',').unwrap_or(tail);
    }
    found
}
fn encrypted(body: &str) -> bool {
    lines(body).any(|line| match line.split_once(':') {
        Some(("#EXT-X-KEY" | "#EXT-X-SESSION-KEY", args)) => {
            attribute(args, "METHOD") != Some("NONE")
        }
        _ => false,
    })
}
fn variant(base: &str, body: &str, plugin: bool) -> Result<String, TrackError> {
    if !lines(body).any(|l| l.starts_with("#EXT-X-STREAM-INF")) {
        return Ok(base.to_owned());
    }
    let mut pending = false;
    for line in lines(body) {
        if line.starts_with('#') {
            pending |= matches!(
                line.split(':').next(),
                Some("#EXT-X-STREAM-INF" | "#EXTINF")
            );
        } else if pending {
            if plugin {
                return resolve(base, line);
            }
            if url::Url::parse(line).is_ok() {
                return Ok(line.into());
            }
            // PL-021: concatenation of the variant, URI resolution of the segments only.
            let prefix = base
                .strip_suffix('/')
                .unwrap_or(base)
                .rsplit_once('/')
                .map_or(base, |p| p.0);
            return Ok(format!(
                "{prefix}/{}",
                line.strip_prefix('/').unwrap_or(line)
            ));
        }
    }
    Err(decoding(
        "java.lang.IllegalStateException: No streams listed in HLS stream list.",
    ))
}
pub(crate) fn entries(text: &str) -> impl Iterator<Item = Result<(&str, Option<i64>), TrackError>> {
    let mut duration = None;
    lines(text)
        .filter_map(move |line| {
            if let Some(info) = line.strip_prefix("#EXTINF:") {
                duration = info
                    .split_once(',')
                    .and_then(|(s, _)| s.trim().parse::<f64>().ok())
                    .map(|s| (s * 1000.0) as i64);
            }
            (!line.starts_with('#')).then_some((line, duration))
        })
        .enumerate()
        .map(|(index, (line, duration))| {
            if index >= MAX_ENTRIES || line.len() > MAX_IDENTIFIER {
                Err(list_error("java.io.IOException: HLS list too large"))
            } else {
                Ok((line, duration))
            }
        })
}

fn next<'a>(text: &'a str, last: Option<&str>) -> Result<(Option<&'a str>, u64), TrackError> {
    let mut wait = 0;
    let mut selected = None;
    for (index, entry) in entries(text).enumerate() {
        let (line, duration) = entry?;
        if index == 0 {
            wait = duration.unwrap_or_default().max(0) as u64;
        }
        if Some(line) == last {
            selected = None
        } else if selected.is_none() {
            selected = Some(line)
        }
    }
    Ok((selected, wait.min(MAX_WAIT_MS)))
}

pub(crate) async fn list(r: Response, context: &str) -> Result<(String, String), TrackError> {
    playback_list(r, context).await.map_err(|e| e.error)
}
pub(crate) async fn playback_list(
    mut r: Response,
    context: &str,
) -> Result<(String, String), Failure> {
    if !r.success() {
        return Err(Failure::status(
            &r,
            list_error(format!(
                "java.io.IOException: Unexpected response code {} from {context}",
                r.status
            ))
            .because(track::Reason::http(r.status)),
            false,
        ));
    }
    let base = std::mem::take(&mut r.url);
    let b = r.bytes(MAX_LIST).await.map_err(as_list_error)?;
    Ok((base, String::from_utf8_lossy(&b).into_owned()))
}

pub(crate) trait Playlist: Send + Sync + 'static {
    const MPEG_TS: bool;
    fn client(&self) -> &Client;
    fn advance(
        &mut self,
        fresh: bool,
    ) -> impl Future<Output = Result<Option<String>, Failure>> + Send;
    fn fetch(&self, req: Request) -> impl Future<Output = Result<Response, Failure>> + Send;
    fn refresh(&self) -> impl Future<Output = Result<String, Failure>> + Send {
        async { Err(unsupported().into()) }
    }
}

pub(crate) struct Segments<P> {
    source: P,
    pub(crate) prefix: Bytes,
    url: Option<String>,
    range: Range,
    response: Option<Response>,
    received: usize,
    empty: usize,
}
impl<P: Playlist> Segments<P> {
    pub(crate) fn single(source: P, url: String) -> Self {
        Self {
            url: Some(url),
            ..Self::from_playlist(source, Bytes::new())
        }
    }
    pub(crate) fn from_playlist(source: P, prefix: Bytes) -> Self {
        Self {
            source,
            prefix,
            url: None,
            range: Range::default(),
            response: None,
            received: 0,
            empty: 0,
        }
    }
}
pub(crate) struct Live<C = Client> {
    client: C,
    pub(crate) url: String,
    pub(crate) segment_headers: HeaderMap,
    last: Option<String>,
    minute: Instant,
    requests: usize,
}
impl<C: Fetch> Segments<Live<C>> {
    pub(crate) async fn new(client: C, url: String, outer: bool) -> Result<Self, TrackError> {
        let mut s = Live::new(client, url);
        if outer {
            let (base, body) = match s.list("HLS stream list", false).await {
                Ok(list) => list,
                Err(e) => {
                    let mut retry = Retry::new(s.client.client(), e)?;
                    loop {
                        if let Some(list) = retry.run(s.list("HLS stream list", true)).await? {
                            break list;
                        }
                    }
                }
            };
            s.url = variant(&base, &body, C::PLUGIN_HLS)?;
        }
        Ok(Self::from_playlist(s, Bytes::new()))
    }
}
impl<C: Fetch> Live<C> {
    pub(crate) fn new(client: C, url: String) -> Self {
        Self {
            client,
            url,
            segment_headers: HeaderMap::new(),
            last: None,
            minute: Instant::now(),
            requests: 0,
        }
    }
    async fn list(&mut self, context: &str, fresh: bool) -> Result<(String, String), Failure> {
        if self.minute.elapsed() >= Duration::from_secs(60) {
            self.minute = Instant::now();
            self.requests = 0;
        }
        self.requests += 1;
        if self.requests > MAX_LISTS_PER_MINUTE {
            return Err(list_error("java.io.IOException: Too many HLS requests").into());
        }
        let mut req = Request::get(&self.url);
        req.fresh = fresh;
        req.media = true;
        let r = self.client.fetch_hls(req).await.map_err(as_list_error)?;
        let list = playback_list(r, context).await?;
        if C::PLUGIN_HLS && encrypted(&list.1) {
            return Err(TrackError::new(
                Severity::Common,
                "Encrypted HLS playlists are not supported.",
            )
            .because(track::Reason::Denied)
            .into());
        }
        Ok(list)
    }
}
impl<C: Fetch> Playlist for Live<C> {
    const MPEG_TS: bool = true;
    fn client(&self) -> &Client {
        self.client.client()
    }
    async fn advance(&mut self, fresh: bool) -> Result<Option<String>, Failure> {
        let start = Instant::now();
        loop {
            let (base, body) = self.list("stream segments list", fresh).await?;
            let (selected, wait) = next(&body, self.last.as_deref())?;
            if let Some(name) = selected {
                let target = resolve(&base, name)
                    .map_err(|e| decoding(e.causes.first().cloned().unwrap_or_default()))?;
                self.last = Some(name.into());
                return Ok(Some(target));
            }
            if start.elapsed() >= Duration::from_millis(wait) {
                return Ok(None);
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response, Failure> {
        req.headers.extend(self.segment_headers.clone());
        let r = self.client.fetch_hls(req).await.map_err(|mut e| {
            e.message = "Something went wrong when decoding the track.".into();
            e.severity = Severity::Fault;
            if let Some(first) = e.causes.first() {
                e.causes
                    .insert(0, format!("java.lang.RuntimeException: {first}"));
            }
            e
        })?;
        if !r.success() {
            return Err(Failure::status(
                &r,
                segment_error(&format!(
                    "java.io.IOException: Invalid status code from segment data URL: {}",
                    r.status
                ))
                .because(track::Reason::http(r.status)),
                false,
            ));
        }
        Ok(r)
    }
}

impl<P: Playlist> crate::ByteSource for Segments<P> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, TrackError> {
        if !self.prefix.is_empty() {
            let n = buf.len().min(self.prefix.len());
            buf[..n].copy_from_slice(&self.prefix.split_to(n));
            return Ok(n);
        }
        let e = match self.read_once(buf, false, false).await {
            Ok(n) => return Ok(n),
            Err(e) => e,
        };
        let mut retry = Retry::new(self.source.client(), e)?;
        loop {
            let refresh = retry.refresh();
            if let Some(n) = retry.run(self.read_once(buf, true, refresh)).await? {
                return Ok(n);
            }
        }
    }
}
impl<P: Playlist> Segments<P> {
    async fn open_segment(&mut self, fresh: bool) -> Result<Option<Response>, Failure> {
        if self.url.is_none() {
            self.url = timeout(TOTAL, self.source.advance(fresh))
                .await
                .map_err(|_| {
                    Failure::interrupted(list_error(
                        "java.net.SocketTimeoutException: Read timed out",
                    ))
                })??;
            self.received = 0;
            self.range = Range::default();
        }
        let Some(url) = &self.url else {
            return Ok(None);
        };
        let pos = self.received as u64;
        let req = self.range.request(url, pos, fresh)?;
        let mut r = self.source.fetch(req).await?;
        if r.size.is_some_and(|s| s > MAX_SEGMENT as u64) {
            return Err(too_large::<P>().into());
        }
        if pos == 0 {
            self.range = Range::from_response(&r);
        } else {
            self.range.align(&mut r, pos, true).await?;
        }
        Ok(Some(r))
    }
    async fn read_once(
        &mut self,
        buf: &mut [u8],
        fresh: bool,
        refresh: bool,
    ) -> Result<usize, Failure> {
        if refresh {
            self.url = Some(Box::pin(self.source.refresh()).await?);
        }
        while self.empty < 5 {
            if self.response.is_none() {
                self.response = Box::pin(self.open_segment(fresh)).await?;
            }
            let Some(r) = &mut self.response else { break };
            let result = match r.read(buf).await {
                Ok(0) if self.range.size.is_some_and(|s| s > self.received as u64) => {
                    Err(std::io::ErrorKind::UnexpectedEof.into())
                }
                other => other,
            };
            let n = result.map_err(|e| {
                self.response = None;
                if let Some(size) = self.range.size && (self.received as u64) < size
                    && matches!(e.kind(),std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset) {
                    return segment_error(&format!("org.apache.http.ConnectionClosedException: Premature end of Content-Length delimited message body (expected: {}; received: {})", decimal(size),decimal(self.received as u64)));
                }
                segment_error(match e.kind() {
                    std::io::ErrorKind::TimedOut => {
                        "java.net.SocketTimeoutException: Read timed out"
                    }
                    _ => "java.io.IOException: Incomplete HLS segment",
                })
            }).map_err(Failure::interrupted)?;
            if n == 0 {
                self.url = None;
                self.response = None;
                self.empty += 1;
                if P::MPEG_TS && !self.received.is_multiple_of(PACKET) {
                    return Err(unsupported().into());
                }
                continue;
            }
            self.empty = 0;
            if self.received + n > MAX_SEGMENT {
                return Err(too_large::<P>().into());
            }
            if P::MPEG_TS {
                for (at, mask, expected) in [(0, 0xff, 0x47), (3, 0xc0, 0)] {
                    let first = (PACKET + at - self.received % PACKET) % PACKET;
                    if buf[..n]
                        .iter()
                        .skip(first)
                        .step_by(PACKET)
                        .any(|b| b & mask != expected)
                    {
                        return Err(unsupported().into());
                    }
                }
            }
            self.received += n;
            return Ok(n);
        }
        Ok(0)
    }
}
fn too_large<P: Playlist>() -> TrackError {
    if P::MPEG_TS {
        unsupported()
    } else {
        decoding("java.io.IOException: HLS segment too large")
    }
}
pub(crate) fn as_list_error(mut e: TrackError) -> TrackError {
    e.message = "Failed to get next part of the stream.".into();
    e.severity = Severity::Suspicious;
    e
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(text: &str) {
    const BASE: &str = "http://example.invalid/a/list.m3u8";
    let _ = encrypted(text);
    for plugin in [false, true] {
        if let Ok(url) = variant(BASE, text, plugin) {
            let _ = resolve(&url, "b.ts");
        }
    }
    for args in lines(text).filter_map(|s| s.split_once(':')) {
        let _ = attribute(args.1, "URI");
    }
    // Playback of a finite list ends: each segment is chosen only once.
    let mut last = None;
    for _ in 0..64 {
        let Ok((Some(name), wait)) = next(text, last) else {
            break;
        };
        assert!(wait <= MAX_WAIT_MS && name.len() <= MAX_IDENTIFIER);
        let _ = resolve(BASE, name);
        last = Some(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playlist_rules() {
        let base = "http://site/hls/main.m3u8";
        assert_eq!(
            variant(
                base,
                "#EXT-X-STREAM-INF:BANDWIDTH=0\n#x\n/first\n#EXT-X-STREAM-INF:\nlast",
                false
            )
            .expect("variant"),
            "http://site/hls/first"
        );
        assert_eq!(
            variant(base, "#EXTINF:1,\nx.ts", false).expect("segments"),
            base
        );
        assert!(variant(base, "#EXT-X-STREAM-INF:", false).is_err());
        assert_eq!(
            variant(base, "#EXT-X-STREAM-INF:BANDWIDTH=1\n/hls/a.m3u8", true).unwrap(),
            "http://site/hls/a.m3u8"
        );
        assert!(!encrypted("#EXT-X-KEY:METHOD=NONE"));
        assert!(encrypted("#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES"));
        assert!(encrypted(
            "#EXT-X-KEY:URI=\"a,b\",METHOD=AES-128\n#EXT-X-KEY:METHOD=NONE"
        ));
        let list = "#EXTINF:9.009,\na.ts\n#EXTINF:2,\nb.ts\nc.ts\n#EXT-X-ENDLIST";
        for (prev, result) in [
            (None, Some("a.ts")),
            (Some("a.ts"), Some("b.ts")),
            (Some("c.ts"), None),
            (Some("absent"), Some("a.ts")),
        ] {
            assert_eq!(next(list, prev).expect("segment"), (result, 9009));
        }
        for d in ["-3,", "20", "abc,"] {
            assert_eq!(
                next(&format!("#EXTINF:{d}\na"), None).expect("duration").1,
                0
            );
        }
        assert_eq!(next("a\nb\na\nc", Some("a")).expect("last"), (Some("c"), 0));
    }
}
