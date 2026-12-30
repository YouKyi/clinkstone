"""Loading by the pinned server, then playback of the same encoded tracks."""

import json
from pathlib import Path
import subprocess
import time
from urllib.parse import urlencode
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from site_scenarios import BASE, ACTIVE

paths = [
    "wav",
    "s/203",
    "s/206",
    "s/201",
    "s/202",
    "s/204",
    "s/300",
    "s/302",
    "s/304",
    "s/401",
    "s/403",
    "s/404",
    "s/410",
    "s/429",
    "s/500",
    "s/503",
    "redir/301",
    "redir/302",
    "redir/303",
    "redir/307",
    "redir/308",
    "loop/4",
    "loop/5",
    "badloc",
    "query/start",
    "cookies",
    "radio",
    "icy",
    "few",
    "garbage",
    "gzip",
    "deflate",
    "raw",
    "m3u",
    "m3u-radio",
    "empty-m3u",
    "pls",
    "pls11",
    "empty-pls",
    "plain",
    "html",
    "hls/fail-list",
    "hls/no-variant",
    "hls/two",
    "hls/main",
    "hls/media",
    "hls/bad",
    "hls/redirect",
    "hls/unsupported",
    "play-redirect",
    "play-403",
    "play-500",
    "play-503",
    "no-response",
    "cut",
    "ignore",
    "slow",
    "slow-body",
    "drip",
    "bad space",
    "bad%",
]
cases = {p: BASE + "/" + p for p in paths}
cases.update(
    {
        "uppercase": BASE.upper() + "/wav",
        "space": " " + BASE + "/wav",
        "ftp": "ftp://test",
        "ice": BASE.replace("http:", "icy:") + "/wav",
        "file": "/work/tone.wav",
        "local-list": "/work/plain.txt",
        "local-hls": "/work/local.m3u",
        "directory": "/work",
        "missing": "/work/absent",
        "file-uri": "file:///work/tone.wav",
    }
)
Path("cases.json").write_text(json.dumps(cases))


def get(path):
    req = Request("http://127.0.0.1:2333" + path, headers={"Authorization": "test"})
    with urlopen(req, timeout=15) as result:
        return json.load(result)


args = [
    "/jre/bin/java",
    "-Xmx320m",
    "-XX:ActiveProcessorCount=1",
    "-jar",
    "/ref/Lavalink.jar",
    "--server.address=127.0.0.1",
    "--server.port=2333",
    "--lavalink.server.password=test",
    "--lavalink.server.sources.local=true",
    "--lavalink.server.sources.http=true",
    "--lavalink.server.ratelimit.ipBlocks[0]=10.0.0.0/24",
]
args.extend(
    "--lavalink.server.sources." + s + "=false"
    for s in ("youtube", "bandcamp", "soundcloud", "twitch", "vimeo", "nico")
)
with open("server.log", "w") as log:
    server = subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT)
    try:
        for i in range(120):
            try:
                info = get("/v4/info")
                break
            except OSError:
                if server.poll() is not None:
                    raise RuntimeError("startup, see server.log")
                time.sleep(0.5)
        else:
            raise TimeoutError("startup")
        print(info["version"], info["sourceManagers"], flush=True)
        assert info["version"]["semver"] == "4.3.0"
        assert info["sourceManagers"] == ["local", "http"]
        try:
            status = get("/v4/routeplanner/status")
        except HTTPError as e:
            status = e.code
        assert status == 500, status
        assert "RotatingIpRoutePlanner.getCurrentAddress()" in Path("server.log").read_text()
        Path("initial.json").write_text(json.dumps(status))
        # TRK-019, example D of the inventory, Vimeo disabled.
        disabled = "AAAAMwABVAABQQAAAAAAAOpgABNodHRwczovL3ZpbWVvLmNvbS8xAAAFdmltZW8AAAAAAAAAAA=="
        try:
            get("/v4/decodetrack?" + urlencode({"encodedTrack": disabled, "trace": "true"}))
            raise AssertionError("disabled Vimeo accepted")
        except HTTPError as e:
            assert e.code == 500, e.code
            trace = json.load(e)["trace"]
            Path("disabled.json").write_text(json.dumps([disabled, trace]))
        java = {}
        with open("encoded.tsv", "w") as encoded:
            for name, identifier in cases.items():
                ACTIVE.write_text("java/" + name)
                record = get("/v4/loadtracks?" + urlencode({"identifier": identifier}))
                data, kind = record["data"], record["loadType"]
                if kind == "track":
                    print(name, data["encoded"], sep="\t", file=encoded)
                    data = data["info"]
                if kind == "error":
                    data["causes"] = [
                        s.removeprefix("Caused by: ")
                        for s in data.pop("causeStackTrace").splitlines()
                        if s.startswith("Caused by: ")
                    ]
                java[name] = [kind, data]
        Path("java.json").write_text(json.dumps(java, indent=2))
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait(timeout=5)
with open("play.log", "w") as log:
    subprocess.run(
        ["/jre/bin/java", "-Xmx256m", "Reference"], stdout=log, stderr=subprocess.STDOUT, check=True, timeout=90
    )
print(len(java), "loads and", len(Path("played.tsv").read_text().splitlines()), "Java playbacks")
