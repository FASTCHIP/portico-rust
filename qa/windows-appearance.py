"""Exercise appearance controls in an owned release HWND, with one disposable SSH connection."""
import argparse, ctypes, importlib.util, json, math, os, subprocess, tempfile, time
from ctypes import wintypes
from pathlib import Path
from PIL import ImageGrab
from fixture.appearance_pixels import label_ink

HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('desktop_smoke',HERE/'windows-desktop-smoke.py'); sm=importlib.util.module_from_spec(spec);spec.loader.exec_module(sm)
user=ctypes.windll.user32
RU=('Настройки','Тема','Масштаб интерфейса','Толщина шрифта','Сохранить','Сбросить оформление','Сессии пользователя')
EN=('Settings','Theme','Interface scale','Font weight','Save','Reset appearance','User sessions')

def pick(w,label,value):
    rows=w.command('list');a=next(x for x in rows if x['type']=='ControlType.Text' and x['name']==label and x['enabled']);hits=[x for x in rows if x['type']=='ControlType.ComboBox' and x['enabled'] and abs((x['y']+x['h']/2)-(a['y']+a['h']/2))<max(a['h'],x['h'])/2];assert len(hits)==1,(label,len(hits));c=hits[0];w.command('click',c['name'],c);time.sleep(.15);w.click(value)

def ink(w,label,out):
    time.sleep(.20);a=w.choose(lambda n:n==label);assert w.owned();im=ImageGrab.grab(window=w.hw).convert('RGB');pt=wintypes.POINT();assert user.ClientToScreen(w.hw,ctypes.byref(pt));x=a['x']-pt.x;y=a['y']-pt.y;box=(math.floor(x),math.floor(y),math.ceil(x+a['w']),math.ceil(y+a['h']));assert box[0]>=0 and box[1]>=0 and box[2]<=im.width and box[3]<=im.height;crop=im.crop(box);crop.save(out);return label_ink(crop,(0,0,0),(50,150,90))

def owned_image_path(w, expected):
    assert w.owned()
    size=wintypes.DWORD(32768); path=ctypes.create_unicode_buffer(size.value)
    assert ctypes.windll.kernel32.QueryFullProcessImageNameW(wintypes.HANDLE(int(w.p._handle)),0,path,ctypes.byref(size))
    actual=Path(path.value).resolve();assert actual.samefile(expected)
    return {'pid':w.p.pid,'image':str(actual),'sha256':sm.sha(actual)}

def measure_focus(w,out):
    from PIL import ImageChops
    w.command('focus_owned_window');sm.until(lambda:user.GetForegroundWindow()==w.hw)
    for _ in range(18):
        assert w.owned() and user.GetForegroundWindow()==w.hw
        rows=w.command('list');before=ImageGrab.grab(window=w.hw).convert('RGB')
        assert user.PostMessageW(w.hw,0x100,9,0x000f0001) and user.PostMessageW(w.hw,0x101,9,0xc00f0001)
        time.sleep(.16);now=w.command('list');cur=next((x for x in now if x['focused'] and x['type']=='ControlType.Button' and x['name']),None)
        if not cur:continue
        old=next((x for x in rows if not x['focused'] and x['type']==cur['type'] and x['name']==cur['name'] and all(abs(x[k]-cur[k])<1 for k in ('x','y','w','h'))),None)
        if not old:continue
        pt=wintypes.POINT();assert user.ClientToScreen(w.hw,ctypes.byref(pt));x=int(cur['x']-pt.x);y=int(cur['y']-pt.y);box=(x-2,y-2,math.ceil(x+cur['w'])+2,math.ceil(y+cur['h'])+2)
        assert w.owned();a=before.crop(box);z=ImageGrab.grab(window=w.hw).convert('RGB').crop(box)
        pixels=sum(max(px)>=8 for px in ImageChops.difference(a,z).getdata());assert pixels>=12,(cur['name'],pixels)
        a.save(out/'button-before-focus.png');z.save(out/'button-keyboard-focus.png');return {'control':cur['name'],'changed_pixels':pixels}
    raise AssertionError('No keyboard-focused button observed in owned settings')

def run(args,report):
    user.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4));out=args.evidence
    with tempfile.TemporaryDirectory(dir=args.work,prefix='appearance-') as name:
        h=Path(name);env=sm.child_env(h);(h/'PORTICO-QA-OWNED').write_bytes(b'Portico desktop fixture\n');db=h/'profile/profiles-v1.json';settings=lambda:json.loads(db.read_text('utf8'))['settings'];samples=report['samples'];lang=RU
        with sm.Peer(args.node.resolve(),env,h) as peer:
            subprocess.run([args.seed.resolve(),h,str(peer.port)],cwd=h,env=env,check=True,timeout=10,capture_output=True)
            with sm.Window(args.exe.resolve(),h,env) as w:
                image=owned_image_path(w,args.exe);assert image['sha256']==report['exe_sha256'];report.setdefault('running_images',[]).append(image)
                w.choose(lambda n:n=='Учётные записи');w.click('Язык: Русский');row=w.choose(lambda n:n.startswith('▣') and 'QA Loopback' in n);w.click(row['name']);w.click(w.choose(lambda n:n.startswith('▷') and 'Connect' in n)['name']);w.choose(lambda n:n==peer.fp);w.click('Trust');w.choose(lambda n:'nested' in n);w.click('▤');w.choose(lambda n:n==EN[6]);before=peer.status();assert len(before['auth'])==1
                def apply(items):
                    w.click(lang[0]);w.choose(lambda n:n==lang[5]);
                    for l,v in items:pick(w,l,v)
                    w.click(lang[4]);time.sleep(.22)
                for lang,loc,lw,rw,bw in [(EN,'en','Light weight','Regular','Bold'),(RU,'ru','Тонкий','Обычный','Жирный')]:
                    if lang==RU:w.click('Language: English');w.choose(lambda n:n=='Учётные записи')
                    if lang==EN:apply([(lang[1],'Black & green')]);assert settings()['theme']=='black-green'
                    for wt,choice in [('light',lw),('regular',rw),('bold',bw)]:
                        apply([(lang[3],choice)]);s=settings();assert s['ui_font_weight']==wt and s['ui_scale_percent']==100 and s['font_size']==14
                        samples[f'{loc}-{wt}']=ink(w,lang[6],out/f'{loc}-{wt}.png')
                    vals=[samples[f'{loc}-{k}'] for k in ('light','regular','bold')];assert vals[0]['ink']<vals[1]['ink']<vals[2]['ink'],vals;assert max(v['height'] for v in vals)-min(v['height'] for v in vals)<=2,vals
                for scale in [80,150]:
                    apply([(lang[2],f'{scale}%')]);assert settings()['ui_scale_percent']==scale;samples[f'scale-{scale}']=ink(w,lang[6],out/f'scale-{scale}.png')
                assert samples['scale-80']['height']<samples['ru-bold']['height']<samples['scale-150']['height'];after=peer.status();assert before['auth']==after['auth'] and before['connections']==after['connections'] and not any(e['kind']=='close' for e in after['events']);report['one_live_ssh_login']=True
                w.capture(out/'black-green-ru-150.png');assert settings()['ui_font_weight']=='bold'
            with sm.Window(args.exe.resolve(),h,env) as w:
                image=owned_image_path(w,args.exe);assert image['sha256']==report['exe_sha256'];report.setdefault('running_images',[]).append(image)
                restart=ink(w,RU[6],out/'after-restart.png');assert restart['height']==samples['scale-150']['height'] and abs(restart['ink']-samples['scale-150']['ink'])<=samples['scale-150']['ink']*0.05;report['restart']=restart
                assert w.owned();r=wintypes.RECT();c=wintypes.RECT();assert user.GetWindowRect(w.hw,ctypes.byref(r)) and user.GetClientRect(w.hw,ctypes.byref(c));assert user.SetWindowPos(w.hw,0,0,0,650+r.right-r.left-c.right,420+r.bottom-r.top-c.bottom,0x16);time.sleep(.25)
                assert w.owned() and user.GetClientRect(w.hw,ctypes.byref(c));report['client_px_after_resize']=[c.right-c.left,c.bottom-c.top];assert report['client_px_after_resize']==[650,420]
                w.click(RU[0]);report['keyboard_focus']=measure_focus(w,out);w.click(RU[5]);w.click(RU[4]);sm.until(lambda:settings()['ui_scale_percent']==100 and settings()['ui_font_weight']=='regular');assert settings()['theme']=='black-green';report['reset_small_window']=True
    report['status']='passed'

if __name__=='__main__':
    p=argparse.ArgumentParser();[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','seed','node','work','evidence')];a=p.parse_args();a.evidence.mkdir(parents=True,exist_ok=False);report={'status':'failed','exe_sha256':sm.sha(a.exe),'samples':{}}
    try:run(a,report)
    finally:(a.evidence/'results.json').write_text(json.dumps(report,indent=2,ensure_ascii=False),encoding='utf8')
