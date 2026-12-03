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

// The text of the `content` parts with an exact `type` (`text` for a user prompt; `Text` or `text` for assistant text).
const contentText = (content, types) => (Array.isArray(content) ? content : [])
  .filter((part) => part && typeof part === 'object' && types.includes(part.type) && typeof part.text === 'string')
  .map((part) => part.text)
  .join('\n');

// The turns of one rollout text, oldest first, before the limit and the size cut. Pure: no I/O.
export function parseCodexChat(text = '', { tools = false } = {}) {
  const turns = [];
  let assistant = null;
  let last = null; // the chat record accepted just before it, with its shape, for the cross-shape duplicate drop
  const flush = () => {
    if (!assistant) return;
    turns.push({ role: 'assistant', text: assistant.texts.join('\n\n'), atMs: assistant.atMs });
    assistant = null;
  };
  // A thread started on an older CLI and resumed on 0.173 has both shapes: drop only the same turn of the other shape.
  const keep = (shape, record) => {
    if (last && last.shape !== shape && last.role === record.role && last.text === record.text) return false;
    last = { shape, role: record.role, text: record.text };
    return true;
  };
  const addUser = (shape, message, atMs) => {
    // An image-only prompt gives an empty text: no turn, as the Claude reader has none for a user record without text.
    if (!message.trim()) return;
    let turn;
    if (message.startsWith(PEER_PREFIX)) {
      turn = peerTurn(message, atMs) || { role: 'user', text: message, atMs };
    } else {
      if (SKIPPED_USER_PREFIXES.some((prefix) => message.startsWith(prefix))) return;
      turn = { role: 'user', text: message, atMs };
    }
    if (!keep(shape, turn)) return;
    flush();
    turns.push(turn);
  };
  const addAssistant = (shape, message, atMs) => {
    if (!message.length || !keep(shape, { role: 'assistant', text: message })) return;
    if (assistant) assistant.texts.push(message);
    else assistant = { texts: [message], atMs };
  };
  for (const line of String(text).split('\n')) {
    if (!line.trim()) continue;
    let record;
    try { record = JSON.parse(line); } catch { continue; }
    if (!record || typeof record !== 'object' || record.type !== 'event_msg') continue;
    const payload = record.payload;
    if (!payload || typeof payload !== 'object') continue;
    if (payload.type === 'user_message' && typeof payload.message === 'string') {
      addUser('old', payload.message, recordAtMs(record));
      continue;
    }
    if (payload.type === 'agent_message' && typeof payload.message === 'string') {
      addAssistant('old', payload.message, recordAtMs(record));
      continue;
    }
    if (payload.type === 'item_completed') {
      const item = payload.item;
      if (!item || typeof item !== 'object') continue;
      if (item.type === 'UserMessage') addUser('new', contentText(item.content, ['text']), recordAtMs(record));
      // phase (`commentary`/`final_answer`) does not matter: any AgentMessage text is assistant text.
      else if (item.type === 'AgentMessage') addAssistant('new', contentText(item.content, ['Text', 'text']), recordAtMs(record));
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
