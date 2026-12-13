"""Regression cases for a blink inside a persistent difference rectangle."""

import unittest

from native_eva_calm import check_eyes, observe
from PIL import Image


class CalmFrames(unittest.TestCase):
    def test_an_eye_can_reopen_inside_the_same_bounding_box(self):
        base = Image.new("RGB", (18, 12))
        closed = base.copy()
        for point in [(1, 2), (16, 8), (5, 4), (12, 4)]:
            closed.putpixel(point, (200, 240, 240))
        reopened = closed.copy()
        for point in [(5, 4), (12, 4)]:
            reopened.putpixel(point, (0, 0, 0))
        area = (0, 0, *base.size)
        previous, first, distinct = observe(closed, area, base, None)
        self.assertTrue(distinct)
        previous, second, distinct = observe(reopened, area, base, previous)
        self.assertEqual(first, second)
        self.assertTrue(distinct)
        self.assertFalse(observe(reopened, area, base, previous)[2])
        with self.assertRaisesRegex(AssertionError, "original cells"):
            check_eyes(base, closed, reopened)

    def test_one_unchanged_open_hold_and_a_clean_blink(self):
        base = Image.new("RGB", (30, 18))
        closed = base.copy()
        for x in [7, 8, 21, 22]:
            closed.putpixel((x, 4), (245, 255, 251))
        area = (0, 0, *base.size)
        previous = None
        changes = []
        for frame in [base, base, closed, closed, base, base]:
            previous, _, distinct = observe(frame, area, base, previous)
            if distinct:
                changes.append(previous)
        self.assertEqual(check_eyes(*changes), (7, 4, 23, 5))
