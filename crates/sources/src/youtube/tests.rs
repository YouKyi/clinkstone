use super::*;

#[test]
fn profiles_and_defaults() {
    let data = Data::read(None).expect("embedded data");
    let profiles = Options::default().profiles();
    assert_eq!(
        profiles.iter().map(|p| p.name).collect::<Vec<_>>(),
        ["MUSIC", "ANDROID_VR", "WEB", "WEBEMBEDDED"]
    );
    assert_eq!(data.clients["MUSIC"].id(), "WEB_REMIX");
    assert_eq!(data.clients["WEBEMBEDDED"].id(), "WEB_EMBEDDED_PLAYER");
}

#[test]
fn format_order_and_bounds() {
    let api = Data::read(None).expect("data").api;
    let item = |tag, mime, bitrate| {
        json!({"itag":tag,"mimeType":mime,"bitrate":bitrate,
        "url":"https://r1.googlevideo.com/videoplayback?itag=251","contentLength":"10000"})
    };
    let opus = item(251, "audio/webm; codecs=\"opus\"", 160);
    let aac = item(140, "audio/mp4; codecs=\"mp4a.40.2\"", 300);
    let mut drc = item(250, "audio/webm; codecs=\"opus\"", 180);
    drc["isDrc"] = json!(true);
    let mut surround = item(252, "audio/webm; codecs=\"opus\"", 240);
    surround["audioChannels"] = json!(6);
    let mut dubbed = item(253, "audio/webm; codecs=\"opus\"", 250);
    dubbed["audioTrack"] = json!({"audioIsDefault":false});
    for (first, second, expected) in [
        (&aac, &opus, 251),
        (&opus, &aac, 251),
        (&opus, &drc, 251),
        (&drc, &opus, 250),
        (&opus, &surround, 251),
        (&surround, &opus, 252),
        (&dubbed, &aac, 140),
    ] {
        let v = json!({"streamingData":{"formats":[first],"adaptiveFormats":[second]}});
        let f = format::choose(&api, &v, None, false)
            .expect("format")
            .expect("audio");
        assert_eq!(f.itag, expected);
    }
    let mut v = json!({"streamingData":{"formats":[opus]}});
    v["streamingData"]["formats"][0]["contentLength"] = Value::Null;
    assert!(
        matches!(format::choose(&api,&v,None,false),Err(e) if e.message=="No supported audio streams available, available types: ")
    );
    v["videoDetails"] = json!({"isLive":true});
    assert!(matches!(format::choose(&api, &v, None, false), Ok(Some(_))));
    for url in [
        "http://rr.googlevideo.com/",
        "https://googlevideo.com.invalid/",
        "https://127.0.0.1/",
        "https://a@rr.googlevideo.com/",
        "https://rr.googlevideo.com:8443/",
        "https://rr.googlevideo.com/#part",
    ] {
        assert!(format::media_url(url).is_err());
    }
}

#[test]
fn malformed_responses() {
    let api = Data::read(None).expect("data").api;
    let video = "0123456789A";
    let seed=json!({
        "videoDetails":{"videoId":video,"title":"été","lengthSeconds":"5"},
        "playabilityStatus":{"status":"OK"},
        "streamingData":{"formats":[{"itag":18,"mimeType":"video/mp4; codecs=\"mp4a.40.2\"","url":"https://rr.googlevideo.com/"}]},
        "contents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[{"compactVideoRenderer":{"videoId":video,"lengthText":{"simpleText":"0:05"}}}]}}]}},
        "alerts":[{"alertRenderer":{"type":"ERROR","text":{"simpleText":"end"}}}]
    }).to_string();
    let mut bytes = seed.into_bytes();
    let mut valid = 0;
    for i in 0..bytes.len() {
        let saved = bytes[i];
        for byte in [b'0', b'"', b'{', 0xff] {
            bytes[i] = byte;
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                valid += 1;
                let _ = metadata::status(&v["playabilityStatus"], false);
                let _ = format::choose(&api, &v, None, false);
                for client in config::NAMES {
                    let x = Extract { client, art: true };
                    let _ = x.video(&v, video);
                    let _ = x.search(&v);
                    let _ = x.mix(&v, video);
                    let _ = x.title(&v);
                    let _ = x.page(&v, i % 2 == 0, &mut Vec::new());
                }
            }
        }
        bytes[i] = saved;
    }
    assert!(valid > 300);
    println!(
        "{} JSON mutations, {valid} of them syntactically valid",
        bytes.len() * 4
    );
}

#[tokio::test]
async fn disabled_and_ineligible_clients() {
    let client = Client::new(crate::tls_roots().expect("CA"), http::Config::default());
    let off = new(
        client.clone(),
        Options {
            enabled: false,
            ..Default::default()
        },
    )
    .await
    .expect("source");
    assert!(!off.enabled());
    assert_eq!(
        off.get_config(Account::Tv)
            .await
            .expect_err("disabled")
            .status,
        400
    );
    assert!(matches!(
        off.load(&Reference::new("0123456789A")).await,
        Ok(None)
    ));
    let opts=serde_json::from_value(json!({"clients":["unknown","TV","ANDROID","ANDROID"],"clientOptions":{"ANDROID":{"videoLoading":false}}})).expect("options");
    let source = new(client, opts).await.expect("clients");
    assert_eq!(source.metrics().as_array().expect("list").len(), 3);
    let res = source.load(&Reference::new("0123456789A")).await;
    assert!(
        matches!(res,Err(e) if e.message.matches("Client [ANDROID] failed: Video loading is disabled for this client").count()==2)
    );
    assert_eq!(source.metrics()[1]["denied"], 1);
    assert_eq!(source.metrics()[2]["denied"], 1);
}

#[tokio::test]
async fn cache_limits_and_identity() {
    let source = new(
        Client::new(crate::tls_roots().expect("CA"), http::Config::default()),
        Options::default(),
    )
    .await
    .expect("source");
    let session = source.session();
    let p = &session.profiles[1];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let remember = |id: &str, query: &str| {
        let v = json!({"playabilityStatus":{"status":"OK"},"streamingData":{"adaptiveFormats":[
            {"itag":251,"url":format!("https://rr.googlevideo.com/audio?{query}"),"contentLength":5000,"mimeType":"audio/webm; codecs=opus"}
        ]}});
        session.remember(p, id, &v, 0)
    };
    let id = "0123456789A";
    for q in [
        "x=1".to_string(),
        format!("expire={}", now + 20),
        format!("expire={}&pot=abc", now + 300),
    ] {
        remember(id, &q);
        assert!(session.cached(p, id, None).is_none());
    }
    let valid = format!("expire={}", now + 300);
    remember(id, &valid);
    assert!(
        session
            .cached(p, id, Some(&json!({"vr-oauth-token":"test"})))
            .is_none()
    );
    assert!(session.cached(p, id, None).is_some());
    assert!(session.cached(p, id, None).is_some());
    for i in 0..64 {
        remember(&format!("{i:011}"), &valid);
    }
    assert!(session.cached(p, id, None).is_none());
    assert!(session.cached(p, "00000000063", None).is_some());
    session.auth.revision.fetch_add(1, Ordering::SeqCst);
    assert!(session.cached(p, "00000000063", None).is_none());
}

#[test]
fn playability() {
    let retry = json!({"status":"UNPLAYABLE","reason":"Playback on other websites has been disabled by the video owner"});
    assert_eq!(metadata::status(&retry, false), Ok(true));
    assert!(metadata::status(&retry, true).is_err());
    let detail = json!({"status":"CONTENT_CHECK_REQUIRED","errorScreen":{"playerErrorMessageRenderer":{"subreason":{"runs":[{"text":"a"},{"text":"b"}]}}}});
    assert_eq!(
        metadata::status(&detail, false)
            .expect_err("rejection")
            .message,
        "a\nb"
    );
    let private = json!({"status":"LOGIN_REQUIRED","reason":"This video is private"});
    assert_eq!(
        metadata::status(&private, false)
            .expect_err("private video")
            .message,
        PRIVATE
    );
}

#[tokio::test]
async fn existing_config_and_direct_playback() {
    let opts = serde_json::from_value(json!({
        "clients": config::NAMES,
        "remoteCipher":{"url":"https://example.invalid/"},
        "oauth":{"enabled":true, "tv":{}, "vr":{"refreshToken":"unused"}}
    }))
    .expect("configuration");
    let y = new(
        Client::new(crate::tls_roots().expect("CA"), Default::default()),
        opts,
    )
    .await
    .expect("startup without an account");
    assert!(y.session().options.remote_cipher.is_none());
    for account in [Account::Vr, Account::Tv] {
        assert!(y.device_prompt(account).await.expect("guest").is_none());
        assert_eq!(
            y.get_config(account).await.expect("account"),
            json!({"refreshToken":null})
        );
    }
    let s = y.session();
    assert_eq!(
        s.profiles
            .iter()
            .filter(|p| p.playable())
            .map(|p| p.name)
            .collect::<Vec<_>>(),
        [
            "ANDROID",
            "ANDROID_MUSIC",
            "ANDROID_VR",
            "IOS",
            "IOS_PRODUCER",
            "TV_SAMSUNG"
        ]
    );
}

#[test]
fn backup_profiles_come_last_and_only_play_videos() {
    let names = |clients: &[&str], playback| {
        let clients: Vec<String> = clients.iter().map(|s| s.to_string()).collect();
        Options {
            client_options: clients
                .iter()
                .map(|n| {
                    let options = ClientOptions {
                        playback,
                        ..Default::default()
                    };
                    (n.clone(), options)
                })
                .collect(),
            clients: Some(clients),
            backup_clients: BACKUP.iter().map(ToString::to_string).collect(),
            ..Default::default()
        }
        .profiles()
    };
    let list = names(&["ANDROID_VR", "IOS"], true);
    let order: Vec<_> = list.iter().map(|p| p.name).collect();
    assert_eq!(order, ["ANDROID_VR", "IOS", "IOS_PRODUCER", "TV_SAMSUNG"]);
    for backup in &list[2..] {
        assert!(backup.playable() && backup.accepts("0123456789A"));
        for raw in [
            "ytsearch:a",
            "ytmsearch:a",
            "https://youtu.be/0123456789A?list=PL0",
        ] {
            assert!(!backup.accepts(raw), "{raw}");
        }
    }
    assert_eq!(names(&["IOS_PRODUCER", "IOS"], true).len(), 3);
    assert_eq!(names(&["IOS", "WEB"], false).len(), 2);
    assert_eq!(names(&["MUSIC"], true).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn refusal_order_and_single_probe() {
    let source = new(
        Client::new(crate::tls_roots().expect("CA"), http::Config::default()),
        Options {
            clients: Some(
                ["WEB", "ANDROID_VR", "IOS", "ANDROID"]
                    .map(str::to_owned)
                    .into(),
            ),
            ..Default::default()
        },
    )
    .await
    .expect("source");
    let session = source.session();
    let vr = &session.profiles[1].availability;
    let ios = &session.profiles[2].availability;
    let android = &session.profiles[3].availability;
    let video = Some("0123456789A");
    assert_eq!(session.video_profiles(video), [1, 2, 3, 0]);
    vr.refused();
    assert_eq!(session.video_profiles(video), [2, 3, 1, 0]);
    assert_eq!(session.video_profiles(None), [2, 3, 1]);
    android.refused();
    assert_eq!(session.video_profiles(None), [2, 1, 3]);
    ios.refused();
    assert_eq!(session.video_profiles(None), [1, 2, 3]);
    ios.ready();
    tokio::time::advance(Duration::from_secs(599)).await;
    assert_eq!(session.video_profiles(None), [2, 1, 3]);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(session.video_profiles(None), [1, 2, 3]);
    let first = vr.probe().expect("first attempt");
    assert!(vr.probe().is_err());
    drop(first);
    let next = vr.probe().expect("cancellation");
    vr.ready();
    assert!(vr.probe().expect("back in service").is_none());
    drop(next);
}

#[tokio::test]
async fn busy_profile_is_tried_if_the_other_fails() {
    let options = serde_json::from_value(json!({
        "clients":["ANDROID_VR","IOS"],
        "clientOptions":{"ANDROID_VR":{"videoLoading":false},"IOS":{"videoLoading":false}}
    }))
    .expect("options");
    let source = new(
        Client::new(crate::tls_roots().expect("CA"), Default::default()),
        options,
    )
    .await
    .expect("source");
    let session = source.session();
    for p in session.profiles.iter() {
        p.availability.refused();
    }
    let _busy = session.profiles[0]
        .availability
        .probe()
        .expect("first attempt");
    let error = source
        .load(&Reference::new("0123456789A"))
        .await
        .err()
        .expect("two rejections");
    assert!(
        error.message.find("[ANDROID_VR]").expect("VR") < error.message.find("[IOS]").expect("IOS")
    );
    assert_eq!(source.metrics()[0]["denied"], 1);
    assert_eq!(source.metrics()[1]["denied"], 1);
}

#[test]
fn metadata_renderers() {
    let x = Extract {
        client: "ANDROID_VR",
        art: true,
    };
    let id = "0123456789A";
    let v = json!({"videoDetails":{"videoId":id,"title":{"runs":[{"text":"Local version"}]},"author":""},
                  "microformat":{"playerMicroformatRenderer":{"title":{"simpleText":"Autre"},"ownerChannelName":"Auteur"}}});
    let t = x.video(&v, id).expect("video");
    assert_eq!(t.info.title, "Local version");
    assert_eq!(t.info.author, "Auteur");
    assert_eq!(
        x.title(&json!({"header":{"pageHeaderRenderer":{"pageTitle":"Liste"}}}))
            .expect("title"),
        "Liste"
    );
    assert_eq!(
        x.title(&json!({"metadata":{"playlistMetadataRenderer":{"title":"Liste"}}}))
            .expect("title"),
        "Liste"
    );
}

/// A YouTube whose search answers after `delay`, and the number of searches it received.
async fn slow_search(delay: Duration) -> (YouTube, Arc<AtomicU64>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("site");
    let root = format!(
        "http://localhost:{}",
        listener.local_addr().expect("port").port()
    );
    let searches = Arc::new(AtomicU64::new(0));
    let seen = searches.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = vec![0; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                if buf[..n].starts_with(b"POST /search") {
                    seen.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(delay).await;
                }
                let body = json!({"contents":{"sectionListRenderer":{"contents":[
                    {"itemSectionRenderer":{"contents":[{"compactVideoRenderer":{
                        "videoId":"0123456789A",
                        "title":{"runs":[{"text":"Found"}]},
                        "longBylineText":{"runs":[{"text":"Author"}]},
                        "lengthText":{"runs":[{"text":"1:00"}]}
                    }}]}}
                ]}}})
                .to_string();
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    let source = new(
        Client::new(
            crate::tls_roots().expect("CA"),
            http::Config {
                allowed_hosts: vec!["localhost".into()],
                ..Default::default()
            },
        ),
        Options {
            clients: Some(["IOS", "ANDROID", "ANDROID_VR"].map(str::to_owned).into()),
            ..Default::default()
        },
    )
    .await
    .expect("source");
    {
        let mut session = source.0.write().expect("session");
        let api = &mut Arc::get_mut(&mut session).expect("alone").data.api;
        api.search = format!("{root}/search");
        api.visitor = format!("{root}/visitor");
    }
    (source, searches)
}

#[tokio::test]
async fn slow_searches_are_awaited_within_a_limit() {
    let late = async {
        let (source, searches) = slow_search(Duration::from_millis(3500)).await;
        let found = source.load(&Reference::new("ytsearch:music")).await;
        assert!(
            matches!(&found, Ok(Some(Item::Result(LoadResult::Search(t)))) if t[0].info.title == "Found"),
            "{:?}",
            found.err()
        );
        assert_eq!(searches.load(Ordering::Relaxed), 1);
    };
    let silent = async {
        let (source, searches) = slow_search(Duration::from_secs(60)).await;
        let start = Instant::now();
        let error = source
            .load(&Reference::new("ytsearch:music"))
            .await
            .err()
            .expect("silence");
        assert_eq!(error.reason, Some(Reason::Network));
        assert_eq!(searches.load(Ordering::Relaxed), 2);
        assert!(
            start.elapsed() < Duration::from_secs(14),
            "{:?}",
            start.elapsed()
        );
    };
    tokio::join!(late, silent);
}
