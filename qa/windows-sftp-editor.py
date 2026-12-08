"""Owned editor window, local draft, disposable SSH/SFTP peer; no remote writes."""
import argparse,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
from ctypes import wintypes
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_tree_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

def run(a,r):
    ctypes.windll.user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4));checks=r['checks']
    with tempfile.TemporaryDirectory(dir=a.work,prefix='sftp-editor-') as name:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        with sm.Peer(a.node,env,h,'--text-editor') as peer:
            subprocess.run([a.seed,h,str(peer.port)],cwd=h,env=env,check=True,capture_output=True,timeout=10)
            with sm.Window(a.exe,h,env) as w:
                r['image']=ui.owned_image_path(w,a.exe);assert r['image']['sha256']==r['exe_sha256'];w.click('Язык: Русский');w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:n==peer.fp);w.click('Trust');w.choose(lambda n:n.startswith('edit.conf'))
                def tell(s):peer.proc.stdin.write(s.encode()+b'\n');peer.proc.stdin.flush()
                def open_doc(filename):w.click(w.choose(lambda n:n.startswith(filename+'  ·'))['name']);w.click('Edit text');w.choose(lambda n:n=='SFTP: /'+filename)
                def save(path):w.set_field('Absolute local path',str(path));w.click('Save local copy')
                def double_open(name):
                    u=ctypes.windll.user32;w.command('focus_owned_window');sm.until(lambda:u.GetForegroundWindow()==w.hw);time.sleep(.4);row=w.choose(lambda n:n.startswith(name+'  ·'));pt=wintypes.POINT(int(row['x']+row['w']/2),int(row['y']+row['h']/2));assert w.owned() and u.ScreenToClient(w.hw,ctypes.byref(pt));coord=pt.x | (pt.y<<16)
                    screen=wintypes.POINT(pt.x,pt.y);assert u.ClientToScreen(w.hw,ctypes.byref(screen));old=wintypes.POINT();assert u.GetCursorPos(ctypes.byref(old));u.WindowFromPoint.argtypes=[wintypes.POINT];assert u.WindowFromPoint(screen)==w.hw and u.GetForegroundWindow()==w.hw and u.SetCursorPos(screen.x,screen.y);time.sleep(.12)
                    try:
                        for msg,mask in [(0x201,1),(0x202,0),(0x201,1),(0x202,0)]:
                            cur=wintypes.POINT();assert u.GetCursorPos(ctypes.byref(cur)) and (cur.x,cur.y)==(screen.x,screen.y) and w.owned() and u.GetForegroundWindow()==w.hw
                            assert u.PostMessageW(w.hw,msg,mask,coord);time.sleep(.045)
                    finally:
                        cur=wintypes.POINT();u.GetCursorPos(ctypes.byref(cur));
                        if w.owned() and u.GetForegroundWindow()==w.hw and (cur.x,cur.y)==(screen.x,screen.y):u.SetCursorPos(old.x,old.y)
                    w.choose(lambda n:n=='SFTP: /'+name)
                double_open('edit.conf');checks['open_by_double_click']=True;w.choose(lambda n:n=='Check source');orig=h/'untouched.txt';save(orig);w.choose(lambda n:n=='Local copy saved: '+str(orig));assert orig.read_bytes()=='\ufeffимя=A\r\n'.encode();checks['open_and_copy_original_bom_crlf']=True
                w.click('Check source');w.choose(lambda n:n=='Source unchanged at time of check.');w.set_field('File text','правка=1\nновая строка\n');time.sleep(.12);w.click('Close editor');w.choose(lambda n:n=='There are unsaved edits.');w.click('Keep editing');checks['dirty_close_requires_confirmation']=True
                peer.mutate('edit-content');w.click('Check source');w.choose(lambda n:n.startswith('Conflict:'));w.capture(a.evidence/'conflict.png');checks['conflict_after_external_same_length_edit']=True
                save(orig);w.choose(lambda n:n=='File already exists. Choose a new name.');assert orig.read_bytes()=='\ufeffимя=A\r\n'.encode();checks['existing_local_not_overwritten']=True
                dest=h/'draft.txt';save(dest);w.choose(lambda n:n=='Local copy saved: '+str(dest));assert dest.read_bytes()=='\ufeffправка=1\r\nновая строка\r\n'.encode();checks['edited_copy_retains_bom_crlf_and_bytes']=True;w.click('Close editor')
                open_doc('bad.txt');w.choose(lambda n:n=='File is not UTF-8 text.');w.click('Close editor');checks['binary_not_edited']=True
                open_doc('edit.conf');w.choose(lambda n:n=='Check source');w.set_field('File text','offline edit\n');time.sleep(.15);status=peer.status();tell('edit-stats');opens,closes,writes=map(int,peer.line().split());r['peer']={'opened_files':opens,'closed_files':closes,'writes':writes,'logins':len(status['auth'])};assert opens==closes and opens>=4 and writes==0 and len(status['auth'])==1 and sum(e['kind']=='sftp' for e in status['events'])==1;checks['single_login_channel_zero_remote_writes']=True
                tell('quit');peer.proc.wait(timeout=4);w.choose(lambda n:n=='Disconnected.');off=h/'offline.txt';save(off);w.choose(lambda n:n=='Local copy saved: '+str(off));assert off.read_bytes()=='\ufeffoffline edit\r\n'.encode();w.click('Close editor');checks['save_after_disconnect']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')