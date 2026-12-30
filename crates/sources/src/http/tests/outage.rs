use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_replay_rotates_before_retrying_audio() {
    let site = Site::new(|i, _| {
        if i == 0 {
            reply(429, "", b"")
        } else {
            normal("audio")
        }
    })
    .await;
    let planner = RoutePlanner::new(RateLimit {
        ip_blocks: vec!["127.0.0.2/31".into()],
        ..Default::default()
    })
    .await
    .unwrap()
    .unwrap();
    let c = client(Config {
        allowed_hosts: vec!["localhost".into()],
        planner: Some(planner.clone()),
        ..Default::default()
    });
    let (mut input, _guard) = open_input(c, &site.url(), 5000, 1000);
    let mut bytes = vec![];
    tokio::task::block_in_place(|| input.read_to_end(&mut bytes)).unwrap();
    assert_eq!(bytes, b"audio");
    let peers: Vec<_> = site.log().iter().map(|(ip, _)| ip.to_string()).collect();
    assert_eq!(peers, ["127.0.0.2", "127.0.0.3"]);
    assert_eq!(
        planner.status().unwrap()["details"]["failingAddresses"][0]["failingAddress"],
        "/127.0.0.2"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_detection_reopens_once_and_retries_one_5xx() {
    for success in [true, false] {
        let site = Site::new(move |i, req| match i {
            0 => {
                let mut r = normal("abcdefgh");
                r.truncate(r.len() - 4);
                r
            }
            1 => reply(503, "Retry-After: 20\r\n", b""),
            2 if !success => reply(503, "", b""),
            _ => partial(b"abcdefgh", range(req)),
        })
        .await;
        let client = local();
        let first = client.request(Request::get(site.url())).await.unwrap();
        let (on, _guard) = crate::Playback::new(tokio::runtime::Handle::current());
        let mut input = HttpInput::detection(&on, client, &site.url(), first);
        let mut bytes = vec![];
        let read = tokio::task::block_in_place(|| input.read_to_end(&mut bytes));
        assert_eq!(
            site.log().iter().map(|(_, r)| range(r)).collect::<Vec<_>>(),
            [0, 4, 4]
        );
        assert_eq!(read.is_ok(), success);
        assert_eq!(
            bytes,
            if success {
                &b"abcdefgh"[..]
            } else {
                &b"abcd"[..]
            }
        );
    }
}

#[tokio::test]
async fn review_closed_reuse_keeps_five_sends_and_one_report() {
    for success in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://localhost:{}/test",
            listener.local_addr().unwrap().port()
        );
        let reports = Arc::new(Mutex::new(Vec::new()));
        let observed = reports.clone();
        let c = client(Config {
            allowed_hosts: vec!["localhost".into()],
            recovery: Some(Arc::new(move |_, result| {
                observed.lock().unwrap().push(result.to_string())
            })),
            ..Default::default()
        });
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx")
                .await
                .unwrap();
            read_request(&mut socket).await;
            drop(socket);
            for attempt in 1..=4 {
                let (mut fresh, _) = listener.accept().await.unwrap();
                read_request(&mut fresh).await;
                if attempt == 4 && success {
                    fresh.write_all(&normal("ok")).await.unwrap();
                }
            }
        });
        c.request(Request::get(&url))
            .await
            .unwrap()
            .bytes(1)
            .await
            .unwrap();
        assert_eq!(c.request(Request::get(&url)).await.is_ok(), success);
        timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *reports.lock().unwrap(),
            [if success { "success" } else { "failed" }]
        );
    }
}

#[tokio::test]
async fn paused_hls_skips_the_dead_connection_and_keeps_the_next_segment() {
    use crate::{ByteSource, hls};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://localhost:{}/list",
        listener.local_addr().unwrap().port()
    );
    let mut stream = hls::Segments::new(local(), url, false).await.unwrap();
    let mut packet = [0; 188];
    packet[0] = 0x47;
    let mut buf = [0; 188];
    let mut silent = None;
    for i in 1..=2 {
        packet[1] = i;
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(read_request(&mut socket).await.starts_with("GET /list "));
            let body = b"one.ts\ntwo.ts\n";
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
            let part = if i == 1 { "one" } else { "two" };
            assert!(
                read_request(&mut socket)
                    .await
                    .starts_with(&format!("GET /{part}.ts "))
            );
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 188\r\n\r\n")
                .await
                .unwrap();
            socket.write_all(&packet).await.unwrap();
            socket
        };
        let receive = async {
            let mut used = 0;
            while used < buf.len() {
                let n = stream.read(&mut buf[used..]).await.unwrap();
                assert!(n > 0);
                used += n;
            }
        };
        let (old, ()) = timeout(Duration::from_secs(8), async {
            tokio::join!(serve, receive)
        })
        .await
        .unwrap();
        assert_eq!(buf, packet);
        if i == 1 {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(1800)).await;
            tokio::time::resume();
            // The previous body is returned at the next read. The socket stays open and silent.
            silent = Some(old);
        }
    }
    drop(silent);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opened_but_empty_does_not_reset_budget() {
    let site = Site::new(|i, _| {
        if i == 0 {
            return reply(503, "", b"");
        }
        if i == 5 {
            return reply(502, "", b"");
        }
        b"HTTP/1.1 200 OK\r\nContent-Length: 8192\r\n\r\n".to_vec()
    })
    .await;
    let reports = Arc::new(Mutex::new(Vec::new()));
    let observed = reports.clone();
    let c = client(Config {
        allowed_hosts: vec!["localhost".into()],
        recovery: Some(Arc::new(move |source, result| {
            observed.lock().unwrap().push(format!("{source} {result}"))
        })),
        ..Default::default()
    });
    let (on, _guard) = crate::Playback::new(tokio::runtime::Handle::current());
    let err = tokio::task::block_in_place(|| HttpInput::open(&on, c, &site.url(), 5000, 1000))
        .err()
        .unwrap();
    assert_eq!(
        err,
        crate::playing("java.lang.RuntimeException: Not success status code: 502")
            .because(track::Reason::Unavailable)
    );
    assert_eq!(site.log().len(), 6);
    assert_eq!(*reports.lock().unwrap(), ["http failed"]);
}

#[tokio::test]
async fn stale_pool_and_silent_reuse() {
    for stale in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://localhost:{}/test",
            listener.local_addr().unwrap().port()
        );
        let client = local();
        let server = async {
            let (mut first, _) = listener.accept().await.unwrap();
            read_request(&mut first).await;
            first
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx")
                .await
                .unwrap();
            if !stale {
                assert!(read_request(&mut first).await.starts_with("HEAD "));
            }
            let (mut second, _) = timeout(Duration::from_secs(4), listener.accept())
                .await
                .unwrap()
                .unwrap();
            assert!(read_request(&mut second).await.starts_with("HEAD "));
            second.write_all(&normal("")).await.unwrap();
            if stale {
                assert_eq!(first.read(&mut [0]).await.unwrap(), 0);
            } else {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        };
        let request = async {
            assert_eq!(
                client
                    .request(Request::get(&url))
                    .await
                    .unwrap()
                    .bytes(1)
                    .await
                    .unwrap(),
                b"x"
            );
            if stale {
                client.pool().idle.front_mut().unwrap().0 -= Duration::from_secs(1800);
            }
            let mut req = Request::get(&url);
            req.method = Method::HEAD;
            let start = Instant::now();
            assert_eq!(client.request(req).await.unwrap().status, 200);
            assert_eq!(start.elapsed() < Duration::from_secs(3), stale);
        };
        timeout(Duration::from_secs(9), async {
            tokio::join!(server, request);
        })
        .await
        .unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn budget_includes_open_and_wait() {
    let c = local();
    let mut retry = Retry::new(&c, Failure::interrupted(Error::Timeout.track())).unwrap();
    let start = Instant::now();
    for _ in 0..5 {
        let r = retry
            .run(async { Err::<(), _>(Failure::interrupted(Error::NoResponse.track())) })
            .await
            .unwrap();
        assert_eq!(r, None);
    }
    assert_eq!(
        retry.run(async { Ok(()) }).await,
        Err(Error::NoResponse.track())
    );
    assert_eq!(start.elapsed(), Duration::from_millis(3100));
    let mut retry = Retry::new(&c, Failure::interrupted(Error::Timeout.track())).unwrap();
    let start = Instant::now();
    assert_eq!(
        retry.run(std::future::pending::<Result<(), _>>()).await,
        Err(Error::Timeout.track())
    );
    assert_eq!(start.elapsed(), Duration::from_secs(20));
}

#[tokio::test]
async fn statuses_and_retry_after() {
    for (status, retries) in [
        (400, 0),
        (401, 0),
        (403, 0),
        (404, 0),
        (408, 0),
        (410, 0),
        (429, 1),
        (503, 1),
    ] {
        let site = Site::new(move |_, _| reply(status, "Retry-After: 1\r\n", b"")).await;
        let c = local();
        let r = c.request(Request::get(site.url())).await.unwrap();
        let error = r.require_success("test").unwrap_err();
        let fail = Failure::status(&r, error, false);
        if retries == 0 {
            assert!(Retry::new(&c, fail).is_err());
        } else {
            tokio::time::pause();
            let start = Instant::now();
            let mut retry = Retry::new(&c, fail).unwrap();
            assert_eq!(retry.run(async { Ok(()) }).await, Ok(Some(())));
            assert!(
                (Duration::from_secs(1)..Duration::from_millis(1002)).contains(&start.elapsed())
            );
            tokio::time::resume();
        }
    }
}
