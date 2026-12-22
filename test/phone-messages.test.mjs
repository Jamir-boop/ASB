// The P2 message path: the loopback and gateway routes run the contract replies in order and send one `/deliver-bound` frame, the
// rows carry `canMessage`/`messageReason` only while the message switch is ready (one registry read per scan), the relay starts
// with no member while a phone path is ready, and the chat marks a phone turn. Made-up data only.
import test from 'node:test';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { mcodeBridgeId } from '../src/mcode-live.mjs';
import { AppSourceRegistry } from '../src/app-sources.mjs';
import { createPhoneGateway } from '../src/phone-gateway.mjs';
import { createSwitchboardServer, loadSwitchboardDashboard, QUESTION_TEXT } from '../src/switchboard.mjs';
import { AGY_NO_FORM, AGY_QUESTION_OPEN } from '../src/antigravity-data.mjs';
import { createRelaySupervisor } from '../src/machine-relay.mjs';
import { parseClaudeChat } from '../src/claude-chat.mjs';
import { freePort, phoneSessionId } from './helpers.mjs';

const TOKEN = 'c'.repeat(64);
const MACHINE = '0123456789abcdef';
const SCOPE = 'ab'.repeat(16);
const CLI = '11111111-1111-4111-8111-111111111111';
const LOCAL = `local_${CLI}`;
const MSG = '22222222-2222-4222-8222-222222222222';

// The engine-side identity of a phone: the same shape that the message route builds.
// The rules that relay.js `deliverBound` checks before its write: the first frame's ID is the binding's ID, the binding is not
// expired, and its bound fields are a live record's. A refusal is `not-sent` with the code that the route maps.
function deliverBoundRefusal(binding, message, nowMs = Date.now()) {
  if (!binding || !message || binding.msgId !== message.msgId) return 'target-changed';
  if (!Number.isInteger(binding.pid) || binding.pid <= 0 || typeof binding.procStart !== 'string' || !binding.procStart
    || typeof binding.messagingSocketPath !== 'string' || !binding.messagingSocketPath) return 'target-changed';
  if (!Number.isInteger(binding.expiresAtMs) || nowMs >= binding.expiresAtMs) return 'binding-expired';
  return null;
}

// One made-up engine with a Desktop row: the binder proves a live inbox, and the relay records each `/deliver-bound` frame.
async function fixture(t, options = {}) {
  const homeDir = await mkdtemp(path.join(os.tmpdir(), 'asb-phone-msg-'));
  t.after(() => rm(homeDir, { recursive: true, force: true }));
  // The source registry root that the inbox read resolves (the injected reader gives the records).
  await mkdir(path.join(homeDir, '.claude', 'sessions'), { recursive: true });
  const registry = new AppSourceRegistry({ homeDir, env: {}, platform: 'linux', discoverPersonal: false });
  const desktop = (index) => ({ id: `local:${index}`, externalId: `local_${'0'.repeat(7)}${index}-0000-4000-8000-${String(index).padStart(12, '0')}`,
    provider: 'claude-desktop-code', providerLabel: 'Claude Desktop Code', surface: 'app', state: 'idle', title: `Synthetic ${index}`,
    sourceId: 'claude-desktop-code', sourceName: 'claude-desktop-code', updatedAtMs: 1_000 + index });
  const rows = options.rows ?? [desktop(1), desktop(2)];
  const state = { relay: options.relay !== false, bind: options.bind !== false, outcome: 'submitted', reason: undefined, slowMs: 0,
    message: options.message !== false, sendText: true };
  const frames = [];
  const bindings = [];
  const { sendReceipt } = createRelaySupervisor({ group: { self: () => ({ machineId: MACHINE }), peerStates: () => [] } });
  const machineRelay = {
    sendReceipt,
    running: () => state.relay,
    deliverBoundPhone: async (binding, sender, message, phoneInput) => {
      // One turn of the loop between the bind and the write, so a second POST can reach the in-flight check in between.
      await new Promise((resolve) => setImmediate(resolve));
      if (state.slowMs) await new Promise((resolve) => setTimeout(resolve, state.slowMs));
      const refusal = deliverBoundRefusal(binding, message);
      if (refusal) return { outcome: 'not-sent', reason: refusal };
      if (state.refusalStatus) throw Object.assign(new Error('Relay refused the request.'), { status: state.refusalStatus });
      if (state.outcome !== 'not-sent') frames.push({ binding, sender, message, phoneInput });
      return state.outcome === 'not-sent' ? { outcome: 'not-sent', reason: state.reason } : { outcome: state.outcome };
    },
  };
  const inboxIds = options.inboxIds ?? [rows[0]?.externalId].filter(Boolean);
  const liveInboxRead = async () => {
    if (options.inboxRecords) return options.inboxRecords;
    return inboxIds.map((hostSessionId) => ({ entrypoint: 'claude-desktop', hostSessionId, messagingSocketPath: `/synthetic/${hostSessionId}.sock` }));
  };
  const singleton = { generatedAtMs: Date.now(), providers: [], threads: rows };
  const server = createSwitchboardServer({ platform: options.platform ?? 'linux', sourceToken: TOKEN, pendingStatePath: false, palettePath: '', dashboardWatchPaths: [],
    sourceRegistry: registry, machineIdentity: () => ({ machineId: MACHINE, machineName: 'synthetic-pc' }), referenceScopes: () => () => SCOPE,
    machineRelay, messageReady: () => state.message, readClaudeRegistryFolder: liveInboxRead,
    ...(options.phoneGateway ? { phoneGateway: options.phoneGateway } : {}),
    ...(options.now ? { now: options.now } : {}), sendTextReady: () => state.sendText,
    onMessage: (on) => { state.message = on; },
    bindMemberTarget: async (request) => {
      bindings.push(request);
      if (options.beforeBind) await options.beforeBind();
      if (!state.bind) return { ok: false, code: options.bindCode ?? 'not-live' };
      return { apiVersion: 1, ok: true, pid: process.pid, binding: { registryHome: '/synthetic/sessions',
        runtimeSessionId: '22222222-2222-4222-8222-222222222222', pid: 4242, procStart: '100', messagingSocketPath: '/tmp/synthetic.sock',
        msgId: request?.msgId ?? MSG, hostSessionId: LOCAL, expiresAtMs: Date.now() + 10_000 } };
    },
    loadDashboard: async (loadOptions) => {
      const loaded = await loadSwitchboardDashboard({ ...loadOptions, loadCodex: async () => ({ threads: [] }), loadOpenCode: async () => ({ threads: [] }) });
      // `options.reuse`: the same row objects at every scan, as a reused cache row or a member export gives them.
      if (options.reuse) { singleton.threads = rows; return singleton; }
      Object.defineProperty(loaded, 'threads', { value: rows.map((row) => ({ ...row })), configurable: true });
      return loaded;
    } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const rowsOf = async (query = '') => JSON.parse(await (await fetch(`${base}/api/dashboard${query}`)).text()).threads;
  const row = async (index = 0) => (await rowsOf()).find((item) => item.id === rows[index].id);
  const send = async (body, headers = {}, index = 0) => fetch(`${base}/api/threads/${encodeURIComponent(rows[index].id)}/message`, {
    method: 'POST', headers: { origin: base, 'content-type': 'application/json', ...headers }, body: JSON.stringify(body) });
  return { server, base, rows, rowsOf, row, send, frames, bindings, state, homeDir };
}

const newMessage = (overrides = {}) => ({ messageId: 'a'.repeat(32), text: 'Hello from the phone.', ...overrides });

test('the rows carry canMessage and messageReason only while the message switch is ready', async (t) => {
  const f = await fixture(t);
  // Off (the default): neither field, so an old app shows no composer.
  const off = await fixture(t, { message: false });
  assert.equal((await off.row()).canMessage, undefined);
  assert.equal((await off.row()).messageReason, undefined);
  // On: a local Desktop row with a live inbox and a running relay can message.
  const row = await f.row();
  assert.deepEqual([row.canMessage, row.messageReason], [true, undefined]);
  // A row with no live inbox: not-live.
  assert.deepEqual(await (await fixture(t, { inboxIds: [] })).row().then((value) => [value.canMessage, value.messageReason]), [false, 'not-live']);
  // No relay: relay.
  assert.deepEqual(await (await fixture(t, { relay: false })).row().then((value) => [value.canMessage, value.messageReason]), [false, 'relay']);
  // Other providers, a CLI row, and a member row: unsupported.
  const mixed = await fixture(t, { rows: [
    // A local Codex row with no rollout: archiving aside, it has no reader. Contract H3 gives a codex row with a resolvable
    // rollout `not-live` here (the case of its own test).
    { id: 'codex:1', externalId: MSG, provider: 'codex', providerLabel: 'Codex', surface: 'app', state: 'idle', title: 'Codex', updatedAtMs: 2_000, archived: true },
    { id: 'cli:1', externalId: CLI, provider: 'claude-desktop-code', providerLabel: 'Claude Code CLI', surface: 'cli', state: 'idle', title: 'CLI', updatedAtMs: 1_500 },
    { id: 'local:no-surface', externalId: 'local_00000000-0000-4000-8000-000000000005', provider: 'claude-desktop-code', providerLabel: 'Claude Desktop Code',
      state: 'idle', title: 'No surface', updatedAtMs: 1_400 },
    { id: `m:${MACHINE}:local:9`, externalId: 'local_00000000-0000-4000-8000-000000000009', provider: 'claude-desktop-code', providerLabel: 'Claude Desktop Code',
      surface: 'app', state: 'idle', title: 'Member', machineId: 'ffffffffffffffff', remote: true, updatedAtMs: 1_000 }] });
  const reasons = Object.fromEntries((await mixed.rowsOf()).map((item) => [item.id, [item.canMessage, item.messageReason]]));
  assert.deepEqual(reasons, { 'codex:1': [false, 'unsupported'], 'cli:1': [false, 'unsupported'], 'local:no-surface': [false, 'unsupported'],
    [`m:${MACHINE}:local:9`]: [false, 'unsupported'] });
});

test('an agy row can message while its Bridge receiver is live, and the route checks the native prompt size', async (t) => {
  const agyId = '33333333-3333-4333-8333-333333333333';
  const agyRow = { id: `agy:${agyId}`, externalId: agyId, provider: 'antigravity', providerLabel: 'Antigravity CLI', surface: 'cli',
    state: 'idle', title: 'Made-up agy session', updatedAtMs: 1_200 };
  // The agy Bridge record keys by the conversation ID, the row's externalId; it is in the same Claude registry.
  const withInbox = await fixture(t, { rows: [agyRow], inboxIds: [agyId],
    inboxRecords: [{ entrypoint: 'agy-asb-bridge', sessionId: agyId, messagingSocketPath: '/synthetic/agy.sock' }] });
  const row = await withInbox.row();
  assert.deepEqual([row.canMessage, row.messageReason, row.canAttach], [true, undefined, true]);
  // No live record: not-live. A kitty-less session (no kitty socket in the row) still takes a message at Stop, so canMessage is true.
  const noInbox = await fixture(t, { rows: [agyRow], inboxIds: [] });
  assert.deepEqual(await noInbox.row().then((value) => [value.canMessage, value.messageReason]), [false, 'not-live']);
  const busy = await fixture(t, { rows: [agyRow], inboxIds: [agyId], relay: false,
    inboxRecords: [{ entrypoint: 'agy-asb-bridge', sessionId: agyId, messagingSocketPath: '/synthetic/agy.sock' }] });
  assert.deepEqual(await busy.row().then((value) => [value.canMessage, value.messageReason]), [false, 'relay']);
  // A subagent agy row and an archived one: unsupported.
  const other = await fixture(t, { rows: [
    { ...agyRow, id: `agy:${agyId}2`, externalId: agyId, isSubagent: true },
    { ...agyRow, id: `agy:${agyId}3`, archived: true }], inboxIds: [agyId],
    inboxRecords: [{ entrypoint: 'agy-asb-bridge', sessionId: agyId, messagingSocketPath: '/synthetic/agy.sock' }] });
  assert.deepEqual((await other.rowsOf()).every((item) => item.canMessage === false && item.messageReason === 'unsupported'), true);
  // The route takes the row and sends one frame with the plain prompt; the outcome is `unknown` (a Bridge write is not proven).
  const reply = await withInbox.send(newMessage());
  assert.deepEqual([reply.status, await reply.json()], [200, { sent: true }]);
  assert.equal(withInbox.frames.length, 1);
  assert.equal(withInbox.frames[0].message.text, 'Hello from the phone.');
  // The prompt can have up to 4,000 code points and 60 lines (the agy transport limit).
  const maxPoints = await withInbox.send(newMessage({ messageId: 'b'.repeat(32), text: '🪁'.repeat(4000) }));
  assert.equal(maxPoints.status, 200);
  const maxLines = await withInbox.send(newMessage({ messageId: 'd'.repeat(32), text: Array(60).fill('x').join('\n') }));
  assert.equal(maxLines.status, 200);
  for (const text of ['🪁'.repeat(4001), Array(61).fill('x').join('\n')]) {
    const tooLong = await withInbox.send(newMessage({ messageId: 'c'.repeat(32), text }));
    assert.deepEqual([tooLong.status, await tooLong.json()], [413, { error: 'The message is too long.' }]);
  }
});

test('a local agy row with an open question refuses a phone message before any mark, rate count, bind, or relay call', async (t) => {
  const agyId = '44444444-4444-4444-8444-444444444444';
  const base = { id: `agy:${agyId}`, externalId: agyId, provider: 'antigravity', providerLabel: 'Antigravity CLI', surface: 'cli',
    state: 'waiting', title: 'Made-up agy session', updatedAtMs: 1_200 };
  const rows = [{ ...base, questionPending: true }, { ...base, id: `agy:${agyId}b`, questionPending: true, questionUnavailable: AGY_NO_FORM },
    { ...base, id: `agy:${agyId}c`, state: 'idle' }];
  const f = await fixture(t, { rows, inboxIds: [agyId],
    inboxRecords: [{ entrypoint: 'agy-asb-bridge', sessionId: agyId, messagingSocketPath: '/synthetic/agy.sock' }] });
  // 21 refusals: more than the 20-a-minute device limit, so a counted refusal would block the send after them.
  for (let n = 0; n < 21; n += 1) {
    const messageId = n.toString(16).padStart(32, '0');
    const open = await f.send(newMessage({ messageId }), {}, 0);
    assert.deepEqual([open.status, await open.json()], [409, { error: AGY_QUESTION_OPEN }]);
    const noForm = await f.send(newMessage({ messageId }), {}, 1);
    assert.deepEqual([noForm.status, await noForm.json()], [409, { error: AGY_NO_FORM }]);
  }
  assert.deepEqual([f.bindings.length, f.frames.length], [0, 0]);
  // A repeated message ID on the same row gets the same refusal, not a stored or in-flight reply.
  const again = await f.send(newMessage({ messageId: '0'.repeat(32) }), {}, 0);
  assert.deepEqual([again.status, await again.json()], [409, { error: AGY_QUESTION_OPEN }]);
  // No in-flight or sent mark: the same message ID goes to a row without a question, which sends as before.
  const sent = await f.send(newMessage({ messageId: '0'.repeat(32) }), {}, 2);
  assert.deepEqual([sent.status, await sent.json()], [200, { sent: true }]);
  assert.deepEqual([f.bindings.length, f.frames.length], [1, 1]);
});

test('local agy drops use exact Phone message IDs, change the text dashboard ETag, and expire', async (t) => {
  const agyId = randomUUID();
  const row = { id: `agy:${agyId}`, externalId: agyId, provider: 'antigravity', surface: 'cli',
    state: 'idle', title: 'Synthetic agy', updatedAtMs: 1_200 };
  let at = Date.now();
  const f = await fixture(t, { rows: [row], now: () => at, inboxRecords: [{ entrypoint: 'agy-asb-bridge', sessionId: agyId }] });
  const dashboard = (tag = '', query = '?text=1') => fetch(`${f.base}/api/dashboard${query}`, { headers: { 'if-none-match': tag } });
  const receipt = (id, status = 'dropped', machineId = MACHINE) => fetch(`${f.base}/api/relay/receipt`, {
    method: 'POST', headers: { origin: f.base, 'content-type': 'application/json', 'x-asb-source-token': TOKEN },
    body: JSON.stringify({ machineId, control: { action: 'peer_message_status', orig_msg_id: id, status, drop_reason: 'expired-in-mailbox' } }),
  });
  const first = await dashboard();
  const firstTag = first.headers.get('etag');
  const [before] = (await first.json()).threads;
  assert.equal(before.undelivered, undefined);
  assert.equal((await fetch(`${f.base}/api/threads/${encodeURIComponent(row.id)}/chat`)).status, 404);

  for (let i = 0; i < 6; i++) {
    const text = `${i} ${'abcdefghij '.repeat(5)}word-that-does-not-fit`;
    assert.equal((await f.send(newMessage({ text, messageId: i.toString().repeat(32) }))).status, 200);
  }
  const verified = f.frames.map(({ message }) => message.msgId);
  assert.equal((await receipt(randomUUID())).status, 200);
  assert.equal((await receipt(verified[0], 'delivered')).status, 200);
  assert.equal((await receipt(verified[0], 'dropped', 'f'.repeat(16))).status, 200);
  assert.equal((await dashboard(firstTag)).status, 304);
  at += 60 * 60_000;
  const oldestDrop = at;
  for (const id of verified) {
    assert.equal((await receipt(id)).status, 200);
    at++;
  }
  assert.equal((await receipt(verified[2])).status, 200, 'a duplicate cannot add another note');
  const changed = await dashboard(firstTag);
  assert.equal(changed.status, 200);
  const noteTag = changed.headers.get('etag');
  assert.notEqual(noteTag, firstTag);
  const [after] = (await changed.json()).threads;
  assert.deepEqual(after.undelivered, [5, 4, 3, 2, 1].map((i) => ({ atMs: oldestDrop + i, reason: 'expired-in-mailbox',
    preview: `${i} ${'abcdefghij '.repeat(5).trimEnd()}...` })));
  assert.deepEqual([after.state, after.pending], [before.state, before.pending]);
  assert.equal((await dashboard(noteTag)).status, 304);
  assert.equal((await f.rowsOf())[0].undelivered, undefined);
  f.state.sendText = false;
  const hidden = await dashboard(noteTag);
  assert.equal(hidden.status, 200);
  assert.equal((await hidden.json()).threads[0].undelivered, undefined);
  f.state.sendText = true;
  assert.equal((await dashboard(noteTag)).status, 304);
  at = oldestDrop + 1 + 24 * 60 * 60_000;
  const expired = await dashboard(noteTag);
  assert.equal(expired.status, 200);
  assert.equal((await expired.json()).threads[0].undelivered.length, 4);
  at += 4;
  const empty = await dashboard(noteTag);
  assert.equal(empty.status, 200);
  assert.equal((await empty.json()).threads[0].undelivered, undefined);
});

test('the message route runs the contract replies in order and sends one frame with the exact text', async (t) => {
  const f = await fixture(t);
  // 404 at the match and after the token check when the switch is off.
  const off = await fixture(t, { message: false });
  const offReply = await off.send(newMessage());
  assert.deepEqual([offReply.status, await offReply.json()], [404, { error: 'Route is not available.' }]);
  assert.equal((await off.rowsOf()).some((item) => 'canMessage' in item), false);
  // 400: a bad shape or a bad text.
  for (const body of [{}, { messageId: 'a'.repeat(32) }, { messageId: 'A'.repeat(32), text: 'x' }, { messageId: 'a'.repeat(31), text: 'x' },
    { messageId: 'a'.repeat(32), text: 'x', extra: 1 }, { messageId: 1, text: 'x' }, { messageId: 'a'.repeat(32), text: '' },
    { messageId: 'a'.repeat(32), text: '   ' }, { messageId: 'a'.repeat(32), text: 'bell\x07' }, { messageId: 'a'.repeat(32), text: 'esc\x1b[31m' },
    { messageId: 'a'.repeat(32), text: 1 }, [], 'null', '{']) {
    const reply = await f.send(body);
    assert.deepEqual([reply.status, await reply.json()], [400, { error: 'Invalid message.' }], JSON.stringify(body));
  }

  // 409 for a row that cannot take a message: a member row and an unknown row.
  const memberReply = await fetch(`${f.base}/api/threads/${encodeURIComponent(`m:${MACHINE}:x`)}/message`, { method: 'POST',
    headers: { origin: f.base, 'content-type': 'application/json' }, body: JSON.stringify(newMessage({ messageId: 'b'.repeat(32) })) });
  assert.deepEqual([memberReply.status, await memberReply.json()], [409, { error: 'This session cannot get messages from the phone.' }]);
  assert.equal((await f.send(newMessage({ messageId: 'b'.repeat(32) }), {}, 1)).status, 200);
  f.frames.length = 0;
  // 200: one frame, the exact text, the loopback device, and the Phone sender.
  const sent = await f.send(newMessage());
  assert.deepEqual([sent.status, await sent.json()], [200, { sent: true }]);
  assert.equal(f.frames.length, 1);
  const [frame] = f.frames;
  assert.deepEqual(frame.sender, { machineId: MACHINE, sessionId: phoneSessionId('loopback'), name: 'user', mode: 'unknown', agent: 'phone' });
  assert.deepEqual(frame.message.hopChain, []);
  assert.equal(frame.message.text, 'Hello from the phone.');
  assert.equal(frame.phoneInput, 'Hello from the phone.');
  // CRLF and bare CR become LF. Tabs stay.
  const multi = await f.send(newMessage({ messageId: 'c'.repeat(32), text: 'line one\r\nline\ttwo\rline three' }));
  assert.equal(multi.status, 200);
  assert.equal(f.frames[1].phoneInput, 'line one\nline\ttwo\nline three');
});

test('the message route accepts 12,000 code points after trim and rejects 12,001', async (t) => {
  const f = await fixture(t);
  const max = '🪁'.repeat(12_000);
  const tooLong = await f.send(newMessage({ text: `  ${max}🪁  ` }));
  assert.deepEqual([tooLong.status, await tooLong.json()], [413, { error: 'The message is too long.' }]);
  assert.equal((await f.send(newMessage({ text: `  ${max}  ` }))).status, 200);
  assert.equal(f.frames[0].phoneInput, max);
});

test('the stored 200 for a repeated messageId sends no second frame, and two concurrent POSTs give one relay call', async (t) => {
  const f = await fixture(t);
  f.state.slowMs = 50;
  const message = newMessage();
  const first = await f.send(message);
  assert.deepEqual([first.status, await first.json()], [200, { sent: true }]);
  assert.equal(f.frames.length, 1);
  // The repeated ID gives the stored reply, with one relay call in total.
  const again = await f.send(message);
  assert.deepEqual([again.status, await again.json()], [200, { sent: true }]);
  assert.equal(f.frames.length, 1);
  // Two concurrent POSTs with one ID: one 200, one "being sent", and one frame.
  const id = 'd'.repeat(32);
  const [one, two] = await Promise.all([f.send(newMessage({ messageId: id })), f.send(newMessage({ messageId: id }))]);
  assert.deepEqual([one.status, two.status].sort(), [200, 409]);
  const refused = one.status === 409 ? one : two;
  assert.deepEqual(await refused.json(), { error: 'This message is being sent.' });
  assert.equal(f.frames.length, 2);
  // The same ID on another row is a new send (the once list is keyed by thread ID and messageId).
  const other = await f.send(message, {}, 1);
  assert.deepEqual([other.status, await other.json()], [200, { sent: true }]);
  assert.equal(f.frames.length, 3);
});

test('each device can send 20 messages in a sliding 60 s window', async (t) => {
  let clock = 100_000;
  const f = await fixture(t, { now: () => clock });
  const first = newMessage();
  assert.equal((await f.send(first)).status, 200);
  clock += 1_000;
  for (let index = 0; index < 19; index += 1) {
    assert.equal((await f.send(newMessage({ messageId: index.toString(16).padStart(32, '0') }))).status, 200);
  }
  const pending = newMessage({ messageId: 'f'.repeat(32) });
  const over = await f.send(pending);
  assert.deepEqual([over.status, await over.json()], [429, { error: 'Too many messages. Try again in a minute.' }]);
  // A retry of an accepted ID returns its stored reply even at the limit.
  assert.equal((await f.send(first)).status, 200);
  assert.equal(f.frames.length, 20);
  const other = await f.send(newMessage({ messageId: 'e'.repeat(32) }), { 'x-asb-phone-device-id': 'a'.repeat(12), 'x-asb-phone-device-name': 'Pixel' });
  assert.equal(other.status, 200);
  clock = 159_999;
  assert.equal((await f.send(pending)).status, 429);
  clock = 160_000;
  assert.equal((await f.send(pending)).status, 200);
  assert.equal((await f.send(newMessage({ messageId: 'b'.repeat(32) }))).status, 429);
  assert.equal(f.frames.length, 22);
});

test('messages from two busy phones can retry for 10 minutes', async (t) => {
  const start = 100_000;
  let clock = start;
  const f = await fixture(t, { now: () => clock });
  const phones = ['a', 'b'].map((id) => ({ 'x-asb-phone-device-id': id.repeat(12) }));
  let index = 0;
  for (let minute = 0; minute <= 6; minute += 1) {
    clock = start + minute * 60_000;
    const count = minute === 6 ? 10 : 20;
    for (const phone of phones) {
      for (let sent = 0; sent < count; sent += 1) {
        const message = newMessage({ messageId: index.toString(16).padStart(32, '0') });
        assert.equal((await f.send(message, phone)).status, 200);
        index += 1;
      }
    }
  }
  assert.equal(f.frames.length, 260);

  const first = newMessage({ messageId: '0'.repeat(32) });
  clock = start + 10 * 60_000 - 1;
  const duplicate = await f.send(first, phones[0]);
  assert.deepEqual([duplicate.status, await duplicate.json()], [200, { sent: true }]);
  assert.equal(f.frames.length, 260);

  clock += 1;
  assert.equal((await f.send(first, phones[0])).status, 200);
  assert.equal(f.frames.length, 261);
});

test('concurrent binds can use only the remaining device slot', { timeout: 10_000 }, async (t) => {
  const bothBinding = Promise.withResolvers();
  const finishBinding = Promise.withResolvers();
  let binding = 0;
  const f = await fixture(t, { now: () => 100_000, beforeBind: async () => {
    binding += 1;
    if (binding === 21) bothBinding.resolve();
    if (binding >= 20) await finishBinding.promise;
  } });
  for (let index = 0; index < 19; index += 1) {
    assert.equal((await f.send(newMessage({ messageId: index.toString(16).padStart(32, '0') }))).status, 200);
  }
  const first = f.send(newMessage({ messageId: 'a'.repeat(32) }));
  const second = f.send(newMessage({ messageId: 'b'.repeat(32) }));
  await bothBinding.promise;
  finishBinding.resolve();
  const replies = await Promise.all([first, second]);
  assert.deepEqual(replies.map((reply) => reply.status).sort(), [200, 429]);
  assert.deepEqual(await replies.find((reply) => reply.status === 429).json(), { error: 'Too many messages. Try again in a minute.' });
  assert.equal(f.frames.length, 20);
});

test('the 409 replies for no live inbox and no relay, and the not-sent mappings', async (t) => {
  const message = newMessage({ messageId: '1'.repeat(32) });
  const offline = await fixture(t, { bind: false });
  assert.deepEqual([(await offline.send(message)).status, offline.frames.length], [409, 0]);
  assert.deepEqual(await (await offline.send(message)).json(), { error: 'Open the session on the PC to send a message.' });
  const ambiguous = await fixture(t, { bind: false, bindCode: 'ambiguous-source' });
  const refused = await ambiguous.send(message);
  assert.deepEqual([refused.status, await refused.json(), ambiguous.frames.length], [409,
    { error: 'Two session lists on this PC name this session. ASB cannot tell which one gets the message.' }, 0]);
  const relayOff = await fixture(t, { relay: false });
  assert.deepEqual(await (await relayOff.send(message)).json(), { error: 'Cannot send now: the ASB message relay is not running on the PC.' });
  for (const [reason, status, error] of [['target-unavailable', 409, 'Open the session on the PC to send a message.'],
    ['native-unavailable', 409, 'This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.'],
    ['target-changed', 409, 'Open the session on the PC to send a message.'], ['rate-limited', 429, 'Too many messages. Try again in a minute.'],
    ['binding-expired', 409, 'Cannot send now. Try again on the PC.'], ['relay-unavailable', 409, 'Cannot send now: the ASB message relay is not running on the PC.']]) {
    const stopped = await fixture(t);
    stopped.state.outcome = 'not-sent';
    stopped.state.reason = reason;
    const reply = await stopped.send(message);
    assert.deepEqual([reply.status, (await reply.json()).error], [status, error], reason);
    // The mark goes on not-sent: a retry reaches the relay again.
    stopped.state.outcome = 'submitted';
    assert.equal((await stopped.send(message)).status, 200);
    assert.equal(stopped.frames.length, 1);
  }
  // An unknown outcome: 200, and the ID stays, so a retry gives the stored 200 with one frame.
  const unknown = await fixture(t);
  unknown.state.outcome = 'unknown';
  const first = await unknown.send(message);
  assert.deepEqual([first.status, await first.json()], [200, { sent: true }]);
  assert.deepEqual([(await unknown.send(message)).status, unknown.frames.length], [200, 1]);
});

test('a known not-sent or relay refusal refunds the device slot', async (t) => {
  const f = await fixture(t, { platform: 'win32', now: () => 100_000 });
  for (let i = 0; i < 19; i += 1) {
    assert.equal((await f.send(newMessage({ messageId: i.toString(16).padStart(32, '0') }))).status, 200);
  }
  f.state.outcome = 'not-sent';
  f.state.reason = 'native-unavailable';
  const unavailable = await f.send(newMessage());
  assert.deepEqual([unavailable.status, await unavailable.json()], [409, { error: 'This session cannot take typing from the phone. Send it on the PC.' }]);
  f.state.outcome = 'submitted';
  for (const status of [400, 401, 404]) {
    f.state.refusalStatus = status;
    const refused = await f.send(newMessage());
    assert.deepEqual([refused.status, await refused.json()], [409, { error: 'Cannot send now: the ASB message relay is not running on the PC.' }]);
  }
  f.state.refusalStatus = undefined;
  assert.equal((await f.send(newMessage())).status, 200);
  assert.equal((await f.send(newMessage({ messageId: 'b'.repeat(32) }))).status, 429);
  assert.equal(f.frames.length, 20);
});

test('the frame checks a mismatched binding ID as target-changed, as relay.js does', async (t) => {
  // The fake relay makes the real check: two IDs would fail here, so the binding and the message must carry one ID.
  const f = await fixture(t);
  assert.equal((await f.send(newMessage())).status, 200);
  const { binding, message } = f.frames[0];
  assert.equal(binding.msgId, message.msgId);
  const live = f.bindings.filter((request) => request.msgId === binding.msgId);
  assert.equal(live.length, 1);
});

test('the gateway proxies messages without text sharing and replaces both device headers', async (t) => {
  const upstream = [];
  const local = http.createServer(async (request, response) => {
    for await (const chunk of request) void chunk;
    upstream.push({ url: request.url, headers: request.headers });
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end('{"sent":true}');
  });
  await new Promise((resolve) => local.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => local.close(resolve)));
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-phone-msg-gateway-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  let messageReady = false;
  const gateway = createPhoneGateway({ localPort: local.address().port, asbVersion: 'test', settingsPath: path.join(home, 'phone.json'),
    tlsDir: path.join(home, 'tls'), listAddresses: () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }], hostName: 'synthetic-pc' });
  await gateway.start();
  const port = await freePort();
  messageReady = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: false, message: true });
  assert.equal(gateway.messageReady(), true, messageReady.error);
  t.after(() => gateway.stop());
  const info = await gateway.createPairing();
  const code = new URL(info.uri).searchParams.get('c');
  const call = (route, options) => new Promise((resolve, reject) => {
    const client = https.request({ host: '127.0.0.1', port, path: route, rejectUnauthorized: false, agent: false, ...options }, (response) => {
      const chunks = [];
      response.on('data', (chunk) => chunks.push(chunk));
      response.on('end', () => resolve({ status: response.statusCode, text: Buffer.concat(chunks).toString() }));
    });
    client.on('error', reject);
    client.end(options.body);
  });
  const paired = JSON.parse((await call('/phone/v1/pair', { method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ code, deviceName: 'Test phone' }) })).text);
  const body = { messageId: 'a'.repeat(32), text: 'Hello.' };
  const reply = await call(`/phone/v1/threads/${encodeURIComponent(LOCAL)}/message`, { method: 'POST',
    headers: { authorization: `Bearer ${paired.token}`, 'content-type': 'application/json', 'x-asb-phone-device-id': 'ffffffffffff',
      'x-asb-phone-device-name': 'Fake%20phone' }, body: JSON.stringify(body) });
  assert.equal(reply.status, 200);
  const sent = upstream.at(-1);
  assert.equal(sent.url, `/api/threads/${encodeURIComponent(LOCAL)}/message`);
  assert.equal(sent.headers['x-asb-phone-device-id'], paired.deviceId);
  assert.equal(decodeURIComponent(sent.headers['x-asb-phone-device-name']), 'Test phone');
  // A switch change to off gives 404 at the route, before and after the token, and nothing reaches the PC.
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, message: false });
  const route = `/phone/v1/threads/${encodeURIComponent(LOCAL)}/message`;
  const calls = upstream.length;
  for (const token of [undefined, paired.token]) {
    const off = await call(route, { method: 'POST', ...(token ? { headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' } } : {}),
      body: JSON.stringify(body) });
    assert.deepEqual([off.status, JSON.parse(off.text)], [404, { error: 'Route is not available.' }]);
  }
  assert.equal(upstream.length, calls);
  // Only POST reaches it.
  assert.equal((await call(route, { headers: { authorization: `Bearer ${paired.token}` } })).status, 404);
  // No member route and no GET.
  assert.equal((await call(`/peer/v1/threads/${encodeURIComponent(LOCAL)}/message`, { method: 'POST',
    headers: { authorization: `Bearer ${paired.token}`, 'content-type': 'application/json' }, body: JSON.stringify(body) })).status, 404);
});

test('the relay starts with no member while the message switch and a Desktop source are on, and a change checks it', async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-phone-msg-relay-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await mkdir(path.join(dir, 'bridge', 'dist'), { recursive: true });
  await mkdir(path.join(dir, 'bin'));
  await writeFile(path.join(dir, 'bridge', 'dist', 'relay.js'), '');
  await writeFile(path.join(dir, 'bin', 'bun'), '#!/bin/sh\n', { mode: 0o755 });
  await writeFile(path.join(dir, 'bin', 'cat'), '#!/bin/sh\n', { mode: 0o755 });
  const spawns = [];
  const state = { message: true, desktop: true };
  const group = { self: () => ({ machineId: MACHINE, name: 'alpha' }), selfName: () => 'alpha', peerStates: () => [], tls: async () => ({ fingerprint: 'own' }) };
  const { EventEmitter } = await import('node:events');
  const { PassThrough } = await import('node:stream');
  const fakeChild = () => {
    const value = new EventEmitter();
    Object.assign(value, { stdin: new PassThrough(), stdout: new PassThrough(), exitCode: null, signalCode: null });
    value.kill = () => { setImmediate(() => value.emit('exit', 0, null)); return true; };
    return value;
  };
  const supervisor = createRelaySupervisor({ group, port: 4659, sourceToken: TOKEN, root: dir, platform: 'linux',
    env: { PATH: path.join(dir, 'bin'), XDG_RUNTIME_DIR: path.join(dir, 'run') }, log: () => {}, firstLineMs: 200, stopMs: 50,
    forAnswers: async () => state.message && state.desktop,
    spawn: () => {
      const value = fakeChild();
      spawns.push(value);
      setImmediate(() => value.stdout.write(`${JSON.stringify({ port: 1, token: 'e'.repeat(64) })}\n`));
      return value;
    } });
  t.after(() => supervisor.stop());
  state.message = false;
  await supervisor.start();
  assert.equal(spawns.length, 0, 'no relay with the message switch off');
  state.message = true;
  await supervisor.check();
  assert.equal(spawns.length, 1, 'the relay starts for messages');
  assert.equal(supervisor.running(), true);
  state.desktop = false;
  await supervisor.check();
  assert.equal(supervisor.running(), false);
});

test('the chat marks a phone message turn with fromPhone, and no other peer turn', () => {
  const at = (second) => `2026-11-01T00:00:${String(second).padStart(2, '0')}.000Z`;
  const peer = (second, name, body) => ({ type: 'attachment', timestamp: at(second), attachment: { type: 'queued_command', origin: { kind: 'peer', name, body } } });
  const line = "[Sent from the owner's phone (Pixel) through ASB.]\nHello.";
  const turns = parseClaudeChat(JSON.stringify(peer(1, 'Phone', line)) + '\n'
    + JSON.stringify(peer(2, 'Phone-2', line)) + '\n'
    + JSON.stringify(peer(3, 'Phone', 'A peer without the first line.')) + '\n'
    + JSON.stringify(peer(4, 'Desk', line)) + '\n'
    + JSON.stringify(peer(5, 'Phone-x', line)) + '\n'
    + JSON.stringify(peer(6, 'peer-user-12', line)) + '\n'
    + JSON.stringify(peer(7, 'user', line)) + '\n'
    + JSON.stringify(peer(8, 'user-2',
      "[Sent from the owner's phone (Pixel) through ASB. It answers your question: \"Go on?\"]\nGo on")) + '\n');
  assert.deepEqual(turns.map((turn) => [turn.name, turn.fromPhone]), [
    ['Phone', true], ['Phone-2', true], ['Phone', true], ['Desk', undefined], ['Phone-x', undefined], ['peer-user-12', undefined], ['user', true], ['user-2', true]]);
});

test('the settings route takes the message switch without message text but refuses question answers', async (t) => {
  const { createAsbServer } = await import('../src/asb-server.mjs');
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-phone-msg-settings-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const gateway = createPhoneGateway({ localPort: 12345, asbVersion: 'test', settingsPath: path.join(home, 'phone.json'),
    tlsDir: path.join(home, 'tls'), listAddresses: () => [] });
  await gateway.start();
  t.after(() => gateway.stop());
  const server = createAsbServer({ sourceToken: TOKEN, phoneGateway: gateway, pendingStatePath: false });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (body) => fetch(`${base}/api/phone/settings`, { method: 'POST',
    headers: { 'x-asb-source-token': TOKEN, origin: base, 'content-type': 'application/json' }, body: JSON.stringify(body) });
  const baseBody = { enabled: false, bindAddresses: [], port: 4630 };
  // Answer still needs the text switch.
  const refused = await post({ ...baseBody, answer: true });
  assert.deepEqual([refused.status, await refused.json()], [400, { error: 'Turn on message text first.' }]);
  // A non-boolean message is an invalid phone action.
  assert.deepEqual([(await post({ ...baseBody, message: 1 })).status], [400]);
  assert.equal((await post({ ...baseBody, message: true })).status, 200);
  const status = await (await fetch(`${base}/api/phone`, { headers: { 'x-asb-source-token': TOKEN } })).json();
  assert.deepEqual([status.sendText, status.message], [false, true]);
});

// The P2 feature on one server, with the same row objects at every scan (a reused cache row, a member export): the switch off
// clears both fields of those rows, and a row that gains or loses a reason never keeps the old text.
test('reused rows never keep canMessage or messageReason', async (t) => {
  const f = await fixture(t, { reuse: true, relay: false });
  // On, the relay down: the live row can message, the row without an inbox says not-live.
  const first = await f.rowsOf('?force=1');
  assert.deepEqual(first.map((row) => [row.canMessage, row.messageReason]), [[false, 'relay'], [false, 'not-live']]);
  // The relay up: the same rows, and no row keeps an old reason.
  f.state.relay = true;
  assert.deepEqual((await f.rowsOf('?force=1')).map((row) => [row.canMessage, row.messageReason]), [[true, undefined], [false, 'not-live']]);
  // The switch off on the same server and rows (the gateway's onMessage calls it): no row has either field at the next scan.
  f.state.message = false;
  f.server.invalidateDashboard('phone-message');
  for (const row of await f.rowsOf('?force=1')) assert.deepEqual([row.id, 'canMessage' in row, 'messageReason' in row], [row.id, false, false]);
  // On again with the relay down: relay; relay up: true with no reason.
  f.state.message = true;
  f.state.relay = false;
  assert.deepEqual((await f.rowsOf('?force=1')).map((row) => [row.canMessage, row.messageReason]), [[false, 'relay'], [false, 'not-live']]);
  f.state.relay = true;
  assert.deepEqual((await f.rowsOf('?force=1')).map((row) => [row.canMessage, row.messageReason]), [[true, undefined], [false, 'not-live']]);
});

test('contract H1: a Claude Code CLI row takes a phone message through the same route and one /deliver-bound frame', async (t) => {
  const cliSessionId = CLI;
  const cliRow = { id: `cli:${cliSessionId}`, externalId: cliSessionId, provider: 'claude-desktop-code', providerLabel: 'Claude Code CLI',
    surface: 'cli', state: 'idle', title: 'CLI task', sourceId: 'claude-desktop-code', sourceName: 'claude-code-cli', chat: true,
    updatedAtMs: 1_000 };
  // One live `cli` record (sessionId, socket): the row can message, exactly as a Desktop record with hostSessionId does.
  const f = await fixture(t, { rows: [cliRow], inboxRecords: [{ entrypoint: 'cli', sessionId: cliSessionId, messagingSocketPath: '/synthetic/cli.sock' }] });
  const row = await f.row();
  assert.deepEqual([row.chat, row.canMessage, row.messageReason], [true, true, undefined]);
  f.frames.length = 0;
  const sent = await f.send(newMessage());
  assert.deepEqual([sent.status, await sent.json()], [200, { sent: true }]);
  assert.equal(f.frames.length, 1);
  assert.equal(f.frames[0].message.text, 'Hello from the phone.');
  assert.equal(f.frames[0].phoneInput, 'Hello from the phone.');
  const inbox = { entrypoint: 'cli', sessionId: CLI, messagingSocketPath: '/synthetic/cli.sock' };
  const ambiguous = await fixture(t, { rows: [cliRow, { ...cliRow, id: 'other', sourceId: 'other' }], inboxRecords: [inbox] });
  assert.equal((await ambiguous.row()).canMessage, false);
  const duplicate = await fixture(t, { rows: [cliRow], inboxRecords: [inbox, { ...inbox, messagingSocketPath: '/synthetic/other.sock' }] });
  assert.equal((await duplicate.row()).canMessage, false);
  // The other CLI row kind: a Desktop-source row with `surface 'cli'` (`source 'claude-desktop-code'`) sends through the same
  // route and frame.
  const desktopCli = { ...cliRow, id: `desktop-cli:${CLI}`, source: 'claude-desktop-code', sourceName: 'claude-desktop-code' };
  const other = await fixture(t, { rows: [desktopCli],
    inboxRecords: [{ entrypoint: 'cli', sessionId: cliSessionId, messagingSocketPath: '/synthetic/cli.sock' }] });
  const otherSent = await other.send(newMessage({ messageId: 'd'.repeat(32), text: 'Second kind.' }));
  assert.deepEqual([otherSent.status, await otherSent.json()], [200, { sent: true }]);
  assert.equal(other.frames.length, 1);
  assert.equal(other.frames[0].message.text, 'Second kind.');
  // No live `cli` record: not-live, and the send is the P2 409.
  const off = await fixture(t, { rows: [cliRow], inboxRecords: [], bind: false });
  assert.deepEqual(await off.row().then((value) => [value.canMessage, value.messageReason]), [false, 'not-live']);
  const refused = await off.send(newMessage({ messageId: 'b'.repeat(32) }));
  assert.deepEqual([refused.status, await refused.json()], [409, { error: 'Open the session on the PC to send a message.' }]);
  assert.equal(off.frames.length, 0);
  // A CLI row without a reader (`chat` false, as a shared-source CLI row has): the route's 409, no frame.
  const target = await fixture(t, { rows: [{ ...cliRow, chat: false }],
    inboxRecords: [{ entrypoint: 'cli', sessionId: cliSessionId, messagingSocketPath: '/synthetic/cli.sock' }] });
  const notRow = await target.send(newMessage({ messageId: 'c'.repeat(32) }));
  assert.deepEqual([notRow.status, await notRow.json()], [409, { error: 'This session cannot get messages from the phone.' }]);
  assert.equal(target.frames.length, 0);
});

test('a Pi row takes a phone message while its Bridge receiver is live: the phone text stays plain, connector attribution moves to the end', async (t) => {
  const piId = '019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5d';
  const piRow = { id: `pi:${piId}`, externalId: piId, provider: 'pi', providerLabel: 'Pi', source: 'pi', surface: 'cli',
    state: 'idle', title: 'Made-up Pi session', updatedAtMs: 1_200 };
  // The Pi Bridge record keys by the Pi session ID, the row's externalId, in the same Claude registry.
  const inboxRecords = [{ entrypoint: 'pi-asb-bridge', sessionId: piId, messagingSocketPath: '/synthetic/pi.sock' }];
  const f = await fixture(t, { rows: [piRow], inboxRecords });
  assert.deepEqual(await f.row().then((value) => [value.canMessage, value.messageReason]), [true, undefined]);
  // No live receiver: not-live, and the send is the 409.
  const off = await fixture(t, { rows: [piRow], inboxRecords: [], bind: false });
  assert.deepEqual(await off.row().then((value) => [value.canMessage, value.messageReason]), [false, 'not-live']);
  const refused = await off.send(newMessage());
  assert.deepEqual([refused.status, await refused.json()], [409, { error: 'Open the session on the PC to send a message.' }]);
  assert.equal(off.frames.length, 0);
  // An archived Pi row: unsupported.
  const archived = await fixture(t, { rows: [{ ...piRow, archived: true }], inboxRecords });
  assert.deepEqual(await archived.row().then((value) => [value.canMessage, value.messageReason]), [false, 'unsupported']);
  // The phone: one frame with the plain prompt as the phone input, so the Bridge delivers it as kind phone (Pi steer).
  assert.deepEqual(await f.send(newMessage()).then(async (reply) => [reply.status, await reply.json()]), [200, { sent: true }]);
  // A connector: the phone input has the AI-account attribution and its inbox-reply route at the end, so the Bridge delivers it
  // as kind connector (Pi followUp).
  const as = { 'x-asb-phone-device-id': 'connector-1', 'x-asb-phone-device-name': encodeURIComponent('Claude connector (duet-2)') };
  assert.equal((await f.send(newMessage({ messageId: 'b'.repeat(32), text: 'Run the tests.' }), as)).status, 200);
  assert.deepEqual(f.frames.map(frame => frame.sender.name), ['user', 'Claude connector (duet-2)']);
  assert.deepEqual(f.frames.map(({ message, phoneInput }) => [message.text, phoneInput]), [
    ['Hello from the phone.', 'Hello from the phone.'],
    ['Run the tests.\n[Sent from the connector account Claude connector (duet-2) through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]',
      'Run the tests.\n[Sent from the connector account Claude connector (duet-2) through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]']]);
  // A peer message never takes this route: the Bridge frames it with its sender (bridge/test/pi.test.ts).
});

test('an mcode row has the agy typed-keys limit: 4,000 code points and 60 lines', async (t) => {
  const mcodeId = `mvs_${'0'.repeat(31)}1`;
  const mcodeRow = { id: `mcode:${mcodeId}`, externalId: mcodeId, provider: 'mcode', providerLabel: 'MiniMax Code', source: 'mcode',
    surface: 'cli', state: 'idle', title: 'Made-up mcode session', updatedAtMs: 1_200 };
  const f = await fixture(t, { rows: [mcodeRow],
    inboxRecords: [{ entrypoint: 'mcode-asb-bridge', sessionId: mcodeBridgeId(mcodeId), messagingSocketPath: '/synthetic/mcode.sock' }] });
  assert.equal((await f.send(newMessage({ text: '🪁'.repeat(4000) }))).status, 200);
  assert.equal((await f.send(newMessage({ messageId: 'd'.repeat(32), text: Array(60).fill('x').join('\n') }))).status, 200);
  for (const text of ['🪁'.repeat(4001), Array(61).fill('x').join('\n')]) {
    const tooLong = await f.send(newMessage({ messageId: 'c'.repeat(32), text }));
    assert.deepEqual([tooLong.status, await tooLong.json()], [413, { error: 'The message is too long.' }]);
  }
  assert.equal(f.frames.length, 2);
});

test('an mcode row is live with a Bridge record under mcodeBridgeId of its mvs_ ID, not under the raw mvs_ ID', async (t) => {
  const mcodeId = `mvs_${'0'.repeat(31)}2`;
  const mcodeRow = { id: `mcode:${mcodeId}`, externalId: mcodeId, provider: 'mcode', providerLabel: 'MiniMax Code', source: 'mcode',
    surface: 'cli', state: 'idle', title: 'Made-up mcode session', updatedAtMs: 1_200 };
  const mapped = await fixture(t, { rows: [mcodeRow],
    inboxRecords: [{ entrypoint: 'mcode-asb-bridge', sessionId: mcodeBridgeId(mcodeId), messagingSocketPath: '/synthetic/mcode.sock' }] });
  assert.equal((await mapped.row()).canMessage, true);
  const raw = await fixture(t, { rows: [mcodeRow],
    inboxRecords: [{ entrypoint: 'mcode-asb-bridge', sessionId: mcodeId, messagingSocketPath: '/synthetic/mcode.sock' }] });
  assert.notEqual((await raw.row()).canMessage, true);
});

test('a Pi row takes phone files as the other CLI rows do: the saved file paths go into the text before the message', async (t) => {
  const piId = '019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5d';
  const piRow = { id: `pi:${piId}`, externalId: piId, provider: 'pi', providerLabel: 'Pi', source: 'pi', surface: 'cli',
    state: 'idle', title: 'Made-up Pi session', updatedAtMs: 1_200 };
  const fileId = 'f'.repeat(32);
  const used = [];
  const files = { claimForSend: async (_deviceId, ids) => ({ ok: true, release() {}, markUsed: async () => { used.push(...ids); },
    files: [{ fileId, name: 'shot.png', size: 2048, path: `/made-up/phone-files/${fileId}/shot.png` }] }) };
  const f = await fixture(t, { rows: [piRow], phoneGateway: { files },
    inboxRecords: [{ entrypoint: 'pi-asb-bridge', sessionId: piId, messagingSocketPath: '/synthetic/pi.sock' }] });
  assert.deepEqual(await f.row().then((value) => [value.canMessage, value.canAttach]), [true, true]);
  const sent = await f.send(newMessage({ text: 'Look at this.', files: [fileId] }));
  assert.deepEqual([sent.status, await sent.json()], [200, { sent: true }]);
  const prompt = `Attached file: /made-up/phone-files/${fileId}/shot.png (shot.png, 2 KB)\nLook at this.`;
  assert.deepEqual(f.frames.map(({ message, phoneInput }) => [message.text, phoneInput]), [[prompt, prompt]]);
  assert.deepEqual(used, [fileId]);
});

test('a connector device moves AI-account attribution to the end and never sends the owner phone line', async (t) => {
  const f = await fixture(t);
  const as = (name) => ({ 'x-asb-phone-device-id': 'connector-1', 'x-asb-phone-device-name': encodeURIComponent(name) });
  const line = '[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner.]';
  // The old connector prefix keeps its account title but moves to the end with its inbox-reply route, in input and frame.
  assert.equal((await f.send(newMessage({ text: `${line}\nRun the tests.` }), as('Claude connector (duet-2)'))).status, 200);
  // Without the line (another client of the device token), the engine adds the device attribution at the end.
  assert.equal((await f.send(newMessage({ messageId: 'b'.repeat(32), text: 'Run the tests.' }), as('Claude connector'))).status, 200);
  // Every label gets this device name, whatever its app (ChatGPT, Other) or title: `deviceName` in scripts/asb-connector.mjs.
  const { deviceName } = await import('../scripts/asb-connector.mjs');
  assert.equal((await f.send(newMessage({ messageId: 'd'.repeat(32), text: 'From ChatGPT.' }), as(deviceName('gpt-personal-2')))).status, 200);
  assert.match(f.frames.at(-1).phoneInput, /\n\[Sent from the connector account Claude connector \(gpt-personal-2\) through ASB\. It is an AI account, not the owner\. When you reply, also leave a response for this account in its ASB inbox\.\]$/);
  f.frames.pop();
  // A phone sends only the plain prompt.
  assert.equal((await f.send(newMessage({ messageId: 'c'.repeat(32) }), as('Pixel'))).status, 200);
  assert.deepEqual(f.frames.map(({ message, phoneInput }) => [message.text, phoneInput]), [
    [`Run the tests.\n${line.slice(0, -1)} When you reply, also leave a response for this account in its ASB inbox.]`,
      `Run the tests.\n${line.slice(0, -1)} When you reply, also leave a response for this account in its ASB inbox.]`],
    ['Run the tests.\n[Sent from the connector account Claude connector through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]',
      'Run the tests.\n[Sent from the connector account Claude connector through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]'],
    ['Hello from the phone.', 'Hello from the phone.']]);
  assert.equal(f.frames.some(({ message }) => message.text.startsWith('[Sent from the connector') && /owner's phone/.test(message.text)), false);
});


test('phone dashboard trims only unused fields and separates archived, active and local lists', async (t) => {
  const omitted = ['sessionReference', 'appDeepLink', 'externalId', 'referenceScope', 'sourceId', 'sourceName',
    'retainedUnreadSource', 'questionPending', 'retainedUnread', 'readStatus', 'nativeUnread', 'remoteCache', 'subagentCount',
    'sourceNumber', 'opensInRune', 'openChoice', 'opensInKitty'];
  const row = { ...Object.fromEntries(omitted.map((key) => [key, 'synthetic'])), id: 'local:1', title: 'Test', projectName: 'Project',
    sourceLabel: 'Local', providerLabel: 'Claude', provider: 'claude-desktop-code', machineName: 'PC', state: 'idle', pending: true,
    pendingSource: 'question', alert: 'input', [QUESTION_TEXT]: 'Ready?', updatedAtMs: 1000, canMessage: true };
  const { base } = await fixture(t, { rows: [row, { ...row, id: 'local:2', archived: true }] });
  const headers = { 'x-asb-phone-device-id': 'test' };
  for (const query of ['', 'text=1']) {
    const url = `${base}/api/dashboard?${query}`;
    const local = await fetch(url);
    const active = await fetch(url, { headers });
    const all = await fetch(`${url}&archived=1`, { headers });
    assert.equal(new Set([local, active, all].map((reply) => reply.headers.get('etag'))).size, 3);
    const { threads } = await local.json();
    assert.equal(threads.length, 2);
    assert.ok(threads[0].sessionReference);
    assert.equal(threads[1].archived, true);
    const expected = threads.map((item) => Object.fromEntries(Object.entries(item).filter(([key]) => !omitted.includes(key))));
    assert.deepEqual((await active.json()).threads, expected.slice(0, 1));
    assert.deepEqual((await all.json()).threads, expected);
    for (const key of ['pendingSource', 'id', 'title', 'projectName', 'sourceLabel', 'providerLabel', 'provider', 'machineName',
      'state', 'pending', 'alert', 'updatedAtMs', 'canMessage']) assert.ok(key in expected[0], key);
    assert.equal(expected[0].questionText, query ? 'Ready?' : undefined);
    assert.deepEqual((await (await fetch(url)).json()).threads, threads);
  }
});
