"""Real Lavalink 4.3.0 and 4.8.3 JAR, in a network namespace with no egress."""

import base64
import json
import os
from pathlib import Path
import subprocess
import time
from urllib.parse import urlencode
from urllib.request import Request, urlopen

os.chdir("/work/java")
cp = os.environ["CLASSPATH"] + ":/work/java:/work/java/plugins/*"
subprocess.run(
    ["javac", "-proc:none", "-cp", cp, "-d", ".", "/src/Providers.java", "/src/Extensions.java", "/src/Playback.java"],
    check=True,
    timeout=30,
)
with open("resolver.log", "w") as log:
    subprocess.run(["java", "-cp", cp, "Providers"], stdout=log, check=True, timeout=15)
args = [
    "/jre/bin/java",
    "-Xmx320m",
    "-XX:ActiveProcessorCount=1",
    "-Djavax.net.ssl.trustStore=/work/test.p12",
    "-Djavax.net.ssl.trustStorePassword=changeit",
    "-jar",
    "/ref/Lavalink.jar",
    "--server.address=127.0.0.1",
    "--server.port=2333",
    "--lavalink.server.password=test",
]
args += [
    "--lavalink.server.sources." + s + "=false"
    for s in ("youtube", "soundcloud", "local", "bandcamp", "twitch", "vimeo", "nico", "http")
]


def call(path, body=None):
    req = Request(
        "http://127.0.0.1:2333/v4/" + path,
        data=body,
        method="PATCH" if body else "GET",
        headers={"Authorization": "test", "Content-Type": "application/json"},
    )
    with urlopen(req, timeout=15) as result:
        raw = result.read(4 << 20)
        return json.loads(raw) if raw else None


with open("log", "w") as log:
    site = subprocess.Popen(["python3", "/src/site.py", "java"], stderr=log)
    server = subprocess.Popen(args, stdout=log, stderr=log)
    try:
        for _ in range(160):
            try:
                info = call("info")
                assert info["version"]["semver"] == "4.3.0"
                assert {"name": "lavasrc-plugin", "version": "4.8.3"} in info["plugins"]
                Path("sources.json").write_text(json.dumps(info["sourceManagers"]))
                break
            except OSError:
                if server.poll() is not None:
                    raise RuntimeError("startup, see target/lavasrc/java/log")
                time.sleep(0.5)
        else:
            raise TimeoutError("startup")
        loads = {}
        for key, identifier in json.loads(Path("/work/cases.json").read_text()):
            Path("active").write_text(key)
            if key == "patch-sp":
                call("lavasrc/config", Path("/work/patch.json").read_bytes())
            record = call("loadtracks?" + urlencode({"identifier": identifier}))
            data, kind = record["data"], record["loadType"]
            if kind == "error":
                trace = data.pop("causeStackTrace")
                data["causes"] = [
                    line.removeprefix("Caused by: ") for line in trace.splitlines() if line.startswith("Caused by: ")
                ]
            loads[key] = [kind, data]
            if kind == "track":
                decoded = call("decodetrack?" + urlencode({"encodedTrack": data["encoded"]}))
                assert decoded == data, key
        # The old format ends right after the source name and the position.
        old = {}
        for key in ("sp", "am", "dz", "ym", "vk", "qb", "td", "js"):
            t = loads[key][1]
            raw = base64.b64decode(t["encoded"])
            name = t["info"]["sourceName"].encode()
            marker = len(name).to_bytes(2, "big") + name
            payload = raw[4 : raw.index(marker) + len(marker)] + (98765).to_bytes(8, "big")
            legacy = base64.b64encode((len(payload) | 0x40000000).to_bytes(4, "big") + payload).decode()
            decoded = call("decodetrack?" + urlencode({"encodedTrack": legacy}))
            old[key] = [legacy, decoded["info"], decoded["pluginInfo"]]
        Path("legacy.json").write_text(json.dumps(old))
        Path("loads.json").write_text(json.dumps(loads, indent=2))
        print(len(loads), "reference loads", flush=True)
        Path("active").write_text("extensions")
        Path("fixture-apple").write_text(
            json.loads(Path("/work/config.json").read_text())["applemusic"]["mediaAPIToken"]
        )
        subprocess.run(["java", *args[1:5], "-cp", cp, "Extensions"], stdout=log, check=True, timeout=35)
        with open("play.tsv", "w") as tracks:
            for name in ("tts", "dl", "vk", "qb", "sp", "am", "td", "dz-prev", "sp-prev"):
                kind, data = loads[name]
                track = data[0] if kind == "search" else data
                print(name, track["encoded"], sep="\t", file=tracks)
        subprocess.run(["java", *args[1:5], "-cp", cp, "Playback"], stdout=log, check=True, timeout=40)
    finally:
        for proc in (server, site):
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
