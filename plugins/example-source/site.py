"""Fake catalog of the internal Docker bench. Two fixed signals, without outbound network."""

import io
import json
import math
from pathlib import Path
import ssl
import struct
import subprocess
import threading
import wave
from http.server import BaseHTTPRequestHandler, HTTPServer


def tone(hz, seconds=4):
    data = io.BytesIO()
    with wave.open(data, "wb") as writer:
        writer.setparams((1, 2, 48000, 0, "NONE", ""))
        sample = struct.Struct("<h")
        second = b"".join(sample.pack(round(4000 * math.sin(2 * math.pi * hz * i / 48000))) for i in range(48000))
        writer.writeframes(second * seconds)
    return data.getvalue()


TRACKS = [
    {"id": "1", "title": "Signal La", "file": "la", "ms": 4000},
    {"id": "2", "title": "Signal Mi", "file": "mi", "ms": 4000},
    # Same declared duration as the title, with only 11 s of signal on the bench.
    {"id": "3", "title": "USAT22204901", "file": "hls", "ms": 173000},
    {"id": "4", "title": "Miroir", "file": "mirror", "ms": 173000},
]
MEDIA = {"/audio/la.wav": tone(440), "/audio/mi.wav": tone(660)}


class Site(BaseHTTPRequestHandler):
    timeout = 3

    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/catalogue":
            data = json.dumps(TRACKS).encode()
            mime = "application/json"
        elif self.path == "/burna-boy/song/last-last-us-version":
            data, mime = Path("/song.html").read_bytes(), "text/html"
        elif self.path.endswith("/master") and self.headers.get("X-Demo") == "example":
            uri = {"/variant/master": "http://other.test/list", "/hls/master": "/hls/a.m3u8"}.get(self.path, "list")
            data, mime = (
                f"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\n{uri}\n".encode(),
                "application/vnd.apple.mpegurl",
            )
        elif (self.path.endswith("/list") or self.path == "/hls/a.m3u8") and self.headers.get("X-Demo") == "example":
            uri = {"/outside/list": "http://other.test/part", "/internal/list": "/internal"}.get(self.path, "part")
            key = '#EXT-X-KEY:METHOD=AES-128,URI="key"\n' if self.path == "/encrypted/list" else ""
            data, mime = f"#EXTM3U\n{key}#EXTINF:0,\n{uri}\n#EXT-X-ENDLIST\n".encode(), "application/vnd.apple.mpegurl"
        elif self.path in ("/hls/part", "/cut/part") and self.headers.get("X-Demo") == "example":
            if "ts" not in MEDIA:
                MEDIA["ts"] = subprocess.run(
                    ["ffmpeg", "-v", "error", "-i", "pipe:0", "-ac", "2", "-c:a", "aac", "-f", "mpegts", "pipe:1"],
                    input=tone(440, 11),
                    stdout=subprocess.PIPE,
                    timeout=10,
                    check=True,
                ).stdout
            data, mime = MEDIA["ts"], "video/mp2t"
        elif self.path in MEDIA and self.headers.get("X-Demo") == "example":
            data, mime = MEDIA[self.path], "audio/wav"
        elif self.path in ("/internal", "/outside"):
            target = "127.0.0.1" if self.path == "/internal" else "other.test"
            self.send_response(302)
            self.send_header("Location", f"http://{target}:18089/catalogue")
            self.end_headers()
            return
        elif self.path == "/large":
            data, mime = b"x" * (2**20 + 1), "text/plain"
        elif self.path == "/slow":
            self.connection.settimeout(7)
            try:
                self.connection.recv(1)
            except TimeoutError:
                pass
            return
        else:
            self.send_error(404)
            return
        start = 0
        if "Range" in self.headers:
            value = self.headers["Range"]
            if not (
                value.startswith("bytes=")
                and value.endswith("-")
                and value[6:-1].isascii()
                and value[6:-1].isdigit()
                and len(value) < 20
                and int(value[6:-1]) < len(data)
            ):
                self.send_error(416)
                return
            start = int(value[6:-1])
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {start}-{len(data) - 1}/{len(data)}")
        else:
            self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data) - start))
        self.end_headers()
        if self.path == "/cut/part" and not start:
            self.wfile.write(data[: len(data) // 2])
            self.close_connection = True
        else:
            self.wfile.write(data[start:])


if __name__ == "__main__":
    if Path("/song.html").exists():
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain("/site.crt", "/site.key")
        secure = HTTPServer(("0.0.0.0", 443), Site)
        secure.socket = tls.wrap_socket(secure.socket, server_side=True)
        threading.Thread(target=secure.serve_forever, daemon=True).start()
    with HTTPServer(("0.0.0.0", 18089), Site) as server:
        server.serve_forever()
