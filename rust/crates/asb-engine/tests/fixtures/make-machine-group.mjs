// Makes machine-group.json (the session list for the members, its check, the merge, and the activity reply) and machine-group-steps.json (whole
// lives of a machine group) with the baseline, for fixed and random input (always the same).
// Use: node make-machine-group.mjs <baseline folder> <output folder> [<cases for each function>] [<lives>]
// The baseline folder is the one of 1.26.0 with `src/machine-group.mjs` and `src/machine-update.mjs` of commit c4eab9d5 (the package request has that form).
// A larger count or another SEED gives a longer check: `ASB_MACHINE_GROUP_DIR=<output folder> cargo test -p asb-engine --test baseline part_group`.
// Values that go through a member are the JSON text of the value, so half an emoji and the order of the keys stay.
import { createHash } from 'node:crypto';
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [baseline, output, count = '250', lives = '140'] = process.argv.slice(2);
const load = (name) => import(pathToFileURL(path.resolve(baseline, 'src', name)));
const { exportBody, exportLocalSessions, MAX_REPLY_BYTES, MEMBER_MESSAGE_KEYS, mergePeerRows, rowKeyLookup, validActivity, validExport } = await load('machine-peers.mjs');
const { buildJoinLink, createMachineGroup, parseJoinLink } = await load('machine-group.mjs');
const board = await load('switchboard.mjs');
const { ACTION_AT, buildSwitchboardDashboard, CLAUDE_QUESTION, MEMBER_BOARD_CHAT, MEMBER_FILES, MEMBER_PHONE_CHAT, MEMBER_PHONE_MESSAGE, NEXT_STEP, OFFLINE_MEMBER, QUESTION_AT, REAL_QUESTION } = board;
const MESSAGE_KEYS = Object.getOwnPropertySymbols(buildSwitchboardDashboard([], [], 1)).find((symbol) => symbol.description === 'ASB session message keys');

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
const some = (chance) => random() < chance;
const many = (make, total = Number(count)) => Array.from({ length: total }, (_, index) => make(index));
const list = (max, make) => Array.from({ length: int(max + 1) }, make);
const subset = (items, chance) => items.filter(() => some(chance));
const json = JSON.stringify;
const sha256 = (value) => createHash('sha256').update(value).digest('hex');

const NOW = 1_792_404_000_000;
const id = (letter) => letter.repeat(16);
const pin = (letter) => letter.repeat(64);
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const request32 = (letter) => letter.repeat(32);

// Rows of each app, with the values that the board gives.
const externalIds = { 'claude-desktop-code': () => some(0.8) ? `local_${uuid(int(4))}` : pick([uuid(int(4)), `session_Tok${int(3)}`, 'not-an-id']), codex: () => uuid(int(4)), opencode: () => `ses_${int(3)}asbTestOpenCode0`,
  antigravity: () => uuid(int(4)), pi: () => uuid(int(4)), mcode: () => `mvs_${request32(pick(['a', 'b']))}`, other: () => 'x' };
const texts = ['', 'Task', 'Task 😀', 'ü "x" \\ \n', '0', 'x'.repeat(40)];
const near = () => pick([0, NOW, NOW - 1000, NOW - 5000, NOW - 60_000, NOW - 3_600_000, NOW + 4000, NOW - 1000.5]);
const maybe = (make, chance = 0.5) => (some(chance) ? make() : undefined);
const clean = (value) => Object.fromEntries(Object.entries(value).filter(([, item]) => item !== undefined));
const questions = () => Array.from({ length: 1 + int(2) }, (_, index) => clean({ question: `Which ${index}? ${pick(texts)}`, header: maybe(() => pick(['Kind', ''])), options: Array.from({ length: 1 + int(3) }, (_, n) =>
  clean({ label: `${pick(['Yes', 'No', 'half \ud83d'])} ${n}`, description: maybe(() => pick(texts)) })), multiSelect: maybe(() => some(0.5)), allowOther: maybe(() => some(0.5)) }));
const approval = () => clean({ kind: pick(['tool', 'plan']), title: 'Run a command', display: list(2, () => ({ label: pick(['Command', 'Plan']), text: `ls ${pick(texts)}`, mono: some(0.5) })), note: some(0.5),
  allowLabel: maybe(() => 'Allow all', 0.2), allowAlwaysLabel: maybe(() => 'Always allow', 0.2) });
const questionRecord = () => ({ kind: 'question', requestId: request32(pick(['1', '2'])), questions: questions() });
const approvalRecord = () => ({ kind: 'approval', requestId: request32(pick(['3', '4'])), approval: approval() });
const nextStep = () => clean({ kind: 'next-step', requestId: request32(pick(['5', '6'])), questions: questions(), live: some(0.5), appActions: list(3, () => pick(['Open', 'PR 😀'])), unavailable: maybe(() => 'Not now', 0.3) });
const row = () => {
  const provider = pick(['claude-desktop-code', 'claude-desktop-code', 'claude-desktop-code', 'codex', 'opencode', 'antigravity', 'pi', 'mcode', 'other']);
  const externalId = externalIds[provider]();
  const kind = some(0.12) ? { remoteCache: true } : some(0.06) ? { remote: true } : some(0.08) ? { archived: true } : {};
  return clean({
    title: pick(texts), id: `${provider}:${externalId}${some(0.05) ? '😀' : ''}`, externalId, provider, providerLabel: maybe(() => pick(['Claude', 'Codex'])), surface: maybe(() => pick(['app', 'cli']), 0.8), inTerminal: maybe(() => true, 0.1),
    cwd: maybe(() => '/work/a'), projectName: maybe(() => 'a'), archived: some(0.5) ? false : undefined, updatedAtMs: maybe(near, 0.9), subagentCount: maybe(() => int(3), 0.2), state: pick(['working', 'waiting', 'idle', 'idle', 'unknown']),
    reason: maybe(() => pick(texts)), workingSinceMs: maybe(near), nativeUnread: maybe(() => pick([null, true, false])), readStatus: maybe(() => 'read', 0.2), questionPending: maybe(() => some(0.5)), actionRequired: maybe(() => some(0.5)), lastOutcome: maybe(() => 'done', 0.3),
    processEnded: maybe(() => some(0.5), 0.2), failedAtMs: maybe(near, 0.2), completionAtMs: maybe(near, 0.3), limitResetsAtMs: maybe(near, 0.1), backgroundCommands: maybe(() => 1 + int(3), 0.1), backgroundAgents: maybe(() => 1 + int(3), 0.1), sourceId: maybe(() => pick([provider, 'other source', '']), 0.8),
    sourceLabel: maybe(() => 'Main', 0.3), sourceColor: maybe(() => pick([null, '#ff0000']), 0.3), sourceShowMarker: maybe(() => some(0.5), 0.3), sourceCount: maybe(() => 2, 0.2), referenceScope: maybe(() => request32(pick(['e', 'f'])), 0.6), referenceUnavailable: maybe(() => pick(['ambiguous-source', 'invalid-app-id', 'x']), 0.2),
    model: maybe(() => pick(['claude-opus-5', '', ' x ', 'x'.repeat(200), 'a\nb']), 0.3), effort: maybe(() => pick(['high', '', 'x'.repeat(50), 'HIGH!']), 0.3), machineId: maybe(() => id('a'), 0.3), pending: maybe(() => some(0.5), 0.3), canOpen: maybe(() => true, 0.3), muted: maybe(() => true, 0.1),
    canMessage: maybe(() => some(0.6), 0.6), messageReason: maybe(() => pick(['unsupported', 'not-live', 'relay', 'other']), 0.3), chat: maybe(() => some(0.8), 0.6), ...kind,
    '@question': maybe(near, 0.5), '@action': maybe(near, 0.5), '@requests': maybe(() => pick([[questionRecord()], [approvalRecord()], [approvalRecord(), questionRecord()], []]), 0.3), '@nextStep': maybe(nextStep, 0.25), '@real': maybe(() => true, 0.1),
  });
};
const keyNames = ['bridge:session_Tok0', 'bridge:cse_Tok0', 'bridge:session_Tok1', uuid(1), uuid(2), 'ses_x', 'b', 'a', 'Z', 'é', '😀', 'ｱ'];
const messageKeys = (ids) => {
  const keysByRow = ids.filter(() => some(0.7)).map((rowId) => [rowId, [...new Set(list(4, () => pick(keyNames)))]]).filter(([, keys]) => keys.length);
  const to = () => pick([...ids, 'missing']);
  return { keysByRow, ambiguous: subset(keyNames, 0.05), unresolved: list(5, () => ({ from: pick([...keyNames, 'elsewhere']), to: to(), atMs: pick([near(), NOW - 1000, NOW - 2000, NOW + 6000, NOW - 86_400_000 * 2, NOW - 86_400_000]) })) };
};
const boardOf = (max = 4) => {
  const threads = list(max, row).filter((item, index, all) => some(0.1) || all.findIndex((other) => other.id === item.id) === index);
  const ids = [...new Set(threads.map((item) => item.id))];
  const messages = ids.length ? list(4, () => ({ from: pick(ids), to: pick(ids), atMs: near() })) : [];
  return { threads, messages, ...messageKeys(ids) };
};
// The dashboard object of the board that the JSON describes.
const dashboardOf = ({ threads, messages, keysByRow, ambiguous, unresolved }, refreshIntervalMs = 5000) => {
  const rows = threads.map(({ '@question': question = 0, '@action': action = 0, '@requests': requests, '@nextStep': card, '@real': real, ...fields }) =>
    Object.defineProperties(structuredClone(fields), { [QUESTION_AT]: { value: question }, [ACTION_AT]: { value: action }, ...(requests ? { [CLAUDE_QUESTION]: { value: requests } } : {}), ...(card ? { [NEXT_STEP]: { value: card } } : {}), ...(real ? { [REAL_QUESTION]: { value: true } } : {}) }));
  const dashboard = { generatedAtMs: NOW, providers: [], threads: rows, refreshIntervalMs, messages: structuredClone(messages) };
  return Object.defineProperty(dashboard, MESSAGE_KEYS, { value: { keysByRow: new Map(keysByRow), ambiguous, unresolved } });
};

const flagsOf = () => clean({ phoneAnswers: maybe(() => ({ approve: some(0.5), recent: some(0.5) })), phoneMessages: maybe(() => ({ api: 1, device: true, chat: some(0.5), message: some(0.5) }), 0.7), boardChat: maybe(() => true, 0.7), phoneTools: maybe(() => true), phoneFiles: maybe(() => true), chatOlder: maybe(() => true) });
const own = () => ({ machineId: id('b'), name: pick(['homeLP', 'PC-2']) });
const exported = many(() => {
  const [value, self, now, flags] = [boardOf(), own(), pick([NOW, 0, NOW + 0.5]), flagsOf()];
  const { body, etag } = exportBody({ ...exportLocalSessions(dashboardOf(value), self, now), ...flags });
  return [value, self, now, json(flags), body, etag];
});

// Long lists by a rule, so the file stays small: [rows, title length, the row that works, incoming messages for each row].
const bigBoard = (rows, size, working, incoming) => {
  const threads = Array.from({ length: rows }, (_, index) => ({ id: `codex:${index}`, externalId: uuid(index), provider: 'codex', title: `${'t'.repeat(index % 7 === 0 ? size * 3 : size)}ü`, updatedAtMs: NOW - ((index * 7919) % rows) * 1000, state: index === working ? 'working' : 'idle' }));
  return { threads, messages: [], ambiguous: [], keysByRow: threads.filter((_, index) => index % 3 === 0).map((item) => [item.id, [`key-${item.id}`]]),
    unresolved: threads.flatMap((item, index) => Array.from({ length: index < incoming ? 1 : 0 }, () => ({ from: 'elsewhere', to: item.id, atMs: NOW - index }))) };
};
const big = [[4999, 1, 0, 10], [5000, 1, 1, 600], [5001, 1, 5000, 600], [5300, 1, 2, 0], [4400, 700, 3, 700], [2000, 1700, 1999, 501], [2400, 1100, 0, 0], [2300, 1100, 0, 0], [60, 60_000, 4, 3], [1, 4_000_000, 0, 1]].map(([rows, size, working, incoming]) => {
  const { body, etag } = exportBody({ ...exportLocalSessions(dashboardOf(bigBoard(rows, size, working, incoming)), own(), NOW), boardChat: true });
  return [rows, size, working, incoming, JSON.parse(body).name, JSON.parse(body).rows.length, Buffer.byteLength(body), sha256(body), etag];
});

// The text that a member sends, and the result of its check. `JSON.stringify` has no text for the number that `1e400` gives.
const checked = (value, check) => {
  const text = json(value, (_, item) => (item === Infinity ? '@1e400' : item))?.replaceAll('"@1e400"', '1e400');
  return [text, json(check(JSON.parse(text)))];
};
const odd = () => pick([null, true, false, 0, -1, 1.5, 2 ** 53, 1e400, '', 'x', '5', ...(some(0.3) ? ['x'.repeat(4096), 'x'.repeat(4097), '😀'.repeat(2048), '😀'.repeat(2049)] : []), '\ud83d', [], {}, ['app'], { toString: 1 }, request32('f'), request32('F')]);
const damaged = (value) => {
  let place = value;
  while (some(0.8)) {
    const inner = Object.values(place).filter((item) => item !== null && typeof item === 'object' && Object.keys(item).length);
    if (!inner.length) break;
    place = pick(inner);
  }
  const key = pick(Object.keys(place)) ?? 'x';
  if (some(0.7)) place[key] = odd(); else if (Array.isArray(place)) place.push(structuredClone(place[key] ?? null)); else if (some(0.7)) delete place[key]; else place[pick(['extra', '1', 'toString', '__proto__x'])] = odd();
  return value;
};
// What a member sends: the fields of the session reply that the export itself does not have.
const sentRow = (item) => clean({ ...item, phoneRequest: maybe(() => pick([questionRecord, approvalRecord, approvalRecord, nextStep])(), 0.4), phoneQuestion: maybe(() => pick([questionRecord, questionRecord, approvalRecord])(), 0.4), canMessage: maybe(() => pick([true, true, false, 'x']), 0.7), messageReason: maybe(() => pick(['unsupported', 'not-live', 'relay', 'other', 1]), 0.3), chat: maybe(() => pick([true, true, false, 1]), 0.7) });
const sent = (letter, make = () => boardOf(3)) => {
  const value = JSON.parse(exportBody({ ...exportLocalSessions(dashboardOf(make()), { machineId: id(letter), name: 'x' }, NOW), ...flagsOf() }).body);
  value.rows = value.rows.map(sentRow);
  return value;
};
const integerIds = () => { const value = sent('b'); value.rows = ['10', '2', 'x', '1', '01'].map((rowId) => ({ id: rowId, title: 'n' })); value.keys = Object.fromEntries(['x', '10', '01', '2', '1', 'gone'].map((rowId) => [rowId, [rowId]])); return value; };
const valid = [...many(() => { let value = sent('b'); for (let round = int(3); round > 0; round -= 1) value = damaged(value); return value; }), integerIds(), null, 1, 'x', [], {},
  { ...sent('b'), rows: Array.from({ length: 5000 }, () => null) }, { ...sent('b'), rows: Array.from({ length: 5001 }, () => null) }, { ...integerIds(), incoming: Array.from({ length: 502 }, (_, index) => ({ to: '1', from: 'k', atMs: index })) },
  { ...integerIds(), keys: { 1: Array.from({ length: 70 }, (_, index) => `k${index}`), 2: ['x'.repeat(300), 'x'.repeat(301), '', 5, '\ud83d'] } }, { ...sent('b'), rows: [511, 512, 513].map((size) => ({ id: 'i'.repeat(size) })) }]
  .map((value) => checked(value, (reply) => validExport(reply, { machineId: id('b') })));

const hiddenOf = (item) => [item[QUESTION_AT], item[ACTION_AT], item[OFFLINE_MEMBER] === true, item[MEMBER_FILES] === true, item[MEMBER_BOARD_CHAT] === true, item[MEMBER_PHONE_CHAT] === true, item[MEMBER_PHONE_MESSAGE] === true, item.remote && item.machineName ? json(item[CLAUDE_QUESTION]) : '[]'];
const mergedOf = (dashboard) => [json(dashboard), json(dashboard.threads.map(hiddenOf)), json([...dashboard[MEMBER_MESSAGE_KEYS]].filter(([, keys]) => keys.length)), json([...rowKeyLookup(dashboard)])];
const merge = many(() => {
  const value = boardOf();
  const peers = subset(['b', 'c', 'a'], 0.6).map((letter) => ({ machineId: id(letter), name: letter === 'b' ? 'homeLP' : 'workLP', online: some(0.75), lastOkAtMs: pick([NOW, NOW - 1000, NOW - 1000, NOW - 599_999, NOW - 600_000, 0, NOW + 5000]), sessions: some(0.95) ? json(sent(letter)) : null }));
  const states = peers.map(({ sessions, machineId, name, ...rest }) => ({ ...rest, member: { machineId, name }, sessions: sessions && validExport(JSON.parse(sessions), { machineId }) }));
  const dashboard = dashboardOf(value);
  mergePeerRows(dashboard, states, { machineId: id('a') }, NOW);
  const once = mergedOf(dashboard);
  const twice = some(0.1) ? mergedOf(mergePeerRows(dashboard, states, { machineId: id('a') }, NOW)) : null;
  return [value, peers, once, twice];
});

// The long texts are rare, so the file stays small.
const text2001 = () => some(0.1) ? pick(['x'.repeat(2001), 'x'.repeat(2002), '😀'.repeat(2001), '😀'.repeat(2002)]) : pick(['Hello', '\ud83d', null]);
const activityMessage = () => clean({ id: pick(['m1', 'x'.repeat(128), 'x'.repeat(129), '']), from: pick(['a', 'x'.repeat(300), 'x'.repeat(301), 5]), to: pick(['b', '\ud83d']), atMs: pick([NOW, 1.5, '1', null]), status: pick(['accepted', 'written', 'held', 'not-sent', 'unknown', 'odd']), reason: pick(['', 'Refused', 'Not sent', 'Other', undefined]),
  direction: pick(['in', 'out', 'both', 'up']), hash: maybe(() => pick([request32('a').slice(16), request32('A').slice(16), 'x', 1])), label: maybe(() => pick(['Name', 'x'.repeat(120), 'x'.repeat(121), 1])), text: maybe(text2001), secret: maybe(() => 'drop') });
const goodMessage = () => ({ ...activityMessage(), id: 'm1', from: 'a', to: 'b', atMs: NOW, status: 'held', reason: '', direction: 'in' });
const count_ = () => pick([0, 1, 5.5, -1, '1', null, 1e400, 1e15]);
const tokens = () => clean({ uncached: some(0.8) ? 5 : count_(), cacheRead: some(0.8) ? 6 : count_(), cacheWrite: some(0.8) ? 7 : count_(), output: some(0.8) ? 8.5 : count_(), extra: maybe(() => 1, 0.2) });
const usage = () => clean({ app: pick(['claude', 'claude', ...(some(0.2) ? ['x'.repeat(200), 'x'.repeat(201)] : []), 1]), model: pick(['m', 'm', '', ...(some(0.2) ? ['x'.repeat(200), 'x'.repeat(201)] : []), null]), hourMs: pick([NOW, NOW, 0, -5, 'x']), tokens: some(0.9) ? tokens() : pick([null, 1, [], undefined]) });
const activity = [...many(() => { const value = clean({ messages: list(4, () => pick([activityMessage, goodMessage, goodMessage])()), usage: list(4, usage), scan: maybe(() => pick([{ complete: some(0.5), files: count_(), scannedFiles: count_() }, { complete: true, files: 3, scannedFiles: 2, x: 1 }, null, 1, {}])),
  sessions: maybe(() => pick([null, 'x', {}, list(3, () => clean({ id: pick(['s1', 's1', '', 1]), app: pick(['claude', 1]), title: pick(['T', undefined, '\ud83d']), models: pick([[{ model: 'm', tokens: tokens() }], [], [null], 1]) }))])) }); return some(0.1) ? damaged(value) : value; }), null, 1, [], {}].map((value) => checked(value, validActivity));
// Only the last 20,000 messages and the first 50,000 records count.
const longActivity = [19_999, 20_000, 20_001].map((messages) => { const value = validActivity({ messages: Array.from({ length: messages }, (_, index) => ({ ...goodMessage(), id: `m${index}`, atMs: index })), usage: Array.from({ length: messages + 30_000 }, (_, index) => ({ app: 'claude', model: 'm', hourMs: index, tokens: { uncached: 1, cacheRead: 1, cacheWrite: 1, output: 1 } })) });
  return [messages, value.messages.length, value.messages[0].id, value.usage.length, value.usage.at(-1).hourMs]; });

const table = (rows) => `[\n${rows.map((item) => json(item)).join(',\n')}\n]`;
const write = (name, tables) => writeFileSync(path.join(output, name), `{${Object.entries(tables).map(([key, rows]) => `"${key}":${table(rows)}`).join(',\n')}}\n`);
write('machine-group.json', { exported, big, valid, merge, activity, longActivity });

// Whole lives: random steps on one machine with a made-up gateway, server, updater, network, clock, and timers. A step first changes the made-up world, and
// then calls the group. The port replays the steps. `request`, the files, and the replies are compared as text; the invite code and the ID of a
// new group are random in both programs, so a word stands for them.
const names = { a: 'desk', b: 'homeLP', c: 'workLP', d: 'tower', e: 'studio' };
const lan = (address) => ({ kind: 'lan', address });
const hosts = { a: '192.168.1.10', b: '10.0.0.2', c: '10.0.0.3', d: '10.0.0.4', e: '10.0.0.5' };
const memberOf = (letter, extra = {}) => ({ machineId: id(letter), name: names[letter], certFingerprint: pin(letter), addresses: [lan(hosts[letter])], port: 4630, addedBy: id('a'), addedAtMs: 10, ...extra });
const tombstoneOf = (letter, by = 'b') => ({ machineId: id(letter), certFingerprint: pin(letter), removedBy: id(by), removedAtMs: NOW - 5 });
const phoneIds = ['0123456789ab', 'ba9876543210', 'ffffffffffff'];
const phoneOf = (deviceId, by = pick(['a', 'b'])) => ({ deviceId, name: pick(['Phone', 'Redmi 😀', 'half \ud83d']), tokenHash: pin('f'), addedBy: id(by), addedAtMs: 10 });
const versionsOf = () => pick([{ asbVersion: '1.26.0', asbBuild: 'a'.repeat(40), asbBuildAtMs: 1000 }, { asbVersion: '1.26.0', asbBuild: 'b'.repeat(40), asbBuildAtMs: 2000 }, { asbVersion: '1.27.0', asbBuild: 'c'.repeat(40), asbBuildAtMs: 3000 },
  { asbVersion: '1.27.0', asbBuild: 'c'.repeat(40), asbBuildAtMs: 3000 }, { asbVersion: '2.0.0-rc.1', asbBuild: 'd'.repeat(40), asbBuildAtMs: 4000 }, { asbVersion: '1.9.0' }, { asbVersion: 'x', asbBuild: 'X' }, {}]);
const longText = `${'x'.repeat(199)}😀 more`;
const anyReply = (good) => (isCalm && some(0.7)) ? good : pick([good, good, { status: 409, body: { error: pick(['The question is closed.', 'An update runs already.', longText, 5]) } }, { status: 404, body: null }, { status: 500, body: {} }, 'error']);
const helloOf = (letter) => clean({ api: 1, machineId: isCalm || some(0.95) ? id(letter) : id('f'), ...versionsOf(), canUpdate: maybe(() => pick([true, true, true, true, false, 1]), 0.8), update: maybe(() => pick([{ state: 'running' }, { state: 'failed', error: pick(['No disk', 'x'.repeat(201), 'a\u0007', 5]) }, { state: 'idle', error: 'x' }, 'x']), 0.3),
  addresses: maybe(() => pick([[lan(hosts[letter])], [lan('10.0.1.9'), { kind: 'tailscale', address: '100.64.0.9' }], [lan('8.8.8.8')], []]), 0.6), port: pick([4630, 4700, 80, undefined]) });
const answered = () => pick([{ status: 200, body: { answered: true } }, { status: 200, body: {} }, { status: 400, body: null }, { status: 409, body: { error: 'Cannot answer in agy now. Answer on the PC.' } }, { status: 409, body: { error: 'x' } }, { status: 409, body: null }, { status: 410, body: null }, { status: 404, body: null }, { status: 500, body: null }, 'error']);
const fileReplies = () => pick([['1', '2', '3'], ['1', '1'], ['z'], ['1', '409']]).map((name) => (name === '409' ? { status: 409, body: { error: 'No' } } : { status: 200, body: { fileId: request32(name) } }));
// In a calm life each member answers with good values, so the later steps have something to work on.
let isCalm = false;
const modes = () => (isCalm ? 'up' : pick(['up', 'up', 'up', 'up', 'down', 'plain', 'odd', some(0.4) ? 'gone' : 'up']));
const netOf = (letter) => ({ mode: modes(), hello: helloOf(letter), sessions: json(isCalm || some(0.93) ? sent(letter, () => boardOf(1)) : { api: 2 }), tag: `"${letter}${int(1000)}"`,
  group: isCalm || some(0.6) ? {} : clean({ members: maybe(() => [pick([memberOf('d', { addedAtMs: 20 }), memberOf('b', { name: 'renamed', addedAtMs: 5 }), memberOf('e', { name: 'DESK' }), memberOf('c', { addresses: [lan('10.0.2.3')], addedAtMs: 1 })])]), removed: maybe(() => [tombstoneOf(pick([some(0.5) ? 'a' : 'b', 'b', 'c', 'd', 'c', 'd']))], 0.4),
    phones: maybe(() => [phoneOf(pick(phoneIds))]), removedPhones: maybe(() => [{ deviceId: pick(phoneIds), removedBy: id('b'), removedAtMs: 1 }], 0.3) }),
  activity: anyReply({ status: 200, body: { messages: list(1, goodMessage), usage: list(1, usage), scan: { complete: some(0.5), files: 2, scannedFiles: 1 }, sessions: maybe(() => [{ id: 's', app: 'claude', title: 'T', models: [{ model: 'm', tokens: { uncached: 1, cacheRead: 1, cacheWrite: 1, output: 1 } }] }]) } }),
  package: pick([{ status: 200, body: { files: letter } }, { status: 200, body: { files: letter } }, { status: 409, body: { error: `No files in ${letter}` } }, { status: 409, body: { error: longText } }, { status: 409, body: {} }, { status: 500, body: {} }, 'error']), update: pick([{ status: 200, body: { started: true } }, { status: 200, body: { started: true } }, anyReply({ status: 200, body: { started: 1 } })]),
  answer: answered(), message: anyReply({ status: 200, body: { sent: true } }), files: fileReplies(), leave: anyReply({ status: 200, body: { left: true } }), bridge: { status: 200, body: { api: 1 } } });
const gatewayOf = () => ({ running: isCalm || some(0.85), listening: pick([[lan(hosts.a)], [lan(hosts.a)], [lan(hosts.a), { kind: 'zerotier', address: '10.147.17.5' }], ...(isCalm ? [] : [[], [lan('127.0.0.1')]])]), port: pick([4630, 4630, 4700]), devices: subset(phoneIds, 0.3).map((deviceId) => ({ id: deviceId, name: 'Own \ud83d', tokenSha256: pin('e') })), identity: some(0.8),
  answer: some(0.7), approve: some(0.6), sendText: some(0.6), message: some(0.6), files: some(0.7) });
const serverOf = () => ({ recent: some(0.5), open: some(0.7), wake: some(0.15), answer: some(0.85), chat: some(0.85), message: some(0.85), activity: some(0.85), board: some(0.85) });
const updaterOf = () => ({ refusal: isCalm || some(0.85) ? '' : 'This install cannot update itself.', state: some(0.85) ? { state: 'idle', error: '' } : { state: 'running', error: '' }, busy: some(0.1), stuck: some(0.1), tried: subset(['c'.repeat(40), 'd'.repeat(40)], 0.15) });

const savedGroup = () => {
  const others = subset(['b', 'c', 'd'], 0.6);
  const phones = subset(phoneIds, 0.5).map((deviceId) => phoneOf(deviceId));
  return { schema: 1, groupId: '0123456789abcdef', self: { machineId: id('a'), name: names.a }, members: ['a', ...others].map((letter) => memberOf(letter)), removed: [...subset(['b', 'c', 'd'].filter((letter) => !others.includes(letter)), 0.2).map((letter) => tombstoneOf(letter, 'a')), ...(some(0.02) ? [tombstoneOf('a')] : [])],
    phones, removedPhones: phones.filter(() => some(0.15)).map(({ deviceId }) => ({ deviceId, removedBy: id('a'), removedAtMs: 20 })) };
};
const joinReply = () => {
  const group = (extra = {}) => ({ schema: 1, groupId: id('e'), members: [memberOf('e', { addedBy: id('e') }), memberOf('a', { name: 'desk-2', addedBy: id('e'), addedAtMs: 30 })], removed: [], phones: subset(phoneIds, 0.4).map((deviceId) => phoneOf(deviceId, 'e')), removedPhones: [], ...extra });
  const good = (extra) => ({ status: 200, body: { groupId: id('e'), group: group(extra) } });
  return pick([good(), good(), good(), good(), good({ members: [memberOf('e')] }), good({ members: [memberOf('a')] }), good({ members: [null, memberOf('a')] }), good({ members: [memberOf('a'), null] }), good({ groupId: id('f') }), good({ removed: [tombstoneOf('e')] }), good({ members: 'x' }),
    { status: 200, body: { groupId: id('e'), group: group(), x: 1 } }, { status: 200, body: null }, { status: 201, body: good().body }, { status: 409, body: { error: 'Another machine in the group has this name.', suggestion: 'desk-3' } }, { status: 409, body: { error: longText, suggestion: '-bad' } }, { status: 409, body: { error: 1 } }, { status: 401, body: {} }, { status: 429, body: null }, { status: 500, body: {} }, 'error']);
};
const linkOf = (letter = 'e') => buildJoinLink({ groupId: id('e'), addresses: [lan(hosts.e)], port: 4700, fingerprint: pin(letter), code: 'x'.repeat(27), name: names.e });
const deviceOf = () => ({ id: pick(['phone-1', '0123456789ab']), name: pick(['Phone', 'half \ud83d']) });
const badDevice = () => pick([null, { id: 'phone-1' }, { id: 'phone_1', name: 'P' }, { id: 'p', name: 5 }, { id: 'p', name: 'a\u0007' }, { id: 'p', name: '😀'.repeat(257) }, { id: 'p', name: '😀'.repeat(256) }, { id: '', name: 'P' }, { id: 'x'.repeat(65), name: 'P' }, { id: 'p', name: 'P', x: 1 }]);
const threadIds = () => some(0.7) ? 't1' : pick([ '', 't'.repeat(512), 't'.repeat(513), 5, null]);
const queries = ['', 'a=lan%3A10.0.3.1&p=4631', 'a=lan%3A10.0.3.1&p=4631', 'p=4631&a=lan%3A10.0.3.2,tailscale%3A100.64.1.1', 'a=lan%3A10.0.3.1', 'a=lan%3A10.0.3.1&p=80', 'a=8.8.8.8&p=4631', 'a=lan%3A8.8.8.8&p=4631', 'a=lan%3A10.0.3.1&p=04631', 'a=lan%3A10.0.0.2&p=4630', 'a=&p=4630'];
// Most steps name a member that the group has now.
let present = ['b'];
const near4 = () => (present.length && some(0.85) ? pick(present) : pick(['b', 'c', 'd', 'e']));
const near5 = () => (some(0.9) ? near4() : 'a');

// The steps, with their chances while the machine is in a group and while it is in none.
const steps = {
  advance: [12, 2, () => ({ ms: pick([2000, 5000, 5000, 10_000, 30_000, 30_000, 60_000]) })],
  jump: [1, 0, () => ({ ms: pick([600_000, 10_000, 1]) })],
  world: [6, 2, () => clean({ net: maybe(() => { const letter = pick(['b', 'c', 'd']); return { [letter]: some(0.5) ? netOf(letter) : { mode: pick(['up', 'up', 'down', 'odd', some(0.3) ? 'gone' : 'plain']) } }; }, 0.7), gateway: maybe(() => clean({ ...gatewayOf(), running: undefined, listening: undefined }), 0.5), server: maybe(serverOf, 0.4), updater: maybe(updaterOf, 0.3), board: maybe(() => boardOf(2), 0.4) })],
  network: [2, 1, () => { const { running, listening, port } = gatewayOf(); return { gateway: { running, listening, port } }; }],
  scan: [5, 1, () => ({})], sessions: [6, 1, () => ({ etag: pick(['', 'last', 'last', 'x']) })], look: [3, 1, () => ({})],
  invite: [3, 5, () => ({})], join: [0.3, 8, () => ({ net: { e: { ...netOf('e'), mode: some(0.9) ? 'up' : 'down', join: joinReply() } }, link: pick([linkOf(), linkOf(), linkOf(), linkOf(), linkOf(), linkOf(), linkOf(), linkOf('a'), 'x']), name: pick(['', 'my-name']) })],
  peerJoin: [4, 1, () => ({ invites: some(0.8), letter: pick(['b', 'c', 'd', 'e', 'e', 'e']), value: clean({ code: pick([...Array(9).fill('ok'), 'bad', 5, null, undefined]), name: pick(['studio', 'new', 'new-2', 'Desk', '-bad', 5, 'homeLP']), addresses: pick([[lan(hosts.e)], [lan(hosts.e)], [lan(hosts.e)], [lan(hosts.e)], [{ address: '10.1.1.1', kind: 'zerotier' }], [], null]), port: pick([4630, 4630, 4631, 4631, 4631, 80, '4630']) }) })],
  seen: [3, 0.3, () => ({ letter: near5(), query: pick(queries) })], peerLeave: [0.5, 0.3, () => ({ letter: near4() })], remove: [0.6, 0.3, () => ({ machineId: id(pick([near4(), near4(), 'a', 'f'])) })], leave: [0.5, 0.3, () => ({})],
  phonePaired: [1, 0.3, () => ({ device: { id: pick(phoneIds), name: 'New 😀', tokenSha256: pin('d') } })], phoneRevoked: [1, 0.3, () => ({ id: pick(phoneIds) })],
  settings: [2, 1, () => ({ change: pick([{ boardSync: false }, { boardSync: true }, { autoUpdate: true }, { autoUpdate: true }, { autoUpdate: false, boardSync: true }]) })], update: [4, 0.3, () => ({ machineId: id(pick(['a', 'a', near4(), near4(), near4(), 'f'])) })], peerUpdate: [1.5, 0.3, () => ({ letter: near4() })],
  answerMember: [2.5, 0.2, () => ({ letter: near4(), answer: pick([{ q: 'Yes' }, { q: 'half \ud83d' }]), device: maybe(deviceOf) })],
  sendMessage: [4, 0.2, () => ({ letter: near4(), message: { messageId: uuid(1), text: pick(['Hi', 'half \ud83d']) }, device: deviceOf(), files: some(0.5) ? [] : Array.from({ length: 1 + int(2) }, () => pick([{ name: 'a b😀.txt', size: 5, file: 'f1' }, { name: 'a b😀.txt', size: 5, file: 'f1' }, { name: 'a', size: 6, file: 'f1' }, { name: 'a', size: 5, file: 'gone' }])), board: some(0.4) })],
  activity: [3, 0.3, () => ({ period: pick(['24h', '7d', 'all', 'all', '91d']) })], fetch: [1.5, 0.2, () => clean({ letter: near4(), options: clean({ timeoutMs: maybe(() => 9000), maxBytes: maybe(() => 77), ...(some(0.4) ? { method: 'POST', body: { x: '\ud83d' } } : {}) }) })],
  peerAnswer: [2, 0.4, () => ({ value: pick([{ threadId: threadIds(), answer: { q: 'Yes' } }, clean({ threadId: 't1', answer: { q: 'Yes' }, device: pick([deviceOf(), badDevice()]) }), clean({ threadId: threadIds(), answer: null, x: 1 }), [], null]) })],
  peerChat: [2, 0.4, () => clean({ threadId: pick(['t1', 't1', 't1', '', 't'.repeat(512), 't'.repeat(513)]), tools: some(0.5), before: maybe(() => 'c0', 0.3), limit: maybe(() => 50, 0.3), board: some(0.5), older: pick([null, 0, '', 'c1', 'c1', undefined]) })],
  peerMessage: [3, 0.4, () => ({ letter: 'b', value: some(0.1) ? pick([null, [], 5]) : clean({ threadId: threadIds(), messageId: pick([uuid(1), 5]), text: pick(['Hi', 'half \ud83d', null]), device: some(0.9) ? deviceOf() : badDevice(), files: maybe(() => pick([[request32('1')], 5, null]), 0.4), board: maybe(() => pick([true, true, false]), 0.4) }) })],
  hello: [1.5, 0.3, () => ({})], group: [1, 0.2, () => ({})], peerPackage: [0.7, 0.2, () => ({})], peerActivity: [0.7, 0.2, () => ({ period: pick(['7d', 'all']) })], board: [0.8, 0.2, () => ({ letter: 'c', value: { x: '\ud83d' } })], boardPull: [0.8, 0.2, () => ({ sinceMs: 5 })], restart: [1.5, 1, () => ({})],
};
const nextStepOf = (isInGroup, members) => {
  present = members;
  const all = Object.entries(steps);
  let place = random() * all.reduce((sum, [, weights]) => sum + weights[isInGroup ? 0 : 1], 0);
  const [name, [, , make]] = all.find(([, weights]) => (place -= weights[isInGroup ? 0 : 1]) < 0) ?? all[0];
  return { do: name, ...make() };
};

const nothing = () => new Promise((resolve) => setImmediate(resolve));
// A script has the setup and the steps of a life in place of random ones.
async function life(script) {
  isCalm = script ? true : some(0.6);
  const folder = mkdtempSync(path.join(os.tmpdir(), 'asb-make-group-life-'));
  const file = path.join(folder, 'group.json');
  const read = (name) => { try { return readFileSync(path.join(folder, name), 'utf8'); } catch { return null; } };
  const setup = script?.setup ?? { files: clean({ 'group.json': some(0.72) ? `${json(savedGroup(), null, 2)}\n` : some(0.1) ? '{"schema":2}' : undefined, 'group-settings.json': maybe(() => json({ schema: 1, boardSync: some(0.6), autoUpdate: some(0.7) }), 0.6), 'member-versions.json': maybe(() => json({ schema: 1, members: { [id('b')]: versionsOf(), [id('d')]: versionsOf() } }), 0.3), f1: 'hello' }),
    net: Object.fromEntries(['b', 'c', 'd'].map((letter) => [letter, netOf(letter)])), gateway: gatewayOf(), server: some(0.92) ? serverOf() : null, updater: some(0.85) ? updaterOf() : null, board: boardOf(2) };
  for (const [name, text] of Object.entries(setup.files)) writeFileSync(path.join(folder, name), text);
  const world = structuredClone(setup);
  const out = { calls: [], polls: [], logs: [], acts: [], changes: 0 };
  let clock = NOW;
  let fileCount = 0;
  let openRequests = 0;
  let machine;
  let scanned = null;
  let lastTag = '';
  let older;
  const secrets = [];
  const plain = (text) => secrets.reduce((all, [secret, word]) => all.replaceAll(secret, word), text);
  const timers = { pending: [], count: 0, setTimeout(run, ms) { const timer = { run, ms, at: clock + ms, count: this.count += 1, unref() {} }; this.pending.push(timer); return timer; }, clearTimeout(timer) { this.pending = this.pending.filter((other) => other !== timer); } };
  for (const name of ['setTimeout', 'clearTimeout']) timers[name] = timers[name].bind(timers);

  const answerOf = ({ member, path: route }, etag) => {
    const letter = member.certFingerprint[0];
    const net = world.net[letter];
    const base = route.split('?')[0].split('/').at(-1);
    const address = member.addresses[0]?.address ?? '';
    if (!net || net.mode === 'down') throw Object.assign(new Error('down'), { code: 'ECONNREFUSED' });
    if (net.mode === 'plain') throw new Error('socket hang up');
    if (net.mode === 'gone') return { status: 410, etag: '', address, body: { error: 'removed' } };
    if (net.mode === 'odd') return { status: 500, etag: '', address, body: null };
    if (base === 'hello') return { status: 200, etag: '', address, body: structuredClone(net.hello) };
    if (base === 'sessions') return etag === net.tag ? { status: 304, etag, address, body: null } : { status: 200, etag: net.tag, address, body: JSON.parse(net.sessions) };
    if (base === 'group') {
      const { self: _, ...group } = JSON.parse(read('group.json') ?? '{}');
      for (const [key, items] of Object.entries(net.group)) group[key] = [...group[key] ?? [], ...items];
      return { status: 200, etag: '', address, body: group };
    }
    const next = base === 'files' ? net.files[fileCount++ % net.files.length] : net[base];
    if (!next || next === 'error') throw Object.assign(new Error('late'), { code: 'timeout' });
    return { status: next.status, etag: '', address, body: structuredClone(next.body) };
  };
  const request = async ({ member, path: route, method = 'GET', body, headers = {}, etag = '', tls, timeoutMs = 4000, lastAddress = '', maxBytes = MAX_REPLY_BYTES }) => {
    const text = [method, member.certFingerprint[0], route, Buffer.isBuffer(body) ? `bytes ${body}` : json(body) ?? '', json(member.addresses.map(({ kind, address }) => [kind, address])), member.port, json(headers), etag, tls.fingerprint[0], Math.ceil(timeoutMs / 1000), lastAddress, maxBytes].join(' | ');
    (/^\/peer\/v1\/(hello|sessions|group|activity)/.test(route) ? out.polls : out.calls).push(text);
    // A real answer comes later than the requests that start at the same time.
    // The answer that ends the group comes last: the delete of the file takes real time.
    const sent = structuredClone(member);
    // A held hello stays open until a later step lets it go.
    if (route.startsWith('/peer/v1/hello')) while (world.net[member.certFingerprint[0]]?.hold) await nothing();
    if (world.net[member.certFingerprint[0]]?.mode === 'gone') do await nothing(); while (openRequests > 0);
    else { openRequests += 1; await nothing(); openRequests -= 1; }
    return answerOf({ member: sent, path: route }, etag);
  };
  const gateway = { credentials: async () => ({ key: '', cert: '', fingerprint: pin('a') }), identity: async () => { if (!world.gateway.identity) throw new Error('none'); return id('a'); },
    status: async () => ({ running: world.gateway.running, listening: structuredClone(world.gateway.listening), port: world.gateway.port }), devices: async () => structuredClone(world.gateway.devices), refreshPeerListener: async () => { out.acts.push('refresh'); },
    answerReady: () => world.gateway.answer, approveReady: () => world.gateway.approve, sendTextReady: () => world.gateway.sendText, messageReady: () => world.gateway.message, filesReady: () => world.gateway.files };
  const scan = () => { scanned = dashboardOf(world.board); return machine.merge(scanned); };
  const act = (name, ...values) => { out.acts.push(`${name} ${json(values)}`); return { status: 200, body: { [name]: true } }; };
  const server = () => {
    const has = world.server;
    if (!has) return null;
    return { dashboardForRequest: async ({ force } = {}) => { if (force || !scanned) scan(); }, phoneApprovalRecentlySeen: async () => has.recent, hasOpenPhoneRequests: () => has.open, hasRunningWake: () => has.wake,
      answerLocalThread: (threadId, answer, device) => (has.answer ? Promise.resolve(act('answer', threadId, answer, device)) : undefined),
      ...(has.chat ? { chatMember: async (threadId, options) => { const { status, body } = act('chat', threadId, options.tools, options.before ?? null, options.limit ?? null); return { status, body: { ...body, ...(older !== undefined ? { older } : {}) } }; } } : {}),
      ...(has.message ? { messageMember: async (threadId, { messageId, text, files }, device, fileDeviceId = null, isBoard = false) => act('message', threadId, messageId ?? null, text ?? null, files ?? null, device, fileDeviceId, isBoard) } : {}),
      ...(has.activity ? { activityMember: async (period) => ({ period, messages: [] }) } : {}),
      ...(has.board ? { boardSync: { pull: async (machineId) => { out.polls.push(`pull ${machineId}`); }, resume: async () => { out.acts.push('resume'); }, peerPush: async (value, machineId) => act('push', value, machineId), peerPull: async (sinceMs) => act('pull', sinceMs) } } : {}) };
  };
  const updater = setup.updater && { get refusal() { return world.updater.refusal; }, state: async () => structuredClone(world.updater.state), tried: async (build) => world.updater.tried.includes(build), package: async () => ({ status: 200, body: { own: 1 } }),
    start: async (fetch) => { out.acts.push('start'); if (world.updater.busy) throw Object.assign(new Error('An update runs already.'), { statusCode: 409 }); out.acts.push(`package ${json(await fetch())}`); },
    markTried: async (build) => { if (world.updater.stuck) throw new Error('no disk'); out.acts.push(`mark ${build}`); world.updater.tried.push(build); } };
  const make = () => { scanned = null; machine = createMachineGroup({ file, gateway: () => gateway, server, asbVersion: '1.26.0', asbBuild: 'b'.repeat(40), asbBuildAtMs: 1500, now: () => clock, log: (line) => out.logs.push(line), onChange: () => { out.changes += 1; }, request, hostName: 'my pc!', updater, timers }); };
  const settle = async () => { for (let round = 0; round < 3; round += 1) { for (let turn = 0; turn < 20; turn += 1) await nothing(); await machine.status().catch(() => {}); } };

  const perform = {
    advance: async ({ ms }) => {
      const end = clock + ms;
      for (;;) {
        const due = timers.pending.filter((timer) => timer.at <= end).sort((left, right) => left.at - right.at || left.count - right.count)[0];
        if (!due) break;
        timers.clearTimeout(due);
        clock = Math.max(clock, due.at);
        due.run();
        await settle();
      }
      clock = end;
    },
    jump: ({ ms }) => { clock += ms; }, world: () => {}, network: () => {}, scan: () => json(scan()),
    sessions: async ({ etag }) => { const { status, etag: tag, body } = await machine.peer.sessions(etag === 'last' ? lastTag : etag || undefined); if (tag) lastTag = tag; return [status, tag, body]; },
    look: () => ({ members: ['a', 'b', 'c', 'd', 'e'].map((letter) => [machine.peer.memberFingerprint(pin(letter)), machine.peer.removedFingerprint(pin(letter)), machine.chatOlder(id(letter)), machine.phoneTools(id(letter))]), phones: machine.peer.phones(), engines: machine.peer.engines(), ids: machine.memberIds()?.sort() ?? null, name: machine.selfName(), self: machine.self(), sync: machine.boardSyncOn(),
      ready: ['question', 'approval'].flatMap((kind) => [Boolean(machine.memberPhoneReady(kind, false)), Boolean(machine.memberPhoneReady(kind, true))]) }),
    invite: async () => { const invitation = await machine.invite(); secrets.push([parseJoinLink(invitation.link)?.code, '<code>']); return invitation; }, join: ({ link, name }) => machine.join({ link, name: name || undefined }), remove: ({ machineId }) => machine.remove(machineId), leave: () => machine.leave(),
    peerJoin: async ({ letter, value, invites }) => { if (invites) await perform.invite({}).catch(() => {}); return machine.peer.join({ ...value, ...(value.code === 'ok' ? { code: secrets.findLast(([, word]) => word === '<code>')?.[0] ?? 'x'.repeat(27) } : {}) }, pin(letter)); },
    seen: ({ letter, query }) => machine.peer.seen(pin(letter), new URLSearchParams(query)).then(() => null), peerLeave: ({ letter }) => machine.peer.leave(pin(letter)), phonePaired: ({ device }) => machine.onPhonePaired(device).then(() => null), phoneRevoked: ({ id: deviceId }) => machine.onPhoneRevoked(deviceId).then(() => null),
    settings: ({ change }) => machine.setSettings(change), update: ({ machineId }) => machine.update(machineId), peerUpdate: ({ letter }) => machine.peer.update(pin(letter)),
    answerMember: ({ letter, answer, device }) => machine.answerMember({ machineId: id(letter), id: `m:${id(letter)}:t1` }, answer, device ?? null).then(({ status, body }) => ({ status, body })),
    sendMessage: ({ letter, message, device, files, board: isBoard }) => machine.sendPhoneMessage({ machineId: id(letter), id: `m:${id(letter)}:t1` }, message, device, files.map(({ file: name, ...rest }) => ({ ...rest, path: path.join(folder, name) })), isBoard).then(({ status, body }) => ({ status, body })),
    activity: ({ period }) => machine.activity(period), fetch: ({ letter, options }) => machine.fetchMember(id(letter), '/peer/v1/bridge', options),
    peerAnswer: ({ value }) => machine.peer.answer(value), peerChat: ({ threadId, tools, before, limit, board: isBoard, older: value }) => { older = value; return machine.peer.chat(threadId, tools, before, limit, isBoard); }, peerMessage: ({ letter, value }) => machine.peer.message(value, pin(letter)),
    hello: () => machine.peer.hello(), group: () => machine.peer.group(), peerPackage: () => machine.peer.package(), peerActivity: ({ period }) => machine.peer.activity(period), board: ({ letter, value }) => machine.peer.board(value, pin(letter)), boardPull: ({ sinceMs }) => machine.peer.boardPull(sinceMs),
    restart: async () => { if (machine) { await machine.stop(); await settle(); } make(); await machine.start(); },
  };
  let last = {};
  const result = async (step) => {
    for (const [letter, change] of Object.entries(step.net ?? {})) world.net[letter] = { ...world.net[letter], ...structuredClone(change) };
    for (const key of ['gateway', 'server', 'updater']) if (step[key] && world[key]) world[key] = { ...world[key], ...structuredClone(step[key]) };
    if (step.board && step.do === 'world') world.board = step.board;
    let reply;
    try { reply = await perform[step.do](step); } catch (error) { reply = { error: error.statusCode ? error.message : '*', statusCode: error.statusCode ?? 0, ...(error.suggestion ? { suggestion: error.suggestion } : {}) }; }
    await settle();
    const groupId = JSON.parse(read('group.json') ?? '{}').groupId;
    if (groupId && !['0123456789abcdef', id('e')].includes(groupId) && !secrets.some(([secret]) => secret === groupId)) secrets.push([groupId, '<group>']);
    const status = await machine.status().catch((error) => ({ error: error.message }));
    const state = { status, pollers: machine.peerStates().map(({ member, online, lastOkAtMs, sessions, error, lastAddress }) => [member.machineId, member.name, member.addresses, member.port, online, lastOkAtMs, sessions ? sessions.rows.length : null, error, lastAddress]),
      files: Object.fromEntries(readdirSync(folder).sort().filter((name) => name !== 'f1').map((name) => [name, read(name)])), timers: timers.pending.map((timer) => timer.at - clock).sort((left, right) => left - right) };
    const counted = Object.entries(out.polls.reduce((all, text) => ({ ...all, [text]: (all[text] ?? 0) + 1 }), {})).map(([text, times]) => `${times} ${text}`).sort();
    const now = { reply: json(reply ?? null), calls: json(out.calls), polls: json(counted), logs: json(out.logs), acts: json(out.acts), changes: json(out.changes), ...Object.fromEntries(Object.entries(state).map(([key, value]) => [key, json(value)])) };
    Object.assign(out, { calls: [], polls: [], logs: [], acts: [], changes: 0 });
    // Only what changed since the last step.
    const wanted = Object.fromEntries(Object.entries(now).map(([key, text]) => [key, plain(text)]).filter(([key, text]) => last[key] !== text));
    last = { ...last, ...wanted };
    return { ...step, wanted };
  };
  const done = [await result({ do: 'restart' })];
  for (const step of script?.steps ?? []) done.push(await result(step));
  if (!script) for (let index = 0; index < 14; index += 1) done.push(await result(nextStepOf(machine.self() !== null, machine.peerStates().filter((state) => state.online || some(0.3)).map((state) => state.member.certFingerprint[0]))));
  await machine.stop();
  rmSync(folder, { recursive: true, force: true });
  return { ...setup, steps: done };
}
const all = [];
for (let index = 0; index < Number(lives); index += 1) all.push(await life());

// The lives with a fixed script.
isCalm = true;
const versionOf = (asbVersion, letter, asbBuildAtMs) => ({ asbVersion, asbBuild: letter.repeat(40), asbBuildAtMs });
const upOf = (letter, hello, extra) => ({ ...netOf(letter), mode: 'up', group: {}, hello: { api: 1, machineId: id(letter), canUpdate: true, ...hello }, ...extra });
const setupOf = (letters, net, extra = {}) => ({ net, board: boardOf(1), gateway: { ...gatewayOf(), listening: [lan(hosts.a)], port: 4630, devices: [] }, server: { ...serverOf(), open: false, wake: false },
  updater: { refusal: '', state: { state: 'idle', error: '' }, busy: false, stuck: false, tried: [] },
  files: letters ? { 'group.json': `${json({ schema: 1, groupId: '0123456789abcdef', self: { machineId: id('a'), name: names.a }, members: letters.map((letter) => memberOf(letter, extra[letter])), removed: [], phones: [], removedPhones: [] }, null, 2)}\n` } : {} });
const joined = (letters, extra = {}) => ({ groupId: id('e'), group: { schema: 1, groupId: id('e'), members: letters.map((letter) => memberOf(letter, { addedBy: id('e') })), removed: [], phones: [], removedPhones: [], ...extra } });
const joinStep = (body, status = 200, net = {}) => ({ do: 'join', link: linkOf(), name: '', net: { ...net, e: upOf('e', {}, { join: { status, body } }) } });
const cutTexts = [longText, `${'x'.repeat(200)}😀`, `${'x'.repeat(198)}😀y`, 'half \ud83d'];

// The version of c is not known until its first good hello; d has an ASB with no valid version.
const noFiles = (letter) => ({ package: { status: 409, body: { error: `No files in ${letter}` } } });
all.push(await life({ setup: setupOf(['a', 'c', 'd'], { c: upOf('c', {}, { mode: 'down' }), d: upOf('d', {}, { package: { status: 200, body: { files: 'd' } } }) }),
  steps: [{ do: 'peerUpdate', letter: 'c', net: { c: { mode: 'up', ...noFiles('c') } } }, { do: 'advance', ms: 60_000 }, { do: 'peerUpdate', letter: 'c' }] }));

// The addresses of the file, a hello, and a group reply have the other order of the keys.
const swapped = (address) => ({ addresses: [{ address, kind: 'lan' }] });
all.push(await life({ setup: setupOf(['a', 'b', 'c'], { b: upOf('b', {}, { group: { members: [memberOf('d', swapped('10.0.2.4'))] } }), c: upOf('c', { ...swapped('10.0.2.3'), port: 4700 }), d: upOf('d', {}, { mode: 'down' }) },
  { a: swapped(hosts.a), b: swapped(hosts.b) }), steps: [{ do: 'look' }, { do: 'advance', ms: 30_000 }, { do: 'look' }] }));

// The wrong forms of a join reply, and the cut of a refusal.
const noText = { toString: 1, valueOf: 1 };
const damagedGroup = (groupId) => joined(['e'], { groupId, members: [memberOf('e'), memberOf('a', { addedBy: noText })] });
all.push(await life({ setup: setupOf(null, {}), steps: [
  ...[null, 'x', [], 5].map((group) => ({ groupId: id('e'), group })), { groupId: id('f'), group: null }, { groupId: id('e'), group: null, x: 1 },
  ...[{ find: 1 }, { find: {} }, { find: false }, { find: null }, {}, 'x'].map((members) => joined([], { members })), damagedGroup(id('e')), damagedGroup(id('f')), damagedGroup([id('e')])].map((body) => joinStep(body))
  .concat(joinStep({ groupId: id('e'), group: null }, 201), joinStep(joined([], { members: { find: 1 } }), 500), cutTexts.map((error) => joinStep({ error, suggestion: 'desk-3' }, 409))) }));

// The same cut for a package and an update, and a failed update of this machine with half an emoji.
const oldB = versionOf('1.25.0', 'a', 1000);
all.push(await life({ setup: setupOf(['a', 'b', 'c'], { b: upOf('b', oldB), c: upOf('c', versionOf('1.27.0', 'c', 3000)) }),
  steps: [...cutTexts.flatMap((error) => [{ do: 'update', machineId: id('a'), net: { c: { package: { status: 409, body: { error } } } } }, { do: 'peerUpdate', letter: 'c' }, { do: 'update', machineId: id('b'), net: { b: { update: { status: 409, body: { error } } } } }]),
    { do: 'hello', updater: { state: { state: 'failed', error: longText.slice(0, 200) } } }] }));

// A hello of b is open while this machine leaves the group. It ends later, with a reply or with an error, and the next group has b too.
for (const [version, mode, next] of [[oldB, 'up', 'up'], [oldB, 'plain', 'up'], [{}, 'up', 'down']]) {
  all.push(await life({ setup: setupOf(['a', 'b'], { b: upOf('b', { ...version, update: { state: 'running' } }) }), steps: [{ do: 'world', net: { b: { hold: true } } }, { do: 'advance', ms: 5000 }, { do: 'leave' }, { do: 'world', net: { b: { hold: false, mode } } },
    joinStep(joined(['e', 'a', 'b']), 200, { b: { mode: next, hello: upOf('b', { ...version, update: { state: 'idle' } }).hello } }), { do: 'update', machineId: id('b') }, { do: 'advance', ms: 5000 }, { do: 'jump', ms: 600_000 }, { do: 'advance', ms: 60_000 }] }));
}
write('machine-group-steps.json', { lives: all });
