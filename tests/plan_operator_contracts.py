#!/usr/bin/env python3
"""Official local CLI and shared controller over real private daemon IPC."""
import argparse
from collections import deque
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import unittest

import plan_runtime_contracts as runtime
import ipc_contracts as legacy


class OperatorPeer(legacy.Peer):
    def __init__(self, path):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.settimeout(3)
        self.socket.connect(str(path))
        self.name, self.boot, self.seq = "operator-fixture", "", 0
        self.clocked = False
        self.pending = deque()
        self.send(dict(type="operator_hello"))
        self.boot = self.until("operator_accepted")["boot_id"]


class OperatorContracts(runtime.PlanContracts):
    def cli(self, mode, plan_id, context, digest=None):
        context_file = self.root / "operator-context.json"
        context_file.write_text(json.dumps(context))
        command = [str(legacy.BINARY), mode, plan_id, "--context", str(context_file), "--socket", str(self.path)]
        if digest is not None:
            command += ["--confirm-digest", digest]
        return subprocess.run(command, env=self.env, capture_output=True, text=True, timeout=20)

    def test_official_cli_displays_exact_proof_and_requires_observed_digest(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "operator-task"})
        self.status(host, operation, "operator-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        before = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        review = self.cli("--plan-review", plan_id, context)
        self.assertEqual(review.returncode, 0, review.stderr)
        data = json.loads(review.stdout)
        self.assertEqual(data["context"], context)
        self.assertEqual(data["plan_id"], plan_id)
        fix = next(node for node in data["nodes"] if node["node_id"] == "fix")
        self.assertEqual(fix["operation_id"], operation)
        self.assertEqual(fix["proof"]["origin"], context)
        self.assertEqual(fix["proof"]["task_id"], "operator-task")
        self.assertEqual(fix["proof"]["owner_state"], "succeeded")
        self.assertGreaterEqual(fix["proof"]["report_revision"], 2)
        self.assertEqual(fix["proof"]["receipt"], dict(executor=context["host_id"], reference="operator-task", verified=True))
        digest = data["retirement_digest"]
        self.assertEqual(digest, self.read_plan(host, context, plan_id)["retirement_digest"])
        for name, content in before.items():
            self.assertEqual((self.profile / name).read_bytes(), content)
        missing = self.cli("--plan-retire", plan_id, context)
        self.assertNotEqual(missing.returncode, 0)
        self.assertEqual(missing.stdout, "")
        wrong = self.cli("--plan-retire", plan_id, context, "0" * 64)
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("confirmation does not match", wrong.stderr)
        self.assertEqual(json.loads(wrong.stdout)["retirement_digest"], digest)
        for name, content in before.items():
            self.assertEqual((self.profile / name).read_bytes(), content)
        retired = self.cli("--plan-retire", plan_id, context, digest)
        self.assertEqual(retired.returncode, 0, retired.stderr)
        self.assertEqual(json.loads(retired.stdout)["retirement_digest"], digest)
        self.assertIn("plan_retired " + plan_id, retired.stderr)
        host.send(dict(type="plan_read", context=context, plan_id=plan_id))
        self.assertEqual(host.until("plan_result")["status"], "plan_not_found")

    def test_normal_cli_refuses_wrong_context_and_stale_revision_digest(self):
        host, context, _, plan_id = self.prepare()
        original = self.cli("--plan-review", plan_id, context)
        self.assertEqual(original.returncode, 0, original.stderr)
        digest = json.loads(original.stdout)["retirement_digest"]
        foreign = dict(context, project_id="other-project")
        wrong = self.cli("--plan-retire", plan_id, foreign, digest)
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("plan_scope_mismatch", wrong.stderr)
        revised = dict(context, revision=context["revision"] + 1)
        stale = self.cli("--plan-retire", plan_id, revised, digest)
        self.assertNotEqual(stale.returncode, 0)
        fresh_review = json.loads(stale.stdout)
        self.assertEqual(fresh_review["context"], revised)
        self.assertNotEqual(fresh_review["retirement_digest"], digest)
        self.assertIn("confirmation does not match", stale.stderr)
        self.assertEqual(self.view(host, context, plan_id)["fix"]["state"], "ready")
        retired = self.cli("--plan-retire", plan_id, revised, fresh_review["retirement_digest"])
        self.assertEqual(retired.returncode, 0, retired.stderr)
        self.assertEqual(json.loads(retired.stdout)["context"], revised)

    def test_operator_role_cannot_dispatch_change_policy_or_claim_devices(self):
        host, context, proposal, plan_id = self.prepare()
        operator = OperatorPeer(self.path)
        self.peers.append(operator)
        requests = [dict(type="provider_set_mode", mode="local"), dict(type="memory_pause", paused=True),
            dict(type="session_lock", locked=True),
            dict(type="cognition_proposal_approve", context=context, proposal_id=proposal["proposal_id"], digest=proposal["digest"]),
            dict(type="plan_create", context=context, plan_json=self.read_plan(host, context, plan_id)["plan_json"])]
        for request in requests:
            operator.send(request)
            self.assertEqual(operator.until("operation_error")["reason"], "operator_plan_review_only")
        self.assertEqual(self.ops(), [])
        host.send(dict(type="plan_read", context=context, plan_id=plan_id))
        legacy_view = host.until("plan_view")
        self.assertNotIn("evidence_digest", legacy_view)
        self.assertTrue(all("proof" not in node for node in legacy_view["nodes"]))
        operator.send(dict(type="plan_read", context=context, plan_id=plan_id))
        self.assertEqual(operator.until("plan_view")["plan_id"], plan_id)
        operator.send(dict(type="hello", host=dict(id=operator.name, incarnation=1,
            surface_id="operator-claim", retirement="none")))
        self.assertEqual(operator.until("rejected")["reason"], "duplicate_hello")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "composer_closed"})
        self.wait_op(operation, "cancelled")

    def test_official_cli_shows_unresolved_owner_proof_without_retirement(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        host.close()
        self.peers.remove(host)
        self.wait_op(operation, "unknown")
        before = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        reviewed = self.cli("--plan-review", plan_id, context)
        self.assertEqual(reviewed.returncode, 0, reviewed.stderr)
        data = json.loads(reviewed.stdout)
        node = next(node for node in data["nodes"] if node["node_id"] == "fix")
        self.assertEqual(node["state"], "unknown")
        self.assertEqual(node["proof"]["owner_state"], "unknown")
        self.assertEqual(node["proof"]["origin"], context)
        self.assertIsNone(data["retirement_digest"])
        refused = self.cli("--plan-retire", plan_id, context, "0" * 64)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("unresolved owner evidence", refused.stderr)
        for name, content in before.items():
            self.assertEqual((self.profile / name).read_bytes(), content)

    def test_official_cli_reads_all_bounded_proof_pages_for_large_plan(self):
        host, context, _, _ = self.prepare()
        graph = dict(schema_version=1, tasks=[dict(id=f"node-{index}-" + '"' * 180,
            role="coding", description="Reviewed unsent task", dependencies=[]) for index in range(32)])
        encoded = json.dumps(graph, separators=(",", ":"))
        self.assertLessEqual(len(encoded), 16 * 1024)
        host.send(dict(type="plan_create", context=context, plan_json=encoded))
        saved = host.until("plan_result")
        self.assertEqual(saved["status"], "plan_saved")
        plan_id = saved["plan_id"]
        review = self.cli("--plan-review", plan_id, context)
        self.assertEqual(review.returncode, 0, review.stderr)
        data = json.loads(review.stdout)
        self.assertEqual(len(data["nodes"]), 32)
        self.assertEqual(data["plan"], graph)
        self.assertEqual(self.ops(), [])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(OperatorContracts(name) for name in OperatorContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
