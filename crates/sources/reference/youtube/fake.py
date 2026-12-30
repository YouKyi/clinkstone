"""Fake HTTPS service on the loopback only. Logs no token and no sound URL."""

import json
import ssl
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlencode, urlsplit, parse_qs

PROD = ["TVHTML5_SIMPLY", "MWEB", "WEB", "ANDROID_VR", "WEBEMBEDDED", "IOS", "ANDROID_MUSIC", "ANDROID"]
ALL = PROD + ["MUSIC", "TV"]
ID = "0123456789A"
B = "0123456789B"
WEBM = Path("tone.webm")
AAC = Path("tone.m4a")
STATE = Path("active")
HOSTS = [
    "youtubei.googleapis.com",
    "www.youtube.com",
    "music.youtube.com",
    "rr.googlevideo.com",
    "api.github.com",
    "script.test",
    "service.test",
]
COUNTS = {}
OPENS = {}


def sealed():
    """Protected address, as only TV_SAMSUNG receives it. player.js knows how to restore it."""
    url = "https://rr.googlevideo.com/sealed?itag=251&expire=2100000000&n=cba-1"
    fmt = {
        "itag": 251,
        "contentLength": str(WEBM.stat().st_size),
        "bitrate": 128000,
        "mimeType": 'audio/webm; codecs="opus"',
        "signatureCipher": urlencode({"s": "==erutangisxx", "sp": "sig", "url": url}),
    }
    ad = {
        "config": {"adPlacementConfig": {"kind": "AD_PLACEMENT_KIND_START"}},
        "renderer": {"instreamVideoAdRenderer": {"playerVars": "a=b&length_seconds=1"}},
    }
    return {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": ID, "title": "Titre", "author": "Auteur", "lengthSeconds": "8"},
        "streamingData": {"adaptiveFormats": [fmt]},
        "adPlacements": [{"adPlacementRenderer": ad}],
    }


def label(s):
    return {"runs": [{"text": s}, {"text": "ignoré"}]}


def video(id=ID):
    return {
        "videoId": id,
        "lengthText": {"simpleText": "0:08"},
        "title": label("Titre"),
        "isPlayable": False,
        "shortBylineText": label("Auteur"),
        "lengthSeconds": "8",
    }


def search(client):
    if client == "WEB_REMIX":

        def col(*items):
            return {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": list(items)}}}

        item = {
            "flexColumns": [
                col({"text": "Titre", "navigationEndpoint": {"watchEndpoint": {"videoId": ID}}}),
                col({"text": "Auteur"}, {"text": "0:08"}),
            ],
            "thumbnail": {
                "musicThumbnailRenderer": {"thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/cover=small"}]}}
            },
        }
        rows = [{"musicShelfRenderer": {"contents": [{"musicResponsiveListItemRenderer": item}]}}]
    elif client == "ANDROID_MUSIC":
        rows = [{"musicCardShelfRenderer": video()}]
    else:
        key = {"WEB": "videoRenderer", "MWEB": "videoWithContextRenderer"}.get(client, "compactVideoRenderer")
        rows = [
            {"itemSectionRenderer": {"contents": [{key: video()}, {"ad": {}}, {key: {"videoId": B}}, {key: video(B)}]}}
        ]
    content = {"sectionListRenderer": {"contents": rows}}
    if client in ("ANDROID_MUSIC", "WEB_REMIX"):
        content = {"tabbedSearchResultsRenderer": {"tabs": [{"tabRenderer": {"content": content}}]}}
    elif client == "WEB":
        content = {"twoColumnSearchResultsRenderer": {"primaryContents": content}}
    return {"contents": content}


def lockup(cont):
    if cont:
        row = {
            "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": B}}}}}
        }
        return {
            "onResponseReceivedActions": [
                {"appendContinuationItemsAction": {"continuationItems": [{"lockupViewModel": row}]}}
            ]
        }
    meta = {"title": {"content": "Titre"}, "metadataRows": [{}, {"metadataParts": [{"text": {"content": "Auteur"}}]}]}
    overlay = {"thumbnailOverlayTimeStatusRenderer": {"text": label("0:08")}}
    row = {
        "contentId": ID,
        "metadata": {"lockupMetadataViewModel": meta},
        "contentImage": {"thumbnailViewModel": {"overlays": [{}, overlay]}},
    }
    rows = [
        {"lockupViewModel": {}},
        {"lockupViewModel": row},
        {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "suite"}}}},
    ]
    content = {"sectionListRenderer": {"contents": [{"itemSectionRenderer": {"contents": rows}}]}}
    return {
        "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {"content": content}}]}},
        "metadata": {"playlistMetadataRenderer": {"title": "Nouvelle liste"}},
    }


def playlist(client, cont):
    tv = client == "TVHTML5_SIMPLY"
    web = client in ("WEB", "MWEB")
    content = [{"videoRenderer" if tv else "playlistVideoRenderer": video(B if cont else ID)}]
    listing = {"contents": content}
    if cont:
        if web:
            return {"onResponseReceivedActions": [{"appendContinuationItemsAction": {"continuationItems": content}}]}
        return {"continuationContents": {"playlistVideoListContinuation": listing}}
    if web:
        content.append(
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "suite"}}}}
        )
    else:
        listing["continuations"] = [{"nextContinuationData": {"continuation": "suite"}}]
    view = {"playlistVideoListRenderer": listing}
    if web or client == "IOS":
        view = {"itemSectionRenderer": {"contents": [view]}}
    section = {"sectionListRenderer": {"contents": [view]}}
    if not tv:
        section = {
            "twoColumnBrowseResultsRenderer" if client == "WEB" else "singleColumnBrowseResultsRenderer": {
                "tabs": [{"tabRenderer": {"content": section}}]
            }
        }
    info = {
        "header": {"playlistHeaderRenderer": {"title": label("Liste")}, "pageHeaderRenderer": {"pageTitle": "Liste"}},
        "metadata": {"playlistMetadataRenderer": {"title": "Liste"}},
        "contents": section,
    }
    if client == "ANDROID":
        title = "Liste"
        for part in reversed(
            "content.elementRenderer.newElement.type.componentType.model.youtubeModel.viewModel.pageHeaderViewModel.title.dynamicTextViewModel.text.content".split(
                "."
            )
        ):
            title = {part: title}
        info["header"]["pageHeaderRenderer"] = title
    return info


def mix(client):
    listing = {"title": "Mix", "contents": [{"playlistPanelVideoRenderer": video(i)} for i in [ID, B, ID]]}
    key = "twoColumnWatchNextResults" if client == "WEB" else "singleColumnWatchNextResults"
    if client == "ANDROID_MUSIC":
        tab = {
            "tabRenderer": {
                "title": "Up next",
                "content": {"musicQueueRenderer": {"content": {"playlistPanelRenderer": listing}}},
            }
        }
        return {
            "contents": {
                "singleColumnMusicWatchNextResultsRenderer": {
                    "tabbedRenderer": {"watchNextTabbedResultsRenderer": {"tabs": [tab]}}
                }
            }
        }
    return {"contents": {key: {"playlist": {"playlist": listing}}}}


def player(id, client, case, n):
    if case == "private":
        return {"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "This video is private"}}
    if case == "login":
        return {"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Login"}}
    if case == "deleted":
        return {"playabilityStatus": {"status": "ERROR", "reason": "This video is unavailable"}}
    if case == "wrong":
        id = B
    if case == "age":
        return {
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "reason": "This video may be inappropriate for some users",
            }
        }
    if case == "offline":
        return {"playabilityStatus": {"status": "LIVE_STREAM_OFFLINE", "reason": "Absent"}}
    if case == "trailer":
        return {"playabilityStatus": {"status": "LIVE_STREAM_OFFLINE", "errorScreen": {"ypcTrailerRenderer": {}}}}
    if case == "unknown-status":
        return {"playabilityStatus": {"status": "UNKNOWN"}}
    if case == "no-status":
        return {}
    live = case in ("live", "live-cut", "livemeta", "live-rn")
    length = WEBM.stat().st_size
    url = "https://rr.googlevideo.com/audio?itag=251&expire=" + ("1" if case == "expired" and n <= 2 else "2100000000")
    if case in ("host-open", "host-cut") and client == "ANDROID_VR":
        url = url.replace("/audio?", "/native?")
    if case.startswith("fresh"):
        url = url.split("&expire=")[0]
    fmt = {
        "url": url,
        "itag": 251,
        "contentLength": str(length),
        "bitrate": 128000,
        "mimeType": 'audio/webm; codecs="opus"',
    }
    if case == "switch" and client == "IOS":
        fmt["itag"] = 250
    if case == "cross" and client == "IOS":
        fmt = {
            "url": "https://rr.googlevideo.com/aac?itag=140",
            "itag": 140,
            "contentLength": str(AAC.stat().st_size),
            "mimeType": 'audio/mp4; codecs="mp4a.40.2"',
        }
    if live:
        fmt = {
            "url": "https://rr.googlevideo.com/live?itag=140",
            "itag": 140,
            "mimeType": 'audio/mp4; codecs="mp4a.40.2"',
        }
        if case == "live-rn":
            fmt["url"] += "&rn=27"
    formats = [fmt]
    if case in ("original", "descriptive"):
        name = "French ORIGINAL" + (" descriptive" if case == "descriptive" else "")
        formats.append(
            {
                **fmt,
                "itag": 250,
                "url": url.replace("/audio?", "/original?"),
                "bitrate": 80000,
                "audioTrack": {"audioIsDefault": False, "displayName": name},
            }
        )
    info = {"videoId": id, "title": "Titre", "author": "Auteur", "lengthSeconds": "8", "isLive": live}
    if case == "visitor-copy":
        info["trackingParams"] = {"url": "https://www.youtube.com/track?v=visitor-fake"}
    if case == "cover":
        info["thumbnail"] = {"thumbnails": [{"url": "https://i.ytimg.com/vi/" + id + "/maxresdefault.jpg"}]}
    if case == "noauthor":
        del info["author"]
    if case == "zerolength":
        info["lengthSeconds"] = "0"
    status = {"status": "LOGIN_REQUIRED", "reason": "Login"} if case == "unchecked" else {"status": "OK"}
    result = {"playabilityStatus": status, "videoDetails": info, "streamingData": {"adaptiveFormats": formats}}
    if case in ("micro", "micro-owner", "untitled"):
        del info["title"], info["author"]
        if case == "micro":
            result["microformat"] = {
                "playerMicroformatRenderer": {"title": {"simpleText": "Titre"}, "ownerChannelName": "Auteur"}
            }
        elif case == "micro-owner":
            result["microformat"] = {
                "playerMicroformatRenderer": {"title": {"title": "Titre"}, "pageOwnerDetails": {"name": "Auteur"}}
            }
    return result


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def setup(self):
        super().setup()
        self.connection.settimeout(8)

    def reply(self, data=b"", status=200, mime="application/json", headers=None):
        if not isinstance(data, bytes):
            data = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Set-Cookie", "test=ignored")
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if data:
            when = time.time_ns()
            self.wfile.write(data)
            if mime == "audio/webm":
                with open("writes", "a") as out:
                    print(self.label, when, file=out)

    def do_GET(self):
        self.handle_api({})

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        assert 0 <= n <= 131072
        self.handle_api(json.loads(self.rfile.read(n)))

    def handle_api(self, body):
        parsed = urlsplit(self.path)
        path = parsed.path
        query = parse_qs(parsed.query)
        host = self.headers["host"].split(":")[0]
        assert host in HOSTS
        label = STATE.read_text().strip() if STATE.exists() else "boot"
        control = Path("/result/host-case")
        if control.exists():
            label = control.read_text().strip()
        self.label = label
        case = label.split("/")[-1]
        client = body.get("context", {}).get("client", {}).get("clientName")
        count = COUNTS[(label, path)] = COUNTS.get((label, path), 0) + 1
        obs = {
            "name": label,
            "host": host,
            "path": path,
            "method": self.command,
            "client": client,
            "ua": self.headers.get("User-Agent"),
            "type": self.headers.get("Content-Type"),
            "cookie": "Cookie" in self.headers,
            "authorization": self.headers.get("Authorization") == "Bearer access-fake",
            "track": self.headers.get("Authorization") == "Bearer per-track",
            "visitor": self.headers.get("X-Goog-Visitor-Id") == "visitor-fake",
            "pot": query.get("pot") == ["pot-fake"],
            "range": query.get("range"),
            "rn": query.get("rn"),
            "sq": query.get("sq"),
        }
        if path.startswith("/youtubei/"):
            obs["pot_json"] = body.pop("serviceIntegrityDimensions", {}).get("poToken") == "pot-fake"
            body.get("context", {}).get("client", {}).pop("visitorData", None)
            obs["body"] = body
            obs["pretty"] = query.get("prettyPrint")
        with open("requests", "a") as out:
            print(json.dumps(obs), file=out)
        if host == "api.github.com":
            return self.reply([])
        if path == "/":
            return self.reply(
                b'ytcfg.set({"INNERTUBE_API_KEY":"unused","INNERTUBE_CONTEXT":{"client":{"clientVersion":"9.99"}}});',
                200,
                "text/html",
            )
        if path == "/embed/":
            if case in ("foreign", "allowed"):
                return self.reply(b'{"jsUrl":"https://script.test/player.js"}', 200, "text/html")
            return self.reply(b'{"jsUrl":"/player.js"}', 200, "text/html")
        if path.startswith("/embed/"):
            return self.reply(b'{"encryptedHostFlags":"flags"}', 200, "text/html")
        if path == "/player.js":
            if case == "redirect":
                return self.reply(b"", 302, headers={"Location": "https://service.test/other.js"})
            if case == "badjs":
                time.sleep(0.1)
                return self.reply(b"!", 200, "text/javascript")
            if case == "sealed":
                return self.reply(Path("/src/player.js").read_bytes(), 200, "text/javascript")
            return self.reply(b"var cfg={signatureTimestamp:20403};", 200, "text/javascript")
        if path == "/watch_videos":
            if case == "noredirect":
                return self.reply({})
            return self.reply(b"", 302, headers={"Location": "https://www.youtube.com/watch?v=" + B + "&list=PLdemo"})
        if path == "/watch":
            return self.reply({})
        if path.endswith("/visitor_id"):
            return self.reply({"responseContext": {"visitorData": "visitor-fake"}})
        if path == "/sealed":
            valid = query.get("n") == ["1-abc"] and query.get("sig") == ["signature=="] and "s" not in query
            if not valid or time.monotonic() < OPENS[label] + 1:
                return self.reply(b"", 403)
            start, stop = map(int, query["range"][0].split("-"))
            return self.reply(WEBM.read_bytes()[start : stop + 1], 200, "audio/webm")
        if path.endswith("/player") and case == "sealed":
            stamp = (
                body["playbackContext"]["contentPlaybackContext"].get("signatureTimestamp")
                if "playbackContext" in body
                else None
            )
            if client != "TVHTML5" or stamp != "20802001":
                return self.reply(player(ID, client, "login", count))
            OPENS[label] = time.monotonic()
            return self.reply(sealed())
        if path.endswith("/player"):
            if case == "host-load" and client == "ANDROID_VR":
                return self.reply({}, 429)
            if case in ("profiles-open", "profiles-cut"):
                if client in ("ANDROID_VR", "ANDROID_MUSIC"):
                    return self.reply(player(body["videoId"], client, "login", count))
                if client == "ANDROID":
                    return self.reply({"broken": True})
            if case == "empty-post" and count <= 4:
                self.close_connection = True
                return
            if case == "pot-copy" and obs["pot_json"]:
                return self.reply({"playabilityStatus": {"status": "ERROR", "reason": "refused pot-fake"}})
            if (
                case in ("http", "tv-refused", "priority-error", "gate-diagnostics")
                or (case == "priority-next" and count == 1)
                or (case.startswith("fail-") and count <= int(case[5:]))
            ):
                return self.reply({}, 429)
            if case == "echo" and obs["track"]:
                return self.reply({"playabilityStatus": {"status": "ERROR", "reason": "per-track"}})
            return self.reply(player(body["videoId"], client, case, count))
        if (
            case.startswith(("mix-fail-", "search-fail-", "list-fail-"))
            and path.endswith(("/next", "/search", "/browse"))
            and count <= int(case.split("-")[-1])
        ):
            return self.reply({}, 429)
        if path.endswith("/search"):
            if case == "music-fail":
                return self.reply({}, 429)
            if case == "empty-errors" and count > 1:
                return self.reply({}, 429)
            if case == "empty" or (case in ("empty-next", "empty-errors") and count == 1):
                return self.reply({"contents": {"sectionListRenderer": {"contents": []}}})
            if case == "missing" and count == 1:
                return self.reply({})
            return self.reply(search(client))
        if path.endswith("/browse"):
            if case == "alert":
                return self.reply({"alerts": [{"alertRenderer": {"type": "ERROR", "text": {"simpleText": "Denied"}}}]})
            if case == "lockup":
                if client != "WEB":
                    return self.reply({}, 429)
                return self.reply(lockup("continuation" in body))
            if body.get("browseId") == "VLPLpages" or body.get("continuation") in ("pages2", "pages3"):
                if client != "WEB" or Path("fail-page").exists():
                    return self.reply({}, 400)
                token = body.get("continuation")
                page = playlist(client, bool(token))
                if not token:
                    return self.reply(json.loads(json.dumps(page).replace('"suite"', '"pages2"')))
                if token == "pages2":
                    rows = page["onResponseReceivedActions"][0]["appendContinuationItemsAction"]["continuationItems"]
                    rows.append({"playlistVideoRenderer": video(ID)})
                    rows.append(
                        {
                            "continuationItemRenderer": {
                                "continuationEndpoint": {"continuationCommand": {"token": "pages3"}}
                            }
                        }
                    )
                return self.reply(page)
            page = playlist(client, "continuation" in body)
            if case == "header" and "header" in page:
                del page["header"]["playlistHeaderRenderer"], page["metadata"]
            return self.reply(page)
        if path.endswith("/next"):
            return self.reply(mix(client))
        if path.startswith("/o/oauth2/"):
            assert body.get("client_id") == "fake"
        if path == "/o/oauth2/device/code":
            return self.reply(
                {
                    "verification_url": "https://www.youtube.com/activate",
                    "user_code": "user-fake",
                    "device_code": "device-fake",
                    "interval": 1,
                }
            )
        if path == "/o/oauth2/token":
            if case in ("expired_token", "access_denied"):
                return self.reply({"error": case})
            if case == "bad-device":
                return self.reply({"error": "access-fake"})
            if body.get("refresh_token") == "denied":
                return self.reply({}, 400)
            if "code" in body and count == 1:
                return self.reply({"error": "authorization_pending"})
            return self.reply(
                {
                    "access_token": "access-fake",
                    "token_type": "Bearer",
                    "refresh_token": "refresh-fake",
                    "expires_in": 300,
                }
            )
        if path == "/aac":
            start, stop = map(int, query["range"][0].split("-"))
            return self.reply(AAC.read_bytes()[start : stop + 1], 200, "audio/mp4")
        if path == "/native":
            if case == "host-cut" and count == 1:
                start, stop = map(int, query["range"][0].split("-"))
                data = WEBM.read_bytes()[start : stop + 1]
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Content-Type", "audio/webm")
                self.end_headers()
                self.wfile.write(data[: len(data) // 2])
                for _ in range(500):
                    if Path("/result/cut").exists():
                        break
                    time.sleep(0.01)
                self.close_connection = True
                return
            return self.reply(b"", 403)
        if path in ("/audio", "/original"):
            if case == "gate-all" or case == "gate-once" and count == 1:
                return self.reply(b"", 403)
            if (case in ("gate", "gate-token", "profiles-open") or case.startswith("denied")) and count <= 2:
                return self.reply(b"", 403)
            if case in ("cut", "profiles-cut") and count == 1:
                start, stop = map(int, query["range"][0].split("-"))
                data = WEBM.read_bytes()[start : stop + 1]
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Content-Type", "audio/webm")
                self.end_headers()
                self.wfile.write(data[:8192])
                self.close_connection = True
                return
            if (case == "cut" and count == 2) or (case == "profiles-cut" and count in (2, 3)):
                return self.reply(b"", 403)
            if (
                case in ("switch", "fallback", "cross", "gate-busy")
                and count in (2, 3)
                or case == "seek"
                and count <= 2
            ):
                return self.reply(b"", 403)
            if case in ("expired", "refused") and count == 1 or case in ("middle", "busy") and count == 2:
                return self.reply(b"", 403)
            if case == "unavailable" and count == 1:
                return self.reply(b"", 503)
            if case == "blocked":
                time.sleep(4)
                return self.reply({}, 403)
            start, stop = map(int, query["range"][0].split("-"))
            return self.reply(WEBM.read_bytes()[start : stop + 1], 206 if case == "partial" else 200, "audio/webm")
        if path == "/live":
            attempt = count
            if case == "live-cut" and count > 1:
                if count == 2:
                    time.sleep(5)
                    self.close_connection = True
                    return
                if count == 3:
                    return self.reply(b"", 503)
                count = max(2, count - 3)
            if count > 3:
                # The end with an empty body stays normal, even if the address has just expired.
                status = (403 if count % 2 else 404) if case == "live-cut" else 204
                return self.reply(b"", status)
            # Version, flags, two empty strings and four 32-bit fields of the emsg box.
            meta = bytes(22) + f"Sequence-Number: {count + 10}\r\nTarget-Duration-Us: 1000000\r\n".encode()
            data = (8 + len(meta)).to_bytes(4, "big") + b"emsg" + meta + Path("segment.mp4").read_bytes()
            if case == "live-cut" and attempt == 4:
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data[:8192])
                self.close_connection = True
                return
            if case == "live-cut" and attempt == 5:
                assert self.headers.get("Range") == "bytes=8192-"
            return self.reply(data, 200, "audio/mp4")
        return self.reply({}, 404)


if __name__ == "__main__":
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain("leaf.pem", "key.pem")
    server = ThreadingHTTPServer(("127.0.0.1", 443), Handler)
    server.socket = ctx.wrap_socket(server.socket, server_side=True)
    server.serve_forever()
