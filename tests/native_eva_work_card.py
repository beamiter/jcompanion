#!/usr/bin/env python3
"""Verify the responsive work card and real GTK input in a private desktop."""
import argparse
import json
import os
from pathlib import Path
import shlex
import sys
import time
from types import SimpleNamespace

from cognition_contracts import decision, envelope
from native_windows import NativeSession, SESSION


def configure_provider(session):
    profile = session.root / "profile"
    profile.mkdir(mode=0o700)
    provider = profile / "provider.json"
    provider.write_text(json.dumps({
        "enabled": True, "provider": "openai_responses",
        "endpoint": "https://api.openai.com/v1/responses", "model": "gpt-6.1-sol",
        "structured_outputs": True, "max_output_tokens": 1024, "timeout_ms": 5000,
        "max_requests_per_session": 4, "decision": "v2", "reasoning_effort": "low",
        "daily_budget_usd": .10,
    }))
    provider.chmod(0o600)
    replies = ["Native keys received.\n```sh\nprintf '<safe>'\n```", "Configured keys received."]
    (profile / "provider-fixture-responses.json").write_text(json.dumps([
        {"status": 200, "delay_ms": 0, "body": envelope(decision(
            mode="reply", utterance=reply, gesture=None, attention_ref=None, evidence_refs=[],
            proposal=None, explanation="Private native keyboard fixture.",
        ))} for reply in replies
    ]))
    session.env.update(EVA_COMPANION_FIXTURE_TRANSPORT="1", GTK_IM_MODULE="simple")
    session.env["EVA_COMPANION_DESKTOP_EXE"] = str(session.binaries["jwm"])
    return profile / "provider-fixture-requests.jsonl"


def run(args):
    support = Path(__file__).resolve().parents[2] / "jterm_core/crates/jterm_gtk_view/tests"
    sys.path.insert(0, str(support))
    sys.dont_write_bytecode = True
    from native import Atspi, accessible_text, application_nodes, first_named, start_accessibility, wait_for

    session = NativeSession(SimpleNamespace(
        host=[(args.app, args.binary)], daemon=args.daemon, wm=args.wm, shell=None,
        renderer="cairo", compositor="glx", screen="1840x1100", frame_sync=True,
        task_canvas=False, performance_run=True,
    ))
    report = {"app": args.app, "result": "failed", "binary_sha256": session.binary_hashes,
              "root": str(session.root), "layouts": {}, "checks": []}
    report["scope"] = "native keyboard and full work card" if args.keyboard_only else "native responsive work card and keyboard"
    pid = None

    def keys(*names):
        session.command("xdotool", "key", "--clearmodifiers", *names)

    def type_text(value):
        session.command("xdotool", "type", "--clearmodifiers", "--delay", "4", "--", value)

    def width():
        geometry = session.command("xdotool", "getwindowgeometry", "--shell", session.windows[args.app])
        return int(next(line.removeprefix("WIDTH=") for line in geometry.stdout.splitlines()
                        if line.startswith("WIDTH=")))

    def resize(px):
        window = session.windows[args.app]
        session.command("xdotool", "windowsize", window, str(px), "950")
        wait_for(f"actual {px}-pixel window", lambda: abs(width() - px) <= 12)
        time.sleep(.5)  # The native surface and PTY allocation follow ConfigureNotify.

    def composer():
        return first_named(pid, "Message Eva")

    def focus_composer():
        if first_named(pid, "Message Eva", Atspi.StateType.FOCUSED):
            return
        editor = visible("Message Eva")
        bounds = Atspi.Component.get_extents(editor.get_component_iface(), Atspi.CoordType.WINDOW)
        session.command("xdotool", "mousemove", "--window", session.windows[args.app],
                        str(bounds.x + bounds.width // 2), str(bounds.y + bounds.height // 2), "click", "1")

    def measure(layout):
        def allocated():
            editor = composer()
            if not editor:
                return None
            bounds = Atspi.Component.get_extents(editor.get_component_iface(), Atspi.CoordType.WINDOW)
            px = width()
            if not (0 <= bounds.x < px and bounds.y >= 0 and bounds.width > 0):
                return None
            if layout == "side" and bounds.x < px - 430:
                return None
            if layout == "full" and bounds.x > px // 6:
                return None
            return {"window_px": px, "editor_x": bounds.x, "editor_width": bounds.width}
        result = wait_for(f"native {layout} card allocation", allocated)
        report["layouts"][layout] = result
        return result

    def visible(name):
        return wait_for(name, lambda: first_named(pid, name))

    def showing_reply(text):
        return any(text in (node.get_name() or "") and node.get_state_set().contains(Atspi.StateType.SHOWING)
                   for node in application_nodes(pid))

    def shown_history_source():
        return next((node.get_name() for node in application_nodes(pid)
                     if (node.get_name() or "").startswith("Exchange 1\nYou\n")
                     and node.get_state_set().contains(Atspi.StateType.SHOWING)), None)

    def activate(name):
        widget = visible(name)
        assert Atspi.Action.do_action(widget.get_action_iface(), 0), name

    def toggle_checkbox(name):
        widget = visible(name)
        extent = Atspi.Component.get_extents(widget.get_component_iface(), Atspi.CoordType.WINDOW)
        session.command("xdotool", "mousemove", "--window", session.windows[args.app],
                        str(extent.x + min(20, extent.width // 2)), str(extent.y + extent.height // 2),
                        "click", "1")
        wait_for(f"checked option {name}", lambda: first_named(pid, name, Atspi.StateType.CHECKED))

    def assert_draft(expected):
        wait_for(f"composer text {expected!r}", lambda: accessible_text(composer()) == expected)

    def requests():
        return [json.loads(line) for line in request_log.read_text().splitlines()] if request_log.exists() else []

    def prompt_text(request):
        prompt = request["input"][-2]
        assert prompt["role"] == "user"
        return prompt["content"][0]["text"]

    def focused_widget():
        return next(((node.get_role_name(), node.get_name()) for node in application_nodes(pid)
                     if node.get_state_set().contains(Atspi.StateType.FOCUSED)), None)

    def terminal_grid(label):
        window = session.windows[args.app]
        x = min(450, width() * 2 // 3)
        session.command("xdotool", "mousemove", "--window", window, str(x), "650", "click", "1")
        marker = session.root / f"pty-grid-{label}"
        type_text(f"stty size > {shlex.quote(str(marker))}")
        keys("Return")
        rows, columns = wait_for(f"real shell grid with the {label} card", lambda: (
            list(map(int, marker.read_text().split())) if marker.exists() and marker.stat().st_size else None
        ))
        report["layouts"][label]["pty_rows"] = rows
        report["layouts"][label]["pty_columns"] = columns
        return columns

    try:
        request_log = configure_provider(session)
        session.env.pop("AT_SPI_BUS_ADDRESS", None)
        session.env.update(GTK_A11Y="atspi", GDK_SCALE="1", GDK_DPI_SCALE="1")
        report["logical_scale"] = 1
        session.start_display()
        session.launch("atspi", ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"])
        os.environ.update(DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"],
                          DISPLAY=session.env["DISPLAY"])
        wait_for("private accessibility bus", lambda: start_accessibility() or True)
        session.env["AT_SPI_BUS_ADDRESS"] = os.environ["AT_SPI_BUS_ADDRESS"]
        session.daemon = session.launch("daemon", [str(session.binaries["jcompaniond"]), str(session.root / "profile")])
        wait_for("private daemon socket", (session.root / "eva.sock").exists)
        session.launch_host(0)
        pid = session.host_processes[args.app].pid
        session.jwm_command("toggle_floating")
        resize(args.narrow_width if args.keyboard_only else 1710)
        report["layouts"]["closed"] = {"window_px": width()}
        baseline = terminal_grid("closed")
        terminal_focus = wait_for("original terminal keyboard focus", focused_widget)

        activate("Eva")
        if args.keyboard_only:
            measure("full")
        else:
            measure("side")
            side = terminal_grid("side")
            assert baseline > side >= 80, (baseline, side)
            session.command("import", "-window", "root", str(session.root / "wide-card.png"))
            report["checks"].append("wide PTY remains writable")
        focus_composer()
        type_text("retained draft")
        assert_draft("retained draft")
        if not args.keyboard_only:
            resize(args.narrow_width)
            measure("full")
            assert_draft("retained draft")
            report["checks"].append("draft survives resize")
        keys("Escape")
        wait_for("Escape closes the full work card", lambda: composer() is None)
        wait_for("Escape restores original terminal focus", lambda: focused_widget() == terminal_focus)
        activate("Eva")
        measure("full")
        assert_draft("retained draft")
        report["checks"].append("draft survives Escape and reopen")

        keys("ctrl+a", "BackSpace", "ctrl+shift+u")
        type_text("4f60")
        keys("Return")
        assert_draft("你")
        assert not requests(), "IME confirmation sent a prompt"
        keys("shift+Return")
        type_text("second line")
        assert_draft("你\nsecond line")
        assert not requests(), "Shift+Enter sent a prompt"
        keys("Return")
        first = wait_for("first native keyboard request", lambda: requests())
        assert len(first) == 1 and prompt_text(first[0]) == "你\nsecond line"
        wait_for("native reply visible in the work card", lambda: showing_reply("Native keys received."))
        report["checks"].extend(("IME Enter commits without sending", "Shift+Enter adds a line", "Enter sends the multiline prompt"))
        activate("Copy code")
        wait_for("literal code in private native clipboard", lambda: (
            session.command("xclip", "-selection", "clipboard", "-out").stdout == "printf '<safe>'"
        ))
        report["checks"].append("fenced code copies as literal text")

        activate("Memory and appearance")
        toggle_checkbox("Require Ctrl+Enter to send")
        focus_composer()
        type_text("shortcut")
        keys("Return")
        type_text("configured")
        assert_draft("shortcut\nconfigured")
        assert len(requests()) == 1, "plain Enter ignored the chosen shortcut"
        keys("ctrl+Return")
        second = wait_for("configured native keyboard request", lambda: (items if len(items := requests()) == 2 else None))
        assert prompt_text(second[-1]) == "shortcut\nconfigured"
        report["checks"].append("Ctrl+Enter preference sends")
        wait_for("configured native reply", lambda: showing_reply("Configured keys received."))
        activate("Conversation and sources")
        if args.inspect_used_history:
            source_label = "Earlier exchanges used (1)"
            visible(source_label)
            assert shown_history_source() is None, "source text was shown while collapsed"
            activate(source_label)
            source = wait_for("the disclosed earlier exchange", shown_history_source)
            messages = second[-1]["input"]
            user, assistant = messages[1:3]
            assert (user["role"], assistant["role"]) == ("user", "assistant")
            assert source == f"Exchange 1\nYou\n{user['content']}\nEva\n{assistant['content']}"
            report["checks"].append("expanding history shows the exact user and Eva messages sent")
            screenshot = args.report.with_name(f"{args.report.stem}-history-disclosure.png")
            session.command("import", "-window", "root", str(screenshot.resolve()), timeout=20)
            report["history_disclosure_screenshot"] = screenshot.name
        activate("New conversation")
        wait_for("prior reply removed when a new conversation is confirmed", lambda: (
            not showing_reply("Configured keys received.")
        ))
        report["checks"].append("new conversation clears its predecessor's displayed reply")
        if args.inspect_used_history:
            wait_for("new conversation hides its predecessor's sources", lambda: (
                first_named(pid, source_label) is None and shown_history_source() is None
            ))
            report["checks"].append("new conversation clears earlier sources")
        session.command("import", "-window", "root", str(session.root / "narrow-card.png"))
        keys("Escape")
        wait_for("full card closed", lambda: composer() is None)
        report["layouts"]["closed_after"] = {"window_px": width()}
        terminal_grid("closed_after")
        report["result"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        if pid:
            session.command("import", "-window", "root", str(session.root / "card-failed.png"), check=False)
            report["accessibility"] = [node.get_name() for node in application_nodes(pid) if node.get_name()][:90]
            report["requests"] = len(requests())
        raise
    finally:
        session.close()
        for binary in session.binaries.values():
            binary.unlink(missing_ok=True)
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=("anvil", "forge"), required=True)
    for field in ("binary", "wm", "daemon", "report"):
        parser.add_argument("--" + field, type=Path, required=True)
    parser.add_argument("--keyboard-only", action="store_true", help="check the narrow card without requiring wide layout")
    parser.add_argument("--inspect-used-history", action="store_true",
                        help="require negotiated exact sources for the second turn")
    parser.add_argument("--narrow-width", type=int, choices=(360, 720, 860), default=860)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    run(args)
