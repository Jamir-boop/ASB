import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import net from 'node:net';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { mkdtemp, mkdir, writeFile, readFile, rm, stat, symlink, utimes } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import vm from 'node:vm';
import { defaultClaudeAppDir, normalizeClaudeDesktopCodeSession, loadClaudeDesktopCodeThreads, parseClaudeJsonlSignals } from '../src/claude-data.mjs';
import { loadCodexDashboard, readThreads, discoverCodexStateDatabase, parseRolloutSignals, readRolloutSignals, getCodexCacheStats, codexNativeReadStatus } from '../src/codex-data.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer, loadSwitchboardDashboard, localMachineName, openSwitchboardThread, switchboardStatus, switchboardWatchPaths, PendingTracker,
  isSwitchboardRoot, MUTE_DURATIONS_MS, OFFLINE_MEMBER, resolveSessionMessages, sessionMessageKeys } from '../src/switchboard.mjs';
import { BIT_INPUT, soundBits } from '../src/asb-sounds.mjs';
import { defaultOpenCodeStateDir } from '../src/opencode-data.mjs';
import { AppSourceRegistry } from '../src/app-sources.mjs';
import { CLI_SESSION_IDS } from '../src/session-targets.mjs';

const id = '123e4567-e89b-12d3-a456-426614174000';
const localId = `local_${id}`;
const now = Date.parse('2026-10-07T14:00:00Z');
const jsonl = (events) => events.map(JSON.stringify).join('\n');
async function temp(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-test-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}
function codexDatabase(databasePath) {
  const database = new DatabaseSync(databasePath);
  database.exec(`create table threads (
    id text primary key, rollout_path text, created_at integer, updated_at integer,
    created_at_ms integer, updated_at_ms integer, source text, model_provider text,
    cwd text, title text, sandbox_policy text, approval_mode text, tokens_used integer,
    archived integer, git_sha text, git_branch text, git_origin_url text, cli_version text,
    first_user_message text, agent_nickname text, agent_role text, memory_mode text,
    model text, reasoning_effort text, name text, is_pinned integer, thread_source text,
    originator text, agent_path text, creator_account_id text, creator_user_id text
  );`);
  return database;
}

test('Linux Claude uses the XDG directory and opens the original local session', async () => {
  assert.equal(defaultClaudeAppDir('linux', '/home/test', {}), '/home/test/.config/Claude');
  assert.equal(defaultClaudeAppDir('linux', '/home/test', { XDG_CONFIG_HOME: '/config' }), '/config/Claude');
  assert.equal(defaultClaudeAppDir('darwin', '/Users/test', {}), '/Users/test/Library/Application Support/Claude');
  const thread = normalizeClaudeDesktopCodeSession({ sessionId: localId, cliSessionId: id, title: 'One task' }, {}, now);
  assert.equal(thread.appDeepLink, `claude://code/continue?session=${localId}`);
  const calls = [];
  const row = buildSwitchboardDashboard([thread], [], now).threads[0];
  const result = await openSwitchboardThread(row, { platform: 'linux', runCommand: async (...args) => { calls.push(args); return {}; } });
  assert.equal(result.opened, true);
  assert.equal(calls[0][0], 'xdg-open');
  assert.deepEqual(calls[0][1], [`claude://code/continue?session=${localId}`]);
  const legacy = normalizeClaudeDesktopCodeSession({ sessionId: 'local_legacy', cliSessionId: id }, {}, now);
  assert.equal(legacy.appDeepLink, `claude://resume?session=${id}`);
  assert.equal(buildSwitchboardDashboard([legacy], [], now).threads[0].canOpen, false);
});

test('the board keeps Claude CLI IDs only in memory for its reference binder', () => {
  const cli = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
  const prior1 = 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
  const prior2 = 'dddddddd-dddd-4ddd-8ddd-dddddddddddd';
  const ids = { cliSessionId: cli, priorCliSessionIds: [prior1, prior2] };
  const rows = buildSwitchboardDashboard([
    { id: 'desktop-row', externalId: localId, provider: 'claude-desktop-code', ...ids },
    { id: 'cache-row', externalId: 'cse_synthetic', provider: 'claude-desktop-code', source: 'claude-remote-cache', ...ids },
    { id, provider: 'codex', ...ids },
  ], [], now).threads;
  const desktop = rows.find((row) => row.id === 'desktop-row');
  assert.deepEqual(desktop[CLI_SESSION_IDS], [cli, prior1, prior2]);
  assert.equal(Object.getOwnPropertyDescriptor(desktop, CLI_SESSION_IDS).enumerable, false);
  for (const row of rows) {
    const json = JSON.stringify(row);
    for (const value of [cli, prior1, prior2]) assert.equal(json.includes(value), false);
    if (row !== desktop) assert.equal(Object.hasOwn(row, CLI_SESSION_IDS), false);
  }
});

test('Claude recursively reads local metadata, keeps archives, and deduplicates CLI IDs', async (t) => {
  const dir = await temp(t);
  const sessions = path.join(dir, 'app', 'claude-code-sessions', 'nested');
  await mkdir(sessions, { recursive: true });
  await writeFile(path.join(sessions, 'local_one.json'), JSON.stringify({ sessionId: localId, cliSessionId: id, title: 'Older', lastActivityAt: now - 1000 }));
  await writeFile(path.join(sessions, 'local_two.json'), JSON.stringify({ sessionId: localId, cliSessionId: id, title: 'Newest', isArchived: true, lastActivityAt: now + 100_000 }));
  for (const filename of ['local_one.json', 'local_two.json']) await utimes(path.join(sessions, filename), now / 1000, now / 1000);
  await writeFile(path.join(sessions, 'ignored.json'), JSON.stringify({ sessionId: 'private', cliSessionId: 'other' }));
  const result = await loadClaudeDesktopCodeThreads({ appDir: path.join(dir, 'app'), projectsDir: path.join(dir, 'projects'), nowMs: now });
  assert.equal(result.threads.length, 1);
  assert.equal(result.threads[0].title, 'Newest');
  assert.equal(result.threads[0].archived, true);
  assert.equal(buildSwitchboardDashboard(result.threads, [], now).threads[0].state, 'unknown');
});

test('states use lifecycle and transcript signals, never archive or timestamp alone', () => {
  const started = parseRolloutSignals(jsonl([{ timestamp: new Date(now - 1000).toISOString(), payload: { type: 'task_started' } }]));
  assert.equal(switchboardStatus({ lifecycleRunning: started.agentRunning, agentActivityAtMs: started.agentActivityAtMs }, now).state, 'working');
  for (const type of ['task_complete', 'turn_aborted']) {
    const ended = parseRolloutSignals(jsonl([{ timestamp: new Date(now).toISOString(), payload: { type } }]));
    assert.equal(switchboardStatus({ lifecycleRunning: ended.agentRunning, latestUserMessageAtMs: now }, now).state, 'idle');
  }
  assert.equal(switchboardStatus({ lifecycleRunning: true, agentActivityAtMs: now - 7 * 3_600_000 }, now).state, 'unknown');
  assert.equal(switchboardStatus({ archived: false, updatedAtMs: now }, now).state, 'unknown');
  assert.equal(switchboardStatus({ awaitingPermission: true }, now).state, 'waiting');
  const signals = parseClaudeJsonlSignals(jsonl([{ type: 'user', timestamp: new Date(now - 1000).toISOString(), message: { content: 'Run the project checks' } }]));
  const thread = normalizeClaudeDesktopCodeSession({ sessionId: localId }, { signals }, now);
  assert.equal(switchboardStatus(thread, now).state, 'working');
  signals.latestAgentFinalAtMs = now;
  assert.equal(switchboardStatus(normalizeClaudeDesktopCodeSession({ sessionId: localId }, { signals }, now), now).state, 'idle');
});

test('the board keeps root app/project data and excludes nested or internal agents', () => {
  const rows = buildSwitchboardDashboard([
    { id, provider: 'codex', title: 'Root', cwd: '/work/ASB', pinned: true },
    { id: 'child', provider: 'codex', isSubagent: true, parentThreadId: id },
    { id: 'nested', provider: 'codex', isSubagent: true, parentThreadId: 'child' },
    { id: 'internal', provider: 'codex', threadSource: 'subagent' },
    { id: 'review', provider: 'codex', threadSource: 'guardian_review' },
  ], [], now).threads;
  assert.equal(rows.length, 1);
  assert.equal(rows[0].subagentCount, 2);
  assert.equal(rows[0].projectName, 'ASB');
  assert.equal(rows[0].pinned, undefined);
});

test('Working start time uses the current Codex task or Claude request and stays zero without that signal', () => {
  const codex = parseRolloutSignals(jsonl([{ timestamp: new Date(now - 5_000).toISOString(), payload: { type: 'task_started' } }]));
  const claude = normalizeClaudeDesktopCodeSession({ sessionId: localId }, { signals: parseClaudeJsonlSignals(jsonl([
    { type: 'user', timestamp: new Date(now - 3_000).toISOString(), message: { content: 'Start' } },
  ])) }, now);
  const rows = buildSwitchboardDashboard([
    { id: 'codex', provider: 'codex', ...codex, lifecycleRunning: codex.agentRunning, goalCreatedAtMs: now - 50_000 },
    claude,
    { id: 'idle', provider: 'codex', lifecycleRunning: false, agentStartedAtMs: now - 5_000 },
    { id: 'unknown', provider: 'codex', lifecycleRunning: true, agentActivityAtMs: now - 7 * 3_600_000, agentStartedAtMs: now - 7 * 3_600_000 },
    { id: 'missing', provider: 'codex', lifecycleRunning: true, agentActivityAtMs: now, goalCreatedAtMs: now - 50_000 },
  ], [], now).threads;
  const byId = Object.fromEntries(rows.map((row) => [row.id, row]));
  const ordered = ['codex', claude.id, 'idle', 'unknown', 'missing'].map((identity) => byId[identity]);
  assert.deepEqual(ordered.map((row) => row.workingSinceMs), [now - 5_000, now - 3_000, 0, 0, 0]);
  assert.deepEqual(ordered.map((row) => row.state), ['working', 'working', 'idle', 'unknown', 'working']);
  assert.equal(buildSwitchboardDashboard([{ id, provider: 'codex', ...codex, lifecycleRunning: true }], [], now + 2_000).threads[0].workingSinceMs,
    byId.codex.workingSinceMs);
});

test('a Working row sends its turn start, the first scan time without one, and other states keep the exact time', () => {
  const updatedAtMs = 1_700_000_012_345;
  const threads = [
    { id: 'working', lifecycleRunning: true, agentActivityAtMs: updatedAtMs, agentStartedAtMs: updatedAtMs - 1000 },
    { id: 'no-start', lifecycleRunning: true, agentActivityAtMs: updatedAtMs },
    { id: 'idle', lifecycleRunning: false },
    { id: 'waiting', awaitingPermission: true },
    { id: 'unknown' },
  ].map((thread) => ({ provider: 'codex', updatedAtMs, ...thread }));
  const starts = new Map();
  const rows = Object.fromEntries(buildSwitchboardDashboard(threads, [], updatedAtMs, { machineId: '', machineName: 'Made-up' }, starts).threads.map((row) => [row.id, row]));
  assert.equal(rows.working.state, 'working');
  assert.equal(rows.working.updatedAtMs, updatedAtMs - 1000);
  assert.equal(rows.working.workingSinceMs, updatedAtMs - 1000);
  assert.deepEqual([rows['no-start'].state, rows['no-start'].workingSinceMs, rows['no-start'].updatedAtMs], ['working', 0, updatedAtMs]);
  assert.equal(rows.idle.state, 'idle');
  for (const id of ['idle', 'waiting', 'unknown']) assert.equal(rows[id].updatedAtMs, updatedAtMs);
  // A later scan keeps the first time; a row that stops working gets its real time, and the map forgets it.
  const later = (patch) => threads.map((thread) => ({ ...thread, updatedAtMs: updatedAtMs + 25_000, ...patch[thread.id] }));
  const next = buildSwitchboardDashboard(later({}), [], updatedAtMs + 25_000, { machineId: '', machineName: 'Made-up' }, starts).threads;
  assert.equal(next.find((row) => row.id === 'no-start').updatedAtMs, updatedAtMs);
  const stopped = buildSwitchboardDashboard(later({ 'no-start': { lifecycleRunning: false } }), [], updatedAtMs + 25_000, { machineId: '', machineName: 'Made-up' }, starts).threads;
  assert.deepEqual(stopped.filter((row) => row.id === 'no-start').map((row) => [row.state, row.updatedAtMs]), [['idle', updatedAtMs + 25_000]]);
  assert.deepEqual([...starts.keys()], ['working']);
  const again = buildSwitchboardDashboard(later({ 'no-start': { updatedAtMs: updatedAtMs + 40_000 } }), [], updatedAtMs + 40_000, { machineId: '', machineName: 'Made-up' }, starts).threads;
  assert.equal(again.find((row) => row.id === 'no-start').updatedAtMs, updatedAtMs + 40_000);
  buildSwitchboardDashboard([], [], updatedAtMs + 40_000, { machineId: '', machineName: 'Made-up' }, starts);
  assert.equal(starts.size, 0);
});

test('the session list keeps its bytes and tag while only the last event times of Working rows change', async (t) => {
  let clock = now;
  let scan = 0;
  let cache = null;
  // Three Working rows (one with no turn start) write at their own times and cross 10 s steps at different scans.
  const times = [[now - 1_000, now - 9_000, now - 15_000, now - 600_000], [now + 12_000, now + 21_000, now + 33_000, now - 600_000]];
  const threads = (index) => [
    { id: 'alpha', provider: 'codex', lifecycleRunning: true, agentStartedAtMs: now - 60_000 },
    { id: 'beta', provider: 'codex', lifecycleRunning: true, agentStartedAtMs: now - 50_000 },
    { id: 'gamma', provider: 'codex', lifecycleRunning: true },
    { id: 'delta', provider: 'codex', lifecycleRunning: false },
  ].map((thread, row) => ({ ...thread, updatedAtMs: times[index][row], agentActivityAtMs: times[index][row] }));
  const server = createSwitchboardServer({ now: () => clock, pendingStatePath: false, palettePath: '', dashboardWatchPaths: [],
    loadDashboard: async ({ workingStarts, rowCache }) => {
      cache = rowCache;
      return buildSwitchboardDashboard(threads(Math.min(scan++, 1)), [], clock, { machineId: '', machineName: 'Made-up' }, workingStarts, rowCache);
    } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const read = async () => {
    const response = await fetch(`http://127.0.0.1:${server.address().port}/api/dashboard?force=1`);
    const { generatedAtMs: _, performance: __, ...list } = await response.json();
    return { etag: response.headers.get('etag'), list: JSON.stringify(list), rows: list.threads };
  };
  const first = await read();
  clock += 33_000;
  const second = await read();
  assert.equal(scan, 2);
  // The engine keeps the built rows for its next scan.
  assert.deepEqual([...cache.keys()].sort(), ['alpha', 'beta', 'delta', 'gamma']);
  assert.equal(second.list, first.list);
  assert.equal(second.etag, first.etag);
  // Newest sent time first, then the ID: gamma has no turn start, so it sends the time of its first Working scan.
  assert.deepEqual(second.rows.map((row) => [row.id, row.updatedAtMs]),
    [['gamma', now - 15_000], ['beta', now - 50_000], ['alpha', now - 60_000], ['delta', now - 600_000]]);
  const tie = buildSwitchboardDashboard([{ id: 'b', provider: 'codex', updatedAtMs: 5 }, { id: 'a', provider: 'codex', updatedAtMs: 5 },
    { id: 'c', provider: 'codex', updatedAtMs: 6 }], [], now, { machineId: '', machineName: 'Made-up' }).threads;
  assert.deepEqual(tie.map((row) => row.id), ['c', 'a', 'b']);
});

test('the ASB scan sets its own reader limits over caller options', async () => {
  let codexOptions;
  let claudeOptions;
  const dashboard = await loadSwitchboardDashboard({ nowMs: now,
    codexOptions: { maxRollouts: 1, codexNativeReadEnabled: false },
    claudeOptions: { maxCount: 1, strictMetadataRead: false },
    loadCodex: async (options) => { codexOptions = options; return { threads: [] }; },
    loadClaude: async (options) => { claudeOptions = options; return { threads: [] }; },
  });
  assert.equal(codexOptions.maxRollouts, 5000);
  assert.equal(codexOptions.codexNativeReadEnabled, true);
  assert.equal(claudeOptions.maxCount, 5000);
  assert.equal(claudeOptions.strictMetadataRead, true);
  assert.equal(dashboard.providers.length, 2);
});

test('each dashboard provider entry carries its app provider and profile color', async () => {
  const sources = [
    { id: 'codex-one', provider: 'codex', label: 'Codex Account One', enabled: true, builtin: true, color: '#8296b4', showMarker: true, dataDir: '/tmp/codex-one' },
    { id: 'claude-two', provider: 'claude-desktop-code', label: 'Claude Account Two', enabled: true, builtin: true, color: '#a28caa', showMarker: true, dataDir: '/tmp/claude-two' },
    { id: 'opencode', provider: 'opencode', label: 'OpenCode', enabled: true, builtin: true, showMarker: true, dataDir: '/tmp/opencode' },
  ];
  const dashboard = await loadSwitchboardDashboard({ nowMs: now, sources,
    loadCodex: async () => ({ threads: [] }), loadClaude: async () => ({ threads: [] }), loadOpenCode: async () => ({ threads: [] }) });
  assert.deepEqual(dashboard.providers.slice(0, 2).map(({ id, provider, color }) => ({ id, provider, color })),
    [{ id: 'codex-one', provider: 'codex', color: '#8296b4' },
     { id: 'claude-two', provider: 'claude-desktop-code', color: '#a28caa' }]);
  assert.equal(dashboard.providers[2].provider, 'opencode');
  assert.match(dashboard.providers[2].color, /^#[0-9a-f]{6}$/i);
});

test('ASB refreshes Claude transcript stats and discovers newly created transcripts on each scan', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  await mkdir(path.join(appDir, 'claude-code-sessions'), { recursive: true });
  await mkdir(projectsDir);
  await writeFile(path.join(appDir, 'claude-code-sessions', 'local_one.json'), JSON.stringify({ sessionId: localId, cliSessionId: id }));
  const transcript = path.join(projectsDir, `${id}.jsonl`);
  const scan = (nowMs) => loadSwitchboardDashboard({ nowMs, loadCodex: async () => ({ threads: [] }), claudeOptions: { appDir, projectsDir } });
  assert.equal((await scan(now)).threads[0].state, 'unknown');
  await writeFile(transcript, jsonl([{ type: 'user', timestamp: new Date(now).toISOString(), message: { content: 'Start' } }]) + '\n');
  assert.equal((await scan(now + 999)).threads[0].state, 'working');
  assert.equal((await scan(now + 1_000)).threads[0].state, 'working');
  await writeFile(transcript, jsonl([{ type: 'result', timestamp: new Date(now + 1_001).toISOString() }]) + '\n', { flag: 'a' });
  assert.equal((await scan(now + 1_999)).threads[0].state, 'idle');
  assert.equal((await scan(now + 2_000)).threads[0].state, 'idle');
});

test('the board excludes only marked side chats from its roots', () => {
  assert.equal(isSwitchboardRoot({ sideChat: true }), false);
  assert.equal(isSwitchboardRoot({ sideChat: false }), true);
});

test('the board hides active and archived /btw chats without listing their CLI transcripts', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  const sessions = path.join(appDir, 'claude-code-sessions', 'account');
  const project = path.join(projectsDir, 'project');
  await mkdir(sessions, { recursive: true });
  await mkdir(project, { recursive: true });
  const parent = { sessionId: 'local_parent', taskId: 'task_1', title: 'Parent', name: 'parent' };
  const fixtures = [
    { sessionId: 'local_parent' },
    { sessionId: 'local_btw', spawnedFrom: { ...parent, sideSession: true, userFork: true, btw: true } },
    { sessionId: 'local_btw_archived', isArchived: true, spawnedFrom: { ...parent, sideSession: true, userFork: true, btw: true } },
    { sessionId: 'local_handoff', spawnedFrom: { ...parent, sideSession: true, handOff: true } },
    { sessionId: 'local_shared_handoff', spawnedFrom: { ...parent, sideSession: true, handOff: true, sharedFolder: true } },
    { sessionId: 'local_user_fork', spawnedFrom: { ...parent, sideSession: true, userFork: true } },
    { sessionId: 'local_spawned', spawnedFrom: { sessionId: parent.sessionId, taskId: parent.taskId, title: parent.title } },
    { sessionId: 'local_forked', forkedFromSessionId: parent.sessionId },
  ];
  for (const [index, fixture] of fixtures.entries()) {
    const cliSessionId = `123e4567-e89b-42d3-a456-${String(index).padStart(12, '0')}`;
    await writeFile(path.join(sessions, `${fixture.sessionId}.json`), JSON.stringify({ ...fixture, cliSessionId, title: fixture.sessionId }));
    await writeFile(path.join(project, `${cliSessionId}.jsonl`), jsonl([
      { type: 'user', timestamp: new Date(now - 60_000).toISOString(), sessionId: cliSessionId, entrypoint: 'cli',
        message: { role: 'user', content: 'Synthetic prompt' } },
      { type: 'assistant', timestamp: new Date(now - 50_000).toISOString(), sessionId: cliSessionId, entrypoint: 'cli',
        message: { role: 'assistant', stop_reason: 'end_turn', content: 'Synthetic answer' } },
    ]) + '\n');
  }
  const dashboard = await loadSwitchboardDashboard({ nowMs: now, loadCodex: async () => ({ threads: [] }),
    claudeOptions: { appDir, projectsDir } });
  assert.deepEqual(dashboard.threads.map((row) => row.id).sort(), fixtures.filter((fixture) => !fixture.spawnedFrom?.btw)
    .map((fixture) => `claude-desktop-code:${fixture.sessionId}`).sort());
});

test('Claude roots include only explicitly linked child work and observe its final completion', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  const projectDir = path.join(projectsDir, 'project');
  const subagents = path.join(projectDir, id, 'subagents');
  const rootPath = path.join(projectDir, `${id}.jsonl`);
  const childPath = path.join(subagents, 'agent-linked.jsonl');
  const event = (type, offset, extra) => ({ type, timestamp: new Date(now + offset).toISOString(), ...extra });
  const launch = (agentId, offset) => [
    event('assistant', offset, { message: { content: [{ type: 'tool_use', id: agentId, name: 'Agent', input: { run_in_background: true } }] } }),
    event('user', offset + 1, { message: { content: [{ type: 'tool_result', tool_use_id: agentId }] },
      toolUseResult: { isAsync: true, status: 'async_launched', agentId } }),
  ];
  const final = (offset) => event('assistant', offset, { message: { stop_reason: 'end_turn', content: 'Complete.' } });
  await mkdir(path.join(appDir, 'claude-code-sessions'), { recursive: true });
  await mkdir(subagents, { recursive: true });
  await writeFile(path.join(appDir, 'claude-code-sessions', `${localId}.json`), JSON.stringify({ sessionId: localId, cliSessionId: id }));
  await writeFile(rootPath, jsonl([
    event('user', -10_000, { message: { content: 'Start the work.' } }), ...launch('linked', -9_000), final(-8_000),
  ]) + '\n');
  await writeFile(childPath, jsonl([
    event('assistant', -7_000, { sessionId: id, isSidechain: true, agentId: 'linked',
      message: { content: [{ type: 'thinking', thinking: 'private child body' }] } }),
    event('user', -6_000, { message: { content: [{ type: 'tool_result', tool_use_id: 'child-tool', content: 'private result' }] } }),
  ]) + '\n');
  await writeFile(path.join(subagents, 'agent-unrelated.jsonl'), jsonl([
    event('assistant', -1_000, { message: { content: [{ type: 'tool_use', name: 'Bash' }] } }),
  ]) + '\n');
  const otherSubagents = path.join(projectsDir, 'other-project', id, 'subagents');
  await mkdir(otherSubagents, { recursive: true });
  await writeFile(path.join(otherSubagents, 'agent-linked.jsonl'), jsonl([
    event('assistant', -1_000, { sessionId: id, message: { content: [{ type: 'thinking' }] } }),
  ]) + '\n');
  const scan = async (time = now) => buildSwitchboardDashboard((await loadClaudeDesktopCodeThreads({
    appDir, projectsDir, nowMs: time,
  })).threads, [], time);
  const tracker = new PendingTracker(false);
  const active = await tracker.observe(await scan());
  assert.equal(active.threads.length, 1);
  assert.equal(active.threads[0].subagentCount, 2);
  assert.equal(active.threads[0].state, 'working');
  assert.equal(active.threads[0].workingSinceMs, now - 10_000);
  assert.equal(active.threads[0].completionAtMs, 0);
  assert.equal(active.threads[0].pending, false);
  assert.equal(active.nextStatusCheckAtMs, now - 6_000 + 6 * 3_600_000 + 1);
  const discardTracker = new PendingTracker(false);
  const discardWorking = await discardTracker.observe(await scan());
  await discardTracker.setDiscard(discardWorking.threads[0], true);
  assert.equal((await scan(now + 7 * 3_600_000)).threads[0].state, 'unknown');
  assert.doesNotMatch(JSON.stringify(active), /agent-linked|private child body|private result|subagents/);
  await tracker.markUnread(active.threads[0].id);
  const unreadWorking = await tracker.observe(await scan());
  assert.equal(unreadWorking.threads[0].state, 'working');
  assert.equal(unreadWorking.threads[0].manualUnread, true);
  assert.deepEqual([unreadWorking.threads[0].unread, unreadWorking.threads[0].pending, unreadWorking.threads[0].pendingSource], [false, false, '']);
  await tracker.acknowledge(active.threads[0].id);
  await writeFile(childPath, jsonl([final(100)]) + '\n', { flag: 'a' });
  // The child log ended without a task notification: the group stays Working for 10 s, then the ASB view is built again.
  const grace = await tracker.observe(await scan(now + 100));
  assert.equal(grace.threads[0].state, 'working');
  assert.equal(grace.nextStatusCheckAtMs, now + 100 + 10_001);
  const complete = await tracker.observe(await scan(now + 10_101));
  assert.equal(complete.threads[0].state, 'idle');
  assert.equal(complete.threads[0].completionAtMs, now + 100);
  assert.equal(complete.threads[0].completionAttention, true);
  const discardComplete = (await discardTracker.observe(await scan(now + 10_101))).threads[0];
  assert.deepEqual([discardComplete.state, discardComplete.discardResult, discardComplete.pending, discardComplete.unread], ['idle', false, false, false]);
  assert.equal((await scan(now + 10_102)).threads[0].state, 'idle');
  await tracker.acknowledge(active.threads[0].id);
  await writeFile(rootPath, jsonl([
    event('user', 20_200, { message: { content: 'Start the next task.' } }), ...launch('later', 20_210),
  ]) + '\n', { flag: 'a' });
  assert.equal((await scan(now + 20_220)).threads[0].state, 'working');
  await writeFile(rootPath, jsonl([final(20_230)]) + '\n', { flag: 'a' });
  assert.equal((await scan(now + 20_240)).threads[0].state, 'unknown');
  const laterPath = path.join(subagents, 'agent-later.jsonl');
  await writeFile(laterPath, jsonl([event('assistant', 20_250, { message: { content: [{ type: 'tool_use', name: 'Bash' }], stop_reason: 'tool_use' } })]) + '\n');
  const discovered = await tracker.observe(await scan(now + 20_250));
  assert.equal(discovered.threads[0].state, 'working');
  assert.equal(discovered.threads[0].subagentCount, 3);
  assert.equal(discovered.threads[0].workingSinceMs, now + 20_200);
  for (const terminal of [{ type: 'result', terminal_reason: 'interrupted' }, { type: 'result', is_error: true }]) {
    await writeFile(laterPath, jsonl([event('assistant', 20_280, { message: { content: [{ type: 'thinking' }] } })]) + '\n');
    await tracker.observe(await scan(now + 20_280));
    await writeFile(laterPath, jsonl([event(terminal.type, 20_300, terminal)]) + '\n');
    const ended = (await tracker.observe(await scan(now + 30_301))).threads[0];
    assert.equal(ended.state, 'idle');
    assert.equal(ended.completionAtMs, 0);
    assert.equal(ended.lastOutcome, terminal.is_error ? 'failed' : 'stopped');
    assert.equal(ended.pending, Boolean(terminal.is_error));
    assert.equal(ended.failedAttention, Boolean(terminal.is_error));
    await tracker.acknowledge(ended.id);
  }
});

test('stale Claude child work does not replace a fresh root start or keep a cancelled request Waiting', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  const childDir = path.join(projectsDir, id, 'subagents');
  const rootPath = path.join(projectsDir, `${id}.jsonl`);
  const event = (type, offset, extra) => ({ type, timestamp: new Date(now + offset).toISOString(), ...extra });
  const old = -7 * 3_600_000;
  await mkdir(path.join(appDir, 'claude-code-sessions'), { recursive: true });
  await mkdir(childDir, { recursive: true });
  await writeFile(path.join(appDir, 'claude-code-sessions', `${localId}.json`), JSON.stringify({ sessionId: localId, cliSessionId: id }));
  await writeFile(rootPath, jsonl([
    event('user', old - 100, { message: { content: 'Run the old work.' } }),
    event('assistant', old, { message: { content: [{ type: 'tool_use', id: 'old-launch', name: 'Agent' }] } }),
    event('user', old + 1, { message: { content: [{ type: 'tool_result', tool_use_id: 'old-launch' }] },
      toolUseResult: { isAsync: true, status: 'async_launched', agentId: 'old' } }),
    event('assistant', old + 2, { message: { stop_reason: 'end_turn', content: 'Launched.' } }),
    event('user', -100, { message: { content: 'Run the fresh work.' } }),
  ]) + '\n');
  await writeFile(path.join(childDir, 'agent-old.jsonl'), jsonl([
    event('assistant', old + 3, { message: { content: [{ type: 'thinking' }] } }),
  ]) + '\n');
  const scan = async (time = now) => buildSwitchboardDashboard((await loadClaudeDesktopCodeThreads({
    appDir, projectsDir, nowMs: time,
  })).threads, [], time);
  const active = (await scan()).threads[0];
  assert.equal(active.state, 'working');
  assert.equal(active.workingSinceMs, now - 100);
  await writeFile(rootPath, jsonl([event('assistant', -50, { message: { stop_reason: 'end_turn', content: 'Fresh work done.' } })]) + '\n', { flag: 'a' });
  assert.equal((await scan()).threads[0].state, 'unknown');
  await writeFile(path.join(childDir, 'agent-old.jsonl'), jsonl([event('result', -20, { terminal_reason: 'interrupted' })]) + '\n', { flag: 'a' });
  assert.equal((await scan()).threads[0].state, 'working');
  assert.equal((await scan(now + 9_981)).threads[0].state, 'idle');
  await writeFile(rootPath, jsonl([
    event('user', -10, { message: { content: 'Start a request with a question.' } }),
    event('assistant', -5, { message: { content: [{ type: 'tool_use', id: 'ask', name: 'AskUserQuestion' }] } }),
    event('user', -1, { message: { content: '[Request interrupted by user]' } }),
  ]) + '\n', { flag: 'a' });
  const cancelled = (await scan(now + 9_981)).threads[0];
  assert.equal(cancelled.state, 'idle');
  assert.equal(cancelled.completionAtMs, 0);
});

test('a Working row hides stored unread marks, keeps them for later, and shows only question attention', async () => {
  const tracker = new PendingTracker(false);
  const board = (state, question = false) => {
    const questionRow = buildSwitchboardDashboard([{ id: 'question', provider: 'codex', lifecycleRunning: true,
      agentActivityAtMs: now, awaitingUserInput: question, latestUserQuestionAtMs: now }], [], now).threads[0];
    return { providers: [], threads: [
      { id: 'retained', state, nativeUnread: null, completionAtMs: state === 'idle' ? now : 0 },
      { id: 'native', state, nativeUnread: true }, { id: 'manual', state, nativeUnread: false }, questionRow,
    ] };
  };
  await tracker.setPersistentUnread(true, await tracker.observe(board('working')));
  await tracker.observe(board('idle'));
  await tracker.markUnread('manual');
  const working = await tracker.observe(board('working', true));
  assert.deepEqual(working.threads.map((row) => [row.id, row.state, row.unread, row.pending, row.pendingSource]), [
    ['retained', 'working', false, false, ''], ['native', 'working', false, false, ''],
    ['manual', 'working', false, false, ''], ['question', 'working', false, true, 'user-question']]);
  assert.deepEqual(working.threads.slice(0, 3).map((row) => [row.retainedUnreadSource, row.nativeAttention, row.manualUnread]),
    [['observed-completion', false, false], ['native-unread', true, false], ['', false, true]]);
  const idle = await tracker.observe(board('idle'));
  assert.deepEqual(idle.threads.slice(0, 3).map((row) => [row.unread, row.pending, row.pendingSource]),
    [[true, true, 'observed-completion'], [true, true, 'native-unread'], [true, true, 'manual-unread']]);
});

test('a pending Claude AskUserQuestion gives question attention, and Working only while a linked child works', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  const subagents = path.join(projectsDir, 'project', id, 'subagents');
  const rootPath = path.join(projectsDir, 'project', `${id}.jsonl`);
  const event = (type, offset, extra) => ({ type, timestamp: new Date(now + offset).toISOString(), ...extra });
  const use = (toolId, name, offset) => event('assistant', offset, { message: { content: [{ type: 'tool_use', id: toolId, name }] } });
  const result = (toolId, offset, extra) => event('user', offset, { message: { content: [{ type: 'tool_result', tool_use_id: toolId }] }, ...extra });
  await mkdir(path.join(appDir, 'claude-code-sessions'), { recursive: true });
  await mkdir(subagents, { recursive: true });
  await writeFile(path.join(appDir, 'claude-code-sessions', `${localId}.json`), JSON.stringify({ sessionId: localId, cliSessionId: id }));
  const tracker = new PendingTracker(false);
  await tracker.setPersistentUnread(false, { threads: [] });
  const scan = async (events) => {
    if (events) await writeFile(rootPath, jsonl(events) + '\n', { flag: 'a' });
    const { threads } = await loadClaudeDesktopCodeThreads({ appDir, projectsDir, nowMs: now });
    return { thread: threads[0], row: (await tracker.observe(buildSwitchboardDashboard(threads, [], now))).threads[0] };
  };
  const attention = ({ row }) => [row.state, row.questionPending, row.questionAttention, row.unread, row.pending, row.pendingSource];
  const blocking = await scan([event('user', -10_000, { message: { content: 'Start the work.' } }),
    use('linked', 'Agent', -9_000), result('linked', -8_999, { toolUseResult: { isAsync: true, status: 'async_launched', agentId: 'linked' } }),
    use('ask', 'AskUserQuestion', -5_000)]);
  assert.deepEqual(attention(blocking), ['waiting', true, true, false, true, 'user-question']);
  assert.deepEqual([blocking.thread.awaitingPermission, blocking.thread.pendingToolCount, blocking.thread.awaitingUserInput,
    blocking.thread.latestUserQuestionAtMs], [true, 1, true, now - 5_000]);
  await writeFile(path.join(subagents, 'agent-linked.jsonl'),
    jsonl([event('assistant', -4_000, { sessionId: id, isSidechain: true, agentId: 'linked', message: { content: [{ type: 'thinking' }] } })]) + '\n');
  const nonBlocking = await scan();
  assert.deepEqual(attention(nonBlocking), ['working', true, true, false, true, 'user-question']);
  assert.equal(nonBlocking.thread.awaitingPermission, true);
  const permission = await scan([use('permission', 'request_permission', -3_000)]);
  assert.deepEqual([permission.row.state, permission.row.actionRequired, permission.row.pending], ['waiting', true, true]);
  await tracker.acknowledge(permission.row.id);
  const permissionRead = (await scan()).row;
  assert.deepEqual([permissionRead.state, permissionRead.questionAttention, permissionRead.actionRequired, permissionRead.actionAttention,
    permissionRead.pending], ['waiting', false, true, false, false]);
  const plan = await scan([result('permission', -2_800), use('plan', 'ExitPlanMode', -2_500)]);
  assert.deepEqual([plan.row.state, plan.row.actionRequired, plan.row.pending, plan.thread.questionNonBlocking], ['waiting', true, true, false]);
  const answered = await scan([result('plan', -2_000), result('ask', -1_000)]);
  assert.deepEqual(attention(answered), ['working', false, false, false, false, '']);
  assert.equal(answered.thread.awaitingUserInput, false);
});

test('ASB shares concurrent loads and uses the active fallback clock without forced scans', async (t) => {
  let clock = now;
  let loads = 0;
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const server = createSwitchboardServer({ now: () => clock, pendingStatePath: false, dashboardWatchPaths: [], loadDashboard: async () => {
    loads += 1;
    started.resolve();
    await release.promise;
    return { generatedAtMs: clock, providers: [], threads: [{ id, state: loads === 1 ? 'working' : 'idle', nativeUnread: null,
      completionAtMs: loads === 1 ? 0 : clock }] };
  } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const scan = () => fetch(`${base}/api/dashboard`).then((response) => response.json());
  const first = scan();
  await started.promise;
  const received = Promise.withResolvers();
  server.once('request', received.resolve);
  const concurrent = scan();
  await received.promise;
  release.resolve();
  const snapshots = await Promise.all([first, concurrent]);
  assert.equal(loads, 1);
  assert.ok(snapshots.every((snapshot) => snapshot.threads[0].state === 'working'));
  clock += 1_999;
  assert.equal((await scan()).threads[0].state, 'working');
  assert.equal(loads, 1);
  clock += 1;
  const next = await scan();
  assert.equal(loads, 2);
  assert.equal(next.threads[0].state, 'idle');
  assert.equal(next.threads[0].completionAttention, true);
  await scan();
  assert.equal(loads, 2);
});

test('the web view uses the adaptive clock, pauses when hidden, and skips overlapping or unchanged redraws', async () => {
  let requests = 0;
  let redraws = 0;
  let clock = now;
  let interval;
  let intervalMs;
  const release = Promise.withResolvers();
  const node = () => ({ value: 'all', checked: false, dataset: {}, children: [], addEventListener() {}, setAttribute() {},
    get firstChild() { return this.children[0] || null; },
    append(...children) { for (const child of children) this.insertBefore(child, null); },
    insertBefore(child, before) {
      child.remove();
      this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, child);
      child.parentNode = this;
      if (this === nodes.sessions) redraws += 1;
    },
    remove() { if (this.parentNode) { this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1); this.parentNode = null; } },
    replaceChildren() { redraws += 1; }, querySelectorAll() { return []; } });
  const nodes = Object.fromEntries(['search', 'app', 'status', 'archive', 'refresh', 'count', 'updated', 'notice', 'sessions'].map((key) => [key, node()]));
  nodes.search.value = '';
  const document = { hidden: false, getElementById: (key) => nodes[key], addEventListener() {}, createElement: node, createDocumentFragment: node };
  const board = { generatedAtMs: now, providers: [], threads: [] };
  const context = vm.createContext({ document, Date: class extends Date { static now() { return clock; } },
    window: { addEventListener() {} }, clearTimeout() {},
    setTimeout(callback, milliseconds) { interval = callback; intervalMs = milliseconds; },
    fetch: async () => { requests += 1; await release.promise; return { ok: true, json: async () => structuredClone(board) }; },
  });
  vm.runInContext(await readFile(new URL('../public/switchboard.js', import.meta.url), 'utf8'), context);
  await vm.runInContext('refresh()', context);
  assert.equal(requests, 1);
  assert.equal(redraws, 0);
  release.resolve();
  await new Promise(setImmediate);
  assert.equal(redraws, 1);
  assert.equal(intervalMs, 250);
  const previousUpdated = nodes.updated.textContent;
  board.generatedAtMs += 60_000;
  interval();
  await new Promise(setImmediate);
  assert.equal(requests, 2);
  assert.equal(intervalMs, 5_000);
  assert.equal(redraws, 1);
  assert.equal(nodes.updated.dateTime, new Date(board.generatedAtMs).toISOString());
  assert.notEqual(nodes.updated.textContent, previousUpdated);
  document.hidden = true;
  interval();
  assert.equal(requests, 2);
  document.hidden = false;
  board.providers.push({ id: 'codex', message: 'Changed source' });
  interval();
  await new Promise(setImmediate);
  assert.equal(redraws, 1);
  assert.equal(nodes.notice.textContent, 'Changed source');
  clock += 60_000;
  interval();
  await new Promise(setImmediate);
  assert.equal(redraws, 1);
});

test('ASB reports unavailable or corrupt Claude metadata without a ready status', async (t) => {
  const dir = await temp(t);
  const missing = await loadSwitchboardDashboard({ loadCodex: async () => ({ threads: [] }), claudeOptions: { appDir: dir, projectsDir: path.join(dir, 'projects') } });
  assert.equal(missing.providers[1].status, 'error');
  const sessions = path.join(dir, 'claude-code-sessions');
  await mkdir(sessions);
  await writeFile(path.join(sessions, 'local_bad.json'), '{');
  const corrupt = await loadSwitchboardDashboard({ loadCodex: async () => ({ threads: [] }), claudeOptions: { appDir: dir, projectsDir: path.join(dir, 'projects') } });
  assert.equal(corrupt.providers[1].status, 'error');
  await writeFile(path.join(sessions, 'local_good.json'), JSON.stringify({ sessionId: localId, title: 'Good' }));
  const partial = await loadSwitchboardDashboard({ loadCodex: async () => ({ threads: [] }), claudeOptions: { appDir: dir, projectsDir: path.join(dir, 'projects') } });
  assert.equal(partial.providers[1].status, 'warning');
  assert.equal(partial.threads.length, 1);
  assert.equal(partial.threads[0].state, 'unknown');
});

test('native SQLite works without the CLI, preserves the desktop name, and reads only', async (t) => {
  const dir = await temp(t);
  const dbPath = path.join(dir, 'state_7.sqlite');
  const rollout = path.join(dir, 'rollout.jsonl');
  await writeFile(rollout, jsonl([{ timestamp: new Date(now).toISOString(), payload: { type: 'task_complete' } }]));
  const database = codexDatabase(dbPath);
  database.prepare('insert into threads (id, source, cwd, title, name, thread_source, archived, updated_at_ms, rollout_path) values (?, ?, ?, ?, ?, ?, ?, ?, ?)').run(id, 'vscode', '/work/ASB', 'Old prompt', 'Desktop name', 'user', 0, now, rollout);
  database.prepare('update threads set creator_account_id = ?, creator_user_id = ?').run('test-account', 'test-user');
  database.close();
  await writeFile(path.join(dir, 'state_2.sqlite'), 'not a database');
  assert.equal(await discoverCodexStateDatabase(dir), dbPath);
  const before = await readFile(dbPath);
  const beforeStat = await stat(dbPath);
  const rows = await readThreads({ databasePath: dbPath });
  assert.equal(rows[0].name, 'Desktop name');
  assert.equal(rows[0].creator_account_id, 'test-account');
  const oldPath = process.env.PATH;
  process.env.PATH = '/no-asb-tools';
  t.after(() => { process.env.PATH = oldPath; });
  const dashboard = await loadCodexDashboard({ databasePath: dbPath, sessionIndexPath: path.join(dir, 'absent-index'), globalStatePath: path.join(dir, 'absent-state'),
    authPath: path.join(dir, 'never-read-auth'), fetchImpl: () => assert.fail('Network call'),
    nowMs: now,
  });
  process.env.PATH = oldPath;
  assert.equal(dashboard.threads[0].title, 'Desktop name');
  assert.equal(dashboard.threads[0].lifecycleRunning, false);
  assert.equal(buildSwitchboardDashboard(dashboard.threads, [], now).threads[0].completionAtMs, now);
  assert.deepEqual(await readFile(dbPath), before);
  assert.equal((await stat(dbPath)).mtimeMs, beforeStat.mtimeMs);
  await assert.rejects(readThreads({ databasePath: path.join(dir, 'missing.sqlite') }));
  await assert.rejects(stat(path.join(dir, 'missing.sqlite')), { code: 'ENOENT' });
});

test('Codex roots read linked nested lifecycle, hold completion, and ignore archived or unrelated work', async (t) => {
  const dir = await temp(t);
  const dbPath = path.join(dir, 'state_9.sqlite');
  const childId = id.replace(/0$/, '1');
  const nestedId = id.replace(/0$/, '2');
  const archivedId = id.replace(/0$/, '3');
  const unrelatedId = id.replace(/0$/, '4');
  const orphanId = id.replace(/0$/, '5');
  const internalId = id.replace(/0$/, '6');
  const rollout = (identity) => path.join(dir, `rollout-private-child-${identity}.jsonl`);
  const event = (type, offset) => ({ timestamp: new Date(now + offset).toISOString(), payload: { type } });
  const append = (identity, events) => writeFile(rollout(identity), jsonl(events) + '\n', { flag: 'a' });
  const database = codexDatabase(dbPath);
  const insert = database.prepare('insert into threads (id, source, cwd, title, thread_source, archived, updated_at_ms, rollout_path) values (?, ?, ?, ?, ?, ?, ?, ?)');
  const childSource = (parent) => JSON.stringify({ subagent: { thread_spawn: { parent_thread_id: parent } } });
  for (const [identity, source, archived] of [[id, 'vscode', 0], [childId, childSource(id), 0],
    [nestedId, childSource(childId), 0], [archivedId, childSource(id), 1],
    [unrelatedId, childSource('absent-root'), 0], [internalId, 'subagent', 0]]) {
    insert.run(identity, source, identity === id ? '/work/ASB' : '/private-child-folder',
      identity === id ? 'Root' : 'private child title', identity === id ? 'user' : 'subagent', archived, now, rollout(identity));
  }
  database.close();
  await append(id, [event('task_started', -10_000), event('task_complete', -8_000)]);
  await append(childId, [event('task_started', -7_000), event('task_complete', -6_000)]);
  await append(nestedId, [event('task_started', -5_000), { timestamp: new Date(now - 4_000).toISOString(),
    type: 'response_item', payload: { type: 'function_call', name: 'exec_command', arguments: 'private child prompt' } }]);
  for (const identity of [archivedId, unrelatedId, orphanId, internalId]) await append(identity, [event('task_started', -1_000)]);
  const beforeDatabase = await readFile(dbPath);
  const scan = (time = now) => loadSwitchboardDashboard({ nowMs: time,
    codexOptions: { databasePath: dbPath, sessionIndexPath: path.join(dir, 'missing-index'),
      globalStatePath: path.join(dir, 'missing-state'), fetchImpl: () => assert.fail('Network call') },
    loadClaude: async () => ({ threads: [] }),
  });
  const tracker = new PendingTracker(false);
  const beforeMetrics = getCodexCacheStats().rolloutSignals;
  const active = await tracker.observe(await scan());
  assert.equal(active.threads.length, 1);
  assert.equal(active.threads[0].state, 'working');
  assert.equal(active.threads[0].workingSinceMs, now - 5_000);
  assert.equal(active.threads[0].completionAtMs, 0);
  assert.equal(active.threads[0].pending, false);
  assert.equal(active.refreshIntervalMs, 2_000);
  assert.equal(active.nextStatusCheckAtMs, now - 4_000 + 6 * 3_600_000 + 1);
  assert.doesNotMatch(JSON.stringify(active), /private child|private-child|absent-root/);
  for (const identity of [childId, nestedId, archivedId, unrelatedId, orphanId, internalId]) assert.ok(!JSON.stringify(active).includes(identity));
  const afterMetrics = getCodexCacheStats().rolloutSignals;
  assert.equal(afterMetrics.misses - beforeMetrics.misses, 3);
  assert.equal((await scan(now + 2_000)).threads[0].workingSinceMs, now - 5_000);
  assert.equal(getCodexCacheStats().rolloutSignals.bytesRead, afterMetrics.bytesRead);
  assert.ok(getCodexCacheStats().rolloutSignals.hits >= afterMetrics.hits + 3);
  const stale = await scan(now + 7 * 3_600_000);
  assert.equal(stale.threads[0].state, 'unknown');
  assert.equal(stale.threads[0].workingSinceMs, 0);
  assert.equal(stale.threads[0].completionAtMs, 0);
  await append(nestedId, [event('task_complete', 100)]);
  const complete = await tracker.observe(await scan(now + 100));
  assert.equal(complete.threads[0].state, 'idle');
  assert.equal(complete.threads[0].completionAtMs, now + 100);
  assert.equal(complete.threads[0].completionAttention, true);
  assert.equal(complete.refreshIntervalMs, 5_000);
  await tracker.acknowledge(id);
  await append(nestedId, [event('task_started', 200)]);
  await tracker.observe(await scan(now + 200));
  await append(id, [event('task_started', 210), event('task_complete', 220)]);
  const rootEnded = await tracker.observe(await scan(now + 220));
  assert.equal(rootEnded.threads[0].state, 'working');
  assert.equal(rootEnded.threads[0].completionAtMs, 0);
  assert.equal(rootEnded.threads[0].pending, false);
  await append(nestedId, [event('turn_cancelled', 230)]);
  const cancelled = await tracker.observe(await scan(now + 230));
  assert.equal(cancelled.threads[0].state, 'idle');
  assert.equal(cancelled.threads[0].completionAtMs, 0);
  assert.equal(cancelled.threads[0].pending, false);
  assert.equal(cancelled.threads[0].lastOutcome, 'stopped');
  await append(nestedId, [event('task_started', 240)]);
  await tracker.observe(await scan(now + 240));
  await append(nestedId, [event('task_complete', 250)]);
  const afterCancellation = await tracker.observe(await scan(now + 250));
  assert.equal(afterCancellation.threads[0].completionAtMs, now + 250);
  assert.equal(afterCancellation.threads[0].completionAttention, true);
  await tracker.acknowledge(id);
  await append(nestedId, [event('task_started', 260)]);
  await tracker.observe(await scan(now + 260));
  await append(nestedId, [{ timestamp: new Date(now + 270).toISOString(), payload: {
    type: 'task_complete', error: { message: 'Synthetic terminal error', codex_error_info: 'other' },
  } }]);
  const failed = (await tracker.observe(await scan(now + 270))).threads[0];
  assert.deepEqual([failed.state, failed.lastOutcome, failed.failedAttention, failed.pending], ['idle', 'failed', true, true]);
  assert.equal(failed.failedAtMs, now + 270);
  assert.equal(failed.completionAtMs, 0);
  assert.doesNotMatch(JSON.stringify(failed), /Synthetic terminal error|codex_error_info/);
  await tracker.acknowledge(id);
  await rm(rollout(nestedId));
  const missing = await scan(now + 300);
  assert.equal(missing.threads[0].state, 'unknown');
  assert.equal(missing.threads[0].completionAtMs, 0);
  await writeFile(rollout(childId), jsonl([event('task_started', -7 * 3_600_000)]) + '\n');
  await append(id, [event('task_started', 310)]);
  const fresh = await scan(now + 310);
  assert.equal(fresh.threads[0].state, 'working');
  assert.equal(fresh.threads[0].workingSinceMs, now + 310);
  await append(id, [event('task_complete', 320)]);
  assert.equal((await scan(now + 320)).threads[0].state, 'unknown');
  await append(nestedId, [event('task_complete', 330)]);
  assert.equal((await scan(now + 330)).threads[0].state, 'unknown');
  await append(childId, [event('task_cancelled', 340)]);
  const lastCancelled = await tracker.observe(await scan(now + 340));
  assert.equal(lastCancelled.threads[0].state, 'idle');
  assert.equal(lastCancelled.threads[0].completionAtMs, 0);
  assert.equal(lastCancelled.threads[0].pending, false);
  assert.deepEqual(await readFile(dbPath), beforeDatabase);
});

test('Codex group timing expires each open member and preserves root question and read signals', async () => {
  const root = { id, provider: 'codex', lifecycleRunning: true, agentStartedAtMs: now - 100,
    agentActivityAtMs: now, latestLifecycleAtMs: now - 100, latestLifecycleKind: 'task_started', nativeUnread: false, readStatus: 'read' };
  const child = { id: 'child', provider: 'codex', isSubagent: true, parentThreadId: id,
    lifecycleRunning: true, agentStartedAtMs: now - 6 * 3_600_000, agentActivityAtMs: now - 6 * 3_600_000 + 100,
    latestLifecycleAtMs: now - 6 * 3_600_000, latestLifecycleKind: 'task_started', nativeUnread: true };
  const beforeExpiry = buildSwitchboardDashboard([root, child], [], now);
  assert.equal(beforeExpiry.threads[0].workingSinceMs, child.agentStartedAtMs);
  assert.equal(beforeExpiry.nextStatusCheckAtMs, now + 101);
  const afterExpiry = buildSwitchboardDashboard([root, child], [], now + 101);
  assert.equal(afterExpiry.threads[0].state, 'working');
  assert.equal(afterExpiry.threads[0].workingSinceMs, root.agentStartedAtMs);
  assert.equal(afterExpiry.threads[0].nativeUnread, false);
  assert.equal(afterExpiry.threads[0].readStatus, 'read');
  const currentQuestion = { ...root, awaitingUserInput: true, userQuestionBlocking: true,
    latestUserQuestionAtMs: now - 50, latestBlockingQuestionAtMs: now - 50 };
  const endedChild = { ...child, lifecycleRunning: false, latestLifecycleAtMs: now - 10, latestLifecycleKind: 'task_complete' };
  assert.equal(buildSwitchboardDashboard([currentQuestion, endedChild], [], now).threads[0].state, 'waiting');
  const tracker = new PendingTracker(false);
  const asyncQuestion = await tracker.observe(buildSwitchboardDashboard([{ ...currentQuestion, userQuestionBlocking: false }, child], [], now));
  assert.equal(asyncQuestion.threads[0].state, 'working');
  assert.equal(asyncQuestion.threads[0].pendingSource, 'user-question');
  assert.equal(asyncQuestion.threads[0].completionAtMs, 0);
  const childQuestion = { ...child, agentStartedAtMs: now - 20, agentActivityAtMs: now - 10, latestLifecycleAtMs: now - 20,
    awaitingUserInput: true, userQuestionBlocking: true, latestUserQuestionAtMs: now - 10, latestBlockingQuestionAtMs: now - 10 };
  const idleRoot = { ...root, lifecycleRunning: false, latestLifecycleAtMs: now - 30, latestLifecycleKind: 'task_complete' };
  const missingActivity = buildSwitchboardDashboard([idleRoot,
    { ...child, agentActivityAtMs: 0, latestLifecycleAtMs: 0, agentStartedAtMs: 0 }], [], now);
  assert.equal(missingActivity.threads[0].state, 'unknown');
  assert.equal(missingActivity.threads[0].workingSinceMs, 0);
  assert.equal(missingActivity.nextStatusCheckAtMs, Infinity);
  const blockedGroup = await new PendingTracker(false).observe(buildSwitchboardDashboard([idleRoot, childQuestion], [], now));
  assert.equal(blockedGroup.threads[0].state, 'waiting');
  assert.equal(blockedGroup.threads[0].pendingSource, 'user-question');
  assert.equal(buildSwitchboardDashboard([root, childQuestion], [], now).threads[0].state, 'working');
  const childAsyncGroup = await new PendingTracker(false).observe(buildSwitchboardDashboard([idleRoot,
    { ...childQuestion, userQuestionBlocking: false }], [], now));
  assert.equal(childAsyncGroup.threads[0].state, 'working');
  assert.equal(childAsyncGroup.threads[0].pendingSource, 'user-question');
});

test('ASB allows only its view, session reads, and same-origin stored-session opens', async (t) => {
  const calls = [];
  const server = createSwitchboardServer({ pendingStatePath: false, loadDashboard: async () => ({ providers: [], threads: [{ id, provider: 'codex', canOpen: true, appDeepLink: `codex://threads/${id}` }] }),
    openThread: async (thread) => { calls.push(thread); return { opened: true }; } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const open = `${base}/api/threads/${id}/open`;
  assert.equal((await fetch(base)).status, 200);
  assert.match(await (await fetch(base)).text(), /Agent Switch Board/);
  assert.equal((await fetch(`${base}/api/dashboard`)).status, 200);
  for (const route of ['/api/reviews', '/api/search', '/api/notifications', '/api/model-services/bailian-snapshot', '/api/prompt-packs', '/index.html', '/app.js']) {
    assert.equal((await fetch(`${base}${route}`, { method: 'POST', body: '{}' })).status, 404, route);
  }
  assert.equal((await fetch(`${base}/api/dashboard`, { method: 'POST' })).status, 405);
  assert.equal((await fetch(open)).status, 405);
  assert.equal((await fetch(open, { method: 'POST', body: '{}' })).status, 403);
  assert.equal((await fetch(open, { method: 'POST', headers: { Origin: 'https://example.com' }, body: '{}' })).status, 403);
  assert.equal((await fetch(open, { method: 'POST', headers: { Origin: base, 'Sec-Fetch-Site': 'cross-site' }, body: '{}' })).status, 403);
  assert.equal((await fetch(`${base}/api/threads/missing/open`, { method: 'POST', headers: { Origin: base }, body: '{}' })).status, 404);
  // The body is `{}` or exactly `{activationToken}`; an extra key or a value is 400, and the open never runs (brief WA item 1).
  assert.equal((await fetch(open, { method: 'POST', headers: { Origin: base }, body: JSON.stringify({ command: 'bad', appDeepLink: 'https://example.com' }) })).status, 400);
  assert.equal(calls.length, 0);
  assert.equal((await fetch(open, { method: 'POST', headers: { Origin: base }, body: '{}' })).status, 200);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].appDeepLink, `codex://threads/${id}`);
  const rebinding = await new Promise((resolve, reject) => {
    const request = http.get(`${base}/api/dashboard`, { headers: { Host: `attacker.test:${server.address().port}` } }, (response) => { response.resume(); resolve(response.statusCode); });
    request.on('error', reject);
  });
  assert.equal(rebinding, 403);
});

test('Codex native read status matches one metadata identity and the exact local host only', () => {
  const digest = (values) => createHash('sha256').update(JSON.stringify(values)).digest('hex');
  const identity = digest(['chatgpt', 'test-account', 'test-user']);
  const localHost = `local:${digest(['local', 'local', null])}`;
  const thread = { id, creatorAccountId: 'test-account', creatorUserId: 'test-user' };
  const state = (namespaces, identities = {}) => ({ 'electron-thread-read-state-v1': {
    version: 1, unreadByIdentity: { [identity]: namespaces, ...identities },
  } });
  assert.deepEqual(codexNativeReadStatus(thread, state({ [localHost]: [id] })), { nativeUnread: true, readStatus: 'unread' });
  assert.deepEqual(codexNativeReadStatus(thread, state({ [localHost]: [], 'durable:elsewhere': [id] })), { nativeUnread: false, readStatus: 'read' });
  for (const invalid of [state({ 'durable:elsewhere': [id] }), state({ 'local:other': [id] }), state({ [localHost]: [42] }),
    state({ [localHost]: [id] }, { 'other-identity': { [localHost]: [id] } }), {}]) {
    assert.equal(codexNativeReadStatus(thread, invalid).readStatus, 'unknown');
  }
  assert.equal(codexNativeReadStatus({ ...thread, creatorUserId: 'other' }, state({ [localHost]: [id] })).readStatus, 'unknown');
  assert.equal(codexNativeReadStatus({ id }, state({ [localHost]: [id] })).readStatus, 'unknown');
  const roots = buildSwitchboardDashboard([{ ...thread, provider: 'codex', title: 'Root', nativeUnread: false },
    { id: 'internal', provider: 'codex', threadSource: 'subagent', nativeUnread: true }], [], now);
  assert.equal(roots.threads.length, 1);
  assert.equal(roots.threads[0].nativeUnread, false);
  assert.ok(!JSON.stringify(roots).includes('test-account'));
  assert.ok(!JSON.stringify(roots).includes('creator'));
});

test('Pending observes complete scans, preserves native truth, and persists completion acknowledgments', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'asb', 'pending.json');
  const tracker = new PendingTracker(statePath);
  const board = (rows) => ({ providers: [], threads: rows.map((row) => ({ nativeUnread: null, completionAtMs: 0, updatedAtMs: now, ...row })) });
  const first = await tracker.observe(board([{ id: 'old', state: 'idle', completionAtMs: 100 },
    { id: 'hidden', state: 'working' }, { id: 'native-working', state: 'working', nativeUnread: true },
    { id: 'native-unread', state: 'idle', nativeUnread: true }, { id: 'native-read', state: 'idle', nativeUnread: false },
    { id: 'waiting', state: 'waiting' }, { id: 'unknown', state: 'unknown', nativeUnread: true }]));
  assert.equal(first.threads[0].pending, false);
  assert.equal(first.threads[2].pending, false);
  assert.equal(first.threads[2].state, 'working');
  assert.equal(first.threads[2].nativeAttention, true);
  assert.equal(first.threads[2].unread, false);
  assert.equal(first.threads[2].pendingSource, '');
  assert.equal(first.threads[3].pendingSource, 'native-unread');
  assert.equal(first.threads[4].pending, false);
  assert.equal(first.threads[5].pending, true);
  assert.equal(first.threads[5].state, 'waiting');
  assert.equal(first.threads[6].pending, true);
  const completed = await tracker.observe(board([{ id: 'hidden', state: 'idle', completionAtMs: 200 }]));
  assert.equal(completed.threads[0].pendingSource, 'observed-completion');
  assert.equal(completed.threads[0].unread, true);
  const restarted = new PendingTracker(statePath);
  assert.equal((await restarted.observe(board([{ id: 'hidden', state: 'idle', completionAtMs: 200 }]))).threads[0].pending, true);
  await restarted.acknowledge('hidden');
  assert.equal((await new PendingTracker(statePath).observe(board([{ id: 'hidden', state: 'idle', completionAtMs: 200 }]))).threads[0].pending, false);
  const saved = JSON.parse(await readFile(statePath, 'utf8'));
  // A record has no field that holds its default (0 or the empty string), except the five that ASB 1.10.0 needs or that have no default.
  assert.deepEqual(Object.keys(saved.records.hidden).sort(), ['ack', 'lastSeen', 'pending', 'seen', 'working']);
  assert.equal((await stat(statePath)).mode & 0o777, 0o600);
  await tracker.observe(board([{ id: 'aborted', state: 'working' }]));
  assert.equal((await tracker.observe(board([{ id: 'aborted', state: 'idle', completionAtMs: 0 }]))).threads[0].pending, false);
  const aborted = parseRolloutSignals(jsonl([
    { timestamp: new Date(now - 1000).toISOString(), payload: { type: 'agent_message', phase: 'final_answer', message: 'Old reply' } },
    { timestamp: new Date(now).toISOString(), payload: { type: 'turn_aborted' } },
  ]));
  assert.equal(buildSwitchboardDashboard([{ id, provider: 'codex', lifecycleRunning: false, ...aborted }], [], now).threads[0].completionAtMs, 0);
  for (const kind of ['turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled']) {
    const ended = parseRolloutSignals(jsonl([{ timestamp: new Date(now).toISOString(), payload: { type: kind } }]));
    assert.equal(ended.agentRunning, false);
    assert.equal(buildSwitchboardDashboard([{ id, provider: 'codex', ...ended }], [], now).threads[0].completionAtMs, 0);
  }
  const emptyComplete = parseRolloutSignals(jsonl([{ timestamp: new Date(now).toISOString(), payload: { type: 'task_complete', last_agent_message: '' } }]));
  assert.equal(buildSwitchboardDashboard([{ id, provider: 'codex', ...emptyComplete }], [], now).threads[0].completionAtMs, now);
  await tracker.observe(board([{ id: 'archive', state: 'working' }, { id: 'stale', state: 'working' }]));
  await tracker.observe(board([{ id: 'stale', state: 'unknown' }]));
  const excluded = await tracker.observe(board([{ id: 'archive', state: 'idle', archived: true, nativeUnread: true, completionAtMs: 300 },
    { id: 'stale', state: 'idle', completionAtMs: 300 }]));
  assert.equal(excluded.threads[0].pending, true);
  assert.equal(excluded.threads[0].unread, true);
  assert.equal(excluded.threads[0].pendingSource, 'native-unread');
  assert.equal(excluded.threads[1].pending, false);
});

test('Working activity does not rewrite Pending state, and legacy Working timestamps still track completion', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const tracker = new PendingTracker(statePath);
  const board = (state, at) => ({ providers: [], threads: [{ id, state, nativeUnread: null, updatedAtMs: at, completionAtMs: state === 'idle' ? at : 0 }] });
  await tracker.observe(board('working', now));
  const before = await stat(statePath);
  const content = await readFile(statePath, 'utf8');
  await tracker.observe(board('working', now + 2_000));
  await tracker.observe(board('working', now + 4_000));
  assert.equal(await readFile(statePath, 'utf8'), content);
  assert.equal((await stat(statePath)).ino, before.ino);
  assert.equal((await stat(statePath)).mtimeMs, before.mtimeMs);
  assert.equal(JSON.parse(content).records[id].working, 1);
  assert.equal((await tracker.observe(board('idle', now + 6_000))).threads[0].completionAttention, true);
  const legacyPath = path.join(dir, 'legacy.json');
  await writeFile(legacyPath, JSON.stringify({ version: 1, records: { [id]: { seen: 0, working: now, pending: 0, ack: 0 } } }));
  const legacy = new PendingTracker(legacyPath);
  assert.equal((await legacy.observe(board('idle', now + 6_000))).threads[0].completionAttention, true);
  await legacy.acknowledge(id);
  assert.equal((await new PendingTracker(legacyPath).observe(board('idle', now + 6_000))).threads[0].completionAttention, false);
});

test('persistent unread retains native and observed completion dots with their sources through restart, but no question mark', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const tracker = new PendingTracker(statePath);
  await tracker.setPersistentUnread(false, { threads: [] });
  const board = (native = true, question = true, completion = false) => {
    const questionRow = buildSwitchboardDashboard([{ id: 'question', provider: 'codex', lifecycleRunning: true,
      agentActivityAtMs: now, awaitingUserInput: question, latestUserQuestionAtMs: now }], [], now).threads[0];
    return { providers: [], threads: [
      { id: 'native', state: 'working', nativeUnread: native, readStatus: native ? 'unread' : 'read' },
      { id: 'completion', state: completion ? 'idle' : 'working', nativeUnread: false, completionAtMs: completion ? now : 0 },
      questionRow,
    ] };
  };
  const existing = await tracker.observe(board());
  assert.equal(existing.persistentUnread, false);
  await tracker.setPinned('native', true);
  await tracker.setPersistentUnread(true, existing);
  const completed = await tracker.observe(board(true, true, true));
  assert.deepEqual(completed.threads.map((row) => row.retainedUnreadSource), ['native-unread', 'observed-completion', '']);
  assert.deepEqual(completed.threads.map((row) => [row.retainedUnread, row.manualUnread, row.questionAttention]),
    [[true, false, false], [true, false, false], [false, false, true]]);
  assert.deepEqual(completed.threads.map((row) => [row.state, row.unread, row.pending, row.pendingSource]),
    [['working', false, false, ''], ['idle', true, true, 'observed-completion'], ['working', false, true, 'user-question']]);
  const clearedSource = await tracker.observe(board(false, false, true));
  assert.deepEqual(clearedSource.threads.map((row) => [row.unread, row.pending]), [[false, false], [true, true], [false, false]]);
  assert.deepEqual(clearedSource.threads.map((row) => row.retainedUnread), [true, true, false]);
  assert.equal(clearedSource.threads[0].nativeUnread, false);
  assert.equal(clearedSource.threads[0].nativeAttention, false);
  assert.equal(clearedSource.threads[2].questionAttention, false);
  const restarted = new PendingTracker(statePath);
  const restored = await restarted.observe(board(false, false, true));
  assert.equal(restored.persistentUnread, true);
  assert.deepEqual(restored.pinnedOrder, ['native']);
  assert.deepEqual(restored.threads.map((row) => row.retainedUnread), [true, true, false]);
  const before = await stat(statePath);
  const content = await readFile(statePath, 'utf8');
  await restarted.observe(board(false, false, true));
  await restarted.observe(board(false, false, true));
  assert.equal(await readFile(statePath, 'utf8'), content);
  assert.equal((await stat(statePath)).ino, before.ino);
  assert.equal((await stat(statePath)).mtimeMs, before.mtimeMs);
  await restarted.setPersistentUnread(false, restored);
  assert.deepEqual(restored.threads.map((row) => row.retainedUnread), [true, true, false]);
  assert.equal((await new PendingTracker(statePath).observe(board(false, false, true))).persistentUnread, false);
});

test('persistent native attention keeps its source through a question and promotes completion without relatching acknowledged events', async () => {
  const tracker = new PendingTracker(false);
  const board = ({ question = false, completion = 0, native = true, running = true } = {}) => buildSwitchboardDashboard([
    { id, provider: 'codex', nativeUnread: native, lifecycleRunning: running, agentActivityAtMs: now,
      awaitingUserInput: question, latestUserQuestionAtMs: question ? now + 1 : 0, latestAgentFinalAtMs: completion },
  ], [], now + 10);
  const first = await tracker.observe(board());
  await tracker.setPersistentUnread(true, first);
  assert.equal(first.threads[0].retainedUnreadSource, 'native-unread');
  const asked = (await tracker.observe(board({ question: true }))).threads[0];
  assert.deepEqual([asked.retainedUnreadSource, asked.questionAttention, asked.pendingSource], ['native-unread', true, 'user-question']);
  const resolved = (await tracker.observe(board())).threads[0];
  assert.equal(resolved.state, 'working');
  assert.equal(resolved.pending, false);
  assert.equal(resolved.unread, false);
  assert.equal(resolved.retainedUnreadSource, 'native-unread');
  await tracker.acknowledge(id);
  const read = (await tracker.observe(board({ question: true }))).threads[0];
  assert.equal(read.unread, false);
  assert.equal(read.pending, false);
  await tracker.observe(board({ native: false }));
  assert.equal((await tracker.observe(board())).threads[0].retainedUnreadSource, 'native-unread');
  assert.equal((await tracker.observe(board({ completion: now + 2, running: false }))).threads[0].retainedUnreadSource, 'observed-completion');
  assert.equal((await tracker.observe(board({ completion: now + 2 }))).threads[0].pending, false);
  assert.equal((await tracker.observe(board({ completion: now + 2, running: false }))).threads[0].pending, true);
});

test('Read clears persistent attention without changing execution, and only new source events add it again', async () => {
  const tracker = new PendingTracker(false);
  const board = (native = true, completion = 0, questionAt = now) => buildSwitchboardDashboard([
    // The row times keep this order in the list.
    { id: 'native', provider: 'codex', nativeUnread: native, lifecycleRunning: true, agentActivityAtMs: now,
      latestAgentFinalAtMs: completion, updatedAtMs: now - 1 },
    { id: 'question', provider: 'codex', nativeUnread: false, lifecycleRunning: true, agentActivityAtMs: now,
      awaitingUserInput: true, latestUserQuestionAtMs: questionAt, userQuestionBlocking: true, latestBlockingQuestionAtMs: questionAt, updatedAtMs: now - 2 },
    { id: 'completion', provider: 'codex', nativeUnread: false, lifecycleRunning: !completion, agentActivityAtMs: now,
      latestAgentFinalAtMs: completion, updatedAtMs: now - 3 },
  ], [], now + 10);
  const existing = await tracker.observe(board());
  await tracker.setPersistentUnread(true, existing);
  await tracker.observe(board(true, now + 1));
  for (const identity of ['native', 'question', 'completion']) await tracker.acknowledge(identity);
  const read = await tracker.observe(board(true, now + 1));
  assert.ok(read.threads.every((row) => !row.unread && !row.retainedUnread && !row.questionAttention));
  assert.deepEqual(read.threads.map((row) => row.state), ['working', 'waiting', 'idle']);
  assert.equal(read.threads[0].nativeUnread, true);
  assert.equal(read.threads[1].questionPending, true);
  await tracker.observe(board(false, now + 1));
  const newNative = await tracker.observe(board(true, now + 1));
  assert.equal(newNative.threads[0].retainedUnreadSource, 'native-unread');
  const newQuestion = await tracker.observe(board(true, now + 1, now + 2));
  assert.deepEqual([newQuestion.threads[1].retainedUnreadSource, newQuestion.threads[1].questionAttention], ['', true]);
  await tracker.acknowledge('native');
  assert.equal((await tracker.observe(board(true, now + 3, now + 2))).threads[0].retainedUnread, true);
  await tracker.acknowledge('completion');
  await tracker.observe(board(true, 0, now + 2));
  assert.equal((await tracker.observe(board(true, now + 4, now + 2))).threads[2].retainedUnreadSource, 'observed-completion');
});

test('persistent unread keeps no mark after a Claude question resolves, and old question marks load as none', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const claudeId = 'claude-desktop-code:local_question';
  await writeFile(statePath, JSON.stringify({ version: 1, records: {
    old: { seen: now, working: 0, pending: 0, ack: 0, retained: 'user-question' } } }));
  const tracker = new PendingTracker(statePath);
  const scan = (question) => tracker.observe(buildSwitchboardDashboard([
    { id: claudeId, provider: 'claude-desktop-code', nativeUnread: false, lifecycleRunning: question, agentActivityAtMs: now,
      awaitingUserInput: question, latestUserQuestionAtMs: question ? now : 0, userQuestionBlocking: question,
      latestBlockingQuestionAtMs: question ? now : 0 },
    { id: 'old', provider: 'codex', nativeUnread: false, lifecycleRunning: true, agentActivityAtMs: now },
  ], [], now + 10));
  const asked = (await scan(true)).threads.find((row) => row.id === claudeId);
  assert.deepEqual([asked.state, asked.questionAttention, asked.pending, asked.pendingSource, asked.retainedUnreadSource],
    ['waiting', true, true, 'user-question', '']);
  const answered = await scan(false);
  assert.equal(answered.persistentUnread, true);
  for (const row of answered.threads) {
    assert.deepEqual([row.unread, row.pending, row.retainedUnread, row.retainedUnreadSource], [false, false, false, ''], row.id);
  }
});

test('ASB unread settings seed cached dots, preserve them on open, and restore open acknowledgments when disabled', async (t) => {
  const tracker = new PendingTracker(false);
  await tracker.setPersistentUnread(false, { threads: [] });
  let native = true;
  let loads = 0;
  const server = createSwitchboardServer({ pendingTracker: tracker,
    loadDashboard: async () => { loads += 1; return { providers: [], threads: [{ id, state: 'unknown', nativeUnread: native,
      canOpen: true, provider: 'codex', appDeepLink: `codex://threads/${id}` }] }; }, openThread: async () => ({ opened: true }),
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (route, body = {}) => fetch(`${base}${route}`, { method: 'POST', headers: { Origin: base }, body: JSON.stringify(body) }).then((response) => response.json());
  const scan = () => fetch(`${base}/api/dashboard`).then((response) => response.json());
  assert.equal((await scan()).threads[0].unread, true);
  native = false;
  const enabled = await post('/api/settings/unread', { persistentUnread: true });
  assert.equal(loads, 1);
  assert.equal(enabled.changed, true);
  assert.equal(enabled.persistentUnread, true);
  assert.equal(enabled.dashboard.threads[0].retainedUnread, true);
  assert.equal((await scan()).threads[0].nativeUnread, false);
  await post(`/api/threads/${id}/open`);
  assert.equal((await scan()).threads[0].unread, true);
  const read = await post(`/api/threads/${id}/mark-read`);
  assert.equal(read.changed, true);
  assert.equal(read.thread.unread, false);
  assert.equal(read.thread.state, 'unknown');
  await post(`/api/threads/${id}/mark-unread`);
  await post(`/api/threads/${id}/open`);
  assert.equal((await scan()).threads[0].manualUnread, true);
  const disabled = await post('/api/settings/unread', { persistentUnread: false });
  assert.equal(disabled.dashboard.threads[0].unread, true);
  await post(`/api/threads/${id}/open`);
  assert.equal((await scan()).threads[0].unread, false);
});

test('ASB unread routes require a local origin, exact bodies, known IDs, and POST', async (t) => {
  const server = createSwitchboardServer({ pendingStatePath: false, loadDashboard: async () => ({ providers: [], threads: [{ id, state: 'idle', nativeUnread: false }] }) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const settings = '/api/settings/unread';
  const read = `/api/threads/${id}/mark-read`;
  const post = (route, body, headers = { Origin: base }) => fetch(`${base}${route}`, { method: 'POST', headers, body: JSON.stringify(body) });
  for (const route of [settings, read]) {
    assert.equal((await fetch(`${base}${route}`)).status, 405);
    assert.equal((await post(route, {}, {})).status, 403);
    assert.equal((await post(route, {}, { Origin: 'https://example.com' })).status, 403);
    assert.equal((await post(route, {}, { Origin: base, 'Sec-Fetch-Site': 'cross-site' })).status, 403);
    const wrongHost = await new Promise((resolve, reject) => {
      const request = http.request(`${base}${route}`, { method: 'POST', headers: { Origin: base, Host: 'attacker.test' } }, (response) => { response.resume(); resolve(response.statusCode); });
      request.on('error', reject); request.end('{}');
    });
    assert.equal(wrongHost, 403);
  }
  for (const body of [{}, [], null, { persistentUnread: 'true' }, { persistentUnread: 1 }, { persistentUnread: true, extra: true }]) {
    assert.equal((await post(settings, body)).status, 400);
  }
  for (const body of [[], null, { read: true }, { command: 'bad' }]) assert.equal((await post(read, body)).status, 400);
  assert.equal((await post('/api/threads/missing/mark-read', {})).status, 404);
  assert.equal((await post(settings, { persistentUnread: true })).status, 200);
  assert.equal((await post(read, {})).status, 200);
});

test('only successful stored-session opens acknowledge fallback Pending', async (t) => {
  const tracker = new PendingTracker(false);
  await tracker.setPersistentUnread(false, { threads: [] });
  await tracker.observe({ providers: [], threads: [{ id, state: 'working', nativeUnread: null, completionAtMs: 0 }] });
  let result = 'failed';
  const server = createSwitchboardServer({ pendingTracker: tracker,
    loadDashboard: async () => ({ providers: [], threads: [{ id, provider: 'codex', state: 'idle', nativeUnread: null, completionAtMs: 200, canOpen: true, appDeepLink: `codex://threads/${id}` }] }),
    openThread: async () => { if (result === 'throw') throw new Error('Mock open failed'); return { opened: result === 'success' }; },
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const pending = async () => (await (await fetch(`${base}/api/dashboard`)).json()).threads[0].pending;
  const open = () => fetch(`${base}/api/threads/${id}/open`, { method: 'POST', headers: { Origin: base }, body: '{}' });
  assert.equal(await pending(), true);
  await open();
  assert.equal(await pending(), true);
  result = 'throw';
  assert.equal((await open()).status, 500);
  assert.equal(await pending(), true);
  result = 'success';
  assert.equal((await open()).status, 200);
  assert.equal(await pending(), false);
});

test('manual unread has one stored-session action, persists over native reads, and clears only after a successful open', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const tracker = new PendingTracker(statePath);
  await tracker.setPersistentUnread(false, { threads: [] });
  const board = () => ({ providers: [], threads: [
    { id, provider: 'codex', state: 'idle', nativeUnread: false, canOpen: true, appDeepLink: `codex://threads/${id}` },
    { id: 'working', state: 'working', nativeUnread: false },
    { id: 'unknown', state: 'unknown', nativeUnread: null },
  ] });
  let opened = false;
  const server = createSwitchboardServer({ pendingTracker: tracker, loadDashboard: async () => board(),
    openThread: async () => ({ opened }),
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const route = `${base}/api/threads/${id}/mark-unread`;
  const post = (url, headers = { Origin: base }, body = '{}') => fetch(url, { method: 'POST', headers, body });
  assert.equal((await fetch(route)).status, 405);
  assert.equal((await post(route, {})).status, 403);
  assert.equal((await post(route, { Origin: 'https://example.com' })).status, 403);
  assert.equal((await post(route, { Origin: base, 'Sec-Fetch-Site': 'cross-site' })).status, 403);
  const wrongHost = await new Promise((resolve, reject) => {
    const request = http.request(route, { method: 'POST', headers: { Origin: base, Host: 'attacker.test' } }, (response) => {
      response.resume(); resolve(response.statusCode);
    });
    request.on('error', reject);
    request.end('{}');
  });
  assert.equal(wrongHost, 403);
  assert.equal((await post(`${base}/api/threads/missing/mark-unread`)).status, 404);
  assert.equal((await post(route, { Origin: base }, '{"command":"bad","url":"https://example.com"}')).status, 400);
  assert.equal((await post(route)).status, 200);
  const scan = () => fetch(`${base}/api/dashboard?force=1`).then((response) => response.json());
  let dashboard = await scan();
  assert.equal(dashboard.threads[0].pendingSource, 'manual-unread');
  assert.equal(dashboard.threads[0].nativeUnread, false);
  assert.equal(dashboard.threads[0].unread, true);
  await post(`${base}/api/threads/working/mark-unread`);
  await post(`${base}/api/threads/unknown/mark-unread`);
  dashboard = await scan();
  assert.deepEqual(dashboard.threads.map((row) => [row.state, row.pending, row.unread]), [['idle', true, true], ['working', false, false], ['unknown', true, true]]);
  const restarted = new PendingTracker(statePath);
  assert.ok((await restarted.observe(board())).threads.every((row) => row.manualUnread));
  await post(`${base}/api/threads/${id}/open`);
  assert.equal((await scan()).threads[0].unread, true);
  opened = true;
  await post(`${base}/api/threads/${id}/open`);
  assert.equal((await scan()).threads[0].unread, false);
  assert.equal((await new PendingTracker(statePath).observe(board())).threads[0].manualUnread, false);
  assert.ok(!JSON.stringify(JSON.parse(await readFile(statePath, 'utf8'))).includes('provider'));
});

test('ASB pins persist independently, use the full order, and reject unsafe local actions', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const rows = ['a', 'hidden', 'b', 'read', 'native-pin'].map((value) => ({ id: value, state: 'idle', nativeUnread: false, pinned: value === 'native-pin' }));
  const board = () => ({ providers: [], threads: structuredClone(rows) });
  const tracker = new PendingTracker(statePath);
  const server = createSwitchboardServer({ pendingTracker: tracker, loadDashboard: async () => board() });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (identity, action, body = {}, origin = base) => fetch(`${base}/api/threads/${identity}/${action}`, {
    method: 'POST', headers: { Origin: origin }, body: JSON.stringify(body),
  });
  const scan = () => fetch(`${base}/api/dashboard`).then((result) => result.json());
  assert.ok((await scan()).threads.every((row) => !row.pinned));
  for (const value of ['a', 'hidden', 'b']) assert.equal((await post(value, 'pin')).status, 200);
  assert.deepEqual((await scan()).pinnedOrder, ['a', 'hidden', 'b']);
  assert.equal((await post('a', 'move-pin', { targetId: 'b', placement: 'after' })).status, 200);
  assert.deepEqual((await scan()).pinnedOrder, ['hidden', 'b', 'a']);
  assert.equal((await post('a', 'move-pin', { direction: 'up' })).status, 200);
  assert.deepEqual((await scan()).pinnedOrder, ['hidden', 'a', 'b']);
  assert.equal((await post('hidden', 'unpin')).status, 200);
  assert.deepEqual((await scan()).pinnedOrder, ['a', 'b']);
  const restarted = await new PendingTracker(statePath).observe(board());
  assert.deepEqual(restarted.pinnedOrder, ['a', 'b']);
  assert.deepEqual(restarted.threads.filter((row) => row.pinned).map((row) => [row.id, row.pinIndex]), [['a', 0], ['b', 1]]);
  assert.equal((await fetch(`${base}/api/threads/a/pin`)).status, 405);
  assert.equal((await post('a', 'pin', {}, 'https://example.com')).status, 403);
  assert.equal((await post('unknown', 'pin')).status, 404);
  assert.equal((await post('a', 'pin', { command: 'bad' })).status, 400);
  assert.equal((await post('a', 'move-pin', { targetId: 'unknown', placement: 'before' })).status, 404);
  assert.equal((await post('a', 'move-pin', { targetId: 'read', placement: 'before' })).status, 400);
  assert.equal((await post('read', 'move-pin', { direction: 'up' })).status, 400);
  assert.equal((await post('a', 'move-pin', { direction: 'left' })).status, 400);
  assert.deepEqual((await scan()).pinnedOrder, ['a', 'b']);
});

const questionCall = (name, callId, count = 1) => ({ type: 'response_item', timestamp: new Date(now).toISOString(), payload: {
  type: 'function_call', name, call_id: callId, arguments: JSON.stringify({ questions: Array.from({ length: count }, () => ({ title: 'PRIVATE QUESTION BODY' })) }),
} });
const questionOutput = (callId, value) => ({ type: 'response_item', payload: { type: 'function_call_output', call_id: callId, output: JSON.stringify(value) } });
const questionReply = (callId, index) => ({ type: 'response_item', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text:
  `<send_user_message_question_reply>${JSON.stringify([{ questionItemId: JSON.stringify(['request_user_input_async', callId, index]), question: 'PRIVATE QUESTION BODY', answer: 'PRIVATE ANSWER BODY' }])}</send_user_message_question_reply>`,
}] } });

test('Codex user-question events track sync resolution and all async answers, never ordinary prose', async (t) => {
  const sync = questionCall('functions.request_user_input', 'sync');
  assert.equal(parseRolloutSignals(jsonl([sync])).awaitingUserInput, true);
  assert.equal(parseRolloutSignals(jsonl([sync, questionOutput('sync', { answers: {} })])).awaitingUserInput, false);
  const events = [questionCall('request_user_input_async', 'async', 3), questionOutput('async', { accepted: true }),
    { timestamp: new Date(now + 1).toISOString(), payload: { type: 'task_complete' } }];
  assert.equal(parseRolloutSignals(jsonl(events)).awaitingUserInput, true);
  events.push(questionReply('async', 0), questionReply('async', 1));
  assert.equal(parseRolloutSignals(jsonl(events)).awaitingUserInput, true);
  const tracker = new PendingTracker(false);
  const signals = parseRolloutSignals(jsonl(events));
  const dashboard = await tracker.observe(buildSwitchboardDashboard([{ id, provider: 'codex', nativeUnread: false, readStatus: 'read',
    lifecycleRunning: signals.agentRunning, ...signals }], [], now));
  assert.equal(dashboard.threads[0].state, 'idle');
  assert.equal(dashboard.threads[0].questionPending, true);
  assert.equal(dashboard.threads[0].pendingSource, 'user-question');
  assert.ok(!JSON.stringify(dashboard).includes('PRIVATE'));
  await tracker.acknowledge(id);
  tracker.apply(dashboard.threads[0]);
  assert.equal(dashboard.threads[0].pending, false);
  const questionServer = createSwitchboardServer({ pendingTracker: tracker,
    loadDashboard: async () => buildSwitchboardDashboard([{ id, provider: 'codex', nativeUnread: false, readStatus: 'read',
      lifecycleRunning: signals.agentRunning, ...signals }], [], now), openThread: async () => ({ opened: true }),
  });
  await new Promise((resolve) => questionServer.listen(0, '127.0.0.1', resolve));
  t.after(() => { questionServer.closeAllConnections(); return new Promise((resolve) => questionServer.close(resolve)); });
  const questionBase = `http://127.0.0.1:${questionServer.address().port}`;
  assert.equal((await fetch(`${questionBase}/api/threads/${id}/open`, { method: 'POST', headers: { Origin: questionBase }, body: '{}' })).status, 200);
  const afterOpen = await (await fetch(`${questionBase}/api/dashboard?force=1`)).json();
  assert.equal(afterOpen.threads[0].questionPending, true);
  assert.equal(afterOpen.threads[0].pending, false);
  assert.equal(afterOpen.threads[0].state, 'idle');
  events.push(questionReply('async', 2));
  assert.equal(parseRolloutSignals(jsonl(events)).awaitingUserInput, false);
  for (const type of ['turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled']) {
    assert.equal(parseRolloutSignals(jsonl([sync, { payload: { type } }])).awaitingUserInput, false);
  }
  assert.equal(parseRolloutSignals(jsonl([questionCall('request_user_input_async', 'failed'), questionOutput('failed', { accepted: false })])).awaitingUserInput, false);
  assert.equal(parseRolloutSignals(jsonl([{ payload: { type: 'agent_message', message: 'Can you answer this?' } },
    questionCall('functions.exec', 'ordinary')])).awaitingUserInput, false);
  const dir = await temp(t);
  const rollout = path.join(dir, 'questions.jsonl');
  await writeFile(rollout, jsonl(events.slice(0, 3)) + '\n' + jsonl(Array.from({ length: 200 }, () => ({ payload: { type: 'agent_message', message: 'x'.repeat(1000) } }))) + '\n');
  const options = { initialBytes: 1024, maxBytes: 2048 };
  assert.equal((await readRolloutSignals(rollout, options)).awaitingUserInput, true);
  await writeFile(rollout, jsonl([questionReply('async', 0), questionReply('async', 1)]) + '\n', { flag: 'a' });
  assert.equal((await readRolloutSignals(rollout, options)).awaitingUserInput, true);
  await writeFile(rollout, jsonl([questionReply('async', 2)]), { flag: 'a' });
  assert.equal((await readRolloutSignals(rollout, options)).awaitingUserInput, false);
});

test('Codex human resumption supersedes old questions while goal work and partial replies preserve attention', async (t) => {
  const lifecycle = (type, at) => ({ timestamp: new Date(at).toISOString(), payload: { type } });
  const user = (message, at, extra = {}) => ({ timestamp: new Date(at).toISOString(), payload: { type: 'user_message', message, ...extra } });
  const async = [questionCall('request_user_input_async', 'resume', 3), questionOutput('resume', { accepted: true })];
  const status = (events) => {
    const signals = parseRolloutSignals(jsonl(events));
    return { signals, row: buildSwitchboardDashboard([{ id, provider: 'codex', lifecycleRunning: signals.agentRunning, ...signals }], [], now).threads[0] };
  };
  for (const message of ['ok', 'yes', 'go']) {
    const current = status([...async, lifecycle('task_complete', now + 1), lifecycle('task_started', now + 2), user(message, now + 3)]);
    assert.equal(current.signals.awaitingUserInput, false);
    assert.equal(current.row.state, 'working');
    assert.equal(status([...async, user(message, now + 1), lifecycle('task_complete', now + 2)]).row.state, 'idle');
  }
  const automatic = [...async, lifecycle('task_complete', now + 1), lifecycle('task_started', now + 2), user(
    '<codex_internal_context source="goal">Continue working toward the active thread goal.</codex_internal_context>', now + 3,
    { internal_chat_message_metadata_passthrough: { content_item_kinds: ['goal.internal_context'] } }), questionReply('resume', 0)];
  assert.equal(status(automatic).signals.awaitingUserInput, true);
  assert.equal(status(automatic).row.state, 'working');
  assert.equal(status([...automatic, questionReply('resume', 1)]).signals.awaitingUserInput, true);
  assert.equal(status([...automatic, questionReply('resume', 1), questionReply('resume', 2)]).signals.awaitingUserInput, false);
  const blocking = status([lifecycle('task_started', now - 1), questionCall('functions.request_user_input', 'blocking')]);
  assert.equal(blocking.row.state, 'waiting');
  assert.equal(status([lifecycle('task_started', now - 1), questionCall('functions.request_user_input', 'blocking'), lifecycle('task_complete', now + 1)]).row.state, 'idle');
  const oldSync = { ...questionCall('request_user_input', 'old-sync'), timestamp: new Date(now - 1000).toISOString() };
  assert.equal(status([oldSync, lifecycle('task_complete', now - 800), lifecycle('task_started', now - 600),
    questionCall('request_user_input_async', 'new-async'), questionOutput('new-async', { accepted: true })]).row.state, 'working');
  const ambient = { payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text:
    '<external_codex_apps_open_page>{"page_id":null}</external_codex_apps_open_page>' }],
    internal_chat_message_metadata_passthrough: { content_item_kinds: ['additional_content.codex_apps_open_page'] } } };
  assert.equal(status([...automatic, ambient, questionReply('resume', 1)]).signals.awaitingUserInput, true);
  const dir = await temp(t);
  const rollout = path.join(dir, 'resume.jsonl');
  const padding = jsonl(Array.from({ length: 100 }, () => ({ payload: { type: 'agent_message', message: 'x'.repeat(1000) } })));
  await writeFile(rollout, jsonl([...async, lifecycle('task_complete', now + 1), lifecycle('task_started', now + 2), user('ok', now + 3)]) + '\n' + padding + '\n');
  const signals = await readRolloutSignals(rollout, { initialBytes: 1024, maxBytes: 2048 });
  assert.equal(signals.awaitingUserInput, false);
  assert.equal(signals.agentRunning, true);
});

test('successful ASB opens acknowledge question/native attention without changing execution, and acknowledgment survives refresh/restart', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const events = [questionCall('request_user_input_async', 'attention'), questionOutput('attention', { accepted: true }),
    { timestamp: new Date(now + 1).toISOString(), payload: { type: 'task_started' } }];
  const signals = parseRolloutSignals(jsonl(events));
  let native = true;
  let completion = 0;
  const board = () => buildSwitchboardDashboard([{ id, provider: 'codex', nativeUnread: native, readStatus: native ? 'unread' : 'read',
    lifecycleRunning: signals.agentRunning, ...signals, latestAgentFinalAtMs: completion }], [], now + 2);
  const tracker = new PendingTracker(statePath);
  await tracker.setPersistentUnread(false, { threads: [] });
  let opened = false;
  const server = createSwitchboardServer({ pendingTracker: tracker, loadDashboard: async () => board(), openThread: async () => ({ opened }) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const scan = () => fetch(`${base}/api/dashboard?force=1`).then((response) => response.json()).then((dashboard) => dashboard.threads[0]);
  const open = () => fetch(`${base}/api/threads/${id}/open`, { method: 'POST', headers: { Origin: base }, body: '{}' });
  let row = await scan();
  assert.equal(row.state, 'working');
  assert.equal(row.questionAttention, true);
  assert.equal(row.nativeAttention, true);
  await open();
  assert.equal((await scan()).questionAttention, true);
  opened = true;
  await open();
  row = await scan();
  assert.equal(row.state, 'working');
  assert.equal(row.questionPending, true);
  assert.equal(row.questionAttention, false);
  assert.equal(row.nativeUnread, true);
  assert.equal(row.nativeAttention, false);
  assert.equal(row.unread, false);
  assert.equal(row.pending, false);
  assert.ok(!JSON.stringify(row).includes('latestUserQuestionAtMs'));
  const restarted = await new PendingTracker(statePath).observe(board());
  assert.equal(restarted.threads[0].questionAttention, false);
  assert.equal(restarted.threads[0].nativeAttention, false);
  native = false; await scan(); native = true;
  assert.equal((await scan()).nativeAttention, true);
  await open(); completion = now + 3;
  assert.equal((await scan()).nativeAttention, true);
  const sync = parseRolloutSignals(jsonl([questionCall('request_user_input', 'sync-ack')]));
  const syncBoard = buildSwitchboardDashboard([{ id: 'sync', provider: 'codex', ...sync }], [], now);
  const syncTracker = new PendingTracker(false);
  await syncTracker.observe(syncBoard);
  await syncTracker.acknowledge('sync'); syncTracker.apply(syncBoard.threads[0]);
  assert.equal(syncBoard.threads[0].state, 'waiting');
  assert.equal(syncBoard.threads[0].questionAttention, false);
  const completionTracker = new PendingTracker(false);
  const completionBoard = () => buildSwitchboardDashboard([{ id, provider: 'codex', nativeUnread: null,
    lifecycleRunning: signals.agentRunning, ...signals }], [], now + 2);
  await completionTracker.observe(completionBoard());
  await completionTracker.acknowledge(id);
  const ended = parseRolloutSignals(jsonl([...events,
    { timestamp: new Date(now + 4).toISOString(), payload: { type: 'task_complete' } }]));
  const completed = await completionTracker.observe(buildSwitchboardDashboard([{ id, provider: 'codex', nativeUnread: null,
    lifecycleRunning: ended.agentRunning, ...ended }], [], now + 5));
  assert.equal(completed.threads[0].questionPending, true);
  assert.equal(completed.threads[0].questionAttention, false);
  assert.equal(completed.threads[0].state, 'idle');
  assert.equal(completed.threads[0].completionAttention, true);
  assert.equal(completed.threads[0].unread, true);
});

test('terminal Codex errors survive cached lifecycle reads and resolve questions without exposing error text', async (t) => {
  const dir = await temp(t);
  const rollout = path.join(dir, 'rollout-synthetic.jsonl');
  const event = (type, offset, extra = {}) => ({ timestamp: new Date(now + offset).toISOString(), payload: { type, ...extra } });
  const events = [event('task_started', -100), questionCall('request_user_input_async', 'terminal-question'),
    event('task_complete', 10, { error: { message: 'Synthetic failure text', codex_error_info: 'other' } })];
  const parsed = parseRolloutSignals(jsonl(events));
  assert.deepEqual([parsed.agentRunning, parsed.latestLifecycleKind, parsed.awaitingUserInput], [false, 'failed', false]);
  await writeFile(rollout, jsonl(events) + '\n');
  const cached = await readRolloutSignals(rollout, { initialBytes: 32 });
  assert.deepEqual([cached.agentRunning, cached.latestLifecycleKind, cached.latestLifecycleAtMs], [false, 'failed', now + 10]);
  const historical = (await new PendingTracker(false).observe(buildSwitchboardDashboard([
    { id, provider: 'codex', nativeUnread: null, lifecycleRunning: cached.agentRunning, ...cached },
  ], [], now + 10))).threads[0];
  assert.deepEqual([historical.state, historical.lastOutcome, historical.unread, historical.pending], ['idle', 'failed', false, false]);
  await writeFile(rollout, jsonl([event('task_started', 20), event('task_complete', 30, { error: null })]) + '\n', { flag: 'a' });
  const success = await readRolloutSignals(rollout, { initialBytes: 32 });
  assert.equal(success.latestLifecycleKind, 'task_complete');
  assert.equal(success.latestLifecycleAtMs, now + 30);
  await writeFile(rollout, jsonl([event('task_started', 40)]) + '\n', { flag: 'a' });
  const nextTask = await readRolloutSignals(rollout, { initialBytes: 32 });
  assert.deepEqual([nextTask.latestTaskStartedAtMs, nextTask.latestTaskEndedAtMs, nextTask.latestTaskEndKind], [now + 40, now + 30, 'task_complete']);
});

test('observed failed attention follows native read truth, acknowledgment and Persistent unread', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const board = (state, nativeUnread = null, at = now) => ({ providers: [], threads: [{ id, state, nativeUnread,
    completionAtMs: 0, failedAtMs: state === 'idle' ? at : 0, lastOutcome: state === 'idle' ? 'failed' : '' }] });
  const tracker = new PendingTracker(statePath);
  await tracker.observe(board('working'));
  const failed = await tracker.observe(board('idle'));
  assert.deepEqual([failed.threads[0].failedAttention, failed.threads[0].completionAttention, failed.threads[0].pendingSource],
    [true, false, 'observed-failure']);
  const restart = new PendingTracker(statePath);
  assert.equal((await restart.observe(board('idle'))).threads[0].failedAttention, true);
  await restart.setPersistentUnread(true, failed);
  const retained = (await restart.observe(board('working'))).threads[0];
  assert.deepEqual([retained.retainedUnreadSource, retained.unread, retained.pending], ['observed-failure', false, false]);
  assert.equal((await restart.observe(board('idle', null, now + 1))).threads[0].failedAttention, true);
  await restart.acknowledge(id);
  assert.equal((await restart.observe(board('idle', null, now + 1))).threads[0].pending, false);
  const saved = await readFile(statePath, 'utf8');
  assert.doesNotMatch(saved, /title|message|rollout|Synthetic/);
  for (const nativeUnread of [true, false]) {
    const native = new PendingTracker(false);
    await native.setPersistentUnread(false, { threads: [] });
    await native.observe(board('working', nativeUnread));
    const row = (await native.observe(board('idle', nativeUnread))).threads[0];
    assert.equal(row.failedAttention, false);
    assert.equal(row.pending, nativeUnread);
  }
});

test('the last Codex group end sets failure or stop, while active work and later ends take priority', async () => {
  const childId = id.replace(/0$/, '1');
  const root = { id, provider: 'codex', nativeUnread: null, lifecycleRunning: false, latestLifecycleKind: 'task_complete', latestLifecycleAtMs: now - 100 };
  const child = { id: childId, provider: 'codex', parentThreadId: id, isSubagent: true, threadSource: 'subagent', lifecycleRunning: false,
    latestLifecycleKind: 'failed', latestLifecycleAtMs: now };
  const row = (rootExtra = {}, childExtra = {}) => buildSwitchboardDashboard([{ ...root, ...rootExtra }, { ...child, ...childExtra }], [], now + 100).threads[0];
  assert.deepEqual([row().state, row().lastOutcome, row().failedAtMs], ['idle', 'failed', now]);
  const rootQuestion = row({ awaitingUserInput: true, latestUserQuestionAtMs: now - 10 });
  assert.equal(rootQuestion.questionPending, true);
  const active = row({ lifecycleRunning: true, agentActivityAtMs: now + 50, latestLifecycleKind: 'task_started', latestLifecycleAtMs: now + 50 });
  assert.deepEqual([active.state, active.lastOutcome, active.failedAtMs], ['working', '', 0]);
  const completed = row({ latestLifecycleAtMs: now + 100 });
  assert.deepEqual([completed.state, completed.lastOutcome, completed.completionAtMs], ['idle', '', now + 100]);
  const stopped = row({ latestLifecycleKind: 'turn_aborted', latestLifecycleAtMs: now + 100 });
  assert.deepEqual([stopped.state, stopped.lastOutcome, stopped.completionAtMs, stopped.failedAtMs], ['idle', 'stopped', 0, 0]);
  const historical = (await new PendingTracker(false).observe({ providers: [], threads: [stopped] })).threads[0];
  assert.deepEqual([historical.unread, historical.pending], [false, false]);
});

test('fresh remote permission waits stay Waiting after Read, a new wait is unread again, and stale waits give Unknown', async () => {
  const thread = { id: 'claude-desktop-code:cse_example', externalId: 'cse_example', provider: 'claude-desktop-code',
    source: 'claude-remote-cache', remoteObservedAtMs: now, remoteEnvironmentKind: 'anthropic_cloud',
    remoteSessionStatus: 'active', remoteWorkerStatus: 'requires_action', nativeUnread: true };
  const tracker = new PendingTracker(false);
  const scan = (extra = {}, clock = now) => tracker.observe(buildSwitchboardDashboard([{ ...thread, ...extra }], [], clock));
  const waiting = (await scan()).threads[0];
  assert.deepEqual([waiting.state, waiting.actionRequired, waiting.pending], ['waiting', true, true]);
  await tracker.acknowledge(waiting.id);
  const read = (await scan()).threads[0];
  assert.deepEqual([read.state, read.unread, read.actionRequired, read.actionAttention, read.pending], ['waiting', false, true, false, false]);
  assert.equal((await scan({ remoteWorkerStatus: 'idle' })).threads[0].pending, false);
  assert.equal((await scan()).threads[0].actionAttention, true);
  const stale = (await scan({}, now + 7 * 3_600_000)).threads[0];
  assert.deepEqual([stale.state, stale.actionRequired, stale.pending], ['unknown', false, false]);
});

test('Read moves a required action down: it stays Waiting with its mark until a new wait', async () => {
  const tracker = new PendingTracker(false);
  const base = { id: 'claude-desktop-code:local_action', externalId: 'local_action', provider: 'claude-desktop-code', lifecycleRunning: true,
    awaitingPermission: true, liveWaitingFor: 'permission prompt', pendingToolAtMs: now - 20_000, agentActivityAtMs: now - 20_000,
    latestTaskStartedAtMs: now - 30_000 };
  const other = { id: 'claude-desktop-code:local_other', externalId: 'local_other', provider: 'claude-desktop-code', lifecycleRunning: false,
    latestLifecycleKind: 'task_complete', latestLifecycleAtMs: now - 40_000, nativeUnread: false };
  const scan = async (extra = {}) => (await tracker.observe(buildSwitchboardDashboard([{ ...base, ...extra }, other], [], now))).threads
    .find((row) => row.id === base.id);
  const view = (row) => [row.state, row.actionRequired, row.actionAttention, row.pending, row.pendingSource, soundBits(row)];
  assert.deepEqual(view(await scan()), ['waiting', true, true, true, 'user-action', BIT_INPUT]);
  // An unread required action keeps its record.
  tracker.prune(now + 40 * 86_400_000, null, []);
  assert.ok(tracker.records[base.id]);
  // In the drawer the wait looks read here and plays nothing; out of the drawer its mark is back.
  await tracker.setDrawer(await scan(), true);
  assert.deepEqual([...view(await scan()), tracker.records[base.id].drawer], ['waiting', true, false, false, '', 0, 1]);
  await tracker.setDrawer(await scan(), false);
  assert.deepEqual(view(await scan()), ['waiting', true, true, true, 'user-action', BIT_INPUT]);
  await tracker.acknowledge(base.id);
  const read = await scan();
  assert.deepEqual(view(read), ['waiting', true, false, false, '', 0]);
  assert.equal(read.reason, 'Claude waits for your permission.');
  assert.deepEqual(view(await scan({ pendingToolAtMs: now - 10_000 })), ['waiting', true, true, true, 'user-action', BIT_INPUT]);
  // Unread marks the read wait again, as for other rows.
  await tracker.acknowledge(base.id);
  await tracker.markUnread(base.id);
  assert.deepEqual(view(await scan({ pendingToolAtMs: now - 10_000 })).slice(0, 4), ['waiting', true, false, true]);
  await tracker.acknowledge(base.id);
  assert.equal(tracker.records[base.id].actionAck, now - 10_000);
  // The mark lasts for one wait: an ended wait clears it.
  await scan({ awaitingPermission: false, liveWaitingFor: '' });
  assert.deepEqual([tracker.records[base.id].actionSeen, tracker.records[base.id].actionAck], [0, 0]);
});

test('a member required action without a wait time is unread again after it stopped waiting, and an offline member row keeps its mark', async () => {
  const tracker = new PendingTracker(false);
  const id = `m:${'a'.repeat(16)}:local_member`;
  const member = (fields) => ({ id, state: 'waiting', actionRequired: true, questionPending: false, nativeUnread: null, ...fields });
  const scan = async (row) => (await tracker.observe({ generatedAtMs: now, providers: [], threads: [row] })).threads[0];
  assert.equal((await scan(member())).actionAttention, true);
  await tracker.acknowledge(id);
  assert.deepEqual([(await scan(member())).actionAttention, (await scan(member())).pending], [false, false]);
  const offline = member({ state: 'unknown', actionRequired: false });
  Object.defineProperty(offline, OFFLINE_MEMBER, { value: true });
  await scan(offline);
  assert.equal((await scan(member())).actionAttention, false);
  await scan(member({ state: 'working', actionRequired: false }));
  assert.equal((await scan(member())).actionAttention, true);
});

test('browser rows show question, unread, then stop and name the actual end outcome', async () => {
  const node = () => ({ value: 'all', checked: false, dataset: {}, children: [], attributes: {},
    addEventListener() {}, setAttribute(key, value) { this.attributes[key] = value; },
    append(...children) { for (const child of children) this.insertBefore(child, null); },
    insertBefore(child, before) {
      child.remove();
      this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, child);
      child.parentNode = this;
    },
    remove() { if (this.parentNode) { this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1); this.parentNode = null; } },
    replaceChildren() {}, querySelectorAll() { return []; } });
  const nodes = Object.fromEntries(['search', 'app', 'status', 'archive', 'refresh', 'count', 'updated', 'notice', 'sessions'].map((key) => [key, node()]));
  nodes.search.value = '';
  const document = { hidden: true, getElementById: (key) => nodes[key], addEventListener() {}, createElement: node,
    createDocumentFragment: node };
  const context = vm.createContext({ document, window: { addEventListener() {} }, clearTimeout() {}, setTimeout() {},
    fetch: async () => ({ ok: true, json: async () => ({ generatedAtMs: now, providers: [], threads: [] }) }) });
  vm.runInContext(await readFile(new URL('../public/switchboard.js', import.meta.url), 'utf8'), context);
  for (const [extra, indicator, text] of [[{ lastOutcome: 'stopped' }, 'stop', 'Task stopped.'],
    [{ lastOutcome: 'stopped', unread: true }, 'dot', 'Task stopped.'],
    [{ lastOutcome: 'failed', unread: true, alert: true, failedAttention: true }, 'alert', 'Task failed.'],
    [{ lastOutcome: 'limit', unread: true, alert: true }, 'alert', 'Usage limit stopped the task.'],
    [{ actionRequired: true, unread: true, questionAttention: true }, 'question', 'A user action is required in the original app.'],
    [{ questionAttention: true }, 'question', 'A question needs your answer.'],
    [{ completionAttention: true, unread: true }, 'dot', 'Task completed.']]) {
    context.rowData = { id, title: 'Synthetic', providerLabel: 'Codex', state: 'idle', canOpen: false, ...extra };
    const row = vm.runInContext('sessionRow(rowData)', context);
    assert.equal(row.children[1].className, `attention ${indicator}`);
    assert.ok(row.attributes['aria-label'].includes(text));
    assert.ok(row.title.includes(text));
    if (indicator === 'alert') {
      assert.equal(row.children[1].textContent, '!');
      assert.ok(row.attributes['aria-label'].includes(extra.lastOutcome === 'failed' ? 'Failed.' : 'Stopped.'));
      assert.ok(row.attributes['aria-label'].includes('Unread in ASB.'));
    }
  }
  context.rowData = { id, title: 'Synthetic', providerLabel: 'Codex', state: 'working', canOpen: false, unread: false, lastOutcome: '' };
  assert.equal(vm.runInContext('sessionRow(rowData)', context).children.length, 1);
});

const discardEvent = (type, offset, extra = {}) => ({ timestamp: new Date(now + offset).toISOString(), payload: { type, ...extra } });
function discardThread(events, extra = {}) {
  const signals = parseRolloutSignals(jsonl(events));
  return { id, provider: 'codex', nativeUnread: null, ...signals, lifecycleRunning: signals.agentRunning, ...extra };
}
const discardBoard = (events, extra = {}, children = []) => buildSwitchboardDashboard([discardThread(events, extra), ...children], [], now + 1000);

test('Discard is one shot and suppresses only the armed successful end, including Persistent unread', async () => {
  for (const persistent of [false, true]) for (const nativeUnread of [null, false, true]) {
    const tracker = new PendingTracker(false);
    const events = [discardEvent('task_started', 0)];
    const working = await tracker.observe(discardBoard(events, { nativeUnread }));
    await tracker.setPersistentUnread(persistent, working);
    await tracker.setDiscard(working.threads[0], true);
    assert.deepEqual([working.threads[0].discardResult, working.threads[0].unread, working.threads[0].pending], [true, false, false]);
    events.push(discardEvent('task_complete', 10));
    const ended = (await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0];
    assert.deepEqual([ended.state, ended.discardResult, ended.unread, ended.pending, ended.retainedUnread], ['idle', false, false, false, false]);
    assert.equal(ended.nativeUnread, nativeUnread);
    events.push(discardEvent('task_started', 20));
    assert.equal((await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0].discardResult, false);
    events.push(discardEvent('task_complete', 30));
    const next = (await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0];
    assert.equal(next.pending, nativeUnread !== false || persistent);
  }
});

test('Discard preserves failed, question and manual attention and cancellation stays passive', async () => {
  for (const persistent of [false, true]) {
    const tracker = new PendingTracker(false);
    const events = [discardEvent('task_started', -100)];
    const working = await tracker.observe(discardBoard(events));
    await tracker.setPersistentUnread(persistent, working);
    await tracker.setDiscard(working.threads[0], true);
    events.push(questionCall('request_user_input_async', 'discard-question'));
    const question = (await tracker.observe(discardBoard(events))).threads[0];
    assert.deepEqual([question.discardResult, question.questionAttention, question.pending, question.unread], [true, true, true, false]);
    events.push(discardEvent('task_complete', 10, { error: { message: 'Synthetic error' } }));
    const failed = (await tracker.observe(discardBoard(events))).threads[0];
    assert.deepEqual([failed.discardResult, failed.failedAttention, failed.pending, failed.lastOutcome], [false, true, true, 'failed']);
    events.push(discardEvent('task_started', 20));
    const again = await tracker.observe(discardBoard(events));
    await tracker.setDiscard(again.threads[0], true);
    events.push(discardEvent('task_complete', 30));
    const keptFailure = (await tracker.observe(discardBoard(events))).threads[0];
    assert.equal(keptFailure.failedAttention, true);
    assert.equal(keptFailure.pending, true);
    await tracker.acknowledge(id);
    events.push(discardEvent('task_started', 40));
    const manual = await tracker.observe(discardBoard(events));
    await tracker.markUnread(id);
    await tracker.setDiscard(manual.threads[0], true);
    events.push(discardEvent('task_complete', 50));
    const manualEnd = (await tracker.observe(discardBoard(events))).threads[0];
    assert.deepEqual([manualEnd.manualUnread, manualEnd.unread, manualEnd.pending, manualEnd.discardResult], [true, true, true, false]);
    await tracker.acknowledge(id);
    events.push(discardEvent('task_started', 60));
    const stop = await tracker.observe(discardBoard(events));
    await tracker.setDiscard(stop.threads[0], true);
    events.push(discardEvent('turn_aborted', 70));
    const stopped = (await tracker.observe(discardBoard(events))).threads[0];
    assert.deepEqual([stopped.lastOutcome, stopped.pending, stopped.unread, stopped.discardResult], ['stopped', false, false, false]);
  }
});

test('Discard suppresses the first late native unread episode and preserves a later Read-to-Unread cycle', async () => {
  const tracker = new PendingTracker(false);
  const events = [discardEvent('task_started', 0)];
  const first = await tracker.observe(discardBoard(events, { nativeUnread: false }));
  await tracker.setPersistentUnread(true, first);
  await tracker.setDiscard(first.threads[0], true);
  events.push(discardEvent('task_complete', 10));
  assert.equal((await tracker.observe(discardBoard(events, { nativeUnread: false }))).threads[0].pending, false);
  const late = (await tracker.observe(discardBoard(events, { nativeUnread: true }))).threads[0];
  assert.deepEqual([late.nativeUnread, late.nativeAttention, late.unread, late.pending, late.retainedUnread], [true, false, false, false, false]);
  await tracker.observe(discardBoard(events, { nativeUnread: false }));
  const nextEpisode = (await tracker.observe(discardBoard(events, { nativeUnread: true }))).threads[0];
  assert.deepEqual([nextEpisode.nativeAttention, nextEpisode.pending], [true, true]);
});

test('Discard survives reload, Waiting and Unknown, validates numeric state, and clears on untimestamped Idle', async (t) => {
  const dir = await temp(t);
  const statePath = path.join(dir, 'pending.json');
  const tracker = new PendingTracker(statePath);
  const working = await tracker.observe(discardBoard([discardEvent('task_started', -100)]));
  await tracker.setDiscard(working.threads[0], true);
  const restart = new PendingTracker(statePath);
  const waiting = await restart.observe(discardBoard([discardEvent('task_started', -100), questionCall('request_user_input', 'blocking-discard')]));
  assert.equal(waiting.threads[0].state, 'waiting');
  assert.equal(restart.records[id].discard, 1);
  const unknown = await restart.observe(buildSwitchboardDashboard([discardThread([discardEvent('task_started', -100)])], [], now + 7 * 3_600_000));
  assert.equal(unknown.threads[0].state, 'unknown');
  assert.equal(restart.records[id].discard, 1);
  const idle = (await restart.observe({ providers: [], threads: [{ id, state: 'idle', nativeUnread: true, completionAtMs: 0 }] })).threads[0];
  assert.deepEqual([restart.records[id].discard, idle.discardResult, idle.pending], [0, false, true]);
  const saved = JSON.parse(await readFile(statePath, 'utf8'));
  assert.equal(saved.version, 1);
  for (const key of ['discard', 'discardedAt', 'discardStart', 'discardEnd', 'discardNative']) assert.ok(!(key in saved.records[id]) || typeof saved.records[id][key] === 'number', key);
  saved.records[id].discard = '1'; saved.records[id].discardedAt = -1; saved.records[id].discardStart = 'private'; saved.records[id].discardNative = 3;
  await writeFile(statePath, JSON.stringify(saved));
  const invalid = new PendingTracker(statePath); await invalid.load();
  assert.deepEqual([invalid.records[id].discard, invalid.records[id].discardedAt, invalid.records[id].discardStart, invalid.records[id].discardNative], [0, 0, 0, 0]);
});

test('Discard follows the linked group, keeps a late first child, and does not carry through an end/start gap', async () => {
  const childId = id.replace(/0$/, '1');
  const child = (events, extra = {}) => discardThread(events, { id: childId, isSubagent: true, parentThreadId: id,
    threadSource: 'subagent', createdAtMs: now - 95, ...extra });
  const tracker = new PendingTracker(false);
  const rootEvents = [discardEvent('task_started', -100)];
  let childEvents = [discardEvent('task_started', -90)];
  const working = await tracker.observe(discardBoard(rootEvents, {}, [child(childEvents)]));
  await tracker.setDiscard(working.threads[0], true);
  rootEvents.push(discardEvent('task_complete', -80));
  const rootEnded = (await tracker.observe(discardBoard(rootEvents, {}, [child(childEvents)]))).threads[0];
  assert.deepEqual([rootEnded.state, rootEnded.workingSinceMs, rootEnded.discardResult], ['working', now - 90, true]);
  childEvents.push(discardEvent('task_complete', -70), discardEvent('task_started', -60));
  const gap = (await tracker.observe(discardBoard(rootEvents, {}, [child(childEvents)]))).threads[0];
  assert.deepEqual([gap.state, gap.discardResult, gap.pending], ['working', false, false]);
  childEvents.push(discardEvent('task_complete', -50));
  assert.equal((await tracker.observe(discardBoard(rootEvents, {}, [child(childEvents)]))).threads[0].completionAttention, true);

  const late = new PendingTracker(false);
  const openRoot = [discardEvent('task_started', 0)];
  const missing = child([], { createdAtMs: now + 1 });
  const initial = await late.observe(discardBoard(openRoot, {}, [missing]));
  await late.setDiscard(initial.threads[0], true);
  openRoot.push(discardEvent('task_complete', 10));
  assert.equal((await late.observe(discardBoard(openRoot, {}, [missing]))).threads[0].state, 'unknown');
  const lateChild = child([discardEvent('task_started', 20)], { createdAtMs: now + 1 });
  assert.equal((await late.observe(discardBoard(openRoot, {}, [lateChild]))).threads[0].discardResult, true);
  const noCreation = { ...lateChild, createdAtMs: 0 };
  assert.equal((await late.observe(discardBoard(openRoot, {}, [noCreation]))).threads[0].discardResult, true);
  openRoot.push(discardEvent('task_started', 30));
  assert.equal((await late.observe(discardBoard(openRoot, {}, [noCreation]))).threads[0].discardResult, false);

  const rootGap = new PendingTracker(false);
  const first = await rootGap.observe(discardBoard([discardEvent('task_started', 0)]));
  await rootGap.setDiscard(first.threads[0], true);
  const next = (await rootGap.observe(discardBoard([discardEvent('task_started', 0), discardEvent('task_complete', 10), discardEvent('task_started', 20)]))).threads[0];
  assert.deepEqual([next.state, next.discardResult, next.pending], ['working', false, false]);
});

test('Discard scans current Working evidence, Keep uses the cache, and both retain local action protection', async (t) => {
  const tracker = new PendingTracker(false);
  let state = 'working';
  let sourceError = false;
  const server = createSwitchboardServer({ pendingTracker: tracker, now: () => now, dashboardWatchPaths: [], loadDashboard: async () => {
    if (sourceError) throw new SyntaxError('Synthetic internal source error');
    return { providers: [], threads: [{ id, state, nativeUnread: null, completionAtMs: 0 },
      { id: 'idle', state: 'idle', nativeUnread: null, completionAtMs: 0 }] };
  } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const route = `${base}/api/threads/${id}/discard-result`;
  const post = (url = route, headers = { Origin: base }, body = '{}') => fetch(url, { method: 'POST', headers, body });
  assert.equal((await fetch(route)).status, 405);
  assert.equal((await post(route, {})).status, 403);
  assert.equal((await post(route, { Origin: 'https://example.com' })).status, 403);
  const badHost = await new Promise((resolve, reject) => {
    const request = http.request(route, { method: 'POST', headers: { Origin: base, Host: 'example.com' } }, (response) => {
      response.resume(); resolve(response.statusCode);
    });
    request.on('error', reject); request.end('{}');
  });
  assert.equal(badHost, 403);
  const untouched = JSON.stringify(tracker.records);
  for (const body of ['null', '[]', '{"enabled":true}', '{broken']) {
    assert.equal((await post(route, { Origin: base }, body)).status, 400);
    assert.equal(JSON.stringify(tracker.records), untouched);
  }
  assert.equal((await post(`${base}/api/threads/missing/discard-result`)).status, 404);
  assert.equal((await post(`${base}/api/threads/idle/discard-result`)).status, 400);
  const armed = await (await post()).json();
  assert.deepEqual([armed.changed, armed.threadId, armed.thread.discardResult], [true, id, true]);
  const kept = await (await post(`${base}/api/threads/${id}/keep-result`)).json();
  assert.equal(kept.thread.discardResult, false);
  await tracker.markUnread(id);
  assert.equal((await post()).status, 200);
  state = 'idle';
  assert.equal((await post()).status, 400);
  assert.equal(tracker.records[id].manual, 1);
  assert.equal(tracker.records[id].discard, 0);
  sourceError = true;
  const beforeFailure = JSON.stringify(tracker.records);
  assert.equal((await post(`${base}/api/threads/${id}/keep-result`)).status, 200);
  assert.equal((await fetch(`${base}/api/dashboard?force=1`)).status, 500);
  assert.equal(JSON.stringify(tracker.records), beforeFailure);
});

test('an old Discard native mask cannot hide a same-time or later failed end', async () => {
  for (const offset of [10, 30]) {
    const tracker = new PendingTracker(false);
    const events = [discardEvent('task_started', 0)];
    const working = await tracker.observe(discardBoard(events, { nativeUnread: false }));
    await tracker.setDiscard(working.threads[0], true);
    events.push(discardEvent('task_complete', 10));
    await tracker.observe(discardBoard(events, { nativeUnread: false }));
    assert.equal(tracker.records[id].discardNative, 0);
    events.push(discardEvent('task_started', 20), discardEvent('task_complete', offset, { error: { message: 'Synthetic failure' } }));
    const failed = (await tracker.observe(discardBoard(events, { nativeUnread: true }))).threads[0];
    assert.deepEqual([failed.lastOutcome, failed.nativeAttention, failed.pending, failed.unread], ['failed', true, true, true]);
    if (offset > 10) assert.equal(tracker.records[id].discardedAt, 0);
  }
});

test('Claude cached root end/start evidence clears Discard across a missed Idle without changing native fields', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  const project = path.join(projectsDir, 'project');
  await mkdir(path.join(appDir, 'claude-code-sessions'), { recursive: true });
  await mkdir(project, { recursive: true });
  await writeFile(path.join(appDir, 'claude-code-sessions', `${localId}.json`), JSON.stringify({ sessionId: localId, cliSessionId: id }));
  const transcript = path.join(project, `${id}.jsonl`);
  const event = (type, offset, content) => ({ type, timestamp: new Date(now + offset).toISOString(), message: { content } });
  await writeFile(transcript, jsonl([event('user', 0, 'Start the synthetic task.')]) + '\n');
  const tracker = new PendingTracker(false);
  const scan = async () => {
    const source = await loadClaudeDesktopCodeThreads({ appDir, projectsDir, nowMs: now + 100 });
    return tracker.observe(buildSwitchboardDashboard(source.threads, [], now + 100));
  };
  const first = await scan(); await tracker.setDiscard(first.threads[0], true);
  await writeFile(transcript, jsonl([{ type: 'result', timestamp: new Date(now + 10).toISOString() },
    event('user', 20, 'Start the next synthetic task.')]) + '\n', { flag: 'a' });
  const next = (await scan()).threads[0];
  assert.deepEqual([next.state, next.discardResult, next.pending, next.nativeUnread], ['working', false, false, null]);
  await writeFile(transcript, jsonl([{ type: 'result', timestamp: new Date(now + 30).toISOString() }]) + '\n', { flag: 'a' });
  assert.equal((await scan()).threads[0].completionAttention, true);
});

test('Claude late linked starts and child-only end/start gaps retain the timer and one-shot Discard semantics', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  const project = path.join(projectsDir, 'project');
  const childDir = path.join(project, id, 'subagents');
  await mkdir(path.join(appDir, 'claude-code-sessions'), { recursive: true });
  await mkdir(childDir, { recursive: true });
  await writeFile(path.join(appDir, 'claude-code-sessions', `${localId}.json`), JSON.stringify({ sessionId: localId, cliSessionId: id }));
  const root = path.join(project, `${id}.jsonl`);
  const child = path.join(childDir, 'agent-linked.jsonl');
  const event = (type, offset, extra = {}) => ({ type, timestamp: new Date(now + offset).toISOString(), ...extra });
  await writeFile(root, jsonl([
    event('user', 0, { message: { content: 'Start the synthetic task.' } }),
    event('assistant', 1, { message: { content: [{ type: 'tool_use', id: 'agent-tool', name: 'Agent' }] } }),
    event('user', 2, { message: { content: [{ type: 'tool_result', tool_use_id: 'agent-tool' }] },
      toolUseResult: { isAsync: true, status: 'async_launched', agentId: 'linked' } }),
  ]) + '\n');
  const tracker = new PendingTracker(false);
  const scan = async (time = now + 100) => tracker.observe(buildSwitchboardDashboard((await loadClaudeDesktopCodeThreads({
    appDir, projectsDir, nowMs: time,
  })).threads, [], time));
  const first = await scan(); await tracker.setDiscard(first.threads[0], true);
  await writeFile(root, jsonl([event('result', 10)]) + '\n', { flag: 'a' });
  assert.equal((await scan()).threads[0].state, 'unknown');
  assert.equal(tracker.records[first.threads[0].id].discard, 1);
  await writeFile(child, jsonl([event('assistant', 20, { message: { content: [{ type: 'thinking' }] } })]) + '\n');
  const late = (await scan()).threads[0];
  assert.deepEqual([late.state, late.discardResult, late.workingSinceMs], ['working', true, now]);
  await writeFile(child, jsonl([event('result', 30), event('user', 40, { message: { content: 'Next child task.' } })]) + '\n', { flag: 'a' });
  const next = (await scan()).threads[0];
  assert.deepEqual([next.state, next.discardResult, next.pending, next.workingSinceMs], ['working', false, false, now]);
  await writeFile(child, jsonl([event('result', 50)]) + '\n', { flag: 'a' });
  // The child log ended without a task notification: the group ends after 10 s.
  assert.equal((await scan()).threads[0].state, 'working');
  assert.equal((await scan(now + 10_051)).threads[0].completionAttention, true);
});

test('Keep reuses warm snapshots while Discard rejects the reproduced two-ended-task cache gap', async (t) => {
  const tracker = new PendingTracker(false);
  let scans = 0;
  let sourceEvents = [discardEvent('task_started', 0)];
  const server = createSwitchboardServer({ pendingTracker: tracker, now: () => now + 1000, dashboardWatchPaths: [],
    loadDashboard: async () => { scans += 1; return discardBoard(sourceEvents); },
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (action) => fetch(`${base}/api/threads/${id}/${action}`, { method: 'POST', headers: { Origin: base }, body: '{}' });
  const warm = await (await fetch(`${base}/api/dashboard`)).json();
  assert.equal(warm.threads[0].state, 'working');
  assert.equal(scans, 1);
  for (let click = 0; click < 3; click += 1) assert.equal((await post('keep-result')).status, 200);
  assert.equal(scans, 1);
  assert.equal((await post('discard-result')).status, 200);
  assert.equal(scans, 2);
  assert.equal(tracker.records[id].discard, 1);
  assert.equal((await post('keep-result')).status, 200);
  assert.equal(scans, 2);
  assert.equal(tracker.records[id].discard, 0);

  sourceEvents.push(discardEvent('task_complete', 10), discardEvent('task_started', 20), discardEvent('task_complete', 30));
  assert.equal((await post('keep-result')).status, 200);
  assert.equal(scans, 2);
  assert.equal((await post('discard-result')).status, 400);
  assert.equal(scans, 3);
  assert.equal(tracker.records[id].discard, 0);
  const ended = await (await fetch(`${base}/api/dashboard`)).json();
  assert.deepEqual([ended.threads[0].state, ended.threads[0].completionAtMs, ended.threads[0].unread], ['idle', now + 30, true]);
  assert.equal((await post('keep-result')).status, 200);
  assert.equal(scans, 3);
});

// Next-task Discard: an Idle row arms its next task. The arm keeps until a task ends after it.
const idleEvents = () => [discardEvent('task_started', -100), discardEvent('task_complete', -90)];
const armNext = async (tracker, events, extra = {}) => {
  const idle = await tracker.observe(discardBoard(events, extra));
  assert.equal(idle.threads[0].state, 'idle');
  await tracker.setDiscard(idle.threads[0], true, true);
  return idle.threads[0];
};

test('a next-task Discard arm becomes a current-task arm at Working and discards the successful end', async () => {
  for (const persistent of [false, true]) for (const nativeUnread of [null, false]) {
    const tracker = new PendingTracker(false);
    const events = idleEvents();
    const idle = await tracker.observe(discardBoard(events, { nativeUnread }));
    await tracker.setPersistentUnread(persistent, idle);
    await tracker.setDiscard(idle.threads[0], true, true);
    const armed = idle.threads[0];
    assert.deepEqual([armed.state, armed.discardResult, armed.unread, armed.pending], ['idle', true, false, false]);
    assert.deepEqual([tracker.records[id].discard, tracker.records[id].discardNext], [1, 1]);
    // Another Idle scan with no new end keeps the arm.
    assert.equal((await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0].discardResult, true);
    events.push(discardEvent('task_started', 0));
    const working = (await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0];
    assert.deepEqual([working.state, working.discardResult], ['working', true]);
    assert.deepEqual([tracker.records[id].discard, tracker.records[id].discardNext], [1, 0]);
    events.push(discardEvent('task_complete', 10));
    const ended = (await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0];
    assert.deepEqual([ended.state, ended.discardResult, ended.unread, ended.pending, ended.retainedUnread, ended.completionAttention],
      ['idle', false, false, false, false, false]);
    assert.equal(ended.nativeUnread, nativeUnread);
    assert.deepEqual([tracker.records[id].discard, tracker.records[id].discardNext], [0, 0]);
    // The arm was for one task: the next task gives its normal completion attention.
    events.push(discardEvent('task_started', 20));
    assert.equal((await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0].discardResult, false);
    events.push(discardEvent('task_complete', 30));
    assert.equal((await tracker.observe(discardBoard(events, { nativeUnread }))).threads[0].pending, nativeUnread !== false || persistent);
  }
});

test('a next-task arm that became a current-task arm follows the current Working rules', async () => {
  const tracker = new PendingTracker(false);
  const events = idleEvents();
  await armNext(tracker, events);
  events.push(discardEvent('task_started', 0));
  assert.equal((await tracker.observe(discardBoard(events))).threads[0].discardResult, true);
  // A question keeps the arm and shows its own attention, as for any armed Working task.
  const asked = [...events, questionCall('request_user_input_async', 'next-question')];
  const question = (await tracker.observe(discardBoard(asked))).threads[0];
  assert.deepEqual([question.discardResult, question.questionAttention], [true, true]);
  // A proven new root task after an end clears the arm and discards that end, also when Idle was missed.
  events.push(discardEvent('task_complete', 10), discardEvent('task_started', 20));
  const next = (await tracker.observe(discardBoard(events))).threads[0];
  assert.deepEqual([next.state, next.discardResult, next.pending], ['working', false, false]);
  assert.deepEqual([tracker.records[id].discard, tracker.records[id].discardNext], [0, 0]);
});

test('Claude cached evidence: a next-task arm survives Idle scans, follows the new task, and discards its result', async (t) => {
  const dir = await temp(t);
  const appDir = path.join(dir, 'app');
  const projectsDir = path.join(dir, 'projects');
  const project = path.join(projectsDir, 'project');
  await mkdir(path.join(appDir, 'claude-code-sessions'), { recursive: true });
  await mkdir(project, { recursive: true });
  await writeFile(path.join(appDir, 'claude-code-sessions', `${localId}.json`), JSON.stringify({ sessionId: localId, cliSessionId: id }));
  const transcript = path.join(project, `${id}.jsonl`);
  const event = (type, offset, content) => ({ type, timestamp: new Date(now + offset).toISOString(), message: { content } });
  const append = (events) => writeFile(transcript, jsonl(events) + '\n', { flag: 'a' });
  await append([event('user', 0, 'Start the synthetic task.'), { type: 'result', timestamp: new Date(now + 10).toISOString() }]);
  const tracker = new PendingTracker(false);
  const scan = async () => {
    const source = await loadClaudeDesktopCodeThreads({ appDir, projectsDir, nowMs: now + 100 });
    return tracker.observe(buildSwitchboardDashboard(source.threads, [], now + 100));
  };
  const first = (await scan()).threads[0];
  assert.equal(first.state, 'idle');
  await tracker.setDiscard(first, true, true);
  assert.equal((await scan()).threads[0].discardResult, true);
  await append([event('user', 20, 'Start the next synthetic task.')]);
  const working = (await scan()).threads[0];
  assert.deepEqual([working.state, working.discardResult], ['working', true]);
  await append([{ type: 'result', timestamp: new Date(now + 30).toISOString() }]);
  const ended = (await scan()).threads[0];
  assert.deepEqual([ended.state, ended.discardResult, ended.completionAttention, ended.pending], ['idle', false, false, false]);
  // The next task after the discarded one is normal.
  await append([event('user', 40, 'Another synthetic task.')]);
  assert.equal((await scan()).threads[0].discardResult, false);
  await append([{ type: 'result', timestamp: new Date(now + 50).toISOString() }]);
  assert.equal((await scan()).threads[0].completionAttention, true);
});

test('a task that starts and ends between two scans is the armed task of a next-task arm', async () => {
  const tracker = new PendingTracker(false);
  const events = idleEvents();
  await armNext(tracker, events);
  events.push(discardEvent('task_started', 0), discardEvent('task_complete', 10));
  const ended = (await tracker.observe(discardBoard(events))).threads[0];
  assert.deepEqual([ended.state, ended.discardResult, ended.unread, ended.pending], ['idle', false, false, false]);
  assert.deepEqual([tracker.records[id].discard, tracker.records[id].discardNext, tracker.records[id].discardedAt], [0, 0, now + 10]);

  // A second task that runs when ASB scans again is not armed.
  const second = new PendingTracker(false);
  const secondEvents = idleEvents();
  await armNext(second, secondEvents);
  secondEvents.push(discardEvent('task_started', 0), discardEvent('task_complete', 10), discardEvent('task_started', 20));
  const working = (await second.observe(discardBoard(secondEvents))).threads[0];
  assert.deepEqual([working.state, working.discardResult, working.pending], ['working', false, false]);
  secondEvents.push(discardEvent('task_complete', 30));
  assert.equal((await second.observe(discardBoard(secondEvents))).threads[0].completionAttention, true);
});

test('a next-task arm keeps its failed dot and its stop square, and the arm clears in each case', async () => {
  for (const seenWorking of [true, false]) {
    for (const [kind, end] of [['failed', discardEvent('task_complete', 10, { error: { message: 'Synthetic failure' } })],
      ['stopped', discardEvent('turn_aborted', 10)]]) {
      const tracker = new PendingTracker(false);
      const events = idleEvents();
      await armNext(tracker, events);
      events.push(discardEvent('task_started', 0));
      if (seenWorking) assert.equal((await tracker.observe(discardBoard(events))).threads[0].discardResult, true);
      events.push(end);
      const ended = (await tracker.observe(discardBoard(events))).threads[0];
      assert.equal(ended.lastOutcome, kind, `${kind} ${seenWorking}`);
      assert.deepEqual([ended.discardResult, ended.failedAttention, ended.pending],
        kind === 'failed' ? [false, true, true] : [false, false, false], `${kind} ${seenWorking}`);
      assert.deepEqual([tracker.records[id].discard, tracker.records[id].discardNext], [0, 0]);
    }
  }
  // A muted row keeps a failed end that a next-task arm covers: it shows when the mute ends.
  const muted = new PendingTracker(false);
  const events = idleEvents();
  const idle = await armNext(muted, events);
  await muted.setMuted(idle, true);
  events.push(discardEvent('task_started', 0), discardEvent('task_complete', 10, { error: { message: 'Synthetic failure' } }));
  const failed = (await muted.observe(discardBoard(events))).threads[0];
  assert.deepEqual([failed.failedAttention, muted.records[id].discard], [false, 0]);
  await muted.setMuted(failed, false);
  assert.deepEqual([failed.failedAttention, failed.pending], [true, true]);
});

test('a late native unread mark after a discarded next-task end is acknowledged, and a later Read-to-Unread cycle is kept', async () => {
  const tracker = new PendingTracker(false);
  const events = idleEvents();
  const first = await tracker.observe(discardBoard(events, { nativeUnread: false }));
  await tracker.setPersistentUnread(true, first);
  await tracker.setDiscard(first.threads[0], true, true);
  events.push(discardEvent('task_started', 0), discardEvent('task_complete', 10));
  assert.equal((await tracker.observe(discardBoard(events, { nativeUnread: false }))).threads[0].pending, false);
  const late = (await tracker.observe(discardBoard(events, { nativeUnread: true }))).threads[0];
  assert.deepEqual([late.nativeUnread, late.nativeAttention, late.unread, late.pending, late.retainedUnread], [true, false, false, false, false]);
  await tracker.observe(discardBoard(events, { nativeUnread: false }));
  const again = (await tracker.observe(discardBoard(events, { nativeUnread: true }))).threads[0];
  assert.deepEqual([again.nativeAttention, again.pending], [true, true]);
});

test('a next-task arm stays through Idle, Waiting, and Unknown, shows only on Idle, and Keep clears both kinds', async (t) => {
  const state = (value, extra = {}) => ({ providers: [], threads: [{ id, state: value, nativeUnread: null, completionAtMs: 0, ...extra }] });
  const statePath = path.join(await temp(t), 'pending.json');
  const tracker = new PendingTracker(statePath);
  const idle = await tracker.observe(state('idle'));
  await tracker.setDiscard(idle.threads[0], true, true);
  assert.deepEqual([idle.threads[0].discardResult, idle.threads[0].pending], [true, false]);
  const restart = new PendingTracker(statePath);
  for (const [value, shown] of [['idle', true], ['waiting', false], ['unknown', false], ['idle', true]]) {
    const row = (await restart.observe(state(value))).threads[0];
    assert.deepEqual([row.state, row.discardResult], [value, shown]);
    assert.deepEqual([restart.records[id].discard, restart.records[id].discardNext], [1, 1]);
  }
  // Keep clears a next-task arm, and Keep clears a current-task arm.
  await restart.setDiscard((await restart.observe(state('idle'))).threads[0], false);
  assert.deepEqual([restart.records[id].discard, restart.records[id].discardNext], [0, 0]);
  const working = (await restart.observe(state('working'))).threads[0];
  await restart.setDiscard(working, true, true);
  assert.deepEqual([working.discardResult, restart.records[id].discard, restart.records[id].discardNext], [true, 1, 0]);
  // A current-task arm does not show on an Idle row.
  const stale = { ...working, state: 'idle' };
  restart.apply(stale);
  assert.equal(stale.discardResult, false);
  await restart.setDiscard(working, false);
  assert.deepEqual([working.discardResult, restart.records[id].discard, restart.records[id].discardNext], [false, 0, 0]);
  // A Waiting or Unknown row cannot take a new arm, with `next` or without.
  for (const value of ['waiting', 'unknown']) for (const next of [false, true]) {
    await assert.rejects(restart.setDiscard((await restart.observe(state(value))).threads[0], true, next), { statusCode: 400,
      message: next ? 'Mark next result read requires a Working or Idle task.' : 'Mark read when done requires a Working task.' });
  }
  // An Idle row takes an arm only with `next`.
  const row = (await restart.observe(state('idle'))).threads[0];
  await assert.rejects(restart.setDiscard(row, true), { statusCode: 400, message: 'Mark read when done requires a Working task.' });
  assert.deepEqual([restart.records[id].discard, restart.records[id].discardNext], [0, 0]);
});

test('discardNext defaults to 0, loads only with an armed Discard, and keeps a stale record for 30 days like discard', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  const old = { seen: 0, working: 0, pending: 0, ack: 0, lastSeen: now - 31 * 86_400_000 };
  const records = { legacy: { ...old, discard: 1 }, next: { ...old, discard: 1, discardNext: 1 }, stray: { ...old, discardNext: 1 },
    text: { ...old, discard: 1, discardNext: '1' }, plain: old };
  await writeFile(statePath, JSON.stringify({ version: 1, persistentUnread: true, pinnedOrder: [], records }));
  const tracker = new PendingTracker(statePath);
  await tracker.load();
  assert.deepEqual(Object.fromEntries(Object.entries(tracker.records).map(([key, value]) => [key, [value.discard, value.discardNext]])),
    { legacy: [1, 0], next: [1, 1], stray: [0, 0], text: [1, 0], plain: [0, 0] });
  assert.equal(tracker.warning, '');
  // The armed records stay; the others go, as for an old Discard.
  await tracker.observe({ providers: [], threads: [], generatedAtMs: now });
  assert.deepEqual(Object.keys(tracker.records).sort(), ['legacy', 'next', 'text']);
  const saved = JSON.parse(await readFile(statePath, 'utf8'));
  assert.deepEqual([saved.records.next.discardNext, saved.records.legacy.discardNext ?? 0], [1, 0]);
});

test('the Discard route takes {} for a Working task and exactly {"next":true} for an Idle task, and rejects other bodies', async (t) => {
  const tracker = new PendingTracker(false);
  let state = 'working';
  let scans = 0;
  const server = createSwitchboardServer({ pendingTracker: tracker, now: () => now, dashboardWatchPaths: [], loadDashboard: async () => {
    scans += 1;
    return { providers: [], threads: [{ id, state, nativeUnread: null, completionAtMs: 0 },
      { id: 'remote', state: 'idle', remote: true, nativeUnread: null, completionAtMs: 0 }] };
  } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (action, body = '{}', target = id) => fetch(`${base}/api/threads/${target}/${action}`,
    { method: 'POST', headers: { Origin: base }, body: typeof body === 'string' ? body : JSON.stringify(body) });
  const flags = () => [tracker.records[id].discard, tracker.records[id].discardNext];
  // {} works for a Working task as before and keeps the late-click protection for an Idle one.
  assert.equal((await post('discard-result')).status, 200);
  assert.deepEqual(flags(), [1, 0]);
  assert.equal((await post('keep-result')).status, 200);
  state = 'idle';
  const before = scans;
  assert.equal((await post('discard-result')).status, 400);
  assert.equal(scans, before + 1);
  assert.deepEqual(flags(), [0, 0]);
  // Only {"next":true} is a next-task body, and only for discard-result.
  const untouched = JSON.stringify(tracker.records);
  for (const body of ['{"next":false}', '{"next":1}', '{"next":"true"}', '{"next":null}', '{"next":true,"extra":1}', '{"extra":true}', 'null', '[]']) {
    const response = await post('discard-result', body);
    assert.deepEqual([response.status, (await response.json()).error], [400, 'Invalid ASB session action.'], body);
    assert.equal(JSON.stringify(tracker.records), untouched);
  }
  assert.equal((await post('discard-result', '{broken')).status, 400);
  assert.equal(JSON.stringify(tracker.records), untouched);
  for (const action of ['keep-result', 'mark-read', 'mark-unread', 'pin', 'drawer-in', 'mute']) {
    assert.equal((await post(action, { next: true })).status, 400, action);
  }
  assert.equal(JSON.stringify(tracker.records), untouched);
  // An Idle row arms its next task after a forced scan.
  const scanned = scans;
  const armed = await post('discard-result', { next: true });
  assert.equal(armed.status, 200);
  assert.equal(scans, scanned + 1);
  const body = await armed.json();
  assert.deepEqual([body.changed, body.threadId, body.thread.discardResult, body.thread.state], [true, id, true, 'idle']);
  assert.deepEqual(flags(), [1, 1]);
  const kept = await (await post('keep-result')).json();
  assert.deepEqual([kept.thread.discardResult, ...flags()], [false, 0, 0]);
  // A Working row arms its current task, with {"next":true} too.
  state = 'working';
  assert.equal((await post('discard-result', { next: true })).status, 200);
  assert.deepEqual(flags(), [1, 0]);
  assert.equal((await post('keep-result')).status, 200);
  // Any other state is refused with its own text, and nothing changes.
  for (const value of ['waiting', 'unknown']) {
    state = value;
    const refused = await post('discard-result', { next: true });
    assert.deepEqual([refused.status, (await refused.json()).error], [400, 'Mark next result read requires a Working or Idle task.']);
    assert.deepEqual(flags(), [0, 0]);
    assert.equal((await post('discard-result')).status, 400);
  }
  // A session on another machine keeps its refusal.
  state = 'idle';
  const remote = await post('discard-result', { next: true }, 'remote');
  assert.deepEqual([remote.status, (await remote.json()).error], [400, 'Mark read when done does not work on a session on another machine.']);
});

test('the mute route takes exactly one allowed duration and sets the end with the server clock', async (t) => {
  // Near the real time, so the response row (applied with Date.now()) still shows the mute as active.
  const clock = Date.now();
  const tracker = new PendingTracker(false);
  const server = createSwitchboardServer({ pendingTracker: tracker, now: () => clock, dashboardWatchPaths: [],
    loadDashboard: async () => ({ providers: [], threads: [{ id, state: 'waiting', questionPending: true, nativeUnread: null, completionAtMs: 0 }] }) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (action, body) => fetch(`${base}/api/threads/${id}/${action}`, { method: 'POST', headers: { Origin: base }, body });
  const asked = (await (await fetch(`${base}/api/dashboard`)).json()).threads[0];
  assert.deepEqual([asked.questionAttention, asked.pending], [true, true]);
  assert.deepEqual(MUTE_DURATIONS_MS, [1_800_000, 3_600_000, 28_800_000, 86_400_000]);
  for (const durationMs of MUTE_DURATIONS_MS) {
    const response = await post('mute', JSON.stringify({ durationMs }));
    assert.equal(response.status, 200, String(durationMs));
    const body = await response.json();
    assert.deepEqual([body.changed, body.threadId, body.thread.muted, body.thread.mutedUntilMs, body.thread.mutedAtMs], [true, id, true, clock + durationMs, clock]);
    // A muted row that had question attention asks for nothing.
    assert.deepEqual([body.thread.pending, body.thread.questionAttention, body.thread.questionPending], [false, false, true]);
    assert.deepEqual([tracker.records[id].muted, tracker.records[id].mutedUntil, tracker.records[id].mutedAt], [1, clock + durationMs, clock]);
  }
  const untouched = JSON.stringify(tracker.records);
  for (const body of ['{"durationMs":1000}', '{"durationMs":"3600000"}', '{"durationMs":3600000.5}', '{"durationMs":3600000,"x":1}', '{"next":true}']) {
    const response = await post('mute', body);
    assert.deepEqual([response.status, (await response.json()).error], [400, 'Invalid ASB session action.'], body);
    assert.equal(JSON.stringify(tracker.records), untouched, body);
  }
  const unmuteWithDuration = await post('unmute', '{"durationMs":3600000}');
  assert.deepEqual([unmuteWithDuration.status, (await unmuteWithDuration.json()).error], [400, 'Invalid ASB session action.']);
  assert.equal(JSON.stringify(tracker.records), untouched);
  const unmuted = await (await post('unmute', '{}')).json();
  assert.deepEqual([unmuted.thread.muted, unmuted.thread.mutedUntilMs, unmuted.thread.mutedAtMs, tracker.records[id].mutedUntil], [false, 0, 0, 0]);
  assert.deepEqual([unmuted.thread.pending, unmuted.thread.questionAttention], [true, true]);
  const untilUnmute = await (await post('mute', '{}')).json();
  assert.deepEqual([untilUnmute.thread.muted, untilUnmute.thread.mutedUntilMs, untilUnmute.thread.mutedAtMs, tracker.records[id].mutedUntil],
    [true, 0, clock, 0]);
  assert.equal(untilUnmute.thread.pending, false);
});

test('Mute and Unmute make the next dashboard read build again, and a timed Mute sets the next status check to its end', async (t) => {
  // Near the real time, so the response row (applied with Date.now()) still shows the mute as active.
  const clock = Date.now();
  let loads = 0;
  const tracker = new PendingTracker(false);
  // `nextStatusCheckAtMs` is not in the JSON, so the test reads it on the dashboard that the tracker observed.
  let observed = null;
  const observe = tracker.observe.bind(tracker);
  tracker.observe = async (...args) => (observed = await observe(...args));
  const server = createSwitchboardServer({ pendingTracker: tracker, now: () => clock, dashboardWatchPaths: [],
    loadDashboard: async () => { loads += 1; return { providers: [], generatedAtMs: clock, threads: [{ id, state: 'idle', nativeUnread: null, completionAtMs: 0 }] }; } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (action, body) => fetch(`${base}/api/threads/${id}/${action}`, { method: 'POST', headers: { Origin: base }, body });
  const read = async () => (await fetch(`${base}/api/dashboard`)).json();
  assert.equal((await read()).threads[0].muted, false);
  assert.equal(observed.nextStatusCheckAtMs, undefined);
  assert.equal((await read()).threads[0].muted, false);
  const cached = loads;
  assert.equal((await post('mute', '{"durationMs":3600000}')).status, 200);
  const muted = await read();
  assert.equal(loads, cached + 1);
  assert.deepEqual([muted.threads[0].muted, muted.threads[0].mutedAtMs, observed.nextStatusCheckAtMs], [true, clock, clock + 3_600_000]);
  assert.equal((await post('unmute', '{}')).status, 200);
  const unmuted = await read();
  assert.equal(loads, cached + 2);
  assert.deepEqual([unmuted.threads[0].muted, observed.nextStatusCheckAtMs], [false, undefined]);
});

test('malformed raw request targets return 400 and leave the ASB server available', async (t) => {
  let loads = 0;
  const server = createSwitchboardServer({ pendingStatePath: false, dashboardWatchPaths: [],
    loadDashboard: async () => { loads += 1; return { providers: [], threads: [] }; },
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const port = server.address().port;
  const response = await new Promise((resolve, reject) => {
    let text = '';
    const socket = net.createConnection({ host: '127.0.0.1', port }, () => {
      socket.end(`GET // HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nConnection: close\r\n\r\n`);
    });
    socket.on('data', (chunk) => { text += chunk.toString(); });
    socket.on('end', () => resolve(text));
    socket.on('error', reject);
  });
  assert.match(response, /^HTTP\/1\.1 400 /);
  assert.equal(loads, 0);
  const normal = await fetch(`http://127.0.0.1:${port}/api/dashboard`);
  assert.equal(normal.status, 200);
  assert.deepEqual((await normal.json()).threads, []);
  assert.equal(loads, 1);
});

test('npm start listens on loopback only', async (t) => {
  const dir = await temp(t);
  const probe = net.createServer().listen(0, '127.0.0.1');
  await once(probe, 'listening');
  const { port } = probe.address();
  await new Promise((resolve) => probe.close(resolve));
  const child = spawn(process.execPath, [fileURLToPath(new URL('../src/switchboard.mjs', import.meta.url))], { stdio: ['ignore', 'pipe', 'pipe'],
    env: { PATH: process.env.PATH, HOME: dir, PORT: String(port), XDG_STATE_HOME: path.join(dir, 'state'),
      XDG_CONFIG_HOME: path.join(dir, 'config'), XDG_DATA_HOME: path.join(dir, 'data') } });
  t.after(() => child.kill('SIGKILL'));
  let output = '';
  for await (const chunk of child.stdout) { output += chunk; if (output.includes('\n')) break; }
  assert.equal(output.trim(), `ASB: http://127.0.0.1:${port}`);
  const connect = (host) => new Promise((resolve) => {
    const socket = net.createConnection({ host, port, timeout: 2_000 }, () => { socket.destroy(); resolve('open'); });
    socket.on('timeout', () => { socket.destroy(); resolve('timeout'); });
    socket.on('error', (error) => resolve(error.code));
  });
  assert.equal(await connect('127.0.0.1'), 'open');
  const external = Object.values(os.networkInterfaces()).flat().find((address) => address.family === 'IPv4' && !address.internal);
  if (external) assert.equal(await connect(external.address), 'ECONNREFUSED');
  else t.diagnostic('No non-loopback IPv4 address. The refused-connect assert did not run.');
});

test('a row title is limited to 300 characters and keeps whole code points', () => {
  const row = (title) => buildSwitchboardDashboard([{ id, provider: 'codex', title, updatedAtMs: now }], [], now).threads[0];
  const long = row('a'.repeat(298) + '😀' + 'b'.repeat(20_000)).title;
  assert.deepEqual([[...long].length, long.endsWith('😀…')], [300, true]);
  assert.equal(row('😀'.repeat(300)).title, '😀'.repeat(300));
  assert.equal(row('').title, 'Untitled session');
});

test('OpenCode rows are list-only with OpenCode outcomes and unread, and opens are refused', async () => {
  const thread = (id, extra) => ({ id, externalId: id, provider: 'opencode', providerLabel: 'OpenCode', source: 'opencode-db',
    title: id, cwd: '/work/app', createdAtMs: now - 60_000, updatedAtMs: now - 1_000, lifecycleRunning: false, ...extra });
  const rows = Object.fromEntries(buildSwitchboardDashboard([
    thread('ses_done', { latestLifecycleKind: 'task_complete', latestLifecycleAtMs: now - 5_000, latestTaskEndedAtMs: now - 5_000,
      nativeUnread: true, readStatus: 'unread' }),
    thread('ses_failed', { latestLifecycleKind: 'failed', latestLifecycleAtMs: now - 6_000, latestTaskEndedAtMs: now - 6_000,
      nativeUnread: false, readStatus: 'read' }),
    thread('ses_stopped', { latestLifecycleKind: 'turn_aborted', latestLifecycleAtMs: now - 7_000, latestTaskEndedAtMs: now - 7_000,
      nativeUnread: null, readStatus: 'unknown' }),
    thread('ses_working', { lifecycleRunning: true, agentStartedAtMs: now - 30_000, agentActivityAtMs: now - 2_000 }),
  ], [], now).threads.map((row) => [row.id, row]));
  for (const row of Object.values(rows)) {
    assert.deepEqual([row.provider, row.providerLabel, row.canOpen, row.appDeepLink], ['opencode', 'OpenCode', false, '']);
  }
  assert.deepEqual([rows.ses_done.state, rows.ses_done.lastOutcome, rows.ses_done.completionAtMs, rows.ses_done.nativeUnread, rows.ses_done.readStatus],
    ['idle', '', now - 5_000, true, 'unread']);
  assert.deepEqual([rows.ses_failed.lastOutcome, rows.ses_failed.failedAtMs, rows.ses_failed.completionAtMs, rows.ses_failed.readStatus],
    ['failed', now - 6_000, 0, 'read']);
  assert.deepEqual([rows.ses_stopped.lastOutcome, rows.ses_stopped.completionAtMs, rows.ses_stopped.nativeUnread], ['stopped', 0, null]);
  assert.deepEqual([rows.ses_working.state, rows.ses_working.workingSinceMs, rows.ses_working.lastOutcome], ['working', now - 30_000, '']);
  let calls = 0;
  const runCommand = async () => { calls += 1; };
  for (const row of [rows.ses_done, { ...rows.ses_done, canOpen: true, appDeepLink: 'opencode://session/ses_done' }]) {
    await assert.rejects(openSwitchboardThread(row, { runCommand }), { message: 'OpenCode cannot open one session from a link.' });
    await assert.rejects(openSwitchboardThread(row, { runCommand, launcher: '/usr/bin/codex' }), { message: 'OpenCode cannot open one session from a link.' });
  }
  assert.equal(calls, 0);
});

test('a local OpenCode row opens in a new kitty window only with kitty and opencode on Linux PATH', async (t) => {
  const dir = await temp(t);
  const thread = (extra) => ({ id: 'ses_open', externalId: 'ses_open', provider: 'opencode', source: 'opencode-db',
    title: 'Open me', cwd: dir, createdAtMs: now - 60_000, updatedAtMs: now - 1_000, lifecycleRunning: false, ...extra });
  const row = (extra, programs = { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }) =>
    buildSwitchboardDashboard([thread(extra)], [], now, undefined, new Map(), null, programs).threads[0];
  const flags = (extra, programs) => {
    const built = row(extra, programs);
    return [built.canOpen, built.opensInKitty === true];
  };
  assert.deepEqual(flags({}), [true, true]);
  for (const extra of [{ remote: true }, { archived: true }, { externalId: 'nope' }, { externalId: `ses_${'a'.repeat(65)}` },
    { cwd: 'relative/dir' }, { cwd: '' }]) assert.deepEqual(flags(extra), [false, false], JSON.stringify(extra));
  assert.deepEqual(flags({}, null), [false, false]);
  // The open spawns kitty with the folder, the opencode path, and the session ID, as an argv array with no shell.
  const calls = [];
  const spawn = (command, args, options) => {
    calls.push([command, args, options]);
    const child = { once: (event, fn) => { if (event === 'spawn') fn(); return child; }, unref: () => {} };
    return child;
  };
  // A fake empty /proc finds no kitty window, so the open starts a new window, not a focus.
  const procDir = await temp(t);
  const result = await openSwitchboardThread(row({}), { findPrograms: async () => ({ kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }),
    spawn, procDir, exec: async () => { throw new Error('no kitty here'); } });
  assert.deepEqual([result.opened, result.method], [true, 'opencode-kitty']);
  assert.deepEqual(calls, [['/usr/bin/kitty', ['--directory', dir, '/usr/bin/opencode', '--session', 'ses_open'],
    { detached: true, stdio: 'ignore' }]]);
  // A missing folder and a non-Linux platform keep the old error, and spawn nothing.
  calls.length = 0;
  await assert.rejects(openSwitchboardThread(row({ cwd: path.join(dir, 'gone') }), {
    findPrograms: async () => ({ kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }), spawn }), { message: 'The session folder is gone.' });
  await assert.rejects(openSwitchboardThread(row({}), { platform: 'darwin', spawn }), { message: 'OpenCode cannot open one session from a link.' });
  await assert.rejects(openSwitchboardThread(row({}), { findPrograms: async () => null, spawn }), { message: 'OpenCode cannot open one session from a link.' });
  assert.equal(calls.length, 0);
});

test('the registered OpenCode source loads from its fixed folder, is watched there, and stays off when disabled', async (t) => {
  const homeDir = await mkdtemp(path.join(os.tmpdir(), 'asb-opencode-source-'));
  t.after(() => rm(homeDir, { recursive: true, force: true }));
  const registry = new AppSourceRegistry({ homeDir, env: {}, platform: 'linux', discoverPersonal: false });
  const sources = await registry.read();
  const dataDir = path.join(homeDir, '.local', 'share', 'opencode');
  const calls = [];
  const loadOpenCode = async (options) => {
    calls.push(options);
    return { provider: { installed: true, status: 'ready' }, threads: [{ id: 'ses_one', externalId: 'ses_one', provider: 'opencode',
      source: 'opencode-db', title: 'One', lifecycleRunning: false, nativeUnread: true, readStatus: 'unread' }] };
  };
  const procDir = await temp(t);
  // No Rune handler: the row stays list-only, whatever desktop files this PC has (the Rune test covers the handler case).
  const load = (list) => loadSwitchboardDashboard({ sources: list, nowMs: now, loadOpenCode, procDir, findRune: async () => '',
    loadCodex: async () => ({ threads: [] }), loadClaude: async () => ({ threads: [] }) });
  const missing = await load(sources);
  assert.equal(calls.length, 0);
  assert.equal(missing.providers.find((item) => item.id === 'opencode').status, 'missing');
  await mkdir(dataDir, { recursive: true });
  const board = await load(sources);
  assert.deepEqual(calls, [{ dataDir, stateDir: defaultOpenCodeStateDir(), cacheScope: dataDir, nowMs: now, maxCount: 5000 }]);
  assert.equal(board.providers.find((item) => item.id === 'opencode').status, 'ready');
  const row = board.threads.find((item) => item.provider === 'opencode');
  assert.deepEqual([row.id, row.externalId, row.sourceId, row.sourceLabel, row.canOpen, row.nativeUnread],
    ['ses_one', 'ses_one', 'opencode', 'OpenCode', false, true]);
  const disabled = await load(sources.map((item) => item.id === 'opencode' ? { ...item, enabled: false } : item));
  assert.equal(calls.length, 1);
  assert.equal(disabled.providers.find((item) => item.id === 'opencode').status, 'disabled');
  assert.equal(disabled.threads.some((item) => item.provider === 'opencode'), false);
  const spec = switchboardWatchPaths({ homeDir, openCodeDir: dataDir }).find((item) => item.source === 'opencode');
  assert.deepEqual([spec.path, spec.optional], [dataDir, true]);
  assert.deepEqual(['opencode.db', 'opencode.db-wal', 'opencode.db-shm', 'auth.json', 'log', ''].map((name) => spec.acceptEvent(name)),
    [true, true, false, false, false, true]);
});

test('a local OpenCode row gets inTerminal from a live TUI, by session ID or by a unique folder and title, on Linux only', async (t) => {
  const procDir = await temp(t);
  const addProc = async (pid, comm, ppid, args, env = {}, cwd) => {
    await mkdir(path.join(procDir, String(pid)));
    await writeFile(path.join(procDir, String(pid), 'stat'), `${pid} (${comm}) S ${ppid} 1 1 0 -1 0 0 0 0 0 0 0 0 20 0 1 0 4377321 0\n`);
    await writeFile(path.join(procDir, String(pid), 'cmdline'), args.map((arg) => `${arg}\0`).join(''));
    await writeFile(path.join(procDir, String(pid), 'environ'), Object.entries(env).map(([key, value]) => `${key}=${value}\0`).join(''));
    if (cwd) await symlink(cwd, path.join(procDir, String(pid), 'cwd'));
  };
  await addProc(200, 'kitty', 1, []);
  await addProc(300, 'bash', 200, []);
  await addProc(400, 'opencode', 300, ['/usr/bin/opencode', '--session', 'ses_terminal'],
    { KITTY_WINDOW_ID: '7', KITTY_LISTEN_ON: 'unix:@kitty-200' }, '/work/folder');
  const openCodeThread = (id, extra) => ({ id, externalId: id, provider: 'opencode', source: 'opencode-db', title: id, cwd: '/work/folder',
    updatedAtMs: now, lifecycleRunning: false, ...extra });
  const exec = async () => JSON.stringify([{ tabs: [{ windows: [{ id: 7, title: 'OC | Titled session' }] }] }]);
  const calls = [];
  const sources = [{ id: 'opencode', provider: 'opencode', label: 'OpenCode', enabled: true, builtin: true, dataDir: procDir }];
  const load = (threads, options = {}) => loadSwitchboardDashboard({ nowMs: now, sources, loadCodex: async () => ({ threads: [] }),
    loadClaude: async () => ({ threads: [] }), loadOpenCode: async () => ({ threads }), procDir,
    findPrograms: async () => ({ kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }),
    exec: async (args) => { calls.push(args); return exec(args); }, ...options });
  const rows = async (threads, options) => Object.fromEntries((await load(threads, options)).threads.map((row) => [row.externalId, row]));
  const withTerminal = await rows([openCodeThread('ses_terminal'), openCodeThread('ses_desktop', { cwd: '/work/elsewhere' })]);
  assert.deepEqual([withTerminal.ses_terminal.inTerminal, withTerminal.ses_terminal.surface, withTerminal.ses_terminal.canOpen,
    withTerminal.ses_terminal.opensInKitty, withTerminal.ses_terminal.providerLabel], [true, 'app', true, true, 'OpenCode']);
  assert.equal('inTerminal' in withTerminal.ses_desktop, false);
  // A TUI with no session argument keeps its kitty window: its one `ls` per load gives the folder and the title.
  assert.deepEqual(calls, []);
  await addProc(401, 'opencode', 300, ['/usr/bin/opencode'], { KITTY_WINDOW_ID: '7', KITTY_LISTEN_ON: 'unix:@kitty-200' }, '/work/folder');
  // A title match needs exactly one local, not archived thread with that folder and title; two give none.
  const titleRows = await rows([openCodeThread('ses_one', { title: 'Titled session' }), openCodeThread('ses_two', { title: 'Titled session' }),
    openCodeThread('ses_three', { title: 'Titled session', cwd: '/work/other' })], { nowMs: now + 10_000 });
  assert.deepEqual(Object.keys(titleRows).filter((key) => titleRows[key].inTerminal), []);
  assert.deepEqual(calls, [['@', '--to', 'unix:@kitty-200', 'ls']]);
  const unique = await rows([openCodeThread('ses_one', { title: 'Titled session' }), openCodeThread('ses_two', { title: 'Another session' })],
    { nowMs: now + 20_000 });
  assert.deepEqual([unique.ses_one.inTerminal, 'inTerminal' in unique.ses_two], [true, false]);
  // One scan for 5 s; the next load after that scans again.
  const before = calls.length;
  await load([openCodeThread('ses_terminal')], { nowMs: now + 20_000 + 4_000 });
  assert.equal(calls.length, before);
  await load([openCodeThread('ses_terminal')], { nowMs: now + 20_000 + 6_000 });
  assert.equal(calls.length, before + 1);
  // Non-Linux does not scan, and a scan error marks nothing.
  const mac = await load([openCodeThread('ses_terminal')], { nowMs: now + 40_000, platform: 'darwin' });
  assert.equal(mac.threads.some((row) => row.inTerminal), false);
  const failing = await load([openCodeThread('ses_terminal'), openCodeThread('ses_title', { title: 'Titled session' })],
    { nowMs: now + 50_000, exec: async () => { throw new Error('no kitty'); }, platform: 'linux' });
  // A kitty error skips that socket: the session ID still marks, the title match does not.
  assert.deepEqual(failing.threads.map((row) => [row.externalId, row.inTerminal === true]).sort(),
    [['ses_terminal', true], ['ses_title', false]]);
});

test('the registered Claude source lists Claude Code CLI sessions when its app folder does not exist', async (t) => {
  const homeDir = await mkdtemp(path.join(os.tmpdir(), 'asb-claude-source-'));
  t.after(() => rm(homeDir, { recursive: true, force: true }));
  const registry = new AppSourceRegistry({ homeDir, env: {}, platform: 'linux', discoverPersonal: false });
  const sources = await registry.read();
  const claude = sources.find((item) => item.id === 'claude-desktop-code');
  const appDir = path.join(homeDir, '.config', 'Claude');
  const projectsDir = path.join(homeDir, '.claude', 'projects');
  assert.equal(claude.dataDir, appDir);
  assert.equal(claude.projectsDir, projectsDir);
  await assert.rejects(stat(appDir), { code: 'ENOENT' });
  const sessionId = 'cccccccc-dddd-4eee-8fff-000000000000';
  const project = path.join(projectsDir, 'synthetic-project');
  await mkdir(project, { recursive: true });
  const transcript = path.join(project, `${sessionId}.jsonl`);
  const at = (offset) => new Date(now + offset).toISOString();
  await writeFile(transcript, jsonl([
    { type: 'user', timestamp: at(-60_000), sessionId, cwd: '/work/cli', entrypoint: 'cli', message: { role: 'user', content: 'Synthetic task' } },
    { type: 'assistant', timestamp: at(-30_000), sessionId, message: { role: 'assistant', content: [{ type: 'text', text: 'Done.' }], stop_reason: 'end_turn' } },
  ]) + '\n');
  // Both file time and last turn must be in the CLI reader's 7-day window.
  await utimes(transcript, now / 1000, now / 1000);
  const load = () => loadSwitchboardDashboard({ sources, nowMs: now,
    loadCodex: async () => ({ threads: [] }), loadOpenCode: async () => ({ threads: [] }) });
  const board = await load();
  const provider = board.providers.find((item) => item.id === 'claude-desktop-code');
  assert.deepEqual([provider.status, provider.message], ['ready', '']);
  assert.deepEqual(board.threads.filter((row) => row.provider === 'claude-desktop-code')
    .map((row) => [row.surface, row.providerLabel, row.externalId, row.sourceId]), [['cli', 'Claude Code CLI', sessionId, 'claude-desktop-code']]);
  await rm(project, { recursive: true });
  const missing = await load();
  assert.equal(missing.providers.find((item) => item.id === 'claude-desktop-code').status, 'missing');
  assert.equal(missing.threads.some((row) => row.provider === 'claude-desktop-code'), false);
  await mkdir(path.dirname(appDir), { recursive: true });
  await writeFile(appDir, 'synthetic');
  assert.equal((await load()).providers.find((item) => item.id === 'claude-desktop-code').status, 'error');
  const paths = switchboardWatchPaths({ homeDir, appDir });
  assert.equal(paths.find((item) => item.path === path.join(appDir, 'claude-code-sessions')).optional, true);
  assert.equal(paths.find((item) => item.path === projectsDir).optional, undefined);
});

test('localMachineName keeps a short safe host name', () => {
  assert.equal(localMachineName('homeLP.lan'), 'homeLP');
  assert.equal(localMachineName('work lp_2-x.example.com'), 'worklp_2-x');
  assert.equal(localMachineName('a'.repeat(40)), 'a'.repeat(32));
  assert.equal(localMachineName('..'), 'This PC');
  assert.equal(localMachineName('ö€'), 'This PC');
  assert.equal(localMachineName(''), 'This PC');
});

test('rows carry the surface and machine fields, and CLI rows are view only', () => {
  const codexId = '019de5f1-9dc2-7f82-9e2d-5f0d4a7d2f11';
  const desktopId = 'local_019de5f1-9dc2-7f82-9e2d-5f0d4a7d2f12';
  const codex = (id, source) => ({ id, externalId: id, provider: 'codex', source, title: source, updatedAtMs: now - 1000 });
  const threads = [
    codex(codexId, 'vscode'),
    ...['cli', 'exec', 'Terminal', 'tui'].map((source, index) => codex(`019de5f1-9dc2-7f82-9e2d-5f0d4a7d2f2${index}`, source)),
    { id: 'claude-desktop-code:desktop', externalId: desktopId, provider: 'claude-desktop-code', source: 'claude-desktop-code', title: 'Desktop' },
    { id: 'cli:abc', externalId: 'abc', provider: 'claude-desktop-code', source: 'claude-cli', surface: 'cli', title: 'CLI',
      cliNoTranscript: true },
    { id: 'ses_one', externalId: 'ses_one', provider: 'opencode', source: 'opencode-db', title: 'OpenCode' },
  ];
  const machine = { machineId: '0123456789abcdef', machineName: 'homeLP' };
  const board = buildSwitchboardDashboard(threads, [], now, machine);
  const byTitle = Object.fromEntries(board.threads.map((row) => [row.title, row]));
  const fields = (row) => [row.surface, row.providerLabel, row.canOpen, row.appDeepLink];
  assert.deepEqual(fields(byTitle.vscode), ['app', 'Codex', true, `codex://threads/${codexId}`]);
  for (const source of ['cli', 'exec', 'Terminal', 'tui']) assert.deepEqual(fields(byTitle[source]), ['cli', 'Codex CLI', false, '']);
  assert.deepEqual(fields(byTitle.Desktop), ['app', 'Claude Desktop Code', true, `claude://code/continue?session=${encodeURIComponent(desktopId)}`]);
  assert.deepEqual(fields(byTitle.CLI), ['cli', 'Claude Code CLI', false, '']);
  assert.deepEqual(fields(byTitle.OpenCode), ['app', 'OpenCode', false, '']);
  assert.deepEqual([byTitle.CLI.state, byTitle.CLI.reason], ['idle', 'The CLI session has no task yet.']);
  for (const row of board.threads) {
    assert.deepEqual([row.machineId, row.machineName, row.remote, row.globalId, row.remoteCache],
      ['0123456789abcdef', 'homeLP', false, `0123456789abcdef:${row.id}`, false]);
  }
  // Without a machine ID (no gateway or no certificate) the global ID is empty.
  const plain = buildSwitchboardDashboard(threads.slice(0, 1), [], now);
  assert.deepEqual([plain.threads[0].machineId, plain.threads[0].machineName, plain.threads[0].globalId],
    ['', localMachineName(), '']);
});

test('a CLI or remote session never opens from ASB', async () => {
  const id = '019de5f1-9dc2-7f82-9e2d-5f0d4a7d2f11';
  const row = { id, externalId: id, provider: 'codex', canOpen: true, appDeepLink: `codex://threads/${id}` };
  const calls = [];
  const runCommand = async (...args) => { calls.push(args); };
  for (const blocked of [{ ...row, surface: 'cli' }, { ...row, surface: 'app', remote: true }]) {
    await assert.rejects(openSwitchboardThread(blocked, { runCommand }), /This session cannot open from ASB\./);
  }
  assert.equal(calls.length, 0);
});

test('one Claude CLI row stays per session when two sources list it', async () => {
  const cli = (id, externalId, extra = {}) => ({ id, externalId, provider: 'claude-desktop-code', source: 'claude-cli', surface: 'cli',
    title: id, updatedAtMs: now - 1000, ...extra });
  const board = await loadSwitchboardDashboard({ nowMs: now, loadCodex: async () => ({ threads: [] }),
    loadClaude: async () => ({ threads: [
      cli('first:cli:s1', 's1', { cliNoTranscript: true }), cli('second:cli:s1', 's1'),
      cli('first:cli:s2', 's2'), cli('second:cli:s2', 's2'),
      cli('first:cli:s3', 's3', { cliNoTranscript: true }), cli('second:cli:s3', 's3', { cliNoTranscript: true }),
    ] }) });
  assert.deepEqual(board.threads.map((row) => row.id).sort(), ['first:cli:s2', 'first:cli:s3', 'second:cli:s1']);
});

test('the server passes the machine identity to the dashboard load', async (t) => {
  const seen = [];
  let identity = { machineId: '', machineName: 'homeLP' };
  const server = createSwitchboardServer({ pendingStatePath: false, dashboardWatchPaths: [], machineIdentity: () => identity,
    loadDashboard: async (options) => { seen.push(options); return { providers: [], threads: [] }; } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  await fetch(`${base}/api/dashboard?force=1`).then((response) => response.json());
  identity = { machineId: '0123456789abcdef', machineName: 'homeLP' };
  await fetch(`${base}/api/dashboard?force=1`).then((response) => response.json());
  assert.deepEqual(seen.map((options) => options.machine), [{ machineId: '', machineName: 'homeLP' },
    { machineId: '0123456789abcdef', machineName: 'homeLP' }]);
  const plain = createSwitchboardServer({ pendingStatePath: false, dashboardWatchPaths: [],
    loadDashboard: async (options) => { seen.push(options); return { providers: [], threads: [] }; } });
  await new Promise((resolve) => plain.listen(0, '127.0.0.1', resolve));
  t.after(() => { plain.closeAllConnections(); return new Promise((resolve) => plain.close(resolve)); });
  await fetch(`http://127.0.0.1:${plain.address().port}/api/dashboard`).then((response) => response.json());
  assert.deepEqual(seen.at(-1).machine, { machineId: '', machineName: localMachineName() });
});

test('OpenCode bridge sender resolves to its row and exports both message keys', () => {
  const id = 'ses_asbTestOpenCode01', bridgeId = '18284f68-b2c6-5cca-8fb7-12d5973743f9';
  const threads = [{ id, externalId: id, provider: 'opencode' },
    { id: 'claude', externalId: 'local_claude', provider: 'claude-desktop-code',
      incomingMessages: [{ from: bridgeId, atMs: now }] }];
  const messages = resolveSessionMessages(threads, threads, { sinceMs: now - 60_000, untilMs: now });
  assert.deepEqual(messages, [{ from: id, to: 'claude', atMs: now }]);
  assert.deepEqual(sessionMessageKeys(messages).keysByRow.get(id), [id, bridgeId]);
});

test('OpenCode receiver resolves an incoming Claude CLI session ID', () => {
  const threads = [{ id: 'ses_asbTestOpenCode01', externalId: 'ses_asbTestOpenCode01', provider: 'opencode',
    incomingMessages: [{ from: '00000000-0000-4000-8000-000000000001', atMs: now }] },
  { id: 'claude', externalId: 'local_claude', cliSessionId: '00000000-0000-4000-8000-000000000001', provider: 'claude-desktop-code' }];
  assert.deepEqual(resolveSessionMessages(threads, threads, { sinceMs: now - 60_000, untilMs: now }),
    [{ from: 'claude', to: 'ses_asbTestOpenCode01', atMs: now }]);
});

test('sendName T2 engine selects one live unique local or member registry name', async (t) => {
  const { chmod } = await import('node:fs/promises');
  const { processStart } = await import('../src/claude-registry.mjs');
  const { exportLocalSessions, mergePeerRows } = await import('../src/machine-peers.mjs');
  const home = await temp(t);
  const configDir = path.join(home, 'caller');
  const sessions = path.join(configDir, 'sessions');
  await mkdir(sessions, { recursive: true, mode: 0o700 });
  await chmod(sessions, 0o700);
  const otherDir = path.join(home, 'other');
  await mkdir(path.join(otherDir, 'sessions'), { recursive: true, mode: 0o700 });
  const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  t.after(() => child.kill());
  const start = await processStart(process.pid);
  const childStart = await processStart(child.pid);
  assert.ok(start && childStart);
  const uuid = '11111111-1111-4111-8111-111111111111';
  const prior = '22222222-2222-4222-8222-222222222222';
  const self = { machineId: 'a'.repeat(16), name: 'desk' };
  const member = { machineId: 'b'.repeat(16), name: 'homelp', online: true };
  const scope = 'ab'.repeat(16);
  const sources = ['codex', 'claude-desktop-code', 'opencode', 'antigravity'].map((provider) => ({ id: provider, provider, label: provider, enabled: true }));
  let memberOnline = true;
  let memberMode = false;
  let current;
  const server = createSwitchboardServer({ sourceToken: 'synthetic-token', pendingStatePath: false, palettePath: false,
    dashboardWatchPaths: [], sourceRegistry: { read: async () => sources },
    machineIdentity: () => ({ machineId: self.machineId, machineName: self.name }), referenceScopes: () => () => scope,
    machineGroup: { status: async () => ({ members: [{ ...member, online: memberOnline }] }), merge: (dashboard) => {
      if (!memberMode) return;
      const remote = buildSwitchboardDashboard([current], [], Date.now(), { machineId: member.machineId, machineName: member.name });
      remote.threads[0].referenceScope = scope;
      mergePeerRows(dashboard, [{ member, sessions: exportLocalSessions(remote, member), online: memberOnline, lastOkAtMs: Date.now() }], self);
    } },
    loadDashboard: async () => buildSwitchboardDashboard(memberMode ? [] : [current], [], Date.now()) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const record = async (sessionId, entrypoint = 'cli', name = 'sample', duplicate) => {
    await rm(path.join(sessions, `${child.pid}.json`), { force: true });
    await writeFile(path.join(sessions, `${process.pid}.json`), JSON.stringify({ pid: process.pid, procStart: start, sessionId, entrypoint, name }));
    if (duplicate) await writeFile(path.join(sessions, `${child.pid}.json`), JSON.stringify({ pid: child.pid, procStart: childStart, ...duplicate }));
  };
  const resolve = async ({ short = false, folder = configDir, missing = false } = {}) => {
    const board = await fetch(`${base}/api/dashboard?force=1`).then((reply) => reply.json());
    const row = board.threads[0];
    const reference = missing ? row.reference.replace(uuid, prior) : short ? row.sessionReference : row.reference;
    const reply = await fetch(`${base}/api/agent/resolve-session`, { method: 'POST', headers: {
      origin: base, 'x-asb-source-token': 'synthetic-token', 'content-type': 'application/json' }, body: JSON.stringify({ reference, ...(folder === null ? {} : { configDir: folder }) }) });
    assert.equal(reply.status, 200);
    return reply.json();
  };
  const rows = [
    ['codex', 'codex', uuid, uuid, 'cli', 'sample'],
    ['claude-local', 'claude-desktop-code', `local_${uuid}`, uuid, 'cli', 'sample'],
    ['claude-prior', 'claude-desktop-code', `local_${uuid}`, prior, 'cli', 'sample'],
    ['claude-cli', 'claude-desktop-code', uuid, uuid, 'cli', 'sample'],
    ['opencode', 'opencode', 'ses_asbTestOpenCode01', '18284f68-b2c6-5cca-8fb7-12d5973743f9', 'cli', 'sample'],
    ['agy', 'antigravity', uuid, uuid, 'agy-asb-bridge', 'agy-asb-af'],
  ];
  for (const [type, provider, externalId, key, entrypoint, name] of rows) await t.test(type, async () => {
    current = { id: `${type}:${externalId}`, externalId, provider, sourceId: provider, source: provider,
      surface: ['claude-cli', 'agy'].includes(type) ? 'cli' : 'app', cliSessionId: uuid, priorCliSessionIds: [prior] };
    await record(key, entrypoint, name);
    const found = await resolve();
    assert.equal(found.sendName, name, JSON.stringify(found));
    assert.equal((await resolve({ short: true })).sendName, name);
  });
  current = { id: uuid, externalId: uuid, provider: 'codex', sourceId: 'codex', surface: 'app' };
  await t.test('member keys and relay-only match', async () => {
    memberMode = true;
    await record(uuid, 'asb-relay', 'homelp-sample');
    assert.equal((await resolve()).sendName, 'homelp-sample');
    await record(uuid);
    assert.equal(Object.hasOwn(await resolve(), 'sendName'), false);
    await record(uuid, 'asb-relay', 'homelp-sample');
    memberOnline = false;
    assert.equal(Object.hasOwn(await resolve(), 'sendName'), false);
    memberOnline = true;
    memberMode = false;
  });
  await t.test('no name for unsafe or ambiguous registry matches', async () => {
    for (const [key, entrypoint, name, duplicate] of [
      [uuid, 'asb-relay', 'sample'], [prior, 'cli', 'sample'], [uuid, 'cli', ''],
      [uuid, 'cli', 'sample', { sessionId: uuid, entrypoint: 'cli', name: 'second' }],
      [uuid, 'cli', 'sample', { sessionId: prior, entrypoint: 'asb-relay', name: 'sample' }],
    ]) {
      await record(key, entrypoint, name, duplicate);
      assert.equal(Object.hasOwn(await resolve(), 'sendName'), false);
    }
    await record(uuid);
    assert.equal(Object.hasOwn(await resolve({ folder: null }), 'sendName'), false);
    assert.equal(Object.hasOwn(await resolve({ folder: otherDir }), 'sendName'), false);
    assert.equal(Object.hasOwn(await resolve({ missing: true }), 'sendName'), false);
    if (process.platform === 'linux') {
      await chmod(sessions, 0o755);
      assert.equal(Object.hasOwn(await resolve(), 'sendName'), false);
      await chmod(sessions, 0o700);
    }
  });
});

test('a Claude app approval grace schedules its own status check', () => {
  const approvalCheckAtMs = now + 5000;
  const board = buildSwitchboardDashboard([{ id: `claude-desktop-code:${localId}`, externalId: localId,
    provider: 'claude-desktop-code', lifecycleRunning: true, transcriptActivityAtMs: now,
    agentActivityAtMs: now, approvalCheckAtMs }], [], now);
  assert.equal(board.nextStatusCheckAtMs, approvalCheckAtMs + 1);
});

test('an open Claude app approval gives a Waiting row with a required permission action', () => {
  const board = buildSwitchboardDashboard([{ id: `claude-desktop-code:${localId}`, externalId: localId,
    provider: 'claude-desktop-code', lifecycleRunning: true, awaitingPermission: true, questionNonBlocking: false,
    pendingToolAtMs: now - 20_000, liveWaitingFor: 'permission prompt' }], [], now);
  const [row] = board.threads;
  assert.equal(row.state, 'waiting');
  assert.equal(row.reason, 'Claude waits for your permission.');
  assert.equal(row.actionRequired, true);
});

test('usage-limit outcomes are failed ends, while user stops take priority', () => {
  for (const provider of ['claude-desktop-code', 'codex']) {
    const end = { id, provider, lifecycleRunning: false, latestLifecycleAtMs: now,
      latestLifecycleKind: provider === 'codex' ? 'failed' : 'task_complete',
      ...(provider === 'codex' ? { limitStoppedAtMs: now } : { limitResetsAtMs: now + 60_000 }) };
    for (const clock of [now, now + 60_000]) {
      const row = buildSwitchboardDashboard([end], [], clock).threads[0];
      assert.deepEqual([row.lastOutcome, row.failedAtMs, row.completionAtMs], ['limit', now, 0]);
    }
    const stopped = buildSwitchboardDashboard([{ ...end, latestLifecycleKind: 'turn_aborted', limitResetsAtMs: now + 60_000 }], [], now).threads[0];
    assert.deepEqual([stopped.lastOutcome, stopped.failedAtMs, stopped.completionAtMs], ['stopped', 0, 0]);
  }
});

test('limit failures stay unread through Discard, and through Mute until Unmute, until Read', async () => {
  for (const mode of ['plain', 'discard', 'mute']) {
    const tracker = new PendingTracker(false);
    const events = [discardEvent('task_started', -100)];
    const working = await tracker.observe(discardBoard(events));
    if (mode === 'discard') await tracker.setDiscard(working.threads[0], true);
    if (mode === 'mute') await tracker.setMuted(working.threads[0], true);
    events.push(discardEvent('task_complete', 10));
    const scan = () => tracker.observe(discardBoard(events, { limitResetsAtMs: now + 60_000 }));
    let failed = (await scan()).threads[0];
    assert.deepEqual([failed.lastOutcome, failed.failedAtMs, failed.completionAtMs], ['limit', now + 10, 0]);
    if (mode === 'mute') {
      // A muted failure is hidden until Unmute.
      assert.deepEqual([failed.failedAttention, failed.unread, failed.alert, failed.pending, failed.pendingSource], [false, false, false, false, '']);
      await tracker.setMuted(failed, false);
      failed = (await scan()).threads[0];
    }
    assert.deepEqual([failed.failedAttention, failed.unread, failed.alert, failed.pending, failed.pendingSource],
      [true, true, true, true, 'observed-failure'], mode);
    await tracker.acknowledge(id);
    const read = (await scan()).threads[0];
    assert.deepEqual([read.unread, read.alert, read.lastOutcome], [false, false, 'limit']);
  }
});

test('manual unread stays a dot while native failed and limit outcomes use alert', async () => {
  const end = { id, provider: 'codex', lifecycleRunning: false, latestLifecycleKind: 'failed', latestLifecycleAtMs: now };
  const tracker = new PendingTracker(false);
  const scan = (extra = {}) => tracker.observe(buildSwitchboardDashboard([{ ...end, ...extra }], [], now));
  await scan();
  await tracker.markUnread(id);
  const manual = (await scan()).threads[0];
  assert.deepEqual([manual.unread, manual.alert, manual.pendingSource], [true, false, 'manual-unread']);
  for (const extra of [{}, { limitStoppedAtMs: now }, { latestLifecycleKind: 'task_complete' }]) {
    const native = (await new PendingTracker(false).observe(buildSwitchboardDashboard([{ ...end, nativeUnread: true, ...extra }], [], now))).threads[0];
    assert.deepEqual([native.unread, native.alert], [true, extra.latestLifecycleKind !== 'task_complete']);
  }
});

// Made-up threads as the loaders give them: new objects at each scan.
function keptRowWorld(startMs) {
  const HOUR = 3_600_000;
  const uuid = (index) => `00000000-0000-4000-8000-${String(index).padStart(12, '0')}`;
  const source = { sourceId: 'claude-made-up', sourceLabel: 'Claude made-up', sourceName: 'claude-made-up', sourceNumber: 2, sourceCount: 2,
    sourceColor: '#336699', sourceShowMarker: true, sourceCanOpen: true, sourceDataDir: '/made-up/claude' };
  const desktop = (index, fields) => ({ id: `claude-desktop-code:local_${uuid(index)}`, externalId: `local_${uuid(index)}`,
    provider: 'claude-desktop-code', source: 'claude-desktop-code', title: `Made-up desktop ${index}`, cwd: `/made-up/p${index}`,
    cliSessionId: uuid(100 + index), priorCliSessionIds: [], bridgeSessionIds: [], incomingMessages: [], pendingTools: [],
    createdAtMs: startMs - 2 * HOUR, ...source, ...fields });
  const threads = new Map();
  const put = (thread) => threads.set(thread.id, thread);
  for (let index = 0; index < 3; index += 1) {
    put(desktop(index, { lifecycleRunning: true, agentStartedAtMs: startMs - 60_000 * (index + 1), agentActivityAtMs: startMs - 1_000,
      latestLifecycleAtMs: startMs - 60_000 * (index + 1), latestLifecycleKind: 'task_started', updatedAtMs: startMs - 1_000 }));
  }
  for (let index = 3; index < 12; index += 1) {
    put(desktop(index, { lifecycleRunning: false, latestLifecycleKind: 'task_complete', latestLifecycleAtMs: startMs - index * 600_000,
      latestAgentFinalAtMs: startMs - index * 600_000, latestTaskEndedAtMs: startMs - index * 600_000, updatedAtMs: startMs - index * 600_000,
      incomingMessages: [{ from: uuid(100), atMs: startMs - 30_000 }] }));
  }
  // A blocking question and a desktop request with no lifecycle: both near the end of their six-hour windows.
  put(desktop(12, { userQuestionBlocking: true, latestBlockingQuestionAtMs: startMs - 6 * HOUR + 1_800_000, awaitingUserInput: true,
    latestUserQuestionAtMs: startMs - 6 * HOUR + 1_800_000, pendingTools: [{ tool: 'AskUserQuestion', signalAtMs: startMs - 6 * HOUR + 1_800_000 }],
    pendingToolCount: 1, pendingToolAtMs: startMs - 6 * HOUR + 1_800_000, lifecycleRunning: true, agentActivityAtMs: startMs - 1_000,
    agentStartedAtMs: startMs - 6 * HOUR, latestLifecycleAtMs: startMs - 6 * HOUR, updatedAtMs: startMs - 1_000 }));
  put(desktop(13, { latestUserMessageAtMs: startMs - 5 * HOUR, latestAgentFinalAtMs: startMs - 5.5 * HOUR, transcriptActivityAtMs: startMs - 5 * HOUR,
    updatedAtMs: startMs - 5 * HOUR }));
  // Usage limits that reset in 30 min and in 8 h 52 min (the clock goes back over this one), and an approval that waits its grace.
  // Their rows change only with the time.
  for (const [index, resetMs] of [[14, 1_800_000], [16, 8 * HOUR + 52 * 60_000]]) {
    put(desktop(index, { lifecycleRunning: false, latestLifecycleKind: 'task_complete', latestLifecycleAtMs: startMs - 2 * HOUR,
      limitResetsAtMs: startMs + resetMs, updatedAtMs: startMs - 2 * HOUR }));
  }
  put(desktop(15, { lifecycleRunning: true, agentActivityAtMs: startMs - 3_000, agentStartedAtMs: startMs - 9_000, latestLifecycleAtMs: startMs - 9_000,
    approvalCheckAtMs: startMs + 5_000, childEndGraceAtMs: startMs + 7_000, updatedAtMs: startMs - 3_000 }));
  for (let index = 0; index < 3; index += 1) {
    put({ id: `cli:${uuid(200 + index)}`, externalId: uuid(200 + index), provider: 'claude-desktop-code', source: 'claude-cli', surface: 'cli',
      title: `Made-up CLI ${index}`, cwd: '/made-up/cli', cliSessionId: uuid(200 + index), priorCliSessionIds: [], incomingMessages: [],
      lifecycleRunning: false, latestLifecycleKind: 'task_complete', latestLifecycleAtMs: startMs - HOUR, updatedAtMs: startMs - HOUR,
      cliSharedSource: index === 2, ...source });
  }
  // A remote cache observation 45 min ahead of the clock: it counts once it is less than 5 min ahead (at scan 10).
  put({ id: 'claude-desktop-code:session_made-up', externalId: 'session_made-up', provider: 'claude-desktop-code', source: 'claude-remote-cache',
    title: 'Made-up remote', projectName: 'remote', remoteObservedAtMs: startMs + 45 * 60_000, remoteEnvironmentKind: 'anthropic_cloud',
    remoteSessionStatus: 'active', remoteWorkerStatus: 'idle', remoteConnectionStatus: 'connected', updatedAtMs: startMs - 2 * HOUR });
  // A Codex task with two running children, and idle Codex tasks.
  put({ id: uuid(300), provider: 'codex', source: 'vscode', title: 'Made-up Codex parent', cwd: '/made-up/codex', lifecycleRunning: false,
    latestLifecycleKind: 'task_complete', latestLifecycleAtMs: startMs - 120_000, updatedAtMs: startMs - 120_000, createdAtMs: startMs - HOUR });
  for (const child of [301, 302]) {
    put({ id: uuid(child), provider: 'codex', source: 'vscode', isSubagent: true, parentThreadId: uuid(300), title: `Made-up child ${child}`,
      lifecycleRunning: true, agentStartedAtMs: startMs - 100_000, agentActivityAtMs: startMs - 2_000, latestLifecycleAtMs: startMs - 100_000,
      latestTaskStartedAtMs: startMs - 100_000, updatedAtMs: startMs - 2_000, createdAtMs: startMs - 100_000 });
  }
  for (let index = 0; index < 20; index += 1) {
    put({ id: uuid(400 + index), provider: 'codex', source: index % 4 ? 'vscode' : 'cli', title: `Made-up Codex ${index}`, cwd: '/made-up/codex',
      lifecycleRunning: false, latestLifecycleKind: index % 5 ? 'task_complete' : 'turn_aborted', latestLifecycleAtMs: startMs - index * 900_000,
      updatedAtMs: startMs - index * 900_000, createdAtMs: startMs - 2 * HOUR });
  }
  return { threads, uuid, desktop, HOUR };
}

test('a scan with kept rows gives the JSON and the hidden fields of a full build, over 60 follow-up scans', () => {
  const startMs = Date.parse('2026-10-27T10:00:00Z');
  const { threads, uuid, desktop, HOUR } = keptRowWorld(startMs);
  const kept = { workingStarts: new Map(), rowCache: new Map() };
  const full = { workingStarts: new Map() };
  const hidden = (board) => ({ next: board.nextStatusCheckAtMs, keys: board[Object.getOwnPropertySymbols(board)[0]],
    rows: board.threads.map((row) => Object.getOwnPropertySymbols(row).map((symbol) => [String(symbol), row[symbol]])) });
  let nowMs = startMs;
  let machine = { machineId: '0123456789abcdef', machineName: 'made-up' };
  let keptRows = 0;
  const states = [];
  for (let scan = 0; scan < 60; scan += 1) {
    const step = { 10: 50 * 60_000, 25: 61 * 60_000, 45: 7 * HOUR, 55: -HOUR }[scan] ?? 2_000;
    nowMs += step;
    // One working session writes a line at each scan.
    const writer = threads.get(`claude-desktop-code:local_${uuid(scan % 3)}`);
    if (writer?.lifecycleRunning) Object.assign(writer, { agentActivityAtMs: nowMs - 500, updatedAtMs: nowMs - 500 });
    if (scan === 20) threads.set('claude-desktop-code:local_new', desktop(50, { id: 'claude-desktop-code:local_new', lifecycleRunning: true,
      agentStartedAtMs: nowMs - 1_000, agentActivityAtMs: nowMs - 500, latestLifecycleAtMs: nowMs - 1_000, updatedAtMs: nowMs - 500 }));
    if (scan === 30) Object.assign(threads.get(`claude-desktop-code:local_${uuid(0)}`), { lifecycleRunning: false, latestLifecycleKind: 'task_complete',
      latestLifecycleAtMs: nowMs - 100, latestTaskEndedAtMs: nowMs - 100, latestAgentFinalAtMs: nowMs - 100, updatedAtMs: nowMs - 100 });
    if (scan === 35) Object.assign(threads.get(uuid(301)), { lifecycleRunning: false, latestLifecycleKind: 'task_complete',
      latestLifecycleAtMs: nowMs - 100, latestTaskEndedAtMs: nowMs - 100, updatedAtMs: nowMs - 100 });
    if (scan === 40) threads.delete(`cli:${uuid(200)}`);
    if (scan === 50) machine = { ...machine, machineName: 'made-up-renamed' };
    const input = () => [...threads.values()].map((thread) => structuredClone(thread));
    const previous = new Map(kept.rowCache);
    const fast = buildSwitchboardDashboard(input(), [], nowMs, machine, kept.workingStarts, kept.rowCache);
    const slow = buildSwitchboardDashboard(input(), [], nowMs, machine, full.workingStarts);
    assert.equal(JSON.stringify(fast), JSON.stringify(slow), `scan ${scan}`);
    assert.deepEqual(hidden(fast), hidden(slow), `scan ${scan}`);
    keptRows += [...kept.rowCache].filter(([rowId, entry]) => previous.get(rowId) === entry).length;
    const rowOf = (rowId) => slow.threads.find((row) => row.id === rowId);
    states.push([rowOf(`claude-desktop-code:local_${uuid(12)}`).state, rowOf(`claude-desktop-code:local_${uuid(13)}`).state,
      rowOf(`claude-desktop-code:local_${uuid(14)}`).limitResetsAtMs > 0, rowOf(`claude-desktop-code:local_${uuid(16)}`).limitResetsAtMs > 0,
      rowOf(uuid(300)).state, rowOf('claude-desktop-code:session_made-up').state]);
    // The engine changes its rows in place; the kept rows must not get these changes.
    for (const row of fast.threads) Object.assign(row, { pinned: true, reference: 'asb:1/made-up', title: `${row.title} (changed)` });
  }
  // The time moves cross the six-hour windows and the limit reset; the Codex parent works until its children end.
  assert.deepEqual(states[0], ['waiting', 'working', true, true, 'working', 'unknown']);
  assert.deepEqual(states[10], ['working', 'working', false, true, 'working', 'idle']);
  assert.deepEqual(states[30], ['working', 'unknown', false, true, 'working', 'idle']);
  assert.deepEqual(states[54], ['unknown', 'unknown', false, false, 'unknown', 'unknown']);
  assert.deepEqual(states[55], ['unknown', 'unknown', false, true, 'unknown', 'unknown']);
  // Most rows do not change from scan to scan.
  assert.ok(keptRows > 60 * 30, `kept ${keptRows} rows`);
});

test('contract H1: a local row with a chat reader carries chat true, and its CLI row can message from a live cli record', async (t) => {
  const cliId = '11111111-1111-4111-8111-111111111111';
  const desktopId = 'local_22222222-2222-4222-8222-222222222222';
  const cli = (extra = {}) => ({ id: `cli:${cliId}`, externalId: cliId, provider: 'claude-desktop-code', providerLabel: 'Claude Code CLI',
    source: 'claude-cli', surface: 'cli', title: 'CLI', updatedAtMs: now - 1000, cliSessionId: cliId, ...extra });
  // The other CLI row kind (v2.1 item 1): a Desktop-source row with `surface 'cli'` and the same provider as a Desktop row.
  const desktopCliId = '44444444-4444-4444-8444-444444444444';
  const desktopCli = { id: `desktop-cli:${desktopCliId}`, externalId: desktopCliId, provider: 'claude-desktop-code',
    providerLabel: 'Claude Code CLI', source: 'claude-desktop-code', surface: 'cli', title: 'Desktop CLI', updatedAtMs: now - 1500,
    cliSessionId: desktopCliId };
  const desktop = { id: `claude-desktop-code:${desktopId}`, externalId: desktopId, provider: 'claude-desktop-code', surface: 'app',
    title: 'Desktop', updatedAtMs: now - 2000, cliSessionId: '33333333-3333-4333-8333-333333333333' };
  const codex = { id: 'codex:one', externalId: '019de5f1-9dc2-7f82-9e2d-5f0d4a7d2f11', provider: 'codex', surface: 'app', title: 'Codex', updatedAtMs: now - 3000 };
  // The Claude registry folder beside the projects folder: the live-inbox read resolves it with realpath, so it must exist.
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-h1-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const projectsDir = path.join(home, '.claude', 'projects');
  await mkdir(path.join(home, '.claude', 'sessions'), { recursive: true });
  const registry = new AppSourceRegistry({ homeDir: home, env: {}, platform: 'linux', discoverPersonal: false });
  // One made-up scan: the CLI row from the loader, a Desktop row, and a Codex row. The registry read gives a live `cli` record.
  const bothInboxes = [{ entrypoint: 'cli', sessionId: cliId, messagingSocketPath: '/synthetic/cli.sock' },
    { entrypoint: 'cli', sessionId: desktopCliId, messagingSocketPath: '/synthetic/desktop-cli.sock' }];
  const serve = async ({ message = true, relay = true, inboxes = bothInboxes,
    threads = [cli(), desktopCli, desktop, codex] } = {}) => {
    const server = createSwitchboardServer({ sourceToken: 'c'.repeat(64), pendingStatePath: false, palettePath: '', dashboardWatchPaths: [],
      machineIdentity: () => ({ machineId: '0123456789abcdef', machineName: 'synthetic-pc' }), referenceScopes: () => () => 'ab'.repeat(16),
      messageReady: () => message, machineRelay: { running: () => relay }, readClaudeRegistryFolder: async () => inboxes,
      sourceRegistry: registry,
      loadDashboard: async () => buildSwitchboardDashboard(threads, [], now, { machineId: '0123456789abcdef', machineName: 'synthetic-pc' }) });
    const rows = (await server.dashboardForRequest({ force: true })).threads;
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    return Object.fromEntries(rows.map((row) => [row.id, row]));
  };
  // The Desktop app row and the Claude Code CLI row carry `chat: true`; the Codex row has no rollout here, so no `chat`.
  const rows = await serve();
  // Both CLI row kinds read: the loader row (`source 'claude-cli'`) and the Desktop-source row (`source 'claude-desktop-code'`).
  assert.deepEqual([rows[`cli:${cliId}`].chat, rows[`desktop-cli:${desktopCliId}`].chat], [true, true]);
  assert.equal(rows[`claude-desktop-code:${desktopId}`].chat, true);
  assert.equal('chat' in rows['codex:one'], false);
  // With a live `cli` record (`sessionId`, socket) each CLI row can message; the Desktop row has no live inbox here: not-live.
  assert.deepEqual([rows[`cli:${cliId}`].canMessage, rows[`cli:${cliId}`].messageReason], [true, undefined]);
  assert.deepEqual([rows[`desktop-cli:${desktopCliId}`].canMessage, rows[`desktop-cli:${desktopCliId}`].messageReason], [true, undefined]);
  assert.deepEqual([rows[`claude-desktop-code:${desktopId}`].canMessage, rows[`claude-desktop-code:${desktopId}`].messageReason], [false, 'not-live']);
  // Contract H3: a local Codex row is a message row, so with no live `codex-asb-bridge` record it is `not-live`.
  assert.deepEqual([rows['codex:one'].canMessage, rows['codex:one'].messageReason], [false, 'not-live']);
  // No live `cli` record: not-live. No relay: relay. The message switch off: neither field.
  assert.deepEqual(await serve({ inboxes: [] }).then((all) => [all[`cli:${cliId}`].canMessage, all[`cli:${cliId}`].messageReason]), [false, 'not-live']);
  assert.deepEqual(await serve({ relay: false }).then((all) => [all[`cli:${cliId}`].canMessage, all[`cli:${cliId}`].messageReason]), [false, 'relay']);
  const off = await serve({ message: false });
  assert.equal('canMessage' in off[`cli:${cliId}`], false);
  // A shared-source CLI row (two listings, no single transcript owner) keeps `chat` but stays `unsupported` for send.
  const shared = await serve({ threads: [cli({ cliSharedSource: true }), desktop, codex] });
  assert.deepEqual([shared[`cli:${cliId}`].chat, shared[`cli:${cliId}`].canMessage, shared[`cli:${cliId}`].messageReason],
    [true, false, 'unsupported']);
});
