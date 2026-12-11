#!/usr/bin/env python3
"""Real host IPC for reviewed plan-node binding and separate opaque-ID approval."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import unittest
import uuid

import plan_runtime_contracts as runtime
import ipc_contracts as legacy
import goal_memory_contracts as goals
import delegation_contracts as delegation


class SelectionContracts(runtime.PlanContracts):
    def reviewed(self, host, context, plan_id):
        host.send(dict(type="plan_review", context=context, plan_id=plan_id))
        review = host.until("plan_view")
        offset = 0
        while True:
            host.send(dict(type="plan_proof_read", context=context, plan_id=plan_id,
                           digest=review["evidence_digest"], offset=offset))
            page = host.until("plan_proof_page")
            self.assertEqual(page["digest"], review["evidence_digest"])
            offset = page["next_offset"]
            if offset is None:
                break
        return review

    def typed_request(self, context, plan_id, proposal, review, node="fix", request_id=None):
        return dict(type="plan_select_reviewed", request_id=request_id or uuid.uuid4().hex,
            context=context, plan_id=plan_id, node_id=node, proposal_id=proposal["proposal_id"],
            proposal_digest=proposal["digest"], evidence_digest=review["evidence_digest"])

    def bind(self, host, request):
        host.send(request)
        receipt = host.until("plan_selection_result", lambda reply: reply["request_id"] == request["request_id"])
        for field in ("request_id", "context", "plan_id", "node_id", "proposal_id", "proposal_digest", "evidence_digest"):
            self.assertEqual(receipt[field], request[field])
        return receipt

    def approve_selection(self, host, context, selection_id):
        host.send(dict(type="plan_approve_selected", context=context, selection_id=selection_id))
        result = host.until("plan_approval_result", lambda reply: reply["selection_id"] == selection_id)
        self.assertEqual(result["context"], context)
        return result

    def another(self, host, context, turn="another-source"):
        self.assertEqual(self.ask(host, context, turn)["status"], "generated")
        return host.until("cognition_proposal")["proposal"]

    def test_parallel_nodes_receive_their_own_reviewed_role_and_task(self):
        tasks = [
            dict(id="fix", role="coding", description="修复构建错误", dependencies=[]),
            dict(id="verify", role="testing", description="Check the independent fixtures", dependencies=[]),
            dict(id="review", role="review", description="Review both verified results", dependencies=["fix", "verify"]),
        ]
        host, context, first, plan_id = self.prepare(responses=3, tasks=tasks)

        def handoff(node, proposal, prerequisites=None):
            review = self.reviewed(host, context, plan_id)
            selected = self.bind(host, self.typed_request(context, plan_id, proposal, review, node=node["id"]))
            self.assertEqual(selected["status"], "plan_node_selected")
            approved = self.approve_selection(host, context, selected["selection_id"])
            self.assertEqual(approved["status"], "handoff_sent")
            task = host.until("agent_handoff")["handoff"]
            authored = task["goal"]
            if prerequisites is not None:
                heading, evidence, authored = authored.split("\n", 2)
                self.assertEqual(heading, "Verified plan prerequisites")
                self.assertEqual(json.loads(evidence), prerequisites)
                self.assertTrue(authored.startswith("\n"))
                authored = authored[1:]
            self.assertEqual(authored,
                f"Plan role: {node['role']}\nPlan task: {node['description']}\n\n"
                f"Reviewed proposal:\n{proposal['change']['goal']}")
            record = self.wait_op(task["operation_id"], "dispatched")["op"]
            self.assertEqual(record["args_digest"], "sha256:" + hashlib.sha256(task["goal"].encode()).hexdigest())
            return task["operation_id"], selected["selection_id"]

        fix, first_selection = handoff(tasks[0], first)
        verify, _ = handoff(tasks[1], self.another(host, context, "independent-test-branch"))
        self.assertNotEqual(fix, verify)
        for operation, task_id in [(fix, "branch-fix"), (verify, "branch-verify")]:
            self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": task_id})
            self.wait_op(operation, "running")
        nodes = self.view(host, context, plan_id)
        self.assertEqual({name: item["state"] for name, item in nodes.items()},
            {"fix": "in_flight", "verify": "in_flight", "review": "blocked"})
        self.assertEqual(nodes["fix"]["operation_id"], fix)
        self.assertEqual(nodes["verify"]["operation_id"], verify)

        self.status(host, verify, "branch-fix", "completed", "passed")
        self.assertEqual(host.until("operation_error")["reason"], "handoff_task_mismatch")
        self.status(host, verify, "branch-verify", "completed", "passed")
        self.assertTrue(self.wait_op(verify, "succeeded")["op"]["receipt"]["verified"])
        self.assertEqual(self.view(host, context, plan_id)["review"]["state"], "blocked")
        self.status(host, fix, "branch-fix", "completed", "passed")
        self.assertTrue(self.wait_op(fix, "succeeded")["op"]["receipt"]["verified"])
        self.assertEqual(self.view(host, context, plan_id)["review"]["state"], "ready")

        review, _ = handoff(tasks[2], self.another(host, context, "review-verified-branches"), [
            dict(node_id="fix", operation_id=fix, task_id="branch-fix", executor="plan-host", report_revision=2),
            dict(node_id="verify", operation_id=verify, task_id="branch-verify", executor="plan-host", report_revision=2),
        ])
        self.assertEqual({row["op"]["operation_id"] for row in self.ops()}, {fix, verify, review})
        self.assertEqual(self.approve_selection(host, context, first_selection)["status"], "plan_selection_stale")
        self.receipt(host, review, {"outcome": "task_created", "agent_task_id": "branch-review"})
        self.status(host, review, "branch-review", "completed", "passed")
        self.assertTrue(self.wait_op(review, "succeeded")["op"]["receipt"]["verified"])
        self.assertEqual({item["state"] for item in self.view(host, context, plan_id).values()}, {"completed"})
        self.assertIsNotNone(self.read_plan(host, context, plan_id).get("retirement_digest"))
        self.assertEqual(len(self.ops()), 3)

    def test_unrepresentable_role_goal_does_not_create_an_operation(self):
        tasks = [dict(id="fix", role="research", description="é" * 2048, dependencies=[])]
        host, context, proposal, plan_id = self.prepare(tasks=tasks)
        request = self.typed_request(context, plan_id, proposal, self.reviewed(host, context, plan_id))
        selected = self.bind(host, request)
        self.assertEqual(selected["status"], "plan_node_selected")
        result = self.approve_selection(host, context, selected["selection_id"])
        self.assertEqual(result["status"], "plan_handoff_goal_invalid")
        self.assertEqual(self.ops(), [])
        self.assertEqual(self.view(host, context, plan_id)["fix"]["state"], "ready")
        self.assertEqual(self.approve(host, context, proposal), "plan_selection_requires_receipt")

    def test_exact_receipt_is_required_and_legacy_cannot_annul_typed_guard(self):
        host, context, proposal, plan_id = self.prepare()
        review = self.reviewed(host, context, plan_id)
        request = self.typed_request(context, plan_id, proposal, review)
        selected = self.bind(host, request)
        self.assertEqual(selected["status"], "plan_node_selected")
        selection = selected["selection_id"]
        self.assertEqual(self.bind(host, request)["selection_id"], selection)
        self.assertEqual(self.ops(), [])
        host.send(dict(type="plan_select", context=context, plan_id="plan-missing", node_id="fix",
                       proposal_id=proposal["proposal_id"], digest=proposal["digest"]))
        self.assertEqual(host.until("plan_result")["status"], "plan_not_found")
        self.assertEqual(self.select(host, context, plan_id, "fix", proposal), "plan_selection_requires_reviewed_route")
        self.assertEqual(self.bind(host, request)["selection_id"], selection)
        self.assertEqual(self.approve(host, context, proposal), "plan_selection_requires_receipt")
        wrong_context = dict(context, revision=context["revision"] + 1)
        self.assertEqual(self.approve_selection(host, wrong_context, selection)["status"], "stale_context")
        self.assertEqual(self.approve_selection(host, context, "selection-unknown")["status"], "plan_selection_stale")
        self.assertEqual(self.ops(), [])
        approved = self.approve_selection(host, context, selection)
        self.assertEqual(approved["status"], "handoff_sent")
        self.assertEqual(approved["proposal_id"], proposal["proposal_id"])
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.assertEqual(self.view(host, context, plan_id)["fix"]["operation_id"], operation)
        self.assertEqual(self.approve_selection(host, context, selection)["status"], "plan_selection_stale")
        self.assertIsNone(self.bind(host, request)["selection_id"])
        self.assertEqual(len(self.ops()), 1)

    def test_consumed_typed_selection_replay_after_restart_stays_stale(self):
        host, context, proposal, plan_id = self.prepare()
        review = self.reviewed(host, context, plan_id)
        selected = self.bind(host, self.typed_request(context, plan_id, proposal, review))
        self.assertEqual(selected["status"], "plan_node_selected")
        selection_id = selected["selection_id"]
        approved = self.approve_selection(host, context, selection_id)
        self.assertEqual(approved["status"], "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.wait_op(operation, "dispatched")
        self.assertEqual([row["op"]["operation_id"] for row in self.ops()], [operation])

        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()

        host = self.host(context["host_id"])
        current = host.context(context["task_id"], context["project_id"],
                               revision=context["revision"], pane=context["pane_id"])
        self.assertEqual(current, context)
        self.assertEqual(self.view(host, current, plan_id)["fix"]["operation_id"], operation)
        self.assertEqual(self.approve_selection(host, current, selection_id)["status"], "plan_selection_stale")
        self.assertEqual([row["op"]["operation_id"] for row in self.ops()], [operation])

    def test_unrelated_generic_approval_stays_unbound_and_preserves_selection(self):
        host, context, original, plan_id = self.prepare()
        unrelated = self.another(host, context)
        selected = self.bind(host, self.typed_request(context, plan_id, original, self.reviewed(host, context, plan_id)))
        self.assertEqual(self.approve(host, context, unrelated), "handoff_sent")
        unrelated_operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.assertIsNone(self.view(host, context, plan_id)["fix"]["operation_id"])
        result = self.approve_selection(host, context, selected["selection_id"])
        self.assertEqual(result["status"], "handoff_sent")
        bound_operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.assertNotEqual(bound_operation, unrelated_operation)
        self.assertEqual(self.view(host, context, plan_id)["fix"]["operation_id"], bound_operation)
        self.assertEqual(len(self.ops()), 2)

    def test_replaced_and_reused_selection_requests_cannot_resurrect_approval(self):
        host, context, first, plan_id = self.prepare()
        second = self.another(host, context)
        review = self.reviewed(host, context, plan_id)
        request_a = self.typed_request(context, plan_id, first, review)
        receipt_a = self.bind(host, request_a)
        request_b = self.typed_request(context, plan_id, second, review)
        receipt_b = self.bind(host, request_b)
        self.assertNotEqual(receipt_a["selection_id"], receipt_b["selection_id"])
        self.assertEqual(self.approve_selection(host, context, receipt_a["selection_id"])["status"], "plan_selection_stale")
        self.assertEqual(self.approve(host, context, first), "plan_selection_requires_receipt")
        self.assertEqual(self.bind(host, request_a)["status"], "plan_selection_stale")
        conflict = dict(request_b, node_id="verify")
        self.assertEqual(self.bind(host, conflict)["status"], "plan_selection_request_conflict")
        self.assertEqual(self.ops(), [])
        self.assertEqual(self.approve_selection(host, context, receipt_b["selection_id"])["status"], "handoff_sent")
        self.assertEqual(len(self.ops()), 1)

    def test_failed_binding_never_falls_back_to_generic_approval(self):
        host, context, proposal, plan_id = self.prepare()
        review = self.reviewed(host, context, plan_id)
        failed = self.typed_request(context, plan_id, proposal, review, node="verify")
        self.assertEqual(self.bind(host, failed)["status"], "plan_node_not_ready")
        self.assertEqual(self.approve(host, context, proposal), "plan_selection_requires_receipt")
        self.assertEqual(self.bind(host, dict(failed, node_id="fix"))["status"], "plan_selection_request_conflict")
        valid = self.bind(host, self.typed_request(context, plan_id, proposal, review))
        bad_digest = self.typed_request(context, plan_id, proposal, review)
        bad_digest["proposal_digest"] = "0" * 64
        self.assertEqual(self.bind(host, bad_digest)["status"], "proposal_stale")
        self.assertEqual(self.ops(), [])
        self.assertEqual(self.approve_selection(host, context, valid["selection_id"])["status"], "handoff_sent")

    def test_context_change_and_decline_refuse_late_receipts(self):
        host, context, proposal, plan_id = self.prepare()
        request = self.typed_request(context, plan_id, proposal, self.reviewed(host, context, plan_id))
        receipt = self.bind(host, request)
        changed = host.context(project="alpha", revision=2)
        self.assertEqual(self.approve_selection(host, changed, receipt["selection_id"])["status"], "plan_selection_stale")
        self.assertEqual(self.approve_selection(host, context, receipt["selection_id"])["status"], "stale_context")
        host.send(dict(type="cognition_proposal_decline", proposal_id=proposal["proposal_id"]))
        self.assertEqual(self.result(host, proposal["proposal_id"]), "declined")
        late = self.bind(host, request)
        self.assertIsNone(late["selection_id"])
        self.assertEqual(self.ops(), [])

    def test_legacy_choice_preserves_independent_watch_and_memory_approvals(self):
        remembered = goals.reply(mode="offer_help", utterance="Review these independent suggestions.",
            evidence_refs=["evt:task:build:3:failed"],
            proposal=dict(kind="watch_task", target_ref="task:build", summary="Watch the next build result"),
            memory_candidates=[goals.candidate("Review the fixture report before publishing", scope="project", refs=["evt:task:build:3:failed"])])
        self.provider([{"status": 200, "body": delegation.offer()}, {"status": 200, "body": goals.cog.envelope(remembered)}])
        host = self.host("plan-host")
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        self.assertEqual(self.ask(host, context, "legacy-source")["status"], "generated")
        original = host.until("cognition_proposal")["proposal"]
        graph = dict(schema_version=1, tasks=[dict(id="fix", role="coding", description="Fix", dependencies=[])])
        host.send(dict(type="plan_create", context=context, plan_json=json.dumps(graph)))
        plan_id = host.until("plan_result")["plan_id"]
        self.assertEqual(self.select(host, context, plan_id, "fix", original), "plan_node_selected")
        self.assertEqual(self.ask(host, context, "independent-proposals")["status"], "generated")
        suggestions = [host.until("cognition_proposal")["proposal"] for _ in range(2)]
        results = {suggestion["change"]["kind"]: self.approve(host, context, suggestion) for suggestion in suggestions}
        self.assertEqual(results, dict(watch_task="goal_active", remember="remembered"))
        self.assertEqual(self.ops(), [])
        self.assertEqual(self.approve(host, context, original), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.assertEqual(self.view(host, context, plan_id)["fix"]["operation_id"], operation)

    def test_changed_owner_evidence_refuses_approval_without_consuming_source(self):
        host, context, first, _ = self.prepare()
        graph = dict(schema_version=1, tasks=[dict(id=node, role="coding", description=node, dependencies=[]) for node in ("first", "second")])
        host.send(dict(type="plan_create", context=context, plan_json=json.dumps(graph)))
        plan_id = host.until("plan_result")["plan_id"]
        host.send(dict(type="plan_select", context=context, plan_id=plan_id, node_id="first", proposal_id=first["proposal_id"], digest=first["digest"]))
        self.assertEqual(host.until("plan_result")["status"], "plan_node_selected")
        self.assertEqual(self.approve(host, context, first), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "failed-first"})
        self.status(host, operation, "failed-first", "failed", "failed")
        self.wait_op(operation, "failed")
        second = self.another(host, context)
        request = self.typed_request(context, plan_id, second, self.reviewed(host, context, plan_id), node="second")
        selected = self.bind(host, request)
        self.assertEqual(selected["status"], "plan_node_selected")
        self.status(host, operation, "failed-first", "failed", "inconclusive")
        # Same-connection review request is a barrier after the changed owner report.
        fresh = self.reviewed(host, context, plan_id)
        self.assertNotEqual(fresh["evidence_digest"], request["evidence_digest"])
        self.assertEqual(self.approve_selection(host, context, selected["selection_id"])["status"], "plan_evidence_stale")
        self.assertEqual(self.approve(host, context, second), "plan_selection_requires_receipt")
        selected = self.bind(host, self.typed_request(context, plan_id, second, fresh, node="second"))
        self.assertEqual(self.approve_selection(host, context, selected["selection_id"])["status"], "handoff_sent")
        self.assertEqual(len(self.ops()), 2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(SelectionContracts(name) for name in SelectionContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
