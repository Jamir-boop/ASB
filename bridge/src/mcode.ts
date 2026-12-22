import { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { Database } from 'bun:sqlite';
import { existsSync, mkdirSync } from 'node:fs';
import { readlink, rename, rm, writeFile } from 'node:fs/promises';
import { randomUUID } from 'node:crypto';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import { z } from 'zod';
import { MCODE_ENDED, MCODE_SESSION_ID, MCODE_WT_SESSION, MCODE_WT_WINDOW, mcodeBridgeId, mcodeDataDir, mcodeProcess, mcodeRecordsDir, mcodeStoreFile, mcodeWindowsProcess, mcodeWtFile, readMcodeRecords } from '../../src/mcode-live.mjs';
import { agyProcessStart, windowsProcessStart, type AgyIdentity, type AgyRecord } from '../../src/antigravity-data.mjs';
import { keeperFile, keeperParent, mcodeState } from './mcode-keeper';
import { mcodeMailboxDir } from '../../src/mcode-mailbox.mjs';
import { mcodeMessageInput, runConsoleHelper, type McodeConsoleOutcome } from '../../src/mcode-console.mjs';
import { Bridge, policySchema } from './bridge';
import { mcodeReceiverError, agyRuntime, cleanAgyMailbox, createAgyHost } from './agy-host';
import { peers, privateDirectory } from './claude';
import { isWindows } from './platform';
import { brief, listSessions, listSessionsInput, sendMessage, sendMessageInput, statusBrief } from './tools';
import { version } from './version';

const NO_RECORD = 'ASB has no mcode hook record for this process. The ASB mcode hook writes its first record on the first turn.';


function matching(records: AgyRecord[], identity: AgyIdentity) {
  // A child shares its root's process identity, but its hook must not move the receiver.
  return records.filter(row => !row.parentConversationId && row.agyPid === identity.agyPid && row.agyStartTicks === identity.agyStartTicks);
}

function newest(records: AgyRecord[]) {
  return records.sort((a, b) => b.stateAtMs - a.stateAtMs || b.createdAtMs - a.createdAtMs)[0];
}

// mcode sends no hook event when the user interrupts a turn, so its record stays working. The mcode store has the end of that turn.
function endedInStore(file: string, record: AgyRecord, now: number) {
  let store: Database | undefined;
  try {
    store = new Database(file, { readonly: true });
    const row = store.query('select status, updated_at_ms as at from local_runtime_sessions where session_id = ?')
      .get(record.conversationId) as { status: string; at: number } | null;
    // A new turn can write the row just before its new status, so wait one second. A hook of the ended turn can write its record
    // just after the row: without news for one minute, the store counts.
    return Boolean(row && MCODE_ENDED.includes(row.status) && now - row.at >= 1000
      && (row.at > record.stateAtMs || now - record.stateAtMs >= 60_000));
  } catch { return false; } // Without a readable store, only the hook events count.
  finally { store?.close(); }
}

function socketDirectory(env: NodeJS.ProcessEnv) {
  const directory = join(env.XDG_RUNTIME_DIR || `/tmp/asb-bridge-socks-${process.getuid!()}`, env.XDG_RUNTIME_DIR ? 'asb-bridge-socks' : '');
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  privateDirectory(directory);
  return directory;
}

// `id` is the mcode session ID (mvs_...); the Bridge thread ID is its UUID, mcodeBridgeId(id).
type Bound = { id: string; bridge: Bridge; host: ReturnType<typeof createAgyHost>; stateAtMs: number };

// The Windows Terminal window and tab of this mcode, from the env that mcode gives its MCP servers, for the engine's focus.
async function writeWt(dir: string, id: string, identity: AgyIdentity, env: NodeJS.ProcessEnv) {
  const wtWindow = MCODE_WT_WINDOW.test(env.ASB_MCODE_WT_WINDOW ?? '') ? env.ASB_MCODE_WT_WINDOW : undefined;
  const wtSession = MCODE_WT_SESSION.test(env.WT_SESSION ?? '') ? env.WT_SESSION : undefined;
  if (!wtWindow && !wtSession) return;
  const file = mcodeWtFile(dir, id), temp = `${file}.${randomUUID()}.tmp`;
  try {
    await writeFile(temp, JSON.stringify({ agyPid: identity.agyPid, agyStartTicks: identity.agyStartTicks, wtWindow, wtSession }), { flag: 'wx', mode: 0o600 });
    await rename(temp, file);
  } catch { /* No focus for this session. */ } finally { await rm(temp, { force: true }).catch(() => {}); }
}

export function bindMcode({ identity, env, home, kittyDelivery, pid = process.pid, now = Date.now, windows = isWindows(),
  recordsDir = mcodeRecordsDir(env, home), read = () => readMcodeRecords(recordsDir, home),
  startOf = windows ? windowsProcessStart : agyProcessStart, installed = () => true,
  // The helper ships next to this bundle (asb bridge install --mcode copies both).
  consoleInput = windows ? (record: AgyRecord, text: string) => runConsoleHelper(mcodeMessageInput(record, text),
    { helper: join(dirname(import.meta.path), 'asb-console-input.ps1') }) : undefined }:
  { identity: AgyIdentity | null; env: NodeJS.ProcessEnv; home: string; kittyDelivery: boolean; pid?: number; windows?: boolean; recordsDir?: string;
    now?: () => number; read?: () => Promise<AgyRecord[]>; startOf?: (pid: number) => Promise<string | null>; installed?: () => boolean;
    consoleInput?: (record: AgyRecord, text: string) => Promise<McodeConsoleOutcome> }) {
  const config = env.CLAUDE_CONFIG_DIR || join(home, '.claude');
  // Windows keeps the Bridge state in ASB's own state folder, as Pi does, so the user profile gets no `.local`.
  const state = mcodeState(env, home, windows);
  // Windows has no mailbox (no Stop-hook delivery): a message waits in the receiver until the session is idle.
  const mailbox = windows ? null : mcodeMailboxDir(env);
  const storeFile = mcodeStoreFile(mcodeDataDir({ env, homeDir: home }));
  const startedAtMs = now();
  const deadline = startedAtMs + 30_000;
  let resumeId = env.ASB_MCODE_SESSION;
  let resumeRecord: AgyRecord | undefined;
  let receiver: Bound | undefined;
  let polling: Promise<boolean> | undefined;
  let stopped = false;
  let sawRecord = false;
  let wtFor = '';
  let receiverError = identity ? 'Waiting for the mcode SessionStart hook record.' : 'ASB could not find the mcode parent process.';

  const live = async () => identity && await startOf(identity.agyPid).catch(() => null) === identity.agyStartTicks;
  // mcode delays SessionStart until the first turn. Never return to the launch ID after a hook.
  async function processRecords(identity: AgyIdentity) {
    const records = matching(await read(), identity);
    if (records.length) resumeId = undefined;
    if (!resumeId || !MCODE_SESSION_ID.test(resumeId)) return records;
    const id = resumeId;
    // A nested mcode inherits the outer session's environment.
    if (peers(config).some(peer => peer.pid !== pid && peer.sessionId === mcodeBridgeId(id))) {
      resumeId = undefined;
      return records;
    }
    if (!resumeRecord) {
      const workspace = windows ? process.cwd() : await readlink(`/proc/${identity.agyPid}/cwd`).catch(() => null);
      if (!workspace) return records;
      const stateAtMs = windows ? Math.floor(Number(identity.agyStartTicks) / 10000) - 11644473600000 : startedAtMs;
      resumeRecord = { ...identity, conversationId: id, workspace, event: 'SessionStart', state: 'done', stateAtMs, createdAtMs: stateAtMs };
    }
    return [resumeRecord];
  }
  // Keep stateAtMs of the hook: the host compares two reads, and mcode can change the store time of an idle session between them.
  const settled = (record: AgyRecord): AgyRecord => (record.state === 'working' || record.state === 'question')
    && endedInStore(storeFile, record, now()) ? { ...record, state: 'done', event: 'Stop' } : record;
  const readBound = async (id: string) => {
    if (!identity || !await live() || !installed()) return;
    const record = (await processRecords(identity)).find(row => row.conversationId === id);
    return record && settled(record);
  };

  async function release() {
    const old = receiver;
    receiver = undefined;
    if (!old) return;
    try {
      await old.host.close();
      await old.bridge.updateRuntime(agyRuntime(undefined));
    } finally { await old.bridge.close(); }
  }

  async function poll() {
    if (stopped) return false;
    if (!identity) return true; // The MCP tools can explain why no receiver is available.
    if (!await live() || !installed()) {
      receiverError = mcodeReceiverError;
      await release();
      return false;
    }
    const records = await processRecords(identity);
    const bound = receiver;
    // An unlabelled child can look like a newer root. Do not replace a live binding on activity alone.
    const record = bound ? records.find(row => row.conversationId === bound.id)
      ?? newest(records.filter(row => row.event === 'SessionStart' && row.stateAtMs > bound.stateAtMs)) : newest(records);
    if (!record) {
      if (!sawRecord && now() >= deadline) receiverError = NO_RECORD;
      await receiver?.host.poll(undefined);
      await receiver?.bridge.updateRuntime(agyRuntime(undefined));
      return true;
    }
    sawRecord = true;
    const id = record.conversationId;
    // Written once per session, also when no receiver starts: the engine focus needs only this file.
    if (wtFor !== id) { wtFor = id; await writeWt(recordsDir, id, identity, env); }
    if (receiver && receiver.id !== id) await release();
    if (!receiver) {
      if (peers(config).some(peer => peer.pid !== pid && peer.sessionId === mcodeBridgeId(id))) return true;
      const host = createAgyHost({ id, pid, state, mailbox, read: () => readBound(id), provider: 'mcode', kittyDelivery, now, consoleInput });
      let bridge: Bridge | undefined;
      try {
        bridge = new Bridge(mcodeBridgeId(id), config, state, '', host);
        await bridge.start(windows ? '' : socketDirectory(env), record.workspace);
      } catch {
        await bridge?.close().catch(() => {});
        receiverError = host.receiverError;
        return true;
      }
      receiver = { id, bridge, host, stateAtMs: record.stateAtMs };
      const otherReceivers = new Set(peers(config).filter(peer => peer.pid !== pid).map(peer => peer.sessionId));
      for (const own of records) {
        if (!otherReceivers.has(mcodeBridgeId(own.conversationId))) await cleanAgyMailbox(mailbox, own.conversationId);
      }
    }
    receiver.stateAtMs = Math.max(receiver.stateAtMs, record.stateAtMs);
    const current = settled(record);
    await receiver.host.poll(current);
    await receiver.bridge.updateRuntime(agyRuntime(current));
    return true;
  }

  function tick() {
    return polling ??= poll().finally(() => { polling = undefined; });
  }
  return {
    tick, live,
    current(meta: Record<string, unknown> | undefined) {
      if (!receiver || stopped) throw new Error(receiverError);
      return receiver.bridge;
    },
    async close() {
      stopped = true;
      await polling?.catch(() => {});
      await release();
    },
  };
}

function mcpServer(binding: ReturnType<typeof bindMcode>) {
  const server = new McpServer({ name: 'asb-bridge', version }, { instructions: 'Message other agents.' });
  const result = (value: unknown) => ({ content: [{ type: 'text' as const, text: JSON.stringify(value) }] });
  const current = async (meta: Record<string, unknown> | undefined) => {
    const initial = binding.current(meta);
    await binding.tick();
    const bridge = binding.current(meta);
    if (bridge !== initial) throw new Error('The MiniMax Code session changed. Nothing sent.');
    return bridge;
  };
  server.registerTool('list_sessions', { description: 'List ASB peers here and on other machines. Send by reference or by sessionId.',
    inputSchema: listSessionsInput, annotations: { readOnlyHint: true, openWorldHint: false } }, async ({ nameContains }, extra) => {
    const bridge = await current(extra._meta);
    return result(await listSessions(bridge.threadId, bridge.configDir, nameContains));
  });
  server.registerTool('send_message', { description: 'Send plain text to one ASB peer by reference or sessionId. notify_when_idle alone asks for an idle notice.',
    inputSchema: sendMessageInput, annotations: { openWorldHint: true } }, async (args, extra) => {
    const bridge = await current(extra._meta);
    return result(await sendMessage(args, () => bridge));
  });
  server.registerTool('status', { description: 'Show the ASB receiver and recent outcomes. Check unknown outcomes before resending.',
    inputSchema: {}, annotations: { readOnlyHint: true, openWorldHint: false } }, async (_args, extra) => result(statusBrief(await current(extra._meta))));
  server.registerTool('inbox', { description: 'Check the held count or ask the user to change the inbox policy. Held text stays out of context.',
    inputSchema: { view: z.enum(['policy', 'held']) }, annotations: { openWorldHint: false } }, async ({ view }, extra) => {
    const bridge = await current(extra._meta);
    if (view === 'held') return result({ heldCount: bridge.held().length });
    if (!server.server.getClientCapabilities()?.elicitation) throw new Error('This mcode client cannot show an ASB inbox policy dialog.');
    const answer = await server.server.elicitInput({ mode: 'form', message: `ASB Bridge inbox policy. Currently: ${bridge.policy()}.`,
      requestedSchema: { type: 'object', properties: { policy: { type: 'string', title: 'Inbox',
        enum: ['default', 'accept', 'hold', 'refuse'] } }, required: ['policy'] } });
    const active = binding.current(extra._meta);
    if (active !== bridge) throw new Error('The MiniMax Code session changed. No policy changed.');
    if (answer.action === 'accept') await active.setPolicy(policySchema.parse(answer.content?.policy));
    return result({ action: answer.action, ...brief(active.status()) });
  });

  return server;
}

async function main() {
  const env = process.env, home = homedir(), keeping = process.argv[2] === '--keep';
  const identity = keeping ? keeperParent.parse(JSON.parse(process.argv[3]!))
    : await (isWindows() ? mcodeWindowsProcess(process.pid) : mcodeProcess(process.pid));
  const installed = () => existsSync(import.meta.path);
  const file = identity && keeperFile(mcodeState(env, home), identity);
  const binding = bindMcode({ identity, env, home, kittyDelivery: true, installed });
  const server = keeping ? null : mcpServer(binding);
  const owner = keeping && file ? await file.published() : undefined;
  if (keeping && (!owner || owner.pid !== process.pid || await (isWindows() ? windowsProcessStart : agyProcessStart)(process.pid) !== owner.startTicks)) return;
  let timer: ReturnType<typeof setInterval>;
  let closing = false;
  async function shutdown(disconnected = true) {
    if (closing) return;
    closing = true;
    clearInterval(timer);
    try {
      await binding.close().catch(() => console.error('mcode Bridge cleanup failed.'));
      if (owner) file?.remove(owner);
      if (server && disconnected && file && await binding.live() && installed()) await file.start(import.meta.path, env);
    } catch {
      console.error('mcode keeper handover failed.');
    } finally {
      await server?.close();
      process.exit(0);
    }
  }
  const disconnect = () => { void shutdown(); };
  const update = () => {
    if (owner && !file?.matches(owner)) return disconnect();
    void binding.tick().then(live => { if (!live) return shutdown(false); }).catch(() => console.error('mcode Bridge poll failed.'));
  };
  process.on('SIGINT', disconnect);
  process.on('SIGTERM', disconnect);
  if (server) {
    server.server.onclose = disconnect;
    process.stdin.once('end', disconnect);
    await server.connect(new StdioServerTransport());
    // mcode starts the turn that proves a keeper delivery only after this connect.
    if (!closing) await file?.handover();
  }
  if (closing) return;
  timer = setInterval(update, 1000);
  update();
}

if (import.meta.main) await main();
