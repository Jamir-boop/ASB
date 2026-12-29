// Makes agy-mcode.json: the results of the baseline modules of part 1E (agy, mcode, and the resume of a session) for fixed and random input
// (always the same input). Each table is a list of rows: the arguments, then the result; `null` in place of a result of `undefined`. No
// program starts: kitty, PowerShell, and the terminals are functions here.
// Use: HOME=<empty folder> ASB_BASELINE=<baseline folder> node make-agy-mcode.mjs [<random cases for each table>] > agy-mcode.json
// A longer check: a larger count or another SEED, then `ASB_AGY_MCODE=<file> cargo test -p asb-core --test baseline part_agy_mcode`.
import { execFileSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { pathToFileURL } from 'node:url';

const baseline = process.env.ASB_BASELINE;
if (!baseline) throw new Error('Set ASB_BASELINE to the baseline folder.');
const count = Number(process.argv[2] ?? 15);
const seedText = process.env.SEED;
const load = (name) => import(pathToFileURL(path.resolve(baseline, name)));
const agy = await load('src/antigravity-data.mjs');
const agyMailbox = await load('src/agy-mailbox.mjs');
const live = await load('src/mcode-live.mjs');
const kitty = await load('src/mcode-kitty.mjs');
const win = await load('src/mcode-console.mjs');
const data = await load('src/mcode-data.mjs');
const resume = await load('src/session-resume.mjs');
const { PI_SESSION_FILE } = await load('src/pi-data.mjs');
const panels = await load('test/mcode-screens.mjs');

// A small fixed random source (mulberry32).
let seed = Number(seedText ?? 20261222);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const many = (make, times = count) => Array.from({ length: times }, make);
const words = (list, max, separator = '') => Array.from({ length: int(max + 1) }, () => pick(list)).join(separator);
const rows = (inputs, work) => inputs.map((args) => [...args, work(...args) ?? null]);
const rowsLater = async (inputs, work) => { const result = []; for (const args of inputs) result.push([...args, await work(...args) ?? null]); return result; };
const single = (list) => list.map((value) => [value]);

// One edit of a screen or a text: a character or a line goes, changes, or comes in.
const EXTRA = ['', '', '', ' ', '  ', 'a', 'S', '1', '2', '3', '9', '0', '│', '╭', '╰', '├', '─', '●', '○', '→', '›', '❯', '>', '$', '┌', '·', '…', ' · ', '\n', '\r', '\t', '\ufeff', '\u0085',
  '\u00a0', '\u2028', '\u001f', '😀', 'é', '+', '-', '/', '.', ',', '⎿', 'x', '[x]', '(', '\\'];
const editText = (text) => {
  const at = int(text.length + 1);
  return (text.slice(0, at) + pick(EXTRA) + text.slice(at + int(3))).toWellFormed();
};
const editLines = (text) => {
  const lines = text.split('\n'), at = int(lines.length), other = int(lines.length);
  return pick([() => lines.toSpliced(at, 1), () => lines.toSpliced(at, 0, lines[other]), () => lines.with(at, lines[other]), () => lines.toSpliced(at, 0, ''),
    () => lines.with(at, lines[at].trim()), () => lines.with(at, `${lines[at]}${pick(EXTRA)}`), () => lines.slice(at), () => lines.slice(0, at + 1), () => [...lines, ...lines]])().join('\n');
};
const edit = (text) => (chance(0.6) ? editText(text) : editLines(text));
const edits = (list, times = 1) => list.flatMap((text) => many(() => edit(text), times));

const HOME = '/home/u';
const UUID = '01234567-89ab-4def-8123-456789abcdef', OTHER_UUID = '11234567-89ab-4def-8123-456789abcdef';
const MVS = `mvs_${'0123456789abcdef'.repeat(2)}`, OTHER_MVS = `mvs_${'e'.repeat(32)}`;
const place = fs.mkdtempSync(path.join(os.tmpdir(), 'make-agy-mcode-'));
process.on('exit', () => fs.rmSync(place, { recursive: true, force: true }));
const at = (...parts) => path.join(place, ...parts);
const proc = at('proc');
// kitty 300 -> agy or mcode 400, as in the tests of the baseline.
for (const [pid, comm, parent] of [[300, 'kitty', 1], [400, 'agy', 300], [500, 'node', 1]]) {
  fs.mkdirSync(path.join(proc, String(pid)), { recursive: true });
  fs.writeFileSync(path.join(proc, String(pid), 'stat'), `${pid} (${comm}) S ${parent} ${Array(17).fill('0').join(' ')} 1 0 0\n`);
}
const startOf = async (pid) => ({ 400: '4377321', 500: '88' })[pid] ?? null;

// Paths, titles, IDs, and records.
const brain = `${HOME}/.gemini/antigravity-cli/brain`;
const transcript = `${brain}/${UUID}/.system_generated/logs/transcript.jsonl`;
const pathTexts = [transcript, transcript.replace('.jsonl', '_full.jsonl'), `${HOME}/.gemini/antigravity-cli`, `${HOME}/.gemini/antigravity-cli/`, `${HOME}/.gemini/antigravity-cli/x`, '/', '', 'a', './a', '/a/..',
  '/a//b', '/a/', transcript.replace(UUID, UUID.toUpperCase()), transcript.replace(UUID, OTHER_UUID), transcript.replace('/brain/', '/brain/../brain/'), transcript.replace('/brain/', '/brain//'), `${brain}//`,
  ...[4095, 4096, 4097].map((size) => `/${'a'.repeat(size - 1)}`), `/${'😀'.repeat(2048)}`, '/a\u0000', '/a\u001f', '/a\u007f', '/a\u0080', '/a\n'];
const pathInputs = [...pathTexts, ...edits(pathTexts.slice(0, 5), 4), ...edits([transcript, pathTexts[1]], count)].flatMap((value) => [undefined, UUID, pick([OTHER_UUID, UUID.toUpperCase(), 'x', ''])]
  .map((id) => [value, id ?? null]));
const titleTexts = ['', ' ', 'a', ' a ', ...[79, 80, 81, 199, 200, 201].map((size) => 'a'.repeat(size)), '😀'.repeat(40), '😀'.repeat(41), '😀'.repeat(100), `${'😀'.repeat(100)}a`, 'a\u0007', 'a\u007f', 'a\u009f',
  'a\u200bb', 'a\u2028', '\u2029a', '\u2028a', '\ufeffa', 'a\u00adb', 'a\u0085b', '\u0085a', 'a\u{e0001}b', 'a\u061cb', 'a\tb', '\ta', ...many(() => editText(pick(['asb-agy-w', 'Fix the reader', ' x '])))];
const parentTexts = [UUID, UUID.toUpperCase(), OTHER_UUID, OTHER_UUID.toUpperCase(), '', 'x', `${UUID} `, `${OTHER_UUID}\n`, ...many(() => editText(OTHER_UUID))];

const goodRecord = () => ({ conversationId: UUID, workspace: '/work/demo', state: pick(['idle', 'working', 'question', 'done', 'failed']), stateAtMs: 1000 + int(9), createdAtMs: 900,
  ...(chance(0.8) ? { agyPid: 400, agyStartTicks: '4377321' } : {}), ...(chance(0.7) ? { kittyWindowId: '7', kittyPid: '300', kittyListenOn: 'unix:@kitty-300' } : {}),
  ...(chance(0.2) ? { background: true } : {}), ...(chance(0.4) ? { transcriptMtimePath: transcript } : {}), ...(chance(0.6) ? { event: pick(['SessionStart', 'PreInvocation', 'PostInvocation', 'PreToolUse', 'PostToolUse', 'Stop']) } : {}),
  ...(chance(0.4) ? { parentConversationId: OTHER_UUID, ...(chance(0.6) ? { agentName: 'research' } : {}) } : {}) });
const FIELD_VALUES = { conversationId: [OTHER_UUID, UUID.toUpperCase()], workspace: ['', 'rel', '/a/../b', '/a/', '/a\n', '/', '/é'], state: ['asleep', 'Idle'], stateAtMs: [0, -1, 0.5, 1e300, '5'], createdAtMs: [0, -1, 1e-9],
  agyPid: [1, 2, 0, -5, 2.5, 4294967295, 4294967296, 1e15, '400'], agyStartTicks: ['', '1', '1'.repeat(20), '1'.repeat(21), '1a', '１', 5], kittyWindowId: ['', '0', '1'.repeat(10), '1'.repeat(11), '-1', 7], kittyPid: ['0', 'x', '1'.repeat(11)],
  kittyListenOn: ['unix:/', 'unix:/a', 'unix:@', 'unix:@a', 'tcp:x', 'unix:a', 'unix:/a\u007f', 'unix:/a\u0080', `unix:/${'a'.repeat(294)}`, `unix:/${'a'.repeat(295)}`], background: [false, true, 1, 'true'],
  transcriptMtimePath: ['', '/etc/passwd', `${brain}/x`, `${brain}/../x`], event: ['', 'stop', 'SessionEnd'], parentConversationId: ['', UUID, UUID.toUpperCase(), OTHER_UUID.toUpperCase(), 'x'],
  agentName: ['', ' a', 'a'.repeat(80), 'a'.repeat(81), 'a\u200bb', 'é'] };
const recordCases = [null, 5, 'x', [], {}, [goodRecord()], ...many(goodRecord), ...Object.entries(FIELD_VALUES).flatMap(([key, values]) => [...values, null, {}, []].map((value) => ({ ...goodRecord(), [key]: value }))),
  ...Object.keys(FIELD_VALUES).flatMap((key) => many(() => { const { [key]: _gone, ...rest } = goodRecord(); return rest; }, 3)), { ...goodRecord(), extra: 1 }];

// The agy screens.
const interruptedLine = '  ⎿  Interrupted · What should Antigravity CLI do instead?';
const agyPrompt = '\n\n──────────────────────────────\n> \n──────────────────────────────\n  ? for shortcuts';
const workingLine = '  ⎿  Running command...';
const agyScreens = [`● Tool\n${interruptedLine}${agyPrompt}`, `● Tool\n  ⎿  User declined the tool call\n${interruptedLine}${agyPrompt}`, `● Tool\n${workingLine}${agyPrompt}`,
  `${interruptedLine}\n> Please continue\n● Shell\n${workingLine}${agyPrompt}`, `${interruptedLine}${agyPrompt}\n> Please continue\n● Shell`, `${interruptedLine}\n> My draft`,
  `${interruptedLine}${agyPrompt.replace('> ', '> \n draft')}`, interruptedLine, '', '>', '\n>', `Interrupted · What should Antigravity CLI do instead?\n>\n`,
  `${interruptedLine}\n${'─'.repeat(9)}\n>`, `${interruptedLine}\n${'─'.repeat(10)}\n>`, `${interruptedLine}\n>\n\n${'│ '.repeat(5)}`, `${interruptedLine}\n>\n>\u2028x`];
const interruptScreens = [...agyScreens, ...edits(agyScreens.slice(0, 7), Math.ceil(count / 2)), ...many(() => edit(edit(edit(agyScreens[0]))), count * 2)];

const commandTexts = ['touch asb-probe-ok.txt', 'ls -l', 'rtk ls -l', 'rm -rf /tmp/x', `echo ${'word '.repeat(12)}end`, `echo ${'x'.repeat(33)}😀`, `echo ${'x'.repeat(33)}😀😀 abcdefgh ${'y'.repeat(28)}`, 'a\u00a0b\u0085c', '\ud83d', '',
  '😀'.repeat(20) + 'a', `${'😀'.repeat(20)}ab`];
const fileTexts = ['/home/user/ws/probe2.txt', 'probe2.txt', '/', '', '/home/user/ws/é 😀.txt', '/home/user/ws/a +1', '/x/...'];
const agyApproval = (title, label, text) => ({ title, display: [...(chance(0.1) ? [{ label: 'Size', text: '2 characters' }] : []), { label, text }] });
const COMMAND_TITLE = 'Allow a shell command?', NEW_TITLE = 'Allow a new file?', EDIT_TITLE = 'Allow a file edit?';
const commandScreen = (shown) => `Requesting permission for:\n   ${shown}\nRun this command?\n> 1. Yes, run command\n  2. Yes, and always allow in this conversation for commands that start with 'touch'\n  3. Yes, and always allow for commands that start with 'touch' (Persist to settings.json)\n  4. No, cancel\n  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command`;
const newScreen = (shown) => `${shown}  +1\n  1  +  hi\nAllow creation of this file?\n> 1. Yes, allow creation\n  2. No, deny creation\n  ↑/↓ Navigate · f full diff`;
const editScreen = (shown) => `${shown}  +1 -1\n  1  -  hi\n  1  +  hello\n  shift+tab to auto-approve file edits\nAccept this file edit?\n> 1. Yes, accept this change\n  2. No, reject this change\n  ↑/↓ Navigate · f full diff`;
const wrap = (text) => { const at = int(text.length + 1); return chance(0.3) ? `${text.slice(0, at)}\n   ${text.slice(at)}`.toWellFormed() : text.toWellFormed(); };
const shownFile = (file) => pick([file, `/home/.../${path.basename(file)}`, path.basename(file), `...${file}`, '/home/.../other.txt']);
const agyDialog = () => {
  const [command, file] = [pick(commandTexts), pick(fileTexts)];
  const text = chance(0.8) ? command : pick(commandTexts), target = chance(0.8) ? file : pick(fileTexts);
  return pick([[commandScreen(wrap(text)), agyApproval(COMMAND_TITLE, 'Command', command)], [commandScreen(wrap(text)), agyApproval(COMMAND_TITLE, 'Command', command)],
    [newScreen(shownFile(target)), agyApproval(NEW_TITLE, 'File', file)], [editScreen(shownFile(target)), agyApproval(EDIT_TITLE, 'File', file)],
    [editScreen(shownFile(target)), agyApproval(NEW_TITLE, 'File', file)], [commandScreen(text.toWellFormed()), agyApproval('Allow?', 'Command', command)]]);
};
const plainDialogs = [...commandTexts.map((text) => [commandScreen(text.toWellFormed()), agyApproval(COMMAND_TITLE, 'Command', text)]),
  ...fileTexts.flatMap((file) => [[newScreen(file), agyApproval(NEW_TITLE, 'File', file)], [editScreen(file), agyApproval(EDIT_TITLE, 'File', file)]])];
const below = (lines) => `${plainDialogs[0][0]}${'\nmore'.repeat(lines)}`;
const before = (lines) => newScreen(`/home/user/ws/probe2.txt${'\nline'.repeat(lines)}`);
const between = (lines) => plainDialogs[0][0].replace('Run this command?\n', `Run this command?\n${'x\n'.repeat(lines)}`);
const options = (lines) => plainDialogs[0][0].replace('  2. Yes', `${'x\n'.repeat(lines)}  2. Yes`);
const dialogInputs = [...plainDialogs, ...[3, 4, 5].map((lines) => [below(lines), plainDialogs[0][1]]), ...[26, 27, 28, 29, 30].map((lines) => [before(lines), agyApproval(NEW_TITLE, 'File', fileTexts[0])]),
  ...[3, 4, 5, 6].map((lines) => [between(lines), plainDialogs[0][1]]), ...[4, 5, 6, 7, 8, 9].map((lines) => [options(lines), plainDialogs[0][1]]), ...many(agyDialog),
  ...many(() => { const [screen, approval] = agyDialog(); return [edit(screen), approval]; }, count * 3), ...many(() => { const [screen, approval] = agyDialog(); return [edit(edit(edit(screen))), approval]; }, count)];

// Questions and answers for both apps.
const LABELS = ['Kiwi', 'Plum', 'Salt', 'Pepper', 'Lime', 'Plum  dark', '1', '2', 'A, b', '😀 cake', '\ud83d half', 'İstanbul', 'ı', 'I', 'ΑΣ', ' padded ', 'Write-in...', 'Other…', 'ß', 'e\u0301'];
const OTHERS = ['Teal, with a comma', 'Synthetic dragon fruit, \\e[201~ cut', '2', 'plum', ' Kiwi ', '', ' ', 'x'.repeat(500), 'x'.repeat(501), '😀'.repeat(250), 'Line\nbreak', 'tab\tbed', 'a\u0085b', 'a\u009fb', '\ud83d', 'kiwi, plum', 'kiwi，salt、1',
  ',', '1.0', '0x1', '1e0', 'Infinity', '😀 CAKE', 'i\u0307stanbul', 'I', 'ı', 'ας', '\u00a0', 'Synthetic dragon fruit with lime. '.repeat(6).trim(), 'SS'];
const question = () => {
  const labels = [...new Set(many(() => pick(LABELS), chance(0.1) ? pick([0, 9, 10]) : 1 + int(4)))];
  return { question: pick(['Synthetic: which fruit?', `Synthetic: which fruit goes in the large bowl on the ${pick(['left', 'right'])} table?`, 'ASB probe: pick a fruit', `${'q'.repeat(59)}😀 or else`, `${'a'.repeat(58)} b c`, '\ud83d half?', 'cut \ud83d', 'x',
    chance(0.1) ? '' : 'Which $ (one) [is] /it/ - {ok}?']), options: labels.map((label) => ({ label })), multiSelect: chance(0.4) };
};
const answerOf = (asked) => {
  if (chance(0.3)) return { selected: chance(0.9) ? [] : ['Kiwi'], other: pick(OTHERS) };
  const labels = asked.options.map((item) => item.label);
  if (chance(0.06)) return { selected: pick([[], ['Mango'], [...labels, ...labels]]) };
  return { selected: asked.multiSelect ? labels.filter(() => chance(0.5)).sort(() => random() - 0.5) : labels.length ? [pick(labels)] : [] };
};
const dialogue = () => { const asked = many(question, chance(0.6) ? 1 : 2 + int(2)); return [asked, chance(0.95) ? asked.map(answerOf) : asked.slice(1).map(answerOf)]; };

// Runs an answer against a made-up app and keeps the screens that it gave: the Rust test gives the same screens again.
const outcome = (result) => (result === true ? 'done' : result === false ? 'failed' : result === null ? 'closed' : result);
async function replay(app, run) {
  const screens = [], calls = [];
  const glitch = pick([0, 0, 0.1, 0.3]);
  const exec = async (args, input) => {
    calls.push([...args.slice(3), ...(input === undefined ? [] : [`<${input}>`])].map((arg) => String(arg).toWellFormed()));
    if (args[3] !== 'get-text') { app.key(args, input); return ''; }
    const screen = (chance(glitch) ? edit(app.screen()) : app.screen()).toWellFormed();
    screens.push(screen);
    return screen;
  };
  const result = outcome(await run({ exec, wait: async () => {}, procDir: proc, startOf, homeDir: HOME }));
  return [screens, { result, calls }];
}
const writeRecord = (dir, id, fields) => {
  fs.mkdirSync(at(dir), { recursive: true });
  fs.writeFileSync(at(dir, `${id}.json`), JSON.stringify({ conversationId: id, workspace: '/work/demo', stateAtMs: 1000, createdAtMs: 900, agyPid: 400, agyStartTicks: '4377321', kittyWindowId: '7', kittyPid: '300',
    kittyListenOn: 'unix:@kitty-300', ...fields }));
};
writeRecord('agy', UUID, { state: 'question' });
writeRecord('mcode', MVS, { state: 'question' });
fs.writeFileSync(at('mcode', `${MVS}.ask.json`), '{"askAtMs":1000}');

function agyForm(asked) {
  let index = 0, marks = new Set(), mode = 'form', text = '';
  return {
    screen() {
      if (index >= asked.length) return `● Done${agyPrompt}`;
      if (mode !== 'form') return `Question ${index + 1}/${asked.length}: x\n\nYour answer:\n> ${mode === 'typed' ? text : ''}\n`;
      const { question: words, options: list, multiSelect } = asked[index];
      const option = (label, at) => `${at ? '  ' : '> '}${at + 1}. ${multiSelect ? `[${marks.has(at + 1) ? 'x' : ' '}] ` : ''}${label}`;
      return `● Chat\nQuestion ${index + 1}/${asked.length}: ${words}\n\n${[...list.map((item, at) => option(item.label, at)), `  ${list.length + 1}. Write-in...`].join('\n')}\n\n  ↑/↓ Navigate · enter Select · esc Skip`;
    },
    key(args) {
      const value = args.at(-1), next = () => { index += 1; marks = new Set(); mode = 'form'; };
      if (args[3] === 'send-key') return next();
      if (args.includes('--bracketed-paste=enable')) { mode = 'typed'; text = value.length > 100 && chance(0.7) ? `[Pasted text #1 ${value.length - (chance(0.7) ? 0 : 7)} chars]` : value; return undefined; }
      if (index < asked.length && Number(value) === asked[index].options.length + 1) { mode = 'field'; return undefined; }
      if (index < asked.length && asked[index].multiSelect) { if (!marks.delete(Number(value))) marks.add(Number(value)); return undefined; }
      return next();
    },
  };
}
const agyAnswers = [];
for (const [asked, items] of many(dialogue, count * 4)) {
  const [screens, result] = await replay(agyForm(asked), (tools) => agy.answerAgyInKitty({ dataDir: at('agy'), id: UUID, questions: asked, items, ...tools }));
  agyAnswers.push([asked, items, screens, result]);
}
const DECISIONS = ['allow', 'allow_always', 'deny'];
const agyApprovals = [];
for (const [first, approval] of [...many(agyDialog, count * 2)]) {
  let screen = first;
  const stuck = int(12);
  let keys = 0;
  const app = { screen: () => { if (keys && keys++ > stuck) screen = 'normal prompt\n> '; return screen; }, key: () => { keys = 1; } };
  const decision = pick(DECISIONS);
  const [screens, result] = await replay(app, (tools) => agy.approveAgyInKitty({ dataDir: at('agy'), id: UUID, approval, decision, ...tools }));
  agyApprovals.push([approval, decision, screens, result]);
}

// The mcode screens.
const { approvalCard, approvalPanel, askPanel, CUT_AFTER, filePanel, frame, fruit, LONG_COMMAND, NO_ALWAYS_ROWS, PROMPT, saveRulePanel, screenOf, size, toppings, WHOLE_CASES } = panels;
const plainQuestion = ({ question: words, options: list, multiSelect }) => ({ question: words, options: list.map(({ label }) => ({ label })), multiSelect });
const step = (asked, index, more = {}) => {
  // The made-up panels need a title that fits.
  const panel = askPanel(asked, index, { marks: new Set(asked[index].options.map((_, at) => at + 1).filter(() => chance(0.3))), focus: int(3), ...more });
  return screenOf(panel).toWellFormed();
};
const askCase = () => {
  const asked = chance(0.4) ? pick([[fruit], [fruit, size], [toppings], [size, toppings, fruit]]).map(plainQuestion) : many(question, 1 + int(3));
  const index = int(asked.length), more = pick([{}, {}, {}, { countdown: true }, { text: pick(['', 'typed text', '[paste #1 +24 lines]', 'two\n   │ rows']) }]);
  let screen = step(asked, index, more);
  for (let times = pick([0, 1, 1, 1, 3]); times; times--) screen = edit(screen);
  return [screen, asked, chance(0.9) ? index : int(asked.length + 1)];
};
const askInputs = many(askCase, count * 6);
const viewOf = (view) => (view && (view.textMode ? { typed: view.typed, lines: view.lines } : { marks: [...view.marks].sort((a, b) => a - b) }));

const TOOLS = ['bash', 'Bash', 'write_file', 'mcp__made_up_tool', '--', '', ' ', 'éclair', 'ßtool', 'ŉ', '1x', '\ud83d', '😀x', 'ǆ', 'a-_-b', '\u00a0web-search\ufeff', '𐐨x'];
const COMMANDS = ['ls -la', LONG_COMMAND, 'rm -rf build', `x${'y'.repeat(22)}`, 'y'.repeat(24), 'y'.repeat(25), `${'y'.repeat(23)}😀z`, `${'😀'.repeat(12)}x`, 'a\u0007b', 'a\u0085 b', '', ' ', '\u0001', '\ud83d x', 'echo "$HOME" | grep (a|b)* [x]{2} ^.\\ /-', 'é\u0301'];
const FILES = ['/work/demo/a.txt', '/work/demo/some/long/folder/name/a-very-long-file-name.txt', '/work/a · b.txt', '/work/a·b.txt', '😀'.repeat(13)];
const split = (text, width) => (text.match(new RegExp(`[^]{1,${width}}`, 'g')) || ['']).slice(0, 6);
const approvalCase = () => {
  const isFile = chance(0.35), tool = pick(TOOLS), text = pick(isFile ? FILES : COMMANDS), other = chance(0.8) ? text : pick(isFile ? FILES : COMMANDS);
  const shownTool = kitty.mcodeToolLabel(chance(0.9) ? tool : pick(TOOLS));
  const header = pick([`${other} · 1 line · Proposed`, `${other} · 1 line · Proposed`, `${other.slice(0, 10 + int(30))}…`, other]);
  const cut = chance(0.3);
  const rowsOf = split(other, pick([30, 60])).map((line, at) => (at ? line : `${pick(['$', '$', '›'])} ${line}`));
  const command = cut ? rowsOf.slice(0, 1).map((line) => line.slice(0, 20 + int(40))) : rowsOf;
  const listRows = pick([undefined, undefined, undefined, NO_ALWAYS_ROWS, ['› 1 Allow conversation', '  2 Always allow matching', '  3 Deny and guide'], ['› 1 Allow', '  2 Deny']]);
  const panel = isFile ? filePanel(header).replace('Write file', shownTool) : approvalPanel(shownTool, listRows, { command, after: cut || chance(0.1) ? pick([CUT_AFTER, ['6/9 · Ctrl+E'], ['  6-9 of 12 · PgUp/PgDn']]) : [] });
  return [chance(0.05) ? saveRulePanel(shownTool) : panel, tool, chance(0.95) ? { label: isFile ? 'File' : 'Command', text } : null];
};
const wholeScreens = WHOLE_CASES.flatMap(([, card]) => WHOLE_CASES.map(([, , dialog]) => [screenOf(dialog), card.display[0].text, { label: card.display[1].label, text: card.display[1].text }]));
const approvalInputs = [...wholeScreens, ...many(approvalCase, count * 3).map(([panel, ...rest]) => [screenOf(panel).toWellFormed(), ...rest]),
  ...many(approvalCase, count * 5).map(([panel, ...rest]) => [edit(screenOf(panel).toWellFormed()), ...rest]), ...many(approvalCase, count).map(([panel, ...rest]) => [edit(edit(edit(screenOf(panel).toWellFormed()))), ...rest])];
const saveInputs = many(() => { const tool = pick(TOOLS); const screen = screenOf(saveRulePanel(kitty.mcodeToolLabel(chance(0.9) ? tool : pick(TOOLS)))).toWellFormed(); return [chance(0.3) ? screen : edit(screen), tool]; }, count * 2);

// The made-up mcode of `test/mcode-kitty.test.mjs`.
function mcodeForm(asked) {
  let index = 0, marks = new Set(), text = null;
  const next = () => { index += 1; marks = new Set(); text = null; };
  return {
    screen: () => screenOf(index < asked.length ? askPanel(asked, index, { marks, text }) : frame('Ask', '…', ['Sending answers…'], '')),
    key(args, input) {
      const [action, value] = [args[3], args.at(-1)], asks = asked[index];
      if (!asks) return;
      if (action === 'send-key' && value === 'enter') { if (text !== null ? text.trim() : asks.multiSelect && marks.size) next(); return; }
      if (text !== null) { if (args.includes('--stdin')) text += input.length > 100 && chance(0.7) ? `[paste #1 ${input.length - (chance(0.7) ? 0 : 7)} chars]` : input; return; }
      if (value === 'o') { text = ''; return; }
      const digit = Number(value);
      if (asks.multiSelect) { if (!marks.delete(digit)) marks.add(digit); return; }
      if (digit <= asks.options.length) next(); else if (digit === asks.options.length + 1) text = '';
    },
  };
}
const mcodeAnswers = [];
for (const [asked, items] of many(dialogue, count * 5)) {
  const requestAtMs = pick([1000, 1000, 1000, 1001, 999]);
  const [screens, result] = await replay(mcodeForm(asked), (tools) => kitty.answerMcodeInKitty({ dataDir: at('mcode'), id: MVS, questions: asked, items, requestAtMs, ...tools }));
  mcodeAnswers.push([asked, items, requestAtMs, screens, result]);
}
const mcodeApprovals = [];
for (const [panel, tool, item] of [...many(approvalCase, count * 4)]) {
  const label = kitty.mcodeToolLabel(tool);
  const list = [panel, ...pick([[saveRulePanel(label), null], [saveRulePanel(label), saveRulePanel(label)], [null], [panel], [frame('◌ Applying permission…', label, ['Saving…'], '')], [frame('× Deny action', label, ['Deny?'], 'Enter deny')],
    [saveRulePanel('Another')], [approvalPanel('Another')], [askPanel([fruit], 0)]])].map(screenOf);
  let at_ = 0;
  const app = { screen: () => list[Math.min(at_, list.length - 1)], key: () => { at_ += 1; } };
  const approval = { title: 'Allow?', display: [...(chance(0.97) ? [{ label: 'Tool', text: tool }] : []), ...(item ? [item] : [])] };
  const decision = pick(['allow', 'allow', 'deny', 'allow_always']), requestAtMs = pick([1000, 1000, 1000, 999]);
  const [screens, result] = await replay(app, (tools) => kitty.approveMcodeInKitty({ dataDir: at('mcode'), id: MVS, approval, decision, requestAtMs, ...tools }));
  mcodeApprovals.push([approval, decision, requestAtMs, screens, result]);
}

// Other texts in languages with their own lower case. V8 also looks at the form of a text in memory, so each language gets the texts as JSON in its own process, as in ASB.
// az_IR has no order of its own in the collator of the port, and ICU reads a code of three letters, a script, and capitals too. It does not know the last three as Turkish or Azerbaijani.
const LANGUAGES = ['tr_TR', 'az_AZ', 'lt_LT', 'es_MX', 'C', 'az_IR', 'az_Cyrl_AZ', 'aze_AZ', 'tur_TR', 'lit_LT', 'TR-tr', 'tr', 'tr_TR@x', 'azj_AZ', 'turkish', 'en_TR'];
const inLanguage = (language, input, code) => JSON.parse(execFileSync(process.execPath, ['--input-type=module', '-e', `import fs from 'node:fs';
  const { mcodeAnswerFits } = await import(${JSON.stringify(pathToFileURL(path.resolve(baseline, 'src/mcode-kitty.mjs')))}); const input = JSON.parse(fs.readFileSync(0, 'utf8'));
  process.stdout.write(JSON.stringify((${code})(input)));`], { input: JSON.stringify(input), env: { ...process.env, LC_ALL: `${language}${language === 'C' ? '' : '.UTF-8'}` }, maxBuffer: 2 ** 26 }));
const lower = { tr: (value) => value.toLocaleLowerCase('tr'), lt: (value) => value.toLocaleLowerCase('lt'), none: (value) => value, root: (value) => value.toLowerCase() };
const oneChoice = (label, other, multiSelect) => [[{ question: 'x', options: [{ label }], multiSelect }], [{ selected: [], other }]];
const languageWords = ['INDIGO COLOR', 'INDIGO COLORS', 'INDIGO COLOR ONE', 'Indigo color one', 'PINK', 'ŞEKER', 'INDIGO COLOR ONEŞ', 'İSTANBUL İLİ BİR', 'I\u0307stanbul ş', 'I\u0323\u0307x', 'I\u0323x\u0307', 'I\u0307\u0307', 'II\u0307', 'I\u0001\u0307', 'I\u034f\u0307', 'I\u0344x',
  'Į\u0300x', 'I\u0300x', 'J\u0301', 'J\u0323\u0301', 'I\u0328\u0300', 'ŠI\u0301', 'Ìš', 'Íš', 'Ĩ', 'Ĩš', 'ÌÍ', 'I\u0345\u0301', 'I\u0334\u0301', 'I\u05b0\u0301', 'Į', 'IΣ ΑΣ', 'İ\u0307'];
const seedBefore = seed;
const languageWord = () => (chance(0.3) ? pick(languageWords) : words(['I', 'I', 'İ', 'ı', 'i', 'J', 'Į', 'Ì', 'Ĩ', '\u0307', '\u0307', '\u0300', '\u0323', '\u0328', 'x', 'š', ' ', 'NDIGO COLOR'], 7));
const languageChoices = [...languageWords.flatMap((word) => Object.values(lower).flatMap((change) => [[word, change(word), false], [word, `${change(word)}，`, true]])),
  ...['INDIGO COLOR ONE', 'INDIGO COLORS', 'INDIGO COLOR'].flatMap((word) => [[word, `${word},`, true], [word, `${word},ŞEKER`, true], [word, `${word}\u2003`, false], [word, `${word} `, false], [`${word}\u2003`, word, false], [` ${word}`, word, false],
    [` ${word}`, `${word} `, false], [word, word, false]]),
  ...many(() => { const word = languageWord(); return [pick(['', '', ' ']) + word, pick(['', '', ' ']) + pick(Object.values(lower))(chance(0.9) ? word : languageWord()) + pick(['', ',', '，', ' ', '\u2003']), chance(0.5)]; }, count * 12)];
// The later tables keep their cases.
seed = seedBefore;
const languagePairs = [['ŞƏKİL', 'şəkil'], ['İstanbul', 'istanbul'], ['QIRMIZI ŞAR', 'qırmızı şar'], ['ISTANBUL Ş', 'istanbul ş'], ['ISTANBUL Ş', 'ıstanbul ş'], ['ÌŞ', 'i\u0307\u0300ş'], ['ÌŞ', 'ìş']];
const languageInputs = [...languagePairs.flatMap((pair) => [oneChoice(...pair, false), oneChoice(...pair, true)]), [[{ question: 'x', options: ['INDIGO COLOR ONE', 'ŞEKER'].map((label) => ({ label })), multiSelect: true }], [{ selected: [], other: 'INDIGO COLOR ONE,ŞEKER' }]], ...languageChoices.map((choice) => oneChoice(...choice))];
const languageFits = Object.fromEntries(LANGUAGES.map((language) => [language, inLanguage(language, languageInputs, '(inputs) => inputs.map((input) => mcodeAnswerFits(...input))')]));
// The classes of all marks, as the Lithuanian rule reads them: 230 (above), 1 (another class than 0), or 0.
const markClasses = inLanguage('lt_LT', null, `() => { const ranges = []; const keeps = (text) => text.toLocaleLowerCase().startsWith('i\u0307');
  for (let code = 0x80; code < 0x110000; code += 1) { const mark = String.fromCodePoint(code); if (!/\\p{M}/u.test(mark)) continue;
    const kind = keeps('I' + mark + 'x') ? 230 : keeps('I' + mark + '\u0300x') ? 1 : 0, last = ranges.at(-1); if (last?.[1] === code - 1 && last[2] === kind) last[1] = code; else ranges.push([code, code, kind]); } return ranges; }`);

// The input of the Windows console helper, as text: the order of the keys counts too.
const RECORD = { agyPid: 4100, agyStartTicks: '134085888000000001' };
const text = (value) => JSON.stringify(value);
const marksOf = (asked) => asked.options.map((_, at) => at + 1).filter(() => chance(0.4));
const expectInputs = many(() => { const asked = many(question, 1 + int(3)); const index = int(asked.length); return [asked, index, marksOf(asked[index])]; });
const MESSAGES = ['hi', 'a\tb', 'a\nb', 'a\rb', 'cake 🎂', '   ', '', 'ñandú – 日本', `${'word '.repeat(30)}end.`, '\ud83d', '\t', 'a\u2028b', '\ufeff', '(1+1)? [x] {2} ^$ \\ | /-', 'x'.repeat(39), 'x'.repeat(40), 'x'.repeat(41), `${'😀'.repeat(41)}`,
  ...many(() => words(['a', ' ', '\t', '$', '(', '😀', '\u0085', '\ufeff', '\ud83d', 'é', '\u00a0', '\\'], 60))];
const itemOf = () => (chance(0.9) ? pick([...COMMANDS.map((value) => ({ label: 'Command', text: value })), ...FILES.map((value) => ({ label: 'File', text: value }))]) : null);
const decisionInputs = many(() => [pick(TOOLS), itemOf(), pick(['allow', 'deny'])], count * 2);
const answerInputs = many(dialogue, count * 3);

const HELPER = { ok: true, reason: '', typed: true, complete: true, after: 'gone' };
const outcomes = ['', ' ', 'not json', '{"ok":true}', 'null', '[]', '5', text(HELPER), `${text(HELPER)}\r\n`, `noise\r\n${text(HELPER)}\r\n\r\n`, `${text(HELPER)}\nnoise`, `\ufeff${text(HELPER)}`, `x\r${text(HELPER)}`, `x\u2028${text(HELPER)}`,
  ...Object.entries({ ok: [false, 1, null], reason: ['no-match', null, 5], typed: [false, 'x', null], complete: [false, 0, null], after: [null, 'same', 'changed', 'other', true] }).flatMap(([key, values]) => [
    ...values.map((value) => text({ ...HELPER, [key]: value })), text({ ...HELPER, [key]: undefined })]), text({ ...HELPER, more: 1 })];
const helperOutcome = (stdout) => win.runConsoleHelper({}, { findExecutable: async () => '', spawn: () => {
  const child = Object.assign(new EventEmitter(), { stdin: new PassThrough(), stdout: new PassThrough(), kill() {} });
  setImmediate(() => { child.stdout.emit('data', stdout); child.emit('close', 0); });
  return child;
} }).then(({ ok, reason, typed, complete, after }) => ({ ok, reason, typed, complete, after }));

// The rows, without the keys that have the default of the Rust struct.
const FIELDS = { id: '', externalId: '', provider: '', providerLabel: '', source: '', surface: '', title: '', cwd: '', projectName: '', model: '', archived: false, createdAtMs: 0, updatedAtMs: 0, transcriptActivityAtMs: 0,
  canOpen: false, lifecycleRunning: null, agentStartedAtMs: 0, agentActivityAtMs: null, latestLifecycleKind: '', latestLifecycleAtMs: 0, latestTaskEndedAtMs: 0, userQuestionBlocking: false, latestBlockingQuestionAtMs: 0,
  awaitingUserInput: false, latestUserQuestionAtMs: 0, questionUnavailable: null, live: false, canFocus: false, cliNoTranscript: false, cliProcessCheckAtMs: 0, backgroundCommands: 0, backgroundAgents: 0, embeddedSubagentCount: 0,
  embeddedSubagentUpdatedAtMs: 0, isSubagent: false, parentThreadId: '', agentNickname: '', agyStatus: null, mcodeStatus: null };
const threadOf = (thread) => {
  const unknown = Object.keys(thread).filter((key) => !(key in FIELDS));
  if (unknown.length) throw new Error(`A new row key: ${unknown}`);
  const [transcriptPath, historyFile] = [thread[agy.AGY_TRANSCRIPT_PATH], thread[data.MCODE_HISTORY_FILE]];
  return { ...Object.fromEntries(Object.entries(thread).filter(([key, value]) => value != null && value !== FIELDS[key])), ...(transcriptPath ? { transcriptPath } : {}),
    ...(historyFile ? { historyFile: historyFile.replace(place, '') } : {}) };
};
const NOW = Date.parse('2026-12-17T12:00:00Z'), MINUTE = 60_000;
const agyRowInputs = many(() => {
  const stateAtMs = NOW - pick([0, 1, 20_000, 10 * MINUTE - 1, 10 * MINUTE, 10 * MINUTE + 1, 9 * MINUTE + 45_000]);
  const { kittyWindowId: _w, kittyPid: _p, kittyListenOn: _l, ...record } = { ...goodRecord(), stateAtMs, createdAtMs: NOW - 5 * MINUTE, workspace: pick(['/work/demo', '/', '', '/a b']) };
  const question = record.state === 'question', running = question || record.state === 'working';
  return [record, { live: chance(0.8), transcriptAtMs: pick([0, stateAtMs - 5, stateAtMs + 5, NOW]), nowMs: NOW + pick([0, 1, 29_999, 30_000]), canFocus: chance(0.5), title: pick(['', '', 'A title']),
    interrupted: running && chance(0.3), formShown: question ? pick([true, false, null]) : null, screenCheckAtMs: chance(0.5) ? NOW + pick([1, 15_000, 45_000]) : null }];
}, count * 4);
const agyRow = (record, { formShown, screenCheckAtMs, ...state }) => threadOf(agy.agyThread(record, { ...state, homeDir: HOME, ...(formShown === null ? {} : { formShown }), ...(screenCheckAtMs === null ? {} : { screenCheckAtMs }) }));

const storeDir = at('store');
fs.mkdirSync(path.join(storeDir, 'v2', 'sqlite'), { recursive: true });
fs.writeFileSync(path.join(storeDir, 'v2', 'sqlite', 'runtime-state.sqlite'), '');
const recordsDir = at('windows');
fs.mkdirSync(recordsDir, { recursive: true });
const sessionIds = [1, 2, 3, 4].map((n) => `mvs_${String(n).padStart(32, '0')}`);
fs.writeFileSync(path.join(recordsDir, `${sessionIds[0]}.wt.json`), JSON.stringify({ agyPid: 400, agyStartTicks: '4377321', wtWindow: 'asb-mcode-00000000' }));
const OWNERS = ['4242:instance.uuid', '4343:instance.uuid', '0:x', '04242:', '4242', 'x:1', '-4242:x', '4242 :x', '99999999999999999999:x', '４:x', ':x'];
const maybeOdd = (value, odd) => (chance(0.85) ? value : pick(odd));
const storeCase = () => {
  const session = (session_id, index) => ({ session_id: maybeOdd(session_id, ['bad-id', session_id.toUpperCase(), null]), workspace_dir: maybeOdd('/work/demo', ['', '/', null, 5, 'C:\\work\\x']),
    title: maybeOdd(`  Session ${index} `, ['', null, 7, '\u0000', 'x'.repeat(400), '<b>x</b>\n\ny']), status: pick(['started', 'started', 'idle', 'error', 'aborted', 'interrupted', 'paused', '', null]), archived: maybeOdd(0, [1, 1, '1', null, 2]),
    created_at_ms: maybeOdd(NOW - 9 * MINUTE, [null, 'x', '', '12', 0]), updated_at_ms: maybeOdd(NOW - index * 1000, ['x', '1700000000000', null, 1.5]),
    extra_data_json: maybeOdd('{"effectiveModel":"moonshot/synthetic"}', ['', null, '{}', '{bad', 'null', '[]', '{"effectiveModel":5}', '{"effectiveModel":"\\u00e9"}', '"text"']),
    history_relative_dir: maybeOdd(`2026/12/17/session-${index}`, ['../x', 'a/../b', 'a\\..\\b', '/x', 'C:/x', 'C:x', '\\x', '', null, 'a\u0000', './a//b/', '..', '...', 5]) });
  const owner = (kind) => maybeOdd(`${kind}:${pick(OWNERS)}`, ['other:4242:x', null, 5, `x${kind}:4242:x`]);
  const some = (make) => many(make, int(4));
  const time = () => maybeOdd(NOW - int(9000), [null, 'x', 0, '5', '2026-12-17T00:00:00Z', NOW + 5000]);
  return { platform: pick(['linux', 'linux', 'win32', 'darwin']), wt: chance(0.8), sessions: sessionIds.slice(0, 1 + int(4)).map(session), locks: some(() => ({ session_id: pick(sessionIds), owner_id: owner('turn-lease'), acquired_at_ms: time() })),
    questions: some(() => ({ session_id: pick(sessionIds), created_at: time() })), tasks: some(() => ({ owner_session_id: pick(sessionIds), kind: pick(['bash', 'subagent']), owner_id: owner('background-task') })),
    children: some(() => ({ root_id: pick(sessionIds), count: 1 + int(5), updated_at_ms: time() })), failTasks: chance(0.1),
    records: some(() => ({ conversationId: pick(sessionIds), workspace: '/work/demo', state: 'done', stateAtMs: NOW - int(4), createdAtMs: 900, agyPid: pick([400, 400, 500, 600]), agyStartTicks: pick(['4377321', '4377321', '88', '9']),
      kittyWindowId: '7', kittyPid: '300', kittyListenOn: 'unix:@kitty-300' })), open: sessionIds.filter(() => chance(0.2)) };
};
const storeRows = async (input) => (await data.loadMcodeDashboard({ dataDir: storeDir, nowMs: NOW, platform: input.platform, recordsDir, procDir: proc, processStart: startOf, hookRecords: () => input.records, isAlive: (pid) => pid === 4242 || pid === 0,
  liveSessions: () => new Set(input.open), findExecutable: async () => (input.wt ? 'C:\\wt.exe' : ''), query: async (_file, sql) => {
    if (sql.includes('select session_id, workspace_dir')) return input.sessions;
    if (sql.includes('local_runtime_session_locks')) return input.locks;
    if (sql.includes('questionnaire_requests')) return input.questions;
    if (sql.includes('local_runtime_background_tasks')) { if (input.failTasks) throw new Error('no such table'); return input.tasks; }
    return input.children;
  } })).threads.map(threadOf);

// The resume of a session. The environment of this process is the one of the made-up ASB.
for (const name of Object.keys(process.env)) delete process.env[name];
Object.assign(process.env, { PATH: '/bin', CLAUDE_CONFIG_DIR: '/old' });
const PROFILES = ['', 'work', 'work.2', 'a..b', 'x.', '.x', '-x', '_x', 'nul', 'NUL.x', 'nulx', 'com1', 'com0', 'COM9.txt', 'lpt5', 'con', 'aux.a.b', "o'neil", 'a b', 'é', 'a'.repeat(64), 'a'.repeat(65), 'work\n'];
const resumeCase = () => {
  const platform = pick(['linux', 'linux', 'win32', 'win32', 'darwin']), windows = platform === 'win32';
  const provider = pick(['claude-desktop-code', 'codex', 'antigravity', 'pi', 'pi', 'mcode', 'mcode', 'opencode']);
  const id = provider === 'mcode' ? maybeOdd(MVS, ['mvs_bad', MVS.toUpperCase(), UUID]) : maybeOdd(UUID, ['--yolo', UUID.toUpperCase(), '', `${UUID}\n`, MVS]);
  const file = maybeOdd(windows ? "C:\\Users\\o'neil\\1.jsonl" : "/home/o'neil/1.jsonl", ['relative.jsonl', '/a/b.json', '\\\\x\\y.jsonl', null, '/a.jsonl\n', '']);
  const base = windows ? 'C:\\Users\\o' : '/home/u';
  const dataDir = provider === 'mcode' ? `${base}${windows ? '\\' : '/'}.minimax${chance(0.2) ? '' : `-${pick(PROFILES)}`}${chance(0.1) ? '/' : ''}` : pick(['/home/u/.claude', '/home/u/.claude/', '/home/u/x/../.claude', '/home/u/.claude-proxy', '', '/profile']);
  return [{ provider, externalId: id, cwd: maybeOdd(windows ? 'C:\\work;x' : '/some folder', ['relative', '', '/gone', '\\x', 'C:x']), title: pick(['Fix it', '', 'x'.repeat(80), '😀'.repeat(60), 'x; new-tab cmd', '\ufeff']) }, file, dataDir, platform,
    pick([[], [], [], ['kitty'], ['wt'], ['pwsh'], ['mcode', 'pi', 'codex', 'claude', 'agy']])];
};
fs.mkdirSync(at('empty'));
const resumeResult = async ({ ...row }, file, dataDir, platform, missing) => {
  if (file !== null) Object.defineProperty(row, PI_SESSION_FILE, { value: file });
  let started = null;
  const reply = await resume.resumeSession(row, dataDir, { platform, homeDir: HOME, procDir: at('empty'), uid: process.getuid(),
    stat: async (name) => ({ isFile: () => name !== '/gone', isDirectory: () => name !== '/gone' }), findExecutable: async (name) => (missing.includes(name) ? null : `/bin/o'neil/${name}`),
    spawn: (program, args, { env }) => {
      started = { program, args: args.map((arg) => arg.toWellFormed()), env: { ...env } };
      const child = Object.assign(new EventEmitter(), { unref() {} });
      queueMicrotask(() => child.emit('spawn'));
      return child;
    } });
  return { ...reply, started };
};
const argvInputs = many(() => {
  const name = pick(['claude', 'codex', 'pi', 'mcode', 'agy']), id = name === 'pi' ? '/s/1_X.jsonl' : pick([UUID, MVS]);
  const program = pick([name, `/usr/bin/${name}`, `/bin/${name}/`, `${name}x`, `x${name}`, '/lib/@x/pi-coding-agent/cli.js', 'node', `a/${name}`, '']);
  return [name, id, [...(chance(0.4) ? ['node'] : []), program, '--session', pick([id, id, id.toUpperCase(), `${id}x`, OTHER_UUID]), ...(chance(0.7) ? [''] : [])]];
}, count * 2);
fs.mkdirSync(at('argv', '101'), { recursive: true });
const isLive = (name, id, argv) => { fs.writeFileSync(at('argv', '101', 'cmdline'), argv.join('\0')); return resume.liveSessionProcess(name, id, { procDir: at('argv'), uid: process.getuid() }); };

// The mcode process walk: `[pid, stat fields, argv, environment]`.
const walkCase = () => {
  const levels = 1 + int(12), chain = Array.from({ length: levels }, (_, at) => 600 + at);
  const environment = () => words(['KITTY_WINDOW_ID=7', 'KITTY_WINDOW_ID=12345678901', 'KITTY_WINDOW_ID=', 'KITTY_PID=300', 'KITTY_PID=3x', 'KITTY_LISTEN_ON=unix:@kitty-300', 'KITTY_LISTEN_ON=unix:/a=b', 'KITTY_LISTEN_ON=tcp:x', `KITTY_LISTEN_ON=unix:/${'a'.repeat(295)}`,
    'HOME=/x', 'novalue', '=x'], 7, '\0');
  return [chain.map((pid, at) => {
    const parent = at + 1 < levels ? pid + 1 : pick([1, 0, 900, 'x', '']);
    const isApp = chance(0.15) || at === levels - 1;
    return { pid, stat: maybeOdd(`${pid} (a) b) S ${parent} ${Array(17).fill('0').join(' ')} ${pid}00 0 0\n`, [`${pid} (x) S ${parent}\n`, 'bad', `${pid} (x) S ${parent} ${Array(17).fill('0').join(' ')} 5x 0\n`]),
      cmdline: (isApp ? pick(['/usr/bin/mcode\0', 'node\0/opt/minimax-code\0--session', '/x/.minimax-code/node', 'node\0mcode/']) : pick(['sh\0-c\0mcodes', 'node\0mcode.js', ''])), environ: chance(0.9) ? environment() : null };
  })];
};
const walk = (list) => live.mcodeProcess(600, async (pid, name) => {
  const value = list.find((item) => item.pid === pid)?.[name];
  if (typeof value !== 'string') throw new Error('ENOENT');
  return value;
});
let script = '';
const run = (stdout) => async (program, args) => { script = Buffer.from(args.at(-1), 'base64').toString('utf16le'); return { stdout }; };
const sessionOutputs = ['', `${MVS}\r\n`, `${MVS.toUpperCase()}\n${OTHER_MVS}`, `${MVS}\r\r\n`, ` ${MVS}\n`, 'mvs_short\r\nmade-up', `${MVS}\r${OTHER_MVS}`, `${MVS}\n${MVS}\n`, ...many(() => editText(`${MVS}\r\n${OTHER_MVS}\r\n`))];
await live.mcodeWindowsSessions(run(''));
const sessionScript = script;
await live.mcodeWindowsProcess(5200, run(''));
const processScript = script;

fs.mkdirSync(at('bin'));
fs.writeFileSync(at('bin', 'kitty'), '', { mode: 0o755 });
const confLines = ['allow_remote_control yes', 'allow_remote_control socket-only', 'allow_remote_control socket', 'allow_remote_control password', 'allow_remote_control', ' allow_remote_control\tyes extra', '#allow_remote_control yes', 'listen_on unix:/tmp/kitty',
  'listen_on tcp:localhost:1', 'listen_on', 'listen_on\u0085unix:x', '\ufefflisten_on\u00a0unix:x', 'listen_on unix:x\r', '', 'font_size 12'];
const confs = [null, '', 'allow_remote_control yes\nlisten_on unix:/x', ...many(() => Array.from({ length: 1 + int(5) }, () => pick(confLines)).join('\n'), count * 2)];
const doctor = async (conf) => {
  const lines = [], advice = [];
  await agy.agyKittyDoctor((...line) => lines.push(line), advice, { env: { PATH: at('bin'), HOME }, read: async (file) => { if (conf === null || file !== `${HOME}/.config/kitty/kitty.conf`) throw new Error('none'); return conf; } });
  return { status: lines[0][2], text: lines[0][3], advice };
};
const dataDirs = [{}, { MINIMAX_PROFILE: 'default' }, { MINIMAX_PROFILE: ' work ' }, { MINIMAX_PROFILE: ' ' }, { MINIMAX_DATA_DIR: ' ', MAVIS_DATA_DIR: '~' }, { MAVIS_DATA_DIR: ' ~/legacy ' }, { MINIMAX_DATA_DIR: '/a/../b/', MAVIS_DATA_DIR: '/x' }, { MINIMAX_PROFILE: '../x' },
  { MINIMAX_DATA_DIR: '\ufeff/a\u0085' }];
const agyTexts = ['', '/help', '!ls', '?', ' \n/x', 'x /y', 'a\r\nb\rc\r\r\nd', 'a\u001b[201~b', '\u0000', '\u0085', '\u009f/x', '\t/x', '\ufeff/x', '\u0085/x', ...[5999, 6000, 6001].flatMap((size) => ['x'.repeat(size), '😀'.repeat(size)]), ...[58, 59, 60].map((lines) => `x${'\n'.repeat(lines)}`),
  ...many(() => words(['/', '!', '?', ' ', '\n', '\r', '\t', '\u001b', '\u007f', '\u00a0', 'a', '😀'], 8))];
// A long text goes into the table as its parts.
const textParts = (value) => { const [first] = value; return value.length > 100 && value === first.repeat([...value].length) ? [first, [...value].length] : [value, 1]; };

const tables = {
  agyPaths: rows(pathInputs, (value, id) => [agy.agyAbsolutePath(value), agy.agyTranscriptPath(value, HOME), agy.agyChatTranscriptPath(value, id ?? undefined, HOME)]),
  agyTitles: rows(single(titleTexts), (value) => [agy.validAgyTitle(value), agy.validAgyAgentName(value)]),
  agyParents: rows(single(parentTexts), (value) => agy.agyParentId(value, UUID)),
  agyRecords: rows(single(recordCases), (record) => agy.validAgyRecord(record, UUID, HOME)),
  agyInterrupts: rows(single(interruptScreens), agy.agyScreenInterrupted),
  agyDialogs: rows(dialogInputs, (screen, approval) => [agy.matchAgyApprovalScreen(screen, approval), agy.matchAgyApprovalScreen(screen, approval, true)]),
  agyAnswers, agyApprovals,
  agyTexts: rows(agyTexts.map(textParts), (part, times) => { const value = part.repeat(times); return [agyMailbox.safeAgyText(value), ...[false, true].map((phone) => textParts(agyMailbox.typedAgyText(value, phone) || '-'))]; }),
  agyRows: rows(agyRowInputs, agyRow),
  kittyDoctors: await rowsLater(single(confs), doctor),
  askViews: rows(askInputs, (screen, asked, index) => viewOf(kitty.mcodeAskView(screen, asked, index))),
  approvalViews: rows(approvalInputs, (screen, tool, item) => kitty.mcodeApprovalView(screen, tool, item)?.always),
  saveRuleViews: rows(saveInputs, kitty.mcodeSaveRuleView),
  toolLabels: rows(single(TOOLS), kitty.mcodeToolLabel),
  answerFits: rows([...many(dialogue, count * 3), ...OTHERS.flatMap((other) => [false, true].map((multiSelect) => [[{ question: 'x', options: ['Kiwi', 'Plum', 'Salt', '😀 cake', 'İstanbul', 'ΑΣ', 'ß'].map((label) => ({ label })), multiSelect }], [{ selected: [], other }]]))],
    kitty.mcodeAnswerFits),
  languageFits: languageInputs.map((input, at) => [...input, Object.fromEntries(LANGUAGES.map((language) => [language, languageFits[language][at]]))]),
  markClasses,
  mcodeAnswers, mcodeApprovals,
  askExpects: rows(expectInputs, (asked, index, marks) => text(win.mcodeAskExpect(asked, index, new Set(marks)))),
  messageInputs: rows(single(MESSAGES), (message) => [win.mcodeConsoleText(message), text(win.mcodeMessageInput(RECORD, message))]),
  answerInputs: rows(answerInputs, (asked, items) => { const input = win.mcodeAnswerInput(RECORD, asked, items); return input && text(input); }),
  approvalInputs: rows(decisionInputs, (tool, item, decision) => text(win.mcodeApprovalInput(RECORD, tool, item ?? undefined, decision))),
  helperOutcomes: await rowsLater(single(outcomes), helperOutcome),
  mcodeRows: await rowsLater(single(many(storeCase, count * 6)), storeRows),
  mcodeDataDirs: rows(single(dataDirs), (env) => live.mcodeDataDir({ env, homeDir: HOME })),
  mcodeBridgeIds: rows(single([MVS, OTHER_MVS, ...sessionIds]), live.mcodeBridgeId),
  mcodeProcesses: await rowsLater(many(walkCase, count * 3), walk),
  windowsSessions: await rowsLater(single(sessionOutputs), async (stdout) => [...await live.mcodeWindowsSessions(run(stdout))].sort()),
  windowsScripts: ['sessions', 'process', 'x', 'y', 'z'].map((name) => [name, { sessions: sessionScript, process: processScript }[name] ?? null]),
  resumes: await rowsLater(many(resumeCase, count * 8), resumeResult),
  liveArgv: await rowsLater(argvInputs, isLive),
};
process.stdout.write(`{${Object.entries(tables).map(([name, list]) => `\n${JSON.stringify(name)}: [\n${list.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',')}\n}\n`);
