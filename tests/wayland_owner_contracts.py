#!/usr/bin/env python3
"""Native owner-location broker IPC with a synthetic trusted Wayland desktop. No display."""

import argparse
import hashlib
import os
from pathlib import Path
import sys
import time
import unittest

from history_contracts import DesktopPeer
import ipc_contracts as ipc
from native_x11_loss_contracts import FEATURES, NativeLossContracts, proc_start_ticks


WAIT_FEATURES = FEATURES[:-1] + ["owner_diagnostics_v1"]
WAYLAND_FEATURES = WAIT_FEATURES + ["wayland_owner_location_v1"]


class WaylandOwnerContracts(NativeLossContracts):
    def start(self):
        self.env["EVA_COMPANION_DESKTOP_EXE"] = os.path.realpath(sys.executable)
        ipc.DaemonContracts.start(self)

    def desktop(self, pid=None):
        peer = DesktopPeer(self.path, f"jwm-desktop-wayland-owner-v1-{pid or os.getpid()}")
        self.peers.append(peer)
        peer.lock(False)
        self.journal(lambda state: state["desktop_known"] and not state["locked"])
        return peer

    def grant(self):
        owner = self.diagnostic_host("wayland-native-owner", WAYLAND_FEATURES)
        owner.send(dict(type="recall"))
        owner.send(dict(type="prepared", epoch=owner.until("prepare")["epoch"]))
        return owner, owner.until("grant")["token"]

    def return_location(self, desktop, request, location):
        desktop.send(dict(type="wayland_previous_owner_located", request_id=request["request_id"],
                          binding_id=request["binding_id"], location=location))

    def expect_registration(self, desktop, owner, earliest):
        expect = desktop.until("wayland_owner_expect")
        register = owner.until("wayland_owner_register")
        self.assertEqual(set(register), {"type", "challenge", "expires_at_ns"})
        self.assertEqual(register["challenge"], expect["challenge"])
        self.assertEqual(register["expires_at_ns"], expect["expires_at_ns"])
        self.assertEqual((expect["uid"], expect["pid"], expect["start_ticks"]),
                         (os.geteuid(), os.getpid(), proc_start_ticks()))
        self.assertGreater(expect["expires_at_ns"], earliest)
        self.assertLessEqual(expect["expires_at_ns"], time.clock_gettime_ns(time.CLOCK_BOOTTIME) + 2_000_000_000)
        return expect

    def waiting(self, owner, token):
        waiter = self.diagnostic_host("wayland-waiter", WAIT_FEATURES)
        waiter.send(dict(type="recall"))
        waiter.send(dict(type="prepared", epoch=waiter.until("prepare")["epoch"]))
        owner.until("revoke", lambda row: row["token"] == token)
        wait = waiter.until("owner_diagnostics", lambda row: row["wait"] == "awaiting_release")
        return waiter, wait

    def test_exact_native_join_enables_only_the_wayland_locator_and_lock_clears_it(self):
        desktop = self.desktop()
        owner, token = self.grant()
        with self.assertRaises(TimeoutError):
            desktop.until("wayland_owner_expect", timeout=.1)
        earliest = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        owner.send(dict(type="presented", token=token))
        enrollment = self.expect_registration(desktop, owner, earliest)
        challenge = enrollment["challenge"]
        self.assertNotIn("x11_loss_binding", self.journal())
        owner.send(dict(type="wayland_owner_bound", challenge=challenge))
        owner.until("operation_error", lambda row: row["reason"] == "desktop_observer_required")
        desktop.send(dict(type="wayland_owner_bound", challenge="0" * 32))
        waiter, unbound = self.waiting(owner, token)
        self.assertFalse(unbound["can_locate"])
        desktop.send(dict(type="wayland_owner_bound", challenge=challenge))
        bound = waiter.until("owner_diagnostics", lambda row: row["can_locate"])
        self.assertGreater(bound["revision"], unbound["revision"])
        owner.close()
        waiting = waiter.until("owner_diagnostics", lambda row: row["wait"] == "disconnected")
        self.assertTrue(waiting["can_locate"])
        waiter.send(dict(type="locate_previous_owner", revision=waiting["revision"]))
        request = desktop.until("wayland_locate_previous_owner")
        self.assertEqual(set(request), {"type", "request_id", "binding_id"})
        self.assertEqual(request["binding_id"], challenge)
        coords = dict(workspaces=[2, 5], output="DP-1")
        desktop.send(dict(type="x11_previous_owner_located", request_id=request["request_id"],
                          binding_id=request["binding_id"], location=coords))
        with self.assertRaises(TimeoutError):
            waiter.until("owner_location_result", timeout=.1)
        self.return_location(desktop, request, coords)
        self.assertEqual(waiter.until("owner_location_result"),
                         dict(type="owner_location_result", revision=waiting["revision"], location=coords))
        self.assertEqual(self.journal()["possible_body"], token)

        waiter.send(dict(type="locate_previous_owner", revision=waiting["revision"]))
        invalidated = desktop.until("wayland_locate_previous_owner")
        desktop.lock(True)
        clear = waiter.until("owner_diagnostics", lambda row: row["wait"] is None)
        self.assertGreater(clear["revision"], waiting["revision"])
        self.assertIsNone(waiter.until("owner_location_result")["location"])
        self.return_location(desktop, invalidated, coords)
        desktop.lock(False)
        retained = waiter.until("owner_diagnostics", lambda row: row["wait"] == "disconnected")
        self.assertFalse(retained["can_locate"])
        with self.assertRaises(TimeoutError):
            desktop.until("wayland_owner_expect", timeout=.1)
        self.assertEqual(self.journal()["possible_body"], token)

    def test_replaced_desktop_requires_fresh_join_with_the_exact_retained_live_body(self):
        desktop = self.desktop()
        owner, token = self.grant()
        earliest = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        owner.send(dict(type="presented", token=token))
        original = self.expect_registration(desktop, owner, earliest)
        desktop.send(dict(type="wayland_owner_bound", challenge=original["challenge"]))
        waiter, bound = self.waiting(owner, token)
        self.assertTrue(bound["can_locate"])
        desktop.close()
        waiter.until("owner_diagnostics", lambda row: row["wait"] is None)
        earliest = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        replacement = self.desktop()
        fresh = self.expect_registration(replacement, owner, earliest)
        self.assertNotEqual(fresh["challenge"], original["challenge"])
        before = waiter.until("owner_diagnostics", lambda row: row["wait"] is not None)
        self.assertFalse(before["can_locate"])
        replacement.send(dict(type="wayland_owner_bound", challenge=original["challenge"]))
        with self.assertRaises(TimeoutError):
            waiter.until("owner_diagnostics", lambda row: row["can_locate"], timeout=.1)
        replacement.send(dict(type="wayland_owner_bound", challenge=fresh["challenge"]))
        located = waiter.until("owner_diagnostics", lambda row: row["can_locate"])
        self.assertGreater(located["revision"], before["revision"])
        self.assertEqual(self.journal()["possible_body"], token)

        owner.send(dict(type="retired", token=token, presentation_serial=1))
        owner.until("retirement_accepted", lambda row: row["token"] == token)
        released = self.journal(lambda state: token in state["retired_tokens"])
        if released["possible_body"] is None:
            waiter.send(dict(type="recall"))
            waiter.send(dict(type="prepared", epoch=waiter.until("prepare")["epoch"]))
        next_token = waiter.until("grant")["token"]
        self.assertNotEqual(next_token, token)
        waiter.until("owner_diagnostics", lambda row: row["wait"] is None)
        waiter.send(dict(type="presented", token=next_token))
        self.journal(lambda state: state["phase"] == "active" and state["possible_body"] == next_token)
        third = self.diagnostic_host("third-wayland-host", WAIT_FEATURES)
        third.send(dict(type="recall"))
        third.send(dict(type="prepared", epoch=third.until("prepare")["epoch"]))
        waiter.until("revoke", lambda row: row["token"] == next_token)
        successor = third.until("owner_diagnostics", lambda row: row["wait"] == "awaiting_release")
        self.assertFalse(successor["can_locate"])
        replacement.send(dict(type="wayland_owner_bound", challenge=fresh["challenge"]))
        third.send(dict(type="locate_previous_owner", revision=successor["revision"]))
        self.assertIsNone(third.until("owner_location_result")["location"])

    def test_mismatched_credential_marker_and_expired_challenge_stay_unavailable(self):
        wrong = self.desktop(pid=os.getpid() + 1)
        owner, token = self.grant()
        owner.send(dict(type="presented", token=token))
        with self.assertRaises(TimeoutError):
            wrong.until("wayland_owner_expect", timeout=.1)
        self.journal(lambda state: state["phase"] == "active")
        wrong.close()
        self.journal(lambda state: not state["desktop_known"])
        # The previous owner is still possible. Once genuinely presented in
        # the trusted desktop's session the daemon may associate that token.
        owner.send(dict(type="retired", token=token, presentation_serial=1))
        owner.until("retirement_accepted", lambda row: row["token"] == token)
        desktop = self.desktop()
        owner.send(dict(type="recall"))
        owner.send(dict(type="prepared", epoch=owner.until("prepare")["epoch"]))
        token = owner.until("grant")["token"]
        earliest = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        owner.send(dict(type="presented", token=token))
        offer = self.expect_registration(desktop, owner, earliest)
        remaining = offer["expires_at_ns"] - time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        time.sleep(max(0, remaining / 1_000_000_000) + .01)
        desktop.send(dict(type="wayland_owner_bound", challenge=offer["challenge"]))
        waiter, waiting = self.waiting(owner, token)
        self.assertFalse(waiting["can_locate"])
        waiter.send(dict(type="locate_previous_owner", revision=waiting["revision"]))
        self.assertIsNone(waiter.until("owner_location_result")["location"])
        with self.assertRaises(TimeoutError):
            desktop.until("wayland_owner_expect", timeout=.1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--expected-sha256", required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + ipc.SESSION)
    ipc.BINARY = args.binary.resolve(strict=True)
    if hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest() != args.expected_sha256:
        parser.error("daemon does not match the expected executable hash")
    suite = unittest.TestSuite(WaylandOwnerContracts(name) for name in WaylandOwnerContracts.__dict__ if name.startswith("test_"))
    raise SystemExit(not unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful())
