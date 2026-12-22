// Antigravity CLI (agy) sessions from the ASB agy hook records: session metadata and states, not conversation text.
// A live row in a kitty with remote control can focus its kitty window. The Bridge also uses these records to bind.
// ASB reads agy's transcript.jsonl for one conversation only when a phone opens that chat (src/agy-chat.mjs); otherwise it only stats the file.
import { execFile } from 'node:child_process';
import { constants, promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { processStart } from './claude-registry.mjs';
import { typedAsOne } from './kitty-paste.mjs';
import { readKittyWindowTitle } from './kitty-window.mjs';
import { findExecutable, recordsDir } from './platform-paths.mjs';

export const AGY_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export const AGY_TRANSCRIPT_PATH = Symbol('ASB agy transcript path');
export const AGY_LISTEN_ON = /^unix:(?:\/|@)[^\x00-\x1f\x7f]+$/;
const PATH_TEXT = /^[^\x00-\x1f\x7f]{1,4096}$/;
const STATES = ['idle', 'working', 'question', 'done', 'failed'];
const EVENTS = ['SessionStart', 'PreInvocation', 'PostInvocation', 'PreToolUse', 'PostToolUse', 'Stop'];
const FIELDS = new Set(['conversationId', 'workspace', 'state', 'stateAtMs', 'createdAtMs', 'agyPid', 'agyStartTicks', 'kittyWindowId', 'kittyPid',
  'kittyListenOn', 'background', 'transcriptMtimePath', 'event', 'parentConversationId', 'agentName']);
const MAX_FILES = 500;
const MAX_RECORD = 16 * 1024;
const MAX_TITLE = 1024;
const BAD_TITLE_CHAR = /[\x00-\x1f\x7f-\x9f\p{Cf}\u2028\u2029]/u;
const KEEP_MS = 7 * 24 * 60 * 60 * 1000;
const NO_NEWS_MS = 10 * 60_000;
// agy fires no event when it ends, so a live row is checked again at the next 30 s mark.
const LIVE_CHECK_MS = 30_000;
const KITTY_LEVELS = 8;
export const AGY_FOCUS_ERROR = 'ASB could not focus this agy session in kitty.';
export const AGY_QUIET_REASON = 'No news from the agy session for 10 minutes.';
export const AGY_NO_FORM = 'agy shows no answer form. Answer or press Esc in the agy window on the PC.';
export const AGY_QUESTION_OPEN = 'agy waits for an answer to its question. Answer it first.';

export const agyAbsolutePath = (value) => typeof value === 'string' && PATH_TEXT.test(value) && path.isAbsolute(value) ? path.resolve(value) : '';
export const agyRecordsDir = (env = process.env, homeDir = os.homedir(), platform = process.platform) =>
  recordsDir('agy', env, homeDir, platform);

export function validAgyTitle(value) {
  if (typeof value !== 'string') return '';
  const trimmed = value.trim();
  return trimmed.length >= 1 && trimmed.length <= 200 && !BAD_TITLE_CHAR.test(trimmed) ? trimmed : '';
}

// Windows has no uid and no POSIX mode: lstat first, as readRecord in src/claude-registry.mjs does.
export async function readAgyTitle(file, platform = process.platform) {
  let handle;
  try {
    const windows = platform === 'win32';
    if (windows) {
      const info = await fs.lstat(file);
      if (!info.isFile() || info.size > MAX_TITLE) return '';
    }
    handle = await fs.open(file, windows ? constants.O_RDONLY : constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    const info = await handle.stat();
    if (!info.isFile() || (!windows && (info.uid !== process.getuid() || (info.mode & 0o7777) !== 0o600)) || info.size > MAX_TITLE) return '';
    return validAgyTitle(await handle.readFile('utf8'));
  } catch { return ''; } finally { await handle?.close().catch(() => {}); }
}
// The transcript path is kept only under agy's own folder; loadAntigravityDashboard only stats it, and src/agy-chat.mjs reads one conversation on phone chat requests.
export const agyTranscriptPath = (value, homeDir = os.homedir()) => {
  const file = agyAbsolutePath(value);
  return file && file.startsWith(path.join(homeDir, '.gemini', 'antigravity-cli') + path.sep) ? file : '';
};

const isLowerUuid = (value) => typeof value === 'string' && AGY_UUID.test(value) && value === value.toLowerCase();

// Exact path rule for phone chat: `<home>/.gemini/antigravity-cli/brain/<lowercase-uuid>/.system_generated/logs/transcript.jsonl`.
// The agy 1.5 hook gives the sibling `transcript_full.jsonl` (full model and tool content): chat reads `transcript.jsonl` next to it.
export function agyChatTranscriptPath(value, conversationId, homeDir = os.homedir()) {
  if (typeof value !== 'string' || !value || !path.isAbsolute(value)) return '';
  const transcriptPath = path.basename(value) === 'transcript_full.jsonl' ? path.join(path.dirname(value), 'transcript.jsonl') : value;
  let id = conversationId;
  if (id === undefined) {
    const brainPrefix = path.join(homeDir, '.gemini', 'antigravity-cli', 'brain') + path.sep;
    if (!transcriptPath.startsWith(brainPrefix)) return '';
    const rest = transcriptPath.slice(brainPrefix.length);
    const sep = rest.indexOf(path.sep);
    if (sep <= 0) return '';
    id = rest.slice(0, sep);
  }
  if (!isLowerUuid(id)) return '';
  const expected = path.join(homeDir, '.gemini', 'antigravity-cli', 'brain', id, '.system_generated', 'logs', 'transcript.jsonl');
  return transcriptPath === expected ? transcriptPath : '';
}

const digits = (value, max) => typeof value === 'string' && new RegExp(`^[0-9]{1,${max}}$`).test(value);
const time = (value) => Number.isFinite(value) && value > 0;

export function agyParentId(value, id) {
  if (typeof value !== 'string' || !AGY_UUID.test(value) || typeof id !== 'string') return undefined;
  const parent = value.toLowerCase();
  return parent === id.toLowerCase() ? undefined : parent;
}

export const validAgyAgentName = (value) => typeof value === 'string' && value.length > 0 && value.length <= 80
  && value === value.trim() && !/[\x00-\x1f\x7f-\x9f\p{Cf}\u2028\u2029]/u.test(value);

export function validAgyRecord(record, id, homeDir = os.homedir()) {
  if (!record || typeof record !== 'object' || Array.isArray(record) || Object.keys(record).some((key) => !FIELDS.has(key))) return false;
  const { conversationId, workspace, state, stateAtMs, createdAtMs, agyPid, agyStartTicks, kittyWindowId, kittyPid, kittyListenOn,
    background, transcriptMtimePath, event, parentConversationId, agentName } = record;
  return conversationId === id && agyAbsolutePath(workspace) === workspace && STATES.includes(state) && time(stateAtMs) && time(createdAtMs)
    && (parentConversationId === undefined || agyParentId(parentConversationId, id) === parentConversationId)
    && (agentName === undefined || (parentConversationId !== undefined && validAgyAgentName(agentName)))
    && (agyPid === undefined) === (agyStartTicks === undefined)
    && (agyPid === undefined || (Number.isInteger(agyPid) && agyPid > 1 && digits(agyStartTicks, 20)))
    && (kittyWindowId === undefined || digits(kittyWindowId, 10)) && (kittyPid === undefined || digits(kittyPid, 10))
    && (kittyListenOn === undefined || (typeof kittyListenOn === 'string' && kittyListenOn.length <= 300 && AGY_LISTEN_ON.test(kittyListenOn)))
    && (background === undefined || background === true) && (event === undefined || EVENTS.includes(event))
    && (transcriptMtimePath === undefined || agyTranscriptPath(transcriptMtimePath, homeDir) === transcriptMtimePath);
}

export { processStart as agyProcessStart };

async function readProc(pid, name) {
  return fs.readFile(`/proc/${pid}/${name}`, 'utf8');
}

// The fields after the command name: [0] is field 3 (state), [1] field 4 (parent PID), [19] field 22 (start ticks).
const statFields = (text) => text.slice(text.lastIndexOf(') ') + 2).split(' ');

// The installed line runs the client as agy -> sh -> sh -> timeout -> sh (scripts/asb) -> node (shorter under bash):
// the first ancestor above the parent with comm agy, at most 8 levels up.
const AGY_LEVELS = 8;
export async function agyProcess(parentPid = process.ppid, read = readProc) {
  try {
    let pid = parentPid;
    for (let level = 0; level < AGY_LEVELS; level++) {
      pid = Number(statFields(await read(pid, 'stat'))[1]);
      if (!Number.isInteger(pid) || pid <= 1) return null;
      if ((await read(pid, 'comm')).trim() !== 'agy') continue;
      const ticks = statFields(await read(pid, 'stat'))[19];
      return /^[0-9]{1,20}$/.test(ticks || '') ? { agyPid: pid, agyStartTicks: ticks } : null;
    }
    return null;
  } catch { return null; }
}

const execFileAsync = promisify(execFile);
const START_CHECK_MS = 60_000;

// PowerShell 5.1 drops the double quotes of a native argument, so the script goes as UTF-16LE base64.
export async function powershell(script, run = execFileAsync) {
  const command = Buffer.from(`$ProgressPreference='SilentlyContinue';${script}`, 'utf16le').toString('base64');
  const { stdout } = await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-EncodedCommand', command],
    { windowsHide: true, timeout: 2000, maxBuffer: 4096 });
  return stdout;
}

const windowsPid = (pid) => Number.isInteger(pid) && pid > 1 && pid <= 0xffffffff;

// The first process from `parentPid` up, at most `levels` levels, whose Win32_Process `$x` passes `test` (a fixed PowerShell
// condition, never caller text): its PID and start ticks, or null.
export async function windowsAncestor(parentPid, test, levels, run = execFileAsync) {
  if (!windowsPid(parentPid)) return null;
  const script = `$p = ${parentPid}
for ($i = 0; $i -lt ${levels} -and $p -gt 1; $i++) {
  $x = Get-CimInstance Win32_Process -Filter "ProcessId=$p" -ErrorAction Stop
  if (-not $x) { break }
  if (${test}) { "$($x.ProcessId) $($x.CreationDate.ToFileTimeUtc())"; break }
  $p = $x.ParentProcessId
}`;
  try {
    const match = /^(\d{1,10}) (\d{1,20})\s*$/.exec(await powershell(script, run));
    return match && Number(match[1]) > 1 ? { agyPid: Number(match[1]), agyStartTicks: match[2] } : null;
  } catch { return null; }
}

// The Windows hook client is agy.exe -> cmd.exe -> node.exe. Find the first agy.exe, at most 4 levels from the parent.
export const agyWindowsProcess = (parentPid, run = execFileAsync) => windowsAncestor(parentPid, "$x.Name -ieq 'agy.exe'", 4, run);

const windowsStarts = new Map();

export async function windowsProcessStart(pid, { kill = process.kill, run = execFileAsync, nowMs = Date.now() } = {}) {
  if (!windowsPid(pid)) return null;
  try { if (kill(pid, 0) === false) return null; } catch { return null; }
  // shortcut: a PID reused within 60 s can show a dead agy as live; check the start each scan if that shows up.
  const known = windowsStarts.get(pid);
  if (known?.pending) return known.pending;
  if (known && nowMs - known.atMs < START_CHECK_MS) return known.ticks;
  const script = `$x = Get-CimInstance Win32_Process -Filter "ProcessId=${pid}" -ErrorAction Stop
if ($x) { $x.CreationDate.ToFileTimeUtc() }`;
  const pending = powershell(script, run).then((stdout) => /^(\d{1,20})\s*$/.exec(stdout)?.[1] ?? null).catch(() => null)
    // A failed or slow lookup is not kept: the next scan asks again.
    .then((ticks) => { if (ticks) windowsStarts.set(pid, { ticks, atMs: nowMs }); else windowsStarts.delete(pid); return ticks; });
  windowsStarts.set(pid, { pending });
  return pending;
}

// A process of this user that is not a zombie: its comm and parent PID, from `<procDir>/<pid>/stat`.
export async function procInfo(pid, procDir) {
  try {
    if ((await fs.stat(path.join(procDir, String(pid)))).uid !== process.getuid()) return null;
    const text = await fs.readFile(path.join(procDir, String(pid), 'stat'), 'utf8');
    const close = text.lastIndexOf(')');
    const [state, ppid] = text.slice(close + 2).split(' ');
    return state === 'Z' ? null : { comm: text.slice(text.indexOf('(') + 1, close), ppid: Number(ppid) };
  } catch { return null; }
}

// Rule 2 of plan P3 for a live record: a kitty window ID, a live kitty of this user that is an ancestor of the agy PID (the record has no kitty
// start ticks, so the ancestry is the reused-PID check), and a listen-on socket that this user owns or an abstract name with the kitty PID.
export async function agyFocusTarget(record, { procDir = '/proc' } = {}) {
  const { agyPid, kittyWindowId, kittyPid, kittyListenOn } = record;
  if (!Number.isInteger(agyPid) || !digits(kittyWindowId, 10) || !digits(kittyPid, 10) || typeof kittyListenOn !== 'string'
    || kittyListenOn.length > 300 || !AGY_LISTEN_ON.test(kittyListenOn)) return null;
  const kitty = Number(kittyPid);
  if ((await procInfo(kitty, procDir))?.comm !== 'kitty') return null;
  let pid = agyPid;
  for (let level = 0; level < KITTY_LEVELS && pid !== kitty; level++) pid = (await procInfo(pid, procDir))?.ppid || 0;
  if (pid !== kitty) return null;
  const name = kittyListenOn.slice('unix:'.length);
  if (name.startsWith('@')) return new RegExp(`kitty-${kitty}(?![0-9])`).test(name) ? { listenOn: kittyListenOn, windowId: kittyWindowId } : null;
  const info = await fs.lstat(name).catch(() => null);
  return info?.isSocket() && info.uid === process.getuid() ? { listenOn: kittyListenOn, windowId: kittyWindowId } : null;
}

// The open of a focusable row: the record is read and rule 2 checked again now; any failure is the one open error. The result also
// carries the kitty PID and the OS window title for the `asb-raise` event (brief OR item 1b; no title after a failed read).
export async function focusAgyInKitty({ dataDir, id, procDir = '/proc', startOf = processStart, homeDir = os.homedir(),
  timeoutMs, exec = (args) => defaultKitty(args, timeoutMs) }) {
  const fail = () => { throw new Error(AGY_FOCUS_ERROR); };
  if (typeof id !== 'string' || !AGY_UUID.test(id) || !dataDir) fail();
  const record = await readRecord(path.join(dataDir, `${id}.json`));
  if (!validAgyRecord(record, id, homeDir) || record.agyPid === undefined || await startOf(record.agyPid) !== record.agyStartTicks) fail();
  const target = await agyFocusTarget(record, { procDir });
  if (!target) fail();
  const title = await focusKittyTarget(target, exec, fail);
  return { opened: true, method: 'antigravity-kitty-focus', kittyPid: Number(record.kittyPid) || null, title };
}

// A kitty `@` call: the focus first, then the title read shares this one call. `exec` gives a promise of its stdout text.
export async function focusKittyTarget(target, exec, fail) {
  const run = (args) => Promise.resolve(exec(args));
  await run(['@', '--to', target.listenOn, 'focus-window', '--match', `id:${target.windowId}`]).catch(fail);
  return readKittyWindowTitle(target.listenOn, target.windowId, { exec: run });
}

// The kitty ancestor of a process of this user, at most eight levels up, or null.
export async function kittyAncestor(pid, procDir = '/proc') {
  let current = pid;
  let info = await procInfo(current, procDir);
  for (let level = 0; level < KITTY_LEVELS && info; level++) {
    current = info.ppid;
    if (!Number.isInteger(current) || current <= 0) return null;
    info = await procInfo(current, procDir);
    if (info?.comm === 'kitty') return current;
  }
  return null;
}

const defaultKitty = (args, timeout = 3000) => new Promise((resolve, reject) => execFile('kitty', args, { timeout, maxBuffer: 512 * 1024 },
  (error, stdout) => (error ? reject(error) : resolve(stdout))));
const defaultWait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const compact = (value) => String(value).replace(/\s+/g, '');
const cleanFormLine = (line) => line.replace(/^\s*(?:[>›❯]\s*)?/, '').trim();
const MAX_AGY_OTHER_CHARS = 500;

// Verifies the agy question form on the kitty screen and types the phone answer.
// Returns true only when all steps were verified, null when the record is no longer a question, 'no-form' when the screen
// shows no first form header (`Question 1/N:`), or false on any mismatch or error.
export async function answerAgyInKitty({ dataDir, id, questions, items, procDir = '/proc', startOf = processStart,
  homeDir = os.homedir(), exec = defaultKitty, wait = defaultWait }) {
  if (typeof id !== 'string' || !AGY_UUID.test(id) || !dataDir || !Array.isArray(questions) || !questions.length
    || !Array.isArray(items) || items.length !== questions.length) return false;
  for (const item of items) {
    if (item?.other !== undefined && (typeof item.other !== 'string' || item.other.length < 1
      || item.other.length > MAX_AGY_OTHER_CHARS || /[\x00-\x1f\x7f]/.test(item.other))) return false;
  }
  const record = await readRecord(path.join(dataDir, `${id}.json`));
  if (!validAgyRecord(record, id, homeDir)) return false;
  if (record.state !== 'question') return null;
  if (record.agyPid === undefined || await startOf(record.agyPid) !== record.agyStartTicks) return false;
  const target = await agyFocusTarget(record, { procDir });
  if (!target) return false;

  const cmd = (action, args = []) => exec(['@', '--to', target.listenOn, action, '--match', `id:${target.windowId}`, ...args]);
  const getScreen = () => cmd('get-text', ['--extent', 'screen']);
  const writeIn = async (text, digit) => {
    await cmd('send-text', ['--', String(digit)]);
    await wait(150);
    if (!(await getScreen()).includes('Your answer:')) return false;
    await cmd('send-text', ['--bracketed-paste=enable', '--', text]);
    await wait(150);
    const typed = await getScreen();
    // agy can fold the paste into `[Pasted text #1 N chars]`: check the rows after the last `Your answer:` too.
    const field = typed.slice(typed.lastIndexOf('Your answer:') + 'Your answer:'.length).split('\n').map((line) => line.replace(/^[ │┃>›❯]+/, '').trimEnd()).filter(Boolean);
    if (!compact(typed).includes(compact(text)) && !typedAsOne(text, field)) return false;
    await cmd('send-key', ['enter']);
    return true;
  };

  try {
    let screen = await getScreen();
    const total = questions.length;
    for (let i = 0; i < total; i += 1) {
      const k = i + 1;
      const q = questions[i];
      const item = items[i];
      const header = `Question ${k}/${total}:`;
      const pos = screen.lastIndexOf(header);
      if (pos < 0) return k === 1 ? 'no-form' : false;
      const form = screen.slice(pos);
      const qStart = compact(q.question).slice(0, 60);
      if (!qStart || !compact(form).startsWith(compact(header) + qStart)) return false;
      const lines = form.split('\n').map(cleanFormLine);
      let cursor = 0;
      const findNext = (match) => {
        for (let idx = cursor; idx < lines.length; idx += 1) {
          if (match(lines[idx])) { cursor = idx + 1; return true; }
        }
        return false;
      };
      for (let opt = 0; opt < q.options.length; opt += 1) {
        const d = opt + 1;
        const label = q.options[opt].label;
        const ok = q.multiSelect
          ? findNext((line) => line === `${d}. [ ] ${label}` || line === `${d}. [x] ${label}`)
          : findNext((line) => line === `${d}. ${label}`);
        if (!ok) return false;
      }
      const writeInDigit = q.options.length + 1;
      if (!findNext((line) => line === `${writeInDigit}. Write-in...`)) return false;

      if (!q.multiSelect) {
        if (item.other !== undefined) {
          if (!await writeIn(item.other, writeInDigit)) return false;
        } else {
          const idx = q.options.findIndex((option) => option.label === item.selected?.[0]);
          if (idx < 0) return false;
          await cmd('send-text', ['--', String(idx + 1)]);
        }
      } else {
        for (const label of item.selected || []) {
          const idx = q.options.findIndex((option) => option.label === label);
          if (idx < 0) return false;
          const d = idx + 1;
          await cmd('send-text', ['--', String(d)]);
          await wait(150);
          const after = await getScreen();
          const afterPos = after.lastIndexOf(header);
          if (afterPos < 0) return false;
          const checked = after.slice(afterPos).split('\n').map(cleanFormLine).some((line) => line === `${d}. [x] ${label}`);
          if (!checked) return false;
        }
        if (item.other !== undefined) {
          if (!await writeIn(item.other, writeInDigit)) return false;
        } else {
          await cmd('send-key', ['enter']);
        }
      }

      if (k < total) {
        await wait(150);
        screen = await getScreen();
        if (screen.lastIndexOf(`Question ${k + 1}/${total}:`) < 0) return false;
      }
    }
    return true;
  } catch { return false; }
}

const AGY_DIALOG_HEADERS = ['Requesting permission for:', 'Allow creation of this file?', 'Accept this file edit?'];

function hasAnyAgyDialog(screen) {
  const tail = String(screen || '').split('\n').slice(-25).map((line) => line.trim());
  return tail.some((line) => AGY_DIALOG_HEADERS.includes(line));
}

function fileLineMatches(line, filePath) {
  const pathPart = line.replace(/\s+\+\d+(?:\s+-\d+)?\s*$/, '').trim();
  if (!pathPart) return false;
  if (pathPart === filePath) return true;
  const base = path.basename(filePath);
  if (!base) return false;
  if (pathPart.includes('...')) return pathPart === base || pathPart.endsWith(`/${base}`);
  return pathPart === base;
}

// Pure matcher for the three agy 1.5.15 permission dialogs (command, new file, file edit).
// Returns a matching deny digit by default, or an always-allow digit with `always`: only the command screen has numbered
// always-allow choices. A file dialog supports no always-allow answer from this path.
export function matchAgyApprovalScreen(screen, approval, always = false) {
  if (typeof screen !== 'string' || !approval || typeof approval !== 'object' || !Array.isArray(approval.display)) return null;
  const lines = screen.split('\n');
  const title = approval.title;
  const yesPattern = /^\s*[>›❯]\s*1\.\s*Yes\b/;
  let promptIdx = -1;
  let denyPattern = null;

  if (title === 'Allow a shell command?') {
    const command = approval.display.find((item) => item.label === 'Command')?.text;
    const cmdCompact = compact(command || '');
    if (!cmdCompact) return null;
    let headerIdx = -1;
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      if (lines[i].trim() === 'Requesting permission for:') { headerIdx = i; break; }
    }
    if (headerIdx < 0) return null;
    let endIdx = -1;
    for (let i = headerIdx + 1; i < lines.length; i += 1) {
      if (lines[i].trim() === 'Run this command?' || yesPattern.test(lines[i])) { endIdx = i; break; }
    }
    if (endIdx <= headerIdx + 1) return null;
    const screenCmd = compact(lines.slice(headerIdx + 1, endIdx).join(''));
    const tail40 = cmdCompact.slice(-40);
    if (!screenCmd || (!screenCmd.includes(tail40) && !cmdCompact.includes(screenCmd))) return null;
    promptIdx = endIdx;
    denyPattern = /^\s*(?:[>›❯]\s*)?([2-9])\.\s*No,\s*cancel$/;
  } else if (title === 'Allow a new file?' || title === 'Allow a file edit?') {
    const filePath = approval.display.find((item) => item.label === 'File')?.text;
    if (!filePath) return null;
    const questionLine = title === 'Allow a new file?' ? 'Allow creation of this file?' : 'Accept this file edit?';
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      if (lines[i].trim() === questionLine) { promptIdx = i; break; }
    }
    if (promptIdx < 0) return null;
    const before = lines.slice(Math.max(0, promptIdx - 30), promptIdx);
    if (!before.some((line) => fileLineMatches(line, filePath))) return null;
    denyPattern = title === 'Allow a new file?'
      ? /^\s*(?:[>›❯]\s*)?([2-9])\.\s*No,\s*deny creation$/
      : /^\s*(?:[>›❯]\s*)?([2-9])\.\s*No,\s*reject this change$/;
  } else {
    return null;
  }

  let yesIdx = -1;
  for (let i = promptIdx; i < Math.min(lines.length, promptIdx + 6); i += 1) {
    if (yesPattern.test(lines[i])) { yesIdx = i; break; }
  }
  if (yesIdx < 0) return null;
  const optionPattern = always
    ? title === 'Allow a shell command?' ? /^\s*(?:[>›❯]\s*)?([2-9])\.\s*Yes,\s*and always allow\b/ : null : denyPattern;
  if (!optionPattern) return null;
  let optionIdx = -1;
  let optionDigit = null;
  for (let i = yesIdx + 1; i < Math.min(lines.length, yesIdx + 10); i += 1) {
    const match = optionPattern.exec(lines[i].trimEnd());
    if (match) { optionIdx = i; optionDigit = match[1]; break; }
  }
  if (!optionDigit) return null;
  const trailing = lines.slice(optionIdx + 1).filter((line) => line.trim().length > 0);
  return trailing.length <= 5 ? optionDigit : null;
}

// Polls the agy kitty screen every intervalMs (default 1000 ms) while an agy approval record is open.
// Calls onMatch once when the dialog appears, and onGone if no match within timeoutMs (10 s) or once the dialog leaves.
export function watchAgyApproval({ dataDir, id, approval, onMatch, onGone, isOpen = () => true,
  intervalMs = 1000, timeoutMs = 10_000, procDir = '/proc', startOf = processStart, homeDir = os.homedir(),
  exec = defaultKitty, now = Date.now }) {
  let seen = false;
  let busy = false;
  let stopped = false;
  const startedAt = now();
  const stop = () => {
    if (stopped) return;
    stopped = true;
    clearInterval(timer);
  };
  const check = async () => {
    if (stopped || busy) return;
    if (!isOpen()) { stop(); return; }
    busy = true;
    let matched = false;
    try {
      if (typeof id === 'string' && AGY_UUID.test(id) && dataDir) {
        const record = await readRecord(path.join(dataDir, `${id}.json`));
        if (validAgyRecord(record, id, homeDir) && record.agyPid !== undefined && await startOf(record.agyPid) === record.agyStartTicks) {
          const target = await agyFocusTarget(record, { procDir });
          if (target) {
            const screen = await exec(['@', '--to', target.listenOn, 'get-text', '--match', `id:${target.windowId}`, '--extent', 'screen']);
            matched = Boolean(matchAgyApprovalScreen(screen, approval));
          }
        }
      }
    } catch { matched = false; } finally { busy = false; }
    if (stopped || !isOpen()) { stop(); return; }
    if (!seen) {
      if (matched) { seen = true; onMatch?.(); }
      else if (now() - startedAt >= timeoutMs) { stop(); onGone?.(); }
    } else if (!matched) {
      stop();
      onGone?.();
    }
  };
  const timer = setInterval(() => { void check(); }, intervalMs);
  timer.unref?.();
  queueMicrotask(() => { void check(); });
  return stop;
}

// Verifies the agy permission dialog, types '1' (allow once), an always-allow digit, or the deny digit, then waits up to
// 2000 ms for it to close. Returns true when gone, null when already gone, or false on mismatch/error/timeout.
export async function approveAgyInKitty({ dataDir, id, approval, decision, procDir = '/proc', startOf = processStart,
  homeDir = os.homedir(), exec = defaultKitty, wait = defaultWait, pollMs = 200, timeoutMs = 2000 }) {
  if (typeof id !== 'string' || !AGY_UUID.test(id) || !dataDir || !['allow', 'allow_always', 'deny'].includes(decision)) return false;
  const record = await readRecord(path.join(dataDir, `${id}.json`));
  if (!validAgyRecord(record, id, homeDir) || record.agyPid === undefined || await startOf(record.agyPid) !== record.agyStartTicks) return false;
  const target = await agyFocusTarget(record, { procDir });
  if (!target) return false;
  const cmd = (action, args = []) => exec(['@', '--to', target.listenOn, action, '--match', `id:${target.windowId}`, ...args]);
  const getScreen = () => cmd('get-text', ['--extent', 'screen']);
  try {
    const screen = await getScreen();
    const optionDigit = matchAgyApprovalScreen(screen, approval, decision === 'allow_always');
    if (!optionDigit) return hasAnyAgyDialog(screen) ? false : null;
    await cmd('send-text', ['--', decision === 'allow' ? '1' : optionDigit]);
    for (let elapsed = 0; elapsed < timeoutMs; elapsed += pollMs) {
      await wait(pollMs);
      if (!matchAgyApprovalScreen(await getScreen(), approval)) return true;
    }
    return false;
  } catch { return false; }
}

// asb doctor, only with kitty on PATH: the two remote control keys of kitty.conf (read only; no other line of the file is used).
export async function agyKittyDoctor(add, advice, { env = process.env, read } = {}) {
  // A PC without kitty gets no line and no kitty.conf advice.
  if (!await findExecutable('kitty', { env })) return;
  const conf = await read(path.join(env.HOME || os.homedir(), '.config', 'kitty', 'kitty.conf')).catch(() => '');
  let allow = '';
  let listen = false;
  for (const line of conf.split('\n')) {
    const [key, value = ''] = line.trim().split(/\s+/);
    if (key === 'allow_remote_control') allow = value;
    if (key === 'listen_on') listen = value.startsWith('unix:');
  }
  const ready = ['socket-only', 'socket', 'yes'].includes(allow) && listen;
  add('kitty-remote', 'Options', ready ? 'ok' : 'info', `kitty remote control: ${ready ? 'reachable' : 'not set up'}`);
  if (!ready) advice.push('In kitty.conf:', '  allow_remote_control socket-only', '  listen_on unix:${XDG_RUNTIME_DIR}/kitty-{kitty_pid}');
}

export async function readRecord(file, platform = process.platform) {
  let handle;
  try {
    const windows = platform === 'win32';
    if (windows) {
      const info = await fs.lstat(file);
      if (!info.isFile() || info.size > MAX_RECORD) return null;
    }
    handle = await fs.open(file, windows ? constants.O_RDONLY : constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    const info = await handle.stat();
    if (!info.isFile() || (!windows && info.uid !== process.getuid()) || info.size > MAX_RECORD) return null;
    return JSON.parse(await handle.readFile('utf8'));
  } catch { return null; } finally { await handle?.close().catch(() => {}); }
}

// The Bridge reads only ASB's hook records, never agy's stores or their metadata.
export async function readAgyRecords(dataDir, homeDir = os.homedir()) {
  const files = await fs.readdir(dataDir).catch(() => []);
  const records = [];
  for (const name of files) {
    const id = name.slice(0, -5);
    if (!name.endsWith('.json') || !AGY_UUID.test(id) || id !== id.toLowerCase()) continue;
    const record = await readRecord(path.join(dataDir, name));
    if (validAgyRecord(record, id, homeDir)) records.push(record);
  }
  return records;
}

// The transcript's modification time: stat only, a regular file only.
async function transcriptMtime(file) {
  if (!file) return 0;
  const info = await fs.lstat(file).catch(() => null);
  return info?.isFile() ? info.mtimeMs : 0;
}

const NEW_AGY_TURN = /^(?:>\s+\S|●)/;
const AGY_PROMPT_BORDER = /^[─━═╭╮╰╯│┃ ]{10,}$/;
const AGY_INTERRUPT = /^(?:⎿\s*)?Interrupted · What should Antigravity CLI do instead\?/;

export function agyScreenInterrupted(screen) {
  const lines = screen.split('\n').map((line) => line.trim());
  const prompt = lines.findLastIndex((line) => line === '>');
  if (prompt < 1) return false;
  const after = lines.slice(prompt + 1);
  const footer = after.find((line) => line);
  if ((footer && !AGY_PROMPT_BORDER.test(footer)) || after.some((line) => NEW_AGY_TURN.test(line))) return false;
  let before = prompt - 1;
  while (before >= 0 && (!lines[before] || AGY_PROMPT_BORDER.test(lines[before]))) before--;
  return before >= 0 && AGY_INTERRUPT.test(lines[before]);
}

// The header regex can also match agy chat text that quotes it; that gives `formShown: true`, the old behavior, which is safe.
const AGY_FORM_HEADER = /Question \d+\/\d+:/;
const AGY_FORM_RECHECK_MS = 1000;

// Keep only the check result (booleans, not the screen). Reserve the interval before the read starts, also for overlapping scans.
// A question row also gets `formShown`: false only when two reads about 1 s apart show no form and no interrupt, null on a read error.
let interruptChecks;
async function checkAgyInterrupt(file, record, target, newsAtMs, nowMs, exec, wait) {
  const question = record.state === 'question';
  if (!target || (record.state !== 'working' && !question) || record.background || record.parentConversationId) return {};
  const last = interruptChecks.get(file);
  const screenCheckAtMs = Math.max(newsAtMs + LIVE_CHECK_MS, last?.nextAtMs || 0);
  const turn = JSON.stringify([record.agyPid, record.agyStartTicks, record.stateAtMs, newsAtMs, target.listenOn, target.windowId]);
  if (nowMs < screenCheckAtMs) return { screenCheckAtMs, ...(last?.turn === turn ? await last.result : { interrupted: false }) };
  const readScreen = async () => {
    const screen = await exec(['@', '--to', target.listenOn, 'get-text', '--match', `id:${target.windowId}`, '--extent', 'screen']);
    return { interrupted: agyScreenInterrupted(screen), ...(question ? { formShown: AGY_FORM_HEADER.test(screen) } : {}) };
  };
  const failed = { interrupted: false, ...(question ? { formShown: null } : {}) };
  const result = readScreen().then(async (first) => {
    if (first.interrupted || first.formShown !== false) return first;
    await wait(AGY_FORM_RECHECK_MS);
    return readScreen().catch(() => failed);
  }).catch(() => failed);
  const nextAtMs = nowMs + LIVE_CHECK_MS;
  interruptChecks.set(file, { turn, nextAtMs, result });
  return { screenCheckAtMs: nextAtMs, ...(await result) };
}

export function agyThread(record, { live, transcriptAtMs = 0, nowMs = Date.now(), canFocus = false, title = '',
  interrupted = false, formShown, screenCheckAtMs = Infinity, homeDir = os.homedir() }) {
  const { conversationId: id, workspace, state, stateAtMs } = record;
  const thread = {
    id: `agy:${id}`, externalId: id, provider: 'antigravity', providerLabel: 'Antigravity CLI', source: 'agy-cli', surface: 'cli',
    title: (record.parentConversationId && record.agentName) || title || `${path.basename(workspace) || workspace} · ${id.slice(0, 8)}`, cwd: workspace, archived: false,
    createdAtMs: record.createdAtMs, updatedAtMs: stateAtMs, canOpen: false, transcriptActivityAtMs: stateAtMs,
  };
  const chatTranscript = agyChatTranscriptPath(record.transcriptMtimePath, id, homeDir);
  if (chatTranscript) thread[AGY_TRANSCRIPT_PATH] = chatTranscript;
  if (record.parentConversationId) Object.assign(thread, { isSubagent: true, parentThreadId: `agy:${record.parentConversationId}`,
    agentNickname: record.agentName || '' });
  if (state === 'idle') thread.cliNoTranscript = true;
  if (live && canFocus) thread.canFocus = true;
  if (state === 'working' || state === 'question') {
    Object.assign(thread, { lifecycleRunning: true, agentActivityAtMs: Math.max(stateAtMs, transcriptAtMs), latestLifecycleAtMs: stateAtMs });
    // An interrupted question (the screen shows the interrupt line, and no hook fires) asks nothing now.
    if (state === 'question' && !interrupted) Object.assign(thread, { userQuestionBlocking: true, latestBlockingQuestionAtMs: stateAtMs,
      awaitingUserInput: true, latestUserQuestionAtMs: stateAtMs });
  }
  if (state === 'done' || state === 'failed') Object.assign(thread, { lifecycleRunning: false, latestLifecycleKind: state === 'done' ? 'task_complete' : 'failed',
    latestLifecycleAtMs: stateAtMs, latestTaskEndedAtMs: stateAtMs });
  if (!live) {
    thread.agyStatus = thread.lifecycleRunning ? { state: 'unknown', reason: 'The agy process ended during a task.' }
      : { state: 'idle', reason: 'The agy process ended.' };
    return thread;
  }
  if (state === 'question') thread.agyStatus = { state: 'waiting', reason: 'The current tool is waiting for an answer.' };
  // agy can resume a pending question without its form (for example after a kitty restart): the phone cannot answer it.
  if (state === 'question' && !interrupted && formShown === false) {
    thread.questionUnavailable = AGY_NO_FORM;
    thread.agyStatus = { state: 'waiting', reason: AGY_NO_FORM };
  }
  const newsAtMs = Math.max(stateAtMs, transcriptAtMs);
  const quiet = state === 'working' && !record.background;
  if (interrupted) Object.assign(thread, { lifecycleRunning: false, latestLifecycleKind: 'turn_aborted',
    agyStatus: { state: 'idle', reason: 'The agy turn was interrupted.' } });
  else if (quiet && nowMs - newsAtMs > NO_NEWS_MS) thread.agyStatus = { state: 'unknown', reason: AGY_QUIET_REASON };
  const nextCheck = (Math.floor(nowMs / LIVE_CHECK_MS) + 1) * LIVE_CHECK_MS;
  thread.cliProcessCheckAtMs = Math.min(nextCheck, screenCheckAtMs, quiet && !thread.agyStatus ? newsAtMs + NO_NEWS_MS : Infinity);
  return thread;
}

// The subagent threads that work now, by parent thread ID: a running turn, and no status or Waiting.
export function agyWorkingChildCounts(threads) {
  const counts = new Map();
  for (const thread of threads) {
    if (!thread.isSubagent || !thread.lifecycleRunning || (thread.agyStatus && thread.agyStatus.state !== 'waiting')) continue;
    counts.set(thread.parentThreadId, (counts.get(thread.parentThreadId) || 0) + 1);
  }
  return counts;
}

// Reads the hook records (at most 500 files of 16 KiB each); a bad file is skipped. Removes its own records that are not live and older than 7 days.
export async function loadAntigravityDashboard({ dataDir, nowMs = Date.now(), homeDir = os.homedir(), platform = process.platform,
  startOf = platform === 'win32' ? windowsProcessStart : processStart, procDir = '/proc', exec = defaultKitty, wait = defaultWait } = {}) {
  interruptChecks ??= new Map();
  for (const [file, check] of interruptChecks) if (check.nextAtMs <= nowMs) interruptChecks.delete(file);
  if (platform === 'win32') for (const [pid, check] of windowsStarts) {
    if (!check.pending && nowMs - check.atMs >= START_CHECK_MS) windowsStarts.delete(pid);
  }
  const names = await fs.readdir(dataDir).catch((error) => {
    if (error.code === 'ENOENT') return null;
    throw error;
  });
  if (!names) return { generatedAtMs: nowMs, provider: { installed: false, status: 'missing', message: '' }, threads: [] };
  // shortcut: the first 500 names in sort order, not the newest; the 7-day removal keeps the folder small, sort by time if users keep more.
  const ids = names.filter((name) => name.endsWith('.json') && AGY_UUID.test(name.slice(0, -5))).sort().slice(0, MAX_FILES).map((name) => name.slice(0, -5));
  const threads = (await Promise.all(ids.map(async (id) => {
    const file = path.join(dataDir, `${id}.json`);
    const record = await readRecord(file, platform);
    if (!validAgyRecord(record, id, homeDir)) return null;
    // Windows: a record without an agy process (the lookup failed) still shows its state from the hook events, and the
    // 10-minute Unknown rule of a quiet Working row is its only liveness check.
    const hasProcess = record.agyPid !== undefined;
    const live = hasProcess ? await startOf(record.agyPid) === record.agyStartTicks : platform === 'win32';
    const titleFile = path.join(dataDir, `${id}.title`);
    if ((!hasProcess || !live) && nowMs - record.stateAtMs > KEEP_MS) {
      await fs.rm(file, { force: true }).catch(() => {});
      await fs.rm(titleFile, { force: true }).catch(() => {});
      return null;
    }
    // kitty focus is Linux only.
    const [transcriptAtMs, target, title] = await Promise.all([live && hasProcess ? transcriptMtime(record.transcriptMtimePath) : 0,
      live && platform !== 'win32' ? agyFocusTarget(record, { procDir }) : null, readAgyTitle(titleFile, platform)]);
    const check = await checkAgyInterrupt(file, record, target, Math.max(record.stateAtMs, transcriptAtMs), nowMs, exec, wait);
    return agyThread(record, { live, nowMs, transcriptAtMs, canFocus: Boolean(target), title, homeDir, ...check });
  }))).filter(Boolean);
  // A root counts its direct subagent records that work now.
  const counts = agyWorkingChildCounts(threads);
  for (const thread of threads) if (!thread.isSubagent && counts.has(thread.id)) thread.backgroundAgents = counts.get(thread.id);
  return { generatedAtMs: nowMs, provider: { installed: true, status: 'ready', message: '', threadCount: threads.length }, threads };
}
