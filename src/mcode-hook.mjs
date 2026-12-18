import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { CHANGED, MAX_SETTINGS_BYTES, object, writeTarget } from './claude-hook.mjs';
import { agyLauncher, usableLauncher } from './agy-hook.mjs';
import { mcodeDataDir } from './mcode-data.mjs';

export const mcodeHooksFile = (dataDir) => path.join(dataDir, 'hooks.json');
export const mcodeLauncher = (env, platform) => agyLauncher(env, platform);
export { usableLauncher };
const EVENTS = ['SessionStart', 'UserPromptSubmit', 'PreToolUse', 'PermissionRequest', 'PostToolUse', 'Stop', 'SessionEnd'];
const ownHandler = (handler) => typeof handler?.command === 'string' && /(?:^|[\s'"])agent mcode-hook(?:\s|$)/.test(handler.command);
// On Windows mcode runs `commandWindows` through cmd.exe, which keeps single quotes: that form double-quotes the launcher.
const group = (event, launcher, platform) => ({ matcher: '*', hooks: [{ type: 'command',
  command: `'${launcher}' agent mcode-hook ${event}`,
  ...(platform === 'win32' ? { commandWindows: `"${launcher}" agent mcode-hook ${event}` } : {}), timeout: 5 }] });

export function mcodeHookEntry(launcher, platform = process.platform) {
  return Object.fromEntries(EVENTS.map((event) => [event, [group(event, launcher, platform)]]));
}

// mcode's user hooks.json must have a top-level `hooks` object (the flat form is only for plugin hook files).
const documentHooks = (document) => document?.hooks || {};
function ownHandlers(document) {
  return Object.values(documentHooks(document)).flatMap((groups) => Array.isArray(groups)
    ? groups.flatMap((group) => Array.isArray(group?.hooks) ? group.hooks.filter(ownHandler) : []) : []);
}

function withoutMine(document) {
  const result = {};
  for (const [event, groups] of Object.entries(documentHooks(document))) {
    if (!Array.isArray(groups)) { result[event] = groups; continue; }
    const kept = groups.map((group) => {
      if (!object(group) || !Array.isArray(group.hooks)) return group;
      const handlers = group.hooks.filter((handler) => !ownHandler(handler));
      return handlers.length === group.hooks.length ? group : { ...group, hooks: handlers };
    }).filter((group) => !object(group) || !Array.isArray(group.hooks) || group.hooks.length > 0);
    if (kept.length) result[event] = kept;
  }
  return result;
}

// mcode 0.8.9 runs no user hook unless the file has a top-level `"enabled": true`, so an install sets it; a remove keeps it for the
// user's own hooks.
const nextDocument = (original, hooks, install) => ({ ...original, hooks, ...(install ? { enabled: true } : {}) });

// `hooksFile`: mcode's hooks.json must have a top-level `hooks` object; mcp.json needs only an object.
async function readJson(file, hooksFile = true) {
  const entry = await fs.lstat(file).catch((error) => error);
  if (entry instanceof Error) {
    if (entry.code === 'ENOENT') return { file, info: null, value: null };
    throw new Error('Invalid mcode hooks file.');
  }
  const real = await fs.realpath(file);
  const info = await fs.stat(real);
  if (!info.isFile() || info.size > MAX_SETTINGS_BYTES) throw new Error('Invalid mcode hooks file.');
  let value;
  try { value = JSON.parse(await fs.readFile(real, 'utf8')); } catch { throw new Error('Invalid mcode hooks file.'); }
  if (!object(value) || (hooksFile && !object(value.hooks))) throw new Error('Invalid mcode hooks file.');
  return { file: real, info, value };
}

export async function mcodeHookStatus(file, { launcher = '', platform = process.platform } = {}) {
  try {
    const target = await readJson(file);
    if (!ownHandlers(target.value).length) return 'not installed';
    return EVENTS.every((event) => {
      const expected = mcodeHookEntry(launcher || '__asb_launcher__', platform)[event][0].hooks[0];
      const actual = (documentHooks(target.value)[event] || []).flatMap((group) => group?.hooks || []).filter(ownHandler);
      const windows = platform !== 'win32' || (typeof actual[0]?.commandWindows === 'string'
        && (launcher ? actual[0].commandWindows === expected.commandWindows : actual[0].commandWindows.endsWith(`" agent mcode-hook ${event}`)));
      return actual.length === 1 && actual[0].type === 'command' && actual[0].timeout === 5 && windows
        && (launcher ? actual[0].command === expected.command : actual[0].command.endsWith(`agent mcode-hook ${event}`));
    }) && target.value.enabled === true ? 'installed' : 'changed';
  } catch { return 'invalid settings'; }
}

export async function changeMcodeHook(action, file, { launcher = '', beforeRename, platform = process.platform } = {}) {
  if (action === 'install' && (!launcher || !usableLauncher(launcher, platform))) return 'cannot write';
  if (action === 'install' && !(await fs.stat(path.dirname(file)).catch(() => null))?.isDirectory()) return 'no mcode';
  let target;
  try { target = await readJson(file); } catch { return 'invalid settings'; }
  const hasMine = ownHandlers(target.value).length > 0;
  if (action === 'remove' && !hasMine) return 'not installed';
  const other = withoutMine(target.value), hooks = action === 'install' ? { ...other, ...Object.fromEntries(EVENTS.map((event) =>
    [event, [...(Array.isArray(other[event]) ? other[event] : []), group(event, launcher, platform)]])) } : other;
  const next = nextDocument(target.value, hooks, action === 'install');
  if (action === 'install' && JSON.stringify(next) === JSON.stringify(target.value)) return 'unchanged';
  try { await writeTarget(target, next, { beforeRename }); }
  catch (error) { return error === CHANGED ? 'settings changed' : 'cannot write'; }
  return action === 'install' ? 'installed' : 'removed';
}

export async function mcodeHookSetup(args, { env = process.env, platform = process.platform, log = console.log, error = console.error, beforeRename } = {}) {
  const json = args.includes('--json'), rest = args.filter((arg) => arg !== '--json'), [action, ...flags] = rest;
  let givenFile, givenDir;
  const usage = 'Usage: asb agent mcode-hook install|remove|status [--file <path>] [--data-dir <dir>] [--json]';
  for (let index = 0; index < flags.length; index++) {
    if (flags[index] === '--file') givenFile = flags[++index];
    else if (flags[index] === '--data-dir') givenDir = flags[++index];
    else { error(usage); return 2; }
  }
  if (!['install', 'remove', 'status'].includes(action) || flags.includes(undefined)
    || (givenFile && !path.isAbsolute(givenFile)) || (givenDir && !path.isAbsolute(givenDir))) { error(usage); return 2; }
  const homeDir = env[platform === 'win32' ? 'USERPROFILE' : 'HOME'] || os.homedir();
  const dataDir = givenDir ? path.resolve(givenDir) : mcodeDataDir({ env, homeDir });
  const file = givenFile ? path.resolve(givenFile) : mcodeHooksFile(dataDir);
  const launcher = await mcodeLauncher(env, platform);
  if (action === 'install' && !launcher) { error('Run mcode-hook install from the installed asb.'); return 1; }
  if (action === 'install' && !usableLauncher(launcher, platform)) { error('The installed launcher path cannot run the mcode hook.'); return 1; }
  if (action === 'status') {
    const state = await mcodeHookStatus(file, { launcher, platform });
    log(json ? JSON.stringify({ file, state }) : 'mcode hook (' + file + '): ' + state);
    return 0;
  }
  const result = await changeMcodeHook(action, file, { launcher, beforeRename, platform });
  log(json ? JSON.stringify({ file, result }) : 'mcode hook (' + file + '): ' + result);
  return ['cannot write', 'invalid settings', 'settings changed'].includes(result) ? 1 : 0;
}

export const mcodeMcpFile = (dataDir) => path.join(dataDir, 'mcp.json');
const ownMcpServer = (server, bundle) => Array.isArray(server?.args) && server.args.length === 1 && server.args[0] === bundle;

export async function mcodeMcpStatus(file, { bundle = '', command = '' } = {}) {
  try {
    const target = await readJson(file, false), server = target.value?.mcpServers?.['asb-bridge'];
    if (!server) return { installed: false };
    return { installed: ownMcpServer(server, bundle) && (!command || server.command === command),
      foreign: !ownMcpServer(server, bundle) };
  } catch { return { installed: false, invalid: true }; }
}

export async function changeMcodeMcp(action, dataDir, { bundle, command = '', force = false, beforeRename } = {}) {
  const file = mcodeMcpFile(dataDir);
  if (action === 'install' && (!(await fs.stat(dataDir).catch(() => null))?.isDirectory() || !path.isAbsolute(bundle) || !path.isAbsolute(command))) return 'cannot write';
  let target;
  try { target = await readJson(file, false); } catch { return 'invalid settings'; }
  const current = target.value || {}, servers = current.mcpServers === undefined ? {} : current.mcpServers;
  if (!object(servers)) return 'invalid settings';
  const existing = servers['asb-bridge'];
  if (existing && !ownMcpServer(existing, bundle) && !force) return 'foreign';
  if (action === 'remove' && !existing) return 'not installed';
  if (action === 'remove' && !ownMcpServer(existing, bundle) && !force) return 'foreign';
  const nextServers = { ...servers };
  if (action === 'install') nextServers['asb-bridge'] = { command, args: [bundle], env: {} };
  else delete nextServers['asb-bridge'];
  const next = { ...current, mcpServers: nextServers };
  if (JSON.stringify(next) === JSON.stringify(current)) return 'unchanged';
  try { await writeTarget(target, next, { beforeRename }); }
  catch (error) { return error === CHANGED ? 'settings changed' : 'cannot write'; }
  return action === 'install' ? 'installed' : 'removed';
}
