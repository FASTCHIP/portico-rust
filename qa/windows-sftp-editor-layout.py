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
                open_doc('edit.conf');w.choose(lambda n:n=='Check source');w.set_field('File text','retained edit\n');time.sleep(.12)
                def width():return sm.until(lambda:next((r['w'] for r in w.command('list') if r['type']=='ControlType.Edit' and r['name']=='File text'),0))
                normal=width();w.click('Maximize editor');w.choose(lambda n:n=='Restore size');sm.until(lambda:width()>normal+60);wide=width();w.click('Restore size');sm.until(lambda:abs(width()-normal)<8);r['widths']=[normal,wide,width()];checks['maximize_restore_geometry']=True
                w.click('Minimize to terminal');w.choose(lambda n:n=='Resume SFTP editor');assert not any(x['name']=='Close editor' for x in w.command('list'));w.click('Resume SFTP editor');w.choose(lambda n:n=='SFTP: /edit.conf');dest=h/'kept.txt';save(dest);w.choose(lambda n:n=='Local copy saved: '+str(dest));assert dest.read_bytes()=='\ufeffretained edit\r\n'.encode();checks['draft_survives_minimize_and_resume']=True
                status=peer.status();assert len(status['auth'])==1 and sum(e['kind']=='sftp' for e in status['events'])==1;checks['single_ssh_sftp_session']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')