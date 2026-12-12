#!/usr/bin/env python3
"""Verify actual GTK resident labels against foreground Bash command exits.

Uses a private Xvfb, D-Bus, JWM and profile. Only the terminal's real shell
integration reports outcomes. No task injection or provider setup is used.
"""

import argparse
import json
import os
import shlex
import sys
import time
from pathlib import Path
from types import SimpleNamespace

from native_windows import SESSION, NativeSession, sha


def run(args):
    support = (
        Path(__file__).resolve().parents[2] / "jterm_core/crates/jterm_gtk_view/tests"
    )
    sys.path.insert(0, str(support))
    from native import Atspi, application_nodes, start_accessibility, wait_for

    app = args.app
    session = NativeSession(
        SimpleNamespace(
            host=[(app, args.binary)],
            wm=args.wm,
            daemon=args.daemon,
            shell=None,
            renderer="cairo",
            compositor="glx",
            screen="1400x1000",
            frame_sync=True,
            task_canvas=False,
            performance_run=True,
            anvil_rail_palette=True,
        )
    )
    report = {
        "passed": False,
        "app": app,
        "roles": [],
        "binary_sha256": session.binary_hashes,
        "shell_integration": not args.unmarked,
    }
    print(session.root, flush=True)
    try:
        config = session.root / "config" / app / "config.toml"
        config.write_text(
            config.read_text().replace('shell = "/bin/sh"', 'shell = "/bin/bash"')
            + 'terminal_mode = "block"\n'
        )
        if not args.unmarked:
            integration = args.integration.resolve(strict=True)
            report["integration_sha256"] = sha(integration)
            (session.root / "user/.bashrc").write_text(
                f"source {shlex.quote(str(integration))}\n"
            )
        for key in ("BASH_ENV", "AT_SPI_BUS_ADDRESS"):
            session.env.pop(key, None)
        session.env.update(
            GTK_A11Y="atspi",
            GDK_SCALE="1",
            GDK_DPI_SCALE="1",
            GTK_IM_MODULE="simple",
            PATH=f"{session.root}/bin:/usr/bin:/bin",
            SHELL="/bin/bash",
            LANG="C.UTF-8",
        )
        session.start_display()
        session.launch(
            "atspi",
            ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"],
        )
        os.environ.update(
            DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"],
            DISPLAY=session.env["DISPLAY"],
        )
        wait_for("private accessibility bus", lambda: start_accessibility() or True)
        session.env["AT_SPI_BUS_ADDRESS"] = os.environ["AT_SPI_BUS_ADDRESS"]
        session.daemon = session.launch(
            "daemon",
            [str(session.binaries["jcompaniond"]), str(session.root / "profile")],
        )
        wait_for("coordinator socket", (session.root / "eva.sock").is_socket)
        session.launch_host(0)
        pid = session.window_pids[app]
        window = session.windows[app]
        assert int(session.command("xdotool", "getwindowpid", window).stdout) == pid
        assert Path(f"/proc/{pid}/exe").samefile(session.binaries[app])
        wait_for(
            "initial residence",
            lambda: (session.journal() or {}).get("phase") == "active",
        )

        def current_label():
            for node in application_nodes(pid):
                name = node.get_name() or ""
                # The menu tooltip also names the pose. Require the actual
                # visible GTK body and retain its allocation for motion checks.
                prefix = "Eva · 经典猫团子 · "
                if (
                    name.startswith(prefix)
                    and node.get_role() == Atspi.Role.LABEL
                    and node.get_state_set().contains(Atspi.StateType.SHOWING)
                ):
                    box = Atspi.Component.get_extents(
                        node.get_component_iface(), Atspi.CoordType.WINDOW
                    )
                    if box.width > 0 and box.height > 0:
                        return name[len(prefix) :], [
                            box.x,
                            box.y,
                            box.width,
                            box.height,
                        ]
            return None

        def capture(event, expected=None):
            def matching():
                current = current_label()
                if current is None:
                    return None
                label, _ = current
                if args.unmarked or expected is None:
                    if label and any(
                        word in label
                        for word in (
                            "任务运行中",
                            "任务失败",
                            "任务已成功",
                            "等待你审阅",
                        )
                    ):
                        raise AssertionError(f"unexpected status for {event}: {label}")
                    return current
                return current if label == expected else None

            label, bounds = wait_for(event, matching)
            state = session.journal()
            assert state["phase"] == "active"
            assert state["possible_body"]["host_id"].startswith(app + "-")
            path = session.root / (event + ".png")
            session.command("import", "-window", "root", str(path))
            report["roles"].append(
                {
                    "event": event,
                    "label": label,
                    "body_bounds": bounds,
                    "screenshot": path.name,
                    "sha256": sha(path),
                    "epoch": state["possible_body"]["epoch"],
                }
            )

        capture("initial")
        for name, exit_code in [("trial-failure", 7), ("trial-success", 0)]:
            start, end = (
                session.root / (name + suffix) for suffix in (".start", ".end")
            )
            script = session.root / "bin" / name
            script.write_text(
                f"#!/bin/sh\necho started >> {shlex.quote(str(start))}\n"
                f"sleep 7\necho done >> {shlex.quote(str(end))}\nexit {exit_code}\n"
            )
            script.chmod(0o700)
            session.focus(app)
            session.command(
                "xdotool", "type", "--clearmodifiers", "--delay", "15", "--", name
            )
            session.command("xdotool", "key", "--clearmodifiers", "Return")
            wait_for("foreground command start", start.is_file)
            # Let the native typing guard finish before checking the body.
            time.sleep(3.5)
            capture(name + "-running", "任务运行中")
            assert not end.exists(), "running observation came after the real command"
            wait_for("foreground command end", end.is_file)
            time.sleep(0.25)
            capture(name + "-exit", "任务失败" if exit_code else "任务已成功")
            time.sleep(2)
            capture(name + "-settled", "任务失败" if exit_code else None)
            assert start.read_text() == "started\n" and end.read_text() == "done\n"
        report["passed"] = True
    finally:
        session.close()
        (session.root / "resident.json").write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + "\n"
        )
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, choices=["anvil", "forge"])
    for field in ("binary", "wm", "daemon"):
        parser.add_argument("--" + field, required=True, type=Path)
    parser.add_argument("--integration", type=Path)
    parser.add_argument(
        "--unmarked", action="store_true", help="Check the unintegrated Bash fallback"
    )
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    if args.integration is None:
        args.integration = (
            Path(__file__).resolve().parents[2]
            / args.app
            / "scripts/shell-integration"
            / (args.app + ".bash")
        )
    run(args)
