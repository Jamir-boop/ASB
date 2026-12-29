#!/usr/bin/env node
// Starts the `asb` program of this package. npm links this file as `asb`, and files that ASB 1.x left on a disk name it.
// An npm install from GitHub has no programs, only the list of their hashes. Then this script gets them one time from the release with the version of this
// package. No other install downloads something.
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { accessSync, chmodSync, constants, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, renameSync, rmSync, statSync, utimesSync, writeFileSync, writeSync } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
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

const NEWEST = 'npm install -g --install-links "github:Jamir-boop/ASB#semver:^2"';
const MAX_ARCHIVE_BYTES = 128 * 1024 * 1024;
// No setting changes this address. A test gives another `https.get`.
const releaseFile = (version, name) => `https://github.com/Jamir-boop/ASB/releases/download/v${version}/${name}`;
const packageVersion = () => JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8')).version;

async function getFile(url, redirects = 5) {
  const response = await new Promise((resolve, reject) => {
    const request = https.get(url, { agent: false, timeout: 30_000 }, resolve);
    request.on('timeout', () => request.destroy(new Error('The server does not answer.')));
    request.on('error', reject);
  });
  if (response.statusCode >= 300 && response.statusCode < 400 && response.headers.location && redirects) {
    response.destroy();
    const next = new URL(response.headers.location, url);
    if (next.protocol !== 'https:') throw new Error('The server names an address without HTTPS.');
    return getFile(next.href, redirects - 1);
  }
  if (response.statusCode !== 200) { response.destroy(); throw new Error(`The server answers with the code ${response.statusCode}.`); }
  const chunks = [];
  let size = 0;
  for await (const chunk of response) {
    chunks.push(chunk);
    size += chunk.length;
    if (size > MAX_ARCHIVE_BYTES) { response.destroy(); throw new Error('The file is too large.'); }
  }
  return Buffer.concat(chunks);
}

// Gets one archive of the release, checks it, and saves it in the package.
async function getArchive(name) {
  const version = packageVersion();
  const file = `${name}.tar.gz`;
  const url = releaseFile(version, file);
  try {
    const archive = await getFile(url);
    // npm can put another version here during the download, so the list is read now.
    if (sha256(archive) !== archiveHashes()[name]) throw new Error('The file is not the one of this version.');
    const work = makeWorkFolder();
    try {
      writeFileSync(path.join(work, file), archive);
      renameSync(path.join(work, file), path.join(root, 'programs', file));
    } finally { rmSync(work, { recursive: true, force: true }); }
    return archive;
  } catch (error) {
    const reason = String(error.message || error.code).replace(/\.?$/, '.');
    throw new Error(`ASB cannot get its programs from ${url}: ${reason} Try again, or run: npm install -g ${releaseFile(version, `agent-switch-board-${version}.tgz`)}`);
  }
}

// This PC needs the archives of the other systems to update the other machines of its group. No start waits for them, so this script gets them in a process of
// its own. An archive that does not come is no error: a member of the group can send it later.
const OTHER_ARCHIVES = 'get-other-archives';
function startOtherArchives() {
  if (Object.keys(archiveHashes()).every((name) => name === system())) return;
  const child = spawn(process.execPath, [fileURLToPath(import.meta.url), OTHER_ARCHIVES], { cwd: path.parse(root).root, detached: true, stdio: 'ignore', windowsHide: true });
  child.on('error', () => { /* As an archive that does not come. */ });
  child.unref();
}
async function getOtherArchives() {
  // A server that sends a few bytes now and then does not hold this process for ever.
  setTimeout(() => process.exit(), 60 * 60_000).unref();
  const isMissing = (name) => name !== system() && !existsSync(path.join(root, 'programs', `${name}.tar.gz`));
  await Promise.allSettled(Object.keys(archiveHashes()).filter(isMissing).map(getArchive));
}

// Gets the programs of this system. One start downloads, and the others wait for it.
async function download() {
  // The folder of the start that downloads. It is new each second, so that an old one is from a start that was killed, or that stands still.
  const lock = path.join(root, '.download');
  let owners = 0;
  for (;;) {
    try { mkdirSync(lock); break; } catch (error) {
      if (error.code !== 'EEXIST') throw writeError(error);
    }
    const changedAtMs = statSync(lock, { throwIfNoEntry: false })?.mtimeMs ?? Date.now();
    // Also after the clock went back.
    if (Math.abs(Date.now() - changedAtMs) > 15_000) {
      // Of all starts that see this old folder, one can make the folder with the name of its time. It also makes the old folder new.
      try { mkdirSync(path.join(lock, String(changedAtMs))); owners = readdirSync(lock).length; break; } catch (error) {
        if (!['EEXIST', 'ENOENT'].includes(error.code)) throw writeError(error);
      }
    }
    await delay(200);
    if (await addPrograms()) return;
  }
  // Another start can take the folder when this one stands still (Ctrl+Z, or the sleep of the PC). It makes one more folder in it.
  const isOwner = () => { try { return readdirSync(lock).length === owners; } catch { return false; } };
  const beat = setInterval(() => { const now = new Date(); try { if (isOwner()) utimesSync(lock, now, now); } catch { /* The end of the download. */ } }, 1000);
  const remove = () => { if (isOwner()) rmSync(lock, { recursive: true, force: true }); };
  const stop = (signal) => { remove(); process.kill(process.pid, signal); };
  for (const signal of SIGNALS) process.once(signal, stop);
  try {
    // Another start can be done since the last look.
    if (await addPrograms()) return;
    console.error(`ASB gets its programs one time from ${releaseFile(packageVersion(), '')}`);
    await unpack(await getArchive(system()));
    startOtherArchives();
    return;
  } catch (error) {
    if (isOwner()) throw error;
  } finally {
    clearInterval(beat);
    for (const signal of SIGNALS) process.off(signal, stop);
    remove();
  }
  // The start that took the folder has the programs, or gets them now.
  await download();
}

// An agent or a board waits for these commands, so they never download.
const isWaitedFor = ([word = '']) => ['agent', 'bridge-process', 'codex-mcp', 'codex-hook', '--follow'].includes(word) || path.isAbsolute(word);

// What a hook of an agent prints when it has nothing to say.
function neutralAnswer([word, hook, event]) {
  if (word !== 'agent' || ['install', 'remove', 'status'].includes(event)) return null;
  return { 'agy-hook': event === 'PreToolUse' ? '{"decision":"ask"}\n' : '{}\n', 'agy-title': 'agy', 'mcode-hook': '{}\n' }[hook] ?? null;
}

export async function main(args = process.argv.slice(2)) {
  if (args[0] === OTHER_ARCHIVES) { await getOtherArchives(); return 0; }
  const isPostinstall = args[0] === 'asb-features' && process.env.npm_lifecycle_event === 'postinstall';
  try {
    if (!await addPrograms()) {
      const hashes = archiveHashes();
      // A source folder has no programs, and its version can be the one of a release.
      if (!Object.keys(hashes).length || path.basename(path.dirname(root)) !== 'node_modules') {
        throw new Error(`This folder is no release of ASB, or its files are damaged, so it has no programs. Install the newest release: ${NEWEST}`);
      }
      if (!hashes[system()]) throw new Error(`ASB has no programs for this system: ${system()}.`);
      if (isWaitedFor(args)) throw new Error('ASB has no programs yet. Run asb one time in a terminal to get them.');
      await download();
    }
    const code = await start(args);
    return isPostinstall ? 0 : code;
  } catch (error) {
    const answer = neutralAnswer(args);
    if (answer !== null) { writeSync(1, answer); return 0; }
    // The updater shows this sentence too, so the next step is only here.
    console.error(error.message.startsWith('This file of the package is damaged') ? `${error.message}. Install ASB again: ${NEWEST}` : error.message);
    // npm must finish the install. The first start says the error again.
    return isPostinstall ? 0 : 1;
  }
}

// npm links bin files, so the entry check compares real paths.
if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) process.exitCode = await main();
