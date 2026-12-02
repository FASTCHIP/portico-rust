"""Check that manual input, VT replies and user-authored macros stay separate on two wire connections.
Windows only. Run one owned Portico window against an inert IPv4 loopback listener. No shell is run on the peer.
"""
import argparse
import contextlib
import importlib.util
import json
from pathlib import Path
import select
import socket
import sys
import tempfile

HERE=Path(__file__).resolve().parent

def load(name,file):
    s=importlib.util.spec_from_file_location(name,HERE/file);m=importlib.util.module_from_spec(s);s.loader.exec_module(m);return m

term=load('r3t_telnet','windows-terminal-workspace.py')
formats=load('r3f_telnet','windows-interchange-formats.py')
qa=term.qa
OFFER=bytes([255,251,24,255,251,31,255,253,3])

def exact(sock,expected):
    data=bytearray()
    while len(data)<len(expected):
        part=sock.recv(len(expected)-len(data))
        if not part:raise EOFError('peer closed before expected fixture response')
        data.extend(part)
    assert data==expected,'unexpected bytes (payload not logged)'

def quiet(*sockets):
    assert not select.select(list(sockets),[],[],.22)[0], 'unexpected connection, application traffic or EOF'

def accept(server,stack):
    sock,addr=server.accept();stack.enter_context(sock);assert addr[0]=='127.0.0.1';sock.settimeout(4);exact(sock,OFFER);return sock

def exercise(exe,work,gate):
    with socket.socket(socket.AF_INET,socket.SOCK_STREAM) as server, tempfile.TemporaryDirectory(dir=work,prefix='telnet-dsr-') as name,contextlib.ExitStack() as stack:
        server.setsockopt(socket.SOL_SOCKET,socket.SO_EXCLUSIVEADDRUSE,1);server.bind(('127.0.0.1',0));server.listen(2);server.settimeout(4)
        home=Path(name).resolve();env=qa.child_env(home);title='QA Telnet local';file=home/'metadata.json';macro='QA explicit wire step'
        file.write_text(json.dumps({'format':'portico-rust-sessions-v1','folders':[],'sessions':[{'name':title,'folder':'','protocol':'telnet','host':'127.0.0.1','port':server.getsockname()[1],'username':''}]}),encoding='utf-8')
        with qa.Window(exe,home,env) as w:
            w.click('Язык: Русский');formats.preview(w,'Portico Rust JSON',file,title);formats.apply(w,title,1);quiet(server)
            row=w.choose(lambda n:n.startswith('▣') and title in n);w.click(row['name']);w.click('▷ Connect');w.choose(lambda n:n=='Connect without encryption');quiet(server);w.click('Cancel');quiet(server)
            w.click('▷ Connect');w.click('Connect without encryption');one=accept(server,stack);w.choose(lambda n:n=='Connected');one.sendall(b'login: Password: ');quiet(one,server);gate('manual_telnet_cancel_and_prompt_send_no_login')
            w.click('Two columns');w.choose(lambda n:n=='Telnet sends all data in clear text.');quiet(server);w.click('Cancel');quiet(server);w.click('Two columns');w.click('Apply layout');two=accept(server,stack);term.positions(w,2);w.click('Pane 2');w.choose(lambda n:n=='Connected');quiet(one,two,server);gate('second_plaintext_connection_needs_its_own_confirmation')
            term.send_line(w,2,'qa-interactive-only');exact(two,b'qa-interactive-only\r\n');quiet(one,two,server)
            w.click('Macros');w.click('New macro');w.set_field('Macro name',macro)
            # Keep the draft open. Only the originating peer may get its own automatic VT response.
            one.sendall(b'\x1b[3;7H\x1b[6n');exact(one,b'\x1b[3;7R');quiet(two,one)
            two.sendall(b'\x1b[4;9H\x1b[6n\x1b[5n');exact(two,b'\x1b[4;9R\x1b[0n');quiet(one,two);gate('vt_cursor_and_status_replies_only_on_requesting_socket_with_macro_form_open')
            w.set_field('Step command','qa-explicit-step');w.click('Add step');w.click('Save macro');w.choose(lambda n:n==macro);w.click('Cancel');quiet(one,two)
            term.choose_macro(w,2,macro);w.click('Cancel');quiet(one,two);term.choose_macro(w,2,macro);w.click('Run once');exact(two,b'qa-explicit-step\r\n');quiet(one,two,server)
            shelf=home/'profile'/'macros-v1.json';raw=shelf.read_bytes();assert len(json.loads(raw)['items'])==1 and json.loads(raw)['items'][0]['meta']['steps']==1 and b'qa-explicit-step' not in raw and b'qa-interactive-only' not in raw;gate('replay_contains_only_explicit_step_no_manual_input_prompt_or_vt_reply')
            w.click('Single pane');w.click('Apply layout');term.positions(w,1);assert two.recv(1)==b'';one.sendall(b'\x1b[5n');exact(one,b'\x1b[0n');quiet(one,server);gate('removed_telnet_closes_live_neighbour_still_answers_once')
        assert one.recv(1)==b'';quiet(server)

def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ('exe','work','evidence'):p.add_argument('--'+key,type=Path,required=True)
    a=p.parse_args();exe=a.exe.resolve(strict=True);assert sys.platform=='win32' and not a.evidence.exists();a.work.mkdir(exist_ok=True,parents=True);a.evidence.mkdir(parents=True)
    result={'status':'running','exe_sha256':qa.sha(exe),'checks':{}}
    def save():(a.evidence/'results.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    def gate(key):assert key not in result['checks'];result['checks'][key]=True;save()
    try:exercise(exe,a.work,gate)
    except Exception as e:result.update(status='failed',failure=type(e).__name__+': '+str(e));save();raise
    result['status']='passed';save();print(json.dumps(result))
if __name__=='__main__':main()
