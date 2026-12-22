import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { appendFile, mkdtemp, readFile, rm, stat, truncate, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fitChatTurns, parseClaudeChat, readClaudeChat, validChatReply } from '../src/claude-chat.mjs';

const at = (second) => `2026-11-01T00:00:${String(second).padStart(2, '0')}.000Z`;
const atMs = (second) => Date.parse(at(second));
const jsonl = (records) => records.map((record) => JSON.stringify(record)).join('\n') + '\n';

async function fixture(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-claude-chat-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return { dir, file: path.join(dir, 'synthetic.jsonl') };
}

test('the reader builds the contract turns from one transcript and drops every other record kind', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'One made-up prompt.' } },
    { type: 'assistant', isSidechain: true, timestamp: at(2), message: { id: 'side', content: [{ type: 'text', text: 'SIDECHATMARK' }] } },
    { type: 'assistant', timestamp: at(3), message: { id: 'm1', content: [{ type: 'thinking', thinking: 'THINKMARK' }, { type: 'text', text: 'First part.' }] } },
    { type: 'assistant', timestamp: at(4), message: { id: 'm1', content: [{ type: 'text', text: 'Second part.' },
      { type: 'tool_use', name: 'Bash', input: { command: 'echo TOOLMARK' } }] } },
    { type: 'user', timestamp: at(5), toolUseResult: { stdout: 'RESULTMARK' }, message: { content: [{ type: 'tool_result', tool_use_id: 't1', content: 'RESULTMARK' }] } },
    { type: 'user', timestamp: at(6), message: { content: 'Two <system-reminder>REMINDERMARK</system-reminder> prompt.' } },
    { type: 'user', timestamp: at(7), message: { content: '<system-reminder>ALONEMARK</system-reminder>' } },
    { type: 'user', timestamp: at(8), message: { content: [{ type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'IMAGEMARK' } }] } },
    { type: 'user', timestamp: at(9), isCompactSummary: true, message: { content: 'SUMMARYMARK' } },
    { type: 'user', timestamp: at(10), message: { content: '<command-name>/clear</command-name>\n<local-command-stdout>COMMANDMARK</local-command-stdout>' } },
    { type: 'attachment', timestamp: at(11), attachment: { type: 'queued_command', origin: { kind: 'peer', name: 'Phone', body: 'Busy peer body.' } } },
    { type: 'user', timestamp: at(12), isMeta: true, origin: { kind: 'peer', name: 'Desk', body: 'Idle peer body.' }, message: { content: 'envelope' } },
    { type: 'assistant', timestamp: at(13), message: { id: 'm2', content: [{ type: 'text', text: 'Sending now.' },
      { type: 'tool_use', name: 'SendMessage', input: { to: 'Phone-7a [c6e30c]', message: 'Phone send body.' } },
      { type: 'tool_use', name: 'SendMessage', input: { to: 'asb-main', message: 'MAINMARK' } }] } },
  ]));
  const reply = await readClaudeChat(file);
  assert.deepEqual(reply, { turns: [
    { role: 'user', text: 'One made-up prompt.', atMs: atMs(1), cut: false },
    { role: 'assistant', text: 'First part.\n\nSecond part.', atMs: atMs(3), cut: false },
    { role: 'user', text: 'Two  prompt.', atMs: atMs(6), cut: false },
    { role: 'peer', name: 'Phone', text: 'Busy peer body.', atMs: atMs(11), cut: false, fromPhone: true },
    { role: 'peer', name: 'Desk', text: 'Idle peer body.', atMs: atMs(12), cut: false },
    { role: 'assistant', text: 'Sending now.', atMs: atMs(13), cut: false },
    { role: 'assistant', text: 'Phone send body.', atMs: atMs(13), cut: false },
  ], more: false });
  const text = JSON.stringify(reply);
  for (const marker of ['SIDECHATMARK', 'THINKMARK', 'TOOLMARK', 'RESULTMARK', 'REMINDERMARK', 'ALONEMARK', 'IMAGEMARK',
    'SUMMARYMARK', 'COMMANDMARK', 'MAINMARK', 'Bash', 'tool_use', 'tool_result']) assert.ok(!text.includes(marker), marker);
});

test('the reader keeps only the newest turns of the limit and sets more when older turns exist', async (t) => {
  const { file } = await fixture(t);
  const records = [];
  for (let n = 1; n <= 40; n++) records.push({ type: 'user', timestamp: at(n), message: { content: `Prompt ${n}.` } });
  await writeFile(file, jsonl(records));
  const { older, ...one } = await readClaudeChat(file, { limit: 1 });
  assert.ok(older);
  assert.deepEqual(one, { turns: [{ role: 'user', text: 'Prompt 40.', atMs: atMs(40), cut: false }], more: true });
  const newest = await readClaudeChat(file, { limit: 30 });
  assert.deepEqual(newest.turns.map((turn) => turn.text), Array.from({ length: 30 }, (_, i) => `Prompt ${i + 11}.`));
  assert.equal(newest.more, true);
  await writeFile(file, jsonl(records.slice(0, 3)));
  assert.deepEqual(await readClaudeChat(file), { turns: records.slice(0, 3).map((record, n) => ({ role: 'user', text: `Prompt ${n + 1}.`, atMs: atMs(n + 1), cut: false })),
    more: false });
});

test('a prompt above 2000 code points has cut true and exactly 2000 code points', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([{ type: 'user', timestamp: at(1), message: { content: `${'𝄞'.repeat(1999)} tail` } },
    { type: 'user', timestamp: at(2), message: { content: `${'a'.repeat(2000)}` } },
    { type: 'user', timestamp: at(3), message: { content: `${'b'.repeat(1999)}` } }]));
  const reply = await readClaudeChat(file);
  assert.deepEqual(reply.turns.map((turn) => [turn.cut, [...turn.text].length]), [[true, 2000], [false, 2000], [false, 1999]]);
  assert.ok(reply.turns[0].text.endsWith('…'));
});

test('the reply stays under 256 KiB of JSON and drops the oldest turns with more true', async (t) => {
  const { file } = await fixture(t);
  // 2,000 control characters are 12 KB each in JSON, so 30 turns exceed the cap.
  const records = [];
  for (let n = 1; n <= 30; n++) records.push({ type: 'user', timestamp: at(n), message: { content: `\u0001`.repeat(2_000) } });
  await writeFile(file, jsonl(records));
  const reply = await readClaudeChat(file);
  assert.equal(reply.more, true);
  assert.ok(reply.turns.length >= 1 && reply.turns.length < 30);
  assert.ok(Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), ...reply })) <= 256 * 1024);
  assert.equal(reply.turns.at(-1).atMs, atMs(30));
  assert.equal(reply.turns.at(-1).cut, false);
  // The measure is the one of the reader, so a fitted list keeps every turn when the cap allows it.
  const measure = (turns, more) => Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), turns, more }));
  const small = Array.from({ length: 30 }, (_, n) => ({ role: 'user', text: 'short', atMs: n, cut: false }));
  assert.deepEqual(fitChatTurns(small, false, measure), { turns: small, more: false });
});

test('a transcript above 8 MiB keeps the more flag and does not expose filler', async (t) => {
  const { file } = await fixture(t);
  const filler = Array.from({ length: 12_000 }, (_, n) => ({ type: 'file-history-snapshot', snapshot: { n, blob: `OLDESTMARKER${n}`.padEnd(1000, '.') } }));
  await writeFile(file, jsonl(filler.concat([{ type: 'user', timestamp: at(2), message: { content: 'Newest prompt.' } },
    { type: 'assistant', timestamp: at(3), message: { id: 'm9', content: [{ type: 'text', text: 'Newest reply.' }] } }])));
  const { size } = await stat(file);
  assert.ok(size > 8 * 1024 * 1024, String(size));
  const reply = await readClaudeChat(file);
  assert.equal(reply.more, true);
  assert.deepEqual(reply.turns.at(-2), { role: 'user', text: 'Newest prompt.', atMs: atMs(2), cut: false });
  assert.equal(reply.turns.at(-1).text, 'Newest reply.');
  assert.ok(!JSON.stringify(reply).includes('OLDESTMARKER'));
  assert.equal(reply.turns.length, 2);
});

test('the reader caches no text between reads', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([{ type: 'user', timestamp: at(1), message: { content: 'First read.' } }]));
  assert.equal((await readClaudeChat(file)).turns[0].text, 'First read.');
  await writeFile(file, jsonl([{ type: 'user', timestamp: at(1), message: { content: 'Second read.' } }]));
  assert.equal((await readClaudeChat(file)).turns[0].text, 'Second read.');
  assert.deepEqual(parseClaudeChat('not json\n\n'), []);
});

test('a record that makes no turn does not end the assistant group of one message.id', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'assistant', timestamp: at(1), message: { id: 'm1', content: [{ type: 'text', text: 'A' }] } },
    { type: 'user', timestamp: at(2), message: { content: [{ type: 'tool_result', tool_use_id: 't1', content: 'RESULTMARK' }] } },
    { type: 'attachment', timestamp: at(3), attachment: { type: 'hook_success', hookName: 'HOOKMARK' } },
    { type: 'user', timestamp: at(4), isMeta: true, message: { content: 'METAMARK' } },
    { type: 'assistant', timestamp: at(5), message: { id: 'm1', content: [{ type: 'text', text: 'B' },
      { type: 'tool_use', name: 'SendMessage', input: { to: 'Phone', message: 'Send body.' } }] } },
  ]));
  const reply = await readClaudeChat(file);
  assert.deepEqual(reply, { turns: [
    { role: 'assistant', text: 'A\n\nB', atMs: atMs(1), cut: false },
    { role: 'assistant', text: 'Send body.', atMs: atMs(1), cut: false },
  ], more: false });
  const text = JSON.stringify(reply);
  for (const marker of ['RESULTMARK', 'HOOKMARK', 'METAMARK']) assert.ok(!text.includes(marker), marker);
});

test('a sidechain record makes no turn in any shape', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'Main prompt.' } },
    { type: 'user', isSidechain: true, timestamp: at(2), origin: { kind: 'peer', name: 'Phone', body: 'SIDEPEERMARK' }, message: { content: 'x' } },
    { type: 'attachment', isSidechain: true, timestamp: at(3), attachment: { type: 'queued_command', origin: { kind: 'peer', name: 'Desk', body: 'SIDEATTACHMARK' } } },
    { type: 'assistant', isSidechain: true, timestamp: at(4), message: { id: 'side', content: [{ type: 'text', text: 'SIDECHATMARK' }] } },
    { type: 'assistant', timestamp: at(5), message: { id: 'm1', content: [{ type: 'text', text: 'Main reply.' }] } },
  ]));
  const reply = await readClaudeChat(file);
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [['user', 'Main prompt.'], ['assistant', 'Main reply.']]);
  assert.ok(!JSON.stringify(reply).includes('SIDE'));
});

test('only typed prompts are user turns: origins, skipped tags, and older-shape peer envelopes', async (t) => {
  const { file } = await fixture(t);
  const envelope = (attributes, body) => `<cross-session-message ${attributes}>\n${body}\n</cross-session-message>`;
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), origin: { kind: 'human' }, message: { content: 'Typed human prompt.' } },
    { type: 'user', timestamp: at(2), message: { content: 'Typed older prompt.' } },
    { type: 'user', timestamp: at(3), origin: { kind: 'human' }, message: { content: '<pasted_content>[Image #1]</pasted_content>' } },
    { type: 'user', timestamp: at(4), origin: { kind: 'task-notification' }, message: { content: '<task-notification>TASKMARK</task-notification>' } },
    { type: 'user', timestamp: at(5), origin: { kind: 'task-notification' }, message: { content: '<scheduled-task>SCHEDULEDMARK</scheduled-task>' } },
    { type: 'user', timestamp: at(6), origin: { kind: 'plugin' }, message: { content: '<command-message>PLUGINMARK</command-message>' } },
    { type: 'user', timestamp: at(7), origin: { kind: 'human' }, message: { content: '<bash-input>BASHTYPEMARK</bash-input>' } },
    { type: 'user', timestamp: at(8), origin: { kind: 'human' }, message: { content: '<command-name>/compact</command-name> COMMANDTYPEMARK' } },
    { type: 'user', timestamp: at(9), message: { content: '<side-sessions-event>SIDEEVENTMARK</side-sessions-event>' } },
    { type: 'user', timestamp: at(10), message: { content: '<local-command-stdout>STDOUTTYPEMARK</local-command-stdout>' } },
    { type: 'user', timestamp: at(11), origin: { kind: 'something-else' }, message: { content: 'UNKNOWNORIGINMARK' } },
    { type: 'user', timestamp: at(12), message: { content: envelope('from="agent:abc" from-name="Desk Peer" from-session="abc"', 'ENVELOPEBODYMARK') } },
    { type: 'user', timestamp: at(13), message: { content: envelope('from-session="abc"', 'NONAMEMARK') } },
  ]));
  const reply = await readClaudeChat(file);
  assert.deepEqual(reply, { turns: [
    { role: 'user', text: 'Typed human prompt.', atMs: atMs(1), cut: false },
    { role: 'user', text: 'Typed older prompt.', atMs: atMs(2), cut: false },
    { role: 'user', text: '<pasted_content>[Image #1]</pasted_content>', atMs: atMs(3), cut: false },
    { role: 'peer', name: 'Desk Peer', text: 'ENVELOPEBODYMARK', atMs: atMs(12), cut: false },
  ], more: false });
  const text = JSON.stringify(reply);
  for (const marker of ['TASKMARK', 'SCHEDULEDMARK', 'PLUGINMARK', 'BASHTYPEMARK', 'COMMANDTYPEMARK', 'SIDEEVENTMARK',
    'STDOUTTYPEMARK', 'UNKNOWNORIGINMARK', 'NONAMEMARK', 'from-session', 'from-name', 'cross-session-message']) {
    assert.ok(!text.includes(marker), marker);
  }
});

// Contract T: the tool items of one made-up transcript, with every label rule and the four states.
test('with tools the reply adds one short item per tool call, its name, its label, its state, and never its record', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'Made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'b1', name: 'Bash', input: { command: 'echo COMMANDMARK', description: 'List the made-up folder' } },
      { type: 'tool_use', id: 'b2', name: 'Bash', input: { command: 'echo NO-DESCRIPTION' } }] } },
    { type: 'user', timestamp: at(3), message: { content: [
      { type: 'tool_result', tool_use_id: 'b1', content: 'RESULTMARK' },
      { type: 'tool_result', tool_use_id: 'b2', content: 'RESULTMARK', is_error: true }] } },
    { type: 'assistant', timestamp: at(4), message: { id: 'm2', content: [
      { type: 'tool_use', id: 'r1', name: 'Read', input: { file_path: '/home/made-up/work/notes.txt' } },
      { type: 'tool_use', id: 'e1', name: 'Edit', input: { file_path: '/srv/app/src/main.mjs', old_string: 'OLDMARK', new_string: 'NEWMARK' } },
      { type: 'tool_use', id: 'w1', name: 'Write', input: { file_path: 'relative/out.txt', content: 'CONTENTMARK' } },
      { type: 'tool_use', id: 'n1', name: 'NotebookEdit', input: { notebook_path: '/tmp/a/b/book.ipynb' } },
      { type: 'tool_use', id: 'g1', name: 'Grep', input: { pattern: 'search-term', path: '/srv' } },
      { type: 'tool_use', id: 'gl1', name: 'Glob', input: { pattern: '**/*.mjs' } },
      { type: 'tool_use', id: 'a1', name: 'Agent', input: { description: 'Review the made-up change', prompt: 'PROMPTMARK' } },
      { type: 'tool_use', id: 't1', name: 'Task', input: { description: 'Made-up task agent' } },
      { type: 'tool_use', id: 'wf1', name: 'WebFetch', input: { url: 'https://docs.example.com/path?q=1', prompt: 'FETCHMARK' } },
      { type: 'tool_use', id: 'wf2', name: 'WebFetch', input: { url: 'not a url' } },
      { type: 'tool_use', id: 'ws1', name: 'WebSearch', input: { query: 'made-up query' } },
      { type: 'tool_use', id: 's1', name: 'Skill', input: { skill: 'made-up-skill' } },
      { type: 'tool_use', id: 'sm1', name: 'SendMessage', input: { to: 'asb-main', message: 'SENDMARK' } },
      { type: 'tool_use', id: 'mcp1', name: 'mcp__ccd_turn__wrap_up', input: { recap: 'RECAPMARK' } }] } },
    { type: 'user', timestamp: at(5), message: { content: [{ type: 'tool_result', tool_use_id: 'r1', content: 'READMARK' }] } },
    { type: 'assistant', timestamp: at(6), message: { id: 'm3', content: [
      { type: 'tool_use', id: 'run1', name: 'Bash', input: { description: 'Still running' } }] } },
  ].flatMap((record) => record.message?.id === 'm2'
    // Two runs, so neither is over 12: a text turn between them makes no difference to the items.
    ? [{ ...record, message: { ...record.message, id: 'm2a', content: record.message.content.slice(0, 7) } },
      { type: 'assistant', timestamp: at(4), message: { id: 'm2b', content: [{ type: 'text', text: 'Middle answer.' }] } },
      { ...record, message: { ...record.message, id: 'm2c', content: record.message.content.slice(7) } }]
    : [record])));
  const reply = await readClaudeChat(file, { tools: true });
  assert.deepEqual(reply.turns.filter((turn) => turn.role !== 'assistant').map((turn) => [turn.role, turn.name ?? turn.text, turn.label, turn.state]), [
    ['user', 'Made-up task.', undefined, undefined],
    ['tool', 'Bash', 'List the made-up folder', 'done'],
    ['tool', 'Bash', '', 'failed'],
    ['tool', 'Read', 'work/notes.txt', 'done'],
    // No new prompt follows these calls, only a tool_result and another assistant record: the old rule said stopped here.
    ['tool', 'Edit', 'src/main.mjs', 'running'],
    ['tool', 'Write', 'relative/out.txt', 'running'],
    ['tool', 'NotebookEdit', 'b/book.ipynb', 'running'],
    ['tool', 'Grep', 'search-term', 'running'],
    ['tool', 'Glob', '**/*.mjs', 'running'],
    ['tool', 'Agent', 'Review the made-up change', 'running'],
    ['tool', 'Task', 'Made-up task agent', 'running'],
    ['tool', 'WebFetch', 'docs.example.com', 'running'],
    ['tool', 'WebFetch', '', 'running'],
    ['tool', 'WebSearch', 'made-up query', 'running'],
    ['tool', 'Skill', 'made-up-skill', 'running'],
    ['tool', 'SendMessage', 'asb-main', 'running'],
    ['tool', 'wrap_up', '', 'running'],
    ['tool', 'Bash', 'Still running', 'running'],
  ]);
  // No command, prompt, content, old or new value, URL, or result text is in the reply; no text turn for the tool records.
  const text = JSON.stringify(reply);
  for (const marker of ['COMMANDMARK', 'NO-DESCRIPTION', 'RESULTMARK', 'OLDMARK', 'NEWMARK', 'CONTENTMARK', 'PROMPTMARK',
    'FETCHMARK', 'SENDMARK', 'RECAPMARK', 'READMARK', 'echo ', 'not a url', 'docs.example.com/path']) assert.ok(!text.includes(marker), marker);
  assert.deepEqual(reply.turns.filter((turn) => turn.role === 'assistant').map((turn) => turn.text), ['Middle answer.']);
});

// A tool_use without a result is stopped only after a new prompt, not after a tool_result or a parallel call of the same reply.
const toolStates = async (file) => (await readClaudeChat(file, { tools: true })).turns
  .filter((turn) => turn.role === 'tool').map((turn) => turn.state);

test('two parallel calls of one reply: the first result leaves the other call running without a new prompt', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'A made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'p1', name: 'Bash', input: { description: 'First call' } }] } },
    { type: 'assistant', timestamp: at(3), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'p2', name: 'Bash', input: { description: 'Second call' } }] } },
    { type: 'user', timestamp: at(4), message: { content: [{ type: 'tool_result', tool_use_id: 'p1', content: 'RESULTMARK' }] } },
  ]));
  assert.deepEqual(await toolStates(file), ['done', 'running']);
});

test('two parallel calls of one reply: a new human prompt later makes the unreported call stopped', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'A made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'p1', name: 'Bash', input: { description: 'First call' } },
      { type: 'tool_use', id: 'p2', name: 'Bash', input: { description: 'Second call' } }] } },
    { type: 'user', timestamp: at(3), message: { content: [{ type: 'tool_result', tool_use_id: 'p1', content: 'RESULTMARK' }] } },
    { type: 'user', timestamp: at(4), message: { content: 'A new made-up prompt.' } },
  ]));
  assert.deepEqual(await toolStates(file), ['done', 'stopped']);
});

test('a later assistant text of the same reply is no new prompt, so its tool call still runs', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'A made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'p1', name: 'Read', input: { file_path: '/work/a.txt' } }] } },
    { type: 'assistant', timestamp: at(3), message: { id: 'm2', content: [
      { type: 'text', text: 'A made-up answer.' }] } },
  ]));
  assert.deepEqual(await toolStates(file), ['running']);
});

test('a background Agent call with no result runs while later calls and results of other calls come in', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'A made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'a1', name: 'Agent', input: { description: 'Made-up background agent' } }] } },
    { type: 'assistant', timestamp: at(3), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'b1', name: 'Bash', input: { description: 'Another call' } }] } },
    { type: 'user', timestamp: at(4), message: { content: [{ type: 'tool_result', tool_use_id: 'b1', content: 'RESULTMARK' }] } },
    { type: 'assistant', timestamp: at(5), message: { id: 'm3', content: [
      { type: 'text', text: 'A made-up answer.' }] } },
  ]));
  assert.deepEqual(await toolStates(file), ['running', 'done']);
});

test('a tool call with no result is stopped after an idle peer message turn', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'A made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'p1', name: 'Bash', input: { description: 'A made-up call' } }] } },
    { type: 'user', timestamp: at(3), origin: { kind: 'peer', name: 'Desk', body: 'A made-up peer body.' }, message: { content: 'A made-up peer body.' } },
  ]));
  assert.deepEqual(await toolStates(file), ['stopped']);
});

test('a queued peer message while the session works leaves the call running; a later typed prompt stops it', async (t) => {
  const { file } = await fixture(t);
  const records = [
    { type: 'user', timestamp: at(1), message: { content: 'A made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'q1', name: 'Bash', input: { description: 'A made-up call' } }] } },
    { type: 'attachment', timestamp: at(3), attachment: { type: 'queued_command', origin: { kind: 'peer', name: 'Phone', body: 'A made-up phone body.' } } },
  ];
  await writeFile(file, jsonl(records));
  assert.deepEqual(await toolStates(file), ['running']);
  await writeFile(file, jsonl([...records, { type: 'user', timestamp: at(4), message: { content: 'A made-up new prompt.' } }]));
  assert.deepEqual(await toolStates(file), ['stopped']);
});

test('the tool label removes system reminders, keeps the first line, drops control characters, and cuts to 120 code points', async (t) => {
  const { file } = await fixture(t);
  const description = `<system-reminder>REMINDERMARK</system-reminder>First line\u0007\nSecond line`;
  await writeFile(file, jsonl([
    { type: 'assistant', timestamp: at(1), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'a1', name: 'Bash', input: { description } },
      { type: 'tool_use', id: 'a2', name: 'Bash', input: { description: `${'x'.repeat(119)}\nTAILMARK` } },
      { type: 'tool_use', id: 'a3', name: 'Bash', input: { description: '𝄞'.repeat(200) } }] } },
    { type: 'user', timestamp: at(2), message: { content: [
      ...['a1', 'a2', 'a3'].map((tool_use_id) => ({ type: 'tool_result', tool_use_id, content: 'ok' }))] } },
  ]));
  const items = (await readClaudeChat(file, { tools: true })).turns;
  assert.deepEqual(items.map((item) => item.label).slice(0, 2), ['First line', 'x'.repeat(119)]);
  assert.equal([...items[2].label].length, 120);
  assert.equal(items[2].label.endsWith('…'), false);
});

test('without tools the reply is exactly the P1 reply of a transcript that has tool calls, and the flag makes no item without it', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'A made-up prompt.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [{ type: 'text', text: 'A made-up reply.' },
      { type: 'tool_use', id: 'b1', name: 'Bash', input: { command: 'echo TOOLMARK', description: 'A made-up command' } }] } },
    { type: 'user', timestamp: at(3), message: { content: [{ type: 'tool_result', tool_use_id: 'b1', content: 'RESULTMARK' }] } },
  ]));
  const old = await readClaudeChat(file);
  assert.deepEqual(old, { turns: [
    { role: 'user', text: 'A made-up prompt.', atMs: atMs(1), cut: false },
    { role: 'assistant', text: 'A made-up reply.', atMs: atMs(2), cut: false },
  ], more: false });
  assert.deepEqual(await readClaudeChat(file, { tools: false }), old);
  assert.equal(JSON.stringify(await readClaudeChat(file, { tools: false })), JSON.stringify(old));
});

test('tool items are not text turns: the limit counts text turns only', async (t) => {
  const { file } = await fixture(t);
  const records = [];
  for (let n = 1; n <= 35; n++) {
    records.push({ type: 'assistant', timestamp: at(n % 60), message: { id: `m${n}`, content: [
      { type: 'tool_use', id: `t${n}`, name: 'Read', input: { file_path: `/work/f${n}.txt` } },
      ...(n % 5 === 0 ? [{ type: 'text', text: `Answer ${n}.` }] : [])] } });
    records.push({ type: 'user', timestamp: at(n % 60), message: { content: [{ type: 'tool_result', tool_use_id: `t${n}`, content: 'ok' }] } });
  }
  await writeFile(file, jsonl(records));
  const reply = await readClaudeChat(file, { tools: true, limit: 3 });
  assert.deepEqual(reply.turns.filter((turn) => turn.role !== 'tool').map((turn) => turn.text), ['Answer 25.', 'Answer 30.', 'Answer 35.']);
  assert.equal(reply.more, true);
  // The tool items from the first kept text turn on stay; the older ones are gone.
  assert.equal(reply.turns.filter((turn) => turn.role === 'tool').length, 10);
});

test('at most 40 tool items stay, the newest kept', async (t) => {
  const { file } = await fixture(t);
  const records = [];
  // Five runs of 10 tools, a text turn between, so no run is collapsed.
  for (let n = 1; n <= 50; n++) {
    records.push({ type: 'assistant', timestamp: at(n % 60), message: { id: `m${n}`, content: [
      { type: 'tool_use', id: `t${n}`, name: 'Read', input: { file_path: `/work/f${n}.txt` } },
      ...(n % 10 === 0 ? [{ type: 'text', text: `Answer ${n}.` }] : [])] } });
    records.push({ type: 'user', timestamp: at(n % 60), message: { content: [{ type: 'tool_result', tool_use_id: `t${n}`, content: 'ok' }] } });
  }
  await writeFile(file, jsonl(records));
  const reply = await readClaudeChat(file, { tools: true });
  const tools = reply.turns.filter((turn) => turn.role === 'tool');
  assert.equal(tools.length, 40);
  assert.deepEqual(tools.map((turn) => turn.label), Array.from({ length: 40 }, (_, n) => `work/f${n + 11}.txt`));
});

test('a run of more than 12 tool items ends in one more item with the count of the rest of the run', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'Made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: Array.from({ length: 15 }, (_, n) =>
      ({ type: 'tool_use', id: `t${n}`, name: 'Read', input: { file_path: `/work/f${n}.txt` } })) } },
    { type: 'user', timestamp: at(3), message: { content: Array.from({ length: 15 }, (_, n) =>
      ({ type: 'tool_result', tool_use_id: `t${n}`, content: 'ok' })) } },
    { type: 'assistant', timestamp: at(4), message: { id: 'm2', content: [{ type: 'text', text: 'Made-up answer.' }] } },
  ]));
  const reply = await readClaudeChat(file, { tools: true });
  assert.deepEqual(reply.turns.map((turn) => turn.role), ['user', ...Array(12).fill('tool'), 'tool', 'assistant']);
  assert.deepEqual(reply.turns[13], { role: 'tool', more: 3 });
  // validChatReply takes the same reply.
  const body = { api: 1, threadId: 'x', more: false, turns: reply.turns };
  assert.deepEqual(validChatReply(body), body);
});

test('the 256 KiB cap drops tool items first, then the oldest text turns', async (t) => {
  const { file } = await fixture(t);
  const records = [];
  // 30 turns of 2000 control characters are 12 KB each in JSON, so the reply exceeds the cap (as the P1 test).
  for (let n = 1; n <= 30; n++) records.push({ type: 'user', timestamp: at(n % 60), message: { content: '\u0001'.repeat(2_000) } });
  records.push({ type: 'assistant', timestamp: at(1), message: { id: 'm-tools', content: Array.from({ length: 5 }, (_, n) =>
    ({ type: 'tool_use', id: `t${n}`, name: 'Read', input: { file_path: `/work/f${n}.txt` } })).concat([{ type: 'text', text: 'Newest answer.' }]) } });
  await writeFile(file, jsonl(records));
  const reply = await readClaudeChat(file, { tools: true });
  assert.ok(Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), ...reply })) <= 256 * 1024);
  // Every tool item is gone before an older text turn is dropped; the newest text turns and the answer stay.
  assert.equal(reply.turns.filter((turn) => turn.role === 'tool').length, 0);
  assert.equal(reply.turns.at(-1).text, 'Newest answer.');
  assert.ok(reply.turns.length > 1 && reply.turns.length < 31, String(reply.turns.length));
  assert.equal(reply.more, true);
  // validChatReply takes the fitted reply.
  const body = { api: 1, threadId: 'x', more: reply.more, turns: reply.turns };
  assert.deepEqual(validChatReply(body), body);
});

// Contract T: validChatReply takes every tool item shape and every old P1 reply, and refuses a bad one.
test('validChatReply takes the tool items and every old reply, and refuses a bad shape or a cap', () => {
  const tool = (extra = {}) => ({ role: 'tool', name: 'Bash', label: 'Made-up label', state: 'done', atMs: 1, ...extra });
  const ok = { api: 1, threadId: 'x', more: false, turns: [{ role: 'user', text: 'a', atMs: 1, cut: false },
    ...Array(12).fill(null).map((_, n) => ({ ...tool(), atMs: n })), { role: 'tool', more: 3 },
    { role: 'assistant', text: 'b', atMs: 2, cut: false }] };
  assert.deepEqual(validChatReply(ok), ok);
  for (const state of ['done', 'failed', 'running', 'stopped']) {
    const value = { ...ok, turns: [tool({ state })] };
    assert.deepEqual(validChatReply(value), value, state);
  }
  // The old P1 replies still pass, unchanged.
  const old = { api: 1, threadId: 'x', more: true, turns: [{ role: 'peer', name: 'Phone', text: 'c', atMs: 3, cut: false, fromPhone: true }] };
  assert.deepEqual(validChatReply(old), old);
  const bad = [
    { ...ok, turns: [tool({ state: 'pending' })] },
    { ...ok, turns: [tool({ extra: 1 })] },
    { ...ok, turns: [{ role: 'tool', name: 'Bash', label: 'l', state: 'done' }] },
    { ...ok, turns: [tool({ name: 'x'.repeat(65) })] },
    { ...ok, turns: [tool({ label: 'x'.repeat(121) })] },
    { ...ok, turns: [tool({ atMs: 'x' })] },
    { ...ok, turns: [{ role: 'tool', more: 0 }] },
    { ...ok, turns: [{ role: 'tool', more: 1.5 }] },
    { ...ok, turns: [{ role: 'tool', more: -2 }] },
    { ...ok, turns: [{ role: 'tool', more: 3, name: 'Bash', label: '', state: 'done', atMs: 1 }] },
    { ...ok, turns: [{ role: 'tool', more: 3, extra: 1 }] },
    { ...ok, turns: [...Array(13).fill(tool()), { role: 'tool', more: 2 }] },
    { ...ok, turns: [tool(), ...Array(13).fill(tool())] },
    { ...ok, turns: [...Array(41).fill(null).map((_, n) => ({ ...tool(), atMs: n })),
      ...Array.from({ length: 29 }, () => ({ role: 'user', text: 'a', atMs: 1, cut: false }))] },
    // A tool item does not count as a text turn: 30 text turns with a run of 10 tools stay valid.
    { ...ok, turns: [...Array.from({ length: 30 }, () => ({ role: 'user', text: 'a', atMs: 1, cut: false })),
      ...Array.from({ length: 10 }, (_, n) => ({ ...tool(), atMs: n }))], valid: true },
    { ...ok, turns: [...Array.from({ length: 31 }, () => ({ role: 'user', text: 'a', atMs: 1, cut: false }))] },
  ];
  for (const value of bad) {
    const { valid = false, ...rest } = value;
    if (valid) { assert.equal(validChatReply(rest).turns.length, 40); continue; }
    assert.equal(validChatReply(rest), null, JSON.stringify(rest).slice(0, 120));
  }
});

// Contract T: no secret-shaped value of a tool record is in the reply: not a Bash command, not a tool_result, not another input
// field. Each value is made up and looks like a key, but none is real.
test('a secret-shaped value in a Bash command, a tool_result, or another input field is never in the reply', async (t) => {
  const { file } = await fixture(t);
  const secret = (name) => `sk-${name}${'x'.repeat(40)}`;
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'Made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'b1', name: 'Bash', input: { command: `export TOKEN=${secret('COMMAND')}`, description: 'Set the made-up token' } },
      { type: 'tool_use', id: 'e1', name: 'Edit', input: { file_path: '/srv/app/env.txt', old_string: secret('OLD'), new_string: 'plain' } },
      { type: 'tool_use', id: 'r1', name: 'Read', input: { file_path: '/srv/app/keys.txt' } }] } },
    { type: 'user', timestamp: at(3), message: { content: [
      { type: 'tool_result', tool_use_id: 'b1', content: `line\n${secret('RESULT')}\nend` },
      { type: 'tool_result', tool_use_id: 'e1', content: 'ok' },
      { type: 'tool_result', tool_use_id: 'r1', content: secret('READ') }] } },
  ]));
  const reply = await readClaudeChat(file, { tools: true });
  const text = JSON.stringify(reply);
  for (const name of ['COMMAND', 'OLD', 'RESULT', 'READ']) assert.equal(text.includes(`sk-${name}`), false, name);
  assert.deepEqual(reply.turns.filter((turn) => turn.role === 'tool').map((turn) => [turn.name, turn.label, turn.state]), [
    ['Bash', 'Set the made-up token', 'done'], ['Edit', 'app/env.txt', 'done'], ['Read', 'app/keys.txt', 'done']]);
});

// The P1 heap check: after one reader call and a full GC, none of the made-up markers of the transcript is in the heap. A child
// process reads a made-up transcript with the markers, drops the reply, GCs, and writes a heap snapshot; this test scans the file.
test('after the reply no made-up marker of the transcript stays in the heap', async (t) => {
  const { dir, file } = await fixture(t);
  const markers = ['HEAPRESULTMARK', 'HEAPCOMMANDMARK', 'HEAPOLDMARK'];
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'Made-up task.' } },
    { type: 'assistant', timestamp: at(2), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'b1', name: 'Bash', input: { command: `echo ${markers[1]}`, description: 'Made-up command' } },
      { type: 'tool_use', id: 'e1', name: 'Edit', input: { file_path: '/srv/a.txt', old_string: markers[2], new_string: 'b' } }] } },
    { type: 'user', timestamp: at(3), message: { content: [
      { type: 'tool_result', tool_use_id: 'b1', content: markers[0] }, { type: 'tool_result', tool_use_id: 'e1', content: 'ok' }] } },
  ]));
  const snapshot = path.join(dir, 'heap.snapshot');
  const script = path.join(dir, 'heap-run.mjs');
  const reader = new URL('../src/claude-chat.mjs', import.meta.url).href;
  await writeFile(script, [
    `import v8 from 'node:v8';`,
    `import { readClaudeChat } from ${JSON.stringify(reader)};`,
    `let reply = await readClaudeChat(${JSON.stringify(file)}, { tools: true });`,
    `if (!reply.turns.length) throw new Error('no reply');`,
    `reply = null;`,
    `globalThis.gc(); globalThis.gc();`,
    `v8.writeHeapSnapshot(${JSON.stringify(snapshot)});`,
    `console.log('done');`,
  ].join('\n'));
  execFileSync(process.execPath, ['--expose-gc', script], { stdio: ['ignore', 'ignore', 'inherit'], env: { ...process.env, HOME: dir } });
  const heap = await readFile(snapshot, 'utf8');
  for (const marker of markers) assert.equal(heap.includes(marker), false, marker);
});

test('a sidechain tool_use gives no item, and the MCP short name and the name cut follow the contract', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    { type: 'user', timestamp: at(1), message: { content: 'Made-up task.' } },
    { type: 'assistant', isSidechain: true, timestamp: at(2), message: { id: 'side', content: [
      { type: 'tool_use', id: 's1', name: 'Bash', input: { command: 'echo SIDETOOLMARK', description: 'SIDELABELMARK' } }] } },
    { type: 'assistant', timestamp: at(3), message: { id: 'm1', content: [
      { type: 'tool_use', id: 'x1', name: `mcp__server__${'n'.repeat(80)}`, input: { anything: 'MCPINPUTMARK' } },
      { type: 'tool_use', id: 'x2', name: 'mcp__server__short', input: {} },
      { type: 'tool_use', id: 'x3', name: 'mcp__onlyserver', input: {} },
      { type: 'tool_use', id: 'x4', name: 'Unknown', input: { file_path: '/a/b.txt', description: 'IGNOREDMARK' } }] } },
    { type: 'user', timestamp: at(4), message: { content: ['x1', 'x2', 'x3', 'x4'].map((tool_use_id) =>
      ({ type: 'tool_result', tool_use_id, content: 'ok' })) } },
  ]));
  const items = (await readClaudeChat(file, { tools: true })).turns.filter((turn) => turn.role === 'tool');
  assert.deepEqual(items.map((item) => [item.name, item.label]), [
    ['n'.repeat(64), ''], ['short', ''], ['mcp__onlyserver', ''], ['Unknown', '']]);
  const text = JSON.stringify(items);
  for (const marker of ['SIDETOOLMARK', 'SIDELABELMARK', 'MCPINPUTMARK', 'IGNOREDMARK', '/a/b.txt']) assert.equal(text.includes(marker), false, marker);
});

test('the size cut measures the collapsed reply, so a run that fits only after collapse keeps all its items', async (t) => {
  const { file } = await fixture(t);
  // 40 tool items in one run with a big label each, plus text turns that fill the rest of the cap: the plain list is over 256 KiB,
  // the collapsed reply (12 items and one `more`) is not. A measure of the plain list would drop every tool before a text turn.
  const label = '\u0001'.repeat(120);
  const tools = Array.from({ length: 40 }, (_, n) => ({ role: 'tool', name: 'Bash', label, state: 'done', atMs: 1 }));
  const text = '\u0001'.repeat(2_000);
  const bytes = (turns) => Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), more: true, turns }));
  const collapsed = [...tools.slice(0, 12), { role: 'tool', more: 28 }];
  // The most text turns that fit with the collapsed run, and the least that does not fit with the plain run.
  let count = 0;
  while (bytes([...Array(count + 1).fill({ role: 'user', text, atMs: 1, cut: false }), ...collapsed]) <= 256 * 1024) count += 1;
  const textTurns = Array.from({ length: count }, () => ({ role: 'user', timestamp: at(1), message: { content: text } }));
  assert.ok(bytes([...textTurns.map((turn) => ({ role: 'user', text: turn.message.content, atMs: 1, cut: false })), ...tools]) > 256 * 1024,
    'the plain list is over the cap');
  const records = [...Array.from({ length: count }, () => ({ type: 'user', timestamp: at(1), message: { content: text } })),
    { type: 'assistant', timestamp: at(2), message: { id: 'm-tools', content: tools.map((item, n) =>
      ({ type: 'tool_use', id: `t${n}`, name: 'Bash', input: { command: 'hidden', description: label } })) } },
    { type: 'user', timestamp: at(3), message: { content: tools.map((item, n) => ({ type: 'tool_result', tool_use_id: `t${n}`, content: 'ok' })) } }];
  await writeFile(file, jsonl(records));
  const reply = await readClaudeChat(file, { tools: true });
  assert.ok(Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), ...reply })) <= 256 * 1024);
  // All 40 tools stay (13 items after the collapse), and no text turn was dropped before them.
  const items = reply.turns.filter((turn) => turn.role === 'tool');
  assert.equal(items.length, 13);
  assert.deepEqual(items.at(-1), { role: 'tool', more: 28 });
  assert.equal(reply.turns.length, count + 13);
});


test('Claude chat pages backwards, keeps tool states, and stops at the 300-turn boundary', async (t) => {
  const { file } = await fixture(t);
  const record = (n) => ({ type: 'user', timestamp: at(1), message: { content: `Turn ${n}` } });
  const turns = Array.from({ length: 75 }, (_, index) => record(index + 1));
  turns.splice(44, 0,
    { type: 'assistant', timestamp: at(1), message: { id: 'tools', content: [{ type: 'tool_use', id: 'a', name: 'Read', input: {} }] } },
    { type: 'user', timestamp: at(1), message: { content: [{ type: 'tool_result', tool_use_id: 'a', is_error: true }] } });
  await writeFile(file, jsonl(turns));
  const texts = (start, count) => Array.from({ length: count }, (_, index) => `Turn ${index + start}`);
  const first = await readClaudeChat(file, { tools: true });
  assert.deepEqual(first.turns.map(({ text }) => text), texts(46, 30));
  await appendFile(file, jsonl(Array.from({ length: 5 }, (_, index) => record(index + 76))));
  assert.deepEqual((await readClaudeChat(file)).turns.map(({ text }) => text), texts(51, 30));
  const second = await readClaudeChat(file, { before: first.older, tools: true });
  assert.deepEqual(second.turns.filter(({ role }) => role !== 'tool').map(({ text }) => text), texts(16, 30));
  assert.deepEqual(second.turns.filter(({ role }) => role === 'tool').map(({ state }) => state), ['failed']);
  assert.deepEqual((await readClaudeChat(file, { before: first.older })).turns.map(({ text }) => text), texts(16, 30));
  const third = await readClaudeChat(file, { before: second.older, tools: true });
  assert.deepEqual(third.turns.map(({ text }) => text), texts(1, 15));
  assert.equal(third.older, undefined);
  await assert.rejects(readClaudeChat(file, { before: 'bad' }), /Invalid chat cursor\./);
  // The anchor still exists, but the issued byte range is shorter.
  await truncate(file, Buffer.byteLength(jsonl(turns.slice(0, 60))));
  await assert.rejects(readClaudeChat(file, { before: first.older }), /Invalid chat cursor\./);
  await writeFile(file, jsonl(Array.from({ length: 325 }, (_, index) => record(index + 1))));
  const all = [];
  let before;
  do {
    const page = await readClaudeChat(file, { before });
    all.unshift(...page.turns.map(({ text }) => text));
    before = page.older;
  } while (before);
  assert.deepEqual(all, texts(26, 300));
});
