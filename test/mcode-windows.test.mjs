// MiniMax Code (mcode) on Windows: the win32 branches run here with injected platform, env, and process calls, so they also run
// on Linux. Made-up paths, PIDs, and start ticks only; temp folders only.
import test from 'node:test';
import assert from 'node:assert/strict';
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { install, statusMcode, uninstall } from '../scripts/asb-bridge.mjs';
import { mcodeHook, writeMcodeRecord } from '../scripts/asb-mcode-hook.mjs';
import { changeMcodeHook, mcodeHookStatus } from '../src/mcode-hook.mjs';
import { mcodeWindowsProcess, mcodeWindowsSessions, readMcodeWt } from '../src/mcode-live.mjs';
import { focusMcodeInWindowsTerminal, loadMcodeDashboard, MCODE_WT_FOCUS_ERROR, mcodeOpenCheck } from '../src/mcode-data.mjs';
import { openSwitchboardThread } from '../src/switchboard.mjs';
import { EventEmitter } from 'node:events';
import { Readable } from 'node:stream';

const ID = `mvs_${'c'.repeat(32)}`;
const LAUNCHER = 'C:\\Users\\made-up\\AppData\\Roaming\\npm\\asb.cmd';
const CWD = path.resolve('/work/demo');

async function temp(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-windows-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

// A fake PowerShell run of the Win32_Process walk: it records each script and gives one reply.
const fakeWalk = (stdout) => {
  const scripts = [];
  const run = async (exe, args) => {
    assert.equal(exe, 'powershell.exe');
    scripts.push(Buffer.from(args.at(-1), 'base64').toString('utf16le'));
    return { stdout };
  };
  return { run, scripts };
};

test('Windows install writes commandWindows with the double-quoted launcher for cmd.exe, and status checks it', async (t) => {
  const file = path.join(await temp(t), 'hooks.json');
  await writeFile(file, JSON.stringify({ hooks: { Stop: [{ matcher: '*', hooks: [{ type: 'command', command: 'made-up-notify' }] }] } }));
  assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'win32' }), 'installed');
  const hooks = JSON.parse(await readFile(file, 'utf8')).hooks;
  assert.deepEqual(hooks.Stop[0].hooks[0], { type: 'command', command: 'made-up-notify' });
  for (const event of ['SessionStart', 'UserPromptSubmit', 'PreToolUse', 'PermissionRequest', 'PostToolUse', 'Stop', 'SessionEnd']) {
    assert.deepEqual(hooks[event].at(-1), { matcher: '*', hooks: [{ type: 'command', command: `'${LAUNCHER}' agent mcode-hook ${event}`,
      commandWindows: `"${LAUNCHER}" agent mcode-hook ${event}`, timeout: 5 }] }, event);
  }
  assert.equal(await mcodeHookStatus(file, { launcher: LAUNCHER, platform: 'win32' }), 'installed');
  assert.equal(await mcodeHookStatus(file, { platform: 'win32' }), 'installed');
  assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'win32' }), 'unchanged');
  // A Linux entry has no commandWindows: on Windows it counts as changed, so an install writes the Windows form.
  const linux = path.join(path.dirname(file), 'linux.json');
  await writeFile(linux, JSON.stringify({ hooks: {} }));
  assert.equal(await changeMcodeHook('install', linux, { launcher: path.resolve('/opt/made-up/asb'), platform: 'linux' }), 'installed');
  assert.equal(await mcodeHookStatus(linux, { platform: 'win32' }), 'changed');
  assert.equal(await changeMcodeHook('install', linux, { launcher: LAUNCHER, platform: 'win32' }), 'installed');
  assert.equal(await mcodeHookStatus(linux, { launcher: LAUNCHER, platform: 'win32' }), 'installed');
  // The same `"enabled": true` rule as on Linux: without it the status is changed, and a remove keeps it.
  const off = { ...JSON.parse(await readFile(file, 'utf8')), enabled: false };
  await writeFile(file, JSON.stringify(off));
  assert.equal(await mcodeHookStatus(file, { launcher: LAUNCHER, platform: 'win32' }), 'changed');
  assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'win32' }), 'installed');
  assert.equal(await mcodeHookStatus(file, { launcher: LAUNCHER, platform: 'win32' }), 'installed');
  assert.equal(await changeMcodeHook('remove', file, { platform: 'win32' }), 'removed');
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), { hooks: { Stop: [{ matcher: '*', hooks: [{ type: 'command', command: 'made-up-notify' }] }] },
    enabled: true });
});

test('Windows install refuses a launcher that cmd.exe cannot run safely', async (t) => {
  const file = path.join(await temp(t), 'hooks.json');
  for (const launcher of ['asb.cmd', 'C:\\made-up\\asb', 'C:\\made %PATH%\\asb.cmd', 'C:\\made"up\\asb.cmd', '/opt/made-up/asb']) {
    assert.equal(await changeMcodeHook('install', file, { launcher, platform: 'win32' }), 'cannot write', launcher);
  }
});

test('the Windows mcode walk asks for the first node.exe that runs the mcode package, from the given PID up', async () => {
  const { run, scripts } = fakeWalk('4100 134085888000000001\r\n');
  assert.deepEqual(await mcodeWindowsProcess(5200, run), { agyPid: 4100, agyStartTicks: '134085888000000001' });
  assert.match(scripts[0], /\$p = 5200\n/);
  assert.match(scripts[0], /\$i -lt 5 /);
  assert.ok(scripts[0].includes(String.raw`$x.Name -ieq 'node.exe' -and $x.CommandLine -match '[\\/]@minimax-ai[\\/]code[\\/]'`));
  assert.match(scripts[0], /CreationDate\.ToFileTimeUtc\(\)/);
  for (const pid of [1, 0, -3, 2.5, '5200; made-up']) assert.equal(await mcodeWindowsProcess(pid, run), null);
  assert.equal(scripts.length, 1);
  assert.equal(await mcodeWindowsProcess(5200, fakeWalk('').run), null);
});

test('a Windows hook record has the mcode PID and FileTime ticks, no kitty fields, and walks again only when needed', async (t) => {
  const dir = await temp(t);
  const hook = (event) => ({ hook_event_name: event, session_id: ID, cwd: CWD });
  const first = fakeWalk('4100 134085888000000001\r\n');
  const env = { KITTY_WINDOW_ID: '7', KITTY_PID: '3100', KITTY_LISTEN_ON: 'unix:/tmp/made-up.sock' };
  const start = await writeMcodeRecord(hook('SessionStart'), { env, dir, platform: 'win32', parentPid: 5200, run: first.run, nowMs: 1000,
    isAlive: () => true });
  assert.deepEqual(start, { conversationId: ID, workspace: CWD, state: 'idle', stateAtMs: 1000, event: 'SessionStart', createdAtMs: 1000,
    agyPid: 4100, agyStartTicks: '134085888000000001' });
  assert.match(first.scripts[0], /\$p = 5200\n/);
  // A later event of a live process keeps the PID without PowerShell.
  const later = await writeMcodeRecord(hook('UserPromptSubmit'), { env, dir, platform: 'win32', parentPid: 5200,
    run: () => assert.fail('no walk'), nowMs: 2000, isAlive: (pid) => pid === 4100 });
  assert.deepEqual([later.agyPid, later.agyStartTicks, later.createdAtMs, later.state], [4100, '134085888000000001', 1000, 'working']);
  // The recorded process ended (a resume in a new mcode): the next event walks again.
  const again = fakeWalk('4700 134085888000000999\r\n');
  const moved = await writeMcodeRecord(hook('Stop'), { env, dir, platform: 'win32', parentPid: 5300, run: again.run, nowMs: 3000, isAlive: () => false });
  assert.deepEqual([moved.agyPid, moved.agyStartTicks], [4700, '134085888000000999']);
  assert.deepEqual(JSON.parse(await readFile(path.join(dir, `${ID}.json`), 'utf8')), moved);
  // No mcode found: the record has no process fields.
  const none = await writeMcodeRecord(hook('SessionStart'), { env, dir, platform: 'win32', run: fakeWalk('').run, nowMs: 4000 });
  assert.equal(none.agyPid, undefined);
});

test('asb bridge install, status, and uninstall --mcode work on Windows with bun.exe and the Windows hook', async (t) => {
  const home = await temp(t), bin = path.join(home, 'bin'), local = path.join(home, 'AppData', 'Local'), dataDir = path.join(home, '.minimax');
  for (const dir of [bin, local, dataDir]) await mkdir(dir, { recursive: true });
  for (const name of ['bun.exe', 'bun.cmd', 'mcode.cmd']) await writeFile(path.join(bin, name), '');
  const env = { Path: bin, PATHEXT: '.COM;.EXE;.BAT;.CMD', USERPROFILE: home, LOCALAPPDATA: local };
  const options = { mcode: true, platform: 'win32', env };
  await assert.rejects(install(options), /Install the ASB mcode hook first/);
  assert.equal(await changeMcodeHook('install', path.join(dataDir, 'hooks.json'), { launcher: LAUNCHER, platform: 'win32' }), 'installed');
  const directory = path.join(local, 'asb', 'asb-bridge', 'mcode'), bundle = path.join(directory, 'mcode.js');
  assert.deepEqual((await install(options)).mcode, { directory, installed: true });
  assert.deepEqual(JSON.parse(await readFile(path.join(dataDir, 'mcp.json'), 'utf8')),
    { mcpServers: { 'asb-bridge': { command: path.join(bin, 'bun.exe'), args: [bundle], env: {} } } });
  assert.deepEqual(await readFile(bundle), await readFile(new URL('../bridge/dist/mcode.js', import.meta.url)));
  // The Bridge types a message with the console helper next to its bundle.
  assert.deepEqual(await readFile(path.join(directory, 'asb-console-input.ps1')), await readFile(new URL('../scripts/asb-console-input.ps1', import.meta.url)));
  assert.deepEqual(await statusMcode(options), { detected: true, bun: true, hook: 'installed', files: 'ok', registered: true, foreign: false,
    expectedVersion: (await statusMcode(options)).expectedVersion, versionMatches: true, liveReceivers: 0, liveReceiverSessions: [] });
  // A second install (an update) reads the mcp.json that the first one wrote.
  assert.deepEqual((await install(options)).mcode, { directory, installed: true });
  assert.deepEqual((await uninstall(options)).mcode, { directory, removed: true });
  assert.deepEqual(JSON.parse(await readFile(path.join(dataDir, 'mcp.json'), 'utf8')), { mcpServers: {} });
  await assert.rejects(access(directory));
  await assert.rejects(install({ ...options, platform: 'darwin' }), /needs Linux or Windows/);
});

test('the WT file names the same mcode process, and SessionEnd at archive removes it with the record', async (t) => {
  const dir = await temp(t), identity = { agyPid: 4100, agyStartTicks: '134085888000000001' };
  const file = path.join(dir, `${ID}.wt.json`), guid = '0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b';
  await writeFile(file, JSON.stringify({ ...identity, wtWindow: 'asb-mcode-cccccccc', wtSession: guid }));
  assert.deepEqual(await readMcodeWt(dir, ID, identity), { wtWindow: 'asb-mcode-cccccccc', wtSession: guid });
  assert.equal(await readMcodeWt(dir, ID, { ...identity, agyStartTicks: '9' }), null);
  assert.equal(await readMcodeWt(dir, ID, { ...identity, agyPid: 4101 }), null);
  await writeFile(file, JSON.stringify({ ...identity, wtWindow: 'asb-pi-cccccccc', wtSession: 'made-up' }));
  assert.equal(await readMcodeWt(dir, ID, identity), null);
  await writeFile(path.join(dir, `${ID}.json`), '{}');
  const payload = JSON.stringify({ hook_event_name: 'SessionEnd', session_id: ID, cwd: CWD, reason: 'archive' });
  await mcodeHook(['SessionEnd'], { stdin: Readable.from([Buffer.from(payload)]), write: () => {}, env: {}, dir });
  await assert.rejects(access(file));
  await assert.rejects(access(path.join(dir, `${ID}.json`)));
});

test('the Windows session scan reads only mcode IDs after --session from node.exe command lines', async () => {
  const { run, scripts } = fakeWalk(`MVS_${'A'.repeat(32)}\r\nmvs_${'b'.repeat(32)}\r\nmade-up line\r\nmvs_short\r\n`);
  assert.deepEqual(await mcodeWindowsSessions(run), new Set([`mvs_${'a'.repeat(32)}`, `mvs_${'b'.repeat(32)}`]));
  assert.match(scripts[0], /Get-CimInstance Win32_Process -Filter "Name='node\.exe'"/);
  assert.ok(scripts[0].includes(String.raw`-match '[\\/]@minimax-ai[\\/]code[\\/]'`));
  assert.ok(scripts[0].includes(String.raw`'\s--session\s+["'']?(mvs_[0-9a-fA-F]{32})(?![0-9a-zA-Z_])'`));
  assert.ok(scripts[0].includes('{ $Matches[1] }'), 'only the ID leaves PowerShell');
});

test('the Windows open check: a live hook record first, else one session scan per check', async () => {
  const other = `mvs_${'e'.repeat(32)}`;
  const records = [{ conversationId: ID, agyPid: 4100, agyStartTicks: '134085888000000001', stateAtMs: 1 }];
  const { run, scripts } = fakeWalk(`${other}\r\n`);
  const check = mcodeOpenCheck({ platform: 'win32', run, hookRecords: async () => records,
    processStart: async (pid) => pid === 4100 ? '134085888000000001' : null });
  assert.equal(await check(ID), true);
  assert.equal(scripts.length, 0);
  assert.equal(await check(other), true);
  assert.equal(await check(`mvs_${'f'.repeat(32)}`), false);
  assert.equal(scripts.length, 1);
  const stale = mcodeOpenCheck({ platform: 'win32', run: fakeWalk('').run, hookRecords: async () => records, processStart: async () => '9' });
  assert.equal(await stale(ID), false);
});

// A made-up hook record and WT file of a live mcode, and the fake process start of that mcode.
async function focusFixture(t, wt = { wtWindow: 'asb-mcode-cccccccc' }, pid = 4100) {
  const recordsDir = await temp(t), identity = { agyPid: 4100, agyStartTicks: '134085888000000001' };
  await writeFile(path.join(recordsDir, `${ID}.json`), JSON.stringify({ conversationId: ID, workspace: CWD, state: 'idle', stateAtMs: 5,
    createdAtMs: 1, event: 'Stop', ...identity }));
  await writeFile(path.join(recordsDir, `${ID}.wt.json`), JSON.stringify({ ...identity, agyPid: pid, ...wt }));
  return { recordsDir, processStart: async (value) => value === 4100 ? identity.agyStartTicks : null };
}
const fakeSpawn = (calls) => (...args) => {
  calls.push(args);
  const child = new EventEmitter();
  child.unref = () => {};
  queueMicrotask(() => child.emit('spawn'));
  return child;
};
const findWt = async (name) => name === 'wt' ? 'C:\\made-up\\wt.exe' : '';

test('focus brings the named Windows Terminal window of a live mcode to the front, and fails closed on any mismatch', async (t) => {
  const calls = [], spawn = fakeSpawn(calls);
  const good = await focusFixture(t);
  assert.deepEqual(await focusMcodeInWindowsTerminal({ id: ID, ...good, findExecutable: findWt, spawn }), { opened: true, method: 'mcode-wt-focus' });
  assert.deepEqual(calls, [['C:\\made-up\\wt.exe', ['-w', 'asb-mcode-cccccccc', 'focus-tab', '--target', '0'],
    { detached: true, stdio: 'ignore', windowsHide: false }]]);
  const cases = [[await focusFixture(t, {}), findWt], [await focusFixture(t, undefined, 4101), findWt],
    [{ ...good, processStart: async () => '9' }, findWt], [good, async () => '']];
  for (const [fixture, findExecutable] of cases) {
    await assert.rejects(focusMcodeInWindowsTerminal({ id: ID, ...fixture, findExecutable, spawn }), { message: MCODE_WT_FOCUS_ERROR });
  }
  await assert.rejects(focusMcodeInWindowsTerminal({ id: 'mvs_bad', ...good, findExecutable: findWt, spawn }), { message: MCODE_WT_FOCUS_ERROR });
  assert.equal(calls.length, 1);
  // The board open of a focusable row takes the same path.
  const row = { provider: 'mcode', externalId: ID, surface: 'cli', canFocus: true };
  assert.deepEqual(await openSwitchboardThread(row, { platform: 'win32', mcodeRecordsDir: good.recordsDir, startOf: good.processStart,
    findExecutable: findWt, spawn }), { opened: true, method: 'mcode-wt-focus' });
  assert.equal(calls.length, 2);
});

test('the Windows dashboard marks only a live session with an ASB Windows Terminal window as focusable', async (t) => {
  const { recordsDir, processStart } = await focusFixture(t);
  const dataDir = await temp(t), other = `mvs_${'e'.repeat(32)}`;
  await mkdir(path.join(dataDir, 'v2', 'sqlite'), { recursive: true });
  await writeFile(path.join(dataDir, 'v2', 'sqlite', 'runtime-state.sqlite'), '');
  const session = (id, archived = 0) => ({ session_id: id, workspace_dir: CWD, title: 'Made-up', status: 'idle', archived,
    created_at_ms: 1, updated_at_ms: Date.now(), extra_data_json: '{}', history_relative_dir: 'x' });
  const query = async (file, sql) => sql.includes('select session_id, workspace_dir') ? [session(ID), session(other)] : [];
  const load = (findExecutable) => loadMcodeDashboard({ dataDir, platform: 'win32', query, recordsDir, processStart, findExecutable,
    liveSessions: async () => new Set() });
  const rows = new Map((await load(findWt)).threads.map((row) => [row.externalId, row]));
  assert.deepEqual([rows.get(ID).canFocus, rows.get(other).canFocus], [true, undefined]);
  assert.equal((await load(async () => '')).threads.find((row) => row.externalId === ID).canFocus, undefined);
});
