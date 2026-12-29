// Persistent Bun worker driving the real baseline 1.26.0 Bridge with a scriptable Host
// for Step 2 two-way differential oracle, mixed TS<->Rust pairs, and shared-DB tests.
// Protocol: one JSON command per line on stdin, one JSON reply per line on stdout.
// Usage: ASB_BASELINE=/path/to/baseline-1.26 bun tests/fixtures/bridge-core-peer.mjs

import path from 'node:path';

const baseline = process.env.ASB_BASELINE;
if (!baseline) {
  console.error('Set ASB_BASELINE');
  process.exit(1);
}

const load = (name) => import(path.resolve(baseline, 'bridge/src', name));
const { Bridge } = await load('bridge.ts');
const { SendRefused } = await load('claude.ts');
const { DeliveryRefused } = await load('delivery.ts');

let bridge = null;
let hostState = null;

function defaultHostState(opts) {
  return {
    entrypoint: opts.entrypoint ?? 'codex-asb-bridge',
    transport: opts.transport ?? 'desktop',
    remoteAgent: opts.remoteAgent ?? 'codex',
    pid: opts.pid ?? process.pid,
    runtime: { status: 'idle', mode: 'prompting' },
    runtimeErr: null,
    inputs: { latest: null, consumed: [], lost: [], withdrawn: [] },
    inputsErr: null,
    inputsDelayMs: 0,
    deliver: { kind: 'ok', status: 'started', turnId: null },
    agyCheckpoint: undefined,
    submissions: [],
  };
}

function makeHost(state) {
  return {
    get entrypoint() { return state.entrypoint; },
    get transport() { return state.transport; },
    get remoteAgent() { return state.remoteAgent; },
    get identity() { return { pid: state.pid }; },
    receiverError: 'This Codex task has no active receiver or has more than one registration. The receiver starts at the first turn '
      + 'and when Codex loads a task that registered before. If it stays inactive during a turn, the plugin hooks are not trusted '
      + 'or the SessionStart hook failed: ask the user to check hook trust. No tool restarts it.',
    async runtime() {
      if (state.runtimeErr) throw new Error(state.runtimeErr);
      return state.runtime;
    },
    async inputs(_awaiting) {
      if (state.inputsDelayMs > 0) await Bun.sleep(state.inputsDelayMs);
      if (state.inputsErr) throw new Error(state.inputsErr);
      const { latest, consumed, lost, withdrawn } = state.inputs;
      return {
        latest: latest === 'unknown' ? undefined : latest,
        consumed,
        lost,
        withdrawn,
      };
    },
    async deliver(inputId, text, namedMessage, agyQueue, phone) {
      const agyExpiresAt = agyQueue ? agyQueue.expiresAt : null;
      if (state.agyCheckpoint !== undefined && agyQueue) {
        agyQueue.checkpoint(state.agyCheckpoint);
      }
      if (state.deliver.kind === 'ok') {
        state.submissions.push({
          inputId,
          text,
          namedMessage: Boolean(namedMessage),
          phone: Boolean(phone),
          agyExpiresAt,
        });
        return { status: state.deliver.status, turnId: state.deliver.turnId ?? null };
      }
      if (state.deliver.kind === 'refused') {
        throw new DeliveryRefused(state.deliver.message ?? 'refused');
      }
      state.submissions.push({
        inputId,
        text,
        namedMessage: Boolean(namedMessage),
        phone: Boolean(phone),
        agyExpiresAt,
      });
      throw new Error(state.deliver.message ?? 'failed');
    },
  };
}

const commands = {
  pid: () => process.pid,
  open: (opts) => {
    if (opts.env) {
      for (const [key, value] of Object.entries(opts.env)) {
        if (value === null) delete process.env[key];
        else process.env[key] = String(value);
      }
    }
    hostState = defaultHostState(opts);
    const host = makeHost(hostState);
    bridge = new Bridge(opts.threadId, opts.configDir, opts.stateDir, opts.ipcPath, host);
    return { pid: process.pid };
  },
  host: (patch) => {
    if (!hostState) throw new Error('Bridge not open');
    if (patch.transport !== undefined) hostState.transport = patch.transport;
    if (patch.runtime !== undefined) hostState.runtime = patch.runtime;
    if (patch.runtimeErr !== undefined) hostState.runtimeErr = patch.runtimeErr;
    if (patch.inputs !== undefined) hostState.inputs = patch.inputs;
    if (patch.inputsErr !== undefined) hostState.inputsErr = patch.inputsErr;
    if (patch.inputsDelayMs !== undefined) hostState.inputsDelayMs = patch.inputsDelayMs;
    if (patch.deliver !== undefined) hostState.deliver = patch.deliver;
    if ('agyCheckpoint' in patch) hostState.agyCheckpoint = patch.agyCheckpoint === 'unset' ? undefined : patch.agyCheckpoint;
    return null;
  },
  submissions: () => {
    if (!hostState) return [];
    return hostState.submissions.splice(0);
  },
  beginSession: ({ expected }) => expected === undefined ? bridge.beginSession() : bridge.beginSession(expected) ?? null,
  session: () => bridge.session() ?? null,
  endSession: () => bridge.endSession() ?? null,
  setTarget: ({ kind, path: p }) => { bridge.setTarget({ kind, path: p }); return null; },
  target: () => bridge.target(),
  start: async ({ directory, cwd, generation }) => {
    await bridge.start(directory, cwd, generation ?? undefined);
    return { replyAddress: bridge.status().replyAddress };
  },
  updateRuntime: async ({ status, mode, approval, renamed }) => {
    const state = approval === undefined || approval === null ? { status, mode } : { status, mode, approval };
    await bridge.updateRuntime(state, Boolean(renamed));
    return null;
  },
  setWaits: ({ approvals, questions, approvalAt, questionAt }) => {
    bridge.setWaits({ approvals, questions, approvalAt: approvalAt ?? null, questionAt: questionAt ?? null });
    return null;
  },
  setPolicy: async ({ policy }) => {
    await bridge.setPolicy(policy);
    return null;
  },
  policy: () => bridge.policy(),
  held: () => bridge.held(),
  sendMessage: ({ sessionId, text, notifyWhenIdle }) =>
    bridge.sendMessage(sessionId, text ?? undefined, Boolean(notifyWhenIdle)),
  sendReference: ({ reference, text, notifyWhenIdle }) =>
    bridge.sendReference(reference, text ?? undefined, Boolean(notifyWhenIdle)),
  status: () => bridge.status(),
  drain: async () => {
    await bridge.exclusive(async () => {});
    return null;
  },
  close: async () => {
    if (bridge) {
      await bridge.close();
    }
    return null;
  },
};

const pending = new Map();

const runCommand = async (command, args) => {
  try {
    const value = await commands[command](args);
    return { ok: true, value: value ?? null };
  } catch (error) {
    return {
      ok: false,
      error: error instanceof Error ? error.message : String(error),
      refused: error instanceof SendRefused,
    };
  }
};

const say = (value) => process.stdout.write(`${JSON.stringify(value)}\n`);
say({ ready: true, pid: process.pid });

for await (const line of console) {
  if (!line.trim()) continue;
  const { command, ...args } = JSON.parse(line);
  if (command === 'exit') {
    if (bridge) await bridge.close().catch(() => {});
    say({ ok: true, value: null });
    process.exit(0);
  }
  if (command === 'spawn') {
    pending.set(args.tag, runCommand(args.inner, args.args ?? {}));
    say({ ok: true, value: null });
    continue;
  }
  if (command === 'await') {
    const task = pending.get(args.tag);
    pending.delete(args.tag);
    say(await task);
    continue;
  }
  say(await runCommand(command, args));
}
