"""Disposable, hash-locked WinPR/FreeRDP server for the Windows window QA."""
from contextlib import contextmanager
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import ssl
import struct
import subprocess as sp
import time

FIXTURE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('rdp_auth_proof', FIXTURE.parent/'rdp-auth/windows_proof.py')
proof = importlib.util.module_from_spec(spec)
spec.loader.exec_module(proof)
require, sha = proof.require, proof.sha


class Peer:
    def __init__(self, args, box, clean):
        box.mkdir()
        self.box = box
        self.log = box/'events.log'
        self.server = box/'peer.exe'
        sdk, runtime = args.sdk, args.runtime
        sys32 = Path(clean['SYSTEMROOT'])/'System32'
        for name, digest in proof.SDK_LOCK.items():
            require(sha(sdk/name) == digest, f'unexpected SDK digest: {name}')
        lock = json.loads((FIXTURE/'runtime-lock.win32-x64.json').read_text('utf-8'))
        require({k: v for k, v in proof.tree_state(runtime).items() if v is not None} == lock['files'],
                'runtime file set or digest mismatch')

        def run(argv, env, data=None):
            child = sp.run(argv, input=data, capture_output=True, timeout=40, cwd=box, env=env,
                           creationflags=sp.CREATE_NO_WINDOW)
            if child.returncode:
                # Only GCC has useful diagnostics safe to retain. OpenSSL output is never saved.
                detail = child.stderr.decode(errors='replace')[-2500:] if argv[0] == args.gcc else ''
                raise RuntimeError(f'{Path(argv[0]).name} exit {child.returncode}: {detail}')
            return child.stdout

        # Keep the existing peer as the protocol implementation. Add one marker after FreeRDP
        # frees the accepted peer, so a tab disappearing alone cannot prove socket shutdown.
        original = (FIXTURE/'wheel-peer.c').read_text('ascii')
        marker = 'done:freerdp_peer_context_free(p);freerdp_peer_free(p);return TRUE;'
        require(original.count(marker) == 1, 'wheel-peer close instrumentation anchor changed')
        source = box/'peer.c'
        source.write_text(original.replace(marker, marker.replace('return TRUE;',
                          'fprintf(stderr,"QA_CLOSED\\n");return TRUE;')), encoding='ascii')
        run([args.gcc, '-std=c17', '-D__STDC_NO_THREADS__=1', '-Werror=implicit-function-declaration',
             '-O2', '-I'+str(sdk/'include/freerdp3'), '-I'+str(sdk/'include/winpr3'),
             '-L'+str(sdk/'lib'), source, '-o', self.server, '-lfreerdp3', '-lwinpr3', '-lws2_32'],
            {**clean, 'PATH': os.pathsep.join(map(str, (args.gcc.parent, sys32)))})

        cfg = box/'openssl.cnf'
        cfg.write_text('[req]\ndistinguished_name=dn\nx509_extensions=leaf\n[dn]\n'
                       '[leaf]\nbasicConstraints=critical,CA:false\n'
                       'keyUsage=critical,digitalSignature,keyEncipherment\n'
                       'extendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n', 'ascii')
        ssl_env = {**clean, 'PATH': os.pathsep.join(map(str, (sdk/'bin', sys32))),
                   'OPENSSL_CONF': str(cfg), 'OPENSSL_MODULES': str(sdk/'lib/ossl-modules')}

        def openssl(*cmd, data=None):
            return run([sdk/'bin/openssl.exe', *cmd], ssl_env, data)

        key = box/'server.key'
        openssl('genpkey', '-algorithm', 'RSA', '-pkeyopt', 'rsa_keygen_bits:2048', '-out', key)
        self.fingerprints = {}
        keys = []
        for serial, name in enumerate(('a', 'b'), 1):
            leaf, der = box/f'leaf-{name}.pem', box/f'leaf-{name}.der'
            openssl('req', '-new', '-x509', '-key', key, '-sha256', '-subj', '/CN=localhost',
                    '-days', '1', '-set_serial', str(serial), '-config', cfg, '-out', leaf)
            openssl('x509', '-in', leaf, '-outform', 'DER', '-out', der)
            require(openssl('x509', '-in', leaf, '-noout', '-serial').strip() == f'serial={serial:02X}'.encode(),
                    'incorrect fixture leaf serial')
            require(b'IP Address:127.0.0.1' in openssl('x509', '-in', leaf, '-noout', '-ext', 'subjectAltName'),
                    'fixture SAN missing loopback IP')
            self.fingerprints[name] = 'SHA256:'+sha(der)
            keys.append(openssl('x509', '-in', leaf, '-noout', '-pubkey'))
        require(keys[0] == keys[1] and self.fingerprints['a'] != self.fingerprints['b'], 'invalid same-key renewal')
        self.spki_sha256 = {name: hashlib.sha256(openssl('pkey','-pubin','-outform','DER',data=pem)).hexdigest() for name,pem in zip(('a','b'),keys)}
        self.select_leaf('a')
        self.user = 'porticoqa'+secrets.token_hex(5)
        # Disposable only; a numeral-only credential can be entered without touching the workstation's keyboard layout.
        self.good, self.wrong = ''.join(str(secrets.randbelow(10)) for _ in range(20)), secrets.token_hex(20)
        require(self.good != self.wrong, 'password controls must differ')
        nt = openssl('dgst', '-provider', 'legacy', '-md4', '-binary', data=self.good.encode('utf-16le'))
        require(len(nt) == 16, 'invalid disposable SAM hash')
        (box/'qa.sam').write_text(f'{self.user}:::{nt.hex()}:\n', 'ascii')
        self.env = {**clean, 'PATH': os.pathsep.join(map(str, (runtime, sys32))),
                    'OPENSSL_MODULES': str(runtime/'ossl-modules'), 'OPENSSL_CONF': str(cfg),
                    'WINPR_NATIVE_SSPI': '0', 'WLOG_LEVEL': 'OFF'}

    def select_leaf(self, name):
        src = self.box/f'leaf-{name}.pem'
        temporary = self.box/'leaf-next.pem'
        shutil.copyfile(src, temporary)
        temporary.replace(self.box/'server.crt')

    def events(self, start=0):
        raw = self.log.read_bytes() if self.log.exists() else b''
        # Do not consume a partial tail or retain unstructured library output.
        return [s.rstrip(b'\r').decode('ascii') for s in raw.split(b'\n')[:-1] if re.fullmatch(
            rb'QA_(?:LISTEN 127\.0\.0\.1|READY|CLOSED|(?:STAGE|STATE|LOGIN|MOUSE|SCANCODE|UNICODE|SCROLL)(?: -?\d+)+)\r?', s)][start:]

    @contextmanager
    def listening(self):
        # No probe connects to a raced port: the owned process must signal its bind first.
        with socket.socket() as reserve:
            reserve.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            reserve.bind(('127.0.0.1', 0))
            self.port = reserve.getsockname()[1]
        with self.log.open('xb') as output:
            with sp.Popen([self.server, str(self.port)], cwd=self.box, env=self.env,
                          stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=output,
                          creationflags=sp.CREATE_NO_WINDOW) as child:
                try:
                    deadline = time.monotonic()+8
                    while 'QA_LISTEN 127.0.0.1' not in self.events():
                        require(child.poll() is None and time.monotonic() < deadline,
                                'owned peer did not announce loopback bind')
                        time.sleep(.05)
                    self.child = child
                    yield self
                finally:
                    proof.stop(child)

    def tls_probe(self, name):
        """Independent X.224 HYBRID + stdlib TLS; no credentials and no system trust changes."""
        start = len(self.events())

        def read_exact(sock, count):
            out = b''
            while len(out) < count:
                chunk = sock.recv(count-len(out))
                require(chunk, 'fixture closed during X.224')
                out += chunk
            return out

        with socket.create_connection(('127.0.0.1', self.port), timeout=5) as conn:
            conn.sendall(bytes.fromhex('030000130ee000000000000100080002000000'))
            header = read_exact(conn, 4)
            size = int.from_bytes(header[2:], 'big')
            require(header[:2] == b'\x03\x00' and 19 <= size <= 256, 'invalid X.224 confirm length')
            response = read_exact(conn, size-4)
            require(response[1] == 0xd0 and struct.unpack('<BBHI', response[-8:])[::2] == (2, 8)
                    and int.from_bytes(response[-4:], 'little') == 2, 'server did not select HYBRID')
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            ctx.check_hostname = False
            ctx.verify_mode = ssl.CERT_NONE  # compare exact DER, below
            with ctx.wrap_socket(conn, server_hostname='localhost') as tls:
                require(tls.getpeercert(binary_form=True) == (self.box/f'leaf-{name}.der').read_bytes(),
                        'fixture served the wrong DER leaf')
        deadline = time.monotonic()+8
        while 'QA_CLOSED' not in self.events(start):
            require(self.child.poll() is None and time.monotonic() < deadline, 'TLS probe did not close')
            time.sleep(.05)
        events = self.events(start)
        require(events.count('QA_STAGE 1') == events.count('QA_CLOSED') == 1
                and not any(e.startswith('QA_LOGIN ') or e == 'QA_READY' for e in events),
                'unexpected activity during TLS-only probe')
        return {'peer_accepts': 1, 'peer_login_callbacks': 0, 'peer_closed': 1, 'der': self.fingerprints[name], 'spki_sha256': self.spki_sha256[name]}
