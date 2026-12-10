#!/usr/bin/env python3
"""Verify the failed Block review and its explicit Send in a private GTK/X11 desktop."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
from types import SimpleNamespace

from cognition_contracts import envelope
from native_eva_graphical_api import wire_frames
from native_eva_work_card import configure_provider
from native_windows import NativeSession, SESSION, sha


ACTION = "Analyze failure with Eva"
SEND = "Send and analyze once"
QUESTION = (
    "Explain why this command failed. Cite the reviewed output, "
    "say what is uncertain, and suggest the next step."
)
SUCCESS = "eva-block-success-fixture"
FAILED = "eva-block-failure-fixture"
SUCCESS_MARKER = "EVA BLOCK FOREGROUND SUCCESS ONLY"
OLD_OUTPUT = "EVA BLOCK EARLIER OUTPUT ONLY"
TAIL_OUTPUT = "EVA BLOCK FOREGROUND FAILURE TAIL"
FAILURE_OUTPUT = (
    OLD_OUTPUT + "\n" + "".join(f"{index:03d} {'界' * 42}\n" for index in range(49))
    + TAIL_OUTPUT + "\n"
)
TURN_TYPES = {"dialogue_start", "dialogue_start_routed", "dialogue_start_for_role"}
REVIEW_TYPES = TURN_TYPES | {"context_access_requested", "context_access_granted", "conversation_selection_grant"}


class TracedSession(NativeSession):
    """Attest the actual frontend's typed coordinator IPC without injecting traffic."""

    def __init__(self, args):
        super().__init__(SimpleNamespace(
            host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=None,
            renderer="cairo", compositor="glx", screen="1840x1100", frame_sync=True,
            task_canvas=False, performance_run=True,
        ))
        self.app = args.app
        self.wire = args.output / "frontend-ipc.strace"

    def launch(self, name, argv, **kwargs):
        if name == self.app:
            argv = ["/usr/bin/strace", "-D", "-f", "-yy", "-s", "16384",
                    "-e", "trace=recvfrom,sendto,read,write", "-o", str(self.wire), *argv]
        return super().launch(name, argv, **kwargs)


def synthetic_command(session, command, output, status):
    receipt = session.root / (command + ".json")
    script = session.root / "bin" / command
    script.write_text(f"""#!/usr/bin/python3
import json
import os
from pathlib import Path
pid = os.getpid()
parent = os.getppid()
Path({str(receipt)!r}).write_text(json.dumps(dict(pid=pid, parent=parent, pgid=os.getpgrp(),
    parent_executable=os.readlink(f'/proc/{{parent}}/exe'), tty=os.ttyname(0),
    foreground_pgid=os.tcgetpgrp(0), exit_code={status})))
print({output!r}, end='', flush=True)
raise SystemExit({status})
""")
    script.chmod(0o700)
    return receipt


def expected_previews():
    prefix = f"Failed command (exit 7)\n{FAILED}\n\nOutput:\n[Earlier output omitted]\n"
    room = 4096 - len(prefix.encode())
    # The rendered capture can omit the last terminal line separator. Compare
    # the complete UTF-8 suffix in both documented newline representations.
    return {prefix + output.encode()[-room:].decode("utf-8", errors="ignore")
            for output in (FAILURE_OUTPUT, FAILURE_OUTPUT.removesuffix("\n"))}


def requests(path):
    return [json.loads(row) for row in path.read_text().splitlines()] if path.is_file() else []


def typed_frames(path):
    return list(wire_frames(path.read_text(errors="replace").splitlines())) if path.is_file() else []


def assert_preview_traffic(rows, payload):
    sent = [(socket, frame) for socket, direction, frame in rows
            if direction == "sent" and frame.get("type") in REVIEW_TYPES]
    assert len(sent) == 1 and sent[0][1]["type"] == "context_access_requested", sent
    socket, request = sent[0]
    assert request["text"] == payload and request["captured_at_ms"] > 0
    reviews = [frame["evidence"] for source, direction, frame in rows if source == socket
               and direction == "received" and frame.get("type") == "context_access_review"]
    assert len(reviews) == 1, reviews
    evidence = reviews[0]
    assert evidence["text"] == payload and evidence["context"] == request["context"]
    assert evidence["source_event_id"] == request["source_event_id"]
    assert evidence["context"]["pane_id"] and evidence["context"]["host_id"]
    return socket, request, evidence


def assert_send_traffic(rows, socket, evidence, provider):
    sent = [(source, frame) for source, direction, frame in rows if direction == "sent" and frame.get("type") in REVIEW_TYPES]
    assert [frame["type"] for _, frame in sent[:2]] == ["context_access_requested", "context_access_granted"], sent
    assert len(sent) == 3 and sent[2][1]["type"] in TURN_TYPES and all(source == socket for source, _ in sent)
    grant, turn = sent[1][1], sent[2][1]
    assert grant["context"] == evidence["context"] and grant["consent_id"] == evidence["consent_id"]
    assert turn["context"] == evidence["context"] and turn["text"] == QUESTION and turn["approved_selection"] == evidence
    generated = [frame for source, direction, frame in rows if source == socket and direction == "received"
                 and frame.get("type") == "dialogue" and frame.get("turn_id") == turn["turn_id"]
                 and frame.get("status") == "generated"]
    assert len(generated) == 1 and "Native keys received." in generated[0]["reply"]
    assert provider["store"] is False and provider["text"]["format"]["strict"] is True
    assert provider["text"]["format"]["name"] == "eva_failed_command_review" and "tools" not in provider
    messages = provider["input"]
    assert [message["role"] for message in messages] == ["developer", "user", "user"]
    assert messages[1]["content"][0]["text"] == QUESTION
    assert evidence["text"] not in messages[0]["content"][0]["text"]
    assert json.loads(messages[2]["content"][0]["text"]) == {"reviewed_failed_command": evidence["text"]}
    return turn["turn_id"]


def run(args):
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "jterm_core/crates/jterm_gtk_view/tests"))
    from native import Atspi, application_nodes, first_named, start_accessibility, wait_for

    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    session = TracedSession(args)
    report = {"schema": 1, "scope": "private native GTK/X11 failed Block review with simulated provider",
              "app": args.app, "result": "failed", "binary_sha256": session.binary_hashes, "observations": {}, "screenshots": {}}
    window = None
    success_menu = "Review block details" if args.app == "anvil" else "Review Block / Selection"

    def screenshot(name):
        path = args.output / (name + ".png")
        session.command("import", "-window", "root", str(path), timeout=20)
        report["screenshots"][name] = {"path": path.name, "sha256": sha(path)}

    def named(name, state=Atspi.StateType.SHOWING):
        return first_named(pid, name, state)

    def click(node, button=1):
        extent = Atspi.Component.get_extents(node.get_component_iface(), Atspi.CoordType.WINDOW)
        size = session.command("xdotool", "getwindowgeometry", "--shell", window).stdout
        geometry = dict(line.split("=", 1) for line in size.splitlines() if "=" in line)
        x, y = extent.x + extent.width // 2, extent.y + extent.height // 2
        if min(extent.width, extent.height) <= 0 or not 0 <= x < int(geometry["WIDTH"]) or not 0 <= y < int(geometry["HEIGHT"]):
            raise RuntimeError(f"Button is outside the private window: {node.get_name()}")
        session.command("xdotool", "mousemove", "--window", window, str(x), str(y), "click", str(button))

    def activate(node):
        if not Atspi.Action.do_action(node.get_action_iface(), 0):
            raise RuntimeError(f"The native control declined activation: {node.get_name()}")

    def key(*keys):
        session.command("xdotool", "key", "--clearmodifiers", *keys)

    def command(command_text, receipt, expected_code):
        session.focus(args.app)
        session.command("xdotool", "type", "--clearmodifiers", "--delay", "3", "--", command_text)
        key("Return")
        wait_for("real foreground shell command receipt", lambda: receipt.is_file() and receipt.stat().st_size)
        recorded = json.loads(receipt.read_bytes())
        assert recorded["pid"] == recorded["pgid"] == recorded["foreground_pgid"] and recorded["tty"].startswith("/dev/pts/")
        assert Path(recorded["parent_executable"]).name == "bash" and recorded["exit_code"] == expected_code
        report["observations"][command_text] = recorded
        wait_for("the actual command exited before review", lambda: not Path(f"/proc/{recorded['pid']}").exists())

    try:
        request_log = configure_provider(session)
        config = request_log.parent / "provider.json"
        configured = json.loads(config.read_text())
        # Even a production coordinator substituted by mistake cannot fall
        # back to credentials or send a request through curl.
        configured["credential"] = {"source": "file", "path": str(request_log.parent / "deliberately-absent-key")}
        config.write_text(json.dumps(configured))
        (request_log.parent / "provider-fixture-responses.json").write_text(json.dumps([{
            "status": 200, "delay_ms": 0, "body": envelope({
                "diagnosis": "Native keys received.",
                "quote": TAIL_OUTPUT,
                "next_check": "Check the captured exit status.",
            }),
        }]))
        success = synthetic_command(session, SUCCESS, SUCCESS_MARKER + "\n", 0)
        failure = synthetic_command(session, FAILED, FAILURE_OUTPUT, 7)
        app_config = session.root / "config" / args.app / "config.toml"
        text = app_config.read_text().replace('shell = "/bin/sh"', 'shell = "/bin/bash"')
        app_config.write_text(text + 'terminal_mode = "block"\n')
        session.env.pop("AT_SPI_BUS_ADDRESS", None)
        session.env.pop("BASH_ENV", None)
        session.env.update(PATH=f"{session.root / 'bin'}:/usr/bin:/bin", SHELL="/bin/bash", LANG="C.UTF-8",
                           GTK_A11Y="atspi", GDK_SCALE="1", GDK_DPI_SCALE="1")
        session.start_display()
        session.launch("atspi", ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"])
        os.environ.update(DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"], DISPLAY=session.env["DISPLAY"])
        wait_for("private accessibility bus", lambda: start_accessibility() or True)
        session.env["AT_SPI_BUS_ADDRESS"] = os.environ["AT_SPI_BUS_ADDRESS"]
        session.daemon = session.launch("daemon", [str(session.binaries["jcompaniond"]), str(request_log.parent)])
        wait_for("private daemon socket", (session.root / "eva.sock").is_socket)
        session.launch_host(0)
        pid, window = session.host_processes[args.app].pid, session.windows[args.app]
        xpid = session.command("xdotool", "getwindowpid", window).stdout.strip()
        assert int(xpid) == pid and Path(f"/proc/{pid}/exe").samefile(session.binaries[args.app])
        report["window"] = {"xid": int(window, 0), "pid": pid}
        wait_for("ready native Eva control", lambda: named("Eva"))
        wait_for("focused private terminal prompt", lambda: any(node.get_state_set().contains(Atspi.StateType.FOCUSED)
                 and node.get_role_name() == "terminal" for node in application_nodes(pid)))

        command(SUCCESS, success, 0)
        success_name = "Command succeeded" if args.app == "anvil" else "Review block details"
        click(wait_for("completed successful Block card", lambda: named(success_name)), 3)
        wait_for("actual successful Block menu", lambda: named(success_menu) and named("Copy Command"))
        assert all(node.get_name() != ACTION for node in application_nodes(pid)), "a successful completed block offered failure review"
        assert requests(request_log) == []
        screenshot("successful-block-menu")
        key("Escape")
        wait_for("successful Block menu dismissed", lambda: named("Copy Command") is None)

        command(FAILED, failure, 7)
        badge = wait_for("shell-reported exit 7 in the actual failed Block card", lambda: named("exit:7"))
        click(badge, 3)
        item = wait_for("actual failed Block menu action", lambda: named(ACTION))
        screenshot("failed-block-menu")
        assert not requests(request_log)
        activate(item)

        def preview():
            for node in application_nodes(pid):
                name = node.get_name() or ""
                if node.get_state_set().contains(Atspi.StateType.SHOWING) and name.startswith("Current pane · "):
                    return name

        shown = wait_for("rendered bounded failed-command review", preview)
        header, payload = shown.split("\n\n", 1)
        assert header == f"Current pane · {len(payload.encode())} bytes"
        assert len(payload.encode()) <= 4096 and payload in expected_previews(), "different rendered preview than the bounded PTY output tail"
        assert TAIL_OUTPUT in payload and OLD_OUTPUT not in payload and SUCCESS_MARKER not in payload
        button = wait_for("explicit one-use send button enabled", lambda: named(SEND, Atspi.StateType.SENSITIVE))
        socket, local_request, evidence = assert_preview_traffic(typed_frames(session.wire), payload)
        assert requests(request_log) == [], "review dispatched a provider request without Send"
        report["observations"].update(before_send_provider_requests=0, preview_bytes=len(payload.encode()),
                                      preview_sha256=sha_bytes(payload), context_review_only=True)
        (args.output / "preview.txt").write_text(shown)
        (args.output / "preview-ipc.json").write_text(json.dumps({"request": local_request, "evidence": evidence}, indent=2) + "\n")
        screenshot("bounded-preview-before-send")

        activate(button)
        wait_for("rendered reply following explicit Send", lambda: any("Native keys received." in (node.get_name() or "")
                 and node.get_state_set().contains(Atspi.StateType.SHOWING) for node in application_nodes(pid)))
        [only_request] = requests(request_log)
        turn = assert_send_traffic(typed_frames(session.wire), socket, evidence, only_request)
        (args.output / "simulated-provider-request.json").write_text(json.dumps(only_request, indent=2) + "\n")
        screenshot("reply-after-send")
        report["observations"].update(after_send_provider_requests=1, typed_turn=turn, one_use_selection=True)
        report["result"] = "passed"
        return 0
    except (AssertionError, OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as error:
        report["error"] = str(error) or type(error).__name__
        if window is not None:
            try:
                screenshot("failure")
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError):
                pass
        return 1
    finally:
        if session.root.exists() and (session.root / "profile/provider-fixture-requests.jsonl").is_file():
            report["present_simulated_requests"] = requests(session.root / "profile/provider-fixture-requests.jsonl")
        report["native_runtime"] = str(session.root)
        session.close()
        for name in (f"{args.app}.log", "daemon.log", "jwm.log", "xvfb.log"):
            log = session.root / name
            if log.is_file():
                shutil.copyfile(log, args.output / name)
        (args.output / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


def sha_bytes(value):
    return sha256(value.encode()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=("anvil", "forge"), required=True)
    for name in ("binary", "daemon", "wm", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error("launch from the isolated native test session " + SESSION)
    for name in ("binary", "daemon", "wm"):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    args.output = args.output.resolve()
    os.umask(0o077)
    return run(args)


if __name__ == "__main__":
    raise SystemExit(main())
