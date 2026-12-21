import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import os from 'node:os';
import { createOpenLimit, liveSessionProcess, resumeProgram, resumeSession } from '../src/session-resume.mjs';
import { PI_SESSION_FILE } from '../src/pi-data.mjs';

const row = { provider: 'codex', cwd: '/some folder', externalId: '01234567-89ab-cdef-0123-456789abcdef' };
const io = { procDir: os.homedir(), platform: 'linux', stat: async () => ({ isDirectory: () => true }), findExecutable: (name) => `/bin/${name}` };
for (const [provider, name, action, extra] of [
  ['claude-desktop-code', 'claude', '--resume', { CLAUDE_CONFIG_DIR: '/profile' }],
  ['codex', 'codex', 'resume', { CODEX_HOME: '/profile' }], ['antigravity', 'agy', '--conversation', {}],
]) test(`${name}: fixed argv, no permission flags, and source environment`, async () => {
  let unref = false;
  const spawn = (...args) => {
    assert.deepEqual(args, ['/bin/kitty', ['--directory', row.cwd, `/bin/${name}`, action, row.externalId],
      { env: { ...process.env, ...extra }, detached: true, stdio: 'ignore' }]);
    const child = new EventEmitter();
    child.unref = () => { unref = true; };
    queueMicrotask(() => child.emit('spawn'));
    return child;
  };
  assert.equal((await resumeSession({ ...row, provider }, '/profile', { ...io, spawn })).result, 'opened');
  assert.ok(unref);
});

test('claude: the default ~/.claude source resumes without CLAUDE_CONFIG_DIR, so Claude reads ~/.claude.json', async () => {
  const homeDir = '/home/someone';
  const envs = [];
  const spawn = (_binary, _args, { env }) => {
    envs.push(env);
    const child = new EventEmitter();
    child.unref = () => {};
    queueMicrotask(() => child.emit('spawn'));
    return child;
  };
  const claudeRow = { ...row, provider: 'claude-desktop-code' };
  for (const dataDir of ['/home/someone/.claude', '/home/someone/.claude/']) {
    assert.equal((await resumeSession(claudeRow, dataDir, { ...io, homeDir, spawn })).result, 'opened');
  }
  assert.equal((await resumeSession(claudeRow, '/home/someone/.claude-proxy', { ...io, homeDir, spawn })).result, 'opened');
  assert.deepEqual(envs.map((env) => Object.hasOwn(env, 'CLAUDE_CONFIG_DIR') ? env.CLAUDE_CONFIG_DIR : null),
    [null, null, '/home/someone/.claude-proxy']);
});

test('resume refuses invalid IDs, folders, platforms, and missing programs', async () => {
  for (const [patch, options, message] of [
    [{ externalId: '--yolo' }, {}, 'ASB cannot open this session.'],
    [{ cwd: 'relative' }, {}, 'The session folder is gone.'],
    [{}, { stat: async () => { throw new Error(); } }, 'The session folder is gone.'],
    [{}, { stat: () => ({ isDirectory: () => false }) }, 'The session folder is gone.'],
    [{}, { platform: 'win32' }, 'CLI resume needs kitty on Linux.'],
    [{}, { findExecutable: () => '' }, 'kitty is not installed.'],
    [{}, { findExecutable: (name) => name === 'kitty' ? '/kitty' : '' }, 'codex is not installed.'],
  ]) assert.deepEqual(await resumeSession({ ...row, ...patch }, '/profile', { ...io, ...options, spawn: assert.fail }), { result: 'refused', message });
});

test('one pending per reference and three successful opens per rolling minute', async () => {
  let now = 0;
  const limit = createOpenLimit(() => now);
  const opened = () => ({ result: 'opened' });
  const pending = limit('a', opened);
  assert.equal((await limit('a', assert.fail)).code, 'busy');
  await pending;
  assert.equal((await limit('a', () => { throw Error('/secret'); })).result, 'refused');
  for (const ref of ['b', 'c']) assert.deepEqual(await limit(ref, opened), opened());
  now = 59_999;
  assert.deepEqual(await limit('d', assert.fail), { result: 'refused', code: 'busy', message: 'busy' });
  now++;
  assert.deepEqual(await limit('d', opened), opened());
});

test('only a process of this user with the exact binary and ID prevents a second writer', { skip: process.platform === 'win32' && 'needs /proc' }, async (t) => {
  const procDir = await mkdtemp(path.join(os.tmpdir(), 'fake-proc-'));
  t.after(() => rm(procDir, { force: true, recursive: true }));
  await mkdir(path.join(procDir, '100'));
  await mkdir(path.join(procDir, '101'));
  const cmdline = path.join(procDir, '101', 'cmdline');
  const options = { procDir, uid: process.getuid() };
  for (const args of [['/bin/claude-extra', row.externalId], ['claude', `prefix${row.externalId}`], ['codex', row.externalId]]) {
    await writeFile(cmdline, args.join('\0'));
    assert.equal(await liveSessionProcess('claude', row.externalId, options), false);
  }
  await writeFile(cmdline, ['node', '/bin/claude', '--resume', row.externalId.toUpperCase()].join('\0'));
  assert.equal(await liveSessionProcess('claude', row.externalId, { ...options, uid: options.uid + 1 }), false);
  assert.equal(await liveSessionProcess('claude', row.externalId, options), true);
});

const piFile = "/home/o'neil/.pi/agent/sessions/--w--/1_0f1e2d3c.jsonl";
const piRow = Object.defineProperty({ provider: 'pi', cwd: '/some folder', externalId: '0f1e2d3c-4b5a-4697-8877-665544332211', title: 'Fix it' },
  PI_SESSION_FILE, { value: piFile });
const piIo = { ...io, stat: async (file) => ({ isDirectory: () => !file.endsWith('.jsonl'), isFile: () => file.endsWith('.jsonl') }) };
const fakeChild = (check) => (...args) => {
  check(...args);
  const child = new EventEmitter();
  child.unref = () => {};
  queueMicrotask(() => child.emit('spawn'));
  return child;
};

test('pi: Linux opens the session file in kitty', async () => {
  assert.equal(resumeProgram('pi'), 'pi');
  let spawned = false;
  const spawn = fakeChild((...args) => {
    spawned = true;
    assert.deepEqual(args, ['/bin/kitty', ['--directory', piRow.cwd, '/bin/pi', '--session', piFile], { env: { ...process.env }, detached: true, stdio: 'ignore' }]);
  });
  assert.equal((await resumeSession(piRow, '/sessions', { ...piIo, spawn })).result, 'opened');
  assert.ok(spawned);
});

test('pi: Windows opens a named Windows Terminal window with PowerShell 7 and doubled quotes', async () => {
  const winFile = "C:\\Users\\o'neil\\.pi\\agent\\sessions\\1.jsonl";
  const row = Object.defineProperty({ ...piRow, cwd: 'C:\\work', title: 'x'.repeat(80) }, PI_SESSION_FILE, { value: winFile });
  const findExecutable = (name) => ({ wt: 'C:\\wt.exe', pwsh: 'C:\\pwsh.exe', pi: "C:\\o'neil\\pi.cmd" })[name] || '';
  let spawned = false;
  const spawn = fakeChild((program, args, options) => {
    spawned = true;
    assert.equal(program, 'C:\\wt.exe');
    assert.deepEqual(args.slice(0, -1), ['-w', 'asb-pi-0f1e2d3c', 'new-tab', '-d', 'C:\\work', '--title', `Pi: ${'x'.repeat(56)}`,
      '--suppressApplicationTitle', 'C:\\pwsh.exe', '-NoExit', '-EncodedCommand']);
    assert.equal(Buffer.from(args.at(-1), 'base64').toString('utf16le'),
      "& 'C:\\o''neil\\pi.cmd' --session 'C:\\Users\\o''neil\\.pi\\agent\\sessions\\1.jsonl'");
    assert.deepEqual(options, { env: { ...process.env, ASB_PI_WT_WINDOW: 'asb-pi-0f1e2d3c' }, detached: true, stdio: 'ignore', windowsHide: false });
  });
  assert.equal((await resumeSession(row, '', { ...piIo, platform: 'win32', findExecutable, spawn })).result, 'opened');
  assert.ok(spawned);
  const split = Object.defineProperty({ ...row, cwd: 'C:\\a;b', title: 'x; new-tab cmd' }, PI_SESSION_FILE, { value: winFile });
  await resumeSession(split, '', { ...piIo, platform: 'win32', findExecutable, spawn: fakeChild((program, args) => {
    assert.deepEqual(args.slice(3, 7), ['-d', 'C:\\a\\;b', '--title', 'Pi: x\\; new-tab cmd']);
  }) });
  for (const [missing, message] of [['wt', 'Windows Terminal is not installed.'], ['pwsh', 'PowerShell 7 is not installed.'], ['pi', 'pi is not installed.']]) {
    assert.deepEqual(await resumeSession(row, '', { ...piIo, platform: 'win32', spawn: assert.fail,
      findExecutable: (name) => name === missing ? '' : findExecutable(name) }), { result: 'refused', message });
  }
});

test('pi: refusals for a bad file, other platforms, and missing programs', async () => {
  const withFile = (file) => Object.defineProperty({ ...piRow }, PI_SESSION_FILE, { value: file });
  for (const [row, options, message] of [
    [withFile('relative.jsonl'), {}, 'ASB cannot open this session.'],
    [withFile('/a/b.json'), {}, 'ASB cannot open this session.'],
    [{ ...piRow }, {}, 'ASB cannot open this session.'],
    [piRow, { stat: async () => { throw new Error(); } }, 'ASB cannot open this session.'],
    [piRow, { platform: 'darwin' }, 'Opening Pi sessions needs kitty on Linux or Windows Terminal on Windows.'],
    [piRow, { findExecutable: (name) => name === 'kitty' ? '/kitty' : '' }, 'pi is not installed.'],
  ]) assert.deepEqual(await resumeSession(row, '', { ...piIo, ...options, spawn: assert.fail }), { result: 'refused', message });
  assert.deepEqual(await resumeSession(row, '', { ...io, platform: 'darwin', spawn: assert.fail }), { result: 'refused', message: 'CLI resume needs kitty on Linux.' });
});

test('pi: a live Pi process with the session file in its argv is live', { skip: process.platform === 'win32' && 'needs /proc' }, async (t) => {
  const procDir = await mkdtemp(path.join(os.tmpdir(), 'fake-proc-'));
  t.after(() => rm(procDir, { force: true, recursive: true }));
  await mkdir(path.join(procDir, '101'));
  const cmdline = path.join(procDir, '101', 'cmdline');
  const options = { procDir, uid: process.getuid() };
  for (const args of [['node', '/opt/cli.js', '--session', piFile], ['vim', piFile], ['/usr/bin/pi', `${piFile}x`]]) {
    await writeFile(cmdline, args.join('\0'));
    assert.equal(await liveSessionProcess('pi', piFile, options), false, args.join(' '));
  }
  for (const args of [['/usr/bin/pi', '--session', piFile], ['node', '/usr/lib/node_modules/@x/pi-coding-agent/dist/cli.js', '--session', piFile]]) {
    await writeFile(cmdline, args.join('\0'));
    assert.equal(await liveSessionProcess('pi', piFile, options), true, args.join(' '));
  }
  assert.deepEqual(await resumeSession(piRow, '', { ...piIo, ...options, spawn: assert.fail }), { result: 'live' });
});


const mcodeRow = { provider: 'mcode', cwd: '/some folder', externalId: 'mvs_00000000000000000000000000000001', title: 'Fix it' };

test('mcode: Linux opens the session ID and passes only a profile-style source folder', async () => {
  assert.equal(resumeProgram('mcode'), 'mcode');
  for (const [dataDir, suffix] of [['/home/test/.minimax', []], ['/home/test/.minimax-work', ['--profile', 'work']]]) {
    const spawn = fakeChild((...args) => {
      assert.deepEqual(args, ['/bin/kitty', ['--directory', mcodeRow.cwd, '/bin/mcode', '--session', mcodeRow.externalId, ...suffix],
        { env: { ...process.env, ASB_MCODE_SESSION: mcodeRow.externalId }, detached: true, stdio: 'ignore' }]);
    });
    assert.equal((await resumeSession(mcodeRow, dataDir, { ...io, spawn })).result, 'opened');
  }
});

test('mcode: rejects a bad ID, other platforms, and missing programs', async () => {
  for (const [row, options, message] of [
    [{ ...mcodeRow, externalId: 'mvs_bad' }, {}, 'ASB cannot open this session.'],
    [mcodeRow, { platform: 'darwin' }, 'Opening MiniMax Code sessions needs kitty on Linux or Windows Terminal on Windows.'],
    [mcodeRow, { findExecutable: (name) => name === 'kitty' ? '/kitty' : '' }, 'mcode is not installed.'],
  ]) assert.deepEqual(await resumeSession(row, '', { ...io, ...options, spawn: assert.fail }), { result: 'refused', message });
});

test('mcode: Windows opens a named Windows Terminal window with PowerShell 7, the quoted profile, and the window name in env', async () => {
  const row = { ...mcodeRow, cwd: 'C:\\work', externalId: 'mvs_0123abcd000000000000000000000009', title: 'y'.repeat(80) };
  const findExecutable = (name) => ({ wt: 'C:\\wt.exe', pwsh: 'C:\\pwsh.exe', mcode: "C:\\o'neil\\npm\\mcode.cmd" })[name] || '';
  for (const [dataDir, profile] of [['C:\\Users\\o\\.minimax', ''], ['C:\\Users\\o\\.minimax-work.2', " --profile 'work.2'"],
    ['C:\\Users\\o\\.minimax-nul', ''], ['C:\\Users\\o\\.minimax-a..b', '']]) {
    let spawned = false;
    const spawn = fakeChild((program, args, options) => {
      spawned = true;
      assert.equal(program, 'C:\\wt.exe');
      assert.deepEqual(args.slice(0, -1), ['-w', 'asb-mcode-0123abcd', 'new-tab', '-d', 'C:\\work', '--title', `MiniMax Code: ${'y'.repeat(46)}`,
        '--suppressApplicationTitle', 'C:\\pwsh.exe', '-NoExit', '-EncodedCommand']);
      assert.equal(Buffer.from(args.at(-1), 'base64').toString('utf16le'),
        `$env:ASB_MCODE_SESSION = 'mvs_0123abcd000000000000000000000009'; & 'C:\\o''neil\\npm\\mcode.cmd' --session 'mvs_0123abcd000000000000000000000009'${profile}; Remove-Item Env:ASB_MCODE_SESSION -ErrorAction Ignore`);
      assert.deepEqual(options, { env: { ...process.env, ASB_MCODE_WT_WINDOW: 'asb-mcode-0123abcd' }, detached: true, stdio: 'ignore', windowsHide: false });
    });
    assert.equal((await resumeSession(row, dataDir, { ...io, platform: 'win32', findExecutable, spawn })).result, 'opened', dataDir);
    assert.ok(spawned);
  }
  await resumeSession({ ...row, cwd: 'C:\\a;b', title: 'x; new-tab cmd' }, '', { ...io, platform: 'win32', findExecutable, spawn: fakeChild((program, args) => {
    assert.deepEqual(args.slice(3, 7), ['-d', 'C:\\a\\;b', '--title', 'MiniMax Code: x\\; new-tab cmd']);
  }) });
  for (const [missing, message] of [['wt', 'Windows Terminal is not installed.'], ['pwsh', 'PowerShell 7 is not installed.'], ['mcode', 'mcode is not installed.']]) {
    assert.deepEqual(await resumeSession(row, '', { ...io, platform: 'win32', spawn: assert.fail,
      findExecutable: (name) => name === missing ? '' : findExecutable(name) }), { result: 'refused', message });
  }
});

test('mcode: a live mcode process with the exact session ID is live', { skip: process.platform === 'win32' && 'needs /proc' }, async (t) => {
  const procDir = await mkdtemp(path.join(os.tmpdir(), 'fake-mcode-proc-'));
  t.after(() => rm(procDir, { force: true, recursive: true }));
  await mkdir(path.join(procDir, '101'));
  const cmdline = path.join(procDir, '101', 'cmdline');
  const options = { procDir, uid: process.getuid() };
  await writeFile(cmdline, ['/usr/bin/mcode', '--session', `${mcodeRow.externalId}x`].join('\0'));
  assert.equal(await liveSessionProcess('mcode', mcodeRow.externalId, options), false);
  await writeFile(cmdline, ['/usr/bin/mcode', '--session', mcodeRow.externalId].join('\0'));
  assert.equal(await liveSessionProcess('mcode', mcodeRow.externalId, options), true);
  assert.deepEqual(await resumeSession(mcodeRow, '', { ...io, ...options, spawn: assert.fail }), { result: 'live' });
});
