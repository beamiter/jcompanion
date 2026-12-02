"""Offline tests for provider timing, attribution and cumulative reservations."""

import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import live_model_timing as timing


class ModelTimingTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        binary = root / "daemon"
        binary.write_bytes(b"test daemon, must never execute")
        config = root / "provider.json"
        config.write_text(json.dumps({
            "model": "work-model", "monthly_budget_usd": 0.002,
            "roles": {"fast": {"model": "fast-model"}, "deep": {"model": "deep-model"}},
            "credential": {"source": "file", "path": str(root / "missing-key")},
        }))
        config.chmod(0o600)
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        self.args = SimpleNamespace(binary=binary, expected_sha256=digest, profile=root,
                                    roles=timing.ROLES, samples=3, budget_micro_usd=5000, live=False)

    def test_offline_plan_checks_binary_and_does_not_invoke_the_daemon(self):
        with patch.object(timing, "invoke") as invoke:
            report = timing.measure(self.args)
            self.assertEqual(report["scope"], "local_plan")
            self.assertEqual(report["models"], {role: role + "-model" for role in timing.ROLES})
            self.assertEqual(report["batch_exposure_limit_micro_usd"], 2000)
            self.assertEqual(report["max_requests"], 9)
            self.assertEqual(report["live_requests"], 0)
            self.args.expected_sha256 = "0" * 64
            with self.assertRaisesRegex(ValueError, "expected SHA-256"):
                timing.measure(self.args)
            invoke.assert_not_called()

    def receipt(self, profile, role, first=30, unknown=False, amount_override=None):
        settled = 500 if unknown else 23
        billed = settled if amount_override is None else amount_override
        (profile / "usage-ledger.json").write_text(json.dumps(dict(
            spent_micro_usd=billed, monthly_spent_micro_usd=billed, unknown_billing=int(unknown), reserved={},
        )))
        model = role + "-model"
        events = [dict(check="local", model=model, role=role, known_price=True, credential_status="available"), dict(
            check="live", model=model, fixture="connection", attempt=1, stream=True,
            elapsed_ms=100, first_output_text_ms=None if unknown else first, http=None if unknown else 200,
            reserved_micro_usd=500, estimated_micro_usd=settled,
            accounting="unknown_billing" if unknown else "provider_usage",
        )]
        if unknown:
            return events, "Timeout", 1
        events[1]["usage"] = dict(input_tokens=90, output_tokens=28, total_tokens=118,
                                  cache_read_tokens=0, cache_write_30m_tokens=0, cache_write_12h_tokens=0,
                                  service_tier="default")
        events.append({"result": "connection_fixture_verified"})
        return events, None, 0

    def test_batch_reuses_only_reconciled_unused_reserve_and_reports_role_latency(self):
        self.args.live = True
        self.args.roles = ("work",)
        caps = []

        def invoke(_, profile, config, _env, flags):
            caps.append(config["daily_budget_usd"])
            self.assertEqual(config["daily_budget_usd"], config["monthly_budget_usd"])
            self.assertEqual(config["max_requests_per_session"], 1)
            self.assertTrue(config["structured_outputs"])
            self.assertFalse(config["tools"])
            self.assertEqual(flags, ["--role", "work", "--live", "--connection-fixture"])
            return self.receipt(profile, "work", first={1: 30, 2: 50, 3: 40}[len(caps)])

        with patch.object(timing, "invoke", side_effect=invoke):
            report = timing.measure(self.args)
        self.assertEqual(caps, [0.002, 0.001977, 0.001954])
        self.assertTrue(report["passed"])
        self.assertEqual(report["reconciled_reserved_micro_usd"], 1500)
        self.assertEqual(report["reconciled_settled_micro_usd"], 69)
        work = report["roles"]["work"]
        self.assertEqual(work["first_output_text_ms"], {"p50": 40, "p95": 50})
        self.assertEqual(work["provider_failure_rate"], 0)

    def test_timeout_with_unknown_cost_and_local_rejection_have_distinct_denominators(self):
        self.args.live = True
        self.args.roles = ("fast", "deep")

        def invoke(_, profile, config, _env, flags):
            if flags[1] == "fast":
                return self.receipt(profile, "fast", unknown=True)
            self.assertEqual(config["daily_budget_usd"], 0.0015)
            return [], "budget_exhausted", 1

        with patch.object(timing, "invoke", side_effect=invoke) as invoke:
            report = timing.measure(self.args)
            self.assertEqual(invoke.call_count, 2)
        self.assertFalse(report["passed"])
        fast, deep = (report["roles"][role] for role in self.args.roles)
        self.assertEqual(fast["unknown_billing"], 1)
        self.assertEqual(fast["provider_failure_rate"], 1)
        self.assertIsNone(deep["provider_failure_rate"])
        self.assertEqual(deep["probes_without_accounted_provider_attempt"], 1)

    def test_unreconciled_or_missing_receipt_stops_other_roles(self):
        self.args.live = True
        for mode in ("ledger", "role", "watchdog"):
            with self.subTest(mode=mode):
                def invoke(_, profile, _config, _env, _flags):
                    if mode == "ledger":
                        return self.receipt(profile, "fast", amount_override=30)
                    if mode == "role":
                        return self.receipt(profile, "deep")
                    return [], "probe_timeout", -9

                with patch.object(timing, "invoke", side_effect=invoke) as invoke:
                    report = timing.measure(self.args)
                    self.assertEqual(invoke.call_count, 1)
                self.assertFalse(report["passed"])
                self.assertEqual(report["stop_reason"], "unreconciled_probe_receipts")
                self.assertIsNone(report["roles"]["fast"]["provider_failure_rate"])


if __name__ == "__main__":
    unittest.main()
