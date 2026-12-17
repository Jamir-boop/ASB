import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { readMcodeChat } from '../src/mcode-chat.mjs';
import { MCODE_HISTORY_FILE } from '../src/mcode-data.mjs';
import { createAsbServer } from '../src/asb-server.mjs';
import { validChatReply } from '../src/claude-chat.mjs';
import { buildSwitchboardDashboard } from '../src/switchboard.mjs';

const ID = 'mvs_00000000000000000000000000000001';
const at = (second) => `2026-12-17T11:00:${String(second).padStart(2, '0')}Z`;
const entry = (second, message) => ({ message_id: `m${second}`, turn_id: 'turn-1', message });
const jsonl = (entries) => entries.map((entry) => JSON.stringify(entry)).join('\n') + '\n';

async function fixture(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-mcode-chat-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const file = path.join(dir, 'messages.jsonl');
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, jsonl([
    entry(1, { role: 'user', content: 'Check the build.', timestamp: at(1) }),
    entry(2, { role: 'assistant', stopReason: 'toolUse', timestamp: at(2), content: [
      { type: 'thinking', thinking: 'NO_THINK' }, { type: 'text', text: 'Running it.' },
      { type: 'toolCall', id: 't1', name: 'bash', arguments: { command: 'NO_ARGS' } }] }),
    entry(3, { role: 'toolResult', toolCallId: 't1', toolName: 'bash', timestamp: at(3),
      content: [{ type: 'text', text: 'NO_OUTPUT' }], isError: true }),
    entry(4, { role: 'compactionSummary', summary: 'NO_SUMMARY', timestamp: at(4) }),
    entry(5, { role: 'assistant', stopReason: 'stop', timestamp: at(5), content: [{ type: 'text', text: 'It passes.' }] }),
  ]) + '{"message_id":"broken","mes');
  return { dir, file };
}

test('mcode chat reads the nested Pi-format messages and ignores compaction and a broken tail', async (t) => {
  const { file } = await fixture(t);
  const plain = await readMcodeChat(file);
  assert.deepEqual(plain.turns.map((turn) => [turn.role, turn.text, turn.atMs]), [
    ['user', 'Check the build.', Date.parse(at(1))], ['assistant', 'Running it.', Date.parse(at(2))],
    ['assistant', 'It passes.', Date.parse(at(5))]]);
  const withTools = await readMcodeChat(file, { tools: true });
  assert.deepEqual(withTools.turns.filter((item) => item.role === 'tool'), [
    { role: 'tool', name: 'bash', label: 'bash', state: 'done', atMs: Date.parse(at(2)) },
    { role: 'tool', name: 'bash', label: 'bash', state: 'failed', atMs: Date.parse(at(3)) }]);
  for (const marker of ['NO_THINK', 'NO_ARGS', 'NO_OUTPUT', 'NO_SUMMARY']) assert.ok(!JSON.stringify(withTools).includes(marker), marker);
  assert.equal((await readMcodeChat(file, { limit: 1 })).turns.length, 1);
  await assert.rejects(readMcodeChat('relative.jsonl'));
  await assert.rejects(readMcodeChat(path.join(path.dirname(file), 'missing.jsonl')));
});

test('the local and member chat routes read a local mcode row without exposing its path', async (t) => {
  const { file } = await fixture(t);
  const nowMs = Date.parse('2026-12-17T12:00:00Z');
  const thread = { id: `mcode:${ID}`, externalId: ID, provider: 'mcode', providerLabel: 'MiniMax Code', source: 'mcode',
    surface: 'cli', title: 'Synthetic', cwd: '/work/demo', projectName: 'demo', model: '', archived: false,
    createdAtMs: nowMs - 1000, updatedAtMs: nowMs - 1000, transcriptActivityAtMs: nowMs - 1000, canOpen: false,
    lifecycleRunning: false, mcodeStatus: { state: 'idle', reason: 'The last task ended.' }, [MCODE_HISTORY_FILE]: file };
  const board = buildSwitchboardDashboard([thread], [], nowMs);
  assert.equal(board.threads[0].chat, true);
  const server = createAsbServer({ dashboardWatchPaths: [], sendTextReady: () => true, loadDashboard: async () => board });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const dashboard = await (await fetch(`${base}/api/dashboard`)).text();
  assert.ok(!dashboard.includes(file));
  const reply = await fetch(`${base}/api/threads/${encodeURIComponent(thread.id)}/chat?tools=1`);
  assert.equal(reply.status, 200);
  const body = await reply.json();
  assert.ok(validChatReply(body));
  assert.ok(!JSON.stringify(body).includes(file));
  const member = await server.chatMember(thread.id, { tools: true });
  assert.equal(member.status, 200);
  assert.deepEqual(member.body.turns.map((turn) => turn.text).filter(Boolean), ['Check the build.', 'Running it.', 'It passes.']);
});
