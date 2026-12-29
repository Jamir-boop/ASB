// Generates package-install.json: 300 random stories of installs, uninstalls, and changes by the user, played with the installer of 1.26.0
// (`scripts/asb-package.mjs`) under Node.js 24, and tables of its small functions. `tests/package/oracle.rs` plays the same stories with the port.
// Usage: ASB_BASELINE=<baseline> [SEED=n] [COUNT=n] node make-package-install.mjs > package-install.json
// STORY=n prints the state of one story after each step, to compare with a failed test.
// Hard limits: temporary folders only, and the installer finds no program on its PATH.

import { createHash } from 'node:crypto';
import { chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, readlinkSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const BASELINE = process.env.ASB_BASELINE;
if (!BASELINE) throw new Error('ASB_BASELINE is required.');
const SEED = Number(process.env.SEED ?? 30501);
const COUNT = Number(process.env.COUNT ?? 300);
const SHOWN = process.env.STORY;
process.umask(0o022);

const installer = await import(pathToFileURL(path.join(BASELINE, 'scripts/asb-package.mjs')));
const ownList = readFileSync(fileURLToPath(new URL('../../../asb-core/src/package_files.rs', import.meta.url)), 'utf8');
// The files that both versions have. The state has no other file of a package.
const COMMON = ownList.slice(0, ownList.indexOf('];')).match(/^ {4}"(.+)",$/gm).map((line) => line.trim().slice(1, -2));
const OLD_ONLY = new Set(installer.RUNTIME_FILES.filter((file) => !COMMON.includes(file)));
if (COMMON.some((file) => !installer.RUNTIME_FILES.includes(file))) throw new Error('A file is not in 1.26.0.');

let rngState = SEED >>> 0;
function rand() {
  rngState = (rngState + 0x6D2B79F5) >>> 0;
  let t = Math.imul(rngState ^ (rngState >>> 15), 1 | rngState);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}
const pick = (items) => items[Math.floor(rand() * items.length)];
const chance = (p) => rand() < p;
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');

// Not `recursive` of `readdir`, which follows links: a link can lead to a file or back to itself.
function foldersBelow(folder) {
  return readdirSync(folder, { withFileTypes: true }).filter((entry) => entry.isDirectory())
    .flatMap(({ name }) => [path.join(folder, name), ...foldersBelow(path.join(folder, name))]);
}

const APP_ID = 'local.asb.AgentSwitchBoard';
const VERSIONS = ['1.24.0', '1.25.1', '2.0.0'];
const LAUNCHER = 'home/.local/bin/asb';
const ICON = `data/icons/hicolor/scalable/apps/${APP_ID}.svg`;
const DESKTOP = `data/applications/${APP_ID}.desktop`;
const RECORD = 'data/asb/install.json';
const PANEL = `data/gnome-shell/extensions/${installer.PANEL_UUID}`;
const release = (version) => `data/asb/releases/${version}`;

class Story {
  constructor() {
    this.root = mkdtempSync(path.join(os.tmpdir(), "asb-oracle-it's "));
    // The launcher and the desktop entry name the root, so their hashes in the record are different in each run.
    this.hashes = new Map();
    this.steps = [];
    mkdirSync(this.at('home'), { mode: 0o755 });
    mkdirSync(this.at('outside/icons'), { recursive: true });
    this.write('outside/file', 'Outside file.\n');
    this.write('node', '#!/bin/sh\n');
    chmodSync(this.at('node'), 0o755);
    this.source({ version: '2.0.0', changes: {} });
  }

  at(name) { return path.join(this.root, name); }

  write(name, text) {
    mkdirSync(path.dirname(this.at(name)), { recursive: true });
    writeFileSync(this.at(name), text);
    chmodSync(this.at(name), 0o644);
  }

  source({ version, changes }) {
    rmSync(this.at('source'), { recursive: true, force: true });
    for (const file of installer.RUNTIME_FILES) this.write(`source/${file}`, `${file}\n`);
    this.write('source/package.json', JSON.stringify({ version }));
    for (const [file, text] of Object.entries(changes)) {
      if (text === null) rmSync(this.at(`source/${file}`));
      else this.write(`source/${file}`, text);
    }
  }

  neutral(text) {
    let result = text.replaceAll(this.root, '{ROOT}').replaceAll(this.root.replaceAll("'", "'\\''"), '{QUOTED}');
    for (const [hash, name] of this.hashes) result = result.replaceAll(hash, name);
    return result.replace(/\.(previous|asb)-[0-9a-f-]{36}/g, '.$1').replace(/\.install-[A-Za-z0-9]{6}\b/g, '.install');
  }

  // The bytes of a file with no name of the root, as a hash.
  hash(file) {
    const bytes = readFileSync(file);
    const neutral = sha256(this.neutral(bytes.toString()));
    if (neutral !== sha256(bytes)) this.hashes.set(sha256(bytes), neutral);
    return neutral;
  }

  record() {
    const text = this.neutral(readFileSync(this.at(RECORD), 'utf8'));
    let record;
    try { record = JSON.parse(text); } catch { return text; }
    const pretty = text === `${JSON.stringify(record, null, 2)}\n`;
    for (const hashes of Object.values(record?.releases ?? {})) for (const file of OLD_ONLY) if (hashes) delete hashes[file];
    return `${pretty} ${JSON.stringify(record)}`;
  }

  // One line for each file, link, and folder. A release has one line.
  state() {
    const lines = [];
    const add = (name, into) => {
      const info = lstatSync(this.at(name));
      const mode = (info.mode & 0o777).toString(8);
      if (info.isSymbolicLink()) into.push(`${name} -> ${this.neutral(readlinkSync(this.at(name)))}`);
      else if (!info.isDirectory()) into.push(`${name} ${mode} ${this.hash(this.at(name))}`);
      else {
        into.push(`${name}/`);
        for (const child of readdirSync(this.at(name)).sort()) {
          const inner = `${name}/${child}`;
          if (inner === RECORD) continue;
          if (name === 'data/asb/releases' && child.includes('.previous-')) into.push(`${name}/.previous`);
          else if (name === 'data/asb/releases' && VERSIONS.includes(child)) {
            const files = [];
            add(inner, files);
            const kept = files.filter((line) => !OLD_ONLY.has(line.slice(inner.length + 1).split(' ')[0]));
            into.push(`${inner} ${sha256(kept.join('\n'))}`);
          } else add(inner, into);
        }
      }
    };
    for (const folder of ['data', 'home', 'outside']) if (existsSync(this.at(folder))) add(folder, lines);
    if (existsSync(this.at(RECORD)) && lstatSync(this.at(RECORD)).isFile()) {
      lines.push(`${(lstatSync(this.at(RECORD)).mode & 0o777).toString(8)} ${this.record()}`);
    }
    return lines.join('\n');
  }

  change(step) {
    const [kind, name, value] = step;
    if (kind === 'source') this.source(value);
    else if (kind === 'write') this.write(name, value);
    else if (kind === 'remove') rmSync(this.at(name), { recursive: true });
    else if (kind === 'mkdir') mkdirSync(this.at(name), { recursive: true, mode: 0o755 });
    else if (kind === 'link') {
      rmSync(this.at(name), { recursive: true, force: true });
      mkdirSync(path.dirname(this.at(name)), { recursive: true });
      symlinkSync(this.at(value), this.at(name));
    } else if (kind === 'chmod') chmodSync(this.at(name), value);
    else if (kind === 'record') {
      const record = JSON.parse(readFileSync(this.at(RECORD), 'utf8'));
      const keys = [...name];
      const last = keys.pop();
      const target = keys.reduce((part, key) => part[key], record);
      if (typeof target !== 'object' || Array.isArray(target)) throw new Error('No object.');
      if (value === undefined) delete target[last];
      else target[last] = value;
      writeFileSync(this.at(RECORD), JSON.stringify(record));
    }
  }

  // A kept copy of a release can have a locked folder: a removal would end there with half of its files gone.
  hasLockedFolder(name) {
    // The way to it can have a file or a link to itself.
    try { if (!lstatSync(this.at(name)).isDirectory()) return false; } catch { return false; }
    return foldersBelow(this.at(name)).some((folder) => !(lstatSync(folder).mode & 0o200));
  }

  // A change that cannot be made is not in the story.
  add(...step) {
    if (['remove', 'link'].includes(step[0]) && this.hasLockedFolder(step[1])) return false;
    try { this.change(step); } catch { return false; }
    // JSON has no `undefined`: a step without its last value deletes the key.
    this.steps.push(step.at(-1) === undefined ? step.slice(0, -1) : step);
    return true;
  }

  async call(kind, runtime) {
    const printed = { lines: [], warnings: [] };
    const { log, warn } = console;
    console.log = (line) => printed.lines.push(line);
    console.warn = (line) => printed.warnings.push(line);
    process.env.ASB_NODE = this.at('node');
    const options = { sourceRoot: this.at('source'), dataDir: this.at('data'), binDir: this.at('home/.local/bin'), check: async () => ({ ...runtime }),
      env: { HOME: this.at('home'), PATH: '/nonexistent', XDG_CONFIG_HOME: this.at('config'), XDG_DATA_HOME: this.at('data') } };
    let result;
    try { result = { result: await installer[kind](options) }; } catch (error) { result = { error: error.message }; }
    finally { console.log = log; console.warn = warn; }
    const state = this.state();
    const text = this.neutral(JSON.stringify({ ...result, ...printed }));
    if (SHOWN !== undefined) this.shown = `${this.shown ?? ''}${JSON.stringify([kind, runtime])}\n${text}\n${state}\n\n`;
    this.steps.push([kind, runtime ?? null, JSON.parse(text), sha256(state).slice(0, 16)]);
  }

  install(runtime = {}) {
    return this.call('install', { boardOk: chance(0.6), gnomeShell: pick([0, 44, 45, 48, 48, 48]), ...runtime });
  }
}

const file = () => pick(COMMON);
const panelFile = () => `${PANEL}/${pick(COMMON.filter((name) => name.startsWith('gnome-shell/'))).slice('gnome-shell/'.length)}`;
const managed = () => pick([LAUNCHER, ICON, DESKTOP, panelFile(), panelFile()]);
const inRelease = () => `${release(pick(VERSIONS))}/${pick([file(), file(), 'user file.txt', 'extras/a.txt', 'src'])}`;
const HASH = 'a'.repeat(64);

const DAMAGES = [
  () => [['appId'], pick(['other', 7, undefined])],
  () => [['schema'], pick(['1', 2, null, 1.5, undefined])],
  () => [['version'], pick(['1.2', '1.2.3', ['1.2.3'], 7, null, undefined, '../x'])],
  () => [['releases'], pick([[], {}, null, 'text', undefined])],
  () => [['files'], pick([[], {}, null, 7, undefined])],
  () => [['releases', pick(VERSIONS)], pick([{}, null, [], 7, 'text', undefined, undefined])],
  () => [['releases', pick(['x', '1.2', '../y', '01.2.3', '9.9.9'])], pick([{}, { file: HASH }])],
  () => [['releases', pick(VERSIONS), pick(['a/../b', '/a', 'a//b', '', '.', 'a b', 'extra', '__proto__x', '7'])], HASH],
  () => [['releases', pick(VERSIONS), file()], pick([undefined, HASH, 'short', HASH.toUpperCase(), 7, null, [HASH]])],
  () => [['files', pick(['launcher', 'icon', 'desktop', 'panel/model.js', 'panel/icons/asb-pi-symbolic.svg'])], pick([undefined, undefined, HASH, null, 7])],
  () => [['files', pick(['other', '7', 'manifest', 'panel/extra.js', 'panel/../x', 'panel/', 'panel/a b'])], pick([HASH, 'short', null])],
];

const CHANGES = [
  [6, (story) => story.add('write', managed(), pick(['User edit.\n', '', '#!/bin/sh\n# Generated by ASB installer: local.asb.AgentSwitchBoard\n']))],
  [4, (story) => story.add('write', inRelease(), 'User edit.\n')],
  [3, (story) => story.add('write', pick([`${PANEL}/user.txt`, `${PANEL}/icons/user.svg`, 'data/asb/user.txt', 'data/asb/releases/user.txt', release('user/file'), 'data/applications/user.desktop']), 'User file.\n')],
  [5, (story) => story.add('remove', pick([managed(), managed(), inRelease(), release(pick(VERSIONS)), RECORD, PANEL, 'data/icons', 'data/asb', 'home/.local']))],
  [3, (story) => story.add('link', pick([managed(), RECORD, inRelease()]), pick(['outside/file', 'outside/missing', 'outside']))],
  [3, (story) => story.add('link', pick([PANEL, path.dirname(PANEL), `${PANEL}/icons`, 'data/asb', 'data/asb/releases', release(pick(VERSIONS)), 'home/.local/bin', 'data/applications', 'data/icons/hicolor', 'data']), 'outside')],
  [2, (story) => story.add('mkdir', pick([managed(), release(pick(VERSIONS)), RECORD, `${PANEL}/icons`]))],
  [1, (story) => story.add('write', pick([release(pick(VERSIONS)), 'data/asb', PANEL, 'data/icons', 'home/.local']), 'A file in place of a folder.\n')],
  [2, (story) => story.add('mkdir', 'data/asb/.install-lock')],
  [8, (story) => story.add('record', ...pick(DAMAGES)())],
  [1, (story) => story.add('write', RECORD, pick(['', '{', 'null', '[]', '{"appId":"\u00e9"', '7 7']))],
];
const TOTAL = CHANGES.reduce((sum, [weight]) => sum + weight, 0);
function randomChange(story) {
  let rest = rand() * TOTAL;
  return CHANGES.find(([weight]) => (rest -= weight) < 0)[1](story);
}

function randomSource(story) {
  const changes = {};
  for (let count = pick([0, 1, 1, 2]); count > 0; count -= 1) changes[file()] = chance(0.1) ? null : `New text ${Math.floor(rand() * 1000)}.\n`;
  if (chance(0.4)) changes[`gnome-shell/${pick(['model.js', 'metadata.json'])}`] = `New panel ${Math.floor(rand() * 1000)}.\n`;
  if (chance(0.3)) changes[`assets/icons/${APP_ID}.svg`] = `<svg>${Math.floor(rand() * 1000)}</svg>\n`;
  if (chance(0.05)) changes['package.json'] = pick(['{}', 'null', '{"version":"1.2"}', '{"version":7}', '{', '[]']);
  else delete changes['package.json'];
  story.add('source', null, { version: pick(VERSIONS), changes });
}

// A folder with no write permission, for one install or uninstall.
async function withLockedFolder(story) {
  const folders = ['data', 'data/asb', 'data/asb/releases', 'data/applications', path.dirname(ICON), 'home/.local/bin', 'home/.local', PANEL, `${PANEL}/icons`, path.dirname(PANEL),
    ...VERSIONS.map((version) => `${release(version)}/scripts`)];
  const name = pick(folders);
  if (!existsSync(story.at(name)) || !lstatSync(story.at(name)).isDirectory()) return;
  story.add('chmod', name, 0o555);
  await story.install({ boardOk: chance(0.8), gnomeShell: 48 });
  story.add('chmod', name, 0o755);
}

const stories = [];
for (let index = 0; index < COUNT; index += 1) {
  const story = new Story();
  if (chance(0.85)) await story.install(chance(0.6) ? { boardOk: true, gnomeShell: 48 } : {});
  for (let count = pick([2, 3, 4, 5]); count > 0; count -= 1) {
    if (chance(0.6)) randomSource(story);
    if (chance(0.15)) await withLockedFolder(story);
    for (let changes = pick([0, 1, 1, 2]); changes > 0; changes -= 1) randomChange(story);
    if (chance(0.75)) await story.install();
    else await story.call('uninstall');
  }
  if (chance(0.6)) await story.call('uninstall');
  if (SHOWN === String(index)) process.stdout.write(story.shown);
  stories.push(story.steps);
  // A replaced release can have a folder with no write permission.
  for (const folder of foldersBelow(story.root)) chmodSync(folder, 0o755);
  rmSync(story.root, { recursive: true });
}
if (SHOWN !== undefined) process.exit();

// The small functions of the panel, with texts from their own parts.
const PARTS = ["'", '"', '\\', '[', ']', ',', ' ', '\n', '\t', '\r', '\u00a0', '@as', '@as ', 'a', 'b@c', "'a'", '"b"', "\\'", '\\"', '\\\\', '\\n', "'a', 'b'", '\u2028', '\u{1f600}', '\ufeff', '\u0085', '\0', '[]', "['a']"];
const texts = new Set(['', '[]', '@as []', "['a',]", "[,'a']", "@as['a']", "@as\n['a']", "[ 'a' , \"b\" ]", "['a\nb']", "['a\u2028b']", "['a\\\u2028b']"]);
while (texts.size < 1200) {
  const middle = Array.from({ length: Math.floor(rand() * 6) }, () => pick(PARTS)).join('');
  texts.add(chance(0.6) ? `[${middle}]` : chance(0.3) ? `@as [${middle}]` : middle);
}
const LINES = ['GNOME Shell ', 'GNOME Shell', 'gnome shell ', '48', '4', '0', '045', '.', '.7', '\n', '\r\n', '\u2028', ' ', 'x', '-', '\u0664', '99999999999999999999999', '46.beta'];
const versions = new Set(['GNOME Shell 48.7\n', 'warning\nGNOME Shell 47.1', 'GNOME Shell 46', 'GNOME Shell .5']);
while (versions.size < 400) versions.add(`${chance(0.7) ? 'GNOME Shell ' : ''}${Array.from({ length: Math.floor(rand() * 5) }, () => pick(LINES)).join('')}`);
const majors = [];
for (const text of versions) majors.push([text, await installer.gnomeShellMajor({ execFile: async () => ({ stdout: text }) })]);

// The error of each folder that a copy cannot make. `stage` of 1.26.0 copies its own files, and the first one is `.agents/plugins/marketplace.json`.
const FOLDERS = ['new', 'new/a/b', 'folder', 'folder/a/b', 'to-folder', 'to-folder/a', 'file', 'file/a/b', 'to-file', 'to-file/a', 'to-nothing', 'to-nothing/a',
  'locked', 'locked/a/b', `folder/${'n'.repeat(256)}`, `folder/${'n'.repeat(256)}/a`];
const folders = [];
for (const name of FOLDERS) {
  const story = new Story();
  story.write('file', 'File.\n');
  mkdirSync(story.at('folder'));
  mkdirSync(story.at('locked'), { mode: 0o555 });
  for (const [link, target] of [['to-file', 'file'], ['to-folder', 'folder'], ['to-nothing', 'nothing']]) symlinkSync(story.at(target), story.at(link));
  let answer = [0, []];
  try { await installer.stage(story.at(name)); } catch (error) { answer = [1, [`ASB stage failed: ${story.neutral(error.message)}`]]; }
  folders.push([name, answer]);
  rmSync(story.root, { recursive: true });
}

const VERSION_VALUES = ['"1.2"', '7', 'null', 'true', '[]', '{}', '["1.2.3"]', '[["1.2.3"]]', '["1.2.3","4"]', '["1.2.3",null]', '[null]', '["x"]', '{"toString":1}', '{"valueOf":1}',
  '[{"toString":1}]', '{"toString":null,"valueOf":null}'];
const versionErrors = [];
for (const value of VERSION_VALUES) {
  const story = new Story();
  story.write('source/package.json', `{"version":${value}}`);
  await story.call('install', { boardOk: true, gnomeShell: 48 });
  versionErrors.push([value, story.steps.at(-1)[2].error]);
  rmSync(story.root, { recursive: true });
}

const tables = {
  folders,
  versions: versionErrors,
  parseStringList: [...texts].map((text) => [text, installer.parseStringList(text)]),
  formatStringList: Array.from({ length: 200 }, () => Array.from({ length: Math.floor(rand() * 4) }, () => Array.from({ length: Math.floor(rand() * 4) }, () => pick(PARTS)).join('')))
    .map((list) => [list, installer.formatStringList(list)]),
  gnomeShellMajor: majors,
};
process.stdout.write(`{"stories":[\n${stories.map((story) => JSON.stringify(story)).join(',\n')}\n],\n"tables":${JSON.stringify(tables)}}\n`);
