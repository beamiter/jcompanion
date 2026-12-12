#!/usr/bin/env python3
"""Golden mask behavior, including wrong and overprinted native status badges."""

import unittest

from native_eva_badge import BADGE_MASKS, observe_badge, verify_badge
from PIL import Image


def badge_image(app, status, offset=(120, 320), opacity=1.0, raster=None):
    backgrounds = {"ember": (7, 11, 20), "frost": (24, 36, 59), "aether": (11, 17, 24)}
    background = backgrounds[app]
    image = Image.new("RGB", (500, 400), background)
    width, rows = raster or BADGE_MASKS[app][status]
    color = tuple(
        round(bg + opacity * (ink - bg)) for ink, bg in zip((255, 177, 201), background)
    )
    for y, row in enumerate(rows):
        for x in range(width):
            if int(row, 16) & (1 << (width - 1 - x)):
                image.putpixel((offset[0] + x, offset[1] + y), color)
    return image


GEOMETRY = {"x": 0, "y": 0, "width": 500, "height": 400}


class NativeBadgeTests(unittest.TestCase):
    def test_reviewed_fonts_match_at_arbitrary_positions_and_background_intensities(
        self,
    ):
        for app in BADGE_MASKS:
            for status in BADGE_MASKS[app]:
                for offset in [(40, 320), (120, 360)]:
                    for opacity in [0.5, 1.0]:
                        with self.subTest(
                            app=app, status=status, offset=offset, opacity=opacity
                        ):
                            result = verify_badge(
                                badge_image(app, status, offset, opacity),
                                app,
                                GEOMETRY,
                                True,
                                status,
                            )
                            self.assertTrue(result["matched"], result)

    def test_wrong_state_is_rejected_independently_of_expected_value(self):
        for app in BADGE_MASKS:
            for actual in BADGE_MASKS[app]:
                image = badge_image(app, actual)
                for expected in BADGE_MASKS[app]:
                    result = verify_badge(image, app, GEOMETRY, True, expected)
                    self.assertEqual(result["matched"], actual == expected)

    def test_palette_only_and_hidden_body_cannot_prove_a_work_badge(self):
        for app in BADGE_MASKS:
            image = Image.new("RGB", (500, 400), (7, 11, 20))
            for x in range(20, 100):
                image.putpixel((x, 340), (191, 238, 226))
            self.assertEqual(
                observe_badge(image, app, GEOMETRY, True)["observed"], "idle"
            )
            self.assertFalse(
                verify_badge(image, app, GEOMETRY, True, "running")["matched"]
            )
            image = badge_image(app, "running")
            self.assertEqual(
                observe_badge(image, app, GEOMETRY, False)["observed"], "no_body"
            )

    def test_overprinted_or_corrupted_word_is_unrecognized(self):
        for app in BADGE_MASKS:
            image = badge_image(app, "failure")
            running = badge_image(app, "running")
            background = running.getpixel((0, 0))
            for y in range(320, 335):
                for x in range(120, 175):
                    color = running.getpixel((x, y))
                    if color != background:
                        image.putpixel((x, y), color)
            self.assertEqual(
                observe_badge(image, app, GEOMETRY, True)["observed"], "unrecognized"
            )
            image = badge_image(app, "failure")
            # Corrupt an interior glyph while preserving the overall word bounds.
            width, rows = BADGE_MASKS[app]["failure"]
            x, y = next(
                (x, y)
                for y in range(1, len(rows) - 1)
                for x in range(4, width - 4)
                if int(rows[y], 16) & (1 << (width - 1 - x))
            )
            image.putpixel((120 + x, 320 + y), image.getpixel((0, 0)))
            self.assertFalse(
                verify_badge(image, app, GEOMETRY, True, "failure")["matched"]
            )

    def test_archived_horizontal_frame_splice_is_rejected(self):
        # Original PNG SHA2567a283207b0c2a018577944b485c6db71b3f99eae6fb4465f5cb6f98aec7ec5ff.
        malformed = (
            44,
            (
                "c78c7900080",
                "840c2100086",
                "841c2100083",
                "87942100083",
                "8532d8030c0",
                "8596d8040c0",
                "849cd8000c0",
                "c00000000c0",
                "1c0",
            ),
        )
        # Rows 0..3 are exactly the new FAIL, rows 4..8 exactly the prior
        # RUN after width padding. Keep this capture tear as a negative case.
        failure_width, failure_rows = BADGE_MASKS["frost"]["failure"]
        running_width, running_rows = BADGE_MASKS["frost"]["running"]
        self.assertEqual(malformed[1][:4], failure_rows[:4])
        self.assertEqual(
            tuple(int(row, 16) for row in malformed[1][4:]),
            tuple(
                int(row, 16) << (failure_width - running_width)
                for row in running_rows[4:]
            ),
        )
        image = badge_image("frost", "failure", raster=malformed)
        self.assertEqual(
            observe_badge(image, "frost", GEOMETRY, True)["observed"], "unrecognized"
        )

    def test_duplicate_body_badges_are_not_accepted(self):
        for app in BADGE_MASKS:
            image = badge_image(app, "running", (40, 320))
            second = badge_image(app, "running", (120, 360))
            background = second.getpixel((0, 0))
            for y in range(360, 375):
                for x in range(120, 175):
                    if second.getpixel((x, y)) != background:
                        image.putpixel((x, y), second.getpixel((x, y)))
            self.assertEqual(
                observe_badge(image, app, GEOMETRY, True)["observed"], "unrecognized"
            )


if __name__ == "__main__":
    unittest.main()
