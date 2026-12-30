//! `rest` and `yaml` targets. The server has no library: `fuzz/` compiles this binary
//! under their name, and `fuzz_target!` replaces `main` there.
use crate::{App, api, config::Config, logging, ws};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use std::{net::SocketAddr, sync::Arc, sync::LazyLock, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    runtime::Runtime,
    time::timeout,
};

const REST: &str = "
lavalink.server:
  password: fixture
  sources: {youtube: false, bandcamp: false, soundcloud: false, twitch: false, vimeo: false, http: true}
  ratelimit: {ipBlocks: [10.0.0.0/24], strategy: RotateOnBan}
logging.request: {enabled: true, includeClientInfo: true, includeHeaders: true, includeQueryString: true, includePayload: true}
";

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    lvrs_fuzz::guard(|| match env!("CARGO_BIN_NAME") {
        "yaml" => yaml(&String::from_utf8_lossy(data)),
        _ => rest(data),
    })
});

fn yaml(text: &str) {
    let env = [("LAVALINK_SERVER_PASSWORD".into(), "fixture".into())].into();
    let _ = Config::parse(text, &env);
}

/// First line: method and path, `$S` standing for the session. The rest is the body.
fn rest(data: &[u8]) {
    static STATE: LazyLock<(Runtime, Arc<App>)> = LazyLock::new(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        let config = Config::parse(REST, &Default::default()).expect("configuration");
        // The log stays open until the end of the process.
        std::mem::forget(logging::install(&config).expect("journal"));
        let app = runtime.block_on(App::new(config)).expect("application");
        (runtime, Arc::new(app))
    });
    let (runtime, app) = &*STATE;
    let split = data.iter().position(|&b| b == b'\n').unwrap_or(data.len());
    let (line, body) = data.split_at(split);
    let body = body.get(1..).unwrap_or_default();
    runtime.block_on(async {
        let id = ws::fuzz::open(&app.sessions);
        let line = String::from_utf8_lossy(line).replace("$S", &id);
        let head = format!(
            "{line} HTTP/1.1\r\nhost: a\r\nauthorization: fixture\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        let (mut client, server) = tokio::io::duplex(1 << 16);
        let seat = Arc::<crate::seats::Seat>::default();
        let remote = SocketAddr::from(([127, 0, 0, 1], 1));
        let service =
            service_fn(|req| api::handle(app.clone(), remote, seat.clone(), req));
        let server = http1::Builder::new()
            .max_buf_size(crate::MAX_HEADERS)
            .serve_connection(TokioIo::new(server), service)
            .with_upgrades();
        let exchange = async {
            let _ = client.write_all(head.as_bytes()).await;
            let _ = client.write_all(body).await;
            let _ = client.shutdown().await;
            let _ = client.read_to_end(&mut Vec::new()).await;
        };
        let _ = timeout(Duration::from_secs(5), async { tokio::join!(server, exchange) }).await;
        ws::fuzz::close(&app.sessions, &id).await;
    });
}
