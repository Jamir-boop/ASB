import test from 'node:test';
import assert from 'node:assert/strict';
import { access, mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { Readable } from 'node:stream';
import os from 'node:os';
import path from 'node:path';
import { mcodeHook, writeMcodeRecord } from '../scripts/asb-mcode-hook.mjs';
import { changeMcodeHook, mcodeHookStatus } from '../src/mcode-hook.mjs';
import { mcodeRecordsDir, readMcodeAskAtMs } from '../src/mcode-live.mjs';

const ID = `mvs_${'a'.repeat(32)}`;
const LAUNCHER = '/opt/made-up/bin/asb';
const KITTY = { kittyWindowId: '7', kittyPid: '3100', kittyListenOn: 'unix:/tmp/made-up-kitty.sock' };
const stat22 = (pid, comm, parent, ticks) => `${pid} (${comm}) S ${parent} ${Array(17).fill('0').join(' ')} ${ticks} 0 0\n`;
// A made-up process tree: this hook process -> mcode (direct parent, pid mcodePid) -> shell 300.
const mcodeTree = (mcodePid, ticks, cmdline = '/usr/bin/mcode\0--session\0x\0') => async (pid, name) => {
  const files = { [`${process.pid}/stat`]: stat22(process.pid, 'node', mcodePid, '1'),
    [`${mcodePid}/stat`]: stat22(mcodePid, 'mcode', 300, ticks), [`${mcodePid}/cmdline`]: cmdline,
    [`${mcodePid}/environ`]: `HOME=/x\0KITTY_WINDOW_ID=${KITTY.kittyWindowId}\0KITTY_PID=${KITTY.kittyPid}\0KITTY_LISTEN_ON=${KITTY.kittyListenOn}\0` };
  if (!(`${pid}/${name}` in files)) throw Object.assign(new Error('no such process'), { code: 'ENOENT' });
  return files[`${pid}/${name}`];
};

async function temp(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-hook-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

test('install appends to user hook groups and turns on user hooks, a second install is unchanged, and remove keeps enabled', async (t) => {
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
  // mcode 0.8.9 runs no user hook without a top-level `"enabled": true`.
  assert.deepEqual([installed.description, installed.enabled], ['made-up', true]);
  assert.equal(await mcodeHookStatus(file, { launcher: LAUNCHER }), 'installed');
  assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'linux' }), 'unchanged');
  assert.equal(await changeMcodeHook('remove', file, { platform: 'linux' }), 'removed');
  // The user's own hooks may need `enabled`, so a remove keeps it.
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), { ...foreign, enabled: true });
});

test('ASB handlers without a top-level enabled true are changed, and an install turns user hooks on', async (t) => {
  const dir = await temp(t);
  for (const [name, enabled] of [['absent.json', undefined], ['off.json', false]]) {
    const file = path.join(dir, name);
    await writeFile(file, JSON.stringify({ enabled: true, hooks: {} }));
    assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'linux' }), 'installed');
    const old = JSON.parse(await readFile(file, 'utf8'));
    if (enabled === undefined) delete old.enabled; else old.enabled = enabled;
    await writeFile(file, JSON.stringify(old));
    assert.equal(await mcodeHookStatus(file, { launcher: LAUNCHER }), 'changed', name);
    assert.equal(await mcodeHookStatus(file), 'changed', name);
    assert.equal(await changeMcodeHook('install', file, { launcher: LAUNCHER, platform: 'linux' }), 'installed', name);
    assert.equal(JSON.parse(await readFile(file, 'utf8')).enabled, true, name);
    assert.equal(await mcodeHookStatus(file, { launcher: LAUNCHER }), 'installed', name);
  }
  // A file with no ASB handler stays not installed, also with user hooks turned off.
  const user = path.join(dir, 'user.json');
  await writeFile(user, JSON.stringify({ enabled: false, hooks: { Stop: [{ matcher: '*', hooks: [{ type: 'command', command: 'notify-send done' }] }] } }));
  assert.equal(await mcodeHookStatus(user), 'not installed');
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
  await writeFile(enabled, JSON.stringify({ enabled: false, description: 'made-up', hooks: {} }));
  assert.equal(await changeMcodeHook('install', enabled, { launcher: LAUNCHER, platform: 'linux' }), 'installed');
  assert.deepEqual(Object.entries(JSON.parse(await readFile(enabled, 'utf8'))).filter(([key]) => key !== 'hooks'),
    [['enabled', true], ['description', 'made-up']]);
  assert.equal(await changeMcodeHook('install', absent, { launcher: LAUNCHER, platform: 'linux' }), 'installed');
  assert.deepEqual(Object.keys(JSON.parse(await readFile(absent, 'utf8'))), ['hooks', 'enabled']);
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

test('an ask_user PreToolUse saves its time next to the record before the question goes out; later events keep it', async (t) => {
  const dir = await temp(t), read = mcodeTree(400, '4377321'), askFile = path.join(dir, `${ID}.ask.json`);
  const seen = [];
  const run = (event, fields, nowMs) => mcodeHook([event], { stdin: Readable.from([Buffer.from(JSON.stringify({ hook_event_name: event,
    session_id: ID, cwd: '/work/demo', ...fields }))]), write: () => {}, env: {}, dir, read, platform: 'linux',
  writeRecord: (hook, options) => writeMcodeRecord(hook, { ...options, nowMs }),
  postWait: async () => { seen.push(JSON.parse(await readFile(askFile, 'utf8'))); } });
  await run('UserPromptSubmit', { prompt: 'x' }, 1000);
  await assert.rejects(readFile(askFile, 'utf8'));
  await run('PreToolUse', { tool_name: 'ask_user', tool_input: { steps: [step()] } }, 2000);
  assert.deepEqual(seen, [{ askAtMs: 2000 }]);
  await run('PostToolUse', { tool_name: 'ask_user', tool_input: {}, tool_response: 'x' }, 3000);
  await run('Stop', {}, 4000);
  assert.deepEqual(JSON.parse(await readFile(askFile, 'utf8')), { askAtMs: 2000 });
  assert.equal((await stat(askFile)).mode & 0o777, 0o600);
  assert.equal(await readMcodeAskAtMs(dir, ID), 2000);
  assert.equal(JSON.parse(await readFile(path.join(dir, `${ID}.json`), 'utf8')).stateAtMs, 4000);
  // A logout deletes it with the record.
  await mcodeHook(['SessionEnd'], { stdin: Readable.from([Buffer.from(JSON.stringify({ hook_event_name: 'SessionEnd', session_id: ID, cwd: '/work/demo',
    reason: 'logout' }))]), write: () => {}, env: {}, dir });
  assert.deepEqual(await readdir(dir), []);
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

const runHook = async (event, payload, options = {}) => {
  const output = [], posted = [], written = [];
  const code = await mcodeHook([event], { stdin: Readable.from([Buffer.from(JSON.stringify({ hook_event_name: event, session_id: ID,
    cwd: '/work/demo', ...payload }))]), write: (text) => output.push(text), env: {},
  writeRecord: async (hook) => { written.push(hook.hook_event_name); }, postWait: async (body) => { posted.push(body); }, ...options });
  return { code, output, posted, written };
};
const step = (fields = {}) => ({ header: 'Synthetic header', question: 'Synthetic: which color?', description: 'Made-up',
  options: [{ id: 'a', label: 'Teal', description: 'Cool' }, { label: 'Amber', recommended: true }], ...fields });

test('an ask_user PreToolUse sends the ASB question shape, and bad input sends nothing; the output is always {}', async () => {
  const sent = await runHook('PreToolUse', { tool_name: 'ask_user', tool_use_id: 'u1', tool_input: { title: 'T',
    steps: [step(), step({ question: '  Synthetic: which sizes?  ', header: 'h'.repeat(120), selectionMode: 'multiple', options: [{ label: 'S' }, { label: ' M ' }] })] } });
  assert.deepEqual(sent.output, ['{}\n']);
  assert.deepEqual(sent.written, ['PreToolUse']);
  assert.deepEqual(sent.posted, [{ provider: 'mcode', sessionKey: ID, question: { questions: [
    { question: 'Synthetic: which color?', header: 'Synthetic header', options: [{ label: 'Teal', description: 'Cool' }, { label: 'Amber' }], multiSelect: false },
    { question: 'Synthetic: which sizes?', header: 'h'.repeat(100), options: [{ label: 'S' }, { label: 'M' }], multiSelect: true }] } }]);
  for (const input of [{}, { steps: [] }, { steps: [step(), step(), step(), step(), step()] }, { steps: [step({ options: [{ label: 'One' }] })] },
    { steps: [step({ options: Array.from({ length: 5 }, (_, index) => ({ label: `L${index}` })) })] }, { steps: [step({ question: '' })] },
    { steps: [step({ question: 'Bell\x07' })] }, { steps: [step({ options: [{ label: 'Same' }, { label: 'Same' }] })] },
    { mode: 'feature-enable', steps: [step()] }, { steps: [step({ options: [{ label: 3 }, { label: 'B' }] })] }, 'text']) {
    const bad = await runHook('PreToolUse', { tool_name: 'ask_user', tool_input: input });
    assert.deepEqual([bad.output, bad.posted], [['{}\n'], []], JSON.stringify(input));
  }
  const other = await runHook('PreToolUse', { tool_name: 'bash', tool_input: { command: 'ls' } });
  assert.deepEqual([other.output, other.posted, other.written], [['{}\n'], [], ['PreToolUse']]);
});

test('a PermissionRequest sends an approval with the tool name and its command or file, never a decision', async () => {
  const approval = (display, title = 'Allow bash?') => ({ kind: 'tool', title, display: [{ label: 'Tool', text: title.slice(6, -1), mono: true }, ...display], note: false,
    allowLabel: 'Always allow matching actions' });
  const cases = [
    ['bash', { command: 'ls -la' }, approval([{ label: 'Command', text: 'ls -la', mono: true }])],
    ['write', { path: '/work/demo/a.txt', content: 'secret text' }, approval([{ label: 'File', text: '/work/demo/a.txt', mono: true }], 'Allow write?')],
    ['edit', { file_path: '/work/demo/b.txt', old_string: 'x', new_string: 'y' }, approval([{ label: 'File', text: '/work/demo/b.txt', mono: true }], 'Allow edit?')],
    ['mcp__made_up__tool', { query: 'private words' }, approval([], 'Allow mcp__made_up__tool?')],
  ];
  for (const [tool_name, tool_input, expected] of cases) {
    const sent = await runHook('PermissionRequest', { tool_name, tool_input, agent_type: 'main' });
    assert.deepEqual([sent.output, sent.written], [['{}\n'], ['PermissionRequest']], tool_name);
    assert.deepEqual(sent.posted, [{ provider: 'mcode', sessionKey: ID, approval: expected }], tool_name);
    assert.ok(!JSON.stringify(sent.posted).includes('secret text') && !JSON.stringify(sent.posted).includes('private words'));
  }
  for (const [tool_name, tool_input] of [['bash', { command: 'rm‮ x' }], ['bash', { command: '' }], ['bad name!', {}], ['write', { path: 'x'.repeat(4001) }]]) {
    const bad = await runHook('PermissionRequest', { tool_name, tool_input });
    assert.deepEqual([bad.output, bad.posted], [['{}\n'], []], tool_name);
  }
});

test('a subagent tool event (agent_id set) writes no record and opens no request, so the root record stays the newest', async (t) => {
  const dir = await temp(t), read = mcodeTree(400, '4377321'), child = `mvs_${'b'.repeat(32)}`;
  const run = (event, fields, nowMs) => mcodeHook([event], { stdin: Readable.from([Buffer.from(JSON.stringify({ hook_event_name: event,
    session_id: ID, cwd: '/work/demo', ...fields }))]), write: () => {}, env: {}, dir, read, platform: 'linux', nowMs,
  writeRecord: (hook, options) => writeMcodeRecord(hook, { ...options, nowMs }), postWait: async (body) => posted.push(body) });
  const posted = [];
  await run('UserPromptSubmit', { prompt: 'x' }, 1000);
  for (const [event, fields] of [['PreToolUse', { tool_name: 'ask_user', tool_input: { steps: [step()] } }],
    ['PermissionRequest', { tool_name: 'bash', tool_input: { command: 'ls' } }], ['PostToolUse', { tool_name: 'bash', tool_input: {}, tool_response: 'x' }]]) {
    await run(event, { ...fields, session_id: child, agent_id: 'agent-1', agent_type: 'explore' }, 2000);
  }
  assert.deepEqual(posted, []);
  assert.deepEqual((await readdir(dir)).sort(), [`${ID}.json`]);
  assert.equal(JSON.parse(await readFile(path.join(dir, `${ID}.json`), 'utf8')).stateAtMs, 1000);
});

test('the live mcode renames its process to minimax-code, and the hook still finds it', async (t) => {
  const dir = await temp(t);
  const record = await writeMcodeRecord({ hook_event_name: 'SessionStart', session_id: ID, cwd: '/work/demo' },
    { env: {}, dir, read: mcodeTree(402, '6000000', 'minimax-code\0'), platform: 'linux', nowMs: 3000 });
  assert.deepEqual([record.agyPid, record.agyStartTicks, record.kittyWindowId], [402, '6000000', KITTY.kittyWindowId]);
});

test('the mcode Stop hook takes a Bridge message with a UUID ID once, names it in .taken, and refuses other IDs', async (t) => {
  const runtime = await temp(t);
  const dir = path.join(runtime, 'asb-mcode-mailbox');
  await mkdir(dir, { mode: 0o700 });
  const base = path.join(dir, ID), input = '16a48bd1-8ff3-41c6-8c77-fd1124d4aa7a', text = '[ASB Bridge peer message from fixture.]\nMade-up';
  const put = (id) => writeFile(`${base}.msg`, JSON.stringify({ id, text }), { mode: 0o600 });
  const stop = async () => (await runHook('Stop', {}, { env: { XDG_RUNTIME_DIR: runtime } })).output.join('');
  await put(input);
  assert.equal(await stop(), `${JSON.stringify({ decision: 'block', reason: text })}\n`);
  assert.equal(await readFile(`${base}.taken`, 'utf8'), input);
  assert.equal(await stop(), '{}\n'); // The continued guard of the first Stop.
  assert.equal(await stop(), '{}\n');
  for (const id of [ID, 'not-a-uuid']) {
    await rm(`${base}.taken`, { force: true });
    await put(id);
    assert.equal(await stop(), '{}\n');
    await assert.rejects(access(`${base}.taken`), { code: 'ENOENT' });
  }
});
