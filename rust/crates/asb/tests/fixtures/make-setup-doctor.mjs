// Plays random systems and commands through `scripts/asb-doctor.mjs`, `src/linux-distros.mjs`, and `scripts/asb-group.mjs` of 1.26.0 (Node.js 24).
//
//   ASB_BASELINE=<baseline> [SEED=n] [COUNT=n] TZ=UTC node make-setup-doctor.mjs > setup-doctor.json
//
// Made-up data only: temporary folders, a server on a free port, and no real program. `adapted` has every difference of 2.0.0.
import { execFileSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import { fileURLToPath, pathToFileURL } from 'node:url';

const load = (file) => import(pathToFileURL(path.join(process.env.ASB_BASELINE, file)));
const COUNT = Number(process.env.COUNT || 400);
const LOCALES = ['C', 'en_US.UTF-8', 'de_DE.UTF-8', 'es_ES.UTF-8'];
const [part, locale] = process.argv.slice(2);

let state = (Number(process.env.SEED || 1) + LOCALES.indexOf(locale) + 1) >>> 0;
const random = () => {
  state = (state + 0x6D2B79F5) >>> 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const chance = (limit) => random() < limit;
const pick = (list) => list[Math.floor(random() * list.length)];
const some = (list, limit = 0.5) => list.filter(() => chance(limit));
const shuffled = (list) => list.map((item) => [random(), item]).sort(([a], [b]) => a - b).map(([, item]) => item);
const up = (count) => Array.from({ length: Math.floor(random() * (count + 1)) });

const root = mkdtempSync(path.join(os.tmpdir(), 'asb-setup-doctor-'));
process.on('exit', () => rmSync(root, { recursive: true, force: true }));
let folders = 0;
const newFolder = () => { const folder = path.join(root, String(folders += 1)); mkdirSync(folder); return folder; };

// ---- The Linux families ----

const VALUES = ['debian', 'ubuntu', 'linuxmint', 'fedora', 'rhel', 'almalinux', 'opensuse-leap', 'opensuse-aeon', 'opensuse-microos', 'arch', 'artix', 'steamos',
  'alpine', 'void', 'gentoo', 'solus', 'nixos', 'made-up', ''];
function osRelease() {
  const quoted = (value) => pick([value, `"${value}"`, `'${value}'`, `"${value}`, `${value} # no comment`, `"a"'b'${value}`, `\\${value}\\`]);
  const lines = [`ID=${quoted(pick(VALUES))}`, `ID_LIKE=${quoted(up(3).map(() => pick([...VALUES, 'suse', 'centos'])).join(pick([' ', '  ', '\t'])))}`,
    `NAME=${quoted('Made-up Linux')}`, `PRETTY_NAME="Made \\"up\\" \\$HOME \\\\ \\x \`id\` ${pick(['é', '😀', "it's", ''])}"`, `VERSION_ID=${quoted('44')}`, 'VERSION_ID=9.8',
    '# ID=arch', '  D = no', 'not a line', '=F', 'E=', '9A=x', 'A9_=\u00a0x\u00a0', '__proto__=x', 'constructor="x"', 'B=un\\ quoted', 'X=a\u2028b', 'Y=a\rb', '\ufeffZ=1', '\u3000W=1'];
  return shuffled(some(lines, 0.6)).join(pick(['\n', '\n', '\r\n'])) + pick(['', '\n']);
}

const NEEDS = ['openssl', 'xdg', 'gtk', 'adw', 'sound', 'xvfb', 'dbus', 'font'];
// The package names of 2.0.0 for the libraries: programs need no introspection files.
function adaptFamilies(FAMILIES) {
  for (const name of ['debian', 'opensuse']) Object.assign(FAMILIES[name].packages, { gtk: 'libgtk-4-1', adw: 'libadwaita-1-0' });
  FAMILIES.fedora.packages.gtk = ['gtk4', 'libglvnd-gles'];
}

function releases({ parseOsRelease, detectFamily, installCommand }) {
  return Array.from({ length: Math.ceil(COUNT / 2) }, () => {
    const text = osRelease();
    const ostreeBooted = chance(0.2);
    const release = parseOsRelease(text);
    const { family, mode } = detectFamily(release, { ostreeBooted });
    const needs = shuffled(some(NEEDS));
    const install = needs.length ? installCommand(family, needs, { mode, root: 'doas' }) : null;
    const { ID_LIKE: idLike = [], ...values } = release;
    // `__proto__` is an own key there, and a spread keeps it.
    return { text, ostreeBooted, values: Object.entries(values), idLike, family, mode, needs, install };
  });
}

// ---- asb doctor ----

const PYTHON = '/opt/python3';
const TRAY = '/opt/asb/bin/asb-tray';
const RUN_QUERY = 'reg query HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v ASB';
const GTK = [null, [4, 13, 9], [4, 14, 0], [4, 18, 6], [3, 99, 9], [5, 0, 0]];
const ADW = [null, [1, 4, 9], [1, 5, 0], [1, 7, 6], [0, 9, 9], [2, 0, 0]];
const HOOK_STATES = ['installed', 'installed (questions only)', 'not installed', 'other launcher', 'invalid settings', 'not found'];
const LAUNCHER = '/opt/asb-test/bin/asb';

const hooks = (home) => chance(0.05) ? null : up(3).map((_, index) => ({ dir: pick([`${home}/p${index}`, home, `${home}x`, '/other']), state: pick(HOOK_STATES) }));

function phoneReply() {
  if (chance(0.35)) return null;
  const addresses = [{ address: '192.168.1.20', interface: 'wlp2s0', kind: 'lan' }, { address: '10.147.0.1', interface: 'ztabc', kind: 'zerotier' },
    { address: '10.0.0.5', interface: pick(['wlan0;reboot', '', 'a23456789012345', 'a234567890123456', 7, null, 'br-1@x.y_z']), kind: 'lan' },
    { address: pick(['fe80::1', '10.0.0.256', '010.0.0.1', "10.0.0.7'"]), interface: 'eth0', kind: 'lan' }];
  return { enabled: pick([true, true, true, false, 1]), answer: chance(0.5), approve: chance(0.5), port: pick([4630, 4630, 1, 65535, 0, 65536, 4630.5, '4630', null]),
    bindAddresses: shuffled(some([...addresses.map((item) => item.address), '10.9.9.9'])), addresses: shuffled(some(addresses, 0.8)) };
}

function doctorCase(isWindows, agy) {
  const folder = newFolder();
  const bin = path.join(folder, 'bin');
  mkdirSync(bin);
  const home = chance(0.3) ? path.join(folder, 'home') : '/home/made-up';
  const programs = isWindows ? some(['bun.exe', 'bun.cmd'])
    : some(['openssl', 'xdg-open', 'pw-play', 'paplay', 'aplay', 'bun', 'sudo', 'doas', 'kitty', 'agy'], chance(0.5) ? 0.9 : 0.6);
  const answers = {};
  const files = {};
  const homeFiles = {};
  const env = { PATH: bin, HOME: home };
  const maybe = (line, limit, ...outputs) => { if (chance(limit)) answers[line] = pick(outputs); };
  answers[`${TRAY} --probe`] = chance(0.1) ? null : JSON.stringify({ gtk: pick(GTK), adw: pick(ADW), glib: [2, 84, 4], trayHost: isWindows ? null : pick([true, false, null]) });
  if (home.startsWith(folder) && !isWindows) {
    if (chance(0.5)) homeFiles['.bun/bin/bun'] = '#!/bin/sh\n';
    const launcher = pick([LAUNCHER, '/other/asb']);
    if (chance(0.6)) homeFiles['.gemini/config/hooks.json'] = pick(['{}', 'not json', JSON.stringify({ asb: agy.agyHookEntry(launcher), other: {} }), JSON.stringify({ asb: {} })]);
    if (chance(0.6)) homeFiles['.gemini/antigravity-cli/settings.json'] = pick(['{}', '[]', JSON.stringify({ title: agy.agyTitleEntry(launcher) }), '{"title":{"type":"command"}}']);
  }
  if (isWindows) {
    env.ASB_PYTHON = pick(['C:\\msys64\\ucrt64\\bin\\python.exe', 'C:\\tools\\msys64\\ucrt64\\bin\\python.exe', 'D:\\m\\UCRT64\\BIN\\Python.EXE', 'C:\\Python\\python.exe',
      'C:/msys64/ucrt64/bin/python.exe', '\\ucrt64\\bin\\python.exe', ...['\\python3.exe', '\\pythonw.exe', '\\python', '/python.exe'].map((file) => `D:\\m\\ucrt64\\bin${file}`)]);
    for (const pacman of some(['C:\\msys64\\usr\\bin\\pacman.exe', 'C:\\tools\\msys64\\usr\\bin\\pacman.exe', 'D:\\m\\usr\\bin\\pacman.exe'])) files[pacman] = '';
    maybe(RUN_QUERY, 0.8, '    ASB    REG_SZ    powershell.exe\n', null);
  } else {
    Object.assign(env, { XDG_CONFIG_HOME: '/config', XDG_STATE_HOME: '/state' });
    const runtime = pick([undefined, '', 'relative', '/run/user/1000', '/run/user/1000/']);
    if (runtime !== undefined) env.XDG_RUNTIME_DIR = runtime;
    if (chance(0.8)) env.ASB_INSTALLED_LAUNCHER = LAUNCHER;
    if (chance(0.95)) files['/etc/os-release'] = osRelease();
    if (chance(0.15)) files['/run/ostree-booted'] = '';
    const unit = '# Generated by ASB: asb.service\n[Unit]\n';
    if (chance(0.6)) files['/config/systemd/user/asb.service'] = pick([unit, `${unit}PartOf=graphical-session.target\n`, '[Unit]\nPartOf=graphical-session.target\n', unit.replaceAll('\n', '\r\n')]);
    if (chance(0.4)) files['/config/autostart/asb-engine.desktop'] = pick(['[Desktop Entry]\n# Generated by ASB: engine autostart\n', '[Desktop Entry]\n', ' # Generated by ASB: engine autostart']);
    if (chance(0.4)) files['/var/lib/systemd/linger/test-user'] = '';
    if (chance(0.5)) files['/etc/ufw/ufw.conf'] = pick(['ENABLED=yes\n', '# x\n  ENABLED=yes \r\n', 'ENABLED=no\n', '#ENABLED=yes\n']);
    if (chance(0.7)) files[`${home}/.config/kitty/kitty.conf`] = shuffled(some(['allow_remote_control socket-only', 'allow_remote_control no', '\tallow_remote_control  yes x', 'listen_on unix:@x',
      'listen_on tcp:1', 'listen_on', '# listen_on unix:@y'], 0.4)).join('\n');
    maybe(`${bin}/openssl version`, 0.9, 'OpenSSL 3.5.1 1 Jul 2025\n', 'LibreSSL\n', '', '  OpenSSL\u00a0 3.0 x', null);
    for (const app of ['codex', 'claude']) maybe(`xdg-mime query default x-scheme-handler/${app}`, 0.9, `${app}.desktop\n`, `${app}.desktop\n`, '', ` ${app}.desktop \nother`, '\nother', null);
    maybe('firewall-cmd --state', 0.6, 'running\n', 'running\n', 'not running\n', null);
    for (const name of ['wlp2s0', 'ztabc', 'br-1@x.y_z', 'a23456789012345']) maybe(`firewall-cmd --get-zone-of-interface=${name}`, 0.7, 'public\n', '\n', 'trusted zone\n', 'z'.repeat(64), 'z'.repeat(65), null);
  }
  for (const name of programs) { writeFileSync(path.join(bin, name), '#!/bin/sh\nexit 99\n'); chmodSync(path.join(bin, name), 0o755); }
  for (const [name, text] of Object.entries(homeFiles)) {
    const file = path.join(home, name);
    mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, text);
    chmodSync(file, 0o755);
  }
  return { folder, isWindows, programs, answers, files, homeFiles, env, phone: phoneReply(), hasPhonePart: chance(0.85), startsBun: chance(0.7),
    claude: hooks(home), codex: hooks(home), pi: chance(0.3) ? { id: 'pi', status: pick(['ok', 'info']), detail: 'Pi: made-up' } : null };
}

// The texts of 2.0.0 for the ones of 1.26.0. The floors come from the changed `BOARD_FLOORS`.
const TEXTS = [['GTK 4.12 or later', 'GTK 4.14 or later'], ['Libadwaita 1.4 or later', 'Libadwaita 1.5 or later'], ['GTK 4.12 and Libadwaita 1.4', 'GTK 4.14 and Libadwaita 1.5'],
  ['is older than 4.12.', 'is older than 4.14.'], ['is older than 1.4.', 'is older than 1.5.'], ['(needs PyGObject and a session bus)', '(needs a session bus)'],
  ['Build gui-libs/gtk and gui-libs/libadwaita with USE=introspection, dev-python/pygobject with USE=cairo, and media-video/pipewire', 'Build media-video/pipewire'],
  ['mingw-w64-ucrt-x86_64-python-gobject ', '']];
const newText = (text) => TEXTS.reduce((value, [old, next]) => value.replaceAll(old, next), text);

function adapted(data, { isWindows, startsBun }) {
  const gone = ['node', 'sqlite3', 'python', 'gi', ...startsBun ? [] : ['bun']];
  data.checks = data.checks.filter(({ id }) => !gone.includes(id)).map((check) => ({ ...check, detail: newText(check.detail) }));
  data.board.reason = newText(data.board.reason);
  data.advice = data.advice.map(newText);
  if (!isWindows) return data;
  // The board makes no QR code on Windows, and the system has the made-up name of the test.
  Object.assign(data.checks.find(({ id }) => id === 'qrcode'), { status: 'info', detail: 'QR code: not available' });
  Object.assign(data.system, { name: 'Windows 11 Pro', versionId: '10.0.26200' });
  if (data.commands.required) data.commands.required = data.commands.required.filter((word) => word !== 'mingw-w64-ucrt-x86_64-python-gobject');
  return data;
}

async function playDoctor(doctor, system) {
  const { folder, isWindows, answers, files, env, phone, startsBun, pi } = system;
  // `homeForm` asks the system for the home folder.
  process.env.HOME = env.HOME;
  const calls = [];
  const hooksOf = (list) => async () => { if (!list) throw new Error('made-up'); return list; };
  const data = await doctor.collect({
    env: isWindows ? env : { ...env, ASB_PYTHON: PYTHON }, platform: isWindows ? 'win32' : 'linux', firewall: system.hasPhonePart,
    node: { path: '/usr/bin/node', version: '24.11.1', sqlite: true }, userInfo: () => ({ username: 'test-user' }),
    read: async (file) => files[file] ?? '', exists: async (file) => Object.hasOwn(files, file), find: async () => phone && { pid: 1, port: 1 }, api: async () => phone,
    claudeHook: hooksOf(system.claude), codexHook: hooksOf(system.codex), pi: (add) => pi && add(pi.id, 'Options', pi.status, pi.detail),
    execFile: async (file, args) => {
      const isProbe = args[0] === '-c';
      const line = isProbe ? `${TRAY} --probe` : [file, ...args].join(' ');
      calls.push(line);
      // A tray program that does not run finds no library, and Python always has its modules.
      if (isProbe) return { stdout: JSON.stringify({ python: '3.13.5', gi: '3.50.0', gtk: null, adw: null, glib: null, cairo: true, qrcode: true, trayHost: null, ...JSON.parse(answers[line] ?? '{}') }) };
      if (typeof answers[line] === 'string') return { stdout: answers[line] };
      throw Object.assign(new Error('made-up'), { code: line in answers ? 1 : 'ENOENT', stdout: 'running\n' });
    },
  });
  const { schema, system: own, checks, board, commands, advice } = adapted(data, system);
  // The checks of the JSON are the rows of the lines.
  const row = { ...system, lines: doctor.format({ system: own, checks, advice }), json: { schema, system: own, checks: checks.length, board, commands },
    code: doctor.engineReady({ checks }) ? 0 : 1, calls };
  delete row.folder;
  return JSON.parse(JSON.stringify(row).replaceAll(folder, '<T>'));
}

// ---- asb group, asb network, asb phone ----

const NAMES = ['debian', 'homeLP', 'workLP', 'Ñandú 😀', 'ΣΑΣ', 'İstanbul', 'a b', "it's", 'x'.repeat(40)];
const oneOf = (limit, value) => chance(limit) ? value : undefined;
const time = () => pick([0, undefined, Math.floor(random() * 4_102_444_800_000), Math.floor(random() * 4_102_444_800_000), 1, '2026-10-01T12:00:00.000Z', 'no date', 1_790_000_000_000.5]);
const addressList = () => some([{ kind: 'lan', address: '192.168.1.10' }, { kind: 'zerotier', address: '10.147.0.2' }]);
const hex = (length) => Array.from({ length }, () => pick([...'0123456789abcdef'])).join('');

function groupReply() {
  const machine = () => ({ machineId: hex(16), name: pick(NAMES), online: chance(0.5), lastOkAtMs: time(), addresses: addressList(), isSelf: chance(0.2),
    asbVersion: pick([undefined, '', '1.26.0', '2.0.0']), asbBuild: pick([undefined, '', hex(40), 'abc']),
    update: pick([undefined, null, { state: 'running', error: '' }, { state: 'failed', error: 'The update did not finish.' }, { state: '', error: '' }]) });
  return { groupId: chance(0.8) ? hex(16) : '', self: { machineId: hex(16), name: pick(NAMES) }, networkEnabled: chance(0.5), boardSync: pick([true, false, undefined]),
    autoUpdate: pick([true, false, undefined]), members: up(3).map(machine), phones: up(2).map(() => ({ deviceId: hex(12), name: pick(NAMES) })),
    relay: oneOf(0.6, { state: pick(['running', 'stopped', 'not-running', 'no-bun']), bunFolders: pick([[], ['/home/a/.bun/bin'], ['/b/bin', '/home/a/.bun/bin']]) }) };
}

const phoneState = () => ({ enabled: chance(0.6), bindAddresses: some(['192.168.1.10', '10.9.9.9', '10.147.0.1']), port: pick([4630, 5000]), error: pick(['', undefined, 'Port 4630 is in use.']),
  addresses: some([{ address: '192.168.1.10', interface: 'wlan0', kind: 'lan' }, { address: '10.147.0.1', interface: 'ztabc', kind: 'zerotier' }], 0.8), listening: addressList(),
  devices: up(3).map(() => ({ id: hex(12), name: pick([...NAMES, 'Pixel', 'pixel']), createdAtMs: time(), lastSeenAtMs: time() })) });

function commandCase({ buildJoinLink }) {
  const group = groupReply();
  const phone = phoneState();
  const name = pick(chance(0.9) ? NAMES.slice(0, 3) : NAMES);
  let link = buildJoinLink({ groupId: hex(16), addresses: [{ kind: 'lan', address: '192.168.1.10' }, ...addressList().slice(1)], port: 4630, fingerprint: hex(64), code: 'A'.repeat(27), name });
  if (chance(0.15)) link = pick([link.slice(0, -40), link.replace('v=1', 'v=2'), `${link}&x=1`, 'made-up', link.replace('asb:', 'http:')]);
  const nameOf = (list) => { const known = pick(list)?.name; return known && chance(0.8) ? pick([known, known.toUpperCase(), known.toLowerCase()]) : pick([...NAMES, '', '--x']); };
  const id = pick(phone.devices)?.id ?? 'cccccccccccc';
  let args = pick([['group', 'status'], ['group', 'status'], ['group', 'status', '--json'], ['group', 'invite'], ['group', 'leave'], ['group', 'remove', nameOf(group.members)],
    ['group', 'update'], ['group', 'update', nameOf(group.members)], ['group', 'sync', pick(['on', 'off', 'yes'])], ['group', 'auto-update', pick(['on', 'off'])],
    ...Array.from({ length: 4 }, () => ['group', 'join', ...some([link], 0.7), ...shuffled([...some(['--yes', '--name x'], 0.4), ...some(['--name'], 0.05)]).flatMap((word) => word.split(' '))]),
    ['network', 'status'], ['network', 'status', '--json'], ['network', 'disable'], ['network', 'enable', ...up(2).map(() => pick(['192.168.1.10', '10.147.0.1', '10.9.9.9']))],
    ['phone', 'status'], ['phone', 'status'], ['phone', 'status', '--json'], ['phone', 'pair'], ['phone', 'remove', nameOf(phone.devices)], ['phone', 'remove', '--id', pick([id, 'dddddddddddd'])]]);
  if (chance(0.06)) args = pick([args.slice(0, -1), [...args, 'x'], [...args, '--json'], [pick(['agent', 'group', 'phone', 'network']), ...args.slice(1)], [...args, '']]);
  // The first word chooses this command in the program.
  if (!['group', 'network', 'phone'].includes(args[0])) args[0] = 'group';
  const input = [pick([link, link, `  ${link}\t`, '']), pick(['y', 'Y', 'yes', ' YES ', 'n', '', 'yess']), 'y'].slice(args.includes(link) ? 1 : 0).join(pick(['\n', '\r\n', '\r'])) + pick(['', '\n']);
  const own = { 'GET /api/group': group, 'GET /api/phone': phone, 'POST /api/group/invite': { link, fingerprint: hex(64), expiresAtMs: time() },
    'POST /api/group/join': { joined: true }, 'POST /api/group/remove': group, 'POST /api/group/leave': { left: true }, 'POST /api/group/settings': groupReply(), 'POST /api/group/update': group,
    'POST /api/phone/settings': phoneState(), 'POST /api/phone/pairing': { uri: 'asb://pair?v=2&c=synthetic', expiresAtMs: time() },
    ...Object.fromEntries(phone.devices.map((device) => [`POST /api/phone/devices/${device.id}/revoke`, phone])) };
  const failed = () => [pick([400, 404, 409, 500, 503, 201]), pick([{ error: 'This does not work now.' }, { error: 'Another machine has this name.', suggestion: pick(['laptop-2', '', 5]) }, { error: 5 }, {}, []])];
  const replies = Object.fromEntries(Object.entries(own).map(([route, value]) => [route, chance(0.08) ? failed() : [200, value]]));
  return { args, input, isRunning: chance(0.96), replies };
}

async function commands() {
  const group = await load('scripts/asb-group.mjs');
  const machines = await load('src/machine-group.mjs');
  let current;
  let requests = [];
  const token = 'c'.repeat(64);
  const server = http.createServer(async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    const route = `${request.method} ${request.url}`;
    const body = Buffer.concat(chunks).toString();
    requests.push([route, request.headers['x-asb-source-token'], body ? JSON.parse(body) : null]);
    const [status, value] = current.replies[route] ?? [404, { error: 'Route is not available in ASB.' }];
    response.writeHead(status, { 'content-type': 'application/json' });
    response.end(JSON.stringify(value));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const rows = [];
  for (let index = 0; index < COUNT / LOCALES.length; index += 1) {
    const home = newFolder();
    const env = { HOME: home, XDG_CONFIG_HOME: `${home}/config`, XDG_STATE_HOME: `${home}/state`, XDG_RUNTIME_DIR: `${home}/runtime`, PATH: '/usr/bin:/bin' };
    current = commandCase(machines);
    requests = [];
    if (current.isRunning) {
      mkdirSync(`${home}/runtime/asb`, { recursive: true, mode: 0o700 });
      writeFileSync(`${home}/runtime/asb/service.json`, JSON.stringify({ schema: 1, pid: process.pid, port: server.address().port, sourceToken: token }), { mode: 0o600 });
    }
    let [out, err] = ['', ''];
    const code = await group.main(current.args, { env, input: Readable.from([current.input]), output: { write: (text) => { out += text; } }, printError: (line) => { err += `${line}\n`; } });
    // Only the replies that the command asked for.
    const replies = Object.fromEntries(requests.map(([route]) => [route, current.replies[route]]).filter(([, reply]) => reply));
    rows.push({ locale, ...current, replies, code, out, err, requests });
  }
  server.close();
  return rows;
}

async function doctorCases() {
  const doctor = await load('scripts/asb-doctor.mjs');
  const distros = await load('src/linux-distros.mjs');
  const agy = await load('src/agy-hook.mjs');
  Object.assign((await load('src/linux-system.mjs')).BOARD_FLOORS, { gtk: [4, 14], adw: [1, 5] });
  adaptFamilies(distros.FAMILIES);
  const rows = [];
  for (let index = 0; index < COUNT; index += 1) rows.push(await playDoctor(doctor, doctorCase(index % 4 === 3, agy)));
  return { releases: releases(distros), doctor: rows };
}

const print = (rows) => `[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`;
if (part === 'commands') console.log(JSON.stringify(await commands()));
else {
  // The language of a process is fixed at its start.
  const played = LOCALES.flatMap((name) => JSON.parse(execFileSync(process.execPath, [fileURLToPath(import.meta.url), 'commands', name],
    { env: { ...process.env, LC_ALL: name, TZ: 'America/Lima' }, encoding: 'utf8', maxBuffer: 1 << 28 })));
  const { releases: texts, doctor } = await doctorCases();
  console.log(`{"releases":${print(texts)},\n"doctor":${print(doctor)},\n"commands":${print(played)}}`);
}
