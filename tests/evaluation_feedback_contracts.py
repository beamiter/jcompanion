#!/usr/bin/env python3
"""Private daemon IPC for local aggregate evaluation, using only simulated model replies."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import time
import unittest

import cognition_contracts as cognition
import delegation_contracts as delegation
import goal_memory_contracts as memory
import ipc_contracts as ipc


KEYS = {"suggestions_accepted", "suggestions_declined", "repeat_questions",
        "reminders_dismissed", "verification_passed", "verification_failed"}


class FeedbackContracts(delegation.DelegationContracts):
    def totals(self, **expected):
        path = self.profile / "evaluation-counters.json"
        desired = {key: expected.get(key, 0) for key in KEYS}
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if path.exists():
                raw = path.read_text()
                saved = json.loads(raw)
                self.assertEqual(set(saved), {"schema", "counts"})
                self.assertEqual(saved["schema"], 1)
                self.assertEqual(set(saved["counts"]), KEYS)
                self.assertTrue(all(type(value) is int and value >= 0 for value in saved["counts"].values()))
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
                for key, value in saved["counts"].items():
                    self.assertLessEqual(value, desired[key], saved)
                if saved["counts"] == desired:
                    return raw
            time.sleep(.02)
        self.fail(f"Expected aggregate counts {desired}, got {path.read_text() if path.exists() else 'absent'}")

    def offline(self, peer, context, turn, text, status="offline"):
        peer.send(dict(type="dialogue_start", turn_id=turn, context=context, text=text, approved_selection=None))
        self.assertEqual(peer.until("dialogue", lambda row: row["turn_id"] == turn)["status"], status)

    def test_only_accepted_exact_questions_repeat_in_the_same_private_scope(self):
        question = "private question payload Q-9044"
        peer = self.host("feedback-host")
        source = peer.context(project="private-project", pane="private-pane")
        self.offline(peer, source, "first", question)
        self.offline(peer, source, "first", question, "duplicate_turn_or_session_limit")
        self.offline(peer, dict(source, revision=99), "stale", question, "stale_context")
        source = peer.context(project="private-project", revision=2, pane="private-pane")
        self.offline(peer, source, "repeat", question)
        other = self.host("other-host")
        isolated = other.context(project="private-project", pane="private-pane")
        self.offline(other, isolated, "isolated", question)
        moved = peer.context(project="other-project", revision=3, pane="private-pane")
        self.offline(peer, moved, "moved", question)
        different = peer.context(project="other-project", revision=4, pane="other-pane")
        self.offline(peer, different, "other-pane-turn", question)
        raw = self.totals(repeat_questions=1)
        for secret in (question, "private-pane", "private-project", "feedback-host", "other-pane-turn"):
            self.assertNotIn(secret, raw)

        peer.close()
        other.close()
        self.stop()
        self.start()
        reopened = self.host("feedback-host")
        source = reopened.context(project="private-project", pane="private-pane")
        self.offline(reopened, source, "after-restart", question)
        self.offline(reopened, source, "new-repeat", question)
        self.totals(repeat_questions=2)
        self.assertEqual(self.requests(), [])

    def test_only_consumed_suggestions_owned_reminders_and_fresh_validation_are_counted(self):
        declined_text = "private memory candidate D-3819"
        memory_offer = memory.reply(memory_candidates=[memory.candidate(declined_text)])
        self.provider([{"status": 200, "body": cognition.envelope(memory_offer)},
                       {"status": 200, "body": delegation.offer()},
                       {"status": 200, "body": delegation.offer()}])
        host = self.host("evaluation-owner")
        body = host.acquire()
        context = host.context("build", "private-project")
        host.task("build", 3, "failed")
        other = self.host("feedback-contender")

        self.assertEqual(self.ask(host, context, "decline-turn", "distinct decline prompt")["status"], "generated")
        declined = host.until("cognition_proposal")["proposal"]
        decline = dict(type="cognition_proposal_decline", proposal_id=declined["proposal_id"])
        other.send(decline)
        self.assertEqual(self.result(other, declined["proposal_id"]), "proposal_stale")
        host.send(decline)
        self.assertEqual(self.result(host, declined["proposal_id"]), "declined")
        host.send(decline)
        self.assertEqual(self.result(host, declined["proposal_id"]), "proposal_stale")

        def accept_handoff(turn, prompt):
            self.assertEqual(self.ask(host, context, turn, prompt)["status"], "generated")
            proposal = host.until("cognition_proposal")["proposal"]
            self.assertEqual(proposal["change"]["kind"], "agent_task")
            action = dict(type="cognition_proposal_approve", proposal_id=proposal["proposal_id"],
                          context=context, digest=proposal["digest"])
            host.send(dict(action, digest="0" * 64))
            self.assertEqual(self.result(host, proposal["proposal_id"]), "proposal_stale")
            host.send(action)
            self.assertEqual(self.result(host, proposal["proposal_id"]), "handoff_sent")
            handoff = host.until("agent_handoff")["handoff"]
            host.send(action)
            self.assertEqual(self.result(host, proposal["proposal_id"]), "proposal_stale")
            return handoff["operation_id"]

        operation = accept_handoff("handoff-turn", "distinct handoff prompt")
        task = "sensitive-native-task-x91"
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": task})
        self.wait_op(operation, "running")
        self.status(host, operation, task, "working")
        self.status(other, operation, task, "ready_for_review", "passed")
        self.assertEqual(other.until("operation_error")["reason"], "handoff_unknown_operation")
        self.status(host, operation, task, "ready_for_review", "failed")
        self.status(host, operation, task, "ready_for_review", "failed")
        notice = host.until("cognition_notice", lambda row: row["notice"]["task_ref"] == f"task:{operation}")["notice"]
        dismiss = dict(type="cognition_notice_dismissed", notice_id=notice["notice_id"])
        other.send(dismiss)
        host.send(dismiss)
        host.send(dismiss)
        self.status(host, operation, task, "ready_for_review", "running")
        self.status(host, operation, task, "ready_for_review", "passed")
        self.status(host, operation, task, "ready_for_review", "passed")
        self.status(host, operation, task, "completed", "passed")
        self.assertTrue(self.wait_op(operation, "succeeded")["op"]["receipt"]["verified"])

        unchecked = accept_handoff("unchecked-turn", "distinct unverified prompt")
        self.receipt(host, unchecked, {"outcome": "task_created", "agent_task_id": "unverified-task"})
        self.status(host, unchecked, "unverified-task", "completed", "not_run")
        self.assertFalse(self.wait_op(unchecked, "succeeded")["op"]["receipt"]["verified"])
        expected = dict(suggestions_accepted=2, suggestions_declined=1, reminders_dismissed=1,
                        verification_passed=1, verification_failed=1)
        raw = self.totals(**expected)
        for secret in (declined_text, operation, unchecked, task, context["project_id"], notice["notice_id"], "agent.handoff"):
            self.assertNotIn(secret, raw)
        self.assertEqual(len(self.requests()), 3)

        host.send(dict(type="withdraw_intent", connection_nonce=host.nonce, intent=1, previous_token=body))
        self.assertEqual(host.until("revoke")["token"], body)
        host.send(dict(type="retired", token=body, presentation_serial=1))
        host.until("retirement_accepted", lambda row: row["token"] == body)
        host.until("withdrawal_ready", lambda row: row["intent"] == 1)
        host.close()
        other.close()
        self.stop()
        (self.profile / "provider.json").unlink()
        self.start()
        host = self.host("evaluation-owner")
        context = host.context("build", "private-project")
        self.status(host, operation, task, "completed", "passed")
        self.status(host, unchecked, "unverified-task", "completed", "not_run")
        self.offline(host, context, "first-new", "fresh after restart")
        self.offline(host, context, "second-new", "fresh after restart")
        self.totals(repeat_questions=1, **expected)

    def test_invalid_counter_file_does_not_prevent_placement_or_dialogue(self):
        self.stop()
        path = self.profile / "evaluation-counters.json"
        original = '{"schema":1,"counts":{},"forged":"do not replace"}'
        path.write_text(original)
        path.chmod(0o600)
        self.start()
        host = self.host("owner-with-invalid-counter-file")
        host.acquire()
        context = host.context()
        self.offline(host, context, "first", "working with invalid counters")
        self.offline(host, context, "second", "working with invalid counters")
        deadline = time.monotonic() + 3
        while "local evaluation counters unavailable" not in (self.root / "daemon.log").read_text():
            self.assertLess(time.monotonic(), deadline, "the invalid counters were not independently rejected")
            time.sleep(.02)
        self.assertEqual(path.read_text(), original)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--expected-sha256", required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + ipc.SESSION)
    ipc.BINARY = args.binary.resolve(strict=True)
    if hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest() != args.expected_sha256:
        parser.error("daemon does not match the expected executable hash")
    suite = unittest.TestSuite(FeedbackContracts(name) for name in FeedbackContracts.__dict__ if name.startswith("test_"))
    raise SystemExit(not unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful())
