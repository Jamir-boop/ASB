// The scripts that start the programs of ASB: asb.mjs and scripts/asb. The programs are small shell scripts, each package is in a temp folder, and the release
// server is on 127.0.0.1.
import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { after, before, test as nodeTest } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';

const repository = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const musl = process.platform === 'linux' && !process.report.getReport().header.glibcVersionRuntime;
const system = `${process.platform}-${process.arch}${musl ? '-musl' : ''}`;
const version = '2.3.4';
const refused = /^This folder is no release of ASB, or its files are damaged, so it has no programs\. Install the newest release: npm install -g --install-links "github:Jamir-boop\/ASB#semver:\^2"\n$/;
const test = (name, run) => nodeTest(name, { skip: process.platform === 'win32' && 'The programs of this test are shell scripts.', timeout: 120_000 }, run);
let home;
let number = 0;
before(() => { home = mkdtempSync(path.join(os.tmpdir(), 'asb-shims-')); });
after(() => rmSync(home, { recursive: true, force: true }));

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
// The usage text has the exit code 2. Each other call says its name and its arguments.
const program = (name, body = 'exit 0') => `#!/bin/sh\nif [ "$*" = --help ]; then exit 2; fi\necho "${name} [$*]"\n${body}\n`;

function archive(programs) {
  const folder = path.join(home, `programs-${++number}`);
  mkdirSync(folder);
  for (const [name, text] of Object.entries(programs)) writeFileSync(path.join(folder, name), text, { mode: 0o755 });
  return execFileSync('tar', ['--format=ustar', '-czf', '-', '-C', folder, ...Object.keys(programs)]);
}

// A package with these archives by system, or with no hashes for `archives` null. `inModules` is an npm install.
// `list` is another text of the list.
function makePackage({ archives = { [system]: archive({ asb: program('asb') }) }, hashes = {}, saved = true, inModules = true, list: text } = {}) {
  const root = path.join(home, `package ${++number}`, ...(inModules ? ['node_modules'] : []), 'agent-switch-board');
  for (const file of ['scripts/asb', 'scripts/asb.mjs']) cpSync(path.join(repository, file), path.join(root, file));
  chmodSync(path.join(root, 'scripts/asb'), 0o755);
  writeFileSync(path.join(root, 'package.json'), JSON.stringify({ name: 'agent-switch-board', version, type: 'module' }));
  mkdirSync(path.join(root, 'programs'));
  const list = Object.fromEntries(Object.entries(archives).map(([name, bytes]) => [name, sha256(bytes)]));
  writeFileSync(path.join(root, 'programs/sha256.json'), text ?? JSON.stringify({ ...list, ...hashes }));
  if (saved) for (const [name, bytes] of Object.entries(archives)) writeFileSync(path.join(root, `programs/${name}.tar.gz`), bytes);
  return root;
}

const environment = (env = {}) => {
  const all = { ...process.env, npm_lifecycle_event: '', ...env };
  delete all.NODE_TEST_CONTEXT;
  return all;
};
function run(root, script, args = [], { env, input = '' } = {}) {
  const { status, signal, stdout, stderr } = spawnSync(process.execPath, [path.join(root, script), ...args], { encoding: 'utf8', input, env: environment(env) });
  return { status, signal, stdout, stderr };
}
const until = async (check) => { while (!check()) await delay(20); };
const has = (root, file) => existsSync(path.join(root, file));
// No start leaves a work folder.
const isClean = (root) => assert.deepEqual(readdirSync(root).filter((name) => name.startsWith('.')), []);

test('the first start unpacks the programs of the package and runs asb with the same arguments, input, and end', () => {
  const root = makePackage({ archives: { [system]: archive({ asb: program('asb', 'cat; echo problem >&2; exit 7'), 'asb-board': program('board'), 'asb-tray': program('tray') }) } });
  const first = run(root, 'scripts/asb.mjs', ['engine', 'two words'], { input: 'text' });
  assert.deepEqual(first, { status: 7, signal: null, stdout: `asb [engine two words]\ntext`, stderr: 'problem\n' });
  for (const file of ['bin/asb', 'bin/asb-board', 'bin/asb-tray', 'bridge/bin/asb']) assert.equal(statSync(path.join(root, file)).mode & 0o777, 0o755, file);
  isClean(root);
  // The archive stays for the other machines of a group, and the next start does not read it.
  writeFileSync(path.join(root, `programs/${system}.tar.gz`), 'other bytes');
  assert.equal(run(root, 'scripts/asb.mjs').stdout, `asb []\n`);
});

test('npm starts the script through a link', () => {
  const root = makePackage();
  const link = path.join(root, 'asb-link');
  symlinkSync(path.join(root, 'scripts/asb.mjs'), link);
  assert.equal(run(root, 'asb-link', ['open']).stdout, `asb [open]\n`);
});

// The environment that changes functions of Node.js before a script loads.
function preload(body) {
  const file = path.join(home, `preload-${++number}.mjs`);
  writeFileSync(file, `import child from 'node:child_process';
    import fs from 'node:fs';
    import https from 'node:https';
    import { syncBuiltinESMExports } from 'node:module';
    const sleep = (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
    ${body}
    syncBuiltinESMExports();`);
  return { NODE_OPTIONS: `--import "${pathToFileURL(file).href}"` };
}
const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };

test('a signal directly after the start of the program goes to the program', async () => {
  // The spawn comes back only after the first output and the signal.
  const env = preload('const { spawn } = child; child.spawn = (...args) => { const program = spawn(...args); sleep(400); return program; };');
  for (const signal of ['SIGTERM', 'SIGINT', 'SIGQUIT']) {
    const root = makePackage({ archives: { [system]: archive({ asb: program('asb', `trap 'exit 5' ${signal.slice(3)}; echo "pid $$"; while :; do sleep 0.05; done`) }) } });
    const child = spawn(process.execPath, [path.join(root, 'scripts/asb.mjs'), 'run'], { stdio: ['ignore', 'pipe', 'ignore'], env: environment(env) });
    let text = '';
    child.stdout.on('data', (chunk) => { text += chunk; if (/pid \d+\n/.test(text)) child.kill(signal); });
    await once(child, 'exit');
    const pid = Number(/pid (\d+)/.exec(text)[1]);
    const isLeft = alive(pid);
    if (isLeft) process.kill(pid, 'SIGKILL');
    assert.deepEqual([isLeft, child.exitCode, child.signalCode], [false, 5, null], signal);
  }
});

test('a signal during the unpacking leaves no work folder and starts nothing', async () => {
  for (const signal of ['SIGTERM', 'SIGINT', 'SIGHUP', 'SIGQUIT']) {
    // The check of the program is in the middle of the unpacking.
    const ready = path.join(home, `ready-${++number}`);
    const root = makePackage({ archives: { [system]: archive({ asb: `#!/bin/sh\nif [ "$*" = --help ]; then echo > '${ready}'; sleep 0.4; exit 2; fi\necho started\n` }) } });
    const child = spawn(process.execPath, [path.join(root, 'scripts/asb.mjs')], { stdio: ['ignore', 'pipe', 'pipe'], env: environment() });
    const output = [];
    for (const stream of [child.stdout, child.stderr]) stream.on('data', (chunk) => output.push(String(chunk)));
    while (!existsSync(ready) && child.exitCode === null) await delay(10);
    child.kill(signal);
    await once(child, 'close');
    assert.deepEqual([child.exitCode, child.signalCode, output], [null, signal, []]);
    isClean(root);
    assert.equal(run(root, 'scripts/asb.mjs').stdout, 'started\n');
  }
});

test('a start removes the work folder of a start that was killed, and not the one of a start that runs', () => {
  const root = makePackage();
  const { pid } = spawnSync(process.execPath, ['--version']);
  for (const name of [`.programs-${pid}-a`, `.programs-${process.pid}-b`]) mkdirSync(path.join(root, name, 'bin'), { recursive: true });
  assert.equal(run(root, 'scripts/asb.mjs').status, 0);
  assert.deepEqual(readdirSync(root).filter((name) => name.startsWith('.')), [`.programs-${process.pid}-b`]);
});

test('a package that lost only bin/asb gets it back', () => {
  const root = makePackage({ archives: { [system]: archive({ asb: program('asb'), 'asb-board': program('board') }) } });
  for (const lost of ['bin/asb', 'bin/asb-board', 'bridge/bin/asb', 'bin/asb']) {
    assert.equal(run(root, 'scripts/asb.mjs', ['list']).stdout, `asb [list]\n`);
    rmSync(path.join(root, lost));
  }
  assert.equal(run(root, 'scripts/asb.mjs', ['list']).stdout, `asb [list]\n`);
  assert.ok(has(root, 'bin/asb') && has(root, 'bridge/bin/asb'));
  isClean(root);
});

test('a signal goes to the program, and the script ends with the signal that ended the program', async () => {
  const start = (body) => {
    const root = makePackage({ archives: { [system]: archive({ asb: program('asb', body) }) } });
    return spawn(process.execPath, [path.join(root, 'scripts/asb.mjs'), 'run'], { stdio: ['ignore', 'pipe', 'ignore'], env: environment() });
  };
  for (const signal of ['SIGTERM', 'SIGINT', 'SIGHUP', 'SIGQUIT']) {
    const child = start(`trap 'exit 5' ${signal.slice(3)}; echo ready; while :; do sleep 0.05; done`);
    let text = '';
    for await (const chunk of child.stdout) {
      const wasReady = text.includes('ready');
      text += chunk;
      if (!wasReady && text.includes('ready')) child.kill(signal);
    }
    if (child.exitCode === null) await once(child, 'exit');
    assert.deepEqual([child.exitCode, child.signalCode], [5, null], signal);
  }
  const killed = start('kill -KILL $$');
  killed.stdout.resume();
  assert.deepEqual(await once(killed, 'exit'), [null, 'SIGKILL']);
});

// The second signal of a kind ends this program in the middle of its shutdown, as it ends the engine. Its start takes some time, as the one of a real program.
const slowEnd = (signal) => `trap 'trap - ${signal}; echo first; sleep 1; echo clean; exit 0' ${signal}; sleep 0.3; echo ready; while :; do sleep 0.05; done`;

test('a signal for the whole group comes to the program one time', async () => {
  for (const signal of ['SIGTERM', 'SIGINT', 'SIGHUP', 'SIGQUIT']) {
    const root = makePackage({ archives: { [system]: archive({ asb: program('asb', slowEnd(signal.slice(3))) }) } });
    const child = spawn(process.execPath, [path.join(root, 'scripts/asb.mjs'), 'run'], { detached: true, stdio: ['ignore', 'pipe', 'ignore'], env: environment() });
    let text = '';
    child.stdout.on('data', (chunk) => { if (!text.includes('ready') && `${text}${chunk}`.includes('ready')) process.kill(-child.pid, signal); text += chunk; });
    const end = await once(child, 'close');
    assert.deepEqual([end, text.split('ready\n')[1]], [[0, null], 'first\nclean\n'], signal);
  }
});

test('each signal for the group and each one for the script alone comes one time, also after another one', async () => {
  const root = makePackage({ archives: { [system]: archive({ asb: program('asb', `n=0; trap 'n=$((n+1)); echo "got $n"' TERM; sleep 0.3; echo 'got 0'; while :; do sleep 0.05; done`) }) } });
  const child = spawn(process.execPath, [path.join(root, 'scripts/asb.mjs'), 'run'], { detached: true, stdio: ['ignore', 'pipe', 'ignore'], env: environment() });
  let text = '';
  child.stdout.on('data', (chunk) => { text += chunk; });
  for (const [index, pid] of [-child.pid, child.pid, -child.pid, -child.pid].entries()) {
    await until(() => text.includes(`got ${index}\n`));
    // Longer than the wait of the script: a second signal of the last turn would be here.
    await delay(500);
    process.kill(pid, 'SIGTERM');
  }
  await until(() => text.includes('got 4\n'));
  await delay(500);
  assert.ok(!text.includes('got 5'), text);
  process.kill(-child.pid, 'SIGKILL');
  await once(child, 'close');
});

test('in a terminal, Ctrl+C comes to the program one time, and a signal for the script alone comes to it too', () => {
  // The program is in a new terminal. The action comes after its first output.
  const terminal = String.raw`import os, pty, signal, sys
pid, terminal = pty.fork()
if pid == 0: os.execv(sys.argv[2], sys.argv[2:])
text = b''
while True:
    try: part = os.read(terminal, 1000)
    except OSError: break
    if not part: break
    if b'ready' not in text and b'ready' in text + part:
        if sys.argv[1] == 'key': os.write(terminal, b'\x03')
        else: os.kill(pid, getattr(signal, sys.argv[1]))
    text += part
print(text.decode().replace('\r', '').replace('^C', '').split('ready\n')[1], os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))`;
  for (const action of ['key', 'SIGINT', 'SIGTERM', 'SIGHUP', 'SIGQUIT']) {
    const signal = action === 'key' ? 'INT' : action.slice(3);
    const root = makePackage({ archives: { [system]: archive({ asb: program('asb', slowEnd(signal)) }) } });
    const { stdout, stderr } = spawnSync('python3', ['-I', '-c', terminal, action, process.execPath, path.join(root, 'scripts/asb.mjs'), 'run'],
      { encoding: 'utf8', env: environment(), timeout: 20_000 });
    assert.equal(stdout, 'first\nclean\n 0\n', `${action} ${stderr}`);
  }
});

test('the static program runs when the other one does not start on this system', () => {
  const root = makePackage({ archives: { [system]: archive({ asb: '#!/no/loader\n', 'asb-musl': program('musl') }) } });
  assert.equal(run(root, 'scripts/asb.mjs', ['list']).stdout, `musl [list]\n`);
  const launched = spawnSync(path.join(root, 'scripts/asb'), ['list'], { encoding: 'utf8', env: environment() });
  assert.equal(launched.stdout, 'musl [list]\n');
  const none = makePackage({ archives: { [system]: archive({ asb: '#!/no/loader\n', 'asb-musl': '#!/no/loader\n' }) } });
  assert.deepEqual(run(none, 'scripts/asb.mjs'), { status: 1, signal: null, stdout: '', stderr: 'The ASB program does not start on this system.\n' });
  assert.ok(!has(none, 'bin') && !has(none, 'bridge/bin'));
  isClean(none);
});

test('scripts/asb asks asb.mjs for the programs, or says that they are missing', () => {
  // An old Node.js, and one that does not start: the next place counts.
  const places = path.join(home, `places-${++number}`);
  for (const [name, text] of [['old/node', `exec '${process.execPath}' --import 'data:text/javascript,Object.defineProperty(process,"versions",{value:{node:"12.22.0"}})' "$@"`],
    ['broken/node', 'echo SyntaxError >&2; exit 1'], ['home/.local/bin/node', `exec '${process.execPath}' "$@"`]]) {
    mkdirSync(path.dirname(path.join(places, name)), { recursive: true });
    writeFileSync(path.join(places, name), `#!/bin/sh\n${text}\n`, { mode: 0o755 });
  }
  for (const folder of ['old', 'broken']) {
    const root = makePackage();
    const env = environment({ PATH: `${places}/${folder}:${process.env.PATH}`, HOME: path.join(places, 'home') });
    const { status, stdout, stderr } = spawnSync(path.join(root, 'scripts/asb'), ['one', 'two words'], { encoding: 'utf8', env });
    assert.deepEqual([status, stdout, stderr], [0, 'asb [one two words]\n', ''], folder);
    assert.ok(has(root, 'bin/asb'));
  }
});

test('a damaged archive or one with other names gives no program', () => {
  for (const [options, error] of [
    [{ hashes: { [system]: sha256('other') } }, `This file of the package is damaged: programs/${system}.tar.gz`],
    [{ list: '' }, `This file of the package is damaged: programs/${system}.tar.gz`],
    [{ list: '{"linux-' }, `This file of the package is damaged: programs/${system}.tar.gz`],
    [{ list: 'null' }, `This file of the package is damaged: programs/${system}.tar.gz`],
    [{ archives: { [system]: archive({ other: program('other') }) } }, 'The package has no programs for this system.'],
  ]) {
    const root = makePackage(options);
    const next = error.includes('damaged') ? '. Install ASB again: npm install -g --install-links "github:Jamir-boop/ASB#semver:^2"' : '';
    assert.deepEqual(run(root, 'scripts/asb.mjs'), { status: 1, signal: null, stdout: '', stderr: `${error}${next}\n` });
    assert.ok(!has(root, 'bin'));
    isClean(root);
  }
});

test('a folder that is no release never downloads', () => {
  const none = makePackage({ archives: {} });
  const source = makePackage({ saved: false, inModules: false });
  const damaged = ['', '{"linux-', 'null'].map((list) => makePackage({ saved: false, list }));
  for (const root of [none, source, ...damaged]) {
    const reply = run(root, 'scripts/asb.mjs', ['engine', 'start']);
    assert.equal(reply.status, 1);
    assert.match(reply.stderr, refused);
  }
  const other = makePackage({ archives: { 'plan9-x64': archive({ asb: program('asb') }) } });
  assert.equal(run(other, 'scripts/asb.mjs').stderr, `ASB has no programs for this system: ${system}.\n`);
});

test('a command that an agent or a board waits for never downloads, and a hook gives its neutral answer', () => {
  const root = makePackage({ saved: false });
  for (const args of [['agent', 'list'], ['bridge-process', 'relay'], ['codex-mcp'], ['codex-hook'], ['--follow'], ['/some/file.js'], ['agent', 'agy-hook', 'install'],
    ['agent', 'claude-hook', 'Stop']]) {
    assert.deepEqual(run(root, 'scripts/asb.mjs', args),
      { status: 1, signal: null, stdout: '', stderr: 'ASB has no programs yet. Run asb one time in a terminal to get them.\n' }, args.join(' '));
  }
  for (const [args, answer] of [[['agy-hook', 'PreToolUse'], '{"decision":"ask"}\n'], [['agy-hook', 'Stop'], '{}\n'], [['agy-title'], 'agy'], [['mcode-hook', 'Stop'], '{}\n']]) {
    assert.deepEqual(run(root, 'scripts/asb.mjs', ['agent', ...args]), { status: 0, signal: null, stdout: answer, stderr: '' });
  }
  assert.ok(!has(root, 'bin'));
});

test('a package folder of another user gives the command that repairs it', () => {
  // Nothing is closed for root.
  if (process.getuid() === 0) return;
  for (const saved of [true, false]) {
    const root = makePackage({ saved });
    chmodSync(root, 0o555);
    try {
      const reply = run(root, 'scripts/asb.mjs', ['open']);
      assert.equal(reply.status, 1);
      assert.equal(reply.stderr, `ASB has no programs yet, and you cannot write to its folder. Run this one time in a terminal: sudo "${process.execPath}" "${root}/scripts/asb.mjs" --help\n`);
    } finally { chmodSync(root, 0o755); }
  }
});

test('the npm install always succeeds', () => {
  const env = { npm_lifecycle_event: 'postinstall' };
  const { scripts } = JSON.parse(readFileSync(path.join(repository, 'package.json'), 'utf8'));
  assert.equal(scripts.postinstall, 'node scripts/asb.mjs asb-features');
  const reply = run(makePackage({ archives: {} }), 'scripts/asb.mjs', ['asb-features'], { env });
  assert.equal(reply.status, 0);
  assert.match(reply.stderr, refused);
  const failing = makePackage({ archives: { [system]: archive({ asb: program('asb', 'exit 3') }) } });
  assert.equal(run(failing, 'scripts/asb.mjs', ['asb-features'], { env }).status, 0);
  assert.equal(run(failing, 'scripts/asb.mjs', ['asb-features']).status, 3);
});

const RELEASE = `https://github.com/Jamir-boop/ASB/releases/download/v${version}`;
// A release server with its own certificate. `answer(name, response)` gives a file; the result has the names that the scripts asked for.
async function release(answer, use) {
  const [key, cert] = ['key.pem', 'cert.pem'].map((name) => path.join(home, name));
  if (!existsSync(cert)) {
    execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes', '-days', '2', '-subj', '/CN=localhost',
      '-addext', 'subjectAltName=IP:127.0.0.1', '-keyout', key, '-out', cert], { stdio: 'ignore' });
  }
  const asked = [];
  const server = https.createServer({ key: readFileSync(key), cert: readFileSync(cert) }, (request, response) => {
    const name = request.url.slice(1);
    asked.push(name);
    answer(name, response);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = `https://127.0.0.1:${server.address().port}`;
  // The scripts have no other address, so the test gives another `https.get`, also to the process for the archives of the other systems.
  const start = (root, args, { body = '', ...env } = {}) => spawn(process.execPath, [path.join(root, 'scripts/asb.mjs'), ...args], {
    stdio: ['ignore', 'pipe', 'pipe'],
    env: environment({ NODE_EXTRA_CA_CERTS: cert, ...preload(`const { get } = https; https.get = (url, ...rest) => {
      if (url.startsWith('${RELEASE}/')) return get(url.replace('${RELEASE}', '${address}'), ...rest);
      if (!url.startsWith('${address}/') && !url.startsWith('https://127.0.0.1:1/')) throw new Error(url);
      return get(url, ...rest); };
      ${body}`), ...env }) });
  const get = async (...args) => {
    const child = start(...args);
    const reply = { stdout: '', stderr: '' };
    for (const name of ['stdout', 'stderr']) child[name].on('data', (chunk) => { reply[name] += chunk; });
    const [status] = await once(child, 'close');
    return { status, ...reply };
  };
  try { await use({ get, start, asked }); } finally { server.closeAllConnections(); server.close(); }
}

test('an npm install from GitHub gets the programs of all systems one time', async () => {
  const other = archive({ 'asb.exe': 'other' });
  const own = archive({ asb: program('asb') });
  const files = { [`${system}.tar.gz`]: own, 'win32-x64.tar.gz': other };
  await release((name, response) => {
    // As GitHub: the release names another address.
    if (name.startsWith('files/')) response.end(files[name.slice(6)]);
    else response.writeHead(302, { location: `files/${name}` }).end();
  }, async ({ get, asked }) => {
    const root = makePackage({ archives: { [system]: own, 'win32-x64': other }, saved: false });
    // Three starts at the same time download one time.
    const replies = await Promise.all([1, 2, 3].map((id) => get(root, [`start${id}`])));
    replies.forEach((reply, index) => assert.deepEqual([reply.status, reply.stdout], [0, `asb [start${index + 1}]\n`], reply.stderr));
    assert.deepEqual(replies.map((reply) => reply.stderr).filter(Boolean), [`ASB gets its programs one time from ${RELEASE}/\n`]);
    await until(() => has(root, 'programs/win32-x64.tar.gz'));
    assert.deepEqual([...asked].sort(), Object.keys(files).flatMap((name) => [name, `files/${name}`]).sort());
    for (const [name, bytes] of Object.entries(files)) assert.deepEqual(readFileSync(path.join(root, 'programs', name)), bytes);
    await until(() => readdirSync(root).every((name) => !name.startsWith('.')));
    assert.equal((await get(root, ['open'])).stderr, '');
    assert.equal(asked.length, 4);
  });
});

test('a download that fails leaves nothing and says what to do', async () => {
  const own = archive({ asb: program('asb') });
  for (const [answer, reason] of [
    [(name, response) => response.end('other bytes'), 'The file is not the one of this version.'],
    [(name, response) => response.writeHead(404).end(), 'The server answers with the code 404.'],
    [(name, response) => response.writeHead(302, { location: 'http://127.0.0.1:1/x' }).end(), 'The server names an address without HTTPS.'],
    [(name, response) => response.writeHead(302, { location: name }).end(), 'The server answers with the code 302.'],
    [(name, response) => { response.writeHead(200, { 'content-length': own.length }); response.write(own.subarray(0, 50)); setTimeout(() => response.destroy(), 50); }, 'aborted.'],
  ]) {
    await release(answer, async ({ get }) => {
      const root = makePackage({ archives: { [system]: own }, saved: false });
      const text = `ASB gets its programs one time from ${RELEASE}/\nASB cannot get its programs from ${RELEASE}/${system}.tar.gz: ${reason} Try again, or run: npm install -g ${RELEASE}/agent-switch-board-${version}.tgz\n`;
      assert.deepEqual(await get(root, ['open']), { status: 1, stdout: '', stderr: text });
      assert.deepEqual(readdirSync(path.join(root, 'programs')), ['sha256.json']);
      assert.ok(!has(root, 'bin'));
      isClean(root);
      assert.equal((await get(root, ['asb-features'], { npm_lifecycle_event: 'postinstall' })).status, 0);
    });
  }
});

test('the archive of another system is not necessary, and an unknown certificate is refused', async () => {
  const own = archive({ asb: program('asb') });
  await release((name, response) => { if (name === `${system}.tar.gz`) response.end(own); else response.writeHead(500).end(); }, async ({ get }) => {
    const root = makePackage({ archives: { [system]: own, 'win32-x64': own }, saved: false });
    assert.equal((await get(root, ['open'], { NODE_EXTRA_CA_CERTS: '' })).status, 1);
    assert.ok(!has(root, 'bin'));
    assert.equal((await get(root, ['open'])).status, 0);
    assert.deepEqual(readdirSync(path.join(root, 'programs')).sort(), [`${system}.tar.gz`, 'sha256.json'].sort());
  });
});

test('a start does not wait for the archives of the other systems, and they come later', async () => {
  const own = archive({ asb: program('asb') });
  const waiting = [];
  await release((name, response) => { if (name === `${system}.tar.gz`) response.end(own); else waiting.push(response); }, async ({ get }) => {
    for (const args of [['open'], ['asb-features']]) {
      const root = makePackage({ archives: { [system]: own, 'win32-x64': own }, saved: false });
      const reply = await get(root, args, { npm_lifecycle_event: args[0] === 'open' ? '' : 'postinstall' });
      assert.deepEqual([reply.status, reply.stdout], [0, `asb [${args}]\n`]);
      assert.ok(!has(root, 'programs/win32-x64.tar.gz'));
      await until(() => waiting.length);
      waiting.pop().end(own);
      await until(() => has(root, 'programs/win32-x64.tar.gz'));
      await until(() => readdirSync(root).every((name) => !name.startsWith('.')));
    }
  });
});

test('an archive that comes after npm installed another version is not kept', async () => {
  const own = archive({ asb: program('asb') });
  const other = archive({ 'asb.exe': 'other' });
  let answer;
  await release((name, response) => { if (name === `${system}.tar.gz`) response.end(own); else answer = response; }, async ({ start }) => {
    const root = makePackage({ archives: { [system]: own, 'win32-x64': other }, saved: false });
    const child = start(root, ['get-other-archives']);
    await until(() => answer);
    writeFileSync(path.join(root, 'programs/sha256.json'), JSON.stringify({ [system]: sha256(own), 'win32-x64': sha256('next version') }));
    answer.end(other);
    assert.deepEqual(await once(child, 'exit'), [0, null]);
    assert.deepEqual(readdirSync(path.join(root, 'programs')), ['sha256.json']);
    isClean(root);
  });
});

test('a start that stood still during its download leaves the download of another start alone', async () => {
  const own = archive({ asb: program('asb') });
  for (const isLost of [false, true]) {
    const answers = [];
    await release((name, response) => answers.push(response), async ({ start, asked }) => {
      const root = makePackage({ archives: { [system]: own }, saved: false });
      const run = () => {
        const child = start(root, ['open']);
        const reply = { child, stdout: '', stderr: '' };
        for (const name of ['stdout', 'stderr']) child[name].on('data', (chunk) => { reply[name] += chunk; });
        reply.end = once(child, 'close');
        return reply;
      };
      const first = run();
      await until(() => answers.length === 1);
      first.child.kill('SIGSTOP');
      execFileSync('touch', ['-d', '1 minute ago', path.join(root, '.download')]);
      const second = run();
      await until(() => answers.length === 2);
      // The first one goes on, with its file or with a lost connection, while the second one downloads.
      if (isLost) answers[0].destroy(); else answers[0].end(own);
      first.child.kill('SIGCONT');
      if (isLost) await delay(1500); else await first.end;
      assert.ok(has(root, '.download'));
      answers[1].end(own);
      for (const { child, end, stdout, stderr } of [first, second]) {
        await end;
        assert.equal(child.exitCode, 0, stderr);
        assert.doesNotMatch(stderr, /cannot get/);
      }
      assert.deepEqual([asked.length, first.stdout, second.stdout], [2, ...[1, 2].map(() => `asb [open]\n`)]);
      isClean(root);
    });
  }
});

test('a start that was killed does not stop the next one', async () => {
  const own = archive({ asb: program('asb') });
  await release((name, response) => response.end(own), async ({ get }) => {
    const root = makePackage({ archives: { [system]: own }, saved: false });
    mkdirSync(path.join(root, '.download'));
    execFileSync('touch', ['-d', '1 minute ago', path.join(root, '.download')]);
    assert.equal((await get(root, ['open'])).status, 0);
    isClean(root);
  });
});

test('of all starts that see the folder of a killed start, one downloads', async () => {
  const own = archive({ asb: program('asb') });
  await release((name, response) => setTimeout(() => response.end(own), 300), async ({ get, asked }) => {
    const root = makePackage({ archives: { [system]: own }, saved: false });
    mkdirSync(path.join(root, '.download'));
    execFileSync('touch', ['-d', '1 minute ago', path.join(root, '.download')]);
    // Each start waits here until all of them saw the time of the old folder.
    const seen = path.join(home, `seen-${++number}`);
    mkdirSync(seen);
    const body = `const { statSync } = fs; let isFirst = true;
      fs.statSync = (file, options) => { const info = statSync(file, options);
        if (isFirst && String(file).endsWith('.download')) { isFirst = false; fs.writeFileSync('${seen}/' + process.pid, ''); for (let turn = 0; turn < 500 && fs.readdirSync('${seen}').length < 4; turn += 1) sleep(10); }
        return info; };`;
    const replies = await Promise.all([1, 2, 3, 4].map(() => get(root, ['open'], { body })));
    assert.deepEqual(replies.map((reply) => [reply.status, reply.stdout]), replies.map(() => [0, `asb [open]\n`]), JSON.stringify(replies));
    assert.equal(asked.length, 1);
    isClean(root);
  });
});

test('a signal during the download leaves nothing', async () => {
  const own = archive({ asb: program('asb') });
  await release((name, response) => { response.writeHead(200, { 'content-length': own.length }); response.write(own.subarray(0, 50)); }, async ({ asked, start }) => {
    for (const signal of ['SIGTERM', 'SIGINT', 'SIGHUP', 'SIGQUIT']) {
      const root = makePackage({ archives: { [system]: own }, saved: false });
      asked.length = 0;
      const child = start(root, ['open']);
      while (!asked.length && child.exitCode === null) await delay(10);
      child.kill(signal);
      await once(child, 'exit');
      assert.equal(child.signalCode, signal);
      assert.deepEqual(readdirSync(path.join(root, 'programs')), ['sha256.json']);
      isClean(root);
    }
  });
});
