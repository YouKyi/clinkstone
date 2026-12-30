"""Scenarios limited to the loopback of the bench without network."""

from collections import Counter
import gzip
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import ssl
import threading
import time
import zlib

BASE = "http://127.0.0.1:18088"
ACTIVE = Path("active")
requests = Counter()
lock = threading.Lock()
wav = Path("tone.wav").read_bytes()
ts = Path("tone.ts").read_bytes()
mp3 = Path("tone.mp3").read_bytes()


class Site(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        self.connection.settimeout(20)

    def log_message(self, *args):
        pass

    def record(self):
        key = ACTIVE.read_text()
        with lock:
            requests[key, self.path] += 1
            count = requests[key, self.path]
            with open("requests.jsonl", "a") as out:
                print(
                    json.dumps(
                        [
                            key,
                            self.command,
                            self.path,
                            sorted(
                                (k.lower(), "***" if k.lower() == "proxy-authorization" else v)
                                for k, v in self.headers.items()
                            ),
                        ]
                    ),
                    file=out,
                )
        return count

    def do_CONNECT(self):
        # Local TLS termination, without ever opening a connection to the requested target.
        self.record()
        self.close_connection = True
        if (
            self.path not in ("[::1]:18089", "127.0.0.1:18089")
            or self.headers.get("Proxy-Authorization") != "Basic eDp5"
        ):
            self.send_error(403)
            return
        self.send_response(200)
        self.end_headers()
        with context.wrap_socket(self.connection, server_side=True) as tunnel:
            Site(tunnel, self.client_address, self.server)

    def do_GET(self):
        count = self.record()
        try:
            self.reply(self.path.lstrip("/"), count)
        except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
            self.close_connection = True

    def reply(self, name, count):
        status, content, mime = 200, wav, "audio/wav"
        headers = {}
        if name.startswith("s/"):
            status = int(name[2:])
        elif name.startswith("redir/"):
            status = int(name[6:])
            headers["Location"] = "../wav"
        elif name.startswith("loop/"):
            n = int(name[5:])
            if n:
                status, headers["Location"] = 302, f"/loop/{n - 1}"
        elif name == "badloc":
            status, headers["Location"] = 301, "/a b"
        elif name == "query/start":
            status, headers["Location"] = 302, "?v=1"
        elif name == "cookies":
            status, headers["Location"] = 302, "/only/target"
            headers["Set-Cookie"] = "part=abc; Path=/only/"
        elif name == "only/target":
            status = 404 if self.headers.get("Cookie") == "part=abc" else 403
        elif name == "radio":
            content, mime = mp3, "audio/mpeg; charset=x"
            headers.update({"icy-description": "Café", "icy-name": "Témoin", "icy-url": "non"})
        elif name == "icy":
            self.protocol_version = "ICY"
            self.close_connection = True
        elif name in ("few", "garbage"):
            self.wfile.write(b"ignore\r\n" * (11 if name == "few" else 12))
        elif name in ("gzip", "deflate", "raw"):
            content = gzip.compress(wav) if name == "gzip" else zlib.compress(wav, wbits=-15 if name == "raw" else 15)
            headers["Content-Encoding"] = "gzip" if name == "gzip" else "deflate"
        elif name == "m3u":
            content = f"#EXTM3U\n{BASE}/wav\n{BASE}/no".encode()
        elif name == "m3u-radio":
            content = f"#EXTM3U\n#EXTINF:-1,Titre\n{BASE}/wav".encode()
        elif name == "empty-m3u":
            content = b"#EXTM3U\n"
        elif name == "pls":
            content = f"[Playlist]\nFile1={BASE}/wav\nTitle1=Liste\n".encode()
        elif name == "pls11":
            content = ("[playlist]\n" + "".join(f"File{i}={BASE}/song{i}\n" for i in range(1, 12))).encode()
        elif name == "empty-pls":
            content = b"[playlist]\nFile1=relative"
        elif name == "plain":
            content = f"{BASE}/pls\n{BASE}/no".encode()
        elif name == "html":
            content, mime = b"<html>not audio</html>", "text/html"
        elif name == "hls/fail-list" and count > 1:
            status = 403
        elif name == "hls/no-variant" and count > 1:
            content = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=200\n"
        elif name == "hls/two":
            content = b"#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:0,\none.ts\n#EXTINF:0,\ntwo.ts\n"
        elif name in ("hls/main", "hls/fail-list", "hls/no-variant"):
            content = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=200\n/first\n#EXT-X-STREAM-INF:BANDWIDTH=400\nsecond"
        elif name in ("hls/first", "hls/media", "hls/bad", "hls/redirect", "hls/unsupported"):
            segment = {"hls/bad": "/s/403", "hls/redirect": "moved", "hls/unsupported": "/wav"}.get(name, "one.ts")
            content = f"#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:0,\n{segment}\n#EXT-X-ENDLIST\n".encode()
        elif name == "hls/moved":
            status, headers["Location"] = 301, "one.ts"
        elif name in ("hls/one.ts", "hls/two.ts"):
            content, mime = ts, "video/mp2t"
        elif name == "play-redirect" and count > 1:
            status, headers["Location"] = 302, "/wav"
        elif name == "play-403" and count > 1:
            status = 403
        elif name == "play-500" and count > 1:
            status = 500
        elif name == "play-503" and count == 2:
            status = 503
        elif name == "no-response" and count <= 4:
            self.close_connection = True
            return
        elif name in ("cut", "ignore") and count == 2:
            self.send_response(200)
            self.send_header("Content-Length", str(len(wav)))
            self.end_headers()
            self.wfile.write(wav[:20000])
            self.close_connection = True
            return
        elif name == "cut" and self.headers.get("Range"):
            start = int(self.headers["Range"][6:-1])
            status, content = 206, wav[start:]
            headers["Content-Range"] = f"bytes {start}-{len(wav) - 1}/{len(wav)}"
        elif name == "slow":
            time.sleep(4)
        elif name == "slow-body":
            self.send_response(200)
            self.send_header("Content-Length", str(len(wav)))
            self.end_headers()
            time.sleep(4)
            self.wfile.write(wav)
            return
        elif name == "drip":
            self.send_response(200)
            self.send_header("Content-Length", str(len(wav)))
            self.end_headers()
            for b in wav[:4]:
                self.wfile.write(bytes([b]))
                time.sleep(0.05)
            self.wfile.write(wav[4:])
            return
        if status >= 300:
            content = b""
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(content)))
        for k, v in headers.items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(content)


if __name__ == "__main__":
    Path("requests.jsonl").write_text("")
    plain = ThreadingHTTPServer(("127.0.0.1", 18088), Site)
    secure = ThreadingHTTPServer(("127.0.0.1", 18089), Site)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain("site.crt", "site.key")

    def sni(sock, name, context):
        Path("sni").write_text(str(name))

    context.set_servername_callback(sni)
    secure.socket = context.wrap_socket(secure.socket, server_side=True)
    threading.Thread(target=secure.serve_forever, daemon=True).start()
    plain.serve_forever()
