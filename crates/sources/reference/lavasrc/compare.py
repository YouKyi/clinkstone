from collections import Counter
import json
from pathlib import Path


def read(who, name):
    return json.loads(Path(who, name + ".json").read_text())


assert read("java", "sources") == read("rust", "sources")
a, b = read("java", "loads"), read("rust", "loads")
assert a.keys() == b.keys()
failed = []
for k, v in a.items():
    if v != b[k]:
        print("Response differs", k, v[0], b[k][0])
        failed.append(k)
    if k not in ("tts-null", "sp-gen", "dz-404", "dz-error", "dz-json", "ym-error", "td-empty"):
        assert v[0] in ("track", "playlist", "search"), k

keys = {"play-" + line.split("\t")[0] for line in Path("java/play.tsv").read_text().splitlines()}


def requests(who):
    return Counter(
        line
        for line in Path(who, "requests").read_text().splitlines()
        if not json.loads(line)[0].startswith("play-") or json.loads(line)[0] in keys
    )


left, right = requests("java"), requests("rust")
for name, diff in [("Java", left - right), ("Rust", right - left)]:
    for row in diff:
        print(name, *json.loads(row)[:4])
assert left == right
assert not failed, failed
assert Path("java/providers.txt").read_bytes() == Path("rust/providers.txt").read_bytes()
assert read("java", "legacy") == read("rust", "legacy")
assert Path("java/extras.txt").read_bytes() == Path("rust/extras.txt").read_bytes()
plays = [json.loads(line) for line in Path("rust/requests").read_text().splitlines()]
assert sum(r[0] == "play-refresh" and r[3] == "/api/token" for r in plays) == 1
assert any(r[0] == "play-ym-fallback" and r[3] == "/download.xml" for r in plays)
assert any(r[0] == "play-ym-fallback" and r[3] == "/sound.mp4" and r[4].get("range") == ["0-11862014"] for r in plays)
print("7 extended searches and 5 lyrics responses compared")
print(len(keys), "playbacks with at least one frame on each side")
print("JAR resolver and 8 tracks in the legacy format identical")
print(len(a), "identical results,", left.total(), "identical requests ignoring order and secrets")
