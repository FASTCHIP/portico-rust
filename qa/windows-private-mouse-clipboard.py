"""Run the SSH mouse widget test against a separate Win32 window station's clipboard.
Do not use the interactive station or copy, preserve or inspect the user's clipboard.
"""
import argparse,ctypes as C,os,subprocess,sys,tempfile,uuid
from ctypes import wintypes as W
from pathlib import Path

def main():
 p=argparse.ArgumentParser();p.add_argument('--test-exe',type=Path,required=True);p.add_argument('--work',type=Path,required=True);a=p.parse_args();test=a.test_exe.resolve(strict=True)
 u=C.WinDLL('user32',use_last_error=True);k=C.WinDLL('kernel32',use_last_error=True);H=W.HANDLE;U=W.DWORD;P=C.c_void_p;S=W.LPCWSTR;I=W.BOOL
 def api(d,n,typ,args):f=getattr(d,n);f.argtypes=args;f.restype=typ;return f
 def need(x):
  if not x:raise C.WinError(C.get_last_error())
  return x
 name='PorticoMouseQA_'+uuid.uuid4().hex;desktop='Scratch';station=need(api(u,'CreateWindowStationW',H,[S,U,U,P])(name,0,0x02000000,None));need(api(u,'SetProcessWindowStation',I,[H])(station));desk=need(api(u,'CreateDesktopW',H,[S,S,P,U,U,P])(desktop,None,None,0,0x02000000,None));need(api(u,'SetThreadDesktop',I,[H])(desk))
 get=api(u,'GetUserObjectInformationW',I,[H,C.c_int,P,U,C.POINTER(U)]);current=need(api(u,'GetProcessWindowStation',H,[])());actual=C.create_unicode_buffer(256);length=U();need(get(current,2,actual,C.sizeof(actual),C.byref(length)))
 if actual.value!=name or name.casefold()=='winsta0':raise RuntimeError('Private station not verified; no clipboard access')
 owner=need(api(u,'CreateWindowExW',H,[U,S,S,U,C.c_int,C.c_int,C.c_int,C.c_int,H,H,H,P])(0,'STATIC','SSH clipboard fixture',0,0,0,1,1,None,None,None,None));canary='portico-'+uuid.uuid4().hex+'-Я界';raw=(canary+'\0').encode('utf-16-le');mem=need(api(k,'GlobalAlloc',H,[U,C.c_size_t])(2,len(raw)));ptr=need(api(k,'GlobalLock',P,[H])(mem));C.memmove(ptr,raw,len(raw));api(k,'GlobalUnlock',I,[H])(mem)
 need(api(u,'OpenClipboard',I,[H])(owner));
 try:need(api(u,'EmptyClipboard',I,[])());need(api(u,'SetClipboardData',H,[U,H])(13,mem))
 finally:need(api(u,'CloseClipboard',I,[])())
 class Startup(C.Structure):
  _fields_=[('cb',U),('reserved',S),('desktop',S),('title',S),*[(n,U) for n in ('x','y','cx','cy','cols','rows','fill','flags')],('show',W.WORD),('res_bytes',W.WORD),('reserved_ptr',P),('stdin',H),('stdout',H),('stderr',H)]
 class Process(C.Structure):_fields_=[('process',H),('thread',H),('pid',U),('tid',U)]
 si=Startup();si.cb=C.sizeof(si);si.desktop=name+'\\'+desktop;pi=Process()
 with tempfile.TemporaryDirectory(prefix='private-mouse-',dir=a.work) as home:
  env={key:v for key,v in os.environ.items() if key.upper() in ('SYSTEMROOT','WINDIR','SYSTEMDRIVE','COMSPEC')};env.update(HOME=home,USERPROFILE=home,APPDATA=home,LOCALAPPDATA=home,TEMP=home,TMP=home,PORTICO_QA_MOUSE_CANARY=canary);cmd=[test,'--ignored','--exact','terminal::mouse::tests::right_click_reads_only_private_native_clipboard'];block=C.create_unicode_buffer('\0'.join(f'{k}={v}' for k,v in sorted(env.items(),key=lambda x:x[0].upper()))+'\0\0');command=C.create_unicode_buffer(subprocess.list2cmdline(cmd));need(api(k,'CreateProcessW',I,[S,S,P,P,I,U,P,S,C.POINTER(Startup),C.POINTER(Process)])(str(test),command,None,None,False,0x08000400,block,home,C.byref(si),C.byref(pi)));wait=api(k,'WaitForSingleObject',U,[H,U])(pi.process,20000)
  if wait!=0:api(k,'TerminateProcess',I,[H,U])(pi.process,1);raise RuntimeError('private test timed out')
  code=U();need(api(k,'GetExitCodeProcess',I,[H,C.POINTER(U)])(pi.process,C.byref(code)));api(k,'CloseHandle',I,[H])(pi.thread);k.CloseHandle(pi.process);assert code.value==0,f'private test exit {code.value}';print('PASS: owned Windows station; inactive pane silent; active right click delivered Unicode bytes')
if __name__=='__main__':
 if not __debug__:raise SystemExit('assertions required')
 main()
