// The machine group's session export, the merge of peer rows, the pinned TLS client, and the poller of each member.
import { createHash } from 'node:crypto';
import https from 'node:https';
import { createSecureContext } from 'node:tls';
import { promisify } from 'node:util';
import { gunzip } from 'node:zlib';
import { ACTION_AT, CLAUDE_QUESTION, MEMBER_BOARD_CHAT, MEMBER_FILES, MEMBER_PHONE_CHAT, MEMBER_PHONE_MESSAGE, OFFLINE_MEMBER, QUESTION_AT, byRowTime, rowEffortValue, rowModelValue, sessionKeyLookup, sessionMessageKeys, sortSessionMessages, switchboardRefreshInterval } from './switchboard.mjs';
import { checkedApproval, checkedQuestions } from './claude-questions.mjs';
import { SESSION_MESSAGE_WINDOW_MS } from './codex-data.mjs';
import { formatCompactReference, rowReference, shortReference, validScopeTag } from './session-references.mjs';
import { validSessions } from './usage-aggregation.mjs';

const gunzipAsync = promisify(gunzip);
export const MEMBER_MESSAGE_KEYS = Symbol('ASB member session message keys');
// The native key -> row ID map of the merged dashboard: local keys and the keys of every member.
const ROW_KEY_LOOKUP = Symbol('ASB row key lookup');
export const MAX_REPLY_BYTES = 4 * 1024 * 1024;
// The most that a member reads from an export: validExport reads 5000 rows and 500 incoming messages. The byte limit leaves room for
// the incoming messages and the envelope.
const MAX_EXPORT_ROWS = 5000;
const MAX_EXPORT_INCOMING = 500;
const MAX_EXPORT_BYTES = MAX_REPLY_BYTES - 512 * 1024;
export const OFFLINE_KEEP_MS = 600_000;
const KIND_ORDER = ['lan', 'zerotier', 'tailscale'];
const BACKOFF_MS = [5_000, 10_000, 30_000];
// A kept connection closes after 30 s without traffic, before the 65 s keep-alive timeout of the member gateway.
export const PEER_IDLE_SOCKET_MS = 30_000;
const FREE_SOCKETS = 2;
const sha256 = (value) => createHash('sha256').update(value).digest('hex');

// The row fields that go to group members (plan 9.2), with their types.
// `questionAtMs` is the time of the latest open question, sent only while `questionPending`; the merge keeps it as `QUESTION_AT`.
// `actionAtMs` is the time of the current permission request, sent only while `actionRequired`; the merge keeps it as `ACTION_AT`.
const STRING = (value) => typeof value === 'string' && value.length <= 4096;
const NUMBER = (value) => typeof value === 'number' && Number.isFinite(value);
const BOOLEAN = (value) => typeof value === 'boolean';
const POSITIVE_COUNT = (value) => Number.isSafeInteger(value) && value > 0;
const fields = (value, names) => value !== null && typeof value === 'object' && !Array.isArray(value)
  && Object.keys(value).sort().join(',') === [...names].sort().join(',');
export const EXPORT_FIELDS = {
  id: STRING, externalId: STRING, provider: STRING, providerLabel: STRING, surface: (value) => ['app', 'cli'].includes(value),
  inTerminal: (value) => value === true,
  title: STRING, cwd: STRING, projectName: STRING, archived: BOOLEAN, updatedAtMs: NUMBER, subagentCount: NUMBER,
  state: (value) => ['working', 'waiting', 'idle', 'unknown'].includes(value), reason: STRING, workingSinceMs: NUMBER,
  nativeUnread: (value) => value === null || BOOLEAN(value), readStatus: STRING, questionPending: BOOLEAN, questionAtMs: NUMBER, actionRequired: BOOLEAN, actionAtMs: NUMBER,
  lastOutcome: STRING, processEnded: BOOLEAN, failedAtMs: NUMBER, completionAtMs: NUMBER, limitResetsAtMs: NUMBER,
  backgroundCommands: POSITIVE_COUNT, backgroundAgents: POSITIVE_COUNT,
  sourceId: STRING, sourceLabel: STRING, sourceColor: (value) => value === null || STRING(value), sourceShowMarker: BOOLEAN, sourceCount: NUMBER,
  referenceScope: validScopeTag, referenceUnavailable: STRING,
  // '' is not a known value: the row fields are absent when unknown, never empty.
  model: (value) => rowModelValue(value) !== '' && rowModelValue(value) === value,
  effort: (value) => rowEffortValue(value) !== '' && rowEffortValue(value) === value,
};
// The phone message row fields of P2b (canMessage/messageReason). validExport reads them separately, so a bad value drops only that
// field and the row stays; they never go on the plain export, only on the group sessions reply (which reads them from the rows).
const MESSAGE_FIELDS = new Set(['canMessage', 'messageReason']);
// The model and effort fields: checked on their own too, so a bad value drops only that field and the row stays.
const OPTIONAL_FIELDS = new Set(['model', 'effort']);
const pick = (row) => Object.fromEntries(Object.keys(EXPORT_FIELDS).filter((key) => row[key] !== undefined && !MESSAGE_FIELDS.has(key)
  && !(OPTIONAL_FIELDS.has(key) && !EXPORT_FIELDS[key](row[key])))
  .map((key) => [key, typeof row[key] === 'string' ? row[key].toWellFormed() : row[key]]));

// Plan 9.2: the local rows only, with their native message keys and the incoming messages from senders on other machines.
// Archived rows stay out, so the Archive filter of a member shows only its own archived rows.
export function exportLocalSessions(dashboard, self, nowMs = Date.now()) {
  // A member needs the time of an open question to tell a new question from one that the user read, and the times of a question
  // and of a permission request to tell one that the session made after the start of a mute.
  const rows = (dashboard.threads || []).filter((row) => !row.remote && !row.remoteCache && !row.archived)
    .map((row) => pick({ ...row, ...(row.questionPending && row[QUESTION_AT] > 0 ? { questionAtMs: row[QUESTION_AT] } : {}),
      ...(row.actionRequired && row[ACTION_AT] > 0 ? { actionAtMs: row[ACTION_AT] } : {}) }));
  const ids = new Set(rows.map((row) => row.id));
  const { keysByRow, unresolved } = sessionMessageKeys(dashboard);
  // In row order with sorted keys and messages, so the scan order of the source threads does not move the export tag.
  const keys = Object.fromEntries(rows.filter((row) => keysByRow.has(row.id)).map((row) => [row.id, [...keysByRow.get(row.id)].sort()]));
  const text = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
  const incoming = unresolved.filter((message) => ids.has(message.to)).map(({ to, from, atMs }) => ({ to, from, atMs }))
    .sort((a, b) => a.atMs - b.atMs || text(a.to, b.to) || text(a.from, b.from));
  return { api: 1, machineId: self.machineId, name: self.name, generatedAtMs: nowMs,
    refreshIntervalMs: switchboardRefreshInterval({ threads: rows }), rows, keys, incoming };
}

// The JSON body and its tag. The tag leaves out the time, so an unchanged list gives 304.
// A member drops a reply of more than MAX_EXPORT_ROWS rows or MAX_REPLY_BYTES bytes whole and shows this machine offline,
// so a longer list sends only its newest rows.
export function exportBody(exported) {
  let body = JSON.stringify(exported);
  if (exported.rows.length > MAX_EXPORT_ROWS || Buffer.byteLength(body) > MAX_EXPORT_BYTES) {
    let bytes = 0;
    const newest = [...exported.rows].sort((left, right) => right.updatedAtMs - left.updatedAtMs).slice(0, MAX_EXPORT_ROWS)
      .filter((row) => (bytes += Buffer.byteLength(JSON.stringify([row, row.id, exported.keys[row.id]]))) <= MAX_EXPORT_BYTES);
    const kept = new Set(newest);
    const ids = new Set(newest.map((row) => row.id));
    const rows = exported.rows.filter((row) => kept.has(row));
    exported = { ...exported, refreshIntervalMs: switchboardRefreshInterval({ threads: rows }), rows,
      keys: Object.fromEntries(Object.entries(exported.keys).filter(([id]) => ids.has(id))),
      incoming: exported.incoming.filter((message) => ids.has(message.to)).slice(0, MAX_EXPORT_INCOMING) };
    body = JSON.stringify(exported);
  }
  const { generatedAtMs: _, ...content } = exported;
  return { body, etag: `"${sha256(JSON.stringify(content))}"` };
}

// The next-step card of a member row: the same fields as a local card, strict, or null. A bad field drops only the card.
function checkedNextStep(value) {
  if (typeof value?.requestId !== 'string' || !/^[0-9a-f]{32}$/.test(value.requestId) || typeof value.live !== 'boolean') return null;
  // The card's request ID must be the next-step ID of a card, not any 32 hex characters.
  if (value.kind !== 'next-step') return null;
  if (value.unavailable !== undefined && (typeof value.unavailable !== 'string' || value.unavailable.length > 200)) return null;
  if (!Array.isArray(value.appActions) || value.appActions.length > 8
    || !value.appActions.every((label) => typeof label === 'string' && [...label].length >= 1 && [...label].length <= 200)) return null;
  const questions = checkedQuestions(value.questions);
  return questions ? { kind: 'next-step', requestId: value.requestId, questions, live: value.live, appActions: value.appActions,
    ...(value.unavailable !== undefined ? { unavailable: value.unavailable } : {}) } : null;
}

// Optional content from newer members. A bad request does not drop the row.
function checkedPhoneRequest(value) {
  if (typeof value?.requestId !== 'string' || !/^[0-9a-f]{32}$/.test(value.requestId)) return null;
  const { kind, requestId } = value;
  if (kind === 'question') {
    const questions = checkedQuestions(value.questions);
    if (questions) return { kind, requestId, questions };
  } else if (kind === 'approval') {
    const approval = checkedApproval(value.approval);
    if (approval) return { kind, requestId, approval };
  } else if (kind === 'next-step') {
    return checkedNextStep(value);
  }
  return null;
}

// A reply from a member: only valid rows and the whitelisted fields.
export function validExport(value, member) {
  if (!value || typeof value !== 'object' || value.api !== 1 || value.machineId !== member.machineId || !Array.isArray(value.rows)
    || value.rows.length > MAX_EXPORT_ROWS || !value.keys || typeof value.keys !== 'object' || Array.isArray(value.keys) || !Array.isArray(value.incoming)) return null;
  const rows = value.rows.filter((row) => row && typeof row === 'object' && typeof row.id === 'string' && row.id && row.id.length <= 512
    && row.provider !== 'claude-duet'
    // The message, model, and effort fields are read below: a bad one drops only that field, never the row.
    && Object.keys(EXPORT_FIELDS).every((key) => MESSAGE_FIELDS.has(key) || OPTIONAL_FIELDS.has(key)
      || row[key] === undefined || EXPORT_FIELDS[key](row[key]))).map((row) => {
    const phoneRequest = checkedPhoneRequest(row.phoneRequest);
    // A second request goes only with an approval: the open question of the same session.
    const phoneQuestion = phoneRequest?.kind === 'approval' && row.phoneQuestion?.kind === 'question' ? checkedPhoneRequest(row.phoneQuestion) : null;
    // A bad message field drops only that field.
    return { ...pick(row), ...(BOOLEAN(row.canMessage) ? { canMessage: row.canMessage } : {}),
      ...(['unsupported', 'not-live', 'relay'].includes(row.messageReason) ? { messageReason: row.messageReason } : {}),
      ...(row.chat === true ? { chat: true } : {}),
      ...(phoneRequest ? { phoneRequest } : {}), ...(phoneQuestion ? { phoneQuestion } : {}) };
  });
  const ids = new Set(rows.map((row) => row.id));
  const keys = Object.fromEntries(Object.entries(value.keys).filter(([id, list]) => ids.has(id) && Array.isArray(list))
    .map(([id, list]) => [id, list.filter((key) => typeof key === 'string' && key && key.length <= 300).slice(0, 64)]));
  const incoming = value.incoming.filter((message) => message && ids.has(message.to) && typeof message.from === 'string'
    && message.from && message.from.length <= 300 && NUMBER(message.atMs)).slice(0, MAX_EXPORT_INCOMING)
    .map(({ to, from, atMs }) => ({ to, from, atMs }));
  const phoneAnswers = value.phoneAnswers && BOOLEAN(value.phoneAnswers.approve) && BOOLEAN(value.phoneAnswers.recent)
    ? { approve: value.phoneAnswers.approve, recent: value.phoneAnswers.recent } : null;
  // Contract P2b: the exact phoneMessages shape, else only that flag drops.
  const messages = value.phoneMessages;
  const phoneMessages = fields(messages, ['api', 'device', 'chat', 'message']) && messages.api === 1
    && BOOLEAN(messages.device) && BOOLEAN(messages.chat) && BOOLEAN(messages.message)
    ? { api: 1, device: messages.device, chat: messages.chat, message: messages.message } : null;
  // Contract T: the member's tool items of the chat. Only boolean true, and never a key of phoneMessages.
  const phoneTools = value.phoneTools === true;
  return { refreshIntervalMs: value.refreshIntervalMs === 2_000 ? 2_000 : 5_000, rows, keys, incoming,
    ...(phoneAnswers ? { phoneAnswers } : {}), ...(phoneMessages ? { phoneMessages } : {}), ...(phoneTools ? { phoneTools } : {}),
    ...(value.phoneFiles === true ? { phoneFiles: true } : {}),
    ...(value.boardChat === true ? { boardChat: true } : {}), ...(value.chatOlder === true ? { chatOlder: true } : {}) };
}

// Plan 13.4.3: add the rows of each member to this engine's dashboard, in place.
export function mergePeerRows(dashboard, peerStates, self, nowMs = Date.now()) {
  const local = sessionMessageKeys(dashboard);
  const peerRows = [];
  const peerKeys = [];
  const peerIncoming = [];
  for (const peer of peerStates) {
    const { member, sessions } = peer;
    if (!sessions || !peer.lastOkAtMs || member.machineId === self.machineId) continue;
    const offline = !peer.online;
    if (offline && nowMs - peer.lastOkAtMs >= OFFLINE_KEEP_MS) continue;
    const rowId = (id) => `m:${member.machineId}:${id}`;
    const flags = offline ? null : sessions.phoneMessages;
    for (const { referenceScope, referenceUnavailable, questionAtMs, actionAtMs, phoneRequest, phoneQuestion, canMessage, messageReason, chat, ...row } of sessions.rows) {
      // The machine comes only from the pinned member; a member with no scope tag is an older ASB.
      // A member-sent code only blocks: with no tag, 'ambiguous-source' (a shared CLI row) replaces 'old-peer'.
      const reference = !referenceScope && referenceUnavailable === 'ambiguous-source' ? { referenceUnavailable }
        : rowReference(row, { machineId: member.machineId, sourceId: row.sourceId, scopeTag: referenceScope }, 'old-peer');
      const compactReference = typeof reference.reference === 'string' ? formatCompactReference(reference.reference) : null;
      // A member row has no sourceName, so the host is the provider fallback.
      const sessionReference = shortReference(row);
      // The question and permission times are not row fields: the tracker reads them from QUESTION_AT and ACTION_AT, as for a local row.
      const boardChat = !offline && sessions.boardChat === true;
      const memberMessage = (boardChat || flags?.message === true) && typeof canMessage === 'boolean';
      // Contract H1: a Desktop app row, or a Claude Code CLI row whose member set `chat`. Contract H2: an OpenCode row whose
      // member set `chat`. Contract H3: a Codex row whose member set `chat` (a resolvable rollout). An agy or Pi row whose member set `chat`.
      const reader = (row.provider === 'claude-desktop-code'
        ? (row.surface === 'app' || (row.surface === 'cli' && chat === true))
        : ['opencode', 'codex', 'antigravity', 'pi', 'mcode'].includes(row.provider) && chat === true);
      peerRows.push(Object.defineProperties({ ...row, ...reference, ...(compactReference ? { compactReference } : {}), ...(sessionReference ? { sessionReference } : {}), id: rowId(row.id),
        machineId: member.machineId, machineName: member.name, remote: true, globalId: `${member.machineId}:${row.id}`,
        remoteCache: false, canOpen: false, appDeepLink: '',
        ...(memberMessage ? { canMessage, ...(typeof messageReason === 'string' ? { messageReason } : {}) } : {}),
        ...(flags?.message === true && canMessage === true && sessions.phoneFiles === true ? { [MEMBER_FILES]: true } : {}),
        ...(reader && (boardChat ? chat === true : flags?.chat === true) ? { chat: true } : {}),
        ...(offline ? { state: 'unknown', reason: `${member.name} is not reachable.`, workingSinceMs: 0, [OFFLINE_MEMBER]: true } : {}) },
      { [MEMBER_BOARD_CHAT]: { value: boardChat }, [MEMBER_PHONE_CHAT]: { value: flags?.chat === true && reader },
        [MEMBER_PHONE_MESSAGE]: { value: flags?.message === true },
        [QUESTION_AT]: { value: questionAtMs || 0 }, [ACTION_AT]: { value: actionAtMs || 0 },
        [CLAUDE_QUESTION]: { value: offline ? [] : [phoneRequest, phoneQuestion].filter(Boolean) } }));
    }
    for (const [id, keys] of Object.entries(sessions.keys)) peerKeys.push([rowId(id), keys]);
    for (const message of sessions.incoming) peerIncoming.push({ ...message, to: rowId(message.to) });
  }
  // A remote-cache row is the claude.ai view of a session that a member runs: the member's row replaces it.
  const peerBridge = new Map(peerKeys.flatMap(([rowId, keys]) => keys.filter((key) => key.startsWith('bridge:')).map((key) => [key, rowId])));
  const replaced = new Map();
  for (const row of dashboard.threads) {
    const key = row.remoteCache ? (local.keysByRow.get(row.id) || []).find((item) => peerBridge.has(item)) : undefined;
    if (key) replaced.set(row.id, peerBridge.get(key));
  }
  dashboard.threads = [...dashboard.threads.filter((row) => !replaced.has(row.id)), ...peerRows].sort(byRowTime);
  const rowIds = new Set(dashboard.threads.map((row) => row.id));
  Object.defineProperty(dashboard, MEMBER_MESSAGE_KEYS, { value: new Map(peerKeys), configurable: true });
  const lookup = sessionKeyLookup([...local.ambiguous.map((key) => [key, null]),
    ...[...local.keysByRow].flatMap(([rowId, keys]) => keys.map((key) => [key, replaced.get(rowId) || rowId])),
    ...peerKeys.flatMap(([rowId, keys]) => keys.map((key) => [key, rowId]))]);
  Object.defineProperty(dashboard, ROW_KEY_LOOKUP, { value: lookup, configurable: true });
  const sinceMs = nowMs - SESSION_MESSAGE_WINDOW_MS;
  const messages = new Map();
  const keep = (from, to, atMs) => {
    if (from && from !== to && rowIds.has(from) && rowIds.has(to) && atMs >= sinceMs && atMs <= nowMs + 5_000) {
      messages.set(`${from}\0${to}\0${atMs}`, { from, to, atMs });
    }
  };
  for (const { from, to, atMs } of dashboard.messages || []) keep(replaced.get(from) || from, replaced.get(to) || to, atMs);
  for (const { from, to, atMs } of [...local.unresolved, ...peerIncoming]) keep(lookup.get(from), replaced.get(to) || to, atMs);
  dashboard.messages = sortSessionMessages([...messages.values()]);
  dashboard.refreshIntervalMs = switchboardRefreshInterval(dashboard);
  return dashboard;
}

// The native key -> row ID map of a dashboard: the merged map when the group merge ran, else the local keys only.
export function rowKeyLookup(dashboard) {
  if (dashboard?.[ROW_KEY_LOOKUP]) return dashboard[ROW_KEY_LOOKUP];
  const { keysByRow, ambiguous } = sessionMessageKeys(dashboard);
  return sessionKeyLookup([...ambiguous.map((key) => [key, null]), ...[...keysByRow].flatMap(([rowId, keys]) => keys.map((key) => [key, rowId]))]);
}

export const MAX_ACTIVITY_MESSAGES = 20_000;
// A busy member's activity reply (20,000 messages and up to 50,000 usage records) can be larger than MAX_REPLY_BYTES.
export const MAX_ACTIVITY_BYTES = 16 * 1024 * 1024;
const MAX_ACTIVITY_USAGE = 50_000;
const ACTIVITY_GROUPS = ['accepted', 'written', 'held', 'not-sent', 'unknown'];
const ACTIVITY_REASONS = ['', 'Refused', 'Denied', 'Dropped', 'Expired', 'Machine offline', 'Too large', 'Rate limited', 'Not sent'];
const COUNT = (value) => NUMBER(value) && value >= 0;
const KEY = (value) => typeof value === 'string' && value.length >= 1 && value.length <= 300;
// A member's activity reply (contract 4): only valid records with only the contract fields, so no text or other key goes on.
export function validActivity(value) {
  if (!value || typeof value !== 'object' || !Array.isArray(value.messages) || !Array.isArray(value.usage)) return null;
  const messages = value.messages.filter((item) => item && typeof item === 'object' && KEY(item.id) && item.id.length <= 128 && KEY(item.from)
    && KEY(item.to) && NUMBER(item.atMs) && ACTIVITY_GROUPS.includes(item.status) && ACTIVITY_REASONS.includes(item.reason)
    && ['in', 'out', 'both'].includes(item.direction)).slice(-MAX_ACTIVITY_MESSAGES)
    .map(({ id, from, to, atMs, status, reason, direction, hash, label, text }) => ({ id, from, to, atMs, status, reason, direction,
      ...(typeof hash === 'string' && /^[0-9a-f]{16}$/.test(hash) ? { hash } : {}),
      label: typeof label === 'string' && label.length <= 120 ? label : '',
      text: typeof text === 'string' && Array.from(text).length <= 2001 ? text : null }));
  const usage = value.usage.filter((item) => item && typeof item === 'object' && typeof item.app === 'string' && item.app.length <= 200
    && typeof item.model === 'string' && item.model.length <= 200 && NUMBER(item.hourMs) && item.tokens && typeof item.tokens === 'object'
    && ['uncached', 'cacheRead', 'cacheWrite', 'output'].every((key) => COUNT(item.tokens[key]))).slice(0, MAX_ACTIVITY_USAGE)
    .map(({ app, model, hourMs, tokens }) => ({ app, model, hourMs, tokens: { uncached: tokens.uncached, cacheRead: tokens.cacheRead,
      cacheWrite: tokens.cacheWrite, output: tokens.output } }));
  const scan = value.scan && typeof value.scan === 'object' && BOOLEAN(value.scan.complete) && COUNT(value.scan.files) && COUNT(value.scan.scannedFiles)
    ? { complete: value.scan.complete, files: value.scan.files, scannedFiles: value.scan.scannedFiles } : { complete: true, files: 0, scannedFiles: 0 };
  // An older member sends no sessions: all its usage is usage with no session.
  return { messages, usage, scan, ...(Array.isArray(value.sessions) ? { sessions: validSessions(value.sessions) } : {}) };
}

// The last address that worked first, then LAN, ZeroTier, and Tailscale.
export function addressOrder(addresses, lastAddress = '') {
  return [...addresses].sort((left, right) => (right.address === lastAddress) - (left.address === lastAddress)
    || KIND_ORDER.indexOf(left.kind) - KIND_ORDER.indexOf(right.kind));
}

// The kept connections of GET requests: one agent for each address, port, pin, and own certificate (two members on different LANs can
// have the same private address and port). The agent has the secure context of that client certificate, made once. The own certificate
// is in the key because the agents belong to the process: tests that run several engines in one process must not share a client
// certificate, because a member saves the hello query for the certificate that sends it. The count of agents is small (a few addresses
// for each member), and an agent with no socket costs no resource.
const agents = new Map();
// key and cert on Linux, pfx and passphrase on Windows; the own fingerprint is not a TLS option.
const clientCertificate = ({ fingerprint: _own, ...certificate }) => certificate;
function agentFor(address, port, fingerprint, tls) {
  const key = `${address}|${port}|${fingerprint}|${tls.fingerprint}`;
  let entry = agents.get(key);
  if (!entry) {
    // The minimum version is a context option: with a secureContext, the same option of the agent does not count.
    // No session cache: each new connection makes a full handshake, so the pin check reads the certificate that the member sends now.
    const agent = new https.Agent({ keepAlive: true, keepAliveMsecs: PEER_IDLE_SOCKET_MS, timeout: PEER_IDLE_SOCKET_MS, maxFreeSockets: FREE_SOCKETS,
      maxCachedSessions: 0, minVersion: 'TLSv1.3', rejectUnauthorized: false,
      secureContext: createSecureContext({ ...clientCertificate(tls), minVersion: 'TLSv1.3' }) });
    entry = { agent, fingerprint };
    agents.set(key, entry);
  }
  return entry.agent;
}

// Closes the kept connections of the member with this pin. The poller of a member calls it when it stops: the member left the
// group, or the engine stopped.
export function closePeerAgents(fingerprint) {
  for (const [key, entry] of agents) {
    if (entry.fingerprint !== fingerprint) continue;
    entry.agent.destroy();
    agents.delete(key);
  }
}

// The sockets that passed the pin check, with their pin. A kept socket carries it, so its next request needs no new check.
const pinned = new WeakMap();

// A GET uses the kept connection of its address. A GET that fails on such a socket before any reply byte (the member closed the
// socket) goes again on a new connection, one time, in the rest of the same timeout. Other methods always use a new connection:
// after a hand-off, a failure on a reused socket cannot tell whether the member has the request, and a POST must not go out two times.
function requestOnce(options) {
  const startedAt = Date.now();
  return attemptOnce(options, options.method === 'GET').catch((error) => {
    const leftMs = options.timeoutMs - (Date.now() - startedAt);
    if (!error.stale || leftMs <= 0) throw error;
    return attemptOnce({ ...options, timeoutMs: leftMs, handoffMs: leftMs }, false);
  });
}

// handoffMs limits the time before request.end; after it the request can use the rest of timeoutMs.
// maxBytes limits the reply, also after gunzip.
function attemptOnce({ address, port, fingerprint, path, method, body, headers, etag, tls, timeoutMs, handoffMs = timeoutMs, maxBytes = MAX_REPLY_BYTES }, kept) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let handedOff = false;
    let reused = false;
    let replied = false;
    let timer;
    const done = (error, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      // After request.end the member can have the request: its outcome is not known.
      // stale: a kept socket failed before the reply started, so another connection can try the request again.
      if (error) { request.destroy(); reject(Object.assign(error, { handedOff, stale: reused && !replied && error.code !== 'timeout' })); } else resolve(value);
    };
    const startedAt = Date.now();
    const expire = () => done(Object.assign(new Error('timeout'), { code: 'timeout' }));
    const raw = Buffer.isBuffer(body);
    const bytes = raw || body === undefined ? body : Buffer.from(JSON.stringify(body));
    const request = https.request({ host: address, port, path, method, minVersion: 'TLSv1.3', rejectUnauthorized: false,
      ...(kept ? { agent: agentFor(address, port, fingerprint, tls) } : { agent: false, ...clientCertificate(tls) }),
      headers: { 'accept-encoding': 'gzip', ...(etag ? { 'if-none-match': etag } : {}),
        ...(bytes ? { 'content-type': raw ? 'application/octet-stream' : 'application/json', 'content-length': bytes.length } : {}), ...headers } }, (response) => {
      replied = true;
      const chunks = [];
      let size = 0;
      response.on('data', (chunk) => {
        size += chunk.length;
        if (size > maxBytes) done(Object.assign(new Error('too-large'), { code: 'too-large' }));
        else chunks.push(chunk);
      });
      response.on('error', (error) => done(error));
      response.on('end', async () => {
        let data = Buffer.concat(chunks);
        try {
          if (response.headers['content-encoding'] === 'gzip') data = await gunzipAsync(data, { maxOutputLength: maxBytes });
        } catch { done(Object.assign(new Error('too-large'), { code: 'too-large' })); return; }
        let value = null;
        if (data.length) try { value = JSON.parse(data.toString('utf8')); } catch { done(new Error('invalid-json')); return; }
        done(null, { status: response.statusCode, etag: response.headers.etag || '', body: value, address });
      });
    });
    // After https.request: a bad port throws there, and a timer must not touch a request that does not exist.
    timer = setTimeout(expire, Math.min(handoffMs, timeoutMs));
    request.on('error', (error) => done(error));
    // The request goes out only after the server certificate matches the pin, so no code or header reaches another machine.
    request.on('socket', (socket) => {
      const mismatch = () => done(Object.assign(new Error('pin-mismatch'), { code: 'pin-mismatch' }));
      const send = () => {
        handedOff = true;
        clearTimeout(timer);
        timer = setTimeout(expire, timeoutMs - (Date.now() - startedAt));
        request.end(bytes);
      };
      // A kept socket has the mark of its own check for this pin. A socket that is open (it has a cipher) and has no such mark
      // never carries the request; a new socket has no cipher until its handshake ends.
      if (pinned.get(socket) === fingerprint) { reused = true; send(); return; }
      if (socket.getCipher()) { mismatch(); return; }
      socket.once('secureConnect', () => {
        const raw = socket.getPeerCertificate(true)?.raw;
        if (!raw || sha256(raw) !== fingerprint) { mismatch(); return; }
        pinned.set(socket, fingerprint);
        send();
      });
    });
  });
}

// Tries the member addresses in order; returns { status, etag, body, address } of the first address that answers.
// A GET tries each address for timeoutMs. Other methods have one total timeoutMs, and go to the next address only when
// the request did not go out: an error with `handedOff` ends the attempt, so a member never gets the same POST twice.
// Before the handoff each address of a non-GET request gets an equal share of the time that is left, so one address
// that hangs does not use it all.
export async function peerRequest({ member, path, method = 'GET', body, headers, etag, tls, timeoutMs = 4000, lastAddress = '', maxBytes = MAX_REPLY_BYTES }) {
  let failure = new Error('no-address');
  const deadline = Date.now() + timeoutMs;
  const addresses = addressOrder(member.addresses, lastAddress);
  for (const [index, { address }] of addresses.entries()) {
    const remainingMs = method === 'GET' ? timeoutMs : deadline - Date.now();
    if (remainingMs <= 0) break;
    const handoffMs = method === 'GET' ? timeoutMs : remainingMs / (addresses.length - index);
    try { return await requestOnce({ address, port: member.port, fingerprint: member.certFingerprint, path, method, body, headers, etag, tls, timeoutMs: remainingMs, handoffMs, maxBytes }); }
    catch (error) {
      failure = error;
      if (method !== 'GET' && error.handedOff) throw error;
    }
  }
  throw failure;
}

// The ASB version of a hello or of the saved versions; a bad value gives an empty one.
const validVersion = (v) => typeof v === 'string' && v.length <= 40 && /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(v);
export const asbVersionOf = (value) => ({ asbVersion: validVersion(value?.asbVersion) ? value.asbVersion : '',
  asbBuild: typeof value?.asbBuild === 'string' && value.asbBuild.length === 40 && /^[0-9a-f]{40}$/.test(value.asbBuild) ? value.asbBuild : '',
  asbBuildAtMs: Number.isSafeInteger(value?.asbBuildAtMs) && value.asbBuildAtMs > 0 ? value.asbBuildAtMs : 0 });
// The update state of a hello: `{ state: 'idle' | 'running' | 'failed', error }`. An older ASB sends none.
const updateOf = (value) => ['running', 'failed'].includes(value?.state)
  ? { state: value.state, error: typeof value.error === 'string' && value.error.length <= 200 && !/\p{Cc}/u.test(value.error) ? value.error.toWellFormed() : '' }
  : { state: 'idle', error: '' };
// One poller per member: sessions, group, and hello, each on its own timer.
// helloQuery gives the query of the hello request: the current network of this machine, or ''. onCatchUp runs after each hello that
// the member answers and when the member comes online (the board sync pull). helloMs gives the time to the next hello.
export function createPeerPoller({ member, tls, validAddresses, request = peerRequest, onGroup = () => {}, onChange = () => {},
  onRemoved = () => {}, onCatchUp = () => {}, helloQuery = async () => '', helloMs = () => 60_000, now = Date.now, timers = { setTimeout, clearTimeout } }) {
  // lastAddress is the address that the last read-only poll proved; the relay sends its delivery there first.
  const state = { member: { ...member }, online: false, lastOkAtMs: 0, sessions: null, error: '', lastAddress: '' };
  let etag = '';
  let failures = 0;
  let stopped = false;
  const handles = new Set();
  const later = (delayMs, run) => {
    if (stopped) return null;
    const handle = timers.setTimeout(() => { handles.delete(handle); if (!stopped) run(); }, delayMs);
    handle?.unref?.();
    handles.add(handle);
    return handle;
  };
  // A stopped poller means that the member left the group, changed its pin, or the engine stopped: its kept connections close too.
  const stop = () => { stopped = true; for (const handle of handles) timers.clearTimeout(handle); handles.clear(); closePeerAgents(state.member.certFingerprint); };
  const call = async (path) => {
    const reply = await request({ member: state.member, path, etag: path === '/peer/v1/sessions' ? etag : undefined, tls: await tls(), lastAddress: state.lastAddress });
    state.lastAddress = reply.address || state.lastAddress;
    // The member removed this machine: poll no more.
    if (reply.status === 410) {
      if (!stopped) { stop(); onRemoved(); }
      throw new Error('removed');
    }
    return reply;
  };
  const pollSessions = async () => {
    let changed = false;
    try {
      const reply = await call('/peer/v1/sessions');
      if (reply.status === 200) {
        const sessions = validExport(reply.body, state.member);
        if (!sessions) throw new Error('invalid-reply');
        state.sessions = sessions;
        etag = reply.etag;
        changed = true;
      } else if (reply.status !== 304) throw new Error(`http-${reply.status}`);
      failures = 0;
      state.lastOkAtMs = now();
      state.error = '';
      if (!state.online) { state.online = true; changed = true; Promise.resolve(onCatchUp()).catch(() => {}); }
    } catch (error) {
      failures += 1;
      state.error = error.code || error.message;
      if (failures >= 3 && state.online) { state.online = false; changed = true; }
    }
    if (stopped) return;
    if (changed) onChange();
    later(failures ? BACKOFF_MS[Math.min(failures, BACKOFF_MS.length) - 1] : Math.max(2_000, state.sessions?.refreshIntervalMs || 5_000), pollSessions);
  };
  const pollGroup = async () => {
    try {
      const reply = await call('/peer/v1/group');
      if (reply.status === 200 && !stopped) await onGroup(reply.body);
    } catch {}
    later(30_000, pollGroup);
  };
  let helloHandle = null;
  const pollHello = async () => {
    helloHandle = null;
    try {
      const reply = await call(`/peer/v1/hello${await helloQuery()}`);
      const value = reply.body;
      if (reply.status === 200 && value?.machineId === state.member.machineId) {
        Object.assign(state.member, asbVersionOf(value), { canUpdate: value.canUpdate === true, update: updateOf(value.update) });
      }
      // The addresses stay in memory only, until the saved entry of the member changes.
      if (reply.status === 200 && value?.machineId === state.member.machineId && validAddresses(value.addresses) && Number.isInteger(value.port)
        && value.port >= 1024 && value.port <= 65535) {
        state.member.addresses = value.addresses;
        state.member.port = value.port;
      }
      if (reply.status === 200 && value?.machineId === state.member.machineId && !stopped) await onCatchUp();
    } catch {}
    helloHandle = later(helloMs(), pollHello);
  };
  return {
    state,
    // The next hello comes after helloMs from now. A hello that runs now sets its own next time.
    rescheduleHello: () => {
      if (!helloHandle) return;
      timers.clearTimeout(helloHandle);
      handles.delete(helloHandle);
      helloHandle = later(helloMs(), pollHello);
    },
    start: () => { pollHello(); pollSessions(); later(30_000, pollGroup); },
    stop,
  };
}
