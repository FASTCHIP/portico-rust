"""Owned Windows editor and synthetic SFTP peer. No access to real profiles or remote hosts."""
import argparse,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
from ctypes import wintypes
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_tree_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

def ctrl_s(w):
    # Only a synthetic, non-secret shortcut and only while our editor has keyboard focus.
    u=ctypes.windll.user32;w.command('focus_owned_window');sm.until(lambda:w.owned() and u.GetForegroundWindow()==w.hw)
    def field():return next((r for r in w.command('list') if r['type']=='ControlType.Edit' and r['name']=='File text' and r['enabled']),None)
    row=field();assert row;w.command('focus_file_editor','File text',row);sm.until(lambda:(field() or {}).get('focused'));assert not any(u.GetAsyncKeyState(v)&0x8000 for v in (0x10,0x11,0x12,0x53,0x5b,0x5c));assert w.owned() and u.GetForegroundWindow()==w.hw
    class K(ctypes.Structure):_fields_=[('vk',wintypes.WORD),('scan',wintypes.WORD),('flags',wintypes.DWORD),('time',wintypes.DWORD),('extra',ctypes.c_size_t)]
    class M(ctypes.Structure):_fields_=[('x',wintypes.LONG),('y',wintypes.LONG),('data',wintypes.DWORD),('flags',wintypes.DWORD),('time',wintypes.DWORD),('extra',ctypes.c_size_t)]
    class U(ctypes.Union):_fields_=[('k',K),('m',M)]
    class I(ctypes.Structure):_fields_=[('kind',wintypes.DWORD),('u',U)]
    keys=(I*4)(*(I(1,U(k=K(vk,0,flags,0,0))) for vk,flags in [(0x11,0),(0x53,0),(0x53,2),(0x11,2)]));assert w.owned() and u.GetForegroundWindow()==w.hw;assert u.SendInput(4,keys,ctypes.sizeof(I))==4;assert w.owned() and u.GetForegroundWindow()==w.hw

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
                def query(cmd):tell(cmd);return peer.line()
                def restored(draft,expected):
                    dest=h/('explicit-'+str(time.monotonic_ns())+'.txt');subprocess.run([a.exe,'--recover-draft',draft,dest],check=True,timeout=10);return dest.read_bytes()==expected and expected not in draft.read_bytes()
                def counts():return list(map(int,query('save-stats').split()))
                def on_server():return bytes.fromhex(query('edit-hex'))
                def encoded(s):return ('\ufeff'+s.replace('\n','\r\n')).encode()
                rec=h/'profile'/'editor-recovery';src='ключ=первый\n';second='x\n';third='несохранённая строка\n';open_doc('edit.conf');w.set_field('File text',src)
                # Refuse to send *any* remote save requests when local recovery is unavailable.
                rec.write_bytes(b'block-directory');before=counts();w.click('Write to server');w.choose(lambda n:n.startswith('Local recovery copy not created'));assert counts()==before and rec.read_bytes()==b'block-directory';rec.unlink();checks['local_failure_prevents_all_remote_save_io']=True
                tell('save-hold');w.click('Write to server');sm.until(lambda:peer.status()['writePending']);w.choose(lambda n:n.startswith('Recovery copy:'));w.choose(lambda n:n=='Writing to server…');draft,=rec.glob('draft-*.dpapi');assert restored(draft,encoded(src));rows=w.command('list');assert not any(x['enabled'] for x in rows if x['name'] in ('File text','Write to server','Close editor') and x['type'] in ('ControlType.Edit','ControlType.Button'));assert on_server()==encoded('имя=A\n');checks['exact_local_copy_before_remote_publication']=True
                tell('release');w.choose(lambda n:n==f'Written to server: {len(encoded(src))} bytes');assert on_server()==encoded(src) and not draft.exists() and query('stage-list')=='0';assert query('edit-info').split()[:3]==['640','1000','1000'];checks['successful_write_bytes_mode_owner_cleanup']=True
                w.set_field('File text',second);ctrl_s(w);w.choose(lambda n:n==f'Written to server: {len(encoded(second))} bytes');assert on_server()==encoded(second) and counts()[0]==2;checks['focused_ctrl_s_shorter_second_save_from_rebased_document']=True
                w.set_field('File text',third);tell('mutate-on-stage-write');w.click('Write to server');w.choose(lambda n:n.startswith('Conflict:'));assert on_server()==b'third-party\r\n' and counts()[0]==2 and query('stage-list')=='0';copies=list(rec.glob('draft-*.dpapi'));assert len(copies)==1 and restored(copies[0],encoded(third));w.choose(lambda n:n.startswith('Recovery copy:') and copies[0].name in n);checks['mid_save_conflict_preserves_both_versions']=True
                w.click('Close editor');w.choose(lambda n:n=='There are unsaved edits.');w.click('Keep editing');local=h/'manual-copy.txt';save(local);w.choose(lambda n:n=='Local copy saved: '+str(local));assert local.read_bytes()==encoded(third) and on_server()==b'third-party\r\n';w.click('Close editor');checks['draft_survives_conflict_and_local_export']=True
                status=peer.status();assert len(status['auth'])==1 and sum(e['kind']=='sftp' for e in status['events'])==1;assert query('edit-stats').split()[2]=='0';checks['single_login_single_channel_zero_direct_writes']=True
            assert restored(copies[0],encoded(third));checks['recovery_survives_application_exit']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')