"""TLS sites of the replay. No secret and no full URL in the log."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import ssl
import sys
import time
from urllib.parse import parse_qs, urlsplit

work = Path("/work") / sys.argv[1]
journal = work / "requests"
journal.write_text("")
(work / "active").write_text("startup")
audio = "https://audio.test/"
pic = audio + "pic"
title = "Test é 🎧"
artist = "Artiste"


class Site(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, value, status=200, **headers):
        if not isinstance(value, bytes):
            value = json.dumps(value, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(value)))
        for k, v in headers.items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(value)

    def do_GET(self):
        host = self.headers["host"].split(":")[0]
        u = urlsplit(self.path)
        p = u.path
        params = parse_qs(u.query, keep_blank_values=True)
        body = self.rfile.read(min(65536, int(self.headers.get("content-length", 0))))
        if body.startswith(b"{"):
            body = json.loads(body)
        else:
            body = body.decode()
        case = (work / "active").read_text()
        if "access_token" in params:
            assert params.pop("access_token") == ["fixture2" if case in ("patch-vk", "play-vk") else "fixture"]
        for key in ("api_token", "request_ts", "request_sig"):
            params.pop(key, None)
        if host == "api.spotify.com":
            assert self.headers["authorization"] == "Bearer fixture"
        if host == "api.tidal.com":
            assert self.headers["x-tidal-token"] == "fixture"
        if host == "www.qobuz.com":
            assert self.headers["x-user-auth-token"] == "fixture" and self.headers["x-app-id"] == "fixture"
        if host == "api.music.yandex.net":
            assert self.headers["authorization"] == "OAuth fixture"
        if host == "api.music.apple.com":
            assert self.headers["origin"] == "https://music.apple.com"
        with journal.open("a") as log:
            print(json.dumps([case, self.command, host, p, params, body], sort_keys=True), file=log)

        if p in ("/sound.mp3", "/sound.mp4", "/v1/tts"):
            return self.send(Path("/work", "sound.mp4" if p.endswith("mp4") else "sound.mp3").read_bytes())
        if p == "/preview.m3u8":
            return self.send(b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nsound.ts\n#EXT-X-ENDLIST\n")
        if p == "/sound.ts":
            return self.send(Path("/work/sound.ts").read_bytes())
        if p == "/ranges":
            span = params["range"][0]
            if span == "0-11862014":
                return self.send(b"A" * 11862015)
            if span == "11862015-11862017":
                return self.send(b"BC")
            if span == "700000-11862017":
                return self.send(b"D" * 65536)
            return self.send({}, 416)
        if host == "audio.test" and p == "/download.xml":
            return self.send(b"<download-info><host>audio.test</host><path>/file</path></download-info>")
        if host == "lrclib.net":
            return self.send([dict(plainLyrics="Test", syncedLyrics="[00:01.40] Test"), {}])
        if host == "suggestqueries-clients6.youtube.com":
            return self.send(b'jsonp(["x",[["test 1",0,[12,3]],["test!",1,[8]]]])')
        if host == "music.youtube.com":
            if p.endswith("/search"):
                item = dict(
                    musicTwoColumnItemRenderer=dict(navigationEndpoint=dict(watchEndpoint=dict(videoId="abcd")))
                )
                content = dict(sectionListRenderer=dict(contents=[dict(musicShelfRenderer=dict(contents=[item]))]))
                return self.send(
                    dict(
                        contents=dict(tabbedSearchResultsRenderer=dict(tabs=[dict(tabRenderer=dict(content=content))]))
                    )
                )
            if p.endswith("/next"):
                tab = dict(tabRenderer=dict(endpoint=dict(browseEndpoint=dict(browseId="fixture"))))
                result = dict(tabbedRenderer=dict(watchNextTabbedResultsRenderer=dict(tabs=[{}, tab])))
                return self.send(dict(contents=dict(singleColumnMusicWatchNextResultsRenderer=result)))
            if p.endswith("/browse"):
                shelf = dict(description=dict(runs=[dict(text="Test")]), footer=dict(runs=[dict(text="Fixture")]))
                section = dict(contents=[dict(musicDescriptionShelfRenderer=shelf)])
                return self.send(dict(contents=dict(sectionListRenderer=section)))
            row = dict(searchSuggestionRenderer=dict(suggestion=dict(runs=[dict(text="a "), dict(text="b")])))
            return self.send(dict(contents=[dict(searchSuggestionsSectionRenderer=dict(contents=[row]))]))
        if host == "spclient.wg.spotify.com" and p.startswith("/color-lyrics"):
            assert self.headers["authorization"] == "Bearer fixture"
            return self.send(
                dict(lyrics=dict(providerDisplayName="Fixture", lines=[dict(startTimeMs="30", words="Test")]))
            )
        if host == "spotify.link":
            return self.send({}, 307, Location="https://open.spotify.com/track/1")
        if host == "deezer.page.link":
            return self.send({}, 302, Location="https://link.deezer.com/?dest=https%3A%2F%2Fdeezer.com%2Ftrack%2F1")
        if host == "accounts.spotify.com":
            if case == "play-refresh":
                time.sleep(0.1)
            return self.send({"access_token": "fixture", "expires_in": 3600})
        if host == "audio.test" and p == "/token":
            return self.send({"accessToken": "fixture", "accessTokenExpirationTimestampMs": 4102444800000})
        if host == "api-partner.spotify.com":
            track = dict(
                uri="spotify:track:1",
                name=title,
                duration_ms=1000,
                externalIds=dict(isrc="XX-123"),
                artists=dict(items=[dict(profile=dict(name=artist), uri="spotify:artist:2")]),
            )
            return self.send({"data": {"searchV2": {"tracksV2": {"items": [{"item": {"data": track}}]}}}})
        if host == "api.spotify.com":
            a = dict(id="2", name=artist, external_urls=dict(spotify=audio + "artist"))
            album = dict(
                id="3",
                name="Album",
                images=[dict(url=pic)],
                artists=[a],
                total_tracks=1,
                external_urls=dict(spotify=audio + "album"),
            )
            t = dict(
                id="1",
                type="track",
                name=title,
                artists=[a],
                album=album,
                duration_ms=1000,
                external_ids=dict(isrc="XX-123"),
                external_urls=dict(spotify=audio + "track"),
                preview_url=audio + "sound.mp3",
            )
            if p == "/v1/artists/2":
                return self.send(dict(a, images=[dict(url=pic)]))
            if p == "/v1/artists":
                return self.send(dict(artists=[dict(a, images=[dict(url=pic)])]))
            if p == "/v1/tracks/1":
                return self.send(t)
            if p == "/v1/search":
                return self.send(dict(tracks=dict(items=[t, dict(t, is_local=True)])))
            if p == "/v1/albums/1":
                return self.send(album)
            if p.endswith("/tracks"):
                return self.send(dict(items=[t]))
            if p == "/v1/playlists/1":
                return self.send(dict(album, tracks=dict(total=201), owner=dict(display_name="Liste")))
            if p.endswith("/items"):
                offset = int(params["offset"][0])
                if offset == 0:
                    time.sleep(0.05)
                return self.send(
                    dict(
                        items=[
                            dict(track=dict(t, id=str(offset))),
                            dict(track=None),
                            dict(track=dict(t, type="episode")),
                        ],
                        next="page" if offset < 200 else None,
                    )
                )
            return self.send(dict(tracks=[t]))
        if host == "api.music.apple.com":
            a = dict(
                name=title,
                artistName=artist,
                albumName="Album",
                durationInMillis=1000,
                isrc="XX-123",
                url="https://music.apple.com/fr/album/mon%20album/3?i=1",
                artwork=dict(url=pic + "/{w}x{h}", width=50, height=60),
                previews=[dict(url=audio + "unused", hlsUrl=audio + "preview.m3u8")],
                artistUrl="https://music.apple.com/us/artist/2",
            )
            t = dict(id="1", attributes=a)
            if p.endswith("/suggestions"):
                return self.send(
                    dict(results=dict(suggestions=[dict(kind="topResults", content=dict(t, type="songs"))]))
                )
            if p.endswith("/search"):
                return self.send(dict(results=dict(songs=dict(data=[t]))))
            if p.endswith(("/albums/4", "/playlists/pl.4")):
                return self.send(dict(data=[dict(id="4", attributes=dict(a, curatorName="C", trackCount=301))]))
            if p.endswith("/tracks"):
                offset = int(params["offset"][0])
                return self.send(dict(data=[dict(t, id=str(offset))], next="page" if not offset else None))
            return self.send(dict(data=[t]))
        if host == "api.deezer.com":
            if p.endswith("/404"):
                return self.send({}, 404)
            if p.endswith("/500"):
                return self.send({}, 500)
            if p.endswith("/999"):
                return self.send(b"{")
            a = dict(name=artist, id=2, picture_xl=pic)
            t = dict(
                id=1,
                type="track",
                title=title,
                artist=a,
                duration=1,
                album=dict(title="Album", id=3, cover_xl=pic),
                isrc="XX-123",
                preview=audio + "sound.mp3",
                readable=True,
            )
            if sys.argv[1] == "bench":
                t.pop("isrc")  # Try the second provider without an ISRC.
            if "/track/" in p:
                return self.send(t)
            if p.endswith("/autocomplete"):
                return self.send(dict(tracks=dict(data=[t])))
            if p.endswith(("/tracks", "/top", "/search")):
                return self.send(dict(data=[t]))
            return self.send(
                dict(
                    a,
                    title="Album",
                    tracks=dict(data=[t]),
                    artist=a,
                    creator=a,
                    contributors=[a],
                    nb_tracks=1,
                    cover_xl=pic,
                    link=audio + "album",
                )
            )
        if host == "www.deezer.com":
            if params.get("method") == ["song.getLyrics"]:
                return self.send(
                    dict(
                        results=dict(
                            LYRICS_TEXT="Test", LYRICS_SYNC_JSON=[dict(milliseconds=45, duration=110, line="Test")]
                        )
                    )
                )
            if params.get("method") == ["deezer.getUserData"]:
                payload = b'{"results":{"checkForm":"fixture"}}'
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.send_header("Content-Type", "application/json")
                self.send_header("Set-Cookie", "sid=fixture; Path=/")
                self.send_header("Set-Cookie", "dzr_uniq_id=fixture; Path=/")
                self.end_headers()
                self.wfile.write(payload)
                return
            return self.send(
                dict(
                    results=dict(
                        data=[
                            dict(
                                SNG_ID=1,
                                SNG_TITLE=title,
                                ART_NAME=artist,
                                DURATION=1,
                                ARTISTS=[dict(ART_PICTURE="img")],
                            )
                        ]
                    )
                )
            )
        if host == "api.tidal.com":
            a = dict(name=artist)
            t = dict(
                id=1,
                title=title,
                artists=[a],
                duration=1,
                url=audio + "track",
                isrc="XX-123",
                album=dict(cover="a-b"),
                mixes=dict(TRACK_MIX="3"),
            )
            if p.endswith("/search"):
                return self.send(dict(tracks=dict(items=[t, dict(t, duration=0)])))
            if p.endswith(("/tracks", "/items")):
                return self.send(dict(items=[dict(item=t)]))
            return self.send(dict(t, cover="a-b", squareImage="a-b", promotedArtists=[a], numberOfTracks=1))
        if host == "api.music.yandex.net":
            a = dict(id=2, name=artist, coverUri="audio.test/%%")
            t = dict(
                id=1,
                title=title,
                durationMs=1000,
                available=True,
                artists=[a],
                albums=[dict(id=3, title="Album")],
                coverUri="audio.test/%%",
            )
            if case == "play-ym-fallback":
                v = [dict(codec="mp3", bitrateInKbps=128, downloadInfoUrl=audio + "download.xml")]
            elif p.endswith("/download-info"):
                v = [dict(codec="mp3", bitrateInKbps=128, directLink=audio + "sound.mp3")]
            elif p == "/search":
                v = dict(tracks=dict(results=[t, dict(t, available=False)]))
            elif p == "/tracks/1":
                v = [t]
            else:
                v = dict(
                    title="Album",
                    artist=a,
                    artists=[a],
                    owner=a,
                    volumes=[[t]],
                    tracks=[dict(track=t)],
                    similarTracks=[t],
                    kind=3,
                )
            return self.send(dict(result=v))
        if host == "api.vk.com":
            if p.endswith("getLyrics"):
                return self.send(dict(response=dict(lyrics=dict(text=[dict(line="Test")]))))
            t = dict(
                id=2,
                owner_id=-1,
                title=title,
                duration=1,
                artist=artist,
                url=audio + "sound.mp3",
                main_artists=[dict(domain="abc")],
            )
            if p.endswith("getById"):
                v = [t]
            else:
                v = dict(items=[t], type=1, title="Album", name=artist, domain="abc")
            return self.send(dict(response=v))
        if host == "www.qobuz.com":
            a = dict(id=2, name=artist)
            album = dict(id=3, title="Album", artist=a, image=dict(large=pic))
            t = dict(id=1, title=title, album=album, duration=1, isrc="XX-123", performer=a)
            if p.endswith("track/get"):
                return self.send(t)
            if p.endswith("getFileUrl"):
                return self.send(dict(url=audio + "sound.mp3", sample=False))
            return self.send(
                dict(
                    album,
                    name=dict(display=artist) if p.endswith("/page") else "Liste",
                    owner=a,
                    top_tracks=[t],
                    tracks=dict(items=[t]),
                )
            )
        if host == "www.jiosaavn.com":
            t = dict(
                id="1",
                title=title,
                song=title,
                primary_artists=artist,
                perma_url=audio + "track",
                duration="1",
                image=pic + "/150x150",
                media_preview_url=audio + "sound.mp4",
                more_info=dict(duration="1", music=artist, album="Album"),
            )
            method = params["__call"][0]
            if method == "webradio.createEntityStation":
                return self.send(dict(stationid="station"))
            if method == "webradio.getSong":
                return self.send({"1": {"song": t}})
            return self.send(
                dict(
                    songs=[t],
                    results=[t],
                    list=[t],
                    topSongs=[t],
                    name=artist,
                    title="Album",
                    image=pic,
                    perma_url=audio + "album",
                    more_info=dict(username="owner"),
                    urls=dict(overview=audio + "artist"),
                )
            )
        self.send({}, 404)

    do_HEAD = do_POST = do_GET


class Server(ThreadingHTTPServer):
    def get_request(self):
        sock, addr = super().get_request()
        sock.settimeout(10)
        return ctx.wrap_socket(sock, server_side=True, do_handshake_on_connect=False), addr


ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain("/work/site.crt", "/work/site.key")
with Server(("0.0.0.0" if sys.argv[1] == "bench" else "127.0.0.1", 443), Site) as server:
    (work / "ready").touch()
    server.serve_forever()
