#!/usr/bin/env python3
"""Run the coordinator and real session host together with local provider fixtures."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import socket
import subprocess
import time
import unittest
import uuid

import delegation_contracts as delegation
import ipc_contracts as ipc


WORKSPACE_BINARY = None


class Recovery(delegation.DelegationContracts):
    def start(self):
        self.workspace = self.root / "workspace"
        self.env["JTERM_WORKSPACE_STATE_DIR"] = str(self.workspace)
        super().start()

    def start_workspace(self):
        process = subprocess.Popen(
            [str(WORKSPACE_BINARY), "--jterm-session-host"],
            env={"HOME": str(self.root), "PATH": os.defpath,
                 "JTERM_WORKSPACE_STATE_DIR": str(self.workspace)},
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.addCleanup(self.stop_workspace, process)
        deadline = time.monotonic() + 5
        while True:
            try:
                self.workspace_command("Refresh")
                return process
            except OSError:
                self.assertLess(time.monotonic(), deadline, "the real workspace host did not listen")
                time.sleep(.02)

    @staticmethod
    def stop_workspace(process):
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)

    def workspace_command(self, command):
        packet = {"Command": {"version": 2, "command": command}}
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(5)
            client.connect(str(self.workspace / "run/host.sock"))
            client.sendall(json.dumps(packet).encode() + b"\n")
            with client.makefile("rb") as reader:
                reply = json.loads(reader.readline(4 * 1024 * 1024))
        self.assertIn("Ok", reply["Reply"], reply)
        return reply["Reply"]["Ok"]

    def launch_fixture(self, handoff, *, correct_revision, validation=None, save_without_launch=False):
        repo, worktree, profile, bin_dir = (
            self.root / part for part in ("repository", "managed/isolated", "claude", "bin")
        )
        for directory in (repo, worktree.parent, profile, bin_dir):
            directory.mkdir(mode=0o700)

        def git(*args):
            return subprocess.check_output(["git", "-C", str(repo), *args], stderr=subprocess.STDOUT).decode().strip()

        git("init", "--quiet")
        (repo / "fixture").write_text("local fixture\n")
        git("add", "fixture")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "fixture")
        base = git("rev-parse", "HEAD")
        git("worktree", "add", "--quiet", "-b", "eva-review", str(worktree), base)
        fake = bin_dir / "claude"
        fake.write_text("""#!/usr/bin/python3
import json, os, pathlib, sys, time
root = pathlib.Path(os.environ['CLAUDE_CONFIG_DIR'])
agent_id = sys.argv[sys.argv.index('--session-id') + 1]
with (root / 'invocations').open('a') as output: output.write(agent_id + '\\n')
print(json.dumps({'type':'system', 'subtype':'init', 'session_id':agent_id}), flush=True)
print(json.dumps({'type':'assistant','message':{'content':[{'type':'text','text':'Fixture diagnosis'}]}}), flush=True)
deadline = time.monotonic() + 30
while not (root / 'release').exists() and time.monotonic() < deadline: time.sleep(.02)
print(json.dumps({'type':'result','subtype':'success','is_error':False,'result':'Fixture review'}), flush=True)
""")
        fake.chmod(0o700)
        self.addCleanup(lambda: (profile / "release").touch())
        now = int(time.time() * 1000)
        context = handoff["context"]
        task_id = str(uuid.uuid4())
        task = {
            "id": task_id,
            "title": "Inspect an isolated fixture",
            "provider": "claude",
            "status": "created",
            "repo_root": str(repo), "worktree_path": str(worktree),
            "branch": "eva-review", "base_commit": base,
            "source": None, "source_context": None,
            "brief": {"goal": "Inspect the fixture without modifying it", "validation": validation},
            "eva_handoff": {
                "operation_id": handoff["operation_id"],
                "origin_host_id": context["host_id"],
                "project_id": context["project_id"],
                "origin_revision": context["revision"] + int(not correct_revision),
            },
            "created_at_ms": now, "updated_at_ms": now,
        }
        if save_without_launch:
            saved = self.workspace_command({"SaveEvaDraft": {"draft": {
                "namespace": "eva:fixture", "task": task, "source_profile": str(profile),
            }}})["Native"]
            self.assertIsNone(saved["control"])
            self.assertEqual(saved["snapshot"]["task"]["status"], "created")
            return task_id, profile, saved["snapshot"]["id"], None
        launched = self.workspace_command({"StartNative": {"launch": {
            "namespace": "eva:fixture", "task": task, "view": "test-origin",
            "policy": {"share_command_context": True, "redact_secrets": True},
            "context": {"search_path": f"{bin_dir}:{os.defpath}", "codex_home": str(self.root / "codex"),
                        "claude_home": str(profile), "environment": []},
        }}})["Native"]
        session = launched["snapshot"]["id"]
        deadline = time.monotonic() + 10
        while True:
            snapshot = self.workspace_command({"InspectNative": {"id": session}})["Native"]["snapshot"]
            if snapshot["live"] and (profile / "invocations").is_file():
                return task_id, profile, session, launched["control"]
            self.assertLess(time.monotonic(), deadline, snapshot)
            time.sleep(.02)

    def await_native(self, session, condition):
        deadline = time.monotonic() + 10
        while True:
            snapshot = self.workspace_command({"InspectNative": {"id": session}})["Native"]["snapshot"]
            if condition(snapshot):
                return snapshot
            self.assertLess(time.monotonic(), deadline, snapshot)
            time.sleep(.02)

    def act(self, control, action):
        return self.workspace_command({"ControlNative": {
            "control": control, "operation": str(uuid.uuid4()), "action": action,
        }})

    def test_exact_workspace_evidence_survives_gui_loss_until_workspace_crashes(self):
        workspace = self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        task_id, profile, _, _ = self.launch_fixture(handoff, correct_revision=True)
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        created = self.wait_op(op, "running")["binding"]["reports"]
        host.close()
        self.peers.remove(host)
        deadline = time.monotonic() + 5
        while True:
            row = self.wait_op(op, "running")
            if row["binding"]["reports"] >= created + 2:
                break
            self.assertLess(time.monotonic(), deadline, row)
            time.sleep(.02)
        self.stop()
        self.start()
        self.host("recovered-observer")
        recovered = self.wait_op(op, "running")
        self.assertGreater(recovered["binding"]["reports"], row["binding"]["reports"])
        self.stop_workspace(workspace)
        self.wait_op(op, "unknown")
        self.start_workspace()
        context = handoff["context"]
        proof = self.workspace_command({"InspectEvaHandoff": {
            "id": None, "task_id": task_id,
            "binding": {"operation_id": op, "origin_host_id": context["host_id"],
                        "project_id": context["project_id"], "origin_revision": context["revision"]},
        }})["EvaHandoff"]["evidence"]
        self.assertIsNone(proof["status"], "a crashed execution cannot become a proved failure or success")
        self.assertIsNone(proof["validation"])
        self.wait_op(op, "unknown")
        (profile / "release").touch()
        self.assertEqual(len((profile / "invocations").read_text().splitlines()), 1)

    def test_wrong_origin_revision_keeps_the_task_unknown(self):
        self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        task_id, profile, _, _ = self.launch_fixture(handoff, correct_revision=False)
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        self.wait_op(op, "running")
        host.close()
        self.peers.remove(host)
        lost = self.wait_op(op, "unknown")
        time.sleep(1.2)
        self.assertEqual(self.wait_op(op, "unknown")["binding"], lost["binding"])
        (profile / "release").touch()
        self.assertEqual(len((profile / "invocations").read_text().splitlines()), 1)

    def test_draft_recovers_when_gui_and_daemon_exit_before_created_receipt(self):
        workspace = self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        self.receipt(host, op, {"outcome": "composer_opened"})
        task_id, profile, session, _ = self.launch_fixture(
            handoff, correct_revision=True, save_without_launch=True,
        )
        self.assertIsNone(self.wait_op(op, "dispatched")["binding"]["created"])
        self.stop_workspace(workspace)
        self.stop()
        self.start()
        self.wait_op(op, "unknown")
        self.start_workspace()
        attached = self.wait_op(op, "running")
        self.assertEqual(attached["binding"]["created"], task_id)
        self.assertIsNone(attached["op"]["receipt"])
        self.assertEqual(self.await_native(session, lambda row: not row["ownership_locked"])["task"]["status"], "created")
        self.assertFalse((profile / "invocations").exists())

    def test_real_validation_settles_the_same_handoff_after_review(self):
        self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        marker = self.root / "validation-runs"
        recipe = {"shell": "/bin/sh", "command": (
            "test -f fixture && printf 'validated\\n' >> " + shlex.quote(str(marker))
        )}
        task_id, profile, session, control = self.launch_fixture(
            handoff, correct_revision=True, validation=recipe,
        )
        self.assertIsNotNone(control)
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        self.wait_op(op, "running")
        host.close()
        self.peers.remove(host)

        (profile / "release").touch()
        ended = self.await_native(session, lambda s: s["can_prompt"] or not s["ownership_locked"])
        if ended["ownership_locked"]:
            self.act(control, "Finish")
        ready = self.await_native(session, lambda s: s["can_start_validation"] and not s["ownership_locked"])
        self.assertFalse(marker.exists())
        self.act(control, {"Validate": {"expected_sequence": ready["sequence"]}})
        validated = self.await_native(session, lambda s: (
            s["task"]["validation"]["status"] == "passed" and not s["ownership_locked"]
        ))
        self.assertEqual(validated["task"]["id"], task_id)
        self.assertEqual(validated["task"]["status"], "ready_for_review")
        self.assertEqual(marker.read_text().splitlines(), ["validated"])
        self.assertTrue(validated["validation"]["evidence"]["unchanged_after_run"])
        before_restart = self.wait_op(op, "running")
        self.assertIsNone(before_restart["op"]["receipt"])

        self.stop()
        self.start()
        self.host("verified-workspace-observer")
        deadline = time.monotonic() + 5
        while True:
            recovered = self.wait_op(op, "running")
            if recovered["binding"]["reports"] > before_restart["binding"]["reports"]:
                break
            self.assertLess(time.monotonic(), deadline, recovered)
            time.sleep(.02)
        self.assertIsNone(recovered["op"]["receipt"])
        inspection = self.workspace_command({"InspectResult": {"id": session}})["Result"]["report"]
        self.assertTrue(inspection["validation_current"])
        self.act(control, {"MutateTask": {
            "expected_sequence": validated["sequence"], "mutation": "Complete",
        }})
        receipt = self.wait_op(op, "succeeded")["op"]["receipt"]
        self.assertEqual(receipt["reference"], task_id)
        self.assertTrue(receipt["verified"])
        self.assertEqual(marker.read_text().splitlines(), ["validated"])
        self.assertEqual(len((profile / "invocations").read_text().splitlines()), 1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--workspace-binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error(f"launch with XDG_SESSION_ID={ipc.SESSION}")
    ipc.BINARY = args.binary.resolve(strict=True)
    global WORKSPACE_BINARY
    WORKSPACE_BINARY = args.workspace_binary.resolve(strict=True)
    names = sorted(name for name in Recovery.__dict__ if name.startswith("test_"))
    suite = unittest.TestSuite(Recovery(name) for name in names)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps({
        "schema": 1, "scope": __doc__, "passed": result.wasSuccessful(), "tests": result.testsRun,
        "test_cases": names,
        "daemon_sha256": hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest(),
        "workspace_sha256": hashlib.sha256(WORKSPACE_BINARY.read_bytes()).hexdigest(),
    }, indent=2) + "\n")
    return int(not result.wasSuccessful())


if __name__ == "__main__":
    raise SystemExit(main())
