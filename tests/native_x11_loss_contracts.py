#!/usr/bin/env python3
"""Real coordinator IPC with synthetic desktop receipts. Opens no X display."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import time
import unittest

from history_contracts import DesktopPeer, HistoryPeer
import ipc_contracts as ipc


FEATURES = ['withdrawal_resume_v1', 'dialogue_history_v1', 'voice_text_v1',
            'cognition_notice_v1', 'cognition_proposal_v1', 'x11_loss_v1']
OWNER_DIAGNOSTICS = FEATURES + ['owner_diagnostics_v1']


def proc_start_ticks():
    return int(Path('/proc/self/stat').read_text().rsplit(') ', 1)[1].split()[19])


class NativeLossContracts(ipc.DaemonContracts):
    def start(self):
        self.env.update(EVA_COMPANION_X11_LOSS='1', EVA_COMPANION_DESKTOP_EXE=os.path.realpath(sys.executable))
        super().start()

    def journal(self, accept=lambda _: True):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            state = json.loads((self.profile / 'residence.json').read_text())
            if accept(state):
                return state
            time.sleep(.01)
        self.fail('the durable journal did not reach the expected state')

    def observer(self, nonce='a', version=1):
        peer = DesktopPeer(self.path, f'jwm-desktop-x11-loss-v{version}-{os.getpid()}')
        self.peers.append(peer)
        self.assertIsNone(peer.until('x11_loss_retain')['binding_id'])
        peer.lock(False)
        generation = f'{os.getpid()}:{proc_start_ticks()}:{nonce * 32}'
        peer.send(dict(type='x11_loss_observer', observer_generation=generation))
        retained = peer.until('x11_loss_retain')['binding_id']
        return peer, generation, retained

    def test_legacy_desktop_continues_lock_and_resume_without_extension_offer(self):
        for source in (f'jwm-desktop-{os.getpid()}', f'jwm-desktop-x11-loss-v1-{os.getpid() + 1}'):
            peer = DesktopPeer(self.path, source)
            self.peers.append(peer)
            peer.lock(False)
            self.journal(lambda state: state['desktop_known'] and not state['locked'])
            with self.assertRaises(TimeoutError):
                peer.read(time.monotonic() + .05)
            peer.send(dict(type='resume'))
            peer.lock(True)
            self.journal(lambda state: state['desktop_known'] and state['locked'])
            peer.close()
            self.journal(lambda state: not state['desktop_known'])

    def prepare(self, observer):
        owner = HistoryPeer(self.path, 'native-host', FEATURES)
        self.peers.append(owner)
        self.assertEqual(owner.features, FEATURES)
        owner.send(dict(type='x11_loss_claim', window_xid=144))
        rect = dict(x=0.0, y=0.0, width=500.0, height=500.0)
        owner.send(dict(type='host_metadata', connection_nonce=owner.nonce, admission_epoch=owner.epoch,
                        metadata=dict(type='geometry', revision=1, viewport=rect,
                                      candidates=[rect], exclusions=[])))
        owner.send(dict(type='recall'))
        epoch = owner.until('prepare')['epoch']
        offer = observer.until('x11_loss_enroll')['offer']
        self.assertEqual((offer['window_xid'], offer['owner_pid'], offer['owner_start_ticks']),
                         (144, os.getpid(), proc_start_ticks()))
        self.assertEqual(offer['token']['epoch'], epoch)
        owner.send(dict(type='prepared', epoch=epoch))
        return owner, offer

    def test_new_kernel_retires_exact_bound_grant_after_reused_login(self):
        observer, generation, _ = self.observer()
        owner, offer = self.prepare(observer)
        observer.send(dict(type='x11_loss_enrollment', challenge=offer['challenge'],
                           binding=self.binding(offer, generation)))
        token = owner.until('grant')['token']
        checkpoint = self.journal()
        self.assertEqual(checkpoint['possible_body'], token)
        self.assertEqual(checkpoint['x11_loss_binding']['token'], token)
        version, machine, current_kernel, instance = token['boot_id'].split(':')
        self.assertEqual(version, 'kb1')
        self.assertTrue(all(len(tag) == 32 for tag in (machine, current_kernel, instance)))

        self.stop()
        observer.close()
        owner.close()
        previous_kernel = ('0' if current_kernel[0] != '0' else '1') + current_kernel[1:]
        previous_boot = f'{version}:{machine}:{previous_kernel}:{instance}'
        previous_token = dict(token, boot_id=previous_boot)
        checkpoint['boot_id'] = previous_boot
        checkpoint['possible_body'] = previous_token
        checkpoint['x11_loss_binding']['token'] = previous_token
        (self.profile / 'residence.json').write_text(json.dumps(checkpoint))
        self.start()

        # The socket can accept connections while the previous journal
        # is still on disk. Wait for the new boot's first checkpoint.
        recovered = self.journal(lambda state: state['boot_id'] != previous_boot)
        self.assertEqual(recovered['phase'], 'suppressed')
        self.assertEqual(recovered['session_id'], checkpoint['session_id'])
        self.assertEqual(recovered['companion_id'], checkpoint['companion_id'])
        self.assertEqual(recovered['retired_tokens'], [previous_token])
        self.assertIsNone(recovered['possible_body'])
        self.assertNotIn('x11_loss_binding', recovered)
        self.assertFalse(recovered['desktop_known'])

        observer, generation, _ = self.observer('b')
        owner, offer = self.prepare(observer)
        observer.send(dict(type='x11_loss_enrollment', challenge=offer['challenge'],
                           binding=self.binding(offer, generation)))
        replacement = owner.until('grant')['token']
        self.assertGreater(replacement['epoch'], token['epoch'])
        fresh = self.journal()
        self.assertEqual(fresh['possible_body'], replacement)
        parts = replacement['boot_id'].split(':')
        self.assertEqual(parts[:3], [version, machine, current_kernel])
        self.assertNotEqual(parts[3], instance)

    def binding(self, offer, generation):
        return dict(version='v1', token=offer['token'], session_id=ipc.SESSION,
                    binding_id='fixture-binding', observer_generation=generation,
                    server_generation='fixture-x-server', root_xid=1, window_xid=offer['window_xid'],
                    window_generation=99, owner_pid=offer['owner_pid'],
                    owner_start_ticks=offer['owner_start_ticks'], route_generation=5,
                    enrollment_serial=7)

    def diagnostic_host(self, name, features=OWNER_DIAGNOSTICS):
        peer = HistoryPeer(self.path, name, features)
        self.peers.append(peer)
        self.assertEqual(peer.features, features)
        rect = dict(x=0.0, y=0.0, width=500.0, height=500.0)
        peer.send(dict(type='host_metadata', connection_nonce=peer.nonce, admission_epoch=peer.epoch,
                       metadata=dict(type='geometry', revision=1, viewport=rect,
                                     candidates=[rect], exclusions=[])))
        return peer

    def owner_waiting_for_release(self, observer_version):
        observer, generation, _ = self.observer(version=observer_version)
        owner, offer = self.prepare(observer)
        binding = self.binding(offer, generation)
        observer.send(dict(type='x11_loss_enrollment', challenge=offer['challenge'], binding=binding))
        token = owner.until('grant')['token']
        owner.send(dict(type='presented', token=token))
        self.journal(lambda state: state['phase'] == 'active')
        waiter = self.diagnostic_host('waiting-host')
        with self.assertRaises(TimeoutError):
            waiter.until('owner_diagnostics', timeout=.1)
        waiter.send(dict(type='recall'))
        waiter.send(dict(type='prepared', epoch=waiter.until('prepare')['epoch']))
        self.assertEqual(owner.until('revoke')['token'], token)
        waiting = waiter.until('owner_diagnostics', lambda row: row['wait'] == 'awaiting_release')
        self.assertEqual(waiting['revision'], 1)
        self.assertEqual(set(waiting), {'type', 'revision', 'wait', 'can_locate'})
        return observer, owner, waiter, binding, waiting

    def test_owner_diagnostics_keep_legacy_observer_and_report_a_disconnected_owner(self):
        observer, owner, waiter, binding, waiting = self.owner_waiting_for_release(observer_version=1)
        self.assertFalse(waiting['can_locate'])
        waiter.send(dict(type='locate_previous_owner', revision=waiting['revision']))
        self.assertEqual(waiter.until('owner_location_result')['location'], None)
        with self.assertRaises(TimeoutError):
            observer.until('x11_locate_previous_owner', timeout=.1)
        owner.close()
        disconnected = waiter.until('owner_diagnostics', lambda row: row['wait'] == 'disconnected')
        self.assertGreater(disconnected['revision'], waiting['revision'])
        self.assertFalse(disconnected['can_locate'])
        self.assertEqual(self.journal()['possible_body'], binding['token'])
        legacy = self.diagnostic_host('legacy-host', FEATURES)
        with self.assertRaises(TimeoutError):
            legacy.until('owner_diagnostics', timeout=.1)
        legacy.send(dict(type='locate_previous_owner', revision=disconnected['revision']))
        legacy.until('operation_error', lambda row: row['reason'] == 'owner_diagnostics_not_negotiated')

    def test_owner_lookup_is_coarse_single_request_and_discarded_at_lock(self):
        observer, owner, waiter, binding, waiting = self.owner_waiting_for_release(observer_version=2)
        owner.close()
        waiting = waiter.until('owner_diagnostics', lambda row: row['wait'] == 'disconnected')
        self.assertTrue(waiting['can_locate'])
        revision = waiting['revision']
        waiter.send(dict(type='locate_previous_owner', revision=revision - 1))
        self.assertIsNone(waiter.until('owner_location_result')['location'])
        waiter.send(dict(type='locate_previous_owner', revision=revision))
        request = observer.until('x11_locate_previous_owner')
        self.assertEqual(set(request), {'type', 'request_id', 'binding_id'})
        self.assertEqual(request['binding_id'], binding['binding_id'])
        waiter.send(dict(type='locate_previous_owner', revision=revision))

        contender = self.diagnostic_host('second-waiter')
        contender_revision = contender.until('owner_diagnostics', lambda r: r['can_locate'])['revision']
        contender.send(dict(type='locate_previous_owner', revision=contender_revision))
        self.assertIsNone(contender.until('owner_location_result')['location'])
        location = dict(workspaces=[1, 3], output='DP-1')
        response = dict(type='x11_previous_owner_located', request_id=request['request_id'],
                        binding_id=request['binding_id'], location=location)
        contender.send(response)
        contender.until('operation_error', lambda row: row['reason'] == 'desktop_observer_required')
        observer.send(dict(response, request_id='different-request'))
        observer.send(dict(response, binding_id='different-binding'))
        with self.assertRaises(TimeoutError):
            waiter.until('owner_location_result', timeout=.1)
        observer.send(response)
        self.assertEqual(waiter.until('owner_location_result'),
                         dict(type='owner_location_result', revision=revision, location=location))
        self.assertEqual(self.journal()['possible_body'], binding['token'])

        waiter.send(dict(type='locate_previous_owner', revision=revision))
        expiring = observer.until('x11_locate_previous_owner')
        self.assertNotEqual(expiring['request_id'], request['request_id'])
        observer.lock(True)
        clear = waiter.until('owner_diagnostics', lambda row: row['wait'] is None)
        self.assertGreater(clear['revision'], revision)
        self.assertFalse(clear['can_locate'])
        self.assertIsNone(waiter.until('owner_location_result')['location'])
        observer.send(dict(response, request_id=expiring['request_id']))
        observer.lock(False)
        resumed = waiter.until('owner_diagnostics', lambda row: row['wait'] is not None)
        self.assertGreater(resumed['revision'], clear['revision'])
        with self.assertRaises(TimeoutError):
            waiter.until('owner_location_result', timeout=.1)
        self.assertEqual(self.journal()['possible_body'], binding['token'])

        waiter.send(dict(type='locate_previous_owner', revision=resumed['revision']))
        expired = observer.until('x11_locate_previous_owner')
        self.assertNotEqual(expired['request_id'], expiring['request_id'])
        self.assertEqual(waiter.until('owner_location_result'),
                         dict(type='owner_location_result', revision=resumed['revision'], location=None))
        self.assertEqual(self.journal()['possible_body'], binding['token'])
        observer.send(dict(type='x11_loss_confirmation', receipt=dict(
            binding=binding, destroy_serial=8, purge_serial=9, frame_serial=10,
            submitted_sbc=11, completed_sbc=11)))
        released = waiter.until('owner_diagnostics', lambda row: row['wait'] is None)
        self.assertGreater(released['revision'], resumed['revision'])
        self.assertFalse(released['can_locate'])
        self.assertIn(binding['token'], self.journal()['retired_tokens'])

    def test_exact_binding_and_old_observer_reconcile_after_daemon_restart(self):
        observer, generation, retained = self.observer()
        self.assertIsNone(retained)
        owner, offer = self.prepare(observer)
        binding = self.binding(offer, generation)
        owner.send(dict(type='x11_loss_enrollment', challenge=offer['challenge'], binding=binding))
        owner.until('operation_error', lambda row: row['reason'] == 'desktop_observer_required')
        state = self.journal()
        self.assertEqual(state['phase'], 'preparing')
        self.assertIsNone(state['possible_body'])
        wrong = dict(binding, owner_start_ticks=binding['owner_start_ticks'] + 1)
        observer.send(dict(type='x11_loss_enrollment', challenge=offer['challenge'], binding=wrong))
        observer.until('operation_error', lambda row: row['reason'] == 'native_x11_loss_enrollment_stale_or_mismatched')
        observer.send(dict(type='x11_loss_enrollment', challenge=offer['challenge'], binding=binding))
        token = owner.until('grant')['token']
        self.assertEqual(token, binding['token'])
        self.assertEqual(self.journal()['x11_loss_binding'], binding)
        owner.send(dict(type='presented', token=token))
        self.journal(lambda state: state['phase'] == 'active')
        receipt = dict(binding=binding, destroy_serial=8, purge_serial=9, frame_serial=10,
                       submitted_sbc=11, completed_sbc=11)
        observer.send(dict(type='x11_loss_confirmation', receipt=receipt))
        self.assertEqual(self.journal()['possible_body'], token)
        owner.close()
        self.journal(lambda state: state['phase'] == 'recovery_blocked')

        self.stop()
        self.start()
        new_observer, _, retained = self.observer('b')
        self.assertIsNone(retained)
        new_observer.send(dict(type='x11_loss_confirmation', receipt=receipt))
        self.assertEqual(self.journal()['possible_body'], token)
        new_observer.close()
        self.journal(lambda state: not state['desktop_known'])
        resumed, _, retained = self.observer()
        self.assertEqual(retained, binding['binding_id'])
        self.assertNotEqual(resumed.boot, token['boot_id'])
        self.assertEqual(self.journal()['x11_loss_binding'], binding)
        resumed.send(dict(type='x11_loss_confirmation', receipt=receipt))
        resumed.until('x11_loss_disarm', lambda row: row['binding_id'] == binding['binding_id'])
        retired = self.journal(lambda state: state['possible_body'] is None)
        self.assertEqual(retired['retired_tokens'], [token])
        self.assertEqual(retired['last_x11_loss_receipt'], receipt)
        resumed.send(dict(type='x11_loss_confirmation', receipt=receipt))
        resumed.until('x11_loss_disarm', lambda row: row['binding_id'] == binding['binding_id'])
        self.assertEqual(self.journal()['retired_tokens'], [token])

    def test_unavailable_native_fence_leaves_unknown_body_blocked(self):
        observer, generation, _ = self.observer()
        owner, offer = self.prepare(observer)
        observer.send(dict(type='x11_loss_enrollment', challenge=offer['challenge'], binding=None))
        token = owner.until('grant')['token']
        self.assertNotIn('x11_loss_binding', self.journal())
        owner.close()
        self.journal(lambda state: state['phase'] == 'recovery_blocked')
        binding = self.binding(offer, generation)
        observer.send(dict(type='x11_loss_confirmation', receipt=dict(
            binding=binding, destroy_serial=8, purge_serial=9, frame_serial=10,
            submitted_sbc=11, completed_sbc=11)))
        observer.send(dict(type='session_lock', locked=True))
        state = self.journal(lambda state: state['locked'])
        self.assertEqual(state['possible_body'], token)
        self.assertEqual(state['retired_tokens'], [])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--expected-sha256', required=True)
    args = parser.parse_args()
    ipc.BINARY = args.binary.resolve(strict=True)
    if hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest() != args.expected_sha256:
        parser.error('daemon does not match the expected executable hash')
    tests = unittest.TestSuite(NativeLossContracts(name) for name in NativeLossContracts.__dict__ if name.startswith('test_'))
    return int(not unittest.TextTestRunner(verbosity=2).run(tests).wasSuccessful())


if __name__ == '__main__':
    raise SystemExit(main())
