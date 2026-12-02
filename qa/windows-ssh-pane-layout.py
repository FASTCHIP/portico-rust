"""Exercise two explicitly opened SSH panes in an owned Portico window against a disposable peer."""
import argparse
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile

HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('r3termqa',HERE/'windows-terminal-workspace.py')
term=importlib.util.module_from_spec(spec);spec.loader.exec_module(term)
qa=term.qa

def ids(status,kind):
    return [e['connection'] for e in status['events'] if e['kind']==kind]

def sizes(status,connection):
    return [(e['cols'],e['rows']) for e in status['events'] if e['connection']==connection and e['kind'] in ('pty','resize')]

def exercise(a,gate):
    with tempfile.TemporaryDirectory(dir=a.work,prefix='terminal-split-ssh-') as name:
        home=Path(name).resolve();env=qa.child_env(home);(home/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n')
        with qa.Peer(a.node,env,home) as peer:
            subprocess.run([a.seed,str(home),str(peer.port)],cwd=home,env=env,check=True,capture_output=True,timeout=10)
            with qa.Window(a.exe,home,env) as w:
                w.click('Язык: Русский');row=w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n);w.click(row['name']);assert peer.status()['connections']==0
                w.click('▷ Connect');w.choose(lambda n:n==peer.fp);assert not peer.status()['auth'];w.click('Trust');w.choose(lambda n:'nested' in n);s=peer.status();assert len(ids(s,'shell'))==1;one=ids(s,'shell')[0];assert ids(s,'list')==[one] and [e['connection'] for e in s['auth']]==[one];old=s['connections'];shape=sizes(s,one)[-1]
                w.click('Two columns');w.choose(lambda n:n=='Apply layout');assert peer.status()['connections']==old;w.click('Cancel');term.positions(w,1);s=peer.status();assert s['connections']==old and len(s['auth'])==1;gate('cancel_remote_split_adds_no_tcp_or_login')
                w.click('Two columns');w.click('Apply layout');term.positions(w,2);qa.until(lambda:len(ids(peer.status(),'shell'))==2);s=peer.status();one,two=ids(s,'shell');assert one!=two and [e['connection'] for e in s['auth']]==[one,two] and ids(s,'sftp')==[one] and ids(s,'list')==[one];qa.until(lambda:sizes(peer.status(),one)[-1][0]<shape[0]);gate('explicit_remote_split_one_new_login_no_background_listing')
                w.click('Pane 2');w.choose(lambda n:'nested' in n);qa.until(lambda:ids(peer.status(),'list')==[one,two]);s=peer.status();assert ids(s,'sftp')==[one,two] and [e['connection'] for e in s['auth']]==[one,two];total=s['connections'];gate('file_panel_follows_selected_authenticated_connection')
                w.click('Pane 1');w.choose(lambda n:'nested' in n);assert ids(peer.status(),'list')==[one,two];w.click('↻');qa.until(lambda:ids(peer.status(),'list')==[one,two,one]);gate('reactivation_reuses_listing_and_refreshes_only_owner')
                before={i:sizes(peer.status(),i)[-1] for i in (one,two)};w.click('Two rows');term.positions(w,2)
                qa.until(lambda:all(sizes(peer.status(),i)[-1][0]>before[i][0] and sizes(peer.status(),i)[-1][1]<before[i][1] for i in (one,two)))
                s=peer.status();assert s['connections']==total and not ids(s,'close');gate('orientation_resizes_both_remote_ptys_without_reconnect')
                # 'size' is implemented by the fixture's child in its OS PTY. The result is not command echo.
                term.create_macro(w,'QA remote size',['size']);term.choose_macro(w,2,'QA remote size');w.click('Run once');w.click('Find');w.set_field('Search text','fixture-size:');w.click('Search');w.choose(lambda n:n=='Match: 1/1');w.click('Close search');w.click('Pane 1');w.click('Find');w.set_field('Search text','fixture-size:');w.click('Search');w.choose(lambda n:n=='Match: 0/0');w.click('Close search');gate('manual_macro_reaches_only_second_real_ssh_shell')
                w.click('Single pane');w.click('Apply layout');term.positions(w,1);qa.until(lambda:ids(peer.status(),'close')==[two]);w.click('↻');qa.until(lambda:ids(peer.status(),'list')[-1]==one and len(ids(peer.status(),'list'))==4);s=peer.status();assert s['connections']==total and [e['connection'] for e in s['auth']]==[one,two];gate('shrink_closes_only_secondary_ssh_primary_sftp_survives')
            qa.until(lambda:sorted(ids(peer.status(),'close'))==sorted([one,two]));gate('shutdown_closes_each_owned_shell_once')

def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ('exe','seed','node','work','evidence'):p.add_argument('--'+key,type=Path,required=True)
    a=p.parse_args();assert sys.platform=='win32' and not a.evidence.exists();a.work.mkdir(exist_ok=True,parents=True);a.evidence.mkdir(parents=True)
    a.exe=a.exe.resolve(strict=True);a.seed=a.seed.resolve(strict=True);a.node=a.node.resolve(strict=True);result={'status':'running','exe_sha256':qa.sha(a.exe),'checks':{}}
    def save():(a.evidence/'results.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    def gate(key):assert key not in result['checks'];result['checks'][key]=True;save()
    try:exercise(a,gate)
    except Exception as e:result.update(status='failed',failure=type(e).__name__+': '+str(e));save();raise
    result['status']='passed';save();print(json.dumps(result))
if __name__=='__main__':main()
