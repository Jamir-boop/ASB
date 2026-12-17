import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { setTimeout as delay } from 'node:timers/promises';
import { mkdtemp, writeFile, readFile, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { ACTION_AT, createSwitchboardServer, PendingTracker, OFFLINE_MEMBER, QUESTION_AT } from '../src/switchboard.mjs';

const id = '123e4567-e89b-12d3-a456-426614174000';
async function temp(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-drawer-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}
const plain = (state, extra = {}) => ({ providers: [], threads: [{ id, state, nativeUnread: null, completionAtMs: 0, ...extra }] });
const scan = async (tracker, state, extra) => (await tracker.observe(plain(state, extra))).threads[0];
const view = (row) => [row.drawer, row.unread, row.pending];
const stateWarning = (dashboard) => dashboard.providers.find((provider) => provider.id === 'asb-state');
const refused = (tracker, row, enabled) => assert.rejects(tracker.setDrawer(row, enabled), { statusCode: 400 });
// An observed completion at 10 that is put in the drawer.
async function drawn(tracker = new PendingTracker(false)) {
  await scan(tracker, 'idle');
  await scan(tracker, 'working');
  const row = await scan(tracker, 'idle', { completionAtMs: 10 });
  assert.deepEqual(view(row), [false, true, true]);
  await tracker.setDrawer(row, true);
  return { tracker, row };
}

test('a drawer card is read in the list, keeps its mark fields, and survives a scan and a restart', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  const tracker = new PendingTracker(statePath);
  await tracker.setPersistentUnread(false, { threads: [] });
  const { row } = await drawn(tracker);
  const marks = (value) => [value.manualUnread, value.nativeAttention, value.completionAttention, value.failedAttention,
    value.retainedUnread, value.retainedUnreadSource, value.pendingSource];
  assert.deepEqual(view(row), [true, false, false]);
  assert.deepEqual(marks(row), [false, false, true, false, false, '', 'observed-completion']);
  const again = await scan(tracker, 'idle', { completionAtMs: 10 });
  assert.deepEqual([view(again), marks(again)], [[true, false, false], marks(row)]);
  const saved = JSON.parse(await readFile(statePath, 'utf8'));
  assert.deepEqual([saved.version, saved.records[id].drawer, saved.records[id].drawerSeen], [1, 1, 10]);
  assert.deepEqual(Object.keys(saved.records[id]).filter((key) => /^drawer/.test(key)).sort(), ['drawer', 'drawerSeen']);
  const restarted = await new PendingTracker(statePath).observe(plain('idle', { completionAtMs: 10 }));
  assert.deepEqual([view(restarted.threads[0]), stateWarning(restarted)], [[true, false, false], undefined]);

  // Values of the two fields that an unreleased build wrote are ignored.
  await writeFile(statePath, JSON.stringify({ ...saved, records: { [id]: { ...saved.records[id], drawerPending: 'private', drawerNative: -5 } } }));
  const older = new PendingTracker(statePath);
  const kept = await older.observe(plain('idle', { completionAtMs: 10 }));
  assert.deepEqual([view(kept.threads[0]), stateWarning(kept)], [[true, false, false], undefined]);
  assert.deepEqual(Object.keys(older.records[id]).filter((key) => /^drawer/.test(key)).sort(), ['drawer', 'drawerAsk', 'drawerSeen', 'drawerUntil']);

  for (const [drawer, drawerSeen] of [['1', 10], [7, 10], [-1, 10], [true, 10], [1, '10'], [1, -1], [1, null]]) {
    await writeFile(statePath, JSON.stringify({ ...saved, records: { [id]: { ...saved.records[id], drawer, drawerSeen } } }));
    const invalid = new PendingTracker(statePath);
    await invalid.load();
    const name = JSON.stringify([drawer, drawerSeen]);
    assert.deepEqual([invalid.records[id].drawer, invalid.records[id].drawerSeen], drawer === 1 ? [1, 0] : [0, 10], name);
    const loaded = await invalid.observe(plain('idle', { completionAtMs: 10 }));
    assert.deepEqual([view(loaded.threads[0]), stateWarning(loaded), invalid.records[id].drawer], [[false, true, true], undefined, 0], name);
  }
});

test('put and take-out write the state file at once', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  const stored = async () => { const record = JSON.parse(await readFile(statePath, 'utf8')).records[id]; return [record.drawer ?? 0, record.drawerSeen ?? 0]; };
  const { tracker, row } = await drawn(new PendingTracker(statePath));
  assert.deepEqual(await stored(), [1, 10]);
  await tracker.setDrawer(row, false);
  assert.deepEqual(await stored(), [0, 10]);
});

test('only a stored drawer value of 1 with a live mark loads as in the drawer', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  await drawn(new PendingTracker(statePath));
  const saved = JSON.parse(await readFile(statePath, 'utf8'));
  assert.deepEqual([saved.records[id].drawer, saved.records[id].drawerSeen], [1, 10]);
  for (const [drawer, expected] of [[1, [true, false, false]], [7, [false, true, true]]]) {
    await writeFile(statePath, JSON.stringify({ ...saved, records: { [id]: { ...saved.records[id], drawer } } }));
    const loaded = await new PendingTracker(statePath).observe(plain('idle', { completionAtMs: 10 }));
    assert.deepEqual([view(loaded.threads[0]), stateWarning(loaded)], [expected, undefined], String(drawer));
  }
});

test('a card with an observed failure mark goes in the drawer and stays there', async () => {
  const tracker = new PendingTracker(false);
  await scan(tracker, 'idle');
  await scan(tracker, 'working');
  const failed = await scan(tracker, 'idle', { failedAtMs: 10 });
  assert.deepEqual([view(failed), failed.failedAttention, failed.pendingSource], [[false, true, true], true, 'observed-failure']);
  await tracker.setDrawer(failed, true);
  assert.deepEqual(view(failed), [true, false, false]);
  for (const round of [1, 2]) {
    const again = await scan(tracker, 'idle', { failedAtMs: 10 });
    assert.deepEqual([view(again), again.failedAttention, tracker.records[id].drawer], [[true, false, false], true, 1], String(round));
  }
});

test('the user takes a card out of the drawer as a normal unread card', async () => {
  const { tracker, row } = await drawn();
  await tracker.setDrawer(row, false);
  assert.deepEqual(view(row), [false, true, true]);
  assert.deepEqual(view(await scan(tracker, 'idle', { completionAtMs: 10 })), [false, true, true]);
  await refused(tracker, row, false);
});

test('new attention takes a card out of the drawer', async (t) => {
  const dir = await temp(t);
  const flag = async (tracker) => JSON.parse(await readFile(tracker.statePath, 'utf8')).records[id].drawer ?? 0;
  for (const [name, end, attention] of [['completion', { completionAtMs: 20 }, 'completionAttention'],
    ['failure', { completionAtMs: 10, failedAtMs: 20 }, 'failedAttention']]) {
    const { tracker } = await drawn(new PendingTracker(path.join(dir, `${name}.json`)));
    assert.deepEqual(view(await scan(tracker, 'working', { completionAtMs: 10 })), [false, false, false], name);
    assert.equal(await flag(tracker), 0, name);
    const ended = await scan(tracker, 'idle', end);
    assert.deepEqual([view(ended), ended[attention], await flag(tracker)], [[false, true, true], true, 0], name);
  }

  const native = new PendingTracker(path.join(dir, 'native.json'));
  const unread = await scan(native, 'idle', { nativeUnread: true });
  assert.deepEqual([view(unread), unread.nativeAttention], [[false, true, true], true]);
  await native.setDrawer(unread, true);
  assert.deepEqual(view(await scan(native, 'idle', { nativeUnread: true })), [true, false, false]);
  const raised = await scan(native, 'idle', { nativeUnread: true, completionAtMs: 30 });
  assert.deepEqual([view(raised), raised.nativeAttention, await flag(native)], [[false, true, true], true, 0]);

  // A task that starts and ends between two scans has no Working scan.
  for (const [name, end] of [['fast completion', { completionAtMs: 20 }], ['fast failure', { failedAtMs: 20 }]]) {
    const fast = new PendingTracker(path.join(dir, `${name}.json`));
    await scan(fast, 'idle');
    await fast.markUnread(id);
    await fast.setDrawer(await scan(fast, 'idle'), true);
    assert.deepEqual(view(await scan(fast, 'idle')), [true, false, false], name);
    const ended = await scan(fast, 'idle', end);
    assert.deepEqual([view(ended), ended.manualUnread, await flag(fast)], [[false, true, true], true, 0], name);
  }

  const { tracker } = await drawn(new PendingTracker(path.join(dir, 'question.json')));
  const asked = await scan(tracker, 'waiting', { completionAtMs: 10, questionPending: true });
  assert.deepEqual([asked.drawer, asked.pending, asked.questionAttention, asked.pendingSource, await flag(tracker)],
    [false, true, true, 'user-question', 0]);
});

test('a card that starts to work or waits for the user leaves the drawer', async (t) => {
  await t.test('working, then a new completion', async () => {
    const { tracker } = await drawn();
    const working = await scan(tracker, 'working', { completionAtMs: 10 });
    assert.deepEqual([view(working), working.state, tracker.records[id].drawer], [[false, false, false], 'working', 0]);
    const ended = await scan(tracker, 'idle', { completionAtMs: 20 });
    assert.deepEqual([view(ended), ended.completionAttention, ended.pendingSource, tracker.records[id].drawer],
      [[false, true, true], true, 'observed-completion', 0]);
  });

  await t.test('working, then no new result', async () => {
    const { tracker } = await drawn();
    await scan(tracker, 'working', { completionAtMs: 10 });
    for (const round of [1, 2]) {
      const ended = await scan(tracker, 'idle', { completionAtMs: 10 });
      assert.deepEqual([view(ended), tracker.records[id].drawer], [[false, true, true], 0], String(round));
    }
  });

  await t.test('a permission wait', async () => {
    const { tracker } = await drawn();
    const waiting = await scan(tracker, 'waiting', { completionAtMs: 10, questionPending: false });
    assert.deepEqual([waiting.drawer, waiting.pending, waiting.actionAttention, waiting.pendingSource, tracker.records[id].drawer],
      [false, true, true, 'user-action', 0]);
  });

  await t.test('a question while working', async () => {
    const { tracker } = await drawn();
    const asked = await scan(tracker, 'working', { completionAtMs: 10, questionPending: true });
    assert.deepEqual([asked.drawer, asked.questionAttention, asked.pending, asked.pendingSource, tracker.records[id].drawer],
      [false, true, true, 'user-question', 0]);
  });

  await t.test('the saved drawer flag stays clear after a restart', async () => {
    const statePath = path.join(await temp(t), 'pending.json');
    const { tracker } = await drawn(new PendingTracker(statePath));
    await scan(tracker, 'working', { completionAtMs: 10 });
    const flag = async (value) => JSON.parse(await readFile(value.statePath, 'utf8')).records[id].drawer ?? 0;
    assert.equal(await flag(tracker), 0);
    const restarted = new PendingTracker(statePath);
    const ended = await scan(restarted, 'idle', { completionAtMs: 10 });
    assert.deepEqual([view(ended), restarted.records[id].drawer, await flag(restarted)], [[false, true, true], 0, 0]);
  });
});

test('a drawer card keeps its place through one scan that cannot show its mark', async () => {
  for (const away of [{ state: 'unknown' }, { state: 'idle', archived: true }]) {
    const { tracker } = await drawn();
    const name = JSON.stringify(away);
    const { state, ...extra } = away;
    const hidden = await scan(tracker, state, { completionAtMs: 10, questionPending: false, ...extra });
    assert.deepEqual([hidden.drawer, hidden.unread, hidden.completionAttention], [true, false, false], name);
    assert.equal(tracker.records[id].drawer, 1, name);
    const back = await scan(tracker, 'idle', { completionAtMs: 10 });
    assert.deepEqual([view(back), back.completionAttention], [[true, false, false], true], name);
  }
});

test('an unknown or raised native read state with no new result keeps a card in the drawer', async () => {
  const native = new PendingTracker(false);
  await native.setDrawer(await scan(native, 'idle', { nativeUnread: true }), true);
  const nativeAt = native.records[id].nativeAt;
  for (const nativeUnread of [null, true, undefined, true]) {
    assert.deepEqual(view(await scan(native, 'idle', { nativeUnread })), [true, false, false], String(nativeUnread));
    assert.equal(native.records[id].nativeAt, nativeAt, String(nativeUnread));
  }

  const { tracker } = await drawn();
  const raised = await scan(tracker, 'idle', { completionAtMs: 10, nativeUnread: true });
  assert.deepEqual([view(raised), raised.nativeAttention, tracker.records[id].drawer], [[true, false, false], true, 1]);
});

test('a discarded result leaves no new attention after a drawer card starts to work', async () => {
  const marks = { manual: async (tracker) => { await scan(tracker, 'idle'); await tracker.markUnread(id); return {}; },
    completion: async (tracker) => { await scan(tracker, 'idle'); await scan(tracker, 'working'); return { completionAtMs: 10 }; },
    native: async () => ({ nativeUnread: true }) };
  for (const [name, mark] of Object.entries(marks)) {
    const tracker = new PendingTracker(false);
    const extra = await mark(tracker);
    const unread = await scan(tracker, 'idle', extra);
    assert.deepEqual(view(unread), [false, true, true], name);
    await tracker.setDrawer(unread, true);
    const working = await scan(tracker, 'working', extra);
    assert.deepEqual([working.drawer, working.unread], [false, false], name);
    await tracker.setDiscard(working, true);
    const ended = await scan(tracker, 'idle', { ...extra, completionAtMs: 30 });
    assert.deepEqual(view(ended), name === 'manual' ? [false, true, true] : [false, false, false], name);
    assert.deepEqual(view(await scan(tracker, 'idle', { ...extra, completionAtMs: 30 })), view(ended), name);
  }
});

test('a drawer card leaves the drawer when its mark is gone in the original app', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  const native = new PendingTracker(statePath);
  await native.setPersistentUnread(false, { threads: [] });
  await native.setDrawer(await scan(native, 'idle', { nativeUnread: true }), true);
  assert.deepEqual(view(await scan(native, 'idle', { nativeUnread: true })), [true, false, false]);
  assert.deepEqual(view(await scan(native, 'idle', { nativeUnread: false })), [false, false, false]);
  assert.equal(JSON.parse(await readFile(statePath, 'utf8')).records[id].drawer ?? 0, 0);

  for (const persistent of [false, true]) {
    const tracker = new PendingTracker(false);
    await tracker.setPersistentUnread(persistent, { threads: [] });
    await drawn(tracker);
    const read = await scan(tracker, 'idle', { completionAtMs: 10, nativeUnread: false });
    assert.deepEqual([view(read), read.retainedUnread], persistent ? [[true, false, false], true] : [[false, false, false], false], String(persistent));
    assert.equal(tracker.records[id].drawer, persistent ? 1 : 0);
  }
});

test('Read and Unread take a card out of the drawer', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  const { tracker, row } = await drawn(new PendingTracker(statePath));
  await tracker.acknowledge(id); tracker.apply(row);
  assert.deepEqual(view(row), [false, false, false]);
  assert.equal(JSON.parse(await readFile(statePath, 'utf8')).records[id].drawer ?? 0, 0);
  assert.deepEqual(view(await scan(tracker, 'idle', { completionAtMs: 10 })), [false, false, false]);

  const manual = await drawn();
  await manual.tracker.markUnread(id); manual.tracker.apply(manual.row);
  assert.deepEqual([view(manual.row), manual.row.manualUnread], [[false, true, true], true]);
  assert.equal(manual.tracker.records[id].drawer, 0);
});

test('the drawer takes a card with an unread dot or a card that waits for an answer', async () => {
  const tracker = new PendingTracker(false);
  await refused(tracker, { id: 'absent', unread: true }, true);
  const read = await scan(tracker, 'idle');
  assert.equal(read.unread, false);
  await refused(tracker, read, true);
  await refused(tracker, read, false);
  await tracker.markUnread(id);
  const working = await scan(tracker, 'working');
  assert.deepEqual([working.manualUnread, working.unread], [true, false]);
  await refused(tracker, working, true);
  // A Working question (for example while a linked child works) is not a Waiting card and cannot go in the drawer.
  const workingQuestion = await scan(tracker, 'working', { questionPending: true, [QUESTION_AT]: 1 });
  assert.equal(workingQuestion.questionAttention, true);
  await refused(tracker, workingQuestion, true);
  const question = await scan(tracker, 'waiting', { questionPending: true });
  assert.deepEqual([question.unread, question.questionAttention], [true, true]);
  await tracker.setDrawer(question, true);
  assert.deepEqual([tracker.records[id].drawer, view(question), question.questionAttention], [1, [true, false, false], false]);
  await tracker.setDrawer(question, false);
  await tracker.acknowledge(id);
  const action = await scan(tracker, 'waiting', { questionPending: false, actionRequired: true });
  assert.deepEqual([action.unread, action.actionRequired, action.actionAttention], [false, true, true]);
  await tracker.setDrawer(action, true);
  assert.deepEqual([tracker.records[id].drawer, view(action), action.actionAttention], [1, [true, false, false], false]);
  await tracker.setDrawer(action, false);
  await tracker.markUnread(id);
  const unread = await scan(tracker, 'idle');
  await tracker.setDrawer(unread, true);
  await tracker.setDrawer(unread, true);
  assert.deepEqual([tracker.records[id].drawer, view(unread)], [1, [true, false, false]]);
});

test('a waiting card stays in the drawer until it works or asks again', async () => {
  const tracker = new PendingTracker(false);
  await scan(tracker, 'idle');
  const waiting = await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 100 });
  assert.deepEqual([view(waiting), waiting.questionAttention], [[false, false, true], true]);
  await tracker.setDrawer(waiting, true);
  assert.equal(tracker.records[id].drawerAsk, 100);
  // The same question: the card looks read and keeps its place, also after a restart of the scan.
  const same = await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 100 });
  assert.deepEqual([view(same), same.questionAttention, same.pendingSource], [[true, false, false], false, '']);
  // A new question brings it out with its mark.
  const asked = await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 200 });
  assert.deepEqual([view(asked), asked.questionAttention], [[false, false, true], true]);
  // In again, then the answer starts a task: the card leaves the drawer.
  await tracker.setDrawer(asked, true);
  assert.equal((await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 200 })).drawer, true);
  assert.deepEqual(view(await scan(tracker, 'working')), [false, false, false]);
  assert.equal(tracker.records[id].drawer, 0);
  // A permission request: the same wait stays, a new wait after the end of the first one brings the card out.
  const request = await scan(tracker, 'waiting', { actionRequired: true, [ACTION_AT]: 300 });
  await tracker.setDrawer(request, true);
  assert.deepEqual([view(await scan(tracker, 'waiting', { actionRequired: true, [ACTION_AT]: 300 }))], [[true, false, false]]);
  const again = await scan(tracker, 'waiting', { actionRequired: true, [ACTION_AT]: 400 });
  assert.deepEqual([view(again), again.actionAttention], [[false, false, true], true]);
});

test('a read member permission wait stays in the drawer through an offline scan', async () => {
  const tracker = new PendingTracker(false);
  const wait = { remote: true, actionRequired: true, [ACTION_AT]: 100 };
  const row = await scan(tracker, 'waiting', wait);
  await tracker.acknowledge(id);
  tracker.apply(row);
  assert.deepEqual([row.pending, row.actionAttention], [false, false]);
  await tracker.setDrawer(row, true);
  const offline = await scan(tracker, 'unknown', { ...wait, [OFFLINE_MEMBER]: true });
  assert.deepEqual(view(offline), [true, false, false]);
  const back = await scan(tracker, 'waiting', wait);
  assert.deepEqual([view(back), back.actionAttention], [[true, false, false], false]);
});

test('a read local permission wait stays in the drawer on the next scan', async () => {
  const tracker = new PendingTracker(false);
  const wait = { actionRequired: true, [ACTION_AT]: 100 };
  const row = await scan(tracker, 'waiting', wait);
  await tracker.acknowledge(id);
  tracker.apply(row);
  assert.deepEqual([row.pending, row.actionAttention], [false, false]);
  await tracker.setDrawer(row, true);
  assert.deepEqual(view(await scan(tracker, 'waiting', wait)), [true, false, false]);
});

test('a new permission wait with no time leaves the drawer after an observed wait end', async () => {
  const tracker = new PendingTracker(false);
  await scan(tracker, 'idle');
  await tracker.markUnread(id);
  const wait = { remote: true, actionRequired: true };
  await tracker.setDrawer(await scan(tracker, 'waiting', wait), true);
  assert.equal(tracker.records[id].drawerAsk, 1);
  const ended = await scan(tracker, 'idle', { remote: true });
  assert.deepEqual([view(ended), ended.manualUnread], [[true, false, false], true]);
  const again = await scan(tracker, 'waiting', wait);
  assert.deepEqual([view(again), again.actionAttention], [[false, true, true], true]);
});

test('permission waits with no time and no intervening scan stay in the drawer', async () => {
  const tracker = new PendingTracker(false);
  await scan(tracker, 'idle');
  await tracker.markUnread(id);
  const wait = { remote: true, actionRequired: true };
  await tracker.setDrawer(await scan(tracker, 'waiting', wait), true);
  const again = await scan(tracker, 'waiting', wait);
  assert.deepEqual([view(again), again.actionAttention, tracker.records[id].drawerAsk], [[true, false, false], false, 1]);
});

test('a muted Waiting card in the drawer: a new question takes it out, and only a question after the mute start shows', async () => {
  const tracker = new PendingTracker(false);
  await scan(tracker, 'idle');
  const waiting = await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 100 });
  await tracker.setDrawer(waiting, true);
  await tracker.setMuted(waiting, true, 0, 150);
  assert.deepEqual([tracker.records[id].drawer, tracker.records[id].drawerAsk, tracker.records[id].mutedAt], [1, 100, 150]);
  // A question between the drawer-in and the mute start: out of the drawer, but the mute keeps it quiet.
  const early = await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 120 });
  assert.deepEqual([view(early), early.muted, early.questionAttention], [[false, false, false], true, false]);
  // A question after the mute start gets through.
  const late = await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 200 });
  assert.deepEqual([view(late), late.muted, late.questionAttention], [[false, false, true], true, true]);
  // Unmute changes no drawer field; drawer-in changes no mute field.
  await tracker.setMuted(late, false);
  assert.deepEqual([tracker.records[id].drawer, tracker.records[id].drawerAsk], [0, 100]);
  await tracker.setMuted(late, true, 0, 250);
  await tracker.setDrawer(late, true);
  assert.deepEqual([tracker.records[id].drawerAsk, tracker.records[id].muted, tracker.records[id].mutedAt], [200, 1, 250]);
});

test('a Waiting card in the drawer that starts to work with Mark read when done leaves the drawer and gets no dot', async () => {
  const tracker = new PendingTracker(false);
  await scan(tracker, 'idle');
  const waiting = await scan(tracker, 'waiting', { questionPending: true, [QUESTION_AT]: 100 });
  await tracker.setDrawer(waiting, true);
  const working = await scan(tracker, 'working');
  assert.deepEqual([view(working), tracker.records[id].drawer], [[false, false, false], 0]);
  await tracker.setDiscard(working, true);
  assert.equal(tracker.records[id].drawerAsk, 0);
  const done = await scan(tracker, 'idle', { completionAtMs: 300 });
  assert.deepEqual([view(done), done.discardResult, tracker.records[id].drawer], [[false, false, false], false, 0]);
});

async function serve(t, tracker) {
  const server = createSwitchboardServer({ pendingTracker: tracker, openThread: async () => ({ opened: true }),
    loadDashboard: async () => ({ providers: [], threads: [{ id, provider: 'codex', state: 'idle', nativeUnread: null, completionAtMs: 200,
      canOpen: true, appDeepLink: `codex://threads/${id}` }] }) });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (action, body = '{}', headers = {}, thread = id) => fetch(`${base}/api/threads/${thread}/${action}`,
    { method: 'POST', headers: { Origin: base, ...headers }, body });
  return { base, post, row: async () => (await (await fetch(`${base}/api/dashboard`)).json()).threads[0] };
}
async function workingTracker() {
  const tracker = new PendingTracker(false);
  await tracker.observe(plain('working'));
  return tracker;
}

test('drawer-in and drawer-out are local session actions', async (t) => {
  const { post, row } = await serve(t, await workingTracker());
  assert.deepEqual(view(await row()), [false, true, true]);
  const reply = async (response) => [response.status, await response.json()];
  for (const action of ['drawer-in', 'drawer-out']) {
    assert.equal((await post(action, '{"enabled":true}')).status, 400, action);
    assert.equal((await post(action, '[]')).status, 400, action);
    assert.deepEqual(await reply(await post(action, '{}', {}, 'missing')), await reply(await post('mark-read', '{}', {}, 'missing')), action);
    assert.equal((await post(action, '{}', {}, 'missing')).status, 404, action);
    for (const headers of [{ Origin: 'https://example.com' }, { 'Sec-Fetch-Site': 'cross-site' }]) {
      assert.deepEqual(await reply(await post(action, '{}', headers)), await reply(await post('mark-read', '{}', headers)), action);
      assert.equal((await post(action, '{}', headers)).status, 403, action);
    }
  }
  assert.deepEqual(view(await row()), [false, true, true]);
  assert.deepEqual(await reply(await post('drawer-out')), [400, { error: 'Cannot update this ASB session.' }]);
  for (const action of ['drawer-in', 'mark-read', 'mark-unread', 'pin', 'discard-result']) {
    assert.deepEqual(await reply(await post(action, '{}', {}, '%E0%A4%A')), [400, { error: 'Invalid ASB session action.' }], action);
  }
  assert.deepEqual(view(await row()), [false, true, true]);

  const put = await (await post('drawer-in')).json();
  assert.deepEqual([put.changed, put.threadId, view(put.thread), put.thread.completionAttention], [true, id, [true, false, false], true]);
  assert.deepEqual(view(await row()), [true, false, false]);
  assert.equal((await post('drawer-in')).status, 200);
  const out = await (await post('drawer-out')).json();
  assert.deepEqual([out.changed, out.threadId, view(out.thread)], [true, id, [false, true, true]]);
  assert.deepEqual(view(await row()), [false, true, true]);

  await post('drawer-in');
  assert.deepEqual(view((await (await post('mark-read')).json()).thread), [false, false, false]);
  await post('mark-unread'); await post('drawer-in');
  assert.deepEqual(view(await row()), [true, false, false]);
  assert.deepEqual(view((await (await post('mark-unread')).json()).thread), [false, true, true]);
});

test('a successful drawer-in sends one dashboard event with the reason asb-drawer', async (t) => {
  const { base, post, row } = await serve(t, await workingTracker());
  await row();
  let text = '';
  const request = http.get(`${base}/api/events`, (response) => response.on('data', (chunk) => { text += chunk; }));
  request.on('error', () => {});
  t.after(() => request.destroy());
  const until = async (done) => { for (let tries = 0; tries < 200 && !done(); tries += 1) await delay(10); assert.ok(done()); };
  const dashboardEvents = () => [...text.matchAll(/event: dashboard\ndata: (.*)\n/g)].map((match) => JSON.parse(match[1]).reason);
  await until(() => text.includes('event: connected'));
  assert.equal((await post('drawer-in', '{"a":1}')).status, 400);
  assert.equal((await post('drawer-out')).status, 400);
  assert.equal((await post('drawer-in')).status, 200);
  await until(() => dashboardEvents().length > 0);
  await delay(50);
  assert.deepEqual(dashboardEvents(), ['asb-drawer']);
  assert.equal((await post('drawer-out')).status, 200);
  await until(() => dashboardEvents().length > 1);
  assert.deepEqual(dashboardEvents(), ['asb-drawer', 'asb-drawer']);
});

test('a successful open takes a card out of the drawer only when Persistent unread is off', async (t) => {
  for (const persistent of [false, true]) {
    const tracker = await workingTracker();
    await tracker.setPersistentUnread(persistent, { threads: [] });
    const { post, row } = await serve(t, tracker);
    assert.equal((await post('drawer-in')).status, 200);
    assert.equal((await post('open')).status, 200);
    assert.deepEqual(view(await row()), persistent ? [true, false, false] : [false, false, false], String(persistent));
    assert.equal(tracker.records[id].drawer, persistent ? 1 : 0);
  }
});

test('a state file from 1.5.0 loads with no warning and keeps its marks, pins, and Discard', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  const record = { seen: 10, working: 0, pending: 0, ack: 0, manual: 0, retained: '', pendingKind: '', questionSeen: 0, questionAck: 0,
    nativeAt: 0, nativeAck: 0, nativeSeen: 0, discard: 0, discardedAt: 0, discardStart: 0, discardEnd: 0, discardNative: 0 };
  await writeFile(statePath, JSON.stringify({ version: 1, persistentUnread: false, pinnedOrder: ['done', 'manual'], records: {
    done: { ...record, pending: 10 }, manual: { ...record, manual: 1 }, armed: { ...record, working: 1, discard: 1, discardEnd: 10 }, read: record } }));
  const tracker = new PendingTracker(statePath);
  const thread = (name, state) => ({ id: name, state, nativeUnread: null, completionAtMs: 10 });
  const dashboard = await tracker.observe({ providers: [], threads: [thread('done', 'idle'), thread('manual', 'idle'),
    thread('armed', 'working'), thread('read', 'idle')] });
  assert.equal(stateWarning(dashboard), undefined);
  assert.deepEqual(dashboard.pinnedOrder, ['done', 'manual']);
  assert.deepEqual(dashboard.threads.map((row) => [row.id, row.unread, row.pending, row.drawer, row.pinned, row.discardResult, row.pendingSource]), [
    ['done', true, true, false, true, false, 'observed-completion'], ['manual', true, true, false, true, false, 'manual-unread'],
    ['armed', false, false, false, false, true, ''], ['read', false, false, false, false, false, '']]);
  for (const stored of Object.values(tracker.records)) assert.deepEqual([stored.drawer, stored.drawerSeen], [0, 0]);
  await assert.rejects(readFile(`${statePath}.bad`), { code: 'ENOENT' });
});

const now = 1_800_000_000_000;
const hour = 3_600_000;
const timedBoard = (generatedAtMs, extra = {}) => ({ ...plain('idle', { nativeUnread: true, ...extra }), generatedAtMs });

test('an unread drawer timer survives restart and clears at exactly one hour', async (t) => {
  const statePath = path.join(await temp(t), 'pending.json');
  const tracker = new PendingTracker(statePath);
  const [row] = (await tracker.observe(timedBoard(now))).threads;
  await tracker.setDrawer(row, true, now + hour, now);
  const restarted = new PendingTracker(statePath);
  const [before] = (await restarted.observe(timedBoard(now + hour - 1))).threads;
  assert.deepEqual([view(before), before.drawerUntilMs], [[true, false, false], now + hour]);
  const [after] = (await restarted.observe(timedBoard(now + hour))).threads;
  assert.deepEqual([view(after), after.drawerUntilMs], [[false, true, true], 0]);
  assert.deepEqual([restarted.records[id].drawer, restarted.records[id].drawerUntil], [0, 0]);
  const saved = JSON.parse(await readFile(statePath)).records[id];
  assert.equal(saved.drawer ?? saved.drawerUntil, undefined);
});

test('drawer expiry restores a question or permission as Pending', async () => {
  for (const [flag, attention, source] of [['questionPending', 'questionAttention', 'user-question'], ['actionRequired', 'actionAttention', 'user-action']]) {
    const tracker = new PendingTracker(false);
    const at = async (time) => (await tracker.observe(timedBoard(time, { state: 'waiting', nativeUnread: null, [flag]: true }))).threads[0];
    const row = await at(now);
    await tracker.setDrawer(row, true, now + hour, now);
    assert.deepEqual([row.pending, row[attention]], [false, false]);
    const back = await at(now + hour);
    assert.deepEqual([back.drawer, back.drawerUntilMs, back.pending, back[attention], back.pendingSource], [false, 0, true, true, source]);
  }
});

test('drawer timers can move, end early, or change to Always', async () => {
  const tracker = new PendingTracker(false);
  const [row] = (await tracker.observe(timedBoard(now))).threads;
  await tracker.setDrawer(row, true, now + hour, now);
  await tracker.setDrawer(row, true, now + 2 * hour, now + 1000);
  const [kept] = (await tracker.observe(timedBoard(now + hour))).threads;
  assert.equal(kept.drawerUntilMs, now + 2 * hour);
  await tracker.setDrawer(kept, false, 0, now + hour);
  assert.deepEqual([kept.drawer, kept.drawerUntilMs, tracker.records[id].drawerUntil], [false, 0, 0]);
  await tracker.setDrawer(kept, true, now + 2 * hour, now + hour);
  await tracker.setDrawer(kept, true, 0, now + hour);
  const [always] = (await tracker.observe(timedBoard(now + 100 * hour))).threads;
  assert.deepEqual([always.drawer, always.drawerUntilMs, always.pending], [true, 0, false]);
});

test('observe wakes at the earliest drawer end unless another check is earlier', async () => {
  const tracker = new PendingTracker(false);
  const board = (time) => ({ generatedAtMs: time, providers: [], threads: ['a', 'b'].map((id) => ({ id, state: 'waiting' })) });
  const [a, b] = (await tracker.observe(board(now))).threads;
  await tracker.setDrawer(a, true, now + 8 * hour, now);
  await tracker.setDrawer(b, true, now + hour, now);
  assert.equal((await tracker.observe({ ...board(now), nextStatusCheckAtMs: now + 1000 })).nextStatusCheckAtMs, now + 1000);
  assert.equal((await tracker.observe(board(now))).nextStatusCheckAtMs, now + hour);
  assert.equal((await tracker.observe(board(now + hour))).nextStatusCheckAtMs, now + 8 * hour);
  assert.equal((await tracker.observe({ ...board(now + 8 * hour), threads: [] })).nextStatusCheckAtMs, undefined);
  assert.deepEqual([tracker.records.a.drawer, tracker.records.a.drawerUntil], [0, 0]);
});
