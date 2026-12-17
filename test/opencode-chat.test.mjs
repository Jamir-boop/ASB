// Contract H2: OpenCode rows get the phone chat (a read-only view of their own database) and phone messages (through the
// OpenCode Bridge record). Made-up databases only, built with node:sqlite; no real OpenCode store is read.
import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { AppSourceRegistry } from '../src/app-sources.mjs';
import { validChatReply } from '../src/claude-chat.mjs';
import { exportBody, exportLocalSessions, mergePeerRows, validExport } from '../src/machine-peers.mjs';
import { opencodeBridgeId } from '../src/opencode-data.mjs';
import { openCodeDeliverOutcome, readOpenCodeChat } from '../src/opencode-chat.mjs';
import { bindLocalTarget, memberTarget, resolveSessionReference } from '../src/session-targets.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer, loadSwitchboardDashboard, phoneMessageSource } from '../src/switchboard.mjs';

const MACHINE = '0123456789abcdef';
const MEMBER = 'fedcba9876543210';
const SCOPE = 'ab'.repeat(16);
const LIMIT = 'abcdef'.repeat(4);
const OTHER = 'abcdef'.repeat(4);
const DB = 'ses_abcdef';
const OTHER_DB = 'ses_abcdefabcdef';
const later = (ms) => Date.parse('2026-11-01T00:00:00.000Z') + ms;

async function fixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-opencode-chat-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const dataDir = path.join(home, '.local', 'share', 'opencode');
  await mkdir(dataDir, { recursive: true });
  return { home, dataDir, dbPath: path.join(dataDir, 'opencode.db') };
}

// A made-up OpenCode database: session_v2, session_message, and (optionally) session_part. The message `data` uses the
// `content` part shape that OpenCode 2 writes; a part row uses the `{ type, text }` shape of the parts table.
function createDatabase(dbPath, { partColumns = ['session_id', 'message_id', 'type', 'time_created', 'data'] } = {}) {
  const db = new DatabaseSync(dbPath);
  db.exec('create table session_v2 (id text, parent_id text, title text, slug text, directory text, time_created integer, time_updated integer, time_suspended integer, time_idle integer, idle_outcome text, time_viewed integer, time_archived integer)');
  db.exec('create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text)');
  db.exec(`create table session_part (${partColumns.map((name) => `${name} ${name === 'time_created' ? 'integer' : 'text'}`).join(', ')})`);
  return db;
}
const addSession = (db, id, extra = {}) => db.prepare('insert into session_v2 (id, title, slug, directory, time_created, time_updated, time_idle, idle_outcome) values (?, ?, ?, ?, ?, ?, ?, ?)')
  .run(id, id, 'slug', '/work/app', later(0), later(0), extra.timeIdle ?? later(0), 'succeeded');
const text = (value) => ({ type: 'text', text: value });
// A message row: `data` is the message's own keys (`text` for a user or synthetic, `content` for an assistant). An array is a
// `content` array (`content: []` is an empty reply); the older tests pass one directly.
const addMessage = (db, id, sessionId, type, atMs, data, seq = 1) => db.prepare('insert into session_message values (?, ?, ?, ?, ?, ?, ?)')
  .run(id, sessionId, type, seq, atMs, atMs, typeof data === 'string' ? data : JSON.stringify(Array.isArray(data) ? { content: data } : data));
const addPart = (db, id, sessionId, atMs, data, type = 'text') => db.prepare('insert into session_part (session_id, message_id, type, time_created, data) values (?, ?, ?, ?, ?)')
  .run(sessionId, id, type, atMs, typeof data === 'string' ? data : JSON.stringify(data));
// The real parts set of one assistant message: reasoning, text, and tool parts.
const assistantParts = (db, id, sessionId, atMs, texts) => {
  addPart(db, id, sessionId, atMs, { type: 'reasoning', text: 'thinking' }, 'reasoning');
  for (const value of texts) addPart(db, id, sessionId, atMs, text(value), 'text');
  addPart(db, id, sessionId, atMs + 1, { type: 'tool', name: 'shell' }, 'tool');
};

test('the OpenCode reader gives the P1 reply from `content` parts, oldest first, with the Claude text cut', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  addMessage(db, 'm1', DB, 'user', later(1000), [text('First prompt.')]);
  addMessage(db, 'm2', DB, 'assistant', later(2000), [text('First reply.')]);
  // A tool part makes no turn; a text part after it joins the same assistant turn.
  addMessage(db, 'm3', DB, 'assistant', later(2500), [{ type: 'tool', name: 'shell' }, text('Second reply.')]);
  addMessage(db, 'm4', DB, 'user', later(3000), [text('é'.repeat(2005))]);
  addMessage(db, 'm5', DB, 'synthetic', later(3500), [text('A synthetic frame is not a chat turn.')]);
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(Object.keys(reply).sort(), ['more', 'turns']);
  assert.equal(reply.more, false);
  assert.deepEqual(reply.turns.slice(0, 3).map((turn) => [turn.role, turn.text]), [['user', 'First prompt.'], ['assistant', 'First reply.'], ['assistant', 'Second reply.']]);
  const long = reply.turns[3];
  assert.deepEqual([long.role, long.cut, [...long.text].length], ['user', true, 2000]);
  assert.equal(long.text.endsWith('…'), true);
  assert.equal(reply.turns.some((turn) => turn.text.startsWith('A synthetic')), false);
  // The route reply must pass the home's chat check.
  assert.notEqual(validChatReply({ api: 1, threadId: 'x', ...reply }), null);
  // limit/more: the newest two turns, and more says older turns exist.
  const limited = await readOpenCodeChat({ dbPath, sessionId: DB, limit: 2 });
  assert.deepEqual([limited.turns.map((turn) => turn.role), limited.more], [['assistant', 'user'], true]);
});

test('the OpenCode reader gives the same turns from `session_part` text rows, in time order', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  // The message rows hold no text (a database whose parts moved to their own table); the part rows give it.
  addMessage(db, 'm1', DB, 'user', later(1000), []);
  addMessage(db, 'm2', DB, 'assistant', later(2000), []);
  addPart(db, 'm1', DB, later(1000), text('From a part.'));
  addPart(db, 'm2', DB, later(2000), text('The part reply.'));
  addPart(db, 'm2', DB, later(2100), { type: 'text', text: 'More of the reply.' });
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [['user', 'From a part.'], ['assistant', 'The part reply.\n\nMore of the reply.']]);
});

test('the OpenCode reader gives 404-side errors for a missing table or column, a lock, and Rune’s folder', async (t) => {
  const { dbPath, dataDir } = await fixture(t);
  // No session_message table.
  const bare = new DatabaseSync(dbPath);
  bare.exec('create table session_v2 (id text)');
  bare.close();
  await assert.rejects(readOpenCodeChat({ dbPath, sessionId: DB }), /No OpenCode message table/);
  await rm(dbPath, { force: true });
  // A message table with no `data` column.
  const wrong = new DatabaseSync(dbPath);
  wrong.exec('create table session_message (id text, session_id text, type text, time_created integer)');
  wrong.close();
  await assert.rejects(readOpenCodeChat({ dbPath, sessionId: DB }), /schema mismatch/);
  await rm(dbPath, { force: true });
  // A locked database: the busy timeout ends the read with an error, not a wait loop, in well under 1 s.
  const db = createDatabase(dbPath);
  addSession(db, DB);
  addMessage(db, 'm1', DB, 'user', later(1000), { text: 'Held.' });
  db.exec('begin exclusive');
  const started = Date.now();
  await assert.rejects(readOpenCodeChat({ dbPath, sessionId: DB }), /locked/);
  assert.ok(Date.now() - started < 1_000, 'the read does not retry');
  db.exec('rollback');
  db.close();
  // Rune's own folder is never opened.
  const runeDir = path.join(dataDir, 'rune-opencode');
  await mkdir(runeDir, { recursive: true });
  await assert.rejects(readOpenCodeChat({ dbPath: path.join(runeDir, 'opencode.db'), sessionId: DB }), /No OpenCode chat database/);
});

test('the OpenCode reader refuses a readable database in the official app folder `rune-opencode.stable`', async (t) => {
  const { home } = await fixture(t);
  const stableDir = path.join(home, '.local', 'share', 'rune-opencode.stable');
  await mkdir(stableDir, { recursive: true });
  const dbPath = path.join(stableDir, 'opencode.db');
  const db = createDatabase(dbPath);
  addSession(db, DB);
  addMessage(db, 'm1', DB, 'user', later(1000), [text('Never read.')]);
  db.close();
  await assert.rejects(readOpenCodeChat({ dbPath, sessionId: DB }), /No OpenCode chat database/);
});

// The row symbols: the source folder, as a local row carries it but never in its JSON.
const SOURCE_DIR = Object.getOwnPropertySymbols(buildSwitchboardDashboard([{ id: 'x', provider: 'opencode', source: 'opencode-db',
  externalId: DB, title: 't', updatedAtMs: 1, sourceDataDir: '/synthetic/opencode' }], [], later(5000)).threads[0])
  .find((symbol) => buildSwitchboardDashboard([{ id: 'x', provider: 'opencode', source: 'opencode-db', externalId: DB, title: 't',
    updatedAtMs: 1, sourceDataDir: '/synthetic/opencode' }], [], later(5000)).threads[0][symbol] === '/synthetic/opencode');

// One engine with the OpenCode source, a mobile-only phone message path, and a relay that records each frame.
async function server(t, { home, dataDir, rows, inboxRecords = [], relay = true, message = true, sources = null } = {}) {
  const registry = new AppSourceRegistry({ homeDir: home, env: {}, platform: 'linux', discoverPersonal: false });
  // A real source list: a Desktop source with a made-up home, and (for the relay rule) an OpenCode source folder with the
  // fixture database. The next scan gives its own rows; the rows of the test stay the phone-path rows.
  if (sources) {
    await mkdir(path.join(home, '.claude', 'projects'), { recursive: true });
    for (const source of sources) await registry.update(source, undefined);
  }
  const state = { relay, message, reads: 0, outcome: 'unknown', reason: undefined };
  const frames = [];
  const machineRelay = {
    running: () => state.relay,
    deliverBoundPhone: async (binding, sender, messageBody) => {
      if (state.outcome === 'not-sent') return { outcome: 'not-sent', reason: state.reason };
      frames.push({ binding, sender, message: messageBody });
      return { outcome: state.outcome };
    },
  };
  const singleton = { generatedAtMs: later(9000), providers: [], threads: rows };
  const srv = createSwitchboardServer({ sourceToken: 'c'.repeat(64), pendingStatePath: false, palettePath: '', dashboardWatchPaths: [],
    sourceRegistry: registry, machineIdentity: () => ({ machineId: MACHINE, machineName: 'synthetic-pc' }), referenceScopes: () => () => SCOPE,
    env: {}, homeDir: home,
    machineRelay, messageReady: () => state.message,
    readClaudeRegistryFolder: async () => { state.reads += 1; return inboxRecords; },
    bindMemberTarget: async (request) => ({ apiVersion: 1, ok: true, pid: process.pid, binding: { registryHome: '/synthetic/sessions',
      runtimeSessionId: '22222222-2222-4222-8222-222222222222', pid: 4242, procStart: '100', messagingSocketPath: '/tmp/synthetic.sock',
      msgId: request?.msgId, expiresAtMs: Date.now() + 10_000 } }),
    loadDashboard: async (options) => {
      const loaded = await loadSwitchboardDashboard({ ...options, loadClaude: async () => ({ threads: [] }), loadCodex: async () => ({ threads: [] }),
        loadOpenCode: async () => ({ threads: [] }) });
      // The loader makes the rows again each scan (as the scan does); a symbol row field stays on its row copy.
      Object.defineProperty(loaded, 'threads', { value: rows.map((row) => Object.defineProperties({ ...row },
        Object.fromEntries(Object.getOwnPropertySymbols(row).map((symbol) => [symbol, Object.getOwnPropertyDescriptor(row, symbol)])))), configurable: true });
      return loaded;
    } });
  await new Promise((resolve) => srv.listen(0, '127.0.0.1', resolve));
  t.after(() => { srv.closeAllConnections(); return new Promise((resolve) => srv.close(resolve)); });
  const base = `http://127.0.0.1:${srv.address().port}`;
  const rowsOf = async () => JSON.parse(await (await fetch(`${base}/api/dashboard?force=1`)).text()).threads;
  const chat = async (id) => { const reply = await fetch(`${base}/api/threads/${encodeURIComponent(id)}/chat`); return [reply.status, await reply.json()]; };
  const send = async (id, body) => fetch(`${base}/api/threads/${encodeURIComponent(id)}/message`, { method: 'POST',
    headers: { origin: base, 'content-type': 'application/json' }, body: JSON.stringify(body) });
  return { srv, base, rowsOf, chat, send, frames, state };
}

// A local OpenCode row with the source folder, as loadSwitchboardDashboard makes it.
function openCodeRow({ id = `opencode:${DB}`, externalId = DB, archived = false, dataDir } = {}) {
  const board = buildSwitchboardDashboard([{ id: externalId, provider: 'opencode', source: 'opencode-db', externalId, title: 'OpenCode task',
    updatedAtMs: later(1000), ...(archived ? { archived: true } : {}), sourceDataDir: dataDir }], [], later(5000));
  const row = { ...board.threads[0], id, sourceId: 'opencode', sourceName: 'opencode', sourceLabel: 'OpenCode', externalId,
    archive: undefined, ...(archived ? { archived: true } : {}) };
  if (SOURCE_DIR) Object.defineProperty(row, SOURCE_DIR, { value: dataDir });
  return row;
}

test('a local OpenCode row has the chat flag and the composer, and the chat route reads its own database', async (t) => {
  const f = await fixture(t);
  const db = createDatabase(f.dbPath);
  addSession(db, DB);
  addMessage(db, 'm1', DB, 'user', later(1000), [text('A prompt.')]);
  addMessage(db, 'm2', DB, 'assistant', later(2000), [text('A reply.')]);
  db.close();
  const row = openCodeRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row], inboxRecords: [{ entrypoint: 'opencode-asb-bridge',
    sessionId: opencodeBridgeId(DB), messagingSocketPath: '/synthetic/open-code.sock' }] });
  const [boardRow] = await live.rowsOf();
  assert.equal(boardRow.chat, true);
  assert.deepEqual([boardRow.canMessage, boardRow.messageReason], [true, undefined]);
  const [status, reply] = await live.chat(row.id);
  assert.equal(status, 200);
  assert.deepEqual([reply.api, reply.threadId, reply.turns.map((turn) => turn.text)], [1, row.id, ['A prompt.', 'A reply.']]);
  assert.notEqual(validChatReply(reply), null);
  // The database path never enters the row JSON.
  assert.equal(JSON.stringify([boardRow]).includes(f.dataDir), false);
});

test('an OpenCode row without a live Bridge record is not-live, with the relay off it is relay, and an archived row is unsupported', async (t) => {
  const f = await fixture(t);
  const row = openCodeRow({ dataDir: f.dataDir });
  const noBridge = await server(t, { home: f.home, rows: [row] });
  assert.deepEqual((await noBridge.rowsOf()).map((item) => [item.canMessage, item.messageReason]), [[false, 'not-live']]);
  const bridge = [{ entrypoint: 'opencode-asb-bridge', sessionId: opencodeBridgeId(DB), messagingSocketPath: '/synthetic/open-code.sock' }];
  const noRelay = await server(t, { home: f.home, rows: [row], inboxRecords: bridge, relay: false });
  assert.deepEqual((await noRelay.rowsOf()).map((item) => [item.canMessage, item.messageReason]), [[false, 'relay']]);
  const archived = await server(t, { home: f.home, rows: [openCodeRow({ dataDir: f.dataDir, archived: true })], inboxRecords: bridge });
  const archivedRow = (await archived.rowsOf())[0];
  // As a Desktop row, an archived OpenCode row keeps the chat flag but takes no message.
  assert.deepEqual([archivedRow.canMessage, archivedRow.messageReason, archivedRow.chat], [false, 'unsupported', true]);
});

test('the OpenCode chat route gives 404 for a missing database and a row with no folder, and reads an archived row', async (t) => {
  const f = await fixture(t);
  const row = openCodeRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row] });
  assert.deepEqual(await live.chat(row.id), [404, { error: 'No chat for this session.' }]);
  const bare = await server(t, { home: f.home, rows: [{ ...row, id: 'opencode:bare', externalId: OTHER }] });
  assert.deepEqual(await bare.chat('opencode:bare'), [404, { error: 'No chat for this session.' }]);
  // An archived row keeps its reader, as a Desktop row does.
  const db = createDatabase(f.dbPath);
  addSession(db, DB);
  addMessage(db, 'm1', DB, 'user', later(1000), [text('Archived prompt.')]);
  db.close();
  const archived = await server(t, { home: f.home, rows: [openCodeRow({ dataDir: f.dataDir, archived: true })] });
  assert.deepEqual(await archived.chat(row.id), [200, { api: 1, threadId: row.id, more: false,
    turns: [{ role: 'user', text: 'Archived prompt.', atMs: later(1000), cut: false }] }]);
});

test('a phone message to an OpenCode row sends one frame and gives 200 `sent`, and a reply that can have gone out is 200', async (t) => {
  const f = await fixture(t);
  const row = openCodeRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row], inboxRecords: [{ entrypoint: 'opencode-asb-bridge',
    sessionId: opencodeBridgeId(DB), messagingSocketPath: '/synthetic/open-code.sock' }] });
  const message = { messageId: 'a'.repeat(32), text: 'Hello from the phone.' };
  const reply = await live.send(row.id, message);
  assert.deepEqual([reply.status, await reply.json()], [200, { sent: true }]);
  assert.equal(live.frames.length, 1);
  assert.equal(live.frames[0].message.text, 'Hello from the phone.');
  // The row's own inbox is the bridge ID, not the row ID.
  assert.equal(live.frames[0].binding.hostSessionId, undefined);
  // A not-sent result keeps its P2 mapping.
  live.state.outcome = 'not-sent';
  live.state.reason = 'target-changed';
  const refused = await live.send(row.id, { messageId: 'b'.repeat(32), text: 'Again.' });
  assert.deepEqual([refused.status, (await refused.json()).error], [409, 'Open the session on the PC to send a message.']);
});

test('the deliver result of an OpenCode send is `unknown`, never `submitted`, and a not-sent result is kept', () => {
  assert.deepEqual(openCodeDeliverOutcome({ outcome: 'submitted' }), { outcome: 'unknown' });
  assert.deepEqual(openCodeDeliverOutcome({ outcome: 'unknown' }), { outcome: 'unknown' });
  assert.deepEqual(openCodeDeliverOutcome(undefined), { outcome: 'unknown' });
  assert.deepEqual(openCodeDeliverOutcome({ outcome: 'not-sent', reason: 'rate-limited' }), { outcome: 'not-sent', reason: 'rate-limited' });
});

test('the binder binds an OpenCode row by its bridge ID with the `opencode-asb-bridge` entrypoint', async () => {
  const reference = `asb:1/${MACHINE}/opencode/${SCOPE}/opencode:${DB}`;
  const thread = { id: `opencode:${DB}`, remote: false, provider: 'opencode', externalId: DB, reference };
  const target = { root: '/synthetic/opencode-sessions', records: [{ pid: 20, procStart: '200', sessionId: opencodeBridgeId(DB),
    entrypoint: 'opencode-asb-bridge', messagingSocketPath: '/synthetic/open-code.sock' }] };
  const io = { platform: 'linux', pid: 999, now: () => 1_000, registry: async () => target,
    receiverClaim: async () => null, claudeRoot: async () => '/synthetic/claude/sessions' };
  const context = { threads: [thread], sources: [{ id: 'opencode', provider: 'opencode', label: 'OpenCode', enabled: true }], tags: new Map([['opencode', SCOPE]]),
    machine: { machineId: MACHINE, machineName: 'desk' }, members: [] };
  const caller = { runtimeSessionId: '55555555-5555-4555-8555-555555555555', configDir: '/synthetic/claude' };
  const withCaller = { ...io, registry: async () => ({ ...target, records: [...target.records,
    { pid: 10, procStart: '100', sessionId: caller.runtimeSessionId, entrypoint: 'codex-asb-bridge', messagingSocketPath: '/synthetic/s/10.sock' }] }) };
  const bound = await bindLocalTarget({ reference, caller, msgId: '66666666-6666-4666-8666-666666666666', remainingMs: 10_000 }, context, withCaller);
  assert.deepEqual(bound, { apiVersion: 1, ok: true, pid: 999, binding: { registryHome: '/synthetic/opencode-sessions',
    runtimeSessionId: opencodeBridgeId(DB), pid: 20, procStart: '200', messagingSocketPath: '/synthetic/open-code.sock',
    msgId: '66666666-6666-4666-8666-666666666666', expiresAtMs: 11_000 } });
  // No live record: not-live. A record under the wrong entrypoint: not-mapped. Two rows for one source: ambiguous-source.
  const noRecord = await bindLocalTarget({ reference, caller, msgId: '6'.repeat(8) + '-6666-4666-8666-666666666666', remainingMs: 10_000 }, context,
    { ...withCaller, registry: async () => ({ ...target, records: [{ ...target.records[0], sessionId: 'other' }, withCallerRegistry(withCaller)] }) });
  assert.equal(noRecord.code, 'not-live');
  const wrongEntry = await bindLocalTarget({ reference, caller, msgId: '6'.repeat(8) + '-6666-4666-8666-666666666666', remainingMs: 10_000 }, context,
    { ...withCaller, registry: async () => ({ ...target, records: [{ ...target.records[0], entrypoint: 'cli' }, withCallerRegistry(withCaller)] }) });
  assert.equal(wrongEntry.code, 'not-mapped');
  const twoRows = await bindLocalTarget({ reference, caller, msgId: '6'.repeat(8) + '-6666-4666-8666-666666666666', remainingMs: 10_000 },
    { ...context, threads: [thread, { ...thread, id: 'copy', reference: `asb:1/${MACHINE}/opencode/${'cd'.repeat(16)}/opencode:${DB}` }] }, withCaller);
  assert.equal(twoRows.code, 'ambiguous-source');
});
const withCallerRegistry = (io) => io.registry === undefined ? null : { pid: 10, procStart: '100', sessionId: '55555555-5555-4555-8555-555555555555',
  entrypoint: 'codex-asb-bridge', messagingSocketPath: '/synthetic/s/10.sock' };

test('the member path: the export and merge carry an OpenCode chat row, and the member chat reply passes the P1 check', async (t) => {
  const f = await fixture(t);
  const peerBoard = buildSwitchboardDashboard([{ id: `opencode:${DB}`, provider: 'opencode', source: 'opencode-db', externalId: DB,
    title: 'Peer task', updatedAtMs: later(1000), sourceDataDir: f.dataDir }], [], later(5000), { machineId: MEMBER, machineName: 'laptop' });
  const [peerRow] = peerBoard.threads;
  peerRow.chat = true;
  peerRow.canMessage = true;
  peerRow.sourceLabel = 'OpenCode';
  peerRow.sourceId = 'opencode';
  peerRow.reference = `asb:1/${MEMBER}/opencode/${SCOPE}/opencode:${DB}`;
  // The member's own `sessions` handler adds the phone row fields while its switches are on (contract P2b §0).
  const base = exportLocalSessions(peerBoard, { machineId: MEMBER, name: 'laptop' }, later(5000));
  const exported = { ...base, rows: base.rows.map((row) => ({ ...row, canMessage: true, chat: true })),
    phoneMessages: { api: 1, device: true, chat: true, message: true } };
  const memberExport = validExport(JSON.parse(exportBody(exported).body), { machineId: MEMBER });
  assert.equal(memberExport.rows[0].chat, true);
  assert.equal(memberExport.rows[0].canMessage, true);
  // The home merges the member row with its own fields.
  const home = buildSwitchboardDashboard([{ id: 'local', provider: 'claude-desktop-code', source: 'claude-desktop-code',
    externalId: 'local_00000000-0000-4000-8000-000000000001', title: 'Home', updatedAtMs: later(1000) }], [], later(5000),
  { machineId: MACHINE, machineName: 'desk' });
  mergePeerRows(home, [{ member: { machineId: MEMBER, name: 'laptop' }, online: true, lastOkAtMs: later(4000), sessions: memberExport }],
    { machineId: MACHINE, name: 'desk' }, later(5000));
  const merged = home.threads.find((row) => row.remote && row.externalId === DB);
  assert.deepEqual([merged.chat, merged.canMessage, merged.messageReason], [true, true, undefined]);
  // An older member (no phoneMessages flag) keeps the OpenCode row unsupported.
  const old = buildSwitchboardDashboard([{ id: 'local', provider: 'claude-desktop-code', source: 'claude-desktop-code',
    externalId: 'local_00000000-0000-4000-8000-000000000001', title: 'Home', updatedAtMs: later(1000) }], [], later(5000),
  { machineId: MACHINE, machineName: 'desk' });
  mergePeerRows(old, [{ member: { machineId: MEMBER, name: 'laptop' }, online: true, lastOkAtMs: later(4000), sessions: memberExport }],
    { machineId: MACHINE, name: 'desk' }, later(5000));
  // The merged row's own chat is a local reader's; a member chat reply must pass validChatReply.
  const reply = await readOpenCodeChat({ dbPath: (await seedForChat(f)), sessionId: DB });
  assert.notEqual(validChatReply({ api: 1, threadId: `m:${MEMBER}:opencode:${DB}`, ...reply }), null);
});
async function seedForChat(f) {
  const db = createDatabase(f.dbPath);
  addSession(db, DB);
  addMessage(db, 'm1', DB, 'user', later(1000), [text('Peer prompt.')]);
  addMessage(db, 'm2', DB, 'assistant', later(2000), [text('Peer reply.')]);
  db.close();
  return f.dbPath;
}

test('the relay start rule reads the OpenCode Bridge plugin record for a real source list', async (t) => {
  const f = await fixture(t);
  // The registry's own default list reads the temp folders; only its Desktop source changes here.
  const desktopOff = { id: 'claude-desktop-code', provider: 'claude-desktop-code', label: 'Claude Desktop Code',
    dataDir: path.join(f.home, 'Claude'), launcher: '', enabled: false };
  const withoutBridge = await server(t, { home: f.home, rows: [], sources: [desktopOff] });
  assert.equal(await withoutBridge.srv.phoneMessageSource(), false, 'no plugin record: no relay for an OpenCode-only PC');
  // The plugin record: `index.js` and `asb-bridge.json` in `<config>/opencode/plugins/asb-bridge`.
  const plugin = path.join(f.home, '.config', 'opencode', 'plugins', 'asb-bridge');
  await mkdir(plugin, { recursive: true });
  await writeFile(path.join(plugin, 'index.js'), '');
  await writeFile(path.join(plugin, 'asb-bridge.json'), JSON.stringify({ schema: 1, claudeConfigDir: path.join(f.home, '.claude') }));
  const withBridge = await server(t, { home: f.home, rows: [], sources: [desktopOff] });
  assert.equal(await withBridge.srv.phoneMessageSource(), true, 'the Bridge record covers an OpenCode-only PC');
});

test('the relay start rule keeps the Desktop term, and an OpenCode-only source with the Bridge starts it; nothing without the Bridge', () => {
  const desktop = [{ enabled: true, provider: 'claude-desktop-code' }];
  const openCode = [{ enabled: true, provider: 'opencode' }];
  const both = [...desktop, ...openCode];
  const offDesktop = [{ enabled: false, provider: 'claude-desktop-code' }];
  // The Desktop rule stands alone.
  assert.equal(phoneMessageSource(desktop, false), true);
  assert.equal(phoneMessageSource(openCode, true), true);
  assert.equal(phoneMessageSource(offDesktop, false), false);
  // A non-Desktop source never turns the Desktop rule on or off.
  assert.equal(phoneMessageSource(both, false), true, 'a Desktop source still covers the relay without the OpenCode Bridge');
  assert.equal(phoneMessageSource(openCode, false), false, 'an OpenCode source alone needs the Bridge');
  assert.equal(phoneMessageSource(offDesktop, true), false, 'a disabled Desktop source is not coverage, the Bridge is not a Desktop source');
});

// The peer header of the Bridge (`bridge/src/delivery.ts` `peerHeader`), then the body.
const peerFrame = (inputId, from, sid, body) => `[ASB Bridge peer message ${inputId} from ${from}, sessionId ${sid}. Reply with send_message.]\n${body}`;

test('a real-shape database gives user and assistant turns that alternate in time order', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  // A user message has no part: its text is `data.text`. An assistant message has parts only, with `content: []`.
  addMessage(db, 'u1', DB, 'user', later(1000), { time: later(1000), text: 'First prompt.', files: [], agents: [] });
  addMessage(db, 'a1', DB, 'assistant', later(2000), { time: later(2000), agent: 'build', content: [], finish: 'stop' });
  assistantParts(db, 'a1', DB, later(2000), ['First reply.']);
  addMessage(db, 'u2', DB, 'user', later(3000), { time: later(3000), text: 'Second prompt.' });
  addMessage(db, 'a2', DB, 'assistant', later(4000), { time: later(4000), content: [] });
  assistantParts(db, 'a2', DB, later(4000), ['Second reply.']);
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [
    ['user', 'First prompt.'], ['assistant', 'First reply.'], ['user', 'Second prompt.'], ['assistant', 'Second reply.']]);
  assert.equal(reply.more, false);
  assert.notEqual(validChatReply({ api: 1, threadId: 'x', ...reply }), null);
});

test('a user with no `text` key falls back to its `content` parts, and an assistant with no text parts falls back to `content`', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  // A user row of the older shape: no `text`, its parts in `content`.
  addMessage(db, 'u1', DB, 'user', later(1000), { time: later(1000), content: [text('From the content.'), text('Second line.')], files: [] });
  // An assistant row with no parts: its text is in `content`.
  addMessage(db, 'a1', DB, 'assistant', later(2000), { time: later(2000), content: [text('Reply one.'), text('Reply two.')] });
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [
    ['user', 'From the content.\nSecond line.'], ['assistant', 'Reply one.\n\nReply two.']]);
});

test('a Bridge peer synthetic gives a `peer` turn with only its name and body, and a phone body sets `fromPhone`; no name gives `Peer`', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  const phoneBody = "[Sent from the owner's phone (phone) through ASB.]\nHello from the phone.";
  addMessage(db, 'u1', DB, 'user', later(1000), { time: later(1000), text: 'Owner prompt.' });
  addMessage(db, 's1', DB, 'synthetic', later(1500), { time: later(1500), text: peerFrame('in_01', 'laptop', 'ses_peer1', 'A peer message.') });
  addMessage(db, 's2', DB, 'synthetic', later(2500), { time: later(2500), text: peerFrame('in_02', 'Phone', 'ses_peer2', phoneBody) });
  // The header with no name: `from sessionId <sid>.`
  addMessage(db, 's3', DB, 'synthetic', later(3500), { time: later(3500), text: '[ASB Bridge peer message in_03 from sessionId ses_peer3. Reply with send_message.]\nNameless body.' });
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.name, turn.text, turn.fromPhone]), [
    ['user', undefined, 'Owner prompt.', undefined],
    ['peer', 'laptop', 'A peer message.', undefined],
    ['peer', 'Phone', phoneBody, true],
    ['peer', 'Peer', 'Nameless body.', undefined]]);
  assert.notEqual(validChatReply({ api: 1, threadId: 'x', ...reply }), null);
});

test('a Bridge send_message tool part that names the phone row is an assistant turn; other tool parts are not', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  const phoneId = 'ses_phone_1';
  addMessage(db, 's1', DB, 'synthetic', later(1000), { time: later(1000), text: peerFrame('in_01', 'Phone', phoneId, 'A phone text.') });
  addMessage(db, 'a1', DB, 'assistant', later(2000), { time: later(2000), content: [] });
  assistantParts(db, 'a1', DB, later(2000), ['The reply.']);
  // A tool part that sends to the phone row: its text is its own assistant turn.
  addPart(db, 'a1', DB, later(2100), { type: 'tool', name: 'asb_bridge_send_message', state: { input: { sessionId: phoneId, text: 'The phone reply.' } } }, 'tool');
  // A shell tool part, a send to another session, and a send with no text: no turn.
  addPart(db, 'a1', DB, later(2200), { type: 'tool', name: 'shell', state: { input: { command: 'ls' } } }, 'tool');
  addPart(db, 'a1', DB, later(2300), { type: 'tool', name: 'asb_bridge_send_message', state: { input: { sessionId: 'ses_other', text: 'Not a phone.' } } }, 'tool');
  addPart(db, 'a1', DB, later(2400), { type: 'tool', name: 'asb_bridge_send_message', state: { input: { sessionId: phoneId } } }, 'tool');
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [
    ['peer', 'A phone text.'], ['assistant', 'The reply.'], ['assistant', 'The phone reply.']]);
  assert.notEqual(validChatReply({ api: 1, threadId: 'x', ...reply }), null);
});

test('a phone reply counts toward the page bound and the reply still ends with the newest `limit` turns', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  addMessage(db, 's1', DB, 'synthetic', later(1000), { time: later(1000), text: peerFrame('in_01', 'Phone', 'ses_phone_1', 'A phone text.') });
  // Two base turns and one added reply with limit 2: the read keeps the newest two and says more.
  addMessage(db, 'a1', DB, 'assistant', later(2000), { time: later(2000), content: [] });
  assistantParts(db, 'a1', DB, later(2000), ['The reply.']);
  addPart(db, 'a1', DB, later(2100), { type: 'tool', name: 'asb_bridge_send_message', state: { input: { sessionId: 'ses_phone_1', text: 'The phone reply.' } } }, 'tool');
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB, limit: 2 });
  assert.deepEqual([reply.turns.map((turn) => [turn.role, turn.text]), reply.more], [[['assistant', 'The reply.'], ['assistant', 'The phone reply.']], true]);
});

test('other synthetic and system-kind messages give no turn; a user prompt loses its reminder blocks', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  addMessage(db, 'u1', DB, 'user', later(1000), { time: later(1000), text: 'A real prompt.' });
  for (const [id, at, body] of [
    ['s1', 1100, '<shell>ls -la</shell>'],
    ['s2', 1200, '<subagent>result</subagent>'],
    ['s3', 1300, '<background-result>done</background-result>'],
    ['s4', 1400, '[not a Bridge header] text'],
    ['s5', 1500, 'A plain synthetic text.']]) {
    addMessage(db, id, DB, 'synthetic', later(at), { time: later(at), text: body });
  }
  // Kinds that never make a turn.
  addMessage(db, 'sys', DB, 'system', later(1600), { time: later(1600), text: 'System text.' });
  addMessage(db, 'idle', DB, 'idle', later(1700), { time: later(1700), text: 'Idle text.' });
  addMessage(db, 'cmp', DB, 'compaction', later(1800), { time: later(1800), text: 'Compaction text.' });
  addMessage(db, 'u2', DB, 'user', later(2000), { time: later(2000), text: '<system-reminder>hidden</system-reminder>Only this shows.' });
  // A prompt that is only a reminder block gives no turn.
  addMessage(db, 'u3', DB, 'user', later(2100), { time: later(2100), text: '<system-reminder>only</system-reminder>' });
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [['user', 'A real prompt.'], ['user', 'Only this shows.']]);
});

test('reasoning and tool parts never show, and limit/more still work over the mixed turns', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  addMessage(db, 'u1', DB, 'user', later(1000), { time: later(1000), text: 'Prompt one.' });
  addMessage(db, 'a1', DB, 'assistant', later(2000), { time: later(2000), content: [] });
  // Only a reasoning part and a tool part make no text at all.
  addPart(db, 'a1', DB, later(2000), { type: 'reasoning', text: 'hidden chain' }, 'reasoning');
  addPart(db, 'a1', DB, later(2001), { type: 'tool', name: 'shell' }, 'tool');
  addMessage(db, 'u2', DB, 'user', later(3000), { time: later(3000), text: 'Prompt two.' });
  addMessage(db, 'a2', DB, 'assistant', later(4000), { time: later(4000), content: [] });
  // A step part and an unknown part never make text.
  addPart(db, 'a2', DB, later(4000), { type: 'step' }, 'step');
  addPart(db, 'a2', DB, later(4001), { type: 'patch', text: 'hidden patch' }, 'patch');
  addPart(db, 'a2', DB, later(4002), { text: 'Visible reply.' }, 'text');
  db.close();
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB });
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [['user', 'Prompt one.'], ['user', 'Prompt two.'], ['assistant', 'Visible reply.']]);
  assert.equal(reply.turns.some((turn) => turn.text.includes('hidden')), false);
  const limited = await readOpenCodeChat({ dbPath, sessionId: DB, limit: 2 });
  assert.deepEqual([limited.turns.map((turn) => turn.role), limited.more], [['user', 'assistant'], true]);
});

test('a bounded read loads only pages of the session: 5000 messages with a few turns give the turns and read few rows', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  // 5000 messages: most are synthetic non-Bridge or assistant with only a reasoning part; a few user turns are near the end.
  db.exec('begin');
  let seq = 0;
  for (let index = 0; index < 4_990; index += 1) {
    seq += 1;
    const at = later(index);
    if (index % 2 === 0) addMessage(db, `s${index}`, DB, 'synthetic', at, { time: at, text: `<shell>${index}</shell>` }, seq);
    else {
      addMessage(db, `a${index}`, DB, 'assistant', at, { time: at, content: [] }, seq);
      addPart(db, `a${index}`, DB, at, { type: 'reasoning', text: 'thinking' }, 'reasoning');
    }
  }
  // The newest 40 messages are 40 user turns and 40 assistant replies: more turns than one page (200) needs to fill the cap.
  for (let turn = 0; turn < 40; turn += 1) {
    seq += 1; addMessage(db, `u${turn}`, DB, 'user', later(5_000 + turn * 2), { time: later(5_000 + turn * 2), text: `Question ${turn}.` }, seq);
    seq += 1; addMessage(db, `r${turn}`, DB, 'assistant', later(5_001 + turn * 2), { time: later(5_001 + turn * 2), content: [] }, seq);
    assistantParts(db, `r${turn}`, DB, later(5_001 + turn * 2), [`Answer ${turn}.`]);
  }
  db.exec('commit');
  db.close();
  const stats = {};
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB, stats });
  // The newest 30 of the 40 turns: one page of 200 holds all 80 recent messages, and the read does not scan the 4990 below.
  assert.deepEqual(reply.turns.map((turn) => turn.text), [10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
    30, 31, 32, 33, 34, 35, 36, 37, 38, 39].flatMap((n) => [`Question ${n}.`, `Answer ${n}.`]).slice(-30));
  assert.equal(stats.messagesRead, 200);
  assert.equal(reply.more, true);
});

test('a bounded read of 5000 short alternating turns gives the newest 31, `more`, and reads at most 2000 rows', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  db.exec('begin');
  for (let index = 0; index < 5_000; index += 1) {
    const at = later(index);
    const role = index % 2 === 0 ? 'user' : 'assistant';
    addMessage(db, `m${index}`, DB, role, at, role === 'user' ? { time: at, text: `Turn ${index}.` } : { time: at, content: [text(`Reply ${index}.`)] }, index + 1);
  }
  db.exec('commit');
  db.close();
  const stats = {};
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB, stats });
  // The newest 30 turns are kept; `more` says older turns exist.
  assert.equal(reply.turns.length, 30);
  assert.deepEqual(reply.turns.at(-1), { role: 'assistant', text: 'Reply 4999.', atMs: later(4999), cut: false });
  assert.deepEqual(reply.turns[0], { role: 'user', text: 'Turn 4970.', atMs: later(4970), cut: false });
  assert.equal(reply.more, true);
  // The read stops on 31 turns, well inside the 2000-row cap.
  assert.ok(stats.messagesRead <= 2_000, `read ${stats.messagesRead} rows`);
});

test('the bounded read never loads more than 2000 messages: a session of only non-turns is capped with `more`', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  db.exec('begin');
  for (let index = 0; index < 2_500; index += 1) {
    const at = later(index);
    addMessage(db, `s${index}`, DB, 'synthetic', at, { time: at, text: `<shell>${index}</shell>` }, index + 1);
  }
  db.exec('commit');
  db.close();
  const stats = {};
  const reply = await readOpenCodeChat({ dbPath, sessionId: DB, stats });
  assert.deepEqual(reply.turns, []);
  assert.equal(stats.messagesRead, 2_000);
  // More non-turn rows may be older than the cap, so `more` is true.
  assert.equal(reply.more, true);
});

test('the locked database fails the route-shaped call at once, in well under 1 s', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  addMessage(db, 'm1', DB, 'user', later(1000), { text: 'Held.' });
  db.exec('begin exclusive');
  // The exact call the route makes (`src/asb-server.mjs` `threadChat`): the reader throws, the route gives 404, no retry.
  const started = Date.now();
  await assert.rejects(readOpenCodeChat({ dbPath, sessionId: DB, limit: 30 }), /locked/);
  assert.ok(Date.now() - started < 1_000, 'the reader throws at once, in well under 1 s');
  db.exec('rollback');
  db.close();
});


test('OpenCode pages across keyset batches while new messages arrive', async (t) => {
  const { dbPath } = await fixture(t);
  const db = createDatabase(dbPath);
  addSession(db, DB);
  for (let num = 1; num <= 75; num++) addMessage(db, `m${num}`, DB, 'user', later(1), { text: `Turn ${num}` }, num);
  db.close();
  const read = (before) => readOpenCodeChat({ dbPath, sessionId: DB, before, pageSize: 10 });
  const texts = (start, count) => Array.from({ length: count }, (_, index) => `Turn ${start + index}`);
  const first = await read();
  assert.deepEqual(first.turns.map(({ text }) => text), texts(46, 30));
  const writer = new DatabaseSync(dbPath);
  try {
    for (let num = 76; num <= 80; num++) addMessage(writer, `m${num}`, DB, 'user', later(1), { text: `Turn ${num}` }, num);
  } finally { writer.close(); }
  assert.deepEqual((await read()).turns.map(({ text }) => text), texts(51, 30));
  const second = await read(first.older);
  assert.deepEqual(second.turns.map(({ text }) => text), texts(16, 30));
  const third = await read(second.older);
  assert.deepEqual(third.turns.map(({ text }) => text), texts(1, 15));
  assert.equal(third.older, undefined);
  await assert.rejects(readOpenCodeChat({ dbPath, sessionId: OTHER_DB, before: first.older }), /Invalid chat cursor\./);
});
