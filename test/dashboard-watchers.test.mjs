import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { watch } from 'node:fs';
import fsPromises, { mkdtemp, mkdir, rename, rm, writeFile } from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { setTimeout as delay } from 'node:timers/promises';
import os from 'node:os';
import path from 'node:path';
import { DashboardSnapshot } from '../src/dashboard-snapshot.mjs';
import { getCodexCacheStats } from '../src/codex-data.mjs';

// The snapshot imports stat and readdir by name: the counters replace the built-in exports for this test process.
const calls = { stat: 0, readdir: 0 };
let countedRoot = '\0';
for (const name of ['stat', 'readdir']) {
  const original = fsPromises[name];
  fsPromises[name] = (target, ...args) => {
    if (String(target).startsWith(countedRoot)) calls[name] += 1;
    return original(target, ...args);
  };
}
syncBuiltinESMExports();

async function until(predicate) {
  const deadline = performance.now() + 5_000;
  while (performance.now() < deadline) {
    if (await predicate()) return;
    await delay(5);
  }
  assert.fail('Expected asynchronous work to finish.');
}

async function fixture(t, { watchPaths, readWatchPaths = (paths) => paths, realWatch = false, acceptEvent } = {}) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-watchers-'));
  const root = path.join(dir, 'sessions');
  await mkdir(path.join(root, 'a', 'b'), { recursive: true });
  await mkdir(path.join(root, 'c'));
  const paths = watchPaths ? await watchPaths(dir, root) : [{ path: root, source: 'codex', recursive: true, acceptEvent }];
  const watches = [];
  const hints = [];
  const timers = [];
  let clock = Date.parse('2026-10-09T10:00:00Z');
  let loads = 0;
  let reads = 0;
  const openAtLoad = [];
  const open = () => watches.filter((item) => !item.watcher.closed).map((item) => item.target).sort();
  const snapshot = new DashboardSnapshot({
    dashboardWatchPaths: () => { reads += 1; return readWatchPaths(paths); }, dashboardPlatform: 'linux', now: () => clock,
    dashboardSourceChanged: (source, hint) => hints.push({ source, ...hint }),
    dashboardSetTimeout(callback, milliseconds) { const timer = { callback, milliseconds, at: clock + milliseconds, unref() {} }; timers.push(timer); return timer; },
    dashboardClearTimeout(timer) { timer.done = true; },
    loadDashboard: async () => { loads += 1; openAtLoad.push(open()); return { threads: [] }; },
    ...(realWatch ? {} : { watchDashboardPath(target, options, callback) {
      const watcher = new EventEmitter();
      watcher.close = () => { watcher.closed = true; };
      watches.push({ target, options, callback, watcher });
      return watcher;
    } }),
  });
  const server = new EventEmitter();
  server.close = () => {};
  snapshot.attach(server);
  t.after(async () => { server.close(); countedRoot = '\0'; await rm(dir, { recursive: true, force: true }); });
  // The first reconcile, awaited.
  await Promise.all(server.listeners('listening').map((listener) => listener()));
  const retryTimers = () => timers.filter((timer) => !timer.done && timer.callback.name === 'retryAdaptiveWatchers');
  const fire = async (timer) => { timer.done = true; clock = Math.max(clock, timer.at); await timer.callback(); };
  countedRoot = dir;
  calls.stat = 0;
  calls.readdir = 0;
  const performanceNow = () => snapshot.performanceSnapshot().dashboard;
  return { dir, root, paths, watches, hints, snapshot, performanceNow, open, openAtLoad, loads: () => loads, reads: () => reads,
    advance(milliseconds) { clock += milliseconds; },
    // The delays of the pending retry timers.
    pending: () => retryTimers().map((timer) => timer.milliseconds),
    // Runs the one pending retry timer, at its due time.
    async tick() { const [timer, ...rest] = retryTimers(); assert.ok(timer && !rest.length); await fire(timer); },
    // Runs the retry timers that are due in the next milliseconds, in time order.
    async run(milliseconds) {
      const end = clock + milliseconds;
      for (let timer; (timer = retryTimers().sort((a, b) => a.at - b.at)[0]) && timer.at <= end;) await fire(timer);
      clock = end;
    },
    emit(target, event, filename) { watches.findLast((item) => item.target === target && !item.watcher.closed).callback(event, filename); },
    async dirtyLoad() { assert.equal(performanceNow().dirty, true); await snapshot.loadSharedDashboard(); },
  };
}

test('steady state: dirty loads and change events cause no stat, readdir, or walk', async (t) => {
  const f = await fixture(t);
  assert.deepEqual(f.open(), [f.root, path.join(f.root, 'a'), path.join(f.root, 'a', 'b'), path.join(f.root, 'c')]);
  assert.ok(f.watches.every((item) => item.options.recursive === false));
  assert.deepEqual([f.performanceNow().watchWalks, f.performanceNow().watchCoverage], [1, true]);
  for (let round = 0; round < 5; round += 1) {
    f.emit(path.join(f.root, 'a', 'b'), 'change', 'rollout-a.jsonl');
    await f.dirtyLoad();
    f.advance(5_000);
  }
  assert.equal(f.loads(), 5);
  assert.deepEqual(calls, { stat: 0, readdir: 0 });
  assert.equal(f.performanceNow().watchWalks, 1);
  assert.equal(f.watches.length, 4);
});

test('full coverage with no failures arms no retry timer, and 10 quiet minutes read and walk nothing', async (t) => {
  const f = await fixture(t);
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [true, []]);
  const reads = f.reads();
  await f.run(600_000);
  assert.deepEqual([f.reads() - reads, calls, f.performanceNow().watchWalks, f.pending()], [0, { stat: 0, readdir: 0 }, 1, []]);
});

test('a rename event for a new directory attaches it and its nested directory without a full walk', async (t) => {
  // The filter drops every rename event: structure work must not depend on it.
  const f = await fixture(t, { acceptEvent: (filename, event) => event !== 'rename' });
  await mkdir(path.join(f.root, 'new', 'nested'), { recursive: true });
  f.emit(f.root, 'rename', 'new');
  assert.equal(f.performanceNow().dirty, false);
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await f.dirtyLoad();
  assert.deepEqual(f.open(), [f.root, path.join(f.root, 'a'), path.join(f.root, 'a', 'b'), path.join(f.root, 'c'),
    path.join(f.root, 'new'), path.join(f.root, 'new', 'nested')]);
  assert.equal(f.performanceNow().watchWalks, 1);
  // One stat for the event entry, then one stat and one readdir for each new directory.
  assert.deepEqual(calls, { stat: 3, readdir: 2 });
  await mkdir(path.join(f.root, 'new', 'nested', 'deep'));
  f.emit(path.join(f.root, 'new', 'nested'), 'rename', 'deep');
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await f.dirtyLoad();
  assert.ok(f.open().includes(path.join(f.root, 'new', 'nested', 'deep')));
  assert.equal(f.performanceNow().watchWalks, 1);
});

test('the scan that follows a directory creation event has the new watcher before it loads', async (t) => {
  const f = await fixture(t);
  await mkdir(path.join(f.root, 'new'));
  f.emit(f.root, 'rename', 'new');
  await f.dirtyLoad();
  assert.equal(f.openAtLoad.length, 1);
  assert.ok(f.openAtLoad[0].includes(path.join(f.root, 'new')));
  assert.equal(f.performanceNow().watchWalks, 1);
});

test('a rename event for a removed directory closes its watcher and those of its descendants', async (t) => {
  const f = await fixture(t);
  const removed = f.watches.filter((item) => item.target.startsWith(path.join(f.root, 'a')));
  assert.equal(removed.length, 2);
  await rm(path.join(f.root, 'a'), { recursive: true });
  f.emit(f.root, 'rename', 'a');
  await f.dirtyLoad();
  assert.ok(removed.every((item) => item.watcher.closed));
  assert.deepEqual(f.open(), [f.root, path.join(f.root, 'c')]);
  assert.deepEqual(calls, { stat: 1, readdir: 0 });
  assert.equal(f.performanceNow().watchWalks, 1);
});

test('rename events for plain and vanished files cost one stat each and attach nothing', async (t) => {
  const f = await fixture(t);
  await writeFile(path.join(f.root, 'c', 'rollout-new.jsonl'), '{}\n');
  f.emit(path.join(f.root, 'c'), 'rename', 'rollout-new.jsonl');
  await f.dirtyLoad();
  assert.deepEqual(calls, { stat: 1, readdir: 0 });
  // An atomic save: the temporary name is gone and the final name is a file.
  f.emit(path.join(f.root, 'c'), 'rename', 'rollout-new.jsonl.tmp');
  f.emit(path.join(f.root, 'c'), 'rename', 'rollout-new.jsonl');
  await f.dirtyLoad();
  assert.deepEqual(calls, { stat: 3, readdir: 0 });
  assert.equal(f.watches.length, 4);
  assert.ok(f.watches.every((item) => !item.watcher.closed));
  assert.equal(f.performanceNow().watchWalks, 1);
});

test('a large structure burst falls back to one full walk', async (t) => {
  const f = await fixture(t);
  await mkdir(path.join(f.root, 'burst'));
  for (let index = 0; index < 500; index += 1) f.emit(f.root, 'rename', index ? `file-${index}.tmp` : 'burst');
  await f.dirtyLoad();
  assert.equal(f.performanceNow().watchWalks, 2);
  assert.ok(f.open().includes(path.join(f.root, 'burst')));
  // The walk costs one stat and one readdir for each of the five directories, and nothing for the 500 entries.
  assert.deepEqual(calls, { stat: 5, readdir: 5 });
});

test('the 300 s safety walk runs only before a dirty load, and never on the retry timer', async (t) => {
  const f = await fixture(t, { watchPaths: (dir, root) => [{ path: root, source: 'codex', recursive: true },
    { path: path.join(dir, 'cache'), source: 'claude', optional: true }] });
  await mkdir(path.join(f.root, 'silent'));
  await f.run(300_000);
  await f.tick();
  assert.equal(f.performanceNow().watchWalks, 1);
  assert.deepEqual(calls, { stat: 6, readdir: 0 });
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await f.dirtyLoad();
  assert.equal(f.performanceNow().watchWalks, 2);
  assert.ok(f.open().includes(path.join(f.root, 'silent')));
  f.advance(299_000);
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await f.dirtyLoad();
  assert.equal(f.performanceNow().watchWalks, 2);
  f.advance(1_000);
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await f.dirtyLoad();
  assert.equal(f.performanceNow().watchWalks, 3);
});

test('the 5 s retry checks a missing required root without walking healthy directories and recovers its events', async (t) => {
  const f = await fixture(t, { watchPaths: (dir, root) => [{ path: root, source: 'codex', recursive: true },
    { path: path.join(dir, 'late'), source: 'claude', recursive: true }] });
  assert.equal(f.performanceNow().watchCoverage, false);
  assert.deepEqual(f.pending(), [5_000]);
  const healthy = [...f.watches];
  await f.tick();
  await f.tick();
  assert.deepEqual([f.performanceNow().watchWalks, f.performanceNow().watchCoverage], [1, false]);
  assert.deepEqual(calls, { stat: 2, readdir: 0 });
  assert.equal(f.watches.length, healthy.length);
  assert.ok(healthy.every((item) => !item.watcher.closed));
  const restored = path.join(f.dir, 'late', 'nested');
  await mkdir(restored, { recursive: true });
  await f.tick();
  assert.deepEqual([f.performanceNow().watchWalks, f.performanceNow().watchCoverage], [2, true]);
  assert.deepEqual(calls, { stat: 4, readdir: 2 });
  assert.deepEqual(f.pending(), []);
  assert.ok(f.open().includes(restored));
  f.emit(restored, 'change', 'local-synthetic.json');
  await f.dirtyLoad();
  assert.deepEqual(f.hints, [{ source: 'claude', filePath: path.join(restored, 'local-synthetic.json'), index: false }]);
  calls.stat = 0;
  calls.readdir = 0;
  await f.run(600_000);
  assert.equal(f.performanceNow().watchWalks, 2);
  assert.deepEqual(calls, { stat: 0, readdir: 0 });
});

test('failed watcher trees recover independently, replaced roots discard old watches, and source removal closes its tree', async (t) => {
  const f = await fixture(t, { watchPaths: async (dir, root) => {
    const other = path.join(dir, 'other');
    await mkdir(path.join(other, 'child'), { recursive: true });
    return [{ path: root, source: 'codex', recursive: true }, { path: other, source: 'claude', recursive: true }];
  } });
  const other = f.paths[1].path;
  const healthy = f.watches.filter((item) => item.target.startsWith(f.root));
  const failed = f.watches.find((item) => item.target === path.join(other, 'child'));
  failed.watcher.emit('error', new Error('Watch failed'));
  assert.equal(failed.watcher.closed, true);
  assert.equal(f.performanceNow().watchCoverage, false);
  await f.tick();
  assert.deepEqual(calls, { stat: 2, readdir: 2 });
  assert.equal(f.performanceNow().watchCoverage, true);
  assert.ok(healthy.every((item) => !item.watcher.closed));
  await f.dirtyLoad();
  f.emit(path.join(other, 'child'), 'change', 'local-recovered.json');
  await f.dirtyLoad();
  assert.equal(f.hints.at(-1).filePath, path.join(other, 'child', 'local-recovered.json'));
  const replaced = f.watches.filter((item) => item.target.startsWith(other) && !item.watcher.closed);
  await rename(other, `${other}-old`);
  await mkdir(path.join(other, 'new'), { recursive: true });
  f.emit(other, 'rename', path.basename(other));
  await f.dirtyLoad();
  assert.ok(replaced.every((item) => item.watcher.closed));
  assert.ok(!f.open().includes(path.join(other, 'child')));
  assert.ok(f.open().includes(path.join(other, 'new')));
  f.emit(path.join(other, 'new'), 'change', 'local-replaced.json');
  await f.dirtyLoad();
  assert.equal(f.hints.at(-1).filePath, path.join(other, 'new', 'local-replaced.json'));
  const removed = f.watches.filter((item) => item.target.startsWith(other));
  f.paths.pop();
  // The source registry is a watch root: its change makes the next load dirty.
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await f.dirtyLoad();
  assert.ok(removed.every((item) => item.watcher.closed));
  assert.deepEqual(f.open(), healthy.map((item) => item.target).sort());
  for (const item of removed) {
    item.callback('rename', 'new');
    item.watcher.emit('error', new Error('Stale watch error'));
  }
  assert.equal(f.performanceNow().dirty, false);
  assert.equal(f.performanceNow().watchCoverage, true);
  assert.deepEqual(f.pending(), []);
  assert.deepEqual(f.open(), healthy.map((item) => item.target).sort());
});

test('a watch path registry read error retries every 5 s until a read works, also after a dirty load', async (t) => {
  let fail = true;
  const f = await fixture(t, { readWatchPaths(paths) {
    if (fail) throw new Error('Source registry unavailable');
    return paths;
  } });
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [false, [5_000]]);
  await f.tick();
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [false, [5_000]]);
  fail = false;
  await f.tick();
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [true, []]);
  assert.deepEqual(calls, { stat: 4, readdir: 4 });
  fail = true;
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await assert.rejects(f.dirtyLoad(), /Source registry unavailable/);
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [false, [5_000]]);
  await f.tick();
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [false, [5_000]]);
  fail = false;
  await f.tick();
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [true, []]);
  assert.deepEqual(calls, { stat: 8, readdir: 8 });
  assert.equal(f.watches.length, 4);
});

test('a watcher error and a watch root that reports its own name each cause one full walk', async (t) => {
  const f = await fixture(t);
  const failed = f.watches.find((item) => item.target === path.join(f.root, 'c'));
  failed.watcher.emit('error', new Error('Watch failed'));
  assert.deepEqual([f.performanceNow().watchCoverage, f.pending()], [false, [5_000]]);
  await f.tick();
  assert.deepEqual([f.performanceNow().watchWalks, f.performanceNow().watchCoverage, f.pending()], [2, true, []]);
  assert.equal(f.open().length, 4);
  f.emit(f.root, 'rename', path.basename(f.root));
  await f.dirtyLoad();
  assert.equal(f.performanceNow().watchWalks, 3);
  f.emit(f.root, 'change', 'rollout-a.jsonl');
  await f.dirtyLoad();
  assert.deepEqual([f.performanceNow().watchWalks, f.pending()], [3, []]);
});

test('a changed watch path list and a restored optional path each trigger a walk', async (t) => {
  const f = await fixture(t, { watchPaths: (dir, root) => [{ path: root, source: 'codex', recursive: true },
    { path: path.join(dir, 'cache'), source: 'claude', optional: true }] });
  assert.deepEqual([f.performanceNow().watchWalks, f.performanceNow().watchCoverage, f.pending()], [1, true, [60_000]]);
  await f.tick();
  // A missing optional path costs one stat for each reconcile until it exists.
  assert.deepEqual(calls, { stat: 1, readdir: 0 });
  assert.deepEqual([f.performanceNow().watchWalks, f.pending()], [1, [60_000]]);
  await mkdir(path.join(f.dir, 'cache'));
  await f.tick();
  assert.equal(f.performanceNow().watchWalks, 2);
  assert.deepEqual(calls, { stat: 2, readdir: 0 });
  assert.ok(f.open().includes(path.join(f.dir, 'cache')));
  assert.deepEqual(f.pending(), []);
  // The source registry is a watch root: its change makes the next load dirty.
  const registryChange = async () => { f.emit(f.root, 'change', 'rollout-a.jsonl'); await f.dirtyLoad(); };
  calls.stat = 0;
  await registryChange();
  assert.deepEqual([f.performanceNow().watchWalks, calls.stat], [2, 0]);
  await mkdir(path.join(f.dir, 'extra'));
  f.paths.push({ path: path.join(f.dir, 'extra'), source: 'claude' });
  await registryChange();
  assert.equal(f.performanceNow().watchWalks, 3);
  assert.ok(f.open().includes(path.join(f.dir, 'extra')));
  f.paths.pop();
  await registryChange();
  assert.equal(f.performanceNow().watchWalks, 4);
  assert.ok(!f.open().includes(path.join(f.dir, 'extra')));
  await registryChange();
  assert.deepEqual([f.performanceNow().watchWalks, f.pending()], [4, []]);
});

test('real linux watches follow a new directory, a file written into it at once, and a replaced root', { skip: process.platform !== 'linux' }, async (t) => {
  // inotify instances are per user: open apps can use them all. Probe one watch and skip only for that limit.
  const probeDir = await mkdtemp(path.join(os.tmpdir(), 'asb-watch-probe-'));
  let probe;
  try {
    probe = watch(probeDir);
  } catch (error) {
    await rm(probeDir, { recursive: true, force: true });
    if (error.code === 'EMFILE' || error.code === 'ENOSPC') {
      t.skip(`inotify limit reached: ${error.code}`);
      return;
    }
    throw error;
  }
  probe.close();
  await rm(probeDir, { recursive: true, force: true });
  const f = await fixture(t, { realWatch: true });
  const dirty = () => f.performanceNow().dirty;
  const created = path.join(f.root, '2026');
  await mkdir(created);
  await writeFile(path.join(created, 'rollout-early.jsonl'), '{}\n');
  await until(dirty);
  await f.snapshot.loadSharedDashboard();
  assert.equal(f.performanceNow().watchWalks, 1);
  await until(async () => { if (dirty()) await f.snapshot.loadSharedDashboard(); return !dirty(); });
  await writeFile(path.join(created, 'rollout-late.jsonl'), '{}\n');
  await until(dirty);
  await rm(created, { recursive: true });
  await until(async () => { if (dirty()) await f.snapshot.loadSharedDashboard(); return !dirty(); });
  assert.equal(f.performanceNow().watchWalks, 1);
  await rename(f.root, `${f.root}-old`);
  await mkdir(f.root);
  await until(dirty);
  await until(async () => { if (dirty()) await f.snapshot.loadSharedDashboard(); return !dirty(); });
  assert.equal(f.performanceNow().watchWalks, 2);
  await writeFile(path.join(f.root, 'rollout-new-root.jsonl'), '{}\n');
  await until(dirty);
});

test('performance dashboard keeps the first load result fixed after success or error', async (t) => {
  for (const fails of [false, true]) {
    let loads = 0;
    const snapshot = new DashboardSnapshot({
      async loadDashboard() {
        loads += 1;
        if (fails && loads === 1) throw new Error('Made-up scan failure');
        return { threads: [] };
      },
    });
    const fields = (value) => ({ firstLoadMs: value.firstLoadMs, firstLoadDoneMs: value.firstLoadDoneMs,
      firstLoadBytes: value.firstLoadBytes, firstLoadDecompressions: value.firstLoadDecompressions });
    assert.deepEqual(fields(snapshot.performanceSnapshot().dashboard), {
      firstLoadMs: null, firstLoadDoneMs: null, firstLoadBytes: null, firstLoadDecompressions: null,
    });
    if (fails) await assert.rejects(snapshot.loadSharedDashboard(), /Made-up scan failure/);
    else await snapshot.loadSharedDashboard();
    const first = fields(snapshot.performanceSnapshot().dashboard);
    assert.equal(Number.isInteger(first.firstLoadMs), true);
    assert.equal(Number.isInteger(first.firstLoadDoneMs), true);
    assert.equal(typeof first.firstLoadDecompressions, 'number');
    assert.equal(Number.isInteger(first.firstLoadDecompressions), true);
    assert.equal(Object.keys(first.firstLoadBytes).join(','), 'codex,claude');
    assert.equal(Number.isInteger(first.firstLoadBytes.codex), true);
    assert.equal(Number.isInteger(first.firstLoadBytes.claude), true);
    // The Codex total holds the tail reads and the lifecycle reads.
    const codex = getCodexCacheStats();
    assert.equal(first.firstLoadBytes.codex, Object.values(codex).filter((value) => value && typeof value === 'object')
      .reduce((sum, value) => sum + (Number(value.bytesRead) || 0), 0) + codex.rolloutSignals.lifecycleBytesRead);
    await snapshot.loadSharedDashboard({ force: true });
    assert.deepEqual(fields(snapshot.performanceSnapshot().dashboard), first);
  }
});

test('60 scans reuse list text only for equal ordered list fields', async (t) => {
  let value = { generatedAtMs: 1, threads: [{ id: 'a', state: 'working' }, { id: 'b', state: 'idle' }],
    providers: [{ id: 'codex', status: 'ready' }], summary: { total: 2 }, refreshIntervalMs: 2_000 };
  const stringify = JSON.stringify;
  let texts = 0;
  t.mock.method(JSON, 'stringify', (input, ...args) => { if (input?.threads && input?.summary) texts += 1; return stringify(input, ...args); });
  const snapshot = new DashboardSnapshot({ loadDashboard: async () => value });
  for (let scan = 0; scan < 60; scan += 1) {
    const before = texts;
    const same = scan % 6 === 1;
    // Each scan builds new row objects, as the engine's row cache does.
    value = structuredClone(value);
    if (!same) {
      if (scan % 6 === 2) value = { ...value, threads: [...value.threads].reverse() };
      if (scan % 6 === 3) value = { ...value, summary: { total: scan } };
      if (scan % 6 === 4) value = { ...value, providers: [{ id: 'codex', status: scan % 12 ? 'ready' : 'warning' }] };
      if (scan % 6 === 5) value = { ...value, refreshIntervalMs: scan % 12 ? 5_000 : 2_000 };
      if (scan % 6 === 0) value = { ...value, threads: value.threads.map((row, index) => index ? row : { ...row, title: `Made-up ${scan}` }) };
    }
    value = { ...value, generatedAtMs: scan + 1, performance: { scan } };
    const dashboard = await snapshot.loadSharedDashboard({ force: true });
    const { generatedAtMs, performance, ...fields } = dashboard;
    assert.equal(snapshot.listText(dashboard), stringify({ ...fields, summary: { ...fields.summary } }));
    if (same) assert.equal(texts, before, 'An unchanged scan must not stringify the list.');
  }
});

// A service-mode snapshot with fake timers on a fake clock; run(ms) fires the due timers in time order.
async function serviceFixture(t, { covered = true, dashboard = () => ({ threads: [], refreshIntervalMs: 2_000 }) } = {}) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-service-scan-'));
  const timers = new Set();
  let clock = Date.parse('2026-10-20T10:00:00Z');
  const start = clock;
  const scans = [];
  const watches = [];
  const snapshot = new DashboardSnapshot({
    serviceMode: true, now: () => clock, dashboardPlatform: 'linux', dashboardWatchDebounceMs: 250,
    dashboardWatchPaths: covered ? [{ path: dir, source: 'codex' }] : [],
    dashboardSetTimeout(callback, milliseconds) { const timer = { callback, at: clock + milliseconds, unref() {} }; timers.add(timer); return timer; },
    dashboardClearTimeout(timer) { timers.delete(timer); },
    watchDashboardPath(target, options, callback) {
      const watcher = new EventEmitter();
      watcher.close = () => {};
      watches.push(callback);
      return watcher;
    },
    loadDashboard: async () => { scans.push(clock - start); return dashboard(clock); },
  });
  const server = new EventEmitter();
  server.close = () => {};
  snapshot.attach(server);
  t.after(async () => { server.close(); await rm(dir, { recursive: true, force: true }); });
  const settle = async () => { for (let count = 0; count < 5; count += 1) await delay(1); };
  server.emit('listening');
  await settle();
  return { snapshot, scans, watches,
    async run(milliseconds) {
      const end = clock + milliseconds;
      for (;;) {
        const next = [...timers].sort((a, b) => a.at - b.at)[0];
        if (!next || next.at > end) break;
        timers.delete(next);
        clock = Math.max(clock, next.at);
        await next.callback();
        await settle();
      }
      clock = end;
    } };
}

const workingDashboard = () => ({ threads: [{ id: 'local', state: 'working' }], refreshIntervalMs: 2_000 });

test('service mode with full watch coverage scans on a change, a status expiry, or the 5 min safety scan', async (t) => {
  const quiet = await serviceFixture(t, { dashboard: workingDashboard });
  await quiet.run(240_000);
  assert.deepEqual(quiet.scans, [0]);
  await quiet.run(60_000);
  assert.deepEqual(quiet.scans, [0, 300_000]);
  // A watch event gives one follow-up scan.
  quiet.watches.at(-1)('change', 'state_5.sqlite-wal');
  await quiet.run(5_000);
  assert.deepEqual(quiet.scans, [0, 300_000, 302_000]);
  // A peer change writes no file: it gets the same one follow-up scan, also with no reader.
  quiet.snapshot.invalidateDashboard('peer-sessions', { hard: false });
  await quiet.run(5_000);
  assert.deepEqual(quiet.scans, [0, 300_000, 302_000, 305_250]);

  const expiring = await serviceFixture(t, { dashboard: (now) => Object.defineProperty(workingDashboard(), 'nextStatusCheckAtMs', { value: now + 7_000 }) });
  await expiring.run(8_000);
  assert.deepEqual(expiring.scans, [0, 7_000]);
});

test('the 30 s active check starts a scan only for changed local Working or Waiting sources', async (t) => {
  for (const state of ['working', 'waiting']) {
    let changed = false, checks = 0;
    const f = await serviceFixture(t, { dashboard: () => Object.defineProperty({ threads: [{ id: 'local', state }], refreshIntervalMs: 2_000 },
      'checkSourceStatus', { value: async () => { checks += 1; return changed ? [{ source: 'codex', filePath: '/made-up/rollout.jsonl', index: false }] : []; } }) });
    await f.run(29_999);
    assert.equal(checks, 0);
    changed = true;
    await f.run(1);
    assert.equal(checks, 1);
    assert.deepEqual(f.scans, [0, 30_000]);
  }
  let checks = 0;
  const idle = await serviceFixture(t, { dashboard: () => Object.defineProperty({ threads: [{ state: 'idle' }, { state: 'working', remote: true }], refreshIntervalMs: 5_000 },
    'checkSourceStatus', { value: async () => { checks += 1; return []; } }) });
  await idle.run(240_000);
  assert.equal(checks, 0);
  assert.deepEqual(idle.scans, [0]);
});

test('service list events follow only list changes, also with a reader before the follow-up timer', async (t) => {
  let title = 'Made-up';
  const f = await serviceFixture(t, { dashboard: () => ({ threads: [{ id: 'local', title, state: 'idle' }], refreshIntervalMs: 5_000 }) });
  const events = [];
  const request = new EventEmitter();
  f.snapshot.serveEvents(request, { writeHead() {}, end() {}, write(text) { if (text.startsWith('data:')) events.push(JSON.parse(text.slice(6))); } });
  events.length = 0;
  for (let change = 0; change < 10; change += 1) {
    f.watches.at(-1)('change', `rollout-${change}.jsonl`);
    for (let read = 0; read < 5; read += 1) { await f.snapshot.loadSharedDashboard(); await f.run(200); }
  }
  assert.equal(events.length, 0);
  title = 'Changed';
  f.snapshot.invalidateDashboard('peer-sessions', { hard: false });
  assert.equal(events.length, 0);
  const revision = f.snapshot.revision();
  await f.run(250);
  assert.deepEqual(events.map((event) => event.reason), ['peer-sessions']);
  assert.notEqual(f.snapshot.revision(), revision);
  assert.equal((await f.snapshot.loadSharedDashboard()).threads[0].title, 'Changed');
  f.snapshot.invalidateDashboard('sources-change');
  assert.deepEqual(events.map((event) => event.reason), ['peer-sessions', 'sources-change']);
});

test('service mode without full watch coverage keeps the 2 s scans of a Working row', async (t) => {
  const f = await serviceFixture(t, { covered: false, dashboard: workingDashboard });
  await f.run(60_000);
  assert.equal(f.scans.length, 31);
});

test('the service scan interval comes from the local rows, not from the member rows of the JSON interval', async (t) => {
  const f = await serviceFixture(t, { covered: false, dashboard: () => Object.defineProperty(
    { threads: [{ id: 'm:member:row', remote: true, state: 'working' }], refreshIntervalMs: 2_000 }, 'localRefreshIntervalMs', { value: 5_000 }) });
  await f.run(60_000);
  assert.equal(f.scans.length, 13);
});
