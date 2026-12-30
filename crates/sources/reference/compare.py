"""No difference is dismissed wholesale. Check both sides of each correction."""

from collections import defaultdict
from pathlib import Path
import cmath
import json
import struct


def amplitudes(pcm):
    # Measure the 340 Hz sine over 200 ms, excluding startup and codec padding.
    frames = list(struct.iter_unpack("<hh", pcm[4800 * 4 : 14400 * 4]))
    assert len(frames) == 9600
    return [
        2 * abs(sum(x * cmath.exp(2j * cmath.pi * i * 340 / 48000) for i, x in enumerate(channel))) / len(frames)
        for channel in zip(*frames)
    ]


def playback(filename):
    return dict(line.split("\t", 1) for line in Path(filename).read_text().splitlines())


java = json.loads(Path("java.json").read_text())
rust = json.loads(Path("rust.json").read_text())
played = playback("played.tsv")
actual = playback("rust.tsv")
requests = defaultdict(list)
for row in Path("requests.jsonl").read_text().splitlines():
    key, *request = json.loads(row)
    requests[key].append(request)
assert set(java) == set(rust) == set(json.loads(Path("cases.json").read_text()))
assert json.loads(Path("initial.json").read_text()) == 500
assert dict(requests["tls"][0][2])["host"] == "localhost:18089"
connect, tunneled = requests["tunnel"]
assert connect[0] == "CONNECT" and connect[1] in ("[::1]:18089", "127.0.0.1:18089")
assert dict(connect[2]) == {"host": connect[1], "proxy-authorization": "***"}
assert tunneled == requests["tls"][0]
standard = requests["java/wav"][0][2]
assert dict(standard) == {
    "host": "127.0.0.1:18088",
    "connection": "Keep-Alive",
    "user-agent": "Apache-HttpClient/4.5.14 (Java/17.0.21.1)",
    "accept-encoding": "gzip,deflate",
}
base = "http://127.0.0.1:18088"
failures = []
wav = Path("tone.wav").read_bytes()[44:]
assert len(wav) == 76800
wav_count = 0
for k in java:
    expected, sound = java[k], played.get(k)
    sequence = requests["java/" + k]
    if k == "m3u-radio":
        assert sound == "m3u|hls-outer\tempty" and expected[1]["identifier"] == base + "/m3u-radio"
        expected = ["track", dict(java["wav"][1], title="Titre")]
        sound = "wav\taudio"
        sequence = [["GET", p, standard] for p in ("/m3u-radio", "/wav", "/wav")]
    elif k == "pls11":
        assert expected[1]["identifier"] == base + "/song11"
        expected = ["track", dict(java["wav"][1], identifier=base + "/song1", uri=base + "/song1")]
        sequence = [["GET", p, standard] for p in ("/pls11", "/song1", "/song1")]
    elif k == "play-redirect":
        assert (
            sound
            == "wav\tFAULT\tSomething broke when playing the track.\tjava.lang.RuntimeException: Not success status code: 302"
        )
        sound = "wav\taudio"
        sequence = sequence + [["GET", "/wav", standard]]
    elif k == "hls/redirect":
        assert sound.endswith("Invalid status code from segment data URL: 301")
        sound = "m3u|hls-outer\taudio"
        sequence = sequence + [["GET", p, standard] for p in ("/hls/one.ts", "/hls/redirect")]
    elif k == "hls/unsupported":
        assert sound == "m3u|hls-outer\tempty"
        sound = "m3u|hls-outer\tCOMMON\tUnsupported HLS segment. Expected MPEG-TS with AAC (ADTS).\t-"
    elif k == "drip":
        # If the very first read is short, Java reopens without checking Range (CNT-005/NET-045).
        if expected[0] == "error":
            assert expected[1]["causes"][-1].endswith("Unknown file format.")
            assert any("range" in dict(h) for _, _, h in sequence)
        expected = ["track", dict(java["wav"][1], identifier=base + "/drip", uri=base + "/drip")]
        sound = "wav\taudio"
        sequence = [["GET", "/drip", standard]] * 2
    if sound == "wav\taudio" and actual.get(k) == sound:
        pcm = Path("rust-" + k.replace("/", "_") + ".pcm").read_bytes()
        assert pcm == wav, (k, "PCM Rust", len(pcm))
        wav_count += 1
        if played.get(k) == "wav\taudio":
            original = Path("java-" + k.replace("/", "_") + ".pcm").read_bytes()
            # Java glues the start of the file back on when Range is ignored.
            assert (original == wav) == (k != "ignore"), (k, "PCM Java", len(original))
    if sound in ("m3u|hls-outer\taudio", "m3u|hls-inner\taudio", "mp3\taudio") and actual.get(k) == sound:
        # The Java output buffer works in 20 ms frames, Rust in codec blocks.
        case = k.replace("/", "_")
        other = "hls_media" if k == "hls/redirect" else case
        expected_pcm = Path(f"java-{other}.pcm").read_bytes()
        pcm = Path(f"rust-{case}.pcm").read_bytes()
        for reference, measured in zip(amplitudes(expected_pcm), amplitudes(pcm)):
            assert reference > 2000 and abs(measured / reference - 1) <= 0.05, (k, "340 Hz", reference, measured)
        assert abs(len(pcm) - len(expected_pcm)) <= 4800 * 4, (k, "duration", len(pcm), len(expected_pcm))
    for part, wanted, got in [
        ("load", expected, rust[k]),
        ("playback", sound, actual.get(k)),
        ("requests", sequence, requests["rust/" + k]),
    ]:
        if got != wanted:
            failures.append((k, part, wanted, got))
for k, part, wanted, got in failures:
    print(k, part, "\n  expected", wanted, "\n  got     ", got)
if failures:
    raise SystemExit(f"{len(failures)} unexpected differences")
print(f"{wav_count} WAV tracks checked byte for byte")
print(
    f"{len(java)} loads, {len(played)} Java plays, {len(actual)} Rust plays, "
    f"{sum(len(requests['rust/' + k]) for k in rust)} Rust requests checked, no unplanned difference"
)
