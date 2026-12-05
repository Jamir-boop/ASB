// The chat view of one Codex rollout (contract P1), read-only: the newest user prompts, assistant text, and peer messages.
// Nothing is cached: the text exists only during the call.
import { createReadStream, promises as fs } from 'node:fs';
import { pipeline } from 'node:stream/promises';
import zlib from 'node:zlib';
import { cutText } from './activity-messages.mjs';
import { chatBefore, chatFileEnd, chatFileIdentity, chatFileSnapshot, chatPage, chatSnapshotTag,
  CHAT_HISTORY_LIMIT, CHAT_POSITION, filePosition, INVALID_CHAT_CURSOR, readChatTail } from './claude-chat.mjs';
import { isPhonePeer } from './claude-data.mjs';
import { applyPhoneAttachments } from './phone-files.mjs';

const MAX_TURNS = 30;
const MAX_TEXT = 2_000;
const MAX_NAME = 128;
const MAX_TAIL_BYTES = 8 * 1024 * 1024;
// A long log keeps only its newest turns; the reply takes the newest `limit` of them.
const MAX_KEPT_TURNS = 200;
const MAX_PACKED_HISTORY_BYTES = 8 * 1024 * 1024;
// A compressed log cannot seek, so a very large one is read whole: the frame header refuses one over this cap before any
// decompression, and a stream that still reaches it is refused too (never old turns as the newest).
const MAX_DECOMPRESSED_BYTES = 512 * 1024 * 1024;
const MAX_STREAM_LINE_BYTES = 4 * 1024 * 1024;
const STREAM_YIELD_LINES = 2_000;
const PEER_PREFIX = '[ASB Bridge peer message';
// The name of a phone row (contract P2a: Phone, Phone-2, ...).
const PHONE_NAME = /^Phone(-[0-9]+)?$/;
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
const UNREADABLE = 'The Codex chat of this rollout cannot be read.';
// The bytes of the frame header that holds Frame_Content_Size: the magic (4), the frame header descriptor (1), the window
// descriptor when the single-segment flag is off (1), and the content size (1, 2, 4, or 8 bytes).
const ZSTD_MAGIC = 0xfd2fb528;
const zstdFrameError = (reason) => Object.assign(new Error(`${UNREADABLE} ${reason}`), { code: 'ZSTD_FRAME' });
// The content size of the first zstd frame, from its header bytes only; throws when the magic or the size is missing.
// shortcut: only the first frame is read, so later frames are not counted; upgrade if Codex writes a multi-frame log.
function zstdFrameContentSize(header) {
  if (header.length < 5 || header.readUInt32LE(0) !== ZSTD_MAGIC) throw zstdFrameError('No zstd frame.');
  const descriptor = header.readUInt8(4);
  const fcsFlag = descriptor >> 6;
  const singleSegment = (descriptor >> 5) & 1;
  // Bit 3 is unused and must be zero; a dictID flag of 3 is reserved.
  if ((descriptor & 0x08) !== 0 || (descriptor & 0x03) === 3) throw zstdFrameError('Unsupported frame header.');
  const dictFlag = descriptor & 0x03;
  const dictBytes = [0, 1, 2, 4][dictFlag];
  const fcsBytes = [singleSegment ? 1 : 0, 2, 4, 8][fcsFlag];
  const at = 5 + (singleSegment ? 0 : 1) + dictBytes;
  if (!fcsBytes) throw zstdFrameError('No content size in the frame header.');
  if (header.length < at + fcsBytes) throw zstdFrameError('The frame header is cut.');
  let size;
  if (fcsBytes === 1) size = header.readUInt8(at);
  else if (fcsBytes === 2) size = header.readUInt16LE(at) + 256;
  else if (fcsBytes === 4) size = header.readUInt32LE(at);
  else size = Number(header.readBigUInt64LE(at));
  if (!Number.isSafeInteger(size) || size < 0) throw zstdFrameError('The content size is invalid.');
  return size;
}

// The header bytes of a compressed log (up to 18), for zstdFrameContentSize; throws when the file cannot be read.
async function readZstdHeader(filePath) {
  const handle = await fs.open(filePath, 'r');
  try {
    const buffer = Buffer.alloc(18);
    const { bytesRead } = await handle.read(buffer, 0, buffer.length, 0);
    return buffer.subarray(0, bytesRead);
  } finally { await handle.close(); }
}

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
// `maxTurns` finished turns only. Pure: no I/O.
function codexChatParser(maxTurns = MAX_KEPT_TURNS) {
  const turns = [];
  // The session IDs of the phone rows that wrote to this session (from their peer header): a send_message to one is a reply.
  const phoneSessions = new Set();
  const notePhones = (text) => {
    const header = PEER_HEADER.exec(String(text).split('\n')[0] ?? '');
    if (header && PHONE_NAME.test(header[1] ?? '')) phoneSessions.add(header[2]);
  };
  let dropped = false;
  let assistant = null;
  let assistantUnits = 0; // an upper bound of the code points of the joined assistant text
  let last = null; // the chat record accepted just before it, with its shape, for the cross-shape duplicate drop
  let position;
  const push = (turn, at = position) => {
    turns.push(Object.defineProperty(keptTurn(turn), CHAT_POSITION, { value: at }));
    if (turns.length > maxTurns) { turns.shift(); dropped = true; }
  };
  const flush = () => {
    if (!assistant) return;
    push({ role: 'assistant', text: assistant.texts.join('\n\n'), atMs: assistant.atMs }, assistant.position);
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
    notePhones(message);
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
  // A reply to a phone row is its own assistant turn (as each SendMessage to a phone is in the Claude reader), not joined
  // with the assistant text around it.
  const addPhoneReply = (shape, message, atMs) => {
    if (!message.length || !keep(shape, { role: 'assistant', text: message })) return;
    flush();
    push({ role: 'assistant', text: message, atMs });
  };
  const addAssistant = (shape, message, atMs) => {
    if (!message.length || !keep(shape, { role: 'assistant', text: message })) return;
    if (!assistant) { assistant = { texts: [], atMs, position }; assistantUnits = 0; }
    assistant.texts.push(message);
    assistantUnits += message.length;
    // More than 2 units per code point: past this the kept text is only the first MAX_TEXT points, so join and cut once here.
    if (assistantUnits > 2 * MAX_TEXT) {
      assistant.texts = [cutText(assistant.texts.join('\n\n'))];
      assistantUnits = MAX_TEXT;
    }
  };
  // One rollout line; a line without a chat record marker is skipped before JSON.parse.
  const line = (text, at = 0) => {
    position = at;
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
      // Codex 0.173 logs a Bridge delivery as the output of the Bridge's own `peer_message` tool: a peer turn when it has the header.
      else if (item.type === 'FunctionCallOutput' && item.namespace === 'asb_bridge' && item.name === 'peer_message'
        && typeof item.output === 'string' && item.output.startsWith(PEER_PREFIX)) addUser('new', item.output, recordAtMs(record));
      // A Bridge send_message to the phone row of this session is an assistant turn with its text (the phone is no real peer).
      else if (item.type === 'McpToolCall' && item.server === 'asb_bridge' && item.tool === 'send_message') {
        const args = item.arguments;
        if (args && typeof args === 'object' && typeof args.text === 'string'
          && phoneSessions.has(args.sessionId)) addPhoneReply('new', args.text, recordAtMs(record));
      }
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

// The turns of a compressed log (`<rolloutPath>.zst`, while the plain log is gone), one line at a time through the async zstd
// stream. Throws when the stream fails, when Node has no zstd, when the frame header gives no content size or a size over
// MAX_DECOMPRESSED_BYTES (before any decompression), and when the stream still reaches that cap. The event loop gets a turn
// every STREAM_YIELD_LINES lines.
// shortcut: the frame header count covers only the first frame; a plain stream over the cap throws instead of showing old turns.
// shortcut: a line longer than MAX_STREAM_LINE_BYTES is skipped (a huge tool output), upgrade if a chat line can be that long.
async function readCompressedTurns(filePath, frameSize) {
  if (typeof zlib.createZstdDecompress !== 'function') {
    throw new Error('Compressed Codex rollouts need a Node.js with zlib zstd support (22.15 or later).');
  }
  // Refuse a huge log from its header alone: a decompression of it would block the engine and could show old turns as newest.
  if (frameSize > MAX_DECOMPRESSED_BYTES) throw zstdFrameError('The log is too large.');
  chatMetrics.decompressions += 1;
  const parser = codexChatParser(CHAT_HISTORY_LIMIT + 1);
  let lineNumber = 0;
  let decompressed = 0;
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
    if (!skipping) parser.line(Buffer.concat(pending).toString('utf8'), lineNumber);
    lineNumber++;
    skipping = false;
    pending = [];
    pendingBytes = 0;
  };
  try {
    await pipeline(createReadStream(filePath), zlib.createZstdDecompress(), async (stream) => {
      for await (const chunk of stream) {
        if (decompressed + chunk.length > MAX_DECOMPRESSED_BYTES) {
          chatMetrics.decompressedBytes += decompressed;
          decompressed = 0;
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
  } finally {
    chatMetrics.decompressedBytes += decompressed;
  }
  end();
  const { turns, dropped } = parser.finish();
  return { turns, more: dropped, pageable: decompressed <= MAX_PACKED_HISTORY_BYTES };
}

// A simultaneous read of one compressed snapshot shares its parse. Nothing is kept after it.
const chatReads = new Map();
function compressedTurns(file, scope, frameSize) {
  const key = JSON.stringify(scope);
  if (chatReads.has(key)) return chatReads.get(key);
  const read = readCompressedTurns(file, frameSize);
  const clear = () => { chatReads.delete(key); };
  read.then(clear, clear);
  chatReads.set(key, read);
  return read;
}

async function rolloutFile(rolloutPath) {
  if (typeof rolloutPath !== 'string' || !rolloutPath) throw new Error('No Codex rollout path.');
  try { return [rolloutPath, await fs.stat(rolloutPath)]; }
  catch (error) {
    if (error.code !== 'ENOENT' || rolloutPath.toLowerCase().endsWith('.zst')) throw error;
    const packed = `${rolloutPath}.zst`;
    return [packed, await fs.stat(packed).catch(() => { throw error; })];
  }
}

async function rolloutPage(file, stat, { limit, tools, before }) {
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const packed = file.toLowerCase().endsWith('.zst');
  const scope = packed ? chatFileSnapshot(file, stat) : chatFileIdentity(file, stat);
  const position = chatBefore(before, scope);
  const end = packed ? stat.size : chatFileEnd(position, stat);
  const page = (turns, truncated, final, pageable = true) => {
    const mapped = turns.map((turn) => Object.defineProperty(applyPhoneAttachments(turn, { tools }),
      CHAT_POSITION, { value: turn[CHAT_POSITION] }));
    return chatPage(mapped, count, position, pageable ? scope : null, { truncated, final,
      ...(packed ? {} : { keyOf: filePosition, through: String(end) }) });
  };
  if (packed) {
    const size = zstdFrameContentSize(await readZstdHeader(file));
    if (position !== null && size > MAX_PACKED_HISTORY_BYTES) throw new Error(INVALID_CHAT_CURSOR);
    const { turns, more, pageable } = await compressedTurns(file, scope, size);
    if (position !== null && (!pageable || JSON.stringify(scope) !== JSON.stringify(chatFileSnapshot(file, await fs.stat(file))))) {
      throw new Error(INVALID_CHAT_CURSOR);
    }
    return page(turns, more, true, pageable);
  }
  return readChatTail(file, stat, MAX_TAIL_BYTES, (text, offset, truncated, final) => {
    const parser = codexChatParser(CHAT_HISTORY_LIMIT + 1);
    for (const line of text.split('\n')) {
      parser.line(line, offset);
      offset += Buffer.byteLength(line) + 1;
    }
    const { turns, dropped } = parser.finish();
    return page(turns, truncated || dropped, final);
  }, position !== null, end);
}

export async function readCodexChat(rolloutPath, options = {}) {
  return rolloutPage(...await rolloutFile(rolloutPath), options);
}

// The ETag of a Codex chat reply: the file that is read (the plain log or its `.zst`), its size and change time, and the query.
// No path, no session ID, and no text go into it, so it is safe to send to a phone.
const chatEtag = (file, stat, limit, tools) => `W/"${chatSnapshotTag(chatFileSnapshot(file, stat))}-${limit}-${tools ? 1 : 0}"`;

// The route answer for a local Codex row, with a conditional ETag: a `stat` of the file that the reader would read (the plain log
// when it exists, else its `.zst`) gives the tag, `If-None-Match` equal gives 304 with no read, and a read gives 200 with the tag.
// `threadId` is the row ID; the body and the tag never hold the rollout path. Throws when the row has no readable rollout.
export async function readCodexChatReply(rolloutPath, { threadId, limit = MAX_TURNS, tools = false, before, ifNoneMatch = '' } = {}) {
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const [file, stat] = await rolloutFile(rolloutPath);
  const etag = before === undefined ? chatEtag(file, stat, count, tools) : null;
  if (etag && ifNoneMatch === etag) return { status: 304, etag };
  return { status: 200, etag, body: { api: 1, threadId, ...await rolloutPage(file, stat, { limit: count, tools, before }) } };
}
