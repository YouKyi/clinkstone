"""Fake TLS service, only on the bench loopback."""

import collections
import http.server
import json
from pathlib import Path
import ssl
import sys
import threading
import time
from urllib.parse import parse_qs, urlsplit

ROOT = Path("/work")
API = "https://api-v2.soundcloud.com"
CDN = "https://audio.sndcdn.com"
CLOUD = "https://x.media-streaming.soundcloud.cloud"
TYPES = {
    "O": ("hls", "audio/ogg"),
    "U": ("hls", "audio/mpeg"),
    "M": ("progressive", "audio/mpeg"),
    "A": ("hls", 'audio/mp4; codecs="mp4a.40.2"'),
    "P": ("hls", 'audio/ogg; codecs="opus"'),
    "D": ("ctr-encrypted-hls", "audio/mpeg"),
    "X": ("hls", "audio/other"),
}


def track(name, number=1, formats=None):
    if formats is None:
        formats = {
            "params": "UMP",
            "all": "AMUO",
            "drm": "D",
            "mixed": "DX",
            "nothing": "",
            "aac": "A",
            "legacy": "M",
            "incomplete": "MU",
        }.get(name, name if name in TYPES else "U")
    items = [{"url": f"{API}/media/{t}", "format": dict(zip(("protocol", "mime_type"), TYPES[t]))} for t in formats]
    record = dict(
        id=number,
        kind="track",
        title=name,
        full_duration=3000,
        user={"username": "a"},
        permalink_url="https://soundcloud.com/a/" + name,
        publisher_metadata={"isrc": "XY1234"},
        artwork_url="https://i1.sndcdn.com/a-large.jpg",
        media={"transcodings": items},
    )
    if name == "no-user":
        del record["user"], record["title"]
    if name in ("no-art", "avatar"):
        del record["artwork_url"]
    if name == "avatar":
        record["user"]["avatar_url"] = "https://i.sndcdn.com/u-large.jpg"
    if name == "long":
        record["full_duration"] = 2147483648
    if name == "no-duration":
        del record["full_duration"]
    if name == "preview":
        record["monetization_model"] = "SUB_HIGH_TIER"
    if name == "blocked":
        record["policy"] = "BLOCK"
    if name == "incomplete":
        del items[0]["url"]
    if name == "emoji":
        record["title"] = "Écho 🌲"
    return record


class Server(http.server.ThreadingHTTPServer):
    request_queue_size = 128

    def get_request(self):
        sock, addr = super().get_request()
        sock.settimeout(12)
        return context.wrap_socket(sock, server_side=True, do_handshake_on_connect=False), addr


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, body=b"", status=200, **headers):
        if isinstance(body, str):
            body = body.encode()
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        for k, v in headers.items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_GET(self):
        active = work.joinpath("active").read_text()
        host = self.headers["host"]
        uri = urlsplit(self.path)
        args = parse_qs(uri.query)
        path = uri.path
        name = path.split("/")[-1]
        with lock:
            counts[active, path] += 1
            count = counts[active, path]
            with journal.open("a") as log:
                print(
                    json.dumps([active, self.command, self.path, dict(self.headers.items()), self.client_address[1]]),
                    file=log,
                )
        if path == "/":
            if active == "no-client":
                return self.reply(status=500)
            n = 3 if active == "three" else 12
            return self.reply(
                "\n".join(f'<script src="https://a-v2.sndcdn.com/assets/{i}.js"></script>' for i in range(1, n + 1))
            )
        if path == "/assets/3.js" and active == "three":
            return self.reply(';client_id:"fixture-v3"')
        if path == "/assets/9.js":
            if active == "stale-list":
                return self.reply(';client_id:"fixture-v10"')
            return self.reply('_client_id:"bogus",client_id:"fixture-v9"')
        if path == "/media/U" and active in ("stale-play", "stale-list"):
            expected = "fixture-v9" if active == "stale-play" else "fixture-v10"
            if args.get("client_id") != [expected]:
                return self.reply(status=401)
        if host == "on.soundcloud.com":
            if name == "search":
                return self.reply(status=200, Location="scsearch:smoke")
            if name == "last":
                self.send_response(404)
                self.send_header("Location", "https://soundcloud.com/a/wrong")
                self.send_header("Location", "https://soundcloud.com/a/short")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            if name == "none":
                return self.reply()
            return self.reply(status=302, Location="https://soundcloud.com/a" + ("" if name == "profile" else "/short"))
        if host == "soundcloud.app.goo.gl":
            if name == "none":
                return self.reply()
            if name == "bad":
                return self.reply(status=503)
            if name == "private":
                return self.reply(status=302, Location="https://127.0.0.1:19090/")
            return self.reply(status=302, Location="https://soundcloud.com/a/mobile")
        if path == "/a/mobile":
            return self.reply(status=302, Location="/a/final")
        if path == "/a/final":
            return self.reply()
        if path == "/resolve":
            url = urlsplit(args["url"][0])
            name = url.path.rstrip("/").split("/")[-1]
            if name == "missing":
                return self.reply(status=404)
            if name == "fail":
                return self.reply(status=500)
            if name == "forbidden":
                return self.reply(status=403)
            if name == "limit":
                return self.reply(status=429)
            if name == "user":
                return self.reply({"kind": "user"})
            if name == "repeat" or (name == "unauthorized" and count == 1):
                return self.reply(status=401)
            if "/sets/" in url.path and name != "song":
                if name in ("large", "pages"):
                    ids = range(1000, 6000) if name == "large" else [9, 9, 2, 7, 8]
                    return self.reply(dict(kind="playlist", title="Liste", tracks=[{"id": i} for i in ids]))
                n = 120 if active == "set-big" else 6
                return self.reply(dict(kind="playlist", title="A set", tracks=[{"id": i + 1} for i in range(n)]))
            return self.reply(track(name))
        if path == "/tracks":
            if active == "set-batch":
                return self.reply(status=503)
            tracks = [
                track({2: "blocked", 3: "drm", 4: "nothing", 5: "preview"}.get(i, str(i)), i)
                for i in map(int, args["ids"][0].split(","))
            ]
            if active == "set":
                tracks.append(track("other", 999))
            return self.reply(tracks[::-1])
        if path == "/search/tracks":
            q = args.get("q", [""])[0]
            if q == "html":
                return self.reply("<html>refused</html>", 429)
            if q == "rejected":
                return self.reply({"error": "denied"}, 429)
            if q.startswith("bench"):
                time.sleep(0.025)
            names = {
                "smoke": ["drm", "free"],
                "drmonly": ["drm"],
                "empty": [],
                "blocked": ["blocked"],
                "baditem": ["nothing", "free"],
                "previews": ["preview", "free"],
            }.get(q, ["free"])
            return self.reply({"collection": [track(t, i + 1) for i, t in enumerate(names)]})
        if path.startswith("/users/"):
            if active == "likedapi":
                return self.reply(status=403)
            names = {"likedempty": [], "likeddrm": ["drm", "free"]}.get(active, ["free", "blocked", "preview"])
            return self.reply({"collection": [{"playlist": {}}] + [{"track": track(t)} for t in names]})
        if name == "likes":
            if active == "likedmissing":
                return self.reply(status=404)
            if active == "likednone":
                return self.reply("unknown")
            if active == "likedbad":
                return self.reply(status=500)
            return self.reply('test "urn":"soundcloud:users:12","username":"Alice"')
        if path.startswith("/media/"):
            if name == "badstream":
                return self.reply(status=403)
            if name == "private":
                return self.reply({"url": "https://127.0.0.1:19090/"})
            if name == "via":
                return self.reply(status=302, Location="https://127.0.0.1:19090/")
            if name == "M":
                return self.reply({"url": CDN + "/all.mp3"})
            if name == "cut":
                return self.reply({"url": CDN + "/cut.mp3"})
            if name == "badmp3":
                return self.reply({"url": CDN + "/fail"})
            return self.reply({"url": (CLOUD if name == "signed" else CDN) + "/list/" + name})
        if path.startswith("/list/"):
            if name == "badlist":
                return self.reply(status=403)
            if name == "unknown-duration":
                return self.reply("#EXTM3U\n" + CDN + "/U0\n")
            if name == "emptyogg":
                return self.reply("#EXTM3U\n")
            renewal = name in ("refresh", "changed", "shorter", "renewfail")
            typ = "U" if renewal else {"badpart": "U", "noaudio": "A", "unknown": "A", "signed": "A"}.get(name, name)
            if name == "renewfail" and count > 1:
                return self.reply(status=503)
            lines = ["#EXTM3U"]
            if name == "private-part":
                return self.reply("#EXTM3U\n#EXTINF:1,\nhttps://127.0.0.1:19090/")
            if name == "private-init":
                return self.reply('#EXTM3U\n#EXT-X-MAP:URI="https://127.0.0.1:19090/"')
            if typ == "A":
                init = name if name in ("noaudio", "unknown") else "init"
                lines.append(f'#EXT-X-MAP:URI="{CDN}/{init}",BYTERANGE="4@0"')
            if renewal:
                lines.append(f'#EXT-X-MAP:URI="{CDN}/init?v={count}"')
            for i in range(2 if name == "shorter" and count > 1 else 3):
                part = "fail" if name == "badpart" and i == 1 else f"{typ}{i}"
                seconds = 2 if name == "changed" and count > 1 else 1
                suffix = "?v=" + str(count) if renewal else ""
                lines.extend([f"#EXTINF:{seconds}.000,", f"{CDN}/{part}{suffix}"])
            return self.reply("\n".join(lines + ["#EXT-X-ENDLIST"]))
        if name == "cut.mp3":
            data = (ROOT / "all.mp3").read_bytes()
            if count == 1:
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data[:23456])
                self.close_connection = True
                return
            if self.headers.get("Range") != "bytes=23456-":
                return self.reply(status=416)
            return self.reply(data[23456:], 206, **{"Content-Range": f"bytes 23456-{len(data) - 1}/{len(data)}"})
        if name == "fail":
            return self.reply(status=403)
        if name in ("all.mp3", "init", "noaudio", "unknown") or (
            len(name) == 2 and name[0] in "OAU" and name[1] in "012"
        ):
            return self.reply((ROOT / name).read_bytes())
        return self.reply(status=404)

    do_HEAD = do_GET


if __name__ == "__main__":
    work = ROOT / sys.argv[1]
    journal = work / "requests"
    journal.write_text("")
    counts = collections.Counter()
    lock = threading.Lock()
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(ROOT / "site.crt", ROOT / "site.key")
    with Server(("127.0.0.1", 443), Handler) as server:
        (work / "ready").write_text("yes")
        server.serve_forever()
