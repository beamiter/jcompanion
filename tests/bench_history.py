#!/usr/bin/env python3
"""Time history paging and checkpointing on isolated offline Linux coordinators."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics

from history_contracts import HistoryContracts, ids
import ipc_contracts as ipc


def measure(binary, turns, pages):
    ipc.BINARY = binary
    fixture = HistoryContracts()
    try:
        fixture.setUp()
        host = fixture.host("bench-history")
        context = host.context(project="bench")
        host.say("seed", context)
        fixture.stop()
        # Repeat a real offline row in this disposable, stopped profile. The
        # paged data all belongs to a prior boot and must have no live text.
        path = fixture.profile / "dialogue-index.json"
        index = json.loads(path.read_bytes())
        seed, = index["turns"]
        rows = [dict(seed, turn_id=f"turn-{i}") for i in range(turns)]
        index["turns"] = rows
        path.write_text(json.dumps(index), encoding="utf-8")
        fixture.start()
        host = fixture.host("bench-history")
        context = host.context(project="bench")
        schedstat = Path(f"/proc/{fixture.process.pid}/schedstat")

        def cpu():
            return int(schedstat.read_text().split()[0])

        def cursor(row):
            identity = [row["boot_id"], row["turn_id"], row["entry"]["origin"]]
            raw = json.dumps(identity, separators=(",", ":")).encode()
            return hashlib.sha256(raw).hexdigest()

        def read_pages(end):
            before = cursor(rows[end]) if end < turns else None
            started = cpu()
            for _ in range(pages):
                reply = host.history(context, "context", before)
                assert reply["status"] == "ok", reply["status"]
                assert ids(reply) == [f"turn-{i}" for i in range(end-1, end-9, -1)]
                assert all(e["text"] == "earlier_session" for e in reply["entries"])
                end -= 8
                before = reply["next_before"]
                assert before == (cursor(rows[end]) if end else None)
            return (cpu() - started) / pages / 1000

        recent = read_pages(turns)
        older = read_pages(8 * pages)
        started = cpu()
        for i in range(5):
            host.say(f"new-{i}", context)
        write = (cpu() - started) / 5000
        assert min(recent, older, write) > 0, "Linux schedstat unavailable"
        return recent, older, write
    finally:
        fixture.doCleanups()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", type=Path, nargs="+")
    parser.add_argument("--turns", type=int, default=4096)
    parser.add_argument("--pages", type=int, default=16)
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + ipc.SESSION)
    if not (1 <= args.pages <= 32 and 16 * args.pages <= args.turns <= 4096 and args.runs > 0):
        parser.error("require 1–32 pages, 16 * pages to 4096 turns and positive runs")
    samples = {p.resolve(strict=True): [] for p in args.binaries}
    for i in range(args.runs):
        for path in (reversed(samples) if i % 2 else samples):
            samples[path].append(measure(path, args.turns, args.pages))
    for path, values in samples.items():
        print(json.dumps(dict(binary=str(path), turns=args.turns, pages=args.pages,
                              cpu_us=["recent_page", "older_page", "offline_turn"],
                              medians=list(map(statistics.median, zip(*values))),
                              samples=values)))
