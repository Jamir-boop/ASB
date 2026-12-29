// Generates engine-process.json: whole lives of the engine, the launcher, and their commands in ASB 1.26.0. Each case is a list of steps;
// `tests/process/oracle.rs` runs the same steps with the Rust `asb` and compares what came out.
// Usage: ASB_BASELINE=<baseline> node make-engine-process.mjs [name] > engine-process.json   (Node.js 24; Linux only)
// Only temporary folders, free loopback ports, and the made-up programs of engine-process-fake.sh.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { cp, lstat, mkdir, mkdtemp, readdir, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const BASELINE = process.env.ASB_BASELINE;
if (!BASELINE) throw new Error('ASB_BASELINE is required.');
const FAKE = fileURLToPath(new URL('./engine-process-fake.sh', import.meta.url));
const GOOD = '{"python":"3.13.5","gi":"3.50.0","gtk":[4,18,6],"adw":[1,7,6],"glib":[2,84,4],"trayHost":true}';
const OLD = '{"python":"3.13.5","gi":"3.50.0","gtk":[4,8,3],"adw":[1,2,2],"glib":[2,84,4],"trayHost":true}';
const NONE = '{"python":"3.13.5","gi":null,"gtk":null,"adw":null,"glib":null,"trayHost":null}';
const BUS = { DBUS_SESSION_BUS_ADDRESS: 'unix:path=/nonexistent' };
const TOKEN = 'a'.repeat(64);
const record = (pid, port = '<port>') => `{"schema":1,"pid":${pid},"port":${port},"sourceToken":"${TOKEN}"}\n`;

// The steps. `run` starts `<package>/scripts/asb <args>` with the name `id`, and waits until it is `ready` (the engine line on stdout), until it
// `answers`, until a line of a made-up program (`log: ...`) is there, or until its end (no `until`).
const run = (id, args, more = {}) => ({ do: 'run', id, args: args.split(' ').filter(Boolean), ...more });
const engine = (more = {}) => run('engine', 'engine run', { until: 'ready', ...more });
const signal = (id, name, more = {}) => ({ do: 'signal', id, signal: name, ...more });
const exit = (id) => ({ do: 'exit', id });
const log = (text) => ({ do: 'log', text });
const file = (name, text, mode = 0o600, folder = 0o700) => ({ do: 'file', file: name, text, mode, folder });
const files = { do: 'files' };
const quit = { do: 'request', route: '/api/engine/stop', body: '{}' };
const CHAT = '{"type":"user","timestamp":"<now>","sessionId":"first","cwd":"/work","entrypoint":"cli","message":{"role":"user","content":"Made-up prompt"}}\n'
  + '{"type":"assistant","timestamp":"<now>","sessionId":"first","message":{"role":"assistant","stop_reason":"end_turn","content":"Done."}}\n';
// One signal, then the other kind two times: 1.26.0 takes the first of each kind, and the third one ends the process.
const threeSignals = (id, first, then, between = []) => [signal(id, first, { until: 'handled' }), ...between, signal(id, then, { until: 'handled' }), signal(id, then), exit(id)];
const ORDERS = [['SIGTERM', 'SIGINT'], ['SIGINT', 'SIGTERM']];
// A full pipe on stdout that nobody reads: a program that wrote to it does not end by itself.
const UNREAD = 'mkfifo unread; exec 3<>unread; dd if=/dev/zero of=unread oflag=nonblock bs=4096 count=1024 2>/dev/null; rm unread;';
const cases = [
  ['run and SIGTERM', {}, [engine(), files, signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['run and SIGINT', {}, [engine(), signal('engine', 'SIGINT'), exit('engine'), files]],
  ['service run and SIGTERM', {}, [run('engine', 'service run', { until: 'ready' }), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a stop request writes the quit marker', {}, [engine(), quit, exit('engine'), files]],
  ['two stop requests', {}, [engine(), quit, { ...quit, may: 'fail' }, exit('engine'), files]],
  ['a quit marker that cannot be written', {}, [{ do: 'folder', file: 'run/asb/stopped.json/keep', mode: 0o700 }, engine(), quit, exit('engine'), files]],
  ['start, status, start, and stop of a detached engine', {}, [run('start', 'engine start'), run('status', 'engine status'), run('again', 'engine start'), files,
    run('stop', 'engine stop'), run('gone', 'engine status'), run('nothing', 'engine stop'), files]],
  ['the status names the user service', {}, [engine(), run('status', 'engine status', { env: { FAKE_MAIN_PID: '<engine>' } }), signal('engine', 'SIGTERM'), exit('engine')]],
  ['the next detached engine keeps the log of the last one', {}, [run('start', 'engine start'), run('stop', 'engine stop'), run('start again', 'engine start'), run('stop again', 'engine stop'), files,
    { do: 'text', file: 'state/asb/engine.log' }, { do: 'text', file: 'state/asb/engine.log.1' }]],
  ['the log of a detached engine on a full disk', {}, [{ do: 'folder', file: 'state/asb/engine.log.1/keep', mode: 0o700 }, { do: 'link', file: 'state/asb/engine.log', to: '/dev/full' },
    run('start', 'engine start'), run('stop', 'engine stop'), files]],
  ['a second engine', {}, [engine(), run('second', 'engine run', { port: 'other' }), files, signal('engine', 'SIGTERM'), exit('engine')]],
  ['a stale record', {}, [file('run/asb/service.json', record(2147483647)), engine(), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a record of a process that is no engine', {}, [file('run/asb/service.json', record('<test>')), run('engine', 'engine run'), run('status', 'engine status'), files]],
  ['a damaged record', {}, [file('run/asb/service.json', '{'), run('engine', 'engine run'), run('status', 'engine status'), run('stop', 'engine stop'), files, { do: 'text', file: 'run/asb/service.json' }]],
  ['a record with an extra key', {}, [file('run/asb/service.json', record(2147483647).replace('{', '{"x":1,')), run('engine', 'engine run'), files]],
  ['a record that others can read', {}, [file('run/asb/service.json', record(2147483647), 0o644), run('engine', 'engine run'), files]],
  ['a record in an open folder', {}, [file('run/asb/service.json', record(2147483647), 0o600, 0o755), run('engine', 'engine run'), files]],
  ['an open runtime folder with no record', {}, [{ do: 'folder', file: 'run/asb', mode: 0o755 }, engine(), files, signal('engine', 'SIGTERM'), exit('engine')]],
  ['a linked record', {}, [file('other.json', record(2147483647)), { do: 'folder', file: 'run/asb', mode: 0o700 }, { do: 'link', file: 'run/asb/service.json', to: '<home>/other.json' },
    run('engine', 'engine run'), files]],
  ['no runtime folder', { XDG_RUNTIME_DIR: '<home>/missing' }, [run('engine', 'engine run'), run('service', 'service run'), files]],
  ['a relative runtime folder', { XDG_RUNTIME_DIR: 'relative' }, [engine(), files, run('status', 'engine status'), run('stop', 'engine stop'), exit('engine'), files]],
  ['a linked state folder with no runtime folder', { XDG_RUNTIME_DIR: '' }, [{ do: 'folder', file: 'elsewhere', mode: 0o700 }, { do: 'folder', file: 'state', mode: 0o700 }, { do: 'link', file: 'state/asb', to: '<home>/elsewhere' },
    run('engine', 'engine run'), files]],
  ['a port in use', {}, [{ do: 'listen' }, run('engine', 'engine run'), run('service', 'service run'), files]],
  ...['', '0', '65536', 'abc', '80.5'].map((PORT) => [`the port ${PORT}`, { PORT }, [run('engine', 'engine run'), files]]),
  ['a port with spaces', {}, [engine({ env: { PORT: ' <port> ' } }), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a closed stdout', {}, [engine({ until: 'answers', stdout: 'closed' }), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a full disk for stdout', {}, [engine({ until: 'answers', stdout: 'full' }), quit, exit('engine')]],
  ['a full disk for stderr', { ...BUS, FAKE_PROBE: NONE }, [engine({ stderr: 'full' }), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a second SIGTERM ends the engine by the signal', { ...BUS, FAKE_PROBE_SLEEP: '3' }, [engine({ until: 'probe: record' }), signal('engine', 'SIGTERM', { until: 'handled' }), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a second SIGINT ends the engine by the signal', { ...BUS, FAKE_PROBE_SLEEP: '3' }, [engine({ until: 'probe: record' }), signal('engine', 'SIGINT', { until: 'handled' }), signal('engine', 'SIGINT'), exit('engine')]],
  ['SIGINT after SIGTERM', { ...BUS, FAKE_PROBE_SLEEP: '1' }, [engine({ until: 'probe: record' }), signal('engine', 'SIGTERM', { until: 'handled' }), signal('engine', 'SIGINT'), exit('engine'), files]],
  ['a stop during the probe starts no tray', { ...BUS, FAKE_PROBE_SLEEP: '1' }, [engine({ until: 'probe: record' }), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a stop during a probe without GLib still names it', { ...BUS, FAKE_PROBE_SLEEP: '1', FAKE_PROBE: NONE }, [engine({ until: 'probe: record' }), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a tray', BUS, [engine(), log('tray: board'), signal('engine', 'SIGTERM'), exit('engine'), log('tray: end')]],
  ['a tray with an installed launcher and ASB_BOARD of the user', { ...BUS, ASB_INSTALLED_LAUNCHER: '/opt/asb/bin/asb', ASB_BOARD: '0' }, [engine(), log('tray: board'), quit, exit('engine'), log('tray: end')]],
  ['a tray with own glibc settings of the user', { ...BUS, MALLOC_ARENA_MAX: '8', MALLOC_TRIM_THRESHOLD_: '' }, [engine(), log('tray: board'), quit, exit('engine'), log('tray: end')]],
  ['a tray without the board', { ...BUS, FAKE_PROBE: OLD }, [engine(), log('tray: board'), signal('engine', 'SIGTERM'), exit('engine'), log('tray: end')]],
  ['no GLib', { ...BUS, FAKE_PROBE: NONE }, [engine(), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a probe that fails', { ...BUS, FAKE_PROBE_CODE: '1' }, [engine(), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a probe with no JSON', { ...BUS, FAKE_PROBE: 'Traceback' }, [engine(), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a probe that needs more than 5 s', { ...BUS, FAKE_PROBE_SLEEP: '7' }, [engine(), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a tray that fails', { ...BUS, FAKE_TRAY: 'exit3' }, [engine(), { do: 'stderr', id: 'engine', text: 'exit code' }, signal('engine', 'SIGTERM'), exit('engine')]],
  ['a tray that a signal ends', { ...BUS, FAKE_TRAY: 'kill' }, [engine(), { do: 'stderr', id: 'engine', text: 'exit code' }, signal('engine', 'SIGTERM'), exit('engine')]],
  ['a tray that ends', { ...BUS, FAKE_TRAY: 'exit0' }, [engine(), log('tray: board'), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a tray program that goes away after its probe', { ...BUS, FAKE_PROBE_REMOVES: '1' }, [engine({ stderr: 'stdout' }), signal('engine', 'SIGTERM'), exit('engine')]],
  ['ASB_TRAY=0', { ...BUS, ASB_TRAY: '0' }, [engine(), signal('engine', 'SIGTERM'), exit('engine')]],
  ['another record at the stop stays', {}, [engine(), file('run/asb/service.json', record(2147483647)), signal('engine', 'SIGTERM'), exit('engine'), files, { do: 'text', file: 'run/asb/service.json' }]],
  ['phone access that cannot start', {}, [file('config/asb/phone.json', '{"schema":1,"enabled":true,"bindAddress":"203.0.113.1","port":4630,"devices":[]}'), engine(), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a program that the engine opens has no glibc settings of ASB', { MALLOC_ARENA_MAX: '8' }, [{ do: 'folder', file: 'config/Claude', mode: 0o700 },
    file('claude/projects/project/11111111-2222-4333-8444-555555555555.jsonl', CHAT.replace('"/work"', '"<home>"').replaceAll('"first"', '"11111111-2222-4333-8444-555555555555"')),
    engine(), { do: 'request', route: '/api/dashboard?force=1' }, { do: 'request', route: '/api/threads/cli%3A11111111-2222-4333-8444-555555555555/open', body: '{"via":"resume"}' },
    log('kitty: '), signal('engine', 'SIGTERM'), exit('engine')]],
  ['a scan and a restart keep the reader positions', {}, [
    file('claude/projects/project/first.jsonl', CHAT),
    engine(), { do: 'request', route: '/api/dashboard?force=1' }, signal('engine', 'SIGTERM'), exit('engine'), { do: 'files', all: true },
    engine(), { do: 'request', route: '/api/dashboard?force=1' }, quit, exit('engine'), { do: 'files', all: true }]],
  ['a user service that does not answer', { FAKE_ENABLED: '1' }, [run('start', 'engine start'), files]],
  ['a user service that does not start', { FAKE_ENABLED: '1', FAKE_START_FAILS: '1' }, [run('start', 'engine start'), files]],
  ['a user service whose launcher is gone', { FAKE_ENABLED: '1', FAKE_CONDITION: 'no' }, [run('start', 'engine start'), run('stop', 'engine stop'), files]],
  ['a detached engine that cannot start', {}, [file('run/asb/service.json', '{'), run('start', 'engine start'), { do: 'text', file: 'state/asb/engine.log' }]],
  ['a state folder that is a file', {}, [file('state', 'x', 0o600), run('start', 'engine start'), files]],
  ['words that are no command', {}, ['engine', 'engine restart', 'engine run --extra', 'engine install', 'service', 'service bogus', 'usage', 'bogus', '--help', '-h', 'servce install', 'usage export <home>/x']
    .map((words) => run(words, words.replace('<home>/', ''))).concat(files)],
  ['a HOME that is too long', { HOME: `/${'h'.repeat(5000)}` }, ['engine', 'engine run', 'service status', 'usage', 'usage backup', 'bogus', ''].map((words) => run(words || 'board', words))],
  ['the board gets the address of a new engine and ends', { FAKE_BOARD: 'exit0' }, [run('board', ''), run('stop', 'engine stop'), files]],
  ['a board that fails', { FAKE_BOARD: 'exit3', ASB_SYSTEM_INSTALL: '1' }, [run('board', ''), run('stop', 'engine stop'), files]],
  ['a board that a signal ends', { FAKE_BOARD: 'kill', ASB_SYSTEM_INSTALL: '1' }, [run('board', ''), run('stop', 'engine stop'), files]],
  ['a board that ends before the engine is ready', { FAKE_BOARD: 'early4', ASB_SYSTEM_INSTALL: '1' }, [run('board', ''), run('stop', 'engine stop'), files]],
  ['a kept board check', { FAKE_BOARD: 'exit0', ASB_SYSTEM_INSTALL: '1' }, [run('board', ''), run('again', ''), run('failed', '', { env: { FAKE_BOARD: 'exit1' } }), run('last', ''), run('stop', 'engine stop'), files]],
  ['a system without the board', { FAKE_PROBE: OLD }, [run('board', ''), run('stop', 'engine stop'), files]],
  ['a system without GTK', { FAKE_PROBE: NONE }, [run('board', ''), run('stop', 'engine stop'), files]],
  ['SIGTERM ends the board of the launcher', { ASB_SYSTEM_INSTALL: '1' }, [run('board', '', { until: 'board: line' }), signal('board', 'SIGTERM'), exit('board'), run('stop', 'engine stop'), files]],
  ['SIGINT ends the board of the launcher', { ASB_SYSTEM_INSTALL: '1' }, [run('board', '', { until: 'board: line' }), signal('board', 'SIGINT'), exit('board'), run('stop', 'engine stop')]],
  ...ORDERS.flatMap(([first, then]) => [
    [`${first} and two ${then} during the start of the user service`, { FAKE_ENABLED: '1', FAKE_START_SLEEP: '8', FAKE_PROBE: OLD, ASB_SYSTEM_INSTALL: '1' },
      [run('board', '', { until: 'systemctl: --user start' }), log('probe: end'), ...threeSignals('board', first, then)]],
    [`${first} and two ${then} during the board check`, { FAKE_ENABLED: '1', FAKE_PROBE_SLEEP: '4', ASB_SYSTEM_INSTALL: '1' },
      [run('board', '', { until: 'probe: record' }), log('systemctl: --user show'), ...threeSignals('board', first, then), log('probe: end')]],
    [`${first} and two ${then} with a board that does not end`, { FAKE_BOARD: 'stubborn', ASB_SYSTEM_INSTALL: '1' },
      [run('board', '', { until: 'board: line' }), ...threeSignals('board', first, then, [log('board: term')]), run('stop', 'engine stop'), files]],
    [`two ${first} during the board check after a failed engine start`, { FAKE_ENABLED: '1', FAKE_START_FAILS: '1', FAKE_PROBE_SLEEP: '4', ASB_SYSTEM_INSTALL: '1' },
      [run('board', '', { until: 'probe: record' }), { do: 'stderr', id: 'board', text: 'ASB cannot start' }, signal('board', first, { until: 'handled' }), signal('board', first), exit('board'), log('probe: end')]],
  ]),
  ...[...ORDERS, ['SIGTERM', 'SIGTERM'], ['SIGINT', 'SIGINT']].map(([first, then]) => [`${first} and ${then} after the end of the board while nobody reads stdout`, { FAKE_BOARD: 'exit0', ASB_SYSTEM_INSTALL: '1' },
    [engine(), run('board', '', { until: 'board: line', stdout: 'unread' }), { do: 'alone', id: 'board' }, ...(first === then ? [signal('board', first, { until: 'handled' }), signal('board', then), exit('board')] : threeSignals('board', first, then)),
      signal('engine', 'SIGTERM'), exit('engine')]]),
  ['an engine that cannot start ends its board', { ASB_SYSTEM_INSTALL: '1' }, [file('run/asb/service.json', '{'), run('board', '')]],
  ['a running engine without a board', { FAKE_BOARD: 'exit0', ASB_SYSTEM_INSTALL: '1', ASB_OPEN_WINDOW: 'messages' }, [engine(), run('board', ''), signal('engine', 'SIGTERM'), exit('engine')]],
  ['the follow mode', {}, [engine(), run('alive', '--follow', { stdin: '{"pid":<engine>,"token":"x"}\n' }), run('bad', '--follow', { stdin: '{"pid":0}\n' }), run('moved', '--follow', { stdin: '{"pid":2147483647,"token":"x"}\n' }),
    signal('engine', 'SIGTERM'), exit('engine')]],
  ['the follow mode after a stop request', {}, [engine(), { do: 'token' }, quit, exit('engine'), run('quit', '--follow', { stdin: '{"pid":2147483647,"token":"<token>"}\n' })]],
  ['a cleanup that fails', { ASB_TEST_REMOVAL: 'fail' }, [engine(), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a cleanup that never ends', { ASB_TEST_REMOVAL: 'hang' }, [engine(), signal('engine', 'SIGTERM'), exit('engine'), files]],
  ['a cleanup that never ends after a stop request', { ASB_TEST_REMOVAL: 'hang' }, [engine(), quit, exit('engine')]],
];

// The preload of the last cases: the removal of the runtime record fails, or never ends. The Rust test starts an engine with another removal.
const PRELOAD = `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
const remove = fs.promises.rm;
fs.promises.rm = (file, ...rest) => !String(file).endsWith('/service.json') ? remove(file, ...rest)
  : process.env.ASB_TEST_REMOVAL === 'hang' ? new Promise(() => {}) : Promise.reject(new Error('Made-up removal failure'));
syncBuiltinESMExports();
`;
// The texts that 2.0.0 changes on purpose: C-01 point 1, C-10 point 3, C-14 point 3; and the program of the tray (R-15).
const CHANGED = [[/tray icon: spawn <root>\/bin\/python/g, 'tray icon: spawn <package>/bin/asb-tray'], [/no Python 3 with PyGObject was found/g, 'GLib was not found'], [/older than 4\.12/g, 'older than 4.14'], [/older than 1\.4\./g, 'older than 1.5.'],
  [/PyGObject is not installed\./g, 'GTK 4 is not installed. Libadwaita is not installed.'],
  [/Pending cleanup step: manifest removal\. Open resources: [^\n]*\./g, 'Pending cleanup step: manifest removal. Open resources: runtime file, message relay, machine links, phone access, server.']];

const freePort = async () => {
  const server = net.createServer().listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();
  server.close();
  await once(server, 'close');
  return port;
};
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(name, check) {
  for (const end = Date.now() + 30_000; Date.now() < end; await sleep(10)) { const value = await check(); if (value) return value; }
  throw new Error(`It did not come: ${name}`);
}
const readText = (name) => readFile(name, 'utf8').catch(() => '');

async function runCase([name, env, steps], root) {
  const home = path.join(root, 'h');
  await mkdir(path.join(home, 'run'), { recursive: true, mode: 0o700 });
  await mkdir(path.join(root, 'bin'));
  for (const program of ['python', 'systemctl', 'kitty', 'claude']) await cp(FAKE, path.join(root, 'bin', program));
  await writeFile(path.join(root, 'preload.mjs'), PRELOAD);
  const port = await freePort();
  const processes = new Map(), results = [], servers = [];
  let token = '';
  const fakeLog = path.join(root, 'fake.log');
  const fill = (text) => text.replaceAll('<home>', home).replaceAll('<port>', port).replaceAll('<test>', process.pid).replaceAll('<token>', token)
    .replaceAll('<now>', new Date(Date.now() - 60_000).toISOString())
    .replaceAll('<engine>', () => engineRecord?.pid ?? processes.get('engine').child.pid);
  let engineRecord = null;
  const base = { HOME: home, PATH: `${root}/bin:/usr/bin:/bin`, XDG_RUNTIME_DIR: `${home}/run`, XDG_CONFIG_HOME: `${home}/config`, XDG_STATE_HOME: `${home}/state`,
    XDG_CACHE_HOME: `${home}/cache`, XDG_DATA_HOME: `${home}/data`, CLAUDE_CONFIG_DIR: `${home}/claude`, PORT: port, FAKE_LOG: fakeLog, FAKE_PROBE: GOOD,
    ASB_NODE: process.execPath, ASB_PYTHON: `${root}/bin/python`, TZ: 'UTC', LANG: 'C' };
  const all = (extra = {}) => Object.fromEntries(Object.entries({ ...base, ...env, ...extra }).map(([key, value]) => [key, fill(String(value))]));
  const readRecord = async () => JSON.parse(await readText(path.join(env.XDG_RUNTIME_DIR === 'relative' ? `${home}/state/asb/run` : `${home}/run/asb`, 'service.json')) || 'null');
  const clean = (text) => CHANGED.reduce((value, [from, to]) => value.replace(from, to), text.replaceAll(BASELINE, '<package>').replaceAll(root, '<root>')
    .replaceAll(String(port), '<port>').replace(/PID [0-9]+/g, 'PID <pid>').replace(/\.[0-9a-f]{12}\.tmp/g, '.<random>.tmp').replace(/"token":"[0-9a-f]{64}","pid":[0-9]+/g, '"token":"<token>","pid":<pid>'));
  const ends = async (item) => { const [code, signalName] = await item.closed; return { id: item.id, code, signal: signalName, stdout: clean(item.stdout), stderr: clean(item.stderr) }; };
  try {
    for (const step of steps) {
      if (step.do === 'run') {
        const extra = { ...step.env, ...(step.port ? { PORT: await freePort() } : {}), ...(env.ASB_TEST_REMOVAL ? { NODE_OPTIONS: `--import=${root}/preload.mjs` } : {}) };
        const line = [step.stdout === 'unread' ? UNREAD : '', 'exec "$0" "$@"', step.stdout === 'closed' ? '>&-' : step.stdout === 'full' ? '>/dev/full' : step.stdout === 'unread' ? '>&3 3>&-' : '', step.stderr === 'full' ? '2>/dev/full' : step.stderr === 'stdout' ? '2>&1' : ''].join(' ');
        const child = spawn('/bin/sh', ['-c', line, ...(step.args[0] === '--follow' ? [process.execPath, path.join(BASELINE, 'scripts/asb-desktop.mjs')] : [path.join(BASELINE, 'scripts/asb')]), ...step.args], { cwd: home, env: all(extra), stdio: 'pipe' });
        const item = { id: step.id, child, stdout: '', stderr: '', closed: once(child, 'close') };
        processes.set(step.id, item);
        child.stdout.on('data', (data) => { item.stdout += data; });
        child.stderr.on('data', (data) => { item.stderr += data; });
        child.stdin.on('error', () => {});
        child.stdin.end(fill(step.stdin ?? ''));
        if (!step.until) results.push(await ends(item));
        else if (step.until === 'ready') await until(`${name}: ${step.id}`, () => item.stdout.includes('ASB service: ') || child.exitCode !== null);
        else if (step.until === 'answers') await until(`${name}: ${step.id}`, async () => (engineRecord = await readRecord().catch(() => null)));
        else await until(`${name}: ${step.until}`, async () => (await readText(fakeLog)).includes(step.until));
      } else if (step.do === 'signal') {
        processes.get(step.id).child.kill(step.signal);
        // `once` is over when the caught signals of the process no longer have this one.
        const bit = step.signal === 'SIGTERM' ? 0x4000n : 0x2n;
        if (step.until) await until('handled', async () => !(BigInt(`0x${/SigCgt:\s*(\w+)/.exec(await readFile(`/proc/${processes.get(step.id).child.pid}/status`, 'utf8'))[1]}`) & bit));
      } else if (step.do === 'exit') results.push(await ends(processes.get(step.id)));
      else if (step.do === 'log') await until(step.text, async () => (await readText(fakeLog)).includes(step.text));
      else if (step.do === 'stderr') await until(step.text, () => processes.get(step.id).stderr.includes(step.text));
      else if (step.do === 'alone') await until('the end of each child', async () => {
        const { pid } = processes.get(step.id).child;
        return (await Promise.all((await readdir(`/proc/${pid}/task`)).map((thread) => readText(`/proc/${pid}/task/${thread}/children`)))).join('') === '';
      });
      else if (step.do === 'token') ({ sourceToken: token } = await readRecord());
      else if (step.do === 'request') {
        const { sourceToken } = await readRecord() ?? {};
        const origin = `http://127.0.0.1:${port}`;
        const reply = await fetch(`${origin}${step.route}`, { method: step.body ? 'POST' : 'GET', body: step.body,
          headers: { origin, 'X-ASB-Source-Token': sourceToken, ...(step.body ? { 'content-type': 'application/json' } : {}) } }).catch((error) => { if (step.may !== 'fail') throw error; });
        if (step.may !== 'fail') results.push({ route: step.route, status: reply.status });
        await reply?.text().catch(() => '');
      } else if (step.do === 'file') {
        const target = path.join(home, step.file);
        await mkdir(path.dirname(target), { recursive: true, mode: step.folder });
        await writeFile(target, fill(step.text), { mode: step.mode });
      } else if (step.do === 'folder') await mkdir(path.join(home, step.file), { recursive: true, mode: step.mode });
      else if (step.do === 'link') await symlink(fill(step.to), path.join(home, step.file));
      else if (step.do === 'listen') { const server = net.createServer().listen(port, '127.0.0.1'); await once(server, 'listening'); servers.push(server); }
      else if (step.do === 'text') results.push({ file: step.file, text: clean(await readText(path.join(home, step.file))) });
      else if (step.do === 'files') results.push({ files: await listFiles(home, step.all) });
      else throw new Error(step.do);
    }
  } finally {
    for (const { child } of processes.values()) if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    for (const server of servers) server.close();
  }
  // The programs of one role in their order; two roles can run at the same time.
  const programs = {};
  for (const line of clean(await readText(fakeLog)).split('\n').filter(Boolean)) (programs[line.split(':')[0]] ??= []).push(line.slice(line.indexOf(':') + 2));
  return { name, env, steps, results, programs };
}

// The files that a scan or a clock makes at its own time; only a case with `all` waits for them. The generator drops them, and the test too.
const LATE = /^(cache\/?|config\/asb\/usage|state(\/asb)?$|state\/asb\/(last-list\.json|pending|usage|reader))/;
async function listFiles(home, all) {
  const list = [];
  const walk = async (folder) => {
    for (const name of (await readdir(path.join(home, folder))).sort()) {
      const file = folder ? `${folder}/${name}` : name;
      const info = await lstat(path.join(home, file));
      if (all || !LATE.test(file)) list.push(`${file} ${info.isSymbolicLink() ? 'link' : (info.mode & 0o7777).toString(8)}`);
      if (info.isDirectory()) await walk(file);
    }
  };
  await walk('');
  return list;
}

process.umask(0o022);
const wanted = cases.filter(([name]) => !process.argv[2] || name.includes(process.argv[2]));
const done = new Array(wanted.length);
let next = 0;
const folder = await mkdtemp(path.join(process.env.TMPDIR || '/tmp', 'asb-oracle-3a2-'));
await Promise.all(Array.from({ length: 4 }, async () => {
  while (next < wanted.length) {
    const index = next++;
    const root = path.join(folder, `c${index}`);
    await mkdir(root);
    done[index] = await runCase(wanted[index], root);
  }
})).finally(() => rm(folder, { recursive: true, force: true }));
process.stdout.write(`[\n${done.map((item) => JSON.stringify(item)).join(',\n')}\n]\n`);
