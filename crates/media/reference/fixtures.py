"""Measurement signals only, without external media."""

from pathlib import Path
import subprocess
import wave
import numpy as np

root = Path("input")
root.mkdir(exist_ok=True)
cases = []


def case(name, rate=48000, channels=2, mode="pcm", jumps=()):
    for ms in (0, *jumps):
        cases.append(f"{name} {rate} {channels} {ms} {mode}\n")


def write(name, data, *args, **kwargs):
    (root / name).write_bytes(data)
    case(name, *args, **kwargs)


def run(*cmd):
    subprocess.run(cmd, check=True, timeout=30, cwd=root)


def encode(name, options, rate=48000, channels=2, mode="pcm", jumps=(), source="test.wav"):
    run(
        "ffmpeg",
        "-y",
        "-nostdin",
        "-loglevel",
        "error",
        "-i",
        source,
        "-ar",
        str(rate),
        "-ac",
        str(channels),
        "-metadata",
        "title=Essai été",
        "-metadata",
        "artist=Signal",
        "-metadata",
        "ISRC=ZZZZZ2600001",
        *options.split(),
        name,
    )
    case(name, rate, channels, mode, jumps)


# Sweep with a variable envelope: the correlation has a unique maximum even after a seek.
t = np.arange(48000 * 4) / 48000
for name, channels in [("test.wav", 2), ("six.wav", 6)]:
    data = np.stack(
        [
            (0.19 + 0.13 * np.cos((7 + i) * t)) * np.sin(2 * np.pi * ((271 + 107 * i) * t + (431 + 30 * i) * t * t))
            for i in range(channels)
        ],
        axis=1,
    )
    with wave.open(str(root / name), "wb") as w:
        w.setparams((channels, 2, 48000, 0, "NONE", ""))
        w.writeframes((data * 32767).astype("<i2").tobytes())

case("test.wav", jumps=(1234, 5000))
encode("opus.ogg", "-c:a libopus -b:a 96k", mode="opus", jumps=(1500,))
encode("one.mp4", "-c:a aac -movflags empty_moov+frag_keyframe")
encode("three.mp4", "-c:a aac -movflags empty_moov -frag_duration 1500000")
encode("cbr.mp3", "-c:a libmp3lame -b:a 128k", jumps=(1234,))
write("radio.m3u", b"#EXTM3U\n#EXTINF:-1,Radio\nhttp://127.0.0.1:18431/cbr.mp3\n", mode="radio")
encode("aac.aac", "-c:a aac -b:a 128k")
for profile, bitrate in [(5, 64000), (29, 32000)]:
    for fmt, ext in [(2, "aac"), (0, "m4a")]:
        name = f"he{profile}.{ext}"
        run("fdkaac", "-S", "-p", str(profile), "-b", str(bitrate), "-f", str(fmt), "-o", name, "test.wav")
        case(name)
encode("vorbis.ogg", "-c:a libvorbis -q:a 6", 44100, jumps=(1500,))
encode("low.ogg", "-c:a libvorbis -q:a 0", channels=1)
encode("flac.ogg", "-c:a flac -f ogg", jumps=(1500,))
encode("audio.webm", "-c:a libopus", mode="opus", jumps=(1234,))
encode("vorbis.webm", "-c:a libvorbis -q:a 6", 44100, jumps=(1234,))
encode("aac.mka", "-c:a aac")
encode("audio.m4a", "-c:a aac -b:a 128k", jumps=(1234,))
encode("indexed.mp4", "-c:a aac -movflags empty_moov+global_sidx -frag_duration 1000000", jumps=(1234,))
encode("audio.ts", "-c:a aac -f mpegts")
encode("six.aac", "-c:a aac -b:a 384k", channels=6, source="six.wav")
encode("six.ogg", "-c:a libvorbis -q:a 5", channels=6, source="six.wav")
encode("mono.aac", "-c:a aac -b:a 48k", 32000, 1)
encode("mono.webm", "-c:a libopus -b:a 32k", channels=1, mode="opus")
encode("mono.ogg", "-c:a libopus -b:a 32k", channels=1, mode="opus")
encode("fast.m4a", "-c:a aac -movflags faststart")
encode("multi.mka", "-map 0:a -map 0:a -c:a:0 aac -c:a:1 libopus", mode="opus")
encode("speex.ogg", "-c:a libspeex", 16000, 1)
encode("bare.mp3", "-c:a libmp3lame -b:a 192k -write_xing 0 -id3v2_version 0", jumps=(1, 600))
# Xing not finalized. At 320 kbit/s and 48 kHz, the header frame lasts 24 ms and takes 960 bytes.
encode("unfinished.mp3", "-c:a libmp3lame -b:a 320k -id3v2_version 0", jumps=(2000,))
mp3 = bytearray((root / "unfinished.mp3").read_bytes())
assert mp3[36:44] == b"Info\0\0\0\x0f" and mp3[156:160] == b"Lavc"
write("untrimmed.mp3", mp3[960:], jumps=(1976,))
mp3[36:40] = b"Xing"
mp3[44:52] = bytes(8)
mp3[177:180] = bytes(3)
(root / "unfinished.mp3").write_bytes(mp3)
encode("id3.mp3", "-c:a libmp3lame -id3v2_version 3 -metadata TSRC=ZZZZZ2600001")
encode("vbr.mp3", "-c:a libmp3lame -q:a 2", 44100, jumps=(1200, 5000))
encode("mono.mp3", "-c:a libmp3lame -b:a 64k", 24000, 1)
encode("speech.mp3", "-c:a libmp3lame -b:a 24k", 8000, 1)
run("lame", "--silent", "test.wav", "lame.mp3")
case("lame.mp3")
encode("pcm24.wav", "-c:a pcm_s24le", channels=6, source="six.wav")
encode("pcm32.wav", "-c:a pcm_s32le", 96000, 1)
encode("audio.flac", "-c:a flac", 44100, jumps=(1234,))
encode("six.flac", "-c:a flac -sample_fmt s32", 96000, 6, source="six.wav")
run("flac", "-f", "-s", "--seekpoint=48000", "-o", "table.flac", "test.wav")
case("table.flac", jumps=(1234,))
run("ffmpeg", "-y", "-loglevel", "error", "-i", "test.wav", "-f", "u8", "eight.raw")
run(
    "flac",
    "-f",
    "-s",
    "--force-raw-format",
    "--endian=little",
    "--sign=unsigned",
    "--channels=2",
    "--bps=8",
    "--sample-rate=48000",
    "-o",
    "eight.flac",
    "eight.raw",
)
case("eight.flac")
for name, opts in [
    ("float.wav", "-c:a pcm_f32le"),
    ("pcm8.wav", "-c:a pcm_u8"),
    ("alac.m4a", "-c:a alac"),
    ("ac3.mka", "-c:a ac3"),
    ("flac.mka", "-c:a flac"),
    ("mp3.mka", "-c:a libmp3lame"),
    ("mp2.ts", "-c:a mp2 -f mpegts"),
]:
    encode(name, opts, mode="probe")
for name, rate in [
    ("test.wav", 48000),
    ("audio.flac", 44100),
    ("cbr.mp3", 48000),
    ("vorbis.ogg", 44100),
    ("aac.aac", 48000),
    ("audio.webm", 48000),
]:
    data = (root / name).read_bytes()
    write("cut-" + name, data[: len(data) * 2 // 3], rate, mode="opus" if name.endswith("webm") else "pcm")
for name in ["opus.ogg", "vorbis.ogg"]:
    write(
        "chain-" + name,
        (root / name).read_bytes() * 2,
        48000 if name == "opus.ogg" else 44100,
        mode="opus" if name == "opus.ogg" else "pcm",
    )


def source(name):
    return (root / name).read_bytes()


opus = source("opus.ogg")
write("missing.ogg", opus[: opus.rindex(b"OggS")], mode="opus")
write(
    "origin.ogg",
    opus.replace(b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0", b"OpusHead\x01\x02\x38\x01\x44\xac\0\0", 1),
    mode="opus",
)
write("garbage.ogg", opus[: opus.rindex(b"OggS")] + b"----" + opus[opus.rindex(b"OggS") :], mode="opus")
raw = source("test.wav")
write("odd.wav", raw[:12] + b"JUNK\x01\0\0\0x\0" + raw[12:])
write("empty.wav", raw[:40] + bytes(4))
write("pipe.wav", raw[:40] + bytes([255]) * 4 + raw[44:])
write("rf64.wav", b"RF64" + raw[4:], mode="probe")
flac = source("audio.flac")
write("crc.flac", flac[:-1] + bytes([flac[-1] ^ 255]), 44100)
write("live.flac", flac[:21] + bytes([flac[21] & 240]) + bytes(4) + flac[26:], 44100)
write("cut-fast.m4a", source("fast.m4a")[:40000])
write("nostsz.m4a", source("fast.m4a").replace(b"stsz", b"xxxx", 1), mode="probe")
write("noftyp.m4a", source("fast.m4a").replace(b"ftyp", b"wide", 1), mode="probe")
adts = source("aac.aac")
write("id3.aac", b"ID3\x04" + bytes(6) + adts)
write("tag.aac", b"ID3\x04" + bytes(4) + b"\x0a\0" + bytes(1280) + adts, mode="probe")
write("bad-first.aac", adts[:7] + bytes([255]) * 30 + adts[37:])
write("bad-middle.aac", adts[:32000] + bytes([255]) * 48 + adts[32048:])
ts = source("audio.ts")
write("late.ts", (b"\x47\x1f\xff\x10" + bytes(184)) * 5 + ts, mode="probe")
write("shift.ts", ts[: 188 * 155] + b"\0" + ts[188 * 155 :])
write("broken.ts", ts[: 188 * 155] + b"\0" + ts[188 * 155 + 1 :])
write("double.mp3", b"ID3\x04" + bytes(6) + source("cbr.mp3"))
write("triple.mp3", b"ID3\x04" + bytes(6) + source("double.mp3"), mode="probe")
write("noise.bin", bytes(500) + b"\xff\xfb\x90\0" + bytes(600), mode="probe")
write("id3-only.mp3", b"ID3" + bytes(300), mode="probe")
write("single.mp3", bytes(1001) + source("bare.mp3"), mode="probe")
for count in (10, 25, 49):
    entries = "".join(f"File{i}=https://example.invalid/{i}\n" for i in range(1, count + 1))
    write(f"list{count}.pls", ("[playlist]\n" + entries).encode(), mode="probe")
for name, data in {
    "list.pls": "[Playlist]\r\nTitle1=Une radio\r\nFile1=https://example.invalid/a\r\nFile2=icy://example.invalid/b",
    "eleven.pls": "[playlist]\n" + "".join(f"File{i}=https://example.invalid/{i}\n" for i in range(1, 12)),
    "none.pls": "[playlist]\nFile1=relative",
    "simple.m3u": "#EXTM3U\n#EXTINF -1,Titre\nicy://example.invalid/a",
    "master.m3u": "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=123\nlive.m3u8",
    "empty.m3u": "#EXTM3U",
    "plain.txt": "http://example.invalid/a\nhttps://example.invalid/b",
    "cr.txt": "http://example.invalid/a\rhttp://example.invalid/b",
    "bom.m3u": "\ufeff#EXTM3U\nhttps://example.invalid",
    "empty.bin": "",
    "bad.wav": "RIFF0000WAVE",
    "bad.ogg": "OggS",
}.items():
    write(name, data.encode(), mode="probe")


# COD-002. Replace the first 20 ms packet with its TOC byte alone.
def next_page(data, start):
    laces = start + 27
    end = laces + data[start + 26]
    return end + sum(data[laces:end])


start = next_page(opus, next_page(opus, 0))
count = opus[start + 26]
laces = opus[start + 27 : start + 27 + count]
end = next(i + 1 for i, size in enumerate(laces) if size < 255)
body = opus[start + 27 + count :]
dtx = opus[: start + 26] + bytes([count - end + 1, 1]) + laces[end:] + body[:1] + body[sum(laces[:end]) :]
write("dtx.ogg", dtx, mode="opus")
write("bad-setup.ogg", source("vorbis.ogg").replace(b"\x05vorbis", b"\x05vorbiX", 1), 44100)
write("late.ogg", source("vorbis.ogg"), 44100, mode="late", jumps=(1500,))
write("rate.flac", flac.replace(b"\xff\xf8\x59", b"\xff\xf8\x5a", 1), 44100)
webm = source("audio.webm")
write("scale.webm", webm.replace(b"\x2a\xd7\xb1\x83\x0f\x42\x40", b"\x2a\xd7\xb1\x83\x07\xa1\x20", 1), mode="opus")
write("noduration.webm", webm.replace(b"\x44\x89\x88", b"\x44\x8a\x88", 1), mode="opus")
indexed = source("indexed.mp4")
write("no-track.mp4", indexed.replace(b"tfhd\0\0\0\x39\0\0\0\x01", b"tfhd\0\0\0\x39\0\0\0\x02", 1))
write(
    "no-size.mp4",
    indexed.replace(b"tfhd\0\0\0\x39", b"tfhd\0\0\0\x29", 1).replace(b"trun\0\0\x02\x01", b"trun\0\0\0\x01", 1),
)
encode("dash.mp4", "-c:a aac -movflags dash -frag_duration 1000000")
for name, width in [("pad16.wav", 2), ("pad24.wav", 3), ("pad32.wav", 4)]:
    frame = bytes(range(3 * width))
    data = frame * 128
    write(
        name,
        raw[:32]
        + (len(frame)).to_bytes(2, "little")
        + bytes([8 * width, 0])
        + b"data"
        + len(data).to_bytes(4, "little")
        + data,
    )
write("silent.aac", adts[:6], mode="probe")
write("changed.wav", b"not a wave anymore", mode="replace=test.wav")
write("changed.mp3", bytes(3000), mode="replace=cbr.mp3")
write("changed.webm", source("ac3.mka"), mode="replace=audio.webm")
write("changed.m4a", source("alac.m4a"), mode="replace=audio.m4a")
write("wide.m4a", source("noftyp.m4a"), mode="replace=audio.m4a")
write("absent.m4a", b"", mode="replace=audio.m4a")
for name, text in [
    ("upper.pls", "[PLAYLIST]\nFile1=https://example.invalid/a"),
    ("dup.pls", "[playlist]\nFile1=icy://old\nTitle1=old\nTitle1=y\nFile1=https://example.invalid/a"),
    ("local.m3u", "#EXTM3U\n#EXTINF:-1,Radio\nhttp://example.invalid/a"),
    ("vod.m3u", "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:4.0,\nseg.ts\n#EXT-X-ENDLIST"),
]:
    write(name, text.encode(), mode="probe")
Path("cases").write_text("".join(cases))
