#!/usr/bin/env python3
"""One run under lock. The notification command receives the message on stdin."""

import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys
import time

SITES = ("youtube", "soundcloud")
COMPARE = """
Run crates/sources/reference/youtube/real from the same address.
If the plugin plays and Rust fails, compare the profiles and the Rust code.
If both fail, check the site's rejection from this address and follow upstream."""


def update(state, site, code, now):
    last, previous, count, alerted = state.get(site, (0, 0, 0, 0))
    if last and now - last < 5 * 3600:
        return
    if not code:
        state[site] = (now, 0, 0, False)
        return f"{site} is working again." if alerted else None
    issue = 1 if 1 in (previous, code) else 2
    count = min(count + 1, 3) if previous else 1
    state[site] = (now, issue, count, count == 3)
    if count == 3 and not alerted:
        if issue == 2:
            return f"{site} had three consecutive inconclusive checks."
        return f"{site} is failing after three unsuccessful checks." + (COMPARE if site == "youtube" else "")


def probe(sites=SITES):
    # The Audius API terms forbid monitoring the service.
    sites = [arg for arg in sites if arg.partition("=")[0] != "audius"]
    if not sites:
        return {}
    names = [arg.split("=", 1)[0] for arg in sites]
    try:
        process = subprocess.run(
            ["clinkstone", "check", *sites], timeout=65, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        rows = [json.loads(line) for line in process.stdout.splitlines()]
        codes = {row["site"]: row["code"] for row in rows}
        if (
            len(rows) == len(names)
            and set(codes) == set(names)
            and all(v in (0, 1, 2) for v in codes.values())
            and process.returncode == (1 if 1 in codes.values() else max(codes.values()))
        ):
            return codes
    except (OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired):
        pass
    return dict.fromkeys(names, 2)


def main():
    sites = os.environ.get("LVRS_CHECK_SITES", "").splitlines() or SITES
    directory = Path(os.environ.get("STATE_DIRECTORY", "."))
    path = directory / "sources.json"
    with (directory / "sources.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        state = json.loads(path.read_text()) if path.exists() else {}
        now = int(time.time())
        if all(now - state.get(site.split("=", 1)[0], [0])[0] < 5 * 3600 for site in sites):
            return
        for site, code in probe(sites).items():
            message = update(state, site, code, now)
            if message:
                if sys.argv[1:]:
                    subprocess.run(sys.argv[1:], input=message + "\n", text=True, timeout=15, check=True)
                else:
                    print(message, flush=True)
            tmp = path.with_suffix(".tmp")
            tmp.write_text(json.dumps(state))
            tmp.replace(path)


if __name__ == "__main__":
    main()
