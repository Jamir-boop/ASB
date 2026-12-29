// Makes board-snapshot.json: what the snapshot of the baseline does for random lists of steps (always the same ones), and what it reads and writes as the
// saved last list. The clock, the timers, the folders, the watches, and the scans are made up; the saved lists are real files in a temporary folder.
// Use: ASB_BASELINE=<baseline folder> node make-board-snapshot.mjs [<lists of steps>] > board-snapshot.json
// The saved lists have three times this count. A larger count or another SEED gives a longer check:
// `ASB_BOARD_SNAPSHOT=<file> cargo test -p asb-engine --test baseline part_snapshot::oracle`. With FULL=1, the file has the texts and not only their hashes,
// so a failure shows the difference.
import { createHash } from 'node:crypto';
import fsPromises from 'node:fs/promises';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { pathToFileURL } from 'node:url';

const { DashboardSnapshot } = await import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', 'dashboard-snapshot.mjs')));
const count = Number(process.argv[2] ?? 100);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261224);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;

const digest = (text) => `#${createHash('sha256').update(text).digest('hex').slice(0, 16)}`;
const result = (text) => process.env.FULL || text.length <= 60 ? text : digest(text);
const turn = () => new Promise(setImmediate);
// A scan takes longer than everything else, so it ends only when nothing else goes on.
let quickLoads = [];
const settle = async () => {
  for (;;) {
    for (let index = 0; index < 6; index += 1) await turn();
    if (!quickLoads.length) return;
    quickLoads.shift()();
  }
};
const START = Date.parse('2026-10-07T22:30:00Z');

// The made-up folders: `folders` has the inode of each folder, `links` the paths that are a link to a folder, `faults` the error code of a path.
let world = null;
let pending = 0;
const failure = (code) => Object.assign(new Error(code), { code });
const real = {};
for (const name of ['stat', 'readdir', 'mkdir', 'chmod', 'writeFile', 'rename', 'unlink', 'lstat']) {
  real[name] = fsPromises[name];
  fsPromises[name] = async (target, ...args) => {
    if (world && (name === 'stat' || name === 'readdir')) return world[name](target);
    pending += 1;
    try { return await real[name](target, ...args); } finally { pending -= 1; }
  };
}
syncBuiltinESMExports();

const PROBES = ['/w', '/w/codex', '/w/codex/state_5.sqlite', '/w/codex/sessions', '/w/codex/sessions/a', '/w/codex/sessions/a/one.jsonl',
  '/w/codex/sessions/new', '/w/app', '/w/app/Cache', '/w/projects', '/w/projects/p/two.jsonl', '/w/late', '/w/late/x', '/w/pi',
  'data/codex', 'data/codex/a', path.resolve('data/codex/a')];
const NAMES = [null, null, '', 'a', 'b', 'new', 'p', 'one.jsonl', 'two.jsonl', 'dir/one.jsonl', 'x/../b', '../b', '..b', 'x/../../b', '/w/abs', 'é\ud83d\ude00', 'skip'];
const SPECS = [
  { path: '/w/config', optional: true },
  { path: '/w/codex', source: 'codex' },
  { path: '/w/codex/sessions', source: 'codex', recursive: true },
  { path: '/w/app', source: 'claude', optional: true },
  { path: '/w/projects', source: 'claude', recursive: true },
  { path: '/w/late', source: 'claude', recursive: true, optional: true },
  { path: '/w/late', source: 'codex' },
  { path: '/w/pi', source: 'pi', recursive: true, optional: true },
  { path: 'data/codex', source: 'codex', recursive: true, optional: true },
];
const FOLDERS = ['/w/config', '/w/codex', '/w/codex/sessions', '/w/codex/sessions/a', '/w/codex/sessions/a/b', '/w/codex/sessions/new', '/w/app',
  '/w/projects', '/w/projects/p', '/w/projects/p/a', '/w/late', '/w/late/a', '/w/pi', '/w/pi/new', 'data/codex', 'data/codex/a'];

function makeWorld(log) {
  const folders = new Map(), links = new Set(), faults = new Map();
  let inode = 10;
  const below = (target) => (folder) => folder === target || folder.startsWith(`${target}/`);
  return {
    make(target) {
      if (target === '/w' || target === '.' || folders.has(target)) return;
      this.make(path.dirname(target));
      folders.set(target, inode += 1);
    },
    remove(target) { for (const folder of [...folders.keys()].filter(below(target))) folders.delete(folder); },
    replace(target) { if (folders.has(target)) folders.set(target, inode += 1); },
    link(target) { if (links.has(target)) links.delete(target); else links.add(target); },
    fault(target, code) { if (code) faults.set(target, code); else faults.delete(target); },
    async stat(target) {
      log(`stat ${target}`);
      if (faults.has(target)) throw failure(faults.get(target));
      if (!folders.has(target)) throw failure('ENOENT');
      return { dev: 7, ino: folders.get(target), isDirectory: () => true };
    },
    async readdir(target) {
      log(`readdir ${target}`);
      if (faults.has(`${target}/`)) throw failure(faults.get(`${target}/`));
      if (!folders.has(target)) throw failure('ENOENT');
      const names = [...folders.keys()].filter((folder) => path.dirname(folder) === target).map((folder) => path.basename(folder)).sort();
      return names.map((name) => ({ name, isDirectory: () => !links.has(path.join(target, name)) }));
    },
  };
}

const rowOf = (index) => ({ id: `row-${index}`, title: pick(['One', 'Two', 'é\ud83d\ude00']),
  ...(chance(0.7) && { state: pick(['idle', 'idle', 'idle', 'working', 'working', 'waiting', 'unknown']) }), ...(chance(0.2) && { remote: true }), ...(chance(0.2) && { archived: true }) });
const makeBoard = (at) => {
  const working = chance(0.4);
  return { rows: Array.from({ length: int(4) }, (_, index) => rowOf(index)), interval: working ? 2000 : 5000,
    local: pick([null, null, null, 2000, 5000]), next: pick([null, null, null, 0, at + 1, at + 700, at + 2500, at + 7000.5, at + 40_000, at - 5]) };
};
const dashboardOf = ({ rows, interval, local, next }, at, check) => {
  const dashboard = { generatedAtMs: at, providers: [], threads: structuredClone(rows), refreshIntervalMs: interval, messages: [] };
  if (next !== null) Object.defineProperty(dashboard, 'nextStatusCheckAtMs', { value: next });
  if (local !== null) Object.defineProperty(dashboard, 'localRefreshIntervalMs', { value: local });
  Object.defineProperty(dashboard, 'checkSourceStatus', { value: check });
  return dashboard;
};
const timerKind = ({ name, constructor }) => name === 'retryAdaptiveWatchers' ? 1 : name === 'pollServiceDashboard' ? 2 : constructor.name === 'AsyncFunction' ? 3 : 0;

async function makeRun() {
  let lines = [], events = [];
  quickLoads = [];
  const log = (line) => { lines.push(line); };
  let mono = 0, skew = 0, timerOrder = 0;
  const now = () => START + mono + skew;
  world = makeWorld(log);
  const setup = { service: chance(0.6), debounce: pick([0, 250, 250, 250, 911]), platform: pick(['linux', 'linux', 'linux', 'darwin']), native: chance(0.6),
    fields: chance(0.4), hasPaths: chance(0.9), specs: SPECS.map((_, index) => index).filter(() => chance(0.5)), board: makeBoard(START), folders: FOLDERS.filter(() => chance(0.7)) };
  setup.folders.forEach((folder) => world.make(folder));
  let specs = setup.specs, pathsFault = false, watchFault = false, board = setup.board, mode = 'now', found = [], fieldsFault = false;
  const held = [], heldOpens = [], timers = new Set(), watches = [], clients = [], boards = new Map();
  const loadBoard = () => {
    const dashboard = dashboardOf(board, now(), async () => { log('check'); if (found === null) throw new Error('check'); return found; });
    boards.set(dashboard, boards.size + 1);
    return dashboard;
  };
  const snapshot = new DashboardSnapshot({
    dashboardWatchPaths: setup.hasPaths ? () => {
      log('paths');
      if (pathsFault) throw new Error('paths');
      return specs.map((index) => ({ ...SPECS[index], acceptEvent: (name, event) => !name.includes('skip') && !(event === 'rename' && name === 'b') }));
    } : [],
    dashboardSourceChanged: (source, { filePath, index }) => log(`changed ${source} ${filePath.replace(process.cwd(), '<cwd>')} ${index}`),
    watchDashboardPath(target, { recursive }, callback) {
      log(`watch ${target} ${recursive}`);
      if (watchFault) throw failure('ENOSPC');
      if (recursive && !setup.native) throw failure('ERR_FEATURE_UNAVAILABLE_ON_PLATFORM');
      const watcher = new EventEmitter();
      const entry = { target, callback, watcher, isOpen: true };
      watcher.close = () => { if (entry.isOpen) log(`close ${target}`); entry.isOpen = false; };
      watches.push(entry);
      return watcher;
    },
    dashboardSetTimeout(callback, delay) {
      const wait = delay >= 1 && delay <= 2 ** 31 - 1 ? Math.trunc(delay) : 1;
      const timer = { callback, at: mono + wait, order: timerOrder += 1, unref() {} };
      timers.add(timer);
      return timer;
    },
    dashboardClearTimeout: (timer) => timers.delete(timer),
    dashboardPlatform: setup.platform, dashboardWatchDebounceMs: setup.debounce, now, serviceMode: setup.service,
    loadDashboard: async ({ sourceScans }) => {
      log(`load ${['codex', 'claude'].map((source) => sourceScans[source] ? PROBES.map((probe) => {
        const { canReuse, unchanged } = sourceScans[source];
        return +canReuse(probe) + 2 * unchanged(probe) + 4 * unchanged(probe, (file, index) => index);
      }).join('') : 'full').join(' ')}`);
      if (mode === 'held') return new Promise((resolve, reject) => held.push((isGood) => isGood ? resolve(loadBoard()) : reject(new Error('load'))));
      const isGood = mode === 'now';
      await new Promise((resolve) => quickLoads.push(resolve));
      if (!isGood) throw new Error('load');
      return loadBoard();
    },
    openThread: (thread, token) => {
      log(`open ${token}`);
      return new Promise((resolve, reject) => heldOpens.push((isGood) => isGood ? resolve(token) : reject(new Error(token))));
    },
    dashboardEventFields: setup.fields ? async () => { log('fields'); await null; if (fieldsFault) throw new Error('fields'); return { panel: boards.get(snapshot.cachedDashboard()) ?? 0 }; } : null,
  });
  const server = new EventEmitter();
  server.close = () => {};
  snapshot.attach(server);
  const steps = [];
  let readers = 0;
  const connect = () => {
    const client = { id: clients.length, request: new EventEmitter(), isOpen: true };
    clients.push(client);
    let text = '';
    snapshot.serveEvents(client.request, { writeHead() {}, end: () => { events.push([client.id, 'end']); }, write(part) {
      text += part;
      if (text.endsWith('\n\n') && text.length > 2) { events.push([client.id, text.trim().slice('event: '.length)]); text = ''; }
    } }, { uiClient: true });
  };
  const actions = {
    // The time goes on, and each timer runs at its time. Timers with the same time end the list, because their order is not fixed.
    async time(wait) {
      const end = mono + wait;
      for (;;) {
        const due = [...timers].filter((timer) => timer.at <= end).sort((a, b) => a.at - b.at);
        if (!due.length) break;
        if (due[1]?.at === due[0].at) return false;
        timers.delete(due[0]);
        mono = due[0].at;
        log(`timer ${timerKind(due[0].callback)}`);
        due[0].callback();
        await settle();
      }
      mono = end;
    },
    clock(change) { skew += change; },
    event(index, kind, name) {
      const entry = watches[index];
      if (kind === 'error') entry.watcher.emit('error', new Error('watch')); else entry.callback(kind, name);
    },
    burst(index, kind, size) { for (let file = 0; file < size; file += 1) watches[index].callback(kind, `f${file}`); },
    make: (target) => world.make(target), remove: (target) => world.remove(target), replace: (target) => world.replace(target),
    link: (target) => world.link(target), fault: (target, code) => world.fault(target, code),
    mode(value) { mode = value; }, release(isGood) { held.shift()?.(isGood); }, board(value) { board = value; }, found(value) { found = value; },
    specs(value) { specs = value; }, pathsFault(value) { pathsFault = value; }, watchFault(value) { watchFault = value; }, fieldsFault(value) { fieldsFault = value; },
    load(force) {
      const reader = readers += 1;
      snapshot.loadSharedDashboard({ force }).then((dashboard) => log(`reader ${reader} ${boards.get(dashboard)}`), (error) => log(`reader ${reader} ${error.message}`));
    },
    // A change of a cached row, which a real one always ends with an invalidation.
    row(title) { const row = snapshot.cachedDashboard()?.threads[0]; if (row) row.title = title; },
    invalidate(reason, hard, dirty) { snapshot.invalidateDashboard(reason, { hard, dirty }); },
    text() { const dashboard = snapshot.cachedDashboard(); log(dashboard ? snapshot.listText(dashboard) : 'no board'); },
    connect, leave(index) { clients[index].request.emit('close'); },
    raise(value) { log(`raise ${snapshot.raiseEvent(value)}`); },
    send(value) { snapshot.broadcastEvent('sound', value); },
    openRow(row, token, via) { snapshot.openThreadOnce(row, token, via ?? undefined).then((value) => log(`opened ${token} ${value}`), (error) => log(`opened ${token} ${error.message}`)); },
    releaseOpen(isGood) { heldOpens.shift()?.(isGood); },
    start() { server.emit('listening'); },
    close() { server.close(); },
  };
  const step = async (name, ...args) => {
    lines = [];
    events = [];
    const isDone = await actions[name](...args);
    if (isDone === false) return false;
    await settle();
    const left = [0, 1, 2, 3].map((kind) => { const timer = [...timers].find((item) => timerKind(item.callback) === kind); return timer ? timer.at - mono : null; });
    steps.push([name, args, result(JSON.stringify([lines, events.sort((a, b) => a[0] - b[0]), left, boards.get(snapshot.cachedDashboard()) ?? 0]))]);
  };
  const randomStep = () => {
    const at = now();
    const open = watches.map((entry, index) => [entry, index]).filter(([entry]) => entry.isOpen || chance(0.1)).map(([, index]) => index);
    const kinds = [
      [14, () => ['time', pick([1, 7, 100, 249, 250, 251, 999, 1000, 1999, 2000, 2001, 4999, 5000, 5001, 29_999, 30_000, 30_001, 59_999, 60_000, 299_999, 300_000, 300_001])]],
      [6, () => ['time', 1 + int(3000)]],
      [1, () => ['clock', pick([-1, -1000, -10_000, 5000, 3_600_000, -3_600_000])]],
      [open.length ? 14 : 0, () => { const index = pick(open), own = path.basename(targets(index)); return ['event', index, pick(['change', 'change', 'rename', 'rename', 'rename', ...(chance(0.2) ? ['error'] : [])]), pick([...NAMES, own])]; }],
      [open.length ? 1 : 0, () => ['burst', pick(open), pick(['change', 'rename']), pick([63, 64, 65, 127, 128, 129])]],
      [4, () => ['make', pick(FOLDERS)]], [3, () => ['remove', pick(FOLDERS)]], [2, () => ['replace', pick(FOLDERS)]], [1, () => ['link', pick(FOLDERS)]],
      [2, () => ['fault', `${pick(FOLDERS)}${pick(['', '/'])}`, pick([null, null, 'EACCES', 'ENOENT', 'ENOTDIR'])]],
      [4, () => ['mode', pick(['now', 'now', 'held', 'held', 'fail'])]], [held.length ? 10 : 0, () => ['release', chance(0.8)]], [4, () => ['board', makeBoard(at)]],
      [2, () => ['found', pick([null, [], [], [{ source: 'codex', filePath: '/w/codex/sessions/a/one.jsonl', index: false }], [{ source: 'claude', filePath: '', index: true }, { source: 'claude', filePath: '/w/projects/p/two.jsonl', index: true }]])]],
      [1, () => ['specs', SPECS.map((_, index) => index).filter(() => chance(0.5))]], [1, () => ['pathsFault', chance(0.4)]], [1, () => ['watchFault', chance(0.4)]], [1, () => ['fieldsFault', chance(0.4)]],
      [12, () => ['load', chance(0.3)]], [2, () => ['row', pick(['One', 'Three'])]], [7, () => ['invalidate', pick(['asb-one', 'asb-two']), chance(0.4), chance(0.6)]], [4, () => ['text']],
      [3, () => ['connect']], [clients.some((client) => client.isOpen) ? 1 : 0, () => { const client = pick(clients.filter((item) => item.isOpen)); client.isOpen = false; return ['leave', client.id]; }],
      [3, () => ['raise', pick([{ app: 'one.desktop' }, { app: 'two.desktop' }, { window: { pid: 5 } }, { window: { pid: 5, title: '' } }, { window: { pid: 5, title: 'A' } }])]], [1, () => ['send', { file: 'done', clientId: null }]],
      [3, () => ['openRow', pick([{ id: 'one' }, { id: 'one', provider: 'codex' }, { id: '', externalId: 'one' }, { id: 'one', opensInRune: true, opensInKitty: true }, { id: 'one', opensInKitty: true }, { id: 'two', provider: 'opencode' }]),
        `t${steps.length}`, pick([null, null, 'cli', 'rune', 'resume'])]], [heldOpens.length ? 3 : 0, () => ['releaseOpen', chance(0.7)]],
    ];
    let place = random() * kinds.reduce((sum, [weight]) => sum + weight, 0);
    return kinds.find(([weight]) => (place -= weight) < 0)[1]();
  };
  const targets = (index) => watches[index].target ?? '';
  const isWhole = async (...args) => await step(...args) !== false;
  let isGood = await isWhole('start');
  const length = 30 + int(31);
  while (isGood && steps.length < length) isGood = await isWhole(...randomStep());
  if (isGood) {
    await isWhole('close');
    for (let index = 0; index < 4 && isGood; index += 1) isGood = await isWhole(...pick([['release', true], ['release', false], ['time', 60_000], ['load', false], ['invalidate', 'late', false, true]]));
  }
  return { setup, steps };
}

const runs = [];
while (runs.length < count) {
  const run = await makeRun();
  if (run.steps.length > 8) runs.push(run);
}
world = null;

// The saved list.
const folder = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-snapshot-'));
process.on('exit', () => fs.rmSync(folder, { recursive: true, force: true }));
process.umask(0o022);
const REVISION = 'a'.repeat(64), OTHER = 'b'.repeat(64), MACHINE = '0123456789abcdef';
const providerOf = () => ({ id: 'codex', label: 'Codex', status: 'ready', ...(chance(0.7) && { provider: 'codex' }), ...(chance(0.7) && { color: '#3584e4' }), message: pick(['', 'Made-up text']) });
const savedRow = (index) => ({ id: chance(0.2) ? `m:${MACHINE}:${index}` : `row-${index}`, ...(chance(0.9) && { provider: pick(['codex', 'codex', 'opencode', 'claude-duet']) }),
  title: pick(['One', 'Two é\ud83d\ude00', 'A "quote"\n', '\u2028']), ...(chance(0.4) && { remote: pick([true, true, false, null]) }), ...(chance(0.3) && { archived: pick([true, false, null]) }),
  ...(chance(0.8) && { state: pick(['idle', 'working', 'waiting']) }), ...(chance(0.7) && { pending: pick([true, false]) }), updatedAtMs: pick([START, START - 0.5, 0]),
  ...(chance(0.4) && { canMessage: chance(0.5), messageReason: 'relay' }), ...(chance(0.3) && { canResume: true, canWake: true, canAttach: false }), ...(chance(0.3) && { model: 'm', nested: { b: 1, a: [1, null] } }) });
const savedBoard = () => {
  const threads = Array.from({ length: int(6) }, (_, index) => savedRow(index));
  const id = () => pick([...threads.map((row) => row.id), 'gone']);
  return { providers: Array.from({ length: int(3) }, providerOf), threads, refreshIntervalMs: pick([2000, 5000]), messages: Array.from({ length: int(4) }, () => ({ from: id(), to: id(), atMs: START - int(1000) })),
    ...(chance(0.7) && { pinnedOrder: Array.from({ length: int(4) }, id) }), ...(chance(0.7) && { persistentUnread: chance(0.5) }), ...(chance(0.9) && { sourcesRevision: pick([REVISION, REVISION, REVISION, null]) }) };
};
const VALUES = [null, true, false, 0, 1, -1, 1.5, 5000, 2 ** 53, 2 ** 53 - 1, '', 'x', [], {}, [null], [1], [{}], ['x'], { id: 'one' }];
const savedFile = () => {
  const list = savedBoard();
  list.threads = list.threads.filter((row) => !row.remote);
  list.summary = { needs: int(3), working: int(3), total: int(9) };
  if (chance(0.8)) list.sourcesRevision = pick([REVISION, REVISION, REVISION, null, OTHER]);
  const record = { version: 1, machineId: MACHINE, sourcesRevision: list.sourcesRevision ?? null, savedAtMs: START - pick([0, 5000, 29_999, 30_000, 30_001, 86_400_000, -5000]), list };
  if (chance(0.45)) {
    const owner = pick([record, record.list, record.list, record.list.summary, record.list.threads[0] ?? record, record.list.providers?.[0] ?? record, record.list.messages?.[0] ?? record]);
    const key = pick([...Object.keys(owner), 'more', '7', 'remote', 'question', 'questionText', 'approval']);
    if (chance(0.25)) delete owner[key]; else owner[key] = pick(VALUES);
  }
  if (chance(0.1)) {
    const items = pick([list.threads, list.providers, list.messages]);
    if (Array.isArray(items)) items[int(items.length + 1)] = pick([[], ['x'], [{}], null, { id: 'one' }]);
  }
  let text = JSON.stringify(record);
  if (chance(0.15)) text = text.replace('"One"', pick(['"T\\ud83d"', '"\\ud83d\\ude00 \\u0041"', '"x","9":1,"3":2,"title":"y"']));
  if (chance(0.05)) text = text.replace('"version":1', pick(['"version":1.0', '"version":1e0', '"version":"1"']));
  if (chance(0.05)) text = ` ${text}\n`;
  if (chance(0.04)) text = text.slice(0, int(text.length));
  if (chance(0.03)) text = `\ufeff${text}`;
  return text;
};
const saved = [];
for (let index = 0; index < count * 3; index += 1) {
  const root = path.join(folder, String(index)), file = path.join(root, 'asb', 'last-list.json');
  fs.mkdirSync(root, { mode: 0o700 });
  const one = { text: chance(0.9) ? savedFile() : null, mode: chance(0.9) ? 0o600 : pick([0o644, 0o400, 0o4600]), folderMode: chance(0.9) ? 0o700 : pick([0o755, 0o1700, 0o500]),
    machine: chance(0.93) ? MACHINE : pick(['', 'ffffffffffffffff']), revision: chance(0.9) ? REVISION : pick([null, OTHER, 'error']), wait: pick([0, 1, 5000, 24_999, 25_000, 30_000, 60_000]),
    board: savedBoard(), local: pick([null, 2000, 5000]), service: chance(0.95) };
  if (one.text !== null || chance(0.5)) {
    fs.mkdirSync(path.dirname(file), { mode: 0o700 });
    if (one.text !== null) fs.writeFileSync(file, one.text);
    if (one.text !== null) fs.chmodSync(file, one.mode);
    fs.chmodSync(path.dirname(file), one.folderMode);
    one.hasFolder = true;
  }
  let at = START, release;
  const gate = new Promise((resolve) => { release = resolve; });
  const snapshot = new DashboardSnapshot({ serviceMode: one.service, now: () => at, savedListFile: file, savedListMachineId: () => one.machine,
    dashboardSetTimeout: () => ({ unref() {} }), dashboardClearTimeout() {},
    readSourcesRevision: async () => { if (one.revision === 'error') throw new Error('revision'); return one.revision; },
    loadDashboard: async () => {
      await gate;
      const dashboard = { generatedAtMs: at, ...structuredClone(one.board) };
      if (one.local !== null) Object.defineProperty(dashboard, 'localRefreshIntervalMs', { value: one.local });
      return dashboard;
    } });
  const server = new EventEmitter();
  server.close = () => {};
  snapshot.attach(server);
  server.emit('listening');
  const stale = await snapshot.staleList();
  at += one.wait;
  release();
  await snapshot.loadSharedDashboard();
  for (let quiet = 0; quiet < 6; quiet += 1) { await turn(); if (pending) quiet = 0; }
  const contents = () => { try { return fs.readFileSync(file, 'utf8'); } catch (error) { return error.code; } };
  const info = (target) => { try { return (fs.lstatSync(target).mode & 0o7777).toString(8); } catch (error) { return error.code; } };
  const first = [stale ? [stale.text, stale.savedAtMs] : null, await snapshot.staleList(), contents(), info(file), info(path.dirname(file)), fs.existsSync(path.dirname(file)) ? fs.readdirSync(path.dirname(file)) : null];
  server.close();
  if (one.hasFolder) fs.chmodSync(path.dirname(file), 0o700);
  saved.push([one, ...first.map((value) => result(JSON.stringify(value)))]);
}

console.log(`{"runs":[\n${runs.map((run) => JSON.stringify(run)).join(',\n')}\n],"saved":[\n${saved.map((one) => JSON.stringify(one)).join(',\n')}\n]}`);
process.exit();
