use super::*;
use rustix::process::{Pid, Signal, kill_process_group};
use std::process::Stdio;
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::Semaphore,
    time::{Duration, timeout},
};

static PROCESSES: Semaphore = Semaphore::const_new(4);

struct Group(Pid);
impl Drop for Group {
    fn drop(&mut self) {
        // kill_on_drop does not cover descendants that keep the output open.
        let _ = kill_process_group(self.0, Signal::KILL);
    }
}
fn youtube_url(s: &str) -> bool {
    !s.contains(char::is_whitespace)
        && !s.contains('\\')
        && pattern!(r"^https?://(?:(?:(?:www|m|music)\.)?youtube\.com|(?:www\.)?youtu\.be)/")
            .is_match(s)
}
fn video(v: &Value, standalone: bool) -> Option<Track> {
    let uri = text(&v[if standalone { "webpage_url" } else { "url" }]).filter(|s| youtube_url(s));
    Details::default().track(
        "youtube",
        TrackInfo {
            identifier: text(&v["id"])?,
            title: text(&v["title"])?,
            author: text(&v["uploader"])?,
            length: seconds(&v["duration"]),
            is_stream: boolean(&v["is_live"], false),
            uri,
            artwork_url: text(&v["thumbnail"]),
            isrc: None,
        },
    )
}
fn parse(v: &Value) -> Option<Item> {
    match v["_type"].as_str()? {
        "video" => one(video(v, true)),
        "playlist" => {
            if v["entries"][0].is_null() {
                return empty();
            }
            let rows = tracks(
                values(&v["entries"])
                    .filter(|t| string(&t["ie_key"]).eq_ignore_ascii_case("youtube"))
                    .map(|t| video(t, false)),
            );
            if v["extractor"] == "youtube:search" {
                item(LoadResult::Search(rows))
            } else {
                playlist(
                    "playlist",
                    string(&v["title"]),
                    rows,
                    text(&v["webpage_url"]),
                    text(&v["thumbnails"][0]["url"]),
                    None,
                    None,
                )
            }
        }
        _ => None,
    }
}
impl Api {
    async fn run(&self, id: &str, play: bool) -> Result<Value> {
        let failed = || fault("java.io.IOException: Failed to run yt-dlp");
        let (key, defaults) = if play {
            (
                "customplaybackargs",
                ["-q", "--no-warnings", "-f", "bestaudio", "-J"],
            )
        } else {
            (
                "customloadargs",
                [
                    "-q",
                    "--no-warnings",
                    "--flat-playlist",
                    "--skip-download",
                    "-J",
                ],
            )
        };
        let args = config::strings(&self.config[key]).map_err(|_| failed())?;
        let mut cmd = Command::new(self.option("path", ""));
        if args.is_empty() {
            cmd.args(defaults);
        } else {
            cmd.args(args);
        }
        if !play && id.contains("list=") {
            let limit = if id.contains("list=RD") {
                self.limit("mixplaylistloadlimit", 25)
            } else {
                self.limit("playlistloadlimit", 1000)
            };
            cmd.args(["--playlist-items", &format!("1:{limit}")]);
        }
        cmd.arg("--")
            .arg(id)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        timeout(Duration::from_secs(20), async {
            let _slot = PROCESSES.acquire().await.map_err(|_| failed())?;
            let mut child = cmd.spawn().map_err(|_| failed())?;
            let _group = Group(
                child
                    .id()
                    .and_then(|id| Pid::from_raw(id as i32))
                    .ok_or_else(failed)?,
            );
            let mut out = Vec::new();
            child
                .stdout
                .take()
                .ok_or_else(failed)?
                .take((sites::MAX_PAGE + 1) as u64)
                .read_to_end(&mut out)
                .await
                .map_err(|_| failed())?;
            if out.len() > sites::MAX_PAGE {
                return Err(failed());
            }
            if !child.wait().await.map_err(|_| failed())?.success() {
                return Err(fault(
                    "java.lang.RuntimeException: Failed to retrieve item, error: <redacted>",
                ));
            }
            serde_json::from_slice(&out).map_err(|_| {
                fault("java.io.IOException: Failed to parse yt-dlp output as JSON: <redacted>")
            })
        })
        .await
        .map_err(|_| crate::timed_out())?
    }
    pub(super) async fn ytdlp(&self, s: &str) -> Outcome {
        let id = if let Some(q) = s.strip_prefix("ytsearch:") {
            format!("ytsearch{}:{q}", self.limit("searchlimit", 10))
        } else if youtube_url(s) {
            s.into()
        } else {
            return Ok(None);
        };
        Ok(parse(&self.run(&id, false).await?))
    }
    pub(super) async fn youtube_stream(
        &self,
        info: &TrackInfo,
    ) -> Result<(String, &'static str, Option<u64>)> {
        let fail = || crate::playing("java.lang.IllegalArgumentException: Invalid track");
        let id = info
            .uri
            .as_deref()
            .filter(|s| s.len() <= http::MAX_IDENTIFIER && youtube_url(s))
            .ok_or_else(fail)?;
        let v = self.run(id, true).await?;
        let webm = v["ext"] == "webm";
        if webm && info.is_stream {
            return Err(TrackError::new(
                Severity::Common,
                "YouTube WebM streams are currently not supported.",
            ));
        }
        Ok((
            text(&v["url"]).ok_or_else(fail)?,
            if webm { "matroska/webm" } else { "mp4" },
            v["filesize"].as_u64().filter(|n| *n > 0),
        ))
    }
}

// YoutubePersistentHttpStream uses an inclusive range in the URL, including at the first byte.
const RANGE: u64 = 11_862_014;
struct Ranges {
    client: Client,
    url: Url,
    position: u64,
    end: u64,
    size: Option<u64>,
    response: Option<http::Response>,
}

impl Ranges {
    async fn connect(&mut self) -> Result<()> {
        let last = self
            .position
            .saturating_add(RANGE)
            .min(self.size.unwrap_or(u64::MAX));
        let mut url = self.url.clone();
        url.query_pairs_mut()
            .append_pair("range", &format!("{}-{last}", self.position));
        let response = self.client.request(Request::get(url.as_str())).await?;
        if !response.success() {
            return Err(crate::playing(format!(
                "java.lang.RuntimeException: Not success status code: {}",
                response.status
            )));
        }
        self.end = last.saturating_add(1);
        if self.size.is_none()
            && let Some(n) = response.size.filter(|n| *n <= RANGE)
        {
            self.size = self.position.checked_add(n);
        }
        self.response = Some(response);
        Ok(())
    }
}

impl crate::ByteSource for Ranges {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.size.is_some_and(|size| self.position >= size) {
            return Ok(0);
        }
        if self.response.is_none() {
            self.connect().await?;
        }
        let left = self
            .end
            .min(self.size.unwrap_or(u64::MAX))
            .saturating_sub(self.position);
        let len = buf.len().min(left as usize);
        let r = self.response.as_mut().ok_or_else(crate::stopped)?;
        let n = r
            .read(&mut buf[..len])
            .await
            .map_err(|_| crate::playing("java.io.IOException"))?;
        if n == 0 && self.size.is_some_and(|size| self.position < size) {
            return Err(crate::playing("java.io.EOFException"));
        }
        self.position += n as u64;
        if self.position >= self.end {
            self.response = None;
        }
        Ok(n)
    }
}
pub(super) fn input(
    on: &Playback,
    client: Client,
    url: &str,
    size: Option<u64>,
    buffer: u64,
    length: i64,
) -> Result<HttpInput> {
    let url = Url::parse(url)
        .map_err(|_| crate::playing("java.lang.IllegalArgumentException: Invalid track"))?;
    let mut first = Ranges {
        client: client.clone(),
        url: url.clone(),
        size,
        position: 0,
        end: 0,
        response: None,
    };
    on.wait(first.connect())?;
    let size = first.size;
    Ok(HttpInput::with_seek(
        on,
        first,
        move |position| Ranges {
            client: client.clone(),
            url: url.clone(),
            position,
            size,
            end: 0,
            response: None,
        },
        size,
        buffer,
        length,
    ))
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate(
        r#"{"_type":"playlist","entries":[{"ie_key":"Youtube","id":"1","title":"A","uploader":"b"}]}"#,
        |s| {
            if let Ok(v) = sites::json(s.as_bytes()) {
                parse(&v);
            }
        },
    );
    for s in [
        "https://youtube.com@localhost/",
        "file:///tmp/x",
        "--help",
        "https://example.com/",
        "https://youtu.be/\\x",
    ] {
        assert!(!youtube_url(s));
    }
}
