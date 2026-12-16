"""Owned editor window, local draft, disposable SSH/SFTP peer; no remote writes."""
import argparse,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
from ctypes import wintypes
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_tree_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

class EditorWindow(sm.Window):
    def __init__(self,root):self.p=root.p;self.env=root.env;self.hw=0
    def discover(self):
        u=ctypes.windll.user32; cbtype=ctypes.WINFUNCTYPE(wintypes.BOOL,wintypes.HWND,wintypes.LPARAM)
        def locate():
            assert self.p.poll() is None,'process exited';hits=[]
            @cbtype
            def cb(hwnd,_):
                pid=wintypes.DWORD();u.GetWindowThreadProcessId(hwnd,ctypes.byref(pid));
                if pid.value==self.p.pid and u.IsWindowVisible(hwnd):
                    buf=ctypes.create_unicode_buffer(256);u.GetWindowTextW(hwnd,buf,256)
                    if buf.value=='PTSR Editor · SFTP editor — /edit.conf':hits.append(hwnd)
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
        with sm.Peer(a.node,env,h,'--text-editor','--native-editor') as peer:
            subprocess.run([a.seed,h,str(peer.port)],cwd=h,env=env,check=True,capture_output=True,timeout=10)
            with sm.Window(a.exe,h,env) as w:
                ui.owned_image_path(w,a.exe);w.click('Язык: Русский');w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:n==peer.fp);w.click('Trust');w.click(w.choose(lambda n:n.startswith('edit.conf  ·'))['name']);w.click('Edit text')
                with EditorWindow(w) as ed:
                    r['image']=ui.owned_image_path(ed,a.exe);r['hwnds']=[w.hw,ed.hw];assert w.hw!=ed.hw and u.GetAncestor(ed.hw,2)==ed.hw;checks['separate_native_top_level_same_pid']=True
                    ed.choose(lambda n:n=='SFTP: /edit.conf');w.choose(lambda n:n=='Send line…');assert not any(c['name']=='File text' for c in w.command('list'));checks['terminal_controls_stay_available']=True
                    def fieldwidth():return next(c['w'] for c in ed.command('list') if c['name']=='File text' and c['type']=='ControlType.Edit')
                    from PIL import ImageGrab
                    def crop_field():
                        field=next(c for c in ed.command('list') if c['name']=='File text' and c['type']=='ControlType.Edit');assert ed.owned();im=ImageGrab.grab(window=ed.hw).convert('RGB');pt=wintypes.POINT();assert u.ClientToScreen(ed.hw,ctypes.byref(pt));x=int(field['x']-pt.x);y=int(field['y']-pt.y);return im.crop((x,y,x+int(field['w']),y+int(field['h'])))
                    def token_colors():
                        counts=crop_field().getcolors(2000000);return {rgb for n,rgb in counts if n>=2 and max(rgb)-min(rgb)>45 and (rgb[1]>rgb[0]*1.3 or rgb[2]>rgb[0]*1.4 or rgb[0]>rgb[1]*1.4)}
                    colors=sm.until(lambda:token_colors() or None);r['colored_glyph_rgb_samples']=len(colors);ed.capture(a.evidence/'editor.png');checks['visible_colored_script_glyphs']=True
                    initial=fieldwidth();ed.click('Maximize editor');sm.until(lambda:bool(u.IsZoomed(ed.hw)));sm.until(lambda:fieldwidth()>initial);ed.click('Restore size');sm.until(lambda:not u.IsZoomed(ed.hw));checks['os_maximize_restore']=True
                    ed.set_field('File text','ключ: 42 # test\n');ed.click('Minimize to terminal');sm.until(lambda:bool(u.IsIconic(ed.hw)));w.click('Resume SFTP editor');sm.until(lambda:not u.IsIconic(ed.hw));checks['os_minimize_restore_same_hwnd']=True
                    ui.pick(ed,'Syntax:','JSON');ed.choose(lambda n:n=='Write to server');checks['manual_syntax_switch']=True
                    assert w.owned() and u.PostMessageW(w.hw,0x10,0,0);ed.choose(lambda n:n=='There are unsaved edits.');assert w.owned();ed.click('Keep editing');checks['closing_main_window_also_protects_draft']=True
                    assert ed.owned() and u.PostMessageW(ed.hw,0x10,0,0);ed.choose(lambda n:n=='There are unsaved edits.');ed.click('Keep editing');checks['native_close_protects_unsaved_edits']=True
                    s=importlib.util.spec_from_file_location('remote_save',HERE/'windows-sftp-remote-save.py');keys=importlib.util.module_from_spec(s);s.loader.exec_module(keys);keys.ctrl_s(ed);wanted='\ufeffключ: 42 # test\r\n'.encode();ed.choose(lambda n:n==f'Written to server: {len(wanted)} bytes');peer.proc.stdin.write(b'edit-hex\n');peer.proc.stdin.flush();assert bytes.fromhex(peer.line())==wanted;checks['focused_native_ctrl_s_exact_bom_unicode_crlf']=True
                    assert ed.owned() and u.PostMessageW(ed.hw,0x10,0,0);sm.until(lambda:not u.IsWindow(ed.hw));assert w.owned() and len(peer.status()['auth'])==1;checks['close_only_editor_single_login']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')