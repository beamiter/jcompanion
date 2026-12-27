#!/usr/bin/env python3
"""Real coordinator IPC with a simulated transport and synthetic credential."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time
import unittest

from cognition_contracts import CONTINUOUS, CognitionContracts, decision, envelope
import ipc_contracts as ipc
from tool_contracts import call

FEATURES = CONTINUOUS + ["dialogue_progress_v1", "provider_controls_v1"]
ROLES = {
    "fast": {"model": "gpt-6-luna", "max_output_tokens": 128, "reasoning_effort": "none"},
    "work": {"model": "gpt-6.2-sol", "max_output_tokens": 512, "reasoning_effort": "low"},
    "deep": {"model": "gpt-6.2-astra", "max_output_tokens": 768, "reasoning_effort": "high"},
}


def reply():
    return envelope(decision(mode="reply", utterance="I used the requested route.",
                    gesture=None, attention_ref=None, evidence_refs=[], proposal=None,
                    explanation="Synthetic configured provider."))


class Controls(CognitionContracts):
    def configure(self, responses, **overrides):
        self.env["EVA_COMPANION_OPENAI_API_KEY"] = "fixture-only-no-network"
        overrides.setdefault("roles", ROLES)
        self.provider(responses, **overrides)

    def routed(self, host, context, turn, role, expected="generating"):
        host.send(dict(type="dialogue_start_routed", turn_id=turn, context=context,
                       text="Synthetic question", approved_selection=None, role=role))
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == turn)["status"], expected)

    def test_routed_model_and_defaults_are_bound_to_each_attempt(self):
        self.configure([{"status": 200, "body": reply()}] * 3)
        host = self.host("ember", FEATURES)
        context = host.context(project="alpha")
        view = host.until("provider_state")["view"]
        self.assertEqual(view["mode"], "on_demand")
        self.assertEqual([m["role"] for m in view["models"]], ["fast", "work", "deep"])
        self.routed(host, context, "t-deep", "deep")
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == "t-deep")["status"], "generated")
        self.assertEqual(self.ask(host, context, "t-work")["status"], "generated")
        self.routed(host, context, "t-fast", "fast")
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == "t-fast")["status"], "generated")
        self.assertEqual([request["model"] for request in self.requests()],
                         ["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6-luna"])
        self.assertEqual([request["reasoning"]["effort"] for request in self.requests()],
                         ["high", "low", "none"])
        self.assertEqual([request["max_output_tokens"] for request in self.requests()],
                         [768, 512, 128])
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        self.assertEqual(ledger["spent_micro_usd"], 38380)
        self.assertEqual(ledger["reserved"], {})

    def test_usage_while_running_observes_reservation_then_settlement(self):
        self.configure([{"status": 200, "body": reply(), "delay_ms": 1500}],
                       monthly_budget_usd=2)
        host = self.host("ember", FEATURES)
        context = host.context(project="alpha")

        def usage():
            output = subprocess.check_output([ipc.BINARY, "--usage", self.profile],
                                             env={}, text=True, timeout=3)
            for private in ("t-private", "gpt-6", "fixture-only", "alpha"):
                self.assertNotIn(private, output)
            return json.loads(output)

        self.routed(host, context, "t-private", "deep")
        ledger = self.profile / "usage-ledger.json"
        deadline = time.monotonic() + 3
        while not ledger.exists() and time.monotonic() < deadline:
            time.sleep(.01)
        before = ledger.read_bytes()
        [hold] = json.loads(before)["reserved"].values()
        pending = usage()
        self.assertEqual(ledger.read_bytes(), before)
        self.assertEqual(pending["provider"], "configured")
        self.assertEqual(pending["pending_reservations"], 1)
        self.assertEqual(pending["reserved_micro_usd"], hold["micro_usd"])
        for key, limit in (("today", 500000), ("month", 2000000)):
            self.assertEqual(pending[key], dict(
                spent_micro_usd=0, committed_micro_usd=hold["micro_usd"],
                limit_micro_usd=limit, remaining_micro_usd=limit - hold["micro_usd"]))
        done = host.until("dialogue", lambda r: r["turn_id"] == "t-private", timeout=6)
        self.assertEqual(done["status"], "generated")
        settled = usage()
        self.assertEqual(settled["pending_reservations"], 0)
        cost = 1800 * 8 + 400 * 40  # Deep route, micro-USD per input/output token.
        self.assertEqual(settled["today"]["spent_micro_usd"], cost)
        self.assertEqual(settled["month"]["remaining_micro_usd"], 2000000 - cost)
        self.assertEqual(settled["unknown_billing_today"], 0)
        self.assertEqual(len(self.requests()), 1)

    def test_unadvertised_or_unconfigured_does_not_use_another_route(self):
        self.provider([{"status": 200, "body": reply()}])
        host = self.host("ember", FEATURES)
        context = host.context(project="alpha")
        self.routed(host, context, "t-deep", "deep", "provider_RoleUnavailable")
        old = self.host("anvil", CONTINUOUS)
        old_context = old.context(project="alpha")
        self.routed(old, old_context, "t-old", "fast", "provider_RoleUnavailable")
        self.assertEqual(self.requests(), [])
        self.assertEqual(self.ask(old, old_context, "t-default")["status"], "generated")

    def test_tool_round_keeps_its_origin_model_and_budget(self):
        roles = dict(ROLES, deep=dict(ROLES["deep"], tools=True, stream=True))
        self.configure([
            {"status": 200, "body": call("list_goals", {}, "fixture-call")},
            {"status": 200, "body": reply()},
        ], roles=roles)
        host = self.host("anvil", FEATURES)
        context = host.context(project="alpha")
        self.routed(host, context, "t-tool", "deep")
        done = host.until("dialogue", lambda r: r["turn_id"] == "t-tool")
        self.assertEqual(done["status"], "generated")
        first, second = self.requests()
        for request in (first, second):
            self.assertEqual(request["model"], "gpt-6.2-astra")
            self.assertTrue(request["stream"])
            self.assertEqual(request["max_output_tokens"], 768)
        self.assertEqual(second["input"][-1]["type"], "function_call_output")
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        self.assertEqual(ledger["spent_micro_usd"], 40000)
        self.assertEqual(ledger["reserved"], {})

    def test_pause_cancels_pending_reply_and_survives_restart(self):
        self.configure([{"status": 200, "body": reply(), "delay_ms": 900}])
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        self.routed(host, context, "to-cancel", "deep")
        host.send(dict(type="provider_set_mode", mode="local"))
        host.until("provider_state", lambda r: r["view"]["mode"] == "local")
        done = host.until("dialogue", lambda r: r["turn_id"] == "to-cancel")
        self.assertEqual(done["status"], "provider_Cancelled")
        self.assertIsNone(done["reply"])
        self.stop()
        self.start()
        fresh = self.host("forge", FEATURES)
        current = fresh.context(project="alpha")
        self.assertEqual(fresh.until("provider_state")["view"]["mode"], "local")
        fresh.send(dict(type="dialogue_start", turn_id="offline", context=current,
                        text="Local test", approved_selection=None))
        self.assertEqual(fresh.until("dialogue", lambda r: r["turn_id"] == "offline")["status"], "offline")
        fresh.send(dict(type="provider_set_mode", mode="limited"))
        error = fresh.until("operation_error", lambda r: r.get("operation") == "provider_mode")
        self.assertEqual(error["reason"], "mode_not_configured")

    def test_native_probe_is_fixed_and_reports_accounting(self):
        probe = envelope({"ok": True}, (100, 10))
        self.configure([{"status": 200, "body": probe}])
        host = self.host("frost", FEATURES)
        host.context(project="private-untransmitted-fixture")
        host.send(dict(type="provider_check", role="fast", live=False))
        final = lambda r: r["view"]["phase"] == "finished"
        result = host.until("provider_check_result", final)["view"]
        self.assertEqual(result["status"], "credential_available")
        self.assertEqual(self.requests(), [])
        host.send(dict(type="provider_check", role="fast", live=True))
        host.until("provider_check_result", lambda r: r["view"]["phase"] == "checking")
        result = host.until("provider_check_result", final)["view"]
        self.assertEqual(result["status"], "connected")
        self.assertEqual(result["estimated_micro_usd"], 15)
        self.assertTrue(result["usage_reported"])
        [request] = self.requests()
        self.assertEqual(request["input"], "Confirm readiness.")
        self.assertEqual(request["model"], "gpt-6-luna")
        self.assertNotIn("private-untransmitted-fixture", json.dumps(request))
        self.assertEqual(request["max_output_tokens"], 64)
        self.assertFalse(request["store"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("use an isolated test session with XDG_SESSION_ID=" + ipc.SESSION)
    ipc.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(Controls(name) for name in Controls.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps({
        "passed": result.wasSuccessful(), "tests": result.testsRun,
        "binary_sha256": hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest(),
    }) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
