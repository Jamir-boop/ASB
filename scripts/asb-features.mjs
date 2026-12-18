import { existsSync } from 'node:fs';
import { lstat, mkdir, readFile, stat, symlink } from 'node:fs/promises';
import { isIPv4 } from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { agyHome, agyHooksFile } from '../src/agy-hook.mjs';
import { QUESTIONS_ONLY } from '../src/claude-hook.mjs';
import { activeMembers, groupPath, validateGroup } from '../src/machine-group.mjs';
import { mcodeDataDir } from '../src/mcode-data.mjs';
import { mcodeHookSetup, mcodeHooksFile, mcodeHookStatus } from '../src/mcode-hook.mjs';
import { phoneSettingsPath } from '../src/phone-gateway.mjs';
import { configDir } from '../src/platform-paths.mjs';
import { writePrivateJson } from '../src/usage-scan-cache.mjs';
import { agyHookSetup, claudeHook, codexHook } from './asb-agent.mjs';
import { ROOT, install, nextSteps, status, statusAgy, statusPi, uninstall } from './asb-bridge.mjs';
import { connectorPath } from './asb-connector.mjs';
import { execFileAsync, firewallState, linuxFirewallLines, readText, rootCommand } from './asb-doctor.mjs';
import { api, main as groupMain, networkText } from './asb-group.mjs';
import { findRunningService } from './asb-instance.mjs';
import { disablePanel, enablePanel, enabledExtensions, gnomeShellMajor, PANEL_UUID } from './asb-package.mjs';

const usage = 'Usage: asb features [list] [--json] | add <id>... [--json] | remove <id>... [--json]';
export const features = [
  { id: 'bridge', name: 'ASB Bridge', page: 'profiles', switch: false },
  { id: 'phone', name: 'Phone access', page: 'phone', switch: false },
  { id: 'phone-answers', name: 'Phone answers and approvals', page: 'phone', switch: true },
  { id: 'agy-sessions', name: 'Antigravity CLI sessions', page: null, switch: true, defaultOn: true, found: 'agy' },
  { id: 'pi-sessions', name: 'Pi sessions', page: null, switch: true, defaultOn: true, found: 'pi' },
  { id: 'panel', name: 'GNOME top bar', page: null, switch: true },
  { id: 'group', name: 'Machine group', page: 'machines', switch: false },
  { id: 'connector', name: 'AI accounts', page: 'ai-accounts', switch: false },
];
export const stateWords = { on: 'on', partial: 'partly on', off: 'off', unavailable: 'not available' };
export const groupHint = (platform) => platform === 'win32'
  ? 'On a machine in the group: asb group invite. Here: asb group join --name <name>, then paste the link.'
  : "On a machine in the group: asb group invite. Here: asb group join '<link>' --name <name>.";
const failure = (message) => Object.assign(new Error(message), { exitCode: 1 });
const KIND_NAMES = { lan: 'home network', zerotier: 'ZeroTier', tailscale: 'Tailscale' };

export const firewallCommand = (addresses, port, node) => `New-NetFirewallRule -DisplayName "ASB engine" -Direction Inbound -Action Allow `
  + `-Protocol TCP -LocalPort ${port} -LocalAddress ${addresses.join(',')} -Program "${node}"`;

async function chooseAddresses(current, parsed, { ask, print }) {
  const listed = current.addresses.map((item) => item.address);
  if (!listed.length) throw failure('No private network address is on this PC. Connect to a network, then run asb setup again.');
  if (parsed.addresses.length) {
    if (parsed.addresses.some((address) => !listed.includes(address)) || new Set(parsed.addresses).size !== parsed.addresses.length) {
      throw failure(`Choose network addresses on this PC: ${listed.join(', ')}.`);
    }
    return parsed.addresses;
  }
  const kept = current.enabled || !parsed.only ? current.bindAddresses.filter((address) => listed.includes(address)) : [];
  const fallback = kept.length ? kept : [(current.addresses.find((item) => item.kind === 'lan') || current.addresses[0]).address];
  if (parsed.yes) return fallback;
  print('Network addresses on this PC:');
  current.addresses.forEach((item, index) => print(`  ${index + 1}. ${item.address} (${KIND_NAMES[item.kind] || item.kind}, ${item.interface})`));
  const defaults = fallback.map((address) => listed.indexOf(address) + 1).join(' ');
  const answer = await ask(`Turn on network access for which addresses? Enter the numbers [${defaults}]: `);
  if (!answer) return fallback;
  const numbers = answer.split(/[\s,]+/).map(Number);
  if (numbers.some((number) => !Number.isInteger(number) || number < 1 || number > listed.length) || new Set(numbers).size !== numbers.length) {
    throw failure(`Enter numbers from 1 to ${listed.length}.`);
  }
  return numbers.map((number) => listed[number - 1]);
}

export async function enablePhone(parsed, context) {
  const { env, platform, print, node, execFile, read, api, find } = context;
  const runtime = context.runtime || await find(env, platform);
  if (!runtime) throw failure('ASB is not running. Start it: asb engine start.');
  const current = await api(runtime, '/api/phone');
  const addresses = await chooseAddresses(current, parsed, context);
  const saved = await api(runtime, '/api/phone/settings', { method: 'POST', body: { enabled: true, bindAddresses: addresses, port: current.port } });
  print(networkText(saved));
  // 3. Plan P15: ASB prints the firewall rule and never runs it.
  if (platform === 'win32') {
    print('Run this command in an administrator PowerShell to let other machines and phones reach ASB:');
    print(`  ${firewallCommand(addresses, saved.port, node)}`);
    print('Windows can already allow node.exe on private networks; then this rule is not needed.');
  } else if (platform === 'linux') {
    // Plan 13 step 4: the firewalld or ufw rule for the chosen addresses.
    const state = await firewallState({ execFile, readFile: read, env });
    const chosen = addresses.map((address) => current.addresses.find((item) => item.address === address));
    const { lines } = await linuxFirewallLines(state, chosen, saved.port, { execFile, root: await rootCommand(env), env });
    for (const line of lines) print(line);
  }
}

export async function setupBridge({ bridgeStatus, bridgeInstall, print }) {
  let state;
  try { state = await bridgeStatus(); }
  catch (error) { throw failure(`ASB cannot check ASB Bridge: ${error.message}`); }
  if (!state.codex.length && !state.claude.detected && !state.opencode.detected) {
    print('ASB did not find Codex, Claude Code, or OpenCode on this PC. To install ASB Bridge later, run: asb setup --only bridge');
    return false;
  }
  let failed = false;
  let existing = false;
  const installed = { codex: false, claude: false, opencode: false };
  const warn = (home, message) => { print(`Warning: ${home}: ${message}`); failed = true; };
  for (const item of state.codex) {
    const home = item.home;
    if (item.plugin.installed) { print(`Codex ${home}: already installed`); existing = true; }
    else if (item.warning) warn(home, item.warning);
    else if (item.bunOnAppServerPath === false) warn(home, 'a running Codex cannot find Bun. Make Bun visible to desktop apps and restart Codex, then run asb setup --only bridge.');
    else {
      try {
        const result = (await bridgeInstall({ codexHomes: [home] })).codex[0];
        if (result.skipped) warn(home, result.warning);
        else if (result.installed) { print(`Codex ${home}: installed`); installed.codex = true; }
      } catch (error) { warn(home, error.message); }
    }
  }
  if (state.claude.detected) {
    const { home, skill } = state.claude;
    if (skill === 'ok' || skill === 'modified') { print(`Claude ${home}: already installed`); existing = true; }
    else if (skill === 'foreign') warn(home, 'skills/bridge is not from ASB. Setup does not change it.');
    else if (skill === 'missing') {
      try { await bridgeInstall({ claudeHome: home }); print(`Claude ${home}: installed`); installed.claude = true; }
      catch (error) { warn(home, error.message); }
    }
  }
  if (state.opencode.detected) {
    const { config, plugin, warning } = state.opencode;
    if (plugin === 'ok' || plugin === 'modified') { print(`OpenCode ${config}: already installed`); existing = true; }
    else if (plugin === 'foreign') warn(config, 'plugins/asb-bridge is not from ASB. Setup does not change it.');
    else if (plugin === 'missing' && warning) warn(config, warning);
    else if (plugin === 'missing') {
      try {
        const result = await bridgeInstall({ opencode: true, opencodeConfig: config });
        print(`OpenCode ${config}: installed ${result.opencode.version}`); installed.opencode = true;
      } catch (error) { warn(config, error.message); }
    }
  }
  if (Object.values(installed).some(Boolean)) for (const line of nextSteps(installed).split('\n')) print(line);
  if (existing) print('Setup does not change an existing ASB Bridge. To see its state, run: asb bridge status');
  return failed;
}

export function featureContext({ env = process.env, platform = process.platform, print = console.log, printError = console.error,
  execFile = (file, args, options) => execFileAsync(file, args, { env, ...options }), read = readText, node = process.execPath,
  find = findRunningService, ...commands } = {}) {
  const home = platform === 'win32' ? env.USERPROFILE : env.HOME;
  // npm links the executable directly, without the per-user install wrapper.
  const agyEnv = platform !== 'win32' && !env.ASB_INSTALLED_LAUNCHER ? { ...env, ASB_INSTALLED_LAUNCHER: path.join(ROOT, 'scripts/asb.mjs') } : env;
  return { env, platform, uid: process.getuid?.(), print, printError, execFile, read, node, find, api, groupMain, claudeHook, codexHook,
    agyHookSetup: (args, options) => agyHookSetup(args, { ...options, env: agyEnv }),
    mcodeHookSetup: (args, options) => mcodeHookSetup(args, { ...options, env: agyEnv, platform }),
    enablePanel, disablePanel, gnomeShellMajor,
    featuresFile: path.join(configDir(env, platform, home), 'features.json'),
    agyStatus: () => statusAgy({ env, platform, home }),
    piStatus: () => statusPi({ env, platform, home }),
    bridgeStatus: () => status({ env, platform, home, claudeHome: env.CLAUDE_CONFIG_DIR || (home && path.join(home, '.claude')) }),
    bridgeInstall: (options) => install({ env, platform, print: () => {}, ...options }),
    bridgeUninstall: (options) => uninstall({ env, platform, ...options }), ...commands };
}

async function settings(file) {
  try { return JSON.parse(await readFile(file, 'utf8')); } catch { return null; }
}

// Count individual targets, but name each app once.
function installation(apps) {
  const values = Object.values(apps).flat();
  const state = values.every((value) => value === 1) ? 'on' : values.some(Boolean) ? 'partial' : 'off';
  const lines = [];
  for (const [installed, text] of [[true, 'Installed'], [false, 'Not installed']]) {
    const names = Object.keys(apps).filter((name) => !apps[name].includes(0.5) && apps[name].every((value) => value === 1) === installed);
    if (names.length) lines.push(`${text} for ${new Intl.ListFormat('en').format(names)}.`);
  }
  if (values.includes(0.5)) lines.push('Claude Code has a questions-only hook.');
  return { state, detail: lines.join(' ') };
}

async function hookTargets(command, { env, platform }) {
  let output, message;
  const code = await command(['status', '--json'], { env, platform, log: (line) => { output = line; }, error: (line) => { message = line; } });
  if (code) throw failure(message || 'Cannot check the hook.');
  return JSON.parse(output).targets.filter(({ state }) => state !== 'not found');
}

async function featureState(id, context) {
  const { env, platform, execFile } = context;
  if (id === 'bridge') {
    const bridge = await context.bridgeStatus();
    const { codex, claude, opencode } = bridge;
    const apps = {};
    if (codex.length) apps.Codex = codex.map(({ plugin }) => Number(plugin.installed));
    if (claude.detected) apps['Claude Code'] = [Number(['ok', 'modified'].includes(claude.skill))];
    if (opencode.detected) apps.OpenCode = [Number(['ok', 'modified'].includes(opencode.plugin))];
    const info = Object.keys(apps).length ? installation(apps)
      : { state: 'unavailable', detail: 'ASB did not find Codex, Claude Code, or OpenCode.' };
    return { ...info, bridge };
  }
  if (id === 'phone') {
    const phone = await settings(phoneSettingsPath(env, platform));
    const addresses = phone?.bindAddresses;
    return phone?.enabled === true && Array.isArray(addresses) && addresses.length && addresses.every(isIPv4)
      ? { state: 'on', detail: `On for ${addresses.join(', ')}.` }
      : { state: 'off', detail: 'Phones and other machines cannot reach ASB.' };
  }
  if (id === 'phone-answers') {
    const apps = {}, hooks = [];
    for (const [name, hook] of [['Claude Code', context.claudeHook], ['Codex', context.codexHook]]) {
      const targets = await hookTargets(hook, context);
      if (!targets.length) continue;
      hooks.push(hook);
      apps[name] = targets.map(({ state }) => state === QUESTIONS_ONLY ? 0.5 : Number(state === 'installed'));
    }
    if (!hooks.length) return { state: 'unavailable', detail: 'ASB did not find Claude Code or Codex.' };
    return { ...installation(apps), hooks };
  }
  if (id === 'agy-sessions') {
    const folder = path.dirname(path.dirname(agyHooksFile(agyHome(env, platform))));
    if (!(await stat(folder).catch(() => null))?.isDirectory()) return { state: 'unavailable', detail: 'agy has not run for this user.' };
    const targets = await hookTargets(context.agyHookSetup, context);
    const { state } = targets.find(({ kind }) => kind === 'hooks');
    const registered = platform === 'linux' ? Boolean((await context.agyStatus()).registered) : null;
    const on = state === 'installed' && registered !== false;
    const off = state === 'not installed' && !registered;
    const detail = `The agy hook is ${state}.` + (registered === null ? '' : ` ASB Bridge is ${registered ? '' : 'not '}registered.`);
    return { state: on ? 'on' : off ? 'off' : 'partial', detail, hooks: [context.agyHookSetup], registered };
  }
  if (id === 'pi-sessions') {
    const pi = await context.piStatus();
    if (!pi.detected) return { state: 'unavailable', detail: 'Pi is not installed.' };
    const words = { current: 'is installed', old: 'is out of date', missing: 'is not installed', modified: 'folder was changed. ASB does not change it' };
    return { state: pi.extension === 'missing' ? 'off' : pi.extension === 'current' ? 'on' : 'partial',
      detail: `The ASB Pi extension ${words[pi.extension]}.`, pi };
  }
  if (id === 'panel') {
    if (platform !== 'linux' || await context.gnomeShellMajor({ execFile }) < 45) {
      return { state: 'unavailable', detail: 'Needs GNOME Shell 45 or later.' };
    }
    const list = await enabledExtensions({ execFile }).catch(() => null);
    return list?.includes(PANEL_UUID) ? { state: 'on', detail: 'Shows the sessions that need you in the GNOME top bar.' }
      : { state: 'off', detail: 'Shows the sessions that need you in the GNOME top bar.', unreadable: !list };
  }
  if (id === 'group') {
    // Read only: loadGroup would move an invalid file, and a list must change nothing.
    const group = await settings(groupPath(env));
    if (!group) return { state: 'off', detail: 'Not in a group.' };
    if (!validateGroup(group)) return { state: 'off', detail: 'group.json is not valid.' };
    const count = activeMembers(group).length;
    return { state: 'on', detail: count === 1 ? '1 machine.' : `${count} machines.` };
  }
  const config = await settings(connectorPath(env, platform));
  const count = config?.schema === 2 && config.connectors && typeof config.connectors === 'object' && !Array.isArray(config.connectors)
    ? Object.keys(config.connectors).length : config?.schema === 1 && config.deviceId ? 1 : 0;
  return count ? { state: 'on', detail: count === 1 ? '1 account paired.' : `${count} accounts paired.` }
    : { state: 'off', detail: 'No accounts paired.' };
}

export async function listFeatures(context) {
  const bridge = Promise.resolve().then(context.bridgeStatus);
  context = { ...context, bridgeStatus: () => bridge, agyStatus: async () => (await bridge).agy || { registered: false },
    piStatus: async () => (await bridge).pi || { detected: false } };
  return Promise.all(features.map(async ({ defaultOn, found, ...feature }) => {
    try {
      const { state, detail } = await featureState(feature.id, context);
      return { ...feature, state, detail };
    } catch { return { ...feature, state: 'unavailable', detail: `Cannot check ${feature.name}.` }; }
  }));
}

async function change(id, add, context, current) {
  const { env, platform, execFile, print } = context;
  if (id === 'group') return { result: 'manual', detail: add ? groupHint(platform) : 'To leave the group, run: asb group leave.' };
  if (id === 'connector') return { result: 'manual', detail: add
    ? 'Open Preferences > AI accounts, or run: asb connector pair --title <title>.'
    : 'To remove an account, run: asb connector unpair --name <label>.' };
  const { state, detail, bridge, hooks, registered, unreadable, pi } = current || await featureState(id, context);
  if (state === 'unavailable') return { result: 'unavailable', detail };
  if (pi) {
    if (!add) {
      if (state === 'off') return { result: 'unchanged', detail };
      await context.bridgeUninstall({ pi: true });
      return { result: 'done', detail: 'Removed. Running Pi sessions keep it until they end.' };
    }
    if (state === 'on') return { result: 'unchanged', detail, folder: pi.directory };
    const result = (await context.bridgeInstall({ pi: true })).pi;
    return { result: result.changed ? 'done' : 'unchanged', detail: result.changed ? 'Start new Pi sessions to use it.' : detail, folder: result.directory };
  }
  const lines = [];
  const log = (line) => { lines.push(...line.split('\n')); print(line); };
  if (bridge) {
    if (add) {
      let installed = false;
      const failed = await setupBridge({ bridgeStatus: () => bridge, print: log, bridgeInstall: async (options) => {
        const result = await context.bridgeInstall(options);
        installed ||= !options.codexHomes || result.codex[0].installed;
        return result;
      } });
      return { result: failed ? 'failed' : installed ? 'done' : 'unchanged', detail: context.json ? lines.join(' ')
        : failed ? 'Some apps are not set up.' : installed ? 'Installed.' : 'Already installed.' };
    }
    const result = await context.bridgeUninstall({ codexHomes: bridge.codex.map(({ home }) => home),
      claudeHome: bridge.claude.detected ? bridge.claude.home : null, opencode: bridge.opencode.detected,
      opencodeConfig: bridge.opencode.detected ? bridge.opencode.config : null });
    const warnings = result.codex.filter((item) => item.skipped).map((item) => `Warning: ${item.home}: ${item.warning}`);
    if (result.opencode) warnings.push('Restart OpenCode to unload the ASB Bridge plugin.');
    return { result: result.codex.some((item) => item.skipped) ? 'failed' : 'done', detail: warnings.join(' ') || 'Removed.' };
  }
  if (hooks) {
    let failed = false;
    for (const hook of hooks) {
      const code = await hook([add ? 'install' : 'remove'], { env, platform, log, error: log });
      if (code) failed = true;
    }
    if (typeof registered === 'boolean' && registered !== add && (!add || !failed)) {
      if (add) await context.bridgeInstall({ agy: true });
      else await context.bridgeUninstall({ agy: true });
      log(`agy Bridge: ${add ? 'registered' : 'removed'}`);
    }
    const changed = lines.some((line) => !/(?:^|: )(unchanged|not installed|not found|other|no agy)$/.test(line));
    if (add && changed && !failed) lines.push(`Start new ${id === 'agy-sessions' ? 'agy' : 'Claude Code and Codex'} sessions to use it.`);
    return { result: failed ? 'failed' : changed ? 'done' : 'unchanged', detail: lines.join(' ') };
  }
  if (id === 'phone') {
    if (add) {
      await enablePhone(context.parsed || { yes: true, addresses: [] }, { ...context, print: log });
      return { result: 'done', detail: context.json ? lines.join(' ') : 'Phone access is on.' };
    }
    const code = await context.groupMain(['network', 'disable'], { env, platform, print: log, printError: log });
    return code ? { result: 'failed', detail: lines.join(' ') } : { result: 'done', detail: 'Phone access is off. Paired phones are kept.' };
  }
  if (!add) {
    if (state === 'off' && !unreadable) return { result: 'unchanged', detail };
    return await context.disablePanel({ execFile }) ? { result: 'done', detail: 'The top bar is off.' }
      : { result: 'failed', detail: 'Turn off ASB in the Extensions app.' };
  }
  const relative = path.join('gnome-shell', 'extensions', PANEL_UUID);
  const extension = path.join(env.XDG_DATA_HOME || path.join(env.HOME, '.local', 'share'), relative);
  let linked = false;
  if (![extension, path.join('/usr/share', relative), path.join('/usr/local/share', relative)].some(existsSync)) {
    await mkdir(path.dirname(extension), { recursive: true });
    try { await symlink(path.join(ROOT, 'gnome-shell'), extension); linked = true; }
    catch (error) { if (error.code !== 'EEXIST') throw error; }
  }
  if (!await context.enablePanel({ execFile })) return { result: 'failed', detail: 'Turn on ASB in the Extensions app.' };
  if (!linked && state === 'on') return { result: 'unchanged', detail };
  return { result: 'done', detail: 'Restart GNOME Shell to show it: on X11, press Alt+F2, type r, and press Enter. On Wayland, log out and log in again.' };
}

async function rememberedOff({ featuresFile }) {
  try {
    if (!(await lstat(featuresFile)).isFile()) throw new Error();
    const data = JSON.parse(await readFile(featuresFile, 'utf8'));
    if (data?.version === 1 && Array.isArray(data.off) && data.off.every((id) => typeof id === 'string' && /^[a-z0-9]+(-[a-z0-9]+)*$/.test(id))) {
      return new Set(data.off);
    }
  } catch (error) {
    if (error.code === 'ENOENT') return new Set();
  }
  throw failure('Cannot read features.json. Check the file before you change the default features.');
}

export async function defaultFeatures(context) {
  try {
    const off = await rememberedOff(context);
    return features.filter(({ id, defaultOn }) => defaultOn && !off.has(id));
  } catch (error) {
    context.print(`Warning: ${error.message}`);
    return [];
  }
}

// `update`: an install or update of the package (not `asb setup`); it names the folder of a new Pi extension once.
export async function addDefaultFeatures(context, selected = [], { update = false } = {}) {
  if (context.uid === 0) {
    context.print('Skipped default features: running as root. Run asb setup --yes as your user to add them.');
    return;
  }
  await refreshMcodeHook(context);
  for (const { id, name, found = id } of await defaultFeatures(context)) {
    if (selected.includes(id)) continue;
    try {
      const current = await featureState(id, context);
      if (!['off', 'partial'].includes(current.state)) continue;
      const { result, detail, folder } = await change(id, true, { ...context, print: () => {} }, current);
      if (result === 'failed') throw failure(detail);
      if (update && id === 'pi-sessions') {
        if (current.state === 'off' && result === 'done') context.print(`ASB added its Pi extension to ${folder}. To turn it off: asb features remove pi-sessions`);
      } else context.print(`Turned on: ${name} (${found} found). To turn it off: asb features remove ${id}.`);
    } catch (error) { context.print(`Warning: ${name}: ${error.message}`); }
  }
}

// An ASB mcode hook that is not current (an older ASB wrote no `"enabled": true`, so mcode ran none of it) is installed again.
// A user without the ASB mcode hook gets no change. A top-level `enabled: false` is the user's choice (true also turns on their
// other hooks in the file), so only the explicit install command changes it.
async function refreshMcodeHook({ env, platform, print, mcodeHookSetup: setupHook }) {
  const file = mcodeHooksFile(mcodeDataDir({ env, homeDir: platform === 'win32' ? env.USERPROFILE : env.HOME }));
  if (await mcodeHookStatus(file, { platform }) !== 'changed') return;
  const enabled = await readFile(file, 'utf8').then((text) => JSON.parse(text).enabled, () => undefined);
  if (enabled === false) {
    print('The mcode hooks file has enabled: false, so mcode runs no ASB hook. Run: asb agent mcode-hook install');
    return;
  }
  const code = await setupHook(['install'], { log: () => {}, error: () => {} });
  print(code ? 'Warning: ASB could not update its mcode hook. Run: asb agent mcode-hook install'
    : 'Updated the ASB mcode hook. Start new mcode sessions to use it.');
}

export async function changeFeatures(ids, action, context) {
  const results = [];
  for (const id of ids) {
    let value;
    const feature = features.find((item) => item.id === id);
    try {
      if (feature.defaultOn) {
        const off = await rememberedOff(context);
        if (off.has(id) !== (action === 'remove')) {
          if (action === 'remove') off.add(id);
          else off.delete(id);
          await writePrivateJson(context.featuresFile, { version: 1, off: [...off] }, context);
        }
      }
      value = await change(id, action === 'add', context);
    } catch (error) { value = { result: 'failed', detail: error.message }; }
    results.push({ id, ...value });
    context.print(`${feature.name}: ${value.detail}`);
  }
  return results;
}

export async function main(args = process.argv.slice(2), options = {}) {
  const context = featureContext(options);
  const { print, printError } = context;
  const json = args.at(-1) === '--json';
  const [action = 'list', ...ids] = json ? args.slice(0, -1) : args;
  if (action === 'list' && !ids.length) {
    const rows = await listFeatures(context);
    if (json) print(JSON.stringify({ features: rows }));
    else for (const row of rows) print(`${row.name}: ${stateWords[row.state]}. ${row.detail}`);
    return 0;
  }
  if (!['add', 'remove'].includes(action) || !ids.length || ids.some((id) => !features.some((item) => item.id === id))) {
    printError(usage); return 2;
  }
  const results = await changeFeatures(ids, action, { ...context, json, print: json ? () => {} : print });
  if (json) print(JSON.stringify({ results }));
  return results.some(({ result }) => result === 'failed' || result === 'unavailable') ? 1 : 0;
}

export async function runPostinstall({ env = process.env, makeContext = featureContext, add = addDefaultFeatures, warn = console.error } = {}) {
  try {
    if (env.npm_config_global === 'true') {
      await add(makeContext({ env: { ...env, ASB_INSTALLED_LAUNCHER: '' } }), [], { update: true });
    }
  } catch (error) { warn(`Warning: ASB default features: ${error?.message ?? error}`); }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = process.env.npm_lifecycle_event === 'postinstall' ? await runPostinstall() : await main();
}
