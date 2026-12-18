import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { claudeTitle, projectNameFromCwd } from './claude-data.mjs';
import { querySqliteJson } from './codex-data.mjs';
import { expandHome } from './usage-antigravity.mjs';
import { spawn as spawnChild } from 'node:child_process';
import { once } from 'node:events';
import { agyFocusTarget, agyProcessStart, focusKittyTarget, windowsProcessStart } from './antigravity-data.mjs';
import { defaultKitty } from './kitty-window.mjs';
import { mcodeTarget } from './mcode-kitty.mjs';
import { programArgs } from './session-resume.mjs';
import { MCODE_SESSION_ID, mcodeRecordsDir, mcodeWindowsSessions, readMcodeRecords, readMcodeWt } from './mcode-live.mjs';
import { findExecutable as locate } from './platform-paths.mjs';

export { MCODE_SESSION_ID };
export const MCODE_HISTORY_FILE = Symbol('mcodeHistoryFile');
const RECENT_MS = 7 * 24 * 60 * 60 * 1000;
const MAX_THREADS = 500;
const LIVE_CHECK_MS = 30_000;

export function mcodeDataDir({ env = process.env, homeDir = os.homedir() } = {}) {
  const override = env.MINIMAX_DATA_DIR?.trim() || env.MAVIS_DATA_DIR?.trim();
  const profile = env.MINIMAX_PROFILE?.trim();
  return path.resolve(expandHome(override || path.join(homeDir, profile && profile !== 'default' ? `.minimax-${profile}` : '.minimax'), homeDir));
}

const processIsAlive = (pid) => {
  try { process.kill(pid, 0); return true; } catch { return false; }
};

// The hook record of a session whose mcode process runs now and has not switched to another session since (/resume), or null.
async function liveHookRecord(records, id, processStart) {
  const record = records.find((item) => item.conversationId === id);
  const newer = (other) => other.agyPid === record.agyPid && other.agyStartTicks === record.agyStartTicks
    && Number(other.stateAtMs) > Number(record.stateAtMs);
  return record?.agyPid && !records.some(newer) && await processStart(record.agyPid) === record.agyStartTicks ? record : null;
}

// Whether a live mcode has a session open: its argv has `--session <id>`, or its newest ASB hook record is for the session.
// One mcode process can switch sessions (/resume), so an older record of the same process does not count. Each check reads
// the hook records and the process list at most once (on Windows one Win32_Process scan).
export function mcodeOpenCheck({ platform = process.platform, procDir, uid, run,
  liveSessions = platform === 'win32' ? () => mcodeWindowsSessions(run)
    : async () => new Set((await programArgs('mcode', { procDir, uid })).flat().map((arg) => arg.toLowerCase())),
  hookRecords = () => readMcodeRecords(mcodeRecordsDir()), processStart = platform === 'win32' ? windowsProcessStart : agyProcessStart } = {}) {
  let records, argvIds;
  return async (id) => {
    try {
      records ??= await hookRecords();
      if (await liveHookRecord(records, id, processStart)) return true;
    } catch { /* A failed record check falls back to the argv check. */ }
    try { return (argvIds ??= await liveSessions()).has(id.toLowerCase()); } catch { return false; }
  };
}

export const MCODE_WT_FOCUS_ERROR = 'ASB could not focus this MiniMax Code session in Windows Terminal.';

// The Windows Terminal window name of a live session that ASB opened there, or ''.
async function mcodeWtWindow(records, id, { recordsDir, processStart }) {
  const record = await liveHookRecord(records, id, processStart);
  return record ? (await readMcodeWt(recordsDir, id, record, 'win32'))?.wtWindow || '' : '';
}

// As Pi: a command on the named window that ASB opened the session in brings that window to the front (no tab lookup).
export async function focusMcodeInWindowsTerminal({ id, recordsDir = mcodeRecordsDir(), hookRecords = () => readMcodeRecords(recordsDir),
  processStart = windowsProcessStart, findExecutable = (name) => locate(name, { platform: 'win32' }), spawn = spawnChild }) {
  try {
    if (typeof id !== 'string' || !MCODE_SESSION_ID.test(id)) throw new Error();
    const window = await mcodeWtWindow(await hookRecords(), id, { recordsDir, processStart });
    const wt = window && await findExecutable('wt');
    if (!wt) throw new Error();
    const child = spawn(wt, ['-w', window, 'focus-tab', '--target', '0'], { detached: true, stdio: 'ignore', windowsHide: false });
    await once(child, 'spawn');
    child.unref();
  } catch { throw new Error(MCODE_WT_FOCUS_ERROR); }
  return { opened: true, method: 'mcode-wt-focus' };
}

export const MCODE_KITTY_FOCUS_ERROR = 'ASB could not focus this MiniMax Code session in kitty.';

// As Pi on Linux: the hook record is read and its process start checked again now; any failure is the one open error.
export async function focusMcodeInKitty({ id, recordsDir = mcodeRecordsDir(), procDir = '/proc', startOf = agyProcessStart, exec = (args) => defaultKitty(args) }) {
  const fail = () => { throw new Error(MCODE_KITTY_FOCUS_ERROR); };
  const found = await mcodeTarget({ dataDir: recordsDir, id, procDir, startOf }).catch(() => null);
  if (!found) fail();
  const title = await focusKittyTarget(found.target, exec, fail);
  return { opened: true, method: 'mcode-kitty-focus', kittyPid: Number(found.record.kittyPid) || null, title };
}

function historyFile(dataDir, value) {
  if (typeof value !== 'string' || !value || value.includes('\0') || path.isAbsolute(value) || path.win32.isAbsolute(value)
    || value.split(/[\/]/).includes('..')) return '';
  return path.join(dataDir, 'v2', 'sessions', value, 'messages.jsonl');
}

function mcodeThread(dataDir, row) {
  if (!MCODE_SESSION_ID.test(row.session_id) || typeof row.workspace_dir !== 'string'
    || !Number.isFinite(Number(row.updated_at_ms))) return null;
  const updatedAtMs = Number(row.updated_at_ms);
  const createdAtMs = Number.isFinite(Number(row.created_at_ms)) ? Number(row.created_at_ms) : updatedAtMs;
  const title = typeof row.title === 'string' ? claudeTitle(row.title) : '';
  let model = '';
  try {
    const effectiveModel = JSON.parse(row.extra_data_json || '{}')?.effectiveModel;
    if (typeof effectiveModel === 'string') model = effectiveModel;
  } catch { /* A bad model value does not hide the session. */ }
  const thread = {
    id: `mcode:${row.session_id}`, externalId: row.session_id, provider: 'mcode', providerLabel: 'MiniMax Code',
    source: 'mcode', surface: 'cli', title: title || `MiniMax Code session ${row.session_id.slice(4, 12)}`,
    cwd: row.workspace_dir, projectName: projectNameFromCwd(row.workspace_dir, 'MiniMax Code'), model,
    archived: row.archived === 1, createdAtMs, updatedAtMs, transcriptActivityAtMs: updatedAtMs, canOpen: false,
  };
  const file = historyFile(dataDir, row.history_relative_dir);
  if (file) thread[MCODE_HISTORY_FILE] = file;
  return thread;
}

function applyStatus(thread, row, liveLock, questionAtMs, sessionOpen, nowMs) {
  // A question row stays pending after mcode was killed, so only a session open in a live mcode shows it.
  if (questionAtMs != null && sessionOpen && !thread.archived) {
    Object.assign(thread, { lifecycleRunning: true, agentActivityAtMs: Math.max(thread.agentActivityAtMs || 0, questionAtMs),
      latestLifecycleAtMs: questionAtMs, userQuestionBlocking: true, latestBlockingQuestionAtMs: questionAtMs,
      awaitingUserInput: true, latestUserQuestionAtMs: questionAtMs,
      mcodeStatus: { state: 'waiting', reason: 'The current tool is waiting for an answer.' } });
    return;
  }
  if (row.status === 'started' && liveLock) {
    const stateAtMs = Number(liveLock.acquired_at_ms) || thread.updatedAtMs;
    Object.assign(thread, { live: true, updatedAtMs: Math.max(thread.updatedAtMs, stateAtMs),
      transcriptActivityAtMs: Math.max(thread.transcriptActivityAtMs, stateAtMs),
      cliProcessCheckAtMs: (Math.floor(nowMs / LIVE_CHECK_MS) + 1) * LIVE_CHECK_MS,
      lifecycleRunning: true, agentStartedAtMs: stateAtMs, agentActivityAtMs: stateAtMs, latestLifecycleAtMs: stateAtMs,
      mcodeStatus: { state: 'working', reason: 'The MiniMax Code session works on a task.' } });
    return;
  }
  if (row.status === 'started') {
    thread.mcodeStatus = { state: 'unknown', reason: 'The last turn did not end, and no live MiniMax Code process holds it.' };
    return;
  }
  if (!['idle', 'error', 'aborted', 'interrupted'].includes(row.status)) {
    thread.mcodeStatus = { state: 'unknown', reason: 'The MiniMax Code session state is not known.' };
    return;
  }
  Object.assign(thread, { lifecycleRunning: false,
    mcodeStatus: { state: 'idle', reason: row.status === 'error' ? 'The last task failed.' : 'The last task ended.' } });
  if (row.status === 'idle' || row.status === 'error') Object.assign(thread, {
    latestLifecycleKind: row.status === 'idle' ? 'task_complete' : 'failed',
    latestLifecycleAtMs: thread.updatedAtMs, latestTaskEndedAtMs: thread.updatedAtMs,
  });
}

// Reads only session metadata, turn locks, question times, and background task owners, never question text or task text.
export async function loadMcodeDashboard({ dataDir, nowMs = Date.now(), maxCount = MAX_THREADS,
  query = querySqliteJson, isAlive = processIsAlive, platform = process.platform, run, recordsDir = mcodeRecordsDir(),
  hookRecords = () => readMcodeRecords(recordsDir), processStart = platform === 'win32' ? windowsProcessStart : agyProcessStart,
  liveSessions, findExecutable = (name) => locate(name, { platform }), procDir = '/proc' } = {}) {
  const databasePath = path.join(dataDir, 'v2', 'sqlite', 'runtime-state.sqlite');
  const main = await fs.stat(databasePath).catch((error) => {
    if (error.code === 'ENOENT') return null;
    throw error;
  });
  if (!main?.isFile()) return { generatedAtMs: nowMs,
    provider: { installed: false, status: 'missing', message: '', threadCount: 0 }, threads: [] };
  const limit = Math.min(Math.max(Number.parseInt(maxCount, 10) || MAX_THREADS, 1), MAX_THREADS);
  const since = Math.trunc(nowMs - RECENT_MS);
  const now = Math.trunc(nowMs);
  const [sessionRows, lockRows, questionRows] = await Promise.all([
    query(databasePath, `select session_id, workspace_dir, title, status, archived, created_at_ms, updated_at_ms,
      extra_data_json, history_relative_dir from local_runtime_sessions
      where parent_session_id is null and session_kind not in ('task', 'peek', 'cron') and visibility = 'visible'
      and updated_at_ms >= ${since} order by updated_at_ms desc limit ${limit};`),
    query(databasePath, `select session_id, owner_id, acquired_at_ms from local_runtime_session_locks
      where owner_kind = 'turn' and expires_at_ms > ${now};`),
    query(databasePath, `select session_id, max(created_at) as created_at from questionnaire_requests
      where status = 'pending' group by session_id;`),
  ]);
  const ownerAlive = async (ownerId, kind) => {
    const match = typeof ownerId === 'string' ? new RegExp(`^${kind}:(\\d+):`).exec(ownerId) : null;
    try { return Boolean(match) && await isAlive(Number(match[1])); } catch { return false; /* A failed process check is not live. */ }
  };
  const liveLocks = new Map();
  for (const row of lockRows) {
    if (MCODE_SESSION_ID.test(row.session_id) && await ownerAlive(row.owner_id, 'turn-lease')) liveLocks.set(row.session_id, row);
  }
  const background = new Map(), subagents = new Map();
  const rootIds = sessionRows.map((row) => row.session_id).filter((id) => MCODE_SESSION_ID.test(id));
  if (rootIds.length) {
    const roots = rootIds.map((id) => `'${id}'`).join(', ');
    const record = `case when json_valid(record_json) then record_json end`;
    const [taskRows, childRows] = await Promise.all([
      // Only the owner ID leaves SQLite: record_json also holds the task description and the command.
      query(databasePath, `select owner_session_id, kind, json_extract(${record}, '$.metadata.runtimeOwnerId') as owner_id
        from local_runtime_background_tasks where is_deleted = 0 and status in ('queued', 'running', 'stopping')
        and kind in ('bash', 'subagent') and json_extract(${record}, '$.metadata.executionMode') is not 'foreground'
        and owner_session_id in (${roots});`).catch(() => []), // An older mcode has no background task table.
      query(databasePath, `with recursive tree(root_id, session_id) as (
          select parent_session_id, session_id from local_runtime_sessions where session_kind = 'task' and parent_session_id in (${roots})
          union all select tree.root_id, child.session_id from local_runtime_sessions child
          join tree on child.parent_session_id = tree.session_id where child.session_kind = 'task')
        select tree.root_id, count(*) as count, max(session.updated_at_ms) as updated_at_ms
        from tree join local_runtime_sessions session on session.session_id = tree.session_id group by tree.root_id;`),
    ]);
    // A killed mcode leaves its tasks running in the table, so only a task of a live owner process counts.
    for (const row of taskRows) {
      if (!await ownerAlive(row.owner_id, 'background-task')) continue;
      const counts = background.get(row.owner_session_id) || { commands: 0, agents: 0 };
      counts[row.kind === 'bash' ? 'commands' : 'agents'] += 1;
      background.set(row.owner_session_id, counts);
    }
    for (const row of childRows) subagents.set(row.root_id, row);
  }
  const questions = new Map(questionRows.map((row) => [row.session_id, Number(row.created_at)]));
  // The TUI ask_user tool ends the turn, so a waiting question often has no turn lock: check the hook record, then argv.
  const openCheck = mcodeOpenCheck({ platform, run, liveSessions, hookRecords, processStart });
  const sessionOpen = async (id) => liveLocks.has(id) || openCheck(id);
  // A live session can come to the front: on Linux its kitty window (kitty remote control), on Windows the named Windows Terminal
  // window that ASB opened it in.
  let focusRecords = platform === 'linux' || (platform === 'win32' && await findExecutable('wt')) ? null : [];
  const canFocus = async (id) => {
    const records = focusRecords ??= await Promise.resolve().then(hookRecords).catch(() => []);
    if (platform === 'win32') return Boolean(await mcodeWtWindow(records, id, { recordsDir, processStart }));
    const record = await liveHookRecord(records, id, processStart);
    return Boolean(record && await agyFocusTarget(record, { procDir }));
  };
  const threads = [];
  for (const row of sessionRows) {
    try {
      const thread = mcodeThread(dataDir, row);
      if (!thread) continue;
      const counts = background.get(row.session_id), children = subagents.get(row.session_id);
      if (counts?.commands) thread.backgroundCommands = counts.commands;
      if (counts?.agents) thread.backgroundAgents = counts.agents;
      if (children) Object.assign(thread, { embeddedSubagentCount: Number(children.count),
        embeddedSubagentUpdatedAtMs: Number(children.updated_at_ms) || null });
      const questionAtMs = Number.isFinite(questions.get(row.session_id)) ? questions.get(row.session_id) : null;
      const open = questionAtMs != null && !thread.archived && await sessionOpen(row.session_id);
      applyStatus(thread, row, liveLocks.get(row.session_id), questionAtMs, open, nowMs);
      if (!thread.archived && await canFocus(row.session_id)) thread.canFocus = true;
      threads.push(thread);
    } catch { /* One bad session row does not hide the others. */ }
  }
  return { generatedAtMs: nowMs, provider: { installed: true, status: 'ready', message: '', threadCount: threads.length }, threads };
}
