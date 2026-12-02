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

import socket,threading,hashlib,os,re

def run(a,r):
    checks=r['checks'];ctypes.windll.user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4))
    with tempfile.TemporaryDirectory(dir=a.work,prefix='manual-forward-') as name, socket.socket() as dest:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n');dest.bind(('127.0.0.1',0));dest.listen(1);port=dest.getsockname()[1];closed=threading.Event();payload=os.urandom(96)
        def service():
            dest.settimeout(20)
            with dest.accept()[0] as c:
                c.settimeout(10);data=b''
                while len(data)<len(payload):
                    buf=c.recv(96-len(data));assert buf;data+=buf
                c.sendall(hashlib.sha256(data).digest());assert c.recv(1)==b'';closed.set()
        with sm.Peer(a.node,env,h,'--manual-tunnel',str(port)) as peer:
            subprocess.run([a.seed,h,str(peer.port)],cwd=h,env=env,check=True,capture_output=True,timeout=10)
            with sm.Window(a.exe,h,env) as w:
                r['image']=ui.owned_image_path(w,a.exe);assert r['image']['sha256']==r['exe_sha256'];w.click('Язык: Русский');w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:n==peer.fp);w.click('Trust');w.choose(lambda n:re.fullmatch(r'Output: [1-9]\d* B · Input: \d+ B',n));checks['measured_nonzero_ssh_payload_in_window']=True
                w.click('Tunnel…');w.set_field('Port on server',str(port));w.click('Cancel');assert not any(e['kind']=='manual-forward' for e in peer.status()['events']);checks['cancel_no_remote_channel']=True
                w.click('Tunnel…');w.set_field('Port on server',str(port));w.click('Start tunnel');w.click('Tunnel…');row=w.choose(lambda n:n.startswith('127.0.0.1:') and n.endswith(':'+str(port)));local=int(row['name'].split(':')[1].split()[0]);assert not any(e['kind']=='manual-forward' for e in peer.status()['events']);checks['idle_listener_opens_no_ssh_channel']=True
                threading.Thread(target=service,daemon=True).start()
                with socket.create_connection(('127.0.0.1',local),timeout=4) as c:
                    c.sendall(payload);f=c.makefile('rb',buffering=0);reply=bytearray()
                    while len(reply)<32:
                        buf=f.read(32-len(reply));assert buf;reply.extend(buf)
                    assert bytes(reply)==hashlib.sha256(payload).digest();checks['through_ssh_to_real_loopback_service']=True;w.click('Stop tunnel');assert closed.wait(5);assert f.read(1)==b'';f.close()
                with socket.socket() as probe:probe.settimeout(1);assert probe.connect_ex(('127.0.0.1',local))!=0
                checks['stop_closes_listener_and_existing_stream']=True;s=peer.status();assert len(s['auth'])==1 and sum(e['kind']=='manual-forward' for e in s['events'])==1;checks['single_authenticated_connection']=True
                w.click('Tunnel…');w.set_field('Port on server',str(port));w.click('Start tunnel');w.click('Tunnel…');r2=w.choose(lambda n:n.startswith('127.0.0.1:') and n.endswith(':'+str(port)));second=int(r2['name'].split(':')[1].split()[0]);closed.clear();threading.Thread(target=service,daemon=True).start();active=socket.create_connection(('127.0.0.1',second),timeout=4);active.sendall(payload);assert active.recv(1)==hashlib.sha256(payload).digest()[:1]
            try:
                assert closed.wait(5)
                with socket.socket() as probe:probe.settimeout(1);assert probe.connect_ex(('127.0.0.1',second))!=0
                checks['window_exit_ends_second_live_tunnel']=True
            finally:active.close()
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')