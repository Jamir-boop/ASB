import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash, createHmac } from 'node:crypto';
import { mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { createConnector } from '../scripts/asb-connector.mjs';
import { connectorEventsPath, forgetConnectorEvents, signWebhook } from '../src/connector-events.mjs';
import { queueInboxMessage } from '../src/connector-inbox.mjs';
import { close, fakeTimers, listen } from './helpers.mjs';

const CALLBACK = 'https://connectors.api.openai.com/webhook/mcp-events/cb-path-1';
const SECRET = `whsec_${Buffer.alloc(32, 7).toString('base64')}`;
const DAY_MS = 24 * 60 * 60 * 1000;

async function until(read) {
  for (let tries = 0; tries < 150; tries += 1) {
    const value = await read();
    if (value) return value;
    await delay(20);
  }
  assert.fail('The wait ended without the expected state.');
}

// Two paired accounts with made-up secrets behind a fake gateway, and a fake callback host that records each POST.
async function eventsFixture(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-connector-events-test-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const entry = (letter, extra) => ({ deviceId: letter.repeat(12), secret: letter.toUpperCase().repeat(43), message: true, addresses: ['127.0.0.1'],
    gatewayPort: 1048, fingerprint: letter.repeat(64), token: letter.repeat(43), ...extra });
  const config = { schema: 2, port: 4631, connectors: { work: entry('c', { app: 'chatgpt', title: 'GPT work' }), default: entry('a') } };
  const inboxDir = path.join(dir, 'inbox');
  const eventsFile = path.join(dir, 'state', 'connector-events.json');
  const state = { time: Date.parse('2026-12-18T10:00:00Z'), device: 200, posts: [], logs: [], timers: fakeTimers(), replies: [] };
  // The reply of the callback: a queued one, else an echo of a challenge, else 200.
  state.callback = (request) => state.replies.length ? state.replies.shift()
    : request.body.type === 'verification' ? { status: 200, body: JSON.stringify({ challenge: request.body.challenge }) } : { status: 200, body: '' };
  const eventsPost = async (url, { headers, body, timeoutMs }) => {
    const request = { url, headers, raw: body, body: JSON.parse(body), timeoutMs };
    state.posts.push(request);
    const reply = await state.callback(request);
    if (reply instanceof Error) throw reply;
    return reply;
  };
  const start = async () => {
    const server = createConnector(() => config, { now: () => state.time, inboxDir, eventsFile, eventsPost, timers: state.timers,
      onEventsLog: (line) => state.logs.push(line), request: async () => ({ status: state.device, body: {} }) });
    const port = await listen(server);
    t.after(() => close(server));
    const rpc = async (method, params, { label = 'work' } = {}) => {
      const response = await fetch(`http://127.0.0.1:${port}/mcp/${config.connectors[label].secret}`,
        { method: 'POST', body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }) });
      return (await response.json());
    };
    return { server, rpc };
  };
  const events = () => state.posts.filter((request) => request.body.type !== 'verification');
  const store = async () => JSON.parse(await readFile(eventsFile, 'utf8'));
  const subscribeParams = (extra = {}) => ({ name: 'inbox.message', arguments: {}, delivery: { mode: 'webhook', url: CALLBACK, secret: SECRET }, cursor: null, ...extra });
  // Runs a fake timer once and takes it out of the list.
  const fire = (handle) => {
    state.timers.pending.splice(state.timers.pending.indexOf(handle), 1);
    handle.run();
  };
  return { config, state, start, events, store, eventsFile, inboxDir, subscribeParams, fire };
}

const expectedSignature = (secret, id, timestamp, body) =>
  `v1,${createHmac('sha256', Buffer.from(secret.slice('whsec_'.length), 'base64')).update(`${id}.${timestamp}.${body}`).digest('base64')}`;

test('signWebhook gives the v1 HMAC-SHA256 of id.timestamp.body with the decoded key', () => {
  const body = '{"eventId":"evt_1","name":"inbox.message"}';
  assert.equal(signWebhook(SECRET, 'evt_1', '1766052000', body), expectedSignature(SECRET, 'evt_1', '1766052000', body));
  assert.match(signWebhook(SECRET, 'evt_1', '1766052000', body), /^v1,[A-Za-z0-9+/]{43}=$/);
});

test('subscribe verifies the callback with a signed challenge, then saves one subscription for 7 days', async (t) => {
  const { state, start, store, eventsFile, subscribeParams } = await eventsFixture(t);
  const { rpc } = await start();
  const reply = await rpc('events/subscribe', subscribeParams());
  const { id, refreshBefore, cursor, truncated } = reply.result;
  assert.doesNotMatch(JSON.stringify(reply), /whsec_|cb-path/);
  assert.match(id, /^sub_[a-f0-9]{32}$/);
  assert.deepEqual([refreshBefore, cursor, truncated], [new Date(state.time + 7 * DAY_MS).toISOString(), null, false]);
  assert.deepEqual(Object.keys(reply.result).sort(), ['cursor', 'id', 'refreshBefore', 'truncated']);
  const [check] = state.posts;
  assert.equal(check.url, CALLBACK);
  assert.equal(check.timeoutMs, 10_000);
  assert.equal(check.body.type, 'verification');
  assert.equal(typeof check.body.challenge, 'string');
  assert.match(check.headers['webhook-id'], /^msg_verification_[a-f0-9]+$/);
  assert.equal(check.headers['webhook-timestamp'], String(Math.floor(state.time / 1000)));
  assert.equal(check.headers['webhook-signature'], expectedSignature(SECRET, check.headers['webhook-id'], check.headers['webhook-timestamp'], check.raw));
  assert.equal(check.headers['content-type'], 'application/json');
  assert.equal(check.headers['X-MCP-Subscription-Id'], id);

  // The same params again: the same id, one entry, a new secret and a new time.
  state.time += 1000;
  const secret2 = `whsec_${Buffer.alloc(24, 9).toString('base64')}`;
  const again = await rpc('events/subscribe', subscribeParams({ delivery: { mode: 'webhook', url: CALLBACK, secret: secret2 }, ttlMs: 3_600_000 }));
  assert.equal(again.result.id, id);
  assert.equal(again.result.refreshBefore, new Date(state.time + 3_600_000).toISOString());
  const saved = await store();
  assert.deepEqual(Object.keys(saved.subscriptions), [id]);
  assert.equal(saved.subscriptions[id].secret, secret2);
  assert.deepEqual(saved.notified, { work: 0 });
  assert.equal(saved.subscriptions[id].owner, createHash('sha256').update('C'.repeat(43)).digest('hex'));
  // A ttlMs over 7 days gets 7 days; a ttlMs that is not a positive number gets 7 days too.
  for (const ttlMs of [30 * DAY_MS, null, -5, 'x']) {
    assert.equal((await rpc('events/subscribe', subscribeParams({ ttlMs }))).result.refreshBefore, new Date(state.time + 7 * DAY_MS).toISOString());
  }
  assert.equal((await stat(eventsFile)).mode & 0o777, 0o600);
  assert.equal((await stat(path.dirname(eventsFile))).mode & 0o777, 0o700);
  assert.deepEqual(state.logs.filter((line) => line.includes('subscribe ok')).length, 6);
  assert.equal(state.logs[0], `events work subscribe ok ${id}`);
});

test('subscribe refuses a failed challenge, a timeout, and bad params with the right JSON-RPC errors', async (t) => {
  const { state, start, store, eventsFile, subscribeParams } = await eventsFixture(t);
  const { rpc } = await start();
  state.replies.push({ status: 200, body: JSON.stringify({ challenge: 'wrong' }) });
  assert.deepEqual((await rpc('events/subscribe', subscribeParams())).error,
    { code: -32015, message: 'CallbackEndpointError', data: { reason: 'challenge_failed' } });
  state.replies.push({ status: 500, body: '' });
  assert.equal((await rpc('events/subscribe', subscribeParams())).error.data.reason, 'challenge_failed');
  state.replies.push(Object.assign(new Error('late'), { code: 'timeout' }));
  assert.deepEqual((await rpc('events/subscribe', subscribeParams())).error.data, { reason: 'timeout' });
  state.replies.push(Object.assign(new Error('refused'), { code: 'ECONNREFUSED' }));
  assert.equal((await rpc('events/subscribe', subscribeParams())).error.data.reason, 'challenge_failed');
  await assert.rejects(stat(eventsFile), { code: 'ENOENT' });

  const posts = state.posts.length;
  const refused = async (params, message) => {
    const { error } = await rpc('events/subscribe', params);
    assert.deepEqual([error.code, error.message], [-32602, message]);
  };
  const delivery = (extra) => ({ delivery: { mode: 'webhook', url: CALLBACK, secret: SECRET, ...extra } });
  const notAllowed = 'The callback URL is not allowed.';
  for (const url of ['https://evil.example/x', 'http://connectors.api.openai.com/x', 'https://connectors.api.openai.com:8443/x',
    'https://user@connectors.api.openai.com/x', 'https://u:p@connectors.api.openai.com/x', `https://connectors.api.openai.com/${'a'.repeat(2048)}`, 'not a url', 7]) {
    await refused(subscribeParams(delivery({ url })), notAllowed);
  }
  for (const secret of ['whsec_short', 'whsec_' + Buffer.alloc(23).toString('base64'), 'whsec_' + Buffer.alloc(65).toString('base64'),
    Buffer.alloc(32).toString('base64'), 'whsec_!!!!', undefined]) {
    await refused(subscribeParams(delivery({ secret })), 'The delivery secret is not valid.');
  }
  await refused(subscribeParams({ name: 'inbox.other' }), 'Unknown event.');
  await refused(subscribeParams({ arguments: { label: 'x' } }), 'inbox.message takes no arguments.');
  await refused(subscribeParams(delivery({ mode: 'poll' })), 'Only webhook delivery is supported.');
  assert.equal(state.posts.length, posts);

  // The four failed tries above used 4 of the 10 subscribe calls of this hour; a new hour starts.
  state.time += 3_600_000;
  // Five subscriptions for one account; a sixth new one is refused, a refresh of one of the five is fine.
  for (let index = 0; index < 5; index += 1) {
    assert.ok((await rpc('events/subscribe', subscribeParams(delivery({ url: `${CALLBACK}-${index}` })))).result);
  }
  await refused(subscribeParams(delivery({ url: `${CALLBACK}-5` })), 'Too many subscriptions for this account.');
  assert.ok((await rpc('events/subscribe', subscribeParams(delivery({ url: `${CALLBACK}-2` })))).result);
  assert.ok((await rpc('events/subscribe', subscribeParams(delivery({ url: `${CALLBACK}-5` })), { label: 'default' })).result);
  assert.equal(Object.keys((await store()).subscriptions).length, 6);
  // A subscription whose time is over does not count.
  state.time += 7 * DAY_MS + 1;
  assert.ok((await rpc('events/subscribe', subscribeParams(delivery({ url: `${CALLBACK}-6` })))).result);
  assert.equal(Object.keys((await store()).subscriptions).length, 1);
});

test('a new inbox message sends one signed event to each subscription, coalesced to one round in 60 s', async (t) => {
  const { state, start, events, store, inboxDir, subscribeParams, fire } = await eventsFixture(t);
  // A message that waits before the subscription does not fire.
  await queueInboxMessage(inboxDir, 'work', { from: 'Old session', text: 'old' }, state.time);
  const { server, rpc } = await start();
  const first = (await rpc('events/subscribe', subscribeParams())).result.id;
  const second = (await rpc('events/subscribe', subscribeParams({ delivery: { mode: 'webhook', url: `${CALLBACK}-2`, secret: SECRET } }))).result.id;
  assert.deepEqual((await store()).notified, { work: 1 });
  server.connectorEvents.poke('work');
  await delay(50);
  assert.equal(events().length, 0);

  // message_account queues and pokes.
  state.time += 1000;
  const sent = await rpc('tools/call', { name: 'message_account', arguments: { account: 'work', text: 'Please look at the plan.' } }, { label: 'default' });
  assert.equal(sent.result.isError, false);
  await until(() => events().length === 2);
  for (const [request, id] of [[events().find((item) => item.url === CALLBACK), first], [events().find((item) => item.url !== CALLBACK), second]]) {
    const { eventId, name, timestamp, data, cursor } = request.body;
    assert.deepEqual(Object.keys(request.body), ['eventId', 'name', 'timestamp', 'data', 'cursor']);
    assert.match(eventId, /^evt_[a-f0-9]{32}$/);
    assert.deepEqual([name, timestamp, data, cursor], ['inbox.message', new Date(state.time).toISOString(), { from: 'default (Claude Duet account)', waiting: 2 }, null]);
    assert.equal(request.headers['webhook-id'], eventId);
    assert.equal(request.headers['webhook-timestamp'], String(Math.floor(state.time / 1000)));
    assert.equal(request.headers['webhook-signature'], expectedSignature(SECRET, eventId, request.headers['webhook-timestamp'], request.raw));
    assert.equal(request.headers['X-MCP-Subscription-Id'], id);
    assert.equal(request.headers['content-type'], 'application/json');
    assert.doesNotMatch(request.raw, /Please look/);
  }
  await until(async () => (await store()).notified.work === 2);

  // Two messages inside the 60 s go in one later event.
  state.time += 2000;
  await queueInboxMessage(inboxDir, 'work', { from: 'Session A', text: 'a' }, state.time);
  server.connectorEvents.poke('work');
  await queueInboxMessage(inboxDir, 'work', { from: 'Session B', text: 'b' }, state.time);
  server.connectorEvents.poke('work');
  await delay(50);
  assert.equal(events().length, 2);
  const waits = state.timers.pending.filter((handle) => handle.ms === 58_000);
  assert.equal(waits.length, 1);
  state.time += 58_000;
  fire(waits[0]);
  await until(() => events().length === 4);
  assert.deepEqual(events().slice(2).map((request) => request.body.data), [{ from: 'Session B', waiting: 4 }, { from: 'Session B', waiting: 4 }]);
  await until(async () => (await store()).notified.work === 4);

  // A new connector on the same store (a restart) sends nothing again.
  state.time += 120_000;
  const restarted = await start();
  await restarted.server.connectorEvents.start();
  t.after(() => restarted.server.connectorEvents.stop());
  await delay(100);
  assert.equal(events().length, 4);

  // A message from another process (asb connector send): the folder watch sees it.
  await queueInboxMessage(inboxDir, 'work', { from: 'CLI', text: 'from the CLI' }, state.time);
  await until(() => events().length === 6);
  assert.deepEqual(events()[4].body.data, { from: 'CLI', waiting: 5 });
  // The scan each 60 s is the fallback.
  assert.ok(state.timers.pending.some((handle) => handle.ms === 60_000));

  // No log line holds a secret or the callback path.
  const logs = state.logs.join('\n');
  assert.doesNotMatch(logs, /whsec_|cb-path|webhook\/|CCCCCCCCCC|AAAAAAAAAA/);
  assert.match(logs, new RegExp(`events work delivered ${first} HTTP 200`));
});

test('delivery drops on 410, stops on 413, and retries other failures with the same event id', async (t) => {
  const { state, start, events, store, inboxDir, subscribeParams, fire } = await eventsFixture(t);
  const { server, rpc } = await start();
  const id = (await rpc('events/subscribe', subscribeParams())).result.id;
  const message = async (from) => {
    state.time += 61_000;
    await queueInboxMessage(inboxDir, 'work', { from, text: 'x' }, state.time);
    server.connectorEvents.poke('work');
  };
  const retry = (ms) => until(() => state.timers.pending.find((handle) => handle.ms === ms));

  // 500, then a timeout, then 200: three tries of one event.
  state.replies.push({ status: 500, body: '' }, Object.assign(new Error('late'), { code: 'timeout' }));
  await message('One');
  await until(() => events().length === 1);
  const wait1 = await retry(5000);
  state.time += 5000;
  fire(wait1);
  await until(() => events().length === 2);
  const wait2 = await retry(30_000);
  state.time += 30_000;
  fire(wait2);
  await until(() => events().length === 3);
  const tries = events();
  assert.equal(new Set(tries.map((request) => request.body.eventId)).size, 1);
  assert.equal(new Set(tries.map((request) => request.raw)).size, 1);
  assert.equal(new Set(tries.map((request) => request.headers['webhook-signature'])).size, 3);
  for (const request of tries) {
    assert.equal(request.headers['webhook-signature'], expectedSignature(SECRET, request.body.eventId, request.headers['webhook-timestamp'], request.raw));
  }
  await until(() => state.logs.includes(`events work delivered ${id} HTTP 200`));

  // Three failures: give up, and the next message is a new event.
  state.replies.push({ status: 502, body: '' }, { status: 502, body: '' }, { status: 502, body: '' });
  await message('Two');
  await until(() => events().length === 4);
  fire(await retry(5000));
  await until(() => events().length === 5);
  fire(await retry(30_000));
  await until(() => state.logs.includes(`events work delivery failed ${id} HTTP 502`));
  assert.equal(events().length, 6);

  // 413: no retry.
  state.replies.push({ status: 413, body: '' });
  await message('Three');
  await until(() => state.logs.includes(`events work delivery failed ${id} HTTP 413`));
  await delay(50);
  assert.equal(events().length, 7);
  assert.equal(state.timers.pending.filter((handle) => handle.ms === 5000).length, 0);
  assert.equal(Object.keys((await store()).subscriptions).length, 1);

  // 410: the subscription goes, and no more events go to it.
  state.replies.push({ status: 410, body: '' });
  await message('Four');
  await until(async () => Object.keys((await store()).subscriptions).length === 0);
  await message('Five');
  await delay(50);
  assert.equal(events().length, 8);
});

test('a rotate, a removed device, an unsubscribe, and forgetConnectorEvents end subscriptions', async (t) => {
  const { state, start, events, store, config, eventsFile, inboxDir, subscribeParams } = await eventsFixture(t);
  const { server, rpc } = await start();
  const message = async (label) => {
    state.time += 61_000;
    await queueInboxMessage(inboxDir, label, { from: 'S', text: 'x' }, state.time);
    server.connectorEvents.poke(label);
    await delay(50);
  };
  await rpc('events/subscribe', subscribeParams());
  await rpc('events/subscribe', subscribeParams(), { label: 'default' });

  // A device that the owner removed (HTTP 401) loses its subscriptions; no answer skips the round and keeps the mark.
  state.device = 503;
  await message('default');
  assert.equal(events().length, 0);
  assert.equal((await store()).notified.default, 0);
  state.device = 401;
  await message('default');
  await until(async () => !Object.values((await store()).subscriptions).some((subscription) => subscription.label === 'default'));
  assert.equal(events().length, 0);
  state.device = 200;

  // A rotate (a new URL secret) ends the subscription.
  config.connectors.work = { ...config.connectors.work, secret: 'R'.repeat(43) };
  await message('work');
  assert.equal(events().length, 0);
  assert.deepEqual((await store()).subscriptions, {});

  // unsubscribe removes; a second unsubscribe answers {} too.
  const id = (await rpc('events/subscribe', subscribeParams())).result.id;
  assert.equal(Object.keys((await store()).subscriptions).length, 1);
  const unsubscribe = { name: 'inbox.message', arguments: {}, delivery: { mode: 'webhook', url: CALLBACK } };
  assert.deepEqual((await rpc('events/unsubscribe', unsubscribe)).result, {});
  assert.deepEqual((await store()).subscriptions, {});
  assert.deepEqual((await rpc('events/unsubscribe', unsubscribe)).result, {});
  assert.equal(state.logs.filter((line) => line === `events work unsubscribe ${id}`).length, 1);

  // unpair uses forgetConnectorEvents: the label's subscriptions and mark go.
  await rpc('events/subscribe', subscribeParams());
  await rpc('events/subscribe', subscribeParams(), { label: 'default' });
  await forgetConnectorEvents(eventsFile, ['work']);
  const left = await store();
  assert.deepEqual([Object.values(left.subscriptions).map((subscription) => subscription.label), Object.keys(left.notified)], [['default'], ['default']]);
  assert.equal((await stat(eventsFile)).mode & 0o777, 0o600);
  assert.doesNotMatch(state.logs.join('\n'), /whsec_|cb-path/);
});

test('subscribe calls are limited to 10 an hour for each label, refused before the verification POST', async (t) => {
  const { state, start, subscribeParams } = await eventsFixture(t);
  const { rpc } = await start();
  for (let call = 0; call < 10; call += 1) assert.ok((await rpc('events/subscribe', subscribeParams())).result.id);
  assert.equal(state.posts.length, 10);
  const refused = await rpc('events/subscribe', subscribeParams());
  assert.deepEqual([refused.error.code, refused.error.message], [-32602, 'Too many subscribe calls for this account. Try again later.']);
  assert.equal(state.posts.length, 10);
  // Another label has its own limit, and the hour ends.
  assert.ok((await rpc('events/subscribe', subscribeParams(), { label: 'default' })).result.id);
  state.time += 3_600_000;
  assert.ok((await rpc('events/subscribe', subscribeParams())).result.id);
});

test('a stored callback that is no longer allowed gets no POST and is deleted', async (t) => {
  const { state, start, events, store, eventsFile, inboxDir, subscribeParams } = await eventsFixture(t);
  const { server, rpc } = await start();
  const id = (await rpc('events/subscribe', subscribeParams())).result.id;
  const changed = await store();
  changed.subscriptions[id].url = 'https://evil.example/x';
  await writeFile(eventsFile, JSON.stringify(changed));
  await queueInboxMessage(inboxDir, 'work', { from: 'Session', text: 'new' }, state.time);
  server.connectorEvents.poke('work');
  await until(async () => !Object.hasOwn((await store()).subscriptions, id));
  await delay(50);
  assert.equal(events().length, 0);
  assert.ok(state.posts.every((request) => request.url.startsWith('https://connectors.api.openai.com/')));
});

test('connectorEventsPath is in the ASB state folder', () => {
  assert.equal(connectorEventsPath({ XDG_STATE_HOME: '/tmp/state' }, 'linux'), '/tmp/state/asb/connector-events.json');
});
