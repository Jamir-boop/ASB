// Makes chat.json: the results of the baseline chat readers (src/*-chat.mjs) and message modules (src/activity-messages.mjs, src/claude-messages.mjs)
// for fixed and random made-up files and databases (always the same input).
// Use: TZ=UTC LANG=en_US.UTF-8 ASB_BASELINE=<baseline folder> node make-chat.mjs [<cases for each table>] > chat.json
// A larger count or another SEED gives a longer check: `ASB_CHAT_VALUES=<file> cargo test -p asb-core --test baseline chat_values`.
import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { pathToFileURL } from 'node:url';
import zlib from 'node:zlib';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const count = Number(process.argv[2] ?? 7);
const { INVALID_CHAT_CURSOR, readClaudeChat, validChatReply } = await load('claude-chat.mjs');
const { readCodexChat } = await load('codex-chat.mjs');
const { readOpenCodeChat } = await load('opencode-chat.mjs');
const { readAgyChat } = await load('agy-chat.mjs');
const { readPiChat } = await load('pi-chat.mjs');
const { readMcodeChat } = await load('mcode-chat.mjs');
const { createActivityMessages } = await load('activity-messages.mjs');
const { createClaudeMessages } = await load('claude-messages.mjs');
const { mergePeerRows, validActivity } = await load('machine-peers.mjs');
const { pathKey } = await load('usage-scan-cache.mjs');

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261222);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const many = (make, times = count) => Array.from({ length: times }, (_, index) => make(index));
async function table(make, times = count) {
  const rows = [];
  for (let index = 0; index < times; index += 1) rows.push(await make(index));
  return rows;
}

const work = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-chat-values-'));
const NOW = Date.parse('2026-10-20T12:30:00Z');
const DAY = 86_400_000;
const iso = (ms) => new Date(ms).toISOString();

// Rust has U+FFFD in place of a lone surrogate.
const clean = (value) => typeof value === 'string' ? value.toWellFormed() : Array.isArray(value) ? value.map(clean)
  : value && typeof value === 'object' ? Object.fromEntries(Object.entries(value).map(([key, item]) => [clean(key), clean(item)])) : value;
// A long result as its length and its hash.
const short = (value) => {
  const text = JSON.stringify(clean(value));
  return text.length < 2000 ? clean(value) : { bytes: Buffer.byteLength(text), sha256: createHash('sha256').update(text).digest('hex') };
};

// JSON text can hold what JSON.stringify cannot write: @INF becomes a number that is too large.
const NASTY = [null, undefined, '', 'x', ' ', -1, 0, 0.5, '@INF', 2 ** 53, 1e300, true, false, [], {}, [1], { a: 1 }];
const json = (value) => (JSON.stringify(value) ?? 'null').replaceAll('"@INF"', '1e999');
function mutate(value, part) {
  if (chance(part)) return pick(NASTY);
  if (Array.isArray(value)) return value.map((item) => mutate(item, part));
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, mutate(item, part)]));
  return value;
}

// ---- The bytes of a file: a list of latin1 texts and [text, times] pairs. ----
const bytesOf = (parts) => Buffer.concat(parts.map((part) => typeof part === 'string' ? Buffer.from(part, 'latin1')
  : Buffer.alloc(part[0].length * part[1], Buffer.from(part[0], 'latin1'))));
const latin1 = (text) => Buffer.from(text).toString('latin1');

const BROKEN = ['', ' ', '\u00a0', 'null', '1', '"text"', '[]', '{}', '{', '[{"type":"user"}]', '1e999', '{"message":null}', '\ufeff{"type":"user","message":{"content":"x"}}'];
// One line, sometimes with damage.
function lineOf(record, part) {
  let line = latin1(json(chance(0.3) ? mutate(record, part) : record));
  if (chance(0.03)) line = latin1(pick(BROKEN));
  if (chance(0.02)) line = line.slice(0, int(line.length));
  if (chance(0.02)) line = line.slice(int(line.length));
  if (chance(0.03)) { const at = int(line.length); line = `${line.slice(0, at)}${pick(['\xff', '\xe2\x82', '\xf0\x9f', '\x00', '\\ud83d', '\xc2\x85'])}${line.slice(at)}`; }
  if (chance(0.03)) line = line.replace('{', `{${pick(['"type":"user",', '"type":"x",', '"content":"first",', '"message":{"content":"first"},'])}`);
  if (chance(0.02)) line = `${latin1('\ufeff')}${line}`;
  return line + (chance(0.05) ? '\r' : '');
}
const linesOf = (record, times, part = 0.05) => many(() => lineOf(record(), part), times);

const phone = (file = 'shot.png', size = '2 KB') => `[Sent from the owner's phone (Pixel) through ASB.]\nAttached file: /tmp/made-up/phone-files/0123456789abcdef0123456789abcdef/${file} (${file}, ${size})\nLook.`;
const header = (from, session = 's1', end = 'Reply with send_message.') => `[ASB Bridge peer message ${pick(['', 'in_1 ', 'a b '])}from ${from}sessionId ${session}. ${end}]`;
const LONG = ['a'.repeat(1999), 'a'.repeat(2000), 'a'.repeat(2001), '\ud83d\ude00'.repeat(1000), '\ud83d\ude00'.repeat(2000), `${'\ud83d\ude00'.repeat(2000)}x`, `${'a'.repeat(1998)}  b`, `${'e'.repeat(1999)}\u0301\u0301`];
const TEXTS = ['Hi', 'Two\nlines', '\n\nEdge\n', '', ' ', '\u00a0', '\ufeff', '\ud83d\ude00', 'half \ud83d', '\udc00 half', 'caf\u00e9 \u2028 x', '\u0085next', '\u0000\u001b[1m', 'a\r\nb', '"q" \\ /', '</script>',
  '<system-reminder>no</system-reminder>', '<system-reminder>no</system-reminder>Yes <system-reminder>\nno\n</system-reminder>!', '<system-reminder>open', '<command-name>/x</command-name>', '<local-command-stdout>', '<bash-input>x',
  '<cross-session-message from="a1" from-name=" Desk ">\nBody\n</cross-session-message>', '<cross-session-message from="Phone">\r\nBody</cross-session-message>', '<cross-session-message from-name="">x</cross-session-message>',
  '<cross-session-message from="x"', '<cross-session-messages from="x">b</cross-session-message>', '<cross-session-message from="x">\nno end', `<cross-session-message from="${'n'.repeat(140)}">`];
const phoneText = () => pick([phone(), phone('a b.txt', '1 B'), phone('x.png', '10.5 MB'), phone('\ud83d\ude00.png', '0 B'), `${phone()}\n${phone()}`, 'Attached file: no path', 'Plain']);
const PEERS = ['', 'Phone, ', 'Phone-2, ', 'user, ', 'user-3, ', 'Desk Peer, ', ' , ', 'a, b, ', '[x], ', `${'\ud83d\ude00'.repeat(130)}, `, 'Phone [a1], ', '\ud83d, '];
const peerText = () => {
  const from = pick(PEERS), line = chance(0.5) ? header(from, pick(['s1', 's 2', 's.3', 's1'])) : `Peer message ${pick(['', 'in_1 '])}from ${from}sessionId ${pick(['s1', 's 2', ''])}`;
  return `${line}${pick(['\n', '\n', '\n', '\r\n', '', '\u2028'])}${pick([phoneText(), pick(TEXTS)])}`;
};
const text = () => chance(0.01) ? pick(LONG) : chance(0.2) ? peerText() : chance(0.1) ? phoneText() : chance(0.5) ? `Turn ${int(1000)}` : pick(TEXTS);
const TIMES = ['2026-10-20', '2026-10-20 10:00+01', 'Tue, 20 Oct 2026 10:00:00 GMT', '', 'bad', '1969-12-31T23:59:59Z', 5, null, NOW];
const time = () => chance(0.05) ? pick(TIMES) : iso(NOW - int(100_000));

const PATHS = ['/home/x/work/a.txt', 'C:\\work\\b.txt', '/', '', 'one', '/a//b\\\\c/', '/\ud83d\ude00/\n/x\u0007'];
const toolUse = () => {
  const name = pick(['Bash', 'Read', 'Edit', 'Write', 'NotebookEdit', 'Grep', 'Glob', 'Agent', 'Task', 'WebFetch', 'WebSearch', 'Skill', 'SendMessage', 'SendMessage', 'mcp__a__b', 'mcp__a', 'mcp__a__', 'mcp____x', 'Other', '', 'n'.repeat(70), 'x\ny']);
  const label = () => chance(0.5) ? pick(TEXTS) : pick(['Short', '\u0007'.repeat(3) + 'l'.repeat(121), '\ud83d\ude00'.repeat(121), '<system-reminder>a\nb</system-reminder>c\nd', '\rx']);
  const input = { SendMessage: { to: pick(['Phone', 'Phone-2a [0f]', 'user-12', 'user-', 'Phone ', 'main', 'Phone\n']), message: text() }, Read: { file_path: pick(PATHS) }, Edit: { file_path: pick(PATHS) }, Write: { file_path: pick(PATHS) },
    NotebookEdit: { notebook_path: pick(PATHS) }, WebFetch: { url: pick(['https://Example.com:443/a', 'http://b\u00fccher.example:8080/?q', 'nope', '', 'file:///x', 'https://[::1]:1/', 'data:x', 'https://a b/']) } }[name]
    ?? { description: label(), pattern: label(), query: label(), skill: label(), command: 'secret' };
  return { type: 'tool_use', id: pick(['t1', 't2', 't3', 't4', 't5']), name, input };
};
const block = () => chance(0.55) ? { type: 'text', text: text() } : chance(0.75) ? toolUse() : pick([{ type: 'thinking', thinking: 'hidden' }, { type: 'image' }, null, 'x', { type: 'text', text: 5 }]);
const content = () => chance(0.3) ? text() : many(block, int(5));
const claudeRecord = () => {
  const record = { timestamp: time(), ...(chance(0.05) ? { isSidechain: pick([true, false, 1]) } : {}) };
  const origin = () => ({ kind: pick(['peer', 'peer', 'human', 'task', undefined]), name: pick(['Phone', 'Phone-2', 'user', ' Desk ', '', 'n'.repeat(130), 5, undefined]), body: pick([text(), undefined, 7]) });
  const kind = int(10);
  if (kind < 4) return { ...record, type: 'assistant', message: { id: pick(['m1', 'm1', 'm2', 'm3', '', undefined]), content: content() } };
  if (kind < 6) return { ...record, type: 'user', message: { content: chance(0.8) ? text() : content() }, ...(chance(0.2) ? { origin: origin() } : {}), ...(chance(0.1) ? { isMeta: true } : {}), ...(chance(0.05) ? { isCompactSummary: true } : {}) };
  if (kind < 8) return { ...record, type: 'user', message: { content: many(() => ({ type: 'tool_result', tool_use_id: pick(['t1', 't2', 't3', 't4']), content: 'secret', ...(chance(0.4) ? { is_error: pick([true, false, 'x']) } : {}) }), 1 + int(2)) } };
  if (kind === 8) return { ...record, type: 'attachment', attachment: { type: pick(['queued_command', 'queued_command', 'other']), origin: origin() } };
  return { ...record, type: pick(['system', 'summary', 'progress']), message: { content: 'hidden' } };
};

const codexRecord = () => {
  const event = (payload) => ({ type: chance(0.97) ? 'event_msg' : 'response_item', timestamp: time(), payload });
  const item = (value) => event({ type: 'item_completed', thread_id: 't', item: value });
  const message = () => chance(0.1) ? pick(['<environment_context>x', '<turn_aborted>', '<user_instructions>y', '[ASB Bridge peer message broken]\nx', 'Peer message x']) : text();
  const blocks = (type) => many(() => ({ type: chance(0.9) ? type : pick(['text', 'Text', 'Image']), text: message() }), 1 + int(2));
  const kind = int(12);
  if (kind < 3) return event({ type: 'user_message', message: message() });
  if (kind < 5) return event({ type: 'agent_message', message: message() });
  if (kind < 7) return item({ type: 'UserMessage', content: blocks('text') });
  if (kind < 9) return item({ type: 'AgentMessage', phase: 'commentary', content: blocks('Text') });
  if (kind === 9) return item({ type: 'FunctionCallOutput', namespace: pick(['asb_bridge', 'asb_bridge', 'shell']), name: pick(['peer_message', 'peer_message', 'exec']), output: pick([peerText(), `${header('Phone, ', 's1')}\nBody`, 'none']) });
  if (kind === 10) return item({ type: 'McpToolCall', server: pick(['asb_bridge', 'asb_bridge', 'x']), tool: pick(['send_message', 'send_message', 'list']), arguments: { sessionId: pick(['s1', 's1', 's2', 5]), text: message() } });
  return event({ type: 'token_count', note: 'user_message' });
};

const AGY_ID = '11111111-2222-4333-8444-555555555555';
const agyRecord = () => ({ step_index: int(9), created_at: time(), status: pick(['DONE', 'RUNNING', 'ERROR', 'CANCELED', undefined]), ...(chance(0.5)
  ? { type: 'USER_INPUT', source: pick(['USER_EXPLICIT', 'USER_EXPLICIT', undefined, 'SYSTEM']), content: chance(0.9) ? `${pick(['', 'pre '])}<USER_REQUEST>${text()}</USER_REQUEST>${pick(['', '<USER_REQUEST>2</USER_REQUEST>'])}` : pick(['none', '<USER_REQUEST>open']) }
  : { type: pick(['PLANNER_RESPONSE', 'PLANNER_RESPONSE', 'PLANNER_RESPONSE', 'RUN_COMMAND']), source: pick(['MODEL', 'MODEL', undefined, 'SYSTEM']), content: text(), thinking: 'hidden', tool_calls: many(() => ({ name: pick(['run_command', ' view \n', '\u0007x', '', '\ud83d\ude00'.repeat(65), 7]), args: { x: 'secret' } }), int(3)) }) });

const piRecord = () => ({ type: pick(['message', 'message', 'message', 'session']), id: 'e', timestamp: time(), message: chance(0.8)
  ? { role: pick(['user', 'assistant', 'assistant']), timestamp: pick([NOW, undefined, iso(NOW - 5)]), content: chance(0.3) ? text() : many(() => pick([{ type: 'text', text: text() }, { type: 'text', text: text() }, { type: 'toolCall', name: pick(['bash', 'read\nx', '', 5]) }, { type: 'thinking', thinking: 'hidden' }, null]), int(4)) }
  : { role: 'toolResult', toolName: pick(['bash', '', 7]), isError: pick([true, false, 1]), content: 'secret' } });

// ---- The walk through all pages of one chat. ----
const failure = (error) => ({ error: error.message === INVALID_CHAT_CURSOR ? 'cursor' : error.code === 'ENOENT' ? 'missing' : 'other' });
const LIMITS = [undefined, 1, 1, 2, 2, 3, 5, 30, 0, 31];
async function walk(read, grow = async () => {}) {
  const pages = [];
  let before;
  for (let number = 0; number < 400; number += 1) {
    let page;
    try { page = await read(before); } catch (error) { pages.push(failure(error)); break; }
    const { older, ...reply } = page;
    if (number === 0 && validChatReply({ api: 1, threadId: 'x', ...page }) === null) throw new Error('not valid');
    pages.push([short(reply), older === undefined ? null : older.split('.').slice(0, 2).join('.')]);
    if (number === 0) await grow();
    if (older === undefined) break;
    before = older;
  }
  return pages;
}

const FORMATS = { claude: ['projects/chat.jsonl', readClaudeChat], codex: ['chat.jsonl', readCodexChat], agy: [`.gemini/antigravity-cli/brain/${AGY_ID}/.system_generated/logs/transcript.jsonl`, readAgyChat],
  pi: ['pi.jsonl', readPiChat], mcode: ['mcode.jsonl', readMcodeChat] };
const RECORDS = { claude: claudeRecord, codex: codexRecord, agy: agyRecord, pi: piRecord, mcode: piRecord };
async function fileCase(format, parts, limit, tools, grown = '') {
  const [name, reader] = FORMATS[format];
  const file = path.join(work, name);
  await fs.mkdir(path.dirname(file), { recursive: true });
  await fs.writeFile(file, bytesOf(parts));
  const options = { limit, tools, conversationId: AGY_ID, homeDir: work };
  const pages = await walk((before) => reader(file, { ...options, before }), () => grown ? fs.appendFile(file, Buffer.from(grown, 'latin1')) : undefined);
  return [format, parts, limit ?? 30, tools, grown, pages];
}
const files = [];
for (const format of Object.keys(FORMATS)) files.push(...await table(() => {
  const lines = linesOf(RECORDS[format], pick([0, 1, 4, 10, 25, 60]));
  return fileCase(format, [`${lines.join('\n')}${chance(0.8) ? '\n' : ''}`], pick(LIMITS), chance(0.6), chance(0.3) ? `\n${linesOf(RECORDS[format], 3).join('\n')}\n` : '');
}, count * 4));

// ---- Long files: the tail windows, the 300 turns, and the size of a reply. ----
const PROMPTS = { claude: (value) => ({ type: 'user', timestamp: iso(NOW), message: { content: value } }), codex: (value) => ({ type: 'event_msg', timestamp: iso(NOW), payload: { type: 'user_message', message: value } }),
  agy: (value) => ({ type: 'USER_INPUT', created_at: iso(NOW), content: `<USER_REQUEST>${value}</USER_REQUEST>` }), pi: (value) => ({ type: 'message', timestamp: iso(NOW), message: { role: 'user', content: value } }) };
const turns = (format, first, last) => many((index) => `${latin1(json(PROMPTS[format](`Turn ${first + index}`)))}\n`, last - first + 1).join('');
const MIB = 1024 * 1024;
const fill = (bytes) => [['x', bytes - 1], '\n'];
const long = [];
for (const format of Object.keys(PROMPTS)) {
  long.push(await fileCase(format, [turns(format, 1, 350)], undefined, false, turns(format, 351, 360)));
  long.push(await fileCase(format, [turns(format, 1, 12), ...fill(6 * MIB), turns(format, 13, 30), ...fill(3 * MIB), turns(format, 31, 40)], 7, true));
  // 2,000 characters of 6 bytes in JSON: 21 or 22 of such turns fill a reply.
  const wide = latin1(json(PROMPTS[format]('@'))).split('@');
  long.push(await fileCase(format, many(() => [wide[0], ['\\u0001', 2000], `${wide[1]}\n`], 40).flat(), undefined, true));
}
const big = turns('claude', 1, 4), end = turns('claude', 5, 8);
for (const size of [8 * MIB - 1, 8 * MIB, 8 * MIB + 1]) long.push(await fileCase('claude', [big, ...fill(size - big.length - end.length), end], 3, false));
long.push(await fileCase('claude', [big, ...fill(33 * MIB), end], 3, false), await fileCase('claude', [big, ['x', 9 * MIB]], 3, false));
// Tools and texts near the limit of 256 KiB, in runs that collapse.
const wideLine = (record, length) => { const [head, tail] = json(record).split('@'); return [head, ['\\u0001', length], `${tail}\n`]; };
const wideTool = (index) => wideLine({ type: 'assistant', timestamp: iso(NOW), message: { id: `m${index}`, content: [{ type: 'tool_use', id: 't', name: 'Bash', input: { description: '@' } }] } }, int(122));
const wideText = () => wideLine({ type: 'user', timestamp: iso(NOW), message: { content: '@' } }, pick([10, 1500, 2000, 2001]));
long.push(...await table(() => fileCase('claude', many((index) => chance(0.5) ? many(() => wideTool(index), 1 + int(14)).flat() : many(wideText, 1 + int(3)).flat(), 30).flat(), undefined, true), Math.ceil(count / 3)));
// More than 999 parts in one record reach the position of the next record.
const parts = many((index) => index % 3 === 1 ? { type: 'text', text: `Part ${index}` } : { type: 'tool_use', id: 't', name: 'Read', input: {} }, 1005);
long.push(await fileCase('claude', [`${json({ type: 'assistant', message: { id: 'a', content: [parts[0]] } })}\n${json({ type: 'assistant', message: { id: 'a', content: parts.filter((part) => part.type === 'tool_use').concat(parts) } })}\n`, turns('claude', 1, 3)], 2, true));

// ---- Compressed Codex logs. ----
const stream = (bytes) => new Promise((resolve, reject) => {
  const encoder = zlib.createZstdCompress(), pieces = [];
  encoder.on('data', (piece) => pieces.push(piece)).on('end', () => resolve(Buffer.concat(pieces))).on('error', reject).end(bytes);
});
async function packedCase(bytes, limit, tools) {
  const file = path.join(work, 'packed.jsonl');
  await fs.writeFile(`${file}.zst`, bytes);
  return [bytes.toString('base64'), limit ?? 30, tools, await walk((before) => readCodexChat(file, { limit, tools, before }))];
}
const packed = await table(async (index) => {
  const frame = () => zlib.zstdCompressSync(Buffer.from(linesOf(codexRecord, pick([0, 1, 5, 40])).join('\n') + '\n', 'latin1'));
  let bytes = frame();
  const change = index % 8;
  if (change === 1) bytes = Buffer.concat([bytes, frame()]);
  if (change === 2) bytes = Buffer.concat([bytes, Buffer.from('garbage after the frame')]);
  if (change === 3) bytes = bytes.subarray(0, int(bytes.length));
  if (change === 4) bytes = await stream(Buffer.from(linesOf(codexRecord, 5).join('\n')));
  if (change === 5) bytes[int(Math.min(12, bytes.length))] ^= 1 << int(8);
  if (change === 6) bytes[int(bytes.length)] ^= 1 << int(8);
  return packedCase(bytes, pick(LIMITS), chance(0.5));
}, count * 4);
const packedText = (list) => zlib.zstdCompressSync(bytesOf(list));
packed.push(await packedCase(packedText([turns('codex', 1, 350)])), await packedCase(packedText([turns('codex', 1, 40), ...fill(4 * MIB), ...fill(4 * MIB + 1), ...fill(4 * MIB + 2), turns('codex', 41, 60)]), 9, false),
  await packedCase(packedText([turns('codex', 1, 20), ...fill(3 * MIB), turns('codex', 21, 40), ...fill(3 * MIB)]), 9, false), await packedCase(Buffer.concat([packedText([turns('codex', 1, 2), ['x', 200_000], '\n']), packedText([turns('codex', 3, 4)])])));
// A flush before the end: the frame has its size in the header, and an empty last block.
const flushed = (bytes, checksum) => new Promise((resolve, reject) => {
  const encoder = zlib.createZstdCompress({ pledgedSrcSize: bytes.length, params: { [zlib.constants.ZSTD_c_checksumFlag]: checksum } }), pieces = [];
  encoder.on('data', (piece) => pieces.push(piece)).on('end', () => resolve(Buffer.concat(pieces))).on('error', reject).write(bytes);
  encoder.flush(zlib.constants.ZSTD_e_flush, () => encoder.end());
});
for (const [last, checksum] of [[3, 0], [350, 0], [350, 1]]) packed.push(await packedCase(await flushed(bytesOf([turns('codex', 1, last)]), checksum)));

// ---- OpenCode databases. ----
const COLUMNS = { session_message: ['id text', 'session_id text', 'type text', 'seq integer', 'time_created integer', 'data text'], session_part: ['message_id text', 'session_id text', 'type text', 'time_created integer', 'data text'] };
function fillTable(database, name, columns, rows) {
  database.exec(`create table ${name} (${columns.join(', ')});`);
  if (!columns.length) return;
  const insert = database.prepare(`insert into ${name} values (${columns.map(() => '?').join(', ')})`);
  database.exec('begin');
  for (const row of rows) insert.run(...row);
  database.exec('commit');
}
// A schema with a damaged letter: the result has the name of the schema, not the one of the statement.
const damaged = (columns, at) => columns.map((column, index) => index === at ? column[0].toUpperCase() + column.slice(1) : column);
const cell = (value, part = 0.01) => chance(part) ? pick([null, '', 'x', 1.5, -1, 0, 2 ** 53 - 1, 1e300]) : value;
const openCode = await table(async (index) => {
  const part = pick([0, 0, 0.01]);
  const messages = many((number) => {
    const type = pick(['user', 'user', 'assistant', 'assistant', 'assistant', 'synthetic', 'system']);
    const data = type === 'user' ? (chance(0.8) ? { text: text() } : { content: many(() => ({ type: 'text', text: text() }), int(3)) })
      : type === 'assistant' ? { content: chance(0.5) ? [] : many(() => ({ type: pick(['text', 'text', 'tool']), text: text() }), int(4)) } : { text: chance(0.8) ? peerText() : text() };
    return [cell(`m${chance(0.02) ? 1 : number}`, part), cell(chance(0.95) ? 'ses_1' : 'ses_2', part), cell(type, part), cell(number, part), cell(NOW + Math.floor(number / pick([1, 1, 5])), part), cell(lineOf(data, 0.05).replaceAll(/[^\x20-\x7e]/g, '?'), part)];
  }, pick([0, 1, 5, 20, 70]));
  const pieces = messages.filter((row) => row[2] === 'assistant' || chance(0.05)).flatMap((row) => many(() => {
    const type = pick(['text', 'text', 'tool', 'reasoning']);
    return [row[0], cell('ses_1', part), type, cell(NOW + int(5), part), json(mutate(type === 'tool' ? { type: 'tool', name: pick(['asb_bridge_send_message', 'send_message', 'shell']), state: { input: { sessionId: pick(['s1', 's1', 's2', 's 2', 5]), text: text() } } } : { type, text: text() }, 0.03))];
  }, int(4)));
  const drop = (columns, rows, name) => {
    const at = columns.findIndex((column) => column.startsWith(name));
    return at < 0 ? [columns, rows] : [columns.toSpliced(at, 1), rows.map((row) => row.toSpliced(at, 1))];
  };
  const [messageColumns, messageRows] = drop(COLUMNS.session_message, messages, index % 4 === 1 ? 'seq' : index % 16 === 3 ? 'data' : '-');
  const [partColumns, partRows] = drop(COLUMNS.session_part, pieces, index % 16 === 5 ? 'type' : '-');
  const tables = [['session_message', damaged(messageColumns, index % 8 === 6 ? 0 : -1), messageRows], ...(index % 6 === 4 ? [] : [['session_part', damaged(partColumns, index % 16 === 9 ? 0 : -1), partRows]])];
  const file = path.join(work, `opencode-${index}.db`);
  const database = new DatabaseSync(file);
  for (const [name, columns, rows] of tables) fillTable(database, name, columns, rows);
  database.close();
  const [limit, tools, pageSize, maxMessages] = [pick(LIMITS), chance(0.5), pick([3, 10, 200]), pick([15, 2000, 2000])];
  return [tables, limit ?? 30, tools, pageSize, maxMessages, await walk((before) => readOpenCodeChat({ dbPath: file, sessionId: 'ses_1', limit, tools, before, pageSize, maxMessages }))];
}, count * 4);

// ---- The checks of a reply of another machine. ----
const reply = () => ({ api: 1, threadId: pick(['x', 'x', '\ud83d\ude00'.repeat(256), 'x'.repeat(513)]), more: chance(0.5), ...(chance(0.3) ? { older: pick(['a.b.c', '', 'x'.repeat(128), 'x'.repeat(129), '\u00e9']) } : {}), turns: many(() => pick([
  { role: 'user', text: text(), atMs: NOW, cut: false }, { cut: true, atMs: 1.5, text: 'a'.repeat(pick([2000, 2001])), role: 'assistant' }, { role: 'peer', name: 'Phone', text: 'x', atMs: 0, cut: false, fromPhone: true, attachments: many(() => ({ name: pick(['a.png', 'a.png', 'a/b', '\ud83d\ude00'.repeat(255), 'x'.repeat(256)]), size: pick([0, 5, 1.5, -1]) }), pick([1, 1, 4, 5, 0])) },
  { role: 'peer', name: 'n', text: 'x', atMs: 0, cut: false }, { role: 'tool', name: 'x'.repeat(pick([1, 64, 65])), label: '\ud83d\ude00'.repeat(pick([1, 120, 121])), state: pick(['done', 'failed', 'running', 'stopped', 'x']), atMs: 1 }, { role: 'tool', more: pick([1, 0, 1.5, 2 ** 53]) }]), int(5)) });
const run = (tools, texts, more) => ({ api: 1, threadId: 'x', more: false, turns: [...many(() => ({ role: 'user', text: '', atMs: 0, cut: false }), texts), ...many(() => ({ role: 'tool', name: '', label: '', state: 'done', atMs: 0 }), tools), ...many(() => ({ role: 'tool', more: 1 }), more)] });
const replies = [...many(() => { const value = reply(); return chance(0.3) ? mutate(value, 0.05) : value; }, count * 10), run(12, 30, 1), run(13, 0, 0), run(11, 0, 1), run(12, 31, 0), run(12, 1, 2)]
  .map((value) => { const document = json(value).replaceAll(/\\ud[89a-f][0-9a-f]{2}/g, '?'); return [document, validChatReply(JSON.parse(document)) !== null]; });

// ---- The messages in the Claude transcripts, with their saved cache. ----
const uuid = (number) => `00000000-0000-4000-8000-${String(number).padStart(12, '0')}`;
const body = () => chance(0.02) ? pick(['a'.repeat(2000), '\ud83d\ude00'.repeat(2001)]) : pick(['Same.', 'Same.', 'Done.', ' Done.\n', 'half \ud83d', 'One\n</cross-session-message>\nTwo', 'x\ny', ' ', `Body ${int(100)}.`]);
const eventTime = () => chance(0.03) ? pick(TIMES) : iso(NOW - pick([0, 1, 60_000, 119_999, 120_000, 120_001, DAY, DAY + 1, 3 * DAY, 29 * DAY, 31 * DAY]) - int(3) + int(3));
const send = () => ({ type: 'tool_use', name: pick(['SendMessage', 'SendMessage', 'mcp__a__send_message', 'x_SendMessage', 'SendMessages', 5, '']), id: chance(0.1) ? pick(['C1', '\u00e9', '']) : `c${int(12)}`,
  input: { [pick(['to', 'to', 'to', 'session_id'])]: pick(['beta-helper', uuid(1), `LOCAL_${uuid(2)}`, `local_${uuid(4)}`, 'main', 'a0123456789abcdef', 'uds:/run/x.sock', '\ud83d\ude00'.repeat(70), `${'n'.repeat(119)}\ud83d\ude00`, '']), message: body() } });
const messageEvent = () => {
  const base = { timestamp: eventTime(), sessionId: pick([uuid(1), uuid(2), uuid(9), undefined, '', 5]) };
  const kind = int(9);
  const envelope = () => `<cross-session-message ${pick([`from-session="${uuid(1)}" from-name="alpha"`, `from="local_${uuid(4)}" name=" n "`, `from="${uuid(2)}"`, 'from="uds:/x"', ''])}>\n${body()}\n</cross-session-message>`;
  if (kind < 4) return { ...base, type: 'assistant', message: { content: many(() => chance(0.85) ? send() : { type: 'text', text: 'SendMessage' }, 1 + int(2)) } };
  if (kind < 6) return { ...base, type: 'user', isMeta: pick([true, true, true, false]), uuid: chance(0.1) ? pick(['c1', '']) : `u${int(9)}`, message: { content: chance(0.6) ? `${pick(['', 'Another session sent this:\n', 'x'.repeat(199), 'x'.repeat(200)])}${envelope()}${pick(['', '\n\nA note.'])}` : [{ type: 'text', text: envelope() }, { type: 'text' }] } };
  if (kind === 6) return { ...base, type: 'attachment', uuid: pick(['q1', 'q2']), attachment: { type: 'queued_command', prompt: `${pick(['', ' '])}${envelope()}${pick(['', ' ', '.'])}` } };
  return { ...base, type: 'user', ...(chance(0.4) ? { toolUseResult: { success: pick([false, true]) } } : {}), message: { content: [{ type: 'tool_result', tool_use_id: chance(0.1) ? pick([5, undefined]) : `c${int(12)}`, content: pick(['{"success":false}', '{"success": false}', [{ type: 'text', text: '{"success":false,"x":1}' }], 'ok']) }] } };
};
const transcripts = await table(async (index) => {
  const home = path.join(work, `messages-${index}`), folder = path.join(home, 'projects', 'p');
  const state = path.join(home, 'state', 'cache.json');
  await fs.mkdir(folder, { recursive: true });
  await fs.mkdir(path.dirname(state), { mode: 0o700 });
  const names = [`${uuid(1)}.jsonl`, `${uuid(2)}.jsonl`, 'note.txt', '.jsonl'];
  const keys = names.map((name) => pathKey(path.join(folder, name)));
  const steps = [];
  const contents = new Map();
  let reader;
  for (let number = 0; number < 5; number += 1) {
    const writes = [];
    for (const [at, name] of names.entries()) {
      if (number > 0 && chance(0.5)) continue;
      const lines = linesOf(messageEvent, int(6), 0.02).join('\n') + pick(['\n', '\n', '', '\n{"cut":"SendMessage']);
      const old = contents.get(name) ?? '';
      const body = number > 0 && chance(0.7) ? old + lines : number > 0 && chance(0.3) ? old.slice(0, int(old.length)) : lines;
      // Another time for each step: the change time alone is too coarse for a fast test.
      const atMs = NOW - pick([0, 0, 0, 2 * DAY, 31 * DAY]) + number;
      contents.set(name, body);
      await fs.writeFile(path.join(folder, name), Buffer.from(body, 'latin1'));
      await fs.utimes(path.join(folder, name), new Date(atMs), new Date(atMs));
      writes.push([at, body, atMs]);
    }
    const stats = await Promise.all(names.map((name) => fs.stat(path.join(folder, name))));
    const saved = await fs.readFile(state, 'utf8').catch(() => '');
    // The parts of the state that differ on each PC get a fixed form.
    const outer = (value) => names.reduce((result, _, at) => result.replaceAll(`@key${at}`, keys[at]).replaceAll(`"@ino${at}"`, stats[at].ino).replaceAll(`"@dev${at}"`, stats[at].dev).replaceAll(`"@ctime${at}"`, stats[at].ctimeMs), value);
    const inner = (value) => { const document = JSON.parse(value); for (const [at, key] of keys.entries()) if (document.files[key]) Object.assign(document.files[key], { ino: `@ino${at}`, dev: `@dev${at}`, ctimeMs: `@ctime${at}` }); return keys.reduce((result, key, at) => result.replaceAll(key, `@key${at}`), JSON.stringify(document)); };
    // A restart, sometimes with a changed state file.
    let changed = null;
    if (number === 0 || chance(0.5)) {
      reader = null;
      if (saved && chance(0.5)) {
        // The new times and IDs of the files, so that the entry counts as the last scan of the file.
        changed = json(mutate(JSON.parse(inner(saved)), pick([0, 0.01, 0.03])));
        await fs.writeFile(state, outer(changed), { mode: 0o600 });
      }
    }
    const isNew = !reader;
    const counts = isNew ? {} : reader.counts;
    if (isNew) reader = { counts, ...createClaudeMessages({ readSources: async () => [{ enabled: true, provider: 'claude-desktop-code', projectsDir: path.join(home, 'projects') }], homeDir: home, now: () => NOW + number * 1000, stats: counts, stateFile: state, log: () => {} }) };
    const since = NOW - pick([DAY, 7 * DAY, 30 * DAY, 90 * DAY]);
    const rows = await reader.records(since);
    const texts = [];
    for (const row of rows) texts.push(await reader.text(row));
    const after = await fs.readFile(state, 'utf8').catch(() => '');
    steps.push([writes, isNew, changed, since, short(rows.map(({ id, direction, from, to, label, atMs, status, reason, hash }, at) => [id, direction, from, to, label, atMs, status, reason, hash, texts[at]])),
      [counts.readBytes ?? 0, counts.lineBytesRead ?? 0, counts.linesRead ?? 0], after === saved && !changed ? null : clean(inner(after))]);
  }
  return [names, steps];
}, count);

// ---- The reports, threads, and member replies. ----
const MACHINE = 'a'.repeat(16), MEMBERS = ['b'.repeat(16), 'c'.repeat(16)];
const board = { threads: [] };
mergePeerRows(board, [], { machineId: MACHINE, name: 'own' }, NOW);
const LOOKUP = Object.getOwnPropertySymbols(board).find((symbol) => symbol.description === 'ASB row key lookup');
const STATUSES = ['accepted', 'started', 'steered', 'delivered', 'socket-written', 'pending', 'submitting', 'held', 'not-sent', 'refused', 'denied', 'dropped', 'expired', 'unknown', 'new', null, ''];
const REASONS = [null, '', 'x is not reachable. Nothing sent.', 'Message too large: 2', 'Too many messages.', 'It refused the message. Nothing sent.', 'other'];
const messageId = () => chance(0.8) ? `i${int(12)}` : pick(['I1', 'claude:c1', 'bad id', '', 'x'.repeat(128), 'x'.repeat(129), null]);
const activity = await table(async (index) => {
  const home = path.join(work, `activity-${index}`), folder = path.join(home, 'codex', 'plugin-state', 'asb-bridge'), project = path.join(home, 'projects', 'p');
  await fs.mkdir(folder, { recursive: true });
  await fs.mkdir(project, { recursive: true });
  const databases = [];
  for (const owner of [1, 2, 3].slice(0, 1 + int(3))) {
    const columns = ['id text', 'peer_id text', 'direction text', 'text text', 'status text', 'created_at integer', 'status_reason text', 'kind text'];
    let rows = many(() => [messageId(), pick([uuid(1), uuid(2), uuid(3), uuid(9), 'no uuid']), pick(['in', 'in', 'out', 'out', 'both']),
      pick([body(), body(), `<cross-session-message from="x">\n${body()}\n</cross-session-message>\n`, body(), null, 5]), pick(STATUSES), cell(Math.floor((NOW - pick([0, 1, 60_000, 120_000, 121_000, DAY, 8 * DAY, 31 * DAY])) / 1000) - int(3), 0.03),
      pick(REASONS), pick(['message', 'message', 'message', 'message', 'idle-notice'])], int(9));
    const without = pick([columns.length, columns.length, columns.length, 7, 6, 5, 4]);
    rows = rows.map((row) => row.toSpliced(without, 1));
    const file = path.join(folder, `${uuid(owner)}.sqlite`);
    const database = new DatabaseSync(file);
    const names = damaged(columns.toSpliced(without, 1), index % 4 === 3 ? (index >> 2) % 7 : -1);
    fillTable(database, 'messages', names, rows);
    database.close();
    await fs.utimes(file, new Date(NOW), new Date(NOW));
    databases.push([uuid(owner), names, rows]);
  }
  const transcript = linesOf(messageEvent, int(12), 0).join('\n') + '\n';
  await fs.writeFile(path.join(project, `${uuid(1)}.jsonl`), Buffer.from(transcript, 'latin1'));
  await fs.utimes(path.join(project, `${uuid(1)}.jsonl`), new Date(NOW), new Date(NOW));
  const members = MEMBERS.slice(0, int(3)).map((machineId) => ({ machineId, name: pick(['zeta', 'Alpha', '']), state: pick(['online', 'offline']), lastReportAtMs: pick([0, NOW]), messages: validActivity({ usage: [], messages: many(() => {
    const own = body().toWellFormed();
    return mutate({ id: messageId() ?? 'n', from: pick([uuid(1), uuid(3), uuid(9), 'x']), to: pick([uuid(2), uuid(3), 'x']), atMs: Date.parse(eventTime()) || NOW, status: pick(['accepted', 'written', 'held', 'not-sent', 'unknown']), reason: pick(['', '', 'Refused', 'Not sent']),
      direction: pick(['in', 'in', 'out', 'both']), hash: createHash('sha256').update(own.trim()).digest('hex').slice(0, 16), label: pick(['alpha', '', 'l']), text: own.slice(0, 1500) }, 0.01);
  }, int(8)) }).messages }));
  const row = (id, extra) => ({ id, title: pick(['Beta', 'alpha', 'Alpha', '\u00c9t\u00e9', '\u0130', '\uffffz', '\ud83d\ude00', '', undefined]), provider: pick(['codex', 'claude-desktop-code', 'opencode', 'pi', undefined]), ...extra });
  const threads = [row('r1'), row('r2'), row('r3'), row(`m:${MEMBERS[0]}:x`, { remote: true, machineId: MEMBERS[0] }), row('m:other', { remote: true, machineId: 'd'.repeat(16) })];
  const keys = [[uuid(1), 'r1'], [uuid(2), pick(['r2', 'r2', null, 'gone'])], [uuid(3), pick(['r3', threads[3].id, 'm:other'])], [`local_${uuid(4)}`, 'r3'], ['x', 'r1']];
  const dashboard = Object.defineProperty({ threads }, LOOKUP, { value: new Map(keys) });
  const service = createActivityMessages({ dashboard: async () => dashboard, machine: () => ({ machineId: MACHINE, name: 'own' }), group: { activity: async () => members }, now: () => NOW,
    readSources: async () => [{ enabled: true, provider: 'codex', dataDir: path.join(home, 'codex') }], openCodeStateDir: () => path.join(home, 'none'),
    claudeMessages: createClaudeMessages({ readSources: async () => [{ enabled: true, provider: 'claude-desktop-code', projectsDir: path.join(home, 'projects') }], now: () => NOW }) });
  const period = pick(['24h', '7d', '7d', '30d']);
  const filters = [{ a: 'r1', b: 'r2' }, { seat: 'r1' }, { seat: `unknown:${MACHINE}` }, { status: 'not-sent', limit: 2 }, { status: 'unknown' }, { all: true, limit: 3 }, { all: true, from: NOW - DAY / 2, to: NOW - 1 }, { all: true, from: NOW - 200 * DAY, to: NOW }, { all: true, from: NOW, to: NOW }];
  const results = [short(await service.report(period)), short(await service.report(period, { text: false }))];
  for (const filter of filters) results.push(short(await service.thread(period, filter)));
  results.push(short((await service.memberReply(period)).messages));
  return [databases, transcript, clean(members), clean(threads.map(({ id, title, provider, remote, machineId }) => [id, String(title || ''), provider ?? '', remote ? machineId : null])), keys.filter(([, rowId]) => rowId), period, filters, results];
}, count * 3);

// ---- The label of WebFetch: the host of a URL. Hebrew and Arabic letters next to digits are not here (D-79). ----
const LABELS = ['a', '1a', 'B', 'xn--a', 'XN--A', 'xn--bcher-kva', '%78n--a', 'xn-%2da', 'b\u00fccher', '%C3%A9', 'xn--', 'x-n--a', '-', '_', '1', '0x10', ''];
const urls = ['https://xn--a/x', 'https://XN--A.example.com:8443/x', 'https://xn--git-server/x', 'https://xn--abc.com/', 'http://xn--zn7c.com/', 'https://xn--test-.b/', 'https://xn--4db.1a/', 'https://xn--bcher-kva.de/', 'https://xn--a.b\u00fccher.de/',
  'https://[::1]:1/', 'file://xn--a/x', 'file://h/x', 'file:///x', 'file://localhost/x', 'file://C:/x', 'file://a:1/x', 'file://1/x', 'https:///xn--a/x', 'https:xn--a', 'foo://u@/x', 'foo://xn--a:80/', 'https://u:p@xn--a:443/C:/..', 'https://x/xn--a?xn--b', '\thttps://xn-\n-a/ ', 'data:xn--a',
  ...await table(() => `${pick(['https://', 'http://', 'ws:', 'https:\\\\', 'foo://', 'file://', 'HTTPS://u@', '//'])}${many(() => pick(LABELS), 1 + int(3)).join('.')}${pick(['', '', ':443', ':8080', ':'])}${pick(['', '/', '/xn--a', '?xn--a', '#x', '\\x'])}`, count * 40)];
const hosts = await Promise.all(urls.map(async (url, index) => {
  const file = path.join(work, `host-${index}.jsonl`);
  await fs.writeFile(file, JSON.stringify({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 't', name: 'WebFetch', input: { url } }] } }));
  return [url, (await readClaudeChat(file, { tools: true })).turns[0].label];
}));

await fs.rm(work, { recursive: true });
process.stdout.write(`${JSON.stringify({ files, long, packed, openCode, replies, transcripts, activity, hosts })}\n`);
