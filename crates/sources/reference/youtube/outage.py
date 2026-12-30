"""120 s AAC file and dropped connections at a given byte, in the isolated network of the bench."""

import os
from pathlib import Path
import ssl
import threading
import time
from urllib.parse import urlsplit, parse_qs

import fake

case = os.environ["LVRS_CASE"]
audio = Path("tone.m4a").read_bytes()
silent = case.startswith("quiet") or case == "offline"
cut = 490000 if silent else 420000
affected = 25 if case == "burst" or case.endswith("x25") else 1
barrier = threading.Barrier(affected, timeout=12)
resume_at = None
lock = threading.Lock()
counts = {}
log = Path("/probe/attempts")
log.write_text("")


class Handler(fake.Handler):
    def handle(self):
        # The player stops before the end of the two minutes of the file.
        try:
            super().handle()
        except (ConnectionError, ssl.SSLError):
            pass

    def handle_api(self, body):
        global resume_at
        path = urlsplit(self.path)
        self.label = case
        if path.path.endswith("/player"):
            ident = body["videoId"]
            client = body["context"]["client"]["clientName"]
            if client in ("ANDROID_VR", "ANDROID_MUSIC"):
                return self.reply(fake.player(ident, client, "login", 0))
            if client == "ANDROID":
                return self.reply({"broken": True})
            assert client == "IOS", client
            with lock:
                version = counts[ident] = counts.get(ident, 0) + 1
            data = fake.player(ident, "IOS", "audio", version)
            data["videoDetails"]["lengthSeconds"] = "120"
            data["streamingData"]["adaptiveFormats"] = [
                {
                    "itag": 140,
                    "contentLength": str(len(audio)),
                    "bitrate": 128000,
                    "mimeType": 'audio/mp4; codecs="mp4a.40.2"',
                    "url": f"https://rr.googlevideo.com/file?id={ident}&v={version}&itag=140",
                }
            ]
            if case == "private" and version > 1:
                data["playabilityStatus"] = {"status": "LOGIN_REQUIRED", "reason": "This video is private"}
            return self.reply(data)
        if path.path != "/file":
            return super().handle_api(body)
        args = parse_qs(path.query)
        ident = args["id"][0]
        start, end = map(int, args["range"][0].split("-"))
        broken = not case.startswith("memory") and int(ident) <= affected
        if broken and start == 0:
            self.send_response(200)
            self.send_header("Content-Length", str(len(audio)))
            self.send_header("Content-Type", "audio/mp4")
            self.end_headers()
            self.wfile.write(audio[:cut])
            barrier.wait()
            if silent:
                with lock:
                    if resume_at is None:
                        duration = 65 if case == "offline" else int(case[5:].split("x")[0])
                        resume_at = time.monotonic() + duration
                time.sleep(max(0, resume_at - time.monotonic()))
                self.wfile.write(audio[cut:])
            self.close_connection = True
            return
        if broken and start == cut:
            with lock:
                n = counts[(ident, start)] = counts.get((ident, start), 0) + 1
                now = time.monotonic_ns()
                with log.open("a") as out:
                    print(ident, n, args["v"][0], start, now, file=out)
                print(ident, n, args["v"][0], start, now, flush=True)
            if silent:
                if time.monotonic() < resume_at:
                    if case == "offline":
                        time.sleep(3.5)
                    self.close_connection = True
                    return
                return self.reply(audio[start : end + 1], 200, "audio/mp4")
            if case == "flaky" and n == 1:
                self.send_response(200)
                self.send_header("Content-Length", str(len(audio) - start))
                self.end_headers()
                self.close_connection = True
                return
            if case == "flaky" and n == 2:
                return self.reply(b"", 503)
            if n <= 2 or case in ("denied", "stop", "seek"):
                Path("/probe/refused").touch()
                if case == "denied":
                    time.sleep(2.5)
                return self.reply(b"", 403)
        if broken and start != cut:
            assert case == "seek" and start > len(audio) // 2, start
        return self.reply(audio[start : end + 1], 200, "audio/mp4")


fake.WEBM = Path("tone.m4a")
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("site.crt", "site.key")
fake.ThreadingHTTPServer.request_queue_size = 64
with fake.ThreadingHTTPServer(("127.0.0.1", 443), Handler) as server:
    server.socket = context.wrap_socket(server.socket, server_side=True)
    Path("/probe/ready").touch()
    server.serve_forever()
