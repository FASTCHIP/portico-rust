"""Offline controls for the preview-r5 packaging evidence gates.

Positive cases use the real parent reports (appearance window-3 and the
interactive SSH integration run). Every negative case mutates a temporary copy,
so the repository artifacts are never written. No window, no ZIP, no network.
"""
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
QA = ROOT / 'qa'
APPEARANCE = ROOT / 'artifacts/full-port/appearance/parent/window-3'
INTERACTIVE = ROOT / 'artifacts/full-port/ssh-interactive-window/parent/integration-run-02-fixes/results.json'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


PACK = load('portico_packager_preview', QA / 'package-windows-preview.py')
ALL_GATES = object()


@unittest.skipUnless(APPEARANCE.is_dir(), 'private appearance run not included in source archive')
class AppearanceCases(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = json.loads((APPEARANCE / 'results.json').read_text('utf-8'))
        cls.exe = cls.report['exe_sha256']

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name) / 'window-3'
        shutil.copytree(APPEARANCE, self.dir)

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, report):
        (self.dir / 'results.json').write_text(json.dumps(report, ensure_ascii=False, indent=1), encoding='utf-8')

    def mutate(self, change):
        report = json.loads(json.dumps(self.report))
        change(report)
        self.write(report)
        return self.dir / 'results.json'

    def rejected(self, path=None, exe=None):
        with self.assertRaises(AssertionError):
            PACK.appearance_evidence(path or self.dir / 'results.json', exe or self.exe)

    # Positive controls
    def test_real_report_passes_with_named_gates(self):
        gates = PACK.appearance_evidence(self.dir / 'results.json', self.exe)
        self.assertEqual(len(gates), 13)
        self.assertTrue(all(value is True for value in gates.values()))
        self.assertIs(gates['appearance_captures_match_samples'], True)
        self.assertIs(gates['appearance_theme_black_green'], True)

    def test_recorded_process_path_need_not_exist(self):
        # Acceptance is the extracted copy with the recorded SHA, not the old target file.
        report = json.loads(json.dumps(self.report))
        for image in report['running_images']:
            image['image'] = r'Z:\unpacked\build\portico.exe'
        self.write(report)
        gates = PACK.appearance_evidence(self.dir / 'results.json', self.exe)
        self.assertTrue(all(value is True for value in gates.values()))

    # SHA binding and report completeness
    def test_foreign_exe_hash_is_rejected(self):
        self.rejected(exe='0' * 64)

    def test_malformed_expected_hash_is_rejected(self):
        self.rejected(exe='abc')

    def test_report_claiming_another_exe_is_rejected(self):
        self.rejected(self.mutate(lambda r: r.__setitem__('exe_sha256', 'f' * 64)))

    def test_forged_hash_does_not_rebind_running_processes(self):
        other = 'ab' * 32

        def forge(report):
            report['exe_sha256'] = other
        self.rejected(self.mutate(forge), exe=other)

    def test_failed_status_is_rejected(self):
        self.rejected(self.mutate(lambda r: r.__setitem__('status', 'failed')))

    def test_missing_locale_weight_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['samples'].pop('ru-bold')))

    def test_missing_zoom_sample_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['samples'].pop('scale-150')))

    def test_extra_sample_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['samples'].__setitem__('ru-black', dict(r['samples']['ru-bold']))))

    # Real appearance characteristics
    def test_identical_weights_are_rejected(self):
        def flatten(report):
            report['samples']['en-bold']['ink'] = report['samples']['en-light']['ink']
        self.rejected(self.mutate(flatten))

    def test_locale_without_glyphs_is_rejected(self):
        def narrow(report):
            report['samples']['ru-regular']['width'] = report['samples']['en-regular']['width']
            report['samples']['ru-regular']['bounds'][2] = report['samples']['ru-regular']['bounds'][0] + report['samples']['ru-regular']['width']
        self.rejected(self.mutate(narrow))

    def test_wrong_zoom_ratio_is_rejected(self):
        def scale(report):
            report['samples']['scale-80'].update(width=report['samples']['ru-bold']['width'], height=report['samples']['ru-bold']['height'])
        self.rejected(self.mutate(scale))

    def test_broken_restart_measurement_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['restart'].__setitem__('ink', r['restart']['ink'] * 2)))

    def test_missing_restart_process_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['running_images'].pop()))

    def test_reused_process_for_restart_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['running_images'][1].__setitem__('pid', r['running_images'][0]['pid'])))

    def test_process_with_other_binary_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['running_images'][0].__setitem__('image', r'C:\tmp\other.exe')))

    def test_process_with_other_hash_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['running_images'][0].__setitem__('sha256', '1' * 64)))

    def test_lost_live_login_is_rejected(self):
        self.rejected(self.mutate(lambda r: r.__setitem__('one_live_ssh_login', False)))

    def test_missing_focus_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['keyboard_focus'].__setitem__('changed_pixels', 0)))

    def test_missing_small_window_reset_is_rejected(self):
        self.rejected(self.mutate(lambda r: r.__setitem__('reset_small_window', False)))

    def test_wrong_resize_geometry_is_rejected(self):
        self.rejected(self.mutate(lambda r: r.__setitem__('client_px_after_resize', [800, 600])))

    # Capture cross-checks
    def test_sample_without_capture_is_rejected(self):
        (self.dir / 'en-bold.png').unlink()
        self.rejected()

    def test_capture_from_another_weight_is_rejected(self):
        shutil.copy(self.dir / 'en-regular.png', self.dir / 'en-bold.png')
        self.rejected()

    def test_capture_with_fabricated_sample_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['samples']['scale-150'].__setitem__('width', r['samples']['scale-150']['width'] + 7)))

    def test_theme_capture_without_green_text_is_rejected(self):
        from PIL import Image
        Image.new('RGB', (1120, 720), (0, 0, 0)).save(self.dir / 'black-green-ru-150.png')
        self.rejected()

    def test_focus_capture_pair_must_show_the_change(self):
        shutil.copy(self.dir / 'button-before-focus.png', self.dir / 'button-keyboard-focus.png')
        self.rejected()


@unittest.skipUnless(INTERACTIVE.parent.is_dir(), 'private SSH run not included in source archive')
class InteractiveCases(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = json.loads(INTERACTIVE.read_text('utf-8'))
        cls.exe = cls.report['exe_sha256']

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()

    def tearDown(self):
        self.tmp.cleanup()

    def path(self, report):
        file = Path(self.tmp.name) / 'results.json'
        file.write_text(json.dumps(report, ensure_ascii=False, indent=1), encoding='utf-8')
        return file

    def mutate(self, change):
        report = json.loads(json.dumps(self.report))
        change(report)
        return self.path(report)

    def rejected(self, path, exe=None):
        with self.assertRaises(AssertionError):
            PACK.interactive_evidence(path, exe or self.exe)

    def events(self, report, mode):
        return report['checks'][mode]['wire']['events']

    # Positive controls
    def test_real_report_passes_with_named_gates(self):
        gates = PACK.interactive_evidence(INTERACTIVE, self.exe)
        self.assertEqual(len(gates), 12)
        self.assertTrue(all(value is True for value in gates.values()))
        for mode in ('trust_declined', 'success', 'cancel_round_two', 'wrong_round_two', 'zero_then_empty', 'empty_prompt'):
            self.assertIs(gates['interactive_' + mode], True)

    # SHA binding and completeness
    def test_foreign_exe_hash_is_rejected(self):
        self.rejected(INTERACTIVE, exe='0' * 64)

    def test_tampered_exe_hash_is_rejected(self):
        self.rejected(self.mutate(lambda r: r.__setitem__('exe_sha256', 'f' * 64)))

    def test_failed_status_is_rejected(self):
        self.rejected(self.mutate(lambda r: r.__setitem__('status', 'failed')))

    def test_missing_case_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['checks'].pop('empty_prompt')))

    def test_unknown_case_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['checks'].__setitem__('extra', r['checks']['success'])))

    # Peer-side wire history
    def test_success_without_sftp_listing_is_rejected(self):
        def strip(report):
            report['checks']['success']['wire']['events'] = [e for e in self.events(report, 'success') if e['kind'] != 'list']
        self.rejected(self.mutate(strip))

    def test_success_with_unverified_pty_is_rejected(self):
        def strip(report):
            for event in self.events(report, 'success'):
                if event['kind'] == 'pty':
                    event['valid'] = False
        self.rejected(self.mutate(strip))

    def test_cancel_that_answers_round_two_is_rejected(self):
        def answer(report):
            events = self.events(report, 'cancel_round_two')
            events.insert(-1, {'connection': 2, 'kind': 'answer', 'round': 2, 'count': 1, 'matches': True})
        self.rejected(self.mutate(answer))

    def test_wrong_round_two_accepted_is_rejected(self):
        def accept(report):
            for event in self.events(report, 'wrong_round_two'):
                if event['kind'] == 'answer':
                    event['matches'] = True
        self.rejected(self.mutate(accept))

    def test_declined_trust_with_second_connection_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['checks']['trust_declined']['wire'].__setitem__('connections', 2)))

    def test_empty_prompt_answered_is_rejected(self):
        def answer(report):
            self.events(report, 'empty_prompt').insert(-1, {'connection': 2, 'kind': 'answer', 'round': 1, 'count': 1, 'matches': True})
        self.rejected(self.mutate(answer))

    def test_zero_round_answered_before_send_is_rejected(self):
        def auto(report):
            report['checks']['zero_then_empty']['before_send_wire'][0]['events'].append(
                {'connection': 2, 'kind': 'answer', 'round': 1, 'count': 0, 'matches': True, 'empty_count': 0})
        self.rejected(self.mutate(auto))

    def test_zero_round_without_presend_snapshots_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['checks']['zero_then_empty'].pop('before_send_wire')))

    def test_single_click_connection_is_rejected(self):
        self.rejected(self.mutate(lambda r: r['checks']['success'].__setitem__('profile_single_click_connections', 1)))

    def test_extra_connection_is_rejected(self):
        def extra(report):
            wire = report['checks']['success']['wire']
            wire['connections'] = 3
            wire['events'].append({'connection': 3, 'kind': 'connect'})
        self.rejected(self.mutate(extra))

    def test_unknown_event_field_is_rejected(self):
        self.rejected(self.mutate(lambda r: self.events(r, 'trust_declined')[0].__setitem__('secret', 'x')))


class ReleaseSelection(unittest.TestCase):
    """Wiring: r4 keeps its checks, while r5 additionally requires both new UIs."""

    def setUp(self):
        self.calls = []
        self.saved = {name: getattr(PACK, name) for name in
                      ('terminal_evidence', 'rdp_evidence', 'appearance_evidence', 'interactive_evidence')}
        for name in self.saved:
            setattr(PACK, name, self.recorder(name))

    def tearDown(self):
        for name, function in self.saved.items():
            setattr(PACK, name, function)

    def recorder(self, name):
        def record(*args, **kwargs):
            self.calls.append(name)
            return {name + '_recorded': True}
        return record

    def args(self, **overrides):
        values = {key: None for key in ('terminal_ui', 'ssh_layout_ui', 'rdp_ui', 'appearance_ui', 'interactive_ui')}
        values.update(overrides)
        return type('Args', (), values)()

    def test_r1_to_r2_need_no_window_evidence(self):
        for revision in ('preview-r1', 'preview-r2'):
            self.calls.clear()
            self.assertEqual(PACK.release_evidence(revision, self.args(), 'a' * 64), {})
            self.assertEqual(self.calls, [])

    def test_r3_keeps_terminal_only(self):
        gates = PACK.release_evidence('preview-r3', self.args(), 'a' * 64)
        self.assertEqual(gates, {'terminal': True})
        self.assertEqual(self.calls, ['terminal_evidence'])

    def test_r4_keeps_terminal_and_rdp_only(self):
        gates = PACK.release_evidence('preview-r4', self.args(), 'a' * 64)
        self.assertEqual(set(gates), {'terminal', 'rdp'})
        self.assertNotIn('appearance_evidence', self.calls)
        self.assertNotIn('interactive_evidence', self.calls)

    def test_r5_without_appearance_ui_is_rejected(self):
        with self.assertRaises(AssertionError) as caught:
            PACK.release_evidence('preview-r5', self.args(interactive_ui='x'), 'a' * 64)
        self.assertIn('--appearance-ui', str(caught.exception))
        self.assertEqual(self.calls, [])

    def test_r5_without_interactive_ui_is_rejected(self):
        with self.assertRaises(AssertionError) as caught:
            PACK.release_evidence('preview-r5', self.args(appearance_ui='x'), 'a' * 64)
        self.assertIn('--interactive-ui', str(caught.exception))
        self.assertEqual(self.calls, [])

    def test_r5_requires_both_new_evidence_sources(self):
        gates = PACK.release_evidence('preview-r5', self.args(appearance_ui='a.json', interactive_ui='i.json'), 'a' * 64)
        self.assertEqual(set(gates), {'terminal', 'rdp', 'appearance', 'interactive'})
        self.assertEqual(self.calls, ['terminal_evidence', 'rdp_evidence', 'appearance_evidence', 'interactive_evidence'])

    def test_desktop_preview_keeps_all_window_requirements(self):
        for revision in ('desktop-preview.4', 'desktop-preview.4-dev'):
            with self.subTest(revision=revision):
                with self.assertRaises(AssertionError):
                    PACK.release_evidence(revision, self.args(), 'a' * 64)
                self.calls.clear()
                gates = PACK.release_evidence(revision, self.args(appearance_ui='a', interactive_ui='i'), 'a' * 64)
                self.assertEqual(set(gates), {'terminal', 'rdp', 'appearance', 'interactive'})
                self.assertEqual(len(self.calls), 4)

    def test_invalid_revision_is_rejected(self):
        with self.assertRaises(AssertionError):
            PACK.release_evidence('preview-r0', self.args(), 'a' * 64)


class R4BackwardCompatibility(unittest.TestCase):
    """The unchanged r4 window checks must still accept the real r4 unpacked reports."""

    R4 = ROOT / 'artifacts/full-port/rdp-r4/reviewed-31d6790fa1-unpacked-targeted'

    @unittest.skipUnless(R4.is_dir(), 'private r4 run not included in source archive')
    def test_real_r4_evidence_still_passes(self):
        report = json.loads((self.R4 / 'term/results.json').read_text('utf-8'))
        args = type('Args', (), {'terminal_ui': self.R4 / 'term/results.json',
                                  'ssh_layout_ui': self.R4 / 'ssh/results.json',
                                  'rdp_ui': self.R4 / 'rdp/results.json',
                                  'appearance_ui': None, 'interactive_ui': None})()
        gates = PACK.release_evidence('preview-r4', args, report['exe_sha256'])
        self.assertEqual(gates, {'terminal': True, 'rdp': True})


class CantarellNotice(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.members = {}
        cls.font = PACK.bundled_font_notices(cls.members)
        cls.index = {'embedded_fonts': [cls.font]}

    def manifest(self, members):
        return ''.join(PACK.sha(data) + '  ' + name + '\n' for name, data in sorted(members.items())).encode()

    def members_copy(self):
        return dict(self.members)

    def gates(self, index=None, members=None, manifest=None):
        members = self.members_copy() if members is None else members
        return PACK.cantarell_evidence(index or self.index, members, self.manifest(members) if manifest is None else manifest)

    def test_real_notice_passes_with_named_gates(self):
        gates = self.gates()
        self.assertEqual(set(gates), {'cantarell_notice_indexed', 'cantarell_font_sha256_pinned',
                                      'cantarell_ofl_text_verified', 'cantarell_manifest_covered'})
        self.assertTrue(all(value is True for value in gates.values()))

    def test_missing_notice_member_is_rejected(self):
        members = self.members_copy()
        members.pop(self.font['notice'])
        with self.assertRaises((AssertionError, KeyError)):
            self.gates(members=members, manifest=b'')

    def test_unreviewed_license_text_is_rejected(self):
        members = self.members_copy()
        members[self.font['notice']] = b'MIT License\n'
        with self.assertRaises(AssertionError):
            self.gates(members=members)

    def test_manifest_without_notice_is_rejected(self):
        members = self.members_copy()
        manifest = ''.join(line + '\n' for line in self.manifest(members).decode().splitlines()
                           if 'Cantarell' not in line).encode()
        with self.assertRaises(AssertionError):
            self.gates(manifest=manifest)

    def test_wrong_font_sha_is_rejected(self):
        index = {'embedded_fonts': [dict(self.font, font_sha256='0' * 64)]}
        with self.assertRaises(AssertionError):
            self.gates(index=index)

    def test_wrong_license_label_is_rejected(self):
        index = {'embedded_fonts': [dict(self.font, license='MIT')]}
        with self.assertRaises(AssertionError):
            self.gates(index=index)

    def test_duplicate_font_entries_are_rejected(self):
        index = {'embedded_fonts': [self.font, self.font]}
        with self.assertRaises(AssertionError):
            self.gates(index=index)

    def test_missing_font_index_is_rejected(self):
        with self.assertRaises((AssertionError, KeyError)):
            PACK.cantarell_evidence({}, self.members_copy(), self.manifest(self.members))


if __name__ == '__main__':
    unittest.main(verbosity=2)