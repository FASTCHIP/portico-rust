"""Real Windows RDP window acceptance. --fixture-only never starts a GUI."""
import argparse
import ctypes as ct
from ctypes import wintypes as wt
import importlib.util
import json
from pathlib import Path
import re
import subprocess as sp
import sys
import tempfile
import time
import traceback

from PIL import Image, ImageGrab

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, HERE/file)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


qa = load('rdp_desktop_helpers', 'windows-desktop-smoke.py')
terminal = load('rdp_terminal_helpers', 'windows-terminal-workspace.py')
fixture = load('rdp_fixture_helpers', 'fixture/rdp_window_peer.py')
require = fixture.require
TRUST = 'Verify RDP certificate'
PROMPT = 'One-time password prompt'
DESKTOP = 'RDP desktop'
BAD_PASSWORD = 'NLA login failed. Check the credentials and whether NTLM is allowed.'
BAD_CERT = 'The RDP certificate differs from the pinned certificate. Verify the change with the administrator. No password was sent.'
GATES = frozenset('first_trust_cancel exact_leaf nla_login rendered_changed_pixels keyboard_peer pointer_peer '
                  'wheel_peer focus_isolation close_reconnect wrong_password same_key_renewal_refused one_time_login_unsaved '
                  'native_focus_release scaled_canvas_after_resize'.split())


def wait(fn, label, seconds=16):
    try:
        return qa.until(fn, seconds)
    except TimeoutError as e:
        raise RuntimeError(label) from e


def rows(w):
    return w.command('list')


def names(w):
    return {r['name'] for r in rows(w)}


def enabled(w, label):
    return w.choose(lambda n: n == label)


def connect(w, title, peer):
    require(peer.child.poll() is None, 'fixture is not alive')
    start = len(peer.events())
    row = w.choose(lambda n: n.startswith('▣') and title in n)
    w.click(row['name'])
    require(len(peer.events()) == start, 'single profile selection made a network connection')
    enabled(w, '▷ Connect')
    w.click('▷ Connect')
    return start


def close_tab(w):
    w.click('×')  # fixture opens one tab at a time
    wait(lambda: not any(r['name'] == '×' for r in rows(w)), 'RDP tab did not close')


def counts(peer, start, closed=False, login=None, ready=0):
    events = peer.events(start)
    require(events.count('QA_STAGE 1') == 1, f'expected one owned accept, events={events}')
    require(events.count('QA_READY') == ready, f'unexpected activation, events={events}')
    actual = [x for x in events if x.startswith('QA_LOGIN ')]
    require(actual == login if login is not None else 'QA_LOGIN 1' not in actual,
            f'unexpected authentication callbacks: {actual}')
    require(events.count('QA_CLOSED') == int(closed), f'unexpected socket lifetime, events={events}')
    return {'peer_accepts': 1, 'login_callbacks': actual, 'peer_ready': ready, 'peer_closed': int(closed)}


def peer_wait(peer, start, marker):
    def seen():
        require(peer.child.poll() is None, 'fixture exited mid-test')
        return marker in peer.events(start)
    wait(seen, f'fixture did not emit {marker}')


def no_modal_until(w, terminal_condition, forbidden=(TRUST, PROMPT)):
    def check():
        observed = names(w)
        require(not observed.intersection(forbidden), f'unexpected dialog: {observed.intersection(forbidden)}')
        return terminal_condition(observed)
    wait(check, 'expected RDP terminal state was not observed', 22)
    check()


def verify_pin(path, peer):
    raw = path.read_bytes()
    require(json.loads(raw) == {'version': 1, 'entries': [{'host': '127.0.0.1', 'port': peer.port,
                                                          'fingerprint': peer.fingerprints['a']}]},
            'pin store did not record exactly the endpoint and approved DER hash')
    return raw


class OwnedWindow(qa.Window):
    def click(self, name):
        # Invoke/Select/Toggle target a verified element of THIS PID even if the desktop
        # foreground changes. Native keyboard and pointer injection below are stricter.
        require(self.owned(), 'stale HWND before targeted UIA action')
        action = super().click(name)
        require(self.owned(), 'UIA action target disappeared')
        require(any(action.get(k) is True for k in ('invoked','selected','toggled')), 'expected a targeted UIA pattern, not a cursor fallback')
        return action


class OwnedInput:
    def __init__(self, window):
        self.w = window
        self.u = ct.windll.user32
        self.h = wt.HWND(window.hw)
        self.u.SetThreadDpiAwarenessContext.argtypes = [wt.HANDLE]
        self.u.SetThreadDpiAwarenessContext.restype = wt.HANDLE
        require(self.u.SetThreadDpiAwarenessContext(wt.HANDLE(-4)), 'could not set per-monitor DPI coordinates')
        self.u.SetForegroundWindow.argtypes = [wt.HWND]
        self.u.GetForegroundWindow.restype = wt.HWND
        self.u.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
        self.u.GetWindowRect.argtypes = [wt.HWND, ct.POINTER(wt.RECT)]
        self.u.GetClientRect.argtypes = [wt.HWND, ct.POINTER(wt.RECT)]
        self.u.ScreenToClient.argtypes = [wt.HWND, ct.POINTER(wt.POINT)]
        self.u.SetWindowPos.argtypes = [wt.HWND, wt.HWND, ct.c_int, ct.c_int, ct.c_int, ct.c_int, wt.UINT]
        self.begin_gesture()

    def begin_gesture(self):
        # May focus only our main window, only before a new input gesture. Do not recover
        # mid-key/mid-click or re-send anything on an unexpected change of focus.
        require(self.w.owned(), 'stale HWND before activating QA window')
        if not terminal.foreground_owned(self.w):
            self.w.command('focus_owned_window')
            wait(lambda: terminal.foreground_owned(self.w), 'owned window is not foreground; no key sent',4)
        self.foreground()

    def foreground(self):
        own=self.w.owned();fg=self.u.GetForegroundWindow()
        require(own and fg==self.w.hw, f'refusing input: target_alive={own}, foreground_state={"none" if not fg else "other"}')

    def foreground_to(self, other):
        self.foreground()
        require(other.owned() and other.hw != self.w.hw and other.p.pid != self.w.p.pid,
                'native activation target must be another live owned window')
        # Ask Windows to change foreground; never synthesize focus messages or
        # send any input to the second window. The existing targeted UIA helper
        # is the fallback if Windows rejects the direct request.
        if not self.u.SetForegroundWindow(wt.HWND(other.hw)):
            other.command('focus_owned_window')
        wait(lambda: other.owned() and self.u.GetForegroundWindow() == other.hw,
             'could not safely transfer native foreground to the second owned HWND', 4)

    def place(self, x, y, width, height):
        require(self.w.owned(), 'stale HWND before SetWindowPos')
        require(self.u.SetWindowPos(self.h, None, x, y, width, height, 0x0014),
                'owned SetWindowPos failed')  # NOZORDER | NOACTIVATE

    def post(self, msg, wp, lp, delay=.095):
        self.foreground()
        require(self.u.PostMessageW(self.h, msg, wp, lp), f'owned HWND rejected message 0x{msg:x}')
        time.sleep(delay)
        self.foreground()

    def pointer(self, x, y, msg=0x200, wp=0):
        self.foreground()
        point = wt.POINT(x, y)
        rect = wt.RECT()
        require(self.u.ScreenToClient(self.h, ct.byref(point)) and self.u.GetClientRect(self.h, ct.byref(rect))
                and 0 <= point.x < min(rect.right, 32768) and 0 <= point.y < min(rect.bottom, 32768),
                'RDP input coordinates outside owned client')
        if msg in (0x20a, 0x20e):
            require(-32768 <= x < 32768 and -32768 <= y < 32768, 'wheel screen coordinates exceed Win32 bounds')
            lp = ((y & 0xffff) << 16) | (x & 0xffff)
        else:
            lp = (point.y << 16) | point.x
        if msg != 0x200:
            # winit resolves buttons/wheel using the LAST CursorMoved event, not their lParam.
            # With a synthetic cursor, TrackMouseEvent can enqueue a leave between a delayed move
            # and button. Re-establish the local pointer in the same owned HWND queue, without
            # touching the system cursor or injecting a global mouse/button event.
            adjacent = point.x+1 if point.x+1 < rect.right else point.x-1
            for px in (adjacent, point.x):
                self.foreground()
                require(self.u.PostMessageW(self.h, 0x200, 0, (point.y<<16)|px), 'owned pointer move rejected')
        self.post(msg, wp, lp)

    def click_point(self, x, y):
        self.pointer(x, y)
        self.pointer(x, y, 0x201, 1)
        self.pointer(x, y, 0x202)

    def half_key(self,key,down,delay=.095):
        scan = self.u.MapVirtualKeyW(key, 0) & 255
        require(scan != 0, 'unmapped QA virtual key')
        self.post(0x100 if down else 0x101, key, 1 | (scan<<16) | (0 if down else (3<<30)),delay)

    def key(self,key):
        self.half_key(key,True)
        self.half_key(key,False)

    def screenshot(self):
        require(self.w.owned(), 'stale owned window during capture')
        # Pillow 13 ImageGrab(window=HWND) obtains the window client DC and uses
        # GetClientRect, not DWM extended frame bounds or the non-client title bar.
        rect, origin = wt.RECT(), wt.POINT(0, 0)
        self.u.ClientToScreen.argtypes = [wt.HWND, ct.POINTER(wt.POINT)]
        require(self.u.GetClientRect(self.h, ct.byref(rect)) and self.u.ClientToScreen(self.h, ct.byref(origin)),
                'owned client geometry unavailable')
        image = ImageGrab.grab(window=self.w.hw).convert('RGB')
        require(image.size == (rect.right-rect.left, rect.bottom-rect.top),
                f'owned capture {image.size} does not match client {(rect.right, rect.bottom)}')
        require(self.w.owned(), 'stale owned window during capture')
        return image, (origin.x, origin.y)


def desktop(w, focused=None):
    hits = [r for r in rows(w) if r['enabled'] and r['name'] == DESKTOP and r['w'] >= 240 and r['h'] >= 180]
    require(len(hits) <= 1, 'RDP desktop canvas is ambiguous')
    return hits[0] if hits and (focused is None or hits[0]['focused'] == focused) else None


def tile_image(row, col):
    tile = Image.new('RGB', (48, 36))
    tile.putdata([(140+row+y//6, 77+col+x//6, 51) for y in range(36) for x in range(48)])
    return tile


def score_tile(image, xf, yf, sx, sy, row, col):
    # Sample block interiors, not edges affected by texture filtering. Small shifts in roundoff
    # must not hide a single-channel, single-level scroll change.
    locs = [(round(xf+sx*x), round(yf+sy*y)) for y in range(3, 36, 6) for x in range(3, 48, 6)]
    if not all(0 <= x < image.width and 0 <= y < image.height for x, y in locs):
        return None
    rgb = [image.getpixel(p) for p in locs]
    expected = [(140+row+y, 77+col+x, 51) for y in range(6) for x in range(8)]
    matches = sum(a == b for a, b in zip(rgb, expected))
    return matches, rgb


def frame(io, w, row, col, reference=None):
    canvas = desktop(w)
    if not canvas:
        return None
    image, (left, top) = io.screenshot()
    # RDP view can expose either the texture rect or its containing focusable viewport.
    scale = min(canvas['w']/1024, canvas['h']/768)
    if scale < .30:
        return None
    x = canvas['x']-left+(canvas['w']-1024*scale)/2
    y = canvas['y']-top+(canvas['h']-768*scale)/2
    if reference:
        sx, sy = reference['origin_screen']
        require(abs(scale-reference['scale']) < .001 and abs(sx-left-x) <= 2 and abs(sy-top-y) <= 2,
                'RDP geometry changed between RGB samples')
        candidates = [(sx-left, sy-top)]
    else:
        candidates = [(x+dx, y+dy) for dx in (0, -1, 1, -2, 2) for dy in (0, -1, 1, -2, 2)]
    for xf, yf in candidates:
        scored = score_tile(image, xf, yf, scale, scale, row, col)
        if not scored or scored[0] < 43:
            continue
        # Independent check that the tile is atop a full-size remote surface, rather than a
        # thumbnail or a legend. The fixture never paints outside its top-left 48x36 tile.
        blacks = [(round(xf+rx*scale), round(yf+ry*scale)) for rx, ry in ((94, 65), (511, 383), (1015, 758))]
        if not all(0 <= xx < image.width and 0 <= yy < image.height and image.getpixel((xx, yy)) == (0, 0, 0)
                   for xx, yy in blacks):
            continue
        return image, {'matching_pixels': scored[0], 'samples': scored[1], 'remote_size': [1024, 768],
                       'origin_screen': [xf+left, yf+top], 'scale': scale, 'size_px': image.size,
                       'canvas_uia_px': [canvas[k] for k in ('x', 'y', 'w', 'h')]}
    return None


def observe_frame(w, io, evidence, file, row, col, reference=None, accept=None):
    def observed():
        candidate = frame(io, w, row, col, reference)
        return candidate if candidate and (accept is None or accept(candidate[1])) else None
    image, detail = wait(observed,
                         f'fixture RGB tile not rendered for row={row}, col={col}')
    destination = evidence/file
    image.save(destination)
    detail.update(file=file, sha256=qa.sha(destination), grid=[row, col])
    return detail


def screenshot(io, evidence, file):
    image, _ = io.screenshot()
    image.save(evidence/file)
    return {'file': file, 'sha256': qa.sha(evidence/file), 'size_px': image.size}


def point(detail, x, y):
    return tuple(round(o+d*detail['scale']) for o, d in zip(detail['origin_screen'], (x, y)))


def match_mouse(events, flag, x, y, tolerance=5):
    for e in events:
        m = re.fullmatch(r'QA_MOUSE (\d+) (\d+) (\d+)', e)
        if m:
            f, px, py = map(int, m.groups())
            if f == flag and abs(px-x) <= tolerance and abs(py-y) <= tolerance:
                return e
    return None


def run_input(w, io, peer, evidence, initial, record, args, home, session_start):
    # Use a far corner first to catch wrong remote dimensions / letterbox transforms.
    x, y = point(initial, 1000, 740)
    io.begin_gesture()
    io.click_point(x, y)
    try:
        wait(lambda: desktop(w, focused=True), 'RDP canvas did not gain keyboard focus after click', 5)
    except RuntimeError as err:
        state=desktop(w);active=[(r['name'],r['type']) for r in rows(w) if r['focused']];events=[v for v in peer.events() if v.startswith(('QA_MOUSE ','QA_SCROLL ','QA_SCANCODE '))]
        raise RuntimeError(f'{err}; owned={terminal.foreground_owned(w)} canvas={state} wanted={(x,y)} active={active} peer={events[-10:]}') from err
    # The first click may only focus the surface. Verify a separate remote move and button pair.
    tail = len(peer.events())
    x, y = point(initial, 991, 733)
    io.pointer(x, y)
    remote_far = wait(lambda: match_mouse(peer.events(tail), 2048, 991, 733), 'far corner remote mapping failed')
    x, y = point(initial, 37, 45)
    tail = len(peer.events())
    io.click_point(x, y)
    pointer = [wait(lambda: match_mouse(peer.events(tail), flags, 37, 45), f'missing peer mouse flags {flags}')
               for flags in (2048, 36864, 4096)]
    observed = peer.events(tail)
    require([observed.index(e) for e in pointer] == sorted(observed.index(e) for e in pointer), 'pointer order changed')
    record('pointer_peer', {'callbacks': pointer, 'far_corner': remote_far})

    tail = len(peer.events())
    io.begin_gesture()
    require(desktop(w, focused=True), 'RDP canvas not keyboard-focused')
    io.key(ord('A'))
    for marker in ('QA_SCANCODE 30 0', 'QA_SCANCODE 30 32768'):
        peer_wait(peer, tail, marker)
    key_pair = [e for e in peer.events(tail) if e.startswith(('QA_SCANCODE ', 'QA_UNICODE '))]
    require(key_pair == ['QA_SCANCODE 30 0', 'QA_SCANCODE 30 32768'], 'A did not arrive as exactly one down/up pair')
    record('keyboard_peer', key_pair)

    row, col = 13, 8
    frames = [initial]
    callbacks = []
    # Native WM_MOUSEHWHEEL +120 means tilt RIGHT. This must reach the RDP peer as +120,
    # independent of the egui/winit intermediate axis convention.
    def aim_canvas():
        # If something else legitimately took focus *between* complete gestures, require
        # the same live image and absence of a challenge, then explicitly click it again.
        io.begin_gesture()
        require(desktop(w) is not None and not {TRUST,PROMPT,'Cancel'}.intersection(names(w)), 'live image is not the active destination')
        if not desktop(w,focused=True):
            io.click_point(x,y)
            wait(lambda: desktop(w,focused=True),'same live canvas not focused after explicit click')
    for msg, mask, expected_delta, filename in ((0x20a, 0x200, 120, '03-vertical-wheel.png'),
                                                (0x20e, 0x400, 120, '04-horizontal-wheel.png')):
        tail = len(peer.events())
        aim_canvas()
        io.pointer(x, y, msg, 120 << 16)
        event = wait(lambda: next((e for e in peer.events(tail) if e.startswith('QA_SCROLL ')), None),
                     'wheel did not reach independent peer')
        flags, delta, px, py, next_row, next_col = map(int, event.split()[1:])
        require(flags & 0x600 == mask and delta == expected_delta and abs(px-37) <= 5 and abs(py-45) <= 5,
                f'wrong wheel axis, signed delta or mapping: {event}')
        expected = (row-delta//120, col) if mask == 0x200 else (row, col+delta//120)
        require((next_row, next_col) == expected, f'wheel did not change the expected region: {event}')
        row, col = expected
        callbacks.append(event)
        frames.append(observe_frame(w, io, evidence, filename, row, col, reference=initial))
    record('wheel_peer', callbacks)
    require(frames[0]['samples'] != frames[1]['samples'] != frames[2]['samples']
            and frames[0]['samples'] != frames[2]['samples'], 'wheel did not change real pixels')
    record('rendered_changed_pixels', frames)

    # Change focus within our own HWND (modal), keeping the TCP peer active, and send a
    # different targeted key. This avoids touching an unrelated foreground window.
    aim_canvas()
    tail = len(peer.events())
    io.half_key(ord('C'),True)
    peer_wait(peer,tail,'QA_SCANCODE 46 0')
    w.click('Settings')
    peer_wait(peer,tail,'QA_SCANCODE 46 32768')
    io.half_key(ord('C'),False)  # physical release in modal must not duplicate the remote release
    require([e for e in peer.events(tail) if e.startswith('QA_SCANCODE ')]==['QA_SCANCODE 46 0','QA_SCANCODE 46 32768'], 'held key was not released exactly once on focus loss')
    enabled(w, 'Cancel')
    wait(lambda: not desktop(w, focused=True), 'settings did not take focus away from RDP')
    io.begin_gesture()
    require('Cancel' in names(w) and not desktop(w,focused=True),'refusing the background-key test without the owned modal')
    tail = len(peer.events())
    io.key(ord('B'))
    time.sleep(.75)
    require(not any(e.startswith(('QA_SCANCODE ', 'QA_UNICODE ')) or e == 'QA_CLOSED' for e in peer.events(tail)),
            'keyboard reached background RDP or its socket closed')
    require(not desktop(w, focused=True), 'background probe re-focused RDP')
    w.click('Cancel')
    wait(lambda: 'Cancel' not in names(w), 'settings modal did not close')
    io.begin_gesture()
    io.click_point(x, y)
    wait(lambda: desktop(w, focused=True), 'RDP did not regain keyboard focus')
    io.begin_gesture()
    require(desktop(w,focused=True),'refusing refocus key outside the active live image')
    tail = len(peer.events())
    io.key(ord('B'))
    for marker in ('QA_SCANCODE 48 0', 'QA_SCANCODE 48 32768'):
        peer_wait(peer, tail, marker)
    record('focus_isolation', {'held_on_opening_settings':['QA_SCANCODE 46 0','QA_SCANCODE 46 32768'], 'background_keys': 0, 'refocus_control': ['QA_SCANCODE 48 0', 'QA_SCANCODE 48 32768']})

    canvas = load('rdp_canvas_checks', 'fixture/rdp_window_canvas.py')
    local = sys.modules[__name__]
    for gate, check in (
        ('native_focus_release', lambda: canvas.native_release(local, w, io, peer, args, home,
                                                                frames[-1], session_start)),
        ('scaled_canvas_after_resize', lambda: canvas.resized_canvas(local, w, io, peer, evidence,
                                                                     frames[-1], session_start)),
    ):
        try:
            detail = check()
        except RuntimeError as err:
            # Keep executing the existing gates; no failed extension becomes verified.
            record(gate+'_failure', str(err))
        else:
            record(gate, detail)


def seed_home(args, home, clean, peer):
    (home/'PORTICO-QA-OWNED').write_bytes(b'Portico RDP window fixture\n')
    payload = f'{peer.user}\n{peer.good}\n{peer.wrong}\n'.encode('ascii')
    child = sp.run([args.seed, home, str(peer.port)], cwd=home, env=clean, input=payload, capture_output=True,
                   timeout=15, creationflags=sp.CREATE_NO_WINDOW)
    require(child.returncode == 0, 'disposable RDP seed failed (output suppressed)')
    db_file = home/'profile/profiles-v1.json'
    raw = db_file.read_bytes()
    db = json.loads(raw)
    require(peer.good.encode('ascii') not in raw and peer.wrong.encode('ascii') not in raw,
            'plaintext synthetic passwords were written to profile')
    profiles = {r['fields']['name']: r for r in db['profiles']}
    require(set(profiles) == {'QA RDP Good', 'QA RDP Wrong', 'QA RDP Prompt'}
            and all(r['fields']['protocol'] == 'rdp' and r['fields']['host'] == '127.0.0.1'
                    and r['fields']['port'] == peer.port for r in profiles.values())
            and profiles['QA RDP Prompt']['password'] is None
            and all(profiles[n]['password'] is not None for n in ('QA RDP Good', 'QA RDP Wrong'))
            and db['settings']['language'] == 'en', 'unexpected disposable profile layout')


def exercise(args, home, clean, peer, record):
    seed_home(args, home, clean, peer)
    pin = home/'profile/rdp-leaves-v1.json'
    require(not pin.exists(), 'fresh seed has a persisted pin')
    with OwnedWindow(args.exe, home, clean) as w:
        enabled(w, 'Language: English')
        io = OwnedInput(w)
        record('owned_window', {'pid': w.p.pid, 'hwnd': w.hw, 'isolated_store': True})

        start = connect(w, 'QA RDP Prompt', peer)
        enabled(w, TRUST)
        enabled(w, peer.fingerprints['a'])
        enabled(w, f'127.0.0.1:{peer.port}')
        require(PROMPT not in names(w) and not pin.exists(), 'trust gate asked for a password or persisted prematurely')
        counts(peer, start, login=[])
        record('exact_leaf', {'visible_der_sha256': peer.fingerprints['a'], 'endpoint': f'127.0.0.1:{peer.port}',
                              'capture': screenshot(io, args.evidence, '01-first-trust.png')})
        w.click('Cancel')
        peer_wait(peer, start, 'QA_CLOSED')
        require(not pin.exists() and not {TRUST, PROMPT}.intersection(names(w)), 'cancel left a pin or challenge')
        record('first_trust_cancel', counts(peer, start, closed=True, login=[]))
        if '×' in names(w):
            close_tab(w)

        start = connect(w, 'QA RDP Good', peer)
        enabled(w, TRUST)
        enabled(w, peer.fingerprints['a'])
        counts(peer, start, login=[])
        w.click('Trust')
        peer_wait(peer, start, 'QA_READY')
        no_modal_until(w, lambda n: DESKTOP in n)
        peer_state = counts(peer, start, login=['QA_LOGIN 1'], ready=1)
        peer_state['initial_frame'] = observe_frame(w, io, args.evidence, '02-initial-frame.png', 13, 8)
        saved = verify_pin(pin, peer)
        record('nla_login', peer_state)
        run_input(w, io, peer, args.evidence, peer_state['initial_frame'], record, args, home, start)
        close_tab(w)
        peer_wait(peer, start, 'QA_CLOSED')
        counts(peer, start, closed=True, login=['QA_LOGIN 1'], ready=1)
        tail = len(peer.events())
        time.sleep(.35)
        require(len(peer.events()) == tail, 'tab closed but a new connection started automatically')
        start = connect(w, 'QA RDP Good', peer)
        no_modal_until(w, lambda n: DESKTOP in n and 'QA_READY' in peer.events(start))
        fresh = observe_frame(w, io, args.evidence, '05-reconnected.png', 13, 8)
        require(pin.read_bytes() == saved, 'manual reconnect changed persisted DER pin')
        reconnect = counts(peer, start, login=['QA_LOGIN 1'], ready=1)
        close_tab(w)
        peer_wait(peer, start, 'QA_CLOSED')
        counts(peer, start, closed=True, login=['QA_LOGIN 1'], ready=1)
        record('close_reconnect', {'first_socket_closed': True, 'new_connection': reconnect, 'frame': fresh})

        # Positive control for the same no-password profile used after renewal. Its prompt
        # must be detectable before we can use absence of that prompt as security evidence.
        start = connect(w, 'QA RDP Prompt', peer)
        no_modal_until(w, lambda n: PROMPT in n, forbidden=(TRUST,))
        counts(peer, start, login=[])
        w.click('Cancel')
        peer_wait(peer, start, 'QA_CLOSED')
        record('trusted_no_password_prompt_control', counts(peer, start, closed=True, login=[]))
        if '×' in names(w):
            close_tab(w)

        # Type only OUR decimal, generated, one-use fixture value into the synthetic
        # masked edit; never use SetValue, clipboard, system keyboard injection or argv.
        start = connect(w, 'QA RDP Prompt', peer)
        no_modal_until(w, lambda n: PROMPT in n, forbidden=(TRUST,))
        counts(peer,start,login=[])
        def secret_field():
            hits=[r for r in rows(w) if r['enabled'] and r['name']=='Manual password entry' and r['type']=='ControlType.Edit']
            require(len(hits)==1,'ambiguous or missing temporary masked password field')
            return hits[0]
        io.begin_gesture()
        r=secret_field()
        # Focus (not ValuePattern) enables accessible keyboard-only entry; confirm actual
        # focus from the owned UIA tree before injecting even a synthetic digit.
        require(w.command('focus_masked_field',r['name'],r).get('requested') is True, 'masked focus not requested')
        wait(lambda: secret_field()['focused'],'masked password field did not gain accessible focus',5)
        require(len(peer.good)==20 and peer.good.isascii() and peer.good.isdecimal(),'refusing non-fixture secret input')
        for chunk in range(0,len(peer.good),4):
            io.begin_gesture()
            require(PROMPT in names(w),'temporary prompt closed before keyboard entry')
            target=secret_field()
            if not target['focused']:
                require(w.command('focus_masked_field',target['name'],target).get('requested') is True, 'refusing digits for unfocused field')
                wait(lambda: secret_field()['focused'],'temporary password target not focused',3)
            for char in peer.good[chunk:chunk+4]:
                io.half_key(ord(char),True,.045);io.half_key(ord(char),False,.018)
        enabled(w,'Send')
        require(peer.good not in names(w),'secret visible in the accessibility tree')
        w.click('Send')
        # Log only the fixture lifecycle and predeclared UI states; never log field content.
        def accepted_once():
            views=names(w);events=peer.events(start)
            if BAD_PASSWORD in views or 'QA_CLOSED' in events or 'QA_LOGIN 0' in events:
                markers=[e for e in events if e in ('QA_STAGE 1','QA_LOGIN 0','QA_LOGIN 1','QA_READY','QA_CLOSED')]
                raise RuntimeError(f'masked one-time login refused, peer lifecycle={markers}, nla_failure={BAD_PASSWORD in views}')
            return 'QA_READY' in events
        wait(accepted_once,'accepted masked one-time password did not activate a desktop')
        no_modal_until(w,lambda n: DESKTOP in n)
        ephemeral=counts(peer,start,login=['QA_LOGIN 1'],ready=1)
        close_tab(w);peer_wait(peer,start,'QA_CLOSED')
        data=json.loads((home/'profile/profiles-v1.json').read_text('utf-8'))
        require(next(r for r in data['profiles'] if r['fields']['name']=='QA RDP Prompt')['password'] is None
                and pin.read_bytes()==saved,'one-time credential or new trust was persisted')
        record('one_time_login_unsaved',dict(ephemeral,persisted=False))

        start = connect(w, 'QA RDP Wrong', peer)
        no_modal_until(w, lambda n: BAD_PASSWORD in n)
        peer_wait(peer, start, 'QA_CLOSED')
        state = counts(peer, start, closed=True)
        require(DESKTOP not in names(w) and pin.read_bytes() == saved, 'wrong password rendered a desktop or changed the pin')
        record('wrong_password', {**state, 'ui': BAD_PASSWORD})
        if '×' in names(w):
            close_tab(w)

        peer.select_leaf('b')
        record('renewed_leaf_probe', peer.tls_probe('b'))
        start = connect(w, 'QA RDP Prompt', peer)
        no_modal_until(w, lambda n: BAD_CERT in n)
        peer_wait(peer, start, 'QA_CLOSED')
        state = counts(peer, start, closed=True, login=[])
        require(not {TRUST, PROMPT, DESKTOP}.intersection(names(w)) and pin.read_bytes() == saved,
                'same-key renewal prompted, activated, or updated the original pin')
        record('same_key_renewal_refused', {**state, 'ui': BAD_CERT, 'old_pin_sha256': qa.sha(pin),
                                           'capture': screenshot(io, args.evidence, '06-renewal-refused.png')})


def pixel_oracle_selfcheck():
    # Validate that the exact oracle rejects unchanged or placeholder pixels, without GUI.
    base, v, h = tile_image(13, 8), tile_image(12, 8), tile_image(12, 9)
    for img, row, col in ((base, 13, 8), (v, 12, 8), (h, 12, 9)):
        require(score_tile(img, 0, 0, 1, 1, row, col)[0] == 48, 'tile oracle rejected reference')
        require(score_tile(base, 0, 0, 1, 1, row+2, col)[0] == 0, 'tile oracle accepted wrong colors')
    require(score_tile(base, 0, 0, 1, 1, 12, 8)[0] == 0
            and score_tile(v, 0, 0, 1, 1, 12, 9)[0] == 0, 'oracle cannot distinguish a one-level scroll')
    return True


def headless_nla(peer, client, clean):
    p = peer.box/'pin-a'
    p.mkdir()
    (p/'server-cert.der').write_bytes((peer.box/'leaf-a.der').read_bytes())
    checks = {}
    for case, password, success in (('good', peer.good, True), ('wrong', peer.wrong, False)):
        start = len(peer.events())
        rc, output, error, supplied = fixture.proof.invoke(client, peer.port, p, peer.user, password, True, peer.box, clean)
        peer_wait(peer, start, 'QA_CLOSED')
        evidence = counts(peer, start, closed=True, login=['QA_LOGIN 1'] if success else None, ready=int(success))
        require(supplied, 'headless proof did not request synthetic credential')
        if success:
            require(rc == 0 and not error and output[1:] == ['RDP_SECRET_REQUEST', 'RDP_CLIENT_ACTIVATED',
                                                             *fixture.proof.FRAMES], 'headless NLA/frame proof failed')
            relevant = [e for e in peer.events(start) if e.startswith(('QA_SCANCODE ', 'QA_SCROLL '))
                        or e == 'QA_MOUSE 2048 37 45']
            require(relevant == fixture.proof.INPUT, 'headless peer input control failed')
            evidence.update(frames=fixture.proof.FRAMES, input=relevant)
        else:
            require(rc == 1 and error == 'RDP_CREDSSP_FAILED' and output[1:] == ['RDP_SECRET_REQUEST'],
                    'headless invalid-password control failed')
        checks[case] = evidence
    return checks


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ('sdk', 'runtime', 'gcc', 'work', 'evidence'):
        p.add_argument('--'+key, type=Path, required=True)
    for key in ('exe', 'seed', 'probe-client'):
        p.add_argument('--'+key, type=Path)
    p.add_argument('--fixture-only', action='store_true', help='build/test the peer without starting the main EXE')
    a = p.parse_args()
    if sys.platform != 'win32' or (not a.fixture_only and not (a.exe and a.seed)):
        p.error('requires Windows, and --exe plus --seed in GUI mode')
    if a.probe_client and not a.fixture_only:
        p.error('--probe-client is only supported with --fixture-only')
    for key, value in vars(a).items():
        if isinstance(value, Path):
            setattr(a, key, value.resolve(strict=key not in ('work', 'evidence')))
    a.evidence.mkdir(parents=True, exist_ok=False)
    a.work.mkdir(parents=True, exist_ok=True)
    result = {'status': 'running', 'mode': 'fixture-only' if a.fixture_only else 'gui',
              'exe_sha256': qa.sha(a.exe) if a.exe else None, 'checks': {}, 'verified_gates': {}}

    def save():
        temp = a.evidence/'results.partial'
        temp.write_text(json.dumps(result, indent=2)+'\n', encoding='utf-8')
        temp.replace(a.evidence/'results.json')

    def record(key, value):
        require(key not in result['checks'], f'duplicate acceptance check: {key}')
        result['checks'][key] = value
        if key in GATES:
            result['verified_gates'][key] = True
        save()

    save()
    try:
        with tempfile.TemporaryDirectory(prefix='rdp-window-', dir=a.work) as temp:
            box = Path(temp).resolve()
            home = box/'home'
            clean = qa.child_env(home)
            with fixture.Peer(a, box/'peer', clean).listening() as peer:
                record('initial_leaf_probe', peer.tls_probe('a'))
                record('pixel_oracle_selfcheck', pixel_oracle_selfcheck())
                if a.fixture_only:
                    if a.seed:
                        seed_home(a, home, clean, peer)
                        record('seed_disposable_dpapi_profiles', True)
                    if a.probe_client:
                        record('headless_nla_and_input', headless_nla(peer, a.probe_client, clean))
                    peer.select_leaf('b')
                    record('renewed_leaf_probe', peer.tls_probe('b'))
                else:
                    exercise(a, home, clean, peer, record)
        if not a.fixture_only:
            missing = GATES - result['verified_gates'].keys()
            require(not missing, f'missing GUI acceptance gates: {sorted(missing)}')
        result['status'] = 'fixture-passed' if a.fixture_only else 'passed'
        return 0
    except (Exception, KeyboardInterrupt) as e:
        result.update(status='failed', failure=f'{type(e).__name__}: {e}',
                      location=[f'{Path(f.filename).name}:{f.lineno} {f.name}' for f in traceback.extract_tb(e.__traceback__)[-5:]])
        print(result['failure'], file=sys.stderr)
        return 1
    finally:
        save()


if __name__ == '__main__':
    raise SystemExit(main())
