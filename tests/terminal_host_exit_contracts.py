#!/usr/bin/env python3
"""Real Linux process exits, independent of native surface retirement.

Run through production_curl_fixture.py for the release transport. Host processes
use protocol presentation fixtures. The tests do not claim native pixels or a
compositor destruction certificate, and do not permit an exit notice to clear a
retained body token.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import time
import unittest

import cognition_contracts as cognition
import ipc_contracts as ipc


FEATURES = cognition.CONTINUOUS + ["proactivity_controls_v1", "terminal_host_notices_v1"]
OBSERVATIONS = []


def kernel_state(pid):
    text = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    return {"state": text[0], "start_ticks": int(text[19])}


class HostExitContracts(cognition.CognitionContracts):
    def journal(self, predicate=lambda row: True):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            row = json.loads((self.profile / "residence.json").read_text())
            if predicate(row):
                return row
            time.sleep(.01)
        self.fail("journal did not reach expected state")

    def child_reply(self, process):
        self.assertTrue(select.select([process.stdout], [], [], 4)[0], "child reply deadline")
        line = process.stdout.readline()
        self.assertTrue(line, "child exited before confirming its socket state")
        return json.loads(line)

    def start_child(self, *, body=True, feature=True, project="project-alpha"):
        errors = (self.root / "child-errors").open("wb")
        process = subprocess.Popen(
            [sys.executable, str(Path(__file__).resolve()), "--host-child"],
            env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors,
            text=True, bufsize=1)
        def cleanup():
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
            process.stdin.close()
            process.stdout.close()
            errors.close()
        self.addCleanup(cleanup)
        settings = {"socket": str(self.path), "name": "exiting-native-host", "features": FEATURES if feature else FEATURES[:-1],
                    "project": project, "body": body}
        process.stdin.write(json.dumps(settings) + "\n")
        process.stdin.flush()
        ready = self.child_reply(process)
        self.assertEqual(ready["pid"], process.pid)
        self.assertEqual(kernel_state(process.pid)["start_ticks"], ready["start_ticks"])
        if body:
            self.journal(lambda row: row["phase"] == "active"
                         and row["possible_body"] == ready["token"])
        return process, ready

    def command(self, child, action):
        child.stdin.write(json.dumps({"action": action}) + "\n")
        child.stdin.flush()
        return self.child_reply(child)

    def prepare(self, mode="companion", *, source_feature=True, project="project-alpha"):
        self.provider([], proactivity=mode)
        child, source = self.start_child(feature=source_feature, project=project)
        survivor = self.host("surviving-host", FEATURES)
        context = survivor.context(project=project)
        foreign = self.host("foreign-project-host", FEATURES)
        foreign.context(project="project-beta")
        return child, source, survivor, context, foreign

    def test_real_sigkill_is_reported_without_bypassing_body_clearance(self):
        child, source, survivor, context, foreign = self.prepare()
        os.kill(child.pid, signal.SIGKILL)
        deadline = time.monotonic() + 1
        while kernel_state(child.pid)["state"] != "Z":
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.005)
        # Keep the child unreaped while the daemon reads actual pidfd outcome.
        self.assertIsNone(child.returncode)
        notice = survivor.until("cognition_notice", timeout=4)["notice"]
        self.assertEqual(notice["task_ref"], "host:exiting-native-host")
        self.assertEqual(notice["context"], context)
        self.assertEqual(notice["mode"], "report_status")
        self.assertIsNone(notice["offer"])
        self.assertIn("终端宿主进程已退出", notice["text"])
        self.assertIn("信号 9", notice["text"])
        self.assertEqual(kernel_state(child.pid)["state"], "Z")
        self.none_within(foreign, "cognition_notice", .25)
        retained = self.journal(lambda row: row["phase"] == "recovery_blocked")
        self.assertEqual(retained["possible_body"], source["token"])
        survivor.geometry()
        survivor.send(dict(type="recall"))
        self.none_within(survivor, "grant", .4)
        pending = self.journal()
        self.assertEqual(pending["phase"], "recovery_blocked")
        self.assertEqual(pending["possible_body"], source["token"])
        self.assertEqual(self.requests(), [])
        self.none_within(survivor, "cognition_notice", .4)
        code = child.wait(timeout=3)
        self.assertEqual(code, -signal.SIGKILL)
        OBSERVATIONS.append({
            "case": "sigkill", "pid": child.pid, "start_ticks": source["start_ticks"],
            "notice": notice, "observed_while_zombie": True, "returncode": code,
            "old_body_retained": True, "foreign_project_silent": True, "provider_requests": 0,
        })

    def test_socket_loss_while_process_lives_is_not_process_exit(self):
        child, source, survivor, _, _ = self.prepare()
        response = self.command(child, "close_socket")
        self.assertTrue(response["pid_alive"])
        self.assertIsNone(child.poll())
        self.assertEqual(kernel_state(child.pid)["start_ticks"], source["start_ticks"])
        self.none_within(survivor, "cognition_notice", 2.5)
        self.assertIsNone(child.poll())
        self.assertEqual(self.journal()["possible_body"], source["token"])
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append({"case": "socket-only", "pid": child.pid,
                             "still_alive": True, "provider_requests": 0})

    def test_explicit_retirement_followed_by_real_exit_is_quiet(self):
        child, source, survivor, _, _ = self.prepare()
        retired = self.command(child, "retire")
        self.assertEqual(retired["withdrawal_ready"]["retired_token"], source["token"])
        child.stdin.write(json.dumps({"action": "exit"}) + "\n")
        child.stdin.flush()
        self.assertEqual(child.wait(timeout=3), 0)
        self.none_within(survivor, "cognition_notice", 2.5)
        self.assertIsNone(self.journal()["possible_body"])
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append({"case": "planned-retirement", "pid": child.pid,
                             "retired_token": source["token"], "returncode": 0, "provider_requests": 0})

    def test_unprojected_personal_scope_receives_the_observed_exit(self):
        child, source, survivor, context, foreign = self.prepare(project=None)
        os.kill(child.pid, signal.SIGKILL)
        notice = survivor.until("cognition_notice", timeout=4)["notice"]
        self.assertEqual(notice["task_ref"], "host:exiting-native-host")
        self.assertEqual(notice["context"], context)
        self.assertIsNone(context["project_id"])
        self.assertIsNone(context["task_id"])
        self.assertIn("终端宿主进程已退出", notice["text"])
        self.none_within(foreign, "cognition_notice", .2)
        self.assertEqual(child.wait(timeout=3), -signal.SIGKILL)
        self.assertEqual(self.journal()["possible_body"], source["token"])
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append({"case": "personal-scope", "notice": notice,
                             "old_body_retained": True, "provider_requests": 0})

    def test_source_without_capability_does_not_report_process_exit(self):
        child, source, survivor, _, _ = self.prepare(source_feature=False)
        os.kill(child.pid, signal.SIGKILL)
        self.none_within(survivor, "cognition_notice", 2.5)
        self.assertEqual(child.wait(timeout=3), -signal.SIGKILL)
        self.assertEqual(self.journal()["possible_body"], source["token"])
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append({"case": "legacy-source", "pid": child.pid, "provider_requests": 0})

    def test_quiet_mode_suppresses_observed_process_exit(self):
        child, source, survivor, _, _ = self.prepare("quiet")
        os.kill(child.pid, signal.SIGKILL)
        self.none_within(survivor, "cognition_notice", 2.5)
        self.assertEqual(child.wait(timeout=3), -signal.SIGKILL)
        self.assertEqual(self.journal()["possible_body"], source["token"])
        self.assertEqual(self.requests(), [])
        OBSERVATIONS.append({"case": "quiet", "pid": child.pid, "provider_requests": 0})



def host_child():
    """A separate process owns its socket and waits for controlled local input."""
    settings = json.loads(sys.stdin.readline())
    peer = cognition.NoticePeer(Path(settings["socket"]), settings["name"], settings["features"])
    context = peer.context(project=settings["project"])
    token = peer.acquire() if settings.get("body") else None
    if token:
        peer.send(dict(type="presented", token=token))
    stat = kernel_state(os.getpid())
    print(json.dumps({"ready": True, "pid": os.getpid(), "start_ticks": stat["start_ticks"],
                      "context": context, "token": token}), flush=True)
    for line in sys.stdin:
        action = json.loads(line)["action"]
        if action == "close_socket":
            peer.close()
            print(json.dumps({"socket_closed": True, "pid_alive": True}), flush=True)
        elif action == "retire":
            peer.send(dict(type="withdraw_intent", connection_nonce=peer.nonce,
                           intent=1, previous_token=token))
            if token:
                peer.until("revoke")
                peer.send(dict(type="retired", token=token, presentation_serial=1))
                peer.until("retirement_accepted", lambda reply: reply["token"] == token)
            ready = peer.until("withdrawal_ready", lambda reply: reply["intent"] == 1)
            print(json.dumps({"retired": True, "withdrawal_ready": ready}), flush=True)
        elif action == "exit":
            return 0
        else:
            raise ValueError(action)
    return 0


def main():
    if sys.argv[1:] == ["--host-child"]:
        return host_child()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if sys.platform != "linux" or os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("launch on Linux with XDG_SESSION_ID=" + ipc.SESSION)
    ipc.BINARY = args.binary.resolve(strict=True)
    names = [name for name in HostExitContracts.__dict__ if name.startswith("test_")]
    result = unittest.TextTestRunner(verbosity=2).run(
        unittest.TestSuite(HostExitContracts(name) for name in names)
    )
    report = {
        "passed": result.wasSuccessful(), "tests": result.testsRun,
        "binary_sha256": hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest(),
        "test_source_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "observations": OBSERVATIONS,
        "scope": "actual Linux processes and peer credentials with declared presentation fixtures",
        "failures": [{"case": str(case), "traceback": trace}
                     for case, trace in result.failures + result.errors],
    }
    args.report.write_text(json.dumps(report, indent=2) + "\n")
    return int(not result.wasSuccessful())


if __name__ == "__main__":
    raise SystemExit(main())
