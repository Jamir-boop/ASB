// The chat view of one OpenCode session (contract P1), read-only: the newest user prompts, assistant text, and Bridge peer
// messages of the row's own database. Nothing is cached: the text exists only during the call, and any missing table or column,
// lock, or other error throws, so the route answers 404 and never retries.
import { promises as fs } from 'node:fs';
import { loadNativeSqlite } from './codex-data.mjs';
import { cutText } from './activity-messages.mjs';
import { chatBefore, chatFileIdentity, chatPage, CHAT_POSITION, INVALID_CHAT_CURSOR } from './claude-chat.mjs';
import { isPhonePeer } from './claude-data.mjs';
import { applyPhoneAttachments } from './phone-files.mjs';

const MAX_TURNS = 30;
const MAX_TEXT = 2_000;
// The busy timeout of a read-only open: a database that a write holds gives an error after this time, not a wait loop.
const BUSY_MS = 250;
// The bounded read: newest-first pages of this many messages, and at most this many message rows in total (then `more`).
const PAGE_SIZE = 200;
const MAX_MESSAGES = 2_000;
// The max length of a peer name: the Claude reader's `MAX_NAME` (`src/claude-chat.mjs`).
const MAX_NAME = 128;
const MESSAGE_COLUMNS = ['session_id', 'type', 'time_created', 'data'];
const PART_COLUMNS = ['session_id', 'message_id', 'type', 'time_created', 'data'];
// The reminder block of a user prompt: the Claude reader's `SYSTEM_REMINDER` (`src/claude-chat.mjs`). Copied, not exported there.
const SYSTEM_REMINDER = /<system-reminder>[\s\S]*?<\/system-reminder>/g;
// The first line from `peerHeader` in bridge/src/delivery.ts, including the legacy format in older messages.
const PEER_HEADER = /^Peer message(?: \S+)? from (?:([^,\[\]\r\n]+), )?sessionId (\S+)\r?\n/;
const LEGACY_PEER_HEADER = /^\[ASB Bridge peer message(?: \S+)? from (?:(.+?), )?sessionId ([^\n]+?)\. [^\n]*\]\n/;
// The name of a phone row (contract P2a).
const PHONE_NAME = /^Phone(-[0-9]+)?$/;
// The stores of Rune and the official app (`rune-opencode`, `rune-opencode.stable`, `.beta`, backups) hold internal sessions; ASB never opens them.
const RUNE_DIR = /(?:^|[\\/])rune-opencode[^\\/]*(?:[\\/]|$)/i;

const atMs = (value) => {
  const at = Number(value);
  return Number.isFinite(at) && at >= 0 ? at : 0;
};
const json = (text) => {
  try { return JSON.parse(text); } catch { return null; }
};
// The text parts of a message `data.content`: the shape that OpenCode 2 writes for every message.
const contentTexts = (data) => {
  const content = json(data)?.content;
  return Array.isArray(content) ? content.filter((part) => part?.type === 'text' && typeof part.text === 'string').map((part) => part.text) : [];
};
// The text of one `session_part` `data` row: the shape of a database whose parts moved to their own table.
const partText = (data) => {
  const value = json(data);
  return typeof value?.text === 'string' ? value.text : '';
};

// The one turn of one message, or null: the real OpenCode shape, where only an assistant message has parts. Only parts of type
// `text` make text. A user prompt loses its reminder blocks; a peer turn needs the fixed Bridge header.
function turnOf(row, parts, phoneSessions = new Set()) {
  const at = atMs(row.time_created);
  const value = json(row.data);
  // `parts` holds the text rows and, when present, the tool parts of an assistant message.
  const texts = parts.filter((data) => json(data)?.type !== 'tool').map(partText).filter(Boolean);
  if (row.type === 'user') {
    const raw = texts.length ? texts.join('\n')
      : typeof value?.text === 'string' ? value.text
      : contentTexts(row.data).join('\n');
    const text = raw.replace(SYSTEM_REMINDER, '').trim();
    return text ? { role: 'user', text, atMs: at } : null;
  }
  if (row.type === 'assistant') {
    const text = (texts.length ? texts.join('\n\n') : contentTexts(row.data).join('\n\n')).trim();
    return text ? { role: 'assistant', text, atMs: at } : null;
  }
  // synthetic: only a Bridge peer frame is a turn, and only its body, never the header.
  const raw = typeof value?.text === 'string' ? value.text : '';
  const match = PEER_HEADER.exec(raw) ?? LEGACY_PEER_HEADER.exec(raw);
  if (!match) return null;
  const name = [...(match[1] ?? '').trim()].slice(0, MAX_NAME).join('') || 'Peer';
  if (PHONE_NAME.test(name)) phoneSessions.add(match[2].trim());
  const body = raw.slice(match[0].length);
  if (!body.trim()) return null;
  return { role: 'peer', name, text: body, atMs: at, ...(isPhonePeer(name, body) ? { fromPhone: true } : {}) };
}

// The text of each Bridge send_message to a phone row in one assistant message (a tool part with the phone row's session ID): an assistant turn of its own, as the Claude reader shows it.
const phoneReplyTexts = (parts, phoneSessions) => parts.map(json).flatMap((data) => {
  if (data?.type !== 'tool' || (data.name !== 'send_message' && data.name !== 'asb_bridge_send_message')) return [];
  const input = data.state?.input;
  if (!input || typeof input !== 'object' || typeof input.text !== 'string') return [];
  return phoneSessions.has(input.sessionId) ? [input.text] : [];
});

// The turns of one session, oldest first, and whether older turns may exist. Reads newest first in pages, so a long session
// never loads whole: at most `maxMessages` message rows and the parts of those pages only.
function readTurns(database, sessionId, partsReady, { count, pageSize, maxMessages, stats, scope, position, tools }) {
  // The phone rows that wrote to this session (their peer headers); the query reads newest first, so collect them in a first
  // pass and resolve the replies in a second one over the same collected turns.
  const phoneSessions = new Set();
  const collected = [];
  // The tie of two messages with one time_created: `seq` when the table has it, else rowid.
  const key = database.prepare("pragma table_info('session_message');").all().some((row) => row.name === 'seq') ? 'seq' : 'rowid';
  const base = `select id, type, time_created, data, ${key} as sort_key from session_message
    where session_id = ? and type in ('user', 'assistant', 'synthetic')`;
  // Keep the same newest row for the paging chain, even if more rows are added while the phone polls.
  const through = position?.through.split('_').map(Number);
  if (through && (through.length !== 2 || !through.every(Number.isSafeInteger))) throw new Error(INVALID_CHAT_CURSOR);
  const ceiling = through ? ` and (time_created < ? or (time_created = ? and ${key} <= ?))` : '';
  const first = database.prepare(`${base}${ceiling} order by time_created desc, ${key} desc limit ?;`);
  const next = database.prepare(`${base} and (time_created < ? or (time_created = ? and ${key} < ?))
    order by time_created desc, ${key} desc limit ?;`);
  const partQuery = (ids) => database.prepare(`select message_id, type, time_created, data from session_part
    where session_id = ? and type in ('text', 'tool') and message_id in (${ids.map(() => '?').join(', ')}) order by time_created;`);
  let visible = 0;
  let read = 0, cursor = null, exhausted = false;
  let range = position?.through ?? '';
  const page = (final) => {
    const turns = [...collected].reverse().flatMap(({ turn, parts, atMs, assistant, key }) => [
      ...(turn ? [turn] : []),
      ...(assistant ? phoneReplyTexts(parts, phoneSessions).map((text) => ({ role: 'assistant', text, atMs })) : []),
    ].map((raw, index) => {
      const shaped = applyPhoneAttachments(raw, { tools });
      return Object.defineProperty({ ...shaped, text: cutText(shaped.text), cut: [...shaped.text].length > MAX_TEXT },
        CHAT_POSITION, { value: [key, index] });
    }));
    if (stats) stats.messagesRead = read;
    return chatPage(turns, count, position, range ? scope : null, { truncated: !exhausted, final, through: range });
  };
  while (read < maxMessages) {
    const take = Math.min(pageSize, maxMessages - read);
    const rows = cursor ? next.all(sessionId, cursor.time, cursor.time, cursor.key, take)
      : through ? first.all(sessionId, through[0], through[0], through[1], take) : first.all(sessionId, take);
    if (!rows.length) { exhausted = true; break; }
    if (!cursor && !range && [rows[0].time_created, rows[0].sort_key].every(Number.isSafeInteger)) {
      range = `${rows[0].time_created}_${rows[0].sort_key}`;
    }
    read += rows.length;
    const byId = new Map();
    if (partsReady) {
      const parts = partQuery(rows.map((row) => row.id)).all(sessionId, ...rows.map((row) => row.id));
      for (const part of parts) {
        if (!byId.has(part.message_id)) byId.set(part.message_id, []);
        byId.get(part.message_id).push(part.data);
      }
    }
    for (const row of rows) {
      const parts = byId.get(row.id) ?? [];
      const turn = turnOf(row, parts, phoneSessions);
      if (turn) visible++;
      if (turn || (row.type === 'assistant' && parts.length)) collected.push({ turn, parts, atMs: atMs(row.time_created), key: [row.time_created, row.id, row.sort_key], assistant: row.type === 'assistant' });
    }
    const last = rows.at(-1);
    cursor = { time: last.time_created, key: last.sort_key };
    exhausted = rows.length < take;
    if (exhausted) break;
    if (visible >= count + 1) {
      const result = page(position === null);
      if (result) return result;
    }
  }
  return page(true);
}

const databaseIdentity = async (dbPath, sessionId) => [sessionId, ...chatFileIdentity(dbPath, await fs.stat(dbPath))];

// One page of the session, with up to `limit` text turns.
// Any failure of the schema, the lock, or the read throws: the caller gives 404 `No chat for this session.`.
export async function readOpenCodeChat({ dbPath, sessionId, limit = MAX_TURNS, tools = false, before, pageSize = PAGE_SIZE, maxMessages = MAX_MESSAGES, stats = null } = {}) {
  if (typeof dbPath !== 'string' || !dbPath || RUNE_DIR.test(dbPath)) throw new Error('No OpenCode chat database.');
  if (typeof sessionId !== 'string' || !sessionId) throw new Error('No OpenCode session.');
  const scope = await databaseIdentity(dbPath, sessionId);
  const position = chatBefore(before, scope);
  const sqlite = await loadNativeSqlite();
  if (!sqlite?.DatabaseSync) throw new Error('No SQLite reader.');
  const database = new sqlite.DatabaseSync(dbPath, { readOnly: true, timeout: BUSY_MS });
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const size = Number.isInteger(pageSize) && pageSize >= 1 ? pageSize : PAGE_SIZE;
  const cap = Number.isInteger(maxMessages) && maxMessages >= 1 ? maxMessages : MAX_MESSAGES;
  let read;
  try {
    const tables = new Set(database.prepare("select name from sqlite_master where type = 'table' and name in ('session_message', 'session_part');")
      .all().map((row) => row.name));
    if (!tables.has('session_message')) throw new Error('No OpenCode message table.');
    const columns = (table) => new Set(database.prepare(`pragma table_info(${table});`).all().map((row) => row.name));
    const message = columns('session_message');
    if (!MESSAGE_COLUMNS.every((name) => message.has(name))) throw new Error('OpenCode schema mismatch.');
    const part = tables.has('session_part') ? columns('session_part') : null;
    const partsReady = part != null && PART_COLUMNS.every((name) => part.has(name));
    read = readTurns(database, sessionId, partsReady, { count, pageSize: size, maxMessages: cap, stats, scope, position, tools });
  } finally { database.close(); }
  if (position !== null && JSON.stringify(scope) !== JSON.stringify(await databaseIdentity(dbPath, sessionId))) {
    throw new Error(INVALID_CHAT_CURSOR);
  }
  return read;
}

// The deliver result of a send to an OpenCode session: the frame lands as a synthetic message, and a Phone receipt is
// dropped by design, so the write proves no receipt: `unknown`, never `submitted`. A not-sent result stays as it is.
export const openCodeDeliverOutcome = (outcome) => outcome?.outcome === 'not-sent' ? outcome : { outcome: 'unknown' };
