"""REST comparison and fake TLS site of the youtube profile, on an internal Docker network."""

from http.client import HTTPConnection
from pathlib import Path
import json
import os
import ssl
import subprocess
import sys
import time
from urllib.parse import urlencode

sys.path.insert(0, "/src/youtube")
import fake

fake.STATE = Path("yt-case")
BOT, RUST = "reference:2333", "rust:2333"


class Handler(fake.Handler):
    def handle_api(self, body):
        case = fake.STATE.read_text().strip() if fake.STATE.exists() else ""
        if self.path.split("?")[0].endswith("/search"):
            if case == "timeout":
                time.sleep(2)
                self.close_connection = True
                return
            if case == "disconnect":
                self.close_connection = True
                return
        if case == "first-missing" and body.get("videoId") == fake.ID:
            return self.reply({}, 404)
        if case == "gate-all" and body.get("videoId") == fake.B:
            Path("second-tried").touch()
        if case == "full/parallel" and body.get("videoId") == fake.B:
            data = fake.player(fake.B, "IOS", case, 1)
            data["videoDetails"]["lengthSeconds"] = "11"
            self.label = case
            return self.reply(data)
        # The plugin ships its own application. Never keep its data.
        if self.path.startswith("/o/oauth2/"):
            body["client_id"] = "fake"
            body.pop("client_secret", None)
        super().handle_api(body)

    def reply(self, data=b"", status=200, mime="application/json", headers=None):
        if self.label == "cancel":
            size = 10 * 1024 * 1024
            if isinstance(data, dict) and "streamingData" in data:
                data["streamingData"]["adaptiveFormats"][0]["contentLength"] = str(size)
            if mime == "audio/webm":
                self.send_response(200)
                self.send_header("Content-Length", str(size))
                self.end_headers()
                try:
                    for _ in range(size // 16384):
                        self.wfile.write(bytes(16384))
                        time.sleep(0.02)
                except (ConnectionError, ssl.SSLError):
                    Path("cancel-closed").touch()
                return
        super().reply(data, status, mime, headers)


def serve():
    config = Path("/data/oauth.json")
    data = json.loads(config.read_text())
    for name in ("tv", "vr"):
        data[name].update(clientId="fake", clientSecret="fake")
    config.write_text(json.dumps(data))
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=8:sample_rate=48000",
            "-ac",
            "2",
            "-c:a",
            "libopus",
            "-b:a",
            "128k",
            "-frame_duration",
            "20",
            "tone.webm",
        ],
        check=True,
        timeout=20,
    )
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-i",
            "tone.wav",
            "-t",
            "1",
            "-c:a",
            "aac",
            "-movflags",
            "+empty_moov+default_base_moof+frag_keyframe+global_sidx",
            "segment.mp4",
        ],
        check=True,
        timeout=20,
    )
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain("site.crt", "site.key")
    with fake.ThreadingHTTPServer(("rust", 443), Handler) as server:
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        Path("yt-ready").touch()
        server.serve_forever()


def request(host, path, status=200, body=None, auth=True, mime="application/json", accept="*/*"):
    conn = HTTPConnection(host, timeout=12)
    headers = {"Accept": accept}
    if auth is not None:
        headers["Authorization"] = os.environ["LAVALINK_SERVER_PASSWORD"] if auth else "wrong"
    if body is not None:
        headers["Content-Type"] = mime
    if isinstance(body, dict):
        body = json.dumps(body)
    try:
        conn.request("GET" if body is None else "POST", path, body, headers)
        res = conn.getresponse()
        data = res.read(4 * 1024 * 1024 + 1)
        assert len(data) <= 4 * 1024 * 1024
        assert res.status == status, (host, path.split("oauth/")[0], res.status, status)
        kind = res.getheader("Content-Type")
        if status in (401, 403, 204):
            assert not data
            return
        if status >= 400:
            error = json.loads(data)
            assert set(error) == {"status", "error", "timestamp", "path"}, (host, status, list(error))
            assert error["status"] == status and error["error"] and error["timestamp"]
            if "/oauth/" in path and host == RUST:
                assert error["path"] == "/youtube/oauth/***"
            else:
                assert error["path"] == path.split("?")[0]
            return kind, error["error"]
        if path.startswith("/metrics"):
            return data.decode()
        if path.startswith("/youtube/stream/"):
            assert kind == "audio/webm" and int(res.getheader("Content-Length")) == len(data)
            assert data == fake.WEBM.read_bytes()
            return
        return kind, json.loads(data)
    finally:
        conn.close()


def both(*args, **kwargs):
    a, b = [request(host, *args, **kwargs) for host in (BOT, RUST)]
    assert a == b, (args[0].split("oauth/")[0], a[0], b[0])
    return a


def info(mode):
    rows = []
    for host in (BOT, RUST):
        for _ in range(140):
            try:
                _, data = request(host, "/v4/info")
                break
            except OSError:
                time.sleep(0.5)
        else:
            raise TimeoutError(host)
        for key in ("buildTime", "git", "jvm"):
            del data[key]
        rows.append(data)
    assert rows[0] == rows[1], rows
    assert rows[0]["plugins"] == [{"name": "youtube-plugin", "version": "7e11ffa8e378047f92cf6f61306be769d3bddb80"}]
    assert rows[0]["sourceManagers"].count("youtube") == {"load": 1, "disabled": 0, "both": 2}[mode]
    print(mode, rows[0]["sourceManagers"], flush=True)


def load(case, identifier, kind):
    fake.STATE.write_text(case)
    path = "/v4/loadtracks?" + urlencode({"identifier": identifier})
    results = []
    for host in (BOT, RUST):
        _, data = request(host, path)
        assert data["loadType"] == kind, (case, host, data["loadType"])
        if kind == "error":
            trace = data["data"].pop("causeStackTrace")
            assert "This is a private video." in trace
            if host == RUST:
                assert data["data"].pop("reason") == "denied"
        results.append(data)
    assert results[0] == results[1], (case, results)
    print(case, kind, flush=True)


def rest():
    records = [json.loads(line) for line in Path("requests").read_text().splitlines()]
    assert any(r["track"] and r["client"] == "ANDROID_VR" and r["path"].endswith("/player") for r in records)
    stream = "/youtube/stream/" + fake.ID
    for route in ["/youtube", "/youtube/vr", "/youtube/oauth/oauth-fixture", stream]:
        both(route, 401, auth=None)
        both(route, 403, auth=False)
    for suffix in ("", "/vr"):
        path = "/youtube" + suffix
        assert both(path)[1] == {"refreshToken": None}
        exchange = "/youtube/oauth" + suffix + "/oauth-fixture"
        for accept in ("*/*", "application/json"):
            assert both(exchange, accept=accept)[1]["access_token"] == "access-fake"
        both("/youtube/oauth" + suffix + "/denied", 500)
        both(path, 204, {"refreshToken": "oauth-fixture"})
        assert both(path)[1] == {"refreshToken": "refresh-fake"}
        both(path, 204, {"refreshToken": None})
        assert both(path)[1] == {"refreshToken": None}
        both(path, 204, {"refreshToken": "x", "poToken": "pot-fake", "visitorData": "visitor-fake"})
        both(path, 204, {"poToken": None})
        both(path, 400, "{")
        both(path, 415, "{}", mime="text/plain")
    for case, suffix, status in [
        ("raw", "?withClient=android_vr&itag=251", 200),
        ("partial", "?withClient=ANDROID_VR", 400),
        ("unknown", "?withClient=unknown", 400),
        ("itag", "?withClient=ANDROID_VR&itag=999", 400),
        ("invalid", "?itag=x", 400),
        ("private", "", 400),
    ]:
        fake.STATE.write_text(case)
        both(stream + suffix, status)
    metrics = request(RUST, "/metrics?name[]=lavalink_youtube_client_results_total")
    sample = next(line for line in metrics.splitlines() if 'client="ANDROID_VR"' in line and 'result="success"' in line)
    assert float(sample.split()[-1]) > 0
    assert "lavalink_players_total" not in metrics
    fake.STATE.write_text("cancel")
    conn = HTTPConnection(RUST, timeout=4)
    conn.request("GET", stream, headers={"Authorization": os.environ["LAVALINK_SERVER_PASSWORD"]})
    with conn.getresponse() as res:
        assert res.status == 200 and res.read(1) == bytes(1)
    conn.close()
    for _ in range(60):
        if Path("cancel-closed").exists():
            break
        time.sleep(0.05)
    else:
        raise AssertionError("upstream read still open after disconnect")
    print("YT-410, 442–448, 450–453 and counters checked", flush=True)


def full_probes(binary, env):
    def run(case, code, tracks=fake.ID, clients="IOS"):
        label = "full/" + case
        fake.STATE.write_text(label)
        start = time.monotonic()
        p = subprocess.run(
            [binary, "check", "--full", "youtube=" + tracks],
            cwd="/opt/Lavalink",
            env=dict(env, PLUGINS_YOUTUBE_CLIENTS=clients),
            capture_output=True,
            timeout=16,
        )
        rows = [json.loads(line) for line in p.stdout.splitlines()]
        assert not p.stderr and p.returncode == code and len(rows) == len(tracks.split(",")), (case, rows)
        calls = [json.loads(line) for line in Path("requests").read_text().splitlines()]
        calls = [r for r in calls if r["name"] == label]
        assert not any(r["path"].endswith("/search") for r in calls)
        print("check --full", case, rows, flush=True)
        return rows, time.monotonic() - start, calls

    production = "TVHTML5_SIMPLY,MWEB,WEB,ANDROID_VR,WEBEMBEDDED,IOS,ANDROID_MUSIC,ANDROID"
    for case in ("profiles-open", "profiles-cut"):
        (row,), _, calls = run(case, 0, clients=production)
        profiles = [r["client"] for r in calls if r["path"].endswith("/player")]
        assert profiles.count("ANDROID_MUSIC") == profiles.count("ANDROID") == 1, profiles
        assert profiles[-1] == row["profile"] == "IOS", profiles
        assert row["recoveries"] == 1 and 8 <= row["seconds"] <= 8.04
        (incident,) = row["interruptions"]
        assert incident["status"] == 403 and incident["outcome"] == "success"
        offsets = [int(r["range"][0].split("-")[0]) for r in calls if r["path"] == "/audio"]
        assert offsets == ([0, 0, 0] if case == "profiles-open" else [0, 8192, 8192, 8192]), offsets

    for case, code, attempts, clients in [("gate-all", 1, 8, "ANDROID_VR,IOS"), ("gate", 0, 3, "IOS")]:
        (row,), elapsed, calls = run(case, code, clients=clients)
        assert sum(r["path"].endswith("/player") for r in calls) == attempts
        assert sum(r["path"] == "/audio" for r in calls) == attempts
        assert row["expected"] == 8 and row["profile"] == clients and row["code"] == code
        (incident,) = row["interruptions"]
        assert incident["cause"] == "http" and incident["status"] == 403
        assert incident["outcome"] == ("failed" if code else "success")
        assert incident["seconds"] == 0 and incident["durationMs"] >= 1000
        if code:
            assert elapsed >= 1 and row["stage"] == "open" and row["reason"] == "denied"
            assert row["seconds"] == row["recoveries"] == 0
        else:
            assert elapsed >= 9 and row["stage"] == "play" and row["reason"] is None
            assert 8 <= row["seconds"] <= 8.04 and row["recoveries"] == 1
    for case in ("private", "live"):
        (row,), _, calls = run(case, 2)
        assert row["seconds"] == 0 and not any(r["path"] in ("/audio", "/live") for r in calls)
    rows, _, _ = run("parallel", 1, fake.ID + "," + fake.B)
    assert [r["code"] for r in rows] == [0, 1] and rows[1]["reason"] == "unavailable"
    assert all(r["recoveries"] == 0 and r["interruptions"] == [] for r in rows)
    (row,), _, _ = run("cut", 0)
    assert row["recoveries"] == 1 and 8 <= row["seconds"] <= 8.04
    (incident,) = row["interruptions"]
    assert incident["cause"] in ("reset", "eof") and incident["outcome"] == "success"
    assert "http://" not in str(row) and "https://" not in str(row)


def probes(binary, env):
    rows = request(RUST, "/metrics?name[]=lavalink_source_requests_total")
    for stage, result in [("search", "success"), ("load", "denied"), ("open", "success")]:
        assert f'source="youtube",stage="{stage}",result="{result}"' in rows, rows
    assert "guild_id" not in rows and "_created" not in rows and fake.ID not in rows
    env = dict(env, PLUGINS_YOUTUBE_CLIENTS="IOS", LAVALINK_SERVER_TIMEOUTS_SOCKETTIMEOUTMS="600")
    full_probes(binary, env)

    def run(site, case, stage, reason, code, tracks):
        fake.STATE.write_text(case)
        Path("active").write_text(case)
        p = subprocess.run(
            [binary, "check", site + "=" + tracks], cwd="/opt/Lavalink", env=env, capture_output=True, timeout=12
        )
        assert not p.stderr and env["LAVALINK_SERVER_PASSWORD"].encode() not in p.stdout
        result = json.loads(p.stdout)
        assert p.returncode == code and result == dict(
            site=site, stage=stage, reason=reason, profile="IOS" if site == "youtube" else site, code=code
        ), (case, result)
        print(site, case, stage, reason, code, flush=True)

    for case, stage, reason, code in [
        ("no-status", "load", "changed", 1),
        ("gate-all", "open", "denied", 1),
        ("http", "load", "limited", 2),
        ("timeout", "search", "network", 2),
        ("disconnect", "search", "network", 2),
        ("private", "load", "denied", 2),
        ("deleted", "load", "missing", 2),
        ("eight-seconds", "play", "unavailable", 1),
    ]:
        run("youtube", case, stage, reason, code, fake.ID + "," + fake.B)
    assert Path("second-tried").exists()
    fake.WEBM.rename("short.webm")
    try:
        subprocess.run(
            [
                "ffmpeg",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=11:sample_rate=48000",
                "-ac",
                "2",
                "-c:a",
                "libopus",
                "tone.webm",
            ],
            check=True,
            timeout=15,
        )
        run("youtube", "first-missing", "play", None, 0, fake.ID + "," + fake.B)
        run("youtube", "gate", "play", None, 0, fake.ID + "," + fake.B)
    finally:
        Path("short.webm").replace(fake.WEBM)
    for case, reason, code in [
        ("missing", "missing", 2),
        ("forbidden", "denied", 2),
        ("limit", "limited", 2),
        ("fail", "unavailable", 1),
    ]:
        run("soundcloud", case, "load", reason, code, f"a/{case},b/{case}")


def check(mode):
    binary = Path(os.environ["LVRS_TLS"]) / "clinkstone"
    env = dict(os.environ, LOGGING_REQUEST_ENABLED="true")
    if mode == "load":
        env.update(PLUGINS_YOUTUBE_DIRECTORY="/data", METRICS_PROMETHEUS_ENABLED="true")
    else:
        env.update(
            LAVALINK_PLUGINSDIR="/unused",
            LAVALINK_PLUGINS_0_DEPENDENCY="dev.lavalink.youtube:youtube-plugin:7e11ffa8e378047f92cf6f61306be769d3bddb80",
        )
    with open("/tmp/server.log", "w+b") as log:
        rust = subprocess.Popen([binary], cwd="/opt/Lavalink", env=env, stdout=log, stderr=log)
        try:
            info(mode)
            if mode == "disabled":
                both("/youtube", 400)
                both("/youtube/vr", 400)
                both("/youtube", 400, {})
                both("/youtube/stream/" + fake.ID, 400)
                load("disabled", "ytsearch:test", "empty")
            elif mode == "both":
                load("fallback", "ytsearch:test", "search")
            else:
                load("search", "ytsearch:abc", "search")
                load("video", fake.ID, "track")
                load("playlist", "https://www.youtube.com/watch?v=" + fake.B + "&list=PLdemo", "playlist")
                load("empty", "ytsearch:vide", "empty")
                load("private", "0123456789C", "error")
                fake.STATE.write_text("play")
                default = subprocess.Popen([binary], cwd="/tmp", stdout=log, stderr=log)
                try:
                    subprocess.run(
                        [binary.with_name("tests"), "--ignored", "--nocapture", "--exact", "youtube"],
                        timeout=75,
                        check=True,
                    )
                finally:
                    default.terminate()
                    default.wait(timeout=10)
                subprocess.run(
                    [binary.with_name("tests"), "--ignored", "--nocapture", "--exact", "outages::live"],
                    timeout=40,
                    check=True,
                )
                fake.STATE.write_text("play")
                probes(binary, env)
                rest()
        finally:
            rust.terminate()
            rust.wait(timeout=10)
        log.seek(0)
        data = log.read(4 * 1024 * 1024)
        assert not log.read(1)
        assert not any(t in data for t in (b"per-track", b"oauth-fixture", b"refresh-fake", b"access-fake"))


if sys.argv[1] == "serve":
    serve()
else:
    check(sys.argv[1])
