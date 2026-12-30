"""Artificial signals and scenarios of the sources work package. Internal Docker network only."""

import collections
import http.server
import importlib.util
import os
from pathlib import Path
import ssl
import subprocess
import threading
import time


def ffmpeg(*args):
    subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-y", *args], check=True, timeout=20)


def module(name, filename):
    spec = importlib.util.spec_from_file_location(name, filename)
    obj = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(obj)
    return obj


ffmpeg("-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=3", "-ac", "2", "tone.wav")
ffmpeg("-i", "tone.wav", "-b:a", "128k", "-map_metadata", "-1", "-id3v2_version", "0", "-write_xing", "0", "tone.mp3")
ffmpeg("-i", "tone.wav", "-c:a", "aac", "-f", "mpegts", "tone.ts")
ffmpeg("-i", "tone.wav", "-c:a", "aac", "-movflags", "+faststart", "tone.m4a")
if Path("site.crt").exists():
    ffmpeg("-stream_loop", "9", "-i", "tone.wav", "long.wav")
loops = "19" if os.getenv("LVRS_MEASURE") or os.getenv("LVRS_RADIO") else "9"
ffmpeg("-stream_loop", loops, "-i", "tone.wav", "-b:a", "128k", "-write_xing", "0", "long.mp3")
ffmpeg("-stream_loop", loops, "-i", "tone.wav", "-c:a", "libopus", "-b:a", "96k", "long.ogg")
if os.getenv("LVRS_RADIO"):
    Path("connections").touch()
    ffmpeg(
        "-stream_loop", "19", "-i", "tone.wav", "-ar", "44100", "-ac", "2", "-c:a", "aac", "-b:a", "128k", "long.aac"
    )
if os.getenv("LVRS_MEASURE"):
    ffmpeg(
        "-stream_loop",
        loops,
        "-i",
        "tone.wav",
        "-ar",
        "44100",
        "-ac",
        "2",
        "-c:a",
        "aac",
        "-profile:a",
        "aac_low",
        "-b:a",
        "128k",
        "-movflags",
        "+faststart",
        "long.m4a",
    )
    # A seek ends when the new sound is received, even with ghosting.
    ffmpeg(
        "-f",
        "lavfi",
        "-i",
        "sine=440:sample_rate=48000:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=880:sample_rate=48000:duration=30",
        "-filter_complex",
        "[0][1]concat=n=2:v=0:a=1",
        "-ac",
        "2",
        "seek.wav",
    )
Path("active").write_text("assembly")
base = module("http_site", "/src/site_scenarios.py")
base.BASE = "http://site.test:18088"


def interrupted(handler, data, count, ignore=False):
    start = int(handler.headers.get("Range", "bytes=0-")[6:-1])
    if count == 2:
        assert start == len(data) // 2, start
        handler.send_response(503)
        handler.send_header("Content-Length", "0")
        handler.end_headers()
        return
    if ignore:
        start = 0
    handler.send_response(206 if start else 200)
    if start:
        handler.send_header("Content-Range", f"bytes {start}-{len(data) - 1}/{len(data)}")
    handler.send_header("Content-Length", str(len(data) - start))
    handler.end_headers()
    if count == 1:
        handler.wfile.write(data[: len(data) // 2])
        handler.close_connection = True
    else:
        handler.wfile.write(data[start:])


class Handler(base.Site):
    def reply(self, name, count):
        if name in ("radio.aac", "radio.mp3", "radio.ogg"):
            with Path("connections").open("ab") as log:
                log.write(b"+")
            self.send_response(200)
            self.send_header("Connection", "close")
            self.end_headers()
            self.close_connection = True
            with open(name.replace("radio.", "long."), "rb") as media:
                while data := media.read(4096):
                    self.wfile.write(data)
            return
        if name.startswith("live-"):
            # Three segments of 3 s at a time. A segment gone from the playlist no longer exists.
            now = int(time.time()) // 3
            host, _, part = name[5:].partition("/")
            if part:
                with Path(f"live-{host}").open("a") as log:
                    log.write(f"{now - int(part)}\n")
                if int(part) < now - 3:
                    return super().reply("s/404", count)
                data = base.ts
            else:
                data = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n"
                data += "".join(f"#EXTINF:3,\n{base.BASE}/{name}/{k}\n" for k in range(now - 2, now + 1))
                data = data.encode()
            self.send_response(200)
            if not part:
                self.send_header("Content-Type", "application/vnd.apple.mpegurl")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        if name.startswith("outage/"):
            _, kind, mode, *part = name.split("/")
            if mode == "failed":
                time.sleep(0.3)
                return super().reply("s/403", count)
            if kind == "ts" and not part:
                data = f"#EXTM3U\n#EXTINF:0,\n{base.BASE}/{name}/part\n#EXT-X-ENDLIST".encode()
            else:
                data = base.ts if kind == "ts" else base.mp3
                if mode in ("cut", "shared"):
                    if mode == "shared" and count == 1:
                        time.sleep(0.3)
                    return interrupted(self, data, count, kind == "mp3")
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        if name.startswith("slow-load") or (name.startswith("slow-open") and count > 1):
            time.sleep(1.3)
        if name == "slow-seek.wav" or (name == "seek.wav" and os.getenv("LVRS_MEASURE")):
            data = Path("seek.wav" if name == "seek.wav" else "long.wav").read_bytes()
            start = int(self.headers.get("Range", "bytes=0-")[6:-1])
            if start and name == "slow-seek.wav":
                time.sleep(1.3)
            self.send_response(206 if start else 200)
            if start:
                self.send_header("Content-Range", f"bytes {start}-{len(data) - 1}/{len(data)}")
            self.send_header("Content-Length", str(len(data) - start))
            self.send_header("Content-Type", "audio/wav")
            self.end_headers()
            self.wfile.write(data[start:])
            return
        if name.startswith("late-error"):
            if count > 1:
                return super().reply("s/403", count)
            self.send_response(200)
            self.send_header("Content-Length", str(len(base.wav)))
            self.end_headers()
            self.wfile.write(base.wav[:300000])
            self.close_connection = True
            return
        if name in ("long.mp3", "long.ogg", "tone.m4a", "long.m4a"):
            data = Path(name).read_bytes()
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.send_header(
                "Content-Type", {"mp3": "audio/mpeg", "ogg": "audio/ogg", "m4a": "audio/mp4"}[Path(name).suffix[1:]]
            )
            self.end_headers()
            self.wfile.write(data)
            return
        return super().reply(name, count)


class Site(http.server.ThreadingHTTPServer):
    request_queue_size = 256

    def handle_error(self, *_):
        # A DELETE during a load cuts off the fake site's client.
        pass


if Path("site.crt").exists():
    sc = module("sc", "/src/soundcloud/site.py")
    sc.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    sc.context.load_cert_chain("site.crt", "site.key")
    sc.work = Path("/work")
    sc.journal = Path("sc-requests")
    sc.counts = collections.Counter()
    sc.lock = threading.Lock()
    for i in range(3):
        Path(f"U{i}").write_bytes(base.mp3[i * 42 * 384 : (i + 1) * 42 * 384])
    Path("all.mp3").write_bytes(base.mp3)

    class Audio(sc.Handler):
        def setup(self):
            super().setup()
            self.connection.settimeout(110)
            self.old = not Path("freeze").exists()

        def do_GET(self):
            path = self.path.split("?")[0]
            if not path.startswith("/outage/"):
                return super().do_GET()
            _, _, kind, mode, part = path.split("/")
            if mode.startswith("pause") and self.old and Path("freeze").exists():
                time.sleep(15)
                self.close_connection = True
                return
            with sc.lock:
                sc.counts[path] += 1
                count = sc.counts[path]
            prefix = f"{sc.CDN}/outage/{kind}/{mode}/"
            if part == "lookup":
                return self.reply({"url": prefix + "list"})
            if part == "list":
                lines = ["#EXTM3U"]
                if kind == "A":
                    lines.append(f'#EXT-X-MAP:URI="{prefix}init"')
                if mode.startswith("pause"):
                    lines.extend(f"#EXTINF:1,\n{prefix}{i}" for i in range(6180))
                else:
                    lines.extend([f"#EXTINF:3,\n{prefix}body{count}"])
                return self.reply("\n".join(lines))
            if mode.startswith("pause"):
                return self.reply(Path(f"U{int(part) % 3}").read_bytes())
            if mode == "redirect":
                if part == "body1":
                    return self.reply(status=302, Location=prefix + "target?signature=fixture")
                return self.reply(status=400)
            if part == "init":
                return self.reply(Path("outage-init.mp4").read_bytes())
            data = Path({"A": "outage0.m4s", "O": "outage.ogg", "U": "tone.mp3"}[kind]).read_bytes()
            if mode == "cut":
                if part == "body1":
                    if kind == "U" and count == 1:
                        time.sleep(5)
                        self.close_connection = True
                        return
                    return self.reply(status={"A": 403, "O": 404, "U": 410}[kind])
                assert part == "body2", part
                return interrupted(self, data, count, kind == "O")
            return self.reply(data)

    if os.getenv("LVRS_OUTAGE"):
        ffmpeg("-i", "tone.wav", "-c:a", "libopus", "outage.ogg")
        ffmpeg(
            "-i",
            "tone.wav",
            "-c:a",
            "aac",
            "-hls_segment_type",
            "fmp4",
            "-hls_time",
            "6",
            "-hls_fmp4_init_filename",
            "outage-init.mp4",
            "outage.m3u8",
        )
    secure = sc.Server((os.getenv("LVRS_SC_BIND", "0.0.0.0"), 443), Audio)
    threading.Thread(target=secure.serve_forever, daemon=True).start()

with Site(("0.0.0.0", 18088), Handler) as server:
    Path("ready").touch()
    server.serve_forever()
