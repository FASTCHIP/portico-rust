'use strict';
// Disposable SSH wire peer. No OS shell, subprocesses, real accounts or disk-backed SFTP.
const assert = require('node:assert/strict');
const { createHash, randomInt } = require('node:crypto');
const net = require('node:net');
const path = require('node:path');
const readline = require('node:readline');
const { fixtureKeyPair } = require('../ssh-peer/ed25519.cjs');
const { Server, Client, utils } = require(path.resolve(process.argv[2]));
const { STATUS_CODE: S } = utils.sftp;
const username = 'interactive-fixture';
const labels = ['QA round 1 code:', 'QA round 2 code:'];
const zeroTitle = 'QA informational round';
const zeroInfo = 'QA notice: no response fields';
const emptyAnswerLabel = 'QA optional answer:';
const emptyPromptTitle = 'QA invalid unlabeled challenge';
const digitCode = () => String(randomInt(10000000, 100000000));
const first = digitCode();
let second;
do second = digitCode(); while (second === first);
const codes = [first, second];
const wrong = '00000000';
const marker = 'QA-INTERACTIVE-SHELL-READY';
const filename = 'qa-interactive-proof.txt';

function start(scenario = 'legacy') {
  const host = fixtureKeyPair();
  const fp = 'SHA256:' + createHash('sha256')
    .update(utils.parseKey(host.public).getPublicSSH()).digest('base64').replace(/=+$/, '');
  const events = [];
  const sockets = new Set();
  let connections = 0;
  function onClient(client, mark) {
    client.on('error', () => {});
    let authed = false;
    client.on('authentication', ctx => {
      mark('method', {method: ctx.method});
      const allowed = ['keyboard-interactive', 'password', 'publickey'];
      if (ctx.username !== username || ctx.method !== 'keyboard-interactive') return ctx.reject(allowed);
      function accept() {
        authed = true;
        mark('accept');
        ctx.accept();
      }
      function checkEmpty(round, answers, count, next) {
        if (answers instanceof Error) return;
        const empty_count = answers.filter(answer => answer === '').length;
        const matches = answers.length === count && empty_count === count;
        mark('answer', {round, count: answers.length, matches, empty_count});
        if (!matches) { mark('reject'); return ctx.reject(allowed); }
        next();
      }
      if (scenario === 'zero_then_empty') {
        mark('request', {round: 1, fields: 0});
        return ctx.prompt([], zeroTitle, zeroInfo, answers => checkEmpty(1, answers, 0, () => {
          mark('request', {round: 2, fields: 1, echo: true});
          // Empty title/instructions are legal; an empty individual prompt is not.
          ctx.prompt([{prompt: emptyAnswerLabel, echo: true}], '', '',
            answers => checkEmpty(2, answers, 1, accept));
        }));
      }
      if (scenario === 'empty_prompt') {
        mark('request', {round: 1, fields: 1, echo: false, empty_label: true});
        return ctx.prompt([{prompt: '', echo: false}], emptyPromptTitle, '', answers => {
          if (answers instanceof Error) return;
          mark('answer', {round: 1, count: answers.length, matches: false});
          mark('reject');
          ctx.reject(allowed);
        });
      }
      function ask(round) {
        // Round 2 deliberately requests echo; the client must still mask the answer.
        mark('request', {round, fields: 1, echo: round === 2});
        ctx.prompt([{prompt: labels[round - 1], echo: round === 2}],
          `QA fixture step ${round}`, 'Disposable loopback fixture', answers => {
            if (answers instanceof Error) return;
            const matches = answers.length === 1 && answers[0] === codes[round - 1];
            mark('answer', {round, count: answers.length, matches});
            if (!matches) { mark('reject'); return ctx.reject(allowed); }
            if (round === 1) return ask(2);
            accept();
          });
      }
      ask(1);
    });
    client.on('session', (accept, reject) => {
      if (!authed) { mark('session-before-auth'); return reject(); }
      const session = accept();
      let pty = false;
      session.on('pty', (yes, no, info) => {
        pty = info.cols > 0 && info.rows > 0;
        mark('pty', {valid: pty});
        return pty ? yes() : no();
      });
      session.on('shell', (yes, no) => {
        if (!pty) { mark('shell-without-pty'); return no(); }
        mark('shell');
        const stream = yes();
        // Record only that unexpected terminal input happened, never its content.
        stream.on('data', () => mark('terminal-input'));
        stream.on('error', () => {});
        stream.write(marker + '\r\n');
      });
      session.on('window-change', yes => yes?.());
      session.on('sftp', yes => {
        mark('sftp');
        const stream = yes();
        const handle = Buffer.from([1]);
        const root = {mode: 0o40755, size: 0};
        let pending = false;
        stream.on('error', () => {});
        stream.on('REALPATH', (id, name) => {
          if (!['.', '/'].includes(name)) return stream.status(id, S.NO_SUCH_FILE);
          stream.name(id, [{filename: '/', longname: '/', attrs: root}]);
        });
        for (const kind of ['STAT', 'LSTAT']) stream.on(kind, (id, name) => {
          if (['.', '/'].includes(name)) return stream.attrs(id, root);
          stream.status(id, S.NO_SUCH_FILE);
        });
        stream.on('OPENDIR', (id, name) => {
          if (!['.', '/'].includes(name)) return stream.status(id, S.NO_SUCH_FILE);
          pending = true;
          stream.handle(id, handle);
        });
        stream.on('READDIR', (id, h) => {
          if (!h.equals(handle)) return stream.status(id, S.FAILURE);
          if (!pending) return stream.status(id, S.EOF);
          pending = false;
          mark('list');
          stream.name(id, [{filename, longname: filename, attrs: {mode: 0o100600, size: 1}}]);
        });
        stream.on('CLOSE', (id, h) => stream.status(id, h.equals(handle) ? S.OK : S.FAILURE));
      });
    });
  }
  // Count every TCP accept, even if the client hangs up before sending its SSH banner.
  const server = net.createServer(socket => {
    const connection = ++connections;
    sockets.add(socket);
    // Status protocol contains only fixed events, wire method names, counters and booleans.
    const mark = (kind, extra = {}) => events.push({connection, kind, ...extra});
    mark('connect');
    socket.once('close', () => { sockets.delete(socket); mark('close'); });
    socket.on('error', () => {});
    const ssh = new Server({hostKeys: [host.private], algorithms: {serverHostKey: ['ssh-ed25519']}},
      client => onClient(client, mark));
    ssh.injectSocket(socket);
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const status = () => ({connections, events});
      const stop = () => { for (const socket of sockets) socket.destroy(); server.close(); };
      resolve({port: server.address().port, fp, status, stop});
    });
  });
}

const wait = async predicate => {
  const end = Date.now() + 5000;
  while (!predicate()) {
    if (Date.now() >= end) throw new Error('fixture event timeout');
    await new Promise(resolve => setTimeout(resolve, 20));
  }
};

function runClient(peer, mode) {
  const client = new Client();
  const positive = ['success', 'zero_then_empty'].includes(mode);
  const expectedRounds = mode === 'empty_prompt' ? 1 : 2;
  let round = 0;
  let rejected = false;
  let verified = false;
  let proof = false;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { client.destroy(); reject(new Error('client timeout')); }, 7000);
    const done = error => {
      clearTimeout(timer);
      if (error) { client.destroy(); reject(error); }
      else resolve();
    };
    client.on('error', error => {
      if (mode === 'wrong' && error.level === 'client-authentication') rejected = true;
      else if (mode !== 'cancel') done(error);
    });
    client.on('close', () => {
      if (verified && round === expectedRounds && (['cancel', 'empty_prompt'].includes(mode) || rejected || proof)) done();
      else done(new Error('client closed before expected result'));
    });
    function sendAfterHold(answer, values, n) {
      // Separate wire receipt from this client's explicit call to send; no GUI is involved.
      setTimeout(() => {
        try {
          assert.equal(round, n);
          assert.deepEqual(peer.status().events.map(e => e.kind),
            n === 1 ? ['connect', 'method', 'request'] : ['connect', 'method', 'request', 'answer', 'request']);
          answer(values);
        } catch (error) { done(error); }
      }, 250);
    }
    client.on('keyboard-interactive', (name, instructions, _lang, prompts, answer) => {
      round++;
      if (mode === 'zero_then_empty') {
        if (round !== 2 || name !== '' || instructions !== '' || prompts.length !== 1 ||
            prompts[0].prompt !== emptyAnswerLabel || prompts[0].echo !== true) {
          return done(new Error('expected one labeled question after the zero-field round'));
        }
        return sendAfterHold(answer, [''], 2);
      }
      if (mode === 'empty_prompt') {
        if (round !== 1 || name !== emptyPromptTitle || prompts.length !== 1 ||
            prompts[0].prompt !== '' || prompts[0].echo !== false) {
          return done(new Error('expected one unlabeled question'));
        }
        return client.end();
      }
      if (prompts.length !== 1 || prompts[0].prompt !== labels[round - 1] || prompts[0].echo !== (round === 2)) {
        return done(new Error('unexpected challenge'));
      }
      if (round === 2 && mode === 'cancel') return client.end();
      answer([mode === 'wrong' && round === 2 ? wrong : codes[round - 1]]);
    });
    client.on('ready', () => {
      if (!positive) return done(new Error('unexpected login'));
      client.shell({cols: 80, rows: 24, term: 'xterm'}, (err, shell) => {
        if (err) return done(err);
        let banner = '';
        shell.on('data', data => {
          banner += data.toString('utf8');
          if (!banner.includes(marker)) return;
          shell.removeAllListeners('data');
          client.sftp((error, sftp) => {
            if (error) return done(error);
            sftp.readdir('/', (error, items) => {
              if (error || items.length !== 1 || items[0].filename !== filename) return done(new Error('listing not observed'));
              proof = true;
              client.end();
            });
          });
        });
      });
    });
    client.connect({host: '127.0.0.1', port: peer.port, username,
      hostVerifier: key => (verified = 'SHA256:' + createHash('sha256').update(key).digest('base64').replace(/=+$/, '') === peer.fp),
      tryKeyboard: true, authHandler: ['keyboard-interactive'], readyTimeout: 5000});
    if (mode === 'zero_then_empty') {
      // ssh2 1.17.0 lib/client.js:477-486 auto-acks zero prompts, bypassing its
      // public prompt callback. Override only this local selfcheck client's handler,
      // before TCP traffic, to exercise an explicitly deferred [] on the wire instead.
      const protocol = client._protocol;
      const handlers = protocol?._handlers;
      const original = handlers?.USERAUTH_INFO_REQUEST;
      if (typeof original !== 'function') return done(new Error('ssh2 selfcheck handler unavailable'));
      protocol._handlers = {...handlers, USERAUTH_INFO_REQUEST(proto, name, instructions, prompts) {
        if (!Array.isArray(prompts) || prompts.length !== 0) return original(proto, name, instructions, prompts);
        if (!verified || round !== 0 || name !== zeroTitle || instructions !== zeroInfo) {
          return done(new Error('unexpected informational request'));
        }
        round++;
        sendAfterHold(values => proto.authInfoRes(values), [], 1);
      }};
    }
  });
}

let phase = 'start';
async function selfcheck(peer) {
  phase = 'probe';
  const events = (id, kind) => peer.status().events.filter(e => e.connection === id && (!kind || kind === e.kind));
  await new Promise((resolve, reject) => {
    const probe = new Client();
    let hostKeySeen = false;
    probe.on('close', () => hostKeySeen ? resolve() : reject(new Error('probe did not see key')));
    probe.on('error', error => { if (!hostKeySeen) reject(error); });
    probe.connect({host: '127.0.0.1', port: peer.port, username, readyTimeout: 5000,
      hostVerifier: () => { hostKeySeen = true; return false; }});
  });
  await wait(() => events(1, 'close').length);
  assert.deepEqual(events(1).map(e => e.kind), ['connect', 'close']);
  for (const [mode, id, valid] of [['success', 2, [true, true]], ['cancel', 3, [true]], ['wrong', 4, [true, false]]]) {
    phase = mode;
    await runClient(peer, mode);
    await wait(() => events(id, 'close').length);
    assert.deepEqual(events(id, 'method').map(e => e.method), ['keyboard-interactive']);
    assert.deepEqual(events(id, 'request').map(e => [e.round, e.echo]), [[1, false], [2, true]]);
    assert.deepEqual(events(id, 'answer').map(e => [e.count, e.matches]), valid.map(v => [1, v]));
    assert.equal(events(id, 'accept').length, Number(mode === 'success'));
    assert.equal(events(id, 'reject').length, Number(mode === 'wrong'));
    for (const kind of ['pty', 'shell', 'sftp', 'list']) assert.equal(events(id, kind).length, Number(mode === 'success'));
  }
  assert.equal(peer.status().connections, 4);
  assert(!codes.some(code => JSON.stringify(peer.status()).includes(code)));
}

async function selfcheckNew(scenario) {
  phase = scenario;
  const peer = await start(scenario);
  try {
    await runClient(peer, scenario);
    await wait(() => peer.status().events.some(e => e.kind === 'close'));
    assert.equal(peer.status().connections, 1);
    const wire = peer.status().events.map(({connection, ...event}) => {
      assert.equal(connection, 1);
      return event;
    });
    const expected = [{kind: 'connect'}, {kind: 'method', method: 'keyboard-interactive'}];
    if (scenario === 'zero_then_empty') {
      expected.push({kind: 'request', round: 1, fields: 0},
        {kind: 'answer', round: 1, count: 0, matches: true, empty_count: 0},
        {kind: 'request', round: 2, fields: 1, echo: true},
        {kind: 'answer', round: 2, count: 1, matches: true, empty_count: 1},
        {kind: 'accept'}, {kind: 'pty', valid: true}, {kind: 'shell'}, {kind: 'sftp'}, {kind: 'list'});
    } else {
      expected.push({kind: 'request', round: 1, fields: 1, echo: false, empty_label: true});
    }
    assert.deepEqual(wire, [...expected, {kind: 'close'}]);
  } finally { peer.stop(); }
}

async function main() {
  const scenario = process.argv[3] ?? 'legacy';
  if (scenario === '--selfcheck' && process.argv.length === 4) {
    const peer = await start();
    try { await selfcheck(peer); } finally { peer.stop(); }
    await selfcheckNew('zero_then_empty');
    await selfcheckNew('empty_prompt');
    process.stdout.write('ssh-interactive fixture selfcheck: PASS (loopback only; includes zero_then_empty and empty_prompt)\n');
    return;
  }
  if (process.argv.length > 4 || !['legacy', 'zero_then_empty', 'empty_prompt'].includes(scenario)) throw new Error('bad usage');
  const peer = await start(scenario);
  const pipe = readline.createInterface({input: process.stdin, crlfDelay: Infinity});
  pipe.on('line', line => {
    if (line === 'status') process.stdout.write(JSON.stringify(peer.status()) + '\n');
    else if (line === 'quit') pipe.close();
    else { process.exitCode = 2; pipe.close(); }
  });
  pipe.on('close', () => { process.stdin.destroy(); peer.stop(); });
  // Private subprocess pipe only: never copy bootstrap data to output, argv or evidence.
  process.stdout.write(JSON.stringify({port: peer.port, fingerprint: peer.fp, codes: scenario === 'legacy' ? codes : []}) + '\n');
}
main().catch(error => {
  const ownFrame = String(error.stack).split('\n').slice(1).map(line => /ssh_interactive_peer\.cjs:(\d+:\d+)/.exec(line)).find(Boolean);
  process.stderr.write(`ssh-interactive fixture failed: ${phase}${ownFrame ? ` at ${ownFrame[1]}` : ''}\n`);
  process.exitCode = 1;
});
