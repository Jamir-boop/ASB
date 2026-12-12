import { spawn as spawnChild } from 'node:child_process';
import { once } from 'node:events';
import { readdir, readFile, stat as fileStat } from 'node:fs/promises';
import path from 'node:path';
import { findExecutable as locate } from './platform-paths.mjs';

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
  return provider === 'claude-desktop-code' ? 'claude' : provider === 'codex' ? 'codex' : provider === 'antigravity' ? 'agy' : null;
}

export async function liveSessionProcess(name, id, { procDir = '/proc', uid = process.getuid() } = {}) {
  const wanted = id.toLowerCase();
  for (const pid of await readdir(procDir)) {
    if (!/^\d+$/.test(pid)) continue;
    const folder = path.join(procDir, pid);
    try {
      if ((await fileStat(folder)).uid !== uid) continue;
      const argv = (await readFile(path.join(folder, 'cmdline'), 'utf8')).split('\0');
      if (argv.some((arg) => path.basename(arg) === name) && argv.some((arg) => arg.toLowerCase() === wanted)) return true;
    } catch { /* The process ended or its command line is private. */ }
  }
  return false;
}

export async function resumeSession({ provider, externalId, cwd }, dataDir, {
  platform = process.platform, spawn = spawnChild, findExecutable = locate, stat = fileStat, procDir, uid,
} = {}) {
  if (platform !== 'linux') return refused('CLI resume needs kitty on Linux.');
  const name = resumeProgram(provider);
  if (!name || typeof externalId !== 'string' || !UUID.test(externalId)) return refused('ASB cannot open this session.');
  if (await liveSessionProcess(name, externalId, { procDir, uid })) return { result: 'live' };
  try {
    if (!path.isAbsolute(cwd) || !(await stat(cwd)).isDirectory()) return refused('The session folder is gone.');
  } catch { return refused('The session folder is gone.'); }
  const kitty = await findExecutable('kitty');
  if (!kitty) return refused('kitty is not installed.');
  const binary = await findExecutable(name);
  if (!binary) return refused(`${name} is not installed.`);
  const env = { ...process.env };
  if (name === 'claude') env.CLAUDE_CONFIG_DIR = dataDir;
  if (name === 'codex') env.CODEX_HOME = dataDir;
  const action = name === 'claude' ? '--resume' : name === 'codex' ? 'resume' : '--conversation';
  const child = spawn(kitty, ['--directory', cwd, binary, action, externalId], { env, detached: true, stdio: 'ignore' });
  await once(child, 'spawn');
  child.unref();
  return { result: 'opened' };
}
