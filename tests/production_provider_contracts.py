#!/usr/bin/env python3
"""Normal provider entry, synthetic file credentials and crash accounting."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time
import unittest

from cognition_contracts import CONTINUOUS, CognitionContracts, decision, envelope
import ipc_contracts as ipc
from production_curl_fixture import SYNTHETIC_CREDENTIAL, require_isolation


OBSERVATIONS = []
FEATURES = CONTINUOUS + ["dialogue_progress_v1", "provider_controls_v1"]


class ProductionProvider(CognitionContracts):
    def start(self):
        require_isolation()
        self.env["EVA_COMPANION_DESKTOP_EXE"] = os.path.realpath(sys.executable)
        self.env["EVA_COMPANION_OPENAI_API_KEY"] = "synthetic-unselected-environment-value"
        self.process = subprocess.Popen([str(ipc.BINARY), str(self.profile)], env=self.env,
                                        stdout=self.log, stderr=self.log, start_new_session=True)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                self.fail("normal fixture daemon exited before admission")
            if self.path.exists():
                with socket.socket(socket.AF_UNIX) as probe:
                    try:
                        probe.connect(str(self.path))
                        return
                    except OSError:
                        pass
            time.sleep(.01)
        self.fail("normal fixture daemon startup deadline")

    def stop(self):
        if self.process is not None and self.process.poll() is None:
            self.assertEqual(os.getpgid(self.process.pid), self.process.pid)
            os.killpg(self.process.pid, signal.SIGTERM)
            try:
                self.process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(self.process.pid, signal.SIGKILL)
                self.process.wait(timeout=3)

    def configure(self, reference, hold=False):
        response = envelope(decision(mode="reply", utterance="Synthetic subprocess response.",
                                    gesture=None, attention_ref=None, evidence_refs=[],
                                    proposal=None, explanation="Controlled local fixture."), (100, 10))
        self.provider([{"status": 200, "body": response, "hold": hold}],
                      model="gpt-6-luna", reasoning_effort="none", max_output_tokens=128,
                      timeout_ms=30000, credential=reference, daily_budget_usd=.01,
                      monthly_budget_usd=.01, stream=False)

    def file_reference(self):
        key = self.root / "synthetic.key"
        key.write_text(SYNTHETIC_CREDENTIAL)
        key.chmod(0o600)
        return key, {"source": "file", "path": str(key)}

    def usage(self):
        path = self.profile / "usage-ledger.json"
        return json.loads(path.read_text()) if path.exists() else {}

    def transport_observations(self):
        path = self.profile / "provider-curl-fixture-observations.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def wait_dispatched(self):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            observations = self.transport_observations()
            if observations:
                return observations
            time.sleep(.01)
        self.fail("normal CurlTransport never reached its isolated subprocess fixture")

    def test_owned_private_file_resolves_into_stdin_and_settles_exact_usage(self):
        _, reference = self.file_reference()
        self.configure(reference)
        host = self.host("normal-provider-file", FEATURES)
        context = host.context(project="synthetic-project")
        host.send(dict(type="provider_check", role="work", live=False))
        checked = host.until("provider_check_result", lambda r: r["view"]["phase"] == "finished")["view"]
        self.assertEqual(checked["status"], "credential_available")
        self.assertEqual(self.transport_observations(), [])
        self.assertEqual(self.ask(host, context, "normal-file")["status"], "generated")
        [observed] = self.wait_dispatched()
        self.assertTrue(all(value for key, value in observed.items()
                            if key not in ("request_index", "pid")))
        ledger = self.usage()
        self.assertEqual(ledger["reserved"], {})
        self.assertEqual(ledger["unknown_billing"], 0)
        self.assertGreater(ledger["spent_micro_usd"], 0)
        OBSERVATIONS.append({"test": self._testMethodName, "passed": True,
                             "local_check_dispatches": 0, "synthetic_dispatches": 1,
                             "file_reference_overrides_synthetic_environment": True,
                             "transport": observed, "settled_micro_usd": ledger["spent_micro_usd"]})

    def test_missing_and_unsafe_file_references_stop_before_curl(self):
        key, reference = self.file_reference()
        link = self.root / "synthetic-link"
        link.symlink_to(key)
        cases = [("missing", str(self.root / "missing.key"), "provider_CredentialMissing"),
                 ("permissions", str(key), "provider_CredentialUnsafe"),
                 ("symlink", str(link), "provider_CredentialUnsafe")]
        for name, path, expected in cases:
            with self.subTest(name=name):
                key.chmod(0o644 if name == "permissions" else 0o600)
                self.configure({**reference, "path": path})
                host = self.host("normal-provider-" + name, FEATURES)
                context = host.context(project="synthetic-project")
                self.assertEqual(self.ask(host, context, "unsafe-" + name)["status"], expected)
                self.assertEqual(self.transport_observations(), [])
                self.assertEqual(self.usage()["reserved"], {})
                self.assertEqual(self.usage()["spent_micro_usd"], 0)
                self.assertEqual(self.usage()["unknown_billing"], 0)
                host.close()
                self.peers.remove(host)
        OBSERVATIONS.append({"test": self._testMethodName, "passed": True,
                             "reference_cases": [case[0] for case in cases], "synthetic_dispatches": 0})

    def test_crash_retains_unknown_reserve_once_and_rejects_old_boot_replay(self):
        _, reference = self.file_reference()
        self.configure(reference, hold=True)
        host = self.host("normal-provider-crash", FEATURES)
        context = host.context(project="synthetic-project")
        host.send(dict(type="dialogue_start", turn_id="crash-turn", context=context,
                       text="Controlled synthetic request.", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "generating")
        [observed] = self.wait_dispatched()
        self.assertTrue(observed["reservation_persisted_before_dispatch"])
        before = self.usage()
        reserved = sum(row["micro_usd"] for row in before["reserved"].values())
        self.assertGreater(reserved, 0)
        host.send(dict(type="dialogue_start", turn_id="crash-turn", context=context,
                       text="Controlled synthetic request.", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "duplicate_turn_or_session_limit")
        old_boot = host.boot
        self.assertEqual(os.getpgid(self.process.pid), self.process.pid)
        os.killpg(self.process.pid, signal.SIGKILL)
        self.process.wait(timeout=3)
        for peer in self.peers:
            peer.close()
        self.peers.clear()
        self.start()
        current = self.host("normal-provider-crash", FEATURES)
        after = self.usage()
        self.assertEqual(after["reserved"], {})
        self.assertEqual(after["unknown_billing"], 1)
        self.assertEqual(after["spent_micro_usd"], reserved)
        self.assertEqual(len(self.transport_observations()), 1)
        journal = json.loads((self.profile / "dialogue-index.json").read_text())
        [turn] = [row for row in journal["turns"] if row["turn_id"] == "crash-turn"]
        self.assertTrue(turn["recovered_after_restart"])
        self.assertEqual(turn["entry"]["end"], "restarted_unknown")
        self.assertNotEqual(current.boot, old_boot)
        current.boot = old_boot
        current.send(dict(type="dialogue_start", turn_id="crash-turn", context=context,
                          text="Controlled synthetic request.", approved_selection=None))
        self.assertEqual(current.until("rejected")["reason"], "not_bound_or_stale_boot")
        stable = (self.profile / "usage-ledger.json").read_bytes()
        self.stop()
        self.start()
        time.sleep(.2)
        self.assertEqual((self.profile / "usage-ledger.json").read_bytes(), stable)
        self.assertEqual(len(self.transport_observations()), 1)
        OBSERVATIONS.append({"test": self._testMethodName, "passed": True,
                             "synthetic_dispatches": 1, "unknown_reservations": 1,
                             "retained_micro_usd": reserved, "restart_reposts": 0,
                             "old_boot_replay_rejected": True, "second_restart_idempotent": True})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    require_isolation()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("use the isolated test session " + ipc.SESSION)
    ipc.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(ProductionProvider(name) for name in ProductionProvider.__dict__
                               if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps({
        "schema": "eva-normal-provider-subprocess-contract/v1", "passed": result.wasSuccessful(),
        "tests": result.testsRun, "binary_sha256": hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest(),
        "acceptance_layer": "normal daemon with synthetic curl subprocess and isolated network",
        "real_api_requests": 0, "real_credentials_read": False, "observations": OBSERVATIONS,
        "failures": [{"test": str(test), "traceback": trace}
                     for test, trace in result.failures + result.errors],
    }, indent=2) + "\n")
    return int(not result.wasSuccessful())


if __name__ == "__main__":
    raise SystemExit(main())
