import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { EventEmitter, once } from 'node:events';
import { chmod, mkdir, mkdtemp, readFile, readdir, rm, stat, symlink, writeFile } from 'node:fs/promises';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { setImmediate as turn } from 'node:timers/promises';
import { autostartEntry, autostartMode, findRunningService, main as serviceMain, parseEngineEnvironment, readServiceRuntime,
  serviceUnit, sessionRestartReason, sessionUnitMarker, sessionUnitPath } from '../scripts/asb-service.mjs';
import { followEngine } from '../scripts/asb-desktop.mjs';
import { requestInstance } from '../scripts/asb-instance.mjs';
import { engineLogPath, readAsbBuild, shouldStartTray, startEngine, stopRunning, trayLauncher } from '../scripts/asb-engine.mjs';
const engineUrl = new URL('../scripts/asb-engine.mjs', import.meta.url).href;
import { createSwitchboardServer } from '../src/switchboard.mjs';
import { RUNTIME_FILES } from '../scripts/asb-package.mjs';
import { main as usage } from '../scripts/asb-usage.mjs';
import { ENGINE_NODE_FLAGS, MALLOC_ENV } from '../src/memory-trim.mjs';
import { groupPath } from '../src/machine-group.mjs';
import { privateIPv4 } from '../src/phone-gateway.mjs';

const serviceScript = fileURLToPath(new URL('../scripts/asb-service.mjs', import.meta.url));
const desktopScript = fileURLToPath(new URL('../scripts/asb-desktop.mjs', import.meta.url));
const engineScript = fileURLToPath(new URL('../scripts/asb-engine.mjs', import.meta.url));
const launcherScript = fileURLToPath(new URL('../scripts/asb', import.meta.url));
// The two systemctl calls of autostartMode.
const DETECT = [['--user', 'show-environment'], ['--user', 'is-active', 'graphical-session.target']];
const ENABLE = [['--user', 'daemon-reload'], ['--user', 'enable', '--now', 'asb.service'], ['--user', 'enable', 'asb-session.service']];
const DISABLE = [['--user', 'disable', '--now', 'asb-session.service'], ['--user', 'daemon-reload'],
  ['--user', 'disable', '--now', 'asb.service'], ['--user', 'daemon-reload']];

async function freePort() {
  const holder = net.createServer();
  await new Promise((resolve) => holder.listen(0, '127.0.0.1', resolve));
  const port = holder.address().port;
  await new Promise((resolve) => holder.close(resolve));
  return port;
}

const probeLine = (values = {}) => JSON.stringify({ python: '3.13.5', gi: '3.50.0', gtk: [4, 18, 6], adw: [1, 7, 6], glib: [2, 84, 4],
  cairo: true, qrcode: true, trayHost: null, ...values });
// A shell script that answers the board probe with ASB_FAKE_PROBE (else a full board), then runs the rest.
const fakePython = (rest = '') => `#!/bin/sh\nif [ "\${1:-}" = -c ]; then\n  if [ -n "\${ASB_FAKE_PROBE:-}" ]; then printf '%s\\n' "$ASB_FAKE_PROBE"; `
  + `else printf '%s\\n' '${probeLine()}'; fi\n  exit 0\nfi\n${rest}`;

async function fixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-service-test-'));
  const children = [];
  t.after(async () => {
    try {
      await Promise.all(children.map(async (child) => {
        if (child.exitCode === null && child.signalCode === null) {
          const kill = setTimeout(() => child.kill('SIGKILL'), 1000);
          child.kill('SIGTERM');
          try { await child.closed; } finally { clearTimeout(kill); }
        }
      }));
    } finally { await rm(home, { recursive: true, force: true }); }
  });
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'),
    XDG_RUNTIME_DIR: path.join(home, 'runtime'), XDG_DATA_HOME: path.join(home, 'data'), XDG_CACHE_HOME: path.join(home, 'cache'),
    CODEX_HOME: path.join(home, 'codex'), CLAUDE_APP_DIR: path.join(home, 'claude'), CLAUDE_CONFIG_DIR: path.join(home, 'claude-code'),
    CLAUDE_CODE_CONFIG_DIR: path.join(home, 'claude-code'), ASB_SYSTEM_INSTALL: '1', ASB_PYTHON: path.join(home, 'bin/fake-python'),
    ASB_NODE: process.execPath, PATH: `${path.join(home, 'bin')}:/usr/bin:/bin`, ASB_SYSTEMCTL_LOG: path.join(home, 'systemctl.jsonl'),
    PORT: String(await freePort()), ASB_TRAY: '0' };
  await mkdir(env.XDG_RUNTIME_DIR, { mode: 0o700 });
  await mkdir(path.join(home, 'bin'));
  // The fake Python answers the board probe (ASB_FAKE_PROBE, else a full board); as the window it exits at once.
  await writeFile(env.ASB_PYTHON, fakePython(), { mode: 0o755 });
  await writeFile(path.join(home, 'bin/systemctl'), `#!${process.execPath}\nconst fs = require('node:fs');\nconst args=process.argv.slice(2);\nfs.appendFileSync(process.env.ASB_SYSTEMCTL_LOG, JSON.stringify(args)+'\\n');\nif (process.env.ASB_SYSTEMCTL_FAIL && args.includes(process.env.ASB_SYSTEMCTL_FAIL)) process.exit(1);\nif (args.includes('is-active')) console.log('active');\nif (args.includes('show')) console.log('1');\n`, { mode: 0o755 });
  const launch = (args, extra = {}, program = process.execPath) => {
    // As scripts/asb.mjs does: Node.js 22 prints the SQLite ExperimentalWarning on stderr.
    const child = spawn(program, program === process.execPath ? ['--disable-warning=ExperimentalWarning', ...args] : args, { env: { ...env, ...extra }, stdio: ['ignore', 'pipe', 'pipe'] });
    children.push(child);
    child.output = '';
    child.errors = '';
    child.stdout.on('data', (chunk) => { child.output += chunk; });
    child.stderr.on('data', (chunk) => { child.errors += chunk; });
    child.closed = once(child, 'close');
    return child;
  };
  const command = async (args, extra) => {
    const child = launch([serviceScript, ...args], extra);
    const [code, signal] = await child.closed;
    return { code, signal, stdout: child.output, stderr: child.errors };
  };
  const start = (args, extra, program) => startListen((a, e) => launch(a, e, program), env, args, extra);
  const systemctlCalls = async () => (await readFile(env.ASB_SYSTEMCTL_LOG, 'utf8').catch((error) => {
    if (error.code !== 'ENOENT') throw error;
    return '';
  })).trim().split('\n').filter(Boolean).map(JSON.parse);
  return { home, env, launch, start, command, systemctlCalls,
    unit: path.join(env.XDG_CONFIG_HOME, 'systemd/user/asb.service'), runtime: path.join(env.XDG_RUNTIME_DIR, 'asb/service.json') };
}

async function ready(child, prefix = 'ASB service:') {
  if (child.output.includes(prefix)) return;
  await new Promise((resolve, reject) => {
    const data = () => { if (child.output.includes(prefix)) { cleanup(); resolve(); } };
    const close = () => { cleanup(); reject(new Error(`Service did not start: ${child.errors}`)); };
    const cleanup = () => { child.stdout.off('data', data); child.off('close', close); };
    child.stdout.on('data', data);
    child.once('close', close);
  });
}

// Another test process can take the port between freePort() and the child's listen; such a child starts again on a new port.
async function startListen(launch, env, args, extra = {}) {
  for (let tries = 1; ; tries += 1) {
    const child = launch(args, extra);
    try { await ready(child); return child; } catch (error) {
      if (tries === 3 || !child.errors.includes('EADDRINUSE')) throw error;
      const old = String('PORT' in extra ? extra.PORT : env.PORT);
      let port = old;
      while (port === old) port = String(await freePort());
      if ('PORT' in extra) extra = { ...extra, PORT: port }; else env.PORT = port;
    }
  }
}

async function writeRuntime(f, value, mode = 0o600) {
  await mkdir(path.dirname(f.runtime), { recursive: true, mode: 0o700 });
  await writeFile(f.runtime, JSON.stringify(value), { mode });
  await chmod(f.runtime, mode);
}

test('the start helper starts a child again on a new port only after EADDRINUSE', async () => {
  const fake = () => Object.assign(new EventEmitter(), { output: '', errors: '', stdout: new EventEmitter() });
  // Each launch records the port it sees: the first child closes with EADDRINUSE, the second becomes ready.
  const run = async (env, extra) => {
    const seen = [];
    const launch = (args, more = {}) => {
      seen.push('PORT' in more ? more.PORT : env.PORT);
      const value = fake();
      setImmediate(() => {
        if (seen.length === 1) { value.errors = 'ASB service: listen EADDRINUSE: address already in use 127.0.0.1:1\n'; value.emit('close', 1, null); }
        else { value.output = 'ASB service: ready\n'; value.stdout.emit('data', 'ready'); }
      });
      return value;
    };
    return { seen, child: await startListen(launch, env, ['run'], extra) };
  };
  const env = { PORT: '1' };
  const { seen, child } = await run(env);
  assert.equal(seen.length, 2);
  assert.notEqual(seen[1], seen[0]);
  assert.equal(env.PORT, seen[1]);
  assert.equal(child.output, 'ASB service: ready\n');
  // extra.PORT wins over env.PORT, and the new port goes where the launch reads it (extra), not into env.
  const env2 = { PORT: '9' };
  const over = await run(env2, { PORT: '5' });
  assert.deepEqual(over.seen.slice(0, 1), ['5']);
  assert.notEqual(over.seen[1], '5');
  assert.equal(env2.PORT, '9');
  assert.equal(over.child.output, 'ASB service: ready\n');
  // Another error at close: one launch, then the error.
  let launches = 0;
  const failing = () => {
    launches += 1;
    const value = fake();
    setImmediate(() => { value.errors = 'ASB service: Cannot start X\n'; value.emit('close', 1, null); });
    return value;
  };
  await assert.rejects(startListen(failing, { PORT: '1' }, ['run']), /Cannot start X/);
  assert.equal(launches, 1);
});

test('service units use validated absolute executables and preserve apps on service stop', async (t) => {
  const f = await fixture(t);
  const linked = path.join(f.home, 'asb-link');
  await symlink(launcherScript, linked);
  const text = await serviceUnit({ launcherExecutable: linked });
  assert.ok(text.includes(`Environment=ASB_NODE=${process.execPath}\n`));
  assert.ok(text.includes(`ExecStart=${linked} service run\n`));
  assert.doesNotMatch(text, /^PartOf=/m);
  for (const line of ['After=graphical-session.target', 'WantedBy=graphical-session.target', 'KillMode=process']) {
    assert.ok(text.includes(`${line}\n`));
  }
  // A lasting start error stops after 5 starts in 60 s; systemd reads the start limit only in [Unit].
  const unitSection = text.slice(text.indexOf('[Unit]\n'), text.indexOf('[Service]\n'));
  for (const line of ['StartLimitIntervalSec=60', 'StartLimitBurst=5']) assert.ok(unitSection.includes(`${line}\n`));
  assert.ok(RUNTIME_FILES.includes('scripts/asb-service.mjs'));
  for (const bad of ['with space', 'with\nnewline', 'quote"', "quote'", 'percent%', 'back\\slash', 'dollar$']) {
    const value = path.join(f.home, bad);
    await writeFile(value, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
    await assert.rejects(serviceUnit({ launcherExecutable: value }), /must be absolute/);
    await assert.rejects(serviceUnit({ nodeExecutable: value }), /must be absolute/);
  }
  await assert.rejects(serviceUnit({ nodeExecutable: f.home }), /executable file/);
});

test('the service unit names its launcher in a start condition, so a unit left after an uninstall is skipped', async (t) => {
  const f = await fixture(t);
  const custom = path.join(f.home, 'custom-asb');
  await writeFile(custom, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  const unitSection = (text) => text.slice(text.indexOf('[Unit]\n'), text.indexOf('[Service]\n'));
  for (const [launcherExecutable, launcher] of [['', launcherScript], [custom, custom]]) {
    const text = await serviceUnit({ launcherExecutable });
    assert.ok(unitSection(text).includes(`After=graphical-session.target\nConditionFileIsExecutable=${launcher}\nStartLimitIntervalSec=60\n`));
    assert.ok(text.includes(`ExecStart=${launcher} service run\n`));
  }
  // The written unit has the same lines, with the launcher of ASB_INSTALLED_LAUNCHER.
  const installed = await f.command(['install'], { ASB_INSTALLED_LAUNCHER: custom });
  assert.equal(installed.code, 0, installed.stderr);
  const written = await readFile(f.unit, 'utf8');
  assert.ok(unitSection(written).includes(`ConditionFileIsExecutable=${custom}\n`));
  assert.ok(written.includes(`ExecStart=${custom} service run\n`));
});

test('service install and uninstall use only fake systemctl in the required order', async (t) => {
  const f = await fixture(t);
  const session = sessionUnitPath(f.env);
  assert.equal(session, path.join(path.dirname(f.unit), 'asb-session.service'));
  assert.equal(sessionUnitMarker, '# Generated by ASB: asb-session.service');
  const old = `# Generated by ASB: asb.service
[Unit]
Description=ASB (Agent Switch Board) server
PartOf=graphical-session.target
After=graphical-session.target
ConditionFileIsExecutable=${launcherScript}
StartLimitIntervalSec=60
StartLimitBurst=5

[Service]
Type=simple
Environment=ASB_NODE=${process.execPath}
ExecStart=${launcherScript} service run
Restart=on-failure
RestartSec=5
# Apps that ASB opens must survive a service stop or restart.
KillMode=process

[Install]
WantedBy=graphical-session.target
`;
  await mkdir(path.dirname(f.unit), { recursive: true });
  await writeFile(f.unit, old);
  const installed = await f.command(['install']);
  assert.equal(installed.code, 0, installed.stderr);
  assert.equal(await readFile(f.unit, 'utf8'), old.replace('PartOf=graphical-session.target\n', ''));
  assert.equal(await readFile(session, 'utf8'), `# Generated by ASB: asb-session.service
[Unit]
Description=ASB engine check at the start of a desktop session
PartOf=graphical-session.target
After=graphical-session.target asb.service
ConditionFileIsExecutable=${launcherScript}

[Service]
Type=oneshot
RemainAfterExit=yes
Environment=ASB_NODE=${process.execPath}
ExecStart=${launcherScript} service session-start

[Install]
WantedBy=graphical-session.target
`);
  for (const file of [f.unit, session]) assert.equal((await stat(file)).mode & 0o777, 0o644);
  assert.deepEqual(await f.systemctlCalls(), [...DETECT, ...ENABLE]);
  const removed = await f.command(['uninstall']);
  assert.equal(removed.code, 0, removed.stderr);
  for (const file of [session, f.unit]) await assert.rejects(stat(file), { code: 'ENOENT' });
  assert.deepEqual(await f.systemctlCalls(), [...DETECT, ...ENABLE, ...DISABLE]);
});

test('parseEngineEnvironment keeps only the three display variables from the engine environ', () => {
  const kept = parseEngineEnvironment(
    'DISPLAY=:1\0WAYLAND_DISPLAY=wayland-0\0XAUTHORITY=/tmp/made-up-xauth\0ASB_TEST_SECRET=made-up\0HOME=/tmp/made-up\0',
  );
  assert.deepEqual(Object.keys(kept).sort(), ['DISPLAY', 'WAYLAND_DISPLAY', 'XAUTHORITY']);
  assert.equal(kept.DISPLAY, ':1');
  assert.equal(kept.WAYLAND_DISPLAY, 'wayland-0');
  assert.equal(kept.XAUTHORITY, '/tmp/made-up-xauth');
  assert.equal('ASB_TEST_SECRET' in kept, false);
  assert.equal('HOME' in kept, false);
});

test('sessionRestartReason checks the first changed display key, then the wanted tray', () => {
  const same = { DISPLAY: ':1', WAYLAND_DISPLAY: 'wayland-0', XAUTHORITY: '/run/xauth' };
  for (const [managerEnv, engineEnv, trayWanted, trayRunning, reason] of [
    [same, same, true, true, ''],
    [same, { DISPLAY: ':0', WAYLAND_DISPLAY: 'wayland-1', XAUTHORITY: '/old' }, true, false, 'DISPLAY changed'],
    [same, { DISPLAY: ':1', XAUTHORITY: '/old' }, true, true, 'WAYLAND_DISPLAY changed'],
    [same, { ...same, XAUTHORITY: '/old' }, false, false, 'XAUTHORITY changed'],
    [same, same, true, false, 'tray not running'],
    [same, same, false, false, ''],
    [{ DISPLAY: '' }, {}, false, false, ''],
  ]) assert.equal(sessionRestartReason({ managerEnv, engineEnv, trayWanted, trayRunning }), reason);
});

const SHOW_PID = ['systemctl', '--user', 'show', '-p', 'MainPID', '--value', 'asb.service'];
const SHOW_ENV = ['systemctl', '--user', 'show-environment'];
const TRY_RESTART = ['systemctl', '--user', 'try-restart', 'asb.service'];
const restartLine = (reason) => `ASB restarts its engine for the new desktop session: ${reason}.`;

async function fakeSessionStart({ mainPid = '42\n', managerEnv = '', files = {}, tids = [], fail } = {}) {
  const calls = [];
  const reads = [];
  const out = [];
  const code = await serviceMain(['session-start'], { platform: 'linux', env: {}, log: (line) => out.push(line),
    execFile: async (program, args) => {
      calls.push([program, ...args]);
      if (args[1] === fail) throw new Error('Synthetic systemctl failure\nNo further line.');
      return { stdout: args[1] === 'show' ? mainPid : managerEnv };
    },
    readFile: async (file) => {
      reads.push(file);
      if (!Object.hasOwn(files, file)) throw new Error('Unreadable synthetic proc file');
      return files[file];
    },
    readdir: async (directory) => { reads.push(directory); return tids; },
  });
  return { code, calls, reads, out };
}

test('session-start does nothing without a positive integer MainPID', async () => {
  for (const mainPid of ['', '0\n', '-1', '1.5', '1e2', '42x']) {
    assert.deepEqual(await fakeSessionStart({ mainPid }), { code: 0, calls: [SHOW_PID], reads: [], out: [] });
  }
});

test('session-start restarts once for changed display values and does not unquote the manager environment', async () => {
  for (const managerEnv of ['DISPLAY=:1\n', "DISPLAY=$':0'\n"]) {
    assert.deepEqual(await fakeSessionStart({ managerEnv, files: { '/proc/42/environ': 'DISPLAY=:0\0' } }),
      { code: 0, calls: [SHOW_PID, SHOW_ENV, TRY_RESTART], reads: ['/proc/42/environ'], out: [restartLine('DISPLAY changed')] });
  }
});

test('session-start keeps the engine with equal display values and a tray child, checking all tasks', async () => {
  const managerEnv = 'DISPLAY=:1\nXAUTHORITY=/tmp/x=a\nDBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1/bus\n';
  const tids = ['42', '43'];
  const files = { '/proc/42/environ': 'DISPLAY=:1\0XAUTHORITY=/tmp/x=a\0',
    '/proc/42/task/42/children': '44 ', '/proc/44/cmdline': 'node\0other.mjs\0',
    '/proc/42/task/43/children': '45 ', '/proc/45/cmdline': 'python3\0/opt/asb/scripts/asb-tray.py\0' };
  assert.deepEqual(await fakeSessionStart({ managerEnv, tids, files }),
    { code: 0, calls: [SHOW_PID, SHOW_ENV], reads: ['/proc/42/environ', '/proc/42/task', ...Object.keys(files).slice(1)], out: [] });
  // The tray check is negative when any read fails, even when a tray was found first.
  const missing = await fakeSessionStart({ managerEnv, tids, files: { ...files, '/proc/42/task/43/children': '45 46 ' } });
  assert.deepEqual([missing.code, missing.calls, missing.out], [0, [SHOW_PID, SHOW_ENV, TRY_RESTART], [restartLine('tray not running')]]);
  const disabled = await fakeSessionStart({ managerEnv: `${managerEnv}ASB_TRAY=0\n`, files });
  assert.deepEqual(disabled, { code: 0, calls: [SHOW_PID, SHOW_ENV], reads: ['/proc/42/environ'], out: [] });
});

test('session-start treats an unreadable engine environment as empty', async () => {
  for (const [managerEnv, reason] of [['DISPLAY=:1\n', 'DISPLAY changed'], ['DISPLAY=\n', ''], ['', '']]) {
    assert.deepEqual(await fakeSessionStart({ managerEnv }), { code: 0,
      calls: [SHOW_PID, SHOW_ENV, ...(reason ? [TRY_RESTART] : [])], reads: ['/proc/42/environ'], out: reason ? [restartLine(reason)] : [] });
  }
});

test('session-start reports one error line and returns 1 when systemctl fails', async () => {
  for (const [fail, calls] of [['show', [SHOW_PID]], ['show-environment', [SHOW_PID, SHOW_ENV]], ['try-restart', [SHOW_PID, SHOW_ENV, TRY_RESTART]]]) {
    const result = await fakeSessionStart({ fail, managerEnv: 'DISPLAY=:1\n' });
    assert.equal(result.code, 1);
    assert.deepEqual(result.calls, calls);
    assert.deepEqual(result.out, [...(fail === 'try-restart' ? [restartLine('DISPLAY changed')] : []), 'ASB service: Synthetic systemctl failure']);
  }
});

test('a bad installed launcher path changes no unit or systemd state', async (t) => {
  const f = await fixture(t);
  const launcher = path.join(f.home, 'bad launcher');
  await writeFile(launcher, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  const reply = await f.command(['install'], { ASB_INSTALLED_LAUNCHER: launcher });
  assert.equal(reply.code, 1);
  assert.match(reply.stderr, /launcher path must be absolute/);
  await assert.rejects(stat(f.unit), { code: 'ENOENT' });
  assert.deepEqual(await f.systemctlCalls(), []);
});

test('service commands keep unrelated or linked units and stop after a systemctl failure', async (t) => {
  const f = await fixture(t);
  await mkdir(path.dirname(f.unit), { recursive: true });
  await writeFile(f.unit, '[Service]\nExecStart=/bin/true\n');
  for (const command of ['install', 'uninstall']) {
    const reply = await f.command([command]);
    assert.equal(reply.code, 1);
    assert.match(reply.stderr, /unrelated service file/);
  }
  assert.deepEqual(await f.systemctlCalls(), DETECT);
  const other = path.join(f.home, 'other');
  await writeFile(other, 'Keep this file.');
  await rm(f.unit);
  await symlink(other, f.unit);
  assert.equal((await f.command(['install'])).code, 1);
  assert.equal(await readFile(other, 'utf8'), 'Keep this file.');
  await rm(f.unit);
  const failed = await f.command(['install'], { ASB_SYSTEMCTL_FAIL: 'daemon-reload' });
  assert.equal(failed.code, 1);
  assert.deepEqual(await f.systemctlCalls(), [...DETECT, ...DETECT, ...DETECT, ['--user', 'daemon-reload']]);
  assert.match(await readFile(f.unit, 'utf8'), /Generated by ASB/);
});

test('unknown service arguments print usage without writes and the shell dispatch reaches status', async (t) => {
  const f = await fixture(t);
  for (const args of [[], ['unknown'], ['install', '--extra']]) {
    const reply = await f.command(args);
    assert.equal(reply.code, 2);
    assert.equal(reply.stderr, 'Usage: asb service run|install|uninstall|status|session-start\n');
  }
  assert.deepEqual(await f.systemctlCalls(), []);
  await assert.rejects(stat(f.env.XDG_CONFIG_HOME), { code: 'ENOENT' });
  const status = f.launch(['service', 'status'], {}, launcherScript);
  assert.equal((await status.closed)[0], 0, status.errors);
  assert.match(status.output, /active\nRuntime file: missing or invalid\./);
  assert.deepEqual(await f.systemctlCalls(), [...DETECT, ['--user', 'is-active', 'asb.service']]);
});

test('service run without an absolute XDG_RUNTIME_DIR keeps its record in the state folder', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  const run = path.join(f.env.XDG_STATE_HOME, 'asb/run');
  for (const XDG_RUNTIME_DIR of ['', 'relative']) {
    const child = await f.start([serviceScript, 'run'], { XDG_RUNTIME_DIR });
    const runtime = await readServiceRuntime({ ...f.env, XDG_RUNTIME_DIR });
    assert.equal(runtime.pid, child.pid);
    assert.equal((await stat(path.join(run, 'service.json'))).mode & 0o777, 0o600);
    assert.equal((await stat(run)).mode & 0o777, 0o700);
    assert.equal((await stat(path.dirname(run))).mode & 0o777, 0o700);
    child.kill('SIGTERM');
    assert.equal((await child.closed)[0], 0, child.errors);
    await assert.rejects(stat(path.join(run, 'service.json')), { code: 'ENOENT' });
  }
  // An absolute XDG_RUNTIME_DIR that does not exist, and a linked state folder, are refused with the folder name.
  const missing = path.join(f.home, 'missing');
  const refused = await f.command(['run'], { XDG_RUNTIME_DIR: missing });
  assert.equal(refused.code, 1);
  assert.equal(refused.stderr, `ASB service: ASB will not use a missing, linked, or foreign runtime folder: ${missing}\n`);
  const parent = path.join(f.home, 'parent');
  await mkdir(parent);
  await mkdir(path.join(f.home, 'elsewhere'), { mode: 0o700 });
  await symlink(path.join(f.home, 'elsewhere'), path.join(parent, 'asb'));
  const linked = await f.command(['run'], { XDG_RUNTIME_DIR: '', XDG_STATE_HOME: parent });
  assert.equal(linked.code, 1);
  assert.equal(linked.stderr, `ASB service: ASB will not use a missing, linked, or foreign runtime folder: ${path.join(parent, 'asb')}\n`);
  assert.deepEqual(await readdir(path.join(f.home, 'elsewhere')), []);
  assert.deepEqual(await readdir(f.env.XDG_RUNTIME_DIR), []);
});

for (const signal of ['SIGTERM', 'SIGINT']) test(`service run protects its manifest and removes it on ${signal}`, { timeout: 10_000 }, async (t) => {
  const f = await fixture(t);
  const child = await f.start([serviceScript, 'run']);
  const runtime = await readServiceRuntime(f.env);
  assert.equal(runtime.pid, child.pid);
  assert.equal(runtime.port, Number(f.env.PORT));
  assert.match(runtime.sourceToken, /^[a-f0-9]{64}$/);
  assert.equal((await stat(f.runtime)).mode & 0o777, 0o600);
  assert.equal((await stat(path.dirname(f.runtime))).mode & 0o777, 0o700);
  const base = `http://127.0.0.1:${runtime.port}`;
  assert.equal((await fetch(`${base}/api/service`)).status, 403);
  const response = await fetch(`${base}/api/service`, { headers: { 'X-ASB-Source-Token': runtime.sourceToken } });
  assert.deepEqual(await response.json(), { service: true, pid: child.pid });
  child.kill(signal);
  assert.equal((await child.closed)[0], 0, child.errors);
  await assert.rejects(stat(f.runtime), { code: 'ENOENT' });
});

test('the board launcher attaches to a running engine, and a second engine refuses to start', { timeout: 10_000 }, async (t) => {
  const f = await fixture(t);
  const service = await f.start([engineScript, 'run']);
  const runtime = await readServiceRuntime(f.env);
  assert.deepEqual(await findRunningService(f.env), runtime);
  const desktop = f.launch([desktopScript]);
  assert.equal((await desktop.closed)[0], 0, desktop.errors);
  assert.match(desktop.output, new RegExp(`ASB: http://127\\.0\\.0\\.1:${runtime.port}`));
  assert.equal(service.exitCode, null);
  assert.deepEqual(await findRunningService(f.env), runtime);
  assert.deepEqual(await f.systemctlCalls(), []);
  const second = f.launch([engineScript, 'run'], { PORT: String(await freePort()) });
  assert.equal((await second.closed)[0], 1);
  assert.match(second.errors, /belongs to a running process/);
  assert.deepEqual(await readServiceRuntime(f.env), runtime);
});

test('the engine replaces a stale runtime file and removes it on stop', { timeout: 10_000 }, async (t) => {
  const f = await fixture(t);
  await writeRuntime(f, { schema: 1, pid: 2147483647, port: Number(f.env.PORT), sourceToken: 'a'.repeat(64) });
  const child = await f.start([engineScript, 'run']);
  assert.equal((await readServiceRuntime(f.env)).pid, child.pid);
  child.kill('SIGTERM');
  assert.equal((await child.closed)[0], 0, child.errors);
  await assert.rejects(stat(f.runtime), { code: 'ENOENT' });
});

test('the engine keeps malformed runtime metadata and refuses to start', async (t) => {
  const f = await fixture(t);
  await mkdir(path.dirname(f.runtime), { recursive: true, mode: 0o700 });
  await writeFile(f.runtime, '{', { mode: 0o600 });
  const refused = f.launch([engineScript, 'run']);
  assert.equal((await refused.closed)[0], 1);
  assert.match(refused.errors, /kept an invalid service.json/);
  assert.equal(await readFile(f.runtime, 'utf8'), '{');
});

test('runtime validation rejects malformed, unsafe, or linked manifests', async (t) => {
  const f = await fixture(t);
  const value = { schema: 1, pid: process.pid, port: 12345, sourceToken: 'a'.repeat(64) };
  for (const extra of [{ schema: 2 }, { pid: 0 }, { pid: 1.5 }, { port: 0 }, { port: 65536 }, { port: '12345' },
    { sourceToken: 'A'.repeat(64) }, { sourceToken: 'short' }, { extra: true }]) {
    await writeRuntime(f, { ...value, ...extra });
    assert.equal(await readServiceRuntime(f.env), null);
  }
  await writeRuntime(f, value, 0o644);
  assert.equal(await readServiceRuntime(f.env), null);
  await writeRuntime(f, value);
  await chmod(path.dirname(f.runtime), 0o755);
  assert.equal(await readServiceRuntime(f.env), null);
  await chmod(path.dirname(f.runtime), 0o700);
  const other = path.join(f.home, 'manifest');
  await writeFile(other, JSON.stringify(value), { mode: 0o600 });
  await rm(f.runtime);
  await symlink(other, f.runtime);
  assert.equal(await readServiceRuntime(f.env), null);
});

test('the service probe checks protected metadata and bounds malformed replies', async (t) => {
  const f = await fixture(t);
  let reply = { service: true, pid: process.pid };
  let status = 200;
  let hang = false;
  const server = http.createServer((request, response) => {
    assert.equal(request.headers['x-asb-source-token'], 'a'.repeat(64));
    assert.equal(request.headers.host, `127.0.0.1:${server.address().port}`);
    if (hang) return;
    response.writeHead(status);
    response.end(typeof reply === 'string' ? reply : JSON.stringify(reply));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => { server.closeAllConnections(); server.close(resolve); }));
  const runtime = { schema: 1, pid: process.pid, port: server.address().port, sourceToken: 'a'.repeat(64) };
  await writeRuntime(f, runtime);
  assert.deepEqual(await findRunningService(f.env), runtime);
  for (const value of [{ service: false, pid: process.pid }, { service: true, pid: process.pid + 1 }, '{', 'x'.repeat(5000)]) {
    reply = value;
    assert.equal(await findRunningService(f.env), null);
  }
  status = 403;
  assert.equal(await findRunningService(f.env), null);
  hang = true;
  const startedAt = Date.now();
  assert.equal(await findRunningService(f.env), null);
  assert.ok(Date.now() - startedAt >= 1900);
  assert.ok(Date.now() - startedAt < 4500);
});

test('service shutdown keeps a replacement runtime manifest from another process', async (t) => {
  const f = await fixture(t);
  const child = await f.start([serviceScript, 'run']);
  const replacement = { schema: 1, pid: process.pid, port: 12345, sourceToken: 'b'.repeat(64) };
  await writeRuntime(f, replacement);
  child.kill('SIGTERM');
  assert.equal((await child.closed)[0], 0, child.errors);
  assert.deepEqual(await readServiceRuntime(f.env), replacement);
});

test('manifest removal failure still closes the service and reports the failed cleanup', async (t) => {
  const f = await fixture(t);
  const preload = path.join(f.home, 'fail-removal.mjs');
  await writeFile(preload, `import fs from 'node:fs';\nimport {syncBuiltinESMExports} from 'node:module';\nconst remove=fs.promises.rm;\nfs.promises.rm=async(file,...args)=>{if(String(file).endsWith('/service.json'))throw new Error('Synthetic manifest removal failure');return remove(file,...args);};\nsyncBuiltinESMExports();\n`);
  const child = await f.start(['--import', preload, serviceScript, 'run']);
  child.kill('SIGTERM');
  assert.equal((await child.closed)[0], 1);
  assert.match(child.errors, /Cannot stop ASB service: Synthetic manifest removal failure/);
  assert.ok(await stat(f.runtime));
  assert.equal(await findRunningService(f.env), null);
});

test('a cleanup step that never ends stops the service 5 s after the signal and logs the step', { timeout: 15_000 }, async (t) => {
  const f = await fixture(t);
  const preload = path.join(f.home, 'hang-removal.mjs');
  await writeFile(preload, `import fs from 'node:fs';\nimport {syncBuiltinESMExports} from 'node:module';\nconst remove=fs.promises.rm;\nfs.promises.rm=(file,...args)=>String(file).endsWith('/service.json')?new Promise(()=>{}):remove(file,...args);\nsyncBuiltinESMExports();\n`);
  const child = await f.start(['--import', preload, serviceScript, 'run']);
  const started = Date.now();
  child.kill('SIGTERM');
  assert.equal((await child.closed)[0], 1);
  const elapsed = Date.now() - started;
  assert.ok(elapsed >= 4500 && elapsed <= 9000, `The service stopped after ${elapsed} ms.`);
  assert.match(child.errors, /ASB engine is still running 5 s after SIGTERM\. Pending cleanup step: manifest removal\. Open resources: .*TCPServerWrap/);
});

test('an unavailable phone gateway does not prevent the headless ASB server from starting', async (t) => {
  const f = await fixture(t);
  await mkdir(path.join(f.env.XDG_CONFIG_HOME, 'asb'), { recursive: true });
  await writeFile(path.join(f.env.XDG_CONFIG_HOME, 'asb/phone.json'), JSON.stringify({ schema: 1, enabled: true,
    bindAddress: '203.0.113.1', port: 4630, devices: [] }));
  const child = await f.start([serviceScript, 'run']);
  assert.match(child.errors, /Cannot start ASB phone access: The phone address/);
  assert.ok(await findRunningService(f.env));
});

test('service-only polling observes completion with no clients and close cancels the timer', async (t) => {
  let clock = 10_000;
  let state = 'working';
  const seen = [];
  const timers = new Set();
  const server = createSwitchboardServer({ serviceMode: true, pendingStatePath: false, now: () => clock,
    dashboardSetTimeout: (callback, delay) => { const timer = { callback, delay }; timers.add(timer); return timer; },
    dashboardClearTimeout: (timer) => timers.delete(timer),
    loadDashboard: async () => {
      seen.push(state);
      return { providers: [], threads: [{ id: 'synthetic', state, nativeUnread: null, completionAtMs: state === 'idle' ? clock : 0 }] };
    } });
  t.after(() => new Promise((resolve) => server.close(resolve)));
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  while (!timers.size) await turn();
  assert.deepEqual(seen, ['working']);
  const tick = async (delay) => {
    const timer = [...timers].find((timer) => timer.delay === delay);
    assert.ok(timer, `No ${delay} ms timer.`);
    timers.delete(timer);
    clock += delay;
    await timer.callback();
  };
  state = 'idle';
  await tick(2000);
  assert.deepEqual(seen, ['working', 'idle']);
  const dashboard = await (await fetch(`http://127.0.0.1:${server.address().port}/api/dashboard`)).json();
  assert.equal(dashboard.threads[0].completionAttention, true);
  assert.equal(dashboard.threads[0].pending, true);
  assert.equal(dashboard.threads[0].unread, true);
  await tick(5000);
  assert.deepEqual(seen, ['working', 'idle', 'idle']);
  const stale = [...timers][0];
  server.closeAllConnections();
  await new Promise((resolve) => server.close(resolve));
  assert.equal(timers.size, 0);
  await stale.callback();
  assert.deepEqual(seen, ['working', 'idle', 'idle']);
});

// The unit runs `<launcher> service run`: the launcher replaces itself with Node (the same PID), so /proc shows what the engine got.
test('the launcher starts the service engine with the V8 flag and the glibc settings in its start environment', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  const child = await f.start(['service', 'run'], {}, launcherScript);
  const words = (file) => readFile(`/proc/${child.pid}/${file}`, 'utf8').then((text) => text.split('\0'));
  const command = await words('cmdline');
  assert.deepEqual(command.slice(1, 3), [...ENGINE_NODE_FLAGS, path.join(path.dirname(launcherScript), 'asb.mjs')]);
  assert.deepEqual(command.slice(3, 5), ['service', 'run']);
  const environment = await words('environ');
  for (const [name, value] of Object.entries(MALLOC_ENV)) assert.ok(environment.includes(`${name}=${value}`), name);
});

test('each scan that ends calls onScanDone once, and a read from the cache calls nothing', async (t) => {
  const ends = [];
  const server = createSwitchboardServer({ pendingStatePath: false, dashboardWatchPaths: [], onScanDone: () => ends.push(Date.now()),
    loadDashboard: async () => ({ providers: [], threads: [] }) });
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const read = (query = '') => fetch(`http://127.0.0.1:${server.address().port}/api/dashboard${query}`).then((reply) => reply.json());
  await read();
  assert.equal(ends.length, 1);
  await read();
  assert.equal(ends.length, 1);
  await read('?force=1');
  assert.equal(ends.length, 2);
});

// The real engine process: a preload records each call of the gc function that src/memory-trim.mjs makes. V8 before 12 has no last-resort flavor.
test('the engine runs the last-resort GC after its first scan', { timeout: 20_000, skip: Number.parseInt(process.versions.v8, 10) < 12 }, async (t) => {
  const f = await fixture(t);
  const log = path.join(f.home, 'gc.log');
  const preload = path.join(f.home, 'gc-preload.mjs');
  await writeFile(preload, `import vm from 'node:vm';\nimport { appendFileSync } from 'node:fs';\nconst make = vm.runInNewContext;\n`
    + `vm.runInNewContext = (code, ...rest) => {\n  const value = make.call(vm, code, ...rest);\n`
    + `  return code === 'gc' ? (...args) => { appendFileSync(${JSON.stringify(log)}, JSON.stringify(args) + '\\n'); return value(...args); } : value;\n};\n`);
  const child = await f.start(['--import', preload, engineScript, 'run']);
  await fetch(`http://127.0.0.1:${f.env.PORT}/api/dashboard`);
  let text = '';
  // The first trim has no memory level to compare with, so it runs 3 s after the scan end (TRIM_SETTLE_MS).
  for (let tries = 0; tries < 160 && !text; tries += 1) {
    text = await readFile(log, 'utf8').catch(() => '');
    if (!text) await new Promise((resolve) => setTimeout(resolve, 50));
  }
  assert.equal(text.split('\n')[0], JSON.stringify([{ type: 'major', execution: 'sync', flavor: 'last-resort' }]));
});

test('a Working member row keeps the 2 s board interval but not the 2 s service scans', async (t) => {
  let localState = 'idle';
  const timers = [];
  const server = createSwitchboardServer({ serviceMode: true, pendingStatePath: false,
    dashboardSetTimeout: (callback, delay) => { const timer = { callback, delay }; timers.push(timer); return timer; },
    dashboardClearTimeout: () => {},
    machineGroup: { merge: (dashboard) => { dashboard.threads.push({ id: 'm:member:row', remote: true, state: 'working', nativeUnread: null }); } },
    loadDashboard: async () => ({ providers: [], threads: [{ id: 'local', state: localState, nativeUnread: null }] }) });
  t.after(() => new Promise((resolve) => server.close(resolve)));
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  while (!timers.length) await turn();
  assert.equal(timers[0].delay, 5000);
  const dashboard = await (await fetch(`http://127.0.0.1:${server.address().port}/api/dashboard`)).json();
  assert.equal(dashboard.refreshIntervalMs, 2000);
  assert.equal('localRefreshIntervalMs' in dashboard, false);
  localState = 'working';
  server.invalidateDashboard('test', { hard: true });
  await timers[0].callback();
  assert.equal(timers.at(-1).delay, 2000);
});

test('the engine helpers choose the tray, the tray launcher, and the log path', () => {
  const bus = { DBUS_SESSION_BUS_ADDRESS: 'unix:path=/run/user/1/bus' };
  assert.equal(shouldStartTray(bus, 'linux'), true);
  assert.equal(shouldStartTray({ ...bus, ASB_TRAY: '0' }, 'linux'), false);
  assert.equal(shouldStartTray({}, 'linux'), false);
  assert.equal(shouldStartTray(bus, 'win32'), false);
  assert.equal(trayLauncher({ ASB_INSTALLED_LAUNCHER: '/opt/asb/bin/asb' }), '/opt/asb/bin/asb');
  for (const env of [{}, { ASB_INSTALLED_LAUNCHER: 'bin/asb' }]) assert.equal(trayLauncher(env), launcherScript);
  assert.equal(engineLogPath({ XDG_STATE_HOME: '/state' }), '/state/asb/engine.log');
  assert.equal(engineLogPath({}), path.join(os.homedir(), '.local/state/asb/engine.log'));
});

test('engine start uses the enabled user service, a detached engine, or the running engine', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-engine-start-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { XDG_STATE_HOME: path.join(home, 'state'), XDG_RUNTIME_DIR: path.join(home, 'runtime'), MALLOC_ARENA_MAX: '8' };
  const runtime = { schema: 1, pid: 12, port: 23456, sourceToken: 'a'.repeat(64) };
  const fake = ({ enabled = false, startFails = false, conditionFails = false, showFails = false, answerAt = 3 } = {}) => {
    const calls = [];
    let finds = 0;
    return { calls, options: { env, intervalMs: 1,
      execFile: async (program, args) => {
        calls.push([program, ...args]);
        if (args[1] === 'is-enabled') { if (!enabled) throw Object.assign(new Error('disabled'), { stdout: 'disabled\n' }); return { stdout: 'enabled\n' }; }
        if (args[1] === 'show') {
          if (showFails) throw new Error('Synthetic show failure');
          return { stdout: conditionFails ? 'no\n' : 'yes\n' };
        }
        if (startFails) throw new Error('Synthetic start failure');
        return { stdout: '' };
      },
      spawn: (program, args, options) => {
        calls.push(['spawn', program, ...args]);
        assert.equal(options.detached, true);
        // The detached engine gets the glibc settings of the engine, but the user value stays; the caller's environment object stays as it was.
        assert.deepEqual(options.env, { ...env, ...MALLOC_ENV, MALLOC_ARENA_MAX: '8' });
        assert.deepEqual(Object.keys(env), ['XDG_STATE_HOME', 'XDG_RUNTIME_DIR', 'MALLOC_ARENA_MAX']);
        assert.equal(options.stdio[0], 'ignore');
        assert.ok(Number.isInteger(options.stdio[1]) && options.stdio[1] === options.stdio[2]);
        const child = new EventEmitter();
        child.unref = () => calls.push(['unref']);
        return child;
      },
      find: async () => (finds++ === answerAt ? runtime : null) } };
  };
  const warnings = [];
  t.mock.method(console, 'warn', (message) => warnings.push(message));
  const serviceCalls = [['systemctl', '--user', 'is-enabled', 'asb.service'], ['systemctl', '--user', 'start', 'asb.service'],
    ['systemctl', '--user', 'show', '--property=ConditionResult', '--value', 'asb.service']];
  const log = path.join(env.XDG_STATE_HOME, 'asb/engine.log');
  const skipped = fake({ enabled: true, conditionFails: true });
  assert.equal(await startEngine(skipped.options), runtime);
  assert.deepEqual(skipped.calls, [...serviceCalls, ['spawn', process.execPath, ...ENGINE_NODE_FLAGS, engineScript, 'run'], ['unref']]);
  assert.deepEqual(warnings, ['The ASB user service starts a launcher that is gone, so ASB starts its engine without it. Run asb service install to repair the service.']);
  warnings.length = 0;
  await assert.rejects(startEngine({ ...fake({ enabled: true, conditionFails: true, answerAt: -1 }).options, timeoutMs: 50 }),
    { message: `ASB cannot start its engine. See ${log}.` });
  assert.equal(warnings.length, 1);
  warnings.length = 0;
  for (const showFails of [false, true]) {
    const enabled = fake({ enabled: true, showFails });
    assert.equal(await startEngine(enabled.options), runtime);
    assert.deepEqual(enabled.calls, serviceCalls);
    await assert.rejects(startEngine({ ...fake({ enabled: true, showFails, answerAt: -1 }).options, timeoutMs: 50 }),
      { message: 'ASB cannot start its engine. See journalctl --user -u asb.service.' });
  }
  assert.deepEqual(warnings, []);
  const detached = fake();
  assert.equal(await startEngine(detached.options), runtime);
  assert.deepEqual(detached.calls, [['systemctl', '--user', 'is-enabled', 'asb.service'], ['spawn', process.execPath, ...ENGINE_NODE_FLAGS, engineScript, 'run'], ['unref']]);
  assert.equal((await stat(log)).mode & 0o777, 0o600);
  await writeFile(log, 'old output');
  await assert.rejects(startEngine({ ...fake({ answerAt: -1 }).options, timeoutMs: 50 }), { message: `ASB cannot start its engine. See ${log}.` });
  // The previous log stays as engine.log.1.
  assert.equal(await readFile(`${log}.1`, 'utf8'), 'old output');
  assert.equal(await readFile(log, 'utf8'), '');
  await assert.rejects(startEngine(fake({ enabled: true, startFails: true }).options),
    { message: 'ASB cannot start its engine. See journalctl --user -u asb.service.' });
  const running = fake({ answerAt: 0 });
  assert.equal(await startEngine(running.options), runtime);
  assert.deepEqual(running.calls, []);
  // Without an absolute XDG_RUNTIME_DIR, the engine uses the state folder, so the start goes on (plan 12.2).
  for (const XDG_RUNTIME_DIR of [undefined, '', 'relative']) {
    const fallback = fake({ answerAt: 0 });
    assert.equal(await startEngine({ ...fallback.options, env: { ...env, XDG_RUNTIME_DIR } }), runtime);
    assert.deepEqual(fallback.calls, []);
  }
});

test('the Windows engine log keeps the output and the crash stack, and the next start keeps it as engine.log.1', { timeout: 20_000 }, async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-engine-log-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const log = path.join(home, 'state', 'engine.log');
  const run = async (line) => {
    // The child imports only the engine module: it starts no engine, and a timer throws after one line of output.
    // As in the tray, the node:sqlite warning of Node.js 22 stays out of the log.
    const child = spawn(process.execPath, ['--disable-warning=ExperimentalWarning', '--input-type=module', '-e', `import { logToFile } from ${JSON.stringify(engineUrl)};
logToFile(process.argv[1]); console.log(${JSON.stringify(line)}); setTimeout(() => { throw new Error('log test failure'); }, 0);`, log],
    { stdio: 'ignore', env: { PATH: process.env.PATH, HOME: home, XDG_RUNTIME_DIR: home } });
    const [code] = await once(child, 'exit');
    assert.notEqual(code, 0);
    return readFile(log, 'utf8');
  };
  const first = await run('first run');
  assert.match(first, /^first run\nuncaughtException: Error: log test failure\n {4}at /);
  const second = await run('second run');
  assert.match(second, /^second run\nuncaughtException: Error: log test failure\n/);
  assert.equal(await readFile(`${log}.1`, 'utf8'), first);
});

test('the engine stop route needs the token, a local POST, and an empty body, then the engine exits 0', { timeout: 15_000 }, async (t) => {
  const f = await fixture(t);
  const child = await f.start([engineScript, 'run']);
  const runtime = await readServiceRuntime(f.env);
  const base = `http://127.0.0.1:${runtime.port}`;
  const stop = (options = {}) => fetch(`${base}/api/engine/stop`, { method: 'POST', body: '{}',
    ...options, headers: { origin: base, 'content-type': 'application/json', 'X-ASB-Source-Token': runtime.sourceToken, ...options.headers } });
  assert.equal((await stop({ headers: { 'X-ASB-Source-Token': '' } })).status, 403);
  assert.ok(await findRunningService(f.env));
  assert.equal((await fetch(`${base}/api/engine/stop`, { headers: { 'X-ASB-Source-Token': runtime.sourceToken } })).status, 405);
  assert.equal((await stop({ headers: { origin: 'http://example.com' } })).status, 403);
  const invalid = await stop({ body: '{"x":1}' });
  assert.equal(invalid.status, 400);
  assert.equal(invalid.headers.get('cache-control'), 'no-store');
  assert.ok(await findRunningService(f.env));
  const stopped = await stop();
  assert.equal(stopped.status, 200);
  assert.deepEqual(await stopped.json(), { stopping: true });
  assert.equal((await child.closed)[0], 0, child.errors);
  await assert.rejects(stat(f.runtime), { code: 'ENOENT' });
});

// The group accepts only private member addresses, so the fake member listens on two private addresses of this machine.
const privateAddresses = Object.values(os.networkInterfaces()).flat()
  .filter((item) => item.family === 'IPv4' && !item.internal && privateIPv4(item.address)).map((item) => item.address);
test('the engine exits 0 at once after the stop request while a peer request to an offline member is open', {
  timeout: 20_000, skip: privateAddresses.length < 2 && 'This machine has fewer than two private IPv4 addresses.' }, async (t) => {
  const f = await fixture(t);
  const addresses = privateAddresses.slice(0, 2);
  // Each fake member address accepts the connection and never answers, as an offline host on Windows that does not fail fast.
  const sockets = new Set();
  let connected;
  const seen = new Promise((resolve) => { connected = resolve; });
  const servers = addresses.map(() => net.createServer((socket) => { sockets.add(socket); connected(); }));
  // The first address takes a free port and keeps it, so no other process can take it before the others listen.
  await new Promise((resolve, reject) => { servers[0].once('error', reject); servers[0].listen(0, addresses[0], resolve); });
  const port = servers[0].address().port;
  await Promise.all(servers.slice(1).map((server, index) => new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, addresses[index + 1], resolve);
  })));
  t.after(() => { for (const socket of sockets) socket.destroy(); for (const server of servers) server.close(); });
  const member = (hex, name) => ({ machineId: hex.repeat(16), name, certFingerprint: hex.repeat(64),
    addresses: addresses.map((address) => ({ kind: 'lan', address })), port, addedBy: 'a'.repeat(16), addedAtMs: 1 });
  const file = groupPath(f.env);
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, JSON.stringify({ schema: 1, groupId: '0123456789abcdef', self: { machineId: 'a'.repeat(16), name: 'self-host' },
    members: [member('a', 'self-host'), member('b', 'offline-peer')], removed: [], phones: [], removedPhones: [] }), { mode: 0o600 });
  const child = await f.start([engineScript, 'run']);
  await seen;
  const runtime = await readServiceRuntime(f.env);
  const base = `http://127.0.0.1:${runtime.port}`;
  const reply = await fetch(`${base}/api/engine/stop`, { method: 'POST', body: '{}',
    headers: { origin: base, 'content-type': 'application/json', 'X-ASB-Source-Token': runtime.sourceToken } });
  assert.equal(reply.status, 200);
  const stoppedAt = Date.now();
  assert.equal((await child.closed)[0], 0, child.errors);
  const elapsed = Date.now() - stoppedAt;
  assert.ok(elapsed < 2000, `The engine exited ${elapsed} ms after the stop reply.`);
  assert.doesNotMatch(child.errors, /still running/);
});

test('engine status and stop work through the shell launcher with a detached engine', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  const child = await f.start([engineScript, 'run']);
  const engine = async (args) => {
    const command = f.launch(['engine', ...args], {}, launcherScript);
    const [code] = await command.closed;
    return { code, stdout: command.output, stderr: command.errors };
  };
  const running = await engine(['status']);
  assert.equal(running.code, 0, running.stderr);
  assert.equal(running.stdout, `ASB engine: running. PID ${child.pid}, port ${f.env.PORT}, detached.\n`);
  const stopped = await engine(['stop']);
  assert.equal(stopped.code, 0, stopped.stderr);
  assert.equal(stopped.stdout, 'ASB engine stopped.\n');
  assert.equal((await child.closed)[0], 0, child.errors);
  const missing = await engine(['status']);
  assert.equal(missing.code, 1);
  assert.equal(missing.stdout, 'ASB engine: not running.\n');
  assert.equal((await engine(['stop'])).stdout, 'ASB engine is not running.\n');
  const usage = await engine(['restart']);
  assert.equal(usage.code, 2);
  assert.equal(usage.stderr, 'Usage: asb engine run|start|stop|status\n');
  assert.deepEqual(await f.systemctlCalls(), [['--user', 'show', '-p', 'MainPID', '--value', 'asb.service']]);
});

test('a read right after the engine listens gets rows with a machine ID, so the phone does not see them as new', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  // The Claude app folder and a CLI transcript give the first scan one synthetic row.
  await mkdir(path.join(f.env.XDG_CONFIG_HOME, 'Claude'), { recursive: true });
  const projects = path.join(f.home, '.claude/projects/project');
  await mkdir(projects, { recursive: true });
  const at = (offsetMs) => new Date(Date.now() + offsetMs).toISOString();
  await writeFile(path.join(projects, 'first-read.jsonl'), [
    { type: 'user', timestamp: at(-60_000), sessionId: 'first-read', cwd: '/work/cli', entrypoint: 'cli', message: { role: 'user', content: 'Synthetic prompt' } },
    { type: 'assistant', timestamp: at(-50_000), sessionId: 'first-read', message: { role: 'assistant', stop_reason: 'end_turn', content: 'Done.' } },
  ].map((record) => JSON.stringify(record)).join('\n'));
  const child = await f.start([engineScript, 'run']);
  let dashboard;
  // The first read that the port answers.
  while (!dashboard) {
    try { dashboard = await (await fetch(`http://127.0.0.1:${f.env.PORT}/api/dashboard`)).json(); } catch { await turn(); }
  }
  assert.deepEqual(dashboard.threads.map((row) => row.id), ['cli:first-read']);
  const [row] = dashboard.threads;
  assert.match(row.machineId, /^[a-f0-9]{16}$/);
  assert.equal(row.globalId, `${row.machineId}:cli:first-read`);
});

test('the engine starts the tray with its environment, stops it, and survives a tray failure', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  const record = path.join(f.home, 'tray.env');
  const tray = path.join(f.home, 'fake-tray');
  await writeFile(tray, fakePython(`printf '%s\\n' "$ASB_ENGINE_PID" "$ASB_ENGINE_URL" "$ASB_LAUNCHER" "\${#ASB_SOURCE_TOKEN}" "$1" "\${ASB_BOARD-unset}" "\${MALLOC_ARENA_MAX-unset}" "\${MALLOC_MMAP_THRESHOLD_-unset}" "\${MALLOC_TRIM_THRESHOLD_-unset}" > "${record}.tmp"\nmv "${record}.tmp" "${record}"\n[ -n "$ASB_TRAY_FAIL" ] && exit 3\nexec sleep 60\n`), { mode: 0o755 });
  // The launcher gives the engine the glibc settings (scripts/asb); the engine must not pass them to the tray.
  const extra = { ASB_TRAY: '', ASB_PYTHON: tray, DBUS_SESSION_BUS_ADDRESS: 'unix:path=/nonexistent', ASB_INSTALLED_LAUNCHER: '/opt/asb/bin/asb', ...MALLOC_ENV };
  const recorded = async () => {
    for (let tries = 0; tries < 100; tries += 1) {
      const text = await readFile(record, 'utf8').catch(() => null);
      if (text) return text.trim().split('\n');
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    assert.fail('The tray did not start.');
  };
  const child = await f.start([engineScript, 'run'], extra);
  const values = await recorded();
  assert.deepEqual(values.slice(0, 4), [String(child.pid), `http://127.0.0.1:${f.env.PORT}`, '/opt/asb/bin/asb', '64']);
  assert.ok(values[4].endsWith('/scripts/asb-tray.py'));
  // A full board: the tray gets no ASB_BOARD.
  assert.equal(values[5], 'unset');
  assert.deepEqual(values.slice(6), ['unset', 'unset', 'unset']);
  const trayPid = Number((await readFile(`/proc/${child.pid}/task/${child.pid}/children`, 'utf8')).trim().split(/\s+/)[0]);
  assert.ok(trayPid > 0);
  const runtime = await readServiceRuntime(f.env);
  const base = `http://127.0.0.1:${runtime.port}`;
  const reply = await fetch(`${base}/api/engine/stop`, { method: 'POST', body: '{}',
    headers: { origin: base, 'content-type': 'application/json', 'X-ASB-Source-Token': runtime.sourceToken } });
  assert.equal(reply.status, 200);
  assert.equal((await child.closed)[0], 0, child.errors);
  // The engine sends SIGTERM to the tray and does not wait, so the tray (or its zombie) can outlive the engine for a moment.
  const trayGone = () => { try { process.kill(trayPid, 0); return false; } catch (error) { return error.code === 'ESRCH'; } };
  for (let tries = 0; tries < 100 && !trayGone(); tries += 1) await new Promise((resolve) => setTimeout(resolve, 50));
  assert.throws(() => process.kill(trayPid, 0), { code: 'ESRCH' });
  await rm(record);
  const failing = await f.start([engineScript, 'run'], { ...extra, ASB_TRAY_FAIL: '1' });
  await recorded();
  for (let tries = 0; tries < 100 && !failing.errors.includes('exit code 3'); tries += 1) await new Promise((resolve) => setTimeout(resolve, 50));
  assert.equal(failing.errors, 'ASB tray icon stopped with exit code 3.\n');
  assert.ok(await findRunningService(f.env));
});

test('without the board the tray gets ASB_BOARD=0, and without PyGObject no tray starts', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  const record = path.join(f.home, 'tray.env');
  const tray = path.join(f.home, 'fake-tray');
  await writeFile(tray, fakePython(`printf '%s\\n' "\${ASB_BOARD-unset}" > "${record}.tmp"\nmv "${record}.tmp" "${record}"\nexec sleep 60\n`), { mode: 0o755 });
  const extra = { ASB_TRAY: '', ASB_PYTHON: tray, DBUS_SESSION_BUS_ADDRESS: 'unix:path=/nonexistent', ASB_INSTALLED_LAUNCHER: '/opt/asb/bin/asb' };
  const stopEngine = async (child) => {
    const runtime = await readServiceRuntime(f.env);
    const base = `http://127.0.0.1:${runtime.port}`;
    const reply = await fetch(`${base}/api/engine/stop`, { method: 'POST', body: '{}',
      headers: { origin: base, 'content-type': 'application/json', 'X-ASB-Source-Token': runtime.sourceToken } });
    assert.equal(reply.status, 200);
    assert.equal((await child.closed)[0], 0, child.errors);
  };
  // Old GTK with PyGObject: the tray starts without Open ASB.
  const old = await f.start([engineScript, 'run'], { ...extra, ASB_FAKE_PROBE: probeLine({ gtk: [4, 8, 3], adw: [1, 2, 2] }) });
  let text = null;
  for (let tries = 0; tries < 100 && !text; tries += 1) {
    text = await readFile(record, 'utf8').catch(() => null);
    if (!text) await new Promise((resolve) => setTimeout(resolve, 50));
  }
  assert.equal(text, '0\n');
  assert.equal(old.errors, '');
  await stopEngine(old);
  await rm(record);
  // No PyGObject: no tray, one error line, and the engine keeps running.
  const none = await f.start([engineScript, 'run'], { ...extra, ASB_FAKE_PROBE: probeLine({ gi: null, gtk: null, adw: null, glib: null }) });
  assert.equal(none.errors, 'ASB cannot start its tray icon: no Python 3 with PyGObject was found.\n');
  assert.equal(none.exitCode, null);
  assert.ok(await findRunningService(f.env));
  await assert.rejects(readFile(record), { code: 'ENOENT' });
  await stopEngine(none);
});

// A fake systemctl for main and autostartMode: a user manager (manager), its graphical session target (target), and a failing disable.
const fakeSystemctl = ({ manager = true, target = 'active', disableFails = false } = {}) => {
  const calls = [];
  const execFile = async (program, args) => {
    calls.push([program, ...args]);
    if (args[1] === 'show-environment' && !manager) throw Object.assign(new Error('No user manager'), { code: 1, stdout: '' });
    if (args[1] === 'is-active') {
      if (target !== 'active') throw Object.assign(new Error('inactive'), { code: 3, stdout: `${target}\n` });
      return { stdout: 'active\n' };
    }
    if (args[1] === 'disable' && disableFails) throw new Error('No user manager');
    return { stdout: '' };
  };
  return { calls, execFile };
};

test('autostartMode gives systemd, xdg, or none', async () => {
  const desktop = { XDG_CURRENT_DESKTOP: 'XFCE' };
  assert.equal(await autostartMode({ env: {}, execFile: fakeSystemctl().execFile }), 'systemd');
  const systemd = fakeSystemctl();
  await autostartMode({ env: desktop, execFile: systemd.execFile });
  assert.deepEqual(systemd.calls, [['systemctl', ...DETECT[0]], ['systemctl', ...DETECT[1]]]);
  assert.equal(await autostartMode({ env: desktop, execFile: fakeSystemctl({ target: 'inactive' }).execFile }), 'xdg');
  assert.equal(await autostartMode({ env: desktop, execFile: fakeSystemctl({ manager: false }).execFile }), 'xdg');
  assert.equal(await autostartMode({ env: { DESKTOP_SESSION: 'lxqt' }, execFile: fakeSystemctl({ manager: false }).execFile }), 'xdg');
  for (const env of [{}, { XDG_CURRENT_DESKTOP: '', DESKTOP_SESSION: '' }]) {
    assert.equal(await autostartMode({ env, execFile: fakeSystemctl({ manager: false }).execFile }), 'none');
    assert.equal(await autostartMode({ env, execFile: fakeSystemctl({ target: 'inactive' }).execFile }), 'none');
  }
});

// main in this process, with a temporary XDG_CONFIG_HOME, a fake systemctl, and fake engine start, stop, and find.
// A fake stop goes into the call list as ['stop'], so the tests see its place among the systemctl calls.
async function modeFixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-autostart-test-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_RUNTIME_DIR: path.join(home, 'runtime'), XDG_CURRENT_DESKTOP: 'XFCE' };
  const starts = [];
  const run = async (args, systemctl = fakeSystemctl(), { running = null } = {}) => {
    const out = [];
    const code = await serviceMain(args, { env, platform: 'linux', execFile: systemctl.execFile, log: (line) => out.push(line),
      start: async (options) => { starts.push(options); return { pid: 1, port: 1 }; }, find: async () => running,
      stop: async (runtime, logLine) => { systemctl.calls.push(['fake', 'stop']); logLine(runtime ? 'ASB engine stopped.' : 'ASB engine is not running.'); return 0; } });
    return { code, out, calls: systemctl.calls.map((call) => call.slice(1)) };
  };
  return { home, env, run, starts, unit: path.join(env.XDG_CONFIG_HOME, 'systemd/user/asb.service'),
    entry: path.join(env.XDG_CONFIG_HOME, 'autostart/asb-engine.desktop') };
}

test('xdg install writes the autostart entry and starts the engine; a mode change removes the file of the other mode', async (t) => {
  const f = await modeFixture(t);
  const xdg = () => fakeSystemctl({ manager: false });
  const installed = await f.run(['install'], xdg());
  assert.equal(installed.code, 0);
  assert.deepEqual(installed.out, [`ASB starts at login through XDG autostart. Window managers without XDG autostart must run: ${launcherScript} engine start`]);
  assert.deepEqual(installed.calls, [DETECT[0]]);
  assert.equal(await readFile(f.entry, 'utf8'), await autostartEntry({ launcherExecutable: '' }));
  assert.equal(await readFile(f.entry, 'utf8'), `[Desktop Entry]\n# Generated by ASB: engine autostart\nType=Application\nTryExec=${launcherScript}\nName=ASB engine\n`
    + 'Comment=Starts the ASB engine for the phone and your other machines\n'
    + `Exec=env ASB_NODE=${process.execPath} ${launcherScript} engine start\nIcon=local.asb.AgentSwitchBoard\nTerminal=false\nNoDisplay=true\n`
    + 'X-GNOME-Autostart-enabled=true\n');
  // atomicWrite asks for 0644; the umask can remove more bits.
  assert.equal((await stat(f.entry)).mode & 0o777, 0o644 & ~process.umask());
  assert.equal(f.starts.length, 1);
  assert.equal(f.starts[0].env, f.env);
  // A second install replaces the entry in place.
  assert.equal((await f.run(['install'], xdg())).code, 0);
  // systemd mode: the unit comes, then the entry goes, and its engine stops before the enable.
  const systemd = await f.run(['install'], fakeSystemctl(), { running: { pid: 1, port: 1 } });
  assert.equal(systemd.code, 0);
  assert.deepEqual(systemd.out, ['ASB XDG autostart entry is removed.', 'ASB engine stopped.', 'ASB user service is installed and started.']);
  assert.deepEqual(systemd.calls, [...DETECT, ['stop'], ...ENABLE]);
  await assert.rejects(stat(f.entry), { code: 'ENOENT' });
  assert.match(await readFile(f.unit, 'utf8'), /^# Generated by ASB: asb.service\n/);
  // xdg mode again: the unit goes after its disable, then the entry comes.
  const back = await f.run(['install'], xdg());
  assert.equal(back.code, 0);
  assert.deepEqual(back.calls, [DETECT[0], ...DISABLE]);
  assert.deepEqual(back.out, ['ASB session service is removed.', 'ASB user service is removed.',
    `ASB starts at login through XDG autostart. Window managers without XDG autostart must run: ${launcherScript} engine start`]);
  assert.equal(f.starts.length, 3);
  const session = sessionUnitPath(f.env);
  await assert.rejects(stat(f.unit), { code: 'ENOENT' });
  await assert.rejects(stat(session), { code: 'ENOENT' });
  assert.ok(await stat(f.entry));
  // Without a user manager the disables fail: the units stay, and the install goes on.
  // When no engine runs, no stop runs and no stop line prints.
  const again = await f.run(['install']);
  assert.deepEqual(again.out, ['ASB XDG autostart entry is removed.', 'ASB user service is installed and started.']);
  assert.deepEqual(again.calls, [...DETECT, ...ENABLE]);
  const kept = await f.run(['install'], fakeSystemctl({ manager: false, disableFails: true }));
  assert.equal(kept.code, 0);
  assert.equal(kept.out[0], `ASB kept ${session}: systemctl --user disable failed.`);
  assert.equal(kept.out[1], `ASB kept ${f.unit}: systemctl --user disable failed.`);
  assert.match(await readFile(session, 'utf8'), /Generated by ASB: asb-session.service/);
  assert.match(await readFile(f.unit, 'utf8'), /Generated by ASB/);
  assert.match(await readFile(f.entry, 'utf8'), /Generated by ASB: engine autostart/);
});

test('the launcher in ASB_INSTALLED_LAUNCHER, which /usr/bin/asb of the .deb sets, goes into the unit, the autostart entry, and the tray', async (t) => {
  const f = await modeFixture(t);
  const command = path.join(f.home, 'usr-bin-asb');
  await writeFile(command, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  f.env.ASB_INSTALLED_LAUNCHER = command;
  assert.equal((await f.run(['install'])).code, 0);
  assert.ok((await readFile(f.unit, 'utf8')).includes(`ExecStart=${command} service run\n`));
  const xdg = await f.run(['install'], fakeSystemctl({ manager: false }));
  assert.equal(xdg.code, 0);
  assert.ok((await readFile(f.entry, 'utf8')).includes(`Exec=env ASB_NODE=${process.execPath} ${command} engine start\n`));
  assert.ok(xdg.out.at(-1).endsWith(`must run: ${command} engine start`));
  // The engine that install starts keeps the variable, so its tray opens this launcher.
  assert.equal(trayLauncher(f.starts[0].env), command);
});

test('systemd install stops a detached engine before the enable, so the unit engine does not restart again and again (#41)', async (t) => {
  const f = await modeFixture(t);
  const installed = await f.run(['install'], fakeSystemctl(), { running: { pid: 1, port: 1 } });
  assert.equal(installed.code, 0);
  assert.deepEqual(installed.out, ['ASB engine stopped.', 'ASB user service is installed and started.']);
  assert.deepEqual(installed.calls, [...DETECT, ['stop'], ...ENABLE]);
  await assert.rejects(stat(f.entry), { code: 'ENOENT' });
  assert.equal(f.starts.length, 0);
  // With no running engine, the install prints no stop line and calls no stop.
  const idle = await f.run(['install']);
  assert.deepEqual(idle.out, ['ASB user service is installed and started.']);
  assert.deepEqual(idle.calls, [...DETECT, ...ENABLE]);
});

for (const [command, before, after] of [
  ['install', 'xdg', 'systemd'], ['install', 'systemd', 'xdg'],
  ['uninstall', 'systemd', 'detached'], ['uninstall', 'xdg', 'detached'],
]) for (const boardOpen of [true, false]) {
  test(`${command} (${before} to ${after}) with the board ${boardOpen ? 'open' : 'closed'}`, async (t) => {
    const f = await modeFixture(t);
    assert.equal((await f.run(['install'], fakeSystemctl({ manager: before === 'systemd' }))).code, 0);
    const old = { pid: 10, port: 1111, sourceToken: 'a'.repeat(64) };
    const next = { pid: 20, port: 2222, sourceToken: 'b'.repeat(64) };
    let running = old;
    const events = [];
    const manager = fakeSystemctl({ target: after === 'systemd' ? 'active' : 'inactive' });
    const code = await serviceMain([command], {
      env: f.env, platform: 'linux', log: () => {}, find: async () => running,
      request: async (runtime, route) => {
        assert.equal(runtime, old);
        assert.equal(route, '/api/agent/status');
        events.push('board status');
        return { statusCode: 200, body: { ui: { clients: boardOpen ? [{ clientId: 'board' }] : [] } } };
      },
      execFile: async (program, args) => {
        const reply = await manager.execFile(program, args);
        if (args.join(' ') === '--user disable --now asb.service') {
          events.push('disable engine');
          running = null;
        }
        if (args.join(' ') === '--user enable --now asb.service') {
          assert.equal(running, null);
          events.push('enable engine');
          running = next;
        }
        return reply;
      },
      stop: async (runtime, _log, { follow }) => {
        assert.equal(runtime, old);
        assert.equal(follow, command === 'install' || boardOpen);
        events.push(follow ? 'handoff stop' : 'quit stop');
        running = null;
        return 0;
      },
      start: async () => {
        assert.equal(running, null);
        events.push('start engine');
        running = next;
        return next;
      },
    });
    assert.equal(code, 0);
    const expected = command === 'uninstall' ? ['board status'] : [];
    expected.push(before === 'systemd' ? 'disable engine' : command === 'install' || boardOpen ? 'handoff stop' : 'quit stop');
    if (after === 'systemd') expected.push('enable engine');
    else if (command === 'install' || boardOpen) expected.push('start engine');
    if (boardOpen) {
      const result = await followEngine({ pid: old.pid, token: old.sourceToken }, {
        alive: () => { throw Object.assign(new Error('gone'), { code: 'ESRCH' }); },
        find: async () => running, marker: async () => null,
        root: '/fake/asb', version: 'fake', status: async () => ({ rootDir: '/fake/asb', appVersion: 'fake' }),
        sleep: async () => assert.fail('The new engine should be ready.'),
      });
      assert.deepEqual(result, { state: 'moved', pid: next.pid, token: next.sourceToken, url: `http://127.0.0.1:${next.port}` });
    }
    assert.deepEqual(events, expected);
    assert.equal(running, command === 'install' || boardOpen ? next : null);
  });
}

test('autostart files without the ASB marker stay: the own mode fails, the other mode goes on', async (t) => {
  const f = await modeFixture(t);
  await mkdir(path.dirname(f.entry), { recursive: true });
  await writeFile(f.entry, '[Desktop Entry]\nExec=/bin/true\n');
  await assert.rejects(f.run(['install'], fakeSystemctl({ manager: false })), { message: `ASB kept an unrelated autostart file: ${f.entry}` });
  await assert.rejects(f.run(['uninstall']), { message: `ASB kept an unrelated autostart file: ${f.entry}` });
  assert.deepEqual(f.starts, []);
  // systemd mode keeps the foreign entry with no error, and stops the running engine before the enable.
  const systemd = await f.run(['install'], fakeSystemctl(), { running: { pid: 1, port: 1 } });
  assert.equal(systemd.code, 0);
  assert.deepEqual(systemd.out, ['ASB engine stopped.', 'ASB user service is installed and started.']);
  assert.deepEqual(systemd.calls, [...DETECT, ['stop'], ...ENABLE]);
  assert.equal(await readFile(f.entry, 'utf8'), '[Desktop Entry]\nExec=/bin/true\n');
  // xdg mode keeps a foreign unit with no error, and runs no disable.
  await rm(f.entry);
  const session = sessionUnitPath(f.env);
  const foreign = '[Service]\nExecStart=/bin/true\n';
  await writeFile(session, foreign);
  const prior = await readFile(f.unit, 'utf8');
  for (const command of ['install', 'uninstall']) {
    const manager = fakeSystemctl();
    await assert.rejects(f.run([command], manager), { message: `ASB kept an unrelated service file: ${session}` });
    assert.deepEqual(manager.calls.map((call) => call.slice(1)), command === 'install' ? DETECT : []);
    assert.equal(await readFile(f.unit, 'utf8'), prior);
  }
  await writeFile(f.unit, foreign);
  const xdg = await f.run(['install'], fakeSystemctl({ manager: false }));
  assert.equal(xdg.code, 0);
  assert.deepEqual(xdg.calls, [DETECT[0]]);
  assert.equal(await readFile(f.unit, 'utf8'), foreign);
  assert.equal(await readFile(session, 'utf8'), foreign);
  assert.ok(await stat(f.entry));
  // A linked autostart entry is not changed.
  await rm(f.entry);
  await writeFile(path.join(f.home, 'other'), 'Keep this file.');
  await symlink(path.join(f.home, 'other'), f.entry);
  await assert.rejects(f.run(['install'], fakeSystemctl({ manager: false })), /linked or non-file path/);
  assert.equal(await readFile(path.join(f.home, 'other'), 'utf8'), 'Keep this file.');
});

test('without a desktop session, install changes nothing, and status prints the engine state', async (t) => {
  const f = await modeFixture(t);
  delete f.env.XDG_CURRENT_DESKTOP;
  const reply = await f.run(['install'], fakeSystemctl({ manager: false }));
  assert.equal(reply.code, 1);
  assert.deepEqual(reply.out, [`No desktop session was found. Run asb service install from your desktop session, or run ${launcherScript} engine start after you log in.`]);
  assert.deepEqual(reply.calls, [DETECT[0]]);
  await assert.rejects(stat(f.env.XDG_CONFIG_HOME), { code: 'ENOENT' });
  assert.deepEqual(f.starts, []);
  assert.deepEqual(await f.run(['status'], fakeSystemctl({ manager: false })), { code: 3, out: ['No desktop session was found.', 'Engine: not running'], calls: [DETECT[0]] });
  assert.deepEqual(await f.run(['status'], fakeSystemctl({ manager: false }), { running: { pid: 1, port: 1 } }),
    { code: 0, out: ['No desktop session was found.', 'Engine: running'], calls: [DETECT[0]] });
  f.env.XDG_CURRENT_DESKTOP = 'XFCE';
  assert.deepEqual((await f.run(['status'], fakeSystemctl({ manager: false }))).out, ['XDG autostart entry: not installed', 'Engine: not running']);
});

test('xdg install, status, and uninstall start and stop a real engine with only the temporary environment', { timeout: 30_000 }, async (t) => {
  const f = await fixture(t);
  const xdg = { ASB_SYSTEMCTL_FAIL: 'show-environment', XDG_CURRENT_DESKTOP: 'XFCE' };
  const entry = path.join(f.env.XDG_CONFIG_HOME, 'autostart/asb-engine.desktop');
  try {
    const installed = await f.command(['install'], xdg);
    assert.equal(installed.code, 0, installed.stderr);
    assert.equal(installed.stdout, `ASB starts at login through XDG autostart. Window managers without XDG autostart must run: ${launcherScript} engine start\n`);
    assert.equal(await readFile(entry, 'utf8'), await autostartEntry({ launcherExecutable: '' }));
    const runtime = await findRunningService(f.env);
    assert.ok(runtime);
    const status = await f.command(['status'], xdg);
    assert.equal(status.code, 0, status.stderr);
    assert.equal(status.stdout, `XDG autostart entry: ${entry}\nEngine: running\n`);
    const removed = await f.command(['uninstall'], xdg);
    assert.equal(removed.code, 0, removed.stderr);
    assert.equal(removed.stdout, 'ASB XDG autostart entry is removed.\nASB engine stopped.\n');
    await assert.rejects(stat(entry), { code: 'ENOENT' });
    assert.throws(() => process.kill(runtime.pid, 0), { code: 'ESRCH' });
    const after = await f.command(['status'], xdg);
    assert.equal(after.code, 3);
    assert.equal(after.stdout, 'XDG autostart entry: not installed\nEngine: not running\n');
    // Only the read-only systemctl calls: the mode check and the is-enabled check of startEngine.
    assert.deepEqual(await f.systemctlCalls(), [DETECT[0], ['--user', 'is-enabled', 'asb.service'], DETECT[0], DETECT[0]]);
  } finally {
    const left = await readServiceRuntime(f.env);
    if (left) try { process.kill(left.pid, 'SIGTERM'); } catch {}
  }
});

test('an open board follows a real engine after XDG uninstall', { timeout: 30_000 }, async (t) => {
  const f = await fixture(t);
  const xdg = { ASB_SYSTEMCTL_FAIL: 'show-environment', XDG_CURRENT_DESKTOP: 'XFCE' };
  try {
    const installed = await f.command(['install'], xdg);
    assert.equal(installed.code, 0, installed.stderr);
    const old = await findRunningService(f.env);
    assert.ok(old);
    const reply = await requestInstance(old, '/api/agent/ui', { method: 'POST',
      body: { clientId: '12345678-1234-4123-8123-123456789abc', dirty: false, profilesRevision: null,
        profilesVisible: false, sourcesRevision: null } });
    assert.equal(reply.statusCode, 200);
    const removed = await f.command(['uninstall'], xdg);
    assert.equal(removed.code, 0, removed.stderr);
    const next = await findRunningService(f.env);
    assert.ok(next);
    assert.notEqual(next.pid, old.pid);
    const result = await followEngine({ pid: old.pid, token: old.sourceToken }, { env: f.env });
    assert.deepEqual(result, { state: 'moved', pid: next.pid, token: next.sourceToken, url: `http://127.0.0.1:${next.port}` });
  } finally {
    const left = await readServiceRuntime(f.env);
    if (left) await stopRunning(left, () => {});
  }
});

test('a stale record in the state folder with a live PID that does not answer is replaced', { timeout: 10_000 }, async (t) => {
  const f = await fixture(t);
  const env = { XDG_RUNTIME_DIR: '' };
  const file = path.join(f.env.XDG_STATE_HOME, 'asb/run/service.json');
  await mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
  await writeFile(file, JSON.stringify({ schema: 1, pid: process.pid, port: await freePort(), sourceToken: 'a'.repeat(64) }), { mode: 0o600 });
  const child = await f.start([engineScript, 'run'], env);
  assert.equal((await readServiceRuntime({ ...f.env, ...env })).pid, child.pid);
  child.kill('SIGTERM');
  assert.equal((await child.closed)[0], 0, child.errors);
  await assert.rejects(stat(file), { code: 'ENOENT' });
});

for (const signal of ['SIGTERM', 'SIGINT']) test(`quit marker is absent after ${signal}`, async (t) => {
  const f = await fixture(t);
  const child = await f.start([engineScript, 'run']);
  child.kill(signal);
  assert.equal((await child.closed)[0], 0, child.errors);
  await assert.rejects(stat(path.join(path.dirname(f.runtime), 'stopped.json')), { code: 'ENOENT' });
});

test('the engine stop request publishes its quit marker before runtime removal', async (t) => {
  const { createHash } = await import('node:crypto');
  const f = await fixture(t);
  const child = await f.start([engineScript, 'run']);
  const runtime = await readServiceRuntime(f.env);
  const source = await readFile(engineScript, 'utf8');
  const callback = source.match(/onStop: (async \(\) => \{[\s\S]*?\n    \})/);
  assert.ok(callback, 'the stop request has its own marker callback');
  const order = [];
  const pending = Promise.withResolvers();
  const callbackFor = Function('writeQuitMarker', 'prepared', 'process', 'sourceToken', 'shutdown', 'console', 'stopping', 'quitRequested', `return (${callback[1]});`);
  const onStop = callbackFor(
    async () => { order.push('marker'); await pending.promise; order.push('renamed'); }, {}, { pid: 1 }, 't',
    () => order.push('shutdown'), { error: () => order.push('error') }, false, false);
  const stopping = onStop();
  await onStop();
  assert.deepEqual(order, ['marker']); pending.resolve(); await stopping;
  assert.deepEqual(order, ['marker', 'renamed', 'shutdown']);
  const failed = [];
  const failStop = callbackFor(async () => { throw new Error('write failed'); }, {}, { pid: 1 }, 't',
    () => failed.push('shutdown'), { error: (text) => failed.push(text) }, false, false);
  await failStop(); await failStop();
  assert.deepEqual(failed, ['Cannot write ASB quit marker: write failed', 'shutdown']);
  const response = await fetch(`http://127.0.0.1:${runtime.port}/api/engine/stop`, {
    method: 'POST', headers: { 'X-ASB-Source-Token': runtime.sourceToken, origin: `http://127.0.0.1:${runtime.port}` } });
  assert.equal(response.status, 200);
  assert.equal((await child.closed)[0], 0, child.errors);
  const file = path.join(path.dirname(f.runtime), 'stopped.json');
  assert.equal(await readFile(file, 'utf8'), JSON.stringify({ schema: 1, token: createHash('sha256').update(runtime.sourceToken).digest('hex') }) + '\n');
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  await assert.rejects(stat(f.runtime), { code: 'ENOENT' });
});

test('the engine keeps a usage ledger in its config folder, starts it after the group, and saves it first when it stops', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  await mkdir(path.join(f.env.XDG_CONFIG_HOME, 'Claude'), { recursive: true });
  const projects = path.join(f.home, '.claude/projects/project');
  await mkdir(projects, { recursive: true });
  const atMs = Date.now() - 60 * 60_000;
  await writeFile(path.join(projects, 'usage.jsonl'), `${JSON.stringify({ type: 'assistant', timestamp: new Date(atMs).toISOString(), requestId: 'r-1',
    message: { id: 'm-1', model: 'claude-test-5', content: [], usage: { input_tokens: 10, cache_read_input_tokens: 1000, cache_creation_input_tokens: 50, output_tokens: 7 } } })}\n`);
  const child = await f.start([engineScript, 'run']);
  const file = path.join(f.home, 'usage-export.json');
  const out = [];
  const err = [];
  assert.equal(await usage(['export', file], { env: f.env, print: (line) => out.push(line), printError: (line) => err.push(line) }), 0, err.join('\n'));
  assert.deepEqual(out, [`Saved the usage of 1 machine (1 hour) to ${file}.`]);
  const ledger = path.join(f.env.XDG_CONFIG_HOME, 'asb', 'usage', 'usage-ledger.json');
  assert.equal((await stat(ledger)).mode & 0o777, 0o600);
  const saved = JSON.parse(await readFile(ledger, 'utf8'));
  assert.deepEqual(saved.self.records, [[Math.floor(atMs / 3_600_000) * 3_600_000, 'claude', 'claude-test-5', 10, 1000, 50, 7]]);
  assert.equal(saved.self.machineId, JSON.parse(await readFile(file, 'utf8')).machines[0].machineId);
  const source = await readFile(engineScript, 'utf8');
  assert.match(source, /usageLedgerFile: usageLedgerPath\(env, platform\)/);
  const startup = source.slice(source.indexOf('startup = (async'));
  assert.ok(startup.indexOf('await group.start()') < startup.indexOf('server.usageLedger.start()'));
  assert.ok(startup.indexOf('server.usageLedger.start()') < startup.indexOf('publishInstanceRuntime('));
  const stopSteps = [...source.matchAll(/step = '([^']+)'/g)].map((match) => match[1]);
  assert.deepEqual(stopSteps.slice(0, 3), ['startup', 'usage ledger save', 'reader positions save']);
  assert.match(source, /step = 'usage ledger save';\n\s+await server\.usageLedger\.stop\(\);/);
  child.kill('SIGTERM');
  assert.equal((await child.closed)[0], 0, child.errors);
});

test('the engine has daily usage backups in its config folder, and asb usage backup now writes one private file there', { timeout: 20_000 }, async (t) => {
  const f = await fixture(t);
  await mkdir(path.join(f.env.XDG_CONFIG_HOME, 'Claude'), { recursive: true });
  const projects = path.join(f.home, '.claude/projects/project');
  await mkdir(projects, { recursive: true });
  await writeFile(path.join(projects, 'usage.jsonl'), `${JSON.stringify({ type: 'assistant', timestamp: new Date(Date.now() - 60 * 60_000).toISOString(), requestId: 'r-1',
    message: { id: 'm-1', model: 'claude-test-5', content: [], usage: { input_tokens: 10, cache_read_input_tokens: 1000, cache_creation_input_tokens: 50, output_tokens: 7 } } })}\n`);
  const child = await f.start([engineScript, 'run']);
  const runtime = await readServiceRuntime(f.env);
  const folder = path.join(f.env.XDG_CONFIG_HOME, 'asb', 'usage', 'backups');
  const response = await fetch(`http://127.0.0.1:${runtime.port}/api/usage/backup`, { headers: { 'X-ASB-Source-Token': runtime.sourceToken } });
  assert.equal(response.status, 200);
  const status = await response.json();
  assert.deepEqual([status.path, status.defaultPath, status.enabled, status.files], [folder, folder, true, []]);
  const out = [];
  const err = [];
  assert.equal(await usage(['backup', 'now'], { env: f.env, print: (line) => out.push(line), printError: (line) => err.push(line) }), 0, err.join('\n'));
  const files = await readdir(folder);
  assert.equal(files.length, 1);
  assert.match(files[0], /^asb-usage-[A-Za-z0-9][A-Za-z0-9._-]{0,31}-[0-9a-f]{8}-\d{4}-\d{2}-\d{2}\.json$/);
  assert.deepEqual(out, [`Saved the usage of 1 machine (1 hour) to ${path.join(folder, files[0])}.`]);
  if (process.platform !== 'win32') assert.equal((await stat(path.join(folder, files[0]))).mode & 0o777, 0o600);
  assert.match(await readFile(engineScript, 'utf8'), /usageBackupFile: usageBackupPath\(env, platform\)/);
  assert.match(await readFile(new URL('../src/switchboard.mjs', import.meta.url), 'utf8'), /members: group \? \(\) => group\.activity\('all'\) : null/);
  child.kill('SIGTERM');
  assert.equal((await child.closed)[0], 0, child.errors);
});

test('the engine reads an exported build and safely ignores a checkout, bad data, or a missing file', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-build-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const file = path.join(home, 'build.txt');
  const empty = { asbBuild: '', asbBuildAtMs: 0 };
  assert.deepEqual(readAsbBuild(file), empty);
  for (const text of ['$Format:%H %ct$\n', 'bad\n', `${'A'.repeat(40)} 123\n`, `${'a'.repeat(40)} 1234567890123\n`, `${'a'.repeat(40)} 123\n\n`]) {
    await writeFile(file, text);
    assert.deepEqual(readAsbBuild(file), empty, text);
  }
  for (const ending of ['', '\n']) {
    await writeFile(file, `${'a'.repeat(40)} 1762344344${ending}`);
    assert.deepEqual(readAsbBuild(file), { asbBuild: 'a'.repeat(40), asbBuildAtMs: 1762344344000 });
  }
  assert.deepEqual(readAsbBuild(home), empty);
});

// Made-up data only: the real engine with the phone text switch saved on at start, then off and on through the PC route.
test('the engine sends questionText with text=1 only while the phone text switch is on', { timeout: 90_000 }, async (t) => {
  const f = await fixture(t);
  for (const name of ['pw-play', 'paplay', 'canberra-gtk-play', 'aplay', 'ffplay', 'play', 'mpv', 'gst-play-1.0']) {
    await writeFile(path.join(f.home, 'bin', name), '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  }
  const nowMs = Date.now();
  const id = 'cccccccc-dddd-4eee-8fff-000000000001';
  const question = 'Synthetic question: blue or green?';
  const project = path.join(f.home, '.claude', 'projects', 'synthetic-project');
  await mkdir(project, { recursive: true });
  const iso = (offset) => new Date(nowMs + offset).toISOString();
  await writeFile(path.join(project, `${id}.jsonl`), [
    { type: 'user', timestamp: iso(-60_000), sessionId: id, cwd: '/work/synthetic', entrypoint: 'cli', message: { role: 'user', content: 'Synthetic task' } },
    { type: 'assistant', timestamp: iso(-30_000), message: { role: 'assistant', content: [{ type: 'tool_use', id: 'ask-1', name: 'AskUserQuestion',
      input: { questions: [{ question }] } }] } },
  ].map((record) => JSON.stringify(record)).join('\n') + '\n');
  const sessions = path.join(f.env.XDG_CONFIG_HOME, 'Claude', 'claude-code-sessions', 'account-1', 'org-1');
  await mkdir(sessions, { recursive: true });
  await writeFile(path.join(sessions, 'local_00000000-0000-4000-8000-000000000001.json'), JSON.stringify({
    sessionId: 'local_00000000-0000-4000-8000-000000000001', cliSessionId: id, cwd: '/work/synthetic', title: 'Synthetic chat',
    createdAt: nowMs - 120_000, lastActivityAt: nowMs }));
  const phone = path.join(f.env.XDG_CONFIG_HOME, 'asb', 'phone.json');
  await mkdir(path.dirname(phone), { recursive: true });
  await writeFile(phone, JSON.stringify({ schema: 2, enabled: false, bindAddresses: [], port: 4630, devices: [], sendText: true }), { mode: 0o600 });
  const child = await f.start([engineScript, 'run'], { CLAUDE_APP_DIR: '', CLAUDE_CONFIG_DIR: '', CLAUDE_CODE_CONFIG_DIR: '' });
  const runtime = await readServiceRuntime(f.env);
  const base = `http://127.0.0.1:${runtime.port}`;
  const rows = async (query) => (await (await fetch(`${base}/api/dashboard${query}`)).json()).threads;
  const texts = async () => (await rows('?text=1')).map((row) => row.questionText).filter(Boolean);
  const until = async (check) => {
    for (let index = 0; index < 40; index += 1) {
      if (await check()) return true;
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
    return false;
  };
  const plainHasNone = async () => (await rows('')).every((row) => !('questionText' in row));
  assert.equal(await until(async () => (await texts()).includes(question)), true, child.errors);
  assert.equal(await plainHasNone(), true);
  const headers = { origin: base, 'content-type': 'application/json', 'X-ASB-Source-Token': runtime.sourceToken };
  const save = (sendText) => fetch(`${base}/api/phone/settings`, { method: 'POST', headers,
    body: JSON.stringify({ enabled: false, bindAddresses: [], port: 4630, sendText }) });
  const off = await save(false);
  assert.deepEqual([off.status, (await off.json()).sendText], [200, false]);
  assert.deepEqual(await texts(), []);
  assert.deepEqual(Object.keys(JSON.parse(await readFile(phone, 'utf8'))).sort(), ['bindAddresses', 'devices', 'enabled', 'port', 'schema']);
  assert.equal(await plainHasNone(), true);
  assert.equal((await save(true)).status, 200);
  assert.equal(await until(async () => (await texts()).includes(question)), true);
  assert.equal(await plainHasNone(), true);
});
