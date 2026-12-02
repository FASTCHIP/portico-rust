"""Owned Windows EXE, disposable SSH/SFTP peer and nested files; no global input."""
import argparse,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_tree_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

def toggle(w,folder,mark):
    row=w.choose(lambda n:n==f'▱ {folder}');y=row['y']+row['h']/2
    hits=[r for r in w.command('list') if r['type']=='ControlType.Button' and r['enabled'] and r['name']==mark and r['x']<row['x'] and abs(r['y']+r['h']/2-y)<max(4,row['h']/2)]
    assert len(hits)==1,(folder,mark,len(hits));w.command('click',mark,hits[0]);time.sleep(.12)

def run(a,r):
    ctypes.windll.user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4));checks=r['checks']
    with tempfile.TemporaryDirectory(dir=a.work,prefix='sftp-tree-') as name:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        with sm.Peer(a.node,env,h,'--inline-tree') as peer:
            subprocess.run([a.seed,h,str(peer.port)],cwd=h,env=env,check=True,capture_output=True,timeout=10)
            with sm.Window(a.exe,h,env) as w:
                r['image']=ui.owned_image_path(w,a.exe);assert r['image']['sha256']==r['exe_sha256'];w.click('Язык: Русский');w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:n==peer.fp);w.click('Trust');w.choose(lambda n:n=='▱ nested')
                def seen(fragment):return any(fragment in x['name'] for x in w.command('list'))
                def lists():return len([e for e in peer.status()['events'] if e['kind']=='list'])
                def file_action(action,remote,local):
                    w.click(action);w.choose(lambda n:n=='SFTP: '+remote);w.set_field('Absolute local path',str(local));w.click('Transfer')
                toggle(w,'nested','+');w.choose(lambda n:n=='▱ deeper');toggle(w,'deeper','+');deep=w.choose(lambda n:n.startswith('seed.bin') and n.endswith('12 B'));assert seen('▱ faults') and seen('3 B') and lists()==3;checks['two_levels_and_root_siblings_visible']=True
                w.click(deep['name']);out=h/'chosen.bin';file_action('↓ Download','/nested/deeper/seed.bin',out);sm.until(lambda:out.is_file());assert out.read_bytes()==b'deep fixture';checks['download_same_basename_correct_branch']=True
                w.click('▱ deeper');source=h/'tree-upload.bin';source.write_bytes(bytes(range(251))*13);file_action('↑ Upload','/nested/deeper',source);sm.until(lambda:'/nested/deeper/tree-upload.bin' in peer.status()['files']);assert '/tree-upload.bin' not in peer.status()['files'] and '/nested/tree-upload.bin' not in peer.status()['files'];toggle(w,'deeper','−');toggle(w,'deeper','+');w.click(w.choose(lambda n:n.startswith('tree-upload.bin'))['name']);roundtrip=h/'roundtrip.bin';file_action('↓ Download','/nested/deeper/tree-upload.bin',roundtrip);sm.until(lambda:roundtrip.is_file());assert roundtrip.read_bytes()==source.read_bytes();checks['upload_selected_folder_roundtrip']=True
                w.capture(a.evidence/'expanded.png');before=lists();toggle(w,'nested','−');assert not seen('tree-upload.bin') and not seen('▱ deeper') and lists()==before;assert not any(x['enabled'] and x['name']=='↓ Download' for x in w.command('list'));checks['collapse_removes_descendants_and_selection']=True
                toggle(w,'waiting','+');sm.until(lambda:lists()==before+1);toggle(w,'waiting','…');peer.proc.stdin.write(b'release-tree\n');peer.proc.stdin.flush();toggle(w,'nested','+');w.choose(lambda n:n=='▱ deeper');assert not seen('late-only.txt');checks['cancel_pending_then_ignore_late_result']=True
                w.click('↻');w.choose(lambda n:n=='▱ nested');assert not seen('▱ deeper') and not seen('late-only.txt');checks['refresh_invalidates_tree']=True
                s=peer.status();auth=s['auth'];assert len(auth)==1 and [e['connection'] for e in s['events'] if e['kind']=='sftp']==[auth[0]['connection']] and all(e['connection']==auth[0]['connection'] for e in s['events'] if e['kind']=='list');checks['one_login_and_one_sftp_channel']=True
                toggle(w,'nested','+');w.choose(lambda n:n=='▱ deeper');first=auth[0]['connection'];w.click('Two columns');w.click('Apply layout');sm.until(lambda:len(peer.status()['auth'])==2);w.click('Pane 2');w.choose(lambda n:n=='▱ nested');assert not seen('▱ deeper');toggle(w,'faults','+');w.choose(lambda n:n.startswith('read.bin'));s=peer.status();second=s['auth'][1]['connection'];assert first!=second and [e['connection'] for e in s['events'] if e['kind']=='list'][-2:]==[second,second];total=lists();w.click('Pane 1');w.choose(lambda n:n=='▱ deeper');assert not seen('read.bin') and lists()==total;checks['independent_tree_per_pane_no_relist_on_return']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')
