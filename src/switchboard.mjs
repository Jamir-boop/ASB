import path from 'node:path';
import os from 'node:os';
import { createHash, randomUUID } from 'node:crypto';
import { promises as fs, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';
import { loadCodexDashboard, applyBridgeWaits, invalidateCodexData, discoverCodexStateDatabase, querySqliteJson, retainCodexDataScopes, SESSION_MESSAGE_WINDOW_MS } from './codex-data.mjs';
import { CLAUDE_APPROVAL_GRACE_MS, DEFAULT_CLAUDE_PROJECTS_DIR, defaultClaudeAppDir, invalidateClaudeData, isClaudeQuestionTool, nextStepQuestion, openClaudeThread, PERMISSION_WAIT, retainClaudeDataSources } from './claude-data.mjs';
import { loadSwitchboardClaudeThreads, claudeRemoteDeepLink, claudeRemoteStatus,
  invalidateClaudeRemoteData, isClaudeRemoteCacheEvent, shutdownClaudeRemoteParser } from './claude-remote-data.mjs';
import { normalizeDashboardThreads } from './insights.mjs';
import { AGY_QUIET_REASON, AGY_TRANSCRIPT_PATH, agyRecordsDir, answerAgyInKitty, approveAgyInKitty, focusAgyInKitty, loadAntigravityDashboard, watchAgyApproval } from './antigravity-data.mjs';
import { focusPiInKitty, focusPiInWindowsTerminal, loadPiDashboard, PI_LIVE, PI_SESSION_FILE, piAgentDir, piRecordsDir, piSessionsDir } from './pi-data.mjs';
import { focusMcodeInKitty, focusMcodeInWindowsTerminal, loadMcodeDashboard, MCODE_HISTORY_FILE, mcodeDataDir, mcodeOpenCheck } from './mcode-data.mjs';
import { mcodeBridgeId, mcodeRecordsDir, readMcodeRecords } from './mcode-live.mjs';
import { answerMcodeInKitty, approveMcodeInKitty } from './mcode-kitty.mjs';
import { answerMcodeInConsole, approveMcodeInConsole } from './mcode-console.mjs';
import { loadOpenCodeDashboard, invalidateOpenCodeData, retainOpenCodeDataScopes, opencodeBridgeId, defaultOpenCodeStateDir, OPENCODE_APPROVAL_WAIT, OPENCODE_QUESTION_WAIT } from './opencode-data.mjs';
import { checkOpenTarget, createAsbServer } from './asb-server.mjs';
import { claudeHookStatus, hookTargets, phoneHookLauncher } from './claude-hook.mjs';
import { codexHookStatus, codexHookTargets } from './codex-hook.mjs';
import { createClaudeQuestions } from './claude-questions.mjs';
import { createBridgeCoverage } from './bridge-coverage.mjs';
import { createActivityMessages } from './activity-messages.mjs';
import { createClaudeMessages } from './claude-messages.mjs';
import { createActivityUsage } from './activity-usage.mjs';
import { createUsageBackup } from './usage-backup.mjs';
import { createSoundWatcher, soundFile, soundsOn } from './asb-sounds.mjs';
import { openThreadInCodex, openThreadInRune, openerEnv, scopedCommand } from './session-opener.mjs';
import { cachedOpenCodeRuneHandler, invalidateOpenCodeRune, openCodeRuneSessions, openCodeRuneLink } from './opencode-rune.mjs';
import { AppSourceRegistry, appSourcesRevision, numberAppSources, sourceName, validateSourceLauncher } from './app-sources.mjs';
import { cacheDir, findExecutable, stateDir } from './platform-paths.mjs';
import { formatCompactReference, rowReference, shortReference } from './session-references.mjs';
import { MEMBER_MESSAGE_KEYS, rowKeyLookup } from './machine-peers.mjs';
import { CLI_SESSION_IDS, ambiguousClaudeSource, sessionCandidates, bindLocalTarget, bindMemberTarget, memberTarget, notSentMessage, referencesForList, resolveSessionReference } from './session-targets.mjs';
import { PHONE_NAME, readLiveClaudeRegistry, liveClaudeProcessesChanged, readLiveClaudeRegistryFolder } from './claude-registry.mjs';
import { spawn } from 'node:child_process';
import { findOpenCodeKittyWindow, focusOpenCodeKittyWindow, openCodeTerminalSessions, openCodeWindowTitle } from './opencode-kitty.mjs';
import { findDesktopAppId } from './app-raise.mjs';
import { UUID, createOpenLimit, resumeProgram, resumeSession } from './session-resume.mjs';
import { WAKE_LAUNCH, createDesktopWake } from './desktop-wake.mjs';
import { BOARD_SYNC_FILE, createBoardSync } from './board-sync.mjs';

const OPENCODE_ID = /^ses_[A-Za-z0-9]{1,64}$/;
// A send to a closed Desktop session waits this long at most for the hidden process that it wakes, and reads the registry this often.
const WAKE_WAIT_MS = 20_000;
const WAKE_POLL_MS = 250;
// One PATH lookup of kitty and opencode per engine: their paths when both exist on Linux, else null. Tests inject `findPrograms`.
let openCodePrograms = null;
async function openCodeProgramsFor({ platform = process.platform, env = process.env, findPrograms } = {}) {
  if (platform !== 'linux') return null;
  if (findPrograms) return findPrograms();
  return (openCodePrograms ??= Promise.all([findExecutable('kitty', { platform, env }), findExecutable('opencode', { platform, env })])
    .then(([kitty, opencode]) => (kitty && opencode ? { kitty, opencode } : null)));
}
// The scheme of the OpenCode app or Rune, from the cached desktop-file lookup. `findRune` replaces it in tests; null means no handler.
async function openCodeRuneScheme({ platform = process.platform, env, homeDir, findRune } = {}) {
  if (findRune) return (await findRune()) || null;
  return (await cachedOpenCodeRuneHandler({ platform, ...(env ? { env } : {}), ...(homeDir ? { homeDir } : {}) })) || null;
}
// A local OpenCode row that opens in the OpenCode app or Rune: Linux with a handler, not remote, and a session ID that makes a link.
// Kitty stays first: this rule runs only after the kitty rule fails.
function openCodeRuneRow(thread, scheme) {
  return Boolean(scheme) && thread.remote !== true && Boolean(openCodeRuneLink(scheme, String(thread.externalId || '')));
}
// A local OpenCode row that opens in a new kitty window: Linux with kitty and opencode on PATH, not remote, not archived,
// a session ID, and an absolute folder. `programs` is null when the earlier conditions do not hold.
function openCodeKittyRow(thread, programs) {
  return programs !== null && thread.remote !== true && !thread.archived && OPENCODE_ID.test(String(thread.externalId || ''))
    && path.isAbsolute(thread.cwd || '');
}
// One OpenCode terminal scan for 5 s, and one scan in flight at a time, so a dashboard build does not scan /proc more often.
const OPENCODE_TERMINAL_MS = 5_000;
let openCodeTerminal = null;
async function openCodeTerminalFor({ platform = process.platform, procDir = '/proc', exec, nowMs }) {
  if (platform !== 'linux') return null;
  while (openCodeTerminal?.pending && openCodeTerminal.procDir !== procDir) await openCodeTerminal.result;
  const cached = openCodeTerminal;
  if (cached?.procDir === procDir && (cached.pending || nowMs - cached.atMs < OPENCODE_TERMINAL_MS)) return cached.result;
  const entry = { atMs: nowMs, procDir, pending: true };
  entry.result = openCodeTerminalSessions({ procDir, exec }).catch(() => null).finally(() => { entry.pending = false; });
  openCodeTerminal = entry;
  return entry.result;
}
const TERMINAL_PID = Symbol('Matched OpenCode TUI');
function markOpenCodeTerminals(threads, scan, rune) {
  if (!scan) return threads;
  const local = (thread) => thread.provider === 'opencode' && thread.remote !== true && !thread.archived;
  const byTitle = new Map();
  const byFolder = new Map();
  // An ambiguous key never selects a session.
  for (const thread of threads) {
    if (!local(thread)) continue;
    const title = openCodeWindowTitle(String(thread.title || ''));
    const key = `${thread.cwd}\0${title}`;
    byTitle.set(title, byTitle.has(title) ? null : thread);
    byFolder.set(key, byFolder.has(key) ? null : thread);
  }
  const matched = new Map();
  for (const { pid, cwd, title } of scan.shown) {
    const thread = byFolder.get(`${cwd}\0${title}`) || byTitle.get(title);
    if (thread) matched.set(thread, pid);
  }
  return threads.map((thread) => {
    if (!local(thread)) return thread;
    const terminalPid = matched.get(thread) ?? null;
    const inTerminal = terminalPid !== null || scan.ids.has(thread.externalId);
    return { ...thread, terminalPid, ...(inTerminal ? { inTerminal: true } : rune.has(thread.externalId) ? { inRune: true } : {}) };
  });
}
const ACTIVITY_WINDOW_MS = 6 * 60 * 60 * 1000;
export const QUESTION_AT = Symbol('ASB question timestamp');
// The question text of a pending Claude question (AskUserQuestion or the offer card; only while the phone text switch is on): only
// `/api/dashboard?text=1` sends it.
export const QUESTION_TEXT = Symbol('ASB question text');
// A local Claude row with a current pending AskUserQuestion: its CLI session IDs, for the open phone questions (src/claude-questions.mjs).
export const QUESTION_SESSIONS = Symbol('ASB pending question sessions');
// A local Claude row with an open permission dialog (no grace): its CLI session IDs, for the open phone approvals.
const APPROVAL_SESSIONS = Symbol('ASB pending approval sessions');
// A local Claude row whose live registry wait is a question (`input needed`): its CLI session IDs, for the open phone approvals.
const QUESTION_WAIT_SESSIONS = Symbol('ASB question wait sessions');
// A local OpenCode row whose Bridge counts an open permission request: its session ID, for the open phone approvals.
const OPENCODE_APPROVAL_SESSIONS = Symbol('ASB pending OpenCode approval sessions');
const OPENCODE_QUESTION_SESSIONS = Symbol('ASB pending OpenCode question sessions');
// The open phone requests of a row, read live from the store: a list of at most one `{ kind: 'approval', requestId, approval }`
// and then at most one `{ kind: 'question', requestId, questions }` (a member row: its `next-step` card in place of the question).
// Only `/api/dashboard?text=1` sends them.
export const CLAUDE_QUESTION = Symbol('ASB open Claude question');
// The open next-step question of a local Claude Desktop Code row (`{ requestId, kind: 'next-step', live, questions, appActions }`):
// read live from the reader at the dashboard build, and by the answer route.
export const NEXT_STEP = Symbol('ASB next-step question');
// A row with a next-step card whose session also has a pending AskUserQuestion that is not a wrap-up ask: the card is held, so a
// phone reply cannot go into that question.
export const REAL_QUESTION = Symbol('ASB pending real AskUserQuestion');
// A Working row whose only open ask is a wrap-up without `blocked: true`: the card shows, but the row asks for nothing. A hidden
// field, so no row JSON, saved list, or member export carries it.
export const ACTION_AT = Symbol('ASB required action timestamp');
export const SOURCE_DIR = Symbol('ASB session store');
// A CLI row that more than one source lists, with no single source of origin.
const SHARED_CLI = Symbol('ASB shared CLI session');
const DISCARD_TASK = Symbol('ASB discard task signals');
// A member row that shows as Unknown only because the member is offline: its state is not new, so the tracker and the sounds keep their last values.
export const OFFLINE_MEMBER = Symbol('ASB offline member row');
export const MEMBER_BOARD_CHAT = Symbol('ASB member board chat');
export const MEMBER_PHONE_CHAT = Symbol('ASB member phone chat');
export const MEMBER_PHONE_MESSAGE = Symbol('ASB member phone message');
export const MEMBER_FILES = Symbol('ASB member file capability');
const READ_FIELDS = ['questionSeen', 'questionAck', 'actionSeen', 'actionAck', 'nativeAt', 'nativeAck', 'nativeSeen',
  'discard', 'discardedAt', 'discardStart', 'discardEnd', 'discardNative', 'drawerSeen', 'drawerAsk'];
const RETAINED_SOURCES = ['native-unread', 'observed-completion', 'observed-failure'];
// A record that ASB did not see for 30 days goes. The time of the last sight is the start of a UTC day. It moves at most once a day, and for all rows
// at the same scan, so a scan does not rewrite pending.json for it, and the first scan of a day rewrites the file once.
const RECORD_KEEP_MS = 30 * 86_400_000;
const RECORD_TOUCH_MS = 86_400_000;
export const MUTE_DURATIONS_MS = Object.freeze([1_800_000, 3_600_000, 28_800_000, 86_400_000]);
export const DRAWER_DURATIONS_MS = Object.freeze([3_600_000, 28_800_000, 86_400_000]);
const muteActive = (record, atMs) => record?.muted === 1 && (record.mutedUntil === 0 || atMs < record.mutedUntil);
// pending.json has each record without the fields that hold their default (0 or the empty string). The loader reads a missing field as that default,
// also the loader of ASB 1.10.0. These five are always saved: ASB 1.10.0 rejects a record that lacks one of the first four, and `lastSeen` has no default.
const ALWAYS_SAVED = new Set(['seen', 'working', 'pending', 'ack', 'lastSeen']);
const STOPPED_KINDS = ['turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled'];
const MESSAGE_KEYS = Symbol('ASB session message keys');
const TITLE_LIMIT = 300;
const MAX_SESSION_MESSAGES = 50;
const BRIDGE_ALIAS = /^(?:session|cse)_([A-Za-z0-9_-]{1,128})$/;
// The Codex thread sources of terminal tasks; `src/insights.mjs` also treats `terminal` and `tui` as CLI.
const CODEX_CLI_SOURCES = ['cli', 'exec', 'terminal', 'tui'];
const ROOT_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const APP_VERSION = JSON.parse(readFileSync(path.join(ROOT_DIR, 'package.json'), 'utf8')).version;

// A stored title can hold a whole prompt; a row and its tooltip show only the start.
function capTitle(title) {
  if (title.length <= TITLE_LIMIT) return title;
  const points = [...title];
  return points.length > TITLE_LIMIT ? `${points.slice(0, TITLE_LIMIT - 1).join('')}…` : title;
}

// The model and the effort of a session, for its row: a model is 1 to 64 code points with no control character, and an effort
// matches ^[a-z][a-z0-9-]*$ in 1 to 16. Any other value gives '', and the row has no such field.
const CONTROL_CHAR = /[\x00-\x1f\x7f-\x9f]/g;
export function rowModelValue(value) {
  if (typeof value !== 'string') return '';
  const text = value.replace(CONTROL_CHAR, '');
  const points = [...text].length;
  return points >= 1 && points <= 64 ? text : '';
}
export function rowEffortValue(value) {
  return typeof value === 'string' && value.length <= 16 && /^[a-z][a-z0-9-]*$/.test(value) ? value : '';
}

// The short host name, safe for a card label.
export function localMachineName(hostName = os.hostname()) {
  return String(hostName || '').split('.')[0].replace(/[^A-Za-z0-9_-]/g, '').slice(0, 32) || 'This PC';
}

// Contract H2: a PC can take a phone message with no member when a Desktop source is enabled, or an OpenCode source is
// enabled and its Bridge is installed. Contract H3: the same goes for a Codex source whose Bridge is installed. The Desktop
// term stands alone.
export const phoneMessageSource = (sources, bridgeCovered, codexCovered, agyCovered, piCovered) =>
  (sources || []).some((source) => source.enabled && source.provider === 'claude-desktop-code')
  || ((sources || []).some((source) => source.enabled && source.provider === 'opencode') && bridgeCovered === true)
  || ((sources || []).some((source) => source.enabled && source.provider === 'codex') && codexCovered === true)
  // An agy-only PC needs the installed agy Bridge bundle, and a Pi-only PC the installed ASB Pi extension.
  || ((sources || []).some((source) => source.enabled && source.provider === 'antigravity') && agyCovered === true)
  || ((sources || []).some((source) => source.enabled && source.provider === 'pi') && piCovered === true);

export function switchboardRefreshInterval(dashboard) {
  return dashboard.threads?.some((row) => !row.archived && isSwitchboardRoot(row) && row.state === 'working') ? 2_000 : 5_000;
}

export function switchboardWatchPaths({ homeDir = os.homedir(), appDir = defaultClaudeAppDir(),
  codexDir = path.join(homeDir, '.codex'), projectsDir = path.join(homeDir, '.claude', 'projects'),
  openCodeDir = path.join(process.env.XDG_DATA_HOME || path.join(homeDir, '.local', 'share'), 'opencode'),
  agyDir = path.join(process.env.XDG_STATE_HOME || path.join(homeDir, '.local', 'state'), 'asb', 'agy'),
  piDir = piSessionsDir({ homeDir }), piLiveDir = piRecordsDir(process.env, homeDir), mcodeDir = mcodeDataDir({ homeDir }) } = {}) {
  const directoryOrFile = (pattern) => (filename, event) => !filename || pattern.test(path.basename(filename))
    || (event === 'rename' && !path.extname(path.basename(filename)));
  return [
    { path: codexDir, source: 'codex', acceptEvent: (filename) => !filename
      || /^(state_\d+\.sqlite(?:-wal)?|session_index\.jsonl|\.codex-global-state\.json|sessions)$/.test(filename) },
    { path: path.join(codexDir, 'sessions'), source: 'codex', recursive: true,
      acceptEvent: directoryOrFile(/^rollout-.*\.jsonl$/) },
    { path: path.join(codexDir, 'plugin-state', 'asb-bridge'), source: 'codex', recursive: true, optional: true,
      acceptEvent: directoryOrFile(/\.sqlite(?:-wal)?$/) },
    // A PC with only Claude Code CLI has no Claude app folder.
    { path: path.join(appDir, 'claude-code-sessions'), source: 'claude', recursive: true, optional: true,
      acceptEvent: directoryOrFile(/^local_.*\.json$/) },
    { path: path.join(appDir, 'Cache', 'Cache_Data'), source: 'claude', optional: true,
      acceptEvent: (filename, event) => isClaudeRemoteCacheEvent(path.join(appDir, 'Cache', 'Cache_Data'), filename, event) },
    { path: path.join(appDir, 'logs'), source: 'claude', optional: true,
      acceptEvent: (filename) => !filename || filename === 'main.log' },
    { path: projectsDir, source: 'claude', recursive: true, acceptEvent: directoryOrFile(/\.jsonl$/) },
    { path: path.join(path.dirname(projectsDir), 'sessions'), source: 'claude', optional: true,
      acceptEvent: directoryOrFile(/^[1-9][0-9]*\.json$/) },
    { path: openCodeDir, source: 'opencode', optional: true,
      acceptEvent: (filename) => !filename || /^opencode\.db(?:-wal)?$/.test(filename) },
    { path: agyDir, source: 'antigravity', optional: true,
      acceptEvent: (filename) => !filename || /^[0-9a-f-]{36}\.(?:json|title)$/i.test(filename) },
    { path: piDir, source: 'pi', recursive: true, optional: true, acceptEvent: directoryOrFile(/\.jsonl$/) },
    { path: piLiveDir, source: 'pi', optional: true, acceptEvent: (filename) => !filename || /^[A-Za-z0-9_-]{1,128}\.json$/.test(filename) },
    { path: path.join(mcodeDir, 'v2', 'sqlite'), source: 'mcode', optional: true,
      acceptEvent: (filename) => !filename || /^runtime-state\.sqlite(?:-wal)?$/.test(filename) },
  ];
}

export function isSwitchboardRoot(thread) {
  return !thread.isSubagent && !thread.sideChat && !['subagent', 'guardian_review'].includes(thread.threadSource);
}

// A pending Claude tool with a known time is current for six hours only.
function pendingToolStale(thread, nowMs) {
  const pendingAt = Number(thread.pendingToolAtMs || 0);
  return pendingAt > 0 && nowMs - pendingAt > ACTIVITY_WINDOW_MS;
}

export function switchboardStatus(thread, nowMs = Date.now()) {
  if (thread.source === 'claude-remote-cache') return claudeRemoteStatus(thread, nowMs);
  if (thread.source === 'agy-cli' && thread.agyStatus) return thread.agyStatus;
  if (thread.source === 'pi' && thread.piStatus) return thread.piStatus;
  if (thread.source === 'mcode' && thread.mcodeStatus) return thread.mcodeStatus;
  const questionAt = Number(thread.latestBlockingQuestionAtMs || 0);
  if (thread.userQuestionBlocking && questionAt >= Number(thread.latestLifecycleAtMs || 0)
    && nowMs - questionAt <= ACTIVITY_WINDOW_MS) {
    return { state: 'waiting', reason: 'The current tool is waiting for an answer.' };
  }
  if ((thread.awaitingPermission || thread.pendingToolCount) && !thread.questionNonBlocking && !pendingToolStale(thread, nowMs)) {
    return { state: 'waiting', reason: !thread.liveWaitingFor ? 'A user action is required.'
      : thread.liveWaitingFor === 'input needed' ? 'Claude waits for your answer.' : 'Claude waits for your permission.' };
  }
  if (thread.groupChildWaiting) return { state: 'waiting', reason: 'A linked child is waiting for an answer.' };
  if (thread.cliNoTranscript) return { state: 'idle', reason: 'The CLI session has no task yet.' };
  if (thread.lifecycleRunning === false) return { state: 'idle', reason: 'The last task ended.' };
  if (thread.lifecycleRunning === true) {
    if (thread.cliProcessEnded) return { state: 'unknown', reason: 'The Claude Code process ended during a task.', processEnded: true };
    const activityAtMs = Number(thread.agentActivityAtMs ?? thread.latestLifecycleAtMs);
    return activityAtMs > 0 && nowMs - activityAtMs <= ACTIVITY_WINDOW_MS
      ? { state: 'working', reason: 'The local log has an open task.' }
      : { state: 'unknown', reason: 'The last task has no recent signal.' };
  }
  if (thread.childWorkUnknown) return { state: 'unknown', reason: 'A linked child has no current task signal.' };
  const userAt = Number(thread.latestUserMessageAtMs || 0);
  const finalAt = Number(thread.latestAgentFinalAtMs || 0);
  if (finalAt && finalAt >= userAt) return { state: 'idle', reason: 'The last response ended.' };
  if (thread.provider === 'claude-desktop-code' && userAt > finalAt
    && nowMs - Number(thread.transcriptActivityAtMs || 0) <= ACTIVITY_WINDOW_MS) {
    return { state: 'working', reason: 'The local transcript has an open request.' };
  }
  return { state: 'unknown', reason: 'No current task signal is available.' };
}

function codexGroupLifecycle(thread, byId, nowMs) {
  if (!['codex', 'codex-cli'].includes(thread.provider)) return thread;
  const children = thread.descendantThreadIds.map((id) => byId.get(id))
    .filter((child) => child && !child.archived && ['codex', 'codex-cli'].includes(child.provider));
  if (!children.length) return thread;
  const work = [thread, ...children];
  const active = work.filter((member) => member.lifecycleRunning === true);
  const recent = active.filter((member) => Number(member.agentActivityAtMs || member.latestLifecycleAtMs) > 0
    && nowMs - Number(member.agentActivityAtMs || member.latestLifecycleAtMs) <= ACTIVITY_WINDOW_MS);
  const starts = recent.map((member) => Number(member.agentStartedAtMs || 0)).filter((value) => value > 0);
  const blocked = (member) => member.userQuestionBlocking
    && Number(member.latestBlockingQuestionAtMs || 0) >= Number(member.latestLifecycleAtMs || 0)
    && nowMs - Number(member.latestBlockingQuestionAtMs || 0) <= ACTIVITY_WINDOW_MS;
  const blockedChildren = children.filter(blocked);
  const expirySignals = [...recent.map((member) => Number(member.agentActivityAtMs || member.latestLifecycleAtMs)),
    ...blockedChildren.map((member) => Number(member.latestBlockingQuestionAtMs || 0))];
  const unknown = children.some((child) => child.lifecycleRunning == null);
  const latestEnd = work.filter((member) => member.lifecycleRunning === false)
    .sort((a, b) => Number(b.latestLifecycleAtMs || 0) - Number(a.latestLifecycleAtMs || 0))[0];
  const lastEnded = work.map((member) => ({
    atMs: Number(member.latestTaskEndedAtMs || (member.lifecycleRunning === false ? member.latestLifecycleAtMs : 0) || 0),
    kind: member.latestTaskEndKind || (member.lifecycleRunning === false ? member.latestLifecycleKind : ''),
  })).filter((end) => end.atMs).sort((a, b) => b.atMs - a.atMs)[0];
  const groupEnded = !unknown && lastEnded && active.every((member) => {
    const start = Number(member.latestTaskStartedAtMs || member.agentStartedAtMs || 0);
    const linkedStart = member === thread || member.latestTaskEndedAtMs ? start
      : Math.min(Number(member.createdAtMs || 0), start);
    return linkedStart > lastEnded.atMs;
  });
  return { ...thread,
    lifecycleRunning: active.length ? true : unknown ? undefined : thread.lifecycleRunning,
    childWorkUnknown: unknown,
    groupChildWaiting: blockedChildren.length > 0 && !recent.some((member) => !blocked(member)),
    awaitingUserInput: work.some((member) => member.awaitingUserInput),
    latestUserQuestionAtMs: Math.max(0, ...work.filter((member) => member.awaitingUserInput).map((member) => Number(member.latestUserQuestionAtMs || 0))),
    // A Codex subagent is a child thread: count the unarchived descendants with a running turn and activity in the 6-hour window.
    // `groupStatusActivityAtMs` rechecks the row when the oldest of them leaves the window.
    ...(recent.some((member) => member !== thread) ? { backgroundAgents: recent.filter((member) => member !== thread).length } : {}),
    agentStartedAtMs: starts.length ? Math.min(...starts) : 0,
    agentActivityAtMs: active.length ? Math.max(...active.map((member) => Number(member.agentActivityAtMs || member.latestLifecycleAtMs || 0))) : 0,
    groupStatusActivityAtMs: expirySignals.length ? Math.min(...expirySignals) : 0,
    groupTaskEndedAtMs: groupEnded ? lastEnded.atMs : 0,
    groupTaskEndKind: groupEnded ? lastEnded.kind : '',
    latestLifecycleKind: active.length || unknown ? 'task_started' : latestEnd?.latestLifecycleKind || '',
    latestLifecycleAtMs: active.length || unknown ? thread.latestLifecycleAtMs : latestEnd?.latestLifecycleAtMs || 0,
    groupCompletionAtMs: active.length || unknown || ['turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled', 'failed'].includes(latestEnd?.latestLifecycleKind) ? 0
      : Math.max(0, ...work.map((member) => Math.max(member.latestLifecycleKind === 'task_complete' ? Number(member.latestLifecycleAtMs || 0) : 0,
        Number(member.latestAgentFinalAtMs || 0)))),
  };
}

// Newest sent row time first, then the row ID: two scans with the same sent values give the same order.
export const byRowTime = (a, b) => b.updatedAtMs - a.updatedAtMs || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

// The same keys with equal values. `same(key, x, y)` compares two values that are not equal.
function sameFields(a, b, same) {
  let count = 0;
  for (const key in a) {
    count += 1;
    const x = a[key], y = b[key];
    if (x === y ? x === undefined && !(key in b) : !same(key, x, y)) return false;
  }
  for (const key in b) count -= 1;
  return count === 0;
}
const plainObject = (value) => Boolean(value) && typeof value === 'object' && Object.getPrototypeOf(value) === Object.prototype;
// Arrays with the same items: equal values, or plain objects with the same keys and equal values (for example, the incoming messages).
const sameItems = (a, b) => Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((x, index) => x === b[index]
  || plainObject(x) && plainObject(b[index]) && sameFields(x, b[index], () => false));
const sameRowThread = (a, b) => a[AGY_TRANSCRIPT_PATH] === b[AGY_TRANSCRIPT_PATH] && a[PI_SESSION_FILE] === b[PI_SESSION_FILE]
  && a[MCODE_HISTORY_FILE] === b[MCODE_HISTORY_FILE] && sameFields(a, b, (key, x, y) => sameItems(x, y));

// The non-enumerable fields of a row, for its copies.
function hiddenFields(row) {
  const fields = {};
  for (const symbol of Object.getOwnPropertySymbols(row)) fields[symbol] = Object.getOwnPropertyDescriptor(row, symbol);
  return fields;
}

// The times at which the rules of one row can change with no input change: the six-hour windows, the child end grace,
// the approval check, the next Monitor deadline, and the limit reset. `nextStatusCheckAtMs` is the earliest of all rows.
function rowStatusTimes(thread, row) {
  return [thread.latestBlockingQuestionAtMs, thread.groupStatusActivityAtMs, thread.pendingToolAtMs,
    thread.source === 'claude-remote-cache' ? thread.remoteObservedAtMs : 0,
    thread.lifecycleRunning === true ? thread.agentActivityAtMs ?? thread.latestLifecycleAtMs : 0,
    thread.provider === 'claude-desktop-code' && thread.lifecycleRunning == null ? thread.transcriptActivityAtMs : 0]
    .map((value) => Number(value || 0) + ACTIVITY_WINDOW_MS + 1)
    .concat(Number(thread.childEndGraceAtMs || 0) + 1, Number(thread.approvalCheckAtMs || 0) + 1, Number(thread.cliProcessCheckAtMs || 0) + 1,
      Number(thread.backgroundCheckAtMs || 0) + 1, row.limitResetsAtMs);
}

// `workingStarts` is the engine's map of row ID -> the row time of the first scan in which the row was Working.
// `rowCache` is the engine's map of row ID -> the last built row: a row whose thread fields and machine are the same, and whose status
// times did not pass, is a copy of that row. A kept Working row keeps its `workingStarts` entry, because each scan since its build kept it
// Working. With no cache, each row is built.
export function buildSwitchboardDashboard(threads, providers = [], nowMs = Date.now(),
  machine = { machineId: '', machineName: localMachineName() }, workingStarts = new Map(), rowCache = null, opencodePrograms = null,
  runeScheme = null) {
  const normalizedThreads = normalizeDashboardThreads(threads);
  const byId = new Map(normalizedThreads.map((thread) => [thread.id, thread]));
  const roots = normalizedThreads.filter(isSwitchboardRoot).map((thread) => codexGroupLifecycle(thread, byId, nowMs));
  const keptRows = new Map();
  const statusTimes = new Map();
  const board = {
    generatedAtMs: nowMs,
    providers,
    threads: roots.map((thread) => {
      // A next-step card holds a live flag that a scan reads again: such a row is built at each scan, never reused. Its own switch
      // (the answer switch) is read at the reply text time (src/asb-server.mjs), so the flag never holds text in a cached list.
      const nextStep = thread.provider === 'claude-desktop-code' && thread.source !== 'claude-remote-cache' && thread.surface !== 'cli'
        && thread.awaitingUserInput && !pendingToolStale(thread, nowMs) ? nextStepQuestion(thread) : null;
      const kept = nextStep ? undefined : rowCache?.get(thread.id);
      // A remote cache row has a clock skew rule with no status time, so it is always built.
      // The copy ends 1 ms before the earliest status time, so a time with a fraction of a millisecond cannot keep a row past a rule change.
      if (kept && thread.source !== 'claude-remote-cache' && nowMs >= kept.builtAtMs && nowMs + 1 < kept.validUntilMs
        && kept.machineId === machine.machineId && kept.machineName === machine.machineName && kept.runeScheme === runeScheme
        && sameRowThread(kept.thread, thread)) {
        keptRows.set(thread.id, kept);
        statusTimes.set(thread.id, kept.statusTimes);
        return Object.defineProperties({ ...kept.row }, kept.hidden);
      }
      const isCodex = ['codex', 'codex-cli'].includes(thread.provider);
      const externalId = thread.externalId || thread.id;
      const validCodex = isCodex && UUID.test(externalId);
      const validClaude = thread.provider === 'claude-desktop-code'
        && String(thread.externalId).startsWith('local_') && UUID.test(String(thread.externalId).slice(6));
      const appDeepLink = validCodex ? `codex://threads/${externalId}`
        : validClaude ? `claude://code/continue?session=${encodeURIComponent(thread.externalId)}`
          : thread.provider === 'claude-desktop-code' && thread.source === 'claude-remote-cache'
            ? claudeRemoteDeepLink(thread.externalId) : '';
      const surface = isCodex ? (CODEX_CLI_SOURCES.includes(String(thread.source).toLowerCase()) ? 'cli' : 'app')
        : thread.surface === 'cli' ? 'cli' : 'app';
      // A CLI session or a session on another machine shows as a card but never opens from ASB.
      const viewOnly = surface === 'cli' || thread.remote === true;
      const focusable = ['antigravity', 'pi', 'mcode'].includes(thread.provider) && thread.canFocus === true && thread.remote !== true;
      const kittyRow = thread.provider === 'opencode' && openCodeKittyRow(thread, opencodePrograms);
      // A session that runs in a terminal now focuses its kitty window. Every other local row opens in the OpenCode app (or Rune) when a
      // handler exists, and a new kitty window only when no app can open it.
      const opensInKitty = kittyRow && (thread.inTerminal === true || !openCodeRuneRow(thread, runeScheme));
      const opensInRune = thread.provider === 'opencode' && !opensInKitty && openCodeRuneRow(thread, runeScheme);
      const status = switchboardStatus(thread, nowMs);
      const startedAtMs = Number(thread.lifecycleRunning === true ? thread.agentStartedAtMs
        : thread.provider === 'claude-desktop-code' ? thread.latestUserMessageAtMs : 0);
      const lastOutcome = status.state !== 'idle' ? '' : STOPPED_KINDS.includes(thread.latestLifecycleKind) ? 'stopped'
        : Number(thread.limitStoppedAtMs) > 0 || Number(thread.limitResetsAtMs) > 0 ? 'limit'
          : thread.latestLifecycleKind === 'failed' ? 'failed' : '';
      const updatedAtMs = Number(thread.groupUpdatedAtMs || thread.updatedAtMs || 0);
      const workingSinceMs = status.state === 'working' && Number.isFinite(startedAtMs) ? Math.max(0, startedAtMs) : 0;
      if (status.state === 'working' && !workingStarts.has(thread.id)) workingStarts.set(thread.id, updatedAtMs);
      const model = rowModelValue(thread.model), effort = rowEffortValue(thread.reasoningEffort);
      const row = {
        id: thread.id,
        externalId,
        ...(thread.sourceId ? { sourceId: thread.sourceId, sourceLabel: thread.sourceLabel, sourceName: thread.sourceName,
          sourceNumber: thread.sourceNumber, sourceCount: thread.sourceCount, sourceColor: thread.sourceColor,
          sourceShowMarker: thread.sourceShowMarker } : {}),
        provider: isCodex ? 'codex' : thread.provider,
        providerLabel: isCodex ? (surface === 'cli' ? 'Codex CLI' : 'Codex') : thread.provider === 'opencode' ? 'OpenCode'
          : thread.provider === 'antigravity' ? 'Antigravity CLI' : thread.provider === 'pi' ? 'Pi'
            : thread.provider === 'mcode' ? 'MiniMax Code' : surface === 'cli' ? 'Claude Code CLI' : 'Claude Desktop Code',
        surface,
        machineId: machine.machineId,
        machineName: machine.machineName,
        remote: false,
        globalId: machine.machineId ? `${machine.machineId}:${thread.id}` : '',
        remoteCache: thread.source === 'claude-remote-cache',
        title: capTitle(thread.title || 'Untitled session'),
        // Absent, never empty, when the source does not know them: the phone shows them in the chat bar only.
        ...(model ? { model } : {}),
        ...(effort ? { effort } : {}),
        cwd: thread.cwd || '',
        projectName: thread.cwd ? path.basename(thread.cwd) || thread.cwd
          : thread.source === 'claude-remote-cache' ? thread.projectName || 'No project' : 'No project',
        archived: Boolean(thread.archived),
        // A working row changes its last event time each scan; its turn start keeps the list tag.
        updatedAtMs: status.state !== 'working' ? updatedAtMs : workingSinceMs > 0 ? workingSinceMs : workingStarts.get(thread.id),
        subagentCount: Number(thread.subagentCount || 0),
        // Counts only, present only when 1 or more: the shell commands and subagents that the session runs in the background now.
        ...(!isCodex && thread.backgroundCommands > 0 ? { backgroundCommands: thread.backgroundCommands } : {}),
        ...(thread.backgroundAgents > 0 ? { backgroundAgents: thread.backgroundAgents } : {}),
        ...status,
        workingSinceMs,
        nativeUnread: thread.source === 'claude-remote-cache' && status.state === 'unknown' ? null : thread.nativeUnread ?? null,
        readStatus: thread.source === 'claude-remote-cache' && status.state === 'unknown' ? 'unknown' : thread.readStatus || 'unknown',
        questionPending: Boolean(thread.awaitingUserInput) && !pendingToolStale(thread, nowMs),
        // A permission wait that the reader knows (past its grace) asks for action also while a question is pending.
        actionRequired: status.state === 'waiting' && (thread.source === 'claude-remote-cache'
          || (thread.pendingTools || []).some((tool) => !isClaudeQuestionTool(tool))
          || (thread.awaitingPermission && (!thread.awaitingUserInput || Boolean(thread[PERMISSION_WAIT])))),
        lastOutcome,
        // A process end counts from the last transcript activity, as the process check does.
        failedAtMs: status.processEnded ? Number(thread.transcriptActivityAtMs || 0)
          : ['failed', 'limit'].includes(lastOutcome) ? Number(thread.latestLifecycleAtMs || 0) : 0,
        completionAtMs: lastOutcome === 'limit' ? 0 : thread.groupCompletionAtMs ?? (['turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled', 'failed'].includes(thread.latestLifecycleKind) ? 0
          : Math.max(thread.latestLifecycleKind === 'task_complete' ? Number(thread.latestLifecycleAtMs || 0) : 0,
            Number(thread.latestAgentFinalAtMs || 0))),
        // A live agy, Pi, or mcode row whose kitty passed rule 2 opens by a focus of its kitty window (Pi and mcode on Windows: their
        // Windows Terminal window); the kitty data stays in the record.
        // A local OpenCode row on Linux with kitty and opencode on PATH opens in a new kitty window.
        canOpen: focusable || opensInKitty || opensInRune || !viewOnly && Boolean(appDeepLink) && thread.sourceCanOpen !== false,
        ...(focusable ? { canFocus: true } : {}),
        // A local agy question with no answer form on its kitty screen: the phone and the board show why it cannot answer.
        ...(thread.provider === 'antigravity' && thread.remote !== true && typeof thread.questionUnavailable === 'string'
          ? { questionUnavailable: thread.questionUnavailable } : {}),
        ...(opensInKitty ? { opensInKitty: true } : {}),
        ...(opensInRune ? { opensInRune: true } : {}),
        ...(thread.inTerminal === true ? { inTerminal: true } : {}),
        ...(thread.provider === 'opencode' && thread.inRune && !thread.inTerminal && !thread.archived && !thread.remote ? { inRune: true } : {}),
        ...(kittyRow && opensInRune && !thread.inRune ? { openChoice: true } : {}),
        ...(thread.terminalPid !== undefined ? { [TERMINAL_PID]: thread.terminalPid } : {}),
        appDeepLink: viewOnly ? '' : appDeepLink,
      };
      // A usage limit stopped the session, and its reset is still in the future.
      const limit = Number(thread.limitResetsAtMs || 0);
      row.limitResetsAtMs = limit > nowMs && status.state !== 'working' && !(status.state === 'waiting' && row.actionRequired) ? limit : 0;
      Object.defineProperty(row, QUESTION_AT, { value: Number(thread.latestUserQuestionAtMs || 0) });
      // The first pending question with a kept text in `pendingTools` order (finishClaudeSignals sorts it newest first); a wrap-up question has none.
      const questionText = row.questionPending && (thread.pendingTools || []).find((tool) => isClaudeQuestionTool(tool) && typeof tool.question === 'string' && tool.question)?.question;
      if (questionText) Object.defineProperty(row, QUESTION_TEXT, { value: questionText });
      // With a question pending too, the time of the action alone (its permission wait or other pending tools), so a mute and the
      // read mark judge each kind by its own time. Writable: the engine sets the time of a held phone approval (`loadDashboard`).
      const actionAtMs = thread.awaitingUserInput ? Math.max(Number(thread.permissionAtMs || 0), ...(thread.pendingTools || [])
        .filter((tool) => !isClaudeQuestionTool(tool)).map((tool) => Number(tool.signalAtMs || 0))) : 0;
      Object.defineProperty(row, ACTION_AT, { value: actionAtMs || Number(thread.pendingToolAtMs || 0), writable: true });
      Object.defineProperty(row, DISCARD_TASK, { value: status.processEnded ? { atMs: row.failedAtMs, kind: 'failed',
        rootStart: Number(thread.latestTaskStartedAtMs || thread.agentStartedAtMs || 0), rootEnd: row.failedAtMs } : {
        atMs: thread.groupTaskEndedAtMs ?? Number(thread.latestTaskEndedAtMs || (thread.lifecycleRunning === false ? thread.latestLifecycleAtMs : 0)
          || row.completionAtMs || row.failedAtMs || 0),
        kind: lastOutcome === 'limit' ? 'failed' : thread.groupTaskEndKind ?? (thread.latestTaskEndKind || (thread.lifecycleRunning === false ? thread.latestLifecycleKind : '')
          || (row.failedAtMs ? 'failed' : row.completionAtMs ? 'task_complete' : '')),
        rootStart: Number(thread.latestTaskStartedAtMs || thread.agentStartedAtMs || 0),
        rootEnd: Number(thread.latestTaskEndedAtMs || (thread.lifecycleRunning === false ? thread.latestLifecycleAtMs : 0) || 0),
      } });
      if (thread.sourceDataDir) Object.defineProperty(row, SOURCE_DIR, { value: thread.sourceDataDir });
      if (thread.cliSharedSource) Object.defineProperty(row, SHARED_CLI, { value: true });
      // Only this engine's reference binder reads these IDs; row JSON (dashboard API, phone, members) never has them.
      if (thread.provider === 'claude-desktop-code' && thread.source !== 'claude-remote-cache') Object.defineProperty(row, CLI_SESSION_IDS,
        { value: [thread.cliSessionId, ...(thread.priorCliSessionIds || [])].filter((id) => typeof id === 'string' && id) });
      if (thread.source === 'claude-desktop-code') Object.defineProperty(row, WAKE_LAUNCH,
        { value: { permissionMode: String(thread.permissionMode || ''), model: String(thread.model || '') } });
      // Contract H1: a reader exists for a Desktop app row and a Claude Code CLI row; the phone shows Chat for those (v2.1 item 5).
      // A shared-source CLI row keeps `unsupported` for send below, but its transcript is one file: chat still reads it.
      // Contract H2: a local OpenCode row has a reader too (its own database); a member row is set by the merge. Contract H3:
      // a local Codex row has a reader while its rollout can be resolved (its own log, not a remote cache); a `.zst` rollout
      // keeps the flag (the reader streams it) and a missing log gives none. A local Antigravity CLI (agy) row with a checked
      // transcript path has a reader too (`src/agy-chat.mjs`).
      const agyTranscript = thread.provider === 'antigravity' && thread.remote !== true && !thread.remoteCache
        && thread.source !== 'claude-remote-cache' && typeof thread[AGY_TRANSCRIPT_PATH] === 'string' && thread[AGY_TRANSCRIPT_PATH]
        ? thread[AGY_TRANSCRIPT_PATH] : '';
      if (agyTranscript) Object.defineProperty(row, AGY_TRANSCRIPT_PATH, { value: agyTranscript });
      const piFile = thread.provider === 'pi' && thread.remote !== true && !thread.remoteCache
        && typeof thread[PI_SESSION_FILE] === 'string' && thread[PI_SESSION_FILE] ? thread[PI_SESSION_FILE] : '';
      if (piFile) Object.defineProperty(row, PI_SESSION_FILE, { value: piFile });
      if (piFile && thread.live === true) Object.defineProperty(row, PI_LIVE, { value: true });
      const mcodeFile = thread.provider === 'mcode' && thread.remote !== true && !thread.remoteCache
        && typeof thread[MCODE_HISTORY_FILE] === 'string' && thread[MCODE_HISTORY_FILE] ? thread[MCODE_HISTORY_FILE] : '';
      if (mcodeFile) Object.defineProperty(row, MCODE_HISTORY_FILE, { value: mcodeFile });
      if (row[CLI_SESSION_IDS]?.length) row.chat = true;
      else if (thread.provider === 'opencode' && thread.remote !== true) row.chat = true;
      else if (isCodex && thread.remote !== true && !thread.archived && thread.source !== 'claude-remote-cache'
        && typeof thread.rolloutPath === 'string' && thread.rolloutPath) row.chat = true;
      else if (agyTranscript || piFile || mcodeFile) row.chat = true;
      if (nextStep) Object.defineProperty(row, NEXT_STEP, { value: nextStep, configurable: true, writable: true });
      if (nextStep && (thread.pendingTools || []).some((tool) => tool.tool === 'AskUserQuestion' && !String(tool.id).startsWith('wrap-up:'))) {
        Object.defineProperty(row, REAL_QUESTION, { value: true });
      }
      if (row[CLI_SESSION_IDS] && row.questionPending && (thread.pendingTools || []).some((tool) => tool.tool === 'AskUserQuestion')) {
        Object.defineProperty(row, QUESTION_SESSIONS, { value: row[CLI_SESSION_IDS] });
      }
      if (row[CLI_SESSION_IDS] && thread[PERMISSION_WAIT]) Object.defineProperty(row, APPROVAL_SESSIONS, { value: row[CLI_SESSION_IDS] });
      // The registry has one wait field, so a question wait can hide an open permission dialog of the same session.
      if (row[CLI_SESSION_IDS] && thread.liveWaitingFor === 'input needed') Object.defineProperty(row, QUESTION_WAIT_SESSIONS, { value: row[CLI_SESSION_IDS] });
      if (thread.provider === 'opencode' && thread[OPENCODE_APPROVAL_WAIT]) Object.defineProperty(row, OPENCODE_APPROVAL_SESSIONS, { value: [thread.externalId] });
      if (thread.provider === 'opencode' && thread[OPENCODE_QUESTION_WAIT]) Object.defineProperty(row, OPENCODE_QUESTION_SESSIONS, { value: [thread.externalId] });
      const times = rowStatusTimes(thread, row);
      statusTimes.set(thread.id, times);
      // The kept row is a copy, so that the engine's in-place changes do not reach it.
      if (rowCache) keptRows.set(thread.id, { thread, row: { ...row }, hidden: hiddenFields(row), statusTimes: times, builtAtMs: nowMs,
        validUntilMs: Math.min(...times.filter((value) => value > nowMs)), machineId: machine.machineId, machineName: machine.machineName,
        runeScheme });
      return row;
    }).sort(byRowTime),
  };
  if (rowCache) {
    rowCache.clear();
    for (const [id, entry] of keptRows) rowCache.set(id, entry);
  }
  const working = new Set(board.threads.filter((row) => row.state === 'working').map((row) => row.id));
  for (const id of workingStarts.keys()) if (!working.has(id)) workingStarts.delete(id);
  let nextStatusCheckAtMs = Infinity;
  for (const times of statusTimes.values()) for (const value of times) if (value > nowMs && value < nextStatusCheckAtMs) nextStatusCheckAtMs = value;
  for (const thread of normalizedThreads) {
    const recentUntil = thread.source === 'claude-cli' ? Number(thread.transcriptActivityAtMs || thread.updatedAtMs || 0) + 7 * 24 * 60 * 60 * 1000 + 1 : 0;
    if (recentUntil > nowMs) nextStatusCheckAtMs = Math.min(nextStatusCheckAtMs, recentUntil);
    for (const message of thread.incomingMessages || []) for (const deadline of [message.atMs - 5_000, message.atMs + SESSION_MESSAGE_WINDOW_MS + 1]) {
      if (deadline > nowMs) nextStatusCheckAtMs = Math.min(nextStatusCheckAtMs, deadline);
    }
  }
  Object.defineProperty(board, 'nextStatusCheckAtMs', { value: nextStatusCheckAtMs, configurable: true });
  board.refreshIntervalMs = switchboardRefreshInterval(board);
  board.messages = resolveSessionMessages(normalizedThreads, board.threads,
    { sinceMs: nowMs - SESSION_MESSAGE_WINDOW_MS, untilMs: nowMs + 5_000 });
  Object.defineProperty(board, MESSAGE_KEYS, { value: board.messages[MESSAGE_KEYS] });
  return board;
}

// The native message keys of each row and the incoming messages whose sender is not a local key, for the machine group.
export function sessionMessageKeys(dashboard) {
  return dashboard?.[MESSAGE_KEYS] || { keysByRow: new Map(), ambiguous: [], unresolved: [] };
}

const USAGE_ROW_APPS = { codex: 'codex', 'claude-desktop-code': 'claude', opencode: 'opencode', pi: 'pi', mcode: 'mcode' };
// The Usage session titles (activity contract 2.3): (app, native session ID) -> the title of the local row of that app and
// session ID, or ''. Rows only: no transcript text becomes a title.
export function usageSessionTitles(board) {
  const lookup = rowKeyLookup(board);
  const rows = new Map((board?.threads || []).filter((row) => !row.remote).map((row) => [row.id, row]));
  return (app, id) => {
    const row = rows.get(lookup.get(id));
    return row && USAGE_ROW_APPS[row.provider] === app ? String(row.title || '') : '';
  };
}

// The native session key -> row ID map of [key, row ID] pairs, in order. A key of two rows maps to null, and stays null.
export function sessionKeyLookup(pairs) {
  const lookup = new Map();
  for (const [key, rowId] of pairs) if (key) lookup.set(key, lookup.has(key) && lookup.get(key) !== rowId ? null : rowId);
  return lookup;
}

// Maps the native session IDs of the sources to row IDs, and returns only row ID pairs and times.
export function resolveSessionMessages(threads, rows, { sinceMs, untilMs }) {
  const rowIds = new Set(rows.map((row) => row.id));
  const rowOf = (thread) => rowIds.has(thread.id) ? thread.id : rowIds.has(thread.hostThreadId) ? thread.hostThreadId : '';
  const pairs = [];
  const add = (key, rowId) => pairs.push([key, rowId]);
  const addBridge = (alias, rowId) => {
    const token = typeof alias === 'string' ? alias.match(BRIDGE_ALIAS)?.[1] : '';
    if (token) for (const prefix of ['session', 'cse']) add(`bridge:${prefix}_${token}`, rowId);
  };
  for (const thread of threads) {
    const rowId = rowOf(thread);
    if (!rowId) continue;
    const externalId = String(thread.externalId || thread.id || '');
    add(externalId, rowId);
    if (thread.provider === 'opencode') add(opencodeBridgeId(externalId), rowId);
    if (thread.provider === 'mcode') add(mcodeBridgeId(externalId), rowId);
    if (thread.provider !== 'claude-desktop-code') continue;
    if (thread.source === 'claude-remote-cache') { addBridge(externalId, rowId); continue; }
    add(String(thread.cliSessionId || ''), rowId);
    for (const id of Array.isArray(thread.priorCliSessionIds) ? thread.priorCliSessionIds : []) add(String(id || ''), rowId);
    for (const alias of Array.isArray(thread.bridgeSessionIds) ? thread.bridgeSessionIds : []) addBridge(alias, rowId);
  }
  const lookup = sessionKeyLookup(pairs);
  const messages = new Map();
  const unresolved = new Map();
  for (const thread of threads) {
    if (!Array.isArray(thread.incomingMessages)) continue;
    const to = rowOf(thread);
    for (const message of to ? thread.incomingMessages : []) {
      const key = String(message?.from || '');
      const from = lookup.get(key);
      const atMs = Number(message?.atMs);
      if (!(atMs >= sinceMs && atMs <= untilMs)) continue;
      // A sender that is not a local key can be a session on another machine.
      if (from === undefined && key) unresolved.set(`${key}\0${to}\0${atMs}`, { to, from: key, atMs });
      if (!from || from === to) continue;
      messages.set(`${from}\0${to}\0${atMs}`, { from, to, atMs });
    }
  }
  const keysByRow = new Map();
  for (const [key, rowId] of lookup) if (rowId) keysByRow.set(rowId, [...(keysByRow.get(rowId) || []), key]);
  const result = sortSessionMessages([...messages.values()]);
  const ambiguous = [...lookup].filter(([, rowId]) => rowId === null).map(([key]) => key);
  Object.defineProperty(result, MESSAGE_KEYS, { value: { keysByRow, ambiguous, unresolved: [...unresolved.values()] } });
  return result;
}

// Sorted by time, then sender and receiver row IDs; the newest 50.
export function sortSessionMessages(messages) {
  return messages.sort((a, b) => a.atMs - b.atMs || (a.from < b.from ? -1 : a.from > b.from ? 1 : 0)
    || (a.to < b.to ? -1 : a.to > b.to ? 1 : 0)).slice(-MAX_SESSION_MESSAGES);
}

function sourceCacheScope(source) {
  return source.provider !== 'claude-desktop-code' ? source.dataDir
    : `${source.dataDir}\0${source.projectsDir || path.join(os.homedir(), '.claude', 'projects')}`;
}

function retainSourceCaches(sources) {
  const enabled = sources.filter((source) => source.enabled);
  // OpenCode rows read their receiver databases through the Codex bridge message cache, with the OpenCode source scope.
  retainCodexDataScopes(enabled.filter((source) => source.provider === 'codex' || source.provider === 'opencode').map(sourceCacheScope));
  retainOpenCodeDataScopes(enabled.filter((source) => source.provider === 'opencode').map(sourceCacheScope));
  retainClaudeDataSources(enabled.filter((source) => source.provider === 'claude-desktop-code').map((source) => ({
    cacheScope: sourceCacheScope(source), appDir: source.dataDir,
    projectsDir: source.projectsDir || path.join(os.homedir(), '.claude', 'projects'),
  })));
}

export async function loadSwitchboardDashboard({
  nowMs = Date.now(),
  loadCodex = loadCodexDashboard,
  loadClaude = loadSwitchboardClaudeThreads,
  loadOpenCode = loadOpenCodeDashboard,
  codexOptions = {},
  claudeOptions = {},
  sources = null,
  sourceScans = {},
  machine,
  workingStarts,
  rowCache = null,
  loaderCache = null,
  codexWaits = null, agyWaits = null,
  findPrograms, findRune, platform, env, homeDir, procDir, exec,
} = {}) {
  const inputs = sources ? numberAppSources(sources) : [
    { id: 'codex', provider: 'codex', label: 'Codex', enabled: true },
    { id: 'claude-desktop-code', provider: 'claude-desktop-code', label: 'Claude Desktop Code', enabled: true },
  ];
  if (sources) retainSourceCaches(inputs);
  // The reads that the loaders of one scan share: the registry folders and the Claude project indexes.
  const registryReads = new Map();
  const statusFiles = { codex: new Map(), claude: new Map() };
  if (loaderCache) for (const key of loaderCache.keys()) if (!inputs.some((source) => source.id === key)) loaderCache.delete(key);
  const fileScan = (provider, source) => {
    const key = JSON.stringify(source);
    let cached = loaderCache?.get(source.id);
    if (loaderCache && cached?.key !== key) { cached = { key, loads: new Map() }; loaderCache.set(source.id, cached); }
    return { canReuse: () => false, ...sourceScans[provider], statusFiles: statusFiles[provider], loaderCache: cached?.loads };
  };
  const results = await Promise.allSettled(inputs.map(async (source) => {
    if (!source.enabled) return null;
    const providerScan = fileScan(source.provider === 'codex' ? 'codex' : 'claude', source);
    const keptOptions = providerScan.loaderCache?.get('source-options');
    let sourceOptions = {};
    if (sources && keptOptions && providerScan.unchanged?.(source.provider === 'codex' ? source.dataDir
      : path.join(source.dataDir, 'claude-code-sessions'))) sourceOptions = keptOptions;
    else if (sources) {
      // A Claude source also lists the Claude Code CLI sessions of its transcript folder, so its app folder can be absent (a PC with only the CLI).
      const info = await fs.stat(source.dataDir).catch((error) => {
        if (source.provider === 'claude-desktop-code' && error.code === 'ENOENT') return null;
        throw error;
      });
      if (info && !info.isDirectory()) throw new Error('The source path is not a directory.');
      sourceOptions = source.provider === 'codex' ? {
        databasePath: await discoverCodexStateDatabase(source.dataDir),
        sessionIndexPath: path.join(source.dataDir, 'session_index.jsonl'),
        globalStatePath: path.join(source.dataDir, '.codex-global-state.json'),
      } : source.provider === 'opencode' ? { dataDir: source.dataDir, stateDir: defaultOpenCodeStateDir() }
        : { appDir: source.dataDir, projectsDir: source.projectsDir || path.join(os.homedir(), '.claude', 'projects') };
      sourceOptions.cacheScope = sourceCacheScope(source);
      if (source.provider === 'codex' && loadCodex === loadCodexDashboard) await fs.stat(sourceOptions.databasePath);
      providerScan.loaderCache?.set('source-options', sourceOptions);
    }
    if (source.provider === 'opencode') return loadOpenCode({ ...sourceOptions, nowMs, maxCount: 5000 });
    if (source.provider === 'antigravity') return loadAntigravityDashboard({ dataDir: source.dataDir, nowMs });
    if (source.provider === 'pi') return loadPiDashboard({ dataDir: source.dataDir, nowMs, ...(procDir ? { procDir } : {}) });
    if (source.provider === 'mcode') return loadMcodeDashboard({ dataDir: source.dataDir, nowMs });
    return source.provider === 'codex' ? loadCodex({
      ...codexOptions, ...sourceOptions, nowMs, fileScan: providerScan,
      codexNativeReadEnabled: true,
      maxRollouts: 5000,
      rolloutThreadFilter: isSwitchboardRoot,
      initialRolloutBytes: 64 * 1024,
      maxRolloutBytes: 256 * 1024,
    }) : loadClaude({ ...claudeOptions, ...sourceOptions, nowMs, fileScan: providerScan, registryReads, maxCount: 5000, strictMetadataRead: true });
  }));
  const providers = results.map((result, index) => {
    const source = inputs[index];
    const provider = result.status === 'fulfilled' ? result.value?.provider : null;
    const missingLauncher = sources && !source.builtin && !source.launcher;
    const status = !source.enabled ? 'disabled' : missingLauncher ? 'error'
      : sources && result.status === 'rejected' && result.reason?.code === 'ENOENT' ? 'missing'
      : result.status !== 'fulfilled' || provider?.status === 'error' ? 'error'
        : provider?.status === 'warning' ? 'warning' : provider?.installed === false ? 'missing' : 'ready';
    return { id: source.id, label: source.label, status, provider: source.provider, color: source.color,
      message: status === 'error' && missingLauncher ? `Select an installed app launcher for ${source.label}.`
        : status === 'error' ? `Cannot read ${source.label} sessions. Check the local session store.`
        : status === 'warning' ? provider?.message || `Some ${source.label} session files cannot be read.` : '' };
  });
  // Apply the current waits after the cached file reads, without changing any cached thread.
  const waits = codexWaits?.();
  const agyApprovalWaits = agyWaits?.();
  const threads = results.flatMap((result, index) => {
    if (result.status !== 'fulfilled' || !result.value) return [];
    const source = inputs[index];
    return (result.value.threads || []).map((thread) => {
      const wait = !thread.remote && isSwitchboardRoot(thread)
        ? source.provider === 'codex' && waits?.size ? waits.get(thread.externalId || thread.id)
          : source.provider === 'antigravity' && agyApprovalWaits?.size ? agyApprovalWaits.get(thread.externalId || thread.id) : null
        : null;
      if (wait) thread = applyBridgeWaits(thread, { approvals: 1, approvalAtMs: wait.createdAtMs });
      if (!sources) return thread;
      const scope = (id) => id && !source.builtin ? `${source.id}:${id}` : id;
      return { ...thread, id: scope(thread.id), parentThreadId: scope(thread.parentThreadId),
        externalId: thread.externalId || thread.id, sourceId: source.id, sourceLabel: source.label, sourceName: sourceName(source),
        sourceNumber: source.sourceNumber, sourceCount: source.sourceCount, sourceColor: source.color,
        sourceShowMarker: source.showMarker,
        sourceCanOpen: source.builtin || Boolean(source.launcher), sourceDataDir: source.dataDir };
    });
  });
  // Two Claude sources that share a registry folder (`asb bridge link-claude`) both list a live CLI session:
  // keep one row, the one with a transcript, else the first in source order.
  const cliRows = new Map();
  const cliCounts = new Map();
  for (const thread of threads) {
    if (thread.source !== 'claude-cli') continue;
    const kept = cliRows.get(thread.externalId);
    if (!kept || (kept.cliNoTranscript && !thread.cliNoTranscript)) cliRows.set(thread.externalId, thread);
    const [listings = 0, transcripts = 0] = cliCounts.get(thread.externalId) || [];
    cliCounts.set(thread.externalId, [listings + 1, transcripts + (thread.cliNoTranscript ? 0 : 1)]);
  }
  // The origin is known only when exactly one listing has a transcript; the first displayed source is not evidence.
  const unique = threads.filter((thread) => thread.source !== 'claude-cli' || cliRows.get(thread.externalId) === thread).map((thread) => {
    const [listings, transcripts] = thread.source === 'claude-cli' ? cliCounts.get(thread.externalId) : [];
    return listings > 1 && transcripts !== 1 ? { ...thread, cliSharedSource: true } : thread;
  });
  const inTerminal = unique.some((thread) => thread.provider === 'opencode')
    ? await openCodeTerminalFor({ platform, procDir, exec, nowMs }) : null;
  // A desktop-file lookup only when a local OpenCode row can open in the OpenCode app; no other scan reads the applications folders.
  const runeScheme = unique.some((thread) => thread.provider === 'opencode' && thread.remote !== true)
    ? await openCodeRuneScheme({ findRune, platform, env, homeDir }) : null;
  const rune = inTerminal && await openCodeRuneSessions({ platform, procDir, env, homeDir, nowMs });
  const board = buildSwitchboardDashboard(markOpenCodeTerminals(unique, inTerminal, rune), providers, nowMs, machine, workingStarts, rowCache,
    await openCodeProgramsFor({ findPrograms, platform }), runeScheme);
  const active = new Set(board.threads.filter((row) => ['working', 'waiting'].includes(row.state) && !row.archived).map((row) => row.id));
  const claudeIds = new Set(unique.filter((thread) => active.has(thread.id)).flatMap((thread) =>
    [thread.cliSessionId, ...(thread.priorCliSessionIds || [])]).filter(Boolean));
  const rollouts = new Set(unique.filter((thread) => active.has(thread.id)
    || thread.isSubagent && ['working', 'waiting'].includes(switchboardStatus(thread, nowMs).state)).map((thread) => thread.rolloutPath).filter(Boolean));
  const files = [...statusFiles.codex].filter(([file]) => rollouts.has(file)).map(([file, info]) => ['codex', file, info])
    .concat([...statusFiles.claude].filter(([file]) => path.basename(file) === 'main.log' || [...claudeIds].some((id) => path.basename(file, '.jsonl') === id
      || file.includes(`${path.sep}${id}${path.sep}`))).map(([file, info]) => ['claude', file, info]));
  Object.defineProperty(board, 'checkSourceStatus', { value: async () => {
    const hints = [];
    for (const [source, filePath, previous] of files) {
      const current = await fs.stat(filePath).catch(() => null);
      if (!current || current.size !== previous.size || current.mtimeMs !== previous.mtimeMs) hints.push({ source, filePath, index: !current });
    }
    for (const { records, windows } of registryReads.liveRecords?.values() || []) {
      if (await liveClaudeProcessesChanged(records, { windows })) { hints.push({ source: 'claude', filePath: '', index: true }); break; }
    }
    return hints;
  } });
  return board;
}

// The `asb-raise` data of a kitty focus (brief OR item 1b): the kitty PID, and the OS window title when the read found one.
function raiseWindow({ kittyPid, title }) {
  return Number.isSafeInteger(kittyPid) && kittyPid > 0
    ? { raise: { window: { pid: kittyPid, ...(typeof title === 'string' && title ? { title } : {}) } } } : null;
}

// The `asb-raise` data of an app launch (brief OR item 1a): the one desktop file that the GNOME Shell extension raises, else none.
async function raiseApp({ launcher, provider, linkType }, options) {
  try {
    const id = await findDesktopAppId({ launcher: launcher || '', provider, linkType },
      { env: options.env ?? process.env, homeDir: options.homeDir ?? os.homedir(), platform: options.platform ?? process.platform });
    return id ? { raise: { app: id } } : {};
  } catch {
    return {};
  }
}

export async function openSwitchboardThread(thread, options = {}) {
  const { via } = options;
  checkOpenTarget(thread, via);
  if (thread.provider === 'opencode') {
    // A row that passed the row rule opens in a new kitty window: kitty --directory <cwd> <opencode> --session <id>.
    // A detached spawn of kitty itself gives the window its own session, so no --detach is added.
    if (via === 'cli' || (!via && thread.opensInKitty === true)) {
      const programs = await openCodeProgramsFor({ ...options, platform: options.platform ?? process.platform });
      if (openCodeKittyRow(thread, programs)) {
        const cwd = thread.cwd;
        if (!(await fs.stat(cwd).catch(() => null))?.isDirectory()) throw new Error('The session folder is gone.');
        const target = await findOpenCodeKittyWindow({ id: thread.externalId, title: thread.title, cwd, matchedPid: thread[TERMINAL_PID],
          procDir: options.procDir, exec: options.exec });
        const focused = target && await focusOpenCodeKittyWindow(target, { exec: options.exec });
        if (focused) return { opened: true, method: 'opencode-kitty-focus', ...(raiseWindow(focused) || {}) };
        const args = ['--directory', cwd, programs.opencode, '--session', thread.externalId];
        const start = options.spawn || spawn;
        await new Promise((resolve, reject) => {
          const kitty = start(programs.kitty, args, { detached: true, stdio: 'ignore' });
          kitty.once('error', reject);
          kitty.once('spawn', () => { kitty.unref(); resolve(); });
        });
        return { opened: true, method: 'opencode-kitty' };
      }
    }
    // The row says that it opens in the OpenCode app: the same cached handler must still be there, so a profile save that clears it keeps the refusal.
    if (via !== 'cli' && thread.opensInRune === true) {
      const scheme = await openCodeRuneScheme({ ...options, platform: options.platform ?? process.platform });
      if (openCodeRuneRow(thread, scheme)) {
        return { ...await openThreadInRune(thread, { ...options, scheme }), ...await raiseApp({ linkType: `x-scheme-handler/${scheme}` }, options) };
      }
    }
    throw new Error('OpenCode cannot open one session from a link.');
  }
  if (thread.provider === 'antigravity' && thread.canFocus === true && thread.remote !== true) {
    const result = await focusAgyInKitty({ dataDir: thread[SOURCE_DIR] || agyRecordsDir(), id: thread.externalId, procDir: options.procDir,
      startOf: options.startOf, ...(options.exec ? { exec: options.exec } : {}) });
    return Number.isSafeInteger(result.kittyPid) && result.kittyPid > 0
      ? { ...result, raise: { window: { pid: result.kittyPid, ...(result.title ? { title: result.title } : {}) } } } : result;
  }
  if (thread.provider === 'pi' && thread.canFocus === true && thread.remote !== true) {
    if ((options.platform ?? process.platform) === 'win32') {
      return focusPiInWindowsTerminal({ id: thread.externalId, startOf: options.startOf, findExecutable: options.findExecutable, spawn: options.spawn,
        ...(options.piRecordsDir ? { dataDir: options.piRecordsDir } : {}) });
    }
    const result = await focusPiInKitty({ id: thread.externalId, procDir: options.procDir, startOf: options.startOf,
      ...(options.piRecordsDir ? { dataDir: options.piRecordsDir } : {}), ...(options.exec ? { exec: options.exec } : {}) });
    return { ...result, ...(raiseWindow(result) || {}) };
  }
  if (thread.provider === 'mcode' && thread.canFocus === true && thread.remote !== true) {
    if ((options.platform ?? process.platform) === 'win32') {
      return focusMcodeInWindowsTerminal({ id: thread.externalId, processStart: options.startOf, findExecutable: options.findExecutable,
        spawn: options.spawn, recordsDir: options.mcodeRecordsDir });
    }
    const result = await focusMcodeInKitty({ id: thread.externalId, procDir: options.procDir, startOf: options.startOf,
      ...(options.mcodeRecordsDir ? { recordsDir: options.mcodeRecordsDir } : {}), ...(options.exec ? { exec: options.exec } : {}) });
    return { ...result, ...(raiseWindow(result) || {}) };
  }
  if (thread.surface === 'cli' || thread.remote === true) throw new Error('This session cannot open from ASB.');
  const externalId = thread.externalId || thread.id;
  const valid = (thread.provider === 'codex' && UUID.test(externalId)
    && thread.appDeepLink === `codex://threads/${externalId}`)
    || (thread.provider === 'claude-desktop-code' && UUID.test(String(thread.externalId).slice(6))
      && thread.externalId.startsWith('local_')
      && thread.appDeepLink === `claude://code/continue?session=${encodeURIComponent(thread.externalId)}`)
    || (thread.provider === 'claude-desktop-code' && Boolean(claudeRemoteDeepLink(thread.externalId))
      && thread.appDeepLink === claudeRemoteDeepLink(thread.externalId));
  if (!thread.canOpen || !valid) throw new Error('This session has no direct desktop link.');
  if (options.launcher) {
    const launcher = await validateSourceLauncher(options.launcher);
    const env = openerEnv(options.activationToken, process.env, options.platform ?? process.platform);
    const tokenEnv = env !== process.env;
    const launchOptions = { detached: true, stdio: 'ignore', windowsHide: true, ...(tokenEnv ? { env } : {}) };
    if (options.runCommand) await options.runCommand(launcher, [thread.appDeepLink], launchOptions);
    else await new Promise((resolve, reject) => {
      const scoped = scopedCommand(launcher, [thread.appDeepLink], { env });
      const app = spawn(scoped.command, scoped.args, launchOptions);
      app.once('error', reject);
      app.once('spawn', () => { app.unref(); resolve(); });
    });
    return { opened: true, method: `${thread.provider}-source-launcher`, ...await raiseApp({ launcher, provider: thread.provider }, options) };
  }
  const result = thread.provider === 'codex' ? await openThreadInCodex(thread, options) : await openClaudeThread(thread, options);
  return { ...result, ...await raiseApp({ provider: thread.provider }, options) };
}

// The records as pending.json has them: only the fields that do not hold their default.
function savedRecords(records) {
  const saved = Object.create(null);
  for (const id in records) {
    const record = saved[id] = {};
    for (const key in records[id]) if (ALWAYS_SAVED.has(key) || records[id][key] !== 0 && records[id][key] !== '') record[key] = records[id][key];
  }
  return saved;
}

export class PendingTracker {
  constructor(statePath = path.join(stateDir(), 'pending.json')) {
    this.statePath = statePath;
    this.records = Object.create(null);
    this.pinnedOrder = [];
    this.persistentUnread = true;
    this.loaded = false;
    this.loading = null;
    // True while the records, the pin order, or Persistent unread differ from the saved file. Each code path that changes one of them sets it
    // (`set()` for a record field), so save() compares nothing. A scan that changes nothing writes nothing.
    this.dirty = false;
    // The number of finished file writes, for tests.
    this.writeCount = 0;
    this.write = Promise.resolve();
    this.readWarning = '';
    this.saveWarning = '';
    this.bad = false;
  }

  get warning() { return this.saveWarning || this.readWarning; }

  // One read for all callers: a caller during the read waits for it (board sync imports the records right after load()).
  load() {
    return this.loading ??= this.read();
  }

  async read() {
    this.loaded = true;
    if (!this.statePath) return;
    try {
      const value = JSON.parse(await fs.readFile(this.statePath, 'utf8'));
      this.bad = true;
      if (value?.version === 1 && value.records && typeof value.records === 'object') {
        this.bad = false;
        this.persistentUnread = value.persistentUnread !== false;
        for (const [id, record] of Object.entries(value.records)) {
          if (['seen', 'working', 'pending', 'ack'].every((key) => Number.isFinite(record?.[key]) && record[key] >= 0)) {
            this.records[id] = { ...Object.fromEntries(['seen', 'working', 'pending', 'ack'].map((key) => [key, record[key]])),
              manual: record.manual === 1 ? 1 : 0, retained: RETAINED_SOURCES.includes(record.retained) ? record.retained : '',
              pendingKind: record.pendingKind === 'failed' ? 'failed' : '' };
            for (const key of READ_FIELDS) this.records[id][key] = Number.isFinite(record[key]) && record[key] >= 0 ? record[key] : 0;
            this.records[id].discard = record.discard === 1 ? 1 : 0;
            this.records[id].discardNext = record.discard === 1 && record.discardNext === 1 ? 1 : 0;
            this.records[id].discardNative = record.discardNative === 1 ? 1 : 0;
            this.records[id].drawer = record.drawer === 1 ? 1 : 0;
            this.records[id].drawerUntil = record.drawer === 1 && Number.isSafeInteger(record.drawerUntil) && record.drawerUntil > 0 ? record.drawerUntil : 0;
            this.records[id].muted = record.muted === 1 ? 1 : 0;
            this.records[id].mutedUntil = record.muted === 1 && Number.isSafeInteger(record.mutedUntil) && record.mutedUntil > 0 ? record.mutedUntil : 0;
            this.records[id].mutedAt = record.muted === 1 && Number.isSafeInteger(record.mutedAt) && record.mutedAt > 0 ? record.mutedAt : 0;
            // A file from an older ASB has no time of sight: its records get the whole time from now.
            this.records[id].lastSeen = Number.isFinite(record.lastSeen) && record.lastSeen >= 0 ? record.lastSeen : Date.now();
          } else this.bad = true;
        }
        if (Array.isArray(value.pinnedOrder)) {
          this.pinnedOrder = [...new Set(value.pinnedOrder.filter((id) => typeof id === 'string' && this.records[id]))];
        }
      }
    } catch (error) {
      this.bad = error.code !== 'ENOENT';
    }
    if (this.bad) this.readWarning = 'ASB could not read its Pending state. New completions will still be tracked.';
  }

  // Changes one field of a record and marks the state as not saved. Object.is: a NaN that stays NaN is not a change.
  set(record, key, value) {
    if (Object.is(record[key], value)) return;
    record[key] = value;
    this.dirty = true;
  }

  retain(record, source) {
    if (record && RETAINED_SOURCES.indexOf(source) > RETAINED_SOURCES.indexOf(record.retained)) this.set(record, 'retained', source);
  }

  async save() {
    if (!this.statePath || !this.dirty) return;
    this.dirty = false;
    const content = JSON.stringify({ version: 1, records: savedRecords(this.records), pinnedOrder: this.pinnedOrder, persistentUnread: this.persistentUnread });
    this.write = this.write.catch(() => {}).then(async () => {
      await fs.mkdir(path.dirname(this.statePath), { recursive: true, mode: 0o700 });
      const temporary = `${this.statePath}.${process.pid}.tmp`;
      await fs.writeFile(temporary, content, { mode: 0o600 });
      // Keep the bytes of a state file that ASB could not use in full.
      if (this.bad) await fs.rename(this.statePath, `${this.statePath}.bad`).catch((error) => { if (error.code !== 'ENOENT') throw error; });
      this.bad = false;
      await fs.rename(temporary, this.statePath);
      this.writeCount += 1;
    });
    try { await this.write; this.saveWarning = ''; }
    catch { this.dirty = true; this.saveWarning = 'ASB cannot save Pending state. Check its local state folder.'; }
  }

  // `members` is the list of the machine IDs of the active group members, or null while the group is not known.
  async observe(dashboard, members = null) {
    await this.load();
    const nowMs = Number(dashboard.generatedAtMs || Date.now());
    const today = nowMs - nowMs % RECORD_TOUCH_MS;
    let nextEnd = Infinity;
    for (const row of dashboard.threads) {
      const completion = Math.max(Number(row.completionAtMs || 0), Number(row.failedAtMs || 0));
      let record = this.records[row.id];
      if (!record) {
        record = this.records[row.id] = { seen: completion, working: 0, pending: 0, ack: 0, manual: 0, retained: '', pendingKind: '',
          questionSeen: 0, questionAck: 0, actionSeen: 0, actionAck: 0, nativeAt: 0, nativeAck: 0, nativeSeen: 0,
          discard: 0, discardNext: 0, discardedAt: 0, discardStart: 0, discardEnd: 0, discardNative: 0,
          drawer: 0, drawerUntil: 0, drawerSeen: 0, drawerAsk: 0, muted: 0, mutedUntil: 0, mutedAt: 0, lastSeen: today };
        this.dirty = true;
      }
      if (record.lastSeen < today) this.set(record, 'lastSeen', today);
      const task = row[DISCARD_TASK] || { atMs: completion, kind: row.lastOutcome === 'failed' || row.processEnded ? 'failed' : completion ? 'task_complete' : '' };
      // A Claude Code process that ended during a task is an Idle row with a failed result for the attention.
      const idle = row.state === 'idle' || row.processEnded === true;
      // A quiet agy turn can still complete. The reason also identifies this case on a member row.
      const quietAgy = row.provider === 'antigravity' && row.reason === AGY_QUIET_REASON;
      // A next-task arm is set on an Idle row. Only a task end after the arm ends it, also when a whole task ran between two scans.
      // When the row is Working, it becomes a current-task arm.
      const next = record.discard === 1 && record.discardNext === 1;
      const taskEnded = task.atMs > record.discardEnd;
      const newRoot = row.state === 'working' && task.rootStart > record.discardStart
        && task.rootEnd > record.discardStart && task.rootStart > task.rootEnd;
      const discardEnded = record.discard === 1 && (next ? (idle || row.state === 'working') && taskEnded
        : idle || row.state === 'working' && (taskEnded || newRoot));
      // A muted success takes the discarded-success path, so it leaves no new attention. A timed mute counts at the task end, not at the scan.
      const mutedSuccess = muteActive(record, task.atMs || completion) && idle && !row.archived && completion > record.seen
        && task.kind !== 'failed' && !(Number(row.failedAtMs || 0) > Number(row.completionAtMs || 0));
      const discardedSuccess = discardEnded && taskEnded && task.kind === 'task_complete' || mutedSuccess;
      if (discardEnded) { this.set(record, 'discard', 0); this.set(record, 'discardNext', 0); }
      else if (next && row.state === 'working') { this.set(record, 'discardNext', 0); this.set(record, 'discardStart', task.rootStart || 0); }
      if (discardedSuccess) {
        this.set(record, 'discardedAt', task.atMs || completion);
        this.set(record, 'discardNative', 0);
        if (record.pendingKind !== 'failed') this.set(record, 'ack', Math.max(record.ack, record.pending));
        if (['native-unread', 'observed-completion'].includes(record.retained)) this.set(record, 'retained', '');
      }
      if (!discardedSuccess && record.discardedAt && Math.max(task.atMs || 0, completion) > record.discardedAt) {
        this.set(record, 'discardedAt', 0);
        this.set(record, 'discardNative', 0);
      }
      if (row.questionPending) this.set(record, 'questionSeen', Math.max(record.questionSeen, row[QUESTION_AT] || 1));
      // The read mark of a required action lasts for one wait: a member row has no wait time, so the mark goes when the wait ends.
      if (row.actionRequired ?? (row.state === 'waiting' && !row.questionPending)) {
        this.set(record, 'actionSeen', Math.max(record.actionSeen, row[ACTION_AT] || 1));
      } else if (!row[OFFLINE_MEMBER]) {
        this.set(record, 'actionSeen', 0); this.set(record, 'actionAck', 0);
        if (row.state !== 'waiting' && !row.questionPending) this.set(record, 'drawerAsk', 0);
      }
      if (row.nativeUnread === true && (!record.nativeSeen || completion > record.seen)) {
        this.set(record, 'nativeAt', Math.max(record.nativeAt + 1, Number(dashboard.generatedAtMs || Date.now()), completion));
      }
      if (row.nativeUnread !== null && row.nativeUnread !== undefined) this.set(record, 'nativeSeen', row.nativeUnread ? 1 : 0);
      // shortcut: The first late source-app manual Unread cannot be distinguished from completion unread, use a per-task read signal when one exists.
      if (row.nativeUnread === true && record.discardedAt > 0 && !record.discardNative
        && row.lastOutcome !== 'failed' && !row.failedAtMs && task.kind !== 'failed'
        && (task.atMs === record.discardedAt || completion === record.discardedAt)) {
        this.set(record, 'nativeAck', record.nativeAt);
        this.set(record, 'discardNative', 1);
        if (record.retained === 'native-unread') this.set(record, 'retained', '');
      }
      if (row.archived) this.set(record, 'working', 0);
      else if (row.state === 'working') this.set(record, 'working', 1);
      else if (idle) {
        if ((record.working || discardEnded) && !discardedSuccess && completion > record.seen) {
          this.set(record, 'pending', completion);
          this.set(record, 'pendingKind', row.processEnded || row.failedAtMs > (row.completionAtMs || 0) ? 'failed' : '');
          if (record.retained === 'observed-failure' && record.pendingKind !== 'failed') this.set(record, 'retained', 'observed-completion');
        }
        this.set(record, 'working', 0);
        if (row.nativeUnread === false && !this.persistentUnread) this.set(record, 'ack', Math.max(record.ack, record.pending));
      } else if (row.state !== 'waiting' && !row[OFFLINE_MEMBER] && !quietAgy) this.set(record, 'working', 0);
      this.set(record, 'seen', Math.max(record.seen, completion, discardedSuccess ? task.atMs : 0));
      // A result that the user discarded is not new attention for a drawer card.
      if (discardedSuccess) this.set(record, 'drawerSeen', record.seen);
      this.apply(row, nowMs);
      // Rebuild when the first mute or drawer timer ends.
      if (row.mutedUntilMs > nowMs) nextEnd = Math.min(nextEnd, row.mutedUntilMs);
      if (row.drawerUntilMs > nowMs) nextEnd = Math.min(nextEnd, row.drawerUntilMs);
    }
    if (nextEnd < (dashboard.nextStatusCheckAtMs || Infinity)) {
      Object.defineProperty(dashboard, 'nextStatusCheckAtMs', { value: nextEnd, configurable: true });
    }
    this.prune(nowMs, members, dashboard.threads);
    await this.save();
    dashboard.pinnedOrder = [...this.pinnedOrder];
    dashboard.persistentUnread = this.persistentUnread;
    if (this.warning) dashboard.providers.push({ id: 'asb-state', label: 'ASB', status: 'warning', message: this.warning });
    return dashboard;
  }

  // Drops the record of a row that ASB did not see for 30 days, unless it has a pin, a mark (unread, an unacknowledged result, question or native
  // unread, or an armed Discard), the drawer, or an active Mute. Also drops the records of the rows of a machine that is not in `members` (it left the group),
  // with their pins, but not the record of a row that is in this scan.
  prune(nowMs, members, rows) {
    const pinned = new Set(this.pinnedOrder);
    const active = members && new Set(members);
    const present = active && new Set(rows.map((row) => row.id));
    let dropped = false;
    for (const id in this.records) {
      const record = this.records[id];
      const machine = active && /^m:([a-f0-9]{16}):/.exec(id)?.[1];
      // A row can be absent when its timer ends.
      if (record.drawerUntil > 0 && record.drawerUntil <= nowMs) this.clearDrawer(record);
      const kept = pinned.has(id) || record.manual === 1 || record.drawer === 1 || muteActive(record, nowMs) || record.discard === 1 || record.retained
        || record.pending > record.ack || record.questionSeen > record.questionAck || record.actionSeen > record.actionAck
        || record.nativeAt > record.nativeAck;
      if (machine && !active.has(machine) && !present.has(id) || nowMs - record.lastSeen > RECORD_KEEP_MS && !kept) { delete this.records[id]; dropped = true; }
    }
    // A pin always has a record, so only a dropped record can leave a pin without one.
    if (dropped) {
      this.pinnedOrder = this.pinnedOrder.filter((id) => this.records[id]);
      this.dirty = true;
    }
  }

  apply(row, nowMs = Date.now()) {
    const record = this.records[row.id];
    row.actionRequired ??= row.state === 'waiting' && !row.questionPending;
    row.discardResult = record?.discard === 1 && (row.state === 'working' || row.state === 'idle' && record.discardNext === 1);
    row.pinIndex = this.pinnedOrder.indexOf(row.id);
    row.pinned = row.pinIndex >= 0;
    row.manualUnread = record?.manual === 1;
    // Every open question asks for attention, a wrap-up ask of a Working row too (with or without `blocked`).
    row.questionAttention = Boolean(row.questionPending && record?.questionSeen > record?.questionAck);
    row.actionAttention = Boolean(row.actionRequired && (!record || record.actionSeen > record.actionAck));
    row.nativeAttention = Boolean(row.nativeUnread === true && record?.nativeAt > record?.nativeAck);
    const idle = row.state === 'idle' || row.processEnded === true;
    const observedAttention = Boolean(!row.archived && idle && row.nativeUnread === null && record?.pending > record?.ack);
    row.failedAttention = observedAttention && record?.pendingKind === 'failed';
    row.completionAttention = observedAttention && !row.failedAttention;
    if (this.persistentUnread && record) {
      this.retain(record, !row.archived && idle && record.pending > record.ack
        ? record.pendingKind === 'failed' ? 'observed-failure' : 'observed-completion'
        : row.nativeAttention ? 'native-unread' : '');
    }
    row.retainedUnread = Boolean(record?.retained);
    row.retainedUnreadSource = record?.retained || '';
    // A chat that works, or asks a new question or for a new permission, leaves the drawer. A chat that waits for the answer it waited
    // for when it went in keeps its place, and an unknown read state for a time keeps its place.
    const newAsk = Boolean(row.questionAttention && record?.questionSeen > record?.drawerAsk
      || row.actionAttention && record?.actionSeen > record?.drawerAsk);
    if (record?.drawer === 1 && (record.drawerUntil > 0 && record.drawerUntil <= nowMs
      || record.seen > record.drawerSeen || row.state === 'working' || newAsk
      || !(record.manual === 1 || record.retained || record.pending > record.ack || row[OFFLINE_MEMBER] || row.state === 'waiting' || row.questionAttention
        || row.actionAttention || row.nativeUnread !== false && record.nativeAt > record.nativeAck))) this.clearDrawer(record);
    row.drawer = record?.drawer === 1;
    row.drawerUntilMs = row.drawer ? record.drawerUntil : 0;
    // Clear the result bits in both notification baselines until the timer ends.
    if (row.drawerUntilMs) row.nativeAttention = row.failedAttention = row.completionAttention = false;
    // A drawer chat looks read here: its open question or permission request is not Pending.
    if (row.drawer) row.questionAttention = row.actionAttention = false;
    row.muted = muteActive(record, nowMs);
    row.mutedUntilMs = row.muted ? record.mutedUntil : 0;
    row.mutedAtMs = row.muted ? record.mutedAt : 0;
    // A muted row asks for nothing until the mute ends, except a question or a permission request that the session makes after
    // the start of the mute. Its stored marks stay, so what still applies then comes back.
    if (row.muted) {
      const asked = row.questionAttention && record.questionSeen > record.mutedAt;
      const requested = row.actionAttention && record.actionSeen > record.mutedAt;
      for (const key of ['manualUnread', 'questionAttention', 'actionAttention', 'nativeAttention', 'failedAttention', 'completionAttention', 'retainedUnread']) row[key] = false;
      row.questionAttention = asked;
      row.actionAttention = requested;
      row.retainedUnreadSource = '';
    }
    // A Working row shows only question attention. Stored marks stay and show again after Working ends.
    const working = row.state === 'working';
    row.unread = !working && !row.drawer && (row.manualUnread || row.nativeAttention || row.completionAttention || row.failedAttention || row.retainedUnread);
    row.pending = Boolean(row.unread || row.questionAttention || row.actionAttention);
    row.pendingSource = row.actionAttention ? 'user-action' : row.questionAttention ? 'user-question' : working ? ''
      : row.manualUnread ? 'manual-unread' : row.retainedUnread ? row.retainedUnreadSource
        : row.nativeAttention ? 'native-unread' : row.failedAttention ? 'observed-failure' : row.completionAttention ? 'observed-completion' : '';
    row.alert = row.unread && (row.pendingSource === 'observed-failure'
      || (row.pendingSource === 'native-unread' && ['failed', 'limit'].includes(row.lastOutcome)));
  }

  async setPersistentUnread(enabled, dashboard) {
    await this.load();
    if (this.persistentUnread !== enabled) { this.persistentUnread = enabled; this.dirty = true; }
    for (const row of dashboard.threads) {
      const record = this.records[row.id];
      if (enabled) this.retain(record, row.failedAttention ? 'observed-failure' : row.completionAttention ? 'observed-completion' : row.nativeAttention ? 'native-unread' : '');
      this.apply(row);
    }
    dashboard.persistentUnread = enabled;
    await this.save();
  }

  async markUnread(id) {
    await this.load();
    if (this.records[id]) { this.set(this.records[id], 'manual', 1); this.clearDrawer(this.records[id]); }
    await this.save();
  }

  clearDrawer(record) {
    this.set(record, 'drawer', 0);
    this.set(record, 'drawerUntil', 0);
  }

  async setDrawer(row, enabled, untilMs = 0, atMs = Date.now()) {
    await this.load();
    const record = this.records[row.id];
    if (!record) throw Object.assign(new Error('This session is not known to ASB.'), { statusCode: 400 });
    if (enabled && (row.state === 'working' || record.drawer !== 1 && row.unread !== true && row.state !== 'waiting' && !row.questionAttention && !row.actionAttention)) {
      throw Object.assign(new Error('The drawer takes only unread or waiting sessions.'), { statusCode: 400 });
    }
    if (!enabled && record.drawer !== 1) throw Object.assign(new Error('This session is not in the drawer.'), { statusCode: 400 });
    if (!enabled) this.clearDrawer(record);
    else {
      this.set(record, 'drawer', 1);
      this.set(record, 'drawerUntil', untilMs);
      this.set(record, 'drawerSeen', record.seen);
      // The question or permission request open now stays in the drawer; a later one brings the chat out.
      this.set(record, 'drawerAsk', row.state === 'waiting' || row.questionAttention || row.actionAttention
        ? Math.max(record.questionSeen, record.actionSeen) : 0);
    }
    await this.save();
    this.apply(row, atMs);
  }

  async setMuted(row, enabled, untilMs = 0, atMs = Date.now()) {
    await this.load();
    const record = this.records[row.id];
    if (!record) throw Object.assign(new Error('This session is not known to ASB.'), { statusCode: 400 });
    this.set(record, 'muted', enabled ? 1 : 0);
    this.set(record, 'mutedUntil', enabled ? untilMs : 0);
    this.set(record, 'mutedAt', enabled ? atMs : 0);
    await this.save();
    this.apply(row);
  }

  // `next` also accepts an Idle row: the arm is then for the next task, and it keeps until a task ends after it.
  async setDiscard(row, enabled, next = false) {
    await this.load();
    if (enabled && row.state !== 'working' && !(next && row.state === 'idle')) {
      throw Object.assign(new Error(next ? 'Mark next result read requires a Working or Idle task.' : 'Mark read when done requires a Working task.'),
        { statusCode: 400, expose: next });
    }
    const record = this.records[row.id];
    if (!record) throw Object.assign(new Error('This session is not known to ASB.'), { statusCode: 400 });
    this.set(record, 'discard', enabled ? 1 : 0);
    this.set(record, 'discardNext', enabled && row.state === 'idle' ? 1 : 0);
    if (enabled) {
      this.set(record, 'discardStart', row[DISCARD_TASK]?.rootStart || 0);
      this.set(record, 'discardEnd', row[DISCARD_TASK]?.atMs || 0);
    }
    await this.save();
    this.apply(row);
  }

  async setPinned(id, pinned) {
    await this.load();
    if (!this.records[id]) throw Object.assign(new Error('This session is not known to ASB.'), { statusCode: 400 });
    if (pinned && !this.pinnedOrder.includes(id)) { this.pinnedOrder.push(id); this.dirty = true; }
    if (!pinned && this.pinnedOrder.includes(id)) { this.pinnedOrder = this.pinnedOrder.filter((value) => value !== id); this.dirty = true; }
    await this.save();
    return [...this.pinnedOrder];
  }

  async movePin(id, body) {
    await this.load();
    const index = this.pinnedOrder.indexOf(id);
    if (index < 0) throw Object.assign(new Error('Only ASB pins can be reordered.'), { statusCode: 400 });
    const before = [...this.pinnedOrder];
    if (body.direction) {
      const target = index + (body.direction === 'up' ? -1 : 1);
      if (target >= 0 && target < this.pinnedOrder.length) {
        [this.pinnedOrder[index], this.pinnedOrder[target]] = [this.pinnedOrder[target], this.pinnedOrder[index]];
      }
    } else {
      if (body.targetId === id || !this.pinnedOrder.includes(body.targetId)) {
        throw Object.assign(new Error('Drop on another ASB pin.'), { statusCode: 400 });
      }
      this.pinnedOrder.splice(index, 1);
      const target = this.pinnedOrder.indexOf(body.targetId) + (body.placement === 'after' ? 1 : 0);
      this.pinnedOrder.splice(target, 0, id);
    }
    if (this.pinnedOrder.some((value, position) => value !== before[position])) this.dirty = true;
    await this.save();
    return [...this.pinnedOrder];
  }

  async acknowledge(id) {
    await this.load();
    const record = this.records[id];
    if (record) {
      this.set(record, 'ack', Math.max(record.ack, record.pending, record.seen));
      this.set(record, 'manual', 0);
      this.set(record, 'retained', '');
      this.set(record, 'questionAck', record.questionSeen);
      this.set(record, 'actionAck', record.actionSeen);
      this.set(record, 'nativeAck', record.nativeAt);
      this.clearDrawer(record);
    }
    await this.save();
  }
}

export function createSwitchboardServer(options = {}) {
  const tracker = options.pendingTracker || new PendingTracker(options.pendingStatePath);
  const load = options.loadDashboard || loadSwitchboardDashboard;
  // Row ID -> the row time of the first scan in which the row was Working (buildSwitchboardDashboard keeps it).
  const workingStarts = new Map();
  // Row ID -> the last built row and its inputs, so a scan builds only the rows that changed (buildSwitchboardDashboard keeps it).
  const rowCache = new Map();
  const loaderCache = new Map();
  const open = options.openThread || openSwitchboardThread;
  const registry = options.sourceRegistry || new AppSourceRegistry();
  const registeredLoad = !options.loadDashboard || Boolean(options.sourceRegistry);
  // Only real entry points pass a player, so tests and imports stay silent.
  // The engine plays sounds only while a native window reports itself (or when a test injects playSound without boardOpen).
  let boardOpen = () => false;
  let playBoardSound = () => false;
  // The board runs while sounds play, and a PowerShell player costs about 60 MB for 5 minutes after each sound.
  const boardPlays = options.serviceMode && (options.platform ?? process.platform) === 'win32';
  const sound = options.playSound ? createSoundWatcher(boardPlays ? (kind, inputChange) => playBoardSound(soundFile(kind, inputChange)) : options.playSound,
    // The Sounds switch of the board (layout.json), read at each sound, so a change needs no restart.
    () => (!options.serviceMode || boardOpen()) && (!options.layoutPath || soundsOn(options.layoutPath))) : null;
  // The scope tag of each registered source, made again only when the sources or the machine identity change.
  let scopes = { revision: null, tagger: null, tags: new Map() };
  const sourceScopes = (sources, tagger) => {
    const revision = sources ? appSourcesRevision(sources) : null;
    if (scopes.revision !== revision || scopes.tagger !== tagger) {
      scopes = { revision, tagger, tags: new Map(tagger && sources ? sources.map((source) => [source.id, tagger(source)]) : []) };
    }
    return scopes.tags;
  };
  // Read-only: the cached rows, the registered sources and tags, and the member list that the engine already has.
  const referenceContext = async (dashboard) => {
    const sources = registeredLoad ? await registry.read() : null;
    const machine = options.machineIdentity?.() || { machineId: '', machineName: localMachineName() };
    const tagger = machine.machineId ? options.referenceScopes?.() || null : null;
    const members = options.machineGroup ? (await options.machineGroup.status()).members.filter((member) => !member.isSelf) : [];
    return { threads: dashboard.threads || [], sources: sources || [], tags: sourceScopes(sources, tagger),
      machine: { machineId: tagger ? machine.machineId : '', machineName: machine.machineName }, members };
  };
  const platform = options.platform ?? process.platform;
  // The registry folder of the sending task, only when it is private to this user. Windows has no mode bits:
  // there ASB Bridge proves the user of the target at the write.
  const privateRegistry = async (configDir) => {
    try {
      const root = await fs.realpath(path.join(configDir, 'sessions'));
      const info = await fs.stat(root);
      if (platform === 'win32') return info.isDirectory() ? { root, records: await readLiveClaudeRegistry([root], { windows: true }) } : null;
      if (!info.isDirectory() || info.uid !== process.getuid() || (info.mode & 0o077) !== 0) return null;
      return { root, records: await readLiveClaudeRegistry([root]) };
    } catch { return null; }
  };
  // The same registry root that src/claude-cli-data.mjs and src/claude-data.mjs read for a Claude source.
  const claudeRoot = (source) => fs.realpath(path.join(path.dirname(source.projectsDir || DEFAULT_CLAUDE_PROJECTS_DIR), 'sessions')).catch(() => null);
  const receiverClaim = async (source, appId) => (await querySqliteJson(path.join(source.dataDir, 'plugin-state', 'asb-bridge', `${appId}.sqlite`),
    'select pid, proc_start from receiver where singleton = 1;').catch(() => []))[0] ?? null;
  // ownedWake and holdWake: the hidden process of a woken Desktop session (src/desktop-wake.mjs), the one sdk-cli record the binder takes.
  const boundIo = { platform, now: Date.now, pid: process.pid, registry: privateRegistry, claudeRoot, receiverClaim,
    ownedWake: (cliSessionId) => desktopWake.ownedProcess?.(cliSessionId) ?? null, holdWake: (cliSessionId) => desktopWake.hold?.(cliSessionId) };
  // The binder of one next-step answer and of the board, phone, and member messages: the engine's own from the cached rows, or the
  // server option (a test's). The caller can give the reference context of its rows; without one the cached dashboard gives it.
  const defaultBinder = async (request, context) => {
    const rows = context || await referenceContext(await server.dashboardForRequest());
    return bindOrWake(request, rows, () => bindMemberTarget(request, rows, { ...boundIo, targetHomes }));
  };
  // Contract H2: the OpenCode Bridge plugin record exists, so ASB Bridge covers OpenCode.
  const openCodeBridgeInstalled = async () => {
    const folder = path.join(env.XDG_CONFIG_HOME || path.join(homeDir, '.config'), 'opencode', 'plugins', 'asb-bridge');
    for (const file of ['index.js', 'asb-bridge.json']) {
      if (!await fs.stat(path.join(folder, file)).then((info) => info.isFile(), () => false)) return false;
    }
    return true;
  };
  // The Claude config home where the OpenCode Bridge registers its receivers (contract H2): the `claudeConfigDir` of the
  // plugin's `asb-bridge.json`, else `CLAUDE_CONFIG_DIR`, else `~/.claude`. The folder is a Claude registry folder.
  const env = options.env ?? process.env;
  const homeDir = options.homeDir ?? os.homedir();
  // Contract H3: the Claude config home where a Codex Bridge receiver registers (`CLAUDE_CONFIG_DIR`, else `~/.claude`). The
  // Codex hook uses the same home (`bridge/src/hook.ts`), and the folder is a Claude registry folder.
  const codexRegistryHome = () => typeof env.CLAUDE_CONFIG_DIR === 'string' && path.isAbsolute(env.CLAUDE_CONFIG_DIR)
    ? env.CLAUDE_CONFIG_DIR : path.join(homeDir, '.claude');
  // Contract H3: an enabled Codex home whose Bridge plugin is installed. That is the `[plugins."asb-bridge@asb"]` section of
  // `<Codex home>/config.toml` with `enabled = true`, the record that `asb bridge status` reads. One file read per enabled home
  // per call. A table key with dots (like `[plugins."asb-bridge@asb".settings]`) starts with the same text, so the name must
  // end at `]`. TOML allows a single- or a double-quoted key.
  const codexBridgeHeader = /^\s*\[plugins\.(?:'asb-bridge@asb'|"asb-bridge@asb")\]\s*(?:#.*)?$/;
  const codexBridgeSection = (config) => {
    const lines = config.split('\n');
    const start = lines.findIndex((line) => codexBridgeHeader.test(line));
    if (start < 0) return '';
    const end = lines.findIndex((line, index) => index > start && /^\s*\[/.test(line));
    return lines.slice(start + 1, end < 0 ? undefined : end).join('\n');
  };
  const codexBridgeInstalled = async () => {
    for (const source of (await registry.read().catch(() => [])).filter((item) => item.enabled && item.provider === 'codex'
      && typeof item.dataDir === 'string' && path.isAbsolute(item.dataDir))) {
      const config = await fs.readFile(path.join(source.dataDir, 'config.toml'), 'utf8').catch(() => '');
      if (/^\s*enabled\s*=\s*true\s*(?:#.*)?$/m.test(codexBridgeSection(config))) return true;
    }
    return false;
  };
  // Contract agy: the installed bundle of `asb bridge install --agy` (its path is fixed by `agyPaths`).
  const agyBridgeInstalled = async () => fs.stat(path.join(homeDir, '.local', 'share', 'asb-bridge', 'agy', 'agy.js'))
    .then((info) => info.isFile(), () => false);
  // The ASB Pi extension of `asb bridge install --pi` (its folder is fixed by the Pi agent folder).
  const piBridgeInstalled = async () => fs.stat(path.join(piAgentDir({ env, homeDir }), 'extensions', 'asb-bridge', 'index.js'))
    .then((info) => info.isFile(), () => false);
  const openCodeBridgeHome = async () => {
    const record = path.join(env.XDG_CONFIG_HOME || path.join(homeDir, '.config'), 'opencode', 'plugins', 'asb-bridge', 'asb-bridge.json');
    try {
      const parsed = JSON.parse(await fs.readFile(record, 'utf8'));
      if (typeof parsed?.claudeConfigDir === 'string' && path.isAbsolute(parsed.claudeConfigDir)) return parsed.claudeConfigDir;
    } catch { /* No plugin record: the default Claude home. */ }
    return typeof env.CLAUDE_CONFIG_DIR === 'string' && path.isAbsolute(env.CLAUDE_CONFIG_DIR) ? env.CLAUDE_CONFIG_DIR : path.join(homeDir, '.claude');
  };
  // The live inbox check of P2 `canMessage`, without a binder call per row: the set of live row IDs that have a messaging socket,
  // from ONE read of the private registry folders of the enabled sources per scan; a send checks again with the binder. A Desktop
  // record keys by `hostSessionId` (the Desktop row's externalId); a Claude Code CLI record (`cli`) keys by `sessionId` (the CLI
  // row's externalId, contract H1); an OpenCode Bridge record (`opencode-asb-bridge`) keys by `sessionId` too, the bridge ID of
  // `opencodeBridgeId(appId)` (contract H2), so an OpenCode row's check is exact and cannot meet a Desktop or CLI key.
  const liveDesktopInboxes = async (sources, machine, threads = []) => {
    const readFolder = options.readClaudeRegistryFolder
      ?? ((root) => readLiveClaudeRegistryFolder(root, { windows: platform === 'win32' }));
    const desktop = new Set();
    const cli = new Set();
    const claudeRecords = new Map();
    const opencode = new Set();
    const codex = new Set();
    const agy = new Set();
    const pi = new Set();
    const mcode = new Set();
    if (!machine.machineId) return { claudeRecords, desktop, cli, opencode, codex, agy, pi, mcode };
    // Each folder once per scan, keyed by its real path (the folder path when it does not resolve), so a home that a Desktop
    // source and a non-Desktop Bridge share is not read twice; every record still feeds its own set.
    const reads = new Map();
    const recordsOf = async (folder) => {
      const root = await fs.realpath(folder).catch(() => folder);
      if (!reads.has(root)) reads.set(root, await readFolder(folder).catch(() => null) || []);
      return reads.get(root);
    };
    // A Desktop record keys by `hostSessionId` (the Desktop row's externalId); a `cli` record by `sessionId` (the CLI row's
    // externalId, contract H1); the same records that the binder accepts, with a messaging socket.
    for (const source of sources) {
      if (!source.enabled || source.provider !== 'claude-desktop-code') continue;
      const folder = path.join(path.dirname(source.projectsDir || DEFAULT_CLAUDE_PROJECTS_DIR), 'sessions');
      const records = await recordsOf(folder);
      claudeRecords.set(source.id, records);
      const owned = new Set();
      for (const record of records) {
        if (record.entrypoint === 'cli') cli.add(record.sessionId);
        if (typeof record.messagingSocketPath !== 'string') continue;
        if (['claude-desktop', 'claude-desktop-3p'].includes(record.entrypoint) && typeof record.hostSessionId === 'string') {
          desktop.add(record.hostSessionId);
        }
        if (record.entrypoint === 'sdk-cli' && boundIo.ownedWake(record.sessionId)?.pid === record.pid) owned.add(record.sessionId);
      }
      // The hidden process that ASB started for a Desktop app row of this source: the binder takes its record.
      if (owned.size) {
        for (const row of threads) {
          if (!row.remote && row.sourceId === source.id && row.provider === 'claude-desktop-code' && row.surface === 'app'
            && row[CLI_SESSION_IDS]?.some((id) => owned.has(id))) desktop.add(row.externalId);
        }
      }
    }
    // The OpenCode Bridge registers in its Claude config home; only when a local OpenCode row can take a message.
    if (sources.some((source) => source.enabled && source.provider === 'opencode')
      && threads.some((row) => !row.remote && row.provider === 'opencode')) {
      for (const record of await recordsOf(path.join(await openCodeBridgeHome(), 'sessions'))) {
        if (typeof record.messagingSocketPath === 'string' && record.entrypoint === 'opencode-asb-bridge'
          && typeof record.sessionId === 'string') opencode.add(record.sessionId);
      }
    }
    // A Codex Bridge record (`codex-asb-bridge`) keys by `sessionId`, the row's externalId (contract H3), like a CLI record.
    // It is in the Claude config home that the receiver uses (`CLAUDE_CONFIG_DIR`, else `~/.claude`).
    if (sources.some((source) => source.enabled && source.provider === 'codex')
      && threads.some((row) => !row.remote && row.provider === 'codex')) {
      for (const record of await recordsOf(path.join(codexRegistryHome(), 'sessions'))) {
        if (typeof record.messagingSocketPath === 'string' && record.entrypoint === 'codex-asb-bridge'
          && typeof record.sessionId === 'string') codex.add(record.sessionId);
      }
    }
    // An agy Bridge record (`agy-asb-bridge`) keys by the agy conversation ID, the row's externalId. The bundle is installed for
    // agy itself, not for a source registry entry, so a local agy row alone asks for the read.
    if (threads.some((row) => !row.remote && row.provider === 'antigravity')) {
      for (const record of await recordsOf(path.join(codexRegistryHome(), 'sessions'))) {
        if (typeof record.messagingSocketPath === 'string' && record.entrypoint === 'agy-asb-bridge'
          && typeof record.sessionId === 'string') agy.add(record.sessionId);
      }
    }
    // A Pi Bridge record (`pi-asb-bridge`) keys by the Pi session ID, the row's externalId. Its sidecar registers in the same home.
    if (threads.some((row) => !row.remote && row.provider === 'pi')) {
      for (const record of await recordsOf(path.join(codexRegistryHome(), 'sessions'))) {
        if (typeof record.messagingSocketPath === 'string' && record.entrypoint === 'pi-asb-bridge'
          && typeof record.sessionId === 'string') pi.add(record.sessionId);
      }
    }
    // An mcode Bridge record keys by `mcodeBridgeId` of the row's externalId (the Bridge takes only UUIDs).
    if (threads.some((row) => !row.remote && row.provider === 'mcode')) {
      for (const record of await recordsOf(path.join(codexRegistryHome(), 'sessions'))) {
        if (typeof record.messagingSocketPath === 'string' && record.entrypoint === 'mcode-asb-bridge'
          && typeof record.sessionId === 'string') mcode.add(record.sessionId);
      }
    }
    return { claudeRecords, desktop, cli, opencode, codex, agy, pi, mcode };
  };
  const nextStepBinder = typeof options.bindMemberTarget === 'function' ? options.bindMemberTarget : defaultBinder;
  // The homes where the receiving engine looks for the target of an exact member send: a CLI or Desktop Code session
  // only in its own source home, a Codex task in the homes that the relay serves.
  const targetHomes = async (type, source) => ['claude-cli', 'claude-local'].includes(type) ? [path.dirname(source.projectsDir || DEFAULT_CLAUDE_PROJECTS_DIR)]
    : type === 'opencode' ? [await openCodeBridgeHome()]
      // These CLI receivers register in a Claude config home of the relay.
      : ['codex', 'agy', 'pi', 'mcode'].includes(type)
        ? options.machineRelay ? (await options.machineRelay.homes(registeredLoad ? await registry.read() : [])).homes.map((home) => home.path) : []
        : [];
  const sourceWatchPaths = async () => {
    const sources = await registry.read();
    retainSourceCaches(sources);
    return [
      ...(registry.configPath ? [{ path: path.dirname(registry.configPath), optional: true,
        acceptEvent: (filename) => !filename || filename === path.basename(registry.configPath) }] : []),
      ...sources.filter((source) => source.enabled).flatMap((source) => switchboardWatchPaths(
        source.provider === 'codex' ? { codexDir: source.dataDir } : source.provider === 'opencode' ? { openCodeDir: source.dataDir }
          : source.provider === 'antigravity' ? { agyDir: source.dataDir } : source.provider === 'pi' ? { piDir: source.dataDir }
            : source.provider === 'mcode' ? { mcodeDir: source.dataDir } : { appDir: source.dataDir, projectsDir: source.projectsDir }).filter((spec) =>
            spec.source === (['codex', 'opencode', 'antigravity', 'pi', 'mcode'].includes(source.provider) ? source.provider : 'claude'))),
    ];
  };
  // The check reads the rows of the server made below; it runs only after a request.
  const bridgeCoverage = typeof options.runBridgeCli === 'function' ? createBridgeCoverage({ runCli: options.runBridgeCli,
    readSources: () => registry.read(), readThreads: async () => (await server.dashboardForRequest()).threads || [],
    machine: () => {
      const identity = options.machineIdentity?.();
      return { machineId: identity?.machineId || '', name: identity?.machineName || localMachineName(), asbVersion: options.asbVersion || APP_VERSION };
    }, platform, group: options.machineGroup || null, relay: options.machineRelay || null }) : null;
  const activityMachine = () => {
    const identity = options.machineIdentity?.();
    return { machineId: identity?.machineId || '', name: identity?.machineName || localMachineName() };
  };
  const group = options.machineGroup || null;
  // Board sync (src/board-sync.mjs): its file is next to pending.json.
  const boardSync = group ? createBoardSync({ tracker, group,
    file: options.boardSyncStatePath ?? (tracker.statePath ? path.join(path.dirname(tracker.statePath), BOARD_SYNC_FILE) : ''),
    onChange: () => server.invalidateDashboard('board-sync', { hard: false }) }) : null;
  let localChanges = 0;
  let localRows = new Map();
  const busy = () => [...rowCache.values()].some(({ row }) => !row.archived && row.state === 'working');
  const changes = options.usageLedgerFile ? () => localChanges : null;
  // Contract 2.3 and 4: the token usage of the registered sources and the group. It scans and downloads only when asked.
  // The fetch, cache, and home options are for tests only.
  const usage = options.activityUsage ? null : createActivityUsage({ readSources: async () => registeredLoad ? registry.read() : [],
    members: group ? () => group.activity('all') : null,
    busy, changes,
    machine: activityMachine, ...(options.usageFetch ? { fetch: options.usageFetch } : {}),
    ...(options.usageCacheDir ? { cacheDir: options.usageCacheDir } : {}),
    ...(options.usageHomeDir ? { homeDir: options.usageHomeDir, env: {} } : {}), ledgerFile: options.usageLedgerFile || '' });
  // The rows give the session titles; a board that cannot be read gives none.
  const sessionTitles = async () => usageSessionTitles(await server.dashboardForRequest().catch(() => null));
  const activityUsage = options.activityUsage || {
    report: async (period) => {
      await usage.ready();
      const [members, title] = await Promise.all([group ? group.activity(period).catch(() => []) : [], sessionTitles()]);
      return usage.report(period, members, { title });
    },
    localHourly: async (period) => { await usage.ready(); return usage.localHourly(period, { title: await sessionTitles() }); },
    ...(usage.exportAll ? { exportAll: async () => usage.exportAll(group ? await group.activity('all').catch(() => []) : []),
      importAll: (document) => usage.importAll(document) } : {}),
  };
  // The daily backups use the group-aware export, so every member is in each file.
  const backup = usage?.exportAll && options.usageBackupFile ? createUsageBackup({ settingsFile: options.usageBackupFile,
    exportAll: () => activityUsage.exportAll(), machineId: () => activityMachine().machineId, platform }) : null;
  if (backup) activityUsage.backup = backup;
  // Contract 2.1, 2.2, and 4: the bridge databases of the registered sources, the cached rows (never a forced scan), and the group.
  const readMessageSources = async () => registeredLoad ? registry.read() : [];
  const claudeMessages = createClaudeMessages({ readSources: readMessageSources,
    stateFile: options.usageLedgerFile ? path.join(options.usageCacheDir || cacheDir(), 'usage', 'claude-message-cache.json') : '' });
  const activityMessages = createActivityMessages({ readSources: readMessageSources, claudeMessages,
    dashboard: () => server.dashboardForRequest(), machine: activityMachine, group, activityUsage, busy, changes });
  const claudeQuestions = options.claudeQuestions || createClaudeQuestions();
  const openCodexApprovals = () => claudeQuestions.openRecords().filter((record) => record.provider === 'codex' && record.kind === 'approval');
  const openAgyApprovals = () => claudeQuestions.openRecords().filter((record) => record.provider === 'antigravity' && record.kind === 'approval' && record.onScreen === true);
  const inboxStatus = (row, inboxes) => {
    // Contract H1: a Desktop app row (`hostSessionId` inbox) and a Claude Code CLI row with a reader (`sessionId` inbox) can
    // message; a shared-source CLI row has no single origin, so it stays unsupported. Contract H2: a local OpenCode row with
    // the Bridge (its `opencodeBridgeId` inbox) can message; an archived row and a remote-cache row are unsupported.
    // Contract H3: a local Codex row with the Bridge (its `sessionId` inbox, the row's externalId) can message, with the same
    // archived and remote-cache rule.
    const desktopRow = row.provider === 'claude-desktop-code'
      && (row.surface === 'app' || (row.surface === 'cli' && row.chat === true && !row[SHARED_CLI]));
    const openCodeRow = row.provider === 'opencode' && !row.archived && !row.remoteCache;
    const codexRow = row.provider === 'codex' && !row.archived && !row.remoteCache;
    // An agy row (Antigravity CLI) takes a message through its Bridge receiver (kitty typing or the Stop hook). The kitty
    // socket decides how it arrives, not whether it can.
    const agyRow = row.provider === 'antigravity' && !row.archived && !row.remoteCache && row.isSubagent !== true;
    // A Pi row takes a message only while the sidecar of its ASB Pi extension has a live receiver.
    const piRow = row.provider === 'pi' && !row.archived && !row.remoteCache;
    const mcodeRow = row.provider === 'mcode' && !row.archived && !row.remoteCache;
    if (desktopRow && row.surface === 'cli') {
      const candidates = sessionCandidates(inboxes.claudeRecords.get(row.sourceId) ?? [], row.externalId);
      return { supported: true, live: candidates.length === 1 && candidates[0].entrypoint === 'cli' };
    }
    const live = desktopRow ? inboxes.desktop.has(row.externalId) : openCodeRow ? inboxes.opencode.has(opencodeBridgeId(String(row.externalId)))
      : codexRow ? inboxes.codex.has(row.externalId) : agyRow ? inboxes.agy.has(row.externalId)
        : piRow ? inboxes.pi.has(row.externalId) : mcodeRow ? inboxes.mcode.has(mcodeBridgeId(row.externalId)) : false;
    return { supported: desktopRow || openCodeRow || codexRow || agyRow || piRow || mcodeRow, live };
  };
  const resolveSession = async (request, dashboard, context) => {
    const result = resolveSessionReference(request, context ?? await referenceContext(dashboard));
    if (!request.configDir || !result.ok || result.availability !== 'found' || !['local', 'member'].includes(result.location)
      || !result.identity) return result;
    const rows = dashboard.threads.filter((row) => row.reference === result.identity.reference);
    if (rows.length !== 1) return result;
    const keys = (result.location === 'local' ? sessionMessageKeys(dashboard).keysByRow : dashboard[MEMBER_MESSAGE_KEYS])?.get(rows[0].id);
    if (!keys?.length) return result;
    const registry = await privateRegistry(request.configDir);
    if (!registry) return result;
    const candidates = registry.records.filter((record) => (record.entrypoint === 'asb-relay') === (result.location === 'member')
      && keys.includes(record.sessionId));
    if (candidates.length !== 1) return result;
    const { name } = candidates[0];
    if (typeof name === 'string' && name.length && !PHONE_NAME.test(name.trim())
      && registry.records.filter((record) => record.name === name).length === 1) result.sendName = name;
    return result;
  };
  const programs = new Map();
  const resumeOptions = { platform, ...options.sessionResume, findExecutable(name) {
    if (!programs.has(name)) programs.set(name, (options.sessionResume?.findExecutable ?? findExecutable)(name));
    return programs.get(name);
  } };
  const resumeKind = (row) => !row.remote && !row.remoteCache && !row.archived && row.surface === 'cli'
    && (row.provider === 'codex' || (row.provider === 'antigravity' && !row.isSubagent) || (row.provider === 'pi' && Boolean(row[PI_SESSION_FILE]))
      || row.provider === 'mcode' || (row.provider === 'claude-desktop-code' && row.chat === true && !row[SHARED_CLI]));
  const limitedOpen = createOpenLimit(options.sessionResume?.now);
  const desktopWake = options.desktopWake ?? createDesktopWake({ platform, env, homeDir, procDir: options.procDir ?? options.sessionResume?.procDir });
  const profileDir = (source) => path.resolve(path.dirname(source.projectsDir || DEFAULT_CLAUDE_PROJECTS_DIR));
  // The source of a local Desktop app row that the wake config covers. Another profile keeps today's open: its history never goes to
  // the wake proxy.
  const wakeSource = (row, sources, config) => {
    if (!config || row.provider !== 'claude-desktop-code' || row.surface !== 'app' || row.remote || row.remoteCache || row.archived
      || !row[WAKE_LAUNCH]) return null;
    const source = sources.find((item) => item.id === row.sourceId && item.enabled);
    return source && source.provider === row.provider && (!row[SOURCE_DIR] || source.dataDir === row[SOURCE_DIR])
      && profileDir(source) === config.configDir ? source : null;
  };
  // A live answer for a woken row holds its hidden process: the caller sends to it next.
  const holdWoken = (row) => { for (const id of row[CLI_SESSION_IDS] ?? []) desktopWake.hold?.(id); };
  // A closed local Desktop app row starts with no window when the wake config exists; null keeps today's open in the app. A send
  // (`sending`) does not trust the cached Working state: the wake itself checks for a live process of the session.
  const wakeDesktop = async (row, context, sending = false) => {
    let config;
    try { config = await desktopWake.config(); } catch (error) {
      return { result: 'refused', message: error.code === 'wake-config' ? error.message : 'ASB cannot read its wake config.' };
    }
    const source = wakeSource(row, context.sources, config);
    if (!source) return null;
    const inboxes = await liveDesktopInboxes(context.sources, context.machine, [row]);
    if (inboxStatus(row, inboxes).live || (!sending && row.state === 'working')) {
      holdWoken(row);
      return { result: 'live' };
    }
    return limitedOpen(row.reference || row.id, () => desktopWake.wake({ externalId: row.externalId, cwd: row.cwd,
      cliSessionIds: row[CLI_SESSION_IDS], ...row[WAKE_LAUNCH] }, { appDir: source.dataDir, configDir: profileDir(source), config }));
  };
  // Wake on send: when the bind of a send finds no live receiver for a closed Desktop app row that ASB can wake, ASB wakes it (the
  // same limits as an open), waits for its hidden process, and binds once more. Busy and stopping are a wait inside the budget.
  // A check with no time to send (remainingMs 0, for example the next-step card of each scan) never starts a process.
  // The member relay asks with `wakeReady` (its read-only resolve: such a row is ready, and nothing starts) and `wakeWithinMs` (its
  // deliver: the time before its relay write; when that ends, the answer is binding-expired, a reason that every sender knows).
  const bindOrWake = async (request, context, bind) => {
    const first = await bind();
    if (first?.ok === true || first?.code !== 'not-live') return first;
    const row = context.threads.find((item) => !item.remote && item.reference === request.reference);
    if (!row || row.provider !== 'claude-desktop-code' || row.surface !== 'app') return first;
    // The same rule as the row's canMessage: canWake from the scan, and the wake config now.
    const wakeReady = async () => row.canWake === true && Boolean(wakeSource(row, context.sources, await desktopWake.config().catch(() => null)));
    if (!(request.remainingMs > 0)) return request.wakeReady === true && await wakeReady() ? { apiVersion: 1, ok: true, wakeReady: true } : first;
    const refusedWake = (message) => ({ apiVersion: 1, ok: false, code: 'wake-refused', message });
    const outOfTime = Number.isFinite(request.wakeWithinMs)
      ? () => ({ apiVersion: 1, ok: false, code: 'binding-expired', message: notSentMessage('binding-expired') })
      : () => refusedWake('ASB could not start this session in time. Try again in a moment.');
    const budgetMs = Math.min(options.wakeWaitMs ?? WAKE_WAIT_MS, request.wakeWithinMs ?? Infinity);
    // Too little time to wake and bind: no process starts.
    if (budgetMs <= WAKE_POLL_MS) return await wakeReady() ? outOfTime() : first;
    const owned = () => (row[CLI_SESSION_IDS] ?? []).some((id) => desktopWake.ownedProcess?.(id));
    const endAtMs = Date.now() + budgetMs;
    let started = false;
    for (;;) {
      // One start for each send: a process that ends before it takes the message is not started again.
      if (started && !owned()) return refusedWake('The session stopped before it took the message. Try again in a moment.');
      const woken = await wakeDesktop(row, context, true);
      if (!woken) return first;
      if (woken.result === 'refused' && woken.code !== 'busy') return refusedWake(woken.message);
      if (woken.result === 'opened') started = true;
      if (woken.result !== 'refused') {
        const bound = await bind();
        if (bound?.ok === true || bound?.code !== 'not-live') return bound;
        // Another process of the session, not one that ASB started: no wake can make it take the message.
        if (woken.result === 'live' && !owned()) return bound;
      }
      if (Date.now() + WAKE_POLL_MS >= endAtMs) return outOfTime();
      await delay(WAKE_POLL_MS);
    }
  };
  const resumeRow = async (row, context) => {
    const source = context.sources.find((item) => item.id === row.sourceId && item.enabled);
    const refused = { result: 'refused', message: 'ASB cannot open this session.' };
    if (row.provider === 'claude-desktop-code' && row.surface === 'app') return await wakeDesktop(row, context) ?? refused;
    if (!resumeKind(row) || !source || source.provider !== row.provider || (row[SOURCE_DIR] && source.dataDir !== row[SOURCE_DIR])) return refused;
    const claude = row.provider === 'claude-desktop-code';
    const inboxes = await liveDesktopInboxes(context.sources, context.machine, [row]);
    if (inboxStatus(row, inboxes).live || row.state === 'working' || row.provider === 'mcode' && row.state === 'waiting'
      || row.canFocus || row[PI_LIVE] || (claude && inboxes.cli.has(row.externalId))
      || (row.provider === 'mcode' && ['linux', 'win32'].includes(resumeOptions.platform) && await mcodeOpenCheck(resumeOptions)(row.externalId))) {
      return { result: 'live' };
    }
    if (claude && context.threads.some((app) => !app.remote && app.surface === 'app'
      && app[CLI_SESSION_IDS]?.some((id) => id.toLowerCase() === row.externalId.toLowerCase()))) return refused;
    const home = claude ? path.dirname(source.projectsDir || DEFAULT_CLAUDE_PROJECTS_DIR) : source.dataDir;
    return limitedOpen(row.reference || row.id, () => resumeSession(row, home, resumeOptions));
  };
  const openThread = async (thread, activationToken, via) => {
    if (via === 'resume') {
      const context = await referenceContext(await server.dashboardForRequest());
      const result = await resumeRow(thread, context);
      if (result.result === 'live') throw new Error('This session is live in another window.');
      if (result.result === 'refused') throw new Error(result.message);
      return { opened: true, method: thread.surface === 'app' ? 'wake' : 'cli-resume' };
    }
    const source = registeredLoad ? (await registry.read()).find((item) => item.id === thread.sourceId && item.enabled) : null;
    if (registeredLoad && !source) throw new Error('This session source is no longer enabled.');
    if (source && !source.builtin && !source.launcher) throw new Error('This app profile needs its own installed app launcher.');
    if (source && (source.provider !== thread.provider || thread[SOURCE_DIR] && source.dataDir !== thread[SOURCE_DIR])) {
      throw new Error('This session source changed. Refresh ASB before opening it.');
    }
    const result = await open(thread, { ...(via ? { via } : {}), ...(source ? { launcher: source.launcher } : {}), ...(activationToken ? { activationToken } : {}) });
    // The engine sends the event from its own open route (brief OR item 1): every origin gets it, and a member row gets none.
    // With Persistent unread off, an open reads the row: the group gets this read as a mark-read.
    if (result.opened && !tracker.persistentUnread) {
      await tracker.acknowledge(thread.id);
      tracker.apply(thread);
      await boardSync?.record(thread.id, { read: { value: 'read' } });
    }
    return result;
  };
  const openSessionForAgent = async (request, dashboard) => {
    const context = await referenceContext(dashboard);
    const resolved = await resolveSession(request, dashboard, context);
    const reference = resolved.identity?.reference;
    const reply = { apiVersion: 1, ok: true, command: 'open-session', compactReference: reference ? formatCompactReference(reference) : null };
    const refuse = (message = 'ASB cannot open this session.', code) => ({ ...reply, result: 'refused', message, ...(code ? { code } : {}) });
    if (!resolved.ok) return refuse(resolved.message, resolved.code);
    if (resolved.location === 'member') {
      // A member session that its member can send to now (a live one, or a closed Desktop session that it can wake) gets one
      // on-demand proxy row here. Nothing starts on the member before a message. An older member never answers ready.
      const machineName = resolved.display.machineName;
      const rows = resolved.availability === 'found' && reference ? context.threads.filter((row) => row.remote && row.reference === reference) : [];
      const opened = rows.length === 1 && await options.machineRelay?.openOnDemand?.({ identity: resolved.identity,
        sessionIds: dashboard[MEMBER_MESSAGE_KEYS]?.get(rows[0].id) ?? [], name: rows[0].title });
      // A proxy row that already has a Send name stays live; else only a ready member gives an on-demand row.
      if (!opened && !resolved.sendName) return refuse(`Open it on ${machineName}.`);
      const member = { location: 'member', notes: [`If the session is closed on ${machineName}, ASB there starts it with no window for one turn when it gets a message.`] };
      return { ...reply, ...member, ...(resolved.sendName ? { result: 'live', sendName: resolved.sendName } : { result: 'opened' }) };
    }
    if (resolved.availability !== 'found') return refuse(notSentMessage(resolved.availability), resolved.availability);
    if (!reference || resolved.location !== 'local') return refuse();
    const rows = context.threads.filter((row) => row.reference === reference);
    if (rows.length !== 1) return refuse(notSentMessage('ambiguous-identity'), 'ambiguous-identity');
    const [row] = rows;
    const sendName = resolved.sendName ? { sendName: resolved.sendName } : {};
    if (resumeKind(row)) {
      const result = await resumeRow(row, context);
      return { ...reply, ...result, ...(result.result === 'live' ? sendName : {}) };
    }
    const claude = row.provider === 'claude-desktop-code';
    const inboxes = await liveDesktopInboxes(context.sources, context.machine, [row]);
    const { supported, live } = inboxStatus(row, inboxes);
    if (!supported || row.provider === 'antigravity') return refuse();
    if (live) {
      if (claude && row.surface === 'app') holdWoken(row);
      return { ...reply, result: 'live', ...sendName };
    }
    const woken = claude && row.surface === 'app' ? await wakeDesktop(row, context) : null;
    if (woken) return { ...reply, ...woken, ...(woken.result === 'live' ? sendName : {}) };
    return { ...reply, ...await limitedOpen(reference, async () => {
      if (row.provider !== 'opencode' && row.surface !== 'app') return refuse();
      if (!(await openThread(row)).opened) return refuse();
      const notes = [];
      if (claude) {
        notes.push('Claude Desktop starts it when you select it.');
        if (inboxes.desktop.size >= 10) notes.push('Claude Desktop has 10 live sessions. This open can close an idle one.');
      }
      return { result: 'opened', ...(notes.length ? { notes } : {}) };
    }) };
  };
  const server = createAsbServer({
    env, platform,
    openSessionForAgent,
    dashboardWatchDebounceMs: 250,
    claudeQuestions,
    answerAgy: options.answerAgy || ((thread, questions, items) => answerAgyInKitty({
      dataDir: thread[SOURCE_DIR] || agyRecordsDir(), id: thread.externalId, questions, items,
      procDir: options.procDir, startOf: options.startOf,
    })),
    approveAgy: options.approveAgy || ((thread, approval, decision) => approveAgyInKitty({
      dataDir: thread[SOURCE_DIR] || agyRecordsDir(), id: thread.externalId, approval, decision,
      procDir: options.procDir, startOf: options.startOf,
    })),
    // Windows types into the console of the live mcode (Windows Terminal); Linux into its kitty window.
    answerMcode: options.answerMcode || ((thread, questions, items, requestAtMs) => platform === 'win32'
      ? answerMcodeInConsole({ recordsDir: mcodeRecordsDir(), id: thread.externalId, questions, items, requestAtMs })
      : answerMcodeInKitty({ dataDir: mcodeRecordsDir(), id: thread.externalId, questions, items, requestAtMs, procDir: options.procDir, startOf: options.startOf })),
    approveMcode: options.approveMcode || ((thread, approval, decision, requestAtMs) => platform === 'win32'
      ? approveMcodeInConsole({ recordsDir: mcodeRecordsDir(), id: thread.externalId, approval, decision, requestAtMs })
      : approveMcodeInKitty({ dataDir: mcodeRecordsDir(), id: thread.externalId, approval, decision, requestAtMs, procDir: options.procDir, startOf: options.startOf })),
    watchAgy: options.watchAgy || ((requestId, sessionKey, approval) => watchAgyApproval({
      dataDir: agyRecordsDir(), id: sessionKey, approval, procDir: options.procDir, startOf: options.startOf,
      isOpen: () => claudeQuestions.openRecords().some((record) => record.requestId === requestId),
      onMatch: () => claudeQuestions.setOnScreen(requestId, true),
      onGone: () => claudeQuestions.close(requestId),
    })),
    phonePaired: async () => ((await options.phoneGateway?.devices?.()) || []).length > 0,
    phoneSeenWithin: async (ms) => {
      const devices = await options.phoneGateway?.devices?.();
      const since = (options.now ?? Date.now)() - ms;
      return devices?.some(({ lastSeenAtMs }) => lastSeenAtMs > 0 && lastSeenAtMs >= since) ?? false;
    },
    appVersion: APP_VERSION,
    rootDir: ROOT_DIR,
    sourcesPath: registry.configPath,
    // The next-step answer (contract, Answer): the binder, the machine ID of the scans, and the relay state.
    bindMemberTarget: nextStepBinder,
    scannedMachineId: () => options.machineIdentity?.().machineId || '',
    relayRunning: () => options.machineRelay?.running?.() === true,
    // The phone message switch (contract P2); the engine passes the gateway's `messageReady`.
    messageReady: () => options.messageReady?.() === true,
    // Contract P2b §2: the home's member-chat gate on the loopback chat route.
    sendTextReady: () => options.phoneGateway?.sendTextReady?.() === true,
    readSourcesRevision: async () => appSourcesRevision(await registry.read()),
    readSources: async () => registeredLoad ? registry.read() : [],
    claudeHookStatus: async () => registeredLoad ? claudeHookStatus(hookTargets(await registry.read()),
      { launcher: await phoneHookLauncher(options.env ?? process.env, platform), platform }) : [],
    codexHookStatus: async () => registeredLoad ? codexHookStatus(codexHookTargets(await registry.read()),
      { launcher: await phoneHookLauncher(options.env ?? process.env, platform), platform }) : [],
    palettePath: path.join(stateDir(), 'palette.json'),
    dashboardWatchPaths: registeredLoad ? sourceWatchPaths : [],
    dashboardSourceChanged: (source, hint) => {
      if (source === 'codex') invalidateCodexData(hint);
      else { invalidateClaudeData(hint); invalidateClaudeRemoteData(hint); }
    },
    panelMachines: async () => {
      const machine = activityMachine();
      const members = group ? (await group.status().catch(() => ({ members: [] }))).members : [];
      return [{ ...machine, self: true, online: true }, ...members.filter((member) => member.isSelf !== true)
        .map((member) => ({ machineId: member.machineId, name: member.name, self: false, online: member.online === true }))
        .sort((a, b) => {
          const left = `${a.name.toLowerCase()}\0${a.machineId}`, right = `${b.name.toLowerCase()}\0${b.machineId}`;
          return left < right ? -1 : left > right ? 1 : 0;
        })];
    },
    ...options,
    loadDashboard: async ({ sourceScans } = {}) => {
      const sources = registeredLoad ? await registry.read() : null;
      const machine = options.machineIdentity?.() || { machineId: '', machineName: localMachineName() };
      // Only the engine passes reader positions: the first scan waits for their load, and each scan can save them.
      await options.readerPositions?.ready();
      const loaded = await load({ ...(sources ? { sources } : {}), machine, sourceScans, workingStarts, rowCache, loaderCache,
        codexWaits: () => new Map(openCodexApprovals().map((record) => [record.sessionKey, record])),
        agyWaits: () => new Map(openAgyApprovals().map((record) => [record.sessionKey, record])) });
      const nextRows = new Map((loaded.threads || []).filter((row) => !row.remote)
        .map(({ id, state, updatedAtMs, archived }) => [id, [state, updatedAtMs, archived]]));
      if (nextRows.size !== localRows.size || [...nextRows].some(([id, values]) =>
        !localRows.has(id) || values.some((value, index) => value !== localRows.get(id)?.[index]))) localChanges += 1;
      localRows = nextRows;
      options.readerPositions?.scanDone();
      options.onScanDone?.();
      // A server without a machine identity gets no full reference.
      const tagger = machine.machineId ? options.referenceScopes?.() || null : null;
      const tags = sourceScopes(sources, tagger);
      const mcodeOpen = mcodeOpenCheck(resumeOptions);
      const wakeConfig = sources ? await desktopWake.config().catch(() => null) : null;
      for (const row of loaded.threads || []) {
        if (row.remote) continue;
        delete row.canResume;
        delete row.canWake;
        if (row.state !== 'working' && wakeSource(row, sources || [], wakeConfig)) row.canWake = true;
        // Pi and mcode also open in Windows Terminal with PowerShell 7 on Windows.
        const resumePrograms = resumeOptions.platform === 'linux' ? ['kitty', resumeProgram(row.provider)]
          : resumeOptions.platform === 'win32' && ['pi', 'mcode'].includes(row.provider) ? ['wt', 'pwsh', resumeProgram(row.provider)] : null;
        // The resume refuses a Working row (and a Waiting mcode row) as live, so such a row offers no resume.
        if (resumePrograms && resumeKind(row) && !row.canFocus && !row[PI_LIVE] && row.state !== 'working' && !(row.provider === 'mcode' && row.state === 'waiting')
          && (await Promise.all(resumePrograms.map((name) => resumeOptions.findExecutable(name)))).every(Boolean)
          && !(row.provider === 'mcode' && await mcodeOpen(row.externalId))) row.canResume = true;
        // Only a registered source has a tag.
        const scopeTag = tags.get(row.sourceId);
        const sessionReference = shortReference(row);
        const reference = rowReference(row, { machineId: tagger ? machine.machineId : '', sourceId: row.sourceId, scopeTag });
        // A shared CLI row keeps the earlier reasons; it gets no reference and sends no scope tag, so a member cannot make one.
        const assigned = row[SHARED_CLI] && reference.reference ? { referenceUnavailable: 'ambiguous-source' } : reference;
        Object.assign(row, assigned, typeof assigned.reference === 'string' ? { compactReference: formatCompactReference(assigned.reference) } : {},
          scopeTag && !row[SHARED_CLI] ? { referenceScope: scopeTag } : {}, sessionReference ? { sessionReference } : {});
      }
      // The next-step card of a local Desktop row: whether the answer can go out now, read at each build (contract, Row field).
      // The flag is set whenever a card exists, so a member reply and a switch change see the same check; the row's `question`
      // field is still sent only while the answer switch is on.
      if (loaded.threads.some((row) => row[NEXT_STEP])) {
        const context = await referenceContext(loaded);
        const relayReady = options.machineRelay?.running?.() === true;
        const boundTo = (row) => nextStepBinder({ reference: row.reference, msgId: randomUUID(), remainingMs: 0, wakeReady: true }, context).catch(() => null);
        for (const row of loaded.threads) {
          const card = row[NEXT_STEP];
          if (!card) continue;
          // The same live inbox check as the binder: one binding with no message.
          const bound = typeof row.reference === 'string' && row.reference ? await boundTo(row) : null;
          const inbox = bound?.ok === true && bound.wakeReady !== true;
          const wake = bound?.ok === true && bound.wakeReady === true;
          card.live = (inbox || wake) && relayReady;
          card.unavailable = inbox || wake ? 'Answer on the PC: the ASB message relay is not running.' : 'Open the session on the PC to answer.';
        }
      }
      // Before the merge, the rows are local only: they set the scan interval of this engine.
      const localRefreshIntervalMs = switchboardRefreshInterval(loaded);
      const scanAtMs = (options.now ?? Date.now)();
      let approvalDueAtMs = Infinity;
      for (const row of loaded.threads) {
        if (row.remote) continue;
        // A Claude record is for a CLI session ID; another app's record is for the row's own ID in that app.
        const keys = row[CLI_SESSION_IDS] ? row[CLI_SESSION_IDS].map((id) => ['claude', id]) : [[row.provider, row.externalId]];
        const open = (kind) => keys.map(([provider, key]) => claudeQuestions.forSession(provider, key, kind)).find(Boolean);
        Object.defineProperty(row, CLAUDE_QUESTION, { configurable: true, get: () => {
          const approval = open('approval'), question = open('question');
          return [...(approval ? [{ kind: 'approval', requestId: approval.requestId, approval: approval.approval, createdAtMs: approval.createdAtMs }] : []),
            ...(question ? [{ kind: 'question', requestId: question.requestId, questions: question.questions, createdAtMs: question.createdAtMs }] : [])];
        } });
        // An open approval of a Waiting row that the reader does not show as one (a question wait hides the permission dialog) asks
        // for action too, after the same grace as a reader wait. Its time is the request's own, for the read mark and the mute.
        const approval = row.state === 'waiting' && !row.actionRequired && open('approval');
        if (approval && scanAtMs >= approval.createdAtMs + CLAUDE_APPROVAL_GRACE_MS) {
          row.actionRequired = true;
          row[ACTION_AT] = approval.createdAtMs;
        } else if (approval) approvalDueAtMs = Math.min(approvalDueAtMs, approval.createdAtMs + CLAUDE_APPROVAL_GRACE_MS);
      }
      if (approvalDueAtMs < Infinity) {
        Object.defineProperty(loaded, 'nextStatusCheckAtMs', { value: Math.min(loaded.nextStatusCheckAtMs || Infinity, approvalDueAtMs), configurable: true });
      }
      // The group export needs inbox status even without phone access. Clear the fields first on reused rows.
      // `not-live` comes from ONE read of the private registries per scan, not from a binder call per row. The local rows go before
      // the merge, so the group export (taken inside it) carries their fields (contract P2b §3).
      const messageRows = options.messageReady?.() === true;
      const checkInboxes = messageRows || options.machineGroup?.memberIds?.()?.length > 0;
      const inboxes = checkInboxes ? await liveDesktopInboxes(sources || [], machine, loaded.threads) : null;
      const relayReady = checkInboxes && options.machineRelay?.running?.() === true;
      for (const row of loaded.threads) {
        delete row.canMessage;
        delete row.canAttach;
        delete row.messageReason;
        if (!checkInboxes || row.remote) continue;
        const { supported, live } = inboxStatus(row, inboxes);
        const ambiguous = live && row.provider === 'claude-desktop-code' && row.surface === 'cli'
          && ambiguousClaudeSource(loaded.threads, row.externalId, row.reference);
        // A closed Desktop row that ASB can wake takes a message: the send wakes it.
        const reason = !supported || ambiguous ? 'unsupported' : !live && !row.canWake ? 'not-live' : !relayReady ? 'relay' : '';
        // Keep board-only capabilities available to the group export but out of local dashboard JSON.
        Object.defineProperty(row, 'canMessage', { value: !reason, enumerable: messageRows, configurable: true });
        if (messageRows && row.canMessage) row.canAttach = true;
        if (reason) Object.defineProperty(row, 'messageReason', { value: reason, enumerable: messageRows, configurable: true });
      }
      options.machineGroup?.merge(loaded);
      // A member's own `false` with its reason never becomes a composer.
      for (const row of loaded.threads) {
        if (!row.remote) continue;
        const memberValue = typeof row.canMessage === 'boolean' ? row.canMessage : null;
        const memberReason = typeof row.messageReason === 'string' ? row.messageReason : undefined;
        delete row.canMessage;
        delete row.canAttach;
        delete row.messageReason;
        if (!messageRows && !row[MEMBER_BOARD_CHAT] && row.chat !== true) continue;
        // Contract H1: a member's Desktop app row and its Claude Code CLI row keep the member's own fields. The member sends
        // `chat` only for a row with a reader; a boolean canMessage from it is the other evidence for a CLI row. Contract H2:
        // a member's local OpenCode row keeps its own fields when it has a reader (`chat`). Contract H3: so does a member's local
        // Codex row when it marks the row `chat` (a resolvable rollout).
        const supported = memberValue !== null && ((row.provider === 'claude-desktop-code'
          && (row.surface === 'app' || (row.surface === 'cli' && (row.chat === true || memberValue === true))))
          || ((row.provider === 'opencode' || row.provider === 'codex' || row.provider === 'pi' || row.provider === 'mcode') && row.chat === true)
          || row.provider === 'antigravity');
        row.canMessage = supported && memberValue === true;
        if (messageRows && row.canMessage && row[MEMBER_FILES]) row.canAttach = true;
        if (!supported) row.messageReason = 'unsupported';
        else if (!row.canMessage && memberReason) row.messageReason = memberReason;
      }
      if (loaded.threads.some((row) => row[OFFLINE_MEMBER])) Object.defineProperty(loaded, 'nextStatusCheckAtMs',
        { value: Math.min(loaded.nextStatusCheckAtMs || Infinity, Date.now() + 30_000), configurable: true });
      const dashboard = await tracker.observe(loaded, options.machineGroup?.memberIds?.());
      dashboard.sourcesRevision = sources ? appSourcesRevision(sources) : null;
      // Close the phone requests that the PC answered. The getters read the open record live, also for a cached member export.
      claudeQuestions.reconcile('claude', 'question', new Set(dashboard.threads.flatMap((row) => row[QUESTION_SESSIONS] || [])));
      // A question wait can hide a permission dialog, so it neither keeps nor closes an open approval of its session.
      claudeQuestions.reconcile('claude', 'approval', new Set(dashboard.threads.flatMap((row) => row[APPROVAL_SESSIONS] || [])),
        new Set(dashboard.threads.flatMap((row) => row[QUESTION_WAIT_SESSIONS] || [])));
      claudeQuestions.reconcile('opencode', 'approval', new Set(dashboard.threads.flatMap((row) => row[OPENCODE_APPROVAL_SESSIONS] || [])));
      claudeQuestions.reconcile('opencode', 'question', new Set(dashboard.threads.flatMap((row) => row[OPENCODE_QUESTION_SESSIONS] || [])));
      claudeQuestions.reconcile('antigravity', 'question', new Set(
        dashboard.threads.filter((row) => !row.remote && row.provider === 'antigravity'
          && (row.userQuestionBlocking === true || (row.state === 'waiting' && row.questionPending === true))).map((row) => row.externalId)));
      claudeQuestions.reconcile('mcode', 'question', new Set(dashboard.threads.filter((row) => !row.remote && row.provider === 'mcode'
        && row.userQuestionBlocking === true).map((row) => row.externalId)));
      // The hook writes the PermissionRequest record just before it opens the approval, so any later hook event of the session ends it.
      // An interrupted turn has no hook event: then the idle local row, from the mcode store, ends it.
      const mcodeApprovals = claudeQuestions.openRecords().filter((record) => record.provider === 'mcode' && record.kind === 'approval');
      if (mcodeApprovals.length) {
        const records = new Map((await (resumeOptions.hookRecords || (() => readMcodeRecords(mcodeRecordsDir())))())
          .map((record) => [record.conversationId, record]));
        const localRows = new Map(dashboard.threads.filter((row) => !row.remote && row.provider === 'mcode').map((row) => [row.externalId, row]));
        for (const { requestId, sessionKey, createdAtMs } of mcodeApprovals) {
          const record = records.get(sessionKey), row = localRows.get(sessionKey);
          if (record?.state !== 'question' || record.stateAtMs > createdAtMs
            || (row?.state === 'idle' && row.updatedAtMs > createdAtMs)) claudeQuestions.close(requestId);
        }
      }
      const codexRecords = openCodexApprovals();
      if (codexRecords.length) {
        const localCodex = new Set(dashboard.threads.filter((row) => !row.remote && row.provider === 'codex').map((row) => row.externalId));
        for (const { requestId, sessionKey } of codexRecords) if (!localCodex.has(sessionKey)) claudeQuestions.close(requestId);
      }
      // The sound baseline keeps the bits of an offline member's rows, so its return plays only what is new.
      sound?.({ ...dashboard, threads: dashboard.threads.filter((row) => !row[OFFLINE_MEMBER]) });
      // Board sync entries apply after the sound check: what they change plays no sound and starts none (advisor A3).
      if (await boardSync?.scan(dashboard)) {
        const nowMs = Number(dashboard.generatedAtMs || Date.now());
        for (const row of dashboard.threads) tracker.apply(row, nowMs);
        dashboard.pinnedOrder = [...tracker.pinnedOrder];
        sound?.({ ...dashboard, threads: dashboard.threads.filter((row) => !row[OFFLINE_MEMBER]) }, { quiet: true });
      }
      if (registeredLoad && registry.warning) dashboard.providers.push({ id: 'asb-sources', label: 'ASB', status: 'warning', message: registry.warning });
      dashboard.refreshIntervalMs = switchboardRefreshInterval(dashboard);
      Object.defineProperty(dashboard, 'localRefreshIntervalMs', { value: localRefreshIntervalMs });
      return dashboard;
    },
    resolveSession,
    resolveBound: async (request, dashboard) => {
      const context = await referenceContext(dashboard);
      return bindOrWake(request, context, () => bindLocalTarget(request, context, boundIo));
    },
    listReferences: async (request, dashboard) => referencesForList(request, await referenceContext(dashboard), boundIo,
      options.machineRelay?.remotePeers?.().peers ?? []),
    sendMember: async ({ reference, caller, mode, message, remainingMs }, dashboard) => {
      const startedAt = Date.now();
      const reply = (outcome, code) => ({ apiVersion: 1, pid: process.pid, msgId: message?.msgId ?? null, outcome,
        ...(outcome === 'not-sent' ? { code, message: notSentMessage(code) } : {}) });
      const target = await memberTarget({ reference, caller }, await referenceContext(dashboard), boundIo);
      if (!target.ok) return reply('not-sent', target.code);
      if (!options.machineRelay?.sendExact) return reply('not-sent', 'unknown-machine');
      const result = await options.machineRelay.sendExact({ identity: target.identity,
        sender: { sessionId: caller.runtimeSessionId, name: target.name, mode, agent: 'codex' }, message,
        remainingMs: Math.max(0, remainingMs - (Date.now() - startedAt)), returnTo: target.returnTo, receiptReference: reference });
      return reply(result.outcome, result.reason);
    },
    listSources: (dashboard) => registry.report(dashboard),
    updateSource: async (source, revision) => { const saved = await registry.update(source, revision); retainSourceCaches(await registry.read()); invalidateCodexData(); invalidateClaudeData(); invalidateClaudeRemoteData(); invalidateOpenCodeData(); invalidateOpenCodeRune(); return saved; },
    removeSource: async (id, revision) => { const saved = await registry.remove(id, revision); retainSourceCaches(await registry.read()); invalidateCodexData(); invalidateClaudeData(); invalidateClaudeRemoteData(); invalidateOpenCodeData(); invalidateOpenCodeRune(); return saved; },
    // Each user action also goes to the board sync, which pushes it to the group. A synced change uses the tracker directly.
    markUnreadThread: async (thread) => {
      await tracker.markUnread(thread.id);
      tracker.apply(thread);
      await boardSync?.record(thread.id, { read: { value: 'unread' } });
    },
    markReadThread: async (thread) => {
      await tracker.acknowledge(thread.id);
      tracker.apply(thread);
      await boardSync?.record(thread.id, { read: { value: 'read' } });
    },
    discardThread: (thread, enabled, next) => {
      if (thread.remote) throw Object.assign(new Error('Mark read when done does not work on a session on another machine.'), { statusCode: 400, expose: true });
      return tracker.setDiscard(thread, enabled, next);
    },
    drawerThread: async (thread, enabled, untilMs, atMs) => {
      await tracker.setDrawer(thread, enabled, untilMs, atMs);
      await boardSync?.record(thread.id, { drawer: { value: enabled, untilMs } });
    },
    muteThread: async (thread, enabled, untilMs, atMs) => {
      await tracker.setMuted(thread, enabled, untilMs, atMs);
      await boardSync?.record(thread.id, { mute: { value: enabled, untilMs, mutedAtMs: enabled ? atMs : 0 } });
    },
    setUnreadSettings: (enabled, dashboard) => tracker.setPersistentUnread(enabled, dashboard),
    pinThread: async (thread, action, body) => {
      const order = action === 'move-pin' ? await tracker.movePin(thread.id, body)
        : await tracker.setPinned(thread.id, action === 'pin');
      tracker.apply(thread);
      await boardSync?.record(thread.id, action === 'move-pin' ? {} : { pin: { value: action === 'pin' } }, true);
      return order;
    },
    openThread,
    sourceToken: options.sourceToken || '',
    bridgeCoverage,
    activityMessages,
    activityUsage,
  });
  boardOpen = () => server.boardOpen();
  // The machine group reads it lazily: the pull of each member and the /peer/v2/board routes.
  server.boardSync = boardSync;
  playBoardSound = (file) => server.playBoardSound(file);
  // The member route GET /peer/v1/bridge (src/phone-gateway.mjs).
  server.bridgeReport = () => bridgeCoverage ? bridgeCoverage.report() : Promise.resolve({ status: 404, body: { error: 'Route is not available.' } });
  // The automatic machine update waits for it.
  server.hasRunningWake = () => desktopWake.running?.() === true;
  // The first engine after a machine update calls it (scripts/asb-engine.mjs).
  server.updateOldBridges = () => bridgeCoverage?.updateOld();
  // The member route GET /peer/v1/activity (src/phone-gateway.mjs): local records only, no text.
  server.activityMember = (period) => activityMessages.memberReply(period);
  // The relay start rule of the phone answer (contract, Delivery): at least one local Claude Desktop Code source is enabled.
  server.enabledDesktopSource = async () => (await registry.read().catch(() => [])).some((source) => source.enabled && source.provider === 'claude-desktop-code');
  // Contract H2: with no other member the relay also runs for an OpenCode-only PC whose Bridge is installed. The Desktop
  // rule stays its own term, so a non-Desktop source never turns it off.
  server.phoneMessageSource = async () => phoneMessageSource(await registry.read().catch(() => []),
    await openCodeBridgeInstalled(), await codexBridgeInstalled(), await agyBridgeInstalled(), await piBridgeInstalled());
  // The engine starts the background usage ledger after its group, and saves the ledger first when it stops.
  server.usageLedger = { start: () => { usage?.start(); backup?.start(); },
    stop: async () => { await backup?.stop(); await (usage?.stop() ?? Promise.resolve()); },
    // For tests: the running usage scan, with its saves.
    idle: () => usage?.idle() ?? Promise.resolve() };
  // The receiving side of an exact member send (src/machine-relay.mjs): this engine's own binding, from the cached rows, with the
  // wake on send of a closed Desktop session (bindOrWake).
  server.bindMemberTarget = (request) => defaultBinder(request);
  const close = server.close.bind(server);
  server.close = (...args) => {
    const result = close(...args);
    claudeQuestions.closeAll();
    // The snapshot stops scans first. Cancel parser work before pending HTTP reads can delay close.
    shutdownClaudeRemoteParser().catch(() => {});
    return result;
  };
  return server;
}

export function switchboardPort(value = process.env.PORT || '4629') {
  const port = Number(value);
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error('PORT must be an integer from 1 to 65535.');
  return port;
}
