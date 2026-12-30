// The ASB Pi extension, built for Node (Pi loads it with jiti). It writes the live record of its Pi session for the ASB engine,
// runs one sidecar (a copy of the asb program) that holds the Bridge receiver, and gives Pi the three Bridge tools.
// No error may reach Pi: each handler is wrapped, nothing throws at load, and session_start never waits on the sidecar.
import { spawn as spawnChild } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { chmod, mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { dirname, isAbsolute, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { z } from 'zod';
import { AGY_LISTEN_ON, agyProcessStart, windowsProcessStart,
  PI_SESSION_ID, PI_WT_SESSION, PI_WT_WINDOW, piRecordsDir } from './pi-parts';
import { unavailable, type PiKind, type PiState, type ToExtension } from './pi-protocol';
import { CALL_MS, startSidecar, type Result, type Sidecar } from './sidecar';
import { listSessionsInput, pluginToolDescriptions, sendMessageInput } from './tool-inputs';

type Handler = (event: any, ctx: any) => unknown;
export type PiApi = {
  on(event: string, handler: Handler): unknown;
  registerTool(tool: Record<string, unknown>): void;
  sendUserMessage(text: string, options?: { deliverAs?: 'steer' | 'followUp' }): void;
};
export type PiExtensionParts = {
  folder: string;
  recordsDir: string;
  pid: number;
  env: NodeJS.ProcessEnv;
  platform: NodeJS.Platform;
  startOf(pid: number): Promise<string | null>;
  spawn: typeof spawnChild;
  now(): number;
  callMs: number;
};

// Typing in Pi during a turn steers, so a phone message steers too; another agent's message waits for the turn end.
const DELIVER_AS: Record<PiKind, 'steer' | 'followUp'> = { phone: 'steer', peer: 'followUp', connector: 'followUp' };
const TOOLS = { list_sessions: listSessionsInput, send_message: sendMessageInput, status: z.object({}) };
// The delivery IDs kept: the host can send a delivery again after its answer wait, and Pi must get the text only once.
const DELIVERED_KEPT = 500;
// The outcome of a settled run from the last assistant message: stop or length is done, error is failed, and aborted is none.
export function piOutcome(branch: unknown): '' | 'done' | 'failed' {
  const entries = Array.isArray(branch) ? branch : [];
  for (let index = entries.length - 1; index >= 0; index--) {
    const message = entries[index]?.type === 'message' ? entries[index].message : null;
    if (message?.role !== 'assistant') continue;
    return ['stop', 'length'].includes(message.stopReason) ? 'done' : message.stopReason === 'error' ? 'failed' : '';
  }
  return '';
}

function defaults(): PiExtensionParts {
  const platform = process.platform;
  return { folder: dirname(fileURLToPath(import.meta.url)), recordsDir: piRecordsDir(process.env, undefined, platform), pid: process.pid,
    env: process.env, platform, startOf: platform === 'win32' ? windowsProcessStart : agyProcessStart, spawn: spawnChild, now: Date.now, callMs: CALL_MS };
}

const message = (error: unknown) => error instanceof Error ? error.message : String(error);

export function createPiExtension(given: Partial<PiExtensionParts> = {}) {
  return (pi: PiApi) => {
    try { setup(pi, { ...defaults(), ...given }); } catch { /* The extension stays off; Pi runs as before. */ }
  };
}

function setup(pi: PiApi, parts: PiExtensionParts) {
  const { folder, recordsDir, pid, env, platform, startOf, now } = parts;
  let session: { id: string; file?: string; cwd: string; title?: string } | undefined;
  let state: PiState = 'idle';
  let lastOutcome: '' | 'done' | 'failed' = '';
  let stateAtMs = now();
  let receiver = false;
  let reason = 'The Pi session has not started';
  let sidecar: Sidecar | undefined;
  let startTicks: Promise<string | null> | undefined;
  let writing: Promise<unknown> = Promise.resolve();
  const delivered = new Set<string>();
  const kittyWindowId = /^[0-9]{1,10}$/.test(env.KITTY_WINDOW_ID ?? '') ? env.KITTY_WINDOW_ID : undefined;
  const kittyListenOn = (env.KITTY_LISTEN_ON?.length ?? 0) <= 300 && AGY_LISTEN_ON.test(env.KITTY_LISTEN_ON ?? '') ? env.KITTY_LISTEN_ON : undefined;
  const wtSession = PI_WT_SESSION.test(env.WT_SESSION ?? '') ? env.WT_SESSION : undefined;
  const wtWindow = PI_WT_WINDOW.test(env.ASB_PI_WT_WINDOW ?? '') ? env.ASB_PI_WT_WINDOW : undefined;
  const fileOf = (id: string) => join(recordsDir, `${id}.json`);
  // Record writes and removals run in order, so a late write never brings back a removed record.
  const queue = (work: () => Promise<unknown>) => writing = writing.then(work).catch(() => {});

  const save = () => queue(async () => {
    const current = session;
    if (!current) return;
    const piStartTicks = await (startTicks ??= startOf(pid).catch(() => null));
    if (!piStartTicks || session !== current) return;
    await mkdir(recordsDir, { recursive: true, mode: 0o700 });
    if (platform !== 'win32') await chmod(recordsDir, 0o700);
    const record = { sessionId: current.id, sessionFile: current.file, cwd: current.cwd, state, lastOutcome, stateAtMs, piPid: pid, piStartTicks,
      kittyWindowId, kittyListenOn, wtSession, wtWindow, receiver };
    const file = fileOf(current.id);
    const temp = `${file}.${randomUUID()}.tmp`;
    try {
      await writeFile(temp, JSON.stringify(record), { mode: 0o600, flag: 'wx' });
      await rename(temp, file);
    } finally { await rm(temp, { force: true }); }
  });

  // Only this process's own record goes.
  const remove = (id: string) => queue(async () => {
    const record = JSON.parse(await readFile(fileOf(id), 'utf8'));
    if (record?.piPid === pid) await rm(fileOf(id), { force: true });
  });

  function onHost(item: Sidecar, value: ToExtension) {
    if (value.t === 'status') {
      receiver = value.receiver === true;
      reason = receiver ? '' : String(value.reason || 'ASB Bridge did not register this session');
      save();
    } else if (value.t === 'deliver') {
      const id = String(value.id);
      try {
        if (!delivered.has(id)) {
          pi.sendUserMessage(String(value.text), { deliverAs: DELIVER_AS[value.kind] ?? 'followUp' });
          delivered.add(id);
          if (delivered.size > DELIVERED_KEPT) delivered.delete(delivered.values().next().value!);
        }
        item.send({ t: 'delivered', id });
      } catch (error) { item.send({ t: 'refused', id, reason: message(error) }); }
    }
  }

  function configuredBun() {
    try {
      const bun = JSON.parse(readFileSync(join(folder, 'asb-bridge.json'), 'utf8'))?.bun;
      return typeof bun === 'string' && isAbsolute(bun) ? bun : 'bun';
    } catch { return 'bun'; }
  }

  // The messages and the end of a sidecar of an earlier session have no effect.
  function start(current: NonNullable<typeof session>) {
    let item: Sidecar;
    try {
      item = startSidecar({ spawn: parts.spawn, program: configuredBun(), file: join(folder, 'host.js'), env, name: 'Bun', callMs: parts.callMs,
        onMessage(value) { if (sidecar === item) onHost(item, value); },
        onDown(why) {
          if (sidecar !== item) return;
          sidecar = undefined;
          receiver = false;
          reason = why;
          save();
        } });
    } catch (error) {
      reason = message(error);
      save();
      return;
    }
    sidecar = item;
    item.send({ t: 'hello', sessionId: current.id, ...(current.file ? { sessionFile: current.file } : {}), cwd: current.cwd,
      ...(current.title ? { title: current.title } : {}), pid });
  }

  function stop() {
    sidecar?.stop();
    sidecar = undefined;
    receiver = false;
  }

  const call = (tool: string, args: unknown): Promise<Result> =>
    sidecar?.call(tool, args) ?? Promise.resolve({ ok: false, text: unavailable(reason) });

  const guard = (handler: Handler): Handler => async (event, ctx) => {
    try { await handler(event, ctx); } catch { /* No error may reach Pi. */ }
  };
  const setState = (next: PiState, outcome: typeof lastOutcome) => {
    state = next;
    lastOutcome = outcome;
    stateAtMs = now();
    save();
    sidecar?.send({ t: 'state', state: next });
  };

  pi.on('session_start', guard((_event, ctx) => {
    const manager = ctx.sessionManager;
    const id = String(manager.getSessionId());
    // A session switch in the same instance: the old record and sidecar go first.
    if (session && session.id !== id) {
      remove(session.id);
      stop();
    }
    session = undefined;
    if (!PI_SESSION_ID.test(id)) { reason = 'ASB cannot keep a record of this Pi session ID'; return; }
    const file = manager.getSessionFile?.();
    const title = manager.getSessionName?.();
    session = { id, cwd: String(ctx.cwd ?? manager.getCwd?.() ?? process.cwd()), ...(typeof file === 'string' ? { file } : {}),
      ...(typeof title === 'string' && title ? { title } : {}) };
    state = 'idle';
    lastOutcome = '';
    stateAtMs = now();
    save();
    start(session);
  }));
  pi.on('agent_start', guard(() => setState('working', '')));
  pi.on('agent_settled', guard((event, ctx) => setState('idle', event?.aborted ? '' : piOutcome(ctx?.sessionManager?.getBranch?.()))));
  pi.on('session_shutdown', guard(async () => {
    const current = session;
    session = undefined;
    stop();
    if (current) await remove(current.id);
  }));

  const descriptions = pluginToolDescriptions('Pi');
  for (const [name, schema] of Object.entries(TOOLS) as Array<[keyof typeof TOOLS, z.ZodType]>) {
    pi.registerTool({
      name, label: `ASB ${name.replace('_', ' ')}`, description: descriptions[name], parameters: z.toJSONSchema(schema, { io: 'input' }),
      async execute(_toolCallId: string, params: unknown) {
        const result = await call(name, params).catch((error) => ({ ok: false, text: message(error) }));
        return { content: [{ type: 'text', text: result.text }], details: {}, ...(result.ok ? {} : { isError: true }) };
      },
    });
  }
}

export default createPiExtension();
