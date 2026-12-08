"""A clean source package must contain the compile-time inputs, not a local target tree."""
from pathlib import Path
import re
import runpy
import unittest

ROOT = Path(__file__).resolve().parents[2]


class SourceInputs(unittest.TestCase):
    def test_workspace_embedded_files_and_build_scripts_are_in_source0(self):
        source = runpy.run_path(str(ROOT/'tools/linux-source-archive.py'))
        paths = {p.resolve() for p in source['files']()}
        required = set((ROOT/'crates').glob('*/build.rs'))
        required.update((ROOT/'crates/portico-app/portico.rc', ROOT/'crates/portico-desktop/assets/portico.ico'))
        for src in (ROOT/'crates').glob('*/src/**/*.rs'):
            for path in re.findall(r'include_(?:bytes|str)!\(\s*"([^"]+)"', src.read_text('utf-8')):
                required.add((src.parent/path).resolve())
        self.assertFalse(required - paths, sorted(required - paths))
        self.assertTrue(all(p.is_file() for p in paths))
        self.assertFalse(any('target' in p.relative_to(ROOT).parts or p.suffix in {'.key','.sam','.exe'} for p in paths))
