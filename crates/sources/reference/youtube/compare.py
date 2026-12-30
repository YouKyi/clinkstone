"""Strict comparison of the common observations and assertions of the decided differences."""

import base64
import json
from collections import defaultdict
from pathlib import Path
from statistics import median

version = Path("version").read_text()
legacy = version.startswith("7e11ffa8")
print("Comparison with youtube-plugin", version, flush=True)
java, rust = [json.loads(Path(s + ".json").read_text()) for s in ["java", "rust"]]
requests = defaultdict(list)
for row in Path("requests").read_text().splitlines():
    d = json.loads(row)
    case = d.pop("name")
    requests[case].append(d)
    if d["host"] == "rr.googlevideo.com":
        assert not any(d[k] for k in ("visitor", "authorization", "track")), case
        # The plugin forwards the cookie set by the first segment to the same host.
        assert not d["cookie"] or case in ("java/live", "java/live-rn"), case
    if d["path"] != "/youtubei/v1/player":
        assert not d["authorization"] and not d["track"]

assert set(java) == set(rust), (
    "Cases missing on the Rust side",
    java.keys() - rust.keys(),
    "on the plugin side",
    rust.keys() - java.keys(),
)
boot = [r["host"] for r in requests["boot"]]
assert boot in ([], ["api.github.com"]), boot
if legacy:
    assert boot
if version.startswith("cf4e0c0"):
    assert not boot
print("YT-034 GitHub check at startup: plugin", "yes" if boot else "no", ", Rust no")
assert not any(r["cookie"] for k, events in requests.items() for r in events if k.startswith("rust/"))


def describe(result):
    if result[0] not in ("search", "playlist", "track"):
        return result
    tracks = [result[-1]] if result[0] == "track" else result[-1]
    description = result[:-1] + [f"{len(tracks)} track(s)"]
    for encoded in tracks:
        # Fields of the v3 track to make a difference readable. The comparison covers all the bytes.
        raw = base64.b64decode(encoded)
        offset = 5

        def string():
            nonlocal offset
            n = int.from_bytes(raw[offset : offset + 2], "big")
            offset += 2 + n
            return raw[offset - n : offset].decode("utf-8", "replace")

        title, author = string(), string()
        length = int.from_bytes(raw[offset : offset + 8], "big")
        offset += 8
        ident = string()
        live = bool(raw[offset])
        offset += 1
        extra = []
        for _ in range(3):
            offset += 1
            extra.append(string() if raw[offset - 1] else None)
        description.append(
            dict(
                title=title,
                author=author,
                length=length,
                id=ident,
                live=live,
                uri=extra[0],
                image=extra[1],
                isrc=extra[2],
            )
        )
    return description


def duration_difference(a, b):
    # 92004cf no longer reads lengthText.simpleText. Only the eight duration bytes differ.
    if a[0] != b[0] or a[0] not in ("search", "playlist") or a[:-1] != b[:-1] or len(a[-1]) != len(b[-1]):
        return False
    for plugin, rust in zip(a[-1], b[-1]):
        left, right = map(base64.b64decode, [plugin, rust])
        offset = 5
        for _ in range(2):
            offset += 2 + int.from_bytes(right[offset : offset + 2], "big")
        if right[offset : offset + 8] != (8000).to_bytes(8, "big"):
            return False
        if left != right[:offset] + (2**63 - 1).to_bytes(8, "big") + right[offset + 8 :]:
            return False
    return True


durations = []
compared = 0
for name in list(java) + ["raw", "partial", "unknown", "itag", "tv-refused"]:
    a = requests["java/" + name]
    b = requests["rust/" + name]
    if name == "tv-refused":
        assert a and not b
        continue
    if legacy and name in ("missing", "empty-next", "empty", "empty-errors"):
        assert java[name] == ["empty"] and len(a) == 1
        if name in ("missing", "empty-next"):
            assert rust[name] == rust["literal-list"] and len(b) == 2 and b[1]["client"] == "MWEB"
        else:
            assert rust[name] == ["empty"] and len(b) == 7, (name, len(b))
        print(
            f"62046cd {name}: Java stops at the first empty one, Rust tries {len(b)} profiles and returns {rust[name][0]}"
        )
        b = b[:1]
    elif legacy and name in ("micro", "micro-owner", "untitled"):
        assert java[name][0] == "error" and rust[name][0] == "track", (name, java[name])
        print(f"85c8491 {name}: Java fails without a title, Rust reads the fallback metadata")
    elif legacy and name == "lockup":
        assert java[name][0] == "error" and rust[name][:3] == ["playlist", "Nouvelle liste", 1]
        assert [r["client"] for r in a] == ["MWEB", "WEB", "ANDROID_VR", "IOS", "ANDROID"]
        assert [r["client"] for r in b] == ["MWEB", "WEB", "WEB"]
        print("b86c840 lockup: Java finds no track, Rust reads two pages and selects the second track")
        a, b = a[:2], b[:2]
    elif name in java and java[name] != rust[name]:
        if version.startswith("cf4e0c0") and duration_difference(java[name], rust[name]):
            durations.append(name)
        else:
            raise AssertionError(f"{name} : plugin {describe(java[name])}, Rust {describe(rust[name])}")
    # YT-106. The Java model keeps EMBED even on the following searches and playlists.
    for req in a:
        if req.get("body") and not req["path"].endswith("/player"):
            ctx = req["body"]["context"]
            if "thirdParty" in ctx:
                assert ctx.pop("thirdParty") == {"embedUrl": "https://google.com"}
                assert ctx["client"].pop("clientScreen") == "EMBED"
    assert len(a) == len(b), (name, [q["path"] for q in a], [q["path"] for q in b])
    for n, (x, y) in enumerate(zip(a, b)):
        assert x == y, (name, n, {k: (x.get(k), y.get(k)) for k in set(x) | set(y) if x.get(k) != y.get(k)})
        compared += 1

if durations:
    print(
        "92004cf, lengthText.simpleText regression: plugin duration unknown, Rust 8,000 ms. Cases", ", ".join(durations)
    )
if version.startswith("cf4e0c0"):
    assert len(durations) == 17, durations

# YT-277 to 279. The reference abandons the seek and restarts the cut track from zero.
observed = {}
for line in Path("java.failures").read_text().splitlines():
    name, count, message = line.split(" ", 2)
    observed[name] = (int(count), message)
assert observed["seek"] == (0, "Something broke when playing the track."), observed
for name in ("live", "live-rn"):
    assert observed[name] == (101, "ok"), observed
for name in ("refused", "expired", "unavailable", "original", "descriptive"):
    assert observed[name] == (401, "ok"), observed
assert observed["cut"][0] > 401 and observed["cut"][1] == "ok", observed
java_cut = [int(q["range"][0].split("-")[0]) for q in requests["java/cut"] if q["path"] == "/audio"]
assert java_cut == [0, 8192, 0], java_cut
assert [r["client"] for r in requests["java/expired"] if r["path"].endswith("/player")] == ["ANDROID_VR"] * 3
assert [r["client"] for r in requests["java/refused"] if r["path"].endswith("/player")] == ["ANDROID_VR"] * 2 + ["IOS"]
print("Reference on outage and rejection", observed["cut"][0], "packets, starts", java_cut)
for file in ("java.log", "timing.log", "requests", "java.json", "rust.json"):
    content = Path(file).read_text()
    assert not any(
        token in content
        for token in (
            "visitor-fake",
            "access-fake",
            "refresh-fake",
            "per-track",
            "pot-fake",
            "device-fake",
            "user-fake",
        )
    ), file


def events(case, path):
    return [q for q in requests["rust/" + case] if q["path"] == path]


def players(case):
    return events(case, "/youtubei/v1/player")


assert len(players("concurrent")) == 8 and len(events("concurrent", "/player.js")) == 1
assert len(events("concurrent", "/embed/")) == 1
assert [r["client"] for r in players("badjs")] == ["ANDROID_VR"] * 4
assert len(events("badjs", "/player.js")) == 1
assert not events("foreign", "/player.js") and players("foreign")[0]["client"] == "ANDROID_VR"
assert not events("redirect", "/other.js") and players("redirect")[0]["client"] == "ANDROID_VR"
assert events("allowed", "/player.js")[0]["host"] == "script.test" and players("allowed")[0]["client"] == "MWEB"
assert len(players("reuse")) == 1 and len(events("reuse", "/audio")) == 2
assert [r["client"] for r in players("priority-error")] == [
    "ANDROID_VR",
    "IOS",
    "ANDROID_MUSIC",
    "ANDROID",
    "TVHTML5_SIMPLY",
    "MWEB",
    "WEB",
    "WEB_EMBEDDED_PLAYER",
]
assert [r["client"] for r in players("priority-next")] == ["ANDROID_VR", "IOS"]
assert len(players("visitor-copy")) == 1
assert len(players("empty-post")) == 5 and all(r == players("empty-post")[0] for r in players("empty-post"))
assert len(events("cross", "/audio")) == 3 and events("cross", "/aac")
for name in ("seek", "switch", "fallback", "cross"):
    assert [r["client"] for r in players(name)] == ["ANDROID_VR", "ANDROID_VR", "IOS"]
for case in ("switch-next", "fallback-next", "gate-next"):
    assert [r["client"] for r in players(case)] == ["IOS"], case
for case, sequence in {
    "gate-token": ["ANDROID_VR", "ANDROID_VR", "ANDROID_VR", "IOS"],
    "gate-once": ["ANDROID_VR", "ANDROID_VR"],
    "gate": ["ANDROID_VR", "ANDROID_VR", "IOS"],
    "gate-diagnostics": ["IOS", "ANDROID_VR"],
    "gate-all": ["IOS", "IOS", "ANDROID_VR", "ANDROID_VR", "ANDROID_VR", "ANDROID_VR", "IOS", "IOS"],
    "gate-busy": ["IOS", "IOS", "IOS", "ANDROID_VR"],
    "gate-reset": ["ANDROID_VR"],
}.items():
    assert [r["client"] for r in players(case)] == sequence, (case, [r["client"] for r in players(case)])
for i in range(6):
    assert [r["client"] for r in players("denied" + str(i))] == ["ANDROID_VR", "ANDROID_VR", "IOS"]
    assert [r["client"] for r in players("demoted" + str(i))] == ["IOS"]
print(
    "Rejection memory: VR renewed then rejected, IOS first from the next load on, initial order after all profiles reject"
)
parts = events("fallback", "/audio")
assert parts[1]["range"] == parts[2]["range"] == parts[3]["range"]
assert players("refused")[0]["body"]["context"]["client"]["clientVersion"] == "1.2.test"
assert len(players("refused")) == 2
assert len(players("middle")) == 2
assert len(players("unavailable")) == 1
assert len(players("expired")) == 3
cut = events("cut", "/audio")
assert cut[1]["range"] == cut[2]["range"] and cut[1]["range"][0].startswith("8192-")
assert [r["client"] for r in players("busy")] == ["ANDROID_VR"] * 4
for case in ("middle", "busy"):
    mid = events(case, "/audio")
    assert mid[1]["range"] == mid[2]["range"] and not mid[1]["range"][0].startswith("0-"), case
assert players("pot")[0]["pot_json"] and not events("pot", "/audio") and players("pot-copy")[0]["pot_json"]
assert [r["track"] for r in players("token")] == [False, True, False]
assert players("oauth")[0]["authorization"]
assert len(events("device", "/o/oauth2/token")) == 2
for case in ("original", "descriptive"):
    old = [r["path"] for r in requests["java/" + case] if r["host"] == "rr.googlevideo.com"]
    new = [r["path"] for r in requests["rust/" + case] if r["host"] == "rr.googlevideo.com"]
    path = "/original" if case == "original" else "/audio"
    assert old and new and set(new) == {path} and set(old) == ({"/audio"} if legacy else {path}), (case, old, new)
    print(f"da1f471 {case} : plugin {old[0]}, Rust {new[0]}")
for case, rn in [("live", "0"), ("live-rn", "27")]:
    plugin = [r for r in requests["java/" + case] if r["path"] == "/live"]
    direct = events(case, "/live")
    for steps in (plugin, direct):
        assert [(r["rn"], r["sq"]) for r in steps[1:4]] == [(["0"], None), (["1"], ["13"]), (["2"], ["14"])], case
        assert len(steps) >= 5 and all(r["sq"] == ["14"] for r in steps[3:]), case
    old, new = plugin[0], direct[0]
    assert new["rn"] == [rn] and not new["range"], (case, new)
    if legacy and case == "live":
        assert old["range"] == ["0-11862014"] and not old["rn"], old
    else:
        assert old["rn"] == [rn] and not old["range"], (case, old)
    print(
        f"4f8f4c7/3db6a04 {case}: plugin rn={old['rn']} range={old['range']}, Rust rn={rn} without range, then sq=13 and 14. Java delivers {observed[case][0]} packets."
    )
assert rust["micro"] == rust["micro-owner"] == rust["video"] and rust["untitled"][0] == "track"
assert rust["lockup"][:3] == ["playlist", "Nouvelle liste", 1] and len(rust["lockup"][3]) == 2
assert rust["header"][0] == "playlist"
lockup = describe(rust["lockup"])
assert lockup[4]["length"] == 8000 and lockup[5]["title"] == "Unknown track", lockup
print(
    f"b86c840 lockup: plugin {java['lockup'][0]}, Rust {lockup[1]} ({lockup[3]}, selection {lockup[2]}). pageHeaderRenderer: {rust['header'][1]}"
)
assert rust["missing"] == rust["empty-next"] == rust["literal-list"]
assert rust["empty"] == rust["empty-errors"] == ["empty"]
print("62046cd empty search then result, plugin", java["empty-next"][0], ", Rust", rust["empty-next"][0])
print("85c8491 missing title and microformat, plugin", java["micro"][0], ", Rust", rust["micro"][0])
live = events("live", "/live")
print(
    len(java),
    "loads,",
    compared,
    "requests compared. Resume at",
    mid[2]["range"][0],
    "and",
    len(live),
    "live stream requests.",
)
writes = defaultdict(list)
for row in Path("writes").read_text().splitlines():
    label, ns = row.split()
    writes[label].append(int(ns))
for mode in ("java", "java-cold", "cache", "fresh", "prod", "old"):
    samples = [list(map(int, l.split())) for l in Path(mode + ".time").read_text().splitlines()]
    assert len(samples) == 6 and all(390 <= n < 420 for t, n, wall in samples)
    prefix = {"java": "java/timing", "java-cold": "java/cold"}.get(mode, "rust/" + mode)
    for i in range(1, 6):
        paths = [r["path"] for r in requests[prefix + str(i)]]
        if mode in ("old", "prod"):
            assert [r["client"] for r in players(mode + str(i))] == (
                ["TVHTML5_SIMPLY", "ANDROID_VR"] if mode == "old" else ["ANDROID_VR"]
            )
        assert paths.count("/youtubei/v1/player") == (1 if mode in ("cache", "prod") else 2), (mode, paths)
        assert paths.count("/player.js") == (1 if mode == "java-cold" else 0), (mode, paths)
    audio = [
        (min(ns for ns in writes[prefix + str(i)] if ns >= wall) - wall) / 1e6
        for i, (_, _, wall) in enumerate(samples)
        if i
    ]
    print(
        mode, "sending of the first byte, ms, median %.3f, min %.3f, max %.3f" % (median(audio), min(audio), max(audio))
    )
    ms = [t / 1e6 for t, n, wall in samples[1:]]
    print(
        mode,
        "first Opus packet, ms, median %.3f, min %.3f, max %.3f" % (median(ms), min(ms), max(ms)),
        samples[0][1],
        "packets",
    )
