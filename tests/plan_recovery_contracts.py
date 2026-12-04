#!/usr/bin/env python3
"""Durable one-use plan recovery between distinct admitted host identities."""
import argparse
import hashlib
import json
import os
import unittest
import uuid
from pathlib import Path

import delegation_contracts as delegation
import ipc_contracts as legacy
import plan_transfer_contracts as transfer


class RecoveryContracts(transfer.TransferContracts):
    def host(self, name, features=None):
        features = list(delegation.FULL if features is None else features)
        if "plan_recovery_v1" not in features:
            features.append("plan_recovery_v1")
        return super().host(name, features)

    def export_recovery(self, source, context, plan_id):
        review = self.reviewed(source, context, plan_id)
        request_id = "recovery-export-" + uuid.uuid4().hex
        source.send(dict(type="plan_recovery_export", request_id=request_id, context=context, plan_id=plan_id,
                         evidence_digest=review["evidence_digest"]))
        offer = source.until("plan_recovery_offer", lambda reply: reply["request_id"] == request_id)
        self.assertEqual(offer["request_id"], request_id)
        self.assertEqual((offer["context"], offer["plan_id"]), (context, plan_id))
        self.assertRegex(offer["code"], "^[0-9a-f]{32}$")
        self.assertNotIn(offer["code"].encode(), (self.profile / "plans.json").read_bytes())
        return offer

    def claim_recovery(self, host, context, code):
        request_id = "recovery-claim-" + uuid.uuid4().hex
        host.send(dict(type="plan_recovery_claim", request_id=request_id, context=context, code=code))
        result = host.until("plan_recovery_result", lambda reply: reply["request_id"] == request_id)
        self.assertEqual(result["request_id"], request_id)
        self.assertEqual((result["context"], result["action"]), (context, "claim"))
        if result["status"] == "plan_recovery_unavailable":
            self.assertIsNone(result["plan_id"])
        return result

    def disconnect(self, host):
        host.close()
        self.peers.remove(host)

    def restart(self):
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()

    def test_recovery_survives_restart_preserves_original_proof_and_runs_only_successor(self):
        source, original, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(source, original, plan_id, "fix", proposal), "plan_node_selected")
        self.assertEqual(self.approve(source, original, proposal), "handoff_sent")
        operation = source.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(source, operation, dict(outcome="task_created", agent_task_id="original-task"))
        self.status(source, operation, "original-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        original_proof = self.record(operation)
        receiver, destination = self.receiver()
        self.assertNotEqual(destination["host_id"], original["host_id"])
        offer = self.export_recovery(source, original, plan_id)
        self.assertEqual(self.claim_recovery(receiver, destination, offer["code"])["status"],
                         "plan_recovery_owner_connected")
        self.assertEqual(self.record(operation), original_proof)
        self.disconnect(source)
        # Restart resets the debug reply index. Keep the already authored
        # receiver response aligned with its receiver-build task evidence.
        responses_file = self.profile / "provider-fixture-responses.json"
        receiver_response = json.loads(responses_file.read_text())[1]
        responses_file.write_text(json.dumps([receiver_response]))
        self.restart()
        receiver, destination = self.receiver()
        claimed = self.claim_recovery(receiver, destination, offer["code"])
        self.assertEqual((claimed["status"], claimed["plan_id"]), ("plan_recovered", plan_id))
        self.assertEqual(self.record(operation), original_proof)
        saved = json.loads((self.profile / "plans.json").read_text())["plans"][plan_id]
        self.assertEqual(saved["origin"], original)
        self.assertEqual(saved["control"], destination)
        self.assertGreater(saved["control_revision"], 0)
        self.assertEqual(saved["bindings"]["fix"]["context"], original)
        self.assertEqual(self.view(receiver, destination, plan_id)["fix"]["state"], "completed")
        self.assertEqual(self.view(receiver, destination, plan_id)["verify"]["state"], "ready")
        self.assertEqual(self.claim_recovery(receiver, destination, offer["code"])["status"], "plan_recovery_unavailable")
        old = self.host(original["host_id"])
        old.context(original["task_id"], original["project_id"], revision=original["revision"], pane=original["pane_id"])
        self.assertEqual(self.catalog(old, original), [])
        self.assertEqual(len(self.ops()), 1)
        self.assertEqual(len(self.requests()), 1)
        review = self.reviewed(receiver, destination, plan_id)
        self.assertEqual(self.ask(receiver, destination, "recovered-successor")["status"], "generated")
        proposal = receiver.until("cognition_proposal")["proposal"]
        selected = self.bind(receiver, self.typed_request(destination, plan_id, proposal, review, node="verify"))
        self.assertEqual(selected["status"], "plan_node_selected")
        self.assertEqual(self.approve_selection(receiver, destination, selected["selection_id"])["status"], "handoff_sent")
        successor = receiver.until("agent_handoff")["handoff"]
        self.assertNotEqual(successor["operation_id"], operation)
        self.assertEqual(json.loads(successor["goal"].split("\n", 2)[1])[0]["operation_id"], operation)
        self.receipt(receiver, successor["operation_id"], dict(outcome="task_created", agent_task_id="successor-task"))
        self.status(receiver, successor["operation_id"], "successor-task", "completed", "passed")
        self.wait_op(successor["operation_id"], "succeeded")
        self.assertEqual(self.record(operation), original_proof)
        self.assertEqual(len(self.ops()), 2)
        self.assertEqual(len(self.requests()), 2)
        self.restart()
        receiver, destination = self.receiver()
        self.assertEqual(self.catalog(receiver, destination)[0]["plan_id"], plan_id)
        self.assertEqual(self.claim_recovery(receiver, destination, offer["code"])["status"], "plan_recovery_unavailable")

    def test_recovery_cancel_and_wrong_project_leave_execution_untouched(self):
        source, context, _, plan_id = self.prepare()
        offer = self.export_recovery(source, context, plan_id)
        foreign, foreign_context = self.receiver("foreign", "beta")
        self.assertEqual(self.claim_recovery(foreign, foreign_context, offer["code"])["status"], "plan_recovery_unavailable")
        receiver, destination = self.receiver()
        self.assertEqual(self.claim_recovery(receiver, destination, "0" * 32)["status"], "plan_recovery_unavailable")
        review = self.reviewed(source, context, plan_id)
        request_id = "recovery-cancel-" + uuid.uuid4().hex
        source.send(dict(type="plan_recovery_cancel", request_id=request_id, context=context, plan_id=plan_id,
                         evidence_digest=review["evidence_digest"]))
        cancelled = source.until("plan_recovery_result", lambda reply: reply["request_id"] == request_id)
        self.assertEqual(cancelled["request_id"], request_id)
        self.assertEqual((cancelled["context"], cancelled["plan_id"], cancelled["action"], cancelled["status"]),
                         (context, plan_id, "cancel", "plan_recovery_cancelled"))
        self.disconnect(source)
        self.restart()
        receiver, destination = self.receiver()
        self.assertEqual(self.claim_recovery(receiver, destination, offer["code"])["status"], "plan_recovery_unavailable")
        self.assertEqual(self.ops(), [])
        self.assertEqual(len(self.requests()), 1)

    def test_reexport_replaces_old_code_and_failed_claim_keeps_current_code(self):
        source, context, _, plan_id = self.prepare()
        receiver, destination = self.receiver()
        first = self.export_recovery(source, context, plan_id)
        second = self.export_recovery(source, context, plan_id)
        self.assertNotEqual(first["code"], second["code"])
        self.disconnect(source)
        self.restart()
        receiver, destination = self.receiver()
        self.assertEqual(self.claim_recovery(receiver, destination, first["code"])["status"], "plan_recovery_unavailable")
        foreign, foreign_context = self.receiver("foreign", "beta")
        self.assertEqual(self.claim_recovery(foreign, foreign_context, second["code"])["status"], "plan_recovery_unavailable")
        self.assertEqual(self.claim_recovery(receiver, destination, second["code"])["status"], "plan_recovered")
        self.assertEqual(self.ops(), [])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(RecoveryContracts(name) for name in RecoveryContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
