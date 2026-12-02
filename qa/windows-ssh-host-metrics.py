"""Owned editor window, local draft, disposable SSH/SFTP peer; no remote writes."""
import argparse,ctypes,importlib.util,json,subprocess,tempfile,time
from pathlib import Path
from ctypes import wintypes
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_tree_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

def run(a,r):
    checks=r['checks'];ctypes.windll.user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4))
    with tempfile.TemporaryDirectory(dir=a.work,prefix='host-metrics-') as name:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        with sm.Peer(a.node,env,h,'--metrics') as peer:
            subprocess.run([a.seed,h,str(peer.port)],cwd=h,env=env,check=True,capture_output=True,timeout=10)
            def stats():peer.proc.stdin.write(b'metric-stats\n');peer.proc.stdin.flush();return json.loads(peer.line())
            target='CPU 25%  ·  RAM 5.7 / 7.6 GiB  ·  Disk / 67%  ·  Uptime 1d 2h'
            with sm.Window(a.exe,h,env) as w:
                r['image']=ui.owned_image_path(w,a.exe);assert r['image']['sha256']==r['exe_sha256'];w.click('Язык: Русский');w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:n==peer.fp);assert not any(stats()['opens'].values());w.click('Trust');w.choose(lambda n:n==target);checks['exact_linux_counters_in_window']=True
                w.click('Language: English');w.choose(lambda n:n=='CPU 25%  ·  RAM 5,7 / 7,6 ГиБ  ·  Диск / 67%  ·  В работе 1д 2ч');w.click('Язык: Русский');checks['russian_and_english_units']=True
                w.choose(lambda n:'nested' in n);s=peer.status();assert len(s['auth'])==1 and sum(e['kind']=='sftp' for e in s['events'])==1;checks['file_listing_and_metrics_one_login_one_channel']=True
                v=stats();assert v['opens']['/proc/stat']>=2 and v['vfs']>=2 and not v['unexpected'];assert all(v['opens'][p]==1 for p in ('/proc/cpuinfo','/etc/os-release','/sys/devices/system/cpu/online'));checks['only_fixed_paths_and_cached_info']=True
                def toggle():w.click('Settings');w.click('SSH host metrics');w.click('Save')
                toggle();sm.until(lambda:not any(x['name']==target for x in w.command('list')));time.sleep(.4);v=stats();time.sleep(5.6);assert stats()==v;checks['disabled_stops_reads']=True
                toggle();w.choose(lambda n:n==target);assert stats()['opens']['/proc/stat']>v['opens']['/proc/stat'];checks['reenabled_without_reconnect']=True
                def mode(cmd):peer.proc.stdin.write((cmd+'\n').encode());peer.proc.stdin.flush();assert peer.line()=='ok'
                mode('metric-missing');w.choose(lambda n:n=='SSH · Linux counters unavailable');lost=stats();time.sleep(5.5);assert stats()==lost;mode('metric-live');w.click('Retry metrics');w.choose(lambda n:n==target);checks['unavailable_pauses_until_manual_retry']=True
                w.click('Diagnostics');w.choose(lambda n:n=='Connection diagnostics');w.choose(lambda n:'not network speed or server load' in n);w.click('Cancel');checks['local_io_diagnostics_separate_from_host_metrics']=True
                toggle()
            peer_count=stats()['opens']['/proc/stat']
            with sm.Window(a.exe,h,env) as w:
                ui.owned_image_path(w,a.exe);w.click(w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n)['name']);w.click('▷ Connect');w.choose(lambda n:'nested' in n);time.sleep(1.5);assert not any(' ·  RAM ' in x['name'] for x in w.command('list'));assert stats()['opens']['/proc/stat']==peer_count;checks['disabled_setting_persists']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','exe_sha256':sm.sha(a.exe),'checks':{}}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')