import { spawn as spawnChild } from 'node:child_process';
import { once } from 'node:events';
import { lstat, open, readdir } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { claudeTitle, mapWithConcurrency, projectNameFromCwd } from './claude-data.mjs';
import { processStart } from './claude-registry.mjs';
import { AGY_LISTEN_ON, agyFocusTarget, focusKittyTarget, kittyAncestor, readRecord, windowsProcessStart } from './antigravity-data.mjs';
import { defaultKitty } from './kitty-window.mjs';
import { findExecutable as locate, recordsDir } from './platform-paths.mjs';
import { expandHome } from './usage-antigravity.mjs';

export const PI_SESSION_FILE = Symbol('piSessionFile');
// The Pi session IDs that ASB uses as a record file name: Pi's UUIDs and the custom IDs of `--session-id` with no path text.
export const PI_SESSION_ID = /^[A-Za-z0-9_-]{1,128}$/;
export const PI_FOCUS_ERROR = 'ASB could not focus this Pi session in kitty.';
export const PI_WT_FOCUS_ERROR = 'ASB could not focus this Pi session in Windows Terminal.';
// The hidden mark of a row with a valid live record: ASB never starts a second Pi on its session file.
export const PI_LIVE = Symbol('piLive');
const RECENT_MS = 7 * 24 * 60 * 60 * 1000;
const MAX_BYTES = 64 * 1024 * 1024;
const MAX_RECORDS = 500;
// Pi fires no event when its process ends, so a live row is checked again at the next 30 s mark.
const LIVE_CHECK_MS = 30_000;
const cache = new Map();

export function piAgentDir({ env = process.env, homeDir = os.homedir() } = {}) {
  return path.resolve(expandHome(env.PI_CODING_AGENT_DIR?.trim() || path.join(homeDir, '.pi', 'agent'), homeDir));
}

export function piSessionsDir({ env = process.env, homeDir = os.homedir() } = {}) {
  const sessions = env.PI_CODING_AGENT_SESSION_DIR?.trim();
  return sessions ? path.resolve(expandHome(sessions, homeDir)) : path.join(piAgentDir({ env, homeDir }), 'sessions');
}

// The live records that the ASB Pi extension writes, one per running Pi session.
export const piRecordsDir = (env = process.env, homeDir = os.homedir(), platform = process.platform) => recordsDir('pi', env, homeDir, platform);

// The Windows Terminal values of a record: WT_SESSION is a GUID, and the window name is the one that src/session-resume.mjs makes.
export const PI_WT_SESSION = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
export const PI_WT_WINDOW = /^asb-pi-[A-Za-z0-9_-]{1,8}$/;

const digits = (value, max) => typeof value === 'string' && new RegExp(`^[0-9]{1,${max}}$`).test(value);

export function validPiRecord(record, id) {
  if (!record || typeof record !== 'object' || Array.isArray(record)) return false;
  const { sessionId, state, lastOutcome, stateAtMs, piPid, piStartTicks, kittyWindowId, kittyListenOn, wtSession, wtWindow } = record;
  return sessionId === id && ['idle', 'working'].includes(state) && ['', 'done', 'failed'].includes(lastOutcome)
    && Number.isFinite(stateAtMs) && stateAtMs > 0 && Number.isInteger(piPid) && piPid > 1 && digits(piStartTicks, 20)
    && (kittyWindowId === undefined || digits(kittyWindowId, 10))
    && (kittyListenOn === undefined || (typeof kittyListenOn === 'string' && kittyListenOn.length <= 300 && AGY_LISTEN_ON.test(kittyListenOn)))
    && (wtSession === undefined || (typeof wtSession === 'string' && PI_WT_SESSION.test(wtSession)))
    && (wtWindow === undefined || (typeof wtWindow === 'string' && PI_WT_WINDOW.test(wtWindow)));
}

const defaultStart = (platform) => (platform === 'win32' ? windowsProcessStart : processStart);

// A record counts only while its Pi process runs with the same start time. A stale record is ignored, never deleted.
async function liveRecord(file, id, { platform, startOf }) {
  const record = await readRecord(file, platform);
  return validPiRecord(record, id) && await startOf(record.piPid) === record.piStartTicks ? record : null;
}

// The newest 500 record files by time (at most 16 KiB each); a bad file is skipped.
async function liveRecords(dir, options) {
  const names = (await readdir(dir).catch(() => [])).filter((name) => name.endsWith('.json') && PI_SESSION_ID.test(name.slice(0, -5)));
  const files = (await mapWithConcurrency(names, 16, async (name) => {
    const info = await lstat(path.join(dir, name)).catch(() => null);
    return info?.isFile() ? { name, mtimeMs: info.mtimeMs } : null;
  })).filter(Boolean).sort((a, b) => b.mtimeMs - a.mtimeMs).slice(0, MAX_RECORDS);
  const live = new Map();
  await mapWithConcurrency(files, 16, async ({ name }) => {
    const id = name.slice(0, -5);
    const record = await liveRecord(path.join(dir, name), id, options);
    if (record) live.set(id, record);
  });
  return live;
}

// A kitty window of the Pi process: its kitty ancestor, then the same checks as an agy window.
async function piFocusTarget(record, procDir) {
  if (record.kittyWindowId === undefined || record.kittyListenOn === undefined) return null;
  const kittyPid = await kittyAncestor(record.piPid, procDir);
  const target = kittyPid && await agyFocusTarget({ agyPid: record.piPid, kittyWindowId: record.kittyWindowId,
    kittyPid: String(kittyPid), kittyListenOn: record.kittyListenOn }, { procDir });
  return target ? { ...target, kittyPid } : null;
}

// The open of a focusable Pi row: the record is read and checked again now; any failure is the one open error.
export async function focusPiInKitty({ dataDir = piRecordsDir(), id, procDir = '/proc', startOf = processStart, exec = (args) => defaultKitty(args) }) {
  const fail = () => { throw new Error(PI_FOCUS_ERROR); };
  if (typeof id !== 'string' || !PI_SESSION_ID.test(id)) fail();
  const record = await liveRecord(path.join(dataDir, `${id}.json`), id, { platform: 'linux', startOf });
  const target = record && await piFocusTarget(record, procDir);
  if (!target) fail();
  const title = await focusKittyTarget(target, exec, fail);
  return { opened: true, method: 'pi-kitty-focus', kittyPid: target.kittyPid, title };
}

// Windows Terminal has no tab lookup: a command on the named window that ASB opened the session in brings that window to the front.
export async function focusPiInWindowsTerminal({ dataDir = piRecordsDir(), id, startOf = windowsProcessStart,
  findExecutable = (name) => locate(name, { platform: 'win32' }), spawn = spawnChild }) {
  try {
    if (typeof id !== 'string' || !PI_SESSION_ID.test(id)) throw new Error();
    const record = await liveRecord(path.join(dataDir, `${id}.json`), id, { platform: 'win32', startOf });
    const wt = record?.wtWindow && await findExecutable('wt');
    if (!wt) throw new Error();
    const child = spawn(wt, ['-w', record.wtWindow, 'focus-tab', '--target', '0'], { detached: true, stdio: 'ignore', windowsHide: false });
    await once(child, 'spawn');
    child.unref();
  } catch { throw new Error(PI_WT_FOCUS_ERROR); }
  return { opened: true, method: 'pi-wt-focus' };
}

// The live state of a valid record. Without one, the file rules stay: never Working, and no attention or sound.
function applyLive(row, record, { nowMs, canFocus }) {
  const { state, lastOutcome, stateAtMs } = record;
  Object.assign(row, { live: true, updatedAtMs: Math.max(row.updatedAtMs, stateAtMs), transcriptActivityAtMs: Math.max(row.transcriptActivityAtMs, stateAtMs),
    cliProcessCheckAtMs: (Math.floor(nowMs / LIVE_CHECK_MS) + 1) * LIVE_CHECK_MS });
  if (canFocus) row.canFocus = true;
  if (state === 'working') {
    Object.assign(row, { lifecycleRunning: true, agentStartedAtMs: stateAtMs, agentActivityAtMs: stateAtMs, latestLifecycleAtMs: stateAtMs,
      piStatus: { state: 'working', reason: 'The Pi session works on a task.' } });
    return;
  }
  Object.assign(row, { lifecycleRunning: false, piStatus: { state: 'idle', reason: lastOutcome === 'failed' ? 'The last task failed.' : 'The last task ended.' } });
  if (lastOutcome) Object.assign(row, { latestLifecycleKind: lastOutcome === 'done' ? 'task_complete' : 'failed', latestLifecycleAtMs: stateAtMs,
    latestTaskEndedAtMs: stateAtMs });
}

function parseSession(text, mtimeMs) {
  const lines = text.split('\n');
  const header = JSON.parse(lines[0]);
  if (header?.type !== 'session' || typeof header.id !== 'string' || !header.id.trim()
    || typeof header.cwd !== 'string' || !path.isAbsolute(header.cwd)) return null;
  const { id, cwd } = header;
  let title = '', model = '', updatedAtMs = 0, closed = false;
  for (let index = 1; index < lines.length; index++) {
    let entry;
    try { entry = JSON.parse(lines[index]); } catch { continue; }
    if (!entry) continue;
    updatedAtMs = Date.parse(entry.timestamp) || updatedAtMs;
    // Pi treats the latest session_info as the name, and an empty one clears it.
    if (entry.type === 'session_info' && typeof entry.name === 'string') title = claudeTitle(entry.name);
    if (entry.type !== 'message' || !entry.message) continue;
    const { role, stopReason, provider, model: name } = entry.message;
    closed = role === 'assistant' && ['stop', 'length', 'error', 'aborted'].includes(stopReason);
    if (role === 'assistant') model = typeof provider === 'string' && typeof name === 'string' ? `${provider}/${name}` : '';
  }
  updatedAtMs ||= mtimeMs;
  return {
    id: `pi:${id}`, externalId: id, provider: 'pi', providerLabel: 'Pi', source: 'pi', surface: 'cli',
    title: title || `Pi session ${id.slice(0, 8)}`, cwd, projectName: projectNameFromCwd(cwd, 'Pi'), model,
    archived: false, createdAtMs: Date.parse(header.timestamp) || 0, updatedAtMs, transcriptActivityAtMs: updatedAtMs,
    canOpen: false,
    // A file alone never makes a row Working or raises Done, Failed, or Needs input: only a live record of the ASB Pi extension does.
    piStatus: closed ? { state: 'idle', reason: 'The last task ended.' }
      : { state: 'unknown', reason: 'No live Pi process is known for this session.' },
  };
}

async function readSession({ file, size, mtimeMs }) {
  const cached = cache.get(file);
  if (cached?.size === size && cached.mtimeMs === mtimeMs) return cached.row && { ...cached.row };
  const handle = await open(file, 'r');
  try {
    // Bound the read even if Pi appends during the scan. Cache metadata only.
    const buffer = Buffer.allocUnsafe(size);
    let offset = 0;
    while (offset < size) {
      const { bytesRead } = await handle.read(buffer, offset, size - offset);
      if (!bytesRead) return null;
      offset += bytesRead;
    }
    const row = parseSession(buffer.toString('utf8'), mtimeMs);
    if (row) row[PI_SESSION_FILE] = file;
    cache.set(file, { size, mtimeMs, row });
    // A copy: the live state goes on the returned row, never on the cached one.
    return row && { ...row };
  } finally { await handle.close(); }
}

export async function loadPiDashboard({ dataDir, recordsDir: liveDir = piRecordsDir(), nowMs = Date.now(), maxCount = 500,
  platform = process.platform, startOf = defaultStart(platform), procDir = '/proc', findExecutable = (name) => locate(name, { platform }) }) {
  const entries = await readdir(dataDir, { withFileTypes: true }).catch((error) => {
    if (error.code !== 'ENOENT') throw error;
    return null;
  });
  if (!entries) return { generatedAtMs: nowMs, provider: { installed: false, status: 'missing', message: '', threadCount: 0 }, threads: [] };
  const files = [];
  const collect = (folder, items) => {
    for (const item of items) if (item.isFile() && item.name.endsWith('.jsonl')) files.push(path.resolve(folder, item.name));
  };
  collect(dataDir, entries);
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    const folder = path.join(dataDir, entry.name);
    collect(folder, await readdir(folder, { withFileTypes: true }).catch(() => []));
  }
  const candidates = await mapWithConcurrency(files, 16, async (file) => {
    const info = await lstat(file).catch(() => null);
    if (info?.isFile() && info.size <= MAX_BYTES && nowMs - info.mtimeMs <= RECENT_MS) {
      return { file, size: info.size, mtimeMs: info.mtimeMs };
    }
  });
  const recent = candidates.filter(Boolean).sort((a, b) => b.mtimeMs - a.mtimeMs);
  const live = await liveRecords(liveDir, { platform, startOf });
  let wt;
  const threads = [];
  const retained = new Set();
  for (const candidate of recent) {
    if (threads.length >= maxCount) break;
    retained.add(candidate.file);
    const row = await readSession(candidate).catch(() => null);
    if (!row) continue;
    const record = live.get(row.externalId);
    // Windows: only the named Windows Terminal window that ASB opened; elsewhere a kitty window.
    if (record) applyLive(row, record, { nowMs, canFocus: platform === 'win32' ? Boolean(record.wtWindow) && Boolean(await (wt ??= findExecutable('wt')))
      : Boolean(await piFocusTarget(record, procDir)) });
    threads.push(row);
  }
  for (const file of cache.keys()) if (!retained.has(file)) cache.delete(file);
  return { generatedAtMs: nowMs, provider: { installed: true, status: 'ready', message: '', threadCount: threads.length }, threads };
}
