// P2b: the member capability flag, the device of a member answer, the member chat, and the member composer. Made-up data only; every
// path is injected (temp HOME/XDG, a made-up group, made-up transcripts). The two-engine test uses real mutual TLS on 127.0.0.x.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, readdir, rm, stat, utimes, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { AGY_NO_FORM } from '../src/antigravity-data.mjs';
import { AppSourceRegistry } from '../src/app-sources.mjs';
import { checkedApproval, checkedQuestions, createClaudeQuestions } from '../src/claude-questions.mjs';
import { useClaudeQuestionText } from '../src/claude-data.mjs';
import { validChatReply } from '../src/claude-chat.mjs';
import { createMachineGroup, groupPath, saveGroup } from '../src/machine-group.mjs';
import { EXPORT_FIELDS, exportBody, exportLocalSessions, mergePeerRows, peerRequest, validExport } from '../src/machine-peers.mjs';
import { MAX_FILE_BYTES } from '../src/phone-files.mjs';
import { createPhoneGateway, phoneSettingsPath, phoneTlsDir } from '../src/phone-gateway.mjs';
import { buildSwitchboardDashboard, CLAUDE_QUESTION, createSwitchboardServer, MEMBER_PHONE_CHAT, MEMBER_PHONE_MESSAGE, NEXT_STEP } from '../src/switchboard.mjs';
import { freePort, phoneSessionId, fakeTimers, tlsTest } from './helpers.mjs';


const TOKEN = 'c'.repeat(64);
const MACHINE = '0123456789abcdef';
const MEMBER = 'b'.repeat(16);
const SCOPE = 'ab'.repeat(16);
const CLI = '11111111-1111-4111-8111-111111111111';
const LOCAL = `local_${CLI}`;
const REQUEST_ID = createHash('sha256').update(`next-step\0${CLI}\0wrap-1`).digest('hex').slice(0, 32);
const memberRow = (machineId) => `m:${machineId}:claude-desktop-code:${LOCAL}`;
const device = { id: 'phone-1', name: 'Pixel 9' };

const desktopRow = (extra = {}) => ({ id: `claude-desktop-code:${LOCAL}`, externalId: LOCAL, provider: 'claude-desktop-code',
  providerLabel: 'Claude Desktop Code', surface: 'app', source: 'claude-desktop-code', sourceId: 'claude-desktop-code', title: 'Synthetic',
  updatedAtMs: 1_000, cliSessionId: CLI, reference: `asb:1/${MACHINE}/claude-desktop-code/${SCOPE}/claude-local:${LOCAL}`, ...extra });
const card = { kind: 'next-step', requestId: REQUEST_ID, live: true, appActions: [],
  questions: [{ question: 'Go on?', header: '', options: [{ label: 'Go on', description: '' }], multiSelect: false, allowOther: true }] };

// A made-up Desktop transcript for the P1 chat reader and the next-step card.
async function transcript(t, name = 'chat') {
  const home = await mkdtemp(path.join(os.tmpdir(), `asb-p2b-${name}-`));
  t.after(() => rm(home, { recursive: true, force: true }));
  const projectsDir = path.join(home, 'projects');
  const folder = path.join(projectsDir, 'project');
  await mkdir(folder, { recursive: true });
  await writeFile(path.join(folder, `${CLI}.jsonl`), `${JSON.stringify({ type: 'user', timestamp: '2026-11-28T00:00:01.000Z',
    message: { content: 'Synthetic prompt.' } })}\n${JSON.stringify({ type: 'assistant', timestamp: '2026-11-28T00:00:02.000Z',
    message: { id: 'm1', content: [{ type: 'text', text: 'Synthetic reply.' },
      { type: 'tool_use', id: 'b1', name: 'Bash', input: { command: 'echo SYNTHETIC', description: 'Synthetic check' } }] } })}\n`
  + `${JSON.stringify({ type: 'user', timestamp: '2026-11-28T00:00:03.000Z',
    message: { content: [{ type: 'tool_result', tool_use_id: 'b1', content: 'Synthetic output' }] } })}\n`);
  return { home, projectsDir };
}

// One made-up member engine: a local Desktop row with a card, a relay that records each frame, and the P2b server methods.
async function memberServer(t, options = {}) {
  const { projectsDir } = await transcript(t, 'member');
  // Contract H1: a caller can give its own rows (a Claude Code CLI row); else the Desktop row with a card.
  const rows = options.rows ?? null;
  // The live-inbox read resolves <projectsDir parent>/sessions with realpath, so it must exist for a `cli` record to count.
  if (options.liveInbox) await mkdir(path.join(path.dirname(projectsDir), 'sessions'), { recursive: true });
  const state = { sendText: options.sendText !== false, message: options.message !== false, relay: true, bind: true };
  const frames = [];
  const machineRelay = {
    running: () => state.relay,
    deliverBoundPhone: async (binding, sender, message) => {
      await new Promise((resolve) => setImmediate(resolve));
      if (binding.msgId !== message.msgId) return { outcome: 'not-sent', reason: 'target-changed' };
      frames.push({ sender, message });
      return { outcome: 'submitted' };
    },
  };
  const server = createSwitchboardServer({ sourceToken: TOKEN, pendingStatePath: false, palettePath: '', dashboardWatchPaths: [],
    answerEnabled: () => state.sendText, phonePaired: async () => true, messageReady: () => state.message,
    phoneGateway: { sendTextReady: () => state.sendText, messageReady: () => state.message },
    machineIdentity: () => ({ machineId: MACHINE, machineName: 'member' }), referenceScopes: () => () => SCOPE, machineRelay,
    readClaudeRegistryFolder: async () => options.registry ?? [{ entrypoint: 'claude-desktop', hostSessionId: LOCAL, messagingSocketPath: '/synthetic.sock' }],
    bindMemberTarget: async (request) => state.bind ? { apiVersion: 1, ok: true, pid: process.pid, binding: { registryHome: '/synthetic/sessions',
      runtimeSessionId: '22222222-2222-4222-8222-222222222222', pid: 4242, procStart: '100', messagingSocketPath: '/synthetic.sock',
      msgId: request?.msgId ?? REQUEST_ID, hostSessionId: LOCAL, expiresAtMs: Date.now() + 10_000 } } : { ok: false, code: 'not-live' },
    readSources: async () => [{ id: 'claude-desktop-code', provider: 'claude-desktop-code', enabled: true, projectsDir }],
    loadDashboard: async ({ machine } = {}) => {
      const built = buildSwitchboardDashboard(rows ?? [desktopRow()], [], Date.now(), machine ?? { machineId: MACHINE, machineName: 'member' });
      if (!rows) Object.defineProperty(built.threads[0], NEXT_STEP, { value: { ...card } });
      return built;
    } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  return { server, state, frames };
}

function oldCheckedPhoneRequest44(value) {
  if (typeof value?.requestId !== 'string' || !/^[0-9a-f]{32}$/.test(value.requestId)) return null;
  const { kind, requestId } = value;
  if (kind === 'question') {
    const questions = checkedQuestions(value.questions);
    if (questions) return { kind, requestId, questions };
  } else if (kind === 'approval') {
    const approval = checkedApproval(value.approval);
    if (approval) return { kind, requestId, approval };
  } else if (kind === 'next-step') {
    if (typeof value.live !== 'boolean') return null;
    if (value.unavailable !== undefined && (typeof value.unavailable !== 'string' || value.unavailable.length > 200)) return null;
    if (!Array.isArray(value.appActions) || value.appActions.length > 8
      || !value.appActions.every((label) => typeof label === 'string' && [...label].length >= 1 && [...label].length <= 200)) return null;
    const questions = checkedQuestions(value.questions);
    return questions ? { kind: 'next-step', requestId: value.requestId, questions, live: value.live, appActions: value.appActions,
      ...(value.unavailable !== undefined ? { unavailable: value.unavailable } : {}) } : null;
  }
  return null;
}
// The 0057624 (ASB 1.20.0, main before 2026-12-04) validExport, copied from `git show 0057624:src/machine-peers.mjs`: the rule of a
// home from before a row could carry `phoneQuestion`. Its checkedPhoneRequest is the f44b1df rule above (the same checks).
function validExport120(value, member) {
  const BOOLEAN = (item) => typeof item === 'boolean';
  const NUMBER = (item) => typeof item === 'number' && Number.isFinite(item);
  const fields = (item, names) => item !== null && typeof item === 'object' && !Array.isArray(item)
    && Object.keys(item).sort().join(',') === [...names].sort().join(',');
  const MESSAGE_FIELDS = new Set(['canMessage', 'messageReason']);
  const OPTIONAL_FIELDS = new Set(['model', 'effort']);
  const pick = (row) => Object.fromEntries(Object.keys(EXPORT_FIELDS).filter((key) => row[key] !== undefined && !MESSAGE_FIELDS.has(key)
    && !(OPTIONAL_FIELDS.has(key) && !EXPORT_FIELDS[key](row[key])))
    .map((key) => [key, typeof row[key] === 'string' ? row[key].toWellFormed() : row[key]]));
  if (!value || typeof value !== 'object' || value.api !== 1 || value.machineId !== member.machineId || !Array.isArray(value.rows)
    || value.rows.length > 5000 || !value.keys || typeof value.keys !== 'object' || Array.isArray(value.keys) || !Array.isArray(value.incoming)) return null;
  const rows = value.rows.filter((row) => row && typeof row === 'object' && typeof row.id === 'string' && row.id && row.id.length <= 512
    && Object.keys(EXPORT_FIELDS).every((key) => MESSAGE_FIELDS.has(key) || OPTIONAL_FIELDS.has(key)
      || row[key] === undefined || EXPORT_FIELDS[key](row[key]))).map((row) => {
    const phoneRequest = oldCheckedPhoneRequest44(row.phoneRequest);
    return { ...pick(row), ...(BOOLEAN(row.canMessage) ? { canMessage: row.canMessage } : {}),
      ...(['unsupported', 'not-live', 'relay'].includes(row.messageReason) ? { messageReason: row.messageReason } : {}),
      ...(row.chat === true ? { chat: true } : {}),
      ...(phoneRequest ? { phoneRequest } : {}) };
  });
  const ids = new Set(rows.map((row) => row.id));
  const keys = Object.fromEntries(Object.entries(value.keys).filter(([id, list]) => ids.has(id) && Array.isArray(list))
    .map(([id, list]) => [id, list.filter((key) => typeof key === 'string' && key && key.length <= 300).slice(0, 64)]));
  const incoming = value.incoming.filter((message) => message && ids.has(message.to) && typeof message.from === 'string'
    && message.from && message.from.length <= 300 && NUMBER(message.atMs)).slice(0, 500)
    .map(({ to, from, atMs }) => ({ to, from, atMs }));
  const phoneAnswers = value.phoneAnswers && BOOLEAN(value.phoneAnswers.approve) && BOOLEAN(value.phoneAnswers.recent)
    ? { approve: value.phoneAnswers.approve, recent: value.phoneAnswers.recent } : null;
  const messages = value.phoneMessages;
  const phoneMessages = fields(messages, ['api', 'device', 'chat', 'message']) && messages.api === 1
    && BOOLEAN(messages.device) && BOOLEAN(messages.chat) && BOOLEAN(messages.message)
    ? { api: 1, device: messages.device, chat: messages.chat, message: messages.message } : null;
  const phoneTools = value.phoneTools === true;
  return { refreshIntervalMs: value.refreshIntervalMs === 2_000 ? 2_000 : 5_000, rows, keys, incoming,
    ...(phoneAnswers ? { phoneAnswers } : {}), ...(phoneMessages ? { phoneMessages } : {}), ...(phoneTools ? { phoneTools } : {}) };
}

test('the member flag: exact shape only, its own switches, a paired phone, and a new etag on a switch change', () => {
  const self = { machineId: MEMBER, name: 'member' };
  const exported = exportLocalSessions({ threads: [desktopRow({ canMessage: true })], messages: [] }, self, 1_000);
  // The plain export never carries the flag or the message row fields.
  assert.equal(JSON.stringify(exported).includes('phoneMessages'), false);
  assert.equal(JSON.stringify(exported).includes('canMessage'), false);
  // The flag is part of the tag base: a switch change gives a new etag, an unchanged flag keeps it.
  const flags = (chat, message) => ({ api: 1, device: true, chat, message });
  const tag = (value) => exportBody({ ...exported, ...(value ? { phoneMessages: value } : {}) }).etag;
  assert.notEqual(tag(flags(true, false)), tag(flags(false, false)));
  assert.notEqual(tag(flags(true, true)), tag(flags(true, false)));
  assert.equal(tag(flags(true, false)), tag(flags(true, false)));
  assert.notEqual(tag(null), tag(flags(false, false)));
  // validExport keeps only the exact shape; anything else drops only the flag, never a row or the export.
  const value = { ...exported, phoneMessages: flags(true, true) };
  assert.deepEqual(validExport(value, { machineId: MEMBER }).phoneMessages, flags(true, true));
  for (const bad of [{ api: 2, device: true, chat: true, message: true }, { api: 1, device: true, chat: true },
    { api: 1, device: true, chat: true, message: 'yes' }, { api: 1, device: true, chat: 1, message: true },
    { ...flags(true, true), extra: 1 }, null, 'x', []]) {
    const kept = validExport({ ...value, phoneMessages: bad }, { machineId: MEMBER });
    assert.equal(kept.phoneMessages, undefined, JSON.stringify(bad));
    assert.deepEqual(kept.rows.map((row) => row.id), exported.rows.map((row) => row.id));
  }
});

test('the member export has phoneTools as a top-level flag, never a phoneMessages key', () => {
  const self = { machineId: MEMBER, name: 'member' };
  const exported = exportLocalSessions({ threads: [desktopRow()], messages: [] }, self, 1_000);
  const value = { ...exported, phoneMessages: { api: 1, device: true, chat: true, message: true }, phoneTools: true };
  // The flag is top-level; phoneMessages keeps its exact four keys.
  assert.equal(value.phoneTools, true);
  assert.deepEqual(Object.keys(value.phoneMessages), ['api', 'device', 'chat', 'message']);
  const kept = validExport(value, { machineId: MEMBER });
  assert.equal(kept.phoneTools, true);
  assert.deepEqual(kept.phoneMessages, { api: 1, device: true, chat: true, message: true });
  assert.deepEqual(kept.rows.map((row) => row.id), exported.rows.map((row) => row.id));
  // Only boolean true stays; any other value drops only the flag.
  for (const bad of [false, 1, 'true', null, {}]) {
    const dropped = validExport({ ...value, phoneTools: bad }, { machineId: MEMBER });
    assert.equal('phoneTools' in dropped, false, JSON.stringify(bad));
    assert.deepEqual(dropped.phoneMessages, value.phoneMessages);
    assert.deepEqual(dropped.rows.map((row) => row.id), exported.rows.map((row) => row.id));
  }
});

test('the group sessions reply carries the flag from the member switches and a paired phone in the group', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-p2b-flag-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const switches = { sendText: true, message: false };
  const gateway = { credentials: async () => ({ key: '', cert: '', fingerprint: 'a'.repeat(64) }), identity: async () => MACHINE,
    status: async () => ({ running: false }), devices: async () => [], answerReady: () => true, approveReady: () => false,
    sendTextReady: () => switches.sendText, messageReady: () => switches.message };
  const server = { dashboardForRequest: async () => ({ threads: [] }) };
  const file = path.join(home, 'group.json');
  const phones = [{ deviceId: 'a'.repeat(12), name: 'Phone', tokenHash: 'f'.repeat(64), addedBy: MACHINE, addedAtMs: 1 }];
  const self = { machineId: MACHINE, name: 'apc' };
  await saveGroup(file, { schema: 1, groupId: '0123456789abcdef', self,
    members: [{ machineId: MACHINE, name: 'apc', certFingerprint: MACHINE + 'f'.repeat(48), addresses: [{ kind: 'lan', address: '192.168.1.10' }],
      port: 4630, addedBy: MACHINE, addedAtMs: 1 }], removed: [], phones, removedPhones: [] });
  const group = createMachineGroup({ file, gateway: () => gateway, server: () => server, timers: { setTimeout: () => ({ unref() {} }), clearTimeout: () => {} },
    now: () => 1_000, hostName: 'apc', log: () => {}, request: async () => ({ status: 503, body: null }) });
  t.after(() => group.stop());
  await group.start();
  group.merge(await server.dashboardForRequest());
  const first = JSON.parse((await group.peer.sessions('')).body);
  assert.deepEqual(first.phoneMessages, { api: 1, device: true, chat: true, message: false });
  // A switch change gives a new etag (the flag is in the tag base), and the reply has the new flag.
  const etag = (await group.peer.sessions('')).etag;
  switches.message = true;
  const next = await group.peer.sessions('');
  assert.deepEqual(JSON.parse(next.body).phoneMessages, { api: 1, device: true, chat: true, message: true });
  assert.notEqual(next.etag, etag);
  assert.equal((await group.peer.sessions(next.etag)).status, 304);
  // sendText off: chat false, message still true.
  switches.sendText = false;
  assert.deepEqual(JSON.parse((await group.peer.sessions('')).body).phoneMessages, { api: 1, device: true, chat: false, message: true });
  // No paired phone in the group: no flag at all.
  await saveGroup(file, { schema: 1, groupId: '0123456789abcdef', self,
    members: [{ machineId: MACHINE, name: 'apc', certFingerprint: MACHINE + 'f'.repeat(48), addresses: [{ kind: 'lan', address: '192.168.1.10' }],
      port: 4630, addedBy: MACHINE, addedAtMs: 1 }], removed: [], phones: [], removedPhones: [] });
  await group.stop();
  const alone = createMachineGroup({ file, gateway: () => gateway, server: () => server, timers: { setTimeout: () => ({ unref() {} }), clearTimeout: () => {} },
    now: () => 1_000, hostName: 'apc', log: () => {}, request: async () => ({ status: 503, body: null }) });
  t.after(() => alone.stop());
  await alone.start();
  alone.merge(await server.dashboardForRequest());
  assert.equal(JSON.parse((await alone.peer.sessions('')).body).phoneMessages, undefined);
});

test('the answer passes a device as the headers would; the peer body takes both shapes and 400 for a bad device', async (t) => {
  const f = await memberServer(t);
  const answers = [{ selected: ['Go on'] }];
  // No device: the loopback frame.
  assert.deepEqual(await f.server.answerLocalThread(`claude-desktop-code:${LOCAL}`, { requestId: REQUEST_ID, answers }),
    { status: 200, body: { answered: true } });
  assert.equal(f.frames.at(-1).message.text, 'Go on');
  assert.equal(f.frames.at(-1).sender.sessionId, phoneSessionId('loopback'));
  // With a device (a fresh server: the once mark of the first answer stays 10 minutes): its ID in the Phone session ID.
  const withDevice = await memberServer(t);
  assert.deepEqual(await withDevice.server.answerLocalThread(`claude-desktop-code:${LOCAL}`, { requestId: REQUEST_ID, answers }, device),
    { status: 200, body: { answered: true } });
  assert.equal(withDevice.frames.at(-1).message.text, 'Go on');
  assert.equal(withDevice.frames.at(-1).sender.sessionId, phoneSessionId(device.id));
});

test('the group answer body has the device only with the member flag; else exactly threadId and answer', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-p2b-answer-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const sent = [];
  const sessions = (flag) => ({ ...exportLocalSessions({ threads: [], messages: [] }, { machineId: MEMBER, name: 'member' }, 1_000),
    ...(flag ? { phoneMessages: flag } : {}) });
  const gateway = { credentials: async () => ({ key: '', cert: '', fingerprint: 'a'.repeat(64) }), identity: async () => MACHINE,
    status: async () => ({ running: false }), devices: async () => [] };
  const server = { answerLocalThread: async (threadId, body) => ({ status: 200, body: { answered: true } }) };
  const pending = [];
  const timers = { setTimeout: (run, ms) => { const handle = { run, ms, unref() {} }; pending.push(handle); return handle; },
    clearTimeout: (handle) => { const at = pending.indexOf(handle); if (at >= 0) pending.splice(at, 1); } };
  let flag = { api: 1, device: true, chat: true, message: true };
  const pollSessions = async () => {
    for (let round = 0; round < 3; round += 1) {
      const handle = pending.findLast((item) => [2_000, 5_000, 10_000].includes(item.ms));
      if (!handle) break;
      pending.splice(pending.indexOf(handle), 1);
      handle.run();
      for (let turn = 0; turn < 20; turn += 1) await new Promise((resolve) => setImmediate(resolve));
    }
  };
  let answerReply = { status: 200, body: { answered: true } };
  const request = async (options) => {
    if (options.path === '/peer/v1/sessions') return { status: 200, etag: `"${JSON.stringify(flag)}"`, body: sessions(flag) };
    if (options.path === '/peer/v1/hello') return { status: 200, body: { machineId: MEMBER } };
    sent.push(options);
    return answerReply;
  };
  const self = { machineId: MACHINE, name: 'apc' };
  const member = { machineId: MEMBER, name: 'member', certFingerprint: MEMBER + 'e'.repeat(48), addresses: [{ kind: 'lan', address: '192.168.1.20' }],
    port: 4630, addedBy: MACHINE, addedAtMs: 2 };
  await saveGroup(path.join(home, 'group.json'), { schema: 1, groupId: '0123456789abcdef', self,
    members: [{ ...self, certFingerprint: MACHINE + 'f'.repeat(48), addresses: [{ kind: 'lan', address: '192.168.1.10' }], port: 4630,
      addedBy: MACHINE, addedAtMs: 1 }, member], removed: [], phones: [{ deviceId: 'a'.repeat(12), name: 'Phone', tokenHash: 'f'.repeat(64),
      addedBy: MACHINE, addedAtMs: 1 }], removedPhones: [] });
  const group = createMachineGroup({ file: path.join(home, 'group.json'), gateway: () => gateway, server: () => server, timers, now: () => 1_000,
    hostName: 'apc', log: () => {}, request });
  t.after(() => group.stop());
  await group.start();
  await pollSessions();
  const thread = { id: `m:${MEMBER}:claude-desktop-code:${LOCAL}`, machineId: MEMBER };
  // With the flag: the body has threadId, answer, and device.
  assert.deepEqual(await group.answerMember(thread, { requestId: REQUEST_ID, answers: [] }, device), { status: 200, body: { answered: true } });
  assert.deepEqual(sent.at(-1).body, { threadId: `claude-desktop-code:${LOCAL}`, answer: { requestId: REQUEST_ID, answers: [] }, device });
  // Without the flag: exactly threadId and answer, with no device key.
  flag = null;
  await pollSessions();
  assert.deepEqual(await group.answerMember(thread, { requestId: REQUEST_ID, answers: [] }, device), { status: 200, body: { answered: true } });
  assert.deepEqual(Object.keys(sent.at(-1).body).sort(), ['answer', 'threadId']);
  answerReply = { status: 409, body: { error: 'This session cannot take typing from the phone. Send it on the PC.' } };
  assert.deepEqual(await group.answerMember(thread, { requestId: REQUEST_ID, answers: [] }, device), answerReply);
  // A member agy question with no answer form keeps its reason, not the closed text.
  answerReply = { status: 409, body: { error: AGY_NO_FORM } };
  assert.deepEqual(await group.answerMember(thread, { requestId: REQUEST_ID, answers: [] }, device), answerReply);
  // The peer route takes `{ threadId, answer }` and `{ threadId, answer, device }`; a bad device is 400.
  const peer = async (value) => group.peer.answer(value);
  assert.deepEqual(await peer({ threadId: `claude-desktop-code:${LOCAL}`, answer: {} }), { status: 200, body: { answered: true } });
  assert.deepEqual(await peer({ threadId: `claude-desktop-code:${LOCAL}`, answer: {}, device }), { status: 200, body: { answered: true } });
  for (const bad of [{ threadId: `claude-desktop-code:${LOCAL}`, answer: {}, device: { id: 'bad id!', name: 'x' } },
    { threadId: `claude-desktop-code:${LOCAL}`, answer: {}, device: { id: 'a' } },
    { threadId: `claude-desktop-code:${LOCAL}`, answer: {}, device: { id: 'a', name: 'x', extra: 1 } },
    { threadId: `claude-desktop-code:${LOCAL}`, answer: {}, extraneous: 1 }]) {
    assert.deepEqual(await peer(bad), { status: 400, body: { error: 'Invalid answer.' } }, JSON.stringify(bad));
  }
});

test('the answer peer body takes a device only with a string name: a bad name is 400 Invalid answer, never a throw', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-p2b-answer-device-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const calls = [];
  const gateway = { credentials: async () => ({ key: '', cert: '', fingerprint: 'a'.repeat(64) }), identity: async () => MACHINE,
    status: async () => ({ running: false }), devices: async () => [] };
  const server = { answerLocalThread: async (threadId, body, given) => { calls.push({ threadId, body, given }); return { status: 200, body: { answered: true } }; } };
  await saveGroup(path.join(home, 'group.json'), { schema: 1, groupId: '0123456789abcdef', self: { machineId: MACHINE, name: 'apc' },
    members: [{ machineId: MACHINE, name: 'apc', certFingerprint: MACHINE + 'f'.repeat(48), addresses: [{ kind: 'lan', address: '192.168.1.10' }],
      port: 4630, addedBy: MACHINE, addedAtMs: 1 }], removed: [], phones: [], removedPhones: [] });
  const group = createMachineGroup({ file: path.join(home, 'group.json'), gateway: () => gateway, server: () => server,
    timers: { setTimeout: () => ({ unref() {} }), clearTimeout: () => {} }, now: () => 1_000, hostName: 'apc', log: () => {},
    request: async () => ({ status: 503, body: null }) });
  t.after(() => group.stop());
  await group.start();
  const answer = (name) => ({ threadId: `claude-desktop-code:${LOCAL}`, answer: {}, device: { id: 'a', name } });
  // A good name goes on to the answer route with the device; a name of 256 code points is the limit.
  assert.deepEqual(await group.peer.answer(answer('Pixel 9')), { status: 200, body: { answered: true } });
  assert.deepEqual(calls.at(-1).given, { id: 'a', name: 'Pixel 9' });
  assert.deepEqual(await group.peer.answer(answer('x'.repeat(256))), { status: 200, body: { answered: true } });
  // A non-string name, a control character, 257 code points, a bad ID, or a key: 400 and nothing reaches the answer route.
  const count = calls.length;
  for (const name of [null, 5, {}, ['a'], 'bell\x07', 'x'.repeat(257)]) {
    assert.deepEqual(await group.peer.answer(answer(name)), { status: 400, body: { error: 'Invalid answer.' } }, JSON.stringify(name));
  }
  for (const value of [{ id: 'bad id!', name: 'x' }, { id: 'a' }, { id: 'a', name: 'x', extra: 1 }, null, 'x']) {
    assert.deepEqual(await group.peer.answer({ threadId: `claude-desktop-code:${LOCAL}`, answer: {}, device: value }),
      { status: 400, body: { error: 'Invalid answer.' } }, JSON.stringify(value));
  }
  assert.equal(calls.length, count);
});

test('the member chat answers a local Desktop row only; the home forwards the P1 shape and its exact checks', async (t) => {
  const f = await memberServer(t);
  const chat = await f.server.chatMember(`claude-desktop-code:${LOCAL}`);
  assert.equal(chat.status, 200);
  assert.deepEqual([chat.body.api, chat.body.threadId, chat.body.more], [1, `claude-desktop-code:${LOCAL}`, false]);
  assert.deepEqual(chat.body.turns.map((turn) => turn.text), ['Synthetic prompt.', 'Synthetic reply.']);
  // A row that is not local Desktop: the peer body's 404 `Thread not found`.
  for (const id of ['unknown-id', 'codex:one']) {
    assert.deepEqual(await f.server.chatMember(id), { status: 404, body: { error: 'Thread not found' } }, id);
  }
  // The P1 reply shape: the known keys only, the caps, and fromPhone only as boolean true.
  // Every P1 turn has `cut` (the reader cuts the peer text too); `fromPhone` is the optional one.
  const ok = { api: 1, threadId: 'x', more: false, turns: [{ role: 'user', text: 'a', atMs: 1, cut: false },
    { role: 'assistant', text: 'b', atMs: 2, cut: false }, { role: 'peer', name: 'Phone', text: 'c', atMs: 3, cut: false, fromPhone: true }] };
  assert.deepEqual(validChatReply(ok), ok);
  const bad = [
    { ...ok, extra: 1 }, { ...ok, api: 2 }, { ...ok, threadId: '' }, { ...ok, more: 'no' }, { ...ok, turns: {} },
    { ...ok, turns: [{ role: 'user', text: 1, atMs: 1, cut: false }] }, { ...ok, turns: [{ role: 'user', text: 'a', atMs: 'x', cut: false }] },
    { ...ok, turns: [{ role: 'user', text: 'a'.repeat(2001), atMs: 1, cut: false }] },
    { ...ok, turns: [{ role: 'peer', name: 'Phone', text: 'c', atMs: 3, cut: false, fromPhone: false }] },
    { ...ok, turns: [{ role: 'peer', name: 'Phone', text: 'c', atMs: 3, cut: false, fromPhone: 'true' }] },
    { ...ok, turns: [{ role: 'peer', name: 'Phone', text: 'c', atMs: 3, fromPhone: true }] },
    { ...ok, turns: Array.from({ length: 31 }, () => ({ role: 'user', text: 'a', atMs: 1, cut: false })) },
    { ...ok, turns: [{ ...ok.turns[0], extra: 1 }] },
  ];
  for (const value of bad) assert.equal(validChatReply(value), null, JSON.stringify(value).slice(0, 120));
});

test('the home asks the member with tools=1 only when the member exports phoneTools; else the old query', async (t) => {
  const { createAsbServer } = await import('../src/asb-server.mjs');
  const forwarded = [];
  const row = { id: 'm:0123456789abcdef:claude-desktop-code:local_x', machineId: '0123456789abcdef', provider: 'claude-desktop-code',
    surface: 'app', remote: true, title: 'Member', updatedAtMs: 1, chat: true };
  const serve = async (flag) => {
    const server = createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [], loadDashboard: async () => ({ threads: [row], providers: [] }),
      sendTextReady: () => true,
      machineGroup: { phoneTools: () => flag,
        fetchMember: async (machineId, route) => {
          forwarded.push([machineId, route]);
          return { status: 200, body: { api: 1, threadId: 'claude-desktop-code:local_x', more: false,
            turns: [{ role: 'user', text: 'Made-up turn.', atMs: 1, cut: false }] } };
        } } });
    await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
    t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
    return fetch(`http://127.0.0.1:${server.address().port}/api/threads/${encodeURIComponent(row.id)}/chat?tools=1`);
  };
  // The new member: the home adds `&tools=1`.
  assert.equal((await serve(true)).status, 200);
  assert.deepEqual(forwarded.at(-1), ['0123456789abcdef', '/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x&tools=1']);
  // An old member (no phoneTools): the exact old path.
  assert.equal((await serve(false)).status, 200);
  assert.deepEqual(forwarded.at(-1), ['0123456789abcdef', '/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x']);
  assert.equal(forwarded.at(-1)[1].includes('tools'), false);
  // No tools in the phone query: the old path even to a new member.
  const server = createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [], loadDashboard: async () => ({ threads: [row], providers: [] }),
    sendTextReady: () => true, machineGroup: { phoneTools: () => true,
      fetchMember: async (machineId, route) => { forwarded.push([machineId, route]);
        return { status: 200, body: { api: 1, threadId: 'claude-desktop-code:local_x', more: false,
          turns: [{ role: 'user', text: 'Made-up turn.', atMs: 1, cut: false }] } }; } } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  await (await fetch(`http://127.0.0.1:${server.address().port}/api/threads/${encodeURIComponent(row.id)}/chat`)).json();
  assert.deepEqual(forwarded.at(-1), ['0123456789abcdef', '/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x']);
});

test('the member chat route takes tools and gives the tool items; the text turns are the same', async (t) => {
  const f = await memberServer(t);
  const local = await f.server.chatMember(`claude-desktop-code:${LOCAL}`);
  assert.equal(local.body.turns.some((turn) => turn.role === 'tool'), false);
  const withTools = await f.server.chatMember(`claude-desktop-code:${LOCAL}`, { tools: true });
  assert.equal(withTools.status, 200);
  assert.deepEqual(withTools.body.turns.map((turn) => [turn.role, turn.name ?? turn.text, turn.label, turn.state]), [
    ['user', 'Synthetic prompt.', undefined, undefined],
    ['assistant', 'Synthetic reply.', undefined, undefined],
    ['tool', 'Bash', 'Synthetic check', 'done'],
  ]);
  assert.equal(JSON.stringify(withTools.body).includes('SYNTHETIC'), false);
  assert.deepEqual(await f.server.chatMember('unknown-id', { tools: true }), { status: 404, body: { error: 'Thread not found' } });
});

test('the gateway chat route forwards a member row only with the home sendText and the member chat flag', async (t) => {
  const { createAsbServer } = await import('../src/asb-server.mjs');
  const forwarded = [];
  const row = (chat) => ({ id: 'm:0123456789abcdef:claude-desktop-code:local_x', machineId: '0123456789abcdef', provider: 'claude-desktop-code',
    surface: 'app', remote: true, [MEMBER_PHONE_CHAT]: chat, title: 'Member', updatedAtMs: 1, ...(chat ? { chat: true } : {}) });
  const serve = async (sendText, chat) => {
    const server = createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [], loadDashboard: async () => ({ threads: [row(chat)], providers: [] }),
      sendTextReady: () => sendText,
      machineGroup: { fetchMember: async (machineId, route) => {
        forwarded.push([sendText, chat, machineId, route]);
        return { status: 200, body: { api: 1, threadId: 'claude-desktop-code:local_x', more: false,
          turns: [{ role: 'user', text: 'Made-up turn.', atMs: 1, cut: false }] } };
      } } });
    await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
    t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
    return fetch(`http://127.0.0.1:${server.address().port}/api/threads/${encodeURIComponent(row(chat).id)}/chat`, { headers: { 'x-asb-phone-device-id': 'phone' } });
  };
  // Both on: the home forwards to the member's thread and returns its reply.
  const ok = await serve(true, true);
  assert.equal(ok.status, 200);
  assert.deepEqual((await ok.json()).turns.map((turn) => turn.text), ['Made-up turn.']);
  assert.deepEqual(forwarded.at(-1), [true, true, '0123456789abcdef', '/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x']);
  // The home sendText off: 404 and nothing forwarded. The member chat flag off: 404 and nothing forwarded.
  for (const [sendText, chat] of [[false, true], [true, false]]) {
    const count = forwarded.length;
    const refused = await serve(sendText, chat);
    assert.deepEqual([refused.status, await refused.json()], [404, { error: 'No chat for this session.' }], `${sendText} ${chat}`);
    assert.equal(forwarded.length, count);
  }
});

test('a board caller sees and answers member requests with the home switches off; a phone and a local row keep the switches', async (t) => {
  const { createAsbServer } = await import('../src/asb-server.mjs');
  const memberQuestions = createClaudeQuestions();
  const localQuestions = createClaudeQuestions();
  const questions = [{ header: 'Steps', question: 'Which made-up steps?', multiSelect: true, allowOther: true,
    options: ['Lint', 'Test'].map((label) => ({ label, description: `Run ${label}.` })) }];
  const approvalBody = { kind: 'tool', title: 'Run a made-up command?', display: [{ label: 'Command', text: 'echo synthetic', mono: true }], note: false };
  const slot = { provider: 'claude', sessionKey: 'synthetic' };
  const question = memberQuestions.open({ ...slot, questions });
  const approval = memberQuestions.open({ ...slot, approval: approvalBody });
  const localQuestion = localQuestions.open({ ...slot, questions });
  const remoteId = memberRow(MEMBER);
  const remote = { id: remoteId, machineId: MEMBER, provider: 'claude-desktop-code', surface: 'app', remote: true, title: 'Member',
    updatedAtMs: 1, [CLAUDE_QUESTION]: memberQuestions.openRecords() };
  const local = { ...desktopRow(), [CLAUDE_QUESTION]: localQuestions.openRecords() };
  const forwarded = [];
  // The home answer and approve switches are off (the defaults).
  const server = createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [], claudeQuestions: localQuestions,
    loadDashboard: async () => ({ threads: [remote, local], providers: [] }),
    machineGroup: { answerMember: async (thread, body) => { forwarded.push([thread.id, body]); return { status: 200, body: { answered: true } }; } } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const phone = { 'x-asb-phone-device-id': 'phone-1' };
  const rows = async (headers = {}) => Object.fromEntries((await (await fetch(`${base}/api/dashboard?text=1`, { headers })).json()).threads
    .map((row) => [row.id, row]));
  const answer = async (id, body, headers = {}) => {
    const reply = await fetch(`${base}/api/threads/${encodeURIComponent(id)}/answer`, { method: 'POST',
      headers: { 'content-type': 'application/json', origin: base, ...headers }, body: JSON.stringify(body) });
    return [reply.status, await reply.json()];
  };
  const questionAnswer = { requestId: question.requestId, answers: [{ selected: ['Lint', 'Test'] }] };
  const allow = { requestId: approval.requestId, decision: 'allow' };
  // 1. The board gets the member row's question and approval with the phone fields.
  const board = await rows();
  const records = memberQuestions.openRecords();
  const record = (kind) => records.find((item) => item.kind === kind);
  assert.deepEqual(board[remoteId].question, { requestId: question.requestId, questions: record('question').questions });
  assert.deepEqual(board[remoteId].approval, { requestId: approval.requestId, ...record('approval').approval });
  assert.deepEqual(board[remoteId].question.questions.map((item) => item.options.map((option) => option.label)), [['Lint', 'Test']]);
  // 2. A phone caller with the home switches off gets neither, and its answers go nowhere.
  const phoneRows = await rows(phone);
  assert.deepEqual(['question' in phoneRows[remoteId], 'approval' in phoneRows[remoteId]], [false, false]);
  assert.deepEqual(await answer(remoteId, questionAnswer, phone), [409, { error: 'This question is closed.' }]);
  assert.deepEqual(await answer(remoteId, allow, phone), [409, { error: 'This question is closed.' }]);
  assert.equal(forwarded.length, 0);
  // 1. The board answers both; the member gets the exact bodies.
  assert.deepEqual(await answer(remoteId, questionAnswer), [200, { answered: true }]);
  assert.deepEqual(await answer(remoteId, allow), [200, { answered: true }]);
  assert.deepEqual(forwarded, [[remoteId, questionAnswer], [remoteId, allow]]);
  // The home still checks the body before it forwards.
  assert.deepEqual(await answer(remoteId, { requestId: question.requestId, answers: [{ selected: ['Deploy'] }] }), [400, { error: 'Invalid answer.' }]);
  assert.equal(forwarded.length, 2);
  // 3. A local row keeps today's rules for both callers: the record is listed, and the answer switch off closes the answer.
  assert.equal(board[local.id].question.requestId, localQuestion.requestId);
  assert.equal(phoneRows[local.id].question.requestId, localQuestion.requestId);
  const localAnswer = { requestId: localQuestion.requestId, answers: [{ selected: ['Lint'] }] };
  for (const headers of [{}, phone]) assert.deepEqual(await answer(local.id, localAnswer, headers), [409, { error: 'This question is closed.' }]);
  assert.equal(localQuestions.openRecords().length, 1);
});

test('the message peer body takes the same device rules: a non-string or bad name is 400 Invalid message', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-p2b-msg-device-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const calls = [];
  const gateway = { credentials: async () => ({ key: '', cert: '', fingerprint: 'a'.repeat(64) }), identity: async () => MACHINE,
    status: async () => ({ running: false }), devices: async () => [], messageReady: () => true, sendTextReady: () => true };
  const server = { messageMember: async (threadId, body, given) => { calls.push({ threadId, body, given }); return { status: 200, body: { sent: true } }; } };
  await saveGroup(path.join(home, 'group.json'), { schema: 1, groupId: '0123456789abcdef', self: { machineId: MACHINE, name: 'apc' },
    members: [{ machineId: MACHINE, name: 'apc', certFingerprint: MACHINE + 'f'.repeat(48), addresses: [{ kind: 'lan', address: '192.168.1.10' }],
      port: 4630, addedBy: MACHINE, addedAtMs: 1 }], removed: [], phones: [], removedPhones: [] });
  const group = createMachineGroup({ file: path.join(home, 'group.json'), gateway: () => gateway, server: () => server,
    timers: { setTimeout: () => ({ unref() {} }), clearTimeout: () => {} }, now: () => 1_000, hostName: 'apc', log: () => {},
    request: async () => ({ status: 503, body: null }) });
  t.after(() => group.stop());
  await group.start();
  const body = (deviceValue) => ({ threadId: `claude-desktop-code:${LOCAL}`, messageId: 'a'.repeat(32), text: 'Hello.', device: deviceValue });
  // A good device goes on to the server method.
  assert.deepEqual(await group.peer.message(body(device)), { status: 200, body: { sent: true } });
  assert.deepEqual(calls.at(-1).given, device);
  // A non-string or bad name, a bad ID, or a missing key: 400 and nothing reaches the server method.
  const count = calls.length;
  for (const name of [null, 5, {}, ['a'], 'bell\x07', 'x'.repeat(257)]) {
    assert.deepEqual(await group.peer.message(body({ id: 'a', name })), { status: 400, body: { error: 'Invalid message.' } }, JSON.stringify(name));
  }
  for (const value of [{ id: 'bad id!', name: 'x' }, { id: 'a' }, { id: 'a', name: 'x', extra: 1 }, null, 'x']) {
    assert.deepEqual(await group.peer.message(body(value)), { status: 400, body: { error: 'Invalid message.' } }, JSON.stringify(value));
  }
  assert.equal(calls.length, count);
});

test('the member message route takes a LOCAL row only: its own member row gives the P2 409 with no forward', async (t) => {
  // The member's own member row, with canMessage true and a group forwarder: the member path must not reach the third machine.
  const memberRow = { id: `m:${MEMBER}:claude-desktop-code:${LOCAL}`, machineId: MEMBER, provider: 'claude-desktop-code', surface: 'app',
    remote: true, [MEMBER_PHONE_MESSAGE]: true, canMessage: true, title: 'Member', updatedAtMs: 1 };
  const forwarded = [];
  const server = (await import('../src/asb-server.mjs')).createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [], messageReady: () => true,
    loadDashboard: async () => ({ providers: [], threads: [memberRow] }),
    machineGroup: { merge: (dashboard) => dashboard, sendPhoneMessage: async (...args) => { forwarded.push(args); return { status: 200, body: { sent: true } }; } } });
  const reply = await server.messageMember(memberRow.id, { messageId: 'a'.repeat(32), text: 'Hello.' }, device);
  assert.deepEqual(reply, { status: 409, body: { error: 'This session cannot get messages from the phone.' } });
  assert.deepEqual(forwarded, []);
});

test('the member composer runs the P2 checks with its own switch, inbox, relay, and once list', async (t) => {
  const f = await memberServer(t);
  const send = (text = 'Hello from the phone.', messageId = 'a'.repeat(32)) => f.server.messageMember(`claude-desktop-code:${LOCAL}`,
    { messageId, text }, device);
  for (const body of [{}, { messageId: 'A'.repeat(32), text: 'x' }, { messageId: 'a'.repeat(32) }, { messageId: 'a'.repeat(32), text: '' },
    { messageId: 'a'.repeat(32), text: 'bell\x07' }, { messageId: 'a'.repeat(32), text: 1 }]) {
    assert.deepEqual(await f.server.messageMember(`claude-desktop-code:${LOCAL}`, { messageId: body.messageId, text: body.text }, device),
      { status: 400, body: { error: 'Invalid message.' } }, JSON.stringify(body));
  }
  // 413 above 12,000 code points after trim.
  assert.deepEqual(await send(`  ${'🪁'.repeat(12_001)}  `), { status: 413, body: { error: 'The message is too long.' } });
  f.frames.length = 0;
  // 200: one frame with the device name, the Phone sender, and the text.
  assert.deepEqual(await send(), { status: 200, body: { sent: true } });
  assert.equal(f.frames.length, 1);
  assert.equal(f.frames[0].message.text, 'Hello from the phone.');
  assert.deepEqual(f.frames[0].sender, { machineId: MACHINE, sessionId: phoneSessionId(device.id), name: 'user', mode: 'unknown', agent: 'phone' });
  // The same messageId gives the stored 200 with no second frame.
  assert.deepEqual(await send(), { status: 200, body: { sent: true } });
  assert.equal(f.frames.length, 1);
  // Two concurrent POSTs with one ID: one 200, one in flight, one frame.
  const [one, two] = await Promise.all([send('x', 'd'.repeat(32)), send('x', 'd'.repeat(32))]);
  assert.deepEqual([one.status, two.status].sort(), [200, 409]);
  assert.equal([one, two].find((reply) => reply.status === 409).body.error, 'This message is being sent.');
  assert.equal(f.frames.length, 2);
  // One device can send 20 messages per minute. Another device has its own limit.
  for (let index = 0; index < 18; index += 1) assert.equal((await send('x', index.toString(16).padStart(32, '0'))).status, 200);
  assert.deepEqual(await send('x', 'f'.repeat(32)), { status: 429, body: { error: 'Too many messages. Try again in a minute.' } });
  assert.equal((await f.server.messageMember(`claude-desktop-code:${LOCAL}`, { messageId: 'e'.repeat(32), text: 'x' },
    { id: 'phone-2', name: 'Other' })).status, 200);
  // The switch off: 404 Route is not available.
  f.state.message = false;
  assert.deepEqual(await send('x', '1'.repeat(32)), { status: 404, body: { error: 'Route is not available.' } });
  f.state.message = true;
  // No live inbox: 409; no relay: 409 (fresh device IDs, so the per-device rate does not answer first).
  f.state.bind = false;
  assert.deepEqual(await f.server.messageMember(`claude-desktop-code:${LOCAL}`, { messageId: '2'.repeat(32), text: 'x' }, { id: 'phone-3', name: 'A' }),
    { status: 409, body: { error: 'Open the session on the PC to send a message.' } });
  f.state.bind = true;
  f.state.relay = false;
  assert.deepEqual(await f.server.messageMember(`claude-desktop-code:${LOCAL}`, { messageId: '2'.repeat(32), text: 'x' }, { id: 'phone-4', name: 'B' }),
    { status: 409, body: { error: 'Cannot send now: the ASB message relay is not running on the PC.' } });
});

test('the home maps a member message reply: exact 200, in-flight 409 -> 503, known texts kept, unknown -> 409, failure -> 503', async (t) => {
  const { createAsbServer } = await import('../src/asb-server.mjs');
  // A member row that can message; the member's answer is the case's body.
  let reply = { status: 200, body: { sent: true } };
  const calls = [];
  let slowMs = 0;
  const server = createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [],
    loadDashboard: async () => ({ providers: [], threads: [{ id: 'm:0123456789abcdef:claude-desktop-code:local_x', machineId: '0123456789abcdef',
      provider: 'claude-desktop-code', surface: 'app', remote: true, [MEMBER_PHONE_MESSAGE]: true, canMessage: true, title: 'Member', updatedAtMs: 1 }] }),
    messageReady: () => true,
    machineGroup: { sendPhoneMessage: async (thread, body, device) => {
      calls.push({ threadId: thread.id, body, device });
      if (slowMs) await new Promise((resolve) => setTimeout(resolve, slowMs));
      if (reply instanceof Error) throw reply;
      return reply;
    } } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const id = 'm:0123456789abcdef:claude-desktop-code:local_x';
  const send = (messageId, headers = {}) => fetch(`${base}/api/threads/${encodeURIComponent(id)}/message`, { method: 'POST',
    headers: { origin: base, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id,
      'x-asb-phone-device-name': encodeURIComponent(device.name), ...headers }, body: JSON.stringify({ messageId, text: 'Hello.' }) });
  // Each case uses its own device ID to keep the rate checks independent.
  let deviceNumber = 0;
  const expect = async (answer, status, error) => {
    reply = answer;
    deviceNumber += 1;
    const response = await send(String(deviceNumber).padStart(32, '0'),
      { 'x-asb-phone-device-id': `map-${deviceNumber}`, 'x-asb-phone-device-name': 'Pixel' });
    const body = await response.json();
    assert.deepEqual([response.status, body], [status, error], JSON.stringify(answer));
  };
  // No proof header: the forward has the member thread ID, the text, and the device.
  reply = { status: 200, body: { sent: true } };
  const sent = await send('a'.repeat(32));
  assert.deepEqual([sent.status, await sent.json()], [200, { sent: true }]);
  assert.deepEqual(calls.at(-1).body, { messageId: 'a'.repeat(32), text: 'Hello.' });
  assert.deepEqual(calls.at(-1).device, device);
  assert.equal(calls.at(-1).threadId, id);
  // 200 with any other body is the 503.
  await expect({ status: 200, body: { sent: 'yes' } }, 503, { error: 'Not confirmed. Try again: the session gets it only once.' });
  await expect({ status: 200, body: { sent: true, extra: 1 } }, 503, { error: 'Not confirmed. Try again: the session gets it only once.' });
  // The member in-flight 409 is the 503, not a 409.
  await expect({ status: 409, body: { error: 'This message is being sent.' } }, 503,
    { error: 'Not confirmed. Try again: the session gets it only once.' });
  // The known P2 texts keep their status and text.
  for (const [status, error] of [[400, 'Invalid message.'], [404, 'Route is not available.'], [409, 'Open the session on the PC to send a message.'],
    [409, 'This session cannot take typing from the phone. Send it on the PC.'],
    [409, 'This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.'],
    [409, 'This session cannot get messages from the phone.'], [409, 'Cannot send now: the ASB message relay is not running on the PC.'],
    [409, 'Cannot send now. Try again on the PC.'], [413, 'The message is too long.'], [429, 'Too many messages. Try again in a minute.'],
    [400, 'A file is missing. Attach it again.'], [413, 'The file is too large.'], [507, 'The phone files folder is full.']]) {
    await expect({ status, body: { error } }, status, { error });
  }
  // Another text with a known status, or an unknown status: 409.
  await expect({ status: 409, body: { error: 'Some new text.' } }, 409, { error: 'Cannot send now. Try again on the PC.' });
  await expect({ status: 418, body: { error: 'Teapot.' } }, 409, { error: 'Cannot send now. Try again on the PC.' });
  // A 5xx and a thrown call (a timeout or a network failure): the 503.
  await expect({ status: 502, body: { error: 'x' } }, 503, { error: 'Not confirmed. Try again: the session gets it only once.' });
  await expect(new Error('timeout'), 503, { error: 'Not confirmed. Try again: the session gets it only once.' });
  // Two concurrent POSTs with one ID: one forward, and one "being sent" 409 (a different device ID keeps the rate apart).
  reply = { status: 200, body: { sent: true } };
  slowMs = 50;
  const before = calls.length;
  const headers = { 'x-asb-phone-device-id': 'phone-9', 'x-asb-phone-device-name': 'Pixel' };
  const [one, two] = await Promise.all([send('d'.repeat(32), headers), send('d'.repeat(32), headers)]);
  slowMs = 0;
  assert.deepEqual([one.status, two.status].sort(), [200, 409]);
  assert.deepEqual(await (one.status === 409 ? one : two).json(), { error: 'This message is being sent.' });
  assert.equal(calls.length, before + 1);
});

test('forwarded messages with files share the device window with local messages', { timeout: 10_000 }, async (t) => {
  const { createAsbServer } = await import('../src/asb-server.mjs');
  const local = desktopRow();
  const remote = desktopRow({ id: memberRow(MEMBER), machineId: MEMBER, remote: true, [MEMBER_PHONE_MESSAGE]: true, canMessage: true, canAttach: true });
  const claimStarted = Promise.withResolvers();
  const finishClaim = Promise.withResolvers();
  const slowFile = 'b'.repeat(32);
  const forwarded = [];
  const released = [];
  const server = createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [], now: () => 100_000,
    loadDashboard: async () => ({ providers: [], threads: [local, remote] }), messageReady: () => true,
    phoneGateway: { files: { claimForSend: async (_deviceId, files) => {
      if (files[0] === slowFile) {
        claimStarted.resolve();
        await finishClaim.promise;
      }
      return { ok: true, files, remove: async () => {}, release: () => released.push(files[0]) };
    } } },
    machineGroup: { sendPhoneMessage: async (_thread, body, _device, files) => {
      forwarded.push({ body, files });
      return { status: 200, body: { sent: true } };
    } },
    bindMemberTarget: async () => ({ ok: true, binding: {} }),
    machineRelay: { running: () => true, deliverBoundPhone: async () => ({ outcome: 'submitted' }) } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const send = (index, files) => fetch(`${base}/api/threads/${encodeURIComponent(remote.id)}/message`, {
    method: 'POST', headers: { origin: base, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id },
    body: JSON.stringify({ messageId: index.toString(16).padStart(32, '0'), text: 'Hello.', files }),
  });
  for (let index = 0; index < 18; index += 1) assert.equal((await send(index)).status, 200);
  const sentFile = 'a'.repeat(32);
  assert.equal((await send(18, [sentFile])).status, 200);
  assert.deepEqual(forwarded.at(-1).files, [sentFile]);

  const pending = send(19, [slowFile]);
  await claimStarted.promise;
  const last = await server.messageMember(local.id, { messageId: 'f'.repeat(32), text: 'Hello.' }, device).finally(finishClaim.resolve);
  assert.equal(last.status, 200);
  const rejected = await pending;
  assert.deepEqual([rejected.status, await rejected.json()], [429, { error: 'Too many messages. Try again in a minute.' }]);
  assert.equal((await send(20)).status, 429);
  assert.equal((await send(18, [sentFile])).status, 200);
  assert.equal(forwarded.length, 19);
  assert.deepEqual(released, [sentFile, slowFile]);
});

test('validExport accepts a messageReason only from the three P2 values and drops only that field otherwise', () => {
  const self = { machineId: MEMBER, name: 'member' };
  const exported = exportLocalSessions({ threads: [desktopRow()], messages: [] }, self, 1_000);
  const row = (extra) => ({ ...exported.rows[0], canMessage: false, ...extra });
  // The three values stay.
  for (const reason of ['unsupported', 'not-live', 'relay']) {
    assert.deepEqual(validExport({ ...exported, rows: [row({ messageReason: reason })] }, { machineId: MEMBER }).rows[0].messageReason, reason);
  }
  // Any other value, or a non-string, drops only the reason; the row and canMessage stay.
  for (const bad of ['other', '', 'Not-live', 7, null, { x: 1 }]) {
    const kept = validExport({ ...exported, rows: [row({ messageReason: bad })] }, { machineId: MEMBER }).rows[0];
    assert.equal(kept.id, exported.rows[0].id, String(bad));
    assert.equal(kept.canMessage, false, String(bad));
    assert.equal('messageReason' in kept, false, String(bad));
  }
});

test('a member row with an approval phoneRequest and a phoneQuestion passes the 1.20.0 home rule unchanged, and that home keeps the approval only', () => {
  const self = { machineId: MEMBER, name: 'member' };
  const exported = exportLocalSessions({ threads: [desktopRow()], messages: [] }, self, 1_000);
  const approval = { kind: 'approval', requestId: 'a'.repeat(32),
    approval: checkedApproval({ kind: 'tool', title: 'Allow Bash?', display: [{ label: 'Command', text: 'echo synthetic', mono: true }], note: true }) };
  const question = { kind: 'question', requestId: 'c'.repeat(32), questions: checkedQuestions([{ question: 'Which choice?', options: [{ label: 'A' }] }]) };
  assert.ok(approval.approval && question.questions);
  const value = { ...exported, rows: [{ ...exported.rows[0], phoneRequest: approval, phoneQuestion: question }],
    phoneAnswers: { approve: true, recent: true } };
  const without = { ...value, rows: [{ ...exported.rows[0], phoneRequest: approval }] };
  // The 1.20.0 home: the row and the export pass, the same as with no phoneQuestion, and only the approval stays.
  const old = validExport120(value, { machineId: MEMBER });
  assert.deepEqual(old, validExport120(without, { machineId: MEMBER }));
  assert.deepEqual(old.rows.map((row) => row.id), [exported.rows[0].id]);
  assert.deepEqual(old.rows[0].phoneRequest, approval);
  assert.equal('phoneQuestion' in old.rows[0], false);
  // This home keeps both, and drops a question that does not go with an approval.
  const accepted = validExport(value, { machineId: MEMBER }).rows[0];
  assert.deepEqual([accepted.phoneRequest, accepted.phoneQuestion], [approval, question]);
  const alone = validExport({ ...value, rows: [{ ...exported.rows[0], phoneRequest: question, phoneQuestion: question }] }, { machineId: MEMBER }).rows[0];
  assert.deepEqual([alone.phoneRequest, alone.phoneQuestion], [question, undefined]);
});

test('a member approval keeps its allow label through validExport', () => {
  const exported = exportLocalSessions({ threads: [desktopRow()], messages: [] }, { machineId: MEMBER, name: 'member' }, 1_000);
  const phoneRequest = { kind: 'approval', requestId: 'a'.repeat(32), approval: checkedApproval({ kind: 'tool', title: 'Allow bash?',
    display: [{ label: 'Command', text: 'echo synthetic', mono: true }], note: false, allowLabel: 'Always allow matching actions' }) };
  assert.equal(phoneRequest.approval.allowLabel, 'Always allow matching actions');
  const accepted = validExport({ ...exported, rows: [{ ...exported.rows[0], phoneRequest }] }, { machineId: MEMBER }).rows[0];
  assert.deepEqual(accepted.phoneRequest, phoneRequest);
});

test('validExport keeps the phoneMessages flag and new row fields', () => {
  const self = { machineId: MEMBER, name: 'member' };
  const exported = exportLocalSessions({ threads: [desktopRow()], messages: [] }, self, 1_000);
  const row = { ...exported.rows[0], canMessage: true, messageReason: 'not-live', chat: true,
    phoneRequest: { ...card } };
  const value = { ...exported, rows: [row], phoneMessages: { api: 1, device: true, chat: true, message: true } };
  // The new validExport keeps the row fields and the flag.
  const accepted = validExport(value, { machineId: MEMBER });
  assert.deepEqual([accepted.rows[0].canMessage, accepted.rows[0].messageReason], [true, 'not-live']);
  assert.deepEqual(accepted.phoneMessages, { api: 1, device: true, chat: true, message: true });
  // A bad message field drops only the field, never the row.
  const dropped = validExport({ ...value, rows: [{ ...row, canMessage: 'yes', messageReason: 7 }] }, { machineId: MEMBER });
  assert.equal(dropped.rows[0].id, exported.rows[0].id);
  assert.deepEqual(['canMessage', 'messageReason'].filter((key) => key in dropped.rows[0]), []);
});

// ---- Two real engines over mutual TLS: home a, member b. Made-up transcripts, certificates made on the fly. ----
const at = (offset) => new Date(NOW_MS + offset).toISOString();
const NOW_MS = Date.now();
function writeTranscript(root) {
  const appDir = path.join(root, '.config', 'Claude');
  const projectsDir = path.join(root, '.claude', 'projects');
  const sessions = path.join(appDir, 'claude-code-sessions');
  const project = path.join(projectsDir, 'project-synthetic');
  return (async () => {
    await mkdir(sessions, { recursive: true });
    // The registry folder beside the projects: the live-inbox read resolves it with realpath, so it must exist.
    await mkdir(path.join(root, '.claude', 'sessions'), { recursive: true });
    await mkdir(project, { recursive: true });
    const ask = 'Synthetic wrap-up ask: go on?';
    const lines = [
      { type: 'user', timestamp: at(-60_000), sessionId: CLI, cwd: '/work/synthetic', entrypoint: 'cli', message: { role: 'user', content: 'Synthetic task' } },
      { type: 'assistant', timestamp: at(-30_000), message: { role: 'assistant',
        content: [{ type: 'tool_use', id: 'wrap-1', name: 'mcp__ccd_turn__wrap_up', input: { recap: 'Synthetic recap', ask, actions: [{ label: 'Go on' }] } }] } },
      { type: 'user', timestamp: at(-20_000), message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'wrap-1', content: 'ok' }] } },
      { type: 'assistant', timestamp: at(-10_000), message: { id: 'reply-1', content: [{ type: 'text', text: 'Synthetic final reply.' }] } },
    ];
    await writeFile(path.join(project, `${CLI}.jsonl`), `${lines.map(JSON.stringify).join('\n')}\n`);
    const nowMs = NOW_MS;
    await utimes(path.join(project, `${CLI}.jsonl`), nowMs / 1000, nowMs / 1000);
    await writeFile(path.join(sessions, `${LOCAL}.json`), JSON.stringify({ sessionId: LOCAL, cliSessionId: CLI, originCwd: '/work/synthetic',
      createdAt: nowMs - 120_000, lastActivityAt: nowMs }));
    return { appDir, projectsDir };
  })();
}

async function waitFor(check, what) {
  for (const deadline = Date.now() + 8000; Date.now() < deadline; await delay(10)) if (await check()) return;
  assert.fail(`Timed out waiting for ${what}.`);
}
// Fire the due poll timers of the engine until the check holds. The wait is for the state, not a count of rounds: the group poll
// (30 s) has the same delay as the last sessions backoff and answers much faster than a sessions poll that builds the member's
// list, so a count of rounds can be spent while the sessions poll is still in flight.
const pollUntil = (engine, check, what) => waitFor(async () => {
  if (await check()) return true;
  for (const handle of engine.timers.pending.filter((item) => [2_000, 5_000, 10_000, 30_000].includes(item.ms))) {
    engine.timers.pending.splice(engine.timers.pending.indexOf(handle), 1);
    handle.run();
  }
  return false;
}, what);

async function engineFixture(t, name, address, options = {}) {
  const home = await mkdtemp(path.join(os.tmpdir(), `asb-p2b-${name}-`));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config') };
  const { projectsDir } = await writeTranscript(home);
  const registry = new AppSourceRegistry({ homeDir: home, env: {}, platform: 'linux', discoverPersonal: false });
  const timers = fakeTimers();
  const token = 'c'.repeat(64);
  const port = await freePort();
  const frames = [];
  const sent = [];
  let server;
  let machineId = '';
  const group = createMachineGroup({ file: groupPath(env), gateway: () => gateway, server: () => server, asbVersion: 'test',
    addressOk: () => true, hostName: name, timers, log: () => {},
    request: async (options) => { sent.push(options); return peerRequest(options); } });
  const gateway = createPhoneGateway({ localPort: port, asbVersion: 'test', settingsPath: phoneSettingsPath(env), tlsDir: phoneTlsDir(env),
    listAddresses: () => [{ address, interface: 'lo', kind: 'lan' }], peer: { ...group.peer,
      ...(options.oldFiles ? { sessions: async (etag) => {
        const result = await group.peer.sessions('');
        if (result.status !== 200) return result;
        const { phoneFiles: _files, ...old } = JSON.parse(result.body);
        const exported = exportBody(old);
        return exported.etag === etag ? { status: 304, etag, body: '' } : { status: 200, ...exported };
      } } : {}) },
    onPhonePaired: group.onPhonePaired, onPhoneRevoked: group.onPhoneRevoked });
  server = createSwitchboardServer({ sourceToken: token, phoneGateway: gateway, claudeQuestions: createClaudeQuestions(),
    answerEnabled: () => gateway.answerReady() === true, messageReady: () => gateway.messageReady() === true,
    machineGroup: group, serviceMode: true, machineIdentity: () => ({ machineId, machineName: group.selfName() }),
    referenceScopes: () => () => SCOPE, machineRelay: { running: () => options.relay !== false,
      deliverBoundPhone: async (binding, sender, message) => {
        await new Promise((resolve) => setImmediate(resolve));
        frames.push({ binding, sender, message });
        return { outcome: 'submitted' };
      } },
    readClaudeRegistryFolder: async () => options.inbox === false ? []
      : [{ entrypoint: 'claude-desktop', hostSessionId: LOCAL, messagingSocketPath: '/synthetic.sock' }],
    bindMemberTarget: async () => ({ apiVersion: 1, ok: true, pid: process.pid, binding: { registryHome: path.join(home, '.claude', 'sessions'),
      runtimeSessionId: '22222222-2222-4222-8222-222222222222', pid: 4242, procStart: '100', messagingSocketPath: '/synthetic.sock',
      msgId: '33333333-3333-4333-8333-333333333333', hostSessionId: LOCAL, expiresAtMs: Date.now() + 10_000 } }),
    sourceRegistry: registry, platform: 'linux', env });
  await new Promise((resolve) => server.listen(port, '127.0.0.1', resolve));
  await gateway.start();
  const gatewayPort = await freePort();
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: [address], port: gatewayPort, sendText: true, answer: true, message: true })).running, true);
  machineId = await gateway.identity();
  await group.start();
  const stop = async () => {
    await group.stop();
    await gateway.stop();
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  };
  t.after(stop);
  const api = (route, options = {}) => fetch(`http://127.0.0.1:${port}${route}`, { headers: { 'x-asb-source-token': token, origin: `http://127.0.0.1:${port}`,
    'content-type': 'application/json' }, ...options, ...(options.body !== undefined ? { body: typeof options.body === 'string' ? options.body : JSON.stringify(options.body) } : {}) })
    .then(async (response) => ({ status: response.status, body: await response.json().catch(() => null) }));
  const member = { addresses: [{ address, kind: 'lan' }], port: gatewayPort, certFingerprint: (await gateway.credentials()).fingerprint };
  return { name, home, env, port, server, gateway, group, timers, frames, sent, fixture: { projectsDir }, api, machineId, member, stop };
}

// A paired phone on the home's group (the phone reaches the member through the join reply).
const pairedToken = 'f'.repeat(43);
async function pairPhone(a) {
  assert.equal((await a.api('/api/group/invite', { method: 'POST', body: {} })).status, 200);
  await a.group.onPhonePaired({ id: 'a'.repeat(12), name: 'Phone', tokenSha256: createHash('sha256').update(pairedToken).digest('hex') });
}

async function joinBoth(t, a, b) {
  assert.equal((await a.api('/api/group/invite', { method: 'POST', body: {} })).status, 200);
  const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
  assert.equal(invite.status, 200);
  assert.equal((await b.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: 'member' } })).status, 200);
  // An early poll can land before the member has an export (503): poll again until the member is online with its export.
  await pollUntil(a, () => a.group.peerStates().length === 1 && a.group.peerStates().every((state) => state.online && state.sessions),
    'the member online with its export');
}

const askBody = () => ({ requestId: REQUEST_ID, answers: [{ selected: ['Go on'] }] });

test('contract H1: the home keeps a member CLI row\'s chat and canMessage, and an old member stays unsupported', async (t) => {
  // The home row loop over a real member export: a Desktop app row and a Claude Code CLI row with `chat`, each with canMessage.
  const { createSwitchboardServer: createBoard } = await import('../src/switchboard.mjs');
  const cliRow = { id: `cli:${CLI}`, externalId: CLI, provider: 'claude-desktop-code', providerLabel: 'Claude Code CLI', source: 'claude-cli',
    sourceId: 'claude-desktop-code', surface: 'cli', title: 'CLI member', state: 'idle', updatedAtMs: 1_000, canMessage: true, chat: true };
  const scan = async (flag) => {
    // The member's own export, through the real merge (machine-peers filter) and the home's member loop (switchboard filter).
    const member = { machineId: MEMBER, name: 'member' };
    // The group sessions reply carries the row fields on top of the plain export (as `machine-group` does).
    const base = exportLocalSessions({ threads: [], messages: [] }, member, 1_000);
    const plain = (row) => Object.fromEntries(Object.keys(EXPORT_FIELDS).filter((key) => row[key] !== undefined).map((key) => [key, row[key]]));
    const sessions = { ...base, rows: [plain(desktopRow({ chat: true })), plain(cliRow)].map((row) => ({ ...row,
      chat: true, ...(row.provider === 'claude-desktop-code' && row.surface === 'app' ? { canMessage: false } : { canMessage: true }) })),
      keys: {}, incoming: [] };
    const server = createBoard({ sourceToken: TOKEN, pendingStatePath: false, palettePath: false, dashboardWatchPaths: [], messageReady: () => true,
      phoneGateway: { sendTextReady: () => true, messageReady: () => true },
      machineIdentity: () => ({ machineId: MACHINE, machineName: 'home' }), referenceScopes: () => () => SCOPE,
      readSources: async () => [], readClaudeRegistryFolder: async () => [],
      machineGroup: { merge: (dashboard) => mergePeerRows(dashboard, [{ member, online: true, lastOkAtMs: Date.now(),
        sessions: flag ? { ...sessions, phoneMessages: flag } : sessions }], { machineId: MACHINE, name: 'home' }), memberIds: () => [MEMBER] },
      loadDashboard: async () => ({ providers: [], threads: [] }) });
    const rows = (await server.dashboardForRequest({ force: true })).threads;
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    return Object.fromEntries(rows.map((row) => [row.providerLabel, row]));
  };
  // A current member flags chat and message: the CLI row carries both, and a Desktop row keeps its own canMessage.
  const current = await scan({ api: 1, device: true, chat: true, message: true });
  assert.deepEqual([current['Claude Code CLI'].chat, current['Claude Code CLI'].canMessage, current['Claude Code CLI'].messageReason],
    [true, true, undefined]);
  assert.deepEqual([current['Claude Desktop Code'].chat, current['Claude Desktop Code'].canMessage], [true, false]);
  // The member's chat flag off: no member row gets chat; its canMessage stays (the message flag is on).
  const noChat = await scan({ api: 1, device: true, chat: false, message: true });
  assert.deepEqual([noChat['Claude Code CLI'].chat, noChat['Claude Code CLI'].canMessage], [undefined, true]);
  // An old member (no phoneMessages flag): no chat and no canMessage true, so the CLI row is unsupported.
  const oldMember = await scan(null);
  assert.deepEqual([oldMember['Claude Code CLI'].chat, oldMember['Claude Code CLI'].canMessage, oldMember['Claude Code CLI'].messageReason],
    [undefined, false, 'unsupported']);
});

test('a member agy row retains its message capability and reason without a chat flag', async () => {
  const { createSwitchboardServer: createBoard } = await import('../src/switchboard.mjs');
  const AGY = '88888888-8888-4888-8888-888888888888';
  const base = { id: `agy:${AGY}`, externalId: AGY, provider: 'antigravity', providerLabel: 'Antigravity CLI', surface: 'cli',
    sourceId: 'agy', sourceLabel: 'Antigravity CLI', title: 'Member agy', state: 'idle', updatedAtMs: 1_000,
    referenceScope: SCOPE, canMessage: true };
  const scan = async (memberRow, message = true) => {
    const sessions = { ...exportLocalSessions({ threads: [], messages: [] }, { machineId: MEMBER, name: 'member' }, 1_000),
      rows: [memberRow], keys: {}, incoming: [], phoneMessages: { api: 1, device: true, chat: true, message } };
    const server = createBoard({ sourceToken: TOKEN, pendingStatePath: false, palettePath: false, dashboardWatchPaths: [], messageReady: () => true,
      phoneGateway: { sendTextReady: () => true, messageReady: () => true },
      machineIdentity: () => ({ machineId: MACHINE, machineName: 'home' }), referenceScopes: () => () => SCOPE,
      readSources: async () => [], readClaudeRegistryFolder: async () => [],
      machineGroup: { merge: (dashboard) => mergePeerRows(dashboard, [{ member: { machineId: MEMBER, name: 'member' }, online: true,
        lastOkAtMs: Date.now(), sessions }], { machineId: MACHINE, name: 'home' }), memberIds: () => [MEMBER] },
      loadDashboard: async () => ({ providers: [], threads: [] }) });
    try {
      const row = (await server.dashboardForRequest({ force: true })).threads.find((item) => item.provider === 'antigravity');
      return [row?.canMessage, row?.messageReason, row?.chat, row?.canAttach];
    } finally {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
  };
  assert.deepEqual(await scan(base), [true, undefined, undefined, undefined]);
  assert.deepEqual(await scan({ ...base, canMessage: false, messageReason: 'not-live' }), [false, 'not-live', undefined, undefined]);
  assert.deepEqual(await scan(base, false), [false, 'unsupported', undefined, undefined]);
});

test('a member Pi row with a reader keeps its chat and message capability; without a reader it is unsupported', async () => {
  const { createSwitchboardServer: createBoard } = await import('../src/switchboard.mjs');
  const PI = '01a20000-0000-7000-8000-000000000001';
  const base = { id: `pi:${PI}`, externalId: PI, provider: 'pi', providerLabel: 'Pi', surface: 'cli', sourceId: 'pi', sourceLabel: 'Pi',
    title: 'Member Pi', state: 'idle', updatedAtMs: 1_000, referenceScope: SCOPE, canMessage: true, chat: true };
  const scan = async (memberRow) => {
    const sessions = { ...exportLocalSessions({ threads: [], messages: [] }, { machineId: MEMBER, name: 'member' }, 1_000),
      rows: [memberRow], keys: {}, incoming: [], phoneMessages: { api: 1, device: true, chat: true, message: true } };
    const server = createBoard({ sourceToken: TOKEN, pendingStatePath: false, palettePath: false, dashboardWatchPaths: [], messageReady: () => true,
      phoneGateway: { sendTextReady: () => true, messageReady: () => true },
      machineIdentity: () => ({ machineId: MACHINE, machineName: 'home' }), referenceScopes: () => () => SCOPE,
      readSources: async () => [], readClaudeRegistryFolder: async () => [],
      machineGroup: { merge: (dashboard) => mergePeerRows(dashboard, [{ member: { machineId: MEMBER, name: 'member' }, online: true,
        lastOkAtMs: Date.now(), sessions }], { machineId: MACHINE, name: 'home' }), memberIds: () => [MEMBER] },
      loadDashboard: async () => ({ providers: [], threads: [] }) });
    try {
      const row = (await server.dashboardForRequest({ force: true })).threads.find((item) => item.provider === 'pi');
      return [row?.canMessage, row?.messageReason, row?.chat];
    } finally {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
  };
  assert.deepEqual(await scan(base), [true, undefined, true]);
  assert.deepEqual(await scan({ ...base, chat: undefined }), [false, 'unsupported', undefined]);
});

test('a member row keeps its member\'s canMessage false and its reason, and the home refuses the send', async (t) => {
  // The member row loop of the dashboard scan, over the member export rows with the member's own message state.
  const { createSwitchboardServer: createBoard } = await import('../src/switchboard.mjs');
  const base = desktopRow({ remote: true, id: `m:${MEMBER}:claude-desktop-code:${LOCAL}`, machineId: MEMBER, machineName: 'member' });
  const scan = async (memberRow) => {
    const server = createBoard({ sourceToken: TOKEN, pendingStatePath: false, palettePath: false, dashboardWatchPaths: [], messageReady: () => true,
      machineIdentity: () => ({ machineId: MACHINE, machineName: 'home' }), referenceScopes: () => () => SCOPE,
      readSources: async () => [], readClaudeRegistryFolder: async () => [],
      machineGroup: { merge: (dashboard) => { dashboard.threads = [memberRow]; return dashboard; }, memberIds: () => [MEMBER] },
      loadDashboard: async () => ({ providers: [], threads: [] }) });
    const row = (await server.dashboardForRequest({ force: true })).threads[0];
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    return row;
  };
  // The member sent canMessage false with each reason: the home keeps false and that reason.
  for (const reason of ['unsupported', 'not-live', 'relay']) {
    assert.deepEqual(await scan({ ...base, canMessage: false, messageReason: reason }).then((row) => [row.canMessage, row.messageReason]),
      [false, reason], reason);
  }
  // A false with no reason: false, and no reason (the member gave none).
  assert.deepEqual(await scan({ ...base, canMessage: false }).then((row) => [row.canMessage, row.messageReason]), [false, undefined]);
  // The member sent true: true with no reason.
  assert.deepEqual(await scan({ ...base, canMessage: true }).then((row) => [row.canMessage, row.messageReason]), [true, undefined]);
  // A non-boolean canMessage drops both message fields and keeps the row; the home row is then unsupported.
  for (const bad of ['yes', 1, null]) {
    const row = await scan({ ...base, canMessage: bad, messageReason: 'not-live' });
    assert.deepEqual([row.id, row.canMessage, row.messageReason], [base.id, false, 'unsupported'], String(bad));
  }
  // The member sent no field (an older member) or the row is not a Desktop app row: unsupported.
  assert.deepEqual(await scan({ ...base }).then((row) => [row.canMessage, row.messageReason]), [false, 'unsupported']);
  const codex = { ...base, id: `m:${MEMBER}:codex:${LOCAL}`, provider: 'codex', canMessage: false, messageReason: 'not-live' };
  assert.deepEqual(await scan(codex).then((row) => [row.canMessage, row.messageReason]), [false, 'unsupported']);
  // The message switch off at home: neither field.
  const off = createBoard({ sourceToken: TOKEN, pendingStatePath: false, palettePath: false, dashboardWatchPaths: [], messageReady: () => false,
    machineIdentity: () => ({ machineId: MACHINE, machineName: 'home' }), referenceScopes: () => () => SCOPE,
    readSources: async () => [], readClaudeRegistryFolder: async () => [],
    machineGroup: { merge: (dashboard) => { dashboard.threads = [{ ...base, canMessage: false, messageReason: 'not-live' }]; return dashboard; },
      memberIds: () => [MEMBER] },
    loadDashboard: async () => ({ providers: [], threads: [] }) });
  const row = (await off.dashboardForRequest({ force: true })).threads[0];
  off.closeAllConnections();
  await new Promise((resolve) => off.close(resolve));
  assert.deepEqual([row.canMessage, row.messageReason], [undefined, undefined]);
  // The send to the not-live member row: the P2 409 row text at home, and no forward to the member.
  const forwards = [];
  const sends = createBoard({ sourceToken: TOKEN, pendingStatePath: false, palettePath: false, dashboardWatchPaths: [], messageReady: () => true,
    machineIdentity: () => ({ machineId: MACHINE, machineName: 'home' }), referenceScopes: () => () => SCOPE,
    readSources: async () => [], readClaudeRegistryFolder: async () => [],
    loadDashboard: async () => ({ providers: [], threads: [{ ...base, canMessage: false, messageReason: 'not-live' }] }),
    machineGroup: { merge: (dashboard) => dashboard, sendPhoneMessage: async (...args) => { forwards.push(args); return { status: 200, body: { sent: true } }; } } });
  await new Promise((resolve) => sends.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${sends.address().port}`;
  const refused = await fetch(`${origin}/api/threads/${encodeURIComponent(base.id)}/message`, { method: 'POST',
    headers: { origin, 'content-type': 'application/json' }, body: JSON.stringify({ messageId: 'a'.repeat(32), text: 'Hello.' }) });
  assert.deepEqual([refused.status, await refused.json()], [409, { error: 'This session cannot get messages from the phone.' }]);
  assert.deepEqual(forwards, []);
  sends.closeAllConnections();
  await new Promise((resolve) => sends.close(resolve));
});

tlsTest('two engines: a member answer with the device, the member chat, one message, and the same messageId twice', async (t) => {
  t.after(() => useClaudeQuestionText(false));
  useClaudeQuestionText(true);
  const a = await engineFixture(t, 'home', '127.0.0.21');
  const b = await engineFixture(t, 'member', '127.0.0.22');
  // A paired phone on the home, so the member's group gets one and its flag is on.
  await pairPhone(a);
  await joinBoth(t, a, b);
  // The home's view of the member's export: the flag, the member's own switches on, and the Desktop row with canMessage/chat.
  await waitFor(() => a.group.peerStates()[0]?.sessions?.phoneMessages, 'the member flag on the home');
  assert.deepEqual(a.group.peerStates()[0].sessions.phoneMessages, { api: 1, device: true, chat: true, message: true });
  const dashboard = await a.api('/api/dashboard?force=1');
  assert.equal(dashboard.status, 200);
  const row = dashboard.body.threads.find((item) => item.id === memberRow(b.machineId));
  assert.ok(row, 'the member row is merged');
  assert.deepEqual([row.remote, row.canMessage, row.chat, row.provider, row.surface], [true, true, true, 'claude-desktop-code', 'app']);
  // The answer with the home device: the member's frame has the plain reply and the device's Phone session ID.
  const answered = await a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/answer`, { method: 'POST',
    headers: { origin: `http://127.0.0.1:${a.port}`, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id,
      'x-asb-phone-device-name': encodeURIComponent(device.name) }, body: askBody() });
  assert.deepEqual([answered.status, answered.body], [200, { answered: true }]);
  assert.equal(b.frames.length, 1);
  assert.equal(b.frames[0].message.text, 'Go on');
  assert.equal(b.frames[0].sender.sessionId, phoneSessionId(device.id));
  // The answer body that the home sent carried the device (the member exposes the flag).
  const answerCall = a.sent.find((item) => item.path === '/peer/v1/answer');
  assert.deepEqual(answerCall.body.device, device);
  // The chat: the home forwards the member's P1 reply unchanged.
  const chat = await a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/chat`);
  assert.equal(chat.status, 200);
  assert.deepEqual([chat.body.api, chat.body.threadId], [1, `claude-desktop-code:${LOCAL}`]);
  assert.deepEqual(chat.body.turns.map((turn) => turn.text), ['Synthetic task', 'Synthetic final reply.']);
  assert.equal(a.group.peerStates()[0].sessions.chatOlder, true);
  const memberChat = `/api/threads/${encodeURIComponent(memberRow(b.machineId))}/chat`;
  const latest = await a.api(`${memberChat}?limit=1`);
  assert.equal(latest.status, 200);
  assert.ok(latest.body.older);
  const earlier = await a.api(`${memberChat}?before=${encodeURIComponent(latest.body.older)}`);
  assert.equal(earlier.status, 200);
  assert.deepEqual(earlier.body.turns.map((turn) => turn.text), ['Synthetic task']);
  assert.equal(earlier.body.older, undefined);
  // One message: the member's frame with the device name; the same messageId again is the member's stored 200, no second frame.
  const messageId = 'a'.repeat(32);
  const message = (text) => a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/message`, { method: 'POST',
    headers: { origin: `http://127.0.0.1:${a.port}`, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id,
      'x-asb-phone-device-name': encodeURIComponent(device.name) }, body: { messageId, text } });
  assert.deepEqual(await message('Hello from the phone.'), { status: 200, body: { sent: true } });
  assert.equal(b.frames.length, 2);
  assert.equal(b.frames[1].message.text, 'Hello from the phone.');
  const memberCall = a.sent.filter((item) => item.path === '/peer/v1/message');
  assert.deepEqual(Object.keys(memberCall[0].body).sort(), ['device', 'messageId', 'text', 'threadId']);
  assert.equal(memberCall[0].timeoutMs, 25_000);
  assert.equal(memberCall[0].maxBytes, 1024);
  assert.deepEqual(await message('Hello from the phone.'), { status: 200, body: { sent: true } });
  assert.equal(b.frames.length, 2, 'the member once list gives the stored 200');
  // With no home listener, a board still uses the same retry check.
  await a.gateway.updateSettings({ enabled: false, bindAddresses: [], port: a.member.port, sendText: false, message: false });
  assert.equal(a.gateway.messageReady(), false);
  assert.equal(a.gateway.sendTextReady(), false);
  assert.equal((await a.api('/api/dashboard?force=1')).body.threads.find(row => row.id === memberRow(b.machineId)).canMessage, true);
  assert.equal((await a.api(memberChat)).status, 200);
  const boardSend = () => a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/message`, {
    method: 'POST', body: { messageId: 'b'.repeat(32), text: 'Hello from the board.' } });
  assert.equal((await boardSend()).status, 200);
  assert.equal((await boardSend()).status, 200);
  assert.equal(b.frames.length, 3);
  assert.equal(b.frames[2].sender.name, 'user');
  await b.gateway.updateSettings({ enabled: false, bindAddresses: ['127.0.0.22'], port: b.member.port, sendText: false, message: false });
  const refused = { status: 404, body: { error: 'Route is not available.' } };
  assert.equal((await b.gateway.status()).running, false);
  await b.api('/api/dashboard?force=1');
  await pollUntil(a, () => a.group.peerStates()[0].sessions?.phoneMessages?.chat === false, 'peer-only listener');
  assert.equal((await memberDashboardRow(a, b)).canMessage, true);
  assert.equal((await a.api(memberChat)).status, 200);
  assert.equal((await boardSend()).status, 200);
  const threadId = `claude-desktop-code:${LOCAL}`;
  const body = { messageId: 'c'.repeat(32), text: 'Board only.' };
  assert.equal((await a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/message`, { method: 'POST', body })).status, 200);
  assert.equal(b.frames.length, 4);
  const peer = { member: b.member, tls: await a.group.tls() };
  assert.equal((await peerRequest({ ...peer, path: `/peer/v1/chat?threadId=${threadId}` })).status, 404);
  assert.equal((await peerRequest({ ...peer, path: '/peer/v1/message', method: 'POST', body: { threadId, device, ...body } })).status, 404);
  assert.equal((await phonePost(b, `/phone/v1/threads/${threadId}/message`, { ...body, board: true })).status, 404);
  assert.deepEqual(await b.api(`/api/threads/${threadId}/message`, { method: 'POST', body: { ...body, board: true } }), refused);
  assert.notEqual((await b.api(`/api/threads/${threadId}/chat?board=1`)).status, 200);
});

tlsTest('two engines without a paired phone: boards still share chat and the peer listener stops on leave', async (t) => {
  const a = await engineFixture(t, 'board1', '127.0.0.41');
  const b = await engineFixture(t, 'board2', '127.0.0.42');
  await joinBoth(t, a, b);
  for (const engine of [a, b]) {
    await engine.gateway.updateSettings({ enabled: false, bindAddresses: [engine.member.addresses[0].address],
      port: engine.member.port, sendText: false, message: false });
    assert.equal((await engine.group.status()).networkEnabled, true);
    await assert.rejects(engine.gateway.createPairing(), /Turn on phone access first/);
    await engine.api('/api/dashboard?force=1');
  }
  const exported = JSON.parse((await b.group.peer.sessions('')).body);
  assert.equal(exported.boardChat, true);
  assert.equal(exported.phoneMessages, undefined);
  const row = exported.rows.find(item => item.id === `claude-desktop-code:${LOCAL}`);
  assert.deepEqual([row.chat, row.canMessage], [true, true]);
  const route = `/api/threads/${encodeURIComponent(memberRow(b.machineId))}`;
  assert.equal((await a.api(`${route}/chat`)).status, 200);
  assert.equal((await a.api(`${route}/message`, { method: 'POST', body: { messageId: 'e'.repeat(32), text: 'Board.' } })).status, 200);
  assert.equal(b.frames.length, 1);
  assert.equal((await b.api('/api/group/leave', { method: 'POST', body: {} })).status, 200);
  assert.deepEqual((await b.gateway.status()).listening, []);
});

tlsTest('two engines: a not-live or relay member row keeps its reason at home, and the home refuses its send', async (t) => {
  const a = await engineFixture(t, 'home3', '127.0.0.25');
  const notLive = await engineFixture(t, 'nolive', '127.0.0.26', { inbox: false });
  const relay = await engineFixture(t, 'norelay', '127.0.0.27', { relay: false });
  await pairPhone(a);
  for (const member of [notLive, relay]) {
    assert.equal((await a.api('/api/group/invite', { method: 'POST', body: {} })).status, 200);
    const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
    assert.equal((await member.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: member.name } })).status, 200);
  }
  // Poll all members until both are online with their export (a poll can land while a member has none yet).
  const ready = async () => {
    const all = a.group.peerStates();
    return all.length === 2 && all.every((state) => state.online && state.sessions);
  };
  await pollUntil(a, ready, 'both members online with their export');
  const dashboard = (await a.api('/api/dashboard?force=1')).body;
  const row = (engine) => dashboard.threads.find((item) => item.id === memberRow(engine.machineId));
  // The member sent false with its reason: the home keeps false and the reason.
  assert.deepEqual([row(notLive).canMessage, row(notLive).messageReason], [false, 'not-live']);
  assert.deepEqual([row(relay).canMessage, row(relay).messageReason], [false, 'relay']);
  // The send to the not-live member row: the P2 409 row text at home, and no member frame.
  const header = { origin: `http://127.0.0.1:${a.port}`, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id,
    'x-asb-phone-device-name': encodeURIComponent(device.name) };
  const send = (engine, messageId) => a.api(`/api/threads/${encodeURIComponent(memberRow(engine.machineId))}/message`, { method: 'POST', headers: header,
    body: { messageId, text: 'Hello.' } });
  const frames = [notLive.frames.length, relay.frames.length];
  assert.deepEqual(await send(notLive, 'a'.repeat(32)), { status: 409, body: { error: 'This session cannot get messages from the phone.' } });
  assert.deepEqual(await send(relay, 'b'.repeat(32)), { status: 409, body: { error: 'This session cannot get messages from the phone.' } });
  assert.deepEqual([notLive.frames.length, relay.frames.length], frames, 'nothing is forwarded');
  assert.equal(a.sent.some((item) => item.path === '/peer/v1/message'), false);
});

tlsTest('two engines: the member switches gate phones but not boards, the member offline is 503, an old member has no flag', async (t) => {
  t.after(() => useClaudeQuestionText(false));
  useClaudeQuestionText(true);
  const a = await engineFixture(t, 'home2', '127.0.0.23');
  const b = await engineFixture(t, 'member2', '127.0.0.24');
  await pairPhone(a);
  await joinBoth(t, a, b);
  assert.equal((await a.api('/api/dashboard?force=1')).body.threads.find((row) => row.id === memberRow(b.machineId)).canMessage, true);
  const route = `/phone/v1/threads/${encodeURIComponent(memberRow(b.machineId))}`;
  const tokens = [pairedToken, 'g'.repeat(43)];
  await a.group.onPhonePaired({ id: 'b'.repeat(12), name: 'Claude connector', tokenSha256: createHash('sha256').update(tokens[1]).digest('hex') });
  const read = (path, token) => peerRequest({ member: a.member, path, tls: { fingerprint: 'phone' },
    headers: { authorization: `Bearer ${token}`, 'x-asb-board': '1' } });
  for (const [index, token] of tokens.entries()) {
    assert.equal((await read(`${route}/chat?board=1`, token)).status, 400);
    assert.equal((await read(`${route}/chat`, token)).status, 200);
    assert.ok(!a.sent.findLast(item => item.path.startsWith('/peer/v1/chat')).path.includes('board='));
    const headers = { authorization: `Bearer ${token}`, 'x-asb-board': '1' };
    const body = { messageId: String(index).repeat(32), text: 'From gateway.' };
    assert.equal((await phonePost(a, `${route}/message`, { ...body, board: true }, headers)).status, 400);
    assert.equal((await phonePost(a, `${route}/message?board=1`, body, headers)).status, 200);
    assert.equal(a.sent.findLast(item => item.path === '/peer/v1/message').body.board, undefined);
  }
  assert.equal((await read('/phone/v1/dashboard', pairedToken)).body.threads.find(item => item.id === memberRow(b.machineId)).chat, true);
  const memberPort = (await b.gateway.status()).port;
  await b.gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.24'], port: memberPort, sendText: false, message: false });
  await pollUntil(a, () => a.group.peerStates()[0].sessions?.phoneMessages?.chat === false, 'the member flag with chat off');
  const state = a.group.peerStates()[0];
  assert.equal(state.sessions.phoneMessages.chat, false);
  assert.equal(state.sessions.phoneMessages.message, false);
  assert.equal(state.sessions.phoneFiles, undefined);
  let row = (await a.api('/api/dashboard?force=1')).body.threads.find((item) => item.id === memberRow(b.machineId));
  assert.deepEqual([row.canMessage, row.chat, row.canAttach], [true, true, undefined]);
  for (const token of tokens) {
    const phone = (await read('/phone/v1/dashboard', token)).body.threads.find(item => item.id === memberRow(b.machineId));
    assert.deepEqual([phone.canMessage, phone.messageReason, 'chat' in phone, 'canAttach' in phone], [false, 'unsupported', false, false]);
    assert.equal((await read(`${route}/chat`, token)).status, 404);
    assert.equal((await phonePost(a, `${route}/message`, { messageId: 'd'.repeat(32), text: 'No.' },
      { authorization: `Bearer ${token}`, 'x-asb-board': '1' })).status, 409);
  }
  // The member's own switches off close the answer route on its side too (the card needs its answer switch): 409, nothing sent.
  const answers = a.sent.filter((item) => item.path === '/peer/v1/answer').length;
  const answered = await a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/answer`, { method: 'POST',
    headers: { origin: `http://127.0.0.1:${a.port}`, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id,
      'x-asb-phone-device-name': encodeURIComponent(device.name) }, body: askBody() });
  assert.equal(answered.status, 409);
  assert.equal(a.sent.filter((item) => item.path === '/peer/v1/answer').length, answers);
  // The chat of a row without the flag: 404 (nothing forwarded).
  const chat = await read(`${route}/chat`, pairedToken);
  assert.deepEqual([chat.status, chat.body], [404, { error: 'No chat for this session.' }]);
  // The member's message switch off on its side: 404; the home maps it as the 404 text (a row with no canMessage is unsupported first).
  assert.equal((await a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/message`, { method: 'POST',
    headers: { origin: `http://127.0.0.1:${a.port}`, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id,
      'x-asb-phone-device-name': encodeURIComponent(device.name) }, body: { messageId: 'b'.repeat(32), text: 'x' } })).status, 409);
  // Turn the member's switches back on and the flag returns; then stop the member: its row goes Unknown, the chat 503.
  await b.gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.24'], port: memberPort, sendText: true, answer: true, message: true });
  await pollUntil(a, () => a.group.peerStates()[0].sessions?.phoneMessages?.chat === true, 'the member flag with chat on');
  row = (await a.api('/api/dashboard?force=1')).body.threads.find((item) => item.id === memberRow(b.machineId));
  assert.equal(row.chat, true);
  await b.gateway.stop();
  await pollUntil(a, () => a.group.peerStates()[0].online === false, 'the member offline');
  const offline = await a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/chat`);
  assert.deepEqual([offline.status, offline.body], [503, { error: 'Cannot load the chat. Retrying.' }]);
  const offlineMessage = await a.api(`/api/threads/${encodeURIComponent(memberRow(b.machineId))}/message`, { method: 'POST',
    headers: { origin: `http://127.0.0.1:${a.port}`, 'content-type': 'application/json', 'x-asb-phone-device-id': device.id,
      'x-asb-phone-device-name': encodeURIComponent(device.name) }, body: { messageId: 'c'.repeat(32), text: 'x' } });
  assert.deepEqual([offlineMessage.status, offlineMessage.body], [503, { error: 'Not confirmed. Try again: the session gets it only once.' }]);
});

test('contract H1: a member CLI row answers chat and takes a message with its own cli record; the home keeps the fields', async (t) => {
  const CLI_SESSION = CLI;
  const cliRow = { id: `cli:${CLI_SESSION}`, externalId: CLI_SESSION, provider: 'claude-desktop-code', providerLabel: 'Claude Code CLI',
    source: 'claude-cli', sourceId: 'claude-desktop-code', surface: 'cli', title: 'CLI member task', updatedAtMs: 1_000, cliSessionId: CLI_SESSION };
  const f = await memberServer(t, { rows: [cliRow], liveInbox: true,
    registry: [{ entrypoint: 'cli', sessionId: CLI_SESSION, messagingSocketPath: '/synthetic/cli.sock' }] });
  // The member chat: the CLI row's own transcript through `readClaudeChat`, the P1 shape.
  const chat = await f.server.chatMember(`cli:${CLI_SESSION}`);
  assert.equal(chat.status, 200);
  assert.deepEqual([chat.body.api, chat.body.threadId], [1, `cli:${CLI_SESSION}`]);
  assert.deepEqual(chat.body.turns.map((turn) => turn.text), ['Synthetic prompt.', 'Synthetic reply.']);
  const withTools = await f.server.chatMember(`cli:${CLI_SESSION}`, { tools: true });
  assert.deepEqual(withTools.body.turns.map((turn) => turn.role), ['user', 'assistant', 'tool']);
  // The member message: the CLI row takes it, one frame, and the same messageId is stored.
  f.frames.length = 0;
  assert.deepEqual(await f.server.messageMember(`cli:${CLI_SESSION}`, { messageId: 'a'.repeat(32), text: 'Hello CLI.' }, device),
    { status: 200, body: { sent: true } });
  assert.equal(f.frames.length, 1);
  assert.deepEqual(await f.server.messageMember(`cli:${CLI_SESSION}`, { messageId: 'a'.repeat(32), text: 'Hello CLI.' }, device),
    { status: 200, body: { sent: true } });
  assert.equal(f.frames.length, 1);
  // The member chat keys on the CLI session IDs, not on the surface: a CLI row with none is the peer body's 404.
  const { cliSessionId: _noIds, ...bareBase } = cliRow;
  const bare = await memberServer(t, { rows: [bareBase], liveInbox: true,
    registry: [{ entrypoint: 'cli', sessionId: CLI_SESSION, messagingSocketPath: '/synthetic/cli.sock' }] });
  assert.deepEqual(await bare.server.chatMember(`cli:${CLI_SESSION}`), { status: 404, body: { error: 'Thread not found' } });
});

const phonePost = (engine, path, body, headers = {}) => peerRequest({ member: engine.member, path, method: 'POST', body,
  headers: { authorization: `Bearer ${pairedToken}`, ...headers }, tls: { fingerprint: 'phone' } });
const upload = (engine, name, body) => phonePost(engine, '/phone/v1/files', body, { 'x-asb-file-name': encodeURIComponent(name) });
const sendFiles = (home, member, messageId, files) => phonePost(home, `/phone/v1/threads/${encodeURIComponent(memberRow(member.machineId))}/message`,
  { messageId, text: '', files });
const memberDashboardRow = async (home, member) => (await home.api('/api/dashboard?force=1')).body.threads
  .find((row) => row.id === memberRow(member.machineId));

tlsTest('two engines: phone files are stored by the session PC and removed from the home only after confirmation', async (t) => {
  const a = await engineFixture(t, 'files-home', '127.0.0.28');
  const b = await engineFixture(t, 'files-member', '127.0.0.29');
  await pairPhone(a);
  await joinBoth(t, a, b);
  assert.equal(a.group.peerStates()[0].sessions.phoneFiles, true);
  assert.equal((await memberDashboardRow(a, b)).canAttach, true);

  const headers = { 'x-asb-file-name': 'one.txt', 'x-asb-phone-device-id': 'a'.repeat(12) };
  const noCertificate = await phonePost(b, '/peer/v1/files', Buffer.from('data'), headers);
  assert.equal(noCertificate.status, 401, 'a phone token is not a member certificate');
  const tooLarge = await peerRequest({ member: b.member, path: '/peer/v1/files', method: 'POST', headers,
    body: Buffer.alloc(MAX_FILE_BYTES + 1), tls: await a.gateway.credentials() });
  assert.deepEqual([tooLarge.status, tooLarge.body], [413, { error: 'The file is too large.' }]);
  assert.deepEqual(await b.gateway.files.status(), { count: 0, bytes: 0 });

  const data = Buffer.alloc(MAX_FILE_BYTES, 0x5a);
  const first = await upload(a, '../proof.TXT', data);
  const second = await upload(a, 'notes.md', Buffer.from('notes'));
  assert.equal(first.status, 200);
  assert.equal(second.status, 200);
  const ids = [first.body.fileId, second.body.fileId];
  const messageId = '5'.repeat(32);
  const sent = await sendFiles(a, b, messageId, ids);
  assert.deepEqual([sent.status, sent.body], [200, { sent: true }]);
  assert.equal(b.frames.length, 1);
  assert.equal(a.frames.length, 0);
  assert.deepEqual(await readdir(a.gateway.files.dir), []);
  const transfer = a.sent.findLast((item) => item.path === '/peer/v1/message');
  assert.equal(transfer.body.files.length, 2);
  assert.equal(transfer.body.files.some((id) => ids.includes(id)), false);
  for (const [index, name, bytes] of [[0, 'proof.txt', data], [1, 'notes.md', Buffer.from('notes')]]) {
    const dir = path.join(b.gateway.files.dir, transfer.body.files[index]);
    const file = path.join(dir, name);
    assert.ok(b.frames[0].message.text.includes(`Attached file: ${file} (${name}, `));
    if (process.platform !== 'win32') {
      assert.equal((await stat(dir)).mode & 0o777, 0o700);
      assert.equal((await stat(file)).mode & 0o777, 0o600);
    }
    assert.deepEqual(await readFile(file), bytes);
    assert.ok((await stat(path.join(dir, '.sent'))).isFile());
  }
  assert.equal(b.frames[0].message.text.includes(a.gateway.files.dir), false);
  const repeat = await sendFiles(a, b, messageId, ids);
  assert.deepEqual([repeat.status, repeat.body], [200, { sent: true }]);
  assert.equal(b.frames.length, 1);
  assert.equal(a.sent.filter((entry) => entry.path === '/peer/v1/files').length, 2);

  const pending = await upload(a, 'pending.txt', Buffer.from('pending'));
  assert.equal(pending.status, 200);
  await b.gateway.stop();
  await pollUntil(a, () => a.group.peerStates()[0].online === false, 'the files member offline');
  const offline = await sendFiles(a, b, '6'.repeat(32), [pending.body.fileId]);
  assert.deepEqual([offline.status, offline.body], [503, { error: 'Not confirmed. Try again: the session gets it only once.' }]);
  assert.deepEqual(await readdir(a.gateway.files.dir), [pending.body.fileId]);
  assert.equal(b.frames.length, 1);
});

tlsTest('two engines: a member without the file flag can message but cannot receive attachments', async (t) => {
  const a = await engineFixture(t, 'old-files-home', '127.0.0.30');
  const b = await engineFixture(t, 'old-files-member', '127.0.0.31', { oldFiles: true });
  await pairPhone(a);
  await joinBoth(t, a, b);
  const row = await memberDashboardRow(a, b);
  assert.equal(row.canMessage, true);
  assert.notEqual(row.canAttach, true);
  const uploaded = await upload(a, 'saved.txt', Buffer.from('saved'));
  assert.equal(uploaded.status, 200);
  const refused = await sendFiles(a, b, '7'.repeat(32), [uploaded.body.fileId]);
  assert.deepEqual([refused.status, refused.body], [409, { error: 'This session cannot get messages from the phone.' }]);
  assert.equal(a.sent.some((entry) => ['/peer/v1/files', '/peer/v1/message'].includes(entry.path)), false);
  assert.deepEqual(await readdir(a.gateway.files.dir), [uploaded.body.fileId]);
  assert.deepEqual(await b.gateway.files.status(), { count: 0, bytes: 0 });
});


test('the home exposes and forwards chat cursors only with member paging support', async (t) => {
  const { createAsbServer } = await import('../src/asb-server.mjs');
  const forwarded = [];
  const row = { id: 'm:0123456789abcdef:claude-desktop-code:local_x', machineId: '0123456789abcdef', provider: 'claude-desktop-code',
    surface: 'app', remote: true, title: 'Member', updatedAtMs: 1, chat: true };
  let supported = false;
  const server = createAsbServer({ sourceToken: TOKEN, dashboardWatchPaths: [], loadDashboard: async () => ({ threads: [row], providers: [] }),
    sendTextReady: () => true,
    machineGroup: { chatOlder: () => supported,
      fetchMember: async (_, route) => {
        forwarded.push(route);
        if (route.includes('before=stale')) return { status: 400, body: { error: 'Invalid chat cursor.' } };
        return { status: 200, body: { api: 1, threadId: 'claude-desktop-code:local_x', more: true, older: 'cursor',
          turns: [{ role: 'user', text: 'Made-up turn.', atMs: 1, cut: false }] } };
      } } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const read = async (query = '') => {
    const res = await fetch(`http://127.0.0.1:${server.address().port}/api/threads/${encodeURIComponent(row.id)}/chat${query}`);
    return [res.status, await res.json()];
  };
  assert.equal((await read())[1].older, undefined);
  assert.equal(forwarded.at(-1), '/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x');
  assert.deepEqual(await read('?before=cursor'), [400, { error: 'Invalid chat cursor.' }]);
  assert.equal(forwarded.length, 1);
  supported = true;
  assert.equal((await read())[1].older, 'cursor');
  assert.equal((await read('?limit=5&before=cursor'))[0], 200);
  assert.equal(forwarded.at(-1), '/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x&limit=5&before=cursor');
  assert.deepEqual(await read('?before=stale'), [400, { error: 'Invalid chat cursor.' }]);
});

test('only the board can read and send member chat with home phone switches off', async (t) => {
  const { createSwitchboardServer: createBoard } = await import('../src/switchboard.mjs');
  const { get } = await import('node:http');
  const local = { id: 'claude-desktop-code:x', provider: 'claude-desktop-code', surface: 'app', title: 'Local', updatedAtMs: 1 };
  const remote = { ...local, id: `m:${MEMBER}:${local.id}`, remote: true, machineId: MEMBER, chat: true, canMessage: true };
  const calls = [];
  const server = createBoard({ sourceToken: TOKEN, pendingStatePath: false, palettePath: false, dashboardWatchPaths: [],
    readSources: async () => [], loadDashboard: async () => ({ providers: [], threads: [local] }),
    machineGroup: { merge: dashboard => dashboard.threads.push({ ...remote }), memberIds: () => [MEMBER],
      fetchMember: async () => ({ status: 200, body: { api: 1, threadId: local.id, more: false, turns: [] } }),
      sendPhoneMessage: async (thread, body, device) => { calls.push(device.id); return { status: 200, body: { sent: true } }; } } });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise(resolve => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const url = row => `${base}/api/threads/${encodeURIComponent(row.id)}`;
  const send = (row, headers = {}) => fetch(`${url(row)}/message`, { method: 'POST', headers: { origin: base, ...headers },
    body: JSON.stringify({ messageId: 'b'.repeat(32), text: 'Hello' }) });
  const phone = { 'x-asb-phone-device-id': 'phone' };
  const foreign = { origin: 'https://foreign.invalid' };
  assert.equal((await fetch(`${url(remote)}/chat`, { headers: foreign })).status, 403);
  assert.equal(await new Promise((resolve, reject) => get(`${url(remote)}/chat`, { headers: { host: 'foreign.invalid' } },
    res => { res.resume(); resolve(res.statusCode); }).on('error', reject)), 403);
  assert.equal((await send(remote, foreign)).status, 403);
  assert.equal((await send(local)).status, 404);
  assert.equal((await fetch(`${url(local)}/chat`)).status, 404);
  assert.equal((await send(remote, phone)).status, 404);
  assert.equal((await fetch(`${url(remote)}/chat`, { headers: phone })).status, 404);
  assert.equal((await fetch(`${url(remote)}/chat`)).status, 200);
  assert.equal((await send(remote)).status, 200);
  assert.deepEqual(calls, ['loopback']);
});
