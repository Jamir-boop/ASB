// OpenCode 2 plugin entry. A plain object works today; no @opencode/plugin import.
// One coordinator on globalThis holds the receivers; each setup() instance owns its location.
// Each receiver is a sidecar: a private copy of the asb program that holds the Bridge of one session.
import { spawn as spawnChild } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync, lstatSync, readFileSync, rmSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, isAbsolute, join, resolve } from 'node:path';
import { z } from 'zod';
import { modeFromRules, opencodeBridgeId, sessionPermissions, unwrap } from './opencode-host';
import { unavailable, type ToExtension, type ToHost } from './pi-protocol';
import { startSidecar, type Sidecar } from './sidecar';
import { listSessionsInput, pluginToolDescriptions, sendMessageInput } from './tool-inputs';
import { version } from './version';

// Not the symbol of Bridge 0.16.0 and older: its coordinator has another shape, and it stays in memory until OpenCode restarts.
const COORDINATOR = Symbol.for('asb.bridge.opencode.helper');
const CAP = 128;
const START_LIMIT = 64;
const START_WINDOW_MS = 24 * 60 * 60 * 1000;
const IDLE_MS = 12 * 60 * 60 * 1000;
const SEEN_LIMIT = 256;
// The sidecars that start at the same time when the plugin loads.
const START_GROUP = 8;
const START_MS = 10_000;
// A sidecar that ends by itself starts again at once, and then at most once in this time.
const RESTART_MS = 60_000;
const DELIVERIES_KEPT = 500;
// The event types that handleEvent uses. OpenCode streams many more during a turn.
const HANDLED_EVENTS = new Set(['session.renamed', 'session.execution.started', 'session.execution.succeeded', 'session.execution.failed',
  'session.execution.interrupted', 'session.archived', 'session.deleted', 'session.inbox.delivered', 'session.inbox.enqueued']);
// OpenCode 2.3 requests that wait for the user: permission.asked { id, sessionID }, permission.replied { sessionID, requestID },
// form.created { form: { id, sessionID } }, form.replied and form.cancelled { id, sessionID }.
const WAIT_EVENTS = new Set(['permission.asked', 'permission.replied', 'form.created', 'form.replied', 'form.cancelled']);
for (const type of WAIT_EVENTS) HANDLED_EVENTS.add(type);

type SessionInfo = {
  id: string;
  title?: string | undefined;
  location?: { directory?: string | undefined } | undefined;
  parentID?: string | undefined;
  time?: { updated?: number } | undefined;
  archived?: boolean | undefined;
};

type Ask = { kind: 'approval' | 'question'; at: number; askPhone(receiver: Receiver): void };

type Receiver = {
  instance: Instance;
  openCodeSessionId: string;
  // None when the program cannot start.
  sidecar?: Sidecar;
  // The Bridge of the sidecar has a row, so other agents reach the session. If not, the next turn or tool call starts a new sidecar.
  registered: boolean;
  reason: string;
  ending?: Promise<void>;
  lastActivity: number;
  restartedAt: number;
  // The sidecar knows the last input of the session.
  knowsInput: boolean;
  // The open requests that wait for the user, by request ID, in memory only.
  asks: Map<string, Ask>;
};

type Instance = {
  ctx: any;
  directory: string;
  disposers: Array<() => void>;
};

type Coordinator = {
  instances: Map<string, Instance>;
  receivers: Map<string, Receiver>;
  registering: Map<string, Promise<Receiver | undefined>>;
  running: Set<string>;
  seen: Set<string>;
  // The phone waits by permission request ID: one per request in this process, as the stacked setup streams each see the request.
  approvals: Map<string, { controller: AbortController; root: string; location: string }>;
  // Phone decisions that OpenCode did not take (the reply threw): a count only.
  replyFailures: number;
  // The answer to each delivery, by its ID: a message goes into the session once, also when the sidecar asks two times.
  deliveries: Map<string, Promise<ToHost>>;
  // The OpenCode IDs of the inputs that came from a delivery. OpenCode reports them as user inputs too.
  ownInputs: Set<string>;
  // The folder of the plugin, with asb-bridge.json.
  folder: string;
  spawn: typeof spawnChild;
};

function coordinator(): Coordinator | undefined {
  return (globalThis as Record<symbol, unknown>)[COORDINATOR] as Coordinator | undefined;
}

function ensureCoordinator(folder: string, spawn = spawnChild): Coordinator {
  const existing = coordinator();
  if (existing) return existing;
  const next: Coordinator = { instances: new Map(), receivers: new Map(), registering: new Map(), running: new Set(), seen: new Set(),
    approvals: new Map(), replyFailures: 0, deliveries: new Map(), ownInputs: new Set(), folder, spawn };
  (globalThis as Record<symbol, unknown>)[COORDINATOR] = next;
  return next;
}

function trim(items: Map<string, unknown> | Set<string>, limit: number) {
  if (items.size > limit) items.delete(items.keys().next().value!);
}

function remember(co: Coordinator, id: string) {
  if (co.seen.has(id)) return false;
  co.seen.add(id);
  trim(co.seen, SEEN_LIMIT);
  return true;
}

// `asb bridge install --opencode` writes the file. A new install changes the program while the plugin runs, so each start reads it.
function settings(co: Coordinator): { stateDir: string; program: string } {
  let file: Record<string, unknown> = {};
  try { file = JSON.parse(readFileSync(join(co.folder, 'asb-bridge.json'), 'utf8')) ?? {}; } catch { /* The defaults. */ }
  return { stateDir: typeof file.stateDir === 'string' ? file.stateDir : join(homedir(), '.local', 'state', 'asb-bridge'),
    program: typeof file.program === 'string' && isAbsolute(file.program) ? file.program : '' };
}

function sessionCwd(session: SessionInfo) {
  return session.location?.directory || process.cwd();
}

async function listLocationSessions(instance: Instance): Promise<SessionInfo[]> {
  try {
    const rows = unwrap<SessionInfo[]>(await instance.ctx.session.list({ directory: instance.directory }));
    return (Array.isArray(rows) ? rows : []) as SessionInfo[];
  } catch { return []; }
}

async function getSession(instance: Instance, id: string): Promise<SessionInfo | undefined> {
  try { return unwrap<SessionInfo>(await instance.ctx.session.get({ sessionID: id })); }
  catch { return undefined; }
}

function registerSession(co: Coordinator, instance: Instance, session: SessionInfo): Promise<Receiver | undefined> {
  if (session.parentID) return Promise.resolve(undefined);
  const pending = co.registering.get(session.id);
  if (pending) return pending;
  const run = registerSessionOnce(co, instance, session).finally(() => co.registering.delete(session.id));
  co.registering.set(session.id, run);
  return run;
}

// Undefined at the limit, or when the instance ended in the meantime.
async function registerSessionOnce(co: Coordinator, instance: Instance, session: SessionInfo): Promise<Receiver | undefined> {
  const old = co.receivers.get(session.id);
  if (old?.registered) {
    old.lastActivity = Date.now();
    await sendState(co, old, session.title);
    return old;
  }
  if (old) await unregister(co, session.id);
  while (co.receivers.size >= CAP) {
    const victim = await oldestToClose(co);
    if (!victim) return undefined;
    await unregister(co, victim.openCodeSessionId);
  }
  if (co.instances.get(instance.directory) !== instance) return undefined;
  const receiver: Receiver = { instance, openCodeSessionId: session.id, registered: false, reason: '', lastActivity: Date.now(),
    restartedAt: old?.restartedAt ?? 0, knowsInput: false, asks: old?.asks ?? new Map() };
  co.receivers.set(session.id, receiver);
  receiver.reason = await startReceiver(co, receiver, session);
  // It ended during the start.
  if (receiver.ending) return undefined;
  // The requests of the old sidecar are still open in OpenCode. The phone needs no row.
  for (const ask of receiver.asks.values()) ask.askPhone(receiver);
  if (receiver.reason) return receiver;
  receiver.registered = true;
  // The instance was cleaned up during the start: do not leave a receiver that nobody owns.
  if (co.instances.get(instance.directory) !== instance) {
    await unregister(co, session.id);
    return undefined;
  }
  await sendState(co, receiver);
  return receiver;
}

// Starts the sidecar of a receiver, and gives the reason when it does not run.
async function startReceiver(co: Coordinator, receiver: Receiver, session: SessionInfo): Promise<string> {
  const { program } = settings(co);
  if (!program || !existsSync(program)) return 'The asb program of the plugin is missing. Run asb bridge install --opencode';
  return new Promise<string>(resolve => {
    const timer = setTimeout(() => { done('The ASB Bridge sidecar did not start in time'); void receiver.sidecar?.stopAndWait(); }, START_MS);
    timer.unref?.();
    const done = (reason: string) => { clearTimeout(timer); resolve(reason); };
    try {
      receiver.sidecar = startSidecar({ spawn: co.spawn, program, file: join(co.folder, 'opencode-host.js'), env: process.env, name: 'The asb program',
        onMessage(value) {
          if (value.t === 'status') done(value.receiver === true ? '' : String(value.reason || 'ASB Bridge did not register this session'));
          else if (value.t === 'deliver') void deliver(co, receiver, value);
        },
        onDown(why) {
          done(why);
          if (receiver.registered) restart(co, receiver, why);
        } });
    } catch (error) { return done(error instanceof Error ? error.message : String(error)); }
    receiver.sidecar.send({ t: 'hello', sessionId: session.id, cwd: sessionCwd(session), ...(session.title ? { title: session.title } : {}), pid: process.pid });
    receiver.sidecar.send({ t: 'state', state: stateOf(co, receiver) });
    if (receiver.asks.size) writeWaits(receiver);
  });
}

// The sidecar of a registered session ended by itself.
function restart(co: Coordinator, receiver: Receiver, why: string) {
  receiver.registered = false;
  receiver.reason = why;
  const timer = setTimeout(async () => {
    const id = receiver.openCodeSessionId;
    const session = await getSession(receiver.instance, id);
    // A turn or a tool call can be faster.
    if (!session || co.receivers.get(id) !== receiver || receiver.ending) return;
    receiver.restartedAt = Date.now();
    await registerSession(co, receiver.instance, session).catch(() => {});
  }, Math.max(0, receiver.restartedAt + RESTART_MS - Date.now()));
  timer.unref?.();
}

const stateOf = (co: Coordinator, receiver: Receiver) => co.running.has(receiver.openCodeSessionId) ? 'working' : 'idle';

// The state goes out at once, so no agent gets an idle notice while a turn runs. The mode needs two requests to OpenCode.
async function sendState(co: Coordinator, receiver: Receiver, title?: string) {
  receiver.sidecar?.send({ t: 'state', state: stateOf(co, receiver), ...(title === undefined ? {} : { title }) });
  const mode = modeFromRules(await sessionPermissions(receiver.instance.ctx, receiver.openCodeSessionId));
  receiver.sidecar?.send({ t: 'state', state: stateOf(co, receiver), mode });
}

function noteOwnInput(co: Coordinator, id: string) {
  co.ownInputs.add(id);
  trim(co.ownInputs, DELIVERIES_KEPT);
}

async function deliver(co: Coordinator, receiver: Receiver, message: Extract<ToExtension, { t: 'deliver' }>) {
  let answer = co.deliveries.get(message.id);
  if (!answer) {
    answer = putInto(co, receiver, message);
    co.deliveries.set(message.id, answer);
    trim(co.deliveries, DELIVERIES_KEPT);
  }
  const value = await answer;
  if (value.t === 'delivered') receiver.knowsInput = true;
  receiver.sidecar?.send(value);
}

// The text of a phone or of an AI account is a user prompt; a message of another agent is a synthetic input. It starts a turn or steers the running one.
async function putInto(co: Coordinator, receiver: Receiver, { id, kind, text }: Extract<ToExtension, { t: 'deliver' }>): Promise<ToHost> {
  const { session } = receiver.instance.ctx;
  const input = { sessionID: receiver.openCodeSessionId, text, delivery: 'steer' };
  try {
    if (kind === 'peer') {
      const result = unwrap<{ id?: unknown } | undefined>(await session.synthetic(input));
      if (typeof result?.id !== 'string') return { t: 'delivered', id };
      noteOwnInput(co, result.id);
      return { t: 'delivered', id, nativeId: result.id };
    }
    if (typeof session.prompt !== 'function') return { t: 'refused', id, reason: 'This OpenCode version does not support direct prompts' };
    const nativeId = `msg_asb${id.replaceAll('-', '')}`;
    noteOwnInput(co, nativeId);
    const result = unwrap<{ id?: string; type?: string } | undefined>(await session.prompt({ ...input, id: nativeId }));
    // Without the right answer, nobody knows if the message is in the session.
    return result?.id === nativeId && result.type === 'user' ? { t: 'delivered', id, nativeId } : { t: 'failed', id };
  } catch { return { t: 'failed', id }; }
}

// The ID of the last input in the context of the session: a new sidecar does not know it.
async function lastInput(instance: Instance, openCodeSessionId: string): Promise<string | undefined> {
  try {
    const value = unwrap<unknown>(await instance.ctx.session.context({ sessionID: openCodeSessionId }));
    const rows: unknown[] = (Array.isArray(value) ? value : (value as { messages?: unknown[] })?.messages) ?? [];
    const row = rows.findLast(row => record(row) && row.id && (row.type === 'user' || row.type === 'synthetic')) as { id: unknown } | undefined;
    return row && String(row.id);
  } catch { return undefined; }
}

// The receiver stays in the map until its files are gone, so a new one for the same session waits for it.
function unregister(co: Coordinator, openCodeSessionId: string): Promise<void> {
  stopApprovals(co, wait => wait.root === openCodeSessionId);
  const receiver = co.receivers.get(openCodeSessionId);
  if (!receiver) return Promise.resolve();
  receiver.registered = false;
  receiver.ending ??= (async () => {
    await receiver.sidecar?.stopAndWait();
    co.receivers.delete(openCodeSessionId);
  })();
  return receiver.ending;
}

async function deleteSession(co: Coordinator, openCodeSessionId: string) {
  await unregister(co, openCodeSessionId);
  // After archive the receiver is gone; the state file still has to go on delete. A killed sidecar leaves the other two.
  const file = join(settings(co).stateDir, `${opencodeBridgeId(openCodeSessionId)}.sqlite`);
  for (const end of ['', '-wal', '-shm']) try { rmSync(file + end, { force: true }); } catch { /* Gone. */ }
}

function touch(co: Coordinator, openCodeSessionId: string) {
  const receiver = co.receivers.get(openCodeSessionId);
  if (receiver) receiver.lastActivity = Date.now();
}

async function findInstanceFor(co: Coordinator, openCodeSessionId: string): Promise<Instance | undefined> {
  const receiver = co.receivers.get(openCodeSessionId);
  if (receiver) return co.instances.get(receiver.instance.directory);
  // No receiver: the instance of the session folder; get can miss across folders, so try in order.
  for (const instance of co.instances.values()) {
    const session = await getSession(instance, openCodeSessionId);
    if (!session) continue;
    return co.instances.get(session.location?.directory ?? '') ?? co.instances.values().next().value;
  }
  return co.instances.values().next().value;
}

function writeWaits(receiver: Receiver) {
  const open = [...receiver.asks.values()];
  const count = (kind: string) => open.filter(ask => ask.kind === kind).length;
  const newest = (kind: string) => Math.max(0, ...open.filter(ask => ask.kind === kind).map(ask => ask.at)) || null;
  receiver.sidecar?.send({ t: 'waits', approvals: count('approval'), questions: count('question'), approvalAt: newest('approval'), questionAt: newest('question') });
}

function stopApprovals(co: Coordinator, test: (wait: { root: string; location: string }, requestId: string) => boolean) {
  for (const [requestId, wait] of co.approvals) {
    if (!test(wait, requestId)) continue;
    wait.controller.abort();
    co.approvals.delete(requestId);
  }
}

const SESSION_KEY = /^[A-Za-z0-9_-]{1,128}$/;
type ToolPart = { name: unknown; input: Record<string, unknown> };
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === 'object' && !Array.isArray(value);

// The tool part that a permission request names (`data.source`), from the session context at ask time.
async function toolPartOf(ctx: any, data: Record<string, unknown>): Promise<ToolPart | null> {
  const source = data.source;
  if (!record(source) || typeof source.messageID !== 'string' || typeof source.id !== 'string' || typeof ctx?.session?.context !== 'function') return null;
  try {
    const rows = unwrap<unknown>(await ctx.session.context({ sessionID: data.sessionID }));
    const message = (Array.isArray(rows) ? rows : []).find(row => record(row) && row.id === source.messageID) as Record<string, unknown> | undefined;
    const part = (Array.isArray(message?.content) ? message.content : []).find(item => record(item) && item.type === 'tool' && item.id === source.id);
    const input = part?.state?.input;
    return record(input) ? { name: part.name, input } : null;
  } catch { return null; }
}

type ApprovalItem = { label: string; text: string; mono: boolean };
type Approval = { kind: 'tool'; title: string; display: ApprovalItem[]; note: true; allowAlwaysLabel?: string };
type Decision = { decision: 'allow' } | { decision: 'allow_always' } | { decision: 'deny'; note?: string };
type PhoneQuestionItem = { question: string; header?: string; options: { label: string; description?: string }[]; multiSelect: boolean };
type AnswerItem = { selected: string[]; other?: string };

// The phone card of an OpenCode permission request: the tool's own input, never the permission view. The sidecar removes hidden characters and cuts long texts.
// `resources` holds parsed parts of a command (D1a), so the card shows the command only when each part is in it.
function opencodeApproval(data: Record<string, unknown>, part: ToolPart | null, directory: unknown, subagent: boolean): Approval {
  const resources = Array.isArray(data.resources) ? data.resources.filter((item): item is string => typeof item === 'string' && item.length > 0) : [];
  const end = subagent ? ' for a subagent?' : '?';
  const item = (label: string, text: string, mono = true) => ({ label, text, mono });
  // OpenCode saves the patterns in `save`; with none, its `always` reply saves nothing, so the card has no such button.
  const always = Array.isArray(data.save) && data.save.length ? { allowAlwaysLabel: 'Always allow' } : {};
  if (data.action === 'shell' && part) {
    const { input } = part;
    const command = typeof input.command === 'string' && input.command ? input.command : resources.join(' ');
    const folder = typeof input.workdir === 'string' && input.workdir ? input.workdir : (typeof directory === 'string' ? directory : '');
    if (command) {
      const display = [item('Command', command)];
      if (folder) display.push(item('Folder', folder));
      return { kind: 'tool', title: `Allow a shell command${end}`, display, note: true, ...always };
    }
  }
  if (data.action === 'edit' && part && (part.name === 'write' || part.name === 'edit')) {
    const { input } = part;
    const path = typeof input.path === 'string' && input.path ? input.path : resources[0];
    if (path && typeof directory === 'string' && isAbsolute(directory)) {
      const file = resolve(directory, path);
      const length = (value: unknown) => typeof value === 'string' ? value.length : 0;
      const size = part.name === 'write' ? `${length(input.content)} characters` : `${length(input.oldString)} to ${length(input.newString)} characters`;
      return { kind: 'tool', title: `Allow a file change${end}`, display: [item('File', file), item('Size', size, false)], note: true, ...always };
    }
  }
  const action = typeof data.action === 'string' && data.action ? data.action : (typeof part?.name === 'string' && part.name ? part.name : 'action');
  const display = resources.length
    ? [item('Target', resources.join(', '))]
    : (typeof directory === 'string' && directory ? [item('Folder', directory)] : [item('Action', action, false)]);
  return { kind: 'tool', title: `Allow ${action}${end}`, display, note: true, ...always };
}

// Allow is one run or the matching `always` reply when the request offers it; a deny always has a message (D0).
function permissionReply(sessionID: string, requestID: string, decided: Decision) {
  if (decided.decision === 'allow') return { sessionID, requestID, decision: 'once' as const };
  if (decided.decision === 'allow_always') return { sessionID, requestID, decision: 'always' as const };
  return { sessionID, requestID, decision: 'reject' as const, message: decided.note === undefined ? 'Denied.' : decided.note };
}

// One detached phone wait for a request. Only the setup of the request's own folder can reply (D1b), so no other instance is used.
// `ask` asks through the sidecar, which gives null without an answer of the user, and `false` or null for a check that fails.
function askThrough(co: Coordinator, receiver: Receiver, requestId: string, directory: unknown,
  ask: (owner: Instance, call: (tool: string, args: unknown) => Promise<unknown>, signal: AbortSignal) => Promise<void>) {
  const owner = typeof directory === 'string' ? co.instances.get(directory) : undefined;
  const { sidecar, openCodeSessionId } = receiver;
  if (!owner || !sidecar || !SESSION_KEY.test(openCodeSessionId) || co.approvals.has(requestId)) return;
  const controller = new AbortController();
  co.approvals.set(requestId, { controller, root: openCodeSessionId, location: owner.directory });
  void ask(owner, async (tool, args) => {
    const result = await sidecar.call(tool, args, controller.signal);
    return result.ok && !controller.signal.aborted ? JSON.parse(result.text) : null;
  }, controller.signal).catch(() => {});
}

// The bridge replies only for a request that it registered and only from an engine answer of allow or deny.
function askPhone(co: Coordinator, receiver: Receiver, data: Record<string, unknown>, requestId: string, directory: unknown, subagent: boolean) {
  askThrough(co, receiver, requestId, directory, async (owner, call, signal) => {
    // The plugin reads the context only when the engine can hold the request.
    if (await call('phone_check', {}) !== true) return;
    const approval = opencodeApproval(data, await toolPartOf(owner.ctx, data), directory, subagent);
    if (signal.aborted) return;
    const decided = await call('phone_approval', approval) as Decision | null;
    if (!decided) return;
    // A failed reply is not tried again: the TUI dialog stays for the PC.
    try { await owner.ctx.permission.reply(permissionReply(String(data.sessionID), requestId, decided)); }
    catch { co.replyFailures += 1; }
  });
}

const CONTROL = /[\x00-\x1f\x7f]/;
const CONTROL_BUT_TAB_NEWLINE = /[\x00-\x08\x0b-\x1f\x7f]/;
const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '[::1]']);

type MappedOption = { value: string; label: string; description?: string };
type MappedField = { key: string; question: string; multiSelect: boolean; custom: boolean; options: MappedOption[]; minItems?: number; maxItems?: number };
type MappedForm = { questions: PhoneQuestionItem[]; fields: MappedField[] };

// Maps an OpenCode 2.4 Form.Info to ASB phone questions only when every field is a single-choice string (with options)
// or multiselect with 1 to 8 options (1 to 4 fields total). Free text, number, integer, boolean, external, hidden, or
// conditional (`when`) fields keep the form on the PC.
function opencodeQuestion(form: Record<string, unknown>): MappedForm | null {
  const rawFields = form.fields;
  if (!Array.isArray(rawFields) || rawFields.length < 1 || rawFields.length > 4) return null;
  const questions: PhoneQuestionItem[] = [];
  const fields: MappedField[] = [];
  const seenQuestions = new Set<string>();
  const seenKeys = new Set<string>();
  for (const field of rawFields) {
    if (!record(field) || typeof field.key !== 'string' || !field.key || seenKeys.has(field.key)) return null;
    if (field.hidden === true || field.when !== undefined) return null;
    const multiSelect = field.type === 'multiselect';
    if (field.type !== 'string' && !multiSelect) return null;
    if (!Array.isArray(field.options) || field.options.length < 1 || field.options.length > 8) return null;
    const options: MappedOption[] = [];
    const seenLabels = new Set<string>();
    for (const option of field.options) {
      if (!record(option) || typeof option.value !== 'string' || !option.value
        || typeof option.label !== 'string' || option.label.length < 1 || option.label.length > 200 || CONTROL.test(option.label)
        || seenLabels.has(option.label)) return null;
      if (option.description !== undefined && (typeof option.description !== 'string' || option.description.length > 1_000
        || CONTROL_BUT_TAB_NEWLINE.test(option.description))) return null;
      seenLabels.add(option.label);
      options.push({ value: option.value, label: option.label, ...(option.description !== undefined ? { description: option.description } : {}) });
    }
    const title = typeof field.title === 'string' ? field.title.trim() : '';
    const desc = typeof field.description === 'string' ? field.description.trim() : '';
    const useHeader = Boolean(title && desc && title !== desc && title.length <= 100 && !CONTROL.test(title));
    const question = useHeader ? desc : (title || desc || field.key);
    const header = useHeader ? title : undefined;
    if (question.length < 1 || question.length > 2_000 || CONTROL_BUT_TAB_NEWLINE.test(question) || seenQuestions.has(question)) return null;
    seenKeys.add(field.key);
    seenQuestions.add(question);
    const minItems = multiSelect && typeof field.minItems === 'number' ? field.minItems : undefined;
    const maxItems = multiSelect && typeof field.maxItems === 'number' ? field.maxItems : undefined;
    questions.push({ question, ...(header !== undefined ? { header } : {}), options: options.map(({ label, description }) => ({ label, ...(description !== undefined ? { description } : {}) })), multiSelect });
    fields.push({ key: field.key, question, multiSelect, custom: field.custom === true, options, ...(minItems !== undefined ? { minItems } : {}), ...(maxItems !== undefined ? { maxItems } : {}) });
  }
  return { questions, fields };
}

// Maps the checked answers of the phone, one for each question, to OpenCode Form.Answer values. `other` can be the label of an option.
// Refuses other text when the field does not have `custom: true`, or counts outside minItems/maxItems.
function formAnswer(mapped: MappedForm, items: AnswerItem[]): Record<string, string | string[]> | null {
  const out: Record<string, string | string[]> = Object.create(null);
  if (items.length !== mapped.fields.length) return null;
  for (const [index, field] of mapped.fields.entries()) {
    const { selected, other } = items[index]!;
    const valueOf = (label: string) => field.options.find(option => option.label === label)?.value;
    const values = new Set(selected.map(valueOf));
    if (other !== undefined) values.add(valueOf(other) ?? (field.custom ? other : undefined));
    const all = [...values].filter(value => value !== undefined);
    if (!all.length || all.length !== values.size) return null;
    if (!field.multiSelect) {
      if (all.length !== 1) return null;
      out[field.key] = all[0]!;
    } else {
      if (all.length < (field.minItems ?? 0) || all.length > (field.maxItems ?? Infinity)) return null;
      out[field.key] = all;
    }
  }
  return out;
}

// Reads OpenCode's own service registration file (`$XDG_STATE_HOME/opencode/service.json`) for the server this plugin runs inside.
function opencodeService(env: NodeJS.ProcessEnv = process.env, pid = process.pid, platform = process.platform): { url: string; auth: string } | null {
  const home = env[platform === 'win32' ? 'USERPROFILE' : 'HOME'];
  const state = env.XDG_STATE_HOME && isAbsolute(env.XDG_STATE_HOME)
    ? env.XDG_STATE_HOME : home && isAbsolute(home) ? join(home, '.local', 'state') : '';
  if (!state) return null;
  const file = join(state, 'opencode', 'service.json');
  try {
    const info = lstatSync(file);
    if (!info.isFile() || info.size > 16 * 1024 || (process.getuid && info.uid !== process.getuid())) return null;
    const parsed = JSON.parse(readFileSync(file, 'utf8')) as Record<string, unknown>;
    if (parsed.pid !== pid || typeof parsed.url !== 'string' || typeof parsed.password !== 'string' || !parsed.password) return null;
    const url = new URL(parsed.url);
    if (url.protocol !== 'http:' || !LOOPBACK_HOSTS.has(url.hostname)) return null;
    return { url: url.origin, auth: `Basic ${Buffer.from(`opencode:${parsed.password}`).toString('base64')}` };
  } catch { return null; }
}

async function replyForm(sessionID: string, formID: string, answer: Record<string, string | string[]>,
  service: { url: string; auth: string } | null = opencodeService()): Promise<boolean> {
  if (!service) return false;
  const response = await fetch(`${service.url}/api/session/${encodeURIComponent(sessionID)}/form/${encodeURIComponent(formID)}/reply`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: service.auth },
    body: JSON.stringify({ answer }),
    signal: AbortSignal.timeout(5_000),
  });
  return response.ok;
}

function askPhoneQuestion(co: Coordinator, receiver: Receiver, form: Record<string, unknown>, requestId: string, directory: unknown) {
  const formSessionId = String(form.sessionID ?? '');
  const mapped = opencodeQuestion(form);
  if (!mapped || !formSessionId) return;
  askThrough(co, receiver, requestId, directory, async (owner, call) => {
    const answers = await call('phone_question', mapped.questions) as AnswerItem[] | null;
    if (!answers) return;
    const answer = formAnswer(mapped, answers);
    if (!answer) { co.replyFailures += 1; return; }
    // A failed reply is not tried again: the TUI form stays for the PC.
    try {
      if (typeof owner.ctx?.session?.form?.reply === 'function') {
        await owner.ctx.session.form.reply({ sessionID: formSessionId, formID: requestId, answer });
      } else if (!await replyForm(formSessionId, requestId, answer)) {
        co.replyFailures += 1;
      }
    } catch { co.replyFailures += 1; }
  });
}

async function handleEvent(co: Coordinator, event: { id?: string; type?: string; data?: Record<string, unknown>; location?: { directory?: unknown } }) {
  const type = event.type ?? '';
  if (!HANDLED_EVENTS.has(type)) return;
  const id = event.id;
  if (id && !remember(co, id)) return;
  const data = event.data ?? {};
  const form = type === 'form.created' ? (data.form ?? {}) as Record<string, unknown> : undefined;
  const sessionId = String((form ?? data).sessionID ?? data.sessionId ?? '');
  const instance = sessionId ? await findInstanceFor(co, sessionId) : co.instances.values().next().value;
  if (!instance) return;
  const session = sessionId ? (await getSession(instance, sessionId) ?? { id: sessionId, title: data.title as string | undefined, location: data.location as { directory?: string } | undefined, parentID: data.parentID as string | undefined }) : undefined;
  if (!session) return;

  if (WAIT_EVENTS.has(type)) {
    // A subagent's request waits in its root session, as OpenCode shows it.
    const receiver = co.receivers.get(session.parentID ? await rootSessionId(instance, session.id) : session.id);
    const requestId = String((type === 'permission.replied' ? data.requestID : (form ?? data).id) ?? '');
    if (!receiver || !requestId) return;
    if (type !== 'permission.asked' && type !== 'form.created') {
      receiver.asks.delete(requestId);
      stopApprovals(co, (_wait, id) => id === requestId);
      writeWaits(receiver);
      return;
    }
    const directory = event.location?.directory;
    const ask: Ask = receiver.asks.get(requestId) ?? { kind: form ? 'question' : 'approval', at: Date.now(), askPhone(to) {
      if (form) askPhoneQuestion(co, to, form, requestId, directory);
      else askPhone(co, to, data, requestId, directory, Boolean(session.parentID));
    } };
    receiver.asks.set(requestId, ask);
    writeWaits(receiver);
    ask.askPhone(receiver);
    return;
  }
  if (type === 'session.renamed') {
    const receiver = co.receivers.get(session.id);
    if (!receiver) return;
    await sendState(co, receiver, String(data.title ?? session.title ?? ''));
    return;
  }
  if (type === 'session.execution.started') {
    if (session.parentID) return;
    co.running.add(session.id);
    const receiver = await registerSession(co, instance, session);
    if (receiver) await sendState(co, receiver);
    return;
  }
  if (type === 'session.execution.succeeded' || type === 'session.execution.failed' || type === 'session.execution.interrupted') {
    co.running.delete(session.id);
    const receiver = co.receivers.get(session.id);
    if (!receiver) return;
    receiver.lastActivity = Date.now();
    // A turn that ended has no open request.
    receiver.asks.clear();
    stopApprovals(co, wait => wait.root === session.id);
    writeWaits(receiver);
    await sendState(co, receiver);
    return;
  }
  if (type === 'session.archived') {
    co.running.delete(session.id);
    await unregister(co, session.id);
    return;
  }
  if (type === 'session.deleted') {
    co.running.delete(session.id);
    await deleteSession(co, session.id);
    return;
  }
  if (type === 'session.inbox.enqueued') {
    // Real shape: item: { type: 'user', payload: { text }, delivery }. id is the inboxID.
    const item = data.item as { type?: string; id?: string } | undefined;
    const id = String(item?.id ?? data.inboxID ?? randomUUID());
    const receiver = co.receivers.get(session.id);
    if (receiver && item?.type === 'user' && !co.ownInputs.has(id)) {
      receiver.knowsInput = true;
      receiver.sidecar?.send({ t: 'human', id });
    }
  }
  touch(co, session.id);
}

// The one rule for the cap eviction and the 12 h expiry: no turn runs, no message is held, and no agent waits for an idle notice.
async function canClose(co: Coordinator, receiver: Receiver) {
  const id = receiver.openCodeSessionId;
  const isBusy = () => co.running.has(id) || co.registering.has(id);
  if (isBusy() || !receiver.registered) return !isBusy();
  const answer = await receiver.sidecar!.call('status', {});
  if (!answer.ok || isBusy()) return false;
  const status = JSON.parse(answer.text) as { heldCount: number; idleRequests: Array<{ status: string }> };
  return !status.heldCount && !status.idleRequests.some(request => request.status === 'waiting');
}

async function oldestToClose(co: Coordinator) {
  for (const receiver of [...co.receivers.values()].sort((a, b) => a.lastActivity - b.lastActivity)) if (await canClose(co, receiver)) return receiver;
}

async function expireIdle(co: Coordinator) {
  for (const receiver of [...co.receivers.values()]) {
    if (Date.now() - receiver.lastActivity >= IDLE_MS && await canClose(co, receiver)) await unregister(co, receiver.openCodeSessionId);
  }
}

function toolInput(schema: z.ZodType) {
  return z.toJSONSchema(schema) as Record<string, unknown>;
}

export default {
  id: 'asb.bridge',
  version,
  async setup(ctx: any) {
    const appVersion = String(ctx.app?.version ?? '0');
    const missing = !ctx.session?.synthetic || !ctx.tool?.transform || !ctx.event?.subscribe || !appVersionOk(appVersion);
    if (missing) return;
    const co = ensureCoordinator(dirname(import.meta.path));
    const directory = String(ctx.location?.directory ?? process.cwd());
    const instance: Instance = { ctx, directory, disposers: [] };
    co.instances.set(directory, instance);

    const recent = (await listLocationSessions(instance))
      .filter(session => !session.parentID && !session.archived && (session.time?.updated ?? 0) >= Date.now() - START_WINDOW_MS)
      .sort((a, b) => (b.time?.updated ?? 0) - (a.time?.updated ?? 0))
      .slice(0, START_LIMIT);
    for (let from = 0; from < recent.length; from += START_GROUP) {
      await Promise.allSettled(recent.slice(from, from + START_GROUP).map(session => registerSession(co, instance, session)));
    }

    // R1: subscribe takes options and returns an async iterable of { id, type, data }.
    const controller = new AbortController();
    let events: unknown;
    try {
      events = ctx.event.subscribe({ signal: controller.signal });
    } catch (error) { events = undefined; }
    instance.disposers.push(() => controller.abort(), () => stopApprovals(co, wait => wait.location === directory));
    if (typeof (events as { [Symbol.asyncIterator]?: unknown } | undefined)?.[Symbol.asyncIterator] !== 'function') {
      console.error('ASB Bridge: OpenCode events are not available.');
    } else {
      void (async () => {
        try {
          for await (const event of events as AsyncIterable<unknown>) {
            if (controller.signal.aborted) break;
            try {
              await handleEvent(co, event as { id?: string; type?: string; data?: Record<string, unknown> });
            } catch (error) {
              console.error('ASB Bridge: event handling failed.', error);
            }
          }
        } catch (error) { /* Aborted or stream ended. */ }
      })();
    }

    const descriptions = pluginToolDescriptions('OpenCode');
    const tool = (name: keyof typeof descriptions, schema: z.ZodType) => ({
      name,
      description: descriptions[name],
      input: toolInput(schema),
      options: { namespace: 'asb_bridge' },
      execute: async (input: unknown, toolCtx: { sessionID?: string }) => ({ content: await runTool(co, name, input, String(toolCtx?.sessionID ?? '')) }),
    });
    ctx.tool.transform((editor: any) => {
      editor.namespace({ name: 'asb_bridge', description: 'Message other agents.' });
      editor.add(tool('list_sessions', listSessionsInput));
      editor.add(tool('send_message', sendMessageInput));
      editor.add(tool('status', z.object({})));
    });

    const timer = setInterval(() => { void expireIdle(co).catch(() => {}); }, 60 * 60 * 1000);
    timer.unref?.();
    instance.disposers.push(() => clearInterval(timer));

    return async () => {
      for (const disposer of instance.disposers) { try { disposer(); } catch { /* Already gone. */ } }
      co.instances.delete(directory);
      await Promise.allSettled([...co.registering.values()]);
      await Promise.all([...co.receivers.values()].filter(receiver => receiver.instance.directory === directory)
        .map(receiver => unregister(co, receiver.openCodeSessionId)));
      if (!co.instances.size) {
        delete (globalThis as Record<symbol, unknown>)[COORDINATOR];
      }
    };
  },
};

async function runTool(co: Coordinator, name: string, input: unknown, sessionId: string): Promise<string> {
  const openCodeSessionId = await ensureToolReceiver(co, sessionId) ?? sessionId;
  const receiver = co.receivers.get(openCodeSessionId);
  if (name === 'status' && !receiver?.registered) return JSON.stringify({ openCodeSessionId, registered: false, reason: receiver?.reason ?? 'limit' });
  if (!receiver) return JSON.stringify({ error: 'This OpenCode session is not registered.' });
  receiver.lastActivity = Date.now();
  const { sidecar, registered } = receiver;
  if (!sidecar) throw new Error(unavailable(receiver.reason));
  if (name === 'send_message' && !receiver.knowsInput) {
    // Only now: at the start of a turn, the context can lack the input that started it.
    const id = await lastInput(receiver.instance, openCodeSessionId);
    if (id && !receiver.knowsInput) sidecar.send({ t: 'human', id });
  }
  const result = await sidecar.call(name, input);
  if (result.ok) return result.text;
  const isLost = name === 'send_message' && registered && !receiver.registered;
  throw new Error(isLost ? `${result.text} The message can be out. Check status before you send again.` : result.text);
}

// Q9: a subagent never registers; its tool call sends as the root session.
async function rootSessionId(instance: Instance, openCodeSessionId: string): Promise<string> {
  let id = openCodeSessionId;
  for (let i = 0; i < 8; i++) {
    const session = await getSession(instance, id);
    const parent = session?.parentID;
    if (!parent) return id;
    id = parent;
  }
  return id;
}

async function ensureToolReceiver(co: Coordinator, openCodeSessionId: string): Promise<string | undefined> {
  if (!openCodeSessionId) return undefined;
  const instance = await findInstanceFor(co, openCodeSessionId);
  if (!instance) return undefined;
  const rootId = await rootSessionId(instance, openCodeSessionId);
  const session = await getSession(instance, rootId) ?? { id: rootId };
  await registerSession(co, instance, session as SessionInfo).catch(() => {});
  return rootId;
}

// OpenCode Rune (dev) reports 0.0.0-dev-<digits>: it has the same plugin API, so the version gate lets exactly that shape pass.
function appVersionOk(value: string) {
  if (/^0\.0\.0-dev-\d+$/.test(value)) return true;
  return compareVersion(value, '2.1.2') >= 0;
}

function compareVersion(a: string, b: string) {
  const left = a.split('.').map(part => Number(part) || 0);
  const right = b.split('.').map(part => Number(part) || 0);
  for (let i = 0; i < 3; i++) {
    const delta = (left[i] ?? 0) - (right[i] ?? 0);
    if (delta) return delta < 0 ? -1 : 1;
  }
  return 0;
}

export { opencodeApproval, opencodeQuestion, formAnswer, opencodeService, replyForm, permissionReply, ensureCoordinator, coordinator, registerSession, unregister, handleEvent, expireIdle, appVersionOk, CAP, START_LIMIT, START_WINDOW_MS, IDLE_MS };
