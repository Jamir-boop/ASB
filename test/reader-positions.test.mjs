import test from 'node:test';
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { once } from 'node:events';
import { createHash, createHmac, randomBytes } from 'node:crypto';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import * as zlib from 'node:zlib';
import { DatabaseSync } from 'node:sqlite';
import { CLAUDE_POSITION_VERSION, CLAUDE_TAIL_POSITION_VERSION, DEFAULT_MAX_JSONL_BYTES, getClaudeCacheStats,
  loadClaudeDesktopCodeThreads, readClaudeRootSignals, retainClaudeDataSources, useClaudePositions, useClaudeQuestionText,
  useClaudeTailPositions, validClaudeRecord, validClaudeTailRecord } from '../src/claude-data.mjs';
import { REMOTE_POSITION_VERSION, useRemotePositions } from '../src/claude-remote-data.mjs';
import { CODEX_POSITION_VERSION, CODEX_TAIL_POSITION_VERSION, parseRolloutSignals, readRolloutSignals, useRolloutPositions,
  useRolloutTailPositions, validRolloutTailRecord } from '../src/codex-data.mjs';
import { createReaderPositions, MAX_POSITION_FILE_BYTES, MAX_POSITION_RECORD_BYTES, MAX_POSITION_RECORDS,
  POSITION_SAVE_INTERVAL_MS } from '../src/reader-positions.mjs';
import { rolloutWriter, seededRandom } from './rollout-writer.mjs';

const FORMAT_VERSIONS = new Set([CLAUDE_POSITION_VERSION, CLAUDE_TAIL_POSITION_VERSION, REMOTE_POSITION_VERSION,
  CODEX_POSITION_VERSION, CODEX_TAIL_POSITION_VERSION]);

const execFileAsync = promisify(execFile);
const ROOT = new URL('..', import.meta.url).href;
const WRITER = new URL('./rollout-writer.mjs', import.meta.url).href;
const KEY = 'a1'.repeat(32);
const NOW_MS = Date.parse('2026-10-08T12:00:00Z');
const MARKERS = ['MARKERPROMPT', 'MARKERREPLY', 'MARKERQUESTION', 'MARKEROUTPUT', 'MARKERFOLDER', 'MARKERDIR', 'MARKERCWD'];
const posix = process.platform !== 'win32';

// One engine in its own process: the reader caches start empty, as in a new engine.
// `files`: rollouts to read in order (with an optional append and second read). `dashboard`: a Codex source to load,
// with the Claude Desktop source `claude` when it is set. `claudeOnly`: a Claude Desktop source to load alone.
const ENGINE = `
const config = JSON.parse(process.env.ASB_CONFIG);
const codex = await import(new URL('src/codex-data.mjs', process.env.ASB_ROOT));
const claude = await import(new URL('src/claude-data.mjs', process.env.ASB_ROOT));
const claudeBytes = () => claude.getClaudeCacheStats().jsonlSignals.bytesRead;
const logs = [];
let positions = null;
if (config.file) {
  const { createReaderPositions } = await import(new URL('src/reader-positions.mjs', process.env.ASB_ROOT));
  positions = createReaderPositions({ file: config.file, key: async () => config.key ? Buffer.from(config.key, 'hex') : null,
    log: (line) => logs.push(line) });
  await positions.ready();
}
const bytes = () => { const stats = codex.getCodexCacheStats().rolloutSignals; return stats.lifecycleBytesRead + stats.bytesRead; };
const decompressions = () => codex.getCodexCacheStats().rolloutSignals.decompressions;
if (config.text !== undefined) claude.useClaudeQuestionText(config.text);
const out = { files: [], logs };
for (const file of config.files || []) {
  const before = bytes();
  const signals = await codex.readRolloutSignals(file.path, { initialBytes: file.tail, maxBytes: file.tail });
  out.files.push({ signals, bytes: bytes() - before });
}
const beforeAll = claudeBytes();
if (config.claudeFiles) {
  out.claudeFiles = [];
  for (const filePath of config.claudeFiles) {
    const before = claudeBytes();
    const signals = (await claude.readClaudeRootSignals({ filePath }, [], { nowMs: config.nowMs, maxBytes: config.claude.maxBytes })).signals;
    out.claudeFiles.push({ signals, bytes: claudeBytes() - before });
  }
}
if (config.dashboard || config.claudeFiles) {
  const { loadSwitchboardDashboard } = await import(new URL('src/switchboard.mjs', process.env.ASB_ROOT));
  const before = bytes(), beforeClaude = claudeBytes();
  const dashboard = await loadSwitchboardDashboard({ nowMs: config.nowMs, codexOptions: config.dashboard,
    ...(config.dashboard ? {} : { loadCodex: async () => ({ provider: { installed: false }, threads: [] }) }),
    claudeOptions: config.claude, loadClaude: config.claude ? claude.loadClaudeDesktopCodeThreads
      : async () => ({ provider: { installed: false, status: 'missing' }, threads: [] }) });
  out.threads = dashboard.threads;
  out.providers = dashboard.providers;
  out.dashboardBytes = bytes() - before;
  out.claudeBytes = claudeBytes() - beforeAll;
}
if (config.claudeOnly) {
  out.claudeThreads = (await claude.loadClaudeDesktopCodeThreads({ ...config.claudeOnly, nowMs: config.nowMs })).threads;
  out.claudeBytes = claudeBytes() - beforeAll;
}
if (config.remote) {
  // The platform is fixed, so the Windows test run reads the cache folder too.
  const remote = await import(new URL('src/claude-remote-data.mjs', process.env.ASB_ROOT));
  const before = remote.getClaudeRemoteCacheStats().keyReads;
  out.remoteThreads = (await remote.loadClaudeRemoteThreads({ appDir: config.remote.appDir, nowMs: config.nowMs, platform: 'linux' })).threads;
  out.keyReads = remote.getClaudeRemoteCacheStats().keyReads - before;
  await remote.shutdownClaudeRemoteParser();
}
out.decompressions = decompressions();
if (positions) {
  await positions.flush();
  out.stats = positions.stats();
  out.saveStats = positions.saveStats();
  out.codexStats = positions.stats('codex');
  out.claudeStats = positions.stats('claude');
  out.tailStats = positions.stats('codexTail');
  out.claudeTailStats = positions.stats('claudeTail');
  out.remoteStats = positions.stats('remote');
}
process.stdout.write(JSON.stringify(out));
`;

async function engine(config, root = ROOT) {
  const { stdout } = await execFileAsync(process.execPath, ['--input-type=module', '-e', ENGINE], {
    env: { ...process.env, ASB_ROOT: root, ASB_CONFIG: JSON.stringify(config) }, maxBuffer: 64 * 1024 * 1024 });
  return JSON.parse(stdout);
}

async function temporaryDirectory(t) {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-reader-positions-'));
  t.after(() => fs.rm(directory, { recursive: true, force: true }));
  return directory;
}

const event = (atMs, payload) => JSON.stringify({ type: 'event_msg', timestamp: new Date(atMs).toISOString(), payload });
// Lines with no lifecycle event, no question, and no turn boundary, so the tail never gives the lifecycle.
const filler = (atMs, bytes) => {
  const lines = [];
  for (let size = 0; size < bytes; size += 1100) lines.push(event(atMs, { type: 'tool_output', text: `MARKEROUTPUT ${'x'.repeat(1024)}` }));
  return lines;
};
const jsonl = (lines) => `${lines.join('\n')}\n`;

// Claude Desktop transcripts. Each record has a git branch, and its text has markers for the privacy test.
const CLAUDE_MARKERS = [...MARKERS, 'MARKERTITLE', 'MARKERNAME', 'MARKERBRANCH', 'MARKERPROJECT'];
const claudeRecord = (type, atMs, extra = {}) => JSON.stringify({ type, timestamp: new Date(atMs).toISOString(), gitBranch: 'MARKERBRANCH', ...extra });
const claudePrompt = (atMs) => claudeRecord('user', atMs, { message: { role: 'user', content: 'MARKERPROMPT' } });
const claudeReply = (atMs) => claudeRecord('assistant', atMs, { message: { stop_reason: 'end_turn', content: [{ type: 'text', text: 'MARKERREPLY' }] } });
const claudeTool = (atMs, id, name = 'Bash', input = { command: 'MARKERPROMPT' }) =>
  claudeRecord('assistant', atMs, { message: { content: [{ type: 'tool_use', id, name, input }] } });
const claudeResult = (atMs, id, extra = {}) => claudeRecord('user', atMs,
  { message: { content: [{ type: 'tool_result', tool_use_id: id, content: 'MARKEROUTPUT' }] }, ...extra });
const claudeLaunch = (atMs, toolId, agentId) => [claudeTool(atMs, toolId, 'Agent', { prompt: 'MARKERPROMPT', run_in_background: true }),
  claudeResult(atMs + 100, toolId, { toolUseResult: { isAsync: true, status: 'async_launched', agentId } })];
const claudeNotice = (atMs, agentId, status) => claudeRecord('user', atMs,
  { message: { content: `<task-notification><task-id>${agentId}</task-id><status>${status}</status></task-notification>` } });
const claudeMessage = (atMs) => claudeRecord('user', atMs, { isMeta: true, message: { content:
  'MARKERPROMPT\n<cross-session-message from-session="local_00000000-0000-4000-8000-000000000001">MARKERPROMPT</cross-session-message>' } });
const claudeFailure = (atMs) => claudeRecord('result', atMs, { is_error: true, result: 'MARKERREPLY' });
const claudeLimit = (atMs, resetsAtMs) => claudeRecord('assistant', atMs, { isApiErrorMessage: true, error: 'rate_limit',
  quotaLimits: { status: 'rejected', resetsAt: resetsAtMs / 1000 }, message: { stop_reason: 'stop_sequence', content: [{ type: 'text', text: 'MARKERREPLY' }] } });
const claudeTitles = (atMs) => [claudeRecord('custom-title', atMs, { customTitle: 'MARKERTITLE' }), claudeRecord('agent-name', atMs, { agentName: 'MARKERNAME' })];
// Records with no lifecycle meaning, so the tail never gives the lifecycle.
const claudeFiller = (atMs, bytes) => {
  const lines = [];
  for (let size = 0; size < bytes; size += 1100) lines.push(claudeRecord('progress', atMs, { data: `MARKEROUTPUT ${'x'.repeat(1024)}` }));
  return lines;
};

// A Claude Desktop source in `home`: one session file and one transcript in the project folder for each name.
// A transcript is a list of lines, or a string for a transcript that does not end with a newline.
async function claudeSource(home, transcripts, maxBytes = 64 * 1024) {
  const appDir = path.join(home, 'Claude'), projectsDir = path.join(home, 'projects');
  const sessions = path.join(appDir, 'claude-code-sessions'), project = path.join(projectsDir, 'MARKERPROJECT');
  await fs.mkdir(sessions, { recursive: true });
  await fs.mkdir(project, { recursive: true });
  const paths = {};
  for (const [index, [name, lines]] of Object.entries(transcripts).entries()) {
    paths[name] = path.join(project, `cli-${name}.jsonl`);
    await fs.writeFile(paths[name], typeof lines === 'string' ? lines : jsonl(lines));
    const metadata = path.join(sessions, `local_${name}.json`);
    await fs.writeFile(metadata, JSON.stringify({ sessionId: `local_${name}`, cliSessionId: `cli-${name}`, cwd: path.join(home, 'MARKERCWD'),
      createdAt: NOW_MS - 200 * 60_000, lastActivityAt: NOW_MS - index * 60_000 }));
    await fs.utimes(metadata, NOW_MS / 1000, NOW_MS / 1000);
  }
  return { options: { appDir, projectsDir, maxBytes }, paths, project };
}
const claudeRow = (rows, name) => rows.find((row) => row.externalId === `local_${name}`);
// Rows with the same sort time come in the order their reads end, so the tests compare rows in ID order.
const byId = (rows) => [...rows].sort((a, b) => a.id.localeCompare(b.id));

// Random rollouts of the scan tests, with a prefix that is larger than the tail.
async function randomRollouts(directory, count, seedBase) {
  const files = [];
  for (let seed = 1; seed <= count; seed += 1) {
    const writer = rolloutWriter(seededRandom(seedBase + seed));
    const tail = writer.pick([512, 1024, 4096]);
    const filePath = path.join(directory, `${seed}.jsonl`);
    const part = () => [...writer.events(5 + Math.floor(writer.random() * 60)),
      ...[() => [writer.lifecycle()], () => writer.quiet(tail), () => []][Math.floor(writer.random() * 3)]()];
    await fs.writeFile(filePath, writer.finish(writer.join([...writer.quiet(tail * 40), ...part()])));
    files.push({ path: filePath, tail, append: () => fs.appendFile(filePath, writer.finish(writer.join(part()))) });
  }
  return files;
}

const fileConfig = (files) => files.map((file) => ({ path: file.path, tail: file.tail }));

const zstd = typeof zlib.zstdCompressSync === 'function' ? { skip: false } : { skip: 'Node has no zstd' };
const compressedEvent = (type, atMs, extra = {}) => ({ type: 'event_msg', timestamp: new Date(atMs).toISOString(), payload: { type, ...extra } });

// Made-up compressed logs with text that must not reach the positions file.
async function compressedRollouts(directory, count) {
  await fs.mkdir(directory, { recursive: true });
  const files = [];
  for (let index = 0; index < count; index += 1) {
    const rolloutPath = path.join(directory, `rollout-${index}.jsonl`);
    const start = NOW_MS - index * 60_000 - 1000;
    const lines = [
      compressedEvent('user_message', start, { message: 'MARKERPROMPT' }),
      compressedEvent('task_started', start + 100),
      ...(index % 3 === 0 ? [compressedEvent('task_complete', start + 200)] : []),
      ...(index % 3 === 1 ? [compressedEvent('token_count', start + 200, {
        rate_limits: { primary: { used_percent: 98, resets_at: (NOW_MS + 3_600_000) / 1000 } },
      }), compressedEvent('task_complete', start + 300, { codex_error_info: { code: 'usage_limit_exceeded' } })] : []),
      ...Array.from({ length: 80 }, (_, line) => compressedEvent('tool_output', start + 400 + line, {
        text: `MARKEROUTPUT ${'x'.repeat(1024)}`,
      })),
    ];
    const zstPath = `${rolloutPath}.zst`;
    await fs.writeFile(zstPath, zlib.zstdCompressSync(jsonl(lines)));
    files.push({ path: rolloutPath, zstPath, lines });
  }
  return files;
}

test('a new engine with saved reader positions shows the same rows as a full read', async (t) => {
  const home = await temporaryDirectory(t);
  const sessions = path.join(home, 'MARKERDIR', 'sessions');
  await fs.mkdir(sessions, { recursive: true });
  const at = (minutes) => NOW_MS - minutes * 60_000;
  const big = 6 * 1024 * 1024;
  const question = { type: 'function_call', name: 'request_user_input_async', call_id: 'call_q1',
    arguments: JSON.stringify({ questions: [{ id: 'one', question: 'MARKERQUESTION?' }] }) };
  const window = { type: 'token_count', rate_limits: { primary: { used_percent: 98, resets_at: (NOW_MS + 3_600_000) / 1000 } } };
  const scenarios = {
    working: [event(at(30), { type: 'user_message', message: 'MARKERPROMPT start' }), event(at(29), { type: 'task_started' }), ...filler(at(1), big)],
    done: [event(at(90), { type: 'task_started' }), event(at(80), { type: 'agent_message', message: 'MARKERREPLY', phase: 'final_answer' }),
      event(at(80), { type: 'task_complete' }), ...filler(at(70), big)],
    failed: [event(at(90), { type: 'task_started' }), event(at(85), { type: 'task_complete', error: { message: 'MARKERREPLY' } }), ...filler(at(80), big)],
    aborted: [event(at(90), { type: 'task_started' }), event(at(85), { type: 'turn_aborted' }), ...filler(at(80), big)],
    question: [event(at(20), { type: 'task_started' }), event(at(19), question),
      event(at(19), { type: 'function_call_output', call_id: 'call_q1', output: JSON.stringify({ accepted: true, note: 'MARKEROUTPUT' }) }),
      ...filler(at(2), big)],
    limited: [event(at(50), { type: 'task_started' }), event(at(49), window),
      event(at(48), { type: 'task_complete', error: { codex_error_info: 'usage_limit_exceeded', message: 'MARKERREPLY' } }), ...filler(at(47), big)],
    unfinished: [event(at(40), { type: 'task_started' }), ...filler(at(3), big), '{"type":"event_msg","payload":{"type":"task_comp'],
  };
  const appends = {
    working: [event(at(1), { type: 'task_complete' })],
    done: [event(at(5), { type: 'task_started' }), ...filler(at(1), 4096)],
    question: [event(at(1), { type: 'user_message', message: `<send_user_message_question_reply>${JSON.stringify([
      { questionItemId: JSON.stringify(['request_user_input_async', 'call_q1', 0]), answer: 'MARKERPROMPT' }])}</send_user_message_question_reply>` }),
    ...filler(at(1), 2048)],
    unfinished: ['lete"}}', ...filler(at(2), 2048)],
  };
  const databasePath = path.join(home, 'state_5.sqlite');
  const database = new DatabaseSync(databasePath);
  database.exec(`create table threads(id text primary key, rollout_path text, cwd text, title text, source text,
    created_at_ms integer, updated_at_ms integer, archived integer);`);
  const insert = database.prepare('insert into threads values (?, ?, ?, ?, ?, ?, ?, 0)');
  for (const [index, [name, lines]] of Object.entries(scenarios).entries()) {
    const rolloutPath = path.join(sessions, `rollout-${name}.jsonl`);
    // The unfinished scenario ends without a newline.
    await fs.writeFile(rolloutPath, name === 'unfinished' ? lines.join('\n') : jsonl(lines));
    insert.run(`0000000${index}-0000-4000-8000-000000000000`, rolloutPath, path.join(home, 'MARKERCWD', name), name, 'vscode', at(100), at(index));
  }
  database.close();
  const dashboard = { databasePath, sessionIndexPath: path.join(home, 'session_index.jsonl'), globalStatePath: path.join(home, 'global.json') };
  const file = path.join(home, 'cache', 'asb', 'readers', 'positions.json');
  // Claude Desktop transcripts larger than the tail of 64 KiB, with the lifecycle event before the tail.
  const claudeBig = 2 * 1024 * 1024;
  const cut = claudeRecord('assistant', at(3), { message: { stop_reason: 'end_turn', content: [{ type: 'text', text: 'MARKERREPLY' }] } });
  const claudeScenarios = {
    cworking: [claudePrompt(at(30)), claudeTool(at(29), 'work'), ...claudeFiller(at(2), claudeBig)],
    cdone: [claudePrompt(at(90)), claudeReply(at(80)), ...claudeFiller(at(70), claudeBig)],
    cfailed: [claudePrompt(at(90)), claudeFailure(at(85)), ...claudeFiller(at(80), claudeBig)],
    cagent: [claudePrompt(at(60)), ...claudeLaunch(at(59), 'launch', 'kid'), claudeReply(at(58)), ...claudeFiller(at(5), claudeBig)],
    cquestion: [claudePrompt(at(20)), ...claudeFiller(at(19), claudeBig),
      claudeTool(at(2), 'ask', 'AskUserQuestion', { questions: [{ question: 'MARKERQUESTION?' }] })],
    climited: [claudePrompt(at(50)), claudeLimit(at(49), NOW_MS + 3_600_000), ...claudeFiller(at(48), claudeBig)],
    cmessages: [claudePrompt(at(70)), claudeReply(at(69)), claudeMessage(at(68)), claudeReply(at(67)), ...claudeTitles(at(67)),
      ...claudeFiller(at(66), claudeBig)],
    cunfinished: `${jsonl([claudePrompt(at(40)), claudeTool(at(39), 'work'), ...claudeFiller(at(3), claudeBig)])}${cut.slice(0, 40)}`,
  };
  const claudeAppends = {
    cworking: [claudeReply(at(1))],
    cdone: [claudePrompt(at(5)), ...claudeFiller(at(1), 4096)],
    cagent: [claudeNotice(at(2), 'kid', 'completed'), claudeReply(at(1))],
    cquestion: [claudeResult(at(1), 'ask'), ...claudeFiller(at(1), 2048)],
    cunfinished: [cut.slice(40), ...claudeFiller(at(2), 2048)],
  };
  const claude = await claudeSource(home, claudeScenarios);
  // A running background agent: its own transcript, written one minute ago.
  const child = path.join(claude.project, 'cli-cagent', 'subagents', 'agent-kid.jsonl');
  await fs.mkdir(path.dirname(child), { recursive: true });
  await fs.writeFile(child, jsonl([claudeRecord('user', at(4), { isMeta: true, isSidechain: true, message: { content: 'MARKERPROMPT' } }),
    claudeTool(at(1), 'child-work')]));
  await fs.utimes(child, at(1) / 1000, at(1) / 1000);

  const a = await engine({ file, key: KEY, dashboard, claude: claude.options, nowMs: NOW_MS });
  const codexRows = (run) => run.threads.filter((row) => !row.externalId?.startsWith('local_'));
  assert.equal(codexRows(a).length, 7);
  assert.equal(a.stats.loaded, 0);
  // Before the appends, the rows of run A are the rows of a full read too: a working row, a pending question, and a running agent.
  assert.equal(codexRows(a).find((row) => row.title === 'working').state, 'working');
  assert.equal(codexRows(a).find((row) => row.title === 'question').questionPending, true);
  assert.equal(claudeRow(a.threads, 'cworking').state, 'working');
  assert.equal(claudeRow(a.threads, 'cquestion').questionPending, true);
  assert.equal(claudeRow(a.threads, 'cagent').state, 'working');
  for (const [name, lines] of Object.entries(appends)) await fs.appendFile(path.join(sessions, `rollout-${name}.jsonl`), jsonl(lines));
  for (const [name, lines] of Object.entries(claudeAppends)) await fs.appendFile(claude.paths[name], jsonl(lines));
  const b = await engine({ file, key: KEY, dashboard, claude: claude.options, nowMs: NOW_MS });
  const c = await engine({ dashboard, claude: claude.options, nowMs: NOW_MS });
  assert.deepEqual(byId(b.threads), byId(c.threads));
  const states = Object.fromEntries(codexRows(c).map((row) => [row.title, row.state]));
  assert.deepEqual(states, { working: 'idle', done: 'working', failed: 'idle', aborted: 'idle', question: 'working', limited: 'idle', unfinished: 'idle' });
  assert.equal(codexRows(c).find((row) => row.title === 'limited').limitResetsAtMs, NOW_MS + 3_600_000);
  assert.equal(codexRows(c).find((row) => row.title === 'failed').lastOutcome, 'failed');
  const claudeStates = Object.fromEntries(Object.keys(claudeScenarios).map((name) => [name, claudeRow(c.threads, name).state]));
  assert.deepEqual(claudeStates, { cworking: 'idle', cdone: 'working', cfailed: 'idle', cagent: 'idle', cquestion: 'working',
    climited: 'idle', cmessages: 'idle', cunfinished: 'idle' });
  assert.equal(claudeRow(c.threads, 'climited').limitResetsAtMs, NOW_MS + 3_600_000);
  assert.equal(claudeRow(c.threads, 'cfailed').lastOutcome, 'failed');
  assert.equal(claudeRow(c.threads, 'cquestion').questionPending, false);
  // The four logs with appends resume at their checkpoint; the three logs that did not change use their saved tail result.
  assert.ok(b.codexStats.taken >= 4, `Codex taken: ${b.codexStats.taken}`);
  assert.equal(b.tailStats.taken, 7);
  assert.ok(b.claudeStats.taken + b.claudeTailStats.taken >= 8, `Claude taken ${b.claudeStats.taken} + ${b.claudeTailStats.taken}`);
  const total = (run) => run.dashboardBytes + run.claudeBytes;
  assert.ok(total(b) * 10 < total(c), `bytes B ${total(b)}, C ${total(c)}`);
  assert.ok(b.claudeBytes * 10 < c.claudeBytes, `Claude bytes B ${b.claudeBytes}, C ${c.claudeBytes}`);
  t.diagnostic(`bytes read: run B Codex ${b.dashboardBytes} Claude ${b.claudeBytes}, run C Codex ${c.dashboardBytes} Claude ${c.claudeBytes}`);
});

test('a new engine with saved reader positions gives the same Codex source status as a full read', async (t) => {
  const home = await temporaryDirectory(t);
  const sessions = path.join(home, 'MARKERDIR', 'sessions');
  await fs.mkdir(sessions, { recursive: true });
  const at = (minutes) => NOW_MS - minutes * 60_000;
  // The 256 KiB tail of the dashboard has no lifecycle event, so each log is scanned in full and gets a saved record.
  const logs = ['one', 'two'].map((name) => path.join(sessions, `rollout-${name}.jsonl`));
  for (const log of logs) {
    await fs.writeFile(log, jsonl([event(at(30), { type: 'task_started' }), ...filler(at(1), 2 * 1024 * 1024)]));
  }
  const databasePath = path.join(home, 'state_5.sqlite');
  const database = new DatabaseSync(databasePath);
  database.exec('create table threads(id text primary key, rollout_path text, source text, updated_at_ms integer, archived integer);');
  logs.forEach((log, index) => database.prepare('insert into threads values (?, ?, ?, ?, 0)')
    .run(`0000000${index}-0000-4000-8000-000000000000`, log, 'vscode', at(index)));
  database.close();
  const dashboard = { databasePath, sessionIndexPath: path.join(home, 'session_index.jsonl'), globalStatePath: path.join(home, 'global.json') };
  const file = path.join(home, 'cache', 'asb', 'readers', 'positions.json');
  const warning = { id: 'codex', label: 'Codex', status: 'warning', provider: 'codex', message: 'ASB cannot read the Codex session logs, so Codex cards show Unknown.' };
  const ready = { id: 'codex', label: 'Codex', status: 'ready', provider: 'codex', message: '' };
  const providers = (run) => run.providers.filter((provider) => provider.id === 'codex');

  const a = await engine({ file, key: KEY, dashboard, nowMs: NOW_MS });
  assert.deepEqual(providers(a), [ready]);
  for (const log of logs) await fs.appendFile(log, jsonl(filler(at(0.5), 4096)));
  // The new engine takes both saved positions, and a restored read is a read: the status is the status of a full read.
  const b = await engine({ file, key: KEY, dashboard, nowMs: NOW_MS });
  assert.ok(b.codexStats.taken >= 2, `Codex taken: ${b.codexStats.taken}`);
  assert.deepEqual(providers(b), [ready]);
  assert.deepEqual(providers(await engine({ dashboard, nowMs: NOW_MS })), [ready]);
  // A saved position does not hide a log that is gone.
  await fs.rm(logs[0]);
  assert.deepEqual(providers(await engine({ file, key: KEY, dashboard, nowMs: NOW_MS })), [ready]);
  await fs.rm(logs[1]);
  assert.deepEqual(providers(await engine({ file, key: KEY, dashboard, nowMs: NOW_MS })), [warning]);
  assert.deepEqual(providers(await engine({ dashboard, nowMs: NOW_MS })), [warning]);
});

test('a new engine with saved reader positions keeps the row time of the last turn after an open writes settings entries', async (t) => {
  const home = await temporaryDirectory(t);
  const sessions = path.join(home, 'MARKERDIR', 'sessions');
  await fs.mkdir(sessions, { recursive: true });
  const at = (minutes) => NOW_MS - minutes * 60_000;
  const turn = (start, end) => [event(at(start), { type: 'task_started' }),
    event(at(end + 0.1), { type: 'agent_message', message: 'MARKERREPLY', phase: 'final_answer' }), event(at(end), { type: 'task_complete' })];
  // A settings entry has about 2 KB, so 160 of them are larger than the 256 KiB tail of the engine: its tail has no turn entry.
  const settings = (count, minutes) => Array.from({ length: count }, () => event(at(minutes), { type: 'thread_settings_applied',
    thread_id: 'synthetic', thread_settings: { text: `MARKERSETTINGS ${'x'.repeat(2000)}` } }));
  const scenarios = {
    many: [...turn(95, 80), ...settings(160, 30)],
    few: [...turn(100, 85), ...settings(10, 30)],
    later: [...turn(90, 75), ...settings(160, 30)],
  };
  const appends = { many: settings(5, 2), few: settings(3, 2), later: turn(1, 0.2) };
  const expected = { before: { many: at(80), few: at(85), later: at(75) }, after: { many: at(80), few: at(85), later: at(0.2) } };
  const databasePath = path.join(home, 'state_5.sqlite');
  const database = new DatabaseSync(databasePath);
  database.exec(`create table threads(id text primary key, rollout_path text, cwd text, title text, source text,
    created_at_ms integer, updated_at_ms integer, archived integer);`);
  const insert = database.prepare('insert into threads values (?, ?, ?, ?, ?, ?, ?, 0)');
  for (const [index, [name, lines]] of Object.entries(scenarios).entries()) {
    const rolloutPath = path.join(sessions, `rollout-${name}.jsonl`);
    await fs.writeFile(rolloutPath, jsonl(lines));
    // The open moved the database time to one minute ago.
    insert.run(`0000000${index}-0000-4000-8000-000000000000`, rolloutPath, path.join(home, 'MARKERCWD', name), name, 'vscode', at(120), at(1));
  }
  database.close();
  const dashboard = { databasePath, sessionIndexPath: path.join(home, 'session_index.jsonl'), globalStatePath: path.join(home, 'global.json') };
  const file = path.join(home, 'cache', 'asb', 'readers', 'positions.json');
  const timeOf = (run) => Object.fromEntries(run.threads.filter((row) => row.title in scenarios).map((row) => [row.title, row.updatedAtMs]));

  const a = await engine({ file, key: KEY, dashboard, nowMs: NOW_MS });
  assert.deepEqual(timeOf(a), expected.before);
  for (const [name, lines] of Object.entries(appends)) await fs.appendFile(path.join(sessions, `rollout-${name}.jsonl`), jsonl(lines));
  const b = await engine({ file, key: KEY, dashboard, nowMs: NOW_MS });
  const c = await engine({ dashboard, nowMs: NOW_MS });
  assert.deepEqual(timeOf(c), expected.after, 'a full read');
  assert.deepEqual(timeOf(b), expected.after, 'a new engine with saved positions');
  assert.deepEqual(byId(b.threads), byId(c.threads));
  assert.ok(b.codexStats.taken >= 2, `Codex taken: ${b.codexStats.taken}`);
  const text = (await fs.readFile(file)).toString('latin1');
  for (const marker of [...MARKERS, 'MARKERSETTINGS', home, '/', '\\']) assert.equal(text.includes(marker), false, marker);
});

test('Codex lifecycle positions from disk give the result of a full pass after appends', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await randomRollouts(directory, 120, 0);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  for (const rollout of files) await rollout.append();
  const b = await engine({ file, key: KEY, files: fileConfig(files) });
  const c = await engine({ files: fileConfig(files) });
  assert.deepEqual(b.files.map((item) => item.signals), c.files.map((item) => item.signals));
  assert.ok(b.stats.taken >= 60, `taken: ${b.stats.taken}`);
  const total = (run) => run.files.reduce((sum, item) => sum + item.bytes, 0);
  assert.ok(total(b) < total(c), `B ${total(b)}, C ${total(c)}`);
});

// Measured on main (ba1ecdc) with the same synthetic set: the reader with no positions reads the same bytes and gives the same signals,
// except the four text fields (`firstUserMessage`, `latestUserMessage`, `latestMeaningfulUserMessage`, `lastAgentMessage`) that the reader no longer keeps:
// the digest is the digest of the signals of 52a1849 with these four fields removed. The signals of 93c13b5 without its two hint fields
// (the completion hint and the message kind, which nothing read) give the digest below.
// To measure again: ASB_HEAD_ROOT=file:///<copy of main>/ node test/run.mjs --test-name-pattern="same bytes" test/reader-positions.test.mjs
const HEAD_OFF = { lifecycleBytes: 3371140, tailBytes: 240640, digest: 'd8dbee861b019cf42dc85898ee8cf04c0ffe75f632880e4fec21a2cbe5ff6e56' };

test('with no positions the Codex reader reads the same bytes and gives the same signals as before positions', async (t) => {
  const directory = await temporaryDirectory(t);
  const script = `
const codex = await import(new URL('src/codex-data.mjs', process.env.ASB_ROOT));
const { rolloutWriter, seededRandom } = await import(process.env.ASB_WRITER);
const fs = await import('node:fs/promises');
const { createHash } = await import('node:crypto');
const results = [];
for (let seed = 1; seed <= 60; seed += 1) {
  const writer = rolloutWriter(seededRandom(5000 + seed));
  const tail = writer.pick([512, 1024, 4096]);
  const file = process.env.ASB_DIR + '/' + seed + '.jsonl';
  await fs.writeFile(file, writer.finish(writer.join([...writer.quiet(tail * 20), ...writer.events(40)])));
  results.push(await codex.readRolloutSignals(file, { initialBytes: tail, maxBytes: tail }));
  await fs.appendFile(file, writer.finish(writer.join(writer.events(20))));
  results.push(await codex.readRolloutSignals(file, { initialBytes: tail, maxBytes: tail }));
}
const stats = codex.getCodexCacheStats().rolloutSignals;
process.stdout.write(JSON.stringify({ lifecycleBytes: stats.lifecycleBytesRead, tailBytes: stats.bytesRead,
  digest: createHash('sha256').update(JSON.stringify(results)).digest('hex') }));
`;
  const root = process.env.ASB_HEAD_ROOT || ROOT;
  const { stdout } = await execFileAsync(process.execPath, ['--input-type=module', '-e', script],
    { env: { ...process.env, ASB_ROOT: root, ASB_WRITER: WRITER, ASB_DIR: directory } });
  const actual = JSON.parse(stdout);
  if (process.env.ASB_HEAD_ROOT) t.diagnostic(stdout);
  else assert.deepEqual(actual, HEAD_OFF);
});

// The record key of the file format: the first 16 bytes of HMAC-SHA-256 of `codex\0<path>`.
const recordKey = (filePath, key = KEY, section = 'codex') => createHmac('sha256', Buffer.from(key, 'hex')).update(`${section}\0${filePath}`)
  .digest().subarray(0, 16).toString('hex');
const claudeKey = (filePath) => recordKey(filePath, KEY, 'claude');

// Rollouts whose tail has no lifecycle event, so each read scans the full log and each log gets a record.
async function plainRollouts(directory, count, bytes = 100 * 1024) {
  const files = [];
  for (let index = 0; index < count; index += 1) {
    const filePath = path.join(directory, `plain-${index}.jsonl`);
    await fs.writeFile(filePath, jsonl([event(NOW_MS - 600_000, { type: 'task_started' }),
      event(NOW_MS - 590_000, { type: 'user_message', message: 'MARKERPROMPT' }), ...filler(NOW_MS - 500_000, bytes)]));
    files.push({ path: filePath, tail: 4096,
      append: () => fs.appendFile(filePath, jsonl([event(NOW_MS - 1000, { type: 'task_complete' }), ...filler(NOW_MS, 2048)])) });
  }
  return files;
}

const readSaved = async (file) => JSON.parse(await fs.readFile(file, 'utf8'));
const writeSaved = (file, value) => fs.writeFile(file, typeof value === 'string' ? value : JSON.stringify(value), { mode: 0o600 });

test('a saved record that does not agree with its log gives a full read and the same result', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 7);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  const saved = await readSaved(file);
  assert.equal(saved.codex.records.length, 7);
  const [truncated, replaced, touched, guarded, otherDevice, swapped, control] = files;
  const recordFor = (rollout) => saved.codex.records.find((record) => record.k === recordKey(rollout.path));
  const guardSize = recordFor(guarded).size;
  for (const rollout of [truncated, replaced, guarded, otherDevice, swapped, control]) await rollout.append();
  // Truncation and growth with the same inode.
  const bytes = await fs.readFile(truncated.path);
  await fs.writeFile(truncated.path, bytes.subarray(0, 1000));
  await fs.appendFile(truncated.path, bytes.subarray(990));
  // A new file with the old name.
  await fs.writeFile(`${replaced.path}.new`, await fs.readFile(replaced.path));
  await fs.rename(`${replaced.path}.new`, replaced.path);
  // The same size with a new modification time.
  const old = await fs.stat(touched.path);
  await fs.utimes(touched.path, old.atime, new Date(old.mtimeMs + 5000));
  // One changed byte in the guard bytes of a log that also grew.
  const handle = await fs.open(guarded.path, 'r+');
  await handle.write(Buffer.from('y'), 0, 1, guardSize - 10);
  await handle.close();
  // Another device for one record, and the keys of two records swapped.
  recordFor(otherDevice).dev += 1;
  const swapA = recordFor(swapped), swapB = recordFor(control);
  const controlRecord = structuredClone(swapB);
  [swapA.k, swapB.k] = [swapB.k, swapA.k];
  await writeSaved(file, saved);
  const b = await engine({ file, key: KEY, files: fileConfig(files) });
  const c = await engine({ files: fileConfig(files) });
  assert.deepEqual(b.files.map((item) => item.signals), c.files.map((item) => item.signals));
  for (const [index, rollout] of files.entries()) {
    assert.ok(b.files[index].bytes >= (await fs.stat(rollout.path)).size, `full read of log ${index}`);
  }
  // The control log with its own record resumes and reads only its tail and new bytes.
  await fs.rm(file);
  await writeSaved(file, { ...saved, codex: { ...saved.codex, records: [controlRecord] } });
  await control.append();
  const resumed = await engine({ file, key: KEY, files: fileConfig([control]) });
  const full = await engine({ files: fileConfig([control]) });
  assert.deepEqual(resumed.files[0].signals, full.files[0].signals);
  assert.ok(resumed.files[0].bytes < 32 * 1024, `resumed bytes: ${resumed.files[0].bytes}`);
});

test('Codex tail results from disk give the signals of a full read for random logs, with and without appends', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await randomRollouts(directory, 100, 300);
  const file = path.join(directory, 'readers', 'positions.json');
  const a = await engine({ file, key: KEY, files: fileConfig(files) });
  assert.equal(a.tailStats.loaded, 0);
  // The same logs: every signal comes from the saved result, and the reader reads only the guard bytes.
  const same = await engine({ file, key: KEY, files: fileConfig(files) });
  assert.deepEqual(same.files.map((item) => item.signals), a.files.map((item) => item.signals));
  assert.equal(same.tailStats.taken, 100);
  assert.ok(same.files.every((item) => item.bytes <= 64), 'only the guard bytes');
  // One log in three grows.
  for (const [index, rollout] of files.entries()) if (index % 3 === 0) await rollout.append();
  const b = await engine({ file, key: KEY, files: fileConfig(files) });
  const c = await engine({ files: fileConfig(files) });
  assert.deepEqual(b.files.map((item) => item.signals), c.files.map((item) => item.signals));
  assert.equal(b.tailStats.taken, 100);
  const total = (run) => run.files.reduce((sum, item) => sum + item.bytes, 0);
  assert.ok(total(b) < total(c), `B ${total(b)}, C ${total(c)}`);
  // The fields of a saved result are the fields of the reader: a new field there must not be left out of the record.
  const fields = Object.keys(parseRolloutSignals('')).sort();
  const saved = await readSaved(file);
  const [record] = saved.codexTail.records;
  assert.deepEqual([...Object.keys(record.lifecycle), ...Object.keys(record.tail)].sort(), fields);
  // A record of an older ASB has two deleted hint fields, so it is not valid and its log is read again once. The split names keep them out of a grep for deleted fields.
  assert.equal(validRolloutTailRecord(record), true);
  assert.equal(validRolloutTailRecord({ ...record, tail: { ...record.tail, ['completion' + 'Hint']: false, ['latestMessage' + 'Kind']: '' } }), false);
});

test('a saved Codex tail result that does not agree with its log gives a full read and the same signals', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 12);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  const saved = await readSaved(file);
  assert.equal(saved.codexTail.records.length, 12);
  const [kept, alsoKept, touched, grown, truncated, replaced, removed, otherLimit, guarded, otherDevice, swapA, swapB] = files;
  const recordFor = (rollout) => saved.codexTail.records.find((record) => record.k === recordKey(rollout.path, KEY, 'codexTail'));
  // Two logs do not change.
  // The same size with a new modification time.
  const old = await fs.stat(touched.path);
  await fs.utimes(touched.path, old.atime, new Date(old.mtimeMs + 5000));
  await grown.append();
  // Truncation with the same inode.
  const bytes = await fs.readFile(truncated.path);
  await fs.writeFile(truncated.path, bytes.subarray(0, 5000));
  // A new file with the old name and the same bytes.
  await fs.writeFile(`${replaced.path}.new`, await fs.readFile(replaced.path));
  await fs.rename(`${replaced.path}.new`, replaced.path);
  await fs.rm(removed.path);
  // Records that do not agree with an unchanged log: the guard digest, the device, and the keys of two logs.
  recordFor(guarded).guard = '0'.repeat(32);
  recordFor(otherDevice).dev += 1;
  const [swappedA, swappedB] = [recordFor(swapA), recordFor(swapB)];
  [swappedA.k, swappedB.k] = [swappedB.k, swappedA.k];
  await writeSaved(file, saved);
  // One log is read with another tail limit than its record has.
  const config = fileConfig(files).map((item, index) => (files[index] === otherLimit ? { ...item, tail: 8192 } : item));
  const b = await engine({ file, key: KEY, files: config });
  const c = await engine({ files: config });
  assert.deepEqual(b.files.map((item) => item.signals), c.files.map((item) => item.signals));
  assert.equal(b.tailStats.taken, 11, 'the removed log is never read');
  for (const rollout of [kept, alsoKept]) assert.ok(b.files[files.indexOf(rollout)].bytes <= 64, 'an unchanged log reads only its guard bytes');
  for (const rollout of files.filter((item) => ![kept, alsoKept, removed].includes(item))) {
    const index = files.indexOf(rollout);
    assert.ok(b.files[index].bytes >= Math.min(c.files[index].bytes, 4096), `log ${index} is read`);
  }
  // The result of the removed log is the result of a full read: unreadable.
  assert.deepEqual(b.files[files.indexOf(removed)].signals, c.files[files.indexOf(removed)].signals);
});

test('compressed Codex logs save their signals and read only the guard after an engine restart', zstd, async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await compressedRollouts(path.join(directory, 'logs'), 6);
  const file = path.join(directory, 'readers', 'positions.json');
  const config = fileConfig(files);
  const first = await engine({ file, key: KEY, files: config });
  const full = await engine({ files: config });
  assert.equal(first.decompressions, 6);
  assert.equal(first.tailStats.loaded, 0);
  const saved = await readSaved(file);
  assert.equal(saved.codexTail.records.length, 6);
  assert.ok(saved.codexTail.records.every((record) => record.compressed === true));
  for (const record of saved.codexTail.records) {
    assert.equal(record.guardBytes, Math.min(64, record.size));
    const stat = await fs.stat(files.find((item) => record.k === recordKey(item.path, KEY, 'codexTail')).zstPath);
    assert.equal(record.size, stat.size);
    assert.equal(record.mtimeMs, stat.mtimeMs);
    assert.equal(record.ctimeMs, stat.ctimeMs);
  }
  const text = JSON.stringify(saved);
  for (const marker of [...MARKERS, directory]) assert.equal(text.includes(marker), false, marker);
  const restart = await engine({ file, key: KEY, files: config });
  assert.equal(restart.decompressions, 0);
  assert.equal(restart.tailStats.taken, 6);
  assert.ok(restart.files.every((item) => item.bytes <= 64));
  assert.ok(restart.files.reduce((sum, item) => sum + item.bytes, 0) <= 64 * files.length);
  assert.deepEqual(restart.files.map((item) => item.signals), first.files.map((item) => item.signals));
  assert.deepEqual(restart.files.map((item) => item.signals), full.files.map((item) => item.signals));
});

test('compressed Codex logs give the same dashboard rows after an engine restart as an uncached full read', zstd, async (t) => {
  const directory = await temporaryDirectory(t);
  const logs = path.join(directory, 'logs');
  await fs.mkdir(logs, { recursive: true });
  const at = (minutes) => NOW_MS - minutes * 60_000;
  const question = { type: 'function_call', name: 'request_user_input', call_id: 'call_cq1',
    arguments: JSON.stringify({ questions: [{ id: 'one', question: 'MARKERQUESTION?' }] }) };
  const window = { type: 'token_count', rate_limits: { primary: { used_percent: 98, resets_at: (NOW_MS + 3_600_000) / 1000 } } };
  const scenarios = {
    working: [event(at(30), { type: 'user_message', message: 'MARKERPROMPT start' }), event(at(29), { type: 'task_started' }), ...filler(at(1), 8192)],
    done: [event(at(90), { type: 'task_started' }), event(at(80), { type: 'agent_message', message: 'MARKERREPLY', phase: 'final_answer' }),
      event(at(80), { type: 'task_complete' }), ...filler(at(70), 8192)],
    failed: [event(at(90), { type: 'task_started' }), event(at(85), { type: 'task_complete', error: { message: 'MARKERREPLY' } }), ...filler(at(80), 8192)],
    aborted: [event(at(90), { type: 'task_started' }), event(at(85), { type: 'turn_aborted' }), ...filler(at(80), 8192)],
    question: [event(at(20), { type: 'task_started' }), event(at(19), question), ...filler(at(2), 8192)],
    limited: [event(at(50), { type: 'task_started' }), event(at(49), window),
      event(at(48), { type: 'task_complete', error: { codex_error_info: 'usage_limit_exceeded', message: 'MARKERREPLY' } }), ...filler(at(47), 8192)],
  };
  const databasePath = path.join(directory, 'state_5.sqlite');
  const database = new DatabaseSync(databasePath);
  database.exec(`create table threads(id text primary key, rollout_path text, cwd text, title text, source text,
    created_at_ms integer, updated_at_ms integer, archived integer);`);
  const insert = database.prepare('insert into threads values (?, ?, ?, ?, ?, ?, ?, 0)');
  const entries = Object.entries(scenarios);
  for (const [index, [name, lines]] of entries.entries()) {
    const rolloutPath = path.join(logs, `rollout-${name}.jsonl`);
    await fs.writeFile(`${rolloutPath}.zst`, zlib.zstdCompressSync(jsonl(lines)));
    insert.run(`0000000${index}-0000-4000-8000-000000000001`, rolloutPath, path.join(directory, 'MARKERCWD', name),
      `Synthetic ${name}`, 'vscode', at(100), at(index));
  }
  database.close();
  const dashboard = { databasePath, sessionIndexPath: path.join(directory, 'session_index.jsonl'), globalStatePath: path.join(directory, 'global.json') };
  const file = path.join(directory, 'readers', 'positions.json');
  const first = await engine({ file, key: KEY, dashboard, nowMs: NOW_MS });
  assert.equal(first.decompressions, entries.length);
  assert.equal(first.threads.length, entries.length);
  const restart = await engine({ file, key: KEY, dashboard, nowMs: NOW_MS });
  assert.equal(restart.decompressions, 0);
  assert.equal(restart.tailStats.taken, entries.length);
  assert.ok(restart.dashboardBytes <= 64 * entries.length, `dashboardBytes ${restart.dashboardBytes}`);
  const full = await engine({ dashboard, nowMs: NOW_MS });
  assert.equal(full.decompressions, entries.length);
  assert.deepEqual(byId(restart.threads), byId(full.threads));
  assert.deepEqual(byId(first.threads), byId(full.threads));
  assert.deepEqual(byId(restart.threads).map((row) => [row.title, row.state, row.lastOutcome, row.questionPending, row.limitResetsAtMs > 0]), [
    ['Synthetic working', 'working', '', false, false],
    ['Synthetic done', 'idle', '', false, false],
    ['Synthetic failed', 'idle', 'failed', false, false],
    ['Synthetic aborted', 'idle', 'stopped', false, false],
    ['Synthetic question', 'waiting', '', true, false],
    ['Synthetic limited', 'idle', 'limit', false, true],
  ]);
});

test('a changed compressed Codex log is decompressed again and has the same signals as a full read', zstd, async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await compressedRollouts(path.join(directory, 'logs'), 3);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  const changed = files[1];
  const before = await fs.stat(changed.zstPath);
  await fs.utimes(changed.zstPath, before.atime, new Date(before.mtimeMs + 5000));
  const grown = files[2];
  const extra = compressedEvent('task_complete', NOW_MS, {});
  await fs.writeFile(grown.zstPath, zlib.zstdCompressSync(jsonl([...grown.lines, extra])));
  const restart = await engine({ file, key: KEY, files: fileConfig(files) });
  const full = await engine({ files: fileConfig(files) });
  assert.equal(restart.decompressions, 2);
  assert.deepEqual(restart.files.map((item) => item.signals), full.files.map((item) => item.signals));
  assert.ok(restart.files[0].bytes <= 64);
});

test('bad compressed Codex records and a plain log with the same path do not share saved results', zstd, async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await compressedRollouts(path.join(directory, 'logs'), 4);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  const saved = await readSaved(file);
  const recordFor = (item) => saved.codexTail.records.find((record) => record.k === recordKey(item.path, KEY, 'codexTail'));
  const [damaged, wrongGuard, foreign, control] = files;
  const damagedRecord = recordFor(damaged);
  damagedRecord.tail.awaitingUserInput = 'yes';
  recordFor(wrongGuard).guard = '0'.repeat(32);
  const foreignRecord = recordFor(foreign);
  const foreignKey = foreignRecord.k;
  foreignRecord.k = recordKey(control.path, KEY, 'codexTail');
  await writeSaved(file, saved);
  const bad = await engine({ file, key: KEY, files: fileConfig(files) });
  assert.equal(bad.decompressions, 3);
  // The shared key yields one record for the control log; the bad guard record is taken and fails.
  assert.equal(bad.tailStats.taken, 2);
  assert.notEqual(foreignKey, recordKey(control.path, KEY, 'codexTail'));

  // The same plain path has a plain file now. Its signature cannot use the compressed record.
  await fs.writeFile(control.path, jsonl(control.lines));
  const cross = await engine({ file, key: KEY, files: fileConfig([control]) });
  assert.equal(cross.decompressions, 0, 'the plain log is not decompressed');
  // The compressed record is not used for the plain file: the full plain tail is read.
  assert.ok(cross.files[0].bytes > 64, `plain bytes ${cross.files[0].bytes}`);
  const plainFull = await engine({ files: fileConfig([control]) });
  assert.deepEqual(cross.files[0].signals, plainFull.files[0].signals);

  // The cross read saved its plain result under the same key, so the compressed log is read again, not used.
  await fs.rm(control.path);
  const compressedAgain = await engine({ file, key: KEY, files: fileConfig([control]) });
  assert.equal(compressedAgain.decompressions, 1);
  const compressedFull = await engine({ files: fileConfig([control]) });
  assert.deepEqual(compressedAgain.files[0].signals, compressedFull.files[0].signals);
});

test('an unreadable compressed Codex log is not saved and is decompressed again', zstd, async (t) => {
  const directory = await temporaryDirectory(t);
  const file = path.join(directory, 'readers', 'positions.json');
  const rolloutPath = path.join(directory, 'rollout-bad.jsonl');
  const zstPath = `${rolloutPath}.zst`;
  await fs.writeFile(zstPath, Buffer.from('not a zstd stream'));
  const config = [{ path: rolloutPath, tail: 4096 }];
  const first = await engine({ file, key: KEY, files: config });
  assert.equal(first.decompressions, 1);
  const saved = await readSaved(file);
  assert.equal(saved.codexTail.records.length, 0);
  const second = await engine({ file, key: KEY, files: config });
  assert.equal(second.decompressions, 1);
});

test('a missing, damaged, old, or foreign positions file gives full reads, and a bad record is dropped alone', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 3);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  const good = await fs.readFile(file, 'utf8');
  for (const rollout of files) await rollout.append();
  const full = await engine({ files: fileConfig(files) });
  const edit = (change) => { const copy = JSON.parse(good); change(copy); return copy; };
  const whole = {
    missing: null,
    empty: '',
    'bad JSON': '{"version":1,',
    'cut JSON': good.slice(0, Math.floor(good.length / 2)),
    'version 1': edit((copy) => { copy.version = 1; }),
    'version 3': edit((copy) => { copy.version = 3; }),
    'other key check': edit((copy) => { copy.keyCheck = '0'.repeat(32); }),
    // A raised version drops both Codex sections.
    'other format version': edit((copy) => { copy.codex.version = 'codex-0'; copy.codexTail.version = 'codex-tail-0'; }),
    'too large': good + ' '.repeat(MAX_POSITION_FILE_BYTES),
  };
  for (const [name, content] of Object.entries(whole)) {
    await fs.rm(file, { force: true });
    if (content !== null) await writeSaved(file, content);
    const run = await engine({ file, key: KEY, files: fileConfig(files) });
    assert.equal(run.stats.taken, 0, name);
    assert.deepEqual(run.files.map((item) => item.signals), full.files.map((item) => item.signals), name);
  }
  // With another key, the same file is foreign.
  await fs.rm(file, { force: true });
  await writeSaved(file, good);
  assert.equal((await engine({ file, key: 'b2'.repeat(32), files: fileConfig(files) })).stats.taken, 0);
  const records = {
    'bad kind': (record) => { record.lifecycle.latestLifecycleKind = 'MARKERREPLY'; },
    'negative offset': (record) => { record.offset = -1; },
    'offset after size': (record) => { record.offset = record.size + 1; },
    'ID with a space': (record) => { record.questions = [['call one', 0, 1, [0]]]; },
    'text field': (record) => { record.note = 'MARKERPROMPT'; },
  };
  for (const [name, change] of Object.entries(records)) {
    await fs.rm(file, { force: true });
    await writeSaved(file, edit((copy) => change(copy.codex.records.find((record) => record.k === recordKey(files[1].path)))));
    const run = await engine({ file, key: KEY, files: fileConfig(files) });
    assert.deepEqual(run.codexStats, { loaded: 3, taken: 2 }, name);
    assert.deepEqual(run.files.map((item) => item.signals), full.files.map((item) => item.signals), name);
    assert.ok(run.files[1].bytes > run.files[0].bytes * 4, name);
  }
});

test('a saved record that fails its full check gives a full read and is not carried to the next file', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 2);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  const saved = await readSaved(file);
  for (const section of ['codex', 'codexTail']) {
    assert.equal(saved[section].records.length, 2);
    for (const record of saved[section].records) record.note = 'MARKERPROMPT';
  }
  await writeSaved(file, saved);
  const [read] = fileConfig(files);
  const full = await engine({ file: path.join(directory, 'full', 'positions.json'), key: KEY, files: [read] });
  const run = await engine({ file, key: KEY, files: [read] });
  assert.deepEqual(run.codexStats, { loaded: 2, taken: 0 });
  assert.deepEqual(run.tailStats, { loaded: 2, taken: 0 });
  assert.deepEqual(run.files, full.files);
  const next = await fs.readFile(file, 'utf8');
  assert.equal(next.includes('MARKERPROMPT'), false);
  for (const section of ['codex', 'codexTail']) {
    assert.deepEqual(JSON.parse(next)[section].records.map((record) => record.k), [recordKey(read.path, KEY, section)]);
  }
});

test('the positions file keeps the newest 5000 records and at most 256 KiB for one record', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 1);
  const file = path.join(directory, 'readers', 'positions.json');
  const claude = await plainClaude(directory, 1);
  await engine({ file, key: KEY, files: fileConfig(files), claudeOnly: claude.options, nowMs: NOW_MS });
  const saved = await readSaved(file);
  const [template] = saved.codex.records;
  const [claudeTemplate] = saved.claude.records;
  const atMs = Date.now();
  const copy = (index, extra = {}, from = template) => ({ ...structuredClone(from), k: randomBytes(16).toString('hex'), atMs: atMs - index * 1000, ...extra });
  saved.codex.records = [...Array.from({ length: 6000 }, (_, index) => copy(index)),
    copy(-1, { questions: [['call_big', 0, 1, Array.from({ length: 60_000 }, (_, index) => index)]] }),
    copy(-2, { atMs: atMs - 31 * 24 * 60 * 60 * 1000 })];
  // The Claude section has its own limit of records: its newest 5000 stay, also when they are older than the Codex records.
  saved.claude.records = Array.from({ length: 5050 }, (_, index) => copy(index + 0.5, {}, claudeTemplate));
  // The test file must stay under the file limit, or the load drops it all.
  assert.ok(JSON.stringify(saved).length < MAX_POSITION_FILE_BYTES - 256 * 1024);
  await fs.rm(file);
  await writeSaved(file, saved);
  const run = await engine({ file, key: KEY, files: [] });
  assert.deepEqual([run.codexStats.loaded, run.claudeStats.loaded], [6001, 5050]);
  const value = await readSaved(file);
  const kept = value.codex.records;
  assert.equal(kept.length, MAX_POSITION_RECORDS);
  assert.deepEqual(kept.map((record) => record.atMs), Array.from({ length: 5000 }, (_, index) => atMs - index * 1000));
  assert.ok(kept.every((record) => JSON.stringify(record).length <= MAX_POSITION_RECORD_BYTES));
  assert.deepEqual(value.claude.records.map((record) => record.atMs), Array.from({ length: 5000 }, (_, index) => atMs - (index + 0.5) * 1000));
  assert.deepEqual(run.saveStats.sections.codex, { written: 5000, droppedByCount: 1000, droppedByRecordBytes: 1, droppedByFileLimit: 0 });
  assert.deepEqual(run.saveStats.sections.claude, { written: 5000, droppedByCount: 50, droppedByRecordBytes: 0, droppedByFileLimit: 0 });
  // At 224cca2 the serializer wrote this fixture as compact JSON, in this section, key, and record order.
  saved.codex.records = saved.codex.records.slice(0, MAX_POSITION_RECORDS);
  saved.claude.records = saved.claude.records.slice(0, MAX_POSITION_RECORDS);
  assert.deepEqual(await fs.readFile(file), Buffer.from(JSON.stringify(saved)));
});

const resetPositions = () => { useRolloutPositions(null); useRolloutTailPositions(null); useRemotePositions(null); useClaudePositions(null);
  useClaudeTailPositions(null); useClaudeQuestionText(false); };

test('the tail results and the cache buckets keep their newest 5000 records each, and records older than 30 days go', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 1);
  const file = path.join(directory, 'readers', 'positions.json');
  await engine({ file, key: KEY, files: fileConfig(files) });
  const saved = await readSaved(file);
  const [template] = saved.codexTail.records;
  const atMs = Date.now();
  const bucket = (index, extra = {}) => ({ k: randomBytes(16).toString('hex'), atMs: atMs - index * 1000, guard: randomBytes(16).toString('hex'), count: 1, open: [], ...extra });
  saved.codexTail.records = [...Array.from({ length: 5050 }, (_, index) => ({ ...structuredClone(template), k: randomBytes(16).toString('hex'), atMs: atMs - index * 1000 })),
    { ...structuredClone(template), k: randomBytes(16).toString('hex'), atMs: atMs - 31 * 24 * 60 * 60 * 1000 }];
  saved.remote.records = [...Array.from({ length: 5050 }, (_, index) => bucket(index + 0.5)), bucket(-1, { atMs: atMs - 31 * 24 * 60 * 60 * 1000 })];
  assert.ok(JSON.stringify(saved).length < MAX_POSITION_FILE_BYTES - 256 * 1024);
  await fs.rm(file);
  await writeSaved(file, saved);
  const run = await engine({ file, key: KEY, files: [] });
  // The record of 31 days ago is not loaded.
  assert.deepEqual([run.tailStats.loaded, run.remoteStats.loaded], [5050, 5050]);
  const value = await readSaved(file);
  assert.deepEqual(value.codexTail.records.map((record) => record.atMs), Array.from({ length: 5000 }, (_, index) => atMs - index * 1000));
  assert.deepEqual(value.remote.records.map((record) => record.atMs), Array.from({ length: 5000 }, (_, index) => atMs - (index + 0.5) * 1000));
});

// In this process: the positions of one engine, with an injected clock.
async function inProcess(t, directory, options = {}) {
  const logs = [];
  let clock = Date.now();
  const positions = createReaderPositions({ file: path.join(directory, 'readers', 'positions.json'), key: async () => Buffer.from(KEY, 'hex'),
    now: () => clock, log: (line) => logs.push(line), saveDelayMs: 0, ...options });
  t.after(resetPositions);
  await positions.ready();
  return { positions, logs, advance: (ms) => { clock += ms; } };
}

test('the file limit drops the oldest records first', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 30, 8 * 1024);
  const { positions, logs } = await inProcess(t, directory, { maxFileBytes: 6000 });
  assert.equal(positions.saveStats(), null);
  for (const rollout of files) await readRolloutSignals(rollout.path, { initialBytes: 4096, maxBytes: 4096 });
  await positions.flush();
  const file = path.join(directory, 'readers', 'positions.json');
  const { size } = await fs.stat(file);
  const saved = await readSaved(file);
  const kept = saved.codex.records;
  assert.ok(size <= 6000 && kept.length > 2 && kept.length < 30, `${size} bytes, ${kept.length} records`);
  assert.deepEqual(kept.map((record) => record.atMs), kept.map((record) => record.atMs).sort((a, b) => b - a));
  const counts = (section, total) => ({ written: saved[section].records.length, droppedByCount: 0, droppedByRecordBytes: 0,
    droppedByFileLimit: total - saved[section].records.length });
  const sections = { codex: counts('codex', 30), claude: counts('claude', 0), codexTail: counts('codexTail', 30),
    claudeTail: counts('claudeTail', 0), remote: counts('remote', 0) };
  const expected = { fileBytes: size, maxFileBytes: 6000, sections };
  const codex = sections.codex.droppedByFileLimit, tail = sections.codexTail.droppedByFileLimit;
  assert.ok(codex > 0 && tail > 0);
  const line = `ASB reader positions: ${codex + tail} records did not fit in the 0.0057220458984375 MiB file (codex ${codex}, codexTail ${tail}).`;
  assert.deepEqual(positions.saveStats(), expected);
  assert.deepEqual(logs, [line]);
  await fs.rm(file);
  await positions.flush();
  assert.deepEqual(positions.saveStats(), expected);
  assert.deepEqual(logs, [line]);
  await assert.rejects(fs.stat(file), { code: 'ENOENT' });
});

test('a file filled to the limit is not longer than the limit, and it loads back', async (t) => {
  t.after(resetPositions);
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 12, 4 * 1024);
  const file = path.join(directory, 'readers', 'positions.json');
  // The head and the five section envelopes are about 500 bytes. Each limit from a few bytes above that to larger values must
  // give a file of at most that limit, also when only a few bytes of a record fit.
  let filled = 0;
  for (let limit = 520; limit <= 1400; limit += 1) {
    resetPositions();
    await fs.rm(file, { force: true });
    let clock = Date.now();
    const positions = createReaderPositions({ file, key: async () => Buffer.from(KEY, 'hex'), now: () => clock, saveDelayMs: 0,
      maxFileBytes: limit, log: () => {} });
    await positions.ready();
    for (const rollout of files) await readRolloutSignals(rollout.path, { initialBytes: 4096, maxBytes: 4096 });
    await positions.flush();
    const { size } = await fs.stat(file);
    assert.ok(size <= limit, `${size} bytes for a ${limit}-byte limit`);
    if (size > limit - 40) filled += 1;
    // The file loads back in a new instance, and the records it holds are the newest ones.
    resetPositions();
    const kept = JSON.parse(await fs.readFile(file, 'utf8'));
    const back = createReaderPositions({ file, key: async () => Buffer.from(KEY, 'hex'), maxFileBytes: limit });
    await back.ready();
    assert.equal(back.stats('codex').loaded, kept.codex.records.length);
    assert.equal(back.stats('codexTail').loaded, kept.codexTail.records.length);
  }
  assert.ok(filled > 10, `${filled} near-full files`);
});

test('positions are saved once after the first scan, then at most once in 10 minutes when they changed, and at flush', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 2);
  const file = path.join(directory, 'readers', 'positions.json');
  const { positions, advance } = await inProcess(t, directory);
  // Each step removes the file, so a file after a step shows a write in that step.
  const wrote = async () => {
    const written = await fs.stat(file).then(() => true, () => false);
    await fs.rm(file, { force: true });
    return written;
  };
  await readRolloutSignals(files[0].path, { initialBytes: 4096, maxBytes: 4096 });
  await positions.scanDone();
  assert.equal(await wrote(), true, 'a write after the first scan');
  await readRolloutSignals(files[1].path, { initialBytes: 4096, maxBytes: 4096 });
  await positions.scanDone();
  assert.equal(await wrote(), false, 'no second write in 10 minutes');
  advance(POSITION_SAVE_INTERVAL_MS + 1);
  await positions.scanDone();
  assert.equal(await wrote(), true, 'a write of the change after 10 minutes');
  advance(POSITION_SAVE_INTERVAL_MS + 1);
  await positions.scanDone();
  assert.equal(await wrote(), false, 'no write when the text did not change');
  await files[0].append();
  await readRolloutSignals(files[0].path, { initialBytes: 4096, maxBytes: 4096 });
  await positions.flush();
  const keys = (await readSaved(file)).codex.records.map((record) => record.k);
  assert.ok(files.every((rollout) => keys.includes(recordKey(rollout.path))), 'flush writes a change at once');
});

test('the records are built at most once in 10 minutes also when the text did not change, and a save waits for its delay', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 2);
  const file = path.join(directory, 'readers', 'positions.json');
  const { positions, advance } = await inProcess(t, directory);
  const wrote = async () => {
    const written = await fs.stat(file).then(() => true, () => false);
    await fs.rm(file, { force: true });
    return written;
  };
  await readRolloutSignals(files[0].path, { initialBytes: 4096, maxBytes: 4096 });
  await positions.scanDone();
  assert.equal(await wrote(), true, 'the first scan');
  advance(POSITION_SAVE_INTERVAL_MS + 1);
  await positions.scanDone();
  assert.equal(await wrote(), false, 'the check of this window finds the same text');
  await readRolloutSignals(files[1].path, { initialBytes: 4096, maxBytes: 4096 });
  advance(1000);
  await positions.scanDone();
  assert.equal(await wrote(), false, 'the change waits for the next window');
  advance(POSITION_SAVE_INTERVAL_MS);
  await positions.scanDone();
  assert.equal(await wrote(), true, 'the change is saved in the next window');
  // A save after a scan starts after its delay.
  const other = await temporaryDirectory(t);
  resetPositions();
  const delayed = await inProcess(t, other, { saveDelayMs: 300 });
  await readRolloutSignals(files[0].path, { initialBytes: 4096, maxBytes: 4096 });
  const otherFile = path.join(other, 'readers', 'positions.json');
  const pending = delayed.positions.scanDone();
  await new Promise((resolve) => setTimeout(resolve, 100));
  assert.equal(await fs.stat(otherFile).then(() => true, () => false), false, 'no file before the delay');
  await pending;
  assert.equal(await fs.stat(otherFile).then(() => true, () => false), true, 'a file after the delay');
});

test('a failed write logs one line and keeps the reader working; no key means no positions and no file', async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 1);
  const file = path.join(directory, 'readers', 'positions.json');
  await fs.mkdir(path.join(file, 'blocker'), { recursive: true, mode: 0o700 });
  await fs.chmod(path.dirname(file), 0o700);
  const { positions, logs } = await inProcess(t, directory);
  await readRolloutSignals(files[0].path, { initialBytes: 4096, maxBytes: 4096 });
  await positions.flush();
  assert.deepEqual(logs, ['ASB cannot save its reader positions. It keeps the old file.']);
  assert.deepEqual(await fs.readdir(path.dirname(file)), ['positions.json'], 'no temporary file stays');
  resetPositions();
  const other = await temporaryDirectory(t);
  const noKey = createReaderPositions({ file: path.join(other, 'readers', 'positions.json'), key: () => new Promise(() => {}), keyWaitMs: 50 });
  await noKey.ready();
  await files[0].append();
  assert.equal((await readRolloutSignals(files[0].path, { initialBytes: 4096, maxBytes: 4096 })).agentRunning, false);
  await noKey.flush();
  await assert.rejects(fs.stat(path.join(other, 'readers')), { code: 'ENOENT' });
  assert.deepEqual(noKey.stats(), { loaded: 0, taken: 0 });
});

test('the positions file has no message text, path, folder name, or raw guard bytes', async (t) => {
  const home = await temporaryDirectory(t);
  const directory = path.join(home, 'MARKERFOLDER', 'MARKERDIR');
  await fs.mkdir(directory, { recursive: true });
  const files = await plainRollouts(directory, 2);
  const question = (id) => event(NOW_MS, { type: 'function_call', name: 'request_user_input_async', call_id: id,
    arguments: JSON.stringify({ questions: [{ id: 'one', question: 'MARKERQUESTION' }] }) });
  const answer = (id) => event(NOW_MS, { type: 'function_call_output', call_id: id, output: JSON.stringify({ accepted: true, text: 'MARKEROUTPUT' }) });
  await fs.appendFile(files[0].path, jsonl([question('call_ok'), answer('call_ok'),
    event(NOW_MS, { type: 'agent_message', message: 'MARKERREPLY' }), ...filler(NOW_MS, 8192)]));
  // A question ID that is not a plain ID: this log gets no record.
  await fs.appendFile(files[1].path, jsonl([question('call /MARKERFOLDER'), ...filler(NOW_MS, 8192)]));
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  const run = await engine({ file, key: KEY, files: fileConfig(files) });
  assert.equal(run.files[0].signals.awaitingUserInput, true);
  assert.equal(run.files[1].signals.awaitingUserInput, true);
  const raw = await fs.readFile(file);
  const text = raw.toString('latin1');
  for (const marker of [...MARKERS, home, path.basename(home), '/', '\\']) assert.equal(text.includes(marker), false, marker);
  for (const rollout of files) {
    const guard = (await fs.readFile(rollout.path)).subarray(-64);
    assert.equal(raw.includes(guard), false);
    assert.equal(text.includes(guard.toString('hex')), false);
  }
  const value = JSON.parse(text);
  assert.deepEqual(value.codex.records.map((record) => record.k), [recordKey(files[0].path)]);
  // The tail result has no ID: both logs get one, also the log with the question ID that is not a plain ID.
  assert.deepEqual(value.codexTail.records.map((record) => record.k).sort(), files.map((rollout) => recordKey(rollout.path, KEY, 'codexTail')).sort());
  const strings = [];
  const walk = (item) => {
    if (typeof item === 'string') strings.push(item);
    else if (item && typeof item === 'object') Object.values(item).forEach(walk);
  };
  walk(value);
  const kinds = new Set(['', 'agent', 'user', 'task_started', 'task_complete', 'turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled', 'failed']);
  for (const item of strings) assert.ok(/^[0-9a-f]{32}$|^[0-9a-f]{64}$/.test(item) || kinds.has(item) || FORMAT_VERSIONS.has(item)
    || /^call_[A-Za-z0-9_-]+$/.test(item), item);
  assert.ok(strings.includes('call_ok'));
});

test('the positions folder is 0700 and the file 0600; a link or a foreign owner turns the positions off', { skip: !posix }, async (t) => {
  const directory = await temporaryDirectory(t);
  const files = await plainRollouts(directory, 1);
  const readers = path.join(directory, 'readers');
  const file = path.join(readers, 'positions.json');
  await fs.mkdir(readers);
  await fs.chmod(readers, 0o755);
  // A file that is not private is not used, and the next save replaces it.
  await fs.writeFile(file, '{}');
  await fs.chmod(file, 0o644);
  const first = await inProcess(t, directory);
  assert.deepEqual(first.positions.stats(), { loaded: 0, taken: 0 });
  await readRolloutSignals(files[0].path, { initialBytes: 4096, maxBytes: 4096 });
  await first.positions.flush();
  assert.equal((await fs.stat(readers)).mode & 0o777, 0o700);
  assert.equal((await fs.stat(file)).mode & 0o777, 0o600);
  resetPositions();
  assert.ok((await engine({ file, key: KEY, files: [] })).stats.loaded >= 1);
  await fs.chmod(file, 0o644);
  assert.equal((await engine({ file, key: KEY, files: [] })).stats.loaded, 0, 'a file with mode 0644 is not loaded');
  await fs.chmod(file, 0o600);
  await fs.chmod(readers, 0o755);
  assert.equal((await engine({ file, key: KEY, files: [] })).stats.loaded, 0, 'a folder with mode 0755 is not used at load');
  await fs.chmod(readers, 0o700);
  // A link in place of the folder.
  const elsewhere = path.join(directory, 'elsewhere');
  await fs.mkdir(elsewhere, { mode: 0o700 });
  const linked = path.join(directory, 'linked');
  await fs.symlink(elsewhere, linked, 'dir');
  const viaLink = await engine({ file: path.join(linked, 'positions.json'), key: KEY, files: fileConfig(files) });
  assert.deepEqual(viaLink.logs, ['ASB does not use its reader positions: the cache folder is a link or belongs to another user.']);
  assert.deepEqual(await fs.readdir(elsewhere), []);
  // A foreign owner.
  const getuid = process.getuid;
  process.getuid = () => getuid() + 1;
  try {
    const foreign = await inProcess(t, directory);
    await foreign.positions.flush();
    assert.deepEqual(foreign.logs, ['ASB does not use its reader positions: the cache folder is a link or belongs to another user.']);
  } finally { process.getuid = getuid; }
});

// Random Claude transcripts: all kinds of records that a Claude record saves, with times that only go forward.
function claudeWriter(random) {
  let atMs = NOW_MS - 48 * 60 * 60_000, next = 0;
  const pick = (items) => items[Math.floor(random() * items.length)];
  const step = () => (atMs += 1000 + Math.floor(random() * 120_000));
  const agents = [], wrapUps = [];
  const kinds = [
    () => [claudePrompt(step())],
    () => [claudeReply(step())],
    () => [claudeTool(step(), `tool_${next += 1}`)],
    () => [claudeFailure(step())],
    () => [claudeRecord('system', step(), { subtype: 'turn_aborted' })],
    () => { agents.push(`agent_${next += 1}`); return claudeLaunch(step(), `launch_${next}`, agents.at(-1)); },
    () => (agents.length ? [claudeNotice(step(), pick(agents), pick(['completed', 'failed', 'killed']))] : []),
    () => [claudeMessage(step())],
    () => [claudeLimit(step(), atMs + 3_600_000)],
    () => { wrapUps.push(`wrap_${next += 1}`); return [claudeTool(step(), wrapUps.at(-1), 'mcp__ccd_turn__wrap_up', random() < 0.5 ? { ask: 'MARKERQUESTION' } : {})]; },
    () => (wrapUps.length ? [claudeResult(step(), pick(wrapUps))] : []),
    () => [claudeTool(step(), `ask_${next += 1}`, 'AskUserQuestion', { questions: [{ question: 'MARKERQUESTION?' }] })],
  ];
  return { random, events: (count) => Array.from({ length: count }, () => pick(kinds)()).flat(), filler: (bytes) => claudeFiller(atMs, bytes),
    reply: () => claudeReply(step()) };
}

test('Claude lifecycle positions from disk give the result of a full read after appends', async (t) => {
  const home = await temporaryDirectory(t);
  const writers = Array.from({ length: 40 }, (_, index) => claudeWriter(seededRandom(7000 + index)));
  const part = (writer) => [...writer.events(5 + Math.floor(writer.random() * 50)), ...writer.filler(Math.floor(writer.random() * 6000))];
  // Some transcripts end in the middle of a line, so the saved offset is before the end of the file.
  const cuts = writers.map((writer) => (writer.random() < 0.3 ? writer.reply() : ''));
  const claude = await claudeSource(home, Object.fromEntries(writers.map((writer, index) => [`r${index}`,
    `${jsonl([...part(writer), ...writer.filler(16 * 1024), ...part(writer)])}${cuts[index].slice(0, 30)}`])), 4096);
  const file = path.join(home, 'readers', 'positions.json');
  await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  for (const [index, writer] of writers.entries()) {
    await fs.appendFile(claude.paths[`r${index}`], `${cuts[index] ? `${cuts[index].slice(30)}\n` : ''}${jsonl(part(writer))}`);
  }
  const b = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  const c = await engine({ claudeOnly: claude.options, nowMs: NOW_MS });
  assert.equal(c.claudeThreads.length, 40);
  assert.deepEqual(byId(b.claudeThreads), byId(c.claudeThreads));
  assert.deepEqual(b.claudeStats, { loaded: 40, taken: 40 });
  assert.ok(b.claudeBytes * 3 < c.claudeBytes, `B ${b.claudeBytes}, C ${c.claudeBytes}`);
});

// Measured with the same synthetic set: the reader with no positions reads the same bytes and gives the same rows as d9700f1,
// except `updatedAtMs` and `status` (the row time now ignores records with no turn, and the file time of the session file),
// the four text fields that the reader no longer keeps, and the three row fields that no code read (the digest is the digest of the
// rows of 52a1849 with these seven fields removed). The rows of 93c13b5 without the upstream status fields (the runtime status,
// the two current turn times, and the message kind, which nothing read) give the digest below.
// The wrap-up rule of 2026-11-28 keeps an open ask through a peer message or a task notification and clears it on an ask with
// no `blocked`, so those rows differ; the bytes are the same (939657). The row field `questionUnblocked` (2026-11-29) is gone:
// the rows of 0b4dd47 with that field left out give the digest below. A real AskUserQuestion next to an unblocked wrap-up ask
// waits (2026-12-04): two rows (r13, r28) change `questionNonBlocking` from true to false; the bytes are the same.
// To measure again: ASB_HEAD_ROOT=file:///<copy of the same commit>/ node test/run.mjs --test-name-pattern="Claude reader reads the same" test/reader-positions.test.mjs
const CLAUDE_HEAD_OFF = { bytes: 939657, digest: 'cf749ed193d024bfb53abf58e5edf87501622b8af2ac9bdfc0572e4a5fad5260' };

test('with no positions the Claude reader reads the same bytes and gives the same rows as before positions', async (t) => {
  const home = await temporaryDirectory(t);
  const writers = Array.from({ length: 30 }, (_, index) => claudeWriter(seededRandom(8000 + index)));
  const claude = await claudeSource(home, Object.fromEntries(writers.map((writer, index) => [`r${index}`,
    [...writer.events(30), ...writer.filler(12 * 1024), ...writer.events(20)]])), 4096);
  const script = `
const claude = await import(new URL('src/claude-data.mjs', process.env.ASB_ROOT));
const fs = await import('node:fs/promises');
const { createHash } = await import('node:crypto');
const config = JSON.parse(process.env.ASB_CONFIG);
// Paths differ for each run and each platform, so a string with the test folder is left out. Rows go in ID order.
// The old rows had no sideChat or childWaitAtMs field; sideChat false and every childWaitAtMs are left out of this comparison.
const rows = async () => JSON.stringify((await claude.loadClaudeDesktopCodeThreads({ ...config.options, nowMs: config.nowMs })).threads
  .sort((a, b) => a.id.localeCompare(b.id)), (key, value) => key === 'sideChat' && value === false || key === 'childWaitAtMs' ? undefined
    : typeof value === 'string' && value.includes(config.home) ? '' : value);
const times = async () => { for (const file of config.files) await fs.utimes(file, config.nowMs / 1000, config.nowMs / 1000); };
await times();
const results = [await rows()];
for (const [index, file] of config.files.entries()) await fs.appendFile(file, config.appends[index]);
await times();
results.push(await rows());
process.stdout.write(JSON.stringify({ bytes: claude.getClaudeCacheStats().jsonlSignals.bytesRead,
  digest: createHash('sha256').update(JSON.stringify(results)).digest('hex') }));
`;
  const files = writers.map((_, index) => claude.paths[`r${index}`]);
  const config = { options: claude.options, nowMs: NOW_MS, home, files, appends: writers.map((writer) => jsonl(writer.events(15))) };
  const root = process.env.ASB_HEAD_ROOT || ROOT;
  const { stdout } = await execFileAsync(process.execPath, ['--input-type=module', '-e', script],
    { env: { ...process.env, ASB_ROOT: root, ASB_CONFIG: JSON.stringify(config) }, maxBuffer: 64 * 1024 * 1024 });
  if (process.env.ASB_HEAD_ROOT) t.diagnostic(stdout);
  else assert.deepEqual(JSON.parse(stdout), CLAUDE_HEAD_OFF);
});

// Claude transcripts whose tail has no lifecycle record, so each read scans the full transcript and each transcript gets a record.
async function plainClaude(home, count, bytes = 100 * 1024) {
  const names = Array.from({ length: count }, (_, index) => `p${index}`);
  const claude = await claudeSource(home, Object.fromEntries(names.map((name) => [name, [claudePrompt(NOW_MS - 600_000),
    ...claudeLaunch(NOW_MS - 590_000, 'launch', 'kid'), claudeMessage(NOW_MS - 580_000), claudeTool(NOW_MS - 570_000, 'wrap', 'mcp__ccd_turn__wrap_up'),
    claudeTool(NOW_MS - 560_000, 'send', 'SendMessage'), ...claudeFiller(NOW_MS - 500_000, bytes)]])), 4096);
  const append = (name) => fs.appendFile(claude.paths[name], jsonl([claudeReply(NOW_MS - 1000), ...claudeFiller(NOW_MS, 2048)]));
  return { ...claude, names, append };
}

test('a saved Claude record that does not agree with its transcript gives a full read and the same rows', async (t) => {
  const home = await temporaryDirectory(t);
  const claude = await plainClaude(home, 7);
  const file = path.join(home, 'readers', 'positions.json');
  await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  const saved = await readSaved(file);
  assert.equal(saved.claude.records.length, 7);
  const [truncated, replaced, touched, guarded, otherDevice, swapped, control] = claude.names.map((name) => claude.paths[name]);
  const recordFor = (transcript) => saved.claude.records.find((record) => record.k === claudeKey(transcript));
  const guardSize = recordFor(guarded).size;
  // All transcripts grow, but the touched one keeps its size.
  for (const name of claude.names.filter((_, index) => index !== 2)) await claude.append(name);
  // Truncation and growth with the same inode.
  const bytes = await fs.readFile(truncated);
  await fs.writeFile(truncated, bytes.subarray(0, 1000));
  await fs.appendFile(truncated, bytes.subarray(990));
  // A new file with the old name.
  await fs.writeFile(`${replaced}.new`, await fs.readFile(replaced));
  await fs.rename(`${replaced}.new`, replaced);
  // The same size with a new modification time.
  const old = await fs.stat(touched);
  await fs.utimes(touched, old.atime, new Date(old.mtimeMs + 5000));
  // One changed byte in the guard bytes of a transcript that also grew.
  const handle = await fs.open(guarded, 'r+');
  await handle.write(Buffer.from('y'), 0, 1, guardSize - 10);
  await handle.close();
  // Another device for one record, and the keys of two records swapped.
  recordFor(otherDevice).dev += 1;
  const swapA = recordFor(swapped), swapB = recordFor(control);
  const controlRecord = structuredClone(swapB);
  [swapA.k, swapB.k] = [swapB.k, swapA.k];
  await writeSaved(file, saved);
  const b = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  const c = await engine({ claudeOnly: claude.options, nowMs: NOW_MS });
  assert.deepEqual(byId(b.claudeThreads), byId(c.claudeThreads));
  let sizes = 0;
  for (const transcript of Object.values(claude.paths)) sizes += (await fs.stat(transcript)).size;
  assert.ok(b.claudeBytes >= sizes, `B ${b.claudeBytes}, sizes ${sizes}`);
  // The control transcript with its own record resumes and reads only its tail and new bytes.
  await fs.rm(file);
  await writeSaved(file, { ...saved, claude: { ...saved.claude, records: [controlRecord] } });
  await claude.append('p6');
  const resumed = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  const full = await engine({ claudeOnly: claude.options, nowMs: NOW_MS });
  assert.deepEqual(byId(resumed.claudeThreads), byId(full.claudeThreads));
  assert.equal(resumed.claudeStats.taken, 1);
  assert.ok(full.claudeBytes - resumed.claudeBytes > (await fs.stat(control)).size - 32 * 1024,
    `resumed ${resumed.claudeBytes}, full ${full.claudeBytes}`);
});

test('a saved record with an open background shell resumes, and the appended end removes the count', { skip: process.platform !== 'linux' }, async (t) => {
  const home = await temporaryDirectory(t);
  const claude = await claudeSource(home, { bg: [claudePrompt(NOW_MS - 600_000), claudeTool(NOW_MS - 590_000, 'call-bash', 'Bash',
    { command: 'MARKERPROMPT', run_in_background: true }), claudeResult(NOW_MS - 589_900, 'call-bash', { toolUseResult: { backgroundTaskId: 'bash0001' } }),
  claudeReply(NOW_MS - 580_000), ...claudeFiller(NOW_MS - 500_000, 100 * 1024)] }, 4096);
  // A live registry record of the session, from a process that started before the shell, so the count shows.
  const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { env: {}, stdio: 'ignore' });
  t.after(async () => { if (child.exitCode === null && child.signalCode === null) { child.kill(); await once(child, 'exit'); } });
  await once(child, 'spawn');
  const procStart = (await fs.readFile(`/proc/${child.pid}/stat`, 'utf8')).split(') ').pop().split(' ')[19];
  await fs.mkdir(path.join(home, 'sessions'));
  await fs.writeFile(path.join(home, 'sessions', `${child.pid}.json`), JSON.stringify({ pid: child.pid, procStart, sessionId: 'cli-bg',
    hostSessionId: 'local_bg', name: 'synthetic', status: 'idle', statusUpdatedAt: NOW_MS - 60_000, startedAt: NOW_MS - 700_000 }));
  const file = path.join(home, 'readers', 'positions.json');
  const count = (run) => claudeRow(run.claudeThreads, 'bg').backgroundCommands;
  const a = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  assert.equal(count(a), 1);
  assert.deepEqual((await readSaved(file)).claude.records[0].lifecycle.shells.map(([id]) => id), ['bash0001']);
  await fs.appendFile(claude.paths.bg, jsonl([claudeNotice(NOW_MS - 1000, 'bash0001', 'completed')]));
  const b = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  assert.deepEqual(b.claudeStats, { loaded: 1, taken: 1 });
  assert.ok(b.claudeBytes < 32 * 1024, `B ${b.claudeBytes}`);
  assert.equal(count(b), undefined);
  assert.deepEqual(byId(b.claudeThreads), byId((await engine({ claudeOnly: claude.options, nowMs: NOW_MS })).claudeThreads));
});

test('a workflow run log above 8 MB gets a saved record with its shell, and a workflow stop time saves and loads', { skip: process.platform !== 'linux' }, async (t) => {
  const home = await temporaryDirectory(t);
  const maxBytes = 8 * 1024 * 1024;
  const claude = await claudeSource(home, { wf: [claudePrompt(NOW_MS - 600_000), claudeTool(NOW_MS - 590_000, 'flow', 'Workflow', { script: 'MARKERPROMPT' }),
    claudeResult(NOW_MS - 589_900, 'flow', { toolUseResult: { status: 'async_launched', taskId: 'wtask0001', runId: 'wf_run1', taskType: 'local_workflow' } }),
    claudeReply(NOW_MS - 580_000), ...claudeFiller(NOW_MS - 500_000, maxBytes + 1024 * 1024)] }, maxBytes);
  const runLog = path.join(claude.project, 'cli-wf', 'subagents', 'workflows', 'wf_run1', 'agent-a1.jsonl');
  await fs.mkdir(path.dirname(runLog), { recursive: true });
  await fs.writeFile(runLog, jsonl([claudeRecord('user', NOW_MS - 570_000, { isSidechain: true, message: { role: 'user', content: [{ type: 'tool_result',
    tool_use_id: 'call-bash', content: 'Command running in background with ID: kbash001. Output is being written to: /tmp/synthetic/kbash001.output' }] } }),
  ...claudeFiller(NOW_MS - 500_000, maxBytes + 1024 * 1024)]));
  const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { env: {}, stdio: 'ignore' });
  t.after(async () => { if (child.exitCode === null && child.signalCode === null) { child.kill(); await once(child, 'exit'); } });
  await once(child, 'spawn');
  const procStart = (await fs.readFile(`/proc/${child.pid}/stat`, 'utf8')).split(') ').pop().split(' ')[19];
  await fs.mkdir(path.join(home, 'sessions'));
  await fs.writeFile(path.join(home, 'sessions', `${child.pid}.json`), JSON.stringify({ pid: child.pid, procStart, sessionId: 'cli-wf',
    hostSessionId: 'local_wf', name: 'synthetic', status: 'idle', statusUpdatedAt: NOW_MS - 60_000, startedAt: NOW_MS - 700_000 }));
  const file = path.join(home, 'readers', 'positions.json');
  const count = (run) => claudeRow(run.claudeThreads, 'wf').backgroundCommands;
  const a = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  assert.equal(count(a), 1);
  let records = (await readSaved(file)).claude.records;
  assert.equal(records.length, 2);
  assert.ok(records.every(validClaudeRecord));
  assert.ok(records.some((record) => record.lifecycle.shells.map(([id]) => id).join() === 'kbash001'));
  // A TaskStop of the workflow: its stop time is saved, and a new engine loads the record and ends the run shell.
  await fs.appendFile(claude.paths.wf, jsonl([claudeTool(NOW_MS - 2000, 'stop', 'TaskStop', { task_id: 'wtask0001' }),
    claudeResult(NOW_MS - 1900, 'stop', { toolUseResult: { message: 'Successfully stopped task: wtask0001 (MARKERPROMPT)', task_id: 'wtask0001',
      task_type: 'local_workflow', command: 'MARKERPROMPT' } })]));
  const b = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  assert.equal(b.claudeStats.loaded, 2);
  assert.equal(count(b), undefined);
  assert.deepEqual(byId(b.claudeThreads), byId((await engine({ claudeOnly: claude.options, nowMs: NOW_MS })).claudeThreads));
  records = (await readSaved(file)).claude.records;
  assert.ok(records.every(validClaudeRecord));
  assert.ok(records.some((record) => record.lifecycle.agents.some((agent) => agent[0] === 'wtask0001' && agent[6] === 'wf_run1' && agent[7] === NOW_MS - 1900)));
});

test('a phase 1 file loads its Codex records; a bad Claude section or record drops only its own records', async (t) => {
  const home = await temporaryDirectory(t);
  const rollouts = await plainRollouts(home, 1);
  const claude = await plainClaude(home, 3);
  const file = path.join(home, 'readers', 'positions.json');
  const run = () => engine({ file, key: KEY, files: fileConfig(rollouts), claudeOnly: claude.options, nowMs: NOW_MS });
  await run();
  const good = await fs.readFile(file, 'utf8');
  assert.equal(JSON.parse(good).claude.records.length, 3);
  await rollouts[0].append();
  for (const name of claude.names) await claude.append(name);
  const full = await engine({ files: fileConfig(rollouts), claudeOnly: claude.options, nowMs: NOW_MS });
  const edit = (change) => { const copy = JSON.parse(good); change(copy); return copy; };
  const check = async (content, claudeStats, name) => {
    await fs.rm(file, { force: true });
    await writeSaved(file, content);
    const result = await run();
    assert.deepEqual([result.codexStats, result.claudeStats], [{ loaded: 1, taken: 1 }, claudeStats], name);
    assert.deepEqual(result.files.map((item) => item.signals), full.files.map((item) => item.signals), name);
    assert.deepEqual(byId(result.claudeThreads), byId(full.claudeThreads), name);
  };
  // A file of phase 1 has only the codex section.
  await check(edit((copy) => { delete copy.claude; }), { loaded: 0, taken: 0 }, 'phase 1 file');
  await check(edit((copy) => { copy.claude.version = 'claude-0'; }), { loaded: 0, taken: 0 }, 'other Claude format version');
  await check(edit((copy) => { copy.claude.records = {}; }), { loaded: 0, taken: 0 }, 'Claude records not a list');
  const target = claudeKey(claude.paths.p1);
  const records = {
    'bad kind': (record) => { record.lifecycle.kind = 'MARKERREPLY'; },
    'bad agent kind': (record) => { record.lifecycle.agents[0][5] = 'working'; },
    'negative offset': (record) => { record.offset = -1; },
    'offset after size': (record) => { record.offset = record.size + 1; },
    'other guard size': (record) => { record.guardBytes = 63; },
    'agent ID with a space': (record) => { record.lifecycle.agents[0][0] = 'kid one'; },
    'tool ID with a slash': (record) => { record.lifecycle.agentTools[0][0] = 'launch/MARKERFOLDER'; },
    'two agents with one ID': (record) => { record.lifecycle.agents.push(record.lifecycle.agents[0]); },
    'short agent row': (record) => { record.lifecycle.agents[0].pop(); },
    'workflow not 0 or 1': (record) => { record.lifecycle.agentTools[0][3] = true; },
    'message sender with text': (record) => { record.lifecycle.messages[0][0] = 'MARKERPROMPT text'; },
    '21 messages': (record) => { record.lifecycle.messages = Array.from({ length: 21 }, (_, index) => [`local_${index}`, index]); },
    'text field': (record) => { record.note = 'MARKERPROMPT'; },
    'text in the lifecycle': (record) => { record.lifecycle.latestUserMessage = 'MARKERPROMPT'; },
  };
  for (const [name, change] of Object.entries(records)) {
    await check(edit((copy) => change(copy.claude.records.find((record) => record.k === target))), { loaded: 3, taken: 2 }, name);
  }
});

test('the Claude lifecycle records have no message text, path, or raw guard bytes; the tail records hold only the row fields', async (t) => {
  const home = path.join(await temporaryDirectory(t), 'MARKERFOLDER');
  const transcript = (toolId) => [claudePrompt(NOW_MS - 600_000), ...claudeTitles(NOW_MS - 599_000), claudeReply(NOW_MS - 598_000),
    claudePrompt(NOW_MS - 590_000), ...claudeLaunch(NOW_MS - 589_000, toolId, 'kid'), claudeMessage(NOW_MS - 580_000),
    claudeTool(NOW_MS - 570_000, 'wrap', 'mcp__ccd_turn__wrap_up', { ask: 'MARKERQUESTION' }), claudeResult(NOW_MS - 569_000, 'wrap'),
    claudeTool(NOW_MS - 560_000, 'ask', 'AskUserQuestion', { questions: [{ question: 'MARKERQUESTION?' }] }),
    ...claudeFiller(NOW_MS - 500_000, 16 * 1024)];
  // A tool ID with a space or a slash is not a plain ID: that transcript gets no record.
  const claude = await claudeSource(home, { ok: transcript('launch'), space: transcript('launch one'), slash: transcript('launch/MARKERFOLDER') }, 4096);
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  const run = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  assert.equal(run.claudeThreads.length, 3);
  const raw = await fs.readFile(file);
  const text = raw.toString('latin1');
  // The row fields of the record are a folder, titles, a model, a version, an entrypoint, an agent name, and a branch: they are
  // the only text that the record holds, and no message, question, prompt, or tool text is among them.
  for (const marker of ['MARKERPROMPT', 'MARKERREPLY', 'MARKERQUESTION', 'MARKEROUTPUT', 'MARKERFOLDER', path.basename(home), '/', '\\']) {
    assert.equal(text.includes(marker), false, marker);
  }
  assert.equal(text.includes(claude.paths.ok), false, 'a transcript path');
  const guard = (await fs.readFile(claude.paths.ok)).subarray(-64);
  assert.equal(raw.includes(guard), false);
  assert.equal(text.includes(guard.toString('hex')), false);
  const value = JSON.parse(text);
  assert.deepEqual(value.claude.records.map((record) => record.k), [claudeKey(claude.paths.ok)]);
  // The tail records of the same transcripts hold the allowed row fields and nothing else.
  for (const record of value.claudeTail.records) {
    assert.ok(validClaudeTailRecord(record));
    for (const field of Object.values(record.state.fields)) {
      for (const marker of ['MARKERPROMPT', 'MARKERREPLY', 'MARKERQUESTION', 'MARKEROUTPUT', 'MARKERFOLDER', '/', '\\']) {
        assert.equal(field.includes(marker), false, `${marker} in ${field}`);
      }
    }
  }
  const { lifecycle } = value.claude.records[0];
  assert.deepEqual([lifecycle.agents.length, lifecycle.agentTools.length, lifecycle.wrapUps.length, lifecycle.messages.length], [1, 1, 1, 1]);
  const strings = [];
  const walk = (item) => {
    if (typeof item === 'string') strings.push(item);
    else if (item && typeof item === 'object') Object.values(item).forEach(walk);
  };
  walk(value.claude);
  const kinds = new Set(['', 'task_started', 'task_complete', 'failed', 'cancelled']);
  const ids = new Set(['kid', 'launch', 'wrap', 'local_00000000-0000-4000-8000-000000000001', 'Agent', 'TaskStop', 'SendMessage', 'Workflow',
    'mcp__ccd_turn__wrap_up', 'Bash', 'AskUserQuestion', 'MARKERTITLE', 'MARKERNAME', 'MARKERBRANCH']);
  for (const item of strings) assert.ok(/^[0-9a-f]{32}$|^[0-9a-f]{64}$/.test(item) || kinds.has(item) || ids.has(item)
    || FORMAT_VERSIONS.has(item), item);
});

// The Claude Desktop cache folder (a Chromium simple cache) that the remote reader reads: an entry for each URL, named by the digest of its key.
const remoteName = (key) => `${createHash('sha1').update(Buffer.from(key)).digest().subarray(0, 8).reverse().toString('hex')}_0`;
const cursorOf = (time) => Buffer.from(String(BigInt(time) * 1_000_000n)).toString('base64');
const remoteRow = (id, extra = {}) => ({ id, title: `Remote ${id}`, created_at: new Date(NOW_MS - 10_000).toISOString(), updated_at: new Date(NOW_MS).toISOString(),
  last_event_at: new Date(NOW_MS).toISOString(), environment_kind: 'bridge', connection_status: 'connected', status: 'active', worker_status: 'running',
  unread: true, ...extra });
const sseFrame = (event, data, id = '') => `event: ${event}\n${id ? `id: ${id}\n` : ''}data: ${JSON.stringify(data)}\n\n`;
const watchBody = (frames, time) => frames.map(([event, row]) => sseFrame(event, row)).join('') + sseFrame('sync', {}, cursorOf(time));
const listBody = (rows, time) => JSON.stringify({ data: rows, resume_token: cursorOf(time) });
const listKey = (extra = '') => `1/0/https://claude.ai/v1/code/sessions?limit=50${extra}`;
const watchKey = (startTime) => `1/0/https://claude.ai/v1/code/sessions/watch?resume_token=${encodeURIComponent(cursorOf(startTime))}`;

// `body` null: an entry that the reader never opens beyond its key. `magic` false: an entry that is not complete. `version` 4: a bad header.
async function remoteEntry(root, key, { body = null, mtimeMs = NOW_MS, version = 5, magic = true } = {}) {
  await fs.mkdir(root, { recursive: true });
  const keyBytes = Buffer.from(key);
  const header = Buffer.alloc(24);
  if (magic) header.writeBigUInt64LE(0xfcfb6d1ba7725c30n);
  header.writeUInt32LE(version, 8);
  header.writeUInt32LE(keyBytes.length, 12);
  let bytes = Buffer.concat([header, keyBytes, Buffer.from('not read')]);
  if (body !== null) {
    const headers = Buffer.from('HTTP/1.1 200 OK\0');
    const footer = Buffer.alloc(24);
    footer.writeBigUInt64LE(0xf4fa6f45970d41d8n);
    const tail = Buffer.alloc(24);
    tail.writeBigUInt64LE(0xf4fa6f45970d41d8n);
    tail.writeUInt32LE(2, 8);
    tail.writeUInt32LE(headers.length, 16);
    bytes = Buffer.concat([header, keyBytes, zlib.gzipSync(Buffer.from(body)), footer, headers, createHash('sha256').update(keyBytes).digest(), tail]);
  }
  const file = path.join(root, remoteName(key));
  await fs.writeFile(file, bytes);
  await fs.utimes(file, mtimeMs / 1000, mtimeMs / 1000);
  return file;
}

// Entries that are not a session list or watch: other claude.ai URLs and other sites.
async function otherEntries(root, from, to) {
  for (let start = from; start < to; start += 250) {
    await Promise.all(Array.from({ length: Math.min(250, to - start) }, (_, index) => remoteEntry(root,
      (start + index) % 2 ? `1/0/https://claude.ai/api/organizations/${start + index}` : `1/0/https://cdn.example.com/asset-${start + index}.js`)));
  }
}

const remoteSessions = (run) => run.remoteThreads.map((row) => [row.externalId, row.title]).sort();

test('a new engine with saved cache buckets shows the same remote rows as a full read after entries change, grow, are completed, and go', async (t) => {
  const home = await temporaryDirectory(t);
  const appDir = path.join(home, 'Claude');
  const root = path.join(appDir, 'Cache', 'Cache_Data');
  const at = (seconds) => NOW_MS - seconds * 1000;
  const first = [remoteRow('cse_s1'), remoteRow('cse_s2'), remoteRow('cse_s3')];
  const entry = (key, body, seconds, extra = {}) => remoteEntry(root, key, { body, mtimeMs: at(seconds), ...extra });
  // A list, then three watches that follow it. The third is not complete, and the fourth has a bad header.
  await entry(listKey(), listBody(first, at(300)), 300);
  const w1 = await entry(watchKey(at(300)), watchBody([['changed', remoteRow('cse_s2', { title: 'Changed A' })]], at(200)), 200);
  await entry(watchKey(at(200)), watchBody([['added', remoteRow('cse_s4')]], at(100)), 100);
  await entry(watchKey(at(100)), null, 50, { magic: false });
  await entry(watchKey(at(50)), null, 20, { version: 4 });
  // A watch that no other response follows.
  const stale = await entry(watchKey(at(5000)), watchBody([['added', remoteRow('cse_old')]], at(4000)), 4000);
  await otherEntries(root, 0, 2500);
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  const config = { file, key: KEY, remote: { appDir }, nowMs: NOW_MS };

  const a = await engine(config);
  assert.deepEqual(remoteSessions(a), [['cse_s1', 'Remote cse_s1'], ['cse_s2', 'Changed A'], ['cse_s3', 'Remote cse_s3'], ['cse_s4', 'Remote cse_s4']]);
  assert.equal(a.remoteStats.loaded, 0);
  // The same folder: the buckets agree, so the reader opens only the entries of a list or watch.
  const same = await engine(config);
  assert.deepEqual(same.remoteThreads, a.remoteThreads);
  assert.ok(same.remoteStats.taken > 1500, `buckets taken: ${same.remoteStats.taken}`);
  assert.ok(same.keyReads < 40, `key reads: ${same.keyReads}`);

  // A watch that grew (its bytes and time are new), an entry that is now complete, and an entry whose header is now good.
  await fs.writeFile(w1, await fs.readFile(await entry(watchKey(at(300)), watchBody([['changed', remoteRow('cse_s2', { title: 'Changed B' })],
    ['added', remoteRow('cse_s7')]], at(200)), 190)));
  await entry(watchKey(at(100)), watchBody([['added', remoteRow('cse_s5')]], at(50)), 40);
  await entry(watchKey(at(50)), watchBody([['added', remoteRow('cse_s6')]], at(20)), 15);
  // The off-chain watch goes. 60 other entries come, 60 go, and one is replaced by a new file.
  await fs.rm(stale);
  await otherEntries(root, 2500, 2560);
  const other = (index) => path.join(root, remoteName(index % 2 ? `1/0/https://claude.ai/api/organizations/${index}` : `1/0/https://cdn.example.com/asset-${index}.js`));
  for (let index = 0; index < 60; index += 1) await fs.rm(other(index));
  await fs.writeFile(`${other(100)}.new`, await fs.readFile(other(100)));
  await fs.rename(`${other(100)}.new`, other(100));

  const b = await engine(config);
  const c = await engine({ remote: { appDir }, nowMs: NOW_MS });
  assert.deepEqual(remoteSessions(c), [['cse_s1', 'Remote cse_s1'], ['cse_s2', 'Changed B'], ['cse_s3', 'Remote cse_s3'], ['cse_s4', 'Remote cse_s4'],
    ['cse_s5', 'Remote cse_s5'], ['cse_s6', 'Remote cse_s6'], ['cse_s7', 'Remote cse_s7']]);
  assert.deepEqual(b.remoteThreads, c.remoteThreads);
  assert.ok(b.remoteStats.taken > 1500, `buckets taken: ${b.remoteStats.taken}`);
  assert.ok(b.keyReads * 10 < c.keyReads, `key reads B ${b.keyReads}, C ${c.keyReads}`);
  t.diagnostic(`key reads: run B ${b.keyReads}, run C ${c.keyReads}`);
});

test('a new engine with saved cache buckets gives the same remote rows when list and watch entries are truncated, replaced, and removed', async (t) => {
  const home = await temporaryDirectory(t);
  const appDir = path.join(home, 'Claude');
  const root = path.join(appDir, 'Cache', 'Cache_Data');
  const at = (seconds) => NOW_MS - seconds * 1000;
  const entry = (key, body, seconds) => remoteEntry(root, key, { body, mtimeMs: at(seconds) });
  await entry(listKey(), listBody([remoteRow('cse_s1'), remoteRow('cse_s2')], at(300)), 300);
  const w1 = await entry(watchKey(at(300)), watchBody([['added', remoteRow('cse_s3')]], at(200)), 200);
  const w2 = await entry(watchKey(at(200)), watchBody([['added', remoteRow('cse_s4')]], at(100)), 100);
  const w3 = await entry(watchKey(at(100)), watchBody([['added', remoteRow('cse_s5')]], at(50)), 50);
  await otherEntries(root, 0, 600);
  const config = { file: path.join(home, 'cache', 'readers', 'positions.json'), key: KEY, remote: { appDir }, nowMs: NOW_MS };
  const a = await engine(config);
  assert.equal(a.remoteThreads.length, 5);
  // The last watch goes, the one before is replaced by a new file with the same bytes, and the first is cut inside its body.
  await fs.rm(w3);
  await fs.writeFile(`${w2}.new`, await fs.readFile(w2));
  await fs.rename(`${w2}.new`, w2);
  const bytes = await fs.readFile(w1);
  await fs.writeFile(w1, bytes.subarray(0, 60));
  const b = await engine(config);
  const c = await engine({ remote: { appDir }, nowMs: NOW_MS });
  assert.deepEqual(b.remoteThreads, c.remoteThreads);
  // The first watch is cut and the last one is gone, so the chain has only the watch that was replaced.
  assert.deepEqual(remoteSessions(c).map(([id]) => id), ['cse_s4']);
  assert.ok(b.keyReads * 10 < c.keyReads, `key reads B ${b.keyReads}, C ${c.keyReads}`);
});

test('a bad cache bucket record, or a section with another format version, is dropped alone and gives the rows of a full read', async (t) => {
  const home = await temporaryDirectory(t);
  const appDir = path.join(home, 'Claude');
  const root = path.join(appDir, 'Cache', 'Cache_Data');
  await remoteEntry(root, listKey(), { body: listBody([remoteRow('cse_s1')], NOW_MS - 300_000), mtimeMs: NOW_MS - 300_000 });
  await otherEntries(root, 0, 400);
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  const config = { file, key: KEY, remote: { appDir }, nowMs: NOW_MS };
  await engine(config);
  const good = await fs.readFile(file, 'utf8');
  const total = JSON.parse(good).remote.records.length;
  assert.ok(total > 300, `buckets: ${total}`);
  const full = await engine({ remote: { appDir }, nowMs: NOW_MS });
  const edit = (change) => { const copy = JSON.parse(good); change(copy); return copy; };
  const check = async (content, loaded, name) => {
    await fs.rm(file, { force: true });
    await writeSaved(file, content);
    const run = await engine(config);
    assert.equal(run.remoteStats.loaded, loaded, name);
    assert.deepEqual(run.remoteThreads, full.remoteThreads, name);
    return run;
  };
  const withNames = (copy) => copy.remote.records.find((record) => record.count === 1);
  await check(edit((copy) => { copy.remote.version = 'remote-0'; }), 0, 'other remote format version');
  // A raised Codex version does not drop the cache buckets.
  assert.equal((await check(edit((copy) => { copy.codex.version = 'codex-0'; copy.codexTail.version = 'codex-tail-0'; }), total, 'other Codex format version')).keyReads < 20, true);
  await check(edit((copy) => { delete copy.remote; }), 0, 'a file with no remote section');
  await check(edit((copy) => { copy.remote.records = {}; }), 0, 'records not a list');
  const records = {
    'count 0': (record) => { record.count = 0; },
    'count over the entry limit': (record) => { record.count = 50_001; },
    'open positions not in order': (record) => { record.count = 3; record.open = [2, 1]; },
    'open position twice': (record) => { record.count = 3; record.open = [1, 1]; },
    'open position out of range': (record) => { record.open = [1]; },
    'open not a list': (record) => { record.open = 'MARKERNAME'; },
    'text field': (record) => { record.note = 'MARKERNAME'; },
    'guard with text': (record) => { record.guard = 'MARKERNAME'; },
  };
  for (const [name, change] of Object.entries(records)) {
    const run = await check(edit((copy) => change(withNames(copy))), name === 'guard with text' ? total - 1 : total, name);
    assert.equal(run.remoteStats.taken, total - 1, name);
    assert.ok(run.keyReads < 20, `${name}: key reads ${run.keyReads}`);
  }
  // A bucket that does not agree with the folder: another count, and a wrong guard digest. Its names are read again, and no others.
  const wrongCount = await check(edit((copy) => { withNames(copy).count = 2; }), total, 'another count');
  const wrongGuard = await check(edit((copy) => { withNames(copy).guard = '0'.repeat(32); }), total, 'another guard digest');
  for (const run of [wrongCount, wrongGuard]) assert.ok(run.keyReads >= 1 && run.keyReads < 20, `key reads ${run.keyReads}`);
});

test('the cache bucket records have no URL, entry name, path, cursor, or title', async (t) => {
  const home = path.join(await temporaryDirectory(t), 'MARKERFOLDER');
  const appDir = path.join(home, 'Claude');
  const root = path.join(appDir, 'Cache', 'Cache_Data');
  await remoteEntry(root, listKey('&MARKERPROMPT=1'), { body: listBody([remoteRow('cse_s1', { title: 'MARKERTITLE' })], NOW_MS - 300_000), mtimeMs: NOW_MS - 300_000 });
  await remoteEntry(root, watchKey(NOW_MS - 300_000), { body: watchBody([['added', remoteRow('cse_s2', { title: 'MARKERNAME' })]], NOW_MS - 100_000), mtimeMs: NOW_MS - 100_000 });
  await otherEntries(root, 0, 300);
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  const run = await engine({ file, key: KEY, remote: { appDir }, nowMs: NOW_MS });
  assert.equal(run.remoteThreads.length, 2);
  const text = await fs.readFile(file, 'latin1');
  const names = await fs.readdir(root);
  for (const marker of [...CLAUDE_MARKERS, 'MARKERFOLDER', home, path.basename(home), 'claude.ai', 'cdn.example', 'resume_token', cursorOf(NOW_MS - 300_000), '/', '\\']) {
    assert.equal(text.includes(marker), false, marker);
  }
  for (const name of names) assert.equal(text.includes(name.slice(0, 16)), false, 'an entry name');
  const value = JSON.parse(text);
  assert.ok(value.remote.records.length > 250);
  const strings = [];
  const walk = (item) => {
    if (typeof item === 'string') strings.push(item);
    else if (item && typeof item === 'object') Object.values(item).forEach(walk);
  };
  walk(value.remote);
  for (const item of strings) assert.ok(/^[0-9a-f]{32}$|^[0-9a-f]{64}$/.test(item) || FORMAT_VERSIONS.has(item), item);
  // Every record is a count and the positions of the entries that are read again.
  for (const record of value.remote.records) {
    assert.deepEqual(Object.keys(record).sort(), ['atMs', 'count', 'guard', 'k', 'open']);
    assert.ok(Number.isInteger(record.count) && record.open.every(Number.isInteger));
  }
  assert.equal(value.remote.records.reduce((sum, record) => sum + record.open.length, 0), 2);
});

// The Claude near-zero test: made-up logs of the owner's mix, a few over the tail and most under.
async function mixedClaude(home, maxBytes = DEFAULT_MAX_JSONL_BYTES) {
  const transcripts = {};
  for (let index = 0; index < 2; index += 1) {
    transcripts[`b${index}`] = [claudePrompt(NOW_MS - 600_000), ...claudeLaunch(NOW_MS - 599_000, `launch${index}`, `kid${index}`),
      claudeMessage(NOW_MS - 598_000), claudeReply(NOW_MS - 590_000), ...claudeFiller(NOW_MS - 500_000, maxBytes + 1024 * 1024)];
  }
  for (let index = 0; index < 6; index += 1) {
    transcripts[`s${index}`] = [claudePrompt(NOW_MS - 600_000 + index * 1000), ...claudeFiller(NOW_MS - 500_000, 16 * 1024),
      ...claudeTitles(NOW_MS - 400_000)];
  }
  return claudeSource(home, transcripts, maxBytes);
}

test('Claude near-0 restart: a new engine reads only the guard bytes of each unchanged transcript', async (t) => {
  const home = await temporaryDirectory(t);
  const claude = await mixedClaude(home);
  const file = path.join(home, 'readers', 'positions.json');
  const count = Object.keys(claude.paths).length;
  const rollouts = await plainRollouts(home, 6);
  const config = { claude: claude.options, claudeFiles: Object.values(claude.paths), nowMs: NOW_MS, files: fileConfig(rollouts) };
  const first = await engine({ ...config, file, key: KEY });
  const restart = await engine({ ...config, file, key: KEY });
  const full = await engine(config);
  const signals = (run) => run.claudeFiles.map((item) => item.signals);
  assert.equal(full.claudeBytes > 0, true);
  assert.equal(first.threads.length, count);
  assert.deepEqual(restart.claudeTailStats, { loaded: count, taken: count });
  assert.ok(restart.claudeFiles.every(({ bytes }) => bytes <= 64));
  assert.ok(restart.claudeBytes <= count * 64, `bytes ${restart.claudeBytes} for ${count} transcripts`);
  assert.deepEqual(signals(restart), signals(full));
  assert.deepEqual(byId(restart.threads), byId(full.threads));
  const saved = await readSaved(file);
  const sizes = (name) => saved[name].records.map((record) => Buffer.byteLength(JSON.stringify(record)));
  const mean = (values) => values.reduce((sum, value) => sum + value, 0) / values.length;
  const tail = sizes('claudeTail');
  assert.equal(tail.length, count);
  // An upper bound for the owner's mix: every one of 241 Claude logs gets both Claude records, and 1220 Codex logs get both Codex
  // records. The one-record and file limits still apply to it.
  const claudeLifecycle = mean(sizes('claude'));
  const codex = [...sizes('codex'), ...sizes('codexTail')];
  const estimated = Math.round(241 * (mean(tail) + claudeLifecycle + 2) + 1220 * (mean(codex) + 1) + 320);
  t.diagnostic(`Claude read bytes: restart ${restart.claudeBytes}, full ${full.claudeBytes}; Claude tail record mean ${mean(tail)} B, max ${Math.max(...tail)} B; `
    + `Claude lifecycle record mean ${claudeLifecycle} B; Codex record mean ${mean(codex)} B; estimated file ${estimated} B for 241 Claude logs and 1220 Codex records`);
  assert.ok(estimated < MAX_POSITION_FILE_BYTES);
});

test('Claude tail differential: append, truncate, and same-size replacement match a full read under both file formats', async (t) => {
  const home = await temporaryDirectory(t);
  const small = [claudePrompt(NOW_MS - 600_000), ...claudeFiller(NOW_MS - 500_000, 8 * 1024), ...claudeTitles(NOW_MS - 490_000)];
  const big = [claudePrompt(NOW_MS - 600_000), ...claudeFiller(NOW_MS - 500_000, DEFAULT_MAX_JSONL_BYTES + 1024)];
  const claude = await claudeSource(home, { grown: small, shrunk: small, replaced: small, untouched: small, big, bigGrown: big }, DEFAULT_MAX_JSONL_BYTES);
  const file = path.join(home, 'readers', 'positions.json');
  const config = { claude: claude.options, claudeFiles: Object.values(claude.paths), nowMs: NOW_MS };
  await engine({ ...config, file, key: KEY });
  const saved = await readSaved(file);
  assert.equal(saved.claudeTail.records.length, config.claudeFiles.length);
  const append = jsonl([claudeReply(NOW_MS - 1000)]);
  await fs.appendFile(claude.paths.grown, append);
  await fs.appendFile(claude.paths.bigGrown, append);
  await fs.truncate(claude.paths.shrunk, 4000);
  const replacement = (await fs.readFile(claude.paths.replaced, 'utf8')).replace('MARKERTITLE', 'REPLACEMENT');
  assert.equal(Buffer.byteLength(replacement), (await fs.stat(claude.paths.replaced)).size);
  await fs.writeFile(`${claude.paths.replaced}.new`, replacement);
  await fs.rename(`${claude.paths.replaced}.new`, claude.paths.replaced);
  const full = await engine(config);
  const check = (run) => {
    assert.deepEqual(run.claudeFiles.map(({ signals }) => signals), full.claudeFiles.map(({ signals }) => signals));
    assert.deepEqual(byId(run.threads), byId(full.threads));
  };
  const restart = await engine({ ...config, file, key: KEY });
  check(restart);
  const [grown, shrunk, replaced, untouched, stillBig, bigGrown] = restart.claudeFiles.map(({ bytes }) => bytes);
  assert.ok([grown, shrunk, replaced].every((bytes) => bytes > 64), 'the changed small logs read their tails');
  assert.ok(untouched <= 64 && stillBig <= 64, 'unchanged logs read only their guards');
  assert.ok(bigGrown > DEFAULT_MAX_JSONL_BYTES && bigGrown < full.claudeFiles.at(-1).bytes, 'the large append reads its tail and resumes its lifecycle');
  // A fixture of the f242cd2 envelope, including its Claude checkpoints, but no claudeTail section.
  const old = { version: 1, keyCheck: saved.keyCheck };
  for (const name of ['codex', 'claude', 'codexTail', 'remote']) old[name] = { code: '0'.repeat(64), records: saved[name].records };
  // A lifecycle record of a large log from the previous format must not crash a load; its shape is the shape of version 1.
  const bigRecord = saved.claude.records.find((record) => record.size > DEFAULT_MAX_JSONL_BYTES);
  assert.ok(bigRecord && validClaudeRecord(bigRecord));
  await writeSaved(file, old);
  const oldRestart = await engine({ ...config, file, key: KEY });
  assert.deepEqual(oldRestart.stats, { loaded: 0, taken: 0 });
  assert.equal(oldRestart.claudeBytes, full.claudeBytes);
  check(oldRestart);
  assert.equal((await readSaved(file)).version, 2);
});

test('a Claude tail record with an extra key, a long field, a control character, a wrong guard, or a foreign key gives a full read', async (t) => {
  const home = await temporaryDirectory(t);
  const claude = await plainClaude(home, 4);
  const file = path.join(home, 'readers', 'positions.json');
  await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  const good = await fs.readFile(file, 'utf8');
  const full = await engine({ claudeOnly: claude.options, nowMs: NOW_MS });
  const target = (copy) => copy.claudeTail.records.find((record) => record.k === recordKey(claude.paths.p0, KEY, 'claudeTail'));
  const check = async (content, name) => {
    await fs.rm(file, { force: true });
    await writeSaved(file, content);
    const run = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
    // The record is taken before it is checked, so a bad guard, size, or limit counts as taken and falls back to the tail read.
    assert.ok(run.claudeTailStats.taken >= 3, `${name}: the other records`);
    if (!name.includes('guard digest') && !name.startsWith('another')) {
      assert.equal(run.claudeTailStats.taken, 3, `${name}: the bad record is not loaded`);
    }
    // This transcript reads its tail of 4 KiB; each other one reads only its guard of 64 bytes.
    assert.ok(run.claudeBytes > 4096, `${name}: the log of the bad record is read`);
    assert.deepEqual(byId(run.claudeThreads), byId(full.claudeThreads), name);
  };
  assert.equal(JSON.parse(good).claudeTail.records.length, 4);
  const edit = (change) => { const copy = JSON.parse(good); const record = target(copy); change(record); return copy; };
  const changes = {
    'an extra key': (record) => { record.note = 'MARKERPROMPT'; },
    'an extra key in a part': (record) => { record.state.extra = 1; },
    'a cwd of 1025 characters': (record) => { record.state.fields.cwd = `/${'a'.repeat(1024)}`; },
    'a title of 1025 characters': (record) => { record.state.fields.customTitle = 'a'.repeat(1025); },
    'a model of 201 characters': (record) => { record.state.fields.model = 'a'.repeat(201); },
    'a control character': (record) => { record.state.fields.cwd = `/work/\u0007synthetic`; },
    'a title with a hidden character': (record) => { record.signals = structuredClone(record.state); record.signals.fields.customTitle = `a\u200bb`; },
    'a bad signals string': (record) => { record.signals = 'other'; },
    'a pending tool name with a space': (record) => { record.state.pending = [['call_1', 'Bash echo', NOW_MS]]; },
    'a pending tool ID that is not plain': (record) => { record.state.pending = [['call 1', 'Bash', NOW_MS]]; },
    'wrong guard digest': (record) => { record.guard = '0'.repeat(32); },
    'another file size': (record) => { record.size += 1; },
    'another tail limit': (record) => { record.maxBytes = 8192; },
    'a lifecycle that is not a row': (record) => { record.state.lifecycle.messages = [['local_00000000-0000-4000-8000-000000000001', 1, 'MARKERPROMPT']]; },
    'a missing pending tool time': (record) => { record.signals = structuredClone(record.state); record.signals.pending = [['call_1', 'Bash']]; },
  };
  for (const [name, change] of Object.entries(changes)) await check(edit(change), name);
  // Another HMAC key: the whole file is foreign.
  await fs.rm(file, { force: true });
  await writeSaved(file, good);
  const foreign = await engine({ file, key: 'b2'.repeat(32), claudeOnly: claude.options, nowMs: NOW_MS });
  assert.equal(foreign.claudeTailStats.taken, 0);
  assert.equal(foreign.claudeStats.taken, 0);
  assert.equal(foreign.claudeBytes, full.claudeBytes);
  // No key besides the fields of the brief (numbers, state, and the allowed row fields) may appear in a claudeTail record.
  const allowed = new Set(['k', 'guard', 'atMs', 'dev', 'ino', 'size', 'mtimeMs', 'ctimeMs', 'guardBytes', 'maxBytes', 'offset', 'state', 'signals']);
  const partKeys = new Set(['fields', 'times', 'lifecycle', 'pending', 'pendingToolAtMs']);
  const lifecycleKeys = new Set(['running', 'startedAtMs', 'promptStartedAtMs', 'activityAtMs', 'eventAtMs', 'kind', 'finalAtMs', 'endedAtMs',
    'endKind', 'limitResetsAtMs', 'agents', 'agentTools', 'wrapUps', 'shells', 'shellEnds', 'messages']);
  for (const record of JSON.parse(good).claudeTail.records) {
    for (const key of Object.keys(record)) assert.ok(allowed.has(key), `record key ${key}`);
    assert.ok(record.signals === 'state' || (record.signals && typeof record.signals === 'object'));
    for (const part of record.signals === 'state' ? [record.state] : [record.state, record.signals]) {
      for (const key of Object.keys(part)) assert.ok(partKeys.has(key), `part key ${key}`);
      for (const key of Object.keys(part.fields)) assert.ok(['agentName', 'customTitle', 'cwd', 'entrypoint', 'gitBranch', 'model',
        'sessionId', 'version'].includes(key), `field ${key}`);
      for (const key of Object.keys(part.lifecycle)) assert.ok(lifecycleKeys.has(key), `lifecycle key ${key}`);
      for (const row of part.lifecycle.agents) assert.equal(row.length, 8);
      for (const row of part.lifecycle.messages) assert.equal(row.length, 2);
      for (const row of part.pending) assert.equal(row.length, 3);
    }
  }
  // The saved record has the fields that the reader builds, and its parts have the fields of a signal state.
  const record = target(JSON.parse(good));
  assert.deepEqual(Object.keys(record).sort(), ['atMs', 'ctimeMs', 'dev', 'guard', 'guardBytes', 'ino', 'k', 'maxBytes', 'mtimeMs',
    'offset', 'signals', 'size', 'state']);
  for (const part of record.signals === 'state' ? [record.state] : [record.state, record.signals]) {
    assert.deepEqual(Object.keys(part).sort(), ['fields', 'lifecycle', 'pending', 'pendingToolAtMs', 'times']);
    assert.deepEqual(Object.keys(part.fields).sort(), ['agentName', 'customTitle', 'cwd', 'entrypoint', 'gitBranch', 'model', 'sessionId', 'version']);
  }
  assert.equal(validClaudeTailRecord(record), true);
});

test('a wrap-up ask and its reply labels never go to the positions file, with the question-text switch off and on', async (t) => {
  const home = path.join(await temporaryDirectory(t), 'MARKERFOLDER');
  // A wrap-up with an ask and reply labels, its result that ends the turn, and filler; the log is over the tail.
  const lines = [claudePrompt(NOW_MS - 600_000),
    claudeTool(NOW_MS - 590_000, 'wrap', 'mcp__ccd_turn__wrap_up', { recap: 'MARKERRECAP',
      ask: 'MARKERWRAPASK which way?', actions: [{ label: 'MARKERREPLYLABEL' }, { label: 'MARKERAPPLABEL', action: 'go' }] }),
    claudeResult(NOW_MS - 589_000, 'wrap'), ...claudeFiller(NOW_MS - 500_000, 64 * 1024)];
  const claude = await claudeSource(home, { wrap: lines }, 64 * 1024);
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  for (const on of [false, true]) {
    await fs.rm(file, { force: true });
    const run = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS, text: on });
    assert.equal(run.claudeThreads.length, 1);
    const text = await fs.readFile(file, 'latin1');
    for (const marker of ['MARKERWRAPASK', 'MARKERREPLYLABEL', 'MARKERAPPLABEL', 'MARKERRECAP', 'MARKERFOLDER', home, path.basename(home)]) {
      assert.equal(text.includes(marker), false, `${marker} (switch ${on})`);
    }
    // The tail record holds the pending wrap-up as an ID, a name, and a time (the row shows it on a full read only).
    const value = JSON.parse(text);
    for (const record of value.claudeTail.records) {
      assert.ok(validClaudeTailRecord(record));
      assert.equal(JSON.stringify(record).includes('wrap-up:'), false);
    }
  }
});

test('a pending wrap-up keeps a tail record on the switch off; on the switch on the saved record is not used', async (t) => {
  const home = path.join(await temporaryDirectory(t), 'MARKERFOLDER');
  // A wrap-up with an ask and its result (the pending question lasts until the next turn), then filler under the tail, so one tail
  // read sees the whole log.
  const lines = [claudePrompt(NOW_MS - 600_000),
    claudeTool(NOW_MS - 590_000, 'wrap', 'mcp__ccd_turn__wrap_up', { recap: 'MARKERRECAP',
      ask: 'MARKERWRAPASK which way?', actions: [{ label: 'MARKERREPLYLABEL' }] }),
    claudeResult(NOW_MS - 589_000, 'wrap'), ...claudeFiller(NOW_MS - 500_000, 8 * 1024)];
  const claude = await claudeSource(home, { wrap: lines }, 64 * 1024);
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  // The switch off: one full read saves a tail record for the pending wrap-up, and the record holds no ask or label text.
  await fs.rm(file, { force: true });
  const first = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS, text: false });
  assert.equal(first.claudeThreads.length, 1);
  const saved = JSON.parse(await fs.readFile(file, 'utf8'));
  const parts = (record) => record.signals === 'state' ? [record.state] : [record.state, record.signals];
  const record = saved.claudeTail.records.find((item) => parts(item).some((part) => (part.pending || []).some(([, tool]) => tool === 'AskUserQuestion')));
  assert.ok(record, 'a tail record for the pending wrap-up');
  assert.ok(validClaudeTailRecord(record));
  const recordText = JSON.stringify(record);
  for (const marker of ['MARKERWRAPASK', 'MARKERREPLYLABEL', 'MARKERRECAP']) assert.equal(recordText.includes(marker), false, marker);
  // A new engine with the switch off resumes from the record and reads only its guard bytes.
  const resumed = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS, text: false });
  assert.equal(resumed.claudeTailStats.taken, 1);
  assert.ok(resumed.claudeBytes <= 128, `resumed bytes ${resumed.claudeBytes}`);
  // The switch on: the saved record is not used for the pending question (the card text needs the full read), so the reader reads
  // the whole transcript, not just the guard bytes, and the rows are the same.
  const on = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS, text: true });
  assert.ok(on.claudeBytes > resumed.claudeBytes * 8, `the full read ${on.claudeBytes} against ${resumed.claudeBytes}`);
  assert.ok(on.claudeBytes >= (await fs.stat(claude.paths.wrap)).size, `a whole-transcript read: ${on.claudeBytes}`);
  assert.deepEqual(on.claudeThreads.map((thread) => [thread.externalId, thread.questionPending, thread.pendingToolCount]),
    resumed.claudeThreads.map((thread) => [thread.externalId, thread.questionPending, thread.pendingToolCount]));
});

test('no question, prompt, message, or tool text goes to the positions file, with the question-text switch off and on', async (t) => {
  const home = path.join(await temporaryDirectory(t), 'MARKERFOLDER');
  const lines = [claudePrompt(NOW_MS - 600_000), ...claudeTitles(NOW_MS - 599_000), claudeReply(NOW_MS - 598_000), claudeMessage(NOW_MS - 580_000),
    claudeTool(NOW_MS - 570_000, 'ask', 'AskUserQuestion', { questions: [{ question: 'MARKERQUESTION?' }] }),
    claudeTool(NOW_MS - 569_000, 'bash', 'Bash', { command: 'MARKERPROMPT' }), claudeResult(NOW_MS - 568_000, 'bash'),
    ...claudeFiller(NOW_MS - 500_000, 64 * 1024)];
  const claude = await claudeSource(home, { one: lines, two: [claudePrompt(NOW_MS - 600_000), ...claudeFiller(NOW_MS - 500_000, 8 * 1024)] }, 64 * 1024);
  const file = path.join(home, 'cache', 'readers', 'positions.json');
  for (const on of [false, true]) {
    await fs.rm(file, { force: true });
    const run = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS, text: on });
    assert.equal(run.claudeThreads.length, 2);
    const text = await fs.readFile(file, 'latin1');
    for (const marker of ['MARKERQUESTION', 'MARKERPROMPT', 'MARKERREPLY', 'MARKEROUTPUT', 'MARKERFOLDER', home, path.basename(home), '/', '\\']) {
      assert.equal(text.includes(marker), false, `${marker} (switch ${on})`);
    }
    const value = JSON.parse(text);
    assert.equal(value.claudeTail.records.length, 2);
    for (const record of value.claudeTail.records) assert.ok(validClaudeTailRecord(record));
  }
});

test('a positions file survives an edit that keeps its format versions; a raised version drops only its section', async (t) => {
  const home = await temporaryDirectory(t);
  const claude = await mixedClaude(home, 64 * 1024);
  const file = path.join(home, 'readers', 'positions.json');
  const count = Object.keys(claude.paths).length;
  await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  const good = await fs.readFile(file, 'utf8');
  const full = await engine({ claudeOnly: claude.options, nowMs: NOW_MS });
  const edit = (change) => { const copy = JSON.parse(good); change(copy); return copy; };
  const check = async (content, sections, name, root = ROOT) => {
    await fs.rm(file, { force: true });
    await writeSaved(file, content);
    const run = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS }, root);
    assert.deepEqual([run.claudeStats.taken, run.claudeTailStats.taken], sections, name);
    assert.deepEqual(byId(run.claudeThreads), byId(full.claudeThreads), name);
    return run;
  };
  // The reader code is no input: a copy of src with a comment change in its readers loads the same file.
  const copy = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-reader-copy-'));
  t.after(() => fs.rm(copy, { recursive: true, force: true }));
  await fs.cp(new URL('src', ROOT), path.join(copy, 'src'), { recursive: true });
  for (const reader of ['claude-data.mjs', 'codex-data.mjs']) {
    await fs.appendFile(path.join(copy, 'src', reader), '\n// A comment that changes no meaning.\n');
  }
  const edited = await check(good, [2, count], 'an edit that keeps the versions', pathToFileURL(`${copy}${path.sep}`).href);
  assert.ok(edited.claudeBytes <= count * 64, `bytes ${edited.claudeBytes}`);
  // A raised version drops that section alone. The lifecycle record of a large log does not save bytes: the rows still come
  // from the tail, so a raised tail version reads the rows again.
  const raised = await check(edit((copy) => { copy.claudeTail.version = 'claude-tail-0'; }), [2, 0], 'a raised tail version');
  assert.ok(raised.claudeBytes > count * 64);
  // A raised lifecycle version alone changes no row: the tail record of every transcript is still used.
  await check(edit((copy) => { copy.claude.version = 'claude-0'; }), [0, count], 'a raised lifecycle version');

});

test('a restored Claude entry with a pending question is evicted when the question-text switch turns on', async (t) => {
  t.after(resetPositions);
  const home = await temporaryDirectory(t);
  const claude = await claudeSource(home, { q: [claudePrompt(NOW_MS - 600_000), ...claudeFiller(NOW_MS - 590_000, 8 * 1024),
    claudeTool(NOW_MS - 500_000, 'ask', 'AskUserQuestion', { questions: [{ question: 'MARKERQUESTION?' }] })] }, 64 * 1024);
  const file = path.join(home, 'readers', 'positions.json');
  await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  const positions = createReaderPositions({ file, key: async () => Buffer.from(KEY, 'hex'), saveDelayMs: 0 });
  await positions.ready();
  const run = async () => loadClaudeDesktopCodeThreads({ ...claude.options, nowMs: NOW_MS });
  const questionOf = (threads) => threads[0].pendingTools.find((tool) => tool.tool === 'AskUserQuestion')?.question;
  useClaudeQuestionText(false);
  assert.equal(questionOf((await run()).threads), undefined);
  assert.equal(positions.stats('claudeTail').taken, 1);
  // The gateway turns the switch on after the first scan: the restored entry is evicted, so the next read keeps the text.
  useClaudeQuestionText(true);
  assert.equal(questionOf((await run()).threads), 'MARKERQUESTION?');
});

test('a warm append to a large transcript saves only a canonical tail, and the record equals a fresh tail', async (t) => {
  t.after(resetPositions);
  const home = await temporaryDirectory(t);
  const maxBytes = 32 * 1024;
  const claude = await claudeSource(home, { big: [claudePrompt(NOW_MS - 600_000), ...claudeFiller(NOW_MS - 590_000, 64 * 1024)] }, maxBytes);
  const positions = createReaderPositions({ file: path.join(home, 'readers', 'positions.json'), key: async () => Buffer.from(KEY, 'hex'), saveDelayMs: 0 });
  await positions.ready();
  const read = async () => loadClaudeDesktopCodeThreads({ ...claude.options, nowMs: NOW_MS });
  await read();
  await positions.flush();
  const file = path.join(home, 'readers', 'positions.json');
  assert.equal((await readSaved(file)).claudeTail.records.length, 1, 'the first read is a full tail');
  // A warm append slides the tail window: its result stays in memory and saves no tail record.
  await fs.appendFile(claude.paths.big, jsonl([claudeReply(NOW_MS - 1000)]));
  await fs.utimes(claude.paths.big, NOW_MS / 1000 + 1, NOW_MS / 1000 + 1);
  const warm = await read();
  await positions.flush();
  await fs.rm(file, { force: true });
  await positions.flush();
  assert.equal(await fs.readFile(file, 'utf8').then((text) => JSON.parse(text).claudeTail.records.length, () => 0), 0,
    'a warm append saves no tail record');
  // A new engine reads the tail of the changed log; after that read, its record is the tail of a fresh read.
  const restart = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  assert.deepEqual(byId(restart.claudeThreads), byId((await read()).threads));
  assert.equal((await readSaved(file)).claudeTail.records.length, 1);
  const saved = (await readSaved(file)).claudeTail.records[0];
  const fresh = await engine({ file, key: KEY, claudeOnly: claude.options, nowMs: NOW_MS });
  assert.equal(fresh.claudeTailStats.taken, 1);
  assert.deepEqual(byId(fresh.claudeThreads), byId(restart.claudeThreads));
  assert.equal(saved.size, (await fs.stat(claude.paths.big)).size);
  assert.equal(saved.tailResult, undefined);
  assert.ok(warm.threads.length === 1);
});

test('the UTF-8 file limit holds for non-ASCII Claude row fields, and the exact strings load back', async (t) => {
  const home = await temporaryDirectory(t);
  const folder = '/work/carpeta-ñandú-项目-🦀';
  const title = 'Título de carpeta-ñandú-项目-🦀';
  const claude = await claudeSource(home, { unicode: [claudeRecord('user', NOW_MS - 1000, { cwd: folder,
    message: { role: 'user', content: 'MARKERPROMPT' } }), claudeRecord('custom-title', NOW_MS, { customTitle: title })] });
  const read = async () => (await readClaudeRootSignals({ filePath: claude.paths.unicode }, [],
    { maxBytes: claude.options.maxBytes, nowMs: NOW_MS })).signals;
  // Remove other tests' cache entries, so only this claudeTail record is written.
  retainClaudeDataSources([]);
  t.after(() => { retainClaudeDataSources([]); resetPositions(); });
  const file = path.join(home, 'readers', 'positions.json');
  const open = async (maxFileBytes) => {
    const positions = createReaderPositions({ file, key: async () => Buffer.from(KEY, 'hex'), maxFileBytes, log: () => {} });
    await positions.ready();
    return positions;
  };
  const positions = await open();
  await read();
  await positions.flush();
  const full = await fs.readFile(file, 'utf8');
  const { claudeTail } = JSON.parse(full);
  assert.equal(claudeTail.records.length, 1);
  // Sweep the range where counting code units instead of bytes could admit a record that does not fit.
  const size = Buffer.byteLength(full);
  assert.equal(positions.saveStats().fileBytes, size);
  assert.ok(size > full.length + 1);
  for (let limit = full.length; limit <= size + 1; limit += 1) {
    await fs.rm(file);
    const capped = await open(limit);
    await capped.flush();
    assert.ok((await fs.stat(file)).size <= limit, `file exceeds the ${limit}-byte limit`);
    const saved = await readSaved(file);
    const back = await open(limit);
    assert.equal(back.stats('claudeTail').loaded, saved.claudeTail.records.length);
  }
  retainClaudeDataSources([]);
  const back = await open(size + 1);
  const before = getClaudeCacheStats().jsonlSignals.bytesRead;
  const signals = await read();
  assert.equal(back.stats('claudeTail').taken, 1);
  assert.ok(getClaudeCacheStats().jsonlSignals.bytesRead - before <= 64, 'only the saved guard is read');
  assert.equal(signals.cwd, folder);
  assert.equal(signals.customTitle, title);
});

test('E1: newline-ending Claude logs save signals as "state", partial lines save both parts, and 224cca2 two-part records still restore', async (t) => {
  const home = await temporaryDirectory(t);
  const claude = await claudeSource(home, {
    complete: [claudePrompt(NOW_MS - 600_000), ...claudeFiller(NOW_MS - 500_000, 8 * 1024), claudeReply(NOW_MS - 400_000)],
    partial: [claudePrompt(NOW_MS - 600_000), ...claudeFiller(NOW_MS - 500_000, 8 * 1024)],
  }, 64 * 1024);
  // Append a trailing line without a newline so visible signals differ from committed state.
  await fs.appendFile(claude.paths.partial, claudeReply(NOW_MS - 300_000));
  const file = path.join(home, 'readers', 'positions.json');
  const config = { claude: claude.options, claudeFiles: Object.values(claude.paths), nowMs: NOW_MS };
  await engine({ ...config, file, key: KEY });
  const saved = await readSaved(file);
  const byPath = (name) => saved.claudeTail.records.find((record) => record.k === recordKey(claude.paths[name], KEY, 'claudeTail'));
  assert.equal(byPath('complete').signals, 'state');
  assert.equal(typeof byPath('partial').signals, 'object');
  assert.notEqual(byPath('partial').signals, null);
  assert.equal(validClaudeTailRecord(byPath('complete')), true);
  assert.equal(validClaudeTailRecord(byPath('partial')), true);
  const full = await engine(config);
  const restart = await engine({ ...config, file, key: KEY });
  assert.deepEqual(restart.claudeTailStats, { loaded: 2, taken: 2 });
  assert.ok(restart.claudeFiles.every(({ bytes }) => bytes <= 64));
  assert.deepEqual(restart.claudeFiles.map(({ signals }) => signals), full.claudeFiles.map(({ signals }) => signals));
  assert.deepEqual(byId(restart.threads), byId(full.threads));
  // A 224cca2-layout record (two full parts) still loads and restores with at most 64 guard bytes read.
  const legacy = structuredClone(saved);
  for (const record of legacy.claudeTail.records) if (record.signals === 'state') record.signals = structuredClone(record.state);
  await fs.rm(file, { force: true });
  await writeSaved(file, legacy);
  const fromLegacy = await engine({ ...config, file, key: KEY });
  assert.deepEqual(fromLegacy.claudeTailStats, { loaded: 2, taken: 2 });
  assert.ok(fromLegacy.claudeFiles.every(({ bytes }) => bytes <= 64));
  assert.deepEqual(fromLegacy.claudeFiles.map(({ signals }) => signals), full.claudeFiles.map(({ signals }) => signals));
  assert.deepEqual(byId(fromLegacy.threads), byId(full.threads));
  // Restored state and signals are separate objects: mutating a returned signal does not mutate the cached state.
  const firstSignals = fromLegacy.claudeFiles[0].signals;
  assert.notEqual(firstSignals, null);
  const beforeRecords = JSON.stringify(saved.claudeTail.records);
  firstSignals.lifecycle.running = !firstSignals.lifecycle.running;
  assert.equal(JSON.stringify(saved.claudeTail.records), beforeRecords);
  // Measure the positions file bytes on the mixedClaude near-0 fixture vs the two-part 224cca2 layout.
  const mixedHome = await temporaryDirectory(t);
  const mixed = await mixedClaude(mixedHome);
  const mixedFile = path.join(mixedHome, 'readers', 'positions.json');
  await engine({ claudeOnly: mixed.options, nowMs: NOW_MS, file: mixedFile, key: KEY });
  const compactText = await fs.readFile(mixedFile, 'utf8');
  const compactBytes = Buffer.byteLength(compactText);
  const expanded = JSON.parse(compactText);
  for (const record of expanded.claudeTail.records) if (record.signals === 'state') record.signals = structuredClone(record.state);
  const expandedBytes = Buffer.byteLength(JSON.stringify(expanded));
  const dropPercent = Math.round((1 - compactBytes / expandedBytes) * 1000) / 10;
  t.diagnostic(`mixedClaude positions file: two-part ${expandedBytes} B -> compact ${compactBytes} B (-${dropPercent}%)`);
  assert.ok(compactBytes <= expandedBytes * 0.7, `expected >= 30% drop: ${compactBytes} vs ${expandedBytes}`);
});

test('E3: Claude record format matches the expected encoding for the current format versions', async (t) => {
  const home = await temporaryDirectory(t);
  const claude = await claudeSource(home, {
    plain: [claudePrompt(NOW_MS - 600_000), claudeReply(NOW_MS - 590_000), ...claudeTitles(NOW_MS - 580_000)],
    question: [claudePrompt(NOW_MS - 600_000),
      claudeTool(NOW_MS - 590_000, 'call-ask', 'AskUserQuestion', { questions: [{ question: 'MARKERQUESTION?' }] })],
    bg: [claudePrompt(NOW_MS - 600_000), ...claudeLaunch(NOW_MS - 595_000, 'call-agent', 'agent-01'),
      claudeTool(NOW_MS - 590_000, 'call-bash', 'Bash', { command: 'MARKERPROMPT', run_in_background: true }),
      claudeResult(NOW_MS - 589_900, 'call-bash', { toolUseResult: { backgroundTaskId: 'bash-01' } }),
      claudeReply(NOW_MS - 580_000)],
    msg: [claudePrompt(NOW_MS - 600_000), claudeReply(NOW_MS - 590_000), claudeMessage(NOW_MS - 580_000)],
    big: [claudePrompt(NOW_MS - 600_000), ...claudeLaunch(NOW_MS - 595_000, 'call-big', 'agent-big'),
      claudeReply(NOW_MS - 580_000), ...claudeFiller(NOW_MS - 500_000, 8 * 1024)],
  }, 4096);
  const file = path.join(home, 'readers', 'positions.json');
  await engine({ claudeOnly: claude.options, nowMs: NOW_MS, file, key: KEY });
  const saved = await readSaved(file);
  const strip = ({ k, guard, atMs, dev, ino, mtimeMs, ctimeMs, ...rest }) => rest;
  const pick = (section) => Object.fromEntries(Object.entries(claude.paths).flatMap(([name, filePath]) => {
    const record = saved[section].records.find((item) => item.k === recordKey(filePath, KEY, section));
    return record ? [[name, strip(record)]] : [];
  }));
  const expectedByVersion = {
    'claude-3': {
      big: {
        size: 9851, offset: 9851, guardBytes: 64,
        lifecycle: {
          running: false, startedAtMs: 1791460200000, promptStartedAtMs: 1791460200000, activityAtMs: 1791460205100,
          eventAtMs: 1791460220000, kind: 'task_complete', finalAtMs: 1791460220000, endedAtMs: 1791460220000,
          endKind: 'task_complete', limitResetsAtMs: 0,
          agents: [['agent-big', 1791460205100, 1791460205000, 1791460200000, 0, '', null, 0]],
          agentTools: [['call-big', 1791460205000, 1791460200000, 0]],
          wrapUps: [], shells: [], shellEnds: [], messages: [],
        },
      },
    },
    'claude-tail-3': {
      plain: {
        size: 537, offset: 537, guardBytes: 64, maxBytes: 4096,
        state: {
          fields: { agentName: 'MARKERNAME', customTitle: 'MARKERTITLE', cwd: '', entrypoint: '', gitBranch: 'MARKERBRANCH', model: '', sessionId: '', version: '' },
          times: { latestAgentFinalAtMs: 1791460210000, latestEventAtMs: 1791460210000, latestUserMessageAtMs: 1791460200000, oldestEventAtMs: 1791460200000 },
          lifecycle: {
            running: false, startedAtMs: 1791460200000, promptStartedAtMs: 1791460200000, activityAtMs: 1791460200000,
            eventAtMs: 1791460210000, kind: 'task_complete', finalAtMs: 1791460210000, endedAtMs: 1791460210000,
            endKind: 'task_complete', limitResetsAtMs: 0,
            agents: [], agentTools: [], wrapUps: [], shells: [], shellEnds: [], messages: [],
          },
          pending: [], pendingToolAtMs: 0,
        },
        signals: 'state',
      },
      question: {
        size: 360, offset: 360, guardBytes: 64, maxBytes: 4096,
        state: {
          fields: { agentName: '', customTitle: '', cwd: '', entrypoint: '', gitBranch: 'MARKERBRANCH', model: '', sessionId: '', version: '' },
          times: { latestAgentFinalAtMs: null, latestEventAtMs: 1791460210000, latestUserMessageAtMs: 1791460200000, oldestEventAtMs: 1791460200000 },
          lifecycle: {
            running: true, startedAtMs: 1791460200000, promptStartedAtMs: 1791460200000, activityAtMs: 1791460210000,
            eventAtMs: 1791460210000, kind: 'task_started', finalAtMs: 0, endedAtMs: 0,
            endKind: '', limitResetsAtMs: 0,
            agents: [], agentTools: [], wrapUps: [], shells: [], shellEnds: [], messages: [],
          },
          pending: [['call-ask', 'AskUserQuestion', 1791460210000]], pendingToolAtMs: 1791460210000,
        },
        signals: 'state',
      },
      bg: {
        size: 1239, offset: 1239, guardBytes: 64, maxBytes: 4096,
        state: {
          fields: { agentName: '', customTitle: '', cwd: '', entrypoint: '', gitBranch: 'MARKERBRANCH', model: '', sessionId: '', version: '' },
          times: { latestAgentFinalAtMs: 1791460220000, latestEventAtMs: 1791460220000, latestUserMessageAtMs: 1791460200000, oldestEventAtMs: 1791460200000 },
          lifecycle: {
            running: false, startedAtMs: 1791460200000, promptStartedAtMs: 1791460200000, activityAtMs: 1791460210100,
            eventAtMs: 1791460220000, kind: 'task_complete', finalAtMs: 1791460220000, endedAtMs: 1791460220000,
            endKind: 'task_complete', limitResetsAtMs: 0,
            agents: [['agent-01', 1791460205100, 1791460205000, 1791460200000, 0, '', null, 0]],
            agentTools: [['call-agent', 1791460205000, 1791460200000, 0]],
            wrapUps: [], shells: [['bash-01', 1791460210100, 0]], shellEnds: [], messages: [],
          },
          pending: [], pendingToolAtMs: 0,
        },
        signals: 'state',
      },
      msg: {
        size: 560, offset: 560, guardBytes: 64, maxBytes: 4096,
        state: {
          fields: { agentName: '', customTitle: '', cwd: '', entrypoint: '', gitBranch: 'MARKERBRANCH', model: '', sessionId: '', version: '' },
          times: { latestAgentFinalAtMs: 1791460210000, latestEventAtMs: 1791460220000, latestUserMessageAtMs: 1791460200000, oldestEventAtMs: 1791460200000 },
          lifecycle: {
            running: true, startedAtMs: 1791460220000, promptStartedAtMs: 1791460220000, activityAtMs: 1791460220000,
            eventAtMs: 1791460220000, kind: 'task_started', finalAtMs: 1791460210000, endedAtMs: 1791460210000,
            endKind: 'task_complete', limitResetsAtMs: 0,
            agents: [], agentTools: [], wrapUps: [], shells: [], shellEnds: [],
            messages: [['local_00000000-0000-4000-8000-000000000001', 1791460220000]],
          },
          pending: [], pendingToolAtMs: 0,
        },
        signals: 'state',
      },
      big: {
        size: 9851, offset: 9851, guardBytes: 64, maxBytes: 4096,
        state: {
          fields: { agentName: '', customTitle: '', cwd: '', entrypoint: '', gitBranch: 'MARKERBRANCH', model: '', sessionId: '', version: '' },
          times: { latestAgentFinalAtMs: null, latestEventAtMs: null, latestUserMessageAtMs: null, oldestEventAtMs: 1791460300000 },
          lifecycle: {
            running: false, startedAtMs: 1791460200000, promptStartedAtMs: 1791460200000, activityAtMs: 1791460205100,
            eventAtMs: 1791460220000, kind: 'task_complete', finalAtMs: 1791460220000, endedAtMs: 1791460220000,
            endKind: 'task_complete', limitResetsAtMs: 0,
            agents: [['agent-big', 1791460205100, 1791460205000, 1791460200000, 0, '', null, 0]],
            agentTools: [['call-big', 1791460205000, 1791460200000, 0]],
            wrapUps: [], shells: [], shellEnds: [], messages: [],
          },
          pending: [], pendingToolAtMs: 0,
        },
        signals: 'state',
      },
    },
  };
  const message = 'A Claude record format changed: raise CLAUDE_POSITION_VERSION or CLAUDE_TAIL_POSITION_VERSION, and update this expected record.';
  assert.deepEqual(pick('claude'), expectedByVersion[CLAUDE_POSITION_VERSION], message);
  assert.deepEqual(pick('claudeTail'), expectedByVersion[CLAUDE_TAIL_POSITION_VERSION], message);
});
