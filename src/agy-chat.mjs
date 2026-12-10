// The chat view of one Antigravity CLI (agy) transcript (contract P1, and tool items of contract T), read-only:
// the newest user requests, assistant replies, peer/phone messages, and, with `tools`, one short line per tool call.
// Nothing is cached or saved: the text exists only during the call.
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { cutText } from './activity-messages.mjs';
import { agyChatTranscriptPath } from './antigravity-data.mjs';
import { chatBefore, chatFileEnd, chatFileIdentity, chatFileSnapshot, chatPage, chatSnapshotTag,
  CHAT_POSITION, filePosition, fitChatTurns, fitClaudeTools, readChatTail, recordAtMs } from './claude-chat.mjs';
import { isPhonePeer } from './claude-data.mjs';
import { applyPhoneAttachments } from './phone-files.mjs';

export { agyChatTranscriptPath };

const MAX_TURNS = 30;
const MAX_TEXT = 2_000;
const MAX_NAME = 128;
const MAX_TAIL_BYTES = 8 * 1024 * 1024;
const MAX_TOOL_NAME = 64;
const PEER_PREFIX = '[ASB Bridge peer message';
// Shape of peerHeader in bridge/src/delivery.ts: [ASB Bridge peer message[ <inputId>] from [<name>, ]sessionId <id>. <hint>]
const PEER_HEADER = /^\[ASB Bridge peer message(?: \S+)? from (?:([^,\[\]\r\n]+), )?sessionId (\S+?)\. [^\]]+\]$/;
const OPEN_USER_REQUEST = '<USER_REQUEST>';
const CLOSE_USER_REQUEST = '</USER_REQUEST>';
const CONTROL = /[\x00-\x1f\x7f-\x9f]/g;
const NO_CHAT = 'No chat for this session.';

// Check the path rule, `lstat` (regular file, not symlink or directory), and POSIX owner before any read.
async function transcriptFile(transcriptPath, { conversationId, homeDir = os.homedir(), platform = process.platform } = {}) {
  const valid = agyChatTranscriptPath(transcriptPath, conversationId, homeDir);
  if (!valid) throw new Error(NO_CHAT);
  const stat = await fs.lstat(valid);
  if (!stat.isFile()) throw new Error(NO_CHAT);
  if (platform !== 'win32' && stat.uid !== process.getuid()) throw new Error(NO_CHAT);
  return [valid, stat];
}

// The trimmed text inside the first `<USER_REQUEST>...</USER_REQUEST>`, or '' when the tag is absent.
function userRequestText(content) {
  if (typeof content !== 'string') return '';
  const start = content.indexOf(OPEN_USER_REQUEST);
  if (start < 0) return '';
  const inner = start + OPEN_USER_REQUEST.length;
  const end = content.indexOf(CLOSE_USER_REQUEST, inner);
  if (end < 0) return '';
  return content.slice(inner, end).trim();
}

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

const cleanToolName = (value) => (typeof value === 'string'
  ? [...value.split('\n')[0].replace(CONTROL, '').trim()].slice(0, MAX_TOOL_NAME).join('') : '');

const toolState = (status) => status === 'RUNNING' ? 'running'
  : status === 'ERROR' ? 'failed' : status === 'CANCELED' ? 'stopped' : 'done';

const shapeTurn = (turn, offset, tools) => {
  const withAttachments = applyPhoneAttachments(turn, { tools });
  const points = [...withAttachments.text];
  return Object.defineProperty({ ...withAttachments, text: cutText(withAttachments.text), cut: points.length > MAX_TEXT },
    CHAT_POSITION, { value: offset });
};

// Parse one tail chunk of an agy `transcript.jsonl`, oldest first. Pure: no I/O.
export function parseAgyChat(text = '', { tools = false, offset = 0 } = {}) {
  const items = [];
  for (const line of String(text).split('\n')) {
    const start = offset;
    offset += Buffer.byteLength(line) + 1;
    if (!line.trim()) continue;
    let record;
    try { record = JSON.parse(line); } catch { continue; }
    if (!record || typeof record !== 'object' || Array.isArray(record)) continue;
    const atMs = recordAtMs({ timestamp: record.created_at });
    if (record.type === 'USER_INPUT') {
      if (record.source !== undefined && record.source !== 'USER_EXPLICIT') continue;
      const prompt = userRequestText(record.content);
      if (!prompt) continue;
      const turn = prompt.startsWith(PEER_PREFIX)
        ? peerTurn(prompt, atMs) || { role: 'user', text: prompt, atMs }
        : { role: 'user', text: prompt, atMs };
      items.push(shapeTurn(turn, start, tools));
      continue;
    }
    if (record.type === 'PLANNER_RESPONSE') {
      if (record.source !== undefined && record.source !== 'MODEL') continue;
      // Never read `thinking` or `tool_calls[].args`.
      const reply = typeof record.content === 'string' ? record.content.trim() : '';
      if (reply) items.push(shapeTurn({ role: 'assistant', text: reply, atMs }, start, tools));
      if (tools && Array.isArray(record.tool_calls)) {
        const state = toolState(record.status);
        for (const call of record.tool_calls) {
          const name = cleanToolName(call?.name);
          if (!name) continue;
          items.push({ role: 'tool', name, label: name, state, atMs });
        }
      }
    }
  }
  return items;
}

async function transcriptPage(file, stat, { limit, tools, before }) {
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const scope = chatFileIdentity(file, stat);
  const position = chatBefore(before, scope);
  const end = chatFileEnd(position, stat);
  return readChatTail(file, stat, MAX_TAIL_BYTES, (text, offset, truncated, final) =>
    chatPage(parseAgyChat(text, { tools, offset }), count, position, scope, {
      truncated,
      final,
      keyOf: filePosition,
      through: String(end),
      fit: tools ? fitClaudeTools : fitChatTurns,
    }),
  position !== null, end);
}

export async function readAgyChat(transcriptPath, options = {}) {
  return transcriptPage(...await transcriptFile(transcriptPath, options), options);
}

// Conditional ETag for an agy chat reply: file identity, size, change time, and query (no path, session ID, or text).
const chatEtag = (file, stat, limit, tools) => `W/"${chatSnapshotTag(chatFileSnapshot(file, stat))}-${limit}-${tools ? 1 : 0}"`;

export async function readAgyChatReply(transcriptPath, { threadId, limit = MAX_TURNS, tools = false, before, ifNoneMatch = '',
  conversationId, homeDir, platform } = {}) {
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const id = conversationId ?? (typeof threadId === 'string' && threadId.startsWith('agy:') ? threadId.slice(4) : undefined);
  const [file, stat] = await transcriptFile(transcriptPath, { conversationId: id, homeDir, platform });
  const etag = before === undefined ? chatEtag(file, stat, count, tools) : null;
  if (etag && ifNoneMatch === etag) return { status: 304, etag };
  return { status: 200, etag, body: { api: 1, threadId, ...await transcriptPage(file, stat, { limit: count, tools, before }) } };
}
