"""One-off Windows NLA/frame/input proof against the project's independent FreeRDP peer."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import secrets
import shutil
import socket
import subprocess as sp
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
FIXTURE = ROOT / 'qa' / 'fixture'
SDK_LOCK = {
    'bin/openssl.exe': 'a4d021f6be829c4f95e0047d39a8e6c68c7ef3bd4adaed0b3a83388fda83723b',
    'bin/libcrypto-3-x64.dll': '4d2e724eb852f78ec0adbd1b7265325f79f503c9572658a26434f27f0cedb051',
    'bin/libssl-3-x64.dll': 'b0aaaab67558716ea8cb03516d0e83ab92d1c0e3ddfc774c466032053f8b2331',
    'lib/ossl-modules/legacy.dll': 'bbe224df64e6c834c2df4a4505d0af3826b951d78a93cff4429d2dd6ae41ae44',
}
FRAMES = [
    'RDP_FRAME 0 1024x768 995533 9a5633',
    'RDP_FRAME 1 1024x768 985533 995633',
    'RDP_FRAME 2 1024x768 995533 9a5633',
]
PINS = ['RDP_PIN_VERIFIED HYBRID', 'RDP_PIN_VERIFIED HYBRID_EX']
INPUT = [
    'QA_SCANCODE 30 0', 'QA_SCANCODE 30 32768', 'QA_MOUSE 2048 37 45',
    'QA_SCROLL 632 120 37 45 12 8', 'QA_SCROLL 904 -120 37 45 13 8',
]


def require(condition, label):
    if not condition:
        raise RuntimeError(label)


def sha(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


def tree_state(directory):
    return {f.relative_to(directory).as_posix(): sha(f) if f.is_file() else None
            for f in directory.rglob('*')}


def stop(child):
    if child.poll() is None:
        child.kill()
    child.wait(timeout=5)


def invoke(client, port, profile, user, password, expected_secret, box, env):
    with sp.Popen([client, str(port), profile, user], cwd=box, env=env,
                  stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE) as child:
        messages = queue.Queue()

        def read():
            try:
                for line in child.stdout:
                    messages.put(line.decode('ascii', errors='replace').rstrip('\r\n'))
            finally:
                messages.put(None)

        worker = threading.Thread(target=read, daemon=True)
        worker.start()
        lines = []
        supplied = False
        deadline = time.monotonic() + 12
        try:
            while (line := messages.get(timeout=max(0, deadline - time.monotonic()))) is not None:
                if line == 'RDP_SECRET_REQUEST':
                    require(expected_secret and not supplied and len(lines) == 1 and lines[0] in PINS,
                            'credential source called without verified TLS or more than once')
                    child.stdin.write((password + '\n').encode('ascii'))
                    child.stdin.flush()
                    child.stdin.close()
                    supplied = True
                require(line in ['RDP_SECRET_REQUEST', 'RDP_CLIENT_ACTIVATED', *PINS, *FRAMES],
                        'unexpected client output (not retained)')
                lines.append(line)
            status = child.wait(timeout=2)
            error = child.stderr.read().decode('ascii', errors='replace').strip()
            require(not error or re.fullmatch(r'RDP_(TLS_REJECTED|GATE_FAILED|SETUP_FAILED|SECRET_FAILED|CREDSSP_FAILED|CONNECT_FAILED|FRAME_FAILED|INPUT_FAILED)', error),
                    'unexpected client stderr (not retained)')
            return status, lines, error, supplied
        finally:
            stop(child)
            worker.join(timeout=2)


def integration(args, box):
    sys32 = Path(os.environ['SystemRoot']) / 'System32'
    home = box / 'client-home'
    local = home / 'local'
    roaming = home / 'roaming'
    local.mkdir(parents=True)
    roaming.mkdir()
    profiles = [home / 'pin-a', home / 'pin-b']
    for profile in profiles:
        profile.mkdir()
    clean = {k: v for k, v in os.environ.items() if k.upper() in
             {'SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE', 'OS', 'COMSPEC', 'PATHEXT',
              'NUMBER_OF_PROCESSORS', 'PROCESSOR_ARCHITECTURE'}}
    clean.update(PATH=str(sys32), HOME=str(home), USERPROFILE=str(home), APPDATA=str(roaming),
                 LOCALAPPDATA=str(local), TEMP=str(box), TMP=str(box), TMPDIR=str(box))
    sdk = args.sdk
    for filename, digest in SDK_LOCK.items():
        require(sha(sdk / filename) == digest, f'unexpected SDK file digest: {filename}')
    lock = json.loads((FIXTURE / 'runtime-lock.win32-x64.json').read_text(encoding='utf-8'))
    require({k: v for k, v in tree_state(args.runtime).items() if v is not None} == lock['files'],
            'runtime file set or digest mismatch')

    server = box / 'peer.exe'
    def command(cmd, env, data=None):
        child = sp.run(cmd, input=data, capture_output=True, timeout=30, cwd=box, env=env)
        name = Path(cmd[0]).name
        require(child.returncode == 0, f'test tool failed: {name}, status={child.returncode}')
        return child.stdout

    command([args.gcc, '-std=c17', '-D__STDC_NO_THREADS__=1', '-Werror=implicit-function-declaration',
             '-O2', '-I'+str(sdk/'include/freerdp3'), '-I'+str(sdk/'include/winpr3'), '-L'+str(sdk/'lib'),
             FIXTURE/'wheel-peer.c', '-o', server, '-lfreerdp3', '-lwinpr3', '-lws2_32'],
            {**clean, 'PATH': os.pathsep.join(map(str, (args.gcc.parent, sys32)))})
    cfg = box / 'openssl.cnf'
    cfg.write_text('[req]\ndistinguished_name=dn\nx509_extensions=leaf\n[dn]\n'
                   '[leaf]\nbasicConstraints=critical,CA:false\n'
                   'keyUsage=critical,digitalSignature,keyEncipherment\n'
                   'extendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n', encoding='ascii')
    openssl = sdk / 'bin/openssl.exe'
    openssl_env = {**clean, 'PATH': os.pathsep.join(map(str, (sdk/'bin', sys32))),
                   'OPENSSL_CONF': str(cfg), 'OPENSSL_MODULES': str(sdk/'lib/ossl-modules')}
    key = box / 'server.key'
    command([openssl, 'genpkey', '-algorithm', 'RSA', '-pkeyopt', 'rsa_keygen_bits:2048', '-out', key], openssl_env)
    leaves = [box / 'leaf-a.pem', box / 'leaf-b.pem']
    for serial, (leaf, profile) in enumerate(zip(leaves, profiles), 1):
        command([openssl, 'req', '-new', '-x509', '-key', key, '-sha256', '-subj', '/CN=localhost',
                 '-days', '1', '-set_serial', str(serial), '-config', cfg, '-out', leaf], openssl_env)
        command([openssl, 'x509', '-in', leaf, '-outform', 'DER', '-out', profile/'server-cert.der'], openssl_env)
    require(sha(profiles[0]/'server-cert.der') != sha(profiles[1]/'server-cert.der'), 'leaves must differ')
    require(command([openssl, 'x509', '-in', leaves[0], '-pubkey', '-noout'], openssl_env) ==
            command([openssl, 'x509', '-in', leaves[1], '-pubkey', '-noout'], openssl_env), 'keys must match')
    before = tree_state(home)
    active = box / 'server.crt'
    shutil.copyfile(leaves[0], active)
    username = 'porticoqa' + secrets.token_hex(5)
    password = secrets.token_hex(20)
    wrong = secrets.token_hex(20)
    require(wrong != password, 'negative control must differ')
    nt_hash = command([openssl, 'dgst', '-provider', 'legacy', '-md4', '-binary'], openssl_env,
                      password.encode('utf-16le'))
    require(len(nt_hash) == 16, 'invalid synthetic SAM entry')
    (box/'qa.sam').write_text(f'{username}:::{nt_hash.hex()}:\n', encoding='ascii')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    peer_env = {**clean, 'PATH': os.pathsep.join(map(str, (args.runtime, sys32))),
                'OPENSSL_MODULES': str(args.runtime/'ossl-modules'), 'OPENSSL_CONF': str(cfg),
                'WINPR_NATIVE_SSPI': '0', 'WLOG_LEVEL': 'OFF'}
    log = box / 'peer-events'
    report = []
    mark = lambda: log.read_text(encoding='ascii', errors='replace').splitlines()
    with log.open('xb') as output:
        with sp.Popen([server, str(port)], cwd=box, env=peer_env, stdout=sp.DEVNULL, stderr=output) as peer:
            try:
                for _ in range(100):
                    require(peer.poll() is None, 'fixture exited before loopback bind')
                    if 'QA_LISTEN 127.0.0.1' in mark():
                        break
                    time.sleep(.05)
                else:
                    raise RuntimeError('fixture never signaled loopback bind')
                for label, profile, secret, want_login, want_secret in (
                    ('a/a', profiles[0], password, True, True),
                    ('a/a-wrong-password', profiles[0], wrong, False, True),
                    ('b/a-same-key-renewal', profiles[0], password, False, False),
                    ('b/b', profiles[1], password, True, True),
                ):
                    if not want_secret:
                        os.replace(leaves[1], active)
                    start = len(mark())
                    status, lines, error, supplied = invoke(args.client, port, profile, username, secret,
                                                            want_secret, box, clean)
                    events = mark()[start:]
                    require(events.count('QA_STAGE 1') == 1, f'{label}: not exactly one TCP accept')
                    login = [e for e in events if re.fullmatch(r'QA_LOGIN [01]', e)]
                    ready = events.count('QA_READY')
                    print_detail = (f'{label}: status={status}, stage={error}, '
                                    f'frames={sum(s.startswith("RDP_FRAME") for s in lines)}, '
                                    f'login={login}, ready={ready}, states={[e for e in events if e.startswith("QA_STATE ")]}')
                    require(supplied == want_secret, f'{print_detail}; secret consumption mismatch')
                    require(tree_state(home) == before, f'{label}: unexpected client profile modifications')
                    expected_input = [e for e in events if e.startswith(('QA_SCANCODE ', 'QA_SCROLL '))
                                      or e == 'QA_MOUSE 2048 37 45']
                    if want_login:
                        require(login == ['QA_LOGIN 1'], f'{print_detail}; missing authenticated peer callback')
                        require(status == 0 and not error and lines[1:] == ['RDP_SECRET_REQUEST', 'RDP_CLIENT_ACTIVATED', *FRAMES], print_detail)
                        require(ready == 1 and expected_input == INPUT, f'{print_detail}; peer input mismatch {expected_input}')
                    else:
                        require('QA_LOGIN 1' not in login and ready == 0 and not expected_input, print_detail)
                        if want_secret:
                            require(status == 1 and lines[1:] == ['RDP_SECRET_REQUEST'] and
                                    error == 'RDP_CREDSSP_FAILED', print_detail)
                        else:
                            require(status == 1 and not lines and error == 'RDP_TLS_REJECTED', print_detail)
                    report.append({'case': label, 'exit': status, 'failure_stage': error or None,
                                   'verified_mode': lines[0].split()[1] if supplied else None,
                                   'secret_requests': lines.count('RDP_SECRET_REQUEST'), 'secret_provided': supplied,
                                   'peer_accepts': 1, 'peer_authenticated': login == ['QA_LOGIN 1'],
                                   'peer_ready': ready, 'frames': [s for s in lines if s.startswith('RDP_FRAME ')],
                                   'peer_input': expected_input, 'profile_unchanged': True})
            finally:
                stop(peer)
    return {'endpoint': '127.0.0.1', 'scope': 'isolated IronRDP QA workspace', 'auth': 'CredSSP/NTLM, WinPR SAM',
            'kerberos_kdc': 'not exercised', 'hardware': 'not exercised', 'cases': report}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('client', 'sdk', 'gcc', 'runtime', 'work', 'output'):
        parser.add_argument(f'--{key}', required=True, type=lambda s: Path(s).resolve())
    args = parser.parse_args()
    require(os.name == 'nt', 'requires Windows fixture inputs')
    with tempfile.TemporaryDirectory(prefix='portico-rdp-auth-', dir=args.work) as directory:
        report = integration(args, Path(directory))
    args.output.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    print(f'PASS: {len(report["cases"])} isolated RDP cases; evidence: {args.output}')


if __name__ == '__main__':
    main()
