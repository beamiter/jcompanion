#!/usr/bin/env python3
"""Measure Eva daemon memory stability with isolated, synthetic local turns."""
import argparse
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time

from cognition_contracts import CONTINUOUS, decision, envelope
from history_contracts import HistoryPeer
from ipc_contracts import SESSION


def memory_kib(pid):
    proc = Path("/proc") / str(pid)
    raw = (proc / "smaps_rollup").read_text()
    values = {}
    for line in raw.splitlines():
        name, sep, value = line.partition(":")
        if sep and name in {"Rss", "Pss", "Pss_Anon"}:
            values[name] = int(value.split()[0])
    return values


def record(path, report):
    pending = path.with_suffix(".next")
    pending.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    pending.replace(path)


def ask(peer, context, number, timeout):
    turn_id = f"soak-{number}"
    peer.send({
        "type": "dialogue_start", "turn_id": turn_id, "context": context,
        "text": "Keep the synthetic task note in mind.", "approved_selection": None,
    })
    try:
        final = peer.until("dialogue",
            lambda event: event["turn_id"] == turn_id and event["status"] != "generating",
            timeout=timeout,
        )
    except TimeoutError as error:
        raise TimeoutError(f"fixture turn {number} had no final reply within {timeout} seconds") from error
    if final["status"] != "generated":
        raise RuntimeError("fixture turn failed: " + final["status"])
    peer.pending.clear()


def private_sandbox(path):
    if path is None:
        return tempfile.TemporaryDirectory(prefix="eva-daemon-soak-")
    path = path.resolve()
    if len(os.fsencode(path / "coordinator.sock")) >= 108:
        raise ValueError("soak sandbox path is too long for the Linux Unix socket")
    path.mkdir(mode=0o700, parents=True, exist_ok=False)
    return nullcontext(path)


def measure(args):
    count = args.seconds // args.interval + 2
    if count > 1000:
        raise ValueError("reduce the turn rate to stay within the bounded session limit")
    simulator = decision(mode="reply", utterance="The synthetic task note is ready." * 12,
                         gesture=None, attention_ref=None, evidence_refs=[],
                         proposal=None, explanation="Local fixture.")
    reply = {"status": 200, "body": envelope(simulator, (70, 64))}
    with private_sandbox(args.sandbox_directory) as temporary:
        sandbox = Path(temporary)
        profile = sandbox / "profile"
        profile.mkdir(mode=0o700)
        candidate = sandbox / "jcompaniond"
        shutil.copyfile(args.binary, candidate)
        candidate.chmod(0o700)
        socket_path = sandbox / "coordinator.sock"
        report = {
            "schema": 1, "duration_seconds": args.seconds, "turn_interval_seconds": args.interval,
            "turn_timeout_seconds": args.turn_timeout,
            "started_unix": time.time(), "status": "starting",
            "candidate_sha256": hashlib.sha256(candidate.read_bytes()).hexdigest(),
            "linux_boot_id": Path("/proc/sys/kernel/random/boot_id").read_text().strip(),
            "scope": "Real private daemon with simulated OpenAI transport and a synthetic conversation",
            "samples": [], "passed": None,
        }
        if args.sandbox_directory:
            report["daemon_log"] = str(sandbox / "daemon.log")
        record(args.report, report)
        provider = profile / "provider.json"
        provider.write_text(json.dumps({
            "enabled": True, "provider": "openai_responses",
            "endpoint": "https://api.openai.com/v1/responses",
            "model": "gpt-6-luna", "structured_outputs": True,
            "max_output_tokens": 512, "timeout_ms": 5000,
            "max_requests_per_session": count, "decision": "v2", "daily_budget_usd": 0.5,
        }))
        provider.chmod(0o600)
        (profile / "provider-fixture-responses.json").write_text(json.dumps([reply] * count))
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("EVA_COMPANION_", "OPENAI_", "SSH_"))}
        env.update(XDG_SESSION_ID=SESSION, EVA_COMPANION_SOCKET=str(socket_path),
                   EVA_COMPANION_FIXTURE_TRANSPORT="1")
        with (sandbox / "daemon.log").open("w") as log, subprocess.Popen(
            [str(candidate), str(profile)], env=env, stdout=log, stderr=log,
        ) as daemon:
            peer = None
            try:
                deadline = time.monotonic() + 5
                while not socket_path.exists() and daemon.poll() is None and time.monotonic() < deadline:
                    time.sleep(0.02)
                peer = HistoryPeer(socket_path, "soak-ember", CONTINUOUS)
                context = peer.context(project="soak-fixture")
                started = time.monotonic()
                report.update(status="running", daemon_pid=daemon.pid)
                turn_number = 0
                next_turn = 0
                base = memory_kib(daemon.pid)
                report["baseline_mem_kib"] = base
                while True:
                    elapsed = time.monotonic() - started
                    turn_elapsed_ms = None
                    if elapsed >= next_turn:
                        turn_number += 1
                        sent = time.monotonic()
                        ask(peer, context, turn_number, args.turn_timeout)
                        turn_elapsed_ms = round((time.monotonic() - sent) * 1000, 2)
                        next_turn = elapsed + args.interval
                    sample = memory_kib(daemon.pid)
                    elapsed = time.monotonic() - started
                    report["samples"].append({
                        "elapsed_s": round(elapsed, 2), "turns": turn_number, "memory_kib": sample,
                        "completed_turn_ms": turn_elapsed_ms,
                    })
                    record(args.report, report)
                    if elapsed >= args.seconds:
                        break
                    time.sleep(min(args.sample, max(0.0, args.seconds - elapsed)))

                samples = report["samples"]
                field = "Pss_Anon"
                if not all(field in sample["memory_kib"] for sample in samples):
                    field = "Pss"
                baseline = base[field]
                values = [sample["memory_kib"][field] for sample in samples]
                quartile = max(1, len(values) // 4)
                growth = float(statistics.median(values[-quartile:]) -
                               statistics.median(values[-2*quartile:-quartile]))
                peak_increment = max(values) - baseline
                report.update(status="finished", memory_field=field,
                              peak_increment_kib=peak_increment,
                              last_quartile_growth_kib=growth,
                              passed=args.seconds >= 8 * 3600 and peak_increment < 100 * 1024 and growth <= 1024)
            except Exception as error:
                report.update(status="failed", error=str(error), passed=False)
                raise
            finally:
                if peer:
                    peer.close()
                daemon.terminate()
                try:
                    daemon.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    daemon.kill()
                    daemon.wait()
                record(args.report, report)
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--sandbox-directory", type=Path,
                        help="preserve the private daemon log and fixture state in this new directory")
    parser.add_argument("--seconds", type=int, default=8 * 3600)
    parser.add_argument("--sample", type=int, default=60)
    parser.add_argument("--interval", type=int, default=120)
    parser.add_argument("--turn-timeout", type=int, default=10,
                        help="maximum wait for one private fixture turn in seconds")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error("launch with XDG_SESSION_ID=" + SESSION)
    if not 2 <= args.seconds <= 86400 or not 1 <= args.sample <= args.interval:
        parser.error("invalid sample, turn interval, or duration")
    if not 1 <= args.turn_timeout <= 120:
        parser.error("turn timeout must be 1 through 120 seconds")
    report = measure(args)
    if args.seconds >= 8 * 3600 and not report["passed"]:
        raise SystemExit(1)
