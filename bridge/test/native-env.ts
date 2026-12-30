import assert from 'node:assert/strict';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { chmodSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import { join } from 'node:path';

export type Row = { pid: number; procStart?: string; sessionId: string; messagingSocketPath: string; name: string; cwd: string; entrypoint?: string; opencodeSessionId?: string };
const PIPE = '\\\\.\\pipe\\';

export function nativeEnv(root: string, platform: string = process.platform, parentEnv: NodeJS.ProcessEnv = process.env): Record<string, string> {
  const env: Record<string, string> = {
    PATH: parentEnv.PATH ?? (platform === 'win32' ? parentEnv.Path : undefined) ?? '/usr/bin:/bin',
    HOME: join(root, 'home'),
    XDG_CONFIG_HOME: join(root, 'config'),
    XDG_DATA_HOME: join(root, 'data'),
    XDG_CACHE_HOME: join(root, 'cache'),
    XDG_STATE_HOME: join(root, 'state'),
    XDG_RUNTIME_DIR: join(root, 'run'),
    TMPDIR: join(root, 'tmp'),
    TERM: 'dumb',
    ASB_NATIVE_OUT: join(root, 'run'),
  };
  if (platform === 'win32') {
    for (const key of ['SystemRoot', 'windir', 'SystemDrive', 'ComSpec', 'PATHEXT']) {
      if (parentEnv[key] !== undefined) env[key] = parentEnv[key];
    }
    Object.assign(env, {
      USERPROFILE: env.HOME,
      APPDATA: join(root, 'appdata'),
      LOCALAPPDATA: join(root, 'localappdata'),
      TEMP: env.TMPDIR,
      TMP: env.TMPDIR,
    });
    for (const dir of [env.APPDATA!, env.LOCALAPPDATA!]) mkdirSync(dir, { recursive: true });
  }
  return env;
}

export function liveServiceCommand(platform: string = process.platform) {
  return platform === 'win32'
    ? ['powershell', '-NoProfile', '-NonInteractive', '-Command', "Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'opencode*' -and $_.CommandLine -match 'serve' } | Sort-Object ProcessId | ForEach-Object { '{0} {1:o} {2}' -f $_.ProcessId, $_.CreationDate, $_.CommandLine }"]
    : ['ps', '-o', 'pid,lstart,cmd', '-C', 'opencode-cli'];
}

export function liveServiceLines(output: string, platform: string = process.platform) {
  return output.split('\n').filter(line => (platform === 'win32' ? /serve/ : /serve --service/).test(line)).map(line => line.trim());
}

export function peerInboxPath(work: string, platform: string = process.platform) {
  return platform === 'win32' ? `${PIPE}LOCAL\\cc-msg-${randomBytes(16).toString('hex')}` : join(work, `${process.pid}.sock`);
}

// The key file name of Claude Code: the hash of the socket path, or of the pipe name in small letters.
export function keyName(pid: number, socketPath: string) {
  const canonical = socketPath.toLowerCase().startsWith(PIPE) ? socketPath.toLowerCase() : socketPath;
  return `${pid}.${createHash('sha256').update(canonical).digest('hex')}.key`;
}

export function rows(claudeHome: string): Row[] {
  const sessions = join(claudeHome, 'sessions');
  return readdirSync(sessions).filter(name => name.endsWith('.json')).flatMap(name => {
    // A row can go between the list and the read.
    try { return [JSON.parse(readFileSync(join(sessions, name), 'utf8')) as Row]; } catch { return []; }
  });
}

export function peerKey(claudeHome: string, row: Row): string | undefined {
  const path = join(claudeHome, 'sessions', keyName(row.pid, row.messagingSocketPath));
  return existsSync(path) ? JSON.parse(readFileSync(path, 'utf8')).peerToken : undefined;
}

function ownStart() {
  if (process.platform !== 'win32') return readFileSync('/proc/self/stat', 'utf8').split(') ').pop()!.split(' ')[19]!;
  const out = Bun.spawnSync(['powershell', '-NoProfile', '-NonInteractive', '-Command', `(Get-Process -Id ${process.pid}).StartTime.ToFileTimeUtc()`]);
  return out.stdout.toString().trim();
}

/** A small stand-in for a Claude Code session: its row, its key on Windows, and an inbox that keeps each frame. */
export async function fakePeer(claudeHome: string, work: string, name: string) {
  const path = peerInboxPath(work);
  const procStart = ownStart();
  const sessionId = randomUUID();
  const frames: any[] = [];
  const server = net.createServer(socket => {
    let buffer = '';
    socket.setEncoding('utf8').on('error', () => {}).on('data', chunk => {
      const lines = (buffer += chunk).split('\n');
      buffer = lines.pop()!;
      frames.push(...lines.map(line => JSON.parse(line)).filter(frame => frame.type !== 'auth'));
    });
  });
  server.listen(path);
  await once(server, 'listening');
  const sessions = join(claudeHome, 'sessions');
  if (process.platform === 'win32') {
    writeFileSync(join(sessions, keyName(process.pid, path)), JSON.stringify({ peerToken: randomBytes(16).toString('hex'), procStart }));
  } else chmodSync(path, 0o600);
  writeFileSync(join(sessions, `${process.pid}.json`), JSON.stringify({
    pid: process.pid, procStart, sessionId, messagingSocketPath: path, cwd: work,
    peerProtocol: 1, peerFeatures: ['notify_idle'], entrypoint: 'cli', name,
  }), { mode: 0o600 });
  const address = 'uds:' + path.replace(/[^A-Za-z0-9:_/.\\-]/gu, encodeURIComponent);
  return { sessionId, address, frames, close: () => new Promise<void>(done => server.close(() => done())) };
}

export function assertWindowsRow(row: Pick<Row, 'pid' | 'procStart' | 'messagingSocketPath'>, claudeHome: string,
  platform: string = process.platform, spawn: (command: string[]) => { exitCode: number; stdout: Buffer; stderr: Buffer } = command => Bun.spawnSync(command, { stdout: 'pipe', stderr: 'pipe' })) {
  if (platform !== 'win32') return [];
  const image = spawn(['tasklist', '/FI', `PID eq ${row.pid}`, '/FO', 'CSV', '/NH']);
  assert.equal(image.exitCode, 0, image.stderr.toString());
  assert.match(image.stdout.toString(), new RegExp(`^"asb\\.exe","${row.pid}",`, 'im'));
  assert(row.procStart, 'Windows row must have procStart');
  assert(existsSync(join(claudeHome, 'sessions', keyName(row.pid, row.messagingSocketPath))), 'Windows row key file must exist');
  assert.match(row.messagingSocketPath, /^\\\\\.\\pipe\\LOCAL\\cc-msg-[0-9a-f]{32}$/);
  return [
    'PASS (w1) row PID is a live asb.exe',
    'PASS (w2) row has procStart',
    'PASS (w3) row key file follows the Claude key name rule',
    'PASS (w4) messagingSocketPath is a cc-msg named pipe',
  ];
}
