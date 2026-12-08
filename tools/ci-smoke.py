"""Check the built executable's identity without opening an actual user profile."""
import argparse
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('exe', type=Path)
    exe = p.parse_args().exe.resolve(strict=True)
    package = tomllib.loads((ROOT / 'Cargo.toml').read_text('utf-8'))['workspace']['package']
    expected = f"Portico Rust {package['version']} ({(ROOT / 'PREVIEW_BUILD').read_text('ascii').strip()})"
    with tempfile.TemporaryDirectory() as work:
        env = dict(HOME=work, XDG_DATA_HOME=work, USERPROFILE=work, LOCALAPPDATA=work, TMP=work, TEMP=work)
        if os.name == 'nt':
            if not __debug__:
                p.error('PE verification requires Python assertions')
            system = Path(os.environ['SystemRoot'])
            env.update(SystemRoot=str(system), PATH=str(system/'System32'))
            dlls = runpy.run_path(str(ROOT/'qa/package-windows-preview.py'))['import_table'](exe.read_bytes())
            for dll in dlls:
                if (dll.startswith(('vcruntime', 'msvcp')) or
                    (not dll.startswith(('api-ms-win-', 'ext-ms-win-')) and not (system/'System32'/dll).is_file())):
                    raise RuntimeError(f'unexpected dependency: {dll}')
        def call(arg):
            return subprocess.run([exe, arg], cwd=work, env=env, capture_output=True, timeout=15)
        ver, help_text, invalid = call('--version'), call('--help'), call('--unknown-option')
        if ver.returncode or ver.stdout.decode('utf-8').strip() != expected:
            raise RuntimeError(f'incorrect build label or exit status: {ver.returncode}, {ver.stdout!r}')
        if help_text.returncode or b'--profile-dir' not in help_text.stdout or invalid.returncode != 2:
            raise RuntimeError('invalid CLI contract')
        # The desktop/CLI checks compare the compiled label, not a copied file name.
        if list(Path(work).iterdir()):
            raise RuntimeError('CLI unexpectedly wrote to the clean profile')
    print(expected, 'version/help/error paths verified')


if __name__ == '__main__':
    main()
