// The chat view of one Codex rollout (contract P1), read-only: the newest user prompts, assistant text, and peer messages.
// Nothing is cached: the text exists only during the call.
import { cutText } from './activity-messages.mjs';
import { fitChatTurns } from './claude-chat.mjs';
import { readTail } from './codex-data.mjs';
import { isPhonePeer } from './claude-data.mjs';
import { applyPhoneAttachments } from './phone-files.mjs';

const MAX_TURNS = 30;
const MAX_TEXT = 2_000;
const MAX_NAME = 128;
const MAX_TAIL_BYTES = 8 * 1024 * 1024;
const PEER_PREFIX = '[ASB Bridge peer message';
// Shape of peerHeader in bridge/src/delivery.ts: [ASB Bridge peer message[ <inputId>] from [<name>, ]sessionId <id>. <hint>]
const PEER_HEADER = /^\[ASB Bridge peer message(?: \S+)? from (?:([^,\[\]\r\n]+), )?sessionId (\S+?)\. [^\]]+\]$/;
const SKIPPED_USER_PREFIXES = [
  '<codex_internal_context>',
  '<send_user_message_question_reply>',
  '<environment_context>',
  '<user_instructions>',
  '<turn_aborted>',
];

const recordAtMs = (record) => {
  const atMs = Date.parse(record?.timestamp);
  return Number.isFinite(atMs) ? atMs : 0;
};

// A peer message wrapped with peerHeader: returns the peer turn, or null when the first line does not match the header shape.
const peerTurn = (message, atMs) => {
  const newline = message.indexOf('\n');
  const header = (newline >= 0 ? message.slice(0, newline) : message).replace(/\r$/, '');
  const match = PEER_HEADER.exec(header);
  if (!match) return null;
  if (match[1] !== undefined && !match[1].trim()) return null;
  const rawName = match[1] !== undefined ? match[1].trim() : `sessionId ${match[2]}`;
  const name = [...rawName].slice(0, MAX_NAME).join('');
  if (!name) return null;
  const text = newline >= 0 ? message.slice(newline + 1) : '';
  return {
    role: 'peer',
    name,
    text,
    atMs,
    ...(isPhonePeer(name, text) ? { fromPhone: true } : {}),
  };
};

// The turns of one rollout text, oldest first, before the limit and the size cut. Pure: no I/O.
export function parseCodexChat(text = '', { tools = false } = {}) {
  const turns = [];
  let assistant = null;
  const flush = () => {
    if (!assistant) return;
    turns.push({ role: 'assistant', text: assistant.texts.join('\n\n'), atMs: assistant.atMs });
    assistant = null;
  };
  for (const line of String(text).split('\n')) {
    if (!line.trim()) continue;
    let record;
    try { record = JSON.parse(line); } catch { continue; }
    if (!record || typeof record !== 'object' || record.type !== 'event_msg') continue;
    const payload = record.payload;
    if (!payload || typeof payload !== 'object') continue;
    if (payload.type === 'user_message' && typeof payload.message === 'string') {
      const message = payload.message;
      // An image-only prompt gives an empty text: no turn, as the Claude reader has none for a user record without text.
      if (!message.trim()) continue;
      const atMs = recordAtMs(record);
      if (message.startsWith(PEER_PREFIX)) {
        const peer = peerTurn(message, atMs);
        flush();
        turns.push(peer || { role: 'user', text: message, atMs });
        continue;
      }
      if (SKIPPED_USER_PREFIXES.some((prefix) => message.startsWith(prefix))) continue;
      flush();
      turns.push({ role: 'user', text: message, atMs });
      continue;
    }
    if (payload.type === 'agent_message' && typeof payload.message === 'string' && payload.message.length > 0) {
      if (assistant) assistant.texts.push(payload.message);
      else assistant = { texts: [payload.message], atMs: recordAtMs(record) };
    }
  }
  flush();
  // Contract F: a phone turn's `Attached file:` lines lose the PC path; with `tools` they become `attachments`.
  return turns.map((raw) => {
    const turn = applyPhoneAttachments(raw, { tools });
    const points = [...turn.text];
    return { ...turn, text: cutText(turn.text), cut: points.length > MAX_TEXT };
  });
}

// The bytes of the route reply, `api` and a worst-case threadId included, so the whole reply stays under the cap.
const replyBytes = (turns, more) => Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), turns, more }));

// The reply body of the chat route: the newest `limit` turns of the rollout tail, and `more` when older turns exist.
export async function readCodexChat(rolloutPath, { limit = MAX_TURNS, tools = false } = {}) {
  if (typeof rolloutPath !== 'string' || rolloutPath.toLowerCase().endsWith('.zst')) {
    throw new Error('Compressed Codex rollouts are not supported for chat.');
  }
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const { text, size } = await readTail(rolloutPath, MAX_TAIL_BYTES);
  const turns = parseCodexChat(text, { tools });
  return fitChatTurns(turns.slice(-count), turns.length > count || size > MAX_TAIL_BYTES, replyBytes);
}
