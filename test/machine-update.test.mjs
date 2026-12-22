// The machine update: the compare rule, the package, the state, the automatic update, and the steps of the detached updater.
// No test starts a real launcher, systemctl, npm, PowerShell, or engine: execFile, spawn, kill, and find are fakes.
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { readFileSync, rmSync } from 'node:fs';
import { copyFile, cp, mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { install, RUNTIME_FILES } from '../scripts/asb-package.mjs';
import { NOT_BACK, PROCESS_SCRIPT, runUpdate, WENT_BACK } from '../scripts/asb-update.mjs';
import { trayCommand } from '../scripts/asb-engine.mjs';
import { createMachineGroup, groupSettingsPath, memberVersionsPath, saveGroup } from '../src/machine-group.mjs';
import { createMachineUpdate, installKind, newerAsb, PACKAGE_PATH, readPackage, writePackage, writeUpdateState } from '../src/machine-update.mjs';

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

test('the package request names the system of this machine', () => {
  assert.match(PACKAGE_PATH, /^\/peer\/v1\/package\?system=(linux-[a-z0-9]+(-musl)?|win32-[a-z0-9]+|darwin-[a-z0-9]+)$/);
  assert.ok(PACKAGE_PATH.includes(`=${process.platform}-${process.arch}`));
  // The C library of the running Node.js, from another source than the code.
  if (process.platform === 'linux') assert.equal(PACKAGE_PATH.endsWith('-musl'), !readFileSync(process.execPath, 'latin1').includes('GLIBC_2.'));
});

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
  const world = { file, hellos, requests: [], pulled: [], tried: [], open: false, wake: false, clock: 1_000_000, timers: [], logs: [], answers: {} };
  const update = { refusal: '', state: async () => ({ state: 'idle', error: '' }), package: async () => ({ status: 200, body: {} }),
    tried: async (build) => world.tried.includes(build), markTried: async (build) => { world.tried.push(build); },
    start: async (fetchPackage) => { world.pulled.push(await fetchPackage()); }, ...fake };
  const request = async ({ member: { machineId }, path: route, ...options }) => {
    if (route.startsWith('/peer/v1/hello') && hellos[machineId[0]]) return { status: 200, body: { machineId, ...hellos[machineId[0]] } };
    if ([PACKAGE_PATH, '/peer/v1/update'].includes(route)) {
      world.requests.push([machineId[0], route, options.timeoutMs]);
      return world.answers[machineId[0]] ?? world.answers[route] ?? { status: 200, body: { started: true, from: machineId[0] } };
    }
    // The tests set `online` themselves, so the sessions poll never ends.
    if (route === '/peer/v1/sessions') return new Promise(() => {});
    return { status: 503, body: null };
  };
  const machine = createMachineGroup({ file, ...own, updater: update, request, hostName: 'pc', log: (line) => world.logs.push(line), now: () => world.clock,
    server: () => ({ hasOpenPhoneRequests: () => world.open, hasRunningWake: () => world.wake }),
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

test('a member that refuses the package passes the request to another online member with the same build', async (t) => {
  const { machine, world, state } = await group(t, { hellos: { b: newer, c: newer } });
  for (const letter of ['b', 'c']) state(letter).online = true;
  world.answers.b = { status: 409, body: { error: 'No files for this system.' } };
  await machine.update(id('a'));
  assert.deepEqual(world.requests.map(([letter]) => letter), ['b', 'c']);
  assert.equal(world.pulled.at(-1).from, 'c');
  // All refuse: the text of the last one. Another failure does not go on.
  world.answers.c = { status: 409, body: { error: 'None here.' } };
  await assert.rejects(machine.update(id('a')), /None here\./);
  world.answers.b = { status: 500, body: null };
  world.requests.length = 0;
  await assert.rejects(machine.update(id('a')), /cannot get the new version from/);
  assert.equal(world.requests.length, 1);
  // A member with another build is not asked.
  world.answers.b = { status: 409, body: { error: 'No files for this system.' } };
  Object.assign(state('c').member, { asbBuild: THIRD, asbBuildAtMs: 1500 });
  world.requests.length = 0;
  await assert.rejects(machine.update(id('a')), /No files for this system\./);
  assert.equal(world.requests.length, 1);
});

test('the automatic update takes the newest online member, tries each build one time, and waits for open requests and a hidden wake process', async (t) => {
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
  world.wake = true;
  await hello();
  assert.deepEqual([world.requests, world.tried], [[], []]);
  world.wake = false;
  await hello();
  assert.deepEqual([world.requests, world.tried], [[['c', PACKAGE_PATH, 60_000]], [THIRD]]);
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
  assert.deepEqual(world.requests.at(-1), ['b', PACKAGE_PATH, 60_000]);
  // A failed download is not a try: the next hello asks again.
  world.tried.length = 0;
  world.answers[PACKAGE_PATH] = { status: 500, body: null };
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
  assert.deepEqual(world.requests, [['b', PACKAGE_PATH, 60_000]]);
  world.answers[PACKAGE_PATH] = { status: 500, body: null };
  assert.deepEqual(await machine.peer.update('b'.repeat(64)), { status: 409, body: { error: 'ASB cannot get the new version from homeLP.' } });
  const source = await group(t, { fake: { refusal: 'This ASB runs from a source folder.' } });
  assert.equal((await source.machine.status()).self.canUpdate, false);
  await assert.rejects(source.machine.update(id('a')), { message: 'This ASB runs from a source folder.' });
});

const stamp = (build) => `${build} 2\n`;

// Runs the updater with fake programs on real folders: an install writes the build stamp of its source to the install folder, and the
// engine answers with that build unless `starts` refuses it. `fail` names the commands that fail before their work, and `failAfter` after it.
// `<root>` is the install folder and `<home>` its parent folder of this test.
async function updaterRun(t, { kind, node }, { platform, boards = [], fail = () => false, failAfter = () => false, starts = () => true, mainPid = 77,
  processes, npm = true } = {}) {
  const home = await temp(t);
  const root = path.join(home, ...(kind === 'user' ? ['share', 'asb', 'releases', '1.26.0'] : ['npm', 'node_modules', 'agent-switch-board']));
  const launcher = kind === 'user' ? path.join(home, 'bin', 'asb') : '';
  const directory = path.join(home, 'update');
  const folder = path.join(directory, NEW);
  const source = path.join(folder, 'package');
  const procRoot = path.join(home, 'proc');
  const installed = path.join(root, 'src', 'build.txt');
  for (const item of [source, procRoot, path.dirname(installed), path.join(home, 'bin')]) await mkdir(item, { recursive: true });
  await writeFile(installed, stamp(OLD));
  if (launcher) await writeFile(launcher, 'launcher');
  const real = (value) => value.replaceAll('<root>', root).replaceAll('<home>', home);
  const plain = (value) => [[root, '<root>'], [directory, '<update>'], [home, '<home>']]
    .reduce((result, [from, to]) => result.replaceAll(from.replaceAll('\\', '/'), to), value.replaceAll('\\', '/'));
  for (const [pid, command] of [[5, 'python3\0/other/scripts/asb-board.py\0-\0'], ...boards]) {
    await mkdir(path.join(procRoot, String(pid)));
    await writeFile(path.join(procRoot, String(pid), 'cmdline'), real(command));
  }
  const settings = { ...own, root, directory, platform, env: { ASB_INSTALLED_LAUNCHER: launcher }, now: () => 0 };
  await createMachineUpdate(settings).markTried(NEW);
  const calls = [];
  const kill = [];
  const spawned = [];
  let clock = 0;
  const build = async () => (await readFile(installed, 'utf8')).split(' ')[0];
  const done = await runUpdate({ kind, root, launcher, directory, build: NEW, from: OLD, pid: 77 }, { platform, env: { PATH: '' }, node, source, procRoot, log: () => {},
    exists: async (file) => npm && file === 'C:\\node\\node_modules\\npm\\bin\\npm-cli.js',
    now: () => clock, sleep: async (ms) => { clock += ms; },
    kill: (pid, signal) => { kill.push([pid, signal]); rmSync(path.join(procRoot, String(pid)), { recursive: true }); },
    execFile: async (file, args, options) => {
      if (args.includes(PROCESS_SCRIPT)) { assert.equal(options.env.ASB_UPDATE_ROOT, root); return { stdout: processes(calls), stderr: '' }; }
      const line = plain([path.basename(path.win32.basename(file)), ...args].join(' '));
      calls.push(line);
      assert.equal(options.windowsHide, true);
      if (options.env.XDG_DATA_HOME) calls.push(plain(`data ${options.env.XDG_DATA_HOME}`));
      if (fail(line)) throw new Error('/raw/path failed');
      if (line.includes(' pack ')) {
        // The copy of the old ASB is there before the install.
        if (args[2] !== source) assert.equal(await readFile(path.join(args[2], 'src', 'build.txt'), 'utf8'), stamp(OLD));
        await writeFile(path.join(args.at(-1), 'agent-switch-board-1.26.0.tgz'), '');
      }
      if (line.includes('asb-package.mjs install') || line.includes(' install -g ')) await writeFile(installed, stamp(/\/(old|previous)\//.test(line) ? OLD : NEW));
      if (failAfter(line)) throw new Error('/raw/path failed');
      return { stdout: line.includes('MainPID') ? `${mainPid}\n` : '', stderr: '' };
    },
    spawn: (file, args, options) => {
      spawned.push([plain(file), args, options]);
      const child = Object.assign(new EventEmitter(), { unref() {} });
      setImmediate(() => { child.emit('spawn'); child.emit('exit', 0); });
      return child;
    },
    find: async (_env, system) => { assert.equal(system, platform); return starts(await build()) ? { pid: 88, port: 1 } : null; },
    request: async (_runtime, route) => { assert.equal(route, '/api/group'); return { body: { self: { asbBuild: await build() } } }; } });
  // The new package and the copy of the old ASB are gone after the update.
  await assert.rejects(stat(folder), { code: 'ENOENT' });
  const { state, build: to, from, error } = await read(path.join(directory, 'state.json'));
  assert.deepEqual([done, to, from], [state === 'done', NEW, OLD]);
  // The old engine shows the failure, and its automatic update does not take this build again.
  assert.deepEqual(await createMachineUpdate(settings).state(), done ? { state: 'idle', error: '' } : { state: 'failed', error });
  assert.equal(await createMachineUpdate(settings).tried(NEW), true);
  return { calls, kill, spawned, state, error, installed: await build(), root };
}
const LINUX = { kind: 'user', node: '/node/bin/node' };
// The Linux updater works with POSIX paths, and the temporary folder of a Windows runner has none.
const LINUX_PATHS = { skip: process.platform === 'win32' };
const SHOW = 'systemctl --user show -p MainPID --value asb.service';
const DATA = 'data <home>/share';
const INSTALL = [`node <update>/${NEW}/package/scripts/asb-package.mjs install`, DATA];
const INSTALL_OLD = [`node <update>/${NEW}/previous/scripts/asb-package.mjs install`, DATA];
const linuxBoard = [[9, '/usr/bin/python3\0<root>/scripts/asb-board.py\0-\0'], [10, '/usr/bin/python3\0<root>/scripts/asb-tray.py\0']];

test('the Linux updater installs, restarts the user service, and opens only the board of this install again', LINUX_PATHS, async (t) => {
  const result = await updaterRun(t, LINUX, { platform: 'linux', boards: linuxBoard });
  assert.deepEqual(result.calls, [SHOW, ...INSTALL, 'systemctl --user restart asb.service']);
  assert.deepEqual(result.kill, [[9, 'SIGTERM']]);
  assert.deepEqual(result.spawned.map(([file, args, options]) => [file, args, options.detached, options.stdio]), [['<home>/bin/asb', [], true, 'ignore']]);
  assert.deepEqual([result.state, result.error, result.installed], ['done', '', NEW]);
});

test('the Linux updater without the user service stops and starts the engine, and opens no board that was closed', LINUX_PATHS, async (t) => {
  const result = await updaterRun(t, LINUX, { platform: 'linux', mainPid: 0 });
  assert.deepEqual(result.calls, [SHOW, ...INSTALL, 'asb engine stop', 'asb engine start']);
  assert.deepEqual([result.kill, result.spawned, result.state], [[], [], 'done']);
});

test('an install that fails before it replaces a file keeps the engine running and the board open', LINUX_PATHS, async (t) => {
  const failed = await updaterRun(t, LINUX, { platform: 'linux', boards: linuxBoard, fail: (line) => line.includes('asb-package.mjs') });
  assert.deepEqual(failed.calls, [SHOW, ...INSTALL, 'asb engine start']);
  assert.deepEqual([failed.kill, failed.spawned, failed.state, failed.error], [[], [], 'failed', 'The installation failed.']);
});

test('the Linux updater installs the old ASB again when the new engine does not start or the install fails late', LINUX_PATHS, async (t) => {
  const service = await updaterRun(t, LINUX, { platform: 'linux', starts: (build) => build === OLD,
    boards: [[31, 'node\0<home>/share/asb/releases/1.27.0/scripts/asb.mjs\0service\0run\0'], [32, 'node\0/other/scripts/asb.mjs\0service\0run\0'],
      [33, 'node\0<root>/scripts/asb.mjs\0connector\0run\0']] });
  // The crash loop of the new engine used up the start limit of the unit.
  assert.deepEqual(service.calls, [SHOW, ...INSTALL, 'systemctl --user restart asb.service', 'systemctl --user stop asb.service',
    'systemctl --user reset-failed asb.service', ...INSTALL_OLD, 'systemctl --user restart asb.service', 'asb engine start']);
  // Only the new engine that hangs in the folder of its own version.
  assert.deepEqual(service.kill, [[31, 'SIGKILL']]);
  assert.deepEqual([service.state, service.error, service.installed], ['failed', WENT_BACK, OLD]);
  const detached = await updaterRun(t, LINUX, { platform: 'linux', mainPid: 0, starts: (build) => build === OLD,
    fail: (line) => line === 'asb engine stop' });
  // The broken `asb engine stop` does not block the way back.
  assert.deepEqual(detached.calls, [SHOW, ...INSTALL, 'asb engine stop', 'asb engine stop', ...INSTALL_OLD, 'asb engine stop', 'asb engine start']);
  assert.deepEqual([detached.error, detached.installed], [WENT_BACK, OLD]);
  const late = await updaterRun(t, LINUX, { platform: 'linux', failAfter: (line) => line.includes('/package/scripts/asb-package.mjs') });
  assert.deepEqual([late.error, late.installed], [WENT_BACK, OLD]);
});

test('an update that cannot go back says so', async (t) => {
  const install = await updaterRun(t, LINUX, { platform: 'linux', starts: () => false, fail: (line) => line.includes('/previous/scripts/') });
  assert.deepEqual([install.state, install.error, install.calls.at(-1)], ['failed', NOT_BACK, 'asb engine start']);
  const start = await updaterRun(t, LINUX, { platform: 'linux', starts: () => false });
  assert.deepEqual([start.error, start.installed], [NOT_BACK, OLD]);
});

test('the real installer installs the old copy over the same version and over a higher version', { skip: process.platform !== 'linux' }, async (t) => {
  const home = await temp(t);
  const options = { dataDir: path.join(home, 'share'), binDir: path.join(home, 'bin'), env: { ...process.env, PATH: '/nonexistent' },
    check: async () => ({ boardOk: true, gnomeShell: 48 }) };
  const version = (await read(path.join(ROOT, 'package.json'))).version;
  const release = async (name, number, build) => {
    const folder = path.join(home, name);
    for (const file of RUNTIME_FILES) {
      await mkdir(path.dirname(path.join(folder, file)), { recursive: true });
      await copyFile(path.join(ROOT, file), path.join(folder, file));
    }
    await writeFile(path.join(folder, 'package.json'), JSON.stringify({ ...await read(path.join(ROOT, 'package.json')), version: number }));
    await writeFile(path.join(folder, 'src/build.txt'), stamp(build));
    // The installer also writes these two outside the release folder.
    for (const file of ['assets/icons/local.asb.AgentSwitchBoard.svg', 'gnome-shell/extension.js']) await writeFile(path.join(folder, file), build);
    return folder;
  };
  const root = path.join(options.dataDir, 'asb', 'releases', version);
  const launcher = path.join(options.binDir, 'asb');
  const extension = path.join(options.dataDir, 'gnome-shell/extensions/asb@jamir-boop.github.io/extension.js');
  await install({ ...options, sourceRoot: await release('old', version, OLD) });
  const before = await readFile(launcher, 'utf8');
  const previous = path.join(home, 'previous');
  await cp(root, previous, { recursive: true });
  for (const [name, number, build] of [['same', version, NEW], ['higher', '99.0.0', THIRD]]) {
    await install({ ...options, sourceRoot: await release(name, number, build) });
    assert.equal(await readFile(extension, 'utf8'), build);
    assert.equal(await readFile(launcher, 'utf8') === before, name === 'same');
    await install({ ...options, sourceRoot: previous });
    assert.deepEqual([await readFile(launcher, 'utf8'), await readFile(extension, 'utf8')], [before, OLD]);
    for (const file of RUNTIME_FILES) assert.ok((await readFile(path.join(root, file))).equals(await readFile(path.join(previous, file))), file);
  }
  // An edited release folder stops the install before it replaces a file.
  await writeFile(path.join(root, 'README.md'), 'edited');
  await assert.rejects(install({ ...options, sourceRoot: path.join(home, 'same') }), /edited release file: README\.md/);
  assert.equal(await readFile(path.join(root, 'src/build.txt'), 'utf8'), stamp(OLD));
});

const WINDOWS = { kind: 'npm', node: 'C:\\node\\node.exe' };
const TRAY = 'powershell.exe -File "<root>\\scripts\\asb-tray.ps1" "C:\\node\\node.exe"';
const engineLines = `11 ${TRAY}\r\n12 node.exe "<root>\\scripts\\asb.mjs" engine run\r\n13 bun.exe <root>\\bridge\\dist\\relay.js\r\n`;
const helperLines = `14 ${TRAY} -Open\r\n15 node.exe "<root>\\scripts\\asb.mjs"\r\n`;
const boardLine = '21 python.exe <root>\\scripts\\asb-board.py -\r\n';
const asb = 'node.exe <root>/scripts/asb.mjs engine';
const NPM = 'node.exe C:/node/node_modules/npm/bin/npm-cli.js';
const pack = (from, to) => `${NPM} pack <update>/${NEW}/${from} --pack-destination <update>/${NEW}/${to}`;
const npmInstall = (from) => `${NPM} install -g --prefix <home>/npm --offline --no-audit --no-fund <update>/${NEW}/${from}/agent-switch-board-1.26.0.tgz`;
// The processes until a command ends them.
const until = (calls, lines, ...ends) => ends.some((line) => calls.includes(line)) ? '' : lines;

test('the Windows updater stops the engine, closes the board before the install, and opens it again', async (t) => {
  let waits = 0;
  const result = await updaterRun(t, WINDOWS, { platform: 'win32', processes: (calls) => (calls.includes(`${asb} stop`) && waits++ >= 2 ? '' : engineLines)
    + until(calls, helperLines, 'taskkill /F /PID 15') + until(calls, boardLine, 'taskkill /F /PID 21') });
  assert.deepEqual(result.calls, [pack('package', 'new'), `${asb} stop`, 'taskkill /PID 21', 'taskkill /F /PID 21', 'taskkill /F /PID 14', 'taskkill /F /PID 15',
    npmInstall('new'), `${asb} install`]);
  assert.equal(result.spawned.length, 1);
  assert.equal(result.spawned[0][0], 'powershell.exe');
  assert.equal(`powershell.exe ${result.spawned[0][2].env.ASB_TRAY_ARGS}`, `${trayCommand(result.root, WINDOWS.node)} -Open`);
  assert.deepEqual([result.kill, result.state], [[], 'done']);
});

test('the Windows updater installs the old ASB again when the new engine does not start, and opens the board', async (t) => {
  // The new engine hangs: its stop command ends nothing, and the tray starts it again.
  const result = await updaterRun(t, WINDOWS, { platform: 'win32', starts: (build) => build === OLD,
    processes: (calls) => (calls.includes(npmInstall('new')) ? until(calls, engineLines, 'taskkill /F /PID 13') : until(calls, engineLines, `${asb} stop`))
      + until(calls, boardLine, 'taskkill /PID 21'), fail: (line) => line === `${asb} install` });
  assert.deepEqual(result.calls, [pack('package', 'new'), `${asb} stop`, 'taskkill /PID 21', npmInstall('new'), `${asb} install`,
    pack('previous', 'old'), `${asb} stop`, 'taskkill /F /PID 11', 'taskkill /F /PID 12', 'taskkill /F /PID 13', npmInstall('old'), `${asb} install`, `${asb} start`]);
  assert.deepEqual([result.state, result.error, result.installed, result.spawned.length], ['failed', WENT_BACK, OLD, 1]);
  const stays = await updaterRun(t, WINDOWS, { platform: 'win32', starts: () => false, processes: (calls) => until(calls, engineLines, `${asb} stop`),
    fail: (line) => line === npmInstall('old') });
  assert.deepEqual([stays.state, stays.error, stays.calls.at(-1)], ['failed', NOT_BACK, `${asb} start`]);
  // npm fails when a part of the folder is new already.
  const late = await updaterRun(t, WINDOWS, { platform: 'win32', processes: (calls) => until(calls, engineLines, `${asb} stop`), failAfter: (line) => line === npmInstall('new') });
  assert.deepEqual([late.error, late.installed], [WENT_BACK, OLD]);
});

test('a Windows update that replaces nothing starts the old engine again and opens the board', async (t) => {
  const failed = await updaterRun(t, WINDOWS, { platform: 'win32', processes: (calls) => until(calls, engineLines, `${asb} stop`) + until(calls, boardLine, 'taskkill /PID 21'),
    fail: (line) => line === npmInstall('new') });
  assert.deepEqual(failed.calls.slice(-3), ['taskkill /PID 21', npmInstall('new'), `${asb} start`]);
  assert.deepEqual([failed.state, failed.error, failed.spawned.length], ['failed', 'The installation failed.', 1]);
  const stuck = await updaterRun(t, WINDOWS, { platform: 'win32', processes: () => engineLines });
  assert.deepEqual(stuck.calls.slice(1), [`${asb} stop`, `${asb} start`]);
  assert.deepEqual([stuck.state, stuck.error], ['failed', 'The old ASB engine did not stop.']);
  const noNpm = await updaterRun(t, WINDOWS, { platform: 'win32', processes: () => engineLines, npm: false });
  assert.deepEqual([noNpm.calls, noNpm.error], [[`${asb} start`], 'ASB did not find npm.']);
});
