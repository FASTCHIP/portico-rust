"""Exercise the private Source0 CLI on a prepared checkout, without rpmbuild."""
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / 'tools/linux-source-archive.py'


class SourceArchive(unittest.TestCase):
    def cli(self, *args, error=None):
        proc = subprocess.run([sys.executable, '-I', '-B', TOOL, *args], cwd=self.tmp,
                              capture_output=True, text=True, encoding='utf8')
        if error is None:
            self.assertEqual(proc.returncode, 0, proc.stderr)
        else:
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(error, proc.stderr)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        self.archive = self.tmp / 'portico-src.tar.gz'
        self.cli(self.archive)
        self.manifest = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf8'))

    def test_build_inputs(self):
        with tarfile.open(self.archive, 'r:gz') as tar:
            names = set(tar.getnames())
            self.assertEqual(len(names), len(tar.getmembers()))
            for patch in self.manifest['patch']['crates-io'].values():
                for file in ('Cargo.toml', 'src/lib.rs'):
                    name = f"portico-src/{patch['path']}/{file}"
                    self.assertTrue(name in names, name)
            for member in self.manifest['workspace']['members']:
                for src in (ROOT / member / 'src').rglob('*.rs'):
                    name = 'portico-src/' + src.relative_to(ROOT).as_posix()
                    reader = tar.extractfile(name)
                    if reader is None:
                        self.fail(name)
                    self.assertEqual(reader.read(), src.read_bytes(), name)
            for path in ('Cargo.lock', 'PREVIEW_BUILD', 'crates/portico-app/build.rs',
                         'packaging/linux/portico.desktop', 'crates/portico-desktop/assets/fonts/LICENSE-OFL-1.1.txt'):
                self.assertIn('portico-src/' + path, names)
            self.assertFalse(any(set(n.split('/')) & {'target', 'qa', 'vendor', 'notices', 'tests'} for n in names))
        self.cli('--check', self.archive)
        second = self.tmp / 'second.tar.gz'
        self.cli(second)
        self.assertEqual(second.read_bytes(), self.archive.read_bytes())

    def test_truncated_gzip(self):
        self.archive.write_bytes(self.archive.read_bytes()[:-8])
        self.cli('--check', self.archive, error='error:')

    def test_incomplete_or_altered(self):
        patch = self.manifest['patch']['crates-io']['eframe']['path']
        lib = f'portico-src/{patch}/src/lib.rs'
        for variant, name in [('omit', lib), ('change', 'portico-src/Cargo.lock'),
                              ('omit', 'portico-src/crates/portico-app/src/main.rs'),
                              ('duplicate', lib), ('link', lib)]:
            with self.subTest(variant=variant, name=name):
                bad = self.tmp / 'changed.tar.gz'
                with tarfile.open(self.archive, 'r:gz') as src, tarfile.open(bad, 'w:gz') as out:
                    for entry in src:
                        if entry.name == name:
                            if variant == 'omit':
                                continue
                            if variant == 'duplicate':
                                out.addfile(entry, src.extractfile(entry))
                            if variant == 'change':
                                out.addfile(entry, io.BytesIO(b'x' * entry.size))
                                continue
                            if variant == 'link':
                                entry.type = tarfile.SYMTYPE
                                entry.size = 0
                                entry.linkname = 'Cargo.toml'
                                out.addfile(entry)
                                continue
                        out.addfile(entry, src.extractfile(entry))
                self.cli('--check', bad, error=name)


if __name__ == '__main__':
    unittest.main()
