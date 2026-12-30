use super::*;

fn manifest() -> Value {
    json!({"name":"example","source":"example","version":"1.0.0",
           "prefixes":["exsearch:"],"domains":["radio.test"],"future":true})
}

fn services() -> Services {
    Services {
        manifest: Manifest::parse(manifest().to_string().as_bytes()).unwrap(),
        client: http::Client::new(crate::tls_roots().unwrap(), http::Config::default()),
        config: b"{}".to_vec(),
        cache: Mutex::default(),
    }
}

#[test]
fn routes_are_exact() {
    let m = services().manifest;
    assert!(m.accepts("exsearch:jour"));
    assert!(m.accepts("https://RADIO.test:8080/1"));
    for id in [
        "other:exsearch:",
        "https://sub.radio.test/",
        "http://radio.test.invalid/",
        "file:///radio.test",
        "https://radio.test@else.test/",
        "https://127.0.0.1/",
    ] {
        assert!(!m.accepts(id), "{id}");
    }
    for domain in [
        "*",
        "*.com",
        "*.test",
        "**.radio.test",
        "*.*.radio.test",
        "r*.radio.test",
        "*.127.0.0.1",
        "*.a.localhost",
        "radio.test.",
        "localhost",
        "a.localhost",
        "127.0.0.1",
        "127.1",
        "0x7f000001",
        "127.0.0.1.nip.io:80",
        "[::1]",
        "bad..test",
    ] {
        let mut bad = manifest();
        bad["domains"] = json!([domain]);
        assert!(
            Manifest::parse(bad.to_string().as_bytes()).is_err(),
            "{domain}"
        );
    }
    for invalid in ["http:", "file:", ":", "xx", "a:b:"] {
        let mut bad = manifest();
        bad["prefixes"] = json!([invalid]);
        assert!(Manifest::parse(bad.to_string().as_bytes()).is_err());
    }
}

#[test]
fn subdomains_require_a_label_boundary() {
    let mut m = manifest();
    m["domains"] = json!(["*.radio.test"]);
    let m = Manifest::parse(m.to_string().as_bytes()).unwrap();
    assert!(m.accepts("https://cdn.radio.test/1"));
    assert!(m.accepts("https://a.b.RADIO.test:8080/1"));
    for host in [
        "radio.test",
        "other-radio.test",
        "radio.test.invalid",
        ".radio.test",
        "a..radio.test",
    ] {
        assert!(!m.accepts(&format!("https://{host}/")), "{host}");
    }
}

#[test]
fn known_sources_and_plugin_sections_are_reserved_even_when_disabled() {
    for name in [
        "local",
        "http",
        "radio",
        "niconico",
        "yandex-music",
        "flowery-tts",
        "ytdlp",
        "lavasrc",
        "youtube",
        "lrclib",
        "plugin-template",
    ] {
        assert!(reserved(name), "{name}");
    }
    for name in crate::KNOWN_PLUGINS {
        assert!(reserved(name));
        assert!(reserved(name.trim_end_matches("-plugin")));
    }
    assert!(!reserved("example"));
}

#[test]
fn only_public_headers_follow_cross_origin_redirects() {
    let mut headers = http::HeaderMap::new();
    let public = ["accept", "range", "user-agent", "accept-language"];
    for name in public.into_iter().chain([
        "authorization",
        "cookie",
        "referer",
        "x-demo",
        "origin",
        "content-type",
    ]) {
        headers.insert(name, "value".parse().unwrap());
    }
    net::redirect_headers(&mut headers);
    assert_eq!(headers.len(), public.len());
    for name in public {
        assert_eq!(headers[name], "value");
    }
}

fn song() -> Value {
    json!({"identifier":"1","title":"Signal La","author":"Studio","length":4000,"data":"la"})
}

#[test]
fn replies_and_encoded_track() {
    let load = |v: Value| wire::loaded(v.to_string().as_bytes(), "example");
    let reply = load(json!({"type":"track", "track":song(), "ignored":1}))
        .unwrap()
        .unwrap();
    let Some(Item::Result(LoadResult::Track(t))) = reply else {
        panic!("track expected")
    };
    let encoded = t.encode().unwrap();
    let mut decoded = Track::decode_with_sources(&encoded, Some(&["example"])).unwrap();
    assert_eq!(decoded, t);
    let value: Value = serde_json::from_slice(&wire::open_input(&decoded).unwrap()).unwrap();
    assert_eq!(value["data"], "la");
    decoded.source_data = vec![0xff];
    assert!(wire::open_input(&decoded).is_err());
    decoded.source_data = vec![0; 4097];
    assert!(wire::open_input(&decoded).is_err());
    assert!(matches!(load(json!({"type":"pass"})), Ok(Ok(None))));
    assert!(matches!(
        load(json!({"type":"empty"})),
        Ok(Ok(Some(Item::Result(LoadResult::Empty))))
    ));
    assert!(matches!(
        load(json!({"type":"playlist", "name":"a", "tracks":[song()]})),
        Ok(Ok(Some(Item::Result(LoadResult::Playlist {
            selected_track: -1,
            ..
        }))))
    ));
    for v in [
        json!({"type":"playlist","name":"a","tracks":[song()],"selectedTrack":1}),
        json!({"type":"search","tracks":vec![song();501]}),
        json!({"type":"error","reason":"bogus"}),
        json!({"type":"unknown"}),
        json!({"type":"track","track":{"identifier":"1"}}),
    ] {
        assert!(load(v).is_err());
    }
    for (field, invalid) in [
        ("title", json!("x".repeat(1025))),
        ("data", json!("x".repeat(4097))),
        ("length", json!(-1)),
        ("uri", json!("file:///a")),
    ] {
        let mut t = song();
        t[field] = invalid;
        assert!(load(json!({"type":"track","track":t})).is_err());
    }
    for reason in [
        Reason::Missing,
        Reason::Denied,
        Reason::Limited,
        Reason::Unavailable,
        Reason::Changed,
        Reason::Network,
    ] {
        assert_eq!(wire::failure(reason.name()).unwrap().reason, Some(reason));
    }
}

#[test]
fn contract_additions() {
    let site = Arc::new(services());
    assert!(
        site.audio(
            "https://radio.test/master".into(),
            Default::default(),
            Some("hls".into())
        )
        .is_ok()
    );
    assert!(serde_json::from_str::<wire::Opening>(r#"{"type":"mirror"}"#).is_ok());
    assert!(
        serde_json::from_str::<wire::Opening>(r#"{"type":"mirror","identifier":"scsearch:x"}"#)
            .is_ok()
    );
}

#[test]
fn isolated_cache_and_open_policy() {
    let a = Arc::new(services());
    let b = services();
    for i in 0..33 {
        a.cache(
            json!({"key":i.to_string(),"value":"a"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    }
    assert_eq!(a.cache(br#"{"key":"0"}"#).unwrap(), b"null");
    assert_eq!(a.cache(br#"{"key":"32"}"#).unwrap(), br#""a""#);
    assert_eq!(b.cache(br#"{"key":"32"}"#).unwrap(), b"null");
    assert!(
        a.cache(
            json!({"key":"x","value":"x".repeat(4097)})
                .to_string()
                .as_bytes()
        )
        .is_err()
    );
    for id in ["http://radio.test/", "file:/a", "exsearch:x", "spsearch:x"] {
        assert!(provider(id).is_none());
    }
    assert_eq!(provider("ytsearch:x"), Some("youtube"));
    for id in ["http://other.test/", "http://127.0.0.1/", "http://[::1]/"] {
        assert!(a.audio(id.into(), Default::default(), None).is_err());
    }
    for key in [
        "Host",
        "Connection",
        "Content-Length",
        "Range",
        "Proxy-Authorization",
    ] {
        assert!(
            a.audio(
                "https://radio.test/".into(),
                [(key.into(), "x".into())].into(),
                None
            )
            .is_err()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn five_consecutive_failures_then_one_probe() {
    let mut health = Health::default();
    for _ in 0..4 {
        health.complete(true, 1, "test");
    }
    health.complete(false, 1, "test");
    for _ in 0..5 {
        assert_eq!(health.admit().unwrap(), 1);
        health.complete(true, 1, "test");
    }
    tokio::time::advance(Duration::from_secs(59)).await;
    assert!(health.admit().is_err());
    tokio::time::advance(Duration::from_secs(1)).await;
    let permits = health.admit().unwrap();
    assert_eq!(permits, PARALLEL);
    health.complete(false, permits, "test");
    assert_eq!(health.admit().unwrap(), 1);
}

// The growth tests check the result of grow before yielding.
fn grow(code: &[u8]) -> Vec<u8> {
    fn section(out: &mut Vec<u8>, id: u8, data: &[u8]) {
        assert!(data.len() < 128);
        out.extend([id, data.len() as u8]);
        out.extend(data);
    }
    let mut m = b"\0asm\x01\0\0\0".to_vec();
    section(&mut m, 1, &[2, 0x60, 2, 0x7f, 0x7f, 1, 0x7f, 0x60, 0, 0]);
    section(&mut m, 2, b"\x01\x11lavalink:plugin/1\x04give\x00\x00");
    section(&mut m, 3, &[1, 1]);
    section(&mut m, 4, &[1, 0x70, 0, 1]);
    section(&mut m, 5, &[1, 0, 1]);
    section(
        &mut m,
        7,
        b"\x04\x06memory\x02\x00\x08describe\x00\x01\x04load\x00\x01\x04open\x00\x01",
    );
    let mut body = vec![0];
    body.extend(code);
    body.extend([0x41, 0, 0x41, 1, 0x10, 0, 0x1a, 0x0b]);
    let mut functions = vec![1, body.len() as u8];
    functions.extend(body);
    section(&mut m, 10, &functions);
    m
}

fn stub() -> Plugin {
    Plugin {
        program: engine::Program::new(&grow(&[])).unwrap(),
        services: Arc::new(services()),
        slots: Semaphore::new(PARALLEL as usize),
        health: Mutex::default(),
        sources: OnceLock::new(),
        buffer: 500,
    }
}

#[tokio::test(start_paused = true)]
async fn reconnects_wait_for_the_same_plugin() {
    let p = stub();
    let occupied = p.slots.acquire_many(PARALLEL).await.unwrap();
    let call = || p.invoke("load", Vec::new(), |_| Ok(Ok(())));
    let pending = futures_util::future::join_all((0..25).map(|_| call()));
    let release = async {
        tokio::task::yield_now().await;
        drop(occupied);
    };
    let (results, ()) = tokio::join!(biased; pending, release);
    assert!(results.into_iter().all(|result| result.is_ok()));

    let _occupied = p.slots.acquire_many(PARALLEL).await.unwrap();
    let start = Instant::now();
    assert_eq!(call().await.unwrap_err().reason, Some(Reason::Network));
    assert_eq!(start.elapsed(), DEADLINE);
    assert_eq!(p.health.lock().unwrap().failures, 0);
}

#[tokio::test(start_paused = true)]
async fn slow_site_does_not_suspend_a_plugin() {
    let p = stub();
    for _ in 0..6 {
        let start = Instant::now();
        let deadline = start + DEADLINE;
        for _ in 0..2 {
            let reply = net::receive(deadline, std::future::pending())
                .await
                .unwrap();
            assert_eq!(reply, (-1, Vec::new()));
        }
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        let failure = net::receive(deadline, std::future::pending())
            .await
            .unwrap_err();
        assert_eq!(start.elapsed(), DEADLINE);
        let error = p
            .invoke::<()>("load", Vec::new(), |_| Err(failure))
            .await
            .unwrap_err();
        assert_eq!(error.reason, Some(Reason::Network));
    }
    assert_eq!(p.health.lock().unwrap().failures, 0);
    p.invoke("load", Vec::new(), |_| Ok(Ok(()))).await.unwrap();
}

#[tokio::test]
async fn store_limits_and_traps() {
    for (code, valid) in [
        // If grow returns −1, the witness stops. 128 pages require more than one slice.
        (
            &[
                0x41, 0x80, 1, 0x40, 0, 0x41, 0x7f, 0x46, 0x04, 0x40, 0, 0x0b,
            ][..],
            true,
        ),
        (
            &[
                0x41, 0x80, 2, 0x40, 0, 0x41, 0x7f, 0x46, 0x04, 0x40, 0, 0x0b,
            ],
            false,
        ),
        (
            &[
                0xd0, 0x70, 0x41, 1, 0xfc, 15, 0, 0x41, 0x7f, 0x46, 0x04, 0x40, 0, 0x0b,
            ],
            true,
        ),
        (
            &[
                0xd0, 0x70, 0x41, 0x80, 0x20, 0xfc, 15, 0, 0x41, 0x7f, 0x46, 0x04, 0x40, 0, 0x0b,
            ],
            false,
        ),
        (&[0x10, 1], false),
        (&[0], false),
        (&[0x03, 0x40, 0x0c, 0, 0x0b], false),
    ] {
        let p = engine::Program::new(&grow(code)).expect("witness module");
        let call = p.call(None, "load", vec![], Instant::now() + DEADLINE);
        let value = tokio::time::timeout(DEADLINE, call).await.expect("fuel");
        assert_eq!(value.is_ok(), valid, "{code:?}");
    }
    assert!(engine::Program::new(b"invalid").is_err());
    assert!(engine::Program::new(&vec![0; MAX_FILE + 1]).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "example module and fake bench site on radio.test"]
async fn example() {
    let client = http::Client::new(
        crate::tls_roots().unwrap(),
        http::Config {
            allowed_hosts: vec!["radio.test".into()],
            ..Default::default()
        },
    );
    let wasm = std::fs::read("/plugins/example_source.wasm").unwrap();
    let plugin = Plugin::new(&wasm, client, &json!({}), 500).await.unwrap();
    let Some(Item::Result(LoadResult::Search(found))) = plugin
        .load(&Reference::new("exsearch:Signal"))
        .await
        .unwrap()
    else {
        panic!("search")
    };
    assert_eq!(found.len(), 2);
    let Some(Item::Result(LoadResult::Track(single))) = plugin
        .load(&Reference::new(found[0].info.uri.clone().unwrap()))
        .await
        .unwrap()
    else {
        panic!("title")
    };
    assert_eq!(single, found[0]);
    let encoded = single.encode().unwrap();
    let track = plugin
        .decode(Track::decode(&encoded).unwrap(), &encoded)
        .unwrap();
    let (on, _guard) = Playback::new(tokio::runtime::Handle::current());
    let reader = tokio::task::block_in_place(|| plugin.open(&track, &on)).unwrap();
    assert_eq!(reader.format().sample_rate, 48000);
}

#[tokio::test]
#[ignore = "isolated bench modules and fake site on radio.test"]
async fn fixtures() {
    let client = http::Client::new(
        crate::tls_roots().unwrap(),
        http::Config {
            allowed_hosts: vec!["radio.test".into()],
            ..Default::default()
        },
    );
    let bad = std::fs::read("/plugins/trap.wasm").unwrap();
    let modules = json!({"fixture":{"own":true}, "other":{"secret":"not-for-fixture"}});
    assert!(
        Plugin::new(&bad, client.clone(), &modules, 500)
            .await
            .is_err()
    );
    let wasm = std::fs::read("/plugins/fixtures.wasm").unwrap();
    let plugin = Plugin::new(&wasm, client, &modules, 500).await.unwrap();
    for (report, status) in [(false, -1), (true, 413)] {
        let query = json!({"url":"http://radio.test:18089/large","reportSize":report});
        let reply = plugin
            .services
            .http(query.to_string().as_bytes(), Instant::now() + DEADLINE)
            .await
            .unwrap();
        assert_eq!(reply, (status, vec![]));
    }
    let error = wire::failure("too_large").unwrap();
    assert_eq!(error.reason, Some(Reason::Changed));
    assert!(error.message.contains("1 MiB"));
    for case in [
        "loop",
        "memory",
        "list",
        "large-output",
        "log",
        "long-log",
        "direct",
        "domain",
        "trap",
        "internal",
        "outside",
        "large",
        "too-many",
    ] {
        let id = Reference::new(format!("fixture:{case}"));
        assert!(plugin.load(&id).await.is_err(), "{case}");
        assert!(plugin.load(&Reference::new("fixture:config")).await.is_ok());
    }
    let Err(e) = plugin.load(&Reference::new("fixture:slow")).await else {
        panic!("timeout")
    };
    assert_eq!(e.reason, Some(Reason::Network));
    assert_eq!(plugin.health.lock().unwrap().failures, 0);
    for _ in 0..6 {
        let Err(e) = plugin.load(&Reference::new("fixture:missing")).await else {
            panic!("missing")
        };
        assert_eq!(e.reason, Some(Reason::Missing));
    }
    for case in ["cache", "catalogue", "pages"] {
        let id = Reference::new(format!("fixture:{case}"));
        assert!(plugin.load(&id).await.is_ok());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "HLS example module and fake site on radio.test"]
async fn example_hls() {
    let client = http::Client::new(
        crate::tls_roots().unwrap(),
        http::Config {
            allowed_hosts: vec!["radio.test".into()],
            ..Default::default()
        },
    );
    let wasm = std::fs::read("/plugins/example_source.wasm").unwrap();
    let plugin = Plugin::new(&wasm, client.clone(), &json!({}), 500)
        .await
        .unwrap();
    let mut registry = Sources::new(client, Default::default()).unwrap();
    registry.plugins.push(Box::new(plugin.clone()));
    let registry =
        lavasrc::with_providers(registry, &json!({"providers":["exsearch:Miroir"]})).unwrap();
    plugin.bind(&registry).unwrap();
    let LoadResult::Search(found) = registry.load("exsearch:USAT22204901").await.unwrap() else {
        panic!("HLS")
    };
    let (on, _guard) = Playback::new(tokio::runtime::Handle::current());
    tokio::task::block_in_place(|| {
        let decode = |key: &str| -> Outcome<Vec<f32>> {
            let mut t = found[0].clone();
            t.source_data = key.as_bytes().to_vec();
            let mut reader = registry.open(&t, &on)?;
            let mut pcm = vec![];
            while let Some(block) = reader.next_block()? {
                let media::Block::F32(samples) = block else {
                    panic!("AAC")
                };
                pcm.extend_from_slice(samples);
                assert!(pcm.len() < 1_100_000);
            }
            Ok(pcm)
        };
        let full = decode("hls").unwrap();
        assert!(full.len() >= 1_056_000 && full.iter().any(|s| s.abs() > 0.01));
        assert!(full == decode("cut").unwrap());
        assert_eq!(
            decode("encrypted").unwrap_err().message,
            "Encrypted HLS playlists are not supported."
        );
        for key in ["variant", "outside", "internal"] {
            assert_eq!(
                decode(key).unwrap_err().reason,
                Some(Reason::Denied),
                "{key}"
            );
        }
        assert_eq!(decode("mirror").unwrap_err().reason, Some(Reason::Missing));
    });
}
