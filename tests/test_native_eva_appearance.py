"""Exercise the archived appearance journey without opening a display."""

import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from check_native_handoff import check
from native_eva_appearance import locations, scores
from native_windows import sha
from PIL import Image

ORDER = ["anvil", "forge", "ember", "frost", "aether"]
CAT = (99, 186, 155)
FOX = (201, 142, 95)


def trip(folder):
    """Use tiny fixed windows and 25-pixel swatches in place of native ink."""
    layout = {
        name: {"x": i * 40, "y": 0, "width": 40, "height": 40}
        for i, name in enumerate(ORDER)
    }
    captures = 0
    previous = None

    def sample(label, owner, epoch, color=CAT, frozen=False):
        nonlocal captures, previous
        captures += 1
        path = folder / f"{captures}.png"
        image = Image.new("RGB", (200, 40))
        journal = None
        if owner:
            x = layout[owner]["x"]
            image.paste(color, (x + 10, 10, x + 15, 15))
            token = {
                "host_id": owner + "-host",
                "companion_id": "eva",
                "surface_id": "body",
                "incarnation": 1,
                "boot_id": "boot",
                "epoch": epoch,
            }
            journal = {
                "phase": "awaiting_removal_proof" if frozen else "active",
                "possible_body": token,
                "retired_tokens": [previous] if previous else [],
            }
            previous = token
        image.save(path)
        cat = owner if color == CAT else None
        return {
            "label": label,
            "screenshot": path.name,
            "sha256": sha(path),
            "elapsed_ms": captures,
            "window_geometries": layout,
            "journal": journal,
            "palette_pixels": {k: 25 if k == cat else 0 for k in ORDER},
            "visible_body_windows": [cat] if cat else [],
        }

    samples = [sample("daemon-absent", None, 0)]
    route = [*ORDER, ORDER[0]]
    tokens = []
    for epoch, owner in enumerate(route, 1):
        samples.append(sample("waiting-" + owner, owner, epoch))
        tokens.append(previous)
        if epoch == 1:
            samples.append(sample("frozen-" + owner, owner, epoch, frozen=True))
    report = {
        "passed": True,
        "frame_sync": True,
        "freeze_blocked": True,
        "task_canvas_fixture": False,
        "visiting_order": route,
        "samples": samples,
        "tokens": tokens,
        "appearance_report": "appearance.json",
    }
    (folder / "report.json").write_text(json.dumps(report))
    boxes = locations(folder, report)
    start = {
        "skin": "cat",
        "motion": "calm",
        "night": False,
        "quiet": False,
        "epoch": 7,
        "profile_revision": 1,
    }
    before = sample("waiting-aether", "aether", 7)
    events = []
    for epoch, owner in enumerate(["aether", *ORDER], 7):
        shot = sample("fox-" + owner, owner, epoch, FOX)
        preference = dict(
            start, skin="fox", motion="static", epoch=epoch, profile_revision=2
        )
        events.append(
            {
                "sample": shot,
                "fox": scores(folder, shot, boxes),
                "appearance": preference,
            }
        )
    return {
        "passed": True,
        "regions": boxes,
        "before": before,
        "start": start,
        "events": events,
        "after": sample("waiting-aether", "aether", 12),
        "restored": dict(start, profile_revision=3, epoch=12),
    }


class AppearanceTest(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.folder = Path(directory.name)
        self.result = trip(self.folder)

    def verify(self):
        (self.folder / "appearance.json").write_text(json.dumps(self.result))
        return check(self.folder / "report.json")

    def test_complete_journey(self):
        self.assertEqual(self.verify()["appearance_epochs"], list(range(7, 13)))

    def test_replaced_host_with_same_frontend_name(self):
        token = self.result["events"][3]["sample"]["journal"]["possible_body"]
        token["host_id"] = "ember-other"
        with self.assertRaisesRegex(ValueError, "unexpected Fox owner"):
            self.verify()

    def test_changed_setting_on_restore(self):
        self.result["restored"]["quiet"] = True
        with self.assertRaisesRegex(ValueError, "appearance not restored"):
            self.verify()

    def test_ordered_capture_required(self):
        event = self.result["events"][0]
        event["sample"]["elapsed_ms"] = self.result["before"]["elapsed_ms"]
        with self.assertRaisesRegex(ValueError, "stale sample"):
            self.verify()

    def test_changed_image_even_with_updated_hash_and_counts(self):
        # Make a second orange patch in a previous owner's box.
        event = self.result["events"][1]
        shot = event["sample"]
        path = self.folder / shot["screenshot"]
        with Image.open(path) as original:
            extra = original.copy()
        extra.paste(FOX, (170, 10, 175, 15))
        extra.save(path)
        shot["sha256"] = sha(path)
        event["fox"] = scores(self.folder, shot, self.result["regions"])
        with self.assertRaisesRegex(ValueError, "ambiguous Fox ink"):
            self.verify()
