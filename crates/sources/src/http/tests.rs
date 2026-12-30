use super::*;
use crate::{HttpInput, LoadResult, RateLimit, Sources, Track, tls_roots};
use std::io::{Read, Seek, SeekFrom};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

mod outage;
mod playback;

async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    timeout(Duration::from_secs(2), async {
        let mut buf = Vec::new();
        while !buf.ends_with(b"\r\n\r\n") {
            assert!(buf.len() < 8192);
            buf.push(socket.read_u8().await.expect("request"));
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
    .await
    .expect("receive timeout")
}

struct Site {
    port: u16,
    seen: Arc<Mutex<Vec<(IpAddr, String)>>>,
    task: JoinHandle<()>,
}
impl Drop for Site {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Site {
    async fn new(reply: impl Fn(usize, &str) -> Vec<u8> + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("site");
        let port = listener.local_addr().expect("port").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let task = tokio::spawn(async move {
            for i in 0..64 {
                let (mut socket, peer) = listener.accept().await.expect("connection");
                let text = read_request(&mut socket).await;
                log.lock().expect("journal").push((peer.ip(), text.clone()));
                let body = reply(i, &text);
                let _ = timeout(Duration::from_secs(2), socket.write_all(&body)).await;
            }
        });
        Self { port, seen, task }
    }
    fn url(&self) -> String {
        format!("http://localhost:{}/test", self.port)
    }
    fn log(&self) -> Vec<(IpAddr, String)> {
        self.seen.lock().expect("journal").clone()
    }
}

fn reply(code: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut res = format!(
        "HTTP/1.1 {code} Test\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    res.extend_from_slice(body);
    res
}
fn normal(body: &str) -> Vec<u8> {
    reply(200, "", body.as_bytes())
}
fn client(cfg: Config) -> Client {
    Client::new(tls_roots().expect("roots"), cfg)
}
fn local() -> Client {
    client(Config {
        allowed_hosts: vec!["localhost".to_owned()],
        ..Config::default()
    })
}
fn manager(client: Client) -> Sources {
    Sources::new(client, Default::default()).expect("sources")
}
fn open_input(
    client: Client,
    url: &str,
    duration: u64,
    length: i64,
) -> (HttpInput, impl Send + 'static) {
    let (on, guard) = crate::Playback::new(tokio::runtime::Handle::current());
    let input = tokio::task::block_in_place(|| HttpInput::open(&on, client, url, duration, length))
        .expect("open");
    (input, guard)
}

fn open(sources: &Sources, track: &Track) -> Result<Box<dyn media::Reader>, TrackError> {
    let (on, _guard) = crate::Playback::new(tokio::runtime::Handle::current());
    tokio::task::block_in_place(|| sources.open(track, &on))
}

fn fake_track(id: &str, source: &str, probe: &str) -> Track {
    Track {
        source_name: source.into(),
        source_data: Track::probe_data(probe).expect("probe"),
        position: 0,
        info: track::TrackInfo {
            identifier: id.into(),
            title: String::new(),
            author: String::new(),
            length: track::UNKNOWN_LENGTH,
            is_stream: true,
            uri: Some(id.into()),
            artwork_url: None,
            isrc: None,
        },
    }
}

#[test]
fn unknown_source_rejected_before_playback() {
    let mut track = fake_track("id", "invented", "");
    track.source_data.clear();
    let encoded = track.encode().unwrap();
    assert!(matches!(
        manager(local()).decode(&encoded),
        Err(track::CodecError::MissingSource)
    ));
}

async fn untouched(listener: &TcpListener) {
    assert!(
        timeout(Duration::from_millis(40), listener.accept())
            .await
            .is_err(),
        "connection to the internal witness"
    );
}

#[tokio::test]
async fn twitch_waits_for_a_channel_before_dns() {
    let client = client(Config::default());
    let host = "www.twitch.tv";
    client
        .0
        .dns
        .lock()
        .expect("dns")
        .insert(host.into(), [vec![]].into());
    let source = crate::twitch::new(client.clone(), 5000);
    tokio::task::yield_now().await;
    let invalid = crate::Reference::new("https://twitch.tv/videos/91");
    assert!(source.load(&invalid).await.expect("link ignored").is_none());
    assert_eq!(client.0.dns.lock().expect("dns")[host].len(), 1);
    let channel = crate::Reference::new("https://twitch.tv/test");
    assert!(source.load(&channel).await.is_err());
    assert!(client.0.dns.lock().expect("dns")[host].is_empty());
}

#[tokio::test]
async fn radio_directory_limits_and_user_agent() {
    let site = Site::new(|i, _| match i {
        0 => normal(&format!(r#"["{}"]"#, "x".repeat(256 << 10))),
        1 => reply(302, "Location: /audio\r\n", b""),
        _ => normal("[]"),
    })
    .await;
    let client = client(Config {
        allowed_hosts: vec!["radio-limit.test".into()],
        source: "radio",
        ..Default::default()
    });
    client.0.dns.lock().unwrap().insert(
        "radio-limit.test".into(),
        [vec!["127.0.0.1".parse().unwrap()]].into(),
    );
    let url = format!("http://radio-limit.test:{}/json/stations/search", site.port);
    for _ in 0..2 {
        let err = crate::radio::directory(&client, &url).await.unwrap_err();
        assert_eq!(err.reason, Some(track::Reason::Changed));
    }
    let log = site.log();
    assert_eq!(log.len(), 2);
    assert!(log.iter().all(|(_, r)| {
        r.to_ascii_lowercase()
            .contains("user-agent: discord-audio-server/1.0")
    }));
}

#[tokio::test]
async fn radio_tries_one_other_address() {
    let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = a.local_addr().unwrap().port();
    let b = TcpListener::bind(("127.0.0.2", port)).await.unwrap();
    let c = client(Config {
        allowed_hosts: vec!["radio-mirrors.test".into()],
        ..Default::default()
    });
    c.0.dns.lock().unwrap().insert(
        "radio-mirrors.test".into(),
        [vec![
            "127.0.0.1".parse().unwrap(),
            "127.0.0.2".parse().unwrap(),
        ]]
        .into(),
    );
    let url = format!("http://radio-mirrors.test:{port}/json/stations/search");
    let serve = async {
        let (first, other) = tokio::select! {
            result = a.accept() => (result, &b),
            result = b.accept() => (result, &a),
        };
        let (mut socket, _) = first.unwrap();
        read_request(&mut socket).await;
        socket.write_all(&reply(503, "", b"")).await.unwrap();
        let (mut second, _) = other.accept().await.unwrap();
        read_request(&mut second).await;
        second.write_all(&normal("[]")).await.unwrap();
    };
    let (result, served) = tokio::join!(
        crate::radio::directory(&c, &url),
        timeout(Duration::from_secs(2), serve)
    );
    served.unwrap();
    assert_eq!(result.unwrap(), serde_json::json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn net_101_107_108_112_115_118() {
    let internal = TcpListener::bind("127.0.0.1:0").await.expect("witness");
    let port = internal.local_addr().expect("port").port();
    let client = client(Config::default());
    for name in ["on", "redis", "cdn.test", "localhost."] {
        client.0.dns.lock().expect("dns").insert(
            name.into(),
            vec![vec!["127.0.0.1".parse().expect("IP")]; 8].into(),
        );
    }
    client.0.dns.lock().expect("dns").insert(
        "metadata.test".into(),
        [vec!["169.254.169.254".parse().expect("IP")]].into(),
    );
    let sources = manager(client.clone());
    let error = sources
        .load(&format!("http://127.0.0.1:{port}/"))
        .await
        .expect_err("rejection");
    for host in [
        "127.0.0.1",
        "2130706433",
        "0x7f000001",
        "127.1",
        "[::1]",
        "[::ffff:10.0.0.1]",
        "site.fr@127.0.0.1",
        "localhost.",
        "metadata.test",
    ] {
        assert_eq!(
            error,
            sources
                .load(&format!("http://{host}:{port}/"))
                .await
                .expect_err("rejection"),
            "{host}"
        );
    }
    for id in [
        format!("https://127.0.0.1:{port}/"),
        format!("icy://127.0.0.1:{port}/"),
        format!("http://127.0.0.1:{}/", port.saturating_sub(1)),
        format!("http://localhost:{port}/a.bandcamp.com/track/b"),
        format!("http://2130706433:{port}/x.bandcamp.com/track/b"),
        format!("http://[::1]:{port}/x.bandcamp.com/album/b"),
        format!("https://redis:{port}/x.bandcamp.com/album/y"),
    ] {
        assert_eq!(error, sources.load(&id).await.expect_err("rejection"));
    }
    let mut head = Request::get(format!("https://on:{port}/soundcloud.com/abc"));
    head.method = Method::HEAD;
    assert!(client.request(head).await.is_err());
    let id = format!("http://127.0.0.1:{port}/a");
    for probe in ["wav", "m3u|hls-outer", "m3u|hls-inner"] {
        assert!(open(&sources, &fake_track(&id, "http", probe)).is_err());
    }
    assert!(open(&sources, &fake_track("/etc/hostname", "local", "mp3")).is_err());
    assert!(!format!("{error:?}").contains("127.0.0.1"));
    untouched(&internal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn net_102_103_104_105_109_110_117() {
    let internal = TcpListener::bind("127.0.0.1:0").await.expect("witness");
    let id = format!("http://{}/a", internal.local_addr().expect("port"));
    let sources = manager(local());
    let location = format!("Location: {id}\r\n");
    let site = Site::new(move |_, _| reply(302, &location, b"")).await;
    assert!(sources.load(&site.url()).await.is_err());
    assert!(local().request(Request::get(site.url())).await.is_err());
    for body in [
        format!("#EXTM3U\n{id}"),
        format!("[Playlist]\nFile1={id}"),
        id.clone(),
    ] {
        let site = Site::new(move |_, _| normal(&body)).await;
        assert!(sources.load(&site.url()).await.is_err())
    }
    for body in [
        format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=0\n{id}"),
        format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:3,\n{id}"),
    ] {
        let site = Site::new(move |_, _| normal(&body)).await;
        let LoadResult::Track(t) = sources.load(&site.url()).await.expect("list") else {
            panic!("HLS expected")
        };
        assert!(open(&sources, &t).is_err());
    }
    let changed = format!("#EXTM3U\n#EXTINF:0,\n/a\n/b\n{id}");
    let site = Site::new(move |i, req| {
        if req.starts_with("GET /test ") {
            if i >= 4 {
                normal(&changed)
            } else {
                normal("#EXTM3U\n#EXTINF:0,\n/a\n/b")
            }
        } else {
            normal("")
        }
    })
    .await;
    assert!(open(&sources, &fake_track(&site.url(), "http", "m3u|hls-inner")).is_err());
    assert_eq!(site.log().len(), 5);
    // The adapters of these services will be added in later work packages. We check their common output.
    for key in [
        "url",
        "config_url",
        "content_uri",
        "mp3-128",
        "EXT-X-MAP",
        "dash",
        "script",
        "progressive",
    ] {
        let body = serde_json::json!({(key): id}).to_string();
        let site = Site::new(move |_, _| normal(&body)).await;
        let c = local();
        let bytes = c
            .request(Request::get(site.url()))
            .await
            .expect("response")
            .bytes(4096)
            .await
            .expect("body");
        let page: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert!(
            c.request(Request::get(page[key].as_str().expect("URL")))
                .await
                .is_err()
        );
    }
    untouched(&internal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn net_111_114_133_dns_and_proxy() {
    fn expire() {
        dns().get_mut("changing.test").expect("DNS cache").0 -= DNS_TTL;
    }
    let internal = TcpListener::bind("127.0.0.1:0").await.expect("witness");
    let port = internal.local_addr().expect("port").port();
    let site = Site::new(|i, _| {
        if i == 0 {
            normal("ok")
        } else {
            expire();
            b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\ncut".to_vec()
        }
    })
    .await;
    let proxy = Proxy::new("127.0.0.1", site.port, "x", "y")
        .await
        .expect("proxy");
    let client = client(Config {
        proxy: Some(proxy),
        ..Config::default()
    });
    let ip = "1.1.1.1".parse().expect("simulated public");
    let private = "127.0.0.1".parse().expect("internal");
    client.0.dns.lock().expect("dns").insert(
        "changing.test".into(),
        [vec![ip], vec![private], vec![ip, private]].into(),
    );
    let id = format!("http://changing.test:{port}/a");
    assert_eq!(
        client
            .hls(&id)
            .await
            .expect("public list")
            .bytes(100)
            .await
            .expect("body"),
        b"ok"
    );
    assert_eq!(local().resolve("changing.test").await.ok(), Some(vec![ip]));
    expire();
    assert!(client.request(Request::get(&id)).await.is_err());
    expire();
    assert!(client.hls(&id).await.is_err());
    assert!(
        client
            .hls(&format!("http://127.0.0.1:{port}/"))
            .await
            .is_err()
    );
    let log = site.log();
    assert_eq!(log.len(), 1);
    assert!(
        log[0]
            .1
            .starts_with(&format!("GET http://1.1.1.1:{port}/a "))
    );
    assert!(log[0].1.contains(&format!("Host: changing.test:{port}")));
    assert!(log[0].1.contains("Proxy-Authorization: Basic eDp5"));

    expire();
    // The automatic retry of a truncated body must redo the same check.
    client
        .0
        .dns
        .lock()
        .expect("dns")
        .insert("changing.test".into(), [vec![ip], vec![private]].into());
    let (mut input, _guard) = open_input(client.clone(), &id, 5000, 1000);
    tokio::task::spawn_blocking(move || {
        let mut data = vec![];
        let error = input
            .read_to_end(&mut data)
            .expect_err("new DNS response rejected");
        assert_eq!(data, b"cut");
        assert!(!error.to_string().contains("127.0.0.1"));
    })
    .await
    .expect("playback");
    assert!(client.0.dns.lock().expect("dns")["changing.test"].is_empty());
    assert_eq!(site.log().len(), 2);
    untouched(&internal).await;
}

#[tokio::test]
async fn net_119_resources_and_chunked_end() {
    for raw in [
        b"HTTP/1.1 200 OK\r\nContent-Length: 524288000\r\n\r\n".to_vec(),
        reply(200, "", &[0; 1025]),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabc".to_vec(),
    ] {
        let site = Site::new(move |_, _| raw.clone()).await;
        let response = local()
            .request(Request::get(site.url()))
            .await
            .expect("headers");
        assert!(response.bytes(1024).await.is_err());
        assert_eq!(site.log().len(), 1);
    }
    let site = Site::new(|_, _| normal(&format!("#EXTM3U\n{}", "x".repeat(1 << 20)))).await;
    assert!(manager(local()).load(&site.url()).await.is_err());
}

#[tokio::test]
async fn net_119_drip_does_not_extend_deadline() {
    let site = Site::new(|_, _| normal("xxxxxxxxxxxxxxxxxxxx")).await;
    let mut r = local()
        .request(Request::get(site.url()))
        .await
        .expect("response");
    let (mut writer, reader) = tokio::io::duplex(32);
    r.body = Box::new(reader);
    tokio::time::pause();
    let task = tokio::spawn(async move {
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            writer.write_all(b"x").await.expect("drip");
        }
    });
    let started = tokio::time::Instant::now();
    let failed = r.bytes(32).await.expect_err("total timeout");
    assert!(failed.causes[0].ends_with("Read timed out"));
    assert!((TOTAL..TOTAL + Duration::from_millis(5)).contains(&started.elapsed()));
    task.abort();
}

#[tokio::test]
async fn rotation_429() {
    let events = journal::Journal::default();
    // With a single local subscriber, tracing can disable the "Selected" callsite for all
    // threads if another rotation test hits it first.
    let _other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(events.clone());
    let plain = Site::new(|_, _| reply(429, "", b"")).await;
    assert_eq!(
        local()
            .request(Request::get(plain.url()))
            .await
            .expect("response")
            .status,
        429
    );
    assert!(events.0.lock().expect("journal").is_empty());
    let site = Site::new(|i, _| reply(if i == 0 { 429 } else { 200 }, "", b"")).await;
    let planner = RoutePlanner::new(RateLimit {
        ip_blocks: vec!["127.0.0.2/30".into()],
        ..RateLimit::default()
    })
    .await
    .expect("plan")
    .expect("active");
    let c = client(Config {
        allowed_hosts: vec!["localhost".into()],
        planner: Some(planner.clone()),
        ..Config::default()
    });
    assert_eq!(
        c.request(Request::get(site.url()))
            .await
            .expect("resume")
            .status,
        200
    );
    let peers: Vec<_> = site.log().iter().map(|(ip, _)| ip.to_string()).collect();
    assert_eq!(peers, ["127.0.0.2", "127.0.0.3"]);
    {
        let log = events.0.lock().expect("journal");
        let expected = [
            "INFO com.sedmelluq.lava.extensions.youtuberotator.tools.ip.Ipv4Block Using Ipv4Block with 4 addresses",
            "INFO com.sedmelluq.lava.extensions.youtuberotator.planner.AbstractRoutePlanner Active RoutePlanner: com.sedmelluq.lava.extensions.youtuberotator.planner.RotatingIpRoutePlanner using total of 4 ips",
            "INFO com.sedmelluq.lava.extensions.youtuberotator.planner.RotatingIpRoutePlanner Selected /127.0.0.2 as new outgoing ip",
            "WARN com.sedmelluq.lava.extensions.youtuberotator.YoutubeIpRotatorFilter YouTube rate limit reached, marking address /127.0.0.2 as failing and retry",
            "INFO com.sedmelluq.lava.extensions.youtuberotator.planner.RotatingIpRoutePlanner Selected /127.0.0.3 as new outgoing ip",
        ];
        assert_eq!(log.lines().collect::<Vec<_>>(), expected);
    }
    assert_eq!(
        planner.status().expect("state")["details"]["rotateIndex"],
        "1"
    );
    let site = Site::new(|_, _| reply(429, "", b"")).await;
    let planner = RoutePlanner::new(RateLimit {
        ip_blocks: vec!["127.0.0.2".into()],
        retry_limit: 2,
        search_triggers_fail: false,
        ..Default::default()
    })
    .await
    .expect("plan")
    .expect("active");
    let c = client(Config {
        allowed_hosts: vec!["localhost".into()],
        planner: Some(planner.clone()),
        ..Config::default()
    });
    let mut req = Request::get(site.url());
    req.search = true;
    let err = c.request(req).await.err().expect("limit");
    assert!(err.causes[0].ends_with("Retry aborted, too many retries on ratelimit."));
    assert_eq!(site.log().len(), 3);
    assert_eq!(
        planner.status().expect("state")["details"]["failingAddresses"],
        serde_json::json!([])
    );
}

fn signal(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}
fn range(req: &str) -> usize {
    req.lines()
        .find_map(|s| {
            s.strip_prefix("Range: bytes=")?
                .strip_suffix('-')?
                .parse()
                .ok()
        })
        .unwrap_or_default()
}
fn partial(bytes: &[u8], start: usize) -> Vec<u8> {
    reply(
        206,
        &format!(
            "Content-Range: bytes {start}-{}/{}\r\n",
            bytes.len() - 1,
            bytes.len()
        ),
        &bytes[start..],
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outage_resume_request_and_reset_on_audio() {
    let data = signal(175000);
    let site = Site::new(move |i, req| {
        if i % 4 != 0 {
            return reply(503, "", b"");
        }
        let mut r = if i == 0 {
            reply(200, "", &data)
        } else {
            partial(&data, range(req))
        };
        if i < 8 {
            r.truncate(r.len() - if i == 0 { 125000 } else { 50000 });
        }
        r
    })
    .await;
    let (mut input, _guard) = open_input(local(), &site.url(), 5000, 10000);
    let mut out = Vec::new();
    tokio::task::block_in_place(|| input.read_to_end(&mut out)).unwrap();
    assert!(out == signal(175000));
    assert_eq!(
        site.log().iter().map(|(_, r)| range(r)).collect::<Vec<_>>(),
        [
            0, 50000, 50000, 50000, 50000, 125000, 125000, 125000, 125000
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_exact_ignored_wrong_range_and_two_cuts() {
    for mode in ["range", "ignore", "wrong", "twice", "cut-skip"] {
        let data = signal(175000);
        let site = Site::new(move |i, req| {
            let start = range(req);
            if mode == "cut-skip" && i == 1 {
                return b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nshort".to_vec();
            }
            let mut r = if start == 0 || matches!(mode, "ignore" | "cut-skip") {
                reply(200, "", &data)
            } else if mode == "wrong" {
                partial(&data, 7)
            } else {
                partial(&data, start)
            };
            if i == 0 {
                r.truncate(r.len() - 125000)
            }
            if i == 1 && mode == "twice" {
                r.truncate(r.len() - 50000)
            }
            r
        })
        .await;
        let (mut input, _guard) = open_input(local(), &site.url(), 5000, 10000);
        let out = tokio::task::spawn_blocking(move || {
            let mut out = vec![];
            input.read_to_end(&mut out).expect("resume");
            out
        })
        .await
        .expect("playback");
        assert_eq!(out.len(), 175000, "{mode}");
        assert!(out == signal(175000), "{mode}: offset after resume");
        let log = site.log();
        assert_eq!(range(&log[1].1), 50000);
        if mode == "twice" {
            assert_eq!(range(&log[2].1), 125000)
        }
        if mode == "cut-skip" {
            assert_eq!(range(&log[2].1), 50000)
        }
        if mode == "wrong" {
            assert_eq!(range(&log[2].1), 0)
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacement_during_resume() {
    let site = Site::new(|i, _| {
        if i == 0 {
            b"HTTP/1.1 200 OK\r\nETag: \"old\"\r\nContent-Length: 8\r\n\r\nabcd".to_vec()
        } else {
            reply(200, "ETag: \"new\"\r\n", b"12345678")
        }
    })
    .await;
    let (mut input, _guard) = open_input(local(), &site.url(), 5000, 1000);
    tokio::task::spawn_blocking(move || {
        let mut bytes = vec![];
        input.read_to_end(&mut bytes).expect_err("different file");
        assert_eq!(bytes, b"abcd");
    })
    .await
    .expect("playback");
    let log = site.log();
    assert_eq!(log.len(), 2);
    assert_eq!(range(&log[1].1), 4);
    assert!(log[1].1.contains("If-Range: \"old\""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seeks_in_reserve_and_beyond() {
    let bytes = signal(1 << 20);
    let site = Site::new(move |_, req| match range(req) {
        0 => reply(200, "", &bytes),
        start => partial(&bytes, start),
    })
    .await;
    let (mut input, _guard) = open_input(local(), &site.url(), 5000, 30000);
    tokio::task::spawn_blocking(move || {
        let mut buf = [0; 20000];
        input.read_exact(&mut buf).expect("start");
        for pos in [1000u64, 18000, 180000, 900000, 900030, 0] {
            input.seek(SeekFrom::Start(pos)).expect("seek");
            let mut out = [0; 96];
            input.read_exact(&mut out).expect("bytes");
            assert!(
                out.iter()
                    .enumerate()
                    .all(|(i, &b)| b == ((pos as usize + i) % 251) as u8)
            )
        }
    })
    .await
    .expect("playback");
    assert_eq!(
        site.log().iter().map(|(_, r)| range(r)).collect::<Vec<_>>(),
        [0, 900000, 0]
    );
}

#[tokio::test]
async fn returned_connection_is_awaited() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("site");
    let url = format!(
        "http://localhost:{}/segment",
        listener.local_addr().expect("port").port()
    );
    let (finish, rest) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("connection");
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx";
        read_request(&mut socket).await;
        socket.write_all(head).await.expect("start");
        rest.await.expect("signal");
        socket.write_all(b"y").await.expect("end");
        read_request(&mut socket).await;
        socket.write_all(head).await.expect("response");
    });
    let c = local();
    let mut first = c.request(Request::get(&url)).await.expect("first");
    // Under load, a returned connection is only free after a pass of its own task.
    let connection = first.connection.take().expect("connection");
    c.pool().idle.push_back((Instant::now(), connection));
    let (second, ()) = tokio::join!(c.request(Request::get(&url)), async {
        finish.send(()).expect("site");
        let mut buf = [0; 2];
        while first.read(&mut buf).await.expect("body") > 0 {}
    });
    assert_eq!(second.expect("same connection").status, 200);
    server.await.expect("a single connection");
}

#[tokio::test]
async fn pool_and_source_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("site");
    let url = format!(
        "http://localhost:{}/resource",
        listener.local_addr().expect("port").port()
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("first connection");
        for i in 0..2 {
            let text = read_request(&mut socket).await;
            if i == 1 {
                assert!(text.contains("Cookie: a=b"))
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nSet-Cookie: a=b\r\n\r\nx")
                .await
                .expect("response");
        }
    });
    let c = local();
    for _ in 0..2 {
        let got = c
            .request(Request::get(&url))
            .await
            .expect("connection")
            .bytes(1)
            .await
            .expect("byte");
        assert_eq!(got, b"x");
    }
    server.await.expect("a single connection");
    let site = Site::new(|i, _| reply(if i == 0 { 401 } else { 200 }, "", b"")).await;
    let r = c
        .request_with_retry(Request::get(site.url()), |req, r| {
            if r.as_ref().is_ok_and(|r| r.status == 401) {
                req.headers
                    .insert("x-attempt", HeaderValue::from_static("2"));
                return true;
            }
            false
        })
        .await
        .expect("resend");
    assert_eq!(r.status, 200);
    assert!(site.log()[1].1.contains("X-Attempt: 2"));
}

#[tokio::test]
async fn expired_idle_connections_are_closed() {
    let c = local();
    let mut servers = Vec::new();
    for _ in 0..2 {
        let site = TcpListener::bind("127.0.0.1:0").await.expect("site");
        let port = site.local_addr().expect("port").port();
        servers.push(tokio::spawn(async move {
            let (mut socket, _) = site.accept().await.expect("connection");
            read_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx")
                .await
                .expect("response");
            // Returns zero bytes when the client closes.
            socket.read(&mut [0]).await.expect("close")
        }));
        let request = Request::get(format!("http://localhost:{port}/"));
        let response = c.request(request).await.expect("response");
        assert_eq!(response.bytes(1).await.expect("byte"), b"x");
        assert_eq!(c.pool().idle.len(), 1);
        c.pool().idle[0].0 = Instant::now().checked_sub(IDLE_TTL).expect("clock");
    }
    let first = timeout(Duration::from_secs(2), servers.remove(0)).await;
    assert_eq!(first.expect("timeout").expect("site"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silence_covered_by_read_ahead() {
    // No reading on the decoder side before the retry request arrives.
    let site = TcpListener::bind("127.0.0.1:0").await.expect("site");
    let url = format!(
        "http://localhost:{}/a",
        site.local_addr().expect("port").port()
    );
    let (release, hold) = tokio::sync::oneshot::channel::<()>();
    let (ready, wait) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut first, _) = site.accept().await.expect("open");
        assert!(read_request(&mut first).await.starts_with("GET /a "));
        first
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 65536\r\n\r\n")
            .await
            .expect("status");
        first.write_all(&signal(49152)).await.expect("reserve");
        first.shutdown().await.expect("cut");
        let (mut second, _) = site.accept().await.expect("resume");
        assert_eq!(range(&read_request(&mut second).await), 49152);
        ready.send(()).expect("signal");
        hold.await.expect("resume allowed");
        second
            .write_all(&partial(&signal(65536), 49152))
            .await
            .expect("suite");
    });
    let (mut input, _guard) = open_input(local(), &url, 5000, 10000);
    timeout(Duration::from_secs(3), wait)
        .await
        .expect("early resume")
        .expect("signal");
    let task = tokio::task::spawn_blocking(move || {
        let mut chunk = vec![0; 49152];
        input
            .read_exact(&mut chunk)
            .expect("during the dropped connection");
        assert!(chunk == signal(49152));
        release.send(()).expect("recovery");
        input.read_to_end(&mut chunk).expect("end");
        assert!(chunk == signal(65536));
    });
    timeout(Duration::from_secs(4), task)
        .await
        .expect("timeout")
        .expect("playback");
    server.await.expect("site");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hls_empty_and_status() {
    let site = Site::new(|i, _| {
        if i.is_multiple_of(2) {
            normal("#EXTINF:0,\n/a\n/b\n/c\n/d\n/e\n/f")
        } else {
            normal("")
        }
    })
    .await;
    let mut reader = open(
        &manager(local()),
        &fake_track(&site.url(), "http", "m3u|hls-inner"),
    )
    .expect("empty");
    assert!(reader.next_block().expect("end").is_none());
    assert_eq!(site.log().len(), 10);
    for outer in [true, false] {
        let site = Site::new(|_, _| reply(403, "", b"")).await;
        let error = open(
            &manager(local()),
            &fake_track(
                &site.url(),
                "http",
                if outer {
                    "m3u|hls-outer"
                } else {
                    "m3u|hls-inner"
                },
            ),
        )
        .err()
        .expect("list rejected");
        assert_eq!(error.message, "Failed to get next part of the stream.");
        assert_eq!(error.severity, Severity::Suspicious);
        assert_eq!(site.log().len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn radio_resumes_live_but_seek_replays_from_zero() {
    const PREFIX: &[u8] = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
    const CHUNK: usize = 16000;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("radio");
    let url = format!(
        "http://localhost:{}/radio",
        listener.local_addr().expect("port").port()
    );
    let server = tokio::spawn(async move {
        let (mut first, _) = listener.accept().await.expect("radio connection");
        assert_eq!(range(&read_request(&mut first).await), 0);
        first.write_all(PREFIX).await.expect("radio headers");
        // 5 seconds at 128 kbit/s, then the server goes silent without closing the socket.
        for _ in 0..5 {
            first
                .write_all(&signal(CHUNK))
                .await
                .expect("audio before the cut");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let (mut live, _) = listener.accept().await.expect("reconnection");
        assert_eq!(range(&read_request(&mut live).await), 5 * CHUNK);
        live.write_all(PREFIX).await.expect("live stream headers");
        live.write_all(b"live").await.expect("audio return");
        // The backward request must arrive before any other byte of the live stream.
        let (mut replay, _) = timeout(Duration::from_secs(1), listener.accept())
            .await
            .expect("immediate audio return")
            .expect("backoff connection");
        assert_eq!(range(&read_request(&mut replay).await), 0);
        replay
            .write_all(PREFIX)
            .await
            .expect("headers of the start");
        replay
            .write_all(b"0123456789")
            .await
            .expect("start of the stream");
    });
    let c = client(Config {
        allowed_hosts: vec!["localhost".to_owned()],
        timeouts: Timeouts::millis(1800),
        ..Default::default()
    });
    let (mut input, _guard) = open_input(c, &url, 5000, track::UNKNOWN_LENGTH);
    let reader = tokio::task::spawn_blocking(move || {
        let mut chunk = vec![0; CHUNK];
        for _ in 0..5 {
            input.read_exact(&mut chunk).expect("direct");
            assert!(chunk == signal(CHUNK));
        }
        let mut buf = [0; 4];
        input.read_exact(&mut buf).expect("resume");
        assert_eq!(&buf, b"live");
        input.seek(SeekFrom::Start(3)).expect("backoff");
        input.read_exact(&mut buf).expect("replay");
        assert_eq!(&buf, b"3456");
    });
    timeout(Duration::from_secs(12), async {
        server.await.expect("site");
        reader.await.expect("player")
    })
    .await
    .expect("attempt timeout");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_renews_a_redirect_at_origin() {
    let site = Site::new(|i, req| match (i, req.split_whitespace().nth(1)) {
        (0, Some("/test")) => reply(302, "Location: /old\r\n", b""),
        (1, Some("/old")) => {
            b"HTTP/1.1 200 OK\r\nETag: \"stable\"\r\nContent-Length: 8\r\n\r\nabcd".to_vec()
        }
        (2, Some("/test")) => reply(302, "Location: /fresh\r\n", b""),
        (3, Some("/fresh")) => reply(
            206,
            "ETag: \"stable\"\r\nContent-Range: bytes 4-7/8\r\n",
            b"efgh",
        ),
        _ => reply(403, "", b""),
    })
    .await;
    let (mut input, _guard) = open_input(local(), &site.url(), 5000, 1000);
    tokio::task::spawn_blocking(move || {
        let mut bytes = vec![];
        input
            .read_to_end(&mut bytes)
            .expect("continuation after redirect");
        assert_eq!(bytes, b"abcdefgh");
    })
    .await
    .expect("playback");
    let log = site.log();
    assert_eq!(log.len(), 4);
    for (_, request) in &log[2..] {
        assert_eq!(range(request), 4);
        assert!(request.contains("If-Range: \"stable\""));
    }
}

#[tokio::test]
async fn dns_expiration_and_per_client_policy() {
    let site = Site::new(|_, _| normal("ok")).await;
    let name = "trusted.test";
    let url = format!("http://{name}:{}/", site.port);
    let allowed = client(Config {
        allowed_hosts: vec![name.into()],
        ..Default::default()
    });
    let denied = client(Config::default());
    let internal = IpAddr::from([127, 0, 0, 1]);
    let other = IpAddr::from([127, 0, 0, 2]);
    allowed
        .0
        .dns
        .lock()
        .expect("DNS")
        .insert(name.into(), [vec![internal], vec![other]].into());
    allowed
        .request(Request::get(&url))
        .await
        .expect("explicit exception");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(29)).await;
    assert_eq!(denied.resolve(name).await.ok(), Some(vec![internal]));
    assert_eq!(
        denied.request(Request::get(&url)).await.err(),
        Some(Error::Connect.track())
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(allowed.resolve(name).await.ok(), Some(vec![other]));
    assert_eq!(site.log().len(), 1);
}

#[tokio::test]
async fn json_obeys_caller_limit_and_hard_cap() {
    let site = Site::new(|i, _| {
        if i == 2 {
            b"HTTP/1.1 200 OK\r\nContent-Length: 16777217\r\n\r\n".to_vec()
        } else {
            normal(&format!("\"{}\"", "x".repeat(1 << 20)))
        }
    })
    .await;
    for limit in [1 << 20, 2 << 20, usize::MAX] {
        let value = local()
            .request(Request::get(site.url()))
            .await
            .expect("response")
            .json(limit)
            .await;
        if limit == 2 << 20 {
            assert_eq!(
                value
                    .expect("JSON")
                    .expect("object present")
                    .as_str()
                    .expect("string")
                    .len(),
                1 << 20
            );
        } else {
            assert_eq!(value, Err(Error::Size.track()));
        }
    }
}

#[tokio::test]
async fn retry_read_only_post_on_empty_response() {
    let plan = RoutePlanner::new(RateLimit {
        ip_blocks: vec!["127.0.0.2/30".into()],
        ..Default::default()
    })
    .await
    .expect("plan")
    .expect("active");
    for (planner, limit) in [(None, 5), (Some(plan), 4)] {
        let c = client(Config {
            allowed_hosts: vec!["localhost".into()],
            planner,
            ..Default::default()
        });
        for (retry, closed, expected) in [
            (true, limit - 1, limit),
            (true, limit, limit),
            (false, 1, 1),
        ] {
            let site = Site::new(move |i, _| if i < closed { vec![] } else { normal("ok") }).await;
            let mut r = Request::get(site.url());
            r.method = Method::POST;
            r.retry_on_no_response = retry;
            assert_eq!(c.request(r).await.is_ok(), expected > closed);
            let log = site.log();
            assert_eq!(log.len(), expected);
            assert!(
                log.iter()
                    .all(|(ip, line)| ip == &log[0].0 && line.starts_with("POST "))
            );
        }
    }
}
