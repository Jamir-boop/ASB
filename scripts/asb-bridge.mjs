import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { constants } from 'node:fs';
import { lstat, mkdir, mkdtemp, open, readFile, readdir, readlink, rename, rm, rmdir, stat, symlink, unlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { findBun, findExecutable as executable, piBridgeStateDir, stripWindowsVerbatimPath } from '../src/platform-paths.mjs';
import { piAgentDir } from '../src/pi-data.mjs';
import { contents, safeParents } from './asb-package.mjs';
import { agyHome, agyHooksFile, agyHookStatus } from '../src/agy-hook.mjs';
import { agyMailboxDir, privateAgyMailbox } from '../src/agy-mailbox.mjs';
import { mcodeDataDir } from '../src/mcode-data.mjs';
import { changeMcodeMcp, mcodeHooksFile, mcodeHookStatus, mcodeMcpStatus } from '../src/mcode-hook.mjs';
import { mcodeMailboxDir } from '../src/mcode-mailbox.mjs';
// The tests and the Windows checks use the PATH search by this name.
export { executable };

export const ROOT = path.resolve(fileURLToPath(new URL('..', import.meta.url)));
// The next steps of what an install changed. The last line has the words of bridge/README.md.
export function nextSteps({ codex = false, claude = false, opencode = false } = {}) {
  const guide = codex && claude ? 'Use $bridge in Codex and /bridge in Claude Code when you want the usage guide.'
    : codex ? 'Use $bridge in Codex when you want the usage guide.'
      : claude ? 'Use /bridge in Claude Code when you want the usage guide.' : null;
  return [codex ? 'Next: open Codex, go to Plugins > ASB Bridge, and trust both hooks. Then restart Codex.' : null,
    opencode ? 'OpenCode loads the plugin by itself. A session shows to other agents after it runs a turn.' : null,
    guide, 'After an ASB upgrade, run the install command again with the same targets.'].filter(Boolean).join('\n');
}
const USAGE = 'Use: asb bridge status [--json] [--claude-home <path> ...]\n     asb bridge install (--all | --codex-home <path> ... | --claude | --opencode | --agy | --pi | --mcode) [--opencode-config <path>] [--force]\n     asb bridge uninstall (--all | --codex-home <path> ... | --claude | --opencode | --agy | --pi | --mcode) [--opencode-config <path>] [--force]\n     asb bridge link-claude <profile-home> <shared-home>';
const RECORD = '.asb-bridge.json';
const OLD_PLUGIN = 'claude-uds-bridge@leonkohli';
const OLD_WARNING = 'the old claude-uds-bridge plugin is installed here; run bridge/scripts/migrate-from-claude-uds-bridge.mjs first';
const digest = (bytes) => createHash('sha256').update(bytes).digest('hex');
const defaultClaudeHome = () => process.env.CLAUDE_CONFIG_DIR || path.join(os.homedir(), '.claude');
const safeRelativeFile = (name) => name !== RECORD && name.split('/').every((part) => /^[A-Za-z0-9._-]+$/.test(part) && part !== '.' && part !== '..');

function absolute(value) {
  if (typeof value !== 'string' || !path.isAbsolute(value) || /[\x00-\x1f\x7f]/.test(value)) throw new Error('Bridge paths must be absolute and have no control characters.');
  return path.resolve(value);
}
async function info(file) {
  try { return await lstat(file); }
  catch (error) { if (error.code === 'ENOENT') return null; throw error; }
}
const sameFile = (left, right) => left && right && left.dev === right.dev && left.ino === right.ino;
async function registryDirectory(directory, privateMode = true) {
  const entry = await info(directory);
  if (!entry?.isDirectory() || entry.uid !== process.getuid?.() || (privateMode ? (entry.mode & 0o777) !== 0o700 : (entry.mode & 0o002))) {
    throw new Error(`Registry directory must be ${privateMode ? 'private (0700), ' : ''}owned by the current user, and not linked: ${directory}`);
  }
  return entry;
}
async function registryParents(file) {
  await safeParents(file);
  for (let directory = path.dirname(file); directory !== path.dirname(directory); directory = path.dirname(directory)) {
    const entry = await info(directory);
    if (entry && (![0, process.getuid?.()].includes(entry.uid) || ((entry.mode & (directory === path.dirname(file) ? 0o002 : 0o022)) && !(entry.uid === 0 && (entry.mode & 0o1000))))) {
      throw new Error(`Unsafe registry parent: ${directory}`);
    }
  }
}
async function registryFiles(directory) {
  await registryDirectory(directory);
  const files = new Map();
  for (const name of (await readdir(directory)).sort()) {
    const key = /^[1-9][0-9]*\.[a-f0-9]{64}\.key$/.test(name);
    if (!key && !/^[1-9][0-9]*\.json$/.test(name)) throw new Error(`Unsupported registry entry: ${path.join(directory, name)}`);
    const file = path.join(directory, name), handle = await open(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    try {
      const entry = await handle.stat();
      if (!entry.isFile() || entry.uid !== process.getuid?.() || entry.nlink !== 1 || (entry.mode & (key ? 0o077 : 0o002)) || entry.size > (key ? 4096 : 256 * 1024)) throw new Error(`Unsafe registry file: ${file}`);
      const bytes = await handle.readFile(), after = await handle.stat();
      if (!sameFile(entry, await info(file)) || entry.size !== after.size || entry.mtimeMs !== after.mtimeMs || entry.ctimeMs !== after.ctimeMs) throw new Error(`Registry changed during setup: ${directory}`);
      let row;
      try { row = JSON.parse(bytes); } catch { throw new Error(`Invalid registry JSON: ${file}`); }
      if (key ? !/^[a-f0-9]{32}$/.test(row?.peerToken) : !Number.isSafeInteger(row?.pid) || name !== `${row.pid}.json`) throw new Error(`Invalid registry entry: ${file}`);
      files.set(name, { bytes, entry });
    } finally { await handle.close(); }
  }
  return files;
}
function sameRegistry(left, right) {
  return left.size === right.size && [...left].every(([name, value]) => {
    const other = right.get(name);
    return other && sameFile(value.entry, other.entry) && value.entry.mtimeMs === other.entry.mtimeMs && value.entry.ctimeMs === other.entry.ctimeMs && value.bytes.equals(other.bytes);
  });
}
export async function linkClaudeRegistry(home, sharedHome, { platform = process.platform } = {}) {
  if (platform === 'win32') throw new Error('Linking Claude session folders is not supported on Windows.');
  home = absolute(home); sharedHome = absolute(sharedHome);
  const source = path.join(home, 'sessions'), target = path.join(sharedHome, 'sessions');
  if (source === target || source.startsWith(`${target}${path.sep}`) || target.startsWith(`${source}${path.sep}`)) throw new Error('Registry paths must be separate and must not contain each other.');
  for (const file of [source, target]) await registryParents(file);
  for (const directory of [home, sharedHome]) await registryDirectory(directory, false);
  const targetDirectory = await registryDirectory(target), sourceDirectory = await info(source);
  if (sourceDirectory?.isSymbolicLink()) {
    if (sourceDirectory.uid !== process.getuid?.() || path.resolve(home, await readlink(source)) !== target) throw new Error(`Registry link has another target: ${source}`);
    await registryFiles(target);
    return { home, registry: target, backup: null, linked: false };
  }
  await registryDirectory(source);
  const original = await registryFiles(source), destination = await registryFiles(target), copied = new Map();
  for (const [name, value] of original) {
    if (destination.has(name) && !value.bytes.equals(destination.get(name).bytes)) throw new Error(`Conflicting registry file: ${name}`);
  }
  let holder, backup, moved = false, link;
  try {
    for (const [name, value] of original) {
      if (destination.has(name)) continue;
      const handle = await open(path.join(target, name), constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o600);
      try {
        const entry = await handle.stat();
        copied.set(name, { ...value, entry });
        await handle.writeFile(value.bytes);
      } finally { await handle.close(); }
    }
    if (!sameRegistry(original, await registryFiles(source))) throw new Error(`Registry changed during setup: ${source}`);
    if (!sameFile(sourceDirectory, await info(source)) || !sameFile(targetDirectory, await registryDirectory(target))) throw new Error('Registry directory changed during setup.');
    holder = await mkdtemp(path.join(home, '.asb-bridge-sessions-'));
    backup = path.join(holder, 'sessions');
    await rename(source, backup); moved = true;
    if (!sameFile(sourceDirectory, await info(backup)) || !sameRegistry(original, await registryFiles(backup))) throw new Error(`Registry changed during setup: ${backup}`);
    const merged = await registryFiles(target);
    if ([...original].some(([name, value]) => !merged.get(name)?.bytes.equals(value.bytes))) throw new Error(`Shared registry changed during setup: ${target}`);
    await symlink(target, source, 'dir');
    link = await info(source);
    if (!sameRegistry(original, await registryFiles(backup))) throw new Error(`Registry changed during setup: ${backup}`);
    if (!link?.isSymbolicLink() || !sameFile(link, await info(source)) || await readlink(source) !== target || !sameFile(targetDirectory, await registryDirectory(target))) throw new Error('Registry link changed during setup.');
    return { home, registry: target, backup, linked: true };
  } catch (error) {
    const retained = [];
    if (moved) {
      try {
        if (link && sameFile(link, await info(source)) && (await info(source))?.isSymbolicLink() && await readlink(source) === target) await unlink(source);
        if (await info(source)) throw new Error('The source path was created by another process.');
        if (!sameFile(sourceDirectory, await info(backup))) throw new Error('The backup directory changed.');
        await rename(backup, source); moved = false;
      } catch { retained.push(`Original registry backup kept at ${backup}.`); }
    }
    if (!moved && sameFile(targetDirectory, await info(target))) {
      for (const [name, value] of copied) {
        const file = path.join(target, name);
        try {
          if (!sameFile(value.entry, await info(file)) || !(await contents(file))?.equals(value.bytes) || !sameFile(value.entry, await info(file))) throw new Error('Copied file changed.');
          await unlink(file);
        } catch (cleanupError) { if (cleanupError.code !== 'ENOENT') retained.push(`Shared registry file kept at ${file}.`); }
      }
    }
    if (holder && !moved) {
      try { await rmdir(holder); } catch { retained.push(`Backup folder kept at ${holder}.`); }
    }
    throw new Error(`${error.message}${retained.length ? ` ${retained.join(' ')}` : ''}`, { cause: error });
  }
}
async function treeFiles(root, prefix = '') {
  const files = [];
  for (const entry of await readdir(path.join(root, prefix), { withFileTypes: true })) {
    const file = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) files.push(...await treeFiles(root, file));
    else files.push(file);
  }
  return files.sort();
}
export async function skillState(directory) {
  const entry = await info(directory);
  if (!entry) return 'missing';
  if (!entry.isDirectory()) return 'foreign';
  let record;
  try { record = JSON.parse(await contents(path.join(directory, RECORD))); }
  catch { return 'foreign'; }
  if (record?.owner !== 'asb-bridge' || !record.files || typeof record.files !== 'object' || Array.isArray(record.files)
    || !Object.keys(record.files).length || Object.entries(record.files).some(([file, hash]) => !safeRelativeFile(file) || typeof hash !== 'string' || !/^[a-f0-9]{64}$/.test(hash))) return 'foreign';
  try {
    if (JSON.stringify((await treeFiles(directory)).filter((file) => file !== RECORD)) !== JSON.stringify(Object.keys(record.files).sort())) return 'modified';
    for (const [file, hash] of Object.entries(record.files)) {
      if (digest(await contents(path.join(directory, file))) !== hash) return 'modified';
    }
  } catch { return 'modified'; }
  return 'ok';
}
async function checkSkill(directory, force) {
  await safeParents(path.join(directory, RECORD));
  const state = await skillState(directory);
  if (!force && !['ok', 'missing'].includes(state)) throw new Error(`ASB will not change a ${state} bridge skill: ${directory}. Use --force to replace it.`);
  return state;
}
async function skillFiles(source) {
  const files = await treeFiles(source);
  const bytes = new Map();
  for (const file of files) {
    if (!safeRelativeFile(file)) throw new Error(`Invalid bridge skill file: ${file}`);
    await safeParents(path.join(source, file));
    bytes.set(file, await contents(path.join(source, file)));
    if (!bytes.get(file)) throw new Error(`Missing bridge skill file: ${file}`);
  }
  if (!bytes.size) throw new Error(`Missing bridge skill files: ${source}`);
  return bytes;
}
async function skillCurrent(directory, sourceDirectory) {
  try {
    if (await skillState(directory) !== 'ok') return null;
    const record = JSON.parse(await contents(path.join(directory, RECORD)));
    const files = await skillFiles(sourceDirectory);
    return files.size === Object.keys(record.files).length
      && [...files].every(([file, bytes]) => record.files[file] === digest(bytes));
  } catch { return null; }
}
function skillText(item, target) {
  if (item.skillCurrent === true) return `${item.skill} (current)`;
  if (item.skillCurrent === false) return `${item.skill} (out of date: run asb bridge install ${target})`;
  return item.skill;
}
async function copySkill(bytes, directory, force) {
  await checkSkill(directory, force);
  await rm(directory, { recursive: true, force: true });
  await mkdir(directory, { recursive: true });
  for (const [file, value] of bytes) {
    await mkdir(path.dirname(path.join(directory, file)), { recursive: true });
    await writeFile(path.join(directory, file), value, { flag: 'wx' });
  }
  await writeFile(path.join(directory, RECORD), `${JSON.stringify({ owner: 'asb-bridge', files: Object.fromEntries([...bytes].map(([file, value]) => [file, digest(value)])) }, null, 2)}\n`, { flag: 'wx', mode: 0o600 });
}
async function checkRoot(sourceRoot) {
  const root = absolute(sourceRoot);
  for (const file of ['.agents/plugins/marketplace.json', 'bridge/dist/server.js', 'bridge/dist/opencode.js', 'bridge/agent-skills/opencode/bridge/SKILL.md']) {
    if (!(await contents(path.join(root, file)))) throw new Error(`Missing ASB Bridge runtime file: ${file}`);
  }
  return root;
}
// Windows runs a .cmd or .bat file only through cmd.exe, which expands % and ! and splits at & | < > even in quotes.
export function commandLine(file, args, platform = process.platform) {
  if (platform !== 'win32' || !/\.(?:cmd|bat)$/i.test(file)) return { command: file, args, options: {} };
  const parts = [file, ...args];
  if (parts.some((part) => /["%^&|<>!\r\n]/.test(part))) throw new Error('This path cannot go to codex.cmd safely.');
  // /s removes only the outer pair of quotes, so each part keeps its own quotes.
  return { command: 'cmd.exe', args: ['/d', '/s', '/c', `"${parts.map((part) => `"${part}"`).join(' ')}"`], options: { windowsVerbatimArguments: true } };
}
// The files it found, by name.
export async function checkDependencies(names = ['bun', 'codex']) {
  const found = {};
  for (const name of names) {
    found[name] = await executable(name);
    if (!found[name]) throw new Error(`ASB Bridge needs ${name} on PATH.`);
  }
  return found;
}
export async function codexBunOnPath(home, options = {}) {
  if ((options.platform || process.platform) !== 'linux') return null;
  home = absolute(home);
  const procRoot = options.procRoot || '/proc';
  let processes;
  try { processes = await readdir(procRoot); }
  catch { return null; }
  let found = false, unknown = false;
  for (const pid of processes.filter((name) => /^\d+$/.test(name)).sort()) {
    const directory = path.join(procRoot, pid);
    let argv;
    try { argv = (await readFile(path.join(directory, 'cmdline'), 'utf8')).split('\0'); }
    catch { continue; }
    if (path.basename(argv[0]) !== 'codex' || !argv.slice(1).includes('app-server')) continue;
    const env = {};
    try {
      for (const field of (await readFile(path.join(directory, 'environ'), 'utf8')).split('\0')) {
        const key = field.slice(0, field.indexOf('='));
        if (['HOME', 'CODEX_HOME', 'PATH'].includes(key)) env[key] = field.slice(key.length + 1);
      }
    } catch { unknown = true; continue; }
    const processHome = env.CODEX_HOME || (path.isAbsolute(env.HOME || '') ? path.join(env.HOME, '.codex') : null);
    if (!processHome || !path.isAbsolute(processHome)) { unknown = true; continue; }
    if (path.resolve(processHome) !== home) continue;
    found = true;
    if (env.PATH === undefined) { unknown = true; continue; }
    let cwd = '/';
    try {
      if (env.PATH.split(path.delimiter).some((part) => !path.isAbsolute(part))) {
        cwd = await readlink(path.join(directory, 'cwd'));
        if (!path.isAbsolute(cwd)) { unknown = true; continue; }
      }
      if (!(await executable('bun', { platform: 'linux', searchPath: env.PATH, cwd }))) return false;
    } catch { unknown = true; }
  }
  return found && !unknown ? true : null;
}
function warnBun(home) {
  console.warn(`Warning: ${home}: bun is missing from a running Codex app-server PATH. Codex cannot start or resume tasks. Run asb bridge uninstall --codex-home '${home.replaceAll("'", "'\\''")}', then make bun visible to desktop apps and restart Codex.`);
}
// file: the codex that checkDependencies found; Windows needs it to see a codex.cmd.
export function runCodex(home, args, file = 'codex') {
  const run = commandLine(file, args);
  try { return execFileSync(run.command, run.args, { ...run.options, env: { ...process.env, CODEX_HOME: absolute(home) }, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }); }
  catch (error) {
    const reason = String(error.stderr || '').trim().split(/\r?\n/).at(-1).trim().slice(0, 200);
    throw new Error(`codex ${args.slice(0, 3).join(' ')} failed.${reason ? ` ${reason}` : ''}`);
  }
}
function sections(text) {
  const result = new Map();
  let current;
  for (const line of text.split('\n')) {
    const header = line.match(/^\s*\[([^\]]+)\]\s*(?:#.*)?$/);
    if (header) { current = header[1]; result.set(current, ''); }
    else if (current) result.set(current, `${result.get(current)}${line}\n`);
  }
  return result;
}
export function hasOldPlugin(config) {
  return sections(config).has(`plugins."${OLD_PLUGIN}"`);
}
function sourceValue(section = '') {
  const value = section.match(/^\s*source\s*=\s*("(?:\\.|[^"\\])*"|'[^']*')\s*(?:#.*)?$/m)?.[1];
  if (!value) return null;
  try { return stripWindowsVerbatimPath(value.startsWith("'") ? value.slice(1, -1) : JSON.parse(value)); }
  catch { return null; }
}
async function codexTarget(home, force) {
  home = absolute(home);
  for (const file of ['config.toml', 'plugins/cache/asb/asb-bridge/.check', 'plugins/marketplaces/asb/.check']) await safeParents(path.join(home, file));
  const config = (await contents(path.join(home, 'config.toml')))?.toString() || '';
  if (hasOldPlugin(config)) return { home, skipped: true, warning: OLD_WARNING };
  await checkSkill(path.join(home, 'skills/bridge'), force);
  return { home, config };
}
function codexFailure(error, platform, command) {
  let warning = error.message;
  if (platform === 'win32' && /Access is denied|being used by another process|os error (?:5|32)\b/i.test(warning)) warning += ` On Windows, a running Codex keeps the plugin folder in use: close Codex, then run asb bridge ${command} again.`;
  return warning;
}
export async function installCodex(home, options = {}) {
  const { codex } = await checkDependencies();
  const root = await checkRoot(options.sourceRoot || ROOT);
  const target = await codexTarget(home, options.force);
  if (target.skipped) return target;
  const bytes = await skillFiles(path.join(root, 'bridge/agent-skills/codex/bridge'));
  const marketplace = sections(target.config).get('marketplaces.asb');
  try {
    // Codex 0.162.1 refuses a changed source; remove the named marketplace before add.
    if (marketplace !== undefined && sourceValue(marketplace) !== stripWindowsVerbatimPath(root)) runCodex(target.home, ['plugin', 'marketplace', 'remove', 'asb'], codex);
    runCodex(target.home, ['plugin', 'marketplace', 'add', root], codex);
    runCodex(target.home, ['plugin', 'add', 'asb-bridge@asb'], codex);
  } catch (error) {
    return { home: target.home, skipped: true, warning: codexFailure(error, options.platform || process.platform, 'install') };
  }
  await copySkill(bytes, path.join(target.home, 'skills/bridge'), options.force);
  return { home: target.home, installed: true };
}
export async function installClaude(home = defaultClaudeHome(), options = {}) {
  const root = await checkRoot(options.sourceRoot || ROOT);
  home = absolute(home);
  await copySkill(await skillFiles(path.join(root, 'bridge/agent-skills/claude/bridge')), path.join(home, 'skills/bridge'), options.force);
  return { home, installed: true };
}
// OpenCode paths: --opencode-config, else `opencode debug paths`, else XDG, else ~/.config/opencode.
export function parseDebugPaths(output) {
  const paths = {};
  for (const line of String(output ?? '').split(/\r?\n/)) {
    // OpenCode 2.1.4 pads the key to 10 characters and puts the value after a space, with no ':' or '='.
    const match = /^\s*([a-z]+)(?:\s*[:=]\s*|\s+)(.+?)\s*$/i.exec(line);
    if (match) paths[match[1].toLowerCase()] = match[2];
  }
  return paths;
}
export async function opencodePaths(options = {}) {
  const home = os.homedir();
  const env = options.env || process.env;
  const fallbackConfig = env.XDG_CONFIG_HOME
    ? path.join(env.XDG_CONFIG_HOME, 'opencode')
    : path.join(home, '.config', 'opencode');
  const fallbackState = env.XDG_STATE_HOME
    ? path.join(env.XDG_STATE_HOME, 'opencode')
    : path.join(home, '.local', 'state', 'opencode');
  let config = options.opencodeConfig ? absolute(options.opencodeConfig) : null;
  let state = null;
  if (!config) {
    const file = await executable('opencode', options);
    if (file) {
      try {
        const run = commandLine(file, ['debug', 'paths']);
        const paths = parseDebugPaths(execFileSync(run.command, run.args, {
          ...run.options, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 5000,
          env,
        }));
        if (paths.config) config = absolute(paths.config);
        if (paths.state) state = absolute(paths.state);
      } catch { /* Fall through to the XDG defaults. */ }
    }
  }
  return { config: config ?? absolute(fallbackConfig), state: state ?? absolute(fallbackState) };
}
async function checkOpencodeInstall(paths, force) {
  const pluginDir = path.join(paths.config, 'plugins', 'asb-bridge');
  const skillDir = path.join(paths.config, 'skills', 'bridge');
  for (const file of ['plugins/asb-bridge/.asb-bridge.json', 'skills/bridge/.asb-bridge.json', 'plugins/asb-bridge/index.js']) {
    await safeParents(path.join(paths.config, file));
  }
  const state = await skillState(pluginDir);
  if (!force && !['ok', 'missing'].includes(state)) throw new Error(`ASB will not change a ${state} OpenCode plugin: ${pluginDir}. Use --force to replace it.`);
  const skill = await skillState(skillDir);
  if (!force && !['ok', 'missing'].includes(skill)) throw new Error(`ASB will not change a ${skill} bridge skill: ${skillDir}. Use --force to replace it.`);
  return { pluginDir, skillDir };
}
// A plugin folder with its owner record, staged next to it and moved in at once. `mode` is the file mode (default: the umask).
async function replaceFolder(directory, files, mode) {
  const parent = path.dirname(directory);
  await mkdir(parent, { recursive: true });
  const staging = await mkdtemp(path.join(parent, '.asb-bridge-stage-'));
  try {
    for (const [name, value] of files) {
      await safeParents(path.join(staging, name));
      await writeFile(path.join(staging, name), value, { flag: 'wx', ...(mode ? { mode } : {}) });
    }
    await writeFile(path.join(staging, RECORD), `${JSON.stringify({ owner: 'asb-bridge', files: Object.fromEntries([...files].map(([name, value]) => [name, digest(value)])) }, null, 2)}\n`, { flag: 'wx', mode: 0o600 });
    const previous = path.join(parent, `.asb-bridge-old-${Date.now()}`);
    let moved = false;
    if (await info(directory)) {
      await rename(directory, previous);
      moved = true;
    }
    await rename(staging, directory);
    if (moved) await rm(previous, { recursive: true, force: true });
  } finally {
    await rm(staging, { recursive: true, force: true }).catch(() => {});
  }
}
async function installOpencode(options, paths) {
  const root = await checkRoot(options.sourceRoot || ROOT);
  const { pluginDir, skillDir } = await checkOpencodeInstall(paths, options.force);
  const version = JSON.parse(await contents(path.join(root, 'bridge/.codex-plugin/plugin.json'))).version;
  const bundle = await contents(path.join(root, 'bridge/dist/opencode.js'));
  if (!bundle) throw new Error('Missing ASB Bridge runtime file: bridge/dist/opencode.js');
  const claudeConfigDir = absolute(options.claudeHome || defaultClaudeHome());
  await replaceFolder(pluginDir, new Map([
    ['index.js', bundle],
    ['package.json', Buffer.from(`${JSON.stringify({ name: 'asb-bridge', version, type: 'module', exports: { '.': './index.js' } }, null, 2)}\n`)],
    ['asb-bridge.json', Buffer.from(`${JSON.stringify({ schema: 1, claudeConfigDir, stateDir: path.join(paths.state, 'plugin-state', 'asb-bridge') }, null, 2)}\n`)],
  ]));
  await copySkill(await skillFiles(path.join(root, 'bridge/agent-skills/opencode/bridge')), skillDir, options.force);
  return {
    config: paths.config, state: paths.state, installed: true, version,
    claudeConfigDir, stateDir: path.join(paths.state, 'plugin-state', 'asb-bridge'),
  };
}
async function checkOpencodeUninstall(paths, force) {
  const pluginDir = path.join(paths.config, 'plugins', 'asb-bridge');
  const skillDir = path.join(paths.config, 'skills', 'bridge');
  await checkSkill(pluginDir, force);
  await checkSkill(skillDir, force);
  return { pluginDir, skillDir };
}
async function uninstallOpencode(options, paths) {
  await checkRoot(options.sourceRoot || ROOT);
  const { pluginDir, skillDir } = await checkOpencodeUninstall(paths, options.force);
  let claudeConfigDir = absolute(options.claudeHome || defaultClaudeHome());
  try {
    const record = JSON.parse(String(await contents(path.join(pluginDir, 'asb-bridge.json')) || 'null'));
    if (record?.claudeConfigDir) claudeConfigDir = absolute(record.claudeConfigDir);
  } catch { /* No record: fall back to the CLI home. */ }
  await rm(pluginDir, { recursive: true, force: true });
  await rm(skillDir, { recursive: true, force: true });
  await withdrawOpenCodeRows(claudeConfigDir);
  return { config: paths.config, removed: true, historyKept: path.join(paths.state, 'plugin-state', 'asb-bridge') };
}
// Uninstall must withdraw live OpenCode registry rows. The running server keeps the loaded plugin in memory.
async function withdrawOpenCodeRows(claudeConfigDir) {
  const sessions = path.join(claudeConfigDir, 'sessions');
  for (const entry of await entries(sessions)) {
    if (!entry.isFile() || !entry.name.endsWith('.json')) continue;
    const file = path.join(sessions, entry.name);
    try {
      const row = JSON.parse(String(await contents(file)));
      if (row?.entrypoint !== 'opencode-asb-bridge' || !Number.isInteger(row.pid) || row.pid <= 0) continue;
      await rm(file, { force: true });
      for (const other of await entries(sessions)) {
        if (other.isFile() && other.name.startsWith(`${row.pid}.`) && other.name.endsWith('.key')) {
          await rm(path.join(sessions, other.name), { force: true });
        }
      }
    } catch { /* A stale or partial registry row is not a live receiver. */ }
  }
}
function agyPaths(options) {
  const env = options.env || process.env;
  const home = absolute(options.home || agyHome(env));
  const directory = path.join(home, '.local/share/asb-bridge/agy');
  const config = path.join(home, '.gemini/config/mcp_config.json');
  return { env: { ...env, HOME: home }, home, directory, config, bundle: path.join(directory, 'agy.js') };
}
function runAgy(agy, env, args) {
  try { return execFileSync(agy, ['mcp', ...args], { env: { ...env, AGY_CLI_DISABLE_AUTO_UPDATE: '1' },
    encoding: 'utf8', timeout: 5000, stdio: ['ignore', 'pipe', 'pipe'] }); }
  catch { throw new Error(`agy mcp ${args[0]} failed for ASB Bridge.`); }
}
async function agyConfig(file) {
  await safeParents(file);
  const bytes = await contents(file);
  const text = bytes?.toString();
  if (!text?.trim()) return { bytes, keys: [], server: null };
  let config;
  try { config = JSON.parse(text); } catch { throw new Error('Invalid agy MCP config.'); }
  const servers = config?.mcpServers ?? {};
  if (!servers || typeof servers !== 'object' || Array.isArray(servers)) throw new Error('Invalid agy MCP config.');
  return { bytes, keys: Object.keys(servers).sort(), server: servers['asb-bridge'] ?? null };
}
function ownAgyServer(server, bundle) {
  return Array.isArray(server?.args) && server.args.length === 1 && server.args[0] === bundle;
}
function showAgyConfig(stage, config, print = console.log) {
  print(`agy MCP ${stage}: keys ${JSON.stringify(config.keys)}; sha256 ${config.bytes ? digest(config.bytes) : 'missing'}`);
}
async function checkAgyTarget(options, install) {
  if ((options.platform || process.platform) !== 'linux') throw new Error('ASB Bridge for agy needs Linux.');
  const paths = agyPaths(options);
  const agy = await executable('agy', paths);
  if (!agy) throw new Error('ASB Bridge needs agy on PATH.');
  const bun = install ? await executable('bun', paths) : null;
  if (install && !bun) throw new Error('ASB Bridge needs bun on PATH.');
  if (install && await agyHookStatus(agyHooksFile(paths.home)) !== 'installed') throw new Error('Install the ASB agy hook first: asb agent agy-hook install.');
  await checkSkill(paths.directory, options.force);
  const config = await agyConfig(paths.config);
  if (config.server && !ownAgyServer(config.server, paths.bundle) && !options.force) throw new Error('ASB will not change a foreign asb-bridge entry in agy.');
  return { ...paths, agy, bun, before: config };
}
async function installAgy(target, root, force, print) {
  const bytes = await contents(path.join(root, 'bridge/dist/agy.js'));
  if (!bytes) throw new Error('Missing ASB Bridge runtime file: bridge/dist/agy.js');
  showAgyConfig('before', target.before, print);
  if (target.before.bytes) {
    try { await writeFile(`${target.config}.asb-backup`, target.before.bytes, { flag: 'wx', mode: 0o600 }); }
    catch (error) { if (error.code !== 'EEXIST') throw error; }
  }
  await copySkill(new Map([['agy.js', bytes]]), target.directory, force);
  runAgy(target.agy, target.env, ['add', 'asb-bridge', absolute(target.bun), target.bundle]);
  showAgyConfig('after', await agyConfig(target.config), print);
  return { directory: target.directory, installed: true };
}
async function uninstallAgy(target) {
  const mailbox = agyMailboxDir(target.env);
  if (mailbox && await info(mailbox) && !await privateAgyMailbox(mailbox)) throw new Error('ASB will not remove a non-private agy mailbox.');
  runAgy(target.agy, target.env, ['remove', 'asb-bridge']);
  await rm(target.directory, { recursive: true, force: true });
  if (mailbox) await rm(mailbox, { recursive: true, force: true });
  return { directory: target.directory, removed: true };
}
// Bun embeds the bridge package manifest in the bundle. Read it without running the installed code.
const agyBundleVersion = (bytes) => bytes?.toString().match(/\{name:"asb-bridge",version:"(\d+\.\d+\.\d+)"/)?.[1] ?? null;
export async function statusAgy(options, root = ROOT, expectedVersion = null, rows = []) {
  const paths = agyPaths(options);
  const agy = (options.platform || process.platform) === 'linux' && await executable('agy', paths);
  const bun = agy && await executable('bun', paths);
  const files = agy ? await skillState(paths.directory) : 'missing';
  let registered = false, enabled = false, listOk = false;
  if (agy) {
    try {
      const list = runAgy(agy, paths.env, ['list']);
      listOk = true;
      const found = /^asb-bridge\s+stdio\s+(enabled|disabled)\s+(.+)$/m.exec(list);
      const { server } = found ? await agyConfig(paths.config) : {};
      // The list table can omit stdio arguments. Confirm the command there, and the exact bundle path in its config.
      registered = Boolean(found && server && ownAgyServer(server, paths.bundle)
        && (found[2].trim() === server.command || found[2].trim() === `${server.command} ${paths.bundle}`));
      enabled = registered && found[1] === 'enabled';
    } catch { listOk = false; }
  }
  const shipped = files === 'ok' ? await contents(path.join(root, 'bridge/dist/agy.js')) : null;
  const installed = files === 'ok' ? await contents(paths.bundle).catch(() => null) : null;
  const versionMatches = Boolean(shipped && installed?.equals(shipped));
  const packageVersion = agyBundleVersion(shipped) ?? expectedVersion;
  const live = rows.filter(row => row.entrypoint === 'agy-asb-bridge');
  return { detected: Boolean(agy), bun: Boolean(bun), hook: agy ? await agyHookStatus(agyHooksFile(paths.home)) : 'not installed',
    files, listOk, registered, enabled, versionMatches, expectedVersion: packageVersion,
    version: versionMatches ? packageVersion : agyBundleVersion(installed),
    liveReceivers: live.length, liveReceiverSessions: sessionIds(live) };
}
// MiniMax Code: only <data>/mcp.json and the copied Bridge bundle (on Windows in %LOCALAPPDATA%\asb, so the profile gets no `.local`).
function mcodePaths(options) {
  const env = options.env || process.env, platform = options.platform || process.platform;
  const home = absolute(options.home || (platform === 'win32' && env.USERPROFILE) || os.homedir());
  const dataDir = mcodeDataDir({ env, homeDir: home });
  const local = path.isAbsolute(env.LOCALAPPDATA || '') ? env.LOCALAPPDATA : path.join(home, 'AppData', 'Local');
  const directory = platform === 'win32' ? path.join(local, 'asb', 'asb-bridge', 'mcode') : path.join(home, '.local/share/asb-bridge/mcode');
  return { env: { ...env, HOME: home }, platform, home, dataDir, directory, bundle: path.join(directory, 'mcode.js') };
}
// mcode starts an MCP server without a shell, so Windows needs bun.exe, not the npm shim bun.cmd.
const mcodeBun = (paths) => paths.platform === 'win32' ? findBun(paths) : executable('bun', paths);
async function checkMcodeTarget(options, install) {
  if (!['linux', 'win32'].includes(options.platform || process.platform)) throw new Error('ASB Bridge for mcode needs Linux or Windows.');
  const paths = mcodePaths(options), bun = install ? await mcodeBun(paths) : null;
  if (install && !bun) throw new Error('ASB Bridge needs bun on PATH.');
  if (install && await mcodeHookStatus(mcodeHooksFile(paths.dataDir), { platform: paths.platform }) !== 'installed') throw new Error('Install the ASB mcode hook first: asb agent mcode-hook install.');
  await checkSkill(paths.directory, options.force);
  const current = await mcodeMcpStatus(path.join(paths.dataDir, 'mcp.json'), { bundle: paths.bundle });
  if (current.invalid) throw new Error('Invalid mcode MCP config.');
  if (current.foreign && !options.force) throw new Error('ASB will not change a foreign asb-bridge entry in mcode.');
  return { ...paths, bun };
}
async function installMcode(target, root, force, beforeRename) {
  const bytes = await contents(path.join(root, 'bridge/dist/mcode.js'));
  if (!bytes) throw new Error('Missing ASB Bridge runtime file: bridge/dist/mcode.js');
  // On Windows the Bridge types a message with the console helper, next to its bundle.
  const helper = target.platform === 'win32' ? await contents(path.join(root, 'scripts/asb-console-input.ps1')) : null;
  if (target.platform === 'win32' && !helper) throw new Error('Missing ASB runtime file: scripts/asb-console-input.ps1');
  await copySkill(new Map([['mcode.js', bytes], ...(helper ? [['asb-console-input.ps1', helper]] : [])]), target.directory, force);
  const result = await changeMcodeMcp('install', target.dataDir, { bundle: target.bundle, command: target.bun, beforeRename });
  if (result !== 'installed' && result !== 'unchanged') throw new Error(`mcode MCP install failed: ${result}.`);
  return { directory: target.directory, installed: true };
}
async function uninstallMcode(target, beforeRename) {
  const mailbox = target.platform === 'win32' ? null : mcodeMailboxDir(target.env);
  if (mailbox && await info(mailbox) && !await privateAgyMailbox(mailbox)) throw new Error('ASB will not remove a non-private mcode mailbox.');
  const result = await changeMcodeMcp('remove', target.dataDir, { bundle: target.bundle, beforeRename });
  if (!['removed', 'not installed'].includes(result)) throw new Error(`mcode MCP removal failed: ${result}.`);
  await rm(target.directory, { recursive: true, force: true });
  if (mailbox) await rm(mailbox, { recursive: true, force: true });
  return { directory: target.directory, removed: true };
}
export async function statusMcode(options, root = ROOT, expectedVersion = null, rows = []) {
  const paths = mcodePaths(options), files = await skillState(paths.directory);
  const shipped = files === 'ok' ? await contents(path.join(root, 'bridge/dist/mcode.js')) : null;
  const installed = files === 'ok' ? await contents(paths.bundle).catch(() => null) : null;
  const current = await mcodeMcpStatus(path.join(paths.dataDir, 'mcp.json'), { bundle: paths.bundle });
  const live = rows.filter(row => row.entrypoint === 'mcode-asb-bridge');
  return { detected: Boolean(await executable('mcode', paths)), bun: Boolean(await mcodeBun(paths)),
    hook: await mcodeHookStatus(mcodeHooksFile(paths.dataDir), { platform: paths.platform }), files, registered: current.installed === true,
    foreign: current.foreign === true, expectedVersion: agyBundleVersion(shipped) ?? expectedVersion,
    versionMatches: Boolean(shipped && installed?.equals(shipped)),
    liveReceivers: live.length, liveReceiverSessions: sessionIds(live) };
}
// Pi: only <Pi agent folder>/extensions/asb-bridge. ASB changes no other file in the Pi agent folder.
function piPaths(options) {
  const env = options.env || process.env;
  const platform = options.platform || process.platform;
  const home = absolute(options.home || (platform === 'win32' ? env.USERPROFILE : env.HOME) || os.homedir());
  const agentDir = absolute(piAgentDir({ env, homeDir: home }));
  return { env, platform, home, agentDir, directory: path.join(agentDir, 'extensions', 'asb-bridge') };
}
async function piFiles(root, target) {
  const index = await contents(path.join(root, 'bridge/dist/pi.js'));
  const host = await contents(path.join(root, 'bridge/dist/pi-host.js'));
  if (!index || !host) throw new Error('Missing ASB Bridge runtime file: bridge/dist/pi.js or bridge/dist/pi-host.js');
  const version = JSON.parse(await contents(path.join(root, 'bridge/.codex-plugin/plugin.json'))).version;
  const claudeConfigDir = absolute(target.env.CLAUDE_CONFIG_DIR || path.join(target.home, '.claude'));
  // Pi can start from a desktop launcher whose PATH has no Bun, so the extension keeps the Bun that ASB found.
  const bun = await findBun({ env: target.env, platform: target.platform });
  const json = (value) => Buffer.from(`${JSON.stringify(value, null, 2)}\n`);
  return { version, files: new Map([['index.js', index], ['host.js', host], ['package.json', json({ name: 'asb-bridge', version, type: 'module' })],
    ['asb-bridge.json', json({ schema: 1, claudeConfigDir, stateDir: piBridgeStateDir(target.env, target.home, target.platform), ...(bun ? { bun } : {}) })]]) };
}
async function checkPiTarget(options) {
  const target = piPaths(options);
  await checkSkill(target.directory, options.force);
  return target;
}
async function installPi(target, root) {
  const { version, files } = await piFiles(root, target);
  let unchanged = false;
  try {
    const record = JSON.parse(await contents(path.join(target.directory, RECORD)));
    unchanged = await skillState(target.directory) === 'ok' && Object.keys(record.files).length === files.size
      && [...files].every(([name, value]) => record.files[name] === digest(value));
  } catch { /* No record: install. */ }
  if (!unchanged) await replaceFolder(target.directory, files, 0o600);
  return { directory: target.directory, installed: true, changed: !unchanged, version };
}
async function uninstallPi(target) {
  await rm(target.directory, { recursive: true, force: true });
  return { directory: target.directory, removed: true };
}
// The extension state: current, old (another ASB Bridge build), missing, or modified (changed, or not from ASB).
export async function statusPi(options, root = ROOT, rows = []) {
  const target = piPaths(options);
  const lookup = { env: target.env, platform: target.platform };
  const files = await skillState(target.directory);
  let current = false;
  if (files === 'ok') {
    current = true;
    for (const [shipped, installed] of [['bridge/dist/pi.js', 'index.js'], ['bridge/dist/pi-host.js', 'host.js']]) {
      const bytes = await contents(path.join(root, shipped));
      if (!bytes || !(await contents(path.join(target.directory, installed)))?.equals(bytes)) current = false;
    }
  }
  let version = null;
  try { version = JSON.parse(await contents(path.join(target.directory, 'package.json')))?.version ?? null; } catch { /* Missing or unreadable. */ }
  // The extension starts the Bun that the install saved first, so that Bun counts even when PATH has none.
  let savedBun = '';
  try { savedBun = JSON.parse(await contents(path.join(target.directory, 'asb-bridge.json')))?.bun ?? ''; } catch { /* Missing or unreadable. */ }
  const bunFound = Boolean(await findBun(lookup)) || (typeof savedBun === 'string' && path.isAbsolute(savedBun) && Boolean((await stat(savedBun).catch(() => null))?.isFile()));
  const live = rows.filter((row) => row.entrypoint === 'pi-asb-bridge');
  return { detected: Boolean(await executable('pi', lookup)), bun: bunFound, directory: target.directory,
    extension: files === 'missing' ? 'missing' : files !== 'ok' ? 'modified' : current ? 'current' : 'old', version,
    liveReceivers: live.length, liveReceiverSessions: sessionIds(live) };
}
// asb doctor: one line with the extension state and Bun, only when pi is on PATH or the extension folder exists.
export async function piDoctor(add, options) {
  const pi = await statusPi(options);
  if (!pi.detected && pi.extension === 'missing') return;
  // Without Bun the extension keeps only the live state: no receiver, so no messages.
  add('pi', 'Options', pi.extension === 'current' && pi.bun ? 'ok' : pi.extension === 'missing' ? 'info' : 'warn',
    `Pi extension: ${pi.extension}; Bun: ${pi.bun ? 'found' : 'not found'}`);
}
export async function detectTargets(options = {}) {
  const home = absolute(options.home || os.homedir());
  const codexHomes = [];
  for (const entry of await readdir(home, { withFileTypes: true })) {
    if (!entry.isDirectory() || !/^\.codex(?:-.+)?$/.test(entry.name)) continue;
    const directory = path.join(home, entry.name);
    if ((await info(path.join(directory, 'config.toml')))?.isFile()) codexHomes.push(directory);
  }
  const claudeHome = absolute(options.claudeHome || defaultClaudeHome());
  const openCode = await opencodePaths(options);
  return {
    codexHomes: codexHomes.sort(),
    claudeHome: (await info(claudeHome))?.isDirectory() ? claudeHome : null,
    opencodeConfig: (await info(openCode.config))?.isDirectory() ? openCode.config : null,
  };
}
export async function install(options = {}) {
  const codexHomes = [...new Set(options.codexHomes || [])];
  if (codexHomes.length) await checkDependencies();
  const root = await checkRoot(options.sourceRoot || ROOT);
  const agyTarget = options.agy ? await checkAgyTarget(options, true) : null;
  const piTarget = options.pi ? await checkPiTarget(options) : null;
  const mcodeTarget = options.mcode ? await checkMcodeTarget(options, true) : null;
  // Check the Claude and OpenCode folders before Codex changes anything, so their refusal leaves no partial install.
  if (options.claudeHome) await checkSkill(path.join(absolute(options.claudeHome), 'skills/bridge'), options.force);
  const openCodePaths = options.opencode ? await opencodePaths(options) : null;
  if (openCodePaths) await checkOpencodeInstall(openCodePaths, options.force);
  const codex = [];
  for (const home of codexHomes) codex.push(await installCodex(home, options));
  const claude = options.claudeHome ? await installClaude(options.claudeHome, options) : null;
  const opencode = openCodePaths ? await installOpencode(options, openCodePaths) : null;
  return { codex, claude, opencode, ...(agyTarget ? { agy: await installAgy(agyTarget, root, options.force, options.print) } : {}),
    ...(piTarget ? { pi: await installPi(piTarget, root) } : {}),
    ...(mcodeTarget ? { mcode: await installMcode(mcodeTarget, root, options.force, options.beforeRename) } : {}) };
}
export async function uninstall(options = {}) {
  const tools = options.codexHomes?.length ? await checkDependencies(['codex']) : {};
  await checkRoot(options.sourceRoot || ROOT);
  const agyTarget = options.agy ? await checkAgyTarget(options, false) : null;
  const piTarget = options.pi ? await checkPiTarget(options) : null;
  const mcodeTarget = options.mcode ? await checkMcodeTarget(options, false) : null;
  // Check the Claude and OpenCode folders before Codex changes anything, so their refusal leaves no partial uninstall.
  if (options.claudeHome) await checkSkill(path.join(absolute(options.claudeHome), 'skills/bridge'), options.force);
  const openCodePaths = options.opencode ? await opencodePaths(options) : null;
  if (openCodePaths) await checkOpencodeUninstall(openCodePaths, options.force);
  const codex = [];
  for (const home of [...new Set(options.codexHomes || [])]) {
    const target = await codexTarget(home, options.force);
    if (target.skipped) { codex.push(target); continue; }
    try {
      runCodex(target.home, ['plugin', 'remove', 'asb-bridge@asb'], tools.codex);
      runCodex(target.home, ['plugin', 'marketplace', 'remove', 'asb'], tools.codex);
    } catch (error) {
      codex.push({ home: target.home, skipped: true, warning: codexFailure(error, options.platform || process.platform, 'uninstall') });
      continue;
    }
    await checkSkill(path.join(target.home, 'skills/bridge'), options.force);
    await rm(path.join(target.home, 'skills/bridge'), { recursive: true, force: true });
    codex.push({ home: target.home, removed: true, historyKept: path.join(target.home, 'plugin-state/asb-bridge') });
  }
  const claude = options.claudeHome ? { home: absolute(options.claudeHome), removed: true } : null;
  if (claude) {
    await checkSkill(path.join(claude.home, 'skills/bridge'), options.force);
    await rm(path.join(claude.home, 'skills/bridge'), { recursive: true, force: true });
  }
  const opencode = openCodePaths ? await uninstallOpencode(options, openCodePaths) : null;
  return { codex, claude, opencode, ...(agyTarget ? { agy: await uninstallAgy(agyTarget) } : {}), ...(piTarget ? { pi: await uninstallPi(piTarget) } : {}),
    ...(mcodeTarget ? { mcode: await uninstallMcode(mcodeTarget, options.beforeRename) } : {}) };
}
async function entries(directory) {
  try { return await readdir(directory, { withFileTypes: true }); }
  catch (error) { if (error.code === 'ENOENT') return []; throw error; }
}
async function toolVersion(name) {
  const file = await executable(name);
  if (!file) return null;
  const codexHome = name === 'codex' ? await mkdtemp(path.join(os.tmpdir(), 'asb-bridge-version-')) : null;
  try {
    const run = commandLine(file, ['--version']);
    return execFileSync(run.command, run.args, { ...run.options, env: codexHome ? { ...process.env, CODEX_HOME: codexHome } : process.env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  } catch { return null; }
  finally { if (codexHome) await rm(codexHome, { recursive: true, force: true }); }
}
// The registry rows of claudeHome whose process runs.
async function liveRows(claudeHome) {
  const rows = [];
  for (const entry of await entries(path.join(claudeHome, 'sessions'))) {
    if (!entry.isFile() || !entry.name.endsWith('.json')) continue;
    try {
      const row = JSON.parse(await contents(path.join(claudeHome, 'sessions', entry.name)));
      if (!Number.isInteger(row.pid) || row.pid <= 0) continue;
      try { process.kill(row.pid, 0); rows.push(row); } catch (error) { if (error.code === 'EPERM') rows.push(row); }
    } catch { /* A stale or partial registry row is not a live receiver. */ }
  }
  return rows;
}
const sessionIds = (rows) => rows.map((row) => row.sessionId).filter((id) => typeof id === 'string');
export async function status(options = {}) {
  const targets = await detectTargets(options);
  const root = absolute(options.sourceRoot || ROOT);
  const expectedVersion = JSON.parse(await contents(path.join(root, 'bridge/.codex-plugin/plugin.json'))).version;
  const codex = [];
  for (const home of targets.codexHomes) {
    const config = (await contents(path.join(home, 'config.toml')))?.toString() || '';
    const parsed = sections(config), plugin = parsed.get('plugins."asb-bridge@asb"');
    const oldPlugin = hasOldPlugin(config);
    const versions = (await entries(path.join(home, 'plugins/cache/asb/asb-bridge'))).filter((entry) => entry.isDirectory() && /^\d+\.\d+\.\d+$/.test(entry.name)).map((entry) => entry.name).sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
    const version = versions.at(-1) || null;
    const hooks = Object.fromEntries(['session_start', 'session_end'].map((event) => [event, parsed.has(`hooks.state."asb-bridge@asb:hooks/hooks.json:${event}:0:0"`)]));
    codex.push({ home, marketplace: { installed: parsed.has('marketplaces.asb'), source: sourceValue(parsed.get('marketplaces.asb')) },
      plugin: { installed: plugin !== undefined, enabled: plugin?.match(/^\s*enabled\s*=\s*(true|false)\s*(?:#.*)?$/m)?.[1] === 'true', versions, version, expectedVersion, versionMatches: version === expectedVersion },
      hooks, skill: await skillState(path.join(home, 'skills/bridge')),
      skillCurrent: await skillCurrent(path.join(home, 'skills/bridge'), path.join(root, 'bridge/agent-skills/codex/bridge')),
      oldPlugin, warning: oldPlugin ? OLD_WARNING : null,
      bunOnAppServerPath: await codexBunOnPath(home, options),
      stateFiles: (await entries(path.join(home, 'plugin-state/asb-bridge'))).filter((entry) => entry.isFile()).length });
  }
  const claudeHome = absolute(options.claudeHome || defaultClaudeHome());
  const rows = await liveRows(claudeHome);
  const receivers = rows.filter((row) => row.entrypoint === 'codex-asb-bridge');
  const opencodeReceivers = rows.filter((row) => row.entrypoint === 'opencode-asb-bridge');
  const openCodePaths = await opencodePaths(options);
  const opencodePluginDir = path.join(openCodePaths.config, 'plugins', 'asb-bridge');
  const opencodeVersionRaw = await toolVersion('opencode');
  const opencodeVersion = opencodeVersionRaw?.match(/(\d+\.\d+\.\d+)/)?.[1] ?? null;
  let installedVersion = null;
  try { installedVersion = JSON.parse((await contents(path.join(opencodePluginDir, 'package.json')))?.toString() || 'null')?.version ?? null; }
  catch { /* Missing or unreadable plugin package. */ }
  const claudeHomes = [];
  for (const home of [...new Set((options.claudeHomes || []).map(absolute))]) {
    claudeHomes.push({ home, detected: Boolean((await info(home))?.isDirectory()), skill: await skillState(path.join(home, 'skills/bridge')),
      skillCurrent: await skillCurrent(path.join(home, 'skills/bridge'), path.join(root, 'bridge/agent-skills/claude/bridge')) });
  }
  return {
    codex,
    claude: { home: claudeHome, detected: Boolean(targets.claudeHome), skill: await skillState(path.join(claudeHome, 'skills/bridge')), skillCurrent: await skillCurrent(path.join(claudeHome, 'skills/bridge'), path.join(root, 'bridge/agent-skills/claude/bridge')), version: await toolVersion('claude'), requirement: 'Cross-session messaging needs Claude Code 2.1.224 or later.' },
    claudeHomes,
    opencode: {
      config: openCodePaths.config,
      detected: Boolean(targets.opencodeConfig),
      plugin: await skillState(opencodePluginDir),
      version: installedVersion,
      expectedVersion,
      versionMatches: installedVersion === expectedVersion,
      skill: await skillState(path.join(openCodePaths.config, 'skills/bridge')),
      skillCurrent: await skillCurrent(path.join(openCodePaths.config, 'skills/bridge'), path.join(root, 'bridge/agent-skills/opencode/bridge')),
      claudeConfigDir: absolute(options.claudeHome || defaultClaudeHome()),
      stateDir: path.join(openCodePaths.state, 'plugin-state', 'asb-bridge'),
      opencodeVersion,
      warning: opencodeVersion && compareSemver(opencodeVersion, '2.1.2') < 0 ? 'OpenCode is older than 2.1.2; the ASB Bridge plugin will not load.' : null,
      liveReceivers: opencodeReceivers.length,
      liveReceiverSessions: sessionIds(opencodeReceivers),
    },
    agy: await statusAgy(options, root, expectedVersion, rows),
    pi: await statusPi(options, root, rows),
    mcode: await statusMcode(options, root, expectedVersion, rows),
    liveReceivers: receivers.length, liveReceiverSessions: sessionIds(receivers), versions: { bun: await toolVersion('bun'), codex: await toolVersion('codex'), opencode: opencodeVersionRaw },
  };
}
function compareSemver(a, b) {
  const left = String(a).split('.').map((part) => Number(part) || 0);
  const right = String(b).split('.').map((part) => Number(part) || 0);
  for (let i = 0; i < 3; i++) if ((left[i] ?? 0) !== (right[i] ?? 0)) return (left[i] ?? 0) < (right[i] ?? 0) ? -1 : 1;
  return 0;
}
export async function main(args = process.argv.slice(2), context = {}) {
  const command = args.shift() || 'status';
  if (command === 'link-claude') {
    if (args.length !== 2 || args.some((arg) => arg.startsWith('--'))) throw new Error(USAGE);
    const result = await linkClaudeRegistry(args[0], args[1], context);
    console.log(`Claude ${result.home}: registry ${result.registry}; ${result.linked ? `linked; original registry backup ${result.backup}` : 'already linked'}`);
    return 0;
  }
  if (command === 'status') {
    let json = false;
    const claudeHomes = [];
    for (let i = 0; i < args.length; i++) {
      if (args[i] === '--json') json = true;
      else if (args[i] === '--claude-home' && i + 1 < args.length) {
        try { claudeHomes.push(absolute(args[++i])); } catch { throw new Error(USAGE); }
      } else throw new Error(USAGE);
    }
    const result = await status({ ...context, claudeHomes });
    if (json) console.log(JSON.stringify(result));
    else {
      for (const item of result.codex) {
        console.log(`Codex ${item.home}: marketplace ${item.marketplace.source || 'missing'}; plugin ${item.plugin.installed ? item.plugin.enabled ? 'enabled' : 'disabled' : 'missing'}; version ${item.plugin.version || 'missing'} (${item.plugin.versionMatches ? 'current' : `expected ${item.plugin.expectedVersion}`}); hooks start=${item.hooks.session_start} end=${item.hooks.session_end}; skill ${skillText(item, `--codex-home ${item.home}`)}; state files ${item.stateFiles}; bun on app-server PATH=${item.bunOnAppServerPath}`);
        if (item.warning) console.log(`Warning: ${item.home}: ${item.warning}`);
      }
      console.log(`Claude ${result.claude.home}: skill ${skillText(result.claude, '--claude')}; version ${result.claude.version || 'missing'}`);
      for (const item of result.claudeHomes) console.log(`Claude ${item.home}: skill ${skillText(item, '--claude')}`);
      console.log(result.claude.requirement);
      console.log(`OpenCode ${result.opencode.config}: plugin ${result.opencode.plugin}; version ${result.opencode.version || 'missing'} (${result.opencode.versionMatches ? 'current' : `expected ${result.opencode.expectedVersion}`}); skill ${skillText(result.opencode, '--opencode')}; opencode ${result.opencode.opencodeVersion || 'missing'}; live receivers ${result.opencode.liveReceivers}`);
      if (result.opencode.warning) console.log(`Warning: ${result.opencode.warning}`);
      const a = result.agy;
      const outdated = a.files === 'ok' && !a.versionMatches;
      console.log(`agy: ${!a.detected ? 'not found' : !a.listOk ? 'MCP list unavailable' : !a.registered ? 'not registered; asb bridge install --agy' : a.enabled ? 'registered' : 'disabled'}; hook ${a.hook}; bundle ${outdated ? 'old' : a.files}${a.versionMatches ? ' (current)' : ''}; live receivers ${a.liveReceivers}`);
      if (outdated) console.log(`agy: update needed (installed ${a.version ?? 'unknown'}, package ${a.expectedVersion})`);
      const p = result.pi;
      console.log(`Pi ${p.directory}: extension ${p.extension}${p.version ? ` ${p.version}` : ''}; pi ${p.detected ? 'found' : 'not found'}; bun ${p.bun ? 'found' : 'missing'}; live receivers ${p.liveReceivers}`);
      if (p.extension === 'old') console.log('Pi: update needed; asb bridge install --pi');
      const m = result.mcode;
      console.log(`MiniMax Code: ${m.detected ? 'mcode found' : 'mcode not found'}; hook ${m.hook}; ${m.registered ? 'registered' : 'not registered; asb bridge install --mcode'}; live receivers ${m.liveReceivers}`);
      console.log(`Live receivers: ${result.liveReceivers}; bun: ${result.versions.bun || 'missing'}; codex: ${result.versions.codex || 'missing'}`);
    }
    for (const item of result.codex) if (item.bunOnAppServerPath === false) warnBun(item.home);
    return 0;
  }
  if (!['install', 'uninstall'].includes(command)) throw new Error(USAGE);
  const options = { ...context, codexHomes: [] };
  let all = false, claude = false, opencode = false;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--all') all = true;
    else if (args[i] === '--claude') claude = true;
    else if (args[i] === '--opencode') opencode = true;
    else if (args[i] === '--agy') options.agy = true;
    else if (args[i] === '--pi') options.pi = true;
    else if (args[i] === '--mcode') options.mcode = true;
    else if (args[i] === '--force') options.force = true;
    else if (args[i] === '--opencode-config' && args[i + 1] && !args[i + 1].startsWith('--')) options.opencodeConfig = absolute(args[++i]);
    else if (args[i] === '--codex-home' && args[i + 1] && !args[i + 1].startsWith('--')) options.codexHomes.push(absolute(args[++i]));
    else throw new Error(USAGE);
  }
  if (all && (claude || opencode || options.agy || options.pi || options.mcode || options.codexHomes.length)) throw new Error(USAGE);
  if (all || (!claude && !opencode && !options.agy && !options.pi && !options.mcode && !options.codexHomes.length)) {
    const targets = await detectTargets(context);
    if (!all) {
      console.log(`Detected Codex homes: ${targets.codexHomes.join(', ') || 'none'}\nDetected Claude home: ${targets.claudeHome || 'none'}\nDetected OpenCode config: ${targets.opencodeConfig || 'none'}\n${USAGE}`);
      return 0;
    }
    Object.assign(options, targets);
    options.opencode = Boolean(targets.opencodeConfig);
    if (targets.opencodeConfig) options.opencodeConfig = targets.opencodeConfig;
  } else {
    if (claude) options.claudeHome = absolute(defaultClaudeHome());
    if (opencode) options.opencode = true;
  }
  const result = await (command === 'install' ? install(options) : uninstall(options));
  let refused = false;
  for (const item of result.codex) {
    if (item.skipped) { console.error(`Warning: ${item.home}: ${item.warning}`); refused = true; }
    else {
      console.log(`Codex ${item.home}: ${command === 'install' ? 'installed' : `removed; message history stays at ${item.historyKept}`}`);
      if (command === 'install' && await codexBunOnPath(item.home, options) === false) warnBun(item.home);
    }
  }
  if (result.claude) console.log(`Claude ${result.claude.home}: ${command === 'install' ? 'installed' : 'removed'}`);
  if (result.opencode) console.log(`OpenCode ${result.opencode.config}: ${command === 'install' ? `installed ${result.opencode.version}` : `removed; message history stays at ${result.opencode.historyKept}`}`);
  if (result.agy) console.log(`agy ${result.agy.directory}: ${command === 'install' ? 'installed; start a new agy session' : 'removed; message history kept'}`);
  if (result.pi) console.log(`Pi ${result.pi.directory}: ${command === 'install' ? `${result.pi.changed ? 'installed' : 'unchanged'} ${result.pi.version}; start new Pi sessions to use it` : 'removed; message history kept'}`);
  if (result.mcode) console.log(`MiniMax Code ${result.mcode.directory}: ${command === 'install' ? 'installed; start a new mcode session' : 'removed; message history kept'}`);
  // OpenCode keeps the loaded plugin in memory, so it can register sessions again until it restarts.
  if (result.opencode && command === 'uninstall') console.log('Restart OpenCode to unload the ASB Bridge plugin.');
  if (command === 'install') {
    console.log(nextSteps({ codex: result.codex.some((item) => item.installed), claude: Boolean(result.claude?.installed), opencode: Boolean(result.opencode?.installed) }));
  }
  return refused ? 1 : 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { process.exitCode = await main(); }
  catch (error) { console.error(`ASB Bridge failed: ${error.message}`); process.exitCode = 1; }
}
