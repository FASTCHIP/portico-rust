"""Owned Windows EXE, disposable SSH/SFTP peer and explicit single-entry delete.

Nothing leaves the client before the confirmation dialog is accepted, and the
peer records every REMOVE/RMDIR so the window run proves what reached it.
Run only with a static candidate EXE on a free desktop; two window runs must
not compete for focus.
"""
import argparse,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_delete_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

def same_row(row,other,tol=4):
    return abs((row['y']+row['h']/2)-(other['y']+other['h']/2))<max(tol,row['h']/2)

def cross_for(w,row_name):
    rows=w.command('list');row=next(r for r in rows if r['enabled'] and r['name']==row_name)
    hits=[r for r in rows if r['type']=='ControlType.Button' and r['enabled'] and r['name']=='×' and r['x']>=row['x'] and same_row(row,r)]
    assert len(hits)==1,('delete button',row_name,len(hits));return hits[0]

def listed(w,name):
    return any(r['enabled'] and r['name']==name for r in w.command('list'))

def run(a,r):
    ctypes.windll.user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4));checks=r['checks']
    with tempfile.TemporaryDirectory(dir=a.work,prefix='sftp-delete-') as name:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        with sm.Peer(a.node,env,h,'--delete-fixture') as peer:
            subprocess.run([a.seed,h,str(peer.port)],cwd=h,env=env,check=True,capture_output=True,timeout=10)
            with sm.Window(a.exe,h,env) as w:
                r['image']=ui.owned_image_path(w,a.exe);assert r['image']['sha256']==r['exe_sha256']
                w.click('Язык: Русский');w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:n==peer.fp);w.click('Trust');w.choose(lambda n:n=='▱ trash')
                row=w.choose(lambda n:n=='▱ trash')
                toggle=[c for c in w.command('list') if c['type']=='ControlType.Button' and c['enabled'] and c['name']=='+' and c['x']<row['x'] and same_row(row,c)]
                assert len(toggle)==1;w.command('click','+',toggle[0]);sm.until(lambda:listed(w,'file.txt  ·  9 B'))
                assert listed(w,'▱ empty') and listed(w,'▱ full');checks['fixture_rows_visible']=True
                # 1. The row button only asks; the peer must see nothing yet.
                w.command('click','×',cross_for(w,'file.txt  ·  9 B'));sm.until(lambda:any(x['name']=='Delete the file on the server?' for x in w.command('list')))
                s=peer.status();assert s['removeRequests']==0 and s['deletes']==0;checks['dialog_before_any_request']=True
                # 2. Cancel closes the dialog and still sends nothing.
                w.click('Cancel');sm.until(lambda:not any(x['name']=='Delete the file on the server?' for x in w.command('list')))
                s=peer.status();assert s['removeRequests']==0 and s['deletes']==0 and '/trash/file.txt' in s['files'] and listed(w,'file.txt  ·  9 B');checks['cancel_keeps_entry_and_sends_nothing']=True
                # 3. A non-empty folder is refused by the peer; its only child stays.
                w.command('click','×',cross_for(w,'▱ full'));sm.until(lambda:any(x['name']=='Delete the empty folder?' for x in w.command('list')));w.click('Delete')
                sm.until(lambda:peer.status()['removeRequests']==1);s=peer.status()
                assert s['deletes']==0 and '/trash/full/child.txt' in s['files'] and listed(w,'▱ full');checks['nonempty_folder_refused_child_kept']=True
                # 4. The confirmed file is removed and disappears from the listing.
                w.command('click','×',cross_for(w,'file.txt  ·  9 B'));sm.until(lambda:any(x['name']=='Delete the file on the server?' for x in w.command('list')));w.click('Delete')
                sm.until(lambda:'/trash/file.txt' not in peer.status()['files']);sm.until(lambda:not listed(w,'file.txt  ·  9 B'))
                assert listed(w,'▱ empty') and listed(w,'▱ full');checks['file_removed_and_list_refreshed']=True
                # 5. The empty folder is removed; one entry at a time.
                w.command('click','×',cross_for(w,'▱ empty'));sm.until(lambda:any(x['name']=='Delete the empty folder?' for x in w.command('list')));w.click('Delete')
                sm.until(lambda:'/trash/empty' not in peer.status()['directories']);sm.until(lambda:not listed(w,'▱ empty'))
                s=peer.status();assert s['removeRequests']==3 and s['deletes']==2 and '/trash/full' in s['directories'];checks['exact_request_and_delete_counts']=True
                w.capture(a.evidence/'after-delete.png')
                s=peer.status();auth=s['auth'];assert len(auth)==1 and [e['connection'] for e in s['events'] if e['kind']=='sftp']==[auth[0]['connection']];checks['one_login_and_one_sftp_channel']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')