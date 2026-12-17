import test from 'node:test';
import assert from 'node:assert/strict';
import { appendFile, mkdir, mkdtemp, rm, stat, utimes, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { loadPiDashboard, PI_SESSION_FILE, piSessionsDir } from '../src/pi-data.mjs';
import { soundBits } from '../src/asb-sounds.mjs';
import { buildSwitchboardDashboard, PendingTracker } from '../src/switchboard.mjs';

const ID = '0f1e2d3c-4b5a-4697-8877-665544332211';
const nowMs = Date.parse('2026-12-17T12:00:00Z');
const at = (minute) => new Date(nowMs - 60 * 60_000 + minute * 60_000).toISOString();
const header = (id = ID, cwd = '/work/demo') => ({ type: 'session', version: 3, id, timestamp: at(0), cwd });
const message = (minute, message) => ({ type: 'message', id: `a${minute}`, parentId: null, timestamp: at(minute), message });
const assistant = (minute, stopReason, extra = {}) => message(minute, { role: 'assistant', content: [{ type: 'text', text: 'Done.' }],
  stopReason, provider: 'synthetic', model: 'model-1', usage: {}, ...extra });
const jsonl = (entries) => entries.map((entry) => JSON.stringify(entry)).join('\n') + '\n';

async function home(t) {
  const dir = await mkdtemp(path.join(process.env.HOME || os.tmpdir(), 'pi-data-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

async function session(dir, name, entries, mtimeMs = nowMs - 60_000) {
  const folder = path.join(dir, '--work-demo--');
  await mkdir(folder, { recursive: true });
  const file = path.join(folder, name);
  await writeFile(file, typeof entries === 'string' ? entries : jsonl(entries));
  await utimes(file, mtimeMs / 1000, mtimeMs / 1000);
  return file;
}

test('the sessions folder follows PI_CODING_AGENT_SESSION_DIR, then PI_CODING_AGENT_DIR, then ~/.pi/agent', () => {
  const homeDir = path.resolve('/home/someone');
  assert.equal(piSessionsDir({ env: {}, homeDir }), path.join(homeDir, '.pi', 'agent', 'sessions'));
  assert.equal(piSessionsDir({ env: { PI_CODING_AGENT_DIR: '~/agent' }, homeDir }), path.join(homeDir, 'agent', 'sessions'));
  assert.equal(piSessionsDir({ env: { PI_CODING_AGENT_DIR: '/x', PI_CODING_AGENT_SESSION_DIR: ' ~/s ' }, homeDir }), path.join(homeDir, 's'));
});

test('a missing folder is not installed and has no rows', async (t) => {
  const result = await loadPiDashboard({ dataDir: path.join(await home(t), 'none'), nowMs });
  assert.deepEqual([result.provider.installed, result.provider.status, result.threads], [false, 'missing', []]);
});

test('rows: header rules, fields, title rule, 7-day window, and a custom folder with files directly in it', async (t) => {
  const dir = await home(t);
  const file = await session(dir, 'one.jsonl', [header(), { type: 'session_info', name: '  Fix the parser  ' },
    message(1, { role: 'user', content: 'secret prompt text' }), { type: 'model_change' }, { type: 'session_info', name: '   ' },
    { type: 'session_info', name: 'Final title' }, assistant(2, 'stop')]);
  await session(dir, 'cleared.jsonl', [header('11111111-0000-4000-8000-000000000000'), { type: 'session_info', name: 'Old' },
    { type: 'session_info', name: '' }, message(3, { role: 'user', content: 'secret prompt text' })]);
  await session(dir, 'old.jsonl', [header('22222222-0000-4000-8000-000000000000')], nowMs - 8 * 86_400_000);
  await session(dir, 'nocwd.jsonl', [header('33333333-0000-4000-8000-000000000000', 'relative')]);
  await session(dir, 'noheader.jsonl', [message(1, { role: 'user', content: 'x' })]);
  await session(dir, 'badid.jsonl', [{ ...header(), id: 7 }]);
  await writeFile(path.join(dir, 'direct.jsonl'), jsonl([header('44444444-0000-4000-8000-000000000000', '/work/flat')]));
  const result = await loadPiDashboard({ dataDir: dir, nowMs });
  const byId = new Map(result.threads.map((row) => [row.externalId, row]));
  assert.deepEqual([...byId.keys()].sort(), [ID, '11111111-0000-4000-8000-000000000000', '44444444-0000-4000-8000-000000000000'].sort());
  const row = byId.get(ID);
  assert.deepEqual({ ...row }, { id: `pi:${ID}`, externalId: ID, provider: 'pi', providerLabel: 'Pi', source: 'pi', surface: 'cli',
    title: 'Final title', cwd: '/work/demo', projectName: 'demo', model: 'synthetic/model-1', archived: false,
    createdAtMs: Date.parse(at(0)), updatedAtMs: Date.parse(at(2)), transcriptActivityAtMs: Date.parse(at(2)), canOpen: false,
    piStatus: { state: 'idle', reason: 'The last task ended.' }, [PI_SESSION_FILE]: file });
  assert.equal(byId.get('11111111-0000-4000-8000-000000000000').title, 'Pi session 11111111');
  assert.equal(byId.get('44444444-0000-4000-8000-000000000000').updatedAtMs, (await stat(path.join(dir, 'direct.jsonl'))).mtimeMs);
  assert.ok(!JSON.stringify(result).includes('secret prompt'));
  assert.deepEqual(result.provider, { installed: true, status: 'ready', message: '', threadCount: 3 });
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs, maxCount: 1 })).threads.length, 1);
});

test('state: a closed turn is Idle, an open turn is Unknown, never Working, and a file alone raises no attention or sound', async (t) => {
  const dir = await home(t);
  const cases = [
    ['stop', [assistant(2, 'stop')], 'idle'],
    ['length', [assistant(2, 'length')], 'idle'],
    ['error', [assistant(2, 'error', { errorMessage: 'boom' })], 'idle'],
    ['aborted', [assistant(2, 'aborted')], 'idle'],
    ['user', [assistant(1, 'stop'), message(2, { role: 'user', content: 'go' })], 'unknown'],
    ['tooluse', [assistant(2, 'toolUse', { content: [{ type: 'toolCall', id: 't', name: 'bash', arguments: {} }] })], 'unknown'],
    ['toolresult', [message(2, { role: 'toolResult', toolCallId: 't', toolName: 'bash', content: [], isError: true })], 'unknown'],
    ['broken', `${jsonl([header('55555555-0000-4000-8000-000000000000'), assistant(2, 'stop')])}{"type":"message","mess`, 'idle'],
  ];
  for (const [name, entries, state] of cases) {
    const id = name === 'broken' ? '55555555-0000-4000-8000-000000000000' : `${String(cases.findIndex(([n]) => n === name)).padStart(8, '6')}-0000-4000-8000-000000000000`;
    await session(dir, `${name}.jsonl`, typeof entries === 'string' ? entries : [header(id), message(0, { role: 'user', content: 'hi' }), ...entries]);
  }
  const tracker = new PendingTracker(false);
  // Two scans across a whole turn end: the first sees an open turn, the second a closed one. Nothing may raise attention.
  const rows = async (scanNowMs) => (await tracker.observe(buildSwitchboardDashboard((await loadPiDashboard({ dataDir: dir, nowMs })).threads, [], scanNowMs))).threads;
  for (const scanNowMs of [nowMs, nowMs + 1000]) {
    for (const row of await rows(scanNowMs)) {
      const name = path.basename(row[PI_SESSION_FILE], '.jsonl');
      const expected = cases.find(([n]) => n === name)[2];
      assert.equal(row.state, expected, name);
      assert.equal(row.reason, expected === 'idle' ? 'The last task ended.' : 'No live Pi process is known for this session.', name);
      assert.deepEqual([row.lastOutcome, row.failedAtMs, row.completionAtMs, row.pending, soundBits(row), row.chat, row.providerLabel],
        ['', 0, 0, false, 0, true, 'Pi'], name);
    }
  }
  // The open turn of user.jsonl ends: the same row closes with no Done attention or sound.
  await session(dir, 'user.jsonl', [header('66666664-0000-4000-8000-000000000000'), message(0, { role: 'user', content: 'hi' }), assistant(5, 'stop')]);
  const after = await rows(nowMs + 2000);
  assert.equal(after.find((row) => row.externalId === '66666664-0000-4000-8000-000000000000').state, 'idle');
  for (const row of after) assert.deepEqual([row.pending, soundBits(row), row.state === 'working'], [false, 0, false]);
});

test('an unchanged file is not read again, and a changed size or mtime is', async (t) => {
  const dir = await home(t);
  const file = await session(dir, 'cache.jsonl', [header(), { type: 'session_info', name: 'First' }]);
  const info = await stat(file);
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs })).threads[0].title, 'First');
  // Same size and mtime: the cached row stays although the bytes differ.
  await writeFile(file, jsonl([header(), { type: 'session_info', name: 'Other' }]));
  await utimes(file, info.atime, info.mtime);
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs })).threads[0].title, 'First');
  await appendFile(file, jsonl([{ type: 'session_info', name: 'Second' }]));
  await utimes(file, info.atime, info.mtime);
  assert.equal((await loadPiDashboard({ dataDir: dir, nowMs })).threads[0].title, 'Second');
});
