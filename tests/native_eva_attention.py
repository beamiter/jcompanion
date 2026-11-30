#!/usr/bin/env python3
"""Exercise native GTK Eva task attention against a real private workspace host."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import time
from types import SimpleNamespace
import uuid

from native_windows import NativeSession, SESSION


def workspace_call(state, command):
    request = {"Command": {"version": 2, "command": command}}
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(str(state / "run/host.sock"))
        client.sendall(json.dumps(request).encode() + b"\n")
        with client.makefile("rb") as stream:
            response = json.loads(stream.readline(4 * 1024 * 1024))["Reply"]
            if "Ok" not in response:
                raise RuntimeError(f"Workspace fixture request failed: {response}")
            return response["Ok"]


def prepare_draft(session, app, suffix=""):
    repo = session.root / ("repo" + suffix)
    worktree = session.root / "managed" / ("draft" + suffix)
    repo.mkdir(mode=0o700)
    worktree.parent.mkdir(mode=0o700, exist_ok=True)

    def git(*args):
        result = session.command("git", "-C", str(repo), *args)
        return result.stdout.strip()

    git("init", "--quiet")
    (repo / "fixture.txt").write_text("A saved task awaiting deliberate start.\n")
    git("add", "fixture.txt")
    git("-c", "user.name=Eva Fixture", "-c", "user.email=eva@example.invalid",
        "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "attention fixture")
    base = git("rev-parse", "HEAD")
    git("worktree", "add", "--quiet", "-b", "eva-attention", str(worktree), base)
    title = "Review the prepared fixture"
    config = session.root / "config" / app / "config.toml"
    now = int(time.time() * 1000)
    return title, {"SaveNativeDraft": {"draft": {
        "namespace": f"{app}:{config}", "source_profile": str(config),
        "task": {
            "id": str(uuid.uuid4()), "title": title, "provider": "claude", "status": "created",
            "repo_root": str(repo), "worktree_path": str(worktree), "branch": "eva-attention",
            "base_commit": base, "source": None, "source_context": None,
            "brief": {"goal": "Review fixture details before starting", "validation": None},
            "created_at_ms": now, "updated_at_ms": now,
        },
    }}}


def save_draft(session, workspace, app):
    title, command = prepare_draft(session, app)
    return title, workspace_call(workspace, command)["Native"]


def run(args):
    support = Path(__file__).resolve().parents[2] / "jterm_core/crates/jterm_gtk_view/tests"
    sys.path.insert(0, str(support))
    sys.dont_write_bytecode = True
    from native import Atspi, application_nodes, first_named, start_accessibility, wait_for

    session = NativeSession(SimpleNamespace(
        host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=None,
        renderer="cairo", compositor="glx", screen="1600x1000",
        frame_sync=False, task_canvas=False, performance_run=True,
    ))
    report = {"app": args.app, "result": "failed", "binary_sha256": session.binary_hashes,
              "root": str(session.root), "scope": "private native X11/AT-SPI and workspace host"}
    pid = None
    try:
        workspace = session.root / "workspace"
        server = session.root / "bin" / "jterm-sessiond"
        shutil.copyfile(args.workspace_binary, server)
        server.chmod(0o700)
        report["binary_sha256"]["jterm-sessiond"] = hashlib.sha256(server.read_bytes()).hexdigest()
        session.env.pop("AT_SPI_BUS_ADDRESS", None)
        session.env.update(JTERM_WORKSPACE_STATE_DIR=str(workspace), GTK_A11Y="atspi")
        config = session.root / "config" / args.app / "config.toml"
        with config.open("a") as stream:
            stream.write("agent_tasks_enabled = true\n")
        session.start_display()
        session.launch("atspi", ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"])
        os.environ.update(DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"],
                          DISPLAY=session.env["DISPLAY"])
        wait_for("private accessibility bus", lambda: start_accessibility() or True)
        session.env["AT_SPI_BUS_ADDRESS"] = os.environ["AT_SPI_BUS_ADDRESS"]
        session.launch("workspace", [str(server), "--jterm-session-host"])
        deadline = time.monotonic() + 5
        while not (workspace / "run/host.sock").exists():
            if time.monotonic() >= deadline:
                raise RuntimeError("Private workspace host did not create its socket")
            time.sleep(.02)
        title, before = save_draft(session, workspace, args.app)
        session.daemon = session.launch("daemon", [str(session.binaries["jcompaniond"]), str(session.root / "profile")])
        session.launch_host(0)
        pid = session.host_processes[args.app].pid
        wait_for("toolbar badge with one pending task", lambda: first_named(pid, "Eva 1"))
        session.focus(args.app)
        session.command("xdotool", "key", "--clearmodifiers", "ctrl+shift+p")
        time.sleep(.25)
        session.command("xdotool", "type", "--clearmodifiers", "--delay", "2", "Show what Eva needs from you")
        time.sleep(.25)
        session.command("import", "-window", "root", str(session.root / "attention-palette.png"))
        session.command("xdotool", "key", "--clearmodifiers", "Return")
        wait_for("work card with one open attention row", lambda: first_named(pid, "Needs your attention (1)"))

        def find_task_button():
            for node in application_nodes(pid):
                if node.get_role() != Atspi.Role.PUSH_BUTTON or not node.get_state_set().contains(Atspi.StateType.SHOWING):
                    continue
                name = node.get_name() or ""
                if name.startswith(title) and "Waiting for you to start" in name:
                    return node
            return None

        pending = wait_for("saved draft row and explicit start status", find_task_button)
        session.command("import", "-window", "root", str(session.root / "attention-list.png"))
        assert Atspi.Action.do_action(pending.get_action_iface(), 0)
        wait_for("read-only workspace details", lambda: first_named(pid, "Refresh conversation details"))
        session.command("import", "-window", "root", str(session.root / "attention-details.png"))
        key = before["snapshot"]["id"]
        after = workspace_call(workspace, {"InspectNative": {"id": key}})["Native"]
        assert after["control"] is None
        assert after["snapshot"]["sequence"] == before["snapshot"]["sequence"]
        assert after["snapshot"]["task"]["status"] == "created" and not after["snapshot"]["live"]
        report.update(result="passed", attention_total=1, read_only_details=True,
                      task_started=False, native_control_acquired=False)
    except Exception as error:
        report["error"] = str(error)
        if pid:
            session.command("import", "-window", "root", str(session.root / "attention-failed.png"), check=False)
            report["attention_related_accessible_names"] = [
                name for node in application_nodes(pid)
                if (name := node.get_name()) and any(keyword in name.lower() for keyword in ("eva", "attention", "fixture"))
            ][:40]
        raise
    finally:
        session.close()
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=("anvil", "forge"), required=True)
    for field in ("binary", "wm", "daemon", "workspace-binary", "report"):
        parser.add_argument("--" + field, type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    run(args)
