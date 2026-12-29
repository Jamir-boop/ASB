// Reads Claude Code's live session registry (<config>/sessions/<pid>.json) and app approvals (<appDir>/logs/main.log). Neither is a published API;
// the waiting status and waitingFor fields were observed in Claude Code 2.1.299, so callers treat them as best effort.
import { constants, promises as fs } from 'node:fs';
import path from 'node:path';

// ASB reserves the owner names for phone and board messages, including old transcripts.
export const PHONE_NAME = /^(?:Phone|user)(-[0-9]+)?$/;
const MAX_RECORD_BYTES = 256 * 1024;
const BRIDGE_SESSION = /^(?:cse|session)_[A-Za-z0-9_-]{1,128}$/;
const text = (value) => typeof value === 'string' ? value : null;
// Claude's rule for a Windows messaging address: a copy of PEER_PIPE in bridge/src/platform.ts:13.
const PEER_PIPE = /^\\\\\.\\pipe\\(?:LOCAL\\)?cc-msg-[0-9a-f]{32}$/i;
const FILETIME = /^[0-9]{1,20}$/;
const pidAlive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };

export async function processStart(pid) {
  try {
    if ((await fs.stat(`/proc/${pid}`)).uid !== process.getuid()) return null;
    const fields = (await fs.readFile(`/proc/${pid}/stat`, 'utf8')).split(') ').pop().split(' ');
    return fields[0] === 'Z' ? null : fields[19] ?? null;
  } catch { return null; }
}

// Windows has no uid and no O_NOFOLLOW: lstat first, as ownedJson in bridge/src/platform.ts does.
async function readRecord(file, windows = false, linkInfo = null) {
  let handle;
  try {
    if (windows) {
      const info = linkInfo || await fs.lstat(file);
      if (!info.isFile() || info.size > MAX_RECORD_BYTES) return null;
    }
    handle = await fs.open(file, windows ? constants.O_RDONLY : constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch { return null; }
  try {
    const info = await handle.stat();
    if (!info.isFile() || (!windows && info.uid !== process.getuid()) || info.size > MAX_RECORD_BYTES) return null;
    const buffer = Buffer.alloc(info.size + 1);
    let size = 0;
    while (size < buffer.length) {
      const { bytesRead } = await handle.read(buffer, size, buffer.length - size, size);
      if (!bytesRead) break;
      size += bytesRead;
    }
    return size > info.size ? null : JSON.parse(buffer.subarray(0, size));
  } catch { return null; } finally { await handle.close(); }
}

// The last parsed record of each registry file by folder and file name, with the lstat of the file before its read. A settled file with the
// same lstat is not opened again; the process check of its record runs at each read, because a process can end with no file change.
const parsedRecords = new Map();
const RECORD_SETTLE_MS = 2_000;
const sameRecordFile = (a, b) => a.dev === b.dev && a.ino === b.ino && a.size === b.size && a.mtimeMs === b.mtimeMs && a.ctimeMs === b.ctimeMs;

const liveFolders = new Map();

export async function readLiveClaudeRegistryFolder(root, { windows = false, registryReads = null, fileScan = null } = {}) {
  const cachedKey = JSON.stringify([root, windows]);
  const cached = liveFolders.get(cachedKey);
  let key, records;
  if (cached && fileScan?.unchanged?.(root)) {
    ({ key, records } = cached);
  } else {
    try {
      const real = await fs.realpath(root);
      key = JSON.stringify([real, windows]);
      if (registryReads && !registryReads.has(key)) registryReads.set(key, readLiveClaudeRegistry([real], { windows }));
      records = await (registryReads ? registryReads.get(key) : readLiveClaudeRegistry([real], { windows }));
      // Keep enough current live rows for the board and its supported message routes. Older entries fall out at the next distinct root.
      if (liveFolders.size >= 256) liveFolders.delete(liveFolders.keys().next().value);
      liveFolders.set(cachedKey, { key, records });
    } catch (error) { liveFolders.delete(cachedKey); throw error; }
  }
  if (registryReads) (registryReads.liveRecords ||= new Map()).set(key, { records, windows });
  return records;
}

// The same PID and pipe rules as the registry reader, without reading its files.
export async function liveClaudeProcessesChanged(records, { windows = false, isAlive = pidAlive,
  processStarted = processStart, listPipes = () => fs.readdir('\\\\.\\pipe\\') } = {}) {
  const pipes = windows ? await listPipes().then((names) => new Set(names.map((name) => name.toLowerCase())), () => null) : null;
  for (const record of records) {
    if (!windows) {
      if (await processStarted(record.pid) !== record.procStart) return true;
    } else if (!isAlive(record.pid) || (pipes && PEER_PIPE.test(record.messagingSocketPath || '')
      && !pipes.has(record.messagingSocketPath.slice('\\\\.\\pipe\\'.length).toLowerCase()))) return true;
  }
  return false;
}

// Returns verified live records only: owned files whose process is alive with the recorded start time.
// The Windows rules run only for a caller that asks for them.
// The engine runs on Node with no FFI, so on Windows it checks the PID and, for a record with a message pipe, that the pipe exists.
// A dead process's pipe goes with it, so a reused PID cannot keep its record. ASB Bridge proves the start time,
// the pipe server, and the user at the write.
export async function readLiveClaudeRegistry(roots, { windows = false, isAlive = pidAlive, now = Date.now, listPipes = () => fs.readdir('\\\\.\\pipe\\') } = {}) {
  if (!windows && process.platform !== 'linux') return [];
  // The pipe names without the `\\.\pipe\` part, in lower case; null when the list cannot be read, so the PID rule applies.
  const pipes = windows ? await listPipes().then((names) => new Set(names.map((name) => name.toLowerCase())), () => null) : null;
  const pipeListed = (record) => pipes === null || typeof record.messagingSocketPath !== 'string' || !PEER_PIPE.test(record.messagingSocketPath)
    || pipes.has(record.messagingSocketPath.slice('\\\\.\\pipe\\'.length).toLowerCase());
  const realRoots = new Set();
  for (const root of roots) {
    const real = await fs.realpath(root).catch(() => null);
    if (real) realRoots.add(real);
  }
  const records = new Map();
  for (const root of realRoots) {
    let files;
    const cacheKey = `${windows}\0${root}`;
    try { files = await fs.readdir(root); } catch (error) {
      parsedRecords.delete(cacheKey);
      if (['ENOENT', 'ENOTDIR'].includes(error.code)) continue;
      throw error;
    }
    const previous = parsedRecords.get(cacheKey);
    const parsed = new Map();
    parsedRecords.set(cacheKey, parsed);
    for (const file of files.filter((name) => /^[1-9][0-9]*\.json$/.test(name))) {
      const filePath = path.join(root, file);
      const readAtMs = now();
      const info = await fs.lstat(filePath).catch(() => null);
      if (!info) continue;
      const cached = previous?.get(file);
      let record = cached?.settled && sameRecordFile(cached.info, info) ? cached.record : await readRecord(filePath, windows, info);
      // File times are coarse, so a second write of the same size soon after the first can keep the stat: a file changed in the last
      // 2 s is read again. A failed read (for example, no free file handle or a half-written file) is also tried again at the next read,
      // and until then the last record that parsed from the file stands in, so a live process does not seem to end.
      if (record) parsed.set(file, { info, record, settled: Math.max(info.mtimeMs, info.ctimeMs) < readAtMs - RECORD_SETTLE_MS });
      else if (cached) { record = cached.record; parsed.set(file, { ...cached, settled: false }); }
      if (!record || typeof record !== 'object' || Array.isArray(record) || record.pid !== Number(file.slice(0, -5))
        || typeof record.name !== 'string' || typeof record.sessionId !== 'string'
        || record.procStart === undefined || record.procStart === null) continue;
      const start = windows ? (typeof record.procStart === 'string' && FILETIME.test(record.procStart) && isAlive(record.pid) && pipeListed(record) ? record.procStart : null)
        : await processStart(record.pid);
      if (start === null || start !== String(record.procStart)) continue;
      records.set(`${record.pid}:${start}`, { pid: record.pid, procStart: start, sessionId: record.sessionId,
        hostSessionId: text(record.hostSessionId), name: record.name, status: text(record.status),
        waitingFor: typeof record.waitingFor === 'string' && record.waitingFor.length <= 64 ? record.waitingFor : undefined,
        statusUpdatedAt: Number.isFinite(record.statusUpdatedAt) ? record.statusUpdatedAt : 0,
        cwd: text(record.cwd), kind: text(record.kind), entrypoint: text(record.entrypoint),
        startedAt: Number.isFinite(record.startedAt) ? record.startedAt : 0,
        bridgeSessionId: typeof record.bridgeSessionId === 'string' && BRIDGE_SESSION.test(record.bridgeSessionId)
          ? record.bridgeSessionId : undefined,
        // Only a record of the peer protocol has an inbox that the ASB Bridge can write to.
        messagingSocketPath: record.peerProtocol === 1 && typeof record.messagingSocketPath === 'string'
          && (!windows || PEER_PIPE.test(record.messagingSocketPath)) ? record.messagingSocketPath : undefined });
    }
  }
  return [...records.values()];
}

const APPROVAL_WINDOW_BYTES = 1024 * 1024;
// On Windows the Number ino of a file ID above 2^53 is rounded, so a new log can have the identity of the old one; the bytes before the offset must match too, as in src/claude-data.mjs.
const APPROVAL_GUARD_BYTES = 64;
const approvalLogs = new Map();
const UUID = '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}';
const LOG_TIME = '(\\d{4})-(\\d{2})-(\\d{2}) (\\d{2}):(\\d{2}):(\\d{2}) \\[info\\] ';
const TOOL = '[A-Za-z0-9_:.-]{1,128}';
const emittedApproval = new RegExp(`^${LOG_TIME}Emitted tool permission request (${UUID}) for (${TOOL}) in session (local_${UUID})$`);
const receivedApproval = new RegExp(`^${LOG_TIME}Received permission response for (${UUID}):`);
const respondedApproval = new RegExp(`^${LOG_TIME}LocalSessions\\.respondToToolPermission: requestId=(${UUID}),`);
const abortedApproval = new RegExp(`^${LOG_TIME}Permission request (${UUID}) for ${TOOL} aborted$`);
// Only a finished quit writes willQuit; a vetoed quit and a second app launch keep the approvals open.
const quitApprovals = new RegExp(`^${LOG_TIME}willQuit: handler fired`);

// shortcut: Requests older than the read window or open across a log rotation are not seen; upgrade when the app writes open approvals to a state file.
export async function readClaudeAppApprovals(appDir, { windows = process.platform === 'win32', fileScan = null } = {}) {
  const file = path.join(appDir, 'logs', 'main.log');
  let handle;
  try {
    handle = await fs.open(file, windows ? 'r' : constants.O_RDONLY | constants.O_NONBLOCK);
    const info = await handle.stat();
    if (!info.isFile()) return new Map();
    fileScan?.statusFiles?.set(file, info);
    let state = approvalLogs.get(file);
    let replaced = !state || state.dev !== info.dev || state.ino !== info.ino || info.size < state.offset
      || info.size - state.offset > 4 * APPROVAL_WINDOW_BYTES;
    if (!replaced && state.guard.length > 0) {
      const guard = Buffer.alloc(state.guard.length);
      const { bytesRead } = await handle.read(guard, 0, guard.length, state.offset - guard.length);
      replaced = bytesRead < guard.length || !guard.equals(state.guard);
    }
    if (replaced) {
      state = { dev: info.dev, ino: info.ino, offset: Math.max(0, info.size - APPROVAL_WINDOW_BYTES), open: new Map(), emitted: 0, received: 0, guard: Buffer.alloc(0) };
      state.skipFirst = state.offset > 0;
    }
    const readOffset = state.offset;
    const buffer = Buffer.alloc(info.size - readOffset);
    let size = 0;
    while (size < buffer.length) {
      const { bytesRead } = await handle.read(buffer, size, buffer.length - size, readOffset + size);
      if (!bytesRead) break;
      size += bytesRead;
    }
    const completeEnd = buffer.subarray(0, size).lastIndexOf(10) + 1;
    state.offset = readOffset + completeEnd;
    const guardTail = buffer.subarray(Math.max(0, completeEnd - APPROVAL_GUARD_BYTES), completeEnd);
    state.guard = Buffer.from(Buffer.concat([state.guard, guardTail]).subarray(-APPROVAL_GUARD_BYTES));
    const lines = buffer.subarray(0, completeEnd).toString('utf8').split('\n');
    lines.pop();
    for (const raw of lines) {
      if (state.skipFirst) { state.skipFirst = false; continue; }
      const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
      const emitted = emittedApproval.exec(line);
      if (emitted) {
        const [, year, month, day, hour, minute, second, requestId, tool, sessionId] = emitted;
        state.open.delete(requestId);
        state.open.set(requestId, { sessionId, tool, atMs: new Date(+year, +month - 1, +day, +hour, +minute, +second).getTime() });
        if (state.open.size > 256) state.open.delete(state.open.keys().next().value);
        state.emitted += 1;
      } else {
        const received = receivedApproval.exec(line);
        if (received) state.received += 1;
        const closed = received || respondedApproval.exec(line) || abortedApproval.exec(line);
        if (closed) state.open.delete(closed[7]);
        else if (quitApprovals.test(line)) state.open.clear();
      }
    }
    approvalLogs.set(file, state);
    const approvals = new Map();
    for (const { sessionId, tool, atMs } of state.open.values()) {
      if (!approvals.has(sessionId) || atMs >= approvals.get(sessionId).atMs) approvals.set(sessionId, { tool, atMs });
    }
    // Many responses with no request mean that the app changed its request line.
    Object.defineProperty(approvals, 'formatChanged', { value: state.received >= 3 && state.emitted === 0 });
    return approvals;
  } catch {
    approvalLogs.delete(file);
    return new Map();
  } finally { await handle?.close().catch(() => {}); }
}
