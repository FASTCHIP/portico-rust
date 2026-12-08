"""Folder operations against one empty, disposable local profile; no network."""
import argparse,ctypes,importlib.util,json,tempfile
from ctypes import wintypes
from pathlib import Path
HERE=Path(__file__).resolve().parent
s=importlib.util.spec_from_file_location('folder_smoke',HERE/'windows-appearance.py');mod=importlib.util.module_from_spec(s);s.loader.exec_module(mod);sm=mod.sm

def filter_folders(w, text, expected):
    w.choose(lambda n: n=='Filter sessions')
    assert w.set_field('Filter sessions', text).get('edited')
    w.wait_field_value('Filter sessions',text)
    sm.until(lambda: {r['name'] for r in w.command('list') if r['enabled'] and r['name'].startswith('▱ ')} == expected)

def row_state(w, label):
    rows = w.command('list')
    matches = [r for r in rows if r['enabled'] and r['name']==label]
    if len(matches)!=1:return None
    row = matches[0]
    cy = row['y'] + row['h']/2
    toggles = [r for r in rows if r['enabled'] and r['type']=='ControlType.Button' and r['name'] in ('+', '−')
               and r['x']<row['x'] and abs(r['y'] + r['h']/2 - cy)<max(4, row['h']/2)]
    return (toggles[0]['name'], row['focused']) if len(toggles)==1 else None

def left_on_focused_folder(w, label):
    # Post to the test HWND only; never take focus from another application.
    user = ctypes.windll.user32
    user.GetForegroundWindow.restype = wintypes.HWND
    sm.until(lambda: (row_state(w, label) or (None, False))[1], 4)
    for msg, flags in ((0x100,0x014b0001),(0x101,0xc14b0001)):
        if not w.owned() or user.GetForegroundWindow()!=w.hw:
            raise RuntimeError('No arrow input: test window does not own the foreground')
        if any(user.GetAsyncKeyState(vk)&0x8000 for vk in (0x10,0x11,0x12,0x5b,0x5c)):
            raise RuntimeError('No arrow input: keyboard modifier held')
        assert user.PostMessageW(wintypes.HWND(w.hw),msg,0x25,wintypes.LPARAM(flags))

def run(a,r):
    with tempfile.TemporaryDirectory(dir=a.work,prefix='folders-') as name:
        h=Path(name);env=sm.child_env(h);db=h/'profile'/'profiles-v1.json'
        def stored():return set(json.loads(db.read_text(encoding='utf8'))['folders'])
        def mark(key):r['checks'][key]=True
        with sm.Window(a.exe,h,env) as w:
            r['image']=mod.owned_image_path(w,a.exe);assert r['image']['sha256']==r['exe_sha256'];w.click('Язык: Русский')
            for path in ('Ops','Ops/Child','Ops2'):
                w.click('+ Folder');w.choose(lambda n:n=='Folder path (separate with /)')
                w.set_field('Folder path (separate with /)',path);w.wait_field_value('Folder path (separate with /)',path);w.click('Create')
                sm.until(lambda:path in stored());w.choose(lambda n:n=='▱ '+path.split('/')[-1])
            if a.tree_input:
                filter_folders(w, 'cHiLd', {'▱ Ops','▱ Child'})
                filter_folders(w, '', {'▱ Ops','▱ Child','▱ Ops2'})
                mark('filter_shows_matching_empty_folder_and_ancestor_only')
                w.click('▱ Child');left_on_focused_folder(w,'▱ Child')
                sm.until(lambda: row_state(w,'▱ Child')==('+',True))
                left_on_focused_folder(w,'▱ Child')
                sm.until(lambda: row_state(w,'▱ Ops')==('−',True))
                mark('left_on_collapsed_child_focuses_parent')
            w.click('▱ Ops');w.click('Delete');w.choose(lambda n:n.startswith('Sessions: 0 · Folders: 2'));w.click('Cancel');assert {'Ops','Ops/Child','Ops2'}<=stored();mark('preview_and_cancel_without_deleting')
            w.click('Edit');w.set_field('New folder name','Ops2');w.choose(lambda n:n=='A folder with that name already exists.');assert not any(r['enabled'] for r in w.command('list') if r['type']=='ControlType.Button' and r['name']=='Rename');assert {'Ops','Ops/Child','Ops2'}<=stored();mark('name_collision_cannot_submit');w.set_field('New folder name','Prod');w.click('Rename');sm.until(lambda:{'Prod','Prod/Child','Ops2'}<=stored() and 'Ops' not in stored());mark('rename_subtree_not_similar_prefix')
        with sm.Window(a.exe,h,env) as w:
            mod.owned_image_path(w,a.exe);w.click('▱ Prod');w.choose(lambda n:n=='▱ Child');mark('tree_survives_restart');w.click('Delete');w.choose(lambda n:n.startswith('Sessions: 0 · Folders: 2'));w.click('Delete folder');sm.until(lambda:stored()=={'Ops2'});w.choose(lambda n:n=='▱ Ops2');mark('delete_only_selected_subtree');assert not (h/'profile'/'ssh-pins-v1.json').exists()
    r['status']='passed'
if __name__=='__main__':
    if not __debug__:raise SystemExit('assertions required')
    p=argparse.ArgumentParser();p.add_argument('--tree-input',action='store_true',help='check current UIA filter and arrow navigation on an owned foreground window');[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')
