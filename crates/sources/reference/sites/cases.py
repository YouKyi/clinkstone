"""Same identifiers for both implementations."""

import json
from pathlib import Path

cases = [
    ("tw-key-fail", "https://twitch.tv/failed"),
    ("tw-no-client", "https://www.twitch.tv/unknown"),
    ("tw-ready", "https://go.twitch.tv/ExAmPle"),
    ("tw-mobile", "https://m.twitch.tv/LIVE"),
    ("tw-query", "https://twitch.tv/TEST?x=1"),
    ("tw-slash", "https://twitch.tv/name/"),
    ("tw-vod", "https://www.twitch.tv/videos/91"),
    ("tw-http", "http://twitch.tv/channel"),
    ("bc-page", "https://a.bandcamp.com/track/good/?x=y"),
    ("bc-plain", "http://bandcamp.com/track/good"),
    ("bc-search", "bcsearch:  un café + & ~  "),
    ("bc-empty", "bcsearch:no"),
    ("bc-merch", "https://a.bandcamp.com/merch/test"),
    ("bc-schemeless", "a.bandcamp.com/track/good"),
    ("vi-http", "http://vimeo.com/102?share=copy"),
    ("vi-private", "https://vimeo.com/123/abc"),
    ("vi-www", "https://www.vimeo.com/42"),
    ("vi-player", "https://player.vimeo.com/42"),
    ("vi-slash", "https://vimeo.com/123/"),
    ("ni-plain", "nicovideo.jp/watch/so9"),
    ("ni-http", "http://www.nicovideo.jp/watch/zz12?x=y"),
    ("ni-mobile", "https://sp.nicovideo.jp/watch/sm123"),
    ("ni-short", "https://nico.ms/sm9"),
    ("ni-number", "https://nicovideo.jp/watch/9"),
    ("ni-three", "https://nicovideo.jp/watch/123"),
    ("getyarn", "https://getyarn.io/yarn-clip/clip"),
    ("beam", "https://beam.pro/a"),
    ("mixer", "https://mixer.com/a"),
    ("yandex", "https://music.yandex.ru/album/1/track/1"),
    ("ym", "ymsearch:test"),
]
cases.extend(
    ("tw-" + name, "https://twitch.tv/" + name)
    for name in ("offline", "unknown", "notitle", "404", "403", "html", "badjson", "missing")
)
cases.extend(
    ("bc-" + name, "https://a.bandcamp.com/track/" + name)
    for name in (
        "404",
        "410",
        "500",
        "redirect",
        "absent",
        "badjson",
        "noartist",
        "noduration",
        "nolink",
        "notitle",
        "noart",
        "longart",
        "missing",
    )
)
cases.extend(
    ("album-" + name, "https://a.bandcamp.com/album/" + name)
    for name in ("normal", "noartist", "broken", "empty", "404", "absent")
)
cases.extend(
    ("vi-" + name, "https://vimeo.com/" + str(i))
    for i, name in enumerate(("ok", "noauthor", "jwt", "404", "500", "badjson", "notitle", "unknown", "overflow"), 101)
)
cases.extend(
    ("ni-" + name, "https://www.nicovideo.jp/watch/sm" + str(i))
    for i, name in enumerate(("ok", "missing", "deleted", "403", "404", "time", "xml", "nested", "empty"), 100)
)
Path("cases.json").write_text(json.dumps(cases))

with open("play.tsv", "w") as out:

    def play(name, kind, id, ms=0):
        print(name, kind, id, ms, sep="\t", file=out)

    for name in ("full", "cut", "seek", "bad", "nofile", "absent"):
        play("bc-" + name, "bandcamp", "https://a.bandcamp.com/track/" + name, 1500 if name == "seek" else 0)
    for i, name in enumerate(
        (
            "full",
            "cut",
            "seek",
            "jwt",
            "api",
            "config",
            "none",
            "hls",
            "nomedia",
            "denied",
            "absolute",
            "noaudio",
            "missing",
            "badlist",
            "badsegment",
        ),
        100,
    ):
        play("vi-" + name, "vimeo", str(i), 1500 if name == "seek" else 0)
    play("vi-old", "vimeo", "https://vimeo.com/123")
    for name in (
        "full",
        "seek",
        "expires",
        "noquality",
        "notime",
        "denied",
        "badauth",
        "404",
        "badlist",
        "badsegment",
        "cut",
    ):
        play("tw-" + name, "twitch", "https://twitch.tv/" + name, 1500 if name == "seek" else 0)
    for i, name in enumerate(("full", "cut", "seek", "fallback", "api", "page", "nodata", "session", "nohtml"), 100):
        play("ni-" + name, "niconico", "sm" + str(i), 1500 if name == "seek" else 0)
