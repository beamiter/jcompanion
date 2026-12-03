#!/usr/bin/env python3
"""Synthetic real-daemon IPC for explicit DAG selection and handoff receipts."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import unittest

import delegation_contracts as delegation
import ipc_contracts as legacy


class PlanContracts(delegation.DelegationContracts):
    def prepare(self, responses=2, tasks=None, **config):
        self.provider([{"status": 200, "body": delegation.offer()} for _ in range(responses)], **config)
        host = self.host("plan-host")
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        self.assertEqual(self.ask(host, context, "plan-turn")["status"], "generated")
        proposal = host.until("cognition_proposal")["proposal"]
        if tasks is None:
            tasks = [
                dict(id="fix", role="coding", description="Investigate build", dependencies=[]),
                dict(id="verify", role="testing", description="Verify build", dependencies=["fix"]),
            ]
        plan = dict(schema_version=1, tasks=tasks)
        host.send(dict(type="plan_create", context=context, plan_json=json.dumps(plan)))
        reply = host.until("plan_result")
        self.assertEqual(reply["status"], "plan_saved")
        self.plan_proposal = proposal
        return host, context, proposal, reply["plan_id"]

    def read_plan(self, host, context, plan_id):
        host.send(dict(type="plan_read", context=context, plan_id=plan_id))
        return host.until("plan_view")

    def view(self, host, context, plan_id):
        return {node["node_id"]: node for node in self.read_plan(host, context, plan_id)["nodes"]}

    def retire(self, host, context, plan_id, digest):
        host.send(dict(type="plan_retire", context=context, plan_id=plan_id, digest=digest))
        return host.until("plan_result")["status"]

    def select(self, host, context, plan_id, node, proposal=None):
        proposal = proposal or self.plan_proposal
        host.send(dict(type="plan_select", context=context, plan_id=plan_id, node_id=node,
                       proposal_id=proposal["proposal_id"], digest=proposal["digest"]))
        return host.until("plan_result")["status"]

    def approve(self, host, context, proposal):
        host.send(dict(type="cognition_proposal_approve", context=context,
                       proposal_id=proposal["proposal_id"], digest=proposal["digest"]))
        return self.result(host, proposal["proposal_id"])

    def test_explicit_selection_and_verified_receipt_unlock_the_next_node(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "verify"), "plan_node_not_ready")
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.ops(), [], "selection creates no operation")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        handoff = host.until("agent_handoff")["handoff"]
        self.assertTrue(handoff["goal"].startswith("Plan role: coding\nPlan task: Investigate build\n"))
        operation = handoff["operation_id"]
        nodes = self.view(host, context, plan_id)
        self.assertEqual(nodes["fix"]["operation_id"], operation)
        self.assertEqual(nodes["verify"]["state"], "blocked")
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "fixture-task"})
        self.status(host, operation, "fixture-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        nodes = self.view(host, context, plan_id)
        self.assertEqual(nodes["fix"]["state"], "completed")
        self.assertEqual(nodes["verify"]["state"], "ready")
        self.assertEqual(self.select(host, context, plan_id, "fix"), "proposal_stale")
        other = self.host("other-plan-host")
        other_context = other.context(project="alpha")
        other.send(dict(type="plan_read", context=other_context, plan_id=plan_id))
        self.assertEqual(other.until("plan_result")["status"], "plan_scope_mismatch")

    def test_unrelated_approval_in_same_context_cannot_bind_or_dispatch(self):
        host, context, original, plan_id = self.prepare()
        self.assertEqual(self.ask(host, context, "another-plan-turn")["status"], "generated")
        unrelated = host.until("cognition_proposal")["proposal"]
        self.assertNotEqual(original["proposal_id"], unrelated["proposal_id"])
        self.assertEqual(self.select(host, context, plan_id, "fix", original), "plan_node_selected")
        self.assertEqual(self.approve(host, context, unrelated), "plan_approval_mismatch")
        self.assertEqual(self.ops(), [])
        self.assertEqual(self.view(host, context, plan_id)["fix"]["state"], "ready")
        self.assertEqual(self.select(host, context, plan_id, "fix", original), "plan_node_selected")
        self.assertEqual(self.approve(host, context, original), "handoff_sent")
        self.assertEqual(len(self.ops()), 1)

    def test_completed_proof_survives_ordinary_operation_pruning_and_restart(self):
        host, context, proposal, plan_id = self.prepare(
            responses=140, max_requests_per_session=256, daily_budget_usd=100.0)
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "retained-task"})
        self.status(host, operation, "retained-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        # Upgrade a pre-retention owner ledger and existing plan binding.
        # The coordinator must pin its exact evidence before any new dispatch.
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        ledger_path = self.profile / "operations.json"
        legacy_ledger = json.loads(ledger_path.read_text())
        legacy_ledger["schema"] = 2
        legacy_ledger.pop("retained")
        legacy_ledger.pop("plan_pins")
        for record in legacy_ledger["records"]:
            if record["binding"] is not None:
                record["binding"].pop("terminal_detail", None)
        ledger_path.write_text(json.dumps(legacy_ledger))
        self.start()
        host = self.host("plan-host")
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        self.assertEqual(self.view(host, context, plan_id)["fix"]["state"], "completed")
        for index in range(130):
            self.assertEqual(self.ask(host, context, f"pressure-{index}")["status"], "generated")
            other = host.until("cognition_proposal")["proposal"]
            self.assertEqual(self.approve(host, context, other), "handoff_sent")
            other_operation = host.until("agent_handoff")["handoff"]["operation_id"]
            self.receipt(host, other_operation, {"outcome": "composer_closed"})
            self.wait_op(other_operation, "cancelled")
        ledger = json.loads((self.profile / "operations.json").read_text())
        self.assertEqual(len(ledger["records"]), 128)
        self.assertFalse(any(row["op"]["operation_id"] == operation for row in ledger["records"]))
        self.assertEqual(ledger["retained"][operation]["binding"]["created"], "retained-task")
        self.assertEqual(self.view(host, context, plan_id)["verify"]["state"], "ready")
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        again = self.host("plan-host")
        context = again.context("build", "alpha")
        nodes = self.view(again, context, plan_id)
        self.assertEqual(nodes["fix"]["operation_id"], operation)
        self.assertEqual(nodes["fix"]["state"], "completed")
        self.assertEqual(nodes["verify"]["state"], "ready")
        digest = self.read_plan(again, context, plan_id)["retirement_digest"]
        self.assertEqual(self.retire(again, context, plan_id, digest), "plan_retired")
        retired_ledger = json.loads((self.profile / "operations.json").read_text())
        self.assertEqual(len(retired_ledger["records"]), 128)
        self.assertNotIn(operation, retired_ledger["retained"])
        self.assertNotIn(operation, retired_ledger["plan_pins"])

    def test_reviewed_retirement_reuses_slots_and_cancels_only_its_selected_proposal(self):
        host, context, proposal, plan_id = self.prepare()
        graph = self.read_plan(host, context, plan_id)["plan_json"]
        ids = [plan_id]
        for _ in range(15):
            host.send(dict(type="plan_create", context=context, plan_json=graph))
            saved = host.until("plan_result")
            self.assertEqual(saved["status"], "plan_saved")
            ids.append(saved["plan_id"])
        host.send(dict(type="plan_create", context=context, plan_json=graph))
        self.assertEqual(host.until("plan_result")["status"], "plan_store_full")
        digest = self.read_plan(host, context, plan_id)["retirement_digest"]
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.retire(host, context, plan_id, "0" * 64), "plan_retirement_stale")
        foreign = dict(context, project_id="another-project")
        self.assertEqual(self.retire(host, foreign, plan_id, digest), "stale_context")
        self.assertEqual(self.retire(host, context, "plan-unknown", digest), "plan_not_found")
        self.assertEqual(self.retire(host, context, plan_id, digest), "plan_retired")
        self.assertEqual(self.approve(host, context, proposal), "proposal_stale")
        self.assertEqual(self.ops(), [])
        for retired in ids[1:4]:
            digest = self.read_plan(host, context, retired)["retirement_digest"]
            self.assertEqual(self.retire(host, context, retired, digest), "plan_retired")
        replacements = []
        for _ in range(4):
            host.send(dict(type="plan_create", context=context, plan_json=graph))
            saved = host.until("plan_result")
            self.assertEqual(saved["status"], "plan_saved")
            replacements.append(saved["plan_id"])
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        again = self.host("plan-host")
        context = again.context("build", "alpha")
        for retired in ids[:4]:
            again.send(dict(type="plan_read", context=context, plan_id=retired))
            self.assertEqual(again.until("plan_result")["status"], "plan_not_found")
        self.assertEqual(self.view(again, context, replacements[0])["fix"]["state"], "ready")
        again.send(dict(type="plan_create", context=context, plan_json=graph))
        self.assertEqual(again.until("plan_result")["status"], "plan_store_full")

    def test_restart_keeps_original_binding_unknown_and_refuses_replay(self):
        host, context, proposal, plan_id = self.prepare()
        old_retirement = self.read_plan(host, context, plan_id)["retirement_digest"]
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        again = self.host("plan-host")
        context = again.context("build", "alpha")
        nodes = self.view(again, context, plan_id)
        self.assertEqual(nodes["fix"]["operation_id"], operation)
        self.assertEqual(nodes["fix"]["state"], "unknown")
        self.assertEqual(nodes["verify"]["state"], "blocked")
        self.assertIsNone(self.read_plan(again, context, plan_id).get("retirement_digest"))
        self.assertEqual(self.retire(again, context, plan_id, old_retirement), "plan_retirement_unresolved")
        self.assertEqual(self.select(again, context, plan_id, "fix"), "proposal_stale")
        self.assertEqual(len([row for row in self.ops() if row["op"]["tool"] == "agent.handoff"]), 1)

    def test_binding_write_failure_recovers_cancelled_without_handoff_or_model_replay(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        blocked = self.profile / "plans.next"
        blocked.mkdir()
        self.assertEqual(self.approve(host, context, proposal), "plan_store_unavailable")
        self.assertFalse(any(reply["type"] == "agent_handoff" for reply in host.pending))
        op, = self.ops()
        operation = op["op"]["operation_id"]
        self.assertIsNone(op["binding"]["created"])
        blocked.rmdir()
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        again = self.host("plan-host")
        context = again.context("build", "alpha")
        view = self.read_plan(again, context, plan_id)
        nodes = {node["node_id"]: node for node in view["nodes"]}
        self.assertEqual(nodes["fix"]["operation_id"], operation)
        self.assertEqual(nodes["fix"]["state"], "cancelled")
        self.assertEqual(nodes["verify"]["state"], "blocked")
        self.assertEqual(self.retire(again, context, plan_id, view["retirement_digest"]), "plan_retired")
        self.assertFalse(any(reply["type"] == "agent_handoff" for reply in again.pending))
        self.assertEqual(len(self.ops()), 1)
        self.assertEqual(len(self.requests()), 1)

    def test_terminal_receipt_replay_after_restart_preserves_review_and_retirement(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "fixture-task"})
        self.status(host, operation, "fixture-task", "completed", "passed")
        self.wait_op(operation, "succeeded")

        def review(peer, scope):
            peer.send(dict(type="plan_review", context=scope, plan_id=plan_id))
            view = peer.until("plan_view")
            return view["evidence_digest"], view["retirement_digest"]

        reviewed = review(host, context)
        self.assertTrue(all(reviewed))
        path = self.profile / "operations.json"
        committed = path.read_bytes()
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        again = self.host("plan-host")
        same_context = again.context("build", "alpha")
        self.assertEqual(same_context, context)
        self.assertEqual(review(again, same_context), reviewed)

        self.receipt(again, operation, {"outcome": "task_created", "agent_task_id": "fixture-task"})
        self.status(again, operation, "fixture-task", "completed", "passed")
        # Review passes through the same ordered IPC stream after both replays.
        replayed = review(again, same_context)
        self.assertEqual(path.read_bytes(), committed)
        self.assertEqual(replayed, reviewed)

        self.status(again, operation, "fixture-task", "completed", "failed")
        self.assertEqual(again.until("operation_error")["reason"], "handoff_receipt_mismatch")
        self.status(again, operation, "another-task", "completed", "passed")
        self.assertEqual(again.until("operation_error")["reason"], "handoff_task_mismatch")
        self.assertEqual(path.read_bytes(), committed)
        self.assertEqual(self.retire(again, same_context, plan_id, reviewed[1]), "plan_retired")
        self.assertEqual(len(self.requests()), 1)

    def test_restart_recovers_goal_after_terminal_ledger_commit_and_goal_write_failure(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "fixture-task"})
        self.wait_op(operation, "running")
        goals = self.profile / "goals.json"

        def handoff_goal():
            return next(goal for goal in json.loads(goals.read_text())["goals"]
                        if goal["task_id"] == operation)

        self.assertEqual(handoff_goal()["status"], "active")
        fault = self.profile / "goals.next"
        fault.mkdir()
        self.status(host, operation, "fixture-task", "completed", "passed")
        completed = self.wait_op(operation, "succeeded")
        self.assertTrue(completed["op"]["receipt"]["verified"])
        # The subsequent review crosses the same stream after the goal write attempt.
        self.assertEqual(self.view(host, context, plan_id)["fix"]["state"], "completed")
        self.assertEqual(handoff_goal()["status"], "active")
        ledger = (self.profile / "operations.json").read_bytes()
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        fault.rmdir()
        self.start()
        again = self.host("plan-host")
        same_context = again.context("build", "alpha")
        self.assertEqual(self.view(again, same_context, plan_id)["fix"]["state"], "completed")
        # Startup restores the watched result without another executor report.
        self.assertEqual(handoff_goal()["status"], "fulfilled")
        self.assertEqual(handoff_goal()["outcome"]["status"], "succeeded")
        self.assertEqual(handoff_goal()["outcome"]["revision"], completed["binding"]["reports"])
        self.assertEqual((self.profile / "operations.json").read_bytes(), ledger)
        self.assertEqual(len(self.requests()), 1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(PlanContracts(name) for name in PlanContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
