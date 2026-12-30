"""REST load by the real server, followed by the player of the same JAR."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time
from urllib.parse import urlencode
from urllib.request import Request, urlopen

name = sys.argv[1]
os.chdir("/work/" + name)
root, binary = ("/ref", "/jre/bin/java") if name == "official" else ("/bot", "/bot-jre/bin/java")
base = [
    binary,
    "-Xmx320m",
    "-XX:ActiveProcessorCount=1",
    "-Djavax.net.ssl.trustStore=/work/test.p12",
    "-Djavax.net.ssl.trustStorePassword=changeit",
]
args = base + [
    "-jar",
    root + "/Lavalink.jar",
    "--server.address=127.0.0.1",
    "--server.port=2333",
    "--lavalink.server.password=test",
    "--lavalink.server.sources.soundcloud=true",
    "--lavalink.server.soundcloudFilterOutPreviewTracks=true",
]
args += [
    "--lavalink.server.sources." + s + "=false"
    for s in ("youtube", "bandcamp", "twitch", "vimeo", "nico", "http", "local")
]
cp = [*base, "-cp", f"/work:{root}/BOOT-INF/classes:{root}/BOOT-INF/lib/*"]


def get(path):
    req = Request("http://127.0.0.1:2333/v4/" + path, headers={"Authorization": "test"})
    with urlopen(req, timeout=12) as result:
        return json.load(result)


with open("log", "w") as log:
    site = subprocess.Popen(["python3", "/src/site.py", name], stderr=log)
    server = subprocess.Popen(args, stdout=log, stderr=log)
    try:
        try:
            for _ in range(120):
                try:
                    info = get("info")
                    assert info["version"]["semver"] == "4.3.0"
                    assert info["sourceManagers"] == ["soundcloud"]
                    break
                except OSError:
                    if server.poll() is not None:
                        raise RuntimeError("startup, see log")
                    time.sleep(0.5)
            else:
                raise TimeoutError("startup")
            loads = {}
            for key, identifier in json.loads(Path("/work/cases.json").read_text()):
                Path("active").write_text(key)
                record = get("loadtracks?" + urlencode({"identifier": identifier}))
                data, kind = record["data"], record["loadType"]
                if kind == "error":
                    data["causes"] = [
                        line.removeprefix("Caused by: ")
                        for line in data.pop("causeStackTrace").splitlines()
                        if line.startswith("Caused by: ")
                    ]
                loads[key] = [kind, data]
            Path("loads.json").write_text(json.dumps(loads, indent=2))
            print(name, len(loads), "loads", flush=True)
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)
        subprocess.run(cp + ["Reference"], check=True, timeout=60, stdout=log, stderr=log)
        if name == "bot":
            subprocess.run(cp + ["PlaybackSmoke"], check=True, timeout=30, stdout=log, stderr=log)
    finally:
        site.terminate()
        site.wait(timeout=5)
print(name, "playbacks finished")
