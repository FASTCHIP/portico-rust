"""Check the actual bottom-right button, palette and retained text settings in a disposable profile."""
import argparse,ctypes,importlib.util,json,tempfile,time
from ctypes import wintypes
from pathlib import Path
from PIL import ImageGrab
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('owned_theme_helpers',HERE/'windows-appearance.py');ui=importlib.util.module_from_spec(spec);spec.loader.exec_module(ui);sm=ui.sm

def footer(w):
    rows=w.command('list');hits=[r for r in rows if r['type']=='ControlType.Button' and r['name']=='Тема' and r['enabled']];assert len(hits)==1
    p=wintypes.POINT();rect=wintypes.RECT();assert ui.user.ClientToScreen(w.hw,ctypes.byref(p)) and ui.user.GetClientRect(w.hw,ctypes.byref(rect));r=hits[0];assert r['x']+r['w']/2>p.x+rect.right*.8 and r['y']+r['h']/2>p.y+rect.bottom*.9;return r

def run(a,r):
    ui.user.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4));out=a.evidence
    with tempfile.TemporaryDirectory(dir=a.work,prefix='footer-theme-') as name:
        h=Path(name);env=sm.child_env(h);db=h/'profile/profiles-v1.json';settings=lambda:json.loads(db.read_text('utf8'))['settings'];colors={};bounds=[]
        def measure(w,theme):
            time.sleep(.15);assert w.owned();im=ImageGrab.grab(window=w.hw).convert('RGB');color=max(im.getcolors(im.width*im.height))[1];assert color==colors.setdefault(theme,color);return color
        with sm.Window(a.exe,h,env) as w:
            r['image']=ui.owned_image_path(w,a.exe);w.click('Настройки');ui.pick(w,'Масштаб интерфейса','125%');ui.pick(w,'Толщина шрифта','Жирный');w.click('Сохранить');sm.until(lambda:settings()['ui_scale_percent']==125 and settings()['ui_font_weight']=='bold');base=settings();assert base['theme']=='light';measure(w,'light')
            for theme in ['dark','black-green','light','dark']:
                f=footer(w);w.command('click','Тема',f);sm.until(lambda:settings()['theme']==theme);assert settings()==dict(base,theme=theme);c=measure(w,theme);bounds.append([f['w'],f['h']]);r['steps'].append({'theme':theme,'dominant_rgb':c,'scale':125,'weight':'bold'});
                if theme=='black-green':
                    w.capture(out/'black-green.png');r['text_before_restart']=ui.ink(w,'Сессии пользователя',out/'font-before.png')
            assert len(set(colors.values()))==3 and colors['black-green']==(0,0,0) and all(b==bounds[0] for b in bounds)
        with sm.Window(a.exe,h,env) as w:
            r['restart_image']=ui.owned_image_path(w,a.exe);w.choose(lambda n:n=='Настройки');footer(w);measure(w,'dark');assert settings()==dict(base,theme='dark');w.click('Настройки');ui.pick(w,'Тема','Чёрно-зелёная');w.click('Сохранить');sm.until(lambda:settings()['theme']=='black-green');assert settings()==dict(base,theme='black-green');measure(w,'black-green');r['text_after_restart']=ui.ink(w,'Сессии пользователя',out/'font-after.png');assert r['text_before_restart']==r['text_after_restart'];r['restart_and_settings']=True
    r['status']='passed'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);[p.add_argument('--'+k,type=Path,required=True) for k in ('exe','work','evidence')];a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True);r={'status':'failed','steps':[]}
    try:run(a,r)
    finally:(a.evidence/'results.json').write_text(json.dumps(r,indent=2,ensure_ascii=False),encoding='utf8')
