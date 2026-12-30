//! A failure ends at the first useful byte, not at the opening of a socket.
use super::{Client, Response};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout_at};
use track::{Reason, TrackError};

const LIMIT: Duration = Duration::from_secs(20);

pub(crate) struct Failure {
    pub error: TrackError,
    delay: Option<Duration>,
    refresh: bool,
    status: Option<u16>,
}

impl From<TrackError> for Failure {
    fn from(error: TrackError) -> Self {
        let delay = (error.reason == Some(Reason::Network)).then_some(Duration::ZERO);
        Self {
            error,
            delay,
            refresh: false,
            status: None,
        }
    }
}

impl Failure {
    pub fn interrupted(error: TrackError) -> Self {
        Self {
            error,
            delay: Some(Duration::ZERO),
            refresh: false,
            status: None,
        }
    }

    pub fn status(r: &Response, error: TrackError, soundcloud: bool) -> Self {
        let refresh = soundcloud && matches!(r.status, 403 | 404 | 410);
        let delay = (refresh || matches!(r.status, 429 | 500..=599)).then(|| {
            r.headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    if let Ok(seconds) = v.parse() {
                        return Some(Duration::from_secs(seconds));
                    }
                    let date = time::OffsetDateTime::parse(
                        v,
                        &time::format_description::well_known::Rfc2822,
                    )
                    .ok()?;
                    Some(
                        (date - time::OffsetDateTime::now_utc())
                            .try_into()
                            .unwrap_or_default(),
                    )
                })
                .unwrap_or_default()
        });
        Self {
            error,
            delay,
            refresh,
            status: Some(r.status),
        }
    }
}

impl Client {
    pub(crate) fn report(&self, cause: &str, attempts: usize, success: bool) {
        let config = &self.0.config;
        let source = if config.source.is_empty() {
            "http"
        } else {
            config.source
        };
        let outcome = if success { "success" } else { "failed" };
        if source == "youtube" && cause == "denied" {
            tracing::debug!(target: "lavalink.sources", "{source} retry after media HTTP 403 rejection: {outcome}");
        } else {
            tracing::warn!(target: "lavalink.sources", "{source} retry ({cause}): {outcome}, {attempts} attempt(s)");
        }
        if let Some(record) = &config.recovery {
            record(source, outcome);
        }
    }
}

pub(crate) struct Retry {
    client: Client,
    cause: &'static str,
    event: crate::Interruption,
    count: usize,
    refreshed: bool,
    failure: Failure,
}

impl Retry {
    pub async fn open<T, F: Future<Output = Result<T, Failure>>>(
        client: &Client,
        request: impl Fn(bool) -> F,
    ) -> Result<T, TrackError> {
        // The stack pages touched at opening stay resident on the track thread.
        let failure = match Box::pin(request(false)).await {
            Ok(value) => return Ok(value),
            Err(e) => e,
        };
        let mut retry = Self::new(client, failure)?;
        loop {
            if let Some(value) = retry.run(request(true)).await? {
                return Ok(value);
            }
        }
    }

    pub fn new(client: &Client, failure: Failure) -> Result<Self, TrackError> {
        if failure.delay.is_none() {
            return Err(failure.error);
        }
        let cause = if failure.status.is_some() {
            "http"
        } else {
            match failure.error.causes.last().map(String::as_str) {
                Some(s) if s.contains("Timeout") => "timeout",
                Some(s) if s.contains("EOF") => "eof",
                _ => "reset",
            }
        };
        Ok(Self {
            client: client.clone(),
            cause: failure.error.reason.unwrap_or(Reason::Network).name(),
            event: crate::Interruption::new(cause, failure.status),
            count: 0,
            refreshed: false,
            failure,
        })
    }

    pub fn refresh(&self) -> bool {
        self.failure.refresh
    }

    fn abandon(&self) -> TrackError {
        self.client.report(self.cause, self.count, false);
        self.failure.error.clone()
    }

    // The reopening future must not enlarge every healthy read.
    #[cold]
    pub fn run<T>(
        &mut self,
        attempt: impl Future<Output = Result<T, Failure>>,
    ) -> impl Future<Output = Result<Option<T>, TrackError>> {
        self.attempt(Box::pin(attempt))
    }

    async fn attempt<T>(
        &mut self,
        attempt: impl Future<Output = Result<T, Failure>>,
    ) -> Result<Option<T>, TrackError> {
        let Some(delay) = self.failure.delay else {
            return Err(self.abandon());
        };
        if self.count >= 5 || (self.refreshed && self.failure.refresh) {
            return Err(self.abandon());
        }
        let until = self.event.started + LIMIT;
        let wait = delay.max(Duration::from_millis(100 << self.count));
        if wait >= until.saturating_duration_since(Instant::now()) {
            return Err(self.abandon());
        }
        sleep(wait).await;
        if Instant::now() >= until {
            return Err(self.abandon());
        }
        self.count += 1;
        self.refreshed |= self.failure.refresh;
        match timeout_at(until, attempt).await {
            Ok(Ok(value)) => {
                self.event.recovered = true;
                self.client.report(self.cause, self.count, true);
                Ok(Some(value))
            }
            Ok(Err(next)) => {
                self.event.status = next.status.or(self.event.status);
                self.failure = next;
                Ok(None)
            }
            Err(_) => Err(self.abandon()),
        }
    }
}
