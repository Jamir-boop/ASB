// Makes bridge-transport.json: the results of the baseline modules of ASB Bridge under Bun for fixed and random input (always the same input).
// Use: ASB_BASELINE=<baseline folder> bun make-bridge-transport.mjs [<cases for each function>] > bridge-transport.json
// Another SEED or a larger count gives a longer check: `ASB_BRIDGE_TRANSPORT=<file> cargo test -p asb-bridge --test baseline oracle`.
// Each JavaScript value is a JSON text in the file, so a lone surrogate is an escape there. `null` in place of a text is `undefined`.
import { setSystemTime } from 'bun:test';
import { Database } from 'bun:sqlite';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import path from 'node:path';

const [count = '500'] = process.argv.slice(2);
const baseline = process.env.ASB_BASELINE;
const source = (name) => path.resolve(baseline, 'bridge/src', name);
const load = (name) => import(source(name));
const { z } = await import(path.resolve(baseline, 'bridge/node_modules/zod'));
const claude = await load('claude.ts');
const platform = await load('platform.ts');
const guard = await load('guard.ts');
const delivery = await load('delivery.ts');
const { desktopInputs } = await load('desktop-input.ts');
const engine = await load('engine.ts');
const outbound = await load('outbound.ts');
const { shown, whole } = await load('approval.ts');
const { agentLabel, brief } = await load('tools.ts');
const { listSessionsInput, sendMessageInput, pluginToolDescriptions } = await load('tool-inputs.ts');
const { version } = await load('version.ts');

// A schema that its module does not export: the text of its constant.
const { uuid } = claude;
const hidden = (file, name, scope = {}) => {
  const text = readFileSync(source(file), 'utf8');
  const start = text.indexOf(`const ${name} = `);
  if (start < 0) throw new Error(name);
  return new Function(...Object.keys(scope), `${text.slice(start, text.indexOf(';\n', start) + 1)} return ${name};`)(...Object.values(scope));
};
const registry = hidden('claude.ts', 'registry', { z, uuid });
const runtimeSchema = hidden('engine.ts', 'runtimeSchema', { z, uuid });
const remotePeerSchema = hidden('engine.ts', 'remotePeerSchema', { z, uuid });
const key = z.object({ peerToken: z.string().regex(/^[a-f0-9]{32}$/), procStart: z.string().optional(), procStartFt: z.string().optional() });
const check = z.object({ sessionId: uuid, procStart: z.string() });
const refreshed = z.object({ refreshed: z.literal(true) });

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261224);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const many = (make, factor = 1) => Array.from({ length: Number(count) * factor }, (_, index) => make(index));
const words = (list, max, separator = '') => Array.from({ length: int(max + 1) }, () => pick(list)).join(separator);
const hex = (length) => Array.from({ length }, () => pick([...'0123456789abcdef'])).join('');
const randomUuid = () => `${hex(8)}-${hex(4)}-${pick([...'12345678'])}${hex(3)}-${pick([...'89ab'])}${hex(3)}-${hex(12)}`;
const uuids = Array.from({ length: 6 }, randomUuid);
const anyUuid = () => pick([...uuids, randomUuid(), randomUuid().toUpperCase(), '00000000-0000-0000-0000-000000000000', 'ffffffff-ffff-ffff-ffff-ffffffffffff',
  'FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF', randomUuid().replace(/-./, '-0'), `${randomUuid()}\n`, randomUuid().slice(1), 'x']);
const goodUuid = () => pick(uuids);
const PARTS = ['a', 'B', 'z', '7', ' ', '-', '_', '.', '/', '\\', '%', '%41', '%zz', '\n', '\r', '\t', '"', '<', '>', ',', '[', ']', 'é', 'İ', 'ſ', 'K', 'Σ', 'ß', '修', '😀',
  '\ud83d', '\ude00', '\u200b', '\u202e', '\u2028', '\ufeff', '\u0085', '\u00a0', '\u3000', '\x00', '\x07', '\x1f', '\x7f', '\ufdd0', '\ue000', '\u0378', '…'];
const text = (max = 8) => words(PARTS, max);

const json = (value) => value === undefined ? null : JSON.stringify(value);
const parsed = (schema, value) => json(schema.safeParse(value).data);
const outcome = (run) => { try { return [json(run()), null]; } catch (error) { return [null, error.message]; } };

const STRANGE = [null, 3, 3.5, -1, 0, 1, 1e21, true, false, '', 'x', [], {}, ['x'], { a: 1 }, '\ud83d', '😀', 'x'.repeat(65), '__proto__', 9007199254740991, 9007199254740992];
const strange = () => structuredClone(pick(STRANGE));
// One or two changes at a random place: a missing key, an extra key, another value.
function changed(value) {
  // Through JSON, so that `__proto__` can be an own key.
  let result = JSON.parse(JSON.stringify(value));
  for (let step = int(3); step > 0; step--) {
    let place = result;
    while (typeof place === 'object' && place && Object.keys(place).length && int(3) === 0) {
      const next = place[pick(Object.keys(place))];
      if (typeof next !== 'object' || !next) break;
      place = next;
    }
    if (typeof place !== 'object' || !place) continue;
    const keys = Object.keys(place);
    const name = keys.length ? pick(keys) : 'a';
    const kind = int(5);
    if (kind === 0) { if (Array.isArray(place)) place.pop(); else delete place[name]; }
    else if (kind === 1) {
      if (Array.isArray(place)) place.push(strange());
      else Object.defineProperty(place, pick(['extra', '__proto__', '5', 'constructor', 'é']), { value: strange(), enumerable: true, configurable: true, writable: true });
    } else if (kind === 2) place[name] = anyUuid();
    else place[name] = strange();
  }
  return int(40) === 0 ? strange() : result;
}
// Mostly a good value; a list or a text at its limit is long, so it is seldom.
const mostly = (good, ...others) => int(12) ? good : pick(others);
const maybe = (fields) => Object.fromEntries(Object.entries(fields).filter(() => int(2)));

const frame = () => pick([
  () => ({ msgV: 1, type: 'phone-input', msg_id: goodUuid(), from: 'uds:/a', session_id: goodUuid(), text: text() || 'x' }),
  () => ({ msgV: 1, type: 'user', msg_id: goodUuid(), from: text(), ...maybe({ session_id: goodUuid(), priority: pick(['now', 'next', 'later', 'x']), file_attachments: [1, null, { a: text() }] }),
    message: { role: 'user', content: text() || 'x' } }),
  () => ({ msgV: 1, type: 'control', from: text(), ...maybe({ session_id: goodUuid() }), action: 'peer_message_status', orig_msg_id: goodUuid(),
    status: pick(['held', 'denied', 'expired', 'delivered', 'refused', 'dropped']), ...maybe({ status_detail: text(), reason: text(), drop_reason: text(), dropped_msg_ids: Array.from({ length: int(60) ? int(3) : pick([256, 257]) }, goodUuid) }) }),
  () => ({ type: 'control', msgV: 1, from: text(), ...maybe({ session_id: goodUuid() }), action: 'notify_when_idle', msg_id: goodUuid(), ...maybe({ from_mode: text() }) }),
  () => ({ msgV: 1, type: 'control', from: text(), ...maybe({ session_id: goodUuid() }), action: 'peer_idle_notice', ...maybe({ msg_id: goodUuid() }), orig_msg_id: goodUuid(), state: text(),
    ...maybe({ finished_at: pick([0, 1.5, -1, 1e21, 1766400000123]), detail: text(), from_mode: text() }) }),
])();
const row = () => ({ pid: 1 + int(99999), sessionId: goodUuid(), messagingSocketPath: `/tmp/${text(3)}.sock`, cwd: text(), peerProtocol: 1,
  ...maybe({ name: text(), status: 'idle', procStart: '123', entrypoint: pick(['cli', 'asb-relay']), startedAt: 1766400000123, peerFeatures: ['notify_idle', text()],
    bridgeSessionId: 'session_x', opencodeSessionId: 'ses_x', agyConversationId: goodUuid(), hostSessionId: `local_${goodUuid()}` }) });
const binding = () => ({ registryHome: '/a', runtimeSessionId: goodUuid(), pid: 7, procStart: '5', messagingSocketPath: '/b.sock', msgId: goodUuid(), expiresAtMs: 1766400000123,
  ...maybe({ hostSessionId: `local_${pick([goodUuid(), goodUuid().toUpperCase(), 'x'])}` }) });
const reference = () => mostly(pick(['asb:0123/abcdefgh', `asb:1/${hex(16)}/codex/${hex(32)}/codex:${goodUuid()}`]), 'asb:', 'asb:a b', `asb:${'x'.repeat(380)}`, `asb:${'x'.repeat(381)}`, 'asb:é', 'asb:x\n');
const receipt = () => ({ runtimeSessionId: goodUuid(), pid: 7, procStart: '5', reference: reference(), msgIds: Array.from({ length: int(40) ? 1 + int(2) : pick([0, 257, 258]) }, goodUuid),
  status: mostly('held', 'delivered', 'x'), ...maybe({ status_detail: '😀'.repeat(mostly(1, 32, 64, 65)), reason: text(), drop_reason: 'x'.repeat(mostly(1, 64, 65)) }) });
const remotePeer = () => ({ machineId: hex(16), machineName: '😀'.repeat(mostly(1, 64, 65)), online: true, sessionId: goodUuid(), name: mostly(`a${text()}`, 'x'.repeat(128), 'x'.repeat(129)),
  agent: mostly('claude', 'codex', 'pi'), status: 's'.repeat(mostly(4, 0, 32, 33)), ...maybe({ more: 1 }) });
const listItem = (isRemote) => ({ ...(isRemote ? { machineId: hex(16) } : {}), sessionId: goodUuid(),
  ...(int(2) ? { reference: reference(), ...maybe({ compactReference: mostly('asb:0123/abcdefgh', 'asb:0123/abcdefg1') }) }
    : { referenceUnavailable: mostly('old-peer', 'Old', 'x'.repeat(64), 'x'.repeat(65)) }), ...mostly({}, { reference: 'asb:x' }) });
const listItemSchema = (keys) => z.union([
  z.strictObject({ ...keys, reference: engine.referenceText, compactReference: engine.compactReferenceText.optional() }),
  z.strictObject({ ...keys, referenceUnavailable: z.string().max(64).regex(/^[a-z][a-z-]*$/) })]);
const machineId = z.string().regex(/^[a-f0-9]{16}$/);

const messages = [[check, 'check', () => ({ sessionId: anyUuid(), procStart: '1' })], [refreshed, 'refreshed', () => ({ refreshed: true })],
  [key, 'key', () => ({ peerToken: hex(pick([31, 32])), procStart: '1' })], [listSessionsInput, 'list', () => ({ nameContains: '😀'.repeat(pick([1, 128, 129])) })],
  [sendMessageInput, 'send', () => ({ sessionId: 'x', reference: 'y', text: text(), notify_when_idle: true })], [uuid, 'uuid', anyUuid],
  [claude.frameSchema, 'frame', frame], [outbound.bindingSchema, 'binding', binding], [outbound.exactReceiptSchema, 'receipt', receipt]];

// An object with a key `length` in place of a text or a list, as JSON texts: the checks of a length read it, and some have no number.
const lengths = () => {
  const user = (id) => `"msgV":1,"type":"user","msg_id":"${id}","from":"a"`;
  const control = (id) => `"msgV":1,"type":"control","from":"a","orig_msg_id":"${id}"`;
  const id = uuids[0];
  const bound = (name, value) => JSON.stringify({ registryHome: '/a', runtimeSessionId: id, pid: 7, procStart: '5', messagingSocketPath: '/b', msgId: id, expiresAtMs: 1, [name]: 0 }).replace(`"${name}":0`, `"${name}":${value}`);
  const received = (name, value) => JSON.stringify({ runtimeSessionId: id, pid: 7, procStart: '5', reference: 'asb:x', msgIds: [id], status: 'held', [name]: 0 }).replace(`"${name}":0`, `"${name}":${value}`);
  const objects = ['{"toString":1}', '{"toString":null}', '[{"toString":1}]', '[[1,{"toString":{}}]]'];
  const others = ['null', 'true', 'false', '""', '" 7 "', '"0x10"', '"many"', '"😀"', '"\\ud83d"', '[]', '[5]', '["500"]', '[1,2]', '[null]', '[[]]', '{}', '{"valueOf":1}', '{"length":1}', '-1', '0', '0.5', '1', '1.5', '1e999', '-1e999', ...objects];
  const around = (limit) => [limit - 1, limit, limit + 0.5, limit + 1];
  const few = ['"many"', '0', '1', objects[0]];
  const places = [['list', [...others, ...around(128), 500], (value) => `{"nameContains":${value}}`], ['send', [...others, ...around(1048576)], (value) => `{"text":${value}}`],
    ['send', few, (value) => `{"sessionId":${value},"reference":${value}}`], ['send', few, (value) => `{"text":${value},"notify_when_idle":${value}}`], ['uuid', few, (value) => value],
    ['binding', others, (value) => bound('registryHome', value)], ['receipt', [...others, ...around(257)], (value) => received('msgIds', value)],
    ['receipt', [...few, ...around(384)], (value) => received('reference', value)], ['receipt', [...few, ...around(1000)], (value) => received('reason', value)],
    ['frame', [...few, ...around(1048576)], (value) => `{${user(id)},"message":{"role":"user","content":${value}}}`], ['frame', few, (value) => `{${user(id)},"message":{"role":"user","content":"x"},"text":${value}}`],
    ['frame', few, (value) => `{${user(id)},"message":{"role":"user","content":"x"},"file_attachments":${value}}`],
    ['frame', [...few, ...around(256)], (value) => `{${control(id)},"action":"peer_message_status","status":"held","dropped_msg_ids":${value}}`],
    ['frame', [...few, ...around(65536)], (value) => `{${control(id)},"action":"peer_idle_notice","state":"idle","detail":${value}}`]];
  return places.flatMap(([name, sizes, make]) => sizes.map((size) => {
    const text = make(`{"length":${size}}`);
    const [schema] = messages.find((message) => message[1] === name);
    // `safeParse` throws for a length that is no number.
    try { return [name, text, schema.safeParse(JSON.parse(text)).error?.message ?? null]; } catch (error) { return [name, text, error.message]; }
  }));
};

const turn = () => ({ ...maybe({ turnId: pick(['t1', 't2', 't3', 't4', null]) }), items: Array.from({ length: int(4) }, () => ({ type: pick(['userMessage', 'steeringUserMessage', 'steered', 'agentMessage']),
  id: pick(['a', 'b', 'c', 'd']), ...maybe({ clientId: pick(['1', '2', null]), clientUserMessageId: pick(['3', null]), serverUserMessageId: pick(['a', 'b', '', null]) }) })),
  ...maybe({ itemsPagination: maybe({ hasLoadedOldest: Boolean(int(2)) }) }) });
const history = () => {
  const names = ['x', 'y', 'z', '5'];
  return pick([{ kind: 'legacy' }, { kind: 'other' }, undefined, { kind: 'canonical' }, ...Array.from({ length: 8 }, () => ({ kind: 'canonical', history: {
    entitiesByKey: Object.fromEntries(names.filter(() => int(5)).map(name => [name, turn()])),
    islands: Array.from({ length: 1 + int(2) }, () => ({ entries: Array.from({ length: int(3) }, () => ({ value: pick(names) })), olderBoundary: { status: pick(['exhausted', 'more']) },
      newerBoundary: { status: pick(['exhausted', 'exhausted', 'exhausted', 'more']) } })) } }))]);
};

const envelopes = () => `${pick(['', '', '', ' '])}<cross-session-message${pick([' ', '\n', '\ufeff', '\u0085', '', '\u00a0'])}${words([' from-mode="prompting"', ' from-mode="bypass"', '\nfrom-mode=""', 'from-mode="x"', ' from="a"', '>',
  '\n', '\ufeffhop-chain="' + 'a'.repeat(24) + '"', ` hop-chain="${Array.from({ length: pick([1, 2, 32, 33]) }, () => hex(24)).join(',')}"`, ' hop-chain="x"', 'é'], 5)}${pick(['>', '>', '>', ''])}\nbody from-mode="late">`;

// The code points that a name in the header can have, as ranges.
const nameRanges = [];
for (let point = 0; point <= 0x10ffff; point++) {
  // `x` before it, so that a space also counts.
  if (!delivery.namedPeer(`x${String.fromCodePoint(point)}`)) continue;
  if (nameRanges.at(-1)?.[1] === point - 1) nameRanges.at(-1)[1] = point; else nameRanges.push([point, point]);
}

const headers = () => pick([
  () => delivery.peerHeader(pick([goodUuid(), 'x y', '']), text(3), pick([goodUuid(), undefined])),
  () => `Peer message ${pick([goodUuid(), 'a\u0085b', 'a\ufeffb', ''])} from ${pick(['', 'n, ', 'a\u2028b, ', 'a\rb, '])}sessionId ${pick([goodUuid(), 'x\u0085'])}`,
  () => `[ASB Bridge peer message ${pick([goodUuid(), 'a b'])} from ${text(3)}`,
])() + pick(['', '\n', '\r\n', '\r', ' ', '\nbody']);

const budgets = () => {
  const budget = new guard.BurstBudget();
  let now = 1766400000000;
  const names = Array.from({ length: pick([2, 3, 300]) }, (_, index) => `s${index}`);
  try {
    return Array.from({ length: 120 }, () => {
      now += pick([0, 0, 0, 1, 500, 2000, 60000, -3000]);
      setSystemTime(now);
      const [call, name] = [pick(['reserve', 'reserve', 'reserve', 'credit', 'debit']), names.length > 9 ? pick(names) : pick(names)];
      return [now, call, name, json(budget[call](name))];
    });
  } finally { setSystemTime(); }
};
const admissions = () => {
  const db = new Database(':memory:');
  const peers = new guard.PeerGuard(db);
  let now = 1766400000000;
  const token = 'a'.repeat(24);
  try {
    const steps = Array.from({ length: 80 }, () => {
      now += pick([0, 0, 1, 700, 2000, 30000, -2500]);
      setSystemTime(now);
      const [sender, body] = [pick(['p', 'q', '\ud83d']), pick(['one', 'two', text(3), String(random())])];
      const chain = [...Array(pick([0, 0, 0, 9, 10, 28, 29])).fill(pick([token, 'b'.repeat(24)])), hex(24)].slice(int(2));
      const own = pick([token, null, '']);
      return [now, json(sender), json(body), chain, own, json(peers.admit(sender, body, chain, own))];
    });
    return [steps, db.query('SELECT sender,tokens,typeof(tokens) AS kind,updated_at,body,body_at,typeof(body_at) AS at FROM peer_guard ORDER BY rowid').all().map(json)];
  } finally { setSystemTime(); db.close(); }
};

const statusRow = () => ({ id: goodUuid(), ...maybe({ text: text(), peer_id: null, 5: null, drop_reason: null, at: 0 }) });
const users = () => {
  const [target, address, name, own, id, body, mode, token, previous] = [goodUuid(), `uds:/tmp/${hex(4)}`, text(4).toWellFormed(), goodUuid(), goodUuid(),
    text() + pick(['', '</cross-session-message>', '</cross-session-message</cross-session-messag']) + text(2), pick(['prompting', 'bypass', 'x', '']), pick([null, '', hex(24)]), Array.from({ length: pick([0, 1, 31, 32, 33]) }, () => hex(4))];
  return [target, address, name, own, id, json(body), mode, token, previous, json(claude.userFrame({ sessionId: target }, address, name, own, id, body, mode, token, previous))];
};
const nameInput = () => pick([text(), text(20), words(['Fix', 'the', 'Board', 'rows', '--', '!!', 'bridge-investigation', 'İİ', 'Kelvin'], 6, ' '), '/', '/a/', `/home/${text(4)}`, `/tmp/${hex(30)}`, `/x/${'a'.repeat(13)}-${hex(12)}-${hex(6)}`]).toWellFormed();

// `PeerGuard` with a row that ASB does not write: a table with other rules, one odd cell, and then two messages.
const start = 1766400000000;
// A number, or the type and the bytes of another cell.
const cellColumn = (name) => `CASE WHEN typeof(${name})='real' OR typeof(${name})='integer' AND ${name} BETWEEN -1e15 AND 1e15 THEN ${name} ELSE typeof(${name})||hex(${name}) END AS ${name}`;
const guardRowsQuery = `SELECT ${['sender', 'tokens', 'updated_at', 'body', 'body_at'].map(cellColumn).join(',')} FROM peer_guard ORDER BY rowid`;
const guardRows = (db) => db.query(guardRowsQuery).all().map(json);
const twoMessages = (db) => {
  try {
    const peers = new guard.PeerGuard(db);
    return [0, 1].map((ms) => { setSystemTime(start + ms); return outcome(() => peers.admit('p', 'one', [], null) ?? null); });
  } finally { setSystemTime(); }
};
const oddCells = () => {
  const body = new Bun.CryptoHasher('sha256').update('one').digest('hex');
  const columns = { tokens: '7.5', updated_at: String(start - 1000), body: "'x'", body_at: String(start - 1000) };
  const cells = ['NULL', '0', '0.5', '5', '-3', '12.25', String(start - 500), `${start - 500}.5`, String(start + 9000), '9007199254740993', '9223372036854775807', '-9223372036854775808', '9e999', '-9e999',
    ...['', '5', '0', ' 7 ', '0x10', '1e1', '0.', '-', 'abc', 'Infinity', '12', String(start)].map((text) => `'${text}'`), "x''", "x'05'", "x'35'", "x'0102'", "CAST(x'3500' AS TEXT)", "CAST(x'35ff' AS TEXT)"];
  const bodies = [`'${body}'`, `'${body.toUpperCase()}'`, `CAST('${body}' AS BLOB)`, `CAST(x'${Buffer.from(body).toString('hex')}00' AS TEXT)`];
  const tables = ['sender TEXT PRIMARY KEY, tokens REAL NOT NULL, updated_at INTEGER NOT NULL, body TEXT NOT NULL, body_at INTEGER NOT NULL',
    'sender TEXT PRIMARY KEY, tokens NOT NULL, updated_at NOT NULL, body NOT NULL, body_at NOT NULL', 'sender TEXT PRIMARY KEY, tokens, updated_at, body, body_at'];
  const changes = Object.keys(columns).flatMap((name) => [...cells, ...(name === 'body' ? bodies : [])].map((cell) => ({ [name]: cell })));
  // The time of a message with the same text.
  changes.push(...cells.map((cell) => ({ body: bodies[0], body_at: cell })));
  return tables.flatMap((table) => changes.map((change) => {
    const db = new Database(':memory:');
    const row = `INSERT OR IGNORE INTO peer_guard VALUES ('p',${Object.values({ ...columns, ...change }).join(',')})`;
    db.run(`CREATE TABLE peer_guard (${table})`);
    db.run(row);
    try { return [table, row, ...twoMessages(db), guardRows(db)]; } finally { db.close(); }
  }));
};
// The same with a database file that has one other bit in the row: its header and first cells, and the last cell.
const damagedRows = (root) => {
  const file = path.join(root, 'guard.sqlite');
  const write = new Database(file);
  setSystemTime(start - 1000);
  new guard.PeerGuard(write).admit('p', 'one', [], null);
  setSystemTime();
  write.close();
  const good = readFileSync(file);
  const page = good.readUInt16BE(16) * (new Database(file).query("SELECT rootpage FROM sqlite_schema WHERE name='peer_guard'").get().rootpage - 1);
  const [row, end] = [page + good.readUInt16BE(page + 8), page + good.readUInt16BE(16)];
  const bytes = Array.from({ length: end - row }, (_, index) => index).filter((index) => index < 24 || index >= end - row - 6);
  const runs = bytes.flatMap((index) => Array.from({ length: 8 }, (_, bit) => {
    const bad = Buffer.from(good);
    bad[row + index] ^= 1 << bit;
    writeFileSync(file, bad);
    const db = new Database(file);
    try { return [row + index, bit, twoMessages(db), outcome(() => guardRows(db))]; } finally { db.close(); }
  }));
  return { file: good.toString('hex').replace(/(?:00)+$/, ''), size: good.length, runs };
};
// The length of the folder and of the file name of a socket, and the error of the server.
const listens = async (root) => {
  const rows = [];
  for (const [folder, name] of [[60, 46], [60, 47], [60, 48], [60, 49], [60, 89], [30, 91], [60, 91], [30, 92], [60, 92], [60, 200], [102, 5], [103, 5], [104, 5], [250, 5], [250, 91], [900, 11]]) {
    for (const kind of ['folder', 'no folder', 'file']) {
      const parts = path.join(root, 'd'.repeat(200), 'd'.repeat(200), 'd'.repeat(200), 'd'.repeat(200));
      const base = folder > 400 ? parts : root;
      const directory = path.join(base, 'e'.repeat(folder - base.length - 1));
      const file = path.join(directory, 'n'.repeat(name));
      if (kind !== 'no folder') mkdirSync(directory, { recursive: true });
      if (kind === 'file') writeFileSync(file, 'x');
      const server = net.createServer((socket) => socket.end());
      let error = null;
      try {
        await platform.listenPrivate(server, file);
        await new Promise((resolve, reject) => net.createConnection(file).on('connect', resolve).on('error', reject));
        await new Promise((resolve) => server.close(resolve));
        if (existsSync(file)) throw new Error('The file is still there');
      } catch (fault) { error = fault.message.replace(file, '<path>'); }
      rows.push([folder, name, kind, error]);
      rmSync(path.join(root, directory.slice(root.length + 1).split('/')[0]), { recursive: true, force: true });
    }
  }
  return rows;
};
const root = mkdtempSync('/tmp/asb-');
const [oddRows, damaged, longListens] = [oddCells(), damagedRows(root), await listens(root)];
rmSync(root, { recursive: true });

process.stdout.write(JSON.stringify({
  frames: many(() => { const value = changed(frame()); return [json(value), parsed(claude.frameSchema, value)]; }, 2),
  rows: many(() => { const value = changed(row()); return [json(value), parsed(registry, value)]; }),
  bindings: many(() => { const value = changed(binding()); return [json(value), parsed(outbound.bindingSchema, value)]; }),
  receipts: many(() => { const value = changed(receipt()); return [json(value), parsed(outbound.exactReceiptSchema, value)]; }),
  runtimes: many(() => { const value = changed({ pid: 7, port: pick([1, 65535, 4659]), schema: 1, sourceToken: hex(64) }); return [json(value), parsed(runtimeSchema, value)]; }),
  remotePeers: many(() => { const value = changed(remotePeer()); return [json(value), parsed(remotePeerSchema, value)]; }),
  listItems: many(() => { const isRemote = Boolean(int(2)); const value = changed(listItem(isRemote));
    return [isRemote, json(value), parsed(listItemSchema(isRemote ? { machineId, sessionId: uuid } : { sessionId: uuid }), value)]; }),
  messages: many(() => { const [schema, name, make] = pick(messages); const value = changed(changed(make())); return [name, json(value), schema.safeParse(value).error?.message ?? null]; }, 2),
  names: many(() => { const [prefix, title, cwd] = [pick(['codex', 'pi']), pick([undefined, nameInput(), nameInput()]), nameInput()]; return [prefix, title ?? null, cwd, claude.bridgeNameBase(prefix, title, cwd)]; }),
  addresses: many(() => { const value = text().toWellFormed(); return [value, claude.peerAddress(value)]; }),
  paths: many(() => { const value = pick(['uds:', 'uds:', 'uds:', 'uds', 'UDS:']) + words(['/a', '%41', '%E4%BF%AE', '%e4%bf%ae', '%', '%zz', '%80', '%C0%80', '%ED%A0%80', '%F0%9F%98%80', '😀', '+', '%00'], 5); return [value, ...outcome(() => claude.socketPath(value))]; }),
  users: many(users),
  envelopes: many(() => { const value = envelopes(); return [json(value), claude.senderMode(value) ?? null, claude.hopChain(value)]; }),
  keyNames: many(() => { const value = pick([text(), `\\\\.\\pipe\\${text()}`, `\\\\.\\PIPE\\LOCAL\\cc-msg-${hex(32).toUpperCase()}`]).toWellFormed(); return [value, platform.keyName(7, value)]; }),
  pipes: many(() => { const value = pick(['\\\\.\\pipe\\', '\\\\.\\PIPE\\', '//./pipe/']) + pick(['LOCAL\\', 'local\\', '', 'ſ']) + pick(['cc-msg-', 'CC-MSG-', 'cc-mſg-', 'asb-out-']) + pick([hex(32), hex(32).toUpperCase(), hex(31)]) + pick(['', '', '\n']);
    return [value, ...outcome(() => platform.outboxPath(value, 'win32')), outcome(() => platform.checkPeerSocket(value, 'win32'))[1]]; }),
  headers: many(() => { const [id, name, input] = [goodUuid(), pick([undefined, text(4), 'a'.repeat(64), '😀'.repeat(65)]), pick([undefined, '', goodUuid()])]; return [id, json(name), input ?? null, delivery.peerHeader(id, name, input)]; }),
  headerInputs: many(() => { const value = headers(); return [json(value), delivery.headerInputId(value) ?? null]; }),
  nameRanges,
  inputs: many(() => { const [turns, turnHistory] = [pick([undefined, ...Array.from({ length: 9 }, () => Array.from({ length: int(4) }, turn))]), history()].map(value => value && int(4) === 0 ? changed(value) : value);
    const { latest, consumed } = desktopInputs({ turns, turnHistory }); return [json(turns), json(turnHistory), json(latest), json(consumed)]; }, 2),
  briefs: many(() => { const value = { threadId: goodUuid(), messages: Array.from({ length: int(8) }, statusRow), mode: null }; return [json(value), json(brief(value))]; }, 0.2),
  shown: many(() => { const [value, max] = [text(12), int(10) + 1]; return [json(value), max, json(shown(value, max)), whole(value, max)]; }),
  budgets: many(budgets, 0.02),
  admissions: many(admissions, 0.02),
  lowerCase: many(() => { const value = text(12); return [json(value), json(value.toLowerCase())]; }),
  labels: ['codex-asb-bridge', 'opencode-asb-bridge', 'agy-asb-bridge', 'pi-asb-bridge', 'mcode-asb-bridge', 'asb-relay', 'cli', undefined].map(name => [name ?? null, agentLabel(name)]),
  descriptions: ['OpenCode', 'Pi'].map(app => [app, Object.entries(pluginToolDescriptions(app))]),
  lengths: lengths(), version, guardRowsQuery, oddRows, damaged, listens: longListens,
}));
