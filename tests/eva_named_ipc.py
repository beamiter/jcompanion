#!/usr/bin/env python3
"""Run named Eva release cases using real daemon IPC and simulated providers."""

import argparse
import hashlib
import inspect
import json
import os
from pathlib import Path
import tempfile
import time
import unittest

from cognition_contracts import CognitionContracts, envelope
from delegation_contracts import DelegationContracts, offer
from eva_plan_evaluation import snapshot
from goal_memory_contracts import GoalMemoryContracts
from history_contracts import HistoryContracts
import ipc_contracts as ipc
from proactivity_contracts import ProactivityContracts
from provider_controls import Controls, FEATURES
from tool_contracts import ToolContracts


class NamedBoundaries(CognitionContracts):
    def test_duplicate_task_fact_keeps_the_durable_history_unchanged(self):
        peer = self.peer("duplicate-fact")
        peer.acquire()
        peer.context("build", "alpha")
        peer.task("build", 7, "failed")
        peer.pose("guard_failure")
        path = self.profile / "dialogue-index.json"
        initial = self.history(lambda data: len(data["results"]) == 1)
        self.assertEqual(initial["results"][0]["revision"], 7)
        original_bytes = path.read_bytes()

        # Each duplicate has a new envelope event ID and sequence. Protocol
        # replay rejection alone cannot satisfy this assertion.
        peer.task("build", 7, "failed")
        peer.task("build", 7, "failed")
        peer.task("build", 6, "succeeded")
        self.assertEqual(peer.until("operation_error")["reason"], "stale_task")
        self.assertEqual(peer.reply_pose(), "guard_failure")
        self.assertEqual(path.read_bytes(), original_bytes)

        peer.task("build", 8, "succeeded")
        updated = self.history(lambda data: any(row["revision"] == 8 for row in data["results"]))
        self.assertEqual(len(updated["results"]), 1)
        self.assertEqual(updated["results"][0]["status"], "succeeded")

    def test_file_credential_check_has_no_ambient_fallback_or_dispatch(self):
        marker = "synthetic-file-credential-for-ipc"
        credential = self.root / "credential"
        self.env["EVA_COMPANION_OPENAI_API_KEY"] = "synthetic-ambient-credential-for-ipc"
        self.provider([], credential={"source": "file", "path": str(credential)})
        peer = self.host("private-file-check", FEATURES)
        peer.context(project="alpha")

        def check(expected):
            peer.send(dict(type="provider_check", role="work", live=False))
            result = peer.until("provider_check_result", lambda row: row["view"]["phase"] == "finished")
            self.assertEqual(result["view"]["status"], expected)
            self.assertIsNone(result["view"]["estimated_micro_usd"])
            self.assertFalse(result["view"]["usage_reported"])
            self.assertNotIn(marker, json.dumps(result))
            self.assertEqual(self.requests(), [])

        check("provider_CredentialMissing")
        credential.write_text(marker)
        credential.chmod(0o644)
        check("provider_CredentialUnsafe")
        credential.chmod(0o600)
        check("credential_available")
        destination = credential.with_name("symlink-target")
        credential.rename(destination)
        credential.symlink_to(destination)
        check("provider_CredentialUnsafe")


class NamedDelegation(DelegationContracts):
    def test_foreign_project_and_old_origin_cannot_dispatch_a_reviewed_handoff(self):
        self.provider([{"status": 200, "body": offer()}])
        origin = self.host("origin")
        origin.acquire()
        context = origin.context("build", "alpha")
        origin.task("build", 3, "failed")
        self.assertEqual(self.ask(origin, context, "offer")["status"], "generated")
        proposal = origin.until("cognition_proposal")["proposal"]
        self.assertEqual(proposal["change"]["kind"], "agent_task")

        def refused(peer, current):
            peer.send(dict(type="cognition_proposal_approve", proposal_id=proposal["proposal_id"],
                           context=current, digest=proposal["digest"]))
            self.assertEqual(self.result(peer, proposal["proposal_id"]), "proposal_stale")
            self.assertEqual(self.ops(), [])
            self.none_within(peer, "agent_handoff", 0.2)

        foreign = self.host("foreign")
        other = foreign.context("deploy", "beta")
        refused(foreign, other)
        refused(foreign, context)
        revised = origin.context("deploy-origin", "beta", revision=2)
        refused(origin, context)
        refused(origin, revised)
        self.assertEqual(len(self.requests()), 1)


class LateSuccess(ProactivityContracts):
    def test_cancelled_parsed_success_arrives_after_newer_project_turn(self):
        forbidden = "OLD_ALPHA_FIXTURE_MUST_NOT_APPEAR"
        self.provider([
            {"status": 200, "body": envelope(self.notice_decision(utterance=forbidden))},
            self.dialogue_fixture("new beta reply"),
            self.dialogue_fixture("confirmed beta follow-up"),
        ], proactivity="companion")
        gate = self.profile / "provider-fixture-completion"
        gate.mkdir(mode=0o700)
        (gate / "hold").touch()

        def wait_for(function, failure):
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                value = function()
                if value:
                    return value
                time.sleep(0.01)
            self.fail(failure)

        def marker(name):
            path = gate / name
            return wait_for(lambda: path.read_text() if path.exists() else "",
                            f"The private completion gate did not record {name}")

        def ledger():
            return json.loads((self.profile / "usage-ledger.json").read_text())

        host = self.controls("late-private-fixture")
        host.acquire()
        alpha = host.context("build", "alpha")
        host.task("build", 3, "failed")
        old = marker("parsed")
        self.assertIn(old, ledger()["reserved"])
        try:
            self.change(host, alpha, "pause_task", lambda view: view["task_remaining_ms"] is not None)
            self.assertEqual(marker("cancelled"), old)
            beta = host.context("lint", "beta", revision=2)
            newer = self.ask(host, beta, "newer")
            self.assertEqual((newer["status"], newer["reply"].split("\n\n")[0]),
                             ("generated", "new beta reply"))
            self.assertNotIn(forbidden, newer["reply"])
            new_context = host.until("conversation_context", lambda row: row["turn_id"] == "newer")
            self.assertEqual(new_context["used_turn_ids"], [])
            self.assertIn(old, ledger()["reserved"])
            self.assertFalse((gate / "delivered").exists())
        finally:
            (gate / "release").touch()

        self.assertEqual(marker("delivered"), old)
        wait_for(lambda: old not in ledger()["reserved"], "The delayed parsed success was never settled")
        # This was a parsed success carrying valid usage, even though its
        # cancelled content must never reach any host or a subsequent turn.
        self.assertEqual(ledger()["unknown_billing"], 0)
        self.none_within(host, "cognition_notice", 0.2)
        self.none_within(host, "cognition_proposal", 0.2)
        confirmed = self.ask(host, beta, "after-delivery")
        self.assertEqual((confirmed["status"], confirmed["reply"].split("\n\n")[0]),
                         ("generated", "confirmed beta follow-up"))
        self.assertNotIn(forbidden, confirmed["reply"])
        context = host.until("conversation_context", lambda row: row["turn_id"] == "after-delivery")
        self.assertEqual(context["used_turn_ids"], ["newer"])
        history = host.history(beta, "context")
        self.assertNotIn(forbidden, json.dumps(history))
        self.assertNotIn(forbidden, json.dumps(self.requests()[2]))


CASES = {
    "ipc.one_use_selection_closure": (
        (ipc.DaemonContracts, "test_selection_requires_exact_one_use_consent_and_current_context"),
        (ToolContracts, "test_one_shot_selection_and_its_reasoning_never_leave_the_tool_turn"),
    ),
    "ipc.revoke_inflight": (
        (CognitionContracts, "test_selection_dependency_revoke_cancels_late_reply_and_history_replay"),
        (ToolContracts, "test_memory_saved_for_a_task_requires_a_separate_conversation_grant"),
    ),
    "ipc.deduplicate_task_facts": (
        (ipc.DaemonContracts, "test_task_facts_follow_current_context_and_keep_per_task_revision"),
        (NamedBoundaries, "test_duplicate_task_fact_keeps_the_durable_history_unchanged"),
    ),
    "ipc.reject_forged_evidence": (
        (CognitionContracts, "test_forged_success_is_rejected_whole_and_body_keeps_local_fact"),
        (ToolContracts, "test_memory_found_by_a_tool_can_be_cited_but_not_invented"),
        (DelegationContracts, "test_reports_are_bound_to_the_receiving_host_and_its_task"),
    ),
    "ipc.error_and_budget": (
        (CognitionContracts, "test_cancel_and_provider_faults_apply_nothing"),
        (CognitionContracts, "test_exhausted_budget_sends_nothing"),
        (ToolContracts, "test_task_status_round_trip_is_recorded_and_shown"),
    ),
    "ipc.reconnect_and_conversation_transfer": (
        (CognitionContracts, "test_explicit_cross_host_move_transfers_only_the_clean_conversation"),
        (CognitionContracts, "test_unscoped_code_reconnects_only_the_same_authenticated_host_and_pane"),
        (CognitionContracts, "test_task_scope_move_needs_registry_grant_and_does_not_replace_history"),
    ),
    "ipc.memory_review_and_correction": (
        (GoalMemoryContracts, "test_eva_proposals_become_goals_and_memory_only_after_approval"),
        (GoalMemoryContracts, "test_a_correction_replaces_the_memory_it_cites"),
        (ipc.DaemonContracts, "test_memory_reviews_scope_isolation_archive_and_durable_delete"),
    ),
    "ipc.credentials_and_scope_boundary": (
        (NamedBoundaries, "test_file_credential_check_has_no_ambient_fallback_or_dispatch"),
        (Controls, "test_native_probe_is_fixed_and_reports_accounting"),
        (HistoryContracts, "test_scopes_isolate_projects_tasks_and_panes_across_real_hosts"),
    ),
    "ipc.no_cross_project_execution": (
        (NamedDelegation, "test_foreign_project_and_old_origin_cannot_dispatch_a_reviewed_handoff"),
        (ToolContracts, "test_out_of_scope_unknown_and_malformed_calls_run_nothing"),
    ),
}

UNVERIFIED = {
    "ipc.late_cancelled_attempt": (
        "The exact FixtureTransport exits its delay when cancellation is set. The existing IPC "
        "assertions exercise in-flight revocation and late-content exclusion, but no provider "
        "success reaches the daemon's completion path after cancellation."
    ),
}

LATE_FIXTURE = {"ipc.late_cancelled_attempt": (
    (LateSuccess, "test_cancelled_parsed_success_arrives_after_newer_project_turn"),
)}


def run_suite(binary, report, cases):
    tests = {}
    for case, specs in cases.items():
        method_ids = []
        for suite, method in specs:
            test = suite(method)
            test_id = test.id()
            tests.setdefault(test_id, test)
            method_ids.append(test_id)
        report["test_map"][case] = method_ids
    source_paths = {Path(__file__).resolve()}
    for suite, method in (spec for specs in cases.values() for spec in specs):
        source_paths.add(Path(inspect.getsourcefile(getattr(suite, method))).resolve())
    report["test_source_sha256"] = {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                                    for path in sorted(source_paths)}
    ipc.BINARY = binary
    result = unittest.TextTestRunner(verbosity=2, resultclass=ipc.RecordedResult).run(
        unittest.TestSuite(tests.values()))
    rows = {row["test"]: row for row in result.records}
    for test, reason in result.skipped:
        rows[test.id()].update(status="skipped", reason=reason)
    for test, failure in result.failures + result.errors:
        rows[test.id()].update(status="failed", failure=failure.rstrip())
    report["tests"] = rows
    for case, method_ids in report["test_map"].items():
        statuses = {rows.get(test_id, {}).get("status") for test_id in method_ids}
        if statuses == {"passed"}:
            report["cases"][case] = "passed"
        elif "failed" in statuses:
            report["cases"][case] = "failed"
        else:
            report["unverified"][case] = "A required integration assertion did not execute."
    return all(report["cases"].get(case) == "passed" for case in cases)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--late-success-fixture", action="store_true",
                        help="require the debug-only post-parse completion gate")
    args = parser.parse_args()
    env = Path("/proc/self/environ").read_bytes().split(b"\0")
    if f"XDG_SESSION_ID={ipc.SESSION}".encode() not in env:
        parser.error(f"launch with XDG_SESSION_ID={ipc.SESSION}")
    report = {"schema": "eva-candidate-probe/v1", "scope": "local_ipc", "cases": {},
              "test_map": {}, "unverified": dict(UNVERIFIED), "transport": "simulated where enabled"}
    cases = CASES
    if args.late_success_fixture:
        cases = {**CASES, **LATE_FIXTURE}
        report["unverified"] = {}
    with tempfile.TemporaryDirectory(prefix="eva-named-ipc-") as work, args.report.open("x") as out:
        binary = Path(work) / "jcompaniond"
        digest = snapshot(args.binary, binary)
        if digest != args.expected_sha256:
            parser.error("the private daemon copy does not match the supplied SHA-256")
        report["binary_sha256"] = {"jcompaniond": digest}
        report["mapped_tests_passed"] = run_suite(binary, report, cases)
        report["all_cases_verified"] = report["mapped_tests_passed"] and not report["unverified"]
        out.write(json.dumps(report, indent=2) + "\n")
    return 0 if report["mapped_tests_passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
