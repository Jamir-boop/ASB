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
  nonBlockFlag?: number;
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

// The first open file of any process that `wanted` accepts, from its /proc link.
async function findProcFd(listDir: (path: string) => Promise<string[]>, readLink: (path: string) => Promise<string>,
  wanted: (link: string, pid: string, fd: string) => boolean | Promise<boolean>) {
  let entries: string[];
  try { entries = await listDir('/proc'); } catch { return null; }
  for (const entry of entries) {
    if (!/^[1-9][0-9]*$/.test(entry)) continue;
    let fds: string[];
    try { fds = await listDir(`/proc/${entry}/fd`); } catch { continue; }
    for (const fd of fds) {
      if (!/^[0-9]+$/.test(fd)) continue;
      try {
        if (await wanted(await readLink(`/proc/${entry}/fd/${fd}`), entry, fd)) {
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

// The pty number and the non-blocking flag of a pty master, from its /proc fdinfo text.
export function ptyMasterInfo(fdinfo: string, nonBlockFlag = constants.O_NONBLOCK) {
  const index = /^tty-index:\t([0-9]+)$/m.exec(fdinfo)?.[1];
  const flags = /^flags:\t([0-7]+)$/m.exec(fdinfo)?.[1];
  return index && flags ? { index, nonBlocking: (parseInt(flags, 8) & nonBlockFlag) !== 0 } : null;
}

// From /proc/<pid>/stat: the process group of this process has the terminal. After Ctrl+Z the shell has it, and typed text would run there as a command.
export function inForeground(stat: string) {
  const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
  return /^[1-9][0-9]*$/.test(fields[2] ?? '') && fields[2] === fields[5];
}

// Types the text into a session through the master side of its pty, as the terminal does for a paste, then presses Enter.
// The fd is non-blocking and the pty takes a few KiB at a time, so a full pty is tried again for up to 3 s.
async function pasteToPty(fd: number, text: string, write: (fd: number, data: Uint8Array) => number): Promise<ClaudeNativeOutcome> {
  const payload = Buffer.from(`\x1b[200~${text.replaceAll('\t', '    ').replaceAll('\n', '\r')}\x1b[201~`, 'utf8');
  const deadline = Date.now() + 3000;
  let off = 0;
  while (off < payload.length) {
    try { off += write(fd, payload.subarray(off, off + 1024)); } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === 'EAGAIN' && Date.now() < deadline) { await new Promise(resolve => setTimeout(resolve, 10)); continue; }
      if (off === 0) throw error;
      // A part is in the prompt box: end the paste, and do not press Enter on a cut message.
      try { write(fd, Buffer.from('\x1b[201~')); } catch { /* The pty is still full. */ }
      return 'sent';
    }
  }
  try { write(fd, Buffer.from('\r')); } catch { /* Text is in the box. */ }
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
      // No -p: the peer comes from /proc below, and process lists can make the output larger than maxBuffer.
      try { ssOut = await runFile('ss', ['-xH']); } catch { return 'fallback'; }
      const peerInode = parseSsPeerInode(ssOut, sock[1]!);
      if (!peerInode) return 'fallback';
      const peer = await findProcFd(listDir, readLink, link => link === `socket:[${peerInode}]`);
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
      // The text is out: from here on the result is 'sent', to prevent duplicate sends.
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
    // Any other terminal: the process that holds the master side of the session's pty is the terminal. A copy of its fd
    // (pidfd_getfd, so ptrace_scope 0) takes typed text. Not possible or not safe: fallback, with nothing written.
    const pts = /^\/dev\/pts\/([0-9]+)$/.exec(fd0)?.[1];
    if (!pts) return 'fallback';
    const masterInfo = async (path: string) => { try { return ptyMasterInfo(await readText(path, 'utf8'), deps.nonBlockFlag); } catch { return null; } };
    try { if (!inForeground(await readText(`/proc/${pid}/stat`, 'utf8'))) return 'fallback'; } catch { return 'fallback'; }
    const holder = await findProcFd(listDir, readLink, async (link, holderPid, holderFd) =>
      (link === '/dev/ptmx' || link === '/dev/pts/ptmx') && (await masterInfo(`/proc/${holderPid}/fdinfo/${holderFd}`))?.index === pts);
    const fds = holder && getFd(holder.pid, holder.fd);
    if (!fds) return 'fallback';
    try {
      // The copy names its own pty (the holder can reuse the fd number after the scan). A blocking fd could stop the relay on a full pty.
      const copy = await masterInfo(`/proc/self/fdinfo/${fds.dupFd}`);
      if (copy?.index !== pts || !copy.nonBlocking) return 'fallback';
      if (!recheck()) return 'target-changed';
      return await pasteToPty(fds.dupFd, clean, write);
    } catch { return 'fallback'; } finally {
      try { close(fds.dupFd); } catch { /* Ignore close error. */ }
      try { close(fds.pidfd); } catch { /* Ignore close error. */ }
    }
  }

  return 'fallback';
}
