import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { focusMcodeInKitty, loadMcodeDashboard, MCODE_HISTORY_FILE, MCODE_KITTY_FOCUS_ERROR, mcodeDataDir } from '../src/mcode-data.mjs';
import { buildSwitchboardDashboard, loadSwitchboardDashboard, openSwitchboardThread, switchboardWatchPaths } from '../src/switchboard.mjs';
import { checkOpenTarget } from '../src/asb-server.mjs';

const nowMs = Date.parse('2026-12-17T12:00:00Z');
const dayMs = 86_400_000;
const id = (n) => `mvs_${String(n).padStart(32, '0')}`;
const closed = { liveSessions: () => new Set(), hookRecords: () => [] };

async function fixture(t, { create = true } = {}) {
  const dataDir = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-data-'));
  const databasePath = path.join(dataDir, 'v2', 'sqlite', 'runtime-state.sqlite');
  if (!create) {
    t.after(() => rm(dataDir, { recursive: true, force: true }));
    return { dataDir, databasePath };
  }
  await mkdir(path.dirname(databasePath), { recursive: true });
  const database = new DatabaseSync(databasePath);
  database.exec(`
    create table local_runtime_sessions (
      session_id text primary key, workspace_dir text, title text, status text, archived integer,
      visibility text, session_kind text, session_type text, parent_session_id text,
      created_at_ms integer, updated_at_ms integer, extra_data_json text,
      history_relative_dir text, columnar_version integer, record_json text
    );
    create table local_runtime_session_locks (
      session_id text primary key, owner_id text, owner_kind text, acquired_at_ms integer, expires_at_ms integer
    );
    create table questionnaire_requests (
      request_id text primary key, session_id text, status text, created_at integer, request_json text
    );
  `);
  // Close before the folder goes: Windows cannot delete an open database file.
  t.after(async () => {
    try { database.close(); } catch { /* Already closed. */ }
    await rm(dataDir, { recursive: true, force: true });
  });
  return { dataDir, databasePath, database };
}

function addSession(database, number, fields = {}) {
  const row = { session_id: id(number), workspace_dir: '/work/demo', title: `Session ${number}`, status: 'idle', archived: 0,
    visibility: 'visible', session_kind: 'conversation', session_type: 'main', parent_session_id: null,
    created_at_ms: nowMs - 60_000, updated_at_ms: nowMs - number * 1000, extra_data_json: '{}',
    history_relative_dir: `2026/12/17/session-${number}`, columnar_version: 3, record_json: 'PRIVATE_RECORD', ...fields };
  const columns = Object.keys(row);
  database.prepare(`insert into local_runtime_sessions (${columns.join(', ')}) values (${columns.map(() => '?').join(', ')})`)
    .run(...Object.values(row));
}

function addLock(database, number, fields = {}) {
  const row = { session_id: id(number), owner_id: 'turn-lease:4242:instance.uuid', owner_kind: 'turn',
    acquired_at_ms: nowMs - 5000, expires_at_ms: nowMs + 60_000, ...fields };
  database.prepare('insert into local_runtime_session_locks values (?, ?, ?, ?, ?)').run(...Object.values(row));
}

const TASKS_TABLE = `create table local_runtime_background_tasks (task_id text primary key, owner_session_id text not null,
  kind text not null, status text not null, created_at_ms integer not null, updated_at_ms integer not null, ended_at_ms integer,
  record_json text not null, delivered_at_ms integer, is_deleted integer not null default 0);`;

let taskNumber = 0;
function addTask(database, number, { kind = 'bash', status = 'running', pid = 4242, executionMode, isDeleted = 0, recordJson } = {}) {
  const record = recordJson ?? JSON.stringify({ description: 'PRIVATE_TASK', metadata: { command: 'PRIVATE_COMMAND',
    runtimeOwnerId: `background-task:${pid}:instance.uuid`, ...(executionMode ? { executionMode } : {}) } });
  database.prepare('insert into local_runtime_background_tasks values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)')
    .run(`task-${++taskNumber}`, id(number), kind, status, nowMs - 9000, nowMs - 8000, null, record, null, isDeleted);
}

function addQuestion(database, number, createdAt = nowMs - 1000) {
  database.prepare('insert into questionnaire_requests values (?, ?, ?, ?, ?)')
    .run(`question-${number}`, id(number), 'pending', createdAt, 'PRIVATE_QUESTION');
}

test('mcodeDataDir follows overrides, profiles, default, and home expansion', () => {
  const homeDir = path.resolve('/home/someone');
  assert.equal(mcodeDataDir({ env: {}, homeDir }), path.join(homeDir, '.minimax'));
  assert.equal(mcodeDataDir({ env: { MINIMAX_PROFILE: 'default' }, homeDir }), path.join(homeDir, '.minimax'));
  assert.equal(mcodeDataDir({ env: { MINIMAX_PROFILE: 'work' }, homeDir }), path.join(homeDir, '.minimax-work'));
  assert.equal(mcodeDataDir({ env: { MINIMAX_PROFILE: 'work', MAVIS_DATA_DIR: ' ~/legacy ' }, homeDir }), path.join(homeDir, 'legacy'));
  assert.equal(mcodeDataDir({ env: { MINIMAX_DATA_DIR: '~/current', MAVIS_DATA_DIR: '/legacy', MINIMAX_PROFILE: 'work' }, homeDir }),
    path.join(homeDir, 'current'));
});

test('a missing database is not installed and has no rows', async (t) => {
  const { dataDir } = await fixture(t, { create: false });
  const result = await loadMcodeDashboard({ dataDir, nowMs });
  assert.deepEqual(result, { generatedAtMs: nowMs,
    provider: { installed: false, status: 'missing', message: '', threadCount: 0 }, threads: [] });
});

test('rows use only main visible recent sessions and safe metadata', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { title: '  Fix the reader  ', extra_data_json: JSON.stringify({ effectiveModel: 'moonshot/synthetic' }) });
  addSession(database, 2, { title: '', history_relative_dir: '../outside' });
  addSession(database, 3, { title: 'Child', parent_session_id: id(1) });
  addSession(database, 4, { title: 'Hidden', visibility: 'hidden' });
  addSession(database, 5, { title: 'Peek', session_kind: 'peek' });
  addSession(database, 6, { title: 'Task', session_kind: 'task' });
  addSession(database, 7, { title: 'Cron', session_kind: 'cron' });
  addSession(database, 8, { title: 'Old', updated_at_ms: nowMs - 7 * dayMs - 1 });
  addSession(database, 9, { title: 'Archived', archived: 1, extra_data_json: '{bad' });
  addSession(database, 10, { title: 'Bad absolute history', history_relative_dir: '/outside' });
  const result = await loadMcodeDashboard({ dataDir, nowMs });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([...rows.keys()].sort(), [id(1), id(2), id(9), id(10)].sort());
  assert.deepEqual({ ...rows.get(id(1)) }, {
    id: `mcode:${id(1)}`, externalId: id(1), provider: 'mcode', providerLabel: 'MiniMax Code', source: 'mcode', surface: 'cli',
    title: 'Fix the reader', cwd: '/work/demo', projectName: 'demo', model: 'moonshot/synthetic', archived: false,
    createdAtMs: nowMs - 60_000, updatedAtMs: nowMs - 1000, transcriptActivityAtMs: nowMs - 1000, canOpen: false,
    lifecycleRunning: false, mcodeStatus: { state: 'idle', reason: 'The last task ended.' },
    latestLifecycleKind: 'task_complete', latestLifecycleAtMs: nowMs - 1000, latestTaskEndedAtMs: nowMs - 1000,
    [MCODE_HISTORY_FILE]: path.join(dataDir, 'v2/sessions/2026/12/17/session-1/messages.jsonl'),
  });
  assert.equal(rows.get(id(2)).title, `MiniMax Code session ${id(2).slice(4, 12)}`);
  assert.equal(MCODE_HISTORY_FILE in rows.get(id(2)), false);
  assert.equal(MCODE_HISTORY_FILE in rows.get(id(10)), false);
  assert.equal(rows.get(id(9)).archived, true);
  assert.equal(rows.get(id(9)).model, '');
  assert.equal(JSON.stringify(result).includes('PRIVATE_RECORD'), false);
  assert.equal(result.provider.threadCount, 4);
});

test('statuses follow live locks and terminal session states', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { status: 'started' });
  addLock(database, 1);
  addSession(database, 2, { status: 'started' });
  addLock(database, 2, { owner_id: 'turn-lease:4343:instance.uuid' });
  addSession(database, 3, { status: 'started' });
  addSession(database, 4, { status: 'idle' });
  addSession(database, 5, { status: 'error' });
  addSession(database, 6, { status: 'aborted' });
  addSession(database, 7, { status: 'interrupted' });
  addSession(database, 8, { status: 'started' });
  addLock(database, 8, { owner_id: 'not-a-turn-owner' });
  const result = await loadMcodeDashboard({ dataDir, nowMs, isAlive: (pid) => pid === 4242 });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.equal(rows.get(id(1)).mcodeStatus.state, 'working');
  assert.deepEqual([rows.get(id(1)).lifecycleRunning, rows.get(id(1)).agentStartedAtMs, rows.get(id(1)).live],
    [true, nowMs - 5000, true]);
  for (const n of [2, 3, 8]) {
    assert.equal(rows.get(id(n)).mcodeStatus.state, 'unknown');
    assert.equal(rows.get(id(n)).mcodeStatus.reason, 'The last turn did not end, and no live MiniMax Code process holds it.');
    assert.equal(rows.get(id(n)).lifecycleRunning, undefined);
  }
  assert.deepEqual([rows.get(id(4)).mcodeStatus.state, rows.get(id(4)).latestLifecycleKind], ['idle', 'task_complete']);
  assert.deepEqual([rows.get(id(5)).mcodeStatus.state, rows.get(id(5)).mcodeStatus.reason, rows.get(id(5)).latestLifecycleKind],
    ['idle', 'The last task failed.', 'failed']);
  for (const n of [6, 7]) assert.deepEqual([rows.get(id(n)).mcodeStatus.state, rows.get(id(n)).latestLifecycleKind], ['idle', undefined]);
  const board = buildSwitchboardDashboard(result.threads, [], nowMs);
  const boardStates = new Map(board.threads.map((row) => [row.externalId, row.state]));
  assert.deepEqual(Object.fromEntries(boardStates), { [id(1)]: 'working', [id(2)]: 'unknown', [id(3)]: 'unknown',
    [id(4)]: 'idle', [id(5)]: 'idle', [id(6)]: 'idle', [id(7)]: 'idle', [id(8)]: 'unknown' });
});

test('a pending question with a live turn overrides the stored terminal state without reading its text', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { status: 'idle' });
  addLock(database, 1);
  addQuestion(database, 1);
  database.prepare('insert into questionnaire_requests values (?, ?, ?, ?, ?)')
    .run('answered', id(1), 'answered', nowMs + 1000, 'PRIVATE_QUESTION');
  const result = await loadMcodeDashboard({ dataDir, nowMs, isAlive: (pid) => pid === 4242 });
  const thread = result.threads[0];
  assert.deepEqual(thread.mcodeStatus, { state: 'waiting', reason: 'The current tool is waiting for an answer.' });
  assert.deepEqual([thread.userQuestionBlocking, thread.awaitingUserInput, thread.latestUserQuestionAtMs,
    thread.latestBlockingQuestionAtMs, thread.latestLifecycleKind], [true, true, nowMs - 1000, nowMs - 1000, undefined]);
  assert.equal(buildSwitchboardDashboard(result.threads, [], nowMs).threads[0].state, 'waiting');
  assert.equal(JSON.stringify(result).includes('PRIVATE_QUESTION'), false);
});

test('a pending question without a live turn or in an archived session does not wait', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { status: 'idle' });
  addQuestion(database, 1);
  addSession(database, 2, { status: 'started', archived: 1 });
  addLock(database, 2);
  addQuestion(database, 2);
  addSession(database, 3, { status: 'started' });
  addLock(database, 3, { owner_id: 'turn-lease:4343:instance.uuid' });
  addQuestion(database, 3);
  const result = await loadMcodeDashboard({ dataDir, nowMs, isAlive: (pid) => pid === 4242, ...closed });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([1, 2, 3].map((n) => rows.get(id(n)).mcodeStatus.state), ['idle', 'working', 'unknown']);
  for (const n of [1, 2, 3]) assert.equal(rows.get(id(n)).awaitingUserInput, undefined);
  assert.equal(buildSwitchboardDashboard(result.threads, [], nowMs).threads.some((row) => row.state === 'waiting'), false);
});

async function waitingState(t, options) {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { status: 'idle' });
  addQuestion(database, 1);
  const result = await loadMcodeDashboard({ dataDir, nowMs, platform: 'linux', isAlive: () => false,
    liveSessions: () => new Set(), hookRecords: () => [], processStart: () => null, ...options });
  assert.equal(result.threads[0].awaitingUserInput, true);
  assert.equal(buildSwitchboardDashboard(result.threads, [], nowMs).threads[0].state, 'waiting');
  return result.threads[0].mcodeStatus;
}

test('a pending question waits without a turn lock when a live mcode has --session in its argv', async (t) => {
  assert.deepEqual(await waitingState(t, { liveSessions: () => new Set([id(1)]) }),
    { state: 'waiting', reason: 'The current tool is waiting for an answer.' });
});

test('a pending question waits without a turn lock when its hook record matches a live mcode', async (t) => {
  assert.deepEqual(await waitingState(t, { hookRecords: () => [{ conversationId: id(1), agyPid: 5151, agyStartTicks: '777' }],
    processStart: (pid) => pid === 5151 ? '777' : null }), { state: 'waiting', reason: 'The current tool is waiting for an answer.' });
});

test('a pending question with a stale hook record or in an archived session does not wait', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { status: 'idle' });
  addQuestion(database, 1);
  addSession(database, 2, { status: 'idle' });
  addQuestion(database, 2);
  addSession(database, 3, { status: 'idle', archived: 1 });
  addQuestion(database, 3);
  const result = await loadMcodeDashboard({ dataDir, nowMs, platform: 'linux', isAlive: () => false,
    liveSessions: () => new Set([id(3)]),
    hookRecords: () => [{ conversationId: id(1), agyPid: 6060, agyStartTicks: '777' },
      { conversationId: id(2), agyPid: 5151, agyStartTicks: '778' }, { conversationId: id(3), agyPid: 5151, agyStartTicks: '777' }],
    processStart: (pid) => pid === 5151 ? '777' : null });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  for (const n of [1, 2, 3]) {
    assert.equal(rows.get(id(n)).mcodeStatus.state, 'idle');
    assert.equal(rows.get(id(n)).awaitingUserInput, undefined);
  }
});

test('of two records of one mcode process, only the newer one is open (/resume)', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { status: 'idle' });
  addQuestion(database, 1);
  addSession(database, 2, { status: 'idle' });
  addQuestion(database, 2);
  const result = await loadMcodeDashboard({ dataDir, nowMs, platform: 'linux', isAlive: () => false, liveSessions: () => new Set(),
    hookRecords: () => [{ conversationId: id(1), agyPid: 5151, agyStartTicks: '777', stateAtMs: nowMs - 9000 },
      { conversationId: id(2), agyPid: 5151, agyStartTicks: '777', stateAtMs: nowMs - 2000 }],
    processStart: (pid) => pid === 5151 ? '777' : null });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([rows.get(id(1)).mcodeStatus.state, rows.get(id(2)).mcodeStatus.state], ['idle', 'waiting']);
});

test('only a pending question without a turn lock checks processes, also on Windows', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { status: 'idle' });
  addSession(database, 2, { status: 'started' });
  addLock(database, 2);
  addSession(database, 3, { status: 'idle' });
  addLock(database, 3);
  addQuestion(database, 3);
  const calls = { liveSessions: 0, hookRecords: 0, processStart: 0 };
  const stubs = { isAlive: (pid) => pid === 4242,
    liveSessions: () => { calls.liveSessions++; return new Set(); }, hookRecords: () => { calls.hookRecords++; return []; },
    processStart: () => { calls.processStart++; return null; } };
  const result = await loadMcodeDashboard({ dataDir, nowMs, platform: 'linux', ...stubs });
  assert.deepEqual([1, 2, 3].map((n) => result.threads.find((row) => row.externalId === id(n)).mcodeStatus.state),
    ['idle', 'working', 'waiting']);
  // The Linux kitty focus reads the hook records once per scan.
  assert.deepEqual(calls, { liveSessions: 0, hookRecords: 1, processStart: 0 });
  addSession(database, 4, { status: 'idle' });
  addQuestion(database, 4);
  const windows = await loadMcodeDashboard({ dataDir, nowMs, platform: 'win32', findExecutable: () => '', ...stubs });
  assert.equal(windows.threads.find((row) => row.externalId === id(4)).mcodeStatus.state, 'idle');
  assert.deepEqual(calls, { liveSessions: 1, hookRecords: 2, processStart: 0 });
});

test('live background commands and subagents count on the root row without their text', async (t) => {
  const { dataDir, database } = await fixture(t);
  database.exec(TASKS_TABLE);
  addSession(database, 1);
  addSession(database, 2);
  addSession(database, 3);
  addTask(database, 1, { kind: 'bash' });
  addTask(database, 1, { kind: 'bash', status: 'queued' });
  addTask(database, 1, { kind: 'subagent', status: 'stopping', executionMode: 'background' });
  addTask(database, 1, { kind: 'subagent', executionMode: 'foreground' });
  addTask(database, 1, { kind: 'bash', pid: 4343 });
  addTask(database, 1, { kind: 'subagent', pid: 4343 });
  for (const status of ['succeeded', 'failed', 'canceled', 'lost']) addTask(database, 1, { kind: 'bash', status });
  addTask(database, 1, { kind: 'bash', isDeleted: 1 });
  addTask(database, 1, { kind: 'monitor' });
  addTask(database, 1, { kind: 'bash', recordJson: '{bad' });
  addTask(database, 1, { kind: 'bash', recordJson: JSON.stringify({ metadata: { runtimeOwnerId: 'turn-lease:4242:instance.uuid' } }) });
  addTask(database, 2, { kind: 'subagent' });
  addTask(database, 3, { kind: 'bash', pid: 4343 });
  const result = await loadMcodeDashboard({ dataDir, nowMs, isAlive: (pid) => pid === 4242 });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([rows.get(id(1)).backgroundCommands, rows.get(id(1)).backgroundAgents], [2, 1]);
  assert.deepEqual([rows.get(id(2)).backgroundCommands, rows.get(id(2)).backgroundAgents], [undefined, 1]);
  assert.equal('backgroundCommands' in rows.get(id(3)) || 'backgroundAgents' in rows.get(id(3)), false);
  assert.doesNotMatch(JSON.stringify(result), /PRIVATE_|instance\.uuid/);
  const board = new Map(buildSwitchboardDashboard(result.threads, [], nowMs).threads.map((row) => [row.externalId, row]));
  assert.deepEqual([board.get(id(1)).backgroundCommands, board.get(id(1)).backgroundAgents], [2, 1]);
});

test('subagent sessions nested under a root count as embedded subagents', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1);
  addSession(database, 2);
  addSession(database, 11, { session_kind: 'task', parent_session_id: id(1), updated_at_ms: nowMs - 500 });
  addSession(database, 12, { session_kind: 'task', parent_session_id: id(11), updated_at_ms: nowMs - 200 });
  addSession(database, 13, { session_kind: 'task', parent_session_id: id(12), updated_at_ms: nowMs - 700 });
  addSession(database, 14, { session_kind: 'peek', parent_session_id: id(1), updated_at_ms: nowMs - 100 });
  addSession(database, 15, { session_kind: 'cron', parent_session_id: id(1) });
  addSession(database, 16, { session_kind: 'task', parent_session_id: id(14) });
  const result = await loadMcodeDashboard({ dataDir, nowMs });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([rows.get(id(1)).embeddedSubagentCount, rows.get(id(1)).embeddedSubagentUpdatedAtMs], [3, nowMs - 200]);
  assert.equal('embeddedSubagentCount' in rows.get(id(2)), false);
  const board = new Map(buildSwitchboardDashboard(result.threads, [], nowMs).threads.map((row) => [row.externalId, row]));
  assert.deepEqual([board.get(id(1)).subagentCount, board.get(id(2)).subagentCount], [3, 0]);
});

test('a database without the background task table has no counts and no error', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1);
  const result = await loadMcodeDashboard({ dataDir, nowMs, isAlive: () => true });
  assert.equal(result.provider.status, 'ready');
  assert.equal(['backgroundCommands', 'backgroundAgents', 'embeddedSubagentCount'].some((key) => key in result.threads[0]), false);
});

test('maxCount keeps the newest rows and one bad row is skipped', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1, { updated_at_ms: nowMs - 3000 });
  addSession(database, 2, { updated_at_ms: nowMs - 1000 });
  addSession(database, 3, { updated_at_ms: nowMs - 2000 });
  addSession(database, 4, { session_id: 'bad-id', updated_at_ms: nowMs });
  const result = await loadMcodeDashboard({ dataDir, nowMs, maxCount: 3 });
  assert.deepEqual(result.threads.map((row) => row.externalId), [id(2), id(3)]);
});


test('the source loader keeps mcode labels and the watcher accepts only its database and WAL', async (t) => {
  const { dataDir, database } = await fixture(t);
  addSession(database, 1);
  const dashboard = await loadSwitchboardDashboard({ sources: [{ id: 'mcode', provider: 'mcode', label: 'MiniMax Code',
    dataDir, launcher: '', enabled: true, builtin: true }], nowMs });
  assert.deepEqual([dashboard.providers[0].status, dashboard.threads.length], ['ready', 1]);
  assert.deepEqual([dashboard.threads[0].sourceId, dashboard.threads[0].providerLabel, dashboard.threads[0].chat],
    ['mcode', 'MiniMax Code', true]);
  const spec = switchboardWatchPaths({ mcodeDir: dataDir }).find((item) => item.source === 'mcode');
  assert.deepEqual([spec.path, spec.optional], [path.join(dataDir, 'v2', 'sqlite'), true]);
  assert.deepEqual(['runtime-state.sqlite', 'runtime-state.sqlite-wal', 'other.sqlite', ''].map((name) => spec.acceptEvent(name)),
    [true, true, false, true]);
});

// Made-up hook records and a made-up /proc: kitty 300 -> mcode 400 (start ticks 4377321), kitty remote control on `unix:@kitty-300`.
async function kittyPlace(t, records) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-focus-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const recordsDir = path.join(home, 'records'), procDir = path.join(home, 'proc');
  for (const [pid, comm, ppid] of [[300, 'kitty', 1], [400, 'node', 300], [500, 'node', 1]]) {
    await mkdir(path.join(procDir, String(pid)), { recursive: true });
    await writeFile(path.join(procDir, String(pid), 'stat'), `${pid} (${comm}) S ${ppid} ${Array(17).fill('0').join(' ')} 1 0 0\n`);
  }
  await mkdir(recordsDir, { recursive: true });
  for (const [number, fields] of records) {
    await writeFile(path.join(recordsDir, `${id(number)}.json`), JSON.stringify({ conversationId: id(number), workspace: '/work/demo',
      state: 'working', stateAtMs: nowMs - 1000, createdAtMs: nowMs - 9000, event: 'PreInvocation', agyPid: 400, agyStartTicks: '4377321',
      kittyWindowId: '7', kittyPid: '300', kittyListenOn: 'unix:@kitty-300', ...fields }), { mode: 0o600 });
  }
  return { recordsDir, procDir, startOf: async (pid) => ({ 400: '4377321', 500: '88' })[pid] ?? null };
}

test('on Linux a live session with a kitty window can focus; a dead process or a bad kitty target cannot', { skip: process.platform === 'win32' }, async (t) => {
  const { dataDir, database } = await fixture(t);
  for (const n of [1, 2, 3, 4]) {
    addSession(database, n, { status: 'started', ...(n === 4 ? { archived: 1 } : {}) });
    addLock(database, n);
  }
  // 2: the process ended (other start ticks); 3: mcode 500 has no kitty ancestor; 4: archived.
  const place = await kittyPlace(t, [[1, {}], [2, { agyStartTicks: '1' }], [3, { agyPid: 500, agyStartTicks: '88' }], [4, {}]]);
  const result = await loadMcodeDashboard({ dataDir, nowMs, platform: 'linux', isAlive: (pid) => pid === 4242, liveSessions: () => new Set(),
    recordsDir: place.recordsDir, procDir: place.procDir, processStart: place.startOf });
  const rows = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([1, 2, 3, 4].map((n) => rows.get(id(n)).canFocus), [true, undefined, undefined, undefined]);
  const built = buildSwitchboardDashboard(result.threads, [], nowMs).threads.find((row) => row.externalId === id(1));
  assert.deepEqual([built.canFocus, built.canOpen, built.state], [true, true, 'working']);
  // A focusable row never takes the resume path.
  assert.throws(() => checkOpenTarget({ ...built, canResume: true }, 'resume'), /cannot open from ASB/);
  // The board open focuses its kitty window (and raises kitty), not a new mcode.
  const calls = [];
  const exec = async (args) => { calls.push(args); return args.includes('ls') ? JSON.stringify([{ id: 1, wm_class: 'kitty',
    tabs: [{ windows: [{ id: 7, title: 'minimax-code' }] }] }]) : ''; };
  const opened = await openSwitchboardThread(built, { platform: 'linux', mcodeRecordsDir: place.recordsDir, procDir: place.procDir,
    startOf: place.startOf, exec });
  assert.equal(opened.method, 'mcode-kitty-focus');
  assert.equal(opened.raise.window.pid, 300);
  assert.deepEqual(calls[0], ['@', '--to', 'unix:@kitty-300', 'focus-window', '--match', 'id:7']);
});

test('focusMcodeInKitty checks the record again and fails with one error', { skip: process.platform === 'win32' }, async (t) => {
  const place = await kittyPlace(t, [[1, {}]]);
  const calls = [];
  const exec = async (args) => { calls.push(args); return ''; };
  const result = await focusMcodeInKitty({ id: id(1), ...place, exec });
  assert.deepEqual([result.opened, result.method, result.kittyPid], [true, 'mcode-kitty-focus', 300]);
  assert.deepEqual(calls[0], ['@', '--to', 'unix:@kitty-300', 'focus-window', '--match', 'id:7']);
  calls.length = 0;
  await assert.rejects(focusMcodeInKitty({ id: id(1), ...place, startOf: async () => '1', exec }), { message: MCODE_KITTY_FOCUS_ERROR });
  await assert.rejects(focusMcodeInKitty({ id: id(2), ...place, exec }), { message: MCODE_KITTY_FOCUS_ERROR });
  await assert.rejects(focusMcodeInKitty({ id: '../x', ...place, exec }), { message: MCODE_KITTY_FOCUS_ERROR });
  assert.deepEqual(calls, []);
  await assert.rejects(focusMcodeInKitty({ id: id(1), ...place, exec: async () => { throw new Error('no kitty'); } }), { message: MCODE_KITTY_FOCUS_ERROR });
});
