import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { answerMcodeInKitty, approveMcodeInKitty, MCODE_UNKNOWN, mcodeApprovalView, mcodeAskView } from '../src/mcode-kitty.mjs';

// Made-up sessions, processes, and screens only. The screens copy the mcode 0.8.9 frames (launcher `Ge`, `$n`, `Ee`, `renderSingleOptions`).
const ID = `mvs_${'c'.repeat(32)}`;
const startOf = async (pid) => ({ 400: '4377321' })[pid] ?? null;
const W = 72;
const row = (text) => `   │ ${text.padEnd(W - 4)} │`;
const frame = (title, meta, body, footer) => [`   ╭─ ${title} ${'─'.repeat(W - title.length - meta.length - 10)} ${meta} ─╮`, ...body.map(row),
  `   ├${'─'.repeat(W - 2)}┤`, row(footer), `   ╰${'─'.repeat(W - 2)}╯`].join('\n');
const PROMPT = ['   ───────────────────────────────────────────────', ' ›  Ask Mcode to do anything', '   ───────────────────────────────────────────────'].join('\n');
const screenOf = (panel) => ['case output', ...(panel ? [panel] : []), PROMPT].join('\n');

const fruit = { question: 'Synthetic: which fruit?', header: 'Fruit', options: [{ label: 'Kiwi', description: 'Green' }, { label: 'Plum' }], multiSelect: false };
const size = { question: 'Synthetic: which size?', options: [{ label: 'Small' }, { label: 'Large' }, { label: 'Huge' }], multiSelect: false };
const toppings = { question: 'Synthetic: which toppings?', options: [{ label: 'Salt' }, { label: 'Pepper' }, { label: 'Lime' }], multiSelect: true };

// The Ask panel of step `index` (a single or multiple choice list, or the text field of Other).
function askPanel(questions, index, { answered = index, marks = new Set(), text = null, countdown = false, focus = 0 } = {}) {
  const question = questions[index];
  const meta = questions.length === 1 ? '1 of 1' : `${answered}/${questions.length} answered`;
  const intro = [...(questions.length > 1 ? [questions.map((item, at) => ` ${at === index ? '●' : '○'} ${item.header || `Question ${at + 1}`}`).join('')] : [])
    , ...(questions.length === 1 && question.header ? [question.header] : []), question.question,
    ...(countdown ? ['◷ Auto-continue in 0:42 with the recommended option'] : []), ''];
  const enter = questions.slice(index + 1).length ? 'next' : 'send';
  if (text !== null) return frame('Ask', meta, [...intro, `› ${text}`], `Type your answer · Enter ${enter} · Esc back`);
  const n = question.options.length;
  if (question.multiSelect) {
    return frame('Ask', meta, [...intro, ...question.options.map((option, at) => `${at === focus ? '→' : ' '} ${marks.has(at + 1) ? '●' : '○'} ${at + 1}  ${option.label}`),
      '    o  Other…'], `↑↓ move · Space toggle · Enter ${enter} · Esc cancel`);
  }
  return frame('Ask', meta, [...intro, ...question.options.map((option, at) => `${at === focus ? '›' : ' '} ${at + 1}  ${option.label}${option.description ? `      ${option.description}` : ''}`),
    `  ${n + 1}  Other…      Type another answer`], `↑↓ move · 1-${n + 1} select · Enter ${enter} · Esc cancel`);
}

// A made-up mcode TUI: it takes the keys of the Ask panel as mcode does, or ignores them (`stuck`).
function fakeAsk(questions, { stuck = false, panel = null } = {}) {
  let index = 0, marks = new Set(), text = null;
  const screen = () => panel ?? screenOf(index < questions.length ? askPanel(questions, index, { marks, text }) : frame('Ask', '…', ['Sending answers…'], ''));
  const next = () => { index += 1; marks = new Set(); text = null; };
  return { screen, key(args, input) {
    if (stuck || panel) return;
    const question = questions[index];
    const [action, value] = [args[3], args.at(-1)];
    if (action === 'send-key' && value === 'enter') { if (text !== null && text.trim()) next(); else if (question.multiSelect && marks.size) next(); return; }
    if (text !== null) { if (args.includes('--stdin')) text += input; return; }
    if (value === 'o') { text = ''; return; }
    const digit = Number(value);
    if (question.multiSelect) { if (marks.has(digit)) marks.delete(digit); else marks.add(digit); return; }
    if (digit <= question.options.length) next(); else if (digit === question.options.length + 1) text = '';
  } };
}

async function setup(t, fields = {}) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-kitty-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const dataDir = path.join(home, 'records'), procDir = path.join(home, 'proc');
  for (const [pid, comm, ppid] of [[300, 'kitty', 1], [400, 'node', 300]]) {
    await mkdir(path.join(procDir, String(pid)), { recursive: true });
    await writeFile(path.join(procDir, String(pid), 'stat'), `${pid} (${comm}) S ${ppid} ${Array(17).fill('0').join(' ')} 1 0 0\n`);
  }
  await mkdir(dataDir, { recursive: true });
  const record = { conversationId: ID, workspace: '/work/demo', state: 'done', stateAtMs: 1, createdAtMs: 1, event: 'Stop',
    agyPid: 400, agyStartTicks: '4377321', kittyWindowId: '2', kittyPid: '300', kittyListenOn: 'unix:@kitty-300', ...fields };
  for (const key of Object.keys(record)) if (record[key] === undefined) delete record[key];
  await writeFile(path.join(dataDir, `${ID}.json`), JSON.stringify(record), { mode: 0o600 });
  return { dataDir, procDir, homeDir: home };
}

// Runs one answer against a made-up TUI and keeps every kitty call (with its stdin text).
async function answer(place, questions, items, tui = fakeAsk(questions)) {
  const calls = [];
  const exec = async (args, input) => {
    calls.push(input === undefined ? args : [...args, `<stdin:${input}>`]);
    if (args[3] === 'get-text') return tui.screen();
    tui.key(args, input);
    return '';
  };
  const result = await answerMcodeInKitty({ ...place, id: ID, questions, items, startOf, exec, wait: async () => {} });
  return { result, calls, keys: calls.filter((args) => args[3] !== 'get-text').map((args) => args.slice(3).filter((arg) => !arg.startsWith('--match') && !/^id:/.test(arg))) };
}

test('a single choice types exactly one digit after a screen read, and two steps are each checked before their key', async (t) => {
  const place = await setup(t);
  const one = await answer(place, [fruit], [{ selected: ['Plum'] }]);
  assert.equal(one.result, true);
  assert.deepEqual(one.calls.map((args) => args[3]), ['get-text', 'send-text', 'get-text']);
  assert.deepEqual(one.keys, [['send-text', '--', '2']]);
  const two = await answer(place, [fruit, size], [{ selected: ['Kiwi'] }, { selected: ['Huge'] }]);
  assert.equal(two.result, true);
  assert.deepEqual(two.calls.map((args) => args[3]), ['get-text', 'send-text', 'get-text', 'send-text', 'get-text']);
  assert.deepEqual(two.keys, [['send-text', '--', '1'], ['send-text', '--', '3']]);
  // Step 2 shows another question than expected: its key is never typed.
  const wrong = await answer(place, [fruit, { ...size, question: 'Synthetic: which bowl?' }], [{ selected: ['Kiwi'] }, { selected: ['Huge'] }],
    fakeAsk([fruit, size]));
  assert.equal(wrong.result, MCODE_UNKNOWN);
  assert.deepEqual(wrong.keys, [['send-text', '--', '1']]);
});

test('a multiple choice toggles, checks the marks on screen, then sends Enter', async (t) => {
  const place = await setup(t);
  const run = await answer(place, [toppings], [{ selected: ['Lime', 'Salt'] }]);
  assert.equal(run.result, true);
  assert.deepEqual(run.keys, [['send-text', '--', '1'], ['send-text', '--', '3'], ['send-key', 'enter']]);
  assert.deepEqual(run.calls.map((args) => args[3]), ['get-text', 'send-text', 'get-text', 'send-text', 'get-text', 'send-key', 'get-text']);
  // A toggle that does not show its mark stops before Enter.
  let calls = 0;
  const lost = fakeAsk([toppings]);
  const key = lost.key;
  lost.key = (args, input) => { if (calls++ === 0) key(args, input); };
  const stopped = await answer(place, [toppings], [{ selected: ['Salt', 'Lime'] }], lost);
  assert.equal(stopped.result, false);
  assert.deepEqual(stopped.keys, [['send-text', '--', '1'], ['send-text', '--', '3']]);
});

test('Other types o, the text on stdin, checks it on screen, then Enter; a text that mcode reads as an option is refused', async (t) => {
  const place = await setup(t);
  const run = await answer(place, [fruit], [{ selected: [], other: 'Synthetic dragon fruit, \\e[201~ cut' }]);
  assert.equal(run.result, true);
  assert.deepEqual(run.keys, [['send-text', '--', 'o'], ['send-text', '--bracketed-paste=enable', '--stdin', '<stdin:Synthetic dragon fruit, \\e[201~ cut>'],
    ['send-key', 'enter']]);
  // The text never goes in argv.
  assert.ok(run.calls.every((args) => !args.slice(0, -1).some((arg) => arg.includes('dragon'))));
  for (const other of ['2', 'plum', ' Kiwi ', '', 'x'.repeat(501), 'Line\nbreak']) {
    const refused = await answer(place, [fruit], [{ selected: [], other }]);
    assert.deepEqual([refused.result, refused.calls], [false, []], JSON.stringify(other));
  }
  // A text that does not show in the field is not sent.
  const tui = fakeAsk([fruit]);
  const key = tui.key;
  tui.key = (args, input) => key(args, args.includes('--stdin') ? 'other words' : input);
  const unseen = await answer(place, [fruit], [{ selected: [], other: 'Synthetic dragon fruit' }], tui);
  assert.equal(unseen.result, false);
  assert.ok(!unseen.keys.some((args) => args.includes('enter')));
});

test('another prompt, a gone prompt, a newer request, or a goal countdown on screen types nothing', async (t) => {
  const place = await setup(t);
  const twin = { ...fruit, question: 'Synthetic: which fruit for lunch?' };
  // Same labels and keys, other question text.
  const other = await answer(place, [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit], { panel: screenOf(askPanel([twin], 0)) }));
  assert.deepEqual([other.result, other.keys], [false, []]);
  // No Ask panel: the question is closed.
  const gone = await answer(place, [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit], { panel: screenOf(null) }));
  assert.deepEqual([gone.result, gone.keys], [null, []]);
  // Request B (two steps, the same first question) came after request A.
  const newer = await answer(place, [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit], { panel: screenOf(askPanel([fruit, size], 0)) }));
  assert.deepEqual([newer.result, newer.keys], [false, []]);
  const countdown = await answer(place, [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit], { panel: screenOf(askPanel([fruit], 0, { countdown: true })) }));
  assert.deepEqual([countdown.result, countdown.keys], [false, []]);
  // An extra option row is another prompt.
  const extra = await answer(place, [fruit], [{ selected: ['Plum'] }],
    fakeAsk([fruit], { panel: screenOf(askPanel([{ ...fruit, options: [...fruit.options, { label: 'Fig' }] }], 0)) }));
  assert.deepEqual([extra.result, extra.keys], [false, []]);
});

test('a prompt that stays after the key is an unknown outcome with no second key', async (t) => {
  const place = await setup(t);
  const run = await answer(place, [fruit], [{ selected: ['Kiwi'] }], fakeAsk([fruit], { stuck: true }));
  assert.equal(run.result, MCODE_UNKNOWN);
  assert.deepEqual(run.keys, [['send-text', '--', '1']]);
});

test('no kitty remote control, a dead mcode, or other start ticks: no kitty call at all', async (t) => {
  for (const fields of [{ kittyListenOn: undefined }, { agyStartTicks: '999' }, { agyPid: 401 }, { kittyPid: '301' }]) {
    const place = await setup(t, fields);
    const run = await answer(place, [fruit], [{ selected: ['Plum'] }]);
    assert.deepEqual([run.result, run.calls], [false, []], JSON.stringify(fields));
    const approve = await approveMcodeInKitty({ ...place, id: ID, approval: bashApproval, decision: 'allow', startOf,
      exec: async () => { throw new Error('no kitty call'); }, wait: async () => {} });
    assert.equal(approve, false);
  }
});

const bashApproval = { kind: 'tool', title: 'Allow bash?', display: [{ label: 'Tool', text: 'bash', mono: true }, { label: 'Command', text: 'ls -la', mono: true }], note: false };
const approvalPanel = (tool = 'Bash', rows = ['› 1 Allow for this conversation      Ask again in a new conversation',
  '  2 Always allow matching actions     Stop asking for the scope below', '  3 Deny and guide MCode             Add guidance for MCode']) =>
  frame('◆ Approval required', tool, ['Run this command?', '', '  ls -la', '', ...rows], '↑/↓ choose · Enter confirm · Esc deny · Ctrl+C stop');

test('an approval allows with 1 or denies with Esc on the verified list only, and never types Always allow', async (t) => {
  const place = await setup(t, { state: 'question', event: 'PreToolUse' });
  const all = [];
  const approve = async (decision, screens, approval = bashApproval) => {
    const calls = [];
    let shown = 0;
    const result = await approveMcodeInKitty({ ...place, id: ID, approval, decision, startOf, wait: async () => {},
      exec: async (args) => { calls.push(args); all.push(args); return args[3] === 'get-text' ? screens[Math.min(shown++, screens.length - 1)] : ''; } });
    return { result, keys: calls.filter((args) => args[3] !== 'get-text').map((args) => [args[3], args.at(-1)]) };
  };
  const dialog = screenOf(approvalPanel()), after = screenOf(null);
  assert.deepEqual(await approve('allow', [dialog, after]), { result: true, keys: [['send-text', '1']] });
  assert.deepEqual(await approve('deny', [dialog, after]), { result: true, keys: [['send-key', 'escape']] });
  // Without the Always row, Deny is row 2.
  const short = screenOf(approvalPanel('Bash', ['› 1 Allow conversation', '  2 Deny and guide MCode']));
  assert.deepEqual(await approve('allow', [short, after]), { result: true, keys: [['send-text', '1']] });
  // The dialog stays: unknown, one key only.
  assert.deepEqual(await approve('allow', [dialog, dialog]), { result: MCODE_UNKNOWN, keys: [['send-text', '1']] });
  for (const [name, screen] of [
    ['no allowOnce row in its place', screenOf(approvalPanel('Bash', ['› 1 Always allow matching actions', '  2 Allow for this conversation', '  3 Deny and guide MCode']))],
    ['rows out of order', screenOf(approvalPanel('Bash', ['  2 Always allow matching actions', '› 1 Allow for this conversation', '  3 Deny and guide MCode']))],
    ['another tool', screenOf(approvalPanel('Write'))],
    ['the deny guidance step', screenOf(frame('× Deny action', 'Bash', ['Deny this action?'], 'Enter deny · Esc go back · Ctrl+C stop'))],
    ['the save rule step', screenOf(frame('◆ Save permission rule', 'Bash', ['Always allow matching actions?'], 'Enter save and allow · Esc go back · Ctrl+C stop'))],
  ]) {
    for (const decision of ['allow', 'deny']) {
      const run = await approve(decision, [screen]);
      assert.deepEqual(run.keys, [], `${name} ${decision}`);
      assert.notEqual(run.result, true, name);
    }
  }
  assert.deepEqual(await approve('allow', [after]), { result: null, keys: [] });
  // Only `1` and Esc were ever typed.
  assert.deepEqual([...new Set(all.filter((args) => args[3] !== 'get-text').map((args) => args.at(-1)))].sort(), ['1', 'escape']);
  // A record that left PermissionRequest: the approval is closed, no kitty call.
  const later = await setup(t, { state: 'working', event: 'PostToolUse' });
  assert.equal(await approveMcodeInKitty({ ...later, id: ID, approval: bashApproval, decision: 'allow', startOf,
    exec: async () => { throw new Error('no kitty call'); }, wait: async () => {} }), null);
});

test('the screen matchers read the frames of the panels', () => {
  assert.deepEqual(mcodeAskView(screenOf(askPanel([toppings], 0, { marks: new Set([2]) })), [toppings], 0), { textMode: false, marks: new Set([2]) });
  assert.equal(mcodeAskView(screenOf(askPanel([fruit], 0)), [fruit, size], 0), null);
  assert.equal(mcodeApprovalView(screenOf(approvalPanel('Mcp made up tool')), 'mcp__made_up'), false);
  assert.equal(mcodeApprovalView(screenOf(approvalPanel('Mcp made up tool')), 'mcp__made_up_tool'), true);
});
