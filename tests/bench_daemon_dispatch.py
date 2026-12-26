#!/usr/bin/env python3
"""Compare main-thread CPU for ordered resync bursts on fresh local coordinators."""
import argparse
import json
import os
from pathlib import Path
import statistics
import struct

from delegation_contracts import FULL
from history_contracts import HistoryPeer
import ipc_contracts as ipc


def burst(peer, count):
    frames = bytearray()
    for _ in range(count):
        peer.seq += 1
        message = dict(protocol_version=1, event_id=f"{peer.name}-{peer.seq}",
                       source_id=peer.name, source_seq=peer.seq, boot_id=peer.boot,
                       session_id=ipc.SESSION, body={"type": "resync"})
        data = json.dumps(message).encode()
        frames.extend(struct.pack(">I", len(data)))
        frames.extend(data)
    return frames


def measure(binary, hosts, count):
    # Use the contract harness to isolate the profile, session and socket.
    # All peers grant the same capabilities but have separate pane contexts.
    ipc.BINARY = binary
    fixture = ipc.DaemonContracts()
    try:
        fixture.setUp()
        batches = []
        for i in range(hosts):
            peer = HistoryPeer(fixture.path, f"bench-{i}", FULL)
            fixture.peers.append(peer)
            context = peer.context(project="bench", pane=f"pane-{i}")
            peer.until("goals", lambda reply: reply["context"] == context)
            peer.pending.clear()
            batches.append((peer, context, burst(peer, count)))

        # schedstat's first column counts time running on CPU in nanoseconds.
        # Exclude startup, registration, Python execution and teardown.
        schedstat = Path(f"/proc/{fixture.process.pid}/schedstat")
        started = int(schedstat.read_text().split()[0])
        for peer, context, frames in batches:
            peer.socket.sendall(frames)
            # A distinct ordered reply marks the end even if unsolicited
            # scheduler snapshots arrive during the measurement.
            peer.send(dict(type="goal_list", context=context))
            peer.until("goals", lambda reply: reply["context"] == context)
            if sum(r["type"] == "snapshot" for r in peer.pending) < count:
                raise RuntimeError("missing snapshots")
            if any(r["type"] in ("operation_error", "rejected") for r in peer.pending):
                raise RuntimeError("request failed")
        elapsed_ns = int(schedstat.read_text().split()[0]) - started
        if elapsed_ns <= 0:
            raise RuntimeError("Linux schedstat CPU accounting unavailable")
        return elapsed_ns / (hosts * count * 1000)
    finally:
        fixture.doCleanups()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs="+", type=Path)
    parser.add_argument("--hosts", type=int, default=24)
    parser.add_argument("--count", type=int, default=96)
    parser.add_argument("--runs", type=int, default=7)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + ipc.SESSION)
    if not (1 <= args.hosts <= 32 and 1 <= args.count <= 110 and args.runs > 0):
        parser.error("expected 1–32 hosts, 1–110 requests per host and positive runs")
    binaries = [binary.resolve(strict=True) for binary in args.binaries]
    samples = {path: [] for path in binaries}
    for i in range(args.runs):
        for binary in binaries[::(-1 if i % 2 else 1)]:
            samples[binary].append(measure(binary, args.hosts, args.count))
    for binary, values in samples.items():
        print(json.dumps(dict(binary=str(binary), hosts=args.hosts, resyncs_per_host=args.count,
                              median_cpu_us=statistics.median(values), samples_cpu_us=values)))


if __name__ == "__main__":
    main()
