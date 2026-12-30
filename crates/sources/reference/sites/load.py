"""The server provides the REST responses. The player of its JAR is then exercised directly."""

import json
import os
from pathlib import Path
import subprocess
import time
from urllib.parse import urlencode
from urllib.request import Request, urlopen

os.chdir("/work/java")
base = [
    "/jre/bin/java",
    "-Xmx320m",
    "-XX:ActiveProcessorCount=1",
    "-Djavax.net.ssl.trustStore=/work/test.p12",
    "-Djavax.net.ssl.trustStorePassword=changeit",
]
args = base + [
    "-jar",
    "/ref/Lavalink.jar",
    "--server.address=127.0.0.1",
    "--server.port=2333",
    "--lavalink.server.password=test",
]
args += ["--lavalink.server.sources." + s + "=false" for s in ("youtube", "soundcloud", "local")]
args += ["--lavalink.server.sources." + s + "=true" for s in ("bandcamp", "twitch", "vimeo", "nico", "http")]


def get(path):
    req = Request("http://127.0.0.1:2333/v4/" + path, headers={"Authorization": "test"})
    with urlopen(req, timeout=12) as result:
        return json.load(result)


with open("log", "w") as log:
    site = subprocess.Popen(["python3", "/src/site.py", "java"], stderr=log)
    server = subprocess.Popen(args, stdout=log, stderr=log)
    try:
        try:
            for _ in range(160):
                try:
                    info = get("info")
                    assert info["version"]["semver"] == "4.3.0"
                    assert info["sourceManagers"] == ["bandcamp", "twitch", "vimeo", "niconico", "http"], info[
                        "sourceManagers"
                    ]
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
                    trace = data.pop("causeStackTrace")
                    data["causes"] = [
                        line.removeprefix("Caused by: ")
                        for line in trace.splitlines()
                        if line.startswith("Caused by: ")
                    ]
                loads[key] = [kind, data]
            Path("loads.json").write_text(json.dumps(loads, indent=2))
            print(len(loads), "loads", flush=True)
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)
        subprocess.run(base + ["Reference"], check=True, timeout=75, stdout=log, stderr=log)
    finally:
        site.terminate()
        site.wait(timeout=5)
print("Playbacks finished")
