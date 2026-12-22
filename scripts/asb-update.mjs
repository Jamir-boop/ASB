// The detached updater of the machine group (src/machine-update.mjs). The engine starts this file from the package that it got from a
// member, so it runs outside the install that it replaces. It installs that package, restarts the engine, and opens the board again
// if it was open. Its output is in <state dir>/update/update.log.
import { execFile as execFileCallback, spawn as spawnProcess } from 'node:child_process';
import { realpathSync } from 'node:fs';
import { access, readdir, readFile, realpath, rm } from 'node:fs/promises';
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
// The Windows processes that keep files of the npm folder open. A tray script with -Open only opens the board and ends.
const ENGINE = /asb-tray\.ps1(?!.* -Open\s*$)|asb\.mjs"? engine run|relay\.js/;
// No double quotes: Windows PowerShell 5.1 drops them from -Command.
export const PROCESS_SCRIPT = `Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -and $_.CommandLine.IndexOf($env:ASB_UPDATE_ROOT, [StringComparison]::OrdinalIgnoreCase) -ge 0 } | ForEach-Object { '{0} {1}' -f $_.ProcessId, $_.CommandLine }`;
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
      if (line.includes(`${root}/`) && pattern.test(line)) found.push(Number(name));
    }
    return found;
  }

  async function npmCli() {
    const onPath = await findExecutable('npm', { platform, env }).catch(() => '');
    const cli = ['node_modules', 'npm', 'bin', 'npm-cli.js'];
    const candidates = [paths.join(paths.dirname(node), ...cli), paths.join(paths.dirname(node), '..', 'lib', ...cli),
      ...(onPath ? [windows ? paths.join(paths.dirname(onPath), ...cli) : await realpath(onPath)] : [])];
    for (const file of candidates) if (await exists(file)) return file;
    throw step('ASB did not find npm.');
  }

  async function install() {
    if (kind === 'user') {
      // <data>/asb/releases/<version>
      await run(node, [path.join(source, 'scripts', 'asb-package.mjs'), 'install'], { vars: { XDG_DATA_HOME: paths.resolve(root, '..', '..', '..') }, timeout: 300_000 });
      return;
    }
    const npm = await npmCli();
    const folder = path.join(directory, build);
    // npm makes a link of a folder, so it gets an archive.
    await run(node, [npm, 'pack', source, '--pack-destination', folder], { timeout: 300_000 });
    const archive = (await readdir(folder)).find((name) => name.endsWith('.tgz'));
    if (!archive) throw step('ASB cannot make its npm package.');
    if (windows) {
      await asb('engine', 'stop');
      if (!await until(async () => !(await processes(ENGINE)).length, 30_000)) throw step('The old ASB engine did not stop.');
    }
    await run(node, [npm, 'install', '-g', '--prefix', paths.resolve(root, ...(windows ? ['..', '..'] : ['..', '..', '..'])), '--offline', '--no-audit', '--no-fund',
      path.join(folder, archive)], { timeout: 300_000 });
  }

  async function restart() {
    if (windows) { await asb('engine', 'install'); return; }
    const main = await run('systemctl', ['--user', 'show', '-p', 'MainPID', '--value', 'asb.service']).catch(() => '');
    if (main.trim() === String(pid)) { await run('systemctl', ['--user', 'restart', 'asb.service']); return; }
    await asb('engine', 'stop');
    await asb('engine', 'start');
  }

  const newEngine = async () => {
    const runtime = await find(env, platform);
    const reply = runtime && await request(runtime, '/api/group', { timeoutMs: 5000 }).catch(() => null);
    return reply?.body?.self?.asbBuild === build;
  };

  async function closeBoards(pids) {
    const open = async () => (await processes(BOARD)).filter((item) => pids.includes(item));
    for (const force of [false, true]) {
      for (const item of await open()) {
        if (windows) await run('taskkill', [...(force ? ['/F'] : []), '/PID', String(item)]).catch(() => {});
        else try { kill(item, force ? 'SIGKILL' : 'SIGTERM'); } catch { /* It ended by itself. */ }
      }
      if (await until(async () => !(await open()).length, 10_000)) return;
    }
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
  try {
    boards = await processes(BOARD);
    await install();
    // The check below decides: a slow start can make the command fail.
    await restart().catch(() => {});
    if (!await until(newEngine, 60_000)) throw step('The new ASB engine did not start.');
  } catch (cause) {
    log(cause.stack || String(cause));
    error = cause.text || 'The installation failed.';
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
  await rm(path.join(directory, build), { recursive: true, force: true, maxRetries: 5 });
  return !error;
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await runUpdate(JSON.parse(process.argv[2])) ? 0 : 1;
}
