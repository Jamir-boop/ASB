// Makes runtime-text.json: the error texts of Node.js and Bun for made-up faults. Each fault really happens, in a new temporary folder or on 127.0.0.1.
// Use (Linux, not as root, with bun and cc on PATH): ASB_BASELINE=<baseline folder> node make-runtime-text.mjs [<random JSON texts>] > runtime-text.json
// A larger count or another SEED gives a longer check: `ASB_RUNTIME_TEXT=<file> cargo test -p asb-core --test baseline runtime_text`.
import { execFile, execFileSync, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import util from 'node:util';

const inBun = Boolean(process.versions.bun);
const folder = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-runtime-text-'));
const at = (name) => name.replace('<d>', folder);
const clean = (text) => text.replaceAll(folder, '<d>').toWellFormed();
const fault = async (run) => { try { await run(); } catch (error) { return error; } return null; };
const message = async (run) => { const error = await fault(run); return error && clean(error.message); };
const messageAndCode = async (run) => { const error = await fault(run); return [error && clean(error.message), error && error.code]; };

// The folder that tests/baseline/runtime_text.rs also makes.
fs.mkdirSync(at('<d>/dir/sub'), { recursive: true });
fs.writeFileSync(at('<d>/file'), 'x');
fs.writeFileSync(at('<d>/private'), 'x', { mode: 0 });
fs.symlinkSync(at('<d>/loop'), at('<d>/loop'));
fs.symlinkSync(at('<d>/not-mounted'), at('<d>/dangling'));
fs.symlinkSync(at('<d>/file'), at('<d>/file-link'));
fs.writeFileSync(at('<d>/no-interpreter'), '#!/made-up/none\n', { mode: 0o755 });
fs.mkdirSync(at('<d>/closed'));
fs.writeFileSync(at('<d>/closed/file'), 'x');
fs.chmodSync(at('<d>/closed'), 0o500);

const { O_RDONLY, O_NOFOLLOW } = fs.constants;
const calls = {
  readFile: (a) => fsp.readFile(a), readFileSync: (a) => fs.readFileSync(a), openNoFollow: async (a) => (await fsp.open(a, O_RDONLY | O_NOFOLLOW)).close(),
  readdir: (a) => fsp.readdir(a), readdirSync: (a) => fs.readdirSync(a), readdirRecursive: (a) => fsp.readdir(a, { recursive: true }),
  stat: (a) => fsp.stat(a), lstat: (a) => fsp.lstat(a), access: (a) => fsp.access(a, fs.constants.X_OK), readlink: (a) => fsp.readlink(a),
  mkdir: (a) => fsp.mkdir(a), mkdirRecursive: (a) => fsp.mkdir(a, { recursive: true }), mkdirSyncRecursive: (a) => fs.mkdirSync(a, { recursive: true }), rmdir: (a) => fsp.rmdir(a), unlink: (a) => fsp.unlink(a), chmod: (a) => fsp.chmod(a, 0o600),
  rename: (a, b) => fsp.rename(a, b), link: (a, b) => fsp.link(a, b), symlink: (a, b) => fsp.symlink(a, b), copyNew: (a, b) => fsp.copyFile(a, b, fs.constants.COPYFILE_EXCL),
  writeNew: (a) => fsp.writeFile(a, 'x', { flag: 'wx' }), write: (a) => fsp.writeFile(a, 'x'), rm: (a) => fsp.rm(a), rmForce: (a) => fsp.rm(a, { force: true }), rmSyncForce: (a) => fs.rmSync(a, { force: true }), rmSync: (a) => fs.rmSync(a), realpathSync: (a) => fs.realpathSync(a),
};
const one = ['<d>/none', '<d>/none/x', '<d>/file', '<d>/file/x', '<d>/dir', '<d>/loop', '<d>/private', '<d>/closed/file', '<d>/closed/x/y', '<d>/closed/x/y/z', '<d>/closed//x//y/', '<d>/closed/x/', '<d>/file/', '<d>/dangling', '<d>/dangling/', '<d>/dangling/x', '<d>/dangling/x/y', '<d>/loop/x', `<d>/${'n'.repeat(300)}`, '/proc/1/environ', '<d>/a\0b', '', `/x\0${'y'.repeat(150)}`, '/\0"\\\b\t\n\v\f\r\x1f\x7fé😀\u2028\u2029\ufeff'];
const two = [['<d>/none', '<d>/x'], ['<d>/file', '<d>/dir'], ['<d>/file', '<d>/none/x'], ['<d>/file', '<d>/closed/x'], ['<d>/file', '<d>/private'], ['<d>/dir', '<d>/file'], ['<d>/a\0b', '<d>/c\0d'], ['<d>/none', '<d>/c\0d'], ['', '<d>/x'], ['<d>/none', ''], ['', '']];
// These would change the folder.
const skipped = new Set(['unlink <d>/file', 'unlink <d>/private', 'unlink <d>/loop', 'unlink <d>/no-interpreter', 'chmod <d>/file', 'chmod <d>/private', 'chmod <d>/dir', 'write <d>/file', 'rmSyncForce <d>/file',
  'rmSyncForce <d>/private', 'rmSyncForce <d>/loop', 'mkdir <d>/none', 'mkdirRecursive <d>/none', 'mkdirRecursive <d>/none/x', 'mkdirSyncRecursive <d>/none', 'mkdirSyncRecursive <d>/none/x', 'rmSync <d>/file', 'rmSync <d>/private', 'rmSync <d>/loop',
  'unlink <d>/dangling', 'write <d>/dangling', 'rmSyncForce <d>/dangling', 'rmSync <d>/dangling', 'write <d>/none', 'writeNew <d>/none', 'rename <d>/file <d>/private',
  // The process folder.
  'realpathSync ',
  'rm <d>/file', 'rm <d>/private', 'rm <d>/loop', 'rm <d>/dangling', 'rmForce <d>/file', 'rmForce <d>/private', 'rmForce <d>/loop', 'rmForce <d>/dangling']);
async function files() {
  const rows = [];
  for (const [name, call] of Object.entries(calls)) {
    for (const args of (call.length === 2 ? two : one.map((file) => [file])).filter((args) => !skipped.has(`${name} ${args.join(' ')}`))) rows.push([name, args, ...await messageAndCode(() => call(...args.map(at)))]);
  }
  rows.push(['write', ['/dev/full'], ...await messageAndCode(() => calls.write('/dev/full'))]);
  // Each call makes its own new folder, so these come last.
  for (const name of ['mkdirRecursive', 'mkdirSyncRecursive']) {
    for (const [index, target] of ['file/x', 'file/x/y', 'file-link/x', 'file-link', 'dangling/x', 'loop/x', 'dir/new'].entries()) {
      const args = [`<d>/${name}-${index}/../${target}`];
      rows.push([name, args, ...await messageAndCode(() => calls[name](...args.map(at)))]);
    }
  }
  return rows;
}

// Paths near the two limits of Bun, 4096 bytes for a path and for a text. A row has the length and the two ends of the text.
async function longPaths() {
  const rows = [];
  for (const name of ['mkdirSyncRecursive', 'rmSync', 'rmSyncForce', 'readFileSync', 'lstat', 'unlink', 'chmod', 'readdirSync', 'realpathSync', 'rename', 'rename to']) {
    for (const unit of ['z/', '😀/']) {
      for (const size of [4052, 4053, 4054, 4055, 4056, 4094, 4095, 4096, 4241]) {
        const units = Math.floor((size - 9) / Buffer.byteLength(unit));
        const file = `/made-up/${unit.repeat(units)}${'w'.repeat(size - 9 - units * Buffer.byteLength(unit))}`;
        const error = await fault(() => name === 'rename to' ? calls.rename('/made-up', file) : calls[name](file, '/made-up'));
        rows.push([name, unit, size, error && [error.code, error.message.length, error.message.slice(0, 60).toWellFormed(), error.message.slice(-9).toWellFormed()]]);
      }
    }
  }
  return rows;
}

const long = `\0${'y'.repeat(150)}`;
const programs = [['made-up-none', []], ['<d>/none', ['a']], ['<d>/file', []], ['<d>/dir', []], ['<d>/file/x', []], ['<d>/loop', []], ['<d>/no-interpreter', []], ['/bin/true', ['<long>']],
  ['/bin/sh', ['-c', 'exit 3']], ['/bin/sh', ['-c', 'echo out; echo err >&2; exit 3']], ['/bin/sh', ['-c', "printf 'a\\nb' >&2; exit 1"]], ['/bin/sh', ['-c', 'kill -9 $$']], ['/bin/sleep', ['5'], { timeout: 100 }],
  ['/bin/sh', ['-c', 'echo 0123456789'], { maxBuffer: 5 }], ['/bin/sh', ['-c', 'exit 0'], { cwd: '<d>/none' }], ['/bin/sh', ['-c', 'exit 3'], { cwd: '' }],
  ['', []], [`a${long}`, []], ['/bin/true', ['a', `b${long}`]], ['/bin/true', [], { cwd: `/x${long}` }]];
// `execFileSync` counts both pipes together.
const limits = [['printf 123456; printf 123456 >&2', 11], ['printf 123456; printf 123456 >&2', 12], ['printf 12345678901', 10], ['printf 1234567890', 10], ['printf 12345678901 >&2', 10], ["printf 'éééé'", 7], ["printf 'éééé'", 8], ["printf '\\377\\377\\377'", 3],
  ["printf '\\303'; sleep 0.2; printf '\\251\\303'", 2], ['printf 12345678901; exit 3', 10], ['head -c 700000 /dev/zero; head -c 700000 /dev/zero >&2', 1024 * 1024]];
async function runs(run) {
  const rows = [];
  for (const [program, args, options = {}] of programs) {
    const error = await fault(() => run(at(program), args.map((arg) => arg.replace('<long>', 'x'.repeat(200_000))), { stdio: ['ignore', 'pipe', 'pipe'], ...options, ...(options.cwd ? { cwd: at(options.cwd) } : {}) }));
    rows.push([program, args, options, clean(error.message), typeof error.code === 'string' ? error.code : null]);
  }
  return rows;
}

// The search for a program on `PATH`, and files that the system cannot start: the output or the error.
const second = '#!/bin/sh\necho second $0 $1\n';
const searchFiles = [['bin/plain', 'echo "[]"\n', 0o755], ['bin/empty', '', 0o755], ['bin/damaged', '\x7fELF 2>/dev/null\necho damaged\n', 0o755], ['bin/no-interpreter', '#!/made-up/none\n', 0o755], ['bin/closed', second, 0o644], ['bin/first', second, 0o755],
  ...['plain', 'no-interpreter', 'closed', 'dir', 'loop'].map((name) => [`second/${name}`, second, 0o755])];
const both = '<d>/bin:<d>/second';
// The name, `PATH` (null: the one of this process), and the working folder.
const searches = [...['plain', 'empty', 'damaged', 'no-interpreter', 'closed', 'first', 'dir', 'none'].map((name) => [name, both, null]), ...['plain', 'no-interpreter', 'closed', 'dir', 'loop', 'x'.repeat(300)].map((name) => [name, '<d>/bin', null]),
  ...['plain', 'empty', 'damaged', 'no-interpreter', 'closed', 'first', 'dir', 'loop', 'none'].map((name) => [`<d>/bin/${name}`, null, null]), ['./plain', null, '<d>/bin'], ['./first', null, '<d>/bin'], ['first', 'bin', '<d>'], ['first', ':/made-up', '<d>/bin'],
  ['first', '/made-up', '<d>/bin'], ['true', '', null], ['true', '/bin/', '<d>/none'], ['none', '/bin', '<d>/none'], ['none', null, null], ['true', null, null],
  // The process folder is <d>/bin.
  ...['.', './', ':.', '<d>/bin//', '<d>/bin/.'].map((search) => ['first', search, null]), ...['../second', '..//second/', '<d>/bin/../second'].map((search) => ['closed', search, null]), ['first', './bin', '<d>/'], ['first', '.', '<d>/bin']];
async function searchRuns() {
  fs.mkdirSync(at('<d>/bin/dir'), { recursive: true });
  fs.mkdirSync(at('<d>/second'));
  fs.symlinkSync(at('<d>/bin/loop'), at('<d>/bin/loop'));
  for (const [name, text, mode] of searchFiles) fs.writeFileSync(at(`<d>/${name}`), text, { mode });
  process.chdir(at('<d>/bin'));
  const rows = [];
  for (const [program, search, cwd] of searches) {
    const options = { ...(search === null ? {} : { env: { PATH: search.replaceAll('<d>', folder) } }), ...(cwd ? { cwd: at(cwd) } : {}) };
    // Bun throws some start errors at once.
    const run = (async () => util.promisify(execFile)(at(program), ['a'], options))();
    rows.push([program, search, cwd, ...await run.then(({ stdout }) => [clean(stdout), null], (error) => [clean(error.message), typeof error.code === 'string' ? error.code : null])]);
  }
  return rows;
}

const parseError = (text) => { try { JSON.parse(text); return null; } catch (error) { return error.message.toWellFormed(); } };

const listen = async (server, ...where) => { server.listen(...where); await once(server, 'listening'); return server; };
const connect = (...where) => message(async () => { const socket = net.createConnection(...where); await once(socket, 'connect'); });

// A path and a name of these many bytes, with no folder, no file, a file, or a server. Node.js looks at the path. Bun looks at the name, whose limit
// is 89 to 92 bytes, less with a large number of open files.
async function longSockets() {
  const rows = [];
  const live = at('<d>/live');
  const server = await listen(net.createServer((socket) => socket.destroy()), live);
  for (const [size, name] of [[107, 30], [108, 30], [109, 30], [150, 89], [150, 92], [250, 30]]) {
    const directory = path.join(folder, 'd'.repeat(size - name - 2 - Buffer.byteLength(folder)));
    const file = path.join(directory, 'n'.repeat(name));
    const add = async (kind) => rows.push([size, name, kind, (await connect(file))?.replace(path.relative(folder, file), '<long>') ?? null]);
    await add('no folder');
    fs.mkdirSync(directory);
    await add('nothing');
    fs.writeFileSync(file, '');
    await add('file');
    fs.renameSync(live, file);
    await add('server');
    fs.renameSync(file, live);
  }
  server.close();
  return rows;
}

if (inBun) {
  const { json, replies } = JSON.parse(await Bun.stdin.text());
  const [silent, closed, refused] = [net.createServer().listen(0, '127.0.0.1'), net.createServer((socket) => socket.once('data', () => socket.end())).listen(0, '127.0.0.1'), net.createServer().listen(0, '127.0.0.1')];
  await Promise.all([silent, closed, refused].map((server) => once(server, 'listening')));
  const port = refused.address().port;
  await new Promise((resolve) => refused.close(resolve));
  const fetches = [
    ['refused', await fault(() => fetch(`http://127.0.0.1:${port}/`))], ['closed', await fault(() => fetch(`http://127.0.0.1:${closed.address().port}/`))],
    ['timeout', await fault(() => fetch(`http://127.0.0.1:${silent.address().port}/`, { signal: AbortSignal.timeout(100) }))],
  ].map(([name, error]) => [name, String(error.code), error.message]);
  closed.close();
  const kill = await Promise.all([[1, 0], [2 ** 22 + 5, 0]].map(async ([pid, signal]) => { const error = await fault(() => process.kill(pid, signal)); return [error.code, error.message]; }));
  const socketServer = await listen(net.createServer(), at('<d>/socket'));
  const sockets = [];
  for (const file of ['<d>/socket', '<d>/file', '<d>/dir', '<d>/dangling', '<d>/none/x', '<d>/file/x', '<d>/loop/x', '<d>/closed/x', '/proc/x', `<d>/${'n'.repeat(120)}`]) {
    sockets.push(['listen', file, await message(() => listen(net.createServer(), at(file)))]);
    if (file !== '<d>/socket') sockets.push(['connect', file, await connect(at(file))]);
  }
  socketServer.close();
  // At once: `process.exit` drops the rest of a text that is still on its way.
  fs.writeFileSync(1, JSON.stringify({ json: json.map(parseError), replies: await Promise.all(replies.map((text) => message(() => new Response(text).json()))),
    files: await files(), longPaths: await longPaths(), runs: await runs(util.promisify(execFile)), searchRuns: await searchRuns(), kill, fetches, sockets, longSockets: await longSockets() }));
  fs.chmodSync(at('<d>/closed'), 0o700);
  fs.rmSync(folder, { recursive: true });
  process.exit(0);
}

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261222);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];

const parts = ['{', '}', '[', ']', ',', ':', '"a"', '"b":', '{"a":1', '[1', '1', '0', '-', '.5', '1.5', 'e3', '1e', 'E+', 'true', 'fals', 'null', 'nul', 'x', '$_1', ' ', '\n', '\r', '\r\n', '\t', '"', '"a', '\\', '"\\u0041"',
  '"\\u00', '"\\ud83d', '\\ude00"', '\\x', "'", 'é', '"é"', '😀', '"😀"', '\u2028', '\ufeff', '\u200c', '\u200d', '\u0000', '\u0001', '(', ';', '=', '/', 'NaN', 'undefined', '"long text of a value"'];
const valid = ['{"schema":1,"token":"made-up","list":[1,2.5,-3e-7,true,null],"name":"é 😀"}', '{\n  "hooks": {\n    "PreToolUse": [],\n    "Stop": [ { "a": "\\u00e9\\n" } ]\n  },\n  "enabled": true\n}\n', '[{"a":{"b":[[],{}]}},"x\\\\y",false,0.10]'];
const mutated = () => {
  const text = pick(valid);
  const [start, size] = [int(text.length), int(4)];
  return pick([() => text.slice(0, start), () => text.slice(0, start) + text.slice(start + 1 + size), () => text.slice(0, start) + pick(parts) + text.slice(start), () => text.slice(0, start) + pick(parts) + text.slice(start + size)])().toWellFormed();
};
const json = ['', ' ', '\r\n', 'undefined', 'NaN', 'Infinity', '[object Object]', ' NaN', 'x', 'tru', 'trux', 'tru1', 'tru"', 'tru-', 'tru ', 'fals\n', 'true1', '[true1]', '-', '-x', '-"', '01', '-01', '[01]', '00', '1.', '1.x', '1e', '1ex', '1e+', '[1e+]', '1e+x',
  '"', '"a', '"\\', '"\\u', '"\\u1', '"\\u12x4"', '"\\ud83d\\u12"x', '"\\ud83d\\x"', '"\\é"', '"\\Ā"', '"\\😀"', '"\\u😀123"', '"\\\n"', '"\\0"', '"\n"', '"\u0000"', '\u0000', '\ufeff{}', '{}\ufeff', "'a'", "{'a':1}", '"\\\'"', '{', '{"a"', '{"a":', '{"a":1', '{"a":1,', '{"a":1,}', '{,', '{1:2}',
  '{"a" 1}', '{"a":1 "b":2}', '{"a":,}', '{"a":}', '{"a":1]', '[', '[1', '[1,', '[1,]', '[,', '[1 2]', '[1}', '[]]', '[[]', '{} {}', '1 é', '1 "a', '1 -', '{"a":1 "b\\q"}', 'a-b', '(', ')', ';', '=', '.', '/', '\u00a0', '\r"a" x\r\n\n y', '{\r\n"a":1\r"b"}', '"é😀" x', '\n\n[1,\n 😀]',
  ...[199, 200, 201, 500].map((size) => 'x'.repeat(size)), 'tru\u200de x', 'a\u200cb', 'E\u200dNaN', '\u200db', 'true\u200d', ...[99, 100, 101].flatMap((size) => ['a\u200d'.repeat(size), `${'a\u200d'.repeat(size)}é`, `a${'a\u200d'.repeat(size)}`]), ...[19, 20, 21, 22].flatMap((size) => [0, 9, 10, 11, size - 11, size - 10, size - 9, size - 1].map((place) => `${' '.repeat(place)}x${' '.repeat(size - place - 1)}`)),
  ...[7, 8, 9, 10].flatMap((size) => [`${'é'.repeat(size)}x`, `["${'😀'.repeat(size)}",x,"${'😀'.repeat(size)}"]`, `["a${'😀'.repeat(size)}",x,"a${'😀'.repeat(size)}"]`]),
  ...Array.from({ length: Number(process.argv[2] ?? 300) }, () => (random() < 0.5 ? mutated() : Array.from({ length: 1 + int(8) }, () => pick(parts)).join('').toWellFormed()))];
const replies = ['', ' ', '\n', '{', 'x', '{"a":1}x', '"a'];
const bun = JSON.parse(execFileSync('bun', [fileURLToPath(import.meta.url)], { input: JSON.stringify({ json, replies }), maxBuffer: 2 ** 30 }));
const v8 = json.map(parseError);
if (v8.some((text, index) => (text === null) !== (bun.json[index] === null))) throw new Error('Node.js and Bun do not accept the same texts.');

// What Node.js prints for a `JSON.parse` that no code catches, up to the stack.
const uncaught = json.filter((text, index) => v8[index] !== null && index % Math.ceil(json.length / 500) === 0).concat('\t"é"\t😀 x', '\r\r x', '\n\r\r\nx', '"a\r\n"', '"a\r"', '1\u2028\u2029 x', '[1,\u2029', 'é\u2028', '"é\n"', '"éé\n"', '1 \u0000', '\u0000x', '1\u0000 x', '"a\u0000b" x', '\t\u0000',
  ...[1018, 1019, 1020, 1021, 3000].flatMap((size) => [`${' '.repeat(size)}x`, `${'\t'.repeat(size)}x`])).map((text) => {
  const { stderr } = spawnSync(process.execPath, ['-e', "JSON.parse(require('fs').readFileSync(0, 'utf8'))"], { input: text, encoding: 'utf8' });
  return [text, stderr.slice(0, stderr.lastIndexOf('\n    at JSON.parse (<anonymous>)'))];
});

// The connections of Node.js.
const place = (text, port) => text.replaceAll(String(port), '<port>');
const taken = await listen(net.createServer(), 0, '127.0.0.1');
const port = taken.address().port;
const network = [
  ['listen', '127.0.0.1:<port>', place(await message(() => listen(net.createServer(), port, '127.0.0.1')), port)], ['listen', '192.0.2.1:0', await message(() => listen(net.createServer(), 0, '192.0.2.1'))],
  // The system refuses these addresses at once, also with no network.
  ['connect at once', '255.255.255.255:80', await connect(80, '255.255.255.255')], ['connect at once', '[ff02::1]:9', await connect(9, 'ff02::1')],
];
await new Promise((resolve) => taken.close(resolve));
network.push(['connect at once', '127.0.0.1:<port>', place(await connect(port, '127.0.0.1'), port)], ['connect', '127.0.0.1:<port>', place(await connect(port, '127.0.0.1'), port)], ['connect', '[::1]:<port>', place(await connect(port, '::1'), port)], ['connect', '<d>/none', await connect(at('<d>/none'))], ['connect', '<d>/file', await connect(at('<d>/file'))],
  ['kill', '4194309', await message(() => process.kill(4194309, 0))], ['kill', '1', await message(() => process.kill(1, 0))]);

// The program search of the baseline with the Windows rules.
const { findExecutable } = await import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src/platform-paths.mjs')));
fs.symlinkSync(at('<d>/foo.exe'), at('<d>/foo.exe'));
const search = [];
for (const platform of ['linux', 'win32']) for (const [name, folders] of [['foo', '<d>'], ['x', '<d>/loop'], ['x', `<d>/${'n'.repeat(300)}`], ['x', '<d>/none;<d>/file;<d>/closed'], ['foo.exe', '<d>']]) {
  search.push([platform, name, folders, await message(() => findExecutable(name, { platform, env: { PATHEXT: '.EXE' }, searchPath: at(folders) }))]);
}

// A private file whose temporary name, or whose path, is too long.
const { writePrivateJson } = await import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src/usage-scan-cache.mjs')));
const privateFiles = [];
for (const [kind, size] of [...[238, 239, 245, 255, 256].map((size) => ['name', size]), ...[4078, 4079, 4095, 4096].map((size) => ['path', size])]) {
  const rest = size - 101 - folder.length;
  const count = Math.floor(rest / 100) - 1;
  const file = kind === 'name' ? `${folder}/private-files/${'n'.repeat(size)}` : `${folder}/${'d'.repeat(rest - count * 100 - 1)}${`/${'d'.repeat(99)}`.repeat(count)}/${'n'.repeat(100)}`;
  const error = await fault(() => writePrivateJson(file, { a: 1 }));
  privateFiles.push([kind, size, error && error.message.replace(file, '<file>').replace(/[0-9a-f]{12}/, '<hex>')]);
}

// A host name that is too long for libuv, which then asks no name service.
const longHosts = [];
for (const size of [255, 256, 257, 287]) {
  const host = `${'x.'.repeat(size)}`.slice(0, size - 7) + 'invalid';
  const error = await fault(() => new Promise((resolve, reject) => { http.request(`http://${host}/`).on('error', reject).end(); }));
  if ((error.code === 'EINVAL') !== (size > 255)) throw new Error(`${size}: ${error.message}`);
  if (size > 255) longHosts.push([host, error.message]);
}

// A system that refuses the mode of a copy. This library takes the place of `fchmod`.
const refusal = '#include <errno.h>\nint fchmod(int file, unsigned mode) { (void)file; (void)mode; errno = EPERM; return -1; }\n';
execFileSync('cc', ['-shared', '-fPIC', '-o', at('<d>/refusal.so'), '-x', 'c', '-'], { input: refusal });
const copy = "require('fs/promises').copyFile(process.argv[1], process.argv[2], 1).catch((error) => process.stdout.write(error.message))";
const refusedCopy = [[refusal, clean(execFileSync(process.execPath, ['-e', copy, at('<d>/file'), at('<d>/file.asb-backup')], { encoding: 'utf8', env: { ...process.env, LD_PRELOAD: at('<d>/refusal.so') } }))]];

// A disk that reports its error only at the close, or that refuses only the delete, as NFS, SMB, and FUSE can do. This library fails the calls that the name of
// the folder has, with this error number, and it gives an account and a name lookup the error numbers of a broken module.
const diskSource = `#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <pwd.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>
static int fault(const char *path, const char *call) {
  const char *found = strstr(path, call);
  if (found && strchr(found, '/')) errno = atoi(found + strlen(call));
  return found && strchr(found, '/');
}
static int file_fault(int file, const char *call) {
  char link[64], path[4096];
  snprintf(link, sizeof link, "/proc/self/fd/%d", file);
  int old = errno;
  ssize_t size = readlink(link, path, sizeof path - 1);
  errno = old;
  path[size > 0 ? size : 0] = 0;
  const char *name = strrchr(path, '/');
  return name && (strstr(name, ".tmp") || strstr(name, ".asb-backup")) && fault(path, call);
}
static long (*next_syscall)(long, ...);
__attribute__((constructor)) static void start(void) { next_syscall = dlsym(RTLD_NEXT, "syscall"); }
int close(int file) {
  int failed = file_fault(file, "close-");
  int number = errno;
  int result = next_syscall(SYS_close, file);
  if (failed) errno = number;
  return failed ? -1 : result;
}
// libuv closes a file with this function.
long syscall(long number, ...) {
  long values[6];
  va_list list;
  va_start(list, number);
  for (int index = 0; index < 6; index++) values[index] = va_arg(list, long);
  va_end(list);
  return number == SYS_close ? close(values[0]) : next_syscall(number, values[0], values[1], values[2], values[3], values[4], values[5]);
}
ssize_t write(int file, const void *data, size_t size) { return file_fault(file, "write-") ? -1 : next_syscall(SYS_write, file, data, size); }
int unlink(const char *path) { return fault(path, "unlink-") ? -1 : next_syscall(SYS_unlinkat, AT_FDCWD, path, 0); }
int rmdir(const char *path) { return fault(path, "rmdir-") ? -1 : next_syscall(SYS_unlinkat, AT_FDCWD, path, AT_REMOVEDIR); }
int getpwuid_r(uid_t user, struct passwd *record, char *buffer, size_t size, struct passwd **result) { *result = 0; return atoi(getenv("ASB_TEST_NUMBER")); }
int getaddrinfo(const char *host, const char *port, const struct addrinfo *hints, struct addrinfo **result) { errno = atoi(getenv("ASB_TEST_NUMBER")); return EAI_SYSTEM; }
`;
execFileSync('cc', ['-shared', '-fPIC', '-o', at('<d>/disk.so'), '-x', 'c', '-'], { input: diskSource });
const diskScript = `import fs from 'node:fs/promises';
const { writePrivateJson } = await import(process.env.ASB_BASELINE + '/src/usage-scan-cache.mjs');
const { writeTarget } = await import(process.env.ASB_BASELINE + '/src/claude-hook.mjs');
const [operation, file] = process.argv.slice(1);
const calls = {
  // The steps of src/linux-system.mjs:160-167, whose errors do not show.
  atomic: async () => { const temporary = file + '.0123456789ab.tmp'; try { await fs.writeFile(temporary, '{"n":1}', { flag: 'wx', mode: 0o600 }); await fs.rename(temporary, file); } finally { await fs.rm(temporary, { force: true }); } },
  private: () => writePrivateJson(file, { n: 1 }),
  target: async () => writeTarget({ file, info: await fs.lstat(file).catch(() => null) }, { n: 1 }),
  remove: () => fs.rm(file, { force: true }),
};
await calls[operation]().then(() => process.stdout.write('null'), (error) => process.stdout.write(JSON.stringify([error.code, error.message])));`;
const withDisk = (args, env) => execFileSync(process.execPath, args, { encoding: 'utf8', env: { ...process.env, ...env, LD_PRELOAD: at('<d>/disk.so') } });
const diskFaults = [];
for (const [operation, isOld, states] of [['atomic', true, ['close-28', 'close-122', 'close-5', 'close-4', 'write-28', 'write-28-close-5', 'close-28-unlink-1']], ['private', true, ['close-28', 'close-122', 'close-5', 'close-4', 'write-28', 'write-28-close-5', 'close-28-unlink-1']],
  ['target', true, ['close-28', 'close-122', 'close-5', 'close-4', 'write-28', 'write-28-close-5']], ['target', false, ['close-28', 'close-122', 'close-5', 'write-28-close-5']],
  ['remove', true, ['unlink-1', 'unlink-21', 'unlink-13', 'unlink-2', 'unlink-1-rmdir-1', 'unlink-1-rmdir-17', 'unlink-1-rmdir-39', 'unlink-1-rmdir-13', 'unlink-1-rmdir-30', 'unlink-21-rmdir-2']]]) {
  for (const state of states) {
    const place = at(`<d>/${operation}-${isOld}-${state}`);
    fs.mkdirSync(place, { mode: 0o700 });
    if (isOld) fs.writeFileSync(`${place}/settings.json`, '{}', { mode: 0o600 });
    const error = JSON.parse(withDisk(['--input-type=module', '-e', diskScript, operation, `${place}/settings.json`], { ASB_BASELINE: path.resolve(process.env.ASB_BASELINE) }));
    const files = fs.readdirSync(place).sort().map((name) => [name.replace(/[0-9a-f]{12}/, '<hex>'), fs.readFileSync(`${place}/${name}`, 'utf8')]);
    diskFaults.push([operation, isOld, state, error && [error[0], error[1].replaceAll(place, '<f>').replace(/[0-9a-f]{12}/, '<hex>')], files]);
  }
}
const numberScript = `const answer = {};
delete process.env.HOME;
try { require('node:os').homedir(); } catch (error) { answer.home = error.message; }
require('node:dns').lookup('made-up.example', (error) => { answer.lookup = error.message; process.stdout.write(JSON.stringify(answer)); });`;
const oddNumbers = [4096, 100000, 122, -1, -5, 0].map((number) => { const { home, lookup } = JSON.parse(withDisk(['-e', numberScript], { ASB_TEST_NUMBER: String(number) })); return [number, number ? home : null, lookup]; });


// A file system that interrupts calls, and files that change during a read. This library looks at the words in the folder name: `eintr-<call>` fails the first such
// call with EINTR, `short` gives at most 7 bytes at the first read, `eio` fails the second read, and `grow` adds 600,000 letters to the file after the first read.
const interruptSource = `#define _GNU_SOURCE
#include <errno.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>
// The end of the folder with the words, or 0 when they do not have this one.
static const char *has(const char *path, const char *word) {
  const char *place = path ? strstr(path, "/state-") : 0;
  const char *found = place ? strstr(place, word) : 0;
  const char *end = place ? strchr(place + 1, '/') : 0;
  return found && end && found < end && (found[strlen(word)] == '/' || found[strlen(word)] == '.') ? end : 0;
}
static int interrupted(const char *path, const char *word) {
  static char seen[1 << 20];
  char entry[5000];
  const char *end = has(path, word);
  if (!end) return 0;
  snprintf(entry, sizeof entry, "%.*s %s,", (int)(end - path), path, word);
  if (strstr(seen, entry)) return 0;
  strcat(seen, entry);
  errno = EINTR;
  return 1;
}
static void name_of(int file, char *path) {
  char link[64];
  snprintf(link, sizeof link, "/proc/self/fd/%d", file);
  int old = errno;
  ssize_t size = readlink(link, path, 4095);
  errno = old;
  path[size > 0 ? size : 0] = 0;
}
static long (*next_syscall)(long, ...);
__attribute__((constructor)) static void start(void) { next_syscall = dlsym(RTLD_NEXT, "syscall"); }
int rename(const char *from, const char *to) { return interrupted(to, "eintr-rename") ? -1 : next_syscall(SYS_renameat2, AT_FDCWD, from, AT_FDCWD, to, 0); }
int linkat(int one, const char *from, int two, const char *to, int flags) { return interrupted(to, "eintr-link") ? -1 : next_syscall(SYS_linkat, one, from, two, to, flags); }
int link(const char *from, const char *to) { return linkat(AT_FDCWD, from, AT_FDCWD, to, 0); }
int unlink(const char *path) { return interrupted(path, "eintr-unlink") ? -1 : next_syscall(SYS_unlinkat, AT_FDCWD, path, 0); }
int rmdir(const char *path) { return interrupted(path, "eintr-rmdir") ? -1 : next_syscall(SYS_unlinkat, AT_FDCWD, path, AT_REMOVEDIR); }
int remove(const char *path) { return unlink(path) == 0 ? 0 : errno == EISDIR || errno == EPERM ? rmdir(path) : -1; }
int mkdir(const char *path, mode_t mode) { return interrupted(path, "eintr-mkdir") ? -1 : next_syscall(SYS_mkdirat, AT_FDCWD, path, mode); }
int chmod(const char *path, mode_t mode) { return interrupted(path, "eintr-chmod") ? -1 : next_syscall(SYS_fchmodat, AT_FDCWD, path, mode); }
int fsync(int file) { char path[4096]; name_of(file, path); return interrupted(path, "eintr-fsync") ? -1 : next_syscall(SYS_fsync, file); }
int statx(int folder, const char *restrict path, int flags, unsigned mask, struct statx *restrict info) {
  char name[4096];
  if (path && *path) snprintf(name, sizeof name, "%s", path); else name_of(folder, name);
  const char *word = !path || !*path ? "eintr-fstat" : flags & AT_SYMLINK_NOFOLLOW ? "eintr-lstat" : "eintr-stat";
  if (*word == 'e' && word[6] == 'f' && has(name, "eio-fstat")) { errno = EIO; return -1; }
  return interrupted(name, word) ? -1 : next_syscall(SYS_statx, folder, path, flags, mask, info);
}
// libuv makes its statx with this function.
long syscall(long number, ...) {
  long values[6];
  va_list list;
  va_start(list, number);
  for (int index = 0; index < 6; index++) values[index] = va_arg(list, long);
  va_end(list);
  if (number == SYS_statx) return statx(values[0], (const char *)values[1], values[2], values[3], (struct statx *)values[4]);
  return next_syscall(number, values[0], values[1], values[2], values[3], values[4], values[5]);
}
// The C++ library of Node.js uses these.
int lstat(const char *restrict path, struct stat *restrict info) { return interrupted(path, "eintr-lstat") ? -1 : next_syscall(SYS_newfstatat, AT_FDCWD, path, info, AT_SYMLINK_NOFOLLOW); }
int stat(const char *restrict path, struct stat *restrict info) { return interrupted(path, "eintr-stat") ? -1 : next_syscall(SYS_newfstatat, AT_FDCWD, path, info, 0); }
ssize_t read(int file, void *data, size_t size) {
  static int count;
  static char last[4096];
  char path[4096];
  name_of(file, path);
  if (!strstr(path, "/state-")) return next_syscall(SYS_read, file, data, size);
  if (interrupted(path, "eintr-read")) return -1;
  count = strcmp(last, path) ? 1 : count + 1;
  strcpy(last, path);
  if (count == 2 && has(path, "eio")) { errno = EIO; return -1; }
  ssize_t result = next_syscall(SYS_read, file, data, count == 1 && has(path, "short") && size > 7 ? 7 : size);
  if (count == 1 && has(path, "grow")) {
    char letters[60000];
    memset(letters, 'g', sizeof letters);
    int more = next_syscall(SYS_openat, AT_FDCWD, path, O_WRONLY | O_APPEND, 0);
    for (int index = 0; index < 10; index++) next_syscall(SYS_write, more, letters, sizeof letters);
    next_syscall(SYS_close, more);
  }
  return result;
}
`;
execFileSync('cc', ['-shared', '-fPIC', '-o', at('<d>/interrupt.so'), '-x', 'c', '-'], { input: interruptSource });
const interruptScript = diskScript.replace('  remove: () =>', `  removeSync: async () => (await import('node:fs')).rmSync(file, { force: true }),
  text: async () => summary(await fs.readFile(file, 'utf8')),
  handle: async () => { const handle = await fs.open(file); try { return summary(await handle.readFile('utf8')); } finally { await handle.close(); } },
  bytes: async () => summary((await fs.readFile(file)).toString('latin1')),
  remove: () =>`).replace("process.stdout.write('null')", 'process.stdout.write(JSON.stringify(value ?? null))').replace('.then(() =>', '.then((value) =>')
  + "\nfunction summary(text) { return `${text.length} ${text.slice(-3)}`; }";
const interrupted = (operation, file) => JSON.parse(execFileSync(process.execPath, ['--input-type=module', '-e', interruptScript, operation, file], { encoding: 'utf8', env: { ...process.env, LD_PRELOAD: at('<d>/interrupt.so') } }));
const interrupts = [];
for (const [operation, isOld, calls] of [['atomic', true, ['rename', 'lstat', 'unlink', 'fstat']], ['private', true, ['mkdir', 'stat', 'lstat', 'chmod', 'fsync', 'rename', 'unlink']], ['private', false, ['mkdir', 'lstat', 'rename']],
  ['target', true, ['stat', 'fstat', 'chmod', 'rename', 'unlink']], ['target', false, ['chmod', 'link', 'unlink']], ['remove', true, ['lstat', 'unlink']], ['remove', false, ['lstat', 'unlink']], ['removeSync', true, ['lstat', 'unlink', 'stat']], ['removeSync', false, ['lstat', 'unlink']]]) {
  for (const call of calls) {
    const place = at(`<d>/${operation}-${isOld}/state-eintr-${call}`);
    fs.mkdirSync(place, { recursive: true, mode: 0o700 });
    if (isOld) fs.writeFileSync(`${place}/settings.json`, '{}');
    const error = interrupted(operation, `${place}/settings.json`);
    const files = fs.readdirSync(place).sort().map((name) => [name, fs.readFileSync(`${place}/${name}`, 'utf8')]);
    interrupts.push([operation, isOld, call, error && [error[0], error[1].replaceAll(place, '<f>').replace(/[0-9a-f]{12}/, '<hex>')], files]);
  }
}
const READ_SIZES = [0, 1, 7, 8, 100, 65_536, 65_537, 524_287, 524_288, 524_289, 1_048_576, 1_048_577];
// The second read starts inside a letter in some rows.
const readContent = (size) => Buffer.from('xé'.repeat(size / 3 + 1)).subarray(0, size);
const reads = [];
for (const operation of ['text', 'handle', 'bytes']) {
  for (const state of ['plain', 'eintr-read', 'eintr-fstat', 'eio-fstat', 'short', 'eio', 'grow', 'short.eio', 'short.grow']) {
    for (const size of READ_SIZES) {
      const place = at(`<d>/${operation}-${size}/state-${state}`);
      fs.mkdirSync(place, { recursive: true });
      fs.writeFileSync(`${place}/file`, readContent(size));
      reads.push([operation, state, size, interrupted(operation, `${place}/file`)]);
      fs.rmSync(at(`<d>/${operation}-${size}`), { recursive: true });
    }
  }
}

// A program that starts another one with blocked signals (b15), ignored signals (i17), or a system that gives an error number for each `mkdir` (e122).
const starter = `#include <linux/filter.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <unistd.h>
int main(int count, char **args) {
  sigset_t blocked;
  sigemptyset(&blocked);
  for (char *step = strtok(args[1], ","); step; step = strtok(0, ",")) {
    int number = atoi(step + 1);
    if (*step == 'b') sigaddset(&blocked, number);
    if (*step == 'i') signal(number, SIG_IGN);
    if (*step == 'e') {
      struct sock_filter filter[] = { BPF_STMT(BPF_LD | BPF_W | BPF_ABS, 0), BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_mkdirat, 2, 0),
#ifdef SYS_mkdir
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_mkdir, 1, 0),
#else
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_mkdirat, 1, 0),
#endif
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW), BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | number) };
      struct sock_fprog program = { sizeof filter / sizeof *filter, filter };
      if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program)) return 1;
    }
  }
  sigprocmask(SIG_BLOCK, &blocked, 0);
  execvp(args[2], args + 2);
  return 1;
}`;
execFileSync('cc', ['-o', at('<d>/starter'), '-x', 'c', '-'], { input: starter });
const startCases = [['grep', ['-E', 'Sig(Blk|Ign)', '/proc/self/status']], ['true', []], ['sleep', ['1'], { timeout: 200 }], ['sh', ['-c', 'echo out; echo err >&2; exit 3']], ['sh', ['-c', 'echo a; kill -9 $$']], ['made-up-none', []], ['sh', ['-c', 'echo 0123456789'], { maxBuffer: 5 }],
  ['sh', ['-c', '(sleep 0.3; echo late) & echo a']], ['sh', ['-c', 'exec 3<&0; (cat <&3 3<&-; echo closed) & echo a']], ['head', ['-c', '300000', '/dev/zero']]];
const startScript = `const { execFile } = require('node:child_process');
const signals = require('node:os').constants.signals;
(async () => {
  const rows = [];
  for (const [program, args, options = {}] of ${JSON.stringify(startCases)}) await new Promise((done) => execFile(program, args, options, (error, stdout, stderr) => {
    const fault = error && [error.message, typeof error.code === 'string' ? error.code : null, typeof error.code === 'number' ? error.code : null, signals[error.signal] ?? null, error.killed ?? false];
    rows.push([program, args, options, fault, stdout.length > 1000 ? stdout.length : stdout, stderr]);
    done();
  }));
  process.stdout.write(JSON.stringify(rows));
})();`;
const starts = [];
for (const [runtime, program] of [['node', process.execPath], ['bun', 'bun']]) for (const state of ['b15', 'i17', 'b15,i1,i17']) starts.push([runtime, state, JSON.parse(execFileSync(at('<d>/starter'), [state, program, '-e', startScript], { encoding: 'utf8' }))]);
const mkdirScript = "try { require('node:fs').mkdirSync('/made-up', { mode: 0o700 }); } catch (error) { process.stdout.write(JSON.stringify([error.code, error.message])); }";
const errorNumbers = [1, 8, 10, 13, 28, 30, 116, 117, 122].map((number) => [number, ...[process.execPath, 'bun'].map((program) => JSON.parse(execFileSync(at('<d>/starter'), [`e${number}`, program, '-e', mkdirScript], { encoding: 'utf8' })))]);

const syncLimits = limits.map(([script, maxBuffer]) => {
  const { stdout, stderr, error } = spawnSync('/bin/sh', ['-c', script], { maxBuffer, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  return [script, maxBuffer, error?.message ?? null, error?.code ?? null, ...(maxBuffer > 100 ? [null, null] : [stdout, stderr])];
});

// One request to a server that gives raw bytes and closes, or resets.
const ask = (client, target, options = {}) => new Promise((resolve) => {
  const request = client.request({ host: '127.0.0.1', port: target, agent: false, ...options }, (reply) => { reply.on('error', resolve); reply.on('end', () => resolve(null)); reply.resume(); });
  request.on('error', resolve);
  request.end();
});
async function answer(client, bytes, options) {
  const server = await listen(net.createServer((socket) => { socket.on('error', () => {}); socket.once('data', () => { if (bytes === null) socket.resetAndDestroy(); else if (bytes !== undefined) socket.end(bytes); }); }), 0, '127.0.0.1');
  const error = await ask(client, server.address().port, options);
  server.close();
  return error;
}
const requests = [];
for (const [name, client, bytes, options] of [['hang up', http, ''], ['cut head', http, 'HTTP/1.1 200 OK\r\ncont'], ['cut body', http, 'HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nabc'], ['reset', http, null], ['no http', http, 'hello there\r\n\r\n'],
  ['handshake', https, ''], ['time limit', http, undefined, { signal: AbortSignal.timeout(100) }]]) {
  const error = await answer(client, bytes, options);
  requests.push([name, error.code, error.message]);
}

// SQLite.
const { DatabaseSync } = await import('node:sqlite');
const file = at('<d>/made-up.db');
const writer = new DatabaseSync(file);
writer.exec("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT NOT NULL UNIQUE, c CHECK(c < 5)); INSERT INTO t VALUES(1, 'x', 9007199254740993 - 9007199254740992), (2, 'y', -9007199254740993), (3, 'z', -9007199254740991)");
const all = (target, sql) => message(() => { const database = new DatabaseSync(target, { readOnly: true }); try { database.prepare(sql).all(); } finally { database.close(); } });
const sqlite = [];
for (const sql of ['SELECT * FROM none', 'SELECT z FROM t', 'selec', 'SELECT (', 'SELECT "zz"', "INSERT INTO t VALUES(9, 'q', 1)", 'SELECT c FROM t WHERE a = 1', 'SELECT c FROM t WHERE a = 2', 'SELECT c FROM t WHERE a = 3', "SELECT json_extract('{', '$.a')", 'SELECT made_up(1)',
  'SELECT abs(-9223372036854775808)', 'SELECT 9007199254740992', 'SELECT 9007199254740991', 'SELECT -9223372036854775808', 'SELECT -9223372036854775807', 'SELECT 9223372036854775807', 'SELECT é FROM t']) sqlite.push(['db', sql, await all(file, sql)]);
writer.exec('BEGIN EXCLUSIVE');
sqlite.push(['locked', 'SELECT * FROM t', await all(file, 'SELECT * FROM t')]);
writer.exec('COMMIT');
fs.writeFileSync(at('<d>/no-database'), 'x'.repeat(5000));
sqlite.push(['none', 'SELECT 1', await all(at('<d>/none'), 'SELECT 1')], ['no-database', 'SELECT * FROM t', await all(at('<d>/no-database'), 'SELECT * FROM t')], ['dir', 'SELECT * FROM t', await all(at('<d>/dir'), 'SELECT * FROM t')]);
writer.close();

const longNodeSockets = await longSockets();
const nodeFiles = await files();
const tables = {
  json: json.map((text, index) => [text, v8[index], bun.json[index]]), replies: replies.map((text, index) => [text, bun.replies[index]]), systemTexts: [...util.getSystemErrorMap().values()],
  files: nodeFiles.map(([name, args, text, code], index) => [name, args, text, bun.files[index][2], code, bun.files[index][3]]), execFile: await runs(util.promisify(execFile)), execFileSync: await runs(async (...args) => execFileSync(...args)), bunExecFile: bun.runs,
  network, requests, sqlite, bunKill: bun.kill, bunFetch: bun.fetches, bunSockets: bun.sockets, uncaught,
  search, searchFiles, searchRuns: await searchRuns(), bunSearchRuns: bun.searchRuns, privateFiles, longHosts, refusedCopy, syncLimits, bunLongPaths: bun.longPaths, starts, errorNumbers, longSockets: longNodeSockets.map((row, index) => [...row, bun.longSockets[index][3]]),
  diskLibrary: [[diskSource]], diskFaults, interruptLibrary: [[interruptSource]], interrupts, reads, oddNumbers,
};
fs.chmodSync(at('<d>/closed'), 0o700);
fs.rmSync(folder, { recursive: true });
// One row on each line.
process.stdout.write(`{\n${Object.entries(tables).map(([name, rows]) => `"${name}":[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',\n')}\n}\n`);
