// Claude Code's side of the local peer transport: the session registry under $CLAUDE_CONFIG_DIR/sessions
// and the newline-delimited frames its inbox socket accepts. Neither is a published API. The wire format
// follows PeterSR's reverse-engineering, checked against the documented behaviour.
// https://code.claude.com/docs/en/cross-session-messaging#the-sessions-inbox-socket
// https://github.com/PeterSR/claude-code-socket-transport/tree/480bd83c0bf1c63161c5afdb0976bbff849c926b
import net from 'node:net';
import { randomBytes, randomUUID, timingSafeEqual } from 'node:crypto';
import { readFileSync, readdirSync, realpathSync, mkdirSync, writeFileSync, unlinkSync, renameSync } from 'node:fs';
import { join, basename } from 'node:path';
import { once } from 'node:events';
import { homedir } from 'node:os';
import { z } from 'zod';
import { BurstBudget } from './guard';
import { maxLineLength } from './tool-inputs';
import { checkPeerSocket, inboxPath, isWindows, keyName, listenPrivate, ownedJson, pidDomain, pipeProof, privateDirectory, processStart } from './platform';

export { checkSocket, ownedJson, privateDirectory, processStart } from './platform';

export const uuid = z.uuid();
export { maxLineLength };
const sendBudget = new BurstBudget();
export class SendRefused extends Error {}
const registry = z.object({
  pid: z.number().int().positive(), sessionId: uuid, messagingSocketPath: z.string(),
  name: z.string().default('Claude Code'), cwd: z.string(), status: z.string().default('unknown'),
  peerProtocol: z.literal(1), procStart: z.string().optional(),
  entrypoint: z.string().optional(), startedAt: z.number().int().nonnegative().optional(),
  peerFeatures: z.array(z.string()).default([]), bridgeSessionId: z.string().optional(),
  opencodeSessionId: z.string().optional(), agyConversationId: uuid.optional(), hostSessionId: z.string().optional(),
});
export type Peer = z.infer<typeof registry>;
export const modeSchema = z.enum(['prompting', 'bypass']);
const phoneInputSchema = z.strictObject({
  msgV: z.literal(1), type: z.literal('phone-input'), msg_id: uuid, from: z.string(), session_id: uuid,
  text: z.string().min(1).max(maxLineLength),
});
export type PhoneInputFrame = z.infer<typeof phoneInputSchema>;
export function supportsPhoneInput(peer: Peer) {
  return peer.peerFeatures.includes('phone-input')
    && ['codex-asb-bridge', 'opencode-asb-bridge', 'agy-asb-bridge', 'pi-asb-bridge', 'mcode-asb-bridge'].some(entrypoint => entrypoint === peer.entrypoint);
}

// Separate from peer user frames so an older receiver rejects it instead of showing raw text as a peer message.
export function phoneInputFrame(sender: Pick<Peer, 'messagingSocketPath'>, target: Pick<Peer, 'sessionId'>, id: string, text: string): PhoneInputFrame {
  return { msgV: 1, type: 'phone-input', msg_id: id, from: peerAddress(sender.messagingSocketPath), session_id: target.sessionId, text };
}

export const ownerName = /^(?:Phone|user)(-[0-9]+)?$/;
export const connectorName = /^Claude connector( \([a-z0-9-]{1,32}\))?(-[0-9]+)?$/;

export function verifyPhoneInput(frame: PhoneInputFrame, sender: Peer, targetSessionId: string) {
  return sender.entrypoint === 'asb-relay' && (ownerName.test(sender.name) || connectorName.test(sender.name))
    && frame.from === peerAddress(sender.messagingSocketPath)
    && frame.session_id === targetSessionId;
}

export const frameSchema = z.union([
  phoneInputSchema,
  z.object({ msgV: z.literal(1), type: z.literal('user'), msg_id: uuid, from: z.string(),
    session_id: uuid.optional(), priority: z.enum(['now', 'next', 'later']).optional(),
    file_attachments: z.array(z.unknown()).optional(),
    message: z.object({ role: z.literal('user'), content: z.string().min(1).max(maxLineLength) }) }),
  z.object({ msgV: z.literal(1), type: z.literal('control'), from: z.string(), session_id: uuid.optional(),
    action: z.literal('peer_message_status'), orig_msg_id: uuid,
    status: z.enum(['held', 'denied', 'expired', 'delivered', 'refused', 'dropped']), status_detail: z.string().optional(),
    reason: z.string().optional(), drop_reason: z.string().optional(), dropped_msg_ids: z.array(uuid).max(256).optional() }),
  z.object({ msgV: z.literal(1), type: z.literal('control'), from: z.string(), session_id: uuid.optional(),
    action: z.literal('notify_when_idle'), msg_id: uuid, from_mode: z.string().optional() }),
  z.object({ msgV: z.literal(1), type: z.literal('control'), from: z.string(), session_id: uuid.optional(),
    action: z.literal('peer_idle_notice'), msg_id: uuid.optional(), orig_msg_id: uuid,
    state: z.string(), finished_at: z.number().finite().nonnegative().optional(), detail: z.string().max(65536).optional(), from_mode: z.string().optional() }),
]);
export type Frame = z.infer<typeof frameSchema>;

export function peerAddress(path: string) {
  return 'uds:' + path.replace(/[^A-Za-z0-9:_/.\\-]/gu, part => Array.from(new TextEncoder().encode(part),
    byte => `%${byte.toString(16).toUpperCase().padStart(2, '0')}`).join(''));
}

export function socketPath(address: string) {
  if (!address.startsWith('uds:')) throw new Error('Invalid peer address');
  return decodeURIComponent(address.slice(4));
}

export function peers(configDir: string): Peer[] {
  const directory = join(configDir, 'sessions');
  let files: string[];
  try { files = readdirSync(directory); }
  catch (error) { if (error instanceof Error && 'code' in error && error.code === 'ENOENT') return []; throw error; }
  const result: Peer[] = [];
  for (const file of files.filter(name => /^[1-9][0-9]*\.json$/.test(name))) {
    try {
      const peer = registry.parse(ownedJson(join(directory, file), 256 * 1024));
      if (file !== `${peer.pid}.json`) continue;
      process.kill(peer.pid, 0);
      checkPeerSocket(peer.messagingSocketPath);
      if (peer.entrypoint !== 'asb-relay' && ownerName.test(peer.name.trim())) peer.name = `peer-${peer.name}`;
      result.push(peer);
    } catch { /* Ignore stale or incompatible session records. */ }
  }
  return result;
}

// A relay deletes every .sock file in its own folder, and a receiver row can carry any folder: only a native Claude row names a folder for a new receiver socket.
export function nativePeer(rows: Peer[]) {
  return rows.find(peer => peer.entrypoint !== 'asb-relay' && !peer.entrypoint?.endsWith('-asb-bridge'));
}

export function findPeer(configDir: string, sessionId: string): Peer {
  // ASB relay proxy rows stand for sessions on other machines; the Codex tools do not send to them.
  const matches = peers(configDir).filter(peer => peer.sessionId === sessionId && peer.entrypoint !== 'asb-relay');
  const peer = matches[0];
  if (!peer || matches.length !== 1) throw new Error('Claude session is unavailable or ambiguous; list sessions again');
  return peer;
}

// A /clear gives a Claude process a new sessionId but keeps its PID and start time, so stored
// references to a peer resolve by process identity, not by sessionId.
export function findPeerProcess(configDir: string, address: string, procStart: string | null): Peer {
  const matches = peers(configDir).filter(peer => peerAddress(peer.messagingSocketPath) === address && (peer.procStart ?? null) === procStart);
  if (matches.length !== 1) throw new Error('Claude process is unavailable or has restarted');
  return matches[0]!;
}

// The shared name rule of Codex and OpenCode rows: prefix, title slug of 22, else folder slug.
export function bridgeNameBase(prefix: string, title: string | undefined, cwd: string) {
  const name = trim(slug(title ?? '').slice(0, 22));
  if (name) return `${prefix}-${name}`;
  const folder = slug(basename(cwd)) || 'task';
  // A task folder comes from the opening prompt, so keep both ends: long ones differ at the tail.
  return `${prefix}-${folder.length <= 22 ? folder : `${trim(folder.slice(0, 14))}-${trim(folder.slice(-7))}`}`;
}

export function namedSession(configDir: string, prefix: string, title: string | undefined, cwd: string, sessionId: string) {
  return uniqueName(configDir, bridgeNameBase(prefix, title, cwd), sessionId);
}

function codexPrefix() {
  const home = slug(basename(process.env.CODEX_HOME ?? ''));
  return !home ? 'codex' : home.startsWith('codex') ? home : `codex-${home}`;
}

function slug(text: string) { return trim(text.toLowerCase().replace(/[^a-z0-9]+/g, '-')); }
function trim(part: string) { return part.replace(/^-+|-+$/g, ''); }

// Codex appends a line to session_index.jsonl when it names or renames a thread, so the last match wins.
function taskTitle(threadId: string) {
  let lines: string[];
  try { lines = readFileSync(join(process.env.CODEX_HOME ?? join(homedir(), '.codex'), 'session_index.jsonl'), 'utf8').split('\n'); }
  catch { return undefined; }
  let title: string | undefined;
  for (const line of lines.filter(line => line.includes(threadId))) {
    try {
      const row = JSON.parse(line);
      if (row?.id === threadId && typeof row.thread_name === 'string') title = row.thread_name;
    } catch { /* Ignore a malformed line. */ }
  }
  return title;
}

function nameBase(cwd: string, sessionId: string) {
  return bridgeNameBase(codexPrefix(), taskTitle(sessionId), cwd);
}

export function uniqueName(configDir: string, base: string, sessionId: string) {
  const taken = new Set(peers(configDir).filter(peer => peer.sessionId !== sessionId).map(peer => peer.name));
  if (ownerName.test(base)) base = `peer-${base}`;
  const candidates = [2, 4, 8].map(length => `${base}-${sessionId.slice(-length)}`);
  return candidates.find(name => !taken.has(name)) ?? `${base}-${sessionId}`;
}

// The key file of a row (S3b): Claude on Windows reads the peer token from it and sends it as the auth line.
export function writePeerKey(sessions: string, pid: number, socketPath: string, peerToken: string, procStart: string) {
  const path = join(sessions, keyName(pid, socketPath));
  const temporary = `${path}.tmp.${randomBytes(8).toString('hex')}`;
  const domain = pidDomain();
  writeFileSync(temporary, JSON.stringify({ peerToken, procStart, ...(domain ? { pidDomain: domain } : {}) }), { flag: 'wx', mode: 0o600 });
  renameSync(temporary, path);
  return path;
}

// A receiver cannot remove its own row and key file when it is killed (SIGTERM is a hard stop on Windows, and a crash on any system).
export function removeReceiverFiles(configDir: string, pid: number, procStart: string) {
  const path = join(configDir, 'sessions', `${pid}.json`);
  try {
    const row = z.object({ pid: z.literal(pid), procStart: z.literal(procStart), messagingSocketPath: z.string() }).parse(ownedJson(path, 256 * 1024));
    unlinkSync(path);
    removePeerKey(join(configDir, 'sessions', keyName(pid, row.messagingSocketPath)), procStart);
  } catch { /* Gone, or another process has the row now. */ }
}

// The row of a dead receiver stays visible while another process has its PID. Its files go; that process is never signaled.
// A row stays when its start time is missing or when the start time of the process cannot be read: neither proves that the
// receiver is gone (on Windows the read can fail for a live process). Only a start time that is read and differs removes it.
export async function removeStaleReceivers(configDir: string, threadId: string, entrypoint = 'codex-asb-bridge') {
  for (const row of peers(configDir)) {
    if (row.sessionId !== threadId || row.entrypoint !== entrypoint || !row.procStart) continue;
    const started = await processStart(row.pid).catch(() => undefined);
    if (started !== undefined && started !== row.procStart) removeReceiverFiles(configDir, row.pid, row.procStart);
  }
}

// Only while the key still belongs to this process: a reused PID writes its own key under the same name.
export function removePeerKey(path: string, procStart: string) {
  try { if (z.object({ procStart: z.string() }).parse(ownedJson(path, 4096)).procStart === procStart) unlinkSync(path); }
  catch { /* Already gone. */ }
}

export type RegisterIdentity = {
  pid: number;
  procStart?: string;
  entrypoint?: string;
  nameBase?: (cwd: string, sessionId: string) => string;
  extra?: Record<string, unknown>;
};

// The receiver's inbox checks the auth line with peerToken; Windows always needs one (plan 17.2).
// The identity defaults to this process and the Codex entrypoint. OpenCode passes its placeholder PID.
export async function register(configDir: string, sessionId: string, address: string, cwd: string, status: string,
  peerToken = isWindows() ? randomBytes(16).toString('hex') : undefined,
  identity: RegisterIdentity = { pid: process.pid, entrypoint: 'codex-asb-bridge' }) {
  const sessions = join(configDir, 'sessions');
  mkdirSync(sessions, { recursive: true, mode: 0o700 });
  const directory = realpathSync(sessions);
  privateDirectory(directory);
  const pid = identity.pid;
  const entrypoint = identity.entrypoint ?? 'codex-asb-bridge';
  const nameOf = identity.nameBase ?? nameBase;
  const path = join(directory, `${pid}.json`);
  let base = nameOf(cwd, sessionId);
  const domain = pidDomain();
  const record = { pid, sessionId, cwd, name: uniqueName(configDir, base, sessionId),
    startedAt: Date.now(), procStart: identity.procStart ?? await processStart(pid), peerProtocol: 1,
    ...(domain ? { pidDomain: domain } : {}),
    kind: 'interactive', entrypoint, messagingSocketPath: socketPath(address),
    status, statusUpdatedAt: Date.now(), peerFeatures: ['notify_idle', 'phone-input'], ...(identity.extra ?? {}) };
  const keyPath = peerToken ? writePeerKey(directory, pid, record.messagingSocketPath, peerToken, record.procStart) : undefined;
  try { writeFileSync(path, JSON.stringify(record), { flag: 'wx', mode: 0o600 }); }
  catch (error) { if (keyPath) removePeerKey(keyPath, record.procStart); throw error; }
  const check = () => {
    const current = z.object({ sessionId: uuid, procStart: z.string() }).parse(ownedJson(path, 256 * 1024));
    if (current.sessionId !== sessionId || current.procStart !== record.procStart) throw new Error('Receiver registration changed');
  };
  return {
    peerToken,
    close() {
      try { check(); unlinkSync(path); }
      finally { if (keyPath) removePeerKey(keyPath, record.procStart); }
    },
    update(status: string, renamed = false) {
      check();
      if (record.status === status && !renamed) return;
      // A new task gets its title during its first turn. Keep the name while its base holds, so the suffix does not flap.
      const next = nameOf(cwd, sessionId);
      if (next !== base) { base = next; record.name = uniqueName(configDir, base, sessionId); }
      if (record.status !== status) {
        record.status = status;
        record.statusUpdatedAt = Date.now();
      }
      const temporary = `${path}.${randomUUID()}.tmp`;
      writeFileSync(temporary, JSON.stringify(record), { flag: 'wx', mode: 0o600 });
      renameSync(temporary, path);
    },
  };
}

// The first line of a connection when the receiver has a key file (S3b).
export function authorized(value: unknown, token: string) {
  const given = z.object({ type: z.literal('auth'), token: z.string() }).safeParse(value).data?.token;
  if (given === undefined) return false;
  const [left, right] = [Buffer.from(given), Buffer.from(token)];
  return left.length === right.length && timingSafeEqual(left, right);
}

// With options.token every connection must start with the auth line; Windows always needs it. Elsewhere Claude
// sends the line only when the receiver has a key file, and the inbox ignores it as an invalid frame.
export async function inbox(directory: string, receive: (frame: Frame) => void, fileName = `${process.pid}.sock`, options: { token?: string } = {}) {
  const token = options.token;
  if (isWindows() && !token) throw new Error('A Windows inbox needs a peer token');
  if (!isWindows()) privateDirectory(directory);
  const path = inboxPath(directory, fileName);
  const sockets = new Set<net.Socket>();
  const server = net.createServer(socket => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
    socket.on('error', () => {});
    socket.setEncoding('utf8');
    const deadline = setTimeout(() => socket.destroy(), 30000);
    socket.once('close', () => clearTimeout(deadline));
    let buffer = '';
    let open = !token;
    socket.on('data', chunk => {
      buffer += chunk;
      let end: number;
      while ((end = buffer.indexOf('\n')) !== -1) {
        if (end > maxLineLength) return void socket.destroy();
        const line = buffer.slice(0, end);
        buffer = buffer.slice(end + 1);
        if (!open) {
          try { open = authorized(JSON.parse(line), token!); } catch { /* Not JSON: refused below. */ }
          if (!open) return void socket.destroy();
          continue;
        }
        clearTimeout(deadline);
        try {
          const parsed = frameSchema.safeParse(JSON.parse(line));
          if (parsed.success) receive(parsed.data);
        } catch { socket.destroy(); return; }
      }
      if (buffer.length > maxLineLength) socket.destroy();
    });
  });
  await listenPrivate(server, path);
  return {
    address: peerAddress(path),
    close: () => new Promise<void>((resolve, reject) => {
      for (const socket of sockets) socket.destroy();
      server.close(error => error ? reject(error) : resolve());
    }),
  };
}

export function senderMode(text: string) {
  const envelope = /^<cross-session-message\s[^>]*>/.exec(text)?.[0];
  return envelope?.match(/\sfrom-mode="([^"]*)"/)?.[1];
}

export function hopChain(text: string) {
  const value = /^<cross-session-message\s[^>]*>/.exec(text)?.[0].match(/\shop-chain="([a-f0-9]{24}(?:,[a-f0-9]{24}){0,31})"/)?.[1];
  return value?.split(',') ?? [];
}

// fromName must be the registered name: the receiver replies to what its ListAgents listing shows.
export function userFrame(peer: Pick<Peer, 'sessionId'>, address: string, fromName: string, fromSession: string, id: string, text: string, mode: string, token: string | null, previous: string[] = []) {
  const body = text.replaceAll('</cross-session-message', '<\\/cross-session-message');
  const chain = [...previous, ...(token ? [token] : [])].slice(-32).join(',');
  return { msgV: 1, msg_id: id, type: 'user', priority: 'next', from: address,
    session_id: peer.sessionId, message: { role: 'user', content:
      `<cross-session-message from="${address}" from-session="${fromSession}"${chain ? ` hop-chain="${chain}"` : ''} from-name="${fromName}"${modeSchema.safeParse(mode).success ? ` from-mode="${mode}"` : ''}>\n${body}\n</cross-session-message>` } };
}

export function accountReceipt(peer: Peer, status: string, previous: string) {
  const key = `${peer.messagingSocketPath}:${peer.procStart ?? ''}`;
  if (status === 'held' && previous !== 'held') sendBudget.credit(key);
  else if (status === 'delivered' && previous === 'held') sendBudget.debit(key);
}

export async function sendFrames(configDir: string, peer: Peer, frames: unknown[], options: { canWrite?: () => boolean; timeoutMs?: number; prove?: boolean } = {}) {
  const lines = frames.map(serializeFrame);
  const users = frames.filter(frame => frameSchema.safeParse(frame).data?.type === 'user').length;
  const budgetKey = `${peer.messagingSocketPath}:${peer.procStart ?? ''}`;
  let reserved = 0;
  for (; reserved < users; reserved++) {
    if (!sendBudget.reserve(budgetKey)) {
      for (let count = 0; count < reserved; count++) sendBudget.credit(budgetKey);
      throw new SendRefused('Too many messages to this session just now: its 30-message burst budget is exhausted. Nothing sent; batch the remaining text or wait.');
    }
  }
  let written = false;
  try {
    if (peer.procStart && await processStart(peer.pid) !== peer.procStart) throw new Error('Peer process identity changed; list sessions again');
    checkPeerSocket(peer.messagingSocketPath);
    const token = peerKey(configDir, peer);
    // One deadline for the connect (or the proof) and the write, so a receiver that stops reading cannot hold the sender.
    const signal = AbortSignal.timeout(options.timeoutMs ?? 5000);
    if (options.prove && isWindows()) {
      // Any process can serve a free pipe name, so the bytes go only through a handle whose server is the registry process.
      const pipe = pipeProof(peer.messagingSocketPath, peer.pid, peer.procStart ?? '');
      try {
        if (options.canWrite && !options.canWrite()) return false;
        signal.throwIfAborted();
        written = true;
        await pipe.write(Buffer.from((token ? JSON.stringify({ type: 'auth', token }) + '\n' : '') + lines.map(line => line + '\n').join('')), signal);
        await Bun.sleep(150);
        return true;
      } finally { pipe.close(); }
    }
    const socket = net.createConnection(peer.messagingSocketPath);
    let socketError: Error | undefined;
    socket.on('error', error => { socketError = error; });
    try {
      await once(socket, 'connect', { signal });
      if (options.canWrite && !options.canWrite()) return false;
      signal.throwIfAborted();
      if (token) socket.write(JSON.stringify({ type: 'auth', token }) + '\n');
      written = true;
      await new Promise<void>((resolve, reject) => {
        const abort = () => reject(signal.reason);
        signal.addEventListener('abort', abort, { once: true });
        socket.write(lines.map(line => line + '\n').join(''), error => {
          signal.removeEventListener('abort', abort);
          if (error) reject(error); else resolve();
        });
      });
      // Claude's macOS receiver can lose the last frame on an immediate half-close.
      await Bun.sleep(150);
      if (socketError) throw socketError;
      socket.end();
      return true;
    } finally { socket.destroy(); }
  } finally {
    if (!written) for (let count = 0; count < reserved; count++) sendBudget.credit(budgetKey);
  }
}

// The token of a peer's key file. Claude on Windows always writes one; elsewhere a missing key sends without auth.
export function peerKey(configDir: string, peer: Pick<Peer, 'pid' | 'messagingSocketPath' | 'procStart'>) {
  try {
    const key = z.object({ peerToken: z.string().regex(/^[a-f0-9]{32}$/), procStart: z.string().optional(), procStartFt: z.string().optional() })
      .parse(ownedJson(join(configDir, 'sessions', keyName(peer.pid, peer.messagingSocketPath)), 4096));
    // Claude Code 2.1.304 on Windows writes the start time as procStartFt in its key file.
    if (peer.procStart && (key.procStartFt ?? key.procStart) !== peer.procStart) throw new Error('Claude peer key belongs to a different process');
    return key.peerToken;
  } catch (error) {
    if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) throw error;
    if (isWindows()) throw new Error('Claude peer key is missing; list sessions again');
    return undefined;
  }
}

export function serializeFrame(frame: unknown) {
  const line = JSON.stringify(frame);
  if (typeof line !== 'string') throw new Error('Invalid outgoing frame');
  if (line.length > maxLineLength) throw new SendRefused(`Message too large: serialized length ${line.length} exceeds ${maxLineLength} characters; nothing sent`);
  return line;
}
