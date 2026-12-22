import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { lstatSync, mkdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { z } from 'zod';
import { AGY_LISTEN_ON, agyProcessStart, windowsProcessStart, type AgyIdentity } from '../../src/antigravity-data.mjs';
import { stateDir } from '../../src/platform-paths.mjs';
import { isWindows, ownedJson, privateDirectory } from './platform';

const pid = z.number().int().min(2).max(0x7fffffff);
const ticks = z.string().regex(/^\d{1,20}$/);
const kittyId = z.string().regex(/^\d{1,10}$/).optional();
export const keeperParent = z.strictObject({ agyPid: pid, agyStartTicks: ticks, kittyPid: kittyId, kittyWindowId: kittyId,
  kittyListenOn: z.string().max(300).regex(AGY_LISTEN_ON).optional() });
const keeper = z.strictObject({ pid, startTicks: ticks });
const allowed = new Set(['HOME', 'USER', 'LOGNAME', 'PATH', 'XDG_RUNTIME_DIR', 'XDG_STATE_HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME',
  'CLAUDE_CONFIG_DIR', 'KITTY_WINDOW_ID', 'KITTY_PID', 'KITTY_LISTEN_ON', 'ASB_MCODE_SESSION', 'ASB_MCODE_WT_WINDOW', 'WT_SESSION',
  'MINIMAX_DATA_DIR', 'MAVIS_DATA_DIR', 'MINIMAX_PROFILE',
  ...isWindows() ? ['SYSTEMROOT', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP', 'COMSPEC', 'PATHEXT'] : []]);
export const keeperEnv = (env: NodeJS.ProcessEnv) => Object.fromEntries(Object.entries(env)
  .filter(([name]) => allowed.has(isWindows() ? name.toUpperCase() : name)));

export const mcodeState = (env: NodeJS.ProcessEnv, home: string, windows = isWindows()) =>
  join(windows ? stateDir(env, 'win32', home) : join(home, '.local', 'state'), 'asb-bridge', 'mcode');

export function keeperFile(state: string, identity: AgyIdentity, startOf = isWindows() ? windowsProcessStart : agyProcessStart) {
  mkdirSync(state, { recursive: true, mode: 0o700 });
  privateDirectory(state);
  const file = join(state, `keeper-${identity.agyPid}-${identity.agyStartTicks}.json`);
  function read() {
    try {
      const stat = lstatSync(file);
      if (!stat.isFile() || (!isWindows() && (stat.uid !== process.getuid!() || (stat.mode & 0o7777) !== 0o600))) return;
      if (!stat.size && Date.now() - stat.mtimeMs < 10_000) return 'claim' as const;
      if (!stat.size) return;
      return keeper.parse(ownedJson(file, 256));
    } catch { return; }
  }
  function matches(owner: z.infer<typeof keeper>) {
    const row = read();
    return row && row !== 'claim' && row.pid === owner.pid && row.startTicks === owner.startTicks;
  }
  async function published() {
    let row = read();
    for (let i = 0; row === 'claim' && i < 50; i++) { await Bun.sleep(100); row = read(); }
    return row === 'claim' ? undefined : row;
  }
  async function start(bundle: string, env: NodeJS.ProcessEnv) {
    const claim = () => writeFileSync(file, '', { flag: 'wx', mode: 0o600 });
    try { claim(); } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error;
      const old = read();
      if (old === 'claim') return;
      if (old) {
        if (await startOf(old.pid) === old.startTicks || !matches(old)) return;
      } else {
        const stat = lstatSync(file);
        if (stat.size || !stat.isFile() || Date.now() - stat.mtimeMs < 10_000) return;
      }
      rmSync(file);
      claim();
    }
    const temp = `${file}.${randomUUID()}.tmp`;
    try {
      const child = spawn(process.execPath, ['--no-env-file', bundle, '--keep', JSON.stringify(identity)],
        { detached: true, windowsHide: true, stdio: 'ignore', env: keeperEnv(env) });
      child.on('error', () => {});
      child.unref();
      const startTicks = child.pid && await startOf(child.pid);
      if (!startTicks || read() !== 'claim') return;
      writeFileSync(temp, JSON.stringify({ pid: child.pid, startTicks }), { flag: 'wx', mode: 0o600 });
      renameSync(temp, file);
    } finally {
      rmSync(temp, { force: true });
      if (read() === 'claim') rmSync(file, { force: true });
    }
  }
  async function handover(signal = (pid: number) => process.kill(pid, 'SIGTERM')) {
    const owner = await published();
    if (!owner || await startOf(owner.pid) !== owner.startTicks || !matches(owner)) return;
    // Windows has no POSIX owner/mode check or catchable SIGTERM. Revoke the claim instead.
    if (isWindows()) rmSync(file);
    else try { signal(owner.pid); } catch { return; }
    for (let i = 0; i < 50; i++) {
      if (!isWindows() && !matches(owner)) break;
      if (await startOf(owner.pid) !== owner.startTicks) break;
      await Bun.sleep(100);
    }
  }
  return { start, handover, published, matches, remove(owner: z.infer<typeof keeper>) { if (matches(owner)) rmSync(file); } };
}
