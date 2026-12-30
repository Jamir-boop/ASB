import { test, expect } from 'bun:test';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PassThrough } from 'node:stream';
import { randomUUID } from 'node:crypto';
import { spawn, type ChildProcess } from 'node:child_process';
import { createPiExtension, piOutcome, type PiApi } from '../src/pi';
import { sidecarEnv } from '../src/sidecar';
import { encode, readLines, unavailable, type ToExtension, type ToHost } from '../src/pi-protocol';
import { until } from './until';

const posix = test.skipIf(process.platform === 'win32');
const linux = test.skipIf(process.platform !== 'linux');
const ID = '019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5d';
const CONNECTOR = '[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner.]';
const CONNECTOR_SUFFIX = '[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]';

function tempRoot() {
  const root = mkdtempSync(join(tmpdir(), 'asb-pi-'));
  return { root, recordsDir: join(root, 'state', 'asb', 'pi'), done: () => rmSync(root, { recursive: true, force: true }) };
}

// A stand-in sidecar: what the extension writes, and a way to answer as the host.
function fakeChild() {
  const child = Object.assign(new EventEmitter(), { stdin: new PassThrough(), stdout: new PassThrough(), unref() {} });
  const toHost: ToHost[] = [];
  readLines<ToHost>(child.stdin, (message) => toHost.push(message));
  return { child, toHost, reply: (message: ToExtension) => child.stdout.write(encode(message)) };
}

// A stand-in Pi: the handlers, the tools, and each sendUserMessage call.
function fakePi(sendUserMessage?: (text: string, deliverAs?: string) => void) {
  const handlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
  const tools = new Map<string, any>();
  const sent: Array<[string, string | undefined]> = [];
  const pi: PiApi = {
    on(event, handler) { handlers.set(event, handler); },
    registerTool(tool) { tools.set(String(tool.name), tool); },
    sendUserMessage(text, options) { sendUserMessage?.(text, options?.deliverAs); sent.push([text, options?.deliverAs]); },
  };
  const ctx = (id: string, branch: unknown[] = []) => ({ cwd: '/work/demo', sessionManager: { getSessionId: () => id,
    getSessionFile: () => `/sessions/${id}.jsonl`, getSessionName: () => 'Demo', getBranch: () => branch } });
  const emit = (event: string, value: unknown, context: unknown) => handlers.get(event)!(value, context);
  return { pi, handlers, tools, sent, ctx, emit };
}

const assistant = (stopReason: string) => ({ type: 'message', message: { role: 'assistant', stopReason } });
const read = (file: string) => JSON.parse(readFileSync(file, 'utf8'));
const text = (result: any) => result.content[0].text as string;

function setup(options: { spawn?: (...args: unknown[]) => unknown; env?: Record<string, string>; sendUserMessage?: (text: string) => void } = {}) {
  const temp = tempRoot();
  const fake = fakePi(options.sendUserMessage);
  const children: ReturnType<typeof fakeChild>[] = [];
  const spawned: unknown[][] = [];
  const spawnChild = options.spawn ?? ((...args: unknown[]) => {
    spawned.push(args);
    const item = fakeChild();
    children.push(item);
    return item.child;
  });
  createPiExtension({ folder: join(temp.root, 'ext'), recordsDir: temp.recordsDir, pid: 4242, platform: 'linux', startOf: async () => '777',
    env: { KITTY_WINDOW_ID: '7', KITTY_LISTEN_ON: 'unix:@kitty-300', ...options.env }, spawn: spawnChild as never, now: () => 1000,
    callMs: 200 })(fake.pi);
  return { ...temp, ...fake, children, spawned, file: (id = ID) => join(temp.recordsDir, `${id}.json`) };
}

test('piOutcome: stop or length is done, error is failed, aborted or none is no outcome', () => {
  expect([piOutcome([assistant('stop')]), piOutcome([assistant('length')]), piOutcome([assistant('error')]), piOutcome([assistant('aborted')]),
    piOutcome([assistant('error'), { type: 'message', message: { role: 'user' } }]), piOutcome([]), piOutcome(undefined)])
    .toEqual(['done', 'done', 'failed', '', 'failed', '', '']);
});

test('the protocol: one JSON object per line, other lines skipped; the unavailable text', async () => {
  const stream = new PassThrough();
  const got: unknown[] = [];
  readLines(stream, (message) => got.push(message));
  stream.write(`${encode({ t: 'ready' })}not json\n[1]\n{"x":1}\n${encode({ t: 'deliver', id: 'a', kind: 'phone', text: 'two\nlines' })}`);
  stream.end();
  await until(() => got.length === 2, 'two messages');
  expect(got).toEqual([{ t: 'ready' }, { t: 'deliver', id: 'a', kind: 'phone', text: 'two\nlines' }]);
  // U+2028 and U+2029 are no line ends, also when a chunk cuts them.
  const cut = new PassThrough();
  const message = { t: 'deliver', id: 'b', kind: 'phone', text: 'a\u2028b\u2029c' } as const;
  readLines(cut, (value) => got.push(value));
  for (const byte of Buffer.from(encode(message))) cut.write(Buffer.of(byte));
  await until(() => got.length === 3, 'the cut message');
  expect(got[2]).toEqual(message);
  expect(unavailable('Bun was not found')).toBe('ASB Bridge is not available: Bun was not found.');
  expect(unavailable('The sidecar stopped.')).toBe('ASB Bridge is not available: The sidecar stopped.');
});

posix('the extension writes the live record with its modes and fields, follows the turn, and removes it at shutdown', async () => {
  const t = setup();
  try {
    expect([...t.handlers.keys()].sort()).toEqual(['agent_settled', 'agent_start', 'session_shutdown', 'session_start']);
    expect([...t.tools.keys()]).toEqual(['list_sessions', 'send_message', 'status']);
    await t.emit('session_start', { reason: 'startup' }, t.ctx(ID));
    await until(() => existsSync(t.file()), 'record');
    expect(statSync(t.recordsDir).mode & 0o777).toBe(0o700);
    expect(statSync(t.file()).mode & 0o777).toBe(0o600);
    expect(read(t.file())).toEqual({ sessionId: ID, sessionFile: `/sessions/${ID}.jsonl`, cwd: '/work/demo', state: 'idle', lastOutcome: '',
      stateAtMs: 1000, piPid: 4242, piStartTicks: '777', kittyWindowId: '7', kittyListenOn: 'unix:@kitty-300', receiver: false });
    // The sidecar gets the hello; its status turns receiver on.
    const [host] = t.children;
    expect(t.spawned[0]!.slice(0, 2)).toEqual(['bun', [join(t.root, 'ext', 'host.js')]]);
    await until(() => host!.toHost.length === 1, 'hello');
    expect(host!.toHost[0]).toEqual({ t: 'hello', sessionId: ID, sessionFile: `/sessions/${ID}.jsonl`, cwd: '/work/demo', title: 'Demo', pid: 4242 });
    host!.reply({ t: 'status', receiver: true, reason: '' });
    await until(() => read(t.file()).receiver === true, 'receiver on');
    await t.emit('agent_start', {}, t.ctx(ID));
    await until(() => read(t.file()).state === 'working', 'working');
    for (const [stopReason, aborted, outcome] of [['stop', false, 'done'], ['error', false, 'failed'], ['stop', true, '']] as const) {
      await t.emit('agent_start', {}, t.ctx(ID));
      await t.emit('agent_settled', { aborted }, t.ctx(ID, [assistant(stopReason)]));
      await until(() => { const record = read(t.file()); return record.state === 'idle' && record.lastOutcome === outcome && record; }, outcome || 'aborted');
    }
    expect(host!.toHost.filter((message) => message.t === 'state').map((message) => (message as { state: string }).state))
      .toEqual(['working', 'working', 'idle', 'working', 'idle', 'working', 'idle']);
    await t.emit('session_shutdown', {}, t.ctx(ID));
    expect(existsSync(t.file())).toBe(false);
    expect(host!.toHost.at(-1)).toEqual({ t: 'shutdown' });
    expect(host!.child.stdin.writableEnded).toBe(true);
  } finally { t.done(); }
});

posix('a session switch removes the old record and sidecar; a record of another Pi process stays; a bad session ID gets no record', async () => {
  const t = setup();
  const other = '019b2c3d-0000-7a6b-8c7d-0e1f2a3b4c5d';
  try {
    await t.emit('session_start', { reason: 'startup' }, t.ctx(ID));
    await until(() => existsSync(t.file()), 'first record');
    await t.emit('session_start', { reason: 'new' }, t.ctx(other));
    await until(() => existsSync(t.file(other)) && !existsSync(t.file()), 'switch');
    expect(t.children[0]!.toHost.at(-1)).toEqual({ t: 'shutdown' });
    expect(t.children).toHaveLength(2);
    // Another Pi process now owns the record file: shutdown leaves it.
    writeFileSync(t.file(other), JSON.stringify({ ...read(t.file(other)), piPid: 5555 }));
    await t.emit('session_shutdown', {}, t.ctx(other));
    expect(read(t.file(other)).piPid).toBe(5555);
    await t.emit('session_start', { reason: 'startup' }, t.ctx('../escape'));
    expect(t.children).toHaveLength(2);
    expect(readdirSync(t.recordsDir)).toEqual([`${other}.json`]);
    expect(text(await t.tools.get('status').execute('c1', {}))).toBe('ASB Bridge is not available: ASB cannot keep a record of this Pi session ID.');
  } finally { t.done(); }
});

posix('deliveries: phone steers, peer and connector follow up, and a throw from Pi is a refusal, never an error', async () => {
  let fail = false;
  const t = setup({ sendUserMessage: () => { if (fail) throw new Error('Pi is not ready'); } });
  try {
    await t.emit('session_start', { reason: 'startup' }, t.ctx(ID));
    const [host] = t.children;
    host!.reply({ t: 'deliver', id: 'm1', kind: 'phone', text: 'Hello from the phone.' });
    host!.reply({ t: 'deliver', id: 'm2', kind: 'peer', text: 'Peer message from codex-peer\nhello' });
    host!.reply({ t: 'deliver', id: 'm3', kind: 'connector', text: `${CONNECTOR}\nRun the tests.` });
    await until(() => host!.toHost.filter((message) => message.t === 'delivered').length === 3, 'delivered');
    expect(t.sent).toEqual([['Hello from the phone.', 'steer'], ['Peer message from codex-peer\nhello', 'followUp'],
      [`${CONNECTOR}\nRun the tests.`, 'followUp']]);
    fail = true;
    host!.reply({ t: 'deliver', id: 'm4', kind: 'phone', text: 'x' });
    await until(() => host!.toHost.find((message) => message.t === 'refused'), 'refused');
    expect(host!.toHost.find((message) => message.t === 'refused')).toEqual({ t: 'refused', id: 'm4', reason: 'Pi is not ready' });
  } finally { t.done(); }
});

posix('tools call the sidecar and give its text; no answer, a stop, or no sidecar gives an error result, never a throw', async () => {
  const t = setup();
  try {
    expect(Object.keys(t.tools.get('send_message').parameters.properties)).toEqual(['sessionId', 'reference', 'text', 'notify_when_idle']);
    expect(t.tools.get('send_message').description).toContain('Pi');
    const before = await t.tools.get('list_sessions').execute('c0', {});
    expect([text(before), before.isError]).toEqual(['ASB Bridge is not available: The Pi session has not started.', true]);
    await t.emit('session_start', { reason: 'startup' }, t.ctx(ID));
    const [host] = t.children;
    const pending = t.tools.get('send_message').execute('c1', { sessionId: 'x', text: 'hi' });
    await until(() => host!.toHost.find((message) => message.t === 'call'), 'call');
    const call = host!.toHost.find((message) => message.t === 'call') as Extract<ToHost, { t: 'call' }>;
    expect([call.tool, call.args]).toEqual(['send_message', { sessionId: 'x', text: 'hi' }]);
    host!.reply({ t: 'result', id: call.id, ok: true, text: '{"sent":true}' });
    const sent = await pending;
    expect([text(sent), sent.isError]).toEqual(['{"sent":true}', undefined]);
    // No answer within the call time.
    const late = await t.tools.get('status').execute('c2', {});
    expect([text(late), late.isError]).toEqual(['ASB Bridge did not answer. Check status before you send again.', true]);
    // The sidecar stops during a call: the call ends with the reason, and the record says receiver false.
    const waiting = t.tools.get('status').execute('c3', {});
    host!.child.emit('exit', 1);
    expect(text(await waiting)).toBe('ASB Bridge is not available: The ASB Bridge sidecar stopped.');
    await until(() => read(t.file()).receiver === false, 'receiver off');
  } finally { t.done(); }
});

posix('missing Bun: the record says receiver false and the tools name the reason; a throwing spawn never reaches Pi', async () => {
  const missing = setup({ spawn: () => {
    const item = fakeChild().child;
    queueMicrotask(() => item.emit('error', Object.assign(new Error('spawn bun ENOENT'), { code: 'ENOENT' })));
    return item;
  } });
  const throwing = setup({ spawn: () => { throw new Error('EPERM'); } });
  try {
    await missing.emit('session_start', { reason: 'startup' }, missing.ctx(ID));
    await until(() => existsSync(missing.file()), 'record');
    expect(text(await missing.tools.get('status').execute('c1', {}))).toBe('ASB Bridge is not available: Bun was not found.');
    expect(read(missing.file()).receiver).toBe(false);
    await throwing.emit('session_start', { reason: 'startup' }, throwing.ctx(ID));
    await until(() => existsSync(throwing.file()), 'record');
    expect(text(await throwing.tools.get('status').execute('c1', {}))).toBe('ASB Bridge is not available: Bun cannot start: EPERM.');
    // A sidecar that sends junk or nothing: no handler throws.
    await throwing.emit('agent_start', {}, throwing.ctx(ID));
    await throwing.emit('agent_settled', {}, { sessionManager: { getBranch() { throw new Error('broken'); } } });
    await throwing.emit('session_shutdown', {}, throwing.ctx(ID));
    expect(existsSync(throwing.file())).toBe(false);
  } finally { missing.done(); throwing.done(); }
});

posix('a repeat deliver line with the same ID gives Pi the text once and answers delivered two times', async () => {
  const t = setup();
  try {
    await t.emit('session_start', { reason: 'startup' }, t.ctx(ID));
    const [host] = t.children;
    host!.reply({ t: 'deliver', id: 'm1', kind: 'peer', text: 'Once.' });
    host!.reply({ t: 'deliver', id: 'm1', kind: 'peer', text: 'Once.' });
    await until(() => host!.toHost.filter((message) => message.t === 'delivered').length === 2, 'two answers');
    expect(t.sent).toEqual([['Once.', 'followUp']]);
    expect(host!.toHost.filter((message) => message.t === 'delivered')).toEqual([{ t: 'delivered', id: 'm1' }, { t: 'delivered', id: 'm1' }]);
  } finally { t.done(); }
});

posix('the sidecar env keeps only the folders and paths: no model API keys', async () => {
  const keep = { HOME: '/home/someone', PATH: '/usr/bin', XDG_RUNTIME_DIR: '/run/user/1000', XDG_STATE_HOME: '/state', CLAUDE_CONFIG_DIR: '/c',
    CODEX_HOME: '/codex', TMPDIR: '/tmp' };
  const t = setup({ env: { ...keep, ANTHROPIC_API_KEY: 'sk-made-up', OPENAI_API_KEY: 'sk-made-up', PI_CODING_AGENT_DIR: '/pi' } });
  try {
    await t.emit('session_start', { reason: 'startup' }, t.ctx(ID));
    expect((t.spawned[0]![2] as { env: Record<string, string> }).env).toEqual(keep);
    expect(sidecarEnv({ USERPROFILE: 'C:\\Users\\x', LOCALAPPDATA: 'L', APPDATA: 'A', TMP: 'T', TEMP: 'T', SystemRoot: 'S', windir: 'W', XDG_X: 'x',
      GEMINI_API_KEY: 'k' })).toEqual({ USERPROFILE: 'C:\\Users\\x', LOCALAPPDATA: 'L', APPDATA: 'A', TMP: 'T', TEMP: 'T', SystemRoot: 'S', windir: 'W',
      XDG_X: 'x' });
  } finally { t.done(); }
});

posix('the record keeps the Windows Terminal values only when they match the record rules', async () => {
  const good = setup({ env: { WT_SESSION: '0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b', ASB_PI_WT_WINDOW: 'asb-pi-019b2c3d' } });
  const bad = setup({ env: { WT_SESSION: 'not-a-guid', ASB_PI_WT_WINDOW: 'asb-pi-../x' } });
  try {
    for (const t of [good, bad]) {
      await t.emit('session_start', { reason: 'startup' }, t.ctx(ID));
      await until(() => existsSync(t.file()), 'record');
    }
    expect([read(good.file()).wtSession, read(good.file()).wtWindow]).toEqual(['0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b', 'asb-pi-019b2c3d']);
    expect(['wtSession', 'wtWindow'].filter((key) => key in read(bad.file()))).toEqual([]);
  } finally { good.done(); bad.done(); }
});

test('a throwing Pi API never throws from the extension factory', () => {
  const pi = { on() { throw new Error('no'); }, registerTool() { throw new Error('no'); }, sendUserMessage() {} };
  expect(() => createPiExtension({ recordsDir: '/nonexistent' })(pi)).not.toThrow();
});
