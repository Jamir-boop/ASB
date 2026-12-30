import { execFile } from 'node:child_process';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

export const AGY_LISTEN_ON = /^unix:(?:\/|@)[^\x00-\x1f\x7f]+$/;
export const PI_SESSION_ID = /^[A-Za-z0-9_-]{1,128}$/;
export const PI_WT_SESSION = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
export const PI_WT_WINDOW = /^asb-pi-[A-Za-z0-9_-]{1,8}$/;

export function piRecordsDir(env = process.env, home = os.homedir(), platform = process.platform) {
  if (platform === 'win32') {
    const base = env.LOCALAPPDATA && path.win32.isAbsolute(env.LOCALAPPDATA) ? env.LOCALAPPDATA : path.win32.join(home, 'AppData', 'Local');
    return path.win32.join(base, 'asb', 'state', 'pi');
  }
  return path.posix.join(env.XDG_STATE_HOME || path.posix.join(home, '.local', 'state'), 'asb', 'pi');
}

export async function agyProcessStart(pid: number) {
  try {
    if ((await fs.stat(`/proc/${pid}`)).uid !== process.getuid?.()) return null;
    const fields = (await fs.readFile(`/proc/${pid}/stat`, 'utf8')).split(') ').pop()!.split(' ');
    return fields[0] === 'Z' ? null : fields[19] ?? null;
  } catch { return null; }
}

// Pi caches its own start ticks. PowerShell 5.1 needs the script as UTF-16LE base64.
export async function windowsProcessStart(pid: number) {
  if (!Number.isInteger(pid) || pid <= 1 || pid > 0xffffffff) return null;
  try {
    if (!process.kill(pid, 0)) return null;
    const script = `$ProgressPreference='SilentlyContinue';$x = Get-CimInstance Win32_Process -Filter "ProcessId=${pid}" -ErrorAction Stop
if ($x) { $x.CreationDate.ToFileTimeUtc() }`;
    const command = Buffer.from(script, 'utf16le').toString('base64');
    const { stdout } = await promisify(execFile)('powershell.exe', ['-NoProfile', '-NonInteractive', '-EncodedCommand', command],
      { windowsHide: true, timeout: 2000, maxBuffer: 4096 });
    return /^(\d{1,20})\s*$/.exec(stdout)?.[1] ?? null;
  } catch { return null; }
}
