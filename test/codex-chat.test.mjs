import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { MAX_REPLY_BYTES, validChatReply } from '../src/claude-chat.mjs';
import { getCodexChatStats, parseCodexChat, readCodexChat } from '../src/codex-chat.mjs';

const at = (second) => `2026-11-01T00:00:${String(second).padStart(2, '0')}.000Z`;
const atMs = (second) => Date.parse(at(second));
const event = (timestamp, payload) => ({ type: 'event_msg', timestamp, payload });
const jsonl = (records) => records.map((record) => JSON.stringify(record)).join('\n') + '\n';
const assertValid = (reply) => {
  const checked = validChatReply({ api: 1, threadId: 'codex-thread-1', ...reply });
  assert.ok(checked, 'reply must satisfy validChatReply');
  return checked;
};

async function fixture(t, name = 'synthetic.jsonl') {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-codex-chat-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return { dir, file: path.join(dir, name) };
}

test('user, assistant, and joined assistant turns stay in order with atMs and bad timestamps become 0', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: 'First prompt.' }),
    event(at(2), { type: 'agent_message', message: 'Part one.' }),
    event(at(3), { type: 'token_count', total: 100 }),
    event(at(4), { type: 'agent_message', message: '' }),
    event(at(5), { type: 'agent_message', message: 'Part two.' }),
    event('not-a-timestamp', { type: 'user_message', message: 'Bad time prompt.' }),
    event(null, { type: 'agent_message', message: 'Bad time reply.' }),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply, {
    turns: [
      { role: 'user', text: 'First prompt.', atMs: atMs(1), cut: false },
      { role: 'assistant', text: 'Part one.\n\nPart two.', atMs: atMs(2), cut: false },
      { role: 'user', text: 'Bad time prompt.', atMs: 0, cut: false },
      { role: 'assistant', text: 'Bad time reply.', atMs: 0, cut: false },
    ],
    more: false,
  });
});

test('peer headers with name, inputId, sessionId only, fake header, and 200-code-point name cut to 128', async (t) => {
  const { file } = await fixture(t);
  const longName = '𝄞'.repeat(200);
  const namedHeader = '[ASB Bridge peer message from Desk Peer, sessionId ses-1. Reply with send_message.]';
  const inputIdHeader = '[ASB Bridge peer message inp_42 from Build Bot, sessionId ses-2. Reply with send_message.]';
  const unnamedHeader = '[ASB Bridge peer message from sessionId ses-3. Reply with send_message.]';
  const longNameHeader = `[ASB Bridge peer message from ${longName}, sessionId ses-4. Reply with send_message.]`;
  const fakeHeader = '[ASB Bridge peer message not-a-valid-header]';
  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: `${namedHeader}\nHello from desk.` }),
    event(at(2), { type: 'user_message', message: `${inputIdHeader}\nLine one.\nLine two.` }),
    event(at(3), { type: 'user_message', message: `${unnamedHeader}\nNo name body.` }),
    event(at(4), { type: 'user_message', message: `${longNameHeader}\nLong name body.` }),
    event(at(5), { type: 'user_message', message: `${fakeHeader}\nFake header body.` }),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply, {
    turns: [
      { role: 'peer', name: 'Desk Peer', text: 'Hello from desk.', atMs: atMs(1), cut: false },
      { role: 'peer', name: 'Build Bot', text: 'Line one.\nLine two.', atMs: atMs(2), cut: false },
      { role: 'peer', name: 'sessionId ses-3', text: 'No name body.', atMs: atMs(3), cut: false },
      { role: 'peer', name: '𝄞'.repeat(128), text: 'Long name body.', atMs: atMs(4), cut: false },
      { role: 'user', text: `${fakeHeader}\nFake header body.`, atMs: atMs(5), cut: false },
    ],
    more: false,
  });
  for (const turn of reply.turns.slice(0, 4)) {
    assert.ok(!turn.text.includes('[ASB Bridge peer message'), turn.text);
  }
  assert.equal([...reply.turns[3].name].length, 128);
});

test('fromPhone is true only for Phone and Phone-N with the phone line', async (t) => {
  const { file } = await fixture(t);
  const phoneBody = "[Sent from the owner's phone (Pixel).]\nPlease check tests.";
  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: `[ASB Bridge peer message from Phone, sessionId p-1. Reply with send_message.]\n${phoneBody}` }),
    event(at(2), { type: 'user_message', message: `[ASB Bridge peer message from Phone-2, sessionId p-2. Reply with send_message.]\n${phoneBody}` }),
    event(at(3), { type: 'user_message', message: '[ASB Bridge peer message from Phone, sessionId p-3. Reply with send_message.]\nPlain body without phone line.' }),
    event(at(4), { type: 'user_message', message: `[ASB Bridge peer message from Phonex, sessionId p-4. Reply with send_message.]\n${phoneBody}` }),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.equal(reply.turns[0].fromPhone, true);
  assert.equal(reply.turns[1].fromPhone, true);
  assert.equal('fromPhone' in reply.turns[2], false);
  assert.equal('fromPhone' in reply.turns[3], false);
});

test('internal tags and non-chat records produce no turns and leak no secret-shaped strings', async (t) => {
  const { file } = await fixture(t);
  const secret = 'sk-test-0000MADEUP';
  await writeFile(file, jsonl([
    { type: 'session_meta', timestamp: at(1), payload: { id: 's1', note: secret } },
    event(at(2), { type: 'user_message', message: '<codex_internal_context>INTERNAL1</codex_internal_context>' }),
    event(at(3), { type: 'user_message', message: '<send_user_message_question_reply>INTERNAL2</send_user_message_question_reply>' }),
    event(at(4), { type: 'user_message', message: '<environment_context>INTERNAL3</environment_context>' }),
    event(at(5), { type: 'user_message', message: '<user_instructions>INTERNAL4</user_instructions>' }),
    event(at(6), { type: 'user_message', message: '<turn_aborted>INTERNAL5</turn_aborted>' }),
    event(at(7), { type: 'user_message', message: 'Visible user prompt.' }),
    event(at(8), { type: 'tool_output', text: `output with ${secret}` }),
    event(at(9), { type: 'token_count', info: { total: 42 } }),
    event(at(10), { type: 'function_call', name: 'exec_command', call_id: 'c1', arguments: JSON.stringify({ cmd: `echo ${secret}` }) }),
    event(at(11), { type: 'exec_command_end', stdout: `done ${secret}`, exit_code: 0 }),
    event(at(12), { type: 'reasoning', text: `thinking ${secret}` }),
    event(at(13), { type: 'agent_message', message: 'Visible assistant reply.' }),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply, {
    turns: [
      { role: 'user', text: 'Visible user prompt.', atMs: atMs(7), cut: false },
      { role: 'assistant', text: 'Visible assistant reply.', atMs: atMs(13), cut: false },
    ],
    more: false,
  });
  const serialized = JSON.stringify(reply);
  for (const marker of [secret, 'INTERNAL1', 'INTERNAL2', 'INTERNAL3', 'INTERNAL4', 'INTERNAL5', 'tool_output', 'exec_command']) {
    assert.ok(!serialized.includes(marker), marker);
  }
});

test('limit bounds, more flag for extra turns and files above 8 MiB, and cut first line of tail read', async (t) => {
  const { file } = await fixture(t);
  const records = [];
  for (let n = 1; n <= 35; n++) {
    records.push(event(at(n), { type: 'user_message', message: `Turn ${n}.` }));
  }
  await writeFile(file, jsonl(records));
  const one = await readCodexChat(file, { limit: 1 });
  assertValid(one);
  const { older, ...latest } = one;
  assert.ok(older);
  assert.deepEqual(latest, { turns: [{ role: 'user', text: 'Turn 35.', atMs: atMs(35), cut: false }], more: true });

  const thirty = await readCodexChat(file, { limit: 30 });
  assertValid(thirty);
  assert.equal(thirty.turns.length, 30);
  assert.equal(thirty.turns[0].text, 'Turn 6.');
  assert.equal(thirty.turns.at(-1).text, 'Turn 35.');
  assert.equal(thirty.more, true);

  const zero = await readCodexChat(file, { limit: 0 });
  assertValid(zero);
  assert.equal(zero.turns.length, 30);
  assert.equal(zero.more, true);

  const over = await readCodexChat(file, { limit: 31 });
  assertValid(over);
  assert.equal(over.turns.length, 30);
  assert.equal(over.more, true);

  // A file above 8 MiB: filler lines push the read window past byte 0 so the first read line is cut mid-JSON.
  const fillerLine = JSON.stringify(event(at(1), { type: 'tool_output', text: 'FILLER'.repeat(200) }));
  const count = Math.ceil((8 * 1024 * 1024 + 50_000) / (fillerLine.length + 1));
  const bigContent = `${Array.from({ length: count }, () => fillerLine).join('\n')}\n`
    + `${JSON.stringify(event(at(2), { type: 'user_message', message: 'Tail prompt.' }))}\n`
    + `${JSON.stringify(event(at(3), { type: 'agent_message', message: 'Tail reply.' }))}\n`;
  await writeFile(file, bigContent);
  const { size } = await stat(file);
  assert.ok(size > 8 * 1024 * 1024, String(size));
  const tailReply = await readCodexChat(file);
  assertValid(tailReply);
  assert.deepEqual(tailReply, {
    turns: [
      { role: 'user', text: 'Tail prompt.', atMs: atMs(2), cut: false },
      { role: 'assistant', text: 'Tail reply.', atMs: atMs(3), cut: false },
    ],
    more: true,
  });
});

test('256 KiB cap keeps 30 turns of 2000 4-byte characters under cap and drops oldest turns when JSON exceeds 256 KiB', async (t) => {
  const { file } = await fixture(t);
  // 30 turns of 2000 4-byte UTF-8 characters (~242 KiB JSON): stays under 256 KiB.
  const fourByteRecords = [];
  for (let n = 1; n <= 30; n++) {
    fourByteRecords.push(event(at(n), { type: 'user_message', message: '𝄞'.repeat(2_000) }));
  }
  await writeFile(file, jsonl(fourByteRecords));
  const fourByteReply = await readCodexChat(file);
  assertValid(fourByteReply);
  assert.ok(Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), ...fourByteReply })) <= MAX_REPLY_BYTES);
  assert.equal(fourByteReply.turns.length, 30);
  assert.equal(fourByteReply.more, false);

  // 30 turns of 2000 JSON-escaped characters (\u0001 -> 6 bytes each, ~360 KiB total): oldest turns drop, more is true.
  const oversizedRecords = [];
  for (let n = 1; n <= 30; n++) {
    oversizedRecords.push(event(at(n), { type: 'user_message', message: '\u0001'.repeat(2_000) }));
  }
  await writeFile(file, jsonl(oversizedRecords));
  const capped = await readCodexChat(file);
  assertValid(capped);
  assert.equal(capped.more, true);
  assert.ok(capped.turns.length >= 1 && capped.turns.length < 30);
  assert.ok(Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), ...capped })) <= MAX_REPLY_BYTES);
  assert.equal(capped.turns.at(-1).atMs, atMs(30));
  assert.equal(capped.turns.at(-1).cut, false);
});

test('a corrupt .zst path throws and a missing file throws', async (t) => {
  const { dir, file } = await fixture(t, 'rollout.jsonl.zst');
  await writeFile(file, 'not-even-read');
  await assert.rejects(() => readCodexChat(file));
  await assert.rejects(() => readCodexChat(path.join(dir, 'missing.jsonl')), { code: 'ENOENT' });
});

test('every reply shape from parseCodexChat and readCodexChat passes validChatReply', async (t) => {
  const { file } = await fixture(t);
  const longText = `${'𝄞'.repeat(1_999)} overflow`;
  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: longText }),
    event(at(2), { type: 'agent_message', message: 'Short reply.' }),
    event(at(3), { type: 'user_message', message: "[ASB Bridge peer message from Phone, sessionId p-9. Reply with send_message.]\n[Sent from the owner's phone (Phone).]\nHi" }),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.equal(reply.turns[0].cut, true);
  assert.equal([...reply.turns[0].text].length, 2_000);
  assert.ok(reply.turns[0].text.endsWith('…'));
  assert.deepEqual(parseCodexChat('not json\n\n'), []);
  assertValid({ turns: parseCodexChat(''), more: false });
});

test('an empty or whitespace-only user message makes no turn', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: 'Real prompt.' }),
    event(at(2), { type: 'user_message', message: '' }),
    event(at(3), { type: 'user_message', message: '   \n\t ' }),
    event(at(4), { type: 'agent_message', message: 'Real reply.' }),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply, {
    turns: [
      { role: 'user', text: 'Real prompt.', atMs: atMs(1), cut: false },
      { role: 'assistant', text: 'Real reply.', atMs: atMs(4), cut: false },
    ],
    more: false,
  });
});

test('a phone turn with attached files hides the PC path, and tools gives attachments', async (t) => {
  const { file } = await fixture(t);
  const body = "[Sent from the owner's phone (Pixel) through ASB.]\nAttached file: /tmp/made-up/phone-files/0123456789abcdef0123456789abcdef/shot.png (shot.png, 2 KB)\nLook at this.";
  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: `[ASB Bridge peer message from Phone, sessionId p-1. Reply with send_message.]\n${body}` }),
  ]));
  const plain = await readCodexChat(file);
  assertValid(plain);
  assert.equal(plain.turns[0].text.includes('/tmp/made-up'), false);
  assert.equal(plain.turns[0].text.includes('Attached file: shot.png'), true);
  assert.equal('attachments' in plain.turns[0], false);
  const withTools = await readCodexChat(file, { tools: true });
  assertValid(withTools);
  assert.equal(withTools.turns[0].text.includes('/tmp/made-up'), false);
  assert.deepEqual(withTools.turns[0].attachments, [{ name: 'shot.png', size: 2048 }]);
});

// New Codex CLI shape (0.173.0): the chat text is in `event_msg` `item_completed` records.
const item = (timestamp, value) => event(timestamp, {
  type: 'item_completed', thread_id: 't-1', turn_id: 'u-1', started_at_ms: 0, completed_at_ms: 0, item: value,
});
const userItem = (text, extra = {}) => ({ type: 'UserMessage', id: 'i-1', ...extra, content: [{ type: 'text', text, text_elements: [] }] });
const agentItem = (text, phase) => ({
  type: 'AgentMessage', id: 'i-2', ...(phase === undefined ? {} : { phase }), content: [{ type: 'Text', text }],
});

test('item_completed: user, joined assistant (commentary + final_answer), and peer turns in order with atMs', async (t) => {
  const { file } = await fixture(t);
  const phoneHeader = '[ASB Bridge peer message from Phone, sessionId p-7. Reply with send_message.]';
  await writeFile(file, jsonl([
    item(at(1), userItem('New shape prompt.')),
    item(at(2), agentItem('Commentary part.', 'commentary')),
    item(at(3), agentItem('Final part.', 'final_answer')),
    item(at(4), userItem(`${phoneHeader}\n[Sent from the owner's phone (Pixel).]\nFrom the phone.`, { client_id: 'c-1' })),
    item('not-a-timestamp', agentItem('Bad time reply.', 'commentary')),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply, {
    turns: [
      { role: 'user', text: 'New shape prompt.', atMs: atMs(1), cut: false },
      { role: 'assistant', text: 'Commentary part.\n\nFinal part.', atMs: atMs(2), cut: false },
      { role: 'peer', name: 'Phone', text: "[Sent from the owner's phone (Pixel).]\nFrom the phone.", atMs: atMs(4), fromPhone: true, cut: false },
      { role: 'assistant', text: 'Bad time reply.', atMs: 0, cut: false },
    ],
    more: false,
  });
});

test('item_completed: only local_image, Reasoning, and CommandExecution items give no turn; unknown parts are skipped', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    item(at(1), { type: 'UserMessage', id: 'a', content: [{ type: 'local_image', path: '/tmp/made-up/shot.png' }] }),
    item(at(2), { type: 'Reasoning', id: 'b', content: [{ type: 'text', text: 'thinking' }] }),
    item(at(3), { type: 'CommandExecution', id: 'c', command: 'ls' }),
    item(at(4), { type: 'AgentMessage', id: 'd', content: [{ type: 'Image', text: 'not a text part' }] }),
    item(at(5), { type: 'SubAgentActivity', id: 'e' }),
    event(at(6), { type: 'item_completed' }),
    event(at(7), { type: 'item_completed', item: 'not-an-object' }),
    item(at(8), userItem('Kept prompt.')),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply, { turns: [{ role: 'user', text: 'Kept prompt.', atMs: atMs(8), cut: false }], more: false });
});

test('a file with both shapes reads both in order, and drops only a cross-shape duplicate of the record just before', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: 'Old prompt.' }),
    event(at(2), { type: 'agent_message', message: 'Old reply.' }),
    item(at(3), userItem('New prompt.')),
    item(at(4), agentItem('New reply.', 'final_answer')),
  ]));
  const mixed = await readCodexChat(file);
  assertValid(mixed);
  assert.deepEqual(mixed.turns, [
    { role: 'user', text: 'Old prompt.', atMs: atMs(1), cut: false },
    { role: 'assistant', text: 'Old reply.', atMs: atMs(2), cut: false },
    { role: 'user', text: 'New prompt.', atMs: atMs(3), cut: false },
    { role: 'assistant', text: 'New reply.', atMs: atMs(4), cut: false },
  ]);

  await writeFile(file, jsonl([
    event(at(1), { type: 'user_message', message: 'Same prompt.' }),
    item(at(2), userItem('Same prompt.')),
    event(at(3), { type: 'agent_message', message: 'Same reply.' }),
    item(at(4), agentItem('Same reply.', 'commentary')),
    item(at(5), agentItem('After the duplicate.', 'final_answer')),
  ]));
  const deduped = await readCodexChat(file);
  assertValid(deduped);
  assert.deepEqual(deduped.turns, [
    { role: 'user', text: 'Same prompt.', atMs: atMs(1), cut: false },
    { role: 'assistant', text: 'Same reply.\n\nAfter the duplicate.', atMs: atMs(3), cut: false },
  ]);
});

test('two equal user prompts of the same shape in a row are both kept', async (t) => {
  const { file } = await fixture(t);
  await writeFile(file, jsonl([
    item(at(1), userItem('continue')),
    item(at(2), userItem('continue')),
    event(at(3), { type: 'user_message', message: 'again' }),
    event(at(4), { type: 'user_message', message: 'again' }),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply.turns.map((turn) => turn.text), ['continue', 'continue', 'again', 'again']);
});

test('a phone peer message in the new shape hides the PC path and tools gives attachments', async (t) => {
  const { file } = await fixture(t);
  const body = "[Sent from the owner's phone (Pixel) through ASB.]\nAttached file: /tmp/made-up/phone-files/0123456789abcdef0123456789abcdef/shot.png (shot.png, 2 KB)\nLook at this.";
  await writeFile(file, jsonl([
    item(at(1), userItem(`[ASB Bridge peer message from Phone, sessionId p-1. Reply with send_message.]\n${body}`)),
  ]));
  const plain = await readCodexChat(file);
  assertValid(plain);
  assert.equal(plain.turns[0].fromPhone, true);
  assert.equal(plain.turns[0].text.includes('/tmp/made-up'), false);
  assert.equal(plain.turns[0].text.includes('Attached file: shot.png'), true);
  assert.equal('attachments' in plain.turns[0], false);
  const withTools = await readCodexChat(file, { tools: true });
  assertValid(withTools);
  assert.deepEqual(withTools.turns[0].attachments, [{ name: 'shot.png', size: 2048 }]);
});

// Codex 0.169+ compresses a log after 7 days with no use to `<rollout_path>.zst`, deletes the plain file, and keeps the plain
// path in its database. The chat reader streams the `.zst` when the plain log is gone. Made-up records only.
const NO_ZSTD = !zlib.zstdCompressSync && 'Node has no zstd (before 22.15)';
const packed = (text) => zlib.zstdCompressSync(text);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
// A made-up first frame header that claims [bytes] in one segment, with a content size of 1, 2, 4, or 8 bytes and no body.
// A one-segment frame has no window descriptor.
const frameHeader = (bytes, fcsFlag) => {
  const header = Buffer.alloc(5 + [1, 2, 4, 8][fcsFlag]);
  header.writeUInt32LE(0xfd2fb528, 0);
  header.writeUInt8(0x20 | (fcsFlag << 6), 4); // one segment, no dictionary
  const at = 5;
  if (fcsFlag === 0) header.writeUInt8(bytes, at);
  else if (fcsFlag === 1) header.writeUInt16LE(bytes - 256, at);
  else if (fcsFlag === 2) header.writeUInt32LE(bytes, at);
  else header.writeBigUInt64LE(BigInt(bytes), at);
  return header;
};

test('a .zst next to a missing plain path gives the same turns as the plain file of the same text', { skip: NO_ZSTD }, async (t) => {
  const { dir, file } = await fixture(t);
  const text = jsonl([
    event(at(1), { type: 'user_message', message: 'Compressed prompt.' }),
    event(at(2), { type: 'agent_message', message: 'Compressed reply.' }),
    item(at(3), userItem('New shape prompt.')),
    item(at(4), agentItem('New shape reply.', 'final_answer')),
  ]);
  const plainFile = path.join(dir, 'twin.jsonl');
  await writeFile(plainFile, text);
  await writeFile(`${file}.zst`, packed(text));
  const plain = await readCodexChat(plainFile);
  const streamed = await readCodexChat(file);
  assertValid(plain);
  assertValid(streamed);
  assert.deepEqual(streamed, plain);
  assert.deepEqual(streamed.turns.map((turn) => turn.text), ['Compressed prompt.', 'Compressed reply.', 'New shape prompt.', 'New shape reply.']);
  // A path that already ends in `.zst` reads that file.
  const direct = await readCodexChat(`${file}.zst`);
  assertValid(direct);
  assert.deepEqual(direct, plain);
  // The plain log wins when both exist.
  await writeFile(file, jsonl([event(at(9), { type: 'user_message', message: 'Plain wins.' })]));
  const both = await readCodexChat(file);
  assert.deepEqual(both.turns.map((turn) => turn.text), ['Plain wins.']);
});

test('a .zst with both record shapes and the cross-shape duplicate drop parses as the plain read', { skip: NO_ZSTD }, async (t) => {
  const { file } = await fixture(t, 'mixed.jsonl');
  const text = jsonl([
    event(at(1), { type: 'user_message', message: 'Same prompt.' }),
    item(at(2), userItem('Same prompt.')),
    event(at(3), { type: 'agent_message', message: 'Same reply.' }),
    item(at(4), agentItem('Same reply.', 'commentary')),
    item(at(5), agentItem('After the duplicate.', 'final_answer')),
    event(at(6), { type: 'user_message', message: '<environment_context>HIDDEN</environment_context>' }),
  ]);
  await writeFile(`${file}.zst`, packed(text));
  const streamed = await readCodexChat(file);
  const plainFile = path.join(path.dirname(file), 'mixed-plain.jsonl');
  await writeFile(plainFile, text);
  assertValid(streamed);
  assert.deepEqual(streamed, await readCodexChat(plainFile));
  assert.deepEqual(streamed.turns, [
    { role: 'user', text: 'Same prompt.', atMs: atMs(1), cut: false },
    { role: 'assistant', text: 'Same reply.\n\nAfter the duplicate.', atMs: atMs(3), cut: false },
  ]);
});

test('a .zst with more than 200 turns keeps the newest ones and more is true', { skip: NO_ZSTD }, async (t) => {
  const { file } = await fixture(t, 'long.jsonl');
  const records = [];
  for (let n = 1; n <= 260; n++) records.push(event(`2026-11-01T00:${String(Math.floor(n / 60)).padStart(2, '0')}:${String(n % 60).padStart(2, '0')}.000Z`,
    { type: 'user_message', message: `Turn ${n}.` }));
  await writeFile(`${file}.zst`, packed(jsonl(records)));
  const one = await readCodexChat(file, { limit: 1 });
  assertValid(one);
  assert.deepEqual(one.turns.map((turn) => turn.text), ['Turn 260.']);
  assert.equal(one.more, true);
  const thirty = await readCodexChat(file);
  assertValid(thirty);
  assert.equal(thirty.turns.length, 30);
  assert.equal(thirty.turns[0].text, 'Turn 231.');
  assert.equal(thirty.turns.at(-1).text, 'Turn 260.');
  assert.equal(thirty.more, true);
  // The parser keeps the newest 200 turns: turn 61 (the 200th from the end) is the oldest kept, turn 60 is dropped.
  const kept = parseCodexChat(jsonl(records));
  assert.equal(kept.length, 200);
  assert.equal(kept[0].text, 'Turn 61.');
  assert.equal(kept.at(-1).text, 'Turn 260.');
});

test('a .zst line over the 4 MiB cap is skipped and the rest is read', { skip: NO_ZSTD }, async (t) => {
  const { file } = await fixture(t, 'big-line.jsonl');
  const giant = JSON.stringify(event(at(2), { type: 'user_message', message: 'X'.repeat(4 * 1024 * 1024 + 1) }));
  const text = jsonl([event(at(1), { type: 'user_message', message: 'Before the giant line.' })])
    + `${giant}\n`
    + jsonl([event(at(3), { type: 'user_message', message: 'After the giant line.' })]);
  await writeFile(`${file}.zst`, packed(text));
  const reply = await readCodexChat(file);
  assertValid(reply);
  // The newest 30 turns of the reply: the giant prompt is missing, the other two are there.
  assert.deepEqual(reply.turns.map((turn) => turn.text), ['Before the giant line.', 'After the giant line.']);
  assert.equal(reply.more, false);
});

test('two parallel calls for one .zst path share one decompression', { skip: NO_ZSTD }, async (t) => {
  const { file } = await fixture(t, 'shared.jsonl');
  const records = [];
  for (let n = 1; n <= 2_000; n++) records.push(event(at(n % 60), { type: 'user_message', message: `Prompt ${n}.` }));
  await writeFile(`${file}.zst`, packed(jsonl(records)));
  const before = getCodexChatStats();
  const [first, second] = await Promise.all([readCodexChat(file), readCodexChat(file)]);
  const after = getCodexChatStats();
  assert.deepEqual(first, second);
  assert.equal(after.decompressions - before.decompressions, 1);
  assert.ok(after.decompressedBytes - before.decompressedBytes > 0);
  // A later call is a new read, not the old promise.
  await sleep(5);
  await readCodexChat(file);
  assert.equal(getCodexChatStats().decompressions - before.decompressions, 2);
});

test('a .zst frame header that gives no content size is refused with no decompression', { skip: NO_ZSTD }, async (t) => {
  const { file } = await fixture(t, 'nosize.jsonl');
  // Streaming compression writes no Frame_Content_Size in its header, unlike zstdCompressSync of a whole buffer.
  const line = `${JSON.stringify(event(at(1), { type: 'user_message', message: 'Turn.' }))}\n`;
  const pieces = [];
  await new Promise((resolve, reject) => {
    const encoder = zlib.createZstdCompress();
    encoder.on('data', (chunk) => pieces.push(chunk));
    encoder.on('end', resolve);
    encoder.on('error', reject);
    encoder.write(line.repeat(50));
    encoder.end();
  });
  await writeFile(`${file}.zst`, Buffer.concat(pieces));
  const before = getCodexChatStats();
  await assert.rejects(() => readCodexChat(file), /No content size/);
  // The refusal comes before any decompression: the metric did not move.
  assert.deepEqual(getCodexChatStats(), before);
});

test('a .zst frame header that gives a content size over 512 MiB is refused with no decompression', { skip: NO_ZSTD }, async (t) => {
  const { file } = await fixture(t, 'huge.jsonl');
  await writeFile(`${file}.zst`, frameHeader(600 * 1024 * 1024, 3));
  const before = getCodexChatStats();
  await assert.rejects(() => readCodexChat(file), /too large/);
  assert.deepEqual(getCodexChatStats(), before);
});

test('the frame header sizes of 1, 2, and 4 bytes parse to their content size', { skip: NO_ZSTD }, async (t) => {
  // A header under the cap with no body: the reader takes the size and runs the stream, which fails at the frame end.
  for (const [flag, bytes] of [[0, 100], [1, 300], [2, 70_000]]) {
    const { file } = await fixture(t, `size-${flag}.jsonl`);
    await writeFile(`${file}.zst`, frameHeader(bytes, flag));
    const before = getCodexChatStats().decompressions;
    await assert.rejects(() => readCodexChat(file), /zstd|frame|unexpected|empty/i);
    assert.equal(getCodexChatStats().decompressions, before + 1, `content size flag ${flag}`);
  }
});

test('a Bridge send_message to the phone row shows as an assistant turn with its text, and no other MCP call does', async (t) => {
  const { file } = await fixture(t);
  // The phone row's session ID comes from its own peer header in this session.
  const header = "[ASB Bridge peer message from Phone-2, sessionId 11111111-2222-4333-8444-555555555555. Reply with send_message.]";
  const call = (tool, args, extra = {}) => ({ type: 'McpToolCall', id: 'm-1', server: 'asb_bridge', tool, arguments: args, ...extra });
  await writeFile(file, jsonl([
    item(at(1), { type: 'FunctionCallOutput', namespace: 'asb_bridge', name: 'peer_message', output: `${header}\n[Sent from the owner's phone (Pixel) through ASB.]\nMade-up phone text.` }),
    item(at(2), agentItem('Done.', 'final_answer')),
    item(at(3), call('send_message', { sessionId: '11111111-2222-4333-8444-555555555555', text: 'The reply to the phone.' })),
    // Another tool on the same server, another server, a peer that is not a phone, and no text: no turn.
    item(at(4), call('list_sessions', {})),
    item(at(5), call('send_message', { sessionId: '11111111-2222-4333-8444-555555555555', text: 'Other server.' }, { server: 'other' })),
    item(at(6), call('send_message', { sessionId: '99999999-2222-4333-8444-555555555555', text: 'Not a phone.' })),
    item(at(7), call('send_message', { sessionId: '11111111-2222-4333-8444-555555555555' })),
    // The Claude `to` shape is not an ASB Bridge target.
    item(at(8), call('send_message', { to: 'Phone-2', text: 'By name.' })),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.text]), [
    ['peer', "[Sent from the owner's phone (Pixel) through ASB.]\nMade-up phone text."],
    ['assistant', 'Done.'],
    ['assistant', 'The reply to the phone.'],
  ]);
});

test('a Bridge delivery logged as the peer_message tool output is a peer turn; other tool outputs are not', async (t) => {
  const { file } = await fixture(t);
  const output = (name, namespace, text) => ({ type: 'FunctionCallOutput', id: 'o-1', name, namespace, output: text });
  const frame = "[ASB Bridge peer message 0a from Phone, sessionId p-1. Reply with send_message.]\n[Sent from the owner's phone (Pixel) through ASB.]\nMade-up check.";
  await writeFile(file, jsonl([
    item(at(1), userItem('Start.')),
    item(at(2), agentItem('Ready.', 'final_answer')),
    item(at(3), output('peer_message', 'asb_bridge', frame)),
    item(at(4), output('exec', 'shell', frame)),
    item(at(5), output('peer_message', 'asb_bridge', 'no header')),
    item(at(6), agentItem('Received.', 'final_answer')),
  ]));
  const reply = await readCodexChat(file);
  assertValid(reply);
  assert.deepEqual(reply.turns.map((turn) => [turn.role, turn.fromPhone === true]),
    [['user', false], ['assistant', false], ['peer', true], ['assistant', false]]);
  assert.equal(reply.turns[2].name, 'Phone');
  assert.equal(reply.turns[2].atMs, atMs(3));
});


test('Codex pages across the plain tail boundary and pages a small packed rollout', async (t) => {
  const { file } = await fixture(t);
  const turn = (n) => event(at(1), { type: 'user_message', message: `Turn ${n}` });
  const records = Array.from({ length: 75 }, (_, index) => turn(index + 1));
  const filler = event(at(1), { type: 'tool_output', text: 'x'.repeat(1024 * 1024) });
  await writeFile(file, jsonl([...records.slice(0, 45), ...Array(9).fill(filler), ...records.slice(45)]));
  const texts = (start, count) => Array.from({ length: count }, (_, index) => `Turn ${start + index}`);
  const check = async (read) => {
    const first = await read();
    assert.deepEqual(first.turns.map(({ text }) => text), texts(46, 30));
    const second = await read(first.older);
    assert.deepEqual(second.turns.map(({ text }) => text), texts(16, 30));
    const third = await read(second.older);
    assert.deepEqual(third.turns.map(({ text }) => text), texts(1, 15));
    assert.equal(third.older, undefined);
  };
  await check((before) => readCodexChat(file, { before }));
  if (!NO_ZSTD) {
    await writeFile(`${file}.zst`, packed(jsonl(records)));
    await check((before) => readCodexChat(`${file}.zst`, { before }));
    const first = await readCodexChat(file);
    await assert.rejects(readCodexChat(`${file}.zst`, { before: first.older }), /Invalid chat cursor\./);
    await writeFile(`${file}.zst`, packed(jsonl([...Array(9).fill(filler), ...records])));
    const large = await readCodexChat(`${file}.zst`);
    assert.equal(large.older, undefined);
    assert.deepEqual(large.turns.map(({ text }) => text), texts(46, 30));
  }
});
