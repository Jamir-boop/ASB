// Generates package-update.json: 500 random stories of the updater of 1.26.0 (`runUpdate` of `scripts/asb-update.mjs`) with a made-up clock, `/proc`,
// programs, and engine, and one story for each entry of an install folder that `cp` does not copy. `tests/updater/oracle.rs` plays the same stories with the port, with the process names of 1.26.0 and with the ones of 2.x.
// Usage: ASB_BASELINE=<baseline> [SEED=n] [COUNT=n] node make-package-update.mjs > package-update.json
// Hard limits: temporary folders only. No program starts, and no process gets a signal: `execFile`, `spawn`, and `kill` are functions of the story.

import { execFileSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const BASELINE = process.env.ASB_BASELINE;
if (!BASELINE) throw new Error('ASB_BASELINE is required.');
const COUNT = Number(process.env.COUNT ?? 500);
process.umask(0o022);
const HOME = mkdtempSync(path.join(os.tmpdir(), 'asb-update-oracle-'));
process.on('exit', () => rmSync(HOME, { recursive: true, force: true }));
const OWN = { HOME, USERPROFILE: HOME, XDG_CONFIG_HOME: `${HOME}/config`, XDG_STATE_HOME: `${HOME}/state`, XDG_DATA_HOME: `${HOME}/data`, XDG_CACHE_HOME: `${HOME}/cache`,
  XDG_RUNTIME_DIR: `${HOME}/run`, CLAUDE_CONFIG_DIR: `${HOME}/claude`, PATH: `${HOME}/bin` };
const makePipe = (file) => execFileSync('/usr/bin/mkfifo', [file]);
Object.assign(process.env, OWN);
for (const name of Object.keys(OWN)) if (!process.env[name]?.startsWith(HOME)) throw new Error(`${name} is not below the temporary folder.`);
if (os.homedir() !== HOME) throw new Error('The home folder is not the temporary one.');

const { runUpdate, PROCESS_SCRIPT } = await import(pathToFileURL(path.join(BASELINE, 'scripts/asb-update.mjs')));

let rngState = Number(process.env.SEED ?? 30502) >>> 0;
function rand() {
  rngState = (rngState + 0x6D2B79F5) >>> 0;
  let t = Math.imul(rngState ^ (rngState >>> 15), 1 | rngState);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}
const pick = (items) => items[Math.floor(rand() * items.length)];
const chance = (part) => rand() < part;

const OLD = 'a'.repeat(40);
const NEW = 'b'.repeat(40);
const ENGINE_PID = 5_000_077;
// The command lines of one process with the names of 1.26.0 and of 2.x. `<root>` is the install, `<new>` another version of a per-user install.
const LINES = {
  linux: {
    board: ['/usr/bin/python3\0<root>/scripts/asb-board.py\0-\0', '<root>/bin/asb-board\0-\0'],
    tray: ['/usr/bin/python3\0<root>/scripts/asb-tray.py\0', '<root>/bin/asb-tray\0'],
    service: ['/node/bin/node\0--max-semi-space-size=16\0<root>/scripts/asb.mjs\0service\0run\0', '<root>/bin/asb\0service\0run\0'],
    engine: ['/node/bin/node\0<root>/scripts/asb.mjs\0engine\0run\0', '<root>/bin/asb-musl\0engine\0run\0'],
    newEngine: ['node\0<new>/scripts/asb.mjs\0service\0run\0', '<new>/bin/asb\0service\0run\0'],
    relay: ['/bun\0<root>/bridge/dist/relay.js\0', '<root>/bin/asb\0bridge-process\0relay\0'],
    connector: ['node\0<root>/scripts/asb.mjs\0connector\0run\0', '<root>/bin/asb\0connector\0run\0'],
    hook: ['node\0<root>/scripts/asb.mjs\0agent\0claude-wait\0', '<root>/bin/asb\0agent\0claude-wait\0'],
    bridge: ['bun\0<root>/bridge/dist/server.js\0', '<root>/bridge/bin/asb\0codex-mcp\0'],
    updater: ['node\0<update>/x/package/scripts/asb-update.mjs\0{"root":"<root>/x"}\0', '<update>/x/program/1/asb\0asb-update\0{"root":"<root>/x"}\0'],
    otherBoard: ['python3\0/other/scripts/asb-board.py\0-\0', '/other/bin/asb-board\0-\0'],
    otherEngine: ['node\0/other/scripts/asb.mjs\0engine\0run\0', '/other/bin/asb\0engine\0run\0'],
  },
  win32: {
    board: ['python.exe <root>\\scripts\\asb-board.py -', '"<root>\\bin\\asb-board.exe" -'],
    tray: ['powershell.exe -File "<root>\\scripts\\asb-tray.ps1" "C:\\node\\node.exe"', '"<root>\\bin\\asb-tray.exe"'],
    engine: ['node.exe "<root>\\scripts\\asb.mjs" engine run', '"<root>\\bin\\asb.exe" engine run'],
    relay: ['bun.exe <root>\\bridge\\dist\\relay.js', '<root>\\bin\\asb.exe bridge-process relay'],
    opener: ['powershell.exe -File "<root>\\scripts\\asb-tray.ps1" "C:\\node\\node.exe" -Open', '<root>\\bin\\asb-tray.exe -Open '],
    launcher: ['node.exe "<root>\\scripts\\asb.mjs"', '"<root>\\bin\\asb.exe"'],
    follow: ['node.exe <root>\\scripts\\asb-desktop.mjs --follow', '<root>\\bin\\asb.exe --follow'],
    connector: ['node.exe "<root>\\scripts\\asb.mjs" connector run', '"<root>\\bin\\asb.exe" connector run'],
    hook: ['node.exe "<root>\\scripts\\asb.mjs" agent claude-wait', '"<root>\\bin\\asb.exe" agent claude-wait'],
  },
};
const ENGINES = ['service', 'engine', 'newEngine', 'relay', 'tray'];

const STEPS = ['show', 'install-new', 'install-old', 'pack-new', 'pack-old', 'stop', 'start', 'restart', 'engine-install', 'service-stop', 'reset-failed', 'processes', 'taskkill'];
// Milliseconds until something happens, or never.
const delay = (never) => chance(never) ? null : pick([0, 0, 300, 2000, 9900, 10_200, 25_000, 31_000]);

function makeStory() {
  const platform = chance(0.6) ? 'linux' : 'win32';
  const kind = platform === 'win32' || chance(0.35) ? 'npm' : 'user';
  const processes = [];
  for (const name of Object.keys(LINES[platform])) {
    for (let count = chance(name === 'board' ? 0.55 : 0.3) ? (chance(0.1) ? 2 : 1) : 0; count; count -= 1) {
      processes.push({ pid: 5_000_100 + processes.length, name, term: delay(0.25), kill: chance(0.93) ? 0 : null,
        // The stop command of the engine ends these.
        stop: ENGINES.includes(name) ? delay(0.12) : null });
    }
  }
  const steps = {};
  for (const step of STEPS) {
    const fail = chance(step.startsWith('install') ? 0.22 : step === 'processes' ? 0.02 : 0.08) ? pick(['before', 'after']) : '';
    if (fail || chance(0.2)) steps[step] = { fail, ms: pick([0, 0, 400, 7000]), out: pick(['', 'out\n', 'two\nlines\n']), err: pick(['', 'warning\n']) };
  }
  return {
    platform, kind, processes, steps,
    launcher: kind === 'user' && chance(0.97),
    noLauncherFile: chance(0.03),
    mainPid: pick([`${ENGINE_PID}\n`, `${ENGINE_PID}\n`, '0\n', '', '5000078\n']),
    npm: pick(['next', 'next', 'next', 'lib', 'path', 'path', 'none']),
    // What an install changes.
    changes: pick([['build', 'launcher'], ['build', 'launcher'], ['build', 'launcher'], ['build'], ['gone'], ['new'], []]),
    packs: { new: chance(0.95), old: chance(0.95) },
    starts: { new: chance(0.6) ? pick([0, 700, 59_000]) : pick([null, 60_400, 70_000]), old: chance(0.75) ? pick([0, 700, 59_000]) : null },
    replyMs: pick([0, 0, 30, 5000]),
    spawnError: chance(0.08),
  };
}

const real = (world, text) => text.replaceAll('<new>', path.join(path.dirname(world.root), '9.9.9')).replaceAll('<root>', world.root).replaceAll('<update>', world.directory);

async function play(story) {
  const home = mkdtempSync(path.join(HOME, 'story-'));
  const windows = story.platform === 'win32';
  const root = path.join(home, story.kind === 'npm' ? (windows ? 'npm/node_modules/agent-switch-board' : 'npm/lib/node_modules/agent-switch-board') : 'share/asb/releases/1.26.0');
  const directory = path.join(home, 'state', 'update');
  const world = { home, root, directory };
  const launcher = story.launcher ? path.join(home, 'bin', 'asb') : '';
  const folder = path.join(directory, NEW);
  // The updater of 1.26.0 finds its own package with a slash at the end (`source` of `runUpdate`).
  const source = `${path.join(folder, 'package')}/`;
  const procRoot = path.join(home, 'proc');
  for (const item of [source, path.join(procRoot, 'self'), path.join(root, 'src'), path.join(home, 'bin')]) mkdirSync(item, { recursive: true });
  const write = (name, text) => writeFileSync(path.join(root, name), text);
  write('src/build.txt', OLD);
  write('README.md', 'old');
  if (launcher && !story.noLauncherFile) writeFileSync(launcher, 'old launcher');
  const extra = path.join(root, 'x');
  const server = net.createServer();
  if (story.entry === 'pipe') makePipe(extra);
  if (story.entry === 'socket') await new Promise((resolve) => { server.listen(extra, resolve); });
  if (story.entry === 'file') writeFileSync(extra, 'x', { mode: 0 });
  if (story.entry === 'folder' || story.entry === 'names') { mkdirSync(extra); writeFileSync(path.join(extra, 'y'), 'y'); chmodSync(extra, story.entry === 'names' ? 0o400 : 0); }
  if (story.npm === 'path') {
    if (windows) writeFileSync(path.join(home, 'bin', 'npm.cmd'), '');
    else { writeFileSync(path.join(home, 'npm-cli.js'), '', { mode: 0o755 }); symlinkSync('../npm-cli.js', path.join(home, 'bin', 'npm')); }
  }
  const plain = (text) => [[root, '<root>'], [directory, '<update>'], [home, '<home>']].reduce((result, [from, to]) => result.replaceAll(from, to), text.replaceAll('\\', '/'));
  const npmFile = { next: windows ? 'C:/node/node_modules/npm/bin/npm-cli.js' : '/node/bin/node_modules/npm/bin/npm-cli.js',
    lib: windows ? 'C:/lib/node_modules/npm/bin/npm-cli.js' : '/node/lib/node_modules/npm/bin/npm-cli.js',
    path: windows ? '<home>/bin/node_modules/npm/bin/npm-cli.js' : '<home>/npm-cli.js', none: '' }[story.npm];

  let clock = 1_000;
  let build = OLD;
  // The time when the engine of the installed build answers.
  let answersAt = Infinity;
  const live = story.processes.map((item) => ({ ...item, goneAt: Infinity }));
  const alive = () => live.filter((item) => clock < item.goneAt);
  const sync = () => {
    if (windows) return;
    for (const item of live) {
      const place = path.join(procRoot, String(item.pid));
      if (clock >= item.goneAt) rmSync(place, { recursive: true, force: true });
      else if (!existsSync(place)) { mkdirSync(place); writeFileSync(path.join(place, 'cmdline'), real(world, LINES.linux[item.name][0])); }
    }
  };
  const pass = (ms) => { clock += ms; sync(); };
  const end = (pid, force) => {
    const item = live.find((one) => one.pid === pid);
    const wait = force ? item.kill : item.term;
    if (wait !== null) item.goneAt = Math.min(item.goneAt, clock + wait);
    sync();
  };
  const stopEngine = () => {
    answersAt = Infinity;
    for (const item of live) if (item.stop !== null) item.goneAt = Math.min(item.goneAt, clock + item.stop);
    sync();
  };
  const startEngine = () => {
    const wait = story.starts[build === NEW ? 'new' : 'old'];
    if (answersAt === Infinity && wait !== null) answersAt = clock + wait;
  };
  const installed = (isOld) => {
    if (isOld) { build = OLD; write('src/build.txt', OLD); write('README.md', 'old'); if (launcher) writeFileSync(launcher, 'old launcher'); return; }
    if (story.changes.includes('build')) { build = NEW; write('src/build.txt', NEW); }
    if (story.changes.includes('launcher') && launcher) writeFileSync(launcher, 'new launcher');
    if (story.changes.includes('gone')) rmSync(path.join(root, 'README.md'));
    if (story.changes.includes('new')) { build = NEW; write('new.txt', 'new'); }
  };
  sync();

  const calls = [];
  const lines = [];
  const execFile = async (file, args, options) => {
    const line = plain([file, ...args].join(' '));
    const vars = Object.keys(options.env).filter((name) => ['ASB_UPDATE_ROOT', 'XDG_DATA_HOME'].includes(name)).map((name) => `${name}=${plain(options.env[name])}`);
    const isScript = args.includes(PROCESS_SCRIPT);
    const step = isScript ? 'processes' : line.includes('MainPID') ? 'show' : /asb-package\.mjs install$/.test(line) ? (line.includes('/previous/') ? 'install-old' : 'install-new')
      : line.includes(' pack ') ? (line.includes('/previous ') ? 'pack-old' : 'pack-new') : line.includes(' install -g ') ? (line.includes('/old/') ? 'install-old' : 'install-new')
        : line.includes(' stop asb.service') ? 'service-stop' : line.includes('reset-failed') ? 'reset-failed' : line.includes('restart') ? 'restart' : line.startsWith('taskkill') ? 'taskkill'
          : line.endsWith(' engine stop') ? 'stop' : line.endsWith(' engine start') ? 'start' : line.endsWith(' engine install') ? 'engine-install' : 'unknown';
    if (step === 'unknown') throw new Error(`Unknown step: ${line}`);
    // The test checks these three for each call of the port.
    if (options.cwd !== HOME || options.windowsHide !== true || options.maxBuffer !== 16 * 1024 * 1024) throw new Error('Other options.');
    calls.push([step === 'processes' ? 'processes' : line, ...vars, options.timeout].join(' | '));
    const { fail = '', ms = 0, out = '', err = '' } = story.steps[step] ?? {};
    pass(ms);
    const error = Object.assign(new Error(`Command failed: ${step}\nraw text`), { stdout: out, stderr: err });
    if (fail === 'before') throw error;
    let stdout = out;
    if (step === 'show') stdout = story.mainPid;
    if (step === 'processes') stdout = alive().map((item) => `${item.pid} ${real(world, LINES.win32[item.name][0])}\r\n`).join('');
    if (step === 'taskkill') end(Number(args.at(-1)), args.includes('/F'));
    if (step.startsWith('pack-') && story.packs[step.slice(5)]) writeFileSync(path.join(args.at(-1), 'agent-switch-board-1.0.0.tgz'), '');
    if (step === 'install-new') installed(false);
    if (step === 'install-old') installed(true);
    if (step === 'stop' || step === 'service-stop') stopEngine();
    if (step === 'restart') { stopEngine(); startEngine(); }
    if (step === 'start' || step === 'engine-install') startEngine();
    if (fail === 'after') throw error;
    return { stdout, stderr: err };
  };
  const plan = { kind: story.kind, root, launcher, directory, build: NEW, from: OLD, pid: ENGINE_PID };
  const done = await runUpdate(plan, {
    platform: story.platform, env: { PATH: path.join(home, 'bin') }, node: windows ? 'C:\\node\\node.exe' : '/node/bin/node', procRoot, source, execFile,
    log: (text) => lines.push(plain(String(text)).replace(plain(PROCESS_SCRIPT), '<script>').split('\n    at ')[0]),
    exists: async (file) => plain(file) === npmFile,
    now: () => clock, sleep: async (ms) => pass(ms),
    kill: (pid, signal) => { calls.push(`kill ${pid} ${signal}`); end(pid, signal === 'SIGKILL'); },
    spawn: (file, args, options) => {
      const isTray = Boolean(options.env.ASB_TRAY_ARGS);
      calls.push(isTray ? `open ${plain(options.env.ASB_TRAY_ARGS)}` : `open ${plain([file, ...args].join(' '))}`);
      const child = Object.assign(new EventEmitter(), { unref() {} });
      setImmediate(() => { if (story.spawnError) child.emit('error', new Error(`spawn ${file} EACCES`)); else { child.emit('spawn'); child.emit('exit', 0); } });
      return child;
    },
    find: async () => ({ pid: 1, port: 1 }),
    request: async () => { pass(story.replyMs); return { body: { self: { asbBuild: clock >= answersAt ? build : '' } } }; },
  });
  const state = readFileSync(path.join(directory, 'state.json'), 'utf8');
  if (existsSync(folder)) throw new Error('The folder is still there.');
  if (story.entry) chmodSync(extra, 0o700);
  server.close();
  rmSync(home, { recursive: true, force: true });
  return { calls, lines, done, state, clock };
}

const stories = [];
for (let index = 0; index < COUNT; index += 1) {
  const story = makeStory();
  stories.push({ story, result: await play(story) });
}
for (const entry of ['pipe', 'socket', 'file', 'folder', 'names']) {
  const story = { platform: 'linux', kind: 'npm', processes: [{ pid: 5_000_100, name: 'board', term: 0, kill: 0, stop: null }], steps: {}, launcher: false,
    noLauncherFile: false, mainPid: `${ENGINE_PID}\n`, npm: 'next', changes: ['build'], packs: { new: true, old: true }, starts: { new: 0, old: 0 }, replyMs: 0,
    spawnError: false, entry };
  stories.push({ story, result: await play(story) });
}
const count = {};
for (const { result } of stories) { const { error } = JSON.parse(result.state); count[error] = (count[error] ?? 0) + 1; }
console.error(count);

// Real output of the baseline is large in the waits of 60 s, so equal neighbours are one entry with their number.
const short = (items) => items.reduce((list, item) => { if (list.at(-1)?.[0] === item) list.at(-1)[1] += 1; else list.push([item, 1]); return list; }, []).map(([item, times]) => times === 1 ? item : [item, times]);
process.stdout.write(`${JSON.stringify({ lines: LINES, stories: stories.map(({ story, result }) => ({ story, result: { ...result, calls: short(result.calls), lines: short(result.lines) } })) }).replaceAll('},{"story"', '},\n{"story"')}\n`);
