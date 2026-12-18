import { spawn as spawnChild } from 'node:child_process';
import { once } from 'node:events';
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

function mcodeProfile(dataDir) {
  const base = path.basename(dataDir || '');
  if (!base.startsWith('.minimax-')) return [];
  const profile = base.slice(9);
  return /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(profile) ? ['--profile', profile] : [];
}

// A Pi session opens in a new tab of its own Windows Terminal window, so phase 2 can find that window by name.
async function resumePiOnWindows({ externalId, cwd, title }, file, { spawn, findExecutable }) {
  const wt = await findExecutable('wt');
  if (!wt) return refused('Windows Terminal is not installed.');
  const pwsh = await findExecutable('pwsh');
  if (!pwsh) return refused('PowerShell 7 is not installed.');
  const pi = await findExecutable('pi');
  if (!pi) return refused('pi is not installed.');
  const quote = (value) => `'${value.replaceAll("'", "''")}'`;
  const command = Buffer.from(`& ${quote(pi)} --session ${quote(file)}`, 'utf16le').toString('base64');
  const window = `asb-pi-${externalId.slice(0, 8)}`;
  // wt splits its command line at each `;`, so a folder or a session name must not start a second wt command.
  const wtText = (value) => value.replaceAll(';', '\\;');
  const tabTitle = wtText([...`Pi: ${title || ''}`].slice(0, 60).join(''));
  const child = spawn(wt, ['-w', window, 'new-tab', '-d', wtText(cwd), '--title', tabTitle, '--suppressApplicationTitle',
    pwsh, '-NoExit', '-EncodedCommand', command], { env: { ...process.env, ASB_PI_WT_WINDOW: window }, detached: true, stdio: 'ignore', windowsHide: false });
  await once(child, 'spawn');
  child.unref();
  return { result: 'opened' };
}

export async function resumeSession(row, dataDir, {
  platform = process.platform, spawn = spawnChild, findExecutable = locate, stat = fileStat, procDir, uid,
} = {}) {
  const { provider, externalId, cwd } = row;
  const pi = provider === 'pi';
  const mcode = provider === 'mcode';
  if (platform !== 'linux' && !(pi && platform === 'win32')) {
    return refused(pi ? 'Opening Pi sessions needs kitty on Linux or Windows Terminal on Windows.' : 'CLI resume needs kitty on Linux.');
  }
  const name = resumeProgram(provider);
  const file = pi ? row[PI_SESSION_FILE] : '';
  const validId = pi ? await piFile(file, platform, stat) : mcode ? MCODE_SESSION_ID.test(externalId) : UUID.test(externalId);
  if (!name || typeof externalId !== 'string' || !validId) return refused('ASB cannot open this session.');
  if (platform === 'linux' && await liveSessionProcess(name, pi ? file : externalId, { procDir, uid })) return { result: 'live' };
  try {
    if (!(platform === 'win32' ? path.win32 : path).isAbsolute(cwd) || !(await stat(cwd)).isDirectory()) return refused('The session folder is gone.');
  } catch { return refused('The session folder is gone.'); }
  if (platform === 'win32') return resumePiOnWindows(row, file, { spawn, findExecutable });
  const kitty = await findExecutable('kitty');
  if (!kitty) return refused('kitty is not installed.');
  const binary = await findExecutable(name);
  if (!binary) return refused(`${name} is not installed.`);
  const env = { ...process.env };
  if (name === 'claude') env.CLAUDE_CONFIG_DIR = dataDir;
  if (name === 'codex') env.CODEX_HOME = dataDir;
  const action = name === 'claude' ? '--resume' : name === 'codex' ? 'resume' : pi || mcode ? '--session' : '--conversation';
  const child = spawn(kitty, ['--directory', cwd, binary, action, pi ? file : externalId,
    ...(mcode ? mcodeProfile(dataDir) : [])], { env, detached: true, stdio: 'ignore' });
  await once(child, 'spawn');
  child.unref();
  return { result: 'opened' };
}
