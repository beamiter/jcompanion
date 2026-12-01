#!/usr/bin/env python3
"""Offline regressions for approval, isolation, credential handling, and billing.

All provider receipts in this file are deliberately synthetic. No network and
no actual key are needed. A real daemon plan can separately be verified with
the runner's prepare/verify commands.
"""

import contextlib
import copy
import fcntl
import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "eva-responses-acceptance.py"
SPEC = importlib.util.spec_from_file_location("eva_responses_acceptance", SCRIPT)
runner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runner)


def fixture_plan(fixture="text", budget=runner.DEFAULT_BUDGET):
    body = dict(model=runner.MODEL, store=False, service_tier="default",
                max_output_tokens=runner.MAX_OUTPUT_TOKENS, stream=fixture == "grounded",
                input=[dict(role="user", content="Synthetic PAPAYA-47 only.")])
    wire = json.dumps(body, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()
    return dict(check="plan", schema=runner.PLAN_SCHEMA, fixture=fixture, model=runner.MODEL,
                initial_request=body, initial_request_sha256=runner.digest(wire), initial_request_bytes=len(wire),
                max_request_bytes=16_384, input_margin_tokens=2048, max_output_tokens=runner.MAX_OUTPUT_TOKENS,
                max_requests=dict(runner.FIXTURES)[fixture], max_cumulative_reservation_micro_usd=budget,
                price=copy.deepcopy(runner.PRICE), price_version="synthetic-test-price",
                initial_reserved_micro_usd=runner.reserve(len(wire) + 2048, runner.MAX_OUTPUT_TOKENS),
                per_request_upper_micro_usd=runner.reserve(16_384 + 2048, runner.MAX_OUTPUT_TOKENS))


def usage(**overrides):
    result = dict(input_tokens=100, output_tokens=20, total_tokens=120, cache_read_tokens=0,
                  cache_write_30m_tokens=0, cache_write_12h_tokens=0, reasoning_tokens=10,
                  service_tier="default")
    result.update(overrides)
    return result


def receipt(plan, attempt=1, previous=0, mode="provider_usage"):
    size = plan["initial_request_bytes"] + (attempt - 1) * 100
    upper = size + plan["input_margin_tokens"]
    reserved = runner.reserve(upper, plan["max_output_tokens"])
    return dict(check="live", attempt=attempt, fixture=plan["fixture"], model=runner.MODEL,
                stream=plan["initial_request"]["stream"], elapsed_ms=100,
                first_output_text_ms=30 if plan["initial_request"]["stream"] else None,
                http=200 if mode == "provider_usage" else None,
                request_sha256=plan["initial_request_sha256"] if attempt == 1 else runner.digest(str(attempt).encode()),
                request_bytes=size, input_upper_tokens=upper, reserved_micro_usd=reserved,
                cumulative_reserved_micro_usd=previous + reserved, accounting=mode,
                estimated_micro_usd=20 if mode == "provider_usage" else reserved,
                usage=usage() if mode == "provider_usage" else None,
                response_id="resp_synthetic_" + str(attempt) if mode == "provider_usage" else None,
                response_model=runner.MODEL if mode == "provider_usage" else None)


class AcceptanceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="eva-runner-unit-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.binary = self.root / "source-daemon"
        self.binary.write_bytes(b"synthetic-binary-never-executed")
        self.plan_dir = self.root / "plan"
        self.credential_channel = mock.patch.object(runner, "check_credential_channel", wraps=runner.check_credential_channel)
        self.credential_channel_check = self.credential_channel.start()
        self.credential_channel_check.return_value = None
        self.addCleanup(self.credential_channel.stop)

    def plan_invoke(self, binary, profile, config, fixture, live=False, credential_fd=None, network_environment=None):
        self.assertFalse(live)
        self.assertIsNone(credential_fd)
        return [fixture_plan(fixture, round(config["daily_budget_usd"] * 1_000_000))], None, 0

    def prepare(self, budget=runner.DEFAULT_BUDGET, proxy_policy="exact"):
        with mock.patch.object(runner, "invoke", side_effect=self.plan_invoke):
            result = runner.prepare(self.binary, self.plan_dir, budget, proxy_policy=proxy_policy)
        self.assertEqual(result["live_requests"], 0)
        return result["manifest_sha256"]

    def test_prepare_is_key_free_private_and_contains_exact_wire_data(self):
        with mock.patch.object(runner, "read_key", side_effect=AssertionError("must not read")):
            approved = self.prepare()
        manifest, actual = runner.load_manifest(self.plan_dir)
        self.assertEqual(actual, approved)
        self.assertEqual(manifest["max_requests"], 6)
        self.assertEqual(manifest["fixtures"][1]["plan"]["initial_request"]["input"][0]["content"], "Synthetic PAPAYA-47 only.")
        for path in (self.plan_dir, self.plan_dir / "manifest.json", self.plan_dir / "jcompaniond"):
            self.assertEqual(path.stat().st_mode & 0o077, 0)
        self.assertFalse((self.plan_dir / "approval-used.json").exists())

    def test_prepare_worst_case_budget_is_disclosed(self):
        self.prepare(budget=10_000)
        manifest, _ = runner.load_manifest(self.plan_dir)
        self.assertFalse(manifest["full_worst_case_fits_budget"])
        self.assertGreater(manifest["bounded_maximum_reservation_micro_usd"], 10_000)

    def test_verify_never_requests_a_key_or_marks_approval(self):
        self.prepare()
        with mock.patch.object(runner, "invoke", side_effect=self.plan_invoke), mock.patch.object(runner, "read_key", side_effect=AssertionError("key")):
            result = runner.verify(self.plan_dir)
        self.assertEqual(result["status"], "verified_offline")
        self.assertFalse(result["approval_consumed"])

    def test_missing_approval_cannot_start_process_or_read_key(self):
        with mock.patch.object(runner, "invoke") as invoke, mock.patch.object(runner, "read_key") as key:
            with self.assertRaisesRegex(runner.Rejected, "approval_missing"):
                runner.live(self.plan_dir, None)
        invoke.assert_not_called()
        key.assert_not_called()

    def test_manifest_tamper_stops_before_process_and_credential(self):
        approved = self.prepare()
        path = self.plan_dir / "manifest.json"
        path.write_bytes(path.read_bytes().replace(b"Synthetic PAPAYA-47 only.", b"Changed data."))
        with mock.patch.object(runner, "invoke") as invoke, mock.patch.object(runner, "read_key") as key:
            with self.assertRaisesRegex(runner.Rejected, "approval_missing"):
                runner.live(self.plan_dir, approved)
        invoke.assert_not_called()
        key.assert_not_called()

    def test_changed_binary_stops_before_credential(self):
        approved = self.prepare()
        binary = self.plan_dir / "jcompaniond"
        binary.chmod(0o700)
        binary.write_bytes(b"changed")
        with mock.patch.object(runner, "invoke") as invoke, mock.patch.object(runner, "read_key") as key:
            with self.assertRaisesRegex(runner.Rejected, "binary_changed"):
                runner.live(self.plan_dir, approved)
        invoke.assert_not_called()
        key.assert_not_called()

    def test_changed_daemon_plan_stops_before_credential(self):
        approved = self.prepare()
        def altered(*args, **kwargs):
            result = self.plan_invoke(*args, **kwargs)
            result[0][0]["extra_metadata"] = "changed"
            return result
        with mock.patch.object(runner, "invoke", side_effect=altered), mock.patch.object(runner, "read_key") as key:
            with self.assertRaisesRegex(runner.Rejected, "daemon_plan_changed"):
                runner.live(self.plan_dir, approved)
        key.assert_not_called()

    def test_missing_credential_channel_preserves_the_approval(self):
        approved = self.prepare()
        self.credential_channel_check.return_value = mock.DEFAULT
        with mock.patch.object(runner, "invoke", side_effect=self.plan_invoke), mock.patch.object(runner, "read_key") as key:
            result = runner.live(self.plan_dir, approved, credential_fd=-1)
        self.assertEqual(result, dict(status="rejected", reason="invalid_credential_fd", actual_requests=0,
                                      requests_dispatched_unknown=False))
        self.assertFalse((self.plan_dir / "approval-used.json").exists())
        self.assertFalse((self.plan_dir / "run-report.json").exists())
        key.assert_not_called()

    def test_expired_manifest_is_rejected(self):
        self.prepare()
        with mock.patch.object(runner.time, "time", return_value=10**10):
            with self.assertRaisesRegex(runner.Rejected, "manifest_expired"):
                runner.load_manifest(self.plan_dir)

    def test_approval_is_durably_consumed_before_key_failure(self):
        approved = self.prepare()
        def no_key(_):
            self.assertTrue((self.plan_dir / "approval-used.json").is_file())
            self.assertTrue((self.plan_dir / "run-report.json").is_file())
            raise runner.Rejected("credential_invalid")
        with mock.patch.object(runner, "invoke", side_effect=self.plan_invoke), mock.patch.object(runner, "read_key", side_effect=no_key):
            result = runner.live(self.plan_dir, approved)
        self.assertFalse(result["passed"])
        self.assertEqual(result["actual_requests"], 0)
        with mock.patch.object(runner, "invoke") as invoke, mock.patch.object(runner, "read_key") as key:
            with self.assertRaisesRegex(runner.Rejected, "approval_already_consumed"):
                runner.live(self.plan_dir, approved)
        invoke.assert_not_called()
        key.assert_not_called()

    def test_consumption_is_exclusive_even_if_callers_race(self):
        self.plan_dir.mkdir(mode=0o700)
        runner.consume_approval(self.plan_dir, "a" * 64, "b" * 32)
        with self.assertRaises(FileExistsError):
            runner.consume_approval(self.plan_dir, "a" * 64, "b" * 32)

    def test_full_synthetic_live_harness_reconciles_without_secret_artifacts(self):
        approved = self.prepare(budget=30_000)
        fake_key = b"synthetic-credential-never-real"
        calls = []
        def invoke(binary, profile, config, fixture, live=False, credential_fd=None, network_environment=None):
            if not live:
                return self.plan_invoke(binary, profile, config, fixture)
            self.assertEqual(os.pread(credential_fd, 4096, 0), fake_key)
            self.assertEqual(config["credential"], {"source": "fd", "fd": credential_fd})
            self.assertNotIn(fake_key.decode(), json.dumps(config))
            self.assertIsNone(runner.clean_environment(profile).get("OPENAI_API_KEY"))
            calls.append(fixture)
            plan = fixture_plan(fixture)
            rows = []
            cumulative = 0
            for attempt in range(1, dict(runner.FIXTURES)[fixture] + 1):
                event = receipt(plan, attempt, cumulative)
                cumulative = event["cumulative_reserved_micro_usd"]
                rows.append(event)
            amount = sum(row["estimated_micro_usd"] for row in rows)
            runner.write_new(profile / "usage-ledger.json", runner.canonical(dict(
                spent_micro_usd=amount, monthly_spent_micro_usd=amount, unknown_billing=0, reserved={})))
            return rows + [{"result": "acceptance_" + fixture + "_verified"}], None, 0
        with mock.patch.object(runner, "invoke", side_effect=invoke), mock.patch.object(runner, "read_key", return_value=bytearray(fake_key)):
            result = runner.live(self.plan_dir, approved)
        self.assertTrue(result["passed"])
        self.assertEqual(calls, ["text", "grounded", "tools"])
        self.assertEqual(result["actual_requests"], 6)
        self.assertEqual(result["estimated_micro_usd"], 120)
        self.assertEqual(result["unobserved_reservation_allowance_micro_usd"], 0)
        for path in self.plan_dir.iterdir():
            self.assertNotIn(fake_key, path.read_bytes())

    def test_transport_interruption_preserves_entire_unobserved_allowance_and_stops(self):
        approved = self.prepare()
        calls = []
        def invoke(binary, profile, config, fixture, live=False, credential_fd=None, network_environment=None):
            if not live:
                return self.plan_invoke(binary, profile, config, fixture)
            calls.append(fixture)
            raise runner.Rejected("interrupted_or_probe_timeout")
        with mock.patch.object(runner, "invoke", side_effect=invoke), mock.patch.object(runner, "read_key", return_value=bytearray(b"synthetic")):
            result = runner.live(self.plan_dir, approved)
        self.assertFalse(result["passed"])
        self.assertEqual(calls, ["text"])
        self.assertEqual(result["unobserved_reservation_allowance_micro_usd"], runner.DEFAULT_BUDGET)
        self.assertIsNone(result["actual_requests"])
        self.assertIsNone(result["estimated_micro_usd"])
        self.assertTrue(result["requests_dispatched_unknown"])

    def test_failed_receipt_preserves_reported_overrun_cost_and_unknown_request_count(self):
        approved = self.prepare()
        def invoke(binary, profile, config, fixture, live=False, credential_fd=None, network_environment=None):
            if not live:
                return self.plan_invoke(binary, profile, config, fixture)
            event = receipt(fixture_plan(fixture))
            event["usage"] = usage(input_tokens=100_000, output_tokens=20, total_tokens=100_020)
            event["estimated_micro_usd"] = 10_010
            runner.write_new(profile / "usage-ledger.json", runner.canonical(dict(
                spent_micro_usd=10_010, monthly_spent_micro_usd=10_010, unknown_billing=0, reserved={})))
            return [event], "provider_acceptance_accounting", 1
        with mock.patch.object(runner, "invoke", side_effect=invoke), mock.patch.object(runner, "read_key", return_value=bytearray(b"synthetic")):
            result = runner.live(self.plan_dir, approved)
        report = json.loads((self.plan_dir / "run-report.json").read_text())
        self.assertFalse(report["passed"])
        self.assertIsNone(result["actual_requests"])
        self.assertEqual(report["last_ledger"]["spent_micro_usd"], 10_010)
        self.assertEqual(report["cases"][0]["receipt_observations"][0]["recomputed_reported_micro_usd"], 10_010)

    def test_copied_plan_directory_cannot_replay_original_approval(self):
        approved = self.prepare()
        copied = self.root / "copied"
        copied.mkdir(mode=0o700)
        runner.write_new(copied / "manifest.json", (self.plan_dir / "manifest.json").read_bytes())
        with self.assertRaisesRegex(runner.Rejected, "plan_directory_changed"):
            runner.load_manifest(copied, approved)

    def test_transport_policy_change_requires_new_plan_without_exposing_proxy_credentials(self):
        approved = self.prepare()
        with mock.patch.dict(os.environ, {"HTTPS_PROXY": "http://synthetic-user:synthetic-secret@proxy.invalid"}):
            with self.assertRaisesRegex(runner.Rejected, "network_policy_changed"):
                runner.load_manifest(self.plan_dir, approved)
        self.assertNotIn(b"synthetic-secret", (self.plan_dir / "manifest.json").read_bytes())

    def test_custom_ca_fifo_is_rejected_without_blocking(self):
        fifo = self.root / "not-a-certificate"
        os.mkfifo(fifo, 0o600)
        code = (
            "import importlib.util,sys\n"
            "spec=importlib.util.spec_from_file_location('runner',sys.argv[1])\n"
            "runner=importlib.util.module_from_spec(spec);spec.loader.exec_module(runner)\n"
            "try: runner.network_policy_digest()\n"
            "except runner.Rejected as error: print(str(error))\n"
        )
        result = subprocess.run([sys.executable, "-c", code, str(SCRIPT)],
                                env=dict(os.environ, SSL_CERT_FILE=str(fifo)),
                                capture_output=True, text=True, timeout=2, check=True)
        self.assertEqual(result.stdout.strip(), "tls_policy_not_regular")

    def test_transport_policy_is_rechecked_after_hidden_key_entry(self):
        approved = self.prepare()
        calls = []
        def invoke(binary, profile, config, fixture, live=False, credential_fd=None, network_environment=None):
            calls.append(live)
            return self.plan_invoke(binary, profile, config, fixture, live, credential_fd)
        def key(_):
            os.environ["HTTPS_PROXY"] = "http://changed-after-key-prompt.invalid"
            return bytearray(b"synthetic-credential-only")
        with mock.patch.dict(os.environ, {}), mock.patch.object(runner, "invoke", side_effect=invoke), mock.patch.object(runner, "read_key", side_effect=key):
            result = runner.live(self.plan_dir, approved)
        self.assertFalse(result["passed"])
        self.assertEqual(calls, [False, False, False])
        self.assertEqual(result["actual_requests"], 0)
        self.assertFalse(result["requests_dispatched_unknown"])
        report = json.loads((self.plan_dir / "run-report.json").read_text())
        self.assertEqual(report["stopped"], "network_policy_changed")

    def test_default_exact_policy_rejects_proxy_port_change(self):
        with mock.patch.dict(os.environ, {"HTTPS_PROXY": "http://127.0.0.1:12345"}, clear=True):
            approved = self.prepare()
            os.environ["HTTPS_PROXY"] = "http://127.0.0.1:23456"
            with self.assertRaisesRegex(runner.Rejected, "network_policy_changed"):
                runner.load_manifest(self.plan_dir, approved)

    def test_managed_loopback_allows_only_ports_across_prepare_and_verify(self):
        policy = {"HTTPS_PROXY": "http://127.0.0.1:12345", "ALL_PROXY": "socks5h://[::1]:23456",
                  "NO_PROXY": "localhost"}
        with mock.patch.dict(os.environ, policy, clear=True):
            before = runner.network_policy_snapshot("managed-loopback")
            approved = self.prepare(proxy_policy="managed-loopback")
            os.environ.update(HTTPS_PROXY="http://127.0.0.1:34567", ALL_PROXY="socks5h://[::1]:45678")
            after = runner.network_policy_snapshot("managed-loopback")
            actual_environment = dict(os.environ)
            self.assertEqual(before["approved_sha256"], after["approved_sha256"])
            self.assertNotEqual(before["exact_sha256"], after["exact_sha256"])
            with mock.patch.object(runner, "invoke", side_effect=self.plan_invoke):
                result = runner.verify(self.plan_dir)
            self.assertEqual(result["status"], "verified_offline")
            self.assertEqual(result["manifest_sha256"], approved)
            self.assertEqual(dict(os.environ), actual_environment)

    def test_managed_loopback_rejects_host_scheme_auth_presence_no_proxy_and_ca_changes(self):
        certificate = self.root / "synthetic-ca"
        certificate.write_bytes(b"synthetic CA contents, never used for network")
        policy = {"HTTPS_PROXY": "http://127.0.0.1:12345", "NO_PROXY": "localhost",
                  "SSL_CERT_FILE": str(certificate)}
        with mock.patch.dict(os.environ, policy, clear=True):
            approved = self.prepare(proxy_policy="managed-loopback")
            changes = ({"HTTPS_PROXY": "http://127.0.0.2:12345"},
                       {"HTTPS_PROXY": "https://127.0.0.1:12345"},
                       {"HTTPS_PROXY": "http://user:synthetic-secret@127.0.0.1:12345"},
                       {"HTTP_PROXY": "http://127.0.0.1:12345"},
                       {"NO_PROXY": "api.openai.com"},
                       {"CURL_CA_BUNDLE": str(certificate)})
            for change in changes:
                with self.subTest(change=list(change)), mock.patch.dict(os.environ, change):
                    with self.assertRaises(runner.Rejected):
                        runner.load_manifest(self.plan_dir, approved)
            with mock.patch.dict(os.environ, policy, clear=True):
                del os.environ["HTTPS_PROXY"]
                with self.assertRaisesRegex(runner.Rejected, "network_policy_changed"):
                    runner.load_manifest(self.plan_dir, approved)
            certificate.write_bytes(b"changed CA contents")
            with self.assertRaisesRegex(runner.Rejected, "network_policy_changed"):
                runner.load_manifest(self.plan_dir, approved)
        manifest_bytes = (self.plan_dir / "manifest.json").read_bytes()
        self.assertNotIn(b"synthetic-secret", manifest_bytes)
        self.assertNotIn(str(certificate).encode(), manifest_bytes)

    def test_managed_loopback_rejects_nonliteral_or_nonminimal_urls(self):
        invalid = ("http://localhost:12345", "http://192.0.2.1:12345", "http://127.0.0.1",
                   "http://127.0.0.1:0", "http://127.0.0.1:65536", "http://127.0.0.1:12345/",
                   "http://127.0.0.1:12345?", "http://127.0.0.1:12345#", "http://127.0.0.1:12345\n",
                   "http://[::1%lo]:12345", "http://127.0.0.1:abc", "http://user@127.0.0.1:12345")
        for value in invalid:
            with self.subTest(value=value), mock.patch.dict(os.environ, {"HTTPS_PROXY": value}, clear=True):
                with self.assertRaisesRegex(runner.Rejected, "managed_proxy_url_unsupported"):
                    runner.network_policy_snapshot("managed-loopback")

    def test_managed_loopback_exact_runtime_port_change_during_key_entry_is_rejected(self):
        with mock.patch.dict(os.environ, {"HTTPS_PROXY": "http://127.0.0.1:12345"}, clear=True):
            approved = self.prepare(proxy_policy="managed-loopback")
            # A different execution may use a newly assigned port before live.
            os.environ["HTTPS_PROXY"] = "http://127.0.0.1:23456"
            expected = runner.network_policy_snapshot("managed-loopback")
            calls = []
            def invoke(binary, profile, config, fixture, live=False, credential_fd=None, network_environment=None):
                calls.append(live)
                return self.plan_invoke(binary, profile, config, fixture, live, credential_fd)
            def key(_):
                os.environ["HTTPS_PROXY"] = "http://127.0.0.1:34567"
                return bytearray(b"synthetic-credential-only")
            with mock.patch.object(runner, "invoke", side_effect=invoke), mock.patch.object(runner, "read_key", side_effect=key):
                result = runner.live(self.plan_dir, approved)
        self.assertFalse(result["passed"])
        self.assertEqual(calls, [False, False, False])
        self.assertEqual(result["actual_requests"], 0)
        report = json.loads((self.plan_dir / "run-report.json").read_text())
        self.assertEqual(report["runtime_network_exact_sha256"], expected["exact_sha256"])
        self.assertEqual(report["approved_network_policy_sha256"], expected["approved_sha256"])
        self.assertEqual(report["proxy_policy"], "managed-loopback")
        self.assertEqual(report["stopped"], "network_policy_changed")
        self.assertNotIn("http://", json.dumps(report))

    def test_transport_environment_uses_captured_snapshot(self):
        with mock.patch.dict(os.environ, {"HTTPS_PROXY": "http://127.0.0.1:12345"}, clear=True):
            snapshot = runner.network_policy_snapshot("managed-loopback")
            os.environ["HTTPS_PROXY"] = "http://127.0.0.1:23456"
            child = runner.clean_environment(self.root, snapshot["environment"])
            self.assertEqual(child["HTTPS_PROXY"], "http://127.0.0.1:12345")
            self.assertEqual(os.environ["HTTPS_PROXY"], "http://127.0.0.1:23456")

    def test_env_is_allowlisted_and_profile_home_is_isolated(self):
        with mock.patch.dict(os.environ, {"OPENAI_API_KEY": "synthetic", "EVA_COMPANION_FIXTURE_TRANSPORT": "1",
                                        "LD_PRELOAD": "/unwanted", "SSH_AUTH_SOCK": "/session",
                                        "DBUS_SESSION_BUS_ADDRESS": "private", "HTTPS_PROXY": "http://proxy"}):
            env = runner.clean_environment(self.root)
        self.assertEqual(env["HTTPS_PROXY"], "http://proxy")
        self.assertEqual(env["HOME"], str(self.root))
        self.assertTrue(all(key not in env for key in ("OPENAI_API_KEY", "EVA_COMPANION_FIXTURE_TRANSPORT", "LD_PRELOAD", "SSH_AUTH_SOCK", "DBUS_SESSION_BUS_ADDRESS")))

    def test_memfd_is_private_sealed_repeatable_and_erases_input_buffer(self):
        secret = bytearray(b"synthetic-key-only")
        with runner.credential_memfd(secret) as fd:
            self.assertEqual(secret, bytearray(len(secret)))
            self.assertEqual(stat.S_IMODE(os.fstat(fd).st_mode), 0o600)
            self.assertTrue(fcntl.fcntl(fd, fcntl.F_GETFD) & fcntl.FD_CLOEXEC)
            self.assertEqual(os.pread(fd, 4096, 0), b"synthetic-key-only")
            self.assertEqual(os.pread(fd, 4096, 0), b"synthetic-key-only")
            with self.assertRaises(OSError):
                os.pwrite(fd, b"x", 0)
        with self.assertRaises(OSError):
            os.fstat(fd)

    def test_pipe_key_is_bounded_and_validated(self):
        incoming, outgoing = os.pipe()
        try:
            os.write(outgoing, b"synthetic-key\n")
            os.close(outgoing)
            outgoing = None
            self.assertEqual(runner.read_key(incoming), bytearray(b"synthetic-key"))
        finally:
            os.close(incoming)
            if outgoing is not None:
                os.close(outgoing)

    def test_plan_symlink_and_public_permissions_rejected(self):
        self.prepare()
        alias = self.root / "link"
        alias.symlink_to(self.plan_dir)
        with self.assertRaisesRegex(runner.Rejected, "directory_not_private"):
            runner.load_manifest(alias)
        self.plan_dir.chmod(0o755)
        with self.assertRaisesRegex(runner.Rejected, "directory_not_private"):
            runner.load_manifest(self.plan_dir)

    def test_duplicate_json_members_fail_closed(self):
        with self.assertRaisesRegex(runner.Rejected, "duplicate_json"):
            runner.strict_json(b'{"model":"a","model":"b"}')

    def test_reasoning_is_included_once_in_output_cost(self):
        normalized, amount = runner.checked_usage(usage(), runner.PRICE, 1000, 384)
        self.assertEqual(amount, 20)
        self.assertEqual(normalized["reasoning_tokens"], 10)

    def test_cache_categories_are_disjoint_and_rounded_separately(self):
        _, amount = runner.checked_usage(usage(cache_read_tokens=40, cache_write_30m_tokens=20,
                                              cache_write_12h_tokens=10), runner.PRICE, 1000, 384)
        # 30*.10 + 40*.01 + 20*.125 + 10*.25, separately rounded, plus 20*.50.
        self.assertEqual(amount, 3 + 1 + 3 + 3 + 10)

    def test_malformed_usage_and_nonstandard_tier_are_rejected(self):
        changes = ({"input_tokens": True}, {"total_tokens": 119}, {"reasoning_tokens": 21},
                   {"cache_read_tokens": 101}, {"service_tier": "flex"}, {"service_tier": None},
                   {"output_tokens": 385, "total_tokens": 485})
        for change in changes:
            with self.subTest(change=change), self.assertRaises(runner.Rejected):
                runner.checked_usage(usage(**change), runner.PRICE, 1000, 384)

    def test_unknown_usage_keeps_full_reservation(self):
        plan = fixture_plan()
        row = receipt(plan, mode="unknown_billing")
        checked = runner.checked_receipts([row], plan)
        self.assertEqual(checked[0]["estimated_micro_usd"], checked[0]["reserved_micro_usd"])
        row["estimated_micro_usd"] = 0
        with self.assertRaisesRegex(runner.Rejected, "unknown_billing_released"):
            runner.checked_receipts([row], plan)

    def test_request_count_hash_and_cost_mismatch_are_rejected(self):
        plan = fixture_plan()
        row = receipt(plan)
        for field, value in (("request_sha256", "0" * 64), ("estimated_micro_usd", 19),
                             ("response_model", "unexpected-model"), ("response_id", "id\nsecret"),
                             ("input_upper_tokens", 0)):
            mutated = dict(row, **{field: value})
            with self.subTest(field=field), self.assertRaises(runner.Rejected):
                runner.checked_receipts([mutated], plan)
        with self.assertRaisesRegex(runner.Rejected, "too_many_requests"):
            runner.checked_receipts([row, row], plan)

    def test_ledger_totals_unknown_and_open_reservations_must_match(self):
        plan = fixture_plan()
        rows = runner.checked_receipts([receipt(plan)], plan)
        ledger = dict(spent_micro_usd=20, monthly_spent_micro_usd=20, unknown_billing=0,
                      active_reserve_micro_usd=0, open_reservations=0)
        runner.reconcile(ledger, rows, runner.DEFAULT_BUDGET)
        for field in ledger:
            changed = dict(ledger, **{field: ledger[field] + 1})
            with self.subTest(field=field), self.assertRaises(runner.Rejected):
                runner.reconcile(changed, rows, runner.DEFAULT_BUDGET)
        with self.assertRaises(runner.Rejected):
            runner.reconcile(ledger, rows, 20)

    def test_diagnostics_do_not_escape_cli_error_boundary(self):
        output = io.StringIO()
        with mock.patch.object(runner, "verify", side_effect=OSError("synthetic-secret-in-error")), contextlib.redirect_stdout(output):
            status = runner.main(["verify", "--plan", str(self.plan_dir)])
        self.assertEqual(status, 1)
        self.assertNotIn("synthetic-secret", output.getvalue())


if __name__ == "__main__":
    unittest.main()
