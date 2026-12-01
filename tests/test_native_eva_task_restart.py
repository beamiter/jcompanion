"""Pure OCR-region regressions; these are not real GUI recovery evidence."""
import unittest
from types import SimpleNamespace
from unittest import mock

from native_eva_task_restart import match_words, open_tasks, task_row_point, TITLE, START


def words(*positions, label="EvaRestart", scale=1):
    return [{"level": "5", "block_num": str(index), "par_num": "1", "line_num": "1",
             "left": str((x - 10) * scale), "top": str(100 * scale),
             "width": str(20 * scale), "height": str(16 * scale), "text": label}
            for index, x in enumerate(positions, 1)]


class NativeTaskRowTests(unittest.TestCase):
    def test_frost_uses_right_inspector_and_ignores_identical_left_or_center_text(self):
        for scale in (1, 2):
            with self.subTest(scale=scale):
                rows = words(120, 700, 1150, scale=scale)
                self.assertEqual(task_row_point(rows, "EvaRestart", "frost", 1400, scale),
                                 (1150 * scale, 108 * scale))
                self.assertIsNone(task_row_point(words(120, 700, scale=scale), "EvaRestart", "frost", 1400, scale))

    def test_frost_boundary_matches_default_288_pixel_inspector(self):
        self.assertIsNone(task_row_point(words(1111), "EvaRestart", "frost", 1400, 1))
        self.assertEqual(task_row_point(words(1112), "EvaRestart", "frost", 1400, 1), (1112, 108))
        self.assertIsNone(task_row_point(words(1400), "EvaRestart", "frost", 1400, 1))
        with self.assertRaisesRegex(RuntimeError, "docked inspector"):
            task_row_point(words(1000), "EvaRestart", "frost", 1100, 1)

    def test_ember_keeps_its_left_navigation_restriction(self):
        for scale in (1, 2):
            with self.subTest(scale=scale):
                rows = words(120, 700, 1150, scale=scale)
                self.assertEqual(task_row_point(rows, "EvaRestart", "ember", 1400, scale),
                                 (120 * scale, 108 * scale))
                self.assertIsNone(task_row_point(words(350, 700, 1150, scale=scale), "EvaRestart", "ember", 1400, scale))

    def test_gtk_rows_and_non_title_controls_keep_existing_matching(self):
        for app in ("anvil", "forge"):
            with self.subTest(app=app):
                rows = words(120, 700)
                self.assertEqual(task_row_point(rows, "EvaRestart", app, 1400, 1), (700, 108))
                self.assertEqual(match_words(rows, "EvaRestart"), (700, 108))
        self.assertIsNone(task_row_point(words(1150, label="NotEvaRestart"), "EvaRestart", "frost", 1400, 1))

    def test_ember_does_not_toggle_away_its_restored_workspace_navigation(self):
        for app in ("ember", "frost"):
            with self.subTest(app=app):
                session = SimpleNamespace(
                    focus=mock.Mock(), command=mock.Mock(), windows={"reopened": "123"},
                    host_processes={"reopened": SimpleNamespace(pid=456)}, args=SimpleNamespace(host=[(app, "/private/bin/" + app)]))
                select_row, start = mock.Mock(), mock.Mock()
                controls = mock.Mock(side_effect=lambda pid, label: {TITLE: select_row, START: start}[label])
                self.assertIs(open_tasks(session, "reopened", controls, None), start)
                self.assertEqual(controls.call_args_list, [mock.call(456, TITLE), mock.call(456, START)])
                select_row.assert_called_once_with()
                start.assert_not_called()
                if app == "ember":
                    session.command.assert_not_called()
                else:
                    session.command.assert_called_once_with("xdotool", "key", "--clearmodifiers", "ctrl+alt+shift+t")


if __name__ == "__main__":
    unittest.main()
