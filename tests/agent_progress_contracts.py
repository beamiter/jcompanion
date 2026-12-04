#!/usr/bin/env python3
"""Authenticated native progress IPC with an optional real five-minute wait.

Use production_curl_fixture.py for the normal release CurlTransport. The host
runtime and provider responses are synthetic. No production timeout is changed.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import time
import unittest

import delegation_contracts as delegation
import ipc_contracts as legacy


FEATURES = delegation.FULL + ["proactivity_controls_v1", "agent_task_progress_v1"]
OBSERVATIONS = []


class AgentProgressContracts(delegation.DelegationContracts):
    def host(self, name, features=FEATURES):
        return super().host(name, features)

    def progress(self, host, operation, task, sequence=10, runtime="runtime-a", epoch=1):
        host.send(dict(type="agent_task_progress", operation_id=operation,
                       agent_task_id=task, runtime_id=runtime, epoch=epoch,
                       sequence=sequence))

    def focused(self, host, context, active):
        host.send(dict(type="proactivity_control", context=context,
                       action="focus_two_hours" if active else "end_focus"))
        return host.until("proactivity_state", lambda reply:
                          reply["context"] == context and
                          (reply["view"]["focus_remaining_ms"] is not None) == active)

    def prepare_operations(self, count=1):
        self.provider([{"status": 200, "body": delegation.offer()} for _ in range(count)],
                      proactivity="companion")
        host = self.host("progress-host")
        token = host.acquire()
        host.send(dict(type="presented", token=token))
        context = host.context("build", "alpha")
        self.focused(host, context, True)
        host.task("build", 3, "failed")
        operations = []
        for index in range(count):
            self.assertEqual(self.ask(host, context, f"offer-{index}")["status"], "generated")
            proposal = host.until("cognition_proposal")["proposal"]
            host.send(dict(type="cognition_proposal_approve", context=context,
                           proposal_id=proposal["proposal_id"], digest=proposal["digest"]))
            self.assertEqual(self.result(host, proposal["proposal_id"]), "handoff_sent")
            operation = host.until("agent_handoff")["handoff"]["operation_id"]
            task = f"native-task-{index}"
            self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": task})
            self.status(host, operation, task, "working")
            self.wait_op(operation, "running")
            operations.append((operation, task))
        self.focused(host, context, False)
        return host, context, operations

    def test_progress_requires_capability_and_exact_active_binding(self):
        older = self.host("older", delegation.FULL)
        self.progress(older, "unknown", "unknown")
        self.assertEqual(older.until("operation_error")["reason"],
                         "agent_task_progress_not_negotiated")
        host, context, [(operation, task)] = self.prepare_operations()
        other = self.host("other-progress-host")
        other.context(project="alpha")
        for peer, op, task_id in [(other, operation, task), (host, "unknown", task),
                                  (host, operation, "wrong-task")]:
            self.progress(peer, op, task_id)
            self.assertEqual(peer.until("operation_error")["reason"],
                             "agent_task_progress_unbound")
        self.progress(host, operation, task)
        self.none_within(host, "cognition_notice", 0.3)
        self.assertEqual(len(self.requests()), 1)

    def test_stale_cursors_and_waiting_or_validation_cannot_observe_progress(self):
        host, context, [(operation, task)] = self.prepare_operations()
        self.progress(host, operation, task)
        self.progress(host, operation, task, sequence=9)
        self.assertEqual(host.until("operation_error")["reason"], "stale_agent_progress")
        self.progress(host, operation, task, runtime="runtime-b")
        self.progress(host, operation, task, runtime="runtime-a")
        self.assertEqual(host.until("operation_error")["reason"], "stale_agent_progress")
        for state, validation in [("waiting_for_approval", "not_run"),
                                  ("waiting_for_human", "not_run"),
                                  ("working", "running")]:
            self.status(host, operation, task, state, validation)
            self.progress(host, operation, task, runtime="runtime-b")
            self.assertEqual(host.until("operation_error")["reason"],
                             "agent_task_progress_unbound")
        self.none_within(host, "cognition_notice", 0.3)
        self.assertEqual(len(self.requests()), 1)

    def test_real_five_minute_inactivity_and_withdrawal(self):
        host, context, operations = self.prepare_operations(2)
        started = time.monotonic()
        next_heartbeat = started
        deadline = started + 315
        notices = {}
        trace = []
        while time.monotonic() < deadline and len(notices) < len(operations):
            now = time.monotonic()
            if now >= next_heartbeat:
                for operation, task in operations:
                    self.progress(host, operation, task)
                trace.append(dict(kind="heartbeat", elapsed_ms=round((now - started) * 1000)))
                next_heartbeat = now + 30
            try:
                reply = host.read(min(deadline, next_heartbeat, now + 1))
            except TimeoutError:
                continue
            if reply["type"] == "operation_error":
                self.fail(str(reply))
            if reply["type"] != "cognition_notice":
                continue
            notice = reply["notice"]
            self.assertIn(notice["task_ref"], [f"task:{op}" for op, _ in operations])
            elapsed = time.monotonic() - started
            self.assertGreaterEqual(elapsed, 299)
            self.assertEqual(notice["mode"], "report_status")
            self.assertIsNone(notice["offer"])
            self.assertIn("5 分钟", notice["text"])
            self.assertIn("运行中", notice["text"])
            self.assertNotIn(notice["task_ref"], notices)
            notices[notice["task_ref"]] = notice
            trace.append(dict(kind="notice", elapsed_ms=round(elapsed * 1000), notice=notice))
        self.assertEqual(len(notices), len(operations), trace)
        self.assertEqual(len(self.requests()), 2, "local observation consumes no model calls")
        first, second = operations
        self.progress(host, *first, sequence=11)
        revoked = host.until("cognition_notice_revoked", timeout=3)
        self.assertEqual(revoked["notice_id"], notices[f"task:{first[0]}"]["notice_id"])
        self.status(host, *second, "waiting_for_human")
        revoked = host.until("cognition_notice_revoked", timeout=3)
        self.assertEqual(revoked["notice_id"], notices[f"task:{second[0]}"]["notice_id"])
        self.none_within(host, "cognition_notice", 1)
        self.assertEqual(len(self.requests()), 2)
        OBSERVATIONS.append(dict(test="real-five-minute-inactivity", trace=trace,
                                 elapsed_ms=round((time.monotonic() - started) * 1000),
                                 provider_requests=2, local_notices=2,
                                 positive_progress_revoked=True, waiting_revoked=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--long", action="store_true", help="wait the actual five-minute threshold")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    names = [name for name in AgentProgressContracts.__dict__ if name.startswith("test_")
             and (args.long or name != "test_real_five_minute_inactivity_and_withdrawal")]
    result = unittest.TextTestRunner(verbosity=2).run(
        unittest.TestSuite(AgentProgressContracts(name) for name in names))
    args.report.write_text(json.dumps(dict(passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest(),
        observations=OBSERVATIONS), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
