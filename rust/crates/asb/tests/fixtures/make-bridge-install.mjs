// Runs `asb bridge` of 1.26.0 with made-up homes, a made-up package, and stand-ins for codex, claude, opencode, agy, and bun that log their calls.
// `tests/bridge_install.rs` plays each case with the port, and the unit tests of `bridge_install/registry.rs` play the ones of `links`.
//
//   ASB_BASELINE=<1.26.0> [SEED=n] [COUNT=n] [MIGRATIONS=n] node make-bridge-install.mjs > bridge-install.json
//
// COUNT is the number of random cases, and MIGRATIONS the one for the move from the old plugin. Placeholders: `<D>` is the folder of the case, `<R>` the package, `<BUN>` the program that an entry starts (the
// private copy of `asb` in 2.0.0), `<CWD>` the process folder. A hash of a file is the one of its text with these placeholders.
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const BASE = process.env.ASB_BASELINE;
const load = (file) => import(pathToFileURL(path.join(BASE, file)));
const { agyHookEntry } = await load('src/agy-hook.mjs');
const { changeMcodeHook } = await load('src/mcode-hook.mjs');
const { linkClaudeRegistry, main, parseDebugPaths } = await load('scripts/asb-bridge.mjs');
const COUNT = Number(process.env.COUNT || 300);
const MIGRATIONS = Number(process.env.MIGRATIONS || 300);
process.umask(0o022);

let seed = Number(process.env.SEED || 1) >>> 0;
const random = () => {
  seed = (seed + 0x6d2b79f5) >>> 0;
  let value = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
  return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
};
const chance = (part) => random() < part;
const pick = (list) => list[Math.floor(random() * list.length)];
const sha = (bytes) => createHash('sha256').update(bytes).digest('hex');
const pretty = (value) => `${JSON.stringify(value, null, 2)}\n`;
const mapOf = (value) => Object.fromEntries(value);

const VERSION = '0.15.8';
const bundle = (name, version = VERSION) => `// ${name}\nvar manifest={name:"asb-bridge",version:"${version}",private:!0};\n`;
const ROOT_FILES = {
  '.agents/plugins/marketplace.json': '{"plugins":[]}\n',
  'bridge/.codex-plugin/plugin.json': `{"name":"asb-bridge","version":"${VERSION}"}\n`,
  'bridge/.mcp.json': '{"mcpServers":{"asb_bridge":{"command":"./bin/asb","args":["codex-mcp"]}}}\n',
  'bridge/bin/asb': 'program\n',
  'bridge/dist/server.js': 'server\n',
  'bridge/dist/opencode.js': bundle('opencode'),
  'bridge/dist/agy.js': bundle('agy'),
  'bridge/dist/mcode.js': bundle('mcode'),
  'bridge/dist/pi.js': 'pi\n',
  'bridge/dist/pi-host.js': 'pi-host\n',
  'bridge/agent-skills/claude/bridge/SKILL.md': 'Claude skill\n',
  'bridge/agent-skills/codex/bridge/SKILL.md': 'Codex skill\n',
  'bridge/agent-skills/codex/bridge/agents/openai.yaml': 'name: bridge\n',
  'bridge/agent-skills/opencode/bridge/SKILL.md': 'OpenCode skill\n',
  'scripts/asb-console-input.ps1': 'param()\n',
};

const LOG = `{ printf '%s' "\${0##*/}"; for a in "$@"; do printf '|%s' "$a"; done
  printf ' cwd=%s codex=%s home=%s agy=%s env=' "$PWD" "\${CODEX_HOME-}" "$HOME" "\${AGY_CLI_DISABLE_AUTO_UPDATE-}"
  /usr/bin/env | /usr/bin/sed 's/=.*//' | LC_ALL=C /usr/bin/sort | /usr/bin/tr '\\n' ' '; echo; } >> "$T/calls"\n`;
const program = (body) => `#!/bin/sh\n${LOG}${body}`;
const VERSION_OUTPUTS = ['2.1.224\n', 'x 2.1.2 (build 9.9.9)\n', '2.1.1\r\n', '2.0.99\n', '10.0.0\n', '\n', '', 'none\n', ' \ufeff 3.1.0\n'];
const versionBody = (text) => chance(0.9) ? `if [ "$1" = --version ]; then printf '%s' '${text}'; exit 0; fi\n` : 'if [ "$1" = --version ]; then exit 3; fi\n';
const REASONS = ['Error: Access is denied. (os error 5)', 'Error: something else', 'The process is being used by another process', 'os error 32x', 'OS ERROR 32',
  'first\n\n  final reason  \r\n \t', `previous\n${'x'.repeat(250)}`, `${'x'.repeat(199)}🎉`, '', 'a\u2028b'];
const PLUGIN_ADD = `if [ "$1 $2" = 'plugin add' ]; then printf '\\n[plugins."asb-bridge@asb"]\\nenabled = true\\n' >> "$CODEX_HOME/config.toml"
  c="$CODEX_HOME/plugins/cache/asb/asb-bridge/${VERSION}"; /usr/bin/mkdir -p "$c"; /usr/bin/cp "$R/bridge/.mcp.json" "$c"; fi\n`;
function codexProgram() {
  const fail = chance(0.25) ? `if [ "$*" = '${pick(['plugin add asb-bridge@asb', 'plugin remove asb-bridge@asb', 'plugin marketplace remove asb'])}' ]; then printf '%s\\n' '${pick(REASONS)}' >&2; exit 1; fi\n` : '';
  return program(versionBody(pick(VERSION_OUTPUTS)) + fail + (chance(0.5) ? PLUGIN_ADD : ''));
}
const DEBUG_PATHS = ['config: <D>/oc\nstate: <D>/oc-state\n', 'config     <D>/oc\nstate      <D>/oc-state\n', 'CONFIG=<D>/oc\r\nstate = <D>/oc-state\r\n', 'config: relative\nstate: <D>/oc-state\n',
  'config: <D>/oc\nstate: relative\n', 'config: <D>/home/.config/opencode\n', 'nothing\n', '', 'state: <D>/oc-state\n', ' config\t<D>/a b/oc \n', 'config: \nstate:\n', 'config: <D>/oc/\u0007x\n', 'config:<D>/oc/../oc2//x/\n'];
const opencodeProgram = () => program(versionBody(pick(VERSION_OUTPUTS)) + (chance(0.85) ? `if [ "$1 $2" = 'debug paths' ]; then /usr/bin/cat <<'END'\n${pick(DEBUG_PATHS)}END\nexit 0; fi\n` : 'exit 1\n'));
// Its config is `$T/home/.gemini/config/mcp_config.json`, as the installer looks there.
function agyProgram() {
  const failing = chance(0.12) ? `if [ "$2" = ${pick(['add', 'remove', 'list'])} ]; then exit 1; fi\n` : '';
  const row = pick(['asb-bridge  stdio  enabled  %s', 'asb-bridge  stdio  enabled  %s', 'asb-bridge  stdio  disabled  %s', 'asb-bridge stdio enabled %s <B>', 'asb-bridge  http  enabled  %s', 'other  stdio  enabled  %s', 'asb-bridge  stdio  enabled  /other']);
  const [form, tail] = row.includes('<B>') ? [row.replace(' <B>', ' %s'), ' "$5"'] : [row, ''];
  return program(`${failing}f="$T/home/.gemini/config/mcp_config.json"
case "$2" in
add) printf '{"mcpServers":{"other":{"command":"/x","secret":"never-print-this"},"asb-bridge":{"command":"%s","args":["%s"]}}}' "$4" "$5" > "$f"; printf 'NAME TYPE\\n${form}\\n' "$4"${tail} > "$T/agy-list";;
remove) printf '{"mcpServers":{"other":{"command":"/x"}}}' > "$f"; /usr/bin/rm -f "$T/agy-list";;
list) if [ -f "$T/agy-list" ]; then /usr/bin/cat "$T/agy-list"; else echo 'No servers'; fi;;
esac\n`);
}

const CONFIGS = ['# Synthetic\n', '', '[marketplaces.asb]\nsource_type = "local"\nsource = "/old/asb"\n', '[marketplaces.asb]\nsource = "<R>"\n', "[marketplaces.asb]\nsource = '<R>' # mine\n",
  '[marketplaces.asb]\nsource = "C:\\\\x"\n', "[marketplaces.asb]\nsource = '\\\\?\\C:\\x\\asb'\n", '[marketplaces.asb]\nsource = "bad\\q"\n', '[marketplaces.asb]\nsource = "\\ud83d"\n', '[marketplaces.asb]\nsource = "\\\\\\\\?\\\\C:\\\\\\udc00x"\n', '[marketplaces.asb]\n',
  ' [ marketplaces.asb ] \nsource = "/a"\n', '[marketplaces.asb] # note\r\nsource = "/crlf"\r\nother = 1\r\n', '# [marketplaces.asb]\nsource = "/comment"\n',
  '[marketplaces.asb]\nsource="/one"\n[marketplaces.asb]\nsource = "/two"\n', '[marketplaces.asb]\nx = 1\u2028source = "/separator"\n',
  '[plugins."claude-uds-bridge@leonkohli"]\nenabled = true\n', '[hooks.state."claude-uds-bridge@leonkohli:hooks/hooks.json:session_start:0:0"]\ntrusted = true\n'];
const PLUGIN_SECTIONS = ['\n[plugins."asb-bridge@asb"]\nenabled = true\n', '\n[plugins."asb-bridge@asb"]\nenabled = true # x\n', '\n[plugins."asb-bridge@asb"]\nenabled = false\n', '\n[plugins."asb-bridge@asb"]\n',
  '\n[plugins."asb-bridge@asb"]\nenabled = trueish\nenabled = true\n', "\n[plugins.'asb-bridge@asb']\nenabled = true\n"];
const HOOKS = ['\n[hooks.state."asb-bridge@asb:hooks/hooks.json:session_start:0:0"]\n', '\n[hooks.state."asb-bridge@asb:hooks/hooks.json:session_end:0:0"]\ntrusted_hash = "x"\n'];
const OLD_MCP = '{"mcpServers":{"asb_bridge":{"command":"bun","args":["./dist/server.js"]}}}\n';
const NEW_MCP = ROOT_FILES['bridge/.mcp.json'];

// The files of a folder that ASB made, with its record.
const owned = (directory, files) => ({ ...mapOf(Object.entries(files).map(([name, text]) => [`${directory}/${name}`, text])),
  [`${directory}/.asb-bridge.json`]: pretty({ owner: 'asb-bridge', files: mapOf(Object.entries(files).map(([name, text]) => [name, sha(text)])) }) });
const BAD_RECORDS = ['{', 'null', '[]', '{"owner":"asb-bridge"}', '{"owner":"asb-bridge","files":{}}', '{"owner":"asb-bridge","files":[]}', '{"owner":"other","files":{"SKILL.md":"x"}}',
  JSON.stringify({ owner: 'asb-bridge', files: { '../outside': 'a'.repeat(64) } }), JSON.stringify({ owner: 'asb-bridge', files: { '.asb-bridge.json': 'a'.repeat(64) } }),
  JSON.stringify({ owner: 'asb-bridge', files: { 'SKILL.md': 'A'.repeat(64) } }), JSON.stringify({ owner: 'asb-bridge', files: { 'SKILL.md': 5 } }), JSON.stringify({ owner: 'asb-bridge', files: { 'a//b': 'a'.repeat(64) } })];
function ownedState(directory, files) {
  const kind = random();
  if (kind < 0.35) return {};
  const good = owned(directory, files);
  if (kind < 0.55) return good;
  const first = Object.keys(files)[0];
  if (kind < 0.65) return owned(directory, { ...files, [first]: `${files[first]}older\n` });
  if (kind < 0.75) return { ...good, [`${directory}/${first}`]: 'User edit\n' };
  if (kind < 0.8) return { ...good, [`${directory}/extra/file.txt`]: 'User file\n' };
  if (kind < 0.85) return { ...good, [`${directory}/link`]: { link: '<D>/elsewhere' } };
  if (kind < 0.92) return { [`${directory}/SKILL.md`]: 'Foreign\n', [`${directory}/.asb-bridge.json`]: pick(BAD_RECORDS) };
  if (kind < 0.96) return { [`${directory}/SKILL.md`]: 'Foreign\n' };
  return kind < 0.98 ? { [directory]: { link: '<D>/elsewhere' } } : { [directory]: 'a file\n' };
}
const skill = (name) => mapOf(Object.entries(ROOT_FILES).filter(([file]) => file.startsWith(`bridge/agent-skills/${name}/bridge/`)).map(([file, text]) => [file.slice(`bridge/agent-skills/${name}/bridge/`.length), text]));

const PIDS = [1, 1, 1, 2147483647, 2147483648, 0, -1, 1.5, '1', null, 4294967297, 1e300];
const ENTRYPOINTS = ['codex-asb-bridge', 'opencode-asb-bridge', 'agy-asb-bridge', 'pi-asb-bridge', 'mcode-asb-bridge', 'claude-desktop', undefined, 5];
const IDS = ['s1', 'half \ud83d', '🎉', '', 7, null, undefined];
function sessions(claude) {
  const files = {};
  const count = Math.floor(random() * 6);
  for (let i = 0; i < count; i++) {
    files[`${claude}/sessions/${pick(['row', '1', 'z'])}${i}.json`] = chance(0.1) ? pick(['{', 'null', '5', '[]', '"text"']) : JSON.stringify({ pid: pick(PIDS), entrypoint: pick(ENTRYPOINTS), sessionId: pick(IDS) });
  }
  if (chance(0.3)) Object.assign(files, { [`${claude}/sessions/1.aa.key`]: 'key', [`${claude}/sessions/1x.key`]: 'other', [`${claude}/sessions/2147483647.bb.key`]: 'dead' });
  if (chance(0.03)) return { [`${claude}/sessions`]: 'a file\n' };
  return files;
}

function processes(homes) {
  const files = {}, count = Math.floor(random() * 4);
  for (let i = 0; i < count; i++) {
    const directory = `<D>/proc/${101 + i}`;
    files[`${directory}/cmdline`] = pick(['/usr/bin/codex\0app-server\0', 'codex\0--trace\0app-server\0', '/usr/bin/codex\0app-server\0', '/usr/bin/echo\0codex\0app-server\0', 'codex\0exec\0', '']);
    if (chance(0.08)) { files[`${directory}/environ/x`] = 'a folder here'; continue; }
    const variables = [chance(0.9) ? `HOME=${pick(['<D>/home', '<D>/home', 'relative', ''])}` : 'HOMEx', chance(0.6) ? `CODEX_HOME=${pick([...homes, `${homes[0]}/`, 'relative', ''])}` : 'SECRET=never-print-this',
      chance(0.9) ? `PATH=${pick(['<D>/bin', '/nowhere', '<D>/none:<D>/bin', 'bin', '', ':/nowhere'])}` : 'PATHx', 'TOKEN=a=b'];
    files[`${directory}/environ`] = `${variables.join('\0')}\0`;
    if (chance(0.6)) files[`${directory}/cwd`] = { link: pick(['<D>', '<D>/bin', '<D>/none']) };
  }
  return files;
}

const hookTexts = {};
for (const platform of ['linux', 'win32']) {
  const file = path.join(os.tmpdir(), `asb-made-up-hooks-${process.pid}.json`);
  await changeMcodeHook('install', file, { launcher: platform === 'win32' ? 'C:\\asb.cmd' : '/synthetic/asb', platform });
  hookTexts[platform] = fs.readFileSync(file, 'utf8');
  fs.rmSync(file);
}
const AGY_HOOKS = JSON.stringify({ asb: agyHookEntry('/synthetic/asb', 'linux') });
const mcpText = (directory, name) => pick([undefined, undefined, '', ' \n\t', '{', '[]', 'null', '{"mcpServers":null}', '{"mcpServers":[]}', '{"mcpServers":{}}', '{"mcpServers":{"asb-bridge":0}}',
  JSON.stringify({ note: 'half \ud83d', mcpServers: { z: { command: '/z' }, 'a\ud83d': {}, 'asb-bridge': { command: '/usr/local/bin/bun', args: [`${directory}/${name}`], env: {} } } }),
  JSON.stringify({ mcpServers: { 'asb-bridge': { command: 'bun', args: [`${directory}/${name}`] } } }), JSON.stringify({ mcpServers: { 'asb-bridge': { command: '/foreign', args: ['/foreign.js'] } } })]);

function randomCase() {
  const platform = chance(0.85) ? 'linux' : pick(['win32', 'win32', 'darwin']);
  const home = '<D>/home';
  // Without XDG_RUNTIME_DIR an uninstall of mcode deletes the real mailbox of this user in /run/user.
  const env = { HOME: home, XDG_RUNTIME_DIR: '<D>/run', PATH: '<D>/bin', T: '<D>', R: '<R>', TMPDIR: pick(['<D>/tmp', '<D>/tmp/', '<D>/tmp']) };
  const optional = { CLAUDE_CONFIG_DIR: ['<D>/claude', '<D>/claude/', '', '<D>/no-claude'], XDG_CONFIG_HOME: ['<D>/config', ''], XDG_STATE_HOME: ['<D>/state', ''], XDG_DATA_HOME: ['<D>/data', 'relative'],
    MINIMAX_PROFILE: ['work', 'default', ''], PI_CODING_AGENT_DIR: ['<D>/pi-agent', '~/pi-agent', ''], CODEX_HOME: ['<D>/home/.codex'], EXTRA: ['é'], BUN_INSTALL: ['<D>/bun-install'] };
  if (platform === 'win32') Object.assign(optional, { LOCALAPPDATA: ['<D>/local', 'relative'], USERPROFILE: [home, home], PATHEXT: ['.COM;.EXE;.CMD', ''] });
  for (const [name, values] of Object.entries(optional)) if (chance(0.45)) env[name] = pick(values);
  const claude = (env.CLAUDE_CONFIG_DIR || `${home}/.claude`).replace(/\/$/, '');
  const homes = [`${home}/.codex`, `${home}/.codex-it's`, `${home}/.codex-work`];
  const files = { '<D>/tmp': 'dir', '<D>/bin': 'dir', '<D>/elsewhere/keep.txt': 'Keep\n' };
  const codexHomes = homes.filter(() => chance(0.55));
  for (const codex of codexHomes) {
    const config = pick(CONFIGS) + (chance(0.5) ? pick(PLUGIN_SECTIONS) : '') + HOOKS.filter(() => chance(0.4)).join('');
    files[`${codex}/config.toml`] = chance(0.96) ? config : { link: '<D>/elsewhere/keep.txt' };
    for (const version of ['0.9.1', '0.15.8', '0.10.0', '1.0', '0.16.0']) if (chance(0.3)) files[`${codex}/plugins/cache/asb/asb-bridge/${version}/.mcp.json`] = pick([OLD_MCP, OLD_MCP, NEW_MCP, '{', 'null']);
    if (chance(0.3)) files[`${codex}/plugin-state/asb-bridge/history.sqlite`] = 'Synthetic\n';
    Object.assign(files, ownedState(`${codex}/skills/bridge`, skill('codex')));
  }
  if (chance(0.7)) { files[`${claude}/settings.json`] = '{}\n'; Object.assign(files, sessions(claude), ownedState(`${claude}/skills/bridge`, skill('claude'))); }
  const xdgConfig = `${env.XDG_CONFIG_HOME || `${home}/.config`}/opencode`;
  if (chance(0.5)) {
    files[`${xdgConfig}/opencode.json`] = '{}\n';
    Object.assign(files, ownedState(`${xdgConfig}/skills/bridge`, skill('opencode')), ownedState(`${xdgConfig}/plugins/asb-bridge`, {
      'index.js': ROOT_FILES['bridge/dist/opencode.js'], 'package.json': pretty({ name: 'asb-bridge', version: pick([VERSION, '0.11.2', 5, null]), type: 'module' }),
      'asb-bridge.json': pick([pretty({ schema: 1, claudeConfigDir: '<D>/claude' }), 'null', '{', '{"claudeConfigDir":5}']) }));
  }
  const agyFolder = `${home}/.local/share/asb-bridge/agy`;
  if (chance(0.75)) {
    files[`${home}/.gemini/config/hooks.json`] = chance(0.85) ? AGY_HOOKS : pick(['{', '{}']);
    const text = mcpText(agyFolder, 'agy.js');
    if (text !== undefined) files[`${home}/.gemini/config/mcp_config.json`] = text;
    if (chance(0.5)) Object.assign(files, ownedState(agyFolder, { 'agy.js': chance(0.5) ? ROOT_FILES['bridge/dist/agy.js'] : pick([bundle('agy', '0.11.2'), 'no version\n']) }));
    if (chance(0.4)) files['<D>/agy-list'] = pick(['asb-bridge  stdio  enabled  /usr/local/bin/bun\n', `asb-bridge  stdio  disabled  bun ${agyFolder}/agy.js\n`, 'asb-bridge  stdio  enabled  \n', 'x asb-bridge stdio enabled bun\n']);
  }
  const data = env.MINIMAX_PROFILE === 'work' ? `${home}/.minimax-work` : `${home}/.minimax`;
  const local = env.LOCALAPPDATA?.startsWith('<D>') ? env.LOCALAPPDATA : `${home}/AppData/Local`;
  const mcodeFolder = platform === 'win32' ? `${local}/asb/asb-bridge/mcode` : `${home}/.local/share/asb-bridge/mcode`;
  if (chance(0.75)) {
    files[`${data}/hooks.json`] = chance(0.85) ? hookTexts[platform] || hookTexts.linux : pick(['{', '{}']);
    const text = mcpText(mcodeFolder, 'mcode.js');
    if (text !== undefined) files[`${data}/mcp.json`] = text;
    if (chance(0.5)) Object.assign(files, ownedState(mcodeFolder, { 'mcode.js': chance(0.5) ? ROOT_FILES['bridge/dist/mcode.js'] : bundle('mcode', '0.12.0'), ...(platform === 'win32' ? { 'asb-console-input.ps1': 'param()\n' } : {}) }));
  }
  if (chance(0.4)) for (const name of ['asb-agy-mailbox', 'asb-mcode-mailbox']) if (chance(0.6)) files[`<D>/run/${name}`] = chance(0.8) ? 'private' : 'dir';
  const pi = env.PI_CODING_AGENT_DIR ? env.PI_CODING_AGENT_DIR.replace('~', home) : `${home}/.pi/agent`;
  if (chance(0.5)) {
    files[`${pi}/settings.json`] = '{}\n';
    Object.assign(files, ownedState(`${pi}/extensions/asb-bridge`, { 'index.js': chance(0.6) ? 'pi\n' : 'older\n', 'host.js': 'pi-host\n', 'package.json': pretty({ name: 'asb-bridge', version: pick([VERSION, '0.13.0', null]), type: 'module' }),
      'asb-bridge.json': pick([pretty({ schema: 1, claudeConfigDir: '<D>/claude', stateDir: '/s', bun: pick(['/nowhere/bun', 'bun', 5]) }), '{', pretty({ schema: 1 })]) }));
  }
  Object.assign(files, processes(homes));

  const configured = () => pick(codexHomes.length && chance(0.8) ? codexHomes : homes);
  function targets() {
    if (chance(0.12)) return ['--all'];
    const list = [];
    for (let i = 0; i < (chance(0.45) ? 1 : 0) + (chance(0.15) ? 1 : 0); i++) list.push(['--codex-home', configured()]);
    for (const name of ['--claude', '--opencode', '--agy', '--pi', '--mcode']) if (chance(0.3)) list.push([name]);
    if (chance(0.1)) list.push(['--opencode-config', pick(['<D>/oc', '<D>/new/oc', 'relative'])]);
    return list.sort(() => random() - 0.5).flat();
  }
  function command() {
    if (chance(0.05)) return pick([['help'], [''], ['status', '--force'], ['status', '--claude-home'], ['status', '--claude-home', 'relative'], ['install', '--codex-home'], ['install', '--codex-home', '--claude'], ['install', '--codex-home', ''],
      ['install', '--codex-home', 'relative'], ['install', '--codex-home', '<D>/x\n'], ['uninstall', '--json'], ['install', '--all', '--claude'], ['link-claude'], ['link-claude', '--all', '<D>/x'], ['link-claude', 'relative', '<D>/x'], []]);
    if (chance(0.38)) return ['status', ...(chance(0.75) ? ['--json'] : []), ...(chance(0.25) ? ['--claude-home', pick([claude, '<D>/elsewhere', '<D>/gone'])] : [])];
    return [chance(0.62) ? 'install' : 'uninstall', ...targets(), ...(chance(0.3) ? ['--force'] : [])];
  }
  const steps = [];
  for (let i = 0; i < 2 + Math.floor(random() * 2); i++) steps.push(command());
  if (chance(0.6)) steps.push(['status', '--json']);
  // 2.0.0 needs no Bun for an install, so a case without one has no such install.
  const needsBun = steps.some((args) => args[0] === 'install' && args.some((arg) => ['--all', '--codex-home', '--agy', '--pi', '--mcode'].includes(arg)));
  const programs = { codex: codexProgram, claude: () => program(versionBody(pick(VERSION_OUTPUTS))), opencode: opencodeProgram, agy: agyProgram, mcode: () => program(''), pi: () => program('') };
  for (const [name, make] of Object.entries(programs)) if (chance(0.88)) files[`<D>/bin/${name}${platform === 'win32' && name !== 'codex' && name !== 'claude' ? pick(['.exe', '']) : ''}`] = { text: make(), mode: chance(0.97) ? 0o755 : 0o644 };
  if (needsBun || chance(0.6)) for (const name of ['bun', 'bun.exe']) files[`<D>/bin/${name}`] = { text: program(versionBody('1.4.2\n')), mode: 0o755 };
  return { platform, env, files, steps };
}

const fill = (text, place) => text.replaceAll('<D>', place.D).replaceAll('<R>', place.R);
function writeState(files, place) {
  for (const [name, value] of Object.entries(files)) {
    const file = fill(name, place);
    // A link or a file that stands where another one needs a folder wins: the random states can disagree.
    try {
      if (value === 'dir' || value === 'private') { fs.mkdirSync(file, { recursive: true }); if (value === 'private') fs.chmodSync(file, 0o700); continue; }
      fs.mkdirSync(path.dirname(file), { recursive: true });
      if (typeof value === 'object' && value.link) { fs.symlinkSync(fill(value.link, place), file); continue; }
      const { text, mode } = typeof value === 'object' ? value : { text: value, mode: 0o644 };
      fs.writeFileSync(file, fill(text, place), { mode, flag: 'wx' });
    } catch (error) { if (!['EEXIST', 'ENOTDIR', 'ENOENT'].includes(error.code)) throw error; delete files[name]; }
  }
}

// The Windows joins write the folder of the case with `\\`, which JSON doubles.
const inJsonOfWindows = (folder) => folder.replaceAll('/', '\\\\');
function placeholders(text, place) {
  return text.replaceAll(place.D, '<D>').replaceAll(inJsonOfWindows(place.D), '<D>').replaceAll(place.R, '<R>').replaceAll(process.cwd(), '<CWD>').replace(/<D>\/bin\/bun(?:\.exe)?(?=["\s|]|$)/gm, '<BUN>')
    .replace(/(asb-bridge-(?:version|sessions)-)[A-Za-z0-9]{6}/g, '$1<X>');
}
// Each path below the folder of the case with its kind, mode, and content. `hashes` gets the hash of each real file with the one of its placeholder text.
function snapshot(place, hashes) {
  const tree = {};
  const texts = [];
  const walk = (folder) => {
    for (const name of fs.readdirSync(folder).sort()) {
      const file = path.join(folder, name), info = fs.lstatSync(file), key = placeholders(file, place), mode = (info.mode & 0o7777).toString(8);
      if (key === '<D>/calls') continue;
      if (info.isSymbolicLink()) tree[key] = `link ${placeholders(fs.readlinkSync(file), place)}`;
      else if (info.isDirectory()) { tree[key] = `dir ${mode}`; walk(file); }
      else {
        const bytes = fs.readFileSync(file), text = placeholders(bytes.toString(), place);
        hashes.set(sha(bytes), sha(text));
        texts.push([key, mode, text]);
      }
    }
  };
  walk(place.D);
  for (const [key, mode, text] of texts) tree[key] = `file ${mode} ${sha(hashed(text, hashes)).slice(0, 12)}`;
  return tree;
}
const hashed = (text, hashes) => text.replace(/[0-9a-f]{64}/g, (hash) => hashes.get(hash) || hash);
const treeChanges = (before, after) => ({ ...mapOf(Object.keys(before).filter((key) => !(key in after)).map((key) => [key, null])), ...mapOf(Object.entries(after).filter(([key, value]) => before[key] !== value)) });

// --- The decided differences of 2.0.0 (briefs/w3-3d.md). All else is exact.
const isBun = (command) => typeof command === 'string' && /(?:^|[\\/])bun(?:\.exe)?$/.test(command);
const readJson = (file) => { try { return JSON.parse(fs.readFileSync(file, 'utf8')); } catch { return null; } };
// 1. `bunOnAppServerPath` and its warning are only for a home whose installed plugin starts Bun.
function homeStartsBun(home) {
  let config = '';
  try { config = fs.readFileSync(path.join(home, 'config.toml'), 'utf8'); } catch { return false; }
  if (!config.split('\n').includes('[plugins."asb-bridge@asb"]')) return false;
  let versions = [];
  try { versions = fs.readdirSync(path.join(home, 'plugins/cache/asb/asb-bridge')).filter((name) => /^\d+\.\d+\.\d+$/.test(name)); } catch { return false; }
  const last = versions.sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).at(-1);
  const servers = last && readJson(path.join(home, 'plugins/cache/asb/asb-bridge', last, '.mcp.json'))?.mcpServers;
  return Object.values(servers || {}).some((server) => isBun(server.command));
}
// 2. `agy.bun` and `mcode.bun` are false only for an entry of 1.x that finds no Bun. An entry that this run made starts `asb`, whose copy is always there.
const entryStartsBun = (file, place) => {
  const command = readJson(file)?.mcpServers?.['asb-bridge']?.command;
  return isBun(command) && !command.startsWith(`${place.D}/bin/`);
};
function decided(step, args, place, env) {
  const home = `${place.D}/home`;
  if (args[0] === 'status' && args.includes('--json') && step.out.startsWith('{')) {
    const report = JSON.parse(step.out);
    for (const item of report.codex) if (!homeStartsBun(item.home)) item.bunOnAppServerPath = null;
    const data = `${home}/.minimax${env.MINIMAX_PROFILE === 'work' ? '-work' : ''}`;
    if (report.agy.detected) report.agy.bun ||= !entryStartsBun(`${home}/.gemini/config/mcp_config.json`, place);
    report.mcode.bun ||= !entryStartsBun(`${data}/mcp.json`, place);
    step.out = `${JSON.stringify(report)}\n`;
  }
  step.out = step.out.replace(/^(Codex (.+?): marketplace .*bun on app-server PATH=)(?:true|false)$/gm, (line, start, codex) => homeStartsBun(codex) ? line : `${start}null`);
  step.err = step.err.replace(/^Warning: (.+?): bun is missing from a running Codex.*\n/gm, (line, codex) => homeStartsBun(codex) ? line : '');
}

async function run(args, options, env, start = main, failed = 'ASB Bridge failed') {
  const saved = { ...process.env }, { log, error, warn } = console;
  for (const name of Object.keys(process.env)) delete process.env[name];
  Object.assign(process.env, env);
  const step = { code: 0, out: '', err: '' };
  console.log = (text) => { step.out += `${text}\n`; };
  console.error = console.warn = (text) => { step.err += `${text}\n`; };
  try { step.code = await start([...args], options); }
  catch (failure) { step.err += `${failed}: ${failure.message}\n`; step.code = 1; }
  finally {
    Object.assign(console, { log, error, warn });
    for (const name of Object.keys(process.env)) delete process.env[name];
    Object.assign(process.env, saved);
  }
  return step;
}

const temporary = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'asb-make-bridge-')));
async function play({ platform, env, files, steps }, index, { start, failed, R = path.join(temporary, 'package') } = {}) {
  const place = { D: path.join(temporary, `case-${index}`), R };
  fs.mkdirSync(place.D);
  writeState(files, place);
  const real = mapOf(Object.entries(env).map(([name, value]) => [name, fill(value, place)]));
  const hashes = new Map();
  let before = snapshot(place, hashes);
  const results = [];
  for (const args of steps) {
    const step = await run(args.map((arg) => fill(arg, place)), { sourceRoot: place.R, procRoot: `${place.D}/proc`, platform }, real, start, failed);
    decided(step, args, place, real);
    const after = snapshot(place, hashes);
    let calls = '';
    try { calls = fs.readFileSync(`${place.D}/calls`, 'utf8'); fs.rmSync(`${place.D}/calls`); } catch { /* No program ran. */ }
    const text = (value) => hashed(placeholders(value, place), hashes);
    results.push({ args, code: step.code, out: text(step.out), err: text(step.err), calls: text(calls).split('\n').slice(0, -1), tree: treeChanges(before, after) });
    before = after;
  }
  fs.rmSync(place.D, { recursive: true });
  return { platform, env, files, steps: results };
}

// --- `link-claude` with a fault at each of its file calls.
const KEY = `101.${'a'.repeat(64)}.key`;
const LINK_STATE = { '<D>/claude/sessions/101.json': { text: '{ "pid": 101, "sessionId": "synthetic-source" }\n', mode: 0o600 }, [`<D>/claude/sessions/${KEY}`]: { text: `{"peerToken":"${'b'.repeat(32)}"}\n`, mode: 0o600 },
  '<D>/claude/sessions/7.json': { text: '{"pid":7}\n', mode: 0o644 }, '<D>/shared/sessions/7.json': { text: '{"pid":7}\n', mode: 0o600 }, '<D>/shared/sessions/202.json': { text: '{"pid":202}\n', mode: 0o600 } };
const linkState = (changes = {}) => { const files = { ...LINK_STATE, ...changes }; for (const [name, value] of Object.entries(files)) if (value === null) delete files[name]; return files; };
const rowFile = (text, mode = 0o600) => ({ text, mode });
const LINK_STATES = [{}, { '<D>/shared/sessions/101.json': rowFile('{"pid":101}\n') }, { '<D>/shared/sessions/101.json': rowFile('{ "pid": 101, "sessionId": "synthetic-source" }\n') },
  ...[['settings.json', '{}'], ['.heartbeat', '{}'], ['303.json', '{'], ['303.json', '{}'], ['303.json', '{"pid":304}'], ['303.json', '{"pid":"303"}'], ['303.json', '{"pid":303.0}'], ['303.json', 'null'], ['303.json', '[]'], ['0303.json', '{"pid":303}'],
    ['9007199254740993.json', '{"pid":9007199254740993}'], ['9007199254740991.json', '{"pid":9007199254740991}'], [KEY.replace('101', '9'), '{"peerToken":["cccccccccccccccccccccccccccccccc"]}'], [KEY.replace('101', '9'), '{}'], [KEY.replace('101', '9'), '{"peerToken":{"toString":1,"valueOf":1}}'], [KEY.replace('101', '9'), `{"peerToken":"${'C'.repeat(32)}"}`],
    [KEY.replace('101', '9'), `{"peerToken":"${'c'.repeat(32)}"}${' '.repeat(4050)}`], [KEY.replace('101', '9'), `{"peerToken":"${'c'.repeat(32)}"}${' '.repeat(4051)}`], [KEY.replace('101', '9'), `{"peerToken":"${'c'.repeat(32)}"}${' '.repeat(4048)}`], ['303.json', `{"pid":303}${' '.repeat(262133)}`], ['303.json', `{"pid":303}${' '.repeat(262134)}`]]
    .flatMap(([name, text]) => ['claude', 'shared'].map((side) => ({ [`<D>/${side}/sessions/${name}`]: rowFile(text) }))),
  ...[0o666, 0o646, 0o602, 0o644].map((mode) => ({ '<D>/claude/sessions/101.json': rowFile('{"pid":101}\n', mode) })), ...[0o640, 0o620, 0o604].map((mode) => ({ [`<D>/claude/sessions/${KEY}`]: rowFile(`{"peerToken":"${'b'.repeat(32)}"}\n`, mode) })),
  { '<D>/claude/sessions/303.json': 'private' }, { '<D>/claude/sessions/303.json': { link: '<D>/shared/sessions/202.json' } }, { '<D>/shared/sessions/303.json': { link: '<D>/none' } }];
const LINK_ARGS = [['<D>/claude', '<D>/claude'], ['<D>/claude', '<D>/claude/sessions/nested'], ['<D>/claude/sessions/nested', '<D>/claude'], ['<D>/gone', '<D>/shared'], ['<D>/claude', '<D>/gone'], ['relative', '<D>/shared'], ['<D>/claude', '<D>/shared\n'], ['<D>/alias', '<D>/shared'], ['<D>/claude/', '<D>/x/../shared']];
const LINK_MODES = [['<D>/claude', 0o755], ['<D>/claude', 0o770], ['<D>/claude', 0o707], ['<D>/shared', 0o777], ['<D>/claude/sessions', 0o755], ['<D>/shared/sessions', 0o701], ['<D>', 0o770], ['<D>', 0o1777]];
const LINK_LINKS = ['<D>/shared/sessions', '../shared/sessions', '<D>/claude', '<D>/none'];
// What another program does just before a file call. `fail` is the call itself.
const ACTIONS = { fail: () => { throw new Error('Synthetic failure'); },
  sourceRow: (place) => ['claude/sessions', ...holders(place)].forEach((folder) => tryWrite(`${place.D}/${folder}/101.json`, '{"pid":101,"changed":true}\n')),
  sharedCopy: (place) => tryWrite(`${place.D}/shared/sessions/101.json`, '{"pid":101,"changed":true}\n'),
  sharedNew: (place) => { if (!fs.existsSync(`${place.D}/shared/sessions/101.json`)) fs.writeFileSync(`${place.D}/shared/sessions/101.json`, '{"pid":101,"other":true}\n', { mode: 0o600 }); },
  sourceFolder: (place) => { try { fs.mkdirSync(`${place.D}/claude/sessions`, { mode: 0o700 }); } catch { /* It is there. */ } },
  sourceLink: (place) => { if (fs.lstatSync(`${place.D}/claude/sessions`, { throwIfNoEntry: false })?.isSymbolicLink()) { fs.unlinkSync(`${place.D}/claude/sessions`); fs.mkdirSync(`${place.D}/claude/sessions`, { mode: 0o700 }); } },
  sharedMode: (place) => fs.chmodSync(`${place.D}/shared/sessions`, 0o750),
  otherShared: (place) => { if (!fs.existsSync(`${place.D}/moved`)) { fs.renameSync(`${place.D}/shared/sessions`, `${place.D}/moved`); fs.mkdirSync(`${place.D}/shared/sessions`, { mode: 0o700 }); } } };
const holders = (place) => fs.readdirSync(`${place.D}/claude`).filter((name) => name.startsWith('.asb-bridge-sessions-')).map((name) => `claude/${name}/sessions`);
const tryWrite = (file, text) => { if (fs.existsSync(file)) fs.writeFileSync(file, text); };

let fault = null;
function count() {
  if (!fault || new Error().stack.includes('asb-package.mjs')) return;
  const acts = fault.at[++fault.calls];
  if (acts) ACTIONS[acts](fault.place);
}
for (const name of ['lstat', 'readdir', 'open', 'mkdtemp', 'rename', 'symlink', 'readlink', 'unlink', 'rmdir']) {
  const real = fs.promises[name];
  fs.promises[name] = async (...args) => {
    count();
    const result = await real(...args);
    if (name === 'open' && fault) {
      const write = result.writeFile.bind(result);
      result.writeFile = async (bytes) => { count(); return write(bytes); };
    }
    return result;
  };
}
syncBuiltinESMExports();

let linkCount = 0;
const LINK_USUAL_ARGS = ['<D>/claude', '<D>/shared'];
async function playLink({ files = linkState(), args = LINK_USUAL_ARGS, modes = [], at = {} }) {
  const place = { D: path.join(temporary, `link-${linkCount++}`), R: path.join(temporary, 'package') };
  fs.mkdirSync(place.D, { mode: 0o700 });
  const folders = { '<D>/claude': 'private', '<D>/shared': 'private', '<D>/claude/sessions': 'private', '<D>/shared/sessions': 'private' };
  if (files['<D>/claude/sessions']) delete folders['<D>/claude/sessions'];
  writeState({ ...folders, ...files }, place);
  for (const [file, mode] of modes) fs.chmodSync(fill(file, place), mode);
  const hashes = new Map(), before = snapshot(place, hashes);
  let result, error = null;
  fault = { place, at, calls: 0 };
  try { result = await linkClaudeRegistry(...args.map((arg) => fill(arg, place))); } catch (failure) { error = placeholders(failure.message, place); }
  const { calls } = fault;
  fault = null;
  for (const [file, mode] of modes) if ((mode & 0o700) !== 0o700) fs.chmodSync(fill(file, place), 0o700);
  const text = result && placeholders(JSON.stringify(result), place);
  const tree = treeChanges(before, snapshot(place, hashes));
  fs.rmSync(place.D, { recursive: true });
  // What is missing has the usual value.
  const isUsual = (value, usual) => JSON.stringify(value) === JSON.stringify(usual);
  return { ...(isUsual(files, linkState()) ? {} : { files }), ...(isUsual(args, LINK_USUAL_ARGS) ? {} : { args }), ...(modes.length ? { modes } : {}), at, calls, error, result: text ? JSON.parse(text) : null, tree };
}

writeState(mapOf(Object.entries(ROOT_FILES).map(([file, text]) => [`<R>/${file}`, text])), { D: '', R: path.join(temporary, 'package') });
const links = [];
for (const changes of LINK_STATES) links.push(await playLink({ files: linkState(changes) }));
for (const args of LINK_ARGS) links.push(await playLink({ args, files: args[0].endsWith('alias') ? linkState({ '<D>/alias': { link: '<D>/claude' } }) : linkState() }));
for (const mode of LINK_MODES) links.push(await playLink({ modes: [mode] }));
const linked = (link) => ({ '<D>/claude/sessions': { link }, '<D>/shared/sessions/202.json': LINK_STATE['<D>/shared/sessions/202.json'] });
for (const link of LINK_LINKS) links.push(await playLink({ files: linked(link) }));
const total = (await playLink({})).calls;
for (let call = 1; call <= total; call++) for (const action of Object.keys(ACTIONS)) links.push(await playLink({ at: { [call]: action } }));
// A second fault in the way back, after each step that changed something.
for (let first = 1; first <= total; first++) {
  const { calls } = links.find((link) => link.at[first] === 'fail');
  for (let second = first + 1; second <= calls; second++) links.push(await playLink({ at: { [first]: 'fail', [second]: pick(Object.keys(ACTIONS)) } }));
}

const cases = [];
for (let i = 0; i < COUNT; i++) cases.push(await play(randomCase(), i));

// --- The move from the old plugin (`bridge/scripts/migrate-from-claude-uds-bridge.mjs`). It uses the package of its own file, so it runs from a copy.
const SERVER = 'bridge/dist/server.js';
const RUNTIME = ['.agents/plugins/marketplace.json', SERVER, 'bridge/agent-skills/codex/bridge/SKILL.md', 'bridge/agent-skills/codex/bridge/agents/openai.yaml', 'bridge/agent-skills/claude/bridge/SKILL.md'];
const OLD_PLUGIN = pickable('[plugins."claude-uds-bridge@leonkohli"]\nenabled = true\n', '  [plugins."claude-uds-bridge@leonkohli"] # note\nenabled = true\n', "[plugins.'claude-uds-bridge@leonkohli']\nenabled = true\n",
  '[plugins."claude-uds-bridge@other"]\nenabled = true\n', '# [plugins."claude-uds-bridge@leonkohli"]\n');
const OLD_MARKETPLACE = pickable('[marketplaces.leonkohli]\nsource = "/old"\n', '\t[marketplaces.leonkohli]  #x\r\nsource = "/old"\n', 'a = 1\u2028[marketplaces.leonkohli]\u2029', '[marketplaces.leonkohli] x\n', '[marketplaces.leonkohli2]\n', '[ marketplaces.leonkohli ]\n');
const PROCESSES = ['  201 /usr/lib/chatgpt/ChatGPT --no-sandbox', '  202 /opt/codex/bin/codex app-server --stdio', '203 codex', '  204 /usr/bin/node /opt/codex/bin/codex.js resume', '205 node --flag x/codex', '  206 bun /synthetic/claude-uds-bridge/dist/hook.js --receive task',
  '207 any --receive /claude-uds-bridge/x/dist/hook.js', '208 \u00a0codex\ufeffexec', '209 codex a\u2028b', '210 codex \r'];
const OTHER_PROCESSES = ['  101 /usr/bin/sleep 1', '102 node /synthetic/migrate-from-claude-uds-bridge.mjs --codex-home /synthetic/.codex', '103 bun /synthetic/asb-bridge/dist/hook.js --receive task', '104 /usr/bin/echo codex app-server', '105 python codex.js', '106 codex.js', '107', '', 'x codex',
  '108 bun --receive /claude-uds-bridge/dist/hook.js.map', '109 /usr/lib/chatgpt/ChatGPT2', '110x codex', '111 \u0085codex'];
function pickable(first, ...others) { return () => chance(0.7) ? first : pick(others); }

function randomMigration() {
  const home = '<D>/home';
  const env = { HOME: home, XDG_RUNTIME_DIR: '<D>/run', XDG_CONFIG_HOME: '<D>/config', XDG_STATE_HOME: '<D>/state', XDG_DATA_HOME: '<D>/data', XDG_CACHE_HOME: '<D>/cache', PATH: '<D>/bin', T: '<D>', R: '<R>' };
  if (chance(0.5)) env.CLAUDE_CONFIG_DIR = pick(['<D>/claude', '<D>/claude/', '', chance(0.3) ? 'relative' : '<D>/claude']);
  const claude = (env.CLAUDE_CONFIG_DIR || `${home}/.claude`).replace(/\/$/, '');
  const files = { '<D>/bin': 'dir', '<D>/proc': 'dir', '<D>/elsewhere/keep.txt': 'Keep\n', [home]: 'dir' };
  const rare = (value) => { if (chance(0.03)) Object.assign(files, value); };
  // Most homes have a good state, so that many cases reach the installs.
  const skillState = (directory, name) => chance(0.85) ? (chance(0.7) ? {} : owned(directory, skill(name))) : ownedState(directory, skill(name));
  const homes = ['.codex', '.codex-personal', '.codex-Z', '.codex-é', '.codex-', '.codexx', '.codex-🎉', '.codex-\uff5e'].map((name) => `${home}/${name}`);
  const used = homes.filter((_, index) => chance(index < 2 ? 0.7 : 0.15));
  for (const codex of used) {
    rare({ [`${codex}/config.toml`]: { link: '<D>/elsewhere/keep.txt' } });
    rare({ [`${codex}/config.toml`]: 'dir' });
    if (chance(0.9)) files[`${codex}/config.toml`] ??= '# Synthetic\n' + (chance(0.6) ? OLD_PLUGIN() : '') + (chance(0.6) ? OLD_MARKETPLACE() : '') + (chance(0.2) ? '[marketplaces.asb]\nsource = "/old/asb"\n' : '');
    else files[codex] = 'dir';
    const [old, next] = [`${codex}/plugin-state/claude-uds-bridge`, `${codex}/plugin-state/asb-bridge`];
    if (chance(0.5)) files[old] = pick(['dir', 'private']);
    if (files[old] && chance(0.8)) files[`${old}/task.sqlite`] = 'Synthetic history\n';
    if (files[old] && chance(0.3)) files[`${old}/deep/er/note.txt`] = 'Synthetic note\n';
    if (chance(0.2)) files[next] = 'dir';
    rare({ [`${next}/keep.sqlite`]: 'Synthetic new history\n' });
    rare({ [`${old}/link`]: { link: '<D>/elsewhere/keep.txt' } });
    rare({ [`${old}/deep/link`]: { link: '<D>/none' } });
    rare({ [next]: { link: '<D>/elsewhere' } });
    rare({ [next]: 'a file\n' });
    rare({ [`${codex}/plugins/cache/asb`]: { link: '<D>/elsewhere' } });
    rare({ [`${codex}/plugins/marketplaces`]: 'a file\n' });
    rare({ [`${codex}/plugins/cache/leonkohli/claude-uds-bridge`]: { link: '<D>/none' } });
    rare({ [`${codex}/skills`]: { link: '<D>/elsewhere' } });
    Object.assign(files, skillState(`${codex}/skills/bridge`, 'codex'));
  }
  if (!claude.startsWith('relative')) {
    rare({ [claude]: 'a file\n' });
    Object.assign(files, skillState(`${claude}/skills/bridge`, 'claude'));
  }
  const some = (list, count) => list.filter(() => chance(count / list.length));
  files['<D>/ps'] = `  PID COMMAND\n${[...some(OTHER_PROCESSES, 3), ...(chance(0.12) ? some(PROCESSES, 2) : [])].join('\n')}\n`;
  const ps = chance(0.94) ? `[ "$*" = '-eo pid,args' ] || exit 3\n/usr/bin/cat "$T/ps"\n` : pick(['exit 1\n', '/usr/bin/cat "$T/ps"; exit 1\n', '/usr/bin/head -c 1048577 /dev/zero\n', '/usr/bin/head -c 1048576 /dev/zero\n']);
  const CALLS = ['plugin remove claude-uds-bridge@leonkohli', 'plugin marketplace remove leonkohli', 'plugin add asb-bridge@asb', 'plugin marketplace add <R>'];
  // Some failures are gone at the next run.
  const fail = chance(0.3) ? `if [ "$*" = '${pick(CALLS)}' ]${chance(0.7) ? ' && [ -f "$T/fails" ]' : ''}; then /usr/bin/rm -f "$T/fails"; printf '%s\\n' '${pick(REASONS)}' >&2; exit 1; fi\n` : '';
  files['<D>/fails'] = 'yes\n';
  const removes = chance(0.93) ? `if [ "$*" = '${CALLS[0]}' ]; then /usr/bin/sed -i '/claude-uds-bridge@leonkohli/,/^enabled/d' "$CODEX_HOME/config.toml"; fi
if [ "$*" = '${CALLS[1]}' ]; then /usr/bin/sed -i '/marketplaces.leonkohli\\]/,/^source/d' "$CODEX_HOME/config.toml"; fi\n` : '';
  const programs = { ps: `#!/bin/sh\n${ps}`, bun: program(''), codex: program(versionBody('2.1.224\n') + fail + removes + (chance(0.5) ? PLUGIN_ADD : '')) };
  // 2.0.0 needs no Bun, so each case has one.
  for (const [name, text] of Object.entries(programs)) if (name === 'bun' || chance(0.97)) files[`<D>/bin/${name}`] = { text, mode: 0o755 };
  const flags = () => {
    if (chance(0.06)) return pick([['--force'], ['--codex-home'], ['--codex-home', ''], ['--codex-home', 'relative'], ['--codex-home', '<D>/x\n'], ['--codex-home', '--apply'], ['--all'], ['--apply', '--codex-home'], ['']]);
    const named = chance(0.3) ? some([...homes.slice(0, 3), `${homes[0]}/`, `${homes[1]}/../.codex`, '<D>/gone'], 2).flatMap((codex) => ['--codex-home', codex]) : [];
    return chance(0.85) ? pick([['--apply', ...named], [...named, '--apply']]) : named;
  };
  const missing = chance(0.06) ? pick(RUNTIME) : null;
  return { platform: 'linux', env, files, missing, steps: Array.from({ length: 1 + Math.floor(random() * 3) }, flags) };
}

// A package for each missing file: `[folder, main]`.
const packages = new Map();
async function packageWithout(missing) {
  if (!packages.has(missing)) {
    const R = path.join(temporary, `migration-package-${packages.size}`);
    for (const folder of ['scripts', 'src', 'bridge/scripts', 'package.json']) fs.cpSync(path.join(BASE, folder), path.join(R, folder), { recursive: true });
    writeState(mapOf(Object.entries(ROOT_FILES).filter(([file]) => file !== missing).map(([file, text]) => [`<R>/${file}`, text])), { D: '', R });
    packages.set(missing, [R, (await import(pathToFileURL(path.join(R, 'bridge/scripts/migrate-from-claude-uds-bridge.mjs')))).main]);
  }
  return packages.get(missing);
}
const migrations = [];
for (const name of ['HOME', 'XDG_RUNTIME_DIR', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME']) if (!randomMigration().env[name]?.startsWith('<D>/')) throw new Error(`No made-up ${name}.`);
for (let i = 0; i < MIGRATIONS; i++) {
  const { missing, ...migration } = randomMigration();
  const [R, start] = await packageWithout(missing);
  const result = await play(migration, `migration-${i}`, { start, failed: 'ASB Bridge migration failed', R });
  // The program of the plugin is `asb`.
  const own = (text) => text.replaceAll(SERVER, 'bridge/bin/asb');
  for (const step of result.steps) step.err = own(step.err);
  migrations.push({ ...result, missing: missing && own(missing) });
}
fs.rmSync(temporary, { recursive: true });

const debugPaths = [...DEBUG_PATHS, 'a:b=c d\n\na\nB = \t x y \u00a0\nconfig\r', 'state:\r\nx\u2028y z\n', '1config: a\nconstructor: b\n', 'config\r/x\r\n', 'k \r'].map((text) => [text, Object.entries(parseDebugPaths(text))]);
// A long text is in `texts` one time, and its number is in its place; a call has the number of its environment names.
const texts = new Map();
const numberOf = (text) => texts.get(text) ?? (texts.set(text, texts.size), texts.size - 1);
const short = (text) => text.length > 80 ? { text: numberOf(text) } : text;
for (const { files, steps } of [...cases, ...migrations]) {
  for (const [name, value] of Object.entries(files)) {
    if (typeof value === 'string') files[name] = short(value);
    else if (typeof value.text === 'string') value.text = numberOf(value.text);
  }
  for (const step of steps) step.calls = step.calls.map((call) => { const [line, names] = call.split(' env='); return [line, numberOf(names)]; });
}
process.stdout.write(`${JSON.stringify({ texts: [...texts.keys()], root: ROOT_FILES, linkState: linkState(), debugPaths, links, cases, migrations })}\n`);
