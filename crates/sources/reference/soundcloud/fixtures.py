"""Same bytes and same identifiers for the three players."""

from pathlib import Path
import json

mp3 = Path("all.mp3").read_bytes()
assert len(mp3) % 384 == 0
for i in range(3):
    Path(f"U{i}").write_bytes(mp3[42 * 384 * i : 42 * 384 * (i + 1)])

ogg = Path("all.ogg").read_bytes()
pages = []
while ogg:
    assert ogg.startswith(b"OggS")
    n = 27 + ogg[26]
    n += sum(ogg[27:n])
    pages.append(ogg[:n])
    ogg = ogg[n:]
assert len(pages) >= 5
Path("O0").write_bytes(b"".join(pages[:3]))
Path("O1").write_bytes(pages[3])
Path("O2").write_bytes(b"".join(pages[4:]))

mp4 = Path("all.mp4").read_bytes()
atoms = [bytearray()]
while mp4:
    n = int.from_bytes(mp4[:4], "big")
    assert n >= 8
    if mp4[4:8] == b"moof":
        atoms.append(bytearray())
    atoms[-1].extend(mp4[:n])
    mp4 = mp4[n:]
assert len(atoms) >= 4
Path("init").write_bytes(atoms[0])
Path("A0").write_bytes(atoms[1])
Path("A1").write_bytes(atoms[2])
Path("A2").write_bytes(b"".join(atoms[3:]))
Path("unknown").write_bytes(atoms[0].replace(b"mvex", b"free").replace(b"mdhd", b"free"))
Path("noaudio").write_bytes(atoms[0].replace(b"mp4a", b"alac"))

base = "https://soundcloud.com/a/"
cases = {
    "first": base + "first",
    "mobile": "https://soundcloud.app.goo.gl/xyz",
    "mobile-none": "https://soundcloud.app.goo.gl/none",
    "mobile-bad": "https://soundcloud.app.goo.gl/bad",
    "mobile-noscheme": "soundcloud.app.goo.gl/abc",
    "short": "https://on.soundcloud.com/xyz?client_id=bad&n=2",
    "short-none": "https://on.soundcloud.com/none",
    "short-last": "https://on.soundcloud.com/last",
    "short-search": "https://on.soundcloud.com/search",
    "liked-plain": "soundcloud.com/a/likes",
    "short-profile": "https://on.soundcloud.com/profile",
    "plain": "soundcloud.com/a/title",
    "www": "www.m.soundcloud.com/a/title/",
    "m": "https://m.soundcloud.com/a/music?x=a%20b&c=2",
    "http-m": "http://m.soundcloud.com/a/title",
    "profile": "https://soundcloud.com/a",
    "secret": base + "title/s-abc_def",
    "query": "scsearch:  café + ~&X  ",
    "page": "scsearch[005,500]:  test ",
    "bad-page": "scsearch[1,1000000000]:x",
    "set-private": base + "sets/demo/s-abc",
    "set": base + "sets/good",
    "set-big": base + "sets/many/s-x",
    "set-track": base + "sets/song",
    "set-missing": base + "sets/missing",
    "set-fail": base + "sets/fail",
    "set-batch": base + "sets/batch",
}
for case in (
    "sets",
    "avatar",
    "no-art",
    "no-user",
    "no-duration",
    "long",
    "incomplete",
    "emoji",
    "all",
    "params",
    "aac",
    "drm",
    "mixed",
    "nothing",
    "preview",
    "missing",
    "user",
    "fail",
    "unauthorized",
    "repeat",
    "limit",
    "forbidden",
    "M",
    "O",
    "A",
    "U",
):
    cases[case] = base + case
for case in ("likes", "likedempty", "likedmissing", "likednone", "likedbad", "likedapi", "likeddrm"):
    cases[case] = "https://soundcloud.com/" + case + "/likes"
for case in ("empty", "drmonly", "smoke", "baditem", "blocked", "rejected", "html", "previews"):
    cases["search-" + case] = "scsearch:" + case
Path("cases.json").write_text(json.dumps(list(cases.items())))
with open("play.tsv", "w") as out:
    for fmt in "MOAU":
        for ms in (0, 1500, 8000):
            print(f"{fmt}-{ms}", fmt, ms, fmt, sep="\t", file=out)
    for name, fmt in (
        ("badlist", "U"),
        ("badstream", "M"),
        ("badmp3", "M"),
        ("badpart", "U"),
        ("noaudio", "A"),
        ("unknown", "A"),
        ("emptyogg", "O"),
        ("old", "old"),
        ("signed", "A"),
        ("cut", "M"),
        ("unknown-duration", "U"),
    ):
        print(name, fmt, 1500 if name == "unknown-duration" else 0, name, sep="\t", file=out)
