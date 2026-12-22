// The detached updater of the machine group (src/machine-update.mjs). The engine starts this file from the package that it got from a
// member, so it runs outside the install that it replaces. It installs that package, restarts the engine, and opens the board again
// if it was open. When the new engine does not start, it installs a copy of the old ASB again. Its output is in <state dir>/update/update.log.
import { execFile as execFileCallback, spawn as spawnProcess } from 'node:child_process';
import { realpathSync } from 'node:fs';
import { access, cp, mkdir, readdir, readFile, realpath, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { writeUpdateState } from '../src/machine-update.mjs';
import { findExecutable } from '../src/platform-paths.mjs';
import { trayCommand, trayStartArguments } from './asb-engine.mjs';
import { findRunningService, requestInstance } from './asb-instance.mjs';

const BOARD = /asb-board\.py/;
// The engine, its relay, and its Windows tray. A tray script with -Open only opens the board and ends.
const ENGINE = /asb-tray\.ps1(?!.* -Open\s*$)|asb(-engine)?\.mjs"? ((engine|service) )?run|relay\.js/;
// The Windows helpers of a board: the Start menu command, its launcher, and the follow mode. Their working folder can be the npm folder.
const BOARD_HELPER = /asb-tray\.ps1|asb\.mjs"?\s*$|asb-desktop\.mjs/;
// No double quotes: Windows PowerShell 5.1 drops them from -Command.
export const PROCESS_SCRIPT = `Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -and $_.CommandLine.IndexOf($env:ASB_UPDATE_ROOT, [StringComparison]::OrdinalIgnoreCase) -ge 0 } | ForEach-Object { '{0} {1}' -f $_.ProcessId, $_.CommandLine }`;
export const WENT_BACK = 'The new version did not start. This machine uses the old version again.';
export const NOT_BACK = 'The new version did not start, and ASB cannot install the old one again.';
// The sentence that the board shows. The raw error is only in the log.
const step = (text) => Object.assign(new Error(text), { text });

export async function runUpdate({ kind, root, launcher, directory, build, from, pid }, { platform = process.platform, env = process.env,
  node = process.execPath, execFile = promisify(execFileCallback), spawn = spawnProcess, kill = process.kill, find = findRunningService,
  request = requestInstance, exists = (file) => access(file).then(() => true, () => false), sleep = delay, now = Date.now, procRoot = '/proc', source = fileURLToPath(new URL('..', import.meta.url)),
  log = console.log } = {}) {
  const windows = platform === 'win32';
  const paths = windows ? path.win32 : path.posix;
  const startedAtMs = now();
  const cwd = os.homedir();
  const folder = path.join(directory, build);
  const previous = path.join(folder, 'previous');
  // A new version of a per-user install has its own folder next to the old one.
  const scope = kind === 'user' ? path.dirname(root) : root;
  const run = async (file, args, { vars = {}, timeout = 120_000 } = {}) => {
    log(`> ${[file, ...args].join(' ')}`);
    try {
      const { stdout, stderr } = await execFile(file, args, { cwd, env: { ...env, ...vars }, windowsHide: true, timeout, maxBuffer: 16 * 1024 * 1024 });
      log(`${stdout ?? ''}${stderr ?? ''}`);
      return String(stdout ?? '');
    } catch (error) { log(`${error.stdout ?? ''}${error.stderr ?? ''}${error.message}`); throw error; }
  };
  const command = launcher ? [launcher] : [node, paths.join(root, 'scripts', 'asb.mjs')];
  const asb = (...args) => run(command[0], [...command.slice(1), ...args]);
  const systemctl = (...args) => run('systemctl', ['--user', ...args]);
  const until = async (check, ms) => {
    for (const end = now() + ms; ; await sleep(500)) {
      if (await check()) return true;
      if (now() >= end) return false;
    }
  };

  // The process IDs of this install with this file in their command line.
  async function processes(pattern) {
    const found = [];
    if (windows) {
      const lines = await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', PROCESS_SCRIPT], { vars: { ASB_UPDATE_ROOT: root } });
      for (const line of lines.split(/\r?\n/)) if (/^\d+ /.test(line) && pattern.test(line)) found.push(Number.parseInt(line, 10));
      return found;
    }
    for (const name of await readdir(procRoot)) {
      if (!/^\d+$/.test(name)) continue;
      const line = (await readFile(path.join(procRoot, name, 'cmdline'), 'utf8').catch(() => '')).replaceAll('\0', ' ');
      if (line.includes(`${scope}/`) && pattern.test(line)) found.push(Number(name));
    }
    return found;
  }
  async function endProcesses(pids, force) {
    for (const item of pids) {
      // No /T: this updater is a descendant of the old tray.
      if (windows) await run('taskkill', [...(force ? ['/F'] : []), '/PID', String(item)]).catch(() => {});
      else try { kill(item, force ? 'SIGKILL' : 'SIGTERM'); } catch { /* It ended by itself. */ }
    }
  }

  async function npmCli() {
    const onPath = await findExecutable('npm', { platform, env }).catch(() => '');
    const cli = ['node_modules', 'npm', 'bin', 'npm-cli.js'];
    const candidates = [paths.join(paths.dirname(node), ...cli), paths.join(paths.dirname(node), '..', 'lib', ...cli),
      ...(onPath ? [windows ? paths.join(paths.dirname(onPath), ...cli) : await realpath(onPath)] : [])];
    for (const file of candidates) if (await exists(file)) return file;
    throw step('ASB did not find npm.');
  }

  // `force` is for a new engine that hangs, or that cannot run its own stop command.
  async function stopEngine(force) {
    if (service) {
      await systemctl('stop', 'asb.service').catch(() => {});
      // An engine that crashed again and again used up the start limit of the unit, and systemd would refuse the old engine too.
      await systemctl('reset-failed', 'asb.service').catch(() => {});
    } else {
      const stopped = asb('engine', 'stop');
      await (force ? stopped.catch(() => {}) : stopped);
    }
    const gone = await until(async () => {
      const pids = await processes(ENGINE);
      if (force) await endProcesses(pids, true);
      return !pids.length;
    }, 30_000);
    if (!gone) throw step('The old ASB engine did not stop.');
  }

  async function closeBoards(pids) {
    const open = async () => (await processes(BOARD)).filter((item) => pids.includes(item));
    for (const force of [false, true]) {
      await endProcesses(await open(), force);
      if (await until(async () => !(await open()).length, 10_000)) return;
    }
  }

  // Installs the ASB of this folder: the new package, or (with `back`) the copy of the old one.
  async function install(from, back) {
    let archive = '';
    const npm = kind === 'npm' && await npmCli();
    if (npm) {
      // npm makes a link of a folder, so it gets an archive. The old and the new archive can have the same name.
      const packed = path.join(folder, back ? 'old' : 'new');
      await mkdir(packed, { recursive: true });
      await run(node, [npm, 'pack', from, '--pack-destination', packed], { timeout: 300_000 });
      const name = (await readdir(packed)).find((item) => item.endsWith('.tgz'));
      if (!name) throw step('ASB cannot make its npm package.');
      archive = path.join(packed, name);
    }
    if (windows || back) await stopEngine(back);
    if (windows) {
      // npm cannot replace a folder that is the working folder of a process, and the Start menu link starts a board there.
      await closeBoards(await processes(BOARD));
      await until(async () => {
        const pids = await processes(BOARD_HELPER);
        await endProcesses(pids, true);
        return !pids.length;
      }, 10_000);
    }
    if (kind === 'user') {
      // <data>/asb/releases/<version>
      await run(node, [path.join(from, 'scripts', 'asb-package.mjs'), 'install'], { vars: { XDG_DATA_HOME: paths.resolve(root, '..', '..', '..') }, timeout: 300_000 });
      return;
    }
    await run(node, [npm, 'install', '-g', '--prefix', paths.resolve(root, ...(windows ? ['..', '..'] : ['..', '..', '..'])), '--offline', '--no-audit', '--no-fund',
      archive], { timeout: 300_000 });
  }

  async function restart() {
    if (windows) { await asb('engine', 'install'); return; }
    if (service) { await systemctl('restart', 'asb.service'); return; }
    await asb('engine', 'stop');
    await asb('engine', 'start');
  }

  const answers = (wanted) => async () => {
    const runtime = await find(env, platform);
    const reply = runtime && await request(runtime, '/api/group', { timeoutMs: 5000 }).catch(() => null);
    return reply?.body?.self?.asbBuild === wanted;
  };

  // True when the install changed the launcher or a file of the old ASB. A failed installer can leave both as they were.
  async function replaced() {
    if (!oldLauncher) return false;
    const read = (file) => readFile(file).catch(() => null);
    if (launcher && !(await read(launcher))?.equals(oldLauncher)) return true;
    for (const name of await readdir(previous, { recursive: true })) {
      const old = await read(path.join(previous, name));
      if (old && !(await read(path.join(root, name)))?.equals(old)) return true;
    }
    return false;
  }
  async function goBack() {
    try {
      await install(previous, true);
      await restart().catch(() => {});
      if (await until(answers(from), 60_000)) return WENT_BACK;
    } catch (cause) { log(cause.stack || String(cause)); }
    return NOT_BACK;
  }
  async function openBoard() {
    const child = windows
      // The same start as the Start menu link: a hidden tray script with -Open.
      ? spawn('powershell.exe', trayStartArguments, { cwd, windowsHide: true, stdio: 'ignore',
        env: { ...env, ASB_TRAY_ARGS: `${trayCommand(root, node).slice('powershell.exe '.length)} -Open` } })
      : spawn(command[0], command.slice(1), { cwd, detached: true, stdio: 'ignore', env });
    // The Windows PowerShell must end first: Node ends a child that is not detached together with this updater.
    await new Promise((resolve) => { child.once('error', (error) => { log(error.message); resolve(); }); child.once(windows ? 'exit' : 'spawn', resolve); });
    child.unref();
  }

  let error = '';
  let boards = [];
  // Set when the copy of the old ASB is complete.
  let oldLauncher = null;
  // The engine was the main process of the user service.
  const service = !windows && (await systemctl('show', '-p', 'MainPID', '--value', 'asb.service').catch(() => '')).trim() === String(pid);
  try {
    boards = await processes(BOARD);
    await cp(root, previous, { recursive: true });
    oldLauncher = launcher ? await readFile(launcher) : Buffer.alloc(0);
    await install(source, false);
    // The check below decides: a slow start can make the command fail.
    await restart().catch(() => {});
    if (!await until(answers(build), 60_000)) throw step('The new ASB engine did not start.');
  } catch (cause) {
    log(cause.stack || String(cause));
    error = await replaced() ? await goBack() : cause.text || 'The installation failed.';
  }
  await writeUpdateState(directory, { state: error ? 'failed' : 'done', build, from, startedAtMs, error });
  try {
    // An engine must always run after an update, also an old one. With a running engine this command starts nothing.
    if (error) await asb('engine', 'start').catch(() => {});
    if (boards.length) {
      // A board of the same version keeps its old code when it finds the new engine, so it closes here.
      if (!error) await closeBoards(boards);
      if (!error || !(await processes(BOARD)).length) await openBoard();
    }
  } catch (cause) { log(cause.stack || String(cause)); }
  await rm(folder, { recursive: true, force: true, maxRetries: 5 });
  return !error;
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await runUpdate(JSON.parse(process.argv[2])) ? 0 : 1;
}
