"""Seed corpus. Everything comes from the produced fixtures and the fake sites of the repository."""

import base64
import gzip
import json
from pathlib import Path
import re
import struct
import sys
import zlib

SRC, MEDIA, OUT = Path("/src"), Path(sys.argv[1]), Path(sys.argv[2])
REF = SRC / "crates/sources/reference"
LIMIT = 24000


def write(target, *items):
    folder = OUT / target
    folder.mkdir(parents=True, exist_ok=True)
    for item in items:
        if isinstance(item, (dict, list)):
            item = json.dumps(item, ensure_ascii=False)
        if isinstance(item, str):
            item = item.encode()
        (folder / f"seed-{len(list(folder.glob('seed-*'))):03}").write_bytes(item[:65536])


def module(path, stop):
    # Only the responses: the end of these files opens ports.
    names = {"__name__": "fixture"}
    code = path.read_text().split(stop)[0]
    sys.argv = ["fixture", "."]
    exec(compile(code, str(path), "exec"), names)
    return names


def kinds(target, **groups):
    for kind, items in groups.items():
        for item in items:
            text = item if isinstance(item, str) else json.dumps(item, ensure_ascii=False)
            write(target, chr(48 + int(kind[1:])).encode() + text.encode())


def media(name):
    return (MEDIA / name).read_bytes()


# A full header and a few frames are enough. The last byte chooses the seek.
for target, names in {
    "wav": "pad16 pad24 pad32 empty odd test pcm24 pcm32 pipe",
    "matroska": "audio.webm vorbis.webm mono.webm aac.mka multi.mka noduration.webm scale.webm",
    "mp4": "audio.m4a he29.m4a he5.m4a fast.m4a indexed.mp4 one.mp4 three.mp4 dash.mp4 no-size.mp4",
    "flac": "audio six table eight live rate",
    "ogg": "opus vorbis low six flac chain-vorbis dtx mono missing garbage",
    "mp3": "cbr vbr mono speech bare id3 double",
    "adts": "aac he5 he29 six mono bad-middle id3",
    "mpegts": "audio shift broken",
}.items():
    ext = {"wav": ".wav", "flac": ".flac", "ogg": ".ogg", "mp3": ".mp3", "adts": ".aac", "mpegts": ".ts"}
    for name in names.split():
        data = media(name + ext.get(target, ""))
        # MP4 indexes are often at the end: these files stay whole.
        limit = 65535 if target == "mp4" else LIMIT
        write(target, data[:limit] + b"\0", data[: limit // 4] + b"\x05")
for path in sorted(MEDIA.glob("*")):
    if path.suffix in (".m3u", ".pls", ".txt"):
        write("lists", path.read_bytes())
write("lists", *[media(n)[:2000] for n in ("cbr.mp3", "aac.aac", "test.wav", "audio.webm", "opus.ogg", "audio.ts")])


def pages(data):
    """Packets of an Ogg stream."""
    at, packet, packets = 0, b"", []
    while data[at : at + 4] == b"OggS":
        laces = data[at + 27 : at + 27 + data[at + 26]]
        at += 27 + len(laces)
        for size in laces:
            packet += data[at : at + size]
            at += size
            if size < 255:
                packets.append(packet)
                packet = b""
    return packets


def framed(packets):
    return b"".join(struct.pack(">H", len(p)) + p for p in packets)


for name in ("vorbis.ogg", "low.ogg", "six.ogg"):
    write("vorbis", framed(pages(media(name))[:16]))


def bits(*fields):
    """Vorbis fields, from the low bit to the high bit."""
    value = at = 0
    for n, width in fields:
        value |= n << at
        at += width
    return value.to_bytes(at // 8 + 1, "little")


# An ordered codebook declares 2^22 entries in about ten bytes.
for log in (22, 21, 20):
    book = bits(
        (0, 8), (0x564342, 24), (1, 16), (1 << log, 24), (1, 1), (log - 1, 5), (1 << log, log + 1), (0, 4), (0, 6)
    )
    write("vorbis", framed(pages(media("vorbis.ogg"))[:2] + [b"\5vorbis" + book + b"\0" * 32]))
for name in ("aac.aac", "he5.aac", "he29.aac", "six.aac", "mono.aac"):
    data, frames = media(name), []
    head = int.from_bytes(data[:4], "big")
    rate, channels = head >> 10 & 15, head >> 6 & 7
    while len(frames) < 12:
        size = (int.from_bytes(data[3:6], "big") >> 5) & 0x1FFF
        frames.append(data[7:size])
        data = data[size:]
    config = (2 << 11 | rate << 7 | channels << 3).to_bytes(2, "big")
    write("aac", framed([config] + frames))
opus = pages(media("opus.ogg"))[2:]
mono = pages(media("mono.ogg"))[2:]
dtx = pages(media("dtx.ogg"))[2:]
one = struct.pack("<16f", *[1] * 16)
for head, packets in ((8, opus), (4, mono), (9, dtx), (8, [b"\xf8"] * 8)):
    write("opus", bytes([head, 0, 0]) + framed(packets[:12]), bytes([head, 1, 2]) + one + framed(packets[:12]))
speed = struct.pack("<3f", 1.3, 0.8, 1)
write("opus", bytes([8, 2, 0]) + speed + framed(opus[:12]))
wave = b"".join(struct.pack("<f", ((i * 37) % 200 - 100) / 150) for i in range(4000))
blocks = framed([wave[i : i + 4000] for i in range(0, 16000, 4000)])
for head in (8, 9, 10, 4, 24):
    for rate in (44100, 8000, 48000, 188, 192000):
        write("pcm", bytes([head, 0, 0]) + struct.pack("<I", rate) + blocks)
write(
    "pcm",
    bytes([8, 31, 1])
    + one
    + speed
    + struct.pack("<10f", 1, 1, 220, 100, 2, 0.5, 2, 0.5, 0.2, 20)
    + struct.pack("<I", 44100)
    + blocks,
)

for line in (SRC / "docs/inventory/30-sources.md").read_text().splitlines():
    if line.startswith("Base64: "):
        text = line[8:].strip("`")
        write("track", base64.b64decode(text), "=" + text)

# Pages, API and playlists of the fake sites.
yt = module(REF / "youtube/fake.py", "\nclass Handler")
sites = module(REF / "sites/site.py", "\nclass Server")
cloud = module(REF / "soundcloud/site.py", "\nclass Server")
clients = [
    "ANDROID",
    "ANDROID_MUSIC",
    "ANDROID_VR",
    "IOS",
    "MUSIC",
    "MWEB",
    "TV",
    "TVHTML5_SIMPLY",
    "WEB",
    "WEBEMBEDDED",
]
yt["WEBM"] = MEDIA / "audio.webm"
yt["AAC"] = MEDIA / "audio.m4a"
ident = yt["ID"]
kinds(
    "youtube",
    k0=[
        ident,
        "ytsearch: a",
        "https://www.youtube.com/watch?v=" + ident + "&list=PLx",
        "youtu.be/" + ident,
        "https://music.youtube.com/playlist?list=RD" + ident,
        "https://www.youtube.com/watch_videos?video_ids=" + ident,
    ],
    k1=["\0\0\0\x4cemsg" + "\0" * 22 + "Sequence-Number: 34\r\nTarget-Duration-Us: 5100000\r\n"],
    k2=["var cfg={signatureTimestamp:20403};", '{"sts": 4096}'],
)
for index, client in enumerate(clients):

    def add(kind, value):
        write("youtube", bytes([48 + kind + 16 * index & 255]) + json.dumps(value, ensure_ascii=False).encode())

    add(3, yt["search"]("WEB_REMIX" if client == "MUSIC" else client))
    add(4, yt["mix"](client))
    for more in (False, True):
        add(5, yt["playlist"](client, more))
        add(5, yt["lockup"](more))
for case in ("ok", "live", "original", "descriptive", "cross", "micro", "micro-owner", "age", "trailer", "cover"):
    client = "IOS" if case == "cross" else "WEB"
    for kind in (6, 7):
        write("youtube", bytes([48 + kind]) + json.dumps(yt["player"](ident, client, case, 1)).encode())

songs = [sites["page"]("album", n) for n in ("good", "noartist", "nolink", "longart", "badjson")]
kinds(
    "bandcamp",
    k0=["https://a.bandcamp.com/track/good?q=1", "http://bandcamp.com/album/a/"],
    k1=[sites["results"]()],
    k2=songs,
    k3=songs + [sites["page"]("track", "good")],
)
thumb = (
    "<nicovideo_thumb_response><thumb><title>A &amp; B &#233;</title><user_nickname><![CDATA[<Me>]]></user_nickname>"
    "<length>1:02</length><thumbnail_url>https://a.test/b</thumbnail_url></thumb></nicovideo_thumb_response>"
)
watch = json.dumps(sites["WATCH"])
kinds(
    "niconico",
    k0=["https://www.nicovideo.jp/watch/sm9?a"],
    k1=[thumb],
    k2=['<div data-api-data="' + watch.replace('"', "&quot;") + '"></div>'],
    k3=['{"data":' + watch + "}"],
)
token = {"data": {"streamPlaybackAccessToken": {"signature": "a", "value": '{"expires":104}'}}}
user = {"data": {"user": {"stream": {"type": "live"}, "lastBroadcast": {"title": "En direct"}}}}
quality = (
    '#EXTM3U\n#EXT-X-TWITCH-INFO:SERVER-TIME="100.500",OTHER="a"\n#EXT-X-STREAM-INF:BANDWIDTH=4000,VIDEO="audio_only"\n'
    "https://a.test/list\n"
)
kinds("twitch", k0=["https://www.twitch.tv/Nom"], k1=['abc clientId="local" xyz'], k2=[quality], k3=[token, user])
video = {"name": "Test", "uploader": {"name": "Artist"}, "duration": 3, "pictures": {"base_link": "image"}}
files = {
    "hls": {"default_cdn": "a", "cdns": {"a": {"url": "https://a.test/b.m3u8"}}},
    "progressive": [{"url": "https://a.test/c"}],
}
kinds(
    "vimeo",
    k0=["https://vimeo.com/42?a"],
    k1=['#EXT-X-MEDIA:GROUP-ID="lo,fi",TYPE=AUDIO,URI="../music.m3u8"'],
    k2=[video, {"request": {"files": files}}, {"request": {"files": {"hls": files["hls"]}}}],
)
tracks = [
    cloud["track"](n, i)
    for i, n in enumerate(("free", "all", "drm", "no-art", "avatar", "long", "incomplete", "emoji"))
]
segments = '#EXTM3U\n#EXT-X-MAP:URI="https://a.test/init"\n#EXTINF:4.5,\nO:https://a.test/0\n#EXTINF:2,\nhttps://a.test/1\n#EXT-X-ENDLIST'
kinds(
    "soundcloud",
    k0=["https://soundcloud.com/a/sets/b?c", "scsearch[2,9]:a", "https://m.soundcloud.com/a/likes", "scsearch:a"],
    k1=['{"urn":"soundcloud:users:42","username":"a"}'],
    k2=['<script src="https://a-v2.sndcdn.com/assets/3-a.js"></script>', ',client_id:"fixture-v9"'],
    k3=[segments],
    k4=tracks + [{"collection": tracks[:2]}],
)
write("hls", segments, quality, "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nb.m3u8", "a.ts\nb.ts\nhttps://a.test/c.ts")
write(
    "json",
    *tracks,
    user,
    '{\'a\':NaN, /* b */ "c":[1,2.5e3,-0,"\\u00e9\\ud83c\\udf32"],}',
    '"1:02:03"',
    '[true,null,"12"]',
)
write(
    "url",
    "http://a.test/b c?d=é#e\n../f",
    "https://[::1]:80/a%20b\n//b.test/c",
    "http://user@a.test:8080\n?q",
    "http://é.test/\n/a|b",
)


# Raw responses, one after the other on successive connections.
def reply(body=b"", status="200 OK", *headers):
    head = "\r\n".join([f"HTTP/1.1 {status}", f"Content-Length: {len(body)}", *headers])
    return head.encode() + b"\r\n\r\n" + body


song = media("speech.mp3")[:6000]
partial = reply(song, "206 Partial Content", f"Content-Range: bytes 0-{len(song) - 1}/{len(song)}")
write(
    "http",
    b"\n---\n".join([reply(song), partial, partial]),
    b"ICY 200 OK\r\nicy-name: Radio\r\nicy-metaint: 0\r\n\r\n" + song,
    b"\n---\n".join([reply(b"", "302 Found", "Location: /b", "Set-Cookie: a=b; Path=/"), reply(song), partial]),
    reply(gzip.compress(b"#EXTM3U\n#EXTINF:1,A\nhttp://127.0.0.1/a"), "200 OK", "Content-Encoding: gzip"),
    reply(zlib.compress(b"http://127.0.0.1/a\n"), "200 OK", "Content-Encoding: deflate"),
    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nRIFF0\r\n3;a=b\r\n000\r\n0\r\nT: a\r\n\r\n",
    b"\n---\n".join(
        [reply(media("vod.m3u"), "200 OK", "Content-Type: application/x-mpegurl")] * 2
        + [reply(media("audio.ts")[:3760])]
    ),
    reply(b"", "429 Too Many Requests"),
    reply(b"", "404 Not Found"),
)

write(
    "gateway",
    {"op": 8, "d": {"v": 8, "heartbeat_interval": 13750.5}},
    {"op": 6, "d": {"t": 1}},
    {"op": 9, "d": {}},
    {
        "op": 2,
        "seq": 1,
        "d": {"ip": "192.0.2.1", "port": 1, "ssrc": 2, "modes": ["aead_aes256_gcm_rtpsize", "xsalsa20_poly1305"]},
    },
    {
        "op": 4,
        "d": {"mode": "aead_xchacha20_poly1305_rtpsize", "secret_key": list(range(32)), "dave_protocol_version": 1},
    },
    {"op": 11, "d": {"user_ids": ["1", "2"]}},
    {"op": 21, "d": {"transition_id": 1, "protocol_version": 1}},
    {"op": 12, "d": {"user_id": "3", "video_ssrc": 1, "streams": [{"ssrc": 4}]}},
    b"\0\1\x1d\0\1",
    b"\x0f\xa0fin",
)
found = b"\0\2\0\x46" + bytes(4) + b"192.0.2.1".ljust(64, b"\0") + b"\x1f\x90"
write("discovery", found, found.replace(b"192.0.2.1", b"2001:db8:"), found[:73])
upgrade = (
    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
    "Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"
)
frames = [
    b"\x81\x01\x31\x89\x00\x88\x04\x03\xf6ok",
    b"\x01\x01a\x80\x01b\x82\x7e\x00\x03abc\x88\x02\x03\xe8",
    b"\x88\x00",
]
kinds("wire", k0=[upgrade], k1=["wss://voice.test:443/a", "[::1]:2100/a", "voice.test"])
write("wire", *[b"2" + f for f in frames])


def order(n, a=0, changes=(), raw=None):
    data = bytes([n, a])
    if changes:
        # The high nibble counts the alterations, the rest modulo 12 chooses the order.
        first = next(v for v in range(256) if v % 12 == n and v >> 4 == len(changes))
        data = bytes([first, a])
    if raw is not None:
        data += struct.pack(">H", len(raw)) + raw
    return data + b"".join(struct.pack(">HB", at, mask) for at, mask in changes)


start = order(0, 1) + order(5)
full = start + order(6) + order(9, 1) + order(2, 1) + order(8)
write(
    "mls",
    full,
    start + order(7),
    start + order(6, 0, [(40, 255)]),
    start + order(6) + order(9, 1, [(9, 1), (30, 0)]),
    order(5) + order(0, 1) + order(10, 1),
    start + order(11, 1, (), b"\0\x01\0") + order(3, 1),
    full + order(1, 2) + order(2, 0),
)

# REST bodies. The first character of the line is the method, $S the session.
songs = [
    line[8:].strip("`")
    for line in (SRC / "docs/inventory/30-sources.md").read_text().splitlines()
    if line.startswith("Base64: ")
]
effects = {
    "volume": 0.5,
    "equalizer": [{"band": 0, "gain": 0.2}],
    "karaoke": {"level": 1},
    "timescale": {"speed": 1.2, "rate": "1"},
    "tremolo": {"depth": 0.3},
    "vibrato": {},
    "rotation": {"rotationHz": 0.2},
    "distortion": {},
    "channelMix": {},
    "lowPass": {},
}
player = "PATCH /v4/sessions/$S/players/7"
voice = {"token": "a", "endpoint": "127.0.0.1:9", "sessionId": "b", "channelId": "4"}
for line, body in [
    (player, {"filters": effects, "volume": 50, "paused": True}),
    (player + "?noReplace=true", {"track": {"encoded": songs[0]}}),
    (player, {"track": {"identifier": "http://127.0.0.1/", "userData": {"a": [1]}}, "position": 1e2, "endTime": None}),
    (player, {"track": {"encoded": None}}),
    (player, {"encodedTrack": songs[1]}),
    (player, {"voice": voice}),
    ("PATCH /v4/sessions/$S", {"resuming": True, "timeout": "60"}),
    ("POST /v4/decodetracks", songs[:3]),
    ("GET /v4/decodetrack?encodedTrack=" + songs[0].replace("+", "%2B"), ""),
    ("GET /v4/loadtracks?identifier=http%3A%2F%2F127.0.0.1%2Fa", ""),
    ("POST /v4/routeplanner/free/address", {"address": "10.0.0.1"}),
    ("GET /v4/routeplanner/status", ""),
    ("GET /v4/sessions/$S/players?trace=true", ""),
    ("DELETE /v4/sessions/$S/players/7", ""),
    ("GET /v4/info", ""),
    ("OPTIONS /v4/stats", ""),
    (
        "GET /v4/websocket HTTP/1.1\r\nuser-id: 1\r\nupgrade: websocket\r\nconnection: upgrade\r\nsec-websocket-version: 13\r\n"
        "sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nx: ",
        "",
    ),
]:
    write("rest", line + "\n" + (body if isinstance(body, str) else json.dumps(body, ensure_ascii=False)))

readme = (SRC / "README.md").read_text() + (SRC / "docs/operations.md").read_text()
write(
    "yaml",
    *re.findall(r"```ya?ml\n(.*?)```", readme, re.S),
    (SRC / "crates/bench/config/api.yml").read_text(),
    'server.port: "${A:${PORT:2333}}"\na: &x {b: [1, 0x1f, 1_0, ~]}\nc: *x\nd: |\n  e\nplugins.demo[0].users: [{name: "${server.port}"}]',
    'a: "${b}"\nb: "${a}"',
    'lavalink:\n  plugins:\n    - dependency: "a:b:1"\n      snapshot: false\n  server:\n    filters: {volume: false}\n'
    '    ratelimit: {ipBlocks: ["10.0.0.0/8"], strategy: RotateOnBan}\n    timeouts: {connectTimeoutMs: 3000}\nlogging:\n  level: {root: INFO}\n',
)
for folder in sorted(OUT.iterdir()):
    print(folder.name, len(list(folder.glob("seed-*"))), sum(p.stat().st_size for p in folder.glob("seed-*")))
