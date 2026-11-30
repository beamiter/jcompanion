#!/usr/bin/env python3
"""Send one bounded Responses request through a real private Forge desktop."""
import argparse
import ast
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import time

from native_eva_graphical_relogin import CORE, Desktop, awaiting
from native_windows import SESSION, sha


CASE = "api.graphical_startup"
PROMPT = "For this synthetic reachability check, reply with one short plain sentence."
BUDGET_MICRO_USD = 2000
WIRE = re.compile(r'\b(sendto|write|recvfrom|read)\(\d+<UNIX-STREAM:\[([^\]]+)\]>, ("(?:\\.|[^"\\])*")')


def configure(profile, credential):
    metadata = credential.stat()
    if (metadata.st_uid != os.geteuid() or not stat.S_ISREG(metadata.st_mode)
            or stat.S_IMODE(metadata.st_mode) != 0o600 or not 1 <= metadata.st_size <= 4096):
        raise ValueError("The credential must be an existing owner-only regular file")
    profile.mkdir(mode=0o700)
    provider = profile / "provider.json"
    provider.touch(mode=0o600)
    provider.write_text(json.dumps({
        "enabled": True, "provider": "openai_responses", "model": "gpt-6-luna",
        "endpoint": "https://api.openai.com/v1/responses", "decision": "v2", "reasoning_effort": "low",
        "structured_outputs": True, "max_output_tokens": 384, "timeout_ms": 15000,
        "max_requests_per_session": 1, "daily_budget_usd": .002, "monthly_budget_usd": .002,
        "proactivity": "quiet", "tools": False, "credential": {"source": "file", "path": str(credential)},
    }))


class TracedDesktop(Desktop):
    def __init__(self, args, wire):
        super().__init__(args, "live-api")
        self.wire = wire

    def launch(self, name, argv, **kwargs):
        if name == "forge":
            argv = ["strace", "-D", "-f", "-yy", "-s", "8192", "-e", "trace=recvfrom,sendto,read,write",
                    "-o", str(self.wire), *argv]
        return super().launch(name, argv, **kwargs)


def wire_frames(lines):
    buffers = {}
    for line in lines:
        match = WIRE.search(line)
        if not match or not re.search(r"\s= [1-9]\d*(?:\s|$)", line[match.end():]):
            continue
        call, socket, literal = match.groups()
        direction = "sent" if call in {"sendto", "write"} else "received"
        key = socket, direction
        try:
            chunk = ast.literal_eval("b" + literal)
        except (ValueError, SyntaxError):
            continue
        buffer = buffers.setdefault(key, bytearray())
        buffer.extend(chunk)
        while len(buffer) >= 4:
            count = struct.unpack_from(">I", buffer)[0]
            if not 1 <= count <= 65536 or len(buffer) >= 5 and buffer[4] != ord("{"):
                buffer.clear()
                break
            if len(buffer) < count + 4:
                break
            data = bytes(buffer[4:count + 4])
            del buffer[:count + 4]
            try:
                frame = json.loads(data)
            except ValueError:
                continue
            if isinstance(frame, dict):
                yield socket, direction, frame.get("body", frame)


def dialogue_receipt(path):
    messages = list(wire_frames(path.read_text(errors="replace").splitlines()))
    sent = [(socket, row) for socket, direction, row in messages if direction == "sent"
            and row.get("type") in {"dialogue_start", "dialogue_start_for_role"}]
    if len(sent) != 1 or sent[0][1].get("text") != PROMPT:
        raise RuntimeError("Expected exactly one native synthetic dialogue request")
    socket, start = sent[0]
    turn = start["turn_id"]
    generated = [row.get("reply") for source, direction, row in messages if source == socket
                 and direction == "received" and row.get("type") == "dialogue"
                 and row.get("turn_id") == turn and row.get("status") == "generated"]
    if len(generated) != 1 or not generated[0]:
        raise RuntimeError("Missing typed generated reply on the same native connection")
    return turn, generated[0]


def gui_step(pid, window):
    sys.path.insert(0, str(CORE / "crates/jterm_gtk_view/tests"))
    from native import Atspi, accessible_text, application_nodes, first_named, start_accessibility, wait_for

    start_accessibility()
    button = wait_for("the native Eva button", lambda: first_named(pid, "Eva"))
    if not Atspi.Action.do_action(button.get_action_iface(), 0):
        raise RuntimeError("The native Eva button declined activation")
    editor = wait_for("the native Message Eva editor", lambda: first_named(pid, "Message Eva"))
    rect = Atspi.Component.get_extents(editor.get_component_iface(), Atspi.CoordType.WINDOW)
    if min(rect.width, rect.height) <= 0:
        raise RuntimeError("The native editor has no visible input bounds")
    subprocess.run(["xdotool", "mousemove", "--window", window, str(rect.x + rect.width // 2),
                    str(rect.y + rect.height // 2), "click", "1"], check=True, timeout=5)
    subprocess.run(["xdotool", "type", "--clearmodifiers", "--delay", "8", "--", PROMPT], check=True, timeout=5)
    wait_for("the fixed draft in the native editor", lambda: accessible_text(editor) == PROMPT)
    subprocess.run(["xdotool", "key", "--clearmodifiers", "Return"], check=True, timeout=5)
    wait_for("the native generated status", lambda: first_named(pid, "Reply ready"))
    names = [node.get_name() for node in application_nodes(pid)
             if node.get_state_set().contains(Atspi.StateType.SHOWING) and node.get_role() == Atspi.Role.LABEL]
    print(json.dumps([name for name in names if name]))


def usage(profile):
    path = profile / "usage-ledger.json"
    try:
        ledger = json.loads(path.read_text())
    except FileNotFoundError:
        return {}, 0
    reserved = sum(row["micro_usd"] for row in ledger["reserved"].values())
    return ledger, reserved


def native_dialogue(session):
    argv = [sys.executable, "-B", str(Path(__file__).resolve()), "--gui-step",
            str(session.host_processes["forge"].pid), session.windows["forge"]]
    with subprocess.Popen(argv, env=session.env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True) as gui:
        peak, deadline = 0, time.monotonic() + 30
        try:
            while gui.poll() is None and time.monotonic() < deadline:
                _, reserved = usage(session.profile)
                peak = max(peak, reserved)
                time.sleep(.02)
            if gui.poll() is None:
                raise RuntimeError("The native generated response did not settle")
            if gui.returncode != 0:
                raise RuntimeError("The graphical input or generated response receipt did not settle")
            return json.loads(gui.stdout.read()), peak
        finally:
            if gui.poll() is None:
                gui.terminate()


def probe(args):
    report = {"schema": "eva-candidate-probe/v1", "scope": "openai_live", "cases": {},
              "status": "unaccepted", "fixture": "native_graphical_dialogue_once", "budget_micro_usd": BUDGET_MICRO_USD}
    with tempfile.TemporaryDirectory(prefix="eva-api-wire-", dir=args.report.parent) as scratch:
        session = TracedDesktop(args, Path(scratch) / "native-ipc.log")
        try:
            report.update(archive=str(session.root), binary_sha256=session.binary_hashes)
            configure(session.profile, args.credential_file.resolve(strict=True))
            session.start_display()
            report["graphical_connection"] = session.connection()
            session.prepare_accessibility()
            session.launch_host(0)
            if not session.wait_for("forge", 15):
                raise RuntimeError("The authenticated desktop did not present its native body")
            visible, peak = native_dialogue(session)
            turn, reply = dialogue_receipt(session.wire)
            if " ".join(reply.split()) not in {" ".join(value.split()) for value in visible}:
                raise RuntimeError("The native GUI did not show the typed generation")
            settled, open_reservation = usage(session.profile)
            spent = settled.get("spent_micro_usd", 0)
            if (not 0 < spent <= BUDGET_MICRO_USD or not 0 < peak <= BUDGET_MICRO_USD
                    or open_reservation or settled.get("unknown_billing") != 0
                    or settled.get("monthly_spent_micro_usd") != spent):
                raise RuntimeError("The live usage receipt did not match the private budget")
            sample = session.capture("graphical-cloud-reply")
            screenshot = args.report.with_name(args.report.stem + "-graphical-cloud-reply.png")
            shutil.copyfile(session.root / sample["screenshot"], screenshot)
            if sha(screenshot) != sample["sha256"]:
                raise RuntimeError("The graphical screenshot changed")
            report.update(credential_source="owner_only_file", typed_request_count=1, dialogue_turn_id=turn,
                          typed_reply_status="generated", graphical_reply_visible=True,
                          reply_sha256=hashlib.sha256(reply.encode()).hexdigest(),
                          peak_reserved_micro_usd=peak, estimated_micro_usd=spent, unknown_billing=0,
                          samples=[{"screenshot": screenshot.name, "sha256": sample["sha256"]}], status="passed")
            report["cases"][CASE] = "passed"
            return 0
        except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, KeyError) as error:
            report.update(status="failed", error=type(error).__name__)
            try:
                ledger, reserved = usage(session.profile)
                if ledger:
                    report["ledger_diagnostic"] = {"estimated_micro_usd": ledger.get("spent_micro_usd"),
                                                   "pending_reserved_micro_usd": reserved,
                                                   "unknown_billing": ledger.get("unknown_billing")}
            except (OSError, ValueError, KeyError):
                pass
            return 1
        finally:
            for pid in session.coordinator_pids():
                try:
                    with os.fdopen(os.pidfd_open(pid), "rb") as handle:
                        if session.owns_coordinator(Path("/proc", str(pid))):
                            signal.pidfd_send_signal(handle.fileno(), signal.SIGTERM)
                except ProcessLookupError:
                    pass
            session.close()
            args.report.write_text(json.dumps(report, indent=2) + "\n")


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--gui-step":
        gui_step(int(sys.argv[2]), sys.argv[3])
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("forge", "daemon", "wm", "credential-file", "report"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--execute", action="store_true", help="send the one Responses request with a $0.002 local cap")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION or not args.execute:
        parser.error("use the private native test session and explicitly enable the one paid request")
    return probe(args)


if __name__ == "__main__":
    raise SystemExit(main())
