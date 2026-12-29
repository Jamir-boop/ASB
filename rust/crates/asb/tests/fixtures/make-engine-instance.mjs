// Generates engine-instance.json: 300 random oracle cases comparing real 1.26.0 modules
// (`scripts/asb-instance.mjs`, `scripts/asb-service.mjs`, `scripts/asb-icon.mjs`, `scripts/asb-usage.mjs`)
// under Node.js 24.
// Usage: ASB_BASELINE=<baseline> [SEED=n] [COUNT=n] TZ=UTC node make-engine-instance.mjs > engine-instance.json
// Hard limits: temp folders only, free loopback ports only, fake systemctl only, no real signals to external PIDs.

import { chmod, lstat, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const BASELINE = process.env.ASB_BASELINE;
if (!BASELINE) throw new Error('ASB_BASELINE is required.');
const SEED = Number.parseInt(process.env.SEED ?? '30101', 10);
const COUNT = Number.parseInt(process.env.COUNT ?? '300', 10);

const load = (rel) => import(pathToFileURL(path.resolve(BASELINE, rel)));
const instanceMod = await load('scripts/asb-instance.mjs');
const serviceMod = await load('scripts/asb-service.mjs');
const iconMod = await load('scripts/asb-icon.mjs');
const usageMod = await load('scripts/asb-usage.mjs');

// Deterministic Mulberry32 PRNG.
let rngState = SEED >>> 0;
function rand() {
  rngState = (rngState + 0x6D2B79F5) >>> 0;
  let t = Math.imul(rngState ^ (rngState >>> 15), 1 | rngState);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}
const pick = (items) => items[Math.floor(rand() * items.length)];
const chance = (p) => rand() < p;

const TOKEN_A = 'a'.repeat(64);
const TOKEN_B = 'b'.repeat(64);
const REAL_UID = process.getuid();
const REAL_GETUID = process.getuid.bind(process);
const REAL_KILL = process.kill.bind(process);

const root = await mkdtemp(path.join(os.tmpdir(), 'asb-oracle-3a1-'));
const sharedNode = path.join(root, 'fake-node');
const sharedLauncher = path.join(root, 'fake-launcher');
await writeFile(sharedNode, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
await writeFile(sharedLauncher, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
const sourceSvg = '<svg xmlns="http://www.w3.org/2000/svg"><circle r="10"/></svg>\n';

let seq = 0;
const nextDir = async () => {
  const dir = path.join(root, `c${seq += 1}`);
  await mkdir(dir, { recursive: true });
  return dir;
};

const norm = (text, map) => {
  if (typeof text !== 'string') return text;
  let out = text;
  for (const [k, v] of map) {
    if (v) out = out.replaceAll(v, k);
  }
  return out.replace(/\.json\.[0-9a-f]{12}\.tmp\b/g, '.json.{TMP}.tmp');
};

const utcStamp = (ms) => {
  const d = new Date(ms);
  const pad = (n) => String(n).padStart(2, '0');
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}`;
};

// ---- 1. Instance cases ----
async function runInstanceCase() {
  const home = await nextDir();
  const kind = pick(['read_runtime', 'read_quit_marker', 'prepare_and_publish', 'remove_runtime']);
  const platform = pick(['linux', 'linux', 'win32']);
  const xdgMode = platform === 'win32' ? 'abs' : pick(['abs', 'missing', 'relative']);
  const foreignUid = platform === 'linux' && chance(0.2);
  const dirMode = platform === 'win32' ? 0o700 : pick([0o700, 0o700, 0o700, 0o755]);
  const fileMode = platform === 'win32' ? 0o600 : pick([0o600, 0o600, 0o600, 0o644]);
  const fileState = pick([
    'missing', 'valid', 'malformed', 'bad_schema', 'bad_pid', 'bad_port', 'bad_token',
    'extra_key', 'oversized', 'exact_4096', 'symlink', 'dir',
    ...(kind === 'read_quit_marker' ? ['valid_111_marker'] : []),
  ]);
  const pidState = pick(['dead', 'alive', 'eperm']);
  const answers = chance(0.5);
  const mutatedBeforePublish = kind === 'prepare_and_publish' && chance(0.25);
  const removeMatches = kind === 'remove_runtime' ? chance(0.6) : true;
  const rootExists = kind === 'prepare_and_publish' ? chance(0.85) : true;

  const rtRoot = path.join(home, 'rt');
  const stateRoot = path.join(home, 'state');
  const localAppData = path.join(home, 'localappdata');
  const env = platform === 'win32'
    ? { HOME: home, LOCALAPPDATA: localAppData, USERNAME: 'demo', USERDOMAIN: 'PC' }
    : {
      HOME: home,
      XDG_STATE_HOME: stateRoot,
      ...(xdgMode === 'abs' ? { XDG_RUNTIME_DIR: rtRoot } : xdgMode === 'relative' ? { XDG_RUNTIME_DIR: 'rel/rt' } : {}),
    };

  // Compute exact file path using 1.26.0 helper (on Linux even for win32 strings we use POSIX path under home).
  const targetDir = platform === 'win32'
    ? path.join(localAppData, 'asb', 'run')
    : xdgMode === 'abs'
      ? path.join(rtRoot, 'asb')
      : path.join(stateRoot, 'asb', 'run');
  const targetRoot = path.dirname(targetDir);
  const fileName = kind === 'read_quit_marker' ? 'stopped.json' : 'service.json';
  const filePath = path.join(targetDir, fileName);

  if (rootExists) {
    await mkdir(targetRoot, { recursive: true });
    if (fileState !== 'missing' || dirMode !== 0o700) {
      await mkdir(targetDir, { recursive: true });
    }
  }

  let initialPayload = null;
  if (rootExists && fileState !== 'missing') {
    if (fileState === 'symlink') {
      const real = path.join(home, 'linked.json');
      await writeFile(real, JSON.stringify({ schema: 1, pid: 101, port: 4629, sourceToken: TOKEN_A }) + '\n', { mode: 0o600 });
      await symlink(real, filePath);
    } else if (fileState === 'dir') {
      await mkdir(filePath, { recursive: true });
    } else {
      const validObj = kind === 'read_quit_marker'
        ? { schema: 1, token: TOKEN_A }
        : { schema: 1, pid: 101, port: 4629, sourceToken: TOKEN_A };
      const mapPayload = {
        valid: JSON.stringify(validObj) + '\n',
        valid_111_marker: JSON.stringify({ schema: 1, pid: 55, token: TOKEN_A }) + '\n',
        malformed: '{broken',
        bad_schema: JSON.stringify({ ...validObj, schema: 2 }) + '\n',
        bad_pid: JSON.stringify({ schema: 1, pid: 0, port: 4629, sourceToken: TOKEN_A }) + '\n',
        bad_port: JSON.stringify({ schema: 1, pid: 101, port: 70000, sourceToken: TOKEN_A }) + '\n',
        bad_token: JSON.stringify(kind === 'read_quit_marker' ? { schema: 1, token: 'Z'.repeat(64) } : { schema: 1, pid: 101, port: 4629, sourceToken: 'A'.repeat(64) }) + '\n',
        extra_key: JSON.stringify({ ...validObj, extra: 1 }) + '\n',
      };
      if (fileState === 'oversized') {
        const base = mapPayload.valid;
        initialPayload = ' '.repeat(4097 - base.length) + base;
      } else if (fileState === 'exact_4096') {
        const base = mapPayload.valid;
        initialPayload = ' '.repeat(4096 - base.length) + base;
      } else {
        initialPayload = mapPayload[fileState];
      }
      await writeFile(filePath, initialPayload);
      if (platform === 'linux') await chmod(filePath, fileMode);
    }
    if (platform === 'linux') await chmod(targetDir, dirMode);
  }

  // On Linux simulating win32, path.win32.join produces backslashes; test real win32 path rules only in unit tests,
  // and keep oracle platform linux for filesystem ops, or patch env so path matches on Linux!
  // Wait: on Linux, runtimeDir(env, 'win32') uses path.win32.join (`C:\...\asb\run`), which cannot be created under /tmp on Linux!
  // So for oracle filesystem cases on Linux we run platform = 'linux' (win32 filesystem tests are in instance.rs!).
  if (platform === 'win32') return null;

  const rep = [['{HOME}', home]];
  let ok = true;
  let result = null;
  let error = null;
  const origGetuid = process.getuid;
  const origKill = process.kill;
  try {
    if (foreignUid) process.getuid = () => REAL_UID + 1;
    process.kill = (pid, sig) => {
      if (sig === 0) {
        if (pidState === 'dead') throw Object.assign(new Error('kill ESRCH'), { code: 'ESRCH' });
        if (pidState === 'eperm') throw Object.assign(new Error('kill EPERM'), { code: 'EPERM' });
        return true;
      }
      return origKill(pid, sig);
    };
    if (kind === 'read_runtime') {
      result = await instanceMod.readServiceRuntime(env, 'linux');
    } else if (kind === 'read_quit_marker') {
      const m = await instanceMod.readQuitMarker(env, 'linux');
      result = m ? { schema: m.schema, token: m.token } : null;
    } else if (kind === 'prepare_and_publish') {
      const prepared = await instanceMod.prepareInstanceRuntime(env, { platform: 'linux', answers: async () => answers });
      if (mutatedBeforePublish) {
        await writeFile(prepared.file, JSON.stringify({ schema: 1, pid: 999, port: 5000, sourceToken: TOKEN_B }) + '\n');
        await chmod(prepared.file, 0o600);
      }
      await instanceMod.publishInstanceRuntime(prepared, { schema: 1, pid: 202, port: 4635, sourceToken: TOKEN_B });
      result = 'published';
    } else if (kind === 'remove_runtime') {
      const req = removeMatches ? { pid: 101, sourceToken: TOKEN_A } : { pid: 101, sourceToken: TOKEN_B };
      await instanceMod.removeInstanceRuntime({ file: filePath, runtime: req, platform: 'linux' });
      result = 'done';
    }
  } catch (err) {
    ok = false;
    error = norm(err.message, rep);
  } finally {
    process.getuid = origGetuid;
    process.kill = origKill;
  }

  let afterExists = false;
  let afterText = null;
  try {
    const info = await lstat(filePath);
    afterExists = true;
    if (info.isFile()) afterText = await readFile(filePath, 'utf8');
  } catch {}

  return {
    domain: 'instance',
    kind, xdgMode, foreignUid, dirMode, fileMode, fileState, pidState, answers,
    mutatedBeforePublish, removeMatches, rootExists,
    expected: { ok, result, error, afterExists, afterText },
  };
}

// ---- 2. Service cases ----
async function runServiceCase() {
  const home = await nextDir();
  const cmd = pick(['install', 'uninstall', 'status', 'session-start', 'bad']);
  const manager = chance(0.55);
  const target = pick(['active', 'inactive', 'failed']);
  const isActiveService = pick(['active', 'inactive', 'failed', 'empty_err']);
  const disableFails = chance(0.25);
  const failOn = pick(['none', 'none', 'none', 'daemon-reload', 'enable', 'show', 'show-environment', 'try-restart']);
  const desktop = pick(['', 'XFCE', 'GNOME']);
  const desktopSession = pick(['', 'lxqt']);
  const configMode = pick(['abs', 'abs', 'abs', 'rel']);
  const launcherMode = pick(['default', 'installed', 'bad_space', 'missing']);
  const unitState = pick(['missing', 'asb', 'foreign', 'symlink']);
  const sessionState = pick(['missing', 'asb', 'foreign']);
  const entryState = pick(['missing', 'asb', 'foreign', 'symlink']);
  const hasRunning = chance(0.5);
  const boardOpen = chance(0.5);
  const statusBad = chance(0.15);

  // Session-start specific state
  const mainPid = pick(['', '0\n', '-1', '1.5', '42\n', '42\n', '42\n']);
  const mgrDisplay = pick(['', ':0', ':1', "$':0'"]);
  const mgrWayland = pick(['', 'wayland-0']);
  const mgrDbus = pick(['', 'unix:path=/run/user/1/bus']);
  const mgrTrayOff = chance(0.25);
  const engDisplay = pick(['missing_file', '', ':0', ':1']);
  const trayState = pick(['none', 'py', 'missing_child']);

  const configDir = path.join(home, 'config');
  const runtimeDir = path.join(home, 'runtime');
  const env = {
    HOME: home,
    XDG_CONFIG_HOME: configMode === 'abs' ? configDir : 'relative/cfg',
    XDG_RUNTIME_DIR: runtimeDir,
    ...(desktop ? { XDG_CURRENT_DESKTOP: desktop } : {}),
    ...(desktopSession ? { DESKTOP_SESSION: desktopSession } : {}),
  };
  if (launcherMode === 'installed') env.ASB_INSTALLED_LAUNCHER = sharedLauncher;
  else if (launcherMode === 'bad_space') env.ASB_INSTALLED_LAUNCHER = '/bad path/asb';
  else if (launcherMode === 'missing') env.ASB_INSTALLED_LAUNCHER = path.join(home, 'nope-asb');

  const unitFile = serviceMod.unitPath(env);
  const sessionFile = serviceMod.sessionUnitPath(env);
  const entryFile = serviceMod.autostartPath(env);

  if (configMode === 'abs') {
    const setupFile = async (file, state, marker) => {
      if (state === 'missing') return;
      await mkdir(path.dirname(file), { recursive: true });
      if (state === 'asb') await writeFile(file, `${marker}\n[Old]\n`);
      else if (state === 'foreign') await writeFile(file, '[Foreign]\nExec=/bin/true\n');
      else if (state === 'symlink') {
        const targetFile = path.join(home, `link-target-${path.basename(file)}`);
        await writeFile(targetFile, `${marker}\nKeep\n`);
        await symlink(targetFile, file);
      }
    };
    await setupFile(unitFile, unitState, serviceMod.unitMarker);
    await setupFile(sessionFile, sessionState, serviceMod.sessionUnitMarker);
    await setupFile(entryFile, entryState, serviceMod.autostartMarker);
  }

  const calls = [];
  const execFile = async (program, args) => {
    calls.push([program, ...args]);
    if (failOn !== 'none' && args[1] === failOn) {
      throw Object.assign(new Error('Synthetic failure\nline 2'), { code: 1, stdout: '' });
    }
    if (args[1] === 'show-environment') {
      if (cmd === 'session-start') {
        const lines = [];
        if (mgrDisplay) lines.push(`DISPLAY=${mgrDisplay}`);
        if (mgrWayland) lines.push(`WAYLAND_DISPLAY=${mgrWayland}`);
        if (mgrDbus) lines.push(`DBUS_SESSION_BUS_ADDRESS=${mgrDbus}`);
        if (mgrTrayOff) lines.push('ASB_TRAY=0');
        return { stdout: lines.join('\n') + (lines.length ? '\n' : '') };
      }
      if (!manager) throw Object.assign(new Error('No user manager'), { code: 1, stdout: '' });
      return { stdout: '' };
    }
    if (args[1] === 'show' && args[2] === '-p') {
      return { stdout: mainPid };
    }
    if (args[1] === 'is-active' && args[2] === 'graphical-session.target') {
      if (target !== 'active') throw Object.assign(new Error('inactive'), { code: 3, stdout: `${target}\n` });
      return { stdout: 'active\n' };
    }
    if (args[1] === 'is-active' && args[2] === 'asb.service') {
      if (isActiveService === 'active') return { stdout: 'active\n' };
      if (isActiveService === 'empty_err') throw Object.assign(new Error('err'), { code: 1, stdout: '' });
      throw Object.assign(new Error('inactive'), { code: 3, stdout: `${isActiveService}\n` });
    }
    if (args[1] === 'disable' && disableFails) {
      throw Object.assign(new Error('No user manager'), { code: 1, stdout: '' });
    }
    return { stdout: '' };
  };

  const out = [];
  const errLines = [];
  const origConsoleError = console.error;
  console.error = (line) => errLines.push(String(line));

  let running = hasRunning ? { pid: 10, port: 1111, sourceToken: TOKEN_A } : null;
  let ok = true;
  let code = null;
  let error = null;
  const origExecPath = process.execPath;

  // Baseline default launcher is `<BASELINE>/scripts/asb`.
  const baselineLauncher = path.resolve(BASELINE, 'scripts', 'asb');
  const rep = [
    ['{HOME}', home],
    ['{INSTALLED}', sharedLauncher],
    ['{LAUNCHER}', baselineLauncher],
    ['{NODE}', origExecPath],
  ];

  try {
    const args = cmd === 'bad' ? ['bogus'] : [cmd];
    code = await serviceMod.main(args, {
      env,
      platform: 'linux',
      execFile,
      log: (line) => out.push(norm(String(line), rep)),
      find: async () => running,
      request: async () => statusBad
        ? { statusCode: 500, body: {} }
        : { statusCode: 200, body: { ui: { clients: boardOpen ? [{ clientId: 'b' }] : [] } } },
      stop: async (rt, logLine, { follow }) => {
        calls.push(['fake', 'stop', follow ? 'follow' : 'quit', rt ? 'some' : 'none']);
        logLine(rt ? 'ASB engine stopped.' : 'ASB engine is not running.');
        running = null;
        return 0;
      },
      start: async () => {
        calls.push(['fake', 'start']);
        running = { pid: 20, port: 2222, sourceToken: TOKEN_B };
        return running;
      },
      readFile: async (p) => {
        if (p === '/proc/42/environ') {
          if (engDisplay === 'missing_file') throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
          return engDisplay ? `DISPLAY=${engDisplay}\0` : '';
        }
        if (p === '/proc/42/task/42/children') {
          if (trayState === 'none') return '44 ';
          if (trayState === 'py') return '45 ';
          return '45 46 ';
        }
        if (p === '/proc/44/cmdline') return 'node\0other.mjs\0';
        if (p === '/proc/45/cmdline') return 'python3\0/opt/asb/scripts/asb-tray.py\0';
        throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
      },
      readdir: async () => ['42'],
    });
  } catch (err) {
    ok = false;
    error = norm(err.message, rep);
  } finally {
    console.error = origConsoleError;
  }

  const readOpt = async (file) => {
    if (configMode !== 'abs') return null;
    try {
      const info = await lstat(file);
      if (info.isSymbolicLink()) return 'SYMLINK';
      if (info.isFile()) return norm(await readFile(file, 'utf8'), rep);
      return 'NONFILE';
    } catch { return null; }
  };

  return {
    domain: 'service',
    cmd, manager, target, isActiveService, disableFails, failOn, desktop, desktopSession,
    configMode, launcherMode, unitState, sessionState, entryState, hasRunning, boardOpen, statusBad,
    mainPid, mgrDisplay, mgrWayland, mgrDbus, mgrTrayOff, engDisplay, trayState,
    expected: {
      ok, code, error, out,
      err: errLines.map((l) => norm(l, rep)),
      calls,
      unitAfter: await readOpt(unitFile),
      sessionAfter: await readOpt(sessionFile),
      entryAfter: await readOpt(entryFile),
    },
  };
}

// ---- 3. Icon cases ----
async function runIconCase() {
  const home = await nextDir();
  const projectName = pick(['project', 'proj $(x) %f']);
  const dataName = pick(['data', 'data "q" \\ $H %f']);
  const projectRoot = path.join(home, projectName);
  const dataDir = path.join(home, dataName);
  await mkdir(path.join(projectRoot, 'assets', 'icons'), { recursive: true });
  await mkdir(path.join(projectRoot, 'scripts'), { recursive: true });
  const missingSourceIcon = chance(0.1);
  if (!missingSourceIcon) {
    await writeFile(path.join(projectRoot, 'assets', 'icons', `${iconMod.ASB_APP_ID}.svg`), sourceSvg);
  }
  await writeFile(path.join(projectRoot, 'scripts', 'asb-desktop.mjs'), '// fixture\n');

  const launcherMode = pick(['source', 'installed', 'bad_eq', 'bad_rel', 'bad_ctrl']);
  const checkOnly = chance(0.25);
  const existingDesktop = pick(['missing', 'foreign', 'owned_source_mjs', 'owned_source_asb', 'owned_other', 'symlink', 'dir']);
  const existingIcon = pick(['missing', 'same', 'foreign', 'symlink', 'dir']);

  const iconPath = path.join(dataDir, 'icons', 'hicolor', 'scalable', 'apps', `${iconMod.ASB_APP_ID}.svg`);
  const desktopPath = path.join(dataDir, 'applications', `${iconMod.ASB_APP_ID}.desktop`);
  if (existingDesktop !== 'missing') {
    await mkdir(path.dirname(desktopPath), { recursive: true });
    if (existingDesktop === 'foreign') await writeFile(desktopPath, '[Desktop Entry]\nName=Other\n');
    else if (existingDesktop === 'owned_source_mjs') await writeFile(desktopPath, `[Desktop Entry]\n# Generated by ASB: ${iconMod.ASB_APP_ID}\nExec="${sharedNode}" "/x/scripts/asb-desktop.mjs"\n`);
    else if (existingDesktop === 'owned_source_asb') await writeFile(desktopPath, `[Desktop Entry]\n# Generated by ASB: ${iconMod.ASB_APP_ID}\nExec="/x/scripts/asb"\n`);
    else if (existingDesktop === 'owned_other') await writeFile(desktopPath, `[Desktop Entry]\n# Generated by ASB: ${iconMod.ASB_APP_ID}\nExec="/opt/other/asb"\n`);
    else if (existingDesktop === 'symlink') {
      const target = path.join(home, 'user.desktop');
      await writeFile(target, `# Generated by ASB: ${iconMod.ASB_APP_ID}\nKeep\n`);
      await symlink(target, desktopPath);
    } else if (existingDesktop === 'dir') {
      await mkdir(desktopPath, { recursive: true });
    }
  }
  if (existingIcon !== 'missing') {
    await mkdir(path.dirname(iconPath), { recursive: true });
    if (existingIcon === 'same') await writeFile(iconPath, sourceSvg);
    else if (existingIcon === 'foreign') await writeFile(iconPath, '<svg>user</svg>\n');
    else if (existingIcon === 'symlink') {
      const target = path.join(home, 'user.svg');
      await writeFile(target, '<svg>user</svg>\n');
      await symlink(target, iconPath);
    } else if (existingIcon === 'dir') {
      await mkdir(iconPath, { recursive: true });
    }
  }

  const opts = {
    projectRoot,
    dataDir: launcherMode === 'bad_rel' ? 'relative/data' : dataDir,
    nodeExecutable: sharedNode,
    checkOnly,
  };
  if (launcherMode === 'installed') opts.launcherExecutable = sharedLauncher;
  else if (launcherMode === 'bad_eq') opts.launcherExecutable = '/opt/asb=bad';
  else if (launcherMode === 'bad_ctrl') opts.projectRoot = `${projectRoot}\nExec=bad`;

  const rep = [['{HOME}', home], ['{NODE}', sharedNode], ['{LAUNCHER}', sharedLauncher]];
  let ok = true;
  let status = null;
  let message = null;
  let error = null;
  try {
    const res = await iconMod.registerAppIcon(opts);
    status = res.status;
    message = res.message ? norm(res.message, rep) : null;
  } catch (err) {
    ok = false;
    error = norm(err.message, rep);
  }

  const readOpt = async (file) => {
    try {
      const info = await lstat(file);
      if (info.isSymbolicLink()) return 'SYMLINK';
      if (info.isDirectory()) return 'DIR';
      return norm(await readFile(file, 'utf8'), rep);
    } catch { return null; }
  };

  return {
    domain: 'icon',
    projectName, dataName, missingSourceIcon, launcherMode, checkOnly, existingDesktop, existingIcon,
    expected: {
      ok, status, message, error,
      iconAfter: await readOpt(iconPath),
      desktopAfter: await readOpt(desktopPath),
    },
  };
}

// ---- 4. Usage cases ----
async function runUsageCase() {
  const home = await nextDir();
  const scenario = pick([
    'export_ok', 'export_exists', 'export_enotdir', 'export_http_err', 'export_bad_json', 'export_no_engine',
    'import_ok', 'import_missing', 'import_bad_json', 'import_http_err',
    'backup_status', 'backup_now_ok', 'backup_now_null', 'backup_on', 'backup_off', 'backup_404',
    'bad_args',
  ]);
  const rtDir = path.join(home, 'rt', 'asb');
  await mkdir(rtDir, { recursive: true, mode: 0o700 });
  const env = { HOME: home, XDG_RUNTIME_DIR: path.join(home, 'rt') };

  const seen = [];
  let server = null;
  let port = 0;

  const replies = [];
  const pastMs = 1_500_000_000_000;
  const futureMs = 4_000_000_000_000;
  const modMs = 1_760_000_000_000;
  const errMs = 1_760_001_000_000;

  const statusKeep = pick([1, 7, 30]);
  const statusEnabled = chance(0.6);
  const statusDefaultFolder = chance(0.5);
  const statusFuture = chance(0.5);
  const statusRunning = chance(0.3);
  const statusHasError = chance(0.4);
  const sizeSample = pick([0, 1, 1023, 1024, 1048064, 1048575, 1048576, 1310720]);
  const machineCount = pick([1, 2]);
  const hourCount = pick([1, 1201]);
  const useSurrogate = chance(0.3);

  let args = [];
  let targetFile = path.join(home, 'usage.json');

  if (scenario === 'export_ok') {
    args = ['export', targetFile];
    const machines = Array.from({ length: machineCount }, (_, i) => ({
      name: useSurrogate && i === 0 ? 'pc-\ud83d' : `m${i}`,
      records: Array.from({ length: i === 0 ? 1 : 2 }, (_, j) => [1700000000000 + j * 3600000, 'claude', 'm', 1, 0, 0, 1]),
    }));
    replies.push([200, JSON.stringify({ schema: 1, machines })]);
  } else if (scenario === 'export_exists') {
    await writeFile(targetFile, 'existing');
    args = ['export', targetFile];
  } else if (scenario === 'export_enotdir') {
    await writeFile(targetFile, 'file');
    targetFile = path.join(targetFile, 'child.json');
    args = ['export', targetFile];
  } else if (scenario === 'export_http_err') {
    args = ['export', targetFile];
    replies.push([500, JSON.stringify({ error: 'Ledger busy.' })]);
  } else if (scenario === 'export_bad_json') {
    args = ['export', targetFile];
    replies.push([200, 'not-json']);
  } else if (scenario === 'export_no_engine') {
    args = ['export', targetFile];
  } else if (scenario === 'import_ok') {
    const payload = JSON.stringify({ schema: 1, machines: [] });
    await writeFile(targetFile, payload);
    args = ['import', targetFile];
    replies.push([200, JSON.stringify({
      machines: [
        { name: useSurrogate ? 'pc-\ud83d' : 'alpha', hours: hourCount },
        ...(machineCount > 1 ? [{ name: 'beta', hours: 1 }] : []),
      ],
    })]);
  } else if (scenario === 'import_missing') {
    args = ['import', path.join(home, 'missing.json')];
  } else if (scenario === 'import_bad_json') {
    await writeFile(targetFile, '{bad');
    args = ['import', targetFile];
  } else if (scenario === 'import_http_err') {
    await writeFile(targetFile, '{}');
    args = ['import', targetFile];
    replies.push([400, JSON.stringify({})]);
  } else if (scenario === 'backup_status') {
    args = ['backup'];
    replies.push([200, JSON.stringify({
      enabled: statusEnabled,
      time: '03:00',
      keep: statusKeep,
      folder: statusDefaultFolder ? '' : '/custom/backups',
      path: statusDefaultFolder ? '/cfg/backups' : '/custom/backups',
      nextAtMs: statusFuture ? futureMs : pastMs,
      running: statusRunning,
      files: [{ name: 'b1.json', modifiedAtMs: modMs, bytes: sizeSample }],
      lastError: statusHasError ? { atMs: errMs, message: 'disk full' } : null,
    })]);
  } else if (scenario === 'backup_now_ok') {
    args = ['backup', 'now'];
    replies.push([200, JSON.stringify({ made: { machines: machineCount, hours: hourCount, path: '/cfg/backups/x.json' } })]);
  } else if (scenario === 'backup_now_null') {
    args = ['backup', 'now'];
    replies.push([200, JSON.stringify({ made: null })]);
  } else if (scenario === 'backup_on' || scenario === 'backup_off') {
    const action = scenario === 'backup_on' ? 'on' : 'off';
    const useFolderDefault = chance(0.5);
    args = ['backup', action, '--time', '05:15', '--keep', '07', '--folder', useFolderDefault ? 'default' : '/abs/dir'];
    const st = {
      enabled: action === 'on', time: '05:15', keep: 7,
      folder: useFolderDefault ? '' : '/abs/dir',
      path: useFolderDefault ? '/cfg/backups' : '/abs/dir',
      nextAtMs: futureMs, running: false, files: [], lastError: null,
    };
    replies.push([200, JSON.stringify({ ...st, time: '03:00', keep: 14 })]);
    replies.push([200, JSON.stringify(st)]);
  } else if (scenario === 'backup_404') {
    args = ['backup'];
    replies.push([404, JSON.stringify({ error: 'Not found' })]);
  } else if (scenario === 'bad_args') {
    args = pick([
      [], ['export'], ['import', 'a', 'b'], ['backup', 'now', '--time', '03:00'],
      ['backup', 'on', '--time', '25:00'], ['backup', 'on', '--keep', '0'],
      ['backup', 'on', '--keep', '31'], ['backup', 'on', '--time', '03:00', '--time', '04:00'],
    ]);
  }

  if (scenario !== 'export_no_engine' && replies.length > 0) {
    const queue = [...replies];
    server = http.createServer(async (req, res) => {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      seen.push([`${req.method} ${req.url}`, Buffer.concat(chunks).toString('utf8')]);
      const [status, body] = queue.shift() ?? [500, '{}'];
      res.writeHead(status, { 'content-type': 'application/json' });
      res.end(body);
    });
    await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
    port = server.address().port;
    await writeFile(
      path.join(rtDir, 'service.json'),
      JSON.stringify({ schema: 1, pid: process.pid, port, sourceToken: TOKEN_A }) + '\n',
      { mode: 0o600 },
    );
  }

  const out = [];
  const err = [];
  const code = await usageMod.main(args, {
    env,
    platform: 'linux',
    print: (line) => out.push(String(line)),
    printError: (line) => err.push(String(line)),
  });
  if (server) {
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(resolve));
  }

  const rep = [
    ['{HOME}', home],
    [`{STAMP:${futureMs}}`, utcStamp(futureMs)],
    [`{STAMP:${modMs}}`, utcStamp(modMs)],
    [`{STAMP:${errMs}}`, utcStamp(errMs)],
  ];

  let exportedAfter = null;
  if (scenario === 'export_ok') {
    try { exportedAfter = await readFile(targetFile, 'utf8'); } catch {}
  }

  return {
    domain: 'usage',
    scenario,
    args: args.map((a) => norm(a, [['{HOME}', home]])),
    replies,
    expected: {
      code,
      out: out.map((l) => norm(l, rep)),
      err: err.map((l) => norm(l, rep)),
      seen,
      exportedAfter,
    },
  };
}

// Allocate 300 cases across the 4 domains (90 instance, 90 service, 60 icon, 60 usage).
const counts = [
  Math.round(COUNT * 0.3),
  Math.round(COUNT * 0.3),
  Math.round(COUNT * 0.2),
];
counts.push(COUNT - counts[0] - counts[1] - counts[2]);

const cases = [];
while (cases.length < counts[0]) {
  const c = await runInstanceCase();
  if (c) cases.push(c);
}
for (let i = 0; i < counts[1]; i += 1) cases.push(await runServiceCase());
for (let i = 0; i < counts[2]; i += 1) cases.push(await runIconCase());
for (let i = 0; i < counts[3]; i += 1) cases.push(await runUsageCase());

await rm(root, { recursive: true, force: true });

process.stdout.write(JSON.stringify({ schema: 1, seed: SEED, count: cases.length, cases }) + '\n');
