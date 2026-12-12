"""Verify a local Portico Windows preview ZIP and replay GUI acceptance from its extracted EXE.
Supports preview-r4 (default) and preview-r5; r5 adds the appearance and interactive SSH suites.
One foreground test at a time; helpers, certificates and accounts belong only to the loopback fixtures.
A manifest-only pass never produces a release approval. Does not publish or overwrite any release.
"""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess as sp
import sys
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
SHA = re.compile(r'[a-f0-9]{64}')
REVISION = re.compile(r'(?:preview-r[1-9][0-9]*|desktop-preview[.][1-9][0-9]*(?:-dev)?)')
BACKSLASH = chr(92)

def check(value, error):
    if not value:
        raise ValueError(error)

def sha(file):
    with file.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

def module(name, file):
    spec = importlib.util.spec_from_file_location(name, HERE/file)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

def revision_number(revision):
    check(isinstance(revision, str) and REVISION.fullmatch(revision), 'expected revision must look like preview-rN')
    return 5 if revision.startswith('desktop-preview.') else int(revision.removeprefix('preview-r'))

def font_expectation():
    # Canonical Cantarell record and notice bytes from the audited asset the packager embeds.
    files = {}
    record = module('portico_release_verify', 'package-windows-preview.py').bundled_font_notices(files)
    return record, files

def verify_index(idx, revision, font=None):
    check(idx.get('revision') == revision, 'archive revision differs from the expected revision')
    check(idx.get('build_label') == f"Portico Rust {idx.get('version')} ({revision})", 'build label disagrees with release revision')
    fonts = idx.get('embedded_fonts')
    if fonts is None:
        check(revision_number(revision) < 5, 'missing embedded Cantarell notice')
        return
    check(isinstance(fonts, list) and len(fonts) == 1 and isinstance(font, dict), 'unexpected embedded font list')
    check(fonts[0] == font, 'embedded Cantarell record differs from the audited OFL asset')
    check(font.get('license') == 'OFL-1.1', 'embedded font is not declared OFL-1.1')

def verify_font_bytes(manifest, files, read, notice):
    for name, data in sorted(files.items()):
        check(manifest.get(name) == hashlib.sha256(data).hexdigest(), 'Cantarell notice missing from manifest')
        check(read(name) == data, 'Cantarell OFL notice differs from the audited asset')
    body = read(notice)
    check(b'SIL Open Font License' in body and b'SIL OPEN FONT LICENSE' in body and b'Version 1.1' in body,
          'not the real OFL 1.1 Cantarell text')

def verify_zip(archive, wanted_zip, wanted_exe, dest, expected_revision='preview-r4'):
    revision_number(expected_revision)
    check(SHA.fullmatch(wanted_zip) and SHA.fullmatch(wanted_exe), 'two exact lowercase SHA-256 values required')
    check(sha(archive) == wanted_zip, 'ZIP hash mismatch')
    with zipfile.ZipFile(archive) as z:
        names = z.namelist()
        check(1 <= len(names) <= 8192 and len({n.casefold() for n in names}) == len(names), 'unexpected ZIP layout')
        for info in z.infolist():
            n = info.filename
            check(not n.startswith('/') and BACKSLASH not in n and ':' not in n and
                  all(s and s not in ('.','..') and not s.endswith(('.',' ')) for s in n.split('/')) and
                  not info.is_dir() and info.file_size < 128*1024*1024, 'invalid ZIP member')
        check(sum(i.file_size for i in z.infolist()) < 512*1024*1024, 'archive too large')
        check(z.testzip() is None, 'ZIP CRC mismatch')
        check({'portico.exe','README-ru.md','LICENSE-Portico.txt','NOTICE-INDEX.json','FILES.sha256'} <= set(names),
              'unexpected release contents')
        manifest = {}
        for line in z.read('FILES.sha256').decode('utf-8').splitlines():
            digest, n = line.split('  ', 1)
            check(SHA.fullmatch(digest) and n not in manifest, 'malformed manifest')
            manifest[n] = digest
        check(set(manifest) == set(names)-{'FILES.sha256'}, 'manifest coverage mismatch')
        check(manifest.get('portico.exe') == wanted_exe and [n for n in names if n.lower().endswith(('.exe','.dll','.pdb'))] == ['portico.exe'], 'unexpected or extra program')
        check(set(names) - {n for n in names if n.startswith('notices/')} ==
              {'portico.exe','README-ru.md','LICENSE-Portico.txt','NOTICE-INDEX.json','FILES.sha256'}, 'unexpected release contents')
        idx = json.loads(z.read('NOTICE-INDEX.json'))
        font, files = font_expectation() if 'embedded_fonts' in idx else (None, {})
        verify_index(idx, expected_revision, font)
        if files:
            verify_font_bytes(manifest, files, z.read, font['notice'])
        for name in names:
            data = z.read(name)
            if name in manifest:
                check(hashlib.sha256(data).hexdigest() == manifest[name], 'member hash mismatch: '+name)
            where = dest.joinpath(*PurePosixPath(name).parts)
            where.parent.mkdir(exist_ok=True, parents=True)
            with where.open('xb') as f:
                f.write(data)
    check(sha(dest/'portico.exe') == wanted_exe, 'extracted program identity mismatch')
    packages = idx['packages']
    check(packages and len(packages) == len({(p['name'],p['version']) for p in packages}), 'invalid dependency index')
    for p in packages:
        check(p['notices'] and SHA.fullmatch(p['cargo_checksum']) and all(n['file'].startswith('notices/') and
              manifest.get(n['file']) == n['sha256'] for n in p['notices']), 'missing dependency notice')
    pack = module('portico_release_verify', 'package-windows-preview.py')
    check(pack.import_table((dest/'portico.exe').read_bytes()) == idx['pe_imported_dlls'], 'PE import list changed')
    return {'revision':expected_revision, 'version':idx['build_label'], 'archive_sha256':wanted_zip, 'exe_sha256':wanted_exe,
            'members':len(names), 'manifest_verified_files':len(manifest), 'dependency_components':len(packages)}

def true_flags(flags, suite):
    check(isinstance(flags, dict) and flags, suite+' evidence returned no named gates')
    check(all(isinstance(k, str) and k and v is True for k, v in flags.items()), suite+' evidence is not a dict of true flags')
    return flags

def check_appearance(path, exe, exe_hash, evidence):
    check(callable(evidence), 'packager lacks appearance_evidence')
    flags = true_flags(evidence(path, exe_hash), 'appearance')
    report = json.loads(path.read_text('utf-8'))
    check(report.get('status') == 'passed' and report.get('exe_sha256') == exe_hash, 'appearance report belongs to another executable')
    images = report.get('running_images')
    check(isinstance(images, list) and len(images) == 2, 'appearance did not record both owned windows')
    expected = os.path.normcase(str(exe.resolve()))
    for image in images:
        check(isinstance(image, dict) and type(image.get('pid')) is int and image['pid'] > 0, 'invalid appearance process')
        check(image.get('sha256') == exe_hash, 'appearance window ran a different EXE')
        shown = Path(str(image.get('image')))
        check(shown.is_absolute() and shown.name.casefold() == 'portico.exe', 'appearance recorded an unexpected image path')
        check('target' not in {part.casefold() for part in shown.parts}, 'appearance recorded the build tree, not the extracted EXE')
        check(os.path.normcase(str(shown.resolve())) == expected, 'appearance window did not run from the extracted EXE')
    return flags

def check_interactive(path, exe_hash, evidence):
    check(callable(evidence), 'packager lacks interactive_evidence')
    flags = true_flags(evidence(path, exe_hash), 'interactive')
    report = json.loads(path.read_text('utf-8'))
    check(report.get('status') == 'passed' and report.get('exe_sha256') == exe_hash, 'interactive report belongs to another executable')
    checks = report.get('checks')
    check(isinstance(checks, dict) and len(checks) >= 6 and
          all(isinstance(v, dict) and isinstance(v.get('wire'), dict) for v in checks.values()), 'interactive scenarios incomplete')
    return flags

def parser():
    p = argparse.ArgumentParser(description=__doc__)
    for a in ('archive','work','evidence'):
        p.add_argument('--'+a, required=True,type=Path)
    for a in ('expected-exe-sha256','expected-zip-sha256'):
        p.add_argument('--'+a, required=True)
    p.add_argument('--expected-revision',default='preview-r4')
    for a in ('seed','rdp-seed','interactive-seed','node','sdk','runtime','gcc','ssh2'):
        p.add_argument('--'+a,type=Path)
    p.add_argument('--manifest-only',action='store_true')
    return p

def prepare(p, a):
    number = revision_number(a.expected_revision)
    a.archive = a.archive.resolve(strict=True)
    a.work = a.work.resolve(); a.work.mkdir(parents=True,exist_ok=True)
    if not a.manifest_only:
        for key in ['seed','rdp_seed','node','sdk','runtime','gcc'] + (['interactive_seed','ssh2'] if number >= 5 else []):
            path=getattr(a,key)
            if path is None:p.error('missing --'+key.replace('_','-'))
            setattr(a,key,path.resolve(strict=True))
    return number

def suites(a, exe, number):
    cases = [('rdp','windows-rdp-window.py',['--exe',exe,'--seed',a.rdp_seed,'--sdk',a.sdk,'--runtime',a.runtime,'--gcc',a.gcc]),
             ('main','windows-desktop-smoke.py',['--exe',exe,'--seed',a.seed,'--node',a.node]),
             ('term','windows-terminal-workspace.py',['--exe',exe,'--capture']),
             ('ssh','windows-ssh-pane-layout.py',['--exe',exe,'--seed',a.seed,'--node',a.node]),
             ('telnet','windows-telnet-pane-replies.py',['--exe',exe]),
             ('formats','windows-interchange-formats.py',['--archive',a.archive,'--archive-sha256',a.expected_zip_sha256,'--exe-sha256',a.expected_exe_sha256,'--seed',a.seed,'--node',a.node])]
    if number >= 5:
        cases += [('appearance','windows-appearance.py',['--exe',exe,'--seed',a.seed,'--node',a.node]),
                  ('interactive','windows-ssh-interactive-window.py',['--exe',exe,'--seed',a.interactive_seed,'--node',a.node,'--ssh2',a.ssh2])]
    return cases

def save(path, value):
    tmp = path.with_suffix('.partial')
    tmp.write_text(json.dumps(value, ensure_ascii=False, indent=2)+'\n', encoding='utf-8')
    tmp.replace(path)

def main():
    if not __debug__ or sys.platform != 'win32':
        raise SystemExit('Windows without Python optimisation is required')
    p = parser(); a = p.parse_args()
    number = prepare(p, a)
    a.evidence = a.evidence.resolve(); a.evidence.mkdir(parents=True,exist_ok=False)
    result={'status':'running', 'suites':{}, 'window_gates':{}}
    out=a.evidence/'acceptance.json'
    try:
        with tempfile.TemporaryDirectory(prefix='portico-unpacked-verified-',dir=a.work) as td:
            home=Path(td); result['package']=verify_zip(a.archive,a.expected_zip_sha256,a.expected_exe_sha256,home,a.expected_revision)
            exe=home/'portico.exe'
            qa=module('portico_isolated_qa','windows-desktop-smoke.py')
            env=qa.child_env(home/'verify-cli')
            v=sp.run([exe,'--version'],cwd=home,env=env,stdout=sp.PIPE,stderr=sp.DEVNULL,timeout=10,
                     encoding='utf-8',check=True,creationflags=sp.CREATE_NO_WINDOW).stdout.strip()
            check(v==result['package']['version'], 'unpacked CLI version differs from index')
            if a.manifest_only:
                result['status']='manifest-only-passed'; save(out,result);print(json.dumps(result['package']));return
            release=module('portico_final_gates','package-windows-preview.py')
            for name,script,flags in suites(a,exe,number):
                suite = a.evidence/name
                child=sp.run([sys.executable,'-B',HERE/script,*flags,'--work',a.work,'--evidence',suite],
                             cwd=HERE.parent,stdout=sp.DEVNULL,stderr=sp.PIPE,timeout=240,creationflags=sp.CREATE_NO_WINDOW)
                check(child.returncode==0, f'{name} failed: see {suite}/results.json; exit {child.returncode}')
                file=suite/'results.json';data=json.loads(file.read_text('utf-8'))
                check(data['status']=='passed' and data['exe_sha256']==a.expected_exe_sha256, name+' evidence has wrong exe hash or status')
                named=None
                if name=='appearance':
                    named=check_appearance(file,exe,a.expected_exe_sha256,getattr(release,'appearance_evidence',None))
                elif name=='interactive':
                    named=check_interactive(file,a.expected_exe_sha256,getattr(release,'interactive_evidence',None))
                count=len(named) if named is not None else len(data['verified_gates'] if name=='rdp' else data['gates'] if name=='formats' else data['checks'])
                check(count>0, name+' empty report');result['window_gates'][name]=count
                if named is not None: result.setdefault('gate_names',{})[name]=sorted(named)
                result['suites'][name]={'report':name+'/results.json','sha256':sha(file)};save(out,result)
            release.rdp_evidence(a.evidence/'rdp/results.json',a.expected_exe_sha256)
            release.terminal_evidence(a.evidence/'term/results.json',a.evidence/'ssh/results.json',a.expected_exe_sha256)
            main_report=json.loads((a.evidence/'main/results.json').read_text('utf-8'))
            about=main_report['checks']['package_version_matches_native_about']
            check(about['label']==v and about['revision']==a.expected_revision,'About disagrees with ZIP')
            fmt=json.loads((a.evidence/'formats/results.json').read_text('utf-8'))
            check(fmt['archive_sha256']==a.expected_zip_sha256 and fmt['server_connections']==0,'formats suite did not test this ZIP offline')
            if number>=5:
                check(set(result['window_gates'])=={'rdp','main','term','ssh','telnet','formats','appearance','interactive'},'r5 requires all eight window suites')
            result['window_gates_total']=sum(result['window_gates'].values());result['status']='passed';save(out,result)
    except Exception as e:
        result.update(status='failed',reason=str(e));save(out,result);raise
    print(json.dumps({'status':'passed','revision':a.expected_revision,'archive_sha256':a.expected_zip_sha256,'exe_sha256':a.expected_exe_sha256,'gates':result['window_gates']},ensure_ascii=False))

if __name__=='__main__':main()