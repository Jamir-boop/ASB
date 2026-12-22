// The Bun sidecar of the ASB Pi extension: one Bridge receiver for one Pi session, keyed by the Pi session ID.
// Policy, receipts, idle notices, limits, and hop chains stay in Bridge; the extension calls pi.sendUserMessage for each delivery.
import { homedir } from 'node:os';
import { dirname } from 'node:path';
import { piBridgeStateDir } from '../../src/platform-paths.mjs';
import { Bridge, type Host } from './bridge';
import { bridgeNameBase, uuid } from './claude';
import type { Inputs } from './desktop-input';
import { DeliveryRefused } from './delivery';
import { encode, readLines, unavailable, type PiKind, type PiState, type ToExtension, type ToHost } from './pi-protocol';
import { bridgeSocketDirectory, isWindows } from './platform';
import { readPluginConfig } from './plugin-config';
import { listSessionsInput } from './tool-inputs';
import { listSessions, sendMessage, statusBrief } from './tools';

export const piReceiverError = 'This Pi session has no active ASB receiver. The ASB Pi extension starts it when the session starts. No tool restarts it.';
// A connector attribution line (src/asb-server.mjs CONNECTOR_LINE), accepted in the old prefix or new suffix position.
const CONNECTOR_LINE = '[Sent from the connector account ';
const ANSWER_MS = 10_000;
// Not a DeliveryRefused: the deliver line is already in the pipe, so Bridge records the outcome as unknown and sends nothing again.
export const piAnswerTimeout = 'The Pi extension did not answer; delivery may be unknown';
const LATE_KEPT = 500;

export const piKind = (text: string, phone: boolean): PiKind => !phone ? 'peer'
  : text.startsWith(CONNECTOR_LINE) || text.slice(text.lastIndexOf('\n') + 1).includes(CONNECTOR_LINE) ? 'connector' : 'phone';

type Waiting = { resolve(): void; reject(error: Error): void; timer: ReturnType<typeof setTimeout> };

export function createPiHost({ sessionId, title, pid, send, wait = ANSWER_MS }: { sessionId: string; title?: string; pid: number;
  send(message: ToExtension): void; wait?: number }) {
  const waiting = new Map<string, Waiting>();
  const consumed: Array<{ id: string; clientId: string }> = [];
  // Deliveries past their answer wait: a late `delivered` still marks the input as consumed.
  const late = new Map<string, { id: string; clientId: string }>();
  let state: PiState = 'idle';
  // The input origin of the turn: a delivered input, or null for the owner at the Pi prompt.
  let latest: Inputs['latest'] = null;
  // A delivery that starts the next run (a phone message while idle, or any follow-up) is that run's origin.
  let nextRun: { id: string; clientId: string } | undefined;
  let closed = false;

  const host: Host = {
    entrypoint: 'pi-asb-bridge', transport: 'pi', remoteAgent: 'claude', identity: { pid },
    nameBase: cwd => bridgeNameBase('pi', title, cwd), extraRow: { piSessionId: sessionId }, receiverError: piReceiverError,
    async runtime() { return { status: state === 'working' ? 'busy' : 'idle', mode: 'unknown' }; },
    async inputs() { return { latest, consumed: consumed.splice(0) }; },
    async deliver(inputId, text, _message, _queue, phone) {
      if (closed) throw new DeliveryRefused('The Pi session ended.');
      const kind = piKind(text, Boolean(phone));
      const idle = state !== 'working';
      const row = { id: inputId, clientId: inputId };
      if (kind !== 'phone' || idle) nextRun = row;
      try {
        await new Promise<void>((resolve, reject) => {
          const timer = setTimeout(() => {
            waiting.delete(inputId);
            late.set(inputId, row);
            if (late.size > LATE_KEPT) late.delete(late.keys().next().value!);
            reject(new Error(piAnswerTimeout));
          }, wait);
          waiting.set(inputId, { resolve, reject, timer });
          send({ t: 'deliver', id: inputId, kind, text });
        });
      } catch (error) {
        if (nextRun === row) nextRun = undefined;
        throw error;
      }
      consumed.push(row);
      // A steer joins the current run; any other delivery becomes the origin when its run starts.
      if (!idle && kind === 'phone') latest = row;
      return { status: idle ? 'started' : 'steered', turnId: null };
    },
  };
  return {
    host,
    setState(next: PiState) {
      if (next === 'working') {
        latest = nextRun ?? null;
        nextRun = undefined;
      }
      state = next;
    },
    answer(message: Extract<ToHost, { t: 'delivered' | 'refused' }>) {
      const item = waiting.get(message.id);
      if (!item) {
        const row = late.get(message.id);
        late.delete(message.id);
        if (row && message.t === 'delivered') consumed.push(row);
        return;
      }
      waiting.delete(message.id);
      clearTimeout(item.timer);
      if (message.t === 'delivered') item.resolve();
      else item.reject(new DeliveryRefused(message.reason || 'Pi refused the message.'));
    },
    close() {
      closed = true;
      for (const [id, item] of waiting) {
        clearTimeout(item.timer);
        item.reject(new Error('The Pi session ended.'));
        waiting.delete(id);
      }
    },
  };
}

// The sidecar loop on stdin and stdout. It exits and unregisters on stdin EOF and on `shutdown`.
export function runPiHost({ input = process.stdin, write = (text: string) => { process.stdout.write(text); },
  folder = dirname(import.meta.path), exit = (code: number) => process.exit(code) } = {}) {
  const { claudeConfigDir, stateDir } = readPluginConfig(folder, piBridgeStateDir(process.env, homedir()));
  const send = (message: ToExtension) => { try { write(encode(message)); } catch { void shutdown(); } };
  let piHost: ReturnType<typeof createPiHost> | undefined;
  let bridge: Bridge | undefined;
  let sessionId = '';
  let reason = 'The Pi session did not start the ASB receiver';
  let starting: Promise<void> | undefined;
  let stopping: Promise<void> | undefined;

  async function start(hello: Extract<ToHost, { t: 'hello' }>) {
    sessionId = String(hello.sessionId);
    if (!uuid.safeParse(sessionId).success) reason = 'This Pi session ID is not a UUID';
    else {
      piHost = createPiHost({ sessionId, title: typeof hello.title === 'string' ? hello.title : undefined, pid: process.pid, send });
      try {
        bridge = new Bridge(sessionId, claudeConfigDir, stateDir, '', piHost.host);
        await bridge.start(isWindows() ? '' : bridgeSocketDirectory(), typeof hello.cwd === 'string' ? hello.cwd : process.cwd());
      } catch (error) {
        await bridge?.close().catch(() => {});
        bridge = undefined;
        reason = error instanceof Error && error.message ? error.message : piReceiverError;
      }
    }
    send({ t: 'ready' });
    send({ t: 'status', receiver: Boolean(bridge), reason: bridge ? '' : reason });
  }

  async function call(tool: string, args: unknown): Promise<{ ok: boolean; text: string }> {
    await starting;
    const active = bridge;
    if (!active || stopping) return { ok: false, text: unavailable(reason) };
    try {
      if (tool === 'list_sessions') {
        const { nameContains } = listSessionsInput.parse(args ?? {});
        return { ok: true, text: JSON.stringify(await listSessions(active.threadId, active.configDir, nameContains)) };
      }
      if (tool === 'send_message') return { ok: true, text: JSON.stringify(await sendMessage((args ?? {}) as Record<string, unknown>, () => active)) };
      if (tool === 'status') return { ok: true, text: JSON.stringify({ ...statusBrief(active), piSessionId: sessionId, registered: true }) };
      return { ok: false, text: `Unknown tool: ${tool}.` };
    } catch (error) {
      return { ok: false, text: error instanceof Error ? error.message : String(error) };
    }
  }

  function shutdown() {
    return stopping ??= (async () => {
      piHost?.close();
      await starting?.catch(() => {});
      await bridge?.close().catch(() => {});
      exit(0);
    })();
  }

  readLines<ToHost>(input, (message) => {
    if (message.t === 'hello') { starting ??= start(message); return; }
    if (message.t === 'delivered' || message.t === 'refused') { piHost?.answer(message); return; }
    if (message.t === 'shutdown') { void shutdown(); return; }
    if (message.t === 'call') {
      void call(String(message.tool), message.args).then((result) => send({ t: 'result', id: String(message.id), ...result }));
      return;
    }
    if (message.t === 'state' && (message.state === 'idle' || message.state === 'working')) {
      void (async () => {
        await starting;
        piHost?.setState(message.state);
        if (piHost && bridge && !stopping) await bridge.updateRuntime(await piHost.host.runtime());
      })().catch(() => {});
    }
  });
  input.once('end', () => { void shutdown(); });
  return { shutdown };
}

if (import.meta.main) {
  const { shutdown } = runPiHost();
  process.stdout.on('error', () => { void shutdown(); });
  process.once('SIGINT', () => { void shutdown(); });
  process.once('SIGTERM', () => { void shutdown(); });
}
