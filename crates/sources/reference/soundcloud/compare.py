"""Both JARs are the oracles. Only the decided differences are allowed."""

from array import array
from collections import defaultdict
import json
from pathlib import Path


def requests(root):
    by_case = defaultdict(list)
    ports = defaultdict(set)
    for line in (root / "requests").read_text().splitlines():
        case, method, url, headers, port = json.loads(line)
        headers = {k.lower(): v for k, v in headers.items()}
        by_case[case].append((method, url, headers))
        if headers["host"] == "audio.sndcdn.com":
            ports[case].add(port)
    if root.name == "rust":
        for fmt in "OUA":
            # Playlist, optional init and segments reuse the same connection.
            assert len(ports[f"play-{fmt}-0"]) == 1, (fmt, ports)
    return by_case


def statuses(root):
    return dict(line.split("\t", 1) for line in (root / "played.tsv").read_text().splitlines())


def pcm(root, name):
    return array("h", (root / (name + ".pcm")).read_bytes())


def compare(name, a, b, frames):
    # Interleaved stereo. The 2048 samples at each edge cover the codec windows.
    shift = frames * 2
    assert abs(len(b) - len(a) - shift) <= 4800, (name, len(a), len(b), shift)
    span = range(max(0, -shift) + 4096, min(len(a), len(b) - shift) - 4096)
    assert len(span) > 32000, name
    energy = sum(a[i] ** 2 for i in span)
    error = sum((a[i] - b[i + shift]) ** 2 for i in span)
    assert energy and error < 1e-6 * energy, (name, error, energy)
    print(
        f"{name:12} {len(a) // 2:6} / {len(b) // 2:6} samples per channel, relative RMS difference {(error / energy) ** 0.5:.6f}"
    )


official, bot, rust = map(Path, ("official", "bot", "rust"))
up, ref, actual = [json.loads((root / "loads.json").read_text()) for root in (official, bot, rust)]
a, b, c = map(requests, (official, bot, rust))
assert up.keys() == ref.keys() == actual.keys() == dict(json.loads(Path("cases.json").read_text())).keys()
for case, value in ref.items():
    assert a[case] == b[case] == c[case], (case, a[case], b[case], c[case])
    # Decision 17 keeps "free" even if its neighbor has no format.
    result = ref["search-smoke"] if case == "search-baditem" else value
    assert actual[case] == result, (case, result, actual[case])
    if case in ("mobile-noscheme", "liked-plain"):
        reason = 'the return value of "java.net.URI.getHost()"'
        causes = up[case][1]["causes"]
        assert [msg.replace(reason, '"<parameter1>"') for msg in causes] == value[1]["causes"]
    elif case == "params":
        assert up[case][1]["info"]["identifier"].startswith("U:")
        assert value[1]["info"]["identifier"].startswith("O:")
    elif case in ("aac", "A", "drm", "likeddrm", "search-drmonly", "search-smoke", "short-search"):
        assert up[case] == ref["nothing"], case
    else:
        assert up[case] == value, case
assert ref["nothing"] == ref["search-baditem"]
assert ref["nothing"][1]["causes"] == ["java.lang.RuntimeException: Did not detect any supported formats"]
assert ref["search-smoke"][1][0]["info"]["title"] == "free"
assert a["three"] == b["three"] == c["three"]
assert a["no-client"] == b["no-client"] == c["no-client"]
for case in ("refresh", "changed", "shorter", "renewfail"):
    assert a[case] == b[case][:-1] == c[case], case
    version = 2 if case == "refresh" else 1
    assert b[case][-1][1] == f"/init?v={version}", case
print(len(actual), "loads, encoded tracks, errors, headers and renewals checked")

up, ref, actual = map(statuses, (official, bot, rust))
assert ref == actual, (ref, actual)
offsets = {
    "O-1500": -960,
    "U-1500": -2304,
    "M-1500": -1152,
    # Without sidx the JAR loses the first fragment. The whole signal is also checked below.
    "A-0": 47408,
    "A-1500": 47408,
    "signed": 47408,
}
cases = [line.split("\t") for line in Path("play.tsv").read_text().splitlines()]
assert up.keys() == ref.keys() == {row[0] for row in cases}
for name, fmt, ms, _ in cases:
    key = "play-" + name
    if fmt == "A":
        # YK-SC-12: unknown prefix on the official version, reload by URI.
        assert a[key] == a["play-old"] and up[name] == "-", name
        assert pcm(official, name) == pcm(official, "M-" + ms), name
    else:
        assert up[name] == ref[name] and a[key] == b[key], name
        assert pcm(official, name) == pcm(bot, name), name
    if name in ("noaudio", "unknown"):
        # The invalid init can stop the producer just before its first look-ahead.
        assert b[key][-1][1] == "/A0" and c[key] in (b[key], b[key][:-1]), name
    else:
        assert c[key] == b[key], (name, b[key], c[key])
    java, ours = pcm(bot, name), pcm(rust, name)
    if ms == "8000" or (ref[name] != "-" and name != "badpart"):
        assert not java and not ours, name
    else:
        compare(name, java, ours, offsets.get(name, 0))

assert len(c["play-cut"]) == 3 and c["play-cut"][-1][2]["range"] == "bytes=23456-"
assert pcm(rust, "cut") == pcm(rust, "M-0")
original = pcm(Path("."), "original")
compare("AAC full", original, pcm(rust, "A-0"), 0)
# 47 frames of 1024 samples per fragment, then 500 ms at 48 kHz.
compare("AAC seek", original, pcm(rust, "A-1500"), -(47 * 1024 + 24000))
print(len(ref), "playbacks checked")
