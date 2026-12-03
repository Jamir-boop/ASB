import { test, expect } from 'bun:test';
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, existsSync, chmodSync, readdirSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { randomUUID } from 'node:crypto';
import net from 'node:net';
import { once } from 'node:events';
import { Database } from 'bun:sqlite';
import { z } from 'zod';
import { peers, register, uniqueName, bridgeNameBase, namedSession, inbox, peerAddress, processStart } from '../src/claude';
import { createOpenCodeHost, modeFromRules, opencodeBridgeId, uuidV5 } from '../src/opencode-host';
import { listSessions, sendMessage, agentLabel } from '../src/tools';
import { Bridge } from '../src/bridge';
import { fakeEngine } from './engine-fixture';
import { opencodeApproval, opencodeQuestion, formAnswer, opencodeService, replyForm, permissionReply, ensureCoordinator, bridgeIdOf, registerSession, unregister, deleteSession, handleEvent, expireIdle, recentInputs, appVersionOk, CAP, START_LIMIT, START_WINDOW_MS, IDLE_MS } from '../src/opencode';

const posix = test.skipIf(process.platform === 'win32');
// The ASB engine runs on Linux and Windows only: `engineRuntime` gives null on macOS, so no references come back.
const linux = test.skipIf(process.platform !== 'linux');

function fakeCtx() {
  const syntheticCalls: Array<{ sessionID: string; text: string; delivery: string }> = [];
  const sessions = new Map<string, Record<string, unknown>>();
  const eventQueue: Array<{ id: string; type: string; data: Record<string, unknown> }> = [];
  let wake: (() => void) | undefined;
  const ctx = {
    app: { version: '2.1.2' },
    location: { directory: '/tmp/opencode-project' },
    session: {
      async list() { return [...sessions.values()]; },
      async get(input: { sessionID: string }) { return sessions.get(input.sessionID); },
      async synthetic(input: { sessionID: string; text: string; delivery: string }) {
        syntheticCalls.push(input);
        return { id: `inb_${syntheticCalls.length}` };
      },
      async context() { return [{ id: 'msg_old', type: 'user', text: 'human earlier' }]; },
    },
    agent: {
      async list() {
        return [{ permissions: [{ action: 'shell', pattern: '*', permission: 'allow' }, { action: 'edit', pattern: '*', permission: 'allow' }] }];
      },
    },
    event: {
      // R3: the real API takes options and returns an async iterable of { id, type, data }.
      subscribe(options?: unknown) {
        if (typeof options === 'function') throw new TypeError('event.subscribe takes options');
        const signal = (options as { signal?: AbortSignal } | undefined)?.signal;
        return {
          [Symbol.asyncIterator]() {
            return {
              async next(): Promise<IteratorResult<{ id: string; type: string; data: Record<string, unknown> }>> {
                while (!signal?.aborted && eventQueue.length === 0) {
                  await new Promise<void>(resolve => { wake = resolve; signal?.addEventListener('abort', () => resolve(), { once: true }); });
                }
                if (signal?.aborted || eventQueue.length === 0) return { done: true, value: undefined };
                return { done: false, value: eventQueue.shift()! };
              },
              async return() { return { done: true, value: undefined }; },
            };
          },
        };
      },
    },
    tool: { transform(_fn?: unknown) {} },
  };
  return {
    ctx,
    syntheticCalls,
    sessions,
    setSession(id: string, row: Record<string, unknown>) { sessions.set(id, { id, ...row }); },
    pushEvent(event: { id: string; type: string; data: Record<string, unknown> }) {
      eventQueue.push(event);
      wake?.();
      wake = undefined;
    },
  };
}

async function until(predicate: () => boolean | Promise<boolean>, label: string, ms = 2000) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (await predicate()) return;
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  throw new Error('timeout: ' + label);
}

function settle(ms = 20) { return new Promise(resolve => setTimeout(resolve, ms)); }

function tempHome() {
  const root = mkdtempSync(join(tmpdir(), 'asb-opencode-'));
  const configDir = join(root, 'claude');
  const stateDir = join(root, 'state');
  mkdirSync(join(configDir, 'sessions'), { recursive: true, mode: 0o700 });
  mkdirSync(stateDir, { recursive: true, mode: 0o700 });
  chmodSync(join(configDir, 'sessions'), 0o700);
  chmodSync(stateDir, 0o700);
  return { root, configDir, stateDir };
}

async function resetCoordinator(co: ReturnType<typeof ensureCoordinator>) {
  for (const receiver of [...co.receivers.values()]) {
    try { await receiver.bridge.close(); } catch { /* Gone. */ }
    try { receiver.placeholder.kill(); } catch { /* Gone. */ }
  }
  co.registering.clear();
  co.receivers.clear();
  co.instances.clear();
  co.running.clear();
  delete (globalThis as Record<symbol, unknown>)[Symbol.for('asb.bridge.opencode')];
}

posix('bridge UUID is a stable UUID v5 of opencode:<ses_...>', () => {
  const id = 'ses_01abcdefghijklmnop';
  const first = opencodeBridgeId(id);
  expect(first).toBe(opencodeBridgeId(id));
  expect(z.uuid().safeParse(first).success).toBe(true);
  expect(first).not.toBe(opencodeBridgeId('ses_other'));
  expect(uuidV5('opencode:ses_01abcdefghijklmnop')).toBe(first);
  expect(opencodeBridgeId('ses_asbTestOpenCode01')).toBe('18284f68-b2c6-5cca-8fb7-12d5973743f9');
});

posix('name rule is opencode-<title slug>-<suffix> and falls back to the folder', () => {
  expect(bridgeNameBase('opencode', 'Fix Login Fast', '/tmp/proj')).toBe('opencode-fix-login-fast');
  expect(bridgeNameBase('opencode', undefined, '/tmp/my-long-service-folder-name')).toMatch(/^opencode-my-long-serv/);
  const root = mkdtempSync(join(tmpdir(), 'asb-name-'));
  try {
    const id = randomUUID();
    const name = namedSession(root, 'opencode', 'Fix Login', '/tmp/proj', id);
    expect(name).toBe(`opencode-fix-login-${id.slice(-2)}`);
    const folder = join(root, 'sessions');
    mkdirSync(folder, { recursive: true, mode: 0o700 });
    chmodSync(folder, 0o700);
    // No other live peer holds the name, so the shortest suffix wins.
    expect(uniqueName(root, 'opencode-fix-login', id)).toBe(`opencode-fix-login-${id.slice(-2)}`);
  } finally { rmSync(root, { recursive: true }); }
});

posix('agentLabel maps entrypoints', () => {
  expect(agentLabel('codex-asb-bridge')).toBe('codex');
  expect(agentLabel('opencode-asb-bridge')).toBe('opencode');
  expect(agentLabel('other')).toBe('claude');
});

test('modeFromRules is bypass, prompting, or unknown from shell and edit', () => {
  expect(modeFromRules([{ action: 'shell', pattern: '*', permission: 'allow' }, { action: 'edit', pattern: '*', permission: 'allow' }])).toBe('bypass');
  expect(modeFromRules([{ action: 'shell', pattern: '*', permission: 'ask' }, { action: 'edit', pattern: '*', permission: 'allow' }])).toBe('prompting');
  expect(modeFromRules(undefined)).toBe('unknown');
  expect(modeFromRules([])).toBe('unknown');
});

test.each([
  ['default build agent', [
    { action: '*', resource: '*', effect: 'allow' },
    { action: 'read', resource: '*.env', effect: 'ask' },
    { action: 'read', resource: '*.env.*', effect: 'ask' },
    { action: 'read', resource: '*.env.example', effect: 'allow' },
    { action: 'question', resource: '*', effect: 'allow' },
  ], 'bypass'],
  ['explore agent denies edit', [
    { action: '*', resource: '*', effect: 'allow' },
    { action: '*', resource: '*', effect: 'deny' },
    { action: 'shell', resource: '*', effect: 'allow' },
  ], 'unknown'],
  ['plan agent denies edit', [
    { action: '*', resource: '*', effect: 'allow' },
    { action: 'edit', resource: '*', effect: 'deny' },
  ], 'unknown'],
  ['shell asks', [
    { action: '*', resource: '*', effect: 'allow' },
    { action: 'shell', resource: '*', effect: 'ask' },
  ], 'prompting'],
  ['specific resource does not set mode', [
    { action: 'shell', resource: '*.env', effect: 'ask' },
  ], 'unknown'],
  ['last wildcard allow wins', [
    { action: 'shell', resource: '*', effect: 'ask' },
    { action: '*', resource: '*', effect: 'allow' },
  ], 'bypass'],
] as const)('modeFromRules reads OpenCode 2.1.x rules: %s', (_name, rules, expected) => {
  expect(modeFromRules(rules)).toBe(expected);
});

posix('send_message validation texts match the Codex tool bodies', async () => {
  const { root, configDir, stateDir } = tempHome();
  try {
    const bridge = new Bridge(randomUUID(), configDir, stateDir, join(root, 'x.sock'));
    try {
      await expect(sendMessage({ sessionId: 'not-a-uuid' }, () => bridge)).rejects.toThrow(
        'Input validation error: sessionId must be a UUID from list_sessions. Nothing sent.');
      await expect(sendMessage({ reference: 'nope' }, () => bridge)).rejects.toThrow(
        'Input validation error: reference must be a session reference (asb:<m>/<h> or asb:1/...). Nothing sent.');
      await expect(sendMessage({}, () => bridge)).rejects.toThrow('Give exactly one of sessionId or reference.');
    } finally { await bridge.close(); }
  } finally { rmSync(root, { recursive: true }); }
});

posix('list_sessions reports agent opencode and filters by nameContains', async () => {
  const { root, configDir } = tempHome();
  const placeholders: Array<{ kill(): void }> = [];
  const inboxes: Array<{ close(): Promise<void> }> = [];
  try {
    const self = randomUUID();
    const other = randomUUID();
    const folder = join(root, 'socks');
    mkdirSync(folder, { recursive: true, mode: 0o700 });
    chmodSync(folder, 0o700);
    for (const [sessionId, name, entrypoint, file] of [
      [self, 'opencode-alpha-aa', 'opencode-asb-bridge', 'self.sock'],
      [other, 'codex-beta-bb', 'codex-asb-bridge', 'other.sock'],
    ] as const) {
      const child = Bun.spawn(['cat'], { stdin: 'pipe', stdout: 'ignore', stderr: 'ignore' });
      placeholders.push({ kill: () => { try { child.kill(); } catch { /* Gone. */ } } });
      const box = await inbox(folder, () => {}, file);
      inboxes.push(box);
      const procStart = z.string().parse(await processStart(child.pid));
      writeFileSync(join(configDir, 'sessions', `${child.pid}.json`), JSON.stringify({
        pid: child.pid, sessionId, cwd: '/tmp', name, startedAt: entrypoint === 'opencode-asb-bridge' ? 2000 : 1000,
        procStart, peerProtocol: 1, kind: 'interactive', entrypoint,
        messagingSocketPath: box.address.replace(/^uds:/, ''), status: entrypoint === 'opencode-asb-bridge' ? 'idle' : 'busy',
        statusUpdatedAt: 1, peerFeatures: ['notify_idle'],
        ...(entrypoint === 'opencode-asb-bridge' ? { opencodeSessionId: 'ses_alpha' } : {}),
      }));
    }
    const caller = randomUUID();
    const listed = await listSessions(caller, configDir);
    expect(listed.map(row => row.name).sort()).toEqual(['codex-beta-bb', 'opencode-alpha-aa']);
    expect(listed.find(row => row.sessionId === other)?.agent).toBe('codex');
    expect(listed.find(row => row.sessionId === self)?.agent).toBe('opencode');
    const filtered = await listSessions(caller, configDir, 'alpha');
    expect(filtered.map(row => row.name)).toEqual(['opencode-alpha-aa']);
    // The caller never lists itself.
    expect((await listSessions(self, configDir)).map(row => row.name)).toEqual(['codex-beta-bb']);
  } finally {
    for (const box of inboxes) await box.close().catch(() => {});
    for (const child of placeholders) child.kill();
    rmSync(root, { recursive: true });
  }
});

posix('send_message validation errors are byte-equal across the Codex and OpenCode tool paths', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set('/tmp/opencode-project', instance);
    fake.setSession('ses_eq', { location: { directory: '/tmp/proj' }, title: 'Equal' });
    const { default: plugin } = await import('../src/opencode');
    const tools: Array<{ name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }> = [];
    fake.ctx.tool.transform = (callback: (editor: { namespace: () => void; add: (tool: { name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }) => void }) => void) => {
      const editor = {
        namespace() { /* noop */ },
        add(tool: { name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }) { tools.push(tool); return editor; },
      };
      callback(editor);
    };
    await plugin.setup(fake.ctx);
    const send = tools.find(tool => tool.name === 'send_message')!;
    const bridge = new Bridge(randomUUID(), configDir, stateDir, join(root, 'x.sock'));
    try {
      const cases = [
        { sessionId: 'not-a-uuid' },
        { reference: 'nope' },
        {},
      ];
      for (const input of cases) {
        let shared: string | undefined;
        try { await sendMessage(input as Record<string, unknown>, () => bridge); }
        catch (error) { shared = (error as Error).message; }
        let toolPath: string | undefined;
        try { await send.execute(input, { sessionID: 'ses_eq' }); }
        catch (error) { toolPath = (error as Error).message; }
        expect(shared).toBeTruthy();
        expect(toolPath).toBe(shared);
      }
    } finally { await bridge.close(); }
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

linux('list_sessions merges remote entries and references for an OpenCode caller', async () => {
  const { root, configDir } = tempHome();
  const placeholders: Array<{ kill(): void }> = [];
  const inboxes: Array<{ close(): Promise<void> }> = [];
  const runtimeDir = join(root, 'runtime');
  mkdirSync(runtimeDir, { recursive: true, mode: 0o700 });
  const localRefHolder: { localId?: string; localRef?: string; remoteRef?: string; remoteId?: string; machineId?: string; remotePeer?: Record<string, unknown> } = {};
  const { fakeEngine } = await import('./engine-fixture');
  const engine = fakeEngine(runtimeDir, route => {
    if (route === '/api/agent/list-references') {
      return {
        apiVersion: 1, ok: true, pid: process.pid,
        local: [{ sessionId: localRefHolder.localId, reference: localRefHolder.localRef }],
        remote: [{ machineId: localRefHolder.machineId, sessionId: localRefHolder.remoteId, reference: localRefHolder.remoteRef }],
      };
    }
    return { peers: localRefHolder.remotePeer ? [localRefHolder.remotePeer] : [] };
  });
  const previous = process.env.XDG_RUNTIME_DIR;
  process.env.XDG_RUNTIME_DIR = runtimeDir;
  try {
    const self = randomUUID();
    const folder = join(root, 'socks');
    mkdirSync(folder, { recursive: true, mode: 0o700 });
    chmodSync(folder, 0o700);
    const child = Bun.spawn(['cat'], { stdin: 'pipe', stdout: 'ignore', stderr: 'ignore' });
    placeholders.push({ kill: () => { try { child.kill(); } catch { /* Gone. */ } } });
    const box = await inbox(folder, () => {}, 'self.sock');
    inboxes.push(box);
    const procStart = z.string().parse(await processStart(child.pid));
    writeFileSync(join(configDir, 'sessions', `${child.pid}.json`), JSON.stringify({
      pid: child.pid, sessionId: self, cwd: '/tmp', name: 'opencode-local-aa', startedAt: 2000,
      procStart, peerProtocol: 1, kind: 'interactive', entrypoint: 'opencode-asb-bridge',
      messagingSocketPath: box.address.replace(/^uds:/, ''), status: 'idle',
      statusUpdatedAt: 1, peerFeatures: ['notify_idle'], opencodeSessionId: 'ses_local',
    }));
    const remoteId = randomUUID();
    const machineId = 'b'.repeat(16);
    localRefHolder.localId = self;
    localRefHolder.localRef = `asb:1/${'a'.repeat(16)}/codex/${'ab'.repeat(16)}/codex:${self}`;
    localRefHolder.remoteId = remoteId;
    localRefHolder.machineId = machineId;
    localRefHolder.remoteRef = `asb:1/${'c'.repeat(16)}/codex/${'cd'.repeat(16)}/codex:${remoteId}`;
    // Q3: the wire keeps only claude or codex; a remote OpenCode session lists as claude.
    localRefHolder.remotePeer = {
      machineId, machineName: 'beta', online: true, sessionId: remoteId,
      name: 'remote-task', agent: 'claude', status: 'idle', remoteControl: false,
    };
    const caller = randomUUID();
    const listed = await listSessions(caller, configDir);
    const localRow = listed.find(row => row.sessionId === self);
    expect(localRow?.agent).toBe('opencode');
    expect(localRow && 'reference' in localRow ? localRow.reference : undefined).toBe(localRefHolder.localRef);
    const remoteRow = listed.find(row => row.remote);
    expect(remoteRow?.sessionId).toBe(remoteId);
    expect(remoteRow?.agent).toBe('claude');
    expect(remoteRow?.name).toBe('beta-remote-task');
    expect(remoteRow && 'reference' in remoteRow ? remoteRow.reference : undefined).toBe(localRefHolder.remoteRef);
    expect(remoteRow?.machine).toBe('beta');
  } finally {
    if (previous === undefined) delete process.env.XDG_RUNTIME_DIR;
    else process.env.XDG_RUNTIME_DIR = previous;
    engine.close();
    for (const box of inboxes) await box.close().catch(() => {});
    for (const child of placeholders) child.kill();
    rmSync(root, { recursive: true });
  }
});

posix('outgoing frames carry from-mode from V27 agent rules', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const folder = join(root, 'socks');
  mkdirSync(folder, { recursive: true, mode: 0o700 });
  chmodSync(folder, 0o700);
  const frames: Array<Record<string, unknown>> = [];
  const peerPath = join(root, 'peer.sock');
  const peerServer = net.createServer(socket => {
    socket.setEncoding('utf8');
    let buffer = '';
    socket.on('data', chunk => {
      buffer += chunk.toString();
      let end: number;
      while ((end = buffer.indexOf('\n')) !== -1) {
        frames.push(JSON.parse(buffer.slice(0, end)));
        buffer = buffer.slice(end + 1);
      }
    });
  });
  peerServer.listen(peerPath);
  await once(peerServer, 'listening');
  chmodSync(peerPath, 0o600);
  const peerId = randomUUID();
  mkdirSync(join(configDir, 'sessions'), { recursive: true, mode: 0o700 });
  writeFileSync(join(configDir, 'sessions', `${process.ppid}.json`), JSON.stringify({
    pid: process.ppid, sessionId: peerId, messagingSocketPath: peerPath, cwd: root,
    peerProtocol: 1, peerFeatures: ['notify_idle'], startedAt: 1700000000000,
  }));
  const host = createOpenCodeHost({
    openCodeSessionId: 'ses_mode', title: 'Mode',
    session: fake.ctx.session, agent: {
      async list() {
        return [{ permissions: [{ action: 'shell', pattern: '*', permission: 'allow' }, { action: 'edit', pattern: '*', permission: 'allow' }] }];
      },
    },
    isRunning: () => false, recentInputs: () => [{ id: 'msg_1', kind: 'user', text: 'human earlier' }], pid: process.pid,
  });
  const bridge = new Bridge(randomUUID(), configDir, stateDir, join(root, 'x.sock'), host);
  try {
    await bridge.start(folder, '/tmp', bridge.beginSession());
    await bridge.updateRuntime(await host.runtime());
    await bridge.sendMessage(peerId, 'hello');
    const deadline = Date.now() + 2000;
    while (!frames.some(frame => frame.type === 'user') && Date.now() < deadline) await Bun.sleep(5);
    const frame = frames.find(f => f.type === 'user') as { message?: { content?: string } } | undefined;
    expect(frame).toBeTruthy();
    expect(frame!.message!.content).toContain('from-mode="bypass"');
  } finally {
    await bridge.close();
    await new Promise<void>(resolve => peerServer.close(() => resolve()));
    rmSync(root, { recursive: true });
  }
});

posix('inbound delivery is synthetic steer; started when idle and steered when running', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const openCodeId = 'ses_inbound_1';
    fake.setSession(openCodeId, { location: { directory: '/tmp/proj' }, title: 'Inbound' });
    co.instances.set('/tmp/opencode-project', { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] });
    const instance = [...co.instances.values()][0]!;
    const receiver = await registerSession(co, instance, { id: openCodeId, location: { directory: '/tmp/proj' }, title: 'Inbound' });
    expect(receiver && 'bridge' in receiver).toBe(true);
    const row = receiver as { bridge: Bridge; host: ReturnType<typeof createOpenCodeHost> };
    expect(row.bridge.threadId).toBe(bridgeIdOf(openCodeId));

    const { peerHeader } = await import('../src/delivery');
    const sender = randomUUID();
    const text = `${peerHeader(sender, 'codex-peer', undefined, row.host.replyHint)}\nhello opencode`;
    expect(text).toContain('Reply with tools.asb_bridge.send_message.');
    expect(text).toContain(`sessionId ${sender}`);
    const result = await row.host.deliver(randomUUID(), text);
    expect(result.status).toBe('started');
    expect(fake.syntheticCalls[0]?.delivery).toBe('steer');
    expect(fake.syntheticCalls[0]?.text).toContain('Reply with tools.asb_bridge.send_message.');
    expect(fake.syntheticCalls[0]?.text).toContain('hello opencode');

    co.running.add(openCodeId);
    expect((await row.host.deliver(randomUUID(), 'second')).status).toBe('steered');

    row.host.noteDelivered('inb_1');
    expect((await row.host.peekLatest())?.kind).toBe('synthetic');
    row.host.noteHuman('user typed this', 'msg_human');
    expect((await row.host.peekLatest())?.kind).toBe('user');
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('a sender with any mode is delivered at once (no hold)', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  try {
    const host = createOpenCodeHost({
      openCodeSessionId: 'ses_mode', title: 'Mode',
      session: fake.ctx.session, agent: fake.ctx.agent,
      isRunning: () => false, recentInputs: () => [], pid: process.pid,
    });
    const bridge = new Bridge(randomUUID(), configDir, stateDir, join(root, 'x.sock'), host);
    try {
      const socks = join(root, 'socks');
      mkdirSync(socks, { recursive: true, mode: 0o700 });
      chmodSync(socks, 0o700);
      const generation = bridge.beginSession();
      await bridge.start(socks, '/tmp', generation);
      expect(bridge.policy()).toBe('default');
      expect(bridge.held()).toEqual([]);
      // A bypass or prompting sender: the message is delivered at once.
      for (const text of ['from a bypass sender', 'from a prompting sender', 'from a null-mode sender']) {
        const result = await host.deliver(randomUUID(), text);
        expect(result.status).toBe('started');
        expect(fake.syntheticCalls.at(-1)?.text).toContain(text);
      }
    } finally { await bridge.close(); }
  } finally { rmSync(root, { recursive: true }); }
});

posix('register triggers, rename, archive, delete, and child sessions never register', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    fake.setSession('ses_exec', { location: { directory: '/tmp/proj' }, title: 'Exec', time: { updated: Date.now() - START_WINDOW_MS - 1000 } });
    fake.setSession('ses_child', { location: { directory: '/tmp/proj' }, title: 'Child', parentID: 'ses_exec' });
    fake.setSession('ses_fresh', { location: { directory: '/tmp/proj' }, title: 'Fresh', time: { updated: Date.now() - START_WINDOW_MS - 1000 } });
    const { default: plugin } = await import('../src/opencode');
    const api = await plugin.setup(fake.ctx);

    fake.pushEvent({ id: 'e1', type: 'session.created', data: { sessionID: 'ses_exec' } });
    await settle();
    expect(co.receivers.size).toBe(0);

    fake.pushEvent({ id: 'e2', type: 'session.execution.started', data: { sessionID: 'ses_exec' } });
    await until(() => co.receivers.has('ses_exec'), 'register on execution.started');
    expect(co.running.has('ses_exec')).toBe(true);

    fake.pushEvent({ id: 'e3', type: 'session.execution.started', data: { sessionID: 'ses_child' } });
    await settle();
    expect(co.receivers.has('ses_child')).toBe(false);

    fake.pushEvent({ id: 'e4', type: 'session.renamed', data: { sessionID: 'ses_exec', title: 'Renamed Task' } });
    await until(() => peers(configDir).find(peer => peer.sessionId === bridgeIdOf('ses_exec'))?.name.startsWith('opencode-renamed-task-') === true, 'rename');

    fake.pushEvent({ id: 'e5', type: 'session.execution.succeeded', data: { sessionID: 'ses_exec' } });
    await until(() => !co.running.has('ses_exec'), 'succeeded');

    fake.pushEvent({ id: 'e6', type: 'session.archived', data: { sessionID: 'ses_exec' } });
    await until(() => !co.receivers.has('ses_exec'), 'archive');

    fake.pushEvent({ id: 'e7', type: 'session.execution.started', data: { sessionID: 'ses_fresh' } });
    await until(() => co.receivers.has('ses_fresh'), 'register fresh');
    const sqlite = join(stateDir, `${bridgeIdOf('ses_fresh')}.sqlite`);
    expect(existsSync(sqlite)).toBe(true);
    fake.pushEvent({ id: 'e8', type: 'session.deleted', data: { sessionID: 'ses_fresh' } });
    await until(() => !co.receivers.has('ses_fresh'), 'delete');
    expect(existsSync(sqlite)).toBe(false);

    // event id dedupe: a second delivery of the same id is ignored
    fake.pushEvent({ id: 'e2', type: 'session.execution.started', data: { sessionID: 'ses_exec' } });
    await settle();
    expect(co.receivers.has('ses_exec')).toBe(false);

    await api?.();
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('events that no branch handles make no session.get call and are not remembered', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    let gets = 0;
    const get = fake.ctx.session.get;
    fake.ctx.session.get = async input => { gets++; return get(input); };
    co.instances.set('/tmp/opencode-project', { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] });
    fake.setSession('ses_stream', { location: { directory: '/tmp/proj' }, title: 'Stream' });
    // OpenCode 2.1.4 streams these during a turn.
    for (const type of ['session.text.delta', 'session.tool.started', 'session.step.started']) {
      await handleEvent(co, { id: `ev_${type}`, type, data: { sessionID: 'ses_stream' } });
    }
    expect({ gets, seen: co.seen.size }).toEqual({ gets: 0, seen: 0 });
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('a rename of an idle session keeps the row idle and changes its name', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set(instance.directory, instance);
    fake.setSession('ses_rename', { location: { directory: '/tmp/proj' }, title: 'Old Title', time: { updated: 1000, idle: 1000 } });
    await registerSession(co, instance, fake.sessions.get('ses_rename') as any);
    const row = () => peers(configDir).find(peer => peer.sessionId === bridgeIdOf('ses_rename'));
    expect(row()?.status).toBe('idle');
    expect(row()?.name).toStartWith('opencode-old-title-');
    // OpenCode 2.1.4 sets time.updated, not time.idle, on a rename.
    fake.setSession('ses_rename', { location: { directory: '/tmp/proj' }, title: 'New Title', time: { updated: 2000, idle: 1000 } });
    await handleEvent(co, { id: 'ev_rename', type: 'session.renamed', data: { sessionID: 'ses_rename', title: 'New Title' } });
    expect(row()?.status).toBe('idle');
    expect(row()?.name).toStartWith('opencode-new-title-');
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('a session with time.updated after time.idle and no start event registers as idle', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set(instance.directory, instance);
    fake.setSession('ses_updated', { location: { directory: '/tmp/proj' }, title: 'Updated', time: { updated: 2000, idle: 1000 } });
    await registerSession(co, instance, fake.sessions.get('ses_updated') as any);
    expect(peers(configDir).find(peer => peer.sessionId === bridgeIdOf('ses_updated'))?.status).toBe('idle');
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('dispose aborts the event loop and no event after dispose is handled', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    fake.setSession('ses_dispose', { location: { directory: '/tmp/proj' }, title: 'Dispose', time: { updated: Date.now() } });
    const { default: plugin } = await import('../src/opencode');
    const api = await plugin.setup(fake.ctx);
    fake.pushEvent({ id: 'e1', type: 'session.execution.started', data: { sessionID: 'ses_dispose' } });
    await until(() => co.receivers.has('ses_dispose'), 'register before dispose');
    await api?.();
    fake.pushEvent({ id: 'e2', type: 'session.execution.started', data: { sessionID: 'ses_dispose' } });
    await settle(50);
    expect(co.receivers.has('ses_dispose')).toBe(false);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('dispose waits for an in-flight registration and leaves no receiver or placeholder', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  const sessionId = 'ses_cleanup_race';
  const bridgeId = bridgeIdOf(sessionId);
  let placeholderPid: number | undefined;
  const listAgents = fake.ctx.agent.list;
  fake.ctx.agent.list = async () => {
    for (const file of readdirSync(join(configDir, 'sessions'))) {
      if (!file.endsWith('.json')) continue;
      const row = JSON.parse(readFileSync(join(configDir, 'sessions', file), 'utf8'));
      if (row.sessionId === bridgeId) placeholderPid = row.pid;
    }
    return listAgents();
  };
  try {
    const { default: plugin } = await import('../src/opencode');
    const api = await plugin.setup(fake.ctx);
    const instance = co.instances.get(fake.ctx.location.directory)!;
    const session = { id: sessionId, location: { directory: '/tmp/proj' }, title: 'Cleanup race', time: { updated: Date.now() } };
    fake.setSession(sessionId, session);
    const pending = registerSession(co, instance, session as any);
    await api?.();
    const result = await pending;
    expect(result).toBeUndefined();
    expect(co.receivers.has(sessionId)).toBe(false);
    const rows = readdirSync(join(configDir, 'sessions')).filter(file => file.endsWith('.json'))
      .map(file => JSON.parse(readFileSync(join(configDir, 'sessions', file), 'utf8')));
    expect(rows.some(row => row.sessionId === bridgeId)).toBe(false);
    expect(placeholderPid).toBeDefined();
    await until(() => {
      try { process.kill(placeholderPid!, 0); return false; }
      catch { return true; }
    }, 'placeholder exits after cleanup');
    expect(() => process.kill(placeholderPid!, 0)).toThrow();
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('fake event.subscribe throws on a function and ends when the signal aborts', async () => {
  const fake = fakeCtx();
  expect(() => fake.ctx.event.subscribe(() => {})).toThrow(TypeError);
  const controller = new AbortController();
  const stream = fake.ctx.event.subscribe({ signal: controller.signal }) as { [Symbol.asyncIterator]: () => AsyncIterator<unknown> };
  expect(typeof stream[Symbol.asyncIterator]).toBe('function');
  const iterator = stream[Symbol.asyncIterator]();
  const pending = iterator.next();
  controller.abort();
  const result = await pending;
  expect(result.done).toBe(true);
});

test('constants match the approved limits', () => {
  expect(CAP).toBe(24);
  expect(START_LIMIT).toBe(8);
  expect(START_WINDOW_MS).toBe(30 * 60 * 1000);
  expect(IDLE_MS).toBe(12 * 60 * 60 * 1000);
});

posix('inputs after a reload take the last context message; none means unknown origin', async () => {
  const host = createOpenCodeHost({
    openCodeSessionId: 'ses_reload', title: 'Reload',
    session: { async synthetic() { return { id: 'x' }; }, async context() { return []; }, async list() { return []; }, async get() { return {}; } },
    agent: { async list() { return []; } },
    isRunning: () => false,
    recentInputs: () => [{ id: 'msg_1', kind: 'synthetic' as const, text: '[ASB Bridge peer message from a, sessionId b. Reply with tools.asb_bridge.send_message.]\nbody' }],
    pid: process.pid,
  });
  expect((await host.peekLatest())?.kind).toBe('synthetic');
  const empty = createOpenCodeHost({
    openCodeSessionId: 'ses_empty', title: undefined,
    session: { async synthetic() { return { id: 'x' }; }, async context() { return []; }, async list() { return []; }, async get() { return {}; } },
    agent: { async list() { return []; } },
    isRunning: () => false,
    recentInputs: () => [],
    pid: process.pid,
  });
  expect(await empty.peekLatest()).toBeUndefined();
});

posix('a bridge tool call registers the session; a child tool call sends as its root', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set('/tmp/opencode-project', instance);
    fake.setSession('ses_tool', { location: { directory: '/tmp/proj' }, title: 'Tool Call' });
    fake.setSession('ses_sub', { location: { directory: '/tmp/proj' }, title: 'Sub', parentID: 'ses_tool' });
    const { default: plugin } = await import('../src/opencode');
    const tools: Array<{ name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }> = [];
    // plugin.setup calls ctx.tool.transform(callback); the callback receives the editor.
    fake.ctx.tool.transform = (callback: (editor: { namespace: () => void; add: (tool: { name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }) => void }) => void) => {
      const editor = {
        namespace() { /* noop */ },
        add(tool: { name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }) { tools.push(tool); return editor; },
      };
      callback(editor);
    };
    await plugin.setup(fake.ctx);
    const list = tools.find(tool => tool.name === 'list_sessions')!;
    const status = tools.find(tool => tool.name === 'status')!;
    // A root session that only calls a tool registers.
    expect(co.receivers.has('ses_tool')).toBe(false);
    await list.execute({}, { sessionID: 'ses_tool' });
    expect(co.receivers.has('ses_tool')).toBe(true);
    // A child never registers; its tool call uses the root receiver.
    await list.execute({}, { sessionID: 'ses_sub' });
    expect(co.receivers.has('ses_sub')).toBe(false);
    const result = JSON.parse(String((await status.execute({}, { sessionID: 'ses_sub' })).content));
    expect(result.registered).toBe(true);
    expect(result.openCodeSessionId).toBe('ses_tool');
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('plugin start registers at most 8 sessions updated in the last 30 minutes, newest first', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const now = Date.now();
    for (let i = 0; i < 12; i++) {
      fake.setSession(`ses_start_${i}`, { location: { directory: '/tmp/proj' }, title: `Start ${i}`, time: { updated: now - i * 1000 } });
    }
    fake.setSession('ses_stale', { location: { directory: '/tmp/proj' }, title: 'Stale', time: { updated: now - START_WINDOW_MS - 1000 } });
    const { default: plugin } = await import('../src/opencode');
    const fake2 = fakeCtx();
    fake2.ctx.session.list = fake.ctx.session.list;
    fake2.ctx.session.get = fake.ctx.session.get;
    fake2.ctx.location = { directory: '/tmp/opencode-project' };
    await plugin.setup(fake2.ctx);
    expect(co.receivers.size).toBe(START_LIMIT);
    expect(co.receivers.has('ses_stale')).toBe(false);
    // Newest first: ses_start_0 is in, the oldest of the window is out.
    expect(co.receivers.has('ses_start_0')).toBe(true);
    expect(co.receivers.has('ses_start_7')).toBe(true);
    expect(co.receivers.has('ses_start_8')).toBe(false);
    expect(co.receivers.has('ses_start_11')).toBe(false);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('instance cleanup unregisters only the sessions of that location', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const other = fakeCtx();
    const here = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    const there = { ctx: other.ctx, directory: '/tmp/other-project', disposers: [] };
    co.instances.set(here.directory, here);
    co.instances.set(there.directory, there);
    fake.setSession('ses_here', { location: { directory: '/tmp/proj' }, title: 'Here' });
    other.setSession('ses_there', { location: { directory: '/tmp/other' }, title: 'There' });
    await registerSession(co, here, { id: 'ses_here', location: { directory: '/tmp/proj' }, title: 'Here' });
    await registerSession(co, there, { id: 'ses_there', location: { directory: '/tmp/other' }, title: 'There' });
    // Cleanup of one location: only its receivers go.
    for (const receiver of [...co.receivers.values()]) {
      if (receiver.location === here.directory) await unregister(co, receiver.openCodeSessionId);
    }
    co.instances.delete(here.directory);
    expect(co.receivers.has('ses_here')).toBe(false);
    expect(co.receivers.has('ses_there')).toBe(true);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('an event for a session of the second folder registers with that folder', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fakeA = fakeCtx();
  const fakeB = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const here = { ctx: fakeA.ctx, directory: '/tmp/opencode-project', disposers: [] };
    const there = { ctx: fakeB.ctx, directory: '/tmp/other-project', disposers: [] };
    co.instances.set(here.directory, here);
    co.instances.set(there.directory, there);
    fakeB.setSession('ses_second', { location: { directory: '/tmp/other-project' }, title: 'Second' });
    await handleEvent(co, { id: 'ev_second', type: 'session.execution.started', data: { sessionID: 'ses_second' } });
    const receiver = co.receivers.get('ses_second');
    expect(receiver).toBeDefined();
    expect(receiver!.location).toBe('/tmp/other-project');
    expect(peers(configDir).find(peer => peer.sessionId === bridgeIdOf('ses_second'))?.cwd).toBe('/tmp/other-project');
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('a tool call for a session of the second folder registers with that folder', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fakeA = fakeCtx();
  const fakeB = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const here = { ctx: fakeA.ctx, directory: '/tmp/opencode-project', disposers: [] };
    const there = { ctx: fakeB.ctx, directory: '/tmp/other-project', disposers: [] };
    co.instances.set(here.directory, here);
    co.instances.set(there.directory, there);
    fakeB.setSession('ses_second', { location: { directory: '/tmp/other-project' }, title: 'Second' });
    fakeB.ctx.location = { directory: '/tmp/other-project' };
    const { default: plugin } = await import('../src/opencode');
    const tools: Array<{ name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }> = [];
    fakeB.ctx.tool.transform = (callback: (editor: { namespace: () => void; add: (tool: { name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }) => void }) => void) => {
      const editor = {
        namespace() { /* noop */ },
        add(tool: { name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> }) { tools.push(tool); return editor; },
      };
      callback(editor);
    };
    await plugin.setup(fakeB.ctx);
    const status = tools.find(tool => tool.name === 'status')!;
    await status.execute({}, { sessionID: 'ses_second' });
    const receiver = co.receivers.get('ses_second');
    expect(receiver).toBeDefined();
    expect(receiver!.location).toBe('/tmp/other-project');
    expect(peers(configDir).find(peer => peer.sessionId === bridgeIdOf('ses_second'))?.cwd).toBe('/tmp/other-project');
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('two registerSession calls for one session share one receiver and one generation', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    fake.setSession('ses_race', { location: { directory: '/tmp/proj' }, title: 'Race', time: { updated: Date.now() } });
    const { default: plugin, registerSession } = await import('../src/opencode');
    const instance = { ctx: fake.ctx, directory: '/tmp/proj', disposers: [] };
    co.instances.set(instance.directory, instance);
    // Two calls without awaiting the first.
    const a = registerSession(co, instance, { id: 'ses_race', location: { directory: '/tmp/proj' }, title: 'Race' } as any);
    const b = registerSession(co, instance, { id: 'ses_race', location: { directory: '/tmp/proj' }, title: 'Race' } as any);
    expect(co.registering.size).toBe(1);
    const [ra, rb] = await Promise.all([a, b]);
    expect(ra).toBe(rb);
    if (!ra || !('bridge' in ra)) throw new Error('expected a full receiver');
    const sqlite = join(stateDir, `${ra.bridgeId}.sqlite`);
    const db = new Database(sqlite, { readonly: true });
    const generation = db.query<{ generation: string }, []>('SELECT generation FROM lifecycle WHERE singleton=1').get()?.generation;
    db.close();
    expect(generation).toBe(ra.bridge.session()?.generation);
    expect(co.receivers.get('ses_race')).toBe(ra);
    expect(co.registering.size).toBe(0);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('cap 24 evicts the idle oldest and refuses the new one when nothing can go', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set('/tmp/opencode-project', instance);
    const ids: string[] = [];
    for (let i = 0; i < CAP; i++) {
      const id = `ses_cap_${i}`;
      ids.push(id);
      fake.setSession(id, { location: { directory: '/tmp/proj' }, title: `Cap ${i}` });
      const receiver = await registerSession(co, instance, { id, location: { directory: '/tmp/proj' }, title: `Cap ${i}` });
      expect(receiver && 'bridge' in receiver).toBe(true);
      // Stagger activity so the oldest is ses_cap_0.
      (receiver as { lastActivity: number }).lastActivity = Date.now() - (CAP - i) * 1000;
    }
    expect(co.receivers.size).toBe(CAP);
    // One running session cannot be evicted; the idle oldest goes instead.
    co.running.add('ses_cap_0');
    fake.setSession('ses_extra', { location: { directory: '/tmp/proj' }, title: 'Extra' });
    const extra = await registerSession(co, instance, { id: 'ses_extra', location: { directory: '/tmp/proj' }, title: 'Extra' });
    expect(extra && 'bridge' in extra).toBe(true);
    expect(co.receivers.has('ses_cap_0')).toBe(true);
    expect(co.receivers.has('ses_cap_1')).toBe(false);
    expect(co.receivers.has('ses_extra')).toBe(true);
    // When every row is running, the new session is limited and status says limit.
    for (const id of [...co.receivers.keys()]) co.running.add(id);
    fake.setSession('ses_limited', { location: { directory: '/tmp/proj' }, title: 'Limited' });
    const limited = await registerSession(co, instance, { id: 'ses_limited', location: { directory: '/tmp/proj' }, title: 'Limited' });
    expect(limited && 'limited' in limited).toBe(true);
    expect(co.receivers.has('ses_limited')).toBe(false);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

// Another agent waits on the receiver (notify_when_idle): one waiting inbound idle request.
function waitOn(stateDir: string, openCodeSessionId: string) {
  const db = new Database(join(stateDir, `${bridgeIdOf(openCodeSessionId)}.sqlite`));
  try { db.run("INSERT INTO idle_requests VALUES (?,?,?,?,'in','waiting',?)", [randomUUID(), randomUUID(), 'uds:/tmp/asb-waiting-peer.sock', null, Date.now() + 60 * 60_000]); }
  finally { db.close(); }
}

posix('cap 24 keeps a receiver that another agent waits on and evicts the next quiet one', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set(instance.directory, instance);
    for (let i = 0; i < CAP; i++) {
      const receiver = await registerSession(co, instance, { id: `ses_wait_${i}`, location: { directory: '/tmp/proj' }, title: `Wait ${i}` });
      // The oldest is ses_wait_0.
      (receiver as { lastActivity: number }).lastActivity = Date.now() - (CAP - i) * 1000;
    }
    await settle();
    waitOn(stateDir, 'ses_wait_0');
    const extra = await registerSession(co, instance, { id: 'ses_wait_extra', location: { directory: '/tmp/proj' }, title: 'Extra' });
    expect(extra && 'bridge' in extra).toBe(true);
    expect(['ses_wait_0', 'ses_wait_1', 'ses_wait_extra'].map(id => co.receivers.has(id))).toEqual([true, false, true]);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('12 hour idle closes a quiet old receiver and keeps a running, a held, a waited-on, and a recent one', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set('/tmp/opencode-project', instance);
    for (const id of ['ses_quiet', 'ses_running', 'ses_held', 'ses_waiting', 'ses_recent']) {
      const receiver = await registerSession(co, instance, { id, location: { directory: '/tmp/proj' }, title: id });
      expect(receiver && 'bridge' in receiver).toBe(true);
      (receiver as { lastActivity: number }).lastActivity = Date.now() - IDLE_MS - 1000;
    }
    co.receivers.get('ses_recent')!.lastActivity = Date.now() - IDLE_MS + 60_000;
    co.running.add('ses_running');
    const db = new Database(join(stateDir, `${bridgeIdOf('ses_held')}.sqlite`));
    try { db.run("INSERT INTO messages (id,peer_id,direction,text,status) VALUES (?,?,'in','held text','held')", [randomUUID(), randomUUID()]); }
    finally { db.close(); }
    await settle();
    waitOn(stateDir, 'ses_waiting');
    // The function of the hourly timer.
    await expireIdle(co);
    expect([...co.receivers.keys()].sort()).toEqual(['ses_held', 'ses_recent', 'ses_running', 'ses_waiting']);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('inbox.delivered frees the unread slot and human input resets the hop chain', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    fake.setSession('ses_inbox', { location: { directory: '/tmp/proj' }, title: 'Inbox', time: { updated: Date.now() } });
    const { default: plugin } = await import('../src/opencode');
    const api = await plugin.setup(fake.ctx);
    fake.pushEvent({ id: 'e1', type: 'session.execution.started', data: { sessionID: 'ses_inbox' } });
    await until(() => co.receivers.has('ses_inbox'), 'register inbox session');
    const host = co.receivers.get('ses_inbox')!.host;
    // deliver fills the unread map; session.inbox.delivered frees the slot and becomes latest.
    await host.deliver('c1', 'one');
    await host.deliver('c2', 'two');
    expect((await host.peekLatest())?.text).toContain('two');
    fake.pushEvent({ id: 'e2', type: 'session.inbox.delivered', data: { sessionID: 'ses_inbox', inboxID: 'inb_1' } });
    await until(async () => (await host.peekLatest())?.kind === 'synthetic', 'inbox.delivered frees the slot');
    // A human message resets the hop chain origin (session.inbox.enqueued item.type user).
    // Real shape: item.payload.text, id on data.inboxID (2.1.2 probe).
    fake.pushEvent({ id: 'e3', type: 'session.inbox.enqueued', data: { sessionID: 'ses_inbox', inboxID: 'msg_h', item: { type: 'user', payload: { text: 'typed by the user' }, delivery: 'steer' } } });
    await until(async () => (await host.peekLatest())?.kind === 'user', 'human input resets the hop chain');
    expect((await host.peekLatest())?.text).toBe('typed by the user');
    await api?.();
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('after a reload the origin comes from context, else the exact refusal text', async () => {
  const { peerHeader } = await import('../src/delivery');
  const header = peerHeader(randomUUID(), 'codex-peer', undefined, 'Reply with tools.asb_bridge.send_message.');
  // After a reload the host map is empty: recentInputs reads ctx.session.context (async).
  const fake = fakeCtx();
  fake.ctx.session.context = async () => [{ id: 'msg_s', type: 'synthetic', text: `${header}\nfrom reload` }];
  const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
  const items = await recentInputs(instance, 'ses_origin');
  expect(items).toHaveLength(1);
  expect(items[0]!.kind).toBe('synthetic');
  const host = createOpenCodeHost({
    openCodeSessionId: 'ses_origin', title: 'Origin',
    session: fake.ctx.session, agent: fake.ctx.agent,
    isRunning: () => false,
    recentInputs: id => recentInputs(instance, id),
    pid: process.pid,
  });
  expect((await host.peekLatest())?.kind).toBe('synthetic');
  // Empty context: no origin, and the Bridge refuses a send with the existing text.
  const emptyFake = fakeCtx();
  emptyFake.ctx.session.context = async () => [];
  const emptyInstance = { ctx: emptyFake.ctx, directory: '/tmp/opencode-project', disposers: [] };
  const empty = createOpenCodeHost({
    openCodeSessionId: 'ses_none', title: undefined,
    session: emptyFake.ctx.session, agent: emptyFake.ctx.agent,
    isRunning: () => false,
    recentInputs: id => recentInputs(emptyInstance, id),
    pid: process.pid,
  });
  expect(await empty.peekLatest()).toBeUndefined();
  expect((await empty.inputs([])).latest).toBeUndefined();
  const { root, configDir, stateDir } = tempHome();
  try {
    const bridge = new Bridge(randomUUID(), configDir, stateDir, join(root, 'x.sock'), empty);
    const socks = join(root, 'socks');
    mkdirSync(socks, { recursive: true, mode: 0o700 });
    chmodSync(socks, 0o700);
    const peerId = randomUUID();
    const peerPath = join(root, 'peer.sock');
    const peerServer = net.createServer(() => {});
    peerServer.listen(peerPath);
    await once(peerServer, 'listening');
    chmodSync(peerPath, 0o600);
    mkdirSync(join(configDir, 'sessions'), { recursive: true, mode: 0o700 });
    writeFileSync(join(configDir, 'sessions', `${process.ppid}.json`), JSON.stringify({
      pid: process.ppid, sessionId: peerId, messagingSocketPath: peerPath, cwd: root,
      peerProtocol: 1, peerFeatures: ['notify_idle'], startedAt: 1700000000000,
    }));
    try {
      const generation = bridge.beginSession();
      await bridge.start(socks, '/tmp', generation);
      await expect(bridge.sendMessage(peerId, 'hello')).rejects.toThrow('Cannot determine the current input origin');
    } finally { await bridge.close(); await new Promise<void>(resolve => peerServer.close(() => resolve())); }
  } finally { rmSync(root, { recursive: true }); }
});

posix('queue-full, duplicate, and rate limit report their drop reason', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  try {
    const host = createOpenCodeHost({
      openCodeSessionId: 'ses_drops', title: 'Drops',
      session: fake.ctx.session, agent: fake.ctx.agent,
      isRunning: () => false, recentInputs: () => [], pid: process.pid,
    });
    const bridge = new Bridge(randomUUID(), configDir, stateDir, join(root, 'x.sock'), host);
    const socks = join(root, 'socks');
    mkdirSync(socks, { recursive: true, mode: 0o700 });
    chmodSync(socks, 0o700);
    // A fake peer with a real private socket, so receive() finds the sender and the receipts have a target.
    const peerId = randomUUID();
    const peerPath = join(root, 'peer.sock');
    const receipts: Array<Record<string, unknown>> = [];
    const peerServer = net.createServer(socket => {
      socket.setEncoding('utf8');
      let buffer = '';
      socket.on('data', chunk => {
        buffer += chunk.toString();
        let end: number;
        while ((end = buffer.indexOf('\n')) !== -1) {
          receipts.push(JSON.parse(buffer.slice(0, end)));
          buffer = buffer.slice(end + 1);
        }
      });
    });
    peerServer.listen(peerPath);
    await once(peerServer, 'listening');
    chmodSync(peerPath, 0o600);
    mkdirSync(join(configDir, 'sessions'), { recursive: true, mode: 0o700 });
    writeFileSync(join(configDir, 'sessions', `${process.ppid}.json`), JSON.stringify({
      pid: process.ppid, sessionId: peerId, messagingSocketPath: peerPath, cwd: root,
      peerProtocol: 1, peerFeatures: ['notify_idle'], startedAt: 1700000000000,
    }));
    try {
      const generation = bridge.beginSession();
      await bridge.start(socks, '/tmp', generation);
      const inboxPath = peers(configDir).find(p => p.sessionId === bridge.threadId)?.messagingSocketPath;
      expect(inboxPath).toBeTruthy();
      const transmit = async (frame: Record<string, unknown>) => {
        const socket = net.createConnection(inboxPath!);
        await once(socket, 'connect');
        socket.end(JSON.stringify({ msgV: 1, from: `uds:${peerPath}`, ...frame }) + '\n');
        await once(socket, 'close');
      };
      const message = async (text: string) => {
        const id = randomUUID();
        await transmit({ type: 'user', msg_id: id, session_id: bridge.threadId,
          message: { role: 'user', content: `<cross-session-message from-mode="prompting">${text}</cross-session-message>` } });
        return id;
      };
      const until = async (condition: () => boolean, timeoutMs = 2000) => {
        const deadline = Date.now() + timeoutMs;
        while (!condition() && Date.now() < deadline) await Bun.sleep(5);
        expect(condition()).toBe(true);
      };
      // Duplicate: the same body within 30s is dropped.
      const first = await message('repeat');
      await until(() => bridge.status().messages.some(row => row.id === first && row.status !== 'pending'));
      const duplicate = await message('repeat');
      await until(() => bridge.status().messages.some(row => row.id === duplicate && row.drop_reason === 'duplicate'));
      // Rate limit: 30 unique bodies exhaust the burst budget.
      for (let i = 0; i < 30; i++) await message(`unique ${i}`);
      const limited = await message('unique overflow');
      await until(() => bridge.status().messages.some(row => row.id === limited && row.drop_reason === 'rate-limited'));
      // Queue-full: pre-fill to exactly 50 unread, then one more is dropped.
      const db = new Database(join(stateDir, `${bridge.threadId}.sqlite`));
      try {
        const need = 50 - bridge.status().unreadCount;
        expect(need).toBeGreaterThan(0);
        db.transaction(() => {
          for (let i = 0; i < need; i++) db.run(
            "INSERT INTO messages (id,peer_id,direction,text,status,awaiting_input,desktop_input_id) VALUES (?,?,'in',?,'steered',1,?)",
            [randomUUID(), peerId, `prefill ${i}`, randomUUID()]);
        })();
        expect(bridge.status().unreadCount).toBe(50);
        const overflow = await message('overflow');
        await until(() => bridge.status().messages.some(row => row.id === overflow && row.drop_reason === 'queue-full'));
      } finally { db.close(); }
    } finally { await bridge.close(); await new Promise<void>(resolve => peerServer.close(() => resolve())); }
  } finally { rmSync(root, { recursive: true }); }
});

posix('host runtime mode is bypass, prompting, or unknown from V27 agent rules', async () => {
  const fake = fakeCtx();
  const parts = {
    openCodeSessionId: 'ses_v27', title: 'V27',
    session: fake.ctx.session,
    agent: { async list() { return [{ permissions: [{ action: 'shell', pattern: '*', permission: 'allow' }, { action: 'edit', pattern: '*', permission: 'allow' }] }]; } },
    isRunning: () => false, recentInputs: () => [], pid: process.pid,
  };
  expect((await createOpenCodeHost(parts).runtime()).mode).toBe('bypass');
  expect((await createOpenCodeHost({ ...parts, agent: { async list() { return [{ permissions: [{ action: 'shell', pattern: '*', permission: 'ask' }, { action: 'edit', pattern: '*', permission: 'allow' }] }]; } } }).runtime()).mode).toBe('prompting');
  expect((await createOpenCodeHost({ ...parts, agent: { async list() { return []; } } }).runtime()).mode).toBe('unknown');
});

posix('host runtime mode comes from the agent of the session and then its own rules', async () => {
  // OpenCode 2.1.4 shapes: the default agent is listed first, and session.agent is the agent id.
  const agents = [
    { id: 'build', name: 'Build', permissions: [{ action: '*', resource: '*', effect: 'allow' }] },
    { id: 'plan', name: 'Plan', permissions: [{ action: '*', resource: '*', effect: 'allow' }, { action: 'edit', resource: '*', effect: 'ask' }] },
  ];
  const mode = async (session: Record<string, unknown>) => (await createOpenCodeHost({
    openCodeSessionId: 'ses_agent', title: 'Agent',
    session: { ...fakeCtx().ctx.session, async get() { return { data: { id: 'ses_agent', ...session } }; } },
    agent: { async list() { return agents; } },
    isRunning: () => false, recentInputs: () => [], pid: process.pid,
  }).runtime()).mode;
  expect(await mode({ agent: 'plan' })).toBe('prompting');
  expect(await mode({ agent: 'build', permissions: [{ action: 'edit', resource: '*', effect: 'ask' }] })).toBe('prompting');
  expect(await mode({ agent: 'missing' })).toBe('unknown');
  expect(await mode({})).toBe('bypass');
});

posix('the version gate lets a Rune dev version pass and every other version compares as before', () => {
  expect(appVersionOk('0.0.0-dev-1367')).toBe(true);
  expect(appVersionOk('2.1.1')).toBe(false);
  expect(appVersionOk('2.1.2')).toBe(true);
  expect(appVersionOk('2.4.2')).toBe(true);
  expect(appVersionOk('0.0.0')).toBe(false);
  expect(appVersionOk('0.0.0-dev-')).toBe(false);
  expect(appVersionOk('0.0.0-dev-1a')).toBe(false);
});

posix('setup starts under a Rune dev version and a dev version with a missing capability still returns early', async () => {
  const { root, configDir, stateDir } = tempHome();
  const co = ensureCoordinator(configDir, stateDir);
  const { default: plugin } = await import('../src/opencode');
  let cleanup: Awaited<ReturnType<typeof plugin.setup>> = undefined;
  try {
    const fake = fakeCtx();
    fake.ctx.app.version = '0.0.0-dev-1367';
    cleanup = await plugin.setup(fake.ctx);
    expect(typeof cleanup).toBe('function');
    const missing = await plugin.setup({ app: { version: '0.0.0-dev-1367' } });
    expect(missing).toBeUndefined();
  } finally {
    if (typeof cleanup === 'function') await cleanup();
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('setup returns a cleanup function only when the required APIs are available', async () => {
  const { root, configDir, stateDir } = tempHome();
  const co = ensureCoordinator(configDir, stateDir);
  const { default: plugin } = await import('../src/opencode');
  let cleanup: Awaited<ReturnType<typeof plugin.setup>> = undefined;
  try {
    cleanup = await plugin.setup(fakeCtx().ctx);
    const missing = await plugin.setup({ app: { version: '2.1.2' } });
    expect({ cleanup: typeof cleanup, missing }).toEqual({ cleanup: 'function', missing: undefined });
  } finally {
    if (typeof cleanup === 'function') await cleanup();
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

posix('permission and form requests open and close waits, a subagent request waits in its root, and the turn end clears them', async () => {
  const { root, configDir, stateDir } = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(configDir, stateDir);
  try {
    const instance = { ctx: fake.ctx, directory: '/tmp/opencode-project', disposers: [] };
    co.instances.set(instance.directory, instance);
    fake.setSession('ses_wait', { location: { directory: '/tmp/proj' }, title: 'Wait' });
    fake.setSession('ses_child', { location: { directory: '/tmp/proj' }, title: 'Child', parentID: 'ses_wait' });
    await handleEvent(co, { id: 'ev_start', type: 'session.execution.started', data: { sessionID: 'ses_wait' } });
    const file = join(stateDir, `${bridgeIdOf('ses_wait')}.sqlite`);
    const waits = () => {
      const db = new Database(file, { readonly: true });
      try { return db.query<{ approvals: number; questions: number; approval_at: number | null; question_at: number | null }, []>(
        'SELECT approvals,questions,approval_at,question_at FROM runtime WHERE singleton=1').get()!; } finally { db.close(); }
    };
    expect(waits()).toEqual({ approvals: 0, questions: 0, approval_at: null, question_at: null });
    const before = Date.now();
    // OpenCode 2.3 shapes: permission.asked { id, sessionID }, form.created { form: { id, sessionID } }.
    await handleEvent(co, { id: 'ev_p1', type: 'permission.asked', data: { id: 'per_1', sessionID: 'ses_wait', action: 'shell' } });
    await handleEvent(co, { id: 'ev_p2', type: 'permission.asked', data: { id: 'per_2', sessionID: 'ses_child', action: 'edit' } });
    await handleEvent(co, { id: 'ev_f1', type: 'form.created', data: { form: { id: 'frm_1', sessionID: 'ses_wait', title: 'Pick' } } });
    let row = waits();
    expect({ approvals: row.approvals, questions: row.questions }).toEqual({ approvals: 2, questions: 1 });
    expect(row.approval_at!).toBeGreaterThanOrEqual(before);
    expect(row.question_at!).toBeGreaterThanOrEqual(row.approval_at!);
    // An event that no branch handles and a reply to an unknown request change nothing.
    await handleEvent(co, { id: 'ev_other', type: 'session.text.delta', data: { sessionID: 'ses_wait' } });
    await handleEvent(co, { id: 'ev_r0', type: 'permission.replied', data: { sessionID: 'ses_wait', requestID: 'per_9', reply: 'once' } });
    expect(waits()).toEqual(row);
    await handleEvent(co, { id: 'ev_r1', type: 'permission.replied', data: { sessionID: 'ses_wait', requestID: 'per_1', reply: 'once' } });
    await handleEvent(co, { id: 'ev_fr', type: 'form.replied', data: { id: 'frm_1', sessionID: 'ses_wait', answer: {} } });
    row = waits();
    expect({ approvals: row.approvals, questions: row.questions, question_at: row.question_at }).toEqual({ approvals: 1, questions: 0, question_at: null });
    await handleEvent(co, { id: 'ev_f2', type: 'form.created', data: { form: { id: 'frm_2', sessionID: 'ses_wait' } } });
    await handleEvent(co, { id: 'ev_fc', type: 'form.cancelled', data: { id: 'frm_2', sessionID: 'ses_wait' } });
    expect(waits().questions).toBe(0);
    await handleEvent(co, { id: 'ev_f3', type: 'form.created', data: { form: { id: 'frm_3', sessionID: 'ses_wait' } } });
    await handleEvent(co, { id: 'ev_end', type: 'session.execution.succeeded', data: { sessionID: 'ses_wait' } });
    expect(waits()).toEqual({ approvals: 0, questions: 0, approval_at: null, question_at: null });
    expect(co.receivers.get('ses_wait')?.asks.size).toBe(0);
  } finally {
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

const askData = (extra: Record<string, unknown> = {}) => ({ id: 'per_1', sessionID: 'ses_a', action: 'shell', resources: ['touch a.txt'],
  save: ['touch *'], source: { type: 'tool', messageID: 'msg_1', id: 'call_1' }, ...extra });
const shellPart = (input: Record<string, unknown>) => ({ name: 'shell', input });
const FOLDER = '/work/project';

test('the shell card shows the tool input command and its folder, only when each resource is in the command', () => {
  expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt' }), FOLDER, false)).toEqual({ kind: 'tool', title: 'Allow a shell command?',
    display: [{ label: 'Command', text: 'touch a.txt', mono: true }, { label: 'Folder', text: FOLDER, mono: true }], note: true });
  // A compound command: the resources are its parts, the card has the full line.
  expect(opencodeApproval(askData({ resources: ['echo one', 'echo two'] }), shellPart({ command: 'echo one && echo two' }), FOLDER, false)?.display[0])
    .toEqual({ label: 'Command', text: 'echo one && echo two', mono: true });
  // The tool's own work folder wins; a workdir that is not a string does not.
  expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt', workdir: 'sub' }), FOLDER, false)?.display[1]!.text).toBe('sub');
  expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt', workdir: 5 }), FOLDER, false)?.display[1]!.text).toBe(FOLDER);
  expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt' }), FOLDER, true)?.title).toBe('Allow a shell command for a subagent?');
  expect(opencodeApproval(askData({ resources: ['a'.repeat(4_000)] }), shellPart({ command: 'a'.repeat(4_000) }), FOLDER, false)).not.toBeNull();
  // No card: a resource not in the input, no resources, an empty resource, no tool part, no command, a 4,001-character command,
  // no folder, an unknown action.
  for (const [data, part, folder] of [
    [askData({ resources: ['rm -rf data'] }), shellPart({ command: 'touch a.txt' }), FOLDER],
    [askData({ resources: [] }), shellPart({ command: 'touch a.txt' }), FOLDER],
    [askData({ resources: [''] }), shellPart({ command: 'touch a.txt' }), FOLDER],
    [askData({ resources: 'touch a.txt' }), shellPart({ command: 'touch a.txt' }), FOLDER],
    [askData(), null, FOLDER],
    [askData(), shellPart({ cmd: 'touch a.txt' }), FOLDER],
    [askData({ resources: ['a'] }), shellPart({ command: 'a'.repeat(4_001) }), FOLDER],
    [askData(), shellPart({ command: 'touch a.txt' }), undefined],
    [askData(), shellPart({ command: 'touch a.txt' }), ''],
    [askData({ action: 'webfetch' }), shellPart({ command: 'touch a.txt' }), FOLDER],
  ] as const) expect(opencodeApproval(data as never, part as never, folder, false)).toBeNull();
});

test('a bidi, a zero-width, or a C1 character in the command, the path, or the folder gives no card', () => {
  for (const mark of ['\u202e', '\u200b', '\x85']) {
    const command = `touch a${mark}.txt`;
    expect(opencodeApproval(askData({ resources: [command] }), shellPart({ command }), FOLDER, false)).toBeNull();
    expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt' }), `/work/pro${mark}ject`, false)).toBeNull();
    expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt', workdir: `su${mark}b` }), FOLDER, false)).toBeNull();
    const path = `b${mark}.txt`;
    expect(opencodeApproval(askData({ action: 'edit', resources: [path] }), { name: 'write', input: { path, content: 'x' } }, FOLDER, false)).toBeNull();
  }
});

test('the file card shows the matching absolute path and sizes only', () => {
  const edit = (path: string) => askData({ action: 'edit', resources: [path], metadata: { files: [{ file: path, patch: '+secret text', status: 'added' }] } });
  const directory = resolve(FOLDER);
  const file = join(directory, 'b.txt');
  const relative = opencodeApproval(edit('b.txt'), { name: 'write', input: { path: 'b.txt', content: 'test\n' } }, directory, false);
  expect(relative).toEqual({ kind: 'tool', title: 'Allow a file change?', display: [{ label: 'File', text: file, mono: true },
    { label: 'Size', text: '5 characters', mono: false }], note: true });
  expect(opencodeApproval(edit('b.txt'), { name: 'write', input: { path: file, content: 'test\n' } }, directory, false)).toEqual(relative);
  const outside = resolve(directory, '../b.txt');
  expect(opencodeApproval(edit(outside), { name: 'write', input: { path: '../b.txt', content: '' } }, directory, false)?.display[0]?.text).toBe(outside);
  expect(JSON.stringify(relative)).not.toContain('test');
  expect(JSON.stringify(relative)).not.toContain('secret');
  const absolute = opencodeApproval(edit('/work/b.txt'), { name: 'edit', input: { path: '/work/b.txt', oldString: 'old', newString: 'newer' } }, FOLDER, true);
  expect(absolute).toEqual({ kind: 'tool', title: 'Allow a file change for a subagent?', display: [{ label: 'File', text: resolve('/work/b.txt'), mono: true },
    { label: 'Size', text: '3 to 5 characters', mono: false }], note: true });
  expect(JSON.stringify(absolute)).not.toContain('newer');
  for (const folder of [undefined, '', 'relative', '/work/\u202e']) {
    expect(opencodeApproval(edit(file), { name: 'write', input: { path: file, content: '' } }, folder, false)).toBeNull();
  }
  // No card for different files, other tools, or missing fields.
  for (const [data, part, folder] of [
    [edit('b.txt'), { name: 'write', input: { path: 'sub/b.txt', content: '' } }, FOLDER],
    [edit('/work/b.txt'), { name: 'write', input: { path: 'b.txt', content: '' } }, FOLDER],
    [{ ...edit('b.txt'), resources: ['b.txt', 'c.txt'] }, { name: 'write', input: { path: 'b.txt', content: '' } }, FOLDER],
    [edit('b.txt'), { name: 'patch', input: { path: 'b.txt' } }, FOLDER],
    [edit('/work/tree'), { name: 'worktree_remove', input: { directory: '/work/tree' } }, FOLDER],
    [edit('b.txt'), { name: 'write', input: { content: '' } }, FOLDER],
    [edit('b.txt'), { name: 'write', input: { path: 'b.txt', content: '' } }, undefined],
  ] as const) expect(opencodeApproval(data as never, part as never, folder, false)).toBeNull();
});

test('the file card normalizes an absolute path with a parent segment', () => {
  const directory = resolve(FOLDER);
  const path = `${directory}/sub/../b.txt`;
  const approval = opencodeApproval(askData({ action: 'edit', resources: [path] }),
    { name: 'write', input: { path, content: '' } }, directory, false);
  expect(approval?.display[0]).toEqual({ label: 'File', text: join(directory, 'b.txt'), mono: true });
});

test('the reply is once for allow and reject with a message for deny, never always', () => {
  expect(permissionReply('ses_a', 'per_1', { decision: 'allow' })).toEqual({ sessionID: 'ses_a', requestID: 'per_1', decision: 'once' });
  expect(permissionReply('ses_a', 'per_1', { decision: 'deny' })).toEqual({ sessionID: 'ses_a', requestID: 'per_1', decision: 'reject', message: 'Denied from the phone.' });
  expect(permissionReply('ses_a', 'per_1', { decision: 'deny', note: 'Use b.txt.' }))
    .toEqual({ sessionID: 'ses_a', requestID: 'per_1', decision: 'reject', message: 'Denied from the phone: Use b.txt.' });
});

const REQUEST_ID = 'b'.repeat(32);
const isApprovalCheck = (body: unknown) => (body as { checkApproval?: boolean } | null)?.checkApproval === true;
const openCalls = (engine: { calls: Array<{ route: string; body: unknown }> }) =>
  engine.calls.filter(call => call.route === '/api/agent/wait' && !isApprovalCheck(call.body));

// A registered root session `ses_root` (and a child `ses_kid`) in /tmp/opencode-project, a context with the tool part, recorded replies,
// and a fake engine whose poll replies come from `answer`.
async function phoneSetup(answer: (poll: number) => unknown, reply?: (input: unknown) => Promise<unknown>, check = () => ({ wait: true })) {
  const home = tempHome();
  const fake = fakeCtx();
  const co = ensureCoordinator(home.configDir, home.stateDir);
  const replies: unknown[] = [];
  const ctx = fake.ctx as Record<string, any>;
  ctx.session.context = async ({ sessionID }: { sessionID: string }) => ({ data: [{ id: 'msg_1', type: 'assistant', content: [
    { type: 'reasoning', text: 'x' }, { type: 'tool', id: 'call_1', name: 'shell', executed: false, state: { status: 'running', input: { command: `touch ${sessionID}.txt` } } }] }] });
  ctx.permission = { reply: reply ?? (async (input: unknown) => { replies.push(input); return {}; }) };
  const instance = { ctx, directory: '/tmp/opencode-project', disposers: [] as Array<() => void> };
  co.instances.set(instance.directory, instance);
  fake.setSession('ses_root', { location: { directory: '/tmp/opencode-project' }, title: 'Root' });
  fake.setSession('ses_kid', { location: { directory: '/tmp/opencode-project' }, title: 'Kid', parentID: 'ses_root' });
  await handleEvent(co, { id: 'ev_start', type: 'session.execution.started', data: { sessionID: 'ses_root' } });
  let polls = 0;
  const engine = fakeEngine(process.env.XDG_RUNTIME_DIR!, (route, body) => route === '/api/agent/wait'
    ? isApprovalCheck(body) ? check() : { wait: true, requestId: REQUEST_ID } : answer(++polls));
  let n = 0;
  const ask = (sessionID = 'ses_root', requestID = 'per_1', directory: string | null = '/tmp/opencode-project') => handleEvent(co, {
    id: `ev_ask_${++n}`, type: 'permission.asked', ...(directory === null ? {} : { location: { directory } }),
    data: { id: requestID, sessionID, action: 'shell', resources: [`touch ${sessionID}.txt`], save: [], source: { type: 'tool', messageID: 'msg_1', id: 'call_1' } } });
  return { co, fake, replies, engine, ask, instance,
    async done() { engine.close(); await resetCoordinator(co); rmSync(home.root, { recursive: true }); } };
}

linux('a phone allow replies once and a deny rejects with the note; the registration body is exact', async () => {
  for (const [answer, expected] of [
    [{ state: 'answered', decision: 'allow' }, { sessionID: 'ses_root', requestID: 'per_1', decision: 'once' }],
    [{ state: 'answered', decision: 'deny' }, { sessionID: 'ses_root', requestID: 'per_1', decision: 'reject', message: 'Denied from the phone.' }],
    [{ state: 'answered', decision: 'deny', note: 'No.' }, { sessionID: 'ses_root', requestID: 'per_1', decision: 'reject', message: 'Denied from the phone: No.' }],
  ] as const) {
    const run = await phoneSetup(poll => poll === 1 ? { state: 'open' } : answer);
    try {
      await run.ask();
      await until(() => run.replies.length === 1, 'reply');
      expect(run.replies).toEqual([expected]);
      expect(openCalls(run.engine)[0]!.body).toEqual({ provider: 'opencode', sessionKey: 'ses_root', approval: { kind: 'tool', title: 'Allow a shell command?',
        display: [{ label: 'Command', text: 'touch ses_root.txt', mono: true }, { label: 'Folder', text: '/tmp/opencode-project', mono: true }], note: true } });
    } finally { await run.done(); }
  }
});

linux('no reply without an answered allow or deny, and no record without the exact folder instance or a card', async () => {
  for (const answer of [{ state: 'closed' }, { state: 'answered', decision: 'always' }, new Response('{}', { status: 404 })]) {
    const run = await phoneSetup(() => answer);
    try {
      await run.ask();
      await until(() => run.engine.calls.length === 3, 'poll');
      await settle(50);
      expect(run.replies).toEqual([]);
    } finally { await run.done(); }
  }
  const run = await phoneSetup(() => ({ state: 'answered', decision: 'allow' }));
  try {
    // Another folder, or no folder: no instance of that folder, so no record (the D1b reply fault).
    await run.ask('ses_root', 'per_2', '/tmp/other-project');
    await run.ask('ses_root', 'per_3', null);
    // A root session ID outside the engine's sessionKey rule.
    run.fake.setSession('ses.bad', { location: { directory: '/tmp/opencode-project' }, title: 'Bad' });
    await handleEvent(run.co, { id: 'ev_start_bad', type: 'session.execution.started', data: { sessionID: 'ses.bad' } });
    expect(run.co.receivers.has('ses.bad')).toBe(true);
    await run.ask('ses.bad', 'per_6');
    // A tool part that cannot be read.
    (run.instance.ctx as Record<string, any>).session.context = async () => { throw new Error('gone'); };
    await run.ask('ses_root', 'per_4');
    await settle(100);
    expect(openCalls(run.engine)).toHaveLength(0);
    expect(run.replies).toEqual([]);
  } finally { await run.done(); }
  // No engine: no context read and no reply.
  const alone = await phoneSetup(() => ({ state: 'answered', decision: 'allow' }));
  try {
    alone.engine.close();
    let reads = 0;
    (alone.instance.ctx as Record<string, any>).session.context = async () => { reads += 1; return []; };
    await alone.ask();
    await settle(100);
    expect([reads, alone.replies]).toEqual([0, []]);
  } finally { await alone.done(); }
});

linux('the OpenCode plugin reads context only after the engine agrees to hold an approval', async () => {
  let ready = false;
  const run = await phoneSetup(() => ({ state: 'answered', decision: 'allow' }), undefined, () => ({ wait: ready }));
  try {
    const session = (run.instance.ctx as Record<string, any>).session;
    const context = session.context;
    let reads = 0;
    session.context = async (args: unknown) => {
      expect(run.engine.calls.at(-1)?.body).toEqual({ provider: 'opencode', sessionKey: 'ses_root', checkApproval: true });
      reads += 1;
      return context(args);
    };
    await run.ask();
    await until(() => run.engine.calls.length > 0, 'approval check');
    await settle(30);
    expect(run.engine.calls.map(call => [call.route, call.body])).toEqual([
      ['/api/agent/wait', { provider: 'opencode', sessionKey: 'ses_root', checkApproval: true }],
    ]);
    expect([reads, run.replies.length, run.co.receivers.get('ses_root')?.asks.has('per_1')]).toEqual([0, 0, true]);
    ready = true;
    await run.ask('ses_root', 'per_2');
    await until(() => run.replies.length === 1, 'reply');
    expect(reads).toBe(1);
    expect(openCalls(run.engine)).toHaveLength(1);
  } finally { await run.done(); }
});

linux('a subagent request registers for the root session and replies for its own session', async () => {
  const run = await phoneSetup(() => ({ state: 'answered', decision: 'allow' }));
  try {
    await run.ask('ses_kid', 'per_kid');
    await until(() => run.replies.length === 1, 'reply');
    const body = openCalls(run.engine)[0]!.body as { sessionKey: string; approval: { title: string; display: Array<{ text: string }> } };
    expect([body.sessionKey, body.approval.title, body.approval.display[0]!.text]).toEqual(['ses_root', 'Allow a shell command for a subagent?', 'touch ses_kid.txt']);
    expect(run.replies).toEqual([{ sessionID: 'ses_kid', requestID: 'per_kid', decision: 'once' }]);
  } finally { await run.done(); }
});

linux('permission.replied, the turn end, and the stacked setups: one wait per request, aborted with no reply', async () => {
  let release: ((value: unknown) => void) | undefined;
  const run = await phoneSetup(() => new Promise(resolve => { release = resolve; }));
  try {
    await run.ask();
    await until(() => !!release, 'held poll');
    const asks = run.co.receivers.get('ses_root')!.asks;
    const start = asks.get('per_1')!.at;
    // The same request from a second setup stream starts no wait and does not change its start time.
    await settle(5);
    await run.ask();
    expect(asks.get('per_1')!.at).toBe(start);
    expect(openCalls(run.engine)).toHaveLength(1);
    await handleEvent(run.co, { id: 'ev_replied', type: 'permission.replied', data: { sessionID: 'ses_root', requestID: 'per_1', reply: 'once' } });
    expect(run.co.approvals.size).toBe(0);
    release!({ state: 'answered', decision: 'allow' });
    await settle(100);
    expect(run.replies).toEqual([]);
    release = undefined;
    await run.ask('ses_root', 'per_5');
    await until(() => !!release, 'held poll 2');
    await handleEvent(run.co, { id: 'ev_end', type: 'session.execution.succeeded', data: { sessionID: 'ses_root' } });
    expect(run.co.approvals.size).toBe(0);
    release!({ state: 'answered', decision: 'allow' });
    await settle(100);
    expect(run.replies).toEqual([]);
  } finally { await run.done(); }
});

linux('a reply that throws is counted and not tried again', async () => {
  let calls = 0;
  const run = await phoneSetup(() => ({ state: 'answered', decision: 'allow' }), async () => { calls += 1; throw new Error('PermissionNotFoundError'); });
  try {
    await run.ask();
    await until(() => run.co.replyFailures === 1, 'failure count');
    await settle(50);
    expect(calls).toBe(1);
  } finally { await run.done(); }
});

linux('the plugin cleanup aborts its waits', async () => {
  const { root, configDir, stateDir } = tempHome();
  const co = ensureCoordinator(configDir, stateDir);
  const { default: plugin } = await import('../src/opencode');
  const fake = fakeCtx();
  const ctx = fake.ctx as Record<string, any>;
  const replies: unknown[] = [];
  ctx.session.context = async () => [{ id: 'msg_1', type: 'assistant', content: [{ type: 'tool', id: 'call_1', name: 'shell', state: { input: { command: 'touch a.txt' } } }] }];
  ctx.permission = { async reply(input: unknown) { replies.push(input); } };
  let release: ((value: unknown) => void) | undefined;
  const engine = fakeEngine(process.env.XDG_RUNTIME_DIR!, (route, body) => route === '/api/agent/wait'
    ? isApprovalCheck(body) ? { wait: true } : { wait: true, requestId: REQUEST_ID } : new Promise(resolve => { release = resolve; }));
  let cleanup: Awaited<ReturnType<typeof plugin.setup>> = undefined;
  try {
    fake.setSession('ses_root', { location: { directory: '/tmp/opencode-project' }, title: 'Root' });
    cleanup = await plugin.setup(ctx);
    fake.pushEvent({ id: 'ev_s', type: 'session.execution.started', data: { sessionID: 'ses_root' } });
    await until(() => co.receivers.has('ses_root'), 'receiver');
    fake.pushEvent({ id: 'ev_a', type: 'permission.asked', location: { directory: '/tmp/opencode-project' },
      data: { id: 'per_1', sessionID: 'ses_root', action: 'shell', resources: ['touch a.txt'], source: { type: 'tool', messageID: 'msg_1', id: 'call_1' } } } as never);
    await until(() => !!release, 'held poll');
    const wait = co.approvals.get('per_1')!;
    if (typeof cleanup === 'function') await cleanup();
    cleanup = undefined;
    expect(wait.controller.signal.aborted).toBe(true);
    expect(co.approvals.size).toBe(0);
    release!({ state: 'answered', decision: 'allow' });
    await settle(100);
    expect(replies).toEqual([]);
  } finally {
    if (typeof cleanup === 'function') await cleanup();
    engine.close();
    await resetCoordinator(co);
    rmSync(root, { recursive: true });
  }
});

test('opencodeQuestion maps choice forms (1-4 fields, 1-8 options) and refuses free text, other types, hidden, and when', () => {
  const mapped = opencodeQuestion({
    id: 'frm_1', sessionID: 'ses_root', title: 'Setup',
    fields: [
      { key: 'fruit', type: 'string', title: 'Fruit', description: 'Pick a fruit', options: [{ value: 'k', label: 'Kiwi' }, { value: 'p', label: 'Plum', description: 'Purple' }], custom: false },
      { key: 'tops', type: 'multiselect', title: 'Pick toppings', options: [{ value: 's', label: 'Salt' }, { value: 'l', label: 'Lime' }], custom: true, minItems: 1, maxItems: 3 },
    ],
  });
  expect(mapped?.questions).toEqual([
    { question: 'Pick a fruit', header: 'Fruit', options: [{ label: 'Kiwi' }, { label: 'Plum', description: 'Purple' }], multiSelect: false },
    { question: 'Pick toppings', options: [{ label: 'Salt' }, { label: 'Lime' }], multiSelect: true },
  ]);
  expect(formAnswer(mapped!, { 'Pick a fruit': 'Plum', 'Pick toppings': 'Salt, Lime, Chili, hot' })).toEqual({
    fruit: 'p', tops: ['s', 'l', 'Chili, hot'],
  });
  expect(formAnswer(mapped!, { 'Pick a fruit': 'Other fruit', 'Pick toppings': 'Salt' })).toBeNull();
  const noCustomMulti = opencodeQuestion({
    id: 'frm_2', sessionID: 'ses_root', title: 'T',
    fields: [{ key: 'tops', type: 'multiselect', title: 'Toppings', options: [{ value: 's', label: 'Salt' }], custom: false }],
  })!;
  expect(formAnswer(noCustomMulti, { Toppings: 'Salt, Chili' })).toBeNull();
  expect(formAnswer(noCustomMulti, { Toppings: 'Salt' })).toEqual({ tops: ['s'] });
  for (const fields of [
    [],
    [{ key: 'name', type: 'string', title: 'Your name' }],
    [{ key: 'count', type: 'number', title: 'Count' }],
    [{ key: 'flag', type: 'boolean', title: 'Enable?' }],
    [{ key: 'ext', type: 'external', url: 'https://example.invalid' }],
    [{ key: 'a', type: 'string', title: 'A', options: [{ value: '1', label: 'One' }], hidden: true }],
    [{ key: 'a', type: 'string', title: 'A', options: [{ value: '1', label: 'One' }], when: [{ key: 'x', op: 'eq', value: '1' }] }],
    Array.from({ length: 5 }, (_, i) => ({ key: `f${i}`, type: 'string', title: `Q${i}`, options: [{ value: '1', label: 'One' }] })),
    [{ key: 'many', type: 'string', title: 'Many', options: Array.from({ length: 9 }, (_, i) => ({ value: `v${i}`, label: `L${i}` })) }],
  ]) {
    expect(opencodeQuestion({ id: 'frm_bad', sessionID: 'ses_root', title: 'Bad', fields })).toBeNull();
  }
});

test('opencodeService and replyForm read service.json for this PID and POST /api/session/:id/form/:id/reply with Basic auth', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'asb-oc-svc-'));
  const received: Array<{ path: string; auth: string | null; body: unknown }> = [];
  const srv = Bun.serve({
    hostname: '127.0.0.1', port: 0,
    async fetch(req) {
      received.push({ path: new URL(req.url).pathname, auth: req.headers.get('authorization'), body: await req.json() });
      return new Response(null, { status: 204 });
    },
  });
  try {
    const ocDir = join(dir, 'opencode');
    mkdirSync(ocDir, { recursive: true });
    const svcFile = join(ocDir, 'service.json');
    writeFileSync(svcFile, JSON.stringify({ id: 's1', version: '2.4.0', url: `http://127.0.0.1:${srv.port}`, pid: process.pid, password: 'secret-token' }));
    const svc = opencodeService({ XDG_STATE_HOME: dir }, process.pid);
    expect(svc).toEqual({ url: `http://127.0.0.1:${srv.port}`, auth: `Basic ${Buffer.from('opencode:secret-token').toString('base64')}` });
    const winDir = join(dir, '.local', 'state', 'opencode');
    mkdirSync(winDir, { recursive: true });
    writeFileSync(join(winDir, 'service.json'), readFileSync(svcFile));
    expect(opencodeService({ USERPROFILE: dir }, process.pid, 'win32')).toEqual(svc);
    expect(opencodeService({ USERPROFILE: join(dir, 'no-service'), XDG_STATE_HOME: dir }, process.pid, 'win32')).toEqual(svc);
    expect(await replyForm('ses_root', 'frm_1', { fruit: 'p' }, svc)).toBe(true);
    expect(received).toEqual([{ path: '/api/session/ses_root/form/frm_1/reply', auth: svc!.auth, body: { answer: { fruit: 'p' } } }]);
    expect(opencodeService({ XDG_STATE_HOME: dir }, process.pid + 1)).toBeNull();
    writeFileSync(svcFile, JSON.stringify({ id: 's1', version: '2.4.0', url: 'http://example.invalid:49374', pid: process.pid, password: 'secret' }));
    expect(opencodeService({ XDG_STATE_HOME: dir }, process.pid)).toBeNull();
  } finally { srv.stop(true); rmSync(dir, { recursive: true, force: true }); }
});

linux('form.created opens a phone question wait, replies on answer, and stops on form.replied and form.cancelled', async () => {
  const formReplies: unknown[] = [];
  const run = await phoneSetup(() => ({ state: 'answered', answers: { 'Pick a fruit': 'Plum' } }));
  (run.instance.ctx as Record<string, any>).session.form = { async reply(input: unknown) { formReplies.push(input); } };
  const form = (id: string, sessionID = 'ses_root') => ({
    id, sessionID, title: 'Fruit',
    fields: [{ key: 'fruit', type: 'string', title: 'Pick a fruit', options: [{ value: 'k', label: 'Kiwi' }, { value: 'p', label: 'Plum' }] }],
  });
  try {
    await handleEvent(run.co, { id: 'ev_f1', type: 'form.created', location: { directory: '/tmp/opencode-project' }, data: { form: form('frm_1', 'ses_kid') } });
    await until(() => formReplies.length === 1, 'form reply');
    expect(formReplies).toEqual([{ sessionID: 'ses_kid', formID: 'frm_1', answer: { fruit: 'p' } }]);
    expect(run.engine.calls[0]!.body).toEqual({
      provider: 'opencode', sessionKey: 'ses_root',
      question: { questions: [{ question: 'Pick a fruit', options: [{ label: 'Kiwi' }, { label: 'Plum' }], multiSelect: false }] },
    });
  } finally { await run.done(); }

  let release: ((value: unknown) => void) | undefined;
  const held = await phoneSetup(() => new Promise(resolve => { release = resolve; }));
  const heldReplies: unknown[] = [];
  (held.instance.ctx as Record<string, any>).session.form = { async reply(input: unknown) { heldReplies.push(input); } };
  try {
    for (const stopEvent of ['form.replied', 'form.cancelled'] as const) {
      release = undefined;
      const fid = `frm_${stopEvent}`;
      await handleEvent(held.co, { id: `ev_c_${fid}`, type: 'form.created', location: { directory: '/tmp/opencode-project' }, data: { form: form(fid) } });
      await until(() => !!release, `held ${stopEvent}`);
      await handleEvent(held.co, { id: `ev_s_${fid}`, type: stopEvent, data: { id: fid, sessionID: 'ses_root' } });
      expect(held.co.approvals.size).toBe(0);
      release!({ state: 'answered', answers: { 'Pick a fruit': 'Plum' } });
      await settle(50);
      expect(heldReplies).toEqual([]);
    }
  } finally { await held.done(); }
});
