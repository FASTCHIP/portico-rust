"""Owned editor window, local draft, disposable SSH/SFTP peer; no remote writes."""
import argparse,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
from ctypes import wintypes
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_tree_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

class EditorWindow(sm.Window):
    def __init__(self,root,path):self.path=path;self.p=root.p;self.env=root.env;self.hw=0
    def discover(self):
        u=ctypes.windll.user32; cbtype=ctypes.WINFUNCTYPE(wintypes.BOOL,wintypes.HWND,wintypes.LPARAM)
        def locate():
            assert self.p.poll() is None,'process exited';hits=[]
            @cbtype
            def cb(hwnd,_):
                pid=wintypes.DWORD();u.GetWindowThreadProcessId(hwnd,ctypes.byref(pid));
                if pid.value==self.p.pid and u.IsWindowVisible(hwnd):
                    buf=ctypes.create_unicode_buffer(256);u.GetWindowTextW(hwnd,buf,256)
                    if buf.value=='PTSR Editor · SFTP editor — '+self.path:hits.append(hwnd)
                return True
            u.EnumWindows(cb,0);assert len(hits)<=1;return hits[0] if hits else None
        self.hw=sm.until(locate);return self
    def close(self):
        self._stop_uia()
        if self.p.poll() is not None:print('owned exit',self.p.returncode,self.p.stderr.read().decode(errors='replace')[-2500:])

def run(a,r):
    u=ctypes.windll.user32;u.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4));checks=r['checks']
    with tempfile.TemporaryDirectory(dir=a.work,prefix='native-editor-') as name:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        with sm.Peer(a.node,env,h,'--text-editor','--native-editor','--multi-editor') as peer:
            subprocess.run([a.seed,h,str(peer.port)],cwd=h,env=env,check=True,capture_output=True,timeout=10)
            with sm.Window(a.exe,h,env) as w:
                ui.owned_image_path(w,a.exe);w.click('Язык: Русский');w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:n==peer.fp);w.click('Trust')
                from contextlib import ExitStack
                with ExitStack() as stack:
                    docs={}
                    def open_file(path):
                        w.click(w.choose(lambda n:n.startswith(path[1:]+'  ·'))['name']);w.click('Edit text');e=stack.enter_context(EditorWindow(w,path));e.choose(lambda n:n=='SFTP: '+path);return e
                    for p in ('/edit.conf','/empty.txt','/other.yaml'):docs[p]=open_file(p)
                    assert open_file('/edit.conf').hw==docs['/edit.conf'].hw;checks['reopen_focuses_existing_file']=True
                    a1,a2,a3=docs.values();assert len({a1.hw,a2.hw,a3.hw,w.hw})==4 and all(e.owned() and u.GetAncestor(e.hw,2)==e.hw for e in docs.values());checks['three_editors_one_process']=True
                    r['image']=ui.owned_image_path(a1,a.exe);r['hwnds']={p:e.hw for p,e in docs.items()}
                    def rect(hw):
                        z=wintypes.RECT();assert u.GetWindowRect(hw,ctypes.byref(z));return [z.left,z.top,z.right,z.bottom]
                    def bytes_at(path):
                        peer.proc.stdin.write(('multi-hex '+path+'\n').encode());peer.proc.stdin.flush();return bytes.fromhex(peer.line())
                    before=[bytes_at(p) for p in docs];a1.set_field('File text','draft-A');a2.set_field('File text','changed-B');a2.click('Write to server');a2.choose(lambda n:n=='Written to server: 9 bytes');assert [bytes_at(p) for p in docs]==[before[0],b'changed-B',before[2]];checks['save_second_preserves_first_and_third']=True
                    assert a2.owned() and u.PostMessageW(a2.hw,0x10,0,0);sm.until(lambda:not u.IsWindow(a2.hw));assert a1.owned() and a3.owned();a1.click('Write to server');wanted='\ufeffdraft-A'.encode();a1.choose(lambda n:n==f'Written to server: {len(wanted)} bytes');assert [bytes_at(p) for p in docs]==[wanted,b'changed-B',before[2]];checks['close_second_then_save_first_keeps_draft']=True
                    other=rect(a3.hw);initial=rect(a1.hw)
                    # Equivalent to dragging the native frame, not to setting window position with an API.
                    a1.command('focus_owned_window');sm.until(lambda:u.GetForegroundWindow()==a1.hw);time.sleep(.12)
                    point=wintypes.POINT(initial[0]+90,initial[1]+16);u.WindowFromPoint.argtypes=[wintypes.POINT];assert a1.owned() and u.WindowFromPoint(point)==a1.hw and u.SendMessageW(a1.hw,0x84,0,(point.x&65535)|((point.y&65535)<<16))==2,'caption not hit-testable'
                    end=(point.x+70,point.y+45);old=wintypes.POINT();assert u.GetCursorPos(ctypes.byref(old));assert not (u.GetAsyncKeyState(1)&32768);assert u.SetCursorPos(point.x,point.y)
                    def at(x,y):
                        p=wintypes.POINT();return u.GetCursorPos(ctypes.byref(p)) and (p.x,p.y)==(x,y)
                    assert a1.owned() and u.GetForegroundWindow()==a1.hw and at(point.x,point.y);u.mouse_event(2,0,0,0,0)
                    try:
                        time.sleep(.10);assert a1.owned() and u.GetForegroundWindow()==a1.hw and at(point.x,point.y);assert u.SetCursorPos(*end);time.sleep(.16);assert at(*end) and u.GetForegroundWindow()==a1.hw
                    finally:
                        u.mouse_event(4,0,0,0,0)
                    if at(*end) and u.GetForegroundWindow()==a1.hw:u.SetCursorPos(old.x,old.y)
                    moved=sm.until(lambda:(v if abs(v[0]-initial[0])>=35 and abs(v[1]-initial[1])>=20 else None) if (v:=rect(a1.hw)) else None);assert rect(a3.hw)==other;r['move']=[initial,moved];checks['native_title_mouse_drag_moves_only_this_window']=True
                    a1.click('Maximize editor');sm.until(lambda:bool(u.IsZoomed(a1.hw)));assert rect(a3.hw)==other;a1.click('Restore size');sm.until(lambda:not u.IsZoomed(a1.hw));checks['independent_os_maximize_restore']=True
                    class MI(ctypes.Structure):_fields_=[('size',wintypes.DWORD),('monitor',wintypes.RECT),('work',wintypes.RECT),('flags',wintypes.DWORD)]
                    monitor=MI();monitor.size=ctypes.sizeof(MI);u.MonitorFromWindow.restype=wintypes.HANDLE;assert u.GetMonitorInfoW(wintypes.HANDLE(u.MonitorFromWindow(a1.hw,2)),ctypes.byref(monitor));m=monitor.monitor;bounds=[m.left,m.top,m.right,m.bottom];a1.click('Full screen (F11)');sm.until(lambda:rect(a1.hw)==bounds);assert rect(a3.hw)==other;r['fullscreen']=bounds
                    a1.command('focus_owned_window');sm.until(lambda:u.GetForegroundWindow()==a1.hw);assert a1.owned() and u.GetForegroundWindow()==a1.hw;assert u.PostMessageW(a1.hw,0x100,0x7a,0x00570001) and u.PostMessageW(a1.hw,0x101,0x7a,0xc0570001);sm.until(lambda:rect(a1.hw)!=bounds);assert rect(a3.hw)==other;checks['fullscreen_monitor_and_F11_restore']=True
                    assert len(peer.status()['auth'])==1;checks['one_ssh_login']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')