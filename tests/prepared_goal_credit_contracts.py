#!/usr/bin/env python3
"""Real Workspace/jsh validation gates credit for prepared plan goals.
Only local fixture launchers run. No real provider or GUI process is started.
"""
import argparse
import hashlib
import json
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
import plan_workspace_progression as base

args = None
OBSERVATIONS = []
def sha(text): return 'sha256:' + hashlib.sha256(text.encode()).hexdigest()

class PreparedCredit(base.ReviewedCycle):
    def setUp(self):
        self.keep_live = False
        self.created_reports = set()
        self.negotiate_goal_evidence = True
        super().setUp()
        self.peer = None
        self.output = args.output / self._testMethodName
        self.output.mkdir(mode=0o700)
        self.proof['scope'] = __doc__
        self.addCleanup(lambda: setattr(self,'keep_live',False))

    def connect_origin(self):
        if self.keep_live and self.peer is not None:
            return
        super().connect_origin()

    def host(self, name, features=None):
        if features is None and name == 'plan-host' and self.negotiate_goal_evidence:
            features = base.delegation.FULL + ['plan_repair_v1']
            if self.prepared_handoffs:
                features.append('plan_node_preparation_v1')
            features.append('plan_prepared_goal_evidence_v1')
        return super().host(name, features)

    def close_origin(self):
        if not self.keep_live:
            super().close_origin()

    def workspace_command(self, command, *, expect_error=False):
        result = super().workspace_command(command, expect_error=expect_error)
        if not expect_error and 'SaveEvaDraft' in command and self.keep_live and self.peer is not None:
            task = result['Native']['snapshot']['task']
            binding = task.get('eva_handoff')
            if binding and binding['operation_id'] not in self.created_reports:
                # A normal GUI reports registration after its real Save reply,
                # before the separate explicit Resume/Start action.
                self.receipt(self.peer,binding['operation_id'],dict(outcome='task_created',agent_task_id=task['id']))
                self.created_reports.add(binding['operation_id'])
        return result

    def operation(self, operation):
        return next(row for row in self.ops() if row['op']['operation_id']==operation)

    def settle_validation(self, task):
        self.finish_provider(task)
        before = self.await_native(task['session'],lambda snapshot:snapshot['can_start_validation'] and not snapshot['ownership_locked'])
        self.act(task['control'],{'Validate':{'expected_sequence':before['sequence']}})
        validated = self.await_native(task['session'],lambda snapshot:
            snapshot['task']['validation']['attempt']==1 and snapshot['task']['validation']['status']=='passed'
            and not snapshot['ownership_locked'])
        self.assertTrue(validated['validation']['evidence']['unchanged_after_run'])
        result = self.workspace_command({'InspectResult':{'id':task['session']}})['Result']['report']
        self.assertTrue(result['validation_current'])
        self.act(task['control'],{'MutateTask':{'expected_sequence':validated['sequence'],'mutation':'Complete'}})
        completed = self.await_native(task['session'],lambda snapshot:snapshot['task']['status']=='completed')
        self.assertEqual(completed['task']['validation']['status'],'passed')
        self.status(self.peer,task['operation'],task['task'],'completed','passed')
        return completed

    def begin_case(self, *, edited, generic=False, legacy_daemon=False):
        self.prepared_handoffs = not generic
        if legacy_daemon:
            self.negotiate_goal_evidence = False
            self.stop()
            current = base.ipc.BINARY
            try:
                base.ipc.BINARY = args.daemon_legacy
                self.start()
            finally:
                base.ipc.BINARY = current
        self.fixture_workspace_process = self.start_workspace()
        repo,head = self.prepare_repo()
        self.keep_live = True
        if generic:
            self.peer,self.context,handoff = self.handed_off(name='plan-host',body=False)
            plan = None
        else:
            self.connect_origin()
            tasks=[dict(id='build',role='coding',description='Build and commit the private C fixture   \u3000',dependencies=[]),
                   dict(id='verify',role='testing',description='Verify the accepted build',dependencies=['build'])]
            self.peer.send(dict(type='plan_create',context=self.context,plan_json=json.dumps(dict(schema_version=1,tasks=tasks))))
            saved = self.peer.until('plan_result');self.assertEqual(saved['status'],'plan_saved');plan=saved['plan_id']
            handoff = self.select_and_approve('build',None,plan)
        approved = handoff['goal']
        saved_goal = approved.strip() if legacy_daemon else approved
        if edited:
            saved_goal = 'Inspect a harmless alternate local goal without the approved plan role or description.'
        # This set controls only local launcher payload auditing. Adding an
        # unprepared handoff here does not alter its coordinator marker.
        self.prepared_operations.add(handoff['operation_id'])
        task = self.launch_node('build',dict(handoff,goal=saved_goal),repo,head)
        snapshot = self.workspace_command({'InspectNative':{'id':task['session']}})['Native']['snapshot']
        self.assertEqual(snapshot['task']['brief']['goal'],saved_goal)
        self.assertEqual(snapshot['task']['eva_handoff']['operation_id'],task['operation'])
        trace=json.loads((task['profile']/'invocations').read_text().splitlines()[0])
        self.assertEqual('sha256:'+trace['prepared_goal_sha256'],sha(saved_goal))
        self.assertEqual(self.operation(task['operation'])['op']['args_digest'],sha(approved))
        self.assertEqual(
            self.operation(task['operation'])['binding'].get('prepared_goal_required',False),
            not (generic or legacy_daemon),
        )
        return plan,task,approved,saved_goal

    def wait_digest(self, task, expected):
        deadline=time.monotonic()+8
        while self.operation(task['operation'])['binding'].get('saved_goal_digest') != expected:
            self.assertLess(time.monotonic(),deadline,'authoritative saved goal was not observed')
            time.sleep(.05)
        return self.operation(task['operation'])

    def restart_without_execution(self, task):
        before=self.execution_counts()
        self.keep_live=False
        self.crash_coordinator();self.start();self.peer=None
        self.negotiate_goal_evidence=True
        self.keep_live=True;self.connect_origin()
        self.assertEqual(self.execution_counts(),before,'restart cannot redispatch model, native task or validation')
        self.assertTrue(self.operation(task['operation'])['binding'].get('prepared_goal_required',False))

    def detailed_plan(self, plan):
        self.peer.send(dict(type='plan_review', context=self.context, plan_id=plan))
        review = self.peer.until('plan_view')
        self.assertNotIn('prepared_goal_checks', review)
        self.peer.send(dict(type='plan_proof_read', context=self.context, plan_id=plan,
                            digest=review['evidence_digest'], offset=0))
        page = self.peer.until('plan_proof_page')
        self.assertEqual(page['context'], self.context)
        self.assertEqual(page['plan_id'], plan)
        self.assertEqual(page['offset'], 0)
        self.assertEqual(page['digest'], review['evidence_digest'])
        self.assertIsNone(page['next_offset'])
        return page

    def assert_goal_verdict(self, plan, task, verdict):
        page = self.detailed_plan(plan)
        self.assertEqual(page['prepared_goal_checks'], [
            dict(node_id='build', operation_id=task['operation'], verdict=verdict),
        ])
        return page

    def deny_credit(self, plan, task):
        operation=self.operation(task['operation'])
        self.assertFalse(operation['op']['state']=='succeeded' and bool((operation['op'].get('receipt') or {}).get('verified')))
        nodes=self.plan_nodes(plan)
        self.assertNotEqual(nodes['build']['state'],'completed')
        self.assertEqual(nodes['verify']['state'],'blocked')
        self.assertEqual(self.workspace_command({'InspectNative':{'id':task['session']}})['Native']['snapshot']['task']['status'],'completed')
        return operation,nodes

    def test_edited_saved_and_started_goal_cannot_credit_prepared_node_live_or_restarted(self):
        plan,task,approved,actual=self.begin_case(edited=True)
        self.assertNotEqual(sha(approved),sha(actual))
        self.settle_validation(task)
        self.wait_digest(task,sha(actual))
        operation,nodes=self.deny_credit(plan,task)
        self.assert_goal_verdict(plan, task, 'mismatch')
        self.restart_without_execution(task)
        self.status(self.peer,task['operation'],task['task'],'completed','passed')
        self.wait_digest(task,sha(actual))
        operation,nodes=self.deny_credit(plan,task)
        self.assert_goal_verdict(plan, task, 'mismatch')
        self.assertEqual(self.execution_counts()['provider_starts']['build'],1)
        OBSERVATIONS.append(dict(case='prepared-edited-goal',workspace_task_completed=True,
            saved_and_started_goal_digest=sha(actual),approved_goal_digest=sha(approved),
            operation_state=operation['op']['state'],node_state=nodes['build']['state'],dependent_state=nodes['verify']['state'],
            verified_plan_credit=False,native_provider_starts=1,coordinator_restarted=True))

    def test_exact_prepared_goal_matches_with_live_host_and_survives_restart_without_reexecution(self):
        plan,task,approved,actual=self.begin_case(edited=False)
        self.assertEqual(sha(approved),sha(actual))
        # Restart with a real live native task before finishing/validation.
        self.restart_without_execution(task)
        self.settle_validation(task)
        self.wait_digest(task,sha(actual))
        operation=self.wait_op(task['operation'],'succeeded')
        self.assertTrue(operation['op']['receipt']['verified'])
        self.assertEqual(self.plan_nodes(plan)['build']['state'],'completed')
        self.assertEqual(self.plan_nodes(plan)['verify']['state'],'ready')
        self.assert_goal_verdict(plan, task, 'matched')
        self.restart_without_execution(task)
        self.status(self.peer,task['operation'],task['task'],'completed','passed')
        self.assertTrue(self.wait_op(task['operation'],'succeeded')['op']['receipt']['verified'])
        OBSERVATIONS.append(dict(case='prepared-exact-goal',verified_plan_credit=True,
            saved_goal_digest=sha(actual),host_live_at_completion=True,coordinator_restarts=2,
            native_provider_starts=self.execution_counts()['provider_starts']['build']))

    def test_older_workspace_status_only_proof_cannot_credit_required_goal(self):
        if args.workspace_legacy is None:
            self.skipTest('no pinned 2305de8 legacy Workspace binary supplied')
        original=base.recovery.WORKSPACE_BINARY
        base.recovery.WORKSPACE_BINARY=args.workspace_legacy
        try:
            plan,task,approved,actual=self.begin_case(edited=False)
            self.settle_validation(task)
            binding=self.workspace_command({'InspectNative':{'id':task['session']}})['Native']['snapshot']['task']['eva_handoff']
            old=self.workspace_command({'InspectEvaHandoffWithValidationFindings':{'binding':binding}})['EvaHandoff']['evidence']
            self.assertIsNone(old.get('saved_goal_digest'))
            self.assertEqual(old['status'],'completed');self.assertEqual(old['validation'],'passed')
            time.sleep(1)
            operation,_=self.deny_credit(plan,task)
            self.assertIsNone(operation['binding'].get('saved_goal_digest'))
            self.assertIn(operation['op']['state'],['running','unknown'])
            pending = self.assert_goal_verdict(plan, task, 'awaiting')
            self.restart_without_execution(task)
            self.status(self.peer,task['operation'],task['task'],'completed','passed')
            time.sleep(1)
            operation,_=self.deny_credit(plan,task)
            self.assertIsNone(operation['binding'].get('saved_goal_digest'))
            before_upgrade = self.execution_counts()
            self.stop_workspace(self.fixture_workspace_process)
            base.recovery.WORKSPACE_BINARY = args.workspace
            self.fixture_workspace_process = self.start_workspace()
            self.wait_digest(task,sha(actual))
            accepted = self.wait_op(task['operation'],'succeeded')
            self.assertTrue(accepted['op']['receipt']['verified'])
            self.assertEqual(self.plan_nodes(plan)['build']['state'],'completed')
            self.assert_goal_verdict(plan, task, 'matched')
            self.peer.send(dict(type='plan_proof_read', context=self.context, plan_id=plan,
                                digest=pending['digest'], offset=0))
            self.assertEqual(self.peer.until('plan_result')['status'], 'plan_evidence_stale')
            self.assertEqual(self.execution_counts(),before_upgrade,'explicit metadata host upgrade cannot rerun provider or validation')
            OBSERVATIONS.append(dict(case='legacy-workspace-missing-proof',legacy_core='2305de8',
                status_and_validation_available=True,verified_credit_before_upgrade=False,
                explicit_upgrade_core='aeecbb58',verified_credit_after_upgrade=True,
                native_provider_starts=self.execution_counts()['provider_starts']['build']))
        finally:
            base.recovery.WORKSPACE_BINARY=original

    def test_unprepared_ordinary_handoff_still_allows_user_edited_goal(self):
        _,task,approved,actual=self.begin_case(edited=True,generic=True)
        self.assertNotEqual(sha(approved),sha(actual))
        self.settle_validation(task)
        operation=self.wait_op(task['operation'],'succeeded')
        self.assertTrue(operation['op']['receipt']['verified'])
        self.assertFalse(operation['binding'].get('prepared_goal_required',False))
        self.assertEqual(self.execution_counts()['provider_starts']['build'],1)
        OBSERVATIONS.append(dict(case='ordinary-edited-goal',prepared_goal_required=False,
            verified_completion=True,edited_goal_preserved=True,real_provider_requests=0))

    def verify_earlier_prepared_credit(self, *, edited):
        if args.daemon_legacy is None:
            self.skipTest('no pre-proof ec82fdcf coordinator binary supplied')
        plan, task, approved, saved = self.begin_case(edited=edited, legacy_daemon=True)
        self.assertNotEqual(approved, approved.strip(), 'the older preview includes raw trailing whitespace')
        self.settle_validation(task)
        previous = self.wait_op(task['operation'], 'succeeded')
        self.assertTrue(previous['op']['receipt']['verified'])
        self.assertEqual(self.plan_nodes(plan)['verify']['state'], 'ready')
        self.assertNotIn('prepared_goal_checks', self.detailed_plan(plan))
        self.restart_without_execution(task)
        rechecked = self.wait_digest(task, sha(saved))
        self.assertEqual(rechecked['op']['args_digest'], previous['op']['args_digest'])
        self.assertEqual(rechecked['op']['receipt'], previous['op']['receipt'])
        self.assertEqual(rechecked['binding']['legacy_prepared_goal_digest'], sha(approved.strip()))
        page = self.assert_goal_verdict(plan, task, 'mismatch' if edited else 'matched')
        nodes = {node['node_id']: node for node in page['nodes']}
        self.assertEqual(nodes['build']['state'], 'unknown' if edited else 'completed')
        self.assertEqual(nodes['verify']['state'], 'blocked' if edited else 'ready')
        self.assertEqual(nodes['build']['proof']['receipt']['verified'], not edited)
        self.assertEqual(self.execution_counts()['provider_starts']['build'], 1)
        OBSERVATIONS.append(dict(
            case='earlier-prepared-edited' if edited else 'earlier-prepared-exact',
            original_receipt_preserved=True,
            saved_goal_digest=sha(saved),
            expected_goal_digest=sha(approved.strip()),
            verified_plan_credit=not edited,
            dependent_state=nodes['verify']['state'],
            native_provider_starts=1,
        ))

    def test_earlier_terminal_prepared_with_edited_goal_loses_plan_credit_not_its_receipt(self):
        self.verify_earlier_prepared_credit(edited=True)

    def test_earlier_terminal_prepared_with_normalized_goal_recovers_credit(self):
        self.verify_earlier_prepared_credit(edited=False)

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    for name in ('daemon','workspace','jsh','output'):p.add_argument('--'+name,type=Path,required=True)
    p.add_argument('--workspace-legacy',type=Path)
    p.add_argument('--daemon-legacy', type=Path, help='pre-proof coordinator for historical credit recovery')
    args=p.parse_args()
    for name in ('daemon','workspace','jsh'):
        setattr(args,name,getattr(args,name).resolve(strict=True))
    if args.workspace_legacy:args.workspace_legacy=args.workspace_legacy.resolve(strict=True)
    if args.daemon_legacy:args.daemon_legacy=args.daemon_legacy.resolve(strict=True)
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    flags={name:False for name in ('repair_git_refusal','repair_resolution','repair_resolution_applied','include_legacy_route',
        'recover_plan_control','retained_report_dialogue','release_retained_report','desktop_release_retained_report',
        'desktop_report_retention','recover_retained_report','retain_transferred_report','transferred_plan_report',
        'verified_plan_report','reviewed_repair_application')}
    base.args=SimpleNamespace(**vars(args),prepared_handoffs=True,**flags)
    base.ipc.BINARY=args.daemon;base.recovery.WORKSPACE_BINARY=args.workspace;base.recovery.APPLICATION='fixture'
    suite=unittest.TestSuite(PreparedCredit(name) for name in PreparedCredit.__dict__ if name.startswith('test_'))
    result=unittest.TextTestRunner(verbosity=2).run(suite)
    (args.output/'report.json').write_text(json.dumps(dict(passed=result.wasSuccessful(),tests=result.testsRun,
        real_provider_requests=0,gui_processes=False,observations=OBSERVATIONS,
        skipped=[dict(test=str(test),reason=reason) for test,reason in result.skipped],
        binary_sha256={name:hashlib.sha256(getattr(args,name).read_bytes()).hexdigest()
            for name in ('daemon','workspace','jsh','workspace_legacy','daemon_legacy') if getattr(args,name,None)},
        fixture_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        failures=[dict(test=str(test),traceback=trace) for test,trace in result.failures+result.errors]),indent=2)+'\n')
    raise SystemExit(not result.wasSuccessful())
