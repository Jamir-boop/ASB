import { createHash, randomUUID, timingSafeEqual } from 'node:crypto';
import { readFileSync, watch } from 'node:fs';
import { mkdir, rename, writeFile } from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { promisify } from 'node:util';
import { gzip } from 'node:zlib';
import { ASB_APP_ID } from '../scripts/asb-icon.mjs';
import { DashboardSnapshot } from './dashboard-snapshot.mjs';
import { acceptsGzip, exactKeys, gzipHead, gzipWithTail, parseBooleanSearchParam, readJsonBody, sendJson,
  threadNotFound } from './local-http.mjs';
import { USAGE_PERIODS } from './usage-aggregation.mjs';
import { CLAUDE_QUESTION, DRAWER_DURATIONS_MS, MUTE_DURATIONS_MS, MEMBER_BOARD_CHAT, MEMBER_PHONE_CHAT, MEMBER_PHONE_MESSAGE, NEXT_STEP, OFFLINE_MEMBER, QUESTION_TEXT, REAL_QUESTION, SOURCE_DIR } from './switchboard.mjs';
import { AGY_MAILBOX_TTL_MS, safeAgyText } from './agy-mailbox.mjs';
import { AGY_NO_FORM, AGY_QUESTION_OPEN, AGY_TRANSCRIPT_PATH } from './antigravity-data.mjs';
import { readAgyChat, readAgyChatReply } from './agy-chat.mjs';
import { PI_SESSION_FILE } from './pi-data.mjs';
import { connectorInboxDir, connectorInboxSummary } from './connector-inbox.mjs';
import { CONNECTOR_DEVICE } from './phone-gateway.mjs';
import { readPiChat } from './pi-chat.mjs';
import { MCODE_HISTORY_FILE } from './mcode-data.mjs';
import { readMcodeChat } from './mcode-chat.mjs';
import { MCODE_UNKNOWN } from './mcode-kitty.mjs';
import { answersFor, checkedDecision, MAX_WAIT_MS, PROVIDERS, REPLACED_ERROR } from './claude-questions.mjs';
import { claudeChatFile, MAX_REPLY_BYTES as CHAT_MAX_REPLY_BYTES, readClaudeChat, validChatReply, validChatCursor, INVALID_CHAT_CURSOR } from './claude-chat.mjs';
import { openCodeDeliverOutcome, readOpenCodeChat } from './opencode-chat.mjs';
import { FILE_ID_RE, FILE_IN_FLIGHT, FILE_MISSING, FILE_TOO_LARGE, FOLDER_FULL, formatAttachmentSize, INVALID_FILE,
  MAX_FILES_PER_MESSAGE, TOO_MANY_FILES, UPLOAD_SLOW } from './phone-files.mjs';
import { readCodexChat, readCodexChatReply } from './codex-chat.mjs';
import { discoverCodexStateDatabase, querySqliteJson } from './codex-data.mjs';
import { CLI_SESSION_IDS, NATIVE_UNAVAILABLE, NATIVE_UNAVAILABLE_LINUX } from './session-targets.mjs';

const gzipAsync = promisify(gzip);

const PHONE_MESSAGE_LIMIT = 20;
const PHONE_MESSAGE_WINDOW_MS = 60_000;
const PHONE_MESSAGE_RETRY_TTL_MS = 10 * 60_000;
// A group can have 64 phones (MAX_PHONES in machine-group.mjs).
const PHONE_MESSAGE_RETRY_LIMIT = 64 * PHONE_MESSAGE_LIMIT * (PHONE_MESSAGE_RETRY_TTL_MS / PHONE_MESSAGE_WINDOW_MS);
const PALETTE_KEYS = ['background', 'text', 'accent', 'muted', 'divider', 'success', 'warning'];
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const SOURCE_REVISION = /^[a-f0-9]{64}$/;
const SOURCE_ID = /^[a-z0-9][a-z0-9-]{0,79}$/;
// The xdg-activation token of one open (brief WA item 1): printable ASCII with no space.
const ACTIVATION_TOKEN = /^[\x21-\x7e]{1,256}$/;
const ACTIVITY_PERIODS = Object.keys(USAGE_PERIODS);
// A seat ID of the activity routes: a dashboard row ID or unknown:<machine ID>, with no control character.
const SEAT = /^[^\x00-\x1f\x7f]{1,512}$/;
// The sending task of an exact send: exactly its runtime session ID and its absolute config folder.
const validCaller = (caller) => Boolean(caller) && typeof caller === 'object' && !Array.isArray(caller)
  && Object.keys(caller).sort().join(',') === 'configDir,runtimeSessionId'
  && typeof caller.runtimeSessionId === 'string' && UUID.test(caller.runtimeSessionId)
  && typeof caller.configDir === 'string' && caller.configDir.length <= 4096 && path.isAbsolute(caller.configDir);

// Returns the palette with lowercase colors in a fixed key order, or null when the value is not exactly a palette.
function validPalette(value) {
  const object = (item) => item && typeof item === 'object' && !Array.isArray(item);
  if (!object(value) || Object.keys(value).sort().join(',') !== 'colors,mode' || !['gnome', 'custom'].includes(value.mode)
    || !object(value.colors) || Object.keys(value.colors).sort().join(',') !== [...PALETTE_KEYS].sort().join(',')
    || !Object.values(value.colors).every((color) => typeof color === 'string' && /^#[0-9a-f]{6}$/i.test(color))) return null;
  return { mode: value.mode, colors: Object.fromEntries(PALETTE_KEYS.map((key) => [key, value.colors[key].toLowerCase()])) };
}

function readPalette(palettePath) {
  if (!palettePath) return null;
  try {
    const palette = validPalette(JSON.parse(readFileSync(palettePath, 'utf8')));
    if (palette) return palette;
  } catch (error) {
    if (error.code === 'ENOENT') return null;
  }
  console.warn('ASB could not read its saved palette. The phone gets the palette at the next window theme apply.');
  return null;
}

// A saved reply list: `text` is the list text that it is for, `content` the list that it sends, and the tag hashes `tagPrefix` and the list.
function listEntry(text, palette, content, tagPrefix = '') {
  const list = `${content.slice(0, -1)},"palette":${JSON.stringify(palette)}}`;
  return { text, palette, list, etag: `"${createHash('sha256').update(tagPrefix + list).digest('base64url')}"` };
}

// A hash of the kept question texts and the open phone request IDs of the rows with their row IDs (a hash, so the entry holds no
// second copy), or '' when no row has one. A request ID stands for its questions, which never change.
function questionTexts(dashboard, phoneRequests) {
  const rows = (dashboard.threads || []).map((row) => [row.id, row[QUESTION_TEXT] || '', phoneRequests(row).map((request) => request.requestId).join(',')])
    .filter(([, text, requestId]) => text || requestId);
  return rows.length ? createHash('sha256').update(JSON.stringify(rows)).digest('base64url') : '';
}

const PHONE_OMITTED_FIELDS = ['sessionReference', 'appDeepLink', 'externalId', 'referenceScope', 'sourceId', 'sourceName',
  'retainedUnreadSource', 'questionPending', 'retainedUnread', 'readStatus', 'nativeUnread', 'remoteCache', 'subagentCount',
  'sourceNumber', 'opensInRune', 'openChoice', 'opensInKitty'];

// The list text with `questionText` on each row that has a kept question text, and `question` and `approval` on each row with an
// open phone request of that kind (a row can have both).
function questionListText(dashboard, phoneRequests, hideMessage, drops, phoneVariant, includeQuestionText = true) {
  const { generatedAtMs: _, ...rest } = dashboard;
  const threads = phoneVariant === 'active' ? dashboard.threads.filter((row) => !row.archived) : dashboard.threads;
  return JSON.stringify({ ...rest, threads: threads.map((row) => {
    const requests = phoneRequests(row);
    const question = requests.find((request) => request.kind !== 'approval');
    const approval = requests.find((request) => request.kind === 'approval');
    const undelivered = row.provider === 'antigravity' && !row.remote && !row.remoteCache ? drops?.get(row.id) : null;
    const field = {
      ...(undelivered?.length ? { undelivered } : {}),
      ...(!question ? {} : question.kind === 'next-step'
        ? { question: { requestId: question.requestId, kind: 'next-step', live: question.live, questions: question.questions, appActions: question.appActions,
          ...(question.live ? {} : { unavailable: question.unavailable }) } }
        // A local agy question with no answer form on screen: the card shows the reason and no controls.
        : { question: { requestId: question.requestId, questions: question.questions,
          ...(row.provider === 'antigravity' && !row.remote && row.questionUnavailable ? { live: false, unavailable: row.questionUnavailable } : {}) } }),
      ...(approval ? { approval: { requestId: approval.requestId, ...approval.approval } } : {}),
    };
    const questionText = includeQuestionText ? row[QUESTION_TEXT] : null;
    if (!phoneVariant && !questionText && !Object.keys(field).length) return row;
    const result = { ...row, ...(questionText ? { questionText } : {}), ...field };
    if (hideMessage && result.canMessage === true) result.canMessage = false;
    if (phoneVariant && row.remote) {
      if (!row[MEMBER_PHONE_CHAT]) delete result.chat;
      if (!row[MEMBER_PHONE_MESSAGE]) {
        delete result.canAttach;
        result.canMessage = false;
        result.messageReason = 'unsupported';
      }
    }
    if (phoneVariant) for (const key of PHONE_OMITTED_FIELDS) delete result[key];
    return result;
  }), summary: { ...(rest.summary || {}) } });
}

// The attribution of a connector device (CONNECTOR_DEVICE in src/phone-gateway.mjs), moved to the end with its reply route.
const CONNECTOR_LINE = '[Sent from the connector account ';
const CONNECTOR_PREFIX = /^\[Sent from the connector account [^\n]+ through ASB\. It is an AI account, not the owner\.]\n?/;
const CONNECTOR_REPLY = ' When you reply, also leave a response for this account in its ASB inbox.]';

export function panelSummary(dashboard, machines) {
  const rows = (Array.isArray(dashboard.threads) ? dashboard.threads : []).filter((row) => row.archived !== true);
  const summary = { needs: 0, working: 0, total: rows.length, needsRows: [], workingRows: [],
    machines: machines.map((machine) => ({ name: String(machine.name || ''), self: machine.self === true,
      online: machine.online === true, total: 0, needs: 0, working: 0 })) };
  const text = (value) => typeof value === 'string' && value.length > 0;
  const timestamp = (value) => Number.isFinite(value) && value >= 0 ? Math.floor(value) : 0;
  for (const row of rows) {
    const index = machines.findIndex((machine) => machine.machineId === row.machineId);
    const machine = index >= 0 ? index : row.remote !== true ? 0 : -1;
    const needs = row.pending === true, working = row.state === 'working';
    if (needs) summary.needs += 1;
    if (working) summary.working += 1;
    if (summary.machines[machine]) {
      summary.machines[machine].total += 1;
      if (needs) summary.machines[machine].needs += 1;
      if (working) summary.machines[machine].working += 1;
    }
    const item = { id: String(row.id), title: text(row.title) ? row.title : text(row.projectName) ? row.projectName : 'Untitled session',
      app: text(row.sourceLabel) ? row.sourceLabel : text(row.providerLabel) ? row.providerLabel : '',
      provider: text(row.provider) ? row.provider : 'codex' };
    const atMs = timestamp(row.updatedAtMs);
    if (needs) summary.needsRows.push({ ...item,
      kind: row.pendingSource === 'user-action' ? 'approval' : row.pendingSource === 'user-question' ? 'question' : row.alert === true ? 'failed' : 'done',
      machine, atMs, canOpen: row.canOpen === true });
    if (working) summary.workingRows.push({ ...item, machine,
      atMs: Number.isFinite(row.workingSinceMs) && row.workingSinceMs > 0 ? Math.floor(row.workingSinceMs) : atMs,
      canOpen: row.canOpen === true });
  }
  const newest = (a, b) => b.atMs - a.atMs || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
  summary.needsRows = summary.needsRows.sort(newest).slice(0, 6);
  summary.workingRows = summary.workingRows.sort(newest).slice(0, 6);
  return summary;
}

export function checkOpenTarget(thread, via) {
  if (via === undefined) return;
  if (via === 'resume' && (thread.canResume || thread.canWake) && !thread.remote && !thread.canFocus) return;
  if (thread.provider === 'opencode' && !thread.remote) {
    if (via === 'cli' && (thread.openChoice === true || thread.opensInKitty === true)) return;
    if (via === 'rune' && thread.opensInRune === true) return;
  }
  throw new Error('This session cannot open from ASB.');
}

export function createAsbServer({
  markUnreadThread = null, markReadThread = null, setUnreadSettings = null, pinThread = null, discardThread = null, drawerThread = null, muteThread = null,
  listSources = null, updateSource = null, removeSource = null, sourceToken = '', phoneGateway = null, machineGroup = null, serviceMode = false, onStop = null,
  machineRelay = null, bridgeCoverage = null, activityMessages = null, activityUsage = null, panelMachines = null, readSources = async () => [], resolveSession = null, openSessionForAgent = null, resolveBound = null, listReferences = null, sendMember = null,
  // The binder and the machine ID of one next-step answer (contract, Answer); the switchboard gives its own, from the rows.
  bindMemberTarget = null, scannedMachineId = null, relayRunning = null,
  appVersion = '', rootDir = '', sourcesPath = '', maxUsageImportBytes = 64 * 1024 * 1024, readSourcesRevision = async () => null,
  palettePath = '', now = Date.now, env = process.env, platform = process.platform,
  // The open phone questions and approvals (src/claude-questions.mjs); the answer switch (questions), the approve switch (approvals),
  // and the paired phones decide if a client waits.
  claudeQuestions = null, answerEnabled = () => false, approveEnabled = () => false, phonePaired = async () => false,
  messageReady = () => false,
  // Contract P2b §2: the home's sendText switch, the gate of a member's chat on the loopback route (the gateway has its own).
  sendTextReady = () => false,
  phoneSeenWithin = async () => false, claudeHookStatus = null, codexHookStatus = null, answerAgy = null, approveAgy = null, watchAgy = null,
  answerMcode = null, approveMcode = null,
  claudeWaitMs = MAX_WAIT_MS, claudeQuestionTickMs = 5_000, claudeQuestionReloadMs = 30_000, homeDir, ...snapshotOptions
} = {}) {
  // The top-bar reply, and its short tag in each `dashboard` event: the tag changes exactly when the reply would change.
  const panelReply = (dashboard, machines) => ({ ...panelSummary(dashboard, machines), accent: palette?.colors.accent || '' });
  const dashboardEventFields = panelMachines ? async () => {
    const dashboard = snapshot.cachedDashboard();
    if (!dashboard) return {};
    return { panel: createHash('sha256').update(JSON.stringify(panelReply(dashboard, await panelMachines()))).digest('base64url').slice(0, 16) };
  } : null;
  const snapshot = new DashboardSnapshot({ serviceMode, now, ...snapshotOptions, readSourcesRevision, dashboardEventFields });
  const answeringRequests = new Set();
  const agyWatchers = new Map();
  const stopAgyWatcher = (requestId) => { agyWatchers.get(requestId)?.(); agyWatchers.delete(requestId); };
  const expectedSourceToken = Buffer.from(String(sourceToken || ''));
  const sourceTokenAllowed = (request) => {
    const given = Buffer.from(String(request.headers['x-asb-source-token'] || ''));
    return !expectedSourceToken.length || (given.length === expectedSourceToken.length && timingSafeEqual(given, expectedSourceToken));
  };
  let savedList = null;
  const savedTextLists = new Map();
  let phoneRows;
  let savedQuestions = '';
  const uiClients = new Map();
  const closedUiClients = new Map();
  // Client ID -> its open event streams (`/api/events?ui=<clientId>`): the engine keeps such a client with no repeated report.
  const uiStreams = new Map();
  const expireUiClients = () => {
    for (const [id, client] of uiClients) if (!uiStreams.has(id) && now() - client.reportedAtMs >= 45_000) uiClients.delete(id);
    for (const [id, closedAtMs] of closedUiClients) if (now() - closedAtMs >= 45_000) closedUiClients.delete(id);
  };
  let palette = readPalette(palettePath);
  let paletteWrite = Promise.resolve();
  // Saves run one at a time; the memory value changes only after the file has the new value.
  const savePalette = (value) => paletteWrite = paletteWrite.catch(() => {}).then(async () => {
    const content = JSON.stringify(value);
    if (content === JSON.stringify(palette)) return false;
    if (palettePath) {
      await mkdir(path.dirname(palettePath), { recursive: true, mode: 0o700 });
      const temporary = `${palettePath}.${process.pid}.tmp`;
      await writeFile(temporary, content, { mode: 0o600 });
      await rename(temporary, palettePath);
    }
    palette = value;
    return true;
  });
  const readBody = async (request, limit) => {
    try { return await readJsonBody(request, limit); }
    catch (error) { if (error instanceof SyntaxError) error.statusCode = 400; throw error; }
  };
  const { dashboardForRequest, loadSharedDashboard, invalidateDashboard,
    openThreadOnce, raiseEvent } = snapshot;
  // While a record exists: the sweep each tick, and a dashboard load each `claudeQuestionReloadMs` while a question is open, so the
  // close check needs no client. With no record there is no timer.
  let questionTimer = null;
  let questionLoadAtMs = 0;
  const questionTick = () => {
    claudeQuestions.sweep();
    if (!claudeQuestions.hasRecords()) { clearInterval(questionTimer); questionTimer = null; return; }
    if (claudeQuestions.openRecords().length && now() - questionLoadAtMs >= claudeQuestionReloadMs) {
      questionLoadAtMs = now();
      loadSharedDashboard({ force: true }).catch(() => {});
    }
  };
  const startQuestionTimer = () => {
    if (questionTimer) return;
    questionLoadAtMs = now();
    questionTimer = setInterval(questionTick, claudeQuestionTickMs);
    questionTimer.unref?.();
  };
  const findThreadForAction = async (threadId, force = false) => (await dashboardForRequest({ force })).threads?.find((thread) => thread.id === threadId) || null;
  // A next-step question uses the answer switch, like a question.
  const answerSwitch = (kind) => kind === 'approval' ? approveEnabled() : answerEnabled();
  // The open phone requests of a row: its hook records (an approval first, then a question), else the row's next-step card while the
  // answer switch is on and the session asks no real AskUserQuestion (the card would answer the wrong question). A board caller
  // (`board`: no phone device header) gets a member row's records with no home switch; the member applies its own switches.
  const phoneRequests = (row, board = false) => {
    const records = row[CLAUDE_QUESTION] || [];
    if (records.length) return records.filter((record) => !row.remote || board || answerSwitch(record.kind));
    // A next-step card of a local row, from the build; a member row's card is its own record above.
    return row[NEXT_STEP]?.kind === 'next-step' && !row[REAL_QUESTION] && answerEnabled() ? [row[NEXT_STEP]] : [];
  };
  // The next-step card of a row, for the answer route: a local row's symbol, or a member's card. An open hook record takes the row
  // (contract, Row field: the card exists only without one), so its answer route wins.
  const nextStepCard = (row) => {
    const hooks = row[CLAUDE_QUESTION] || [];
    if (hooks.some((record) => record.kind !== 'next-step')) return null;
    const next = row[NEXT_STEP] || hooks[0];
    return next?.kind === 'next-step' ? next : null;
  };
  const phoneApprovalRecentlySeen = async () => approveEnabled() && await phoneSeenWithin(60_000);
  const closedAnswer = { status: 409, body: { error: 'This question is closed.' } };
  const replacedAnswer = { status: 409, body: { error: REPLACED_ERROR } };
  const nextStepHeld = { status: 409, body: { error: 'The session asks another question. Answer that one first.' } };
  const invalidAnswer = { status: 400, body: { error: 'Invalid answer.' } };
  const agyUnavailable = { status: 409, body: { error: 'Cannot answer in agy now. Answer on the PC.' } };
  const mcodeUnavailable = { status: 409, body: { error: 'Cannot answer in MiniMax Code now. Answer on the PC.' } };
  const mcodeUnknown = { status: 409, body: { error: 'ASB typed the answer, but MiniMax Code still shows the request. Answer on the PC.' } };
  // The reply of one next-step answer, or null: exactly one selected label of the card, or `other` with 1 to 4000 code points
  // after trim and no control character but a newline and a tab. Both, neither, or an unknown label is invalid.
  const nextStepReply = (questions, answers) => {
    if (!Array.isArray(answers) || answers.length !== 1) return null;
    const item = answers[0];
    if (!item || typeof item !== 'object' || Array.isArray(item) || !Object.keys(item).every((key) => ['selected', 'other'].includes(key))
      || !Array.isArray(item.selected) || new Set(item.selected).size !== item.selected.length) return null;
    const options = Array.isArray(questions?.[0]?.options) ? questions[0].options : [];
    if (!item.selected.every((label) => typeof label === 'string' && options.some((option) => option.label === label))) return null;
    const other = item.other === undefined ? null : item.other;
    if (other !== null && typeof other !== 'string') return null;
    if (item.selected.length && other !== null) return null;
    if (item.selected.length === 1 && other === null) return item.selected[0];
    if (!item.selected.length && other !== null) {
      const text = other.trim();
      const points = [...text];
      return points.length >= 1 && points.length <= 4000 && !/[\x00-\x08\x0b-\x1f\x7f]/.test(text) ? text : null;
    }
    return null;
  };
  // The device of an answer: the two headers of the phone gateway (the gateway sets them itself, so a copy from the phone is gone),
  // or the loopback device.
  const answerDevice = (headers) => {
    const id = /^[A-Za-z0-9-]{1,64}$/.test(String(headers['x-asb-phone-device-id'] || '')) ? String(headers['x-asb-phone-device-id']) : 'loopback';
    let name = 'phone';
    const raw = headers['x-asb-phone-device-name'];
    if (typeof raw === 'string') {
      try {
        const text = decodeURIComponent(raw);
        // Contract P2b §1: at most 256 code points, as the member's peer body accepts.
        if (typeof text === 'string') name = [...text].slice(0, 256).join('');
      } catch {}
    }
    return { id, name };
  };
  const phoneSender = device => ({ machineId: machineIdForAnswer(), sessionId: phoneSessionId(device.id),
    name: CONNECTOR_DEVICE.test(device.name) ? device.name : 'user', mode: 'unknown', agent: 'phone' });
  // The checks of one next-step answer (contract, Answer), in order: once, live, relay, then one write through /deliver-bound. The
  // in-flight mark is kept for 10 minutes (at most 256), and goes away only when nothing was sent.
  const answeringNextStep = new Map();
  const nativeUnavailable = { status: 409, body: { error: platform === 'linux' ? NATIVE_UNAVAILABLE_LINUX : NATIVE_UNAVAILABLE } };
  const nextStepLive = { status: 409, body: { error: 'Open the session on the PC to answer.' } };
  const nextStepNoRelay = { status: 409, body: { error: 'Cannot send now: the ASB message relay is not running on the PC.' } };
  async function answerNextStep(thread, reply, requestId, device) {
    // Once: the mark is set before any await, so two concurrent POSTs give exactly one relay call. It is kept for 10 minutes.
    const atMs = now();
    for (const [key, keptAtMs] of answeringNextStep) if (atMs - keptAtMs >= 10 * 60_000) answeringNextStep.delete(key);
    if (answeringNextStep.has(requestId)) return { status: 409, body: { error: 'Already answered.' } };
    answeringNextStep.set(requestId, atMs);
    while (answeringNextStep.size > 256) answeringNextStep.delete(answeringNextStep.keys().next().value);
    const notSent = (reason) => {
      answeringNextStep.delete(requestId);
      if (reason === 'native-unavailable') return nativeUnavailable;
      if (reason === 'target-unavailable' || reason === 'target-changed') return nextStepLive;
      if (reason === 'rate-limited') return { status: 429, body: { error: 'Too many answers. Try again in a minute.' } };
      return { status: 409, body: { error: 'Cannot send now. Answer on the PC.' } };
    };
    // One message ID for this answer: the binding and the message carry the same ID, and relay.js refuses a mismatch as
    // target-changed (`boundFrames` in bridge/src/outbound.ts).
    const msgId = randomUUID();
    // 4. Live: the row's own binding proves a live inbox now.
    let bound = null;
    try { bound = await bindTarget({ reference: thread.reference, msgId, remainingMs: 10_000 }); }
    catch { bound = null; }
    if (bound?.ok !== true) return notSent('target-unavailable');
    // 5. Relay: it can run now.
    if (!(relayRunning || (() => machineRelay?.running?.() === true))()) { answeringNextStep.delete(requestId); return nextStepNoRelay; }
    // 6. Deliver: one `/deliver-bound`, and the mark stays for an unknown outcome (the text can have gone out).
    const sender = phoneSender(device);
    const message = { msgId, text: reply, hopChain: [] };
    let outcome;
    try { outcome = await machineRelay.deliverBoundPhone(bound.binding, sender, message, reply); }
    catch (error) {
      // A refused request before any write is a relay that cannot run; an unknown error can have sent the text.
      return [400, 401, 404].includes(error?.status) ? notSent('relay-unavailable') : { status: 200, body: { answered: true } };
    }
    if (outcome?.outcome === 'not-sent') return notSent(outcome.reason);
    return { status: 200, body: { answered: true } };
  }
  // Phone messages (contract P2): once per (thread, messageId), a rate limit per device, a live inbox and a running relay,
  // then one `/deliver-bound` with the Phone sender.
  const sentMessages = new Map();
  // A pending request can fail. Keep its mark out of the cache for sent messages.
  const localMessagesInFlight = new Map();
  // agy drops can arrive after the send reply. Keep only a short preview, never the framed message or an attachment path.
  const agyPhoneSends = new Map();
  const undelivered = new Map();
  const NOTE_TTL_MS = 24 * 60 * 60_000;
  const pruneAgyNotes = () => {
    const atMs = now();
    for (const [id, sent] of agyPhoneSends) if (sent.expires <= atMs) agyPhoneSends.delete(id);
    for (const [id, notes] of undelivered) {
      const kept = notes.filter((note) => note.atMs + NOTE_TTL_MS > atMs);
      if (kept.length === notes.length) continue;
      if (kept.length) undelivered.set(id, kept);
      else undelivered.delete(id);
      savedTextLists.clear();
    }
  };
  const agyDrop = (msgId, reason) => {
    pruneAgyNotes();
    const sent = agyPhoneSends.get(msgId);
    if (!sent) return;
    agyPhoneSends.delete(msgId);
    const note = { atMs: now(), reason, preview: sent.preview };
    undelivered.set(sent.threadId, [note, ...(undelivered.get(sent.threadId) ?? [])].slice(0, 5));
    savedTextLists.clear();
  };
  const noteSweep = setInterval(pruneAgyNotes, 60_000).unref();
  const messageRate = new Map();
  const MESSAGE_LIVE = { status: 409, body: { error: 'Open the session on the PC to send a message.' } };
  const MESSAGE_AMBIGUOUS = 'Two session lists on this PC name this session. ASB cannot tell which one gets the message.';
  const MESSAGE_RATE = { status: 429, body: { error: 'Too many messages. Try again in a minute.' } };
  const MESSAGE_NOT_ROW = { status: 409, body: { error: 'This session cannot get messages from the phone.' } };
  const MESSAGE_NO_RELAY = { status: 409, body: { error: 'Cannot send now: the ASB message relay is not running on the PC.' } };
  const MESSAGE_TOO_LONG = { status: 413, body: { error: 'The message is too long.' } };
  const invalidMessage = { status: 400, body: { error: 'Invalid message.' } };
  const MESSAGE_TEXT = /^[^\x00-\x08\x0b-\x1f\x7f]*$/;
  // Keep the records in write order, so each lookup can stop at the first current record.
  const messageRecord = (records, key) => {
    const atMs = now();
    for (const [kept, record] of records) {
      if (atMs - record.atMs < PHONE_MESSAGE_RETRY_TTL_MS) break;
      records.delete(kept);
    }
    const known = records.get(key);
    // The clock can move back between writes and put timestamps out of order.
    if (known && atMs - known.atMs >= PHONE_MESSAGE_RETRY_TTL_MS) {
      records.delete(key);
      return null;
    }
    return known ?? null;
  };
  const rememberMessage = (records, key, record) => {
    records.delete(key);
    records.set(key, { atMs: now(), ...record });
    while (records.size > PHONE_MESSAGE_RETRY_LIMIT) records.delete(records.keys().next().value);
  };
  // The sliding 60 s window of one device, pruned to 256 devices.
  const rateWindow = (deviceId, atMs = now()) => {
    const times = (messageRate.get(deviceId) ?? []).filter((attempt) => attempt.atMs > atMs - PHONE_MESSAGE_WINDOW_MS);
    messageRate.set(deviceId, times);
    while (messageRate.size > 256) messageRate.delete(messageRate.keys().next().value);
    return times;
  };
  const countPhoneMessage = (deviceId) => {
    const atMs = now();
    const times = rateWindow(deviceId, atMs);
    if (times.length >= PHONE_MESSAGE_LIMIT) return null;
    const attempt = { atMs };
    times.push(attempt);
    return attempt;
  };
  const refundPhoneMessage = (deviceId, attempt) => {
    const times = messageRate.get(deviceId);
    const index = times?.indexOf(attempt) ?? -1;
    if (index >= 0) times.splice(index, 1);
  };
  // Contract P2b §3: the home's in-flight mark of a member row, only for the call's time (two concurrent POSTs give one forward).
  const memberInFlight = new Set();
  const MESSAGE_NOT_CONFIRMED = { status: 503, body: { error: 'Not confirmed. Try again: the session gets it only once.' } };
  // The message and file error texts that the home keeps from a member's reply, by status.
  const MEMBER_MESSAGE_TEXTS = new Map([[400, new Set(['Invalid message.', INVALID_FILE, FILE_MISSING])], [404, new Set(['Route is not available.'])],
    [408, new Set([UPLOAD_SLOW])], [507, new Set([FOLDER_FULL])],
    [409, new Set([MESSAGE_AMBIGUOUS, NATIVE_UNAVAILABLE, NATIVE_UNAVAILABLE_LINUX, 'Open the session on the PC to send a message.', 'This session cannot get messages from the phone.',
      'Cannot send now: the ASB message relay is not running on the PC.', 'Cannot send now. Try again on the PC.', FILE_IN_FLIGHT,
      AGY_NO_FORM, AGY_QUESTION_OPEN])],
    [413, new Set(['The message is too long.', 'Request body too large.', FILE_TOO_LARGE])],
    [429, new Set(['Too many messages. Try again in a minute.', TOO_MANY_FILES])]]);
  const phoneDenial = (headers, right) => phoneGateway?.deviceDenial?.(answerDevice(headers).id, right);
  const forbiddenPhoneAction = (error) => ({ status: 403, body: { error } });

  async function messageThread(threadId, body, { headers = {}, device = answerDevice(headers), localOnly = false,
    fileDeviceId = null, peerBoard = false } = {}) {
    const board = !localOnly && !Object.hasOwn(headers, 'x-asb-phone-device-id');
    let thread = board && threadId !== null ? await findThreadForAction(threadId) : null;
    const remoteBoard = thread?.remote === true;
    if (!remoteBoard && !peerBoard && !messageReady()) return { status: 404, body: { error: 'Route is not available.' } };
    const denied = !remoteBoard && !localOnly && phoneDenial(headers, 'message');
    if (denied) return forbiddenPhoneAction(denied);
    // The body takes 32 lowercase hex digits and optional file IDs. Only newlines and tabs are allowed control characters.
    if (!exactKeys(body, ['messageId', 'text'], ['files']) || typeof body.messageId !== 'string' || !/^[0-9a-f]{32}$/.test(body.messageId)
      || typeof body.text !== 'string') return invalidMessage;
    const normalizedText = body.text.replace(/\r\n?/g, '\n');
    if (!MESSAGE_TEXT.test(normalizedText)) return invalidMessage;
    const hasFiles = Object.hasOwn(body, 'files');
    if (hasFiles && (!Array.isArray(body.files) || body.files.length < 1 || body.files.length > MAX_FILES_PER_MESSAGE
      || !body.files.every((id) => typeof id === 'string' && FILE_ID_RE.test(id))
      || new Set(body.files).size !== body.files.length)) return invalidMessage;
    const text = normalizedText.trim();
    const characters = [...text];
    const points = characters.length;
    if (points > 12_000) return MESSAGE_TOO_LONG;
    if (points < 1 && !hasFiles) return invalidMessage;
    // 2. Row: a local `claude-desktop-code` app row, a Claude Code CLI row whose reader marks it `chat`, or a local OpenCode row
    // with the Bridge, takes a phone message; a member row (`m:`) forwards it (contract P2b §3, contracts H1 and H2).
    if (!board && threadId !== null) thread = await findThreadForAction(threadId);
    // Contract P2b §3: the member route takes a LOCAL row only; its own member row must not forward to a third machine.
    if (localOnly && thread?.remote) return MESSAGE_NOT_ROW;
    const key = `${threadId}\0${body.messageId}`;
    const openCodeRow = thread?.provider === 'opencode' && !thread.archived && !thread.remoteCache;
    // Contract H3: a local Codex row with a resolvable rollout takes a message through its Codex Bridge; an archived row and
    // a remote-cache row are unsupported, as for OpenCode.
    const codexRow = thread?.provider === 'codex' && !thread.archived && !thread.remoteCache;
    // An agy row takes a message through its agy Bridge (kitty typing, or the Stop hook without kitty remote control).
    const agyRow = thread?.provider === 'antigravity' && !thread.archived && !thread.remoteCache && thread.isSubagent !== true;
    // A Pi row takes a message through the sidecar of its ASB Pi extension.
    const piRow = thread?.provider === 'pi' && !thread.archived && !thread.remoteCache;
    // An mcode row uses the same agy host (kitty typing or the Stop hook), so it has the same length limit.
    const mcodeRow = thread?.provider === 'mcode' && !thread.archived && !thread.remoteCache;
    if ((agyRow || mcodeRow) && points > 4000) return MESSAGE_TOO_LONG;
    if (!thread || !(openCodeRow || codexRow || agyRow || piRow || mcodeRow || thread.provider === 'claude-desktop-code'
      && (thread.surface === 'app' || (thread.surface === 'cli' && thread.chat === true)))) return MESSAGE_NOT_ROW;
    if (thread.remote) {
      if (hasFiles) {
        // A phone retry after a confirmed send no longer has files to claim.
        const known = messageRecord(sentMessages, key);
        if (known?.deviceId === device.id && known.reply) return known.reply;
        if (thread[OFFLINE_MEMBER]) return MESSAGE_NOT_CONFIRMED;
      }
      if ((!remoteBoard && !thread[MEMBER_PHONE_MESSAGE]) || thread.canMessage !== true
        || !machineGroup?.sendPhoneMessage || (hasFiles && thread.canAttach !== true)) return MESSAGE_NOT_ROW;
      if (rateWindow(device.id).length >= PHONE_MESSAGE_LIMIT) return MESSAGE_RATE;
      if (memberInFlight.has(key)) return { status: 409, body: { error: 'This message is being sent.' } };
      memberInFlight.add(key);
      let claimed = null;
      try {
        if (hasFiles) {
          claimed = await phoneGateway?.files?.claimForSend(device.id, body.files);
          if (!claimed?.ok) return { status: 400, body: { error: FILE_MISSING } };
        }
        // Other sends can enter the device window during the file claim.
        const attempt = countPhoneMessage(device.id);
        if (!attempt) return MESSAGE_RATE;
        const answer = await machineGroup.sendPhoneMessage(thread, { messageId: body.messageId, text }, device,
          claimed?.files, remoteBoard && thread[MEMBER_BOARD_CHAT] === true);
        if (answer.status === 200) {
          if (!exactKeys(answer.body, ['sent']) || answer.body.sent !== true) return MESSAGE_NOT_CONFIRMED;
          const reply = { status: 200, body: { sent: true } };
          if (claimed) {
            rememberMessage(sentMessages, key, { deviceId: device.id, reply });
            await claimed.remove().catch(() => {});
          }
          return reply;
        }
        const knownError = MEMBER_MESSAGE_TEXTS.get(answer.status)?.has(answer.body?.error);
        if (answer.notSent === true || knownError) refundPhoneMessage(device.id, attempt);
        if (knownError) return { status: answer.status, body: { error: answer.body.error } };
        if (answer.status >= 500 || answer.body?.error === 'This message is being sent.') return MESSAGE_NOT_CONFIRMED;
        return { status: 409, body: { error: 'Cannot send now. Try again on the PC.' } };
      } catch { return MESSAGE_NOT_CONFIRMED; } finally { claimed?.release?.(); memberInFlight.delete(key); }
    }
    // agy only queues a message while it asks a question, so a local agy row with an open question refuses it before any mark.
    if (agyRow && thread.questionPending === true) return { status: 409, body: { error: thread.questionUnavailable ? AGY_NO_FORM : AGY_QUESTION_OPEN } };
    // 3. Once, keyed by (thread ID, messageId). The mark is set before the next await, so two concurrent POSTs give one relay call;
    // it goes on a check failure or not-sent. The same ID on another row is a new pair.
    const known = messageRecord(sentMessages, key);
    if (known) return known.reply;
    if (messageRecord(localMessagesInFlight, key)) return { status: 409, body: { error: 'This message is being sent.' } };
    rememberMessage(localMessagesInFlight, key, {});
    let claimed = null;
    let attempt = null;
    const fail = (reply) => {
      if (attempt) refundPhoneMessage(device.id, attempt);
      claimed?.release();
      localMessagesInFlight.delete(key);
      return reply;
    };
    const send = (status, value) => {
      const reply = { status, body: value };
      localMessagesInFlight.delete(key);
      rememberMessage(sentMessages, key, { reply });
      return reply;
    };
    // 3b. Files (contract F): same device, uploaded in last 10 minutes, unused, still on disk.
    if (hasFiles) {
      if (!phoneGateway?.files) return fail({ status: 400, body: { error: FILE_MISSING } });
      const claim = await phoneGateway.files.claimForSend(fileDeviceId ?? device.id, body.files);
      if (!claim.ok) return fail({ status: 400, body: { error: FILE_MISSING } });
      claimed = claim;
    }
    // 4. Rate: check the device window now and count the message at the relay call.
    if (rateWindow(device.id).length >= PHONE_MESSAGE_LIMIT) return fail(MESSAGE_RATE);
    const msgId = randomUUID();
    const sender = phoneSender(device);
    const prompt = phoneMessagePrompt(text, claimed?.files || []);
    // A connector device (`asb connector`) is a cloud AI account, not the owner: its message keeps that attribution and its reply
    // route at the end. Move the old prefix too, so a client using the previous format does not leave it before the message.
    const connector = CONNECTOR_DEVICE.test(String(device.name));
    const oldConnectorLine = prompt.match(CONNECTOR_PREFIX);
    const connectorLine = oldConnectorLine?.[0].trimEnd().slice(0, -1)
      ?? `${CONNECTOR_LINE}${phoneDeviceName(device.name)} through ASB. It is an AI account, not the owner.`;
    const phoneInput = !connector ? prompt
      : `${oldConnectorLine ? prompt.slice(oldConnectorLine[0].length) : prompt}\n${connectorLine}${CONNECTOR_REPLY}`;
    const message = { msgId, text: phoneInput, hopChain: [] };
    if ((agyRow || mcodeRow) && !safeAgyText(phoneInput)) return fail(MESSAGE_TOO_LONG);
    // 5. Live: the row's own binding proves a live inbox now.
    let bound = null;
    try { bound = await bindTarget({ reference: thread.reference, msgId, remainingMs: 10_000 }); }
    catch { bound = null; }
    if (bound?.ok !== true) {
      if (bound?.code === 'ambiguous-source') return fail({ status: 409, body: { error: MESSAGE_AMBIGUOUS } });
      // The engine could not wake a closed Desktop session for this send: its own reason, for example a limit.
      if (bound?.code === 'wake-refused' && typeof bound.message === 'string') return fail({ status: 409, body: { error: bound.message } });
      return fail(bound?.code === 'not-live' ? MESSAGE_LIVE : MESSAGE_NOT_ROW);
    }
    // 6. Relay: it can run now.
    if (!(relayRunning || (() => machineRelay?.running?.() === true))()) return fail(MESSAGE_NO_RELAY);
    // Other sends can enter the device window during the bind.
    attempt = countPhoneMessage(device.id);
    if (!attempt) return fail(MESSAGE_RATE);
    // Retain the preview before the write: a drop can reach the engine before the relay replies.
    if (agyRow && !localOnly) {
      pruneAgyNotes();
      const head = points <= 60 ? text : characters.slice(0, 57).join('');
      const cut = points <= 60 || /\s/.test(characters[57]) ? head : head.replace(/\s+\S*$/, '') || head;
      const preview = cut.trimEnd().replace(/\s+/g, ' ') + (points > 60 ? '...' : '');
      agyPhoneSends.set(msgId, { threadId, preview, expires: now() + AGY_MAILBOX_TTL_MS + 180_000 });
      while (agyPhoneSends.size > 1024) agyPhoneSends.delete(agyPhoneSends.keys().next().value);
    }
    // 7. Deliver: one `/deliver-bound`, and the mark stays for an unknown outcome (the text can have gone out).
    let outcome;
    try {
      outcome = await machineRelay.deliverBoundPhone(bound.binding, sender, message, phoneInput);
    }
    catch (error) {
      // A refused request before any write is a relay that cannot run; an unknown error can have sent the text, so keep the mark.
      if ([400, 401, 404].includes(error?.status)) { agyPhoneSends.delete(msgId); return fail(MESSAGE_NO_RELAY); }
      await claimed?.markUsed();
      return send(200, { sent: true });
    }
    // OpenCode, Codex, agy, and Pi do not give a Phone receipt. A relay write does not prove that the app got the input.
    const result = openCodeRow || codexRow || agyRow || piRow || mcodeRow ? openCodeDeliverOutcome(outcome) : outcome;
    if (result?.outcome === 'not-sent') {
      agyPhoneSends.delete(msgId);
      if (result.reason === 'native-unavailable') return fail(nativeUnavailable);
      if (result.reason === 'target-unavailable' || result.reason === 'target-changed') return fail(MESSAGE_LIVE);
      if (result.reason === 'too-large') return fail(MESSAGE_TOO_LONG);
      if (result.reason === 'relay-unavailable') return fail(MESSAGE_NO_RELAY);
      if (result.reason === 'rate-limited') return fail(MESSAGE_RATE);
      return fail({ status: 409, body: { error: 'Cannot send now. Try again on the PC.' } });
    }
    await claimed?.markUsed();
    return send(200, { sent: true });
  }
  async function answerThread(threadId, body, localOnly = false, headers = {}, givenDevice = null) {
    // A question body `{ requestId, answers }`, or an approval body `{ requestId, decision, note? }`.
    const kind = exactKeys(body, ['requestId', 'answers']) ? 'question'
      : exactKeys(body, ['requestId', 'decision'], ['note']) ? 'approval' : '';
    if (threadId === null || !kind || typeof body.requestId !== 'string') return invalidAnswer;
    const denied = !localOnly && phoneDenial(headers, kind === 'approval' ? 'approve' : 'answer');
    if (denied) return forbiddenPhoneAction(denied);
    const memberRow = /^m:[a-f0-9]{16}:/.test(threadId);
    // On the session PC, a fresh scan closes an approval that the PC already answered.
    const thread = await findThreadForAction(threadId, kind === 'approval' && !memberRow);
    if (!thread) return localOnly || memberRow ? closedAnswer : { status: 404, body: { error: 'Thread not found' } };
    if (localOnly && thread.remote) return closedAnswer;
    // A board caller answers a member row with no home switch: the member route applies the member's own switches and checks.
    const remoteBoard = thread.remote === true && !localOnly && !Object.hasOwn(headers, 'x-asb-phone-device-id');
    const switchOn = remoteBoard || answerSwitch(kind);
    // A next-step card while the session asks a real AskUserQuestion: the reply would go into that question.
    if (kind === 'question' && thread[REAL_QUESTION] && thread[NEXT_STEP]?.requestId === body.requestId) return nextStepHeld;
    // A next-step question: the answer is the reply text, and its checks run in the contract order. A member's card goes to the
    // member's own route, which runs the same checks with its own switch, liveness, relay, and in-flight list.
    const nextStep = kind === 'question' && switchOn ? nextStepCard(thread) : null;
    if (nextStep && nextStep.requestId === body.requestId) {
      const reply = nextStepReply(nextStep.questions, body.answers);
      if (!reply) return invalidAnswer;
      // Contract P2b §1: the home sends the device only to a member that exports the flag; the member passes it as the headers would.
      if (thread.remote) return machineGroup?.answerMember?.(thread, body, givenDevice ?? answerDevice(headers)) ?? closedAnswer;
      return answerNextStep(thread, reply, body.requestId, givenDevice ?? answerDevice(headers));
    }
    // A row can have an open question and an open approval: the request ID and its kind pick one.
    const requests = switchOn ? thread[CLAUDE_QUESTION] || [] : [];
    const open = requests.find((record) => record.kind === kind && record.requestId === body.requestId);
    if (!open) {
      // A member keeps its own records: with another open request of this kind there, the member says if this one was replaced.
      if (thread.remote && requests.some((record) => record.kind === kind)) return machineGroup?.answerMember?.(thread, body) ?? closedAnswer;
      return claudeQuestions?.replaced(body.requestId) ? replacedAnswer : closedAnswer;
    }
    const { requestId, ...decision } = body;
    const answer = kind === 'question' ? answersFor(open.questions, body.answers) : checkedDecision(open.approval, decision);
    if (!answer) return invalidAnswer;
    if (thread.remote) return machineGroup?.answerMember?.(thread, body) ?? closedAnswer;
    // agy and mcode take the answer as keys in their kitty window.
    if (thread.provider === 'antigravity' || thread.provider === 'mcode') {
      const mcode = thread.provider === 'mcode';
      const unavailable = mcode ? mcodeUnavailable : agyUnavailable;
      const [answerKeys, approveKeys] = mcode ? [answerMcode, approveMcode] : [answerAgy, approveAgy];
      if (answeringRequests.has(requestId)) return unavailable;
      answeringRequests.add(requestId);
      let typed = false;
      try {
        typed = kind === 'question'
          ? (answerKeys ? await answerKeys(thread, open.questions, body.answers, open.createdAtMs) : false)
          : (approveKeys ? await approveKeys(thread, open.approval, answer.decision, open.createdAtMs) : false);
      } finally { answeringRequests.delete(requestId); }
      // A key went out but the prompt stayed: the request closes, so no second answer types more keys.
      if (mcode && typed === MCODE_UNKNOWN) { claudeQuestions.close(requestId); return mcodeUnknown; }
      // No answer form on the agy screen: the question stays open for an answer on the PC.
      if (!mcode && typed === 'no-form') return { status: 409, body: { error: AGY_NO_FORM } };
      if (typed !== true) {
        return typed === null
          ? (kind === 'approval' ? { status: 409, body: { error: 'This request is closed.' } } : closedAnswer)
          : unavailable;
      }
      if (!mcode) stopAgyWatcher(requestId);
    }
    return claudeQuestions.answer(requestId, answer) ? { status: 200, body: { answered: true } }
      : claudeQuestions.replaced(requestId) ? replacedAnswer : closedAnswer;
  }
  // The one binder of the next-step answer: the engine's own (from the rows), a test's, or none.
  const bindTarget = typeof bindMemberTarget === 'function' ? bindMemberTarget : async () => ({ ok: false, code: 'target-unavailable' });
  const machineIdForAnswer = () => String(scannedMachineId?.() || '');
  const phoneSessionId = (deviceId) => {
    const hex = createHash('sha256').update(`phone\0${deviceId}`).digest('hex').slice(0, 32).split('');
    hex[12] = '4';
    hex[16] = '8';
    const text = hex.join('');
    return `${text.slice(0, 8)}-${text.slice(8, 12)}-${text.slice(12, 16)}-${text.slice(16, 20)}-${text.slice(20, 32)}`;
  };
  // The device name of one phone frame: control characters, brackets, and newlines removed, cut to 64 code points, and `phone`
  // when empty (contract, Delivery).
  const phoneDeviceName = (deviceName) => [...String(deviceName || '').replace(/[\x00-\x1f\x7f-\x9f[\]]/g, '')].slice(0, 64).join('') || 'phone';
  const phoneMessagePrompt = (text, files) => {
    const lines = files.map((file) => `Attached file: ${file.path} (${file.name}, ${formatAttachmentSize(file.size)})`);
    if (text) lines.push(text);
    return lines.join('\n');
  };
  // The rollout path of one local Codex row (contract H3), or '' when it cannot be resolved. The rule of `src/codex-data.mjs`:
  // the row's `rollout_path` in the source database of the source that gave the row. Read per request; it never enters a row.
  const codexRolloutPath = async (thread) => {
    const dataDir = thread[SOURCE_DIR];
    // Only a thread UUID is a row of the database (the row rule of `src/switchboard.mjs`), so it holds no SQL text.
    if (typeof dataDir !== 'string' || !dataDir || !UUID.test(String(thread.externalId))) return '';
    try {
      const rows = await querySqliteJson(await discoverCodexStateDatabase(dataDir),
        `select rollout_path from threads where id = '${String(thread.externalId)}' limit 1;`);
      const value = rows?.[0]?.rollout_path;
      return typeof value === 'string' && value ? value : '';
    } catch { return ''; }
  };
  // The P1 chat reply of one local Desktop Code row, or the P1 404. The member route and the loopback route share it.
  // Contract T: `tools` adds the tool items of the transcript.
  const badChatCursor = { status: 400, body: { error: INVALID_CHAT_CURSOR } };
  const threadChat = async (thread, limit = 0, tools = false, before) => {
    const options = { ...(limit ? { limit } : {}), tools, before };
    const readError = (error) => (error?.message === INVALID_CHAT_CURSOR || before !== undefined && error?.code === 'ENOENT') ? badChatCursor
      : { status: 404, body: { error: 'No chat for this session.' } };
    // Local Antigravity CLI (agy) rows read their checked `transcript.jsonl` tail (`readAgyChat`).
    if (thread?.provider === 'antigravity') {
      if (thread.remote || thread.remoteCache) return { status: 404, body: { error: 'No chat for this session.' } };
      const transcriptPath = thread[AGY_TRANSCRIPT_PATH];
      if (typeof transcriptPath !== 'string' || !transcriptPath) return { status: 404, body: { error: 'No chat for this session.' } };
      try {
        const chat = await readAgyChat(transcriptPath, { ...options, conversationId: String(thread.externalId || ''), ...(homeDir ? { homeDir } : {}) });
        return { status: 200, body: { api: 1, threadId: thread.id, ...chat } };
      } catch (error) { return readError(error); }
    }
    // A local Pi row reads its checked session file tail (`readPiChat`).
    if (thread?.provider === 'pi') {
      const file = !thread.remote && !thread.remoteCache ? thread[PI_SESSION_FILE] : '';
      if (typeof file !== 'string' || !file) return { status: 404, body: { error: 'No chat for this session.' } };
      try {
        return { status: 200, body: { api: 1, threadId: thread.id, ...await readPiChat(file, options) } };
      } catch (error) { return readError(error); }
    }
    // A local MiniMax Code row reads its checked messages.jsonl tail.
    if (thread?.provider === 'mcode') {
      const file = !thread.remote && !thread.remoteCache ? thread[MCODE_HISTORY_FILE] : '';
      if (typeof file !== 'string' || !file) return { status: 404, body: { error: 'No chat for this session.' } };
      try {
        return { status: 200, body: { api: 1, threadId: thread.id, ...await readMcodeChat(file, options) } };
      } catch (error) { return readError(error); }
    }
    // Contract H3: a local Codex row reads its rollout tail (`readCodexChat`); a member row reaches here only through chatMember.
    if (thread?.provider === 'codex') {
      if (thread.remote || thread.remoteCache) return { status: 404, body: { error: 'No chat for this session.' } };
      const rolloutPath = await codexRolloutPath(thread);
      if (!rolloutPath) return { status: 404, body: { error: 'No chat for this session.' } };
      try {
        const chat = await readCodexChat(rolloutPath, options);
        return { status: 200, body: { api: 1, threadId: thread.id, ...chat } };
      } catch (error) { return readError(error); }
    }
    // Contract H1: a Desktop app row and a Claude Code CLI row read the same transcript (`readClaudeChat`).
    // Contract H2: a local OpenCode row reads its own database (`readOpenCodeChat`); a member row reaches here only through chatMember.
    if (thread?.provider === 'opencode') {
      if (thread.remote || thread.remoteCache) return { status: 404, body: { error: 'No chat for this session.' } };
      const dataDir = thread[SOURCE_DIR];
      if (typeof dataDir !== 'string' || !dataDir) return { status: 404, body: { error: 'No chat for this session.' } };
      try {
        const chat = await readOpenCodeChat({ dbPath: path.join(dataDir, 'opencode.db'), sessionId: String(thread.externalId),
          ...options });
        return { status: 200, body: { api: 1, threadId: thread.id, ...chat } };
      } catch (error) { return readError(error); }
    }
    const sessionIds = thread?.[CLI_SESSION_IDS];
    if (thread?.provider !== 'claude-desktop-code' || thread.remote || thread.remoteCache || !sessionIds?.length) {
      return { status: 404, body: { error: 'No chat for this session.' } };
    }
    try {
      const sources = await readSources();
      const source = (Array.isArray(sources) ? sources : []).find((item) => item.id === thread.sourceId);
      const file = await claudeChatFile(source?.projectsDir, sessionIds);
      if (!file) return { status: 404, body: { error: 'No chat for this session.' } };
      return { status: 200, body: { api: 1, threadId: thread.id, ...await readClaudeChat(file, options) } };
    } catch (error) { return readError(error); }
  };
  const server = http.createServer(async (request, response) => {
    let url;
    try { url = new URL(request.url, 'http://127.0.0.1'); }
    catch { sendJson(response, 400, { error: 'Invalid request URL.' }); return; }
    const address = server.address();
    const expectedHost = `127.0.0.1:${address?.port}`;
    if (request.headers.host !== expectedHost) {
      sendJson(response, 403, { error: 'Use the local ASB address.' });
      return;
    }
    const localAction = url.pathname.match(/^\/api\/threads\/([^/]+)\/(mark-unread|mark-read|pin|unpin|move-pin|discard-result|keep-result|drawer-in|drawer-out|mute|unmute)$/);
    const unreadSettingsRoute = url.pathname === '/api/settings/unread';
    const sourcesRoute = url.pathname === '/api/sources' && Boolean(listSources);
    const removeSourceMatch = removeSource && url.pathname.match(/^\/api\/sources\/([a-z0-9][a-z0-9-]{0,79})\/remove$/);
    const agentStatusRoute = url.pathname === '/api/agent/status';
    const agentUiRoute = url.pathname === '/api/agent/ui';
    const phoneReadRoute = phoneGateway && (['/api/phone', '/api/service'].includes(url.pathname)
      || (Boolean(phoneGateway.files) && url.pathname === '/api/phone/files'));
    const phoneRevoke = phoneGateway && url.pathname.match(/^\/api\/phone\/devices\/([a-f0-9]{12})\/revoke$/);
    const phonePermissions = phoneGateway && url.pathname.match(/^\/api\/phone\/devices\/([a-f0-9]{12})\/permissions$/);
    const phoneActionRoute = phoneGateway && (['/api/phone/settings', '/api/phone/pairing'].includes(url.pathname)
      || (Boolean(phoneGateway.files) && url.pathname === '/api/phone/files/delete') || Boolean(phoneRevoke || phonePermissions));
    const groupRoute = machineGroup && url.pathname.match(/^\/api\/group(?:\/(invite|join|remove|leave|settings|update))?$/);
    const bridgeRoute = bridgeCoverage && url.pathname.match(/^\/api\/bridge(?:\/(install))?$/);
    // The receipt route exists only when the relay can send exact receipts.
    const relayRoute = machineRelay && url.pathname.match(machineRelay.sendReceipt ? /^\/api\/relay\/(homes|remote-peers|send|receipt)$/
      : /^\/api\/relay\/(homes|remote-peers|send)$/)?.[1];
    // The activity reads (contract 2); each exists only when the engine gives its service.
    const activityRoute = url.pathname.match(/^\/api\/activity\/(messages|thread|usage)$/)?.[1];
    const activityReady = activityRoute === 'usage' ? Boolean(activityUsage) : Boolean(activityRoute) && Boolean(activityMessages);
    const chatRoute = url.pathname.match(/^\/api\/threads\/([^/]{1,512})\/chat$/)?.[1];
    const panelRoute = Boolean(panelMachines) && url.pathname === '/api/panel';
    const usageExportRoute = typeof activityUsage?.exportAll === 'function' && url.pathname === '/api/usage/export';
    const usageImportRoute = typeof activityUsage?.importAll === 'function' && url.pathname === '/api/usage/import';
    const backupReady = typeof activityUsage?.backup?.status === 'function';
    const usageBackupRoute = backupReady && url.pathname === '/api/usage/backup';
    const usageBackupAction = backupReady ? url.pathname.match(/^\/api\/usage\/backup\/(settings|now)$/)?.[1] : undefined;
    const inboxRoute = url.pathname === '/api/connector/inbox';
    const eventRoute = url.pathname === '/api/events';
    const paletteRoute = url.pathname === '/api/palette';
    const engineStopRoute = Boolean(onStop) && url.pathname === '/api/engine/stop';
    const showWindowRoute = url.pathname === '/api/engine/show-window';
    const openSessionRoute = Boolean(openSessionForAgent) && url.pathname === '/api/agent/open-session';
    const resolveRoute = Boolean(resolveSession) && url.pathname === '/api/agent/resolve-session';
    const resolveBoundRoute = Boolean(resolveBound) && url.pathname === '/api/agent/resolve-bound';
    const sendMemberRoute = Boolean(sendMember) && url.pathname === '/api/agent/send-member';
    const listReferencesRoute = Boolean(listReferences) && url.pathname === '/api/agent/list-references';
    // `/api/agent/wait` for every app; `/api/agent/claude-wait` stays for the Claude client of the last version.
    const claudeWaitRoute = Boolean(claudeQuestions) && ['/api/agent/wait', '/api/agent/claude-wait'].includes(url.pathname);
    const claudePoll = claudeQuestions ? url.pathname.match(/^\/api\/agent\/(?:claude-)?wait\/([0-9a-f]{32})$/) : null;
    const answerMatch = claudeQuestions ? url.pathname.match(/^\/api\/threads\/([^/]+)\/answer$/) : null;
    // The phone message route of P2; its switch is checked in the handler (off: 404 `Route is not available.`).
    const messageMatch = url.pathname.match(/^\/api\/threads\/([^/]+)\/message$/);
    const messageRoute = Boolean(messageMatch);
    // Contract F: phone file upload loopback twin; the gateway forwards its read body here. The gate is checked in the handler.
    const filesRoute = Boolean(phoneGateway?.files) && url.pathname === '/api/files';
    const actionRoute = /^\/api\/threads\/[^/]+\/open$/.test(url.pathname) || Boolean(localAction) || unreadSettingsRoute
      || (sourcesRoute && request.method !== 'GET') || Boolean(removeSourceMatch) || phoneActionRoute || paletteRoute || agentUiRoute || engineStopRoute || showWindowRoute || openSessionRoute || resolveRoute || resolveBoundRoute || listReferencesRoute || sendMemberRoute
      || claudeWaitRoute || Boolean(claudePoll) || Boolean(answerMatch) || messageRoute || filesRoute
      || Boolean(groupRoute?.[1]) || Boolean(bridgeRoute?.[1]) || ['send', 'receipt'].includes(relayRoute) || usageImportRoute || Boolean(usageBackupAction);
    const readApiRoute = url.pathname === '/api/dashboard' || Boolean(chatRoute) || panelRoute || inboxRoute || eventRoute || (sourcesRoute && request.method === 'GET') || phoneReadRoute || agentStatusRoute
      || Boolean(groupRoute && !groupRoute[1]) || Boolean(bridgeRoute && !bridgeRoute[1]) || ['homes', 'remote-peers'].includes(relayRoute) || activityReady || usageExportRoute || usageBackupRoute;
    const readRoute = readApiRoute;
    if (usageBackupRoute || usageBackupAction) response.setHeader('Cache-Control', 'no-store');
    if (!readRoute && !actionRoute) {
      sendJson(response, 404, { error: 'Route is not available in ASB.' });
      return;
    }
    if ((readRoute && request.method !== 'GET') || (actionRoute && request.method !== 'POST')) {
      response.writeHead(405, { allow: actionRoute ? 'POST' : 'GET' });
      response.end('Method not allowed');
      return;
    }
    if (actionRoute && (request.headers.origin !== `http://${expectedHost}`
      || !['same-origin', undefined].includes(request.headers['sec-fetch-site']))) {
      sendJson(response, 403, { error: 'Use session actions from ASB.' });
      return;
    }
    if (readApiRoute && ((request.headers.origin !== undefined && request.headers.origin !== `http://${expectedHost}`)
      || !['same-origin', 'none', undefined].includes(request.headers['sec-fetch-site']))) {
      sendJson(response, 403, { error: 'Use the local ASB API.' });
      return;
    }
    response.setHeader('X-Content-Type-Options', 'nosniff');
    response.setHeader('Cross-Origin-Resource-Policy', 'same-origin');
    response.setHeader('Content-Security-Policy', "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'");
    // The ASB top-bar extension (gnome-shell/): three counts, the newest rows, and the machines.
    if (panelRoute) {
      response.setHeader('Cache-Control', 'no-store');
      try {
        const [dashboard, machines] = await Promise.all([loadSharedDashboard(), panelMachines()]);
        sendJson(response, 200, panelReply(dashboard, machines));
      } catch { sendJson(response, 500, { error: 'ASB cannot read the sessions.' }); }
      return;
    }
    if (activityReady) {
      response.setHeader('Cache-Control', 'no-store');
      const params = url.searchParams;
      const period = params.get('period') ?? (activityRoute === 'usage' ? '30d' : '7d');
      if (!(activityRoute === 'usage' ? ACTIVITY_PERIODS : ACTIVITY_PERIODS.slice(0, 3)).includes(period)) {
        sendJson(response, 400, { error: 'Invalid period.' });
        return;
      }
      // The phone gateway asks with text=0: the reply then has no message text.
      const textless = activityRoute === 'messages' && params.has('text');
      if (textless && (params.getAll('text').length !== 1 || params.get('text') !== '0')) {
        sendJson(response, 400, { error: 'Invalid query.' });
        return;
      }
      let query = null;
      if (activityRoute === 'thread') {
        const names = [...new Set(params.keys())].filter((name) => !['period', 'limit', 'from', 'to'].includes(name)).sort().join(',');
        const seat = (name) => params.getAll(name).length === 1 && SEAT.test(params.get(name));
        // A status thread: the messages of one status group that the ledger legend opens.
        const status = names === 'status' && params.getAll('status').length === 1 && ['written', 'held', 'not-sent', 'unknown'].includes(params.get('status'));
        // All messages of the period: all=1 is the only selector.
        const every = names === 'all' && params.getAll('all').length === 1 && params.get('all') === '1';
        query = every ? { all: true } : names === 'seat' && seat('seat') ? { seat: params.get('seat') } : names === 'a,b' && seat('a') && seat('b')
          ? { a: params.get('a'), b: params.get('b') } : status ? { status: params.get('status') } : null;
        if (!query) {
          sendJson(response, 400, { error: 'Invalid session.' });
          return;
        }
        // An older page of the thread: the newest 1 to 600 messages (default 60).
        if (params.has('limit')) {
          const limit = params.getAll('limit').length === 1 && /^[1-9][0-9]{0,2}$/.test(params.get('limit')) ? Number(params.get('limit')) : 0;
          if (!limit || limit > 600) {
            sendJson(response, 400, { error: 'Invalid query.' });
            return;
          }
          query.limit = limit;
        }
        // A time thread: the all-messages thread of one hour or day of the count strip, from <= atMs < to.
        if (params.has('from') || params.has('to')) {
          const time = (name) => params.getAll(name).length === 1 && /^(0|[1-9][0-9]{0,15})$/.test(params.get(name)) ? Number(params.get(name)) : null;
          const [from, to] = [time('from'), time('to')];
          if (!query.all || from === null || to === null || from >= to) {
            sendJson(response, 400, { error: 'Invalid query.' });
            return;
          }
          Object.assign(query, { from, to });
        }
      }
      // Read-only: the bridge databases, the cached rows, and the member replies.
      try {
        const report = activityRoute === 'usage' ? await activityUsage.report(period)
          : activityRoute === 'thread' ? await activityMessages.thread(period, query)
          : textless ? await activityMessages.report(period, { text: false }) : await activityMessages.report(period);
        // A time thread outside the period has no reply.
        if (activityRoute === 'thread') { sendJson(response, report ? 200 : 400, report ?? { error: 'Invalid query.' }); return; }
        const { nowMs: _, ...content } = report;
        const etag = `"${createHash('sha256').update(JSON.stringify(content)).digest('base64url')}"`;
        const headers = { etag, 'cache-control': 'no-store' };
        if (request.headers['if-none-match'] === etag) { response.writeHead(304, headers); response.end(); return; }
        const gzip = acceptsGzip(request.headers['accept-encoding']);
        const text = JSON.stringify(report);
        const body = gzip ? await gzipAsync(text) : text;
        response.writeHead(200, { ...headers, 'content-type': 'application/json; charset=utf-8',
          ...(gzip ? { 'content-encoding': 'gzip', vary: 'Accept-Encoding' } : {}) });
        response.end(body);
      } catch { sendJson(response, 500, { error: 'Cannot read the ASB activity.' }); }
      return;
    }
    // The usage ledger file of `asb usage export` and `asb usage import`.
    if (usageExportRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to export usage.' });
        return;
      }
      try { sendJson(response, 200, await activityUsage.exportAll()); }
      catch (error) { sendJson(response, error.statusCode === 409 ? 409 : 500, { error: error.statusCode === 409 ? error.message : 'ASB cannot export the usage.' }); }
      return;
    }
    if (usageImportRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to import usage.' });
        return;
      }
      let body;
      try { body = await readBody(request, maxUsageImportBytes); } catch (error) {
        sendJson(response, error.statusCode === 413 ? 413 : 400, { error: error.statusCode === 413 ? 'The file is too large for an ASB usage export.' : 'This file is not an ASB usage export.' });
        return;
      }
      try { sendJson(response, 200, await activityUsage.importAll(body)); }
      catch (error) {
        sendJson(response, error.statusCode === 400 ? 400 : 500, { error: error.statusCode === 400 ? 'This file is not an ASB usage export.'
          : error.expose ? error.message : 'ASB cannot import the usage.' });
      }
      return;
    }
    // The daily usage backups (src/usage-backup.mjs).
    if (usageBackupRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to read usage backups.' });
        return;
      }
      try { sendJson(response, 200, await activityUsage.backup.status()); }
      catch { sendJson(response, 500, { error: 'ASB cannot read the usage backups.' }); }
      return;
    }
    if (usageBackupAction === 'settings') {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to change usage backups.' });
        return;
      }
      let body;
      try { body = await readBody(request, 8 * 1024); } catch {
        sendJson(response, 400, { error: 'Invalid backup settings.' });
        return;
      }
      try { sendJson(response, 200, await activityUsage.backup.saveSettings(body)); }
      catch (error) { sendJson(response, error.statusCode === 400 ? 400 : 500, { error: error.statusCode === 400 ? error.message : 'ASB cannot save the backup settings.' }); }
      return;
    }
    if (usageBackupAction === 'now') {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to back up usage.' });
        return;
      }
      let body;
      try { body = await readBody(request, 1024); } catch { body = null; }
      if (!exactKeys(body, [])) {
        sendJson(response, 400, { error: 'Invalid backup request.' });
        return;
      }
      try { sendJson(response, 200, await activityUsage.backup.runNow()); }
      catch (error) {
        const known = [409, 500].includes(error.statusCode);
        sendJson(response, known ? error.statusCode : 500, { error: known ? error.message : 'ASB cannot make the usage backup.' });
      }
      return;
    }
    if (engineStopRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to stop ASB.' });
        return;
      }
      let body;
      try { body = await readBody(request); } catch (error) { sendJson(response, error.statusCode || 500, { error: 'Invalid stop request.' }); return; }
      if (!body || typeof body !== 'object' || Array.isArray(body) || Object.keys(body).length) {
        sendJson(response, 400, { error: 'Invalid stop request.' });
        return;
      }
      // The reply goes out before the engine closes its connections.
      response.once('close', () => onStop());
      sendJson(response, 200, { stopping: true });
      return;
    }
    if (showWindowRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to open an ASB window.' });
        return;
      }
      let body;
      try { body = await readBody(request, 1024); } catch { body = null; }
      if (!exactKeys(body, ['window']) || !['board', 'messages', 'usage', 'search'].includes(body.window)) {
        sendJson(response, 400, { error: 'Invalid window request.' });
        return;
      }
      expireUiClients();
      if (!uiClients.size) {
        sendJson(response, 200, { shown: false });
        return;
      }
      // Each report re-inserts its client, so the last key is the board that reported last.
      snapshot.broadcastEvent('show-window', { window: body.window, clientId: [...uiClients.keys()].at(-1) });
      if (body.window === 'board' || body.window === 'search') raiseEvent({ app: `${ASB_APP_ID}.desktop` });
      sendJson(response, 200, { shown: true });
      return;
    }
    if (bridgeRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!bridgeRoute[1]) {
        try { sendJson(response, 200, await bridgeCoverage.status({ force: url.searchParams.get('refresh') === '1' })); }
        catch { sendJson(response, 500, { error: 'ASB cannot check ASB Bridge.' }); }
        return;
      }
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token to install ASB Bridge.' });
        return;
      }
      let body;
      try { body = await readBody(request, 4 * 1024); } catch (error) { sendJson(response, error.statusCode === 413 ? 413 : 400, { error: 'Invalid install request.' }); return; }
      try {
        const result = await bridgeCoverage.install(body);
        sendJson(response, result.status, result.body);
      } catch { sendJson(response, 500, { error: 'ASB cannot install ASB Bridge.' }); }
      return;
    }
    if (sendMemberRoute) {
      // The delivery budget counts from here, so the body read and the dashboard wait use it too.
      const startedAtMs = now();
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token for agent access.' });
        return;
      }
      let body;
      try { body = await readBody(request, 2 * 1024 * 1024); } catch (error) { sendJson(response, error.statusCode === 413 ? 413 : 400, { error: 'Invalid send request.' }); return; }
      const fields = body && typeof body === 'object' && !Array.isArray(body) ? Object.keys(body).sort().join(',') : 'invalid';
      if (fields !== 'caller,message,mode,reference,remainingMs' || typeof body.reference !== 'string' || !validCaller(body.caller)
        || !['prompting', 'bypass', 'unknown'].includes(body.mode)
        || !Number.isInteger(body.remainingMs) || body.remainingMs < 0 || body.remainingMs > 20_000) {
        sendJson(response, 400, { error: 'Invalid send request.' });
        return;
      }
      // The cached rows and the caller registry, then the member's resolve and deliver routes; no state write here.
      try {
        const dashboard = await dashboardForRequest();
        sendJson(response, 200, await sendMember({ reference: body.reference, caller: { runtimeSessionId: body.caller.runtimeSessionId,
          configDir: body.caller.configDir }, mode: body.mode, message: body.message, remainingMs: Math.max(0, body.remainingMs - (now() - startedAtMs)) }, dashboard));
      }
      catch { sendJson(response, 500, { error: 'Cannot send the message.' }); }
      return;
    }
    if (claudeWaitRoute || claudePoll) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token for agent access.' });
        return;
      }
      let body;
      try { body = await readBody(request, claudePoll ? 1024 : 256 * 1024); } catch (error) {
        sendJson(response, error.statusCode === 413 ? 413 : 400, { error: claudePoll ? 'Invalid request.' : 'Invalid question.' });
        return;
      }
      if (claudePoll) {
        if (!exactKeys(body, [])) { sendJson(response, 400, { error: 'Invalid request.' }); return; }
        // A client that leaves early ends its held wait.
        const left = new AbortController();
        response.once('close', () => left.abort());
        const reply = claudeQuestions.wait(claudePoll[1], claudeWaitMs, left.signal);
        if (!reply) { sendJson(response, 404, { error: 'Unknown question.' }); return; }
        const result = await reply;
        if (!response.destroyed) sendJson(response, 200, result);
        return;
      }
      const sessionKey = /^[A-Za-z0-9_-]{1,128}$/;
      // OpenCode checks first so it does not read the session context for a request that stays on the PC.
      const checkApproval = url.pathname === '/api/agent/wait' && exactKeys(body, ['checkApproval', 'provider', 'sessionKey'])
        && body.provider === 'opencode' && body.checkApproval === true;
      const wanted = url.pathname === '/api/agent/claude-wait'
        ? exactKeys(body, ['questions', 'sessionId']) && typeof body.sessionId === 'string' && sessionKey.test(body.sessionId)
          && { provider: 'claude', sessionKey: body.sessionId, questions: body.questions }
        : (exactKeys(body, ['provider', 'question', 'sessionKey']) && exactKeys(body.question, ['questions'])
          || exactKeys(body, ['approval', 'provider', 'sessionKey']) || checkApproval) && PROVIDERS.includes(body.provider)
          && typeof body.sessionKey === 'string' && sessionKey.test(body.sessionKey)
          && { provider: body.provider, sessionKey: body.sessionKey, ...(body.question ? { questions: body.question.questions } : { approval: body.approval }) };
      if (!wanted) {
        sendJson(response, 400, { error: body?.approval !== undefined ? 'Invalid approval.' : 'Invalid question.' });
        return;
      }
      try {
        const kind = checkApproval || wanted.approval !== undefined ? 'approval' : 'question';
        const codexApproval = wanted.provider === 'codex' && kind === 'approval';
        const ready = answerSwitch(kind) && ((codexApproval ? await phoneApprovalRecentlySeen() : await phonePaired())
          || machineGroup?.memberPhoneReady?.(kind, codexApproval));
        if (!ready || !answerSwitch(kind)) { sendJson(response, 200, { wait: false }); return; }
        if (checkApproval) { sendJson(response, 200, { wait: claudeQuestions.canOpen(wanted.provider, wanted.sessionKey) }); return; }
        const { requestId } = claudeQuestions.open(wanted);
        if (wanted.provider === 'antigravity' && wanted.approval !== undefined && watchAgy) {
          stopAgyWatcher(requestId);
          const stop = watchAgy(requestId, wanted.sessionKey, wanted.approval);
          if (typeof stop === 'function') agyWatchers.set(requestId, stop);
        }
        startQuestionTimer();
        sendJson(response, 200, { wait: true, requestId });
      } catch (error) {
        sendJson(response, [400, 503].includes(error.statusCode) ? error.statusCode : 500,
          { error: [400, 503].includes(error.statusCode) ? error.message : 'Cannot hold the question.' });
      }
      return;
    }
    if (openSessionRoute || resolveRoute || resolveBoundRoute || listReferencesRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token for agent access.' });
        return;
      }
      let body;
      try { body = await readBody(request, 8 * 1024); } catch (error) { sendJson(response, error.statusCode === 413 ? 413 : 400, { error: 'Invalid resolve request.' }); return; }
      if (listReferencesRoute) {
        if (!exactKeys(body, ['caller'], ['compact', 'hostCheck', 'pipeProof']) || !validCaller(body.caller)
          || (Object.hasOwn(body, 'compact') && body.compact !== true)
          || (Object.hasOwn(body, 'hostCheck') && body.hostCheck !== true)
          || (Object.hasOwn(body, 'pipeProof') && body.pipeProof !== true)) {
          sendJson(response, 400, { error: 'Invalid resolve request.' });
          return;
        }
        // Reads the cached rows, the registries, and the relay lists; no key file, no socket, no state write.
        try { sendJson(response, 200, await listReferences({ caller: { runtimeSessionId: body.caller.runtimeSessionId, configDir: body.caller.configDir },
          ...(body.pipeProof === true ? { pipeProof: true } : {}), ...(body.hostCheck === true ? { hostCheck: true } : {}),
          ...(body.compact === true ? { compact: true } : {}) }, await dashboardForRequest())); }
        catch { sendJson(response, 500, { error: 'Cannot resolve the session reference.' }); }
        return;
      }
      if (resolveBoundRoute) {
        const caller = body?.caller;
        if (!exactKeys(body, ['caller', 'msgId', 'reference', 'remainingMs'], ['hostCheck', 'pipeProof'])
          || (Object.hasOwn(body, 'pipeProof') && body.pipeProof !== true) || (Object.hasOwn(body, 'hostCheck') && body.hostCheck !== true)
          || typeof body.reference !== 'string' || !validCaller(caller)
          || typeof body.msgId !== 'string' || !UUID.test(body.msgId)
          || !Number.isInteger(body.remainingMs) || body.remainingMs < 0 || body.remainingMs > 20_000) {
          sendJson(response, 400, { error: 'Invalid resolve request.' });
          return;
        }
        // Reads the cached rows and the registries; no key file, no socket, no state write.
        try { sendJson(response, 200, await resolveBound({ reference: body.reference, caller: { runtimeSessionId: caller.runtimeSessionId,
          configDir: caller.configDir }, msgId: body.msgId, remainingMs: body.remainingMs, ...(body.pipeProof === true ? { pipeProof: true } : {}),
          ...(body.hostCheck === true ? { hostCheck: true } : {}) },
          await dashboardForRequest())); }
        catch { sendJson(response, 500, { error: 'Cannot resolve the session reference.' }); }
        return;
      }
      if (!exactKeys(body, ['reference'], openSessionRoute ? ['configDir'] : ['configDir', 'sourceId']) || typeof body.reference !== 'string'
        || (Object.hasOwn(body, 'sourceId') && (typeof body.sourceId !== 'string' || !SOURCE_ID.test(body.sourceId)))
        || (Object.hasOwn(body, 'configDir') && (typeof body.configDir !== 'string' || body.configDir.length > 4096 || !path.isAbsolute(body.configDir)))) {
        sendJson(response, 400, { error: 'Invalid resolve request.' });
        return;
      }
      const action = openSessionRoute ? openSessionForAgent : resolveSession;
      try { sendJson(response, 200, await action({ reference: body.reference, ...(Object.hasOwn(body, 'sourceId') ? { sourceId: body.sourceId } : {}),
        ...(Object.hasOwn(body, 'configDir') ? { configDir: body.configDir } : {}) }, await dashboardForRequest())); }
      catch { sendJson(response, 500, { error: 'Cannot resolve the session reference.' }); }
      return;
    }
    if (agentStatusRoute || agentUiRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the current ASB source token for agent access.' });
        return;
      }
      try {
        expireUiClients();
        if (agentStatusRoute) {
          sendJson(response, 200, { apiVersion: 1, pid: process.pid, mode: serviceMode ? 'service' : 'desktop',
            appVersion, rootDir, sourcesPath, sourcesRevision: await readSourcesRevision(),
            backendRevision: snapshot.cachedDashboard()?.sourcesRevision ?? null,
            // An open event stream keeps the last report of its client current: the window reports each change.
            ui: { clients: [...uiClients.values()].map((client) => uiStreams.has(client.clientId) ? { ...client, reportedAtMs: now() } : client) } });
        } else {
          const body = await readBody(request);
          const revision = (value) => value === null || typeof value === 'string' && SOURCE_REVISION.test(value);
          const closed = exactKeys(body, ['clientId', 'closed']) && body.closed === true;
          const active = exactKeys(body, ['clientId', 'dirty', 'profilesRevision', 'profilesVisible', 'sourcesRevision'])
            && revision(body.sourcesRevision) && revision(body.profilesRevision)
            && typeof body.profilesVisible === 'boolean' && typeof body.dirty === 'boolean';
          if ((!closed && !active) || typeof body.clientId !== 'string' || !UUID.test(body.clientId)) {
            sendJson(response, 400, { error: 'Invalid ASB UI report.' });
            return;
          }
          const reportedAtMs = now();
          if (closed) {
            uiClients.delete(body.clientId);
            closedUiClients.set(body.clientId, reportedAtMs);
            while (closedUiClients.size > 16) closedUiClients.delete(closedUiClients.keys().next().value);
          } else if (!closedUiClients.has(body.clientId)) {
            // A report still in flight must not reopen a closed window.
            uiClients.delete(body.clientId);
            uiClients.set(body.clientId, { ...body, reportedAtMs });
            while (uiClients.size > 16) uiClients.delete(uiClients.keys().next().value);
          }
          sendJson(response, 200, { received: true, reportedAtMs });
        }
      } catch (error) {
        sendJson(response, error.statusCode || 500, { error: error.statusCode === 400 ? 'Invalid ASB UI report.' : 'Cannot read ASB agent state.' });
      }
      return;
    }
    if (phoneReadRoute || phoneActionRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use phone access settings from the ASB window.' });
        return;
      }
      try {
        let result;
        if (phoneReadRoute && url.pathname === '/api/service') result = { service: Boolean(serviceMode), pid: process.pid };
        else if (phoneReadRoute && url.pathname === '/api/phone/files') result = await phoneGateway.files.status();
        // The gateway never forwards this Preferences route.
        else if (phoneReadRoute) result = { ...await phoneGateway.status(),
          ...(claudeHookStatus ? { claudeHook: await claudeHookStatus().catch(() => []) } : {}),
          ...(codexHookStatus ? { codexHook: await codexHookStatus().catch(() => []) } : {}) };
        else {
          const body = await readBody(request);
          const fields = body && typeof body === 'object' && !Array.isArray(body) ? Object.keys(body).sort().join(',') : 'invalid';
          // sendText (the message text switch), answer (the answer switch), and approve (the approve switch) are optional: without
          // them the saved values stay.
          const settingsFields = url.pathname === '/api/phone/settings'
            && exactKeys(body, ['bindAddresses', 'enabled', 'port'], ['answer', 'approve', 'message', 'sendText'])
            && ['sendText', 'answer', 'approve', 'message'].every((name) => body[name] === undefined || typeof body[name] === 'boolean');
          const permissionFields = phonePermissions && exactKeys(body, ['answer', 'approve', 'message'])
            && Object.values(body).every((value) => typeof value === 'boolean');
          if (url.pathname === '/api/phone/settings' ? !settingsFields : phonePermissions ? !permissionFields : fields !== '') {
            sendJson(response, 400, { error: 'Invalid phone action.' });
            return;
          }
          if (url.pathname === '/api/phone/settings') {
            const addresses = body.bindAddresses;
            if (typeof body.enabled !== 'boolean' || !Array.isArray(addresses) || addresses.length > 8
              || !addresses.every((value) => typeof value === 'string') || new Set(addresses).size !== addresses.length
              || !Number.isInteger(body.port) || body.port < 1024 || body.port > 65535 || body.port === address.port) {
              sendJson(response, 400, { error: 'Invalid phone settings. Choose up to eight different addresses and a port from 1024 to 65535 that is different from the ASB port.' });
              return;
            }
            result = await phoneGateway.updateSettings(body);
          } else if (phonePermissions) {
            result = await phoneGateway.updateDevicePermissions(phonePermissions[1], body);
          } else if (url.pathname === '/api/phone/files/delete') {
            result = await phoneGateway.files.deleteAll();
          } else result = phoneRevoke ? await phoneGateway.revokeDevice(phoneRevoke[1]) : await phoneGateway.createPairing();
        }
        sendJson(response, 200, result);
      } catch (error) {
        sendJson(response, error.statusCode || 500, { error: error instanceof SyntaxError ? 'Invalid phone action.'
          : error.statusCode === 400 ? error.message : 'Cannot update ASB phone access.' });
      }
      return;
    }
    if (groupRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use machine group actions from ASB.' });
        return;
      }
      try {
        const action = groupRoute[1];
        let result;
        if (!action) {
          result = await machineGroup.status();
          // Only a group with another machine runs the relay.
          if (machineRelay?.status && result.members.some((member) => !member.isSelf)) result = { ...result, relay: machineRelay.status() };
        } else {
          const body = await readBody(request);
          const fields = body && typeof body === 'object' && !Array.isArray(body) ? Object.keys(body).sort().join(',') : 'invalid';
          const valid = action === 'join' ? fields === 'link,name' && typeof body.link === 'string' && typeof body.name === 'string'
            : action === 'remove' || action === 'update' ? fields === 'machineId' && typeof body.machineId === 'string'
              : action === 'settings' ? ['boardSync', 'autoUpdate', 'autoUpdate,boardSync'].includes(fields)
                && Object.values(body).every((value) => typeof value === 'boolean') : fields === '';
          if (!valid) {
            sendJson(response, 400, { error: 'Invalid machine group action.' });
            return;
          }
          result = action === 'invite' ? await machineGroup.invite() : action === 'join' ? await machineGroup.join(body)
            : action === 'remove' ? await machineGroup.remove(body.machineId)
              : action === 'settings' ? await machineGroup.setSettings(body) : action === 'update' ? await machineGroup.update(body.machineId)
                : await machineGroup.leave();
          invalidateDashboard('asb-group', { hard: false });
        }
        sendJson(response, 200, result);
      } catch (error) {
        if (error instanceof SyntaxError) sendJson(response, 400, { error: 'Invalid machine group action.' });
        else if ([400, 409, 502].includes(error.statusCode)) {
          sendJson(response, error.statusCode, { error: error.message, ...(error.suggestion ? { suggestion: error.suggestion } : {}) });
        } else sendJson(response, error.statusCode === 413 ? 413 : 500, { error: 'Cannot update the ASB machine group.' });
      }
      return;
    }
    if (relayRoute) {
      response.setHeader('Cache-Control', 'no-store');
      // Only the engine's relay process holds the token.
      if (!expectedSourceToken.length || !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the relay routes from the ASB message relay.' });
        return;
      }
      try {
        if (relayRoute === 'homes') sendJson(response, 200, await machineRelay.homes(await readSources()));
        else if (relayRoute === 'remote-peers') sendJson(response, 200, machineRelay.remotePeers());
        else if (relayRoute === 'receipt') {
          const result = await machineRelay.sendReceipt(await readBody(request, 64 * 1024), agyDrop);
          sendJson(response, result.status, result.body);
        } else {
          const result = await machineRelay.send(await readBody(request, 2 * 1024 * 1024));
          sendJson(response, result.status, result.body);
        }
      } catch (error) {
        if (error instanceof SyntaxError || error.statusCode === 400) sendJson(response, 400, { error: 'Invalid relay request.' });
        else sendJson(response, error.statusCode === 413 ? 413 : 500, { error: 'Cannot answer the relay request.' });
      }
      return;
    }
    if (paletteRoute) {
      // Local programs can forge Host and Origin; only the ASB window holds the launcher's token.
      if (!sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use the palette route from the ASB window.' });
        return;
      }
      try {
        const value = validPalette(await readBody(request));
        if (!value) {
          sendJson(response, 400, { error: 'Invalid ASB palette.' });
          return;
        }
        const changed = await savePalette(value);
        if (changed) invalidateDashboard('asb-palette', { hard: false, dirty: false });
        sendJson(response, 200, { changed });
      } catch (error) {
        sendJson(response, error.statusCode || 500, { error: error instanceof SyntaxError ? 'Invalid ASB palette.' : 'Cannot save the ASB palette.' });
      }
      return;
    }
    if (sourcesRoute || removeSourceMatch) {
      // Local programs can forge Host and Origin; only the ASB window holds the launcher's token.
      if (actionRoute && !sourceTokenAllowed(request)) {
        sendJson(response, 403, { error: 'Use app source actions from the ASB window.' });
        return;
      }
      try {
        let savedRevision;
        if (actionRoute) {
          const body = await readBody(request);
          if (!body || typeof body !== 'object' || Array.isArray(body)
            || Object.keys(body).join(',') !== (removeSourceMatch ? '' : 'source')) {
            sendJson(response, 400, { error: 'Invalid app source action.' });
            return;
          }
          const match = request.headers['if-match'];
          if (match !== undefined && (typeof match !== 'string' || !/^"[a-f0-9]{64}"$/.test(match))) {
            sendJson(response, 400, { error: 'If-Match must contain one quoted app source revision.' });
            return;
          }
          const revision = match?.slice(1, -1);
          savedRevision = removeSourceMatch ? await removeSource(removeSourceMatch[1], revision) : await updateSource(body.source, revision);
          invalidateDashboard('asb-sources');
        }
        const dashboard = await dashboardForRequest({ force: actionRoute });
        sendJson(response, 200, { ...(actionRoute ? { changed: true, savedRevision } : {}), ...await listSources(dashboard) });
      } catch (error) {
        sendJson(response, error.statusCode || 500, { error: error instanceof SyntaxError ? 'Invalid app source action.'
          : [400, 409].includes(error.statusCode) ? error.message : 'Cannot update the ASB profiles.' });
      }
      return;
    }
    if (unreadSettingsRoute) {
      try {
        const body = await readBody(request);
        if (!body || typeof body !== 'object' || Array.isArray(body) || Object.keys(body).join(',') !== 'persistentUnread'
          || typeof body.persistentUnread !== 'boolean') {
          sendJson(response, 400, { error: 'Invalid ASB unread setting.' });
          return;
        }
        const dashboard = snapshot.cachedDashboard() || await loadSharedDashboard();
        await setUnreadSettings(body.persistentUnread, dashboard);
        invalidateDashboard('asb-unread-settings');
        sendJson(response, 200, { changed: true, persistentUnread: body.persistentUnread, dashboard });
      } catch (error) {
        sendJson(response, error.statusCode || 500, { error: 'Cannot update the ASB unread setting.' });
      }
      return;
    }
    if (localAction) {
      try {
        const action = localAction[2];
        const body = await readBody(request);
        const fields = body && typeof body === 'object' && !Array.isArray(body) ? Object.keys(body).sort().join(',') : 'invalid';
        const validMove = fields === 'direction' && ['up', 'down'].includes(body.direction)
          || fields === 'placement,targetId' && typeof body.targetId === 'string' && ['before', 'after'].includes(body.placement);
        // Discard also takes exactly {"next":true}: it arms the next task of an Idle row.
        const nextDiscard = action === 'discard-result' && fields === 'next' && body.next === true;
        // Mute also takes exactly {"durationMs":N} with an allowed N: the end is the server time plus N.
        const timedMute = action === 'mute' && fields === 'durationMs' && MUTE_DURATIONS_MS.includes(body.durationMs);
        const timedDrawer = action === 'drawer-in' && fields === 'durationMs' && DRAWER_DURATIONS_MS.includes(body.durationMs);
        let threadId = null;
        try { threadId = decodeURIComponent(localAction[1]); } catch {}
        if (threadId === null || (action === 'move-pin' && !validMove) || (action !== 'move-pin' && !exactKeys(body, []) && !nextDiscard && !timedMute && !timedDrawer)) {
          sendJson(response, 400, { error: 'Invalid ASB session action.' });
          return;
        }
        const discardAction = action === 'discard-result' || action === 'keep-result';
        const thread = await findThreadForAction(threadId, action === 'discard-result');
        if (!thread) { threadNotFound(response); return; }
        if (action === 'mark-unread') {
          await markUnreadThread(thread);
          invalidateDashboard('asb-unread', { hard: false, dirty: false });
          sendJson(response, 200, { marked: true, threadId: thread.id, thread });
        } else if (action === 'mark-read') {
          await markReadThread(thread);
          invalidateDashboard('asb-read', { hard: false, dirty: false });
          sendJson(response, 200, { changed: true, threadId: thread.id, thread });
        } else if (discardAction) {
          await discardThread(thread, action === 'discard-result', nextDiscard);
          invalidateDashboard('asb-discard', { hard: false, dirty: false });
          sendJson(response, 200, { changed: true, threadId: thread.id, thread });
        } else if (action === 'drawer-in' || action === 'drawer-out') {
          const atMs = now();
          await drawerThread(thread, action === 'drawer-in', timedDrawer ? atMs + body.durationMs : 0, atMs);
          invalidateDashboard('asb-drawer', { hard: timedDrawer, dirty: timedDrawer });
          sendJson(response, 200, { changed: true, threadId: thread.id, thread });
        } else if (action === 'mute' || action === 'unmute') {
          const atMs = now();
          await muteThread(thread, action === 'mute', timedMute ? atMs + body.durationMs : 0, atMs);
          invalidateDashboard('asb-mute');
          sendJson(response, 200, { changed: true, threadId: thread.id, thread });
        } else {
          if (body.targetId && !await findThreadForAction(body.targetId)) { threadNotFound(response); return; }
          const pinnedOrder = await pinThread(thread, action, body);
          invalidateDashboard('asb-pins');
          sendJson(response, 200, { changed: true, threadId: thread.id, pinnedOrder });
        }
      } catch (error) {
        sendJson(response, error.statusCode || 500, { error: error.statusCode === 400 && error.expose ? error.message
          : 'Cannot update this ASB session.' });
      }
      return;
    }
    if (inboxRoute) {
      response.setHeader('Cache-Control', 'no-store');
      sendJson(response, 200, await connectorInboxSummary(env, platform, now()));
      return;
    }
    if (url.pathname === '/api/events') {
      const uiClient = url.searchParams.get('ui');
      const holds = typeof uiClient === 'string' && UUID.test(uiClient);
      if (holds) {
        if (!uiStreams.size) startInboxWatch();
        uiStreams.set(uiClient, (uiStreams.get(uiClient) || 0) + 1);
        request.on('close', () => {
          const left = uiStreams.get(uiClient) - 1;
          if (left > 0) { uiStreams.set(uiClient, left); return; }
          uiStreams.delete(uiClient);
          if (!uiStreams.size) stopInboxWatch();
          // The 45 s rule applies from the end of the stream.
          const client = uiClients.get(uiClient);
          if (client) client.reportedAtMs = now();
        });
      }
      snapshot.serveEvents(request, response, holds ? { uiClient: true } : {});
      return;
    }

    if (url.pathname === '/api/dashboard') {
      try {
        const phoneVariant = Object.hasOwn(request.headers, 'x-asb-phone-device-id') ? (url.searchParams.get('archived') === '1' ? 'all' : 'active') : '';
        // Only `stale=1` takes the saved last list while the first scan has not ended. The phone gateway never asks with it.
        if (!phoneVariant && url.searchParams.get('stale') === '1') {
          const stale = await snapshot.staleList();
          if (stale) {
            const entry = listEntry(stale.text, palette, stale.text, 'stale\0');
            const headers = { etag: entry.etag, 'cache-control': 'no-store' };
            const gzip = acceptsGzip(request.headers['accept-encoding']);
            if (gzip && !entry.gzip) entry.gzip = gzipHead(`${entry.list.slice(0, -1)},`);
            const rest = JSON.stringify({ stale: true, savedAtMs: stale.savedAtMs });
            response.writeHead(200, { 'content-type': 'application/json; charset=utf-8', ...headers,
              ...(gzip ? { 'content-encoding': 'gzip', vary: 'Accept-Encoding' } : {}) });
            response.end(gzip ? gzipWithTail(entry.gzip, rest.slice(1)) : `${rest.slice(0, -1)},${entry.list.slice(1)}`);
            return;
          }
        }
        const dashboard = await loadSharedDashboard({ force: parseBooleanSearchParam(url.searchParams.get('force')) });
        // The rows can change in place between scans, and each such change moves the snapshot revision, so the snapshot makes the list
        // text again. The saved list and its tag are for one list text and one palette: a scan with the same content keeps them.
        const { generatedAtMs } = dashboard;
        // The phone gateway asks for `text=1` while the text switch is on. That reply can add request cards, question text,
        // and agy drop notes. It has its own saved list and tag. The plain reply never includes the extra text.
        const text = snapshot.listText(dashboard);
        if (savedList?.text !== text || savedList.palette !== palette) {
          savedList = listEntry(text, palette, text);
          savedTextLists.clear();
        }
        let entry = savedList;
        // A peer switch can change without a change to the public board JSON.
        if (phoneVariant && phoneRows?.deref() !== dashboard.threads) {
          phoneRows = new WeakRef(dashboard.threads);
          savedTextLists.clear();
        }
        const hideMessage = Boolean(phoneVariant && (!messageReady() || phoneDenial(request.headers, 'message')));
        if (url.searchParams.get('text') === '1') {
          // The phone UI takes request cards and canMessage from these rows, not from hello. Cache by rights, never by device.
          const hideAnswer = Boolean(phoneDenial(request.headers, 'answer'));
          const hideApprove = Boolean(phoneDenial(request.headers, 'approve'));
          const requests = (row) => phoneRequests(row, !phoneVariant).filter(({ kind }) => kind === 'approval' ? !hideApprove : !hideAnswer);
          pruneAgyNotes();
          const drops = sendTextReady() && undelivered.size ? undelivered : null;
          const key = `${+hideAnswer}${+hideApprove}${+hideMessage}${+Boolean(drops)}${phoneVariant}`;
          // The board's records are a superset of a phone's, so a change of either moves the hash.
          const questions = questionTexts(dashboard, (row) => phoneRequests(row, true));
          if (savedQuestions !== questions) {
            savedQuestions = questions;
            savedTextLists.clear();
          }
          if (questions || hideMessage || drops || phoneVariant) {
            if (!savedTextLists.has(key)) {
              savedTextLists.set(key, listEntry(text, palette, questionListText(dashboard, requests, hideMessage, drops, phoneVariant), phoneVariant ? `phone-${key}\0` : 'text=1\0'));
            }
            entry = savedTextLists.get(key);
          }
        } else if (hideMessage || phoneVariant) {
          const key = `plain-${+hideMessage}${phoneVariant}`;
          if (!savedTextLists.has(key)) {
            savedTextLists.set(key, listEntry(text, palette, questionListText(dashboard, () => [], hideMessage, null, phoneVariant, false), phoneVariant ? `phone-${key}\0` : ''));
          }
          entry = savedTextLists.get(key);
        }
        const { list, etag } = entry;
        const headers = { etag, 'cache-control': 'no-store' };
        const gzip = acceptsGzip(request.headers['accept-encoding']);
        if (request.headers['if-none-match'] === etag) {
          response.writeHead(304, headers);
          response.end();
          return;
        }
        // The list compresses once; the time goes after it as the short tail of each reply.
        if (gzip && !entry.gzip) entry.gzip = gzipHead(list.slice(0, -1));
        const rest = JSON.stringify({ generatedAtMs });
        response.writeHead(200, { 'content-type': 'application/json; charset=utf-8', ...headers,
          ...(gzip ? { 'content-encoding': 'gzip', vary: 'Accept-Encoding' } : {}) });
        if (!gzip) { response.end(rest === '{}' ? list : `${rest.slice(0, -1)},${list.slice(1)}`); return; }
        response.end(gzipWithTail(entry.gzip, rest === '{}' ? '}' : `,${rest.slice(1)}`));
      } catch (error) {
        sendJson(response, 500, {
          error: 'Failed to load dashboard data',
          detail: error instanceof Error ? error.message : String(error),
        });
      }
      return;
    }

    if (chatRoute) {
      response.setHeader('Cache-Control', 'no-store');
      let threadId = null;
      try { threadId = decodeURIComponent(chatRoute); } catch {}
      const limit = url.searchParams.getAll('limit');
      const toolsValues = url.searchParams.getAll('tools');
      const cursors = url.searchParams.getAll('before');
      const before = cursors[0];
      if (cursors.length > 1 || (before !== undefined && !validChatCursor(before))) {
        sendJson(response, badChatCursor.status, badChatCursor.body);
        return;
      }
      const tools = toolsValues.length === 1 && toolsValues[0] === '1';
      if (threadId === null || [...url.searchParams.keys()].some((name) => !['limit', 'tools', 'before'].includes(name)) || limit.length > 1
        || (limit.length && (!/^[1-9][0-9]?$/.test(limit[0]) || Number(limit[0]) > 30))
        || toolsValues.length > 1 || (toolsValues.length && toolsValues[0] !== '1')) {
        sendJson(response, 400, { error: 'Invalid query.' });
        return;
      }
      const noChat = () => sendJson(response, 404, { error: 'No chat for this session.' });
      const invalidCursor = () => sendJson(response, badChatCursor.status, badChatCursor.body);
      try {
        const thread = await findThreadForAction(threadId);
        // Gateway callers need both text switches.
        if (thread?.remote) {
          const gateway = Object.hasOwn(request.headers, 'x-asb-phone-device-id');
          if ((gateway && (!sendTextReady() || !thread[MEMBER_PHONE_CHAT])) || thread.chat !== true || !machineGroup?.fetchMember) { noChat(); return; }
          // Contract T: the member gets `tools=1` only when the phone asked and the member exports `phoneTools`.
          const memberTools = tools && machineGroup.phoneTools?.(thread.machineId) === true;
          const memberOlder = machineGroup.chatOlder?.(thread.machineId) === true;
          if (before !== undefined && !memberOlder) { invalidCursor(); return; }
          const memberThreadId = thread.id.slice(`m:${thread.machineId}:`.length);
          const query = new URLSearchParams({ threadId: memberThreadId });
          if (!gateway && thread[MEMBER_BOARD_CHAT]) query.set('board', '1');
          if (memberTools) query.set('tools', '1');
          if (memberOlder) query.set('limit', limit[0] ?? '30');
          if (before !== undefined) query.set('before', before);
          let reply;
          try { reply = await machineGroup.fetchMember(thread.machineId, `/peer/v1/chat?${query}`,
            { timeoutMs: 10_000, maxBytes: CHAT_MAX_REPLY_BYTES }); } catch { reply = null; }
          if (!gateway && reply?.status === 404) {
            if (reply.body?.error === 'Route is not available.') sendJson(response, 404, { error: reply.body.error });
            else noChat();
            return;
          }
          if (before !== undefined && reply?.status === 400) { invalidCursor(); return; }
          const value = reply?.status === 200 ? validChatReply(reply.body) : null;
          if (!value) { sendJson(response, 503, { error: 'Cannot load the chat. Retrying.' }); return; }
          const { older, ...chat } = value;
          sendJson(response, 200, memberOlder && older ? value : chat);
          return;
        }
        if (thread?.provider === 'antigravity' && !thread.remote && !thread.remoteCache && thread.chat) {
          const transcriptPath = thread[AGY_TRANSCRIPT_PATH];
          if (typeof transcriptPath !== 'string' || !transcriptPath) { if (before !== undefined) invalidCursor(); else noChat(); return; }
          const reply = await readAgyChatReply(transcriptPath, { threadId: thread.id, conversationId: String(thread.externalId || ''),
            ...(homeDir ? { homeDir } : {}), ...(limit.length ? { limit: Number(limit[0]) } : {}), ...(tools ? { tools } : {}),
            before, ifNoneMatch: request.headers['if-none-match'] ?? '' });
          if (reply.etag) response.setHeader('ETag', reply.etag);
          if (reply.status === 304) { response.writeHead(304); response.end(); return; }
          sendJson(response, reply.status, reply.body);
          return;
        }
        // Contract H3b: a local Codex chat reply has a conditional ETag (the file size and change time, no text), so a phone
        // that polls an unchanged log gets a 304 and the engine reads nothing. No reader at all gives the plain 404 below.
        if (thread?.provider === 'codex' && !thread.remote && !thread.remoteCache && thread.chat) {
          const rolloutPath = await codexRolloutPath(thread);
          if (!rolloutPath) { if (before !== undefined) invalidCursor(); else noChat(); return; }
          const reply = await readCodexChatReply(rolloutPath, { threadId: thread.id,
            ...(limit.length ? { limit: Number(limit[0]) } : {}), ...(tools ? { tools } : {}),
            before, ifNoneMatch: request.headers['if-none-match'] ?? '' });
          if (reply.etag) response.setHeader('ETag', reply.etag);
          if (reply.status === 304) { response.writeHead(304); response.end(); return; }
          sendJson(response, reply.status, reply.body);
          return;
        }
        const value = await threadChat(thread, limit.length ? Number(limit[0]) : 0, tools, before);
        if (before !== undefined && value.status === 404) invalidCursor();
        else sendJson(response, value.status, value.body);
      } catch (error) {
        if (error?.message === INVALID_CHAT_CURSOR || before !== undefined && error?.code === 'ENOENT') invalidCursor();
        else noChat();
      }
      return;
    }

    if (answerMatch) {
      response.setHeader('Cache-Control', 'no-store');
      let body;
      try { body = await readBody(request, 64 * 1024); } catch (error) {
        sendJson(response, error.statusCode === 413 ? 413 : 400, { error: 'Invalid answer.' });
        return;
      }
      let threadId = null;
      try { threadId = decodeURIComponent(answerMatch[1]); } catch {}
      try {
        const result = await answerThread(threadId, body, false, request.headers);
        sendJson(response, result.status, result.body);
      } catch { sendJson(response, 500, { error: 'Cannot save the answer.' }); }
      return;
    }

    if (filesRoute) {
      response.setHeader('Cache-Control', 'no-store');
      if (!messageReady()) { sendJson(response, 404, { error: 'Route is not available.' }); return; }
      const denied = phoneDenial(request.headers, 'message');
      if (denied) { sendJson(response, 403, { error: denied }); return; }
      let body;
      try { body = await phoneGateway.files.readBody(request); }
      catch (error) { sendJson(response, error.statusCode || 400, { error: error.message }); return; }
      try {
        const result = await phoneGateway.files.receive({ deviceId: answerDevice(request.headers).id, rawName: body.name, data: body.data });
        sendJson(response, result.status, result.body);
      } catch { sendJson(response, 500, { error: 'Cannot save the file.' }); }
      return;
    }

    if (messageRoute) {
      response.setHeader('Cache-Control', 'no-store');
      let body;
      try { body = await readBody(request, 64 * 1024); } catch (error) {
        sendJson(response, error.statusCode === 413 ? 413 : 400, { error: error.statusCode === 413 ? 'Request body too large.' : 'Invalid message.' });
        return;
      }
      let threadId = null;
      try { threadId = decodeURIComponent(messageMatch[1]); } catch {}
      try {
        const result = await messageThread(threadId, body, { headers: request.headers });
        sendJson(response, result.status, result.body);
      } catch { sendJson(response, 500, { error: 'Cannot send the message.' }); }
      return;
    }

    const openThreadMatch = url.pathname.match(/^\/api\/threads\/([^/]+)\/open$/);
    if (openThreadMatch) {
      try {
        // Optional OpenCode target and Wayland activation token. The token is
        // used for one spawn, never stored, logged, or echoed.
        let body;
        try { body = await readBody(request, 1024); } catch (error) {
          if (error.statusCode !== 400) throw error;
          body = undefined;
        }
        const hasToken = body !== null && typeof body === 'object' && !Array.isArray(body) && Object.hasOwn(body, 'activationToken');
        const activationToken = hasToken ? body.activationToken : undefined;
        if (body === undefined || body === null || typeof body !== 'object' || Array.isArray(body)
          || Object.keys(body).some((key) => key !== 'activationToken' && key !== 'via')
          || (Object.hasOwn(body, 'via') && !['cli', 'rune', 'resume'].includes(body.via))
          || (hasToken && (typeof activationToken !== 'string' || !ACTIVATION_TOKEN.test(activationToken)))) {
          sendJson(response, 400, { error: 'Invalid ASB session action.' }); return;
        }
        const thread = await findThreadForAction(decodeURIComponent(openThreadMatch[1]));
        if (!thread) { threadNotFound(response); return; }
        checkOpenTarget(thread, body.via);
        const result = await openThreadOnce(thread, activationToken, body.via);
        // A scan can replace the snapshot while the open command runs; the next read must show the acknowledgment.
        if (result.opened) {
          // One `asb-raise` event for every origin (board, top bar, phone, keyboard), limited per target (brief OR item 1).
          if (result.raise) raiseEvent(result.raise);
          invalidateDashboard('asb-open', { hard: false });
        }
        // The reply keeps no raise data; a member row sends no event (`m:` rows never reach the opener).
        sendJson(response, 200, {
          opened: result.opened, method: result.method,
          threadId: thread.id, provider: thread.provider || 'codex', appDeepLink: thread.appDeepLink,
        });
      } catch (error) {
        if (error instanceof SyntaxError && error.statusCode === 400) sendJson(response, 400, { error: 'Invalid ASB session action.' });
        else sendJson(response, 500, { error: 'Failed to open thread', detail: error instanceof Error ? error.message : String(error) });
      }
      return;
    }
  });
  // Watch only while a board is connected. The scan also covers expiry and a missing or replaced folder.
  let stopInboxWatch;
  function startInboxWatch() {
    const dir = connectorInboxDir(env, platform);
    let watcher, previous, reading = false, pending = false, stopped = false;
    async function scan() {
      if (stopped) return;
      if (reading) { pending = true; return; }
      if (!watcher) {
        try {
          watcher = watch(dir, (_event, file) => {
            if (!file || file.endsWith('.json')) scan();
          });
        } catch {
          // The first send creates the folder. Switch to it as soon as it exists.
          try {
            watcher = watch(path.dirname(dir), (_event, file) => {
              if (file && file !== path.basename(dir)) return;
              watcher.close();
              watcher = null;
              scan();
            });
          } catch { /* The timer retries if neither folder exists. */ }
        }
        watcher?.on('error', () => { watcher?.close(); watcher = null; });
      }
      reading = true;
      try {
        const current = JSON.stringify(await connectorInboxSummary(env, platform, now()));
        if (!stopped && current !== previous) snapshot.broadcastEvent('dashboard', { reason: 'connector-inbox' });
        previous = current;
      } catch {
        // Keep the last summary and retry on the next event or timer. Never log connector data.
      } finally {
        reading = false;
        if (pending) { pending = false; scan(); }
      }
    }
    const timer = setInterval(scan, 5000);
    stopInboxWatch = () => { stopped = true; clearInterval(timer); watcher?.close(); };
    scan();
  }
  snapshot.attach(server);
  const stopCodexChanges = claudeQuestions?.onCodexChange(() => invalidateDashboard('asb-agent-wait', { hard: false }));
  server.once('close', () => {
    stopInboxWatch?.();
    clearInterval(noteSweep);
    clearInterval(questionTimer);
    questionTimer = null;
    stopCodexChanges?.();
    for (const stop of agyWatchers.values()) stop();
    agyWatchers.clear();
  });
  server.boardOpen = () => { expireUiClients(); return uiClients.size > 0; };
  // The newest board plays the engine's sound (the same client choice as show-window).
  server.playBoardSound = (file) => {
    expireUiClients();
    if (!file || !uiClients.size) return false;
    snapshot.broadcastEvent('sound', { file, clientId: [...uiClients.keys()].at(-1) });
    return true;
  };
  // The machine group reads the dashboard for its export and refreshes it after a member's new rows.
  server.dashboardForRequest = dashboardForRequest;
  if (claudeQuestions) server.answerLocalThread = (threadId, body, device) => answerThread(threadId, body, true, {}, device);
  // Contract P2b: the member routes of /peer/v1/chat and /peer/v1/message. The member checks phone rights before it calls these methods.
  // Contract T: `tools` adds the tool items (`/peer/v1/chat?...&tools=1`).
  server.chatMember = async (threadId, { tools = false, limit = 0, before } = {}) => {
    const thread = await findThreadForAction(threadId);
    // The member runs its own chat reader for a LOCAL row with a reader (Desktop app or Claude Code CLI, contract H1; an OpenCode
    // row, contract H2; a Codex row, contract H3; an agy row with a checked transcript path); any other row is the peer body's 404.
    if (!thread || thread.remote || thread.remoteCache
      || !(thread.provider === 'codex' || thread.provider === 'opencode'
        || thread.provider === 'antigravity' && Boolean(thread[AGY_TRANSCRIPT_PATH])
        || thread.provider === 'pi' && Boolean(thread[PI_SESSION_FILE])
        || thread.provider === 'mcode' && Boolean(thread[MCODE_HISTORY_FILE])
        || thread.provider === 'claude-desktop-code' && thread[CLI_SESSION_IDS]?.length)) {
      return { status: 404, body: { error: 'Thread not found' } };
    }
    return threadChat(thread, limit, tools === true, before);
  };
  server.messageMember = (threadId, body, device, fileDeviceId, peerBoard) => messageThread(threadId, body,
    { device, localOnly: true, fileDeviceId, peerBoard });
  server.hasOpenPhoneRequests = () => Boolean(claudeQuestions?.openRecords().length);
  server.phoneApprovalRecentlySeen = phoneApprovalRecentlySeen;
  // The phone text switch change (`phone-text`, from the engine) drops the saved question text list, so no question text stays after it.
  server.invalidateDashboard = (reason, options) => {
    if (reason === 'phone-text') savedTextLists.clear();
    return invalidateDashboard(reason, options);
  };
  return server;
}
