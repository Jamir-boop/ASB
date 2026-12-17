import test from 'node:test';
import assert from 'node:assert/strict';
import { appendFile, mkdir, mkdtemp, rm, stat, utimes, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { focusPiInKitty, focusPiInWindowsTerminal, loadPiDashboard, PI_FOCUS_ERROR, PI_SESSION_FILE, PI_WT_FOCUS_ERROR, piRecordsDir, piSessionsDir,
  validPiRecord } from '../src/pi-data.mjs';
import { piBridgeStateDir } from '../src/platform-paths.mjs';
import { BIT_DONE, soundBaseline, soundBits, soundEvents } from '../src/asb-sounds.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer, openSwitchboardThread, PendingTracker } from '../src/switchboard.mjs';
import { close, listen } from './helpers.mjs';

const ID = '0f1e2d3c-4b5a-4697-8877-665544332211';
const nowMs = Date.parse('2026-12-17T12:00:00Z');
const at = (minute) => new Date(nowMs - 60 * 60_000 + minute * 60_000).toISOString();
const header = (id = ID, cwd = '/work/demo') => ({ type: 'session', version: 3, id, timestamp: at(0), cwd });
const message = (minute, message) => ({ type: 'message', id: `a${minute}`, parentId: null, timestamp: at(minute), message });
const assistant = (minute, stopReason, extra = {}) => message(minute, { role: 'assistant', content: [{ type: 'text', text: 'Done.' }],
  stopReason, provider: 'synthetic', model: 'model-1', usage: {}, ...extra });
const jsonl = (entries) => entries.map((entry) => JSON.stringify(entry)).join('\n') + '\n';

async function home(t) {
  const dir = await mkdtemp(path.join(process.env.HOME || os.tmpdir(), 'pi-data-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

async function session(dir, name, entries, mtimeMs = nowMs - 60_000) {
  const folder = path.join(dir, '--work-demo--');
  await mkdir(folder, { recursive: true });
  const file = path.join(folder, name);
  await writeFile(file, typeof entries === 'string' ? entries : jsonl(entries));
  await utimes(file, mtimeMs / 1000, mtimeMs / 1000);
  return file;
}

test('the sessions folder follows PI_CODING_AGENT_SESSION_DIR, then PI_CODING_AGENT_DIR, then ~/.pi/agent', () => {
  const homeDir = path.resolve('/home/someone');
  assert.equal(piSessionsDir({ env: {}, homeDir }), path.join(homeDir, '.pi', 'agent', 'sessions'));
  assert.equal(piSessionsDir({ env: { PI_CODING_AGENT_DIR: '~/agent' }, homeDir }), path.join(homeDir, 'agent', 'sessions'));
  assert.equal(piSessionsDir({ env: { PI_CODING_AGENT_DIR: '/x', PI_CODING_AGENT_SESSION_DIR: ' ~/s ' }, homeDir }), path.join(homeDir, 's'));
});

test('a missing folder is not installed and has no rows', async (t) => {
  const result = await loadPiDashboard({ dataDir: path.join(await home(t), 'none'), nowMs });
  assert.deepEqual([result.provider.installed, result.provider.status, result.threads], [false, 'missing', []]);
});

test('rows: header rules, fields, title rule, 7-day window, and a custom folder with files directly in it', async (t) => {
  const dir = await home(t);
  const file = await session(dir, 'one.jsonl', [header(), { type: 'session_info', name: '  Fix the parser  ' },
    message(1, { role: 'user', content: 'secret prompt text' }), { type: 'model_change' }, { type: 'session_info', name: '   ' },
    { type: 'session_info', name: 'Final title' }, assistant(2, 'stop')]);
  await session(dir, 'cleared.jsonl', [header('11111111-0000-4000-8000-000000000000'), { type: 'session_info', name: 'Old' },
    { type: 'session_info', name: '' }, message(3, { role: 'user', content: 'secret prompt text' })]);
  await session(dir, 'old.jsonl', [header('22222222-0000-4000-8000-000000000000')], nowMs - 8 * 86_400_000);
  await session(dir, 'nocwd.jsonl', [header('33333333-0000-4000-8000-000000000000', 'relative')]);
  await session(dir, 'noheader.jsonl', [message(1, { role: 'user', content: 'x' })]);
  await session(dir, 'badid.jsonl', [{ ...header(), id: 7 }]);
  await writeFile(path.join(dir, 'direct.jsonl'), jsonl([header('44444444-0000-4000-8000-000000000000', '/work/flat')]));
  const result = await loadPiDashboard({ dataDir: dir, nowMs });
  const byId = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([...byId.keys()].sort(), [ID, '11111111-0000-4000-8000-000000000000', '44444444-0000-4000-8000-000000000000'].sort());
  const row = byId.get(ID);
  assert.deepEqual({ ...row }, { id: `pi:${ID}`, externalId: ID, provider: 'pi', providerLabel: 'Pi', source: 'pi', surface: 'cli',
    title: 'Final title', cwd: '/work/demo', projectName: 'demo', model: 'synthetic/model-1', archived: false,
    createdAtMs: Date.parse(at(0)), updatedAtMs: Date.parse(at(2)), transcriptActivityAtMs: Date.parse(at(2)), canOpen: false,
    piStatus: { state: 'idle', reason: 'The last task ended.' }, [PI_SESSION_FILE]: file });
  assert.equal(byId.get('11111111-0000-4000-8000-000000000000').title, 'Pi session 11111111');
  assert.equal(byId.get('44444444-0000-4000-8000-000000000000').updatedAtMs, (await stat(path.join(dir, 'direct.jsonl'))).mtimeMs);
  assert.ok(!JSON.stringify(result).includes('secret prompt'));
  assert.deepEqual(result.provider, { installed: true, status: 'ready', message: '', threadCount: 3 });
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs, maxCount: 1 })).threads.length, 1);
});

test('state: a closed turn is Idle, an open turn is Unknown, never Working, and a file alone raises no attention or sound', async (t) => {
  const dir = await home(t);
  const cases = [
    ['stop', [assistant(2, 'stop')], 'idle'],
    ['length', [assistant(2, 'length')], 'idle'],
    ['error', [assistant(2, 'error', { errorMessage: 'boom' })], 'idle'],
    ['aborted', [assistant(2, 'aborted')], 'idle'],
    ['user', [assistant(1, 'stop'), message(2, { role: 'user', content: 'go' })], 'unknown'],
    ['tooluse', [assistant(2, 'toolUse', { content: [{ type: 'toolCall', id: 't', name: 'bash', arguments: {} }] })], 'unknown'],
    ['toolresult', [message(2, { role: 'toolResult', toolCallId: 't', toolName: 'bash', content: [], isError: true })], 'unknown'],
    ['broken', `${jsonl([header('55555555-0000-4000-8000-000000000000'), assistant(2, 'stop')])}{"type":"message","mess`, 'idle'],
  ];
  for (const [name, entries, state] of cases) {
    const id = name === 'broken' ? '55555555-0000-4000-8000-000000000000' : `${String(cases.findIndex(([n]) => n === name)).padStart(8, '6')}-0000-4000-8000-000000000000`;
    await session(dir, `${name}.jsonl`, typeof entries === 'string' ? entries : [header(id), message(0, { role: 'user', content: 'hi' }), ...entries]);
  }
  const tracker = new PendingTracker(false);
  // Two scans across a whole turn end: the first sees an open turn, the second a closed one. Nothing may raise attention.
  const rows = async (scanNowMs) => (await tracker.observe(buildSwitchboardDashboard((await loadPiDashboard({ dataDir: dir, nowMs })).threads, [], scanNowMs))).threads;
  for (const scanNowMs of [nowMs, nowMs + 1000]) {
    for (const row of await rows(scanNowMs)) {
      const name = path.basename(row[PI_SESSION_FILE], '.jsonl');
      const expected = cases.find(([n]) => n === name)[2];
      assert.equal(row.state, expected, name);
      assert.equal(row.reason, expected === 'idle' ? 'The last task ended.' : 'No live Pi process is known for this session.', name);
      assert.deepEqual([row.lastOutcome, row.failedAtMs, row.completionAtMs, row.pending, soundBits(row), row.chat, row.providerLabel],
        ['', 0, 0, false, 0, true, 'Pi'], name);
    }
  }
  // The open turn of user.jsonl ends: the same row closes with no Done attention or sound.
  await session(dir, 'user.jsonl', [header('66666664-0000-4000-8000-000000000000'), message(0, { role: 'user', content: 'hi' }), assistant(5, 'stop')]);
  const after = await rows(nowMs + 2000);
  assert.equal(after.find((row) => row.externalId === '66666664-0000-4000-8000-000000000000').state, 'idle');
  for (const row of after) assert.deepEqual([row.pending, soundBits(row), row.state === 'working'], [false, 0, false]);
});

test('an unchanged file is not read again, and a changed size or mtime is', async (t) => {
  const dir = await home(t);
  const file = await session(dir, 'cache.jsonl', [header(), { type: 'session_info', name: 'First' }]);
  const info = await stat(file);
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs })).threads[0].title, 'First');
  // Same size and mtime: the cached row stays although the bytes differ.
  await writeFile(file, jsonl([header(), { type: 'session_info', name: 'Other' }]));
  await utimes(file, info.atime, info.mtime);
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs })).threads[0].title, 'First');
  await appendFile(file, jsonl([{ type: 'session_info', name: 'Second' }]));
  await utimes(file, info.atime, info.mtime);
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs })).threads[0].title, 'Second');
});

// A live fixture: Pi PID 4242 (start 777) runs in kitty PID 300; records go to a temp records folder.
async function live(t) {
  const dir = await home(t);
  const dataDir = path.join(dir, 'sessions');
  const recordsDir = path.join(dir, 'records');
  const procDir = path.join(dir, 'proc');
  await mkdir(recordsDir, { recursive: true });
  for (const [pid, comm, ppid] of [[4242, 'pi', 300], [300, 'kitty', 1]]) {
    await mkdir(path.join(procDir, String(pid)), { recursive: true });
    await writeFile(path.join(procDir, String(pid), 'stat'), `${pid} (${comm}) S ${ppid}\n`);
  }
  const put = (id, fields) => writeFile(path.join(recordsDir, `${id}.json`), JSON.stringify({ sessionId: id, sessionFile: '/x.jsonl',
    cwd: '/work/demo', state: 'idle', lastOutcome: '', stateAtMs: nowMs - 30_000, piPid: 4242, piStartTicks: '777',
    kittyWindowId: '7', kittyListenOn: 'unix:@kitty-300', receiver: true, ...fields }), { mode: 0o600 });
  const startOf = async (pid) => (pid === 4242 ? '777' : null);
  const load = (options = {}) => loadPiDashboard({ dataDir, recordsDir, nowMs,
    platform: process.platform, startOf, procDir, ...options });
  return { dir, dataDir, recordsDir, procDir, put, startOf, load };
}

test('the records folder is the pi folder of the ASB state folder', () => {
  const homeDir = path.resolve('/home/someone');
  assert.equal(piRecordsDir({}, homeDir, 'linux'), path.join(homeDir, '.local', 'state', 'asb', 'pi'));
  assert.equal(piRecordsDir({ XDG_STATE_HOME: '/state' }, homeDir, 'linux'), path.join('/state', 'asb', 'pi'));
});

test('the Bridge state folder of the Pi sidecar: ~/.local/state on Linux, the ASB state folder on Windows (no .local in the profile)', () => {
  assert.equal(piBridgeStateDir({ XDG_STATE_HOME: '/state' }, '/home/someone', 'linux'), '/home/someone/.local/state/asb-bridge/pi');
  assert.equal(piBridgeStateDir({ LOCALAPPDATA: 'C:\\Users\\someone\\AppData\\Local' }, 'C:\\Users\\someone', 'win32'),
    'C:\\Users\\someone\\AppData\\Local\\asb\\state\\asb-bridge\\pi');
  assert.equal(piBridgeStateDir({}, 'C:\\Users\\someone', 'win32'), 'C:\\Users\\someone\\AppData\\Local\\asb\\state\\asb-bridge\\pi');
});

test('a record with a Windows Terminal value that is not a GUID session or an asb-pi- window name is invalid', () => {
  const id = '11111111-0000-4000-8000-000000000000';
  const record = { sessionId: id, state: 'idle', lastOutcome: '', stateAtMs: 1, piPid: 4242, piStartTicks: '777' };
  for (const fields of [{}, { wtSession: '0f1E2d3C-4b5A-6978-8a9b-0c1d2e3f4a5b' }, { wtWindow: 'asb-pi-1' }, { wtWindow: 'asb-pi-Ab_-1234' }]) {
    assert.equal(validPiRecord({ ...record, ...fields }, id), true, JSON.stringify(fields));
  }
  for (const fields of [{ wtSession: '' }, { wtSession: '0f1e2d3c4b5a69788a9b0c1d2e3f4a5b' }, { wtSession: '{0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b}' },
    { wtSession: 7 }, { wtWindow: 'asb-pi-' }, { wtWindow: 'asb-pi-123456789' }, { wtWindow: 'asb-pi-a b' }, { wtWindow: 'other-1' }, { wtWindow: null }]) {
    assert.equal(validPiRecord({ ...record, ...fields }, id), false, JSON.stringify(fields));
  }
});

test('live records: Working, Done, Failed, and Idle; a stale, bad, or oversized record keeps the file rules and is not deleted', async (t) => {
  const { dataDir, recordsDir, put, load } = await live(t);
  const ids = ['working', 'done', 'failed', 'idle', 'stale', 'bad', 'big', 'wrongid'].map((name, index) => [name, `${String(index + 1).repeat(8)}-0000-4000-8000-000000000000`]);
  const idOf = Object.fromEntries(ids);
  for (const [, id] of ids) await session(dataDir, `${id}.jsonl`, [header(id), message(0, { role: 'user', content: 'hi' })]);
  await put(idOf.working, { state: 'working' });
  await put(idOf.done, { lastOutcome: 'done' });
  await put(idOf.failed, { lastOutcome: 'failed' });
  await put(idOf.idle, { kittyWindowId: undefined });
  await put(idOf.stale, { state: 'working', piStartTicks: '778' });
  await writeFile(path.join(recordsDir, `${idOf.bad}.json`), '{"sessionId":');
  await put(idOf.big, { state: 'working', pad: 'x'.repeat(17 * 1024) });
  await put(idOf.wrongid, { sessionId: idOf.working, state: 'working' });
  const loaded = (await load()).threads;
  const raw = new Map(loaded.map((row) => [row.externalId, row]));
  const rows = new Map(buildSwitchboardDashboard(loaded, [], nowMs).threads.map((row) => [row.externalId, row]));
  const view = (name) => {
    const row = rows.get(idOf[name]);
    return [row.state, row.reason, raw.get(idOf[name]).live === true, row.canFocus === true];
  };
  // kitty focus is Linux only.
  const linux = process.platform !== 'win32';
  assert.deepEqual(view('working'), ['working', 'The Pi session works on a task.', true, linux]);
  assert.deepEqual(view('done'), ['idle', 'The last task ended.', true, linux]);
  assert.deepEqual(view('failed'), ['idle', 'The last task failed.', true, linux]);
  assert.equal(rows.get(idOf.failed).lastOutcome, 'failed');
  // No kitty window ID: live, but no focus.
  assert.deepEqual(view('idle'), ['idle', 'The last task ended.', true, false]);
  for (const name of ['stale', 'bad', 'big', 'wrongid']) {
    assert.deepEqual(view(name), ['unknown', 'No live Pi process is known for this session.', false, false], name);
  }
  // Stale and bad records stay on disk.
  for (const name of ['stale', 'bad', 'big']) await stat(path.join(recordsDir, `${idOf[name]}.json`));
  const windows = await load({ platform: 'win32' });
  const working = windows.threads.find((row) => row.externalId === idOf.working);
  assert.deepEqual([working.piStatus.state, working.canFocus === true], ['working', false]);
});

test('a turn that ends under a live record raises one Done and one sound; a stale record raises none', async (t) => {
  const { dataDir, put, load } = await live(t);
  const STALE = '99999999-0000-4000-8000-000000000000';
  await session(dataDir, 'live.jsonl', [header(), message(0, { role: 'user', content: 'go' })]);
  await session(dataDir, 'stale.jsonl', [header(STALE), message(0, { role: 'user', content: 'go' })]);
  const tracker = new PendingTracker(false);
  let baseline = null;
  const sounds = [];
  const scan = async (scanNowMs) => {
    const rows = (await tracker.observe(buildSwitchboardDashboard((await load({ nowMs: scanNowMs })).threads, [], scanNowMs))).threads;
    sounds.push(...soundEvents(baseline, rows).map((event) => [event.row.externalId, event.kind]));
    baseline = soundBaseline(baseline, rows);
    return new Map(rows.map((row) => [row.externalId, row]));
  };
  await put(ID, { state: 'working', stateAtMs: nowMs - 10_000 });
  await put(STALE, { state: 'working', stateAtMs: nowMs - 10_000, piStartTicks: '1' });
  const first = await scan(nowMs);
  assert.deepEqual([first.get(ID).state, first.get(STALE).state], ['working', 'unknown']);
  await put(ID, { state: 'idle', lastOutcome: 'done', stateAtMs: nowMs + 500 });
  await put(STALE, { state: 'idle', lastOutcome: 'done', stateAtMs: nowMs + 500, piStartTicks: '1' });
  const second = await scan(nowMs + 1000);
  assert.deepEqual([second.get(ID).state, second.get(ID).reason, second.get(ID).completionAttention, second.get(ID).pending],
    ['idle', 'The last task ended.', true, true]);
  assert.deepEqual([second.get(STALE).state, second.get(STALE).pending, soundBits(second.get(STALE))], ['unknown', false, 0]);
  await scan(nowMs + 2000);
  assert.deepEqual(sounds, [[ID, BIT_DONE]]);
});

test('open focuses the kitty window of a live record, checks it again, and fails with one error otherwise', { skip: process.platform === 'win32' }, async (t) => {
  const { dataDir, recordsDir, procDir, put, startOf, load } = await live(t);
  await session(dataDir, 'live.jsonl', [header()]);
  await put(ID, { state: 'working' });
  const calls = [];
  const exec = async (args) => {
    calls.push(args);
    return args[2] === 'ls' || args[3] === 'ls' ? JSON.stringify([{ id: 1, tabs: [{ windows: [{ id: 7, title: 'pi' }] }], wm_class: 'kitty' }]) : '';
  };
  const row = (await load()).threads[0];
  assert.equal(row.canFocus, true);
  const result = await openSwitchboardThread(row, { piRecordsDir: recordsDir, procDir, startOf, exec, raiseWindow: async () => {} });
  assert.equal(result.method, 'pi-kitty-focus');
  assert.equal(result.kittyPid, 300);
  assert.deepEqual(calls[0], ['@', '--to', 'unix:@kitty-300', 'focus-window', '--match', 'id:7']);
  // The record goes stale before the click: one error, no kitty call.
  calls.length = 0;
  await assert.rejects(focusPiInKitty({ dataDir: recordsDir, id: ID, procDir, startOf: async () => '1', exec }), new RegExp(PI_FOCUS_ERROR));
  await assert.rejects(focusPiInKitty({ dataDir: recordsDir, id: '../x', procDir, startOf, exec }), new RegExp(PI_FOCUS_ERROR));
  await assert.rejects(focusPiInKitty({ dataDir: recordsDir, id: ID, procDir, startOf, exec: async () => { throw new Error('no kitty'); } }),
    new RegExp(PI_FOCUS_ERROR));
  assert.deepEqual(calls, []);
});

// A stand-in spawn: it records each call and emits `spawn`, or `error` when the program is `fail`.
function spawnSpy() {
  const calls = [];
  const spawn = (program, args, options) => {
    calls.push([program, args, options]);
    const child = new EventEmitter();
    child.unref = () => {};
    queueMicrotask(() => (program === 'fail' ? child.emit('error', new Error('no wt')) : child.emit('spawn')));
    return child;
  };
  return { calls, spawn };
}

test('Windows: a record with an ASB window name focuses that Windows Terminal window, checks it again, and fails with one error otherwise', async (t) => {
  const { dataDir, recordsDir, put, startOf, load } = await live(t);
  const USER = '11111111-0000-4000-8000-000000000000';
  await session(dataDir, 'live.jsonl', [header()]);
  await session(dataDir, 'user.jsonl', [header(USER)]);
  const fields = { kittyWindowId: undefined, kittyListenOn: undefined, wtSession: '0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b' };
  await put(ID, { ...fields, wtWindow: 'asb-pi-0f1e2d3c' });
  // A Pi that the user started in Windows Terminal has no ASB window name.
  await put(USER, fields);
  const findExecutable = async (name) => (name === 'wt' ? 'C:\\wt.exe' : '');
  const rows = async (options) => new Map((await load({ platform: 'win32', ...options })).threads.map((row) => [row.externalId, row]));
  const found = await rows({ findExecutable });
  assert.deepEqual([found.get(ID).canFocus, found.get(USER).canFocus, found.get(USER).live], [true, undefined, true]);
  assert.equal((await rows({ findExecutable: async () => '' })).get(ID).canFocus, undefined);
  const row = buildSwitchboardDashboard([found.get(ID)], [], nowMs).threads[0];
  assert.deepEqual([row.canFocus, row.canOpen], [true, true]);
  const { calls, spawn } = spawnSpy();
  assert.deepEqual(await openSwitchboardThread(row, { platform: 'win32', piRecordsDir: recordsDir, startOf, findExecutable, spawn }),
    { opened: true, method: 'pi-wt-focus' });
  assert.deepEqual(calls, [['C:\\wt.exe', ['-w', 'asb-pi-0f1e2d3c', 'focus-tab', '--target', '0'], { detached: true, stdio: 'ignore', windowsHide: false }]]);
  // A stale record, a bad ID, no window name, no wt, or a failed start: one error, and no other wt call.
  calls.length = 0;
  const focus = (options) => focusPiInWindowsTerminal({ dataDir: recordsDir, id: ID, startOf, findExecutable, spawn, ...options });
  for (const options of [{ startOf: async () => '1' }, { id: '../x' }, { id: USER }, { findExecutable: async () => '' }]) {
    await assert.rejects(focus(options), { message: PI_WT_FOCUS_ERROR });
  }
  assert.deepEqual(calls, []);
  await assert.rejects(focus({ findExecutable: async () => 'fail' }), { message: PI_WT_FOCUS_ERROR });
});

test('a live Pi row with no focus target never starts a second Pi: no canResume, and an open request answers live', async (t) => {
  // A Windows host reads a record only by the win32 rules (no uid).
  for (const platform of process.platform === 'win32' ? ['win32'] : ['linux', 'win32']) {
    const { dataDir, procDir, put, load } = await live(t);
    const STALE = '22222222-0000-4000-8000-000000000000';
    await session(dataDir, 'live.jsonl', [header()]);
    await session(dataDir, 'stale.jsonl', [header(STALE)]);
    // Live, but no kitty values and no Windows Terminal window name: no focus.
    await put(ID, { kittyWindowId: undefined, kittyListenOn: undefined });
    await put(STALE, { piStartTicks: '1' });
    const threads = buildSwitchboardDashboard((await load({ platform, findExecutable: async () => 'wt' })).threads
      .map((row) => Object.assign(row, { sourceId: 'pi' })), [], nowMs).threads;
    const { calls, spawn } = spawnSpy();
    const sources = [{ id: 'pi', provider: 'pi', label: 'Pi', dataDir, launcher: '', enabled: true, builtin: true }];
    const server = createSwitchboardServer({ sourceToken: 'token', pendingStatePath: false, palettePath: false, dashboardWatchPaths: [],
      machineIdentity: () => ({ machineId: '1234567890abcdef', machineName: 'test' }), referenceScopes: () => () => 'ab'.repeat(16),
      sourceRegistry: { read: async () => sources }, loadDashboard: async () => ({ providers: [], threads }), readClaudeRegistryFolder: async () => [],
      sessionResume: { platform, procDir, spawn, stat: async () => ({ isDirectory: () => true, isFile: () => true }), findExecutable: async (name) => name } });
    const base = `http://127.0.0.1:${await listen(server)}`;
    t.after(() => close(server));
    const board = new Map((await (await fetch(`${base}/api/dashboard`)).json()).threads.map((row) => [row.externalId, row]));
    assert.deepEqual([board.get(ID).canFocus, board.get(ID).canResume, board.get(STALE).canResume], [undefined, undefined, true], platform);
    const open = async (id) => (await (await fetch(`${base}/api/agent/open-session`, { method: 'POST',
      headers: { origin: base, 'x-asb-source-token': 'token' }, body: JSON.stringify({ reference: `pi/${id}` }) })).json()).result;
    const resume = async (id) => (await (await fetch(`${base}/api/threads/pi:${id}/open`, { method: 'POST', headers: { origin: base },
      body: JSON.stringify({ via: 'resume' }) })).json()).detail;
    assert.equal(await open(ID), 'live', platform);
    assert.equal(await resume(ID), 'This session cannot open from ASB.', platform);
    assert.deepEqual(calls, [], platform);
    // The stale record is not live: that row starts Pi.
    assert.equal(await open(STALE), 'opened', platform);
    assert.equal(calls.length, 1, platform);
  }
});
