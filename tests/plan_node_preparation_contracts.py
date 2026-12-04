#!/usr/bin/env python3
"""Real daemon IPC: a taskless scoped Mission explicitly prepares a saved node.

No model/provider configuration or TaskObservation is used. AgentHandoff is a
reviewable host draft, not evidence that a native task or command started.
"""
import argparse
import hashlib
import json
import os
import socket
import threading
from pathlib import Path
import unittest
import uuid

import delegation_contracts as delegation
import ipc_contracts as legacy
import plan_selection_contracts as selection

FEATURES = delegation.FULL + ['plan_node_preparation_v1']
MISSION = 'mission:11111111-1111-4111-8111-111111111111'
OBSERVATIONS = []

def read_optional(path):
    return path.read_bytes() if path.exists() else None

class ScopedPreparedWorkspace:
    """Same-UID metadata-only Workspace fixture; never runs a task/provider."""
    def __init__(self, state):
        self.state=state; self.rows={}; self.requests=[]; self.stopped=threading.Event()
        runtime=state/'run'; runtime.mkdir(mode=0o700,parents=True)
        self.socket=socket.socket(socket.AF_UNIX); self.socket.bind(str(runtime/'host.sock'))
        (runtime/'host.sock').chmod(0o600); self.socket.listen(); self.socket.settimeout(.05)
        self.thread=threading.Thread(target=self.serve,daemon=True); self.thread.start()
    def publish(self, binding, task_id, goal):
        self.rows[binding['operation_id']] = (dict(binding),dict(
            workspace_id='jterm:task:v1:'+json.dumps(['0'*32,'fixture/prepared',task_id],separators=(',',':')),
            task_id=task_id,incarnation=str(uuid.uuid4()),sequence=7,status='completed',validation='passed',
            saved_goal_digest='sha256:'+hashlib.sha256(goal.encode()).hexdigest()))
    def serve(self):
        while not self.stopped.is_set():
            try: connection,_=self.socket.accept()
            except socket.timeout: continue
            except OSError: break
            with connection:
                connection.settimeout(.2)
                try:
                    line=connection.makefile('rb').readline(16385)
                    request=json.loads(line)
                    command=request['Command']; assert command['version']==2
                    [kind]=command['command']; binding=command['command'][kind]['binding']
                    self.requests.append((kind,dict(binding)))
                    row=self.rows.get(binding['operation_id'])
                    proof=row[1] if kind=='InspectEvaHandoffWithPreparedGoal' and row and row[0]==binding else None
                    connection.sendall((json.dumps({'Reply':{'Ok':{'EvaHandoff':{'evidence':proof}}}})+'\n').encode())
                except (OSError,ValueError,KeyError,AssertionError): continue
    def close(self):
        self.stopped.set(); self.socket.close(); self.thread.join(1)

class PreparationContracts(selection.SelectionContracts):
    def start(self):
        self.env = {key:value for key,value in self.env.items()
                    if not key.endswith('_API_KEY') and key not in ('OPENAI_API_KEY','ANTHROPIC_API_KEY')}
        super().start()

    def fresh(self, features=FEATURES, tasks=None):
        host = self.host('taskless-plan-owner', features)
        self.sent_types = []
        send = host.send
        def checked_send(body):
            self.assertNotEqual(body['type'], 'task_observation', 'this path must not seed an unrelated task')
            self.assertFalse(body['type'].startswith('dialogue_start'), 'node preparation is not a model request')
            self.sent_types.append(body['type'])
            send(body)
        host.send = checked_send
        context = host.context(project=MISSION)
        self.assertIsNone(context['task_id'])
        tasks = tasks or [
            dict(id='inspect',role='research',description='Inspect the scoped build evidence',dependencies=[]),
            dict(id='verify',role='testing',description='Verify the inspected result',dependencies=['inspect']),
        ]
        host.send(dict(type='plan_create',context=context,
                       plan_json=json.dumps(dict(schema_version=1,tasks=tasks))))
        saved = host.until('plan_result')
        self.assertEqual(saved['status'],'plan_saved')
        self.assertEqual(self.ops(),[])
        self.assertEqual(self.requests(),[])
        self.assertFalse((self.profile/'provider.json').exists())
        return host,context,saved['plan_id'],tasks

    def request(self, context, plan_id, evidence, node='inspect', request_id=None):
        return dict(type='plan_prepare_node',request_id=request_id or uuid.uuid4().hex,
                    context=context,plan_id=plan_id,node_id=node,evidence_digest=evidence)

    def stage(self, host, request):
        host.send(request)
        reply = host.until('plan_node_preparation_result',
                           lambda value:value['request_id']==request['request_id'])
        for name in ('request_id','context','plan_id','node_id','evidence_digest'):
            self.assertEqual(reply[name],request[name])
        return reply

    def prepared(self, host, context, plan_id, node='inspect'):
        review = self.reviewed(host,context,plan_id)
        request = self.request(context,plan_id,review['evidence_digest'],node=node)
        result = self.stage(host,request)
        self.assertEqual(result['status'],'plan_node_prepared')
        prepared = result['prepared']
        self.assertEqual(set(prepared),{'selection_id','proposal_id','title','goal'})
        self.assertTrue(all(isinstance(value,str) and value for value in prepared.values()))
        return request,result,prepared

    def no_provider(self):
        self.assertEqual(self.requests(),[])
        self.assertFalse((self.profile/'provider.json').exists())
        self.assertNotIn('task_observation',self.sent_types)

    def test_prepared_goal_evidence_is_opt_in_scoped_and_read_only(self):
        host, context, plan_id, _ = self.fresh(FEATURES + ['plan_prepared_goal_evidence_v1'])

        def proof():
            host.send(dict(type='plan_review', context=context, plan_id=plan_id))
            review = host.until('plan_view')
            self.assertNotIn('prepared_goal_checks', review)
            host.send(dict(type='plan_proof_read', context=context, plan_id=plan_id,
                           digest=review['evidence_digest'], offset=0))
            page = host.until('plan_proof_page')
            self.assertEqual(page['digest'], review['evidence_digest'])
            return page['prepared_goal_checks']

        self.assertEqual(proof(), [])
        _, _, prepared = self.prepared(host, context, plan_id)
        approved = self.approve_selection(host, context, prepared['selection_id'])
        self.assertEqual(approved['status'], 'handoff_sent')
        operation = host.until('agent_handoff')['handoff']['operation_id']
        before = read_optional(self.profile/'operations.json')
        self.assertEqual(proof(), [
            dict(node_id='inspect', operation_id=operation, verdict='awaiting'),
        ])
        self.assertEqual(read_optional(self.profile/'operations.json'), before)

        other = self.host('unrelated-plan-reader', FEATURES + ['plan_prepared_goal_evidence_v1'])
        other_context = other.context(project=MISSION)
        other.send(dict(type='plan_review', context=other_context, plan_id=plan_id))
        self.assertEqual(other.until('plan_result')['status'], 'plan_scope_mismatch')
        self.none_within(other, 'plan_proof_page', seconds=.05)
        self.no_provider()

    def test_taskless_preview_is_read_only_exact_idempotent_and_requires_explicit_approval(self):
        host,context,plan_id,tasks = self.fresh()
        plan_bytes = (self.profile/'plans.json').read_bytes()
        operation_bytes = read_optional(self.profile/'operations.json')
        request,result,prepared = self.prepared(host,context,plan_id)
        self.assertEqual(self.stage(host,request),result,'live request replay must retain the same private receipt')
        self.assertEqual((self.profile/'plans.json').read_bytes(),plan_bytes)
        self.assertEqual(read_optional(self.profile/'operations.json'),operation_bytes)
        self.assertEqual(self.ops(),[])
        self.assertIn('Plan role: research',prepared['goal'])
        self.assertIn(tasks[0]['description'],prepared['goal'])
        self.assertNotIn('Reviewed proposal:',prepared['goal'],'no synthetic model suggestion may be fabricated')
        self.none_within(host,'cognition_proposal',seconds=.05)
        self.none_within(host,'agent_handoff',seconds=.05)
        # Private prep IDs are not public cognition proposals, even when the
        # caller supplies their valid exact signature on the generic endpoint.
        private_digest = hashlib.sha256(
            (prepared['proposal_id']+'\0'+request['evidence_digest']+'\0'+prepared['goal']).encode()).hexdigest()
        host.send(dict(type='cognition_proposal_approve',context=context,
                       proposal_id=prepared['proposal_id'],digest=private_digest))
        self.assertEqual(self.result(host,prepared['proposal_id']),'proposal_stale')
        self.assertEqual(self.ops(),[])
        wrong = self.approve_selection(host,context,'selection-not-prepared')
        self.assertEqual(wrong['status'],'plan_selection_stale')
        original_prepared = prepared
        replacement_request = self.request(context,plan_id,request['evidence_digest'])
        replacement = self.stage(host,replacement_request)
        self.assertEqual(replacement['status'],'plan_node_prepared')
        prepared = replacement['prepared']
        self.assertNotEqual(prepared['selection_id'],original_prepared['selection_id'])
        self.assertEqual(prepared['goal'],original_prepared['goal'])
        self.assertEqual(self.approve_selection(host,context,original_prepared['selection_id'])['status'],'plan_selection_stale')
        self.assertEqual(self.ops(),[],'replacement preview cannot dispatch either receipt')
        self.assertEqual(self.stage(host,replacement_request),replacement)
        request = replacement_request
        approved = self.approve_selection(host,context,prepared['selection_id'])
        self.assertEqual(approved['status'],'handoff_sent')
        handoff = host.until('agent_handoff')['handoff']
        self.assertEqual(handoff['context'],context)
        self.assertEqual(handoff['title'],prepared['title'])
        self.assertEqual(handoff['goal'],prepared['goal'],'preview must be the actual composer goal byte for byte')
        record = self.wait_op(handoff['operation_id'],'dispatched')
        self.assertEqual(record['op']['args_digest'],'sha256:'+hashlib.sha256(prepared['goal'].encode()).hexdigest())
        self.assertIsNone(record['binding'].get('created'),'approval opens a draft; it does not start a native task')
        self.assertIsNone(record['op'].get('receipt'))
        self.assertEqual(self.view(host,context,plan_id)['inspect']['operation_id'],handoff['operation_id'])
        host.send(dict(type='plan_review', context=context, plan_id=plan_id))
        review = host.until('plan_view')
        host.send(dict(type='plan_proof_read', context=context, plan_id=plan_id,
                       digest=review['evidence_digest'], offset=0))
        self.assertNotIn('prepared_goal_checks', host.until('plan_proof_page'))
        after = (self.profile/'operations.json').read_bytes()
        self.assertEqual(self.approve_selection(host,context,prepared['selection_id'])['status'],'plan_selection_stale')
        replay = self.stage(host,request)
        self.assertEqual(replay['status'],'plan_selection_stale')
        self.assertIsNone(replay.get('prepared'))
        self.none_within(host,'agent_handoff',seconds=.1)
        self.assertEqual((self.profile/'operations.json').read_bytes(),after)
        self.assertEqual(len(self.ops()),1)
        self.no_provider()
        OBSERVATIONS.append(dict(case='taskless-explicit-approval',provider_requests=0,
            task_observations=0,operations_before_approval=0,operations_after_approval=1,
            actual_task_started=False,exact_preview_handoff=True,replaced_receipt_stale=True,replayed_operations=0))

    def test_unsupported_feature_denies_preparation_without_creating_an_operation(self):
        host,context,plan_id,_ = self.fresh(features=delegation.FULL)
        review = self.reviewed(host,context,plan_id)
        result = self.stage(host,self.request(context,plan_id,review['evidence_digest']))
        self.assertEqual(result['status'],'plan_node_preparation_not_negotiated')
        self.assertIsNone(result.get('prepared'))
        self.assertEqual(self.ops(),[])
        self.no_provider()

    def test_stale_scope_evidence_and_blocked_nodes_are_rejected_without_writes(self):
        host,context,plan_id,_ = self.fresh()
        review = self.reviewed(host,context,plan_id)
        plan_bytes = (self.profile/'plans.json').read_bytes()
        for request,status in [
            (self.request(dict(context,revision=context['revision']+1),plan_id,review['evidence_digest']),'stale_context'),
            (self.request(context,plan_id,'0'*64),'plan_evidence_stale'),
            (self.request(context,plan_id,review['evidence_digest'],node='verify'),'plan_node_not_ready'),
        ]:
            result = self.stage(host,request)
            self.assertEqual(result['status'],status)
            self.assertIsNone(result.get('prepared'))
        self.assertEqual((self.profile/'plans.json').read_bytes(),plan_bytes)
        self.assertEqual(self.ops(),[])
        self.no_provider()

    def test_context_aba_cannot_reuse_the_old_prepared_receipt(self):
        host,context,plan_id,_ = self.fresh()
        request,_,prepared = self.prepared(host,context,plan_id)
        changed = host.context(project=MISSION,revision=2)
        self.assertEqual(self.approve_selection(host,context,prepared['selection_id'])['status'],'stale_context')
        self.assertEqual(self.approve_selection(host,changed,prepared['selection_id'])['status'],'plan_selection_stale')
        returned = host.context(project=MISSION,revision=3)
        self.assertEqual(self.stage(host,request)['status'],'stale_context')
        self.assertEqual(self.approve_selection(host,returned,prepared['selection_id'])['status'],'plan_selection_stale')
        _,_,fresh = self.prepared(host,returned,plan_id)
        self.assertNotEqual(fresh['selection_id'],prepared['selection_id'])
        self.assertEqual(self.ops(),[])
        self.no_provider()

    def test_next_node_preview_carries_only_accepted_prerequisite_receipts(self):
        self.stop()
        state=self.root/'w'; state.mkdir(mode=0o700)
        workspace=ScopedPreparedWorkspace(state); self.addCleanup(workspace.close)
        self.env['JTERM_WORKSPACE_STATE_DIR']=str(state)
        self.start()
        host,context,plan_id,tasks = self.fresh()
        _,_,first = self.prepared(host,context,plan_id)
        self.assertEqual(self.approve_selection(host,context,first['selection_id'])['status'],'handoff_sent')
        original = host.until('agent_handoff')['handoff']
        operation = original['operation_id']
        # This scoped same-UID fixture supplies the new authoritative digest
        # projection; bare direct Completed/Passed cannot credit prepared work.
        # It remains synthetic metadata, not evidence of a real build/task.
        task_id=str(uuid.uuid4())
        binding=dict(operation_id=operation,origin_host_id=context['host_id'],
                     project_id=context['project_id'],origin_revision=context['revision'])
        self.receipt(host,operation,dict(outcome='task_created',agent_task_id=task_id))
        self.wait_op(operation,'running')
        self.status(host,operation,task_id,'completed','passed')
        unverified=self.wait_op(operation,'running')
        self.assertFalse((unverified['op'].get('receipt') or {}).get('verified',False))
        workspace.publish(binding,task_id,original['goal'])
        accepted = self.wait_op(operation,'succeeded')
        self.assertTrue(accepted['op']['receipt']['verified'])
        self.assertEqual(accepted['binding']['saved_goal_digest'],'sha256:'+hashlib.sha256(original['goal'].encode()).hexdigest())
        self.assertTrue(any(kind=='InspectEvaHandoffWithPreparedGoal' and seen==binding for kind,seen in workspace.requests))
        _,_,next_node = self.prepared(host,context,plan_id,node='verify')
        heading,evidence,authored = next_node['goal'].split('\n',2)
        self.assertEqual(heading,'Verified plan prerequisites')
        prerequisites = json.loads(evidence)
        self.assertEqual(prerequisites,[dict(node_id='inspect',operation_id=operation,
            task_id=task_id,executor=host.name,report_revision=accepted['binding']['reports'])])
        self.assertIn('Plan role: testing',authored)
        self.assertIn(tasks[1]['description'],authored)
        self.assertEqual(len(self.ops()),1,'preparing a successor creates no second operation')
        self.assertEqual(self.approve_selection(host,context,next_node['selection_id'])['status'],'handoff_sent')
        successor = host.until('agent_handoff')['handoff']
        self.assertEqual(successor['goal'],next_node['goal'])
        self.assertEqual(len(self.ops()),2)
        self.no_provider()

    def test_control_transfer_invalidates_the_source_preparation(self):
        source,context,plan_id,_ = self.fresh()
        request,_,prepared = self.prepared(source,context,plan_id)
        receiver = self.host('taskless-plan-receiver',FEATURES)
        destination = receiver.context(project=MISSION,pane='receiver-pane')
        receiver.send(dict(type='plan_catalog',context=destination))
        receiver.until('plan_catalog')
        source.send(dict(type='plan_transfer_export',context=context,plan_id=plan_id,
                         evidence_digest=request['evidence_digest'],receiver=destination))
        offer = source.until('plan_transfer_offer')
        self.assertEqual(offer['status'],'plan_transfer_offered')
        receiver.send(dict(type='plan_transfer_claim',context=destination,code=offer['code']))
        claimed = receiver.until('plan_transfer_result')
        self.assertEqual(claimed['status'],'plan_transfer_claimed')
        self.assertEqual(self.approve_selection(source,context,prepared['selection_id'])['status'],'plan_selection_stale')
        self.assertEqual(self.ops(),[])
        self.no_provider()

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,required=True)
    parser.add_argument('--report',type=Path,required=True)
    args = parser.parse_args()
    if os.environ.get('XDG_SESSION_ID') != legacy.SESSION:
        parser.error('launch with XDG_SESSION_ID='+legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(PreparationContracts(name) for name in PreparationContracts.__dict__ if name.startswith('test_'))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1,passed=result.wasSuccessful(),tests=result.testsRun,
        provider='not-configured',observations=OBSERVATIONS,
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest(),
        failures=[dict(test=str(case),traceback=trace) for case,trace in result.failures+result.errors]),indent=2)+'\n')
    raise SystemExit(0 if result.wasSuccessful() else 1)
