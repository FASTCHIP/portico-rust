"""Package the Windows preview *that passed native UI checks*. Run on Windows only.
Pull upstream notices omitted from a crate archive only by pre-audited commit/blob hash.
No test peers, profiles, credentials, compiler, Electron or Node are staged.
"""
import argparse,functools,hashlib,importlib.util,io,json,os,re,struct,subprocess,sys,tarfile,tempfile,tomllib,zipfile
from pathlib import Path,PurePosixPath
from urllib.parse import urlparse
from urllib.request import build_opener,ProxyHandler,Request
from concurrent.futures import ThreadPoolExecutor
from threading import Lock
ROOT=Path(__file__).resolve().parents[1]
NAME=re.compile(r'^(licen[cs]es?|notices?|copying|unlicense|copyright|ofl|ufl)(?:$|[-._])',re.I)
sha=lambda b:hashlib.sha256(b).hexdigest()

def valid_notice(p):
 return bool(NAME.match(p.name) or p.name in {'emoji-icon-font-mit-license.txt','Hack-Regular.txt'}) and p.suffix.lower() not in {'.rs','.py','.c','.h','.html.erb','.rtf','.png','.pdf'}

def import_table(exe):
    p=exe;u16=lambda o:struct.unpack_from('<H',p,o)[0];u32=lambda o:struct.unpack_from('<I',p,o)[0];pe=u32(0x3c);assert p[:2]==b'MZ' and p[pe:pe+4]==b'PE\0\0' and u16(pe+4)==0x8664 and not u16(pe+22)&0x2000
    op=pe+24;assert u16(op)==0x20b and u16(op+68)==2,'expected x64 windows GUI PE';s=op+u16(pe+20);sections=[]
    for i in range(u16(pe+6)):
        h=s+i*40;vsz,va,rsz,raw=struct.unpack_from('<IIII',p,h+8);sections.append((va,rsz,raw))
    def off(rva):
        for va,sz,raw in sections:
            if va<=rva<va+sz:return raw+rva-va
        raise ValueError('PE directory outside file-backed sections')
    result=set();dd=op+112
    for index,stride,field in [(1,20,12),(13,32,4)]:
        loc,size=struct.unpack_from('<II',p,dd+8*index)
        if not loc:continue
        base=off(loc)
        for i in range(min(size//stride+1,1024)):
            row=base+i*stride;first=u32(row);v=u32(row+field)
            if not v:break
            if index==13 and first&1==0:raise ValueError('unsupported PE delay import addressing')
            at=off(v);end=p.index(b'\0',at,at+255);name=p[at:end].decode('ascii');assert Path(name).name==name;result.add(name.lower())
    assert result and 'kernel32.dll' in result;return sorted(result)

def pkg_rows(args):
    cmd=[sys.executable,str(args.runner),'cargo','tree','--offline','--locked','-p','portico-app','--target','x86_64-pc-windows-msvc','--edges','normal,build','--prefix','none','--format','{p}'];v=subprocess.run(cmd,cwd=ROOT,capture_output=True,encoding='utf-8',errors='replace',timeout=120,check=True);rows=set()
    for line in v.stdout.splitlines():
        m=re.match(r'^(\S+) v(\S+)',line);assert m,repr(line);n,ver=m.groups()
        if not n.startswith('portico-'):rows.add((n,ver))
    assert rows
    locks={(q['name'],q['version']):q['checksum'] for q in tomllib.loads((ROOT/'Cargo.lock').read_text('utf-8'))['package'] if 'checksum'in q}
    # Path source IDs retain the upstream crate bytes. Verify all local files, not just metadata.
    import runpy
    source=runpy.run_path(str(ROOT/'tools/prepare-rdp-deps.py'))
    source['restore'](args.cargo_home,ROOT/'.cargo-vendor',True,False)
    for name,(ver,digest,_) in source['LOCK'].items():
        assert (name,ver) in rows and (name,ver) not in locks
        locks[name,ver]=digest
    return rows,locks

def bundled_font_notices(members):
    root=ROOT/'crates/portico-desktop/assets/fonts'; font=root/'Cantarell-VF.otf'
    expected='9e144c48e9d9acb43ebd5085001b83e6b6843e60e1dff3ddcb702fe40c7bd4e4'
    if sha(font.read_bytes())!=expected:raise ValueError('Embedded Cantarell asset changed; review its notices')
    for name in ('LICENSE-OFL-1.1.txt','SOURCE.md'):
        members['notices/Cantarell/'+name]=(root/name).read_bytes()
    return {'name':'Cantarell','version':'0.311','license':'OFL-1.1','copyright':'Copyright 2019 The Cantarell Project Authors','font_sha256':expected,'notice':'notices/Cantarell/LICENSE-OFL-1.1.txt','source':'notices/Cantarell/SOURCE.md'}

def cached_notice(cache_dir, blob, fetch):
    """Publish verified bytes without replacing a file another reader may have open."""
    if not re.fullmatch(r'[a-f0-9]{40}', blob):
        raise ValueError('invalid notice blob ID')
    target = cache_dir / (blob + '.txt')

    def checked(data):
        if not data or hashlib.sha1(f'blob {len(data)}\0'.encode() + data).hexdigest() != blob:
            raise ValueError(f'notice does not match pinned Git blob {blob}')
        return data

    try:
        return checked(target.read_bytes())
    except FileNotFoundError:
        pass
    data = checked(fetch())
    with tempfile.TemporaryDirectory(dir=cache_dir) as work:
        stage = Path(work) / 'notice'
        stage.write_bytes(data)
        try:
            if os.name == 'nt':
                stage.rename(target)  # Windows rename never overwrites an existing target.
            else:
                os.link(stage, target)  # Atomic no-replace on the same filesystem.
        except FileExistsError:
            return checked(target.read_bytes())
    return data

def original_notices(args,rows,locks,members):
    pins=json.loads((ROOT/'qa/windows-notice-sources.json').read_text('utf-8')); cache_dir=args.cache;cache_dir.mkdir(parents=True,exist_ok=True)
    # Different upstream URLs can point to the same Git blob. Serialize the fetch
    # by its content ID while letting unrelated notices download in parallel.
    guards = {item['git_blob']: Lock() for revs in pins.values() for files in revs.values() for item in files.values()}
    @functools.lru_cache(maxsize=256)
    def upstream(repo,revision,name,blob):
        assert re.fullmatch(r'[\w.-]+/[\w.-]+',repo) and re.fullmatch(r'[a-f0-9]{40}',revision) and re.fullmatch(r'[a-f0-9]{40}',blob) and '/' not in name
        src='https://raw.githubusercontent.com/'+repo+'/'+revision+'/'+name
        def fetch():
            net=build_opener(ProxyHandler({}));with_timeout=net.open(Request(src,headers={'User-Agent':'Portico pinned source notices'}),timeout=14)
            with with_timeout:return with_timeout.read(1024*1024)
        with guards[blob]:
            return src, cached_notice(cache_dir, blob, fetch)
    def one(spec):
        name,ver=spec;prefix=f'{name}-{ver}';candidates=sorted((args.cargo_home/'registry/cache').glob('*/'+prefix+'.crate'))
        fallback=ROOT/'.cargo-vendor/archives'/(prefix+'.crate')
        if not candidates and fallback.is_file():candidates=[fallback]
        assert candidates,('missing original archive',prefix);crate=candidates[0].read_bytes();assert sha(crate)==locks[spec],prefix
        found={};notes=[];metadata={};has_root=False
        with tarfile.open(fileobj=io.BytesIO(crate),mode='r:gz') as archive:
            def selected_file(path):return archive.extractfile(archive.getmember(prefix+'/'+path)).read()
            pkg=tomllib.loads(selected_file('Cargo.toml').decode('utf-8-sig'))['package'];source=pkg.get('repository','');lic=pkg.get('license',pkg.get('license-file',''));assert lic
            try:rev=json.loads(selected_file('.cargo_vcs_info.json')).get('git',{}).get('sha1')
            except KeyError:rev=None
            for member in archive:
                if not member.isfile() or not member.name.startswith(prefix+'/'):continue
                sub=PurePosixPath(member.name.removeprefix(prefix+'/'));assert '..' not in sub.parts and not sub.is_absolute()
                if not(valid_notice(sub) or str(sub)==pkg.get('license-file')):continue
                b=archive.extractfile(member).read();assert b and len(b)<4*1024*1024
                path='notices/'+prefix+'/'+str(sub);found[path]=b;notes.append({'file':path,'sha256':sha(b),'source':'crate:'+str(sub)});has_root=has_root or len(sub.parts)==1
        if not has_root:
            info=urlparse(source);assert info.hostname=='github.com',source;repo='/'.join(info.path.strip('/').split('/')[:2]).removesuffix('.git');pinned=pins.get(repo,{}).get(rev);assert pinned,(prefix,repo,rev,'missing audited notice location')
            for file,d in pinned.items():
                url,b=upstream(repo,rev,file,d['git_blob']);path='notices/'+prefix+'/upstream/'+file;found[path]=b;notes.append({'file':path,'sha256':sha(b),'source':url,'git_blob':d['git_blob']})
        assert notes;metadata={'name':name,'version':ver,'declared_license':lic,'authors':pkg.get('authors',[]),'repository':source,'revision':rev,'cargo_checksum':locks[spec],'notices':sorted(notes,key=lambda r:r['file'])};return metadata,found
    index=[]
    with ThreadPoolExecutor(max_workers=5) as pool:
        for metadata,files in pool.map(one,sorted(rows)):
            index.append(metadata);assert not set(files).intersection(members);members.update(files)
    return index

def terminal_evidence(local_path, ssh_path, exe_hash):
    # Do not let an old release or a parser-only pass qualify a new terminal ZIP.
    def checked(path):
        assert path and path.is_file(), 'missing terminal window evidence'
        report=json.loads(path.read_text('utf-8'));assert report['status']=='passed' and report['exe_sha256']==exe_hash,'window-tested executable mismatch'
        return report['checks']
    local,remote=checked(local_path),checked(ssh_path)
    for k in ('russian_and_english_terminal_controls','two_columns_actual_geometry','two_rows_same_shell_pids','targeted_keystrokes_delivered_once_to_pane_two','computed_scrollback_two_matches_forward_and_backward','search_isolated_from_neighbour','saving_manual_steps_does_not_run_or_store_plaintext','cancel_sends_nothing_run_sends_each_step_once_to_selected_pid','shrink_requires_confirmation_primary_shell_survives','manual_macro_restores_after_restart','confirmed_deletion_persists_without_replay'):
        assert local.get(k) is True,('missing local terminal gate',k)
    ids=local['four_real_distinct_powershell_pids'];assert set(ids)=={'1','2','3','4'} and len(set(ids.values()))==4 and all(type(v) is int and v>0 for v in ids.values())
    for key,name in [('grid_capture','01-grid.png'),('history_capture','02-history.png')]:
        pic=local[key];assert pic['file']==name and sha((local_path.parent/name).read_bytes())==pic['sha256']
    assert min(local['history_capture'][k] for k in ('active_highlight_pixels','other_highlight_pixels'))>40
    for k in ('cancel_remote_split_adds_no_tcp_or_login','explicit_remote_split_one_new_login_no_background_listing','file_panel_follows_selected_authenticated_connection','reactivation_reuses_listing_and_refreshes_only_owner','orientation_resizes_both_remote_ptys_without_reconnect','manual_macro_reaches_only_second_real_ssh_shell','shrink_closes_only_secondary_ssh_primary_sftp_survives','shutdown_closes_each_owned_shell_once'):
        assert remote.get(k) is True,('missing SSH split gate',k)

RDP_GATES=('first_trust_cancel','exact_leaf','nla_login','rendered_changed_pixels','keyboard_peer','pointer_peer','wheel_peer','focus_isolation','close_reconnect','wrong_password','same_key_renewal_refused','one_time_login_unsaved','native_focus_release','scaled_canvas_after_resize')

def rdp_evidence(path,exe_hash):
    assert path and path.is_file(),'missing RDP real-window evidence'
    data=json.loads(path.read_text('utf-8'));assert data.get('status')=='passed' and data.get('exe_sha256')==exe_hash,'RDP evidence belongs to a different or failed executable'
    assert data.get('mode')=='gui' and data.get('checks')
    checks=data['checks'];flags=data.get('verified_gates',{});assert all(flags.get(k) is True and k in checks for k in RDP_GATES),'incomplete RDP window acceptance'
    initial,renewed=checks['initial_leaf_probe'],checks['renewed_leaf_probe']
    assert all(re.fullmatch(r'SHA256:[a-f0-9]{64}',p['der']) for p in (initial,renewed))
    assert initial['der']==checks['exact_leaf']['visible_der_sha256'] and renewed['der']!=initial['der']
    assert re.fullmatch(r'[a-f0-9]{64}',initial['spki_sha256']) and initial['spki_sha256']==renewed['spki_sha256']
    for key in ('first_trust_cancel','trusted_no_password_prompt_control','same_key_renewal_refused'):
        q=checks[key];assert q['login_callbacks']==[] and (q['peer_accepts'],q['peer_closed'],q['peer_ready'])==(1,1,0)
    q=checks['wrong_password'];assert 'QA_LOGIN 1' not in q['login_callbacks'] and q['peer_ready']==0 and q['peer_closed']==1
    for q in (checks['nla_login'],checks['close_reconnect']['new_connection'],checks['one_time_login_unsaved']):
        assert q['login_callbacks']==['QA_LOGIN 1'] and q['peer_ready']==1 and q['peer_accepts']==1
    assert checks['close_reconnect']['first_socket_closed'] and checks['one_time_login_unsaved']['persisted'] is False
    assert checks['keyboard_peer']==['QA_SCANCODE 30 0','QA_SCANCODE 30 32768'] and len(checks['wheel_peer'])==2
    assert checks['focus_isolation']['held_on_opening_settings']==['QA_SCANCODE 46 0','QA_SCANCODE 46 32768'] and checks['focus_isolation']['background_keys']==0
    native=checks['native_focus_release'];first,second=native['primary'],native['second']
    assert first['pid']!=second['pid'] and first['hwnd']!=second['hwnd'] and second['isolated_unseeded_store'] is True
    assert native['foreground_sequence']==[first['hwnd'],second['hwnd'],first['hwnd']] and native['cursor_stayed_over_primary'] is True and native['canvas_focused_before_and_after'] is True
    kd,md=native['edges_before_switch'];assert kd=='QA_SCANCODE 32 0' and re.fullmatch(r'QA_MOUSE 36864 [0-9]+ [0-9]+',md)
    ku,mu='QA_SCANCODE 32 32768',md.replace(' 36864 ', ' 4096 ',1)
    assert sorted(native['edges_after_switch'])==sorted([ku,mu]) and native['foreground_restored_control']==[kd,ku,md,mu]
    scale=checks['scaled_canvas_after_resize'];assert scale['remote_geometry_px']==[1024,768] and scale['dpi_unchanged']>0
    for gate in (native,scale):assert gate['same_socket']=={'peer_accepts':1,'peer_ready':1,'peer_closed':0,'login_callbacks':['QA_LOGIN 1']}
    sized={}
    for key,n in (('large_fit','07-large-fit.png'),('large_capped','08-large-dont-upscale.png'),('large_fit_restored','09-large-fit-restored.png'),('small_fit','10-small-fit.png'),('small_capped','11-small-dont-upscale.png'),('fresh_peer_update','12-small-post-resize-peer-update.png')):
        f=scale[key];sized[key]=f['canvas_uia_px'][2:];assert f['remote_size']==[1024,768] and len(f['samples'])==48 and 43<=f['matching_pixels']<=48
        assert f['file']==n and sha((path.parent/n).read_bytes())==f['sha256'],('RDP resize capture mismatch',n)
    assert sized['large_fit']==sized['large_fit_restored'] and sized['small_fit']==sized['small_capped']==sized['fresh_peer_update']
    assert all(abs(n-real)<=1 and small<real<big for n,real,small,big in zip(sized['large_capped'],[1024,768],sized['small_fit'],sized['large_fit'],strict=True))
    assert scale['fresh_peer_update']['samples']!=scale['small_capped']['samples']
    click=scale['control_click'];tx,ty=click['expected_remote_px'];assert [tx,ty]==[1015,758] and len(click['peer_callbacks'])==3
    for expected,edge in zip((2048,36864,4096),click['peer_callbacks'],strict=True):
        match=re.fullmatch(r'QA_MOUSE ([0-9]+) ([0-9]+) ([0-9]+)',edge);assert match
        flags,x,y=map(int,match.groups());assert flags==expected and abs(x-tx)<=4 and abs(y-ty)<=4
    frames=checks['rendered_changed_pixels'];assert len(frames)==3 and all(f['remote_size']==[1024,768] and 43<=f['matching_pixels']<=48 for f in frames)
    assert frames[0]['samples']!=frames[1]['samples']!=frames[2]['samples'] and frames[0]['samples']!=frames[2]['samples']
    captures=[checks['exact_leaf']['capture'],*frames,checks['close_reconnect']['frame'],checks['same_key_renewal_refused']['capture']]
    for n,item in zip(('01-first-trust.png','02-initial-frame.png','03-vertical-wheel.png','04-horizontal-wheel.png','05-reconnected.png','06-renewal-refused.png'),captures,strict=True):
        assert item['file']==n and sha((path.parent/n).read_bytes())==item['sha256'],('RDP capture mismatch',n)

SHA256=re.compile(r'[a-f0-9]{64}\Z')
APPEARANCE_LOCALES=('en','ru')
APPEARANCE_WEIGHTS=('light','regular','bold')
APPEARANCE_SAMPLES=(*[f'{loc}-{weight}' for loc in APPEARANCE_LOCALES for weight in APPEARANCE_WEIGHTS],'scale-80','scale-150')
INTERACTIVE_MODES=('trust_declined','success','cancel_round_two','wrong_round_two','zero_then_empty','empty_prompt')
INTERACTIVE_SUCCESS=('success','zero_then_empty')
INTERACTIVE_SERVICES=('pty','shell','sftp','list')
EVENT_FIELDS={'connection','kind','method','round','fields','echo','empty_label','count','matches','empty_count','valid'}
CANTARELL_SHA='9e144c48e9d9acb43ebd5085001b83e6b6843e60e1dff3ddcb702fe40c7bd4e4'
FONT_DIR=ROOT/'crates/portico-desktop/assets/fonts'

def _int(value):
    return type(value) is int

def _bound_report(path,exe_hash,label):
    # Bind by recorded content and SHA, never by the old target path: the accepted
    # program is the copy extracted from the new ZIP, with exactly this hash.
    assert isinstance(exe_hash,str) and SHA256.fullmatch(exe_hash),'expected EXE SHA-256 is malformed'
    assert path is not None,('missing --'+label+'-ui evidence path')
    report=Path(path);assert report.is_file(),('missing '+label+' evidence',str(report))
    data=json.loads(report.read_text('utf-8'));assert isinstance(data,dict),label+' evidence is not a JSON object'
    assert data.get('status')=='passed',label+' evidence is not a passed run'
    assert data.get('exe_sha256')==exe_hash,label+' evidence belongs to a different or unrecorded executable'
    return report,data

@functools.lru_cache(maxsize=1)
def _pixel_tools():
    spec=importlib.util.spec_from_file_location('portico_appearance_pixels',ROOT/'qa/fixture/appearance_pixels.py')
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
    from PIL import Image,ImageChops
    return module.label_ink,Image,ImageChops

def _measure(file):
    label_ink,Image,_=_pixel_tools()
    with Image.open(file) as image:
        return label_ink(image.convert('RGB'),(0,0,0),(50,150,90))

def _measurement_matches(recorded,measured):
    return all(recorded.get(k)==measured[k] for k in ('width','height','bounds')) and abs(recorded.get('ink',-1)-measured['ink'])<=0.002

def appearance_evidence(path,exe_hash):
    """Re-derive the r5 appearance gates from the run contents, not from a passed flag."""
    report,data=_bound_report(path,exe_hash,'appearance')
    samples=data.get('samples');assert isinstance(samples,dict) and set(samples)==set(APPEARANCE_SAMPLES),'appearance samples are incomplete'
    for name in APPEARANCE_SAMPLES:
        s=samples[name];assert isinstance(s,dict) and {'width','height','ink','bounds'}<=set(s),('malformed appearance sample',name)
        assert _int(s['width']) and _int(s['height']) and s['width']>0 and s['height']>0,('appearance sample size',name)
        assert type(s['ink']) in (int,float) and not isinstance(s['ink'],bool) and s['ink']>0,('appearance sample ink',name)
        b=s['bounds'];assert isinstance(b,list) and len(b)==4 and all(_int(v) for v in b),('appearance sample bounds',name)
        assert 0<=b[0]<b[2] and 0<=b[1]<b[3] and (s['width'],s['height'])==(b[2]-b[0],b[3]-b[1]),('appearance sample geometry',name)
    for loc in APPEARANCE_LOCALES:
        rows=[samples[f'{loc}-{weight}'] for weight in APPEARANCE_WEIGHTS]
        assert rows[0]['ink']<rows[1]['ink']<rows[2]['ink'],('font weight ink is not distinct',loc)
        assert rows[0]['width']<rows[1]['width']<rows[2]['width'],('font weight width is not distinct',loc)
        assert max(r['height'] for r in rows)-min(r['height'] for r in rows)<=2,('font size changed with the weight',loc)
    for weight in APPEARANCE_WEIGHTS:
        assert samples[f'ru-{weight}']['width']>samples[f'en-{weight}']['width'],('locale glyph coverage missing',weight)
    base,small,large=(samples['ru-bold'],samples['scale-80'],samples['scale-150'])
    assert small['height']<base['height']<large['height'],'UI scale does not resize text'
    assert 0.74<=small['width']/base['width']<=0.86 and 1.40<=large['width']/base['width']<=1.60,'UI scale is not the saved 80 or 150 percent'
    restart=data.get('restart');assert isinstance(restart,dict) and _int(restart.get('width')) and _int(restart.get('height')) and restart['height']==large['height'],'restart did not preserve the saved zoom'
    assert abs(restart['width']-large['width'])<=4 and abs(restart['ink']-large['ink'])<=large['ink']*0.05+0.5,'restart measurement disagrees with the live zoom'
    assert data.get('one_live_ssh_login') is True,'appearance run disturbed the single live SSH login'
    assert data.get('client_px_after_resize')==[650,420],'appearance run lacks the small-window geometry'
    focus=data.get('keyboard_focus');assert isinstance(focus,dict) and isinstance(focus.get('control'),str) and focus['control'],'keyboard focus control missing'
    assert _int(focus.get('changed_pixels')) and focus['changed_pixels']>=12,'keyboard focus produced no visible change'
    assert data.get('reset_small_window') is True,'the small-window reset was not exercised'
    images=data.get('running_images');assert isinstance(images,list) and len(images)>=2,'appearance run did not use two owned processes'
    pids=[]
    for image in images:
        assert isinstance(image,dict) and _int(image.get('pid')) and image['pid']>0,('invalid owned process record',image)
        assert image.get('sha256')==exe_hash,('appearance process is not the packaged executable',image.get('pid'))
        assert isinstance(image.get('image'),str) and image['image'].replace('\\','/').rsplit('/',1)[-1].lower()=='portico.exe',('appearance process image name',image.get('image'))
        pids.append(image['pid'])
    assert len(set(pids))==len(pids)==2,'appearance and restart did not run in distinct processes'
    for name in APPEARANCE_SAMPLES:
        file=report.parent/f'{name}.png';assert file.is_file(),('missing appearance capture',name)
        assert _measurement_matches(samples[name],_measure(file)),('appearance capture disagrees with its sample',name)
    restart_file=report.parent/'after-restart.png';assert restart_file.is_file(),'missing restart capture'
    assert _measurement_matches(restart,_measure(restart_file)),'restart capture disagrees with the reported measurement'
    _,Image,ImageChops=_pixel_tools()
    theme=report.parent/'black-green-ru-150.png';assert theme.is_file(),'missing black-green capture'
    with Image.open(theme) as image:
        rgb=image.convert('RGB');assert rgb.width>=640 and rgb.height>=480,'black-green capture is too small';raw=rgb.tobytes()
    dark=green=0
    for i in range(0,len(raw),3):
        r,g,b=raw[i],raw[i+1],raw[i+2];dark+=max(r,g,b)<16;green+=g>=60 and g>r+8 and g>b+8
    assert dark*2>=len(raw)//3 and green>=1000,'black-green theme is not visible in its capture'
    before=report.parent/'button-before-focus.png';after=report.parent/'button-keyboard-focus.png'
    assert before.is_file() and after.is_file(),'missing keyboard focus captures'
    with Image.open(before) as b0,Image.open(after) as a0:
        assert b0.size==a0.size,'focus captures have different geometry'
        diff=ImageChops.difference(b0.convert('RGB'),a0.convert('RGB')).tobytes()
    changed=sum(max(diff[i],diff[i+1],diff[i+2])>=8 for i in range(0,len(diff),3))
    assert changed==focus['changed_pixels'] and changed>=12,'focus captures disagree with the reported change'
    return {'appearance_report_passed':True,'appearance_exe_sha256_bound':True,'appearance_two_owned_processes':True,
            'appearance_both_locales_three_weights':True,'appearance_weight_monotonic':True,'appearance_locale_glyphs_differ':True,
            'appearance_zoom_80_100_150':True,'appearance_restart_keeps_zoom':True,'appearance_live_ssh_login_kept':True,
            'appearance_focus_visible':True,'appearance_reset_small_window':True,'appearance_captures_match_samples':True,
            'appearance_theme_black_green':True}

def _event(event):
    return (event['kind'],*(event[key] for key in ('method','round','fields','echo','empty_label','count','matches','empty_count','valid') if key in event))

def _expected_login(mode):
    if mode=='success':
        return [('connect',),('method','keyboard-interactive'),('request',1,1,False),('answer',1,1,True),('request',2,1,True),('answer',2,1,True),('accept',),('close',)]
    if mode=='cancel_round_two':
        return [('connect',),('method','keyboard-interactive'),('request',1,1,False),('answer',1,1,True),('request',2,1,True),('close',)]
    if mode=='wrong_round_two':
        return [('connect',),('method','keyboard-interactive'),('request',1,1,False),('answer',1,1,True),('request',2,1,True),('answer',2,1,False),('reject',),('close',)]
    if mode=='zero_then_empty':
        return [('connect',),('method','keyboard-interactive'),('request',1,0),('answer',1,0,True,0),('request',2,1,True),('answer',2,1,True,1),('accept',),('close',)]
    if mode=='empty_prompt':
        return [('connect',),('method','keyboard-interactive'),('request',1,1,False,True),('close',)]
    raise AssertionError(('unknown interactive case',mode))

def _check_wire(mode,wire):
    assert isinstance(wire,dict) and _int(wire.get('connections')),('interactive wire count missing',mode)
    events=wire.get('events');assert isinstance(events,list) and events,('interactive wire trace missing',mode)
    for event in events:
        assert isinstance(event,dict) and set(event)<=EVENT_FIELDS and isinstance(event.get('kind'),str) and _int(event.get('connection')),('invalid peer event',mode,event)
    probe=[event for event in events if event['connection']==1]
    if mode=='trust_declined':
        assert wire['connections']==1 and [_event(event) for event in events]==[('connect',),('close',)],'declined trust opened another connection'
        return
    assert wire['connections']==2 and {event['connection'] for event in events}=={1,2},'unexpected extra or missing SSH connection'
    assert [_event(event) for event in probe]==[('connect',),('close',)],'trust probe had unexpected wire events'
    login=[event for event in events if event['connection']==2]
    auth=[_event(event) for event in login if event['kind'] not in INTERACTIVE_SERVICES]
    assert auth==_expected_login(mode),('unexpected authentication wire history',mode)
    kinds=[event['kind'] for event in login]
    if mode in INTERACTIVE_SUCCESS:
        assert all(kinds.count(kind)==1 for kind in INTERACTIVE_SERVICES),'PTY, shell or SFTP was not opened once'
        assert kinds.index('accept')<kinds.index('pty')<kinds.index('shell') and kinds.index('accept')<kinds.index('sftp')<kinds.index('list'),'services were not opened on the authenticated session'
        assert kinds.count('close')==1 and kinds[-1]=='close','authenticated session did not close exactly once'
        assert len([event for event in login if event['kind']=='pty' and event.get('valid') is True])==1,'PTY was not authenticated'
    else:
        assert not set(kinds).intersection(INTERACTIVE_SERVICES),'service opened without a successful login'

def _check_zero_round(case):
    snaps=case.get('before_send_wire');assert isinstance(snaps,list) and len(snaps)==2,'zero-field rounds lack pre-send peer snapshots'
    first,second=snaps
    for snap in snaps:
        assert isinstance(snap,dict) and _int(snap.get('connections')) and isinstance(snap.get('events'),list),'invalid pre-send snapshot'
        for event in snap['events']:
            assert isinstance(event,dict) and set(event)<=EVENT_FIELDS and isinstance(event.get('kind'),str),'invalid pre-send peer event'
    assert first['connections']==2 and not [event for event in first['events'] if event['kind']=='answer'],'zero-field request was answered without an explicit send'
    last=first['events'][-1];assert last.get('kind')=='request' and last.get('round')==1 and last.get('fields')==0,'zero-field request itself is wrong'
    answers=[event for event in second['events'] if event['kind']=='answer']
    assert len(answers)==1 and _event(answers[0])==('answer',1,0,True,0),'zero-field answer is not an empty answer to zero questions'
    assert any(event['kind']=='request' and event.get('round')==2 for event in second['events']),'second round did not follow the empty answer'

def interactive_evidence(path,exe_hash):
    """Replay the peer-side SSH wire history; a passed flag alone never qualifies r5."""
    _,data=_bound_report(path,exe_hash,'interactive')
    checks=data.get('checks');assert isinstance(checks,dict) and set(checks)==set(INTERACTIVE_MODES),'interactive cases are incomplete'
    gates={'interactive_report_passed':True,'interactive_exe_sha256_bound':True,'interactive_all_six_cases':True,
           'interactive_single_click_never_connects':True,'interactive_trust_probe_cancelled_cleanly':True}
    for mode in INTERACTIVE_MODES:
        case=checks[mode];assert isinstance(case,dict),('malformed interactive case',mode)
        assert case.get('profile_single_click_connections')==0,('profile selection opened a connection',mode)
        _check_wire(mode,case.get('wire'))
        gates['interactive_'+mode]=True
    _check_zero_round(checks['zero_then_empty']);gates['interactive_zero_round_not_auto_answered']=True
    return gates

def cantarell_evidence(index,members,manifest):
    """The r5 archive must carry the reviewed embedded font notice, not just its metadata."""
    fonts=index.get('embedded_fonts') if isinstance(index,dict) else None
    assert isinstance(fonts,list) and len(fonts)==1,('embedded font index missing',)
    font=fonts[0];assert isinstance(font,dict),('malformed embedded font entry',)
    assert (font.get('name'),font.get('version'),font.get('license'))==('Cantarell','0.311','OFL-1.1'),'Cantarell notice metadata changed'
    assert font.get('font_sha256')==CANTARELL_SHA and sha((FONT_DIR/'Cantarell-VF.otf').read_bytes())==CANTARELL_SHA,'embedded Cantarell font is not the reviewed asset'
    notice,source=font.get('notice'),font.get('source')
    assert (notice,source)==('notices/Cantarell/LICENSE-OFL-1.1.txt','notices/Cantarell/SOURCE.md'),('Cantarell notice paths changed',notice,source)
    assert members.get(notice)==(FONT_DIR/'LICENSE-OFL-1.1.txt').read_bytes(),'Cantarell license text is not the reviewed text'
    assert members.get(source)==(FONT_DIR/'SOURCE.md').read_bytes(),'Cantarell source notice is not the reviewed text'
    text=members[notice].decode('utf-8');assert 'SIL Open Font License' in text and 'Version 1.1' in text,'Cantarell notice does not carry OFL-1.1'
    lines=manifest.decode('utf-8').splitlines()
    for name in (notice,source):
        assert any(line.endswith('  '+name) and SHA256.fullmatch(line.split('  ',1)[0]) for line in lines),('Cantarell notice missing from FILES.sha256',name)
    return {'cantarell_notice_indexed':True,'cantarell_font_sha256_pinned':True,'cantarell_ofl_text_verified':True,'cantarell_manifest_covered':True}

def release_evidence(revision,args,exe_hash):
    """Select the mandatory window evidence for the declared release line."""
    assert isinstance(revision,str) and re.fullmatch(r'preview-r[1-9][0-9]*',revision),'invalid release revision'
    number=int(revision.removeprefix('preview-r'));gates={}
    if number>=5:assert getattr(args,'appearance_ui',None) and getattr(args,'interactive_ui',None),'preview-r5 requires --appearance-ui and --interactive-ui'
    if number>=3:terminal_evidence(getattr(args,'terminal_ui',None),getattr(args,'ssh_layout_ui',None),exe_hash);gates['terminal']=True
    if number>=4:rdp_evidence(getattr(args,'rdp_ui',None),exe_hash);gates['rdp']=True
    if number>=5:
        gates['appearance']=appearance_evidence(args.appearance_ui,exe_hash)
        gates['interactive']=interactive_evidence(args.interactive_ui,exe_hash)
    return gates

def main():
    if not __debug__:raise SystemExit('Refusing to package with Python assertions disabled')
    parser=argparse.ArgumentParser();
    for name in ['exe','runner','cargo-home','rust-sysroot','cache','verified-ui','dest']:parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--rdp-ui',type=Path);parser.add_argument('--terminal-ui',type=Path);parser.add_argument('--ssh-layout-ui',type=Path)
    parser.add_argument('--appearance-ui',type=Path);parser.add_argument('--interactive-ui',type=Path)
    a=parser.parse_args();assert sys.platform=='win32' and not a.dest.exists() and a.dest.suffix=='.zip';a.dest.parent.mkdir(parents=True,exist_ok=True)
    app=a.exe.read_bytes();ui=json.loads(a.verified_ui.read_text('utf-8'));assert ui['status']=='passed' and ui['exe_sha256']==sha(app),'not the window-tested executable'
    assert ui['checks']['visible_pin_before_login'] and ui['checks']['ssh_and_sftp_same_session']=={'auth_count':1,'all_one_connection':True} and ui['checks']['settings_after_process_restart'];dlls=import_table(app)
    special=[d for d in dlls if any(x in d for x in ('vcruntime','msvcp','freerdp','libssl','libcrypto','node.','electron','ssl-','crypto-','winpr','ironrdp.'))];assert not special,('unsatisfied/private imports',special)
    win=Path(os.environ['SystemRoot']);unresolved=[d for d in dlls if not d.startswith(('api-ms-win-','ext-ms-win-')) and not (win/'System32'/d).is_file()];assert not unresolved,unresolved
    package=tomllib.loads((ROOT/'Cargo.toml').read_text('utf-8'))['workspace']['package'];ver=package['version'];rev=(ROOT/'PREVIEW_BUILD').read_text('ascii').strip()
    assert re.fullmatch(r'preview-r[1-9][0-9]*',rev) and a.dest.name==f'Portico-Rust-{ver}-win64-{rev}.zip','artifact name disagrees with release identity'
    gates=release_evidence(rev,a,sha(app))
    label=f'Portico Rust {ver} ({rev})'
    assert subprocess.run([str(a.exe),'--version'],cwd=a.exe.parent,env={'SystemRoot':str(win),'PATH':str(win/'System32')},capture_output=True,timeout=8,check=True).stdout.decode().strip()==label
    assert ui['checks']['package_version_matches_native_about']=={'label':label,'revision':rev}
    for key in ('account_edited_from_window','frozen_selected_import_no_secrets_or_trust','metadata_export_existing_file_preserved','repeat_import_no_duplicates_no_connections','window_download_no_overwrite','edited_account_and_import_after_process_restart'):
        assert ui['checks'].get(key) is True,('missing release UI gate',key)
    transfer=ui['checks']['sftp_file_dialog_roundtrip'];assert transfer['bytes']==100003 and len(transfer['sha256'])==64
    m={'portico.exe':app,'LICENSE-Portico.txt':(ROOT/'LICENSE').read_bytes(),'README-ru.md':(ROOT/'docs/windows-preview-readme.md').read_bytes()};rows,locks=pkg_rows(a);packages=original_notices(a,rows,locks,m);rust=a.rust_sysroot/'share/doc/rust';compiler_files=[rust/'COPYRIGHT-library.html',*sorted((rust/'licenses').glob('*.txt'))];assert all(x.is_file() for x in compiler_files)
    for p in compiler_files:m['notices/rust-stdlib/'+p.relative_to(rust).as_posix()]=p.read_bytes()
    m['NOTICE-INDEX.json']=(json.dumps({'project':'Portico Rust','edition':'Windows x64 preview','version':ver,'revision':rev,'build_label':label,'project_license':'MIT; third-party terms are listed separately','package_scope':'Cargo target normal+build closure; not a claim that every build-only dependency is linked','target':'x86_64-pc-windows-msvc','pe_imported_dlls':dlls,'rustc':subprocess.run([str(a.rust_sysroot/'bin/rustc.exe'),'--version'],capture_output=True,check=True,encoding='utf-8').stdout.strip(),'cargo_lock_sha256':sha((ROOT/'Cargo.lock').read_bytes()),'embedded_fonts':[bundled_font_notices(m)],'packages':packages},indent=2,ensure_ascii=False)+'\n').encode()
    m['FILES.sha256']=''.join(sha(b)+'  '+path+'\n' for path,b in sorted(m.items())).encode(); assert sum(n.lower().endswith(('.exe','.dll','.pdb')) for n in m)==1
    if int(rev.removeprefix('preview-r'))>=5:gates['cantarell']=cantarell_evidence(json.loads(m['NOTICE-INDEX.json']),m,m['FILES.sha256'])
    tmp=a.dest.with_name(a.dest.name+'.partial');assert not tmp.exists()
    try:
        with zipfile.ZipFile(tmp,'x',zipfile.ZIP_DEFLATED,compresslevel=7) as z:
            for name,data in sorted(m.items()):
                info=zipfile.ZipInfo(name,date_time=(1980,1,1,0,0,0));info.compress_type=zipfile.ZIP_DEFLATED;info.external_attr=0o644<<16;z.writestr(info,data)
        with zipfile.ZipFile(tmp) as z:assert z.testzip() is None and set(z.namelist())==set(m) and all(z.read(n)==b for n,b in m.items());
        tmp.rename(a.dest)
    finally:tmp.unlink(missing_ok=True)
    print(json.dumps({'zip':str(a.dest),'bytes':a.dest.stat().st_size,'sha256':sha(a.dest.read_bytes()),'exe_sha256':sha(app),'x64_pe_imports':dlls,'cargo_components':len(rows),'members':len(m),'window_evidence':gates},ensure_ascii=False))
if __name__=='__main__':main()
