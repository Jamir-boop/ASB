import { expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import {
  claudeInputLine,
  deliverClaudeNative,
  isClaudeTarget,
  isStreamJson,
  parseSsPeerInode,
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
  const child = Bun.spawn(
    [process.execPath, '-e', 'const text = await new Response(Bun.stdin.stream()).text(); process.stdout.write(text);', '--', '--input-format', 'stream-json'],
    { stdin: 'pipe', stdout: 'pipe', stderr: 'ignore' },
  );
  try {
    // Wait briefly so Bun finishes exec and sets /proc/<pid>/cmdline.
    await Bun.sleep(40);
    const outcome = await deliverClaudeNative(child.pid, 'hello via pipe', () => true);
    expect(outcome).toBe('sent');
    child.stdin.end();
    const received = await new Response(child.stdout).text();
    expect(received).toBe(claudeInputLine('hello via pipe'));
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
