// Phone file attachments (contract F): raw file upload body rules, safe file naming, owner-only storage under
// `<state dir>/phone-files/<32-hex>/<safe name>`, per-device limits, 200 MB folder cap with eviction, and retention sweep
// (10 minutes unsent, 7 days sent). Nothing is logged and no file bytes are kept in memory after write.
import { execFile as execFileCallback } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { constants, promises as fs } from 'node:fs';
import path from 'node:path';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFileCallback);

export const MAX_FILE_BYTES = 10 * 1024 * 1024;
export const MAX_NAME_HEADER_BYTES = 1024;
export const MAX_NAME_BYTES = 255;
export const MAX_BASE_POINTS = 100;
export const UPLOAD_TIMEOUT_MS = 60_000;
export const FILES_PROXY_TIMEOUT_MS = 90_000;
export const RATE_LIMIT = 80;
export const RATE_WINDOW_MS = 60_000;
export const RATE_MAP_LIMIT = 256;
export const FOLDER_CAP_BYTES = 200 * 1024 * 1024;
export const FOLDER_CAP_COUNT = 2000;
export const UNSENT_TTL_MS = 10 * 60_000;
export const SENT_TTL_MS = 7 * 24 * 60 * 60_000;
export const SWEEP_INTERVAL_MS = 60 * 60_000;
export const MAX_FILES_PER_MESSAGE = 4;

export const INVALID_FILE = 'Invalid file.';
export const FILE_TOO_LARGE = 'The file is too large.';
export const UPLOAD_SLOW = 'The upload took too long.';
export const TOO_MANY_FILES = 'Too many files. Try again in a minute.';
export const FILE_IN_FLIGHT = 'A file is being sent.';
export const FOLDER_FULL = 'The phone files folder is full.';
export const FILE_MISSING = 'A file is missing. Attach it again.';

export const ALLOWED_EXTENSIONS = new Set([
  'png', 'jpg', 'jpeg', 'webp', 'gif', 'heic', 'pdf', 'txt', 'md', 'json', 'csv', 'log', 'zip',
]);
export const FILE_ID_RE = /^[0-9a-f]{32}$/;
const WINDOWS_RESERVED = /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$/i;
const SENT_MARKER = '.sent';

const reject = (statusCode, message) => Object.assign(new Error(message), { statusCode });

// Percent-encoded UTF-8 header: at most 1024 bytes raw, 1 to 255 bytes after decode, valid UTF-8.
export function decodeFileName(header) {
  if (typeof header !== 'string' || !header || Buffer.byteLength(header, 'utf8') > MAX_NAME_HEADER_BYTES) return null;
  let decoded;
  try { decoded = decodeURIComponent(header); } catch { return null; }
  const bytes = Buffer.byteLength(decoded, 'utf8');
  if (bytes < 1 || bytes > MAX_NAME_BYTES) return null;
  return decoded;
}

// Safe file name of contract F: base name only, control and Windows forbidden characters removed, no leading dot,
// trailing dots/spaces stripped, at most 100 code points before extension, Windows reserved base names refused,
// lowercase extension in ALLOWED_EXTENSIONS else `file.bin`, empty/refused base -> `file.<ext>`.
export function safeFileName(raw) {
  const segment = String(raw ?? '').split(/[\\/]/).pop() ?? '';
  const cleaned = segment
    .replace(/[\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069:*?"<>|]/g, '')
    .replace(/^[.\s]+/, '')
    .replace(/[.\s]+$/, '');
  const dot = cleaned.lastIndexOf('.');
  if (dot <= 0) return 'file.bin';
  const ext = cleaned.slice(dot + 1).toLowerCase();
  if (!ALLOWED_EXTENSIONS.has(ext)) return 'file.bin';
  const base = [...cleaned.slice(0, dot).replace(/\.{2,}/g, '.')]
    .slice(0, MAX_BASE_POINTS)
    .join('')
    .replace(/^[.\s]+/, '')
    .replace(/[.\s]+$/, '');
  if (!base || WINDOWS_RESERVED.test(base) || WINDOWS_RESERVED.test(base.split('.')[0])) return `file.${ext}`;
  return `${base}.${ext}`;
}

// Human-readable size for the agent attachment line: always KB or MB.
export function formatAttachmentSize(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n < 0) return '1 KB';
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${Math.max(1, Math.round(n / 1024))} KB`;
}

const ATTACHED_PREFIX = 'Attached file: ';
const ATTACHED_SIZE = /, ([0-9]+(?:\.[0-9]+)?) (B|KB|MB)\)$/;

// Contract F: parse one `Attached file: <absolute path> (<safe name>, <size in KB or MB>)` line.
// Handles names that contain parentheses or commas by matching `<path>` ending with `/<name>` or `\<name>`.
function parseAttachmentLine(line, native) {
  if (!line.startsWith(ATTACHED_PREFIX)) return null;
  const sizeMatch = ATTACHED_SIZE.exec(line);
  if (!sizeMatch) return null;
  const rest = line.slice(ATTACHED_PREFIX.length, sizeMatch.index);
  let split = -1;
  for (let idx = rest.indexOf(' ('); idx >= 0; idx = rest.indexOf(' (', idx + 1)) {
    const filePath = rest.slice(0, idx);
    const name = rest.slice(idx + 2);
    if (name && (filePath.endsWith(`/${name}`) || filePath.endsWith(`\\${name}`))) { split = idx; break; }
  }
  if (native && (split < 0 || !/[\\/]phone-files[\\/][a-f0-9]{32}[\\/][^\\/]+$/.test(rest.slice(0, split)))) return null;
  if (split < 0) split = rest.lastIndexOf(' (');
  if (split <= 0) return null;
  const name = rest.slice(split + 2).trim();
  if (!name || [...name].length > MAX_NAME_BYTES || /[\\/]/.test(name)) return null;
  const value = Number(sizeMatch[1]);
  const unit = sizeMatch[2];
  const sizeText = `${sizeMatch[1]} ${unit}`;
  const bytes = unit === 'B' ? Math.round(value) : unit === 'KB' ? Math.round(value * 1024) : Math.round(value * 1024 * 1024);
  return Number.isSafeInteger(bytes) && bytes >= 0 ? { name, size: bytes, sizeText } : null;
}

// Strip the PC path from phone attachment lines. A native prompt has no header, so match only ASB's store paths.
// Keep native attachments as text so the turn retains the same shape as a user turn from the PC.
export function applyPhoneAttachments(turn, { tools = false } = {}) {
  const native = turn?.role === 'user';
  if (typeof turn?.text !== 'string' || !(turn.fromPhone || (native && turn.text.startsWith(ATTACHED_PREFIX)))) return turn;
  const lines = turn.text.split('\n');
  const attachments = [];
  let index = native ? 0 : 1;
  const kept = lines.slice(0, index);
  while (index < lines.length && attachments.length < MAX_FILES_PER_MESSAGE) {
    const parsed = parseAttachmentLine(lines[index], native);
    if (!parsed) break;
    attachments.push({ name: parsed.name, size: parsed.size });
    if (!tools || native) kept.push(`Attached file: ${parsed.name} (${parsed.sizeText})`);
    index += 1;
  }
  if (!attachments.length) return turn;
  kept.push(...lines.slice(index));
  return { ...turn, text: kept.join('\n'), ...(tools && !native ? { attachments } : {}) };
}

// Raw upload body reader (Content-Length check, 60 s upload, 10 MiB cap, X-ASB-File-Name check before any body byte).
export async function readFileBody(request, { uploadMs = UPLOAD_TIMEOUT_MS, maxBytes = MAX_FILE_BYTES } = {}) {
  const rawHeader = request.headers['x-asb-file-name'];
  const name = decodeFileName(rawHeader);
  if (name === null) throw reject(400, INVALID_FILE);
  const lengthHeader = request.headers['content-length'];
  let declared = null;
  if (lengthHeader !== undefined) {
    if (typeof lengthHeader !== 'string' || !/^\d+$/.test(lengthHeader.trim())) throw reject(400, INVALID_FILE);
    declared = Number(lengthHeader.trim());
    if (!Number.isSafeInteger(declared) || declared === 0) throw reject(400, INVALID_FILE);
    if (declared > maxBytes) throw reject(413, FILE_TOO_LARGE);
  }
  const chunks = [];
  let size = 0;
  await new Promise((resolve, fail) => {
    let done = false;
    const stop = (error) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      chunks.length = 0;
      fail(error);
    };
    const timer = setTimeout(() => stop(reject(408, UPLOAD_SLOW)), uploadMs);
    timer.unref?.();
    request.on('data', (chunk) => {
      if (done) return;
      size += chunk.length;
      if (size > maxBytes) stop(reject(413, FILE_TOO_LARGE));
      else if (declared !== null && size > declared) stop(reject(400, INVALID_FILE));
      else chunks.push(chunk);
    });
    request.on('end', () => {
      if (done) return;
      if (request.complete === false || size === 0 || (declared !== null && size !== declared)) {
        stop(reject(400, INVALID_FILE));
        return;
      }
      done = true;
      clearTimeout(timer);
      resolve();
    });
    request.on('error', () => stop(reject(400, INVALID_FILE)));
    request.on('aborted', () => stop(reject(400, INVALID_FILE)));
    request.on('close', () => { if (!done) stop(reject(400, INVALID_FILE)); });
  });
  return { name, rawHeader, data: Buffer.concat(chunks) };
}

async function lstatOrNull(target) {
  try { return await fs.lstat(target); } catch (error) {
    if (error?.code === 'ENOENT' || error?.code === 'ENOTDIR') return null;
    throw error;
  }
}

async function protectWindowsFolder(folder, { env, execFile }) {
  const user = env?.USERNAME || '';
  if (!user) return;
  try { await execFile('icacls', [folder, '/inheritance:r', '/grant:r', `${user}:(OI)(CI)F`], { windowsHide: true }); }
  catch {}
}

// Verify root is a real non-symlink directory; return 'missing' if ENOENT, 'unsafe' if symlink/non-dir, else 'ok'.
async function rootState(dir) {
  const info = await lstatOrNull(dir);
  if (!info) return 'missing';
  if (info.isSymbolicLink() || !info.isDirectory()) return 'unsafe';
  return 'ok';
}

// Safe removal of a single checked 32-hex ID directory: uses lstat, never follows symlinks, never recursive-removes outside.
async function safeRemoveIdDir(dir, id) {
  if (!FILE_ID_RE.test(id)) return false;
  if (await rootState(dir) !== 'ok') return false;
  const idDir = path.join(dir, id);
  const info = await lstatOrNull(idDir);
  if (!info || info.isSymbolicLink() || !info.isDirectory()) return false;
  let children;
  try { children = await fs.readdir(idDir); } catch { return false; }
  for (const child of children) {
    const childPath = path.join(idDir, child);
    const childInfo = await lstatOrNull(childPath);
    if (childInfo && !childInfo.isSymbolicLink() && childInfo.isFile()) {
      await fs.unlink(childPath).catch(() => {});
    }
  }
  await fs.rmdir(idDir).catch(() => {});
  return true;
}

// Inspect one checked 32-hex ID directory on disk using lstat only. Returns null if unsafe/missing/empty.
async function inspectIdDir(dir, id) {
  if (!FILE_ID_RE.test(id)) return null;
  const idDir = path.join(dir, id);
  const info = await lstatOrNull(idDir);
  if (!info || info.isSymbolicLink() || !info.isDirectory()) return null;
  let children;
  try { children = await fs.readdir(idDir); } catch { return null; }
  let file = null;
  let sentAtMs = 0;
  for (const child of children) {
    const childPath = path.join(idDir, child);
    const childInfo = await lstatOrNull(childPath);
    if (!childInfo || childInfo.isSymbolicLink() || !childInfo.isFile()) continue;
    if (child === SENT_MARKER) {
      sentAtMs = childInfo.mtimeMs;
    } else if (!child.startsWith('.') && !file) {
      file = { name: child, path: childPath, size: childInfo.size, mtimeMs: childInfo.mtimeMs };
    }
  }
  return { id, idDir, dirMtimeMs: info.mtimeMs, file, sentAtMs };
}

// Read only the bytes validated by the claim, even if a file changes after upload.
export async function readClaimedFile({ path: filePath, size }) {
  const handle = await fs.open(filePath, constants.O_RDONLY | (constants.O_NOFOLLOW || 0) | (constants.O_NONBLOCK || 0));
  try {
    const info = await handle.stat();
    if (!info.isFile() || info.size !== size || size < 1 || size > MAX_FILE_BYTES) return null;
    const data = Buffer.alloc(size);
    for (let offset = 0; offset < size;) {
      const { bytesRead } = await handle.read(data, offset, size - offset, offset);
      if (!bytesRead) return null;
      offset += bytesRead;
    }
    return data;
  } finally { await handle.close(); }
}

export function createPhoneFiles({
  dir,
  now = Date.now,
  uploadMs = UPLOAD_TIMEOUT_MS,
  maxFileBytes = MAX_FILE_BYTES,
  folderCapBytes = FOLDER_CAP_BYTES,
  folderCapCount = FOLDER_CAP_COUNT,
  unsentTtlMs = UNSENT_TTL_MS,
  sentTtlMs = SENT_TTL_MS,
  sweepIntervalMs = SWEEP_INTERVAL_MS,
  platform = process.platform,
  env = process.env,
  execFile = execFileAsync,
  writeFileBytes = null,
} = {}) {
  if (typeof dir !== 'string' || !dir) throw new Error('A phone files folder path is needed.');
  const rate = new Map();
  const inFlight = new Set();
  // In-memory metadata for files uploaded during this engine run: fileId -> { fileId, name, size, deviceId, uploadedAtMs, sentAtMs, used }.
  const entries = new Map();
  // File IDs currently claimed by an in-flight message send so two concurrent sends cannot reuse one ID.
  const sending = new Set();
  let work = Promise.resolve();
  let timer = null;

  const serialize = (action) => {
    const next = work.catch(() => {}).then(action);
    work = next;
    return next;
  };

  async function ensureRoot() {
    const state = await rootState(dir);
    if (state === 'unsafe') throw reject(507, FOLDER_FULL);
    if (state === 'missing') {
      await fs.mkdir(dir, { recursive: true, mode: 0o700 });
      if (platform === 'win32') await protectWindowsFolder(dir, { env, execFile });
      else await fs.chmod(dir, 0o700).catch(() => {});
      if (await rootState(dir) !== 'ok') throw reject(507, FOLDER_FULL);
    }
  }

  async function scanDisk() {
    if (await rootState(dir) !== 'ok') return [];
    let names;
    try { names = await fs.readdir(dir); } catch { return []; }
    const found = [];
    for (const id of names) {
      if (!FILE_ID_RE.test(id)) continue;
      const item = await inspectIdDir(dir, id);
      if (item) found.push(item);
    }
    return found;
  }

  async function sweepUnlocked() {
    const atMs = now();
    const items = await scanDisk();
    const diskIds = new Set(items.map((item) => item.id));
    for (const id of entries.keys()) if (!diskIds.has(id)) entries.delete(id);
    for (const item of items) {
      if (sending.has(item.id)) continue;
      const mem = entries.get(item.id);
      if (!item.file) {
        if (atMs - item.dirMtimeMs >= unsentTtlMs) {
          await safeRemoveIdDir(dir, item.id);
          entries.delete(item.id);
        }
        continue;
      }
      const isSent = mem ? mem.used : item.sentAtMs > 0;
      const refTime = isSent ? (mem?.sentAtMs || item.sentAtMs) : (mem?.uploadedAtMs ?? item.file.mtimeMs);
      const ttl = isSent ? sentTtlMs : unsentTtlMs;
      if (atMs - refTime >= ttl) {
        await safeRemoveIdDir(dir, item.id);
        entries.delete(item.id);
      }
    }
  }

  const sweep = () => serialize(sweepUnlocked);

  async function writeExclusiveFile(idDir, name, data, atMs) {
    const tmpPath = path.join(idDir, `.tmp-${randomBytes(8).toString('hex')}`);
    const finalPath = path.join(idDir, name);
    if (writeFileBytes) {
      await writeFileBytes({ idDir, tmpPath, finalPath, data });
      return finalPath;
    }
    const handle = await fs.open(tmpPath, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | (constants.O_NOFOLLOW || 0), 0o600);
    try {
      await handle.writeFile(data);
    } finally {
      await handle.close();
    }
    const existing = await lstatOrNull(finalPath);
    if (existing) {
      await fs.unlink(tmpPath).catch(() => {});
      throw Object.assign(new Error('File already exists'), { code: 'EEXIST' });
    }
    await fs.rename(tmpPath, finalPath);
    const stamp = new Date(atMs);
    await fs.utimes(finalPath, stamp, stamp).catch(() => {});
    return finalPath;
  }

  async function receive({ deviceId, rawName, data }) {
    const atMs = now();
    const times = (rate.get(deviceId) ?? []).filter((at) => at > atMs - RATE_WINDOW_MS);
    rate.set(deviceId, times);
    while (rate.size > RATE_MAP_LIMIT) rate.delete(rate.keys().next().value);
    if (times.length >= RATE_LIMIT) return { status: 429, body: { error: TOO_MANY_FILES } };
    if (inFlight.has(deviceId)) return { status: 409, body: { error: FILE_IN_FLIGHT } };
    inFlight.add(deviceId);
    times.push(atMs);
    try {
      return await serialize(async () => {
        if (!Buffer.isBuffer(data) || data.length === 0) return { status: 400, body: { error: INVALID_FILE } };
        if (data.length > maxFileBytes) return { status: 413, body: { error: FILE_TOO_LARGE } };
        await ensureRoot();
        await sweepUnlocked();
        // Check 200 MB and 2000-folder caps: evict oldest sent folders first, never an unsent upload younger than 10 minutes.
        const current = await scanDisk();
        let totalBytes = 0;
        let totalCount = current.length;
        const evictable = [];
        const checkAtMs = now();
        for (const item of current) {
          if (item.file) totalBytes += item.file.size;
          if (sending.has(item.id)) continue;
          const mem = entries.get(item.id);
          const isSent = item.file ? (mem ? mem.used : item.sentAtMs > 0) : false;
          const refTime = isSent ? (mem?.sentAtMs || item.sentAtMs) : (mem?.uploadedAtMs ?? item.file?.mtimeMs ?? item.dirMtimeMs);
          if (isSent || checkAtMs - refTime >= unsentTtlMs) {
            evictable.push({ id: item.id, size: item.file?.size ?? 0, isSent, ageAtMs: refTime });
          }
        }
        evictable.sort((a, b) => (a.isSent !== b.isSent ? (a.isSent ? -1 : 1) : a.ageAtMs - b.ageAtMs));
        while ((totalBytes + data.length > folderCapBytes || totalCount + 1 > folderCapCount) && evictable.length) {
          const oldest = evictable.shift();
          await safeRemoveIdDir(dir, oldest.id);
          entries.delete(oldest.id);
          totalBytes -= oldest.size;
          totalCount -= 1;
        }
        if (totalBytes + data.length > folderCapBytes || totalCount + 1 > folderCapCount) {
          return { status: 507, body: { error: FOLDER_FULL } };
        }
        const fileId = randomBytes(16).toString('hex');
        const name = safeFileName(rawName);
        const idDir = path.join(dir, fileId);
        // Exclusive directory creation: fails with EEXIST if ID folder already exists.
        await fs.mkdir(idDir, { mode: 0o700 });
        try {
          await writeExclusiveFile(idDir, name, data, checkAtMs);
        } catch (error) {
          await safeRemoveIdDir(dir, fileId);
          if (error?.code === 'ENOSPC' || error?.code === 'EDQUOT') return { status: 507, body: { error: FOLDER_FULL } };
          throw error;
        }
        entries.set(fileId, { fileId, name, size: data.length, deviceId, uploadedAtMs: checkAtMs, sentAtMs: 0, used: false });
        return { status: 200, body: { fileId, name, size: data.length } };
      });
    } catch (error) {
      if (error?.statusCode) return { status: error.statusCode, body: { error: error.message } };
      if (error?.code === 'ENOSPC' || error?.code === 'EDQUOT') return { status: 507, body: { error: FOLDER_FULL } };
      throw error;
    } finally {
      inFlight.delete(deviceId);
    }
  }

  // Validate and claim 1..4 file IDs for a message send: same device, uploaded in last 10 minutes, unused, still on disk.
  // Returns `{ ok: true, files, release, markUsed }` or `{ ok: false }`.
  async function claimForSend(deviceId, fileIds) {
    return serialize(async () => {
      if (!Array.isArray(fileIds) || fileIds.length < 1 || fileIds.length > MAX_FILES_PER_MESSAGE) return { ok: false };
      if (new Set(fileIds).size !== fileIds.length) return { ok: false };
      if (await rootState(dir) !== 'ok') return { ok: false };
      const atMs = now();
      const resolved = [];
      for (const fileId of fileIds) {
        if (!FILE_ID_RE.test(fileId) || sending.has(fileId)) return { ok: false };
        const mem = entries.get(fileId);
        if (!mem || mem.deviceId !== deviceId || mem.used || atMs - mem.uploadedAtMs >= unsentTtlMs) return { ok: false };
        const idDir = path.join(dir, fileId);
        const dirInfo = await lstatOrNull(idDir);
        if (!dirInfo || dirInfo.isSymbolicLink() || !dirInfo.isDirectory()) return { ok: false };
        const filePath = path.join(idDir, mem.name);
        const fileInfo = await lstatOrNull(filePath);
        if (!fileInfo || fileInfo.isSymbolicLink() || !fileInfo.isFile()) return { ok: false };
        resolved.push({ fileId, name: mem.name, size: mem.size, path: filePath });
      }
      for (const item of resolved) sending.add(item.fileId);
      let settled = false;
      const release = () => {
        if (settled) return;
        settled = true;
        for (const item of resolved) sending.delete(item.fileId);
      };
      const markUsed = () => serialize(async () => {
        if (settled) return;
        settled = true;
        const sentAtMs = now();
        const stamp = new Date(sentAtMs);
        for (const item of resolved) {
          sending.delete(item.fileId);
          const mem = entries.get(item.fileId);
          if (mem) { mem.used = true; mem.sentAtMs = sentAtMs; }
          const marker = path.join(dir, item.fileId, SENT_MARKER);
          try {
            const handle = await fs.open(marker, constants.O_WRONLY | constants.O_CREAT | constants.O_TRUNC | (constants.O_NOFOLLOW || 0), 0o600);
            await handle.close();
            await fs.utimes(marker, stamp, stamp).catch(() => {});
          } catch {}
        }
      });
      // Only the claim holder can remove copies after the receiving member confirms the send.
      const remove = () => serialize(async () => {
        if (settled) return;
        try {
          for (const { fileId } of resolved) {
            entries.delete(fileId);
            await safeRemoveIdDir(dir, fileId).catch(() => {});
          }
        } finally { release(); }
      });
      return { ok: true, files: resolved, release, markUsed, remove };
    });
  }

  async function status() {
    return serialize(async () => {
      const items = await scanDisk();
      let count = 0;
      let bytes = 0;
      for (const item of items) {
        if (!item.file) continue;
        count += 1;
        bytes += item.file.size;
      }
      return { count, bytes };
    });
  }

  async function deleteAll() {
    return serialize(async () => {
      if (await rootState(dir) !== 'ok') return { count: 0, bytes: 0 };
      let names;
      try { names = await fs.readdir(dir); } catch { return { count: 0, bytes: 0 }; }
      for (const id of names) {
        if (!FILE_ID_RE.test(id)) continue;
        const removed = await safeRemoveIdDir(dir, id);
        if (removed) entries.delete(id);
      }
      return { count: 0, bytes: 0 };
    });
  }

  function start() {
    sweep().catch(() => {});
    if (!timer && sweepIntervalMs > 0) {
      timer = setInterval(() => { sweep().catch(() => {}); }, sweepIntervalMs);
      timer.unref?.();
    }
  }

  function stop() {
    if (timer) { clearInterval(timer); timer = null; }
  }

  return {
    dir,
    start,
    stop,
    sweep,
    status,
    deleteAll,
    receive,
    claimForSend,
    readBody: (request) => readFileBody(request, { uploadMs, maxBytes: maxFileBytes }),
  };
}
