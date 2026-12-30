"""Comparisons at the stream rate. A single integer offset common to all channels."""

from pathlib import Path
import numpy as np


def read(path, channels):
    data = np.fromfile(path, dtype=">f4").astype(np.float64).reshape(-1, channels)
    assert np.isfinite(data).all(), path
    return data


def distance(ref, test, rate):
    # Linear correlation of the first channel. The test frequencies do not repeat.
    margin = rate // 10
    size = 1 << (len(ref) + len(test) - 1).bit_length()
    corr = np.fft.irfft(np.fft.rfft(test[:, 0], size) * np.fft.rfft(ref[::-1, 0], size), size)
    zero = len(ref) - 1
    begin = max(0, zero - margin)
    lag = int(np.argmax(corr[begin : zero + margin + 1])) + begin - zero
    a, b = ref[max(0, -lag) :], test[max(0, lag) :]
    n = min(len(a), len(b))
    assert n > 0
    signal = np.sum(a[:n] ** 2, axis=0)
    error = np.sum((a[:n] - b[:n]) ** 2, axis=0)
    return lag, float(np.sqrt(np.max(error / np.maximum(signal, 1.0e-12))))


def packets(data):
    result = []
    pos = 0
    while pos < len(data):
        n = int.from_bytes(data[pos : pos + 4], "big")
        pos += 4
        assert 0 < n <= len(data) - pos
        result.append(data[pos : pos + n])
        pos += n
    return result


def pcm(name, a, b, rate, seek):
    if not len(a) or not len(b):
        assert len(a) == len(b), (len(a), len(b))
        return
    if name.endswith((".wav", ".flac")) or name == "flac.ogg":
        assert np.array_equal(a, b), (len(a), len(b))
        return
    if name == "chain-vorbis.ogg":
        n = len(read("java/vorbis.ogg.0.raw", 2))
        assert len(b) == 2 * n and len(a) == 2 * n + 576
        pcm("vorbis.ogg", a[:n], b[:n], rate, 0)
        pcm("vorbis.ogg", a[n + 576 :], b[n:], rate, 0)
        return
    if name == "six.ogg":
        a[:, [1, 2]] = a[:, [2, 1]]
    lag, relative = distance(a, b, rate)
    assert abs(lag) <= rate // 10, lag
    x, y = a[max(0, -lag) :], b[max(0, lag) :]
    n = min(len(x), len(y))
    assert abs(len(x) - len(y)) <= rate // 10, (len(x), len(y))
    x, y = x[:n], y[:n]
    print(f"{name} {seek} ms  offset {lag}  max relative RMS {100 * relative:.6f} %")
    if name.endswith((".ogg", ".webm")):
        assert lag == 0 and len(a) == len(b) and relative <= 1.0e-5
        return
    if name.endswith(".mp3"):
        assert relative <= (0.05 if seek else 0.001), relative
        if seek:
            assert distance(x[1152:], y[1152:], rate)[1] <= 0.001
        return
    # One access unit at the joint after seek. After a frame loss,
    # also check the duration of the defect before returning to the normal tolerance.
    diff = x - y
    if name in ("broken.ts", "bad-middle.aac"):
        blocks = np.max(np.abs(diff), axis=1)
        damaged = np.flatnonzero(blocks > 0.01)
        assert relative <= 0.2
        if len(damaged):
            assert damaged[-1] - damaged[0] < rate // 10
            keep = np.ones(n, dtype=bool)
            keep[max(0, damaged[0] - 512) : damaged[-1] + 513] = False
            diff, x = diff[keep], x[keep]
    elif seek and name == "indexed.mp4":
        assert relative <= 0.02
        diff, x = diff[1024:], x[1024:]
    rms = np.sqrt(np.mean(diff * diff, axis=0))
    assert np.all(rms <= 1 / 32768 + 0.001 * np.sqrt(np.mean(x * x, axis=0))), rms


def compare(line):
    name, rate, channels, seek, mode = line.split()
    rate, channels, seek = int(rate), int(channels), int(seek)
    stem = f"{name}.{seek}"
    j, r = [Path(p, stem + ".raw") for p in ("java", "rust")]
    expected, actual = [p.with_suffix(".txt").read_text().removesuffix("\n").split("\n", 1) for p in (j, r)]
    a, b = expected[0].split("\t"), actual[0].split("\t")
    if name == "unfinished.mp3":
        # CNT-084/088. Without counters, the bitrate gives the duration and the position.
        assert a[4] == "0"
        a[4] = str(Path("input", name).stat().st_size // 960 * 24)
        assert a == b, (a, b)
        bare = Path("rust", f"untrimmed.mp3.{seek - 24 if seek else 0}.raw")
        assert bare.stat().st_size and r.read_bytes() == bare.read_bytes()
        if seek:
            assert expected[1].endswith("java.lang.ArithmeticException: / by zero")
            assert not j.stat().st_size and actual[1] == "1992\t-"
            return
    if name == "radio.m3u":
        assert a[:2] == ["track", "m3u|hls-outer"] and not j.stat().st_size and expected[1] == "-1\t-"
        assert b == ["ref", "http://127.0.0.1:18431/cbr.mp3", "Radio", "-"]
        return
    if name == "local.m3u":
        assert a == ["ref", "http://example.invalid/a", "Unknown title", "m3u|hls-inner"]
        assert b == ["ref", a[1], "Radio", "-"]
        return
    if name == "scale.webm":
        assert a[4] == "4008"
        a[4] = "2004"
    order = {"eleven.pls": 11, "list25.pls": 22, "list49.pls": 44}
    if name in order:
        assert a[1] == f"https://example.invalid/{order[name]}"
        a[1] = "https://example.invalid/1"
    if name in ("speech.mp3", "mono.mp3", "rf64.wav") and a[:2] == ["track", "mp3"]:
        a[4] = str(int(a[4]) // 2)
    if name == "odd.wav":
        assert a[:2] == ["COMMON", "Unknown file format."] or a[:2] == ["track", "mp3"]
        a = Path("java/test.wav.0.txt").read_text().split("\n")[0].replace("test.wav", "odd.wav").split("\t")
        assert b == a and actual[1] == "-1\t-"
        assert r.read_bytes() == Path("java/test.wav.0.raw").read_bytes()
        return
    if name == "origin.ogg":
        assert "sample rate 44100" in expected[1] and j.stat().st_size == 0
        a[4] = Path("java/opus.ogg.0.txt").read_text().split("\t")[4]
        assert a == b and actual[1] == "-1\t-"
        assert r.read_bytes() == Path("java/opus.ogg.0.raw").read_bytes()
        return
    assert a == b, (a, b)
    if len(expected) == 1:
        assert len(actual) == 1 and not r.stat().st_size
        return
    given, err = expected[1].split("\t", 1)
    received, status = actual[1].split("\t", 1)
    if name == "dtx.ogg":
        assert err == "FAULT\tSomething went wrong when decoding the track.\tjava.nio.BufferUnderflowException"
        assert not j.stat().st_size and status == "-"
        original = packets(Path("java/opus.ogg.0.raw").read_bytes())
        original[0] = original[0][:1]
        assert original == packets(r.read_bytes())
        return
    if name == "bare.mp3" and seek == 1:
        assert err.startswith(
            "FAULT\tSomething went wrong when seeking to a position.\tjava.lang.IllegalArgumentException"
        )
        assert not j.stat().st_size and received == "0" and status == "-"
        pcm(name, read("java/bare.mp3.0.raw", channels), read(r, channels), rate, seek)
        return
    if seek and name.endswith(".ogg"):
        if mode == "late":
            assert (
                given == "1013"
                and err
                == "FAULT\tSomething went wrong when decoding the track.\tjava.lang.IllegalStateException: Passing input failed with error -135."
            )
        else:
            assert err.startswith(
                "FAULT\tSomething went wrong when seeking to a position.\tjava.lang.NullPointerException:"
            )
        assert j.stat().st_size == 0 and status == "-" and 0 <= int(received) <= seek
        j = Path("java", name + ".0.raw")
        if mode == "opus":
            assert int(received) % 20 == 0
            assert packets(j.read_bytes())[int(received) // 20 :] == packets(r.read_bytes())
        else:
            pcm(name, read(j, channels)[int(received) * rate // 1000 :], read(r, channels), rate, seek)
        return
    assert status == err, (err, status)
    if seek:
        assert received == given, (given, received)
    if mode == "opus":
        assert j.read_bytes() == r.read_bytes(), "packets differ"
        return
    ref = read(j, channels)
    test = read(r, channels)
    if name in ("one.mp4", "three.mp4"):
        # Same AAC in a classic MP4. The file without sidx loses its first fragment in Java.
        full = read("java/audio.m4a.0.raw", channels)
        assert len(ref) == 0 if name == "one.mp4" else 0 < len(ref) < len(full)
        ref = full
    if name == "vbr.mp3" and seek == 1200:
        # CNT-088. The Java seek distorts the start (reservoir). Check the resume
        # against Java's continuous sound, then the rest against its real seek.
        lag, _ = distance(ref, test, rate)
        x, y = ref[max(0, -lag) :], test[max(0, lag) :]
        assert distance(x[12 * 1152 :], y[12 * 1152 :], rate)[1] <= 0.001
        ref = read("java/vbr.mp3.0.raw", channels)[int(given) * rate // 1000 :]
    pcm(name, ref, test, rate, seek)


if __name__ == "__main__":
    lines = Path("cases").read_text().splitlines()
    failures = 0
    for line in lines:
        try:
            compare(line)
        except (AssertionError, ValueError) as e:
            failures += 1
            print(f"FAIL {line} {e!r}")
    print(f"{len(lines) - failures}/{len(lines)} comparisons passed")
    if failures or not lines:
        raise SystemExit(1)
