import { expect, test } from 'bun:test';
import { streamJsonChild } from './stream-json-child';
import { closeSync, readFileSync, readlinkSync } from 'node:fs';
import {
  claudeInputLine,
  defaultPidfdGetFd,
  deliverClaudeNative,
  inForeground,
  isClaudeTarget,
  isStreamJson,
  parseSsPeerInode,
  ptyMasterInfo,
} from '../src/claude-input';

const linux = test.skipIf(process.platform !== 'linux');

function ptraceScope(): number | null {
  if (process.platform !== 'linux') return null;
  try { return Number(readFileSync('/proc/sys/kernel/yama/ptrace_scope', 'utf8').trim()); } catch { return null; }
}

test('isClaudeTarget distinguishes Claude targets from bridge hosts and relay', () => {
  expect(isClaudeTarget({})).toBe(true);
  expect(isClaudeTarget({ entrypoint: 'cli' })).toBe(true);
  expect(isClaudeTarget({ entrypoint: 'claude-desktop' })).toBe(true);
  expect(isClaudeTarget({ entrypoint: 'codex-asb-bridge' })).toBe(false);
  expect(isClaudeTarget({ entrypoint: 'opencode-asb-bridge' })).toBe(false);
  expect(isClaudeTarget({ entrypoint: 'agy-asb-bridge' })).toBe(false);
  expect(isClaudeTarget({ entrypoint: 'asb-relay' })).toBe(false);
});

test('claudeInputLine builds the exact stream-json user turn line', () => {
  const line = claudeInputLine('hello\nworld');
  expect(line.endsWith('\n')).toBe(true);
  expect(JSON.parse(line)).toEqual({
    type: 'user',
    message: { role: 'user', content: [{ type: 'text', text: 'hello\nworld' }] },
    parent_tool_use_id: null,
    session_id: '',
    origin: { kind: 'human' },
  });
});

test('isStreamJson and parseSsPeerInode parse Linux process and socket lines', () => {
  expect(isStreamJson(['claude', '--input-format', 'stream-json'])).toBe(true);
  expect(isStreamJson(['claude', '--output-format', 'stream-json'])).toBe(false);
  expect(isStreamJson(['claude', '--input-format'])).toBe(false);
  const ss = [
    'u_str ESTAB 0 0 * 12345 * 67890 users:(("claude",pid=10,fd=0))',
    'u_str ESTAB 0 0 * 67890 * 12345 users:(("parent",pid=9,fd=4))',
  ].join('\n');
  expect(parseSsPeerInode(ss, '12345')).toBe('67890');
  expect(parseSsPeerInode(ss, '99999')).toBeNull();
});

linux('deliverClaudeNative writes the exact stream-json line to a real child pipe stdin', async () => {
  const child = await streamJsonChild();
  try {
    const outcome = await deliverClaudeNative(child.pid, 'hello via pipe', () => true);
    expect(outcome).toBe('sent');
    const received = await new Response(child.stdout).text();
    expect(received).toBe(claudeInputLine('hello via pipe'));
  } finally {
    if (child.exitCode === null) child.kill('SIGKILL');
    await child.exited;
  }
});

function socketChild() {
  return Bun.spawn(
    [process.execPath, '-e', 'process.stdout.write(await Bun.stdin.text())', '--', '--input-format', 'stream-json'],
    { stdin: 'pipe', stdout: 'pipe', stderr: 'ignore' },
  );
}

async function canDuplicateChildStdin() {
  const child = socketChild();
  try {
    const fds = defaultPidfdGetFd(child.pid, 0);
    if (!fds) return false;
    closeSync(fds.dupFd);
    closeSync(fds.pidfd);
    return true;
  } catch {
    return false;
  } finally {
    child.kill('SIGKILL');
    await child.exited;
  }
}

const socketSkip = process.platform !== 'linux' ? 'Linux only'
  : await canDuplicateChildStdin() ? '' : 'pidfd_getfd denied on this host';
test.skipIf(!!socketSkip)(`deliverClaudeNative socket route with a real Desktop-like child${socketSkip ? ` (skipped: ${socketSkip})` : ''}`, async () => {
  const child = socketChild();
  try {
    expect(readlinkSync(`/proc/${child.pid}/fd/0`)).toMatch(/^socket:/);
    expect(await deliverClaudeNative(child.pid, 'hello via socket', () => true)).toBe('sent');
    child.stdin.end();
    expect(await new Response(child.stdout).text()).toBe(claudeInputLine('hello via socket'));
  } finally {
    if (child.exitCode === null) child.kill('SIGKILL');
    await child.exited;
  }
});

const canPtrace = ptraceScope() === 0;
test.skipIf(!canPtrace)('deliverClaudeNative writes the exact stream-json line to a real socketpair stdin (ptrace_scope=0)', async () => {
  // Python helper creates a Unix stream socketpair, spawns a child with --input-format stream-json reading fd 0,
  // prints the child PID on line 1, then prints whatever the child read on stdout.
  const helper = [
    'import os, socket, subprocess, sys',
    's0, s1 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)',
    'os.set_inheritable(s0.fileno(), True)',
    'child = subprocess.Popen(',
    '    [sys.executable, "-c", "import sys; sys.stdout.write(sys.stdin.readline()); sys.stdout.flush()", "--input-format", "stream-json"],',
    '    stdin=s0.fileno(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, close_fds=True,',
    ')',
    's0.close()',
    'print(child.pid, flush=True)',
    'out, _ = child.communicate(timeout=10)',
    'sys.stdout.write(out.decode("utf-8"))',
    'sys.stdout.flush()',
    's1.close()',
  ].join('\n');
  const parent = Bun.spawn(['python3', '-c', helper], { stdin: 'ignore', stdout: 'pipe', stderr: 'pipe' });
  const reader = parent.stdout.getReader();
  const dec = new TextDecoder();
  let buf = '';
  try {
    while (!buf.includes('\n')) {
      const { value, done } = await reader.read();
      if (done) throw new Error('socketpair helper exited early');
      buf += dec.decode(value, { stream: true });
    }
    const nl = buf.indexOf('\n');
    const childPid = Number(buf.slice(0, nl).trim());
    buf = buf.slice(nl + 1);
    expect(childPid).toBeGreaterThan(0);

    const outcome = await deliverClaudeNative(childPid, 'hello via socketpair', () => true);
    expect(outcome).toBe('sent');

    while (!buf.includes('\n')) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
    }
    expect(buf).toBe(claudeInputLine('hello via socketpair'));
  } finally {
    reader.releaseLock();
    if (parent.exitCode === null) parent.kill('SIGKILL');
    await parent.exited;
  }
});

test('deliverClaudeNative TTY route builds kitty and tmux commands with raw phone text', async () => {
  const kittyCalls: Array<{ args: string[]; input?: string }> = [];
  const kittyOutcome = await deliverClaudeNative(4242, '/exit\tok', () => true, {
    platform: 'linux',
    readlink: async () => '/dev/pts/3',
    readFile: async path => {
      if (path.endsWith('/cmdline')) return 'claude\0';
      if (path.endsWith('/environ')) return 'KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0';
      throw new Error(`unexpected ${path}`);
    },
    execKitty: async (args, input) => {
      kittyCalls.push({ args, input });
      return '';
    },
  });
  expect(kittyOutcome).toBe('sent');
  expect(kittyCalls).toEqual([
    { args: ['@', '--to', 'unix:/tmp/kitty-42', 'send-text', '--match', 'id:7', '--bracketed-paste=auto', '--stdin'], input: '/exit    ok' },
    { args: ['@', '--to', 'unix:/tmp/kitty-42', 'send-key', '--match', 'id:7', 'enter'], input: undefined },
  ]);

  const tmuxCalls: Array<{ file: string; args: string[] }> = [];
  const tmuxOutcome = await deliverClaudeNative(4243, '!echo hi', () => true, {
    platform: 'linux',
    readlink: async () => '/dev/pts/4',
    readFile: async path => {
      if (path.endsWith('/cmdline')) return 'claude\0';
      if (path.endsWith('/environ')) return 'TMUX=/tmp/tmux-1000/default,123,0\0TMUX_PANE=%4\0';
      throw new Error(`unexpected ${path}`);
    },
    execFile: async (file, args) => {
      tmuxCalls.push({ file, args });
      return '';
    },
  });
  expect(tmuxOutcome).toBe('sent');
  const name = tmuxCalls[0]!.args[2]!;
  expect(name).toMatch(/^asb-phone-[0-9a-f]{8}$/);
  expect(tmuxCalls).toEqual([
    { file: 'tmux', args: ['set-buffer', '-b', name, '--', '!echo hi'] },
    { file: 'tmux', args: ['paste-buffer', '-p', '-d', '-b', name, '-t', '%4'] },
    { file: 'tmux', args: ['send-keys', '-t', '%4', 'Enter'] },
  ]);
});

test('deliverClaudeNative checks recheck before writing and falls back on unsupported cases', async () => {
  const calls: string[] = [];
  expect(await deliverClaudeNative(4242, 'hi', () => false, {
    platform: 'linux',
    readlink: async () => '/dev/pts/3',
    readFile: async path => path.endsWith('/cmdline') ? 'claude\0' : 'KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0',
    execKitty: async () => { calls.push('kitty'); return ''; },
  })).toBe('target-changed');
  expect(calls).toEqual([]);

  // Non-Linux falls back.
  expect(await deliverClaudeNative(4242, 'hi', () => true, { platform: 'darwin' })).toBe('fallback');

  // TTY text exceeding 6000 chars falls back.
  expect(await deliverClaudeNative(4242, 'a'.repeat(6001), () => true, {
    platform: 'linux',
    readlink: async () => '/dev/pts/3',
    readFile: async path => path.endsWith('/cmdline') ? 'claude\0' : 'KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0',
    execKitty: async () => { calls.push('kitty'); return ''; },
  })).toBe('fallback');
  expect(calls).toEqual([]);

  // TTY without kitty or tmux falls back.
  expect(await deliverClaudeNative(4242, 'hi', () => true, {
    platform: 'linux',
    readlink: async () => '/dev/pts/3',
    readFile: async path => path.endsWith('/cmdline') ? 'claude\0' : 'TERM=xterm-256color\0',
  })).toBe('fallback');

  // Stream-json socket when pidfd_getfd returns null falls back.
  expect(await deliverClaudeNative(4242, 'hi', () => true, {
    platform: 'linux',
    readlink: async p => p === '/proc/4242/fd/0' ? 'socket:[111]' : 'socket:[222]',
    readFile: async () => 'claude\0--input-format\0stream-json\0',
    execFile: async () => 'u_str ESTAB 0 0 * 111 * 222\n',
    readdir: async p => p === '/proc' ? ['99'] : ['5'],
    pidfdGetFd: () => null,
  })).toBe('fallback');
});

test('deliverClaudeNative writes the whole line through short writes', async () => {
  const text = 'x'.repeat(5000);
  const chunks: Buffer[] = [];
  const outcome = await deliverClaudeNative(4242, text, () => true, {
    platform: 'linux',
    readlink: async () => 'pipe:[1]',
    readFile: async () => 'claude\0--input-format\0stream-json\0',
    openSync: () => 77,
    closeSync: () => {},
    writeSync: (_fd, data) => {
      const part = Buffer.from(data.subarray(0, 1000));
      chunks.push(part);
      return part.length;
    },
  });
  expect(outcome).toBe('sent');
  expect(chunks.length).toBeGreaterThan(1);
  expect(Math.max(...chunks.map(chunk => chunk.length))).toBeLessThanOrEqual(1000);
  expect(Buffer.concat(chunks).toString()).toBe(claudeInputLine(text));
});

test('deliverClaudeNative never falls back after the first byte or command went out', async () => {
  const kittyDeps = {
    platform: 'linux' as const,
    readlink: async () => '/dev/pts/3',
    readFile: async (path: string) => path.endsWith('/cmdline') ? 'claude\0' : 'KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0',
  };
  // send-text works, send-key throws: sent.
  expect(await deliverClaudeNative(4242, 'hi', () => true, { ...kittyDeps,
    execKitty: async args => { if (args[3] === 'send-key') throw new Error('gone'); return ''; } })).toBe('sent');
  // send-text throws: nothing went out, so fallback.
  expect(await deliverClaudeNative(4242, 'hi', () => true, { ...kittyDeps,
    execKitty: async () => { throw new Error('gone'); } })).toBe('fallback');
  // A pipe write that fails after the first chunk: sent. Before the first byte: fallback.
  const pipeDeps = { platform: 'linux' as const, readlink: async () => 'pipe:[1]', openSync: () => 77, closeSync: () => {},
    readFile: async () => 'claude\0--input-format\0stream-json\0' };
  let calls = 0;
  expect(await deliverClaudeNative(4242, 'y'.repeat(3000), () => true, { ...pipeDeps,
    writeSync: (_fd, data) => { if (calls++) throw new Error('EAGAIN'); return Math.min(1000, data.length); } })).toBe('sent');
  expect(await deliverClaudeNative(4242, 'hi', () => true, { ...pipeDeps,
    writeSync: () => { throw new Error('EAGAIN'); } })).toBe('fallback');
  // tmux: paste works, Enter fails: sent.
  expect(await deliverClaudeNative(4242, 'hi', () => true, { platform: 'linux', readlink: async () => '/dev/pts/4',
    readFile: async path => path.endsWith('/cmdline') ? 'claude\0' : 'TMUX=/tmp/t,1,0\0TMUX_PANE=%4\0',
    execFile: async (_file, args) => { if (args[0] === 'send-keys') throw new Error('gone'); return ''; } })).toBe('sent');
});

const linuxNonBlock = 0o4000;

// A Claude Code CLI session (pid 4242) on /dev/pts/5 in a terminal without kitty remote control or tmux. The terminal is
// process 100 and holds the pty master as fd 4.
function ptyDeps(over: { stat?: string; holderInfo?: string; copyInfo?: string; pidfdGetFd?: () => { pidfd: number; dupFd: number } | null;
  writeSync?: (fd: number, data: Uint8Array) => number } = {}) {
  const writes: Array<{ fd: number; text: string }> = [];
  const closed: number[] = [];
  const master = 'pos:\t0\nflags:\t02004002\nmnt_id:\t24\nino:\t93\ntty-index:\t5\n';
  return { writes, closed, deps: {
    platform: 'linux' as const,
    nonBlockFlag: linuxNonBlock,
    readlink: async (path: string) => path === '/proc/4242/fd/0' ? '/dev/pts/5' : path === '/proc/100/fd/4' ? '/dev/ptmx' : '/dev/null',
    readdir: async (path: string) => path === '/proc' ? ['self', '100', '4242'] : path === '/proc/100/fd' ? ['0', '4'] : ['0'],
    readFile: async (path: string) => {
      if (path === '/proc/4242/cmdline') return 'claude\0';
      if (path === '/proc/4242/environ') return 'TERM=xterm-256color\0';
      if (path === '/proc/4242/stat') return over.stat ?? '4242 (claude) S 4000 4242 4000 34821 4242 4194304 0';
      if (path === '/proc/100/fdinfo/4') return over.holderInfo ?? master;
      if (path === '/proc/self/fdinfo/51') return over.copyInfo ?? master;
      throw new Error(`unexpected ${path}`);
    },
    pidfdGetFd: over.pidfdGetFd ?? (() => ({ pidfd: 50, dupFd: 51 })),
    writeSync: over.writeSync ?? ((fd: number, data: Uint8Array) => { writes.push({ fd, text: Buffer.from(data).toString() }); return data.length; }),
    closeSync: (fd: number) => { closed.push(fd); },
  } };
}

test('ptyMasterInfo and inForeground read the fdinfo and stat lines', () => {
  expect(ptyMasterInfo('pos:\t0\nflags:\t02004002\nmnt_id:\t24\nino:\t93\ntty-index:\t12\n', linuxNonBlock)).toEqual({ index: '12', nonBlocking: true });
  expect(ptyMasterInfo('pos:\t0\nflags:\t02100002\nmnt_id:\t24\nino:\t93\ntty-index:\t0\n', linuxNonBlock)).toEqual({ index: '0', nonBlocking: false });
  expect(ptyMasterInfo('pos:\t0\nflags:\t02004002\nmnt_id:\t24\n', linuxNonBlock)).toBeNull();
  expect(inForeground('4242 (claude) S 4000 4242 4000 34821 4242 4194304 0')).toBe(true);
  // The name of the process can have spaces and brackets.
  expect(inForeground('4242 (a b) c) S 4000 4242 4000 34821 4242 4194304 0')).toBe(true);
  // After Ctrl+Z the shell's group (4000) has the terminal.
  expect(inForeground('4242 (claude) T 4000 4242 4000 34821 4000 4194304 0')).toBe(false);
  expect(inForeground('4242 (claude) S 4000 4242 4242 0 -1 4194304 0')).toBe(false);
  expect(inForeground('TERM=xterm-256color\0')).toBe(false);
});

test('deliverClaudeNative TTY route pastes through the pty master of any other terminal', async () => {
  const { writes, closed, deps } = ptyDeps();
  expect(await deliverClaudeNative(4242, 'line one\r\nline\ttwo', () => true, deps)).toBe('sent');
  expect(writes).toEqual([{ fd: 51, text: '\x1b[200~line one\rline    two\x1b[201~' }, { fd: 51, text: '\r' }]);
  expect(closed).toEqual([51, 50]);
  // An escape character cannot end the paste early: the cleanup removes it.
  const escaped = ptyDeps();
  expect(await deliverClaudeNative(4242, 'a\x1b[201~b', () => true, escaped.deps)).toBe('sent');
  expect(escaped.writes[0]!.text).toBe('\x1b[200~a[201~b\x1b[201~');
});

test('deliverClaudeNative pty route writes nothing when it is not possible or not safe', async () => {
  const cases: Array<[Parameters<typeof ptyDeps>[0], string]> = [
    // The session is not the foreground job of its terminal.
    [{ stat: '4242 (claude) T 4000 4242 4000 34821 4000 4194304 0' }, 'fallback'],
    // No process holds the master of pty 5.
    [{ holderInfo: 'pos:\t0\nflags:\t02004002\ntty-index:\t6\n' }, 'fallback'],
    // pidfd_getfd is refused (ptrace_scope is not 0).
    [{ pidfdGetFd: () => null }, 'fallback'],
    // The copied fd is of another pty, or is blocking.
    [{ copyInfo: 'pos:\t0\nflags:\t02004002\ntty-index:\t6\n' }, 'fallback'],
    [{ copyInfo: 'pos:\t0\nflags:\t02100002\ntty-index:\t5\n' }, 'fallback'],
    // The first write fails.
    [{ writeSync: () => { throw Object.assign(new Error('EIO'), { code: 'EIO' }); } }, 'fallback'],
  ];
  for (const [over, outcome] of cases) {
    const { writes, deps } = ptyDeps(over);
    expect(await deliverClaudeNative(4242, 'hi', () => true, deps)).toBe(outcome as 'fallback');
    expect(writes).toEqual([]);
  }
  const changed = ptyDeps();
  expect(await deliverClaudeNative(4242, 'hi', () => false, changed.deps)).toBe('target-changed');
  expect(changed.writes).toEqual([]);
  expect(changed.closed).toEqual([51, 50]);
});

test('deliverClaudeNative pty route waits for a full pty and never presses Enter on a cut message', async () => {
  // A full pty (EAGAIN) is tried again, and the whole paste goes out in parts.
  const parts: string[] = [];
  let full = 2;
  const waited = ptyDeps({ writeSync: (_fd, data) => {
    if (full-- > 0) throw Object.assign(new Error('EAGAIN'), { code: 'EAGAIN' });
    const part = Buffer.from(data.subarray(0, 700)).toString();
    parts.push(part);
    return Buffer.byteLength(part);
  } });
  const text = 'z'.repeat(3000);
  expect(await deliverClaudeNative(4242, text, () => true, waited.deps)).toBe('sent');
  expect(parts.join('')).toBe(`\x1b[200~${text}\x1b[201~\r`);
  // A failure after the first part: the paste is closed, Enter is not pressed, and the result is still sent.
  const cut: string[] = [];
  const broken = ptyDeps({ writeSync: (_fd, data) => {
    if (cut.length === 1) { cut.push('<error>'); throw Object.assign(new Error('EIO'), { code: 'EIO' }); }
    cut.push(Buffer.from(data).toString());
    return data.length;
  } });
  expect(await deliverClaudeNative(4242, text, () => true, broken.deps)).toBe('sent');
  expect(cut).toEqual([`\x1b[200~${'z'.repeat(1018)}`, '<error>', '\x1b[201~']);
});

// Without Yama, a process may copy an fd of another process of the same user.
const canCopyFd = process.platform === 'linux' && (ptraceScope() ?? 0) === 0;
test.skipIf(!canCopyFd)('deliverClaudeNative types into a real pty session through the fd of the process that holds its master', async () => {
  // The Python helper stands in for a terminal: it holds a non-blocking pty master and starts a child that has the pty as its
  // controlling terminal, in raw mode. It prints the child PID, then the bytes that the child read, as hex.
  const child = [
    'import os, sys, tty',
    'tty.setraw(0)',
    'sys.stdout.write("ready\\n"); sys.stdout.flush()',
    'data = b""',
    'while not data.endswith(b"\\x1b[201~\\r"): data += os.read(0, 65536)',
    'sys.stdout.write(data.hex()); sys.stdout.flush()',
  ].join('\n');
  const helper = [
    'import fcntl, os, pty, subprocess, sys, termios',
    'master, slave = pty.openpty()',
    'os.set_blocking(master, False)',
    'def take_terminal():',
    '    os.setsid()',
    '    fcntl.ioctl(0, termios.TIOCSCTTY, 0)',
    `child = subprocess.Popen([sys.executable, "-c", ${JSON.stringify(child)}], stdin=slave, stdout=subprocess.PIPE,`,
    '    stderr=subprocess.DEVNULL, preexec_fn=take_terminal, env={"PATH": os.environ.get("PATH", "")})',
    'os.close(slave)',
    'child.stdout.readline()',
    'print(child.pid, flush=True)',
    'sys.stdout.write(child.stdout.read().decode("ascii")); sys.stdout.flush()',
  ].join('\n');
  const parent = Bun.spawn(['python3', '-c', helper], { stdin: 'ignore', stdout: 'pipe', stderr: 'pipe' });
  try {
    const reader = parent.stdout.getReader();
    const dec = new TextDecoder();
    let buf = '';
    while (!buf.includes('\n')) {
      const { value, done } = await reader.read();
      if (done) throw new Error('pty helper exited early');
      buf += dec.decode(value, { stream: true });
    }
    const childPid = Number(buf.slice(0, buf.indexOf('\n')).trim());
    buf = buf.slice(buf.indexOf('\n') + 1);
    expect(childPid).toBeGreaterThan(0);

    const text = `hello via pty\n${'w'.repeat(5000)}`;
    expect(await deliverClaudeNative(childPid, text, () => true)).toBe('sent');
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
    }
    expect(Buffer.from(buf, 'hex').toString()).toBe(`\x1b[200~${text.replaceAll('\n', '\r')}\x1b[201~\r`);
  } finally {
    if (parent.exitCode === null) parent.kill('SIGKILL');
    await parent.exited;
  }
});
