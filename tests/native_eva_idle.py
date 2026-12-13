#!/usr/bin/env python3
"""Paired resident/offline-disabled Eva CPU sample from real X11 frontends."""
import argparse
import json
import os
import time
from pathlib import Path
from types import SimpleNamespace

from native_windows import FAMILY, SESSION, NativeSession, private_shell_ttys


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


def checked_owner(session, app, expected_token=None):
    state = session.journal()
    token = state and state.get("possible_body")
    if (not state or state.get("phase") != "active" or not token
            or not token.get("host_id", "").startswith(app + "-")
            or state.get("revoke_intent") or state.get("target")):
        raise RuntimeError("the measured frontend is not the active resident owner")
    if expected_token is not None and token != expected_token:
        raise RuntimeError("the resident owner token changed during the idle sample")
    return dict(token)


def cpu_set(process):
    """Record the controller thread's allowed logical CPUs without changing them."""
    return sorted(os.sched_getaffinity(process.pid))


def process_executable(process):
    return Path(f"/proc/{process.pid}/exe").resolve(strict=True)


def checked_sample(processes, identities, expected_executables):
    values = {}
    for name, process in processes.items():
        if process.pid != identities[name]["pid"] or process.poll() is not None:
            raise RuntimeError("a measured process exited or changed during the idle sample")
        value = counters(process)
        if value["start_ticks"] != identities[name]["start_ticks"]:
            raise RuntimeError("a measured process changed during the idle sample")
        if process_executable(process) != expected_executables[name]:
            raise RuntimeError("the measured process is not the archived executable")
        if cpu_set(process) != identities[name]["allowed_cpus"]:
            raise RuntimeError("the controller CPU affinity changed during the sample")
        values[name] = value
    return values


def sample_metrics(before, after, ticks):
    metrics = {}
    for name, value in after.items():
        previous = before[name]
        elapsed = value["elapsed_clock"] - previous["elapsed_clock"]
        if elapsed <= 0 or value["ticks"] < previous["ticks"]:
            raise RuntimeError("invalid process counter interval")
        cpu = 100 * (value["ticks"] - previous["ticks"]) / ticks / elapsed
        metrics[name] = {
            "cpu_one_core_percent": round(cpu, 3),
            "cpu_one_core_percent_unrounded": cpu,
            "controller_context_switches_per_second": round(
                (value["controller_switches"] - previous["controller_switches"]) / elapsed, 2),
            "rss_kib": value["rss_kib"],
        }
    return metrics


def idle_config(text, enabled):
    # GTK frontends otherwise start a legacy local organism when Eva is off.
    if text.splitlines().count("eva_companion_enabled = true") != 1:
        raise RuntimeError("missing shared Eva setting in the private test profile")
    if "ascii_organism_enabled" not in text:
        text = text.rstrip() + "\nascii_organism_enabled = false\n"
    if text.splitlines().count("ascii_organism_enabled = false") != 1:
        raise RuntimeError("the legacy organism must be off for both measurements")
    return text if enabled else text.replace("eva_companion_enabled = true", "eva_companion_enabled = false")


def check_aether(session, *, starting):
    """Measure the GTK host that owns Eva, without a WebDriver intermediary."""
    process = session.host_processes["aether"]
    owner = session.command("xdotool", "getwindowpid", session.windows["aether"])
    if int(owner.stdout.strip()) != process.pid or session.aether_driver is not None:
        raise RuntimeError("the measured Aether process must own the window directly")
    deadline = time.monotonic() + 20
    while not any(private_shell_ttys(session.binaries["jsh"], session.root)):
        if not starting or process.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError("missing Aether private shell")
        time.sleep(.1)


def measure(args):
    sessions = {}
    aether = args.app == "aether"
    if aether and not args.shell:
        raise ValueError("Aether needs --shell pointing to jsh for automatic startup")
    sessions_args = SimpleNamespace(
        host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=args.shell,
        renderer="cairo", compositor="glx", screen="1600x1200",
        frame_sync=True, task_canvas=False, performance_run=True, direct_aether=aether,
    )
    # Launch order can change how independent display sessions share resources.
    # Keep output keys and the CPU subtraction direction fixed in both orders.
    enabled_first = getattr(args, "enabled_first", False)
    try:
        for enabled in (enabled_first, not enabled_first):
            session = NativeSession(sessions_args)
            sessions[enabled] = session
            if len(sessions) == 2 and sessions[True].binary_hashes != sessions[False].binary_hashes:
                raise RuntimeError("the private test sessions captured different builds")
            if not aether:
                config = session.root / "config" / args.app / "config.toml"
                config.write_text(idle_config(config.read_text(), enabled))
            if not enabled:
                session.env.pop("EVA_COMPANION_MODE", None)
            session.start_display()
            if enabled:
                session.daemon = session.launch("daemon", [
                    str(session.binaries["jcompaniond"]), str(session.root / "profile"),
                ])
            session.launch_host(0)
            if aether:
                check_aether(session, starting=True)
            if enabled:
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    state = session.journal()
                    token = state and state["possible_body"]
                    if token and state["phase"] == "active" and token["host_id"].startswith(args.app + "-"):
                        initial_token = checked_owner(session, args.app)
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
        expected_token = checked_owner(sessions[True], args.app, initial_token)
        expected_executables = {
            "enabled": sessions[True].binaries[args.app],
            "disabled": sessions[False].binaries[args.app],
            "daemon": sessions[True].binaries["jcompaniond"],
        }
        identities = {
            name: {"pid": proc.pid, "start_ticks": counters(proc)["start_ticks"],
                   "allowed_cpus": cpu_set(proc)}
            for name, proc in processes.items()
        }
        if identities["enabled"]["allowed_cpus"] != identities["disabled"]["allowed_cpus"]:
            raise RuntimeError("the paired frontend controllers have different CPU affinities")
        before_threads = {name: thread_snapshot(proc) for name, proc in processes.items()} if args.thread_diagnostics else None
        before = checked_sample(processes, identities, expected_executables)
        load_before = os.getloadavg()
        started = time.monotonic()
        ticks = os.sysconf("SC_CLK_TCK")
        intervals = []
        interval_before = before
        interval_started = started
        next_interval = min(30, args.seconds)
        residency_checks = 1
        while True:
            now = time.monotonic()
            remaining = args.seconds - (now - started)
            if remaining > 0:
                time.sleep(min(1, remaining, max(0, started + next_interval - now)))
            checked_owner(sessions[True], args.app, expected_token)
            residency_checks += 1
            current = checked_sample(processes, identities, expected_executables)
            now = time.monotonic()
            elapsed = now - started
            if elapsed >= next_interval:
                intervals.append({
                    "start_seconds": interval_started - started,
                    "end_seconds": elapsed,
                    "elapsed_seconds": now - interval_started,
                    "resident_token": expected_token,
                    "metrics": sample_metrics(interval_before, current, ticks),
                    "process_counters": {
                        name: {"pid": identities[name]["pid"], "start_ticks": value["start_ticks"],
                               "ticks_before": interval_before[name]["ticks"], "ticks_after": value["ticks"],
                               "elapsed_seconds": value["elapsed_clock"] - interval_before[name]["elapsed_clock"]}
                        for name, value in current.items()
                    },
                })
                interval_before = current
                interval_started = now
                next_interval = min(next_interval + 30, args.seconds)
            if elapsed >= args.seconds:
                after = current
                break
        after_threads = {name: thread_snapshot(proc) for name, proc in processes.items()} if args.thread_diagnostics else None
        # A final owner/process check also covers final counters and diagnostics.
        checked_owner(sessions[True], args.app, expected_token)
        residency_checks += 1
        checked_sample(processes, identities, expected_executables)
        checked_owner(sessions[True], args.app, expected_token)
        residency_checks += 1
        metrics = sample_metrics(before, after, ticks)
        overhead = (metrics["enabled"]["cpu_one_core_percent_unrounded"]
                    - metrics["disabled"]["cpu_one_core_percent_unrounded"])
        idle_runs = []
        for enabled, name in ((False, "disabled"), (True, "enabled")):
            session = sessions[enabled]
            process = processes[name]
            executable = process_executable(process)
            if executable != session.binaries[args.app]:
                raise RuntimeError("the measured process is not the archived frontend")
            idle_runs.append({
                "eva_enabled": enabled,
                "resident_token": expected_token if enabled else None,
                "elapsed_seconds": after[name]["elapsed_clock"] - before[name]["elapsed_clock"],
                "clock_ticks_per_second": ticks,
                "cpu_ticks_before": before[name]["ticks"],
                "cpu_ticks_after": after[name]["ticks"],
                "measured_process_pid": process.pid,
                "controller_allowed_cpus": identities[name]["allowed_cpus"],
                "measured_process_start_ticks": after[name]["start_ticks"],
                "measured_executable_sha256": session.binary_hashes[args.app],
                "binary_sha256": session.binary_hashes,
            })
        report = {
            "app": args.app, "duration_seconds": round(elapsed, 2),
            "scope": "paired independent Xvfb sessions with the same JWM/GLX and host binary",
            "desktop_bar": "disabled in private measurement sessions",
            "legacy_organism_enabled": False,
            "controller_allowed_cpus": {name: v["allowed_cpus"] for name, v in identities.items()},
            "launch_order": ["enabled" if flag else "disabled" for flag in sessions],
            "load_before": load_before, "load_after": os.getloadavg(),
            "binary_sha256": sessions[True].binary_hashes,
            "idle_runs": idle_runs,
            "metrics": metrics,
            "foreground_overhead_percent_of_one_core": round(overhead, 3),
            "foreground_idle_target_met": args.seconds >= 600 and overhead < 0.5,
            "foreground_overhead_percent_of_one_core_unrounded": overhead,
            "residency": {"same_owner_verified": True, "token": expected_token,
                          "pid": identities["enabled"]["pid"], "checks": residency_checks,
                          "check_period_seconds": 1, "sampled_verification": True},
            "intervals": intervals,
        }
        if aether:
            for session in sessions.values():
                check_aether(session, starting=False)
            report["aether"] = {
                "scope": "native host process only, excluding WebKit children and jsh",
                "direct_window_owner": True,
                "private_shell_at_start_and_end": True,
            }
        if before_threads is not None:
            report["thread_diagnostics"] = {"before": before_threads, "after": after_threads}
        return report
    finally:
        for session in sessions.values():
            session.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=sorted(FAMILY), required=True)
    for field in ("binary", "wm", "daemon", "report"):
        parser.add_argument("--" + field, type=Path, required=True)
    parser.add_argument("--shell", type=Path)
    parser.add_argument("--seconds", type=int, default=600)
    parser.add_argument("--enabled-first", action="store_true",
                        help="launch the resident session first for a second, reverse-order control")
    parser.add_argument("--thread-diagnostics", action="store_true", help="record Linux thread counters outside the timed window")
    args = parser.parse_args()
    if args.app == "aether" and not args.shell:
        parser.error("Aether requires --shell with a real jsh binary")
    if not 5 <= args.seconds <= 1200 or os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error("set XDG_SESSION_ID=" + SESSION + " and a window of 5–1200 seconds")
    result = measure(args)
    args.report.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps(result, ensure_ascii=False))
