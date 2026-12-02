"""Real Windows terminal workspace regression; only the launched Portico HWND is driven.
All PowerShell commands and files are synthetic and scoped to a disposable home. No global input.
"""
import argparse
import ctypes
from ctypes import wintypes
import importlib.util
import json
from pathlib import Path
import re
import sys
import tempfile
import time
from PIL import Image

HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('portico_window_qa',HERE/'windows-desktop-smoke.py')
qa=importlib.util.module_from_spec(spec);spec.loader.exec_module(qa)

def wait_file(path):
    return qa.until(lambda:path.is_file() and path.stat().st_size>0,15)

def lines(path):
    return path.read_text('ascii').splitlines() if path.exists() else []

def ready(w,label):
    return w.choose(lambda name:name==label)

def send_line(w,n,text):
    w.click(f'Pane {n}');ready(w,'Send line…');w.click('Send line…')
    ready(w,'Terminal line');assert any(r['enabled'] and r['name'].endswith(f'· Pane {n}') for r in w.command('list'))
    w.set_field('Terminal line',text);ready(w,'Send once');w.click('Send once')

def positions(w,n):
    def observed():
        rows=[r for r in w.command('list') if r['enabled'] and r['type'] in ('ControlType.ListItem','ControlType.Button','ControlType.CheckBox') and re.fullmatch(r'Pane [1-4]',r['name'])]
        if len(rows)!=n or len(set(r['name'] for r in rows))!=n:return None
        return [(r['x'],r['y']) for r in sorted(rows,key=lambda a:a['name'])]
    return qa.until(observed)

def foreground_owned(w):
    u=ctypes.windll.user32;u.GetForegroundWindow.restype=wintypes.HWND
    return w.owned() and u.GetForegroundWindow()==w.hw

def require_canvas_focus(w,n):
    # Accessibility activation of the header is asynchronous and is not proof of PTY focus.
    assert w.owned()
    u=ctypes.windll.user32
    if not foreground_owned(w):
        w.command('focus_owned_window');qa.until(lambda:foreground_owned(w),4)
    w.click(f'Pane {n}')
    def seen():
        rows=w.command('list');headers=[r for r in rows if r['enabled'] and r['name']==f'Pane {n}']
        if len(headers)!=1 or not foreground_owned(w):return False
        h=headers[0];views=[r for r in rows if r['enabled'] and r['type']=='ControlType.Custom' and r['w']>=100 and r['h']>=60 and abs(r['x']-h['x'])<=2 and 0<=r['y']-h['y']-h['h']<=h['h']]
        return len(views)==1 and views[0]['focused'] and sum(bool(r['focused']) for r in rows)==1
    qa.until(seen,12)

def actual_keys(w):
    # Synthetic digits and Enter sent only to our HWND; never use SendInput/global focus.
    u=ctypes.windll.user32;hw=wintypes.HWND(w.hw)
    for key in [ord('3'),ord('1'),ord('4'),13]:
        assert foreground_owned(w),"Owned terminal lost focus before key-down"
        sc=u.MapVirtualKeyW(key,0)&255;lp=(sc<<16)|1
        assert u.PostMessageW(hw,0x0100,key,wintypes.LPARAM(lp))
        # Allow TranslateMessage/winit to collect the generated WM_CHAR before key-up.
        time.sleep(.12);assert w.owned()
        assert u.PostMessageW(hw,0x0101,key,wintypes.LPARAM(lp|(3<<30)));assert foreground_owned(w),"Owned terminal lost focus during key";time.sleep(.055)

def create_macro(w,title,steps):
    w.click('Macros');w.click('New macro');w.set_field('Macro name',title)
    for command in steps:
        w.set_field('Step command',command);ready(w,'Add step');w.click('Add step')
    ready(w,'Save macro');w.click('Save macro');ready(w,title);w.click('Cancel')

def choose_macro(w,pane,title):
    w.click(f'Pane {pane}');w.click('Macros');ready(w,title);w.click(title);w.click('Run macro…');ready(w,'Run once');assert any(r['name'].endswith(f'· Pane {pane}') for r in w.command('list') if r['enabled'])

def check(args,result,save):
    args.work.mkdir(exist_ok=True,parents=True)
    def gate(key,value=True):
        assert key not in result['checks'];result['checks'][key]=value;save()
    with tempfile.TemporaryDirectory(dir=args.work,prefix='terminal-local-') as name:
        home=Path(name).resolve();env=qa.child_env(home);shelf=home/'profile/macros-v1.json';output=home/'macro.log';macro='QA manual pair'
        def pidfile(i):return home/f'p{i}.txt'
        def initial(w):
            w.click('▣ Terminal');ready(w,'Connected');ready(w,'Pane 1')
        with qa.Window(args.exe,home,env) as w:
            ready(w,'Язык: Русский');w.click('▣ Терминал');ready(w,'Подключено');ready(w,'Одна панель');ready(w,'Макросы');ready(w,'Найти');w.click('Язык: Русский');ready(w,'Language: English');gate('russian_and_english_terminal_controls')
            positions(w,1);w.click('Two columns');c=positions(w,2);assert c[1][0]>c[0][0]+60 and abs(c[1][1]-c[0][1])<4;gate('two_columns_actual_geometry')
            for i in [1,2]:send_line(w,i,f"$PID | Add-Content -Encoding ascii 'p{i}.txt'");wait_file(pidfile(i))
            ids={i:int(lines(pidfile(i))[0]) for i in [1,2]};assert ids[1]!=ids[2];w.click('Two rows');r=positions(w,2);assert abs(r[0][0]-r[1][0])<4 and r[1][1]>r[0][1]+50
            for i in [1,2]:send_line(w,i,f"$PID | Add-Content -Encoding ascii 'p{i}.txt'");qa.until(lambda:len(lines(pidfile(i)))==2);assert list(map(int,lines(pidfile(i))))==[ids[i],ids[i]]
            gate('two_rows_same_shell_pids');w.click('Grid 2×2');g=positions(w,4);assert abs(g[0][1]-g[1][1])<4 and abs(g[2][1]-g[3][1])<4 and abs(g[0][0]-g[2][0])<4 and g[3][0]>g[0][0]+60 and g[3][1]>g[0][1]+50
            for i in [3,4]:send_line(w,i,f"$PID | Add-Content -Encoding ascii 'p{i}.txt'");wait_file(pidfile(i));ids[i]=int(lines(pidfile(i))[0])
            assert len(set(ids.values()))==4;gate('four_real_distinct_powershell_pids',ids)
            if args.capture:gate('grid_capture',w.capture(args.evidence/'01-grid.png'))
            for n,marker in [(3,'neighbour'),(2,'raw')]:
                send_line(w,n,f"'ready'|Set-Content {marker}.ready; $q=Read-Host 'QA digits'; ($PID.ToString()+':'+$q) | Add-Content -Encoding ascii {marker}.log");wait_file(home/f'{marker}.ready')
            require_canvas_focus(w,2);actual_keys(w);wait_file(home/'raw.log');observed=lines(home/'raw.log');assert observed==[f'{ids[2]}:314'],('target result',observed)
            assert not (home/'neighbour.log').exists();send_line(w,3,'positive-control');wait_file(home/'neighbour.log');assert lines(home/'neighbour.log')==[f'{ids[3]}:positive-control'];gate('targeted_keystrokes_delivered_once_to_pane_two')
            history="foreach($i in 1..96){if($i -in 2,6){'vt-'+(89*67)}else{'padding-'+$i}}; 'done'|Set-Content hist.ready"
            query='vt-'+str(89*67);assert query not in history;send_line(w,1,history);wait_file(home/'hist.ready');w.click('Find');w.set_field('Search text',query);w.click('Search');ready(w,'Match: 1/2');w.click('Next match');ready(w,'Match: 2/2');w.click('Previous match');ready(w,'Match: 1/2')
            if args.capture:
                image=args.evidence/'02-history.png';details=w.capture(image)
                with Image.open(image) as rendered:
                    rgb=rendered.convert('RGB');colors={c:n for n,c in rgb.getcolors(rgb.width*rgb.height)}
                    for color in [(255,170,60),(150,205,255)]:assert colors.get(color,0)>40,('expected active/other highlight',color)
                    details.update(active_highlight_pixels=colors[(255,170,60)],other_highlight_pixels=colors[(150,205,255)])
                gate('history_capture',details)
            w.click('Close search');gate('computed_scrollback_two_matches_forward_and_backward');w.click('Pane 3');w.click('Find');w.set_field('Search text',query);w.click('Search');ready(w,'Match: 0/0');w.click('Close search');gate('search_isolated_from_neighbour')
            steps=["('step-a:'+$PID)|Add-Content -Encoding ascii macro.log","('step-b:'+$PID)|Add-Content -Encoding ascii macro.log"];create_macro(w,macro,steps);wait_file(shelf);raw=shelf.read_bytes();assert all(x.encode() not in raw for x in ['step-a:','step-b:','raw.ready','VT-','Set-Content']);entry=json.loads(raw)['items'][0];assert entry['meta']['name']==macro and entry['meta']['steps']==2 and entry['body']['dpapi'] and entry['body']['attestation'];assert not output.exists();gate('saving_manual_steps_does_not_run_or_store_plaintext')
            choose_macro(w,2,macro);w.click('Cancel');assert not output.exists();choose_macro(w,2,macro);w.click('Run once');expected=[f'step-a:{ids[2]}',f'step-b:{ids[2]}'];qa.until(lambda:lines(output)==expected);assert lines(home/'raw.log')==[f'{ids[2]}:314'];gate('cancel_sends_nothing_run_sends_each_step_once_to_selected_pid')
            w.click('Single pane');ready(w,'Apply layout');w.click('Cancel');positions(w,4);w.click('Single pane');w.click('Apply layout');positions(w,1);send_line(w,1,"$PID | Add-Content -Encoding ascii p1.txt");qa.until(lambda:len(lines(pidfile(1)))==3);assert lines(pidfile(1))==[str(ids[1])]*3 and lines(output)==expected;gate('shrink_requires_confirmation_primary_shell_survives')
        with qa.Window(args.exe,home,env) as w:
            ready(w,'Language: English');initial(w);send_line(w,1,"$PID | Set-Content -Encoding ascii again.pid");wait_file(home/'again.pid');again=int(lines(home/'again.pid')[0]);choose_macro(w,1,macro);w.click('Run once');expected+=[f'step-a:{again}',f'step-b:{again}'];qa.until(lambda:lines(output)==expected);gate('manual_macro_restores_after_restart')
            w.click('Macros');w.click(macro);w.click('Delete macro…');ready(w,'Delete this macro?');w.click('Delete macro');ready(w,'No saved macros.');assert json.loads(shelf.read_bytes())['items']==[];w.click('Cancel');assert lines(output)==expected;gate('confirmed_deletion_persists_without_replay')

def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ('exe','work','evidence'):p.add_argument('--'+key,type=Path,required=True)
    p.add_argument('--capture',action='store_true');a=p.parse_args();a.exe=a.exe.resolve(strict=True);assert sys.platform=='win32' and not a.evidence.exists();a.evidence.mkdir(parents=True)
    result={'status':'running','exe_sha256':qa.sha(a.exe),'checks':{}}
    def save():(a.evidence/'results.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    try:check(a,result,save)
    except Exception as e:
        result.update(status='failed',failure=type(e).__name__+': '+str(e));save();raise
    result['status']='passed';save();print(json.dumps(result,ensure_ascii=False))
if __name__=='__main__':main()
