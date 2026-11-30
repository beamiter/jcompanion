#!/usr/bin/env python3
"""Daemon IPC for temporary proactive suggestion controls using a simulated provider."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import time
import unittest

from cognition_contracts import CONTINUOUS, NoticeContracts, decision, envelope
import history_contracts
import ipc_contracts as legacy


CONTROLS = CONTINUOUS + ["proactivity_controls_v1"]
TWO_HOURS_MS = 7_200_000


class ProactivityContracts(NoticeContracts):
    def controls(self, name="frost"):
        return self.host(name, CONTROLS)

    def view(self, host, context, predicate=lambda _: True):
        return host.until("proactivity_state", lambda reply:
                          reply["context"] == context and predicate(reply["view"]))["view"]

    def change(self, host, context, action, predicate):
        host.pending.clear()
        host.send(dict(type="proactivity_control", context=context, action=action))
        return self.view(host, context, predicate)

    def wait_for_requests(self, count):
        deadline = time.monotonic() + 4
        while len(self.requests()) < count:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)

    def test_controls_are_negotiated_and_require_the_exact_observed_task(self):
        legacy_host = self.host("older-host", CONTINUOUS)
        legacy_context = legacy_host.context()
        legacy_host.send(dict(type="proactivity_control", context=legacy_context, action="focus_two_hours"))
        self.assertEqual(legacy_host.until("operation_error")["reason"],
                         "proactivity_controls_not_negotiated")

        host = self.controls()
        context = host.context("build", "alpha")
        initial = self.view(host, context)
        self.assertFalse(initial["task_available"])
        without_fact = self.change(host, context, "pause_task", lambda v: v["status"] == "task_unavailable")
        self.assertIsNone(without_fact["task_remaining_ms"])
        host.task("build", 1, "running")
        self.view(host, context, lambda v: v["task_available"])
        different_pane = dict(context, pane_id="other-pane")
        refused = self.change(host, different_pane, "pause_task", lambda v: v["status"] == "stale_context")
        self.assertIsNone(refused["task_remaining_ms"])
        paused = self.change(host, context, "pause_task", lambda v: v["task_remaining_ms"] is not None)
        self.assertLessEqual(paused["task_remaining_ms"], TWO_HOURS_MS)
        other = self.controls("ember")
        other_context = other.context("run", "alpha")
        other.task("run", 1, "running")
        self.assertIsNone(self.view(other, other_context, lambda v: v["task_available"])["task_remaining_ms"])
        self.change(host, context, "resume_task", lambda v: v["task_remaining_ms"] is None)

    def test_focus_keeps_its_deadline_across_repeats_reconnect_and_lock(self):
        host = self.controls()
        context = host.context()
        self.view(host, context)
        active = self.change(host, context, "focus_two_hours", lambda v: v["focus_remaining_ms"] is not None)
        self.assertEqual(active["focus_remaining_ms"], TWO_HOURS_MS)
        time.sleep(0.06)
        repeated = self.change(host, context, "focus_two_hours", lambda v:
                               v["focus_remaining_ms"] is not None and
                               v["focus_remaining_ms"] < active["focus_remaining_ms"])
        self.assertLess(repeated["focus_remaining_ms"], active["focus_remaining_ms"])
        host.close()
        peer = self.controls("ember")
        context = peer.context()
        reconnected = self.view(peer, context, lambda v: v["focus_remaining_ms"] is not None)
        self.assertLessEqual(reconnected["focus_remaining_ms"], repeated["focus_remaining_ms"])

        desktop = history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        self.view(peer, context, lambda v: v["status"] == "desktop_unusable")
        refused = self.change(peer, context, "end_focus", lambda v: v["status"] == "desktop_unusable")
        self.assertIsNone(refused["focus_remaining_ms"])
        desktop.lock(False)
        self.view(peer, context, lambda v: v["focus_remaining_ms"] is not None)
        self.change(peer, context, "end_focus", lambda v: v["focus_remaining_ms"] is None)
        self.change(peer, context, "focus_two_hours", lambda v: v["focus_remaining_ms"] is not None)
        self.stop()
        self.start()
        after_restart = self.controls().context()
        self.assertIsNone(self.view(self.peers[-1], after_restart)["focus_remaining_ms"])

    def test_task_pause_cancels_an_inflight_provider_reply_even_if_resumed_immediately(self):
        self.provider([
            {"status": 200, "body": envelope(self.notice_decision()), "delay_ms": 1300},
            {"status": 200, "body": envelope(decision())},
        ], proactivity="companion")
        host = self.controls()
        host.acquire()
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        self.wait_for_requests(1)
        host.pending.clear()
        host.send(dict(type="proactivity_control", context=context, action="pause_task"))
        host.send(dict(type="proactivity_control", context=context, action="resume_task"))
        self.view(host, context, lambda v: v["task_remaining_ms"] is not None)
        self.view(host, context, lambda v: v["task_remaining_ms"] is None and v["task_available"])
        self.none_within(host, "cognition_notice", 1.6)
        self.assertEqual(len(self.requests()), 1)
        self.change(host, context, "focus_two_hours", lambda v: v["focus_remaining_ms"] is not None)
        self.assertEqual(self.ask(host, context, "explicit-while-focused")["status"], "generated")

    def test_focus_revokes_only_proactive_notices_and_requested_watch_stays_local(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        host = self.controls()
        host.acquire()
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        notice = host.until("cognition_notice")["notice"]
        self.assertTrue(notice["notice_id"].startswith("notice-"))

        context = host.context("run", "alpha", 2)
        host.task("run", 1, "running")
        self.view(host, context, lambda v: v["task_available"])
        host.send(dict(type="watch_task", context=context))
        self.assertEqual(host.until("cognition_proposal_result")["status"], "goal_active")
        self.change(host, context, "focus_two_hours", lambda v: v["focus_remaining_ms"] is not None)
        self.assertEqual(host.until("cognition_notice_revoked")["notice_id"], notice["notice_id"])
        host.task("run", 2, "succeeded")
        watch = host.until("cognition_notice")["notice"]
        self.assertTrue(watch["notice_id"].startswith("notice-goal-"), watch)
        self.assertEqual(watch["task_ref"], "task:run")
        self.none_within(host, "cognition_notice_revoked", 0.25)
        self.assertEqual(len(self.requests()), 1)

    def test_task_pause_drops_new_wakes_without_affecting_other_tasks(self):
        other_notice = self.notice_decision(mode="report_status", attention_ref="task:other",
                                            evidence_refs=["evt:task:other:2:failed"],
                                            utterance="The other task failed.", proposal=None)
        self.provider([{"status": 200, "body": envelope(other_notice)}], proactivity="companion")
        host = self.controls()
        host.acquire()
        context = host.context("build", "alpha")
        host.task("build", 1, "running")
        self.view(host, context, lambda v: v["task_available"])
        self.change(host, context, "pause_task", lambda v: v["task_remaining_ms"] is not None)
        host.task("build", 2, "failed")
        self.none_within(host, "cognition_notice", 0.3)
        self.assertEqual(self.requests(), [])

        context = host.context("other", "alpha", 2)
        host.task("other", 2, "failed")
        self.wait_for_requests(1)
        self.assertEqual(host.until("cognition_notice")["notice"]["task_ref"], "task:other")
        [request] = self.requests()
        self.assertIn("evt:task:other:2:failed", request["input"][1]["content"][0]["text"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(ProactivityContracts(name) for name in ProactivityContracts.__dict__
                               if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    report = dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
                  failures=[str(test) for test, _ in result.failures + result.errors],
                  binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest())
    args.report.write_text(json.dumps(report, indent=2) + "\n")
    raise SystemExit(0 if report["passed"] else 1)
