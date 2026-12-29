// Makes board-marks.json: what the tracker, the board sync, the store of phone requests, and the sounds of the baseline give for random input (always the
// same input).
// Use: ASB_BASELINE=<baseline folder> node make-board-marks.mjs [<lists of tracker steps>] > board-marks.json
// The other tables have a part of this count. A larger count or another SEED gives a longer check:
// `ASB_BOARD_MARKS=<file> cargo test -p asb-engine --test baseline part_marks::oracle`. With FULL=1, the file has the texts and not only their hashes, so
// a failure shows the difference.
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const { ACTION_AT, buildSwitchboardDashboard, OFFLINE_MEMBER, PendingTracker, QUESTION_AT } = await load('switchboard.mjs');
const { boardKey, createBoardSync, validBoardBody, wins } = await load('board-sync.mjs');
const { answersFor, checkedApproval, checkedDecision, checkedQuestions, createClaudeQuestions } = await load('claude-questions.mjs');
const { createSoundWatcher, soundBaseline, soundEvents } = await load('asb-sounds.mjs');
// The baseline does not export this Symbol.
const DISCARD_TASK = Object.getOwnPropertySymbols(buildSwitchboardDashboard([{ id: 'one', provider: 'codex' }], [], 1).threads[0])
  .find((symbol) => symbol.description === 'ASB discard task signals');
if (!DISCARD_TASK) throw new Error('no Discard task');
const count = Number(process.argv[2] ?? 120);
const folder = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-marks-'));
process.on('exit', () => fs.rmSync(folder, { recursive: true, force: true }));

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261223);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const list = (length, make) => Array.from({ length }, (_, index) => make(index));

const digest = (text) => `#${createHash('sha256').update(text).digest('hex').slice(0, 16)}`;
// A text of the result: a long one is only its hash.
const result = (value) => {
  const text = typeof value === 'string' ? value : JSON.stringify(value) ?? 'undefined';
  return process.env.FULL || text.length <= 40 ? text : digest(text);
};
const contents = (file) => { try { return fs.readFileSync(file, 'utf8'); } catch { return null; } };
const failure = (error) => [error.message, error.statusCode, error.expose === true];

const DAY = 86_400_000;
const HOUR = 3_600_000;
const START = Date.parse('2026-10-07T22:30:00Z');
let clock = START;
Date.now = () => clock;
const tick = () => { clock += pick([0, 0, 0, 1, 1, 2, 1000, 60_000, HOUR, HOUR, 2 * HOUR, DAY, ...(chance(0.1) ? [31 * DAY] : [])]); };
const near = (...extra) => pick([0, 1, clock - 2, clock - 1, clock, clock, clock + 1, clock + HOUR, ...extra]);
const A = 'a'.repeat(16), B = 'b'.repeat(16), C = 'c'.repeat(16);

// The Symbols of a row have a name with `@`.
const HIDDEN = { '@question': QUESTION_AT, '@action': ACTION_AT, '@offline': OFFLINE_MEMBER, '@task': DISCARD_TASK };
const rowOf = (fields) => Object.entries(fields).reduce((row, [key, value]) => {
  if (key === '@task') Object.defineProperty(row, DISCARD_TASK, { value: { atMs: value[0], kind: value[1], rootStart: value[2], rootEnd: value[3] } });
  else if (HIDDEN[key]) Object.defineProperty(row, HIDDEN[key], { value, writable: true, enumerable: key === '@offline' });
  else row[key] = value;
  return row;
}, {});

// The next fields of a row: most of them stay, so that a list has long stretches of one task.
function nextFields(old) {
  const row = { ...old };
  const change = (part, key, values) => {
    if (!chance(part)) return;
    const value = values();
    if (value === undefined) delete row[key]; else row[key] = value;
  };
  const times = () => near(old.completionAtMs ?? 0, old['@question'] ?? 0, old['@action'] ?? 0);
  change(0.5, 'state', () => pick(['working', 'working', 'idle', 'idle', 'idle', 'waiting', 'unknown']));
  change(0.4, 'completionAtMs', () => pick([undefined, times(), times(), times(), times(), ...(chance(0.05) ? [-5, 1.5] : [])]));
  change(0.25, 'failedAtMs', () => pick([undefined, 0, 0, times(), times()]));
  change(0.25, 'nativeUnread', () => pick([undefined, null, null, null, true, true, false]));
  change(0.25, 'questionPending', () => pick([undefined, false, false, true, true]));
  change(0.25, 'actionRequired', () => pick([undefined, undefined, null, false, true]));
  change(0.25, 'lastOutcome', () => pick([undefined, '', '', 'failed', 'limit', 'stopped']));
  change(0.1, 'archived', () => pick([undefined, false, false, true]));
  change(0.1, 'processEnded', () => pick([undefined, undefined, false, true]));
  change(0.1, 'provider', () => pick(['codex', 'antigravity', 'claude-desktop-code']));
  change(0.1, 'reason', () => pick([undefined, 'No news from the agy session for 10 minutes.', 'Other']));
  change(0.3, '@question', () => pick([undefined, times(), times()]));
  change(0.3, '@action', () => pick([undefined, times(), times()]));
  change(0.1, '@offline', () => pick([undefined, true]));
  change(0.5, '@task', () => pick([undefined, [row.completionAtMs || row.failedAtMs || 0, pick(['task_complete', 'task_complete', 'failed', 'turn_aborted', '']), times(), times()],
    [times(), pick(['task_complete', 'failed', 'turn_aborted', '']), times(), times()]]));
  return row;
}

const RECORD_KEYS = ['seen', 'working', 'pending', 'ack', 'manual', 'retained', 'pendingKind', 'questionSeen', 'questionAck', 'actionSeen', 'actionAck', 'nativeAt', 'nativeAck',
  'nativeSeen', 'discard', 'discardNext', 'discardedAt', 'discardStart', 'discardEnd', 'discardNative', 'drawer', 'drawerUntil', 'drawerSeen', 'drawerAsk', 'muted', 'mutedUntil',
  'mutedAt', 'lastSeen'];
const strange = [undefined, null, -1, 0, 1, 2, 1.5, '1', 'x', true, false, [], {}, 2 ** 53, 'failed', 'native-unread', 'observed-completion', 'observed-failure', 'user-question'];
const savedRecord = () => pick([...Array(12).fill(() => {
  const record = { seen: near(), working: int(2), pending: near(), ack: near() };
  for (const key of RECORD_KEYS.slice(4)) {
    if (chance(0.3)) record[key] = key === 'retained' ? pick(strange.slice(-4)) : key === 'pendingKind' ? 'failed' : pick([1, 1, 1, near(), clock - 31 * DAY, clock - DAY]);
  }
  if (chance(0.15)) record[pick(RECORD_KEYS)] = pick(strange);
  return record;
}), () => pick(strange)])();
const IDS = ['one', 'two', '7', `m:${A}:x`, `m:${B}:y`, `m:${A}`, '__proto__', 'constructor'];
const objectOf = (entries) => `{${entries.map(([key, value]) => `${JSON.stringify(key)}:${JSON.stringify(value) ?? 'null'}`).join(',')}}`;
function savedState(ids = IDS) {
  const records = pick([...Array(9).fill(() => objectOf(list(int(5), () => [pick(ids), savedRecord()]))), () => JSON.stringify(pick([[], [savedRecord()], null, 5, 'x', {}])), () => '1e999'])();
  const parts = [['version', pick([1, 1, 1, 1, 1, 1, 1, '1', 2, null])], ['pinnedOrder', pick([undefined, list(int(4), () => pick([...ids, ...ids, 5, null])), 'x', {}])],
    ['persistentUnread', pick([undefined, true, false, null, 0, 'false'])]].filter(([, value]) => value !== undefined);
  const text = `{"records":${records},${objectOf(parts).slice(1)}`;
  return pick([...Array(12).fill(text), text.slice(0, int(text.length)), `\ufeff${text}`, '', 'null', '5', '[]', '"x"', '{}', '{"version":1}', `${text}x`]);
}

const nextCheck = (board) => board.nextStatusCheckAtMs === undefined || board.nextStatusCheckAtMs === Infinity ? null : board.nextStatusCheckAtMs;
const boardResult = (board) => [board.threads, board.providers, board.pinnedOrder, board.persistentUnread, nextCheck(board)];

// 1. Lists of steps for one tracker.
async function trackerList(number) {
  const file = path.join(folder, `tracker-${number}`, 'state', 'pending.json');
  const blocker = `${file}.${process.pid}.tmp`;
  clock = START + int(3) * HOUR;
  const ids = list(1 + int(4), () => pick(IDS)).filter((id, index, all) => all.indexOf(id) === index);
  let fields = ids.map((id) => ({ id, state: pick(['idle', 'working']), nativeUnread: null }));
  let tracker = new PendingTracker(file);
  let board = { threads: [] };
  const steps = [];
  const run = async (step, work) => {
    let reply;
    try { reply = await work(); } catch (error) { reply = failure(error); }
    // The reply is made after the step, because an action changes its row.
    steps.push([clock, ...step, result([typeof reply === 'function' ? reply() : reply, tracker.warning, tracker.writeCount, contents(file), contents(`${file}.bad`)])]);
  };
  const scan = async (part = 0.95) => {
    fields = fields.map(nextFields);
    const rows = fields.filter(() => chance(part));
    const at = pick([clock, clock, clock, clock, clock, 0]);
    const next = pick([null, null, null, 0, clock + 1, clock + HOUR]);
    const members = pick([null, null, null, [A, B], [A], []]);
    board = { generatedAtMs: at, providers: [], threads: rows.map(rowOf) };
    if (next !== null) Object.defineProperty(board, 'nextStatusCheckAtMs', { value: next, configurable: true });
    await run(['scan', at, rows, next, members], async () => { await tracker.observe(board, members); return boardResult(board); });
  };
  const act = async (name, args, work) => {
    if (!board.threads.length) return;
    const index = int(board.threads.length);
    const row = board.threads[index];
    await run([name, index, ...args], async () => { const reply = await work(row); return () => [reply ?? null, row]; });
  };
  // A new root task in an armed row: the start and the end of the root are near the start of the arm.
  const root = () => {
    if (!board.threads.length) return null;
    const row = board.threads[int(board.threads.length)];
    const [atMs, kind, start] = fields.find((item) => item.id === row.id)['@task'] ?? [0, '', 0];
    fields = fields.map((item) => item.id === row.id ? { ...item, state: 'working', '@task': [atMs, kind, start + pick([0, 1, 2]), start + pick([-1, 0, 1])] } : item);
    board = { generatedAtMs: clock, providers: [], threads: fields.map(rowOf) };
    return run(['scan', clock, fields, null, null], async () => { await tracker.observe(board, null); return boardResult(board); });
  };
  const until = () => pick([0, 0, clock - 1, clock, clock + 1, clock + HOUR, clock + 2 * HOUR]);
  const actions = {
    read: () => act('read', [], async (row) => { await tracker.acknowledge(row.id); tracker.apply(row); }),
    unread: () => act('unread', [], async (row) => { await tracker.markUnread(row.id); tracker.apply(row); }),
    drawer: () => { const on = chance(0.75), end = until(); return act('drawer', [on, end], (row) => tracker.setDrawer(row, on, end, clock)); },
    mute: () => { const on = chance(0.7), end = until(); return act('mute', [on, end], (row) => tracker.setMuted(row, on, end, clock)); },
    discard: () => { const on = chance(0.8), next = chance(0.5); return act('discard', [on, next], (row) => tracker.setDiscard(row, on, next)); },
    pin: () => { const on = chance(0.75); return act('pin', [on], async (row) => { const order = await tracker.setPinned(row.id, on); tracker.apply(row); return order; }); },
    move: () => {
      const body = pick([{ direction: 'up' }, { direction: 'down' }, { targetId: pick(IDS), placement: 'before' }, { targetId: pick(IDS), placement: 'after' }]);
      return act('move', [body], async (row) => { const order = await tracker.movePin(row.id, body); tracker.apply(row); return order; });
    },
    persistent: () => { const on = chance(0.5); return run(['persistent', on], async () => { await tracker.setPersistentUnread(on, board); return [board.threads, board.persistentUnread]; }); },
    apply: () => run(['apply'], () => { for (const row of board.threads) tracker.apply(row, clock); return board.threads; }),
    restart: () => { tracker = new PendingTracker(file); return run(['restart'], async () => { await tracker.load(); return null; }); },
    file: () => {
      const text = savedState(ids);
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, text);
      tracker = new PendingTracker(file);
      return run(['file', text], async () => { await tracker.load(); return null; });
    },
    block: () => { if (!fs.existsSync(blocker)) fs.mkdirSync(blocker, { recursive: true }); return run(['block'], () => null); },
  };
  const names = ['read', 'read', 'unread', 'unread', 'drawer', 'drawer', 'drawer', 'drawer', 'mute', 'mute', 'mute', 'discard', 'discard', 'discard', 'pin', 'pin', 'move', 'persistent', 'apply',
    'restart', ...(chance(0.3) ? ['file', 'block'] : [])];
  if (chance(0.3)) await actions.persistent();
  const length = 20 + int(21);
  while (steps.length < length) {
    if (chance(0.03)) {
      // The limit of 30 days, with some rows gone.
      clock = Math.floor(clock / DAY) * DAY + 30 * DAY + pick([-1, 0, 1]);
      await scan(0.4);
    } else if (chance(0.06)) {
      const index = int(Math.max(1, board.threads.length));
      const row = board.threads[index];
      if (row?.state === 'working') await run(['discard', index, true, false], async () => { await tracker.setDiscard(row, true, false); return () => [null, row]; });
      await root();
    }
    tick();
    if (fs.existsSync(blocker) && fs.statSync(blocker).isDirectory() && chance(0.4)) { fs.rmdirSync(blocker); await run(['unblock'], () => null); }
    await (chance(0.6) ? scan() : actions[pick(names)]());
  }
  fs.rmSync(path.join(folder, `tracker-${number}`), { recursive: true });
  return steps;
}

// 2. One scan after the load of a random file.
async function trackerLoad(number) {
  const file = path.join(folder, `load-${number}.json`);
  clock = START;
  const text = savedState();
  fs.writeFileSync(file, text);
  const tracker = new PendingTracker(file);
  const rows = IDS.slice(0, 4).map((id) => ({ id, state: 'idle', nativeUnread: null }));
  const board = { generatedAtMs: clock, providers: [], threads: rows.map(rowOf) };
  await tracker.observe(board, [A]);
  const saved = [boardResult(board), contents(file), contents(`${file}.bad`)];
  fs.rmSync(file);
  return [text, rows, result(saved)];
}

// 3. Machines of one group. All of them hold each other in memory.
const syncValue = (name, origin, atMs) => ({ ...{ pin: () => ({ value: chance(0.6) }), drawer: () => ({ value: chance(0.7), untilMs: pick([0, clock + HOUR, clock]) }),
  mute: () => ({ value: chance(0.7), untilMs: pick([0, clock + HOUR, clock]), mutedAtMs: pick([0, clock, clock + 10 * 60_000]) }), read: () => ({ value: pick(['read', 'unread']) }) }[name](), atMs, origin });
const syncTimes = () => pick([0, 0, 0, 0, clock - DAY, clock - 1, clock, clock, clock, clock + 1, clock + 5 * 60_000 - 1, clock + 5 * 60_000, clock + 5 * 60_000 + 1, clock + DAY]);
const syncKeys = () => pick([...Array(5).fill(`${A}:one`), `${A}:one`, `${A}:two`, `${B}:one`, `${B}:x`, `${C}:one`, `${A}:\ud83d`, `${B}:😀`]);
const damaged = [undefined, null, -1, 1.5, 'x', true, [], {}, 2 ** 53, 'A'.repeat(16), 1234567890123456];
// `HEX16.test` takes the text of any value.
const STRANGE_ORIGINS = [[A], [B], [[B]], [C], 1234567890123456, [1234567890123456]];
function syncEntries(origins) {
  const entries = {};
  for (let index = int(4); index > 0; index -= 1) {
    const key = chance(0.04) ? pick(['x', `${A}:`, `${A}:m:x`, `${A}:a\nb`, `${A}:${'😀'.repeat(256)}`, `${A}:${'😀'.repeat(256)}x`, `${A}:a\u0085`]) : syncKeys();
    const entry = entries[key] ??= {};
    for (const name of ['pin', 'drawer', 'mute', 'read']) if (chance(0.4)) entry[name] = syncValue(name, pick(origins), syncTimes());
    if (!Object.keys(entry).length && chance(0.95)) entry.pin = syncValue('pin', pick(origins), syncTimes());
    if (chance(0.04)) entry[pick(['other', 'pin'])] = pick(damaged);
    const names = Object.keys(entry);
    if (names.length && chance(0.06)) { const value = entry[pick(names)]; if (value && typeof value === 'object') value[pick(['value', 'atMs', 'origin', 'untilMs', 'more'])] = pick(damaged); }
  }
  return entries;
}
function syncBody(origins, pull) {
  const body = { api: 1, entries: syncEntries(origins), ...(pull ? { nowMs: pick([0, clock - 1, clock]) } : {}) };
  if (chance(0.4)) body.pinOrder = { value: list(int(5), syncKeys).filter((key, index, all) => all.indexOf(key) === index || chance(0.05)), atMs: syncTimes(), origin: pick(origins) };
  if (chance(0.05)) body[pick(['api', 'entries', 'nowMs', 'pinOrder', 'more'])] = pick(damaged);
  return body;
}
function syncState(origins) {
  const { entries, pinOrder } = syncBody(origins, false);
  const stored = () => pick([clock, clock - 1, clock - 30 * DAY, clock - 30 * DAY - 1, clock - DAY]);
  const mark = (value) => { if (value && typeof value === 'object') { value.storedAtMs = chance(0.05) ? pick(damaged) : stored(); if (chance(0.1)) value.rawAtMs = pick([clock + DAY, 1.5]); } };
  for (const entry of Object.values(entries ?? {})) if (entry && typeof entry === 'object') Object.values(entry).forEach(mark);
  mark(pinOrder);
  const waiting = list(int(6), () => pick([`${syncKeys()}\n${pick(['pin', 'drawer', 'mute', 'read', 'other', 'pin\nmore'])}`, 'pinOrder', 'junk', 5, '\ud83d']));
  const text = JSON.stringify({ version: pick([1, 1, 1, 1, 1, 1, 2]), entries, pinOrder, waiting: chance(0.95) ? waiting : 'x' });
  return pick([...Array(9).fill(text), text.slice(0, int(text.length)), `\ufeff${text}`, 'null', '{}']);
}

async function syncList(number) {
  const base = path.join(folder, `sync-${number}`);
  clock = START;
  const ids = [A, B, C].slice(0, 2 + int(2));
  let members = [...ids];
  let queue = Promise.resolve();
  let events = [];
  const machines = ids.map((id) => ({ id, skew: pick([0, 0, 1, -1, 1000, 10 * 60_000, -10 * 60_000]), on: true, online: ids.filter((other) => other !== id), group: true }));
  const start = (machine) => {
    machine.dir = path.join(base, machine.id);
    const now = () => clock + machine.skew;
    machine.tracker = new PendingTracker(path.join(machine.dir, 'pending.json'));
    machine.sync = createBoardSync({ file: path.join(machine.dir, 'board-sync.json'), tracker: machine.tracker, now, onChange: () => events.push([machine.id, 'change']),
      log: (line) => events.push([machine.id, line]), group: {
        self: () => machine.group ? { machineId: machine.id } : null, memberIds: () => machine.group ? members : [], boardSyncOn: () => machine.on,
        peerStates: () => [...ids.filter((id) => !machine.online.includes(id)).map((id) => ({ online: false, member: { machineId: id } })),
          ...machine.online.map((id) => ({ online: true, member: { machineId: id } }))],
        fetchMember: (target, route, options) => {
          // One request after the other, so that both programs have the same order.
          const call = async () => {
            events.push([machine.id, target, route, options.method === 'POST' ? options.body : null, options.timeoutMs, options.maxBytes ?? null]);
            if (machine.lost) throw new Error('lost');
            const other = machines.find((item) => item.id === target);
            const reply = options.method === 'POST' ? await other.sync.peerPush(structuredClone(options.body), machine.id) : await other.sync.peerPull(Number(route.split('=')[1]));
            events.push([target, reply]);
            return reply;
          };
          const reply = queue.then(call);
          queue = reply.catch(() => {});
          return reply;
        } } });
    machine.board = { threads: [] };
  };
  const state = (machine) => [contents(path.join(machine.dir, 'pending.json')), contents(path.join(machine.dir, 'board-sync.json'))];
  machines.forEach(start);
  const fields = machines.map((machine) => ids.flatMap((id) => ['one', 'two'].map((name) => ({ id: id === machine.id ? name : `m:${id}:${name}`, state: 'idle', nativeUnread: null }))));
  const steps = [];
  const run = async (step, work) => {
    events = [];
    let reply;
    try { reply = await work(); } catch (error) { reply = failure(error); }
    // A resume pulls from all members at once: the order of its events comes from the file system.
    if (step[0] === 'switch') events = events.map((event) => Buffer.from(JSON.stringify(event))).sort(Buffer.compare).map((event) => JSON.parse(event));
    steps.push([clock, ...step, result([typeof reply === 'function' ? reply() : reply, events, machines.map(state)])]);
  };
  const scan = (index, isSame = false) => {
    const machine = machines[index];
    if (!isSame) fields[index] = fields[index].map((row) => chance(0.3) ? nextFields(row) : row);
    const rows = fields[index].filter(() => isSame || chance(0.9));
    return run(['scan', index, rows], async () => {
      const at = clock + machine.skew;
      machine.board = { generatedAtMs: at, providers: [], threads: rows.map(rowOf) };
      await machine.tracker.observe(machine.board, members);
      const applied = await machine.sync.scan(machine.board);
      for (const row of machine.board.threads) machine.tracker.apply(row, at);
      return [applied, machine.board.threads, machine.tracker.pinnedOrder];
    });
  };
  const act = (index) => {
    const machine = machines[index];
    if (!machine.board.threads.length) return scan(index);
    const place = int(machine.board.threads.length);
    const row = machine.board.threads[place];
    const on = chance(0.7), end = pick([0, clock + HOUR, clock + 2 * HOUR]);
    const name = pick(['pin', 'pin', 'pin', 'move', 'read', 'unread', 'drawer', 'mute']);
    const at = clock + machine.skew;
    return run(['act', index, place, name, on, end], async () => {
      const work = {
        pin: async () => { await machine.tracker.setPinned(row.id, on); return [{ pin: { value: on } }, true]; },
        move: async () => { await machine.tracker.movePin(row.id, { direction: on ? 'up' : 'down' }); return [{}, true]; },
        read: async () => { await machine.tracker.acknowledge(row.id); return [{ read: { value: 'read' } }]; },
        unread: async () => { await machine.tracker.markUnread(row.id); return [{ read: { value: 'unread' } }]; },
        drawer: async () => { await machine.tracker.setDrawer(row, on, on ? end : 0, at); return [{ drawer: { value: on, untilMs: on ? end : 0 } }]; },
        mute: async () => { await machine.tracker.setMuted(row, on, on ? end : 0, at); return [{ mute: { value: on, untilMs: on ? end : 0, mutedAtMs: on ? at : 0 } }]; },
      };
      const [values, order] = await work[name]();
      const stored = await machine.sync.record(row.id, values, order);
      await stored?.pushed;
      return stored !== null;
    });
  };
  // A synced Read near the time of the last thing that asked for attention.
  const readNear = async (index) => {
    const machine = machines[index];
    const row = pick(machine.board.threads);
    const record = row && machine.tracker.records[row.id];
    if (!record) return;
    const atMs = Math.max(0, record.seen, record.pending, record.questionSeen, record.actionSeen, record.nativeAt) + pick([0, 0, 1]);
    const origin = pick(ids), body = JSON.stringify({ api: 1, entries: { [boardKey(row.id, machine.id)]: { read: { value: 'read', atMs, origin } } } });
    await run(['push', index, body, origin], () => machine.sync.peerPush(JSON.parse(body), origin));
    await scan(index, true);
  };
  // A damaged file with an origin that is no text, and then a value of the same time as the first use of the store.
  const strangeOrigin = async (index) => {
    const machine = machines[index];
    const atMs = pick([0, 5, 5, 5]), key = `${A}:one`;
    const value = (origin, extra = {}) => ({ api: 1, entries: { [key]: { pin: { value: chance(0.5), atMs, origin, ...extra } } },
      pinOrder: { value: list(int(3), (place) => `${A}:${['one', 'two'][place]}`), atMs, origin, ...extra } });
    const { entries, pinOrder } = value(pick(STRANGE_ORIGINS), { storedAtMs: clock });
    const text = JSON.stringify({ version: 1, entries, pinOrder, waiting: [] });
    fs.mkdirSync(machine.dir, { recursive: true });
    fs.writeFileSync(path.join(machine.dir, 'board-sync.json'), text);
    start(machine);
    await run(['file', index, text], () => null);
    const origin = pick(ids), body = JSON.stringify(value(origin));
    await run(['push', index, body, origin], () => machine.sync.peerPush(JSON.parse(body), origin));
    await scan(index);
  };
  for (let length = 20 + int(21); steps.length < length;) {
    if (chance(0.05)) await readNear(int(machines.length));
    if (chance(0.05)) await strangeOrigin(int(machines.length));
    clock += pick([0, 0, 0, 1, 1, 1000, HOUR, ...(chance(0.1) ? [DAY, 30 * DAY] : [])]);
    const index = int(machines.length);
    const machine = machines[index];
    await pick([...Array(5).fill(() => scan(index)), ...Array(6).fill(() => act(index)),
      ...Array(3).fill(() => { const target = pick(ids); return run(['pull', index, target], async () => { await machine.sync.pull(target); return null; }); }),
      ...Array(4).fill(() => { const body = JSON.stringify(syncBody([A, B], false)), caller = pick([A, A, B, B, C]);
        return run(['push', index, body, caller], () => machine.sync.peerPush(JSON.parse(body), caller)); }),
      () => { const since = pick([0, clock, clock - 1, clock + machine.skew - HOUR]); return run(['since', index, since], () => machine.sync.peerPull(since)); },
      () => { machine.lost = !machine.lost; return run(['lost', index, machine.lost], () => null); },
      () => { machine.online = ids.filter((id) => id !== machine.id && chance(0.7)); return run(['online', index, machine.online], () => null); },
      () => { machine.on = !machine.on; return run(['switch', index, machine.on], async () => { if (machine.on) { await machine.sync.scan({ threads: [] }); await machine.sync.resume(); } return machine.sync.active(); }); },
      () => { members = chance(0.4) ? ids : ids.filter(() => chance(0.8)); return run(['members', members], () => null); },
      () => { machine.group = !machine.group; return run(['group', index, machine.group], () => null); },
      () => { start(machine); return run(['restart', index], () => null); },
      () => {
        const text = syncState([A, B, C]);
        fs.mkdirSync(machine.dir, { recursive: true });
        fs.writeFileSync(path.join(machine.dir, 'board-sync.json'), text);
        start(machine);
        return run(['file', index, text], () => null);
      }])();
  }
  fs.rmSync(base, { recursive: true, force: true });
  return [machines.map((machine) => [machine.id, machine.skew]), steps];
}

// The origin decides between two values of one time. A number is compared as a number.
const ORIGINS = [A, B, ...STRANGE_ORIGINS, 2234567890123456, ...['1234567890123456', '1234567890123457', '1e10000000000000', '0e00000000000000', '0b11010101010101']];
const originChecks = () => ORIGINS.flatMap((incoming) => ORIGINS.map((current) =>
  [incoming, current, wins('pin', { value: false, atMs: 5, origin: incoming }, { value: true, atMs: 5, origin: current })]));

const bodyCheck = () => {
  const pull = chance(0.5);
  const text = JSON.stringify(syncBody([A, B, C], pull));
  let valid;
  try { valid = validBoardBody(JSON.parse(text), { pull }) !== null; } catch { valid = false; }
  return [text, pull, valid];
};

// 4. The checks and the store of the phone requests. `@<unit>*<count>` is a long text.
const long = (value) => typeof value === 'string' ? value.replace(/^@(.+)\*(\d+)$/s, (_, unit, times) => unit.repeat(Number(times)))
  : Array.isArray(value) ? value.map(long) : value && typeof value === 'object' ? Object.fromEntries(Object.entries(value).map(([key, item]) => [key, long(item)])) : value;
const sized = (min, max) => pick([...Array(6).fill('Go on'), 'a\tb', 'a\nb', '\ud83d', '😀', 'a\u0085', 'a\u007f', 'a\r', '\u0000', ' x', 'x\u00a0', '__proto__', '7', '',
  `@x*${Math.max(1, min - 1)}`, `@x*${max - 1}`, `@x*${max}`, `@x*${max + 1}`, `@😀*${max / 2}`, `@\ud83d*${max}`]);
const wrong = [undefined, null, 5, true, 'x', [], {}, 1e400];
const maybeWrong = (value, part = 0.02) => chance(part) ? pick(wrong) : value;
const some = (part, fields) => chance(part) ? fields() : {};
const LABELS = ['Yes', 'No', 'Later', '\ud83d', '\ud83c', 'A', 'B', 'C', 'D', '__proto__', '1'];
const option = (label) => maybeWrong({ label: maybeWrong(chance(0.08) ? sized(1, 200) : label), ...some(0.4, () => ({ description: maybeWrong(chance(0.8) ? 'More.' : sized(1, 1000)) })), ...some(0.05, () => ({ more: 1 })) });
const labels = (length) => [...LABELS].sort(() => random() - 0.5).slice(0, length);
const question = () => maybeWrong({ question: maybeWrong(chance(0.7) ? pick(['First?', 'Second?', '7', '__proto__', '\ud83d']) : sized(1, 2000)), ...some(0.4, () => ({ header: maybeWrong(chance(0.7) ? 'Head' : sized(1, 100)) })),
  options: maybeWrong(labels(pick([1, 2, 2, 3, 3, 4, 8, chance(0.2) ? 0 : 2, chance(0.2) ? 9 : 2])).map(option)), ...some(0.6, () => ({ multiSelect: maybeWrong(chance(0.5)) })),
  ...some(0.4, () => ({ allowOther: maybeWrong(chance(0.5)) })), ...some(0.05, () => ({ more: 1 })) });
const questions = () => maybeWrong(list(pick([1, 1, 1, 2, 2, 3, 4, chance(0.1) ? 0 : 1, chance(0.1) ? 5 : 1]), question));
const button = () => maybeWrong(pick(['Always allow', 'Always allow', 'Always allow matching actions', ...(chance(0.3) ? [sized(1, 64)] : [])]));
const approval = () => {
  const plan = chance(0.3);
  const display = () => maybeWrong({ label: maybeWrong(chance(0.8) ? pick(['Command', 'Tool', 'Plan', 'Plan']) : sized(1, 40)), text: maybeWrong(pick(['ls', 'ls\n-la', sized(1, 4000), `@x*${pick([15_999, 16_000, 16_001])}`, '@x*500', '@x*501', '@y*4000'])),
    mono: maybeWrong(chance(0.5)), ...some(0.02, () => ({ more: 1 })) });
  return maybeWrong({ kind: maybeWrong(chance(0.03) ? 'other' : plan ? 'plan' : 'tool'), title: maybeWrong(chance(0.8) ? 'Allow Bash?' : sized(1, 300)), display: maybeWrong(list(pick([0, 1, 1, 2, 2, 3, 3, 8, chance(0.1) ? 9 : 1]), display)),
    note: maybeWrong(chance(0.5)), ...some(0.25, () => ({ allowLabel: button() })), ...some(0.25, () => ({ allowAlwaysLabel: button() })), ...some(0.02, () => ({ more: 1 })) });
};
const decision = () => maybeWrong({ decision: maybeWrong(pick(['allow', 'allow', 'deny', 'deny', 'deny', 'allow_always', 'allow_always', 'other'])), ...some(0.5, () => ({ note: maybeWrong(chance(0.5) ? 'Not now.' : sized(1, 500)) })), ...some(0.03, () => ({ more: 1 })) });
const answers = (asked) => maybeWrong([...asked, ...(chance(0.03) ? asked : [])].map((item) => maybeWrong({
  selected: maybeWrong(item.options.map((one) => one.label).filter(() => chance(1 / item.options.length)).concat(chance(0.05) ? [pick([...LABELS, item.options[0].label, 5])] : [])),
  ...some(0.35, () => ({ other: maybeWrong(chance(0.7) ? 'Other text' : sized(1, 2000)) })), ...some(0.02, () => ({ more: 1 })) })));

// `[kind, input, result]`, with a second input for a check that needs one.
function check() {
  // The JSON text on the way: no value is `undefined`.
  const sent = (value) => JSON.stringify(value) ?? 'null';
  const given = (text) => long(JSON.parse(text));
  const good = (make, valid) => { for (;;) { const text = sent(make()), value = valid(given(text)); if (value) return [text, value]; } };
  return pick([
    () => { const text = sent(questions()); return ['questions', text, result(checkedQuestions(given(text)))]; },
    () => { const text = sent(approval()); return ['approval', text, result(checkedApproval(given(text)))]; },
    () => { const [first, value] = good(approval, checkedApproval), text = sent(decision()); return ['decision', first, text, result(checkedDecision(value, given(text)))]; },
    () => {
      const [first, value] = good(questions, checkedQuestions);
      // A long text does not go into the fixture again.
      const short = JSON.parse(first), text = sent(answers(short));
      return ['answers', first, text, result(answersFor(value, given(text)))];
    },
  ])();
}

// Calls of the store with a made-up clock. No timer of Node runs: the timers of the store have the made-up clock too.
async function storeList() {
  clock = START;
  let timers = [];
  let nextTimer = 1;
  const real = { setTimeout: globalThis.setTimeout, clearTimeout: globalThis.clearTimeout };
  globalThis.setTimeout = (run, ms) => { const timer = { number: nextTimer++, at: clock + ms, run, unref() {} }; timers.push(timer); return timer; };
  globalThis.clearTimeout = (timer) => { timers = timers.filter((item) => item !== timer); };
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const move = async (ms) => {
    const end = clock + ms;
    for (;;) {
      const timer = timers.filter((item) => item.at <= end).sort((a, b) => a.at - b.at || a.number - b.number)[0];
      if (!timer) break;
      timers = timers.filter((item) => item !== timer);
      clock = Math.max(clock, timer.at);
      timer.run();
      await settle();
    }
    clock = end;
  };
  let requests = 0;
  const store = createClaudeQuestions({ randomBytes: () => Buffer.from(String(requests++).padStart(32, '0'), 'hex') });
  let events = [];
  let stop = store.onCodexChange(() => events.push('changed'));
  const held = [];
  const PROVIDER = ['claude', 'claude', 'codex', 'codex', 'opencode', 'antigravity', 'antigravity', 'mcode'];
  const session = () => pick(['s1', 's1', 's2', 's3']);
  const name = (id) => id === undefined ? -1 : Number(id);
  const known = () => String(chance(0.7) ? Math.max(0, requests - 1 - int(3)) : int(requests + 1)).padStart(32, '0');
  const opened = [];
  const simple = { questions: [{ question: 'Go?', options: [{ label: 'Yes' }] }] };
  const tool = { kind: 'tool', title: 'Allow?', display: [], note: false };
  const many = chance(0.1);
  const steps = [];
  const run = async (step, work) => {
    events = [];
    let reply;
    try { reply = await work(); } catch (error) { reply = failure(error); }
    await settle();
    // A timer of 0 ms ends in the same step.
    await move(0);
    steps.push([...step, result([reply ?? null, events])]);
  };
  const view = (record) => record && [name(record.requestId), record.provider, record.sessionKey, record.kind, record.createdAtMs, record.onScreen === true];
  for (let length = 20 + int(21) + (many ? 40 : 0); steps.length < length;) {
    const [provider, key, id, kind] = [pick(PROVIDER), many ? `s${int(60)}` : session(), known(), pick(['question', 'approval'])];
    const keys = ['s1', 's2', 's3'].filter(() => chance(0.4)), other = ['s1', 's2', 's3'].filter(() => chance(0.2));
    if (opened.length && chance(0.1)) {
      // The limits of a request, from its open.
      const [itsProvider, itsKind, at] = pick(opened);
      const ms = at + pick([30_000, 60_000]) + pick([-1, 0, 1]) - clock;
      if (ms > 0) {
        await run(['move', ms], () => move(ms));
        if (chance(0.5)) await run(['sweep'], () => store.sweep());
        else await run(['reconcile', itsProvider, itsKind, [], []], () => store.reconcile(itsProvider, itsKind, new Set(), new Set()));
        await run(['list'], () => [store.openRecords().map(view), store.hasRecords()]);
      }
    }
    if (chance(0.05)) {
      // Two waits of one request; the longer one goes away.
      const wait = (ms) => run(['wait', name(id), ms], () => {
        const left = new AbortController(), number = held.length, reply = store.wait(id, ms, left.signal);
        held.push(left);
        reply?.then((value) => events.push([number, value]));
        return reply !== null;
      });
      const number = held.length;
      await wait(25_000);
      await wait(1000);
      await run(['gone', number], () => { held[number].abort(); });
      await run(['move', 5_000], () => move(5_000));
      await run(['list'], () => [store.openRecords().map(view), store.hasRecords()]);
    }
    await pick([
      ...Array(many ? 40 : 6).fill(() => {
        const payload = kind === 'question' ? simple : { approval: { ...tool, ...some(0.2, () => ({ allowLabel: 'Always' })), ...some(0.2, () => ({ allowAlwaysLabel: 'Always' })) } };
        const request = { provider: chance(0.03) ? 'pi' : provider, sessionKey: chance(0.03) ? '' : key, ...payload, ...some(0.03, () => ({ questions: pick([null, simple.questions]) })), ...some(0.03, () => ({ approval: null })) };
        return run(['open', request], () => {
          const { requestId } = store.open(request);
          opened.push([provider, kind, clock]);
          return name(requestId);
        });
      }),
      ...Array(5).fill(() => { const ms = pick([-1, 0, 1, 1000, 1000, 1000, 24_999, 25_000, 25_000, 25_001, 60_000]); return run(['wait', name(id), ms], () => {
        const left = new AbortController(), number = held.length, reply = store.wait(id, ms, left.signal);
        held.push(left);
        reply?.then((value) => events.push([number, value]));
        return reply !== null;
      }); }),
      ...Array(3).fill(() => { const number = int(held.length + 1); return run(['gone', number], () => { held[number]?.abort(); }); }),
      ...Array(6).fill(() => { const ms = pick([0, 1, 999, 1000, 4_999, 5_000, 5_001, 25_000, 27_999, 28_000, 30_000, 30_001, 59_999, 60_000, 60_001]); return run(['move', ms], () => move(ms)); }),
      ...Array(3).fill(() => { const value = kind === 'question' ? answersFor(simple.questions, [{ selected: ['Yes'] }]) : { decision: 'deny' }; return run(['answer', name(id), kind], () => store.answer(id, value)); }),
      () => run(['close', name(id)], () => store.close(id)),
      () => { const which = pick([undefined, kind, kind]); return run(['closeAll', which ?? null], () => store.closeAll(which)); },
      ...Array(2).fill(() => { const on = chance(0.7); return run(['screen', name(id), on], () => store.setOnScreen(id, on)); }),
      ...Array(3).fill(() => { const which = pick([undefined, kind, kind]); return run(['session', provider, key, which ?? null], () => view(store.forSession(provider, key, which))); }),
      () => run(['replaced', name(id)], () => store.replaced(id)),
      () => run(['list'], () => [store.openRecords().map(view), store.hasRecords()]),
      () => run(['canOpen', provider, key], () => store.canOpen(provider, key)),
      ...Array(3).fill(() => run(['reconcile', provider, kind, keys, other], () => store.reconcile(provider, kind, new Set(keys), new Set(other)))),
      ...Array(2).fill(() => run(['sweep'], () => store.sweep())),
      () => { if (!stop) stop = store.onCodexChange(() => events.push('changed')); else { stop(); stop = null; } return run(['listen', Boolean(stop)], () => null); },
    ])();
  }
  Object.assign(globalThis, real);
  return steps;
}

// 5. The sounds.
async function soundList() {
  clock = START;
  const FLAGS = ['nativeAttention', 'completionAttention', 'failedAttention', 'questionAttention', 'actionAttention', 'questionPending', 'actionRequired', 'archived', 'drawer', 'muted'];
  const calls = [];
  let canPlay = true;
  const watch = createSoundWatcher((kind, change) => calls.push([kind, change]), () => canPlay);
  let baseline = null;
  let rows = [['one', false], ['two', false], ['far', true], ['away', true]].map(([id, remote]) => ({ id, ...(remote ? { remote, machineId: id } : {}), state: 'idle' }));
  const steps = [];
  for (let length = 15; steps.length < length;) {
    clock += pick([0, 1, 1000]);
    const next = (old) => {
      const row = { ...old };
      if (chance(0.4)) row.state = pick(['working', 'idle', 'idle', 'waiting', 'unknown']);
      if (chance(0.2)) row.lastOutcome = pick(['', 'failed', 'limit']);
      for (const key of FLAGS) if (chance(key === 'archived' ? 0.03 : 0.25)) row[key] = chance(key === 'archived' ? 0.2 : 0.5);
      for (const key of ['@question', '@action']) if (chance(0.3)) row[key] = pick([0, clock - 1, clock, clock + 1, old[key] ?? 0]);
      if (chance(0.2)) row.mutedAtMs = pick([0, clock - 1, clock, clock + 1]);
      return row;
    };
    rows = rows.map(next);
    const shown = rows.filter(() => chance(0.85)), quiet = chance(0.15);
    // A member can send two rows with one ID.
    if (chance(0.3)) shown.splice(int(shown.length + 1), 0, next(pick(rows)));
    canPlay = chance(0.9);
    const real = shown.map(rowOf);
    const events = soundEvents(baseline, real).map((event) => [event.row.id, event.kind, event.inputChange ?? null]);
    baseline = soundBaseline(baseline, real);
    calls.length = 0;
    watch({ threads: real }, { quiet });
    const marks = [...baseline].sort(([a], [b]) => (a < b ? -1 : 1))
      .map(([id, mark]) => [id, mark.bits, mark.questionAttention, mark.actionAttention, mark.questionAt, mark.actionAt, mark.askedAt]);
    steps.push([shown, quiet, canPlay, result([events, marks, calls])]);
  }
  return steps;
}

const table = async (length, make) => { const rows = []; for (let index = 0; index < length; index += 1) rows.push(await make(index)); return rows; };
const tables = {
  trackerLists: () => table(count, trackerList),
  trackerLoads: () => table(count * 3, trackerLoad),
  syncLists: () => table(Math.ceil(count / 2), syncList),
  origins: originChecks,
  bodies: () => table(count * 3, bodyCheck),
  checks: () => table(count * 10, check),
  storeLists: () => table(Math.ceil(count * 0.75), storeList),
  soundLists: () => table(Math.ceil(count / 2), soundList),
};
let separator = '{\n';
for (const [name, make] of Object.entries(tables)) {
  const rows = await make();
  fs.writeSync(1, `${separator}${JSON.stringify(name)}:[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`);
  separator = ',\n';
}
fs.writeSync(1, '\n}\n');
