// MiniMax Code on Windows: the expected rows and keys that the engine gives the console helper, and how it reads the helper
// outcome. A fake helper runs here; the shipped helper (scripts/asb-console-input.ps1) runs only on a Windows desktop.
import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { answerMcodeInConsole, approveMcodeInConsole, mcodeAnswerInput, mcodeApprovalExpect, mcodeApprovalInput, mcodeAskExpect, mcodeConsoleText,
  mcodeMessageInput, mcodePromptExpect, mcodeSaveRuleExpect, mcodeTypedExpect, runConsoleHelper } from '../src/mcode-console.mjs';
import { MCODE_UNKNOWN, mcodeApprovalView, mcodeAskView } from '../src/mcode-kitty.mjs';
import { approvalPanel, askPanel, CUT_AFTER, frame, fruit, LONG_COMMAND, NO_ALWAYS_ROWS, PROMPT, saveRulePanel, screenOf, size, toppings,
  WHOLE_CASES } from './mcode-screens.mjs';

const ID = `mvs_${'c'.repeat(32)}`;
const RECORD = { conversationId: ID, workspace: path.resolve('/work/demo'), state: 'idle', stateAtMs: 5, createdAtMs: 1, event: 'Stop',
  agyPid: 4100, agyStartTicks: '134085888000000001' };

// The match rule of the helper (see its header), in JavaScript: the visible rows without trailing spaces, the `lines` on
// consecutive rows (null: up to 12 other rows), region "bottom", no row that matches an `absent` pattern, and `cutOf`.
function helperMatch(expect, screen) {
  const text = `${screen.split('\n').map((line) => line.replace(/ +$/, '')).join('\n')}\n`;
  if ((expect.absent || []).some((absent) => new RegExp(`^(?:${absent})$`, 'm').test(text))) return false;
  let pattern = `^${expect.lines.map((line) => line === null ? String.raw`(?:[^\n]*\n){0,12}?` : `(?:${line})\n`).join('')}`;
  if (expect.region === 'bottom') pattern += String.raw`(?![\s\S]*^(?:${expect.lines.at(-1)})$)`;
  const found = new RegExp(pattern, 'm').exec(text);
  // `cutOf`: the group `cut`, without whitespace and frame borders, must start the text, with at least `min` characters.
  if (!found || !expect.cutOf || found.groups?.cut === undefined) return Boolean(found);
  const shown = found.groups.cut.replace(/[\s│]+/g, '');
  return shown.length >= expect.cutOf.min && shown.length < expect.cutOf.text.length && expect.cutOf.text.startsWith(shown);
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
  assert.equal(helperMatch(mcodeApprovalExpect('bash', command('ls -la')), screenOf(approvalPanel()).split('\n').slice(2).join('\n')), false);
});

const command = (text) => ({ label: 'Command', text });
test('the approval rows match where the kitty rules see the list of that tool and that command', () => {
  const lists = [approvalPanel(), approvalPanel('Bash', ['› 1 Allow conversation', '  2 Deny and guide MCode']), approvalPanel('Bash', NO_ALWAYS_ROWS),
    approvalPanel('Bash', ['› 1 Always allow matching actions', '  2 Allow for this conversation', '  3 Deny and guide MCode']),
    approvalPanel('Bash', ['  2 Always allow matching actions', '› 1 Allow for this conversation', '  3 Deny and guide MCode']), approvalPanel('Write'),
    frame('× Deny action', 'Bash', ['Deny this action?'], 'Enter deny · Esc go back · Ctrl+C stop'), approvalPanel('Mcp made up tool'), approvalPanel('Mcp x Bash'),
    approvalPanel('Bash', undefined, { command: ['$ rm -rf build'] }), approvalPanel('Bash', undefined, { command: ['$ ls -lab'] }),
    approvalPanel('Bash', undefined, { command: [] }), saveRulePanel(),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/package-with-a-', 'long-name --verbose'] }),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/'], after: CUT_AFTER }),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --fil'], after: CUT_AFTER }),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/'] }), null];
  let allows = 0;
  for (const [tool, text] of [['bash', command('ls -la')], ['mcp__made_up_tool', command('ls -la')], ['bash', command(LONG_COMMAND)], ['bash', command('rm -rf build')]]) {
    for (const panel of lists) {
      const view = mcodeApprovalView(screenOf(panel), tool, text);
      assert.equal(helperMatch(mcodeApprovalExpect(tool, text), screenOf(panel)), Boolean(view?.always), `${tool} ${text.text} ${panel}`);
      assert.equal(helperMatch(mcodeApprovalExpect(tool, text, { always: false }), screenOf(panel)), Boolean(view), `${tool} ${text.text} ${panel}`);
      if (view?.always) allows += 1;
    }
  }
  assert.equal(allows, 5);
  // A6: no Always allow row, or the row with another command: the allow expect does not match.
  assert.equal(helperMatch(mcodeApprovalExpect('bash', command('ls -la')), screenOf(approvalPanel('Bash', NO_ALWAYS_ROWS))), false);
  assert.equal(helperMatch(mcodeApprovalExpect('bash', command('ls -la')), screenOf(approvalPanel('Bash', undefined, { command: ['$ rm -rf build'] }))), false);
  // The confirm step of that tool only.
  assert.equal(helperMatch(mcodeSaveRuleExpect('bash'), screenOf(saveRulePanel())), true);
  assert.equal(helperMatch(mcodeSaveRuleExpect('bash'), screenOf(saveRulePanel('Write'))), false);
  assert.equal(helperMatch(mcodeSaveRuleExpect('bash'), screenOf(approvalPanel())), false);
  // The end of the run without the confirm step: no panel that takes a decision key.
  const { done } = mcodeApprovalInput(RECORD, 'bash', command('ls -la'), 'allow').keys[1];
  assert.equal(helperMatch(done, screenOf(null)), true);
  assert.equal(helperMatch(done, screenOf(frame('◌ Applying permission…', 'Bash', ['Saving the permission rule and allowing this action…'], ''))), true);
  for (const panel of [saveRulePanel(), approvalPanel(), askPanel([fruit], 0)]) assert.equal(helperMatch(done, screenOf(panel)), false);
});

test('on Windows the dialog command or file must be the whole card text, or a cut start of it with the mcode cut mark', () => {
  const item = (approval) => approval.display[1];
  for (const [name, approval, dialog, keyed] of WHOLE_CASES) {
    assert.equal(helperMatch(mcodeApprovalExpect(approval.display[0].text, item(approval)), screenOf(dialog)), keyed, name);
  }
  // Each card against each dialog: the helper rows agree with the kitty rule.
  for (const [, approval] of WHOLE_CASES) {
    for (const [name, , dialog] of WHOLE_CASES) {
      const tool = approval.display[0].text;
      assert.equal(helperMatch(mcodeApprovalExpect(tool, item(approval)), screenOf(dialog)), Boolean(mcodeApprovalView(screenOf(dialog), tool, item(approval))?.always),
        `${item(approval).text} / ${name}`);
    }
  }
});

test('the Ask expect has the whole question text, not its first 40 characters (R4)', () => {
  const long = { ...fruit, question: `Synthetic: which fruit goes in the large bowl on the ${'left'} table?` };
  const twin = { ...long, question: long.question.replace('left', 'right') };
  assert.equal([...long.question].slice(0, 40).join(''), [...twin.question].slice(0, 40).join(''));
  assert.equal(helperMatch(mcodeAskExpect([long], 0), screenOf(askPanel([long], 0))), true);
  assert.equal(helperMatch(mcodeAskExpect([long], 0), screenOf(askPanel([twin], 0))), false);
  // A question that wraps over two rows still matches.
  const wrapped = screenOf(askPanel([long], 0)).replace(' on the left table?', '').replace(/(│ Synthetic: which fruit goes in the large bowl[^\n]*)/,
    (line) => `${line}\n   │ ${'on the left table?'.padEnd(68)} │`);
  assert.equal(helperMatch(mcodeAskExpect([long], 0), wrapped), true);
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

// `askAtMs`: the time of the last ask_user call that the hook saved (`<id>.ask.json`), or null for none.
async function records(t, { askAtMs = 1, ...fields } = {}) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-console-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await writeFile(path.join(dir, `${ID}.json`), JSON.stringify({ ...RECORD, ...fields }), { mode: 0o600 });
  if (askAtMs !== null) await writeFile(path.join(dir, `${ID}.ask.json`), JSON.stringify({ askAtMs }), { mode: 0o600 });
  return dir;
}
const outcome = (fields) => ({ ok: false, reason: '', typed: false, complete: false, after: null, ...fields });

test('a question answer maps the helper outcome to the kitty results, and a missing target types nothing', async (t) => {
  const recordsDir = await records(t);
  const inputs = [];
  const answer = (result, items = [{ selected: ['Kiwi'] }], dir = recordsDir) => answerMcodeInConsole({ recordsDir: dir, id: ID, questions: [fruit], items,
    requestAtMs: 1000, run: async (input) => { inputs.push(input); return outcome(result); } });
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

const bashApproval = { kind: 'tool', title: 'Allow bash?', display: [{ label: 'Tool', text: 'bash', mono: true }, { label: 'Command', text: 'ls -la', mono: true }], note: false };

test('an approval allows with 2 and Enter on its confirm step, or denies with Esc, never types 1, and only while the record waits', async (t) => {
  const recordsDir = await records(t, { state: 'question', event: 'PreToolUse' });
  const approval = bashApproval;
  const inputs = [];
  const approve = (decision, result = { ok: true, typed: true, complete: true, after: 'gone' }, dir = recordsDir) => approveMcodeInConsole({ recordsDir: dir, id: ID,
    approval, decision, requestAtMs: Number.MAX_SAFE_INTEGER, run: async (input) => { inputs.push(input); return outcome(result); } });
  assert.equal(await approve('allow'), true);
  assert.equal(await approve('deny'), true);
  assert.deepEqual(inputs.map((input) => input.keys), [[{ text: '2' }, { check: mcodeSaveRuleExpect('bash'), done: inputs[0].keys[1].done }, { key: 'enter' }],
    [{ key: 'escape' }]]);
  assert.deepEqual(inputs[0].expect, mcodeApprovalExpect('bash', command('ls -la')));
  assert.deepEqual(inputs[1].expect, mcodeApprovalExpect('bash', command('ls -la'), { always: false }));
  // The confirm step did not show after 2 and the dialog did not leave: a key went out, so unknown.
  assert.equal(await approve('allow', { typed: true, reason: 'check' }), MCODE_UNKNOWN);
  assert.equal(await approve('allow', { typed: true, complete: true, after: 'same' }), MCODE_UNKNOWN);
  assert.equal(await approve('allow', { reason: 'no-match' }), false);
  assert.equal(await approve('always'), false);
  assert.equal(await approve('allow', undefined, await records(t, { state: 'working', event: 'PostToolUse' })), null);
  assert.equal(inputs.length, 5);
  assert.ok(inputs.every((input) => !JSON.stringify(input.keys).includes('"text":"1"')));
  // A card with no Command or File text runs no helper.
  for (const decision of ['allow', 'deny']) {
    assert.equal(await approveMcodeInConsole({ recordsDir, id: ID, approval: { ...approval, display: [approval.display[0]] }, decision,
      requestAtMs: Number.MAX_SAFE_INTEGER, run: async (input) => { inputs.push(input); return outcome({}); } }), false);
  }
  assert.equal(inputs.length, 5);
});

test('a question answer refuses an ask_user call newer than its request, no saved call, or no request time (R4)', async (t) => {
  // Request A opened at 1000; the ask_user hook of request B saved its time at 2000, but its POST failed.
  const recordsDir = await records(t, { askAtMs: 2000 });
  const inputs = [];
  const run = async (input) => { inputs.push(input); return outcome({ ok: true, typed: true, complete: true, after: 'gone' }); };
  const answer = (dir, requestAtMs) => answerMcodeInConsole({ recordsDir: dir, id: ID, questions: [fruit], items: [{ selected: ['Kiwi'] }], requestAtMs, run });
  for (const requestAtMs of [1000, undefined]) assert.equal(await answer(recordsDir, requestAtMs), null);
  assert.equal(await answer(await records(t, { askAtMs: null }), 1000), null);
  assert.equal(inputs.length, 0);
  assert.equal(await answer(recordsDir, 2000), true);
  // The ask_user tool ends the turn: the Stop record after the request does not refuse the answer.
  assert.equal(await answer(await records(t, { askAtMs: 900, state: 'done', stateAtMs: 1500 }), 1000), true);
});

test('second approval, same tool, wait POST lost: the Allow of the first card runs no helper', async (t) => {
  // Request A opened at 1000. Hook B wrote its record at 2000, but its wait POST failed, so the dialog on screen is B's.
  const recordsDir = await records(t, { state: 'question', event: 'PreToolUse', stateAtMs: 2000 });
  const approval = bashApproval;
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
