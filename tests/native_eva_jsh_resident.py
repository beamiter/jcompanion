#!/usr/bin/env python3
"""Collect resident frames around real native jsh starts and exits.

Every observation is taken from a private local session. The shell journal
proves command outcomes. Separate body-palette and exact default-ink badge
raster checks verify the retained native PNGs. Fonts and scale are fixture
profiles; an unfamiliar or malformed badge fails with evidence retained.
"""

import argparse
import json
import os
import time
from pathlib import Path
from types import SimpleNamespace

from native_eva_badge import verify_badge
from native_windows import SESSION, NativeSession


def receipt(path, command, event, execution=None):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if path.is_file():
            # Read only complete JSONL events from the private test shell.
            lines = path.read_bytes().split(b"\n")[:-1]
            for raw in reversed(lines):
                row = json.loads(raw)
                if row.get("event") != event:
                    continue
                if event == "start" and row.get("command") == command:
                    return row
                if execution is not None and row.get("id") == execution:
                    return row
        time.sleep(0.03)
    raise AssertionError(f"No matching {event} receipt")


def send(session, app, command):
    session.focus(app)
    if app == "ember":
        session.submit_ember_shell(app, command)
    elif app == "aether":
        driver = session.aether_driver
        # Type through the real terminal editor. The legacy Send form is
        # hidden when the default integrated Block prompt is active.
        if not driver.execute(
            "return document.querySelector('#active-pane')?.dataset.chatSurface === 'prompt'"
        ):
            raise AssertionError("expected Aether's active local command prompt")
        driver.type("#ime-input", command + "\ue007")
    else:
        session.command(
            "xdotool",
            "mousemove",
            "--window",
            session.windows[app],
            "850",
            "760",
            "click",
            "1",
        )
        session.command(
            "xdotool",
            "type",
            "--clearmodifiers",
            "--delay",
            "12",
            "--",
            command,
            timeout=12,
        )
        session.command("xdotool", "key", "--clearmodifiers", "Return")


def run(args):
    app = args.app
    session = NativeSession(
        SimpleNamespace(
            host=[(app, args.binary)],
            wm=args.wm,
            daemon=args.daemon,
            shell=args.shell,
            renderer="cairo",
            compositor="glx",
            screen="1600x1100",
            frame_sync=True,
            task_canvas=False,
            performance_run=True,
            family=app == "aether",
            aether_fixtures=args.aether_fixtures,
        )
    )
    report = {
        "app": app,
        "passed": False,
        "scope": __doc__,
        "command_trials": [],
        "badge_checks": [],
        "binary_sha256": session.binary_hashes,
    }
    print(session.root, flush=True)
    journal = session.root / "state/jsh/executions.jsonl"
    try:
        session.start_display()
        session.launch_host(
            0, place_window=None if app == "aether" else session.place_pair
        )
        session.daemon = session.launch(
            "daemon",
            [str(session.binaries["jcompaniond"]), str(session.root / "profile")],
        )
        if not session.wait_for(app, seconds=20):
            raise AssertionError("No visible native resident")
        owner = session.journal()["possible_body"]["host_id"]

        def capture(label, expected, finished_at_ms=None):
            before = time.time_ns() // 1_000_000
            sample = session.capture(label)
            after = time.time_ns() // 1_000_000
            sample["capture_interval_ms"] = [before, after]
            sample["badge"] = verify_badge(
                session.root / sample["screenshot"],
                app,
                sample["window_geometries"][app],
                sample["visible_body_windows"] == [app],
                expected,
            )
            # Record before asserting. A stale, malformed or late frame is
            # evidence of a failed check and is never replaced by a later PNG.
            report["badge_checks"].append(sample)
            state = sample["journal"]
            assert (
                state["phase"] == "active"
                and state["possible_body"]["host_id"] == owner
            )
            assert sample["visible_body_windows"] == [app], label
            if expected == "success":
                assert finished_at_ms is not None
                assert (
                    finished_at_ms + 450 <= before <= after < finished_at_ms + 1200
                ), ("Success capture missed its settled celebration window", sample)
            assert sample["badge"]["matched"], (label, sample["badge"])
            return sample

        capture("idle", "idle")
        for name, code in [("failure", 7), ("success", 0)]:
            command = f"/bin/sh -c 'echo EVA_{name}_BEGIN; sleep 7; echo EVA_{name}_END; exit {code}'"
            send(session, app, command)
            started = receipt(journal, command, "start")
            assert not started.get("command_truncated")
            time.sleep(3.6)
            running = capture(name + "-running", "running")
            observed_ms = time.time_ns() // 1_000_000
            finished = receipt(journal, command, "finish", started["id"])
            assert finished["exit_code"] == code
            assert started["started_at_ms"] < observed_ms < finished["ended_at_ms"]
            # Target a settled compositor frame within the 1.2-second
            # success hold. There is one capture, with strict time checks.
            settle_at = finished["ended_at_ms"] / 1000 + 0.65
            time.sleep(max(0, settle_at - time.time()))
            result = capture(name + "-finished", name, finished["ended_at_ms"])
            report["command_trials"].append(
                {
                    "execution_id": started["id"],
                    "exit": code,
                    "started_at_ms": started["started_at_ms"],
                    "running_at_ms": observed_ms,
                    "ended_at_ms": finished["ended_at_ms"],
                    "running": running,
                    "result": result,
                }
            )
            time.sleep(1.5)
        report["passed"] = True
    finally:
        session.close()
        (session.root / "jsh-resident.json").write_text(
            json.dumps(report, indent=2) + "\n"
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=["aether", "ember", "frost"], required=True)
    for key in ("daemon", "binary", "wm", "shell"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument(
        "--aether-fixtures",
        type=Path,
        default=Path(__file__).resolve().parents[2]
        / "aether/scripts/test-two-local-webkit.py",
    )
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    run(args)
