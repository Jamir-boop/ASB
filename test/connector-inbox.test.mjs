import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, readFile, rm, stat, utimes, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { INBOX_DROP_MS, ackInbox, connectorInboxSummary, connectorPath, connectorInboxDir, queueInboxMessage, readInbox, removeInbox } from '../src/connector-inbox.mjs';

async function fixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-inbox-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const dir = path.join(home, 'connector-inbox');
  return { dir, file: path.join(dir, 'work.json'), send: (text, from, now) => queueInboxMessage(dir, 'work', { text, from }, now),
    ack: (through, options) => ackInbox(dir, 'work', through, options),
    read: (options) => readInbox(dir, 'work', options) };
}

test('inbox keeps order, normalizes fields and never reuses an acknowledged id', async (t) => {
  const { send, read, ack } = await fixture(t);
  assert.deepEqual(await read(), { messages: [], more: 0 });
  assert.deepEqual(await send(' a\r\nb\rc ', undefined, 1), { id: 1 });
  await send('two', ' my   session ', 2);
  await send('three', undefined, 3);
  assert.deepEqual((await read({ nowMs: 4 })).messages, [
    { id: 1, atMs: 1, from: 'PC session', text: 'a\nb\nc' },
    { id: 2, atMs: 2, from: 'my session', text: 'two' },
    { id: 3, atMs: 3, from: 'PC session', text: 'three' },
  ]);
  assert.deepEqual(await ack(2, { nowMs: 4 }), { removed: 2, waiting: 1 });
  assert.deepEqual((await read({ nowMs: 4 })).messages.map(({ id }) => id), [3]);
  assert.deepEqual(await ack(3, { nowMs: 4 }), { removed: 1, waiting: 0 });
  assert.deepEqual(await read({ nowMs: 4 }), { messages: [], more: 0 });
  assert.deepEqual(await send('four'), { id: 4 });
});

test('invalid input leaves the inbox intact', async (t) => {
  const { dir, file, send, ack } = await fixture(t);
  await send('𐐀'.repeat(8000));
  const before = await readFile(file, 'utf8');
  for (const text of ['', '𐐀'.repeat(8001), 'a\0b', 'a\u2028b', 'a\u200bb', 5]) await assert.rejects(send(text), /text/);
  for (const from of ['', 'x'.repeat(101), 'a\0b', null]) await assert.rejects(send('hello', from), /from/);
  await assert.rejects(queueInboxMessage(dir, '../work', { text: 'hello' }), /label/);
  await assert.rejects(removeInbox(dir, '../work'), /label/);
  for (const through of [undefined, null, '1', -1, 1.5, 2 ** 53]) {
    await assert.rejects(ack(through), { message: 'through must be a safe integer of 0 or more.' });
  }
  assert.equal(await readFile(file, 'utf8'), before);
});

test('inbox pages and refuses overflow until acknowledgement', async (t) => {
  const { send, read, ack } = await fixture(t);
  for (let i = 0; i < 25; i++) await send('hello');
  const page = await read();
  assert.equal(page.messages.length, 20);
  assert.equal(page.more, 5);
  for (let i = 25; i < 100; i++) await send('hello');
  await assert.rejects(send('extra'), { message: 'The inbox of "work" is full (100 messages). Wait until the account removes messages.' });
  assert.deepEqual(await ack(20), { removed: 20, waiting: 80 });
  assert.deepEqual(await ack(20), { removed: 0, waiting: 80 });
  assert.equal((await read()).messages[0].id, 21);
  assert.deepEqual(await send('extra'), { id: 101 });
});

test('reads hide expired messages and only writes remove them', async (t) => {
  const { send, read, ack, file } = await fixture(t);
  await send('first', undefined, 0);
  await send('second', undefined, INBOX_DROP_MS);
  const before = await readFile(file);
  assert.equal((await read({ nowMs: INBOX_DROP_MS })).messages.length, 2);
  assert.equal((await read({ nowMs: INBOX_DROP_MS + 1 })).messages[0].id, 2);
  assert.deepEqual(await readFile(file), before);
  assert.deepEqual(await ack(1, { nowMs: INBOX_DROP_MS + 1 }), { removed: 0, waiting: 1 });
  assert.deepEqual(JSON.parse(await readFile(file)).messages.map(({ id }) => id), [2]);
  await send('third', undefined, INBOX_DROP_MS * 2 + 1);
  assert.deepEqual(JSON.parse(await readFile(file)).messages.map(({ id }) => id), [3]);
});

test('30 concurrent sends keep all messages and ids', async (t) => {
  const { send, file } = await fixture(t);
  const results = await Promise.all(Array.from({ length: 30 }, () => send('hello')));
  assert.equal(new Set(results.map(({ id }) => id)).size, 30);
  assert.equal(JSON.parse(await readFile(file)).messages.length, 30);
});

test('only stale locks can be removed', async (t) => {
  const { dir, send } = await fixture(t);
  const lock = path.join(dir, 'work.lock');
  await mkdir(lock, { recursive: true });
  const old = new Date(Date.now() - 11_000);
  await utimes(lock, old, old);
  await send('hello');
  await mkdir(lock);
  const lockWaitMs = process.platform === 'linux' ? 75 : 250;
  const start = Date.now();
  await assert.rejects(queueInboxMessage(dir, 'work', { text: 'busy' }, undefined, lockWaitMs), { message: 'The inbox is busy. Try again.' });
  assert.ok(Date.now() - start >= lockWaitMs);
});

test('a broken inbox is not replaced', async (t) => {
  const { send, read, file, dir } = await fixture(t);
  await mkdir(dir);
  for (const raw of ['{', '{"schema":2}', '{"schema":1,"nextId":0,"messages":[]}']) {
    await writeFile(file, raw);
    const error = { message: 'The inbox file of "work" is not valid.' };
    await assert.rejects(read(), error);
    await assert.rejects(send('hello'), error);
    assert.equal(await readFile(file, 'utf8'), raw);
  }
});

test('inbox files are owner-only', { skip: process.platform === 'win32' }, async (t) => {
  const { send, dir, file } = await fixture(t);
  await send('hello');
  assert.equal((await stat(dir)).mode & 0o777, 0o700);
  assert.equal((await stat(file)).mode & 0o777, 0o600);
});

test('summary lists only account identity and active queue metadata, even with a damaged file', async (t) => {
  const { dir } = await fixture(t);
  const env = { XDG_CONFIG_HOME: dir, XDG_STATE_HOME: dir, APPDATA: dir, LOCALAPPDATA: dir };
  const summary = () => connectorInboxSummary(env, process.platform, INBOX_DROP_MS + 2);
  assert.deepEqual(await summary(), { accounts: [] });
  const file = connectorPath(env);
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, JSON.stringify({ schema: 2, connectors: {
    work: { app: 'chatgpt', title: 'Work', secret: 'hidden', deviceId: 'private' }, bad: {},
  } }));
  const inbox = connectorInboxDir(env);
  for (const [index, from] of ['expired', 'a', 'b', 'c', 'd', 'e', 'f', 'e'].entries()) {
    await queueInboxMessage(inbox, 'work', { from, text: 'private message' }, index + 1);
  }
  await writeFile(path.join(inbox, 'bad.json'), 'not json');
  assert.deepEqual(await summary(), { accounts: [
    { label: 'bad', app: 'claude-duet', appName: 'Claude Duet', title: 'bad', waiting: 0, oldestAtMs: null, newestAtMs: null, from: [] },
    { label: 'work', app: 'chatgpt', appName: 'ChatGPT', title: 'Work', waiting: 7, oldestAtMs: 2, newestAtMs: 8, from: ['e', 'f', 'd', 'c', 'b'] },
  ] });
  await writeFile(file, '{"secret":"hidden"');
  assert.deepEqual(await summary(), { accounts: [] });
});
