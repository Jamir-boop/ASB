import { test, expect } from 'bun:test';
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { PassThrough } from 'node:stream';
import { encode, readLines, type ToExtension, type ToHost } from '../src/pi-protocol';
import { modeFromRules, opencodeBridgeId, sessionPermissions } from '../src/opencode-host';
import plugin, { opencodeApproval, opencodeQuestion, formAnswer, opencodeService, replyForm, permissionReply, ensureCoordinator, registerSession, unregister, handleEvent, expireIdle, appVersionOk, CAP, START_LIMIT, START_WINDOW_MS, IDLE_MS } from '../src/opencode';
import { until } from './until';

const FOLDER_HERE = '/work/here';
type Event = { id: string; type: string; data: Record<string, unknown>; location?: { directory?: string } };
type Tool = { name: string; execute: (input: unknown, toolCtx: { sessionID?: string }) => Promise<{ content: unknown }> };

function fakeCtx(directory = FOLDER_HERE) {
  const sessions = new Map<string, Record<string, unknown>>();
  const tools = new Map<string, Tool>();
  const events: Event[] = [];
  let wake: (() => void) | undefined;
  const ctx = {
    app: { version: '2.1.2' },
    location: { directory },
    session: {
      async list() { return [...sessions.values()]; },
      async get(input: { sessionID: string }) { return sessions.get(input.sessionID); },
      async synthetic(_input: { sessionID: string; text: string; delivery: string }): Promise<unknown> { return { id: 'inb_1' }; },
      async context(): Promise<unknown> { return [{ id: 'msg_old', type: 'user', text: 'human earlier' }]; },
    } as Record<string, any>,
    agent: { async list() { return [{ permissions: [{ action: '*', resource: '*', effect: 'allow' }] }]; } },
    permission: undefined as undefined | { reply(input: unknown): Promise<unknown> },
    event: {
      // R3: the real API takes options and returns an async iterable of { id, type, data }.
      async *subscribe({ signal }: { signal: AbortSignal }) {
        while (true) {
          while (!signal.aborted && !events.length) {
            await new Promise<void>(done => { wake = done; signal.addEventListener('abort', () => done(), { once: true }); });
          }
          if (signal.aborted) return;
          yield events.shift()!;
        }
      },
    },
    tool: { transform(change: (editor: unknown) => void) { change({ namespace() {}, add(tool: Tool) { tools.set(tool.name, tool); } }); } },
  };
  return { ctx, sessions, tools,
    setSession(id: string, row: Record<string, unknown> = {}) {
      const session = { id, location: { directory }, title: id, ...row };
      sessions.set(id, session);
      return session;
    },
    pushEvent(type: string, data: Record<string, unknown>, id = crypto.randomUUID() as string) {
      events.push({ id, type, data, location: { directory } });
      wake?.();
    } };
}

// A stand-in sidecar: what the plugin writes, and a way to answer as the asb program. It ends at a shutdown.
function fakeHelper(world: World) {
  let isEnded = false;
  const end = () => { if (!isEnded) { isEnded = true; helper.isRunning = false; child.emit('exit', 0); } };
  const child = Object.assign(new EventEmitter(), { stdin: new PassThrough(), stdout: new PassThrough(), unref() {},
    kill() { helper.isKilled = true; end(); } });
  const helper = { toHost: [] as ToHost[], isRunning: true, isKilled: false, end, session: '',
    reply(message: ToExtension) { child.stdout.write(encode(message)); },
    of<T extends ToHost['t']>(kind: T) { return helper.toHost.filter((message): message is Extract<ToHost, { t: T }> => message.t === kind); } };
  readLines<ToHost>(child.stdin, message => {
    helper.toHost.push(message);
    if (message.t === 'hello') {
      helper.session = message.sessionId;
      const reason = world.startReason(helper);
      if (reason !== null) helper.reply({ t: 'status', receiver: !reason, reason });
    }
    if (message.t === 'call') void Promise.resolve(world.answer(message.tool, message.args, helper))
      .then(value => { if (value !== undefined) helper.reply({ t: 'result', id: message.id, ok: true, text: JSON.stringify(value) }); });
    if (message.t === 'shutdown' && !world.hangs) end();
  });
  return { child, helper };
}
type Helper = ReturnType<typeof fakeHelper>['helper'];

type World = {
  // The reason of a receiver that does not start, '' for one that starts, and null for no answer.
  startReason: (helper: Helper) => string | null;
  answer: (tool: string, args: unknown, helper: Helper) => unknown;
  hangs: boolean;
};
const QUIET = { heldCount: 0, idleRequests: [] };

// A plugin folder and a coordinator whose sidecars are stand-ins.
function setup(options: Partial<World> = {}) {
  const folder = mkdtempSync(join(tmpdir(), 'asb-opencode-'));
  const stateDir = join(folder, 'state');
  mkdirSync(stateDir);
  writeFileSync(join(folder, 'asb-bridge.json'), JSON.stringify({ stateDir, program: process.execPath }));
  const world: World = { startReason: () => '', answer: tool => tool === 'status' ? QUIET : undefined, hangs: false, ...options };
  const helpers: Helper[] = [];
  const spawned: unknown[][] = [];
  const co = ensureCoordinator(folder, ((...args: unknown[]) => {
    const { child, helper } = fakeHelper(world);
    helpers.push(helper);
    spawned.push(args);
    return child;
  }) as never);
  const fake = fakeCtx();
  const addInstance = (ctx: typeof fake.ctx) => {
    const instance = { ctx, directory: ctx.location.directory, disposers: [] };
    co.instances.set(instance.directory, instance);
    return instance;
  };
  return { co, world, folder, stateDir, helpers, spawned, fake, addInstance,
    running: () => helpers.filter(helper => helper.isRunning),
    of: (session: string) => helpers.findLast(helper => helper.session === session)!,
    event: (type: string, data: Record<string, unknown>, directory: string | undefined = FOLDER_HERE) =>
      handleEvent(co, { id: crypto.randomUUID(), type, data, location: { directory } }),
    async done() {
      world.hangs = false;
      co.instances.clear();
      await Promise.all([...co.receivers.keys()].map(id => unregister(co, id)));
      delete (globalThis as Record<symbol, unknown>)[Symbol.for('asb.bridge.opencode.helper')];
      rmSync(folder, { recursive: true, force: true });
    } };
}

const states = (helper: Helper) => helper.of('state').map(message => message.state);

test('the bridge ID of a session never changes', () => {
  expect(opencodeBridgeId('ses_asbTestOpenCode01')).toBe('18284f68-b2c6-5cca-8fb7-12d5973743f9');
});

test.each([
  ['default build agent', [
    { action: '*', resource: '*', effect: 'allow' },
    { action: 'read', resource: '*.env', effect: 'ask' },
    { action: 'question', resource: '*', effect: 'allow' },
  ], 'bypass'],
  ['plan agent denies edit', [{ action: '*', resource: '*', effect: 'allow' }, { action: 'edit', resource: '*', effect: 'deny' }], 'unknown'],
  ['shell asks', [{ action: '*', resource: '*', effect: 'allow' }, { action: 'shell', resource: '*', effect: 'ask' }], 'prompting'],
  ['the older names of the fields', [{ action: 'shell', pattern: '*', permission: 'ask' }, { action: 'edit', pattern: '*', permission: 'allow' }], 'prompting'],
  ['no rules', undefined, 'unknown'],
] as const)('modeFromRules reads OpenCode rules: %s', (_name, rules, expected) => {
  expect(modeFromRules(rules)).toBe(expected);
});

test('the mode comes from the agent of the session and then its own rules', async () => {
  // OpenCode 2.1.4 shapes: the default agent is listed first, and session.agent is the agent id.
  const agents = [
    { id: 'build', name: 'Build', permissions: [{ action: '*', resource: '*', effect: 'allow' }] },
    { id: 'plan', name: 'Plan', permissions: [{ action: '*', resource: '*', effect: 'allow' }, { action: 'edit', resource: '*', effect: 'ask' }] },
  ];
  const mode = async (session: Record<string, unknown>) => modeFromRules(await sessionPermissions({
    session: { async get() { return { data: { id: 'ses_agent', ...session } }; } }, agent: { async list() { return agents; } } }, 'ses_agent'));
  expect(await mode({ agent: 'plan' })).toBe('prompting');
  expect(await mode({ agent: 'build', permissions: [{ action: 'edit', resource: '*', effect: 'ask' }] })).toBe('prompting');
  expect(await mode({ agent: 'missing' })).toBe('unknown');
  expect(await mode({})).toBe('bypass');
});

test('a turn registers a session, a rename and the turn end reach its sidecar, and archive and delete end it', async () => {
  const t = setup();
  const { fake, co } = t;
  try {
    const old = { time: { updated: Date.now() - START_WINDOW_MS - 1000 } };
    fake.setSession('ses_exec', old);
    fake.setSession('ses_child', { ...old, parentID: 'ses_exec' });
    fake.setSession('ses_fresh', old);
    const cleanup = await plugin.setup(fake.ctx);
    fake.pushEvent('session.created', { sessionID: 'ses_fresh' });
    fake.pushEvent('session.execution.started', { sessionID: 'ses_child' });
    fake.pushEvent('session.execution.started', { sessionID: 'ses_exec' }, 'the start');
    await until(() => co.receivers.get('ses_exec')?.registered, 'register on execution.started');
    // Neither a new chat nor a subagent has a sidecar.
    expect(t.helpers.map(helper => helper.session)).toEqual(['ses_exec']);
    const helper = t.of('ses_exec');
    expect(t.spawned[0]!.slice(0, 2)).toEqual([process.execPath, [join(t.folder, 'opencode-host.js')]]);
    expect((t.spawned[0]![2] as { windowsHide: boolean }).windowsHide).toBe(true);
    expect(helper.toHost[0]).toEqual({ t: 'hello', sessionId: 'ses_exec', cwd: FOLDER_HERE, title: 'ses_exec', pid: process.pid });
    await until(() => helper.of('state').some(state => state.mode === 'bypass'), 'the mode');
    // The first state comes with the hello: no agent gets an idle notice while the turn runs.
    expect(new Set(states(helper))).toEqual(new Set(['working']));

    fake.pushEvent('session.renamed', { sessionID: 'ses_exec', title: 'Renamed Task' });
    await until(() => helper.of('state').some(state => state.title === 'Renamed Task'), 'rename');
    fake.pushEvent('session.execution.succeeded', { sessionID: 'ses_exec' });
    await until(() => states(helper).at(-1) === 'idle', 'the turn end');
    fake.pushEvent('session.archived', { sessionID: 'ses_exec' });
    await until(() => !co.receivers.has('ses_exec'), 'archive');
    expect(helper.isRunning).toBe(false);

    // A second stream gives the same event again.
    fake.pushEvent('session.execution.started', { sessionID: 'ses_exec' }, 'the start');
    fake.pushEvent('session.execution.started', { sessionID: 'ses_fresh' });
    await until(() => co.receivers.get('ses_fresh')?.registered, 'register fresh');
    expect(co.receivers.has('ses_exec')).toBe(false);
    const file = join(t.stateDir, `${opencodeBridgeId('ses_fresh')}.sqlite`);
    writeFileSync(file, '');
    fake.pushEvent('session.deleted', { sessionID: 'ses_fresh' });
    await until(() => !existsSync(file), 'delete');
    expect(t.running()).toEqual([]);
    await cleanup?.();
  } finally { await t.done(); }
});

test('an event that no branch handles makes no request to OpenCode', async () => {
  const t = setup();
  try {
    let gets = 0;
    t.fake.ctx.session.get = async () => { gets++; };
    t.addInstance(t.fake.ctx);
    // OpenCode 2.1.4 streams these during a turn.
    for (const type of ['session.text.delta', 'session.tool.started', 'session.step.started']) await t.event(type, { sessionID: 'ses_stream' });
    expect({ gets, seen: t.co.seen.size }).toEqual({ gets: 0, seen: 0 });
  } finally { await t.done(); }
});

test('the cleanup of a folder waits for a start, ends each sidecar of the folder, and no other one', async () => {
  const t = setup();
  const other = fakeCtx('/work/there');
  try {
    other.setSession('ses_there', { time: { updated: Date.now() } });
    t.fake.setSession('ses_here', { time: { updated: Date.now() } });
    const cleanupThere = await plugin.setup(other.ctx);
    const cleanupHere = await plugin.setup(t.fake.ctx);
    expect(t.running().map(helper => helper.session).sort()).toEqual(['ses_here', 'ses_there']);
    let start: (() => void) | undefined;
    t.world.startReason = helper => { start = () => helper.reply({ t: 'status', receiver: true, reason: '' }); return null; };
    const pending = registerSession(t.co, t.co.instances.get(FOLDER_HERE)!, t.fake.setSession('ses_late') as never);
    await until(() => start, 'hello');
    const cleanup = cleanupHere?.();
    start!();
    await cleanup;
    expect(await pending).toBeUndefined();
    expect(t.running().map(helper => helper.session)).toEqual(['ses_there']);
    // An event after the cleanup starts nothing.
    t.fake.pushEvent('session.execution.started', { sessionID: 'ses_here' });
    await cleanupThere?.();
    expect([t.running(), t.co.receivers.size]).toEqual([[], 0]);
  } finally { await t.done(); }
});

test('a sidecar that does not end in time is killed, and only then its session gets a new one', async () => {
  const t = setup({ hangs: true });
  try {
    const instance = t.addInstance(t.fake.ctx);
    const session = t.fake.setSession('ses_hang') as never;
    await registerSession(t.co, instance, session);
    const ending = unregister(t.co, 'ses_hang');
    const next = registerSession(t.co, instance, session);
    await ending;
    expect(t.helpers[0]!.isKilled).toBe(true);
    expect((await next)?.registered).toBe(true);
    expect(t.running()).toEqual([t.helpers[1]!]);
  } finally { await t.done(); }
}, 15_000);

test('two registrations of a session share one sidecar', async () => {
  const t = setup();
  try {
    const instance = t.addInstance(t.fake.ctx);
    const session = t.fake.setSession('ses_race') as never;
    const [first, second] = await Promise.all([registerSession(t.co, instance, session), registerSession(t.co, instance, session)]);
    expect(first).toBe(second);
    expect(first?.registered).toBe(true);
    expect(await registerSession(t.co, instance, session)).toBe(first);
    expect(t.helpers).toHaveLength(1);
  } finally { await t.done(); }
});

test('a sidecar that dies starts again once at once, with the open requests of the session', async () => {
  const t = setup({ answer: (tool) => tool === 'phone_check' ? true : undefined });
  try {
    const instance = t.addInstance(t.fake.ctx);
    await registerSession(t.co, instance, t.fake.setSession('ses_dead') as never);
    await t.event('permission.asked', { id: 'per_1', sessionID: 'ses_dead', action: 'webfetch', resources: ['https://example.com'] });
    await until(() => t.helpers[0]!.of('call').some(call => call.tool === 'phone_approval'), 'the card');
    t.helpers[0]!.end();
    await until(() => t.co.receivers.get('ses_dead')?.registered && t.helpers.length === 2, 'the second sidecar');
    // The card of the first sidecar is gone from the phone, so the second one shows it again.
    await until(() => t.helpers[1]!.of('call').some(call => call.tool === 'phone_approval'), 'the card again');
    expect(t.helpers[1]!.of('waits').at(-1)?.approvals).toBe(1);
    t.helpers[1]!.end();
    await until(() => !t.co.receivers.get('ses_dead')!.registered, 'the second end');
    await Bun.sleep(50);
    expect(t.helpers).toHaveLength(2);
    // The next turn does not wait.
    await t.event('session.execution.started', { sessionID: 'ses_dead' });
    expect(t.co.receivers.get('ses_dead')?.registered).toBe(true);
  } finally { await t.done(); }
});

test('a session whose receiver does not start gives the reason, and the next tool call starts a new sidecar', async () => {
  const t = setup({ startReason: () => 'Receiver is already starting or running' });
  const status = async () => JSON.parse(String((await t.fake.tools.get('status')!.execute({}, { sessionID: 'ses_twice' })).content));
  try {
    t.fake.setSession('ses_twice');
    await plugin.setup(t.fake.ctx);
    expect(await status()).toEqual({ openCodeSessionId: 'ses_twice', registered: false, reason: 'Receiver is already starting or running' });
    t.world.startReason = () => '';
    expect(await status()).toEqual(QUIET);
    expect(t.running()).toEqual([t.helpers[1]!]);
    // An install of an older ASB wrote no program.
    await unregister(t.co, 'ses_twice');
    writeFileSync(join(t.folder, 'asb-bridge.json'), '{}');
    expect((await status()).reason).toContain('Run asb bridge install --opencode');
    await expect(t.fake.tools.get('send_message')!.execute({ text: 'x' }, { sessionID: 'ses_twice' })).rejects.toThrow('asb bridge install');
  } finally { await t.done(); }
});

test('a tool call registers its session in the folder of the session, a subagent uses its root, and a failed call throws its text', async () => {
  const t = setup({ answer: (tool, _args, helper) => tool === 'list_sessions' ? [helper.session] : undefined });
  const there = fakeCtx('/work/there');
  try {
    await plugin.setup(t.fake.ctx);
    await plugin.setup(there.ctx);
    there.setSession('ses_root');
    there.setSession('ses_sub', { parentID: 'ses_root' });
    const call = (name: string, input: unknown) => there.tools.get(name)!.execute(input, { sessionID: 'ses_sub' });
    expect(await call('list_sessions', { nameContains: 'x' })).toEqual({ content: '["ses_root"]' });
    expect([...t.co.receivers.keys()]).toEqual(['ses_root']);
    expect(t.of('ses_root').of('hello')[0]!.cwd).toBe('/work/there');
    expect(t.of('ses_root').of('call')[0]).toMatchObject({ tool: 'list_sessions', args: { nameContains: 'x' } });

    const failed = call('send_message', { text: 'hi' });
    const sent = await until(() => t.of('ses_root').of('call').find(message => message.tool === 'send_message'), 'send');
    t.of('ses_root').reply({ t: 'result', id: sent.id, ok: false, text: 'Give exactly one of sessionId or reference.' });
    await expect(failed).rejects.toThrow('Give exactly one of sessionId or reference.');
    // The sidecar ends in a send: the message can be out, so the model may not send it again without a look.
    const lost = call('send_message', { text: 'hi' });
    await until(() => t.of('ses_root').of('call').length === 3, 'the second send');
    t.of('ses_root').end();
    await expect(lost).rejects.toThrow('Check status before you send again.');
  } finally { await t.done(); }
});

test('the plugin start registers the newest sessions of the last 24 hours up to its limit', async () => {
  const t = setup();
  try {
    const now = Date.now();
    for (let i = 0; i < START_LIMIT + 4; i++) t.fake.setSession(`ses_start_${i}`, { time: { updated: now - i * 1000 } });
    t.fake.setSession('ses_stale', { time: { updated: now - START_WINDOW_MS - 1000 } });
    const list = [...t.fake.sessions.values()].reverse();
    t.fake.ctx.session.list = async () => list;
    await plugin.setup(t.fake.ctx);
    expect([...t.co.receivers.keys()].sort()).toEqual(Array.from({ length: START_LIMIT }, (_, i) => `ses_start_${i}`).sort());
  } finally { await t.done(); }
});

test('at the limit, the oldest session goes that has no turn, no held message, and no agent that waits for it', async () => {
  const busy: Record<string, unknown> = { ses_cap_1: { heldCount: 1, idleRequests: [] }, ses_cap_2: { heldCount: 0, idleRequests: [{ status: 'waiting' }] },
    ses_cap_3: { heldCount: 0, idleRequests: [{ status: 'sent' }] } };
  const t = setup({ answer: (tool, _args, helper) => tool === 'status' ? busy[helper.session] ?? QUIET : undefined });
  try {
    const instance = t.addInstance(t.fake.ctx);
    const register = (id: string) => registerSession(t.co, instance, t.fake.setSession(id) as never);
    for (let i = 0; i < CAP; i++) (await register(`ses_cap_${i}`))!.lastActivity = Date.now() - (CAP - i) * 1000;
    t.co.running.add('ses_cap_0');
    expect((await register('ses_extra'))?.registered).toBe(true);
    const isThere = (ids: string[]) => ids.map(id => t.co.receivers.has(id));
    expect(isThere(['ses_cap_0', 'ses_cap_1', 'ses_cap_2', 'ses_cap_3', 'ses_cap_4', 'ses_extra'])).toEqual([true, true, true, false, true, true]);
    expect(t.running()).toHaveLength(CAP);
    // Nothing can go.
    for (const id of t.co.receivers.keys()) t.co.running.add(id);
    expect(await register('ses_limited')).toBeUndefined();
    expect(t.co.receivers.has('ses_limited')).toBe(false);
  } finally { await t.done(); }
});

test('after 12 hours without activity a quiet session ends, and a running, a waited-on, and a recent one stay', async () => {
  const t = setup({ answer: (tool, _args, helper) => tool !== 'status' ? undefined
    : helper.session === 'ses_waiting' ? { heldCount: 0, idleRequests: [{ status: 'waiting' }] } : QUIET });
  try {
    const instance = t.addInstance(t.fake.ctx);
    for (const id of ['ses_quiet', 'ses_running', 'ses_waiting', 'ses_recent']) {
      (await registerSession(t.co, instance, t.fake.setSession(id) as never))!.lastActivity = Date.now() - IDLE_MS - 1000;
    }
    t.co.receivers.get('ses_recent')!.lastActivity = Date.now() - IDLE_MS + 60_000;
    t.co.running.add('ses_running');
    // The function of the hourly timer.
    await expireIdle(t.co);
    expect([...t.co.receivers.keys()]).toEqual(['ses_running', 'ses_waiting', 'ses_recent']);
  } finally { await t.done(); }
});

test('a peer message is a synthetic input and a phone message a user prompt; each delivery goes in once and gets its outcome', async () => {
  const t = setup();
  const { session } = t.fake.ctx;
  const inputs: Array<Record<string, unknown>> = [];
  let result: unknown = undefined;
  session.synthetic = async (input: Record<string, unknown>) => { inputs.push(input); return { data: { id: 'msg_native' } }; };
  try {
    await registerSession(t.co, t.addInstance(t.fake.ctx), t.fake.setSession('ses_in') as never);
    const helper = t.of('ses_in');
    const deliver = async (kind: 'peer' | 'phone' | 'connector', id: string) => {
      const count = helper.toHost.length;
      helper.reply({ t: 'deliver', id, kind, text: `text of ${id}` });
      await until(() => helper.toHost.length > count, `the answer to ${id}`);
      return helper.toHost.at(-1);
    };
    const delivered = { t: 'delivered', id: 'm-1', nativeId: 'msg_native' };
    expect([await deliver('peer', 'm-1'), await deliver('peer', 'm-1')]).toEqual([delivered, delivered] as never);
    expect(inputs).toEqual([{ sessionID: 'ses_in', text: 'text of m-1', delivery: 'steer' }]);
    // An OpenCode without prompts: nothing went in, so the sender can know it.
    expect(await deliver('phone', 'm-2')).toMatchObject({ t: 'refused', id: 'm-2' });
    session.prompt = async (input: Record<string, unknown>) => { inputs.push(input); return result ?? { id: input.id, type: 'user' }; };
    expect(await deliver('connector', 'm-3')).toEqual({ t: 'delivered', id: 'm-3', nativeId: 'msg_asbm3' });
    expect(inputs[1]).toEqual({ sessionID: 'ses_in', id: 'msg_asbm3', text: 'text of m-3', delivery: 'steer' });
    // An answer for another message, or an error: the message can be in the session.
    result = { id: 'msg_other', type: 'user' };
    expect(await deliver('phone', 'm-4')).toEqual({ t: 'failed', id: 'm-4' });
    session.synthetic = async () => { throw new Error('gone'); };
    expect(await deliver('peer', 'm-5')).toEqual({ t: 'failed', id: 'm-5' });
  } finally { await t.done(); }
});

test('the sidecar knows the last input: from the context before the first send, then from each input that is no delivery', async () => {
  const t = setup({ answer: tool => tool === 'send_message' ? 'sent' : undefined });
  try {
    t.fake.ctx.session.context = async () => ({ data: [{ id: 'msg_u', type: 'user' }, { id: 'msg_s', type: 'synthetic' }, { id: 'msg_a', type: 'assistant' }] });
    t.fake.setSession('ses_input');
    await plugin.setup(t.fake.ctx);
    const send = () => t.fake.tools.get('send_message')!.execute({ text: 'x' }, { sessionID: 'ses_input' });
    await send();
    const helper = t.of('ses_input');
    const order = () => helper.toHost.filter(message => message.t === 'human' || message.t === 'call').map(message => message.t === 'human' ? message.id : 'send');
    expect(order()).toEqual(['msg_s', 'send']);
    helper.reply({ t: 'deliver', id: 'm1', kind: 'peer', text: 'hello' });
    await until(() => helper.of('delivered').length, 'delivered');
    // OpenCode reports the delivery as a user input too. Real shape: item.payload.text, id on data.inboxID (2.1.2 probe).
    const enqueued = (inboxID: string) => t.event('session.inbox.enqueued', { sessionID: 'ses_input', inboxID, item: { type: 'user', payload: { text: 'x' }, delivery: 'steer' } });
    await enqueued('inb_1');
    await send();
    await enqueued('msg_h');
    await send();
    expect(order()).toEqual(['msg_s', 'send', 'send', 'msg_h', 'send']);
  } finally { await t.done(); }
});

test('the version gate lets a Rune dev version pass and every other version compares as before', () => {
  expect(appVersionOk('0.0.0-dev-1367')).toBe(true);
  expect(appVersionOk('2.1.1')).toBe(false);
  expect(appVersionOk('2.1.2')).toBe(true);
  expect(appVersionOk('2.4.2')).toBe(true);
  expect(appVersionOk('0.0.0')).toBe(false);
  expect(appVersionOk('0.0.0-dev-')).toBe(false);
  expect(appVersionOk('0.0.0-dev-1a')).toBe(false);
});

test('the setup does nothing in an app that lacks a needed function', async () => {
  const t = setup();
  try {
    t.fake.ctx.app.version = '0.0.0-dev-1367';
    const cleanup = await plugin.setup(t.fake.ctx);
    expect(typeof cleanup).toBe('function');
    await cleanup?.();
    expect(await plugin.setup({ app: { version: '0.0.0-dev-1367' } })).toBeUndefined();
  } finally { await t.done(); }
});

test('permission and form requests open and close waits, a subagent request waits in its root, and the turn end clears them', async () => {
  const t = setup();
  try {
    t.addInstance(t.fake.ctx);
    t.fake.setSession('ses_wait');
    t.fake.setSession('ses_child', { parentID: 'ses_wait' });
    await t.event('session.execution.started', { sessionID: 'ses_wait' });
    const helper = t.of('ses_wait');
    const waits = () => { const { approvals, questions, approvalAt, questionAt } = helper.of('waits').at(-1)!; return [approvals, questions, Boolean(approvalAt), Boolean(questionAt)]; };
    // OpenCode 2.3 shapes: permission.asked { id, sessionID }, form.created { form: { id, sessionID } }.
    await t.event('permission.asked', { id: 'per_1', sessionID: 'ses_wait', action: 'shell' });
    await t.event('permission.asked', { id: 'per_2', sessionID: 'ses_child', action: 'edit' });
    await t.event('form.created', { form: { id: 'frm_1', sessionID: 'ses_wait', title: 'Pick' } });
    expect(waits()).toEqual([2, 1, true, true]);
    // A reply to an unknown request changes nothing.
    await t.event('permission.replied', { sessionID: 'ses_wait', requestID: 'per_9', reply: 'once' });
    expect(waits()).toEqual([2, 1, true, true]);
    await t.event('permission.replied', { sessionID: 'ses_wait', requestID: 'per_1', reply: 'once' });
    await t.event('form.replied', { id: 'frm_1', sessionID: 'ses_wait', answer: {} });
    expect(waits()).toEqual([1, 0, true, false]);
    await t.event('form.created', { form: { id: 'frm_2', sessionID: 'ses_wait' } });
    expect(waits()).toEqual([1, 1, true, true]);
    await t.event('form.cancelled', { id: 'frm_2', sessionID: 'ses_wait' });
    expect(waits()).toEqual([1, 0, true, false]);
    await t.event('session.execution.succeeded', { sessionID: 'ses_wait' });
    expect(waits()).toEqual([0, 0, false, false]);
  } finally { await t.done(); }
});

const askData = (extra: Record<string, unknown> = {}) => ({ id: 'per_1', sessionID: 'ses_a', action: 'shell', resources: ['touch a.txt'],
  save: ['touch *'], source: { type: 'tool', messageID: 'msg_1', id: 'call_1' }, ...extra });
const shellPart = (input: Record<string, unknown>) => ({ name: 'shell', input });
const FOLDER = '/work/project';

test('the shell card shows the tool input command and its folder, and handles non-shell actions without dropping', () => {
  expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt' }), FOLDER, false)).toEqual({ kind: 'tool', title: 'Allow a shell command?',
    display: [{ label: 'Command', text: 'touch a.txt', mono: true }, { label: 'Folder', text: FOLDER, mono: true }], note: true, allowAlwaysLabel: 'Always allow' });
  // With no pattern to save, OpenCode has nothing to allow always.
  for (const save of [[], undefined]) expect(opencodeApproval(askData({ save }), shellPart({ command: 'touch a.txt' }), FOLDER, false)).not.toHaveProperty('allowAlwaysLabel');
  // A compound command: the resources are its parts, the card has the full line.
  expect(opencodeApproval(askData({ resources: ['echo one', 'echo two'] }), shellPart({ command: 'echo one && echo two' }), FOLDER, false)?.display[0])
    .toEqual({ label: 'Command', text: 'echo one && echo two', mono: true });
  // The tool's own work folder wins; a workdir that is not a string does not.
  expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt', workdir: 'sub' }), FOLDER, false)?.display[1]!.text).toBe('sub');
  expect(opencodeApproval(askData(), shellPart({ command: 'touch a.txt', workdir: 5 }), FOLDER, false)?.display[1]!.text).toBe(FOLDER);
  // Non-shell actions like webfetch get a card instead of being silently dropped.
  expect(opencodeApproval(askData({ action: 'webfetch', resources: ['https://example.com'] }), null, FOLDER, false)).toEqual({
    kind: 'tool', title: 'Allow webfetch?', display: [{ label: 'Target', text: 'https://example.com', mono: true }], note: true, allowAlwaysLabel: 'Always allow',
  });
});

test('the file card shows the absolute path and sizes only', () => {
  const edit = (path: string) => askData({ action: 'edit', resources: [path], metadata: { files: [{ file: path, patch: '+secret text', status: 'added' }] } });
  const directory = resolve(FOLDER);
  const file = join(directory, 'b.txt');
  const relative = opencodeApproval(edit('b.txt'), { name: 'write', input: { path: 'b.txt', content: 'test\n' } }, directory, false);
  expect(relative).toEqual({ kind: 'tool', title: 'Allow a file change?', display: [{ label: 'File', text: file, mono: true },
    { label: 'Size', text: '5 characters', mono: false }], note: true, allowAlwaysLabel: 'Always allow' });
  expect(opencodeApproval(edit('b.txt'), { name: 'write', input: { path: file, content: 'test\n' } }, directory, false)).toEqual(relative);
  const outside = resolve(directory, '../b.txt');
  expect(opencodeApproval(edit(outside), { name: 'write', input: { path: '../b.txt', content: '' } }, directory, false)?.display[0]?.text).toBe(outside);
  expect(JSON.stringify(relative)).not.toContain('test');
  expect(JSON.stringify(relative)).not.toContain('secret');
  const absolute = opencodeApproval(edit('/work/b.txt'), { name: 'edit', input: { path: '/work/b.txt', oldString: 'old', newString: 'newer' } }, FOLDER, true);
  expect(absolute).toEqual({ kind: 'tool', title: 'Allow a file change for a subagent?', display: [{ label: 'File', text: resolve('/work/b.txt'), mono: true },
    { label: 'Size', text: '3 to 5 characters', mono: false }], note: true, allowAlwaysLabel: 'Always allow' });
  expect(JSON.stringify(absolute)).not.toContain('newer');
});

test('the file card normalizes an absolute path with a parent segment', () => {
  const directory = resolve(FOLDER);
  const path = `${directory}/sub/../b.txt`;
  const approval = opencodeApproval(askData({ action: 'edit', resources: [path] }),
    { name: 'write', input: { path, content: '' } }, directory, false);
  expect(approval?.display[0]).toEqual({ label: 'File', text: join(directory, 'b.txt'), mono: true });
});

test('the reply is once or always for the matching allow decision, and reject with a clean message for deny', () => {
  expect(permissionReply('ses_a', 'per_1', { decision: 'allow' })).toEqual({ sessionID: 'ses_a', requestID: 'per_1', decision: 'once' });
  expect(permissionReply('ses_a', 'per_1', { decision: 'allow_always' })).toEqual({ sessionID: 'ses_a', requestID: 'per_1', decision: 'always' });
  expect(permissionReply('ses_a', 'per_1', { decision: 'deny' })).toEqual({ sessionID: 'ses_a', requestID: 'per_1', decision: 'reject', message: 'Denied.' });
  expect(permissionReply('ses_a', 'per_1', { decision: 'deny', note: 'Use b.txt.' }))
    .toEqual({ sessionID: 'ses_a', requestID: 'per_1', decision: 'reject', message: 'Use b.txt.' });
});

// A registered root session `ses_root` with its child `ses_kid`, a context with the tool part, and recorded replies. `answer` gives the answer
// of the phone user, and `check` tells if the engine can hold a request.
async function phoneSetup(answer: (tool: string) => unknown, check = () => true) {
  const calls: Array<{ tool: string; args: any; session: string }> = [];
  const t = setup({ answer(tool, args, helper) {
    if (tool === 'status') return QUIET;
    calls.push({ tool, args, session: helper.session });
    return tool === 'phone_check' ? check() : answer(tool);
  } });
  const replies: unknown[] = [];
  t.fake.ctx.session.context = async ({ sessionID }: { sessionID: string }) => ({ data: [{ id: 'msg_1', type: 'assistant', content: [
    { type: 'reasoning', text: 'x' }, { type: 'tool', id: 'call_1', name: 'shell', executed: false, state: { status: 'running', input: { command: `touch ${sessionID}.txt` } } }] }] });
  t.fake.ctx.permission = { async reply(input: unknown) { replies.push(input); return {}; } };
  t.addInstance(t.fake.ctx);
  t.fake.setSession('ses_root');
  t.fake.setSession('ses_kid', { parentID: 'ses_root' });
  await t.event('session.execution.started', { sessionID: 'ses_root' });
  const ask = (sessionID = 'ses_root', requestID = 'per_1', directory?: string) => t.event('permission.asked', { id: requestID, sessionID, action: 'shell',
    resources: [`touch ${sessionID}.txt`], save: ['touch *'], source: { type: 'tool', messageID: 'msg_1', id: 'call_1' } }, directory);
  return { ...t, calls, replies, ask, cancels: () => t.helpers.flatMap(helper => helper.of('cancel')).length };
}

test('a phone allow replies once and a deny rejects with the note; the card is exact', async () => {
  for (const [answer, expected] of [
    [{ decision: 'allow' }, { sessionID: 'ses_root', requestID: 'per_1', decision: 'once' }],
    [{ decision: 'deny', note: 'No.' }, { sessionID: 'ses_root', requestID: 'per_1', decision: 'reject', message: 'No.' }],
  ] as const) {
    const run = await phoneSetup(() => answer);
    try {
      await run.ask();
      await until(() => run.replies.length === 1, 'reply');
      expect(run.replies).toEqual([expected]);
      expect(run.calls).toEqual([{ tool: 'phone_check', args: {}, session: 'ses_root' }, { tool: 'phone_approval', session: 'ses_root', args: { kind: 'tool', title: 'Allow a shell command?',
        display: [{ label: 'Command', text: 'touch ses_root.txt', mono: true }, { label: 'Folder', text: FOLDER_HERE, mono: true }], note: true, allowAlwaysLabel: 'Always allow' } }]);
    } finally { await run.done(); }
  }
});

test('no reply without an answer of the phone, and no question to the phone without the instance of the folder', async () => {
  const run = await phoneSetup(() => null);
  try {
    // Another folder: no instance can reply there (the D1b reply fault).
    await run.ask('ses_root', 'per_2', '/work/other');
    // A root session ID outside the engine's sessionKey rule.
    run.fake.setSession('ses.bad');
    await run.event('session.execution.started', { sessionID: 'ses.bad' });
    await run.ask('ses.bad', 'per_6');
    await run.ask();
    await until(() => run.calls.length === 2, 'the calls of the last request');
    await Bun.sleep(20);
    expect(run.calls.map(call => call.tool)).toEqual(['phone_check', 'phone_approval']);
    expect(run.replies).toEqual([]);
  } finally { await run.done(); }
});

test('the plugin reads the context only after the engine agrees to hold an approval', async () => {
  let ready = false;
  const run = await phoneSetup(() => ({ decision: 'allow' }), () => ready);
  try {
    const { session } = run.fake.ctx;
    const context = session.context;
    const seen: string[][] = [];
    session.context = async (args: unknown) => { seen.push(run.calls.map(call => call.tool)); return context(args); };
    await run.ask();
    await until(() => run.calls.length === 1, 'approval check');
    await Bun.sleep(20);
    expect([seen, run.replies, run.co.receivers.get('ses_root')?.asks.has('per_1')]).toEqual([[], [], true]);
    ready = true;
    await run.ask('ses_root', 'per_2');
    await until(() => run.replies.length === 1, 'reply');
    expect(seen).toEqual([['phone_check', 'phone_check']]);
  } finally { await run.done(); }
});

test('a subagent request goes to the phone for the root session and gets the reply for its own session', async () => {
  const run = await phoneSetup(() => ({ decision: 'allow' }));
  try {
    await run.ask('ses_kid', 'per_kid');
    await until(() => run.replies.length === 1, 'reply');
    const { session, args } = run.calls[1]!;
    expect([session, args.title, args.display[0].text]).toEqual(['ses_root', 'Allow a shell command for a subagent?', 'touch ses_kid.txt']);
    expect(run.replies).toEqual([{ sessionID: 'ses_kid', requestID: 'per_kid', decision: 'once' }]);
  } finally { await run.done(); }
});

test('a reply on the PC, the turn end, and the plugin cleanup end the wait of the phone with no reply', async () => {
  let release: ((value: unknown) => void) | undefined;
  const run = await phoneSetup(() => new Promise(done => { release = done; }));
  try {
    const held = async (requestId: string) => {
      release = undefined;
      await run.ask('ses_root', requestId);
      await until(() => release, `held ${requestId}`);
    };
    await held('per_1');
    const at = run.co.receivers.get('ses_root')!.asks.get('per_1')!.at;
    // The same request from a second setup stream starts no wait and does not change its start time.
    await Bun.sleep(5);
    await run.ask();
    expect(run.co.receivers.get('ses_root')!.asks.get('per_1')!.at).toBe(at);
    expect(run.calls).toHaveLength(2);
    const ends: Array<() => Promise<unknown>> = [
      () => run.event('permission.replied', { sessionID: 'ses_root', requestID: 'per_1', reply: 'once' }),
      () => run.event('session.execution.succeeded', { sessionID: 'ses_root' }),
      () => unregister(run.co, 'ses_root'),
    ];
    for (const [index, end] of ends.entries()) {
      if (index) await held(`per_${index + 1}`);
      await end();
      expect([run.co.approvals.size, run.cancels()]).toEqual([0, index + 1]);
      release!({ decision: 'allow' });
    }
    await Bun.sleep(20);
    expect(run.replies).toEqual([]);
  } finally { await run.done(); }
});

test('a reply that throws is counted and not tried again', async () => {
  const run = await phoneSetup(() => ({ decision: 'allow' }));
  let calls = 0;
  run.fake.ctx.permission = { async reply() { calls += 1; throw new Error('PermissionNotFoundError'); } };
  try {
    await run.ask();
    await until(() => run.co.replyFailures === 1, 'failure count');
    expect(calls).toBe(1);
  } finally { await run.done(); }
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
  // Older phones send the label of an option as other text.
  expect(formAnswer(mapped!, [{ selected: [], other: 'Plum' }, { selected: ['Salt', 'Lime'], other: 'Chili, hot' }]))
    .toEqual({ fruit: 'p', tops: ['s', 'l', 'Chili, hot'] });
  for (const items of [
    // Other text that the form does not take, two answers to one choice, no answer, too many, and an answer that is missing.
    [{ selected: [], other: 'Other fruit' }, { selected: ['Salt'] }],
    [{ selected: ['Kiwi'], other: 'Plum' }, { selected: ['Salt'] }],
    [{ selected: ['Kiwi'] }, { selected: [] }],
    [{ selected: ['Kiwi'] }],
  ]) expect(formAnswer(mapped!, items)).toBeNull();
  const limited = { questions: [], fields: [{ ...mapped!.fields[1]!, minItems: 2, maxItems: 2 }] };
  expect([['Salt'], ['Salt', 'Lime']].map(selected => formAnswer(limited, [{ selected }]))).toEqual([null, { tops: ['s', 'l'] }]);
  expect(formAnswer(limited, [{ selected: ['Salt', 'Lime'], other: 'Chili' }])).toBeNull();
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

test('a form goes to the phone as a question, gets the answer, and a reply or a cancel on the PC ends the wait', async () => {
  let release: ((value: unknown) => void) | undefined;
  const run = await phoneSetup(() => new Promise(done => { release = done; }));
  const replies: unknown[] = [];
  run.fake.ctx.session.form = { async reply(input: unknown) { replies.push(input); } };
  const open = async (id: string, sessionID = 'ses_root') => {
    release = undefined;
    await run.event('form.created', { form: { id, sessionID, title: 'Fruit',
      fields: [{ key: 'fruit', type: 'string', title: 'Pick a fruit', options: [{ value: 'k', label: 'Kiwi' }, { value: 'p', label: 'Plum' }] }] } });
    await until(() => release, `held ${id}`);
  };
  try {
    await open('frm_1', 'ses_kid');
    expect(run.calls).toEqual([{ tool: 'phone_question', session: 'ses_root',
      args: [{ question: 'Pick a fruit', options: [{ label: 'Kiwi' }, { label: 'Plum' }], multiSelect: false }] }]);
    release!([{ selected: ['Plum'] }]);
    await until(() => replies.length === 1, 'form reply');
    expect(replies).toEqual([{ sessionID: 'ses_kid', formID: 'frm_1', answer: { fruit: 'p' } }]);
    for (const [index, type] of ['form.replied', 'form.cancelled'].entries()) {
      await open(type);
      await run.event(type, { id: type, sessionID: 'ses_root' });
      expect(run.cancels()).toBe(index + 1);
      release!([{ selected: ['Plum'] }]);
    }
    await Bun.sleep(20);
    expect(replies).toHaveLength(1);
  } finally { await run.done(); }
});
