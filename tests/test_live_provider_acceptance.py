#!/usr/bin/env python3
"""Offline contracts for the bounded cancellation smoke runner."""

import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import live_provider_acceptance as acceptance


class CancelOnlyTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        binary = root / "test-daemon"
        binary.write_bytes(b"not an executable")
        config = root / "provider.json"
        config.write_text(json.dumps(dict(model="gpt-6-luna", credential={"source": "file", "path": str(root / "absent")})))
        config.chmod(0o600)
        self.args = SimpleNamespace(binary=binary, expected_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                                    profile=root, cancel_only=True, live=False, timeout_ms=15000,
                                    budget_micro_usd=2000, after_strict=None, after_text=None)
        self.report = dict(schema="eva-candidate-probe/v1", scope="local_preflight", cases={}, observations={})

    def test_plan_checks_exact_digest_and_never_starts_the_daemon(self):
        with patch.object(acceptance, "invoke") as invoke:
            self.assertTrue(acceptance.measure(self.args, self.report))
            invoke.assert_not_called()
            self.assertEqual(self.report["scope"], "local_plan")
            self.assertEqual(self.report["plan"]["max_requests"], 1)
            self.assertEqual(self.report["plan"]["max_cumulative_reserved_micro_usd"], 2000)
            self.assertEqual(self.report["cases"], {})
            self.args.expected_sha256 = "a" * 64
            with self.assertRaisesRegex(ValueError, "expected SHA-256"):
                acceptance.measure(self.args, self.report)
            invoke.assert_not_called()

    def response(self, complete):
        def invoke(_, profile, config, _env, flags):
            if not flags:
                return [dict(check="local", known_price=True, credential_status="available", model="gpt-6-luna")], None, 0
            self.assertEqual(flags, ["--live", "--cancel-after-ms", "300"])
            self.assertEqual(config["max_requests_per_session"], 1)
            self.assertEqual(config["daily_budget_usd"], .002)
            self.assertEqual(config["monthly_budget_usd"], .002)
            amount = 23 if complete else 1016
            (profile / "usage-ledger.json").write_text(json.dumps(dict(
                spent_micro_usd=amount, monthly_spent_micro_usd=amount,
                unknown_billing=0 if complete else 1, reserved={})))
            row = dict(check="live", attempt=1, stream=True, elapsed_ms=104 if complete else 302,
                       first_output_text_ms=80 if complete else None, http=200 if complete else None,
                       reserved_micro_usd=1016, estimated_micro_usd=amount,
                       accounting="provider_usage" if complete else "unknown_billing")
            if complete:
                row["usage"] = dict(input_tokens=90, output_tokens=28, total_tokens=118,
                                    cache_read_tokens=0, cache_write_30m_tokens=0, cache_write_12h_tokens=0,
                                    service_tier="default")
                return [row, {"result": "strict_schema_verified"}], None, 0
            return [row], "Cancelled", 1
        return invoke

    def test_cancel_only_runs_one_live_invocation_and_preserves_unknown_cost(self):
        self.args.live = True
        with patch.object(acceptance, "invoke", side_effect=self.response(False)) as invoke:
            self.assertTrue(acceptance.measure(self.args, self.report))
            self.assertEqual(invoke.call_count, 2)  # One local check and one paid-path substitute.
        self.assertEqual(self.report["scope"], "openai_live")
        self.assertEqual(self.report["cases"], {"api.cancel": "passed"})
        self.assertEqual(self.report["ledger"]["unknown_billing"], 1)
        self.assertEqual(self.report["cumulative_reserved_micro_usd"], 1016)
        self.assertIsNone(self.report["observations"]["api.cancel"]["attempts"][0]["usage"])

    def test_completed_request_retains_its_usage_but_cannot_claim_cancel(self):
        self.args.live = True
        with patch.object(acceptance, "invoke", side_effect=self.response(True)) as invoke:
            self.assertFalse(acceptance.measure(self.args, self.report))
            self.assertEqual(invoke.call_count, 2)
        self.assertEqual(self.report["cases"], {"api.cancel": "failed"})
        self.assertEqual(self.report["ledger"]["spent_micro_usd"], 23)
        self.assertEqual(self.report["observations"]["api.cancel"]["attempts"][0]["usage"]["total_tokens"], 118)

    def test_provider_usage_requires_explicit_standard_tier(self):
        receipt = dict(
            check="live", attempt=1, stream=True, elapsed_ms=104, first_output_text_ms=80,
            http=200, reserved_micro_usd=1016, estimated_micro_usd=23, accounting="provider_usage",
            usage=dict(input_tokens=90, output_tokens=28, total_tokens=118, cache_read_tokens=0,
                       cache_write_30m_tokens=0, cache_write_12h_tokens=0),
        )
        with self.assertRaisesRegex(ValueError, "provider usage lacked the expected Standard tier"):
            acceptance.checked_attempts([receipt], True)


if __name__ == "__main__":
    unittest.main()
