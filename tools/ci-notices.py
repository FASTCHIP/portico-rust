"""Collect actual notices from the locked target graph for CI build artifacts.

This produces source/license inventory, not native-window release evidence.
The offline RPM build consumes this directory as Source2.
"""
import argparse
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import tempfile
import tomllib
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('target', choices=['x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu'])
    p.add_argument('output', type=Path, help='new notices directory')
    args = p.parse_args()
    if not __debug__:
        p.error('verification requires Python assertions')
    cargo_home = Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo')).resolve()
    out = args.output.resolve()
    if out.exists():
        p.error('output already exists')
    pack = runpy.run_path(str(ROOT / 'qa/package-windows-preview.py'))
    pins = runpy.run_path(str(ROOT / 'tools/prepare-rdp-deps.py'))['LOCK']
    locks = {(r['name'], r['version']): r['checksum'] for r in
             tomllib.loads((ROOT / 'Cargo.lock').read_text('utf-8'))['package'] if 'checksum' in r}
    for name, (version, digest, _) in pins.items():
        locks[name, version] = digest
    tree = subprocess.check_output(['cargo', 'tree', '--locked', '--offline', '-p', 'portico-app',
        '--target', args.target, '--edges', 'normal,build', '--prefix', 'none', '--format', '{p}'], cwd=ROOT, encoding='utf-8')
    rows = set()
    for line in tree.splitlines():
        hit = re.fullmatch(r'(\S+) v(\S+)(?: .*)?', line)
        if hit is None:
            raise ValueError(f'unexpected dependency row: {line!r}')
        if not hit[1].startswith('portico-'):
            rows.add(hit.groups())
    if not rows or rows - locks.keys():
        raise ValueError('target graph contains an unpinned dependency')
    with tempfile.TemporaryDirectory() as work:
        members = {}
        records = pack['original_notices'](SimpleNamespace(cargo_home=cargo_home, cache=Path(work)), rows, locks, members)
        font = pack['bundled_font_notices'](members)
        # Index paths are relative to the published notices directory on both platforms.
        for record in records:
            for entry in record['notices']:
                entry['file'] = Path(entry['file']).relative_to('notices').as_posix()
        for key in ('notice', 'source'):
            font[key] = Path(font[key]).relative_to('notices').as_posix()
        out.mkdir(parents=True)
        for name, data in members.items():
            dst = out / Path(name).relative_to('notices')
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_bytes(data)
        (out/'INDEX.json').write_text(json.dumps({'target':args.target,'cargo_packages':records,'embedded_fonts':[font]},
                                                 indent=2, ensure_ascii=False)+'\n', encoding='utf-8')
        (out/'THIRD-PARTY.txt').write_text('Cargo normal and build dependencies for '+args.target+
            '; this includes build-only tools. See INDEX.json and the original notices by package.\n'+
            '\n'.join(f"{v['name']} {v['version']}: {v['declared_license']}" for v in records)+'\n', encoding='utf-8')
        shutil.copyfile(ROOT/'LICENSE', out/'Portico-MIT.txt')
    print(f'{args.target}: collected original notices for {len(records)} locked packages and Cantarell')


if __name__ == '__main__':
    main()
