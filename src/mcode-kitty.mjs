// Phone answers for MiniMax Code (mcode) questions and approvals, typed as keys into the kitty window of the live mcode TUI.
// Each key comes only after a fresh screen read shows the prompt of that request. The screen text is used only for that check:
// never stored, logged, or put in an error. Strings and keys: mcode 0.8.9 `chunks/launcher-OLUE7ZOX.js` line 258.
import { execFile } from 'node:child_process';
import os from 'node:os';
import path from 'node:path';
import { agyFocusTarget, readRecord, validAgyRecord } from './antigravity-data.mjs';
import { processStart } from './claude-registry.mjs';
import { MCODE_SESSION_ID, readMcodeAskAtMs } from './mcode-live.mjs';
import { typedAsOne } from './kitty-paste.mjs';

// The answer reached the keys, but the prompt did not change: the request is not retried.
export const MCODE_UNKNOWN = 'unknown';
const SETTLE_MS = 300;
const MAX_OTHER = 500;

const defaultKitty = (args, input) => new Promise((resolve, reject) => {
  const child = execFile('kitty', args, { timeout: 3000, maxBuffer: 512 * 1024 }, (error, stdout) => (error ? reject(error) : resolve(stdout)));
  // A text goes on stdin: kitty parses escapes such as \e in a positional argument.
  if (input !== undefined) child.stdin.end(input, 'utf8');
});
const defaultWait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const compact = (value) => String(value).replace(/\s+/g, '');

// The last frame with this title on the screen (`╭─ <title> … ╮`, `│ body │`, `├─┤`, `│ footer │`, `╰─╯`), or null.
function lastFrame(screen, title) {
  const lines = String(screen).split('\n');
  const top = lines.findLastIndex((line) => line.trimStart().startsWith(`╭─ ${title} `));
  if (top < 0) return null;
  const bottom = lines.findIndex((line, index) => index > top && line.trimStart().startsWith('╰'));
  if (bottom < 0) return null;
  const inner = lines.slice(top + 1, bottom);
  const split = inner.findIndex((line) => line.trimStart().startsWith('├'));
  const content = (line) => line.replace(/^\s*│ /, '').replace(/\s*│\s*$/, '');
  return { title: lines[top], body: (split < 0 ? inner : inner.slice(0, split)).map(content),
    footer: (split < 0 ? [] : inner.slice(split + 1)).map(content).join(' ') };
}

const labelAt = (rest, label) => rest === label || rest.startsWith(`${label}  `);
const SINGLE_ROW = /^(?:›| ) ([1-9])  (.+)$/;
const MULTI_ROW = /^(?:→| ) ([●○]) ([1-9])  (.+)$/;

// The Ask panel of step `index` of these questions, or null: the step count in the title, the question text, the option rows in
// order with their numbers, the Other row, and no goal countdown. `marks`: the selected option numbers of a multiple choice step.
export function mcodeAskView(screen, questions, index) {
  const frame = lastFrame(screen, 'Ask');
  const question = questions[index];
  if (!frame || !question) return null;
  const total = questions.length;
  if (!(total === 1 ? frame.title.includes(' 1 of 1 ─╮') : frame.title.includes(`/${total} answered ─╮`))) return null;
  if (frame.body.some((line) => /Auto-continue in |Time is up/.test(line))) return null;
  const row = question.multiSelect ? MULTI_ROW : SINGLE_ROW;
  const first = frame.body.findIndex((line) => row.test(line));
  const textMode = frame.footer.includes('Type your answer');
  const intro = frame.body.slice(0, first < 0 ? frame.body.length : first);
  if (!compact(intro.join('')).includes(compact(question.question))) return null;
  // In the text field mode the body shows the typed text after the question. `lines`: the field rows without the `›` marker, so
  // that a folded paste (`[paste #1 +24 lines]`) can be checked.
  if (textMode) {
    const text = compact(frame.body.join(''));
    const end = frame.body.findIndex((_, at) => compact(frame.body.slice(0, at + 1).join('')).includes(compact(question.question)));
    return { textMode, typed: text.slice(text.indexOf(compact(question.question)) + compact(question.question).length),
      lines: frame.body.slice(end + 1).map((line) => line.replace(/^[ │┃>›❯]+/, '')).filter(Boolean) };
  }
  if (first < 0) return null;
  const marks = new Set();
  let next = first;
  for (const [number, option] of question.options.map((item, at) => [at + 1, item])) {
    const found = frame.body.findIndex((line, at) => at >= next && row.test(line));
    const match = row.exec(frame.body[found] || '');
    if (!match) return null;
    const [digit, rest] = question.multiSelect ? [match[2], match[3]] : [match[1], match[2]];
    if (Number(digit) !== number || !labelAt(rest, option.label)) return null;
    if (question.multiSelect && match[1] === '●') marks.add(number);
    next = found + 1;
  }
  const other = question.multiSelect ? /^(?:→| )   o  Other…/ : new RegExp(`^(?:›| ) ${question.options.length + 1}  Other…`);
  const rest = frame.body.slice(next);
  if (!rest.some((line) => other.test(line)) || rest.some((line) => row.test(line) && !other.test(line))) return null;
  if (!(question.multiSelect ? frame.footer.includes('Space toggle') : frame.footer.includes(' select '))) return null;
  return { textMode, marks };
}

// The mcode tool label of the approval title: `-` and `_` become spaces, then the first letter is upper case (`$K`).
export const mcodeToolLabel = (name) => {
  const text = name.replaceAll(/[-_]+/gu, ' ').trim();
  return text ? text.replace(/^\p{Ll}/u, (letter) => letter.toLocaleUpperCase()) : 'Unknown';
};
const ROW = '^(?:› |  )';
const TAIL = '(?:\\s{2,}\\S.*)?$';
const ALLOW_ONCE = new RegExp(`${ROW}1 Allow(?: for this conversation| this conversation| conversation)?${TAIL}`);
const ALWAYS = new RegExp(`${ROW}2 Always allow(?: matching actions| matching)?${TAIL}`);
const DENY = new RegExp(`${ROW}([23]) Deny(?: and guide MCode| and guide)?${TAIL}`);
// The panels that take a decision key (the Ask panel and the approval dialog with its sub-steps), and with them the panel that
// applies a decision: a message typed under one of them would answer it.
const CHOICE_PANELS = String.raw`Ask|Cancel this question\?|◆ Approval required|◆ Save permission rule|× Deny action`;
export const MCODE_CHOICE_PANEL_ROW = String.raw`\s*╭─ (?:${CHOICE_PANELS}) .*`;
export const MCODE_KEY_PANEL_ROW = String.raw`\s*╭─ (?:${CHOICE_PANELS}|◌ Applying permission…) .*`;
const CHOICE_PANEL = new RegExp(`^${MCODE_CHOICE_PANEL_ROW}$`, 'm');
// The compacted characters of a cut Command or File text that must show.
export const MCODE_TEXT_PREFIX = 24;
const escapeText = (text) => text.replace(/[\\^$.*+?()[\]{}|/-]/g, '\\$&');
// The characters of a text without whitespace, each escaped, with any whitespace or frame border between them: the text can wrap.
export const mcodeSpanned = (text) => [...text.replace(/\s+/g, '')].map(escapeText).join(String.raw`[\s│]*`);
// A text as the check compares it: no whitespace, and no control character (mcode strips them before it shows a text).
export const mcodeSqueeze = (text) => String(text).replace(/[\s\x00-\x1f\x7f-\x9f]+/g, '');
// The escaped compacted characters of a text, for the Windows rows.
export const mcodeTextChars = (text) => [...mcodeSqueeze(text)].map(escapeText);

// The Command or File item of an mcode approval card (`{ label, text }`), or undefined.
export const mcodeApprovalItem = (approval) => approval?.display?.find?.((item) => ['Command', 'File'].includes(item.label));

// The frame title ends with exactly this tool label (` Bash ─╮` of `Mcp x Bash` is another tool).
const titleOf = (frame, tool) => frame.title.trimEnd().endsWith(`─ ${mcodeToolLabel(tool)} ─╮`);

// A wrapped row of the command (launcher `XK`: the rows after the first have four spaces in place of `  $ `).
const CONTINUED = /^ {4} *\S/;
// The status line of `Zk` when `Xk` cut the evidence to 6 rows: `Details 6 of 9 lines · Ctrl+E review all`, `6/9 · Ctrl+E`, or
// the forms with `PgUp/PgDn` while it scrolls.
export const MCODE_DETAILS = String.raw`(?:Details )?\d+(?:-\d+)?(?: of |/)\d+\b.*(?:Ctrl\+E|PgUp/PgDn).*`;
const DETAILS = new RegExp(String.raw`^\s*` + MCODE_DETAILS + '$');

// The Command or File text of the dialog as mcode shows it, or null. A command: the `  $ ` (or `  › `) row and its wrapped rows,
// without the marker column (`XK`), cut when the `Zk` status line follows. A file: the path of the first `  ┌ <path> · …` header
// row (launcher `wD`), cut when `tu` ended the row with `…` before the first ` · `.
function dialogText(rows, file) {
  if (file) {
    const header = rows.find((row) => row.startsWith('  ┌ '));
    if (!header) return null;
    const rest = header.slice(4), at = rest.indexOf(' · ');
    return at >= 0 ? { text: rest.slice(0, at), cut: false } : rest.endsWith('…') ? { text: rest.slice(0, -1), cut: true } : null;
  }
  const first = rows.findIndex((row) => /^ {2}[$›] /.test(row));
  if (first < 0) return null;
  let end = first + 1;
  while (end < rows.length && CONTINUED.test(rows[end])) end += 1;
  return { text: rows.slice(first, end).map((row) => row.slice(4)).join(''), cut: rows.slice(end).some((row) => DETAILS.test(row)) };
}

// Whether these body rows show the card's Command or File text: the whole text, whitespace aside. Only when mcode cut it, the
// shown text may be a part of it from the start, with at least MCODE_TEXT_PREFIX characters.
function textShown(rows, item) {
  const want = typeof item?.text === 'string' ? mcodeSqueeze(item.text) : '';
  const shown = want && dialogText(rows, item.label === 'File');
  if (!shown) return false;
  const seen = mcodeSqueeze(shown.text);
  return seen === want || (shown.cut && seen.length >= MCODE_TEXT_PREFIX && seen.length < want.length && want.startsWith(seen));
}

// The approval list of this tool and this Command or File text, or null: the `◆ Approval required` title with exactly the tool
// label, the text in the body above the rows, the last rows `1 Allow…`, an optional `2 Always allow…`, and the Deny row with the
// next number, and `Esc deny` in the footer. `always`: the list has the `2 Always allow…` row.
export function mcodeApprovalView(screen, tool, item) {
  const frame = lastFrame(screen, '◆ Approval required');
  if (!frame || typeof tool !== 'string' || !titleOf(frame, tool) || !frame.footer.includes('Esc deny')) return null;
  const deny = frame.body.findLastIndex((line) => DENY.test(line));
  if (deny < 1) return null;
  const always = DENY.exec(frame.body[deny])[1] === '3';
  const allow = deny - (always ? 2 : 1);
  if (allow < 0 || !ALLOW_ONCE.test(frame.body[allow]) || (always && !ALWAYS.test(frame.body[deny - 1]))) return null;
  return textShown(frame.body.slice(0, allow), item) ? { always } : null;
}

// The confirm step of `2 Always allow` for this tool: `◆ Save permission rule`, `Always allow matching actions?`, `Enter save…`.
export function mcodeSaveRuleView(screen, tool) {
  const frame = lastFrame(screen, '◆ Save permission rule');
  return Boolean(frame && typeof tool === 'string' && titleOf(frame, tool) && frame.body.some((line) => line.trim() === 'Always allow matching actions?')
    && frame.footer.includes('Enter save'));
}

// The kitty window of a live mcode, or null: the hook record of the session, the mcode PID with its start ticks, and the kitty checks
// of agy (an ancestor kitty and a socket of this user). A record without kitty remote control gives null with no kitty call.
export async function mcodeTarget({ dataDir, id, procDir, startOf, homeDir }) {
  if (typeof id !== 'string' || !MCODE_SESSION_ID.test(id) || !dataDir) return null;
  const record = await readRecord(path.join(dataDir, `${id}.json`));
  if (!validAgyRecord(record, id, homeDir) || record.agyPid === undefined || await startOf(record.agyPid) !== record.agyStartTicks) return null;
  const target = await agyFocusTarget(record, { procDir });
  return target ? { record, target } : null;
}

const command = (exec, target) => (action, args = [], input) =>
  exec(['@', '--to', target.listenOn, action, '--match', `id:${target.windowId}`, ...args], input);

// mcode reads an Other text that is an option number, label, or a comma list of them as those options (`Z3`): such a text is refused.
const otherText = (value, question) => {
  if (typeof value !== 'string' || !value.trim() || value.length > MAX_OTHER || /[\x00-\x1f\x7f-\x9f]/.test(value)) return false;
  const parts = question.multiSelect ? value.split(/[,，、]/u).map((part) => part.trim()).filter(Boolean) : [value.trim()];
  const option = (part) => (Number.isInteger(Number(part)) && Number(part) >= 1 && Number(part) <= question.options.length)
    || question.options.some((item) => item.label.trim().toLocaleLowerCase() === part.toLocaleLowerCase());
  return !parts.every(option);
};

// Whether these answer items fit the steps: known option labels, and either marked options or one usable Other text per step.
export function mcodeAnswerFits(questions, items) {
  if (!Array.isArray(questions) || !questions.length || !Array.isArray(items) || items.length !== questions.length) return false;
  return items.every((item, index) => {
    const question = questions[index];
    const selected = Array.isArray(item?.selected) ? item.selected : [];
    // The panel keeps either the marked options or one Other text.
    if (item?.other !== undefined && (selected.length || !otherText(item.other, question))) return false;
    return selected.every((label) => question.options.some((option) => option.label === label));
  });
}

// Types a phone answer into the mcode Ask panel. Returns true when the panel left each step after its key, null when no Ask panel
// shows before the first key or the last `ask_user` call is newer than the request (`requestAtMs`) or unknown, false (nothing typed) on a mismatch
// before the first key, and MCODE_UNKNOWN once a key went out without that proof.
export async function answerMcodeInKitty({ dataDir, id, questions, items, requestAtMs, procDir = '/proc', startOf = processStart,
  homeDir = os.homedir(), exec = defaultKitty, wait = defaultWait }) {
  if (!mcodeAnswerFits(questions, items)) return false;
  const found = await mcodeTarget({ dataDir, id, procDir, startOf, homeDir });
  if (!found) return false;
  // The hook saves the time of each `ask_user` call before its POST: a newer call is another request (its POST can fail).
  const askAtMs = await readMcodeAskAtMs(dataDir, id);
  if (askAtMs === null || !(askAtMs <= Number(requestAtMs))) return null;
  const cmd = command(exec, found.target);
  let sent = false;
  // A key counts as sent before kitty answers: a failed call can still have typed it.
  const send = (...args) => { sent = true; return cmd(...args); };
  const stop = () => (sent ? MCODE_UNKNOWN : false);
  const screen = () => cmd('get-text', ['--extent', 'screen']);
  const key = (text) => send('send-text', ['--', text]);
  try {
    let current = await screen();
    for (const [index, question] of questions.entries()) {
      const view = mcodeAskView(current, questions, index);
      if (!view || view.textMode) return index === 0 && !lastFrame(current, 'Ask') ? null : stop();
      const item = items[index];
      const numberOf = (label) => question.options.findIndex((option) => option.label === label) + 1;
      if (item.other !== undefined) {
        await key('o');
        await wait(SETTLE_MS);
        if (!mcodeAskView(await screen(), questions, index)?.textMode) return stop();
        await send('send-text', ['--bracketed-paste=enable', '--stdin'], item.other);
        await wait(SETTLE_MS);
        const typed = mcodeAskView(await screen(), questions, index);
        if (!typed?.textMode || !(typed.typed.includes(compact(item.other)) || typedAsOne(item.other, typed.lines))) return stop();
        await send('send-key', ['enter']);
      } else if (!question.multiSelect) {
        await key(String(numberOf(item.selected[0])));
      } else {
        const wanted = new Set(item.selected.map(numberOf));
        let marks = view.marks;
        for (const number of question.options.map((_, at) => at + 1)) {
          if (marks.has(number) === wanted.has(number)) continue;
          await key(String(number));
          await wait(SETTLE_MS);
          const after = mcodeAskView(await screen(), questions, index);
          if (!after || after.textMode || after.marks.has(number) !== wanted.has(number)) return stop();
          marks = after.marks;
        }
        if (marks.size !== wanted.size || [...wanted].some((number) => !marks.has(number))) return stop();
        await send('send-key', ['enter']);
      }
      await wait(SETTLE_MS);
      current = await screen();
      if (mcodeAskView(current, questions, index)) return MCODE_UNKNOWN;
      if (index + 1 < questions.length && !mcodeAskView(current, questions, index + 1)) return MCODE_UNKNOWN;
    }
    return true;
  } catch { return stop(); }
}

// Allows (key `2`, `Always allow matching actions`, then Enter on its confirm step) or denies (Esc) the mcode approval list of
// this tool and this Command or File text. mcode has no one-time allow: key `1` would save a conversation rule, so it is never
// typed, and a list without the `2 Always allow…` row (where `2` denies) gets no key. Returns true when the list or its confirm
// step left after the keys, null when the session asks no approval now or the hook record is newer than the request, false when
// no key went out, or MCODE_UNKNOWN once a key went out without that proof.
export async function approveMcodeInKitty({ dataDir, id, approval, decision, requestAtMs, procDir = '/proc', startOf = processStart,
  homeDir = os.homedir(), exec = defaultKitty, wait = defaultWait }) {
  const tool = approval?.display?.find?.((item) => item.label === 'Tool')?.text, item = mcodeApprovalItem(approval);
  if (!['allow', 'deny'].includes(decision) || typeof tool !== 'string') return false;
  const found = await mcodeTarget({ dataDir, id, procDir, startOf, homeDir });
  if (!found) return false;
  // The hook writes a `question` record at PermissionRequest; a later event of the session ends the approval.
  if (found.record.state !== 'question') return null;
  // A newer PermissionRequest wrote the record after this request opened (its wait POST can fail): the dialog is another request.
  if (!(Number(found.record.stateAtMs) <= Number(requestAtMs))) return null;
  const cmd = command(exec, found.target);
  const screen = () => cmd('get-text', ['--extent', 'screen']);
  let sent = false;
  const send = (...args) => { sent = true; return cmd(...args); };
  try {
    const before = await screen();
    const view = mcodeApprovalView(before, tool, item);
    if (!view) return lastFrame(before, '◆ Approval required') ? false : null;
    if (decision === 'deny') {
      await send('send-key', ['escape']);
      await wait(SETTLE_MS);
      return mcodeApprovalView(await screen(), tool, item) ? MCODE_UNKNOWN : true;
    }
    if (!view.always) return false;
    await send('send-text', ['--', '2']);
    await wait(SETTLE_MS);
    const after = await screen();
    // No decision panel left: mcode took the rule at once (its `◌ Applying permission…` panel can show).
    if (!CHOICE_PANEL.test(after)) return true;
    if (!mcodeSaveRuleView(after, tool)) return MCODE_UNKNOWN;
    await send('send-key', ['enter']);
    await wait(SETTLE_MS);
    return mcodeSaveRuleView(await screen(), tool) ? MCODE_UNKNOWN : true;
  } catch { return sent ? MCODE_UNKNOWN : false; }
}
