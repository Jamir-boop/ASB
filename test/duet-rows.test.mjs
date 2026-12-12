import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readdir, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { readFile } from 'node:fs/promises';
import { checkConnectorTitle, checkDuetItems, DUET_KEEP_REMOVED_MS, DUET_STALE_MS, DUET_DROP_MS, loadDuetRows, removeDuetRows, writeDuetRows } from '../src/duet-rows.mjs';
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

test('connector titles count code points and reject controls and format characters', () => {
  const title = '𐐀'.repeat(40);
  assert.equal(checkConnectorTitle(title), title);
  assert.equal(checkConnectorTitle(' One   two '), 'One two');
  for (const bad of [null, '', title + 'x', 'a\tb', 'a b', 'a b', 'a​b']) assert.equal(checkConnectorTitle(bad), null);
});

test('old or invalid account fields use defaults without losing the list', async (t) => {
  const dir = await temp(t);
  await writeDuetRows(dir, 'work', [], now);
  for (const fields of [{}, { app: 'constructor', title: 'bad\nline' }]) {
    await writeFile(path.join(dir, 'work.json'), JSON.stringify({ schema: 1, sentAtMs: now, items, ...fields }));
    const rows = await loadDuetRows({ dir, nowMs: now });
    assert.equal(rows.length, items.length);
    const [row] = rows;
    assert.deepEqual([row.providerLabel, row.sourceLabel, row.machineName], ['Claude Duet', 'work', 'Claude Duet · work']);
  }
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
      ['claude-duet', 'default', 'claude-duet', 'Claude Duet · default', true, false, '']);
  }
  // A time after the send is not trusted.
  await writeDuetRows(dir, 'work', [{ ...checkDuetItems(items).items[0], updatedAtMs: now + 3_600_000 }], now);
  const work = (await loadDuetRows({ dir, nowMs: now })).find((row) => row.id.startsWith('duet:work:'));
  assert.deepEqual([work.updatedAtMs, work.sourceLabel], [now, 'work']);

  const stale = await loadDuetRows({ dir, nowMs: now - 60_000 + DUET_STALE_MS });
  assert.ok(stale.filter((row) => row.id.startsWith('duet:default:')).every((row) => row.state === 'unknown' && !row.questionPending && !row.completionAtMs));
  assert.equal((await loadDuetRows({ dir, nowMs: now + DUET_DROP_MS })).length, 0);

  // A bad file gives no rows for its label only; an empty list keeps a not-done item for 1 hour as removed.
  await writeFile(path.join(dir, 'default.json'), '{', { mode: 0o600 });
  assert.deepEqual((await loadDuetRows({ dir, nowMs: now })).map((row) => row.id), ['duet:work:thread:cmsg_1']);
  await writeDuetRows(dir, 'work', [], now);
  assert.deepEqual((await loadDuetRows({ dir, nowMs: now })).map((row) => [row.id, row.state, row.reason]),
    [['duet:work:thread:cmsg_1', 'idle', 'Removed from the Claude Duet list.']]);
  assert.deepEqual(await loadDuetRows({ dir, nowMs: now + DUET_KEEP_REMOVED_MS }), []);
  await removeDuetRows(dir, 'work');
  assert.deepEqual((await readdir(dir)).sort(), ['default.json']);
  await assert.rejects(writeDuetRows(dir, '../x', [], now), /label/);
  // A caller cannot send removed_at.
  assert.match(checkDuetItems([{ ...items[0], removed_at: '2026-12-12T21:00:00Z' }]).error, /Unknown item field: removed_at/);
});

test('an item that leaves the list stays as done for 1 hour, gives no Done, and a returning item replaces it', async (t) => {
  const dir = await temp(t);
  const list = checkDuetItems(items).items;
  await writeDuetRows(dir, 'default', list, now);
  // task-2 (needs_you) and cmsg_1 (working) leave; task-4 was done and goes at once.
  const later = now + 60_000;
  await writeDuetRows(dir, 'default', [list[2]], later);
  const rows = await loadDuetRows({ dir, nowMs: later });
  const byId = Object.fromEntries(rows.map((row) => [row.id, row]));
  assert.deepEqual(Object.keys(byId).sort(), ['duet:default:task:task-2', 'duet:default:task:task-3', 'duet:default:thread:cmsg_1']);
  for (const id of ['duet:default:task:task-2', 'duet:default:thread:cmsg_1']) {
    const row = byId[id];
    assert.deepEqual([row.state, row.questionPending, row.completionAtMs, row.lastOutcome, row.reason, row.updatedAtMs],
      ['idle', false, undefined, undefined, 'Removed from the Claude Duet list.', later]);
  }
  const saved = JSON.parse(await readFile(path.join(dir, 'default.json'), 'utf8'));
  assert.deepEqual(saved.items.map((item) => [item.id, item.status, item.removed_at ?? null]), [['task-3', 'waiting', null],
    ['cmsg_1', 'done', new Date(later).toISOString()], ['task-2', 'done', new Date(later).toISOString()]]);
  // A later send keeps the first removal time, and the copy goes 1 hour after it.
  await writeDuetRows(dir, 'default', [list[2]], later + DUET_KEEP_REMOVED_MS - 1);
  assert.equal((await loadDuetRows({ dir, nowMs: later + DUET_KEEP_REMOVED_MS - 1 })).length, 3);
  assert.equal((await loadDuetRows({ dir, nowMs: later + DUET_KEEP_REMOVED_MS })).length, 1);
  await writeDuetRows(dir, 'default', [list[2]], later + DUET_KEEP_REMOVED_MS);
  assert.deepEqual(JSON.parse(await readFile(path.join(dir, 'default.json'), 'utf8')).items.map((item) => item.id), ['task-3']);
  // An item that comes back replaces its kept copy.
  await writeDuetRows(dir, 'default', [list[1]], now + 2 * DUET_KEEP_REMOVED_MS);
  await writeDuetRows(dir, 'default', [list[1], list[2]], now + 2 * DUET_KEEP_REMOVED_MS + 1);
  const back = await loadDuetRows({ dir, nowMs: now + 2 * DUET_KEEP_REMOVED_MS + 1 });
  assert.deepEqual(back.map((row) => [row.id, row.state, row.questionPending]).sort(),
    [['duet:default:task:task-2', 'waiting', true], ['duet:default:task:task-3', 'idle', false]]);
});

test('the engine clears a removed needs_you row with no Done, for working and for needs_you items', async (t) => {
  const dir = await temp(t);
  const list = checkDuetItems(items.slice(0, 2)).items;
  let clock = now;
  await writeDuetRows(dir, 'default', list, clock);
  const server = createSwitchboardServer({ now: () => clock, pendingStatePath: false, palettePath: '', dashboardWatchPaths: [], duetDir: dir,
    loadDashboard: async () => ({ generatedAtMs: clock, providers: [], threads: [] }) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const scan = async () => Object.fromEntries((await fetch(`http://127.0.0.1:${server.address().port}/api/dashboard`)
    .then((response) => response.json())).threads.map((row) => [row.id, row]));
  const first = await scan();
  assert.equal(first['duet:default:task:task-2'].pending, true);
  assert.equal(first['duet:default:thread:cmsg_1'].state, 'working');
  clock += 60_000;
  await writeDuetRows(dir, 'default', [], clock);
  const after = await scan();
  for (const id of ['duet:default:task:task-2', 'duet:default:thread:cmsg_1']) {
    assert.equal(after[id].state, 'idle');
    assert.equal(after[id].pending, false, id);
    assert.notEqual(after[id].completionAttention, true, id);
  }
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
