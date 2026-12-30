"""Lavalink 4.3.0 and the Rust server share the same isolated TLS sites."""

import base64
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import runpy
import ssl
import subprocess
import sys
import time
from urllib.parse import parse_qs, urlencode, urlsplit

CONFIG = "/v4/lavasrc/config"
SERVERS = ("reference", "rust")


def prepare():
    runpy.run_path("/src/lavasrc/cases.py")
    cfg = json.loads(Path("config.json").read_text())
    cfg["sources"]["ytdlp"] = False
    cfg["providers"] = ['ytsearch:"%ISRC%"', "scsearch:%QUERY%"]
    cfg["deezer"]["masterDecryptionKey"] = "unused-fixture-key"
    cfg["jiosaavn"]["decryption"]["secretKey"] = "unused-fixture-key"
    settings = {
        "server": {"port": 2333, "address": "0.0.0.0"},
        "lavalink": {"server": {"sources": {s: False for s in ("youtube", "bandcamp", "twitch", "vimeo")}}},
        "plugins": {"lavasrc": cfg, "youtube": {"clients": ["WEB", "ANDROID_VR"]}},
    }
    Path("application.yml").write_text(json.dumps(settings))
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-stream_loop",
            "2",
            "-i",
            "tone.wav",
            "-t",
            "8",
            "-c:a",
            "libopus",
            "-b:a",
            "128k",
            "-frame_duration",
            "20",
            "tone.webm",
        ],
        check=True,
        timeout=15,
    )


def youtube():
    sys.path.insert(0, "/src/youtube")
    import fake

    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain("site.crt", "site.key")
    with fake.ThreadingHTTPServer(("0.0.0.0", 443), fake.Handler) as server:
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        server.serve_forever()


def request(host, path, status=200, method="GET", body=None, auth=True, mime="application/json"):
    headers = {"Content-Type": mime}
    if auth is not None:
        headers["Authorization"] = os.environ["LAVALINK_SERVER_PASSWORD"] if auth else "wrong"
    if body is not None and not isinstance(body, str):
        body = json.dumps(body)
    conn = HTTPConnection(host, 2333, timeout=10)
    try:
        conn.request(method, path, body, headers)
        res = conn.getresponse()
        data = res.read((4 << 20) + 1)
        assert len(data) <= 4 << 20
        assert res.status == status, (host, method, path.split("?")[0], res.status, status)
        if status in (401, 403) or (method == "PATCH" and status == 200):
            assert not data and not res.getheader("Content-Type")
            return
        assert res.getheader("Content-Type") == "application/json"
        value = json.loads(data)
        if status >= 400:
            assert value.pop("timestamp") > 0
        if path == "/v4/info":
            for key in ("buildTime", "git", "jvm"):
                del value[key]
        elif isinstance(value, dict) and value.get("loadType") == "error":
            error = value["data"]
            if host == "rust" and "reason" in error:
                assert error.pop("reason") in ("missing", "denied", "limited", "network", "unavailable", "changed")
            trace = error.pop("causeStackTrace")
            error["causes"] = [s for s in trace.splitlines() if s.startswith("Caused by: ")]
        return value
    finally:
        conn.close()


def both(path, *args, **kwargs):
    java, rust = [request(host, path, *args, **kwargs) for host in SERVERS]
    assert java == rust, (path.split("?")[0], java, rust)
    return java


def ready():
    for host in SERVERS:
        for _ in range(120):
            try:
                request(host, "/v4/info")
                break
            except OSError:
                time.sleep(0.5)
        else:
            raise TimeoutError(host)
    info = both("/v4/info")
    assert {"name": "lavasrc-plugin", "version": "4.8.3"} in info["plugins"]
    print("Managers", info["sourceManagers"], flush=True)


def ytdlp():
    ready()
    both(CONFIG, 500, "PATCH", {"ytdlp": {}})
    both(CONFIG, 200, "PATCH", {"ytdlp": {"searchLimit": 3}})
    path = "/v4/loadtracks?" + urlencode({"identifier": "https://youtu.be/abcd"})
    ref = request("reference", path)
    assert ref["loadType"] == "track"
    track = ref["data"]
    assert both("/v4/decodetrack?" + urlencode({"encodedTrack": track["encoded"]})) == track
    # Only the JAR gets the canary program. The confined server must fail without revealing the path.
    rust = request("rust", path)
    assert rust["loadType"] == "error" and "fixture-dlp" not in json.dumps(rust)
    assert any("Failed to run yt-dlp" in line for line in rust["data"]["causes"])
    print("Canary program track decoded, program missing on the Rust side")


def compare():
    ready()
    cases = dict(json.loads(Path("cases.json").read_text()))
    cases["yt"] = "ytsearch:demo"
    tracks = []
    for case in ("sp", "am", "dz", "ym", "tts", "vk", "td", "qb", "js", "sp-list", "dz-find", "dz-error", "yt"):
        data = both("/v4/loadtracks?" + urlencode({"identifier": cases[case]}))
        kind = {"sp-list": "playlist", "dz-find": "search", "dz-error": "error", "yt": "search"}.get(case, "track")
        assert data["loadType"] == kind, (case, data["loadType"])
        item = data["data"]
        if kind == "track":
            assert both("/v4/decodetrack?" + urlencode({"encodedTrack": item["encoded"]})) == item
            tracks.append(item)
        elif kind == "playlist":
            assert item["pluginInfo"]["type"] == "playlist"
            tracks.extend(item["tracks"])
        elif kind == "search":
            tracks.extend(item)
        if case == "yt":
            # An ordinary YouTube manager does not read the six bytes of yt-dlp.
            raw = base64.b64decode(item[0]["encoded"])
            header = (int.from_bytes(raw[:4], "big") + 6).to_bytes(4, "big")
            extended = base64.b64encode(header + raw[4:-8] + bytes(6) + raw[-8:]).decode()
            decoded = both("/v4/decodetrack?" + urlencode({"encodedTrack": extended}))
            assert decoded["pluginInfo"] == {}
    assert both("/v4/decodetracks", 200, "POST", [t["encoded"] for t in tracks]) == tracks
    print("Loads and decodes compliant", len(tracks), "tracks", flush=True)
    both(CONFIG, 405)
    both(CONFIG, 401, "PATCH", {}, auth=None)
    both(CONFIG, 403, "PATCH", {}, auth=False)
    both(CONFIG, 415, "PATCH", {}, mime="text/plain")
    for body in (
        "{",
        "null",
        [],
        {"spotify": {"clientId": 1}},
        {"deezer": {"formats": ["invalid"]}},
        {"ytdlp": {"searchLimit": 2147483648}},
    ):
        both(CONFIG, 400, "PATCH", body)
    for body in (
        {"deezer": {"formats": []}},
        {"deezer": {"arl": ""}},
        {"vkMusic": {"userToken": ""}},
        {"appleMusic": {"mediaAPIToken": "private-fixture-token"}},
    ):
        both(CONFIG, 500, "PATCH", body)
    both(
        CONFIG, 200, "PATCH", {"deezer": {"arl": "private-fixture-arl"}, "spotify": {"spDc": "private-fixture-cookie"}}
    )
    both(CONFIG, 200, "PATCH", '{"ignored":"' + ("x" * 65536) + '"}')
    both(CONFIG, 200, "PATCH", json.loads(Path("patch.json").read_text()))
    for case in ("patch-vk", "patch-sp"):
        Path("bench/active").write_text(case)
        data = both("/v4/loadtracks?" + urlencode({"identifier": cases[case]}))
        assert data["loadType"] == "search"
    # Go back to v1 before the player's Spotify load.
    both(CONFIG, 200, "PATCH", {"spotify": {"preferPartnerApi": False}})
    print("PATCH, rejections and reloads compliant", flush=True)


def pages():
    cases = dict(json.loads(Path("cases.json").read_text()))
    cases["yt-list"] = "https://www.youtube.com/watch?v=0123456789B&list=PLpages"
    cases["sc-list"] = "https://soundcloud.com/a/sets/pages"

    def load(identifier, status=200, **args):
        path = "/v4/loadtracks?" + urlencode(dict(identifier=identifier, **args))
        return request("rust", path, status)

    for name in ("yt-list", "sc-list", "sp-list", "am-list"):
        identifier = cases[name]
        ref = load(identifier)["data"]
        assert len(ref["tracks"]) >= 2
        for size in (1, 2, 100):
            args = {"pageSize": size}
            tracks = []
            for i in range(20):
                result = load(identifier, **args)
                assert result["loadType"] == "playlist", (name, i, result["loadType"])
                data = result["data"]
                info = data["info"]
                assert info["name"] == ref["info"]["name"]
                assert 0 < len(data["tracks"]) <= size
                selected = ref["info"]["selectedTrack"] - len(tracks)
                assert info["selectedTrack"] == (selected if 0 <= selected < len(data["tracks"]) else -1)
                tracks.extend(data["tracks"])
                if "next" not in info:
                    break
                token = info["next"]
                assert 0 < len(token) <= 4096
                args["page"] = token
                if i == 0 and size == 1:
                    for bad in [token[:-1], ("A" if token[0] != "A" else "B") + token[1:], "A" * 4097]:
                        assert "page" in load(identifier, 400, pageSize=size, page=bad)["message"]
                    assert "page" in load("other", 400, **args)["message"]
                    if name == "yt-list":
                        Path("fail-page").touch()
                        assert load(identifier, **args)["loadType"] == "error"
                        Path("fail-page").unlink()
            else:
                raise AssertionError("Too many pages")
            assert tracks == ref["tracks"], (name, size, len(tracks), len(ref["tracks"]))
            print("PAGES", name, "size", size, "pages", i + 1, "titles", len(tracks))
    for size in ("", "None", 0, 501):
        assert "pageSize" in load("x", 400, pageSize=size)["message"]


def measure(mode):
    for _ in range(60):
        try:
            request("rust", "/v4/info")
            break
        except OSError:
            time.sleep(0.25)
    inputs = ["https://soundcloud.com/a/sets/large"]
    if mode in ("before", "after"):
        inputs = [
            "https://www.youtube.com/watch?v=0123456789B&list=PLpages",
            "https://soundcloud.com/a/sets/pages",
            "https://open.spotify.com/user/abc/playlist/1",
            "ytsearch:demo",
            "https://soundcloud.com/a/song",
        ]
    for i, identifier in enumerate(inputs):
        query = {"identifier": identifier}
        if mode == "page":
            query["pageSize"] = 100
        conn = HTTPConnection("rust", 2333, timeout=32)
        start = time.monotonic()
        conn.request(
            "GET",
            "/v4/loadtracks?" + urlencode(query),
            headers={"Authorization": os.environ["LAVALINK_SERVER_PASSWORD"]},
        )
        res = conn.getresponse()
        data = res.read((12 << 20) + 1)
        elapsed = (time.monotonic() - start) * 1000
        conn.close()
        assert res.status == 200 and len(data) <= 12 << 20
        item = json.loads(data)
        assert item["loadType"] in ("playlist", "track", "search")
        if mode in ("before", "after"):
            path = Path(f"main-{i}")
            if mode == "before":
                path.write_bytes(data)
            else:
                assert data == path.read_bytes(), i
                print("BYTES", i, len(data))
        else:
            assert len(item["data"]["tracks"]) == (100 if mode == "page" else 5000)
            print("MEASURE", mode, "ms", round(elapsed, 2), "bytes", len(data))


def providers():
    yt = [json.loads(row) for row in Path("requests").read_text().splitlines()]
    queries = [r["body"]["query"] for r in yt if r["path"].endswith("/search")]
    assert queries.count('"XX123"') >= 2, queries
    assert sum(r["path"] == "/audio" for r in yt) >= 2
    sc = [urlsplit(json.loads(row)[2]) for row in Path("sc-requests").read_text().splitlines()]
    assert any(r.path == "/search/tracks" and parse_qs(r.query)["q"] == ["Test é 🎧 Artiste"] for r in sc)
    assert any(r.path == "/U0" for r in sc)
    print("YouTube providers by ISRC and SoundCloud by title and artist checked")


mode = sys.argv[1]
if mode == "lava":
    sys.argv[1] = "bench"
    runpy.run_path("/src/lavasrc/site.py")
elif mode == "pages":
    pages()
elif mode in ("before", "after", "page", "full"):
    measure(mode)
elif mode == "logs":
    data = sys.stdin.buffer.read((4 << 20) + 1)
    assert len(data) <= 4 << 20 and CONFIG.encode() in data
    assert b"private-fixture" not in data and b"unused-fixture" not in data
    assert "Decryption key ignored".encode() in data
else:
    {"yt": youtube, "prepare": prepare, "compare": compare, "providers": providers, "ytdlp": ytdlp}[mode]()
