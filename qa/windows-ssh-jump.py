"""One owned gateway, one owned target and disposable profile. No global input."""
import argparse,contextlib,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('jump_gui_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

def run(a,r):
    ctypes.windll.user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4));checks=r['checks'];out=a.evidence
    with tempfile.TemporaryDirectory(dir=a.work,prefix='jump-window-') as name:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n');db=h/'profile/profiles-v1.json';pinpath=h/'profile/ssh-pins-v1.json'
        def start(w):
            row=w.choose(lambda n:n.startswith('▣') and 'QA Target' in n);w.click(row['name']);w.click(w.choose(lambda n:n.startswith('▷') and 'Connect' in n)['name'])
        def see(w,s):return w.choose(lambda n:n==s)
        def img(w):
            image=ui.owned_image_path(w,a.exe);assert image['sha256']==r['exe_sha256'];r.setdefault('images',[]).append(image)
        with contextlib.ExitStack() as peers:
            target_stack=peers.enter_context(contextlib.ExitStack());target=target_stack.enter_context(sm.Peer(a.node,env,h));gateway=peers.enter_context(sm.Peer(a.node,env,h,'--jump-only',str(target.port)))
            assert target.fp!=gateway.fp
            subprocess.run([a.seed,h,str(gateway.port)],cwd=h,env=env,capture_output=True,check=True,timeout=12)
            with sm.Window(a.exe,h,env) as w:
                img(w);w.click('New session');w.set_field('Connection display name','QA Target');w.set_field('Remote host *','target.portico.invalid');w.set_field('Port *',str(target.port));ui.pick(w,'SSH gateway',f'QA Gateway · jump-user@127.0.0.1:{gateway.port}');ui.pick(w,'Password','From account book');ui.pick(w,'Account','Target QA account · synthetic');w.click('Save');
                def saved():return next((x for x in json.loads(db.read_text('utf8'))['profiles'] if x['fields']['name']=='QA Target'),None)
                x=sm.until(saved);assert x['gateway']['port']==gateway.port and x['gateway']['username']=='jump-user';assert x['fields']['port']==target.port and x['password'];assert gateway.status()['connections']==target.status()['connections']==0;checks['route_saved_without_network']=True
            with sm.Window(a.exe,h,env) as w:
                img(w);start(w);see(w,'Verify gateway host key');see(w,gateway.fp);assert not gateway.status()['auth'] and target.status()['connections']==0;w.click('Cancel');time.sleep(.4);assert not pinpath.exists() and not gateway.status()['auth'];checks['reject_gateway_before_auth']=True
            with sm.Window(a.exe,h,env) as w:
                img(w);start(w);see(w,'Verify gateway host key');see(w,gateway.fp);w.click('Trust');see(w,'Signed in to gateway');assert gateway.status()['auth'] and target.status()['connections']==0;w.capture(out/'gateway-before-forward.png');w.click('Cancel');time.sleep(.5);st=gateway.status();assert any(x['kind']=='jump-close' and x['connection']==st['auth'][-1]['connection'] for x in st['events']);assert not any(x['kind']=='forward-request' for x in st['events']);assert target.status()['connections']==0;checks['cancel_after_gateway_login_zero_forwards_zero_target_tcp']=True
            with sm.Window(a.exe,h,env) as w:
                img(w);start(w);see(w,'Signed in to gateway');w.click('Continue to target');see(w,'Verify target host key');see(w,target.fp);assert not target.status()['auth'];w.click('Cancel');time.sleep(.4);assert not target.status()['auth'];pins=json.loads(pinpath.read_text('utf8'))['entries'];assert len(pins)==1 and pins[0]['fingerprint']==gateway.fp;checks['reject_target_keeps_only_gateway_pin']=True
            with sm.Window(a.exe,h,env) as w:
                img(w);start(w);see(w,'Signed in to gateway');w.click('Continue to target');see(w,'Verify target host key');see(w,target.fp);w.click('Trust');w.choose(lambda n:'nested' in n);st=target.status();assert len(st['auth'])==1;conn=st['auth'][0]['connection'];assert {'pty','shell','sftp','list'} <= {x['kind'] for x in st['events'] if x['connection']==conn};assert not any(x['kind']=='unexpected-session' for x in gateway.status()['events']);pins=json.loads(pinpath.read_text('utf8'))['entries'];assert {(x['host'],x['port'],x['fingerprint']) for x in pins}=={('127.0.0.1',gateway.port,gateway.fp),('target.portico.invalid',target.port,target.fp)};checks['distinct_endpoint_pins_and_single_target_login_pty_sftp']=True
            port=target.port;oldpin=sm.sha(pinpath);target_stack.close()
            with sm.Peer(a.node,env,h,'--listen-port',str(port)) as changed:
                assert changed.fp!=target.fp
                with sm.Window(a.exe,h,env) as w:
                    img(w);start(w);see(w,'Signed in to gateway');assert changed.status()['connections']==0;w.click('Continue to target');w.choose(lambda n:'SSH host key changed' in n);st=changed.status();assert st['connections']==1 and not st['auth'] and sm.sha(pinpath)==oldpin;checks['changed_target_blocks_before_target_auth_without_repin']=True
        with sm.Peer(a.node,env,h,'--listen-port',str(port)) as changed,sm.Peer(a.node,env,h,'--jump-only',str(port),str(gateway.port)) as renewed:
            assert renewed.port==gateway.port and renewed.fp!=gateway.fp
            with sm.Window(a.exe,h,env) as w:
                img(w);start(w);w.choose(lambda n:'SSH host key changed' in n);assert not renewed.status()['auth'] and changed.status()['connections']==0 and sm.sha(pinpath)==oldpin;checks['changed_gateway_blocks_before_auth_and_target']=True
    r['status']='passed'

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(parents=True,exist_ok=False);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')
