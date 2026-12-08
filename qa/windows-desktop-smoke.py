"""Exercise the RELEASE window via targeted Win32/UIA on a dedicated profile and 127.0.0.1.
No global mouse/keyboard input, OS accounts, shell driving, real profiles or system trust changes.
Usage: python qa/windows-desktop-smoke.py --exe .../portico.exe --seed .../seed_workspace.exe --work DIR --evidence NEW_DIR
"""
import argparse,base64,contextlib,ctypes,hashlib,json,os,queue,subprocess,sys,tempfile,threading,time
from datetime import datetime,timezone
from pathlib import Path
from ctypes import wintypes

HERE=Path(__file__).resolve().parent

def until(fn,seconds=15):
    start=time.monotonic()
    while True:
        v=fn()
        if v:return v
        if time.monotonic()-start>=seconds:raise TimeoutError('condition not observed: '+getattr(fn,'__name__','check'))
        time.sleep(0.09)

def sha(path):
    with path.open('rb') as f:return hashlib.file_digest(f,'sha256').hexdigest()

def child_env(home):
    system=Path(os.environ['SystemRoot']);sys32=system/'System32';dirs=[home/'AppData/Roaming',home/'AppData/Local',home/'temp']
    for d in dirs:d.mkdir(parents=True,exist_ok=True)
    env={k.upper():v for k,v in os.environ.items() if k.upper() in {'SYSTEMROOT','WINDIR','SYSTEMDRIVE','COMSPEC','OS','PATHEXT','PROGRAMFILES','PROGRAMFILES(X86)','PROGRAMW6432','PROGRAMDATA','PROCESSOR_ARCHITECTURE','NUMBER_OF_PROCESSORS'}}
    env.update(HOME=str(home),USERPROFILE=str(home),APPDATA=str(dirs[0]),LOCALAPPDATA=str(dirs[1]),TEMP=str(dirs[2]),TMP=str(dirs[2]),TMPDIR=str(dirs[2]),PATH=str(sys32));return env

class Window:
    def __init__(self,exe,home,env):
        self.env=env;self.p=subprocess.Popen([str(exe),'--profile-dir',str(home/'profile')],env=env,cwd=home,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE,creationflags=subprocess.CREATE_NO_WINDOW);self.hw=0
    def discover(self):
        user=ctypes.windll.user32; cbtype=ctypes.WINFUNCTYPE(wintypes.BOOL,wintypes.HWND,wintypes.LPARAM)
        def locate():
            if self.p.poll() is not None:raise RuntimeError('app exited before creating window: '+str(self.p.returncode))
            found=[]
            @cbtype
            def cb(hwnd,_):
                pid=wintypes.DWORD();user.GetWindowThreadProcessId(hwnd,ctypes.byref(pid));
                if pid.value!=self.p.pid or not user.IsWindowVisible(hwnd):return True
                buf=ctypes.create_unicode_buffer(200);user.GetWindowTextW(hwnd,buf,200)
                if buf.value=='Portico':found.append(hwnd)
                return True
            user.EnumWindows(cb,0);return found[0] if found else 0
        self.hw=until(locate);return self
    def owned(self):
        pid=wintypes.DWORD();ctypes.windll.user32.GetWindowThreadProcessId(wintypes.HWND(self.hw),ctypes.byref(pid));return pid.value==self.p.pid and self.p.poll() is None
    def command(self,action,name=None,target=None):
        if not self.owned():raise RuntimeError('refusing stale window handle')
        if getattr(self,'_uia',None) is None:
            ps=Path(self.env['SYSTEMROOT'])/'System32/WindowsPowerShell/v1.0/powershell.exe'
            args=[str(ps),'-NoLogo','-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',str(HERE/'desktop-uia.ps1'),'-TargetPid',str(self.p.pid),'-HwndValue',str(self.hw),'-Request','PORTICO_QA_STREAM']
            self._uia=subprocess.Popen(args,env=self.env,cwd=self.env['HOME'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,creationflags=subprocess.CREATE_NO_WINDOW)
            self._replies=queue.Queue()
            def read_answers(proc,replies):
                for line in proc.stdout: replies.put(line)
                replies.put(None)
            self._reader=threading.Thread(target=read_answers,args=(self._uia,self._replies),daemon=True); self._reader.start()
        req={'action':action,'name':name,'target':target};wire=base64.b64encode(json.dumps(req,ensure_ascii=False).encode())
        if self._uia.poll() is not None or not self.owned():raise RuntimeError('owned UI helper or target exited')
        try:
            self._uia.stdin.write(wire+b'\n');self._uia.stdin.flush();answer=self._replies.get(timeout=12)
        except (queue.Empty,OSError) as exc:
            self._stop_uia();raise RuntimeError('no bounded reply from owned UI helper; operation not retried') from exc
        if answer is None or not self.owned():raise RuntimeError('lost owned UI target during operation')
        result=json.loads(answer.decode('utf-8-sig'))
        if isinstance(result,dict) and 'qa_error' in result:raise RuntimeError('owned UIA: '+str(result['qa_error'])[:350])
        return result
    def _stop_uia(self):
        proc=getattr(self,'_uia',None)
        if proc is None:return
        self._uia=None
        with contextlib.suppress(OSError):proc.stdin.close()
        try:proc.wait(2)
        except subprocess.TimeoutExpired:proc.kill();proc.wait(3)
        self._reader.join(1);proc.stdout.close()
    def choose(self,test,seconds=10):
        latest=[]
        def search():
            nonlocal latest;latest=self.command('list');return next((r for r in latest if r['enabled'] and test(r['name'])),None)
        try:return until(search,seconds)
        except TimeoutError as e:raise RuntimeError('Expected control not found; test-window names: '+repr([r['name'] for r in latest if r['name']][:70])) from e
    def find_profile_row(self, title):
        # The current tree draws its icon separately. The older preview used a
        # text glyph. Neither label includes the address shown on Home shortcuts.
        labels = (title, '▣ ' + title)
        roles = ('ControlType.Button', 'ControlType.ListItem', 'ControlType.CheckBox')
        hits = [row for row in self.command('list') if row['enabled'] and
                row['type'] in roles and row['name'] in labels]
        if len(hits) > 1:
            raise RuntimeError('ambiguous saved session row: ' + title)
        return hits[0] if hits else None
    def select_profile(self, title):
        try: target = until(lambda: self.find_profile_row(title), 10)
        except TimeoutError as e: raise RuntimeError('Missing saved session row: ' + title) from e
        return target, self._click_row(target)
    def click(self,name):
        def candidates():
            return [r for r in self.command('list') if r['enabled'] and r['name']==name and r['type'] in ('ControlType.Button','ControlType.ListItem','ControlType.CheckBox','ControlType.MenuItem')]
        try:rows=until(candidates,6)
        except TimeoutError as e:raise RuntimeError('No matching interactive control: '+name) from e
        # Exact PID, name, role and captured bounds are verified again in the helper. Give
        # this delivered UIA action one render before a caller selects the next field.
        return self._click_row(min(rows,key=lambda r:(r['y'],r['x'])))
    def _click_row(self,target):
        result=self.command('click',target['name'],target);time.sleep(.065);return result
    def set_field(self,label,value):
        # Only nonsecret temporary paths / a synthetic account display name. No password input or focus stealing.
        rows=self.command('list');anchor=next(r for r in rows if r['enabled'] and r['name']==label)
        hits=[r for r in rows if r['enabled'] and r['type']=='ControlType.Edit' and (r['name']==label or (abs((r['y']+r['h']/2)-(anchor['y']+anchor['h']/2))<max(r['h'],anchor['h'])/2 and r['x']>=anchor['x']))]
        if len(hits)!=1:raise RuntimeError('No unambiguous enabled field labelled '+label+': '+str(len(hits)))
        target=dict(hits[0],qa_value=value);return self.command('set_text',target['name'],target)
    def wait_field_value(self, label, expected):
        # SetValue may queue an accessibility event. Wait for the next rendered
        # value, not just the provider acknowledging the call. Ordinary edits only.
        def matches():
            hits = [r for r in self.command('list') if r['enabled'] and r['type']=='ControlType.Edit' and r['name']==label]
            if len(hits)>1:raise RuntimeError('ambiguous text field: '+label)
            return bool(hits) and self.command('text_equals', label, dict(hits[0], qa_value=expected)).get('matches') is True
        return until(matches, 6)
    def capture(self,dest):
        from PIL import ImageGrab
        if not self.owned():raise RuntimeError('stale capture')
        im=ImageGrab.grab(window=self.hw).convert('RGB');colors=im.resize((240,160)).getcolors(38400) or [];assert max(im.size)>=650 and len(colors)>8,'no rendered content';im.save(dest);return {'size_px':im.size,'palette_samples':len(colors),'file':dest.name,'sha256':sha(dest)}
    def close(self):
        self._stop_uia()
        if self.p.poll() is None and self.hw and self.owned():ctypes.windll.user32.PostMessageW(wintypes.HWND(self.hw),0x0010,0,0)
        try:self.p.wait(6)
        except subprocess.TimeoutExpired:self.p.kill();self.p.wait(4);raise RuntimeError('Owned application failed graceful shutdown')
        finally:
            if self.p.stdout:self.p.stdout.close()
            if self.p.stderr:self.p.stderr.close()
    def __enter__(self):
        try:return self.discover()
        except BaseException:self.close();raise
    def __exit__(self,*_):self.close()

class Peer:
    def __init__(self,node,env,home,*fixture_args):
        # Only the test peer gets the locked Node modules, not Portico or its shell.
        peer_env=dict(env)
        for key, module in [('PORTICO_QA_SSH2','ssh2'),('PORTICO_QA_NODE_PTY','node-pty')]:
            path=HERE/'ssh-peer/node_modules'/module
            if path.is_dir():peer_env.setdefault(key,str(path))
        self.proc=subprocess.Popen([str(node),str(HERE.parent/'crates/portico-ssh/tests/fixture.cjs'),*fixture_args],env=peer_env,cwd=home,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL)
        self.q=queue.Queue();out=self.proc.stdout
        def lines():
            for line in out:self.q.put(line)
            self.q.put(None)
        threading.Thread(target=lines,daemon=True).start()
    def line(self):
        line=self.q.get(timeout=6)
        if not line:raise RuntimeError('QA SSH server exited');
        return line.decode().strip()
    def __enter__(self):
        try:self.port=int(self.line());self.fp=self.line();self.line() # synthetic private key; deliberately discarded and never recorded
        except BaseException:self.__exit__();raise
        return self
    def query(self, command):
        self.proc.stdin.write(command.encode('ascii')+b'\n');self.proc.stdin.flush()
        return self.line()
    def mutate(self, command):
        # A flush to stdin is not an acknowledgment of a change to the SFTP peer.
        self.proc.stdin.write(command.encode('ascii')+b'\n')
        if self.query('sync') != 'synced':raise RuntimeError('QA SSH control stream out of sync')
    def status(self):return json.loads(self.query('status'))
    def __exit__(self,*_):
        if self.proc.poll() is None:
            with contextlib.suppress(OSError):self.proc.stdin.write(b'quit\n');self.proc.stdin.flush()
        try:self.proc.wait(3)
        except subprocess.TimeoutExpired:self.proc.kill();self.proc.wait(3)
        with contextlib.suppress(OSError):self.proc.stdin.close()
        self.proc.stdout.close()

def exercise_interchange(win,home,db,peer,gate):
    # The source contains synthetic forbidden fields: neither UI, store nor export may retain them.
    src=home/'pick-portico.json';out=home/'save-portico.json';sentinel='never-copy-fixture-value'
    def source(names):
        rows=[{'id':'not-native-'+str(i),'name':n,'folder':'Imported QA','protocol':'ssh','cfg':{'host':'127.0.0.1','port':peer.port,'username':'synthetic','password':sentinel,'privateKey':sentinel,'auth':'password'},'fingerprint':sentinel} for i,n in enumerate(names)]
        src.write_text(json.dumps({'format':'portico-sessions-v1','sessions':rows,'folders':['Unselected empty folder']}),encoding='utf-8')
    source(['Preview Keep','Preview Skip']);win.click('Import');win.set_field('Absolute local path',str(src));win.click('Preview file');win.choose(lambda n:n=='Preview Keep')
    controls=win.command('list');assert not any(sentinel in r['name'] for r in controls);apply_controls=[r for r in controls if r['name']=='Import selected' and r['type']=='ControlType.Button'];assert apply_controls and all(not r['enabled'] for r in apply_controls);assert peer.status()['connections']==0
    source(['Changed on disk']);win.click('Preview Keep');win.click('Import selected');win.choose(lambda n:n=='Added: 1');win.click('Done')
    def stored():return json.loads(db.read_text('utf-8'))
    row=next(x for x in stored()['profiles'] if x['fields']['name']=='Preview Keep');assert row['password'] is None and all(x['fields']['name'] not in ('Preview Skip','Changed on disk') for x in stored()['profiles']);assert 'Unselected empty folder' not in stored()['folders'];assert not (db.parent/'ssh-pins-v1.json').exists();gate('frozen_selected_import_no_secrets_or_trust')
    win.click('Export');win.set_field('Absolute local path',str(out));win.click('Save new file');win.choose(lambda n:n=='Metadata exported');win.click('Done');ex=json.loads(out.read_text('utf-8'));assert ex['format']=='portico-sessions-v1';assert sorted(x['name'] for x in ex['sessions'])==['Preview Keep','QA Loopback'];assert all(k not in out.read_text('utf-8') for k in (sentinel,'fixture-only','privateKey','SHA256:'));before=sha(out)
    win.click('Export');win.set_field('Absolute local path',str(out));win.click('Save new file');win.choose(lambda n:n=='Export failed');win.click('Cancel');assert sha(out)==before;gate('metadata_export_existing_file_preserved')
    win.click('Import');win.set_field('Absolute local path',str(out));win.click('Preview file');win.choose(lambda n:n=='Preview Keep');win.click('Select all');win.click('Import selected');win.choose(lambda n:n=='Added: 0');win.click('Done');assert peer.status()['connections']==0;gate('repeat_import_no_duplicates_no_connections')

def verify(args,report):
    args.evidence.mkdir(parents=True,exist_ok=False)
    args.work.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.work,prefix='window-') as name:
        home=Path(name).resolve();env=child_env(home);(home/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n');db=home/'profile/profiles-v1.json'
        def settings():return json.loads(db.read_text('utf-8'))['settings']
        def gate(name,details=True):report['checks'][name]=details
        with Peer(args.node.resolve(),env,home) as peer:
            seed=subprocess.run([str(args.seed.resolve()),str(home),str(peer.port)],cwd=home,env=env,capture_output=True,timeout=10);assert seed.returncode==0,'disposable seed failed';gate('fresh_store',len(json.loads(db.read_text('utf-8'))['accounts'])==1)
            with Window(args.exe.resolve(),home,env) as w:
                w.choose(lambda x:x=='Учётные записи');gate('native_hwnd',{'pid':w.p.pid,'owned':w.owned()});gate('light_capture',w.capture(args.evidence/'01-light-ru.png'))
                w.click('Тема');until(lambda:settings()['theme']=='dark',5);gate('theme_saved');w.click('Язык: Русский');until(lambda:settings()['language']=='en',5);w.choose(lambda n:n=='Accounts');gate('language_saved');gate('dark_capture',w.capture(args.evidence/'02-dark-en.png'))
                import tomllib
                version=tomllib.loads((HERE.parent/'Cargo.toml').read_text('utf-8'))['workspace']['package']['version'];revision=(HERE.parent/'PREVIEW_BUILD').read_text('ascii').strip();label=f'Portico Rust {version} ({revision})'
                cli=subprocess.run([str(args.exe.resolve()),'--version'],cwd=home,env=env,capture_output=True,timeout=8,check=True).stdout.decode().strip()
                if cli!=label:raise AssertionError(f'CLI build ID {cli!r}, expected {label!r}')
                w.click('About');w.choose(lambda n:n==label);w.choose(lambda n:'MIT' in n and 'fastchip' in n);w.click('Close');gate('package_version_matches_native_about',{'label':label,'revision':revision})
                w.click('Accounts');w.choose(lambda n:n=='QA Book');gate('named_book_visible');w.click('Edit');w.set_field('Account display name *','QA Book Edited');w.click('Save');w.choose(lambda n:n=='QA Book Edited');until(lambda:json.loads(db.read_text('utf-8'))['accounts'][0]['meta']['name']=='QA Book Edited');gate('account_edited_from_window');w.click('Cancel');
                exercise_interchange(w,home,db,peer,gate)
                row,method=w.select_profile('QA Loopback');s=peer.status();assert s['connections']==0,'single click connected';gate('single_click_select_only',{'action':method,'role':row['type'],'server_connections':s['connections']});
                connect=w.choose(lambda n:'Connect' in n and n.startswith('▷'));w.click(connect['name']);w.choose(lambda n:n==peer.fp);s=peer.status();assert not s['auth'],'auth before trust';gate('visible_pin_before_login');w.click('Trust');
                def connected():
                    s=peer.status();return s if len(s['auth'])==1 and {'shell','sftp'}<={v['kind'] for v in s['events']} else None
                independently=until(connected,10);w.choose(lambda n:'nested' in n);gate('ssh_and_sftp_same_session',{'auth_count':len(independently['auth']),'all_one_connection':all(item['connection']==independently['auth'][0]['connection'] for item in independently['events'])});gate('sftp_capture',w.capture(args.evidence/'03-live-ssh-sftp.png'));gate('sftp_listing_seen');
                payload=bytes((i*37+9)%256 for i in range(100003));source=home/'window-upload.bin';source.write_bytes(payload);dest=home/'window-download.bin'
                w.click('↑ Upload');w.set_field('Absolute local path',str(source));w.click('Transfer');until(lambda:'/window-upload.bin' in peer.status()['files']);w.click('↻');remote=w.choose(lambda n:'window-upload.bin' in n);w.click(remote['name']);w.click('↓ Download');w.set_field('Absolute local path',str(dest));w.click('Transfer');until(lambda:dest.is_file() and dest.stat().st_size==len(payload));assert dest.read_bytes()==payload;gate('sftp_file_dialog_roundtrip',{'bytes':len(payload),'sha256':sha(dest),'selection':'explicit manual path field in Portico transfer dialog'})
                dest.write_bytes(b'local sentinel');w.click('↓ Download');w.set_field('Absolute local path',str(dest));w.click('Transfer');w.choose(lambda n:'already exists' in n);assert dest.read_bytes()==b'local sentinel';gate('window_download_no_overwrite');assert len(peer.status()['auth'])==1
                w.click('Theme');until(lambda:settings()['theme']!='dark',4)
                if settings()['theme']=='black-green':w.click('Theme') # newer builds include the third palette; old archives go straight to light
                until(lambda:settings()['theme']=='light',4);now=peer.status();assert len(now['auth'])==1 and not [e for e in now['events'] if e['kind']=='close'];gate('theme_on_live_session_did_not_reconnect');
            with Window(args.exe.resolve(),home,env) as again:
                again.choose(lambda n:n=='Language: English');again.choose(lambda n:n=='Accounts');gate('settings_after_process_restart',settings()['language']=='en' and settings()['theme']=='light');assert not any('fixture-only' in r['name'] for r in again.command('list'));again.choose(lambda n:'Preview Keep' in n);again.click('Accounts');again.choose(lambda n:n=='QA Book Edited');gate('edited_account_and_import_after_process_restart');again.click('Cancel')
        assert all(isinstance(v,dict) or v is True for v in report['checks'].values());assert report['checks']['ssh_and_sftp_same_session']['all_one_connection'];report['status']='passed'

def main():
    p=argparse.ArgumentParser();p.add_argument('--exe',type=Path,required=True);p.add_argument('--seed',type=Path,required=True);p.add_argument('--node',type=Path,required=True);p.add_argument('--work',type=Path,required=True);p.add_argument('--evidence',type=Path,required=True);args=p.parse_args();assert sys.platform=='win32' and all(x.is_file() for x in (args.exe,args.seed,args.node));assert not args.evidence.exists(),'evidence directory must be new';report={'time_utc':datetime.now(timezone.utc).isoformat(),'exe_sha256':sha(args.exe),'checks':{},'status':'failed'}
    try:verify(args,report)
    except Exception as e:report['failure']=str(e);print(str(e),file=sys.stderr);return 1
    else:print(json.dumps(report,ensure_ascii=False));return 0
    finally:
        if args.evidence.is_dir():(args.evidence/'results.json').write_text(json.dumps(report,indent=2,ensure_ascii=False)+'\n',encoding='utf-8')
if __name__=='__main__':raise SystemExit(main())
