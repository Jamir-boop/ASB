import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { answerMcodeInKitty, approveMcodeInKitty, MCODE_UNKNOWN, mcodeApprovalView, mcodeAskView } from '../src/mcode-kitty.mjs';
import { approvalPanel, askPanel, frame, fruit, NO_ALWAYS_ROWS, saveRulePanel, screenOf, size, toppings } from './mcode-screens.mjs';

// Made-up sessions, processes, and screens only. The screens copy the mcode 0.8.9 frames (launcher `Ge`, `$n`, `Ee`, `renderSingleOptions`).
const ID = `mvs_${'c'.repeat(32)}`;
const startOf = async (pid) => ({ 400: '4377321' })[pid] ?? null;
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

// `askAtMs`: the time of the last ask_user call that the hook saved (`<id>.ask.json`), or null for none.
async function setup(t, { askAtMs = 1, ...fields } = {}) {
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
  if (askAtMs !== null) await writeFile(path.join(dataDir, `${ID}.ask.json`), JSON.stringify({ askAtMs }), { mode: 0o600 });
  return { dataDir, procDir, homeDir: home };
}

// Runs one answer against a made-up TUI and keeps every kitty call (with its stdin text).
async function answer(place, questions, items, tui = fakeAsk(questions), requestAtMs = 1000) {
  const calls = [];
  const exec = async (args, input) => {
    calls.push(input === undefined ? args : [...args, `<stdin:${input}>`]);
    if (args[3] === 'get-text') return tui.screen();
    tui.key(args, input);
    return '';
  };
  const result = await answerMcodeInKitty({ ...place, id: ID, questions, items, requestAtMs, startOf, exec, wait: async () => {} });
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
  // A toggle that does not show its mark stops before Enter; a key went out, so the outcome is unknown.
  let calls = 0;
  const lost = fakeAsk([toppings]);
  const key = lost.key;
  lost.key = (args, input) => { if (calls++ === 0) key(args, input); };
  const stopped = await answer(place, [toppings], [{ selected: ['Salt', 'Lime'] }], lost);
  assert.equal(stopped.result, MCODE_UNKNOWN);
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
  assert.equal(unseen.result, MCODE_UNKNOWN);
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

test('once a key went out, a mismatch is unknown, never false (R6)', async (t) => {
  const place = await setup(t);
  // The field of Other does not open after `o`.
  const closed = fakeAsk([fruit]);
  closed.key = () => { closed.screen = () => screenOf(askPanel([fruit], 0)); };
  const other = await answer(place, [fruit], [{ selected: [], other: 'Synthetic dragon fruit' }], closed);
  assert.deepEqual([other.result, other.keys], [MCODE_UNKNOWN, [['send-text', '--', 'o']]]);
  // A kitty call that fails after a key: unknown; before any key: false.
  const failing = { screen: () => screenOf(askPanel([toppings], 0)), key: () => { throw new Error('made-up kitty error'); } };
  assert.equal((await answer(place, [toppings], [{ selected: ['Salt'] }], failing)).result, MCODE_UNKNOWN);
  const unread = { screen: () => { throw new Error('made-up kitty error'); }, key: () => {} };
  assert.equal((await answer(place, [toppings], [{ selected: ['Salt'] }], unread)).result, false);
});

test('a question answer refuses an ask_user call newer than its request, no saved call, or no request time (R4)', async (t) => {
  // Request A opened at 1000; the ask_user hook of request B saved its time at 2000, but its POST failed.
  const place = await setup(t, { askAtMs: 2000 });
  for (const requestAtMs of [1000, undefined]) {
    const run = await answer(place, [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit]), requestAtMs);
    assert.deepEqual([run.result, run.calls], [null, []], String(requestAtMs));
  }
  assert.equal((await answer(place, [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit]), 2000)).result, true);
  const none = await answer(await setup(t, { askAtMs: null }), [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit]), 1000);
  assert.deepEqual([none.result, none.calls], [null, []]);
  // The ask_user tool ends the turn: the Stop record after the request does not refuse the answer.
  const stopped = await setup(t, { askAtMs: 900, state: 'done', event: 'Stop', stateAtMs: 1500 });
  assert.equal((await answer(stopped, [fruit], [{ selected: ['Plum'] }], fakeAsk([fruit]), 1000)).result, true);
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

// Runs one approval against a list of screens (one per screen read, the last one repeats) and keeps every kitty call in `all`.
function approver(place, all, requestAtMs = 1000) {
  return async (decision, screens, approval = bashApproval) => {
    const calls = [];
    let shown = 0;
    const result = await approveMcodeInKitty({ ...place, id: ID, approval, decision, requestAtMs, startOf, wait: async () => {},
      exec: async (args) => { calls.push(args); all.push(args); return args[3] === 'get-text' ? screens[Math.min(shown++, screens.length - 1)] : ''; } });
    return { result, keys: calls.filter((args) => args[3] !== 'get-text').map((args) => [args[3], args.at(-1)]) };
  };
}
const typedKeys = (all) => all.filter((args) => args[3] !== 'get-text').map((args) => args.at(-1));

test('an approval allows with 2 (Always allow matching actions) and Enter on its confirm step, or denies with Esc, and never types 1', async (t) => {
  const place = await setup(t, { state: 'question', event: 'PreToolUse' });
  const all = [];
  const approve = approver(place, all);
  const dialog = screenOf(approvalPanel()), confirm = screenOf(saveRulePanel()), after = screenOf(null);
  // mcode asks to confirm the rule: 2, then Enter.
  assert.deepEqual(await approve('allow', [dialog, confirm, after]), { result: true, keys: [['send-text', '2'], ['send-key', 'enter']] });
  // mcode saved the rule at once (its inline scope showed): 2 only.
  assert.deepEqual(await approve('allow', [dialog, after]), { result: true, keys: [['send-text', '2']] });
  const applying = screenOf(frame('◌ Applying permission…', 'Bash', ['Saving the permission rule and allowing this action…'], ''));
  assert.deepEqual(await approve('allow', [dialog, applying]), { result: true, keys: [['send-text', '2']] });
  assert.deepEqual(await approve('deny', [dialog, after]), { result: true, keys: [['send-key', 'escape']] });
  // The confirm step stays after Enter, or the list stays after 2: unknown, no more keys.
  assert.deepEqual(await approve('allow', [dialog, confirm, confirm]), { result: MCODE_UNKNOWN, keys: [['send-text', '2'], ['send-key', 'enter']] });
  assert.deepEqual(await approve('allow', [dialog, dialog]), { result: MCODE_UNKNOWN, keys: [['send-text', '2']] });
  // The confirm step of another tool after 2: unknown, no Enter.
  assert.deepEqual(await approve('allow', [dialog, screenOf(saveRulePanel('Write'))]), { result: MCODE_UNKNOWN, keys: [['send-text', '2']] });
  assert.deepEqual(typedKeys(all).filter((key) => key === '1'), []);
});

test('an mcode list without the Always allow row (2 is Deny there) gets no allow key, and a deny still works', async (t) => {
  const place = await setup(t, { state: 'question', event: 'PreToolUse' });
  const all = [];
  const approve = approver(place, all);
  const short = screenOf(approvalPanel('Bash', NO_ALWAYS_ROWS));
  assert.deepEqual(await approve('allow', [short, screenOf(null)]), { result: false, keys: [] });
  assert.deepEqual(await approve('deny', [short, screenOf(null)]), { result: true, keys: [['send-key', 'escape']] });
  assert.deepEqual(typedKeys(all), ['escape']);
});

test('the approval check needs that tool title exactly and the card command in the dialog body', async (t) => {
  const place = await setup(t, { state: 'question', event: 'PreToolUse' });
  const all = [];
  const approve = approver(place, all);
  const cases = [
    ['no allowOnce row in its place', screenOf(approvalPanel('Bash', ['› 1 Always allow matching actions', '  2 Allow for this conversation', '  3 Deny and guide MCode']))],
    ['rows out of order', screenOf(approvalPanel('Bash', ['  2 Always allow matching actions', '› 1 Allow for this conversation', '  3 Deny and guide MCode']))],
    ['another tool', screenOf(approvalPanel('Write'))],
    ['a tool label that ends with the label', screenOf(approvalPanel('Mcp x Bash'))],
    ['the same tool, another command', screenOf(approvalPanel('Bash', undefined, { command: ['$ rm -rf build'] }))],
    ['the same tool, a longer command', screenOf(approvalPanel('Bash', undefined, { command: ['$ ls -lab'] }))],
    ['no command on screen', screenOf(approvalPanel('Bash', undefined, { command: [] }))],
    ['the deny guidance step', screenOf(frame('× Deny action', 'Bash', ['Deny this action?'], 'Enter deny · Esc go back · Ctrl+C stop'))],
    ['the save rule step', screenOf(saveRulePanel())],
  ];
  for (const [name, screen] of cases) {
    for (const decision of ['allow', 'deny']) {
      const run = await approve(decision, [screen]);
      assert.deepEqual(run.keys, [], `${name} ${decision}`);
      assert.notEqual(run.result, true, name);
    }
  }
  // A card with no Command or File text cannot be bound to a dialog: no key.
  const toolOnly = { ...bashApproval, display: [bashApproval.display[0]] };
  for (const decision of ['allow', 'deny']) assert.deepEqual(await approve(decision, [screenOf(approvalPanel())], toolOnly), { result: false, keys: [] });
  assert.deepEqual(await approve('allow', [screenOf(null)]), { result: null, keys: [] });
  assert.deepEqual(all.filter((args) => args[3] !== 'get-text'), []);
  // A long command that wraps, or that mcode cuts (Details line): the whole text, or its first 24 characters before the cut.
  const long = 'npm run build -- --filter @synthetic/package-with-a-long-name --verbose';
  const card = { ...bashApproval, display: [bashApproval.display[0], { label: 'Command', text: long, mono: true }] };
  const wrapped = screenOf(approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/package-with-a-', 'long-name --verbose'] }));
  assert.deepEqual(await approve('allow', [wrapped, screenOf(null)], card), { result: true, keys: [['send-text', '2']] });
  const cut = screenOf(approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/', 'Details 6 of 9 lines · Ctrl+E review all'] }));
  assert.deepEqual(await approve('allow', [cut, screenOf(null)], card), { result: true, keys: [['send-text', '2']] });
  const short = screenOf(approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/'] }));
  assert.deepEqual(await approve('allow', [short], card), { result: false, keys: [] });
  const fewer = screenOf(approvalPanel('Bash', undefined, { command: ['$ npm run build -- --fil', 'Details 6 of 9 lines · Ctrl+E review all'] }));
  assert.deepEqual(await approve('allow', [fewer], card), { result: false, keys: [] });
  // A File card matches the path in the body.
  const fileCard = { kind: 'tool', title: 'Allow write_file?', display: [{ label: 'Tool', text: 'write_file', mono: true }, { label: 'File', text: '/work/demo/a.txt', mono: true }], note: false };
  const fileDialog = (path) => screenOf(frame('◆ Approval required', 'Write file', ['Write this file?', '', `  ┌ ${path} · 1 line · Proposed`, '',
    '› 1 Allow for this conversation', '  2 Always allow matching actions', '  3 Deny and guide MCode'], '↑/↓ choose · Enter confirm · Esc deny · Ctrl+C stop'));
  assert.deepEqual(await approve('allow', [fileDialog('/work/demo/a.txt'), screenOf(null)], fileCard), { result: true, keys: [['send-text', '2']] });
  assert.deepEqual(await approve('allow', [fileDialog('/work/demo/b.txt')], fileCard), { result: false, keys: [] });
  assert.deepEqual(typedKeys(all).filter((key) => key === '1'), []);
});

test('a record that left PermissionRequest closes the approval with no kitty call', async (t) => {
  const later = await setup(t, { state: 'working', event: 'PostToolUse' });
  assert.equal(await approveMcodeInKitty({ ...later, id: ID, approval: bashApproval, decision: 'allow', requestAtMs: 1000, startOf,
    exec: async () => { throw new Error('no kitty call'); }, wait: async () => {} }), null);
});

test('second approval, same tool, wait POST lost: the Allow of the first card types nothing', async (t) => {
  // Request A opened at 1000. Hook B wrote its record at 2000, but its wait POST failed, so the dialog on screen is B's.
  const place = await setup(t, { state: 'question', event: 'PreToolUse', stateAtMs: 2000 });
  const calls = [];
  const result = await approveMcodeInKitty({ ...place, id: ID, approval: bashApproval, decision: 'allow', requestAtMs: 1000, startOf,
    wait: async () => {}, exec: async (args) => { calls.push(args); return args[3] === 'get-text' ? screenOf(approvalPanel()) : ''; } });
  assert.deepEqual([result, calls], [null, []]);
  // Without a request time nothing is typed either.
  assert.equal(await approveMcodeInKitty({ ...place, id: ID, approval: bashApproval, decision: 'deny', startOf, wait: async () => {},
    exec: async () => { throw new Error('no kitty call'); } }), null);
});

test('the screen matchers read the frames of the panels', () => {
  assert.deepEqual(mcodeAskView(screenOf(askPanel([toppings], 0, { marks: new Set([2]) })), [toppings], 0), { textMode: false, marks: new Set([2]) });
  assert.equal(mcodeAskView(screenOf(askPanel([fruit], 0)), [fruit, size], 0), null);
  assert.equal(mcodeApprovalView(screenOf(approvalPanel('Mcp made up tool')), 'mcp__made_up', 'ls -la'), null);
  assert.deepEqual(mcodeApprovalView(screenOf(approvalPanel('Mcp made up tool')), 'mcp__made_up_tool', 'ls -la'), { always: true });
  assert.deepEqual(mcodeApprovalView(screenOf(approvalPanel('Bash', NO_ALWAYS_ROWS)), 'bash', 'ls -la'), { always: false });
  assert.equal(mcodeApprovalView(screenOf(approvalPanel('Mcp x Bash')), 'bash', 'ls -la'), null);
});
