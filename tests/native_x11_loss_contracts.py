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

    def observer(self, nonce='a'):
        peer = DesktopPeer(self.path, f'jwm-desktop-x11-loss-v1-{os.getpid()}')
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

    def binding(self, offer, generation):
        return dict(version='v1', token=offer['token'], session_id=ipc.SESSION,
                    binding_id='fixture-binding', observer_generation=generation,
                    server_generation='fixture-x-server', root_xid=1, window_xid=offer['window_xid'],
                    window_generation=99, owner_pid=offer['owner_pid'],
                    owner_start_ticks=offer['owner_start_ticks'], route_generation=5,
                    enrollment_serial=7)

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
