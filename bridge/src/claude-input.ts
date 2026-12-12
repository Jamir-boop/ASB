import { execFile } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { constants, closeSync, openSync, writeSync } from 'node:fs';
import { readdir, readFile, readlink } from 'node:fs/promises';
import { dlopen, FFIType } from 'bun:ffi';
import { AGY_LISTEN_ON } from '../../src/antigravity-data.mjs';
import { safeAgyText, typedAgyText } from '../../src/agy-mailbox.mjs';
import { kitty } from './agy-host';
import type { Peer } from './claude';

const SYS_PIDFD_OPEN = 434n;
const SYS_PIDFD_GETFD = 438n;
const ENV_KEYS = new Set(['KITTY_LISTEN_ON', 'KITTY_WINDOW_ID', 'TMUX', 'TMUX_PANE']);
const DIGITS = /^[0-9]{1,10}$/;
const TMUX_PANE = /^%[0-9]+$/;

export type ClaudeNativeOutcome = 'sent' | 'target-changed' | 'fallback';

export type ClaudeInputDeps = {
  platform?: NodeJS.Platform;
  readFile?: (path: string, encoding: 'utf8') => Promise<string>;
  readlink?: (path: string) => Promise<string>;
  readdir?: (path: string) => Promise<string[]>;
  openSync?: (path: string, flags: number) => number;
  writeSync?: (fd: number, data: Uint8Array) => number;
  closeSync?: (fd: number) => void;
  execFile?: (file: string, args: string[]) => Promise<string>;
  execKitty?: (args: string[], input?: string) => Promise<string>;
  pidfdGetFd?: (peerPid: number, peerFd: number) => { pidfd: number; dupFd: number } | null;
};

let libcSyscall: ((num: bigint, a1: bigint, a2: bigint, a3: bigint) => bigint) | null | undefined;

function getSyscall() {
  if (libcSyscall !== undefined) return libcSyscall;
  try {
    const libc = dlopen('libc.so.6', {
      syscall: { args: [FFIType.i64, FFIType.i64, FFIType.i64, FFIType.i64], returns: FFIType.i64 },
    });
    libcSyscall = libc.symbols.syscall;
  } catch {
    libcSyscall = null;
  }
  return libcSyscall;
}

export function defaultPidfdGetFd(peerPid: number, peerFd: number): { pidfd: number; dupFd: number } | null {
  const syscall = getSyscall();
  if (!syscall) return null;
  const pidfd = Number(syscall(SYS_PIDFD_OPEN, BigInt(peerPid), 0n, 0n));
  if (pidfd < 0) return null;
  const dupFd = Number(syscall(SYS_PIDFD_GETFD, BigInt(pidfd), BigInt(peerFd), 0n));
  if (dupFd < 0) {
    try { closeSync(pidfd); } catch { /* Already closed. */ }
    return null;
  }
  return { pidfd, dupFd };
}

function defaultExecFile(file: string, args: string[]): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile(file, args, { timeout: 3000, maxBuffer: 4 * 1024 * 1024 }, (error, stdout) =>
      error ? reject(error) : resolve(stdout));
  });
}

export function isClaudeTarget(peer: Pick<Peer, 'entrypoint'>) {
  return !peer.entrypoint?.endsWith('-asb-bridge') && peer.entrypoint !== 'asb-relay';
}

export function claudeInputLine(text: string) {
  return JSON.stringify({
    type: 'user',
    message: { role: 'user', content: [{ type: 'text', text }] },
    parent_tool_use_id: null,
    session_id: '',
    origin: { kind: 'human' },
  }) + '\n';
}

export function isStreamJson(argv: string[]) {
  for (let i = 0; i < argv.length - 1; i++) {
    if (argv[i] === '--input-format' && argv[i + 1] === 'stream-json') return true;
  }
  return false;
}

export function parseSsPeerInode(output: string, localInode: string): string | null {
  for (const line of output.split('\n')) {
    const fields = line.trim().split(/\s+/);
    if (fields.length >= 8 && fields[5] === localInode && /^[1-9][0-9]*$/.test(fields[7]!)) {
      return fields[7]!;
    }
  }
  return null;
}

async function findSocketPeerFd(peerInode: string, listDir: (path: string) => Promise<string[]>, readLink: (path: string) => Promise<string>) {
  const wanted = `socket:[${peerInode}]`;
  let entries: string[];
  try { entries = await listDir('/proc'); } catch { return null; }
  for (const entry of entries) {
    if (!/^[1-9][0-9]*$/.test(entry)) continue;
    let fds: string[];
    try { fds = await listDir(`/proc/${entry}/fd`); } catch { continue; }
    for (const fd of fds) {
      if (!/^[0-9]+$/.test(fd)) continue;
      try {
        if (await readLink(`/proc/${entry}/fd/${fd}`) === wanted) {
          return { pid: Number(entry), fd: Number(fd) };
        }
      } catch { /* Disappeared or not ours. */ }
    }
  }
  return null;
}

function parseEnviron(raw: string): Record<string, string> {
  const result: Record<string, string> = {};
  for (const entry of raw.split('\0')) {
    const eq = entry.indexOf('=');
    if (eq <= 0) continue;
    const key = entry.slice(0, eq);
    if (ENV_KEYS.has(key)) result[key] = entry.slice(eq + 1);
  }
  return result;
}

// The whole line goes out, also through a non-blocking fd. After the first byte the result is 'sent' (a retry would send twice); an error before it throws.
function writeAll(fd: number, payload: Buffer, write: (fd: number, data: Uint8Array) => number): ClaudeNativeOutcome {
  let off = 0;
  while (off < payload.length) {
    try { off += write(fd, payload.subarray(off)); } catch (error) { if (off === 0) throw error; return 'sent'; }
  }
  return 'sent';
}

export async function deliverClaudeNative(
  pid: number,
  text: string,
  recheck: () => boolean,
  deps: ClaudeInputDeps = {},
): Promise<ClaudeNativeOutcome> {
  const platform = deps.platform ?? process.platform;
  if (platform !== 'linux') return 'fallback';

  const readText = deps.readFile ?? ((p, enc) => readFile(p, enc));
  const readLink = deps.readlink ?? (p => readlink(p));
  const listDir = deps.readdir ?? (p => readdir(p));
  const open = deps.openSync ?? openSync;
  const write = deps.writeSync ?? writeSync;
  const close = deps.closeSync ?? closeSync;
  const runFile = deps.execFile ?? defaultExecFile;
  const runKitty = deps.execKitty ?? kitty;
  const getFd = deps.pidfdGetFd ?? defaultPidfdGetFd;

  let fd0: string;
  try { fd0 = await readLink(`/proc/${pid}/fd/0`); } catch { return 'fallback'; }

  let argv: string[] = [];
  try { argv = (await readText(`/proc/${pid}/cmdline`, 'utf8')).split('\0'); } catch { /* Fall through. */ }

  if (isStreamJson(argv)) {
    const payload = Buffer.from(claudeInputLine(text), 'utf8');
    if (fd0.startsWith('pipe:[')) {
      if (!recheck()) return 'target-changed';
      let fd = -1;
      try {
        fd = open(`/proc/${pid}/fd/0`, constants.O_WRONLY | constants.O_NONBLOCK);
        return writeAll(fd, payload, write);
      } catch { return 'fallback'; } finally {
        if (fd >= 0) try { close(fd); } catch { /* Ignore close error. */ }
      }
    }
    const sock = /^socket:\[(\d+)\]$/.exec(fd0);
    if (sock) {
      let ssOut: string;
      try { ssOut = await runFile('ss', ['-xpH']); } catch { return 'fallback'; }
      const peerInode = parseSsPeerInode(ssOut, sock[1]!);
      if (!peerInode) return 'fallback';
      const peer = await findSocketPeerFd(peerInode, listDir, readLink);
      if (!peer) return 'fallback';
      const fds = getFd(peer.pid, peer.fd);
      if (!fds) return 'fallback';
      try {
        if (!recheck()) return 'target-changed';
        // shortcut: no lock against a write by the app itself; add one if the app ever writes to its own input.
        return writeAll(fds.dupFd, payload, write);
      } catch { return 'fallback'; } finally {
        try { close(fds.dupFd); } catch { /* Ignore close error. */ }
        try { close(fds.pidfd); } catch { /* Ignore close error. */ }
      }
    }
    return 'fallback';
  }

  if (fd0.startsWith('/dev/pts/') || fd0.startsWith('/dev/tty')) {
    const clean = typedAgyText(text, true);
    if (!safeAgyText(clean)) return 'fallback';
    let env: Record<string, string>;
    try { env = parseEnviron(await readText(`/proc/${pid}/environ`, 'utf8')); } catch { return 'fallback'; }
    const listenOn = env.KITTY_LISTEN_ON ?? '';
    const windowId = env.KITTY_WINDOW_ID ?? '';
    if (listenOn.startsWith('unix:/') && AGY_LISTEN_ON.test(listenOn) && DIGITS.test(windowId)) {
      if (!recheck()) return 'target-changed';
      try {
        await runKitty(['@', '--to', listenOn, 'send-text', '--match', `id:${windowId}`, '--bracketed-paste=auto', '--stdin'], clean.replaceAll('\t', '    '));
      } catch { return 'fallback'; }
      // The text is out: from here on the result is 'sent', so the peer frame never sends it a second time.
      try { await runKitty(['@', '--to', listenOn, 'send-key', '--match', `id:${windowId}`, 'enter']); } catch { /* Text is in the box. */ }
      return 'sent';
    }
    const tmux = env.TMUX ?? '';
    const pane = env.TMUX_PANE ?? '';
    if (tmux && TMUX_PANE.test(pane)) {
      if (!recheck()) return 'target-changed';
      const name = `asb-phone-${randomBytes(4).toString('hex')}`;
      try {
        await runFile('tmux', ['set-buffer', '-b', name, '--', clean]);
        await runFile('tmux', ['paste-buffer', '-p', '-d', '-b', name, '-t', pane]);
      } catch {
        try { await runFile('tmux', ['delete-buffer', '-b', name]); } catch { /* No buffer. */ }
        return 'fallback';
      }
      try { await runFile('tmux', ['send-keys', '-t', pane, 'Enter']); } catch { /* Text is in the box. */ }
      return 'sent';
    }
  }

  return 'fallback';
}
