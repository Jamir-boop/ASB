// Claude Duet rows: the threads and tasks that a Claude Duet account sends through the `duet_sync` tool of `asb connector`.
// The connector writes one owner-only file per connector label; the engine reads the files at each scan and shows them as
// read-only rows. Only the fields below go in: an id, a kind, a short title, a status, and an optional short detail and time.
// No link, no message text, no path. A Duet row cannot be opened, messaged, or answered from ASB, and it is not sent to the
// other machines of a group.
import { promises as fs } from 'node:fs';
import path from 'node:path';
import { stateDir } from './platform-paths.mjs';

export const DUET_PROVIDER = 'claude-duet';
export const CONNECTOR_APPS = { 'claude-duet': 'Claude Duet', chatgpt: 'ChatGPT', other: 'AI account' };
export const DUET_LABEL = CONNECTOR_APPS[DUET_PROVIDER];
export const DUET_STATUSES = ['working', 'needs_you', 'waiting', 'done'];
export const MAX_DUET_ITEMS = 100;
const MAX_FILES = 16;
const MAX_FILE_BYTES = 256 * 1024;
// The list is a snapshot of the moment it was sent. After 3 hours it shows Unknown; after 7 days it is not shown.
export const DUET_STALE_MS = 3 * 60 * 60 * 1000;
export const DUET_DROP_MS = 7 * 24 * 60 * 60 * 1000;
// An item that leaves the list and was not done stays as done for 1 hour, so a phone that showed it as needing the user sees it
// end (the phone keeps the last state of a row that disappears). It gives no Done attention.
export const DUET_KEEP_REMOVED_MS = 60 * 60 * 1000;
const ID = /^[A-Za-z0-9_-]{1,100}$/;
const LABEL = /^[a-z0-9-]{1,32}$/;
// Control and format characters (line breaks, bidirectional marks) never reach a row.
const BAD_CHAR = /[\p{Cc}\p{Cf}\u2028\u2029]/u;

export const duetRowsDir = (env = process.env, platform = process.platform) =>
  (platform === 'win32' ? path.win32 : path.posix).join(stateDir(env, platform), 'duet');
const fileOf = (dir, label) => path.join(dir, `${label}.json`);

function shortText(value, max) {
  if (typeof value !== 'string') return null;
  const trimmed = value.replace(/\s+/g, ' ').trim();
  return trimmed && [...trimmed].length <= max && !BAD_CHAR.test(trimmed) ? trimmed : null;
}

export const checkConnectorTitle = (value) => typeof value === 'string' && !BAD_CHAR.test(value) ? shortText(value, 40) : null;

export const validConnectorApp = (app) => typeof app === 'string' && Object.hasOwn(CONNECTOR_APPS, app);

export function connectorIdentity(label, { app, title }) {
  return { app: validConnectorApp(app) ? app : DUET_PROVIDER,
    title: checkConnectorTitle(title) ?? label };
}

// Strict: a bad item fails the whole list with a reason, so the caller can fix it. The same check runs on the file that the
// engine reads, where a bad item is only dropped.
// `stored` also takes `removed_at`, which only the connector writes (an item kept after it left the list).
export function checkDuetItem(item, { stored = false } = {}) {
  if (!item || typeof item !== 'object' || Array.isArray(item)) return { error: 'Each item is an object.' };
  const fields = ['id', 'kind', 'title', 'status', 'detail', 'updated_at', ...(stored ? ['removed_at'] : [])];
  const extra = Object.keys(item).filter((key) => !fields.includes(key));
  if (extra.length) return { error: `Unknown item field: ${extra[0]}.` };
  if (typeof item.id !== 'string' || !ID.test(item.id)) return { error: 'id has 1 to 100 characters: letters, digits, _ and -.' };
  if (!['thread', 'task'].includes(item.kind)) return { error: `kind of ${item.id} is thread or task.` };
  const title = shortText(item.title, 200);
  if (!title) return { error: `title of ${item.id} has 1 to 200 characters on one line.` };
  if (!DUET_STATUSES.includes(item.status)) return { error: `status of ${item.id} is one of ${DUET_STATUSES.join(', ')}.` };
  const detail = item.detail === undefined || item.detail === '' ? '' : shortText(item.detail, 200);
  if (detail === null) return { error: `detail of ${item.id} has at most 200 characters on one line.` };
  let updatedAtMs = 0;
  if (item.updated_at !== undefined) {
    updatedAtMs = typeof item.updated_at === 'string' ? Date.parse(item.updated_at) : NaN;
    if (!Number.isFinite(updatedAtMs) || updatedAtMs <= 0) return { error: `updated_at of ${item.id} is an ISO 8601 time.` };
  }
  let removedAtMs = 0;
  if (item.removed_at !== undefined) {
    removedAtMs = typeof item.removed_at === 'string' ? Date.parse(item.removed_at) : NaN;
    if (!Number.isFinite(removedAtMs) || removedAtMs <= 0 || item.status !== 'done') return { error: `removed_at of ${item.id} is invalid.` };
  }
  return { item: { id: item.id, kind: item.kind, title, status: item.status, ...(detail ? { detail } : {}), ...(updatedAtMs ? { updatedAtMs } : {}),
    ...(removedAtMs ? { removedAtMs } : {}) } };
}

export function checkDuetItems(items) {
  if (!Array.isArray(items)) return { error: 'items is a list.' };
  if (items.length > MAX_DUET_ITEMS) return { error: `Send at most ${MAX_DUET_ITEMS} items.` };
  const checked = [];
  const keys = new Set();
  for (const value of items) {
    const { item, error } = checkDuetItem(value);
    if (error) return { error };
    const key = `${item.kind}:${item.id}`;
    if (keys.has(key)) return { error: `The ${item.kind} ${item.id} is in the list twice.` };
    keys.add(key);
    checked.push(item);
  }
  return { items: checked };
}

const keyOf = (item) => `${item.kind}:${item.id}`;

// The saved list plus the items that left it: an item of the saved list that is not in the new one and was not done stays as
// done, with the time it left (a kept copy keeps its first time), until 1 hour after that time. An item that comes back replaces
// its kept copy. A done item that leaves goes at once.
export function mergeRemovedDuetItems(saved, items, nowMs) {
  const sent = new Set(items.map(keyOf));
  const kept = (saved || []).filter((item) => !sent.has(keyOf(item)) && (item.removedAtMs ? nowMs - item.removedAtMs < DUET_KEEP_REMOVED_MS : item.status !== 'done'))
    .map((item) => item.removedAtMs ? item : { ...item, status: 'done', updatedAtMs: nowMs, removedAtMs: nowMs });
  return [...items, ...kept];
}

// Replaces the list of one label (with the kept copies above). Owner-only, written through a temp file, so the engine never reads
// half a list.
export async function writeDuetRows(dir, label, items, nowMs = Date.now(), identity = {}) {
  if (!LABEL.test(label)) throw new Error('Invalid connector label.');
  const file = fileOf(dir, label);
  items = mergeRemovedDuetItems((await readStored(file))?.items, items, nowMs);
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  // The file keeps the tool's own field names, so the engine checks it with the same rule.
  const time = (value) => new Date(value).toISOString();
  const saved = items.map(({ updatedAtMs, removedAtMs, ...item }) => ({ ...item, ...(updatedAtMs ? { updated_at: time(updatedAtMs) } : {}),
    ...(removedAtMs ? { removed_at: time(removedAtMs) } : {}) }));
  await saveList(file, { schema: 1, sentAtMs: nowMs, ...connectorIdentity(label, identity), items: saved });
}

export async function retitleDuetRows(dir, label, identity) {
  if (!LABEL.test(label)) throw new Error('Invalid connector label.');
  const file = fileOf(dir, label);
  const list = await readRawList(file);
  if (list) await saveList(file, { ...list, ...connectorIdentity(label, identity) });
}

async function saveList(file, list) {
  const temporary = `${file}.${process.pid}.tmp`;
  await fs.rm(temporary, { force: true });
  try {
    await fs.writeFile(temporary, JSON.stringify(list) + '\n', { flag: 'wx', mode: 0o600 });
    await fs.rename(temporary, file);
    await fs.chmod(file, 0o600);
  } finally { await fs.rm(temporary, { force: true }); }
}

export const removeDuetRows = (dir, label) => LABEL.test(label) ? fs.rm(fileOf(dir, label), { force: true }) : Promise.resolve();

// The last parse of each file, by its stat, so a scan every 2 seconds reads no unchanged file.
const parsed = new Map();

async function readList(file) {
  let info;
  try { info = await fs.lstat(file); } catch { parsed.delete(file); return null; }
  if (!info.isFile() || info.size > MAX_FILE_BYTES) return null;
  const signature = `${info.dev}:${info.ino}:${info.size}:${info.mtimeMs}`;
  const kept = parsed.get(file);
  if (kept?.signature === signature) return kept.value;
  const value = await readStored(file);
  parsed.set(file, { signature, value });
  return value;
}

async function readRawList(file) {
  try {
    const raw = JSON.parse(await fs.readFile(file, 'utf8'));
    if (raw?.schema === 1 && Number.isSafeInteger(raw.sentAtMs) && raw.sentAtMs > 0 && Array.isArray(raw.items)) {
      return raw;
    }
  } catch {}
  return null;
}

// One saved list, checked item by item (a bad item is dropped). It holds at most MAX_DUET_ITEMS sent items and as many kept copies.
async function readStored(file) {
  const raw = await readRawList(file);
  if (!raw) return null;
  const items = raw.items.slice(0, 2 * MAX_DUET_ITEMS).map((item) => checkDuetItem(item, { stored: true }).item).filter(Boolean);
  return { sentAtMs: raw.sentAtMs, items, ...connectorIdentity(path.basename(file, '.json'), raw) };
}

function rowOf(label, item, { sentAtMs, app, title }, stale) {
  const providerLabel = CONNECTOR_APPS[app];
  const updatedAtMs = Math.min(item.updatedAtMs || sentAtMs, sentAtMs);
  const kindLabel = item.kind === 'task' ? 'Task' : 'Thread';
  const state = stale ? 'unknown' : item.status === 'working' ? 'working' : item.status === 'needs_you' ? 'waiting' : 'idle';
  const reason = stale ? 'Claude Duet has not sent this list for more than 3 hours.' : item.removedAtMs ? 'Removed from the Claude Duet list.'
    : item.detail || (item.status === 'working' ? 'Claude is working on it.' : item.status === 'needs_you' ? 'It needs you in Claude Duet.'
      : item.status === 'waiting' ? 'It waits on someone else.' : 'Done in Claude Duet.');
  return {
    id: `duet:${label}:${item.kind}:${item.id}`, externalId: item.id, provider: DUET_PROVIDER, providerLabel,
    sourceId: `duet-${label}`, sourceLabel: title, sourceColor: '#d97757',
    sourceShowMarker: true, surface: 'app', title: item.title, projectName: kindLabel, cwd: '', archived: false, updatedAtMs,
    state, reason, workingSinceMs: state === 'working' ? updatedAtMs : 0, questionPending: state === 'waiting',
    // A done item is a finished task for the attention rules: the tracker gives it Done once, when it was seen working before.
    // A kept copy of a removed item has no completion, so it never gives Done.
    ...(!stale && item.status === 'done' && !item.removedAtMs ? { completionAtMs: updatedAtMs, lastOutcome: 'task_complete' } : {}),
    machineId: DUET_PROVIDER, machineName: `${providerLabel} · ${title}`, remote: true, remoteCache: false, canOpen: false, appDeepLink: '', subagentCount: 0,
  };
}

// The rows of every label. A missing folder gives no rows; a bad file gives no rows for its label only.
export async function loadDuetRows({ dir = duetRowsDir(), nowMs = Date.now() } = {}) {
  let names;
  try { names = await fs.readdir(dir); } catch { return []; }
  const labels = names.filter((name) => name.endsWith('.json') && LABEL.test(name.slice(0, -5))).map((name) => name.slice(0, -5))
    .sort().slice(0, MAX_FILES);
  const rows = [];
  for (const label of labels) {
    const list = await readList(fileOf(dir, label));
    if (!list || nowMs - list.sentAtMs >= DUET_DROP_MS) continue;
    const stale = nowMs - list.sentAtMs >= DUET_STALE_MS;
    for (const item of list.items) {
      if (!item.removedAtMs || nowMs - item.removedAtMs < DUET_KEEP_REMOVED_MS) rows.push(rowOf(label, item, list, stale));
    }
  }
  return rows;
}
