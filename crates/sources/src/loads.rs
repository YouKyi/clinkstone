//! A single load per reference between two non-shareable sources (local and HTTP).
use super::*;
use futures_util::{FutureExt, future::WeakShared};
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::Duration,
};

const MAX_ACTIVE: usize = 64;
const CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_CACHED: usize = 128;
const MAX_ENTRY_BYTES: usize = 128 << 10;

/// Pending calls share the same sources, even if the first client leaves.
#[derive(Default)]
pub struct SourceList(Vec<Arc<dyn Source>>);

impl SourceList {
    pub(super) fn insert(&mut self, index: usize, source: Box<dyn Source>) {
        self.0.insert(index.min(self.0.len()), source.into());
    }
    pub fn push(&mut self, source: Box<dyn Source>) {
        self.0.push(source.into());
    }
    pub fn iter(&self) -> impl Iterator<Item = &dyn Source> {
        self.0.iter().map(Arc::as_ref)
    }
}

type Outcome = Result<Option<Item>, TrackError>;
type Key = (bool, Reference);
type Pending = WeakShared<BoxFuture<'static, Outcome>>;
type Observer = Arc<dyn Fn(&str, &str, Option<track::Reason>) + Send + Sync>;

pub(super) async fn attempt<'a, S: Source + ?Sized + 'a>(
    active: &Semaphore,
    sources: impl Iterator<Item = &'a S>,
    r: &Reference,
    observer: Option<&Observer>,
    deadline: Instant,
    mut page: Option<&mut Page>,
) -> Outcome {
    // The same timeout covers the queue and the redirects. Only its expiry
    // attributes a failure to the site in progress, never the departure of the last client.
    let mut current = None;
    let result = timeout_at(deadline, async {
        let _slot = active.acquire().await.map_err(|_| load_timeout())?;
        for source in sources {
            if !source.accepts(r) {
                continue;
            }
            current = Some(source);
            let result = match page.as_deref_mut() {
                Some(page) => source.load_page(r, page).await,
                None => source.load(r).await,
            };
            if let Some(item) = result? {
                return Ok(Some(item));
            }
        }
        Ok(None)
    })
    .await
    .unwrap_or_else(|_| Err(load_timeout()));
    let result = result.map_err(|mut error| {
        error.source = current.map(|s| s.name().to_owned());
        error
    });
    if let (Some(record), Some(source)) = (observer, current) {
        let reason = match &result {
            Ok(None | Some(Item::Reference(_))) => return result,
            Ok(Some(Item::Result(LoadResult::Empty))) => Some(track::Reason::Missing),
            Err(e) | Ok(Some(Item::EncodingError(e))) => {
                Some(e.reason.unwrap_or(track::Reason::Unavailable))
            }
            _ => None,
        };
        let prefix = r.identifier.split(':').next().unwrap_or_default();
        let stage = if prefix.ends_with("search") || prefix.starts_with("scsearch[") {
            "search"
        } else {
            "load"
        };
        record(source.name(), stage, reason);
    }
    result
}
#[derive(Default)]
struct State {
    pending: HashMap<Key, Pending>,
    added: usize,
    ready: VecDeque<(Key, Instant, Arc<LoadResult>)>,
}

pub(super) struct Loads {
    pub(super) observer: Option<Observer>,
    pub(super) active: Arc<Semaphore>,
    cache: Option<Arc<Mutex<State>>>,
}

impl Loads {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            observer: None,
            active: Arc::new(Semaphore::new(MAX_ACTIVE)),
            cache: enabled.then(Default::default),
        }
    }

    pub(super) async fn single(
        &self,
        r: &Reference,
        source: &dyn Source,
        deadline: Instant,
    ) -> Outcome {
        attempt(
            &self.active,
            std::iter::once(source),
            r,
            self.observer.as_ref(),
            deadline,
            None,
        )
        .await
    }

    pub(super) async fn group(
        &self,
        r: &Reference,
        first: &SourceList,
        rest: Option<&SourceList>,
        after_local: bool,
        deadline: Instant,
    ) -> Outcome {
        let sources = first.0.iter().chain(rest.into_iter().flat_map(|s| &s.0));
        if first.0.is_empty() && rest.is_none_or(|s| s.0.is_empty()) {
            return Ok(None);
        }
        let Some(cache) = &self.cache else {
            return attempt(
                &self.active,
                sources.map(Arc::as_ref),
                r,
                self.observer.as_ref(),
                deadline,
                None,
            )
            .await;
        };
        let key = (after_local, r.clone());
        let (waiting, joined) = {
            let mut state = cache.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            while state
                .ready
                .front()
                .is_some_and(|(_, until, _)| *until <= now)
            {
                state.ready.pop_front();
            }
            if let Some((_, _, value)) = state.ready.iter().find(|(k, _, _)| k == &key) {
                let value = value.clone();
                drop(state);
                return Ok(Some(Item::Result((*value).clone())));
            }
            if let Some(job) = state.pending.get(&key).and_then(Pending::upgrade) {
                (job, true)
            } else {
                // A weak reference holds neither the request nor its slot after the last departure.
                state.added += 1;
                if state.added == MAX_ACTIVE {
                    state.added = 0;
                    state.pending.retain(|_, job| job.upgrade().is_some());
                }
                let active = self.active.clone();
                let cache = cache.clone();
                let id = key.clone();
                let list = sources.cloned().collect::<Vec<_>>();
                let observer = self.observer.clone();
                let job = async move {
                    // The arrival of another client does not extend a request already in flight.
                    let outcome = attempt(
                        &active,
                        list.iter().map(Arc::as_ref),
                        &id.1,
                        observer.as_ref(),
                        deadline,
                        None,
                    )
                    .await;
                    let ready = match &outcome {
                        Ok(Some(Item::Result(v))) if fits(&id.1, v) => Some(Arc::new(v.clone())),
                        _ => None,
                    };
                    let mut state = cache.lock().unwrap_or_else(|e| e.into_inner());
                    state.pending.remove(&id);
                    if let Some(value) = ready {
                        if state.ready.len() == MAX_CACHED {
                            state.ready.pop_front();
                        }
                        state
                            .ready
                            .push_back((id, Instant::now() + CACHE_TTL, value));
                    }
                    outcome
                }
                .boxed()
                .shared();
                if let Some(weak) = job.downgrade() {
                    state.pending.insert(key, weak);
                }
                (job, false)
            }
        };
        if joined {
            // A redirect can leave this client less time than the first one.
            timeout_at(deadline, waiting)
                .await
                .unwrap_or_else(|_| Err(load_timeout()))
        } else {
            waiting.await
        }
    }
}

fn fits(r: &Reference, result: &LoadResult) -> bool {
    let (metadata, tracks) = match result {
        LoadResult::Empty => return false,
        LoadResult::Track(t) => (0, std::slice::from_ref(t)),
        LoadResult::Search(tracks) => (0, tracks.as_slice()),
        LoadResult::Playlist {
            name,
            tracks,
            plugin_info,
            ..
        } => (
            name.len() + plugin_info.to_string().len(),
            tracks.as_slice(),
        ),
    };
    let mut size = size_of::<Key>()
        + size_of::<LoadResult>()
        + r.identifier.len()
        + r.title.as_ref().map_or(0, String::len)
        + metadata;
    // The shared cache would outlive the session that requested the Audius data.
    !tracks.is_empty()
        && tracks[0].source_name != "audius"
        && tracks.iter().all(|t| {
            size += track_size(t);
            size <= MAX_ENTRY_BYTES
        })
}

pub(super) fn track_size(t: &Track) -> usize {
    let i = &t.info;
    size_of::<Track>()
        + t.source_data.len()
        + t.source_name.len()
        + i.identifier.len()
        + i.title.len()
        + i.author.len()
        + [&i.uri, &i.artwork_url, &i.isrc]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>()
}
