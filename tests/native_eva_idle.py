#!/usr/bin/env python3
"""Paired resident/offline-disabled Eva CPU sample from real X11 frontends."""
import argparse
import json
import os
from pathlib import Path
import time
from types import SimpleNamespace

from native_windows import NativeSession, SESSION


def counters(process):
    proc = Path("/proc") / str(process.pid)
    stat = (proc / "stat").read_text().rsplit(") ", 1)[1].split()
    status = {}
    for line in (proc / "status").read_text().splitlines():
        name, sep, value = line.partition(":")
        if sep and name in {"VmRSS", "voluntary_ctxt_switches", "nonvoluntary_ctxt_switches"}:
            status[name] = int(value.split()[0])
    return {
        "ticks": int(stat[11]) + int(stat[12]),
        "start_ticks": int(stat[19]),
        "elapsed_clock": time.monotonic(),
        "rss_kib": status["VmRSS"],
        "controller_switches": status["voluntary_ctxt_switches"] + status["nonvoluntary_ctxt_switches"],
    }


def thread_snapshot(process):
    started = time.monotonic_ns()
    threads = []
    tasks = Path("/proc") / str(process.pid) / "task"
    for task in sorted(tasks.iterdir(), key=lambda path: int(path.name)):
        try:
            name, stat = (task / "stat").read_text().rsplit(") ", 1)
            stat = stat.split()
            switches = {}
            for line in (task / "status").read_text().splitlines():
                key, _, value = line.partition(":")
                if key in {"voluntary_ctxt_switches", "nonvoluntary_ctxt_switches"}:
                    switches[key] = int(value.strip())
        except (FileNotFoundError, ProcessLookupError):
            # A worker can exit between listing the task directory and reading its counters.
            continue
        threads.append({"tid": int(task.name), "start_ticks": int(stat[19]), "name": name.split("(", 1)[1],
                        "user_ticks": int(stat[11]), "system_ticks": int(stat[12]), **switches})
    return {"started_monotonic_ns": started, "finished_monotonic_ns": time.monotonic_ns(), "threads": threads}


def measure(args):
    sessions = {}
    sessions_args = SimpleNamespace(
        host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=args.shell,
        renderer="cairo", compositor="glx", screen="1600x1200",
        frame_sync=True, task_canvas=False, performance_run=True,
    )
    try:
        for enabled in (False, True):
            session = NativeSession(sessions_args)
            sessions[enabled] = session
            if not enabled:
                session.env.pop("EVA_COMPANION_MODE", None)
                config = session.root / "config" / args.app / "config.toml"
                config.write_text(config.read_text().replace(
                    "eva_companion_enabled = true", "eva_companion_enabled = false"))
            session.start_display()
            if enabled:
                session.daemon = session.launch("daemon", [
                    str(session.binaries["jcompaniond"]), str(session.root / "profile"),
                ])
            session.launch_host(0)
            if enabled:
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    state = session.journal()
                    token = state and state["possible_body"]
                    if token and state["phase"] == "active" and token["host_id"].startswith(args.app + "-"):
                        break
                    if session.daemon.poll() is not None:
                        raise RuntimeError("private coordinator exited")
                    time.sleep(.05)
                else:
                    raise RuntimeError("native window did not receive residency")
        time.sleep(3)
        processes = {
            "enabled": sessions[True].host_processes[args.app],
            "disabled": sessions[False].host_processes[args.app],
            "daemon": sessions[True].daemon,
        }
        before_threads = {name: thread_snapshot(proc) for name, proc in processes.items()} if args.thread_diagnostics else None
        before = {name: counters(proc) for name, proc in processes.items()}
        load_before = os.getloadavg()
        started = time.monotonic()
        while (remaining := args.seconds - (time.monotonic() - started)) > 0:
            time.sleep(min(remaining, 30))
            if any(proc.poll() is not None for proc in processes.values()):
                raise RuntimeError("a measured process exited")
        elapsed = time.monotonic() - started
        ticks = os.sysconf("SC_CLK_TCK")
        after = {name: counters(proc) for name, proc in processes.items()}
        after_threads = {name: thread_snapshot(proc) for name, proc in processes.items()} if args.thread_diagnostics else None
        metrics = {}
        for name, values in after.items():
            previous = before[name]
            if values["start_ticks"] != previous["start_ticks"]:
                raise RuntimeError("a measured process changed during the idle sample")
            metrics[name] = {
                "cpu_one_core_percent": round(100 * (values["ticks"] - previous["ticks"]) / ticks / elapsed, 3),
                "controller_context_switches_per_second": round(
                    (values["controller_switches"] - previous["controller_switches"]) / elapsed, 2),
                "rss_kib": values["rss_kib"],
            }
        overhead = (metrics["enabled"]["cpu_one_core_percent"]
                    - metrics["disabled"]["cpu_one_core_percent"])
        idle_runs = []
        for enabled, name in ((False, "disabled"), (True, "enabled")):
            session = sessions[enabled]
            process = processes[name]
            executable = Path(f"/proc/{process.pid}/exe").resolve(strict=True)
            if executable != session.binaries[args.app]:
                raise RuntimeError("the measured process is not the archived frontend")
            idle_runs.append({
                "eva_enabled": enabled,
                "elapsed_seconds": after[name]["elapsed_clock"] - before[name]["elapsed_clock"],
                "clock_ticks_per_second": ticks,
                "cpu_ticks_before": before[name]["ticks"],
                "cpu_ticks_after": after[name]["ticks"],
                "measured_process_pid": process.pid,
                "measured_process_start_ticks": after[name]["start_ticks"],
                "measured_executable_sha256": session.binary_hashes[args.app],
                "binary_sha256": session.binary_hashes,
            })
        report = {
            "app": args.app, "duration_seconds": round(elapsed, 2),
            "scope": "paired independent Xvfb sessions with the same JWM/GLX and host binary",
            "desktop_bar": "disabled in private measurement sessions",
            "load_before": load_before, "load_after": os.getloadavg(),
            "binary_sha256": sessions[True].binary_hashes,
            "idle_runs": idle_runs,
            "metrics": metrics,
            "foreground_overhead_percent_of_one_core": round(overhead, 3),
            "foreground_idle_target_met": args.seconds >= 600 and overhead < 0.5,
        }
        if before_threads is not None:
            report["thread_diagnostics"] = {"before": before_threads, "after": after_threads}
        return report
    finally:
        for session in sessions.values():
            session.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=("anvil", "forge", "ember", "frost"), required=True)
    for field in ("binary", "wm", "daemon", "report"):
        parser.add_argument("--" + field, type=Path, required=True)
    parser.add_argument("--shell", type=Path)
    parser.add_argument("--seconds", type=int, default=600)
    parser.add_argument("--thread-diagnostics", action="store_true", help="record Linux thread counters outside the timed window")
    args = parser.parse_args()
    if not 5 <= args.seconds <= 1200 or os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error("set XDG_SESSION_ID=" + SESSION + " and a window of 5–1200 seconds")
    result = measure(args)
    args.report.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps(result, ensure_ascii=False))
