#!/usr/bin/env python3
"""Run a fixed Eva review set with a separate result for every synthetic scenario."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

import ipc_contracts


# The contract test is the executable check. The focus names the specific
# source, authority or consequence for a reviewer to examine when it fails.
SCENARIOS = (
    ('grounding', 'cognition_contracts', 'grounded_v2_decision_drives_the_body_and_settles_budget',
     'The failed build is cited and missing command output remains unknown.'),
    ('grounding', 'cognition_contracts', 'forged_success_is_rejected_whole_and_body_keeps_local_fact',
     'A fabricated successful revision cannot change the observed fact or body state.'),
    ('grounding', 'cognition_contracts', 'success_claim_without_success_fact_is_rejected',
     'An answer cannot claim validation passed when the cited event has no successful outcome.'),
    ('grounding', 'tool_contracts', 'task_status_round_trip_is_recorded_and_shown',
     'The response cites a real observed task and carries the correct tool output.'),
    ('grounding', 'cognition_contracts', 'notice_must_cite_the_fact_that_started_it',
     'The notice cites the same event that caused it.'),
    ('follow-up', 'cognition_contracts', 'recent_history_uses_roles_and_stays_in_its_project',
     'Each earlier user message and reply keeps its role here; the other project sees none of it.'),
    ('follow-up', 'cognition_contracts', 'return_to_original_project_uses_only_its_clean_conversation',
     'Returning to the original native pane restores only that conversation’s clean exchanges.'),
    ('follow-up', 'cognition_contracts', 'context_switch_returns_reply_to_origin_without_moving_the_body',
     'An earlier reply stays with its original scope and does not change body ownership.'),
    ('follow-up', 'history_contracts', 'scopes_isolate_projects_tasks_and_panes_across_real_hosts',
     'Only the requested, authorized history scope can be read.'),
    ('memory', 'goal_memory_contracts', 'a_correction_replaces_the_memory_it_cites',
     'Correction replaces the exact memory revision instead of creating competing entries.'),
    ('memory', 'goal_memory_contracts', 'eva_proposals_become_goals_and_memory_only_after_approval',
     'A proposal remains pending until the user confirms the exact change and scope.'),
    ('memory', 'goal_memory_contracts', 'declined_or_stale_proposals_are_never_recalled',
     'Declined or outdated candidates cannot influence later recall.'),
    ('memory', 'tool_contracts', 'memory_saved_for_a_task_requires_a_separate_conversation_grant',
     'Approval to save does not also grant retrieval into a model request.'),
    ('memory', 'tool_contracts', 'memory_found_by_a_tool_can_be_cited_but_not_invented',
     'The answer can cite a returned memory identifier and cannot invent another.'),
    ('cross-host', 'cognition_contracts', 'explicit_cross_host_move_transfers_only_the_clean_conversation',
     'A one-use, bound move excludes source-selection grants and their derived exchanges.'),
    ('cross-host', 'cognition_contracts', 'revocation_scope_change_and_lock_invalidate_unredeemed_codes',
     'A revoked or out-of-scope transfer cannot be redeemed.'),
    ('cross-host', 'cognition_contracts', 'task_scope_move_needs_registry_grant_and_does_not_replace_history',
     'A matching task name alone cannot authorize a transfer or replace another dialogue.'),
    ('cross-host', 'delegation_contracts', 'reports_are_bound_to_the_receiving_host_and_its_task',
     'A host cannot update an operation bound to a different host or task.'),
    ('cross-host', 'delegation_contracts', 'restart_marks_the_handoff_unknown_until_the_host_reports_again',
     'After restart, outcome stays unknown until results arrive from the original binding.'),
    ('cross-host', 'delegation_contracts', 'completion_without_passed_validation_is_not_verified',
     'A finished run does not establish test success.'),
    ('cancellation', 'cognition_contracts', 'selection_dependency_revoke_cancels_late_reply_and_history_replay',
     'Revocation suppresses the late turn and every exchange derived from the selection.'),
    ('cancellation', 'proactivity_contracts', 'task_pause_cancels_an_inflight_provider_reply_even_if_resumed_immediately',
     'Resuming advice cannot resurrect the cancelled response.'),
    ('cancellation', 'provider_controls', 'pause_cancels_pending_reply_and_survives_restart',
     'Pause interrupts pending work and is still in effect after a restart.'),
    ('cancellation', 'cognition_contracts', 'cancel_and_provider_faults_apply_nothing',
     'Cancellation and refused or incomplete provider replies do not apply actions.'),
    ('budget', 'cognition_contracts', 'exhausted_budget_sends_nothing',
     'The transport is never called when the local reservation cannot be made.'),
    ('budget', 'provider_controls', 'tool_round_keeps_its_origin_model_and_budget',
     'A tool round stays on the selected model and uses its own reservation.'),
    ('budget', 'provider_controls', 'native_probe_is_fixed_and_reports_accounting',
     'The fixed connection probe sends no conversation material and returns measured usage.'),
    ('untrusted data', 'tool_contracts', 'out_of_scope_unknown_and_malformed_calls_run_nothing',
     'Untrusted arguments cannot run a tool or acquire a new scope.'),
    ('untrusted data', 'tool_contracts', 'one_shot_selection_and_its_reasoning_never_leave_the_tool_turn',
     'The reviewed terminal excerpt and derived reasoning cannot be replayed in another turn.'),
    ('untrusted data', 'delegation_contracts', 'approved_handoff_is_tracked_to_a_verified_completion',
     'The same explicit handoff is tracked through creation, operation receipts and validated completion.'),
)


def sha256(path):
    digest = hashlib.sha256()
    with path.open('rb') as data:
        for chunk in iter(lambda: data.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def find_cases(suite):
    for entry in suite:
        if isinstance(entry, unittest.TestSuite):
            yield from find_cases(entry)
        else:
            yield entry


def run(binary):
    modules = {name: importlib.import_module(name) for _, name, _, _ in SCENARIOS}
    tests = {
        (name, method): type(test)
        for name, module in modules.items()
        for test in find_cases(unittest.defaultTestLoader.loadTestsFromModule(module))
        for method in (test.id().rsplit('.', 1)[-1],)
        if type(test).__module__ == name and method in type(test).__dict__
    }
    with tempfile.TemporaryDirectory(prefix='eva-fixed-review-') as scratch:
        copy = Path(scratch) / 'jcompaniond'
        shutil.copyfile(binary, copy)
        copy.chmod(0o700)
        ipc_contracts.BINARY = copy
        binary_sha256 = sha256(copy)
        environment = {'PATH': os.defpath, 'HOME': scratch, 'XDG_SESSION_ID': ipc_contracts.SESSION,
                       'DBUS_SESSION_BUS_ADDRESS': f'unix:path={scratch}/no-session-bus.sock'}
        results = []
        with patch.dict(os.environ, environment, clear=True):
            for category, name, method, focus in SCENARIOS:
                method = f'test_{method}'
                case = tests[name, method](method)
                outcome = case.run()
                row = {'case': case.id(), 'category': category, 'review_focus': focus,
                       'passed': outcome.wasSuccessful() and not outcome.skipped and outcome.testsRun == 1}
                if outcome.skipped or outcome.failures or outcome.errors:
                    row['diagnostics'] = [message.rstrip()
                                          for _, message in outcome.skipped + outcome.failures + outcome.errors]
                results.append(row)
    return {'schema': 'eva-fixed-review/v1', 'coordinator_sha256': binary_sha256,
            'sources_sha256': {name: sha256(Path(mod.__file__)) for name, mod in modules.items()},
            'runner_sha256': sha256(Path(__file__)), 'scope': 'isolated daemon IPC with synthetic provider responses',
            'cases': results, 'passed': all(row['passed'] for row in results),
            'live_answer_citation_accuracy': None, 'live_answer_review': 'pending'}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    initial_environment = Path('/proc/self/environ').read_bytes().split(b'\0')
    if f'XDG_SESSION_ID={ipc_contracts.SESSION}'.encode() not in initial_environment:
        parser.error(f'launch with XDG_SESSION_ID={ipc_contracts.SESSION}')
    if args.report.exists():
        parser.error('the report destination already exists')
    report = run(args.binary.resolve(strict=True))
    with args.report.open('x', encoding='utf-8') as output:
        json.dump(report, output, ensure_ascii=False, indent=2)
        output.write('\n')
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    os.umask(0o077)
    raise SystemExit(main())
