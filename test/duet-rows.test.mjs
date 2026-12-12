import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readdir, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { checkDuetItems, DUET_STALE_MS, DUET_DROP_MS, loadDuetRows, removeDuetRows, writeDuetRows } from '../src/duet-rows.mjs';
import { createSwitchboardServer } from '../src/switchboard.mjs';

const now = Date.parse('2026-12-12T22:00:00Z');
const temp = async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-duet-test-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return path.join(dir, 'duet');
};
const items = [
  { id: 'cmsg_1', kind: 'thread', title: 'Fix the parser', status: 'working', updated_at: '2026-12-12T21:50:00Z' },
  { id: 'task-2', kind: 'task', title: 'Pick a venue', status: 'needs_you', detail: 'Which of two venues?' },
  { id: 'task-3', kind: 'task', title: 'Wait for the quote', status: 'waiting' },
  { id: 'task-4', kind: 'task', title: 'Send the invoice', status: 'done', updated_at: '2026-12-12T21:00:00Z' },
];

test('checkDuetItems takes only short one-line text and known values', () => {
  assert.equal(checkDuetItems(items).items.length, 4);
  assert.deepEqual(checkDuetItems([]).items, []);
  const bad = [
    [{ ...items[0], link: 'https://example.com' }, /Unknown item field: link/],
    [{ ...items[0], id: 'a/b' }, /id has/],
    [{ ...items[0], kind: 'chat' }, /thread or task/],
    [{ ...items[0], title: '' }, /title/],
    [{ ...items[0], title: 'x'.repeat(201) }, /title/],
    [{ ...items[0], title: 'one‮two' }, /title/],
    [{ ...items[0], status: 'blocked' }, /status/],
    [{ ...items[0], detail: 'y'.repeat(201) }, /detail/],
    [{ ...items[0], updated_at: 'yesterday' }, /updated_at/],
  ];
  for (const [item, error] of bad) assert.match(checkDuetItems([item]).error, error);
  assert.match(checkDuetItems([items[0], items[0]]).error, /twice/);
  assert.match(checkDuetItems(Array.from({ length: 101 }, (_, index) => ({ ...items[0], id: `t${index}` }))).error, /at most 100/);
  assert.match(checkDuetItems('no').error, /list/);
  // Runs of white space become one space.
  assert.equal(checkDuetItems([{ ...items[0], title: '  Fix   the\tparser ' }]).items[0].title, 'Fix the parser');
});

test('a Duet list becomes read-only rows, Unknown after 3 hours and gone after 7 days', async (t) => {
  const dir = await temp(t);
  assert.deepEqual(await loadDuetRows({ dir, nowMs: now }), []);
  await writeDuetRows(dir, 'default', checkDuetItems(items).items, now - 60_000);
  assert.equal((await stat(path.join(dir, 'default.json'))).mode & 0o777, 0o600);
  assert.equal((await stat(dir)).mode & 0o777, 0o700);
  const rows = await loadDuetRows({ dir, nowMs: now });
  assert.deepEqual(rows.map((row) => [row.id, row.state, row.questionPending, row.reason]), [
    ['duet:default:thread:cmsg_1', 'working', false, 'Claude is working on it.'],
    ['duet:default:task:task-2', 'waiting', true, 'Which of two venues?'],
    ['duet:default:task:task-3', 'idle', false, 'It waits on someone else.'],
    ['duet:default:task:task-4', 'idle', false, 'Done in Claude Duet.'],
  ]);
  const [working, asked, , done] = rows;
  assert.equal(working.updatedAtMs, Date.parse('2026-12-12T21:50:00Z'));
  assert.equal(working.workingSinceMs, working.updatedAtMs);
  assert.equal(asked.updatedAtMs, now - 60_000);
  assert.deepEqual([done.completionAtMs, done.lastOutcome], [Date.parse('2026-12-12T21:00:00Z'), 'task_complete']);
  for (const row of rows) {
    assert.deepEqual([row.provider, row.sourceLabel, row.machineId, row.machineName, row.remote, row.canOpen, row.appDeepLink],
      ['claude-duet', 'Claude Duet', 'claude-duet', 'Claude Duet', true, false, '']);
  }
  // A time after the send is not trusted.
  await writeDuetRows(dir, 'work', [{ ...checkDuetItems(items).items[0], updatedAtMs: now + 3_600_000 }], now);
  const work = (await loadDuetRows({ dir, nowMs: now })).find((row) => row.id.startsWith('duet:work:'));
  assert.deepEqual([work.updatedAtMs, work.sourceLabel], [now, 'Claude Duet (work)']);

  const stale = await loadDuetRows({ dir, nowMs: now - 60_000 + DUET_STALE_MS });
  assert.ok(stale.filter((row) => row.id.startsWith('duet:default:')).every((row) => row.state === 'unknown' && !row.questionPending && !row.completionAtMs));
  assert.equal((await loadDuetRows({ dir, nowMs: now + DUET_DROP_MS })).length, 0);

  // A bad file gives no rows for its label only; an empty list clears a label.
  await writeFile(path.join(dir, 'default.json'), '{', { mode: 0o600 });
  assert.deepEqual((await loadDuetRows({ dir, nowMs: now })).map((row) => row.id), ['duet:work:thread:cmsg_1']);
  await writeDuetRows(dir, 'work', [], now);
  assert.deepEqual(await loadDuetRows({ dir, nowMs: now }), []);
  await removeDuetRows(dir, 'work');
  assert.deepEqual((await readdir(dir)).sort(), ['default.json']);
  await assert.rejects(writeDuetRows(dir, '../x', [], now), /label/);
});

test('the engine adds Duet rows to the board as remote rows with a question for needs_you', async (t) => {
  const dir = await temp(t);
  await writeDuetRows(dir, 'default', checkDuetItems(items).items, now - 60_000);
  const server = createSwitchboardServer({ now: () => now, pendingStatePath: false, palettePath: '', dashboardWatchPaths: [], duetDir: dir,
    loadDashboard: async () => ({ generatedAtMs: now, providers: [], threads: [{ id: 'local-1', title: 'Local', state: 'idle', updatedAtMs: now - 5_000 }] }) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const dashboard = await fetch(`http://127.0.0.1:${server.address().port}/api/dashboard`).then((response) => response.json());
  const byId = Object.fromEntries(dashboard.threads.map((row) => [row.id, row]));
  assert.ok(byId['local-1']);
  assert.equal(byId['duet:default:task:task-2'].pendingSource, 'user-question');
  assert.equal(byId['duet:default:task:task-2'].pending, true);
  assert.equal(byId['duet:default:thread:cmsg_1'].state, 'working');
  assert.ok(dashboard.threads.filter((row) => row.provider === 'claude-duet').every((row) => row.canMessage !== true && row.remote === true));
});
