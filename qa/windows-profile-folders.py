"""Folder operations against one empty, disposable local profile; no network."""
import argparse,ctypes,importlib.util,json,tempfile
from pathlib import Path
HERE=Path(__file__).resolve().parent
s=importlib.util.spec_from_file_location('folder_smoke',HERE/'windows-appearance.py');mod=importlib.util.module_from_spec(s);s.loader.exec_module(mod);sm=mod.sm

def run(a,r):
    with tempfile.TemporaryDirectory(dir=a.work,prefix='folders-') as name:
        h=Path(name);env=sm.child_env(h);db=h/'profile'/'profiles-v1.json'
        def stored():return set(json.loads(db.read_text(encoding='utf8'))['folders'])
        def mark(key):r['checks'][key]=True
        with sm.Window(a.exe,h,env) as w:
            r['image']=mod.owned_image_path(w,a.exe);assert r['image']['sha256']==r['exe_sha256'];w.click('Язык: Русский')
            for path in ('Ops','Ops/Child','Ops2'):
                w.click('+ Folder');w.set_field('Folder path (separate with /)',path);w.click('Create');sm.until(lambda:path in stored())
            w.click('▱ Ops');w.click('Delete');w.choose(lambda n:n.startswith('Sessions: 0 · Folders: 2'));w.click('Cancel');assert {'Ops','Ops/Child','Ops2'}<=stored();mark('preview_and_cancel_without_deleting')
            w.click('Edit');w.set_field('New folder name','Ops2');w.choose(lambda n:n=='A folder with that name already exists.');assert not any(r['enabled'] for r in w.command('list') if r['type']=='ControlType.Button' and r['name']=='Rename');assert {'Ops','Ops/Child','Ops2'}<=stored();mark('name_collision_cannot_submit');w.set_field('New folder name','Prod');w.click('Rename');sm.until(lambda:{'Prod','Prod/Child','Ops2'}<=stored() and 'Ops' not in stored());mark('rename_subtree_not_similar_prefix')
        with sm.Window(a.exe,h,env) as w:
            mod.owned_image_path(w,a.exe);w.click('▱ Prod');w.choose(lambda n:n=='▱ Child');mark('tree_survives_restart');w.click('Delete');w.choose(lambda n:n.startswith('Sessions: 0 · Folders: 2'));w.click('Delete folder');sm.until(lambda:stored()=={'Ops2'});w.choose(lambda n:n=='▱ Ops2');mark('delete_only_selected_subtree');assert not (h/'profile'/'ssh-pins-v1.json').exists()
    r['status']='passed'
if __name__=='__main__':
    if not __debug__:raise SystemExit('assertions required')
    p=argparse.ArgumentParser();[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')
