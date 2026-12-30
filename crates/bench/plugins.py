"""Same HTTP and WebSocket conversation on both servers, without Internet."""

import base64
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import socket
import ssl
import struct
import subprocess
import sys
import time
from urllib.parse import parse_qs, quote, urlsplit

sys.path.insert(0, "/src/youtube")
import fake

# Example A from 30-sources.
RADIO = "QAAAbQMADVVua25vd24gdGl0bGUADlVua25vd24gYXJ0aXN0f/////////8AFWh0dHA6Ly9yLmV4YW1wbGUvbGl2ZQEBABVodHRwOi8vci5leGFtcGxlL2xpdmUAAAAEaHR0cAADbXAzAAAAAAAAAAA="
REQUESTS = Path("plugin-requests")
MUSIC = "0123456789C"


class Site(fake.Handler):
    def handle_api(self, body):
        url = urlsplit(self.path)
        q = parse_qs(url.query)
        if url.path == "/api/search":
            title = q["track_name"][0]
            assert q["artist_name"]
            with REQUESTS.open("a") as out:
                print("lrclib", title, file=out)
            if title == "fail":
                return self.reply({"error": "private-fixture"}, 500)
            if title == "mute":
                time.sleep(9)
                self.close_connection = True
                return
            if title == "empty":
                return self.reply([])
            text = "[00:00.00] foo\n[00:02.00] bar"
            if title == "Unknown title" and not Path("perf").exists():
                text = "[00:00.00] <00:00.00>foo <00:00.50>bar"
            if Path("perf").exists():
                text = "\n".join(f"[00:{i / 2:05.2f}] {i}" for i in range(50))
            return self.reply([dict(plainLyrics="foo bar", syncedLyrics=text)])
        if url.path == "/api/skipSegments":
            video = q["videoID"][0]
            assert json.loads(q["categories"][0]) == ["sponsor"]
            with REQUESTS.open("a") as out:
                print("segments", video, file=out)
            if Path("segment-status").exists():
                return self.reply({}, int(Path("segment-status").read_text()))
            return self.reply([dict(segment=[0, 1.25], category="sponsor")])
        if url.path == "/complete/search":
            if q["q"] == ["fail"]:
                return self.reply({"error": "private-fixture"}, 500)
            return self.reply(b'["test",[["sample",0,[512]]]]')
        if self.headers["host"].split(":")[0] == "music.youtube.com":
            if url.path.endswith("/next"):
                with REQUESTS.open("a") as out:
                    print("youtube", body["videoId"], file=out)
                if body["videoId"] != MUSIC:
                    return self.reply({})
                tab = dict(tabRenderer=dict(endpoint=dict(browseEndpoint=dict(browseId="fixture"))))
                result = dict(tabbedRenderer=dict(watchNextTabbedResultsRenderer=dict(tabs=[{}, tab])))
                return self.reply(dict(contents=dict(singleColumnMusicWatchNextResultsRenderer=result)))
            if url.path.endswith("/browse"):
                shelf = dict(description=dict(runs=[dict(text="Test")]), footer=dict(runs=[dict(text="Fixture")]))
                section = dict(contents=[dict(musicDescriptionShelfRenderer=shelf)])
                return self.reply(dict(contents=dict(sectionListRenderer=section)))
            if url.path.endswith("/music/get_search_suggestions"):
                row = dict(searchSuggestionRenderer=dict(suggestion=dict(runs=[dict(text="a "), dict(text="b")])))
                return self.reply(dict(contents=[dict(searchSuggestionsSectionRenderer=dict(contents=[row]))]))
        if url.path == "/youtubei/v1/search" and body.get("query") in (fake.ID, fake.B):
            video = body["query"]
            with REQUESTS.open("a") as out:
                print("chapters", video, file=out)
            if video == fake.B:
                self.close_connection = True
                return
            if Path("hold").exists():
                Path("waiting").touch()
                for _ in range(250):
                    if not Path("hold").exists():
                        break
                    time.sleep(0.01)
                else:
                    Path("blocked").touch()
                Path("released").touch()
            cards = [
                dict(
                    macroMarkersListItemRenderer=dict(
                        title=fake.label("A"), timeDescription={"runs": [{"text": "0:00"}]}
                    )
                )
            ]
            meta = dict(expandedContent=dict(horizontalCardListRenderer=dict(cards=cards)))
            vr = dict(videoId=video, expandableMetadata=dict(expandableMetadataRenderer=meta))
            section = dict(itemSectionRenderer=dict(contents=[dict(videoRenderer=vr)]))
            root = dict(primaryContents=dict(sectionListRenderer=dict(contents=[section])))
            return self.reply(dict(contents=dict(twoColumnSearchResultsRenderer=root)))
        return super().handle_api(body)


def serve():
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
            "tone.webm",
        ],
        check=True,
        timeout=15,
    )
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain("site.crt", "site.key")
    with fake.ThreadingHTTPServer(("0.0.0.0", 443), Site) as server:
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        server.serve_forever()


def track(video, title="title"):
    def string(value):
        return len(value).to_bytes(2, "big") + value.encode()

    # The duration of the 8 s WebM includes the codec delay in the container.
    data = (
        b"\x03"
        + string(title)
        + string("author")
        + struct.pack(">q", 8008)
        + string(video)
        + b"\0\1"
        + string("https://www.youtube.com/watch?v=" + video)
        + b"\0\0"
        + string("youtube")
        + b"\0" * 8
    )
    return base64.b64encode((0x40000000 + len(data)).to_bytes(4, "big") + data).decode()


def check(host, mode):
    password = os.environ["LAVALINK_SERVER_PASSWORD"]
    REQUESTS.write_text("")
    records = []
    sid = "-"
    expected = json.loads(Path(mode).read_text()) if host == "rust" else None

    def compare(record):
        if expected is not None:
            want = expected[len(records)]
            assert record == want, (len(records), str(want)[:1500], str(record)[:1500])
        records.append(record)

    def position(track_data, value, paused_end=False):
        raw = base64.b64decode(track_data["encoded"])
        encoded = int.from_bytes(raw[-8:], "big")
        info = track_data["info"].pop("position")
        if paused_end and host == "reference":
            # PLY-037. Java encodes the track before reading the position again for info.
            # Between the two, the seek can give way to the last played frame.
            print(host, "end while paused, encoding and info", encoded, info)
            assert (encoded, info) in ((value, value), (value, 0), (0, 0))
        else:
            assert (encoded, info) == (value, value)
        track_data["encoded"] = base64.b64encode(raw[:-8]).decode()

    def call(method, path, body=None, extension=False, timeout=15):
        conn = HTTPConnection(host, 2333, timeout=timeout)
        try:
            conn.request(
                method,
                "/v4/" + path,
                None if body is None else json.dumps(body),
                {"Authorization": password, "Content-Type": "application/json"},
            )
            res = conn.getresponse()
            raw = res.read(1 << 20)
            assert len(raw) < 1 << 20
            data = json.loads(raw) if raw else None
        finally:
            conn.close()
        if path == "info":
            assert res.status == 200
            data = {k: data[k] for k in ("filters", "plugins", "sourceManagers")}
        elif res.status >= 400:
            assert data.pop("timestamp") > 0
            data["path"] = data["path"].replace("/" + sid + "/", "/ID/")
        elif method == "PATCH" and "/players/" in path:
            assert res.status == 200
            data["state"].pop("time")
            if "track" in body:
                # The seek can come before or after the PATCH returns.
                at = data["state"].pop("position")
                assert at in ((0, 1250) if data["guildId"] in ("52", "53", "70") else (0,))
                if data["track"]:
                    position(data["track"], at)
        if not extension:
            compare([method, path.replace("/" + sid, "/ID"), res.status, data])
        return res.status, data

    for _ in range(230):
        try:
            call("GET", "info")
            break
        except OSError:
            time.sleep(0.2)
    else:
        raise RuntimeError("startup " + host)

    def connect(resume=""):
        header = "Session-Id: " + resume + "\r\n" if resume else ""
        ws = socket.create_connection((host, 2333), 6)
        key = base64.b64encode(os.urandom(16)).decode()
        ws.sendall(
            (
                "GET /v4/websocket HTTP/1.1\r\nHost: test\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                "Sec-WebSocket-Version: 13\r\nUser-Id: 1\r\nClient-Name: bench/1\r\nAuthorization: "
                + password
                + "\r\nSec-WebSocket-Key: "
                + key
                + "\r\n"
                + header
                + "\r\n"
            ).encode()
        )
        stream = ws.makefile("rb")
        assert b" 101 " in stream.readline(4096)
        while stream.readline(4096) != b"\r\n":
            pass
        return ws, stream

    ws, stream = connect()

    def frame():
        kind, size = stream.read(2)
        assert kind == 129 and size <= 126
        if size == 126:
            size = int.from_bytes(stream.read(2), "big")
        return json.loads(stream.read(size))

    def next_event():
        while True:
            msg = frame()
            if msg["op"] == "event":
                return msg

    def event(name, extra=False):
        msg = next_event()
        assert msg["type"] == name, (host, name, msg)
        if name == "TrackEndEvent" and msg["guildId"] == "52":
            # PC-055. The kept seek also shows in the v3 encoding of the stopped track.
            position(msg["track"], 1250 if host == "rust" else 0)
        if name == "TrackEndEvent" and msg["guildId"] == "53":
            position(msg["track"], 1250, paused_end=True)
        if name == "TrackEndEvent" and msg["track"]["info"]["title"] == "both":
            position(msg["track"], 3000, paused_end=True)
        if extra and name == "SegmentSkipped":
            assert msg["segment"] == dict(category="sponsor", start=0, end=1250)
        elif not extra:
            compare(msg)

    sid = frame()["sessionId"]
    base = "sessions/" + sid + "/players/"
    player = base + "42"
    sub = player + "/lyrics/subscribe"
    sb = player + "/sponsorblock/categories"
    assert not REQUESTS.read_text()
    for path in (
        "loadsearch",
        "loadsearch?query=hello",
        "lyrics",
        "lyrics?track=abc",
        "lyrics?track=QUJD",
        "lyrics?track=xxx-",
        "lyrics?track=",
        "lyrics?track=x&skipTrackSource=wat",
        "sessions/missing/players/42/track/lyrics",
        base + "x/track/lyrics",
        player + "/track/lyrics",
        base + "x/sponsorblock/categories",
        sb,
    ):
        call("GET", path)
    for method in ("POST", "DELETE"):
        call(method, "sessions/missing/players/42/lyrics/subscribe")
        call(method, sub)
    for method in ("GET", "PUT", "DELETE"):
        call(method, "sessions/missing/players/42/sponsorblock/categories", [])
    for values in ({}, [1, True, "sponsor"], [], ["sponsor", "intro", "intro", "x"]):
        call("PUT", sb, values)
        call("GET", sb)
    call("DELETE", sb)
    call("GET", sb)
    call("PATCH", player, {})
    call("GET", player + "/track/lyrics")
    call("POST", sub)
    call("DELETE", sub)
    for settings in (
        {"other": {}},
        {"echo": {"echoLength": -1}},
        {"normalization": {"maxAmplitude": 2}},
        {"low-pass": {}},
        {"high-pass": 2},
        {"low-pass": {"cutoffFrequency": 0}},
    ):
        call("PATCH", player, {"filters": {"pluginFilters": settings}})
    call("PUT", sb, ["sponsor"])
    call("DELETE", player)
    call("GET", sb)
    assert not REQUESTS.read_text()
    if mode in ("fallback", "disabled"):
        _, data = call("GET", "lyrics?track=" + quote(track(MUSIC), safe=""))
        assert data["sourceName"] == "youtube"
        assert REQUESTS.read_text().splitlines() == ["youtube " + MUSIC]
        extra = mode == "fallback" and host == "rust"
        status, data = call("GET", "lyrics?track=" + quote(track(fake.ID), safe=""), extension=mode == "fallback")
        assert status == (200 if extra else 204), data
        assert REQUESTS.read_text().splitlines()[1:] == ["youtube " + fake.ID] + (["lrclib title"] if extra else [])
    elif mode == "standalone":
        assert call("GET", "lyrics?track=" + quote(track(fake.ID), safe=""))[0] == 500
        status, data = call("GET", "lyrics?track=" + quote(RADIO, safe=""), extension=True)
        if host == "rust":
            assert status == 200 and data["lines"][0]["words"] == [
                dict(word="foo", timestamp=0),
                dict(word="bar", timestamp=500),
            ]
        else:
            assert status == 500 and data["message"].endswith("No lyrics managers registered")
    else:
        for types in ("text", "text,%20text,invalid", "unknown", "track", "track,text"):
            call("GET", "loadsearch?query=ytsearch:test&types=" + types)
        call("GET", "loadsearch?query=ytmsearch:test&types=text")
        for skip in ("false", "true"):
            REQUESTS.write_text("")
            _, result = call("GET", "lyrics?track=" + quote(track(MUSIC), safe="") + "&skipTrackSource=" + skip)
            assert result["sourceName"] == ("LRCLIB" if mode == "all" else "youtube"), result
            compare(REQUESTS.read_text().splitlines())
        for title in ("title", "empty"):
            REQUESTS.write_text("")
            status, _ = call("GET", "lyrics?track=" + quote(track(fake.ID, title), safe=""))
            assert status == (204 if title == "empty" else 200)
            compare(REQUESTS.read_text().splitlines())
        REQUESTS.write_text("")
        for idx, video in enumerate([fake.ID, fake.B, fake.ID, fake.ID, fake.B]):
            p = base + str(51 + idx)
            if idx in (1, 2):
                call("PUT", p + "/sponsorblock/categories", ["sponsor"])
            if idx == 3:
                call("PATCH", p, {})
                call("POST", p + "/lyrics/subscribe")
            encoded = track(video, "empty" if idx == 4 else "title")
            call("PATCH", p, {"paused": True, "track": {"encoded": encoded}})
            event("TrackStartEvent")
            if idx == 0:
                assert not REQUESTS.read_text()
            if idx in (1, 2):
                event("SegmentsLoaded")
                if idx == 2:
                    event("ChaptersLoaded")
                    event("SegmentSkipped")
                    event("ChapterStarted")
                elif host == "rust":
                    event("SegmentSkipped", extra=True)
                assert "chapters " + video in REQUESTS.read_text()
                assert call("GET", p, extension=True)[1]["state"]["position"] == (
                    1250 if host == "rust" or idx == 2 else 0
                )
            if idx == 3:
                event("LyricsFoundEvent")
                event("LyricsLineEvent")
                call("GET", p + "/track/lyrics?skipTrackSource=true")
            if idx == 4:
                call("POST", p + "/lyrics/subscribe")
                event("LyricsNotFoundEvent")
            call("PATCH", p, {"track": {"encoded": None}})
            event("TrackEndEvent")
        if mode == "all":
            call("GET", "loadsearch?query=ytsearch:fail&types=text")
            for idx, title in enumerate(("fail", "mute")):
                p = base + str(65 + idx)
                call("PATCH", p, {})
                call("POST", p + "/lyrics/subscribe")
                encoded = track(fake.ID, title)
                REQUESTS.write_text("")
                call("PATCH", p, {"paused": True, "track": {"encoded": encoded}})
                event("TrackStartEvent")
                for path in ("lyrics?track=" + quote(encoded, safe=""), p + "/track/lyrics"):
                    assert call("GET", path)[0] == 500
                assert REQUESTS.read_text().splitlines() == ["lrclib " + title] * 3
                call("PATCH", p, {"track": {"encoded": None}})
                event("TrackEndEvent")

            # The YouTube POST must not delay the first line.
            p = base + "70"
            call("PATCH", p, {})
            call("PUT", p + "/sponsorblock/categories", ["sponsor"])
            call("POST", p + "/lyrics/subscribe")
            if host == "rust":
                Path("hold").touch()
            call("PATCH", p, {"paused": True, "track": {"encoded": track(fake.ID, "both")}})
            event("TrackStartEvent")
            lines, segments = [], []
            for _ in range(6):
                msg = next_event()
                if msg["type"].startswith("Lyrics"):
                    lines.append(msg)
                    if host == "rust" and len(lines) == 2:
                        assert not Path("blocked").exists()
                        Path("hold").unlink()
                else:
                    segments.append(msg)
            assert [v["type"] for v in lines] == ["LyricsFoundEvent", "LyricsLineEvent"]
            assert [v["type"] for v in segments] == [
                "SegmentsLoaded",
                "ChaptersLoaded",
                "SegmentSkipped",
                "ChapterStarted",
            ]
            compare([lines, segments])
            call("PATCH", p, {"position": 3000})
            msg = next_event()
            assert msg["type"] == "LyricsLineEvent" and msg["lineIndex"] == 1 and msg["skipped"], msg
            compare(msg)
            call("PATCH", p, {"track": {"encoded": None}})
            event("TrackEndEvent")
            for name in ("released", "waiting"):
                Path(name).unlink(missing_ok=True)

            # Resume of the same session, the player stays, both subscriptions disappear.
            call("PATCH", "sessions/" + sid, {"resuming": True, "timeout": 30})
            stream.close()
            ws.close()
            time.sleep(0.35)
            ws, stream = connect(sid)
            ready = frame()
            assert ready["sessionId"] == sid and ready["resumed"]
            # The ready can come before the plugin's onWebSocketOpen callback.
            categories = p + "/sponsorblock/categories"
            start = time.monotonic()
            last = None
            while (remaining := start + 5 - time.monotonic()) > 0:
                result = call("GET", categories, extension=True, timeout=remaining)
                if result != last:
                    print(host, "SponsorBlock", round(time.monotonic() - start, 3), *result, flush=True)
                    last = result
                if result[0] == 404:
                    break
                time.sleep(min(0.05, remaining))
            compare(["GET", categories.replace("/" + sid, "/ID"), *last])
            assert last[0] == 404, last
            REQUESTS.write_text("")
            call("PATCH", p, {"paused": True, "track": {"encoded": track(fake.ID)}})
            event("TrackStartEvent")
            call("PATCH", p, {"track": {"encoded": None}})
            event("TrackEndEvent")
            assert not REQUESTS.read_text()
            if host == "rust":
                for values, expected_status in ((["a" * 64] * 32, 200), (["a"] * 33, 400), (["a" * 65], 400)):
                    assert call("PUT", categories, values, extension=True)[0] == expected_status
                call("PUT", categories, ["sponsor"], extension=True)
                for status in (404, 500):
                    REQUESTS.write_text("")
                    Path("segment-status").write_text(str(status))
                    call("PATCH", p, {"paused": True, "track": {"encoded": track(fake.ID)}}, extension=True)
                    event("TrackStartEvent", extra=True)
                    for _ in range(150):
                        if "segments " in REQUESTS.read_text():
                            break
                        time.sleep(0.01)
                    assert "segments " in REQUESTS.read_text()
                    if status == 404:
                        event("ChaptersLoaded", extra=True)
                        event("ChapterStarted", extra=True)
                    else:
                        time.sleep(0.2)
                    call("PATCH", p, {"track": {"encoded": None}}, extension=True)
                    event("TrackEndEvent", extra=True)
                Path("segment-status").unlink()

        if host == "rust":
            # PC-062. The POST waits for the track replacement, never the reverse.
            p = base + "60"
            Path("hold").touch()
            call("PUT", p + "/sponsorblock/categories", ["sponsor"], extension=True)
            call("PATCH", p, {"paused": True, "track": {"encoded": track(fake.ID)}}, extension=True)
            event("TrackStartEvent", extra=True)
            event("SegmentsLoaded", extra=True)
            for _ in range(100):
                if Path("waiting").exists():
                    break
                time.sleep(0.01)
            assert Path("waiting").exists() and not Path("blocked").exists()
            call("DELETE", p + "/sponsorblock/categories", extension=True)
            call("PATCH", p, {"track": {"encoded": track(fake.B)}}, extension=True)
            event("TrackEndEvent", extra=True)
            event("TrackStartEvent", extra=True)
            Path("hold").unlink()
            for _ in range(100):
                if Path("released").exists():
                    break
                time.sleep(0.01)
            assert Path("released").exists() and not Path("blocked").exists()
            assert call("GET", p, extension=True)[1]["state"]["position"] == 0
            call("PATCH", p, {"track": {"encoded": None}}, extension=True)
            event("TrackEndEvent", extra=True)
    if expected is None:
        Path(mode).write_text(json.dumps(records))
    else:
        assert len(records) == len(expected)
    print(host, mode, len(records), "responses and events")


if sys.argv[1] == "serve":
    serve()
else:
    check(*sys.argv[1:])
