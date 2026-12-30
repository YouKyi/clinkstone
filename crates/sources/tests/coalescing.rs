use futures_util::{future::BoxFuture, poll};
use sources::{
    Config, Item, LoadResult, Playback, Reference, Source, Sources, Track, http, tls_roots,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    sync::Semaphore,
    time::{Duration, advance},
};
use track::{Severity, TrackError, TrackInfo};

struct Probe {
    calls: Arc<AtomicUsize>,
    release: Arc<Semaphore>,
}
impl Source for Probe {
    fn name(&self) -> &str {
        "probe"
    }
    fn open(&self, _: &Track, _: &Playback) -> Result<Box<dyn media::Reader>, TrackError> {
        unreachable!()
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let id = r.identifier.as_str();
            match id {
                "empty" => return Ok(Some(Item::Result(LoadResult::Empty))),
                "error" => return Err(TrackError::new(Severity::Common, "failed")),
                "unknown" => return Ok(None),
                "cached" | "large" | "audius" => (),
                _ => self.release.acquire().await.expect("wake-up").forget(),
            }
            Ok(Some(Item::Result(LoadResult::Track(Track {
                source_name: if id == "audius" { id } else { self.name() }.into(),
                position: 0,
                source_data: if id == "large" {
                    vec![1; 1 << 20]
                } else {
                    Vec::new()
                },
                info: TrackInfo {
                    identifier: id.into(),
                    title: String::new(),
                    author: String::new(),
                    uri: None,
                    length: 0,
                    is_stream: false,
                    artwork_url: None,
                    isrc: None,
                },
            }))))
        })
    }
}
fn setup(enabled: bool) -> (Sources, Arc<AtomicUsize>, Arc<Semaphore>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Semaphore::new(0));
    let mut m = Sources::new(
        http::Client::new(tls_roots().expect("TLS"), Default::default()),
        Config {
            http: false,
            coalesce: enabled,
            ..Default::default()
        },
    )
    .expect("sources");
    m.plugins.push(Box::new(Probe {
        calls: calls.clone(),
        release: release.clone(),
    }));
    (m, calls, release)
}

#[tokio::test(start_paused = true)]
async fn capacity_cancellation_and_deadline() {
    for enabled in [true, false] {
        let (m, calls, release) = setup(enabled);
        m.load("cached").await.expect("cache");
        let ids = (0..65).map(|i| i.to_string()).collect::<Vec<_>>();
        let mut jobs = ids
            .iter()
            .map(|id| Box::pin(m.load(id)))
            .collect::<Vec<_>>();
        for job in &mut jobs {
            assert!(poll!(job).is_pending());
        }
        assert_eq!(calls.load(Ordering::Relaxed), 65);
        if enabled {
            assert!(poll!(Box::pin(m.load("cached"))).is_ready());
            let mut same = Box::pin(m.load("0"));
            assert!(poll!(&mut same).is_pending());
            drop(jobs.remove(0));
            assert!(poll!(jobs.last_mut().expect("65e")).is_pending());
            release.add_permits(1);
            same.await.expect("other client");
            assert_eq!(calls.load(Ordering::Relaxed), 65);
        } else {
            drop(jobs.remove(0));
        }
        let mut queued = jobs.pop().expect("65e");
        assert!(poll!(&mut queued).is_pending());
        assert_eq!(calls.load(Ordering::Relaxed), 66);
        let mut late = Box::pin(m.load("late"));
        assert!(poll!(&mut late).is_pending());
        advance(Duration::from_secs(31)).await;
        assert!(
            late.await
                .expect_err("timeout")
                .causes
                .last()
                .expect("cause")
                .contains("timed out")
        );
        assert_eq!(calls.load(Ordering::Relaxed), 66);
        drop(jobs);
        drop(queued);
        release.add_permits(1);
        m.load("new").await.expect("seat released");
    }
}
#[tokio::test(start_paused = true)]
async fn never_keep_errors_empty_or_oversize_results() {
    for enabled in [true, false] {
        let (m, calls, _) = setup(enabled);
        for id in ["empty", "error", "unknown", "large", "cached"] {
            for _ in 0..2 {
                let result = m.load(id).await;
                assert_eq!(result.is_err(), id == "error");
            }
        }
        assert_eq!(calls.load(Ordering::Relaxed), if enabled { 9 } else { 10 });
        advance(Duration::from_secs(6)).await;
        m.load("cached").await.expect("reload");
        assert_eq!(calls.load(Ordering::Relaxed), if enabled { 10 } else { 11 });
    }
}
#[tokio::test(start_paused = true)]
async fn audius_metadata_is_not_cached() {
    let (m, calls, _) = setup(true);
    for _ in 0..2 {
        m.load("audius").await.unwrap();
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}
#[tokio::test]
async fn queue_limit_counts_waiters() {
    let (m, calls, _) = setup(true);
    let mut jobs = Vec::new();
    for _ in 0..5000 {
        let mut job = Box::pin(m.load("shared"));
        assert!(poll!(&mut job).is_pending());
        jobs.push(job);
    }
    let error = m.load("one-more").await.expect_err("full queue");
    assert!(error.causes[0].ends_with("Cannot queue loading a track, queue is full."));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn oldest_entry_evicted_and_last_client_releases_the_slot() {
    let (m, calls, release) = setup(true);
    release.add_permits(130);
    for id in 0..129 {
        m.load(&id.to_string()).await.expect("track");
    }
    m.load("1").await.expect("still cached");
    assert_eq!(calls.load(Ordering::Relaxed), 129);
    m.load("0").await.expect("first one reloaded");
    assert_eq!(calls.load(Ordering::Relaxed), 130);
    let ids = (0..65).map(|id| format!("wait-{id}")).collect::<Vec<_>>();
    let mut jobs = ids
        .iter()
        .map(|id| Box::pin(m.load(id)))
        .collect::<Vec<_>>();
    for j in &mut jobs {
        assert!(poll!(j).is_pending());
    }
    assert_eq!(calls.load(Ordering::Relaxed), 194);
    drop(jobs.remove(0));
    // The 63 others are already waiting their turn on the fake service's FIFO barrier.
    release.add_permits(64);
    jobs.pop().expect("65e").await.expect("seat released");
    assert_eq!(calls.load(Ordering::Relaxed), 195);
}

#[tokio::test(start_paused = true)]
async fn a_late_client_does_not_extend_a_stalled_lookup() {
    let (m, calls, _) = setup(true);
    let mut leader = Box::pin(m.load("slow"));
    assert!(poll!(&mut leader).is_pending());
    advance(Duration::from_secs(29)).await;
    let mut follower = Box::pin(m.load("slow"));
    assert!(poll!(&mut follower).is_pending());
    drop(leader);
    advance(Duration::from_secs(2)).await;
    assert!(matches!(poll!(follower), std::task::Poll::Ready(Err(_))));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
