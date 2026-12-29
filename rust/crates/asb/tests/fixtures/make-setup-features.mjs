// Plays `asb features`, the default features, and `asb setup` of 1.26.0 with random made-up homes (Node.js 24).
//
//   ASB_BASELINE=<baseline> [SEED=n] [COUNT=n] node make-setup-features.mjs > setup-features.json
//
// The hook commands, the `network` command, and all files are the real ones; ASB Bridge, the engine, the service, and GNOME Shell are made up. The
// `programs` cases run the real commands with made-up apps on PATH. `adapted` has every difference of 2.0.0.
//
// The generator starts itself with an environment that has only temporary folders, and it stops before the first case when a variable is missing or is
// not below its temporary folder: `asb bridge uninstall` deletes folders in XDG_RUNTIME_DIR.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import { fileURLToPath, pathToFileURL } from 'node:url';

const FOLDERS = { HOME: 'h', USERPROFILE: 'h', XDG_CONFIG_HOME: 'h/config', XDG_DATA_HOME: 'h/data', XDG_STATE_HOME: 'h/state', XDG_CACHE_HOME: 'h/cache', XDG_RUNTIME_DIR: 'h/run',
  APPDATA: 'h/AppData/Roaming', LOCALAPPDATA: 'h/AppData/Local', CLAUDE_CONFIG_DIR: 'h/.claude', PATH: 'bin' };
const envOf = (folder) => Object.fromEntries(Object.entries(FOLDERS).map(([name, place]) => [name, path.join(folder, place)]));
function guard(env, root) {
  for (const name of Object.keys(FOLDERS)) {
    const folder = env[name];
    if (typeof folder !== 'string' || path.resolve(folder) !== folder || !folder.startsWith(`${root}/`)) throw new Error(`${name} is not below the temporary folder ${root}`);
  }
}

if (process.argv[2] !== 'play') {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'asb-setup-features-')));
  const own = path.join(root, 'own');
  fs.mkdirSync(path.join(own, 'h'), { recursive: true });
  const env = { ...envOf(own), ASB_BASELINE: process.env.ASB_BASELINE, SEED: process.env.SEED || '1', COUNT: process.env.COUNT || '600', TZ: 'UTC' };
  // To prove the guard: `GUARD_TEST=XDG_RUNTIME_DIR` takes this variable away.
  delete env[process.env.GUARD_TEST];
  const { status } = spawnSync(process.execPath, [fileURLToPath(import.meta.url), 'play', root], { cwd: own, env, stdio: 'inherit' });
  fs.rmSync(root, { recursive: true, force: true });
  process.exit(status ?? 1);
}

const root = process.argv[3];
if (!root?.startsWith(`${fs.realpathSync(os.tmpdir())}/asb-setup-features-`)) throw new Error('Start the generator without arguments.');
guard(process.env, root);
process.umask(0o022);
const BASE = fs.realpathSync(process.env.ASB_BASELINE);
const load = (file) => import(pathToFileURL(path.join(BASE, file)));
const { addDefaultFeatures, featureContext, features, main: featuresMain } = await load('scripts/asb-features.mjs');
const { main: setupMain } = await load('scripts/asb-setup.mjs');
const { claudeHook, codexHook, agyHookSetup } = await load('scripts/asb-agent.mjs');
const { mcodeHookSetup } = await load('src/mcode-hook.mjs');
const { PANEL_UUID } = await load('scripts/asb-package.mjs');

let seed = Number(process.env.SEED) >>> 0;
const random = () => {
  seed = (seed + 0x6d2b79f5) >>> 0;
  let value = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
  return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
};
const chance = (part) => random() < part;
const pick = (list) => list[Math.floor(random() * list.length)];
const some = (list, part = 0.5) => list.filter(() => chance(part));
const up = (count) => Array.from({ length: Math.floor(random() * (count + 1)) });

// The decided differences: the launcher of a package without its install wrapper (C-05), and the program of the firewall rule (D-11).
const adapted = (text, folder) => text.replaceAll(`${BASE}/scripts/asb.mjs`, '<R>/scripts/asb').replaceAll('allow node.exe on', 'allow asb.exe on').replaceAll(BASE, '<R>').replaceAll(folder, '<T>');
const texts = [];
const numbers = new Map();
const numberOf = (text) => { if (!numbers.has(text)) numbers.set(text, texts.push(text) - 1); return numbers.get(text); };

function tree(folder) {
  const files = {};
  const visit = (name) => {
    for (const entry of fs.readdirSync(path.join(folder, name)).sort()) {
      const own = name ? `${name}/${entry}` : entry;
      const file = path.join(folder, own);
      const info = fs.lstatSync(file);
      if (info.isSymbolicLink()) files[own] = { link: adapted(fs.readlinkSync(file), folder) };
      else if (info.isDirectory()) { files[own] = { folder: info.mode & 0o7777 }; visit(own); }
      // Its process ID and port are other ones in each run.
      else if (own === 'h/run/asb/service.json') files[own] = { mode: info.mode & 0o7777 };
      else files[own] = { mode: info.mode & 0o7777, text: numberOf(adapted(fs.readFileSync(file, 'utf8'), folder)) };
    }
  };
  visit('');
  return files;
}
function changesOf(before, after) {
  const changes = {};
  for (const name of Object.keys(before)) if (!(name in after)) changes[name] = null;
  for (const [name, value] of Object.entries(after)) if (JSON.stringify(before[name]) !== JSON.stringify(value)) changes[name] = value;
  return changes;
}

// ---- The made-up home ----

const LAUNCHER = '/opt/made-up/bin/asb';
const write = (file, text, mode = 0o644) => { fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, text); fs.chmodSync(file, mode); };
const edit = (file, change) => { const value = JSON.parse(fs.readFileSync(file, 'utf8')); change(value); fs.writeFileSync(file, JSON.stringify(value)); };
const BAD_SETTINGS = ['{', '[]', 'null', '{"hooks":[]}', '{"hooks":{"PermissionRequest":5}}', ''];
const OTHER = { matcher: 'x', hooks: [{ type: 'command', command: 'made-up', timeout: 1 }] };

// `install` is the hook command of 1.26.0 with one of two launchers; the changes after it make each other state.
async function hookFile(file, install, entry, mutations) {
  const kind = random();
  if (kind < 0.25) return;
  if (kind < 0.35) { write(file, pick(BAD_SETTINGS)); return; }
  if (kind < 0.55) { write(file, JSON.stringify(entry), pick([0o600, 0o644])); if (kind < 0.45) return; }
  await install();
  if (!fs.existsSync(file)) return;
  if (chance(0.5)) fs.rmSync(`${file}.asb-backup`, { force: true });
  if (chance(0.4)) edit(file, pick(mutations));
  if (chance(0.05)) { fs.renameSync(file, `${file}.real`); fs.symlinkSync(`${path.basename(file)}.real`, file); }
  if (chance(0.04)) { fs.rmSync(file); fs.symlinkSync('nowhere', file); }
}

async function makeHome(folder, env, platform) {
  const home = env.HOME;
  const config = path.join(env.XDG_CONFIG_HOME, 'asb');
  fs.mkdirSync(config, { recursive: true });
  fs.mkdirSync(path.join(folder, 'bin'));
  const quiet = { log: () => {}, error: () => {} };
  const installEnv = { ...env, ASB_INSTALLED_LAUNCHER: platform === 'win32' ? 'C:\\npm\\asb.cmd' : pick([LAUNCHER, LAUNCHER, '/other/asb', path.join(BASE, 'scripts/asb.mjs')]) };
  const installer = (command) => () => command(['install'], { env: installEnv, platform, ...quiet });
  const last = (value) => value.hooks.PermissionRequest.at(-1);
  if (chance(0.7)) {
    fs.mkdirSync(env.CLAUDE_CONFIG_DIR);
    await hookFile(path.join(env.CLAUDE_CONFIG_DIR, 'settings.json'), installer(claudeHook), { model: 'x', hooks: { PermissionRequest: [OTHER] } },
      [(value) => { last(value).matcher = 'AskUserQuestion'; }, (value) => { last(value).matcher = 'AskUserQuestion'; }, (value) => { last(value).hooks[0].timeout = 5; }, (value) => { value.hooks.PermissionRequest.push(last(value)); }]);
  } else if (chance(0.1)) write(env.CLAUDE_CONFIG_DIR, 'a file');
  if (chance(0.6)) {
    fs.mkdirSync(path.join(home, '.codex'));
    await hookFile(path.join(home, '.codex/hooks.json'), installer(codexHook), { hooks: { PermissionRequest: [OTHER], Stop: [] } },
      [(value) => { last(value).matcher = '*'; }, (value) => { last(value).hooks.push(OTHER.hooks[0]); }]);
  }
  if (chance(0.6)) {
    const gemini = path.join(home, '.gemini');
    if (chance(0.7)) fs.mkdirSync(path.join(gemini, 'antigravity-cli'), { recursive: true }); else fs.mkdirSync(gemini);
    const install = installer(agyHookSetup);
    await hookFile(path.join(gemini, 'config/hooks.json'), install, { other: { Stop: [] } },
      [(value) => { delete value.asb; }, (value) => { value.asb = {}; }, (value) => { value.asb.Stop = []; }]);
    const settings = path.join(gemini, 'antigravity-cli/settings.json');
    if (fs.existsSync(path.dirname(settings)) && chance(0.4)) write(settings, pick(['{"title":{"type":"command"}}', '{"theme":"x"}', '{', '[]']));
  } else if (chance(0.1)) write(path.join(home, '.gemini'), 'a file');
  if (chance(0.45)) {
    fs.mkdirSync(path.join(home, '.minimax'));
    await hookFile(path.join(home, '.minimax/hooks.json'), installer(mcodeHookSetup), { hooks: { Stop: [OTHER] } },
      [(value) => { delete value.enabled; }, (value) => { delete value.enabled; }, (value) => { value.enabled = false; }, (value) => { value.enabled = 'false'; }, (value) => { value.hooks.Stop = []; }]);
  }
  const save = (name, value) => write(path.join(config, `${name}.json`), typeof value === 'string' ? value : JSON.stringify(value));
  if (chance(0.55)) {
    const kind = random();
    const off = some(['agy-sessions', 'pi-sessions', 'new-feature-2', 'panel', 'agy-sessions'], 0.4);
    if (kind < 0.65) save('features', { version: 1, off, ...(chance(0.2) && { other: 1 }) });
    else if (kind < 0.9) save('features', pick(['{', 'null', '[]', '{"version":2,"off":[]}', '{"version":"1","off":[]}', '{"version":1}', '{"version":1,"off":{}}', '{"version":1,"off":[true]}',
      ...['A', '-a', 'a-', 'a--b', '', 'a_b', 'pi-sessions\n', 'é', '٣'].map((id) => JSON.stringify({ version: 1, off: ['agy-sessions', id] })), '\ufeff{"version":1,"off":[]}', '{"version":1.0,"off":["a"]}']));
    else if (kind < 0.95) fs.mkdirSync(path.join(config, 'features.json'));
    else { save('real', { version: 1, off: [] }); fs.symlinkSync(pick(['real.json', 'nowhere']), path.join(config, 'features.json')); }
  }
  if (chance(0.6)) save('phone', pick([{ enabled: true, bindAddresses: ['192.168.1.1'] }, { enabled: true, bindAddresses: ['192.168.1.1', '10.0.0.1'] }, { enabled: true, bindAddresses: [] }, { enabled: 1, bindAddresses: ['10.0.0.1'] },
    { enabled: false, bindAddresses: ['10.0.0.1'] }, { enabled: true, bindAddresses: ['10.0.0.1', 'fe80::1'] }, { enabled: true, bindAddresses: ['010.0.0.1'] }, { enabled: true, bindAddresses: ['10.0.0.256'] }, { enabled: true, bindAddresses: '10.0.0.1' },
    { enabled: true, bindAddresses: ['10.0.0.1 '] }, { enabled: true, bindAddresses: [['10.0.0.1']] }, { enabled: true, bindAddresses: [null] }, { enabled: true, bindAddresses: ['1.2.3'] }, { enabled: true },
    // JavaScript cannot make a text of these entries. It does not come to the entry when phone access is off or an entry before it is no address.
    ...[[{ toString: 1 }], ['10.0.0.1', { toString: '' }], ['10.0.0.1', { toString: null, valueOf: null }], [[{ toString: 1 }]], ['x', { toString: 1 }], [{ valueOf: 1 }]].map((bindAddresses) => ({ enabled: true, bindAddresses })),
    { enabled: false, bindAddresses: [{ toString: 1 }] }, 'null', '[]', '{', '5']));
  if (chance(0.6)) {
    const self = { machineId: 'a'.repeat(16), name: 'desk' };
    const member = (letter, more) => ({ machineId: letter.repeat(16), name: `desk-${letter}`, certFingerprint: letter.repeat(64), port: 4630, addresses: [{ kind: 'lan', address: `192.168.1.${letter.charCodeAt(0)}` }], addedBy: self.machineId, addedAtMs: 1, ...more });
    const group = { schema: 1, groupId: 'b'.repeat(16), self, phones: [], removed: [], removedPhones: [], members: [member('a', self), ...up(2).map((_, index) => member('cd'[index]))] };
    save('group', pick([group, group, group, { ...group, members: [] }, { ...group, schema: 2 }, { schema: 1 }, 'null', '0', '""', '[]', '{', { ...group, removed: [{ machineId: 'c'.repeat(16), removedBy: self.machineId, removedAtMs: 5 }] }]));
  }
  if (chance(0.6)) save('connector', pick([{ schema: 2, connectors: { a: {}, b: {} } }, { schema: 2, connectors: { a: 0 } }, { schema: 2, connectors: {} }, { schema: 2, connectors: [1, 2] }, { schema: 2, connectors: null, deviceId: 'a' }, { schema: 2 }, { schema: 1, deviceId: 'a' },
    { schema: 1, deviceId: '' }, { schema: 1, deviceId: [] }, { schema: '2', connectors: { a: {} } }, { schema: 1 }, 'null', '[]', '{', '"x"']));
  const extensions = path.join(env.XDG_DATA_HOME, 'gnome-shell/extensions');
  const link = random();
  if (link < 0.1) fs.mkdirSync(path.join(extensions, PANEL_UUID), { recursive: true });
  else if (link < 0.2) { fs.mkdirSync(extensions, { recursive: true }); fs.symlinkSync('nowhere', path.join(extensions, PANEL_UUID)); }
  else if (link < 0.27) write(path.join(env.XDG_DATA_HOME, 'gnome-shell'), 'a file');
  for (const name of some(['sudo', 'doas'], 0.4)) write(path.join(folder, 'bin', name), '#!/bin/sh\nexit 99\n', 0o755);
}

// ---- ASB Bridge and the replies of the engine ----

const SKILLS = ['ok', 'modified', 'missing', 'missing', 'foreign'];
function bridgeState() {
  if (chance(0.06)) return 'made-up status failure';
  const warning = (part) => chance(part) ? { warning: 'made-up warning' } : {};
  return {
    codex: chance(0.4) ? [] : up(3).map((_, index) => ({ home: `/fake/codex-${index}`, plugin: { installed: chance(0.4) }, ...warning(0.2), ...(chance(0.3) && { bunOnAppServerPath: chance(0.5) }) })),
    claude: chance(0.5) ? { detected: true, home: '/fake/claude', skill: pick(SKILLS) } : { detected: false },
    opencode: chance(0.5) ? { detected: true, config: '/fake/opencode', plugin: pick(SKILLS), ...warning(0.3) } : { detected: false },
    agy: { registered: chance(0.5) },
    pi: { detected: chance(0.7), extension: pick(['missing', 'missing', 'current', 'old', 'modified']), directory: '/fake/pi/asb-bridge' },
  };
}
const TARGETS = ['/fake/codex-0', '/fake/codex-1', 'claude', 'opencode', 'agy', 'pi', 'apps', 'agyRemoval', 'piRemoval'];
const results = () => ({ ...Object.fromEntries(some(TARGETS, 0.12).map((target) => [target, `${target} failed`])), skipped: Object.fromEntries(some(['/fake/codex-0', '/fake/codex-2'], 0.2).map((home) => [home, 'skipped target'])),
  ...(chance(0.15) && { piUnchanged: true }) });

const ADDRESSES = [{ address: '192.168.1.10', interface: 'wlan0', kind: 'lan' }, { address: '10.147.0.1', interface: 'ztabc', kind: 'zerotier' }, { address: '100.64.0.7', interface: 'tailscale0', kind: 'tailscale' }, { address: '10.8.0.2', interface: 'wg0', kind: 'vpn' }];
function phoneReplies() {
  const addresses = chance(0.07) ? [] : some(ADDRESSES, 0.7);
  const phone = { enabled: chance(0.4), bindAddresses: some([...ADDRESSES.map((item) => item.address), '10.9.9.9'], 0.35), port: pick([4630, 4630, 5000]), error: '', addresses, listening: [] };
  const saved = { ...phone, enabled: true, error: pick(['', '', 'A port is busy.']), listening: addresses.slice(0, 2).map(({ kind, address }) => ({ kind, address })) };
  return { 'GET /api/service': [200, { service: true, pid: 0 }], 'GET /api/phone': chance(0.05) ? [500, { error: 'made-up engine error' }] : [200, phone],
    'POST /api/phone/settings': chance(0.08) ? [400, { error: 'Choose a private address.' }] : [200, saved] };
}

// ---- The command lines ----

const IDS = features.map(({ id }) => id);
const anyIds = () => Array.from({ length: 1 + Math.floor(random() * 4) }, () => pick(IDS));
function featureArgs() {
  const kind = random();
  const json = chance(0.6) ? ['--json'] : [];
  if (kind < 0.25) return [...pick([[], ['list']]), ...json];
  if (kind < 0.32) return pick([['add'], ['remove', '--json'], ['add', 'bad'], ['--json', '--json'], ['list', 'panel'], ['ADD', 'panel'], ['add', 'panel', 'x'], ['--json', 'list']]);
  return [pick(['add', 'add', 'remove']), ...anyIds(), ...json];
}
const addressArgs = () => some(['192.168.1.10', '10.147.0.1', '192.168.1.10', '10.9.9.9'], 0.3).flatMap((address) => ['--address', address]);
function setupArgs() {
  const kind = random();
  if (kind < 0.2) return [];
  if (kind < 0.3) return ['--only', 'board', ...pick([[], ['--yes']]), ...addressArgs()];
  if (kind < 0.42) return ['--only', 'bridge', ...pick([[], ['--yes']])];
  if (kind < 0.48) return pick([['--add', 'x'], ['--yes', '--yes'], ['--only', 'bridge', '--address', 'x'], ['--address', '--yes'], ['--add', 'panel,'], ['--only', 'board', '--add', 'panel']]);
  return [...pick([[], ['--yes']]), ...up(2).flatMap(() => ['--add', anyIds().join(',')]), ...addressArgs()];
}
const INPUTS = ['', '\n', '1\n', '2\n1\n', '2\n\n', '4 5\n', '9', '1,3\n', '2\n1 2\n', ' 6 \n', '3\r\n', '0', 'x', '2 2', '6, 3 ,1\n', ',2', '2\n3 1', '2\n0x1\n', '2\n1.0 2e0\n', '2\n,1\n', '1\u00a02\n', '08\n', '2\n9\n', '2\n1 1\n', '6\u30001\n', '3\n\n', '1\u00852\n'];

const PROGRAMS = { 'firewall-cmd --state': ['running\n', 'running\n', 'not running\n'], 'firewall-cmd --get-zone-of-interface=wlan0': ['home\n', '\n'], 'firewall-cmd --get-zone-of-interface=ztabc': ['public\n', 'a b\n'] };

let current;
const server = http.createServer(async (request, response) => {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  const route = `${request.method} ${request.url}`;
  const body = Buffer.concat(chunks).toString();
  current.requests.push([route, request.headers['x-asb-source-token'] ?? null, body ? JSON.parse(body) : null]);
  const [status, value] = current.replies[route] || [404, { error: 'Route is not available in ASB.' }];
  response.writeHead(status, { 'content-type': 'application/json', connection: 'close' });
  response.end(JSON.stringify(route === 'GET /api/service' ? { ...value, pid: process.pid } : value));
});
await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
const runtime = { schema: 1, pid: process.pid, port: server.address().port, sourceToken: 'c'.repeat(64) };

async function play(index) {
  const folder = path.join(root, `case-${index}`);
  fs.mkdirSync(folder);
  const env = envOf(folder);
  guard(env, root);
  const kind = pick(['features', 'features', 'features', 'setup', 'setup', 'update']);
  const platform = chance(0.12) ? 'win32' : 'linux';
  fs.mkdirSync(path.join(folder, 'h'));
  await makeHome(folder, env, platform);
  if (platform === 'win32') { if (chance(0.8)) env.ASB_INSTALLED_LAUNCHER = pick(['C:\\npm\\asb.cmd', 'C:\\npm\\asb.cmd', 'C:\\a%b\\asb.cmd', 'asb.cmd']); }
  else if (chance(0.6)) env.ASB_INSTALLED_LAUNCHER = pick([LAUNCHER, LAUNCHER, LAUNCHER, '', 'relative/asb', "/it's/asb", '/with space/asb']);
  const item = { kind, isWindows: platform === 'win32', uid: platform === 'win32' ? null : chance(0.05) ? 0 : 1000, env: { ...env }, args: kind === 'features' ? featureArgs() : kind === 'setup' ? setupArgs() : [], input: pick(INPUTS), files: tree(folder),
    bridge: bridgeState(), results: results(), gnomeShellMajor: pick([0, 44, 45, 48, 48, 48]), extensions: chance(0.15) ? null : some(['other', PANEL_UUID, "it's"]), hasPanelFailure: chance(0.15),
    programs: Object.fromEntries(some(Object.keys(PROGRAMS), 0.6).map((line) => [line, pick(PROGRAMS[line])])), ufw: pick(['', 'ENABLED=yes\n', 'ENABLED=no\n']), replies: phoneReplies(), isRunning: chance(0.88),
    installCode: chance(0.06) ? 1 : 0, engineStatus: chance(0.06) ? 'missing' : 'ok' };
  for (const [name, value] of Object.entries(item.env)) item.env[name] = adapted(value, folder);
  current = { requests: [], replies: item.replies };
  if (item.isRunning) {
    fs.mkdirSync(path.join(env.XDG_RUNTIME_DIR, 'asb'), { recursive: true, mode: 0o700 });
    fs.chmodSync(path.join(env.XDG_RUNTIME_DIR, 'asb'), 0o700);
    fs.writeFileSync(path.join(env.XDG_RUNTIME_DIR, 'asb/service.json'), JSON.stringify(runtime), { mode: 0o600 });
  }
  const steps = [];
  const commands = index < 300 ? [["features", ["list", "--json"]], ["features", ["add", ...anyIds(), "--json"]], ["features", ["remove", ...anyIds()]], ["setup", ["--yes"]]] : [[kind, item.args]];
  let extensions = item.extensions;
  for (const [command, args] of commands) {
    current.requests = [];
    const before = tree(folder);
    const calls = { bridge: [], panel: [], programs: [], steps: [], statuses: 0 };
    const fail = (target) => { if (item.results[target]) throw new Error(item.results[target]); };
    const setPanel = (name, on) => async () => {
      calls.panel.push(name);
      if (item.hasPanelFailure) return false;
      extensions = extensions && [...extensions.filter((id) => id !== PANEL_UUID), ...(on ? [PANEL_UUID] : [])];
      return true;
    };
    const skipped = (home, done) => item.results.skipped[home] ? { home, skipped: true, warning: item.results.skipped[home] } : { home, ...done };
    const out = [], err = [], prompts = [];
    const options = { env, platform, uid: item.uid ?? undefined, node: 'C:\\Program Files\\ASB\\bin\\asb.exe', featuresFile: path.join(env.XDG_CONFIG_HOME, 'asb/features.json'),
      print: (line) => out.push(line), printError: (line) => err.push(line), read: async (file) => file === '/etc/ufw/ufw.conf' ? item.ufw : '', find: async () => item.isRunning ? runtime : null,
      gnomeShellMajor: async () => item.gnomeShellMajor, enablePanel: setPanel('enable', true), disablePanel: setPanel('disable', false),
      execFile: async (file, args) => {
        if (file === 'gsettings') { if (!extensions) throw new Error('no list'); return { stdout: `[${extensions.map((id) => JSON.stringify(id)).join(', ')}]\n` }; }
        const line = [file, ...args].join(' ');
        calls.programs.push(line);
        if (!(line in item.programs)) throw Object.assign(new Error(`spawn ${file} ENOENT`), { code: 'ENOENT' });
        return { stdout: item.programs[line] };
      },
      agyStatus: async () => item.bridge.agy ?? { registered: false }, piStatus: async () => item.bridge.pi ?? { detected: false },
      bridgeStatus: async () => { calls.statuses += 1; if (typeof item.bridge === 'string') throw new Error(item.bridge); return item.bridge; },
      bridgeInstall: async ({ codexHomes, claudeHome, opencode, opencodeConfig, agy, pi }) => {
        if (codexHomes) { const [home] = codexHomes; calls.bridge.push(`install codex ${home}`); fail(home); return { codex: [skipped(home, { installed: true })] }; }
        if (claudeHome) { calls.bridge.push(`install claude ${claudeHome}`); fail('claude'); return {}; }
        if (opencode) { calls.bridge.push(`install opencode ${opencodeConfig}`); fail('opencode'); return { opencode: { version: '1.2.3' } }; }
        if (agy) { calls.bridge.push('install agy'); fail('agy'); return {}; }
        calls.bridge.push('install pi'); fail('pi');
        return { pi: { directory: item.bridge.pi.directory, changed: item.bridge.pi.extension !== 'current' && !item.results.piUnchanged } };
      },
      bridgeUninstall: async ({ codexHomes, claudeHome, opencode, opencodeConfig, agy, pi }) => {
        if (agy) { calls.bridge.push('uninstall agy'); fail('agyRemoval'); return {}; }
        if (pi) { calls.bridge.push('uninstall pi'); fail('piRemoval'); return {}; }
        calls.bridge.push(`uninstall ${JSON.stringify([codexHomes, claudeHome, opencode, opencodeConfig])}`); fail('apps');
        return { codex: codexHomes.map((home) => skipped(home, { removed: true })), opencode: opencode ? {} : null };
      } };
    if (item.uid === null) delete options.uid;
    let code = 0;
    // `featureContext` asks the process for the user ID when it has no value; Windows has none.
    const contextOptions = item.uid === null ? { ...options, uid: undefined } : options;
    if (command === 'features') code = await featuresMain(args, contextOptions);
    else if (command === 'update') await addDefaultFeatures(featureContext(contextOptions), [], { update: true });
    else {
      code = await setupMain(args, { ...contextOptions, input: Readable.from([item.input]), output: { write: (text) => prompts.push(text) }, waitMs: 0,
        doctor: async () => { calls.steps.push('doctor'); return { system: { name: 'Test Linux', family: 'debian', mode: 'normal' }, checks: [{ id: 'node', group: 'Engine', status: item.engineStatus, detail: 'Node.js 24.0.0 (/usr/bin/node), built-in SQLite' }], advice: [] }; },
        installService: async () => { calls.steps.push('service'); return item.installCode; }, installEngine: async () => { calls.steps.push('engine'); return item.installCode; } });
    }
    const text = (line) => adapted(line, folder);
    const changes = changesOf(before, tree(folder));
    steps.push({ kind: command, args, expected: { code, out: out.map(text), err: err.map(text), prompts, calls, requests: current.requests, changes } });
  }
  fs.rmSync(folder, { recursive: true });
  delete item.kind; delete item.args;
  return { ...item, steps };
}

// ---- The real programs ----

const APPS = ['codex', 'claude', 'opencode', 'agy', 'pi'];
const PROGRAM_ARGS = [['features', 'list', '--json'], ['features'], ['features', 'remove', 'phone-answers', 'agy-sessions', '--json'], ['features', 'add', 'phone-answers'], ['features', 'add', 'group', 'connector', 'panel'], ['features', 'remove', 'pi-sessions'],
  ['features', 'add', 'phone'], ['features', 'x'], ['setup', '--only', 'bridge', '--address', 'x'], ['setup', '--x']];
async function playProgram(index) {
  const folder = path.join(root, `program-${index}`);
  const env = envOf(folder);
  guard(env, root);
  fs.mkdirSync(path.join(folder, 'h'), { recursive: true });
  await makeHome(folder, env, 'linux');
  if (chance(0.5)) env.ASB_INSTALLED_LAUNCHER = LAUNCHER;
  for (const name of some(APPS, 0.5)) write(path.join(folder, 'bin', name), `#!/bin/sh\necho "$0 $*" >> "$HOME/calls"\nexit ${pick([0, 1])}\n`, 0o755);
  if (chance(0.3)) fs.mkdirSync(path.join(env.XDG_CONFIG_HOME, 'opencode'));
  const item = { args: pick(PROGRAM_ARGS), env: Object.fromEntries(Object.entries(env).map(([name, value]) => [name, adapted(value, folder)])), files: tree(folder) };
  const { status, stdout, stderr } = spawnSync(process.execPath, [path.join(BASE, 'scripts/asb.mjs'), ...item.args], { env, cwd: folder, encoding: 'utf8', input: '' });
  const files = tree(folder);
  fs.rmSync(folder, { recursive: true });
  return { ...item, expected: { code: status, out: adapted(stdout, folder), err: adapted(stderr, folder), changes: changesOf(item.files, files) } };
}

const cases = [], programs = [];
for (let index = 0; index < Number(process.env.COUNT); index += 1) cases.push(await play(index));
for (let index = 0; index < Number(process.env.COUNT) / 8; index += 1) programs.push(await playProgram(index));
await new Promise((resolve) => server.close(resolve));
process.stdout.write(`{"cases":[\n${cases.map((item) => JSON.stringify(item)).join(',\n')}\n],"programs":[\n${programs.map((item) => JSON.stringify(item)).join(',\n')}\n],"texts":${JSON.stringify(texts)}}\n`);
