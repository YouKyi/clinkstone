//! A local server serves the input to the real HTTP client, then to detection and the player.
//! The container has no network: a redirect cannot leave the loopback.
use sources::{Config, LoadResult, Playback, Sources, http};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    net::{Shutdown, TcpListener},
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::runtime::Runtime;

const SEPARATOR: &[u8] = b"\n---\n";
static REPLIES: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());

fn serve(listener: TcpListener) {
    for socket in listener.incoming() {
        let Ok(mut socket) = socket else { continue };
        let _ = socket.set_read_timeout(Some(Duration::from_millis(100)));
        let mut head = Vec::new();
        let mut buf = [0; 4096];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            match socket.read(&mut buf) {
                Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        let reply = REPLIES.lock().expect("responses").pop_front();
        if let Some(reply) = reply {
            let _ = socket.write_all(&reply);
            let _ = socket.shutdown(Shutdown::Write);
        }
    }
}

struct State {
    runtime: Runtime,
    sources: Sources,
    url: String,
}

pub fn run(data: &[u8]) {
    static STATE: LazyLock<State> = LazyLock::new(|| {
        let listener = TcpListener::bind("127.0.0.1:0").expect("port local");
        let url = format!("http://{}/", listener.local_addr().expect("address"));
        std::thread::spawn(|| serve(listener));
        let client = http::Client::new(
            sources::tls_roots().expect("TLS roots"),
            http::Config {
                allowed_hosts: vec!["127.0.0.1".into()],
                timeouts: http::Timeouts::millis(200),
                ..http::Config::default()
            },
        );
        State {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("runtime"),
            sources: Sources::new(
                client,
                Config {
                    // The cache would return the response of a previous input.
                    coalesce: false,
                    ..Config::default()
                },
            )
            .expect("sources"),
            url,
        }
    });
    let State {
        runtime,
        sources,
        url,
    } = &*STATE;
    let mut replies = VecDeque::new();
    let mut rest = data;
    while replies.len() < 16 {
        let Some(at) = rest.windows(SEPARATOR.len()).position(|w| w == SEPARATOR) else {
            break;
        };
        replies.push_back(rest[..at].to_vec());
        rest = &rest[at + SEPARATOR.len()..];
    }
    replies.push_back(rest.to_vec());
    *REPLIES.lock().expect("responses") = replies;
    let Ok(LoadResult::Track(track)) = runtime.block_on(sources.load(url)) else {
        return;
    };
    let (on, stop) = Playback::new(runtime.handle().clone());
    // An HLS list can cause a thirty-second wait: the player always interrupts it.
    runtime.spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(stop);
    });
    if let Ok(mut reader) = sources.open(&track, &on) {
        for _ in 0..16 {
            if !matches!(reader.next_block(), Ok(Some(_))) {
                break;
            }
        }
    }
}
