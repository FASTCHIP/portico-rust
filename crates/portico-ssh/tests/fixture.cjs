'use strict';
// QA only. No account login, OS shell, disk-backed SFTP, system agent or
// external network. A synthetic child runs inside the local fixture's OS PTY.
if (process.argv[2] === '--synthetic-terminal') {
  if (!process.stdin.isTTY || !process.stdout.isTTY) process.exit(2);
  process.stdin.setRawMode(true);
  process.stdin.setEncoding('utf8');
  let pending = '';
  process.stdin.on('data', data => {
    pending += data;
    if (pending.length > 1024) process.exit(3);
    let end;
    while ((end = pending.search(/[\r\n]/)) !== -1) {
      const input = pending.slice(0, end);
      pending = pending.slice(end + 1);
      if (input === 'end-own-test-pty') process.exit(0);
      if (input === 'size') process.stdout.write(`fixture-size:${process.stdout.getWindowSize().join('x')}\r\n`);
      else if (input === 'wait-resize') {
        const deadline = Date.now() + 2000;
        const check = () => {
          const size = process.stdout.getWindowSize().join('x');
          if (size === '132x38' || Date.now() >= deadline) process.stdout.write(`fixture-size:${size}\r\n`);
          else setTimeout(check, 10);
        };
        check();
      }
      else if (input) process.stdout.write(`fixture-echo:${input}\r\n`);
    }
  });
  process.stdout.write('fixture-pty-ready\r\n');
  return;
}
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { fixtureKeyPair } = require('../../../qa/ssh-peer/ed25519.cjs');
const { Server, utils } = require(process.env.PORTICO_QA_SSH2 || 'ssh2');
const nativePty = require(process.env.PORTICO_QA_NODE_PTY || 'node-pty');
const { OPEN_MODE: O, STATUS_CODE: S } = utils.sftp;
const host = fixtureKeyPair();
const user = fixtureKeyPair();
const parsedUser = utils.parseKey(user.public);
const dirs = new Set(['/', '/nested', '/faults', '/cancel']);
const files = new Map([['/nested/seed.bin', Buffer.from([0, 0xff, 1])], ['/faults/read.bin', Buffer.alloc(65536, 0xa5)], ['/faults/big.bin', Buffer.alloc(150001)]]);
const editFixture=process.argv.includes('--text-editor');
let editOpens=0,editCloses=0,editWrites=0,editDelayed,editDenied=false,editReads=0;
// In-memory metadata so owner/mode preservation and renaming can be checked.
const meta=new Map();
for(const p of files.keys())meta.set(p,{mode:0o100600,uid:1000,gid:1000,mtime:1700000000});
for(const p of dirs)meta.set(p,{mode:0o40755,uid:1000,gid:1000,mtime:1700000000});
if(editFixture){files.set('/wait.txt',Buffer.alloc(65536,65));files.set('/edit.conf',Buffer.from('\uFEFFимя=A\r\n'));files.set('/bad.txt',Buffer.from([0xff]));files.set('/nul.txt',Buffer.from('a\0b'));files.set('/huge.txt',Buffer.alloc(262145,65));files.set('/empty.txt',Buffer.alloc(0));files.set('/link.txt',Buffer.from('link'));
  for(const p of files.keys())meta.set(p,{mode:0o100600,uid:1000,gid:1000,mtime:1700000000});
  if(process.argv.includes('--multi-editor')){files.set('/other.yaml',Buffer.from('enabled: true\n'));meta.set('/other.yaml',{mode:0o100640,uid:1000,gid:1000,mtime:1700000000});}
  if(process.argv.includes('--native-editor'))files.set('/edit.conf',Buffer.from('\uFEFF#!/bin/sh\r\n# demo\r\ncount=42\r\n'));
  meta.set('/edit.conf',{mode:0o100640,uid:1000,gid:1000,mtime:1700000000});}
// The VERSION payload ssh2 sends carries no extensions. Advertise the one this
// QA peer implements by rewriting the first outbound VERSION packet only.
let posixRenameSupported = !process.argv.includes('--no-posix-rename');
// Metrics fixture: fixed read-only counter files with values the test knows.
// Reading anything outside this list is recorded as `unexpected` so the test
// can prove the client never wanders outside the fixed paths.
const metricsFixture = process.argv.includes('--metrics');
const metricOpens = Object.create(null), metricUnexpected = [];
let vfsRequests = 0, metricMissing=false, metricDelay=false;
if (metricsFixture) {
  Object.assign(metricOpens, { '/proc/stat': 0, '/proc/meminfo': 0, '/proc/uptime': 0, '/proc/loadavg': 0, '/etc/os-release': 0, '/proc/cpuinfo': 0, '/sys/devices/system/cpu/online': 0 });
  for (const d of ['/proc', '/sys', '/sys/devices', '/sys/devices/system', '/sys/devices/system/cpu', '/etc']) dirs.add(d);
  files.set('/proc/stat', Buffer.from('cpu  1000 20 300 8000 100 0 0 0\ncpu0 100 2 30 800 10 0 0 0\nintr 1 2 3\n'));
  files.set('/proc/meminfo', Buffer.from('MemTotal:        8000000 kB\nMemFree:          100000 kB\nMemAvailable:    2000000 kB\nBuffers:           1000 kB\n'));
  files.set('/proc/uptime', Buffer.from('93784.55 700000.10\n'));
  files.set('/proc/loadavg', Buffer.from('0.75 0.50 0.25 2/321 4242\n'));
  files.set('/etc/os-release', Buffer.from('NAME="Test Linux"\nPRETTY_NAME="Test Linux 24.04 LTS"\nID=test\n'));
  files.set('/proc/cpuinfo', Buffer.from('processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: QA Synthetic CPU\ncpu MHz\t\t: 2000.000\n\nprocessor\t: 1\nmodel name\t: QA Synthetic CPU\n'));
  files.set('/sys/devices/system/cpu/online', Buffer.from('0-3\n'));
  for (const p of Object.keys(metricOpens)) meta.set(p, { mode: 0o100444, uid: 0, gid: 0, mtime: 1700000000 });
}
let extRenames=0,stageOpens=0,stageWrites=0,stageSetstats=0,stageRemoves=0,refuseSetstat=false,rejectRename=false,clock=1700000000;
// A third party writing between the client's checks is simulated by mutating
// the original right after one of its stats has already been answered.
let editStats=0,mutateAt=0,originalOpens=0,mutateOnStageWrite=false;
const treeFixture = process.argv[2] === '--inline-tree';
let releaseListing;
if (treeFixture) {
  dirs.add('/nested/deeper'); dirs.add('/waiting');
  files.set('/nested/deeper/seed.bin',Buffer.from('deep fixture')); files.set('/waiting/late-only.txt',Buffer.from('late'));
}
// Deletion fixtures: one removable file and one removable empty directory.
// Anything else must be refused by the client before a REMOVE reaches the peer.
const deleteFixture = process.argv.includes('--delete-fixture');
const deletable = new Set();
let deletes = 0, removeRequests = 0, removalStats = 0, mutateRemovalAt = 0;
if (deleteFixture) {
  dirs.add('/trash'); dirs.add('/trash/empty'); dirs.add('/trash/full');
  files.set('/trash/file.txt', Buffer.from('remove me'));
  files.set('/trash/full/child.txt', Buffer.from('nested stays'));
  for (const p of ['/trash','/trash/empty','/trash/full']) meta.set(p,{mode:0o40755,uid:1000,gid:1000,mtime:1700000000});
  for (const p of ['/trash/file.txt','/trash/full/child.txt']) meta.set(p,{mode:0o100600,uid:1000,gid:1000,mtime:1700000000});
  for (const p of ['/trash/file.txt','/trash/empty','/trash/full']) deletable.add(p);
}
const auth = [];
const events = [];
const terminals = new Set();
const stopping = new WeakSet();
function stopOwnTerminal(owned) {
  if (!terminals.has(owned) || stopping.has(owned)) return;
  stopping.add(owned);
  try { owned.write('end-own-test-pty\r'); } catch { /* already exiting */ }
  // The fixture launches a single known synthetic, childless Node process.
  // node-pty.kill() enumerates console sessions and can race the normal exit.
  setTimeout(() => { if (terminals.has(owned)) { try { process.kill(owned.pid); } catch { /* gone */ } } }, 350).unref();
}
let connections = 0;
let delayedWrite, holdEditorWrite=false;
// ssh2 always answers INIT with a bare VERSION packet. Replace that one packet
// so the client's negotiated extension map is exactly what this peer supports.
function advertise(sftp) {
  // Build the exact extension map this peer implements: posix-rename for the
  // atomic save path and, in metrics mode, statvfs v2 for the root filesystem.
  const exts = [];
  if (posixRenameSupported) exts.push(['posix-rename@openssh.com', '1']);
  if (metricsFixture) exts.push(['statvfs@openssh.com', '2']);
  if (!exts.length) return;
  const protocol = sftp._protocol;
  const id = sftp.outgoing.id;
  const original = protocol.channelData;
  let replaced = false;
  protocol.channelData = function (channel, payload) {
    if (replaced || channel !== id || payload.length < 5 || payload[4] !== 2 || payload.readUInt32BE(0) !== payload.length - 4) {
      return original.call(this, channel, payload);
    }
    replaced = true;
    const parts = [];
    let size = 0;
    for (const [name, value] of exts) {
      const n = Buffer.from(name, 'utf8'), v = Buffer.from(value, 'utf8');
      const part = Buffer.alloc(8 + n.length + v.length);
      part.writeUInt32BE(n.length, 0);
      n.copy(part, 4);
      part.writeUInt32BE(v.length, 4 + n.length);
      v.copy(part, 8 + n.length);
      parts.push(part);
      size += part.length;
    }
    const body = Buffer.alloc(4 + size);
    body.writeUInt32BE(3, 0); // SFTP protocol version; extensions follow without a count.
    Buffer.concat(parts).copy(body, 4);
    const packet = Buffer.alloc(5 + body.length);
    packet.writeUInt32BE(1 + body.length, 0);
    packet[4] = 2;
    body.copy(packet, 5);
    return original.call(this, channel, packet);
  };
}
function makeSftp(sftp, connection) {
  const handles = new Map();
  let next = 0;
  const ok = (id) => sftp.status(id, S.OK);
  const fail = (id) => sftp.status(id, S.FAILURE);
  const missing = (id) => sftp.status(id, S.NO_SUCH_FILE);
  const isStage = p => p.split('/').pop().startsWith('.portico-');
  const attributes = (p) => {
    const m = meta.get(p) || { mode: dirs.has(p)?0o40755:0o100600, uid:1000, gid:1000, mtime:1700000000 };
    const mode = editFixture && p==='/link.txt' ? 0o120777 : m.mode;
    return {mode,uid:m.uid,gid:m.gid,mtime:m.mtime,atime:m.mtime,size:dirs.has(p)?0:files.get(p).length};
  };
  function handle(id, entry) {
    const h = Buffer.alloc(4);
    h.writeUInt32BE(++next);
    handles.set(h.toString('hex'), entry);
    sftp.handle(id, h);
  }
  const get = h => handles.get(h.toString('hex'));
  const entry = (p, name) => ({ filename: name, longname: name, attrs: attributes(p) });
  sftp.on('REALPATH', (id, p) => {
    const real = p === '.' ? '/' : p;
    if (!dirs.has(real) && !files.has(real)) return missing(id);
    sftp.name(id, [entry(real, real)]);
  });
  for (const kind of ['STAT', 'LSTAT']) sftp.on(kind, (id, p) => {
    if(editFixture && editDenied && p==='/edit.conf')return sftp.status(id,S.PERMISSION_DENIED);
    if (!dirs.has(p) && !files.has(p)) return missing(id);
    const answered = attributes(p);
    if(editFixture && p==='/edit.conf' && mutateAt && ++editStats===mutateAt) files.set(p, Buffer.from('third-party\r\n'));
    sftp.attrs(id, answered);
    // A concurrent change after this answer must make the client's second,
    // pre-delete check refuse instead of deleting a different entry.
    if (deleteFixture && mutateRemovalAt && p==='/trash/file.txt' && ++removalStats===mutateRemovalAt) {
      meta.set(p, {...meta.get(p), mtime: ++clock});
      mutateRemovalAt = 0;
    }
  });
  sftp.on('FSTAT', (id, h) => {
    const item = get(h);
    if (!item) return fail(id);
    sftp.attrs(id, attributes(item.p));
  });
  sftp.on('OPENDIR', (id, p) => {
    if (!dirs.has(p)) return missing(id);
    events.push({ connection, kind: 'list' }); // Count requests, never capture filenames or payloads.
    if(treeFixture && p==='/waiting'){assert.equal(releaseListing,undefined);releaseListing=()=>handle(id,{p,pending:true});return;}
    handle(id, { p, pending: true });
  });
  sftp.on('READDIR', (id, h) => {
    const dir = get(h);
    if (!dir) return fail(id);
    if (!dir.pending) return sftp.status(id, S.EOF);
    dir.pending = false;
    const prefix = dir.p === '/' ? '/' : `${dir.p}/`;
    const list = [...dirs, ...files.keys()].filter(p => p !== dir.p && p.startsWith(prefix) && !p.slice(prefix.length).includes('/'));
    if (list.length === 0) return sftp.status(id, S.EOF);
    sftp.name(id, list.map(p => entry(p, p.slice(prefix.length))));
  });
  sftp.on('OPEN', (id, p, flags) => {
    if(metricsFixture && flags===O.READ){if(Object.hasOwn(metricOpens,p)){if(metricMissing && p.startsWith('/proc/'))return missing(id);const n=metricOpens[p]++;if(p==='/proc/stat')files.set(p,Buffer.from(`cpu ${1000+25*n} 20 300 ${8000+75*n} 100 0 0 0\n`));}else metricUnexpected.push(p);}
    if(editFixture && flags===O.READ)editOpens++;
    if (flags & O.WRITE) {
      assert.equal(flags & O.TRUNC, 0, `open must not truncate: ${p}`);
      if (isStage(p)) {
        assert.equal(flags & (O.CREAT | O.EXCL), O.CREAT | O.EXCL);
        if (files.has(p) || dirs.has(p)) return fail(id);
        files.set(p, Buffer.alloc(0));
        meta.set(p,{mode:0o100600,uid:1000,gid:1000,mtime:++clock});
        stageOpens++;
      } else {
        // The original may be opened to prove write access; it is never truncated.
        if (!files.has(p)) return missing(id);
        originalOpens++;
      }
    } else if (!files.has(p)) return missing(id);
    handle(id, { p, flags });
  });
  sftp.on('READ', (id, h, offset, length) => {
    const item = get(h);
    if (!item || !(item.flags & O.READ)) return fail(id);
    if(metricDelay && item.p==='/proc/stat'){metricDelay=false;const buf=files.get(item.p).subarray(offset,offset+length);setTimeout(()=>sftp.data(id,buf),8300);return;}
    if(editFixture && item.p==='/wait.txt'){editReads++;if(offset===0){editDelayed=()=>sftp.data(id,files.get(item.p).subarray(0,length));return;}}
    if (item.p === '/faults/read.bin' && offset > 0) return fail(id);
    const data = files.get(item.p).subarray(offset, offset + length);
    if (data.length === 0) return sftp.status(id, S.EOF);
    sftp.data(id, data);
  });
  sftp.on('WRITE', (id, h, offset, data) => {
    const item = get(h);
    if (!item || !(item.flags & O.WRITE)) return fail(id);
    if (isStage(item.p)) {
      const old = files.get(item.p);
      if (offset !== old.length || offset + data.length > 1024 * 1024) return fail(id);
      if (item.p.startsWith('/faults/') && offset > 0) return fail(id);
      files.set(item.p, Buffer.concat([old, data]));
      stageWrites++;
      if(editFixture && holdEditorWrite){holdEditorWrite=false;assert.equal(delayedWrite,undefined);delayedWrite=()=>ok(id);return;}
      if (mutateOnStageWrite && files.has('/edit.conf')) {
        files.set('/edit.conf', Buffer.from('third-party\r\n'));
        mutateOnStageWrite = false;
      }
      if (item.p.startsWith('/cancel/')) {
        assert.equal(offset, 0, 'canceled upload must not dispatch another write');
        assert.equal(delayedWrite, undefined);
        delayedWrite = () => ok(id);
        return;
      }
      return ok(id);
    }
    // The original must never be written in place.
    if(editFixture)editWrites++;
    return fail(id);
  });
  sftp.on('CLOSE', (id, h) => {const item=get(h);if(!item || !handles.delete(h.toString('hex')))return fail(id);if(editFixture && item.flags!==undefined)editCloses++;ok(id);});
  sftp.on('REMOVE', (id, p) => {
    // Prove the existing destination is never unlinked.
    if (!p.split('/').pop().startsWith('.portico-')) {
      removeRequests++;
      // Only the entry the user confirmed may leave the peer.
      if (!deletable.delete(p)) throw Error(`attempted to remove ${p}`);
      if (!files.delete(p)) return missing(id);
      meta.delete(p); deletes++; return ok(id);
    }
    if (!files.delete(p)) return missing(id);
    meta.delete(p); stageRemoves++; ok(id);
  });
  sftp.on('RMDIR', (id, p) => {
    removeRequests++;
    if (!deletable.delete(p)) throw Error(`attempted to remove directory ${p}`);
    if (!dirs.has(p)) return missing(id);
    const prefix = `${p}/`;
    if ([...dirs, ...files.keys()].some(x => x !== p && x.startsWith(prefix))) return fail(id);
    dirs.delete(p); meta.delete(p); deletes++; ok(id);
  });
  sftp.on('FSETSTAT', (id, h, attrs) => {
    const item = get(h);
    if (!item) return fail(id);
    // Never change metadata on the original through this channel.
    if (!isStage(item.p)) { if(editFixture)editWrites++; return fail(id); }
    const m = meta.get(item.p);
    if (refuseSetstat) { stageSetstats++; return fail(id); }
    const next = {mode:m.mode,uid:m.uid,gid:m.gid,mtime:m.mtime};
    if (attrs.uid !== undefined || attrs.gid !== undefined) {
      next.uid = attrs.uid === undefined ? next.uid : attrs.uid;
      next.gid = attrs.gid === undefined ? next.gid : attrs.gid;
    }
    if (attrs.mode !== undefined) next.mode = (next.mode & 0o170000) | (attrs.mode & 0o7777);
    meta.set(item.p, next);
    stageSetstats++; ok(id);
  });
  const readString = (buf, pos) => {
    const len = buf.readUInt32BE(pos);
    return { value: buf.toString('utf8', pos + 4, pos + 4 + len), next: pos + 4 + len };
  };
  sftp.on('EXTENDED', (id, name, data) => {
    if(metricsFixture && name==='statvfs@openssh.com'){assert.equal(readString(data,0).value,'/');vfsRequests++;const vals=[4096,4096,10000,4000,3000,100,90,90,1,0,255];const pkt=Buffer.alloc(9+8*vals.length);pkt.writeUInt32BE(pkt.length-4);pkt[4]=201;pkt.writeUInt32BE(id,5);vals.forEach((v,i)=>pkt.writeBigUInt64BE(BigInt(v),9+8*i));sftp._protocol.channelData(sftp.outgoing.id,pkt);return;}
    if (name !== 'posix-rename@openssh.com') return; // auto OP_UNSUPPORTED
    const a = readString(data, 0), b = readString(data, a.next);
    if (!files.has(a.value)) return missing(id);
    if (!isStage(a.value)) throw Error(`atomic replace of a non-stage path: ${a.value}`);
    if (!posixRenameSupported || rejectRename) return sftp.status(id, S.OP_UNSUPPORTED);
    files.set(b.value, files.get(a.value));
    files.delete(a.value);
    const m = meta.get(a.value);
    meta.delete(a.value);
    meta.set(b.value, m);
    extRenames++;
    ok(id);
  });
  sftp.on('RENAME', (id, a, b) => {
    if (!files.has(a)) return missing(id);
    if (b === '/nested/race.bin' && !files.has(b)) files.set(b, Buffer.from('created by another writer'));
    if (files.has(b) || dirs.has(b)) return fail(id);
    files.set(b, files.get(a)); files.delete(a);
    const m = meta.get(a); meta.delete(a); if(m)meta.set(b,m);
    ok(id);
  });
}
const server = new Server({ hostKeys: [host.private], algorithms: { serverHostKey: ['ssh-ed25519'] } }, client => {
  const connection = ++connections;
  if(process.argv[2]==='--manual-tunnel'){
    const permitted=Number(process.argv[3]);assert(Number.isInteger(permitted)&&permitted>1024&&permitted<65536);
    client.on('tcpip',(yes,no,info)=>{if(info.destIP!=='127.0.0.1'||info.destPort!==permitted)return no();events.push({connection,kind:'manual-forward'});const sock=require('node:net').connect(permitted,'127.0.0.1');let chan;sock.once('connect',()=>{chan=yes();chan.on('error',()=>sock.destroy());chan.once('close',()=>sock.destroy());sock.pipe(chan).pipe(sock);});sock.once('error',()=>chan?chan.destroy():no());sock.once('close',()=>chan?.destroy());});
  }
  if(process.argv[2]==='--socks'){
    const permitted=Number(process.argv[3]);assert(Number.isInteger(permitted)&&permitted>1024&&permitted<65536);
    client.on('tcpip',(yes,no,info)=>{
      events.push({connection,kind:'socks-forward',destIP:info.destIP,destPort:info.destPort});
      if(info.destPort!==permitted)return no();
      const sock=require('node:net').connect(permitted,'127.0.0.1');let chan;
      sock.once('connect',()=>{chan=yes();chan.on('error',()=>sock.destroy());chan.once('close',()=>sock.destroy());sock.pipe(chan).pipe(sock);});
      sock.once('error',()=>chan?chan.destroy():no());
      sock.once('close',()=>chan?.destroy());
    });
  }
  if (process.argv[2] === '--jump-only') {
    const port = Number(process.argv[3]); assert(Number.isInteger(port) && port > 0 && port <= 65535);
    client.on('close', () => events.push({connection, kind:'jump-close'}));
    client.on('tcpip', (yes,no,info) => {
      events.push({connection,kind:'forward-request'});
      if (info.destIP === 'pending.portico.invalid' && info.destPort === port) return; // Hold the owned QA request, no socket.
      if (info.destIP !== 'target.portico.invalid' || info.destPort !== port) return no();
      const sock = require('node:net').connect(port,'127.0.0.1');
      let stream;
      sock.on('error', () => { if (!stream) no(); else stream.destroy(); });
      sock.once('connect', () => {
        stream = yes(); stream.on('error', () => sock.destroy()); stream.once('close', () => sock.destroy());
        sock.once('close', () => stream.destroy()); stream.pipe(sock).pipe(stream);
      });
    });
    client.on('session', (_yes,no) => {events.push({connection,kind:'unexpected-session'});no();});
    client.on('authentication', ctx => {
      auth.push({connection,method:ctx.method});
      if(ctx.method==='password' && ctx.username==='jump-user' && ctx.password==='local-jump-only') ctx.accept(); else ctx.reject(['password']);
    });
    client.on('error', () => {});return;
  }
  client.on('error', () => {});
  client.on('authentication', ctx => {
    auth.push(ctx.method === 'publickey' ? { connection, method: ctx.method, signed: !!ctx.signature } : { connection, method: ctx.method });
    if (ctx.username === 'interactive-fixture') {
      if (ctx.method !== 'keyboard-interactive') return ctx.reject(['keyboard-interactive']);
      const mark = kind => events.push({ connection, kind });
      client.once('close', () => mark('interactive-closed'));
      const ask = (label, done) => ctx.prompt([{ prompt: label, echo: false }], 'QA', 'Local fixture only', answers => {
        if (answers instanceof Error) return;
        mark('interactive-answer');
        done(answers);
      });
      return ask('First factor:', a => {
        if (a.length !== 1 || a[0] !== 'dummy-first') return ctx.reject();
        ask('Second factor:', b => {
          if (b.length !== 1 || b[0] !== 'dummy-second') return ctx.reject();
          mark('interactive-accepted'); ctx.accept();
        });
      });
    }
    if (ctx.username === 'interactive-rfc-invalid' || ctx.username === 'interactive-rfc-valid') {
      if (ctx.method !== 'keyboard-interactive') return ctx.reject(['keyboard-interactive']);
      const mark = kind => events.push({ connection, kind });
      client.once('close', () => mark('interactive-closed'));
      if (ctx.username === 'interactive-rfc-invalid') {
        return ctx.prompt([{ prompt: '', echo: false }], '', '', answers => {
          if (answers instanceof Error) return;
          mark('interactive-invalid-response');
          ctx.reject();
        });
      }
      return ctx.prompt([], 'QA', 'Informational round', answers => {
        if (answers instanceof Error) return;
        if (answers.length !== 0) return ctx.reject();
        mark('interactive-zero-responses');
        ctx.prompt([{ prompt: 'Optional value:', echo: true }], '', '', answers => {
          if (answers instanceof Error) return;
          if (answers.length !== 1 || answers[0] !== '') return ctx.reject();
          mark('interactive-one-empty-response');
          ctx.accept();
        });
      });
    }
    if (ctx.username !== 'synthetic') return ctx.reject();
    if (ctx.method === 'password' && ctx.password === 'fixture-only') return ctx.accept();
    if (ctx.method === 'publickey' && ctx.key.algo === parsedUser.type && ctx.key.data.equals(parsedUser.getPublicSSH()) && (!ctx.signature || parsedUser.verify(ctx.blob, ctx.signature, ctx.hashAlgo) === true)) return ctx.accept();
    ctx.reject(['password', 'publickey']);
  });
  client.on('session', accept => {
    const session = accept();
    let terminalSize;
    session.on('pty', (yes, _no, info) => {
      events.push({ connection, kind: 'pty', cols: info.cols, rows: info.rows, term: info.term });
      terminalSize = info;
      yes();
    });
    let terminal;
    session.on('shell', (yes, no) => {
      if (!terminalSize) return no();
      events.push({ connection, kind: 'shell' });
      const stream = yes();
      terminal = nativePty.spawn(process.execPath, [__filename, '--synthetic-terminal'], {
        name: terminalSize.term, cols: terminalSize.cols, rows: terminalSize.rows, cwd: __dirname,
        env: process.platform === 'win32' ? { SystemRoot: process.env.SystemRoot } : { TERM: terminalSize.term },
      });
      const owned = terminal;
      terminals.add(owned);
      const output = owned.onData(data => stream.write(data));
      owned.onExit(() => { terminals.delete(owned); stream.end(); });
      stream.on('data', data => owned.write(data.toString('utf8')));
      stream.on('close', () => {
        events.push({ connection, kind: 'close' });
        terminal = undefined;
        output.dispose();
        stopOwnTerminal(owned);
      });
    });
    session.on('window-change', (yes, _no, info) => {
      events.push({ connection, kind: 'resize', cols: info.cols, rows: info.rows });
      terminal?.resize(info.cols, info.rows);
      yes?.();
    });
    session.on('sftp', yes => { events.push({ connection, kind: 'sftp' }); const sftp = yes(); advertise(sftp); makeSftp(sftp, connection); });
  });
});
server.on('error', error => { console.error(error); process.exit(1); });
// QA only: a second disposable peer can rebind the first peer's owned loopback
// port to exercise host-key rotation at exactly the same endpoint.
const preferredPort = process.argv[2] === '--listen-port' ? Number(process.argv[3]) : process.argv[2] === '--jump-only' && process.argv[4] ? Number(process.argv[4]) : 0;
assert(Number.isInteger(preferredPort) && preferredPort >= 0 && preferredPort <= 65535);
server.listen(preferredPort, '127.0.0.1', () => {
  const hash = createHash('sha256').update(utils.parseKey(host.public).getPublicSSH()).digest('base64').replace(/=+$/, '');
  process.stdout.write(`${server.address().port}\nSHA256:${hash}\n${user.private.replaceAll('\n', '\\n')}\n`);
});
function quit() {
  for (const terminal of terminals) stopOwnTerminal(terminal);
  if (!terminals.size) return process.exit(0);
  const deadline = Date.now() + 1200;
  const finish = () => { if (!terminals.size) process.exit(0); else if (Date.now() >= deadline) process.exit(1); else setTimeout(finish, 15); };
  finish();
}
let input = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', chunk => {
  input += chunk;
  while (input.includes('\n')) {
    const pos = input.indexOf('\n');
    const line = input.slice(0, pos).trim(); input = input.slice(pos + 1);
    if(metricsFixture && ['metric-missing','metric-live','metric-delay'].includes(line)){metricMissing=line==='metric-missing';metricDelay=line==='metric-delay';process.stdout.write('ok\n');}
    else if(line==='metric-stats')process.stdout.write(JSON.stringify({opens:metricOpens,unexpected:metricUnexpected,vfs:vfsRequests})+'\n');
    // IPC barrier: all preceding control lines have run before the client starts its next SFTP request.
    else if (line === 'sync') process.stdout.write('synced\n');
    else if (line === 'status') process.stdout.write(`${JSON.stringify({ connections, auth, events, files: [...files.keys()], directories:[...dirs], writePending: !!delayedWrite, removeRequests, deletes })}\n`);
    else if(deleteFixture && line.startsWith('delete-mutate '))mutateRemovalAt=Number(line.slice(14));
    else if(deleteFixture && line==='delete-stats')process.stdout.write(`${removeRequests} ${deletes} ${removalStats}\n`);
    else if(editFixture && line==='edit-stats')process.stdout.write(`${editOpens} ${editCloses} ${editWrites}\n`);
    else if(editFixture && line==='edit-deny')editDenied=true;
    else if(editFixture && line==='edit-waiting')process.stdout.write(`${!!editDelayed} ${editReads}\n`);
    else if(editFixture && line==='edit-release'){const go=editDelayed;editDelayed=undefined;go();}
    else if(editFixture && line==='edit-content')files.set('/edit.conf',Buffer.from('\uFEFFимя=B\r\n'));
    else if(editFixture && line==='edit-mode'){const m=meta.get('/edit.conf');meta.set('/edit.conf',{...m,mode:0o100600});}
    else if(editFixture && line==='edit-delete')files.delete('/edit.conf');
    else if(editFixture && line==='edit-restore'){files.set('/edit.conf',Buffer.from('\uFEFFимя=A\r\n'));meta.set('/edit.conf',{mode:0o100640,uid:1000,gid:1000,mtime:1700000000});}
    else if(editFixture && line==='save-stats')process.stdout.write(`${extRenames} ${stageOpens} ${stageWrites} ${stageSetstats} ${stageRemoves} ${originalOpens}\n`);
    else if(editFixture && line==='save-hold')holdEditorWrite=true;
    else if(editFixture && line==='save-reject')rejectRename=true;
    else if(editFixture && line==='save-refuse-meta')refuseSetstat=true;
    else if(editFixture && line==='edit-info'){const m=meta.get('/edit.conf')||{mode:0,uid:-1,gid:-1,mtime:0};process.stdout.write(`${(m.mode&0o7777).toString(8)} ${m.uid} ${m.gid} ${files.has('/edit.conf')?files.get('/edit.conf').length:-1} ${m.mtime}\n`);}
    else if(editFixture && line==='stage-list')process.stdout.write(`${[...files.keys()].filter(p=>p.split('/').pop().startsWith('.portico-')).length}\n`);
    else if(editFixture && line.startsWith('mutate-after '))mutateAt=Number(line.slice(13));
    else if(editFixture && process.argv.includes('--multi-editor') && /^multi-hex \/(edit\.conf|empty\.txt|other\.yaml)$/.test(line))process.stdout.write(files.get(line.slice(10)).toString('hex')+'\n');
    else if(editFixture && line==='edit-hex')process.stdout.write(`${files.get('/edit.conf').toString('hex')}\n`);
    else if(editFixture && line==='edit-setuid'){const m=meta.get('/edit.conf');meta.set('/edit.conf',{...m,mode:0o104755});}
    else if(editFixture && line==='mutate-on-stage-write')mutateOnStageWrite=true;
    else if (line === 'release-tree' && treeFixture) { const go=releaseListing;releaseListing=undefined;go(); }
    else if (line === 'release') { const complete = delayedWrite; delayedWrite = undefined; complete(); }
    else if (line === 'quit') quit();
    else throw Error('unknown QA command');
  }
});
process.stdin.on('end', quit);
