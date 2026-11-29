import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { mkdir, mkdtemp, rm, utimes, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { loadClaudeDesktopCodeThreads } from '../src/claude-data.mjs';
import { loadClaudeCliThreads } from '../src/claude-cli-data.mjs';
import { loadCodexDashboard } from '../src/codex-data.mjs';
import { loadOpenCodeDashboard, openCodeModel } from '../src/opencode-data.mjs';
import { exportBody, exportLocalSessions, validExport } from '../src/machine-peers.mjs';
import { validScopeTag } from '../src/session-references.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer, rowEffortValue, rowModelValue } from '../src/switchboard.mjs';

// The `validExport` of ASB commit ab29581, copied for one test: a member of that version must still keep a row that has the newer
// `model` and `effort` keys. Do not change it.
const OLD = { STRING: (value) => typeof value === 'string' && value.length <= 4096,
  NUMBER: (value) => typeof value === 'number' && Number.isFinite(value), BOOLEAN: (value) => typeof value === 'boolean',
  POSITIVE_COUNT: (value) => Number.isSafeInteger(value) && value > 0 };
const OLD_EXPORT_FIELDS = {
  id: OLD.STRING, externalId: OLD.STRING, provider: OLD.STRING, providerLabel: OLD.STRING, surface: (value) => ['app', 'cli'].includes(value),
  inTerminal: (value) => value === true,
  title: OLD.STRING, cwd: OLD.STRING, projectName: OLD.STRING, archived: OLD.BOOLEAN, updatedAtMs: OLD.NUMBER, subagentCount: OLD.NUMBER,
  state: (value) => ['working', 'waiting', 'idle', 'unknown'].includes(value), reason: OLD.STRING, workingSinceMs: OLD.NUMBER,
  nativeUnread: (value) => value === null || OLD.BOOLEAN(value), readStatus: OLD.STRING, questionPending: OLD.BOOLEAN, questionAtMs: OLD.NUMBER, actionRequired: OLD.BOOLEAN, actionAtMs: OLD.NUMBER,
  lastOutcome: OLD.STRING, processEnded: OLD.BOOLEAN, failedAtMs: OLD.NUMBER, completionAtMs: OLD.NUMBER, limitResetsAtMs: OLD.NUMBER,
  backgroundCommands: OLD.POSITIVE_COUNT, backgroundAgents: OLD.POSITIVE_COUNT,
  sourceId: OLD.STRING, sourceLabel: OLD.STRING, sourceColor: (value) => value === null || OLD.STRING(value), sourceShowMarker: OLD.BOOLEAN, sourceCount: OLD.NUMBER,
  referenceScope: validScopeTag, referenceUnavailable: OLD.STRING,
};
const OLD_MESSAGE_FIELDS = new Set(['canMessage', 'messageReason']);
const oldPick = (row) => Object.fromEntries(Object.keys(OLD_EXPORT_FIELDS)
  .filter((key) => row[key] !== undefined && !OLD_MESSAGE_FIELDS.has(key))
  .map((key) => [key, typeof row[key] === 'string' ? row[key].toWellFormed() : row[key]]));
function validExportAb29581(value, member) {
  if (!value || typeof value !== 'object' || value.api !== 1 || value.machineId !== member.machineId || !Array.isArray(value.rows)
    || value.rows.length > 5000 || !value.keys || typeof value.keys !== 'object' || Array.isArray(value.keys) || !Array.isArray(value.incoming)) return null;
  const rows = value.rows.filter((row) => row && typeof row === 'object' && typeof row.id === 'string' && row.id && row.id.length <= 512
    && Object.keys(OLD_EXPORT_FIELDS).every((key) => OLD_MESSAGE_FIELDS.has(key) || row[key] === undefined || OLD_EXPORT_FIELDS[key](row[key])))
    .map((row) => oldPick(row));
  const ids = new Set(rows.map((row) => row.id));
  const keys = Object.fromEntries(Object.entries(value.keys).filter(([id, list]) => ids.has(id) && Array.isArray(list))
    .map(([id, list]) => [id, list.filter((key) => typeof key === 'string' && key && key.length <= 300).slice(0, 64)]));
  const incoming = value.incoming.filter((message) => message && ids.has(message.to) && typeof message.from === 'string'
    && message.from && message.from.length <= 300 && OLD.NUMBER(message.atMs)).slice(0, 500)
    .map(({ to, from, atMs }) => ({ to, from, atMs }));
  return { refreshIntervalMs: value.refreshIntervalMs === 2_000 ? 2_000 : 5_000, rows, keys, incoming };
}

const nowMs = Date.parse('2026-11-28T12:00:00Z');
const uuid = '123e4567-e89b-12d3-a456-426614174000';
const B = { machineId: 'b'.repeat(16), name: 'engine-b' };
const jsonl = (records) => `${records.map((record) => JSON.stringify(record)).join('\n')}\n`;

async function temp(t, name) {
  const dir = await mkdtemp(path.join(os.tmpdir(), `asb-${name}-`));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

const rowOf = (thread) => buildSwitchboardDashboard([thread], [], nowMs).threads[0];

test('a row model is 1 to 64 code points without control characters, and an effort matches its pattern', () => {
  assert.deepEqual([rowModelValue('claude-opus-5-5'), rowModelValue(''), rowModelValue(undefined)], ['claude-opus-5-5', '', '']);
  assert.equal(rowModelValue('claude\u0001opus\u007f-5'), 'claudeopus-5');
  assert.equal(rowModelValue('\u0001\u0002'), '');
  // 64 code points pass, 65 do not; code points count, not UTF-16 units.
  assert.equal(rowModelValue('😀'.repeat(64)), '😀'.repeat(64));
  assert.equal(rowModelValue('😀'.repeat(65)), '');
  assert.equal(rowModelValue('a'.repeat(64)), 'a'.repeat(64));
  assert.equal(rowModelValue('a'.repeat(65)), '');
  for (const [value, expected] of [['max', 'max'], ['high-2', 'high-2'], ['', ''], ['MAX', ''], ['xhigh_x', ''], ['2high', ''],
    ['a'.repeat(16), 'a'.repeat(16)], ['a'.repeat(17), ''], [7, '']]) {
    assert.equal(rowEffortValue(value), expected, String(value));
  }
  // A made-up thread with neither value gives a row with neither key, never an empty one.
  for (const thread of [{ id: 'r1', provider: 'codex', updatedAtMs: nowMs, model: '', reasoningEffort: '' },
    { id: 'r2', provider: 'codex', updatedAtMs: nowMs }]) {
    const row = rowOf(thread);
    assert.deepEqual(['model' in row, 'effort' in row], [false, false], thread.id);
  }
  const full = rowOf({ id: 'r3', provider: 'codex', updatedAtMs: nowMs, model: 'gpt-5.5-codex', reasoningEffort: 'high' });
  assert.deepEqual([full.model, full.effort], ['gpt-5.5-codex', 'high']);
});

test('a Claude Desktop Code row reads its record model and effort each scan', async (t) => {
  const root = await temp(t, 'model-desktop');
  const appDir = path.join(root, 'Claude');
  const projectsDir = path.join(root, 'projects');
  const sessions = path.join(appDir, 'claude-code-sessions', 'account');
  await mkdir(sessions, { recursive: true });
  await mkdir(projectsDir, { recursive: true });
  const record = (fields) => ({ sessionId: 'local_one', cliSessionId: uuid, title: 'Made-up session', ...fields });
  const file = path.join(sessions, 'local_one.json');
  const scan = async (atMs) => (await loadClaudeDesktopCodeThreads({ appDir, projectsDir, nowMs: atMs })).threads;
  await writeFile(file, JSON.stringify(record({ model: 'claude-opus-5-5', effort: 'max' })));
  await utimes(file, nowMs / 1000, nowMs / 1000);
  const [first] = await scan(nowMs);
  assert.deepEqual([first.model, first.reasoningEffort], ['claude-opus-5-5', 'max']);
  const firstRow = buildSwitchboardDashboard([first], [], nowMs).threads[0];
  assert.deepEqual([firstRow.model, firstRow.effort], ['claude-opus-5-5', 'max']);
  // The record is read again at the next scan: changed values show.
  await writeFile(file, JSON.stringify(record({ model: 'claude-sonnet-5-5', effort: 'high' })));
  await utimes(file, (nowMs + 5_000) / 1000, (nowMs + 5_000) / 1000);
  const [second] = await scan(nowMs + 5_000);
  assert.deepEqual([second.model, second.reasoningEffort], ['claude-sonnet-5-5', 'high']);
  // No value in the record: no field on the row.
  await writeFile(file, JSON.stringify(record({})));
  await utimes(file, (nowMs + 10_000) / 1000, (nowMs + 10_000) / 1000);
  const row = buildSwitchboardDashboard(await scan(nowMs + 10_000), [], nowMs + 10_000).threads[0];
  assert.deepEqual(['model' in row, 'effort' in row], [false, false]);
});

test('a proxy alias model passes through unchanged, and a control character is removed', async (t) => {
  const root = await temp(t, 'model-alias');
  const appDir = path.join(root, 'Claude');
  const projectsDir = path.join(root, 'projects');
  const sessions = path.join(appDir, 'claude-code-sessions', 'account');
  await mkdir(sessions, { recursive: true });
  await mkdir(projectsDir, { recursive: true });
  const put = async (name, fields) => writeFile(path.join(sessions, `${name}.json`),
    JSON.stringify({ sessionId: name, title: name, ...fields }));
  await put('local_alias', { model: 'claude-fable-5-dd-rekrow', effort: 'max' });
  await put('local_odd', { model: 'claude\u0001opus\u009f-5', effort: 'HIGH' });
  const threads = (await loadClaudeDesktopCodeThreads({ appDir, projectsDir, nowMs })).threads;
  const rows = new Map(buildSwitchboardDashboard(threads, [], nowMs).threads.map((row) => [row.id, row]));
  const alias = rows.get('claude-desktop-code:local_alias');
  assert.deepEqual([alias.model, alias.effort], ['claude-fable-5-dd-rekrow', 'max']);
  const odd = rows.get('claude-desktop-code:local_odd');
  assert.deepEqual([odd.model, 'effort' in odd], ['claudeopus-5', false]);
});

test('a Claude Code CLI row takes the newest assistant model and no effort', async (t) => {
  const projectsDir = await temp(t, 'model-cli');
  const project = path.join(projectsDir, 'project');
  await mkdir(project, { recursive: true });
  await writeFile(path.join(project, 'cli-one.jsonl'), jsonl([
    { type: 'user', timestamp: new Date(nowMs - 60_000).toISOString(), sessionId: 'cli-one', cwd: '/work/cli', entrypoint: 'cli',
      message: { role: 'user', content: 'Made-up task' } },
    { type: 'assistant', timestamp: new Date(nowMs - 50_000).toISOString(), sessionId: 'cli-one',
      message: { role: 'assistant', model: 'claude-sonnet-4-6', stop_reason: 'tool_use', content: [] } },
    { type: 'assistant', timestamp: new Date(nowMs - 40_000).toISOString(), sessionId: 'cli-one',
      message: { role: 'assistant', model: 'claude-opus-4-7', stop_reason: 'end_turn', content: [] } },
  ]));
  const { threads } = await loadClaudeCliThreads({ projectsDir, nowMs, desktopSessionIds: new Set() });
  const row = buildSwitchboardDashboard(threads, [], nowMs).threads[0];
  assert.deepEqual([row.model, 'effort' in row], ['claude-opus-4-7', false]);
});

test('a Codex row takes the state row model and reasoning effort', async (t) => {
  const dir = await temp(t, 'model-codex');
  const dbPath = path.join(dir, 'state_7.sqlite');
  const database = new DatabaseSync(dbPath);
  database.exec(`create table threads (
    id text primary key, rollout_path text, created_at integer, updated_at integer,
    created_at_ms integer, updated_at_ms integer, source text, model_provider text,
    cwd text, title text, sandbox_policy text, approval_mode text, tokens_used integer,
    archived integer, git_sha text, git_branch text, git_origin_url text, cli_version text,
    first_user_message text, agent_nickname text, agent_role text, memory_mode text,
    model text, reasoning_effort text, name text, is_pinned integer, thread_source text,
    originator text, agent_path text, creator_account_id text, creator_user_id text
  );`);
  database.prepare(`insert into threads (id, source, model_provider, cwd, title, archived, updated_at_ms, model, reasoning_effort)
    values (?, ?, ?, ?, ?, ?, ?, ?, ?)`).run(uuid, 'vscode', 'openai', '/work/codex', 'Made-up Codex task', 0, nowMs, 'gpt-5.5-codex', 'medium');
  database.close();
  const dashboard = await loadCodexDashboard({ databasePath: dbPath, sessionIndexPath: path.join(dir, 'absent-index'),
    globalStatePath: path.join(dir, 'absent-state'), nowMs, fetchImpl: () => assert.fail('Network call') });
  const row = buildSwitchboardDashboard(dashboard.threads, [], nowMs).threads[0];
  assert.deepEqual([row.model, row.effort], ['gpt-5.5-codex', 'medium']);
});

test('an OpenCode row takes the session model column, and no model when the column is absent', async (t) => {
  const dir = await temp(t, 'model-opencode');
  const base = { directory: '/work/app', time_created: nowMs - 120_000, time_updated: nowMs - 60_000 };
  const create = (columns, folder = dir) => {
    const database = new DatabaseSync(path.join(folder, 'opencode.db'));
    database.exec(`create table session_v2 (${columns.map((name) => `${name} ${name.startsWith('time_') ? 'integer' : 'text'}`).join(', ')})`);
    database.exec('create table session_message (session_id text, type text, time_created integer, data text)');
    return database;
  };
  const columns = ['id', 'project_id', 'parent_id', 'slug', 'directory', 'title', 'time_created', 'time_updated',
    'time_archived', 'time_suspended', 'time_idle', 'time_viewed', 'idle_outcome'];
  let database = create([...columns, 'model']);
  database.prepare('insert into session_v2 (id, directory, title, time_created, time_updated, model) values (?, ?, ?, ?, ?, ?)')
    .run('ses_model', base.directory, 'Made-up OpenCode task', base.time_created, base.time_updated, 'anthropic/claude-sonnet-5-5');
  database.close();
  let row = buildSwitchboardDashboard((await loadOpenCodeDashboard({ dataDir: dir, nowMs })).threads, [], nowMs).threads[0];
  assert.deepEqual([row.model, 'effort' in row], ['anthropic/claude-sonnet-5-5', false]);
  // An older OpenCode without the column: the row has no model, and the scan still reads the session. Its own folder, because the
  // loader keeps a result per database file stat, and a new file at the same path can have the same size and time.
  const olderDir = await temp(t, 'model-opencode-older');
  database = create(columns, olderDir);
  database.prepare('insert into session_v2 (id, directory, title, time_created, time_updated) values (?, ?, ?, ?, ?)')
    .run('ses_old', base.directory, 'Older OpenCode task', base.time_created, base.time_updated);
  database.close();
  row = buildSwitchboardDashboard((await loadOpenCodeDashboard({ dataDir: olderDir, nowMs })).threads, [], nowMs).threads[0];
  assert.deepEqual([row.id, 'model' in row, 'effort' in row], ['ses_old', false, false]);
});

test('the local dashboard route carries the model and effort of a row', async (t) => {
  const thread = { id: 'made-up-row', externalId: uuid, provider: 'claude-desktop-code', source: 'claude-desktop-code',
    title: 'Made-up session', cwd: '/work/made-up', updatedAtMs: nowMs, model: 'claude-opus-5-5', reasoningEffort: 'max' };
  const server = createSwitchboardServer({ pendingStatePath: false, palettePath: '', dashboardWatchPaths: [],
    loadDashboard: async ({ workingStarts, rowCache }) => buildSwitchboardDashboard([thread], [], nowMs,
      { machineId: '', machineName: 'Made-up' }, workingStarts, rowCache) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const dashboard = await (await fetch(`http://127.0.0.1:${server.address().port}/api/dashboard`)).json();
  assert.deepEqual([dashboard.threads[0].model, dashboard.threads[0].effort], ['claude-opus-5-5', 'max']);
});

test('a member row exports its model and effort, the old validator keeps the row, and a bad value drops only the field', () => {
  const thread = (extra) => ({ id: 'claude-desktop-code:local_one', externalId: 'local_one', provider: 'claude-desktop-code',
    source: 'claude-desktop-code', surface: 'app', title: 'Made-up session', cwd: '/work/made-up', updatedAtMs: nowMs, ...extra });
  const board = (extra) => buildSwitchboardDashboard([thread(extra)], [], nowMs, B);
  const exported = exportLocalSessions(board({ model: 'claude-opus-5-5', reasoningEffort: 'max' }), B, nowMs);
  assert.deepEqual([exported.rows[0].model, exported.rows[0].effort], ['claude-opus-5-5', 'max']);
  const body = JSON.parse(exportBody(exported).body);
  const [kept] = validExport(body, B).rows;
  assert.deepEqual([kept.model, kept.effort], ['claude-opus-5-5', 'max']);
  // The validator of ab29581 ignores unknown keys: the row stays, without the two fields.
  const [old] = validExportAb29581(body, B).rows;
  assert.deepEqual([old.id, 'model' in old, 'effort' in old], [exported.rows[0].id, false, false]);
  // A bad value drops only that field, and the row stays; the other good field stays too.
  for (const [bad, good] of [[{ model: '' }, { 'effort': 'max' }], [{ model: 'a'.repeat(65) }, { 'effort': 'max' }],
    [{ effort: 'MAX' }, { model: 'claude-opus-5-5' }], [{ effort: 'a'.repeat(17) }, { model: 'claude-opus-5-5' }],
    [{ model: 5 }, { 'effort': 'max' }]]) {
    const value = { ...body, rows: [{ ...body.rows[0], ...bad }] };
    const [row] = validExport(value, B).rows;
    assert.equal(row.id, body.rows[0].id, JSON.stringify(bad));
    for (const [key, expected] of Object.entries(good)) assert.equal(row[key], expected, JSON.stringify(bad));
  }
  // A bad value in the local export is not sent: `pick` leaves the field out.
  const bad = exportLocalSessions(board({ model: '', reasoningEffort: 'MAX' }), B, nowMs);
  assert.deepEqual(['model' in bad.rows[0], 'effort' in bad.rows[0]], [false, false]);
  assert.deepEqual([validExport({ ...body, rows: [{ ...body.rows[0], model: '' }] }, B).rows[0].id], [body.rows[0].id]);
  assert.deepEqual([validExport({ ...body, rows: [{ ...body.rows[0], effort: 'MAX' }] }, B).rows[0].id], [body.rows[0].id]);
});

test('an OpenCode model column in JSON gives its id, a plain string stays, and anything else gives no model', () => {
  assert.equal(openCodeModel('{"id":"kimi-k3","providerID":"opencode-go","variant":"made-up"}'), 'kimi-k3');
  assert.equal(openCodeModel('anthropic/claude-sonnet-5-5'), 'anthropic/claude-sonnet-5-5');
  assert.equal(openCodeModel('{"providerID":"made-up"}'), '');
  assert.equal(openCodeModel('{"id":42}'), '');
  assert.equal(openCodeModel('{not json'), '');
  assert.equal(openCodeModel(null), '');
  // The row cut still applies to a long id.
  assert.equal(rowModelValue(openCodeModel(JSON.stringify({ id: 'm'.repeat(65) }))), '');
});
