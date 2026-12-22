import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { validAgyRecord, readRecord, AGY_LISTEN_ON, powershell, windowsAncestor } from './antigravity-data.mjs';
import { expandHome, recordsDir } from './platform-paths.mjs';

// Kept here, not in mcode-data.mjs, so that mcode-data.mjs can import this module without an import cycle.
export const MCODE_SESSION_ID = /^mvs_[0-9a-f]{32}$/;
// The Bridge, the peer registry, and the relay take only UUIDs: an mcode receiver registers under UUID v5 of `mcode:<mvs_...>`,
// in the namespace of opencodeBridgeId (bridge/src/opencode-host.ts); the prefix keeps the two apart.
export function mcodeBridgeId(mcodeSessionId) {
  const ns = Buffer.from('a5b8c9d0-1e2f-4a3b-8c7d-9e0f1a2b3c4d'.replace(/-/g, ''), 'hex');
  const hash = createHash('sha1').update(ns).update(`mcode:${mcodeSessionId}`, 'utf8').digest();
  hash[6] = (hash[6] & 0x0f) | 0x50;
  hash[8] = (hash[8] & 0x3f) | 0x80;
  const hex = hash.subarray(0, 16).toString('hex');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
// mcode strips XDG variables from hook environments, so Linux always uses the default state folder on both sides.
export const mcodeRecordsDir = (env = process.env, homeDir = os.homedir(), platform = process.platform) => platform === 'win32'
  ? recordsDir('mcode', env, homeDir, platform) : path.join(homeDir, '.local', 'state', 'asb', 'mcode');
export function mcodeDataDir({ env = process.env, homeDir = os.homedir() } = {}) {
  const override = env.MINIMAX_DATA_DIR?.trim() || env.MAVIS_DATA_DIR?.trim();
  const profile = env.MINIMAX_PROFILE?.trim();
  return path.resolve(expandHome(override || path.join(homeDir, profile && profile !== 'default' ? `.minimax-${profile}` : '.minimax'), homeDir));
}
export const mcodeStoreFile = (dataDir) => path.join(dataDir, 'v2', 'sqlite', 'runtime-state.sqlite');
// The `status` values of a session in that store after its turn ended.
export const MCODE_ENDED = ['idle', 'error', 'aborted', 'interrupted'];
const statFields = (text) => text.slice(text.lastIndexOf(') ') + 2).split(' ');
const readProc = (pid, name) => fs.readFile('/proc/' + pid + '/' + name, 'utf8');
const digits = (value, max) => typeof value === 'string' && new RegExp('^[0-9]{1,' + max + '}$').test(value);

export async function mcodeProcess(parentPid = process.ppid, read = readProc) {
  try {
    let pid = parentPid;
    for (let level = 0; level < 10; level++) {
      const current = Number(statFields(await read(pid, 'stat'))[1]);
      if (!Number.isInteger(current) || current <= 1) return null;
      pid = current;
      const argv = (await read(pid, 'cmdline')).split(String.fromCharCode(0));
      if (!argv.some((arg) => ['mcode', 'minimax-code'].includes(path.basename(arg)) || arg.includes('.minimax-code'))) continue;
      const ticks = statFields(await read(pid, 'stat'))[19];
      if (!/^[0-9]{1,20}$/.test(ticks || '')) return null;
      const record = { agyPid: pid, agyStartTicks: ticks };
      const environ = (await read(pid, 'environ')).split(String.fromCharCode(0));
      for (const item of environ) {
        const index = item.indexOf('=');
        const key = item.slice(0, index), value = item.slice(index + 1);
        if (key === 'KITTY_WINDOW_ID' && digits(value, 10)) record.kittyWindowId = value;
        if (key === 'KITTY_PID' && digits(value, 10)) record.kittyPid = value;
        if (key === 'KITTY_LISTEN_ON' && value.length <= 300 && AGY_LISTEN_ON.test(value)) record.kittyListenOn = value;
      }
      return record;
    }
  } catch { /* The process ended or its command line is private. */ }
  return null;
}

// On Windows mcode runs as node.exe with `...\@minimax-ai\code\cli.js` (the npm shim mcode.cmd starts it). The hook runs as
// mcode node.exe -> cmd.exe -> node.exe (asb), and the Bridge as mcode node.exe -> bun.exe: the first such node.exe from `pid` up.
export const mcodeWindowsProcess = (pid, run) => windowsAncestor(pid,
  String.raw`$x.Name -ieq 'node.exe' -and $x.CommandLine -match '[\\/]@minimax-ai[\\/]code[\\/]'`, 5, run);

// The session IDs after `--session` in the command lines of the mcode node.exe processes: one CIM scan. Only the IDs leave PowerShell.
export async function mcodeWindowsSessions(run) {
  const script = String.raw`Get-CimInstance Win32_Process -Filter "Name='node.exe'" -ErrorAction Stop | ForEach-Object {
  if ($_.CommandLine -match '[\\/]@minimax-ai[\\/]code[\\/]' -and $_.CommandLine -match '\s--session\s+["'']?(mvs_[0-9a-fA-F]{32})(?![0-9a-zA-Z_])') { $Matches[1] }
}`;
  return new Set((await powershell(script, run)).split(/\r?\n/).map((line) => line.toLowerCase()).filter((line) => MCODE_SESSION_ID.test(line)));
}

// The Windows Terminal values that the mcode Bridge (an MCP child of mcode, which gets the full env) saves next to the hook record:
// the window name of a session that ASB opened (src/session-resume.mjs), and the tab GUID. The hook env has neither.
export const MCODE_WT_WINDOW = /^asb-mcode-[0-9a-f]{8}$/;
export const MCODE_WT_SESSION = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
export const mcodeWtFile = (dir, id) => path.join(dir, `${id}.wt.json`);

// The time of the last `ask_user` call of a session: the hook saves `{ askAtMs }` next to its record before it sends the question.
// The TUI `ask_user` ends the turn, so the Stop record replaces the time of the record itself. A separate file keeps the record keys
// that older Bridge bundles accept.
export const mcodeAskFile = (dir, id) => path.join(dir, `${id}.ask.json`);
export async function readMcodeAskAtMs(dir, id, platform = process.platform) {
  if (typeof id !== 'string' || !MCODE_SESSION_ID.test(id) || !dir) return null;
  const value = await readRecord(mcodeAskFile(dir, id), platform);
  return Number.isSafeInteger(value?.askAtMs) && value.askAtMs > 0 ? value.askAtMs : null;
}

// The `.wt.json` file of a session, or null: it must name the same mcode process (PID and start ticks) as `identity`.
export async function readMcodeWt(dir, id, identity, platform = process.platform) {
  if (!MCODE_SESSION_ID.test(id) || !identity?.agyPid) return null;
  const value = await readRecord(mcodeWtFile(dir, id), platform);
  if (!value || typeof value !== 'object' || value.agyPid !== identity.agyPid || value.agyStartTicks !== identity.agyStartTicks) return null;
  const wtWindow = typeof value.wtWindow === 'string' && MCODE_WT_WINDOW.test(value.wtWindow) ? value.wtWindow : undefined;
  const wtSession = typeof value.wtSession === 'string' && MCODE_WT_SESSION.test(value.wtSession) ? value.wtSession : undefined;
  return wtWindow || wtSession ? { wtWindow, wtSession } : null;
}

export async function readMcodeRecords(dataDir, homeDir = os.homedir()) {
  const records = [];
  for (const name of await fs.readdir(dataDir).catch(() => [])) {
    const id = name.slice(0, -5);
    if (!name.endsWith('.json') || !MCODE_SESSION_ID.test(id) || id !== id.toLowerCase()) continue;
    const record = await readRecord(path.join(dataDir, name));
    if (validAgyRecord(record, id, homeDir)) records.push(record);
  }
  return records;
}
