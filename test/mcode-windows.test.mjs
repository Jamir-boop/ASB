// MiniMax Code (mcode) on Windows: the win32 branches run here with injected platform, env, and process calls, so they also run
// on Linux. Made-up paths, PIDs, and start ticks only; temp folders only.
import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { writeMcodeRecord } from '../scripts/asb-mcode-hook.mjs';
import { changeMcodeHook, mcodeHookStatus } from '../src/mcode-hook.mjs';
import { mcodeWindowsProcess } from '../src/mcode-live.mjs';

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
  assert.equal(await changeMcodeHook('remove', file, { platform: 'win32' }), 'removed');
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')).hooks, { Stop: [{ matcher: '*', hooks: [{ type: 'command', command: 'made-up-notify' }] }] });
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
