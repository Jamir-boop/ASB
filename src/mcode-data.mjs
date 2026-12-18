import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { claudeTitle, projectNameFromCwd } from './claude-data.mjs';
import { querySqliteJson } from './codex-data.mjs';
import { expandHome } from './usage-antigravity.mjs';
import { agyProcessStart } from './antigravity-data.mjs';
import { liveSessionProcess } from './session-resume.mjs';
import { MCODE_SESSION_ID, mcodeRecordsDir, readMcodeRecords } from './mcode-live.mjs';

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

// Reads only session metadata, turn locks, and question times, never record_json or question text.
export async function loadMcodeDashboard({ dataDir, nowMs = Date.now(), maxCount = MAX_THREADS,
  query = querySqliteJson, isAlive = processIsAlive, platform = process.platform,
  liveSession = (id) => liveSessionProcess('mcode', id), hookRecords = () => readMcodeRecords(mcodeRecordsDir()),
  processStart = agyProcessStart } = {}) {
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
  const liveLocks = new Map();
  for (const row of lockRows) {
    const match = typeof row.owner_id === 'string' ? /^turn-lease:(\d+):/.exec(row.owner_id) : null;
    if (!match || !MCODE_SESSION_ID.test(row.session_id)) continue;
    let alive = false;
    try { alive = await isAlive(Number(match[1])); } catch { /* A failed process check is not a live lock. */ }
    if (alive) liveLocks.set(row.session_id, row);
  }
  const questions = new Map(questionRows.map((row) => [row.session_id, Number(row.created_at)]));
  let records;
  // The TUI ask_user tool ends the turn, so a waiting question often has no turn lock: check the hook record, then argv.
  const sessionOpen = async (id) => {
    if (liveLocks.has(id)) return true;
    if (platform === 'win32') return false;
    try {
      records ??= new Map((await hookRecords()).map((record) => [record.conversationId, record]));
      const record = records.get(id);
      if (record?.agyPid && await processStart(record.agyPid) === record.agyStartTicks) return true;
    } catch { /* A failed record check falls back to the argv check. */ }
    try { return await liveSession(id); } catch { return false; }
  };
  const threads = [];
  for (const row of sessionRows) {
    try {
      const thread = mcodeThread(dataDir, row);
      if (!thread) continue;
      const questionAtMs = Number.isFinite(questions.get(row.session_id)) ? questions.get(row.session_id) : null;
      const open = questionAtMs != null && !thread.archived && await sessionOpen(row.session_id);
      applyStatus(thread, row, liveLocks.get(row.session_id), questionAtMs, open, nowMs);
      threads.push(thread);
    } catch { /* One bad session row does not hide the others. */ }
  }
  return { generatedAtMs: nowMs, provider: { installed: true, status: 'ready', message: '', threadCount: threads.length }, threads };
}
