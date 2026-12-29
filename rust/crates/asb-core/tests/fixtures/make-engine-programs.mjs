// Makes engine-programs.json: the results of the baseline hook installers (src/claude-hook.mjs, src/codex-hook.mjs) for fixed and random made-up
// settings files (always the same input).
// Use: ASB_BASELINE=<baseline folder> node make-engine-programs.mjs [<cases for each table>] > engine-programs.json
// A larger count or another SEED gives a longer check: `ASB_ENGINE_PROGRAMS=<file> cargo test -p asb-core --test baseline part_programs::oracle`.
import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const count = Number(process.argv[2] ?? 2000);
const claude = await load('claude-hook.mjs');
const codex = await load('codex-hook.mjs');
const apps = {
  claude: { file: 'settings.json', wait: 'claude-wait', matchers: ['*', 'AskUserQuestion', 'Bash'], timeout: 21600,
    command: claude.hookCommand, status: claude.claudeHookStatus, change: claude.changeClaudeHook },
  codex: { file: 'hooks.json', wait: 'codex-wait', matchers: ['^Bash$', 'Bash', 'AskUserQuestion'], timeout: 45,
    status: codex.codexHookStatus, change: codex.changeCodexHook },
};

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261225);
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
// Mostly one.
const some = (max, make) => chance(0.1) ? [] : [make(), ...(chance(0.6) ? [] : list(max - 1, make))];
const words = (parts, max) => list(max, () => pick(parts)).join('');

const work = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-engine-programs-'));
const digest = async (file) => {
  const bytes = await fs.readFile(file).catch(() => null);
  return bytes && createHash('sha256').update(bytes).digest('hex').slice(0, 16);
};

const LAUNCHERS = ['/opt/asb/bin/asb', "/opt/it's/asb", 'D:\\x\\asb.cmd'];
// JSON texts, and not values: a file can have number forms, escapes, and repeated keys that JSON.stringify never writes.
const own = ['"\\ud83d"', '"\\udc00\\ud83d"', '"é😀"', '1.0', '-0', '1e400', '12345678901234567890', '0.1e1', 'null', 'true', '[]', '{}', '[1,{"2":1,"1":2}]', '{"b":1,"10":2,"9":3,"a":4}',
  '"\\u0000\\u001f\\u007f"', '"\\/"', '"\\u2028"'];
const keys = ['a', 'z', '7', '10', '-1', '01', '\\ud800', '\\u0061', '__proto__', 'constructor', 'model', 'é', '4294967294', '4294967295'];
const fields = (entries) => `{${entries.join(chance(0.1) ? ' ,\n\t' : ',')}}`;
const extra = (max) => list(max, () => `"${pick(keys)}":${pick(own)}`);
const mix = (entries) => entries.map((entry) => [random(), entry]).sort(([a], [b]) => a - b).map(([, entry]) => entry);

let used = '';
function hookText(app, platform) {
  const launcher = chance(0.8) ? used : pick(LAUNCHERS);
  const command = app.command ? app.command(launcher, platform) : platform === 'win32' ? `"${launcher}" agent ${app.wait}` : claude.hookCommand(launcher, 'linux').replace('claude-wait', app.wait);
  const text = pick([command, command, command, command, `/other agent ${app.wait}`, ` agent ${app.wait}`, `/x agent ${app.wait} `, '/usr/bin/true']);
  const parts = [`"type":${pick(['"command"', '"command"', '"command"', '"command"', '"command"', '"prompt"', '1'])}`,
    `"command":${chance(0.05) ? pick(own) : chance(0.05) ? JSON.stringify(text).replace('agent', '\\ud83d agent') : JSON.stringify(text)}`];
  if (chance(0.9)) parts.push(`"timeout":${pick([app.timeout, app.timeout, app.timeout, app.timeout, `${app.timeout}.0`, `"${app.timeout}"`, 900, 'null'])}`);
  if (chance(platform === 'win32' ? 0.8 : 0.1)) parts.push(`"shell":${pick(['"powershell"', '"powershell"', '"powershell"', '"bash"'])}`, `"onFailure":${pick(['"continue"', '"continue"', '"continue"', 'null'])}`);
  if (chance(0.05)) parts.push('"args":null');
  return chance(0.03) ? pick(own) : fields(chance(0.2) ? mix([...parts, ...extra(1)]) : parts);
}

function itemText(app, platform) {
  if (chance(0.04)) return pick(own);
  const parts = [`"matcher":${JSON.stringify(pick([app.matchers[0], app.matchers[0], ...app.matchers]))}`,
    `"hooks":${chance(0.04) ? pick(own) : `[${some(3, () => hookText(app, platform)).join(',')}]`}`];
  return fields(chance(0.2) ? mix([...parts, ...extra(2)]) : parts);
}

function settingsText(app, platform) {
  if (chance(0.04)) return pick([...own, '', ' ', '{', '{"hooks":[]}', '{"hooks":null}', '{"hooks":{"PermissionRequest":null}}', '{"hooks":{"PermissionRequest":"x"}}', '\ufeff{}', '{}x', '{"a":1,}']);
  const requests = `"PermissionRequest":[${some(3, () => itemText(app, platform)).join(',')}]`;
  const hooks = mix([...(chance(0.9) ? [requests] : []), ...extra(2), ...(chance(0.05) ? [requests] : [])]);
  return fields(mix([...extra(3), ...(chance(0.93) ? [`"hooks":${fields(hooks)}`] : [])]));
}

const files = [];
for (let index = 0; index < count; index += 1) {
  const [name, app] = pick(Object.entries(apps));
  const platform = pick(['linux', 'linux', 'win32']);
  const launcher = pick(LAUNCHERS);
  used = launcher;
  const text = settingsText(app, platform);
  // Bytes that are not UTF-8 are 1 of 40 files.
  let bytes = Buffer.from(text);
  if (chance(0.025)) bytes = Buffer.concat([bytes.subarray(0, int(bytes.length + 1)), Buffer.from(pick([[0xff], [0xe2, 0x82], [0xed, 0xa0, 0xbd], [0]])), bytes.subarray(int(bytes.length + 1))]);
  const dir = path.join(work, String(index));
  const file = path.join(dir, app.file);
  await fs.mkdir(dir);
  const write = () => fs.writeFile(file, bytes);
  await write();
  const row = [];
  for (const given of [launcher, '']) row.push((await app.status([dir], { launcher: given, platform }))[0].state);
  for (const [action, again] of [['remove', false], ['install', true], ['remove', false]]) {
    if (again) await write();
    row.push((await app.change(action, [dir], { launcher: action === 'remove' ? '' : launcher, platform }))[0].result, await digest(file));
  }
  const plain = bytes.equals(Buffer.from(bytes.toString('utf8')));
  files.push([name, platform, launcher, plain ? bytes.toString('utf8') : [bytes.toString('base64')], ...row]);
}

const launcherParts = ['/opt/', 'asb', ' ', "'", '’', '‘', '‚', '‛', '"', '$HOME', '&', '\\', 'C:', '%', '@', '=', '+', ',', '.', '-', '_', ':', '~', 'é', '😀', '`', '\n', '^'];
const commands = Array.from({ length: Math.ceil(count / 4) }, (_, index) => {
  const launcher = index ? words(launcherParts, 8) : '';
  return [launcher, claude.hookCommand(launcher, 'linux'), claude.hookCommand(launcher, 'win32')];
});

const folderParts = ['/', '/home', '/me', '/', 'x', '..', '.', '/.claude', '/projects', 'projects', '/projects/', ' ', 'é'];
const homes = Array.from({ length: Math.ceil(count / 4) }, () => {
  const home = words(folderParts, 4);
  const dir = chance(0.6) ? home + words(folderParts, 3) : words(folderParts, 5);
  return [dir, home, claude.homeForm(dir, home)];
});

const targets = Array.from({ length: Math.ceil(count / 4) }, () => {
  const sources = list(6, () => ({ provider: pick(['codex', 'claude-desktop-code', 'claude-desktop-code', 'pi']), enabled: pick([true, true, true, true, false, 1, null]),
    dataDir: pick([words(folderParts, 4), '/d', '/d/', 7]), ...(chance(0.9) ? { projectsDir: pick([`/${words(folderParts, 4)}/projects`, words(folderParts, 5), '/p/projects', null]) } : {}) }));
  return [sources, claude.hookTargets(sources), codex.codexHookTargets(sources)];
});

// Only paths that are not there: the search itself is in the tests.
const none = path.join('/nonexistent-asb', 'made-up');
const launchers = await Promise.all(Array.from({ length: Math.ceil(count / 4) }, async () => {
  const env = { USERPROFILE: none, HOME: none, APPDATA: pick([none, '', 'relative']), PATH: pick(['', none, `relative;${none}`]) };
  if (chance(0.9)) env.ASB_INSTALLED_LAUNCHER = `${pick(['C:', 'C:\\', 'C:/', '\\\\h\\', '/', '', 'x', '\\'])}${words(['a', '\\', '/', '.', ' ', 'é'], 4)}${pick(['asb', ''])}${pick(['.cmd', '.CMD', '.bat', '.exe', '.Exe', '', '.cmd\n', '.ps1', 'cmd'])}`;
  return [env, await claude.phoneHookLauncher(env, 'linux'), await claude.phoneHookLauncher(env, 'win32')];
}));

await fs.rm(work, { recursive: true, force: true });
const rows = (table) => `[\n${table.map((row) => JSON.stringify(row)).join(',\n')}\n]`;
process.stdout.write(`{\n${Object.entries({ files, commands, homes, targets, launchers }).map(([name, table]) => `"${name}": ${rows(table)}`).join(',\n')}\n}\n`);
