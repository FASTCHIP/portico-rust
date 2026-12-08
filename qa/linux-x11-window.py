"""Exercise the installed Fedora RPM on the disposable Xvfb from ci-test-installed.sh."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess as sp
import termios
import time

from PIL import Image
from Xlib import X, Xatom, display, protocol

EXE = Path('/usr/bin/portico')
COLOR = (17, 201, 97)


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def until(child, action, label, seconds=20):
    end = time.monotonic() + seconds
    while child.poll() is None and time.monotonic() < end:
        value = action()
        if value:
            return value
        time.sleep(0.1)
    raise RuntimeError(f'{label}: timeout or app exit ({child.poll()})')


def private_home():
    home = Path(os.environ['HOME']).resolve(strict=True)
    require(Path('/.dockerenv').exists() and os.geteuid() != 0 and
            {n for _, n in socket.if_nameindex()} == {'lo'}, 'requires an offline non-root QA container')
    require(home.parent == Path('/tmp') and home.stat().st_uid == os.geteuid() and
            home.stat().st_mode & 0o077 == 0, 'not a private QA home')
    require(re.fullmatch(r':\d+(?:\.0)?', os.environ['DISPLAY']) and not os.getenv('WAYLAND_DISPLAY') and
            Path(os.environ['XAUTHORITY']).resolve(strict=True) == home/'Xauthority', 'not the private QA display')
    return home


def shell_on_pty(pid):
    # A real resize from the GUI follows connection and terminal focus. Merely
    # spotting a newly spawned child can race the first accepted key event.
    for children in Path(f'/proc/{pid}/task').glob('*/children'):
        try:
            for item in children.read_text().split():
                child = Path('/proc')/item
                if ((child/'exe').samefile('/bin/sh') and b'-i' in (child/'cmdline').read_bytes().split(b'\0') and
                        str((child/'fd/0').readlink()).startswith('/dev/pts/')):
                    fd = os.open(child/'fd/0', os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
                    try:
                        size = termios.tcgetwinsize(fd)
                    finally:
                        os.close(fd)
                    return int(item), size
        except (FileNotFoundError, ProcessLookupError):
            continue
    return None


def count_marker(image):
    colors = image.getcolors(image.width * image.height)
    return sum(count for count, rgb in colors if all(abs(a-b) <= 2 for a, b in zip(rgb, COLOR)))


def check(d, child, home, out):
    # The fresh X server has no window manager or other applications. Still match
    # the process and window identity, not merely the first window on the display.
    pid_atom = d.intern_atom('_NET_WM_PID')

    def owned(win):
        prop = win.get_full_property(pid_atom, Xatom.CARDINAL)
        return (prop is not None and list(prop.value) == [child.pid] and win.get_wm_name() == 'Portico'
                and win.get_attributes().map_state == X.IsViewable)

    def locate():
        matches = [win for win in d.screen().root.query_tree().children if owned(win)]
        require(len(matches) <= 1, 'ambiguous visible Portico window')
        return matches[0] if matches else None

    win = until(child, locate, 'mapped Portico window')
    require(Path(f'/proc/{child.pid}/exe').samefile(EXE), 'window is not from the installed executable')

    def capture():
        require(owned(win), 'lost the owned window before capture')
        g = win.get_geometry()
        require(g.depth in (24, 32) and 650 <= g.width <= 1280 and 420 <= g.height <= 900, 'unexpected Xvfb geometry')
        raw = win.get_image(0, 0, g.width, g.height, X.ZPixmap, 0xffffffff)
        require(len(raw.data) == g.width * g.height * 4, 'expected RGB in 32-bit storage on x86_64 Xvfb')
        return Image.frombytes('RGB', (g.width, g.height), raw.data, 'raw', 'BGRX')

    def rendered():
        frame = capture()
        return frame if len(frame.resize((240, 160)).getcolors(38400)) > 32 else None

    first = until(child, rendered, 'nonblank home screen')
    first.save(out/'home.png')
    until(child, (home/'profile/profiles.lock').is_file, 'private profile opened by app')
    require(count_marker(first) < 64, 'marker already present before input')
    win.set_input_focus(X.RevertToParent, X.CurrentTime)
    d.sync()

    def keys(*args):
        require(owned(win) and d.get_input_focus().focus == win, 'input target is not the owned focused window')
        sp.run(['xdotool', *args], check=True, timeout=8)

    keys('key', 'ctrl+shift+t')
    shell, initial = until(child, lambda: shell_on_pty(child.pid), 'shortcut starting the PTY child')
    print(f'Portico opened its private profile and started a shell on a PTY of size {initial}', flush=True)
    def resized():
        current = shell_on_pty(child.pid)
        if current and current[0] == shell and min(current[1]) > 0 and current[1] != (24, 80):
            return current[1]
        return None
    size = until(child, resized, 'terminal resize after focus')
    proof = home/'terminal-proof'
    require(not proof.exists(), 'pre-existing shell proof')
    # A printed command or a painted caret cannot generate the file or this color block.
    command = r"printf '\033[48;2;17;201;97m%-28s\033[0m\n' PORTICO; printf '%d\n' $((23*29)) > terminal-proof"
    keys('type', '--delay', '20', command)
    keys('key', 'Return')
    expected = f'{23 * 29}\n'.encode('ascii')
    until(child, lambda: proof.is_file() and proof.read_bytes() == expected, 'shell result from keyboard input')

    def colored():
        frame = capture()
        return frame if count_marker(frame) >= 500 else None

    terminal = until(child, colored, 'ANSI true-color output in the actual window')
    terminal.save(out/'terminal.png')
    delete = d.intern_atom('WM_DELETE_WINDOW')
    require(delete in win.get_wm_protocols(), 'client does not advertise normal window close')
    win.send_event(protocol.event.ClientMessage(window=win, client_type=d.intern_atom('WM_PROTOCOLS'),
                                               data=(32, [delete, X.CurrentTime, 0, 0, 0])))
    d.sync()
    require(child.wait(timeout=12) == 0, 'application did not close normally')
    require(not Path(f'/proc/{shell}').exists(), 'PTY shell survived application exit')
    return {'status': 'passed', 'display': 'private Xvfb/X11, software rendering', 'uid': os.geteuid(),
            'window_size': first.size, 'pty_rows_cols': size, 'marker_rgb': COLOR, 'marker_pixels_before': count_marker(first),
            'marker_pixels_after': count_marker(terminal), 'shell_result': expected.decode().strip(),
            'window_exit_code': child.returncode, 'shell_reaped': True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence', type=Path, required=True)
    args = parser.parse_args()
    home = private_home()
    out = args.evidence.resolve()
    out.mkdir(exist_ok=False)
    d = display.Display()
    try:
        with sp.Popen([EXE, '--profile-dir', home/'profile'], cwd=home, stdin=sp.DEVNULL) as child:
            try:
                report = check(d, child, home, out)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=8)
    finally:
        d.close()
    report['rpm'] = sp.check_output(['rpm', '-qf', EXE], text=True).strip()
    report['sha256'] = {}
    for name, path in [('installed_executable', EXE), ('home.png', out/'home.png'), ('terminal.png', out/'terminal.png')]:
        with path.open('rb') as f:
            report['sha256'][name] = hashlib.file_digest(f, 'sha256').hexdigest()
    (out/'report.json').write_text(json.dumps(report, indent=2)+'\n', encoding='utf-8')
    print(json.dumps(report), flush=True)


if __name__ == '__main__':
    main()
