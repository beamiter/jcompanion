#!/usr/bin/env python3
"""Compare each candidate native Rust terminal with and without Eva on a 120×40 PTY."""
import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

from native_windows import NativeSession, SESSION, private_shell_ttys


ABBA = (False, True, True, False)
BAAB = (True, False, False, True)
ORDERS = {"abba": ABBA, "baab": BAAB, "abba-baab": ABBA + BAAB}


def stty_grid(session, window, size, index, app):
    session.command("xdotool", "windowsize", window, *(str(dimension) for dimension in size))
    time.sleep(.45)
    if app in ("ember", "frost"):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            ttys = set(private_shell_ttys(session.binaries["jsh"], session.root))
            if len(ttys) == 1:
                tty = next(iter(ttys))
                observed = session.command("stty", "-F", str(tty), "size", check=False)
                if not observed.returncode:
                    rows, columns = map(int, observed.stdout.split())
                    if rows > 0 and columns > 0:
                        return columns, rows
            time.sleep(.04)
        raise RuntimeError(f"no unique live {app} shell PTY reported a grid for {size}")
    path = session.root / f"grid-{index}"
    send_command(session, app, f"stty size > {shlex.quote(str(path))}")
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if path.exists() and (value := path.read_text().split()):
            rows, columns = map(int, value)
            return columns, rows
        time.sleep(.04)
    raise RuntimeError(f"the real shell did not report its grid for {size}")


def send_command(session, app, command):
    if app == "ember":
        session.submit_ember_shell(app, command)
    else:
        session.command("xdotool", "type", "--clearmodifiers", "--", command)
        session.command("xdotool", "key", "--clearmodifiers", "Return")


def refine_size(size, columns, rows, index):
    # One CSS pixel request can land between cells; refine from the real grid.
    width, height = size
    dx, dy = (120 - columns) * 9, (40 - rows) * 18
    if index % 2:
        dx += (dx > 0) * 3 - (dx < 0) * 3
        dy += (dy > 0) * 3 - (dy < 0) * 3
    return max(600, min(1750, width + dx)), max(500, min(1125, height + dy))


def fit_grid(session, window, app, seed):
    session.jwm_command("toggle_floating")
    session.focus(app)
    session.command("xdotool", "windowmove", window, "15", "20")
    size = seed
    calibrations = []
    for index in range(10):
        columns, rows = stty_grid(session, window, size, index, app)
        calibrations.append({"window": size, "actual_pty": [columns, rows]})
        if (columns, rows) == (120, 40):
            return calibrations
        size = refine_size(size, columns, rows, index)
    raise RuntimeError(f"could not obtain exact 120×40 PTY: {calibrations}")


def fit_foreground_grid(session, window, directory, size, calibrations):
    # Frost can reallocate rows when the shell launches a foreground process.
    # Calibrate the witness's own PTY before it paints or records any input.
    observation = directory / "pixel-grid"
    error = directory / "pixel-error"
    deadline = time.monotonic() + 8
    while not observation.is_file():
        if error.is_file():
            raise RuntimeError(error.read_text())
        if time.monotonic() >= deadline:
            raise RuntimeError("the foreground witness did not report its actual PTY")
        time.sleep(.04)
    for index in range(10):
        time.sleep(.45)
        columns, rows = json.loads(observation.read_text())
        calibrations.append({"window": size, "actual_pty": [columns, rows]})
        if (columns, rows) == (120, 40):
            (directory / "pixel-begin").touch(exist_ok=False)
            return
        size = refine_size(size, columns, rows, index)
        session.command("xdotool", "windowsize", window, *(str(dimension) for dimension in size))
    raise RuntimeError(f"could not obtain an exact foreground 120×40 PTY: {calibrations}")


def run_arm(args, session_args, observer, index, enabled, report):
    session = NativeSession(session_args)
    probe_path = session.root / "input.json"
    entry = {"eva_enabled": enabled, "root": str(session.root), "number": index + 1}
    report["input_runs"].append(entry)
    try:
        if report["binary_sha256"] and report["binary_sha256"] != session.binary_hashes:
            raise RuntimeError("paired arm binary identities differ")
        report["binary_sha256"] = session.binary_hashes
        if not enabled:
            session.env.pop("EVA_COMPANION_MODE", None)
            config = session.root / "config" / args.app / "config.toml"
            config.write_text(config.read_text().replace("eva_companion_enabled = true", "eva_companion_enabled = false"))
        session.start_display()
        if enabled:
            session.daemon = session.launch("daemon", [str(session.binaries["jcompaniond"]), str(session.root / "profile")])
        session.launch_host(0)
        window = session.windows[args.app]
        entry["calibrations"] = fit_grid(session, window, args.app, args.seed_size)
        calibrated_at = time.monotonic()
        if enabled:
            if not session.wait_for(args.app, seconds=16):
                raise RuntimeError("Eva-enabled arm did not actually present its body")
        elif session.capture("eva-disabled")["visible_body_windows"]:
            raise RuntimeError("Eva-disabled arm displayed a companion body")
        time.sleep(max(0, calibrated_at + 5 - time.monotonic()))
        entry["settled_after_grid_seconds"] = time.monotonic() - calibrated_at
        coordinates = session.root / "witness"
        coordinates.mkdir(mode=0o700)
        mode = ["--stage-timing"] if args.stage_timing else []
        command = [sys.executable, str(observer), "witness", str(coordinates), "--samples", str(args.samples), *mode]
        if args.app == "frost":
            command.append("--await-geometry")
        send_command(session, args.app, shlex.join(command))
        if args.app == "frost":
            entry["foreground_calibrations"] = []
            fit_foreground_grid(session, window, coordinates, entry["calibrations"][-1]["window"],
                                entry["foreground_calibrations"])
        completed = subprocess.run([
            sys.executable, str(observer), "measure", str(coordinates), "--samples", str(args.samples),
            "--window-id", window, "--host-pid", str(session.host_processes[args.app].pid),
            "--binary-sha256", session.binary_hashes[args.app], "--output", str(probe_path), *mode,
        ], env=session.env, check=False, timeout=args.samples + 90)
        entry["probe_exit_code"] = completed.returncode
        if not probe_path.is_file():
            raise RuntimeError(f"the terminal pixel probe exited {completed.returncode} without an observation")
        entry["probe"] = json.loads(probe_path.read_text())
        if completed.returncode or entry["probe"]["status"] != "ok":
            raise RuntimeError(entry["probe"].get("error", "the terminal pixel probe failed"))
    finally:
        session.close()
        for binary in session.binaries.values():
            binary.unlink(missing_ok=True)


def measure(args, observer, report):
    session_args = SimpleNamespace(
        host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=args.shell,
        renderer="cairo", compositor="glx", screen="1840x1200", frame_sync=True,
        task_canvas=False, performance_run=True, anvil_rail_palette=True,
    )
    for index, enabled in enumerate(ORDERS[args.order]):
        run_arm(args, session_args, observer, index, enabled, report)
    p95_ns = {}
    for enabled, label in ((False, "eva_off_summary"), (True, "eva_on_summary")):
        samples = sorted(sample for arm in report["input_runs"] if arm["eva_enabled"] is enabled
                         for sample in arm["probe"]["elapsed_ns"])
        p95_ns[enabled] = samples[(95 * len(samples) + 99) // 100 - 1]
        report[label] = {"samples": len(samples), "p50_ms": statistics.median(samples) / 1e6,
                         "p95_ms": p95_ns[enabled] / 1e6}
    delta = p95_ns[True] - p95_ns[False]
    report["p95_delta_ms"] = delta / 1e6
    report["timing_target_met"] = delta < 1_000_000
    if not args.diagnostic:
        report["cases"][args.case] = "passed" if report["timing_target_met"] else "failed"


def parse_size(size):
    try:
        width, height = map(int, size.lower().split("x"))
    except ValueError as failure:
        raise argparse.ArgumentTypeError("expected WIDTHxHEIGHT") from failure
    if not 600 <= width <= 1750 or not 500 <= height <= 1125:
        raise argparse.ArgumentTypeError("seed size must be within 600×500 and 1750×1125")
    return width, height


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=("anvil", "forge", "ember", "frost"), required=True)
    for field in ("binary", "wm", "daemon", "report"):
        parser.add_argument("--" + field, type=Path, required=True)
    parser.add_argument("--shell", type=Path, help="exact jsh binary required by the Ember and Frost native fixtures")
    parser.add_argument("--samples", type=int, default=150)
    parser.add_argument("--order", choices=ORDERS, default="abba", help="Eva-off/on arm ordering")
    parser.add_argument("--seed-size", type=parse_size, default=(1250, 744))
    parser.add_argument("--stage-timing", action="store_true", help="record PTY dispatch and root pixel times")
    parser.add_argument("--diagnostic", action="store_true", help="collect observations without an acceptance claim")
    args = parser.parse_args()
    if not 10 <= args.samples <= 1000 or os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION} and 10–1000 samples")
    if args.app in ("ember", "frost") and args.shell is None:
        parser.error("the Ember and Frost fixtures require --shell pointing to jsh")
    args.case = f"performance.{args.app}.paired_input_p95_below_1ms"
    report = {"schema": "eva-candidate-probe/v1",
              "scope": "native_key_diagnostic" if args.diagnostic else "paired_native_performance",
              "cases": {}, "binary_sha256": {}, "input_runs": [], "input_order": args.order}
    source = Path(__file__).resolve().parents[2] / "jterm_core/scripts/terminal-performance"
    try:
        with tempfile.TemporaryDirectory(prefix="eva-input-probe-") as isolated:
            for filename in ("terminal-key-to-pixel.py", "terminal-baseline.py"):
                shutil.copyfile(source / filename, Path(isolated) / filename)
            measure(args, Path(isolated) / "terminal-key-to-pixel.py", report)
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    sys.exit(0 if args.diagnostic or report["timing_target_met"] else 1)
