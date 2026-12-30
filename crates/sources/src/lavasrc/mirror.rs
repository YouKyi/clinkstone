use super::*;
use std::collections::VecDeque;
use tokio::time::{Duration, Instant};

struct Choice {
    key: String,
    until: Instant,
    track: Arc<Mutex<Option<Track>>>,
}

pub(crate) struct Providers {
    sources: Weak<Sources>,
    patterns: Vec<String>,
    choices: Mutex<VecDeque<Choice>>,
    loads: crate::loads::Loads,
}

pub(crate) fn missing() -> TrackError {
    TrackError::new(Severity::Common, "No mirror found for track").because(track::Reason::Missing)
}

fn close_duration(a: i64, b: i64) -> bool {
    [a, b].iter().any(|&n| n <= 0 || n == track::UNKNOWN_LENGTH)
        || a.abs_diff(b) <= 15_000.max(a as u64 / 20)
}

fn expand(pattern: &str, info: &TrackInfo) -> Option<String> {
    if pattern.starts_with("spsearch:") || pattern.starts_with("amsearch:") {
        return None;
    }
    let mut id = pattern.to_owned();
    if id.contains("%ISRC%") {
        let code = info
            .isrc
            .as_ref()
            .filter(|s| !s.is_empty())?
            .replace('-', "");
        if id.matches("%ISRC%").count().saturating_mul(code.len()) > http::MAX_IDENTIFIER {
            return None;
        }
        id = id.replace("%ISRC%", &code);
    }
    let mut query = info.title.clone();
    if info.author != "unknown" {
        query.push(' ');
        query.push_str(&info.author);
    }
    if id.matches("%QUERY%").count().saturating_mul(query.len()) > http::MAX_IDENTIFIER {
        return None;
    }
    let id = id.replace("%QUERY%", &query);
    (id.len() <= http::MAX_IDENTIFIER).then_some(id)
}

impl Providers {
    pub fn new(sources: Weak<Sources>, patterns: Vec<String>) -> Self {
        Self {
            sources,
            patterns,
            choices: Mutex::default(),
            loads: crate::loads::Loads::new(false),
        }
    }
    async fn resolve(&self, sources: &Sources, original: &Track) -> Result<Track> {
        let i = &original.info;
        let native = !LavaSrc::known_source(&original.source_name);
        let key = json!([
            original.source_name,
            i.identifier,
            i.isrc,
            i.title,
            i.author,
            native.then_some(i.length)
        ])
        .to_string();
        let choice = {
            let mut queue = self.choices.lock().await;
            let now = Instant::now();
            queue.retain(|c| c.until > now);
            if let Some(hit) = queue.iter().find(|c| c.key == key) {
                hit.track.clone()
            } else {
                let track = Arc::new(Mutex::new(None));
                if key.len() <= http::MAX_IDENTIFIER {
                    if queue.len() == 128 {
                        queue.pop_front();
                    }
                    queue.push_back(Choice {
                        key,
                        until: now + Duration::from_secs(300),
                        track: track.clone(),
                    });
                }
                track
            }
        };
        let mut selected = choice.lock().await;
        if let Some(hit) = selected.as_ref() {
            return Ok(hit.clone());
        }
        let defaults = self.patterns.is_empty();
        let patterns = self
            .patterns
            .iter()
            .map(String::as_str)
            .chain(
                ["ytsearch:\"%ISRC%\"", "ytsearch:%QUERY%"]
                    .into_iter()
                    .filter(|_| defaults),
            )
            .chain((defaults && native).then_some("scsearch:%QUERY%"));
        for pattern in patterns {
            let Some(id) = expand(pattern, i) else {
                continue;
            };
            let eligible = |t: &Track| !native || close_duration(i.length, t.info.length);
            // No permit of the REST queue is awaited during an opening.
            let search = sources.resolve(&id, &self.loads, None);
            let t = match crate::soundcloud::MIRROR.scope((), search).await {
                Ok(LoadResult::Track(t)) if eligible(&t) => t,
                Ok(LoadResult::Search(v) | LoadResult::Playlist { tracks: v, .. }) => {
                    let Some(t) = v.into_iter().find(eligible) else {
                        continue;
                    };
                    t
                }
                _ => continue,
            };
            // Also forbid longer cycles (A -> B -> A), including after a redirect.
            if matches!(
                t.source_name.as_str(),
                "spotify" | "applemusic" | "deezer" | "tidal" | "jiosaavn" | "yandexmusic"
            ) {
                continue;
            }
            if crate::loads::track_size(&t) <= 128 << 10 {
                *selected = Some(t.clone());
            }
            return Ok(t);
        }
        if native {
            return Err(missing());
        }
        Err(TrackError::new(
            Severity::Common,
            "No mirror found for track",
        ))
    }
    pub fn open(&self, t: &Track, on: &Playback) -> Result<Box<dyn media::Reader>> {
        let on = on.mirror()?;
        let sources = self.sources.upgrade().ok_or_else(crate::stopped)?;
        let selected = on.wait(self.resolve(&sources, t))?;
        sources.open(&selected, &on)
    }
}

#[cfg(test)]
#[tokio::test]
async fn native_choices() {
    let (m, seen, _) = tests::probe(json!([])).await;
    let p = Providers::new(Arc::downgrade(&m), vec![]);
    let mut t = tests::sample();
    t.source_name = "audiomack".into();
    assert_eq!(p.resolve(&m, &t).await.unwrap().info.identifier, "1");
    // The ISRC only gives a 45 ms title. The text search finds one of 400 s.
    t.info.length = 420_000;
    assert_eq!(p.resolve(&m, &t).await.unwrap().info.identifier, "2");
    t.info.isrc = None;
    for _ in 0..2 {
        assert_eq!(p.resolve(&m, &t).await.unwrap().info.identifier, "2");
    }
    t.info.length = 422_000;
    let e = p.resolve(&m, &t).await.unwrap_err();
    assert_eq!(e.message, "No mirror found for track");
    assert_eq!(e.reason, Some(track::Reason::Missing));
    assert_eq!(
        *seen.lock().await,
        [
            "ytsearch:\"US123\"",
            "ytsearch:\"US123\"",
            "ytsearch:X A",
            "ytsearch:X A",
            "ytsearch:X A",
            "scsearch:X A"
        ]
    );
    for length in [0, track::UNKNOWN_LENGTH, 15_045] {
        t.info.length = length;
        assert_eq!(p.resolve(&m, &t).await.unwrap().info.identifier, "1");
    }
    t.info.length = 15_046;
    assert!(p.resolve(&m, &t).await.is_err());
    t.source_name = "spotify".into();
    assert_eq!(p.resolve(&m, &t).await.unwrap().info.identifier, "1");
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn expire_and_evict() {
    let (m, seen, _) = tests::probe(json!([])).await;
    let mirrors = Providers::new(Arc::downgrade(&m), vec!["find:%QUERY%".into()]);
    let mut t = tests::sample();
    for _ in 0..2 {
        mirrors.resolve(&m, &t).await.expect("track");
    }
    assert_eq!(seen.lock().await.len(), 1);
    tokio::time::advance(Duration::from_secs(301)).await;
    mirrors.resolve(&m, &t).await.expect("renewal");
    assert_eq!(seen.lock().await.len(), 2);
    for id in 2..130 {
        t.info.identifier = id.to_string();
        mirrors.resolve(&m, &t).await.expect("track");
    }
    assert_eq!(mirrors.choices.lock().await.len(), 128);
    mirrors
        .resolve(&m, &tests::sample())
        .await
        .expect("eviction");
    assert_eq!(seen.lock().await.len(), 131);
}
