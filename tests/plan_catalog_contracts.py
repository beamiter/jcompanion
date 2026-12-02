#!/usr/bin/env python3
"""Read-only desktop plan discovery over the normal admitted host IPC."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import time
import unittest

import plan_runtime_contracts as runtime
import ipc_contracts as legacy
import history_contracts


class CatalogContracts(runtime.PlanContracts):
    def catalog(self, host, context):
        host.send(dict(type="plan_catalog", context=context))
        reply = host.until("plan_catalog")
        self.assertEqual(reply["context"], context)
        self.assertLessEqual(len(reply["plans"]), 16)
        self.assertLessEqual(len(json.dumps(reply).encode()), legacy.MAX_FRAME)
        return reply["plans"]

    def test_catalog_uses_exact_current_context_and_survives_restart_readonly(self):
        host, context, _, plan_id = self.prepare()
        before = (self.profile / "plans.json").read_bytes()
        [entry] = self.catalog(host, context)
        self.assertEqual(entry["plan_id"], plan_id)
        self.assertEqual(entry["origin"], context)
        self.assertEqual(entry["label"], "Investigate build")
        self.assertEqual((entry["node_count"], entry["state"], entry["retirable"]), (2, "unstarted", True))
        self.assertEqual(entry["counts"], dict(ready=1, blocked=1, in_flight=0, completed=0, failed=0, cancelled=0, unknown=0))
        for forged in [dict(context, host_id="foreign-host"), dict(context, pane_id="foreign-pane"),
                       dict(context, project_id="foreign-project"), dict(context, revision=context["revision"] + 1)]:
            host.send(dict(type="plan_catalog", context=forged))
            error = host.until("plan_catalog_result")
            self.assertEqual(error, dict(type="plan_catalog_result", context=forged, status="stale_context"))
        other_pane = host.context(project="alpha", pane="other-pane", revision=2)
        self.assertEqual(self.catalog(host, other_pane), [])
        other_project = host.context(project="beta", pane="pane-a", revision=3)
        self.assertEqual(self.catalog(host, other_project), [])
        current = host.context(project="alpha", pane="pane-a", revision=4)
        [again] = self.catalog(host, current)
        self.assertEqual(again, entry)
        host.send(dict(type="plan_catalog", context=context))
        self.assertEqual(host.until("plan_catalog_result")["status"], "stale_context")
        self.assertEqual((self.profile / "plans.json").read_bytes(), before)
        self.assertEqual(self.ops(), [])
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.stop()
        self.start()
        host = self.host("plan-host")
        current = host.context(project="alpha", pane="pane-a", revision=5)
        self.assertEqual(self.catalog(host, current), [entry])
        self.assertEqual((self.profile / "plans.json").read_bytes(), before)

    def test_catalog_qualifies_live_unknown_and_verified_task_states(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        [live] = self.catalog(host, context)
        self.assertEqual(live["state"], "in_flight")
        self.assertEqual(live["counts"]["in_flight"], 1)
        self.assertFalse(live["retirable"])
        host.close()
        self.peers.remove(host)
        self.wait_op(operation, "unknown")
        host = self.host("plan-host")
        current = host.context(project="alpha", revision=2)
        [unknown] = self.catalog(host, current)
        self.assertEqual(unknown["state"], "unknown")
        self.assertEqual(unknown["counts"]["unknown"], 1)
        self.assertFalse(unknown["retirable"])
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "catalog-task"})
        self.status(host, operation, "catalog-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        [completed] = self.catalog(host, current)
        self.assertEqual(completed["plan_id"], plan_id)
        self.assertEqual(completed["state"], "ready")
        self.assertEqual(completed["counts"]["completed"], 1)
        self.assertEqual(completed["counts"]["ready"], 1)
        self.assertTrue(completed["retirable"])

    def test_locked_desktop_permits_catalog_and_refuses_plan_mutation(self):
        host, context, _, plan_id = self.prepare()
        original = self.read_plan(host, context, plan_id)
        before = (self.profile / "plans.json").read_bytes()
        desktop = history_contracts.DesktopPeer(self.path, "catalog-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            path = self.profile / "residence.json"
            if path.exists() and json.loads(path.read_text()).get("locked"):
                break
            time.sleep(.01)
        else:
            self.fail("private desktop lock was not observed")
        self.assertEqual(self.catalog(host, context)[0]["plan_id"], plan_id)
        host.send(dict(type="plan_create", context=context, plan_json=original["plan_json"]))
        self.assertEqual(host.until("plan_result")["status"], "desktop_locked_or_unknown")
        self.assertEqual(self.retire(host, context, plan_id, original["retirement_digest"]), "desktop_locked_or_unknown")
        self.assertEqual((self.profile / "plans.json").read_bytes(), before)
        self.assertEqual(self.ops(), [])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(CatalogContracts(name) for name in CatalogContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
