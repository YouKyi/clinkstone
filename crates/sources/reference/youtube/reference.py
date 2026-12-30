"""The 4.3.0 bot is launched with its plugin, on the loopback of the fake YouTube."""

from fake import ALL, B, ID, STATE, WEBM
import json
import hashlib
import os
from pathlib import Path
import subprocess
from time import sleep
from urllib.request import urlopen, Request
from urllib.error import HTTPError
from urllib.parse import urlencode

VERSION = os.environ["YT_VERSION"]
with open("/ref/plugins/youtube-plugin.jar", "rb") as jar:
    assert hashlib.file_digest(jar, "sha256").hexdigest() == os.environ["YT_SHA256"], "wrong plugin digest"
Path("version").write_text(VERSION)
CASES = {
    "video": ID,
    "prefixed": "PLabcdefghi",
    "mobile": "m.youtube.com/watch?v=" + ID + "x&v=xxx&t=1",
    "shorts": "https://music.youtube.com/shorts/" + ID + "?list=WL",
    "live-link": "www.youtube.com/live/" + ID + "?t=10",
    "watch-path": "youtube.com/watch/?v=" + ID,
    "only-list": "youtube.com/watch?list=PLdemo",
    "empty-v": "youtube.com/watch?v=",
    "playlist-mix": "youtube.com/playlist?list=RD" + ID,
    "empty-list": "youtube.com/watch?v=" + ID + "&list=",
    "lower": "YTSEARCH:abc",
    "not-an-id": "PL",
    "double": "youtube.com/watch?v=" + ID + ";list=PLdemo;list=RDdemo",
    "cover": ID,
    "noauthor": ID,
    "zerolength": ID,
    "livemeta": ID,
    "age": ID,
    "offline": ID,
    "unknown-status": ID,
    "trailer": ID,
    "unchecked": ID,
    "no-status": ID,
    "music-fail": "ytmsearch:demo",
    **{f"search-fail-{i}": "ytsearch:abc" for i in range(1, 8)},
    **{f"list-fail-{i}": "youtube.com/playlist?list=PLdemo" for i in range(1, 5)},
    **{f"mix-fail-{i}": "youtube.com/watch?v=" + B + "&list=RDdemo" for i in range(1, 6)},
    "short": "https://youtu.be/" + ID + "?list=PLdemo",
    "empty-id": "youtube.com/watch?v=abc",
    "no-query": "ytsearch:  ",
    "series": "https://www.youtube.com/embed/videoseries?list=PLdemo",
    "search": "ytsearch:  abc  ",
    "empty": "ytsearch:vide",
    "empty-next": "ytsearch:suivant",
    "empty-errors": "ytsearch:vide puis refus",
    "micro": ID,
    "micro-owner": ID,
    "untitled": ID,
    "lockup": "youtube.com/watch?v=" + B + "&list=PLdemo",
    "header": "youtube.com/playlist?list=PLdemo",
    "missing": "ytsearch:missing",
    "music": "ytmsearch:demo",
    "literal-list": "ytsearch:abc list=x",
    "playlist": "https://www.youtube.com/watch?v=" + B + "&list=PLdemo",
    "bare": "PLdemo",
    "mix": "youtube.com/watch?v=" + B + "&list=RDdemo",
    "private-list": "youtube.com/watch?v=" + ID + "&list=WL",
    "watch-videos": "youtube.com/watch_videos?video_ids=" + ID + "," + B,
    "noredirect": "youtube.com/watch_videos?video_ids=" + ID,
    "alert": "youtube.com/playlist?list=PLdemo",
    "private": ID,
    "login": ID,
    "deleted": ID,
    "http": ID,
    "wrong": ID,
    **{"fail-" + str(i): ID for i in range(1, 8)},
}
Path("cases.json").write_text(json.dumps(list(CASES.items())))


def get(path):
    req = Request("http://127.0.0.1:2333" + path, headers={"Authorization": "test"})
    with urlopen(req, timeout=20) as res:
        data = res.read(4194305)
        assert len(data) <= 4194304
        return data


def normalize(data):
    kind = data["loadType"]
    payload = data["data"]
    if kind == "track":
        return [kind, payload["encoded"]]
    if kind == "search":
        return [kind, [v["encoded"] for v in payload]]
    if kind == "playlist":
        return [
            kind,
            payload["info"]["name"],
            payload["info"]["selectedTrack"],
            [v["encoded"] for v in payload["tracks"]],
        ]
    if kind == "error":
        trace = payload["causeStackTrace"]
        clients = [line for line in trace.splitlines() if line.startswith("Client [")]
        if clients:
            assert f"(yts.version: {VERSION}) All clients failed to load the item." in trace
        if not clients:
            clients = [
                m for m in ["This is a private video.", "Unable to process youtube watch_videos link"] if m in trace
            ]
        return [kind, payload["message"], payload["severity"], payload["cause"], clients]
    assert kind == "empty"
    return [kind]


args = [
    "/jre/bin/java",
    "-Xmx320m",
    "-XX:ActiveProcessorCount=1",
    "-Djavax.net.ssl.trustStore=/work/trust.p12",
    "-Djavax.net.ssl.trustStorePassword=changeit",
    "-jar",
    "/ref/Lavalink.jar",
    "--server.address=127.0.0.1",
    "--server.port=2333",
    "--lavalink.server.password=test",
    "--lavalink.pluginsDir=/ref/plugins",
    "--logging.level.dev.lavalink.youtube.http=OFF",
    "--plugins.youtube.enabled=true",
    "--plugins.youtube.clients=" + ",".join(ALL),
]
args.extend(
    "--lavalink.server.sources." + s + "=false"
    for s in ("youtube", "bandcamp", "soundcloud", "twitch", "vimeo", "nico", "local", "http")
)
with open("java.log", "w") as log:
    server = subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT)
    try:
        for i in range(120):
            try:
                info = json.loads(get("/v4/info"))
                break
            except OSError:
                assert server.poll() is None, "startup, see java.log"
                sleep(0.5)
        else:
            raise TimeoutError("startup")
        print(info["version"]["semver"], info["sourceManagers"], info["plugins"], flush=True)
        assert info["version"]["semver"] == "4.3.0" and "youtube" in info["sourceManagers"]
        assert any(p["name"] == "youtube-plugin" and p["version"] == VERSION for p in info["plugins"])
        records = {}
        for name, identifier in CASES.items():
            STATE.write_text("java/" + name)
            value = json.loads(get("/v4/loadtracks?" + urlencode({"identifier": identifier})))
            records[name] = normalize(value)
        Path("java.json").write_text(json.dumps(records, indent=2))
        for path in ("/youtube", "/youtube/vr"):
            expected = {"refreshToken": None} if VERSION.startswith("7e11ffa8") else []
            assert json.loads(get(path)) == expected, path
        print("GET /youtube and /youtube/vr without account", expected, "(OAuth 2.0 not ported)", flush=True)
        stream = "/youtube/stream/" + ID + "?withClient="
        for case, suffix in [
            ("raw", "android_vr&itag=251"),
            ("partial", "ANDROID_VR"),
            ("unknown", "unknown"),
            ("itag", "ANDROID_VR&itag=999"),
            ("tv-refused", "TVHTML5"),
        ]:
            STATE.write_text("java/" + case)
            try:
                data = get(stream + suffix)
            except HTTPError as e:
                error = json.load(e)
                assert "message" not in error, error
                msg = error.get("message")
                assert e.code == (500 if case == "tv-refused" else 400), (case, e.code, msg)
                assert case != "raw", case
            else:
                assert case == "raw" and data == WEBM.read_bytes(), (case, len(data))
    finally:
        server.terminate()
        try:
            server.wait(timeout=8)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait(timeout=3)
