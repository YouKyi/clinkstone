use futures_util::future::BoxFuture;
use sources::{Config, Item, LoadResult, Reference, Source, Sources, Track, http, tls_roots};
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;
use track::{TrackError, TrackInfo};

struct Lookup {
    log: Arc<Mutex<Vec<String>>>,
    name: &'static str,
}
impl Source for Lookup {
    fn name(&self) -> &str {
        self.name
    }
    fn open(
        &self,
        track: &Track,
        _on: &sources::Playback,
    ) -> Result<Box<dyn media::Reader>, TrackError> {
        assert_eq!(track.source_data, [0, 0xff, 3]);
        Err(TrackError::new(track::Severity::Common, self.name))
    }
    fn load<'a>(&'a self, r: &'a Reference) -> BoxFuture<'a, Result<Option<Item>, TrackError>> {
        Box::pin(async move {
            self.log.lock().expect("journal").push(self.name.into());
            Ok(match r.identifier.as_str() {
                "stop" => Some(Item::Result(LoadResult::Empty)),
                "start" if self.name == "plugin" => Some(Item::Reference(Reference::new("stop"))),
                "known" => Some(Item::Reference(Reference {
                    identifier: "http://127.0.0.1/list".into(),
                    title: None,
                    probe_info: Some("m3u|hls-inner"),
                })),
                "playlist" => Some(Item::Result(LoadResult::Playlist {
                    name: "empty".into(),
                    selected_track: -1,
                    plugin_info: serde_json::json!({}),
                    tracks: vec![],
                })),
                _ => None,
            })
        })
    }
}
fn manager(config: Config) -> Sources {
    Sources::new(
        http::Client::new(tls_roots().expect("certificates"), Default::default()),
        config,
    )
    .expect("sources")
}
#[tokio::test]
async fn order_stop_and_container() {
    let (on, _guard) = sources::Playback::new(tokio::runtime::Handle::current());
    let mut m = manager(Default::default());
    let log = Arc::new(Mutex::new(Vec::new()));
    m.builtins.push(Box::new(Lookup {
        log: log.clone(),
        name: "builtin",
    }));
    m.plugins.push(Box::new(Lookup {
        log: log.clone(),
        name: "plugin",
    }));
    assert_eq!(m.load("start").await, Ok(LoadResult::Empty));
    assert_eq!(
        *log.lock().expect("order"),
        ["builtin", "plugin", "builtin"]
    );
    log.lock().expect("clear").clear();
    let Ok(LoadResult::Track(t)) = m.load("known").await else {
        panic!("HLS reference")
    };
    assert_eq!(*log.lock().expect("order"), ["builtin"]);
    assert_eq!(
        t.probe_info().expect("probe").as_deref(),
        Some("m3u|hls-inner")
    );
    assert_eq!(t.info.title, "Unknown title");
    let mut plugin = t.clone();
    plugin.source_name = "plugin".into();
    plugin.source_data = vec![0, 0xff, 3];
    plugin.position = 345;
    let encoded = plugin.encode().expect("encoding");
    let track = m.decode(&encoded).expect("plugin");
    assert_eq!(track, plugin);
    assert_eq!(
        m.open(&track, &on).err().expect("opening by name").message,
        "plugin"
    );
    let disabled = manager(Config {
        http: false,
        ..Default::default()
    });
    for track in [track, t, local("absent")] {
        assert_eq!(
            disabled.decode(&track.encode().expect("encoding")),
            Err(track::CodecError::MissingSource)
        );
        assert_eq!(
            disabled.open(&track, &on).err().expect("disabled").causes,
            [track::CodecError::MissingSource.to_string()]
        );
    }
    assert!(matches!(
        m.load("playlist").await,
        Ok(LoadResult::Playlist {
            selected_track: -1,
            ..
        })
    ));
    assert_eq!(m.load(" stop").await, Ok(LoadResult::Empty));
}

fn local(id: &str) -> Track {
    Track {
        source_name: "local".into(),
        source_data: Track::probe_data("wav").expect("probe"),
        position: 0,
        info: TrackInfo {
            identifier: id.into(),
            uri: Some(id.into()),
            title: "".into(),
            author: "".into(),
            length: 0,
            is_stream: false,
            artwork_url: None,
            isrc: None,
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn net_106_113_local_lists_and_reopen() {
    let internal = TcpListener::bind("127.0.0.1:0").await.expect("witness");
    let id = format!("http://{}/a", internal.local_addr().expect("address"));
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sources")
        .join(format!("files-{}", std::process::id()));
    fs::create_dir_all(&root).expect("fixtures");
    let root = root.canonicalize().expect("absolute path");
    let sources = manager(Config {
        local_root: Some(root.clone()),
        ..Default::default()
    });
    let file = root.join("list");
    let name = file.to_str().expect("path");
    for content in [
        id.clone(),
        format!("[Playlist]\nFile1={id}"),
        format!("#EXTM3U\n{id}"),
    ] {
        fs::write(&file, content).expect("file");
        let err = sources.load(name).await.expect_err("rejection");
        assert!(err.causes[0].ends_with("Connecting to the URL failed."));
    }
    fs::write(
        &file,
        format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=0\n{id}"),
    )
    .expect("HLS");
    let Ok(LoadResult::Track(t)) = sources.load(name).await else {
        panic!("HLS without a request")
    };
    let (on, _guard) = sources::Playback::new(tokio::runtime::Handle::current());
    assert!(tokio::task::block_in_place(|| sources.open(&t, &on)).is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(40), internal.accept())
            .await
            .is_err()
    );
    let link = root.join("link");
    let link_id = link.to_str().expect("link");
    let _ = fs::remove_file(&link);
    symlink("list", &link).expect("internal link");
    assert!(matches!(
        sources.load(link_id).await,
        Ok(LoadResult::Track(_))
    ));
    fs::remove_file(&link).expect("replacement");
    symlink(&file, &link).expect("internal absolute link");
    assert!(matches!(
        sources.load(link_id).await,
        Ok(LoadResult::Track(_))
    ));
    fs::remove_file(&link).expect("replacement");
    symlink("/etc/hostname", &link).expect("external link");
    assert_eq!(sources.load(link_id).await, Ok(LoadResult::Empty));
    for path in [link_id, "/etc/hostname", "/work/../etc/hostname"] {
        assert!(sources.open(&local(path), &on).is_err());
    }
    fs::remove_file(&file).expect("removal");
    let error = sources.open(&local(name), &on).err().expect("gone");
    assert_eq!(error.message, sources::PLAY_MESSAGE);
    fs::remove_file(link).expect("link");
    fs::remove_dir(root).expect("directory");
}
