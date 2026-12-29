// Runs `asb agent` of 1.26.0 (the commands that ask the engine, and the installers of the hooks) with made-up homes, processes, and engines.
// `oracle_agent_command.rs` plays each case with the port.
//
//   ASB_BASELINE=<1.26.0> [SEED=n] [COUNT=n] node make-agent-command.mjs > agent-command.json
//   ASB_BASELINE=<1.26.0> node make-agent-command.mjs letters > agent-command-letters.json
//
// All cases run in this one process: `main` of the baseline reads `process.env` and writes with `console`. COUNT is a scale for the number of random
// cases. Placeholders: `<D>` is the folder of the case, `<pid:n>` and `<start:n>` are its process n, `"<now-5000>"` is a time in a reply, and `<time>`
// one in the output, `<x*n>` is n times the letter x, and `<length>` is the real length of a request body.
import { execFileSync, spawn } from 'node:child_process';
import { chmod, link, lstat, mkdir, mkdtemp, readdir, readFile, readlink, rm, symlink, writeFile } from 'node:fs/promises';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import { pathToFileURL } from 'node:url';

if (process.argv[2] === 'letters') {
  // The code points where the class of `sendName` changes. It is true at 0.
  const hidden = (code) => /[\p{C}\p{Zl}\p{Zp}]/u.test(String.fromCodePoint(code));
  const changes = [];
  for (let code = 1; code <= 0x10ffff; code++) if (hidden(code) !== hidden(code - 1)) changes.push(code);
  console.log(JSON.stringify(changes));
  process.exit(0);
}

const BASE = process.env.ASB_BASELINE;
const { main, claudeHook, codexHook, agyHookSetup } = await import(pathToFileURL(path.join(BASE, 'scripts/asb-agent.mjs')));
const { mcodeHookSetup } = await import(pathToFileURL(path.join(BASE, 'src/mcode-hook.mjs')));
const COUNT = Number(process.env.COUNT || 1);
let state = Number(process.env.SEED || 1) >>> 0;
const random = () => {
  state = (state + 0x6d2b79f5) >>> 0;
  let value = Math.imul(state ^ (state >>> 15), 1 | state);
  value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
  return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
};
const chance = (part) => random() < part;
const pick = (list) => list[Math.floor(random() * list.length)];
const MISSING = undefined;
const ODD = [null, 5, 1.5, true, false, [], {}, ['a', null, 5], { a: 1 }, '', 'text'];
const good = (value, part = 0.93, other = [...ODD, MISSING]) => chance(part) ? value : pick(other);

const PID = 4242;
const TOKEN = 'c'.repeat(64);
const REVISIONS = ['a', 'b', 'd'].map((letter) => letter.repeat(64));
const [REVISION, NEXT, OTHER] = REVISIONS;
const BAD_REVISIONS = ['A'.repeat(64), 'a'.repeat(63), 'a'.repeat(65), null, 5, MISSING, `${'a'.repeat(64)}\n`];
const TEXTS = ['plain', 'Grüße 🎉', 'half \ud83d', 'tab\there', 'line\nbreak', 'esc\u001b[1m', 'c1\u0085', 'nbsp\u00a0', `token ${TOKEN}`, '', ' two words ', 'ls\u2028x'];
const text = () => pick(TEXTS);

// ---- replies of the engine ----
const client = () => ({ clientId: good('board-1', 0.95), sourcesRevision: good(REVISION, 0.8, [NEXT, NEXT, null, ...BAD_REVISIONS]), profilesRevision: good(REVISION, 0.7, [NEXT, OTHER, null, ...BAD_REVISIONS]),
  profilesVisible: good(chance(0.6), 0.95), dirty: good(chance(0.3), 0.95),
  reportedAtMs: good('<now-5000>', 0.7, ['<now-44000>', '<now-46000>', '<now--500>', '<now--2500>', '<now-0>', null, 'x', 1e400]), extra: 'unknown' });
const status = (over = {}) => {
  const value = { apiVersion: 1, pid: PID, mode: pick(['service', 'desktop']), appVersion: '1.26.0', rootDir: '/opt/asb', sourcesPath: '/home/made-up/sources.json', sourcesRevision: REVISION,
    backendRevision: pick([REVISION, REVISION, REVISION, null, OTHER]), ui: { clients: Array.from({ length: pick([0, 0, 1, 1, 2]) }, client) }, extra: 1, ...over };
  if (chance(0.06)) {
    const field = pick(['apiVersion', 'pid', 'mode', 'appVersion', 'rootDir', 'sourcesPath', 'sourcesRevision', 'backendRevision', 'ui']);
    value[field] = pick([...ODD, ...BAD_REVISIONS, 2, '1', 'relative/folder', { clients: {} }]);
  }
  return value;
};
const FAULTS = [{ close: true }, { raw: 'junk\r\n\r\n' }, { raw: 'HTTP/1.1 200 OK\r\nContent-Length: 90\r\n\r\n{' }, { status: 500, raw: 'HTTP/1.1 500 X\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx' }, { text: '' }, { text: '{"a":' },
  { status: 400, json: { error: 'Invalid source. 🎉' } }, { status: 400, json: { error: `half \ud83d ${TOKEN}` } }, { status: 403, json: {} }, { status: 404, json: { error: 'Not found\u001b' } }, { status: 409, json: { error: 'x' } },
  { status: 500, json: { error: 5 } }, { status: 503, json: null }, { status: 201, json: [] }, { json: null }, { json: [] }, { json: 5 }, { json: 'text' }, { json: {} }];
const reply = (json, faults = 0.06) => chance(faults) ? pick(FAULTS) : { json };
const statusOk = () => ({ json: { ...status(), apiVersion: 1, pid: PID, mode: 'service', appVersion: '1', rootDir: '/r', sourcesPath: '/s', sourcesRevision: REVISION, backendRevision: REVISION, ui: { clients: [] } } });

// ---- app sources ----
const DIRS = ['codex-a', 'codex-b', 'claude-a', 'link-a', 'missing', 'other'];
const folder = (name) => pick([`<D>/${name}`, `<D>/${name}`, `<D>/${name}/`, `<D>/x/../${name}`]);
const source = (index) => {
  const provider = pick(['codex', 'codex', 'claude-desktop-code', 'claude-desktop-code', 'opencode', 'pi']);
  const label = pick(['Work', 'Work', 'Home', ' Work ', 'Grüße 🎉', 'half \ud83d', 'a\tb']);
  return { id: pick([`s-${index}`, `s-${index}`, `s-${index}`, 'codex']), provider, name: good(pick(['work', 'work', 'home', `s-${index + 1}`]), 0.95), label: good(label, 0.96), dataDir: folder(pick(DIRS)),
    ...(provider === 'claude-desktop-code' ? { projectsDir: `<D>/${pick(['claude-a', 'link-a'])}/projects` } : {}), launcher: pick(['', '/usr/bin/true', '/usr/bin/../bin/true']), enabled: good(chance(0.8), 0.95),
    ...(chance(0.6) ? { color: pick(['#A28CAA', '#a28caa', '#123456']) } : {}), ...(chance(0.5) ? { showMarker: chance(0.5) } : {}), ...(chance(0.3) ? { remoteClaude: 'host' } : {}),
    builtin: false, ...(chance(0.1) ? { 7: 'index key' } : {}) };
};
const sourceList = (sources, over = {}) => ({ ...(chance(0.1) ? { 3: 'index key' } : {}), revision: good(REVISION, 0.97, BAD_REVISIONS), sources, ...(chance(0.3) ? { providers: ['codex', 1.50, { 'half \ud83d': '\ud83d' }], warning: '' } : {}), ...over });
const input = (sources) => {
  const from = sources.length ? pick(sources) : source(0);
  const full = Object.fromEntries(['provider', 'label', 'dataDir', 'launcher', 'enabled', 'projectsDir', 'remoteClaude', 'color', 'showMarker'].filter((key) => key in from).map((key) => [key, from[key]]));
  const keys = Object.keys(full).filter((key) => ['provider', 'dataDir'].includes(key) ? chance(0.93) : chance(0.5));
  const value = Object.fromEntries(keys.map((key) => [key, chance(0.92) ? full[key] : pick(['provider', 'codex', 'claude-desktop-code', 'New label', ' Work ', `<D>/${pick(DIRS)}`, 'relative', '#A28CAA', '#a28caa', true, false, null, 5, [], {}, 'half \ud83d'])]));
  if (chance(0.05)) value[pick(['id', 'builtin', 'name', '__proto__', '1'])] = 'x';
  return value;
};
const inputText = (value) => chance(0.93) ? JSON.stringify(value) : pick(['', '{', '[]', 'null', '5', '{}', `\ufeff${JSON.stringify(value)}`, `{"label":"${'x'.repeat(64 * 1024 - 12)}"}`, `{"label":"${'x'.repeat(64 * 1024 - 11)}"}`,
  '{"label":"a","label":"b","enabled":1.0}', '{"dataDir":"/x\\ud800/../y\\ud801","color":"\\ud83d"}']);

const WORLD = [{ path: 'codex-a/state_5.sqlite', text: 'x', mode: 0o600 }, { path: 'codex-b/state_5.sqlite', hardLink: 'codex-a/state_5.sqlite' }, { path: 'claude-a/projects/x', text: '', mode: 0o600 },
  { path: 'link-a', link: '<D>/claude-a' }, { path: 'other/x', text: '', mode: 0o600 }, { path: 'pipe', isPipe: true }];

const base = () => ({ HOME: '<D>/home', XDG_RUNTIME_DIR: '<D>/run' });
const withJson = (args) => {
  const list = [...args];
  for (let count = pick([0, 0, 1, 1, 1, 1, chance(0.1) ? 2 : 1]); count > 0; count--) list.splice(chance(0.85) ? list.length : Math.floor(random() * (list.length + 1)), 0, '--json');
  return list;
};

function sourcesCase() {
  const sources = Array.from({ length: pick([0, 1, 1, 2, 2, 3]) }, (_, index) => source(index));
  const selector = pick([...sources.map(({ id }) => id), ...sources.map(({ id }) => id), ...sources.map(({ name }) => name).filter((name) => typeof name === 'string'), 'work', 'missing-id', 'Bad', '-x', 'a'.repeat(80), 'a'.repeat(81)]);
  const word = pick(['list', 'get', 'add', 'add', 'add', 'update', 'update', 'update', 'remove', 'remove']);
  const file = pick(['<D>/input.json', '<D>/input.json', '<D>/input.json', '<D>/input.json', '<D>/input.json', '../input.json', '../input.json', '-', '-', '<D>/other', '<D>/none.json', '<D>/pipe', '/dev/null']);
  const args = ['sources', word, ...(['get', 'remove', 'update'].includes(word) ? [selector] : []), ...(['add', 'update'].includes(word) ? ['--file', file] : [])];
  const value = input(sources);
  const saved = [...sources.map((item) => item.id === selector ? { ...item, ...value } : item), ...(word === 'add' ? [{ id: 'new-1', ...value }] : [])].filter((item) => word !== 'remove' || item.id !== selector);
  const write = { ...sourceList(saved, { revision: good(pick([NEXT, NEXT, OTHER]), 0.95, BAD_REVISIONS), savedRevision: good(NEXT, 0.93, BAD_REVISIONS) }) };
  if (chance(0.05)) write.sources = pick([MISSING, null, {}, [null], [5], [{ id: null }, ...saved]]);
  const later = good(sourceList(saved, { revision: pick([NEXT, NEXT, NEXT, REVISION]) }), 0.97, [{}]);
  const taken = { ...status(), apiVersion: 1, pid: PID, mode: 'service', appVersion: '1', rootDir: '/r', sourcesPath: '/s', sourcesRevision: NEXT, backendRevision: pick([NEXT, NEXT, REVISION, null]),
    ui: { clients: chance(0.9) ? [] : [{ clientId: 'b', sourcesRevision: pick([NEXT, NEXT, REVISION]), profilesRevision: NEXT, profilesVisible: chance(0.5), dirty: chance(0.4), reportedAtMs: pick(['<now--500>', '<now--500>', '<now--500>', '<now-20000>']) }] } };
  const lists = word === 'add' || word === 'update' || word === 'remove' ? [reply(sourceList(sources), 0.03), reply(later, 0.03)] : [reply(sourceList(sources))];
  return { name: 'sources', args: withJson(args), env: base(), before: [...WORLD, { path: 'input.json', text: inputText(value), mode: 0o600 }], stdin: file === '-' ? inputText(value) : null,
    engine: { 'GET /api/agent/status': [reply(status({ mode: 'service' }), 0.03), reply(taken, 0.03)], 'GET /api/sources': lists, POST: [reply(write, 0.05)] } };
}

const WORDS = ['status', 'peers', 'sources', 'list', 'get', 'add', 'update', 'remove', '--json', '--file', '--wait', '--source', 'codex', '', '-', '5', '60', '61', '0060', '1.5', '-1', '+5', 'claude-wait', 'codex-wait',
  'resolve-session', 'open-session', '--', '--x', 'x', 'asb:1234/abcdefgh', '99999999999999999999999999', '٣'];
const linesCase = () => ({ name: 'lines', args: [...(chance(0.75) ? [pick(['status', 'peers', 'sources', 'resolve-session', 'open-session', 'claude-wait', 'x'])] : []), ...Array.from({ length: pick([0, 1, 1, 2, 3, 4]) }, () => pick(WORDS))]
  .filter((word, index, list) => !(index === 0 && list.length === 1 && word.endsWith('-wait'))),
  env: base(), before: [], stdin: '', engine: chance(0.8) ? { 'GET /api/agent/status': [statusOk()], 'GET /api/sources': [{ json: sourceList([]) }], POST: [{ status: 404, json: { error: 'Not found' } }] } : null });

const statusCase = () => ({ name: 'status', args: withJson(['status']), env: chance(0.8) ? base() : pick([{ HOME: '<D>/home', XDG_RUNTIME_DIR: 'relative' }, { HOME: '<D>/home', XDG_STATE_HOME: '<D>/state' }, { HOME: '', XDG_RUNTIME_DIR: '<D>/run' }]),
  before: [], stdin: null, engine: chance(0.95) ? { 'GET /api/agent/status': [reply(status(), 0.2)] } : null,
  runtime: chance(0.85) ? MISSING : pick([{ fileMode: 0o644 }, { folderMode: 0o755 }, { text: '{' }, { text: '{"schema":1}' }, { port: 1 }, { padding: 5000 }]) });

const MACHINE = '0123456789abcdef';
const REFERENCES = [`asb:1/${MACHINE}/codex/${'cd'.repeat(16)}/codex:22222222-2222-4222-8222-222222222222`, `asb:1/${MACHINE}/claude-a/${'0f'.repeat(16)}/pi:made_up-1`, 'asb:1/bad', 'asb:0123/abcdefgh', 'half \ud83d', `asb:1/${MACHINE}/${'x'.repeat(400)}`];
const NAMES = ['sample', 'sample', '测试 🎉', 'x'.repeat(256), 'x'.repeat(257), '🎉'.repeat(128), `${'🎉'.repeat(128)}x`, '', 42, null, 'bad\u2028name', 'bad\u200bname', 'bad\nname', 'bad\x7f', 'half \ud83d', '\udf89 low', 'private \ue000', 'new \u{1ccfa}', 'unassigned \u0378',
  'a, [b]', ' ', 'nbsp\u00a0', '\ufeff', 'e\u0301', `n ${TOKEN}`, MISSING];
const sessionReply = (over = {}) => {
  const value = { apiVersion: good(1, 0.97), ok: good(true, 0.9, [false, false, false, 'x', 1, MISSING]), ...(chance(0.3) ? { command: 'x', compactReference: pick(['asb:own', 5, 'c\u0007']) } : {}), form: good(pick(['full', 'short', 'compact']), 0.95),
    availability: good(pick(['found', 'not-found']), 0.95), identity: good({ reference: good(pick(REFERENCES), 0.9), machineId: MACHINE, 2: 1.0 }, 0.75, [MISSING, null, 'text', [], {}]),
    referenceUnavailable: good(MISSING, 0.8, ['old-peer', 'x\u0007y', null, 5]), display: good({ machineName: good(text(), 0.8), sourceName: good(text(), 0.8), providerLabel: good('Codex', 0.6) }, 0.8, [MISSING, null, {}, 'text']),
    location: good(pick(['local', 'member']), 0.9), sendName: pick(NAMES), code: good('made-up-code', 0.7), message: good(text(), 0.8), ...over };
  return value;
};
const environment = () => ({ ...base(), ...(chance(0.7) ? { CLAUDE_CONFIG_DIR: pick(['<D>/claude-a', '<D>/link-a', '<D>/link-a/../link-a/', '<D>/missing/x/..', '', 'relative', '/']) } : {}) });
const resolveCase = () => ({ name: 'resolve', args: withJson(['resolve-session', pick([...REFERENCES.slice(0, 4), 'codex/x y', 'half']), ...(chance(0.3) ? ['--source', pick(['codex', 'claude-a', 'Bad'])] : [])]), env: environment(), before: WORLD, stdin: null,
  engine: { 'GET /api/agent/status': [reply(status({ mode: 'service' }), 0.02)], POST: [reply(sessionReply(), 0.08)] } });
const openReply = () => ({ ...sessionReply({ command: good('open-session', 0.97, ['x', MISSING, 'status', 'peers']), result: good(pick(['live', 'opened', 'opened', 'refused']), 0.95), notes: good(Array.from({ length: pick([0, 1, 2]) }, text), 0.7, [MISSING, null, 'text', 5, [null, 5, ['a', 'b']], [{ a: 1 }], [{ toString: 1 }]]) }) });
const openCase = (wait) => ({ name: 'open', args: withJson(['open-session', pick(REFERENCES.slice(0, 4)), ...(wait || chance(0.3) ? ['--wait', wait ? String(wait) : '0'] : [])]), env: environment(), before: WORLD, stdin: null,
  engine: { 'GET /api/agent/status': [reply(status({ mode: 'service' }), 0.02)], POST: [wait ? { json: { ...openReply(), apiVersion: 1, ok: true, result: 'opened', command: 'open-session' }, delay: pick([0, 300]) } : reply(openReply(), 0.08),
    ...(wait ? [{ ...reply({ ...sessionReply(), apiVersion: 1, ok: true, sendName: '' }, 0.15), delay: pick([0, 1200]) }, reply({ ...sessionReply(), ok: true }, 0.2)] : [])] } });

function peersCase() {
  const count = pick([0, 1, 2, 3, 4]);
  const homes = ['<D>/claude-a', '<D>/link-a', '<D>/other', 'relative', '', '<D>/missing', '<D>/home/.claude', '<D>/codex-a', '/bad\ufffd'];
  const processes = Array.from({ length: count }, () => ({ env: [['SECRET', 'env-sentinel'], ...(chance(0.6) ? [['CLAUDE_CONFIG_DIR', pick(homes)]] : []), ...(chance(0.5) ? [['CODEX_HOME', pick(homes)]] : []), ['XCODEX_HOME', '/x']] }));
  const folders = ['home/.claude/sessions', 'claude-a/sessions'];
  const records = processes.map((_, index) => {
    const record = { pid: `<pid:${index}>`, procStart: `<start:${index}>`, sessionId: good(`id-${index}`, 0.96), name: good(pick(['dup', 'dup', 'one', 'half \ud83d', 'Grüße 🎉', 'a\nb', '\uffff', '🎉']), 0.96), status: good(pick(['idle', 'busy']), 0.9),
      cwd: good(pick(['/work', '/work\nnext', `/${TOKEN}`]), 0.9), kind: good('interactive', 0.9), entrypoint: good(pick(['cli', 'claude-desktop', 'codex-asb-bridge', 'codex-asb-bridge']), 0.95), peerToken: 'auth-sentinel' };
    return { path: `${pick(folders)}/<pid:${index}>.json`, text: JSON.stringify(record).replace('"<pid:', '<pid:').replace(/(<pid:\d>)"/, '$1'), mode: 0o600 };
  });
  const extra = [...(chance(0.5) ? [{ path: 'home/.codex/config.toml', text: '', mode: 0o600 }] : []), ...(chance(0.4) ? [{ path: 'home/.codex-work/config.toml', text: '', mode: 0o600 }] : []), ...(chance(0.3) ? [{ path: 'home/.codex-link', link: '<D>/codex-a' }, { path: 'codex-a/config.toml', text: '', mode: 0o600 }] : []),
    ...(chance(0.2) ? [{ path: 'home/.codex-folder/config.toml', dir: true, mode: 0o700 }] : []), ...(chance(0.08) ? [{ path: 'home/.claude/sessions', dir: true, mode: 0o000 }] : []), { path: 'home/.claude/sessions/1.json', text: '{"pid":1,"name":"x","sessionId":"y","procStart":"1"}', mode: 0o600 }];
  const locked = extra.some(({ mode }) => mode === 0);
  const sources = Array.from({ length: pick([0, 1, 2, 3, 4]) }, (_, index) => source(index));
  if (chance(0.5)) sources.push({ id: 'claude-x', name: 'claude-x', provider: 'claude-desktop-code', dataDir: '/x', projectsDir: pick(['<D>/home/.claude/projects', '<D>/claude-a/projects', '']) });
  return { name: 'peers', args: withJson(['peers']), env: base(), processes, before: [...WORLD, ...(locked ? extra.filter(({ path: file }) => !file.endsWith('1.json')) : [...records, ...extra])], stdin: null,
    engine: { 'GET /api/agent/status': [statusOk()], 'GET /api/sources': [reply(sourceList(sources), 0.03)] } };
}

// ---- installers ----
const LAUNCHERS = ['/opt/asb-test/bin/asb', '/opt/asb-test/bin/asb', '<D>/bin/asb', '<D>/bin/link', '/opt/a b/asb', "/opt/it's/asb", '/opt/tab\t/asb', '/opt/c1\u0085/asb', 'relative/asb', '', MISSING];
const WINDOWS_LAUNCHERS = ['C:\\Users\\A B\\npm\\asb.cmd', 'C:\\Users\\A B\\npm\\asb.CMD', 'C:\\a%b\\asb.cmd', 'C:\\a&b\\asb.exe', 'C:\\it’s\\asb.bat', 'C:\\asb.ps1', 'relative\\asb.cmd', '', MISSING, 'C:\\a"b\\asb.cmd', 'C:\\c1\u0085\\asb.cmd'];
const settings = (launcher, windows) => {
  const line = (word) => `${pick([launcher || '/other/asb', '/other/asb'])} agent ${word}`;
  const quoted = (word) => `'${launcher}' agent ${word}`;
  const hook = (word, timeout) => ({ type: 'command', command: chance(0.7) ? line(word) : windows ? `"${launcher}" agent ${word}` : quoted(word), timeout });
  const theirs = { matcher: 'Bash', hooks: [{ type: 'command', command: '/usr/local/bin/check' }] };
  return pick([{}, { model: 'made-up', 2: 1.50, 1: 'half \ud83d' }, { hooks: {} }, { hooks: [] }, [], null, { hooks: { PermissionRequest: [theirs, { matcher: pick(['*', 'AskUserQuestion']), hooks: [hook('claude-wait', 21600)] }] } },
    { hooks: { PermissionRequest: [{ matcher: '^Bash$', hooks: [hook('codex-wait', 45)] }] }, last: 1 }, { asb: { Stop: [] }, z: 1 }, { title: { type: 'command', command: quoted('agy-title'), enabled: true } },
    { title: { type: 'command', command: 'own' }, asb: null }, { enabled: false, hooks: { Stop: [{ matcher: '*', hooks: [{ type: 'command', command: quoted('mcode-hook Stop'), timeout: 5 }] }], Own: [theirs] } }]);
};
function hookCase(windows) {
  const app = pick(['claude-hook', 'claude-hook', 'codex-hook', 'codex-hook', 'agy-hook', 'agy-hook', 'mcode-hook', 'mcode-hook']);
  const launcher = pick(windows ? WINDOWS_LAUNCHERS : LAUNCHERS);
  const files = { 'claude-hook': ['profile/settings.json', 'second/settings.json'], 'codex-hook': ['profile/hooks.json', 'second/hooks.json'], 'agy-hook': ['home/.gemini/config/hooks.json', 'profile/sub/hooks.json', 'home/.gemini/antigravity-cli/settings.json'],
    'mcode-hook': ['home/.minimax/hooks.json', 'profile/hooks.json', 'home/.minimax-work/hooks.json'] }[app];
  const folders = [...new Set(files.map((file) => path.dirname(file)))].filter(() => chance(0.85)).map((dir) => ({ path: dir, dir: true, mode: 0o700 }));
  const before = [...folders, ...files.filter((file) => folders.some((dir) => path.dirname(file) === dir.path) && chance(0.7)).map((file) => chance(0.94) ? { path: file, text: chance(0.93) ? JSON.stringify(settings(launcher, windows), null, pick([0, 2])) : pick(['{', '', '"x"']), mode: pick([0o600, 0o600, 0o644, 0o444]) }
    : { path: file, link: pick(['<D>/none.json', '<D>/elsewhere.json']) }), { path: 'elsewhere.json', text: '{"a":1}', mode: 0o600 }, { path: 'bin/asb', text: '#!/bin/sh\n', mode: 0o755 }, { path: 'bin/link', link: '<D>/bin/asb' }];
  const option = { 'claude-hook': '--config-dir', 'codex-hook': '--codex-home', 'agy-hook': '--file', 'mcode-hook': '--file' }[app];
  const place = () => pick(app === 'agy-hook' || app === 'mcode-hook' ? ['<D>/profile/hooks.json', '<D>/profile/sub/hooks.json', '<D>/none/hooks.json', '<D>/x/../profile/hooks.json', 'relative.json', '', '<D>/profile/a\u0007.json', '<D>/profile/c1\u0085.json']
    : ['<D>/profile', '<D>/profile', '<D>/second/', '<D>/x/../profile', '<D>/none', '<D>/home', '<D>/home/.claude', 'relative', '', '<D>/a\u0007', '<D>/c1\u0085']);
  const action = pick(['install', 'install', 'install', 'remove', 'status', 'status']);
  let args = [app, action, ...(chance(0.55) ? [option, place()] : []), ...(app === 'mcode-hook' && chance(0.4) ? ['--data-dir', pick(['<D>/profile', '<D>/none', 'relative', ''])] : [])];
  if (chance(0.1)) args = pick([[app, ...(app.startsWith('a') || app.startsWith('m') ? ['status'] : [])], [app, 'status', option], [app, 'status', '--other', '/x'], [app, 'status', option, '/x', 'more'], [app, 'status', '--json', '--json'], ...(app.startsWith('c') ? [[app, 'bogus'], [app, '--json', 'status']] : [])]);
  args = args.concat(chance(0.4) && args.length > 1 ? ['--json'] : []);
  const sources = pick([null, null, [['<D>/profile/projects', true], ['<D>/second/projects', true]], [['<D>/profile/projects', true], ['<D>/second/projects', false], ['<D>/x/transcripts', true]], []]);
  if (sources && app.startsWith('c')) {
    before.push({ path: 'config/asb/sources.json', mode: 0o600, text: JSON.stringify({ version: 1, sources: [
      { id: 'claude-desktop-code', provider: 'claude-desktop-code', label: 'Claude', dataDir: '<D>/app', projectsDir: '<D>/home/.claude/projects', launcher: '', enabled: false },
      ...sources.map(([dir, enabled], index) => app === 'claude-hook' ? { id: `claude-${index}`, provider: 'claude-desktop-code', label: `C ${index}`, dataDir: `<D>/app-${index}`, projectsDir: dir, launcher: '', enabled }
        : { id: `codex-${index}`, provider: 'codex', label: `X ${index}`, dataDir: path.dirname(dir), launcher: '', enabled }), { id: 'codex', provider: 'codex', label: 'Codex', dataDir: '<D>/second', launcher: '', enabled: chance(0.5) }] }) });
  }
  const env = { HOME: '<D>/home', XDG_CONFIG_HOME: '<D>/config', XDG_DATA_HOME: '<D>/data', XDG_STATE_HOME: '<D>/state', ...(launcher === MISSING ? {} : { ASB_INSTALLED_LAUNCHER: launcher }),
    ...(app === 'mcode-hook' && chance(0.3) ? pick([{ MINIMAX_PROFILE: 'work' }, { MINIMAX_DATA_DIR: '<D>/profile' }, { MAVIS_DATA_DIR: ' ~/.minimax-work ' }, { MINIMAX_PROFILE: 'default' }]) : {}) };
  if (windows) {
    env.USERPROFILE = '<D>/home';
    env.HOME = '/made-up/ignored';
    if (chance(0.5)) env.APPDATA = pick(["<D>/Sam's roaming", 'relative']);
    if (chance(0.4)) env.PATH = pick(['<D>/npm-prefix', 'relative;<D>/npm-prefix', '']);
    if (chance(0.4)) before.push({ path: "Sam's roaming/npm/asb.cmd", text: '', mode: 0o600 });
    if (chance(0.4)) before.push({ path: 'npm-prefix/asb.cmd', text: '', mode: 0o600 });
    if (chance(0.2)) before.push({ path: 'home/AppData/Roaming/npm/asb.cmd', text: '', mode: 0o600 });
  }
  return { name: `hooks${windows ? ' win32' : ''}`, args, env, before, stdin: null, engine: null, ...(windows ? { platform: 'win32' } : {}) };
}

// Half an emoji is no private character, also when the two are at the same place.
const [HALF, PRIVATE] = ['/\ud83d', '/\u{10003d}'];
const lettersCase = ([word, key, old, next]) => {
  const saved = { id: 's-0', provider: 'claude-desktop-code', name: 'work', label: 'Work', dataDir: '<D>/claude-a', projectsDir: '<D>/claude-a/projects', launcher: '', enabled: true, [key]: old };
  const change = { ...(word === 'add' ? { provider: saved.provider, dataDir: saved.dataDir } : {}), [key]: next };
  const taken = { ...statusOk().json, sourcesRevision: NEXT, backendRevision: NEXT };
  return { name: 'letters', args: ['sources', word, ...(word === 'add' ? [] : ['s-0']), '--file', '<D>/input.json', '--json'], env: base(), before: [...WORLD, { path: 'input.json', text: JSON.stringify(change), mode: 0o600 }], stdin: null,
    engine: { 'GET /api/agent/status': [statusOk(), { json: taken }], 'GET /api/sources': [{ json: { revision: REVISION, sources: [saved] } }, { json: { revision: NEXT, sources: [{ ...saved, ...change }] } }],
      POST: [{ json: { revision: NEXT, savedRevision: NEXT, sources: [{ ...saved, ...change }] } }] } };
};
const LETTERS = [...['launcher', 'dataDir', 'projectsDir'].flatMap((key) => [['update', key, PRIVATE, HALF], ['update', key, HALF, PRIVATE]]), ['update', 'launcher', HALF, `${HALF}/x/..`], ['update', 'launcher', PRIVATE, `${PRIVATE}/`],
  ['add', 'launcher', PRIVATE, HALF], ['add', 'launcher', HALF, PRIVATE], ['add', 'dataDir', PRIVATE, HALF]];

// ---- the play ----
const compress = (value) => value.replace(/([abcdx])\1{59,}/g, (run, letter) => `<${letter}*${run.length}>`);
const wait = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });
async function startEngine(routes, requests) {
  const next = new Map();
  const server = net.createServer((socket) => {
    socket.on('error', () => {});
    let data = Buffer.alloc(0);
    let done = false;
    socket.on('data', async (chunk) => {
      data = Buffer.concat([data, chunk]);
      const end = data.indexOf('\r\n\r\n');
      if (done || end < 0) return;
      const [line, ...headers] = data.subarray(0, end).toString().split('\r\n');
      const length = Number(headers.map((header) => /^content-length: (\d+)$/i.exec(header)).find(Boolean)?.[1] || 0);
      if (data.length < end + 4 + length) return;
      done = true;
      const known = headers.map((header) => compress(header.replace(/^[^:]+/, (name) => name.toLowerCase()).replaceAll(String(server.address().port), '<port>'))
        .replace(/^(content-length: )(\d+)$/, (whole, name, size) => Number(size) === data.length - end - 4 ? `${name}<length>` : whole)).sort();
      requests.push({ line, headers: known, body: data.subarray(end + 4).toString() });
      const [method, route] = line.split(' ');
      const key = method === 'POST' ? 'POST' : `${method} ${route}`;
      const replies = routes[key] || [{ status: 404, text: '{"error":"No such made-up route."}' }];
      const at = next.get(key) || 0;
      next.set(key, at + 1);
      const { status = 200, text: body, raw, close, delay } = replies[Math.min(at, replies.length - 1)];
      if (delay) await wait(delay);
      if (close) { socket.destroy(); return; }
      const sent = (body ?? '').replace(/"<now-(-?\d+)>"/g, (_, age) => String(Date.now() - Number(age)));
      socket.end(raw ?? `HTTP/1.1 ${status} OK\r\nContent-Type: application/json\r\nContent-Length: ${Buffer.byteLength(sent)}\r\nConnection: close\r\n\r\n${sent}`);
    });
  });
  await new Promise((resolve) => { server.listen(0, '127.0.0.1', resolve); });
  return server;
}

async function listFiles(dir, start = '') {
  const files = {};
  for (const name of await readdir(path.join(dir, start)).catch(() => [])) {
    const file = path.join(start, name);
    const info = await lstat(path.join(dir, file));
    const mode = (info.mode & 0o777).toString(8);
    if (info.isSymbolicLink()) files[file] = `link ${await readlink(path.join(dir, file))}`;
    else if (info.isDirectory()) Object.assign(files, { [file]: `folder ${mode}` }, await listFiles(dir, file));
    else if (info.isFile()) files[file] = `${mode} ${await readFile(path.join(dir, file), 'utf8')}`;
  }
  return files;
}

const root = await mkdtemp(path.join(os.tmpdir(), 'asb-agent-command-'));
const startEnv = { ...process.env };
const realLog = console.log;

async function play(item, index) {
  const dir = path.join(root, String(index));
  for (const name of ['', 'home', 'run', 'cwd']) await mkdir(path.join(dir, name), { mode: 0o700 });
  const processes = (item.processes || []).map(({ env }) => spawn('/usr/bin/sleep', ['60'], { env: Object.fromEntries(env.map(([name, value]) => [name, value.replaceAll('<D>', dir)])), stdio: 'ignore' }));
  const starts = await Promise.all(processes.map(async (child) => (await readFile(`/proc/${child.pid}/stat`, 'utf8')).split(') ').pop().split(' ')[19]));
  const expand = (value) => value.replaceAll('<D>', dir).replace(/<pid:(\d)>/g, (_, at) => processes[at].pid).replace(/<start:(\d)>/g, (_, at) => starts[at]);
  for (const file of item.before) {
    const target = path.join(dir, expand(file.path));
    await mkdir(path.dirname(target), { recursive: true, mode: 0o700 });
    if (file.dir) await mkdir(target, { recursive: true });
    else if (file.link) await symlink(expand(file.link), target);
    else if (file.isPipe) execFileSync('mkfifo', [target]);
    else if (file.hardLink) await link(path.join(dir, file.hardLink), target);
    else await writeFile(target, expand(file.text));
    if (file.mode !== undefined) await chmod(target, file.mode);
  }
  const engine = item.engine && Object.fromEntries(Object.entries(item.engine).map(([route, replies]) => [route, replies.map(({ json, ...rest }) => json === undefined ? rest : { ...rest, text: JSON.stringify(json) })]));
  const requests = [];
  const server = engine && await startEngine(Object.fromEntries(Object.entries(engine).map(([route, replies]) => [route, replies.map((one) => ({ ...one, ...(one.text === undefined ? {} : { text: expand(one.text) }) }))])), requests);
  if (server) {
    const { fileMode = 0o600, folderMode = 0o700, text: own, port = server.address().port, padding = 0 } = item.runtime || {};
    const folder = path.join(dir, item.env.XDG_STATE_HOME ? 'state/asb/run' : 'run/asb');
    await mkdir(folder, { recursive: true, mode: 0o700 });
    await writeFile(path.join(folder, 'service.json'), (own ?? JSON.stringify({ schema: 1, pid: PID, port, sourceToken: TOKEN })) + ' '.repeat(padding));
    await chmod(path.join(folder, 'service.json'), fileMode);
    await chmod(folder, folderMode);
  }
  const env = Object.fromEntries(Object.entries(item.env).map(([name, value]) => [name, expand(value)]));
  for (const name of Object.keys(process.env)) delete process.env[name];
  // The Windows rules run in the test program itself, which has another home folder.
  Object.assign(process.env, { PATH: '/usr/bin:/bin' }, item.platform ? { HOME: '/made-up/home' } : env);
  process.chdir(path.join(dir, 'cwd'));
  const [out, err] = [[], []];
  console.log = (line) => { out.push(`${line}\n`); };
  console.error = (line) => { err.push(`${line}\n`); };
  Object.defineProperty(process, 'stdin', { configurable: true, value: Readable.from(item.stdin === null ? [] : [Buffer.from(expand(item.stdin))]) });
  const args = item.args.map(expand);
  let code;
  try {
    const setup = { 'claude-hook': claudeHook, 'codex-hook': codexHook, 'agy-hook': agyHookSetup, 'mcode-hook': mcodeHookSetup }[args[0]];
    code = item.platform ? await setup(args.slice(1), { platform: item.platform, env }) : await main(args);
  } catch (error) {
    code = 1;
    err.push(`${error.name}: ${error.message}\n`);
  }
  console.log = realLog;
  for (const child of processes) child.kill('SIGKILL');
  server?.close();
  const normal = (value) => compress(processes.reduce((result, child, at) => result.replaceAll(String(child.pid), `<pid:${at}>`).replaceAll(starts[at], `<start:${at}>`), value.toWellFormed().replaceAll(dir, '<D>'))
    .replace(/"reportedAtMs":\d{13}\b/g, '"reportedAtMs":<time>'));
  for (const { path: file, mode } of item.before) if (mode === 0) await chmod(path.join(dir, file), 0o700);
  // Only the installers write files.
  const files = item.name.startsWith('hooks') ? Object.fromEntries(Object.entries(await listFiles(dir)).map(([name, value]) => [normal(name), normal(value)])) : null;
  process.chdir(root);
  await rm(dir, { recursive: true, force: true });
  // A wait for a board asks for the status many times.
  const asked = requests.map(({ line, headers, body }) => ({ line, headers, body: normal(body) })).filter((request, at, list) => !(request.line.startsWith('GET /api/agent/status') && list[at - 1]?.line === request.line));
  const before = item.before.map((file) => file.text === undefined ? file : { ...file, text: compress(file.text) });
  const kept = engine && Object.fromEntries(Object.entries(engine).map(([route, replies]) => [route, replies.map((one) => ({ ...one, ...(one.text === undefined ? {} : { text: compress(one.text) }) }))]));
  return { ...item, before, stdin: item.stdin && compress(item.stdin), engine: kept, code, stdout: normal(out.join('')), stderr: normal(err.join('')), requests: asked, files };
}

const times = (count, make) => Array.from({ length: Math.ceil(count * COUNT) }, make);
const cases = [...times(130, sourcesCase), ...times(40, linesCase), ...times(35, statusCase), ...times(45, resolveCase), ...times(45, () => openCase(0)), ...times(8, () => openCase(pick([1, 2]))), ...times(30, peersCase),
  ...times(70, () => hookCase(false)), ...times(35, () => hookCase(true)), ...LETTERS.map(lettersCase)];
const played = [];
for (const [index, item] of cases.entries()) played.push(await play(item, index));
Object.assign(process.env, startEnv);
await rm(root, { recursive: true, force: true });
process.stdout.write(`[\n${played.map((item) => JSON.stringify(item)).join(',\n')}\n]\n`);
