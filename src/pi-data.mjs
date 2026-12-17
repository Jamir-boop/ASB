import { lstat, open, readdir } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { claudeTitle, mapWithConcurrency, projectNameFromCwd } from './claude-data.mjs';
import { expandHome } from './usage-antigravity.mjs';

export const PI_SESSION_FILE = Symbol('piSessionFile');
const RECENT_MS = 7 * 24 * 60 * 60 * 1000;
const MAX_BYTES = 64 * 1024 * 1024;
const cache = new Map();

export function piSessionsDir({ env = process.env, homeDir = os.homedir() } = {}) {
  const sessions = env.PI_CODING_AGENT_SESSION_DIR?.trim();
  return sessions ? path.resolve(expandHome(sessions, homeDir))
    : path.resolve(expandHome(env.PI_CODING_AGENT_DIR?.trim() || path.join(homeDir, '.pi', 'agent'), homeDir), 'sessions');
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
    // Phase 1 has no live Pi process record, so a file alone never makes a row Working or raises Done, Failed, or Needs input.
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
    return row;
  } finally { await handle.close(); }
}

export async function loadPiDashboard({ dataDir, nowMs = Date.now(), maxCount = 500 }) {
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
  const threads = [];
  const retained = new Set();
  for (const candidate of recent) {
    if (threads.length >= maxCount) break;
    retained.add(candidate.file);
    const row = await readSession(candidate).catch(() => null);
    if (row) threads.push(row);
  }
  for (const file of cache.keys()) if (!retained.has(file)) cache.delete(file);
  return { generatedAtMs: nowMs, provider: { installed: true, status: 'ready', message: '', threadCount: threads.length }, threads };
}
