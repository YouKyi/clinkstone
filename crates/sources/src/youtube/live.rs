use super::*;
use super::{
    format::media_url,
    playback::{Resource, set},
};
use crate::{
    ByteSource, HttpInput,
    http::{Failure, Retry},
    stream::Range,
};
use media::{Block, Format};
use std::io::{Cursor, Read};
use tokio::time::{sleep, timeout};

fn invalid() -> TrackError {
    suspicious("Unknown MP4 format.")
}
fn event(mut data: &[u8]) -> Result<Option<(u64, u64)>, TrackError> {
    let mut found = None;
    for _ in 0..65536 {
        if data.is_empty() {
            return Ok(found);
        }
        let header = data.get(..8).ok_or_else(invalid)?;
        let mut size = u32::from_be_bytes(header[..4].try_into().map_err(|_| invalid())?) as usize;
        if size == 0 {
            size = data.len()
        }
        if size == 1 {
            size = usize::try_from(u64::from_be_bytes(
                data.get(8..16)
                    .ok_or_else(invalid)?
                    .try_into()
                    .map_err(|_| invalid())?,
            ))
            .map_err(|_| invalid())?;
        }
        if size < 8 || size > data.len() {
            return Err(invalid());
        }
        if &header[4..] == b"emsg" {
            let payload = String::from_utf8_lossy(&data[8..size]);
            let find = |key| {
                http::data::between(&payload, key, "\r\n").and_then(|n| n.parse::<u64>().ok())
            };
            if let (Some(sq), Some(us)) = (find("Sequence-Number: "), find("Target-Duration-Us: "))
            {
                found = Some((sq, us / 1_000_000 * 1000))
            }
        }
        data = &data[size..];
    }
    Err(invalid())
}

const MAX_SEGMENT: usize = 16 << 20;

#[derive(Default)]
struct Download {
    range: Range,
    data: Vec<u8>,
}
impl Download {
    async fn read(
        &mut self,
        resource: &Resource,
        url: &Url,
        fresh: bool,
        first: bool,
    ) -> Result<Option<Url>, Failure> {
        let pos = self.data.len() as u64;
        let mut r = resource
            .download(url.clone(), false, None, Some((&self.range, pos, fresh)))
            .await?;
        // During a live stream, an empty response also signals the end on an expired URL.
        if !first && pos == 0 && r.size == Some(0) && !matches!(r.status, 429 | 500..=599) {
            return Ok(None);
        }
        if !r.success() && (first || r.status != 204) {
            let error = if first {
                fail(format!("Not success status code: {}", r.status))
            } else {
                invalid()
            };
            return Err(Failure::status(
                &r,
                error.because(Reason::http(r.status)),
                false,
            ));
        }
        if r.status == 204 || r.size == Some(0) {
            return if pos == 0 {
                Ok(None)
            } else {
                Err(Failure::interrupted(invalid()))
            };
        }
        if r.size.is_some_and(|s| s > MAX_SEGMENT as u64) {
            return Err(http::too_large().into());
        }
        if pos == 0 {
            self.range = Range::from_response(&r);
        } else {
            self.range.align(&mut r, pos, true).await?;
        }
        let base = media_url(&r.url)?;
        let mut buf = vec![0; 16384];
        loop {
            let n = r
                .read(&mut buf)
                .await
                .map_err(|_| Failure::interrupted(invalid()))?;
            if n == 0 {
                if self.range.size.is_some_and(|s| s != self.data.len() as u64) {
                    return Err(Failure::interrupted(invalid()));
                }
                return Ok((!self.data.is_empty()).then_some(base));
            }
            if self.data.len() + n > MAX_SEGMENT {
                return Err(http::too_large().into());
            }
            self.data.extend_from_slice(&buf[..n]);
        }
    }

    async fn attempt(
        &mut self,
        resource: &Resource,
        url: &Url,
        fresh: bool,
        first: bool,
    ) -> Result<Option<Url>, Failure> {
        timeout(
            Duration::from_secs(3),
            self.read(resource, url, fresh, first),
        )
        .await
        .map_err(|_| Failure::interrupted(api::connection(crate::timed_out())))?
    }
}

async fn segment(
    resource: &Resource,
    url: &Url,
    first: bool,
) -> Result<Option<(Url, Vec<u8>)>, TrackError> {
    let mut download = Download::default();
    let result = match download.attempt(resource, url, false, first).await {
        Ok(value) => value,
        Err(e) => {
            let mut retry = Retry::new(&resource.session.client, e)?;
            loop {
                if let Some(value) = retry
                    .run(download.attempt(resource, url, true, first))
                    .await?
                {
                    break value;
                }
            }
        }
    };
    Ok(result.map(|base| (base, download.data)))
}

struct Segments {
    resource: Resource,
    current: Cursor<Vec<u8>>,
    seq: Option<u64>,
    rn: u64,
    live: bool,
    duration: Arc<AtomicU64>,
    segment_ms: u64,
}
impl Segments {
    async fn next(&mut self) -> Result<bool, TrackError> {
        let mut url = self.resource.url();
        set(
            &mut url,
            &[("rn", self.rn.to_string()), ("rbuf", "0".into())],
        );
        if let Some(sq) = self.seq {
            set(&mut url, &[("sq", sq.to_string())]);
        }
        let mut start = None;
        loop {
            match segment(&self.resource, &url, false).await? {
                Some((mut next, bytes)) => {
                    let pairs = next
                        .query_pairs()
                        .filter(|(k, _)| !matches!(k.as_ref(), "pot" | "rn" | "sq" | "rbuf"))
                        .map(|(k, v)| (k.into_owned(), v.into_owned()))
                        .collect::<Vec<_>>();
                    next.set_query(None);
                    next.query_pairs_mut().extend_pairs(pairs);
                    let info = event(&bytes)?;
                    self.resource.format.url = next;
                    if self.live {
                        if let Some((seq, _)) = info {
                            self.seq = Some(seq.saturating_add(1))
                        }
                    } else {
                        self.seq = self.seq.map(|n| n.saturating_add(1));
                    }
                    self.rn = self.rn.saturating_add(1);
                    self.duration
                        .try_update(Ordering::Relaxed, Ordering::Relaxed, |d| {
                            Some(d.saturating_add(self.segment_ms))
                        })
                        .ok();
                    self.current = Cursor::new(bytes);
                    return Ok(true);
                }
                None => {
                    if let Some(t) = start {
                        if Instant::now() - t >= Duration::from_millis(400) {
                            return Ok(false);
                        }
                        sleep(Duration::from_millis(50)).await
                    } else {
                        start = Some(Instant::now())
                    }
                }
            }
        }
    }
}
impl ByteSource for Segments {
    async fn read(&mut self, out: &mut [u8]) -> Result<usize, TrackError> {
        if self.current.position() >= self.current.get_ref().len() as u64
            && !Box::pin(self.next()).await?
        {
            return Ok(0);
        }
        self.current.read(out).map_err(|_| invalid())
    }
}
struct Live {
    on: Playback,
    resource: Resource,
    live: bool,
    duration: Arc<AtomicU64>,
    reader: Box<dyn Reader>,
}
impl Live {
    fn start(
        on: &Playback,
        resource: &Resource,
        live: bool,
        seek: Option<u64>,
    ) -> Result<(Self, u64), TrackError> {
        let url = if live {
            let mut url = resource.url();
            if !url.query_pairs().any(|(k, _)| k == "rn") {
                url.query_pairs_mut().append_pair("rn", "0");
            }
            url
        } else {
            resource.range(0).0
        };
        let info = on.wait(async {
            let (_, b) = segment(resource, &url, true).await?.ok_or_else(invalid)?;
            event(&b)
        })?;
        let (last, ms) = info.unwrap_or_default();
        let seq = seek
            .map(|pos| (pos / 1000).clamp(last.saturating_sub(43200), last))
            .or_else(|| (!live).then_some(1));
        let duration = Arc::new(AtomicU64::new(last.saturating_mul(ms)));
        let segments = Segments {
            resource: resource.clone(),
            current: Cursor::default(),
            seq,
            rn: 0,
            live,
            duration: duration.clone(),
            segment_ms: ms,
        };
        let input = HttpInput::from_source(
            on,
            segments,
            resource.session.options.frame_buffer_duration_ms,
        );
        let reader = media::open("mp4", input)?;
        Ok((
            Self {
                on: on.clone(),
                resource: resource.clone(),
                live,
                duration,
                reader,
            },
            seq.unwrap_or(last).saturating_mul(ms),
        ))
    }
}
impl Reader for Live {
    fn format(&self) -> Format {
        self.reader.format()
    }
    fn duration(&self) -> Option<u64> {
        Some(self.duration.load(Ordering::Relaxed))
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        self.reader.next_block()
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        let (next, position) = Self::start(&self.on, &self.resource, self.live, Some(ms))?;
        *self = next;
        Ok(position)
    }
}
pub(super) fn open(
    on: &Playback,
    resource: Resource,
    live: bool,
) -> Result<Box<dyn Reader>, TrackError> {
    if resource.format.mime.ends_with("/webm") {
        return Err(fail("YouTube WebM streams are currently not supported."));
    }
    Ok(Box::new(Live::start(on, &resource, live, None)?.0))
}

#[cfg(fuzzing)]
pub(super) fn fuzz(data: &[u8]) {
    let _ = event(data);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emsg() {
        let mut data =
            b"\0\0\0\0emsgSequence-Number: 34\r\nTarget-Duration-Us: 5100000\r\n".to_vec();
        assert_eq!(event(&data), Ok(Some((34, 5000))));
        for i in 0..data.len() {
            let _ = event(&data[..i]);
        }
        data[3] = 3;
        assert!(event(&data).is_err());
    }
}
