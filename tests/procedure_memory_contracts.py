#!/usr/bin/env python3
"""Synthetic real-daemon IPC for explicitly reviewed procedural memory."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import unittest

import goal_memory_contracts as goals
import ipc_contracts as legacy


class ProcedureContracts(goals.GoalMemoryContracts):
    def host(self, name, features=None):
        return super().host(name, features or goals.FULL + ["memory_management_metadata_v1"])

    def test_reclassifying_an_eva_suggestion_preserves_evidence_without_granting_recall(self):
        text = "Inspect the fixture report before packaging."
        refs = ["evt:task:build:3:succeeded"]
        proposal = goals.reply(memory_candidates=[goals.candidate(
            text, scope="project", kind="experience", refs=refs)])
        self.provider([{"status": 200, "body": goals.cog.envelope(reply)}
                       for reply in [proposal, goals.reply(), goals.reply()]])
        features = goals.FULL + ["memory_management_metadata_v1", "memory_set_kind_v1"]
        host = self.host("reclassify", features)
        context = host.context("build", "alpha")
        scope = dict(kind="project", id="alpha")
        host.task("build", 3, "succeeded")
        self.assertEqual(self.ask(host, context, "suggest")["status"], "generated")
        self.assertEqual(self.approve(host, host.until("cognition_proposal")["proposal"]), "remembered")
        [original] = self.entries()
        self.assertEqual(original[2:6], (text, 1, "eva_suggestion", "experience"))
        self.assertEqual(json.loads(original[6]), refs)
        host.send(dict(type="memory_kind_propose", context=context, scope=scope,
                       id=1, expected_revision=1, new_kind="procedure"))
        review = host.until("memory_kind_review")
        self.assertEqual(review["entry"]["origin"], "eva_suggestion")
        self.assertNotIn(text, json.dumps(review))
        self.assertNotIn(refs[0], json.dumps(review))
        self.assertEqual(self.entries(), [original])
        host.send(dict(type="memory_approve", context=context,
                       review_id=review["review_id"], digest=review["digest"]))
        self.assertEqual(host.until("memory_result")["status"], "committed")
        self.assertEqual(self.entries(), [(*original[:3], 2, "eva_suggestion", "procedure", original[6])])
        self.assertEqual(len(self.requests()), 1)
        self.assertEqual(self.ask(host, context, "before-consent")["status"], "generated")
        self.assertNotIn(text, json.dumps(self.requests()[-1]))
        host.send(dict(type="memory_use", context=context, scopes=[scope]))
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(self.ask(host, context, "after-consent")["status"], "generated")
        request = self.requests()[-1]["input"][2]["content"][0]["text"]
        self.assertIn(text, request)
        self.assertIn('"kind":"procedure"', request.replace(" ", ""))
        self.assertIn("eva_suggestion", request)

    def test_eva_procedure_needs_exact_review_then_enters_authorized_context(self):
        text = "Run the fixture checks, inspect their report, then package the reviewed revision."
        proposal = goals.reply(memory_candidates=[goals.candidate(
            text, scope="project", kind="procedure", refs=["evt:task:build:3:succeeded"])])
        self.provider([{"status": 200, "body": goals.cog.envelope(proposal)},
                       {"status": 200, "body": goals.cog.envelope(goals.reply())}])
        host = self.host("procedure-host")
        context = host.context("build", "alpha")
        host.task("build", 3, "succeeded")
        self.assertEqual(self.ask(host, context, "procedure-offer")["status"], "generated")
        reviewed = host.until("cognition_proposal")["proposal"]
        self.assertEqual(reviewed["change"]["memory_kind"], "procedure")
        self.assertEqual(reviewed["change"]["value"], text)
        self.assertEqual(self.entries(), [])
        host.send(dict(type="cognition_proposal_approve", context=context,
                       proposal_id=reviewed["proposal_id"], digest="0" * 64))
        self.assertEqual(self.result(host, reviewed["proposal_id"]), "proposal_stale")
        self.assertEqual(self.entries(), [])
        self.assertEqual(self.approve(host, reviewed), "remembered")
        [(scope, _, saved, _, origin, kind, refs)] = self.entries()
        self.assertEqual((scope, saved, origin, kind), ("project:alpha", text, "eva_suggestion", "procedure"))
        self.assertEqual(json.loads(refs), ["evt:task:build:3:succeeded"])
        host.send(dict(type="memory_use", context=context, scopes=[dict(kind="project", id="alpha")]))
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(self.ask(host, context, "use-procedure")["status"], "generated")
        request = self.requests()[-1]["input"][2]["content"][0]["text"]
        self.assertIn(text, request)
        self.assertIn('"kind":"procedure"', request.replace(" ", ""))
        self.assertIn("eva_suggestion", request)

    def test_user_procedure_keeps_type_and_legacy_notes_after_restart_and_revoke(self):
        text = "Inspect fixture output before the explicit packaging step."
        self.provider([{"status": 200, "body": goals.cog.envelope(goals.reply())} for _ in range(2)])
        features = goals.FULL + ["memory_management_metadata_v1", "memory_typed_v1"]
        host = self.host("procedure-user", features)
        self.assertEqual(host.features, features)
        context = host.context(project="alpha")
        scope = dict(kind="project", id="alpha")
        change = dict(operation="put", scope=scope, key="release-method", value=text,
                      source_event_id="user-procedure-review", expected_revision=None, expires_at=None)
        host.send(dict(type="memory_propose_typed", context=context, change=change, kind="procedure"))
        typed = host.until("memory_typed_review")
        self.assertEqual(typed["context"], context)
        self.assertEqual(typed["kind"], "procedure")
        self.assertEqual(typed["review"]["change"], change)
        self.assertEqual(self.entries(), [])
        review = typed["review"]
        host.send(dict(type="memory_approve", context=context, review_id=review["id"], digest="0" * 64))
        self.assertEqual(host.until("memory_result")["status"], "memory_stale_review")
        self.assertEqual(self.entries(), [])
        host.send(dict(type="memory_approve", context=context, review_id=review["id"], digest=review["digest"]))
        self.assertEqual(host.until("memory_result")["status"], "committed")
        legacy_note = dict(change, key="legacy-note", value="Existing note", source_event_id="user-note-review")
        host.send(dict(type="memory_propose", context=context, change=legacy_note))
        note = host.until("memory_review")["review"]
        host.send(dict(type="memory_approve", context=context, review_id=note["id"], digest=note["digest"]))
        self.assertEqual(host.until("memory_result")["status"], "committed")
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        host = self.host("procedure-user", features)
        self.assertEqual(host.features, features)
        context = host.context(project="alpha")
        listed, before = [], None
        while True:
            host.send(dict(type="memory_list", context=context, scope=scope, query="", before_id=before))
            page = host.until("memory_list_with_metadata")
            listed.extend(page["entries"])
            before = page["next_before_id"]
            if before is None:
                break
        metadata = {item["entry"]["key"]: item["metadata"] for item in listed}
        self.assertEqual(metadata["release-method"]["kind"], "procedure")
        self.assertEqual(metadata["release-method"]["origin"], "user")
        self.assertEqual(metadata["legacy-note"]["kind"], "note")
        host.send(dict(type="memory_use", context=context, scopes=[scope]))
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(self.ask(host, context, "use-user-procedure")["status"], "generated")
        self.assertIn(text, json.dumps(self.requests()[-1]))
        host.send(dict(type="memory_use", context=context, scopes=[]))
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(self.ask(host, context, "after-revoke")["status"], "generated")
        self.assertNotIn(text, json.dumps(self.requests()[-1]))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(ProcedureContracts(name) for name in ProcedureContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
