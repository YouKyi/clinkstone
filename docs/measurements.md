# Measurements

The published results are in [measurements/final.md](measurements/final.md), with their raw records and their limits. The figures quoted elsewhere in the documentation come from trials made during construction, on simulated benches. They give an order of magnitude for the version tried that day.

## Redoing the comparison

It takes Linux x86-64, Docker with cgroup v2, four logical processors numbered 0 to 3, Python 3 and OpenSSL. Run the command on the machine that hosts Docker: it reads the counters in `/proc` and `/sys/fs/cgroup`.

```sh
tools/measure > measurements.jsonl
python3 crates/bench/report.py < measurements.jsonl
```

The planned duration is shown at the start, excluding builds and retries. For a single case: `tools/measure --side rust --side reference --phase full --case volume:25`. `--side` and `--case` can be repeated. A failure is recorded and gives a non-zero exit code at the end.

With images already built:

```sh
docker build -t lvrs-measure-rust:local .
docker build -t lvrs-measure-tools:local -f crates/bench/measure.Dockerfile .
ref=ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d
docker pull "$ref"
docker tag "$ref" lvrs-measure-reference:local
tools/measure --prepared --phase full > full.jsonl
```

## Protocol

- **One server at a time**, on processor 0: one core, 768 MiB without swap, unprivileged, read-only root. Java has `-Xmx384m`. The fake Discord and the client occupy processors 1 and 2, the fake site processor 3. Internal Docker network, no published port.
- **Common warm-up**: twelve tracks and four requests per second, until the processor stabilizes, 30 s at least. Each audio case adds 5 s, then measures 15 s.
- **Signal**: 440 Hz stereo, 48 kHz, one minute. `opus` relays the packets, `volume` applies 50, `mp3` and `aac` decode then re-encode, `filters` combines equalizer, rotation and low-pass. `mixed:25` adds twenty loads per second to 25 Opus voices.
- **Processor**: `usage_usec` from `cpu.stat` divided by real time, as a percentage of one core.
- **Memory**: median of the `memory.current` readings taken every 100 ms, file cache and sockets included. A brief spike can be missed.
- **Deficit**: missing 20 ms frames, out of 50 per second per voice, with one frame of tolerance at the edge. A silent voice counts.
- **Delays**: first sound from the sending of the `PATCH`, track already loaded and voice connected. Seek measured up to the sound of the new position, after decryption and decoding.
- **API**: calls one after the other over HTTP/1.1. The throughput describes this client, not the server's maximum.
- **Noise**: a witness thread sleeps 20 ms. Beyond 40 ms of lateness, the trial is redone, six times at most. All trials stay in the records.

No real Discord or real site is contacted. Internet costs, the variety of tracks and the bot's work remain outside the measurement.
