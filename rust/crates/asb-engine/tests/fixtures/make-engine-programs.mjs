// Makes engine-programs.json with the baseline, for random made-up input (always the same): the coverage of ASB Bridge, the opens of rows, the files and
// the start of a wake, and whole lives of a hidden process with a made-up clock, registry, and process.
// Use: ASB_BASELINE=<baseline folder> node make-engine-programs.mjs [<cases for each check>] [<lives>] > engine-programs.json
// A larger count or another SEED gives a longer check: `ASB_ENGINE_PROGRAMS=<file> cargo test -p asb-engine --test baseline part_programs::oracle`.
import { spawn } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { promises as fs, readFileSync } from 'node:fs';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { pathToFileURL } from 'node:url';

// The home folder of the default Claude folder. Nothing is there.
const HOME = '/made-up/u';
for (const name of Object.keys(process.env)) if (/^(XDG_|CLAUDE|INVOCATION_ID|DESKTOP_STARTUP_ID)/.test(name)) delete process.env[name];
process.env.HOME = HOME;
const temporary = await fs.mkdtemp(path.join(await fs.realpath('/tmp'), 'asb-engine-programs-'));
const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const { coverageApps, createBridgeCoverage, installCommand, validReport } = await load('bridge-coverage.mjs');
const { createDesktopWake, readWakeConfig, wakeBinary } = await load('desktop-wake.mjs');
const { openSwitchboardThread } = await load('switchboard.mjs');
const count = Number(process.argv[2] ?? 900);
const lives = Number(process.argv[3] ?? 160);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261226);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const list = (max, make) => Array.from({ length: int(max + 1) }, make);
const cases = async (number, make) => { const rows = []; for (let index = 0; index < number; index += 1) rows.push(await make(index)); return rows; };
const clone = (value) => JSON.parse(JSON.stringify(value));

const ODD = [null, false, true, 0, 1, -0, 1.5, '', 'x', 'é😀', '\ud83d', [], ['x'], {}, { length: 3 }];
// Replaces or removes some fields at any depth.
function spoil(value, part) {
  if (value === null || typeof value !== 'object') return value;
  for (const key of Object.keys(value)) {
    if (chance(part)) { if (chance(0.4) && !Array.isArray(value)) delete value[key]; else value[key] = clone(pick(ODD)); }
    else spoil(value[key], part);
  }
  return value;
}

// ---- The coverage of ASB Bridge

const folders = { linux: [HOME, `${HOME}/.codex`, `${HOME}/.codex/`, `${HOME}/a/../.codex`, `${HOME}/.claude`, `${HOME}/my codex`, `${HOME}/..x`, `${HOME}2`, '/srv/.codex', '/', `${HOME}/é`],
  win32: ['C:\\Users\\u', 'C:\\Users\\u\\.codex', 'c:\\users\\U\\.CODEX', 'C:/Users/u/.codex/', 'C:\\Users\\u\\My Codex', 'C:\\Users\\u\\a$b', 'D:\\codex', 'C:\\Users\\u2', '\\\\host\\share\\x', 'C:\\Users\\u\\.claude'] };
const homes = { linux: [HOME], win32: ['C:\\Users\\u', 'c:\\users\\u\\'] };
const threadIds = ['a', 'b', 'c', 'd'];
const flag = (part = 0.85) => chance(part);
const skill = () => pick(['ok', 'ok', 'ok', 'ok', 'missing', 'foreign', 'modified']);
const codexEntry = (platform) => ({ home: pick(folders[platform]), oldPlugin: !flag(0.95), skill: skill(), skillCurrent: flag(), bunOnAppServerPath: pick([true, true, true, null, false]),
  plugin: { installed: flag(), enabled: flag(), version: pick(['1.2.0', null]), versionMatches: flag() }, hooks: { session_start: flag(), session_end: flag() } });
const statusOf = (platform) => ({
  codex: [codexEntry(platform), codexEntry(platform), codexEntry(platform)].slice(int(3)),
  claude: { home: pick(folders[platform]) },
  claudeHomes: Array.from({ length: 1 + int(3) }, () => ({ home: pick(folders[platform]), skill: skill(), skillCurrent: flag() })),
  opencode: { plugin: skill(), warning: pick([null, null, null, 'old']), versionMatches: flag(), skillCurrent: flag(), version: '1.2.0', expectedVersion: '1.2.0', liveReceiverSessions: list(3, () => pick(threadIds)) },
  agy: { detected: flag(), listOk: flag(), files: skill(), bun: flag(), hook: pick(['installed', 'installed', 'old']), registered: flag(), enabled: flag(), versionMatches: flag(), version: '1.2.0', liveReceivers: int(3) },
  liveReceiverSessions: list(4, () => pick(threadIds)), versions: { bun: pick(['bun 1.3.0', null]) },
});
const providers = ['codex', 'codex', 'claude-desktop-code', 'claude-desktop-code', 'opencode', 'antigravity', 'pi', 'mcode'];
const sourceOf = (platform, index) => {
  const provider = pick(providers), folder = pick(folders[platform]);
  return { id: `${provider}-${index}`, provider, enabled: pick([true, true, true, true, true, false, 1, 'yes']), label: pick(['Label', 'é', '', '']), name: pick(['Name', '']),
    dataDir: folder, ...(platform === 'win32' ? { projectsDir: `${folder}\\projects` } : chance(0.9) ? { projectsDir: `${folder}/projects` } : {}) };
};
const threadOf = () => ({ id: pick(threadIds), ...(chance(0.5) ? { externalId: pick([...threadIds, '']) } : {}), provider: pick(['codex', 'codex', 'codex', 'opencode']),
  ...(chance(0.7) ? { sourceId: pick(['codex-0', 'codex-1', '']) } : {}) });
const tried = (run) => { try { return JSON.stringify(run()); } catch { return null; } };
const coverage = await cases(count, () => {
  const platform = pick(['linux', 'linux', 'win32']);
  const status = spoil(clone(statusOf(platform)), chance(0.5) ? 0 : 0.03);
  const sources = Array.from({ length: 1 + int(4) }, (_, index) => sourceOf(platform, index));
  const threads = list(4, threadOf);
  const homeDir = pick(homes[platform]);
  return [platform, homeDir, JSON.stringify(status), JSON.stringify(sources), threads, tried(() => coverageApps(status, sources, threads, { platform, homeDir }))];
});
const pathParts = { linux: ['/', '/', 'home', 'u', 'x', '..', '.', ' ', '$', 'é', '-a_'], win32: ['\\', '\\', '/', 'home', 'HOME', 'u', 'U', '..', '.', ' ', '$', 'x_-'] };
const commands = await cases(count, () => {
  const platform = pick(['linux', 'win32']);
  const root = platform === 'win32' ? pick(['C:\\', 'C:\\', 'c:\\', 'D:\\', '\\\\h\\s\\']) : '/';
  const homeDir = root + list(4, () => pick(pathParts[platform])).join('');
  const target = chance(0.6) ? homeDir + pick(['/', '\\', '']) + list(4, () => pick(pathParts[platform])).join('') : (platform === 'win32' ? pick(['C:\\', 'D:\\']) : '/') + list(6, () => pick(pathParts[platform])).join('');
  const isCodex = chance(0.6);
  const app = isCodex ? { provider: 'codex', install: { args: ['--codex-home', target], env: {} } } : { provider: 'claude-desktop-code', install: { args: ['--claude'], env: { CLAUDE_CONFIG_DIR: target } } };
  return [platform, homeDir, isCodex, target, installCommand(app, { platform, homeDir })];
});

const text = (max) => pick(['x'.repeat(max - 1), 'x'.repeat(max), 'x'.repeat(max + 1), '😀'.repeat(max / 2), `${'😀'.repeat(max / 2)}x`, 'short', 'short', 'short', 'short', '\ud800']);
const reportApp = () => {
  const app = { sourceId: text(80), label: text(80), provider: pick(['codex', 'claude-desktop-code', 'opencode', 'opencode', 'antigravity']), state: pick(['ready', 'update', 'hooks', 'off', 'nobun', 'missing', 'conflict', 'old-app', 'unknown', 'ready ']),
    version: pick([null, text(40)]), live: pick([null, 0, -0, 1, 10_000, 10_001, -1, 1.5]), command: pick([null, null, text(300), 'a\nb', 'a\u007f', 'a\u009f', 'a\u00a0\u200b']) };
  return chance(0.3) ? Object.fromEntries(Object.entries(app).reverse()) : app;
};
const goodApp = () => ({ sourceId: 'a', label: '\ud83d', provider: 'codex', state: 'ready', version: '1', live: 0, command: null });
const reportBody = () => ({ api: 1, asbVersion: chance(0.9) ? '2.0.0' : text(40), checkedAtMs: pick([1, 1, 1.5, -1]), expectedVersion: chance(0.9) ? '1' : text(40), ...(chance(0.2) ? { error: pick(['check', 'check', 'x']) } : {}),
  apps: chance(0.05) ? Array.from({ length: 32 + int(2) }, goodApp) : list(2, () => (chance(0.5) ? goodApp() : reportApp())), ...(chance(0.1) ? { more: 1 } : {}) });
const reports = await cases(count, () => {
  const body = chance(0.05) ? clone(pick(ODD)) : spoil(reportBody(), chance(0.6) ? 0 : 0.05);
  return [JSON.stringify(body), validReport(JSON.parse(JSON.stringify(body)))];
});

// The replies of a whole coverage with made-up members, one step after the other.
const flows = await cases(Math.ceil(count / 9), async () => {
  let clock = 1_000_000;
  const status = spoil(clone(statusOf('linux')), chance(0.8) ? 0 : 0.02);
  const sources = Array.from({ length: 1 + int(4) }, (_, index) => sourceOf('linux', index));
  const hasRelay = chance(0.7);
  const names = ['lap', 'studio', 'desk'].slice(int(3));
  const memberOf = (name) => ({ machineId: name, name: `${name} é\ud83d`, online: !chance(0.2), lastOkAtMs: pick([5, null]), addresses: [], isSelf: false, asbVersion: pick(['1.26.0', null]) });
  const replyOf = () => pick([() => ({ status: 200, body: spoil(reportBody(), chance(0.7) ? 0 : 0.03) }), () => ({ status: 200, body: { ...reportBody(), apps: [goodApp()] } }), () => ({ status: 404, body: {} }), () => ({ status: 503, body: {} }), () => ({ status: 500, body: {} }), () => null])();
  let members = [], replies = {}, code = 0;
  const calls = [];
  const service = createBridgeCoverage({ platform: 'linux', homeDir: HOME, now: () => clock, machine: () => ({ machineId: 'own', name: 'Own', asbVersion: '2.0.0' }),
    runCli: async (args, options) => { calls.push([args, options]); return { code, stdout: JSON.stringify(status), stderr: '' }; }, readSources: async () => sources, readThreads: async () => [],
    group: { status: async () => { if (!members) throw new Error('no list'); return { members: [{ machineId: 'own', isSelf: true, online: true }, ...members] }; },
      fetchMember: async (id) => { calls.push(id); if (!replies[id]) throw new Error('offline'); return replies[id]; } },
    relay: hasRelay ? { remotePeers: () => ({ peers: [{ machineId: 'lap' }, { machineId: 'lap' }, { machineId: 'desk' }] }) } : null });
  const steps = [];
  for (let index = 0; index < 5; index += 1) {
    code = chance(0.15) ? pick([1, null]) : 0;
    members = chance(0.05) ? null : names.filter(() => chance(0.8)).map(memberOf);
    replies = Object.fromEntries(names.map((name) => [name, replyOf()]));
    clock += pick([1, 30_000, 59_999, 60_000]);
    const step = [clock, code, members && JSON.stringify(members), JSON.stringify(replies), pick(['status', 'status', 'force', 'report', 'install'])];
    const body = step[4] === 'install' ? pick([{ all: true }, { sourceId: sources[0].id }, { sourceId: 'none' }, {}, [], null, { all: 1 }, { all: true, sourceId: 'x' }]) : null;
    const result = step[4] === 'report' ? await service.report() : step[4] === 'install' ? await service.install(body) : await service.status({ force: step[4] === 'force' });
    steps.push([...step, JSON.stringify(body), JSON.stringify(result), calls.splice(0)]);
  }
  return [hasRelay, JSON.stringify(status), JSON.stringify(sources), steps];
});

// ---- The opens of rows

const desktops = { 'claude.desktop': 'Exec=/usr/bin/claude %u\nMimeType=x-scheme-handler/claude;', 'codex-a.desktop': 'Exec=/usr/bin/codex\nMimeType=x-scheme-handler/codex;', 'codex-b.desktop': 'Exec=/usr/bin/codex2\nMimeType=x-scheme-handler/codex;',
  'rune.desktop': 'Exec=/usr/bin/rune\nMimeType=x-scheme-handler/opencode-rune;', 'env.desktop': 'Exec=@DIR@/claude-x %u\nMimeType=text/plain;' };
const place = path.join(temporary, 'open');
await fs.mkdir(path.join(place, 'applications'), { recursive: true });
await fs.mkdir(path.join(place, 'work'));
for (const [name, body] of Object.entries(desktops)) await fs.writeFile(path.join(place, 'applications', name), `[Desktop Entry]\nType=Application\nName=x\n${body.replace('@DIR@', place)}\n`);
for (const [name, mode] of [['claude-x', 0o755], ['claude-plain', 0o644]]) await fs.writeFile(path.join(place, name), '#!/bin/sh\n', { mode });
const relative = (value) => JSON.parse(JSON.stringify(value).replaceAll(place, '@DIR@'));
const uuid = '01234567-89ab-cdef-0123-456789abcdef';
const wrong = [`${uuid};x`, uuid.toUpperCase(), 'x', ''];
const openRow = () => {
  const kind = pick(['codex', 'claude', 'claude', 'remote', 'opencode', 'opencode', 'opencode', 'antigravity', 'pi', 'mcode']);
  const id = kind === 'codex' ? pick([uuid, uuid, uuid, ...wrong]) : kind === 'claude' ? pick([`local_${uuid}`, `local_${uuid}`, `local_${uuid.toUpperCase()}`, 'local_x', uuid, `LOCAL_${uuid}`])
    : kind === 'remote' ? pick(['cse_a-b_1', 'session_ab', 'cse_', 'cse_a b', `cse_${'a'.repeat(129)}`]) : kind === 'opencode' ? pick(['ses_a', 'ses_a', 'ses_a', `ses_${'a'.repeat(64)}`, `ses_${'a'.repeat(65)}`, 'ses_', 'a b/é', '']) : uuid;
  const link = { codex: `codex://threads/${id}`, claude: `claude://code/continue?session=${id}`, remote: `claude://code/${id}` }[kind] ?? '';
  const row = { id: `row:${id}`, externalId: id, provider: { claude: 'claude-desktop-code', remote: 'claude-desktop-code' }[kind] ?? kind, title: 'A', cwd: pick(['@DIR@/work', '@DIR@/work', '@DIR@/gone', '@DIR@/claude-plain', 'relative', '']),
    appDeepLink: chance(0.9) ? link : pick(['', `${link}?x=1`, 'file:///tmp/x', `codex://threads/${uuid}`]) };
  if (kind === 'codex' && chance(0.3)) { row.id = id; if (chance(0.5)) delete row.externalId; else row.externalId = ''; }
  const set = (name, part) => { if (chance(part)) row[name] = true; };
  set('canOpen', 0.9); set('canFocus', ['antigravity', 'pi', 'mcode'].includes(kind) ? 0.7 : 0.05); set('remote', 0.08); set('archived', 0.08);
  if (chance(0.15)) row.surface = pick(['cli', 'app']);
  if (kind === 'opencode') { set('opensInKitty', 0.5); set('opensInRune', 0.6); set('openChoice', 0.4); }
  set('canResume', 0.2); set('canWake', 0.2);
  return row;
};
const opens = await cases(count, async () => {
  const row = openRow();
  const platform = pick(['linux', 'linux', 'linux', 'darwin', 'win32']);
  const via = chance(0.8) ? undefined : pick(['cli', 'rune', 'resume', '', 'other']);
  const launcher = chance(0.7) ? '' : pick(['@DIR@/claude-x', '@DIR@/claude-x', '@DIR@/claude-x', '@DIR@/claude-plain', '@DIR@/claude-gone', '@DIR@/work', 'claude', '/bin/sh']);
  const token = chance(0.5) ? '' : 'asb_token-1:2';
  const programs = chance(0.8) ? { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' } : null;
  const scheme = pick([null, 'opencode', 'opencode-rune', 'opencode-rune-dev', 'other']);
  const failure = chance(0.1) ? pick(['opener', 'spawn']) : '';
  const calls = [];
  const start = (command, args, options) => {
    calls.push(['start', command, args, options.env?.XDG_ACTIVATION_TOKEN ?? '']);
    const child = new EventEmitter();
    child.unref = () => {};
    queueMicrotask(() => (failure === 'spawn' ? child.emit('error', new Error(`spawn ${command} ENOENT`)) : child.emit('spawn')));
    return child;
  };
  const runCommand = async (command, args, options) => {
    if (options.detached) { calls.push(['start', command, args, options.env?.XDG_ACTIVATION_TOKEN ?? '']); if (failure === 'spawn') throw new Error(`spawn ${command} ENOENT`); return; }
    calls.push(['open', command, args, options.activationToken ?? '', options.timeout]);
    if (failure === 'opener') throw new Error(`${command} failed (exit code 4).`);
  };
  const real = (value) => JSON.parse(JSON.stringify(value).replaceAll('@DIR@', place));
  const none = path.join(place, 'none');
  let result;
  try {
    const { opened, method, raise = null } = await openSwitchboardThread(real(row), { platform, via, launcher: real(launcher), activationToken: token || undefined, env: { XDG_DATA_HOME: place, XDG_DATA_DIRS: none }, homeDir: none,
      findPrograms: async () => programs, findRune: async () => scheme, procDir: none, exec: async () => { throw new Error('no kitty'); }, startOf: async () => null, findExecutable: async () => '', piRecordsDir: none, mcodeRecordsDir: none, spawn: start, runCommand });
    result = [opened, method, raise];
  } catch (error) { result = error.message; }
  return relative([row, platform, via ?? null, launcher, token, programs !== null, scheme, failure, result, calls]);
});

// ---- The files of a wake

const wakeDir = path.join(temporary, 'wake');
await fs.mkdir(wakeDir);
const urls = ['http://127.0.0.1:8317', 'http://127.1', 'http://127.0.0.2', 'http://[::1]:2', 'http://[0:0:0:0:0:0:0:1]', 'http://[::ffff:127.0.0.1]', 'http://localhost', 'HTTP://LOCALHOST/a b', 'http://localhost.', 'http://2130706433', 'http://0x7f.1/x', 'http:127.0.0.1', 'http:\\\\127.0.0.1',
  'https://proxy.example', 'https:proxy.example', 'https://', 'https://user@h', 'https://:p@h', 'https://@h', 'https://:@h', 'ftp://127.0.0.1', 'file:///x', 'file://localhost/x', 'ws://localhost', ' https://a ', 'https://é.example', 'https://a b', 'x', '', '//a', 'https://h:99999', 'http://1.2.3.4.5', 'http://loc%61lhost', 'http://\ud83d', 'https://\ud83d', 'http://127.0.0.1\t', 'data:x', 'javascript:x', 'blob:https://a'];
const configFolders = ['/p', '/p/', '/a/../b//c', '/', 'relative', '', './x', '/é\ud83d', '/ p'];
const wakeConfigs = await cases(count, async () => {
  const value = { baseUrl: pick(urls), configDir: pick(chance(0.7) ? ['/p', '/a/../b/'] : configFolders) };
  if (chance(0.08)) value[pick(['token', 'x', 'baseurl'])] = 1;
  if (chance(0.06)) delete value[pick(['baseUrl', 'configDir'])];
  if (chance(0.06)) value[pick(['baseUrl', 'configDir'])] = pick(ODD);
  let body = JSON.stringify(chance(0.04) ? pick(ODD) : value);
  if (chance(0.03)) body = pick(['\ufeff', '']) + body + pick(['x', '']);
  if (chance(0.03)) body += ' '.repeat(4096 - Buffer.byteLength(body) + int(2));
  const mode = chance(0.9) ? 0o600 : pick([0o644, 0o620, 0o602, 0o660, 0o755, 0o400, 0o4600, 0o000]);
  const file = path.join(wakeDir, 'wake.json');
  await fs.writeFile(file, body);
  await fs.chmod(file, mode);
  const result = await readWakeConfig({ dir: wakeDir }).catch((error) => [error.message, error.code]);
  await fs.rm(file, { force: true });
  return [body, mode, result];
});

const appDir = path.join(temporary, 'app');
const versions = ['2.1.9', '2.1.10', '2.1', '2.1.0', '2.1.10.0', '10', '02.1.10', '2..1', '2.1.', '.2', 'v3', '3-beta', '99999999999999999999999', '3 ', '٣'];
const binaries = await cases(Math.ceil(count / 3), async () => {
  await fs.rm(appDir, { recursive: true, force: true });
  const files = [];
  for (let index = int(6); index > 0; index -= 1) {
    const entry = [pick(versions), pick(['aa', 'bb', 'cc']), pick(['file', 'file', 'file', 'file', 'folder', 'out', 'in', 'beside']), pick([0o755, 0o755, 0o755, 0o700, 0o644, 0o100, 0o011]), 1_700_000_000 + int(3)];
    if (files.some(([version, hash]) => version === entry[0] && hash === entry[1])) continue;
    files.push(entry);
  }
  const root = path.join(appDir, 'claude-code');
  await fs.mkdir(appDir);
  if (files.length) await fs.mkdir(root);
  await fs.mkdir(path.join(appDir, 'claude-code2'));
  const targets = { out: path.join(appDir, 'outside'), in: path.join(root, 'kept'), beside: path.join(appDir, 'claude-code2', 'claude') };
  for (const [kind, file] of Object.entries(targets)) if (files.length || kind !== 'in') { await fs.writeFile(file, ''); await fs.chmod(file, 0o755); }
  for (const [version, hash, kind, mode, seconds] of files) {
    const file = path.join(root, version, hash, 'claude');
    await fs.mkdir(path.dirname(file), { recursive: true });
    if (kind === 'folder') await fs.mkdir(file);
    else if (kind !== 'file') await fs.symlink(targets[kind], file);
    else { await fs.writeFile(file, ''); await fs.chmod(file, mode); await fs.utimes(file, seconds, seconds); }
  }
  const found = await wakeBinary(appDir);
  return [files, found && path.relative(appDir, found)];
});

// One start: the reply, and the program, the arguments, the folder, and the environment of the process.
const startDir = path.join(temporary, 'start');
const cli = '123e4567-e89b-42d3-a456-426614174000';
const starts = await cases(Math.ceil(count / 2), async () => {
  await fs.rm(startDir, { recursive: true, force: true });
  for (const name of ['asb', 'home/.claude', 'profile', 'work']) await fs.mkdir(path.join(startDir, name), { recursive: true });
  const real = (value) => JSON.parse(JSON.stringify(value).replaceAll('@DIR@', startDir));
  const odd = (part, good, bad) => (chance(part) ? pick(bad) : good);
  const session = { cwd: odd(0.08, '@DIR@/work', ['@DIR@/gone', '@DIR@/asb/wake-key', 'work', '', '@DIR@/work/..']),
    cliSessionIds: odd(0.1, [cli, uuid], [[], ['x'], [cli.toUpperCase()], ['x', cli], [`${cli}\n`]]),
    permissionMode: odd(0.3, 'default', ['', 'manual', 'acceptEdits', 'auto', 'bypassPermissions', 'dontAsk', 'plan', 'yolo', 'Default']),
    model: odd(0.25, 'claude-made-up-5', ['', 'a', '-a', 'a b', 'opus[1m]', 'us.anthropic:x_1', 'é', 'a'.repeat(128), 'a'.repeat(129), 'a\n']) };
  const key = odd(0.35, 'made-up-key\n', ['', ' \n', 'a b', 'a\nb', '\ufeffmade\r\n', 'a\u00adb', 'a\u200bb', 'a\ue000', 'a\u0378', 'é😀', 'a\u0000', 'x'.repeat(4096), 'x'.repeat(4097), '\u2003k\u2028', 'a\u0085b', '\u0085']);
  const keyMode = odd(0.1, 0o600, [0o400, 0o644, 0o700, 0o4600]);
  const hasKey = !chance(0.04), hasBinary = !chance(0.05);
  if (hasKey) { await fs.writeFile(path.join(startDir, 'asb', 'wake-key'), key); await fs.chmod(path.join(startDir, 'asb', 'wake-key'), keyMode); }
  if (hasBinary) { await fs.mkdir(path.join(startDir, 'app/claude-code/1/a'), { recursive: true }); await fs.writeFile(path.join(startDir, 'app/claude-code/1/a/claude'), ''); await fs.chmod(path.join(startDir, 'app/claude-code/1/a/claude'), 0o755); }
  const configDir = pick(['@DIR@/profile', '@DIR@/profile/', '@DIR@/home/.claude', '@DIR@/home/x/../.claude/', '@DIR@/home']);
  const wanted = chance(0.92) ? path.resolve(real(configDir)).replaceAll(startDir, '@DIR@') : pick(['/other', configDir]);
  const env = Object.fromEntries(['PATH', 'HOME', 'LANG', 'USER', 'LOGNAME', 'SHELL', 'TMPDIR', 'XDG_DATA_HOME', 'XDG_', 'xdg_x', 'LC_ALL', 'NODE_OPTIONS', 'CLAUDE_CODE_X', 'CLAUDE_CONFIG_DIR', 'ANTHROPIC_API_KEY', 'ANTHROPIC_BASE_URL']
    .filter(() => chance(0.6)).map((name) => [name, `v-${name}`]));
  const platform = chance(0.97) ? 'linux' : 'win32';
  let command = null;
  const wake = createDesktopWake({ platform, env, homeDir: path.join(startDir, 'home'), dir: path.join(startDir, 'asb'), procDir: path.join(startDir, 'none'), log: () => {},
    spawn: (program, args, options) => {
      command = [program, args, options.cwd, Object.fromEntries(Object.entries(options.env).sort(([a], [b]) => (a < b ? -1 : 1))), options.detached ?? false, options.stdio];
      const child = Object.assign(new EventEmitter(), { pid: 1, exitCode: null, signalCode: null, stdin: Object.assign(new EventEmitter(), { end() {} }), stdout: new PassThrough() });
      queueMicrotask(() => { child.emit('spawn'); setImmediate(() => child.emit('exit', 0)); });
      return child;
    } });
  const reply = await wake.wake({ externalId: 'local_x', ...real(session) }, { appDir: path.join(startDir, 'app'), configDir: real(configDir), config: { baseUrl: 'http://127.1/ é', configDir: real(wanted) } });
  return JSON.parse(JSON.stringify([session, hasKey ? key : null, keyMode, hasBinary, configDir, wanted, env, platform, reply, command]).replaceAll(startDir, '@DIR@'));
});

// ---- The life of a hidden process

// The streams and the promises of a step.
const settle = async () => { for (let index = 0; index < 8; index += 1) await new Promise((resolve) => { setImmediate(resolve); }); };
let clock = 0, timers = new Map(), nextTimer = 1;
const addTimer = (run, delay, every) => { const id = nextTimer++; timers.set(id, { run, at: clock + delay, every }); return { id, unref() {} }; };
const fakeTimers = { setTimeout: (run, delay) => addTimer(run, delay, 0), setInterval: (run, delay) => addTimer(run, delay, delay),
  clearTimeout: (timer) => { if (timer) timers.delete(timer.id); }, clearInterval: (timer) => { if (timer) timers.delete(timer.id); } };
const realTimers = Object.fromEntries(Object.keys(fakeTimers).map((name) => [name, globalThis[name]]));
const pass = async (ms) => {
  clock += ms;
  // A check of the registry is a promise.
  const running = [];
  for (const [id, timer] of [...timers].sort(([, a], [, b]) => a.at - b.at)) {
    if (timer.at > clock || !timers.has(id)) continue;
    if (timer.every) timer.at += timer.every; else timers.delete(id);
    running.push(timer.run());
  }
  await Promise.all(running);
};
const START = 1_800_000_000_000;
const sleepers = [spawn('sleep', ['3600']), spawn('sleep', ['3600'])];
const procStart = (pid) => readFileSync(`/proc/${pid}/stat`, 'utf8').split(') ').pop().split(' ')[19];
const [own, other] = sleepers.map(({ pid }) => ({ pid, procStart: procStart(pid) }));
const lifeDir = path.join(temporary, 'life');
const events = ['{"type":"system"}', '{"type":"assistant"}', '{"type":"user"}', '{"type":"stream_event"}', '{"type":"result"}', '{"type":"result"}', '{"type":"result"}', 'no json', '{"type":["result"]}', '[]', 'null', '{"type":"rate_limit_event","x":"é😀"}'];
const lifeRows = [];
Object.assign(globalThis, fakeTimers);
for (let index = 0; index < lives; index += 1) {
  await fs.rm(lifeDir, { recursive: true, force: true });
  for (const name of ['asb', 'profile/sessions', 'work', 'app/claude-code/1/a']) await fs.mkdir(path.join(lifeDir, name), { recursive: true });
  await fs.writeFile(path.join(lifeDir, 'asb/wake-key'), 'k', { mode: 0o600 });
  await fs.writeFile(path.join(lifeDir, 'app/claude-code/1/a/claude'), '', { mode: 0o755 });
  clock = 0; timers = new Map();
  const seen = [];
  const children = [];
  const settings = { idleMs: pick([2000, 4000]), graceMs: pick([1000, 3000]), stallMs: pick([3000, 6000]) };
  const wake = createDesktopWake({ platform: 'linux', env: {}, homeDir: path.join(lifeDir, 'home'), dir: path.join(lifeDir, 'asb'), procDir: path.join(lifeDir, 'none'), now: () => START + clock, ...settings, log: (line) => seen.push(line.replace(/PID \d+/, 'PID')),
    spawn: () => {
      const number = children.length;
      const child = Object.assign(new EventEmitter(), { pid: own.pid, exitCode: null, signalCode: null, kill: (signal) => seen.push(`${number} ${signal}`),
        stdin: Object.assign(new EventEmitter(), { end() { if (!child.closed) { child.closed = true; seen.push(`${number} closed`); } } }), stdout: new PassThrough() });
      children.push(child);
      queueMicrotask(() => child.emit('spawn'));
      return child;
    } });
  const session = { externalId: 'local_x', cwd: path.join(lifeDir, 'work'), cliSessionIds: [cli.toUpperCase(), uuid], permissionMode: '', model: 'm' };
  const start = () => wake.wake(session, { appDir: path.join(lifeDir, 'app'), configDir: path.join(lifeDir, 'profile'), config: { baseUrl: 'https://a', configDir: path.join(lifeDir, 'profile') } });
  const registry = async (who, record) => {
    const file = path.join(lifeDir, 'profile/sessions', `${who.pid}.json`);
    await fs.rm(file, { force: true });
    if (record) await fs.writeFile(file, JSON.stringify({ pid: who.pid, procStart: who.procStart, name: 'x', ...record }));
  };
  const steps = [];
  const live = () => children.length > 0 && children.at(-1).exitCode === null;
  const note = async (step, run) => {
    const result = await run();
    await settle();
    steps.push([step, result ?? null, seen.splice(0), wake.running(), wake.ownedProcess(pick([cli, cli.toUpperCase()])) !== null]);
  };
  await note(['wake'], start);
  await note(['pass', 250], () => pass(250));
  const ownRecord = () => ({ sessionId: cli, status: pick(['idle', 'idle', 'busy']), statusUpdatedAt: START + clock - pick([0, 0, 1000, 5000]), peerProtocol: pick([1, 1, 1, 2]), messagingSocketPath: '/x' });
  const isHappy = chance(0.6);
  if (isHappy) { const record = { ...ownRecord(), status: 'idle', peerProtocol: 1 }; await note(['own', record], () => registry(own, record)); }
  for (let turn = 4 + int(12); turn > 0; turn -= 1) {
    const kind = pick(['pass', 'pass', 'pass', 'out', 'out', 'out', 'out', 'own', 'own', 'other', 'hold', 'hold', 'wake', 'exit', 'control', 'close', 'other']);
    if (kind === 'pass') for (let times = 1 + int(3); times > 0; times -= 1) { await note(['pass', 750], () => pass(750)); await note(['pass', 250], () => pass(250)); }
    else if (kind === 'out' && live()) {
      let data = Buffer.from(`${Array.from({ length: 1 + int(3) }, () => pick(events)).join('\n')}${chance(0.9) ? '\n' : ''}`);
      while (data.length) {
        const part = chance(0.8) ? data : data.subarray(0, 1 + int(data.length));
        await note(['out', part.toString('hex')], () => { children.at(-1).stdout.write(part); });
        data = data.subarray(part.length);
      }
    } else if (kind === 'control' && live() && chance(0.3)) await note(['out', Buffer.from('{"type":"control_request"}\n').toString('hex')], () => { children.at(-1).stdout.write('{"type":"control_request"}\n'); });
    else if (kind === 'own') { const record = chance(0.1) ? null : ownRecord(); await note(['own', record], () => registry(own, record)); }
    else if (kind === 'other') {
      const record = chance(0.4) ? null : pick([{ sessionId: 'x', hostSessionId: 'local_x' }, { sessionId: uuid.toUpperCase() }, { sessionId: 'x', hostSessionId: 'local_y' }]);
      await note(['other', record], () => registry(other, record));
    } else if (kind === 'hold') { const id = pick([cli, cli, cli.toUpperCase(), uuid]); await note(['hold', id], () => wake.hold(id)); }
    else if (kind === 'wake') await note(['wake'], start);
    else if (kind === 'close' && chance(0.2)) await note(['close'], () => wake.close());
    else if (kind === 'exit' && live() && chance(0.5)) await note(['exit'], () => { const child = children.at(-1); child.exitCode = 0; child.emit('exit', 0, null); });
  }
  // The signal 60 s after the end of the input.
  if (live() && chance(0.2)) for (const ms of [750, 58_250, 1000, 1000]) await note(['pass', ms], () => pass(ms));
  lifeRows.push([settings, steps]);
}
Object.assign(globalThis, realTimers);
for (const sleeper of sleepers) sleeper.kill();
await fs.rm(temporary, { recursive: true, force: true });

const rows = (table) => `[\n${table.map((row) => JSON.stringify(row)).join(',\n')}\n]`;
const tables = { coverage, commands, reports, flows, opens, wakeConfigs, binaries, starts, lives: lifeRows };
process.stdout.write(`{\n"desktops": ${JSON.stringify(desktops)},\n${Object.entries(tables).map(([name, table]) => `"${name}": ${rows(table)}`).join(',\n')}\n}\n`);
process.exit(0);
