"""The JAR decides the responses, causes and requests. The exceptions are checked here."""

from array import array
from base64 import b64decode, b64encode
from collections import defaultdict
from copy import deepcopy
import json
from pathlib import Path
from urllib.parse import quote_plus, unquote_plus

JAVA = Path("java")
RUST = Path("rust")


def author(track, name):
    """Change only the modified UTF of the name (ASCII here) and the size of the envelope."""
    raw = b64decode(track["encoded"])
    offset = 7 + int.from_bytes(raw[5:7], "big")
    n = int.from_bytes(raw[offset : offset + 2], "big")
    assert raw[offset + 2 : offset + 2 + n].decode() == track["info"]["author"]
    body = raw[4:offset] + len(name).to_bytes(2, "big") + name.encode() + raw[offset + 2 + n :]
    track["encoded"] = b64encode((len(body) | 1 << 30).to_bytes(4, "big") + body).decode()
    track["info"]["author"] = name


def loads():
    expected = json.loads((JAVA / "loads.json").read_text())
    actual = json.loads((RUST / "loads.json").read_text())
    assert len(json.loads(Path("cases.json").read_text())) == len(expected) == len(actual)
    assert expected.keys() == actual.keys()
    for name in ("getyarn", "beam", "mixer", "yandex"):
        assert expected[name][1]["info"]["sourceName"] == "http"
    assert expected["ym"][0] == "empty"
    # Decisions 28 and 17.
    rows = expected["bc-search"][1]
    assert [t["info"]["author"] for t in rows] == ["", "Smith", "Blue", "Test"]
    for track, name in zip(rows, ["Abby", "Toby Smith", "Baby Blue", "Test"], strict=True):
        author(track, name)
    assert expected["album-noartist"] == expected["bc-notitle"]
    assert expected["album-broken"] == expected["bc-noduration"]
    expected["album-noartist"] = expected["album-empty"]
    expected["album-broken"] = deepcopy(expected["album-normal"])
    del expected["album-broken"][1]["tracks"][0]
    for name in expected:
        assert actual[name] == expected[name], (name, expected[name], actual[name])
    print(len(expected), "loads, information and encoded tracks, errors and causes identical after corrections")


def requests(root):
    result = defaultdict(list)
    for line in (root / "requests").read_text().splitlines():
        case, method, url, headers, body = json.loads(line)
        headers = {k.lower(): v for k, v in headers.items()}
        if headers["host"] == "api.dmc.nico":
            body = json.loads(body)
        if headers["host"] == "usher.ttvnw.net" and root == RUST:
            prefix, query = url.split("?token=")
            token, suffix = query.split("&", 1)
            raw = unquote_plus(token)
            # Pitfall 27. Java reformats the value. Rust must return the signed bytes.
            assert raw in ['{"z":7,"expires":' + exp + ', "a":"escaped\\u0020value+/="}' for exp in ("104", "190")]
            assert token == quote_plus(raw)
            compact = json.dumps(json.loads(raw), separators=(",", ":"))
            url = prefix + "?token=" + quote_plus(compact) + "&" + suffix
        result[case].append((method, url, headers, body))
    return result


def compare_requests():
    java, rust = requests(JAVA), requests(RUST)
    # SRC-162. The first page fails at Java startup, the second is deferred in Rust.
    assert "startup" not in rust and "play-keys" not in rust
    (home,) = java.pop("startup")
    assert home[:2] == ("GET", "/") and home[2]["host"] == "www.twitch.tv"
    assert java.pop("play-keys") == [home]
    java["play-tw-full"].insert(0, home)
    a, b = java.pop("heartbeat"), rust.pop("heartbeat")
    for requests_, expected in [(a, False), (b, True)]:
        jump = next(i for i, (_, _, h, _) in enumerate(requests_) if "range" in h)
        beats = [(i, r) for i, r in enumerate(requests_) if "_method=PUT" in r[1]]
        assert any(i < jump for i, _ in beats)
        assert bool([i for i, _ in beats if i > jump]) == expected
        for counter, (_, request) in enumerate(beats):
            assert request[3]["counter"] == counter
            assert request[:2] == ("POST", "/api/sessions/local?_format=json&_method=PUT")
            if counter:
                assert request[2] == a[1][2]
                assert request[3] == {"counter": counter}
        if expected:
            assert sum(i > jump for i, _ in beats) >= 2
    assert b[3][3]["session"]["keep_method"]["heartbeat"]["lifetime"] == 5250
    assert sum("_method=PUT" in r[1] for r in rust["heartbeat-fail"]) == 1
    assert "private-bc-id" not in rust
    extra = {
        "private-bc-file",
        "private-vi-config",
        "private-vi-progressive",
        "private-vi-cdn",
        "private-tw-list",
        "private-ni-page",
        "private-ni-content",
        "vi-private-part",
        "tw-private-part",
        "heartbeat-cancel",
        "heartbeat-drop",
        "heartbeat-fail",
    }
    assert rust.keys() - java.keys() == extra, rust.keys() - java.keys()
    assert not java.keys() - rust.keys()
    for name, expected in java.items():
        actual = rust[name]
        # The 100 ms timeout may already have elapsed when the last playlist returns.
        if name in {"play-tw-full", "play-tw-seek", "play-tw-expires", "play-vi-absolute", "play-vi-hls"}:
            for log in (expected, actual):
                last = next(i for i, r in enumerate(log) if r[1] == "/p1.ts")
                assert log[last + 1 :] in ([log[last - 1]], [log[last - 1]] * 2)
                del log[last + 2 :]
        assert actual == expected, (name, expected, actual)
    print(len(java), "HTTP scenarios, methods, paths, headers and bodies compared, heartbeats confirmed")


def playback():
    expected = (JAVA / "played.tsv").read_text().splitlines()
    actual = (RUST / "played.tsv").read_text().splitlines()
    assert len(expected) == len(actual) == len(Path("play.tsv").read_text().splitlines())
    signals = 0
    peak = 0
    for a, b in zip(expected, actual, strict=True):
        assert a == b, (a, b)
        name, status = a.split("\t", 1)
        ref, got = (array("h", (root / (name + ".pcm")).read_bytes()) for root in (JAVA, RUST))
        if not ref:
            assert not got and status != "-", name
            continue
        assert abs(len(ref) - len(got)) <= 2 * 2 * 960, (name, len(ref), len(got))
        # Decoder delay and incomplete last frame. No realignment by search.
        skip = (2304 if name == "bc-seek" else 0) if name.startswith("bc-") else 720
        begin = 2 * 2048
        end = min(len(ref) - 2 * skip, len(got)) - begin
        assert end - begin > 96000, name
        x, y = ref[begin + 2 * skip : end + 2 * skip], got[begin:end]
        rms = (sum((u - v) ** 2 for u, v in zip(x, y, strict=True)) / sum(u * u for u in x)) ** 0.5
        assert rms < 0.001, (name, rms)
        signals += 1
        peak = max(peak, rms)
    print(len(expected), "playbacks, including", signals, "signals, maximum relative RMS difference", round(peak, 6))


loads()
compare_requests()
playback()
