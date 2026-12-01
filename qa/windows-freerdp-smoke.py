"""Run the Rust bootstrap against a real, credential-free FreeRDP listener.
Windows only. A disposable certificate is needed by the independent server;
this test does not trust it or authenticate. Its private key is never exported.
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
        cfg.write_text('[req]\ndistinguished_name=dn\n[dn]\n', encoding='ascii')
        server_env = {**env, 'PATH': os.pathsep.join(map(str, (sdk/'bin', sys32))),
                      'OPENSSL_CONF': str(cfg), 'OPENSSL_MODULES': str(sdk/'lib/ossl-modules'),
                      'WINPR_NATIVE_SSPI': '0', 'WLOG_LEVEL': 'WARN'}
        subprocess.run([sdk/'bin/openssl.exe', 'req', '-new', '-newkey', 'rsa:2048', '-x509', '-nodes',
                        '-keyout', 'server.key', '-out', 'server.crt', '-subj', '/CN=localhost', '-days', '1',
                        '-config', cfg], check=True, cwd=box, env=server_env, capture_output=True, timeout=15)
        (box / 'qa.sam').touch()  # deliberately no accounts
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        log = box / 'peer.log'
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
                modes = []
                for _ in range(2):
                    r = subprocess.run([app, 'negotiate-loopback', str(port)], cwd=box, env=env,
                                       capture_output=True, text=True, timeout=10, check=True)
                    hit = re.fullmatch(rf'RDP_NEGOTIATED endpoint=127\.0\.0\.1:{port} mode=(HYBRID(?:_EX)?) authenticated=false', r.stdout.strip())
                    if not hit:
                        raise RuntimeError('unexpected probe result')
                    modes.append(hit[1])
            finally:
                if srv.poll() is None:
                    srv.terminate()
                srv.wait(5)
        events = log.read_text('utf8', errors='replace').splitlines()
        if events.count('QA_STAGE 1') != len(modes) or any(t.startswith(('QA_LOGIN', 'QA_READY')) for t in events):
            raise RuntimeError('peer did not corroborate two unauthenticated connections')
        return {'peer': 'FreeRDP', 'address': '127.0.0.1', 'selections': modes,
                'connections': len(modes), 'logins': 0, 'client_sha256': sha(app)}

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ('client', 'sdk', 'gcc', 'work', 'runtime'):
        parser.add_argument('--'+flag, required=True, type=lambda s: Path(s).resolve(strict=True))
    a = parser.parse_args()
    if os.name != 'nt':
        parser.error('requires Windows, Python >=3.11, MinGW and the pinned FreeRDP test SDK')
    print(json.dumps(run(a.client, a.sdk, a.gcc, a.work, a.runtime), sort_keys=True))
