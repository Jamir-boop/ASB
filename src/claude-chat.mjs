// The chat view of one Claude transcript (contract P1, and the tool items of contract T), read-only: the newest typed
// prompts, assistant text, peer messages, and, with `tools`, one short line per tool call. Nothing is cached: the text
// exists only during the call.
import { createHash, createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import { promises as fs } from 'node:fs';
import { cutText } from './activity-messages.mjs';
import { currentClaudeRoot, DEFAULT_CLAUDE_PROJECTS_DIR, DEFAULT_MAX_JSONL_BYTES, indexClaudeProjectFiles, isPhonePeer } from './claude-data.mjs';
import { applyPhoneAttachments } from './phone-files.mjs';

const MAX_TURNS = 30;
export const CHAT_HISTORY_LIMIT = 300;
export const CHAT_POSITION = Symbol('chat position');
export const INVALID_CHAT_CURSOR = 'Invalid chat cursor.';
const cursorKey = randomBytes(32);
export const validChatCursor = (value) => typeof value === 'string' && value.length >= 1 && value.length <= 128 && !/[^\x20-\x7e]/.test(value);
export const chatFileIdentity = (file, stat) => [file, stat.dev, stat.ino];
export const chatFileSnapshot = (file, stat) => [...chatFileIdentity(file, stat), stat.size, stat.mtimeMs, stat.ctimeMs];
const positionTag = (turn) => createHash('sha256').update(JSON.stringify(turn[CHAT_POSITION])).digest('base64url').slice(0, 22);
export const filePosition = (turn) => [turn[CHAT_POSITION]].flat().join('_');
const cursorTag = (scope, position) => createHmac('sha256', cursorKey).update(JSON.stringify([scope, position])).digest('base64url');
export const chatSnapshotTag = (scope) => cursorTag(scope, '').slice(0, 22);
export function chatBefore(before, scope) {
  if (before === undefined) return null;
  const [key, through, tag, extra] = validChatCursor(before) ? before.split('.') : [];
  if (!/^[\w-]{1,39}$/.test(key ?? '') || !/^[\w-]{0,36}$/.test(through ?? '') || !/^[\w-]{43}$/.test(tag ?? '') || extra !== undefined
    || !timingSafeEqual(Buffer.from(tag), Buffer.from(cursorTag(scope, `${key}.${through}`)))) {
    throw new Error(INVALID_CHAT_CURSOR);
  }
  return { key, through };
}

// Read older pages against the original end of this append-only file, not the current moving tail.
export function chatFileEnd(cursor, stat) {
  if (cursor === null) return stat.size;
  const end = Number(cursor.through);
  const offset = Number(cursor.key.split('_')[0]);
  if (!Number.isSafeInteger(end) || end > stat.size || !Number.isSafeInteger(offset) || offset < 0 || offset >= end) {
    throw new Error(INVALID_CHAT_CURSOR);
  }
  return end;
}

// Null means the backwards scan still needs an anchor, more turns, or one turn of lookahead.
export function chatPage(items, count, position, scope, { truncated = false, final = true, fit = fitChatTurns, keyOf = positionTag, through = '' } = {}) {
  const texts = items.flatMap((item, index) => item.role === 'tool' ? [] : [index]);
  const floor = Math.max(0, texts.length - CHAT_HISTORY_LIMIT);
  const end = position === null ? texts.length
    : texts.findIndex((index, at) => at > floor && keyOf(items[index]) === position.key);
  const start = Math.max(floor, end - count);
  if (!final && (end < 0 ? texts.length <= CHAT_HISTORY_LIMIT : start === 0)) return null;
  if (end < 0) throw new Error(INVALID_CHAT_CURSOR);
  // Keep tools between the last text in this page and the next page's first text.
  const selected = items.slice(start > 0 || (position !== null && truncated) ? texts[start] : 0, texts[end]);
  const result = fit(selected, truncated || start > 0, chatReplyBytes);
  const first = result.turns.find((item) => item.role !== 'tool');
  if (scope && first && texts.indexOf(items.indexOf(first)) > floor) {
    const key = `${keyOf(first)}.${through}`;
    result.older = `${key}.${cursorTag(scope, key)}`;
  }
  return result;
}

// Keep the usual 8 MiB fast path; only a sparse tail needs more bytes to prove there is another page.
export async function readChatTail(file, stat, tailBytes, select, older, end = stat.size) {
  const handle = await fs.open(file, 'r');
  // shortcut: leave very sparse history beyond 32 MiB unread, use a streaming backwards parser if it needs a larger window.
  const cap = Math.min(end, 4 * tailBytes);
  const identity = JSON.stringify(chatFileIdentity(file, stat));
  const check = (current) => {
    if (current.size < end || identity !== JSON.stringify(chatFileIdentity(file, current))) throw new Error(INVALID_CHAT_CURSOR);
  };
  try {
    // A path stat, as the cursor scope and the later check: Windows CI on Node 22.13 rejected the same file by its handle stat.
    if (older) check(await fs.stat(file));
    let bytes = Buffer.alloc(0);
    for (let length = Math.min(end, tailBytes);;) {
      const start = end - length;
      const prefix = Buffer.alloc(length - bytes.length);
      if (prefix.length) {
        const { bytesRead } = await handle.read(prefix, 0, prefix.length, start);
        if (bytesRead !== prefix.length) throw new Error(older ? INVALID_CHAT_CURSOR : 'Cannot read the chat tail.');
      }
      bytes = Buffer.concat([prefix, bytes], length);
      const newline = start === 0 ? -1 : bytes.indexOf(10);
      const offset = start > 0 && newline < 0 ? length : newline + 1;
      const result = select(bytes.subarray(offset).toString('utf8'), start + offset, start > 0, length === cap);
      if (result) {
        if (older) check(await fs.stat(file));
        else if (stat.size > tailBytes) result.more = true;
        return result;
      }
      length = Math.min(cap, length * 2);
    }
  } finally { await handle.close(); }
}
const MAX_TEXT = 2_000;
const MAX_NAME = 128;
const MAX_TOOLS = 40;
const MAX_RUN = 12;
const MAX_TOOL_NAME = 64;
const MAX_TOOL_LABEL = 120;
const MAX_ATTACHMENTS = 4;
const MAX_ATTACHMENT_NAME = 255;
export const MAX_REPLY_BYTES = 256 * 1024;
const PHONE_TARGET = /^(?:Phone(-[0-9a-z]+)?|user(-[0-9]+)?)( \[[0-9a-f]+\])?$/;
const SYSTEM_REMINDER = /<system-reminder>[\s\S]*?<\/system-reminder>/g;
// Contract T: the label cleaning of every tool item. Control characters go after the first line is taken.
const CONTROL = /[\x00-\x1f\x7f-\x9f]/g;
const NOT_A_PROMPT = /^<(?:task-notification|bash-input|bash-stdout|bash-stderr|scheduled-task|side-sessions-event|command-name|command-message|command-args|local-command-)/;
const ENVELOPE_TAG = /^<cross-session-message\b([^>]*)>/;
const TOOL_STATES = new Set(['done', 'failed', 'running', 'stopped']);

export const recordAtMs = (record) => {
  const atMs = Date.parse(record?.timestamp);
  return Number.isFinite(atMs) ? atMs : 0;
};
const partsOf = (content) => typeof content === 'string' ? [content] : Array.isArray(content)
  ? content.filter((item) => item?.type === 'text' && typeof item.text === 'string').map((item) => item.text) : [];
// A phone message of ASB (contract P2): a user or legacy Phone sender whose text starts with the fixed phone line. The one test of
// `src/claude-data.mjs`.
const peerTurn = (origin, record) => {
  const name = [...String(origin?.name ?? '').trim()].slice(0, MAX_NAME).join('');
  if (!name) return null;
  const text = String(origin?.body ?? '');
  return { role: 'peer', name, text, atMs: recordAtMs(record),
    ...(isPhonePeer(name, text) ? { fromPhone: true } : {}) };
};
// An older-shape peer envelope: the sender from `from-name` (else `from`) and only the body, never the envelope itself.
const envelopeTurn = (prompt, record) => {
  const tag = prompt.match(ENVELOPE_TAG);
  if (!tag) return null;
  const attributes = new Map([...tag[1].matchAll(/([\w-]+)="([^"]*)"/g)].map((match) => [match[1], match[2]]));
  const name = [...String(attributes.get('from-name') || attributes.get('from') || '').trim()].slice(0, MAX_NAME).join('');
  const end = prompt.lastIndexOf('</cross-session-message>');
  const body = end >= tag[0].length ? prompt.slice(tag[0].length, end).trim() : '';
  return name ? { role: 'peer', name, text: body, atMs: recordAtMs(record) } : null;
};
// The user or peer turn of one record, or null when the record makes no turn: the reader's own rule for a new prompt.
const promptOf = (record) => {
  if (record.type === 'attachment') {
    return record.attachment?.type === 'queued_command' && record.attachment.origin?.kind === 'peer'
      ? peerTurn(record.attachment.origin, record) : null;
  }
  if (record.type !== 'user') return null;
  // A record with an origin: only a human origin is a user turn (the peer shape is the idle peer message; other kinds make no turn).
  if (record.origin && record.origin.kind !== 'human') return record.origin.kind === 'peer' ? peerTurn(record.origin, record) : null;
  if (record.isMeta === true || record.isCompactSummary === true) return null;
  const content = record.message?.content;
  if (Array.isArray(content) && content.some((item) => item?.type === 'tool_result')) return null;
  const prompt = partsOf(content).join('\n').replace(SYSTEM_REMINDER, '').trim();
  if (!prompt || NOT_A_PROMPT.test(prompt)) return null;
  if (!record.origin && prompt.startsWith('<cross-session-message')) return envelopeTurn(prompt, record);
  return { role: 'user', text: prompt, atMs: recordAtMs(record) };
};

// Contract T: the tool name, an MCP tool by its short name only, cut to 64 code points.
const toolName = (name) => {
  const text = String(name);
  const short = text.startsWith('mcp__') && text.lastIndexOf('__') > 4 ? text.slice(text.lastIndexOf('__') + 2) : text;
  return [...short].slice(0, MAX_TOOL_NAME).join('');
};
// The last two parts of a path, with either separator, joined by `/`.
const pathTail = (value) => value.split(/[\\/]+/).filter(Boolean).slice(-2).join('/');
// Contract T: the label comes from the whitelisted input field of the tool only; every other tool and field gives ''.
const toolLabel = (name, input) => {
  const text = (key) => typeof input?.[key] === 'string' ? input[key] : '';
  switch (name) {
    case 'Bash': return text('description');
    case 'Read': case 'Edit': case 'Write': return pathTail(text('file_path'));
    case 'NotebookEdit': return pathTail(text('notebook_path'));
    case 'Grep': case 'Glob': return text('pattern');
    case 'Agent': case 'Task': return text('description');
    // A URL that does not parse gives no label.
    case 'WebFetch': try { return new URL(text('url')).host; } catch { return ''; }
    case 'WebSearch': return text('query');
    case 'Skill': return text('skill');
    case 'SendMessage': return text('to');
    default: return '';
  }
};
// The label cleaning of contract T: system reminders removed, the first line only, control characters removed, 120 code points.
const cleanLabel = (value) => [...String(value).replace(SYSTEM_REMINDER, '').split('\n')[0].replace(CONTROL, '')]
  .slice(0, MAX_TOOL_LABEL).join('');

// The turns of one transcript text, oldest first, before the limit and the size cut. Pure: no I/O. With `tools`, the tool
// items of contract T are in the same list, in transcript order between the text turns, and are not shaped like a text turn.
export function parseClaudeChat(text = '', { tools = false, offset = 0 } = {}) {
  const records = [], positions = [];
  for (const line of String(text).split('\n')) {
    const start = offset;
    offset += Buffer.byteLength(line) + 1;
    if (!line.trim()) continue;
    let record;
    try { record = JSON.parse(line); } catch { continue; }
    if (!record || typeof record !== 'object') continue;
    // A sidechain record is a subagent turn, in every shape: no text turn and no tool item.
    if (record.isSidechain === true) continue;
    records.push(record);
    positions.push(start);
  }
  // The state of a tool_use: a matching tool_result is failed or done; without one, a later new prompt (a record that makes a
  // user or peer turn, so not a tool_result or a parallel-call record of the same reply) means the turn was interrupted
  // (stopped), and none means it still runs.
  const results = new Map();
  for (const record of records) {
    if (record.type !== 'user' || !Array.isArray(record.message?.content)) continue;
    for (const part of record.message.content) {
      if (part?.type === 'tool_result' && typeof part.tool_use_id === 'string' && !results.has(part.tool_use_id)) {
        results.set(part.tool_use_id, part.is_error === true);
      }
    }
  }
  const laterTurn = new Array(records.length);
  for (let index = records.length - 1, seen = false; index >= 0; index -= 1) {
    laterTurn[index] = seen;
    // A queued peer attachment comes in while the session works (a phone message to a busy session): it does not stop a call.
    if (records[index].type === 'user' && promptOf(records[index])) seen = true;
  }
  const entries = [];
  let group = null;
  const flush = () => {
    if (!group) return;
    // The text turn of a reply sits at its first text part, so the tool items of the same reply keep their own order.
    const pos = group.textPos ?? group.firstIndex;
    if (group.texts.length) entries.push({ pos, turn: { role: 'assistant', text: group.texts.join('\n\n'), atMs: group.atMs } });
    for (const message of group.sends) entries.push({ pos, turn: { role: 'assistant', text: message, atMs: group.atMs } });
    group = null;
  };
  records.forEach((record, index) => {
    if (record.type === 'assistant') {
      const content = record.message?.content;
      const parts = Array.isArray(content) ? content : [];
      const sends = Array.isArray(content) ? content.filter((item) => item?.type === 'tool_use' && item.name === 'SendMessage'
        && typeof item.input?.to === 'string' && PHONE_TARGET.test(item.input.to) && typeof item.input.message === 'string')
        .map((item) => item.input.message) : [];
      const texts = partsOf(content);
      const id = typeof record.message?.id === 'string' ? record.message.id : '';
      const firstText = parts.findIndex((item) => item?.type === 'text' && typeof item.text === 'string');
      const textPos = firstText >= 0 ? index + (firstText + 1) / 1000 : null;
      // Consecutive assistant records of one reply (same message.id) are one turn, also across records that make no turn.
      if (group && id && id === group.id) {
        group.texts.push(...texts); group.sends.push(...sends);
        if (group.textPos === null) group.textPos = textPos;
      } else {
        flush();
        group = { id, texts, sends, atMs: recordAtMs(record), firstIndex: index, textPos };
      }
      if (!tools) return;
      parts.forEach((part, partIndex) => {
        if (part?.type !== 'tool_use' || typeof part.name !== 'string') return;
        // Only the matching result's error flag is read, never its content.
        const failed = typeof part.id === 'string' ? results.get(part.id) : undefined;
        const state = failed !== undefined ? (failed ? 'failed' : 'done') : laterTurn[index] ? 'stopped' : 'running';
        entries.push({ pos: index + (partIndex + 1) / 1000, tool: { role: 'tool', name: toolName(part.name),
          label: cleanLabel(toolLabel(part.name, part.input)), state, atMs: recordAtMs(record) } });
      });
      return;
    }
    if (record.type === 'attachment') {
      const turn = promptOf(record);
      if (turn) { flush(); entries.push({ pos: index, turn }); }
      return;
    }
    const turn = promptOf(record);
    if (turn) { flush(); entries.push({ pos: index, turn }); }
  });
  flush();
  entries.sort((left, right) => left.pos - right.pos);
  let last = -1, sub = 0;
  const shaped = entries.map((entry) => {
    if (entry.tool) return entry.tool;
    const turn = applyPhoneAttachments(entry.turn, { tools });
    const points = [...turn.text];
    const index = Math.floor(entry.pos);
    sub = last === index ? sub + 1 : 0;
    last = index;
    return Object.defineProperty({ ...turn, text: cutText(turn.text), cut: points.length > MAX_TEXT },
      CHAT_POSITION, { value: [positions[index], sub] });
  });
  return shaped;
}

// A received chat reply: the P1 shape, and the tool items of contract T, or null. The home checks a member's reply with this
// before it forwards it.
export function validChatReply(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)
    || !['api,more,threadId,turns', 'api,more,older,threadId,turns'].includes(Object.keys(value).sort().join(',')) || value.api !== 1
    || (Object.hasOwn(value, 'older') && !validChatCursor(value.older))
    || typeof value.threadId !== 'string' || !value.threadId || value.threadId.length > 512
    || typeof value.more !== 'boolean' || !Array.isArray(value.turns)) return null;
  // The P1 turns: user and assistant text, or a peer message; `fromPhone` only as boolean true; optional `attachments` on a
  // `fromPhone` turn (contract F, only when asked with `tools=1`). Only contract keys, and the text is cut.
  const validAttachments = (list) => Array.isArray(list) && list.length >= 1 && list.length <= MAX_ATTACHMENTS
    && list.every((entry) => entry !== null && typeof entry === 'object' && !Array.isArray(entry)
      && Object.keys(entry).sort().join(',') === 'name,size'
      && typeof entry.name === 'string' && entry.name.length >= 1 && [...entry.name].length <= MAX_ATTACHMENT_NAME && !/[\\/]/.test(entry.name)
      && Number.isSafeInteger(entry.size) && entry.size >= 0);
  const turn = (item) => {
    if (item === null || typeof item !== 'object' || Array.isArray(item)) return false;
    if (item.role === 'tool') return tool(item);
    const keys = item.role === 'peer' ? ['role', 'name', 'text', 'atMs', 'cut', 'fromPhone', 'attachments']
      : ['role', 'text', 'atMs', 'cut'];
    return Object.keys(item).every((key) => keys.includes(key)) && typeof item.text === 'string'
      && [...item.text].length <= MAX_TEXT && typeof item.atMs === 'number' && Number.isFinite(item.atMs)
      && typeof item.cut === 'boolean'
      && (item.role === 'peer' ? typeof item.name === 'string' && (item.fromPhone === undefined || item.fromPhone === true)
        && (item.attachments === undefined || (item.fromPhone === true && validAttachments(item.attachments)))
        : ['user', 'assistant'].includes(item.role));
  };
  // A tool item: the exact keys of its shape, the four states, the name and label caps, and a positive `more` count.
  const tool = (item) => {
    if (Object.hasOwn(item, 'more')) {
      return Object.keys(item).sort().join(',') === 'more,role' && Number.isSafeInteger(item.more) && item.more > 0;
    }
    if (Object.keys(item).sort().join(',') !== 'atMs,label,name,role,state') return false;
    return typeof item.name === 'string' && [...item.name].length <= MAX_TOOL_NAME
      && typeof item.label === 'string' && [...item.label].length <= MAX_TOOL_LABEL
      && TOOL_STATES.has(item.state) && typeof item.atMs === 'number' && Number.isFinite(item.atMs);
  };
  if (!value.turns.every(turn)) return null;
  // The caps: at most 30 text turns and 40 tool items, and a run over 12 ends in its one `more` item.
  let texts = 0, tools = 0, run = 0, ended = false;
  for (const item of value.turns) {
    if (item.role !== 'tool') { texts += 1; run = 0; ended = false; continue; }
    tools += 1;
    if (Object.hasOwn(item, 'more')) {
      if (run !== MAX_RUN || ended) return null;
      ended = true;
    } else {
      if (ended) return null;
      run += 1;
      if (run > MAX_RUN) return null;
    }
  }
  if (texts > MAX_TURNS || tools > MAX_TOOLS) return null;
  return Buffer.byteLength(JSON.stringify(value)) <= MAX_REPLY_BYTES ? value : null;
}
// The reply turns that fit 256 KiB of JSON: the oldest turns go first and `more` stays true.
export function fitChatTurns(turns, more, measure) {
  let kept = turns, flag = more === true;
  while (kept.length && measure(kept, flag) > MAX_REPLY_BYTES) { kept = kept.slice(1); flag = true; }
  return { turns: kept, more: flag };
}
// Contract T: a run of more than 12 tool items ends in one `more` item with the count of the rest of that run.
const collapseRuns = (items) => {
  const kept = [];
  let run = [];
  const flush = () => {
    if (run.length > MAX_RUN) kept.push(...run.slice(0, MAX_RUN), { role: 'tool', more: run.length - MAX_RUN });
    else kept.push(...run);
    run = [];
  };
  for (const item of items) { if (item.role === 'tool') run.push(item); else { flush(); kept.push(item); } }
  flush();
  return kept;
};
// Reserve room for the longest cursor and the route envelope.
const chatReplyBytes = (turns, more) => Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), turns, more, older: 'x'.repeat(128) }));

export async function readClaudeChat(filePath, { limit = MAX_TURNS, tools = false, before } = {}) {
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const stat = await fs.stat(filePath);
  const scope = chatFileIdentity(filePath, stat);
  const position = chatBefore(before, scope);
  const end = chatFileEnd(position, stat);
  return readChatTail(filePath, stat, DEFAULT_MAX_JSONL_BYTES, (text, offset, truncated, final) =>
    chatPage(parseClaudeChat(text, { tools, offset }), count, position, scope, { truncated, final, keyOf: filePosition, through: String(end),
      fit: tools ? fitClaudeTools : fitChatTurns }),
  position !== null, end);
}

export function fitClaudeTools(items, more, measure) {
  let kept = items;
  // At most 40 tool items, the newest kept.
  for (let drop = kept.filter((item) => item.role === 'tool').length - MAX_TOOLS; drop > 0; drop -= 1) {
    const at = kept.findIndex((item) => item.role === 'tool');
    kept = [...kept.slice(0, at), ...kept.slice(at + 1)];
  }
  // The size cut drops tool items first and then the oldest text turns; the measure is of the collapsed form, so the reply that
  // is sent never exceeds the cap after a run collapses to its `more` item.
  let flag = more;
  while (kept.length && measure(collapseRuns(kept), flag) > MAX_REPLY_BYTES) {
    const toolIndex = kept.findIndex((item) => item.role === 'tool');
    if (toolIndex >= 0) kept = [...kept.slice(0, toolIndex), ...kept.slice(toolIndex + 1)];
    else { kept = kept.slice(1); flag = true; }
  }
  return { turns: collapseRuns(kept), more: flag };
}

// The current transcript of the first session ID that has one, or ''.
export async function claudeChatFile(projectsDir = DEFAULT_CLAUDE_PROJECTS_DIR, sessionIds = []) {
  const index = await indexClaudeProjectFiles(projectsDir);
  for (const id of sessionIds) {
    const filePath = (await currentClaudeRoot(index, id))?.filePath;
    if (filePath) return filePath;
  }
  return '';
}
