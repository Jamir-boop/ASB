import { expect, test } from 'bun:test';
import { Database } from 'bun:sqlite';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import net from 'node:net';
import { once } from 'node:events';
import { agyProcess, type AgyRecord } from '../../src/antigravity-data.mjs';
import { AGY_MAILBOX_TTL_MS, takeAgyMailbox } from '../../src/agy-mailbox.mjs';
import { bindAgy, checkAgyCaller } from '../src/agy';
import { agyReceiverError, agyRuntime, createAgyHost, promptLayout, promptZone, sameAboveTail } from '../src/agy-host';
import { Bridge } from '../src/bridge';
import { DeliveryRefused } from '../src/delivery';
import { typedAsOne } from '../../src/kitty-paste.mjs';
import { peers } from '../src/claude';

const linux = test.skipIf(process.platform !== 'linux');
const meta = (id: string) => ({ 'antigravity.google/root_conversation_id': id });
const identity = { agyPid: 222, agyStartTicks: '333' };
const body = '[ASB Bridge peer message from Fixture.]\nNext    line';
const screen = (text = '', tail = '') => `case output\n╭───────────╮\n${
  text.split('\n').map((line, index) => `│ ${index ? ' ' : '›'} ${line}   │`).join('\n')
}\n╰───────────╯\n${tail}`;

function fixture(kittyDelivery = true, listenOn = 'unix:/fake/kitty.sock', provider: 'agy' | 'mcode' = 'agy') {
  const root = mkdtempSync('/tmp/asb-agy-');
  const mailbox = join(root, 'asb-agy-mailbox');
  const id = randomUUID();
  const base = join(mailbox, id);
  const env = { HOME: root, XDG_RUNTIME_DIR: root, XDG_STATE_HOME: root, CLAUDE_CONFIG_DIR: join(root, 'claude') };
  let time = Date.now();
  // A record with a kitty file socket is typed; a record without one gets the mailbox (the `kittyDelivery` flag alone no longer decides).
  let record: AgyRecord = { ...identity, conversationId: id, workspace: root, state: 'idle', event: 'SessionStart',
    stateAtMs: time - 2_000, createdAtMs: time - 3_000,
    ...(kittyDelivery && listenOn.startsWith('unix:') ? { kittyWindowId: '2', kittyPid: '3', kittyListenOn: listenOn } : {}) };
  const update = (fields: Partial<AgyRecord>) => record = { ...record, ...fields };
  const calls: string[][] = [];
  const pasted: string[] = [];
  let checks = 0;
  let view = screen();
  const setScreen = (text: string) => { view = text; };
  let afterRead: (() => Promise<unknown>) | undefined;
  let afterPaste: (() => void) | undefined;
  let onProofWait: (() => void) | undefined;
  let validFocus = true;
  const runStop = () => takeAgyMailbox({ conversationId: id }, env);
  const makeHost = () => createAgyHost({ id, pid: process.pid, state: root, mailbox, now: () => time, read: async () => record,
    kittyDelivery, provider, focus: async () => { checks++; return validFocus ? { listenOn, windowId: '2' } : null; },
    exec: async (args: string[], input?: string) => {
      calls.push(args);
      if (input !== undefined) pasted.push(input);
      if (args[3] === 'get-text') await afterRead?.();
      return view;
    }, wait: async ms => {
      if (ms === 100) { time += ms; onProofWait?.(); return; }
      if (!pasted.length) { expect(ms).toBe(300); time += ms; return; }
      expect(ms).toBe(pasted.length > 1 && calls.at(-1)?.[3] === 'send-text' ? 300 : 150);
      time += ms;
      view = screen(pasted.join(''));
      afterPaste?.();
    } });
  const host = makeHost();
  return { root, mailbox, base, id, env, host, makeHost, update, calls, pasted, setScreen, runStop, close: () => rmSync(root, { recursive: true, force: true }),
    checks: () => checks, now: () => time, advance: (ms: number) => time += ms, poll: () => host.poll(record),
    beforeGetText: (fn: typeof afterRead) => { afterRead = fn; }, afterPaste: (fn: typeof afterPaste) => { afterPaste = fn; },
    onProofWait: (fn: () => void) => { onProofWait = fn; },
    invalidateTarget: () => { validFocus = false; } };
}

linux('finds an agy ancestor through at most eight parents, including the immediate parent', async () => {
  const read = (agyPid: number) => async (pid: number, name: string) => name === 'comm' ? (pid === agyPid ? 'agy' : 'sh') :
    `${pid} (test) S ${pid - 1} ${Array(17).fill('0').join(' ')} 333 0`;
  for (const depth of [1, 8]) expect(await agyProcess(100, read(100 - depth))).toEqual({ agyPid: 100 - depth, agyStartTicks: '333' });
  expect(await agyProcess(100, read(91))).toBeNull();
  expect(await agyProcess(100, async () => { throw new Error(); })).toBeNull();
});

linux('binds only the newest matching hook record, changes conversation, and cleans only its stale mailbox files', async () => {
  const f = fixture(false);
  const former = randomUUID(), wrong = randomUUID();
  const a = f.update({});
  let rows = [a, { ...a, conversationId: former, stateAtMs: a.stateAtMs - 1 },
    { ...a, conversationId: wrong, agyStartTicks: 'different', stateAtMs: a.stateAtMs + 1 }];
  let ticks = identity.agyStartTicks;
  const binding = bindAgy({ identity, home: f.root, env: f.env, kittyDelivery: false, read: async () => rows, startOf: async () => ticks });
  try {
    mkdirSync(f.mailbox, { mode: 0o700 });
    for (const id of [f.id, former, wrong]) for (const suffix of ['.msg', '.msg.83', '.msg.old.tmp', '.taken', '.continued']) {
      writeFileSync(join(f.mailbox, `${id}${suffix}`), 'stale', { mode: 0o600 });
    }
    await binding.tick();
    expect(binding.current(meta(f.id.toUpperCase())).status().transport).toBe('agy');
    expect(peers(f.env.CLAUDE_CONFIG_DIR)[0]).toMatchObject({ entrypoint: 'agy-asb-bridge', agyConversationId: f.id, name: expect.stringMatching(/^agy-/) });
    expect(statSync(join(f.root, '.local/state/asb-bridge/agy')).mode & 0o777).toBe(0o700);
    expect(readdirSync(f.mailbox).every(name => name.startsWith(wrong))).toBe(true);
    expect(() => binding.current(meta(wrong))).toThrow('does not match');
    expect(() => checkAgyCaller(undefined, f.id)).toThrow('does not match');
    expect(() => checkAgyCaller({ conversation_id: f.id }, f.id)).toThrow('does not match');
    const first = binding.current(meta(f.id));
    await first.updateRuntime({ status: 'busy', mode: 'unknown' });
    rows = [{ ...a, conversationId: former, stateAtMs: a.stateAtMs + 5 }];
    await binding.tick();
    expect(() => binding.current(meta(f.id))).toThrow('does not match');
    expect(binding.current(meta(former)).status().threadId).toBe(former);
    expect(peers(f.env.CLAUDE_CONFIG_DIR).map(p => p.sessionId)).toEqual([former]);
    ticks = 'reused';
    expect(await binding.tick()).toBe(false);
    expect(peers(f.env.CLAUDE_CONFIG_DIR)).toEqual([]);
  } finally { await binding.close(); f.close(); }
});

linux('no matching record for 30 seconds changes the error without stopping receiver discovery', async () => {
  const f = fixture(false);
  let rows: AgyRecord[] = [];
  const binding = bindAgy({ identity, home: f.root, env: f.env, kittyDelivery: false, read: async () => rows,
    startOf: async () => identity.agyStartTicks, now: f.now });
  try {
    await binding.tick();
    expect(() => binding.current(meta(f.id))).toThrow('Waiting');
    f.advance(30_001);
    await binding.tick();
    expect(() => binding.current(meta(f.id))).toThrow('no agy hook record');
    expect(peers(f.env.CLAUDE_CONFIG_DIR)).toEqual([]);
    rows = [f.update({ stateAtMs: f.now() })];
    await binding.tick();
    expect(binding.current(meta(f.id)).status()).toMatchObject({ threadId: f.id, transport: 'agy', replyAddress: expect.any(String) });
    expect(peers(f.env.CLAUDE_CONFIG_DIR).map(peer => peer.sessionId)).toEqual([f.id]);
  } finally { await binding.close(); f.close(); }
});

linux('two agy receivers for one conversation keep exactly one registration and a clear receiverError', async () => {
  const f = fixture(false);
  const a = f.update({}), b = { ...a, agyPid: 999 };
  const placeholder = Bun.spawn(['/bin/sleep', '30'], { stdout: 'ignore', stderr: 'ignore' });
  const first = bindAgy({ identity, home: f.root, env: f.env, kittyDelivery: false, read: async () => [a], startOf: async () => '333' });
  const second = bindAgy({ identity: { ...identity, agyPid: b.agyPid }, home: f.root, env: f.env, kittyDelivery: false,
    pid: placeholder.pid, read: async () => [b], startOf: async () => '333' });
  try {
    await Promise.all([first.tick(), second.tick()]);
    const wins = [first, second].filter(candidate => { try { candidate.current(meta(f.id)); return true; } catch { return false; } });
    expect(wins).toHaveLength(1);
    const winner = wins[0]!;
    const loser = winner === first ? second : first;
    expect(() => loser.current(meta(f.id))).toThrow(agyReceiverError);
    expect(peers(f.env.CLAUDE_CONFIG_DIR)).toHaveLength(1);
    const inbox = winner.current(meta(f.id)).session();
    await loser.tick();
    expect(winner.current(meta(f.id)).session()).toEqual(inbox);
  } finally { await first.close(); await second.close(); placeholder.kill(); await placeholder.exited; f.close(); }
});

async function fixtureSender(f: ReturnType<typeof fixture>) {
  const socket = join(f.root, 'sender.sock');
  const sender = randomUUID();
  const received: string[] = [];
  const peer = net.createServer(conn => conn.on('data', chunk => received.push(chunk.toString())));
  peer.listen(socket);
  await once(peer, 'listening');
  chmodSync(socket, 0o600);
  mkdirSync(join(f.env.CLAUDE_CONFIG_DIR, 'sessions'), { recursive: true, mode: 0o700 });
  writeFileSync(join(f.env.CLAUDE_CONFIG_DIR, 'sessions', `${process.ppid}.json`), JSON.stringify({ pid: process.ppid, name: 'Fixture', sessionId: sender,
    messagingSocketPath: socket, cwd: f.root, peerProtocol: 1 }));
  return {
    async transmit(bridge: Bridge, text: string, expected = 'accepted') {
      const id = randomUUID();
      const conn = net.createConnection(bridge.status().replyAddress!.slice(4));
      await once(conn, 'connect');
      conn.end(`${JSON.stringify({ msgV: 1, type: 'user', msg_id: id, from: `uds:${socket}`, session_id: f.id, message: { role: 'user', content: text } })}\n`);
      await once(conn, 'close');
      const stop = Date.now() + 2000;
      while (!bridge.status().messages.some(row => row.id === id && row.status === expected) && Date.now() < stop) await Bun.sleep(5);
      expect(bridge.status().messages.find(row => row.id === id)?.status).toBe(expected);
      return id;
    },
    receipts: () => received.join('').trim().split('\n').filter(Boolean).map(line => JSON.parse(line)),
    close: () => new Promise<void>(resolve => peer.close(() => resolve())),
  };
}

linux('a newer child hook record and a second server leave the root receiver and mailbox in place', async () => {
  const f = fixture(false);
  const sender = await fixtureSender(f);
  const record = f.update({ event: 'PreInvocation', state: 'working' });
  const childId = randomUUID();
  const placeholder = Bun.spawn(['/bin/sleep', '30'], { stdout: 'ignore', stderr: 'ignore' });
  let rows = [record];
  const options = { identity, home: f.root, env: f.env, kittyDelivery: false, read: async () => rows, startOf: async () => '333', now: f.now };
  const first = bindAgy(options), second = bindAgy({ ...options, pid: placeholder.pid });
  try {
    await first.tick();
    const root = first.current(meta(f.id));
    const session = root.session();
    const id = await sender.transmit(root, body);
    await first.tick();
    await second.tick();
    expect(() => second.current(meta(f.id))).toThrow(agyReceiverError);

    rows = [record, { ...record, conversationId: childId, parentConversationId: f.id, stateAtMs: f.advance(30_000) }];
    await first.tick();
    await second.tick();
    expect(first.current(meta(f.id))).toBe(root);
    expect(root.session()).toEqual(session);
    expect(() => second.current(meta(f.id))).toThrow(agyReceiverError);
    expect(peers(f.env.CLAUDE_CONFIG_DIR).filter(p => p.entrypoint === 'agy-asb-bridge').map(p => p.sessionId)).toEqual([f.id]);
    expect(root.status().messages.find(row => row.id === id)).toMatchObject({ status: 'accepted', drop_reason: null });
    expect(sender.receipts()).toEqual([]);

    await first.close();
    expect(await f.runStop()).toBeNull();
    await second.tick();
    expect(second.current(meta(f.id)).session()).toMatchObject({ active: 1, pid: placeholder.pid });
    expect(await f.runStop()).toContain(body);
    expect(await f.runStop()).toBeNull();
  } finally {
    await first.close();
    await second.close();
    placeholder.kill();
    await placeholder.exited;
    await sender.close();
    f.close();
  }
});

for (const [label, scenario] of [
  ['types and receipts a waiting input once', 'proven'],
  ['does not retry an Enter that lacks proof', 'unproven'],
  ['records unknown on close during typing and does not retry', 'typing'],
  ['drops an input only after its original deadline', 'expired'],
] as const) linux(`a re-registered agy host ${label}`, async () => {
  const expired = scenario === 'expired', prove = scenario === 'proven';
  const f = fixture();
  const sender = await fixtureSender(f);
  const stateDir = join(f.root, 'state');
  let host = f.host;
  let bridge = new Bridge(f.id, f.env.CLAUDE_CONFIG_DIR, stateDir, '', host);
  const close = async () => {
    await host.close();
    await bridge.updateRuntime(agyRuntime(undefined));
    await bridge.close();
  };
  try {
    await bridge.start(f.root, f.root);
    await bridge.setPolicy('hold');
    const id = await sender.transmit(bridge, body, 'held');
    await bridge.setPolicy('accept');
    expect(bridge.status().unreadCount).toBe(1);
    expect(f.pasted).toEqual([]);
    await close();
    const db = new Database(join(stateDir, `${f.id}.sqlite`), { readonly: true });
    try {
      expect(db.query('SELECT status,expires_at,drop_reason FROM messages WHERE id=?').get(id)).toEqual({
        status: 'accepted', expires_at: f.now() + AGY_MAILBOX_TTL_MS, drop_reason: null,
      });
    } finally { db.close(); }
    expect(sender.receipts().map(r => r.status)).toEqual(['held']);

    f.advance(expired ? AGY_MAILBOX_TTL_MS : 5000);
    host = f.makeHost();
    bridge = new Bridge(f.id, f.env.CLAUDE_CONFIG_DIR, stateDir, '', host);
    await bridge.start(f.root, f.root);
    const tick = async (record: AgyRecord) => {
      await host.poll(record);
      await bridge.updateRuntime(agyRuntime(record));
    };
    let afterClose: ReturnType<Bridge['status']> | undefined;
    if (scenario === 'typing') f.beforeGetText(async () => {
      if (!f.pasted.length) return;
      f.beforeGetText(undefined);
      await host.close();
      await bridge.updateRuntime(agyRuntime(undefined));
      afterClose = bridge.status();
    });
    await tick(f.update({}));
    if (scenario === 'typing') {
      expect(afterClose?.messages.find(row => row.id === id)?.status).toBe('unknown');
      expect(afterClose?.unreadCount).toBe(0);
    }
    if (prove) await tick(f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.advance(150) }));
    if (expired) {
      expect(f.calls).toEqual([]);
      expect(bridge.status().messages.find(row => row.id === id)).toMatchObject({ status: 'dropped', drop_reason: 'receiver-closed' });
      expect(sender.receipts()).toHaveLength(2);
      expect(sender.receipts()[1]).toMatchObject({ orig_msg_id: id, status: 'dropped', drop_reason: 'receiver-closed' });
    } else {
      await close();
      host = f.makeHost();
      bridge = new Bridge(f.id, f.env.CLAUDE_CONFIG_DIR, stateDir, '', host);
      await bridge.start(f.root, f.root);
      const stateAtMs = f.now();
      f.advance(2000);
      f.setScreen(screen());
      await tick(f.update({ event: 'Stop', state: 'done', stateAtMs }));
      expect(f.pasted).toHaveLength(1);
      expect(f.pasted[0]).toContain(body);
      expect(f.calls.filter(args => args[3] === 'send-key')).toHaveLength(scenario === 'typing' ? 0 : 1);
      expect(bridge.status().messages.find(row => row.id === id)?.status).toBe(prove ? 'accepted' : 'unknown');
      expect(sender.receipts().map(r => [r.orig_msg_id, r.status])).toEqual(prove ? [[id, 'held'], [id, 'delivered']] : [[id, 'held']]);
    }
    expect(bridge.status().unreadCount).toBe(0);
  } finally { await close(); await sender.close(); f.close(); }
});

linux('maps runtime, removes every prohibited control, and refuses 6001 characters and 61 lines', async () => {
  const f = fixture(false);
  try {
    for (const state of ['idle', 'done', 'failed', 'working', 'question'] as const) {
      const record = f.update({ state });
      expect(agyRuntime(record)).toEqual({ status: ['working', 'question'].includes(state) ? 'busy' : 'idle', mode: 'unknown' });
      expect(agyRuntime({ ...record, background: true }).status).toBe('busy');
    }
    // A control character is removed before the text is measured or typed: the message arrives as plain text.
    const controls = Array.from({ length: 160 }, (_, i) => i).filter(i => (i < 32 && i !== 9 && i !== 10) || i >= 127);
    const mailbox = join(f.root, 'control-mailbox');
    mkdirSync(mailbox, { mode: 0o700 });
    const conversation = randomUUID();
    const host = createAgyHost({ id: conversation, pid: process.pid, mailbox, now: () => Date.now(),
      read: async () => ({ conversationId: conversation, workspace: f.root, state: 'idle', stateAtMs: 0, createdAtMs: 0,
        event: 'Stop', agyPid: 222, agyStartTicks: '333' }), kittyDelivery: false,
      focus: async () => null, exec: async () => { expect.unreachable(); return ''; }, wait: async () => {} });
    try {
      for (const code of controls) {
        await expect(host.deliver(randomUUID(), `A${String.fromCharCode(code)}B`)).resolves.toEqual({ status: 'accepted', turnId: null });
      }
      // Each queued text must be the cleaned AB, not only an accepted delivery.
      await host.poll({ conversationId: conversation, workspace: f.root, state: 'idle', stateAtMs: Date.now() - 2000, createdAtMs: 0,
        event: 'Stop', agyPid: 222, agyStartTicks: '333' });
      const stored = JSON.parse(readFileSync(join(mailbox, `${conversation}.msg`), 'utf8')).text;
      expect(stored).toBe('AB');
      expect(controls.length).toBe(63);
    } finally { await host.close(); }
    for (const text of ['a'.repeat(6001), Array(61).fill('x').join('\n'), 'A'.repeat(7000)]) {
      await expect(f.host.deliver(randomUUID(), text)).rejects.toThrow(DeliveryRefused);
    }
    await expect(f.host.deliver(randomUUID(), 'newline\nand\ttab')).resolves.toEqual({ status: 'accepted', turnId: null });
    expect(f.calls).toEqual([]);
  } finally { await f.host.close(); f.close(); }
});

linux('removes every control but tab and newline before typing, with a safe first line for /, !, and ?', async () => {
  const f = fixture();
  try {
    const id = randomUUID();
    // ESC, C1 CSI (0x9b), and NUL are removed. CRLF becomes one newline.
    await f.host.deliver(id, 'tail\x1b[201~\r\nline\u009b2\x00end', true);
    await f.poll();
    expect(f.pasted).toEqual(['tail[201~\nline2end']);
    expect(f.pasted[0]).not.toContain('\x1b');
    f.advance(10_000);
    await f.host.close();
  } finally { f.close(); }
  for (const [input, typed] of [['/exit', 'Message:\n/exit'], ['!echo hi', 'Message:\n!echo hi'], ['/help\nline 2', 'Message:\n/help\nline 2'],
    ['?x', 'Message:\n?x'], ['ok /exit', 'ok /exit'], ['\\slash', '\\slash']] as const) {
    const g = fixture();
    try {
      await g.host.deliver(randomUUID(), input, true);
      await g.poll();
      expect(g.pasted).toEqual([typed]);
    } finally { await g.host.close(); g.close(); }
  }
  for (const input of ['/exit', '!echo hi', '/help\nline 2', '?x']) {
    const g = fixture();
    try {
      await g.host.deliver(randomUUID(), input, true, undefined, true);
      await g.poll();
      expect(g.pasted).toEqual([input]);
    } finally { await g.host.close(); g.close(); }
  }
});

test('the MCP permission dialog is not an idle prompt with one or two borders', () => {
  const title = 'Antigravity CLI\nASB Bridge MCP tool: list_sessions';
  const border = '──────────────────────────────';
  const options = 'Allow calling this tool?\n> 1. Yes, allow tool call\n  2. Yes, allow this tool always\n  3. Yes, allow all tools from this server\n  4. No, deny tool call';
  const hint = '↑/↓ Navigate · tab Amend';
  expect(promptZone([title, border, options, hint].join('\n'))).toBeNull();
  expect(promptZone([title, border, options, border, hint].join('\n'))).toBeNull();
  expect(promptZone(`${title}\n${border}\n${options}\n${hint}\n${screen()}`)).toBeNull();
});

// The mcode prompt in kitty: a hint line above the box, and a count of hidden lines in the top border of a long text.
const mcodeBorder = '   ───────────────────────────────────────────────────────────────────';
const mcodeEmpty = ['case output', '   Start · @ file or Plugin · / autocomplete', mcodeBorder, ' ›  Ask Mcode to do anything', mcodeBorder, '',
  ' ~/proj │ Auto │ ✦ M3.1-Flash · Effort default │ Context 512K'].join('\n');
const mcodeHi = ['case output', '   Prompt · Enter send · Shift+Enter newline', mcodeBorder, ' ›  hi', mcodeBorder].join('\n');
const mcodeLong = (tail: string) => ['case output', '   Long draft · Ctrl+G edit · Enter send', '   ─── ↑ 48 more ─────────────────────', ` ›  ${tail}`, `    ${tail}`,
  '   ─────────────────────────────'].join('\n');

test('mcode screen rules: the placeholder is empty, the hint line is not above, and a counted border opens a tail zone', () => {
  expect(promptZone(mcodeEmpty, 'mcode')).toEqual(['']);
  expect(promptLayout(mcodeEmpty, 'mcode')).toEqual({ zone: [''], above: 'case output' });
  expect(promptLayout(mcodeHi, 'mcode')).toEqual({ zone: ['hi'], above: 'case output' });
  expect(promptLayout(mcodeLong('word word word'), 'mcode'))
    .toEqual({ zone: ['↑ 48 more lines', 'word word word', 'word word word'], above: 'case output' });
});

test('agy reads the mcode screens as before', () => {
  expect(promptLayout(mcodeEmpty)).toEqual({ zone: ['Ask Mcode to do anything'], above: 'case output\n   Start · @ file or Plugin · / autocomplete' });
  expect(promptLayout(mcodeHi)).toEqual({ zone: ['hi'], above: 'case output\n   Prompt · Enter send · Shift+Enter newline' });
  expect(promptLayout(mcodeLong('word word word'))).toEqual({ zone: null, above: mcodeLong('word word word') });
});

async function expectMissingTail(f: ReturnType<typeof fixture>, id: string) {
  expect(f.calls.some(args => args[3] === 'send-key')).toBe(false);
  expect((await f.host.inputs([id])).withdrawn).toEqual([{ id, clientId: id, reason: 'paste-unverified' }]);
  expect(readFileSync(join(f.root, 'kitty-verify.log'), 'utf8')).toContain(' tail-missing ');
}

for (const provider of ['mcode', 'agy'] as const) linux(`${provider} waits for Stop after two hours of work`, async () => {
  const f = fixture(true, undefined, provider);
  const id = randomUUID();
  const marks: (number | null)[] = [];
  try {
    if (provider === 'mcode') {
      f.setScreen(mcodeEmpty);
      f.afterPaste(() => f.setScreen(mcodeHi));
    }
    f.update({ state: 'working', event: 'PreInvocation' });
    const createdAt = f.now();
    await f.host.deliver(id, 'hi', true, { createdAt, expiresAt: null, checkpoint: deadline => marks.push(deadline) });
    for (let i = 0; i < 10; i++) {
      f.advance(1000);
      await f.poll();
    }
    expect(marks).toEqual([createdAt + AGY_MAILBOX_TTL_MS]);
    f.advance(AGY_MAILBOX_TTL_MS - 10_000);
    await f.poll();
    expect((await f.host.inputs([id])).withdrawn).toEqual([]);
    f.advance(30 * 60_000);
    await f.poll();
    expect(f.pasted).toEqual([]);
    f.advance(30 * 60_000);
    await f.host.poll(f.update({ state: 'done', event: 'Stop', stateAtMs: f.now() - 2000 }));
    expect(f.pasted).toEqual(['hi']);
    await f.host.poll(f.update({ state: 'working', event: 'PreInvocation', stateAtMs: f.advance(150) }));
    expect((await f.host.inputs([id])).consumed).toEqual([{ id, clientId: id }]);
    expect(marks.at(-1)).toBeNull();
  } finally { await f.host.close(); f.close(); }
});

linux('a restored working session cannot extend a message past 24 hours from creation', async () => {
  const f = fixture(true, undefined, 'mcode');
  const id = randomUUID();
  try {
    const createdAt = f.now();
    f.advance(23 * AGY_MAILBOX_TTL_MS);
    await f.host.deliver(id, 'hi', true, { createdAt, expiresAt: f.now() + 60_000, checkpoint() {} });
    f.update({ state: 'working' });
    await f.poll();
    f.advance(AGY_MAILBOX_TTL_MS - 1);
    await f.poll();
    expect((await f.host.inputs([id])).withdrawn).toEqual([]);
    f.advance(1);
    await f.poll();
    expect((await f.host.inputs([id])).withdrawn).toEqual([{ id, clientId: id, reason: 'agy-not-at-stop' }]);
    f.advance(AGY_MAILBOX_TTL_MS);
    await f.poll();
    expect(f.pasted).toEqual([]);
  } finally { await f.host.close(); f.close(); }
});

linux('a missing record or a question does not extend the hour', async () => {
  for (const state of [undefined, 'question'] as const) {
    const f = fixture();
    const id = randomUUID();
    try {
      await f.host.deliver(id, 'hi', true);
      f.advance(AGY_MAILBOX_TTL_MS);
      await f.host.poll(state && f.update({ state }));
      expect((await f.host.inputs([id])).withdrawn).toEqual([{ id, clientId: id, reason: state ? 'agy-not-at-stop' : 'expired-in-mailbox' }]);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('work extends the published mailbox file and the next input without making the file replayable', async () => {
  const f = fixture(false);
  const marks: (number | null)[] = [];
  const id = randomUUID(), next = randomUUID();
  try {
    const createdAt = f.now();
    await f.host.deliver(id, body, true, { createdAt, expiresAt: null, checkpoint: deadline => marks.push(deadline) });
    await f.host.deliver(next, body, true);
    f.update({ state: 'working' });
    await f.poll();
    const file = `${f.base}.msg`;
    const initial = statSync(file).mtimeMs;
    f.advance(59_000);
    await f.poll();
    expect(statSync(file).mtimeMs).toBe(initial);
    f.advance(AGY_MAILBOX_TTL_MS - 59_000);
    await f.poll();
    expect(Math.round(statSync(file).mtimeMs)).toBe(f.now());
    expect(marks).toEqual([createdAt + AGY_MAILBOX_TTL_MS, null]);
    expect((await f.host.inputs([id, next])).withdrawn).toEqual([]);
  } finally { await f.host.close(); f.close(); }
});

linux('mcode types into an empty prompt and verifies a short text with a new hint line and a long text by its tail', async () => {
  const long = 'word '.repeat(700).trimEnd();
  for (const [text, typed, matched] of [['hi', mcodeHi, true], [long, mcodeLong('word word word'), true],
    [long, mcodeLong('word word wrong'), false]] as const) {
    const f = fixture(true, 'unix:/fake/kitty.sock', 'mcode');
    try {
      const id = randomUUID();
      f.setScreen(mcodeEmpty);
      f.afterPaste(() => f.setScreen(typed));
      await f.host.deliver(id, text, true);
      await f.poll();
      expect(f.pasted).toEqual([text]);
      if (!matched) {
        await expectMissingTail(f, id);
        continue;
      }
      expect(f.calls.filter(args => args[3] === 'get-text')).toHaveLength(4);
      expect(f.calls.at(-1)?.at(-1)).toBe('enter');
      expect((await f.host.inputs([id])).withdrawn).toEqual([]);
    } finally { await f.host.close(); f.close(); }
  }
});

// mcode 0.8.9 folds fast typed text into `[paste #N +M lines]` or `[paste #N C chars]` (seen live with a 4,182-character message).
const mcodePaste = (zone: string) => ['case output', '   Long draft · Ctrl+G edit · Enter send', mcodeBorder, ` ›  ${zone}`, mcodeBorder].join('\n');

linux('mcode verifies its folded paste markers and accepts unknown counts only with the correct tail', async () => {
  const lines = Array.from({ length: 25 }, (_, i) => i % 5 === 4 ? '' : `made-up line ${i} `.padEnd(160, 'w'));
  lines[24] = 'the last made-up line';
  const text = lines.join('\n');
  for (const [body, typed, matched] of [
    [text, mcodePaste('[paste #1 +24 lines]the last made-up line'), true],
    [text, mcodePaste('[paste #1 +24 lines]the last made-up lint'), null],
    [text, mcodePaste('[paste #1 +20 lines]the last made-up line'), false],
    ['y'.repeat(70), mcodePaste('[paste #1 70 chars]'), true],
  ] as const) {
    const f = fixture(true, 'unix:/fake/kitty.sock', 'mcode');
    try {
      const id = randomUUID();
      f.setScreen(mcodeEmpty);
      f.afterPaste(() => f.setScreen(typed));
      await f.host.deliver(id, body, true);
      await f.poll();
      if (matched === null) {
        await expectMissingTail(f, id);
        continue;
      }
      expect(f.calls.filter(args => args[3] === 'get-text')).toHaveLength(matched ? 4 : 5);
      expect(f.calls.at(-1)?.at(-1)).toBe('enter');
      expect((await f.host.inputs([id])).withdrawn).toEqual([]);
    } finally { await f.host.close(); f.close(); }
  }
});

// Seen live on 2026-12-24: the end of a turn changed the screen above the prompt, and the marker hides the end of the text.
linux('agy and mcode send a completely folded text also when the screen above the prompt changed', async () => {
  const text = 'made-up words '.repeat(71).trim() + '\nthe last made-up line';
  for (const provider of ['mcode', 'agy'] as const) {
    const box = (zone: string) => provider === 'mcode' ? mcodePaste(zone) : screen(zone);
    const word = provider === 'mcode' ? 'paste' : 'Pasted text';
    for (const [marker, sent] of [[`[${word} #1 ${text.length} chars]`, true], [`[${word} #1 +1 lines]`, true],
      [`[${word} #1 ${text.length - 40} chars]`, false]] as const) {
      const f = fixture(true, 'unix:/fake/kitty.sock', provider);
      try {
        const id = randomUUID();
        if (provider === 'mcode') f.setScreen(mcodeEmpty);
        f.afterPaste(() => f.setScreen(box(marker).replace(/^.*\n/, 'another line\nthe turn ended\n')));
        await f.host.deliver(id, text, true);
        await f.poll();
        if (!sent) {
          await expectMissingTail(f, id);
          continue;
        }
        expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', 'get-text', 'get-text', 'get-text', 'send-key']);
        expect(f.pasted).toEqual([text]);
        expect((await f.host.inputs([id])).withdrawn).toEqual([]);
      } finally { await f.host.close(); f.close(); }
    }
  }
});

// Made-up mcode panels in their frames (launcher Ge/$n/Ee): the Ask panel, and the approval dialog of a bash call.
const mcodeAsk = ['   ╭─ Ask ─────────────────────────────────────────────── 1 of 1 ─╮', '   │ Synthetic header                                              │',
  '   │ Synthetic: which color?                                       │', '   │                                                               │',
  '   │ › 1  Teal                                                     │', '   │   2  Amber                                                    │',
  '   │   3  Other…                                                   │', '   ├───────────────────────────────────────────────────────────────┤',
  '   │ ↑↓ move · 1-3 select · Enter send · Esc cancel                │', '   ╰───────────────────────────────────────────────────────────────╯'].join('\n');
const mcodeApproval = ['   ╭─ ◆ Approval required ───────────────────────────────── Bash ─╮', '   │ Run this command?                                             │',
  '   │                                                               │', '   │   ls -la                                                      │', '   │                                                               │',
  '   │ › 1 Allow for this conversation                               │', '   │   2 Always allow matching actions                             │',
  '   │   3 Deny and guide MCode                                      │', '   ├───────────────────────────────────────────────────────────────┤',
  '   │ ↑/↓ choose · Enter confirm · Esc deny · Ctrl+C stop           │', '   ╰───────────────────────────────────────────────────────────────╯'].join('\n');

linux('mcode sends a 22-line message folded in the middle of line 15 at 200 columns', async () => {
  const line = (length: number) => 'o sierra tango alpha bravo café '.repeat(14).slice(0, length);
  const lines = [...Array<string>(14).fill(line(128)), line(396), line(201), line(201), ...Array<string>(4).fill(line(62)), line(63)];
  const text = lines.join('\n');
  const visible = [`[paste #1 +14 lines]${lines[14]!.slice(64)}`, ...lines.slice(15)];
  const view = mcodePaste(visible.flatMap(row => row.match(/.{1,195}/g) ?? []).join('\n'));
  const zone = promptZone(view, 'mcode')!;
  expect(text).toHaveLength(2922);
  expect(zone).toHaveLength(11);
  expect(typedAsOne(text, zone)).toBe(false);
  const f = fixture(true, 'unix:/fake/kitty.sock', 'mcode');
  try {
    const id = randomUUID();
    f.setScreen(mcodeEmpty);
    f.afterPaste(() => f.setScreen(view));
    await f.host.deliver(id, text, true);
    await f.poll();
    expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', 'get-text', 'get-text', 'get-text', 'send-key']);
    expect(f.calls.at(-1)?.at(-1)).toBe('enter');
    expect((await f.host.inputs([id])).withdrawn).toEqual([]);
  } finally { await f.host.close(); f.close(); }
});

linux('mcode waits for two equal empty layouts before typing', async () => {
  for (const second of [mcodeHi, mcodeEmpty.replace('case output', 'new output')]) {
    const f = fixture(true, 'unix:/fake/kitty.sock', 'mcode');
    try {
      f.setScreen(mcodeEmpty);
      f.beforeGetText(async () => { if (f.calls.length === 2) f.setScreen(second); });
      await f.host.deliver(randomUUID(), 'hi', true);
      const start = f.now();
      await f.poll();
      expect(f.now() - start).toBe(300);
      expect(f.pasted).toEqual([]);
      f.setScreen(mcodeEmpty);
      f.afterPaste(() => f.setScreen(mcodeHi));
      await f.poll();
      expect(f.pasted).toEqual(['hi']);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('mcode accepts post-turn output above a stable field unless UserPromptSubmit changes the record', async () => {
  for (const submitted of [false, true]) {
    const f = fixture(true, 'unix:/fake/kitty.sock', 'mcode');
    try {
      const id = randomUUID();
      f.setScreen(mcodeEmpty);
      let reads = 0;
      f.afterPaste(() => {
        f.setScreen(mcodeHi.replace('case output', `output ${++reads}`));
        if (submitted && reads === 3) f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.now() });
      });
      await f.host.deliver(id, 'hi', true);
      await f.poll();
      expect(reads).toBe(3);
      expect(f.calls.some(args => args[3] === 'send-key')).toBe(!submitted);
      expect((await f.host.inputs([id])).withdrawn).toEqual(submitted ? [{ id, clientId: id, reason: 'paste-unverified' }] : []);
      const file = join(f.root, 'kitty-verify.log');
      if (submitted) expect(readFileSync(file, 'utf8')).toBe(`${new Date(f.now()).toISOString()} mcode record-changed 2 1\n`);
      else expect(existsSync(file)).toBe(false);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('kitty diagnostics keep only the last 200 metadata lines with owner-only access', async () => {
  for (const code of ['no-prompt-box', 'zone-empty', 'never-stable', 'tail-missing']) {
    const f = fixture();
    try {
      const file = join(f.root, 'kitty-verify.log');
      writeFileSync(file, 'oldest\n' + 'older\n'.repeat(199));
      f.afterPaste(() => f.setScreen(code === 'no-prompt-box' ? 'gone' : code === 'zone-empty' ? screen()
        : code === 'tail-missing' ? screen('partial') : screen(`draw ${f.now()}`)));
      await f.host.deliver(randomUUID(), body, true);
      await f.poll();
      expect(statSync(file).mode & 0o777).toBe(0o600);
      expect(readFileSync(file, 'utf8')).toBe('older\n'.repeat(199) + `${new Date(f.now()).toISOString()} agy ${code} ${body.length} 2\n`);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('agy and mcode wait for three equal reads of an unknown fold or partial text', async () => {
  const text = Array.from({ length: 22 }, (_, i) => `made-up line ${i}`).join('\n');
  for (const provider of ['agy', 'mcode'] as const) {
    for (const [input, final, send] of [
      ['\n'.repeat(21) + 'made-up line 21', '[Pasted #1 21 lines]made-up line 21', true],
      [text, '[Pasted #1 20 lines]made-up line 20\nmade-up line 21', true],
      [text, '[Pasted #1 21 lines]made-up line 21', false],
      [text, '[Pasted #1 22 lines]', false],
      [text, 'made-up line 12', false],
    ] as const) {
      const f = fixture(true, 'unix:/fake/kitty.sock', provider);
      try {
        const id = randomUUID();
        const draw = provider === 'agy' ? screen : mcodePaste;
        const frames = ['made', 'made-up'];
        if (provider === 'mcode') f.setScreen(mcodeEmpty);
        f.afterPaste(() => f.setScreen(draw(frames.shift() ?? final)));
        await f.host.deliver(id, input, true);
        await f.poll();
        if (!send) {
          await expectMissingTail(f, id);
          continue;
        }
        expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', ...Array(5).fill('get-text'), 'send-key']);
        expect(f.calls.at(-1)?.at(-1)).toBe('enter');
        expect((await f.host.inputs([id])).withdrawn).toEqual([]);
      } finally { await f.host.close(); f.close(); }
    }
  }
});

linux('a missing or empty prompt or a dialog after typing blocks Enter', async () => {
  for (const [provider, view] of [
    ['agy', 'case output'], ['agy', screen()], ['agy', screen('Permission required')],
    ['mcode', mcodeEmpty], ['mcode', `${mcodeHi}\n${mcodeAsk}`], ['mcode', `${mcodeHi}\n${mcodeApproval}`],
  ] as const) {
    const f = fixture(true, 'unix:/fake/kitty.sock', provider);
    try {
      const id = randomUUID();
      if (provider === 'mcode') f.setScreen(mcodeEmpty);
      f.afterPaste(() => f.setScreen(view));
      await f.host.deliver(id, 'hi', true);
      await f.poll();
      expect(f.pasted).toEqual(['hi']);
      expect(f.calls.some(args => args[3] === 'send-key')).toBe(false);
      expect((await f.host.inputs([id])).withdrawn).toEqual([{ id, clientId: id, reason: 'paste-unverified' }]);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('mcode never types a message while the Ask panel or the approval dialog is on screen, with or without the prompt box', async () => {
  const [head, ...prompt] = mcodeEmpty.split('\n');
  for (const panel of [mcodeAsk, mcodeApproval]) {
    for (const view of [[head, panel, ...prompt].join('\n'), [head, panel].join('\n')]) {
      expect(promptZone(view, 'mcode')).toBeNull();
      const f = fixture(true, 'unix:/fake/kitty.sock', 'mcode');
      try {
        f.update({ state: 'done', event: 'Stop' });
        const id = randomUUID();
        f.setScreen(view);
        await f.host.deliver(id, 'hi', true);
        await f.poll();
        expect(f.calls.filter(args => args[3] !== 'get-text')).toEqual([]);
        expect(f.pasted).toEqual([]);
        // The panel leaves: the same message is typed into the empty prompt.
        f.setScreen(mcodeEmpty);
        f.afterPaste(() => f.setScreen(mcodeHi));
        await f.poll();
        expect(f.pasted).toEqual(['hi']);
      } finally { await f.host.close(); f.close(); }
    }
  }
  // agy keeps its own rules for the same screens.
  expect(promptZone([head, mcodeAsk, ...prompt].join('\n'))).toEqual(['Ask Mcode to do anything']);
});

linux('mcode refuses a text over the agy limit with its own name', async () => {
  const f = fixture(true, 'unix:/fake/kitty.sock', 'mcode');
  try {
    await expect(f.host.deliver(randomUUID(), 'x'.repeat(6001), true))
      .rejects.toThrow('mcode accepts at most 6000 characters and 60 lines after control characters are removed.');
  } finally { await f.host.close(); f.close(); }
});

linux('a session without kitty typing uses the Stop mailbox without reading the screen', async () => {
  for (const f of [fixture(false), fixture(true, 'unix:@kitty-1234'), fixture(true, 'tcp:127.0.0.1:1234')]) {
    try {
      await f.host.deliver(randomUUID(), body, true);
      await f.poll();
      expect(f.calls).toEqual([]);
      expect(await f.runStop()).toBe(body);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('gate keeps the message waiting for a draft, a dialog, a working empty screen, a fresh Stop, and a background Stop, then types once idle', async () => {
  const f = fixture();
  try {
    const id = randomUUID();
    await f.host.deliver(id, body, true);
    f.setScreen(screen('draft'));
    await f.poll();
    expect(promptZone(screen('draft'))).toEqual(['draft']);
    // A kitty session never publishes to the mailbox: the text waits in memory until the prompt is empty.
    expect(existsSync(`${f.base}.msg`)).toBe(false);
    expect(f.calls.map(row => row[3])).toEqual(['get-text']);
    // A permission dialog is not a prompt: each poll reads it once and types nothing.
    f.setScreen(screen('', 'Permission required: Allow once'));
    await f.poll();
    expect(f.calls.map(row => row[3])).toEqual(['get-text', 'get-text']);
    await f.poll();
    expect(f.calls.map(row => row[3])).toEqual(['get-text', 'get-text', 'get-text']);
    // A working session, a fresh Stop, and a background Stop keep it waiting too.
    f.setScreen(screen());
    f.update({ event: 'PreInvocation', state: 'working' });
    await f.poll();
    f.update({ event: 'Stop', state: 'done', stateAtMs: f.now() });
    await f.poll();
    f.update({ background: true });
    f.advance(1001);
    await f.poll();
    expect(f.calls.map(row => row[3])).toEqual(['get-text', 'get-text', 'get-text']);
    expect(existsSync(`${f.base}.msg`)).toBe(false);
    expect((await f.host.inputs([id])).withdrawn).toEqual([]);
    // Once idle and clear, the waiting message is typed directly, never through the mailbox.
    f.update({ background: undefined });
    f.advance(2000);
    await f.poll();
    expect(f.calls.filter(args => args[3] === 'send-key')).toHaveLength(1);
    expect(f.pasted).toEqual([body]);
    expect(await f.runStop()).toBeNull();
    f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.advance(150) });
    await f.poll();
    expect((await f.host.inputs([id])).consumed).toEqual([{ id, clientId: id }]);
  } finally { await f.host.close(); f.close(); }
});

linux('types keys on stdin with four spaces for a tab, checks the screen, and proves Return from a later PreInvocation', async () => {
  const f = fixture();
  try {
    const id = randomUUID();
    await f.host.deliver(id, body.replace('    ', '\t'), true);
    await f.poll();
    expect(promptZone(screen())).toEqual(['']);
    expect(f.calls.map(row => row[3])).toEqual(['get-text', 'get-text', 'send-text', 'get-text', 'get-text', 'send-key']);
    for (const args of f.calls) {
      expect(args.slice(0, 3)).toEqual(['@', '--to', 'unix:/fake/kitty.sock']);
      expect(args.slice(4, 6)).toEqual(['--match', 'id:2']);
    }
    // The text travels on stdin (`--stdin`), never as an argv item that kitty would escape-parse.
    expect(f.calls[2]?.slice(6)).toEqual(['--bracketed-paste=disable', '--stdin']);
    expect(f.pasted).toEqual([body]);
    expect(f.calls[5]?.slice(6)).toEqual(['enter']);
    expect(existsSync(`${f.base}.msg`)).toBe(false);
    f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.advance(150) });
    await f.poll();
    expect((await f.host.inputs([id])).consumed).toEqual([{ id, clientId: id }]);
    expect((await f.host.inputs([])).consumed).toEqual([]);
  } finally { await f.host.close(); f.close(); }
});

linux('waits for two matching full layouts when typing takes three reads to render', async () => {
  const f = fixture();
  try {
    let reads = 0;
    f.afterPaste(() => { if (++reads < 3) f.setScreen(screen(body.split('\n')[0])); });
    await f.host.deliver(randomUUID(), body, true);
    await f.poll();
    expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', ...Array(4).fill('get-text'), 'send-key']);
  } finally { await f.host.close(); f.close(); }
});

linux('checks typed text suffix and clipboard media above the prompt', async () => {
  for (const [label, view, reads] of [
    ['visible suffix', screen('↑ 38 more lines\nnext line\nlast line'), 4],
    ['wrong suffix', screen('↑ 38 more lines\nnext line\nwrong line'), 0],
    ['no suffix', screen('↑ 38 more lines'), 0],
    ['clipboard media above the prompt', screen('next line\nlast line').replace('case output', 'case output\n▸ 📎 1 media attached (clipboard, image/png)'), 5],
  ] as const) {
    const f = fixture();
    try {
      const id = randomUUID();
      const text = label === 'clipboard media above the prompt' ? 'next line\nlast line' : `${'hidden line\n'.repeat(38)}next line\nlast line`;
      f.afterPaste(() => f.setScreen(view));
      await f.host.deliver(id, text, true);
      await f.poll();
      if (!reads) {
        await expectMissingTail(f, id);
        continue;
      }
      expect(f.calls.filter(args => args[3] === 'get-text')).toHaveLength(reads);
      expect(f.calls.at(-1)?.at(-1)).toBe('enter');
      expect((await f.host.inputs([id])).withdrawn).toEqual([]);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('after the file list closes, a changed fold needs three equal reads', async () => {
  const f = fixture();
  try {
    const id = randomUUID();
    f.afterPaste(() => f.setScreen(f.pasted.length === 1 ? screen('[fold] tial mention @bill', 'enter Select') : screen('[new fold] tial mention @bill')));
    await f.host.deliver(id, 'partial mention @bill', true);
    await f.poll();
    expect(f.pasted).toEqual(['partial mention @bill', ' ']);
    expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', ...Array(3).fill('get-text'),
      'send-text', ...Array(3).fill('get-text'), 'send-key']);
    expect((await f.host.inputs([id])).withdrawn).toEqual([]);
  } finally { await f.host.close(); f.close(); }
});

linux('types one space to close the file list or withdraws paste-unverified if it stays open', async () => {
  for (const staysOpen of [false, true]) {
    const f = fixture();
    try {
      const id = randomUUID(), text = 'mention @bill';
      f.afterPaste(() => {
        if (staysOpen || f.pasted.length === 1) f.setScreen(screen(f.pasted.join(''), '↑/↓ Navigate · enter Select · tab Complete'));
      });
      await f.host.deliver(id, text, true);
      await f.poll();
      expect(f.pasted).toEqual([text, ' ']);
      expect(f.calls[5]?.slice(3)).toEqual(['send-text', '--match', 'id:2', '--bracketed-paste=disable', '--stdin']);
      expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', 'get-text', 'get-text', 'send-text', 'get-text',
        ...(staysOpen ? [] : ['send-key'])]);
      expect((await f.host.inputs([id])).withdrawn).toEqual(staysOpen ? [{ id, clientId: id, reason: 'paste-unverified' }] : []);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('a kitty idle notice goes to the Stop mailbox and does not block the next message', async () => {
  const f = fixture();
  try {
    const notice = randomUUID(), message = randomUUID();
    await f.host.deliver(notice, 'Idle notice');
    await f.poll();
    expect(existsSync(`${f.base}.msg`)).toBe(true);
    expect(f.calls).toEqual([]);

    await f.host.deliver(message, body, true);
    await f.poll();
    expect(f.pasted).toEqual([body]);
    expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', 'get-text', 'get-text', 'send-key']);
    f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.advance(150) });
    await f.poll();
    expect((await f.host.inputs([notice, message])).consumed).toEqual([{ id: message, clientId: message }]);
    expect(await f.runStop()).toBe('Idle notice');
    expect(f.pasted).toEqual([body]);
  } finally { await f.host.close(); f.close(); }
});

linux('kitty delivery expires an idle notice and a typed message with their own reasons', async () => {
  const f = fixture();
  try {
    const notice = randomUUID(), message = randomUUID();
    f.setScreen(screen('A draft'));
    await f.host.deliver(notice, 'Idle notice');
    await f.host.deliver(message, body, true);
    await f.poll();
    expect(existsSync(`${f.base}.msg`)).toBe(true);
    expect(f.pasted).toEqual([]);
    f.advance(60 * 60_000);
    await f.poll();
    expect((await f.host.inputs([notice, message])).withdrawn).toEqual([
      { id: message, clientId: message, reason: 'agy-not-at-stop' },
      { id: notice, clientId: notice, reason: 'expired-in-mailbox' },
    ]);
    expect(await f.runStop()).toBeNull();
  } finally { await f.host.close(); f.close(); }
});

linux('enforces the 60-line and 6000-character kitty typing limits', async () => {
  for (const [lines, chars, paste] of [[60, 6000, true], [61, 5000, false], [60, 6001, false]] as const) {
    const f = fixture();
    try {
      // The text holds exactly `lines` lines and, when it is over the limit, at least `chars` characters.
      const base = [body.split('\n')[0], ...Array<string>(Math.max(0, lines - 2)).fill('x'.repeat(64)), ''].join('\n');
      const text = chars > base.length ? base + 'y'.repeat(chars - base.length) : base;
      f.afterPaste(() => f.setScreen(screen(text)));
      const id = randomUUID();
      if (!paste) {
        await expect(f.host.deliver(id, text, true)).rejects.toBeInstanceOf(DeliveryRefused);
        await f.poll();
        expect(f.calls).toEqual([]);
        continue;
      }
      await f.host.deliver(id, text, true);
      await f.poll();
      expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', 'get-text', 'get-text', 'send-key']);
      expect(f.pasted).toEqual([text]);
      expect(await f.runStop()).toBeNull();
    } finally { await f.host.close(); f.close(); }
  }
});

linux('verifies single and chunked folded kitty pastes (including agy 1.5.23 wrap and Unicode) and rejects incomplete folds without the tail', async () => {
  const chunkPrefix = '[Pasted text #1 2048 chars][Pasted text #2 2048 chars]';
  const liveTail = 'up words. Case P3 made-up words. '.padEnd(99, 'C') + ' TAIL-P3 OK';
  const livePaste = body.split('\n')[0]!.padEnd(4096, 'X') + liveTail;
  const longTail = 'The rest of the paste. '.padEnd(1894, 'X') + 'TAIL-P3 OK';
  const lineTail = Array.from({ length: 20 }, (_, i) => `${i}`.padEnd(99, 'T') + (i === 19 ? 'Z' : '')).join('\n');
  const linePaste = `${Array(40).fill('X'.repeat(99)).join('\n')}\n${lineTail}`;
  const unicodeChunk = 'é'.repeat(1022) + '😀'; // 2048 UTF-8 bytes, 1024 UTF-16 units, 1023 runes.
  const linesText = (lines: number) => [body.split('\n')[0], ...Array<string>(lines - 2).fill('y'.repeat(64)), ''].join('\n');
  const cases: readonly (readonly [string, string, boolean | null])[] = [
    [linesText(13), '[Pasted text #1 +12 lines]', true],
    [linesText(12), '[Pasted text #1 +11 lines]', true],
    ['y'.repeat(70), '[Pasted text #1 70 chars]', true],
    ['y'.repeat(70), '[Pasted text #1 69 chars]', true],
    [livePaste, `${chunkPrefix}${liveTail.replace(' TAIL-P3', '\nTAIL-P3')}`, true],
    ['X'.repeat(4096) + longTail, `${chunkPrefix}${longTail}`, true],
    [linePaste, `[Pasted text #1 +20 lines][Pasted text #2 +20 lines]${lineTail}`, true],
    [linePaste, `[Pasted text #1 +20 lines][Pasted text #2 +20 lines]${lineTail.slice(0, -1)}`, null],
    ...[2048, 1024, 1023].map(count => [unicodeChunk + ' é😀 tail', `[Pasted text #1 ${count} chars] é😀 tail`, true] as const),
    [livePaste, `${chunkPrefix}${liveTail.slice(0, -10)}`, null],
    [livePaste, chunkPrefix, null],
    [livePaste, `[Pasted text #1 2048 chars]${liveTail}`, false],
  ];
  for (const [text, view, matched] of cases) {
    const f = fixture();
    try {
      const id = randomUUID();
      f.afterPaste(() => f.setScreen(screen(view)));
      await f.host.deliver(id, text, true);
      await f.poll();
      expect(f.pasted).toEqual([text]);
      if (matched === null) {
        await expectMissingTail(f, id);
        continue;
      }
      expect(f.calls.filter(args => args[3] === 'get-text')).toHaveLength(matched ? 4 : 5);
      expect(f.calls.at(-1)?.at(-1)).toBe('enter');
      f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.advance(150) });
      await f.poll();
      expect((await f.host.inputs([id])).consumed).toEqual([{ id, clientId: id }]);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('unverified text waits at most 30 seconds and stays unsent', async () => {
  const f = fixture();
  try {
    const id = randomUUID();
    f.afterPaste(() => f.setScreen(screen(`drawing ${f.now()}`)));
    await f.host.deliver(id, body, true);
    const start = f.now();
    await f.poll();
    expect(f.now() - start).toBe(30_300);
    expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', ...Array(200).fill('get-text')]);
    expect((await f.host.inputs([id])).withdrawn).toEqual([{ id, clientId: id, reason: 'paste-unverified' }]);
    expect((await f.host.inputs([])).withdrawn).toEqual([]);
    // No second attempt into a box that still holds the text.
    f.advance(2000);
    await f.poll();
    expect(f.calls.map(args => args[3])).toEqual(['get-text', 'get-text', 'send-text', ...Array(200).fill('get-text')]);
    expect(existsSync(`${f.base}.msg`)).toBe(false);
  } finally { await f.host.close(); f.close(); }
});

linux('verifies wrapped kitty typing and rejects partial drafts without the tail', async () => {
  const wrappedStart = '[ASB Bridge peer message from Fixture, sessionId';
  const wrappedId = '11111111-2222-4333-8444-555555555555';
  const wrappedFrame = `${wrappedStart} ${wrappedId}. Reply with asb-bridge send_message.]`;
  for (const [lines, verified, messageBody = 'Next line'] of [
    [[wrappedStart, `${wrappedId}. Reply with asb-bridge`, 'send_message.]', 'Next line'], true],
    [[`${wrappedStart} ${wrappedId.slice(0, 17)}`, `${wrappedId.slice(17)}. Reply with asb-bridge`, 'send_message.]', 'Next line'], true],
    [[wrappedStart, `${wrappedId}. Reply with asb-bridge`, 'send_message.]', '> quoted'], true, '> quoted'],
    [[wrappedStart, `${wrappedId}. Reply with asb-bridge`, 'send_message.]', 'Next line│'], true, 'Next line│'],
    [[wrappedStart, `${wrappedId}. Reply with asb-bridge`, 'list_sessions.]', 'Next line'], false],
    [[wrappedStart, `${wrappedId}. Reply with asb-bridge`, 'send_message.]'], false],
    [[wrappedStart, `${wrappedId}. Reply with asb-bridge`], false],
    [[''], false],
  ] as const) {
    const f = fixture();
    try {
      const border = '─'.repeat(71);
      const zone = lines.map((line, i) => `│${(i ? `  ${line}` : `> ${line}`).padEnd(71)}│`).join('\n');
      f.afterPaste(() => f.setScreen(`case output\n╭${border}╮\n${zone}\n╰${border}╯\n`));
      const id = randomUUID();
      await f.host.deliver(id, `${wrappedFrame}\n${messageBody}`, true);
      await f.poll();
      const empty = !lines[0];
      expect(f.calls.filter(args => args[3] === 'get-text')).toHaveLength(verified ? 4 : 202);
      if (verified) {
        expect(f.calls.at(-1)?.slice(6)).toEqual(['enter']);
        f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.advance(150) });
        await f.poll();
        expect((await f.host.inputs([id])).consumed).toEqual([{ id, clientId: id }]);
      } else if (!empty) {
        await expectMissingTail(f, id);
      } else {
        expect((await f.host.inputs([id])).withdrawn).toEqual([{ id, clientId: id, reason: 'paste-unverified' }]);
      }
    } finally { await f.host.close(); f.close(); }
  }
});

linux('never retries or clears kitty typing when text, event, target, or Return proof fails', async () => {
  for (const changed of ['text', 'event', 'target', 'no proof'] as const) {
    const f = fixture();
    try {
      f.afterPaste(() => {
        if (changed === 'text') f.setScreen(screen());
        if (changed === 'event') f.update({ event: 'PreInvocation', stateAtMs: f.advance(10) });
        if (changed === 'target') f.invalidateTarget();
      });
      const id = randomUUID();
      await f.host.deliver(id, body, true);
      await f.poll();
      expect(f.calls.some(args => args[3] === 'send-key')).toBe(changed === 'no proof');
      if (changed === 'text') expect(f.calls.filter(args => args[3] !== 'get-text').map(args => args[3])).toEqual(['send-text']);
      f.advance(5001);
      await f.poll();
      if (changed === 'no proof') {
        expect((await f.host.inputs([id])).lost).toEqual([{ id, clientId: id }]);
        expect((await f.host.inputs([])).lost).toEqual([]);
      } else {
        expect((await f.host.inputs([id])).withdrawn).toEqual([{ id, clientId: id, reason: 'paste-unverified' }]);
      }
      expect(existsSync(`${f.base}.msg`)).toBe(false);
    } finally { await f.host.close(); f.close(); }
  }
});

linux('a taken file without PreInvocation becomes lost; taking wins over the 60-minute expiry', async () => {
  const f = fixture(false);
  try {
    const id = randomUUID(), next = randomUUID();
    await f.host.deliver(id, body, true);
    await f.host.deliver(next, body, true);
    await f.poll();
    expect(await f.runStop()).toBe(body);
    expect(f.calls).toEqual([]);
    f.advance(60 * 60_000 + 1);
    await f.poll();
    expect(await f.host.inputs([id, next])).toEqual({ latest: null, consumed: [],
      lost: [{ id, clientId: id }], withdrawn: [{ id: next, clientId: next, reason: 'expired-in-mailbox' }] });
    expect((await f.host.inputs([])).lost).toEqual([]);
  } finally { await f.host.close(); f.close(); }
});

linux('a file missing without a taken marker becomes lost only after ten seconds', async () => {
  const f = fixture(false);
  try {
    const id = randomUUID();
    await f.host.deliver(id, body);
    await f.poll();
    rmSync(`${f.base}.msg`);
    await f.poll();
    f.advance(9999);
    await f.poll();
    expect((await f.host.inputs([id])).lost).toEqual([]);
    f.advance(1);
    await f.poll();
    expect((await f.host.inputs([id])).lost).toEqual([{ id, clientId: id }]);
  } finally { await f.host.close(); f.close(); }
});

linux('sends a delivered receipt only for proven input released from hold, and a drop receipt for withdrawal', async () => {
  const f = fixture(false);
  const sender = await fixtureSender(f);
  let record = f.update({});
  const binding = bindAgy({ identity, home: f.root, env: f.env, kittyDelivery: false, read: async () => [record],
    startOf: async () => '333', now: f.now });
  try {
    await binding.tick();
    const bridge = binding.current(meta(f.id));
    const transmit = (text: string, expected?: string) => sender.transmit(bridge, text, expected);
    const proven = await transmit('first');
    const unclear = await transmit('second');
    const refused = await transmit('third');
    expect(bridge.status().unreadCount).toBe(3);
    await binding.tick();
    expect(await f.runStop()).toContain('first');
    record = f.update({ event: 'PreInvocation', state: 'working', stateAtMs: Math.ceil(statSync(`${f.base}.taken`).mtimeMs + 1) });
    await binding.tick();
    await binding.tick();
    record = f.update({ event: 'Stop', state: 'done' });
    expect(await f.runStop()).toBeNull();
    expect(await f.runStop()).toContain('second');
    f.advance(6000);
    await binding.tick();
    await binding.tick();
    f.advance(60 * 60_000);
    await binding.tick();
    await binding.tick();
    expect(bridge.status().unreadCount).toBe(0);
    const status = new Map(bridge.status().messages.map(row => [row.id, row.status]));
    expect([status.get(proven), status.get(unclear), status.get(refused)]).toEqual(['accepted', 'unknown', 'dropped']);
    const { receipts } = sender;
    expect(receipts()).toHaveLength(1);
    expect(receipts()[0]).toMatchObject({ action: 'peer_message_status', orig_msg_id: refused, status: 'dropped', drop_reason: 'expired-in-mailbox' });

    await bridge.setPolicy('hold');
    const held = await transmit('fourth', 'held');
    await bridge.setPolicy('accept');
    expect(bridge.status().messages.find(row => row.id === held)?.status).toBe('accepted');
    expect(receipts().map(r => [r.orig_msg_id, r.status])).toEqual([[refused, 'dropped'], [held, 'held']]);
    await binding.tick();
    expect(await f.runStop()).toContain('fourth');
    record = f.update({ event: 'PreInvocation', state: 'working', stateAtMs: Math.ceil(statSync(`${f.base}.taken`).mtimeMs + 1) });
    await binding.tick();
    await binding.tick();
    expect(bridge.status().unreadCount).toBe(0);
    expect(receipts().map(r => [r.orig_msg_id, r.status])).toEqual([[refused, 'dropped'], [held, 'held'], [held, 'delivered']]);
  } finally { await binding.close(); await sender.close(); f.close(); }
});

linux('the stdio MCP entry exposes the four tools and closes on EOF without a receiver', async () => {
  const f = fixture(false);
  const child = Bun.spawn([process.execPath, join(import.meta.dir, '../src/agy.ts')], {
    cwd: f.root, env: f.env, stdin: 'pipe', stdout: 'pipe', stderr: 'ignore',
  });
  const reader = child.stdout.pipeThrough(new TextDecoderStream()).getReader();
  let buffered = '';
  const rpc = async (id: number, method: string, params?: object) => {
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    child.stdin.flush();
    while (!buffered.includes('\n')) {
      const chunk = await reader.read();
      if (chunk.done) throw new Error('agy MCP closed before replying');
      buffered += chunk.value;
    }
    const newline = buffered.indexOf('\n');
    const reply = JSON.parse(buffered.slice(0, newline));
    buffered = buffered.slice(newline + 1);
    expect(reply.id).toBe(id);
    return reply.result;
  };
  try {
    expect((await rpc(1, 'initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '1' } })).serverInfo.name).toBe('asb-bridge');
    const list = await rpc(2, 'tools/list');
    expect(list.tools.map((tool: { name: string }) => tool.name).sort()).toEqual(['inbox', 'list_sessions', 'send_message', 'status']);
    const reply = await rpc(3, 'tools/call', { name: 'status', arguments: {}, _meta: meta(f.id) });
    expect(reply.isError).toBe(true);
    expect(reply.content[0].text).toMatch(/Waiting for the agy|could not find the agy/);
    await child.stdin.end();
    expect(await Promise.race([child.exited, Bun.sleep(1000).then(() => 'still running')])).toBe(0);
  } finally {
    if (child.exitCode === null) child.kill();
    await child.exited;
    f.close();
  }
});

test('typing that scrolls a full screen up keeps the last lines above the prompt; a new turn changes them', () => {
  const before = ['old line 1', 'old line 2', 'answer A', 'answer B', 'answer C', 'answer D', 'answer E', 'answer F'].join('\n');
  // The prompt box grew by one line: the top line left the screen, the lines next to the prompt stay.
  expect(sameAboveTail(before, before.split('\n').slice(1).join('\n'))).toBe(true);
  expect(sameAboveTail(before, before.split('\n').slice(2).join('\n'))).toBe(true);
  // A new turn adds text right above the prompt.
  expect(sameAboveTail(before, `${before}\n> a new user turn`)).toBe(false);
  expect(sameAboveTail(before, `${before.split('\n').slice(1).join('\n')}\n⣾ Generating...`)).toBe(false);
  expect(sameAboveTail('', '')).toBe(true);
  expect(sameAboveTail('one', '')).toBe(false);
});

for (const provider of ['agy', 'mcode'] as const) linux(`${provider} restores waiting messages during a two-hour turn in order and receipts only proven input`, async () => {
  const f = fixture(true, 'unix:/fake/kitty.sock', provider);
  const sender = await fixtureSender(f);
  const state = join(f.root, 'state');
  let host = f.host;
  let bridge = new Bridge(f.id, f.env.CLAUDE_CONFIG_DIR, state, '', host);
  const restart = async () => {
    await bridge.close(); // No graceful host cleanup: only committed checkpoints survive.
    host = f.makeHost();
    bridge = new Bridge(f.id, f.env.CLAUDE_CONFIG_DIR, state, '', host);
    await bridge.start(f.root, f.root);
  };
  const tick = async (record: AgyRecord) => {
    await host.poll(record);
    await bridge.updateRuntime(agyRuntime(record));
  };
  try {
    await bridge.start(f.root, f.root);
    await bridge.setPolicy('hold');
    const expired = await sender.transmit(bridge, 'expired', 'held');
    const second = await sender.transmit(bridge, 'second', 'held');
    const first = await sender.transmit(bridge, 'first', 'held');
    await bridge.setPolicy('accept');
    const working = f.update({ event: 'PreInvocation', state: 'working' });
    f.advance(50 * 60_000);
    await tick(working);
    const db = new Database(join(state, `${f.id}.sqlite`));
    try {
      db.run('UPDATE messages SET expires_at=1 WHERE id=?', [expired]);
      db.run('UPDATE messages SET created_at=created_at-60 WHERE id=?', [first]);
    } finally { db.close(); }
    f.advance(20 * 60_000);
    await restart();
    expect(bridge.status().unreadCount).toBe(2);
    await tick(working);
    f.advance(50 * 60_000);
    expect(bridge.status().messages.find(row => row.id === expired)?.status).toBe('dropped');
    const delivered = () => sender.receipts().filter(row => row.status === 'delivered').map(row => row.orig_msg_id);
    expect(delivered()).toEqual([]);
    const idle = async () => {
      f.setScreen(provider === 'agy' ? screen() : mcodeEmpty);
      if (provider === 'mcode') f.afterPaste(() => f.setScreen(mcodePaste(f.pasted.at(-1)!.replaceAll('\n', ' '))));
      await tick(f.update({ event: 'Stop', state: 'idle', stateAtMs: f.now() - 2000 }));
    };
    await idle();
    expect(f.pasted[0]).toContain('first');
    expect(delivered()).toEqual([]);
    await tick(f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.advance(100) }));
    expect(delivered()).toEqual([first]);
    f.pasted.length = 0;
    f.advance(3000);
    await idle();
    expect(f.pasted[0]).toContain('second');
    await restart();
    await idle();
    expect(bridge.status().messages.find(row => row.id === second)?.status).toBe('unknown');
    expect(bridge.status().unreadCount).toBe(0);
    expect(f.calls.filter(args => args[3] === 'send-key')).toHaveLength(2);
    expect(delivered()).toEqual([first]);
  } finally { await host.close(); await bridge.close(); await sender.close(); f.close(); }
});

linux('Enter without turn proof logs only the text shape', async () => {
  const f = fixture();
  try {
    await f.host.deliver(randomUUID(), body, true);
    await f.poll();
    f.advance(5000);
    await f.poll();
    expect(readFileSync(join(f.root, 'kitty-verify.log'), 'utf8')).toBe(`${new Date(f.now()).toISOString()} agy enter-no-turn ${body.length} 2\n`);
  } finally { await f.host.close(); f.close(); }
});

for (const scenario of ['Enter', 'taken mailbox', 'no proof']) linux(`mcode keeper close waits for turn proof: ${scenario}`, async () => {
  const mailbox = scenario === 'taken mailbox', proven = scenario !== 'no proof';
  const f = fixture(!mailbox, 'unix:/fake/kitty.sock', 'mcode');
  const sender = await fixtureSender(f);
  const state = join(f.root, 'state');
  let host = f.host;
  let bridge = new Bridge(f.id, f.env.CLAUDE_CONFIG_DIR, state, '', host);
  try {
    await bridge.start(f.root, f.root);
    await bridge.setPolicy('hold');
    const id = await sender.transmit(bridge, 'keeper input', 'held');
    await bridge.setPolicy('accept');
    f.setScreen(mcodeEmpty);
    f.afterPaste(() => f.setScreen(mcodePaste(f.pasted.at(-1)!.replaceAll('\n', ' '))));
    await f.poll();
    if (mailbox) expect(await f.runStop()).toContain('keeper input');
    const start = f.now();
    // Once at 300 ms or later: another wait can move the fake clock past start + 300 on a slow runner.
    let fired = false;
    f.onProofWait(() => {
      if (proven && !fired && f.now() >= start + 300) {
        fired = true;
        f.update({ event: 'PreInvocation', state: 'working', stateAtMs: f.now() });
      }
    });
    await host.close();
    await bridge.updateRuntime(agyRuntime(undefined));
    const waited = f.now() - start;
    if (proven) expect(waited >= 300 && waited < 2000).toBe(true);
    else expect(waited).toBe(2000);
    expect(bridge.status().messages.find(row => row.id === id)?.status).toBe(proven ? 'accepted' : 'unknown');
    expect(bridge.status().unreadCount).toBe(0);
    await bridge.close();
    host = f.makeHost();
    bridge = new Bridge(f.id, f.env.CLAUDE_CONFIG_DIR, state, '', host);
    await bridge.start(f.root, f.root);
    f.setScreen(mcodeEmpty);
    await host.poll(f.update({ event: 'Stop', state: 'idle', stateAtMs: f.now() - 2000 }));
    expect(f.calls.filter(args => args.at(-1) === 'enter')).toHaveLength(mailbox ? 0 : 1);
    expect(existsSync(`${f.base}.msg`)).toBe(false);
    expect(sender.receipts().filter(row => row.orig_msg_id === id).map(row => row.status)).toEqual(proven ? ['held', 'delivered'] : ['held']);
  } finally { await host.close(); await bridge.close(); await sender.close(); f.close(); }
});
