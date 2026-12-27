#!/usr/bin/env python3
"""Real daemon IPC: agent-task handoffs (P3 second half), SIMULATED provider.

The host side is played by this test: it receives the handoff, and reports what
a terminal's task runtime would (composer opened/closed, task created, task
lifecycle and validation). No network, credential, agent or worktree is used.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import time
import unittest

import cognition_contracts as cog
import ipc_contracts as legacy

FULL = cog.FULL + ["cognition_proposal_v1", "cognition_delegation_v1"]
OBSERVATIONS = []


def offer():
    return cog.envelope({
        "mode": "offer_help", "utterance": "build 第 3 次失败了。要交给 Agent 查原因吗？",
        "gesture": None, "attention_ref": "task:build",
        "evidence_refs": ["evt:task:build:3:failed"],
        "proposal": {"kind": "offer_agent_task", "target_ref": "task:build",
                     "summary": "找出 build 失败原因并给出最小修复"},
        "memory_candidates": [], "explanation": "收到失败回执，尚无错误详情。"})


class DelegationContracts(cog.CognitionContracts):
    def host(self, name, features=FULL):
        return super().host(name, features)

    def ops(self):
        path = self.profile / "operations.json"
        return json.loads(path.read_text())["records"] if path.exists() else []

    def result(self, peer, proposal_id):
        return peer.until("cognition_proposal_result",
                          lambda r: r["proposal_id"] == proposal_id, timeout=5)["status"]

    def handed_off(self, name="anvil", body=True):
        """Ask, approve the agent-task proposal, return (host, ctx, handoff)."""
        self.provider([{"status": 200, "body": offer()}])
        host = self.host(name)
        if body:
            host.acquire()
        ctx = host.context("build", "alpha")
        host.task("build", 3, "failed")
        self.assertEqual(self.ask(host, ctx, "t1")["status"], "generated")
        proposal = host.until("cognition_proposal", timeout=5)["proposal"]
        self.assertEqual(proposal["change"]["kind"], "agent_task")
        self.assertEqual(self.ops(), [], "nothing is dispatched before approval")
        host.send(dict(type="cognition_proposal_approve", proposal_id=proposal["proposal_id"],
                       context=ctx, digest=proposal["digest"]))
        self.assertEqual(self.result(host, proposal["proposal_id"]), "handoff_sent")
        handoff = host.until("agent_handoff", timeout=5)["handoff"]
        return host, ctx, handoff

    def latest_goals(self, host, ctx):
        """Ask for the goal list and return the last one received; older
        lists may still be unread on the socket."""
        host.send(dict(type="goal_list", context=ctx))
        latest, deadline = None, time.monotonic() + 0.8
        for r in list(host.pending):
            if r["type"] == "goals":
                latest = r["goals"]
        host.pending.clear()
        while time.monotonic() < deadline:
            try:
                r = host.read(deadline)
            except (TimeoutError, OSError):
                break
            if r["type"] == "goals":
                latest = r["goals"]
        self.assertIsNotNone(latest)
        return latest

    def receipt(self, host, op, outcome):
        host.send(dict(type="agent_handoff_receipt", operation_id=op, outcome=outcome))

    def status(self, host, op, task, state, validation="not_run"):
        host.send(dict(type="agent_task_status", operation_id=op, agent_task_id=task,
                       state=state, validation=validation))

    def wait_op(self, op, state):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            for r in self.ops():
                if r["op"]["operation_id"] == op and r["op"]["state"] == state:
                    return r
            time.sleep(0.02)
        self.fail(f"operation {op} never reached {state}: {self.ops()}")

    def test_approved_handoff_is_tracked_to_a_verified_completion(self):
        host, ctx, h = self.handed_off()
        op = h["operation_id"]
        self.assertEqual(h["context"], ctx)
        self.assertTrue(h["title"].startswith("找出 build 失败原因"))
        self.assertIn("evt:task:build:3:failed", h["goal"])
        self.assertIn("没有附带终端输出", h["goal"])
        record = self.wait_op(op, "dispatched")
        self.assertEqual(record["op"]["tool"], "agent.handoff")
        self.assertEqual(record["binding"]["host_id"], "anvil")
        self.assertNotIn("找出", json.dumps(self.ops()), "the ledger keeps no goal text")
        goals = host.until("goals", lambda r: any(g["task_ref"] == f"task:{op}" for g in r["goals"]), timeout=5)
        self.assertTrue(goals)
        self.receipt(host, op, {"outcome": "composer_opened"})
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "t-1"})
        self.wait_op(op, "running")
        self.status(host, op, "t-1", "working")
        self.status(host, op, "t-1", "ready_for_review", "passed")
        notice = host.until("cognition_notice", timeout=5)["notice"]
        self.assertIn("需要你审阅", notice["text"])
        self.assertIn("验证通过", notice["text"])
        self.assertEqual(notice["task_ref"], f"task:{op}")
        # Ready for review is not done; completion with passed validation is verified.
        self.assertEqual(self.wait_op(op, "running")["op"]["receipt"], None)
        self.status(host, op, "t-1", "completed", "passed")
        done = self.wait_op(op, "succeeded")
        self.assertTrue(done["op"]["receipt"]["verified"])
        OBSERVATIONS.append(dict(test="verified", op=op))

    def test_completion_without_passed_validation_is_not_verified(self):
        host, ctx, h = self.handed_off()
        op = h["operation_id"]
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "t-9"})
        self.status(host, op, "t-9", "completed", "not_run")
        done = self.wait_op(op, "succeeded")
        self.assertFalse(done["op"]["receipt"]["verified"])

    def test_closed_composer_cancels_the_operation_and_its_watch(self):
        host, ctx, h = self.handed_off()
        op = h["operation_id"]
        self.receipt(host, op, {"outcome": "composer_closed"})
        self.wait_op(op, "cancelled")
        self.assertFalse(any(g["task_ref"] == f"task:{op}" for g in self.latest_goals(host, ctx)))
        # A cancelled handoff cannot be revived into a task.
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "t-1"})
        self.assertEqual(host.until("operation_error", timeout=3)["reason"],
                         "handoff_illegal_transition")

    def check_offline_composer(self, outcome, state, *, restart):
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        self.receipt(host, op, {"outcome": "composer_opened"})
        host.close()
        self.peers.remove(host)
        self.wait_op(op, "unknown")
        if restart:
            self.stop()
            self.start()
        other = self.host("other")
        self.receipt(other, op, outcome)
        self.assertEqual(other.until("operation_error")["reason"], "handoff_unknown_operation")
        self.wait_op(op, "unknown")
        again = self.host("anvil")
        ctx = again.context("build", "alpha")
        self.receipt(again, op, outcome)
        settled = self.wait_op(op, state)
        self.assertIsNone(settled["binding"].get("created"))
        if state == "failed":
            self.assertEqual(settled["op"]["receipt"]["reference"], outcome["reason"])
        # No per-receipt acknowledgement exists. Repeating the same terminal
        # report must be harmless and must not let a late event create a task.
        self.receipt(again, op, outcome)
        self.receipt(again, op, {"outcome": "task_created", "agent_task_id": "late"})
        self.assertEqual(again.until("operation_error")["reason"], "handoff_illegal_transition")
        self.assertEqual(self.wait_op(op, state), settled)
        goals = self.latest_goals(again, ctx)
        self.assertFalse(any(g["task_ref"] == f"task:{op}" for g in goals))

    def test_closed_while_disconnected_cancels_watch_after_readmission(self):
        self.check_offline_composer({"outcome": "composer_closed"}, "cancelled", restart=False)

    def test_unavailable_while_disconnected_settles_once_after_restart(self):
        self.check_offline_composer(
            {"outcome": "unavailable", "reason": "disabled"}, "failed", restart=True
        )

    def test_late_composer_reports_cannot_replace_a_task_receipt_even_after_loss(self):
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "task-one"})
        for state in ("running", "unknown"):
            if state == "unknown":
                host.close()
                self.peers.remove(host)
                self.wait_op(op, state)
                host = self.host("anvil")
            before = self.wait_op(op, state)
            for outcome in ({"outcome": "composer_closed"},
                            {"outcome": "unavailable", "reason": "disabled"}):
                self.receipt(host, op, outcome)
                self.assertEqual(host.until("operation_error")["reason"], "handoff_task_mismatch")
            self.assertEqual(self.wait_op(op, state), before)
        self.status(host, op, "task-one", "completed", "passed")
        self.assertTrue(self.wait_op(op, "succeeded")["op"]["receipt"]["verified"])

    def test_reports_are_bound_to_the_receiving_host_and_its_task(self):
        host, ctx, h = self.handed_off()
        op = h["operation_id"]
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "t-1"})
        other = self.host("ember")
        self.status(other, op, "t-1", "completed", "passed")
        self.assertEqual(other.until("operation_error", timeout=3)["reason"],
                         "handoff_unknown_operation")
        other.context(op, "alpha")
        other.task(op, 1, "succeeded")
        self.assertEqual(other.until("operation_error", timeout=3)["reason"],
                         "handoff_requires_bound_receipt")
        self.status(host, op, "t-2", "completed", "passed")
        self.assertEqual(host.until("operation_error", timeout=3)["reason"],
                         "handoff_task_mismatch")
        self.status(host, "op-never-issued", "t-1", "working")
        self.assertEqual(host.until("operation_error", timeout=3)["reason"],
                         "handoff_unknown_operation")
        self.wait_op(op, "running")

    def test_a_host_without_the_feature_gets_text_not_a_handoff(self):
        self.provider([{"status": 200, "body": offer()}])
        host = self.host("forge", FULL[:-1])
        host.acquire()
        ctx = host.context("build", "alpha")
        host.task("build", 3, "failed")
        reply = self.ask(host, ctx, "t1")
        self.assertEqual(reply["status"], "generated")
        self.assertIn("交给 Agent 检查", reply["reply"])
        self.none_within(host, "cognition_proposal", 0.6)
        self.assertEqual(self.ops(), [])

    def test_restart_marks_the_handoff_unknown_until_the_host_reports_again(self):
        host, ctx, h = self.handed_off()
        op = h["operation_id"]
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "t-1"})
        self.wait_op(op, "running")
        for p in self.peers:
            p.close()
        self.peers.clear()
        self.stop()
        self.start()
        self.wait_op(op, "unknown")
        # The same terminal reconnects and resends what its task runtime knows.
        # (It held the body before the restart, so it reconnects without it.)
        again = self.host("anvil-reconnect")
        self.status(again, op, "t-1", "completed", "passed")
        self.assertEqual(again.until("operation_error", timeout=3)["reason"],
                         "handoff_unknown_operation", "another host id cannot settle it")
        self.wait_op(op, "unknown")

    def test_lost_host_socket_retires_outcome_until_exact_task_reports_again(self):
        host, ctx, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "task-one"})
        submitted = self.wait_op(op, "running")
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "task-one"})
        self.latest_goals(host, ctx)
        self.assertEqual(self.wait_op(op, "running")["binding"]["reports"],
                         submitted["binding"]["reports"])
        host.close()
        self.peers.remove(host)
        lost = self.wait_op(op, "unknown")
        self.assertEqual(lost["binding"]["created"], "task-one")
        again = self.host("anvil")
        self.status(again, op, "task-other", "completed", "passed")
        self.assertEqual(again.until("operation_error")["reason"], "handoff_task_mismatch")
        self.wait_op(op, "unknown")
        self.status(again, op, "task-one", "completed", "passed")
        self.assertTrue(self.wait_op(op, "succeeded")["op"]["receipt"]["verified"])


class RestartContracts(DelegationContracts):
    def test_the_same_terminal_settles_its_handoff_after_a_coordinator_restart(self):
        host, ctx, h = self.handed_off(body=False)
        op = h["operation_id"]
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": "t-1"})
        self.wait_op(op, "running")
        for p in self.peers:
            p.close()
        self.peers.clear()
        self.stop()
        self.start()
        self.wait_op(op, "unknown")
        again = self.host("anvil")
        self.receipt(again, op, {"outcome": "task_created", "agent_task_id": "t-1"})
        self.status(again, op, "t-1", "completed", "passed")
        done = self.wait_op(op, "succeeded")
        self.assertTrue(done["op"]["receipt"]["verified"])


def own_tests():
    suite = unittest.TestSuite()
    for cls in (DelegationContracts, RestartContracts):
        names = sorted(n for n in cls.__dict__ if n.startswith("test_"))
        suite.addTests(cls(name) for name in names)
    return suite


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    result = unittest.TextTestRunner(verbosity=2).run(own_tests())
    report = dict(schema=1, scope=__doc__, passed=result.wasSuccessful(),
                  tests=result.testsRun,
                  failures=[str(t) for t, _ in result.failures + result.errors],
                  binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest(),
                  observations=OBSERVATIONS)
    args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    raise SystemExit(0 if report["passed"] else 1)
