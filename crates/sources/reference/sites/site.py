"""Local responses, without third-party service. The authentication values are fake."""

from collections import Counter
import html
import http.server
import json
from pathlib import Path
import ssl
import sys
import threading
import time
from urllib.parse import parse_qs, urlsplit

ROOT = Path("/work")
CDN = "https://audio.test"
LOCAL = "http://127.0.0.1:19090/private"
SESSION = dict(
    recipeId="recipe",
    contentId="content",
    videos=["lo", "hi"],
    audios=["audio"],
    urls=[{"isWellKnownPort": True, "isSsl": False}],
    authTypes={"http": "fixture"},
    token="stub",
    signature="stub",
    serviceUserId="123",
    playerId="player",
)
WATCH = dict(client={"watchTrackId": "next"}, media={"delivery": {"movie": {"session": SESSION}}})


def results():
    def item(name, artist, kind="track", picture=True):
        image = '<img src="https://audio.test/pic?x=1&amp;y=2">' if picture else ""
        return f"""<li class="box searchresult">
        <div class="art"><a>{image}</a></div>
        <div class="itemtype"> {kind} </div>
        <div class="heading"><a href="/unused"> {name} <b>&amp;</b>  Co </a></div>
        <div class="subhead"> by {artist}, released today</div>
        <div class="itemurl"><a href="/unused"> https://a.bandcamp.com/track/good?q=1 </a></div>
        </li>"""

    return (
        "<html><ul>"
        + item("A", "Abby")
        + item("Ignored", "Group", "album")
        + item("B", "Toby Smith", "tRacK", False)
        + item("C", "Baby Blue")
        + item("D", "Test")
        + "</ul></html>"
    )


def page(kind, name):
    song = {
        "title": "A &amp; B 📀",
        "duration": 3.0009,
        "title_link": "/track/good",
        "file": {"mp3-128": LOCAL if name == "private" else CDN + "/sound.mp3"},
    }
    album = {"current": {"title": "List", "isrc": "Test"}, "artist": "Group", "art_id": 42, "trackinfo": [song]}
    if kind == "album" and name != "empty":
        album["trackinfo"].append(dict(song, title="Second", title_link="/track/two"))
    if name == "empty":
        album["trackinfo"] = []
    if name == "noartist":
        del album["artist"]
    if name == "notitle":
        del song["title"]
    if name in ("broken", "noduration"):
        del song["duration"]
    if name == "nolink":
        del song["title_link"]
    if name == "noart":
        del album["art_id"]
    if name == "longart":
        album["art_id"] = 123456789012
    if name == "nofile":
        del song["file"]
    data = json.dumps(album, ensure_ascii=False).replace('"', "&quot;")
    if name == "badjson":
        data = "<html>"
    if name == "missing":
        data = "{}"
    if name == "absent":
        return "no information"
    return '<script data-tralbum="' + data + '"></script>'


class Server(http.server.ThreadingHTTPServer):
    def get_request(self):
        sock, addr = super().get_request()
        sock.settimeout(12)
        if self.server_port == 443:
            sock = tls.wrap_socket(sock, server_side=True, do_handshake_on_connect=False)
        return sock, addr

    def handle_error(self, request, address):
        if not isinstance(sys.exc_info()[1], (BrokenPipeError, ConnectionResetError, ssl.SSLError)):
            super().handle_error(request, address)


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, body=b"", status=200, cut=False, **headers):
        if isinstance(body, str):
            body = body.encode()
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()
        if cut:
            body = body[:23456]
            self.close_connection = True
        self.wfile.write(body)

    def media(self, name, cut=False):
        data = (ROOT / name).read_bytes()
        if "Range" in self.headers:
            start = int(self.headers["Range"][6:-1])
            return self.reply(data[start:], 206, **{"Content-Range": f"bytes {start}-{len(data) - 1}/{len(data)}"})
        return self.reply(data, cut=cut)

    def do_GET(self):
        case = (work / "active").read_text()
        host = self.headers["host"]
        uri = urlsplit(self.path)
        path = uri.path
        name = path.rstrip("/").split("/")[-1]
        args = parse_qs(uri.query)
        body = self.rfile.read(min(1 << 20, int(self.headers.get("Content-Length", "0")))).decode("latin1")
        with lock:
            counts[case, host, path] += 1
            count = counts[case, host, path]
            with journal.open("a") as log:
                print(json.dumps([case, self.command, self.path, dict(self.headers.items()), body]), file=log)

        if host in ("bandcamp.com", "a.bandcamp.com"):
            if path == "/search":
                return self.reply(results() if args.get("q") != ["no"] else "<html></html>")
            if path.startswith(("/track/", "/album/")):
                if name in ("404", "410", "500"):
                    return self.reply(status=int(name))
                if name == "bad":
                    return self.reply(status=403)
                if name == "redirect":
                    return self.reply(status=302, Location="/track/good")
                return self.reply(page(path.split("/")[1], name))

        if host == "www.twitch.tv" and path == "/":
            if case in ("startup", "tw-key-fail"):
                return self.reply(status=503)
            if case == "tw-no-client":
                return self.reply("<html></html>")
            return self.reply('abc clientId="local" xyz', **{"Set-Cookie": "unique_id=device; Path=/; Secure"})
        if host == "gql.twitch.tv":
            if case in ("tw-404", "tw-403", "play-tw-404"):
                return self.reply(status=int(case[-3:]))
            if case == "play-tw-badauth":
                return self.reply(status=401)
            if case == "tw-html":
                return self.reply("<html>")
            if case == "tw-badjson":
                return self.reply("{")
            if case == "tw-missing":
                return self.reply({"data": None})
            op = json.loads(body)
            if op["operationName"] == "StreamMetadata":
                offline = op["variables"]["channelLogin"] in ("unknown", "offline", "test?x=1")
                return self.reply(
                    dict(
                        data=dict(
                            user=dict(
                                stream=None if offline else {"type": "live"},
                                lastBroadcast={"title": None if case == "tw-notitle" else "Online"},
                            )
                        )
                    )
                )
            token = (
                '{"z":7,"expires":'
                + ("104" if case == "play-tw-expires" and count == 1 else "190")
                + ', "a":"escaped\\u0020value+/="}'
            )
            return self.reply(dict(data=dict(streamPlaybackAccessToken={"signature": "local+/=", "value": token})))
        if host == "usher.ttvnw.net":
            if case == "play-tw-denied":
                return self.reply(status=403)
            lines = ["#EXTM3U"]
            if case != "play-tw-notime":
                lines.append('#EXT-X-TWITCH-INFO:SERVER-TIME="100.500",OTHER="ignored"')
            if case != "play-tw-noquality":
                url = LOCAL if case == "private-tw-list" else CDN + "/list" + str(count)
                lines.extend(
                    [
                        '#EXT-X-STREAM-INF:VIDEO="high"',
                        CDN + "/unused",
                        '#EXT-X-STREAM-INF:BANDWIDTH=4000,VIDEO="audio_only"',
                        url,
                    ]
                )
            lines.extend(["#EXT-X-STREAM-INF:BANDWIDTH=20", CDN + "/unused"])
            return self.reply("\n".join(lines))
        if host == "vimeo.com" and path == "/_next/viewer":
            if case in ("vi-jwt", "play-vi-jwt"):
                return self.reply(status=403)
            return self.reply({"jwt": "local"})
        if host == "api.vimeo.com":
            if case in ("vi-404", "play-vi-old"):
                return self.reply(status=404)
            if case in ("vi-500", "play-vi-api"):
                return self.reply(status=500)
            if case == "vi-badjson":
                return self.reply("<html>")
            video = {
                "name": "Test",
                "uploader": {"name": "Artist"},
                "duration": 3,
                "pictures": {"base_link": "image"},
                "config_url": LOCAL if case == "private-vi-config" else CDN + "/config",
            }
            if case == "vi-unknown":
                del video["duration"]
            if case == "vi-overflow":
                video["duration"] = 9223372036854776
            if case == "vi-noauthor":
                del video["uploader"]
            if case == "vi-notitle":
                del video["name"]
            return self.reply(video)
        if host == "ext.nicovideo.jp":
            if case in ("ni-403", "ni-404"):
                return self.reply(status=int(case[-3:]))
            if case == "ni-deleted":
                return self.reply("<nicovideo_thumb_response><error/></nicovideo_thumb_response>")
            video = "<thumb><title>A &amp;   B</title><user_nickname>Me</user_nickname><length>1:02</length><thumbnail_url>https://audio.test/pic</thumbnail_url></thumb>"
            if case == "ni-missing":
                video = video.replace("user_nickname", "other")
            if case == "ni-time":
                video = video.replace("1:02", "abc")
            if case == "ni-xml":
                video = video.replace("A &amp;   B", "<![CDATA[<Hello>]]>")
            if case == "ni-nested":
                video = "<child>" + video + "</child>"
            if case == "ni-empty":
                video = "<thumb/>"
            return self.reply("<nicovideo_thumb_response>" + video + "</nicovideo_thumb_response>")
        if host == "www.nicovideo.jp":
            if path.startswith("/api/watch/"):
                if case == "play-ni-api":
                    return self.reply(status=403)
                if case in ("play-ni-fallback", "play-ni-page", "play-ni-nohtml", "private-ni-page"):
                    return self.reply({"data": None})
                return self.reply({"data": {} if case == "play-ni-nodata" else WATCH})
            if case == "play-ni-page":
                return self.reply(status=403)
            if case == "play-ni-fallback":
                return self.reply('<div data-api-data="' + html.escape(json.dumps(WATCH)) + '"></div>')
            return self.reply("<!DOCTYPE html>missing")
        if host == "api.dmc.nico":
            if path == "/api/sessions":
                if case == "play-ni-session":
                    return self.reply(status=200)
                content = CDN + "/sound.mp4"
                if case.startswith("heartbeat"):
                    content = CDN + "/long.mp4"
                if case == "private-ni-content":
                    content = LOCAL
                lifetime = 5250 if case.startswith("heartbeat") else 120000
                return self.reply(
                    dict(
                        data={
                            "session": {
                                "id": "local",
                                "content_uri": content,
                                "keep_method": {"heartbeat": {"lifetime": lifetime}},
                            },
                            "counter": 0,
                        }
                    ),
                    201,
                )
            if case == "heartbeat-fail":
                return self.reply(status=403)
            if case in ("heartbeat-cancel", "heartbeat-drop"):
                self.connection.settimeout(2)
                if not self.rfile.read(1):
                    (work / "closed").write_text("yes")
                self.close_connection = True
                return
            return self.reply({"data": {"counter": count}})
        if host == "audio.test":
            if path == "/config":
                if case == "play-vi-config":
                    return self.reply(status=403)
                files = {"hls": {"default_cdn": "example", "cdns": {"example": {"url": CDN + "/base/abc/master.m3u8"}}}}
                if case in ("play-vi-full", "play-vi-cut", "play-vi-seek", "private-vi-progressive"):
                    files["progressive"] = [
                        {"url": LOCAL if case.startswith("private") else CDN + "/sound.mp4"},
                        {"url": CDN + "/unused"},
                    ]
                if case == "play-vi-none":
                    files = {}
                if case == "private-vi-cdn":
                    files["hls"]["cdns"]["example"]["url"] = LOCAL
                return self.reply({"request": {"files": files}})
            if name == "master.m3u8":
                if case == "play-vi-denied":
                    return self.reply(status=401)
                if case == "play-vi-nomedia":
                    return self.reply("#EXTM3U\n")
                if case == "play-vi-missing":
                    return self.reply("#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO\n")
                link = CDN + "/list1" if case == "play-vi-absolute" else "../list1"
                typ = "SUBTITLES" if case == "play-vi-noaudio" else "AUDIO"
                return self.reply(
                    '#EXTM3U\n#EXT-X-MEDIA:TYPE=VIDEO\n#EXT-X-MEDIA:GROUP-ID="lo,fi",TYPE='
                    + typ
                    + ',URI="'
                    + link
                    + '"\n'
                )
            if name.startswith("list"):
                if case.endswith("badlist"):
                    return self.reply(status=403)
                if name == "list1" and case == "play-tw-expires" and count > 1:
                    return self.reply(status=404)
                first = LOCAL if case.endswith("private-part") else "/p0.ts"
                return self.reply(f"#EXTM3U\n#EXTINF:0.1,\n{first}\n#EXTINF:0.1,\n/p1.ts\n#EXT-X-ENDLIST\n")
            if name in ("p0.ts", "p1.ts"):
                if case.endswith("badsegment") and name == "p1.ts":
                    return self.reply(status=403)
                data = (ROOT / "sound.ts").read_bytes()
                mid = len(data) // 376 * 188
                return self.reply(
                    data[:mid] if name == "p0.ts" else data[mid:], cut=case == "play-tw-cut" and name == "p1.ts"
                )
            if name in ("sound.mp3", "sound.mp4", "long.mp4"):
                return self.media(name, cut=case.endswith("-cut") and count == 1)
            return self.reply(status=404)
        return self.reply((ROOT / "signal.wav").read_bytes())

    do_POST = do_GET


work = ROOT / sys.argv[1]
(work / "active").write_text("startup")
journal = work / "requests"
journal.write_text("")
counts = Counter()
lock = threading.Lock()
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(ROOT / "site.crt", ROOT / "site.key")
with Server(("127.0.0.1", 80), Handler) as httpd, Server(("127.0.0.1", 443), Handler) as https:
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    (work / "ready").write_text("yes")
    https.serve_forever()
