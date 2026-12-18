// MiniMax Code (mcode) on Windows: phone answers, approvals, and messages typed as keys into the console of the live mcode by
// scripts/asb-console-input.ps1. The engine gives the helper the rows to expect (regexes, built here from the kitty screen rules of
// src/mcode-kitty.mjs) and the keys, on stdin; the helper types only after the visible window matches and never returns screen text.
import { spawn as spawnChild } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { readRecord, validAgyRecord } from './antigravity-data.mjs';
import { MCODE_CHOICE_PANEL_ROW, MCODE_CUT, MCODE_KEY_PANEL_ROW, MCODE_TEXT_END, MCODE_TEXT_PREFIX, MCODE_UNKNOWN, mcodeAnswerFits,
  mcodeApprovalText, mcodeSpanned as spanned, mcodeToolLabel } from './mcode-kitty.mjs';
import { MCODE_SESSION_ID, readMcodeAskAtMs } from './mcode-live.mjs';
import { findExecutable as locate } from './platform-paths.mjs';

export const MCODE_CONSOLE_HELPER = fileURLToPath(new URL('../scripts/asb-console-input.ps1', import.meta.url));
// A message of 6000 typed characters, its checks, and the PowerShell start.
const HELPER_TIMEOUT_MS = 60_000;
const TYPED_TAIL = 40;

// The row patterns (one whole row each, as .NET and JavaScript read them) of the mcode frames, as in the kitty rules.
export const PROMPT_BORDER_ROW = String.raw`(?=[^\n]*[─━═])[─━═╭╮╰╯│┃ ]{10,}`;
// The mcode panels that take keys (the Ask panel and the approval dialog with their sub-steps): a message would answer them.
export { MCODE_KEY_PANEL_ROW };
const escape = (text) => text.replace(/[\\*+?|{}[\]()^$.]/g, '\\$&');
const row = (content) => String.raw`\s*│ ` + content + String.raw`\s*│`;
const FRAME_END = [null, String.raw`\s*├─+┤`];
const BOTTOM = String.raw`\s*╰─+╯`;

// The Ask panel of step `index`; a multiple choice step shows the options in `marks` as marked (●) and the others as open (○).
export function mcodeAskExpect(questions, index, marks = new Set()) {
  const question = questions[index], total = questions.length, multi = question.multiSelect === true;
  const option = (item, at) => row((multi ? `(?:→| ) ${marks.has(at + 1) ? '●' : '○'} ` : '(?:›| ) ') + `${at + 1}  ${escape(item.label)}(?:  .*?)?`);
  return { region: 'bottom', absent: [String.raw`.*(?:Auto-continue in |Time is up).*`], lines: [
    String.raw`\s*╭─ Ask ─+ ` + (total === 1 ? '1 of 1' : String.raw`\d+/${total} answered`) + ' ─╮', null, String.raw`[^\n]*` + spanned(question.question) + String.raw`[^\n]*`, null,
    ...question.options.flatMap((item, at) => [...(at ? [null] : []), option(item, at)]), null,
    row(multi ? '(?:→| )   o  Other….*?' : `(?:›| ) ${question.options.length + 1}  Other….*?`),
    ...FRAME_END, row(multi ? '.*Space toggle.*?' : '.* select .*?'), BOTTOM] };
}

// The Command or File text of an approval in its body: whole, or, when it is longer than MCODE_TEXT_PREFIX characters, that prefix
// and a cut mark of mcode after it (as the kitty rule).
function approvalTextRow(text) {
  const whole = String.raw`[^\n]*` + spanned(text) + MCODE_TEXT_END + String.raw`[^\n]*`;
  const want = [...text.replace(/\s+/g, '')];
  if (want.length <= MCODE_TEXT_PREFIX) return whole;
  return `(?:${whole}|` + String.raw`[^\n]*` + spanned(want.slice(0, MCODE_TEXT_PREFIX).join('')) + String.raw`[\s\S]*?(?:${MCODE_CUT})[^\n]*)`;
}

// The approval list of this tool with this Command or File text: the allow row `1`, the always-allow row `2`, and the Deny row
// `3`. `always` false: the list without the always-allow row, where `2` is Deny (only for a deny).
export function mcodeApprovalExpect(tool, text, { always = true } = {}) {
  const tail = String.raw`(?:\s{2,}\S.*?)?`;
  const allow = row(`(?:› |  )1 Allow(?: for this conversation| this conversation| conversation)?${tail}`);
  const alwaysRow = row(`(?:› |  )2 Always allow(?: matching actions| matching)?${tail}`);
  const deny = (number) => row(`(?:› |  )${number} Deny(?: and guide MCode| and guide)?${tail}`);
  return { region: 'bottom', lines: [String.raw`\s*╭─ ◆ Approval required ─+ ${escape(mcodeToolLabel(tool))} ─╮`, null, approvalTextRow(text), null,
    always ? `${allow}\n${alwaysRow}\n${deny(3)}` : `(?:${allow}\n${alwaysRow}\n${deny(3)}|${allow}\n${deny(2)})`, ...FRAME_END, row('.*Esc deny.*?'), BOTTOM] };
}

// The confirm step of `2 Always allow` for this tool.
export const mcodeSaveRuleExpect = (tool) => ({ region: 'bottom', lines: [String.raw`\s*╭─ ◆ Save permission rule ─+ ${escape(mcodeToolLabel(tool))} ─╮`,
  null, row('Always allow matching actions\\?'), ...FRAME_END, row('.*Enter save.*?'), BOTTOM] });

// No panel that takes a decision key on the visible window (`◌ Applying permission…` can show).
const NO_CHOICE_PANEL = { lines: ['.*'], absent: [MCODE_CHOICE_PANEL_ROW] };

// The empty mcode prompt (the placeholder between the two borders) at the bottom, with no panel that takes keys (advisor W3).
export const mcodePromptExpect = () => ({ region: 'bottom', absent: [MCODE_KEY_PANEL_ROW],
  lines: [PROMPT_BORDER_ROW, String.raw`[ │┃>›❯]*Ask Mcode to do anything[ │┃]*`, PROMPT_BORDER_ROW] });

// The prompt after the text keys: the last characters of the text (without spaces, which a wrap can move) right above the border.
export function mcodeTypedExpect(text) {
  const tail = [...text.replace(/\s+/g, '')].slice(-TYPED_TAIL).map(escape);
  return { region: 'bottom', absent: [MCODE_KEY_PANEL_ROW],
    lines: [String.raw`[^\n]*` + tail.join(String.raw`[\s│┃>›❯]*`) + '[ │┃]*', PROMPT_BORDER_ROW] };
}

// A message that the console can type: one line, and no character that the screen read shows as U+FFFD. Tabs become spaces.
export const mcodeConsoleText = (text) => {
  const typed = String(text).replaceAll('\t', '    ');
  return typed.trim() && !/[\n\r]/.test(typed) && !/[\u{10000}-\u{10FFFF}]/u.test(typed) ? typed : null;
};

const identity = (record) => ({ pid: record.agyPid, startTicks: record.agyStartTicks });

// The helper input of a message to an idle session: the empty prompt, the text, the text on screen, then Enter.
export const mcodeMessageInput = (record, text) => ({ ...identity(record), expect: mcodePromptExpect(),
  keys: [{ text }, { check: mcodeTypedExpect(text) }, { key: 'enter' }] });

// The helper input of a question answer: per step its one digit, or the marks, a check of them, and Enter; the next step is
// checked before its keys. The Other text is not typed on Windows.
export function mcodeAnswerInput(record, questions, items) {
  if (!mcodeAnswerFits(questions, items) || items.some((item) => item.other !== undefined || !item.selected?.length)) return null;
  const keys = [];
  for (const [index, question] of questions.entries()) {
    const numbers = items[index].selected.map((label) => question.options.findIndex((option) => option.label === label) + 1);
    if (index) keys.push({ check: mcodeAskExpect(questions, index) });
    if (!question.multiSelect) {
      if (numbers.length !== 1) return null;
      keys.push({ text: String(numbers[0]) });
      continue;
    }
    const wanted = new Set(numbers);
    keys.push(...[...wanted].sort().map((number) => ({ text: String(number) })), { check: mcodeAskExpect(questions, index, wanted) }, { key: 'enter' });
  }
  return { ...identity(record), expect: mcodeAskExpect(questions, 0), keys };
}

// Allow is `2` (`Always allow matching actions`), then Enter on its confirm step, or the run ends when mcode took it at once; deny is
// Esc. mcode has no one-time allow, and `1` is never typed.
export const mcodeApprovalInput = (record, tool, text, decision) => decision === 'allow'
  ? { ...identity(record), expect: mcodeApprovalExpect(tool, text),
    keys: [{ text: '2' }, { check: mcodeSaveRuleExpect(tool), done: NO_CHOICE_PANEL }, { key: 'enter' }] }
  : { ...identity(record), expect: mcodeApprovalExpect(tool, text, { always: false }), keys: [{ key: 'escape' }] };

const AFTER = new Set(['gone', 'same', 'changed']);
// A helper that may have typed (a timeout, a crash, an output that does not parse) counts as typed and not complete.
const UNSURE = { ok: false, reason: 'helper', typed: true, complete: false, after: null };

function outcome(stdout) {
  try {
    const value = JSON.parse(stdout.trim().split(/\r?\n/).at(-1));
    return typeof value.ok === 'boolean' && typeof value.typed === 'boolean' && typeof value.complete === 'boolean'
      && (value.after === null || AFTER.has(value.after)) && typeof value.reason === 'string' ? value : UNSURE;
  } catch { return UNSURE; }
}

// One helper run: PowerShell 7 when found, else Windows PowerShell 5.1. The input goes on stdin, never in argv or a file.
export async function runConsoleHelper(input, { helper = MCODE_CONSOLE_HELPER, findExecutable = (name) => locate(name, { platform: 'win32' }),
  spawn = spawnChild, timeoutMs = HELPER_TIMEOUT_MS } = {}) {
  const shell = await findExecutable('pwsh') || 'powershell.exe';
  return new Promise((resolve) => {
    let stdout = '', done = false, child;
    const finish = (value) => { if (!done) { done = true; clearTimeout(timer); resolve(value); } };
    const timer = setTimeout(() => { child?.kill(); finish(UNSURE); }, timeoutMs);
    try {
      child = spawn(shell, ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', helper],
        { windowsHide: true, stdio: ['pipe', 'pipe', 'ignore'] });
    } catch { finish({ ...UNSURE, typed: false }); return; }
    child.on('error', () => finish({ ...UNSURE, typed: false }));
    child.stdout.on('data', (chunk) => { if (stdout.length < 4096) stdout += chunk; });
    child.on('close', () => finish(outcome(stdout)));
    child.stdin.on('error', () => {});
    child.stdin.end(JSON.stringify(input), 'utf8');
  });
}

// The kitty results: true (the prompt left after the keys), MCODE_UNKNOWN (a key went out, but the end is not proven), or false
// (nothing typed: no target, no match, another session, a resize before the keys).
const keyResult = (result) => !result.typed ? false : result.complete && result.ok && result.after === 'gone' ? true : MCODE_UNKNOWN;

async function liveRecord(recordsDir, id, homeDir) {
  if (typeof id !== 'string' || !MCODE_SESSION_ID.test(id) || !recordsDir) return null;
  const record = await readRecord(path.join(recordsDir, `${id}.json`));
  return validAgyRecord(record, id, homeDir) && record.agyPid !== undefined ? record : null;
}

export async function answerMcodeInConsole({ recordsDir, id, questions, items, requestAtMs, homeDir, run = runConsoleHelper }) {
  const record = await liveRecord(recordsDir, id, homeDir);
  if (!record) return false;
  // The hook saves the time of each `ask_user` call before its POST: a newer call is another request (its POST can fail).
  const askAtMs = await readMcodeAskAtMs(recordsDir, id);
  if (askAtMs === null || !(askAtMs <= Number(requestAtMs))) return null;
  const input = mcodeAnswerInput(record, questions, items);
  return input ? keyResult(await run(input)) : false;
}

export async function approveMcodeInConsole({ recordsDir, id, approval, decision, requestAtMs, homeDir, run = runConsoleHelper }) {
  const tool = approval?.display?.find?.((item) => item.label === 'Tool')?.text, text = mcodeApprovalText(approval);
  // No Command or File text to check on screen: the request is not bound to a dialog, so nothing is typed.
  if (!['allow', 'deny'].includes(decision) || typeof tool !== 'string' || typeof text !== 'string' || !text.trim()) return false;
  const record = await liveRecord(recordsDir, id, homeDir);
  if (!record) return false;
  // The hook writes a `question` record at PermissionRequest; a later event of the session ends the approval.
  if (record.state !== 'question') return null;
  // A newer PermissionRequest wrote the record after this request opened (its wait POST can fail): the dialog is another request.
  if (!(Number(record.stateAtMs) <= Number(requestAtMs))) return null;
  return keyResult(await run(mcodeApprovalInput(record, tool, text, decision)));
}
