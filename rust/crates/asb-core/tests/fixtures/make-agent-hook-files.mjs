// The installers of the agy and MiniMax Code hooks of 1.26.0 (`src/agy-hook.mjs`, `src/mcode-hook.mjs`) on random files of the user.
// `part_programs/agent_hook_files.rs` plays each case with the port.
//
//   ASB_BASELINE=<1.26.0> [SEED=n] [COUNT=n] node make-agent-hook-files.mjs > agent-hook-files.json
//
// `<D>` is the folder of the case, `<X:n>` is n times the letter x.
import { chmod, lstat, mkdir, mkdtemp, readFile, realpath, rm, stat, symlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const load = (file) => import(pathToFileURL(path.join(process.env.ASB_BASELINE, file)));
const agy = await load('src/agy-hook.mjs');
const mcode = await load('src/mcode-hook.mjs');
const COUNT = Number(process.env.COUNT || 260);
let state = Number(process.env.SEED || 1) >>> 0;
const random = () => {
  state = (state + 0x6d2b79f5) >>> 0;
  let value = Math.imul(state ^ (state >>> 15), 1 | state);
  value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
  return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
};
const chance = (part) => random() < part;
const pick = (list) => list[Math.floor(random() * list.length)];
const ODD = [null, 0, 5, '', 'text', true, false, [], {}, [null], { a: 1 }];
const some = (value, part = 0.85) => chance(part) ? value : pick(ODD);

const LAUNCHERS = { linux: ['/opt/made-up/bin/asb', '/opt/made up/ä/asb', '/other/asb'], win32: ['C:\\Made Up\\npm\\asb.cmd', 'D:\\other\\asb.EXE'] };
const BAD = { linux: ['', 'relative/asb', "/opt/it's/asb", '/opt/a\nb'], win32: ['', 'asb.cmd', 'C:\\a%b\\asb.cmd', 'C:\\a"b\\asb.cmd', 'C:\\asb.ps1'] };
const MARK = '@half@';
// The text of a user file: numbers in odd forms, half an emoji, keys that are numbers, white space.
function textOf(value) {
  if (value === undefined) return pick(['not json {', '', '[]', 'null', '"text"', '5', '\ufeff{}', '{"made":"<X:4194304>"}', '{"a":1}}']);
  const text = JSON.stringify(value, null, pick([0, 2, '\t'])).replaceAll(MARK, '\\ud83d');
  return chance(0.8) ? text : pick([`\n${text}\n\n`, text.replace(/^\{/, '{"number":1.50,"big":1e21,"small":-0,"long":12345678901234567890,'), text.replace(/^\{/, '{"twice":1,"twice":2,'),
    text.replace(/^\{/, '{"__proto__":{"a":1},')]);
}
// The other keys of the file, around the ones of ASB.
function around(entries) {
  const others = [['theme', 'dark'], ['2', 'two'], ['1', { b: 1, 0: 'x' }], ['half', `x${MARK}`], ['list', [1, [2, {}]]], ['ä 🎉', null]].filter(() => chance(0.3));
  const all = [...others, ...entries.filter(([, value]) => value !== undefined)];
  return Object.fromEntries(all.map((entry) => [random(), entry]).sort(([left], [right]) => left - right).map(([, entry]) => entry));
}
const edited = (entry) => {
  const copy = structuredClone(entry);
  const key = pick(Object.keys(copy));
  if (chance(0.3)) delete copy[key];
  else if (chance(0.5)) copy[key] = pick(ODD);
  else copy.extra = 1;
  return copy;
};
const saved = (make, platform) => {
  const entry = make(pick(LAUNCHERS[platform]), platform);
  return pick([undefined, entry, entry, edited(entry), make(pick([...BAD[platform], '/a%b']), platform), pick(ODD)]);
};

const EVENTS = ['SessionStart', 'UserPromptSubmit', 'PreToolUse', 'PermissionRequest', 'PostToolUse', 'Stop', 'SessionEnd'];
function mcodeHooks(platform) {
  const own = () => pick([
    mcode.mcodeHookEntry(pick(LAUNCHERS[platform]), platform)[pick(EVENTS)][0].hooks[0], { type: 'command', command: '/x agent mcode-hook Stop' }, { command: '"/x"\ufeffagent mcode-hook' },
    { command: 'agent mcode-hookx' }, { command: '/x\u0085agent mcode-hook Stop' }]);
  const user = () => pick([{ type: 'command', command: 'notify-send done' }, { type: 'command', command: '/x/asb agent claude-wait', timeout: 1.0 }, null, 5]);
  const group = () => some({ matcher: pick(['*', 'Bash', undefined]), hooks: some(Array.from({ length: pick([0, 1, 2]) }, () => chance(0.4) ? own() : user())), note: MARK });
  const full = chance(0.6) ? mcode.mcodeHookEntry(pick(LAUNCHERS[platform]), pick([platform, platform, 'linux'])) : {};
  const events = [...EVENTS, 'Other', '__proto__', '7'].filter(() => chance(0.25)).map((event) => [event, some([...(Object.hasOwn(full, event) ? full[event] : []), ...Array.from({ length: pick([0, 1, 2]) }, group)])]);
  const result = { ...full, ...Object.fromEntries(events.filter(([event]) => event !== '__proto__')) };
  for (const [event, groups] of events) if (event === '__proto__') Object.defineProperty(result, event, { value: groups, enumerable: true });
  // An owner event that is no list, after the own ones.
  for (const [index, event] of EVENTS.entries()) if (full[event] && chance(0.02 * index)) result[event] = pick(ODD);
  return around([['hooks', some(result, 0.93)], ['enabled', pick([true, true, false, undefined, 'yes'])], ['description', 'made-up']]);
}
const BUNDLE = '/data/made-up/mcode.js';
const mcpFile = () => around([['mcpServers', some(around([['asb-bridge', pick([undefined, { command: '/bin/made-up', args: [BUNDLE], env: {} }, { command: '/other', args: [BUNDLE] }, { command: 'x', args: ['/other.js'] }, { command: 'x', args: [BUNDLE, 'x'] }, ...ODD])],
  ['user', { command: 'npx', args: ['made-up'] }]]), 0.9)]]);

function makeCase() {
  const platform = pick(['linux', 'linux', 'win32']);
  const kind = pick(['agy', 'title', 'mcode', 'mcode', 'mcp']);
  const value = kind === 'agy' ? around([['asb', saved(agy.agyHookEntry, platform)], ['other', { Stop: [] }]]) : kind === 'title' ? around([['title', saved(agy.agyTitleEntry, platform)]])
    : kind === 'mcode' ? mcodeHooks(platform) : mcpFile();
  const file = pick(['good', 'good', 'good', 'good', 'good', 'good', 'good', 'link', 'dangling', 'folder', 'absent', 'absent', 'no folder']);
  const steps = Array.from({ length: pick([1, 2, 3]) }, () => ({ action: pick(['install', 'install', 'remove', 'status']), launcher: chance(0.9) ? pick(LAUNCHERS[platform]) : pick(BAD[platform]),
    ...(kind === 'mcp' ? { command: pick(['/bin/made-up', '/bin/made-up', '', 'relative']), force: chance(0.2) } : {}), change: chance(0.05) }));
  if (kind === 'title') for (const step of steps) if (step.action === 'status' && chance(0.5)) step.launcher = '';
  return { kind, platform, file, mode: pick([0o600, 0o644, 0o640]), text: textOf(chance(0.93) ? value : undefined), steps };
}

const compress = (text) => text.replace(/x{50,}/g, (run) => `<X:${run.length}>`);
const root = await realpath(await mkdtemp(path.join(os.tmpdir(), 'asb-hook-files-')));
async function play(item, index) {
  const dir = path.join(root, String(index));
  // agy needs the folder above the one of its hooks file.
  const folder = path.join(dir, 'agent', 'config');
  await mkdir(item.file === 'no folder' ? dir : folder, { recursive: true });
  const name = item.kind === 'mcp' ? 'mcp.json' : 'hooks.json';
  const file = path.join(folder, name);
  const real = item.file === 'link' ? path.join(dir, 'real.json') : file;
  if (item.file === 'folder') await mkdir(file);
  if (item.file === 'link' || item.file === 'dangling') await symlink(path.join(dir, item.file === 'link' ? 'real.json' : 'missing.json'), file);
  if (item.file === 'good' || item.file === 'link') {
    await writeFile(real, item.text.replace(/<X:(\d+)>/, (_, count) => 'x'.repeat(Number(count))));
    await chmod(real, item.mode);
  }
  const results = [];
  for (const { action, launcher, command, force, change } of item.steps) {
    const { platform } = item;
    const beforeRename = change ? async () => { await writeFile(real, '{"changed":"meanwhile"}'); } : undefined;
    const options = { launcher, platform, beforeRename };
    if (action === 'status') {
      results.push(item.kind === 'agy' ? await agy.agyHookStatus(file, options) : item.kind === 'title' ? await agy.agyTitleStatus(file, options)
        : item.kind === 'mcode' ? await mcode.mcodeHookStatus(file, options) : JSON.stringify(await mcode.mcodeMcpStatus(file, { bundle: BUNDLE, command })));
    } else {
      results.push(item.kind === 'agy' ? await agy.changeAgyHook(action, file, options) : item.kind === 'title' ? await agy.changeAgyTitle(action, file, options)
        : item.kind === 'mcode' ? await mcode.changeMcodeHook(action, file, options) : await mcode.changeMcodeMcp(action, folder, { bundle: BUNDLE, command, force, beforeRename }));
    }
  }
  const read = async (path_) => {
    const info = await stat(path_).catch(() => null);
    return info?.isFile() ? `${(info.mode & 0o777).toString(8)} ${compress(await readFile(path_, 'utf8'))}` : null;
  };
  const after = { file: await read(file), backup: await read(`${real}.asb-backup`), isLink: (await lstat(file).catch(() => null))?.isSymbolicLink() ?? false };
  await rm(dir, { recursive: true, force: true });
  return { ...item, results, after };
}
const played = [];
for (let index = 0; index < COUNT; index++) played.push(await play(makeCase(), index));

// The lines of `asb doctor` about agy.
const doctors = [];
for (let index = 0; index < COUNT / 4; index++) {
  const home = path.join(root, `doctor-${index}`), launcher = pick([...LAUNCHERS.linux, '', 'relative/asb']);
  const own = pick([launcher || LAUNCHERS.linux[0], LAUNCHERS.linux[2]]);
  const files = { 'bin/agy': chance(0.5) ? '#!/bin/sh\n' : undefined,
    '.gemini/config/hooks.json': pick([undefined, undefined, '{}', 'not json {', JSON.stringify({ asb: agy.agyHookEntry(own, 'linux') }), '{"asb":{}}']),
    '.gemini/antigravity-cli/settings.json': pick([undefined, undefined, '{}', '[]', JSON.stringify({ title: agy.agyTitleEntry(own, 'linux') }), '{"title":1}']) };
  await mkdir(home);
  for (const [name, text] of Object.entries(files)) {
    if (text === undefined) continue;
    await mkdir(path.dirname(path.join(home, name)), { recursive: true });
    await writeFile(path.join(home, name), text, { mode: 0o755 });
  }
  const rows = [], advice = [];
  await agy.agyHookDoctor((id, group, level, text) => rows.push([id, group, level, text]), advice,
    { env: { HOME: home, PATH: path.join(home, 'bin'), ASB_INSTALLED_LAUNCHER: launcher }, platform: 'linux' });
  doctors.push({ launcher, files, rows, advice });
}
await rm(root, { recursive: true, force: true });
const lines = (list) => `[\n${list.map((item) => JSON.stringify(item)).join(',\n')}\n]`;
process.stdout.write(`{"cases":${lines(played)},"doctors":${lines(doctors)}}\n`);
