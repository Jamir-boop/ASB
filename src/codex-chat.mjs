// The chat view of one Codex rollout (contract P1), read-only: the newest user prompts, assistant text, and peer messages.
// Nothing is cached: the text exists only during the call.
import { createReadStream, promises as fs } from 'node:fs';
import { pipeline } from 'node:stream/promises';
import zlib from 'node:zlib';
import { cutText } from './activity-messages.mjs';
import { fitChatTurns } from './claude-chat.mjs';
import { readTail } from './codex-data.mjs';
import { isPhonePeer } from './claude-data.mjs';
import { applyPhoneAttachments } from './phone-files.mjs';

const MAX_TURNS = 30;
const MAX_TEXT = 2_000;
const MAX_NAME = 128;
const MAX_TAIL_BYTES = 8 * 1024 * 1024;
// A long log keeps only its newest turns; the reply takes the newest `limit` of them.
const MAX_KEPT_TURNS = 200;
// A compressed log cannot seek, so a very large one is read whole: this cap stops the stream, and the newest part may be lost.
const MAX_DECOMPRESSED_BYTES = 256 * 1024 * 1024;
const MAX_STREAM_LINE_BYTES = 4 * 1024 * 1024;
const STREAM_YIELD_LINES = 2_000;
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
// A line without one of these record types is not parsed: tool output and other lines never reach JSON.parse.
const RECORD_MARKER = /"(?:user_message|agent_message|item_completed)"/;
const CAP_REACHED = new Error('The Codex chat read reached its decompressed byte cap.');

const chatMetrics = { decompressions: 0, decompressedBytes: 0 };

// The counts of the chat reader of compressed logs, for one measurement by the lead (no logs).
export function getCodexChatStats() {
  return { ...chatMetrics };
}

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

// The turn as it is kept: the phone attachments of the reply are applied later, so one parse serves `tools` on or off.
const keptTurn = (turn) => {
  const points = [...turn.text];
  return { ...turn, text: cutText(turn.text), cut: points.length > MAX_TEXT };
};

// The turns of one rollout, fed one line at a time, oldest first, before the limit and the size cut. Keeps the newest
// MAX_KEPT_TURNS finished turns only. Pure: no I/O.
function codexChatParser() {
  const turns = [];
  let dropped = false;
  let assistant = null;
  let assistantUnits = 0; // an upper bound of the code points of the joined assistant text
  let last = null; // the chat record accepted just before it, with its shape, for the cross-shape duplicate drop
  const push = (turn) => {
    turns.push(keptTurn(turn));
    if (turns.length > MAX_KEPT_TURNS) { turns.shift(); dropped = true; }
  };
  const flush = () => {
    if (!assistant) return;
    push({ role: 'assistant', text: assistant.texts.join('\n\n'), atMs: assistant.atMs });
    assistant = null;
    assistantUnits = 0;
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
    push(turn);
  };
  const addAssistant = (shape, message, atMs) => {
    if (!message.length || !keep(shape, { role: 'assistant', text: message })) return;
    if (!assistant) { assistant = { texts: [], atMs }; assistantUnits = 0; }
    assistant.texts.push(message);
    assistantUnits += message.length;
    // More than 2 units per code point: past this the kept text is only the first MAX_TEXT points, so join and cut once here.
    if (assistantUnits > 2 * MAX_TEXT) {
      assistant.texts = [cutText(assistant.texts.join('\n\n'))];
      assistantUnits = MAX_TEXT;
    }
  };
  // One rollout line; a line without a chat record marker is skipped before JSON.parse.
  const line = (text) => {
    if (!text.trim() || !RECORD_MARKER.test(text)) return;
    let record;
    try { record = JSON.parse(text); } catch { return; }
    if (!record || typeof record !== 'object' || record.type !== 'event_msg') return;
    const payload = record.payload;
    if (!payload || typeof payload !== 'object') return;
    if (payload.type === 'user_message' && typeof payload.message === 'string') {
      addUser('old', payload.message, recordAtMs(record));
      return;
    }
    if (payload.type === 'agent_message' && typeof payload.message === 'string') {
      addAssistant('old', payload.message, recordAtMs(record));
      return;
    }
    if (payload.type === 'item_completed') {
      const item = payload.item;
      if (!item || typeof item !== 'object') return;
      if (item.type === 'UserMessage') addUser('new', contentText(item.content, ['text']), recordAtMs(record));
      // phase (`commentary`/`final_answer`) does not matter: any AgentMessage text is assistant text.
      else if (item.type === 'AgentMessage') addAssistant('new', contentText(item.content, ['Text', 'text']), recordAtMs(record));
    }
  };
  const finish = () => {
    flush();
    return { turns, dropped };
  };
  return { line, finish };
}

// The turns of one rollout text, oldest first, before the limit and the size cut. Pure: no I/O.
export function parseCodexChat(text = '', { tools = false } = {}) {
  const parser = codexChatParser();
  for (const line of String(text).split('\n')) parser.line(line);
  // Contract F: a phone turn's `Attached file:` lines lose the PC path; with `tools` they become `attachments`.
  return parser.finish().turns.map((turn) => applyPhoneAttachments(turn, { tools }));
}

// The bytes of the route reply, `api` and a worst-case threadId included, so the whole reply stays under the cap.
const replyBytes = (turns, more) => Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), turns, more }));

// The turns of a compressed log (`<rolloutPath>.zst`, while the plain log is gone), one line at a time through the async zstd
// stream. Throws when the stream fails or when Node has no zstd. The event loop gets a turn every STREAM_YIELD_LINES lines.
// shortcut: the stream stops at MAX_DECOMPRESSED_BYTES, so the newest part of a very large log can be lost (`more` stays true).
// shortcut: a line longer than MAX_STREAM_LINE_BYTES is skipped (a huge tool output), upgrade if a chat line can be that long.
async function readCompressedTurns(filePath) {
  if (typeof zlib.createZstdDecompress !== 'function') {
    throw new Error('Compressed Codex rollouts need a Node.js with zlib zstd support (22.15 or later).');
  }
  chatMetrics.decompressions += 1;
  const parser = codexChatParser();
  let decompressed = 0;
  let capped = false;
  let sinceYield = 0;
  let pending = [];
  let pendingBytes = 0;
  let skipping = false;
  const take = (piece) => {
    if (!skipping && pendingBytes + piece.length > MAX_STREAM_LINE_BYTES) {
      skipping = true;
      pending = [];
      pendingBytes = 0;
    }
    if (skipping) return;
    pending.push(piece);
    pendingBytes += piece.length;
  };
  const end = () => {
    if (!skipping) parser.line(Buffer.concat(pending).toString('utf8'));
    skipping = false;
    pending = [];
    pendingBytes = 0;
  };
  try {
    await pipeline(createReadStream(filePath), zlib.createZstdDecompress(), async (stream) => {
      for await (const chunk of stream) {
        if (decompressed + chunk.length > MAX_DECOMPRESSED_BYTES) {
          chatMetrics.decompressedBytes += MAX_DECOMPRESSED_BYTES - decompressed;
          throw CAP_REACHED;
        }
        decompressed += chunk.length;
        let from = 0;
        for (let newline = chunk.indexOf(10); newline >= 0; newline = chunk.indexOf(10, from)) {
          take(chunk.subarray(from, newline));
          end();
          sinceYield += 1;
          if (sinceYield >= STREAM_YIELD_LINES) {
            sinceYield = 0;
            await new Promise((resolve) => setImmediate(resolve));
          }
          from = newline + 1;
        }
        // A copy, so a kept piece does not hold the whole decompressed chunk.
        if (from < chunk.length) take(Buffer.from(chunk.subarray(from)));
      }
    });
  } catch (error) {
    if (error !== CAP_REACHED) throw error;
    capped = true;
  }
  chatMetrics.decompressedBytes += decompressed;
  if (!capped) end();
  const { turns, dropped } = parser.finish();
  return { turns, more: capped || dropped };
}

// The turns of a plain log (its last 8 MiB), and `more` when the log is larger than that.
async function readPlainTurns(filePath) {
  const { text, size } = await readTail(filePath, MAX_TAIL_BYTES);
  const parser = codexChatParser();
  for (const line of text.split('\n')) parser.line(line);
  const { turns, dropped } = parser.finish();
  return { turns, more: dropped || size > MAX_TAIL_BYTES };
}

// One parse per rollout path at a time: a second call for the same path while one runs shares it. Nothing is kept after.
const chatReads = new Map();
function readRolloutTurns(rolloutPath) {
  if (chatReads.has(rolloutPath)) return chatReads.get(rolloutPath);
  // Codex deletes the plain log when it compresses it and keeps the plain path in its database; the plain log wins when both exist.
  const read = (async () => {
    if (rolloutPath.toLowerCase().endsWith('.zst')) return readCompressedTurns(rolloutPath);
    try {
      await fs.stat(rolloutPath);
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      const packed = `${rolloutPath}.zst`;
      await fs.stat(packed).catch(() => { throw error; });
      return readCompressedTurns(packed);
    }
    return readPlainTurns(rolloutPath);
  })();
  const clear = () => { if (chatReads.get(rolloutPath) === read) chatReads.delete(rolloutPath); };
  read.then(clear, clear);
  chatReads.set(rolloutPath, read);
  return read;
}

// The reply body of the chat route: the newest `limit` turns of the rollout, and `more` when older turns exist.
export async function readCodexChat(rolloutPath, { limit = MAX_TURNS, tools = false } = {}) {
  if (typeof rolloutPath !== 'string' || !rolloutPath) throw new Error('No Codex rollout path.');
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const { turns, more } = await readRolloutTurns(rolloutPath);
  // Contract F: a phone turn's `Attached file:` lines lose the PC path; with `tools` they become `attachments`.
  const mapped = turns.map((turn) => applyPhoneAttachments(turn, { tools }));
  return fitChatTurns(mapped.slice(-count), more || turns.length > count, replyBytes);
}
