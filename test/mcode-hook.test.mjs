import test from 'node:test';
import assert from 'node:assert/strict';
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { Readable } from 'node:stream';
import os from 'node:os';
import path from 'node:path';
import { mcodeHook, writeMcodeRecord } from '../scripts/asb-mcode-hook.mjs';
import { changeMcodeHook, mcodeHookStatus } from '../src/mcode-hook.mjs';
import { mcodeRecordsDir } from '../src/mcode-live.mjs';

const ID = `mvs_${'a'.repeat(32)}`;
const LAUNCHER = '/opt/made-up/bin/asb';
const KITTY = { kittyWindowId: '7', kittyPid: '3100', kittyListenOn: 'unix:/tmp/made-up-kitty.sock' };
const stat22 = (pid, comm, parent, ticks) => `${pid} (${comm}) S ${parent} ${Array(17).fill('0').join(' ')} ${ticks} 0 0\n`;
// A made-up process tree: this hook process -> mcode (direct parent, pid mcodePid) -> shell 300.
const mcodeTree = (mcodePid, ticks) => async (pid, name) => {
  const files = { [`${process.pid}/stat`]: stat22(process.pid, 'node', mcodePid, '1'),
    [`${mcodePid}/stat`]: stat22(mcodePid, 'mcode', 300, ticks), [`${mcodePid}/cmdline`]: '/usr/bin/mcode\0--session\0x\0',
    [`${mcodePid}/environ`]: `HOME=/x\0KITTY_WINDOW_ID=${KITTY.kittyWindowId}\0KITTY_PID=${KITTY.kittyPid}\0KITTY_LISTEN_ON=${KITTY.kittyListenOn}\0` };
  if (!(`${pid}/${name}` in files)) throw Object.assign(new Error('no such process'), { code: 'ENOENT' });
  return files[`${pid}/${name}`];
};

async function temp(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-hook-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

test('install appends to user hook groups, a second install is unchanged, and remove gives back the user document', async (t) => {
  const file = path.join(await temp(t), 'hooks.json');
  const foreign = { description: 'made-up', hooks: {
    Stop: [{ matcher: '*', hooks: [{ type: 'command', command: 'notify-send done' }] }],
    PreToolUse: [{ matcher: 'Bash', hooks: [{ type: 'command', command: '/usr/local/bin/made-up-check' }] }] } };
  await writeFile(file, JSON.stringify(foreign));
  assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'linux' }), 'installed');
  const installed = JSON.parse(await readFile(file, 'utf8'));
  assert.deepEqual(installed.hooks.Stop[0], foreign.hooks.Stop[0]);
  assert.deepEqual(installed.hooks.PreToolUse[0], foreign.hooks.PreToolUse[0]);
  assert.equal(installed.hooks.Stop[1].hooks[0].command, `'${LAUNCHER}' agent mcode-hook Stop`);
  assert.equal(installed.hooks.PreToolUse[1].hooks[0].command, `'${LAUNCHER}' agent mcode-hook PreToolUse`);
  assert.equal(await mcodeHookStatus(file, { launcher: LAUNCHER }), 'installed');
  assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'linux' }), 'unchanged');
  assert.equal(await changeMcodeHook('remove', file, { platform: 'linux' }), 'removed');
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), foreign);
});

test('a hooks.json without a top-level hooks object is invalid to mcode, so ASB never writes it; other top-level keys stay', async (t) => {
  const dir = await temp(t), flat = path.join(dir, 'flat.json'), enabled = path.join(dir, 'enabled.json'), absent = path.join(dir, 'new.json');
  const flatText = JSON.stringify({ description: 'made-up', Stop: [{ matcher: '*', hooks: [{ type: 'command', command: 'notify-send done' }] }] });
  await writeFile(flat, flatText);
  for (const action of ['install', 'remove']) {
    assert.equal(await changeMcodeHook(action, flat, { launcher: LAUNCHER, platform: 'linux' }), 'invalid settings');
  }
  assert.equal(await mcodeHookStatus(flat), 'invalid settings');
  assert.equal(await readFile(flat, 'utf8'), flatText);
  await writeFile(enabled, JSON.stringify({ enabled: false, hooks: {} }));
  assert.equal(await changeMcodeHook('install', enabled, { launcher: LAUNCHER, platform: 'linux' }), 'installed');
  assert.equal(JSON.parse(await readFile(enabled, 'utf8')).enabled, false);
  assert.equal(await changeMcodeHook('install', absent, { launcher: LAUNCHER, platform: 'linux' }), 'installed');
  assert.deepEqual(Object.keys(JSON.parse(await readFile(absent, 'utf8'))), ['hooks']);
});

test('hook records keep the kitty fields of the live mcode process on every event', async (t) => {
  const dir = await temp(t), read = mcodeTree(400, '4377321');
  const hook = (event) => ({ hook_event_name: event, session_id: ID, cwd: '/work/demo' });
  for (const [index, event] of ['SessionStart', 'UserPromptSubmit', 'Stop'].entries()) {
    const record = await writeMcodeRecord(hook(event), { env: {}, dir, read, platform: 'linux', nowMs: 1000 + index });
    assert.deepEqual({ agyPid: record.agyPid, agyStartTicks: record.agyStartTicks, kittyWindowId: record.kittyWindowId,
      kittyPid: record.kittyPid, kittyListenOn: record.kittyListenOn }, { agyPid: 400, agyStartTicks: '4377321', ...KITTY }, event);
    assert.deepEqual(JSON.parse(await readFile(path.join(dir, ID + '.json'), 'utf8')), record);
  }
});

test('a resumed session replaces the dead mcode process of an earlier run', async (t) => {
  const dir = await temp(t);
  await mkdir(dir, { recursive: true });
  await writeFile(path.join(dir, ID + '.json'), JSON.stringify({ conversationId: ID, workspace: '/work/demo', state: 'done',
    stateAtMs: 1, event: 'Stop', createdAtMs: 1, agyPid: 999, agyStartTicks: '11', ...KITTY }));
  const record = await writeMcodeRecord({ hook_event_name: 'SessionStart', session_id: ID, cwd: '/work/demo' },
    { env: {}, dir, read: mcodeTree(401, '5000000'), platform: 'linux', nowMs: 2000 });
  assert.deepEqual([record.agyPid, record.agyStartTicks, record.createdAtMs], [401, '5000000', 1]);
});

test('mcode records use one folder with and without XDG_STATE_HOME', () => {
  const homeDir = path.resolve('/home/someone');
  const expected = path.join(homeDir, '.local', 'state', 'asb', 'mcode');
  assert.equal(mcodeRecordsDir({}, homeDir, 'linux'), expected);
  assert.equal(mcodeRecordsDir({ XDG_STATE_HOME: path.resolve('/custom/state') }, homeDir, 'linux'), expected);
});

test('SessionEnd keeps the record of an idle or unknown end and deletes it only on logout or archive', async (t) => {
  const dir = await temp(t), file = path.join(dir, ID + '.json');
  const end = async (reason) => {
    await writeFile(file, JSON.stringify({ conversationId: ID, workspace: '/work/demo', state: 'done', stateAtMs: 1 }));
    const payload = JSON.stringify({ hook_event_name: 'SessionEnd', session_id: ID, cwd: '/work/demo', ...(reason ? { reason } : {}) });
    const output = [];
    assert.equal(await mcodeHook(['SessionEnd'], { stdin: Readable.from([Buffer.from(payload)]), write: (text) => output.push(text), env: {}, dir }), 0);
    assert.deepEqual(output, ['{}\n']);
    return access(file).then(() => true, () => false);
  };
  for (const reason of ['idle_timeout', 'other', 'clear', 'resume', 'made-up', undefined]) assert.equal(await end(reason), true, reason);
  for (const reason of ['logout', 'archive']) assert.equal(await end(reason), false, reason);
});
