use super::*;
use crate::Playback;
use media::{Block, Format, Reader};
use player::{Options, Player};
use std::{cell::OnceCell, io::Cursor};
use tokio::{net::TcpStream, runtime::Handle, sync::oneshot};

// Only the end of the thread closes this channel, even if the player is destroyed before it.
thread_local! {
    static EXIT: OnceCell<oneshot::Sender<()>> = const { OnceCell::new() };
}

struct Observed {
    reader: Box<dyn Reader>,
    entering: Option<oneshot::Sender<()>>,
}
impl Reader for Observed {
    fn format(&self) -> Format {
        self.reader.format()
    }
    fn seek(&mut self, ms: u64) -> Result<u64, TrackError> {
        self.reader.seek(ms)
    }
    fn next_block(&mut self) -> Result<Option<Block<'_>>, TrackError> {
        if let Some(tx) = self.entering.take() {
            let _ = tx.send(());
        }
        self.reader.next_block()
    }
}

fn wav(bytes: u32) -> Vec<u8> {
    let mut header = b"RIFF".to_vec();
    header.extend((36 + bytes).to_le_bytes());
    header.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xbb\0\0\0\xee\x02\0\x04\0\x10\0data");
    header.extend(bytes.to_le_bytes());
    header
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn radio_queries_the_directory_before_opening_the_stream() {
    use crate::{Item, Reference};
    use serde_json::json;

    const ID: &str = "9617a958-0601-11e8-ae97-52543be04c81";
    let audio = Site::new(|_, _| {
        let mut data = wav(3840);
        data.resize(44 + 3840, 0);
        reply(200, "Content-Type: audio/wav\r\n", &data)
    })
    .await;
    let port = audio.port;
    let directory = Site::new(move |i, _| {
        let entry = json!({
            "stationuuid": ID, "name": "Fip", "country": "France",
            "lastcheckok": 1, "codec": "MP3", "url": format!("http://radio-stream.test:{port}/stored")
        });
        let body = match i {
            0 | 1 => json!([entry]),
            2 => json!([]),
            3 => json!({"ok": true, "stationuuid": ID, "url": format!("http://radio-stream.test:{port}/new")}),
            4 => json!({"ok": true, "stationuuid": ID, "url": format!("http://radio-private.test:{port}/private")}),
            _ => return vec![],
        };
        normal(&body.to_string())
    })
    .await;
    let c = client(Config {
        source: "radio",
        allowed_hosts: vec!["radio-directory.test".into(), "radio-stream.test".into()],
        ..Default::default()
    });
    for host in [
        "radio-directory.test",
        "radio-stream.test",
        "radio-private.test",
    ] {
        c.0.dns
            .lock()
            .unwrap()
            .insert(host.into(), [vec!["127.0.0.1".parse().unwrap()]].into());
    }
    let api = format!("http://radio-directory.test:{}/json", directory.port);
    let source = crate::radio::at(c.clone(), 5000, &api);
    let search = Reference::new("radiosearch:fip&limit=1");
    let Some(Item::Result(LoadResult::Search(found))) = source.load(&search).await.unwrap() else {
        panic!("search result expected")
    };
    let by_id = Reference::new(format!("radio:{ID}"));
    let Some(Item::Result(LoadResult::Track(t))) = source.load(&by_id).await.unwrap() else {
        panic!("station expected")
    };
    assert_eq!(found.as_slice(), std::slice::from_ref(&t));
    let missing = Reference::new("radio:11111111-1234-1234-1234-123456789012");
    assert!(matches!(
        source.load(&missing).await.unwrap(),
        Some(Item::Result(LoadResult::Empty))
    ));
    assert!(audio.log().is_empty());
    assert_eq!(c.0.dns.lock().unwrap()["radio-stream.test"].len(), 1);
    let play = |track: &Track| {
        tokio::task::block_in_place(|| {
            let (on, _guard) = Playback::new(Handle::current());
            source.open(track, &on)?.next_block().map(|b| b.is_some())
        })
    };
    let mut saved = Track::decode(&t.encode().unwrap()).unwrap();
    saved.info.uri = None;
    assert!(play(&saved).unwrap());
    assert!(play(&t).is_err());
    assert!(play(&t).unwrap());

    let calls = directory.log();
    assert_eq!(calls.len(), 6);
    assert!(calls[0].1.starts_with("GET /json/stations/search?name=fip%26limit%3D1&order=clickcount&reverse=true&hidebroken=true&limit=40 "));
    assert!(
        calls[1]
            .1
            .starts_with(&format!("GET /json/stations/byuuid?uuids={ID} "))
    );
    let click = format!("GET /json/url/{ID} ");
    assert!(calls[3..].iter().all(|(_, r)| r.starts_with(&click)));
    let played = audio.log();
    assert_eq!(played.len(), 4);
    for ((_, request), path) in played.iter().zip(["new", "new", "stored", "stored"]) {
        assert!(request.starts_with(&format!("GET /{path} ")));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("user-agent: discord-audio-server/1.0")
        );
    }
}

fn other() -> player::Track {
    let info = fake_track("short", "http", "wav").info;
    player::Track::new(Arc::new(info), Options::default(), || {
        media::open("wav", Cursor::new(wav(0)))
    })
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Headers,
    Open,
    NextBlock,
    Seek,
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Stop,
    Replace,
    CancelNext,
    Destroy,
}

async fn accept(site: &TcpListener) -> TcpStream {
    let (mut socket, _) = site.accept().await.expect("connection");
    assert!(read_request(&mut socket).await.starts_with("GET "));
    socket
}

async fn closed(mut socket: TcpStream) {
    match socket.read(&mut [0]).await {
        Ok(0) => {}
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ) => {}
        other => panic!("connection still active {other:?}"),
    }
}

struct Pending {
    player: Player,
    exit: oneshot::Receiver<()>,
    socket: TcpStream,
}

async fn stall(site: &TcpListener, sources: Arc<Sources>, phase: Phase, next: bool) -> Pending {
    let url = format!("http://{}/slow", site.local_addr().expect("address"));
    let mut track = fake_track(&url, "http", "wav");
    track.info.is_stream = false;
    track.info.length = 20_000;
    let (on, guard) = Playback::new(Handle::current());
    let (finished, exit) = oneshot::channel();
    let (entered, reading) = oneshot::channel();
    let options = Options {
        position: if matches!(phase, Phase::Seek) {
            10_000
        } else {
            0
        },
        ..Options::default()
    };
    let track = player::Track::new(Arc::new(track.info.clone()), options, move || {
        EXIT.with(|cell| assert!(cell.set(finished).is_ok()));
        Ok(Box::new(Observed {
            reader: sources.open(&track, &on)?,
            entering: Some(entered),
        }))
    })
    .with_guard(guard);
    let player = Player::new(Default::default()).expect("player");
    if next {
        player.play(other()).expect("current");
        player.set_next(Some(track)).expect("next");
    } else {
        player.play(track).expect("playback");
    }

    let mut socket = accept(site).await;
    if !matches!(phase, Phase::Headers) {
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4000044\r\n\r\n")
            .await
            .expect("response");
        if matches!(phase, Phase::Open) {
            // The jump over JUNK proves that the thread has entered media::open.
            socket
                .write_all(b"RIFF$\x09=\0WAVEJUNK\x40\x42\x0f\0")
                .await
                .expect("header");
        } else {
            socket.write_all(&wav(4_000_000)).await.expect("header");
            reading.await.expect("entering next_block");
        }
        if matches!(phase, Phase::Open | Phase::Seek) {
            closed(socket).await;
            (socket, _) = site.accept().await.expect("new producer");
            let start = if matches!(phase, Phase::Open) {
                1_000_020
            } else {
                1_920_044
            };
            let request = read_request(&mut socket).await.to_ascii_lowercase();
            assert!(
                request.contains(&format!("range: bytes={start}-\r\n")),
                "{request}"
            );
            let reply = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-4000043/4000044\r\nContent-Length: {}\r\n\r\n",
                4_000_044 - start
            );
            socket
                .write_all(reply.as_bytes())
                .await
                .expect("partial response");
        }
    }
    Pending {
        player,
        exit,
        socket,
    }
}

impl Pending {
    async fn interrupt(self, action: Action) {
        let Self {
            player,
            mut exit,
            socket,
        } = self;
        assert_eq!(exit.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        assert_eq!(
            socket
                .try_read(&mut [0])
                .expect_err("open connection")
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let start = Instant::now();
        match action {
            Action::Stop => player.stop(),
            Action::Replace => player.play(other()).expect("replacement"),
            Action::CancelNext => player.set_next(None).expect("cancellation"),
            Action::Destroy => drop(player),
        }
        timeout(Duration::from_secs(1), async {
            exit.await.expect_err("end of the thread");
            closed(socket).await;
        })
        .await
        .expect("the thread or the connection survived the stop");
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}

async fn setup() -> (TcpListener, Arc<Sources>) {
    let site = TcpListener::bind("127.0.0.1:0").await.expect("site");
    let sources = manager(client(Config {
        allowed_hosts: vec!["127.0.0.1".into()],
        timeouts: Timeouts::millis(30_000),
        ..Default::default()
    }));
    (site, Arc::new(sources))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_track_ends_thread_and_connection() {
    let (site, sources) = setup().await;
    for phase in [Phase::Headers, Phase::Open, Phase::NextBlock, Phase::Seek] {
        for action in [
            Action::Stop,
            Action::Replace,
            Action::CancelNext,
            Action::Destroy,
        ] {
            let pending = timeout(
                Duration::from_secs(3),
                stall(
                    &site,
                    sources.clone(),
                    phase,
                    matches!(action, Action::CancelNext),
                ),
            )
            .await
            .expect("entering playback");
            let start = Instant::now();
            pending.interrupt(action).await;
            eprintln!("{phase:?} {action:?} {:?}", start.elapsed());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forty_stalled_opens_leave_detection_and_playback_available() {
    let (site, sources) = setup().await;
    let mut pending = Vec::new();
    for _ in 0..40 {
        pending.push(
            timeout(
                Duration::from_secs(3),
                stall(&site, sources.clone(), Phase::Open, false),
            )
            .await
            .expect("concurrent open"),
        );
    }
    let url = format!("http://{}/fast.wav", site.local_addr().expect("address"));
    let serve = async {
        let mut data = wav(3840);
        data.resize(44 + 3840, 0);
        for _ in 0..2 {
            accept(&site)
                .await
                .write_all(&reply(200, "", &data))
                .await
                .expect("WAV");
        }
    };
    let listen = async {
        let LoadResult::Track(track) = sources.load(&url).await.expect("load") else {
            panic!("track expected")
        };
        let player = Player::new(Default::default()).expect("player");
        let (on, guard) = Playback::new(Handle::current());
        let info = Arc::new(track.info.clone());
        let fast = player::Track::new(info, Options::default(), move || sources.open(&track, &on));
        player.play(fast.with_guard(guard)).expect("open");
        while player.status().buffered == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    timeout(Duration::from_secs(3), async {
        tokio::join!(serve, listen);
    })
    .await
    .expect("ordinary loading and playback");
    for track in pending {
        track.interrupt(Action::Stop).await;
    }
}
