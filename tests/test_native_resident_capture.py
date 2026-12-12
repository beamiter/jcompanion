"""Regression checks for cross-window pixel attribution and retirement evidence."""

import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock

from check_native_handoff import check_png, check_timeline
from native_eva_calm import check_eyes
from native_windows import NativeSession, sha
from PIL import Image


class ResidentCaptureTests(unittest.TestCase):
    def test_movement_invalidates_the_capture_instead_of_reassigning_old_pixels(self):
        before = (20, 40, 1400, 1000)
        after = (1450, 40, 1400, 1000)
        for observations in [[after], [before, after]]:
            with (
                self.subTest(observations=observations),
                tempfile.TemporaryDirectory() as root,
            ):
                session = NativeSession.__new__(NativeSession)
                session.windows = {"frost": "42"}
                session.fixed_windows = {"frost": before}
                session.window_geometry = Mock(side_effect=observations)
                session.root = Path(root)
                session.samples = []
                session.command = lambda *args: Image.new("RGB", (32, 32)).save(
                    args[-1]
                )
                with self.assertRaisesRegex(AssertionError, "moved"):
                    session.capture("frozen-frost")
                self.assertFalse(session.samples)

    def test_two_eyes_reopen_without_moving_the_body(self):
        original = Image.new("RGB", (80, 50))
        blink = original.copy()
        for x in (24, 45):
            blink.paste("white", (x, 20, x + 5, 24))
        self.assertEqual(check_eyes(original, blink, original), (24, 20, 50, 24))
        for tamper in [(55, 18, 59, 23), (24, 40, 29, 41), (19, 20, 35, 24)]:
            moved = blink.copy()
            moved.paste("white", tamper)
            with (
                self.subTest(tamper=tamper),
                self.assertRaisesRegex(AssertionError, "regions"),
            ):
                check_eyes(original, moved, original)
        with self.assertRaisesRegex(AssertionError, "return"):
            check_eyes(original, blink, blink)
        with self.assertRaisesRegex(AssertionError, "no change"):
            check_eyes(original, original, original)

    def test_archived_pixels_and_hash_are_both_verified(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "frame.png"
            Image.new("RGB", (6, 5), (120, 200, 180)).save(path)
            sample = {
                "screenshot": path.name,
                "sha256": sha(path),
                "window_geometries": {
                    "ember": {"x": 0, "y": 0, "width": 6, "height": 5}
                },
                "palette_pixels": {"ember": 30},
                "visible_body_windows": ["ember"],
            }
            check_png(path.parent, sample, {})
            with self.assertRaisesRegex(ValueError, "ink counts"):
                check_png(path.parent, dict(sample, palette_pixels={"ember": 21}), {})
            Image.new("RGB", (6, 5)).save(path)
            with self.assertRaisesRegex(ValueError, "changed"):
                check_png(path.parent, sample, {})

    def test_settled_visits_need_the_same_frozen_owner_and_matching_window(self):
        route = ["anvil", "forge", "ember", "frost", "aether", "anvil"]
        tokens = [
            {"host_id": app + "-1", "epoch": i + 1, "boot_id": "b", "companion_id": "e"}
            for i, app in enumerate(route)
        ]
        samples = [
            {
                "label": "daemon-absent",
                "visible_body_windows": [],
                "journal": None,
                "elapsed_ms": 1,
            }
        ]
        for i, token in enumerate(tokens):
            state = {
                "phase": "active",
                "possible_body": token,
                "retired_tokens": tokens[:i],
            }
            samples.append(
                {
                    "label": "waiting-" + route[i],
                    "visible_body_windows": [route[i]],
                    "journal": state,
                    "elapsed_ms": len(samples) + 1,
                }
            )
            if i == 0:
                samples.append(
                    {
                        "label": "frozen-anvil",
                        "visible_body_windows": ["anvil"],
                        "journal": dict(state, phase="awaiting_removal_proof"),
                        "elapsed_ms": 3,
                    }
                )
        report = {"tokens": tokens, "visiting_order": route, "samples": samples}
        self.assertEqual(
            check_timeline(report), {"settled": [1, 3, 4, 5, 6, 7], "held": [2]}
        )
        samples[2]["visible_body_windows"] = ["forge"]
        with self.assertRaisesRegex(ValueError, "frozen"):
            check_timeline(report)
        samples[2]["visible_body_windows"] = ["anvil"]
        samples[-1]["visible_body_windows"] = []
        with self.assertRaisesRegex(ValueError, "settled"):
            check_timeline(report)

    def test_transfer_requires_exact_retirement_fresh_epoch_and_expected_boot(self):
        previous = {
            "host_id": "one",
            "companion_id": "same",
            "epoch": 3,
            "boot_id": "boot",
        }
        current = dict(previous, host_id="two", epoch=4)
        valid = {"possible_body": current, "retired_tokens": [previous]}
        NativeSession.verify_transfer(valid, previous)
        for change in [
            {"epoch": 3},
            {"epoch": 1},
            {"boot_id": "unexpected"},
            {"companion_id": "other"},
        ]:
            with self.subTest(change=change), self.assertRaises(AssertionError):
                NativeSession.verify_transfer(
                    dict(valid, possible_body=dict(current, **change)), previous
                )
        with self.assertRaises(AssertionError):
            NativeSession.verify_transfer(
                dict(valid, retired_tokens=[dict(previous, host_id="wrong")]), previous
            )
        with self.assertRaises(AssertionError):
            NativeSession.verify_transfer(valid, previous, restarted=True)
        NativeSession.verify_transfer(
            dict(valid, possible_body=dict(current, boot_id="new")),
            previous,
            restarted=True,
        )


if __name__ == "__main__":
    unittest.main()
