import test from 'node:test';
import assert from 'node:assert/strict';
import { appendFile, mkdir, mkdtemp, rm, stat, symlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { readAgyChat, readAgyChatReply } from '../src/agy-chat.mjs';
import { AGY_TRANSCRIPT_PATH, agyThread, loadAntigravityDashboard } from '../src/antigravity-data.mjs';
import { createAsbServer } from '../src/asb-server.mjs';
import { MAX_REPLY_BYTES, validChatReply } from '../src/claude-chat.mjs';
import { exportLocalSessions, mergePeerRows, validExport } from '../src/machine-peers.mjs';
import { buildSwitchboardDashboard } from '../src/switchboard.mjs';

const CONV_ID = '11111111-2222-4333-8444-555555555555';
const OTHER_ID = 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee';
const at = (second) => `2026-12-10T17:18:${String(second).padStart(2, '0')}Z`;
const atMs = (second) => Date.parse(at(second));
const jsonl = (records) => records.map((record) => JSON.stringify(record)).join('\n') + '\n';
const userStep = (step, second, content, extra = {}) => ({
  step_index: step, created_at: at(second), status: 'DONE', source: 'USER_EXPLICIT', type: 'USER_INPUT', content, ...extra,
});
const modelStep = (step, second, extra = {}) => ({
  step_index: step, created_at: at(second), status: 'DONE', source: 'MODEL', type: 'PLANNER_RESPONSE', ...extra,
});
const assertValid = (reply, threadId = `agy:${CONV_ID}`) => {
  const checked = validChatReply({ api: 1, threadId, ...reply });
  assert.ok(checked, 'reply must satisfy validChatReply');
  return checked;
};

async function agyFixture(t, id = CONV_ID) {
  const homeDir = await mkdtemp(path.join(os.tmpdir(), 'asb-agy-chat-'));
  t.after(() => rm(homeDir, { recursive: true, force: true }));
  const logsDir = path.join(homeDir, '.gemini', 'antigravity-cli', 'brain', id, '.system_generated', 'logs');
  await mkdir(logsDir, { recursive: true });
  return { homeDir, logsDir, file: path.join(logsDir, 'transcript.jsonl') };
}

test('a) user text keeps only the first USER_REQUEST inner text and drops metadata and settings tags', async (t) => {
  const { homeDir, file } = await agyFixture(t);
  await writeFile(file, jsonl([
    userStep(1, 1, '<USER_REQUEST>\n  Check the build.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>META_SECRET_1</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>SETTING_SECRET_2</USER_SETTINGS_CHANGE>'),
    userStep(2, 2, '<USER_REQUEST>First block.</USER_REQUEST><USER_REQUEST>Second block.</USER_REQUEST>'),
  ]));
  const reply = await readAgyChat(file, { conversationId: CONV_ID, homeDir });
  assertValid(reply);
  assert.deepEqual(reply, {
    turns: [
      { role: 'user', text: 'Check the build.', atMs: atMs(1), cut: false },
      { role: 'user', text: 'First block.', atMs: atMs(2), cut: false },
    ],
    more: false,
  });
  const text = JSON.stringify(reply);
  assert.equal(text.includes('META_SECRET_1'), false);
  assert.equal(text.includes('SETTING_SECRET_2'), false);
  assert.equal(text.includes('Second block.'), false);
});

test('b) peer headers, phone sender turns, and phone attachment lines match the Codex reader rules', async (t) => {
  const { homeDir, file } = await agyFixture(t);
  const longName = '𝄞'.repeat(200);
  const phoneBody = "[Sent from the owner's phone (Pixel) through ASB.]\nAttached file: /tmp/made-up/report.png (report.png, 2 KB)\nPlease inspect this.";
  await writeFile(file, jsonl([
    userStep(1, 1, '<USER_REQUEST>\n[ASB Bridge peer message from Desk Peer, sessionId ses-1. Reply with send_message.]\nHello from desk.\n</USER_REQUEST>'),
    userStep(2, 2, '<USER_REQUEST>\n[ASB Bridge peer message inp_42 from Build Bot, sessionId ses-2. Reply with send_message.]\nLine one.\nLine two.\n</USER_REQUEST>'),
    userStep(3, 3, '<USER_REQUEST>\n[ASB Bridge peer message from sessionId ses-3. Reply with send_message.]\nNo name body.\n</USER_REQUEST>'),
    userStep(4, 4, `<USER_REQUEST>\n[ASB Bridge peer message from ${longName}, sessionId ses-4. Reply with send_message.]\nLong name.\n</USER_REQUEST>`),
    userStep(5, 5, '<USER_REQUEST>\n[ASB Bridge peer message not-a-valid-header]\nFake header body.\n</USER_REQUEST>'),
    userStep(6, 6, `<USER_REQUEST>\n[ASB Bridge peer message from Phone, sessionId p-1. Reply with send_message.]\n${phoneBody}\n</USER_REQUEST>`),
    userStep(7, 7, '<USER_REQUEST>\n[ASB Bridge peer message from Phone-2, sessionId p-2. Reply with send_message.]\nPlain without phone line.\n</USER_REQUEST>'),
  ]));
  const plain = await readAgyChat(file, { conversationId: CONV_ID, homeDir });
  assertValid(plain);
  assert.deepEqual(plain.turns.map((turn) => [turn.role, turn.name ?? null, turn.fromPhone ?? false]), [
    ['peer', 'Desk Peer', false],
    ['peer', 'Build Bot', false],
    ['peer', 'sessionId ses-3', false],
    ['peer', '𝄞'.repeat(128), false],
    ['user', null, false],
    ['peer', 'Phone', true],
    ['peer', 'Phone-2', false],
  ]);
  assert.equal(plain.turns[5].text.includes('/tmp/made-up/'), false);
  assert.equal(plain.turns[5].text.includes('Attached file: report.png (2 KB)'), true);
  assert.equal('attachments' in plain.turns[5], false);

  const withTools = await readAgyChat(file, { conversationId: CONV_ID, homeDir, tools: true });
  assertValid(withTools);
  assert.deepEqual(withTools.turns[5].attachments, [{ name: 'report.png', size: 2048 }]);
  assert.equal(withTools.turns[5].text.includes('/tmp/made-up/'), false);
});

test('c-e) assistant text, hidden thinking, tool items only with tools=1 without args, and skipped record types', async (t) => {
  const { homeDir, file } = await agyFixture(t);
  const thinkingMarker = 'HIDDEN_THINKING_MARKER_991';
  const argsMarker = 'HIDDEN_TOOL_ARGS_MARKER_992';
  const genericMarker = 'HIDDEN_GENERIC_RESULT_993';
  const raw = jsonl([
    { step_index: 1, created_at: at(1), status: 'DONE', source: 'SYSTEM', type: 'SYSTEM_MESSAGE', content: 'SYSTEM_ONLY' },
    userStep(2, 2, 'No request tag here so skip this line.'),
    userStep(3, 3, '<USER_REQUEST>Run checks.</USER_REQUEST>'),
    modelStep(4, 4, {
      thinking: `Internal reasoning ${thinkingMarker}`,
      content: 'Running checks now.',
      tool_calls: [
        { name: 'run_command', args: { CommandLine: `echo ${argsMarker}` } },
        { name: 'read_file', args: { Path: `/secret/${argsMarker}` } },
      ],
    }),
    { step_index: 5, created_at: at(5), status: 'DONE', source: 'SYSTEM', type: 'GENERIC', content: genericMarker, media: [{ path: '/tmp/x.png' }] },
    { step_index: 6, created_at: at(6), status: 'DONE', source: 'SYSTEM', type: 'CHECKPOINT', content: 'CHECKPOINT_ONLY' },
    { step_index: 7, created_at: at(7), status: 'DONE', source: 'MODEL', type: 'UNKNOWN_FUTURE_TYPE', content: 'UNKNOWN_ONLY' },
    modelStep(8, 8, { status: 'RUNNING', tool_calls: [{ name: 'edit_file', args: { Target: argsMarker } }] }),
    modelStep(9, 9, { status: 'ERROR', tool_calls: [{ name: 'write_file', args: { Content: argsMarker } }] }),
    modelStep(10, 10, { status: 'CANCELED', content: 'Stopped cleanly.', tool_calls: [{ name: 'search_web', args: { query: argsMarker } }] }),
  ]) + '{not valid json at all\n';
  await writeFile(file, raw);

  const plain = await readAgyChat(file, { conversationId: CONV_ID, homeDir });
  assertValid(plain);
  assert.deepEqual(plain, {
    turns: [
      { role: 'user', text: 'Run checks.', atMs: atMs(3), cut: false },
      { role: 'assistant', text: 'Running checks now.', atMs: atMs(4), cut: false },
      { role: 'assistant', text: 'Stopped cleanly.', atMs: atMs(10), cut: false },
    ],
    more: false,
  });
  for (const marker of [thinkingMarker, argsMarker, genericMarker, 'SYSTEM_ONLY', 'CHECKPOINT_ONLY', 'UNKNOWN_ONLY', 'run_command']) {
    assert.equal(JSON.stringify(plain).includes(marker), false, marker);
  }

  const withTools = await readAgyChat(file, { conversationId: CONV_ID, homeDir, tools: true });
  assertValid(withTools);
  assert.deepEqual(withTools.turns.filter((item) => item.role === 'tool'), [
    { role: 'tool', name: 'run_command', label: 'run_command', state: 'done', atMs: atMs(4) },
    { role: 'tool', name: 'read_file', label: 'read_file', state: 'done', atMs: atMs(4) },
    { role: 'tool', name: 'edit_file', label: 'edit_file', state: 'running', atMs: atMs(8) },
    { role: 'tool', name: 'write_file', label: 'write_file', state: 'failed', atMs: atMs(9) },
    { role: 'tool', name: 'search_web', label: 'search_web', state: 'stopped', atMs: atMs(10) },
  ]);
  for (const marker of [thinkingMarker, argsMarker, genericMarker]) {
    assert.equal(JSON.stringify(withTools).includes(marker), false, marker);
  }
});

test('f) path rule reads transcript.jsonl for a transcript_full path, and refuses other conversation IDs, paths outside brain, symlinks, directories, and relative paths', async (t) => {
  const { homeDir, logsDir, file } = await agyFixture(t, CONV_ID);
  await writeFile(file, jsonl([userStep(1, 1, '<USER_REQUEST>Valid turn.</USER_REQUEST>')]));
  const fullFile = path.join(logsDir, 'transcript_full.jsonl');
  await writeFile(fullFile, jsonl([userStep(1, 1, '<USER_REQUEST>Full file.</USER_REQUEST>')]));
  const outsideFile = path.join(homeDir, 'transcript.jsonl');
  await writeFile(outsideFile, jsonl([userStep(1, 1, '<USER_REQUEST>Outside.</USER_REQUEST>')]));

  // Valid path works (also with win32 platform skipping POSIX uid check).
  const ok = await readAgyChat(file, { conversationId: CONV_ID, homeDir, platform: 'win32' });
  assert.equal(ok.turns.length, 1);

  // Other conversation ID.
  await assert.rejects(() => readAgyChat(file, { conversationId: OTHER_ID, homeDir }), /No chat for this session\./);
  // Path outside brain folder.
  await assert.rejects(() => readAgyChat(outsideFile, { conversationId: CONV_ID, homeDir }), /No chat for this session\./);
  // The hook's transcript_full.jsonl path reads the sibling transcript.jsonl, never the full file.
  const viaFull = await readAgyChat(fullFile, { conversationId: CONV_ID, homeDir });
  assert.deepEqual(viaFull.turns.map((turn) => turn.text), ['Valid turn.']);
  await assert.rejects(() => readAgyChat(path.join(logsDir, 'other.jsonl'), { conversationId: CONV_ID, homeDir }), /No chat for this session\./);
  // Relative path.
  await assert.rejects(() => readAgyChat('.gemini/antigravity-cli/brain/' + CONV_ID + '/.system_generated/logs/transcript.jsonl', { conversationId: CONV_ID, homeDir }), /No chat for this session\./);
  // Directory at transcript.jsonl path.
  const dirFixture = await agyFixture(t, OTHER_ID);
  await mkdir(dirFixture.file);
  await assert.rejects(() => readAgyChat(dirFixture.file, { conversationId: OTHER_ID, homeDir: dirFixture.homeDir }), /No chat for this session\./);

  // Symlink at transcript.jsonl path (skip on win32 where symlinks can require admin).
  if (process.platform !== 'win32') {
    const linkFixture = await agyFixture(t, OTHER_ID);
    await symlink(outsideFile, linkFixture.file);
    await assert.rejects(() => readAgyChat(linkFixture.file, { conversationId: OTHER_ID, homeDir: linkFixture.homeDir }), /No chat for this session\./);
  }
});

test('g) paging with before and the 8 MiB tail cap return newest turns and page older turns cleanly', async (t) => {
  const { homeDir, file } = await agyFixture(t);
  const filler = JSON.stringify({ step_index: 1, created_at: at(1), status: 'DONE', source: 'SYSTEM', type: 'GENERIC', content: 'F'.repeat(1024 * 256) });
  const fillerCount = Math.ceil((8 * 1024 * 1024 + 50_000) / (filler.length + 1));
  const turns = Array.from({ length: 45 }, (_, i) => JSON.stringify(userStep(i + 2, i % 60, `<USER_REQUEST>Turn ${i + 1}.</USER_REQUEST>`)));
  // Put early turns before >8 MiB of filler, and 45 newest turns after the filler.
  const oldTurn = JSON.stringify(userStep(0, 0, '<USER_REQUEST>Very old turn.</USER_REQUEST>'));
  await writeFile(file, `${oldTurn}\n${Array.from({ length: fillerCount }, () => filler).join('\n')}\n${turns.join('\n')}\n`);
  assert.ok((await stat(file)).size > 8 * 1024 * 1024);

  const first = await readAgyChat(file, { conversationId: CONV_ID, homeDir, limit: 20 });
  assertValid(first);
  assert.equal(first.more, true);
  assert.equal(first.turns.length, 20);
  assert.equal(first.turns[0].text, 'Turn 26.');
  assert.equal(first.turns.at(-1).text, 'Turn 45.');
  assert.ok(first.older);

  const second = await readAgyChat(file, { conversationId: CONV_ID, homeDir, limit: 20, before: first.older });
  assertValid(second);
  assert.equal(second.turns.length, 20);
  assert.equal(second.turns[0].text, 'Turn 6.');
  assert.equal(second.turns.at(-1).text, 'Turn 25.');
  assert.ok(second.older);
  assert.ok(Buffer.byteLength(JSON.stringify({ api: 1, threadId: `agy:${CONV_ID}`, ...second })) <= MAX_REPLY_BYTES);
});

test('h) readAgyChatReply returns 304 on matching ETag and 200 with a new ETag after append', async (t) => {
  const { homeDir, file } = await agyFixture(t);
  await writeFile(file, jsonl([userStep(1, 1, '<USER_REQUEST>Initial prompt.</USER_REQUEST>')]));

  const first = await readAgyChatReply(file, { threadId: `agy:${CONV_ID}`, conversationId: CONV_ID, homeDir });
  assert.equal(first.status, 200);
  assert.ok(first.etag);
  assert.ok(validChatReply(first.body));
  assert.deepEqual(first.body.turns.map((turn) => turn.text), ['Initial prompt.']);

  const unchanged = await readAgyChatReply(file, { threadId: `agy:${CONV_ID}`, conversationId: CONV_ID, homeDir, ifNoneMatch: first.etag });
  assert.deepEqual(unchanged, { status: 304, etag: first.etag });

  await appendFile(file, jsonl([modelStep(2, 2, { content: 'Appended reply.' })]));
  const updated = await readAgyChatReply(file, { threadId: `agy:${CONV_ID}`, conversationId: CONV_ID, homeDir, ifNoneMatch: first.etag });
  assert.equal(updated.status, 200);
  assert.notEqual(updated.etag, first.etag);
  assert.deepEqual(updated.body.turns.map((turn) => turn.text), ['Initial prompt.', 'Appended reply.']);
});

test('i) local agy row sets chat=true with hidden non-enumerable path; subagent keeps path; remoteCache and missing path have no chat', async (t) => {
  const { homeDir, file } = await agyFixture(t, CONV_ID);
  await writeFile(file, jsonl([userStep(1, 1, '<USER_REQUEST>Row check.</USER_REQUEST>')]));
  const dataDir = path.join(homeDir, 'agy-records');
  await mkdir(dataDir, { recursive: true });
  const nowMs = Date.parse('2026-12-10T17:20:00Z');
  const record = {
    conversationId: CONV_ID,
    workspace: path.join(homeDir, 'proj'),
    state: 'done',
    stateAtMs: nowMs,
    createdAtMs: nowMs - 1000,
    transcriptMtimePath: file,
  };
  await writeFile(path.join(dataDir, `${CONV_ID}.json`), JSON.stringify(record), { mode: 0o600 });

  const loaded = await loadAntigravityDashboard({ dataDir, homeDir, nowMs });
  assert.equal(loaded.threads.length, 1);
  assert.equal(loaded.threads[0][AGY_TRANSCRIPT_PATH], file);

  const dashboard = buildSwitchboardDashboard(loaded.threads, [], nowMs);
  assert.equal(dashboard.threads.length, 1);
  const row = dashboard.threads[0];
  assert.equal(row.chat, true);
  assert.equal(row[AGY_TRANSCRIPT_PATH], file);
  assert.equal(Object.getOwnPropertyDescriptor(row, AGY_TRANSCRIPT_PATH).enumerable, false);
  assert.equal(JSON.stringify(row).includes(file), false);
  assert.equal(JSON.stringify(dashboard).includes(file), false);

  // Subagent carries its own checked transcript path.
  const subFixture = await agyFixture(t, OTHER_ID);
  const subThread = agyThread({
    conversationId: OTHER_ID, parentConversationId: CONV_ID, agentName: 'Helper',
    workspace: path.join(homeDir, 'proj'), state: 'working', stateAtMs: nowMs, createdAtMs: nowMs - 500,
    transcriptMtimePath: subFixture.file,
  }, { live: true, nowMs, homeDir: subFixture.homeDir });
  assert.equal(subThread[AGY_TRANSCRIPT_PATH], subFixture.file);

  // Remote-cache agy row and local agy row without a transcript path have no `chat`.
  const noPath = agyThread({
    conversationId: OTHER_ID, workspace: path.join(homeDir, 'proj'), state: 'done', stateAtMs: nowMs, createdAtMs: nowMs - 500,
  }, { live: false, nowMs, homeDir });
  const remoteCache = { ...loaded.threads[0], id: 'agy:rc', remoteCache: true };
  const otherBoard = buildSwitchboardDashboard([noPath, remoteCache], [], nowMs);
  for (const item of otherBoard.threads) assert.equal(item.chat, undefined);

  // Member export and merge keep `chat: true` for agy rows without leaking the transcript path.
  const member = { machineId: '1111222233334444', name: 'Desk' };
  const exported = exportLocalSessions(dashboard, member, nowMs);
  assert.equal(JSON.stringify(exported).includes(file), false);
  const checked = validExport({ ...exported, rows: exported.rows.map((item) => ({ ...item, chat: true })),
    phoneMessages: { api: 1, device: true, chat: true, message: true } }, member);
  assert.ok(checked);
  const homeBoard = buildSwitchboardDashboard([], [], nowMs);
  mergePeerRows(homeBoard, [{ member, online: true, lastOkAtMs: nowMs, sessions: checked }], { machineId: 'aaaabbbbccccdddd', name: 'Home' }, nowMs);
  assert.equal(homeBoard.threads.length, 1);
  assert.equal(homeBoard.threads[0].chat, true);
  assert.equal(JSON.stringify(homeBoard.threads[0]).includes(file), false);
});

test('j) server GET /api/threads/<agy>/chat serves turns, tools, paging, ETag 304, member chat, and 404 without path', async (t) => {
  const { homeDir, file } = await agyFixture(t, CONV_ID);
  await writeFile(file, jsonl([
    userStep(1, 1, '<USER_REQUEST>Server prompt.</USER_REQUEST>\n<ADDITIONAL_METADATA>NO_LEAK</ADDITIONAL_METADATA>'),
    modelStep(2, 2, { thinking: 'NO_THINK', content: 'Server reply.', tool_calls: [{ name: 'read_file', args: { Path: 'NO_ARGS' } }] }),
  ]));
  const nowMs = Date.parse('2026-12-10T17:20:00Z');
  const thread = agyThread({
    conversationId: CONV_ID, workspace: path.join(homeDir, 'proj'), state: 'done', stateAtMs: nowMs, createdAtMs: nowMs - 1000,
    transcriptMtimePath: file,
  }, { live: false, nowMs, homeDir });
  const noPath = agyThread({
    conversationId: OTHER_ID, workspace: path.join(homeDir, 'proj'), state: 'done', stateAtMs: nowMs, createdAtMs: nowMs - 1000,
  }, { live: false, nowMs, homeDir });
  const board = buildSwitchboardDashboard([thread, noPath], [], nowMs);

  const server = createAsbServer({
    dashboardWatchPaths: [],
    homeDir,
    sendTextReady: () => true,
    loadDashboard: async () => board,
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;

  // Dashboard JSON never exposes the transcript path.
  const dashRes = await fetch(`${base}/api/dashboard`);
  assert.equal(dashRes.status, 200);
  const dashText = await dashRes.text();
  assert.equal(dashText.includes(file), false);

  const id = `agy:${CONV_ID}`;
  const first = await fetch(`${base}/api/threads/${encodeURIComponent(id)}/chat`);
  assert.equal(first.status, 200);
  const etag = first.headers.get('etag');
  assert.ok(etag);
  const body = await first.json();
  assert.ok(validChatReply(body));
  assert.deepEqual(body.turns.map((turn) => [turn.role, turn.text]), [
    ['user', 'Server prompt.'],
    ['assistant', 'Server reply.'],
  ]);
  for (const marker of ['NO_LEAK', 'NO_THINK', 'NO_ARGS']) assert.equal(JSON.stringify(body).includes(marker), false, marker);

  // Conditional ETag -> 304.
  const notMod = await fetch(`${base}/api/threads/${encodeURIComponent(id)}/chat`, { headers: { 'If-None-Match': etag } });
  assert.equal(notMod.status, 304);

  // Tools query includes tool item with name=label and no args.
  const withTools = await fetch(`${base}/api/threads/${encodeURIComponent(id)}/chat?tools=1`);
  assert.equal(withTools.status, 200);
  const toolsBody = await withTools.json();
  assert.deepEqual(toolsBody.turns.filter((item) => item.role === 'tool'), [
    { role: 'tool', name: 'read_file', label: 'read_file', state: 'done', atMs: atMs(2) },
  ]);

  // Member chat callback (`/peer/v1/chat`) serves the local agy row too.
  const member = await server.chatMember(id, { tools: true });
  assert.equal(member.status, 200);
  assert.equal(member.body.turns.length, 3);

  // Missing transcript path -> 404.
  const missing = await fetch(`${base}/api/threads/${encodeURIComponent(`agy:${OTHER_ID}`)}/chat`);
  assert.deepEqual([missing.status, await missing.json()], [404, { error: 'No chat for this session.' }]);
});
