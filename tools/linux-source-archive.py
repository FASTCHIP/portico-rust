"""Prepare private Source0 from the workspace without including build products, profiles or QA fixtures.
Source1 (locked dependencies) and Source2 (reviewed notices) are separate build inputs.
"""
import argparse,gzip,hashlib,io,os,tarfile,tomllib
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
def files():
    root=ROOT; selected={root/k for k in ('Cargo.toml','Cargo.lock','LICENSE','PREVIEW_BUILD','packaging/linux/portico.desktop')}
    for member in tomllib.loads((root/'Cargo.toml').read_text())['workspace']['members']:
        crate=root/member;selected.add(crate/'Cargo.toml');selected.update((crate/'src').rglob('*.rs'))
    # The desktop compiles both PNGs with include_bytes! on *every* target.
    # Keep the optional Windows resource inputs together with their build script.
    selected.update(root/path for path in (
        'crates/portico-app/build.rs', 'crates/portico-app/portico.rc',
        'crates/portico-desktop/assets/portico.ico', 'crates/portico-desktop/assets/portico.png',
        'crates/portico-desktop/assets/session-icons.png',
        'crates/portico-desktop/assets/fonts/Cantarell-VF.otf',
        'crates/portico-desktop/assets/fonts/LICENSE-OFL-1.1.txt',
        'crates/portico-desktop/assets/fonts/SOURCE.md',
        '.cargo-vendor/eframe-0.35.0/data/icon.png', '.cargo-vendor/eframe-0.35.0/PORTICO-PATCH.md',
    ))
    for name in ('eframe-0.35.0','pkcs1-0.8.0','rsa-0.10.0','russh-0.65.4','ssh-key-0.7.0-rc.12'):
        crate=root/'.cargo-vendor'/name
        assert (crate/'src/lib.rs').is_file()
        selected.update(p for p in crate.iterdir() if p.is_file() and (p.name in ('Cargo.toml','build.rs') or p.name.upper().startswith(('README','LICENSE','COPYING','NOTICE'))));selected.update(p for p in (crate/'src').rglob('*') if p.is_file())
    return sorted(selected)
def main():
    if not __debug__:raise SystemExit('assertions required')
    p=argparse.ArgumentParser();p.add_argument('output',type=Path);out=p.parse_args().output
    entries=files();assert all(f.is_file() and not f.is_symlink() and f.resolve().is_relative_to(ROOT) for f in entries);dig={}
    with out.open('xb') as raw,gzip.GzipFile(fileobj=raw,mode='wb',mtime=0,filename='') as gz,tarfile.open(fileobj=gz,mode='w|') as t:
        for f in entries:
            data=f.read_bytes();name='portico-src/'+f.relative_to(ROOT).as_posix();entry=tarfile.TarInfo(name);entry.size=len(data);entry.mode=0o644;t.addfile(entry,io.BytesIO(data));dig[name]=hashlib.sha256(data).digest()
    with tarfile.open(out,'r:gz') as t:
        assert len(t.getmembers())==len(dig) and {m.name for m in t}==set(dig);assert all(hashlib.sha256(t.extractfile(m).read()).digest()==dig[m.name] for m in t)
    print(len(dig),'source files',hashlib.sha256(out.read_bytes()).hexdigest())
if __name__=='__main__':main()
