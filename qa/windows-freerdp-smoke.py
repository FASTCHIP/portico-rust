"""Check X.224 and TLS pinning against a credential-free FreeRDP listener.
Windows only. Test trust is an explicit DER leaf in a disposable profile;
private keys stay in the temporary fixture directory.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
# Expected QA server SDK; none of these libraries ship with the Rust executable.
PINS = {
    'bin/openssl.exe': 'a4d021f6be829c4f95e0047d39a8e6c68c7ef3bd4adaed0b3a83388fda83723b',
    'bin/libfreerdp3.dll': '545e807fc42261a4487760ee3c9663d1dc3db34295cde4bbbf2c1f8aa504d3f8',
    'bin/libwinpr3.dll': '8ab0429f9a89738cb3968c7653942a4299927df353f65b7a0ef118ef476de7c9',
    'bin/libcrypto-3-x64.dll': '4d2e724eb852f78ec0adbd1b7265325f79f503c9572658a26434f27f0cedb051',
    'bin/libssl-3-x64.dll': 'b0aaaab67558716ea8cb03516d0e83ab92d1c0e3ddfc774c466032053f8b2331',
    'lib/ossl-modules/legacy.dll': 'bbe224df64e6c834c2df4a4505d0af3826b951d78a93cff4429d2dd6ae41ae44',
}

def sha(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

def tree_state(root):
    return {p.relative_to(root).as_posix(): None if p.is_dir() else sha(p)
            for p in root.rglob('*')}

def peer_counts(log):
    events = log.read_text('utf8', errors='replace').splitlines()
    return {'connections': events.count('QA_STAGE 1'),
            'logins': sum(line.startswith('QA_LOGIN') for line in events),
            'ready': sum(line.startswith('QA_READY') for line in events)}

def make_leaf(box, name, sdk, cfg, env, pin):
    leaf = box / name
    leaf.mkdir()
    openssl = sdk / 'bin/openssl.exe'
    subprocess.run([openssl, 'req', '-new', '-newkey', 'rsa:2048', '-x509', '-nodes', '-sha256',
                    '-keyout', leaf/'server.key', '-out', leaf/'server.crt',
                    '-subj', '/CN=localhost', '-days', '1', '-config', cfg], check=True,
                   cwd=box, env=env, capture_output=True, timeout=15)
    subprocess.run([openssl, 'x509', '-in', leaf/'server.crt', '-outform', 'DER', '-out', pin],
                   check=True, cwd=box, env=env, capture_output=True, timeout=15)
    return leaf

def install_leaf(leaf, box):
    for name in ('server.key', 'server.crt'):
        (leaf / name).replace(box / name)

def run(app, sdk, gcc, work, runtime):
    for rel, expected in PINS.items():
        if sha(sdk / rel) != expected:
            raise RuntimeError('QA SDK hash mismatch: ' + rel)
    lock = json.loads((ROOT / 'qa/fixture/runtime-lock.win32-x64.json').read_text('utf-8'))
    required = lock['files']
    actual = {p.relative_to(runtime).as_posix() for p in runtime.rglob('*') if p.is_file()}
    if actual != set(required) or any(sha(runtime / f) != digest for f, digest in required.items()):
        raise RuntimeError('test peer DLL directory does not match the pinned runtime')
    with tempfile.TemporaryDirectory(prefix='portico-rdp-', dir=work) as directory:
        box = Path(directory)
        home = box / 'home'
        roaming = home / 'AppData/Roaming'
        local = home / 'AppData/Local'
        roaming.mkdir(parents=True)
        local.mkdir(parents=True)
        sys32 = Path(os.environ['SystemRoot']) / 'System32'
        env = {k: v for k, v in os.environ.items() if k.upper() in {
            'SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE', 'OS', 'COMSPEC', 'PATHEXT', 'PROGRAMFILES',
            'PROGRAMFILES(X86)', 'PROGRAMW6432', 'PROGRAMDATA', 'NUMBER_OF_PROCESSORS', 'PROCESSOR_ARCHITECTURE',
        }}
        env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(roaming), LOCALAPPDATA=str(local),
                   TEMP=directory, TMP=directory, TMPDIR=directory, PATH=str(sys32))
        peer = box / 'fixture.exe'
        subprocess.run([gcc, '-std=c17', '-D__STDC_NO_THREADS__=1', '-Werror=implicit-function-declaration',
                        '-O2', '-I'+str(sdk/'include/freerdp3'), '-I'+str(sdk/'include/winpr3'),
                        '-L'+str(sdk/'lib'), ROOT/'qa/fixture/wheel-peer.c', '-o', peer,
                        '-lfreerdp3', '-lwinpr3', '-lws2_32'], check=True, cwd=box, timeout=40,
                       env={**env, 'PATH': os.pathsep.join(map(str, (gcc.parent, sys32)))})
        cfg = box / 'server.cnf'
        cfg.write_text('[req]\ndistinguished_name=dn\nx509_extensions=leaf\n[dn]\n'
                       '[leaf]\nbasicConstraints=critical,CA:false\n'
                       'keyUsage=critical,digitalSignature,keyEncipherment\n'
                       'extendedKeyUsage=serverAuth\n'
                       'subjectAltName=DNS:localhost,IP:127.0.0.1\n', encoding='ascii')
        server_env = {**env, 'PATH': os.pathsep.join(map(str, (sdk/'bin', sys32))),
                      'OPENSSL_CONF': str(cfg), 'OPENSSL_MODULES': str(sdk/'lib/ossl-modules'),
                      'WINPR_NATIVE_SSPI': '0', 'WLOG_LEVEL': 'WARN'}
        profile_a = home / 'trust-A'
        profile_b = home / 'trust-B'
        for profile in (profile_a, profile_b):
            profile.mkdir()
        pin_a = profile_a / 'server-cert.der'
        pin_b = profile_b / 'server-cert.der'
        leaf_a = make_leaf(box, 'leaf-A', sdk, cfg, server_env, pin_a)
        leaf_b = make_leaf(box, 'leaf-B', sdk, cfg, server_env, pin_b)
        if sha(pin_a) == sha(pin_b):
            raise RuntimeError('the two QA leaf certificates must differ')
        expected_home = tree_state(home)
        install_leaf(leaf_a, box)
        (box / 'qa.sam').touch()  # deliberately no accounts
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        log = box / 'peer.log'
        modes = []
        tls = []
        attempted = 0

        def invoke(command, *args):
            nonlocal attempted
            attempted += 1
            return subprocess.run([app, command, str(port), *args], cwd=box, env=env,
                                  capture_output=True, text=True, timeout=10)

        def check_step(label):
            if tree_state(home) != expected_home:
                raise RuntimeError(f'{label}: synthetic profile or trust changed')
            if peer_counts(log) != {'connections': attempted, 'logins': 0, 'ready': 0}:
                raise RuntimeError(f'{label}: peer did not corroborate one unauthenticated accept')

        with log.open('xb') as output:
            peer_env = {**server_env, 'PATH': os.pathsep.join(map(str, (runtime, sys32))),
                        'OPENSSL_MODULES': str(runtime/'ossl-modules')}
            srv = subprocess.Popen([peer, str(port)], cwd=box, env=peer_env, stdout=output, stderr=output)
            try:
                for _ in range(120):
                    if srv.poll() is not None:
                        raise RuntimeError(f'fixture exited before bind ({srv.returncode})')
                    if 'QA_LISTEN 127.0.0.1' in log.read_text('utf8', errors='replace'):
                        break
                    time.sleep(.05)
                else:
                    raise RuntimeError('fixture did not bind loopback')
                for _ in range(2):
                    r = invoke('negotiate-loopback')
                    hit = re.fullmatch(rf'RDP_NEGOTIATED endpoint=127\.0\.0\.1:{port} mode=(HYBRID(?:_EX)?) authenticated=false', r.stdout.strip())
                    if r.returncode != 0 or not hit:
                        raise RuntimeError(f'unexpected X.224 result: exit={r.returncode}')
                    check_step('X.224')
                    modes.append(hit[1])

                for label, served, profile, accept in (
                    ('initial', 'A', profile_a, True),
                    ('repeat', 'A', profile_a, True),
                    ('rotated', 'B', profile_a, False),
                    ('control', 'B', profile_b, True),
                ):
                    if label == 'rotated':
                        # The peer loads these files in its synchronous accept callback.
                        # No restart, probe or trust change between the A and B connections.
                        install_leaf(leaf_b, box)
                    r = invoke('tls-loopback', profile)
                    hit = re.fullmatch(rf'RDP_TLS_VERIFIED endpoint=127\.0\.0\.1:{port} '
                                       rf'mode=(HYBRID(?:_EX)?) certificate=pinned authenticated=false',
                                       r.stdout.removesuffix('\n'))
                    if accept and r.returncode == 0 and hit:
                        observation = {'exit': 0, 'certificate': 'pinned', 'mode': hit[1]}
                    elif (not accept and r.returncode == 1 and not r.stdout
                          and r.stderr.startswith('RDP_TLS_REJECTED')):
                        observation = {'exit': 1, 'certificate': 'rejected', 'stdout_empty': True,
                                       'stderr_prefix': 'RDP_TLS_REJECTED'}
                    else:
                        raise RuntimeError(f'unexpected TLS {label} result: exit={r.returncode}, '
                                           f'stdout={r.stdout[:240]!r}, stderr={r.stderr[:240]!r}')
                    check_step(f'TLS {label}')
                    tls.append({'step': label, 'server_leaf': served,
                                'trust_leaf': 'A' if profile == profile_a else 'B', **observation})
                if srv.poll() is not None:
                    raise RuntimeError(f'fixture exited unexpectedly ({srv.returncode})')
            except (RuntimeError, subprocess.SubprocessError) as error:
                raise RuntimeError(f'{error}; X.224 verified={modes}; TLS verified={len(tls)}; '
                                   f'peer={peer_counts(log)}') from None
            finally:
                if srv.poll() is None:
                    srv.terminate()
                try:
                    srv.wait(5)
                except subprocess.TimeoutExpired:
                    srv.kill()
                    srv.wait(5)
        check_step('final')
        return {'peer': 'FreeRDP', 'address': '127.0.0.1', 'port': port, 'selections': modes,
                'tls': tls, 'profiles_unchanged': True, **peer_counts(log), 'client_sha256': sha(app)}

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ('client', 'sdk', 'gcc', 'work', 'runtime'):
        parser.add_argument('--'+flag, required=True, type=lambda s: Path(s).resolve(strict=True))
    a = parser.parse_args()
    if os.name != 'nt':
        parser.error('requires Windows, Python >=3.11, MinGW and the pinned FreeRDP test SDK')
    print(json.dumps(run(a.client, a.sdk, a.gcc, a.work, a.runtime), sort_keys=True))
