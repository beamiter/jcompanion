#!/usr/bin/env python3
"""Exercise earned milestones through a real daemon with accepted synthetic host facts.

The fresh profile has no provider configuration or credential. This checks IPC
and local scheduling, with no native pixels or live model calls.
"""
import argparse
import hashlib
import json
from pathlib import Path
import time
import unittest

import cognition_contracts as cognition
import ipc_contracts as ipc

OBSERVATIONS = []


class MilestoneContracts(cognition.CognitionContracts):
    def input(self, peer, active):
        peer.send(dict(type="host_metadata", connection_nonce=peer.nonce,
                       admission_epoch=peer.epoch,
                       metadata=dict(type="input", active=active, selecting=False)))

    def milestone(self, peer):
        return peer.until("cognition_notice", lambda row:
                          row["notice"]["notice_id"].startswith("milestone-"), timeout=4)["notice"]

    def test_first_and_fifth_success_are_local_and_focus_replay_never_earns_twice(self):
        host = self.host("forge")
        token = host.acquire()
        host.send(dict(type="presented", token=token))
        first = None
        for count in range(1, 6):
            task = f"build-{count}"
            context = host.context(task, "alpha", revision=count)
            host.task(task, 1, "running")
            host.task(task, 2, "succeeded")
            if count in (1, 5):
                notice = self.milestone(host)
                self.assertEqual(notice["context"], context)
                self.assertEqual(notice["task_ref"], f"task:{task}")
                self.assertEqual(notice["evidence_refs"], [f"evt:task:{task}:2:succeeded"])
                self.assertIn("第一次" if count == 1 else "5 次", notice["text"])
                OBSERVATIONS.append(dict(count=count, notice=notice))
                first = notice if count == 1 else first
            else:
                self.none_within(host, "cognition_notice", .25)
        host.context(None, "alpha", revision=6, pane="other")
        time.sleep(.2)
        host.context("build-1", "alpha", revision=7)
        host.task("build-1", 2, "succeeded")
        self.none_within(host, "cognition_notice", .5)
        self.assertEqual(self.requests(), [])
        self.assertFalse((self.profile / "usage-ledger.json").exists())
        self.assertFalse((self.profile / "provider.json").exists())
        self.assertIsNotNone(first)

    def test_success_during_input_waits_for_the_exact_source_to_be_idle(self):
        host = self.host("frost")
        token = host.acquire()
        host.send(dict(type="presented", token=token))
        context = host.context("build", "alpha")
        self.input(host, True)
        host.task("build", 1, "running")
        host.task("build", 2, "succeeded")
        self.none_within(host, "cognition_notice", .4)
        host.context(None, "alpha", revision=2, pane="notes")
        self.input(host, False)
        self.none_within(host, "cognition_notice", .4)
        context = host.context("build", "alpha", revision=3)
        notice = self.milestone(host)
        self.assertEqual(notice["context"], context)
        self.assertEqual(notice["evidence_refs"], ["evt:task:build:2:succeeded"])
        self.none_within(host, "cognition_notice", .4)
        self.assertEqual(self.requests(), [])
        self.assertFalse((self.profile / "usage-ledger.json").exists())
        OBSERVATIONS.append(dict(deferred=True, notice=notice))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    ipc.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(MilestoneContracts(name) for name in MilestoneContracts.__dict__
                               if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    report = dict(passed=result.wasSuccessful(), scope=__doc__, provider_requests=0,
                  binary_sha256=hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest(),
                  observations=OBSERVATIONS)
    args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return int(not result.wasSuccessful())


if __name__ == "__main__":
    raise SystemExit(main())
