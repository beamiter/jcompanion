#!/usr/bin/env python3
"""Reopen a persisted Eva draft across a real GUI crash on the four Rust terminals."""
import argparse
import contextlib
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import subprocess
import sys
import time
from types import SimpleNamespace

TITLE = "EvaRestart"
START = "Start Claude"
DRAWER = "Task overview and filters"


def wait_for(label, read, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = read()
        if result:
            return result
        time.sleep(.1)
    raise RuntimeError(f"Timed out waiting for {label}")


def screenshot(session, label, window):
    image = session.root / f"{label}.png"
    session.command("import", "-window", window, str(image))
    return image


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def process_identity(session, instance):
    child = session.host_processes[instance]
    process = Path(f"/proc/{child.pid}")
    binary = session.binaries[session.args.host[0][0]]
    if not (process / "exe").samefile(binary):
        raise RuntimeError("Opened native window does not belong to the candidate executable")
    fields = (process / "stat").read_text().rsplit(") ", 1)[1].split()
    return {"pid": child.pid, "start_ticks": int(fields[19]), "xid": session.windows[instance]}


def configure_candidate(args):
    candidate_path = args.candidate.resolve(strict=True)
    gate_path = Path(__file__).resolve().parents[2] / "jterm_core/scripts/terminal-family-eva-candidate.py"
    gate = runpy.run_path(str(gate_path))
    manifest = gate["load_candidate"](candidate_path)
    targets = (("binary", args.app, "production"), ("workspace", "jterm-sessiond", "production"),
               ("daemon", "jcompaniond", "fixture"), ("wm", "jwm", "production"))
    receipts, expected = {}, {}
    for option, name, variant in targets:
        verified = gate["verify_build"](candidate_path, name, manifest, variant)
        if verified["result"] != "passed" or verified.get("action") != "build":
            raise ValueError(f"{name}/{variant} requires a verified build: {verified.get('reason', 'no executable')}")
        archive = verified["binaries"][name]
        setattr(args, option, candidate_path / archive["path"])
        expected[name] = archive["sha256"]
        receipts[name] = {"variant": variant, **verified["receipt"]}
        if name == args.app:
            cargo_receipt = json.loads((candidate_path / verified["cargo_receipt"]["path"]).read_text())
            receipts[name]["resolved_features"] = cargo_receipt["resolved_features"]
            receipts[name]["local_core_sha256"] = verified["core_sha256"]
    args.candidate_record = {"candidate_sha256": manifest["candidate_sha256"],
                             "validator_sha256": digest(gate_path), "build_receipts": receipts}
    args.expected_binary_sha256 = expected


def match_words(rows, label, prefer_right=True, *, x_bounds=None):
    def normalize(word):
        return "".join(char.casefold() for char in word if char.isalnum())

    words = [normalize(word) for word in label.split()]
    lines = {}
    for row in rows:
        if row["level"] == "5" and normalize(row["text"]):
            key = (row["block_num"], row["par_num"], row["line_num"])
            lines.setdefault(key, []).append(row)
    points = []
    for line in lines.values():
        for start in range(len(line) - len(words) + 1):
            span = line[start:start + len(words)]
            if [normalize(row["text"]) for row in span] == words:
                left = min(int(row["left"]) for row in span)
                top = min(int(row["top"]) for row in span)
                right = max(int(row["left"]) + int(row["width"]) for row in span)
                bottom = max(int(row["top"]) + int(row["height"]) for row in span)
                point = ((left + right) // 2, (top + bottom) // 2)
                if x_bounds is None or x_bounds[0] <= point[0] < x_bounds[1]:
                    points.append(point)
    return (max if prefer_right else min)(points, default=None)


def task_row_point(rows, label, app, width, scale):
    """Select a task title only in that host's actual private-default panel."""
    bounds = None
    if app == "ember":
        bounds = (0, width * scale // 4)
    elif app == "frost":
        # NativeSession opens 1400px windows with an unmodified inspector
        # width. Frost's production glass profile places its 288px Tasks
        # inspector against the right edge; its left navigation has shell
        # tabs, not task rows. A narrower window uses a different drawer.
        if width < 1180:
            raise RuntimeError("Frost task-row fixture requires its docked inspector")
        bounds = ((width - 288) * scale, width * scale)
    return match_words(rows, label, app != "ember", x_bounds=bounds)


def accessible_controls(session):
    support = Path(__file__).resolve().parents[2] / "jterm_core/crates/jterm_gtk_view/tests"
    sys.path.insert(0, str(support))
    from native import Atspi, application_nodes, start_accessibility, wait_for as wait_for_accessibility

    os.environ.update(DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"],
                      DISPLAY=session.env["DISPLAY"])
    os.environ.pop("AT_SPI_BUS_ADDRESS", None)
    session.launch("atspi", ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"])
    wait_for_accessibility("private accessibility bus", lambda: start_accessibility() or True)
    session.env.update(AT_SPI_BUS_ADDRESS=os.environ["AT_SPI_BUS_ADDRESS"], GTK_A11Y="atspi")
    dashboard = {}

    def find(pid, label):
        points = []
        for node in application_nodes(pid):
            state = node.get_state_set()
            name = node.get_name() or ""
            if not state.contains(Atspi.StateType.SHOWING):
                continue
            if not (name == label or name.startswith(label + " ")):
                continue
            if not state.contains(Atspi.StateType.SENSITIVE):
                continue
            if label == START:
                if node.get_role() != Atspi.Role.PUSH_BUTTON:
                    continue
                action = node.get_action_iface()
                if action is not None:
                    return lambda: Atspi.Action.do_action(action, 0)
                continue
            component = node.get_component_iface()
            if component is None:
                continue
            rectangle = Atspi.Component.get_extents(component, Atspi.CoordType.SCREEN)
            if rectangle.width <= 0 or rectangle.height <= 0:
                continue
            if label == TITLE and rectangle.x < dashboard.get(pid, 0):
                continue
            if label == DRAWER:
                dashboard[pid] = rectangle.x - 10
            points.append((rectangle.x + min(25, rectangle.width // 2), rectangle.y + rectangle.height // 2))
        if not points:
            return None
        # The GTK workspace navigation also shows the task. Select the real
        # row in the dashboard itself when it is available to the right.
        x, y = max(points)
        return lambda: session.command("xdotool", "mousemove", str(x), str(y), "click", "1")

    return find


def open_tasks(session, instance, find_control, ocr):
    session.focus(instance)
    window, pid = session.windows[instance], session.host_processes[instance].pid
    app = session.args.host[0][0]
    # Ember's new private window already shows the workspace navigation. Both
    # its Sessions and Tasks views include saved tasks. An unconditional toggle
    # would hide it after the previous GUI persisted sidebar_view="tasks".
    if app != "ember":
        session.command("xdotool", "key", "--clearmodifiers", "ctrl+alt+shift+t")

    def find(label):
        if ocr is None or (find_control is not None and label == START):
            return find_control(pid, label)
        from PIL import Image, ImageOps

        image = screenshot(session, "current", window)
        pixels = session.root / "ocr.png"
        mode, scale = ("6", 1) if label == START and app == "frost" else ("11", 2)
        with Image.open(image) as source:
            gray = ImageOps.grayscale(source)
            source_width = source.width
            if scale != 1:
                gray = ImageOps.autocontrast(ImageOps.invert(gray))
            gray.resize((source.width * scale, source.height * scale)).save(pixels)
        output = session.command(str(ocr), str(pixels), "stdout", "--psm", mode,
                                 "-c", "tessedit_create_tsv=1").stdout
        rows = csv.DictReader(io.StringIO(output), delimiter="\t")
        point = (task_row_point(rows, label, app, source_width, scale) if label == TITLE
                 else match_words(rows, label))
        if point:
            return lambda: session.command(
                "xdotool", "mousemove", "--window", window, *(str(term // scale) for term in point), "click", "1")
        return None

    if app in {"anvil", "forge"}:
        if not find("Search syntax"):
            wait_for("native task overview", lambda: find(DRAWER))()
        wait_for("expanded task overview", lambda: find("Search syntax"))
    wait_for("visible exact draft row", lambda: find(TITLE))()
    return wait_for("explicit Start Claude on the selected draft", lambda: find(START))


def arrange_provider(session):
    launch = session.root / "bin" / "claude"
    profile = session.root / "claude-fixture"
    profile.mkdir(mode=0o700)
    launch.write_text("""#!/usr/bin/python3
import json, os, sys, time
from pathlib import Path
if '--version' in sys.argv:
    print('fixture Claude 1.0')
    sys.exit(0)
profile = Path(os.environ['CLAUDE_CONFIG_DIR'])
session = sys.argv[sys.argv.index('--session-id') + 1]
with (profile / 'launches').open('a') as receipt:
    receipt.write(json.dumps({'pid': os.getpid(), 'cwd': os.getcwd()}) + '\\n')
print(json.dumps({'type': 'system', 'subtype': 'init', 'session_id': session}), flush=True)
deadline = time.monotonic() + 45
while not (profile / 'release').exists() and time.monotonic() < deadline:
    time.sleep(.05)
print(json.dumps({'type': 'result', 'subtype': 'success', 'is_error': False, 'result': 'Local fixture'}), flush=True)
""")
    launch.chmod(0o700)
    session.env.update(PATH=f"{launch.parent}:{os.defpath}", CLAUDE_CONFIG_DIR=str(profile))
    for key in list(session.env):
        if key.startswith("ANTHROPIC_") or key in {"CLAUDE_CODE_OAUTH_TOKEN", "KIMI_API_KEY"}:
            session.env.pop(key)
    return profile


def run(args):
    from native_eva_attention import prepare_draft, workspace_call
    from native_windows import NativeSession

    runtime = Path(f"/run/user/{os.getuid()}")
    if not runtime.is_dir():
        raise RuntimeError("Run the native fixture from a Linux user session with a private runtime directory")
    os.environ.setdefault("EVA_NATIVE_ARCHIVE_DIR", str(runtime))
    session = NativeSession(SimpleNamespace(
        host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=args.shell,
        renderer="cairo", compositor="glx", screen="1600x1050",
        frame_sync=True, task_canvas=False, performance_run=True,
    ))
    report = {"schema": 1, "app": args.app, "result": "failed", "binary_sha256": session.binary_hashes,
              "driver_sha256": digest(Path(__file__)),
              "scope": "True GUI crash and hosted draft reopen. Typed Workspace seeded synthetic Eva provenance.",
              "root": str(session.root)}
    if args.candidate is not None:
        report.update(args.candidate_record)
    if args.ocr is not None:
        report["ocr_sha256"] = digest(args.ocr)
    active = "original"
    profile = None
    try:
        profile = arrange_provider(session)
        settings = session.root / "config" / args.app / "config.toml"
        with settings.open("a") as config:
            config.write("ai_enabled = true\nai_share_command_context = true\n")
            if args.app in {"anvil", "forge"}:
                config.write("agent_tasks_enabled = true\n")
        workspace = session.root / "workspace-state"
        server = session.root / "bin" / "jterm-sessiond"
        shutil.copyfile(args.workspace, server)
        server.chmod(0o700)
        session.binary_hashes["jterm-sessiond"] = digest(server)
        if args.candidate is not None and any(
            session.binary_hashes.get(name) != expected
            for name, expected in args.expected_binary_sha256.items()
        ):
            raise RuntimeError("A private executable did not match its verified candidate receipt")
        session.start_display()
        find_control = accessible_controls(session) if args.app in {"anvil", "forge"} else None
        session.launch("workspace", [str(server), "--jterm-session-host"])
        wait_for("private workspace socket", lambda: (workspace / "run/host.sock").is_socket())
        session.daemon = session.launch("daemon", [str(session.binaries["jcompaniond"]), str(session.root / "profile")])
        session.launch_host(0, instance=active)

        _, request = prepare_draft(session, args.app)
        draft = request["SaveNativeDraft"]["draft"]
        draft["source_profile"] = str(profile)
        draft["task"]["title"] = TITLE
        binding = {"operation_id": "op-" + "e" * 32, "origin_host_id": f"{args.app}-fixture",
                   "project_id": None, "origin_revision": 1}
        draft["task"]["eva_handoff"] = binding
        saved = workspace_call(workspace, {"SaveEvaDraft": {"draft": draft}})["Native"]
        before = saved["snapshot"]
        assert saved["control"] is None and before["task"]["status"] == "created"
        assert not before["live"] and not before["ownership_locked"]

        open_tasks(session, active, find_control, args.ocr)
        screenshot(session, "draft-before-crash", session.windows[active])
        report["original_gui"] = process_identity(session, active)
        original = session.host_processes[active]
        old_window = session.windows[active]
        original.kill()
        assert original.wait(timeout=10) == -signal.SIGKILL
        wait_for("removed native window", lambda: session.command(
            "xprop", "-id", old_window, "_NET_WM_PID", check=False).returncode != 0)
        assert not (profile / "launches").exists(), "The original GUI launched a provider on draft selection"

        active = "reopened"
        session.launch_host(0, instance=active)
        replacement = session.host_processes[active]
        assert replacement.pid != original.pid
        report["reopened_gui"] = process_identity(session, active)
        start = open_tasks(session, active, find_control, args.ocr)
        screenshot(session, "same-draft-after-crash", session.windows[active])

        def inspect():
            return workspace_call(workspace, {"InspectNative": {"id": before["id"]}})["Native"]["snapshot"]

        def running():
            row = inspect()
            return row if row["live"] else None

        after = inspect()
        assert after["id"] == before["id"] and after["incarnation"] == before["incarnation"]
        assert after["task"] == before["task"] and not after["ownership_locked"]
        assert not (profile / "launches").exists(), "Restarting the GUI launched a provider without permission"
        if start() is False:
            raise RuntimeError("GTK did not accept the explicit Start button action")
        wait_for("one fixture provider invocation", lambda: (profile / "launches").is_file())
        live = wait_for("the same worktree task becomes active", running)
        launches = (profile / "launches").read_text().splitlines()
        assert len(launches) == 1 and json.loads(launches[0])["cwd"] == before["task"]["worktree_path"]
        assert live["task"]["id"] == before["task"]["id"] and live["task"]["eva_handoff"] == binding
        screenshot(session, "same-task-started-once", session.windows[active])
        report["workspace_receipts"] = {
            stage: {"workspace_id": row["id"], "incarnation": row["incarnation"],
                    "sequence": row["sequence"], "status": row["task"]["status"], "live": row["live"],
                    "task_id": row["task"]["id"], "eva_handoff": row["task"]["eva_handoff"]}
            for stage, row in (("saved", before), ("reopened", after), ("started", live))
        }
        report["provider_fixture_receipt"] = json.loads(launches[0])
        report.update(result="passed", original_pid=original.pid, replacement_pid=replacement.pid,
                      task_id=before["task"]["id"], operation_id=binding["operation_id"],
                      incarnation=after["incarnation"], native_start_invocations=len(launches))
    except Exception as error:
        report["error"] = str(error)
        if active in session.windows:
            try:
                screenshot(session, "failed", session.windows[active])
            except (RuntimeError, subprocess.SubprocessError):
                pass
    finally:
        if profile is not None:
            (profile / "release").touch()
        try:
            session.close()
        except subprocess.TimeoutExpired as error:
            report["fixture_cleanup_error"] = str(error)
            for child in session.processes:
                if child.poll() is None:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(child.pid, signal.SIGKILL)
        evidence = [session.root / (label + ".png") for label in (
            "draft-before-crash", "same-draft-after-crash", "same-task-started-once", "failed",
        )]
        evidence = [image for image in evidence if image.is_file()]
        report["screenshots"] = {image.name: digest(image) for image in evidence}
        archive = args.evidence_dir or session.root
        if args.evidence_dir:
            archive.mkdir(parents=True, exist_ok=False, mode=0o700)
            for image in evidence:
                shutil.copyfile(image, archive / image.name)
        path = archive / "native-eva-task-restart.json"
        path.write_text(json.dumps(report, indent=2) + "\n")
        if args.evidence_dir:
            sums = {**report["screenshots"], path.name: digest(path)}
            (archive / "SHA256SUMS").write_text("".join(f"{value}  {name}\n" for name, value in sorted(sums.items())))
        if "fixture_cleanup_error" not in report:
            shutil.rmtree(session.root / "bin")
    print(json.dumps({"result": report["result"], "report": str(path), "error": report.get("error")}))
    return int(report["result"] != "passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=("anvil", "forge", "ember", "frost"), required=True)
    for item in ("binary", "workspace", "daemon", "wm"):
        parser.add_argument("--" + item, type=Path)
    parser.add_argument("--candidate", type=Path, help="Use exact executable receipts from a frozen Eva candidate")
    parser.add_argument("--evidence-dir", type=Path, help="Retain the report and native screenshots in this new directory")
    parser.add_argument("--shell", type=Path)
    parser.add_argument("--ocr", type=Path, help="Tesseract executable for native pixels")
    args = parser.parse_args()
    if args.evidence_dir is not None and (args.evidence_dir.exists() or args.evidence_dir.is_symlink()):
        parser.error("--evidence-dir is already occupied")
    provided = [args.binary, args.workspace, args.daemon, args.wm]
    if args.candidate is not None:
        if any(provided) or args.evidence_dir is None:
            parser.error("--candidate requires --evidence-dir and selects all four binaries from verified receipts")
        try:
            configure_candidate(args)
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
            parser.error(str(error))
    elif not all(provided):
        parser.error("provide --candidate, or all of --binary, --workspace, --daemon and --wm")
    if args.app in {"ember", "frost"} and args.ocr is None:
        parser.error("Ember and Frost require --ocr to locate actual visible controls")
    return run(args)


if __name__ == "__main__":
    raise SystemExit(main())
