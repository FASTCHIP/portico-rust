"""The Windows QA driver may select a tree row, never a similarly named shortcut."""
from pathlib import Path
import runpy
import unittest

Window = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'windows-desktop-smoke.py'))['Window']
TITLE = 'QA Loopback'


def row(name, role='Button', enabled=True):
    return dict(name=name, type='ControlType.' + role, enabled=enabled, x=20, y=40, w=60, h=20)


class WindowStub(Window):
    def __init__(self, rows):
        self.rows = rows
        self.clicks = []

    def command(self, action, name=None, target=None):
        if action == 'list':
            return self.rows
        assert action == 'click'
        self.clicks.append((name, target))
        return {'invoked': True}


class TreeSelection(unittest.TestCase):
    def test_selects_current_and_legacy_label_but_not_home_shortcut(self):
        for label in (TITLE, '▣ ' + TITLE):
            with self.subTest(label=label):
                target = row(label)
                window = WindowStub([row(TITLE + '    synthetic@127.0.0.1:1234'),
                                     row('QA Loopback copy'), row('▣ ' + TITLE + ' copy'),
                                     row(label, 'Text'), row(label, enabled=False), target])
                actual, result = window.select_profile(TITLE)
                self.assertIs(actual, target)
                self.assertEqual(result, {'invoked': True})
                self.assertEqual(window.clicks, [(label, target)])

    def test_ambiguous_interactive_rows_cannot_send_a_click(self):
        for other in (TITLE, '▣ ' + TITLE):
            with self.subTest(other=other):
                window = WindowStub([row(TITLE), row(other)])
                with self.assertRaisesRegex(RuntimeError, 'ambiguous'):
                    window.select_profile(TITLE)
                self.assertEqual(window.clicks, [])

    def test_shortcut_alone_is_not_a_saved_tree_row(self):
        rows = [row('▣ Terminal'), row(TITLE + '    synthetic@127.0.0.1:1234')]
        self.assertIsNone(WindowStub(rows).find_profile_row(TITLE))
