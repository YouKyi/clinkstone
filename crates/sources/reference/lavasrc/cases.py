"""The identifiers, account data and addresses only exist in the isolated network."""

from pathlib import Path
import base64
import json


def write(file, value):
    Path(file).write_text(json.dumps(value, ensure_ascii=False, indent=2))


payload = base64.b64encode(b'{"exp":4102444800,"root_https_origin":["music.apple.com"]}').decode()
cfg = {
    "sources": {
        key: True
        for key in (
            "spotify",
            "appleMusic",
            "deezer",
            "yandexMusic",
            "floweryTTS",
            "vkMusic",
            "tidal",
            "qobuz",
            "ytdlp",
            "jiosaavn",
        )
    },
    "spotify": {"clientId": "fixture", "clientSecret": "fixture", "customTokenEndpoint": "https://audio.test/token"},
    "applemusic": {"mediaAPIToken": "e30." + payload + ".unused"},
    "yandexmusic": {"accessToken": "fixture"},
    "vkmusic": {"userToken": "fixture"},
    "qobuz": {"userOauthToken": "fixture", "appId": "fixture", "appSecret": "fixture"},
    "deezer": {"masterDecryptionKey": "unused", "arl": "fixture"},
    "jiosaavn": {"decryption": {"secretKey": "unused"}},
    "tidal": {"token": "fixture"},
    "flowerytts": {"voice": "Alice"},
    "ytdlp": {"path": "/src/fixture-dlp"},
}
write("config.json", cfg)
write("java/application.yml", {"plugins": {"lavasrc": cfg}})
write(
    "patch.json",
    {"spotify": {"preferPartnerApi": True}, "ytdlp": {"searchLimit": 3}, "vkMusic": {"userToken": "fixture2"}},
)
cases = {
    "tts": "ftts://Bon%20jour%2B%F0%9F%8E%A7?speed=1.5&voice=Zo%C3%A9",
    "tts-null": "ftts:///x",
    "sp": "https://open.spotify.com/intl-fr/track/1",
    "sp-short": "https://spotify.link/abc",
    "sp-find": "spsearch:  salut & toi  ",
    "sp-prev": "spprev:spsearch:x",
    "sp-rec": "sprec:42",
    "sp-artist": "https://open.spotify.com/artist/2",
    "sp-list": "https://open.spotify.com/user/abc/playlist/1",
    "sp-album": "https://open.spotify.com/album/1",
    "sp-gen": "https://open.spotify.com/playlist/37i9dQZ123",
    "am": "https://music.apple.com/fr/album/album/4?i=1",
    "am-prev": "amprev:amsearch:a + b",
    "am-album": "https://music.apple.com/us/album/4",
    "am-list": "https://music.apple.com/us/playlist/musique/pl.4",
    "am-artist": "https://music.apple.com/us/artist/2",
    "dz": "https://www.deezer.com/fr/track/1",
    "dz-short": "https://deezer.page.link/abc",
    "dz-find": "dzsearch:test",
    "dz-prev": "dzprev:dzisrc:XX-123",
    "dz-artist": "https://deezer.com/artist/2",
    "dz-album": "https://deezer.com/album/3",
    "dz-list": "https://deezer.com/playlist/4",
    "dz-rec": "dzrec:artist=2",
    "dz-404": "https://deezer.com/track/404",
    "dz-error": "https://deezer.com/track/500",
    "dz-json": "https://deezer.com/track/999",
    "td-find": "tdsearch:  a & b  ",
    "td": "https://listen.tidal.com/browse/track/1",
    "td-rec": "tdrec:1",
    "td-album": "https://tidal.com/album/3",
    "td-list": "https://tidal.com/playlist/4",
    "td-empty": "tdsearch:",
    "ym": "https://music.yandex.ru/album/3/track/1",
    "ym-find": "ymsearch:x",
    "ym-rec": "ymrec:1",
    "ym-error": "ymrec:text",
    "ym-artist": "https://music.yandex.kz/artist/2",
    "ym-album": "https://music.yandex.by/album/3",
    "ym-list": "https://music.yandex.com/users/abc/playlists/3",
    "ym-uuid": "https://music.yandex.ru/playlists/123-abc",
    "vk": "https://vk.com/audio-1_2",
    "vk-find": "vksearch:x",
    "vk-rec": "vkrec:1_2",
    "vk-artist": "https://vk.ru/artist/xyz",
    "vk-list": "https://vk.com/music/playlist/2_4",
    "qb": "https://open.qobuz.com/track/1",
    "qb-find": "qbsearch:a",
    "qb-isrc": "qbisrc:XX-123",
    "qb-rec": "qbrec:1",
    "qb-artist": "https://www.qobuz.com/fr-fr/artist/name/2",
    "qb-list": "https://play.qobuz.com/playlist/4",
    "qb-album": "https://play.qobuz.com/album/xyz/3",
    "js": "https://www.jiosaavn.com/song/test/abc",
    "js-prev": "jsprev:jssearch:test",
    "js-artist": "https://www.jiosaavn.com/artist/name/2",
    "js-album": "https://www.jiosaavn.com/album/name/3",
    "js-list": "https://www.jiosaavn.com/featured/name/4",
    "js-rec": "jsrec:1",
    "dl": "https://youtu.be/abcd",
    "dl-list": "https://www.youtube.com/watch?v=abcd&list=RDabc",
    "dl-find": "ytsearch:a",
    "patch-sp": "spsearch:partner",
    "patch-vk": "vksearch:modifié",
    "patch-dl": "ytsearch:modifié",
}
write("cases.json", list(cases.items()))
