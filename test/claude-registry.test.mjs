import test from 'node:test';
import assert from 'node:assert/strict';
import { promises as fs, appendFileSync, renameSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { liveClaudeProcessesChanged, processStart, readClaudeAppApprovals, readLiveClaudeRegistry, readLiveClaudeRegistryFolder } from '../src/claude-registry.mjs';

// The Windows registry rules, asked for with the windows option: synthetic records and an injected isAlive, on any OS
// (test/windows-tests.json).
const SESSION = '11111111-1111-4111-8111-111111111111';
const PIPE = `\\\\.\\pipe\\LOCAL\\cc-msg-${'ab'.repeat(16)}`;
const LIVE = new Set([101, 102, 103, 104, 105, 106, 107, 108, 109]);
const isAlive = (pid) => LIVE.has(pid);

test('the process-only check detects a dead or reused Linux PID and a removed Windows pipe', async () => {
  const record = { pid: 101, procStart: '123', messagingSocketPath: PIPE };
  assert.equal(await liveClaudeProcessesChanged([record], { processStarted: async () => '123' }), false);
  for (const start of [null, '124']) assert.equal(await liveClaudeProcessesChanged([record], { processStarted: async () => start }), true);
  const options = { windows: true, isAlive, listPipes: async () => [PIPE.slice(9)] };
  assert.equal(await liveClaudeProcessesChanged([record], options), false);
  assert.equal(await liveClaudeProcessesChanged([record], { ...options, listPipes: async () => [] }), true);
  assert.equal(await liveClaudeProcessesChanged([record], { ...options, isAlive: () => false }), true);
  assert.equal(await liveClaudeProcessesChanged([record], { ...options, listPipes: async () => { throw new Error('Unavailable'); } }), false);
});

test('the Windows rules keep a live pipe record with its recorded start and drop everything else', async (t) => {
  const root = mkdtempSync(path.join(tmpdir(), 'asb-registry-'));
  const allocations = [];
  const alloc = Buffer.alloc;
  t.mock.method(Buffer, 'alloc', (size, ...args) => { allocations.push(size); return alloc(size, ...args); });
  const write = (pid, fields = {}) => writeFileSync(path.join(root, `${pid}.json`), JSON.stringify({ pid, sessionId: SESSION, name: 'synthetic',
    procStart: '133000000000000000', peerProtocol: 1, messagingSocketPath: PIPE, entrypoint: 'cli', ...fields }));
  try {
    write(101);
    const recordBytes = (await fs.stat(path.join(root, '101.json'))).size;
    write(102, { messagingSocketPath: '/synthetic/s/102.sock' });
    write(103, { messagingSocketPath: PIPE, peerProtocol: 2 });
    write(200);
    write(104, { procStart: 133000000000000000 });
    write(105, { procStart: '13300000000000000x' });
    write(106, { procStart: '1'.repeat(21) });
    writeFileSync(path.join(root, '107.json'), JSON.stringify({ pid: 107, sessionId: SESSION, name: 'synthetic', procStart: '1' }) + ' '.repeat(256 * 1024));
    mkdirSync(path.join(root, '108.json'));
    // A link to a valid record outside the folder. Symbolic links need extra rights on Windows.
    if (process.platform !== 'win32') {
      mkdirSync(path.join(root, 'outside'));
      writeFileSync(path.join(root, 'outside', '109.json'), JSON.stringify({ pid: 109, sessionId: SESSION, name: 'synthetic', procStart: '1' }));
      symlinkSync(path.join(root, 'outside', '109.json'), path.join(root, '109.json'));
    }
    // An injected pipe list, so a Windows runner does not read its real pipes.
    const records = await readLiveClaudeRegistry([root], { windows: true, isAlive, listPipes: async () => [PIPE.slice(9)] });
    assert.deepEqual(records.map((record) => [record.pid, record.procStart, record.messagingSocketPath]).sort(),
      [[101, '133000000000000000', PIPE], [102, '133000000000000000', undefined], [103, '133000000000000000', undefined]]);
    assert.ok(allocations.includes(recordBytes + 1));
    assert.ok(!allocations.includes(256 * 1024 + 1));
    if (process.platform === 'win32') assert.deepEqual(await readLiveClaudeRegistry([root], { isAlive }), []);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('a registry record that grows after its stat is refused', async (t) => {
  const root = mkdtempSync(path.join(tmpdir(), 'asb-registry-growth-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const file = path.join(root, '101.json');
  writeFileSync(file, JSON.stringify({ pid: 101, sessionId: SESSION, name: 'synthetic', procStart: '1' }));
  const open = fs.open;
  t.mock.method(fs, 'open', async (...args) => {
    const handle = await open(...args);
    const stat = handle.stat.bind(handle);
    t.mock.method(handle, 'stat', async () => {
      const info = await stat();
      appendFileSync(file, ' ');
      return info;
    });
    return handle;
  });
  assert.deepEqual(await readLiveClaudeRegistry([root], { windows: true, isAlive, listPipes: async () => [] }), []);
});

test('on Windows a record with a message pipe counts only while its pipe is listed, and a list failure keeps the PID rule', async (t) => {
  const root = mkdtempSync(path.join(tmpdir(), 'asb-registry-pipes-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const listed = `\\\\.\\pipe\\LOCAL\\cc-msg-${'cd'.repeat(16)}`;
  const missing = `\\\\.\\pipe\\LOCAL\\cc-msg-${'ef'.repeat(16)}`;
  const write = (pid, fields) => writeFileSync(path.join(root, `${pid}.json`), JSON.stringify({ pid, sessionId: SESSION, name: 'synthetic',
    procStart: '133000000000000000', peerProtocol: 1, ...fields }));
  write(301, { messagingSocketPath: listed });
  write(302, { messagingSocketPath: missing });
  write(303, {});
  const pids = async (listPipes) => (await readLiveClaudeRegistry([root], { windows: true, isAlive: () => true, listPipes }))
    .map((record) => record.pid).sort();
  // The names come without `\\.\pipe\`, in other letter case than the record.
  assert.deepEqual(await pids(async () => ['other', `local\\CC-MSG-${'CD'.repeat(16)}`]), [301, 303]);
  assert.deepEqual(await pids(async () => { throw Object.assign(new Error('synthetic'), { code: 'EACCES' }); }), [301, 302, 303]);
});

test('a registry record with the same file stat is parsed once, and its process check runs at each read', {
  skip: process.platform !== 'linux',
}, async (t) => {
  const root = mkdtempSync(path.join(tmpdir(), 'asb-registry-reuse-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { env: {}, stdio: 'ignore' });
  t.after(async () => { if (child.exitCode === null && child.signalCode === null) { child.kill(); await once(child, 'exit'); } });
  await once(child, 'spawn');
  const file = path.join(root, `${child.pid}.json`);
  const write = async (name) => writeFileSync(file, JSON.stringify({ pid: child.pid, sessionId: SESSION, name,
    procStart: await processStart(child.pid), entrypoint: 'cli' }));
  await write('made-up-a');
  // A record that changed in the last 2 s is read again (coarse file times).
  const now = () => Date.now() + 2_100;
  const opens = [];
  const open = fs.open;
  t.mock.method(fs, 'open', (target, ...args) => { if (target === file) opens.push(target); return open(target, ...args); });
  const names = async () => (await readLiveClaudeRegistry([root], { now })).map((record) => record.name);
  assert.deepEqual(await names(), ['made-up-a']);
  assert.deepEqual(await names(), ['made-up-a']);
  assert.equal(opens.length, 1);
  await write('made-up-b');
  await fs.utimes(file, 1, 1); // Make the same-size rewrite visible even on a coarse clock.
  assert.deepEqual(await names(), ['made-up-b']);
  assert.equal(opens.length, 2);
  // The process ends with no change of its record file.
  child.kill();
  await once(child, 'exit');
  assert.deepEqual(await names(), []);
});

const APP_SESSION = 'local_aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee';
const OTHER_APP_SESSION = 'local_bbbbbbbb-cccc-4ddd-8eee-ffffffffffff';
const REQUEST = '11111111-2222-4333-8444-555555555555';
const OTHER_REQUEST = '22222222-3333-4444-8555-666666666666';
const approvalTime = '2026-10-25 07:55:48';
const approvalAtMs = new Date(2026, 9, 25, 7, 55, 48).getTime();
const approvalLine = (id = REQUEST, session = APP_SESSION, tool = 'browser:left_click') =>
  `${approvalTime} [info] Emitted tool permission request ${id} for ${tool} in session ${session}\n`;
function approvalFixture(t) {
  const appDir = mkdtempSync(path.join(tmpdir(), 'asb-approvals-'));
  t.after(() => rmSync(appDir, { recursive: true, force: true }));
  mkdirSync(path.join(appDir, 'logs'));
  return { file: path.join(appDir, 'logs', 'main.log'), read: () => readClaudeAppApprovals(appDir) };
}

test('app approvals return only the tool and local time of the newest open request per session', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine() + approvalLine(OTHER_REQUEST, APP_SESSION, 'Read').replace('07:55:48', '07:55:49'));
  assert.deepEqual(await read(), new Map([[APP_SESSION, { tool: 'Read', atMs: approvalAtMs + 1000 }]]));
  appendFileSync(file, `${approvalTime} [info] Received permission response for ${OTHER_REQUEST}: once (tool: Read)\n`);
  const result = await read();
  assert.deepEqual(result, new Map([[APP_SESSION, { tool: 'browser:left_click', atMs: approvalAtMs }]]));
  assert.deepEqual(Object.keys(result.get(APP_SESSION)).sort(), ['atMs', 'tool']);
  result.get(APP_SESSION).tool = 'changed';
  assert.equal((await read()).get(APP_SESSION).tool, 'browser:left_click');
});

test('both app response forms close requests for known and unknown decisions', async (t) => {
  for (const decision of ['once', 'always', 'deny', 'cancelled']) {
    for (const response of [
      `Received permission response for ${REQUEST}: ${decision} (tool: browser:left_click)`,
      `LocalSessions.respondToToolPermission: requestId=${REQUEST}, decision=${decision}, hasUpdatedInput=true`,
    ]) {
      const { file, read } = approvalFixture(t);
      writeFileSync(file, approvalLine());
      assert.equal((await read()).size, 1);
      appendFileSync(file, `${approvalTime} [info] ${response}\n`);
      assert.equal((await read()).size, 0);
    }
  }
});

const appLog = (text) => `${approvalTime} [info] ${text}\n`;

test('a finished app quit closes all approvals only at willQuit, and CRLF line ends work', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, (approvalLine() + approvalLine(OTHER_REQUEST, OTHER_APP_SESSION, 'Bash')).replaceAll('\n', '\r\n'));
  assert.equal((await read()).size, 2);
  for (const text of ['beforeQuit: handler fired, going down',
    'beforeQuit: handler is not yet run, preventing quit and cleaning things up',
    'Successully ran all onQuitCleanup handlers, marking readyForQuit', 'beforeQuit: handler fired, going down',
    'beforeQuit: handler is ready for quit, so quitting']) {
    appendFileSync(file, appLog(text).replace('\n', '\r\n'));
    assert.equal((await read()).size, 2, text);
  }
  appendFileSync(file, appLog('willQuit: handler fired, going down').replace('\n', '\r\n'));
  assert.equal((await read()).size, 0);
  appendFileSync(file, appLog('willQuit: handler is ready for quit, so quitting'));
  assert.equal((await read()).size, 0);
});

test('a vetoed quit and a second app launch keep the approvals open', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine());
  for (const text of ['beforeQuit: handler fired, going down', 'beforeQuit: vetoed by before-quit interceptor',
    'Not main instance, returning early from app ready', "Quit requested before 'ready'; not creating the main window"]) {
    appendFileSync(file, appLog(text));
    assert.equal((await read()).size, 1, text);
  }
});

test('an aborted app approval closes its request only', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine() + approvalLine(OTHER_REQUEST, OTHER_APP_SESSION, 'Bash'));
  appendFileSync(file, appLog(`Permission request ${OTHER_REQUEST} for Bash aborted`));
  assert.deepEqual([...(await read()).keys()], [APP_SESSION]);
  appendFileSync(file, appLog(`Permission request ${REQUEST} for browser:left_click aborted later`));
  assert.deepEqual([...(await read()).keys()], [APP_SESSION]);
  appendFileSync(file, appLog(`Permission request ${REQUEST} for browser:left_click aborted`));
  assert.equal((await read()).size, 0);
});

test('app tool names have 1 to 128 characters', async (t) => {
  const tool66 = `mcp__${'a'.repeat(8)}-bbbb-4ccc-8ddd-${'e'.repeat(12)}__${'n'.repeat(23)}`;
  assert.equal(tool66.length, 66);
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine(REQUEST, APP_SESSION, tool66) + approvalLine(OTHER_REQUEST, OTHER_APP_SESSION, 'x'.repeat(129)));
  assert.deepEqual(await read(), new Map([[APP_SESSION, { tool: tool66, atMs: approvalAtMs }]]));
  appendFileSync(file, approvalLine(OTHER_REQUEST, OTHER_APP_SESSION, 'x'.repeat(128)));
  assert.equal((await read()).size, 2);
});

test('a request emitted twice and answered once is closed', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine() + approvalLine());
  assert.equal((await read()).size, 1);
  appendFileSync(file, appLog(`Received permission response for ${REQUEST}: once (tool: browser:left_click)`));
  assert.equal((await read()).size, 0);
});

test('formatChanged shows responses with no request lines since the last reset', async (t) => {
  const { file, read } = approvalFixture(t);
  const received = (id) => appLog(`Received permission response for ${id}: once (tool: Bash)`);
  writeFileSync(file, received(REQUEST) + received(OTHER_REQUEST));
  assert.equal((await read()).formatChanged, false);
  appendFileSync(file, received(REQUEST));
  assert.equal((await read()).formatChanged, true);
  appendFileSync(file, approvalLine());
  assert.equal((await read()).formatChanged, false);
});

test('app approval lines wait for their final newline across appends', async (t) => {
  const { file, read } = approvalFixture(t);
  const line = approvalLine();
  writeFileSync(file, line.slice(0, 19));
  assert.equal((await read()).size, 0);
  appendFileSync(file, line.slice(19, -1));
  assert.equal((await read()).size, 0);
  appendFileSync(file, '\n');
  assert.equal((await read()).size, 1);
  assert.equal((await read()).size, 1);
});

test('truncation and replacement clear previous app approvals', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine() + 'unrelated padding\n'.repeat(10));
  assert.equal((await read()).size, 1);
  writeFileSync(file, approvalLine(OTHER_REQUEST, OTHER_APP_SESSION, 'Read'));
  assert.deepEqual([...(await read()).keys()], [OTHER_APP_SESSION]);
  renameSync(file, `${file}.old`);
  writeFileSync(file, approvalLine());
  assert.deepEqual([...(await read()).keys()], [APP_SESSION]);
});

test('an app log rewritten in place with a longer different line clears previous app approvals', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine(OTHER_REQUEST, OTHER_APP_SESSION, 'Read'));
  assert.deepEqual([...(await read()).keys()], [OTHER_APP_SESSION]);
  writeFileSync(file, approvalLine());
  assert.deepEqual([...(await read()).keys()], [APP_SESSION]);
});

test('unrelated and malformed app log lines cannot open or close approvals', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, [
    'Starting app\n', `prefix ${approvalLine()}`, approvalLine().replace(' [info]', ' [debug]'),
    approvalLine(REQUEST, 'local_not-a-uuid'), approvalLine(REQUEST.replace('1', 'A')),
    approvalLine(REQUEST, APP_SESSION, 'x'.repeat(129)), approvalLine(REQUEST, APP_SESSION, 'browser:bad/tool'),
    `${approvalTime} [info] unrelated object { address: "https://example.invalid" }\n`,
  ].join(''));
  assert.deepEqual(await read(), new Map());
  appendFileSync(file, approvalLine());
  appendFileSync(file, `prefix ${approvalTime} [info] willQuit: handler fired, going down\n`);
  assert.equal((await read()).size, 1);
});

test('missing app logs and read errors return an empty map', async (t) => {
  const { file, read } = approvalFixture(t);
  assert.deepEqual(await read(), new Map());
  mkdirSync(file);
  assert.deepEqual(await read(), new Map());
});

test('the initial app log window skips old requests and its first partial line', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine() + 'x'.repeat(1024 * 1024) + '\n' + approvalLine(OTHER_REQUEST, OTHER_APP_SESSION, 'ExitPlanMode'));
  assert.deepEqual(await read(), new Map([[OTHER_APP_SESSION, { tool: 'ExitPlanMode', atMs: approvalAtMs }]]));
});

test('an app log jump over 4 MiB resets the read window and open approvals', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, approvalLine());
  assert.equal((await read()).size, 1);
  appendFileSync(file, 'x'.repeat(4 * 1024 * 1024) + '\n' + approvalLine(OTHER_REQUEST, OTHER_APP_SESSION));
  assert.deepEqual([...(await read()).keys()], [OTHER_APP_SESSION]);
});

test('the app log keeps at most 256 open requests and drops the oldest', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, Array.from({ length: 257 }, (_, i) => {
    const uuid = `${i.toString(16).padStart(8, '0')}-2222-4333-8444-555555555555`;
    return approvalLine(uuid, `local_${uuid}`);
  }).join(''));
  const result = await read();
  assert.equal(result.size, 256);
  assert.equal(result.has('local_00000000-2222-4333-8444-555555555555'), false);
  assert.equal(result.has('local_00000100-2222-4333-8444-555555555555'), true);
});

test('each public app line form works when its fields or CRLF are split across reads', async (t) => {
  const lines = [approvalLine(),
    `${approvalTime} [info] Received permission response for ${REQUEST}: always (tool: browser:left_click)\n`,
    `${approvalTime} [info] LocalSessions.respondToToolPermission: requestId=${REQUEST}, decision=deny, hasUpdatedInput=false\n`,
    `${approvalTime} [info] Permission request ${REQUEST} for browser:left_click aborted\n`,
    `${approvalTime} [info] willQuit: handler fired, going down\n`];
  for (const [index, line] of lines.entries()) {
    const crlf = line.replace('\n', '\r\n');
    for (const split of [7, 30, 55, crlf.length - 1].filter((at) => at < crlf.length)) {
      const { file, read } = approvalFixture(t);
      writeFileSync(file, index ? approvalLine() : '');
      await read();
      appendFileSync(file, crlf.slice(0, split));
      assert.equal((await read()).size, index ? 1 : 0);
      appendFileSync(file, crlf.slice(split));
      assert.equal((await read()).size, index ? 0 : 1, `${index}, split ${split}`);
    }
  }
});

test('an unrelated unfinished line is discarded through its newline', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, `${approvalTime} [info] unrelated object https://example.invalid/`);
  assert.equal((await read()).size, 0);
  appendFileSync(file, approvalLine());
  assert.equal((await read()).size, 0);
  appendFileSync(file, approvalLine());
  assert.equal((await read()).size, 1);
});

test('the live registry cache holds 256 folders and evicts only an older one at the 257th', async (t) => {
  const root = mkdtempSync(path.join(tmpdir(), 'asb-registry-folders-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const paths = Array.from({ length: 257 }, (_, index) => path.join(root, String(index)));
  for (const folder of paths) mkdirSync(folder);
  const realpath = fs.realpath;
  t.mock.method(fs, 'realpath', realpath);
  await readLiveClaudeRegistryFolder(paths[0], { fileScan: { unchanged: () => false } });
  // Linux makes two realpath calls for each new folder, and Windows makes one.
  const each = fs.realpath.mock.calls.length;
  assert.ok(each > 0);
  for (let index = 1; index < 256; index++) await readLiveClaudeRegistryFolder(paths[index]);
  assert.equal(fs.realpath.mock.calls.length, 256 * each);
  // All first 256 paths are still cached. Reuse does not call realpath or parse a record again.
  await readLiveClaudeRegistryFolder(paths[0], { fileScan: { unchanged: () => true } });
  assert.equal(fs.realpath.mock.calls.length, 256 * each);
  await readLiveClaudeRegistryFolder(paths[256]);
  assert.equal(fs.realpath.mock.calls.length, 257 * each);
});

test('a reset window without a newline still drops its partial first line on the next read', async (t) => {
  const { file, read } = approvalFixture(t);
  writeFileSync(file, 'x'.repeat(1024 * 1024 + 20));
  assert.equal((await read()).size, 0);
  assert.equal((await read()).size, 0);
  appendFileSync(file, approvalLine());
  assert.equal((await read()).size, 0);
  appendFileSync(file, approvalLine(OTHER_REQUEST, OTHER_APP_SESSION));
  assert.deepEqual([...(await read()).keys()], [OTHER_APP_SESSION]);
});
