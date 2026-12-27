#!/usr/bin/env python3
"""Compare command wall times against one isolated, offline coordinator."""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import time

import ipc_contracts as ipc
from memory_confidence_contracts import Confidence


def measure(fixture, binaries, runs, list_pages=False, search_pages=False):
    host = fixture.host("operator-bench")
    context = host.context(project="alpha")
    for i in range(20):
        if list_pages:
            value = "私密" * 1365
        elif search_pages:
            value = "私密" * 680 + "编译记录" + "本地" * 683
        else:
            value = f"Rust 编译记录 {i}"
        fixture.put(host, context, f"note-{i:02d}", value)
    # Input includes an explicit, simulated review of the synthetic project.
    # Keep the same server and records for every CLI process.
    if list_pages:
        cases = {f"list_{n}": (["--memory-list", "--scope", "project:alpha", "--limit", str(n)],
                               "y\n") for n in (1, 8, 20)}
    else:
        cases = {} if search_pages else {"probe": (["--doctor", str(fixture.profile), "--probe"], "")}
        for n in (1, 8, 20):
            cases[f"search_{n}"] = (
                ["--memory-search", "--scope", "project:alpha", "--limit", str(n)],
                "编译记录\ny\n",
            )
    samples = {path: {name: [] for name in cases} for path in binaries}
    reference = {}
    for i in range(runs + 1):
        for path in (reversed(samples) if i % 2 else samples):
            for name, (options, prompt) in cases.items():
                start = time.perf_counter_ns()
                result = subprocess.run(
                    [str(path), *options], env=fixture.env, input=prompt,
                    text=True, capture_output=True, timeout=15, check=True,
                )
                elapsed = (time.perf_counter_ns() - start) / 1e6
                report = json.loads(result.stdout)
                if name == "probe":
                    assert report["probe"] == "matched"
                else:
                    count = int(options[-1])
                    assert [e["key"] for e in report["entries"]] == [
                        f"note-{19-j:02d}" for j in range(count)
                    ]
                    assert (report["next_before_id"] is None) == (count == 20)
                    if list_pages:
                        assert "私密" not in result.stdout + result.stderr
                        assert all("value" not in row and "excerpt" not in row for row in report["entries"])
                    if search_pages:
                        expected = "…" + "私密" * 16 + "编译记录" + "本地" * 16 + "…"
                        assert all(row["excerpt"] == expected and row["matched_fields"] == ["value"]
                                   for row in report["entries"])
                assert report == reference.setdefault(name, report)
                if i:  # Skip the warmup round.
                    samples[path][name].append(elapsed)
    assert not fixture.requests()
    for path, cases in samples.items():
        print(json.dumps(dict(binary=str(path), runs=runs,
                              median_ms={k: statistics.median(v) for k, v in cases.items()},
                              samples_ms=cases)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs="+", type=Path,
                        help="first binary also serves as the coordinator for all commands")
    parser.add_argument("--runs", type=int, default=11)
    pages = parser.add_mutually_exclusive_group()
    pages.add_argument("--list-pages", action="store_true",
                       help="time metadata pages of 1, 8 and 20 entries with 8190-byte bodies")
    pages.add_argument("--search-pages", action="store_true",
                       help="time literal search across 8190-byte bodies and verify each excerpt")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION or args.runs < 1:
        parser.error("use XDG_SESSION_ID=" + ipc.SESSION + " and a positive run count")
    paths = [p.resolve(strict=True) for p in args.binaries]
    ipc.BINARY = paths[0]
    isolated = Confidence()
    try:
        isolated.setUp()
        measure(isolated, paths, args.runs, args.list_pages, args.search_pages)
    finally:
        isolated.doCleanups()
