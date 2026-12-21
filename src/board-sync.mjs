// Board sync: pins, read marks, mutes, and the drawer are the same on every machine of the group. Last writer wins for each field
// group of a card (pin, drawer, mute, read) and for the pin order, by the action time and then the origin machine ID.
import { promises as fs } from 'node:fs';
import path from 'node:path';

export const BOARD_SYNC_FILE = 'board-sync.json';
export const BOARD_SYNC_OFF = 'board-sync-off';
export const BOARD_SYNC_MAX_ENTRIES = 5000;
export const BOARD_SYNC_MAX_BYTES = 256 * 1024;
const KEEP_MS = 30 * 86_400_000;
// A2: an action time from a peer is never later than this much after the receiver's clock (clamped, not dropped).
const FUTURE_MS = 5 * 60_000;
const GROUPS = ['pin', 'drawer', 'mute', 'read'];
const SHAPES = { pin: ['value', 'atMs', 'origin'], drawer: ['value', 'untilMs', 'atMs', 'origin'],
  mute: ['value', 'untilMs', 'mutedAtMs', 'atMs', 'origin'], read: ['value', 'atMs', 'origin'], pinOrder: ['value', 'atMs', 'origin'] };
const HEX16 = /^[a-f0-9]{16}$/;
// `<machineId>:<sessionId>`: the session ID is a row ID of the owning machine (the export rule, at most 512 characters), never one of
// its member rows (`m:`).
const KEY = /^([a-f0-9]{16}):((?!m:)[^\x00-\x1f\x7f]{1,512})$/;
const time = (value) => Number.isSafeInteger(value) && value >= 0;
const object = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const fields = (value, names) => object(value) && Object.keys(value).sort().join(',') === [...names].sort().join(',');
const reply = (status, body) => ({ status, body });
// The local fields of a stored value: when this machine stored it, and the sender's time of a clamped value.
const wire = ({ storedAtMs: _, rawAtMs: __, ...value }) => value;

function validValue(name, value) {
  if (!fields(value, SHAPES[name]) || !time(value.atMs) || !HEX16.test(value.origin)) return false;
  if (name === 'read') return value.value === 'read' || value.value === 'unread';
  if (name === 'pinOrder') {
    return Array.isArray(value.value) && value.value.length <= BOARD_SYNC_MAX_ENTRIES && new Set(value.value).size === value.value.length
      && value.value.every((key) => typeof key === 'string' && KEY.test(key));
  }
  return typeof value.value === 'boolean' && (name === 'pin' || time(value.untilMs)) && (name !== 'mute' || time(value.mutedAtMs));
}

// A push body `{ api, entries, pinOrder? }` or a pull reply (with `nowMs`), checked strictly: an unknown field refuses it all.
export function validBoardBody(value, { pull = false } = {}) {
  const names = ['api', 'entries', ...(pull ? ['nowMs'] : [])];
  if (!(fields(value, names) || fields(value, [...names, 'pinOrder'])) || value.api !== 1 || (pull && !time(value.nowMs))) return null;
  if (!object(value.entries)) return null;
  const entries = Object.entries(value.entries);
  if (entries.length > BOARD_SYNC_MAX_ENTRIES) return null;
  for (const [key, entry] of entries) {
    if (!KEY.test(key) || !object(entry) || !Object.keys(entry).length
      || !Object.keys(entry).every((name) => GROUPS.includes(name) && validValue(name, entry[name]))) return null;
  }
  return value.pinOrder === undefined || validValue('pinOrder', value.pinOrder) ? value : null;
}

const origins = (body) => [...Object.values(body.entries).flatMap((entry) => Object.values(entry).map((value) => value.origin)),
  ...(body.pinOrder ? [body.pinOrder.origin] : [])];

// The canonical key of a row: a local row `X` of machine M is `M:X`, a member row `m:A:X` is `A:X`.
export function boardKey(rowId, selfId) {
  const member = /^m:([a-f0-9]{16}):(.+)$/s.exec(rowId);
  const key = member ? `${member[1]}:${member[2]}` : `${selfId}:${rowId}`;
  return HEX16.test(selfId) && KEY.test(key) ? key : null;
}

export function boardRowId(key, selfId) {
  const match = KEY.exec(key);
  if (!match) return null;
  return match[1] === selfId ? match[2] : `m:${match[1]}:${match[2]}`;
}

const on = (name, value) => name === 'read' ? value.value === 'unread' : value.value === true;
// A1: at atMs 0 (the state of a machine at its first sync) the on value wins, so the first sync is a union of the machines.
export function wins(name, incoming, current) {
  if (!current) return true;
  if (incoming.atMs !== current.atMs) return incoming.atMs > current.atMs;
  if (incoming.atMs === 0 && on(name, incoming) !== on(name, current)) return on(name, incoming);
  return incoming.origin > current.origin;
}

// `group` gives self(), memberIds(), boardSyncOn(), peerStates(), and fetchMember(); `tracker` is the PendingTracker of the board.
export function createBoardSync({ file = '', tracker, group, now = Date.now, onChange = () => {}, log = (line) => console.error(line) }) {
  let store = null;
  let dirty = false;
  let write = Promise.resolve();
  let importedFor = '';
  // The reply time of each member's last pull, in that member's clock: the next pull asks only for what it stored later.
  const since = new Map();
  const selfId = () => group.self()?.machineId || '';
  const active = () => Boolean(selfId()) && group.boardSyncOn() === true;
  const members = () => new Set(group.memberIds() || []);

  async function load() {
    if (store) return;
    store = { entries: Object.create(null), pinOrder: null, waiting: new Set() };
    if (!file) return;
    let value;
    try { value = JSON.parse(await fs.readFile(file, 'utf8')); } catch { return; }
    if (value?.version !== 1 || !object(value.entries)) return;
    const stored = (name, item) => validValue(name, wire(item)) && time(item.storedAtMs) && (item.rawAtMs === undefined || time(item.rawAtMs));
    for (const [key, entry] of Object.entries(value.entries)) {
      if (!KEY.test(key) || !object(entry)) continue;
      for (const name of GROUPS) if (entry[name] && stored(name, entry[name])) (store.entries[key] ??= Object.create(null))[name] = entry[name];
    }
    if (value.pinOrder && stored('pinOrder', value.pinOrder)) store.pinOrder = value.pinOrder;
    if (Array.isArray(value.waiting)) for (const item of value.waiting) if (typeof item === 'string') store.waiting.add(item);
  }

  // Keeps the entries of the last 30 days (by the time this machine stored them), and only those of current members.
  async function save() {
    const cutoff = now() - KEEP_MS;
    const ids = members();
    // An unknown member list (before the group loads) drops nothing.
    const kept = (value) => value.storedAtMs >= cutoff && (!ids.size || ids.has(value.origin));
    for (const [key, entry] of Object.entries(store.entries)) {
      for (const name of GROUPS) if (entry[name] && !kept(entry[name])) { delete entry[name]; store.waiting.delete(`${key}\n${name}`); dirty = true; }
      if (!Object.keys(entry).length) delete store.entries[key];
    }
    if (store.pinOrder && !kept(store.pinOrder)) { store.pinOrder = null; store.waiting.delete('pinOrder'); dirty = true; }
    if (!dirty || !file) { dirty = false; return; }
    dirty = false;
    const content = JSON.stringify({ version: 1, entries: store.entries, ...(store.pinOrder ? { pinOrder: store.pinOrder } : {}), waiting: [...store.waiting] });
    write = write.catch(() => {}).then(async () => {
      await fs.mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
      const temporary = `${file}.${process.pid}.tmp`;
      await fs.writeFile(temporary, content, { mode: 0o600 });
      await fs.rename(temporary, file);
    });
    try { await write; } catch { dirty = true; log('ASB cannot save the board sync state.'); }
  }

  // A1: the pins and marks that this machine has, as entries at atMs 0, only where no entry exists. The pin order keeps the local
  // order first, then the keys of an atMs-0 order from the other machines.
  function importLocal(self) {
    const stamp = now();
    const put = (key, name, value) => {
      if (!key || store.entries[key]?.[name]) return;
      (store.entries[key] ??= Object.create(null))[name] = { ...value, atMs: 0, origin: self, storedAtMs: stamp };
      dirty = true;
    };
    for (const id of tracker.pinnedOrder) put(boardKey(id, self), 'pin', { value: true });
    for (const [id, record] of Object.entries(tracker.records)) {
      const key = boardKey(id, self);
      if (record.drawer === 1 && !(record.drawerUntil > 0 && record.drawerUntil <= stamp)) put(key, 'drawer', { value: true, untilMs: record.drawerUntil });
      if (record.muted === 1 && !(record.mutedUntil > 0 && record.mutedUntil <= stamp)) {
        put(key, 'mute', { value: true, untilMs: record.mutedUntil, mutedAtMs: record.mutedAt });
      }
      if (record.manual === 1) put(key, 'read', { value: 'unread' });
    }
    if (store.pinOrder?.atMs > 0) return;
    const value = [...new Set([...tracker.pinnedOrder.map((id) => boardKey(id, self)).filter(Boolean), ...store.pinOrder?.value || []])]
      .slice(0, BOARD_SYNC_MAX_ENTRIES);
    if (store.pinOrder && value.join('\n') === store.pinOrder.value.join('\n')) return;
    store.pinOrder = { value, atMs: 0, origin: self, storedAtMs: stamp };
    dirty = true;
  }

  async function ready() {
    await load();
    await tracker.load();
    const self = selfId();
    if (self && importedFor !== self) { importLocal(self); importedFor = self; }
  }

  // Stores each entry that wins over the local one and marks it to apply at the next scan. Only entries of current members count.
  function merge(body) {
    const ids = members();
    const limit = now() + FUTURE_MS;
    // shortcut: a clamped entry that comes again after a restart (a full pull) clamps to a later limit and can win again over a local
    // action made between the two limits; keep the sender's time of each clamped entry when a peer clock is often that far ahead.
    const clamp = (value) => value.atMs > limit ? { ...value, atMs: limit, rawAtMs: value.atMs,
      ...(value.mutedAtMs > limit ? { mutedAtMs: limit } : {}) } : value;
    // A clamped entry that comes again is the same entry: its clamp limit is later now, but it is not newer.
    const same = (incoming, current) => current && current.origin === incoming.origin && (current.rawAtMs ?? current.atMs) === incoming.atMs;
    let changed = false;
    for (const [key, entry] of Object.entries(body.entries)) {
      for (const [name, raw] of Object.entries(entry)) {
        const current = store.entries[key]?.[name];
        if (!ids.has(raw.origin) || same(raw, current)) continue;
        const incoming = clamp(raw);
        if (!wins(name, incoming, current)) continue;
        (store.entries[key] ??= Object.create(null))[name] = { ...incoming, storedAtMs: now() };
        store.waiting.add(`${key}\n${name}`);
        changed = true;
      }
    }
    const raw = body.pinOrder;
    const current = store.pinOrder;
    if (raw && ids.has(raw.origin) && !same(raw, current)) {
      const incoming = clamp(raw);
      let value = null;
      if (!current || incoming.atMs > current.atMs || (incoming.atMs === current.atMs && incoming.atMs > 0 && incoming.origin > current.origin)) value = incoming;
      else if (incoming.atMs === 0 && current.atMs === 0) {
        const added = incoming.value.filter((key) => !current.value.includes(key));
        if (added.length) value = { ...current, value: [...current.value, ...added].slice(0, BOARD_SYNC_MAX_ENTRIES) };
      }
      if (value) {
        store.pinOrder = { ...value, storedAtMs: now() };
        store.waiting.add('pinOrder');
        changed = true;
      }
    }
    if (changed) dirty = true;
    return changed;
  }

  async function pull(machineId) {
    try {
      if (!active()) return;
      await ready();
      const answer = await group.fetchMember(machineId, `/peer/v2/board?since=${since.get(machineId) ?? 0}`, { timeoutMs: 5000 });
      const body = answer.status === 200 ? validBoardBody(answer.body, { pull: true }) : null;
      // Sync off there (409), an older ASB (404), or a bad reply: nothing to merge.
      if (!body || !active()) return;
      since.set(machineId, body.nowMs);
      if (merge(body)) { await save(); onChange(); }
    } catch {}
  }

  const push = (body) => Promise.all(group.peerStates().filter((state) => state.online).map((state) =>
    group.fetchMember(state.member.machineId, '/peer/v2/board', { method: 'POST', body, timeoutMs: 4000, maxBytes: 4096 }).catch(() => null)));

  async function applyValue(row, name, value, nowMs) {
    const record = tracker.records[row.id];
    if (name === 'pin') { await tracker.setPinned(row.id, value.value); return; }
    if (name === 'read') {
      if (value.value === 'unread') { await tracker.markUnread(row.id); return; }
      // A3: a synced Read never hides a pending question or approval, nor a result, question, or request that came after it.
      const attention = Math.max(record.seen, record.pending, record.questionSeen, record.actionSeen, record.nativeAt);
      if (row.questionPending || row.actionRequired || value.atMs <= attention) return;
      await tracker.acknowledge(row.id);
      return;
    }
    // A drawer or mute whose end has passed applies as out or off.
    const enabled = value.value && !(value.untilMs > 0 && value.untilMs <= nowMs);
    if (name === 'mute') await tracker.setMuted(row, enabled, enabled ? value.untilMs : 0, value.mutedAtMs || value.atMs);
    else if (enabled) await tracker.setDrawer(row, true, value.untilMs, nowMs);
    else if (record.drawer === 1) await tracker.setDrawer(row, false, 0, nowMs);
  }

  // The order of the pins that this machine has, by the synced order; pins that it does not list keep their order after them.
  async function orderPins(self) {
    const wanted = store.pinOrder.value.map((key) => boardRowId(key, self)).filter((id) => tracker.pinnedOrder.includes(id));
    const order = [...wanted, ...tracker.pinnedOrder.filter((id) => !wanted.includes(id))];
    for (const [index, id] of order.entries()) {
      const current = tracker.pinnedOrder;
      if (current[index] === id) continue;
      await tracker.movePin(id, index ? { targetId: order[index - 1], placement: 'after' } : { targetId: current[0], placement: 'before' });
    }
  }

  return {
    // For tests and the group status.
    active,
    // Applies the waiting entries whose rows are on this dashboard, through the tracker methods of the routes; it records and pushes
    // nothing (only the route actions do). An entry whose row is not listed waits until the row appears. True when it applied one.
    async scan(dashboard) {
      try {
        if (!active()) return false;
        await ready();
        const self = selfId();
        const rows = new Map(dashboard.threads.map((row) => [row.id, row]));
        const nowMs = now();
        let applied = false;
        let pins = false;
        for (const item of [...store.waiting]) {
          if (item === 'pinOrder') continue;
          const [key, name] = item.split('\n');
          const row = rows.get(boardRowId(key, self));
          if (!row || !tracker.records[row.id]) continue;
          store.waiting.delete(item);
          dirty = true;
          const value = store.entries[key]?.[name];
          if (!value) continue;
          applied = true;
          if (name === 'pin') pins = true;
          // A tracker rule can refuse the action (a drawer-in for a card that is not unread or waiting, or a row that the tracker does
          // not know): the entry stays stored and changes nothing here.
          try { await applyValue(row, name, value, nowMs); } catch {}
        }
        if ((store.waiting.delete('pinOrder') || pins) && store.pinOrder) {
          dirty = true;
          applied = true;
          await orderPins(self);
        }
        await save();
        return applied;
      } catch {
        return false;
      }
    },
    // A user action on this machine (board or phone route): store it and push it to the online members. The pushes are not retried;
    // the pull of the hello cycle covers a member that missed one. `pinOrder` adds the whole pin order.
    async record(rowId, values, pinOrder = false) {
      try {
        if (!active()) return null;
        await ready();
        const self = selfId();
        const key = boardKey(rowId, self);
        if (!key) return null;
        const atMs = now();
        const entries = {};
        for (const [name, value] of Object.entries(values)) {
          const entry = { ...value, atMs, origin: self };
          (store.entries[key] ??= Object.create(null))[name] = { ...entry, storedAtMs: atMs };
          store.waiting.delete(`${key}\n${name}`);
          (entries[key] ??= {})[name] = entry;
        }
        if (pinOrder) {
          store.pinOrder = { value: tracker.pinnedOrder.map((id) => boardKey(id, self)).filter(Boolean).slice(0, BOARD_SYNC_MAX_ENTRIES),
            atMs, origin: self, storedAtMs: atMs };
          store.waiting.delete('pinOrder');
        }
        dirty = true;
        await save();
        // The action does not wait for the members: `pushed` is for tests.
        return { pushed: push({ api: 1, entries, ...(pinOrder ? { pinOrder: wire(store.pinOrder) } : {}) }) };
      } catch {
        return null;
      }
    },
    pull,
    // Sync turned on again: import the local state again and pull from each online member at once.
    resume() {
      importedFor = '';
      since.clear();
      return Promise.all(group.peerStates().filter((state) => state.online).map((state) => pull(state.member.machineId)));
    },
    // POST /peer/v2/board: the gateway already proved a member certificate and limited the body.
    async peerPush(value, callerId) {
      if (!active()) return reply(409, { error: BOARD_SYNC_OFF });
      const body = validBoardBody(value);
      const ids = members();
      // A5: each origin is the sender or a current member; a member that left gets nothing and its entries count for nothing.
      if (!body || !ids.has(callerId) || !origins(body).every((origin) => origin === callerId || ids.has(origin))) {
        return reply(400, { error: 'Invalid board state.' });
      }
      await ready();
      if (merge(body)) { await save(); onChange(); }
      return reply(200, { api: 1 });
    },
    // GET /peer/v2/board?since=<ms>: the entries that this machine stored after `since` (its own clock), of current members only.
    async peerPull(sinceMs) {
      if (!active()) return reply(409, { error: BOARD_SYNC_OFF });
      await ready();
      await save();
      const ids = members();
      const values = [];
      for (const [key, entry] of Object.entries(store.entries)) {
        for (const [name, value] of Object.entries(entry)) if (value.storedAtMs > sinceMs && ids.has(value.origin)) values.push([key, name, value]);
      }
      values.sort((left, right) => left[2].storedAtMs - right[2].storedAtMs);
      // One millisecond back: an entry stored later in this millisecond comes with the next pull (a repeat changes nothing).
      let nowMs = Math.max(0, now() - 1);
      const entries = {};
      for (const [key, name, value] of values) {
        // shortcut: a reply ends before the entry that makes 5001 keys and the next pull starts at its time; more than 5000 keys
        // stored in the same millisecond would repeat, which needs a sequence number if it ever happens.
        if (!entries[key] && Object.keys(entries).length >= BOARD_SYNC_MAX_ENTRIES) { nowMs = Math.max(0, value.storedAtMs - 1); break; }
        (entries[key] ??= {})[name] = wire(value);
      }
      const pinOrder = store.pinOrder && store.pinOrder.storedAtMs > sinceMs && ids.has(store.pinOrder.origin) ? { pinOrder: wire(store.pinOrder) } : {};
      return reply(200, { api: 1, nowMs, entries, ...pinOrder });
    },
  };
}
