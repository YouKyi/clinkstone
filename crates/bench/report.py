"""Markdown tables of the report, from the JSONL output of tools/measure."""

import collections
import json
from statistics import median
import sys

samples = collections.defaultdict(list)
probes = collections.defaultdict(list)
heats = collections.defaultdict(list)
grid = {}
sizes = {}
soak = []
endurance = None
variant = None
experiments = collections.defaultdict(list)
# A restart after a failure is not a fourth run.
first = False
starts = set()
heated = False
for line in sys.stdin:
    row = json.loads(line)
    side = row.get("side")
    if "bytes" in row:
        sizes[side] = row["bytes"]
    if "phase" in row and "case" not in row and "heat" not in row:
        variant = None
        if row["phase"] == "profile":
            variant = "TCP 256 KiB" if row["small_buffer"] else "Default"
    if variant:
        if row.get("nice") == 5:
            variant = "Nice +5"
        if (
            row.get("phase") == "profile"
            and ":" in row.get("case", "")
            and not row.get("exit")
            and not row["retry"]
        ):
            experiments[side, row["case"], variant].append(row["result"])
        continue
    if "thread_ns" in row:
        probes[row["case"]].append(row)
    if "elapsed" in row:
        soak.append(row)
    if "before" in row:
        before = row["before"]
    if "after" in row:
        after = row["after"]
    if row.get("phase") == "full" and "heat" in row:
        heats[side].append(row["heat"]["result"]["seconds"])
        heated = row["heat"]["result"]["stable"] and not row["heat"]["retry"]
    if row.get("phase") == "full" and "case" not in row and "heat" not in row:
        first = (side, row["run"]) not in starts
        starts.add((side, row["run"]))
    if "startup_ms" in row:
        heated = False
    if "startup_ms" in row and first:
        samples["start", side].append(row["startup_ms"])
        first = False
    if row.get("phase") not in ("full", "threshold", "soak") or "case" not in row:
        continue
    if row.get("exit") or row["retry"]:
        print("Failure or noise", side, row["case"], row["run"], row["attempt"], file=sys.stderr)
        probes.pop(row["case"], None)
        continue
    if row["phase"] == "soak":
        endurance = row["result"]
        continue
    if not heated:
        print("No warm-up after restart", side, row["case"], row["run"], file=sys.stderr)
        continue
    if row["run"] == 1 and row["case"].startswith(("mp3:", "aac:", "filters:")):
        mode, n = row["case"].split(":")
        grid[side, mode, int(n)] = row["result"]
    if row["phase"] == "threshold":
        continue
    samples[row["case"], side].append(row["result"])


def span(values, decimals=2):
    if not values or None in values:
        return "—"

    def fmt(x):
        return f"{x:.{decimals}f}".replace(".", ",")

    middle, low, high = map(fmt, (median(values), min(values), max(values)))
    return middle if low == high else f"{middle} [{low}–{high}]"


def table(title, header):
    print(f"\n### {title}\n\n| {header} |")
    print("|" + "---|" * (header.count("|") + 1))


def output(*values):
    print("|", " | ".join(map(str, values)), "|")


names = {
    k: v for k, v in (("rust", "Rust"), ("reference", "Java")) if ("start", k) in samples
}
if not names:
    sys.exit("No complete run")
for (case, side), rows in samples.items():
    if len(rows) != len(samples["start", side]):
        print(
            f"{case} on {side} with {len(rows)} valid measurements for {len(samples['start',side])} runs",
            file=sys.stderr,
        )
table("Images and warm-up", "Server | Image in bytes | Runs | Common warm-up in s")
for side, name in names.items():
    output(name, sizes[side], len(samples["start", side]), span(heats[side], 1))

table("Timings in ms", "Server | Startup | PATCH → sound | Client | nextTrack | Seek | Resume")
for side, name in names.items():
    delays = samples["delays", side]
    output(
        name,
        span(samples["start", side]),
        *(
            span([r[k] / 1000 for r in delays if k in r])
            for k in ("first_us", "client_us", "next_us", "seek_us", "resume_us")
        ),
    )

table("API", "Server | Call | Requests/s | p50 µs | p99 µs")
for key, label in [
    ("decode", "decodetracks ×10"),
    ("load", "loadtracks"),
    ("patch", "volume"),
    ("decode_keep", "decodetracks ×10 ↻"),
    ("load_keep", "loadtracks ↻"),
    ("patch_keep", "volume ↻"),
]:
    for side, name in names.items():
        rows = [r[key] for r in samples["api", side]]
        output(
            name,
            label,
            span([r["rate"] for r in rows], 1),
            *(span([r["latency"][q] for r in rows], 0) for q in ("p50_us", "p99_us")),
        )

cases = dict.fromkeys(k for k, _ in samples if k not in ("api", "delays", "start"))
audio = [(k, n, samples[k, n]) for k in cases for n in names]
table(
    "Cost",
    "Case | Server | n | CPU % | Steady MiB | Peak MiB | Anon. MiB | File MiB | Sockets MiB | Kernel MiB | Minimum packets per voice",
)
for case, side, rows in audio:
    output(
        case,
        names[side],
        len(rows),
        span([r["resources"]["cpu"] for r in rows]),
        *(
            span([r["resources"][k] / 2**20 for r in rows], 1)
            for k in ("steady", "peak", "anon", "file", "sock", "kernel")
        ),
        span([r["min"] for r in rows], 0),
    )

if "opus:300" in cases and "opus:1" in cases:
    table(
        "Slope between 1 and 300 Opus voices, in KiB per voice",
        "Server | Steady | Anonymous | Sockets | Kernel | Files",
    )
    for side, name in names.items():
        one = samples["opus:1", side]
        many = samples["opus:300", side]
        if len(one) == len(many) == len(samples["start", side]):
            output(
                name,
                *(
                    span(
                        [(y["resources"][k] - x["resources"][k]) / 299 / 1024 for x, y in zip(one, many)],
                        1,
                    )
                    for k in ("steady", "anon", "sock", "kernel", "file")
                ),
            )

table("RTP reception", "Case | Server | p50 ms | p99 ms | Maximum ms | RTP losses | Silences | Deficit")
for case, side, rows in audio:
    if case == "idle":
        continue
    output(
        case,
        names[side],
        *(
            span([r["interval"][q] / 1000 if r["interval"][q] is not None else None for r in rows], 3)
            for q in ("p50_us", "p99_us", "max_us")
        ),
        *(span([r[k] for r in rows], 0) for k in ("lost", "silent", "deficit")),
    )
if "mixed:25" in cases:
    for side, name in names.items():
        loads = [r["loads"] for r in samples["mixed:25", side]]
        print(
            f"\n{name} under mixed load, "
            + ", ".join(f"{ok}/{sent}" for sent, ok in loads)
            + " successful loads."
        )

if grid:
    table(
        "Thresholds on the first run",
        "Server | Mode | Voices | CPU % | Deficit | Losses | Silences | Mute",
    )
    for (side, mode, n), r in sorted(grid.items()):
        output(
            names[side],
            mode,
            n,
            span([r["resources"]["cpu"]]),
            r["deficit"],
            r["lost"],
            r["silent"],
            r["empty"],
        )

if "api" in probes:
    table("Rust API profile", "Call | CPU % | Tokio % of core | Memory MiB")
    measurements = probes.pop("api")
    for i, method in enumerate(
        ("Decode", "Decode ↻", "Load", "Load ↻", "Volume", "Volume ↻")
    ):
        points = [p for p in measurements if 8 <= p["offset"] - i * 20 < 20]
        output(
            method,
            span([p["cpu_us"] / p["seconds"] / 1e4 for p in points]),
            span([p["thread_ns"].get("tokio-rt-worker", 0) / p["seconds"] / 1e7 for p in points]),
            span([p["memory"] / 2**20 for p in points], 1),
        )
if probes:
    table(
        "Rust audio profile",
        "Case | Tracks % of CPU | Pacing % | Tokio % | Threads | Descriptors | Kernel stacks MiB",
    )
    for case, points in probes.items():
        windows = points[-6:-1]
        ticks = collections.Counter()
        for p in windows:
            ticks.update(p["thread_ns"])
        output(
            case,
            *(
                span([ticks[k] * 100 / sum(ticks.values())])
                for k in ("player-track", "voice-cadence", "tokio-rt-worker")
            ),
            span([p["threads"] for p in windows], 0),
            span([p["fd"] for p in windows], 0),
            span([p["parts"]["kernel_stack"] / 2**20 for p in windows]),
        )

if soak:
    if not endurance:
        sys.exit("Endurance incomplete or disturbed")
    table("Rust endurance", "Period | Cgroup MiB | Anon. MiB | Sockets MiB | Threads | Descriptors")
    for title, points in (
        [("Before", [before])]
        + [
            (f"{m}–{m+5} min", [p for p in soak if m * 60 < round(p["elapsed"]) <= (m + 5) * 60])
            for m in range(0, 30, 5)
        ]
        + [("After", [after])]
    ):
        output(
            title,
            span([p["memory"] / 2**20 for p in points]),
            *(span([p["parts"][k] / 2**20 for p in points]) for k in ("anon", "sock")),
            *(span([p[k] for p in points], 0) for k in ("threads", "fd")),
        )
    print(
        f"\n{endurance['finished']} finished, {endurance['packets']} packets, {endurance['lost']} RTP losses, "
        f"{endurance['silent']} silences, deficit of {endurance['deficit']} frames."
    )

if experiments:
    table(
        "Tuning runs",
        "Case | Server | Setting | n | CPU % | Steady MiB | Anon. MiB | Sockets MiB | p99 ms | Maximum ms | Deficit | Losses | Silences",
    )
    for (side, case, variant), rows in list(experiments.items()):
        if (case, side) in samples:
            experiments[side, case, "Warm series"] = samples[case, side]
        else:
            mode, n = case.split(":")
            baseline = grid.get((side, mode, int(n)))
            if baseline:
                experiments[side, case, "Default"] = [baseline]
    for (side, case, variant), rows in sorted(experiments.items()):
        output(
            case,
            names[side],
            variant,
            len(rows),
            span([r["resources"]["cpu"] for r in rows]),
            *(span([r["resources"][k] / 2**20 for r in rows], 1) for k in ("steady", "anon", "sock")),
            *(span([r["interval"][k] / 1000 for r in rows], 3) for k in ("p99_us", "max_us")),
            *(span([r[k] for r in rows], 0) for k in ("deficit", "lost", "silent")),
        )
