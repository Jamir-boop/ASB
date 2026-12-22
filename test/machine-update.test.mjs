// The machine update: the compare rule, the package, the state, the automatic update, and the steps of the detached updater.
// No test starts a real launcher, systemctl, npm, PowerShell, or engine: execFile, spawn, kill, and find are fakes.
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { RUNTIME_FILES } from '../scripts/asb-package.mjs';
import { PROCESS_SCRIPT, runUpdate } from '../scripts/asb-update.mjs';
import { trayCommand } from '../scripts/asb-engine.mjs';
import { createMachineGroup, groupSettingsPath, memberVersionsPath, saveGroup } from '../src/machine-group.mjs';
import { createMachineUpdate, installKind, newerAsb, readPackage, writePackage, writeUpdateState } from '../src/machine-update.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const OLD = 'a'.repeat(40);
const NEW = 'b'.repeat(40);
const THIRD = 'c'.repeat(40);
const own = { asbVersion: '1.26.0', asbBuild: OLD, asbBuildAtMs: 1000 };
const newer = { asbVersion: '1.26.0', asbBuild: NEW, asbBuildAtMs: 2000 };
const temp = async (t) => {
  const folder = await mkdtemp(path.join(os.tmpdir(), 'asb-update-'));
  t.after(() => rm(folder, { recursive: true, force: true }));
  return folder;
};
const settle = async () => { for (let round = 0; round < 10; round += 1) await new Promise((resolve) => setTimeout(resolve, 5)); };
const read = async (file) => JSON.parse(await readFile(file, 'utf8'));
const text = (value) => Buffer.from(value).toString('base64');
const packageOf = (build = NEW, extra = {}) => ({ api: 1, version: '1.26.0', build, builtAtMs: 2000, files: [
  { path: 'package.json', data: text('{}') }, { path: 'src/build.txt', data: text(`${build} 2\n`) },
  { path: 'scripts/asb-package.mjs', data: text('') }, { path: 'scripts/asb', data: text('#!/bin/sh\n') }], ...extra });

test('newer is a higher version, or the same version with a later other build', () => {
  const at = (asbVersion, asbBuild = OLD, asbBuildAtMs = 1000) => ({ asbVersion, asbBuild, asbBuildAtMs });
  for (const [other, expected] of [[at('1.27.0'), true], [at('1.26.10', '', 0), true], [at('2.0.0', NEW, 1), true], [at('1.25.9', NEW, 9000), false],
    [at('1.26.0'), false], [at('1.26.0', NEW, 2000), true], [at('1.26.0', NEW, 1000), false], [at('1.26.0', NEW, 500), false], [at('1.26.0', OLD, 2000), false],
    [at('1.26.0', '', 0), false], [at('1.26.0-rc.1', NEW, 2000), false], [at('', NEW, 2000), false], [at('test', NEW, 2000), false]]) {
    assert.equal(newerAsb(other, own), expected, JSON.stringify(other));
  }
  assert.equal(newerAsb(at('1.26.0', NEW, 2000), at('1.26.0', '', 0)), false);
  assert.equal(newerAsb(own, at('1.26.0-rc.1', NEW, 2000)), true);
});

test('only a per-user install and a global npm install can update themselves', () => {
  const launcher = { ASB_INSTALLED_LAUNCHER: '/home/a/.local/bin/asb' };
  assert.equal(installKind('/home/a/.local/share/asb/releases/1.26.0', launcher).kind, 'user');
  assert.equal(installKind('/usr/lib/node_modules/agent-switch-board', {}).kind, 'npm');
  assert.equal(installKind('C:\\Users\\a\\AppData\\Roaming\\npm\\node_modules\\agent-switch-board', {}).kind, 'npm');
  assert.deepEqual(installKind('/usr/lib/asb', { ...launcher, ASB_SYSTEM_INSTALL: '1' }), { kind: '', refusal: 'Update ASB with your package manager.' });
  for (const root of ['/home/a/ASB', '/home/a/asb-1.26.0']) assert.deepEqual(installKind(root, {}), { kind: '', refusal: 'This ASB runs from a source folder.' });
});

test('a package has every runtime file, and the target writes the same bytes with the execute bits', async (t) => {
  const folder = path.join(await temp(t), 'package');
  const value = JSON.parse(JSON.stringify(await readPackage(ROOT, newer)));
  assert.deepEqual([value.api, value.version, value.build, value.builtAtMs], [1, '1.26.0', NEW, 2000]);
  assert.deepEqual(value.files.map((file) => file.path), RUNTIME_FILES);
  // A checkout has no build stamp.
  value.files.find((file) => file.path === 'src/build.txt').data = text(`${NEW} 2\n`);
  await mkdir(folder);
  await writeFile(path.join(folder, 'old-file'), 'old');
  await writePackage(value, folder);
  const written = (await readdir(folder, { recursive: true, withFileTypes: true })).filter((entry) => entry.isFile());
  assert.equal(written.length, RUNTIME_FILES.length);
  for (const file of RUNTIME_FILES) {
    if (file !== 'src/build.txt') assert.ok((await readFile(path.join(folder, file))).equals(await readFile(path.join(ROOT, file))), file);
    if (process.platform !== 'win32') {
      assert.equal((await stat(path.join(folder, file))).mode & 0o777, /\.sh$|^scripts\/asb(\.mjs)?$/.test(file) ? 0o755 : 0o644, file);
    }
  }
});

test('a package with a bad file name, a missing file, or another build stamp writes nothing', async (t) => {
  const home = await temp(t);
  const folder = path.join(home, 'package');
  const bad = [{ files: null }, { files: packageOf().files.slice(1) }, { build: THIRD }, { files: [...packageOf().files, { path: 'x', data: 1 }] },
    ...['../x', '/etc/x', 'a//b', 'a\\b', 'C:x', '', 'src/..', 'src/a\n'].map((name) => ({ files: [...packageOf().files, { path: name, data: '' }] }))];
  for (const change of bad) {
    await assert.rejects(writePackage(packageOf(NEW, change), folder), { message: 'The other machine sent a package that ASB cannot use.' }, JSON.stringify(change).slice(0, 200));
  }
  assert.deepEqual(await readdir(home), []);
});

// An engine's update object of a per-user install with a fake spawn.
async function updater(t, options = {}) {
  const directory = path.join(await temp(t), 'update');
  const spawned = [];
  const clock = { now: 1_000_000 };
  const settings = { ...own, directory, node: '/node', pid: 77, root: '/home/a/.local/share/asb/releases/1.26.0/', platform: 'linux',
    env: { ASB_INSTALLED_LAUNCHER: '/home/a/.local/bin/asb' }, now: () => clock.now, log: () => {},
    spawn: (...args) => {
      spawned.push(args);
      const child = Object.assign(new EventEmitter(), { unref() {} });
      spawned.child = child;
      setImmediate(() => child.emit('spawn'));
      return child;
    }, ...options };
  return { update: createMachineUpdate(settings), settings, directory, spawned, clock };
}

test('an update saves the package and its state, starts the detached updater, and runs one at a time', async (t) => {
  const { update, directory, spawned } = await updater(t);
  assert.deepEqual(await update.state(), { state: 'idle', error: '' });
  let send;
  const first = update.start(() => new Promise((resolve) => { send = resolve; }));
  await settle();
  assert.equal((await update.state()).state, 'running');
  await assert.rejects(update.start(async () => packageOf()), { statusCode: 409, message: 'An update runs already.' });
  send(packageOf());
  await first;
  assert.deepEqual(await read(path.join(directory, 'state.json')), { schema: 1, state: 'running', build: NEW, from: OLD, startedAtMs: 1_000_000, error: '' });
  assert.equal(spawned.length, 1);
  const [node, [script, plan], options] = spawned[0];
  assert.deepEqual([node, script], ['/node', path.join(directory, NEW, 'package', 'scripts', 'asb-update.mjs')]);
  assert.deepEqual(JSON.parse(plan), { kind: 'user', root: '/home/a/.local/share/asb/releases/1.26.0', launcher: '/home/a/.local/bin/asb', directory,
    build: NEW, from: OLD, pid: 77 });
  assert.deepEqual([options.detached, options.windowsHide, options.stdio[0]], [true, true, 'ignore']);
  await assert.rejects(update.start(async () => packageOf()), { message: 'An update runs already.' });
  // The updater writes its own result. One that crashes gives a failure at once.
  spawned.child.emit('exit', 1);
  await settle();
  assert.deepEqual(await update.state(), { state: 'failed', error: 'The update did not finish.' });
});

test('an update never goes to an equal or older build, and a failure keeps a plain error', async (t) => {
  const { update, directory, spawned } = await updater(t);
  for (const change of [{ build: OLD }, { builtAtMs: 500 }, { version: '1.25.0' }, { builtAtMs: 1000 }]) {
    await assert.rejects(update.start(async () => packageOf(NEW, change)), { message: 'This machine has the newest version.' });
  }
  assert.deepEqual(await update.state(), { state: 'idle', error: '' });
  await assert.rejects(update.start(async () => { throw new Error('/secret/path'); }), { statusCode: 409, message: 'ASB cannot save or start the new version.' });
  assert.deepEqual(await update.state(), { state: 'failed', error: 'ASB cannot save or start the new version.' });
  await assert.rejects(update.start(async () => ({ build: '../x' })), { message: 'The other machine sent a package that ASB cannot use.' });
  assert.deepEqual(spawned, []);
  assert.deepEqual((await readdir(directory)).sort(), ['state.json']);
  const source = await updater(t, { root: '/home/a/ASB' });
  await assert.rejects(source.update.start(async () => packageOf()), { message: 'This ASB runs from a source folder.' });
  assert.equal((await (await updater(t, { asbBuild: '' })).update.package()).status, 409);
});

test('the saved state: 10 min limit, an own failure, and idle with another build', async (t) => {
  const { update, settings, directory, clock } = await updater(t);
  const saved = { state: 'running', build: NEW, from: OLD, startedAtMs: clock.now, error: '' };
  await writeUpdateState(directory, saved);
  assert.equal((await update.state()).state, 'running');
  assert.deepEqual(await createMachineUpdate({ ...settings, ...newer }).state(), { state: 'idle', error: '' });
  clock.now += 600_000;
  assert.deepEqual(await update.state(), { state: 'failed', error: 'The update did not finish.' });
  await writeUpdateState(directory, { ...saved, state: 'failed', error: 'The installation failed.' });
  assert.deepEqual(await update.state(), { state: 'failed', error: 'The installation failed.' });
  await writeUpdateState(directory, { ...saved, state: 'done' });
  assert.equal((await update.state()).state, 'idle');
});

test('the first engine of an updated build updates ASB Bridge one time', async (t) => {
  const { update, settings, directory } = await updater(t);
  let runs = 0;
  const refresh = async () => { runs += 1; };
  const next = () => createMachineUpdate({ ...settings, ...newer });
  await next().refreshBridge(refresh);
  await writeUpdateState(directory, { state: 'running', build: NEW, from: OLD, startedAtMs: 0, error: '' });
  await update.refreshBridge(refresh);
  assert.equal(runs, 0);
  await next().refreshBridge(refresh);
  await next().refreshBridge(refresh);
  assert.equal(runs, 1);
});

const id = (letter) => letter.repeat(16);
const member = (letter, name) => ({ machineId: id(letter), name, certFingerprint: letter.repeat(64), addresses: [{ kind: 'lan', address: '192.168.1.10' }],
  port: 4630, addedBy: id('a'), addedAtMs: 10 });

// Machine a (this one) with members b and c. `hellos` has their hello fields, and `updater` is a fake update object.
async function group(t, { hellos = {}, settings, file, fake = {} } = {}) {
  file ??= path.join(await temp(t), 'group.json');
  await saveGroup(file, { schema: 1, groupId: '0123456789abcdef', self: { machineId: id('a'), name: 'debian' },
    members: [member('a', 'debian'), member('b', 'homeLP'), member('c', 'workLP')], removed: [], phones: [], removedPhones: [] });
  if (settings) await writeFile(groupSettingsPath(file), JSON.stringify(settings));
  const world = { file, hellos, requests: [], pulled: [], tried: [], open: false, clock: 1_000_000, timers: [], logs: [], answers: {} };
  const update = { refusal: '', state: async () => ({ state: 'idle', error: '' }), package: async () => ({ status: 200, body: {} }),
    tried: async (build) => world.tried.includes(build), markTried: async (build) => { world.tried.push(build); },
    start: async (fetchPackage) => { world.pulled.push(await fetchPackage()); }, ...fake };
  const request = async ({ member: { machineId }, path: route, ...options }) => {
    if (route.startsWith('/peer/v1/hello') && hellos[machineId[0]]) return { status: 200, body: { machineId, ...hellos[machineId[0]] } };
    if (['/peer/v1/package', '/peer/v1/update'].includes(route)) {
      world.requests.push([machineId[0], route, options.timeoutMs]);
      return world.answers[route] ?? { status: 200, body: { started: true, from: machineId[0] } };
    }
    // The tests set `online` themselves, so the sessions poll never ends.
    if (route === '/peer/v1/sessions') return new Promise(() => {});
    return { status: 503, body: null };
  };
  const machine = createMachineGroup({ file, ...own, updater: update, request, hostName: 'pc', log: (line) => world.logs.push(line), now: () => world.clock,
    server: () => ({ hasOpenPhoneRequests: () => world.open }),
    timers: { setTimeout: (run, ms) => { const item = { run, ms }; world.timers.push(item); return item; },
      clearTimeout: (item) => { const at = world.timers.indexOf(item); if (at >= 0) world.timers.splice(at, 1); } },
    gateway: () => ({ credentials: async () => ({ key: '', cert: '', fingerprint: 'a'.repeat(64) }), identity: async () => id('a'), devices: async () => [],
      status: async () => ({ running: true, listening: [{ kind: 'lan', address: '192.168.1.10' }], port: 4630 }) }) });
  t.after(() => machine.stop());
  await machine.start();
  await settle();
  const state = (letter) => machine.peerStates().find((item) => item.member.machineId === id(letter));
  return { ...world, world, machine, state, view: async (letter) => (await machine.status()).members.find((item) => item.machineId === id(letter)),
    // Runs the hello timers with this delay; the group timers stay.
    hello: async (ms = 60_000) => {
      const due = world.timers.filter((item) => item.ms === ms);
      for (const item of due) { world.timers.splice(world.timers.indexOf(item), 1); item.run(); }
      await settle();
      return due.length;
    } };
}

test('the automatic update takes the newest online member, tries each build one time, and waits for open requests', async (t) => {
  const { machine, world, state, hello } = await group(t, { settings: { schema: 1, autoUpdate: true },
    hellos: { b: { ...newer, canUpdate: true }, c: { ...newer, asbBuild: THIRD, asbBuildAtMs: 3000 } } });
  await hello();
  // No member is online yet.
  assert.deepEqual([world.requests, world.tried], [[], []]);
  state('b').online = true;
  state('c').online = true;
  world.open = true;
  await hello();
  assert.deepEqual([world.requests, world.tried], [[], []]);
  world.open = false;
  await hello();
  assert.deepEqual([world.requests, world.tried], [[['c', '/peer/v1/package', 60_000]], [THIRD]]);
  await hello();
  assert.equal(world.requests.length, 1);
  // Older and equal builds never start an update.
  world.hellos.b = { ...own, asbBuild: NEW, asbBuildAtMs: 500 };
  world.hellos.c = { ...own };
  await hello();
  world.tried.length = 0;
  await hello();
  assert.deepEqual([world.requests.length, world.tried], [1, []]);
  // Off: nothing. The button always tries again.
  world.hellos.b = newer;
  await machine.setSettings({ autoUpdate: false });
  await hello();
  assert.equal(world.requests.length, 1);
  world.tried.push(NEW);
  await machine.update(id('a'));
  assert.deepEqual(world.requests.at(-1), ['b', '/peer/v1/package', 60_000]);
  // A failed download is not a try: the next hello asks again.
  world.tried.length = 0;
  world.answers['/peer/v1/package'] = { status: 500, body: null };
  await machine.setSettings({ autoUpdate: true });
  const before = world.requests.length;
  await hello();
  await hello();
  assert.deepEqual([world.requests.length - before, world.tried], [2, []]);
});

test('each settings write keeps the other key, also after a restart', async (t) => {
  const { machine, file } = await group(t);
  const both = ({ boardSync, autoUpdate }) => [boardSync, autoUpdate];
  assert.deepEqual(both(await machine.status()), [true, false]);
  assert.deepEqual(both(await machine.setSettings({ autoUpdate: true })), [true, true]);
  assert.deepEqual(both(await machine.setSettings({ boardSync: false })), [false, true]);
  assert.deepEqual(await read(groupSettingsPath(file)), { schema: 1, boardSync: false, autoUpdate: true });
  await machine.stop();
  const again = await group(t, { file });
  assert.deepEqual(both(await again.machine.status()), [false, true]);
  assert.deepEqual(both(await again.machine.setSettings({ boardSync: true, autoUpdate: false })), [true, false]);
});

test('an offline member keeps its last known version after a restart, and a removed machine leaves the file', async (t) => {
  const first = await group(t, { hellos: { b: { ...newer, canUpdate: true }, c: own } });
  const file = memberVersionsPath(first.file);
  assert.deepEqual(await read(file), { schema: 1, members: { [id('b')]: newer, [id('c')]: own } });
  const writtenAt = (await stat(file)).mtimeMs;
  await first.hello();
  assert.equal((await stat(file)).mtimeMs, writtenAt);
  await first.machine.stop();
  const second = await group(t, { file: first.file });
  const { online, asbVersion, asbBuild, asbBuildAtMs, canUpdate, update } = await second.view('b');
  assert.deepEqual({ online, asbVersion, asbBuild, asbBuildAtMs, canUpdate, update },
    { online: false, ...newer, canUpdate: false, update: { state: 'idle', error: '' } });
  await second.machine.remove(id('c'));
  await settle();
  assert.deepEqual(Object.keys((await read(file)).members), [id('b')]);
});

test('an update of another member runs until its hello shows a new build, a failure, or 10 minutes', async (t) => {
  const old = { ...own, asbBuild: THIRD, asbBuildAtMs: 500, canUpdate: true, update: { state: 'failed', error: 'The installation failed.' } };
  const { machine, world, state, view, hello } = await group(t, { hellos: { b: old } });
  const update = () => machine.update(id('b'));
  await assert.rejects(update(), { statusCode: 409, message: 'homeLP is offline.' });
  state('b').online = true;
  assert.deepEqual([(await view('b')).canUpdate, (await view('b')).update], [true, old.update]);
  assert.deepEqual((await update()).members[1].update, { state: 'running', error: '' });
  assert.deepEqual(world.requests, [['b', '/peer/v1/update', 75_000]]);
  await assert.rejects(update(), { message: 'An update runs already.' });
  // The hello comes each 5 s now, and the member can be offline in the middle.
  world.hellos.b = { ...old, update: { state: 'running', error: '' } };
  assert.equal(await hello(5_000), 1);
  state('b').online = false;
  world.hellos.b = null;
  assert.equal(await hello(5_000), 1);
  assert.deepEqual([(await view('b')).update.state, (await view('b')).canUpdate], ['running', false]);
  world.hellos.b = { ...own, canUpdate: true, update: { state: 'idle', error: '' } };
  assert.equal(await hello(5_000), 1);
  assert.deepEqual([(await view('b')).update.state, (await view('b')).asbBuild], ['idle', OLD]);
  assert.equal(await hello(5_000), 0);

  state('b').online = true;
  await assert.rejects(update(), { message: 'homeLP has this version or a newer one.' });
  world.hellos.b = { ...old, update: undefined };
  await hello();
  await update();
  world.hellos.b = old;
  await hello(5_000);
  assert.deepEqual((await view('b')).update, old.update);
  await update();
  world.hellos.b = null;
  world.clock += 600_000;
  assert.deepEqual((await view('b')).update, { state: 'failed', error: 'The update did not finish.' });
  world.answers['/peer/v1/update'] = { status: 409, body: { error: 'ASB cannot get the new version from debian.' } };
  await assert.rejects(update(), { statusCode: 409, message: 'ASB cannot get the new version from debian.' });
  await assert.rejects(machine.update(id('d')), { statusCode: 409, message: 'No machine with this ID is in the group.' });
});

test('the own update refuses without a newer member, and hello carries canUpdate and the update state', async (t) => {
  const { machine, world, state } = await group(t, { hellos: { b: own } });
  state('b').online = true;
  await assert.rejects(machine.update(id('a')), { statusCode: 409, message: 'This machine has the newest version.' });
  const hello = await machine.peer.hello();
  assert.deepEqual([hello.canUpdate, hello.update], [true, { state: 'idle', error: '' }]);
  assert.deepEqual(await machine.peer.update('b'.repeat(64)), { status: 200, body: { started: true } });
  assert.deepEqual(world.requests, [['b', '/peer/v1/package', 60_000]]);
  world.answers['/peer/v1/package'] = { status: 500, body: null };
  assert.deepEqual(await machine.peer.update('b'.repeat(64)), { status: 409, body: { error: 'ASB cannot get the new version from homeLP.' } });
  const source = await group(t, { fake: { refusal: 'This ASB runs from a source folder.' } });
  assert.equal((await source.machine.status()).self.canUpdate, false);
  await assert.rejects(source.machine.update(id('a')), { message: 'This ASB runs from a source folder.' });
});

// Runs the updater with fake programs. `fail` names the commands that fail, and `engineBuild` is the build that the engine answers.
async function updaterRun(t, plan, { platform, boards = [], fail = () => false, engineBuild = NEW, mainPid = 77, processes, npm = true } = {}) {
  const directory = path.join(await temp(t), 'update');
  const folder = path.join(directory, NEW);
  const source = path.join(folder, 'package');
  await mkdir(source, { recursive: true });
  const procRoot = path.join(directory, 'proc');
  await mkdir(procRoot);
  for (const [pid, command] of [[5, 'python3\0/other/scripts/asb-board.py\0-\0'], ...boards]) {
    await mkdir(path.join(procRoot, String(pid)));
    await writeFile(path.join(procRoot, String(pid), 'cmdline'), command);
  }
  const calls = [];
  const kill = [];
  const spawned = [];
  let clock = 0;
  const done = await runUpdate({ directory, build: NEW, from: OLD, pid: 77, ...plan }, { platform, env: { PATH: '' }, node: plan.node, source, procRoot, log: () => {},
    exists: async (file) => npm && file === 'C:\\node\\node_modules\\npm\\bin\\npm-cli.js',
    now: () => clock, sleep: async (ms) => { clock += ms; },
    kill: (pid, signal) => { kill.push([pid, signal]); return rm(path.join(procRoot, String(pid)), { recursive: true }); },
    execFile: async (file, args, options) => {
      if (args.includes(PROCESS_SCRIPT)) { assert.equal(options.env.ASB_UPDATE_ROOT, plan.root); return { stdout: processes(calls), stderr: '' }; }
      const line = [path.basename(path.win32.basename(file)), ...args.map((arg) => arg.replaceAll(directory, '<update>').replaceAll('\\', '/'))].join(' ');
      calls.push(line);
      assert.equal(options.windowsHide, true);
      if (options.env.XDG_DATA_HOME) calls.push(`data ${options.env.XDG_DATA_HOME}`);
      if (fail(line)) throw new Error('/raw/path failed');
      if (line.includes(' pack ')) await writeFile(path.join(folder, 'agent-switch-board-1.26.0.tgz'), '');
      return { stdout: line.includes('MainPID') ? `${mainPid}\n` : '', stderr: '' };
    },
    spawn: (file, args, options) => {
      spawned.push([file, args, options]);
      const child = Object.assign(new EventEmitter(), { unref() {} });
      setImmediate(() => { child.emit('spawn'); child.emit('exit', 0); });
      return child;
    },
    find: async (_env, system) => { assert.equal(system, platform); return { pid: 88, port: 1 }; },
    request: async (_runtime, route) => { assert.equal(route, '/api/group'); return { body: { self: { asbBuild: engineBuild } } }; } });
  // The package folder is gone after the update.
  await assert.rejects(stat(folder), { code: 'ENOENT' });
  const { state, build, from, error } = await read(path.join(directory, 'state.json'));
  assert.deepEqual([done, build, from], [state === 'done', NEW, OLD]);
  return { calls, kill, spawned, state, error };
}
const LINUX = { kind: 'user', root: '/home/a/.local/share/asb/releases/1.26.0', launcher: '/home/a/.local/bin/asb', node: '/node/bin/node' };
const INSTALL = ['node <update>/' + NEW + '/package/scripts/asb-package.mjs install', 'data /home/a/.local/share'];
const linuxBoard = [[9, `/usr/bin/python3\0${LINUX.root}/scripts/asb-board.py\0-\0`], [10, `/usr/bin/python3\0${LINUX.root}/scripts/asb-tray.py\0`]];

test('the Linux updater installs, restarts the user service, and opens only the board of this install again', async (t) => {
  const result = await updaterRun(t, LINUX, { platform: 'linux', boards: linuxBoard });
  assert.deepEqual(result.calls, [...INSTALL, 'systemctl --user show -p MainPID --value asb.service', 'systemctl --user restart asb.service']);
  assert.deepEqual(result.kill, [[9, 'SIGTERM']]);
  assert.deepEqual(result.spawned.map(([file, args, options]) => [file, args, options.detached, options.stdio]), [[LINUX.launcher, [], true, 'ignore']]);
  assert.deepEqual([result.state, result.error], ['done', '']);
});

test('the Linux updater without the user service stops and starts the engine, and opens no board that was closed', async (t) => {
  const result = await updaterRun(t, LINUX, { platform: 'linux', mainPid: 0 });
  assert.deepEqual(result.calls, [...INSTALL, 'systemctl --user show -p MainPID --value asb.service', 'asb engine stop', 'asb engine start']);
  assert.deepEqual([result.kill, result.spawned, result.state], [[], [], 'done']);
});

test('a failed Linux install keeps the engine running and the board open', async (t) => {
  const failed = await updaterRun(t, LINUX, { platform: 'linux', boards: linuxBoard, fail: (line) => line.includes('asb-package.mjs') });
  assert.deepEqual(failed.calls, [...INSTALL, 'asb engine start']);
  assert.deepEqual([failed.kill, failed.spawned, failed.state, failed.error], [[], [], 'failed', 'The installation failed.']);
  const old = await updaterRun(t, LINUX, { platform: 'linux', engineBuild: OLD });
  assert.deepEqual([old.calls.at(-1), old.state, old.error], ['asb engine start', 'failed', 'The new ASB engine did not start.']);
});

const WINDOWS = { kind: 'npm', root: 'C:\\Users\\a\\AppData\\Roaming\\npm\\node_modules\\agent-switch-board', launcher: '', node: 'C:\\node\\node.exe' };
const engineLines = `11 powershell.exe -File "${WINDOWS.root}\\scripts\\asb-tray.ps1" "C:\\node\\node.exe"\r\n12 node.exe "${WINDOWS.root}\\scripts\\asb.mjs" engine run\r\n`
  + `13 bun.exe ${WINDOWS.root}\\bridge\\dist\\relay.js\r\n`;
const openLine = `14 powershell.exe -File "${WINDOWS.root}\\scripts\\asb-tray.ps1" "C:\\node\\node.exe" -Open\r\n`;
const boardLine = `21 python.exe ${WINDOWS.root}\\scripts\\asb-board.py -\r\n`;
const asb = 'node.exe C:/Users/a/AppData/Roaming/npm/node_modules/agent-switch-board/scripts/asb.mjs engine';

const NPM = 'C:/node/node_modules/npm/bin/npm-cli.js';

test('the Windows updater packs, stops the engine, waits for its processes, installs, and opens the board again', async (t) => {
  let waits = 0;
  const result = await updaterRun(t, WINDOWS, { platform: 'win32', processes: (calls) => {
    const stopped = calls.includes(`${asb} stop`);
    const running = !stopped || (!calls.some((line) => line.includes(' install -g ')) && waits++ < 2);
    return (running ? engineLines : '') + openLine + (calls.includes('taskkill /F /PID 21') ? '' : boardLine);
  } });
  assert.deepEqual(result.calls, [`node.exe ${NPM} pack <update>/${NEW}/package --pack-destination <update>/${NEW}`, `${asb} stop`,
    `node.exe ${NPM} install -g --prefix C:/Users/a/AppData/Roaming/npm --offline --no-audit --no-fund <update>/${NEW}/agent-switch-board-1.26.0.tgz`,
    `${asb} install`, 'taskkill /PID 21', 'taskkill /F /PID 21']);
  assert.equal(waits, 3);
  assert.equal(result.spawned.length, 1);
  assert.equal(result.spawned[0][0], 'powershell.exe');
  assert.equal(`powershell.exe ${result.spawned[0][2].env.ASB_TRAY_ARGS}`, `${trayCommand(WINDOWS.root, WINDOWS.node)} -Open`);
  assert.deepEqual([result.kill, result.state], [[], 'done']);
});

test('a failed Windows update starts the old engine again, and does not install while an old process runs', async (t) => {
  const failed = await updaterRun(t, WINDOWS, { platform: 'win32', processes: (calls) => calls.includes(`${asb} stop`) ? '' : engineLines + boardLine,
    fail: (line) => line.includes(' install -g ') });
  assert.equal(failed.calls.at(-1), `${asb} start`);
  assert.deepEqual([failed.state, failed.error, failed.spawned.length], ['failed', 'The installation failed.', 1]);
  const stuck = await updaterRun(t, WINDOWS, { platform: 'win32', processes: () => engineLines });
  assert.deepEqual(stuck.calls.slice(1), [`${asb} stop`, `${asb} start`]);
  assert.deepEqual([stuck.state, stuck.error], ['failed', 'The old ASB engine did not stop.']);
  const noNpm = await updaterRun(t, WINDOWS, { platform: 'win32', processes: () => engineLines, npm: false });
  assert.deepEqual([noNpm.calls, noNpm.error], [[`${asb} start`], 'ASB did not find npm.']);
});
