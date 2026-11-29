import { createHash } from 'node:crypto';
import { createReadStream, existsSync, promises as fs, readdirSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { rememberBounded, sameFileSignature, SourceCache, statSignature } from './data-cache.mjs';
import { readClaudeAppApprovals, readLiveClaudeRegistryFolder } from './claude-registry.mjs';
import { openCommandForUrl, runOpener } from './session-opener.mjs';

export const DEFAULT_CLAUDE_PROJECTS_DIR = path.join(os.homedir(), '.claude', 'projects');
// Windows: the classic installer uses %APPDATA%\Claude; the Store (MSIX) app keeps its store in its package folder (spike S2).
export function defaultClaudeAppDir(platform = process.platform, homeDir = os.homedir(), env = process.env,
  { exists = existsSync, list = readdirSync } = {}) {
  if (platform === 'linux') return path.posix.join(env.XDG_CONFIG_HOME || path.posix.join(homeDir, '.config'), 'Claude');
  if (platform === 'win32') {
    const roaming = path.win32.join(env.APPDATA || path.win32.join(homeDir, 'AppData', 'Roaming'), 'Claude');
    if (exists(roaming)) return roaming;
    const packages = path.win32.join(env.LOCALAPPDATA || path.win32.join(homeDir, 'AppData', 'Local'), 'Packages');
    let names = [];
    try { names = list(packages).filter((name) => name.startsWith('Claude_')).sort(); } catch {}
    for (const name of names) {
      const store = path.win32.join(packages, name, 'LocalCache', 'Roaming', 'Claude');
      if (exists(store)) return store;
    }
    return roaming;
  }
  return path.posix.join(homeDir, 'Library', 'Application Support', 'Claude');
}
const DEFAULT_CLAUDE_APP_DIR = defaultClaudeAppDir();
const DEFAULT_MAX_COUNT = 80;
export const DEFAULT_MAX_JSONL_BYTES = 8 * 1024 * 1024;
const MAX_ASB_SESSION_COUNT = 5000;
export const SIGNAL_CONCURRENCY = 6;
const CLAUDE_APPEND_GUARD_BYTES = 64;
const CLAUDE_ACTIVITY_WINDOW_MS = 6 * 60 * 60 * 1000;
// A subagent log writes its end before the task notification reaches the root, so an open link stays open work for this time.
const CLAUDE_CHILD_END_GRACE_MS = 10_000;
const CLAUDE_DESKTOP_CODE_DEFAULT_TITLE = 'General coding session';
const UUID_PATTERN = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
const MAX_INCOMING_MESSAGES = 20;
const CROSS_SESSION_TAG = '<cross-session-message';
const CROSS_SESSION_OPEN_TAG = /^<cross-session-message((?:\s+[\w-]+="[^"]*")*)\s*>/;
const LOCAL_SESSION_PATTERN = /^local_[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
const BRIDGE_SENDER_PATTERN = /^bridge:(?:session|cse)_[A-Za-z0-9]{1,128}$/;
const claudeProjectIndexCacheByDir = new Map();
const claudeProjectIndexReads = new Map();
const claudeSignalReads = new Map();
const claudeJsonlSignalCache = new SourceCache(MAX_ASB_SESSION_COUNT);
const claudeMetadataCache = new SourceCache(MAX_ASB_SESSION_COUNT);
const claudeFileStatCache = new SourceCache(MAX_ASB_SESSION_COUNT * 2);
const claudeFileIndexCache = new Map();
let claudeFileIndexGeneration = 0;
let claudeSourceRoots = new Set();
const claudeCacheMetrics = {
  projectIndexHits: 0,
  projectIndexMisses: 0,
  projectIndexWrites: 0,
  jsonlSignalHits: 0,
  jsonlSignalMisses: 0,
  jsonlSignalWrites: 0,
  jsonlSignalEvictions: 0,
  jsonlSignalBytesRead: 0,
  metadataHits: 0,
  metadataMisses: 0,
  metadataBytesRead: 0,
  fileIndexHits: 0,
  fileIndexWalks: 0,
};

const CLAUDE_DESKTOP_CODE_PROVIDER = {
  id: 'claude-desktop-code',
  label: 'Claude Desktop Code',
};

function coerceNumber(value, fallback = 0) {
  const number = Number(value);
  return Number.isFinite(number) ? number : fallback;
}

export function getClaudeCacheStats() {
  return {
    projectIndex: {
      entries: claudeProjectIndexCacheByDir.size,
      hits: claudeCacheMetrics.projectIndexHits,
      misses: claudeCacheMetrics.projectIndexMisses,
      writes: claudeCacheMetrics.projectIndexWrites,
    },
    jsonlSignals: {
      entries: claudeJsonlSignalCache.size,
      limit: claudeJsonlSignalCache.limit,
      hits: claudeCacheMetrics.jsonlSignalHits,
      misses: claudeCacheMetrics.jsonlSignalMisses,
      writes: claudeCacheMetrics.jsonlSignalWrites,
      evictions: claudeCacheMetrics.jsonlSignalEvictions,
      bytesRead: claudeCacheMetrics.jsonlSignalBytesRead,
    },
    metadata: {
      entries: claudeMetadataCache.size,
      hits: claudeCacheMetrics.metadataHits,
      misses: claudeCacheMetrics.metadataMisses,
      bytesRead: claudeCacheMetrics.metadataBytesRead,
    },
    fileIndex: {
      entries: claudeFileIndexCache.size,
      hits: claudeCacheMetrics.fileIndexHits,
      walks: claudeCacheMetrics.fileIndexWalks,
    },
  };
}

function timestampToMs(value) {
  if (value === null || value === undefined || value === '') return 0;
  const number = Number(value);
  if (Number.isFinite(number)) {
    if (number <= 0) return 0;
    return number > 1_000_000_000_000 ? number : number * 1000;
  }

  const parsed = Date.parse(String(value));
  return Number.isFinite(parsed) ? parsed : 0;
}

function firstPresent(...values) {
  return values.find((value) => value !== null && value !== undefined && value !== '');
}

function compactInlineText(value = '') {
  return String(value).replace(/\s+/g, ' ').trim();
}

function truncateText(value = '', maxLength = 140) {
  const text = compactInlineText(value);
  if (text.length <= maxLength) return text;
  // Cut on code points, so an emoji is never split into a lone surrogate.
  const points = [...text];
  return points.length <= maxLength ? text : `${points.slice(0, Math.max(0, maxLength - 3)).join('')}...`;
}

// Each non-empty user text is a prompt, except the local command records that Claude Code writes itself.
function isUserPromptText(text = '') {
  return Boolean(text.trim()) && !/^\s*<(?:local-command-caveat|command-name|local-command-stdout)>/.test(text);
}

function contentText(content, { includeToolResults = false } = {}) {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';

  return content
    .map((item) => {
      if (typeof item === 'string') return item;
      if (!item || typeof item !== 'object') return '';
      if (item.type === 'tool_result' && !includeToolResults) return '';
      if (typeof item.text === 'string') return item.text;
      if (typeof item.content === 'string' && (includeToolResults || item.type !== 'tool_result')) {
        return item.content;
      }
      return '';
    })
    .filter(Boolean)
    .join('\n');
}

function isPermissionToolUse(item) {
  const name = String(item?.name || item?.tool || '');
  return /(^AskUserQuestion$|^ExitPlanMode$|permission|approval|request.*directory|request.*folder|allow_cowork_file_delete|ask.*user)/i.test(name);
}

function toolUseTitle(item) {
  const name = String(item?.name || item?.tool || '工具调用');
  if (name === 'AskUserQuestion') return '向用户提问';
  if (name.includes('request_cowork_directory')) return '请求选择文件夹';
  if (name.includes('allow_cowork_file_delete')) return '请求删除文件';
  return name.replace(/^mcp__/, '').replaceAll('__', ' / ');
}

function initialSignals() {
  return {
    sessionId: '',
    cwd: '',
    entrypoint: '',
    version: '',
    model: '',
    gitBranch: '',
    customTitle: '',
    agentName: '',
    latestUserMessageAtMs: null,
    latestAgentFinalAtMs: null,
    oldestEventAtMs: null,
    latestEventAtMs: null,
    pendingToolsById: new Map(),
    pendingToolAtMs: 0,
    lifecycle: initialClaudeLifecycle(),
  };
}

function initialClaudeLifecycle() {
  return { running: null, startedAtMs: 0, promptStartedAtMs: 0, activityAtMs: 0, eventAtMs: 0, kind: '', finalAtMs: 0,
    endedAtMs: 0, endKind: '', limitResetsAtMs: 0,
    agents: new Map(), agentTools: new Map(), wrapUps: new Map(), shells: new Map(), shellEnds: new Map(), messages: [] };
}

// The Desktop app can end a turn with this tool. Its result ends the turn; the app can write more records after it.
const WRAP_UP_TOOL = 'mcp__ccd_turn__wrap_up';

function wrapUpResultId(lifecycle, event) {
  const content = event.message?.content;
  if (event.type !== 'user' || !Array.isArray(content)) return '';
  for (const item of content) {
    const id = item?.type === 'tool_result' ? String(item.tool_use_id || item.toolUseId || '') : '';
    if (id && lifecycle.wrapUps.has(id)) return id;
  }
  return '';
}

// The lifecycle reader uses only the sender; message activity reads the body again on demand.
export function parseCrossSessionEnvelope(text, maxIndex = 199) {
  const index = text.indexOf(CROSS_SESSION_TAG);
  // A tag after other markup is quoted text, for example in a task notification.
  if (index < 0 || index > maxIndex || text.slice(0, index).includes('<')) return null;
  const tag = text.slice(index, index + 4096).match(CROSS_SESSION_OPEN_TAG);
  if (!tag) return null;
  const attributes = new Map([...tag[1].matchAll(/([\w-]+)="([^"]*)"/g)].map((match) => [match[1], match[2]]));
  const session = attributes.get('from-session') || '';
  const from = attributes.get('from') || '';
  const sender = LOCAL_SESSION_PATTERN.test(session) || UUID_PATTERN.test(session) ? session
    : LOCAL_SESSION_PATTERN.test(from) || BRIDGE_SENDER_PATTERN.test(from) ? from : '';
  const end = text.lastIndexOf('</cross-session-message>');
  return { sender, name: (attributes.get('from-name') || attributes.get('name') || '').trim().slice(0, 120),
    body: end >= index + tag[0].length ? text.slice(index + tag[0].length, end).trim() : '' };
}

function crossSessionSender(text, maxIndex) {
  const sender = parseCrossSessionEnvelope(text, maxIndex)?.sender || '';
  return sender ? flatId(sender) : '';
}

// shortcut: these patterns copy the Claude Code wording of the tool results in a subagent log, which has no toolUseResult;
// a wording change makes the format tests fail, update them together.
const BASH_START_TEXT = /^Command running in background with ID: ([A-Za-z0-9_-]{1,128})\./;
const MONITOR_START_TEXT = /^Monitor started \(task ([A-Za-z0-9_-]{1,128})(?:, expires in (?:(\d+)m)?(?: ?(\d+)s)?)?/;
const MONITOR_EXPIRED_TEXT = /<event>\[Monitor expired/;
// The Monitor tool maximum, for a start text whose expiry time does not parse.
// shortcut: a start text with no `expires in` (a persistent Monitor) gets 60 min, so it stops counting then while it can still run;
// read the persistent flag if subagent logs ever show it.
const MONITOR_MAX_MS = 60 * 60 * 1000;
// A regex capture can be a slice that keeps its whole record text (a notification with the agent result) in memory, so a kept ID is a flat copy.
const flatId = (id) => Buffer.from(id).toString();
// The chat reader's record rule: a record whose text starts with one of these makes no user turn.
const NOT_A_PROMPT = /^\s*<(?:task-notification|bash-input|bash-stdout|bash-stderr|scheduled-task|side-sessions-event|command-name|command-message|command-args|local-command-)/;
// A phone message of ASB (contract P2): a Phone or Phone-N sender whose text starts with the fixed phone line. The one test of
// the chat reader (`src/claude-chat.mjs`) and of the wrap-up ask: a phone answer is a human answer.
const PHONE_NAME = /^Phone(-[0-9]+)?$/;
const PHONE_LINE = "[Sent from the owner's phone (";
export const isPhonePeer = (name, text) => PHONE_NAME.test(String(name)) && String(text).startsWith(PHONE_LINE);
// A next-step answer from the phone (asb-server `phoneAnswerText`): its first line says which question it answers. A free phone
// message has no such line, so it answers nothing and the app keeps its box.
const PHONE_ANSWER_LINE = /^\[Sent from the owner's phone \([^\n]*\) through ASB\. It answers your question: "/;
const isPhoneAnswer = (name, text) => isPhonePeer(name, text) && PHONE_ANSWER_LINE.test(String(text));
// A user record that a peer message, a task notification, an envelope, or another non-human origin sent: its turn answers no
// question, so it keeps the open wrap-up ask. The record kinds are the chat reader's (`src/claude-chat.mjs`). A next-step
// answer from the phone is a human answer; a free phone message is not.
function isPeerStart(event, text) {
  if (event.type !== 'user') return false;
  const kind = event.origin?.kind;
  if (kind === 'peer') return !isPhoneAnswer(event.origin.name, event.origin.body);
  // Any other origin kind than human makes no user turn in the chat reader.
  if (kind !== undefined) return kind !== 'human';
  const envelope = parseCrossSessionEnvelope(text, 199);
  if (envelope && isPhoneAnswer(envelope.name, envelope.body)) return false;
  return Boolean(crossSessionSender(text, 199)) || NOT_A_PROMPT.test(text);
}
const SHELL_END_STATUSES = ['completed', 'failed', 'cancelled', 'aborted', 'stopped', 'killed'];

// The text of a tool result, when the result is text: a string, or a first text item.
function toolResultText(item) {
  if (typeof item.content === 'string') return item.content;
  return Array.isArray(item.content) && item.content[0]?.type === 'text' && typeof item.content[0].text === 'string' ? item.content[0].text : '';
}

// The background shell start or TaskStop result of a user record with no toolUseResult (a subagent log): only the ID and the
// Monitor deadline, never the command.
function textShellSignal(event, timestampMs) {
  const content = event.message?.content;
  if (event.type !== 'user' || event.toolUseResult !== undefined || !Array.isArray(content)) return null;
  for (const item of content) {
    if (item?.type !== 'tool_result') continue;
    const text = toolResultText(item);
    const bash = text.match(BASH_START_TEXT);
    if (bash) return { startId: flatId(bash[1]), deadlineMs: 0 };
    const monitor = text.match(MONITOR_START_TEXT);
    if (monitor) {
      const ms = monitor[2] || monitor[3] ? (Number(monitor[2] || 0) * 60 + Number(monitor[3] || 0)) * 1000 : MONITOR_MAX_MS;
      return { startId: flatId(monitor[1]), deadlineMs: timestampMs + ms };
    }
    if (text.startsWith('{') && text.includes('Successfully stopped task')) {
      let stop = null;
      try { stop = JSON.parse(text); } catch {}
      if (stop?.task_type === 'local_bash' && typeof stop.task_id === 'string' && typeof stop.message === 'string'
        && stop.message.startsWith('Successfully stopped task')) return { stopId: flatId(stop.task_id) };
    }
  }
  return null;
}

function applyClaudeLifecycle(lifecycle, event, timestampMs) {
  if (!timestampMs) return;
  const content = event.message?.content;
  const text = contentText(content).trim();
  const result = event.toolUseResult;
  // A background shell: a Bash result with a background task ID (also a command that the user or a message moved to the
  // background), or a Monitor result. Only its ID and start time are kept, never the command.
  const textShell = textShellSignal(event, timestampMs);
  const shellId = event.type === 'user' && result && typeof result === 'object' ? typeof result.backgroundTaskId === 'string'
    ? result.backgroundTaskId : typeof result.taskId === 'string' && typeof result.persistent === 'boolean'
      && Number.isFinite(result.timeoutMs) ? result.taskId : '' : textShell?.startId || '';
  if (/^[A-Za-z0-9_-]{1,128}$/.test(shellId)) {
    rememberBounded(lifecycle.shells, shellId, { startedAtMs: timestampMs, deadlineMs: textShell?.deadlineMs || 0 }, MAX_ASB_SESSION_COUNT);
  }
  const launched = event.type === 'user' && result?.isAsync === true && result.status === 'async_launched'
    && /^[A-Za-z0-9_-]+$/.test(String(result.agentId || ''));
  // A message to an ended subagent starts it again in the background, with the same ID and transcript.
  const resumed = event.type === 'user' && result?.success === true && typeof result.resumedAgentId === 'string'
    && /^[A-Za-z0-9_-]+$/.test(result.resumedAgentId);
  // A background workflow has no agent ID. Its notification has the task ID, and its logs are in the folder of the run ID.
  const workflow = !launched && !resumed && event.type === 'user' && result?.status === 'async_launched'
    && [result.taskId, result.runId].every((id) => typeof id === 'string' && /^[A-Za-z0-9_-]+$/.test(id));
  if (launched || resumed || workflow) {
    const toolId = Array.isArray(content) ? content.find((item) => item?.type === 'tool_result')?.tool_use_id : '';
    const tool = lifecycle.agentTools.get(toolId);
    const agentId = workflow ? result.taskId : resumed ? result.resumedAgentId : result.agentId;
    // A resume keeps the stop time of the agent: the shells of the stopped run stay ended.
    if (workflow ? tool?.workflow : tool || resumed) rememberBounded(lifecycle.agents, agentId, {
      launchedAtMs: timestampMs, startedAtMs: tool?.startedAtMs || timestampMs,
      requestStartedAtMs: tool ? tool.requestStartedAtMs : lifecycle.startedAtMs, endedAtMs: 0, kind: '',
      stoppedAtMs: lifecycle.agents.get(agentId)?.stoppedAtMs || 0,
      ...(workflow ? { runId: result.runId } : {}),
    }, MAX_ASB_SESSION_COUNT);
  }
  // A TaskStop result ends a background agent or workflow at once: a stopped workflow gets no task notification.
  if (event.type === 'user' && ['local_agent', 'local_workflow'].includes(result?.task_type) && typeof result.task_id === 'string'
    && typeof result.message === 'string' && result.message.startsWith('Successfully stopped task')) {
    const agent = lifecycle.agents.get(result.task_id);
    if (agent && !agent.endedAtMs && timestampMs >= agent.launchedAtMs) {
      agent.endedAtMs = timestampMs;
      agent.kind = 'cancelled';
    }
    // A TaskStop of an agent or workflow also kills its background shells, with no end record, also when it already ended.
    // shortcut: the workflow case rests on one real case (a run Bash open at a workflow stop, no end record after it), no
    // experiment; read the run logs for end records after a stop if a stopped run shell is seen to run on.
    if (agent && timestampMs >= agent.launchedAtMs) agent.stoppedAtMs = timestampMs;
  }
  const stoppedShellId = event.type === 'user' && result?.task_type === 'local_bash' && typeof result.task_id === 'string'
    && typeof result.message === 'string' && result.message.startsWith('Successfully stopped task') ? result.task_id : textShell?.stopId;
  if (stoppedShellId && /^[A-Za-z0-9_-]{1,128}$/.test(stoppedShellId)) {
    if (timestampMs >= lifecycle.shells.get(stoppedShellId)?.startedAtMs) lifecycle.shells.delete(stoppedShellId);
    // The root can stop a shell that a subagent started: readClaudeRootSignals ends it in the child too.
    rememberBounded(lifecycle.shellEnds, stoppedShellId, timestampMs, MAX_ASB_SESSION_COUNT);
  }
  // A shell of an ended subagent can end with only this queue record in the root log. It is never a prompt, so only its ID
  // and time are kept, for readClaudeRootSignals; the text is read only when it starts with the tag (it can be a typed message).
  const queued = event.type === 'queue-operation' && event.operation === 'enqueue' && typeof event.content === 'string'
    ? event.content.trim() : '';
  if (queued.startsWith('<task-notification>')) {
    const shellId = queued.match(/<task-id>([A-Za-z0-9_-]{1,128})<\/task-id>/)?.[1];
    const status = queued.match(/<status>([^<]+)<\/status>/)?.[1];
    // An agent end is not a shell end; it would only fill the bound.
    // shortcut: the map keeps the newest 5000 ended IDs of a chat; after 5000 newer ends, an evicted end lets a child shell count
    // again until a restart. Keep the ends per child if a chat ever ends that many tasks.
    if (shellId && !lifecycle.agents.has(shellId) && (SHELL_END_STATUSES.includes(status) || MONITOR_EXPIRED_TEXT.test(queued))) {
      rememberBounded(lifecycle.shellEnds, flatId(shellId), timestampMs, MAX_ASB_SESSION_COUNT);
    }
  }
  // A busy chat gets the notification as a queued attachment. Its timestamp is the end of the task, not the delivery.
  const notice = event.type === 'user' ? text : event.type === 'attachment' && event.attachment?.type === 'queued_command'
    && typeof event.attachment.prompt === 'string' ? event.attachment.prompt.trim() : '';
  // A subagent log gets a notification with a prefix before the tag. Only the origin marks it as one: a quoted notification,
  // for example in a message from another session, ends nothing. Only shells read this form, so status and sounds do not change.
  const tagAt = event.type === 'user' && event.origin?.kind === 'task-notification' ? notice.indexOf('<task-notification>') : -1;
  const shellNotice = notice.startsWith('<task-notification>') ? notice : tagAt > 0 ? notice.slice(tagAt) : '';
  if (shellNotice) {
    const shellId = shellNotice.match(/<task-id>([^<]+)<\/task-id>/)?.[1];
    const status = shellNotice.match(/<status>([^<]+)<\/status>/)?.[1];
    // A Monitor also sends notifications with no status while it runs; only an end status or its expiry ends a shell.
    if (timestampMs >= lifecycle.shells.get(shellId)?.startedAtMs
      && (SHELL_END_STATUSES.includes(status) || MONITOR_EXPIRED_TEXT.test(shellNotice))) lifecycle.shells.delete(shellId);
  }
  if (notice.startsWith('<task-notification>')) {
    const agentId = notice.match(/<task-id>([^<]+)<\/task-id>/)?.[1];
    const status = notice.match(/<status>([^<]+)<\/status>/)?.[1];
    const agent = lifecycle.agents.get(agentId);
    if (agent && timestampMs >= agent.launchedAtMs && SHELL_END_STATUSES.includes(status)) {
      agent.endedAtMs = timestampMs;
      agent.kind = status === 'completed' ? 'task_complete' : status === 'failed' ? 'failed' : 'cancelled';
    }
    // A delivered notification is a prompt: the app runs the model on it. A stopped or killed task usually gets no reply,
    // and a queued attachment or a transcript-only copy arrives while the chat runs.
    if (event.type !== 'user' || event.queueTranscriptOnly === true || ['stopped', 'killed'].includes(status)) return;
  }
  // Each incoming message has one delivery record: a meta user record, or a queued prompt of a busy chat.
  const sender = event.type === 'user' ? event.isMeta === true ? crossSessionSender(text, 199) : ''
    : notice ? crossSessionSender(notice, 0) : '';
  if (sender) {
    lifecycle.messages.push({ from: sender, atMs: timestampMs });
    if (lifecycle.messages.length > MAX_INCOMING_MESSAGES) lifecycle.messages.shift();
  }
  if (timestampMs < lifecycle.eventAtMs) return;
  const kind = event.type === 'system' ? event.subtype : event.type;
  const stopReason = String(firstPresent(event.message?.stop_reason, event.message?.stopReason,
    event.stop_reason, event.stopReason) || '').toLowerCase();
  const interrupted = event.type === 'user' && /^\[Request interrupted by user(?: for tool use)?\]$/.test(text);
  const cancelled = interrupted || ['turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled', 'aborted', 'interrupted'].includes(kind)
    || (event.type === 'result' && ['interrupted', 'cancelled', 'aborted'].includes(event.terminal_reason));
  const failed = event.type === 'result' && event.is_error;
  // Only the usage-limit error record with a reset time gives a limited state. Model limits and the old text form have no quotaLimits.
  if (event.type === 'assistant') {
    lifecycle.limitResetsAtMs = event.isApiErrorMessage === true && event.error === 'rate_limit'
      && Number.isFinite(event.quotaLimits?.resetsAt) ? event.quotaLimits.resetsAt * 1000 : 0;
  }
  // The app runs a tool call also after a stop reason such as refusal, so a record with a tool call is not the end of a turn.
  const completed = event.type === 'result' || kind === 'stop_hook_summary' || kind === 'task_complete'
    || Boolean(wrapUpResultId(lifecycle, event))
    || (event.type === 'assistant' && ['end_turn', 'stop_sequence', 'max_tokens', 'refusal'].includes(stopReason)
      && !(Array.isArray(content) && content.some((item) => item?.type === 'tool_use')));
  if (cancelled || failed || completed) {
    lifecycle.running = false;
    lifecycle.eventAtMs = timestampMs;
    lifecycle.kind = cancelled ? 'cancelled' : failed ? 'failed' : 'task_complete';
    lifecycle.endedAtMs = timestampMs;
    lifecycle.endKind = lifecycle.kind;
    lifecycle.finalAtMs = cancelled || failed ? 0 : timestampMs;
    return;
  }
  // A message that starts an ended subagent again is a meta record in the transcript of that subagent.
  // The summary of a context compaction is not a prompt: the task and its start time continue.
  // A message from another session is a meta record; it starts a task only in an idle chat. A prompt can have only images.
  const humanStart = event.type === 'user' && !event.isCompactSummary
    && (!event.isMeta || ((sender || event.isSidechain === true) && lifecycle.running !== true))
    && (isUserPromptText(text) || (!text && Array.isArray(content) && content.some((item) => item?.type === 'image')
      && !content.some((item) => item?.type === 'tool_result')));
  const activeAssistant = event.type === 'assistant' && (stopReason === 'tool_use'
    || (Array.isArray(content) && content.some((item) => ['thinking', 'tool_use'].includes(item?.type))));
  if (humanStart || kind === 'task_started' || activeAssistant) {
    if (humanStart || lifecycle.running !== true) {
      lifecycle.startedAtMs = timestampMs;
      // The reply to a task notification continues the task of the prompt, so it keeps a Discard of that task.
      if (!(humanStart && notice.startsWith('<task-notification>'))) lifecycle.promptStartedAtMs = timestampMs;
    }
    if (humanStart || kind === 'task_started') lifecycle.limitResetsAtMs = 0;
    lifecycle.running = true;
    lifecycle.kind = 'task_started';
    lifecycle.eventAtMs = timestampMs;
  }
  if (lifecycle.running === true && ['user', 'assistant'].includes(event.type)) lifecycle.activityAtMs = timestampMs;
  if (kind === 'task_started') lifecycle.activityAtMs = timestampMs;
  if (event.type === 'assistant' && Array.isArray(content)) {
    for (const tool of content) {
      if (tool?.type === 'tool_use' && ['Agent', 'Task', 'SendMessage', 'Workflow'].includes(tool.name) && tool.id) {
        rememberBounded(lifecycle.agentTools, tool.id, { startedAtMs: timestampMs,
          requestStartedAtMs: lifecycle.startedAtMs, workflow: tool.name === 'Workflow' }, MAX_ASB_SESSION_COUNT);
      }
      // Only keep whether the wrap-up asks the user something, never the text.
      if (tool?.type === 'tool_use' && tool.name === WRAP_UP_TOOL && tool.id) {
        // Only a flag: 2 = an ask with `blocked: true`, 1 = an ask, 0 = no ask. It goes into the saved lifecycle as the old
        // ask flag did, so a restored read keeps its `blocked` value.
        const asks = typeof tool.input?.ask === 'string' && tool.input.ask.trim() !== '';
        rememberBounded(lifecycle.wrapUps, String(tool.id), asks ? tool.input.blocked === true ? 2 : 1 : 0, MAX_ASB_SESSION_COUNT);
        // The ask text of the phone answer, in memory only, only while the phone text switch is on.
        if (keepQuestionText) {
          const text = wrapUpText(tool.input);
          if (text) rememberBounded(wrapUpTexts, flatId(String(tool.id)), text, MAX_ASB_SESSION_COUNT);
          else wrapUpTexts.delete(flatId(String(tool.id)));
        }
      }
    }
  }
}

// Only a turn record is activity. When a chat opens or resumes, the app and Claude Code also write attachments, queue records,
// and links with a timestamp and no turn, so these must not move the time of a row.
const CLAUDE_ACTIVITY_TYPES = new Set(['user', 'assistant', 'result']);

function rememberTimestamp(signals, timestampMs, activity) {
  if (!timestampMs) return;
  signals.oldestEventAtMs = signals.oldestEventAtMs
    ? Math.min(signals.oldestEventAtMs, timestampMs)
    : timestampMs;
  if (activity) signals.latestEventAtMs = Math.max(signals.latestEventAtMs || 0, timestampMs);
}

function handleUserEvent(signals, event, timestampMs) {
  if (event.isMeta) return;

  const content = event.message?.content;
  if (Array.isArray(content)) {
    for (const item of content) {
      const toolUseId = item?.tool_use_id || item?.toolUseId;
      if (item?.type === 'tool_result' && toolUseId) {
        signals.pendingToolsById.delete(String(toolUseId));
      }
    }
  }

  if (isUserPromptText(contentText(content))) {
    signals.latestUserMessageAtMs = timestampMs || signals.latestUserMessageAtMs;
  }
}

function handleAssistantEvent(signals, event, timestampMs) {
  const message = event.message || {};
  const stopReason = String(firstPresent(
    message.stop_reason,
    message.stopReason,
    event.stop_reason,
    event.stopReason,
  ) || '').toLowerCase();

  if (message.model) signals.model = String(message.model);

  if (Array.isArray(message.content)) {
    for (const item of message.content) {
      if (item?.type !== 'tool_use' || !item.id || !isPermissionToolUse(item)) continue;
      rememberPendingTool(signals, String(item.id), item, timestampMs);
    }
  }

  if (['end_turn', 'stop_sequence', 'max_tokens', 'refusal'].includes(stopReason)) {
    rememberAgentCompletion(signals, timestampMs);
  }
}

// Only while the phone text switch is on (useClaudeQuestionText): the first question of a pending AskUserQuestion, in memory only.
let keepQuestionText = false;
let questionTextGeneration = 0;
const MAX_QUESTION_CHARS = 300;

// The first question, trimmed, at most 300 characters (cut at a word, with `...`), as a flat copy: a JSON.parse value can be a slice
// of its whole record line. Nothing else from the tool input is kept.
function pendingQuestionText(item) {
  const input = item?.input;
  const value = Array.isArray(input?.questions) ? input.questions[0]?.question : input?.question;
  if (typeof value !== 'string') return '';
  let text = value.trim();
  const points = [...text];
  if (points.length > MAX_QUESTION_CHARS) {
    text = points.slice(0, MAX_QUESTION_CHARS - 3).join('');
    // The last whole word: drop a cut word, unless the cut is at a word end.
    const space = /\s/.test(points[MAX_QUESTION_CHARS - 3]) ? text.length : text.search(/\s\S*$/);
    text = `${(space > 0 ? text.slice(0, space) : text).trimEnd()}...`;
  }
  return text ? flatId(text) : '';
}

// The wrap-up text for the phone: the ask cut to 2000 code points, the reply labels of `actions` items with no `action`, and the
// app action labels of items with an `action`. Same limits as a question: labels 1 to 200 code points after trim, unique, at most 8.
// Nothing else of the input is kept.
const WRAP_UP_ASK_CHARS = 2000;
const WRAP_UP_LABELS = 8;
const wrapUpLabel = (value) => typeof value === 'string' && value.trim() !== '' && Array.from(value.trim()).length <= 200
  ? flatId(value.trim()) : '';
function wrapUpText(input) {
  const ask = typeof input?.ask === 'string' ? [...input.ask.trim()].slice(0, WRAP_UP_ASK_CHARS).join('') : '';
  const actions = Array.isArray(input?.actions) ? input.actions : [];
  const pick = (withAction) => actions.filter((item) => item && typeof item === 'object' && (item.action !== undefined) === withAction)
    .map((item) => wrapUpLabel(item.label)).filter(Boolean).filter((label, index, list) => list.indexOf(label) === index).slice(0, WRAP_UP_LABELS);
  return ask ? { ask, replies: pick(false), appActions: pick(true) } : null;
}

// The open next-step question of a Claude Desktop Code thread, or null: `{ requestId, kind, questions, appActions, ask }`, with the
// ask text in memory only (only while the phone text switch is on). The latest pending `wrap-up:<id>` is the open question.
export function nextStepQuestion(thread) {
  const tool = (thread?.pendingTools || []).find((item) => item.tool === 'AskUserQuestion' && String(item.id).startsWith('wrap-up:'));
  // The ask text is in this module's memory only, never in the signals: the pending tool stays textless.
  const text = tool && wrapUpTexts.get(flatId(String(tool.id).slice('wrap-up:'.length)));
  if (!text) return null;
  const requestId = createHash('sha256').update(`next-step\0${thread.cliSessionId}\0${String(tool.id).slice('wrap-up:'.length)}`).digest('hex').slice(0, 32);
  return { requestId, kind: 'next-step', appActions: text.appActions, ask: text.ask,
    questions: [{ question: text.ask, header: '', options: text.replies.map((label) => ({ label, description: '' })), multiSelect: false, allowOther: true }] };
}

// The phone text switch. A change drops the cached reads of transcripts with a pending AskUserQuestion, so the next read keeps
// the question text (on) or no text (off). Returns true when the value changed.
export function useClaudeQuestionText(on) {
  if (keepQuestionText === (on === true)) return false;
  keepQuestionText = on === true;
  questionTextGeneration += 1;
  // A wrap-up question is a pending AskUserQuestion too, so this drops its read with the others.
  const asks = (tools) => [...(tools || [])].some((tool) => tool.tool === 'AskUserQuestion');
  for (const [key, cached] of [...claudeJsonlSignalCache]) {
    if (asks(cached.state?.pendingToolsById?.values()) || asks(cached.signals?.pendingTools)) claudeJsonlSignalCache.delete(key);
  }
  // The wrap-up texts belong to one value of the switch: a change drops them, and a read after a change makes them again.
  wrapUpTexts.clear();
  return true;
}

function rememberPendingTool(signals, id, item, timestampMs) {
  const question = keepQuestionText && item.name === 'AskUserQuestion' ? pendingQuestionText(item) : '';
  signals.pendingToolsById.set(id, {
    id,
    tool: String(item.name || 'tool'),
    title: toolUseTitle(item),
    status: 'pending',
    kind: 'permission',
    signalAtMs: timestampMs,
    ...(question ? { question } : {}),
  });
  // Retain the newest 5000 permission signals, so an append-only stream cannot grow this map without limit.
  if (signals.pendingToolsById.size > MAX_ASB_SESSION_COUNT) {
    const oldest = [...signals.pendingToolsById.values()].reduce((a, b) => a.signalAtMs <= b.signalAtMs ? a : b);
    signals.pendingToolsById.delete(oldest.id);
  }
  signals.pendingToolAtMs = Math.max(signals.pendingToolAtMs, timestampMs);
}

function rememberAgentCompletion(signals, timestampMs) {
  signals.latestAgentFinalAtMs = timestampMs || signals.latestAgentFinalAtMs;
}

function handleResultEvent(signals, event, timestampMs) {
  signals.pendingToolsById.clear();
  signals.pendingToolAtMs = 0;

  if (!event.is_error && event.terminal_reason !== 'interrupted') {
    rememberAgentCompletion(signals, timestampMs);
  }
}

// The ask text, replies, and app actions of each wrap-up, by tool_use ID. Memory only (never a saved record), only while the
// phone text switch is on; the pending key of the wrap-up goes with it.
const wrapUpTexts = new Map();

function applyClaudeSignalLine(signals, line, lifecycleOnly = false) {
  let event;
  try {
    event = JSON.parse(line);
  } catch {
    return;
  }
  if (!event || typeof event !== 'object') return;
  if (lifecycleOnly) {
    applyClaudeLifecycle(signals.lifecycle, event, timestampToMs(event.timestamp || event._audit_timestamp));
    return;
  }
  const timestampMs = timestampToMs(event.timestamp || event._audit_timestamp);
  rememberTimestamp(signals, timestampMs, CLAUDE_ACTIVITY_TYPES.has(event.type));
  applyClaudeLifecycle(signals.lifecycle, event, timestampMs);
  if (signals.lifecycle.eventAtMs === timestampMs && ['cancelled', 'failed'].includes(signals.lifecycle.kind)) {
    signals.pendingToolsById.clear();
    signals.pendingToolAtMs = 0;
  }
  const lifecycle = signals.lifecycle;
  // A newer wrap-up replaces the next-step box: it clears the older ask, and a wrap-up with no ask replaces it with nothing.
  if (event.type === 'assistant' && Array.isArray(event.message?.content)
    && event.message.content.some((item) => item?.type === 'tool_use' && item.name === WRAP_UP_TOOL && item.id)) {
    for (const id of signals.pendingToolsById.keys()) if (id.startsWith('wrap-up:')) {
      signals.pendingToolsById.delete(id);
      wrapUpTexts.delete(id.slice('wrap-up:'.length));
    }
  }
  // A human prompt ends the wait: the pending wrap-ups and their texts go with it. A peer message or a task notification
  // starts a turn without an answer, so the app keeps its next-step box, and the ask stays.
  if (event.type === 'user' && lifecycle.eventAtMs === timestampMs && lifecycle.kind === 'task_started'
    && !isPeerStart(event, contentText(event.message?.content).trim())) {
    for (const id of signals.pendingToolsById.keys()) if (id.startsWith('wrap-up:')) {
      signals.pendingToolsById.delete(id);
      wrapUpTexts.delete(id.slice('wrap-up:'.length));
    }
  }
  // A wrap-up with a question ends the turn, and the chat waits for the answer like a pending AskUserQuestion.
  // The key has a prefix, so no tool result deletes it: only the next turn, a cancel, a failure, or a result does.
  const wrapUpId = lifecycle.eventAtMs === timestampMs && lifecycle.kind === 'task_complete' ? wrapUpResultId(lifecycle, event) : '';
  if (wrapUpId && lifecycle.wrapUps.get(wrapUpId)) {
    rememberPendingTool(signals, `wrap-up:${wrapUpId}`, { name: 'AskUserQuestion' }, timestampMs);
  }

  signals.sessionId ||= String(event.sessionId || event.session_id || '');
  signals.cwd ||= String(event.cwd || '');
  signals.entrypoint ||= String(event.entrypoint || event.client_platform || '');
  signals.version ||= String(event.version || event.claude_code_version || '');
  signals.gitBranch ||= String(event.gitBranch || event.git_branch || '');

  // Title records: only these two fields are read; the last one wins.
  if (event.type === 'custom-title' && typeof event.customTitle === 'string') signals.customTitle = event.customTitle;
  if (event.type === 'agent-name' && typeof event.agentName === 'string') signals.agentName = event.agentName;

  if (event.type === 'user') {
    handleUserEvent(signals, event, timestampMs);
    return;
  }

  if (event.type === 'assistant') {
    handleAssistantEvent(signals, event, timestampMs);
    return;
  }

  if (event.type === 'result') {
    handleResultEvent(signals, event, timestampMs);
    return;
  }

  if (event.type === 'system' && event.subtype === 'stop_hook_summary') {
    rememberAgentCompletion(signals, timestampMs);
    return;
  }

  if (event.type === 'system' && event.subtype === 'init') {
    signals.cwd ||= String(event.cwd || '');
    signals.model ||= String(event.model || '');
    signals.version ||= String(event.claude_code_version || '');
  }
}

function finishClaudeSignals(signals) {
  const pendingTools = [...signals.pendingToolsById.values()]
    .sort((a, b) => coerceNumber(b.signalAtMs) - coerceNumber(a.signalAtMs));
  const pendingToolAtMs = pendingTools
    .reduce((latest, tool) => Math.max(latest, coerceNumber(tool.signalAtMs)), 0);
  return {
    ...signals,
    pendingToolsById: undefined,
    pendingToolAtMs,
    pendingTools,
    pendingToolCount: pendingTools.length,
  };
}

export function parseClaudeJsonlSignals(jsonlText = '') {
  const signals = initialSignals();
  for (const line of String(jsonlText).split('\n')) applyClaudeSignalLine(signals, line);
  return finishClaudeSignals(signals);
}

export async function readTailText(filePath, maxBytes = DEFAULT_MAX_JSONL_BYTES, fileStat = null) {
  const handle = await fs.open(filePath, 'r');
  try {
    const stat = fileStat || await handle.stat();
    const start = Math.max(0, stat.size - maxBytes);
    const length = stat.size - start;
    if (length <= 0) return { text: '', offset: 0, guard: Buffer.alloc(0) };

    const buffer = Buffer.allocUnsafe(length);
    const { bytesRead } = await handle.read(buffer, 0, length, start);
    claudeCacheMetrics.jsonlSignalBytesRead += bytesRead;
    const bytes = buffer.subarray(0, bytesRead);
    let text = bytes.toString('utf8');
    if (start > 0) {
      const firstNewline = text.indexOf('\n');
      if (firstNewline >= 0) text = text.slice(firstNewline + 1);
    }
    return { text, offset: start + bytes.lastIndexOf(10) + 1,
      guard: Buffer.from(bytes.subarray(-CLAUDE_APPEND_GUARD_BYTES)) };
  } finally {
    await handle.close();
  }
}

// The cached value has only the fields of `CLAUDE_SESSION_FIELDS`.
export async function readClaudeSessionFile(filePath, fileStat = null, cacheScope = '') {
  const signature = statSignature(fileStat || await fs.stat(filePath));
  const cached = claudeMetadataCache.get(filePath, cacheScope);
  if (cached && sameFileSignature(cached.signature, signature)) {
    claudeCacheMetrics.metadataHits += 1;
    return cached.value;
  }
  claudeCacheMetrics.metadataMisses += 1;
  const text = await fs.readFile(filePath, 'utf8');
  claudeCacheMetrics.metadataBytesRead += Buffer.byteLength(text);
  const value = pickClaudeSession(JSON.parse(text));
  claudeMetadataCache.remember(filePath, { signature, value }, cacheScope);
  return value;
}

export async function claudeFileStat(filePath, { fileScan = null, cacheScope = '' } = {}) {
  const cached = claudeFileStatCache.get(filePath, cacheScope);
  if (cached && fileScan?.canReuse(filePath)) {
    fileScan.statusFiles?.set(filePath, cached);
    return cached;
  }
  try {
    const stat = await fs.stat(filePath);
    claudeFileStatCache.remember(filePath, stat, cacheScope);
    fileScan?.statusFiles?.set(filePath, stat);
    return stat;
  } catch (error) {
    claudeFileStatCache.delete(filePath);
    throw error;
  }
}

async function walkFiles(root, predicate, output = [], onReadError = null, directories = null, options = {}) {
  let entries = [];
  try {
    if (directories) directories.set(root, statSignature(await fs.stat(root)));
    entries = await fs.readdir(root, { withFileTypes: true });
  } catch (error) {
    onReadError?.(error);
    return output;
  }

  await Promise.all(entries.map(async (entry) => {
    const filePath = path.join(root, entry.name);
    if (entry.isDirectory()) {
      await walkFiles(filePath, predicate, output, onReadError, directories, options);
      return;
    }

    if (entry.isFile() && predicate(filePath, entry.name)) {
      try {
        const stat = await claudeFileStat(filePath, options);
        output.push({ filePath, stat });
      } catch (error) {
        onReadError?.(error);
        // Ignore files that disappear during a scan.
      }
    }
  }));

  return output;
}

async function indexedFiles(root, predicate, { onReadError = null, refreshStats = true, fileScan = null, cacheScope = '' } = {}) {
  const generation = claudeFileIndexGeneration;
  const cached = claudeFileIndexCache.get(root);
  if (cached) {
    const unchanged = await Promise.all([...cached.directories].map(async ([directory, signature]) => {
      if (fileScan?.canReuse(directory)) return true;
      try { return sameFileSignature(signature, statSignature(await fs.stat(directory))); }
      catch { return false; }
    }));
    if (unchanged.every(Boolean)) {
      claudeCacheMetrics.fileIndexHits += 1;
      if (!refreshStats) return cached.files;
      const files = await Promise.all(cached.files.map(async (entry) => {
        try { return { filePath: entry.filePath, stat: await claudeFileStat(entry.filePath, { fileScan, cacheScope }) }; }
        catch (error) { onReadError?.(error); return null; }
      }));
      return files.filter(Boolean);
    }
  }
  claudeCacheMetrics.fileIndexWalks += 1;
  const directories = new Map();
  let errors = 0;
  const files = await walkFiles(root, predicate, [], (error) => { errors += 1; onReadError?.(error); }, directories, { fileScan, cacheScope });
  if (generation === claudeFileIndexGeneration) {
    if (!errors) rememberBounded(claudeFileIndexCache, root, { files, directories }, 32);
    else claudeFileIndexCache.delete(root);
  }
  return files;
}

export function invalidateClaudeData({ filePath = '', index = false } = {}) {
  for (const key of claudeFileStatCache.keys()) {
    if (!filePath || key === filePath || key.startsWith(`${filePath}${path.sep}`)) claudeFileStatCache.delete(key);
  }
  if (!filePath || index) claudeFileIndexGeneration += 1;
  for (const [key, cached] of claudeJsonlSignalCache) {
    if (filePath && (key.startsWith(`${filePath}\0`) || key.startsWith(`${filePath}${path.sep}`))) cached.invalidated = true;
  }
  if (!filePath) {
    claudeMetadataCache.clear();
    claudeFileIndexCache.clear();
    claudeProjectIndexCacheByDir.clear();
    claudeProjectIndexReads.clear();
    return;
  }
  claudeMetadataCache.delete(filePath);
  if (index) for (const root of claudeProjectIndexReads.keys()) {
    if (filePath === root || filePath.startsWith(`${root}${path.sep}`)) claudeProjectIndexReads.delete(root);
  }
  for (const [root, cached] of claudeFileIndexCache) {
    if ((filePath === root || filePath.startsWith(`${root}${path.sep}`))
      && (index || !cached.files.some((entry) => entry.filePath === filePath))) {
      claudeFileIndexGeneration += 1;
      claudeFileIndexCache.delete(root);
      claudeProjectIndexReads.delete(root);
    }
  }
}

export function retainClaudeDataSources(sources) {
  for (const cache of [claudeJsonlSignalCache, claudeMetadataCache, claudeFileStatCache]) cache.retainScopes(sources.map((source) => source.cacheScope));
  const roots = new Set(sources.flatMap((source) => [path.join(source.appDir, 'claude-code-sessions'), source.projectsDir]));
  for (const root of claudeSourceRoots) {
    if (roots.has(root)) continue;
    claudeFileIndexGeneration += 1;
    claudeFileIndexCache.delete(root);
    claudeProjectIndexCacheByDir.delete(root);
    claudeProjectIndexReads.delete(root);
  }
  claudeSourceRoots = roots;
}

export async function mapWithConcurrency(items, concurrency, mapper) {
  const results = new Array(items.length);
  let nextIndex = 0;
  await Promise.all(Array.from({ length: Math.min(items.length, Math.max(1, Number.parseInt(concurrency, 10) || 1)) }, async () => {
    while (nextIndex < items.length) {
      const index = nextIndex++;
      results[index] = await mapper(items[index], index);
    }
  }));
  return results;
}

async function recentFiles(root, predicate, maxCount = DEFAULT_MAX_COUNT, onReadError = null, options = {}) {
  return (await indexedFiles(root, predicate, { ...options, onReadError }))
    .sort((a, b) => b.stat.mtimeMs - a.stat.mtimeMs)
    .slice(0, maxCount);
}

export function claudeDesktopCodeDeepLink(cliSessionId, localSessionId = '') {
  if (/^local_[0-9a-f-]{36}$/i.test(localSessionId) && UUID_PATTERN.test(localSessionId.slice(6))) {
    return `claude://code/continue?session=${encodeURIComponent(localSessionId)}`;
  }
  const sessionId = String(cliSessionId || '');
  if (!UUID_PATTERN.test(sessionId)) return '';
  return `claude://resume?session=${encodeURIComponent(sessionId)}`;
}

// The fields of a Desktop session file that ASB reads: `deriveClaudeDesktopCodeTitle`, `normalizeClaudeDesktopCodeSession`, and the
// transcript lookup of `loadClaudeDesktopCodeThreads`. The metadata cache keeps only these fields (a file has about 90 KB of others).
// Nested `metadata` and `spawnedFrom` keep only their listed fields.
// A reader of a new field must add its name here: the test of this list reads the fields of the readers.
export const CLAUDE_SESSION_FIELDS = ['sessionId', 'id', 'cliSessionId', 'originCwd', 'cwd', 'lastActivityAt', 'createdAt', 'title',
  'name', 'displayName', 'conversationTitle', 'model', 'effort', 'isArchived', 'priorCliSessionIds', 'bridgeSessionIds', 'permissionMode',
  'completedTurns'];
export const CLAUDE_SESSION_METADATA_FIELDS = ['title', 'name'];
export const CLAUDE_SESSION_SPAWNED_FIELDS = ['btw'];

const pickFields = (source, names) => Object.fromEntries(names.filter((name) => source[name] !== undefined).map((name) => [name, source[name]]));

// Not an object (for example `null`): the value stays, so the readers fail or skip the file as they did before.
export function pickClaudeSession(session) {
  if (!session || typeof session !== 'object') return session;
  const picked = pickFields(session, CLAUDE_SESSION_FIELDS);
  if (session.metadata && typeof session.metadata === 'object') picked.metadata = pickFields(session.metadata, CLAUDE_SESSION_METADATA_FIELDS);
  if (session.spawnedFrom && typeof session.spawnedFrom === 'object') picked.spawnedFrom = pickFields(session.spawnedFrom, CLAUDE_SESSION_SPAWNED_FIELDS);
  return picked;
}

function deriveClaudeDesktopCodeTitle(session = {}) {
  const panelTitle = firstPresent(
    session.title,
    session.name,
    session.displayName,
    session.conversationTitle,
    session.metadata?.title,
    session.metadata?.name,
  );
  return claudeTitle(compactInlineText(panelTitle) || CLAUDE_DESKTOP_CODE_DEFAULT_TITLE);
}

export function claudeTitle(value) {
  return truncateText(compactInlineText(value));
}

export function projectNameFromCwd(cwd, fallback) {
  if (!cwd) return fallback;
  return path.basename(cwd) || fallback;
}

export function baseClaudeThread({
  id,
  externalId,
  provider,
  providerLabel,
  source,
  title,
  cwd,
  projectName,
  model,
  effort,
  archived,
  createdAtMs,
  updatedAtMs,
  signals,
  canOpen = true,
  extra = {},
}) {
  const pendingTools = Array.isArray(signals?.pendingTools) ? signals.pendingTools : [];
  const questions = pendingTools.filter((tool) => tool.tool === 'AskUserQuestion');
  // The newest open AskUserQuestion, as `nextStepQuestion` reads it, and whether a wrap-up ask has `blocked: true`.
  const firstAsk = questions[0];
  const wrapUpAsk = firstAsk && String(firstAsk.id).startsWith('wrap-up:') && !questions.some((tool) => !String(tool.id).startsWith('wrap-up:'));
  const blockedAsk = Boolean(questions.some((tool) => String(tool.id).startsWith('wrap-up:')
    && signals?.lifecycle?.wrapUps?.get(String(tool.id).slice('wrap-up:'.length)) === 2));
  return {
    id,
    externalId,
    provider,
    providerLabel,
    title,
    cwd,
    projectName,
    source,
    model: model || signals?.model || '',
    reasoningEffort: effort || '',
    awaitingPermission: pendingTools.length > 0,
    pendingTools,
    pendingToolCount: pendingTools.length,
    pendingToolAtMs: coerceNumber(signals?.pendingToolAtMs),
    awaitingUserInput: questions.length > 0,
    latestUserQuestionAtMs: Math.max(0, ...questions.map((tool) => coerceNumber(tool.signalAtMs))),
    questionNonBlocking: Boolean(signals?.questionNonBlocking),
    // An open wrap-up ask without `blocked: true`, with no plain AskUserQuestion beside it: a Working row shows the card but no
    // attention and no sound. An idle row, a `blocked: true` ask, or a plain ask waits and asks as today.
    questionUnblocked: Boolean(wrapUpAsk && !blockedAsk),
    archived: Boolean(archived),
    createdAtMs: createdAtMs || updatedAtMs,
    updatedAtMs,
    latestAgentFinalAtMs: signals?.latestAgentFinalAtMs || null,
    latestUserMessageAtMs: signals?.latestUserMessageAtMs || null,
    lifecycleRunning: signals?.lifecycleRunning,
    agentRunning: signals?.lifecycleRunning === true,
    agentStartedAtMs: signals?.agentStartedAtMs || null,
    agentActivityAtMs: signals?.agentActivityAtMs || null,
    latestLifecycleAtMs: signals?.latestLifecycleAtMs || null,
    latestLifecycleKind: signals?.latestLifecycleKind || '',
    latestTaskStartedAtMs: signals?.latestTaskStartedAtMs || 0,
    latestTaskEndedAtMs: signals?.latestTaskEndedAtMs || 0,
    latestTaskEndKind: signals?.latestTaskEndKind || '',
    groupTaskEndedAtMs: signals?.groupTaskEndedAtMs || 0,
    groupTaskEndKind: signals?.groupTaskEndKind || '',
    childWorkUnknown: Boolean(signals?.childWorkUnknown),
    childEndGraceAtMs: signals?.childEndGraceAtMs || 0,
    childWaitAtMs: signals?.childWaitAtMs || 0,
    backgroundOpen: signals?.backgroundOpen,
    rolloutPath: '',
    gitBranch: signals?.gitBranch || '',
    gitSha: '',
    gitOriginUrl: '',
    appDeepLink: '',
    canOpen,
    ...extra,
  };
}

// The newest live registry record of a thread: a record that the thread hosts, else a record of one of its CLI session IDs.
export function liveClaudeRecord(thread, records) {
  const newest = (list) => list.sort((a, b) => b.statusUpdatedAt - a.statusUpdatedAt)[0];
  const sessionIds = new Set([thread.cliSessionId, ...(thread.priorCliSessionIds || [])].filter(Boolean));
  const host = records.filter((record) => record.hostSessionId === thread.externalId);
  return newest(host.length ? host : records.filter((item) => sessionIds.has(item.sessionId)));
}

// A new or switched session writes its transcript a moment before its registry record names it, so a turn this recent does not show that the process ended.
const PROCESS_START_GRACE_MS = 10_000;

// An open task with no live process of the session (of any entrypoint) means that the process ended during the task.
export function markEndedClaudeProcess(row, registry, nowMs) {
  if (!registry || row.lifecycleRunning !== true || liveClaudeRecord(row, registry)) return row;
  const deadline = Number(row.transcriptActivityAtMs || 0) + PROCESS_START_GRACE_MS;
  return nowMs > deadline ? { ...row, cliProcessEnded: true } : { ...row, cliProcessCheckAtMs: deadline };
}

// The background counts of a row: only while a live process of the session runs, and only the work that this process started,
// because an ended or resumed process leaves no end record for its background work. `record` is liveClaudeRecord or undefined.
export function applyClaudeBackground(thread, record) {
  const { backgroundOpen, ...row } = thread;
  if (!record || !backgroundOpen) return row;
  const count = (times) => times.filter((atMs) => atMs >= Number(record.startedAt || 0)).length;
  const commands = count(backgroundOpen.commands);
  const agents = count(backgroundOpen.agents);
  // The next Monitor deadline of the counted shells: the loaders and the board check the row again then.
  const checkAtMs = Math.min(...(backgroundOpen.deadlines || []).filter(([atMs]) => atMs >= Number(record.startedAt || 0))
    .map(([, deadlineMs]) => deadlineMs));
  return { ...row, ...(commands ? { backgroundCommands: commands } : {}), ...(agents ? { backgroundAgents: agents } : {}),
    ...(Number.isFinite(checkAtMs) ? { backgroundCheckAtMs: checkAtMs } : {}) };
}

const CLAUDE_APPROVAL_GRACE_MS = 10_000;
// A session whose permission dialog is open now, with no grace: the raw registry wait or an open app-log approval. Only the phone
// approval records read it (src/claude-questions.mjs); as a symbol it is in no row JSON.
export const PERMISSION_WAIT = Symbol('ASB raw Claude permission wait');
const APPROVAL_FORMAT_WARNING = 'ASB cannot read the approvals in the Claude app log. Update ASB.';

// A permission prompt leaves no transcript signal, so a live registry record in the waiting status adds one.
// Other statuses change nothing: the transcript stays the source for Working, Done, and questions.
export function applyLiveClaudeStatus(thread, records, nowMs) {
  const record = liveClaudeRecord(thread, records);
  if (record?.status !== 'waiting') return thread;
  const input = record.waitingFor === 'input needed';
  const raw = record.waitingFor === 'permission prompt' ? { [PERMISSION_WAIT]: true } : {};
  // Permission waits that the user answers at once must not flash Waiting or play the Needs input sound.
  if (!input && record.statusUpdatedAt > 0 && nowMs - record.statusUpdatedAt < CLAUDE_APPROVAL_GRACE_MS) {
    return { ...thread, ...raw, approvalCheckAtMs: record.statusUpdatedAt + CLAUDE_APPROVAL_GRACE_MS };
  }
  // Scan time is not a request start and would change on every read.
  const atMs = Math.max(0, record.statusUpdatedAt || 0);
  return { ...thread, ...raw, awaitingPermission: true, questionNonBlocking: false,
    pendingToolAtMs: Math.max(thread.pendingToolAtMs || 0, atMs), liveWaitingFor: record.waitingFor || 'permission prompt',
    ...(input ? { awaitingUserInput: true, latestUserQuestionAtMs: Math.max(thread.latestUserQuestionAtMs || 0, atMs) } : {}) };
}

// liveSinceMs is the start of the chat's live process: a request before it belongs to an older process.
export function applyClaudeAppApproval(thread, approvals, nowMs, liveSinceMs = 0) {
  const request = approvals.get(thread.externalId);
  // The transcript already shows AskUserQuestion, ExitPlanMode, and the permission-named tools.
  if (!request || isPermissionToolUse({ name: request.tool })) return thread;
  if (liveSinceMs >= request.atMs + 1_000) return thread;
  // A turn end after the request means that it was answered; parallel tool results do not. A running child that wrote nothing
  // after the request can be the agent that waits: the turn end of the main chat does not answer it. Log times have whole seconds.
  const childMayWait = thread.childWaitAtMs > 0 && thread.childWaitAtMs < request.atMs + 1_000;
  const turnEndAtMs = Math.max(Number(thread.latestAgentFinalAtMs || 0), Number(thread.latestUserMessageAtMs || 0),
    Number(thread.latestTaskEndedAtMs || 0));
  if (turnEndAtMs >= request.atMs + 2_000 && !childMayWait) return thread;
  // Approvals that the user answers at once must not flash Waiting or play the Needs input sound.
  if (nowMs - request.atMs < CLAUDE_APPROVAL_GRACE_MS) return { ...thread, [PERMISSION_WAIT]: true, approvalCheckAtMs: request.atMs + CLAUDE_APPROVAL_GRACE_MS };
  // Only the log shows the answer, so check again every 5 s while the wait shows.
  return { ...thread, [PERMISSION_WAIT]: true, awaitingPermission: true, questionNonBlocking: false, approvalCheckAtMs: nowMs + 5_000,
    pendingToolAtMs: Math.max(thread.pendingToolAtMs || 0, request.atMs), liveWaitingFor: 'permission prompt' };
}

function dedupeClaudeDesktopCodeThreads(threads) {
  const bySession = new Map();

  for (const thread of threads) {
    const key = thread.cliSessionId || thread.externalId || thread.id;
    const existing = bySession.get(key);
    if (!existing || coerceNumber(thread.updatedAtMs) > coerceNumber(existing.updatedAtMs)) {
      bySession.set(key, thread);
    }
  }

  return [...bySession.values()]
    .sort((a, b) => coerceNumber(b.updatedAtMs) - coerceNumber(a.updatedAtMs));
}

export function normalizeClaudeDesktopCodeSession(session, {
  signals = {},
  stat = {},
  subagentStats = {},
} = {}, nowMs = Date.now()) {
  const externalId = String(session.sessionId || session.id || '');
  const cliSessionId = String(session.cliSessionId || '');
  const cwd = String(session.originCwd || session.cwd || signals.cwd || '');
  // The app rewrites the metadata file when a chat opens, so its time is only the last fallback.
  const updatedAtMs = Math.max(
    timestampToMs(session.lastActivityAt),
    coerceNumber(signals.latestEventAtMs),
  ) || coerceNumber(stat.mtimeMs) || nowMs;
  const createdAtMs = timestampToMs(session.createdAt)
    || coerceNumber(signals.oldestEventAtMs)
    || updatedAtMs;
  const appDeepLink = claudeDesktopCodeDeepLink(cliSessionId, externalId);

  return baseClaudeThread({
    id: `${CLAUDE_DESKTOP_CODE_PROVIDER.id}:${externalId}`,
    externalId,
    provider: CLAUDE_DESKTOP_CODE_PROVIDER.id,
    providerLabel: CLAUDE_DESKTOP_CODE_PROVIDER.label,
    source: 'claude-desktop-code',
    title: deriveClaudeDesktopCodeTitle(session),
    cwd,
    projectName: projectNameFromCwd(cwd, 'Claude Desktop Code'),
    model: session.model || signals.model,
    effort: session.effort,
    archived: Boolean(session.isArchived),
    createdAtMs,
    updatedAtMs,
    signals,
    extra: {
      // The app session files mark /btw with spawnedFrom.btw; this is not a published API.
      sideChat: session.spawnedFrom?.btw === true,
      appDeepLink,
      cliSessionId,
      priorCliSessionIds: Array.isArray(session.priorCliSessionIds)
        ? session.priorCliSessionIds.filter((id) => typeof id === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(id)) : [],
      incomingMessages: (signals.lifecycle?.messages || []).map((message) => ({ ...message })),
      limitResetsAtMs: coerceNumber(signals.lifecycle?.limitResetsAtMs),
      bridgeSessionIds: Array.isArray(session.bridgeSessionIds)
        ? session.bridgeSessionIds.filter((id) => typeof id === 'string' && /^(?:cse|session)_[A-Za-z0-9_-]{1,128}$/.test(id)) : [],
      permissionMode: session.permissionMode || '',
      completedTurns: coerceNumber(session.completedTurns),
      transcriptActivityAtMs: coerceNumber(signals.latestEventAtMs) || null,
      embeddedSubagentCount: coerceNumber(subagentStats?.count),
      embeddedSubagentUpdatedAtMs: coerceNumber(subagentStats?.updatedAtMs) || null,
    },
  });
}

async function readSignalsForFile(filePath, options = {}) {
  const { maxBytes = DEFAULT_MAX_JSONL_BYTES } = options;
  const key = `${filePath}\0${maxBytes}`;
  const pending = claudeSignalReads.get(key);
  if (pending) {
    const signals = await pending;
    claudeJsonlSignalCache.get(key, options.cacheScope);
    claudeCacheMetrics.jsonlSignalHits += 1;
    return signals;
  }
  const read = readClaudeSignalFile(filePath, options);
  rememberBounded(claudeSignalReads, key, read, MAX_ASB_SESSION_COUNT);
  try { return await read; }
  finally { if (claudeSignalReads.get(key) === read) claudeSignalReads.delete(key); }
}

// Reader positions on disk (src/reader-positions.mjs). Only the engine sets them; without them the reader keeps all state in
// memory. The `claude` record holds the committed lifecycle of a transcript larger than the tail. The `claudeTail` record holds
// the tail result of a transcript of any size: the same state, with the row fields (folder, titles, model, version, entrypoint,
// agent name, branch) and the pending tools as IDs, names, and times. No record holds message text, question text, a prompt, or
// tool text.
const CLAUDE_POSITION_ID_RE = /^[A-Za-z0-9_:-]{1,160}$/;
const CLAUDE_POSITION_KINDS = new Set(['', 'task_started', 'task_complete', 'failed', 'cancelled']);
const CLAUDE_AGENT_KINDS = new Set(['', 'task_complete', 'failed', 'cancelled']);
const CLAUDE_POSITION_KEYS = ['atMs', 'ctimeMs', 'dev', 'guard', 'guardBytes', 'ino', 'k', 'lifecycle', 'mtimeMs', 'offset', 'size'].join();
const CLAUDE_TAIL_KEYS = ['atMs', 'ctimeMs', 'dev', 'guard', 'guardBytes', 'ino', 'k', 'maxBytes', 'mtimeMs', 'offset', 'signals',
  'size', 'state'].join();
const CLAUDE_TAIL_FIELDS = ['agentName', 'customTitle', 'cwd', 'entrypoint', 'gitBranch', 'model', 'sessionId', 'version'];
const CLAUDE_TAIL_TIMES = ['latestAgentFinalAtMs', 'latestEventAtMs', 'latestUserMessageAtMs', 'oldestEventAtMs'];
const CLAUDE_TAIL_LONG = new Set(['cwd', 'customTitle']);
const CLAUDE_BAD_TEXT_CHAR = /[\x00-\x1f\x7f-\x9f\p{Cf}\u2028\u2029]/u;
const CLAUDE_LIFECYCLE_KEYS = Object.keys(initialClaudeLifecycle()).sort().join();
const CLAUDE_LIFECYCLE_TIMES = ['startedAtMs', 'promptStartedAtMs', 'activityAtMs', 'eventAtMs', 'finalAtMs', 'endedAtMs', 'limitResetsAtMs'];
let claudePositions = null;
let claudeTailPositions = null;

// `source` is { take(filePath) -> saved record or null, digest(bytes) -> hex }, or null to turn the positions off.
export function useClaudePositions(source) {
  claudePositions = source;
}

// The same for the saved tail results of unchanged transcripts.
export function useClaudeTailPositions(source) {
  claudeTailPositions = source;
}

const finiteNumber = (value) => typeof value === 'number' && Number.isFinite(value);
const count = (value) => Number.isInteger(value) && value >= 0;
const positionId = (value) => typeof value === 'string' && CLAUDE_POSITION_ID_RE.test(value);
const toolName = (value) => typeof value === 'string' && /^[A-Za-z0-9_.:-]{1,200}$/.test(value) && !CLAUDE_BAD_TEXT_CHAR.test(value);
const rows = (value, length, check) => Array.isArray(value) && value.every((row) => Array.isArray(row) && row.length === length && check(row))
  && new Set(value.map((row) => row[0])).size === value.length;
// A row field: a string with no control or hidden character, at most 1024 characters for a folder or a title and 200 for the rest.
const rowField = (name, value) => typeof value === 'string' && value.length <= (CLAUDE_TAIL_LONG.has(name) ? 1024 : 200)
  && !CLAUDE_BAD_TEXT_CHAR.test(value);

function decodeClaudeTailSignals(part) {
  const value = { ...part.fields, ...part.times, lifecycle: decodeClaudeLifecycle(part.lifecycle), pendingToolAtMs: part.pendingToolAtMs };
  value.pendingToolsById = new Map(part.pending.map(([id, tool, signalAtMs]) => [id,
    { id, tool, title: toolUseTitle({ name: tool }), status: 'pending', kind: 'permission', signalAtMs }]));
  return value;
}

// The lifecycle in the plain form of a saved record: numbers, booleans, fixed kinds, and rows of IDs and times.
function encodeClaudeLifecycle(life) {
  return { running: life.running, startedAtMs: life.startedAtMs, promptStartedAtMs: life.promptStartedAtMs,
    activityAtMs: life.activityAtMs, eventAtMs: life.eventAtMs, kind: life.kind, finalAtMs: life.finalAtMs, endedAtMs: life.endedAtMs,
    endKind: life.endKind, limitResetsAtMs: life.limitResetsAtMs,
    agents: [...life.agents].map(([id, agent]) => [id, agent.launchedAtMs, agent.startedAtMs, agent.requestStartedAtMs,
      agent.endedAtMs, agent.kind, agent.runId ?? null, agent.stoppedAtMs]),
    agentTools: [...life.agentTools].map(([id, tool]) => [id, tool.startedAtMs, tool.requestStartedAtMs, tool.workflow ? 1 : 0]),
    wrapUps: [...life.wrapUps].map(([id, ask]) => [id, ask === 2 ? 2 : ask ? 1 : 0]),
    shells: [...life.shells].map(([id, shell]) => [id, shell.startedAtMs, shell.deadlineMs]),
    shellEnds: [...life.shellEnds],
    messages: life.messages.map((message) => [message.from, message.atMs]) };
}

function checkClaudeLifecycle(life) {
  return Boolean(life) && typeof life === 'object' && Object.keys(life).sort().join() === CLAUDE_LIFECYCLE_KEYS
    && [true, false, null].includes(life.running) && CLAUDE_LIFECYCLE_TIMES.every((name) => finiteNumber(life[name]))
    && CLAUDE_POSITION_KINDS.has(life.kind) && CLAUDE_POSITION_KINDS.has(life.endKind)
    && rows(life.agents, 8, ([id, launchedAtMs, startedAtMs, requestStartedAtMs, endedAtMs, kind, runId, stoppedAtMs]) => positionId(id)
      && [launchedAtMs, startedAtMs, requestStartedAtMs, endedAtMs, stoppedAtMs].every(finiteNumber) && CLAUDE_AGENT_KINDS.has(kind)
      && (runId === null || positionId(runId)))
    && rows(life.agentTools, 4, ([id, startedAtMs, requestStartedAtMs, workflow]) => positionId(id)
      && finiteNumber(startedAtMs) && finiteNumber(requestStartedAtMs) && [0, 1].includes(workflow))
    && rows(life.wrapUps, 2, ([id, ask]) => positionId(id) && [0, 1, 2].includes(ask))
    && rows(life.shells, 3, ([id, startedAtMs, deadlineMs]) => positionId(id) && finiteNumber(startedAtMs) && finiteNumber(deadlineMs))
    && rows(life.shellEnds, 2, ([id, atMs]) => positionId(id) && finiteNumber(atMs))
    && Array.isArray(life.messages) && life.messages.length <= MAX_INCOMING_MESSAGES
    && life.messages.every((message) => Array.isArray(message) && message.length === 2 && positionId(message[0]) && finiteNumber(message[1]));
}

// New objects, so the cache entry never shares state with the record or with the map in memory.
function decodeClaudeLifecycle(life) {
  return { running: life.running, startedAtMs: life.startedAtMs, promptStartedAtMs: life.promptStartedAtMs,
    activityAtMs: life.activityAtMs, eventAtMs: life.eventAtMs, kind: life.kind, finalAtMs: life.finalAtMs, endedAtMs: life.endedAtMs,
    endKind: life.endKind, limitResetsAtMs: life.limitResetsAtMs,
    agents: new Map(life.agents.map(([id, launchedAtMs, startedAtMs, requestStartedAtMs, endedAtMs, kind, runId, stoppedAtMs]) => [id,
      { launchedAtMs, startedAtMs, requestStartedAtMs, endedAtMs, kind, stoppedAtMs, ...(runId === null ? {} : { runId }) }])),
    agentTools: new Map(life.agentTools.map(([id, startedAtMs, requestStartedAtMs, workflow]) => [id,
      { startedAtMs, requestStartedAtMs, workflow: workflow === 1 }])),
    wrapUps: new Map(life.wrapUps.map(([id, ask]) => [id, ask === 2 ? 2 : ask === 1 ? 1 : 0])),
    shells: new Map(life.shells.map(([id, startedAtMs, deadlineMs]) => [id, { startedAtMs, deadlineMs }])),
    shellEnds: new Map(life.shellEnds),
    messages: life.messages.map(([from, atMs]) => ({ from, atMs })) };
}

// Raise this when the meaning of a saved field or the reader rules that produced it change; a code edit that keeps both does not
// raise it.
export const CLAUDE_POSITION_VERSION = 'claude-2';

// The checks of one saved record at save and at load: numbers, booleans, fixed kinds, and IDs, never text or paths.
// reader-positions.mjs checks `k`, `guard`, and `atMs`.
export function validClaudeRecord(record) {
  if (!record || typeof record !== 'object' || Object.keys(record).sort().join() !== CLAUDE_POSITION_KEYS) return false;
  if (![record.dev, record.ino, record.size, record.offset, record.guardBytes].every(count) || record.offset > record.size
    || record.guardBytes !== Math.min(CLAUDE_APPEND_GUARD_BYTES, record.size) || !finiteNumber(record.mtimeMs)
    || !finiteNumber(record.ctimeMs)) return false;
  return checkClaudeLifecycle(record.lifecycle);
}

// The lifecycle checkpoints of large transcripts, as plain records with the raw guard bytes (memory only). Map order is kept,
// because rememberBounded evicts by insertion order. Two tail limits of one file give one record: the larger offset.
export function claudePositionRecords() {
  const byPath = new Map();
  for (const [cacheKey, entry] of claudeJsonlSignalCache) {
    const split = cacheKey.lastIndexOf('\0');
    const filePath = cacheKey.slice(0, split);
    if (!entry.state || !Buffer.isBuffer(entry.guard) || !finiteNumber(entry.atMs)
      || !(entry.signature.size > Number(cacheKey.slice(split + 1)))) continue;
    if (byPath.get(filePath)?.offset >= entry.offset) continue;
    const { signature } = entry;
    byPath.set(filePath, { atMs: entry.atMs, dev: signature.dev, ino: signature.ino, size: signature.size,
      mtimeMs: signature.mtimeMs, ctimeMs: signature.ctimeMs, offset: entry.offset, guard: entry.guard, guardBytes: entry.guard.length,
      lifecycle: encodeClaudeLifecycle(entry.state.lifecycle) });
  }
  return [...byPath];
}

// Raise this when the meaning of a saved field or the reader rules that produced it change; a code edit that keeps both does not
// raise it.
export const CLAUDE_TAIL_POSITION_VERSION = 'claude-tail-2';

// The checks of one saved tail result: the state before the last partial line, and the visible result of a full read of the tail.
// Both hold only the row fields, the times, and the pending tools as IDs, names, and times. reader-positions.mjs checks `k`,
// `guard`, and `atMs`.
function validClaudeTailPart(part) {
  return Boolean(part) && typeof part === 'object' && Object.keys(part).sort().join() === 'fields,lifecycle,pending,pendingToolAtMs,times'
    && Boolean(part.fields) && Object.keys(part.fields).sort().join() === [...CLAUDE_TAIL_FIELDS].sort().join()
    && CLAUDE_TAIL_FIELDS.every((name) => rowField(name, part.fields[name]))
    && Boolean(part.times) && Object.keys(part.times).sort().join() === [...CLAUDE_TAIL_TIMES].sort().join()
    && CLAUDE_TAIL_TIMES.every((name) => part.times[name] === null || finiteNumber(part.times[name]))
    && finiteNumber(part.pendingToolAtMs)
    && rows(part.pending, 3, ([id, tool, atMs]) => positionId(id) && toolName(tool) && finiteNumber(atMs))
    && part.pending.length <= MAX_ASB_SESSION_COUNT && checkClaudeLifecycle(part.lifecycle);
}

export function validClaudeTailRecord(record) {
  if (!record || typeof record !== 'object' || Object.keys(record).sort().join() !== CLAUDE_TAIL_KEYS) return false;
  return [record.dev, record.ino, record.size, record.offset, record.guardBytes, record.maxBytes].every(count)
    && record.offset <= record.size && record.guardBytes === Math.min(CLAUDE_APPEND_GUARD_BYTES, record.size)
    && record.maxBytes >= 1 && finiteNumber(record.atMs) && record.atMs >= 0 && finiteNumber(record.mtimeMs) && finiteNumber(record.ctimeMs)
    && validClaudeTailPart(record.state) && (record.signals === 'state' || validClaudeTailPart(record.signals));
}

// A signal state as plain values: the row fields, the times, the lifecycle, and the pending tools as ID, tool name, and time.
// The question text and the title are not saved; a tool name gives the title back.
function encodeClaudeTailSignals(signals) {
  const pending = [...(signals.pendingToolsById?.values() ?? signals.pendingTools ?? [])].map((tool) => [tool.id, tool.tool, tool.signalAtMs]);
  return { fields: pickFields(signals, CLAUDE_TAIL_FIELDS), times: pickFields(signals, CLAUDE_TAIL_TIMES),
    lifecycle: encodeClaudeLifecycle(signals.lifecycle), pending, pendingToolAtMs: signals.pendingToolAtMs || 0 };
}

// The newest tail result of each transcript, as plain values: the state before the last partial line and the visible result.
// A pending tool whose title does not come back from its name (an unusual tool record) keeps no record: that log reads in full.
export function claudeTailRecords() {
  const newest = new Map();
  for (const [cacheKey, entry] of claudeJsonlSignalCache) {
    const split = cacheKey.lastIndexOf('\0');
    const filePath = cacheKey.slice(0, split);
    const { state, signals, signature, offset, guard, atMs } = entry;
    if (!entry.tailResult || !state || !Buffer.isBuffer(guard) || !finiteNumber(atMs)) continue;
    if (newest.get(filePath)?.atMs > atMs) continue;
    if (signals.pendingTools.some((tool) => tool.title !== toolUseTitle({ name: tool.tool }))
      || (state.pendingToolsById && [...state.pendingToolsById.values()].some((tool) => tool.title !== toolUseTitle({ name: tool.tool })))) continue;
    const encodedState = encodeClaudeTailSignals(state);
    const encodedSignals = encodeClaudeTailSignals(signals);
    newest.set(filePath, { ...signature, atMs, offset, guard, guardBytes: guard.length, maxBytes: Number(cacheKey.slice(split + 1)),
      state: encodedState, signals: JSON.stringify(encodedSignals) === JSON.stringify(encodedState) ? 'state' : encodedSignals });
  }
  return [...newest];
}

// The saved tail result of an unchanged transcript with no state in memory, or null. The file must be the same file with the same
// size and times, the same tail limit, and the same last bytes. With the question-text switch on, a pending question needs the
// full read, because no record holds question text. An append then continues from the restored state and offset.
async function savedClaudeTail(filePath, signature, maxBytes) {
  const record = claudeTailPositions.take(filePath);
  if (!record || !validClaudeTailRecord(record) || record.maxBytes !== maxBytes || !sameFileSignature(record, signature)) return null;
  const visiblePart = record.signals === 'state' ? record.state : record.signals;
  // With the text switch on, a pending question needs the full read, because no record holds question text. A wrap-up question
  // is a pending AskUserQuestion too, and its card text comes from that read.
  if (keepQuestionText && visiblePart.pending.some(([, tool]) => tool === 'AskUserQuestion')) return null;
  const guard = await readClaudeGuard(filePath, record.size, record.guardBytes);
  if (!guard || claudeTailPositions.digest(guard) !== record.guard) return null;
  const { state, offset } = record;
  // A large log restores its lifecycle checkpoint from this record, so its own lifecycle record is not used as well.
  if (signature.size > maxBytes) claudePositions?.take(filePath);
  return { state: decodeClaudeTailSignals(state), signals: finishClaudeSignals(decodeClaudeTailSignals(visiblePart)), offset, guard,
    tailResult: true, restoredTail: true };
}

async function readClaudeGuard(filePath, size, length) {
  const guard = Buffer.alloc(length);
  if (!length) return guard;
  const handle = await fs.open(filePath, 'r');
  try {
    const { bytesRead } = await handle.read(guard, 0, length, size - length);
    claudeCacheMetrics.jsonlSignalBytesRead += bytesRead;
    return bytesRead === length ? guard : null;
  } finally {
    await handle.close();
  }
}

// A saved lifecycle for a transcript with no state in memory, after the full-read checks of the design (section 3, rules 2-6).
// It returns new objects, so the cache entry made from it never shares state with the record.
async function savedClaudePosition(filePath, signature) {
  const record = claudePositions.take(filePath);
  if (!record || !validClaudeRecord(record) || record.dev !== signature.dev || record.ino !== signature.ino || signature.size < record.size
    || (signature.size === record.size && !sameFileSignature(record, signature))) return null;
  const guard = await readClaudeGuard(filePath, record.size, record.guardBytes);
  if (!guard || claudePositions.digest(guard) !== record.guard) return null;
  return { offset: record.offset, guardBefore: guard.subarray(0, Math.max(0, guard.length - (record.size - record.offset))),
    lifecycle: decodeClaudeLifecycle(record.lifecycle) };
}

async function readClaudeSignalFile(filePath, { maxBytes = DEFAULT_MAX_JSONL_BYTES, cacheScope = '', fileScan = null } = {}) {
  const textGeneration = questionTextGeneration;
  try {
    // The cached file index does not refresh transcript stats, so each read gets a current one.
    const fileStat = await claudeFileStat(filePath, { fileScan, cacheScope });
    const signature = statSignature(fileStat);
    const cacheKey = `${filePath}\0${maxBytes}`;
    const cached = claudeJsonlSignalCache.get(cacheKey, cacheScope);
    if (
      cached
      && !cached.invalidated
      && sameFileSignature(cached.signature, signature)
    ) {
      claudeCacheMetrics.jsonlSignalHits += 1;
      return cached.signals;
    }
    claudeCacheMetrics.jsonlSignalMisses += 1;

    let parsed, seed, warm = false;
    const previous = cached?.signature;
    if (cached?.state && signature.size > previous.size && signature.ino === previous.ino && signature.dev === previous.dev) {
      const guard = await readClaudeGuard(filePath, previous.size, cached.guard.length);
      // shortcut: bytes before the guard stay unchanged on append; use full verification if writers edit earlier records.
      const guardBefore = guard?.subarray(0, Math.max(0, guard.length - (previous.size - cached.offset)));
      if (guard?.equals(cached.guard)) {
        if (cached.restoredTail) seed = { lifecycle: structuredClone(cached.state.lifecycle), offset: cached.offset, guardBefore };
        else {
          parsed = await scanClaudeSignalRecords(filePath, fileStat, structuredClone(cached.state), cached.offset, guardBefore);
          warm = true;
        }
      }
    }
    // A saved tail gives the result of the full read of an unchanged transcript: only the guard bytes are read.
    if (!parsed && !cached && claudeTailPositions) parsed = await savedClaudeTail(filePath, signature, maxBytes).catch(() => null);
    if (!parsed) {
      const tail = await readTailText(filePath, maxBytes, fileStat);
      const state = initialSignals();
      const lastNewline = tail.text.lastIndexOf('\n');
      for (const line of tail.text.slice(0, lastNewline + 1).split('\n')) applyClaudeSignalLine(state, line);
      const trailing = tail.text.slice(lastNewline + 1);
      const visible = trailing ? structuredClone(state) : state;
      if (trailing) applyClaudeSignalLine(visible, trailing);
      // A warm append reads the lines after its offset, not the whole tail, so its result is not the tail result of a new
      // engine: only a full read of the tail is saved. Its result stays in memory, with the lifecycle checkpoint of the log.
      parsed = { state, signals: finishClaudeSignals(visible), offset: tail.offset, guard: tail.guard, ...(warm ? {} : { tailResult: true }) };
      if (fileStat.size > maxBytes) {
        // With no state in memory, a saved position that agrees with the file starts the lifecycle scan at its offset.
        if (!cached && claudePositions) seed = await savedClaudePosition(filePath, signature).catch(() => null);
        const recovery = seed
          ? await scanClaudeSignalRecords(filePath, fileStat, { ...initialSignals(), lifecycle: seed.lifecycle }, seed.offset, seed.guardBefore, true)
          : await scanClaudeSignalRecords(filePath, fileStat, initialSignals(), 0, Buffer.alloc(0), true);
        parsed.state.lifecycle = recovery.state.lifecycle;
        parsed.signals.lifecycle = recovery.signals.lifecycle;
        parsed.offset = recovery.offset;
        parsed.guard = recovery.guard;
      }
    }
    // The entry does not change after this: an append works on structuredClone(cached.state) above, and a recovery makes new
    // objects, so a save of the positions never sees state that a running scan changes.
    // A read that started before a switch change is not kept, so no cached entry has text from the other switch value.
    if (textGeneration === questionTextGeneration) claudeJsonlSignalCache.remember(
      cacheKey,
      { signature, ...parsed, ...((claudePositions || claudeTailPositions) ? { atMs: Date.now() } : {}) },
      cacheScope,
      MAX_ASB_SESSION_COUNT,
      claudeCacheMetrics,
      'jsonlSignalWrites',
      'jsonlSignalEvictions',
    );
    return parsed.signals;
  } catch {
    return parseClaudeJsonlSignals('');
  }
}

async function scanClaudeSignalRecords(filePath, stat, state, start = 0, guard = Buffer.alloc(0), lifecycleOnly = false) {
  if (start === stat.size) return { state, signals: finishClaudeSignals(state), offset: start, guard };
  const input = createReadStream(filePath, { start, end: stat.size - 1 });
  const lines = createInterface({ input, crlfDelay: Infinity });
  let lastLine = '', readBytes = 0, offset = start;
  input.on('data', (chunk) => {
    const lastNewline = chunk.lastIndexOf(10);
    if (lastNewline >= 0) offset = start + readBytes + lastNewline + 1;
    readBytes += chunk.length;
    guard = Buffer.concat([guard, chunk.subarray(-CLAUDE_APPEND_GUARD_BYTES)]).subarray(-CLAUDE_APPEND_GUARD_BYTES);
  });
  try {
    for await (const line of lines) {
      applyClaudeSignalLine(state, lastLine, lifecycleOnly);
      lastLine = line;
    }
  } finally {
    lines.close();
    input.destroy();
  }
  claudeCacheMetrics.jsonlSignalBytesRead += readBytes;
  // A valid final record without a newline is visible, but it is not committed until its line is complete.
  const visible = offset === stat.size ? state : structuredClone(state);
  applyClaudeSignalLine(visible, lastLine, lifecycleOnly);
  return { state, signals: finishClaudeSignals(visible), offset, guard: Buffer.from(guard) };
}

export async function readClaudeRootSignals(entry, subagents, options, agentLogs = new Map()) {
  const signals = await readSignalsForFile(entry.filePath, options);
  const root = signals.lifecycle;
  const childrenById = new Map((subagents || []).map((child) => [path.basename(child.filePath, '.jsonl'), child]));
  const work = [root];
  const nowMs = options.nowMs || Date.now();
  let unknown = false, childEndGraceAtMs = 0;
  // The oldest last activity of a running child: a child that wrote nothing since can wait for an approval.
  let childWaitAtMs = 0;
  // Only the turn records of a linked child give a time: the file time of a child log also moves with no turn (a copy, an open).
  let updatedAtMs = 0;
  // The open background shells of the root and its linked agents, each ID once (a resumed agent writes to the same log).
  // A root TaskStop or queued end of a shell ID ends it in the root and in a child log.
  const endedInRoot = (id, shell) => root.shellEnds.get(id) >= shell.startedAtMs;
  const shells = new Map([...root.shells].filter(([id, shell]) => !endedInRoot(id, shell)));
  const addChildShells = (lifecycle, link) => {
    for (const [id, shell] of lifecycle?.shells || []) {
      // A TaskStop of the agent kills its shells with no end record.
      if (shell.startedAtMs <= (link.stoppedAtMs || 0) || endedInRoot(id, shell)) continue;
      shells.set(id, shell);
    }
  };
  const childLog = async (agentId) => {
    const child = childrenById.get(`agent-${agentId}`);
    if (child) return child;
    // The app can give a chat a new session ID. The logs of its subagents stay in the folder of the old ID.
    // The cached file index does not refresh stats, so each candidate gets a current one.
    const candidates = agentLogs.get(`${path.dirname(entry.filePath)}\n${agentId}`) || [];
    if (candidates.length === 1) return candidates[0];
    const logs = await Promise.all(candidates.map(async (log) => (
      { filePath: log.filePath, mtimeMs: (await claudeFileStat(log.filePath, options).catch(() => null))?.mtimeMs ?? -1 })));
    return logs.sort((a, b) => b.mtimeMs - a.mtimeMs)[0];
  };
  // `liveStartedAtMs` is the start of the live process of the chat, or null with no live record.
  const liveStartedAtMs = Number.isFinite(options.liveStartedAtMs) ? options.liveStartedAtMs : null;
  // The logs of a run with their current file times, once per load: its own folder first, else the candidates of the project folder.
  const runLogReads = new Map();
  const runLogs = (runId) => {
    if (!runLogReads.has(runId)) {
      const logs = agentLogs.get(`${path.dirname(entry.filePath)}\nworkflows/${runId}`) || [];
      const ownDir = path.join(entry.filePath.slice(0, -'.jsonl'.length), 'subagents', 'workflows', runId);
      const own = logs.filter((log) => path.dirname(log.filePath) === ownDir);
      runLogReads.set(runId, Promise.all((own.length ? own : logs).map(async (log) => (
        { filePath: log.filePath, mtimeMs: (await claudeFileStat(log.filePath, options).catch(() => null))?.mtimeMs ?? -1 }))));
    }
    return runLogReads.get(runId);
  };
  for (const [agentId, link] of root.agents) {
    if (link.endedAtMs) {
      work.push({ running: false, eventAtMs: link.endedAtMs, kind: link.kind,
        endedAtMs: link.endedAtMs, endKind: link.kind,
        finalAtMs: link.kind === 'task_complete' ? link.endedAtMs : 0 });
      // An ended agent can leave shells that run on. Only the shells of the live process count, so only links that ended in it are read.
      if (!link.runId && liveStartedAtMs !== null && link.endedAtMs >= liveStartedAtMs) {
        const child = await childLog(agentId);
        if (child) addChildShells((await readSignalsForFile(child.filePath, options)).lifecycle, link);
      }
      continue;
    }
    if (link.runId) {
      // A run has no end record in its logs, so a current file time at or after the launch call is its open work.
      const atMs = Math.max(-1, ...(await runLogs(link.runId)).map((log) => log.mtimeMs));
      if (atMs < link.startedAtMs) unknown = true;
      else {
        work.push({ running: true, kind: 'task_started', startedAtMs: link.requestStartedAtMs || link.startedAtMs,
          activityAtMs: atMs, eventAtMs: atMs });
        childWaitAtMs = childWaitAtMs ? Math.min(childWaitAtMs, atMs) : atMs;
      }
      continue;
    }
    const child = await childLog(agentId);
    const childSignals = child ? await readSignalsForFile(child.filePath, options) : null;
    const lifecycle = childSignals?.lifecycle;
    addChildShells(lifecycle, link);
    updatedAtMs = Math.max(updatedAtMs, coerceNumber(childSignals?.latestEventAtMs));
    if (!lifecycle || lifecycle.running === null || lifecycle.eventAtMs < link.startedAtMs) {
      unknown = true;
      continue;
    }
    if (lifecycle.running === false && nowMs - lifecycle.eventAtMs <= CLAUDE_CHILD_END_GRACE_MS) {
      const graceAtMs = lifecycle.eventAtMs + CLAUDE_CHILD_END_GRACE_MS;
      childEndGraceAtMs = childEndGraceAtMs ? Math.min(childEndGraceAtMs, graceAtMs) : graceAtMs;
      work.push({ running: true, kind: 'task_started', startedAtMs: link.requestStartedAtMs || lifecycle.startedAtMs || link.startedAtMs,
        activityAtMs: lifecycle.eventAtMs, eventAtMs: lifecycle.eventAtMs });
      continue;
    }
    if (lifecycle.running === true) {
      const atMs = coerceNumber(lifecycle.activityAtMs) || coerceNumber(lifecycle.eventAtMs);
      childWaitAtMs = childWaitAtMs ? Math.min(childWaitAtMs, atMs) : atMs;
    }
    work.push({ ...lifecycle, startedAtMs: link.requestStartedAtMs || lifecycle.startedAtMs || link.startedAtMs,
      taskStartedAtMs: lifecycle.endedAtMs && lifecycle.startedAtMs > lifecycle.endedAtMs
        ? lifecycle.startedAtMs : link.requestStartedAtMs || lifecycle.startedAtMs || link.startedAtMs });
  }
  // The shells of workflow runs, only for the counts of a live process. A relaunch gets a new task ID with the same run ID and
  // folder, so each run is read once, with the latest stop time of its links: a shell that a stop killed stays ended.
  // A run is read when a link is open or ended in the live process, and only its logs written since that start.
  const runStops = new Map();
  for (const link of root.agents.values()) {
    if (!link.runId) continue;
    const read = liveStartedAtMs !== null && (!link.endedAtMs || link.endedAtMs >= liveStartedAtMs);
    const run = runStops.get(link.runId) || { read: false, stoppedAtMs: 0 };
    runStops.set(link.runId, { read: run.read || read, stoppedAtMs: Math.max(run.stoppedAtMs, link.stoppedAtMs || 0) });
  }
  const runFiles = [];
  for (const [runId, run] of runStops) {
    if (!run.read) continue;
    for (const log of await runLogs(runId)) if (log.mtimeMs >= liveStartedAtMs) runFiles.push({ filePath: log.filePath, link: run });
  }
  const runSignals = await mapWithConcurrency(runFiles, SIGNAL_CONCURRENCY, (file) => readSignalsForFile(file.filePath, options));
  runSignals.forEach((runSignal, index) => addChildShells(runSignal.lifecycle, runFiles[index].link));
  const active = work.filter((item) => item.running === true);
  const recent = active.filter((item) => coerceNumber(item.activityAtMs) > 0
    && nowMs - item.activityAtMs <= CLAUDE_ACTIVITY_WINDOW_MS);
  const latestEnd = work.filter((item) => item.running === false).sort((a, b) => b.eventAtMs - a.eventAtMs)[0];
  const lastEnded = work.filter((item) => item.endedAtMs).sort((a, b) => b.endedAtMs - a.endedAtMs)[0];
  const groupEnded = !unknown && lastEnded && active.every((item) => (item.taskStartedAtMs ?? item.startedAtMs) > lastEnded.endedAtMs);
  const running = active.length ? true : unknown ? undefined : root.running;
  // A Monitor with no end record stops at its deadline.
  const openShells = [...shells.values()].filter((shell) => !shell.deadlineMs || shell.deadlineMs > nowMs);
  // An open wrap-up ask whose input has `blocked: true`, and one without it: the second asks for nothing while a turn runs.
  const wrapUpTools = signals.pendingTools.filter((tool) => tool.tool === 'AskUserQuestion' && String(tool.id).startsWith('wrap-up:'));
  const blockedWrapUp = wrapUpTools.some((tool) => root.wrapUps.get(String(tool.id).slice('wrap-up:'.length)) === 2);
  const unblockedWrapUp = wrapUpTools.length > 0 && !blockedWrapUp;
  return {
    signals: { ...signals,
      // Only AskUserQuestion is pending and a linked child has recent open work: the question does not stop the group. A wrap-up
      // ask with `blocked: true` stops it: the work waits for the owner's answer.
      questionNonBlocking: !blockedWrapUp && signals.pendingTools.length > 0 && signals.pendingTools.every((tool) => tool.tool === 'AskUserQuestion')
        && (recent.some((item) => item !== root) || (running === true && unblockedWrapUp)),
      lifecycleRunning: running,
      childWorkUnknown: unknown,
      childEndGraceAtMs,
      childWaitAtMs,
      // The start times of the open background shells and agents; applyClaudeBackground counts them for a live process.
      backgroundOpen: { commands: openShells.map((shell) => shell.startedAtMs),
        deadlines: openShells.filter((shell) => shell.deadlineMs).map((shell) => [shell.startedAtMs, shell.deadlineMs]),
        agents: [...root.agents.values()].filter((agent) => !agent.endedAtMs).map((agent) => agent.launchedAtMs) },
      latestTaskStartedAtMs: root.promptStartedAtMs,
      latestTaskEndedAtMs: root.endedAtMs,
      latestTaskEndKind: root.endKind,
      groupTaskEndedAtMs: groupEnded ? lastEnded.endedAtMs : 0,
      groupTaskEndKind: groupEnded ? lastEnded.endKind : '',
      agentStartedAtMs: recent.length ? Math.min(...recent.map((item) => item.startedAtMs).filter(Boolean)) : 0,
      agentActivityAtMs: active.length ? Math.max(...active.map((item) => item.activityAtMs)) : 0,
      latestLifecycleAtMs: active.length ? Math.max(...active.map((item) => item.eventAtMs)) : latestEnd?.eventAtMs || 0,
      latestLifecycleKind: active.length ? 'task_started' : latestEnd?.kind || '',
      latestAgentFinalAtMs: active.length || unknown ? 0 : latestEnd?.kind === 'task_complete'
        ? Math.max(...work.map((item) => item.finalAtMs || 0)) : signals.latestAgentFinalAtMs,
    },
    subagentStats: { count: subagents?.length || 0, updatedAtMs },
  };
}

// `scanReads` is the map of the reads that the loaders of one scan share (`registryReads`): the desktop loader and the CLI loader
// check the folders of one project root once per scan.
export async function indexClaudeProjectFiles(projectsDir = DEFAULT_CLAUDE_PROJECTS_DIR, { scanReads = null, ...options } = {}) {
  if (scanReads) {
    const key = `index\0${projectsDir}\0${options.cacheScope || ''}`;
    if (!scanReads.has(key)) scanReads.set(key, indexClaudeProjectFiles(projectsDir, options));
    return scanReads.get(key);
  }
  const pending = claudeProjectIndexReads.get(projectsDir);
  if (pending) {
    claudeCacheMetrics.projectIndexHits += 1;
    return pending;
  }
  const read = (async () => {
    const files = await indexedFiles(projectsDir, (_filePath, name) => name.endsWith('.jsonl'), { ...options, refreshStats: false });
    const cached = claudeProjectIndexCacheByDir.get(projectsDir);
    if (cached?.sourceFiles === files) {
      claudeCacheMetrics.projectIndexHits += 1;
      return cached;
    }
    claudeCacheMetrics.projectIndexMisses += 1;
    const indexed = indexClaudeTranscripts(files);
    const result = { files: indexed, sourceFiles: files, rootCopies: claudeRootCopies(files, projectsDir),
      subagentsBySession: claudeSubagentsByRoot(indexed.values()), agentLogs: claudeAgentLogs(indexed.values()) };
    if (claudeProjectIndexReads.get(projectsDir) === read) rememberBounded(claudeProjectIndexCacheByDir, projectsDir, result, 32,
      claudeCacheMetrics, 'projectIndexWrites');
    return result;
  })();
  rememberBounded(claudeProjectIndexReads, projectsDir, read, 32);
  try { return await read; }
  finally { if (claudeProjectIndexReads.get(projectsDir) === read) claudeProjectIndexReads.delete(projectsDir); }
}

function claudeRootCopies(entries, projectsDir) {
  // The app copies a transcript into the new project folder when it moves a session into a worktree, and the old copy stays.
  const copies = new Map();
  for (const entry of entries) {
    if (path.dirname(path.dirname(entry.filePath)) !== projectsDir) continue;
    const sessionId = path.basename(entry.filePath, '.jsonl');
    copies.set(sessionId, [...(copies.get(sessionId) || []), entry]);
  }
  for (const [sessionId, list] of copies) if (list.length < 2) copies.delete(sessionId);
  return copies;
}

// The app writes only to the newest copy. The index does not refresh stats, so each copy gets a current one.
export async function currentClaudeRoot({ files, rootCopies }, sessionId, options = {}) {
  const copies = rootCopies?.get(sessionId);
  if (!copies) return files.get(sessionId);
  const current = await Promise.all(copies.map(async ({ filePath }) => ({ filePath, stat: await claudeFileStat(filePath, options).catch(() => null) })));
  return current.filter((entry) => entry.stat).sort((a, b) => b.stat.mtimeMs - a.stat.mtimeMs || b.stat.size - a.stat.size
    || (a.filePath < b.filePath ? -1 : 1))[0];
}

function claudeSubagentParentSessionId(filePath = '') {
  const parentDir = path.dirname(filePath);
  if (path.basename(parentDir) !== 'subagents') return '';
  return path.basename(path.dirname(parentDir));
}

function indexClaudeTranscripts(entries) {
  // The logs of two workflow runs can have the same file name (`journal.jsonl`), so their key is the path.
  return new Map(entries.map((entry) => [claudeSubagentParentSessionId(entry.filePath)
    || path.basename(path.dirname(path.dirname(entry.filePath))) === 'workflows'
    ? entry.filePath : path.basename(entry.filePath, '.jsonl'), entry]));
}

function claudeSubagentsByRoot(entries) {
  const bySession = new Map();
  for (const entry of entries) {
    const parentSessionId = claudeSubagentParentSessionId(entry.filePath);
    if (!parentSessionId) continue;
    const rootPath = `${path.dirname(path.dirname(entry.filePath))}.jsonl`;
    const current = bySession.get(rootPath) || [];
    current.push(entry);
    bySession.set(rootPath, current);
  }
  return bySession;
}

function claudeAgentLogs(entries) {
  // Subagent logs have a project folder and agent ID key. Workflow logs have a project folder and run ID key.
  const agentLogs = new Map();
  for (const entry of entries) {
    const runDir = path.dirname(entry.filePath), flows = path.dirname(runDir);
    const run = path.basename(flows) === 'workflows' && claudeSubagentParentSessionId(flows);
    if (!run && !claudeSubagentParentSessionId(entry.filePath)) continue;
    const key = run ? `${path.dirname(path.dirname(path.dirname(flows)))}\nworkflows/${path.basename(runDir)}`
      : `${path.dirname(path.dirname(path.dirname(entry.filePath)))}\n${path.basename(entry.filePath, '.jsonl').replace(/^agent-/, '')}`;
    agentLogs.set(key, [...(agentLogs.get(key) || []), entry]);
  }
  return agentLogs;
}

// These results belong to one engine and source. The rows are read-only inputs to the board build.
export function reuseClaudeLoad(key, roots, { fileScan, registryReads, nowMs }, ignore) {
  const kept = fileScan?.loaderCache?.get(key);
  if (!kept || nowMs < kept.atMs || nowMs >= kept.untilMs || !roots.every((root) => fileScan.unchanged?.(root, ignore))) return null;
  for (const [file, info] of kept.files) if (!fileScan.statusFiles.has(file)) fileScan.statusFiles.set(file, info);
  if (registryReads) for (const [root, records] of kept.records) (registryReads.liveRecords ||= new Map()).set(root, records);
  return kept.result;
}

export function rememberClaudeLoad(key, result, { fileScan, registryReads, nowMs }) {
  if (!fileScan?.loaderCache) return result;
  const times = result.threads.flatMap((thread) => [thread.approvalCheckAtMs, thread.childEndGraceAtMs, thread.cliProcessCheckAtMs, thread.backgroundCheckAtMs,
    ...[thread.agentActivityAtMs, thread.latestLifecycleAtMs, thread.pendingToolAtMs, thread.latestBlockingQuestionAtMs]
      .map((time) => Number(time || 0) + 6 * 60 * 60 * 1000),
    thread.source === 'claude-cli' ? Number(thread.transcriptActivityAtMs || thread.updatedAtMs || 0) + 7 * 24 * 60 * 60 * 1000 : 0,
    ...(thread.incomingMessages || []).flatMap((message) => [message.atMs - 5_000, message.atMs + 2 * 60 * 1000])]);
  if (fileScan.loaderCache.size >= 4 && !fileScan.loaderCache.has(key)) fileScan.loaderCache.delete(fileScan.loaderCache.keys().next().value);
  fileScan.loaderCache.set(key, { result, atMs: nowMs, untilMs: Math.min(...times.map((time) => Number(time || 0) + 1).filter((time) => time > nowMs)),
    files: new Map(fileScan.statusFiles), records: new Map(registryReads?.liveRecords) });
  return result;
}

// Old option names (asbMode, usageCache, fileIndexCacheTtlMs, todayStartMs, projectFiles) are accepted and ignored.
export async function loadClaudeDesktopCodeThreads({
  appDir = DEFAULT_CLAUDE_APP_DIR,
  projectsDir = DEFAULT_CLAUDE_PROJECTS_DIR,
  maxCount = DEFAULT_MAX_COUNT,
  maxBytes = DEFAULT_MAX_JSONL_BYTES,
  nowMs = Date.now(),
  strictMetadataRead = false,
  cacheScope = '',
  fileScan = null,
  platform = process.platform,
  registryReads = null,
} = {}) {
  const root = path.join(appDir, 'claude-code-sessions');
  const options = { fileScan, registryReads, nowMs };
  const key = JSON.stringify(['desktop', appDir, projectsDir, maxCount, maxBytes, strictMetadataRead, platform]);
  const kept = reuseClaudeLoad(key, [root, projectsDir, path.join(path.dirname(projectsDir), 'sessions'), path.join(appDir, 'logs')], options);
  if (kept) return kept;
  if (strictMetadataRead) await fs.stat(root);
  let metadataReadErrors = 0;
  // waiting-input/ holds the messages that wait for a busy session under its ID: not a session record.
  const files = await recentFiles(root, (filePath, name) => /^local_.*\.json$/.test(name)
    && path.basename(path.dirname(filePath)) !== 'waiting-input', maxCount,
    strictMetadataRead ? () => { metadataReadErrors += 1; } : null, { fileScan, cacheScope });
  const projectIndex = await indexClaudeProjectFiles(projectsDir, { fileScan, cacheScope, scanReads: registryReads })
    .catch(() => ({ files: new Map(), subagentsBySession: new Map(), agentLogs: new Map() }));
  const { subagentsBySession, agentLogs } = projectIndex;
  const windows = platform === 'win32';
  // The registry is best effort: a read failure (null) keeps the transcript state. It is read once, before the transcripts,
  // because the start of a live process bounds which ended subagent logs are read for background shells.
  const registry = await readLiveClaudeRegistryFolder(path.join(path.dirname(projectsDir), 'sessions'), { windows, registryReads, fileScan }).catch(() => null);
  const live = registry || [];
  const parsed = await mapWithConcurrency(files, SIGNAL_CONCURRENCY, async (entry) => {
    try {
      const session = await readClaudeSessionFile(entry.filePath, entry.stat, cacheScope);
      const projectFile = await currentClaudeRoot(projectIndex, String(session.cliSessionId || ''), { fileScan, cacheScope });
      const record = liveClaudeRecord({ externalId: String(session.sessionId || session.id || ''), cliSessionId: String(session.cliSessionId || ''),
        priorCliSessionIds: Array.isArray(session.priorCliSessionIds) ? session.priorCliSessionIds : [] }, live);
      const rootSignals = projectFile
        ? await readClaudeRootSignals(projectFile, subagentsBySession.get(projectFile.filePath),
          { maxBytes, nowMs, cacheScope, fileScan, liveStartedAtMs: record ? Number(record.startedAt || 0) : null }, agentLogs)
        : { signals: parseClaudeJsonlSignals('') };
      return { session, ...rootSignals, stat: entry.stat };
    } catch {
      metadataReadErrors += 1;
      return null;
    }
  });
  const approvals = await readClaudeAppApprovals(appDir, { windows, fileScan }).catch(() => new Map());
  const threads = dedupeClaudeDesktopCodeThreads(parsed
    .filter(Boolean)
    .map((entry) => normalizeClaudeDesktopCodeSession(entry.session, entry, nowMs))
    .filter((thread) => thread.externalId))
    .map((thread) => applyLiveClaudeStatus(thread, live, nowMs))
    .map((thread) => markEndedClaudeProcess(thread, platform === 'linux' || windows ? registry : null, nowMs))
    .map((thread) => {
      const record = liveClaudeRecord(thread, live);
      thread = applyClaudeBackground(thread, record);
      // An approval counts only while the chat's Claude Code process runs.
      if ((platform === 'linux' || windows) && !record) return thread;
      return applyClaudeAppApproval(thread, approvals, nowMs, record?.startedAt || 0);
    });
  const status = metadataReadErrors ? (threads.length ? 'warning' : 'error') : files.length ? 'desktop' : 'missing';
  const formatWarning = approvals.formatChanged === true && status !== 'error';

  return rememberClaudeLoad(key, {
    provider: {
      ...CLAUDE_DESKTOP_CODE_PROVIDER,
      installed: files.length > 0,
      desktopInstalled: files.length > 0,
      status: formatWarning ? 'warning' : status,
      metadataReadErrors,
      message: formatWarning ? APPROVAL_FORMAT_WARNING : files.length
        ? `已读取 ${threads.length} 个 Claude Desktop Code 任务`
        : '未检测到 Claude Desktop Code 任务',
      threadCount: threads.length,
    },
    threads,
  }, options);
}

export async function openClaudeThread(thread, {
  platform = process.platform,
  runCommand = runOpener,
} = {}) {
  const appDeepLink = thread.provider === 'claude-desktop-code'
    ? thread.appDeepLink || claudeDesktopCodeDeepLink(thread.cliSessionId, thread.externalId) : '';
  if (!appDeepLink) throw new Error('This session has no direct desktop link.');
  const { command, args } = openCommandForUrl(appDeepLink, platform);
  await runCommand(command, args, { timeout: 5000 });
  return {
    opened: true,
    method: 'claude-desktop-deeplink',
  };
}
