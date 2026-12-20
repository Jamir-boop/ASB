// One local queue per connector label. The CLI and the MCP server can update it at the same time.
import { promises as fs } from 'node:fs';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { accountOf } from './connector-accounts.mjs';
import { configDir, stateDir } from './platform-paths.mjs';

export const MAX_INBOX_TEXT = 8000;
export const MAX_INBOX_FROM = 100;
export const MAX_INBOX_MESSAGES = 100;
export const INBOX_PAGE_SIZE = 20;
export const INBOX_DROP_MS = 7 * 24 * 60 * 60 * 1000;
const BAD_CHAR = /[\p{Cc}\p{Cf}\u2028\u2029]/u;

export const connectorPath = (env = process.env, platform = process.platform) => path.join(configDir(env, platform), 'connector.json');
export const connectorInboxDir = (env = process.env, platform = process.platform) =>
  (platform === 'win32' ? path.win32 : path.posix).join(stateDir(env, platform), 'connector-inbox');

function messageFields(from, text) {
  from = typeof from === 'string' ? from.replace(/\s+/g, ' ').trim() : '';
  text = typeof text === 'string' ? text.replace(/\r\n?/g, '\n').trim() : '';
  if (!from || [...from].length > MAX_INBOX_FROM || BAD_CHAR.test(from)) {
    throw new Error(`The sender name (from) needs 1 to ${MAX_INBOX_FROM} characters without control or format characters.`);
  }
  if (!text || [...text].length > MAX_INBOX_TEXT || BAD_CHAR.test(text.replace(/[\n\t]/g, ''))) {
    throw new Error(`Message text needs 1 to ${MAX_INBOX_TEXT} characters. Only tabs and line breaks can be control characters. No format characters.`);
  }
  return { from, text };
}

function inboxFile(dir, label) {
  if (typeof label !== 'string' || !/^[a-z0-9-]{1,32}$/.test(label)) throw new Error('Invalid connector label.');
  return path.join(dir, `${label}.json`);
}

async function withLock(dir, label, action, lockWaitMs = 2000) {
  const file = inboxFile(dir, label);
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  await fs.chmod(dir, 0o700);
  const lock = path.join(dir, `${label}.lock`);
  const deadline = Date.now() + lockWaitMs;
  let removedStale = false;
  for (;;) {
    try { await fs.mkdir(lock, { mode: 0o700 }); break; }
    catch (error) { if (error.code !== 'EEXIST') throw error; }
    if (Date.now() >= deadline) throw new Error('The inbox is busy. Try again.');
    if (!removedStale) {
      try {
        if (Date.now() - (await fs.stat(lock)).mtimeMs > 10_000) {
          await fs.rmdir(lock);
          removedStale = true;
          continue;
        }
      } catch (error) { if (error.code !== 'ENOENT') throw error; }
    }
    await delay(25);
  }
  try { return await action(file); }
  finally { await fs.rmdir(lock); }
}

async function load(file, label) {
  let raw;
  try { raw = await fs.readFile(file, 'utf8'); }
  catch (error) {
    if (error.code === 'ENOENT') return { schema: 1, nextId: 1, messages: [] };
    throw error;
  }
  const invalid = new Error(`The inbox file of "${label}" is not valid.`);
  try {
    const inbox = JSON.parse(raw);
    const { schema, nextId, messages } = inbox;
    if (schema !== 1 || !Number.isSafeInteger(nextId) || nextId < 1 || !Array.isArray(messages)
      || messages.length > MAX_INBOX_MESSAGES || Object.keys(inbox).length !== 3) throw invalid;
    let previous = 0;
    for (const message of messages) {
      const { id, atMs, from, text } = message;
      const fields = messageFields(from, text);
      if (!Number.isSafeInteger(id) || id <= previous || id >= nextId || !Number.isSafeInteger(atMs)
        || !Number.isFinite(new Date(atMs).getTime()) || fields.from !== from || fields.text !== text
        || Object.keys(message).length !== 4) throw invalid;
      previous = id;
    }
    return inbox;
  } catch { throw invalid; }
}

async function save(file, inbox) {
  const temporary = `${file}.${process.pid}.tmp`;
  await fs.rm(temporary, { force: true });
  try {
    await fs.writeFile(temporary, JSON.stringify(inbox) + '\n', { flag: 'wx', mode: 0o600 });
    await fs.rename(temporary, file);
  } finally { await fs.rm(temporary, { force: true }); }
}

export async function queueInboxMessage(dir, label, { from = 'PC session', text }, nowMs = Date.now(), lockWaitMs) {
  const fields = messageFields(from, text);
  return withLock(dir, label, async (file) => {
    const inbox = await load(file, label);
    inbox.messages = inbox.messages.filter(({ atMs }) => nowMs - atMs <= INBOX_DROP_MS);
    if (inbox.messages.length >= MAX_INBOX_MESSAGES) {
      throw new Error(`The inbox of "${label}" is full (${MAX_INBOX_MESSAGES} messages). Wait until the account removes messages.`);
    }
    if (!Number.isSafeInteger(inbox.nextId + 1)) throw new Error('No more inbox message ids are available.');
    const id = inbox.nextId++;
    inbox.messages.push({ id, atMs: nowMs, ...fields });
    await save(file, inbox);
    return { id };
  }, lockWaitMs);
}

const waitingMessages = async (dir, label, nowMs) =>
  (await load(inboxFile(dir, label), label)).messages.filter(({ atMs }) => nowMs - atMs <= INBOX_DROP_MS);

export async function readInbox(dir, label, { nowMs = Date.now() } = {}) {
  const waiting = await waitingMessages(dir, label, nowMs);
  return { messages: waiting.slice(0, INBOX_PAGE_SIZE), more: Math.max(0, waiting.length - INBOX_PAGE_SIZE) };
}

// For the events notifier: the newest waiting message and the number of waiting messages. It reads without the lock.
export async function inboxTail(dir, label, { nowMs = Date.now() } = {}) {
  const waiting = await waitingMessages(dir, label, nowMs);
  return { newest: waiting.at(-1) ?? null, waiting: waiting.length };
}

export async function ackInbox(dir, label, through, { nowMs = Date.now() } = {}) {
  if (!Number.isSafeInteger(through) || through < 0) throw new Error('through must be a safe integer of 0 or more.');
  return withLock(dir, label, async (file) => {
    const inbox = await load(file, label);
    const active = inbox.messages.filter(({ atMs }) => nowMs - atMs <= INBOX_DROP_MS);
    const waiting = active.filter(({ id }) => id > through);
    if (waiting.length !== inbox.messages.length) await save(file, { ...inbox, messages: waiting });
    return { removed: active.length - waiting.length, waiting: waiting.length };
  });
}

export const removeInbox = (dir, label) => withLock(dir, label, (file) => fs.rm(file, { force: true }));

async function configuredAccounts(env, platform) {
  try {
    const config = JSON.parse(await fs.readFile(connectorPath(env, platform), 'utf8'));
    if (config.schema === 1) return [accountOf('default', {})];
    const entries = config.connectors;
    if (config.schema !== 2 || !entries || typeof entries !== 'object' || Array.isArray(entries)) return [];
    return Object.keys(entries).sort().filter((label) => /^[a-z0-9-]{1,32}$/.test(label) && entries[label])
      .map((label) => accountOf(label, entries[label]));
  } catch { return []; } // A JSON parse error can contain part of a secret.
}

export async function connectorInboxSummary(env = process.env, platform = process.platform, nowMs = Date.now()) {
  const dir = connectorInboxDir(env, platform);
  const accounts = await configuredAccounts(env, platform);
  for (const account of accounts) {
    const messages = await waitingMessages(dir, account.label, nowMs).catch(() => []);
    messages.sort((a, b) => b.atMs - a.atMs || b.id - a.id);
    account.waiting = messages.length;
    account.oldestAtMs = messages.at(-1)?.atMs ?? null;
    account.newestAtMs = messages[0]?.atMs ?? null;
    account.from = [...new Set(messages.map(({ from }) => from))].slice(0, 5);
  }
  return { accounts };
}
