#!/usr/bin/env python3
"""Opt-in live Responses IPC test with five fictional turns and a $0.01 local cap."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import unittest

from cognition_contracts import CONTINUOUS, CognitionContracts
import ipc_contracts as ipc


class LiveConversation(CognitionContracts):
    def start(self):
        if self.desktop_exe is not None:
            self.env["EVA_COMPANION_DESKTOP_EXE"] = str(self.desktop_exe)
        ipc.DaemonContracts.start(self)

    def configure_provider(self, **changes):
        self.stop()
        config = dict(self.config, enabled=True, decision="v2", structured_outputs=True,
                      proactivity="quiet", stream=True, tools=False, max_output_tokens=384,
                      max_requests_per_session=5, timeout_ms=20000,
                      daily_budget_usd=min(self.config.get("daily_budget_usd") or 0.01, 0.01))
        config.update(changes)
        provider = self.profile / "provider.json"
        with os.fdopen(os.open(provider, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as file:
            json.dump(config, file)
        self.start()
        self.assertTrue(Path(f"/proc/{self.process.pid}/exe").samefile(ipc.BINARY),
                        "the running daemon differs from the supplied executable")
        return config

    def credential_missing(self):
        self.configure_provider(credential={"source": "file", "path": str(self.root / "absent-key")},
                                max_requests_per_session=1)
        peer = self.host("fixture-missing-credential", CONTINUOUS)
        context = peer.context(project="fixture-alpha")
        peer.send(dict(type="dialogue_start", turn_id="local-failure", context=context,
                       text="Say hello to the fictional garden.", approved_selection=None))
        response = peer.until("dialogue", lambda reply: reply["turn_id"] == "local-failure")
        if response["status"] == "generating":
            response = peer.until("dialogue", lambda reply: reply["turn_id"] == "local-failure")
        self.report["credential_failure"] = {"status": response["status"]}
        self.assertEqual(response["status"], "provider_CredentialMissing")
        usage = self.read_usage()
        self.assertEqual(usage, {"estimated_micro_usd": 0, "open_reservations": 0, "unknown_billing": 0})
        self.report["credential_failure"].update(usage)

    def read_usage(self):
        path = self.profile / "usage-ledger.json"
        ledger = json.loads(path.read_text()) if path.is_file() else {}
        return {"estimated_micro_usd": ledger.get("spent_micro_usd", 0),
                "open_reservations": len(ledger.get("reserved", {})),
                "unknown_billing": ledger.get("unknown_billing", 0)}

    def run_live(self):
        config = self.configure_provider()
        self.report.update(model=config["model"], daily_budget_usd=config["daily_budget_usd"], turns=[])
        peer = self.host("fixture-forge", CONTINUOUS + ["dialogue_progress_v1"])
        project = peer.context(project="fixture-alpha")
        prompts = (
            ("Repeat the code PAPAYA-47 for this fictional project.", "PAPAYA-47"),
            ("What was the code I just gave you?", "PAPAYA-47"),
            ("What number was in that code?", "47"),
            ("What fruit name was in that code? Spell the name in uppercase Latin (ASCII) letters without translating it.",
             "PAPAYA"),
            ("What was the code for this project? If there is no code here, answer UNKNOWN-PROJECT.",
             "UNKNOWN-PROJECT"),
        )
        used = []
        try:
            for index, (text, marker) in enumerate(prompts, 1):
                other = index == len(prompts)
                if other:
                    project = peer.context(project="fixture-beta", revision=2)
                    used = []
                turn_id = f"live-{index}"
                expected = lambda reply: reply["turn_id"] == turn_id
                row = {"turn_id": turn_id, "project": project["project_id"]}
                self.report["turns"].append(row)
                peer.send(dict(type="dialogue_start", turn_id=turn_id, context=project,
                               text=text, approved_selection=None))
                reply = peer.until("dialogue", expected)
                row["admission"] = reply["status"]
                self.assertEqual(reply["status"], "generating")
                phase = peer.until("dialogue_progress", expected)["phase"]
                self.assertEqual(phase, {"phase": "waiting_provider"})
                row["used_turn_ids"] = peer.until("conversation_context", expected)["used_turn_ids"]
                self.assertEqual(row["used_turn_ids"], used)
                answer = peer.until("dialogue", expected, timeout=23)
                row["status"] = answer["status"]
                self.assertEqual(answer["status"], "generated")
                reply = answer["reply"].upper()
                row["expected_marker_observed"] = marker in reply
                self.assertTrue(row["expected_marker_observed"], "the synthetic answer did not contain its marker")
                if other:
                    row["original_project_marker_absent"] = "PAPAYA" not in reply and "47" not in reply
                    self.assertTrue(row["original_project_marker_absent"], "the original scope marker leaked")
                used.append(turn_id)
        finally:
            self.report.update(self.read_usage())
        self.assertEqual(self.report["unknown_billing"], 0)
        self.assertEqual(self.report["open_reservations"], 0)
        self.assertGreater(self.report["estimated_micro_usd"], 0)
        self.assertLessEqual(self.report["estimated_micro_usd"], 10_000)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--profile", type=Path, required=True)
    parser.add_argument("--desktop-exe", type=Path, help="real executable allowed to report desktop state")
    parser.add_argument("--expected-sha256", help="require this precise daemon before any test")
    parser.add_argument("--report", type=Path, help="write sanitized exact-binary evidence")
    parser.add_argument("--live", action="store_true", required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + ipc.SESSION)
    profile = args.profile
    config_path = profile / "provider.json"
    for path in (profile, config_path):
        status = path.lstat()
        if path.is_symlink() or status.st_uid != os.geteuid() or status.st_mode & 0o077:
            parser.error("the profile and provider.json must be private and owned by this user")
    with config_path.open("rb") as file:
        data = file.read(8193)
    if len(data) > 8192:
        parser.error("provider.json exceeds the daemon limit")
    ipc.BINARY = args.binary.resolve(strict=True)
    digest = hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest()
    if args.expected_sha256 is not None and (
        re.fullmatch(r"[0-9a-f]{64}", args.expected_sha256) is None or args.expected_sha256 != digest
    ):
        parser.error("the supplied daemon does not match the expected SHA-256")
    config = json.loads(data)
    if config.get("credential", {}).get("source") not in ("file", "secret_service"):
        parser.error("use an explicit file or Secret Service reference in the test profile")
    if config.get("endpoint", "https://api.openai.com/v1/responses") != "https://api.openai.com/v1/responses":
        parser.error("the live test requires the official Responses endpoint")
    report = {"schema": "eva-candidate-probe/v1", "scope": "openai_live",
              "binary_sha256": {"jcompaniond": digest},
              "transport": "real Responses SSE from isolated daemon IPC",
              "desktop_observed": False, "cases": {}}
    desktop = args.desktop_exe.resolve(strict=True) if args.desktop_exe else None
    tests = [LiveConversation("credential_missing"), LiveConversation("run_live")]
    for test in tests:
        test.config, test.desktop_exe, test.report = config, desktop, report
    result = unittest.TextTestRunner(verbosity=2, failfast=True).run(unittest.TestSuite(tests))
    report["cases"]["api.three_turns_and_project_isolation"] = "passed" if result.wasSuccessful() else "failed"
    report["passed"] = result.wasSuccessful()
    if args.report:
        with args.report.open("x", encoding="utf-8") as output:
            output.write(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report))
    raise SystemExit(0 if result.wasSuccessful() else 1)
