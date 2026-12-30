//! Isolated runs with the server's real descriptors.
use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU8, Ordering},
    thread,
    time::{Duration, Instant},
};

struct Server {
    child: Child,
    addr: SocketAddr,
    dir: PathBuf,
}
const PASSWORD: &str = "pass-test-not-for-output";
impl Server {
    fn start(case: &str, options: &str, pipe: bool) -> Self {
        let dir = std::env::temp_dir().join(format!("lvrs-test-{}-{case}", std::process::id()));
        fs::create_dir_all(&dir).expect("creating the test directory");
        // An address per server: another test can take the port freed here before the server opens it.
        static NEXT: AtomicU8 = AtomicU8::new(1);
        let ip = Ipv4Addr::new(127, 0, 1, NEXT.fetch_add(1, Ordering::Relaxed));
        let addr = TcpListener::bind((ip, 0))
            .expect("port local")
            .local_addr()
            .expect("local address");
        fs::write(dir.join("application.yml"),format!("server.port: {}\nserver.address: {ip}\nlavalink.server.password: {PASSWORD}\n{options}\n",addr.port())).expect("test configuration");
        let stdout = if pipe {
            Stdio::piped()
        } else {
            Stdio::from(File::create(dir.join("stdout")).expect("test output"))
        };
        let child = Command::new(env!("CARGO_BIN_EXE_clinkstone"))
            .current_dir(&dir)
            .env_clear()
            .stdout(stdout)
            .stderr(File::create(dir.join("stderr")).expect("test errors"))
            .spawn()
            .expect("starting the server");
        let mut server = Self { child, addr, dir };
        let start = Instant::now();
        while TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
            assert!(
                start.elapsed() < Duration::from_secs(8)
                    && server.child.try_wait().expect("server state").is_none()
            );
            thread::sleep(Duration::from_millis(10));
        }
        server
    }
    fn send(&self, path: &str, payload: &str, extra: &str) -> u16 {
        let timeout = Duration::from_secs(3);
        let mut socket = TcpStream::connect_timeout(&self.addr, timeout).expect("local connection");
        socket
            .set_read_timeout(Some(timeout))
            .expect("read timeout");
        socket
            .set_write_timeout(Some(timeout))
            .expect("write timeout");
        let m = if payload.is_empty() { "GET" } else { "PATCH" };
        let req = format!(
            "{m} {path} HTTP/1.1\r\nHost: test\r\nAuthorization: {PASSWORD}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        socket.write_all(req.as_bytes()).expect("request");
        let mut response = String::new();
        socket
            .take(4096)
            .read_to_string(&mut response)
            .expect("response");
        response
            .split_whitespace()
            .nth(1)
            .expect("HTTP status missing")
            .parse()
            .expect("numeric status")
    }
    fn stop(&mut self) {
        assert!(
            Command::new("sh")
                .args([
                    "-c",
                    r#"kill -TERM "$1""#,
                    "test",
                    &self.child.id().to_string()
                ])
                .status()
                .expect("shutdown signal")
                .success()
        );
        let start = Instant::now();
        while self.child.try_wait().expect("server state").is_none() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(20));
        }
        assert!(self.child.wait().expect("server shutdown").success());
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn operations_structured_destinations() {
    let mut server = Server::start(
        "structured",
        r#"
logging.structured.format: {console: ecs, file: logstash}
logging.file.path: logs
logging.request.includeHeaders: true
lavalink.server.httpConfig.sources.http: {proxyHost: 127.0.0.1, proxyPassword: fixture-sensitive-proxy}
"#,
        false,
    );
    server.send(
        "/v4/sessions/fake",
        r#"{"note":"fixture-sensitive-proxy"}"#,
        "",
    );
    server.stop();
    for (name, ecs) in [("stdout", true), ("logs/spring.log", false)] {
        let contents = fs::read_to_string(server.dir.join(name)).unwrap();
        assert!(!contents.contains(PASSWORD) && !contents.contains("fixture-sensitive-proxy"));
        assert!(contents.contains("RequestLoggingFilter"));
        for line in contents.lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(v["@timestamp"].is_string() && v["message"].is_string());
            if ecs {
                assert!(v["log"]["level"].is_string() && v["process"]["pid"].is_number());
                assert_eq!(v["ecs"]["version"], "8.11");
            } else {
                assert!(v["level_value"].is_number() && v["thread_name"].is_string());
                assert_eq!(v["@version"], "1");
            }
        }
    }
}

#[test]
fn healthcheck_uses_the_configured_listener() {
    let mut server = Server::start("health", "", false);
    let mut check = Command::new(env!("CARGO_BIN_EXE_clinkstone"));
    check
        .current_dir(&server.dir)
        .env_clear()
        .arg("healthcheck");
    let out = check.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    server.stop();
    let out = check.output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}

#[test]
fn lavasrc_secrets_and_missing_program() {
    let mut server = Server::start(
        "lavasrc",
        r#"
lavalink.plugins: [{dependency: "com.github.topi314.lavasrc:lavasrc-plugin:4.8.3"}]
logging.request: {enabled: true, includePayload: true, maxPayloadLength: 10000}
plugins.lavasrc:
  sources: {spotify: true, deezer: true, ytdlp: true}
  spotify: {clientSecret: fixture-sensitive-config, spDc: fixture-sensitive-cookie}
  appleMusic: {musicKitKey: fixture-sensitive-musickit}
  deezer: {masterDecryptionKey: fixture-sensitive-key}
  ytdlp: {path: /absent/yt-dlp}
"#,
        false,
    );
    for (body, status) in [
        (
            r#"{"spotify":{"spDc":"fixture-sensitive-spdc"},"deezer":{"arl":"fixture-sensitive-arl"}}"#,
            200,
        ),
        (r#"{"unknown":"fixture-sensitive-unknown"}"#, 200),
        (
            r#"{"spotify":{"clientId":"fixture-sensitive-invalid"}"#,
            400,
        ),
    ] {
        assert_eq!(server.send("/v4/lavasrc/config", body, ""), status);
    }
    server.send(
        "/v4/sessions/fake",
        r#"{"note":"fixture-sensitive-config"}"#,
        "",
    );
    server.stop();
    let stdout = fs::read_to_string(server.dir.join("stdout")).unwrap();
    assert!(stdout.contains("yt-dlp") && stdout.contains("Landlock"));
    assert!(stdout.contains("Decryption key ignored"));
    assert!(stdout.contains("ignore spDc") && stdout.contains("ignore musicKitKey"));
    assert!(stdout.contains("PATCH /v4/lavasrc/config"));
    assert!(!stdout.contains("fixture-sensitive"));
    assert!(
        !fs::read_to_string(server.dir.join("stderr"))
            .unwrap()
            .contains("fixture-sensitive")
    );
}

#[test]
fn no_secret_in_any_output() {
    for length in [24, 10000] {
        let options = format!(
            "logging.request: {{includeHeaders: true, beforeRequest: true, maxPayloadLength: {length}}}\nlogging.file.path: logs\nplugins.youtube.password: yt-pass-example\nplugins.youtube.oauth.refreshToken: yt-config-val\nplugins.youtube.oauth.vr.refresh-token: vr-config-val\nspring.cloud.config.password: cloud-config-val"
        );
        let mut s = Server::start("privacy", &options, false);
        assert_eq!(s.send("/youtube/oauth/vr/private-oauth-path", "", ""), 404);
        for b in [
            r#"{"voice":{"token":"voice-private-val","sessionId":"inner-id","endpoint":"x","channelId":"1"}}"#,
            r#"{"voice":{"to\u006ben":"voice-private-val"}}"#,
            r#"{"token":"voice-private-val", "oops":"truncated-val"#,
            r#"{"password":"clear-pwd","youtube":{"refreshToken":"yt-value"},"oauth":"oauth-val","code":"callback-code"}"#,
            r#"{"url":"https://url-user:url-pass@invalid.test/","url2":"https%3A%2F%2Fencoded-user%3Aencoded-pass%40invalid.test","auth":"yt-pass-example"}"#,
            r#"{"free":"yt-config-val"}"#,
            r#"{"free":"vr-config-val"}"#,
            r#"{"track":{"userData":{"vr-oauth-token":"youtube-track-val"}}}"#,
            r#"{"name":"cloud-config-val"}"#,
            r#"{"key":"harmless","note":"{\"voice\":{\"token\":\"nested-val\"}}"}"#,
            r#"{"https://url-user:url-pass@invalid.test/":"plain"}"#,
            r#"{"volume":30}"#,
        ] {
            let code=s.send("/v4/sessions/fake/players/123?access%5Ftoken=query-val&identifier=https%3A%2F%2Fref-user%3Aref-pass%40invalid.test&ok=1",b,"Cookie: cookie-val\r\nX-YouTube-Token: header-val\r\nProxy-Authorization: proxy-val\r\n");
            assert!(matches!(code, 400 | 404));
        }
        s.stop();
        for dest in ["stdout", "stderr", "logs/spring.log"] {
            let out = fs::read_to_string(s.dir.join(dest)).unwrap();
            for secret in [
                PASSWORD,
                "voice-pr",
                "nested-val",
                "yt-config",
                "vr-config-val",
                "private-oauth-path",
                "youtube-track-val",
                "cloud-config",
                "inner-id",
                "yt-pass-example",
                "truncated-val",
                "clear-pwd",
                "yt-value",
                "oauth-val",
                "callback-code",
                "query-val",
                "cookie-val",
                "proxy-val",
                "header-val",
                "url-user",
                "url-pass",
                "ref-user",
                "ref-pass",
                "encoded-user",
                "encoded-pass",
            ] {
                assert!(!out.contains(secret), "witness value present in {dest}");
            }
            if dest != "stderr" {
                assert!(
                    out.contains(">> PATCH")
                        && out.contains("payload={\"volume\":30}")
                        && out.contains("ok=1")
                        && out.contains("***")
                );
            }
        }
    }
}

#[test]
fn closed_stdout_and_full_disk() {
    let mut s = Server::start("closed", "logging.file.name: /dev/full", true);
    drop(s.child.stdout.take());
    for _ in 0..10 {
        assert_eq!(s.send("/version", "", ""), 200)
    }
    s.stop();
}
#[test]
fn blocked_stdout_is_bounded() {
    let mut s = Server::start("blocked", "logging.file.name: active.log", true);
    let path = format!("/version?data={}", "x".repeat(4096));
    for _ in 0..1200 {
        assert_eq!(s.send(&path, "", ""), 200);
    }
    assert_eq!(s.send("/version", "", ""), 200);
    let stdout = s.child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut out = String::new();
        stdout
            .take(10 * 1024 * 1024)
            .read_to_string(&mut out)
            .unwrap();
        out
    });
    s.stop();
    assert!(reader.join().unwrap().contains("log messages lost"));
    assert!(
        fs::read_to_string(s.dir.join("active.log"))
            .unwrap()
            .contains("GET /version")
    );
}
#[test]
fn shutdown_with_unread_pipe() {
    let mut s = Server::start("unread", "", true);
    let path = format!("/version?data={}", "x".repeat(8192));
    for _ in 0..160 {
        assert_eq!(s.send(&path, "", ""), 200);
    }
    s.stop();
}

#[test]
fn unavailable_directory_falls_back_to_stdout() {
    let mut server = Server::start("no-dir", "logging.file.path: /proc/lvrs-unwritable", false);
    assert_eq!(server.send("/version", "", ""), 200);
    server.stop();
    let out = fs::read_to_string(server.dir.join("stdout")).unwrap();
    assert!(out.contains("File log unavailable") && out.contains("GET /version"));
}
