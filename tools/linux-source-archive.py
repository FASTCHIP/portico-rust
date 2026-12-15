"""Build or check RPM Source0 against this prepared workspace (Python 3.11+).

Run tools/prepare-rdp-deps.py --check first. No registry, Source1 (vendor),
Source2 (notices), QA fixtures or build directories are read from the archive.
"""
import argparse
import gzip
import hashlib
import io
from pathlib import Path
import re
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PREFIX = 'portico-src/'  # packaging/linux/portico.spec: %setup -n portico-src
REQUIRED = (
    'Cargo.toml', 'Cargo.lock', 'LICENSE', 'PREVIEW_BUILD', 'packaging/linux/portico.desktop',
    'crates/portico-app/build.rs', 'crates/portico-app/portico.rc',
    'crates/portico-app/src/main.rs', 'crates/portico-rdp/src/main.rs',
    'crates/portico-desktop/assets/portico.ico', 'crates/portico-desktop/assets/portico.png',
    'crates/portico-desktop/assets/session-icons.png',
    'crates/portico-desktop/assets/fonts/Cantarell-VF.otf',
    'crates/portico-desktop/assets/fonts/LICENSE-OFL-1.1.txt',
    'crates/portico-desktop/assets/fonts/SOURCE.md',
)


def checked(path):
    # Reject directory links too, before reading a manifest or descending into src.
    if path.resolve(strict=True) != path or not path.is_relative_to(ROOT):
        raise ValueError(f'not a local source: {path}')
    return path


def sources(directory):
    for path in checked(directory).iterdir():
        if checked(path).is_dir():
            yield from sources(path)
        elif path.suffix == '.rs':
            yield path


def files():
    manifest = tomllib.loads(checked(ROOT / 'Cargo.toml').read_text(encoding='utf8'))
    selected = {ROOT / name for name in REQUIRED}
    for member in manifest['workspace']['members']:
        if not re.fullmatch(r'crates/portico-[a-z-]+', member):
            raise ValueError(f'unexpected workspace member: {member}')
        crate = checked(ROOT / member)
        selected.update((crate / 'Cargo.toml', crate / 'src/lib.rs'))
        selected.update(sources(crate / 'src'))

    for name, patch in manifest['patch']['crates-io'].items():
        path = patch.get('path', '')
        if not re.fullmatch(r'\.cargo-vendor/[a-zA-Z0-9_-]+-[0-9][a-zA-Z0-9.+_-]*', path):
            raise ValueError(f'unexpected patch path for {name}: {path}')
        crate = checked(ROOT / path)
        cargo = checked(crate / 'Cargo.toml')
        package = tomllib.loads(cargo.read_text(encoding='utf8'))
        if package['package']['name'] != name or package.get('lib', {}).get('path', 'src/lib.rs') != 'src/lib.rs':
            raise ValueError(f'unexpected library in {path}')
        selected.update((cargo, crate / 'src/lib.rs'))
        selected.update(sources(crate / 'src'))
        for extra in ('build.rs', 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE', 'PORTICO-PATCH.md'):
            if (crate / extra).exists():
                selected.add(crate / extra)
        if name == 'eframe':
            selected.add(crate / 'data/icon.png')
    return sorted(checked(path) for path in selected)


def contents():
    result = {}
    for path in files():
        if not path.is_file() or not path.stat().st_size:
            raise ValueError(f'missing or empty input: {path}')
        result[PREFIX + path.relative_to(ROOT).as_posix()] = path.read_bytes()
    return result


def create(output, expected):
    with output.open('xb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', mtime=0, filename='') as gz:
        with tarfile.open(fileobj=gz, mode='w|') as archive:
            for name, data in expected.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                entry.mode = 0o644
                archive.addfile(entry, io.BytesIO(data))


def verify(output, expected):
    # Compare with the checkout, never with a list supplied by the archive itself.
    missing = set(expected)
    # tarfile stops at the first end block. Read gzip to EOF to verify the
    # trailer too; bound expansion by the known files plus header/padding space.
    limit = sum(map(len, expected.values())) + 2048 * len(expected) + tarfile.RECORDSIZE
    with gzip.open(output, 'rb') as gz:
        raw = gz.read(limit + 1)
    if len(raw) > limit:
        raise ValueError('oversized Source0')
    with tarfile.open(fileobj=io.BytesIO(raw), mode='r:') as archive:
        for entry in archive:
            name = entry.name
            if name not in missing or entry.type != tarfile.REGTYPE or entry.mode != 0o644:
                raise ValueError(f'unexpected or duplicate entry: {name}')
            data = expected[name]
            if entry.size != len(data):
                raise ValueError(f'wrong size: {name}')
            reader = archive.extractfile(entry)
            if reader is None or reader.read() != data:
                raise ValueError(f'wrong content: {name}')
            missing.remove(name)
        trailer = raw[archive.offset:]
        if len(trailer) < 2 * tarfile.BLOCKSIZE or any(trailer):
            raise ValueError('incomplete or unexpected tar trailer')
    if missing:
        raise ValueError(f'missing entry: {min(missing)}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true', help='check an existing Source0 without extracting it')
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    try:
        expected = contents()
        if not args.check:
            create(args.output, expected)
        verify(args.output, expected)
        with args.output.open('rb') as raw:
            print(len(expected), 'source files', hashlib.file_digest(raw, 'sha256').hexdigest())
    except (OSError, ValueError, KeyError, tarfile.TarError, EOFError) as exc:
        parser.error(str(exc))


if __name__ == '__main__':
    main()
