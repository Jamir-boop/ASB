// The chat view of one OpenCode session (contract P1), read-only: the newest user prompts and assistant text of the
// row's own database. Nothing is cached: the text exists only during the call, and any missing table or column, lock,
// or other error throws, so the route answers 404 and never retries.
import { loadNativeSqlite } from './codex-data.mjs';
import { cutText } from './activity-messages.mjs';
import { fitChatTurns } from './claude-chat.mjs';

const MAX_TURNS = 30;
const MAX_TEXT = 2_000;
// The busy timeout of a read-only open: a database that a write holds gives an error after this time, not a wait loop.
const BUSY_MS = 250;
const MESSAGE_COLUMNS = ['session_id', 'type', 'time_created', 'data'];
const PART_COLUMNS = ['session_id', 'message_id', 'type', 'time_created', 'data'];
// Rune's own store holds its internal sessions; ASB never opens it.
const RUNE_DIR = /(?:^|[\\/])rune-opencode(?:[\\/]|$)/i;
const ROLES = ['user', 'assistant'];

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

// The turns of one session, oldest first, before the limit: the parts table when it holds text, else `data.content`.
function readTurns(database, sessionId, partsReady) {
  const parts = partsReady ? database.prepare(`select m.type as role, p.message_id as mid, p.time_created as at, p.data as data
    from session_part p join session_message m on m.id = p.message_id
    where p.session_id = ? and p.type = 'text' and m.type in ('user', 'assistant') order by p.time_created;`).all(sessionId) : [];
  if (parts.length) {
    const groups = [];
    for (const row of parts) {
      const text = partText(row.data);
      if (!ROLES.includes(row.role) || !text) continue;
      const last = groups.at(-1);
      if (last && last.mid === row.mid && last.role === row.role) last.texts.push(text);
      else groups.push({ mid: row.mid, role: row.role, atMs: atMs(row.at), texts: [text] });
    }
    return groups.map((group) => ({ role: group.role, text: (group.role === 'assistant' ? group.texts.join('\n\n') : group.texts.join('\n')).trim(),
      atMs: group.atMs })).filter((turn) => turn.text);
  }
  const messages = database.prepare(`select type, time_created, data from session_message
    where session_id = ? and type in ('user', 'assistant') order by time_created;`).all(sessionId);
  return messages.map((row) => ({ role: row.type, text: (row.type === 'assistant' ? contentTexts(row.data).join('\n\n') : contentTexts(row.data).join('\n')).trim(),
    atMs: atMs(row.time_created) })).filter((turn) => turn.text);
}

// The bytes of the route reply, `api` and a worst-case threadId included, so the whole reply stays under the cap.
const replyBytes = (turns, more) => Buffer.byteLength(JSON.stringify({ api: 1, threadId: 'x'.repeat(512), turns, more }));

// The reply body of the chat route: the newest `limit` turns of the session, and `more` when older turns exist.
// Any failure of the schema, the lock, or the read throws: the caller gives 404 `No chat for this session.`.
export async function readOpenCodeChat({ dbPath, sessionId, limit = MAX_TURNS } = {}) {
  if (typeof dbPath !== 'string' || !dbPath || RUNE_DIR.test(dbPath)) throw new Error('No OpenCode chat database.');
  if (typeof sessionId !== 'string' || !sessionId) throw new Error('No OpenCode session.');
  const sqlite = await loadNativeSqlite();
  if (!sqlite?.DatabaseSync) throw new Error('No SQLite reader.');
  const database = new sqlite.DatabaseSync(dbPath, { readOnly: true, timeout: BUSY_MS });
  let turns;
  try {
    const tables = new Set(database.prepare("select name from sqlite_master where type = 'table' and name in ('session_message', 'session_part');")
      .all().map((row) => row.name));
    if (!tables.has('session_message')) throw new Error('No OpenCode message table.');
    const columns = (table) => new Set(database.prepare(`pragma table_info(${table});`).all().map((row) => row.name));
    const message = columns('session_message');
    if (!MESSAGE_COLUMNS.every((name) => message.has(name))) throw new Error('OpenCode schema mismatch.');
    const part = tables.has('session_part') ? columns('session_part') : null;
    const partsReady = part != null && PART_COLUMNS.every((name) => part.has(name));
    turns = readTurns(database, sessionId, partsReady);
  } finally { database.close(); }
  const count = Number.isInteger(limit) && limit >= 1 && limit <= MAX_TURNS ? limit : MAX_TURNS;
  const shaped = turns.slice(-count).map((turn) => {
    const points = [...turn.text];
    return { ...turn, text: cutText(turn.text), cut: points.length > MAX_TEXT };
  });
  return fitChatTurns(shaped, turns.length > count, replyBytes);
}

// The deliver result of a send to an OpenCode session: the frame lands as a synthetic message, and a Phone receipt is
// dropped by design, so the write proves no receipt: `unknown`, never `submitted`. A not-sent result stays as it is.
export const openCodeDeliverOutcome = (outcome) => outcome?.outcome === 'not-sent' ? outcome : { outcome: 'unknown' };
