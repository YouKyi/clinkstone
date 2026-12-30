//! Common transport. Every target, including after a redirect, goes through Client::connect.
use crate::{RoutePlanner, address_allowed};
use async_compression::tokio::bufread::{DeflateDecoder, GzipDecoder, ZlibDecoder};
use base64ct::{Base64, Encoding};
use cookie_store::CookieStore;
use futures_util::TryStreamExt;
use http_body_util::{BodyExt, Full};
use hyper::header::{
    ACCEPT_ENCODING, CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, COOKIE, HOST, HeaderValue,
    LOCATION, PROXY_AUTHORIZATION, SET_COOKIE, USER_AGENT,
};
pub use hyper::{HeaderMap, Method, body::Bytes, header};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt},
    net::lookup_host,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, timeout},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore},
};
use tokio_util::io::StreamReader;
use track::{Severity, TrackError};
use url::{Position, Url};
mod connection;
mod retry;
pub(crate) use retry::{Failure, Retry};
pub mod data;
mod uri;
use connection::{Connection, Key};
#[cfg(fuzzing)]
pub(crate) use uri::fuzz as fuzz_url;
pub(crate) use uri::parse as parse_url;
pub(crate) use uri::{MAX_IDENTIFIER, resolve};

const MAX_DNS: usize = 32;
const MAX_HOSTS: usize = 1024;
const DNS_TTL: Duration = Duration::from_secs(30);

// Only the response is common. The exceptions and the decision remain specific to the client.
type Answers = HashMap<String, (Instant, Vec<IpAddr>)>;
static DNS: LazyLock<Mutex<Answers>> = LazyLock::new(Mutex::default);
fn dns() -> std::sync::MutexGuard<'static, Answers> {
    DNS.lock().unwrap_or_else(|e| e.into_inner())
}
const MAX_BODY: usize = 16 << 20;
const MAX_CONNECTIONS: usize = 3000;
const PER_HOST: usize = 1500;
const MAX_PENDING: usize = 5000;
const MAX_IDLE: usize = 128;
// A pooled connection does not outlive the lifetime of a DNS response.
const IDLE_TTL: Duration = DNS_TTL;
const MAX_COOKIES: usize = 256;
const MAX_REDIRECTS: usize = 50;
pub(crate) const TOTAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub struct Timeouts {
    pub connect: Duration,
    pub connection_request: Duration,
    pub socket: Duration,
}
impl Timeouts {
    pub const fn millis(ms: u64) -> Self {
        let d = Duration::from_millis(ms);
        Self {
            connect: d,
            connection_request: d,
            socket: d,
        }
    }
}
impl Default for Timeouts {
    fn default() -> Self {
        Self::millis(3000)
    }
}

#[derive(Clone)]
pub struct Proxy {
    address: SocketAddr,
    authorization: Option<String>,
    source: bool,
}
impl Proxy {
    /// The proxy is configured by the operator. It must accept numeric targets.
    pub async fn new(host: &str, port: u16, user: &str, password: &str) -> io::Result<Self> {
        let address = timeout(Duration::from_secs(3), lookup_host((host, port)))
            .await??
            .next()
            .ok_or_else(|| io::Error::other("Proxy address not found"))?;
        let authorization = (!user.is_empty()).then(|| {
            format!(
                "Basic {}",
                Base64::encode_string(format!("{user}:{password}").as_bytes())
            )
        });
        Ok(Self {
            address,
            authorization,
            source: false,
        })
    }

    // Keep the historical errors of httpConfig and LavaSrc.
    pub fn for_source(mut self) -> Self {
        self.source = true;
        self
    }
}

#[cfg(test)]
type Observer = Arc<dyn Fn(&Request, Option<u16>) + Send + Sync>;

pub type Recovery = Arc<dyn Fn(&str, &str) + Send + Sync>;

#[derive(Default, Clone)]
pub struct Config {
    pub source: &'static str,
    pub recovery: Option<Recovery>,
    #[cfg(test)]
    pub(crate) observe: Option<Observer>,
    pub allowed_hosts: Vec<String>,
    pub timeouts: Timeouts,
    pub proxy: Option<Proxy>,
    pub planner: Option<Arc<RoutePlanner>>,
}

#[derive(Clone)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Bytes,
    /// Only for POSTs without side effects, in case of closing before the response.
    pub retry_on_no_response: bool,
    pub search: bool,
    pub cookies: bool,
    pub(crate) media: bool,
    pub(crate) buffered_file: bool,
    pub(crate) fresh: bool,
    // Starting index in the DNS response and, for the second attempt, next address.
    pub(crate) mirror: Option<(u8, bool)>,
}
impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            url: url.into(),
            headers: HeaderMap::new(),
            body: Bytes::new(),
            retry_on_no_response: false,
            search: false,
            cookies: true,
            media: false,
            buffered_file: false,
            fresh: false,
            mirror: None,
        }
    }
}

enum Error {
    Proxy,
    Connect,
    Dns,
    ConnectTimeout,
    Timeout,
    Protocol,
    Tls,
    Garbage,
    NoResponse,
    NoRoute,
    Bind(IpAddr),
    Plan(&'static str),
    RateLimit,
    Redirect,
    Size,
}
pub(crate) fn too_large() -> TrackError {
    Error::Size.track()
}
impl Error {
    fn track(self) -> TrackError {
        use track::Reason;
        let reason = match self {
            Self::RateLimit => Reason::Limited,
            Self::Size | Self::Garbage => Reason::Changed,
            _ => Reason::Network,
        };
        let cause = match self {
            Self::Proxy => "java.io.IOException: Source proxy unavailable or request refused",
            Self::Connect | Self::Bind(_) => {
                "org.apache.http.conn.HttpHostConnectException: Connection refused"
            }
            Self::Dns => "java.net.UnknownHostException",
            Self::ConnectTimeout => {
                "org.apache.http.conn.ConnectTimeoutException: Connect timed out"
            }
            Self::Timeout => "java.net.SocketTimeoutException: Read timed out",
            Self::Tls => "javax.net.ssl.SSLHandshakeException: TLS handshake failed",
            Self::NoResponse => {
                "org.apache.http.NoHttpResponseException: The target server failed to respond"
            }
            Self::Protocol => "org.apache.http.client.ClientProtocolException",
            Self::Garbage => {
                return TrackError::new(Severity::Suspicious, "The server is giving us garbage.")
                    .because(reason);
            }
            Self::NoRoute => {
                "java.net.NoRouteToHostException: Local address protocol does not match any remote addresses."
            }
            Self::Plan(s) => {
                return TrackError::new(Severity::Suspicious, "Connecting to the URL failed.")
                    .because(reason)
                    .caused_by(format!("java.lang.RuntimeException: {s}"));
            }
            Self::RateLimit => {
                "com.sedmelluq.lava.extensions.youtuberotator.tools.RateLimitException: Retry aborted, too many retries on ratelimit."
            }
            Self::Redirect => "org.apache.http.client.CircularRedirectException",
            Self::Size => "java.io.IOException: Response too large",
        };
        TrackError::new(Severity::Suspicious, "Connecting to the URL failed.")
            .because(reason)
            .caused_by(cause)
    }
}

#[derive(Default)]
struct Pool {
    idle: VecDeque<(Instant, Connection)>,
    hosts: HashMap<String, Weak<Semaphore>>,
    cookies: HashMap<String, CookieStore>,
}
struct Inner {
    config: Config,
    tls: TlsConnector,
    pool: Mutex<Pool>,
    connections: Arc<Semaphore>,
    pending: Semaphore,
    #[cfg(test)]
    dns: Mutex<HashMap<String, VecDeque<Vec<IpAddr>>>>,
}

#[derive(Clone)]
pub struct Client(Arc<Inner>);

impl Client {
    /// One instance per source, clones shared between tracks.
    pub fn new(roots: Arc<RootCertStore>, config: Config) -> Self {
        // Same TLS provider as the voice, without a second cryptographic stack.
        #[allow(deprecated)]
        let provider = tokio_rustls::rustls::crypto::ring::default_provider();
        let tls = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("ring TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self(Arc::new(Inner {
            config,
            tls: TlsConnector::from(Arc::new(tls)),
            pool: Mutex::default(),
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            pending: Semaphore::new(MAX_PENDING),
            #[cfg(test)]
            dns: Mutex::default(),
        }))
    }
    pub(crate) fn timeouts(&self) -> Timeouts {
        self.0.config.timeouts
    }
    fn pool(&self) -> std::sync::MutexGuard<'_, Pool> {
        self.0.pool.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn request(&self, request: Request) -> Result<Response, TrackError> {
        self.request_with_retry(request, |_, _| false).await
    }
    /// The source itself checks each destination before sending a token to it.
    pub(crate) async fn single(
        &self,
        request: Request,
        time: Option<Timeouts>,
    ) -> Result<Response, TrackError> {
        self.execute(
            request,
            false,
            time.unwrap_or(self.0.config.timeouts),
            TOTAL,
            |_, _| false,
        )
        .await
    }
    /// A source can renew its headers or its URL. The redirects on 429 and those
    /// of the source share the plan's limit and the total timeout.
    pub async fn request_with_retry(
        &self,
        request: Request,
        retry: impl FnMut(&mut Request, &Result<Response, TrackError>) -> bool,
    ) -> Result<Response, TrackError> {
        self.execute(request, true, self.0.config.timeouts, TOTAL, retry)
            .await
    }
    pub(crate) async fn probe(&self, url: &str) -> Result<Response, TrackError> {
        self.without_redirects(Request::get(url)).await
    }
    pub(crate) async fn without_redirects(&self, request: Request) -> Result<Response, TrackError> {
        self.single(request, None).await
    }
    pub async fn direct_request(
        &self,
        request: Request,
        deadline: Duration,
    ) -> Result<Response, TrackError> {
        let time = Timeouts {
            socket: deadline,
            ..self.0.config.timeouts
        };
        self.execute(request, false, time, deadline, |_, _| false)
            .await
    }
    pub(crate) async fn hls(&self, url: &str) -> Result<Response, TrackError> {
        self.hls_request(Request::get(url)).await
    }
    pub(crate) async fn hls_request(&self, request: Request) -> Result<Response, TrackError> {
        self.execute(request, true, Timeouts::millis(5000), TOTAL, |_, _| false)
            .await
    }
    async fn execute(
        &self,
        mut req: Request,
        follow: bool,
        time: Timeouts,
        total: Duration,
        mut replay: impl FnMut(&mut Request, &Result<Response, TrackError>) -> bool,
    ) -> Result<Response, TrackError> {
        let _pending = self
            .0
            .pending
            .try_acquire()
            .map_err(|_| Error::Timeout.track())?;
        timeout(total, async {
            let mut seen = HashSet::new();
            let mut retries = 0;
            for _ in 0..=MAX_REDIRECTS {
                let url = uri::parse(&req.url)?;
                if !seen.insert(url.clone()) {
                    return Err(Error::Redirect.track());
                }
                let result = self
                    .exchange(&url, &req, time, &mut retries)
                    .await
                    .map_err(Error::track);
                if replay(&mut req, &result) {
                    if retries >= self.0.config.planner.as_ref().map_or(10, |p| p.retries) {
                        return Err(Error::RateLimit.track());
                    }
                    retries += 1;
                    seen.clear();
                    continue;
                }
                let response = result?;
                if !follow
                    || (req.method != Method::GET
                        && req.method != Method::HEAD
                        && response.status != 303)
                {
                    return Ok(response);
                }
                let Some(next) = response.redirect()? else {
                    return Ok(response);
                };
                if response.status == 303 && req.method != Method::HEAD {
                    req.method = Method::GET;
                    req.body = Bytes::new();
                    req.headers.remove(header::CONTENT_TYPE);
                }
                if uri::parse(&next)?.origin() != url.origin() {
                    // The API-specific fields may also contain a secret.
                    req.headers
                        .retain(|name, _| *name == header::RANGE || *name == header::ACCEPT);
                }
                req.url = next;
            }
            Err(Error::Redirect.track())
        })
        .await
        .map_err(|_| Error::Timeout.track())?
    }

    async fn acquire(&self, host: &str) -> Result<[OwnedSemaphorePermit; 2], Error> {
        let per_host = {
            let mut pool = self.pool();
            if pool.hosts.len() >= MAX_CONNECTIONS {
                pool.hosts.retain(|_, s| s.strong_count() > 0);
            }
            let entry = pool.hosts.entry(host.to_owned()).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let s = Arc::new(Semaphore::new(PER_HOST));
                *entry = Arc::downgrade(&s);
                s
            })
        };
        let single = per_host.acquire_owned().await.map_err(|_| Error::Timeout)?;
        let all = self
            .0
            .connections
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Timeout)?;
        Ok([all, single])
    }

    async fn exchange(
        &self,
        url: &Url,
        req: &Request,
        time: Timeouts,
        retry: &mut u32,
    ) -> Result<Response, Error> {
        let host = url
            .host_str()
            .ok_or(Error::Connect)?
            .trim_matches(['[', ']']);
        let permits = timeout(time.connection_request, self.acquire(host))
            .await
            .map_err(|_| Error::Timeout)??;
        const ROTATOR: &str = "com.sedmelluq.lava.extensions.youtuberotator.YoutubeIpRotatorFilter";
        let planner = self.0.config.planner.as_ref();
        let mut attempts = 0;
        let mut limit = if planner.is_some() { 3 } else { 4 };
        let safe = matches!(req.method, Method::GET | Method::HEAD);
        let mut stale = None;
        loop {
            let opened = self
                .connect(url, host, time.connect, attempts > 0 || req.fresh, req)
                .await;
            if stale.is_some() && opened.is_err() {
                self.report("idle", attempts, false);
            }
            let failing = match opened {
                Err(Error::Bind(ip)) if planner.is_some() => {
                    tracing::warn!(target: ROTATOR, "Cannot assign requested address {}, marking address as failing and retry!",crate::rotation::address(ip));
                    Some(ip)
                }
                Err(e) => return Err(e),
                Ok((mut conn, local, reused)) => {
                    let request = self.prepare(url, req, &conn.key)?;
                    let result = conn.send(request, time.socket).await;
                    #[cfg(test)]
                    if let Some(observe) = &self.0.config.observe {
                        observe(req, result.as_ref().ok().map(|r| r.status().as_u16()));
                    }
                    let idle_failure =
                        reused && safe && matches!(result, Err(Error::Timeout | Error::NoResponse));
                    if idle_failure {
                        let cause = if matches!(result, Err(Error::Timeout)) {
                            "timeout"
                        } else {
                            "eof"
                        };
                        stale = Some(crate::Interruption::new(cause, None));
                        // A silence or an audio read gives only one fresh attempt.
                        if req.media || matches!(result, Err(Error::Timeout)) {
                            limit = 1;
                        }
                    }
                    let closed = !req.media
                        && matches!(result, Err(Error::NoResponse))
                        && (safe || req.method == Method::POST && req.retry_on_no_response);
                    if req.mirror.is_none() && attempts < limit && (idle_failure || closed) {
                        attempts += 1;
                        continue;
                    }
                    if let Some(mut event) = stale.take() {
                        event.recovered = result.is_ok();
                        self.report("idle", attempts, result.is_ok());
                    }
                    let res = result?;
                    if !conn.key.tls
                        && res.status() == 407
                        && self.0.config.proxy.as_ref().is_some_and(|p| p.source)
                    {
                        return Err(Error::Proxy);
                    }
                    if req.cookies {
                        self.store_cookies(url, res.headers());
                    }
                    if res.status().as_u16() != 429 || planner.is_none() || req.mirror.is_some() {
                        let (parts, body) = res.into_parts();
                        return Response::new(
                            self.clone(),
                            req.url.clone(),
                            parts,
                            body,
                            conn,
                            permits,
                            time.socket,
                        )
                        .await;
                    }
                    if req.search && planner.is_some_and(|p| !p.search_triggers_fail) {
                        None
                    } else {
                        if req.search {
                            tracing::warn!(target: ROTATOR, "YouTube search rate limit reached, marking address as failing and retry");
                        } else {
                            tracing::warn!(target: ROTATOR, "YouTube rate limit reached, marking address {} as failing and retry",local.map(crate::rotation::address).as_deref().unwrap_or("null"));
                        }
                        if local.is_none() {
                            tracing::warn!(target: crate::rotation::ABSTRACT, "Call to markAddressFailing() without chosen IP set");
                        }
                        local
                    }
                }
            };
            let plan = planner.ok_or(Error::Connect)?;
            if let Some(ip) = failing {
                plan.failed(ip).map_err(Error::Plan)?
            }
            if req.mirror.is_some() || *retry >= plan.retries {
                return Err(Error::RateLimit);
            }
            *retry += 1;
            attempts = 0;
            stale = None;
            tokio::task::yield_now().await;
        }
    }

    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, Error> {
        if let Ok(ip) = host.parse() {
            return Ok(vec![ip]);
        }
        if let Some((until, ips)) = dns().get(host)
            && Instant::now() < *until
        {
            return Ok(ips.clone());
        }
        let ips = self.lookup(host).await?;
        if ips.is_empty() {
            return Err(Error::Dns);
        }
        if ips.len() > MAX_DNS {
            return Err(Error::Connect);
        }
        let mut cache = dns();
        if cache.len() >= MAX_HOSTS {
            cache.retain(|_, (until, _)| Instant::now() < *until);
            if cache.len() >= MAX_HOSTS
                && let Some(key) = cache.keys().next().cloned()
            {
                cache.remove(&key);
            }
        }
        cache.insert(host.to_owned(), (Instant::now() + DNS_TTL, ips.clone()));
        Ok(ips)
    }

    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Error> {
        #[cfg(test)]
        if let Some(answers) = self.0.dns.lock().expect("dns").get_mut(host) {
            return answers.pop_front().ok_or(Error::Dns);
        }
        Ok(lookup_host((host, 0))
            .await
            .map_err(|_| Error::Dns)?
            .take(MAX_DNS + 1)
            .map(|a| a.ip())
            .collect())
    }

    fn idle(&self, key: &Key) -> Option<Connection> {
        let mut pool = self.pool();
        while let Some(i) = pool.idle.iter().rposition(|(_, c)| c.key == *key) {
            let (since, connection) = pool.idle.swap_remove_back(i)?;
            if since.elapsed() < IDLE_TTL {
                return Some(connection);
            }
        }
        None
    }

    async fn connect(
        &self,
        url: &Url,
        host: &str,
        deadline: Duration,
        fresh: bool,
        req: &Request,
    ) -> Result<(Connection, Option<IpAddr>, bool), Error> {
        let mut ips = timeout(deadline, self.resolve(host))
            .await
            .map_err(|_| Error::ConnectTimeout)??;
        let cfg = &self.0.config;
        if ips
            .iter()
            .any(|&ip| !address_allowed(host, ip, &cfg.allowed_hosts))
        {
            return Err(Error::Connect);
        }
        if let Some((start, next)) = req.mirror {
            ips.sort_unstable();
            ips.dedup();
            // A host without an IPv6 route must also be able to try two servers.
            let v4 = ips.iter().filter(|ip| ip.is_ipv4()).count();
            let count = if v4 >= 2 { v4 } else { ips.len() };
            if count <= usize::from(next) {
                return Err(Error::Connect);
            }
            let index = (usize::from(start) + usize::from(next)) % count;
            ips.swap(0, index);
            ips.truncate(1);
        }
        let mut local = None;
        if let Some(planner) = &cfg.planner {
            let (chosen, destination) = planner.choose(&ips).map_err(Error::Plan)?;
            local = chosen;
            ips = vec![destination];
        }
        let port = url.port_or_known_default().ok_or(Error::Connect)?;
        let mut error = Error::Connect;
        for ip in ips {
            let key = Key {
                target: SocketAddr::new(ip, port),
                tls: url.scheme() == "https",
                buffered_file: req.buffered_file,
                host: host.to_owned(),
            };
            if !fresh && cfg.planner.is_none() {
                while let Some(mut connection) = self.idle(&key) {
                    // A returned connection is only free after a pass of its own task.
                    let ready = timeout(Duration::from_millis(100), connection.sender.ready());
                    if ready.await.is_ok_and(|r| r.is_ok()) {
                        return Ok((connection, None, true));
                    }
                }
            }
            match Connection::open(self, key, local, deadline).await {
                Ok(conn) => return Ok((conn, local, false)),
                Err(Error::Connect | Error::ConnectTimeout | Error::Timeout)
                    if cfg.proxy.as_ref().is_some_and(|p| p.source) =>
                {
                    error = Error::Proxy
                }
                Err(e @ (Error::ConnectTimeout | Error::Connect)) => error = e,
                Err(e) => return Err(e),
            }
        }
        Err(error)
    }

    fn prepare(
        &self,
        url: &Url,
        req: &Request,
        key: &Key,
    ) -> Result<hyper::Request<Full<Bytes>>, Error> {
        let path = &url[Position::BeforePath..Position::AfterQuery];
        // For HTTPS, Connection::open has already authenticated the CONNECT tunnel.
        // The origin must never receive the proxy credentials.
        let proxy = self.0.config.proxy.as_ref().filter(|_| !key.tls);
        let target = if proxy.is_some() {
            format!("http://{}{path}", key.target)
        } else {
            path.to_owned()
        };
        let mut request = hyper::Request::builder()
            .method(req.method.clone())
            .uri(target)
            .body(Full::new(req.body.clone()))
            .map_err(|_| Error::Protocol)?;
        let h = request.headers_mut();
        h.clone_from(&req.headers);
        for name in [
            CONTENT_LENGTH,
            header::TRANSFER_ENCODING,
            PROXY_AUTHORIZATION,
            header::UPGRADE,
        ] {
            h.remove(name);
        }
        h.insert(
            HOST,
            HeaderValue::from_str(&url[Position::BeforeHost..Position::AfterPort])
                .map_err(|_| Error::Protocol)?,
        );
        let keep_alive = if h.get(CONNECTION).is_some_and(|v| v == "keep-alive") {
            "keep-alive"
        } else {
            "Keep-Alive"
        };
        h.insert(CONNECTION, HeaderValue::from_static(keep_alive));
        let agent = if self.0.config.source == "radio" {
            "discord-audio-server/1.0"
        } else {
            "Apache-HttpClient/4.5.14 (Java/17.0.21.1)"
        };
        h.entry(USER_AGENT)
            .or_insert(HeaderValue::from_static(agent));
        h.entry(ACCEPT_ENCODING)
            .or_insert(HeaderValue::from_static("gzip,deflate"));
        if let Some(auth) = proxy.and_then(|p| p.authorization.as_ref()) {
            h.insert(
                PROXY_AUTHORIZATION,
                HeaderValue::from_str(auth).map_err(|_| Error::Protocol)?,
            );
        }
        if req.cookies
            && !h.contains_key(COOKIE)
            && let Some(jar) = self.pool().cookies.get(&key.host)
        {
            let mut cookies = jar
                .get_request_values(url)
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>();
            cookies.sort();
            let value = cookies.join("; ");
            if !value.is_empty()
                && value.len() <= 8192
                && let Ok(v) = HeaderValue::from_str(&value)
            {
                h.insert(COOKIE, v);
            }
        }
        Ok(request)
    }
    fn store_cookies(&self, url: &Url, headers: &HeaderMap) {
        if !headers.contains_key(SET_COOKIE) {
            return;
        }
        let mut pool = self.pool();
        for v in headers.get_all(SET_COOKIE) {
            if let Ok(s) = v.to_str()
                && s.len() <= 4096
            {
                if pool
                    .cookies
                    .values()
                    .map(|j| j.iter_any().count().max(1))
                    .sum::<usize>()
                    >= MAX_COOKIES
                {
                    pool.cookies.clear()
                }
                let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
                let _ = pool
                    .cookies
                    .entry(host.to_owned())
                    .or_default()
                    .parse(s, url);
            }
        }
    }
}

pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub url: String,
    pub(crate) size: Option<u64>,
    pub(crate) compressed: bool,
    body: Box<dyn AsyncRead + Send + Unpin>,
    pub(crate) idle: Duration,
    client: Client,
    connection: Option<Connection>,
    _permits: [OwnedSemaphorePermit; 2],
}

impl Response {
    // A reopening only rearms the budget if the body is actually readable.
    pub(crate) async fn confirm(&mut self) -> io::Result<()> {
        let mut first = [0];
        if self.read(&mut first).await? == 1 {
            let body = std::mem::replace(&mut self.body, Box::new(tokio::io::empty()));
            self.body = Box::new(io::Cursor::new(first).chain(body));
        } else if self.size.is_some_and(|s| s > 0) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    async fn new(
        client: Client,
        url: String,
        parts: hyper::http::response::Parts,
        body: hyper::body::Incoming,
        conn: Connection,
        permits: [OwnedSemaphorePermit; 2],
        idle: Duration,
    ) -> Result<Self, Error> {
        let mut headers = parts.headers;
        let chunked = headers.contains_key(header::TRANSFER_ENCODING);
        let stream = body.into_data_stream().map_err(move |e| {
            let kind = if chunked {
                io::ErrorKind::InvalidData
            } else if e.is_incomplete_message() || e.is_body_write_aborted() {
                io::ErrorKind::UnexpectedEof
            } else {
                io::ErrorKind::ConnectionReset
            };
            io::Error::from(kind)
        });
        let mut reader = StreamReader::new(stream);
        let coding = headers
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let compressed = matches!(coding.as_str(), "gzip" | "x-gzip" | "deflate");
        let body: Box<dyn AsyncRead + Send + Unpin> = match coding.as_str() {
            "gzip" | "x-gzip" => Box::new(GzipDecoder::new(reader)),
            "deflate" => {
                let buf = timeout(idle, reader.fill_buf())
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(|_| Error::Protocol)?;
                if buf.first().is_some_and(|b| b & 15 == 8) {
                    Box::new(ZlibDecoder::new(reader))
                } else {
                    Box::new(DeflateDecoder::new(reader))
                }
            }
            _ => Box::new(reader),
        };
        if compressed {
            headers.remove(CONTENT_LENGTH);
            headers.remove(CONTENT_ENCODING);
        }
        let size = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok());
        Ok(Self {
            status: parts.status.as_u16(),
            url,
            headers,
            size,
            compressed,
            body,
            idle,
            client,
            connection: Some(conn),
            _permits: permits,
        })
    }
    pub fn success(&self) -> bool {
        matches!(self.status, 200 | 203 | 206)
    }
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .map(|v| v.as_bytes().iter().map(|&b| char::from(b)).collect())
    }
    pub(crate) fn redirect(&self) -> Result<Option<String>, TrackError> {
        if !matches!(self.status, 301 | 302 | 303 | 307) {
            return Ok(None);
        }
        self.header(LOCATION.as_str())
            .map(|s| resolve(&self.url, &s))
            .transpose()
    }
    pub async fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = timeout(self.idle, self.body.read(out)).await??;
        if n == 0
            && let Some(c) = self.connection.take()
            && self.client.0.config.planner.is_none()
            && !c.sender.is_closed()
        {
            let mut pool = self.client.pool();
            // A site with several addresses would otherwise leave connections open for nothing.
            pool.idle.retain(|(since, _)| since.elapsed() < IDLE_TTL);
            if pool.idle.len() >= MAX_IDLE {
                pool.idle.pop_front();
            }
            pool.idle.push_back((Instant::now(), c));
        }
        Ok(n)
    }
    pub async fn bytes(self, limit: usize) -> Result<Vec<u8>, TrackError> {
        self.bytes_with_timeout(limit, TOTAL).await
    }
    pub async fn bytes_with_timeout(
        mut self,
        limit: usize,
        total: Duration,
    ) -> Result<Vec<u8>, TrackError> {
        let limit = limit.min(MAX_BODY);
        if self.size.is_some_and(|n| n > limit as u64) {
            return Err(Error::Size.track());
        }
        timeout(total, async {
            let mut data = Vec::new();
            let mut buf = vec![0; 16384];
            loop {
                let n = self.read(&mut buf).await.map_err(|e| {
                    if e.kind() == io::ErrorKind::TimedOut {
                        Error::Timeout.track()
                    } else {
                        Error::Protocol.track()
                    }
                })?;
                if n == 0 {
                    return Ok(data);
                }
                if data.len() + n > limit {
                    return Err(Error::Size.track());
                }
                data.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .map_err(|_| Error::Timeout.track())?
    }
}

#[cfg(test)]
pub(crate) mod journal;
#[cfg(test)]
mod tests;
