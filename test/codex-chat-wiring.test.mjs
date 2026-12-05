// Contract H3: Codex rows get the phone chat (a read-only tail of their own rollout) and phone messages (through the
// Codex Bridge record). Made-up databases and rollouts only; no real Codex home is read.
import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { appendFile, mkdir, mkdtemp, rename, rm, truncate, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { AppSourceRegistry } from '../src/app-sources.mjs';
import { validChatReply } from '../src/claude-chat.mjs';
import { exportBody, exportLocalSessions, mergePeerRows, validExport } from '../src/machine-peers.mjs';
import { openCodeDeliverOutcome } from '../src/opencode-chat.mjs';
import { readCodexChat } from '../src/codex-chat.mjs';
import { bindLocalTarget } from '../src/session-targets.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer, loadSwitchboardDashboard, phoneMessageSource, SOURCE_DIR } from '../src/switchboard.mjs';

const MACHINE = '0123456789abcdef';
const MEMBER = 'fedcba9876543210';
const SCOPE = 'ab'.repeat(16);
const THREAD = '11111111-1111-4111-8111-111111111111';
const OTHER = '22222222-2222-4222-8222-222222222222';
const CALLER = '55555555-5555-4555-8555-555555555555';
const MSG = '66666666-6666-4666-8666-666666666666';
const later = (ms) => Date.parse('2026-11-01T00:00:00.000Z') + ms;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function fixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-codex-chat-wiring-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const dataDir = path.join(home, '.codex');
  await mkdir(path.join(dataDir, 'sessions'), { recursive: true });
  return { home, dataDir, databasePath: path.join(dataDir, 'state_5.sqlite') };
}

// The two columns that the rollout path lookup reads. A row's rollout lives in `<Codex home>/sessions`.
function seedThread(databasePath, id, rolloutPath) {
  const db = new DatabaseSync(databasePath);
  db.exec('create table if not exists threads (id text, rollout_path text)');
  db.prepare('insert into threads (id, rollout_path) values (?, ?)').run(id, rolloutPath);
  db.close();
}

// A made-up rollout in the shape of `test/rollout-writer.mjs`: `event_msg` records of a user prompt and a reply.
async function rollout(dataDir, id, records) {
  const file = path.join(dataDir, 'sessions', `rollout-${id}.jsonl`);
  await writeFile(file, records.map((record) => JSON.stringify(record)).join('\n') + '\n');
  return file;
}
const at = (second) => `2026-11-01T00:00:${String(second).padStart(2, '0')}.000Z`;
const userMessage = (second, message) => ({ type: 'event_msg', timestamp: at(second), payload: { type: 'user_message', message } });
const agentMessage = (second, message) => ({ type: 'event_msg', timestamp: at(second), payload: { type: 'agent_message', message } });
// The Bridge peer header (`bridge/src/delivery.ts` `peerHeader`), then the body.
const peerFrame = (name, sid, body) => `[ASB Bridge peer message from ${name}, sessionId ${sid}. Reply with send_message.]\n${body}`;

// The `chat` flag and the message fields of a local Codex row. `buildSwitchboardDashboard` sets `chat`, and the row carries
// the source folder as a symbol (never in its JSON).
function codexRow({ id = `codex:${THREAD}`, externalId = THREAD, archived = false, rolloutPath = '/synthetic/rollout.jsonl',
  dataDir = null, remoteCache = false } = {}) {
  const board = buildSwitchboardDashboard([{ id: externalId, provider: 'codex', source: 'codex', externalId, title: 'Codex task',
    updatedAtMs: later(1000), rolloutPath, ...(archived ? { archived: true } : {}), ...(dataDir ? { sourceDataDir: dataDir } : {}) }], [], later(5000));
  const row = { ...board.threads[0], id, sourceId: 'codex', sourceName: 'codex', sourceLabel: 'Codex', externalId,
    ...(archived ? { archived: true } : {}), ...(remoteCache ? { remoteCache: true } : {}) };
  if (dataDir) Object.defineProperty(row, SOURCE_DIR, { value: dataDir });
  return row;
}

// One engine with the Codex source, a mobile-only phone message path, and a relay that records each frame.
async function server(t, { home, rows, inboxRecords = [], relay = true, message = true, sources = null } = {}) {
  const registry = new AppSourceRegistry({ homeDir: home, env: {}, platform: 'linux', discoverPersonal: false });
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
      runtimeSessionId: CALLER, pid: 4242, procStart: '100', messagingSocketPath: '/tmp/synthetic.sock',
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
  // The whole reply of the chat route: status, ETag, and the parsed body (empty on a 304).
  const chatRaw = async (id, { query = '', ifNoneMatch = '' } = {}) => {
    const reply = await fetch(`${base}/api/threads/${encodeURIComponent(id)}/chat${query}`,
      { headers: ifNoneMatch ? { 'if-none-match': ifNoneMatch } : {} });
    const text = await reply.text();
    return { status: reply.status, etag: reply.headers.get('etag'), body: text ? JSON.parse(text) : null };
  };
  const send = async (id, body) => fetch(`${base}/api/threads/${encodeURIComponent(id)}/message`, { method: 'POST',
    headers: { origin: base, 'content-type': 'application/json' }, body: JSON.stringify(body) });
  return { srv, base, rowsOf, chat, chatRaw, send, frames, state };
}

test('a local Codex row with a rollout has the chat flag and the composer, and the chat route reads its rollout', async (t) => {
  const f = await fixture(t);
  const file = await rollout(f.dataDir, THREAD, [userMessage(1, 'A prompt.'), agentMessage(2, 'A reply.')]);
  seedThread(f.databasePath, THREAD, file);
  const row = codexRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row], inboxRecords: [{ entrypoint: 'codex-asb-bridge',
    sessionId: THREAD, messagingSocketPath: '/synthetic/codex.sock' }] });
  const [boardRow] = await live.rowsOf();
  assert.equal(boardRow.chat, true);
  assert.deepEqual([boardRow.canMessage, boardRow.messageReason], [true, undefined]);
  const [status, reply] = await live.chat(row.id);
  assert.equal(status, 200);
  assert.deepEqual([reply.api, reply.threadId, reply.turns.map((turn) => [turn.role, turn.text])], [1, row.id, [['user', 'A prompt.'], ['assistant', 'A reply.']]]);
  assert.notEqual(validChatReply(reply), null);
  // The database path and the rollout path never enter the row JSON.
  const json = JSON.stringify([boardRow]);
  assert.equal(json.includes(f.dataDir), false);
  assert.equal(json.includes(file), false);
});

test('a Codex row without a resolvable rollout has no chat flag, and an archived row has none', () => {
  assert.equal(codexRow({ dataDir: null }).chat, true, 'the direct row carries the rollout field');
  // Only the builder decides the flag: no rollout path gives no reader.
  const board = buildSwitchboardDashboard([{ id: THREAD, provider: 'codex', source: 'codex', externalId: THREAD, title: 'No log',
    updatedAtMs: later(1000) }], [], later(5000));
  assert.equal(board.threads[0].chat, undefined);
  const archived = buildSwitchboardDashboard([{ id: THREAD, provider: 'codex', source: 'codex', externalId: THREAD, title: 'Archived',
    updatedAtMs: later(1000), rolloutPath: '/synthetic/rollout.jsonl', archived: true }], [], later(5000));
  assert.equal(archived.threads[0].chat, undefined);
});

test('the Codex chat route gives 404 for a missing row in the database, a remote-cache row, and a corrupt `.zst` rollout', async (t) => {
  const f = await fixture(t);
  const file = await rollout(f.dataDir, THREAD, [userMessage(1, 'A prompt.')]);
  seedThread(f.databasePath, OTHER, file);
  // The row is in the board, but the database has no such thread.
  const missing = await server(t, { home: f.home, rows: [codexRow({ dataDir: f.dataDir })] });
  assert.deepEqual(await missing.chat(`codex:${THREAD}`), [404, { error: 'No chat for this session.' }]);
  // A row with no source folder.
  const bare = await server(t, { home: f.home, rows: [codexRow({ id: `codex:${THREAD}`, externalId: OTHER, dataDir: null })] });
  assert.deepEqual(await bare.chat(`codex:${OTHER}`), [404, { error: 'No chat for this session.' }]);
  // A remote-cache row: no reader, so no route path.
  const cache = await server(t, { home: f.home, rows: [codexRow({ dataDir: f.dataDir, remoteCache: true })] });
  assert.deepEqual(await cache.chat(`codex:${THREAD}`), [404, { error: 'No chat for this session.' }]);
  // A corrupt `.zst` rollout: the reader throws, the route gives the 404.
  const zst = path.join(f.dataDir, 'sessions', `rollout-${THREAD}.jsonl.zst`);
  await writeFile(zst, 'not-read');
  seedThread(f.databasePath, THREAD, zst);
  const compressed = await server(t, { home: f.home, rows: [codexRow({ dataDir: f.dataDir })] });
  assert.deepEqual(await compressed.chat(`codex:${THREAD}`), [404, { error: 'No chat for this session.' }]);
});

test('the Codex chat route gives 200 for a row whose plain log is gone and whose `.zst` exists', { skip: !zlib.zstdCompressSync && 'Node has no zstd (before 22.15)' }, async (t) => {
  const f = await fixture(t);
  // Codex compressed the log: the plain path is in the database, only the `.zst` is on disk.
  const plain = path.join(f.dataDir, 'sessions', `rollout-${THREAD}.jsonl`);
  await writeFile(`${plain}.zst`, zlib.zstdCompressSync([userMessage(1, 'Compressed prompt.'), agentMessage(2, 'Compressed reply.')]
    .map((record) => JSON.stringify(record)).join('\n') + '\n'));
  seedThread(f.databasePath, THREAD, plain);
  const row = codexRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row] });
  const [boardRow] = await live.rowsOf();
  assert.equal(boardRow.chat, true);
  const [status, reply] = await live.chat(row.id);
  assert.equal(status, 200);
  assert.deepEqual([reply.api, reply.threadId, reply.turns.map((turn) => [turn.role, turn.text])],
    [1, row.id, [['user', 'Compressed prompt.'], ['assistant', 'Compressed reply.']]]);
  assert.notEqual(validChatReply(reply), null);
});

test('a Codex row with no live Bridge record is not-live, with the relay off it is relay, and an archived row is unsupported', async (t) => {
  const f = await fixture(t);
  const row = codexRow({ dataDir: f.dataDir });
  const noBridge = await server(t, { home: f.home, rows: [row] });
  assert.deepEqual((await noBridge.rowsOf()).map((item) => [item.canMessage, item.messageReason]), [[false, 'not-live']]);
  const bridge = [{ entrypoint: 'codex-asb-bridge', sessionId: THREAD, messagingSocketPath: '/synthetic/codex.sock' }];
  const noRelay = await server(t, { home: f.home, rows: [row], inboxRecords: bridge, relay: false });
  assert.deepEqual((await noRelay.rowsOf()).map((item) => [item.canMessage, item.messageReason]), [[false, 'relay']]);
  const archived = await server(t, { home: f.home, rows: [codexRow({ dataDir: f.dataDir, archived: true })], inboxRecords: bridge });
  const archivedRow = (await archived.rowsOf())[0];
  assert.deepEqual([archivedRow.canMessage, archivedRow.messageReason, archivedRow.chat], [false, 'unsupported', undefined]);
});

test('a phone message to a Codex row sends one frame, gives 200 `sent`, and a Phone receipt can be dropped', async (t) => {
  const f = await fixture(t);
  const row = codexRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row], inboxRecords: [{ entrypoint: 'codex-asb-bridge',
    sessionId: THREAD, messagingSocketPath: '/synthetic/codex.sock' }] });
  const message = { messageId: 'a'.repeat(32), text: 'Hello from the phone.' };
  const reply = await live.send(row.id, message);
  assert.deepEqual([reply.status, await reply.json()], [200, { sent: true }]);
  assert.equal(live.frames.length, 1);
  assert.equal(live.frames[0].message.text, "[Sent from the owner's phone (phone) through ASB.]\nHello from the phone.");
  // The frame went to the row's own Codex Bridge ID, not a Desktop hostSessionId.
  assert.equal(live.frames[0].binding.hostSessionId, undefined);
  // A not-sent result keeps its P2 mapping.
  live.state.outcome = 'not-sent';
  live.state.reason = 'target-changed';
  const refused = await live.send(row.id, { messageId: 'b'.repeat(32), text: 'Again.' });
  assert.deepEqual([refused.status, (await refused.json()).error], [409, 'Open the session on the PC to send a message.']);
});

test('the deliver result of a Codex send is `unknown`, never `submitted`, and a not-sent result is kept', () => {
  // The Codex result uses the same mapping as OpenCode: any write gives `unknown`.
  assert.deepEqual(openCodeDeliverOutcome({ outcome: 'submitted' }), { outcome: 'unknown' });
  assert.deepEqual(openCodeDeliverOutcome({ outcome: 'unknown' }), { outcome: 'unknown' });
  assert.deepEqual(openCodeDeliverOutcome({ outcome: 'not-sent', reason: 'rate-limited' }), { outcome: 'not-sent', reason: 'rate-limited' });
});

test('the binder binds a Codex row by its `codex-asb-bridge` record with the receiver claim check', async () => {
  const reference = `asb:1/${MACHINE}/codex/${SCOPE}/codex:${THREAD}`;
  const thread = { id: `codex:${THREAD}`, remote: false, provider: 'codex', externalId: THREAD, reference };
  const target = { root: '/synthetic/claude-sessions', records: [{ pid: 20, procStart: '200', sessionId: THREAD,
    entrypoint: 'codex-asb-bridge', messagingSocketPath: '/synthetic/codex.sock' }] };
  const io = { platform: 'linux', pid: 999, now: () => 1_000, registry: async () => target,
    receiverClaim: async () => ({ pid: 20, proc_start: '200' }), claudeRoot: async () => '/synthetic/claude/sessions' };
  const context = { threads: [thread], sources: [{ id: 'codex', provider: 'codex', label: 'Codex', enabled: true, dataDir: '/synthetic/.codex' }],
    tags: new Map([['codex', SCOPE]]), machine: { machineId: MACHINE, machineName: 'desk' }, members: [] };
  const caller = { runtimeSessionId: CALLER, configDir: '/synthetic/claude' };
  const withCaller = { ...io, registry: async () => ({ ...target, records: [...target.records,
    { pid: 10, procStart: '100', sessionId: CALLER, entrypoint: 'codex-asb-bridge', messagingSocketPath: '/synthetic/s/10.sock' }] }) };
  const bound = await bindLocalTarget({ reference, caller, msgId: MSG, remainingMs: 10_000 }, context, withCaller);
  assert.deepEqual(bound, { apiVersion: 1, ok: true, pid: 999, binding: { registryHome: '/synthetic/claude-sessions',
    runtimeSessionId: THREAD, pid: 20, procStart: '200', messagingSocketPath: '/synthetic/codex.sock', msgId: MSG, expiresAtMs: 11_000 } });
  // The receiver claim must name the live record: a missing or a different claim is not-mapped.
  const noClaim = await bindLocalTarget({ reference, caller, msgId: MSG, remainingMs: 10_000 }, context,
    { ...withCaller, receiverClaim: async () => null });
  assert.equal(noClaim.code, 'not-mapped');
  const otherClaim = await bindLocalTarget({ reference, caller, msgId: MSG, remainingMs: 10_000 }, context,
    { ...withCaller, receiverClaim: async () => ({ pid: 21, proc_start: '200' }) });
  assert.equal(otherClaim.code, 'not-mapped');
  // A record under another entrypoint for the same ID is not-mapped (the claim is only for `codex-asb-bridge`).
  const wrongEntry = await bindLocalTarget({ reference, caller, msgId: MSG, remainingMs: 10_000 }, context,
    { ...withCaller, registry: async () => ({ ...target, records: [{ ...target.records[0], entrypoint: 'cli' },
      { pid: 10, procStart: '100', sessionId: CALLER, entrypoint: 'codex-asb-bridge', messagingSocketPath: '/synthetic/s/10.sock' }] }) });
  assert.equal(wrongEntry.code, 'not-mapped');
});

test('the member path: the export and merge carry a Codex chat row, and the member chat reply passes the P1 check', async (t) => {
  const f = await fixture(t);
  const peerBoard = buildSwitchboardDashboard([{ id: THREAD, provider: 'codex', source: 'codex', externalId: THREAD,
    title: 'Peer task', updatedAtMs: later(1000), rolloutPath: '/synthetic/rollout.jsonl' }], [], later(5000),
  { machineId: MEMBER, machineName: 'laptop' });
  const [peerRow] = peerBoard.threads;
  peerRow.chat = true;
  peerRow.canMessage = true;
  peerRow.sourceLabel = 'Codex';
  peerRow.sourceId = 'codex';
  peerRow.reference = `asb:1/${MEMBER}/codex/${SCOPE}/codex:${THREAD}`;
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
  const merged = home.threads.find((row) => row.remote && row.externalId === THREAD);
  assert.deepEqual([merged.chat, merged.canMessage, merged.messageReason], [true, true, undefined]);
  // The merged chat reply must pass the P1 check, as the home checks a member's reply before it forwards it.
  const file = await rollout(f.dataDir, THREAD, [userMessage(1, 'Peer prompt.'), agentMessage(2, 'Peer reply.')]);
  const reply = await readCodexChat(file);
  assert.notEqual(validChatReply({ api: 1, threadId: `m:${MEMBER}:codex:${THREAD}`, ...reply }), null);
});

test('a member Codex row without the member chat flag stays unsupported in the home scan', async (t) => {
  const f = await fixture(t);
  const peerBoard = buildSwitchboardDashboard([{ id: THREAD, provider: 'codex', source: 'codex', externalId: THREAD,
    title: 'Peer task', updatedAtMs: later(1000) }], [], later(5000), { machineId: MEMBER, machineName: 'laptop' });
  const base = exportLocalSessions(peerBoard, { machineId: MEMBER, name: 'laptop' }, later(5000));
  const exported = { ...base, rows: base.rows.map((row) => ({ ...row, canMessage: false, messageReason: 'not-live' })),
    phoneMessages: { api: 1, device: true, chat: true, message: true } };
  const memberExport = validExport(JSON.parse(exportBody(exported).body), { machineId: MEMBER });
  const home = buildSwitchboardDashboard([], [], later(5000), { machineId: MACHINE, machineName: 'desk' });
  mergePeerRows(home, [{ member: { machineId: MEMBER, name: 'laptop' }, online: true, lastOkAtMs: later(4000), sessions: memberExport }],
    { machineId: MACHINE, name: 'desk' }, later(5000));
  // The member kept its own `false`/`not-live`, but no `chat`: the home scan makes the row unsupported (no reader on the member).
  const live = await server(t, { home: f.home, rows: home.threads });
  const [merged] = await live.rowsOf();
  assert.deepEqual([merged.chat, merged.canMessage, merged.messageReason], [undefined, false, 'unsupported']);
});

test('the relay start rule: a Codex home with the Bridge covers an otherwise non-Desktop PC, and never turns the Desktop rule off', async (t) => {
  const f = await fixture(t);
  const desktopOff = { id: 'claude-desktop-code', provider: 'claude-desktop-code', label: 'Claude Desktop Code',
    dataDir: path.join(f.home, 'Claude'), launcher: '', enabled: false };
  const withoutBridge = await server(t, { home: f.home, rows: [], sources: [desktopOff] });
  assert.equal(await withoutBridge.srv.phoneMessageSource(), false, 'no Codex plugin: no relay for a Codex-only PC');
  await writeFile(path.join(f.home, '.codex', 'config.toml'),
    '[plugins."asb-bridge@asb"]\nenabled = true\n\n[plugins.other]\nenabled = false\n');
  const withBridge = await server(t, { home: f.home, rows: [], sources: [desktopOff] });
  assert.equal(await withBridge.srv.phoneMessageSource(), true, 'the Codex Bridge covers an otherwise non-Desktop PC');
});

test('the relay start rule keeps the Desktop term, and a Codex source needs its Bridge; nothing without it', () => {
  const desktop = [{ enabled: true, provider: 'claude-desktop-code' }];
  const codex = [{ enabled: true, provider: 'codex' }];
  const offCodex = [{ enabled: false, provider: 'codex' }];
  const openCode = [{ enabled: true, provider: 'opencode' }];
  assert.equal(phoneMessageSource(desktop, false, false), true, 'a Desktop source covers the relay');
  assert.equal(phoneMessageSource(codex, false, true), true, 'a Codex source with the Bridge covers it');
  assert.equal(phoneMessageSource(codex, false, false), false, 'a Codex source alone needs the Bridge');
  assert.equal(phoneMessageSource(offCodex, false, true), false, 'a disabled Codex source is not coverage');
  assert.equal(phoneMessageSource([...codex, ...openCode], false, false), false, 'neither non-Desktop source alone covers it');
  assert.equal(phoneMessageSource([...desktop, ...codex], false, false), true, 'a Desktop source still covers it without the Codex Bridge');
});

test('a Desktop source and the Codex Bridge in one Claude home give one folder read and both inbox sets', async (t) => {
  const f = await fixture(t);
  // The Claude home that the Desktop source reads is also the Codex receiver's home (`CLAUDE_CONFIG_DIR` is not set; both fall
  // to `~/.claude`), so the one folder holds Desktop, `cli`, and `codex-asb-bridge` records.
  await mkdir(path.join(f.home, '.claude', 'sessions'), { recursive: true });
  const records = [
    { entrypoint: 'claude-desktop', hostSessionId: `local_${THREAD}`, messagingSocketPath: '/synthetic/desktop.sock' },
    { entrypoint: 'codex-asb-bridge', sessionId: THREAD, messagingSocketPath: '/synthetic/codex.sock' },
  ];
  const local = { id: `claude-desktop-code:local_${THREAD}`, externalId: `local_${THREAD}`, provider: 'claude-desktop-code', surface: 'app',
    sourceId: 'claude-desktop-code', title: 'Desktop', updatedAtMs: later(1000) };
  const live = await server(t, { home: f.home, rows: [codexRow({ dataDir: f.dataDir }), local], inboxRecords: records });
  const before = await live.rowsOf();
  const desktop = before.find((row) => row.id === local.id);
  const codex = before.find((row) => row.id === `codex:${THREAD}`);
  assert.equal(codex.canMessage, true, 'the Codex Bridge record in the shared home counts');
  assert.equal(desktop.canMessage, true, 'the Desktop record in the same home counts');
});

test('the Codex chat route gives an ETag, a 304 for the same tag with no decompression, and a 200 for a change or the query', { skip: !zlib.zstdCompressSync && 'Node has no zstd (before 22.15)' }, async (t) => {
  const f = await fixture(t);
  // A compressed log: the tag comes from the `.zst` file, so a 200 after a 304 would show a decompression.
  const plain = path.join(f.dataDir, 'sessions', `rollout-${THREAD}.jsonl`);
  const compressed = (text) => zlib.zstdCompressSync(text);
  await writeFile(`${plain}.zst`, compressed([userMessage(1, 'A prompt.'), agentMessage(2, 'A reply.')]
    .map((record) => JSON.stringify(record)).join('\n') + '\n'));
  seedThread(f.databasePath, THREAD, plain);
  const row = codexRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row] });
  const { decompressions } = await import('../src/codex-chat.mjs').then((module) => module.getCodexChatStats());
  const first = await live.chatRaw(row.id);
  assert.equal(first.status, 200);
  assert.match(first.etag, /^W\/"[\w-]{22}-30-0"$/);
  assert.equal(JSON.stringify(first.body).includes(plain), false, 'no path in the body');
  assert.equal(first.etag.includes(THREAD), false, 'no session ID in the tag');
  assert.deepEqual(first.body.turns.map((turn) => turn.text), ['A prompt.', 'A reply.']);
  // The same tag: 304 with no body and no read.
  const afterFirst = await import('../src/codex-chat.mjs').then((module) => module.getCodexChatStats());
  const same = await live.chatRaw(row.id, { ifNoneMatch: first.etag });
  assert.deepEqual([same.status, same.etag, same.body], [304, first.etag, null]);
  const afterSame = await import('../src/codex-chat.mjs').then((module) => module.getCodexChatStats());
  assert.equal(afterSame.decompressions, afterFirst.decompressions, 'the 304 decompressed nothing');
  assert.ok(afterFirst.decompressions > decompressions);
  // A changed file (a new mtime and size): a new tag and a 200.
  await sleep(10);
  await writeFile(`${plain}.zst`, compressed([userMessage(1, 'A prompt.'), agentMessage(2, 'A reply.'), userMessage(3, 'A third prompt.')]
    .map((record) => JSON.stringify(record)).join('\n') + '\n'));
  const changed = await live.chatRaw(row.id, { ifNoneMatch: first.etag });
  assert.equal(changed.status, 200);
  assert.notEqual(changed.etag, first.etag);
  assert.deepEqual(changed.body.turns.map((turn) => turn.text), ['A prompt.', 'A reply.', 'A third prompt.']);
  // Another limit or tools: a 200 with its own tag, even with the old tag sent.
  const limited = await live.chatRaw(row.id, { query: '?limit=1', ifNoneMatch: changed.etag });
  assert.equal(limited.status, 200);
  assert.match(limited.etag, /-1-0"$/);
  assert.deepEqual(limited.body.turns.map((turn) => turn.text), ['A third prompt.']);
  const withTools = await live.chatRaw(row.id, { query: '?tools=1', ifNoneMatch: changed.etag });
  assert.equal(withTools.status, 200);
  assert.match(withTools.etag, /-30-1"$/);
});


test('Codex cursors survive appends but reject bad, replaced, or truncated rollouts', async (t) => {
  const f = await fixture(t);
  const file = path.join(f.dataDir, 'sessions', `rollout-${THREAD}.jsonl`);
  const records = Array.from({ length: 75 }, (_, i) => JSON.stringify(userMessage(1, `Turn ${i + 1}`))).join('\n') + '\n';
  await writeFile(file, records);
  seedThread(f.databasePath, THREAD, file);
  const row = codexRow({ dataDir: f.dataDir });
  const live = await server(t, { home: f.home, rows: [row] });
  const first = await live.chatRaw(row.id);
  assert.ok(first.body.older);
  const query = `?before=${encodeURIComponent(first.body.older)}`;
  await appendFile(file, Array.from({ length: 5 }, (_, index) => JSON.stringify(userMessage(2, `Turn ${index + 76}`))).join('\n') + '\n');
  const newest = await live.chatRaw(row.id, { ifNoneMatch: first.etag });
  assert.notEqual(newest.etag, first.etag);
  assert.equal(newest.body.turns.at(-1).text, 'Turn 80');
  const older = await live.chatRaw(row.id, { query, ifNoneMatch: first.etag });
  assert.deepEqual([older.status, older.etag, older.body.turns[0].text, older.body.turns.at(-1).text], [200, null, 'Turn 16', 'Turn 45']);
  for (const query of ['?before=bad', '?before=%0A', '?before=a&before=b']) {
    const bad = await live.chatRaw(row.id, { query });
    assert.deepEqual([bad.status, bad.body], [400, { error: 'Invalid chat cursor.' }]);
  }
  await truncate(file, Buffer.byteLength(records.slice(0, records.lastIndexOf('\n', records.length - 2) + 1)));
  const truncated = await live.chatRaw(row.id, { query });
  assert.deepEqual([truncated.status, truncated.body], [400, { error: 'Invalid chat cursor.' }]);
  await writeFile(`${file}.new`, records);
  await rename(`${file}.new`, file);
  const replaced = await live.chatRaw(row.id, { query });
  assert.deepEqual([replaced.status, replaced.body], [400, { error: 'Invalid chat cursor.' }]);
});
