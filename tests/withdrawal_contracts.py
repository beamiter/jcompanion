#!/usr/bin/env python3
"""Real private daemon IPC: negotiated admission and exact old-token lifecycle.

Declared presentation serials are protocol fixtures, NOT native/GPU/scene proof.
No GUI, audio device, provider, model, daily profile or external service is used.
The inherited legacy contracts run on the same exact new daemon binary.
"""
import argparse
from collections import deque
import hashlib
import json
import os
from pathlib import Path
import socket
import time
import unittest

import ipc_contracts as legacy

OBSERVATIONS=[]

class ModernPeer(legacy.Peer):
    def __init__(self,path,name,*,work_pose=False,local_calm_idle=False):
        self.socket=socket.socket(socket.AF_UNIX);self.socket.settimeout(3);self.socket.connect(str(path))
        self.name,self.boot,self.seq=name,'',0;self.pending=deque();self.epoch=0;self.geometry_revision=0;self.clocked=False
        features = ['withdrawal_resume_v1']
        if work_pose or local_calm_idle:
            features.extend(['dialogue_history_v1', 'voice_text_v1', 'cognition_notice_v1',
                             'cognition_proposal_v1'])
        if work_pose:
            features.append('work_pose_v1')
        if local_calm_idle:
            features.append('local_calm_idle_v1')
        try:
            self.send(dict(type='hello_with_features',host=dict(id=name,incarnation=1,surface_id='test-surface',retirement='native_presented'),features=features))
            deadline=time.monotonic()+3
            while True:
                reply=self.read(deadline)
                if reply['type']=='rejected':raise legacy.PeerRejected(reply['reason'])
                if reply['type']=='host_accepted':break
                self.pending.append(reply)
            assert reply['features']==features
            self.boot=reply['boot_id'];self.nonce=reply['connection_nonce']
        except Exception:
            self.socket.close();raise
    def activate(self):
        self.send(dict(type='activate_host',connection_nonce=self.nonce));reply=self.until('host_activated')
        assert reply['connection_nonce']==self.nonce;self.epoch=reply['admission_epoch'];return reply
    def metadata(self,metadata,nonce=None,epoch=None):
        self.send(dict(type='host_metadata',connection_nonce=self.nonce if nonce is None else nonce,
                       admission_epoch=self.epoch if epoch is None else epoch,metadata=metadata))
    def geometry(self,revision=None,safe=True):
        if revision is None:self.geometry_revision+=1;revision=self.geometry_revision
        rect=dict(x=0.,y=0.,width=500.,height=500.)
        self.metadata(dict(type='geometry',revision=revision,viewport=rect,candidates=[rect] if safe else [],exclusions=[]))
    def withdraw(self,intent,previous=None,nonce=None):
        self.send(dict(type='withdraw_intent',connection_nonce=self.nonce if nonce is None else nonce,intent=intent,previous_token=previous))
    def resume(self,intent,nonce=None):
        self.send(dict(type='resume_withdrawal',connection_nonce=self.nonce if nonce is None else nonce,intent=intent))
    def resumed(self,intent):
        reply=self.until('withdrawal_resumed',lambda r:r['intent']==intent and r['connection_nonce']==self.nonce)
        self.epoch=reply['admission_epoch'];return reply
    def ready(self,intent):
        return self.until('withdrawal_ready',lambda r:r['intent']==intent and r['connection_nonce']==self.nonce)
    def retire(self,token,serial=1):
        self.send(dict(type='retired',token=token,presentation_serial=serial))
        return self.until('retirement_accepted',lambda r:r['token']==token)

class WithdrawalContracts(legacy.DaemonContracts):
    def modern(self,name,*,work_pose=False,local_calm_idle=False):
        peer=ModernPeer(self.path,name,work_pose=work_pose,local_calm_idle=local_calm_idle);self.peers.append(peer);return peer

    def test_incomplete_hello_expires_without_retiring_an_idle_registered_host(self):
        owner = self.modern("quiet-owner")
        owner.activate()
        token = owner.acquire()
        owner.send(dict(type="presented", token=token))
        owner.pending.clear()
        with socket.socket(socket.AF_UNIX) as idle, socket.socket(socket.AF_UNIX) as partial:
            for peer in [idle, partial]:
                peer.settimeout(8)
                peer.connect(str(self.path))
            partial.sendall(b"\x00\x00")
            # Completing only the length header cannot extend the handshake.
            time.sleep(2)
            partial.sendall(b"\x00\x40{")
            started = time.monotonic()
            self.assertEqual(idle.recv(1), b"")
            self.assertGreater(time.monotonic() - started, 1)
            partial.settimeout(1)
            self.assertEqual(partial.recv(1), b"")
        owner.send(dict(type="resync"))
        owner.until("snapshot", lambda r: r.get("token") == token)
        self.assertEqual(self.journal()["possible_body"], token)
        another = self.modern("after-timeout")
        another.activate()
        self.assertEqual(another.boot, owner.boot)
        owner.withdraw(1, token)
        self.assertEqual(owner.until("revoke")["token"], token)
        owner.retire(token)
        owner.ready(1)

    def test_voice_extension_is_not_a_resync_on_a_host_connection(self):
        host = self.modern("ordinary-host")
        host.activate()
        host.pending.clear()
        for body in [
            dict(type="voice_text_unavailable", request_id=1, reason="not_retained"),
            dict(type="eva_hello_dialogue", clock="linux_boottime_ns_v1", dialogue_version=3),
        ]:
            host.send(body)
            failure = host.until("operation_error")
            self.assertEqual(failure["operation"], "invalid_request")
        host.pending.clear()
        host.send(dict(type="resync"))
        host.until("snapshot")

    def test_switching_skin_exits_night_on_all_hosts_and_preserves_quiet(self):
        owner = self.modern("appearance-owner", work_pose=True, local_calm_idle=True)
        owner.activate()
        token = owner.acquire()
        owner.send(dict(type="presented", token=token))
        older = self.peer("appearance-older")
        owner.send(dict(type="comfort", quiet=True, night=True))
        for host in [owner, older]:
            host.until("comfort", lambda r: r["night"] and r["quiet"])
            host.until("appearance", lambda r: r["skin"] == "night")
        owner.send(dict(type="appearance", skin="fox", motion="full"))
        for host in [owner, older, self.peer("appearance-join")]:
            host.until("comfort", lambda r: not r["night"] and r["quiet"])
            host.until("appearance", lambda r: r["skin"] == "fox" and r["motion"] == "full")
        owner.send(dict(type="resync"))
        owner.until("snapshot", lambda r: r.get("token") == token)

    def test_local_calm_idle_requires_negotiated_current_owner_and_keeps_work_and_input(self):
        owner = self.modern("local-owner", work_pose=True, local_calm_idle=True)
        owner.activate()
        token = owner.acquire()
        owner.send(dict(type="presented", token=token))
        owner.send(dict(type="appearance", skin="cat", motion="calm"))
        # A newly granted body plays its 900 ms transfer (LookAt, Sit,
        # Walk, Sit). A queued pre-grant Idle is not the settled pose.
        time.sleep(1)
        self.assertEqual(owner.reply_pose(), "idle")
        # The scheduler's ordinary Calm candidate interval is eight seconds.
        # Neither closing nor reopening ambient eyes should arrive over IPC.
        owner.pending.clear()
        deadline = time.monotonic() + 8.3
        while time.monotonic() < deadline:
            try:
                reply = owner.read(deadline)
            except socket.timeout:
                break
            self.assertNotIn(reply["type"], ("error", "rejected"))
            if reply["type"] == "snapshot":
                self.assertEqual(reply["pose"], "idle")
                self.assertEqual(reply["token"], token)
        owner.metadata(dict(type="input", active=True, selecting=False))
        owner.pose("retreat")
        owner.metadata(dict(type="input", active=False, selecting=False))
        owner.pose("idle")
        context = dict(host_id="local-owner", pane_id="p", project_id=None, task_id="work", revision=1)
        owner.metadata(dict(type="context_observed", context=context))
        for revision, status, pose in [(1, "running", "look_at"), (2, "failed", "guard_failure")]:
            owner.task("work", revision, status)
            reply = owner.pose(pose)
            self.assertEqual(reply["work_pose"], dict(context=context, status=status))

        # A capable spectator cannot enable local idle for an older resident.
        older = self.modern("older-owner")
        older.activate()
        owner.withdraw(1, token)
        owner.until("revoke")
        owner.retire(token)
        owner.ready(1)
        old_token = older.acquire()
        older.send(dict(type="presented", token=old_token))
        older.send(dict(type="appearance", skin="cat", motion="calm"))
        # Exclude the Sit at the end of the transfer itself. The next
        # gesture must arrive with the legacy owner's own active token.
        time.sleep(1)
        older.reply_pose()
        older.until("snapshot", lambda r: r["token"] == old_token
                    and r["pose"] in ("blink", "sit"), timeout=10)

    def test_work_pose_is_scoped_and_refreshes_when_the_pose_key_stays_the_same(self):
        owner = self.modern("owner", work_pose=True)
        owner.activate()
        token = owner.acquire()
        owner.send(dict(type="presented", token=token))
        spectator = self.modern("spectator", work_pose=True)
        spectator.activate()
        legacy_window = self.peer("older")
        context = dict(host_id="owner", pane_id="pane-a", project_id="p",
                       task_id="build-a", revision=1)
        owner.metadata(dict(type="context_observed", context=context))

        def expect(status, pose, current):
            reply = owner.until("snapshot", lambda r: r.get("work_pose") == {
                "status": status, "context": current,
            })
            self.assertEqual(reply["token"], token)
            self.assertEqual(reply["pose"], pose)

        owner.task("build-a", 1, "running")
        expect("running", "look_at", context)
        for peer in (spectator, legacy_window):
            peer.send(dict(type="resync"))
            snapshot = peer.pose("look_at")
            self.assertNotIn("work_pose", snapshot)
            self.assertNotIn("build-a", json.dumps(snapshot))
        owner.task("build-a", 2, "needs_review")
        expect("needs_review", "look_at", context)
        owner.task("build-a", 1, "succeeded")
        self.error(owner, "stale_task")
        owner.metadata(dict(type="input", active=True, selecting=False))
        self.assertNotIn("work_pose", owner.pose("retreat"))
        owner.metadata(dict(type="input", active=False, selecting=False))
        expect("needs_review", "look_at", context)
        owner.task("build-a", 3, "failed")
        expect("failed", "guard_failure", context)

        # Same numeric revision in a different pane is still a new scope.
        other = dict(context, pane_id="pane-b", task_id="build-b")
        owner.pending.clear()
        owner.metadata(dict(type="context_observed", context=other))
        owner.send(dict(type="resync"))
        self.assertNotIn("work_pose", owner.until("snapshot"))
        owner.task("build-b", 1, "failed")
        expect("failed", "guard_failure", other)
        owner.task("build-a", 4, "succeeded")
        owner.send(dict(type="resync"))
        expect("failed", "guard_failure", other)
        owner.task("build-b", 2, "succeeded")
        expect("succeeded", "celebrate_briefly", other)
        owner.pending.clear()
        owner.task("build-b", 3, "unknown")
        self.assertNotIn("work_pose", owner.until("snapshot"))
        owner.withdraw(1, token)
        owner.until("revoke")
        owner.retire(token)
        owner.ready(1)
        replacement = spectator.acquire()
        spectator.send(dict(type="resync"))
        self.assertNotIn("work_pose", spectator.until("snapshot", lambda r: r["token"] == replacement))

    def test_unnegotiated_owner_gets_the_original_snapshot_even_for_review(self):
        host = self.modern("older")
        host.activate()
        host.acquire()
        ctx = dict(host_id="older", pane_id="p", project_id=None, task_id="build", revision=1)
        host.metadata(dict(type="context_observed", context=ctx))
        host.task("build", 1, "needs_review")
        reply = host.pose("look_at")
        self.assertNotIn("work_pose", reply)

    def reconnect(self,name):
        deadline=time.monotonic()+3
        while True:
            try:return self.modern(name)
            except legacy.PeerRejected as error:
                if str(error)!='host_already_connected' or time.monotonic()>=deadline:raise
                time.sleep(.01)
    def journal(self):return json.loads((self.profile/'residence.json').read_text())
    def error(self,peer,reason):
        reply=peer.until('operation_error',lambda r:r['reason']==reason);self.assertEqual(reply['reason'],reason)
    def test_modern_resume_requires_proof_and_fresh_scoped_metadata(self):
        peer=self.modern('modern');peer.activate();token=peer.acquire();peer.withdraw(1,token)
        peer.resume(1);self.error(peer,'withdrawal_proof_pending')
        self.assertEqual(peer.until('revoke')['token'],token);self.assertEqual(self.journal()['possible_body'],token)
        peer.send(dict(type='retired',token=token,presentation_serial=0));self.error(peer,'invalid_retirement_proof')
        self.assertEqual(self.journal()['possible_body'],token)
        peer.retire(token);ready=peer.ready(1);self.assertEqual(ready['retired_token'],token)
        peer.resume(1);resumed=peer.resumed(1);self.assertEqual(resumed['retired_token'],token);self.assertEqual(peer.epoch,2)
        old=dict(type='geometry',revision=99999,viewport=dict(x=0.,y=0.,width=500.,height=500.),candidates=[],exclusions=[])
        peer.metadata(old,epoch=1);self.error(peer,'stale_host_admission')
        fresh=peer.acquire();self.assertGreater(fresh['epoch'],token['epoch'])
        for field in ['host_id','incarnation','surface_id','companion_id']:self.assertEqual(fresh[field],token[field])
        peer.retire(token,33);self.assertEqual(self.journal()['possible_body'],fresh)
        OBSERVATIONS.append(dict(case='scoped_resume',old_token=token,new_token=fresh,old_metadata_rejected=True,old_retirement_did_not_clear_current=True))
    def test_new_connection_rejects_old_cancel_and_metadata_nonce(self):
        peer=self.modern('reconnect');peer.activate();old=peer.acquire();peer.withdraw(1,old)
        peer.until('revoke');peer.retire(old);peer.ready(1);nonce=peer.nonce;peer.close()
        peer=self.reconnect('reconnect');self.assertNotEqual(peer.nonce,nonce)
        peer.withdraw(2,old);peer.until('revoke');peer.retire(old,2);peer.ready(2)
        peer.resume(1,nonce);self.error(peer,'stale_host_connection')
        peer.metadata(dict(type='focus',focused=True),nonce=nonce,epoch=1);self.error(peer,'stale_host_admission')
        peer.resume(2);peer.resumed(2);fresh=peer.acquire()
        self.assertEqual(fresh['host_id'],old['host_id']);self.assertGreater(fresh['epoch'],old['epoch'])
        OBSERVATIONS.append(dict(case='connection_nonce',same_host=True,old_nonce_rejected=True,old_token=old,new_token=fresh))
    def test_duplicate_resume_preserves_geometry_and_old_cancel_cannot_cancel_new_intent(self):
        peer=self.modern('intents');peer.activate();peer.withdraw(1);peer.ready(1);peer.resume(1);peer.resumed(1)
        peer.geometry();epoch=peer.epoch;peer.resume(1);peer.resumed(1);self.assertEqual(peer.epoch,epoch)
        peer.send(dict(type='recall'));prepare=peer.until('prepare');peer.send(dict(type='prepared',epoch=prepare['epoch']));token=peer.until('grant')['token']
        peer.withdraw(2,token);peer.until('revoke');before=self.journal()['revision']
        peer.withdraw(2,token);peer.resume(1);self.error(peer,'stale_withdrawal_intent')
        self.assertEqual(self.journal()['possible_body'],token);self.assertEqual(self.journal()['revision'],before)
        peer.retire(token);peer.ready(2);peer.resume(2);peer.resumed(2);self.assertGreater(peer.epoch,epoch)
        OBSERVATIONS.append(dict(case='intent_order',duplicate_resume_kept_geometry=True,old_cancel_rejected=True,token=token))
    def test_cache_compaction_and_daemon_restart_preserve_old_token_obligation(self):
        peer=self.modern('compacted');peer.activate();old=peer.acquire();peer.withdraw(1,old);peer.until('revoke');peer.retire(old);peer.ready(1)
        old_boot=peer.boot;peer.close()
        for index in range(70):
            other=self.peer('history-'+str(index));token=other.acquire();other.send(dict(type='withdraw'));other.until('revoke')
            other.send(dict(type='retired',token=token,presentation_serial=index+2));other.until('retirement_accepted',lambda r:r['token']==token);other.until('withdrawal_accepted');other.close()
        before=self.journal();self.assertEqual(len(before['retired_tokens']),64);self.assertNotIn(old,before['retired_tokens'])
        self.stop();self.start();peer=self.reconnect('compacted');self.assertNotEqual(peer.boot,old_boot)
        peer.withdraw(1,old);self.assertEqual(peer.until('revoke')['token'],old);peer.retire(old,1000)
        self.assertEqual(peer.ready(1)['retired_token'],old);peer.resume(1);self.assertEqual(peer.resumed(1)['retired_token'],old)
        fresh=peer.acquire();self.assertEqual(fresh['host_id'],old['host_id']);self.assertGreater(fresh['epoch'],before['epoch'])
        OBSERVATIONS.append(dict(case='compaction_restart',old_token=old,new_token=fresh,retained_exact_tokens=64,old_exact_entry_compacted=True,durable_retirement_watermark=before['retired_tokens'][-1]['epoch'],declared_fixture_serial=1000,native_proof_claimed=False))

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',type=Path,required=True);parser.add_argument('--report',type=Path,required=True);args=parser.parse_args()
    if os.environ.get('XDG_SESSION_ID')!=legacy.SESSION:parser.error('launch with XDG_SESSION_ID='+legacy.SESSION)
    legacy.BINARY=args.binary.resolve(strict=True)
    result=unittest.main(argv=[__file__],verbosity=2,exit=False).result
    report=dict(schema=1,scope=__doc__,passed=result.wasSuccessful(),tests=result.testsRun,binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest(),observations=OBSERVATIONS)
    args.report.write_text(json.dumps(report,indent=2)+'\n');raise SystemExit(0 if report['passed'] else 1)
