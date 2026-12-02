"""Real Windows SSH keyboard-interactive acceptance; --fixture-only never starts a window."""
import argparse
import contextlib
from datetime import datetime, timezone
import importlib.util
import json
from pathlib import Path
import queue
import re
import subprocess as sp
import sys
import tempfile
import threading
import time

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
FIXTURE = HERE / 'fixture/ssh_interactive_peer.cjs'
PROFILE = 'QA Interactive Loopback'
LOGIN = 'SSH: interactive login'
TRUST = 'Verify server host key'
TRUST_DECLINED = 'Host key not accepted; connection stopped.'
PROMPT = 'Interactive SSH authentication'
PASSWORD_FALLBACK = 'One-time password prompt'
SEND = 'Send answers'
EDIT = 'Manual password entry'
LABEL = {1: 'QA round 1 code:', 2: 'QA round 2 code:'}
REJECTED = 'The server rejected the selected credential.'
FILE = 'qa-interactive-proof.txt'
MARKER = 'QA-INTERACTIVE-SHELL-READY'
WRONG = '00000000'
ZERO_TITLE = 'QA informational round'
ZERO_NOTICE = 'QA notice: no response fields'
ZERO_FIELDS = 'The server is not asking for any answers.'
EMPTY_ANSWER_LABEL = 'QA optional answer:'
EMPTY_PROMPT_TITLE = 'QA invalid unlabeled challenge'
EDGE_MODES = ('zero_then_empty', 'empty_prompt')
SUCCESS_MODES = ('success', 'zero_then_empty')
MODES = ('trust_declined', 'success', 'cancel_round_two', 'wrong_round_two', *EDGE_MODES)


def require(ok, safe_message):
    if not ok:
        raise RuntimeError(safe_message)


def helpers():
    spec = importlib.util.spec_from_file_location('ssh_interactive_qa_helpers', HERE / 'windows-rdp-window.py')
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class Peer:
    def __init__(self, a, home, env, mode='legacy'):
        self.scenario = mode if mode in EDGE_MODES else 'legacy'
        self.proc = sp.Popen([str(a.node), str(FIXTURE), str(a.ssh2), self.scenario], cwd=home, env=env,
                            stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL,
                            creationflags=sp.CREATE_NO_WINDOW)
        self.q = queue.Queue()

        def read():
            for line in self.proc.stdout:
                self.q.put(line)
            self.q.put(None)

        self.reader = threading.Thread(target=read, daemon=True)
        self.reader.start()

    def reply(self):
        line = self.q.get(timeout=7)
        require(line is not None, 'fixture process stopped responding')
        return json.loads(line)

    def __enter__(self):
        try:
            hello = self.reply()
            self.port, self.fp, self.codes = hello['port'], hello['fingerprint'], hello['codes']
            require(type(self.port) is int and 0 < self.port <= 65535, 'invalid peer port')
            require(re.fullmatch(r'SHA256:[A-Za-z0-9+/]{43}', self.fp), 'invalid peer fingerprint shape')
            if self.scenario == 'legacy':
                require(len(self.codes) == len(set(self.codes)) == 2 and
                        all(re.fullmatch(r'[1-9][0-9]{7}', code) for code in self.codes), 'invalid fixture code shape')
            else:
                require(self.codes == [], 'edge scenario unexpectedly received fixture codes')
        except BaseException:
            self.__exit__(*sys.exc_info())
            raise
        return self

    def status(self):
        self.proc.stdin.write(b'status\n')
        self.proc.stdin.flush()
        return self.reply()

    def __exit__(self, exc, *_):
        forced = False
        try:
            if self.proc.poll() is None:
                with contextlib.suppress(OSError):
                    self.proc.stdin.write(b'quit\n')
                    self.proc.stdin.flush()
            try:
                self.proc.wait(4)
            except sp.TimeoutExpired:
                forced = True
                self.proc.kill()
                self.proc.wait(3)
        finally:
            with contextlib.suppress(OSError):
                self.proc.stdin.close()
            self.reader.join(1)
            self.proc.stdout.close()
        if exc is None:
            require(not forced and self.proc.returncode == 0, 'fixture did not stop cleanly')


def subset(s, *, connection=None, kind=None):
    return [e for e in s['events'] if (connection is None or e['connection'] == connection)
            and (kind is None or e['kind'] == kind)]


def has_event(peer, connection, kind):
    return bool(subset(peer.status(), connection=connection, kind=kind))


def assert_trace(s, mode, closed=True, in_round=None):
    """Assert the wire history, including absence of extra connections/methods."""
    expected_probe = ['connect', 'close']
    require([e['kind'] for e in subset(s, connection=1)] == expected_probe, 'probe had unexpected wire events')
    if mode == 'trust_declined':
        require(s['connections'] == 1 and len(s['events']) == 2, 'trust rejection initiated another connection')
        return
    require(s['connections'] == 2 and {e['connection'] for e in s['events']} == {1, 2}, 'extra or missing SSH connection')
    login = subset(s, connection=2)
    expect = [('connect',), ('method', 'keyboard-interactive')]
    if mode == 'empty_prompt':
        expect += [('request', 1, 1, False, True)]
    elif mode == 'zero_then_empty':
        expect += [('request', 1, 0)]
        if in_round != 1:
            expect += [('answer', 1, 0, True, 0), ('request', 2, 1, True)]
        if in_round is None:
            expect += [('answer', 2, 1, True, 1), ('accept',)]
    else:
        expect += [('request', 1, 1, False)]
        if in_round != 1:
            expect += [('answer', 1, 1, True), ('request', 2, 1, True)]
        if in_round is None and mode == 'success':
            expect += [('answer', 2, 1, True), ('accept',)]
        if in_round is None and mode == 'wrong_round_two':
            expect += [('answer', 2, 1, False), ('reject',)]
    if closed:
        expect += [('close',)]

    def ew(e):
        keys = ('method', 'round', 'fields', 'echo', 'empty_label', 'count', 'matches', 'empty_count', 'valid')
        return (e['kind'], *(e[key] for key in keys if key in e))

    service = {'pty', 'shell', 'sftp', 'list'}
    require([ew(e) for e in login if e['kind'] not in service] == expect, 'unexpected authentication wire history')
    kinds = [e['kind'] for e in login]
    if mode in SUCCESS_MODES and in_round is None:
        require(all(kinds.count(k) == 1 for k in service), 'PTY, shell and SFTP listing not unique')
        require(kinds.index('accept') < kinds.index('pty') < kinds.index('shell') and
                kinds.index('accept') < kinds.index('sftp') < kinds.index('list') and
                len([e for e in login if e['kind'] == 'pty' and e['valid'] is True]) == 1,
                'services were not opened on the authenticated SSH session')
    else:
        require(not service.intersection(kinds), 'service opened without a successful login')


def matching(w, label, role=None, enabled=None):
    return [r for r in w.command('list') if r['name'] == label and
            (role is None or role == r['type']) and (enabled is None or enabled == r['enabled'])]


def see(h, w, label, seconds=12):
    return h.wait(lambda: matching(w, label), 'missing expected owned-window control', seconds)


def seed_profile(seed, home, env, port):
    (home / 'PORTICO-QA-OWNED').write_bytes(b'Portico SSH interactive QA\n')
    require(sp.run([str(seed), str(home), str(port)], cwd=home, env=env,
                   stdin=sp.DEVNULL, capture_output=True, timeout=15,
                   creationflags=sp.CREATE_NO_WINDOW).returncode == 0, 'isolated seed failed')
    pins = home / 'profile/ssh-pins-v1.json'
    db = home / 'profile/profiles-v1.json'
    baseline = json.loads(db.read_text('utf-8'))
    require(len(baseline['accounts']) == len(baseline['profiles']) == 1 and
            baseline['profiles'][0]['password'] is not None and not pins.exists(), 'invalid seeded profile')
    fields = baseline['profiles'][0]['fields']
    require(fields['host'] == '127.0.0.1' and fields['port'] == port and fields['name'] == PROFILE and
            baseline['settings']['language'] == 'en', 'seed did not set the expected endpoint or language')
    return db, pins, baseline


def round_visible(h, w, peer, round_no):
    see(h, w, PROMPT)
    see(h, w, LABEL[round_no])
    require(not matching(w, LABEL[3 - round_no]), 'both challenge rounds are visible')
    require(not matching(w, TRUST), 'auth challenge appeared before leaving trust dialog')
    require(not matching(w, PASSWORD_FALLBACK), 'ordinary password dialog appeared during interactive auth')
    see(h, w, 'Destination from saved profile')
    see(h, w, f'Address: 127.0.0.1:{peer.port}')
    see(h, w, 'Unverified server text')
    require(len(matching(w, SEND, 'ControlType.Button', True)) == 1, 'ambiguous Send answers control')
    require(len(matching(w, 'Cancel', 'ControlType.Button', True)) == 1, 'ambiguous interactive Cancel control')
    require(len(matching(w, EDIT, 'ControlType.Edit', True)) == 1, 'ambiguous masked edit')


def type_code(h, w, io, peer, round_no, value):
    require(value in (*peer.codes, WRONG) and re.fullmatch(r'[0-9]{8}', value), 'refusing non-fixture input')

    def field():
        rows = w.command('list')
        hits = [r for r in rows if r['name'] == EDIT and r['type'] == 'ControlType.Edit' and r['enabled']]
        require(len(hits) == 1 and any(r['name'] == LABEL[round_no] for r in rows),
                'changed challenge target; no digit posted')
        return hits[0]

    io.begin_gesture()
    r = field()
    # The existing helper refuses any element without UIA IsPassword and never writes a value.
    require(w.command('focus_masked_field', EDIT, r).get('requested') is True, 'masked focus refused')
    h.wait(lambda: field()['focused'], 'masked edit did not acquire focus', 5)
    for char in value:
        io.foreground()
        require(field()['focused'], 'masked edit lost focus; input not retried')
        io.half_key(ord(char), True, .045)
        io.half_key(ord(char), False, .018)
    require(matching(w, SEND, 'ControlType.Button', True), 'Send answers became unavailable')
    require(field()['focused'], 'masked edit lost focus after typing')
    forbidden = (*peer.codes, WRONG)
    require(not any(any(x in row['name'] for x in forbidden) for row in w.command('list')),
            'fixture input appeared in accessible text')


def legacy_rounds(h, w, peer, mode, report):
    io = h.OwnedInput(w)
    report['phase'] = 'round_one'
    round_visible(h, w, peer, 1)
    assert_trace(peer.status(), mode, closed=False, in_round=1)
    type_code(h, w, io, peer, 1, peer.codes[0])
    assert_trace(peer.status(), mode, closed=False, in_round=1)
    w.click(SEND)

    report['phase'] = 'round_two'
    round_visible(h, w, peer, 2)
    assert_trace(peer.status(), mode, closed=False, in_round=2)
    # Draft second response even on cancel, proving that neither focus nor input
    # auto-submits it and that explicit cancel discards the draft.
    type_code(h, w, io, peer, 2, WRONG if mode == 'wrong_round_two' else peer.codes[1])
    assert_trace(peer.status(), mode, closed=False, in_round=2)
    w.click('Cancel' if mode == 'cancel_round_two' else SEND)


def empty_rounds(h, w, peer, report):
    before_send = []
    for round_no, marker in ((1, ZERO_FIELDS), (2, EMPTY_ANSWER_LABEL)):
        report['phase'] = 'zero_fields' if round_no == 1 else 'blank_answer'
        see(h, w, marker)
        assert_trace(peer.status(), 'zero_then_empty', closed=False, in_round=round_no)
        # Leave the round idle; an automatic answer must fail before any UIA Send.
        time.sleep(.25)
        rows = w.command('list')
        names = {r['name'] for r in rows}
        require({PROMPT, marker, 'Destination from saved profile', 'Unverified server text',
                 f'Address: 127.0.0.1:{peer.port}'} <= names and not names.intersection({TRUST, PASSWORD_FALLBACK}),
                'expected the trusted interactive round, not a fallback')
        edits = [r for r in rows if r['type'] == 'ControlType.Edit' and r['name'] == EDIT]
        if round_no == 1:
            require({ZERO_NOTICE, ZERO_TITLE} <= names and EMPTY_ANSWER_LABEL not in names and not edits,
                    'zero-field packet did not produce an informational round without answer fields')
        else:
            require(not names.intersection({ZERO_FIELDS, ZERO_TITLE, ZERO_NOTICE}) and
                    len(edits) == 1 and edits[0]['enabled'], 'expected one new enabled answer field')
        buttons = [r for r in rows if r['enabled'] and r['type'] == 'ControlType.Button']
        send = [r for r in buttons if r['name'] == SEND]
        require(len(send) == 1 and sum(r['name'] == 'Cancel' for r in buttons) == 1,
                'ambiguous Send or Cancel for empty round')
        status = peer.status()
        assert_trace(status, 'zero_then_empty', closed=False, in_round=round_no)
        before_send.append(status)
        # The answer field, when present, stays untouched; only invoke the exact owned Send.
        require(w.command('click', SEND, send[0]).get('invoked') is True, 'explicit Send invocation not delivered')
    return before_send


def reject_empty_prompt(h, w, peer):
    def observe():
        names = {r['name'] for r in w.command('list')}
        require(not names.intersection({PROMPT, PASSWORD_FALLBACK, SEND, EDIT, EMPTY_PROMPT_TITLE}),
                'invalid server prompt or fallback became accessible')
        return has_event(peer, 2, 'close')

    h.wait(observe, 'login did not close on the unlabeled prompt')
    time.sleep(.25)
    require(observe(), 'invalid challenge socket was not closed')
    assert_trace(peer.status(), 'empty_prompt')


def exercise(a, h, report, save):
    for mode in MODES:
        report['case'] = mode
        report['phase'] = 'setup'
        save()
        before_send = None
        with tempfile.TemporaryDirectory(dir=a.work, prefix='ssh-interactive-') as name:
            home = Path(name).resolve()
            env = h.qa.child_env(home)
            with Peer(a, home, env, mode) as peer:
                db, pins, baseline = seed_profile(a.seed, home, env, peer.port)
                with h.qa.Window(a.exe, home, env) as w:
                    report['phase'] = 'select'
                    row = h.wait(lambda: next((r for r in w.command('list') if r['enabled'] and
                                 r['name'].startswith('▣') and PROFILE in r['name']), None), 'missing profile row')
                    require(w.click(row['name']), 'profile selection not delivered')  # one targeted click
                    h.wait(lambda: matching(w, LOGIN, 'ControlType.Button', True), 'profile selection did not enable interactive login')
                    time.sleep(.25)
                    require(peer.status() == {'connections': 0, 'events': []}, 'selecting the profile made a connection')

                    report['phase'] = 'trust'
                    w.click(LOGIN)
                    see(h, w, TRUST)
                    see(h, w, peer.fp)
                    h.wait(lambda: has_event(peer, 1, 'close'), 'probe did not close')
                    assert_trace(peer.status(), 'trust_declined')
                    require(not matching(w, PROMPT) and not matching(w, PASSWORD_FALLBACK),
                            'auth dialog was shown before trusting the peer')
                    if mode == 'trust_declined':
                        w.click('Cancel')
                        h.wait(lambda: not matching(w, TRUST), 'first trust dialog did not dismiss')
                        see(h, w, TRUST_DECLINED)
                        require(not pins.exists() and not matching(w, PROMPT) and not matching(w, PASSWORD_FALLBACK),
                                'trust cancel wrote a pin or presented auth')
                        assert_trace(peer.status(), mode)
                    else:
                        w.click('Trust')
                        if mode == 'empty_prompt':
                            report['phase'] = 'reject_empty_prompt'
                            reject_empty_prompt(h, w, peer)
                        elif mode == 'zero_then_empty':
                            before_send = empty_rounds(h, w, peer, report)
                        else:
                            legacy_rounds(h, w, peer, mode, report)
                        h.wait(lambda: not matching(w, PROMPT), 'interactive dialog did not dismiss')

                        report['phase'] = 'outcome'
                        if mode in SUCCESS_MODES:
                            h.wait(lambda: has_event(peer, 2, 'list') and has_event(peer, 2, 'shell'),
                                   'PTY shell or SFTP listing absent')
                            h.wait(lambda: any(FILE in r['name'] for r in w.command('list')), 'SFTP listing not visible')
                            w.click('Find')
                            w.set_field('Search text', MARKER)  # fixed, nonsecret peer-generated terminal banner
                            w.click('Search')
                            see(h, w, 'Match: 1/1')
                            w.click('Close search')
                            assert_trace(peer.status(), mode, closed=False)
                        else:
                            h.wait(lambda: has_event(peer, 2, 'close'), 'login connection did not close')
                            if mode == 'wrong_round_two':
                                see(h, w, REJECTED)
                            time.sleep(.25)
                            require(not matching(w, PROMPT) and not matching(w, PASSWORD_FALLBACK), 'unexpected repeated or fallback prompt')
                            assert_trace(peer.status(), mode)

                report['phase'] = 'cleanup'
                h.wait(lambda: has_event(peer, 1 if mode == 'trust_declined' else 2, 'close'), 'owned socket did not close')
                status = peer.status()
                assert_trace(status, mode)
                current = json.loads(db.read_text('utf-8'))
                require(current['profiles'] == baseline['profiles'] and current['accounts'] == baseline['accounts'],
                        'responses or credentials altered the seeded store')
                require(pins.exists() == (mode != 'trust_declined'), 'wrong trust decision persisted')
                # Record only the fixture's allowlisted, validated protocol trace. No UI,
                # fingerprint, bootstrap material, app stdout or exception text is persisted.
                report['checks'][mode] = {'profile_single_click_connections': 0, 'wire': status}
                if before_send is not None:
                    report['checks'][mode]['before_send_wire'] = before_send
                save()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ('exe', 'seed', 'node', 'ssh2', 'work', 'evidence'):
        p.add_argument('--' + key, type=Path, required=key in ('node', 'ssh2', 'work'))
    p.add_argument('--fixture-only', action='store_true')
    a = p.parse_args()
    if sys.platform != 'win32':
        p.error('requires Windows')
    if not a.fixture_only and not all((a.exe, a.seed, a.evidence)):
        p.error('window test requires --exe, --seed and a new --evidence directory')
    a.node = a.node.resolve(strict=True)
    a.ssh2 = a.ssh2.resolve(strict=True)
    a.work = a.work.resolve()
    require(a.node.is_file() and (a.ssh2 / 'package.json').is_file(), 'missing Node or ssh2 package')
    a.work.mkdir(parents=True, exist_ok=True)
    h = helpers()
    if a.fixture_only:
        with tempfile.TemporaryDirectory(dir=a.work, prefix='ssh-interactive-selfcheck-') as folder:
            home = Path(folder)
            env = h.qa.child_env(home)
            sp.run([str(a.node), str(FIXTURE), str(a.ssh2), '--selfcheck'], cwd=home, env=env,
                   stdin=sp.DEVNULL, check=True, timeout=30, creationflags=sp.CREATE_NO_WINDOW)
            with Peer(a, home, env) as peer:
                require(peer.status() == {'connections': 0, 'events': []}, 'peer IPC startup failed')
                if a.seed:
                    seed_profile(a.seed.resolve(strict=True), home, env, peer.port)
                    require(peer.status() == {'connections': 0, 'events': []}, 'seed opened a network connection')
            for mode in EDGE_MODES:
                with Peer(a, home, env, mode) as peer:
                    require(peer.status() == {'connections': 0, 'events': []}, 'edge peer IPC startup failed')
        print('ssh-interactive fixture IPC: PASS')
        if a.seed:
            print('ssh-interactive isolated profile seed: PASS')
        return 0

    a.exe, a.seed = (x.resolve(strict=True) for x in (a.exe, a.seed))
    require(a.exe.is_file() and a.seed.is_file(), 'missing EXE or seed')
    a.evidence.mkdir(parents=True, exist_ok=False)
    report = {'time_utc': datetime.now(timezone.utc).isoformat(), 'exe_sha256': h.qa.sha(a.exe),
              'status': 'running', 'checks': {}}

    def save():
        (a.evidence / 'results.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')

    save()
    try:
        exercise(a, h, report, save)
        require(set(report['checks']) == set(MODES), 'incomplete coverage')
        require(h.qa.sha(a.exe) == report['exe_sha256'], 'tested EXE changed during QA')
    except Exception as error:
        # Never output exception text or UI dumps: failed masking is one of the tested regressions.
        frames = []
        tb = error.__traceback__
        while tb:
            if Path(tb.tb_frame.f_code.co_filename).resolve() == Path(__file__).resolve():
                frames.append(tb.tb_lineno)
            tb = tb.tb_next
        report.update(status='failed', failure=type(error).__name__, qa_lines=frames)
        save()
        print(f"FAIL: {report.get('case')}/{report.get('phase')}, {report['failure']}, QA lines {frames}", file=sys.stderr)
        return 1
    report.pop('case', None)
    report.pop('phase', None)
    report['status'] = 'passed'
    save()
    print(f"PASS: {len(report['checks'])} cases; EXE SHA-256 {report['exe_sha256']}")
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
