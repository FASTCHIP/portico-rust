"""Restore the original SSH graph under distinct Cargo source IDs (no Rust source changes).
Re-run with --check before building a release. Never write into a Cargo registry or overwrite a changed tree.
"""
import argparse
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import os
import tarfile
import tempfile
import subprocess
from urllib.request import urlopen

ROOT=Path(__file__).resolve().parents[1]
# Versions and SHA-256 from the accepted r3 Cargo.lock, not inferred from a local directory.
LOCK={'eframe':('0.35.0','8dc8234e2f681b2afd2b2e8c332fa614de2fddbdcb28d0acf5c420449682ea90',()),
      'russh':('0.65.4','569d8c45e20c123af2fc5ecb4803fde0a98572449ba4c24ed97741d7b02fedf7',('rsa','pkcs1')),
      'ssh-key':('0.7.0-rc.12','0701b552e6bd8f13a6e07bde25307c32d7daad80a79b65832d110c0416e7b638',('rsa',)),
      'rsa':('0.10.0','23e77fd77e0dea28b3011fd62d15445b7de7959333b0276d930e03be0f755699',('pkcs1',)),
      'pkcs1':('0.8.0','6250dd7321adbe93d12b750aee0ced159fd13e77f625edcdf1cb6f83cd99f650',())}

def check(ok,msg):
    if not ok:raise RuntimeError(msg)

def material(cargo,base,online,name):
    version,checksum,edges=LOCK[name];prefix=f'{name}-{version}';file=prefix+'.crate'
    archives=sorted((cargo/'registry/cache').glob('*/'+file))+[base/'archives'/file]
    local=next((x for x in archives if x.is_file()),None)
    if local:data=local.read_bytes()
    else:
        check(online,'missing archive (restore with --download): '+file)
        with urlopen(f'https://static.crates.io/crates/{name}/{file}',timeout=30) as resp:data=resp.read(8*1024*1024+1)
    check(hashlib.sha256(data).hexdigest()==checksum,'archive checksum mismatch: '+file)
    if not local:
        local=base/'archives'/file;local.parent.mkdir(exist_ok=True,parents=True)
        with local.open('xb') as f:f.write(data)
    files={}
    with tarfile.open(fileobj=io.BytesIO(data),mode='r:gz') as arc:
        for member in arc:
            if member.isdir():continue
            p=PurePosixPath(member.name);check(member.isfile() and p.parts[0]==prefix and len(p.parts)>1 and '..' not in p.parts and '\\' not in member.name and ':' not in member.name and not p.is_absolute(),'unsafe archive member')
            key=PurePosixPath(*p.parts[1:]).as_posix();check(key not in files,'duplicate archive member');files[key]=arc.extractfile(member).read()
    if name == 'eframe':
        source = 'src/native/glow_integration.rs'
        patches = ROOT/'tools/patches'
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)/source
            out.parent.mkdir(parents=True)
            out.write_bytes(files[source])
            # Canonical LF input even on Git for Windows with autocrlf enabled.
            delta = (patches/'eframe-child-accesskit.patch').read_text(encoding='utf8').encode()
            subprocess.run(['git', '-c', 'core.autocrlf=false', 'apply', '--no-index', '--whitespace=nowarn', '-'], cwd=tmp, input=delta, check=True)
            files[source] = out.read_bytes()
            check(hashlib.sha256(files[source]).hexdigest() == '492691c484ef435561f1b9961a65123eb59e1445cb2994d302cab4e7b25d0774', 'unexpected patched eframe bytes')
        files.pop('.cargo_vcs_info.json')
        files['PORTICO-PATCH.md'] = (patches/'PORTICO-PATCH.md').read_text(encoding='utf8').encode()
    manifest=files['Cargo.toml'];
    for child in edges:
        marker=f'[dependencies.{child}]'.encode();check(manifest.count(marker)==1,'source manifest drift: '+prefix)
        manifest=manifest.replace(marker,marker+f'\npath = "../{child}-{LOCK[child][0]}"'.encode())
    files['Cargo.toml']=manifest;return prefix,files

def restore(cargo,base,verify,online):
    count=0
    for name in LOCK:
        prefix,files=material(cargo,base,online,name);dest=base/prefix
        if not dest.exists():
            check(not verify,'missing prepared source '+prefix);base.mkdir(exist_ok=True,parents=True)
            with tempfile.TemporaryDirectory(dir=base,prefix='restore-') as tmp:
                tree=Path(tmp)/prefix;tree.mkdir()
                for key,data in files.items():
                    out=tree/key;out.parent.mkdir(exist_ok=True,parents=True);out.write_bytes(data)
                tree.rename(dest)
        check(not dest.is_symlink() and dest.is_dir(),'invalid source directory');actual=set()
        for f in dest.rglob('*'):
            check(not f.is_symlink() and not (hasattr(f,'is_junction') and f.is_junction()),'symlink in source copy')
            if f.is_file():actual.add(f.relative_to(dest).as_posix())
        check(actual==set(files),'extra/missing vendored source: '+prefix)
        for key,b in files.items():check((dest/key).read_bytes()==b,'source content mismatch: '+prefix+'/'+key)
        count+=len(files)
    return {'verified_packages':len(LOCK),'verified_files':count,'manifest_path_edges':sum(len(v[2]) for v in LOCK.values())}

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--cargo-home',type=Path,default=Path(os.environ.get('CARGO_HOME',Path.home()/'.cargo')));p.add_argument('--check',action='store_true');p.add_argument('--download',action='store_true');a=p.parse_args();print(json.dumps(restore(a.cargo_home,ROOT/'.cargo-vendor',a.check,a.download)))
if __name__=='__main__':main()
