import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { readPiChat } from '../src/pi-chat.mjs';
import { loadPiDashboard } from '../src/pi-data.mjs';
import { createAsbServer } from '../src/asb-server.mjs';
import { validChatReply } from '../src/claude-chat.mjs';
import { buildSwitchboardDashboard } from '../src/switchboard.mjs';

const ID = '0f1e2d3c-4b5a-4697-8877-665544332211';
const at = (second) => `2026-12-17T11:00:${String(second).padStart(2, '0')}Z`;
const message = (second, message) => ({ type: 'message', id: `m${second}`, parentId: null, timestamp: at(second), message });
const jsonl = (entries) => entries.map((entry) => JSON.stringify(entry)).join('\n') + '\n';

async function fixture(t) {
  const dir = await mkdtemp(path.join(process.env.HOME || os.tmpdir(), 'pi-chat-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await mkdir(path.join(dir, '--work--'));
  const file = path.join(dir, '--work--', `2026_${ID}.jsonl`);
  await writeFile(file, jsonl([
    { type: 'session', version: 3, id: ID, timestamp: at(0), cwd: dir },
    message(1, { role: 'user', content: 'Check the build.' }),
    message(2, { role: 'assistant', stopReason: 'toolUse', content: [{ type: 'thinking', thinking: 'NO_THINK' },
      { type: 'text', text: 'Running it.' }, { type: 'toolCall', id: 't1', name: 'bash', arguments: { command: 'NO_ARGS' } }] }),
    message(3, { role: 'toolResult', toolCallId: 't1', toolName: 'bash', content: [{ type: 'text', text: 'NO_OUTPUT' }], isError: true }),
    { type: 'compaction', summary: 'NO_SUMMARY' },
    message(4, { role: 'user', content: [{ type: 'text', text: 'Try again.' }, { type: 'image', data: 'NO_IMAGE' }] }),
    message(5, { role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: 'It passes.' }] }),
  ]) + '{"type":"message","mes');
  return { dir, file };
}

test('the Pi chat has user and assistant text, and with tools a line per tool call and tool error, no thinking or arguments', async (t) => {
  const { file } = await fixture(t);
  const plain = await readPiChat(file);
  assert.ok(validChatReply({ api: 1, threadId: `pi:${ID}`, ...plain }));
  assert.deepEqual(plain.turns.map((turn) => [turn.role, turn.text, turn.atMs]), [
    ['user', 'Check the build.', Date.parse(at(1))], ['assistant', 'Running it.', Date.parse(at(2))],
    ['user', 'Try again.', Date.parse(at(4))], ['assistant', 'It passes.', Date.parse(at(5))]]);
  const withTools = await readPiChat(file, { tools: true });
  assert.ok(validChatReply({ api: 1, threadId: `pi:${ID}`, ...withTools }));
  assert.deepEqual(withTools.turns.filter((item) => item.role === 'tool'), [
    { role: 'tool', name: 'bash', label: 'bash', state: 'done', atMs: Date.parse(at(2)) },
    { role: 'tool', name: 'bash', label: 'bash', state: 'failed', atMs: Date.parse(at(3)) }]);
  for (const marker of ['NO_THINK', 'NO_ARGS', 'NO_OUTPUT', 'NO_SUMMARY', 'NO_IMAGE']) assert.ok(!JSON.stringify(withTools).includes(marker), marker);
  assert.equal((await readPiChat(file, { limit: 1 })).turns.length, 1);
  await assert.rejects(readPiChat('relative.jsonl'));
  await assert.rejects(readPiChat(path.join(path.dirname(file), 'missing.jsonl')));
});

test('the server reads a local Pi row chat and never sends the session file path', async (t) => {
  const { dir, file } = await fixture(t);
  const nowMs = Date.parse('2026-12-17T12:00:00Z');
  const board = buildSwitchboardDashboard((await loadPiDashboard({ dataDir: dir, nowMs })).threads, [], nowMs);
  assert.equal(board.threads[0].chat, true);
  const server = createAsbServer({ dashboardWatchPaths: [], sendTextReady: () => true, loadDashboard: async () => board });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  assert.ok(!(await (await fetch(`${base}/api/dashboard`)).text()).includes(file));
  const reply = await fetch(`${base}/api/threads/${encodeURIComponent(`pi:${ID}`)}/chat?tools=1`);
  assert.equal(reply.status, 200);
  const body = await reply.json();
  assert.ok(validChatReply(body));
  assert.deepEqual(body.turns.filter((turn) => turn.role !== 'tool').map((turn) => turn.text), ['Check the build.', 'Running it.', 'Try again.', 'It passes.']);
  assert.ok(!JSON.stringify(body).includes(file));
});
