"""Owned Windows EXE: loopback SOCKS5 proxy bound to one live SSH pane.

The disposable SSH peer records every direct-tcpip request, so the run proves
what actually reached the server. Run only with a static candidate EXE on a
free desktop; two window runs must not compete for focus. This script starts
no background work of its own beyond the peer and the one-shot loopback service.
"""
import argparse, ctypes, importlib.util, json, os, re, socket, subprocess, tempfile, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('owned_socks5_helpers', HERE/'windows-appearance.py')
ui = importlib.util.module_from_spec(spec); spec.loader.exec_module(ui); sm = ui.sm


def until(cond, seconds):
    end = time.time() + seconds
    while time.time() < end:
        value = cond()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError('condition not met within %ss' % seconds)


def refuses(port):
    with socket.socket() as probe:
        probe.settimeout(1)
        return probe.connect_ex(('127.0.0.1', port)) != 0


def socks_connect(proxy, name, port):
    client = socket.create_connection(('127.0.0.1', proxy), timeout=4)
    client.settimeout(6)
    client.sendall(bytes([5, 1, 0]))
    assert client.recv(2) == bytes([5, 0]), 'no-auth greeting refused'
    client.sendall(bytes([5, 1, 0, 3, len(name)]) + name + port.to_bytes(2, 'big'))
    reply = b''
    while len(reply) < 10:
        chunk = client.recv(10 - len(reply))
        assert chunk, 'no SOCKS5 reply'
        reply += chunk
    return client, reply


def run(a, r):
    checks = r['checks']
    ctypes.windll.user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4))
    with tempfile.TemporaryDirectory(dir=a.work, prefix='socks5-window-') as name:
        h = Path(name); env = sm.child_env(h)
        (h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        service = socket.socket(); service.bind(('127.0.0.1', 0)); service.listen(1)
        service.settimeout(25); service_port = service.getsockname()[1]
        answer = ('socks-window:%s\n' % os.urandom(8).hex()).encode()
        def serve():
            with service:
                try:
                    with service.accept()[0] as c:
                        c.settimeout(10); c.sendall(answer)
                except OSError:
                    pass
        threading.Thread(target=serve, daemon=True).start()
        with sm.Peer(a.node, env, h, '--socks', str(service_port)) as peer:
            subprocess.run([a.seed, h, str(peer.port)], cwd=h, env=env, check=True, capture_output=True, timeout=10)
            with sm.Window(a.exe, h, env) as w:
                r['image'] = ui.owned_image_path(w, a.exe)
                assert r['image']['sha256'] == r['exe_sha256']
                w.click('Язык: Русский')
                w.click(w.choose(lambda n: n.startswith('▣') and 'QA Loopback' in n)['name'])
                w.click('▷ Connect'); w.choose(lambda n: n == peer.fp); w.click('Trust')
                w.choose(lambda n: re.fullmatch(r'Output: [1-9]\d* B · Input: \d+ B', n))
                checks['pane_connected_before_proxy'] = True

                # Nothing exists until the user asks for it: no listener, no channel.
                w.click('Tunnel…'); w.choose(lambda n: n == 'Start SOCKS5')
                assert not any(e['kind'] == 'socks-forward' for e in peer.status()['events'])
                checks['dialog_offers_start_before_any_channel'] = True
                w.click('Start SOCKS5')
                w.click('Tunnel…')
                row = w.choose(lambda n: n.startswith('socks5://127.0.0.1:'))
                proxy = int(row['name'].rsplit(':', 1)[1])
                checks['published_loopback_port_visible'] = {'row': row['name'], 'port': proxy}
                assert not refuses(proxy)

                # A real SOCKS5 client: the name reaches the peer unresolved and
                # the answer of the loopback service returns byte for byte.
                client, reply = socks_connect(proxy, b'echo.portico.invalid', service_port)
                assert (reply[0], reply[1]) == (5, 0), reply.hex()
                got = b''
                with client:
                    while True:
                        chunk = client.recv(4096)
                        if not chunk:
                            break
                        got += chunk
                assert got == answer, (got, answer)
                checks['connect_by_name_returns_service_bytes'] = True
                status = peer.status()
                forwards = [e for e in status['events'] if e['kind'] == 'socks-forward']
                assert len(forwards) == 1, status
                assert forwards[0]['destIP'] == 'echo.portico.invalid', forwards
                assert forwards[0]['destPort'] == service_port, forwards
                checks['peer_saw_one_unresolved_name'] = forwards[0]

                # Stop closes the listener; a new local connection is refused.
                w.click('Stop SOCKS5')  # The dialog showing the port is still open.
                assert until(lambda: refuses(proxy), 6)
                checks['stop_closes_the_listener'] = True

                # A second run dies with the window, not only with the button.
                w.click('Tunnel…'); w.click('Start SOCKS5'); w.click('Tunnel…')
                second = int(w.choose(lambda n: n.startswith('socks5://127.0.0.1:'))['name'].rsplit(':', 1)[1])
                assert not refuses(second)
            assert until(lambda: refuses(second), 8)
            checks['window_exit_closes_the_proxy'] = True
            final = peer.status()
            assert len(final['auth']) == 1, final['auth']
            assert sum(e['kind'] == 'socks-forward' for e in final['events']) == 1, final
            checks['single_authenticated_connection_one_channel'] = True
    r['status'] = 'passed'


if __name__ == '__main__':
    if not __debug__:raise SystemExit('assertions required')
    p = argparse.ArgumentParser(description=__doc__)
    [p.add_argument('--'+k, type=Path, required=True) for k in ('exe', 'seed', 'node', 'work', 'evidence')]
    a = p.parse_args()
    a.evidence.mkdir(exist_ok=False, parents=True)
    r = {'status': 'failed', 'exe_sha256': sm.sha(a.exe), 'checks': {}}
    try:
        run(a, r)
    finally:
        (a.evidence/'results.json').write_text(json.dumps(r, indent=2, ensure_ascii=False), encoding='utf8')