// Updates this ASB from another machine of the group: the compare rule, the package that goes between members, the saved update state,
// and the start of the detached updater (scripts/asb-update.mjs).
import { spawn as spawnProcess } from 'node:child_process';
import { closeSync, openSync, promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { executable, RUNTIME_FILES, safeRelativeFile } from '../scripts/asb-package.mjs';
import { stateDir } from './platform-paths.mjs';

export const MAX_PACKAGE_BYTES = 32 * 1024 * 1024;
// An update that runs longer than this counts as failed.
export const UPDATE_MS = 600_000;
export const UPDATE_IDLE = { state: 'idle', error: '' };
export const UPDATE_RUNNING = { state: 'running', error: '' };
export const UPDATE_NOT_FINISHED = { state: 'failed', error: 'The update did not finish.' };
export const UPDATE_RUNS = 'An update runs already.';
export const NEWEST = 'This machine has the newest version.';
const BUILD = /^[0-9a-f]{40}$/;
const REQUIRED_FILES = ['package.json', 'src/build.txt', 'scripts/asb-package.mjs'];
// The system of this machine in the package request, for example `linux-x64`, `linux-arm64-musl`, or `win32-x64`. ASB 1.x sends the same files to
// each system and does not read it; ASB 2 has programs for each system.
const libc = process.platform === 'linux' && !process.report?.getReport().header.glibcVersionRuntime ? '-musl' : '';
export const PACKAGE_PATH = `/peer/v1/package?system=${process.platform}-${process.arch}${libc}`;
const refuse = (message) => Object.assign(new Error(message), { statusCode: 409 });

// [major, minor, patch, 1 for a release or 0 for a prerelease], as in machine_asb_relation (scripts/asb-native.py).
function versionKey(value) {
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/.exec(value || '');
  return match && [Number(match[1]), Number(match[2]), Number(match[3]), match[4] ? 0 : 1];
}

// True when `other` has a higher version, or the same version and a later build.
export function newerAsb(other, own) {
  const left = versionKey(other.asbVersion);
  const right = versionKey(own.asbVersion);
  if (!left || !right) return false;
  const index = left.findIndex((value, at) => value !== right[at]);
  if (index >= 0) return left[index] > right[index];
  return Boolean(other.asbBuild && own.asbBuild) && other.asbBuild !== own.asbBuild && other.asbBuildAtMs > own.asbBuildAtMs;
}

// How this ASB was installed: `user` (scripts/asb-package.mjs install), `npm`, or the reason why it cannot update itself.
export function installKind(root, env = process.env) {
  if (env.ASB_SYSTEM_INSTALL === '1') return { kind: '', refusal: 'Update ASB with your package manager.' };
  if (/[\\/]node_modules[\\/]agent-switch-board$/.test(root)) return { kind: 'npm', refusal: '' };
  if (/[\\/]asb[\\/]releases[\\/]\d+\.\d+\.\d+$/.test(root) && env.ASB_INSTALLED_LAUNCHER) return { kind: 'user', refusal: '' };
  return { kind: '', refusal: 'This ASB runs from a source folder.' };
}

export async function readPackage(root, { asbVersion, asbBuild, asbBuildAtMs }) {
  const files = await Promise.all(RUNTIME_FILES.map(async (file) => ({ path: file, data: await fs.readFile(path.join(root, file), 'base64') })));
  return { api: 1, version: asbVersion, build: asbBuild, builtAtMs: asbBuildAtMs, files };
}

export async function writePackage(value, folder) {
  const files = new Map();
  for (const file of Array.isArray(value.files) ? value.files : []) {
    if (typeof file?.path !== 'string' || !safeRelativeFile(file.path) || typeof file.data !== 'string') throw refuse('The other machine sent a package that ASB cannot use.');
    files.set(file.path, Buffer.from(file.data, 'base64'));
  }
  if (REQUIRED_FILES.some((file) => !files.has(file)) || files.get('src/build.txt').toString('utf8').split(' ')[0] !== value.build) {
    throw refuse('The other machine sent a package that ASB cannot use.');
  }
  await fs.rm(folder, { recursive: true, force: true });
  for (const [file, bytes] of files) {
    const target = path.join(folder, file);
    const mode = executable(file) ? 0o755 : 0o644;
    await fs.mkdir(path.dirname(target), { recursive: true });
    await fs.writeFile(target, bytes, { mode });
    await fs.chmod(target, mode);
  }
}

async function readJson(file) {
  try { const value = JSON.parse(await fs.readFile(file, 'utf8')); return value?.schema === 1 ? value : {}; } catch { return {}; }
}
async function writeJson(file, value) {
  await fs.mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
  await fs.writeFile(`${file}.tmp`, JSON.stringify({ schema: 1, ...value }) + '\n', { mode: 0o600 });
  await fs.rename(`${file}.tmp`, file);
}
// `{ schema: 1, state, build, from, startedAtMs, error }`: `build` is the new build, and `from` is the build before the update.
// The engine writes `running`, and the updater writes the result.
const stateFile = (directory) => path.join(directory, 'state.json');
export const readUpdateState = (directory) => readJson(stateFile(directory));
export const writeUpdateState = (directory, value) => writeJson(stateFile(directory), value);

export function createMachineUpdate({ asbVersion = '', asbBuild = '', asbBuildAtMs = 0, env = process.env, platform = process.platform,
  root = fileURLToPath(new URL('..', import.meta.url)), directory = path.join(stateDir(env, platform), 'update'), node = process.execPath,
  pid = process.pid, spawn = spawnProcess, now = Date.now, log = (line) => console.error(line) } = {}) {
  root = root.replace(/[\\/]+$/, '');
  const own = { asbVersion, asbBuild, asbBuildAtMs };
  const { kind, refusal } = installKind(root, env);
  // Only the engine writes this file: the builds that the automatic update tried, and the build that already updated ASB Bridge.
  const historyFile = path.join(directory, 'history.json');
  let downloading = false;

  async function savedState() {
    const saved = await readUpdateState(directory);
    // With another build than `from`, the update ended, or a person installed ASB.
    if (saved.from !== asbBuild || !['running', 'failed'].includes(saved.state)) return UPDATE_IDLE;
    if (saved.state === 'failed' && typeof saved.error === 'string' && saved.error) return { state: 'failed', error: saved.error };
    return saved.state === 'running' && now() - saved.startedAtMs < UPDATE_MS ? UPDATE_RUNNING : UPDATE_NOT_FINISHED;
  }

  async function launch(build, startedAtMs) {
    const output = openSync(path.join(directory, 'update.log'), 'w', 0o600);
    try {
      // The updater of the new package runs, so it is outside the folder that the install replaces.
      const child = spawn(node, [path.join(directory, build, 'package', 'scripts', 'asb-update.mjs'),
        JSON.stringify({ kind, root, launcher: kind === 'user' ? env.ASB_INSTALLED_LAUNCHER : '', directory, build, from: asbBuild, pid })],
      { detached: true, windowsHide: true, cwd: os.homedir(), stdio: ['ignore', output, output], env });
      await new Promise((resolve, reject) => { child.once('spawn', resolve); child.once('error', reject); });
      // An updater that ends before its restart of this engine, without a result: no 10 min wait for the failure.
      child.once('exit', async (code) => {
        if (code === 0 || (await readUpdateState(directory)).state !== 'running') return;
        await writeUpdateState(directory, { ...UPDATE_NOT_FINISHED, build, from: asbBuild, startedAtMs }).catch(() => {});
      });
      child.unref();
    } finally { closeSync(output); }
  }

  return {
    refusal,
    state: async () => downloading ? UPDATE_RUNNING : savedState(),
    // The reply of GET /peer/v1/package.
    package: async () => asbBuild ? { status: 200, body: await readPackage(root, own) }
      : { status: 409, body: { error: 'The other machine has no ASB build record, so it cannot send an update.' } },
    // Gets the package from a member with `fetchPackage`, saves it, and starts the updater. One update runs at a time.
    start: async (fetchPackage) => {
      if (refusal) throw refuse(refusal);
      if (downloading) throw refuse(UPDATE_RUNS);
      downloading = true;
      const startedAtMs = now();
      let build = '';
      try {
        if ((await savedState()).state === 'running') throw refuse(UPDATE_RUNS);
        try {
          const value = await fetchPackage();
          if (typeof value?.build !== 'string' || !BUILD.test(value.build)) throw refuse('The other machine sent a package that ASB cannot use.');
          build = value.build;
          // The member can have another build than in its last hello.
          if (!newerAsb({ asbVersion: value.version, asbBuild: build, asbBuildAtMs: value.builtAtMs }, own)) throw refuse(NEWEST);
          await fs.mkdir(directory, { recursive: true, mode: 0o700 });
          await writePackage(value, path.join(directory, build, 'package'));
          await writeUpdateState(directory, { state: 'running', build, from: asbBuild, startedAtMs, error: '' });
          await launch(build, startedAtMs);
        } catch (error) {
          if (!error.statusCode) log(`ASB cannot start its update: ${error.message}`);
          const text = error.statusCode ? error.message : 'ASB cannot save or start the new version.';
          if (text !== NEWEST) await writeUpdateState(directory, { state: 'failed', build, from: asbBuild, startedAtMs, error: text });
          if (build) await fs.rm(path.join(directory, build), { recursive: true, force: true });
          throw refuse(text);
        }
      } finally { downloading = false; }
    },
    // The automatic update tries each build one time, also after a restart.
    tried: async (build) => ((await readJson(historyFile)).tried || []).includes(build),
    markTried: async (build) => {
      const history = await readJson(historyFile);
      await writeJson(historyFile, { ...history, tried: [...history.tried || [], build].slice(-50) });
    },
    // Runs `refresh` one time in the first engine of a new build that came from an update.
    refreshBridge: async (refresh) => {
      const saved = await readUpdateState(directory);
      const history = await readJson(historyFile);
      if (!asbBuild || saved.build !== asbBuild || !['running', 'done'].includes(saved.state) || history.bridge === asbBuild) return;
      await writeJson(historyFile, { ...history, bridge: asbBuild });
      await refresh();
    },
  };
}
