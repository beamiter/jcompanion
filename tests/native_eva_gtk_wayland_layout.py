#!/usr/bin/env python3
"""Check GTK work-card allocation at real Wayland scales and virtual outputs."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from types import SimpleNamespace

from native_windows import NativeSession, SESSION, sha


def find_container(node, pid, output=None):
    if node["type"] == "output":
        output = node["name"]
    if node.get("pid") == pid and node.get("shell") == "xdg_shell":
        return node, output
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        if match := find_container(child, pid, output):
            return match
    return None


def shell_terminal(pid):
    pending = [pid]
    shell = Path("/bin/sh").resolve()
    while pending:
        process = Path("/proc", str(pending.pop()))
        try:
            if (process / "exe").readlink() == shell:
                terminal = (process / "fd/0").readlink()
                if terminal.parent == Path("/dev/pts") and terminal.name.isdecimal():
                    return terminal
            for thread in (process / "task").iterdir():
                pending.extend(map(int, (thread / "children").read_text().split()))
        except FileNotFoundError:
            continue
    return None


def compositor_identity(process, executable):
    path = Path("/proc", str(process.pid))
    if not os.path.samefile(path / "exe", executable):
        raise RuntimeError("the private Wayland compositor executable changed")
    ticks = int((path / "stat").read_text().rsplit(") ", 1)[1].split()[19])
    return {"pid": process.pid, "start_ticks": ticks, "executable_sha256": sha(path / "exe")}


def run(args):
    support = Path(__file__).resolve().parents[2] / "jterm_core/crates/jterm_gtk_view/tests"
    sys.path.insert(0, str(support))
    sys.dont_write_bytecode = True
    from native import Atspi, application_nodes, first_named, start_accessibility, wait_for

    session = NativeSession(SimpleNamespace(
        host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=None,
        renderer="cairo", compositor="glx", screen="1840x1100", frame_sync=True,
        task_canvas=False, performance_run=True,
    ))
    report = {"app": args.app, "result": "failed",
              "binary_sha256": {name: session.binary_hashes[name] for name in (args.app, "jcompaniond")},
              "root": str(session.root), "native_backend": "Wayland", "compositor": "sway", "widths": {}, "moves": []}
    try:
        session.start_display()
        session.launch("atspi", ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"])
        os.environ.pop("AT_SPI_BUS_ADDRESS", None)
        os.environ.update(DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"],
                          DISPLAY=session.env["DISPLAY"])
        wait_for("private accessibility bus", lambda: start_accessibility() or True)
        session.env["AT_SPI_BUS_ADDRESS"] = os.environ["AT_SPI_BUS_ADDRESS"]
        session.env["EVA_COMPANION_DESKTOP_EXE"] = str(session.binaries["jwm"])

        config = session.root / "wayland.conf"
        pixel_width = int(1840 * args.scale)
        pixel_height = int(1100 * args.scale)
        config.write_text(
            f"xwayland disable\noutput HEADLESS-1 resolution {pixel_width}x{pixel_height} scale {args.scale} position 0,0\n"
            "output HEADLESS-2 resolution 1840x1100 scale 1 position 1840,0\n"
            "seat seat0 fallback true\ndefault_border none\nfocus_follows_mouse no\n"
        )
        layer = dict(session.env, WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="2",
                     WLR_RENDERER="pixman", WLR_LIBINPUT_NO_DEVICES="1")
        if args.compositor_libraries:
            layer["LD_LIBRARY_PATH"] = str(args.compositor_libraries)
        with (session.root / "wayland.log").open("wb") as output:
            compositor = subprocess.Popen([str(args.sway), "--unsupported-gpu", "-c", str(config)],
                                          stdout=output, stderr=output, env=layer, start_new_session=True)
        session.processes.append(compositor)

        def socket_pattern(pattern):
            if compositor.poll() is not None:
                raise RuntimeError("private Wayland compositor exited; see wayland.log")
            return next((path for path in session.root.glob(pattern) if path.is_socket()), None)

        wayland = wait_for("Wayland socket", lambda: socket_pattern("wayland-*"))
        ipc = wait_for("Wayland compositor IPC", lambda: socket_pattern("sway-ipc.*.sock"))
        identity = compositor_identity(compositor, args.sway)
        report["compositor_identity"] = identity
        report["binary_sha256"]["sway"] = identity["executable_sha256"]
        report["display"] = {"name": wayland.name, "ipc_socket": ipc.name, "client_shell": "xdg_shell"}

        def wm(*command):
            return json.loads(subprocess.check_output([str(args.swaymsg), "-s", str(ipc), *command],
                                                      env=layer, timeout=5, text=True))

        def control(*command):
            assert all(status["success"] for status in wm(*command)), command

        outputs = [row for row in wm("-t", "get_outputs") if row["active"]]
        scales = {row["name"]: row["scale"] for row in outputs}
        assert scales == {"HEADLESS-1": args.scale, "HEADLESS-2": 1.0}, scales
        report["output_scales"] = scales
        report["output_details"] = [{key: row[key] for key in ("name", "scale", "rect", "current_mode")}
                                    for row in outputs]
        session.env.pop("GDK_SCALE", None)
        session.env.pop("GDK_DPI_SCALE", None)
        session.env.pop("WAYLAND_SOCKET", None)
        session.env.update(GDK_BACKEND="wayland", WAYLAND_DISPLAY=wayland.name, GTK_A11Y="atspi")
        session.daemon = session.launch("daemon", [str(session.binaries["jcompaniond"]), str(session.root / "profile")])
        application = session.launch(args.app, [str(session.binaries[args.app]), "--no-restore", "--mode", "block"])
        pid = application.pid

        def window():
            return find_container(wm("-t", "get_tree"), pid)

        wait_for("native GTK Wayland surface", window)
        control(f"[pid={pid}] floating enable, move container to output HEADLESS-1, focus")
        terminal = wait_for("foreground app's real PTY", lambda: shell_terminal(pid))

        def pty_size():
            rows, columns = map(int, session.command("stty", "-F", str(terminal), "size").stdout.split())
            return {"columns": columns, "rows": rows}

        def title(name):
            return first_named(pid, name)

        def client_width():
            for node in application_nodes(pid):
                if node.get_role() == Atspi.Role.FRAME and node.get_state_set().contains(Atspi.StateType.SHOWING):
                    return Atspi.Component.get_extents(node.get_component_iface(), Atspi.CoordType.WINDOW).width
            return None

        def action(name):
            item = wait_for(name, lambda: title(name))
            assert Atspi.Action.do_action(item.get_action_iface(), 0), name

        def capture(output, label):
            if args.grim is None:
                return {}
            path = session.root / f"{label}.png"
            session.command(str(args.grim), "-o", output, str(path))
            return {"screenshot": str(path), "screenshot_sha256": sha(path)}

        def check_size(width):
            next_resize = 0.

            def configured():
                nonlocal next_resize
                current = window()
                if current and current[0]["rect"]["width"] == width:
                    client = client_width()
                    if client == width:
                        return current[0], current[1], client
                now = time.monotonic()
                if now >= next_resize:
                    # Initial floating placement can supersede an early resize.
                    # Repeat only until both native sides acknowledge the target.
                    control(f"[pid={pid}] resize set width {width} px height 950 px")
                    next_resize = now + .5
                return None

            try:
                observed, output, client = wait_for(f"actual {width} logical pixel window", configured)
            except RuntimeError:
                current = window()
                return {"result": "failed", "observed_compositor_width": current[0]["rect"]["width"] if current else None,
                        "observed_client_width": client_width()}
            time.sleep(.5)
            before = pty_size()
            action("Eva")
            editor = wait_for("visible message editor", lambda: title("Message Eva"))
            time.sleep(1)
            extent = Atspi.Component.get_extents(editor.get_component_iface(), Atspi.CoordType.WINDOW)
            after = pty_size()
            if max(width // 2, width - 430) <= extent.x < width and 0 < extent.width < width // 2:
                layout = "side"
                matches = 80 <= after["columns"] < before["columns"]
            else:
                layout = "full"
                matches = 0 <= extent.x < width // 6 and extent.width > 0 and before == after
            picture = capture(output, f"logical-width-{width}")
            action("Close Eva")
            wait_for("work card closed", lambda: title("Message Eva") is None)
            def restored_grid():
                grid = pty_size()
                return grid if grid == before else None

            restored = wait_for("same PTY grid restored", restored_grid)
            return {"result": "passed" if matches else "failed", "output": output,
                    "observed_width": observed["rect"]["width"], "layout": layout,
                    "observed_client_width": client, "observed_compositor_width": observed["rect"]["width"],
                    "editor_x": extent.x, "editor_width": extent.width, "before": before, "after": after,
                    "restored": restored, **picture}

        # Begin with a resize that both the compositor and the client can
        # acknowledge from their initial floating geometry. Narrow through
        # the chrome's existing breakpoints before measuring the wide dock.
        for width in (1280, 720, 500, 360, 1710):
            report["widths"][str(width)] = check_size(width)
        action("Eva")
        wait_for("work card visible before output move", lambda: title("Message Eva"))
        original, original_output = wait_for("initial output for Wayland round trip", window)
        assert original_output == "HEADLESS-1"
        report["original_container_id"] = original["id"]
        for output in ("HEADLESS-2", "HEADLESS-1"):
            control(f"[pid={pid}] move container to output {output}, focus")
            def same_container():
                current = window()
                if current and current[0]["id"] == original["id"] and current[1] == output and title("Message Eva"):
                    return current[0]

            observed = wait_for(f"same native Wayland window on {output}", same_container)
            assert shell_terminal(pid) == terminal
            report["moves"].append({"output": output, "scale": scales[output], "same_host_and_pty": True,
                                     "container_id": observed["id"], **capture(output, f"moved-to-{output}")})
        if all(row["result"] == "passed" for row in report["widths"].values()):
            if compositor_identity(compositor, args.sway) != identity:
                raise RuntimeError("the native Wayland compositor changed during the probe")
            report["result"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        session.close()
        for binary in session.binaries.values():
            binary.unlink(missing_ok=True)
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return 0 if report["result"] == "passed" else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=("anvil", "forge"), required=True)
    for field in ("binary", "wm", "daemon", "report", "sway", "swaymsg"):
        parser.add_argument("--" + field, type=Path, required=True)
    parser.add_argument("--scale", type=float, choices=(1.0, 1.5, 2.0), default=1.5)
    parser.add_argument("--compositor-libraries", type=Path)
    parser.add_argument("--grim", type=Path, help="capture each physical Wayland output with the selected logical geometry")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    sys.exit(run(args))
