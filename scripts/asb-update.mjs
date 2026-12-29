// The updater of a package that an engine of ASB 1.x got from a member: it unpacks the programs of the package, checks that they start, and then runs
// `asb asb-update` with the same argument. Nothing of the install changes before that. The output is in <state dir>/update/update.log.
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { accessSync, chmodSync, constants, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';

// The next part is the same in asb.mjs, asb-package.mjs, and asb-update.mjs. Each of them works alone, with no import from ASB: an older ASB starts them from
// its own files, under Node.js 20 or later.
const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const windows = process.platform === 'win32';
const SIGNALS = ['SIGINT', 'SIGTERM', 'SIGHUP', ...(windows ? [] : ['SIGQUIT'])];
const programFile = (name) => path.join(root, 'bin', windows ? `${name}.exe` : name);
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');

// The system of this machine in the names of the archives. It is the same rule as in the request for a package (src/machine-update.mjs of 1.x).
function system() {
  if (windows) return 'win32-x64';
  const musl = process.platform === 'linux' && !process.report?.getReport().header.glibcVersionRuntime;
  return `${process.platform}-${process.arch}${musl ? '-musl' : ''}`;
}

// `{ "<system>": "<SHA-256 of its archive>" }`. A commit that is no release has an empty list, and a damaged list names no archive.
function archiveHashes() {
  try { return { ...JSON.parse(readFileSync(path.join(root, 'programs', 'sha256.json'), 'utf8')) }; } catch { return {}; }
}

// The usage text has the exit code 2. A program with another loader or for a newer C library does not come so far.
const starts = (program) => spawnSync(program, ['--help'], { stdio: 'ignore', windowsHide: true }).status === 2;

// The text for a package folder of another user, for example after `sudo npm install -g --ignore-scripts`.
function writeError(error) {
  if (!['EACCES', 'EPERM', 'EROFS'].includes(error.code)) return error;
  const command = `"${process.execPath}" "${path.join(root, 'scripts', 'asb.mjs')}" --help`;
  return new Error(`ASB has no programs yet, and you cannot write to its folder. Run this one time ${windows ? `as administrator: ${command}` : `in a terminal: sudo ${command}`}`);
}

// Makes `.programs-<process ID>-<random>`, and deletes the ones of starts that were killed.
function makeWorkFolder() {
  const isGone = (id) => { try { process.kill(id, 0); return false; } catch (error) { return error.code === 'ESRCH'; } };
  try {
    for (const name of readdirSync(root)) {
      const id = Number(/^\.programs-(\d+)-/.exec(name)?.[1]);
      if (!id || !isGone(id)) continue;
      try { rmSync(path.join(root, name), { recursive: true, force: true }); } catch { /* The folder of another user stays. */ }
    }
    return mkdtempSync(path.join(root, `.programs-${process.pid}-`));
  } catch (error) { throw writeError(error); }
}

// Writes the programs of a checked archive (gzip, ustar) to `bin`. A signal ends this script only after its work folder is gone.
async function unpack(archive) {
  const received = [];
  const keep = (signal) => received.push(signal);
  for (const signal of SIGNALS) process.on(signal, keep);
  let work;
  try {
    work = makeWorkFolder();
    const bin = path.join(work, 'bin');
    mkdirSync(bin);
    const tar = gunzipSync(archive);
    for (let at = 0; tar[at];) {
      const field = (from, to) => tar.toString('latin1', at + from, at + to).split('\0')[0];
      const [name, size] = [field(0, 100), Number.parseInt(field(124, 136), 8)];
      if (!/^asb(-[a-z]+)?(\.exe)?$/.test(name)) throw new Error('The package has no programs for this system.');
      writeFileSync(path.join(bin, name), tar.subarray(at + 512, at + 512 + size));
      chmodSync(path.join(bin, name), 0o755);
      at += 512 + Math.ceil(size / 512) * 512;
    }
    const name = path.basename(programFile('asb'));
    const programs = ['asb-musl', name].filter((item) => existsSync(path.join(bin, item)));
    if (!programs.some((item) => starts(path.join(bin, item)))) throw new Error('The ASB program does not start on this system.');
    // Another start can have the same program there already, and Windows replaces no program that runs.
    const move = (from, to) => {
      mkdirSync(path.dirname(to), { recursive: true });
      try { renameSync(from, to); } catch (error) { if (!existsSync(to)) throw error; }
    };
    // The Codex plugin can start only a program in its own folder.
    copyFileSync(path.join(bin, name), path.join(work, name));
    move(path.join(work, name), path.join(root, 'bridge', 'bin', name));
    // Each of these two says that all programs are there, so they come last.
    for (const item of [...readdirSync(bin).filter((other) => !programs.includes(other)), ...programs]) move(path.join(bin, item), path.join(root, 'bin', item));
  } finally {
    if (work) rmSync(work, { recursive: true, force: true });
    // The handler of a signal that came runs only after a whole turn of the event loop.
    for (let turn = 0; turn < 2; turn += 1) await new Promise(setImmediate);
    for (const signal of SIGNALS) process.off(signal, keep);
    if (received.length) process.kill(process.pid, received[0]);
  }
}

// Unpacks the programs of this package when they are not there yet. False when the package has no archive for this system.
async function addPrograms() {
  if (existsSync(programFile('asb'))) return true;
  const name = `programs/${system()}.tar.gz`;
  if (!existsSync(path.join(root, name))) return false;
  const archive = readFileSync(path.join(root, name));
  if (sha256(archive) !== archiveHashes()[system()]) throw new Error(`This file of the package is damaged: ${name}`);
  await unpack(archive);
  return true;
}

// Ends with a signal for the whole group of processes, as the program does. `/bin/sh` waits here for a line that never comes, and ends with this script.
function startProbe() {
  if (windows) return null;
  const probe = spawn('/bin/sh', ['-c', 'read -r line'], { stdio: ['pipe', 'ignore', 'ignore'] });
  probe.on('error', () => { /* Without it, each signal goes to the program. */ });
  probe.unref();
  probe.stdin?.unref();
  return probe;
}

// The Node.js for the program. An ASB_NODE that names no program is from a Node.js that is gone, and 1.x runs with the one of this script then.
function nodeProgram() {
  const node = process.env.ASB_NODE;
  try { accessSync(node, constants.X_OK); if (statSync(node).isFile()) return node; } catch { /* It is not there. */ }
  return process.execPath;
}

// Runs the program in place of this script, with the same input, output, and environment, and ends as it ends.
function start(args) {
  const [program, fallback] = [programFile('asb'), programFile('asb-musl')];
  const command = existsSync(fallback) && !starts(program) ? fallback : program;
  // A signal for this script alone goes to the program. One for the group (Ctrl+C, systemd, `kill -- -<group>`) is there already, and a second one would end the
  // program in the middle of its shutdown. Node.js does not tell the difference, but the probe does. Windows gives Ctrl+C to all processes of a console.
  const pass = async (signal) => {
    if (windows) { if (signal === 'SIGTERM') child.kill(signal); return; }
    const seen = probe;
    await new Promise((resolve) => { seen.once('exit', resolve); setTimeout(resolve, 250).unref(); });
    if (!seen.signalCode) child.kill(signal);
    else if (probe === seen) probe = startProbe();
  };
  // Before the program starts: a signal that ends only this script would leave the program alone.
  for (const signal of SIGNALS) process.on(signal, pass);
  const child = spawn(command, args, { stdio: 'inherit', windowsHide: true, env: { ...process.env, ASB_NODE: nodeProgram() } });
  // After the program, so that no signal is lost. A signal for the group between these two starts ends a program that is too new for a handler of its own.
  let probe = startProbe();
  return new Promise((resolve, reject) => {
    child.once('error', reject);
    child.once('exit', (code, signal) => {
      for (const name of SIGNALS) process.off(name, pass);
      probe?.kill('SIGKILL');
      if (signal) process.kill(process.pid, signal);
      resolve(code ?? 1);
    });
  });
}
// The end of the same part.

// 1.x reads the version when it loads. So a damaged package ends the updater here: the log has this error, and the old engine says that the update did not finish.
JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8')).version;
const plan = JSON.parse(process.argv[2]);
const { directory, build, from } = plan;
const startedAtMs = Date.now();
// The engine checked the build. It names the folder that goes at the end.
if (!/^[0-9a-f]{40}$/.test(build)) throw new Error('ASB cannot read this update.');
const removeFolder = () => rmSync(path.join(directory, build), { recursive: true, force: true, maxRetries: 5 });
let hasFailed = false;
try {
  if (!await addPrograms()) throw new Error(`ASB has no programs for this system: ${system()}.`);
  process.exitCode = await start(['asb-update', process.argv[2]]);
} catch (error) {
  console.error(error.stack);
  // The old engine shows this sentence (src/machine-update.mjs of 1.x reads the file).
  const file = path.join(directory, 'state.json');
  const state = { schema: 1, state: 'failed', build, from, startedAtMs, error: error.code ? 'The installation failed.' : error.message.slice(0, 200) };
  writeFileSync(`${file}.tmp`, `${JSON.stringify(state)}\n`, { mode: 0o600 });
  renameSync(`${file}.tmp`, file);
  hasFailed = true;
  process.exitCode = 1;
}
// The updater deletes the folder itself, but Windows deletes no program that runs. An error here changes no saved result.
if (windows || hasFailed) removeFolder();
