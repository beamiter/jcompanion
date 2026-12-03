#!/usr/bin/env python3
"""Authenticated Workspace jsh receipts through the normal coordinator poller."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import time
import unittest

import handoff_workspace_recovery as recovery
import ipc_contracts as ipc


JSH = None
OBSERVATIONS = []


class ShellValidation(recovery.Recovery):
    def wait_shell_receipt(self, operation, attempt):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            row = self.wait_op(operation, "running")
            proof = row["binding"].get("shell_validation")
            if proof and proof["validation_attempt"] == attempt:
                return row, proof
            time.sleep(.02)
        self.fail("the authenticated Workspace shell receipt was not retained")

    def exercise_exit(self, exit_code):
        self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        operation = handoff["operation_id"]
        marker = self.root / "validation-count"
        recipe = {"shell": str(JSH), "command": (
            "printf 'validated\\n' >> " + shlex.quote(str(marker)) + f"; exit {exit_code}"
        )}
        task, profile, session, _ = self.launch_fixture(
            handoff, correct_revision=True, validation=recipe, save_without_launch=True,
        )
        saved = self.workspace_command({"InspectNative": {"id": session}})["Native"]["snapshot"]
        attached = self.workspace_command({"AttachNative": {
            "id": session, "incarnation": saved["incarnation"], "view": "shell-validation-review",
        }})["Native"]
        control = attached["control"]
        self.expected_task_starts = 1
        self.act(control, {"Resume": {
            "context": {"search_path": f"{self.root / 'bin'}:{os.defpath}",
                        "codex_home": str(self.root / "codex"), "claude_home": str(profile),
                        "environment": []},
            "policy": {"share_command_context": True, "redact_secrets": True},
        }})
        self.await_native(session, lambda s: s["live"] and (profile / "invocations").is_file())
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": task})
        before = self.wait_op(operation, "running")
        (profile / "release").touch()
        ended = self.await_native(session, lambda s: s["can_prompt"] or not s["ownership_locked"])
        if ended["ownership_locked"]:
            self.act(control, "Finish")
        ready = self.await_native(session, lambda s: s["can_start_validation"] and not s["ownership_locked"])
        self.act(control, {"Validate": {"expected_sequence": ready["sequence"]}})
        expected = "passed" if exit_code == 0 else "failed"
        validated = self.await_native(session, lambda s: (
            s["task"]["validation"]["status"] == expected and not s["ownership_locked"]
        ))
        row, proof = self.wait_shell_receipt(operation, 1)
        self.assertEqual(proof["origin_operation_id"], operation)
        self.assertEqual(proof["exit_code"], exit_code)
        self.assertEqual(proof["run_id"], validated["validation"]["run_id"])
        self.assertEqual(row["binding"]["reports"], before["binding"]["reports"])
        self.assertIsNone(row["op"]["receipt"], "shell provenance cannot accept the task")
        self.assertEqual(marker.read_text().splitlines(), ["validated"])
        evidence = self.workspace_command({"InspectEvaHandoffWithShellValidation": {
            "binding": self.fixture_draft["task"]["eva_handoff"],
        }})["EvaHandoff"]["evidence"]
        self.assertEqual(evidence["shell_validation"], proof)
        legacy = self.workspace_command({"InspectEvaHandoffByOperation": {
            "binding": self.fixture_draft["task"]["eva_handoff"],
        }})["EvaHandoff"]["evidence"]
        self.assertEqual(evidence["validation"], legacy["validation"],
                         "shell provenance changed the existing validation projection")
        self.assertNotIn("shell_validation", legacy)
        self.assertNotIn("validated", json.dumps(proof))
        ledger = self.profile / "operations.json"
        before_replay = ledger.read_bytes()
        time.sleep(1.2)
        self.assertEqual(ledger.read_bytes(), before_replay, "exact poll replay rewrote the ledger")
        self.crash_coordinator()
        self.start()
        self.host("shell-proof-observer")
        restored, restored_proof = self.wait_shell_receipt(operation, 1)
        self.assertEqual(restored_proof, proof)
        self.assertIsNone(restored["op"]["receipt"])
        self.assertEqual(marker.read_text().splitlines(), ["validated"])
        self.assertEqual(json.loads(ledger.read_text())["schema"], 5)
        self.assertEqual(len((profile / "invocations").read_text().splitlines()), 1)
        OBSERVATIONS.append({
            "exit_code": exit_code, "operation_id": operation, "task_id": task,
            "shell_validation": proof, "active_origin_retained": True,
            "privacy_validation": evidence["validation"], "restart_retained": True,
            "stable_replay": True, "validation_executions": 1, "task_provider_starts": 1,
            "lifecycle_state": restored["op"]["state"],
        })

    def test_zero_exit_receipt_is_retained_while_origin_remains_connected(self):
        self.exercise_exit(0)

    def test_nonzero_exit_receipt_is_retained_without_accepting_the_task(self):
        self.exercise_exit(7)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--workspace-binary", type=Path, required=True)
    parser.add_argument("--jsh", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error(f"launch with XDG_SESSION_ID={ipc.SESSION}")
    ipc.BINARY = args.binary.resolve(strict=True)
    recovery.WORKSPACE_BINARY = args.workspace_binary.resolve(strict=True)
    global JSH
    JSH = args.jsh.resolve(strict=True)
    suite = unittest.TestSuite(ShellValidation(name) for name in ShellValidation.__dict__
                               if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    sha = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
    args.report.write_text(json.dumps({
        "schema": "eva-workspace-shell-validation/v1", "passed": result.wasSuccessful(),
        "tests": result.testsRun, "real_provider_calls": 0,
        "binary_sha256": {"jcompaniond": sha(ipc.BINARY),
                          "jterm-sessiond": sha(recovery.WORKSPACE_BINARY), "jsh": sha(JSH)},
        "observations": OBSERVATIONS,
        "failures": [{"test": str(test), "traceback": trace}
                     for test, trace in result.failures + result.errors],
    }, indent=2) + "\n")
    return int(not result.wasSuccessful())


if __name__ == "__main__":
    raise SystemExit(main())
