#!/usr/bin/env python3
"""Explicit same-project plan-control transfer over authenticated host IPC."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time
import unittest

import plan_selection_contracts as selection
import delegation_contracts as delegation
import cognition_contracts as cognition
import ipc_contracts as legacy


class TransferContracts(selection.SelectionContracts):
    def prepare(self):
        receiver_offer = cognition.envelope(dict(mode="offer_help", utterance="Review the receiver task.", gesture=None,
            attention_ref="task:receiver-build", evidence_refs=["evt:task:receiver-build:3:failed"],
            proposal=dict(kind="offer_agent_task", target_ref="task:receiver-build", summary="Complete the reviewed receiver work"),
            memory_candidates=[], explanation="The authenticated receiver reported its project task."))
        self.provider([dict(status=200, body=delegation.offer()), dict(status=200, body=receiver_offer)])
        source = self.host("plan-host")
        context = source.context("build", "alpha")
        source.task("build", 3, "failed")
        self.assertEqual(self.ask(source, context, "transfer-source")["status"], "generated")
        proposal = source.until("cognition_proposal")["proposal"]
        graph = dict(schema_version=1, tasks=[dict(id="fix", role="coding", description="Fix", dependencies=[]),
            dict(id="verify", role="testing", description="Verify", dependencies=["fix"])])
        source.send(dict(type="plan_create", context=context, plan_json=json.dumps(graph)))
        saved = source.until("plan_result")
        self.assertEqual(saved["status"], "plan_saved")
        self.plan_proposal = proposal
        return source, context, proposal, saved["plan_id"]

    def receiver(self, name="receiver", project="alpha", revision=1):
        host = self.host(name)
        context = host.context("receiver-build" if name == "receiver" else None, project, pane="receiver-pane", revision=revision)
        # The source can only export to a recipient the coordinator has admitted.
        host.until("goals", lambda reply: reply["context"] == context)
        if name == "receiver":
            host.task("receiver-build", 3, "failed")
        return host, context

    def export(self, source, context, plan_id, receiver, evidence=None):
        evidence = evidence or self.reviewed(source, context, plan_id)["evidence_digest"]
        source.send(dict(type="plan_transfer_export", context=context, plan_id=plan_id, evidence_digest=evidence, receiver=receiver))
        reply = source.until("plan_transfer_offer")
        self.assertEqual((reply["context"], reply["plan_id"], reply["receiver"]), (context, plan_id, receiver))
        return reply

    def claim(self, receiver, context, code):
        receiver.send(dict(type="plan_transfer_claim", context=context, code=code))
        reply = receiver.until("plan_transfer_result")
        self.assertEqual((reply["context"], reply["code"]), (context, code))
        return reply

    def catalog(self, host, context):
        host.send(dict(type="plan_catalog", context=context))
        return host.until("plan_catalog")["plans"]

    def record(self, operation):
        ledger = json.loads((self.profile / "operations.json").read_text())
        return next((row for row in ledger["records"] if row["op"]["operation_id"] == operation), ledger.get("retained", {}).get(operation))

    def test_transfer_preserves_execution_owner_and_receiver_runs_only_new_node(self):
        source, original, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(source, original, plan_id, "fix", proposal), "plan_node_selected")
        self.assertEqual(self.approve(source, original, proposal), "handoff_sent")
        old_operation = source.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(source, old_operation, dict(outcome="task_created", agent_task_id="old-executor-task"))
        self.status(source, old_operation, "old-executor-task", "working")
        self.wait_op(old_operation, "running")
        receiver, destination = self.receiver()
        offer = self.export(source, original, plan_id, destination)
        before = self.record(old_operation)
        self.assertEqual(offer["status"], "plan_transfer_offered")
        self.assertEqual(len(offer["code"]), 32)
        self.assertEqual(offer["expires_in_ms"], 300000)
        claimed = self.claim(receiver, destination, offer["code"])
        self.assertEqual((claimed["status"], claimed["plan_id"]), ("plan_transfer_claimed", plan_id))
        moved = source.until("plan_control_transferred")
        self.assertEqual(moved, dict(type="plan_control_transferred", context=original, plan_id=plan_id, receiver=destination))
        self.assertEqual(self.record(old_operation), before)
        book = json.loads((self.profile / "plans.json").read_text())
        self.assertEqual(book["schema"], 3)
        saved = book["plans"][plan_id]
        self.assertEqual(saved["origin"], original)
        self.assertEqual(saved["control"], destination)
        self.assertEqual(saved["bindings"]["fix"]["context"], original)
        self.assertEqual(self.catalog(source, original), [])
        [owned] = self.catalog(receiver, destination)
        self.assertEqual((owned["origin"], owned["control"]), (original, destination))
        self.status(receiver, old_operation, "old-executor-task", "completed", "passed")
        self.assertEqual(receiver.until("operation_error")["reason"], "handoff_unknown_operation")
        self.wait_op(old_operation, "running")
        self.status(source, old_operation, "old-executor-task", "completed", "passed")
        self.wait_op(old_operation, "succeeded")
        review = self.reviewed(receiver, destination, plan_id)
        self.assertEqual(self.view(receiver, destination, plan_id)["verify"]["state"], "ready")
        self.assertEqual(self.ask(receiver, destination, "receiver-suggestion")["status"], "generated")
        receiver_proposal = receiver.until("cognition_proposal")["proposal"]
        chosen = self.bind(receiver, self.typed_request(destination, plan_id, receiver_proposal, review, node="verify"))
        self.assertEqual(chosen["status"], "plan_node_selected")
        self.assertEqual(self.approve_selection(receiver, destination, chosen["selection_id"])["status"], "handoff_sent")
        handoff = receiver.until("agent_handoff")["handoff"]
        new_operation = handoff["operation_id"]
        heading, evidence, _ = handoff["goal"].split("\n", 2)
        self.assertEqual(heading, "Verified plan prerequisites")
        self.assertEqual(json.loads(evidence), [{
            "node_id": "fix",
            "operation_id": old_operation,
            "task_id": "old-executor-task",
            "executor": original["host_id"],
            "report_revision": self.record(old_operation)["binding"]["reports"],
        }])
        self.assertNotEqual(old_operation, new_operation)
        self.receipt(receiver, new_operation, dict(outcome="task_created", agent_task_id="new-executor-task"))
        self.status(receiver, new_operation, "new-executor-task", "completed", "passed")
        self.wait_op(new_operation, "succeeded")
        self.assertEqual(self.record(old_operation)["binding"]["host_id"], original["host_id"])
        self.assertEqual(self.record(new_operation)["binding"]["host_id"], destination["host_id"])
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        receiver = self.host("receiver")
        current = receiver.context(project="alpha", pane="receiver-pane", revision=2)
        self.assertEqual(self.catalog(receiver, current)[0]["plan_id"], plan_id)
        context_file = self.root / "receiver-context.json"
        context_file.write_text(json.dumps(current))
        inspected = subprocess.run([str(legacy.BINARY), "--plan-review", plan_id, "--context", str(context_file), "--socket", str(self.path)],
            env=self.env, capture_output=True, text=True, timeout=20)
        self.assertEqual(inspected.returncode, 0, inspected.stderr)
        proofs = {node["node_id"]: node["proof"] for node in json.loads(inspected.stdout)["nodes"]}
        self.assertEqual(proofs["fix"]["origin"], original)
        self.assertEqual(proofs["verify"]["origin"], destination)

    def test_one_use_offer_is_bound_to_exact_authenticated_recipient(self):
        source, context, _, plan_id = self.prepare()
        receiver, destination = self.receiver()
        third, third_context = self.receiver("third")
        offered = self.export(source, context, plan_id, destination)
        self.assertEqual(self.claim(third, third_context, offered["code"])["status"], "plan_transfer_receiver_mismatch")
        forged = dict(destination, revision=destination["revision"] + 1)
        self.assertEqual(self.claim(receiver, forged, offered["code"])["status"], "stale_context")
        self.assertEqual(self.claim(receiver, destination, offered["code"])["status"], "plan_transfer_claimed")
        self.assertEqual(self.claim(receiver, destination, offered["code"])["status"], "plan_transfer_unavailable")
        self.assertEqual(self.ops(), [])

    def test_approval_first_stales_offer_and_claim_first_revokes_old_approval(self):
        source, context, proposal, plan_id = self.prepare()
        receiver, destination = self.receiver()
        review = self.reviewed(source, context, plan_id)
        selected = self.bind(source, self.typed_request(context, plan_id, proposal, review))
        offer = self.export(source, context, plan_id, destination, review["evidence_digest"])
        self.assertEqual(self.approve_selection(source, context, selected["selection_id"])["status"], "handoff_sent")
        source.until("agent_handoff")
        self.assertEqual(self.claim(receiver, destination, offer["code"])["status"], "plan_evidence_stale")
        self.assertEqual(self.catalog(receiver, destination), [])
        self.assertEqual(len(self.ops()), 1)

    def test_claim_first_revokes_typed_and_legacy_fallback_without_execution(self):
        source, context, proposal, plan_id = self.prepare()
        receiver, destination = self.receiver()
        review = self.reviewed(source, context, plan_id)
        selected_request = self.typed_request(context, plan_id, proposal, review)
        selected = self.bind(source, selected_request)
        offer = self.export(source, context, plan_id, destination, review["evidence_digest"])
        self.assertEqual(self.claim(receiver, destination, offer["code"])["status"], "plan_transfer_claimed")
        self.assertEqual(self.approve_selection(source, context, selected["selection_id"])["status"], "plan_selection_stale")
        self.assertEqual(self.approve(source, context, proposal), "plan_selection_requires_receipt")
        self.assertIsNone(self.bind(source, selected_request)["selection_id"])
        self.assertEqual(self.ops(), [])

    def test_changed_recipient_scope_and_old_evidence_cannot_claim(self):
        source, context, _, plan_id = self.prepare()
        receiver, destination = self.receiver()
        self.assertEqual(self.export(source, context, plan_id, destination, "0" * 64)["status"], "plan_evidence_stale")
        foreign, foreign_context = self.receiver("foreign", "beta")
        mismatch = self.export(source, context, plan_id, foreign_context)
        self.assertEqual(mismatch["status"], "plan_transfer_project_mismatch")
        self.assertIsNone(mismatch["code"])
        offer = self.export(source, context, plan_id, destination)
        changed = receiver.context(project="alpha", pane="new-pane", revision=2)
        self.assertEqual(self.claim(receiver, changed, offer["code"])["status"], "plan_transfer_unavailable")
        self.assertEqual(len(self.catalog(source, context)), 1)
        self.assertEqual(self.ops(), [])

    def test_claim_revokes_a_legacy_selected_source_before_generic_approval(self):
        source, context, proposal, plan_id = self.prepare()
        receiver, destination = self.receiver()
        self.assertEqual(self.select(source, context, plan_id, "fix", proposal), "plan_node_selected")
        offer = self.export(source, context, plan_id, destination)
        self.assertEqual(self.claim(receiver, destination, offer["code"])["status"], "plan_transfer_claimed")
        self.assertEqual(self.approve(source, context, proposal), "plan_selection_requires_receipt")
        self.assertEqual(self.ops(), [])

    def test_superseded_offers_and_changed_source_context_do_not_revive(self):
        source, context, _, plan_id = self.prepare()
        receiver, destination = self.receiver()
        first = self.export(source, context, plan_id, destination)
        second = self.export(source, context, plan_id, destination)
        self.assertNotEqual(first["code"], second["code"])
        self.assertEqual(self.claim(receiver, destination, first["code"])["status"], "plan_transfer_unavailable")
        current = source.context(project="alpha", revision=2)
        # The receiver claims on another socket. Wait until the coordinator has
        # observed the context change before checking that it revoked the offer.
        source.until("goals", lambda reply: reply["context"] == current)
        self.assertEqual(self.claim(receiver, destination, second["code"])["status"], "plan_transfer_unavailable")
        third = self.export(source, current, plan_id, destination)
        source.close()
        self.peers.remove(source)
        deadline = time.monotonic() + 3
        while True:
            try:
                self.host("plan-host")
                break
            except legacy.PeerRejected as error:
                if str(error) != "host_already_connected" or time.monotonic() >= deadline:
                    raise
                time.sleep(.01)
        self.assertEqual(self.claim(receiver, destination, third["code"])["status"], "plan_transfer_unavailable")
        self.assertEqual(self.ops(), [])

    def test_return_to_original_owner_keeps_a_new_control_epoch(self):
        source, context, proposal, plan_id = self.prepare()
        receiver, destination = self.receiver()
        old_review = self.reviewed(source, context, plan_id)
        old_request = self.typed_request(context, plan_id, proposal, old_review)
        selected = self.bind(source, old_request)
        self.assertEqual(selected["status"], "plan_node_selected")
        outward = self.export(source, context, plan_id, destination, old_review["evidence_digest"])
        self.assertEqual(self.claim(receiver, destination, outward["code"])["status"], "plan_transfer_claimed")
        returned = self.export(receiver, destination, plan_id, context)
        self.assertEqual(self.claim(source, context, returned["code"])["status"], "plan_transfer_claimed")
        stale = self.export(source, context, plan_id, destination, old_review["evidence_digest"])
        self.assertEqual(stale["status"], "plan_evidence_stale")
        stored = json.loads((self.profile / "plans.json").read_text())["plans"][plan_id]
        self.assertEqual(stored["origin"], context)
        self.assertEqual(stored["control"], context)
        self.assertEqual(stored["control_revision"], 2)
        self.assertEqual(self.approve_selection(source, context, selected["selection_id"])["status"], "plan_selection_stale")
        self.assertEqual(self.approve(source, context, proposal), "plan_selection_requires_receipt")
        self.assertIsNone(self.bind(source, old_request)["selection_id"])
        self.assertEqual(self.ops(), [])

        current_review = self.reviewed(source, context, plan_id)
        self.assertNotEqual(current_review["evidence_digest"], old_review["evidence_digest"])
        current = self.bind(source, self.typed_request(context, plan_id, proposal, current_review))
        self.assertEqual(current["status"], "plan_node_selected")
        self.assertEqual(self.approve_selection(source, context, current["selection_id"])["status"], "handoff_sent")
        operation = source.until("agent_handoff")["handoff"]["operation_id"]
        self.assertEqual(len(self.ops()), 1)
        binding = self.record(operation)["binding"]
        self.assertEqual((binding["host_id"], binding["project_id"]), (context["host_id"], context["project_id"]))

    def test_unused_offer_does_not_survive_coordinator_restart(self):
        source, context, _, plan_id = self.prepare()
        receiver, destination = self.receiver()
        offer = self.export(source, context, plan_id, destination)
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        receiver, current = self.receiver()
        self.assertEqual(self.claim(receiver, current, offer["code"])["status"], "plan_transfer_unavailable")
        source = self.host("plan-host")
        original_scope = source.context(project="alpha")
        self.assertEqual(self.catalog(source, original_scope)[0]["plan_id"], plan_id)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(TransferContracts(name) for name in TransferContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
