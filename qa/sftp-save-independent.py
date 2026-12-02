"""QA only. A loopback SSH peer with real temp files and synthetic POSIX ownership on Windows.
No shell, forwarding, OS accounts or live profiles. Exit only after examining the actual disk file.
"""
import argparse, base64, hashlib, io, json, os, re, socket, struct, subprocess, tempfile, threading, time
from pathlib import Path
import paramiko as p
from paramiko.sftp import CMD_INIT,CMD_VERSION
from cryptography.hazmat.primitives import serialization as ser
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
CASES=('control','self-unreadable','success','raced','removed','corrupt','deny-open','deny-mode','unsupported','rejected','lost-ack')
ORIGIN=b'alpha\r\n'; OTHER=b'omega\r\n'; EDIT=('\ufeffтест\r\n'*5000).encode(); TARGET='edit.conf'; BASE=(0o100640,1121,2112)
class State:
    def __init__(self,home,case):
        self.home=home; self.case=case;self.meta={TARGET:BASE};(home/TARGET).write_bytes(ORIGIN);self.logins=self.opens=self.writes=self.renames=self.replaces=self.removes=self.direct=self.setattr=0;self.violations=[];self.live=[];self.stage=None;self.trans=None
    def attrs(self,n):
        if not (self.home/n).exists():return p.SFTP_NO_SUCH_FILE
        a=p.SFTPAttributes();a.st_mode,a.st_uid,a.st_gid=self.meta[n];a.st_size=(self.home/n).stat().st_size;a.st_atime=a.st_mtime=1700000000;return a
    def deny(self,what):self.violations.append(what);return p.SFTP_PERMISSION_DENIED
class H(p.SFTPHandle):
    def __init__(self,s,n,flags,f):super().__init__(flags);self.s=s;self.n=n;self.readfile=f;self.writefile=f
    def stat(self):return self.s.attrs(self.n)
    def write(self,offset,data):
        s=self.s
        if self.n!=s.stage:s.direct+=1;return s.deny('direct write')
        if s.writes==0:
            if s.case=='raced':(s.home/TARGET).write_bytes(OTHER)
            if s.case=='removed':(s.home/TARGET).unlink()
            if s.case=='corrupt':data=bytes([data[0]^1])+data[1:]
        s.writes+=1;return super().write(offset,data)
    def chattr(self,a):
        s=self.s
        if self.n!=s.stage:return s.deny('direct fsetstat')
        if s.case=='deny-mode' and a.st_mode is not None:return p.SFTP_PERMISSION_DENIED
        mode,uid,gid=s.meta[self.n];s.meta[self.n]=((0o100000 | (a.st_mode&0o7777)) if a.st_mode is not None else mode,a.st_uid if a.st_uid is not None else uid,a.st_gid if a.st_gid is not None else gid);s.setattr+=1;return p.SFTP_OK
class FS(p.SFTPServerInterface):
    def __init__(self,server,state):super().__init__(server);self.s=state
    def name(self,path):
        if path=='/'+TARGET:return TARGET
        if re.fullmatch(r'/\.portico-[a-zA-Z0-9-]+\.part',path):return path[1:]
        return None
    def lstat(self,path):
        n=self.name(path);return self.s.attrs(n) if n else self.s.deny('unexpected lstat path')
    stat=lstat
    def open(self,path,flags,attrs):
        s=self.s;n=self.name(path)
        if n is None:return s.deny('invalid stage or original path')
        if n==TARGET:
            if flags not in (os.O_RDONLY,os.O_RDWR):return s.deny('destructive open')
            if flags==os.O_RDWR and s.case=='deny-open':return p.SFTP_PERMISSION_DENIED
            if not (s.home/n).exists():return p.SFTP_NO_SUCH_FILE
        else:
            if flags!=os.O_CREAT|os.O_EXCL|os.O_RDWR or attrs.st_mode!=0o600 or s.opens:return s.deny('stage not private and exclusive')
            s.opens+=1;s.stage=n;s.meta[n]=(0o100600,1001,1002)
        fd=os.open(s.home/n,flags|getattr(os,'O_BINARY',0),0o600);return H(s,n,flags,os.fdopen(fd,'rb' if flags==os.O_RDONLY else 'r+b',buffering=0))
    def remove(self,path):
        s=self.s;n=self.name(path)
        if not n or n!=s.stage:return s.deny('unlink outside stage')
        if not (s.home/n).is_file():return p.SFTP_NO_SUCH_FILE
        (s.home/n).unlink();s.removes+=1;return p.SFTP_OK
    def posix_rename(self,old,new):
        s=self.s;s.renames+=1;n=self.name(old)
        if not n or n!=s.stage or new!='/'+TARGET:return s.deny('unexpected rename')
        if s.case=='rejected':return p.SFTP_OP_UNSUPPORTED
        os.replace(s.home/n,s.home/TARGET);s.meta[TARGET]=s.meta.pop(n);s.replaces+=1
        if s.case=='lost-ack':s.trans.sock.close()
        return p.SFTP_OK
class V(p.SFTPServer):
    def _send_server_version(self):
        typ,data=self._read_packet();assert typ==CMD_INIT;version,=struct.unpack('>I',data);assert version==3;m=p.Message();m.add_int(3)
        if self.server.s.case!='unsupported':m.add_string('posix-rename@openssh.com');m.add_string('1')
        self._send_packet(CMD_VERSION,m);return 3
class Auth(p.ServerInterface):
    def __init__(self,state):self.s=state
    def get_allowed_auths(self,u):return 'password'
    def check_auth_password(self,u,pw):
        if (u,pw)!=('qa-save','ephemeral-loopback-only'):return p.AUTH_FAILED
        self.s.logins+=1;return p.AUTH_SUCCESSFUL
    def check_channel_request(self,kind,id):return p.OPEN_SUCCEEDED if kind=='session' else p.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

def run(home,probe,case):
    home.mkdir();s=State(home,case);errors=[];stop=threading.Event()
    private=Ed25519PrivateKey.generate().private_bytes(ser.Encoding.PEM,ser.PrivateFormat.OpenSSH,ser.NoEncryption());key=p.Ed25519Key(file_obj=io.StringIO(private.decode()));fp='SHA256:'+base64.b64encode(hashlib.sha256(key.asbytes()).digest()).decode().rstrip('=')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1',0));sock.listen(2);sock.settimeout(.2)
        def serve():
            while not stop.is_set():
                try:c,_=sock.accept()
                except socket.timeout:continue
                except OSError:return
                tr=p.Transport(c);s.live.append(tr);s.trans=tr;tr.add_server_key(key);tr.set_subsystem_handler('sftp',V,FS,state=s)
                try:tr.start_server(server=Auth(s));
                except (EOFError,p.SSHException):pass
                except Exception as e:errors.append(type(e).__name__)
        bg=threading.Thread(target=serve,daemon=True);bg.start()
        try:
            env={k:v for k,v in os.environ.items() if k.upper() in ('SYSTEMROOT','WINDIR','SYSTEMDRIVE','COMSPEC')};env.update(HOME=str(home),USERPROFILE=str(home),APPDATA=str(home),LOCALAPPDATA=str(home),TEMP=str(home),TMP=str(home));r=subprocess.run([probe,str(sock.getsockname()[1]),fp,case],cwd=home,env=env,capture_output=True,timeout=45);assert r.returncode==0 and r.stdout.strip()==('PASS '+case).encode(),(case,s.violations,r.stderr.decode(errors='replace')[-1000:]);assert not errors
        finally:
            stop.set();bg.join(1)
            for tr in s.live:tr.close()
    assert s.direct==0 and not s.violations and s.logins==1
    target=home/TARGET;want=EDIT if case in ('success','lost-ack') else OTHER if case=='raced' else ORIGIN
    assert sorted(x.name for x in home.iterdir())==([] if case=='removed' else [TARGET]);assert case=='removed' or target.read_bytes()==want
    assert s.meta[TARGET]==BASE and s.replaces==int(case in ('success','lost-ack')); assert s.renames==int(case in ('success','rejected','lost-ack'));assert s.opens==int(case not in ('unsupported','deny-open','self-unreadable','control'));assert s.removes==s.opens-s.replaces
    return {'case':case,'logins':s.logins,'direct_writes':s.direct,'stage_opens':s.opens,'stage_writes':s.writes,'stage_removes':s.removes,'posix_rename_requests':s.renames,'disk_replacements':s.replaces,'final_bytes_verified':case!='removed','deletion_verified':case=='removed'}
if __name__=='__main__':
    parser=argparse.ArgumentParser();parser.add_argument('--probe',type=Path,required=True);parser.add_argument('--work',type=Path,required=True);parser.add_argument('--report',type=Path,required=True);args=parser.parse_args();assert __debug__ and not args.report.exists();rows=[]
    with tempfile.TemporaryDirectory(prefix='portico-fs-',dir=args.work) as temp:
        for case in CASES:rows.append(run(Path(temp)/case,args.probe.resolve(),case))
    args.report.write_text(json.dumps({'probe_sha256':hashlib.sha256(args.probe.read_bytes()).hexdigest(),'peer':'Paramiko '+p.__version__,'checks':rows},indent=2),encoding='utf8');print('PASS',len(rows))
