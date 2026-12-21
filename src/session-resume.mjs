import { spawn as spawnChild } from 'node:child_process';
import { once } from 'node:events';
import os from 'node:os';
import { readdir, readFile, stat as fileStat } from 'node:fs/promises';
import path from 'node:path';
import { findExecutable as locate } from './platform-paths.mjs';
import { PI_SESSION_FILE } from './pi-data.mjs';
import { MCODE_SESSION_ID } from './mcode-live.mjs';

export const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const refused = (message) => ({ result: 'refused', message });

export function createOpenLimit(now = Date.now) {
  const pending = new Set();
  let opened = [];
  return async (reference, open) => {
    const cutoff = now() - 60_000;
    opened = opened.filter((time) => time > cutoff);
    if (pending.has(reference) || pending.size + opened.length >= 3) return { ...refused('busy'), code: 'busy' };
    pending.add(reference);
    try {
      const reply = await open();
      if (reply.result === 'opened') opened.push(now());
      return reply;
    } catch {
      return refused('ASB cannot open this session.');
    } finally {
      pending.delete(reference);
    }
  };
}

export function resumeProgram(provider) {
  return provider === 'claude-desktop-code' ? 'claude' : provider === 'codex' ? 'codex' : provider === 'antigravity' ? 'agy'
    : provider === 'pi' ? 'pi' : provider === 'mcode' ? 'mcode' : null;
}

async function piFile(file, platform, stat) {
  if (typeof file !== 'string' || !(platform === 'win32' ? path.win32 : path).isAbsolute(file) || !file.endsWith('.jsonl')) return false;
  try { return (await stat(file)).isFile(); } catch { return false; }
}

// The argv of each process of this user that runs the program `name`.
export async function programArgs(name, { procDir = '/proc', uid = process.getuid?.() } = {}) {
  const found = [];
  for (const pid of await readdir(procDir)) {
    if (!/^\d+$/.test(pid)) continue;
    const folder = path.join(procDir, pid);
    try {
      if ((await fileStat(folder)).uid !== uid) continue;
      const argv = (await readFile(path.join(folder, 'cmdline'), 'utf8')).split('\0');
      // A Node-run Pi has argv like `node .../cli.js --session <file>`; its session key is the file path.
      const program = name === 'pi' ? argv.some((arg) => path.basename(arg) === 'pi' || arg.endsWith('/pi') || arg.includes('pi-coding-agent'))
        : argv.some((arg) => path.basename(arg) === name);
      if (program) found.push(argv);
    } catch { /* The process ended or its command line is private. */ }
  }
  return found;
}

export async function liveSessionProcess(name, id, options = {}) {
  const wanted = id.toLowerCase();
  return (await programArgs(name, options)).some((argv) => argv.some((arg) => name === 'pi' ? arg === id : arg.toLowerCase() === wanted));
}

// mcode refuses a profile name that is a Windows device name.
function mcodeProfile(dataDir, platform) {
  const base = (platform === 'win32' ? path.win32 : path).basename(dataDir || '');
  if (!base.startsWith('.minimax-')) return [];
  const profile = base.slice(9);
  return /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(profile) && !profile.includes('..') && !profile.endsWith('.')
    && !/^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?$/i.test(profile) ? ['--profile', profile] : [];
}

// A Pi or mcode session opens in a new tab of its own Windows Terminal window, so ASB can find that window by name.
async function resumeOnWindows({ provider, externalId, cwd, title }, file, dataDir, { spawn, findExecutable }) {
  const pi = provider === 'pi';
  const wt = await findExecutable('wt');
  if (!wt) return refused('Windows Terminal is not installed.');
  const pwsh = await findExecutable('pwsh');
  if (!pwsh) return refused('PowerShell 7 is not installed.');
  const name = resumeProgram(provider);
  const binary = await findExecutable(name);
  if (!binary) return refused(`${name} is not installed.`);
  const quote = (value) => `'${value.replaceAll("'", "''")}'`;
  const profile = pi ? [] : mcodeProfile(dataDir, 'win32').map((value, index) => index ? quote(value) : value);
  // The mcode session ID is set only for this one mcode: the tab stays open (-NoExit), and a later mcode there must not take it.
  const run = [`& ${quote(binary)} --session ${quote(pi ? file : externalId)}`, ...profile].join(' ');
  const command = Buffer.from(pi ? run : `$env:ASB_MCODE_SESSION = ${quote(externalId)}; ${run}; Remove-Item Env:ASB_MCODE_SESSION -ErrorAction Ignore`,
    'utf16le').toString('base64');
  const window = pi ? `asb-pi-${externalId.slice(0, 8)}` : `asb-mcode-${externalId.slice(4, 12)}`;
  // wt splits its command line at each `;`, so a folder or a session name must not start a second wt command.
  const wtText = (value) => value.replaceAll(';', '\\;');
  const tabTitle = wtText([...`${pi ? 'Pi' : 'MiniMax Code'}: ${title || ''}`].slice(0, 60).join(''));
  const child = spawn(wt, ['-w', window, 'new-tab', '-d', wtText(cwd), '--title', tabTitle, '--suppressApplicationTitle',
    pwsh, '-NoExit', '-EncodedCommand', command], { env: { ...process.env, ...(pi ? { ASB_PI_WT_WINDOW: window } : { ASB_MCODE_WT_WINDOW: window }) },
    detached: true, stdio: 'ignore', windowsHide: false });
  await once(child, 'spawn');
  child.unref();
  return { result: 'opened' };
}

export async function resumeSession(row, dataDir, {
  platform = process.platform, spawn = spawnChild, findExecutable = locate, stat = fileStat, procDir, uid, homeDir = os.homedir(),
} = {}) {
  const { provider, externalId, cwd } = row;
  const pi = provider === 'pi';
  const mcode = provider === 'mcode';
  if (platform !== 'linux' && !((pi || mcode) && platform === 'win32')) {
    return refused(pi ? 'Opening Pi sessions needs kitty on Linux or Windows Terminal on Windows.'
      : mcode ? 'Opening MiniMax Code sessions needs kitty on Linux or Windows Terminal on Windows.' : 'CLI resume needs kitty on Linux.');
  }
  const name = resumeProgram(provider);
  const file = pi ? row[PI_SESSION_FILE] : '';
  const validId = pi ? await piFile(file, platform, stat) : mcode ? MCODE_SESSION_ID.test(externalId) : UUID.test(externalId);
  if (!name || typeof externalId !== 'string' || !validId) return refused('ASB cannot open this session.');
  if (platform === 'linux' && await liveSessionProcess(name, pi ? file : externalId, { procDir, uid })) return { result: 'live' };
  try {
    if (!(platform === 'win32' ? path.win32 : path).isAbsolute(cwd) || !(await stat(cwd)).isDirectory()) return refused('The session folder is gone.');
  } catch { return refused('The session folder is gone.'); }
  if (platform === 'win32') return resumeOnWindows(row, file, dataDir, { spawn, findExecutable });
  const kitty = await findExecutable('kitty');
  if (!kitty) return refused('kitty is not installed.');
  const binary = await findExecutable(name);
  if (!binary) return refused(`${name} is not installed.`);
  const env = { ...process.env };
  // Claude reads ~/.claude.json only without CLAUDE_CONFIG_DIR. Set to ~/.claude, it reads ~/.claude/.claude.json and starts a first run.
  if (name === 'claude' && path.resolve(dataDir) === path.resolve(homeDir, '.claude')) delete env.CLAUDE_CONFIG_DIR;
  else if (name === 'claude') env.CLAUDE_CONFIG_DIR = dataDir;
  if (name === 'codex') env.CODEX_HOME = dataDir;
  if (mcode) env.ASB_MCODE_SESSION = externalId;
  const action = name === 'claude' ? '--resume' : name === 'codex' ? 'resume' : pi || mcode ? '--session' : '--conversation';
  const child = spawn(kitty, ['--directory', cwd, binary, action, pi ? file : externalId,
    ...(mcode ? mcodeProfile(dataDir, platform) : [])], { env, detached: true, stdio: 'ignore' });
  await once(child, 'spawn');
  child.unref();
  return { result: 'opened' };
}
