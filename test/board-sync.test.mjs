import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { BOARD_SYNC_MAX_ENTRIES, boardKey, boardRowId, createBoardSync, validBoardBody, wins } from '../src/board-sync.mjs';
import { groupSettingsPath, loadGroupSettings } from '../src/machine-group.mjs';
import { EXPORT_FIELDS } from '../src/machine-peers.mjs';
import { createSoundWatcher } from '../src/asb-sounds.mjs';
import { PendingTracker } from '../src/switchboard.mjs';

const A = 'a'.repeat(16);
const B = 'b'.repeat(16);
const C = 'c'.repeat(16);
const T0 = Date.parse('2026-12-20T10:00:00Z');
// Windows has no mode bits.
const posix = process.platform !== 'win32';
const copy = (value) => JSON.parse(JSON.stringify(value));

async function temp(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-board-sync-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

// Machines that reach each other through their own board sync objects, with one shared clock. The group is a stand-in with the
// functions that src/machine-group.mjs gives.
function network(clock) {
  const machines = new Map();
  const posts = [];
  const add = (machineId, rows, { file = '', members = [A, B] } = {}) => {
    const tracker = new PendingTracker(false);
    const group = {
      on: true, members, online: true,
      self: () => ({ machineId, name: machineId.slice(0, 4) }),
      memberIds: () => group.members,
      boardSyncOn: () => group.on,
      peerStates: () => group.members.filter((id) => id !== machineId && machines.has(id)).map((id) => ({ online: group.online, member: { machineId: id } })),
      fetchMember: async (id, route, { method, body } = {}) => {
        const peer = machines.get(id);
        if (method === 'POST') {
          posts.push([machineId, id, body]);
          return copy(await peer.sync.peerPush(copy(body), machineId));
        }
        return copy(await peer.sync.peerPull(Number(new URL(route, 'https://asb').searchParams.get('since'))));
      },
    };
    let changes = 0;
    const sync = createBoardSync({ file, tracker, group, now: () => clock.now, onChange: () => { changes += 1; }, log: () => {} });
    const machine = { machineId, tracker, group, sync, rows, changes: () => changes,
      // One engine scan: the tracker first, then the board sync, as createSwitchboardServer does.
      async scan() {
        const dashboard = { providers: [], generatedAtMs: clock.now, threads: machine.rows.map((row) => ({ state: 'idle', nativeUnread: null, completionAtMs: 0, ...row })) };
        await tracker.observe(dashboard, group.members);
        if (await sync.scan(dashboard)) for (const row of dashboard.threads) tracker.apply(row, clock.now);
        return dashboard;
      },
      row: async (id) => (await machine.scan()).threads.find((row) => row.id === id),
    };
    machines.set(machineId, machine);
    return machine;
  };
  return { add, posts };
}

test('a card key is the owning machine and its row ID, both ways, for local and member rows', () => {
  assert.equal(boardKey('claude-desktop-code:local_1', A), `${A}:claude-desktop-code:local_1`);
  assert.equal(boardKey(`m:${B}:codex:019`, A), `${B}:codex:019`);
  assert.equal(boardRowId(`${A}:claude-desktop-code:local_1`, A), 'claude-desktop-code:local_1');
  assert.equal(boardRowId(`${B}:codex:019`, A), `m:${B}:codex:019`);
  assert.equal(boardRowId(`${A}:x`, B), `m:${A}:x`);
  // No machine ID yet, a member row of a member, a control character, or a too long ID: no key.
  for (const [rowId, self] of [['x', ''], [`m:${B}:m:${C}:x`, A], ['a\nb', A], ['x'.repeat(513), A]]) assert.equal(boardKey(rowId, self), null, rowId);
  assert.equal(boardRowId('not-a-key', A), null);
});

test('last writer wins per field group: a later time, then the larger origin; at time 0 an on value wins', () => {
  const value = (atMs, origin, on = true) => ({ value: on, atMs, origin });
  assert.equal(wins('pin', value(5, A), null), true);
  assert.equal(wins('pin', value(4, B, false), value(5, A)), false);
  assert.equal(wins('pin', value(6, A, false), value(5, B)), true);
  assert.equal(wins('pin', value(5, B, false), value(5, A)), true);
  assert.equal(wins('pin', value(5, A, false), value(5, B)), false);
  assert.equal(wins('pin', value(0, B, false), value(0, A)), false);
  assert.equal(wins('pin', value(0, A), value(0, B, false)), true);
  assert.equal(wins('read', { value: 'unread', atMs: 0, origin: A }, { value: 'read', atMs: 0, origin: B }), true);
});

test('first sync: each machine keeps its pins and gets the other pins (a union), with its own order first', async () => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const a = add(A, [{ id: 'one' }, { id: 'two' }, { id: `m:${B}:three` }]);
  const b = add(B, [{ id: 'three' }, { id: `m:${A}:one` }, { id: `m:${A}:two` }]);
  // Each machine has its own pins from before the sync.
  a.group.on = b.group.on = false;
  await a.scan(); await b.scan();
  await a.tracker.setPinned('one', true); await a.tracker.setPinned('two', true);
  await b.tracker.setPinned('three', true);
  a.group.on = b.group.on = true;
  await a.sync.pull(B); await b.sync.pull(A);
  await a.scan(); await b.scan();
  assert.deepEqual(a.tracker.pinnedOrder, ['one', 'two', `m:${B}:three`]);
  assert.deepEqual(b.tracker.pinnedOrder, ['three', `m:${A}:one`, `m:${A}:two`]);
  // Another round changes nothing (no ping-pong of the atMs-0 order).
  assert.equal(a.changes() + b.changes(), 2);
  await a.sync.pull(B); await b.sync.pull(A);
  assert.equal(a.changes() + b.changes(), 2);
  // Only a real action can unpin a card on the other machine.
  clock.now += 1000;
  await a.tracker.setPinned('one', false);
  await a.sync.record('one', { pin: { value: false } }, true).then((result) => result.pushed);
  await b.scan();
  // The order of that action is A's order (last writer wins for the whole order).
  assert.deepEqual(b.tracker.pinnedOrder, [`m:${A}:two`, 'three']);
});

test('a pin on A shows on B as its member row, a pin on B shows on A, and an applied entry is not pushed again', async () => {
  const clock = { now: T0 };
  const { add, posts } = network(clock);
  const a = add(A, [{ id: 'x' }, { id: `m:${B}:y` }]);
  const b = add(B, [{ id: 'y' }, { id: `m:${A}:x` }]);
  await a.scan(); await b.scan();
  clock.now += 10;
  await a.tracker.setPinned('x', true);
  await (await a.sync.record('x', { pin: { value: true } }, true)).pushed;
  assert.equal(posts.length, 1);
  assert.equal((await b.row(`m:${A}:x`)).pinned, true);
  clock.now += 10;
  await b.tracker.setPinned('y', true);
  await (await b.sync.record('y', { pin: { value: true } }, true)).pushed;
  assert.equal((await a.row(`m:${B}:y`)).pinned, true);
  assert.deepEqual(posts.map(([from, to]) => [from, to]), [[A, B], [B, A]]);
  // More scans and pulls send nothing: only route actions push.
  await a.scan(); await b.scan(); await a.sync.pull(B); await b.sync.pull(A); await a.scan(); await b.scan();
  assert.equal(posts.length, 2);
  assert.deepEqual(a.tracker.pinnedOrder, ['x', `m:${B}:y`]);
  assert.deepEqual(b.tracker.pinnedOrder, [`m:${A}:x`, 'y']);
});

test('an older entry does not undo a newer one, and the pin order is one value that the last move sets', async () => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const a = add(A, [{ id: 'p' }, { id: 'q' }, { id: 'r' }]);
  const b = add(B, [{ id: `m:${A}:p` }, { id: `m:${A}:q` }, { id: `m:${A}:r` }]);
  await a.scan(); await b.scan();
  for (const id of ['p', 'q', 'r']) {
    clock.now += 10;
    await a.tracker.setPinned(id, true);
    await (await a.sync.record(id, { pin: { value: true } }, true)).pushed;
  }
  await b.scan();
  assert.deepEqual(b.tracker.pinnedOrder, [`m:${A}:p`, `m:${A}:q`, `m:${A}:r`]);
  clock.now += 10;
  await a.tracker.movePin('r', { targetId: 'p', placement: 'before' });
  await (await a.sync.record('r', {}, true)).pushed;
  await b.scan();
  assert.deepEqual(b.tracker.pinnedOrder, [`m:${A}:r`, `m:${A}:p`, `m:${A}:q`]);
  // An older unpin (time before the pin) changes nothing.
  const old = { api: 1, entries: { [`${A}:p`]: { pin: { value: false, atMs: T0, origin: A } } } };
  assert.deepEqual(await b.sync.peerPush(old, A), { status: 200, body: { api: 1 } });
  await b.scan();
  assert.equal(b.tracker.pinnedOrder.includes(`m:${A}:p`), true);
  // The same time: the larger origin wins (B over A).
  const atMs = clock.now + 100;
  await b.sync.peerPush({ api: 1, entries: { [`${A}:q`]: { pin: { value: false, atMs, origin: B } } } }, A);
  await b.sync.peerPush({ api: 1, entries: { [`${A}:q`]: { pin: { value: true, atMs, origin: A } } } }, A);
  await b.scan();
  assert.deepEqual(b.tracker.pinnedOrder, [`m:${A}:r`, `m:${A}:p`]);
});

test('drawer and mute go with their end times and mute start; an end that has passed applies as out or off', async () => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const a = add(A, [{ id: `m:${B}:w`, state: 'waiting' }, { id: `m:${B}:m` }]);
  const b = add(B, [{ id: 'w', state: 'waiting' }, { id: 'm' }]);
  await a.scan(); await b.scan();
  clock.now += 10;
  const until = clock.now + 3_600_000;
  await a.sync.record(`m:${B}:w`, { drawer: { value: true, untilMs: until } }).then((result) => result.pushed);
  await a.sync.record(`m:${B}:m`, { mute: { value: true, untilMs: until, mutedAtMs: clock.now } }).then((result) => result.pushed);
  const drawer = await b.row('w');
  assert.deepEqual([drawer.drawer, drawer.drawerUntilMs], [true, until]);
  const muted = await b.row('m');
  assert.deepEqual([muted.muted, muted.mutedUntilMs, muted.mutedAtMs], [true, until, T0 + 10]);
  // An entry that comes after its end: out of the drawer, mute off.
  clock.now += 10;
  await b.sync.peerPush({ api: 1, entries: { [`${B}:w`]: { drawer: { value: true, untilMs: clock.now - 1, atMs: clock.now, origin: A } },
    [`${B}:m`]: { mute: { value: true, untilMs: clock.now - 1, mutedAtMs: clock.now, atMs: clock.now, origin: A } } } }, A);
  assert.deepEqual([(await b.row('w')).drawer, (await b.row('m')).muted], [false, false]);
  // A drawer-in that the tracker refuses (an Idle card that is read) stays stored and changes nothing.
  clock.now += 10;
  await b.sync.peerPush({ api: 1, entries: { [`${B}:m`]: { drawer: { value: true, untilMs: 0, atMs: clock.now, origin: A } } } }, A);
  assert.equal((await b.row('m')).drawer, false);
});

test('a synced Read never hides a newer result or a pending question; a synced Unread applies as the action', async () => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const b = add(B, [{ id: 'done', state: 'working' }, { id: 'ask', state: 'working' }]);
  add(A, []);
  await b.scan();
  b.rows = [{ id: 'done', completionAtMs: T0 + 500 }, { id: 'ask', state: 'waiting', questionPending: true }];
  assert.equal((await b.row('done')).completionAttention, true);
  const read = (key, atMs) => b.sync.peerPush({ api: 1, entries: { [`${B}:${key}`]: { read: { value: 'read', atMs, origin: A } } } }, A);
  await read('done', T0 + 400);
  assert.equal((await b.row('done')).completionAttention, true);
  await read('ask', T0 + 900);
  assert.equal((await b.row('ask')).questionAttention, true);
  await read('done', T0 + 600);
  assert.equal((await b.row('done')).completionAttention, false);
  await b.sync.peerPush({ api: 1, entries: { [`${B}:done`]: { read: { value: 'unread', atMs: T0 + 700, origin: A } } } }, A);
  assert.equal((await b.row('done')).manualUnread, true);
});

test('a peer time is clamped to the receiver clock plus 5 minutes, and the same clamped entry is not newer when it comes again', async () => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const b = add(B, [{ id: 'x' }]);
  add(A, []);
  await b.scan();
  const future = T0 + 86_400_000;
  const body = { api: 1, entries: { [`${B}:x`]: { pin: { value: true, atMs: future, origin: A } } } };
  await b.sync.peerPush(copy(body), A);
  const pulled = (await b.sync.peerPull(0)).body.entries[`${B}:x`].pin;
  assert.deepEqual(pulled, { value: true, atMs: T0 + 300_000, origin: A });
  assert.equal((await b.row('x')).pinned, true);
  const changes = b.changes();
  clock.now += 60_000;
  await b.sync.peerPush(copy(body), A);
  assert.equal(b.changes(), changes);
  // A local unpin later than the clamp wins.
  clock.now = T0 + 400_000;
  await b.tracker.setPinned('x', false);
  await b.sync.record('x', { pin: { value: false } }, true);
  assert.equal((await b.row('x')).pinned, false);
  assert.equal((await b.sync.peerPull(0)).body.entries[`${B}:x`].pin.value, false);
});

test('sync off: the peer route answers 409, no pull or apply, the local state stays; turning it on pulls', async () => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const a = add(A, [{ id: 'x' }]);
  const b = add(B, [{ id: `m:${A}:x` }, { id: 'own' }]);
  await a.scan(); await b.scan();
  b.group.on = false;
  await b.tracker.setPinned('own', true);
  clock.now += 10;
  await a.tracker.setPinned('x', true);
  const result = await a.sync.record('x', { pin: { value: true } }, true);
  assert.deepEqual(await result.pushed, [{ status: 409, body: { error: 'board-sync-off' } }]);
  assert.deepEqual(await b.sync.peerPull(0), { status: 409, body: { error: 'board-sync-off' } });
  await b.sync.pull(A);
  await b.scan();
  assert.deepEqual(b.tracker.pinnedOrder, ['own']);
  b.group.on = true;
  await b.sync.resume();
  await b.scan();
  // A's real pin order (after the turn-on of A) wins over the atMs-0 order of B; the pin of B stays.
  assert.deepEqual(b.tracker.pinnedOrder, [`m:${A}:x`, 'own']);
});

test('the peer body is schema checked: size, keys, fields, and origins of current members only', async (t) => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const file = path.join(await temp(t), 'board-sync.json');
  const b = add(B, [{ id: 'x' }], { file, members: [A, B, C] });
  await b.scan();
  const pin = (origin = A, atMs = T0) => ({ pin: { value: true, atMs, origin } });
  const bad = (body) => assert.equal(validBoardBody(body), null, JSON.stringify(body).slice(0, 200));
  bad({ api: 1, entries: Object.fromEntries(Array.from({ length: BOARD_SYNC_MAX_ENTRIES + 1 }, (_, index) => [`${A}:s${index}`, pin()])) });
  assert.ok(validBoardBody({ api: 1, entries: Object.fromEntries(Array.from({ length: BOARD_SYNC_MAX_ENTRIES }, (_, index) => [`${A}:s${index}`, pin()])) }));
  for (const body of [
    { api: 2, entries: {} }, { api: 1, entries: {}, extra: 1 }, { api: 1, entries: [] }, { api: 1, entries: { 'xyz:1': pin() } },
    { api: 1, entries: { [`${A}:m:${B}:x`]: pin() } }, { api: 1, entries: { [`${A}:x`]: {} } },
    { api: 1, entries: { [`${A}:x`]: { pin: { value: true, atMs: T0, origin: A, note: 'x' } } } },
    { api: 1, entries: { [`${A}:x`]: { label: { value: true, atMs: T0, origin: A } } } },
    { api: 1, entries: { [`${A}:x`]: { pin: { value: 'yes', atMs: T0, origin: A } } } },
    { api: 1, entries: { [`${A}:x`]: { mute: { value: true, untilMs: 0, atMs: T0, origin: A } } } },
    { api: 1, entries: { [`${A}:x`]: { read: { value: 'seen', atMs: T0, origin: A } } } },
    { api: 1, entries: { [`${A}:x`]: { pin: { value: true, atMs: -1, origin: A } } } },
    { api: 1, entries: {}, pinOrder: { value: [`${A}:x`, `${A}:x`], atMs: T0, origin: A } },
  ]) bad(body);
  const invalid = { status: 400, body: { error: 'Invalid board state.' } };
  assert.deepEqual(await b.sync.peerPush({ api: 1, entries: { 'xyz:1': pin() } }, A), invalid);
  // An origin that is not a member (a machine that left) refuses the body.
  assert.deepEqual(await b.sync.peerPush({ api: 1, entries: { [`${B}:x`]: pin('d'.repeat(16)) } }, A), invalid);
  assert.deepEqual(await b.sync.peerPush({ api: 1, entries: { [`${B}:x`]: pin(C) } }, A), { status: 200, body: { api: 1 } });
  if (posix) assert.equal(((await stat(file)).mode & 0o777), 0o600);
  assert.deepEqual(Object.keys((await b.sync.peerPull(0)).body.entries), [`${B}:x`]);
  // C leaves: the pull reply and the saved file drop its entries.
  b.group.members = [A, B];
  assert.equal((await b.sync.peerPull(0)).body.entries[`${B}:x`]?.pin, undefined);
  assert.equal(JSON.stringify(JSON.parse(await readFile(file, 'utf8')).entries).includes(C), false);
  assert.deepEqual(await b.sync.peerPush({ api: 1, entries: { [`${B}:x`]: pin(C, T0 + 5) } }, A), invalid);
});

test('a key for a session that this machine does not list waits and applies when the row appears, also after a restart', async (t) => {
  const clock = { now: T0 };
  const { add } = network(clock);
  const file = path.join(await temp(t), 'board-sync.json');
  const b = add(B, [], { file });
  add(A, []);
  await b.scan();
  await b.sync.peerPush({ api: 1, entries: { [`${A}:later`]: { pin: { value: true, atMs: T0 + 1, origin: A } } } }, A);
  await b.scan();
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')).waiting, [`${A}:later\npin`]);
  // A new engine with the same file applies it when the row appears.
  const again = add(B, [{ id: `m:${A}:later` }], { file });
  assert.equal((await again.row(`m:${A}:later`)).pinned, true);
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')).waiting, []);
  // Entries that this machine stored more than 30 days ago go at the next save.
  clock.now += 31 * 86_400_000;
  await again.sync.peerPush({ api: 1, entries: { [`${A}:new`]: { pin: { value: true, atMs: clock.now, origin: A } } } }, A);
  const saved = JSON.parse(await readFile(file, 'utf8'));
  assert.deepEqual([Object.keys(saved.entries), saved.pinOrder], [[`${A}:new`], undefined]);
});

test('board sync is on by default: no settings file, or a file without the key', async (t) => {
  const dir = await temp(t);
  const group = path.join(dir, 'group.json');
  assert.equal(groupSettingsPath(group), path.join(dir, 'group-settings.json'));
  assert.equal((await loadGroupSettings(group)).boardSync, true);
  await writeFile(groupSettingsPath(group), JSON.stringify({ schema: 1 }));
  assert.equal((await loadGroupSettings(group)).boardSync, true);
  await writeFile(groupSettingsPath(group), JSON.stringify({ schema: 1, boardSync: false }));
  assert.equal((await loadGroupSettings(group)).boardSync, false);
});

test('the member session export carries no pin, read, mute, or drawer field', () => {
  for (const field of ['pinned', 'pinIndex', 'manualUnread', 'unread', 'drawer', 'drawerUntilMs', 'muted', 'mutedUntilMs', 'mutedAtMs', 'pending']) {
    assert.equal(Object.hasOwn(EXPORT_FIELDS, field), false, field);
  }
});

test('a quiet sound update moves the baseline and plays nothing', () => {
  const played = [];
  const watch = createSoundWatcher((kind) => played.push(kind));
  const row = (extra) => ({ id: 'a', state: 'idle', ...extra });
  watch({ threads: [row({ completionAttention: false })] });
  watch({ threads: [row({ completionAttention: true })] }, { quiet: true });
  watch({ threads: [row({ completionAttention: true })] });
  assert.deepEqual(played, []);
});

test('a second load() during the first read waits for the records, so the first sync imports the saved pins', async () => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-load-race-'));
  try {
    const file = path.join(dir, 'pending.json');
    const record = { seen: 1, working: 0, pending: 0, ack: 0 };
    await writeFile(file, JSON.stringify({ version: 1, records: { a: record }, pinnedOrder: ['a'], persistentUnread: true }));
    const tracker = new PendingTracker(file);
    const first = tracker.load();
    await tracker.load();
    assert.deepEqual(tracker.pinnedOrder, ['a']);
    await first;
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
