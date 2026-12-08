"""Verify native UIA path editing in the owned window. No real network or gateway."""
import argparse
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('path_qa_appearance', HERE/'windows-appearance.py')
ui = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ui)
sm = ui.sm


def set_and_observe(w, name, value):
    w.choose(lambda label: label == name)
    assert w.set_field(name, value).get('edited') is True
    w.wait_field_value(name, value)


def run(a, report):
    checks = report['checks']
    with tempfile.TemporaryDirectory(prefix='accessible-paths-', dir=a.work) as work:
        h = Path(work).resolve()
        env = sm.child_env(h)
        (h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        with sm.Peer(a.node, env, h) as peer:
            subprocess.run([a.seed, h, str(peer.port)], cwd=h, env=env, check=True,
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=10)
            with sm.Window(a.exe, h, env) as w:
                report['image'] = ui.owned_image_path(w, a.exe)
                assert report['image']['sha256'] == report['exe_sha256']
                w.click('Язык: Русский')
                w.click('New session')
                ui.pick(w, 'Protocol', 'RDP')
                set_and_observe(w, 'Remote host *', '127.0.0.1')
                set_and_observe(w, 'Port *', str(peer.port))
                w.click('Resources (.rdp)')
                dest = h/'metadata-only.rdp'
                set_and_observe(w, 'Absolute local path', str(dest))
                set_and_observe(w, 'RD Gateway (optional)', '127.0.0.1')
                assert not dest.exists() and peer.status()['connections'] == 0
                checks['gateway_edit_does_not_export_or_connect'] = True
                w.click('Write new password-free .rdp')
                sm.until(dest.is_file)
                lines = dest.read_text('utf-16').splitlines()
                for name, value in [('gatewayhostname:s:', '127.0.0.1'), ('gatewayusagemethod:i:', '1'),
                                    ('full address:s:', f'127.0.0.1:{peer.port}')]:
                    assert [s for s in lines if s.startswith(name)] == [name + value]
                assert not any('password' in s.casefold() for s in lines)
                w.click('Cancel')
                assert peer.status()['connections'] == 0
                checks['explicit_export_contains_gateway_metadata_only'] = True

                w.select_profile('QA Loopback')
                assert peer.status()['connections'] == 0
                w.click('▷ Connect')
                w.choose(lambda label: label == peer.fp)
                assert not peer.status()['auth']
                w.click('Trust')
                w.choose(lambda label: label == '▱ nested')
                def listings():
                    return [e['connection'] for e in peer.status()['events'] if e['kind']=='list']
                initial = listings()
                assert len(initial) == 1
                set_and_observe(w, 'SFTP directory path', '/nested')
                assert listings() == initial
                checks['sftp_edit_does_not_list_directory'] = True
                w.click('↻')
                w.choose(lambda label: label.startswith('seed.bin  ·'))
                assert listings() == initial * 2 and len(peer.status()['auth']) == 1
                checks['explicit_refresh_lists_new_path_on_same_login'] = True
                w.capture(a.evidence/'sftp-nested.png')
    report['status'] = 'passed'


def main():
    if not __debug__:raise SystemExit('assertions required')
    p = argparse.ArgumentParser(description=__doc__)
    for key in ('exe', 'seed', 'node', 'work', 'evidence'):
        p.add_argument('--'+key, type=Path, required=True)
    a = p.parse_args()
    a.exe, a.seed, a.node = (v.resolve(strict=True) for v in (a.exe, a.seed, a.node))
    a.work.mkdir(parents=True, exist_ok=True)
    a.evidence.mkdir(parents=True, exist_ok=False)
    report = {'status': 'failed', 'exe_sha256': sm.sha(a.exe), 'checks': {}}
    try:
        run(a, report)
    finally:
        (a.evidence/'results.json').write_text(json.dumps(report, indent=2)+'\n', encoding='utf-8')


if __name__ == '__main__':
    main()
