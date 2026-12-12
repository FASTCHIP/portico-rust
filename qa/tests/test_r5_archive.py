"""Offline controls for qa/verify-windows-preview-archive.py and its preview-r5 path.

The only real archive used is the existing preview-r4 ZIP, and only through the
manifest-only mode (no window). Every other case is a synthetic archive or a
temporary JSON copy, so delivery artifacts are never modified.
"""
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
QA = ROOT / 'qa'
NL = chr(10)
R4_RECORD = ROOT / 'artifacts/full-port/rdp-r4/acceptance.json'
PARENT_APPEARANCE = ROOT / 'artifacts/full-port/appearance/parent/window-3/results.json'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


VER = load('portico_archive_verify_under_test', QA / 'verify-windows-preview-archive.py')


def digest(data):
    return hashlib.sha256(data).hexdigest()


def manifest_of(members):
    return ''.join(digest(data) + '  ' + name + NL for name, data in sorted(members.items())).encode()


def base_index(revision='preview-r4'):
    return {'version': '0.1.0-alpha.1', 'revision': revision,
            'build_label': 'Portico Rust 0.1.0-alpha.1 (' + revision + ')',
            'packages': [{'name': 'synthetic', 'version': '1.0.0', 'cargo_checksum': 'a' * 64,
                          'notices': [{'file': 'notices/synthetic/license.txt',
                                       'sha256': digest(b'synthetic notice')}]}],
            'pe_imported_dlls': []}


def base_members(exe=b'MZ synthetic release program', index=None):
    idx = base_index() if index is None else index
    return {'portico.exe': exe,
            'README-ru.md': 'preview readme'.encode(),
            'LICENSE-Portico.txt': b'MIT',
            'NOTICE-INDEX.json': json.dumps(idx, ensure_ascii=False).encode(),
            'notices/synthetic/license.txt': b'synthetic notice'}


def write_zip(directory, members):
    path = Path(directory) / 'preview.zip'
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as z:
        for name, data in sorted(members.items()):
            z.writestr(name, data)
    return path


class SyntheticArchive(unittest.TestCase):
    """Damage the archive in one place each time and require a named rejection."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def build(self, members=None, exe=b'MZ synthetic release program'):
        data = base_members(exe) if members is None else members
        if 'FILES.sha256' not in data:
            data['FILES.sha256'] = manifest_of({k: v for k, v in data.items() if k != 'FILES.sha256'})
        return write_zip(self.dir, data), digest(exe)

    def dest(self):
        folder = Path(tempfile.mkdtemp(dir=self.dir))
        return folder / 'unpacked'

    def rejected(self, message, members=None, revision='preview-r4'):
        archive, exe_hash = self.build(members)
        with self.assertRaises(ValueError) as caught:
            VER.verify_zip(archive, digest(archive.read_bytes()), exe_hash, self.dest(), revision)
        self.assertIn(message, str(caught.exception))

    def test_manifest_missing_a_member(self):
        data = base_members()
        partial = {k: v for k, v in data.items() if k != 'README-ru.md'}
        data['FILES.sha256'] = manifest_of(partial)
        self.rejected('manifest coverage mismatch', data)

    def test_manifest_duplicate_line(self):
        data = base_members()
        text = manifest_of(data)
        data['FILES.sha256'] = text + text.splitlines(True)[0]
        self.rejected('malformed manifest', data)

    def test_manifest_hash_of_other_content(self):
        data = base_members()
        data['FILES.sha256'] = manifest_of(data)
        data['README-ru.md'] = b'preview readme changed'
        self.rejected('member hash mismatch', data)

    def test_extra_program(self):
        data = base_members()
        data['helper.exe'] = b'MZ second program'
        self.rejected('unexpected or extra program', data)

    def test_extra_release_file(self):
        data = base_members()
        data['notes.txt'] = b'not part of the release'
        self.rejected('unexpected release contents', data)

    def test_absolute_member_path(self):
        data = base_members()
        data['/evil.txt'] = b'x'
        self.rejected('invalid ZIP member', data)

    def test_traversal_member_path(self):
        data = base_members()
        data['a/../evil.txt'] = b'x'
        self.rejected('invalid ZIP member', data)

    def test_missing_notice_index(self):
        data = base_members()
        data.pop('NOTICE-INDEX.json')
        self.rejected('unexpected release contents', data)

    def test_revision_differs_from_expected(self):
        self.rejected('archive revision differs from the expected revision', revision='preview-r5')

    def test_label_disagrees_with_revision(self):
        index = dict(base_index(), build_label='Portico Rust 0.1.0-alpha.1 (preview-r3)')
        self.rejected('build label disagrees with release revision', base_members(index=index))

    def test_r5_requires_embedded_font(self):
        self.rejected('missing embedded Cantarell notice', base_members(index=base_index('preview-r5')), 'preview-r5')

    def test_wrong_zip_hash(self):
        archive, exe_hash = self.build()
        with self.assertRaises(ValueError) as caught:
            VER.verify_zip(archive, '0' * 64, exe_hash, self.dest())
        self.assertIn('ZIP hash mismatch', str(caught.exception))

    def test_wrong_exe_hash(self):
        archive, _ = self.build()
        with self.assertRaises(ValueError) as caught:
            VER.verify_zip(archive, digest(archive.read_bytes()), '0' * 64, self.dest())
        self.assertIn('unexpected or extra program', str(caught.exception))

    def test_invalid_expected_revision(self):
        archive, exe_hash = self.build()
        with self.assertRaises(ValueError):
            VER.verify_zip(archive, digest(archive.read_bytes()), exe_hash, self.dest(), 'preview-5')

    def test_structurally_valid_archive_reaches_pe_check(self):
        # Nothing before the PE reader may reject these members: proves the negative
        # cases above fail for their own reason, not a blanket refusal.
        exe = bytearray(192)
        exe[:2] = b'MZ'
        exe[0x3c:0x40] = (64).to_bytes(4, 'little')
        exe[64:68] = b'PE' + bytes(2)
        exe[68:70] = (0x8664).to_bytes(2, 'little')
        archive, exe_hash = self.build(exe=bytes(exe))
        with self.assertRaises(AssertionError) as caught:
            VER.verify_zip(archive, digest(archive.read_bytes()), exe_hash, self.dest())
        self.assertIn('expected x64 windows GUI PE', str(caught.exception))


class IndexAndFont(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.font, cls.files = VER.font_expectation()

    def test_r5_index_with_audited_font_passes(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [self.font]
        VER.verify_index(idx, 'preview-r5', self.font)

    def test_r4_index_without_font_record_still_passes(self):
        VER.verify_index(base_index(), 'preview-r4')

    def test_r5_index_without_font_record_is_rejected(self):
        with self.assertRaises(ValueError) as caught:
            VER.verify_index(base_index('preview-r5'), 'preview-r5', self.font)
        self.assertIn('missing embedded Cantarell notice', str(caught.exception))

    def test_foreign_font_record_is_rejected(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [dict(self.font, font_sha256='0' * 64)]
        with self.assertRaises(ValueError) as caught:
            VER.verify_index(idx, 'preview-r5', self.font)
        self.assertIn('differs from the audited OFL asset', str(caught.exception))

    def test_non_ofL_font_license_is_rejected(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [dict(self.font, license='MIT')]
        with self.assertRaises(ValueError) as caught:
            VER.verify_index(idx, 'preview-r5', self.font)
        self.assertIn('differs from the audited OFL asset', str(caught.exception))

    def test_duplicate_font_records_are_rejected(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [self.font, self.font]
        with self.assertRaises(ValueError):
            VER.verify_index(idx, 'preview-r5', self.font)

    def test_real_ofl_notice_bytes_pass(self):
        members = dict(self.files)
        manifest = {name: digest(data) for name, data in members.items()}
        VER.verify_font_bytes(manifest, members, members.__getitem__, self.font['notice'])

    def test_replaced_notice_bytes_are_rejected(self):
        members = dict(self.files)
        manifest = {name: digest(data) for name, data in members.items()}

        def read(name):
            return b'MIT License' if name == self.font['notice'] else members[name]

        with self.assertRaises(ValueError) as caught:
            VER.verify_font_bytes(manifest, members, read, self.font['notice'])
        self.assertIn('differs from the audited asset', str(caught.exception))

    def test_notice_missing_from_manifest_is_rejected(self):
        manifest = {name: digest(data) for name, data in self.files.items()}
        manifest.pop(self.font['notice'])
        with self.assertRaises(ValueError) as caught:
            VER.verify_font_bytes(manifest, self.files, self.files.__getitem__, self.font['notice'])
        self.assertIn('missing from manifest', str(caught.exception))

    def test_license_without_ofl_terms_is_rejected(self):
        fake = b'Copyright 2019 The Cantarell Project Authors'
        members = {self.font['notice']: fake}
        manifest = {name: digest(data) for name, data in members.items()}
        with self.assertRaises(ValueError) as caught:
            VER.verify_font_bytes(manifest, members, members.__getitem__, self.font['notice'])
        self.assertIn('not the real OFL 1.1 Cantarell text', str(caught.exception))


class EvidenceReports(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.exe = self.dir / 'unpacked' / 'portico.exe'
        self.exe.parent.mkdir()
        self.exe.write_bytes(b'release executable')
        self.exe_hash = digest(self.exe.read_bytes())

    def tearDown(self):
        self.tmp.cleanup()

    def report(self, name, value):
        path = self.dir / name
        path.write_text(json.dumps(value, ensure_ascii=False), encoding='utf-8')
        return path

    def validator(self, gates):
        return lambda path, exe_hash: dict(gates)

    def appearance(self, images=None, status='passed', exe_hash=None):
        return {'status': status, 'exe_sha256': exe_hash or self.exe_hash,
                'running_images': images if images is not None else
                [{'pid': 101, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash},
                 {'pid': 202, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash}]}

    def interactive(self, checks=None, status='passed', exe_hash=None):
        checks = checks if checks is not None else {
            mode: {'profile_single_click_connections': 0, 'wire': {'connections': 0, 'events': []}}
            for mode in ('trust_declined', 'success', 'cancel_round_two',
                         'wrong_round_two', 'zero_then_empty', 'empty_prompt')}
        return {'status': status, 'exe_sha256': exe_hash or self.exe_hash, 'checks': checks}

    def test_appearance_passes_with_extracted_paths(self):
        gates = {'appearance_theme_black_green': True, 'appearance_restart_process_reused': True}
        path = self.report('appearance.json', self.appearance())
        self.assertEqual(VER.check_appearance(path, self.exe, self.exe_hash, self.validator(gates)), gates)

    def test_appearance_target_build_path_is_rejected(self):
        target = ROOT / 'target' / 'x86_64-pc-windows-msvc' / 'release' / 'portico.exe'
        images = [{'pid': 1, 'image': str(target), 'sha256': self.exe_hash},
                  {'pid': 2, 'image': str(target), 'sha256': self.exe_hash}]
        path = self.report('appearance.json', self.appearance(images))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('build tree', str(caught.exception))

    def test_appearance_other_extracted_folder_is_rejected(self):
        other = self.dir / 'elsewhere' / 'portico.exe'
        images = [{'pid': 1, 'image': str(other), 'sha256': self.exe_hash},
                  {'pid': 2, 'image': str(other), 'sha256': self.exe_hash}]
        path = self.report('appearance.json', self.appearance(images))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('did not run from the extracted EXE', str(caught.exception))

    def test_appearance_single_process_is_rejected(self):
        path = self.report('appearance.json', self.appearance(images=[
            {'pid': 1, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash}]))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('both owned windows', str(caught.exception))

    def test_appearance_foreign_image_hash_is_rejected(self):
        images = [{'pid': 1, 'image': str(self.exe.resolve()), 'sha256': '0' * 64},
                  {'pid': 2, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash}]
        path = self.report('appearance.json', self.appearance(images))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('different EXE', str(caught.exception))

    def test_appearance_false_flag_is_rejected(self):
        path = self.report('appearance.json', self.appearance())
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True, 'b': False}))
        self.assertIn('not a dict of true flags', str(caught.exception))

    def test_appearance_missing_validator_is_rejected(self):
        path = self.report('appearance.json', self.appearance())
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, None)
        self.assertIn('lacks appearance_evidence', str(caught.exception))

    def test_interactive_passes_with_all_cases(self):
        gates = {'interactive_success': True, 'interactive_trust_declined': True}
        path = self.report('interactive.json', self.interactive())
        self.assertEqual(VER.check_interactive(path, self.exe_hash, self.validator(gates)), gates)

    def test_interactive_missing_case_is_rejected(self):
        checks = self.interactive()['checks']
        checks.pop('empty_prompt')
        path = self.report('interactive.json', self.interactive(checks))
        with self.assertRaises(ValueError) as caught:
            VER.check_interactive(path, self.exe_hash, self.validator({'a': True}))
        self.assertIn('scenarios incomplete', str(caught.exception))

    def test_interactive_report_of_another_exe_is_rejected(self):
        path = self.report('interactive.json', self.interactive(exe_hash='f' * 64))
        with self.assertRaises(ValueError) as caught:
            VER.check_interactive(path, self.exe_hash, self.validator({'a': True}))
        self.assertIn('another executable', str(caught.exception))

    def test_interactive_false_flag_is_rejected(self):
        path = self.report('interactive.json', self.interactive())
        with self.assertRaises(ValueError) as caught:
            VER.check_interactive(path, self.exe_hash, self.validator({'a': True, 'b': False}))
        self.assertIn('not a dict of true flags', str(caught.exception))

    @unittest.skipUnless(PARENT_APPEARANCE.is_file(), 'parent appearance report is absent')
    def test_parent_appearance_report_cannot_stand_for_the_unpacked_EXE(self):
        # The parent exercised its build tree; that report must never be reused as
        # proof for the extracted archive program.
        record = json.loads(json.dumps(json.loads(PARENT_APPEARANCE.read_text('utf-8'))))
        record['exe_sha256'] = self.exe_hash
        for image in record['running_images']:
            image['sha256'] = self.exe_hash
        path = self.report('parent.json', record)
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('build tree', str(caught.exception))


class RevisionWiring(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.tool = {}
        for name in ('seed', 'rdp-seed', 'node', 'sdk', 'runtime', 'gcc', 'interactive-seed', 'ssh2'):
            path = self.dir / (name + '.bin')
            path.write_bytes(b'x')
            self.tool[name] = path
        self.archive = self.dir / 'a.zip'
        self.archive.write_bytes(b'synthetic archive placeholder')

    def tearDown(self):
        self.tmp.cleanup()

    def args(self, revision=None, **extra):
        argv = ['--archive', str(self.dir / 'a.zip'), '--work', str(self.dir / 'work'),
                '--evidence', str(self.dir / 'evidence'),
                '--expected-zip-sha256', 'a' * 64, '--expected-exe-sha256', 'b' * 64]
        if revision:
            argv += ['--expected-revision', revision]
        for name, path in extra.items():
            argv += ['--' + name.replace('_', '-'), str(path)]
        return VER.parser().parse_args(argv)

    def six(self):
        return {name.replace('-', '_'): path for name, path in self.tool.items() if name != 'interactive-seed' and name != 'ssh2'}

    def test_default_revision_is_r4(self):
        self.assertEqual(self.args().expected_revision, 'preview-r4')

    def test_desktop_preview_revision(self):
        for revision in ('desktop-preview.4', 'desktop-preview.4-dev'):
            self.assertEqual(VER.revision_number(revision), 5)
            with self.assertRaises(SystemExit):
                VER.prepare(VER.parser(), self.args(revision=revision, **self.six()))
        for bad in ('desktop-preview.0', 'desktop-preview.04', 'desktop-preview.4x', 'desktop-preview4'):
            with self.assertRaises(ValueError):
                VER.revision_number(bad)

    def test_revision_numbers(self):
        self.assertEqual(VER.revision_number('preview-r4'), 4)
        self.assertEqual(VER.revision_number('preview-r10'), 10)
        for bad in ('preview-r0', 'preview-5', 'r5', ''):
            with self.assertRaises(ValueError):
                VER.revision_number(bad)

    def test_r4_full_mode_needs_only_previous_inputs(self):
        args = self.args(**self.six())
        parser = VER.parser()
        self.assertEqual(VER.prepare(parser, args), 4)

    def test_r5_requires_interactive_seed_and_ssh2(self):
        args = self.args(revision='preview-r5', **self.six())
        with self.assertRaises(SystemExit) as caught:
            VER.prepare(VER.parser(), args)
        self.assertEqual(caught.exception.code, 2)
        args = self.args(revision='preview-r5', **self.six(),
                         interactive_seed=self.tool['interactive-seed'], ssh2=self.tool['ssh2'])
        self.assertEqual(VER.prepare(VER.parser(), args), 5)
        self.assertTrue(args.interactive_seed.is_absolute() and args.ssh2.is_absolute())

    def test_r4_keeps_six_suites(self):
        args = self.args(**self.six())
        VER.prepare(VER.parser(), args)
        exe = self.dir / 'unpacked' / 'portico.exe'
        cases = VER.suites(args, exe, 4)
        self.assertEqual([name for name, _, _ in cases], ['rdp', 'main', 'term', 'ssh', 'telnet', 'formats'])
        for name, script, flags in cases:
            self.assertTrue((QA / script).is_file(), name)
            if name != 'formats':
                self.assertEqual(flags[:2], ['--exe', exe])
        formats = dict((name, flags) for name, _, flags in cases)['formats']
        self.assertEqual(formats[formats.index('--archive') + 1], args.archive)

    def test_r5_appends_appearance_and_interactive(self):
        args = self.args(revision='preview-r5', **self.six(),
                         interactive_seed=self.tool['interactive-seed'], ssh2=self.tool['ssh2'])
        VER.prepare(VER.parser(), args)
        exe = self.dir / 'unpacked' / 'portico.exe'
        cases = VER.suites(args, exe, 5)
        self.assertEqual([name for name, _, _ in cases],
                         ['rdp', 'main', 'term', 'ssh', 'telnet', 'formats', 'appearance', 'interactive'])
        scripts = {name: (script, flags) for name, script, flags in cases}
        self.assertTrue((QA / scripts['appearance'][0]).is_file())
        self.assertTrue((QA / scripts['interactive'][0]).is_file())
        appearance = scripts['appearance'][1]
        interactive = scripts['interactive'][1]
        self.assertEqual(appearance[appearance.index('--seed') + 1], args.seed)
        self.assertIn('--node', appearance)
        self.assertEqual(interactive[interactive.index('--seed') + 1], args.interactive_seed)
        self.assertEqual(interactive[interactive.index('--ssh2') + 1], args.ssh2)

    def test_r5_final_status_needs_all_eight_names(self):
        # The suites list is the single source of the r5 requirement.
        args = self.args(revision='preview-r5', **self.six(),
                         interactive_seed=self.tool['interactive-seed'], ssh2=self.tool['ssh2'])
        names = [name for name, _, _ in VER.suites(args, self.dir / 'portico.exe', 5)]
        self.assertEqual(len(set(names)), 8)


class RealR4Archive(unittest.TestCase):
    """The delivered r4 ZIP must still pass its manifest-only replay."""

    def setUp(self):
        if not R4_RECORD.is_file():
            self.skipTest('preview-r4 delivery record is absent')
        record = json.loads(R4_RECORD.read_text('utf-8'))
        self.zip = Path(record['delivery_file'])
        if not self.zip.is_absolute():
            self.zip = (R4_RECORD.parent / self.zip).resolve()
        if not self.zip.is_file():
            self.skipTest('preview-r4 ZIP is absent')
        self.zip_hash = record['package']['archive_sha256']
        self.exe_hash = record['package']['exe_sha256']
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        if hasattr(self, 'tmp'):
            self.tmp.cleanup()

    def cli(self, *extra, revision=None, evidence=None):
        work = self.dir / 'work'
        out = self.dir / 'evidence' if evidence is None else evidence
        argv = [sys.executable, '-B', str(QA / 'verify-windows-preview-archive.py'),
                '--archive', str(self.zip), '--work', str(work), '--evidence', str(out),
                '--expected-zip-sha256', self.zip_hash, '--expected-exe-sha256', self.exe_hash, *extra]
        if revision:
            argv += ['--expected-revision', revision]
        return subprocess.run(argv, capture_output=True, text=True, timeout=300)

    def test_manifest_only_replay_of_the_delivered_r4_zip(self):
        proc = self.cli('--manifest-only')
        self.assertEqual(proc.returncode, 0, proc.stderr)
        report = json.loads((self.dir / 'evidence' / 'acceptance.json').read_text('utf-8'))
        self.assertEqual(report['status'], 'manifest-only-passed')
        self.assertNotEqual(report['status'], 'passed')
        self.assertEqual(report['suites'], {})
        self.assertEqual(report['package']['revision'], 'preview-r4')
        self.assertEqual(report['package']['archive_sha256'], self.zip_hash)
        self.assertEqual(report['package']['exe_sha256'], self.exe_hash)

    def test_r4_zip_cannot_be_passed_off_as_r5(self):
        proc = self.cli('--manifest-only', revision='preview-r5')
        self.assertNotEqual(proc.returncode, 0)
        report = json.loads((self.dir / 'evidence' / 'acceptance.json').read_text('utf-8'))
        self.assertEqual(report['status'], 'failed')
        self.assertIn('revision', report['reason'])
        self.assertEqual(report['suites'], {})

    def test_r4_full_mode_without_window_inputs_stops_before_any_gui(self):
        proc = self.cli()
        self.assertEqual(proc.returncode, 2)
        self.assertIn('--seed', proc.stderr)
        self.assertFalse((self.dir / 'evidence' / 'acceptance.json').exists())


if __name__ == '__main__':
    unittest.main(verbosity=2)