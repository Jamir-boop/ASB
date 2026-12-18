// MiniMax Code on Windows: the expected rows and keys that the engine gives the console helper, and how it reads the helper
// outcome. A fake helper runs here; the shipped helper (scripts/asb-console-input.ps1) runs only on a Windows desktop.
import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { answerMcodeInConsole, approveMcodeInConsole, mcodeAnswerInput, mcodeApprovalExpect, mcodeAskExpect, mcodeConsoleText,
  mcodeMessageInput, mcodePromptExpect, mcodeTypedExpect, runConsoleHelper } from '../src/mcode-console.mjs';
import { MCODE_UNKNOWN, mcodeApprovalView, mcodeAskView } from '../src/mcode-kitty.mjs';
import { approvalPanel, askPanel, frame, fruit, PROMPT, screenOf, size, toppings } from './mcode-screens.mjs';

const ID = `mvs_${'c'.repeat(32)}`;
const RECORD = { conversationId: ID, workspace: path.resolve('/work/demo'), state: 'idle', stateAtMs: 5, createdAtMs: 1, event: 'Stop',
  agyPid: 4100, agyStartTicks: '134085888000000001' };

// The match rule of the helper (see its header), in JavaScript: the visible rows without trailing spaces, the `lines` on
// consecutive rows (null: up to 12 other rows), region "bottom", and no row that matches an `absent` pattern.
function helperMatch(expect, screen) {
  const text = `${screen.split('\n').map((line) => line.replace(/ +$/, '')).join('\n')}\n`;
  if ((expect.absent || []).some((absent) => new RegExp(`^(?:${absent})$`, 'm').test(text))) return false;
  let pattern = `^${expect.lines.map((line) => line === null ? String.raw`(?:[^\n]*\n){0,12}?` : `(?:${line})\n`).join('')}`;
  if (expect.region === 'bottom') pattern += String.raw`(?![\s\S]*^(?:${expect.lines.at(-1)})$)`;
  return new RegExp(pattern, 'm').test(text);
}

test('the Ask rows match exactly where the kitty rules see that step, and fail closed elsewhere', () => {
  const cases = [
    [[fruit], 0, askPanel([fruit], 0)], [[fruit, size], 0, askPanel([fruit, size], 0)], [[fruit, size], 1, askPanel([fruit, size], 1)],
    [[toppings], 0, askPanel([toppings], 0)],
    // Another prompt with the same option keys, another step count, marks already set, a countdown, the text field, no panel.
    [[{ ...fruit, question: 'Synthetic: which tree?' }], 0, askPanel([fruit], 0)], [[fruit], 0, askPanel([fruit, size], 0)],
    [[toppings], 0, askPanel([toppings], 0, { marks: new Set([2]) })], [[fruit], 0, askPanel([fruit], 0, { countdown: true })],
    [[fruit], 0, askPanel([fruit], 0, { text: 'x' })], [[fruit], 0, null],
    [[{ ...size, options: [size.options[1], size.options[0], size.options[2]] }], 0, askPanel([size], 0)],
  ];
  for (const [questions, index, panel] of cases) {
    const view = mcodeAskView(screenOf(panel), questions, index);
    const kitty = Boolean(view && !view.textMode && view.marks.size === 0);
    assert.equal(helperMatch(mcodeAskExpect(questions, index), screenOf(panel)), kitty, JSON.stringify([questions.map((q) => q.question), index]));
  }
  assert.equal(helperMatch(mcodeAskExpect([toppings], 0, new Set([1, 3])), screenOf(askPanel([toppings], 0, { marks: new Set([1, 3]) }))), true);
  assert.equal(helperMatch(mcodeAskExpect([toppings], 0, new Set([1, 3])), screenOf(askPanel([toppings], 0, { marks: new Set([1]) }))), false);
});

test('a narrow window that wraps an option label, or a panel above the window, gives no match (advisor W1)', () => {
  const wrapped = screenOf(askPanel([fruit], 0)).replace(/│ › 1  Kiwi {6}Green( *)│/, (line, pad) => `│ › 1  Ki${' '.repeat(pad.length + 13)}│\n   │ wi      Green${' '.repeat(pad.length)}│`);
  assert.notEqual(wrapped, screenOf(askPanel([fruit], 0)));
  assert.equal(helperMatch(mcodeAskExpect([fruit], 0), wrapped), false);
  // The visible window starts below the panel title: the helper reads only those rows.
  const rows = screenOf(askPanel([fruit], 0)).split('\n');
  assert.equal(helperMatch(mcodeAskExpect([fruit], 0), rows.slice(rows.findIndex((line) => line.includes('╭─ Ask')) + 1).join('\n')), false);
  assert.equal(helperMatch(mcodeApprovalExpect('bash'), screenOf(approvalPanel()).split('\n').slice(2).join('\n')), false);
});

test('the approval rows match where the kitty rules see the list of that tool', () => {
  const lists = [approvalPanel(), approvalPanel('Bash', ['› 1 Allow conversation', '  2 Deny and guide MCode']),
    approvalPanel('Bash', ['› 1 Always allow matching actions', '  2 Allow for this conversation', '  3 Deny and guide MCode']),
    approvalPanel('Bash', ['  2 Always allow matching actions', '› 1 Allow for this conversation', '  3 Deny and guide MCode']), approvalPanel('Write'),
    frame('× Deny action', 'Bash', ['Deny this action?'], 'Enter deny · Esc go back · Ctrl+C stop'), approvalPanel('Mcp made up tool'), null];
  for (const tool of ['bash', 'mcp__made_up_tool']) {
    for (const panel of lists) assert.equal(helperMatch(mcodeApprovalExpect(tool), screenOf(panel)), mcodeApprovalView(screenOf(panel), tool), `${tool} ${panel}`);
  }
});

test('a message needs the empty prompt with no key panel on screen (advisor W3), and its text before Enter', () => {
  const prompt = mcodePromptExpect();
  assert.equal(helperMatch(prompt, screenOf(null)), true);
  for (const panel of [askPanel([fruit], 0), approvalPanel()]) assert.equal(helperMatch(prompt, screenOf(panel)), false);
  const typed = (text) => ['case output', '   Prompt · Enter send', PROMPT.split('\n')[0], ` ›  ${text}`, PROMPT.split('\n')[2], ''].join('\n');
  assert.equal(helperMatch(prompt, typed('hi')), false, 'a draft in the prompt is not empty');
  assert.equal(helperMatch(prompt, 'case output\nno prompt box here'), false, 'no prompt is never OK');
  assert.equal(helperMatch(prompt, `${screenOf(null)}\n${PROMPT.split('\n')[0]}\n │ draft below │\n${PROMPT.split('\n')[0]}`), false, 'not the last prompt box');
  assert.equal(helperMatch(mcodeTypedExpect('hello world (1+1)?'), typed('hello world (1+1)?')), true);
  assert.equal(helperMatch(mcodeTypedExpect('hello world (1+1)?'), typed('hello world (1+2)?')), false);
  const long = `${'word '.repeat(30)}end.`;
  const wrappedTyped = ['out', PROMPT.split('\n')[0], ` ›  ${long.slice(0, 60)}`, `    ${long.slice(60)}`, PROMPT.split('\n')[2]].join('\n');
  assert.equal(helperMatch(mcodeTypedExpect(long), wrappedTyped), true);
  assert.equal(helperMatch(mcodeTypedExpect(long), screenOf(askPanel([fruit], 0)).replace('Ask Mcode to do anything', long.slice(-30))), false);
});

test('message text: one line, no emoji, tabs as spaces; the input has the PID, the empty prompt, the text check, then Enter', () => {
  assert.equal(mcodeConsoleText('a\tb'), 'a    b');
  for (const text of ['a\nb', 'a\rb', 'cake 🎂', '   ']) assert.equal(mcodeConsoleText(text), null, JSON.stringify(text));
  assert.equal(mcodeConsoleText('ñandú – 日本'), 'ñandú – 日本');
  assert.deepEqual(mcodeMessageInput(RECORD, 'hi'), { pid: 4100, startTicks: '134085888000000001', expect: mcodePromptExpect(),
    keys: [{ text: 'hi' }, { check: mcodeTypedExpect('hi') }, { key: 'enter' }] });
});

test('answer keys: one digit per single step, the marks then a check then Enter, the next step checked first, no Other text', () => {
  assert.deepEqual(mcodeAnswerInput(RECORD, [fruit], [{ selected: ['Plum'] }]),
    { pid: 4100, startTicks: '134085888000000001', expect: mcodeAskExpect([fruit], 0), keys: [{ text: '2' }] });
  assert.deepEqual(mcodeAnswerInput(RECORD, [fruit, toppings], [{ selected: ['Kiwi'] }, { selected: ['Lime', 'Salt'] }]).keys, [{ text: '1' },
    { check: mcodeAskExpect([fruit, toppings], 1) }, { text: '1' }, { text: '3' }, { check: mcodeAskExpect([fruit, toppings], 1, new Set([1, 3])) }, { key: 'enter' }]);
  for (const items of [[{ other: 'A made-up answer' }], [{ selected: [] }], [{ selected: ['Mango'] }], [{ selected: ['Kiwi', 'Plum'] }], []]) {
    assert.equal(mcodeAnswerInput(RECORD, [fruit], items), null, JSON.stringify(items));
  }
});

async function records(t, fields = {}) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-console-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await writeFile(path.join(dir, `${ID}.json`), JSON.stringify({ ...RECORD, ...fields }), { mode: 0o600 });
  return dir;
}
const outcome = (fields) => ({ ok: false, reason: '', typed: false, complete: false, after: null, ...fields });

test('a question answer maps the helper outcome to the kitty results, and a missing target types nothing', async (t) => {
  const recordsDir = await records(t);
  const inputs = [];
  const answer = (result, items = [{ selected: ['Kiwi'] }], dir = recordsDir) => answerMcodeInConsole({ recordsDir: dir, id: ID, questions: [fruit], items,
    run: async (input) => { inputs.push(input); return outcome(result); } });
  assert.equal(await answer({ ok: true, typed: true, complete: true, after: 'gone' }), true);
  assert.deepEqual(inputs[0], mcodeAnswerInput(RECORD, [fruit], [{ selected: ['Kiwi'] }]));
  // Still on screen after the key: unknown, never a second key. A partial run is unknown too.
  assert.equal(await answer({ typed: true, complete: true, after: 'same' }), MCODE_UNKNOWN);
  assert.equal(await answer({ typed: true, complete: true, after: 'changed' }), MCODE_UNKNOWN);
  assert.equal(await answer({ typed: true, reason: 'check' }), MCODE_UNKNOWN);
  assert.equal(await answer({ typed: true, complete: true, after: 'gone', reason: 'resized' }), MCODE_UNKNOWN);
  // Nothing typed: no match, a wrong start time, an engine in another session (AttachConsole error 5), a resize before the keys.
  for (const reason of ['no-match', 'blocked', 'start-time', 'attach', 'resized', 'read']) assert.equal(await answer({ reason }), false, reason);
  const runs = inputs.length;
  assert.equal(await answer({ ok: true, typed: true, complete: true, after: 'gone' }, [{ other: 'A made-up answer' }]), false);
  assert.equal(await answer({ ok: true, typed: true, complete: true, after: 'gone' }, undefined, path.join(recordsDir, 'none')), false);
  assert.equal(await answer({ ok: true, typed: true, complete: true, after: 'gone' }, undefined, await records(t, { agyPid: undefined, agyStartTicks: undefined })), false);
  assert.equal(inputs.length, runs);
});

test('an approval allows with 1 or denies with Esc, never Always allow, and only while the record waits', async (t) => {
  const recordsDir = await records(t, { state: 'question', event: 'PreToolUse' });
  const approval = { kind: 'tool', title: 'Allow bash?', display: [{ label: 'Tool', text: 'bash', mono: true }], note: false };
  const inputs = [];
  const approve = (decision, result = { ok: true, typed: true, complete: true, after: 'gone' }, dir = recordsDir) => approveMcodeInConsole({ recordsDir: dir, id: ID,
    approval, decision, requestAtMs: Number.MAX_SAFE_INTEGER, run: async (input) => { inputs.push(input); return outcome(result); } });
  assert.equal(await approve('allow'), true);
  assert.equal(await approve('deny'), true);
  assert.deepEqual(inputs.map((input) => input.keys), [[{ text: '1' }], [{ key: 'escape' }]]);
  assert.deepEqual(inputs[0].expect, mcodeApprovalExpect('bash'));
  assert.equal(await approve('allow', { typed: true, complete: true, after: 'same' }), MCODE_UNKNOWN);
  assert.equal(await approve('allow', { reason: 'no-match' }), false);
  assert.equal(await approve('always'), false);
  assert.equal(await approve('allow', undefined, await records(t, { state: 'working', event: 'PostToolUse' })), null);
  assert.equal(inputs.length, 4);
  assert.ok(inputs.every((input) => JSON.stringify(input.keys) === '[{"text":"1"}]' || JSON.stringify(input.keys) === '[{"key":"escape"}]'));
});

test('second approval, same tool, wait POST lost: the Allow of the first card runs no helper', async (t) => {
  // Request A opened at 1000. Hook B wrote its record at 2000, but its wait POST failed, so the dialog on screen is B's.
  const recordsDir = await records(t, { state: 'question', event: 'PreToolUse', stateAtMs: 2000 });
  const approval = { kind: 'tool', title: 'Allow bash?', display: [{ label: 'Tool', text: 'bash', mono: true }], note: false };
  const inputs = [];
  const run = async (input) => { inputs.push(input); return outcome({ ok: true, typed: true, complete: true, after: 'gone' }); };
  assert.equal(await approveMcodeInConsole({ recordsDir, id: ID, approval, decision: 'allow', requestAtMs: 1000, run }), null);
  assert.equal(await approveMcodeInConsole({ recordsDir, id: ID, approval, decision: 'allow', run }), null);
  assert.equal(await approveMcodeInConsole({ recordsDir, id: ID, approval, decision: 'allow', requestAtMs: 2000, run }), true);
  assert.equal(inputs.length, 1);
});

// A fake PowerShell process: it keeps its argv and stdin, then prints `stdout` and exits.
function fakeShell(stdout, { calls, fail = false, hang = false } = {}) {
  return (program, args, options) => {
    const child = new EventEmitter();
    child.stdin = new PassThrough();
    child.stdout = new PassThrough();
    child.kill = () => { child.killed = true; queueMicrotask(() => child.emit('close', null)); };
    let input = '';
    child.stdin.on('data', (chunk) => { input += chunk; });
    child.stdin.on('end', () => {
      calls.push({ program, args, options, input });
      if (hang) return;
      child.stdout.end(stdout);
      child.stdout.on('end', () => child.emit('close', 0));
      child.stdout.resume();
    });
    if (fail) queueMicrotask(() => child.emit('error', new Error('ENOENT')));
    return child;
  };
}

test('the helper run uses pwsh when found, else Windows PowerShell; the input goes only on stdin; a bad output counts as typed', async () => {
  const calls = [];
  const input = mcodeMessageInput(RECORD, 'secret words');
  const good = '{"ok":true,"reason":"","typed":true,"complete":true,"after":"gone"}\r\n';
  assert.deepEqual(await runConsoleHelper(input, { helper: 'C:\\asb\\scripts\\asb-console-input.ps1', findExecutable: async () => 'C:\\pwsh\\pwsh.exe',
    spawn: fakeShell(good, { calls }) }), { ok: true, reason: '', typed: true, complete: true, after: 'gone' });
  assert.deepEqual(calls[0].args, ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', 'C:\\asb\\scripts\\asb-console-input.ps1']);
  assert.equal(calls[0].program, 'C:\\pwsh\\pwsh.exe');
  assert.deepEqual(JSON.parse(calls[0].input), input);
  assert.ok(!JSON.stringify(calls[0].args).includes('secret') && !JSON.stringify(calls[0].options).includes('secret'));
  await runConsoleHelper(input, { findExecutable: async () => '', spawn: fakeShell(good, { calls }) });
  assert.equal(calls[1].program, 'powershell.exe');
  const unsure = { ok: false, reason: 'helper', typed: true, complete: false, after: null };
  for (const stdout of ['', 'not json', '{"ok":true}', '{"ok":true,"reason":"","typed":true,"complete":true,"after":"made-up"}']) {
    assert.deepEqual(await runConsoleHelper(input, { findExecutable: async () => '', spawn: fakeShell(stdout, { calls }) }), unsure, stdout);
  }
  assert.deepEqual(await runConsoleHelper(input, { findExecutable: async () => '', timeoutMs: 20, spawn: fakeShell(good, { calls, hang: true }) }), unsure);
  assert.equal((await runConsoleHelper(input, { findExecutable: async () => '', spawn: fakeShell(good, { calls: [], fail: true }) })).typed, false);
});

test('the shipped helper compiles only its fixed C# text, downloads nothing, and is ASCII for Windows PowerShell 5.1 (advisor W4)', async () => {
  const text = await readFile(new URL('../scripts/asb-console-input.ps1', import.meta.url), 'utf8');
  assert.equal(text.match(/Add-Type/g).length, 1);
  assert.match(text, /Add-Type -TypeDefinition @'\r?\n/, 'a single-quoted here-string: no run-time text in the C# source');
  assert.doesNotMatch(text, /Invoke-Expression|\biex\b|Invoke-WebRequest|Invoke-RestMethod|DownloadString|Net\.WebClient|Start-BitsTransfer|-EncodedCommand/i);
  assert.match(text, /OpenStandardInput\(\)/, 'the request comes on stdin');
  assert.doesNotMatch(text, /\$args|param\(/i, 'no request in argv');
  assert.ok(/^[\x09\x0a\x0d\x20-\x7e]*$/.test(text), 'ASCII only');
});
