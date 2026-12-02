"""Real HWND foreground and same-monitor canvas checks for windows-rdp-window.py."""
from contextlib import contextmanager
import ctypes as ct
from ctypes import wintypes as wt
import time


MOVE, LEFT_DOWN, LEFT_UP = 2048, 36864, 4096
CAP = "Don't upscale"
REMOTE = (1024, 768)


def input_edges(events):
    return [e for e in events if e.startswith(('QA_SCANCODE ', 'QA_UNICODE '))
            or (e.startswith('QA_MOUSE ') and int(e.split()[1]) != MOVE)]


def aim(api, w, io, frame, remote):
    io.begin_gesture()
    api.require(api.desktop(w) and not {api.TRUST, api.PROMPT, 'Cancel'}.intersection(api.names(w)),
                'no unblocked RDP canvas for input control')
    io.click_point(*api.point(frame, *remote))
    api.wait(lambda: api.desktop(w, focused=True), 'owned canvas did not gain widget focus', 5)
    io.foreground()


def native_release(api, w, io, peer, args, home, frame, session_start):
    other_home = home.parent/'focus-target-home'
    other_env = api.qa.child_env(other_home)
    # No seed, no saved endpoints or credentials, no RDP connection in this instance.
    with api.OwnedWindow(args.exe, other_home, other_env) as second, \
            stage_foreground(api, w, io, second, frame) as (frame, cursor_at_primary):
        api.require(second.owned() and w.owned() and second.p.pid != w.p.pid and second.hw != w.hw,
                    'the foreground destination is not a distinct, owned instance')
        api.wait(lambda: api.names(second), 'second owned window did not finish drawing', 8)
        # Win32 is allowed to resynchronize a captured pointer to its physical position
        # during foreground transfer. Hold at that exact position, rather than inventing
        # a different coordinate whose native re-synchronization resembles a spurious drag.
        cursor = cursor_at_primary()
        remote = tuple(round((c-o)/frame['scale']) for c,o in zip(cursor, frame['origin_screen']))
        api.require(all(6 <= a < b-6 for a,b in zip(remote,REMOTE)), 'stationary pointer outside RGB-verified image')
        aim(api, w, io, frame, remote)
        api.require(cursor_at_primary() == cursor, 'system pointer moved before hold')
        tail = len(peer.events())
        io.half_key(ord('D'), True)
        api.peer_wait(peer, tail, 'QA_SCANCODE 32 0')
        io.pointer(*cursor, 0x201, 1)
        down = api.wait(lambda: api.match_mouse(peer.events(tail), LEFT_DOWN, *remote),
                        'peer did not see held left button', 5)
        api.require(api.desktop(w, focused=True), 'canvas lost widget focus before foreground transfer')
        io.foreground()
        time.sleep(.25)  # distinguish a queued PointerGone from release due to foreground loss
        io.foreground()
        api.require(cursor_at_primary() == cursor, 'system pointer moved during the hold; no unsafe retry')
        before = input_edges(peer.events(tail))
        api.require(before == ['QA_SCANCODE 32 0', down],
                    f'input was not held before native foreground transfer: {before}')
        # No key-up, button-up, modal, resize, WM_KILLFOCUS or app-generated focus message.
        io.foreground_to(second)

        def released():
            api.require(second.owned() and w.owned() and io.u.GetForegroundWindow() == second.hw,
                        'second owned window did not retain foreground during release observation')
            api.require(cursor_at_primary() == cursor, 'second window covered the stationary pointer or pointer moved')
            edges = input_edges(peer.events(tail))
            return edges if 'QA_SCANCODE 32 32768' in edges and any(
                e.startswith('QA_MOUSE 4096 ') for e in edges) else None

        try:
            api.wait(released, 'peer did not release both inputs on native foreground loss', 5)
        except RuntimeError as err:
            raise RuntimeError(f'{err}; peer input edges={input_edges(peer.events(tail))}') from err
        time.sleep(.35)
        after = released()
        up = down.replace(f'QA_MOUSE {LEFT_DOWN} ', f'QA_MOUSE {LEFT_UP} ', 1)
        api.require(after and after[:2] == before and sorted(after[2:]) == sorted(['QA_SCANCODE 32 32768', up]),
                    f'held inputs were not released exactly once at the last remote position: {after}')
        # Reacquire main while the second instance remains alive, then check the next gestures.
        aim(api, w, io, frame, remote)
        tail = len(peer.events())
        io.key(ord('D'))
        io.click_point(*cursor)
        api.peer_wait(peer, tail, 'QA_SCANCODE 32 32768')
        api.peer_wait(peer, tail, up)
        refocused = input_edges(peer.events(tail))
        api.require(refocused == ['QA_SCANCODE 32 0', 'QA_SCANCODE 32 32768', down, up],
                    f'input control after foreground restore failed: {refocused}')
        io.foreground()
        api.require(api.desktop(w, focused=True), 'canvas did not retain widget focus after restore control')
        session = api.counts(peer, session_start, login=['QA_LOGIN 1'], ready=1)
        return {'primary': {'pid': w.p.pid, 'hwnd': w.hw},
                'second': {'pid': second.p.pid, 'hwnd': second.hw, 'isolated_unseeded_store': True},
                'foreground_sequence': [w.hw, second.hw, w.hw],
                'stationary_system_cursor_screen_px': cursor, 'held_remote_target': remote, 'cursor_stayed_over_primary': True,
                'canvas_focused_before_and_after': True, 'edges_before_switch': before,
                'edges_after_switch': after[2:], 'foreground_restored_control': refocused,
                'same_socket': session}


class MonitorInfo(ct.Structure):
    _fields_ = [('size', wt.DWORD), ('monitor', wt.RECT), ('work', wt.RECT), ('flags', wt.DWORD)]


def rect_values(rect):
    return (rect.left, rect.top, rect.right, rect.bottom)


def monitor_info(api, io):
    u = io.u
    u.MonitorFromWindow.argtypes = [wt.HWND, wt.DWORD]
    u.MonitorFromWindow.restype = wt.HANDLE
    u.GetMonitorInfoW.argtypes = [wt.HANDLE, ct.POINTER(MonitorInfo)]
    u.GetDpiForWindow.argtypes = [wt.HWND]
    u.GetDpiForWindow.restype = wt.UINT
    monitor = u.MonitorFromWindow(io.h, 2)
    dpi = u.GetDpiForWindow(io.h)
    api.require(monitor and dpi, 'owned window monitor or DPI unavailable')
    return monitor, dpi, work_area(api, u, monitor)


def work_area(api, u, monitor):
    info = MonitorInfo(size=ct.sizeof(MonitorInfo))
    api.require(u.GetMonitorInfoW(monitor, ct.byref(info)), 'monitor work area unavailable')
    return rect_values(info.work)


def outer_rect(api, io):
    actual = wt.RECT()
    api.require(io.w.owned() and io.u.GetWindowRect(io.h, ct.byref(actual)), 'owned window geometry unavailable')
    return rect_values(actual)


@contextmanager
def stage_foreground(api, w, io, second, frame):
    """Keep the real pointer over the primary without moving it or sending global input."""
    u = io.u
    u.GetCursorPos.argtypes = [ct.POINTER(wt.POINT)]
    u.WindowFromPoint.argtypes = [wt.POINT]
    u.WindowFromPoint.restype = wt.HWND
    original_monitor, dpi, _ = monitor_info(api, io)
    u.MonitorFromPoint.argtypes = [wt.POINT, wt.DWORD]
    u.MonitorFromPoint.restype = wt.HANDLE
    original = outer_rect(api, io)
    grid = frame['grid']
    def cursor():
        p = wt.POINT()
        api.require(u.GetCursorPos(ct.byref(p)), 'stationary pointer coordinate unavailable')
        return p
    def cursor_at_primary():
        p = cursor()
        api.require(w.owned() and u.WindowFromPoint(p) == w.hw, 'system pointer does not lie over the primary HWND')
        point = wt.POINT(p.x, p.y)
        client = wt.RECT()
        api.require(u.ScreenToClient(io.h, ct.byref(point)) and u.GetClientRect(io.h, ct.byref(client))
                    and 0 <= point.x < client.right and 0 <= point.y < client.bottom,
                    'system pointer is not over the primary client area')
        return (p.x,p.y)

    p = cursor()
    monitor = u.MonitorFromPoint(p, 0)
    api.require(monitor, 'stationary system pointer has no monitor')
    l,t,r,b = work_area(api, u, monitor)
    api.require(l+40 <= p.x <= r-40 and t+80 <= p.y <= b-40,
                f'stationary system pointer {(p.x,p.y)} is not safely inside its monitor work area {(l,t,r,b)}')
    io2 = api.OwnedInput(second)
    width = min((r-l)//2-40, round(900*dpi/96))
    height = min(b-t-32, round(620*dpi/96))
    io2.place(l+16 if p.x >= (l+r)//2 else r-width-16, t+16, width, height)
    sl,st,sr,sb = outer_rect(api, io2)
    api.require(not (sl <= p.x < sr and st <= p.y < sb), 'cannot park second HWND away from the stationary pointer')
    io.begin_gesture()
    moved = False
    try:
        x,y,xr,yb = original
        if monitor != original_monitor or not (x+24 <= p.x < xr-24 and y+56 <= p.y < yb-24):
            io.place(l+8,t+8,r-l-16,b-t-16)
            moved = True
            api.require(u.MonitorFromWindow(io.h, 2) == monitor and u.GetDpiForWindow(io.h) == dpi,
                        'primary pointer staging did not reach the pointer monitor at the original DPI')
            def fresh():
                state = api.frame(io, w, *grid)
                return state[1] if state and state[1]['canvas_uia_px'] != frame['canvas_uia_px'] else None
            frame = api.wait(fresh, 'RGB canvas unavailable after owned HWND placement', 6)
        cursor_at_primary()
        p = cursor()
        # If the stationary pointer lies over the sidebar/letterbox, shift ONLY the
        # owned primary HWND by the minimum needed. Never move or click the OS pointer.
        ox,oy=frame['origin_screen'];scale=frame['scale'];wpx,hpx=(n*scale for n in REMOTE)
        wx=min(max(p.x,ox+16),ox+wpx-16);wy=min(max(p.y,oy+16),oy+hpx-16)
        if abs(wx-p.x)>1 or abs(wy-p.y)>1:
            x,y,r,b=outer_rect(api,io);io.place(x+round(p.x-wx),y+round(p.y-wy),r-x,b-y);moved=True
            api.require(u.MonitorFromWindow(io.h,2)==monitor and u.GetDpiForWindow(io.h)==dpi,
                        'moving the QA image to the stationary cursor would change monitor or DPI')
            def at_cursor():
                state=api.frame(io,w,*grid)
                if not state:return None
                d=state[1];center=tuple((a-o)/d['scale'] for a,o in zip((p.x,p.y),d['origin_screen']))
                return d if all(6 <= a < n-6 for a,n in zip(center,REMOTE)) else None
            frame=api.wait(at_cursor,'RGB image did not reach stationary cursor on owned HWND',6)
        cursor_at_primary()
        yield frame, cursor_at_primary
    finally:
        if moved and w.owned():
            x,y,r,b = original
            io.place(x,y,r-x,b-y)
            api.require(outer_rect(api, io) == original and u.MonitorFromWindow(io.h, 2) == original_monitor
                        and u.GetDpiForWindow(io.h) == dpi, 'original primary placement was not restored')


def resized_canvas(api, w, io, peer, evidence, before, session_start):
    u = io.u
    u.IsZoomed.argtypes = [wt.HWND]
    u.IsIconic.argtypes = [wt.HWND]
    io.begin_gesture()
    api.require(not u.IsZoomed(io.h) and not u.IsIconic(io.h), 'resize needs an owned normal window')
    monitor, dpi, work = monitor_info(api, io)
    initial = outer_rect(api, io)
    l, t, r, b = work
    large = (l+16, t+16, r-l-32, b-t-32)
    small = (l+16, t+16, min(large[2], round(900*dpi/96)), min(large[3], round(620*dpi/96)))
    api.require(large[3] >= 880 and large[2] >= 1280 and large[3]-small[3] >= 180,
                f'work area cannot exercise both fit modes without changing display settings: {work}')
    row, col = before['grid']

    def resize(target):
        io.place(*target)
        api.require(w.owned() and u.MonitorFromWindow(io.h, 2) == monitor and u.GetDpiForWindow(io.h) == dpi,
                    'resize moved off its original monitor or changed window DPI')
        x, y, width, height = target
        actual = outer_rect(api, io)
        api.require(actual == (x,y,x+width,y+height), f'owned outer rectangle differs from requested size: {actual}')
        return actual

    def observed(file, label, predicate, grid=None):
        state = {}
        def accept(detail):
            state.update(scale=detail['scale'], canvas_uia_px=detail['canvas_uia_px'])
            _, _, width, height = detail['canvas_uia_px']
            return abs(width*3 - height*4) <= 8 and predicate(detail)
        try:
            return api.observe_frame(w, io, evidence, file, *(grid or (row,col)), accept=accept)
        except RuntimeError as err:
            raise RuntimeError(f'{label}: {err}; last RGB-verified geometry={state}; UIA={api.desktop(w)}') from err

    def toggle():
        api.enabled(w, CAP)
        action = w.click(CAP)
        api.require(action.get('toggled') is True or action.get('invoked') is True,
                    'scale checkbox did not accept a targeted UIA action')

    changed = False
    try:
        large_bounds = resize(large)
        large_fit = observed('07-large-fit.png', 'large uncapped', lambda f: f['scale'] > 1.05
                             and all(a > b for a,b in zip(f['canvas_uia_px'][2:], before['canvas_uia_px'][2:]))
                             and all(a > b for a,b in zip(f['size_px'], before['size_px'])))
        toggle(); changed = True
        capped = observed('08-large-dont-upscale.png', 'large capped to exact native pixels',
                          lambda f: all(abs(px-native) <= 1 for px,native in zip(f['canvas_uia_px'][2:],REMOTE)))
        api.require(large_fit['size_px'] == capped['size_px'], 'toggle changed client size')
        toggle(); changed = False
        large_again = observed('09-large-fit-restored.png', 'large fit restored',
                               lambda f: f['canvas_uia_px'] == large_fit['canvas_uia_px'])
        small_bounds = resize(small)
        small_fit = observed('10-small-fit.png', 'small uncapped', lambda f: f['scale'] < .95)
        api.require(all(s < l for s,l in zip(small_fit['size_px'],large_fit['size_px']))
                    and all(s < l for s,l in zip(small_fit['canvas_uia_px'][2:],large_fit['canvas_uia_px'][2:])),
                    'native downsize did not shrink both client and canvas')
        toggle(); changed = True
        small_capped = observed('11-small-dont-upscale.png', 'capped mode must still shrink to fit',
                                lambda f: f['canvas_uia_px'] == small_fit['canvas_uia_px'])
        # Near the lower-right corner catches remote size drift as well as a bad resize transform.
        remote = (1015,758)
        aim(api, w, io, small_capped, (101,115))
        xy = api.point(small_capped, *remote)
        api.require(xy != api.point(large_fit, *remote), 'click control did not move to a new screen position')
        tail = len(peer.events())
        io.click_point(*xy)
        mouse = [api.wait(lambda flag=flag: api.match_mouse(peer.events(tail), flag, *remote, tolerance=4),
                          f'post-resize click missing peer flag {flag} at {remote}', 5)
                 for flag in (MOVE, LEFT_DOWN, LEFT_UP)]
        events = peer.events(tail)
        api.require(events.index(mouse[0]) < events.index(mouse[1]) < events.index(mouse[2])
                    and input_edges(events) == mouse[1:], f'post-resize pointer ordering/count changed: {events}')
        # A fresh, separate wheel gesture. Restore only our own target between gestures,
        # never during a press/release pair. Keep any re-focus click outside the observation.
        io.begin_gesture()
        if not api.desktop(w,focused=True): aim(api,w,io,small_capped,remote)
        api.require(api.desktop(w,focused=True),'unfocused resized canvas before the independent wheel')
        tail = len(peer.events())
        io.pointer(*xy, 0x20a, 120 << 16)
        scroll = api.wait(lambda: next((e for e in peer.events(tail) if e.startswith('QA_SCROLL ')), None),
                          'post-resize scroll did not reach independent peer', 5)
        flags, delta, x, y, next_row, next_col = map(int, scroll.split()[1:])
        api.require(flags & 0x600 == 0x200 and delta == 120 and (x,y) == tuple(map(int,mouse[0].split()[2:]))
                    and (next_row,next_col) == (row-1,col), f'wrong post-resize scroll: {scroll}')
        fresh = observed('12-small-post-resize-peer-update.png', 'fresh post-resize RGB update',
                         lambda f: f['canvas_uia_px'] == small_capped['canvas_uia_px'], (next_row,next_col))
        api.require(fresh['samples'] != small_capped['samples'], 'post-resize scroll did not change RGB samples')
        same = api.counts(peer, session_start, login=['QA_LOGIN 1'], ready=1)
        return {'dpi_unchanged': dpi, 'monitor_work_area_px': work,
                'outer_window_px': {'initial': initial, 'large': large_bounds, 'small': small_bounds},
                'large_fit': large_fit, 'large_capped': capped, 'large_fit_restored': large_again,
                'small_fit': small_fit, 'small_capped': small_capped, 'fresh_peer_update': fresh,
                'remote_geometry_px': REMOTE, 'control_click': {'screen_px': xy, 'expected_remote_px': remote,
                                                                'peer_callbacks': mouse},
                'scroll_callback': scroll, 'same_socket': same}
    finally:
        if w.owned():
            if changed:
                toggle()
            x, y, r, b = initial
            resize((x,y,r-x,b-y))
            api.wait(lambda: (canvas := api.desktop(w)) and
                     all(abs(canvas[key]-px) <= 2 for key,px in zip(('x','y','w','h'),before['canvas_uia_px'])),
                     'original owned canvas geometry not restored', 6)
