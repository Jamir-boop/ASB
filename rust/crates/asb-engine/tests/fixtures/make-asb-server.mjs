// Makes asb-server.json: what the real server of the baseline answers to random requests (always the same ones), with every service made up. Each case is
// one server on a free port of 127.0.0.1 and a list of steps. The result of a step has the reply, the calls of the services, and the events of the open
// streams. The clock and the timers of the snapshot are made up. After the cases with all routes come half as many ones only with the chats, the messages, the
// answers, and the files, which read made-up transcripts.
// Use: ASB_BASELINE=<baseline folder> node make-asb-server.mjs [<cases>] > asb-server.json
// A larger count or another SEED gives a longer check: `ASB_SERVER_VALUES=<file> cargo test -p asb-engine --test baseline part_server::oracle`. With FULL=1,
// the file has the results and not only their hashes, so a failure shows the difference.
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { gunzipSync } from 'node:zlib';
import { DatabaseSync } from 'node:sqlite';

const folder = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-server-'));
process.on('exit', () => fs.rmSync(folder, { recursive: true, force: true }));
process.umask(0o022);
// The default folder of the Claude transcripts comes from it.
process.env.HOME = folder;

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', `${name}.mjs`)));
const { createAsbServer } = await load('asb-server');
const { DashboardSnapshot } = await load('dashboard-snapshot');
const { createClaudeQuestions } = await load('claude-questions');
const { CLI_SESSION_IDS } = await load('session-targets');
const { CLAUDE_QUESTION, MEMBER_BOARD_CHAT, MEMBER_PHONE_CHAT, MEMBER_PHONE_MESSAGE, NEXT_STEP, OFFLINE_MEMBER, QUESTION_TEXT, REAL_QUESTION, SOURCE_DIR } = await load('switchboard');
const { AGY_TRANSCRIPT_PATH } = await load('antigravity-data');
const { PI_SESSION_FILE } = await load('pi-data');
const { MCODE_HISTORY_FILE } = await load('mcode-data');
const { MCODE_UNKNOWN } = await load('mcode-kitty');
const { createPhoneFiles } = await load('phone-files');
const count = Number(process.argv[2] ?? 170);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261227);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;

const digest = (text) => `#${createHash('sha256').update(text).digest('hex').slice(0, 16)}`;
const START = Date.parse('2026-10-07T22:30:00Z');
const TOKEN = 'window-token', DEVICE = 'a1b2c3d4e5f6';
const UUIDS = ['11111111-1111-4111-8111-111111111111', '22222222-2222-4222-8222-222222222222', 'ABCDEFAB-3333-4333-8333-333333333333'];
const SESSION = '44444444-4444-4444-8444-444444444444', MEMBER = 'm:0123456789abcdef:one', HEX = 'a'.repeat(64);
// The status and the headers of a reply.
const headOf = (text) => {
  const [first, ...lines] = text.split('\r\n');
  return [Number(first.split(' ')[1]), Object.fromEntries(lines.map((line) => { const at = line.indexOf(': '); return [line.slice(0, at).toLowerCase(), line.slice(at + 2)]; }).filter(([name]) => name !== 'date').sort(([a], [b]) => a < b ? -1 : 1))];
};
const turn = () => new Promise(setImmediate);

// The snapshot of the last server, for an event that shows the end of a step.
let snapshot;
Object.defineProperty(DashboardSnapshot.prototype, 'attach', { set(value) { snapshot = this; Object.defineProperty(this, 'attach', { value }); } });
let warnings = 0;
console.warn = () => { warnings += 1; };

const QUESTIONS = [{ question: 'Which one?', header: 'Made up', options: [{ label: 'One' }, { label: 'Two é', description: 'The second' }], multiSelect: false }];
const APPROVAL = { kind: 'tool', title: 'Run a command', display: [{ label: 'Command', text: 'echo made-up', mono: true }], note: true };
const nextStep = (live) => ({ kind: 'next-step', requestId: 'b'.repeat(32), live, questions: [{ question: 'Next?', options: [{ label: 'Go on' }], multiSelect: false }],
  appActions: true, ...(live ? {} : { unavailable: 'Open the session on the PC to answer.' }), createdAtMs: START });
const rows = () => {
  const common = () => ({ title: pick(['One', '', 'Two é\ud83d\ude00', 'A "quote"']), projectName: pick(['made-up', '']), state: pick(['idle', 'working', 'waiting']),
    pending: chance(0.4), updatedAtMs: START - pick([0, 1000, 5000.5]), ...(chance(0.3) && { workingSinceMs: START - int(9000) }), ...(chance(0.2) && { archived: chance(0.7) }),
    ...(chance(0.4) && { pendingSource: pick(['user-action', 'user-question', 'native']) }), ...(chance(0.2) && { alert: true }), canOpen: chance(0.8),
    ...(chance(0.6) && { canMessage: chance(0.8), messageReason: pick(['relay', '']) }), ...(chance(0.4) && { chat: true, canAttach: chance(0.5) }),
    ...(chance(0.3) && { machineId: pick(['alpha', 'bravo', 'gone']) }) });
  const unused = () => chance(0.5) ? { externalId: 'one', sourceId: 'codex', sourceName: 'Codex', appDeepLink: 'codex://made-up', sessionReference: 'x', referenceScope: 'x', readStatus: 'read',
    retainedUnread: false, retainedUnreadSource: '', questionPending: true, nativeUnread: null, subagentCount: 2, sourceNumber: 1 } : {};
  const all = [
    { id: 'one', provider: 'codex', externalId: 'codex-one', ...common(), ...unused(), hidden: { ...(chance(0.3) && { questionText: 'Which é "one"?' }) } },
    { id: 'claude', provider: 'claude-desktop-code', ...common(), hidden: { cliSessionIds: ['claude-one', 'claude-two'], ...(chance(0.3) && { questionText: 'Go on?' }), ...(chance(0.5) && { nextStep: nextStep(chance(0.5)) }), ...(chance(0.2) && { realQuestion: true }) } },
    { id: 'agy', provider: 'antigravity', externalId: 'agy-one', ...common(), ...(chance(0.5) && { questionUnavailable: 'No answer form.' }) },
    { id: 'open code/é', provider: 'opencode', externalId: 'oc', ...common(), ...(chance(0.6) && { openChoice: true }), ...(chance(0.6) && { opensInRune: true }), ...(chance(0.4) && { opensInKitty: true }) },
    { id: MEMBER, provider: pick(['codex', 'antigravity']), remote: true, ...common(), ...(chance(0.3) && { questionUnavailable: 'No answer form.' }), ...(chance(0.3) && { remoteCache: true }),
      hidden: { ...(chance(0.5) && { memberPhoneChat: true }), ...(chance(0.5) && { memberPhoneMessage: true }), memberRequests: [
        ...(chance(0.4) ? [{ kind: 'approval', requestId: 'c'.repeat(32), approval: APPROVAL, createdAtMs: START }] : []), ...(chance(0.4) ? [{ kind: 'question', requestId: 'd'.repeat(32), questions: QUESTIONS, createdAtMs: START }] : []),
        ...(chance(0.2) ? [nextStep(true)] : [])] } },
    { id: 'resume', ...common(), canResume: true, ...(chance(0.3) && { canFocus: true }) },
  ];
  return all.filter(() => chance(0.8));
};
const makeBoard = () => ({ providers: [{ id: 'codex', label: 'Codex', status: 'ready', provider: 'codex', color: '#3584e4', message: pick(['', 'Made-up "threads":[]']) }], threads: rows(),
  refreshIntervalMs: 5000, messages: chance(0.3) ? [{ from: 'one', to: 'claude', atMs: START }] : [], ...(chance(0.7) && { pinnedOrder: ['one'], persistentUnread: chance(0.5) }), ...(chance(0.8) && { sourcesRevision: pick([HEX, null]) }) });

const COLORS = { background: '#242424', text: '#FFFFFF', accent: '#78AEED', muted: '#c8c8c8', divider: '#5b5b5b', success: '#8ff0a4', warning: '#f8e45c' };
const PALETTES = [{ mode: 'gnome', colors: COLORS }, { colors: { ...COLORS, accent: '#123456' }, mode: 'custom' }];
const CALLER = { runtimeSessionId: SESSION, configDir: '/made-up/claude' };
const REPORT = { clientId: UUIDS[0], sourcesRevision: HEX, profilesRevision: null, profilesVisible: false, dirty: true };
const PHONE = { enabled: true, bindAddresses: ['192.168.50.4', '100.101.102.103'], port: 4630 };
const VALUES = [null, true, false, 0, 1, -1, 1.5, 20_000, 20_001, 1024, 65535, 65536, '', 'x', 'é', ' ', 'up', [], ['x', 'x'], ['x'], [1], {}, { x: 1 }, SESSION, HEX, '/made-up', '\u0007'];
const threadId = () => encodeURIComponent(pick(['one', 'one', 'one', 'claude', 'agy', 'open code/é', MEMBER, 'resume', 'gone']));
const thread = (action) => () => `/api/threads/${threadId()}/${action}`;
const reference = () => ({ reference: pick(['codex/x', '', 'é']) });

// The route, its method, its good bodies, and the weight.
const ROUTES = [
  [() => `/api/dashboard${query([['force', ['1', 'true', 'YES', '0', '']], ['stale', ['1']], ['text', ['1', '1', '1', '0']], ['archived', ['1', '0']]], 0.35)}`, 'GET', null, 40],
  ['/api/panel', 'GET', null, 4], ['/api/connector/inbox', 'GET', null, 3],
  [() => `/api/activity/messages${query([['period', ['24h', '7d', '30d', '91d', 'x', '']], ['text', ['0', '0', '1', '']]], 0.4)}`, 'GET', null, 6],
  [() => `/api/activity/usage${query([['period', ['24h', '7d', '30d', '91d', 'all', 'x']]], 0.6)}`, 'GET', null, 5],
  [() => `/api/activity/thread${pick([() => query([['seat', ['one', 'x'.repeat(512), 'x'.repeat(513), '', 'é\ud83d\ude00', 'a\u0007', 'a\u007f']]], 0.9), () => query([['a', ['one']], ['b', ['two', '']]], 0.9),
    () => query([['status', ['written', 'held', 'not-sent', 'unknown', 'x']]], 0.9), () => query([['all', ['1', '1', '1', '0']], ['from', ['0', '5', '01', '1234567890123456', '12345678901234567']], ['to', ['7', '9999999999999999', 'x']]], 0.8)])()
    }` + (chance(0.3) ? '&limit=' + pick(['1', '600', '601', '0', '05', '', '1&limit=2']) : '') + (chance(0.2) ? '&period=' + pick(['24h', '91d']) : '') + (chance(0.05) ? '&x=1' : ''), 'GET', null, 12],
  ['/api/usage/export', 'GET', null, 3], ['/api/usage/import', 'POST', [{ format: 'made-up', version: 1 }], 4], ['/api/usage/backup', 'GET', null, 3],
  ['/api/usage/backup/settings', 'POST', [{ enabled: true, time: '03:00' }], 3], ['/api/usage/backup/now', 'POST', [{}], 4], ['/api/engine/stop', 'POST', [{}], 3],
  ['/api/engine/show-window', 'POST', [{ window: 'board' }, { window: 'messages' }, { window: 'usage' }, { window: 'search' }], 10],
  [() => `/api/bridge${pick(['', '?refresh=1', '?refresh=0'])}`, 'GET', null, 3], ['/api/bridge/install', 'POST', [{ all: true }], 4],
  ['/api/agent/send-member', 'POST', [{ ...reference(), caller: CALLER, mode: 'prompting', message: { text: 'made up' }, remainingMs: 500 }, { ...reference(), caller: CALLER, mode: 'bypass', message: null, remainingMs: 0 }], 8],
  ['/api/agent/wait', 'POST', [...['claude-one', 'claude-two', 'codex-one', 'agy-one', 'oc'].flatMap((sessionKey) => { const provider = { a: 'antigravity', o: 'opencode' }[sessionKey[0]] ?? sessionKey.split('-')[0];
    return [{ provider, sessionKey, question: { questions: QUESTIONS } }, { provider, sessionKey, approval: APPROVAL }]; }), { provider: 'opencode', sessionKey: 'oc', checkApproval: true },
  { provider: 'antigravity', sessionKey: 'agy-one', approval: { ...APPROVAL, allowAlwaysLabel: 'Always' } }, { provider: 'codex', sessionKey: 'codex-one', approval: { ...APPROVAL, allowAlwaysLabel: 'Always' } }], 26],
  ['/api/agent/claude-wait', 'POST', [{ sessionId: 'claude-one', questions: QUESTIONS }], 4],
  [() => `/api/agent/${pick(['wait', 'claude-wait'])}/${pick(['0'.repeat(32), '0'.repeat(32), '0'.repeat(31), 'A'.repeat(32)])}`, 'POST', [{}], 3],
  ['/api/agent/open-session', 'POST', [reference(), { ...reference(), configDir: '/made-up/claude' }], 5],
  ['/api/agent/resolve-session', 'POST', [reference(), { ...reference(), configDir: '/made-up/claude', sourceId: 'work-2' }], 5],
  ['/api/agent/resolve-bound', 'POST', [{ ...reference(), caller: CALLER, msgId: UUIDS[1], remainingMs: 500 }, { ...reference(), caller: CALLER, msgId: UUIDS[2], remainingMs: 0, pipeProof: true, hostCheck: true }], 8],
  ['/api/agent/list-references', 'POST', [{ caller: CALLER }, { caller: CALLER, compact: true, hostCheck: true, pipeProof: true }], 6],
  ['/api/agent/status', 'GET', null, 14],
  ['/api/agent/ui', 'POST', [...UUIDS.map((clientId) => ({ ...REPORT, clientId })), { dirty: false, profilesVisible: true, profilesRevision: HEX, sourcesRevision: null, clientId: UUIDS[1] }, { clientId: UUIDS[0], closed: true }, { closed: true, clientId: UUIDS[1] }], 22],
  ['/api/phone', 'GET', null, 4], ['/api/service', 'GET', null, 2], ['/api/phone/files', 'GET', null, 2], ['/api/phone/files/delete', 'POST', [{}], 3],
  ['/api/phone/settings', 'POST', [PHONE, { ...PHONE, sendText: true, answer: false }, { ...PHONE, approve: true, message: true, bindAddresses: [] }, { ...PHONE, port: '<port>' }], 9], ['/api/phone/pairing', 'POST', [{}], 3],
  [`/api/phone/devices/${DEVICE}/revoke`, 'POST', [{}], 3], [`/api/phone/devices/${DEVICE}/permissions`, 'POST', [{ answer: true, approve: false, message: true }], 5],
  ['/api/group', 'GET', null, 5], ['/api/group/invite', 'POST', [{}], 2], ['/api/group/join', 'POST', [{ link: 'asb://join', name: 'Alpha é' }], 5], ['/api/group/remove', 'POST', [{ machineId: 'x' }], 3], ['/api/group/leave', 'POST', [{}], 2],
  ['/api/group/settings', 'POST', [{ boardSync: true }, { autoUpdate: false }, { boardSync: false, autoUpdate: true }, { 'autoUpdate,boardSync': true }], 6], ['/api/group/update', 'POST', [{ machineId: 'x' }], 3],
  ['/api/relay/homes', 'GET', null, 3], ['/api/relay/remote-peers', 'GET', null, 2], ['/api/relay/send', 'POST', [{ made: 'up' }], 3], ['/api/relay/receipt', 'POST', [{ made: 'up' }], 3],
  ['/api/palette', 'POST', [...PALETTES, { mode: 'gnome', colors: { [Object.keys(COLORS).sort().join(',')]: '#111111' } }], 9], ['/api/sources', 'GET', null, 3], ['/api/sources', 'POST', [{ source: { id: 'x' } }], 8],
  [() => `/api/sources/${pick(['codex', 'a-1', '-a', 'A', 'x'.repeat(80), 'x'.repeat(81)])}/remove`, 'POST', [{}], 6], ['/api/settings/unread', 'POST', [{ persistentUnread: true }, { persistentUnread: false }], 5],
  [thread('mark-unread'), 'POST', [{}], 4], [thread('mark-read'), 'POST', [{}], 3], [thread('pin'), 'POST', [{}], 3], [thread('unpin'), 'POST', [{}], 2],
  [thread('move-pin'), 'POST', [{ direction: 'up' }, { direction: 'down' }, { placement: 'before', targetId: 'claude' }, { targetId: 'gone', placement: 'after' }, { targetId: '', placement: 'after' }], 7],
  [thread('discard-result'), 'POST', [{}, { next: true }], 5], [thread('keep-result'), 'POST', [{}], 2], [thread('drawer-in'), 'POST', [{}, { durationMs: 3_600_000 }, { durationMs: 28_800_000 }, { durationMs: 1_800_000 }], 6],
  [thread('drawer-out'), 'POST', [{}], 2], [thread('mute'), 'POST', [{}, { durationMs: 1_800_000 }, { durationMs: 86_400_000 }, { durationMs: 5 }], 6], [thread('unmute'), 'POST', [{}], 2],
  [thread('open'), 'POST', [{}, {}, { via: 'cli' }, { via: 'rune' }, { via: 'resume' }, { activationToken: 'token_1a2B' }, { activationToken: 'x'.repeat(256), via: 'cli' }, { activationToken: 'x'.repeat(257) }, { activationToken: 'has space' }], 14],
  [() => pick(['/', '/index.html', '/api', '/api/', '/api/dashboard/', '/api//dashboard', '/API/dashboard', '/api/threads//open', '/api/threads/%E0%A4%A/open', '/api/threads/%E0%A4%A/pin', '/api/threads/a/b/open', '/api/phone/devices/../revoke',
    '/api/phone/devices/ABCDEF123456/revoke', '/api/usage/backup/x', '/api/group/x', '/api/relay/x', '/api/activity/x', '/api/events/', '//', '//x:y/', '/api/x/../dashboard', '/api/transcribe']), 'GET', null, 10],
];
function query(fields, part) {
  const items = fields.filter(() => chance(part)).map(([name, values]) => `${name}=${encodeURIComponent(pick(values))}`);
  if (chance(0.05) && items.length) items.push(pick(items));
  return items.length ? `?${items.join('&')}` : chance(0.02) ? '?' : '';
}
// A good body, or one with a fault.
const bodyOf = (bodies) => {
  const body = structuredClone(pick(bodies)), text = JSON.stringify(body);
  if (chance(0.62)) return text;
  if (chance(0.3)) return pick(['', ' \n', '{', 'null', '[]', '"x"', '1', '{"":1}', '{"extra":true}', `\ufeff${text}`, `[${text}]`, '{"__proto__":1}', ` ${text}\n`]);
  const inner = Object.values(body).find((value) => value && typeof value === 'object' && !Array.isArray(value));
  const owner = inner && chance(0.4) ? inner : body, key = pick([...Object.keys(owner), 'extra']);
  if (chance(0.3)) delete owner[key]; else owner[key] = pick(VALUES);
  return JSON.stringify(body);
};
const request = (state) => {
  let place = random() * ROUTES.reduce((sum, route) => sum + route[3], 0);
  const [route, method, bodies] = ROUTES.find((item) => (place -= item[3]) < 0);
  const step = { method, path: typeof route === 'string' ? route : route(), headers: [['host', '127.0.0.1:<port>']] };
  const set = (name, value) => { if (value !== null) step.headers.push([name, value]); };
  const fault = chance(0.12) ? int(5) : -1;
  if (fault === 0) step.method = pick(['GET', 'POST', 'PUT', 'DELETE', 'OPTIONS']);
  if (fault === 1) step.headers[0][1] = pick(['localhost:<port>', '127.0.0.1', 'example.invalid', '127.0.0.1:<port>.', '127.0.0.1:1']);
  set('origin', fault === 2 ? pick([null, 'null', '', 'https://example.invalid', 'http://localhost:<port>', 'http://127.0.0.1:<port>/', 'HTTP://127.0.0.1:<port>']) : step.method === 'GET' && chance(0.7) ? null : 'http://127.0.0.1:<port>');
  set('sec-fetch-site', fault === 3 ? pick(['none', 'same-site', 'cross-site', '', 'Same-Origin']) : pick([null, null, 'same-origin']));
  set('x-asb-source-token', fault === 4 ? pick([null, '', 'window-tokem', 'window-token-long', 'é']) : TOKEN);
  if (fault === 4 && chance(0.2)) set('x-asb-source-token', TOKEN);
  if (step.path.startsWith('/api/dashboard') || step.path.startsWith('/api/activity')) {
    set('accept-encoding', pick([null, null, 'gzip', 'gzip, br', 'gzip;q=0', '*', 'br']));
    set('if-none-match', pick([null, null, null, '<etag>', '<etag>', '"x"']));
    set('x-asb-phone-device-id', step.path.startsWith('/api/dashboard') ? pick([null, null, DEVICE, DEVICE, 'b1b2c3d4e5f6', '', 'bad id']) : null);
  }
  if (step.path.startsWith('/api/sources')) set('if-match', pick([null, null, `"${HEX}"`, HEX, '*', '""', `W/"${HEX}"`]));
  if (step.method !== 'GET') step.body = bodies ? bodyOf(bodies) : pick(['', '{}']);
  if (step.method === 'POST' && bodies && chance(0.02)) step.size = pick([1025, 4 * 1024 + 1, 8 * 1024 + 1, 64 * 1024 + 1, 256 * 1024 + 1, 2 * 1024 * 1024 + 1]);
  if (chance(0.1) && state.streams.length < 3) return ['connect', pick([...UUIDS, ...UUIDS, 'x', ''])];
  return ['request', step];
};

// The faults that a service can have: a status, a text, and if the reply can have the text.
const FAULTS = {
  mark: [0, 400, 404], pin: [0, 400, 404], setUnread: [0, 400, 409], open: [0], list: [0, 400, 409, 404], update: [0, 400, 409], remove: [0, 400, 409], phoneStatus: [0, 400], phoneSettings: [0, 400, 409], phoneRights: [0, 400, 404], phoneRevoke: [0, 404],
  phonePairing: [0, 400], claudeHook: [0], codexHook: [0], groupStatus: [0, 400], invite: [0, 400], join: [0, 400, 409, 502, 413], removeMember: [0, 400], leave: [0, 409], groupSettings: [0, 400], updateMember: [0, 409, 502],
  homes: [0, 400], bridgeStatus: [0], bridgeInstall: [0], report: [0], thread: [0], usage: [0], exportAll: [0, 409], importAll: [0, 400], backupStatus: [0], backupSettings: [0, 400], backupNow: [409, 500, 503], resolveSession: [0], openSession: [0],
  resolveBound: [0], listReferences: [0], sendMember: [0], machines: [0], phonePaired: [0, 503], phoneSeen: [0], readSources: [0], revision: [0], load: [0],
};
const makePlan = () => Object.fromEntries(Object.entries(FAULTS).filter(([name]) => chance(name === 'load' ? 0.02 : 0.08)).map(([name, statuses]) => {
  const status = pick(statuses);
  // The only 409 of the sources (src/app-sources.mjs:289). The port has it as a type with this text.
  const message = status === 409 && ['update', 'remove'].includes(name) ? 'Profiles changed. Reload Profiles before saving or removing a profile.' : 'Made-up "fault" é';
  return [name, { status, message, expose: status === 400 ? chance(0.7) : name === 'importAll' && chance(0.5), suggestion: name === 'join' && status === 409 && chance(0.7) ? 'Alpha 2' : '' }];
}));

// The chats, the messages, the answers, and the files.
const CONVERSATION = '55555555-5555-4555-8555-555555555555', THREAD = '66666666-6666-4666-8666-666666666666';
const OTHER = 'm:0123456789abcdef:two', at = (second) => `2026-10-07T21:00:${String(second).padStart(2, '0')}.000Z`;
const jsonl = (records) => records.map((record) => `${JSON.stringify(record)}\n`).join('');
const numbers = (length) => Array.from({ length }, (_, index) => index);
const AGY_FILE = `.gemini/antigravity-cli/brain/${CONVERSATION}/.system_generated/logs/transcript.jsonl`;
const TRANSCRIPTS = {
  [`projects/made-up/${SESSION}.jsonl`]: (index) => jsonl([{ type: 'user', timestamp: at(index), message: { content: `Prompt ${index} é` } },
    { type: 'assistant', timestamp: at(index), message: { id: `m${index}`, content: [{ type: 'text', text: `Reply ${index}` }, { type: 'tool_use', id: `b${index}`, name: 'Bash', input: { command: 'made up' } }] } }]),
  [AGY_FILE]: (index) => jsonl([{ step_index: index * 2, source: 'USER_EXPLICIT', type: 'USER_INPUT', status: 'DONE', created_at: at(index), content: `<USER_REQUEST>Prompt ${index}</USER_REQUEST>` },
    { step_index: index * 2 + 1, source: 'MODEL', type: 'PLANNER_RESPONSE', status: 'DONE', created_at: at(index), content: `Reply ${index}`, tool_calls: [{ name: 'read_file', args: {} }] }]),
  'codex/rollout.jsonl': (index) => jsonl([{ type: 'event_msg', timestamp: at(index), payload: { type: 'user_message', message: `Prompt ${index}` } }, { type: 'event_msg', timestamp: at(index), payload: { type: 'agent_message', message: `Reply ${index}` } }]),
  'pi/session.jsonl': (index) => jsonl([{ type: 'message', id: `u${index}`, parentId: null, timestamp: at(index), message: { role: 'user', content: `Prompt ${index}` } }]),
  'mcode/messages.jsonl': (index) => jsonl([{ message_id: `m${index}`, turn_id: 'one', message: { role: 'user', content: `Prompt ${index}`, timestamp: at(index) } }]),
};
const OPENCODE = `create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text);
create table session_part (session_id text, message_id text, type text, time_created integer, data text);
${numbers(40).map((index) => `insert into session_message values ('m${index}', 'ses_one', 'user', ${index}, ${START + index}, ${START + index}, '{"text":"Prompt ${index}"}');`).join('\n')}`;
const makeFiles = () => {
  const files = {};
  for (const [name, lines] of Object.entries(TRANSCRIPTS)) if (chance(0.85)) files[name] = [0, chance(0.6) ? 40 : 3];
  // Codex compresses an old log, or the database has another session.
  if (chance(0.85)) files['codex/state_5.sqlite'] = `create table threads (id text, rollout_path text); insert into threads values ('${chance(0.9) ? THREAD : SESSION}', '${chance(0.95) ? '<folder>/codex/rollout.jsonl' : ''}');`;
  if (chance(0.85)) files['opencode/opencode.db'] = OPENCODE;
  return files;
};
const talkRows = () => {
  const common = (id, provider, externalId, part = 0.92) => ({ id, provider, externalId, title: 'Made up', state: 'idle', updatedAtMs: START, reference: `asb:1/made-up/${externalId}`, ...(chance(part) && { chat: true }), ...(chance(0.05) && { archived: true }), ...(chance(0.04) && { remoteCache: true }) });
  const hiddenFile = (name, file) => chance(0.92) ? { [name]: `<folder>/${file}` } : {};
  const card = () => ({ ...(chance(0.4) && { nextStep: nextStep(true) }), ...(chance(0.12) && { realQuestion: true }) });
  const member = (id, provider) => ({ ...common(id, provider, 'two', 0.8), machineId: '0123456789abcdef', surface: 'app', remote: true, ...(chance(0.85) && { canMessage: true }), ...(chance(0.7) && { canAttach: true }),
    hidden: { memberPhoneChat: chance(0.8), memberPhoneMessage: chance(0.8), memberBoardChat: chance(0.7), offlineMember: chance(0.15), memberRequests: chance(0.3) ? [nextStep(true)] : [
      ...(chance(0.6) ? [{ kind: 'approval', requestId: 'c'.repeat(32), approval: APPROVAL, createdAtMs: START }] : []), ...(chance(0.6) ? [{ kind: 'question', requestId: 'd'.repeat(32), questions: QUESTIONS, createdAtMs: START }] : [])] } });
  return [
    { ...common('claude', 'claude-desktop-code', 'claude-one'), surface: pick(['app', 'app', 'cli', '']), sourceId: pick(['work', 'work', 'other']), hidden: { cliSessionIds: chance(0.92) ? [UUIDS[0], SESSION] : [], ...card() } },
    { ...common('agy', 'antigravity', CONVERSATION), ...(chance(0.12) && { questionPending: true }), ...(chance(0.3) && { questionUnavailable: 'No answer form.' }), ...(chance(0.04) && { isSubagent: true }), hidden: hiddenFile('agyTranscriptPath', AGY_FILE) },
    { ...common('codex', 'codex', THREAD), hidden: hiddenFile('sourceDir', 'codex') }, { ...common('open code/é', 'opencode', 'ses_one'), hidden: hiddenFile('sourceDir', 'opencode') },
    { ...common('pi', 'pi', 'pi-one'), hidden: hiddenFile('piSessionFile', 'pi/session.jsonl') }, { ...common('mcode', 'mcode', 'mcode-one'), hidden: hiddenFile('mcodeHistoryFile', 'mcode/messages.jsonl') },
    member(MEMBER, pick(['codex', 'claude-desktop-code'])), member(OTHER, pick(['antigravity', 'claude-desktop-code', 'mcode'])),
  ].filter(() => chance(0.96));
};
const talkBoard = () => ({ providers: [], threads: talkRows(), refreshIntervalMs: 5000, messages: [], pinnedOrder: [], persistentUnread: false, sourcesRevision: HEX });
const OLD_LINE = '[Sent from the connector account Work (ChatGPT) through ASB. It is an AI account, not the owner.]';
const TEXTS = ['Hello.', 'Hello.', 'Hello é \ud83d\ude00', 'a\r\nb\rc\td', ' cut \n', '', '   ', 'bell\u0007', 'del\u007f', '\ud83d', 'half \ud83d end', '<long 4000>', '<long 4001>', '<long 12000>', '<long 12001>', '<lines 60>', '<lines 61>',
  'word '.repeat(20), `${'x'.repeat(57)} and more words`, `${'x'.repeat(56)} \t and more words`, `${'x'.repeat(50)} and-a-long-word-at-the-cut`, 'y'.repeat(61), 'z'.repeat(60), `${'\ud83d\ude00 '.repeat(29)}tail tail`, `one  two\n\nthree ${'w'.repeat(60)}`,
  `${OLD_LINE}\nHello.`, `${OLD_LINE} and ${OLD_LINE} more\nHello.`, `Hello.\n${OLD_LINE}`, '[Sent from the connector account  through ASB. It is an AI account, not the owner.]\nx', '[Sent from the connector account through ASB. It is an AI account, not the owner.]\nx', OLD_LINE];
const MESSAGE_IDS = ['a', 'b', 'c', 'd'].map((digit) => digit.repeat(32));
const messageBody = () => {
  const body = { messageId: pick(MESSAGE_IDS), text: pick(TEXTS) };
  if (chance(0.3)) body.files = pick([['<file 0>'], ['<file 0>'], ['<file 0>'], ['<file 1>', '<file 0>'], ['<file 0>', '<file 0>'], [], ['x'], ['f'.repeat(32)], [1], numbers(5).map((digit) => String(digit).repeat(32)), 'x']);
  return body;
};
const ANSWERS = [[{ selected: ['One'] }], [{ selected: ['Two é'] }], [{ selected: [], other: 'Made up\tand\nmore' }], [{ selected: ['One'], other: 'x' }], [{ selected: [] }], [{ selected: ['Three'] }], [], [{ selected: ['One'] }, { selected: ['One'] }]];
const NEXT_ANSWERS = [[{ selected: ['Go on'] }], [{ selected: ['Go on'] }], [{ selected: ['Go on'], other: null }], [{ selected: [], other: ' typed é \n' }], [{ selected: [], other: 'x'.repeat(4000) }], [{ selected: [], other: 'x'.repeat(4001) }], [{ selected: [], other: '\ud83d' }], [{ selected: [], other: 'a\u0007' }],
  [{ selected: ['Go on'], other: 'x' }], [{ selected: ['Go on', 'Go on'] }], [{ selected: [1] }], [{ selected: ['x'] }], [{ selected: [], other: 5 }], [{ selected: [], other: '  ' }], [{ selected: 'Go on' }], [{ other: 'x' }], [{ selected: ['Go on'], extra: 1 }], [null], { selected: ['Go on'] }];
const REQUEST_IDS = ['<request 0>', '<request 0>', '<request 0>', '<request 1>', 'b'.repeat(32), 'c'.repeat(32), 'd'.repeat(32), '0'.repeat(32)];
const answerBody = () => pick([() => ({ requestId: pick(REQUEST_IDS), answers: pick(ANSWERS) }), () => ({ requestId: 'b'.repeat(32), answers: pick(NEXT_ANSWERS) }), () => ({ requestId: pick(REQUEST_IDS), decision: pick(['allow', 'allow', 'deny', 'allow_always', 'x']), ...(chance(0.3) && { note: pick(['Not now.', '', 'a\u0007']) }) })])();
const mutate = (body) => chance(0.9) ? JSON.stringify(body) : bodyOf([body]);
const TALKERS = ['claude', 'claude', 'agy', 'agy', 'codex', 'open code/é', 'pi', 'mcode', MEMBER, MEMBER, OTHER, 'gone', 'm:0123456789abcdef:gone'];
const talkPath = (action, id = pick(TALKERS)) => `/api/threads/${chance(0.02) ? '%E0%A4%A' : encodeURIComponent(id)}/${action}`;
const deviceHeaders = () => pick([[], [], [['x-asb-phone-device-id', DEVICE], ['x-asb-phone-device-name', 'Pixel%20%C3%A9']], [['x-asb-phone-device-id', DEVICE], ['x-asb-phone-device-name', 'Pixel%20%C3%A9']], [['x-asb-phone-device-id', 'b1b2c3d4e5f6'], ['x-asb-phone-device-name', 'Claude%20connector%20(work)']],
  [['x-asb-phone-device-id', 'b1b2c3d4e5f6'], ['x-asb-phone-device-name', 'Claude%20connector']], [['x-asb-phone-device-id', 'bad id'], ['x-asb-phone-device-name', '%E0%A4%A']], [['x-asb-phone-device-id', '']], [['x-asb-phone-device-id', DEVICE], ['x-asb-phone-device-name', '']], [['x-asb-phone-device-id', DEVICE], ['x-asb-phone-device-name', encodeURIComponent('\ud83d\ude00'.repeat(300))]]]);
const post = (path, body, more = deviceHeaders()) => ({ method: 'POST', path, headers: [['host', '127.0.0.1:<port>'], ['origin', 'http://127.0.0.1:<port>'], ['x-asb-source-token', TOKEN], ...more], body });
const get = (path, more = []) => ({ method: 'GET', path, headers: [['host', '127.0.0.1:<port>'], ...more] });
const SESSIONS = [['claude', SESSION], ['claude', SESSION], ['antigravity', CONVERSATION], ['antigravity', CONVERSATION], ['codex', THREAD], ['opencode', 'ses_one'], ['mcode', 'mcode-one'], ['mcode', 'mcode-one']];
const waitBody = () => { const [provider, sessionKey] = pick(SESSIONS); return { provider, sessionKey, ...(chance(0.5) ? { question: { questions: QUESTIONS } } : { approval: { ...APPROVAL, ...(['antigravity', 'opencode'].includes(provider) && chance(0.5) && { allowAlwaysLabel: 'Always' }) } }) }; };
const chatQuery = () => chance(0.35) ? '' : query([['limit', ['1', '5', '30', '31', '0', '05', '', 'x']], ['tools', ['1', '1', '0', '']], ['before', ['<older>', '<older>', '<older>', 'bad', '\n', '']], ['extra', ['1']]].map(([name, values]) => [name, values]).filter(([name]) => name !== 'extra' || chance(0.1)), 0.45).replace(encodeURIComponent('<older>'), '<older>');
// The message that comes next with the file of an upload.
const followers = [];
const talkRequest = () => pick([
  ...Array(8).fill(() => post(talkPath('message'), mutate(messageBody()))), ...Array(5).fill(() => post(talkPath('answer'), mutate(answerBody()))), ...Array(3).fill(() => post('/api/agent/wait', JSON.stringify(waitBody()), [])),
  ...Array(5).fill(() => get(`${talkPath('chat')}${chatQuery()}`, [...(chance(0.4) ? [['if-none-match', '<etag>']] : []), ...deviceHeaders()])), () => get('/api/dashboard?text=1', deviceHeaders()),
  ...Array(2).fill(() => { const headers = deviceHeaders(), step = post('/api/files', pick(['Made-up file.', 'x', '']), headers.filter(([name]) => name.endsWith('id')));
    if (chance(0.7)) followers.push(['request', post(talkPath('message'), JSON.stringify({ messageId: pick(MESSAGE_IDS), text: pick(TEXTS), files: ['<file 0>'] }), headers)]); step.headers.push(...pick([[['x-asb-file-name', 'made%20up.txt']], [['x-asb-file-name', 'made%20up.txt']], [['x-asb-file-name', '..%2F%C3%A9.exe']], [], [['x-asb-file-name', '%E0%A4%A']]])); return step; }),
  () => post('/api/relay/receipt', JSON.stringify({ drop: pick(['<message 0>', '<message 0>', '<message 1>', UUIDS[0]]), reason: pick(['expired-in-mailbox', 'half \ud83d']) }), [])])();
// One request for the same row waits in a service, and another one comes.
const heldPair = () => {
  const id = pick(TALKERS.slice(0, 11)), headers = deviceHeaders();
  if (chance(0.4)) { const answers = answerBody(); return ['held', pick(['typed', 'typed', 'deliver', 'bind', 'answerMember']), post(talkPath('answer', id), JSON.stringify(answers), headers), post(talkPath('answer', id), JSON.stringify(chance(0.7) ? answers : answerBody()), headers)]; }
  const body = messageBody();
  return ['held', pick(['deliver', 'bind', 'sendPhoneMessage']), post(talkPath('message', id), JSON.stringify(body), headers), post(talkPath('message', id), JSON.stringify(chance(0.6) ? body : messageBody()), chance(0.8) ? headers : deviceHeaders())];
};
const errorReply = (status, error) => ({ status, body: { error } });
const chatReply = { api: 1, threadId: 'one', turns: [{ role: 'user', text: 'Made up \ud83d\ude00', atMs: 1, cut: false }], more: true, older: 'made-up.cursor' };
const REPLIES = {
  bind: [{ ok: false, code: 'not-live' }, { ok: false, code: 'ambiguous-source' }, { ok: false, code: 'wake-refused', message: 'Made-up limit.' }, { ok: false, code: 'wake-refused' }, { ok: false, code: 'target-unavailable' }],
  deliver: [{ outcome: 'unknown' }, ...['native-unavailable', 'target-unavailable', 'target-changed', 'too-large', 'relay-unavailable', 'rate-limited', 'binding-expired'].map((reason) => ({ outcome: 'not-sent', reason }))],
  typed: ['failed', 'closed', 'no-form', 'unknown'],
  sendPhoneMessage: [{ status: 200, body: { sent: false } }, { status: 200, body: { sent: true, extra: 1 } }, errorReply(409, 'This message is being sent.'), errorReply(409, 'Open the session on the PC to send a message.'), errorReply(429, 'Too many messages. Try again in a minute.'), errorReply(507, 'The phone files folder is full.'),
    errorReply(400, 'A file is missing. Attach it again.'), errorReply(404, 'Route is not available.'), errorReply(408, 'The upload took too long.'), errorReply(413, 'Request body too large.'), errorReply(409, 'Some new text.'), errorReply(418, 'Made up.'), errorReply(502, 'x'), { status: 409, body: null }],
  answerMember: [errorReply(409, 'This question is closed.'), errorReply(503, 'Cannot save the answer on the session machine.')],
  fetchMember: [errorReply(404, 'Route is not available.'), errorReply(404, 'No chat for this session.'), errorReply(400, 'Invalid chat cursor.'), errorReply(400, 'x'), errorReply(500, 'x'), { status: 200, body: { ...chatReply, more: 'x' } }, { status: 200, body: null }, { status: 200, body: { api: 1, threadId: 'one', turns: [], more: false } }],
};
const makeReplies = () => Object.fromEntries(Object.entries(REPLIES).filter(() => chance(0.35)).map(([name, values]) => [name, pick(values)]));
const TALK_FAULTS = { deliver: [0, 400, 401, 404, 500], bind: [0], typed: [0], fetchMember: [0], load: [0], readSources: [0] };
const talkPlan = () => Object.fromEntries(Object.entries(TALK_FAULTS).filter(([name]) => chance(name === 'load' ? 0.01 : 0.05)).map(([name, statuses]) => [name, { status: pick(statuses), message: 'Made-up fault', expose: false, suggestion: '' }]));
const talkStep = () => {
  if (chance(0.72)) return ['request', talkRequest()];
  const device = pick([{ id: DEVICE, name: 'Pixel é' }, { id: 'b1b2c3d4e5f6', name: 'Claude connector (work)' }]);
  const message = messageBody();
  return pick([heldPair, heldPair, () => ['clock', pick([1000, 30_000, 60_000, 599_000, 600_000, 3_600_000, 3_780_000, 86_400_000, -5000])], () => ['replies', makeReplies()], () => ['replies', makeReplies()], () => ['replies', {}], () => ['plan', talkPlan()], () => ['plan', {}], () => ['board', talkBoard()],
    () => { const name = pick(Object.keys(TRANSCRIPTS)); return ['add', name, TRANSCRIPTS[name](40 + int(19))]; }, () => ['cut', pick(Object.keys(TRANSCRIPTS))], () => ['answerLocal', pick(TALKERS), JSON.stringify(answerBody()), pick([null, device])],
    () => ['chatMember', pick(TALKERS), pick([{}, { tools: true }, { limit: 5 }, { limit: 5, before: '<older>' }, { before: 'bad' }])], () => ['messageMember', pick(TALKERS), JSON.stringify(message), device, message.files && chance(0.7) ? DEVICE : null, chance(0.3)]])();
};

// The texts of the made-up files. A case has only their places here.
const contents = [];
async function makeRun(index, isTalk) {
  const own = (part) => chance(part);
  const setup = { token: own(0.92) ? TOKEN : '', service: own(0.2), has: ['stop', 'machines', 'rows', 'sources', 'phone', 'hooks', 'group', 'relay', 'bridge', 'messages', 'usage', 'backup', 'agent', 'questions', 'watchAgy'].filter(() => chance(0.93)),
    plan: makePlan(), board: makeBoard(), palette: pick([null, null, null, JSON.stringify(PALETTES[1]), '{bad', JSON.stringify({ ...PALETTES[0], mode: 'x' })]), hasPaletteFile: own(0.9),
    answer: own(0.75), approve: own(0.75), message: own(0.7), paired: own(0.8), seen: own(0.6), memberReady: own(0.3), denied: ['answer', 'approve', 'message'].filter(() => chance(0.2)), other: own(0.6), inbox: own(0.6), limit: pick([200, 64 * 1024 * 1024]) };
  if (isTalk) {
    const on = () => own(0.94);
    Object.assign(setup, { isTalk, token: TOKEN, service: false, has: ['phone', 'group', 'relay', 'questions', 'bind', 'typed', 'watchAgy'].filter(on), plan: {}, board: talkBoard(), palette: null, hasPaletteFile: false, answer: on(), approve: on(), message: on(), sendText: on(), running: on(), paired: true, seen: true,
      older: own(0.7), tools: own(0.7), denied: ['answer', 'approve', 'message'].filter(() => chance(0.06)), inbox: false, files: makeFiles(), limit: 200 });
  }
  // The backups are a part of the usage service.
  if (!setup.has.includes('usage')) setup.has = setup.has.filter((name) => name !== 'backup');
  const root = path.join(folder, String(index)), paletteFile = path.join(root, 'palette', 'palette.json');
  fs.mkdirSync(path.join(root, 'palette'), { recursive: true });
  if (setup.palette) fs.writeFileSync(paletteFile, setup.palette);
  const env = { HOME: root, XDG_CONFIG_HOME: path.join(root, 'config'), XDG_STATE_HOME: path.join(root, 'state') };
  if (setup.inbox) {
    fs.mkdirSync(path.join(root, 'config', 'asb'), { recursive: true });
    fs.writeFileSync(path.join(root, 'config', 'asb', 'connector.json'), JSON.stringify({ schema: 2, connectors: { work: { app: 'chatgpt', title: 'Work é', secret: 'made-up', deviceId: 'made-up' } } }));
  }
  const real = (text) => text.replaceAll('<folder>', root);
  const lines = (name, from, to) => numbers(to - from).map((index) => TRANSCRIPTS[name](from + index)).join('');
  for (const [name, content] of Object.entries(setup.files ?? {})) {
    const file = path.join(root, name);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    if (typeof content === 'string') { const database = new DatabaseSync(file); database.exec(real(content)); database.close(); }
    else fs.writeFileSync(file, lines(name, ...content));
  }
  if (setup.files) setup.files = Object.fromEntries(Object.entries(setup.files).map(([name, content]) => {
    const text = typeof content === 'string' ? content : lines(name, ...content);
    if (!contents.includes(text)) contents.push(text);
    return [name, contents.indexOf(text)];
  }));
  warnings = 0;
  let calls = [], mono = 0, skew = 0, order = 0, etag = '"none"', board = setup.board;
  let { plan } = setup, replies = {}, older = 'none';
  const gates = new Map(), asked = [], messages = [], uploads = [];
  const timers = new Set(), ids = [], tags = new Set();
  const now = () => START + mono + skew;
  // A call of a service: its name and what it got.
  const call = async (name, args, value) => {
    calls.push([name, ...args]);
    const fault = plan[name], reply = replies[name], gate = gates.get(name);
    if (gate) await gate;
    if (fault) throw Object.assign(new Error(fault.message), fault.status ? { statusCode: fault.status } : {}, fault.expose ? { expose: true } : {}, fault.suggestion ? { suggestion: fault.suggestion } : {});
    return structuredClone(reply ?? value);
  };
  const has = (name, value) => setup.has.includes(name) ? value : null;
  const store = has('questions', createClaudeQuestions({ now }));
  const mark = (name, note) => async (row, ...args) => { await call('mark', [row.id, ...note(args)]); row.marked = name; };
  const status = () => ({ enabled: true, port: 4630, devices: [] });
  const agent = (name) => has('agent', async (body, dashboard) => call(name, [body, dashboard.threads.length], { apiVersion: 1, ok: true, name }));
  const rowsOf = (list) => list.map(({ hidden = {}, ...fields }) => {
    const row = structuredClone(fields);
    const hide = (symbol, value) => { if (value !== undefined) Object.defineProperty(row, symbol, { value }); };
    hide(QUESTION_TEXT, hidden.questionText); hide(NEXT_STEP, hidden.nextStep); hide(REAL_QUESTION, hidden.realQuestion); hide(CLI_SESSION_IDS, hidden.cliSessionIds);
    hide(AGY_TRANSCRIPT_PATH, hidden.agyTranscriptPath && real(hidden.agyTranscriptPath)); hide(PI_SESSION_FILE, hidden.piSessionFile && real(hidden.piSessionFile)); hide(MCODE_HISTORY_FILE, hidden.mcodeHistoryFile && real(hidden.mcodeHistoryFile));
    hide(SOURCE_DIR, hidden.sourceDir && real(hidden.sourceDir)); hide(MEMBER_BOARD_CHAT, hidden.memberBoardChat); hide(OFFLINE_MEMBER, hidden.offlineMember);
    hide(MEMBER_PHONE_CHAT, hidden.memberPhoneChat); hide(MEMBER_PHONE_MESSAGE, hidden.memberPhoneMessage);
    const keys = hidden.cliSessionIds ? hidden.cliSessionIds.map((id) => ['claude', id]) : [[row.provider, row.externalId]];
    const open = (kind) => keys.map(([provider, key]) => store?.forSession(provider, key, kind)).find(Boolean);
    Object.defineProperty(row, CLAUDE_QUESTION, { get: () => {
      if (row.remote) return hidden.memberRequests;
      const approval = open('approval'), question = open('question');
      return [...(approval ? [{ kind: 'approval', requestId: approval.requestId, approval: approval.approval, createdAtMs: approval.createdAtMs }] : []),
        ...(question ? [{ kind: 'question', requestId: question.requestId, questions: question.questions, createdAtMs: question.createdAtMs }] : [])];
    } });
    return row;
  });
  const usage = has('usage', { report: (period) => call('usage', [period], { period, nowMs: now(), hours: [1, 2] }), exportAll: () => call('exportAll', [], { format: 'asb-usage-export', version: 1, exportedAtMs: 5, machines: [] }),
    importAll: (body) => call('importAll', [body], { machines: [] }) });
  const backup = has('backup', { status: () => call('backupStatus', [], { enabled: true }), saveSettings: (body) => call('backupSettings', [body], { enabled: false }), runNow: () => call('backupNow', [], { made: {} }) });
  const files = createPhoneFiles({ dir: path.join(root, 'phone-files'), now });
  const typed = async (row, content, at) => ({ done: true, failed: false, closed: null, 'no-form': 'no-form', unknown: MCODE_UNKNOWN })[await call('typed', [row.id, content, at], 'done')];
  const typeItems = has('typed', (row, questions, items, at) => typed(row, [questions.map((question) => [question.question, question.options.map(({ label }) => label), question.multiSelect]), items.map(({ selected, other }) => [selected, other ?? null])], at));
  const typeDecision = has('typed', (row, approval, decision, at) => typed(row, [approval.title, approval.display.map(({ label, text }) => [label, text]), decision], at));
  const talkOptions = isTalk ? {
    homeDir: root, sendTextReady: () => setup.sendText, scannedMachineId: () => 'fedcba9876543210', answerAgy: typeItems, answerMcode: typeItems, approveAgy: typeDecision, approveMcode: typeDecision,
    bindMemberTarget: has('bind', async (request) => { ids.push(request.msgId); messages.unshift(request.msgId); return { binding: { msgId: request.msgId }, ...await call('bind', [request.reference ?? '', request.msgId, request.remainingMs], { ok: true }) }; }),
    readSources: () => call('readSources', [], [{ id: 'work', projectsDir: path.join(root, 'projects') }]),
  } : {};
  const server = createAsbServer({
    sourceToken: setup.token, serviceMode: setup.service, now, env, platform: 'linux', appVersion: '1.26.0', rootDir: '/made-up/asb', sourcesPath: '/made-up/sources.json', maxUsageImportBytes: setup.limit,
    palettePath: setup.hasPaletteFile ? paletteFile : '', dashboardWatchPaths: [], dashboardWatchDebounceMs: 250,
    dashboardSetTimeout(callback, wait) { const timer = { callback, at: mono + Math.max(1, Math.trunc(wait)), order: order += 1, unref() {} }; timers.add(timer); return timer; },
    dashboardClearTimeout: (timer) => timers.delete(timer),
    loadDashboard: async () => { await call('load', []); return { generatedAtMs: now(), ...structuredClone({ ...board, threads: [] }), threads: rowsOf(board.threads) }; },
    readSourcesRevision: () => call('revision', [], HEX),
    onStop: has('stop', () => calls.push(['stop'])), panelMachines: has('machines', () => call('machines', [], [{ machineId: 'alpha', name: 'Alpha é', self: true, online: true }, { machineId: 'bravo', name: 'Bravo', self: false, online: false }])),
    markUnreadThread: has('rows', mark('unread', () => ['unread'])), markReadThread: has('rows', mark('read', () => ['read'])), discardThread: has('rows', mark('discard', ([on, next]) => ['discard', on, next])),
    drawerThread: has('rows', mark('drawer', ([on, until, at]) => ['drawer', on ? until : null, at])), muteThread: has('rows', mark('mute', ([on, until, at]) => ['mute', on ? until : null, at])),
    pinThread: has('rows', (row, action, body) => call('pin', [row.id, action === 'move-pin' ? body.direction ?? body.placement : action, body.targetId ?? null], [row.id, 'two'])),
    setUnreadSettings: has('rows', (value, dashboard) => call('setUnread', [value, dashboard.threads.length])),
    openThread: (row, token, via) => { const raise = { one: { app: 'one.desktop' }, claude: { window: { pid: 5 } }, resume: { window: { pid: 5, title: 'Made up' } } }[row.id];
      return call('open', [row.id, token ?? '', via ?? null], { opened: true, method: 'made-up', ...(raise ? { raise } : {}) }); },
    listSources: has('sources', (dashboard) => call('list', [dashboard.threads.length], { revision: HEX, sources: [] })), updateSource: has('sources', (source, revision) => call('update', [source, revision ?? null], 'c'.repeat(64))),
    removeSource: has('sources', (id, revision) => call('remove', [id, revision ?? null], 'c'.repeat(64))), readSources: () => call('readSources', [], [{ id: 'codex' }]),
    phoneGateway: has('phone', { status: () => call('phoneStatus', [], status()), updateSettings: (body) => call('phoneSettings', [body], status()), updateDevicePermissions: (id, body) => call('phoneRights', [id, body], status()),
      revokeDevice: (id) => call('phoneRevoke', [id], status()), createPairing: () => call('phonePairing', [], { uri: 'asb://pair', expiresAtMs: 5 }), files: { ...files, status: async () => ({ count: 0, bytes: 0 }), deleteAll: async () => ({ count: 0, bytes: 0 }) },
      deviceDenial: (id, right) => id === DEVICE && setup.denied.includes(right) ? 'Not for this phone.' : null }),
    claudeHookStatus: has('hooks', () => call('claudeHook', [], [{ dir: '/made-up', state: 'installed' }])), codexHookStatus: has('hooks', () => call('codexHook', [], [])),
    machineGroup: has('group', { status: () => call('groupStatus', [], { groupId: 'x', members: [{ machineId: 'alpha', isSelf: true }, ...(setup.other ? [{ machineId: 'bravo', isSelf: false }] : [])] }), invite: () => call('invite', [], { link: 'asb://join' }),
      join: ({ link, name }) => call('join', [link, name], { joined: true }), remove: (id) => call('removeMember', [id], { members: [] }), leave: () => call('leave', [], { left: true }), setSettings: (body) => call('groupSettings', [body], { members: [] }),
      update: (id) => call('updateMember', [id], { started: true }), memberPhoneReady: (kind, recent) => { calls.push(['memberReady', kind, recent]); return setup.memberReady; },
      chatOlder: () => setup.older, phoneTools: () => setup.tools, fetchMember: (id, path, { timeoutMs, maxBytes }) => { if (timeoutMs !== 10_000 || maxBytes !== 256 * 1024) throw new Error('limits'); return call('fetchMember', [id, path], { status: 200, body: chatReply }); },
      answerMember: (row, body, device) => call('answerMember', [row.id, JSON.stringify(body), device ? JSON.stringify(device) : null], { status: 200, body: { answered: true } }),
      sendPhoneMessage: (row, body, device, files, board) => call('sendPhoneMessage', [row.id, JSON.stringify(body), JSON.stringify(device), (files ?? []).map((file) => [file.name, file.size]), board], { status: 200, body: { sent: true } }) }),
    machineRelay: has('relay', { homes: (sources) => call('homes', [sources.map((source) => source.id)], { homes: [] }), remotePeers: () => ({ peers: [] }), sendReceipt: (body, onDrop) => { if (body.drop) onDrop(body.drop, body.reason); return call('receipt', [isTalk ? JSON.stringify(body) : body], { status: 202, body: { received: true } }); },
      running: () => setup.running, deliverBoundPhone: async (binding, sender, message, input) => { try { return await call('deliver', [binding.msgId, JSON.stringify(sender), JSON.stringify(message), JSON.stringify(input)], { outcome: 'submitted' }); } catch (error) { throw Object.assign(error, { status: error.statusCode }); } },
      send: (body) => call('send', [body], { status: 409, body: { error: 'Made up.' } }), status: () => ({ state: 'running' }) }),
    bridgeCoverage: has('bridge', { status: ({ force }) => call('bridgeStatus', [force], { api: 1 }), install: (body) => call('bridgeInstall', [body], { status: 202, body: { ok: true } }) }),
    activityMessages: has('messages', { report: (period, options) => call('report', [period, options?.text !== false], { period, nowMs: now(), rows: ['é'] }),
      thread: (period, filter) => call('thread', [period, { limit: 60, ...filter }], filter.from === 5 ? null : { period, messages: [] }) }),
    activityUsage: usage && { ...usage, ...(backup && { backup }) },
    resolveSession: agent('resolveSession'), openSessionForAgent: agent('openSession'), resolveBound: agent('resolveBound'), listReferences: agent('listReferences'), sendMember: agent('sendMember'),
    claudeQuestions: store, answerEnabled: () => setup.answer, approveEnabled: () => setup.approve, messageReady: () => setup.message, phonePaired: () => call('phonePaired', [], setup.paired), phoneSeenWithin: (ms) => call('phoneSeen', [ms], setup.seen),
    watchAgy: has('watchAgy', (id, key, approval) => { ids.push(id); calls.push(['watchAgy', id, key, approval]); if (isTalk) store.setOnScreen(id, true); return () => calls.push(['watchEnd', id]); }), claudeQuestionTickMs: 2 ** 31 - 1, ...talkOptions,
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address(), streams = [], steps = [];
  const hidden = (text) => {
    let result = (isTalk ? text.replaceAll(root, '<folder>') : text).replaceAll(`127.0.0.1:${port}`, '127.0.0.1:<port>').replaceAll(`\\"pid\\":${process.pid}`, '\\"pid\\":0');
    ids.forEach((id, place) => { result = result.replaceAll(id, `<id ${place}>`); });
    // The ID of a request is a random one, and so is the tag of a list that has it.
    tags.forEach((tag) => { result = result.replaceAll(tag, '<tag>'); });
    return result;
  };
  // The places of a body: the last IDs, and the long texts.
  const PLACES = { request: asked, message: messages, file: uploads };
  const fill = (text) => text.replace(/<(request|message|file) (\d)>/g, (_, name, place) => PLACES[name][place] ?? 'e'.repeat(32)).replace(/<long (\d+)>/, (_, length) => '\ud83e\ude81'.repeat(length)).replace(/<lines (\d+)>/, (_, length) => Array(Number(length)).fill('x').join('\\n'));
  const settle = async () => { for (let round = 0; round < 8; round += 1) await turn(); };
  const send = (step) => new Promise((resolve, reject) => {
    const place = (text) => text.replaceAll('<port>', port).replaceAll('<etag>', etag).replaceAll('<older>', encodeURIComponent(older));
    let body = step.body === undefined ? undefined : isTalk ? fill(step.body) : step.body.replaceAll('"<port>"', port);
    if (step.size) body = `{"x":"${'x'.repeat(step.size)}"}`;
    const head = [`${step.method} ${place(step.path)} HTTP/1.1`, ...step.headers.map(([name, value]) => `${name}: ${place(value)}`), ...(body === undefined ? [] : [`content-length: ${Buffer.byteLength(body)}`]), 'connection: close', '', ''].join('\r\n');
    const socket = net.connect(port, '127.0.0.1'), chunks = [];
    socket.on('data', (chunk) => chunks.push(chunk));
    socket.on('error', (error) => { if (error.code !== 'ECONNRESET' && error.code !== 'EPIPE') reject(error); });
    socket.on('close', () => {
      const data = Buffer.concat(chunks), end = data.indexOf('\r\n\r\n');
      const [status, headers] = headOf(data.subarray(0, end).toString('latin1'));
      let rest = data.subarray(end + 4), content = headers['transfer-encoding'] ? Buffer.alloc(0) : rest;
      while (headers['transfer-encoding'] && rest.length) {
        const line = rest.indexOf('\r\n'), size = parseInt(rest.subarray(0, line).toString(), 16);
        content = Buffer.concat([content, rest.subarray(line + 2, line + 2 + size)]);
        rest = size ? rest.subarray(line + 4 + size) : Buffer.alloc(0);
      }
      if (headers['content-encoding'] === 'gzip') content = gunzipSync(content);
      if (headers.etag) etag = headers.etag;
      const text = content.toString(), id = text.match(/"requestId":"([0-9a-f]{32})"\}$/)?.[1];
      if (id && step.path.startsWith('/api/agent/') && !ids.includes(id)) ids.push(id);
      if (id && isTalk) asked.unshift(id);
      const upload = text.match(/^\{"fileId":"([0-9a-f]{32})"/)?.[1];
      if (upload) { ids.push(upload); uploads.unshift(upload); }
      // The tag and the cursors of a chat have the inode and the times of its file.
      if (step.path.includes('/chat')) seeOlder(text);
      if (step.path.includes('/chat') && headers.etag) tags.add(headers.etag.slice(3, 25));
      else if (headers.etag && ids.some((id) => text.includes(id))) tags.add(headers.etag.slice(1, -1));
      resolve([status, headers, text]);
    });
    socket.write(head + (body ?? ''));
  });
  const seeOlder = (text) => {
    const found = text.match(/"older":"([^"]+)"/)?.[1];
    if (found && found !== chatReply.older) { older = found; tags.add(found); }
  };
  const memberReply = async (work) => { try { const reply = await work(); if (!reply) return null; const text = JSON.stringify(reply.body); seeOlder(text); return [reply.status, text]; } catch { return 'error'; } };
  const actions = {
    request: send,
    async held(name, first, second) {
      let open, isSecondDone = false, isFirstDone = false;
      gates.set(name, new Promise((resolve) => { open = resolve; }));
      const seen = () => calls.filter(([service]) => service === name).length;
      const one = send(first).finally(() => { isFirstDone = true; });
      while (!isFirstDone && !seen()) await delay(1);
      const before = seen(), two = send(second).finally(() => { isSecondDone = true; });
      while (!isSecondDone && seen() === before) await delay(1);
      gates.delete(name);
      open();
      return Promise.all([one, two]);
    },
    replies: async (value) => { replies = value; },
    async add(name, text) { fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true }); fs.appendFileSync(path.join(root, name), text); },
    async cut(name) { if (fs.existsSync(path.join(root, name))) fs.truncateSync(path.join(root, name), 200); },
    answerLocal: (id, body, device) => memberReply(() => server.answerLocalThread?.(id, JSON.parse(fill(body)), device)),
    chatMember: (id, options) => memberReply(() => server.chatMember(id, { ...options, ...(options.before && { before: options.before.replace('<older>', older) }) })),
    messageMember: (id, body, device, fileDevice, board) => memberReply(() => server.messageMember(id, JSON.parse(fill(body)), device, fileDevice, board)),
    async connect(ui) {
      const stream = { events: [], text: '', head: '' };
      stream.socket = net.connect(port, '127.0.0.1');
      stream.socket.on('error', () => {});
      stream.socket.on('data', (chunk) => {
        if (!stream.head.includes('\r\n\r\n')) stream.head += chunk;
        // The server writes an event in some parts, so without the lines of the chunks: a length and an empty end. No data of an event has a line break.
        stream.text = (stream.text + chunk).replace(/^[0-9a-f]+\r\n/gm, '').replaceAll('\r\n', '');
        for (let end; (end = stream.text.indexOf('\n\n')) >= 0; stream.text = stream.text.slice(end + 2)) {
          const at = stream.text.slice(0, end).indexOf('event: ');
          if (at >= 0) stream.events.push(stream.text.slice(at + 7, end));
        }
      });
      stream.socket.write(`GET /api/events${ui ? `?ui=${ui}` : ''} HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\n\r\n`);
      streams.push(stream);
      while (!stream.events.length) await delay(1);
      // The first stream of a window starts the watch of the connector inbox. Its first scan reads files and always sends an event.
      stream.isWindow = stream.events[0].includes('"uiClient":true');
      const isFirst = stream.isWindow && streams.filter((open) => open.isWindow).length === 1;
      while (isFirst && !stream.events.some((event) => event.includes('connector-inbox'))) await delay(1);
      await delay(20);
      return headOf(stream.head.split('\r\n\r\n')[0]);
    },
    async leave(place) { streams.splice(place, 1)[0].socket.destroy(); await delay(20); },
    // The next stream comes at once after the end of one.
    async again(ui, place) { await actions.leave(place); return actions.connect(ui); },
    clock: async (ms) => { skew += ms; },
    board: async (value) => { board = value; },
    plan: async (value) => { plan = value; },
    invalidate: async (hard, dirty) => server.invalidateDashboard('made-up', { hard, dirty }),
    sound: async (file) => server.playBoardSound(file),
    open: async () => [server.boardOpen(), server.hasOpenPhoneRequests()],
  };
  const time = async (wait) => {
    const end = mono + wait;
    for (;;) {
      const due = [...timers].filter((timer) => timer.at <= end).sort((a, b) => a.at - b.at);
      if (!due.length) break;
      if (due[1]?.at === due[0].at) return false;
      timers.delete(due[0]);
      mono = due[0].at;
      due[0].callback();
      await settle();
    }
    mono = end;
    return true;
  };
  const step = async (name, ...args) => {
    calls = [];
    const reply = await actions[name](...args);
    await settle();
    if (!await time(1000)) return false;
    await settle();
    snapshot.broadcastEvent('mark', 0);
    while (streams.some((stream) => !stream.events.includes('mark\ndata: 0'))) await delay(1);
    const events = streams.map((stream) => stream.events.splice(0).filter((event) => event !== 'mark\ndata: 0'));
    const file = name === 'request' && args[0].path === '/api/palette' ? (() => { try { return fs.readFileSync(paletteFile, 'utf8'); } catch (error) { return error.code; } })() : null;
    // The tag of an event reads the machines in a turn of its own. The tag itself shows what it read.
    calls = calls.filter(([service]) => service !== 'machines');
    const result = hidden(JSON.stringify([reply ?? null, calls, events, file]));
    steps.push([name, args, process.env.FULL || result.length <= 60 ? result : digest(result)]);
    return true;
  };
  setup.warnings = warnings;
  // The first scan of a service.
  await settle();
  let isGood = true;
  followers.length = 0;
  const length = isTalk ? 24 + int(8) : 9 + int(5);
  while (isGood && steps.length < length) {
    const next = isTalk ? followers.shift() ?? talkStep() : chance(0.8) ? request({ streams }) : pick([['clock', pick([5000, 10_000, 30_000, 44_000, 46_000, -5000])], ['board', makeBoard()], ['plan', makePlan()], ['plan', {}], ['invalidate', chance(0.5), chance(0.5)], ['sound', pick(['/made-up/done.wav', ''])], ['open'],
      ...(streams.length && !setup.service ? [['leave', int(streams.length)], ['again', pick([...UUIDS, '']), int(streams.length)], ['again', pick(UUIDS), int(streams.length)]] : [])]);
    isGood = await step(...next);
  }
  streams.forEach((stream) => stream.socket.destroy());
  server.closeAllConnections();
  await new Promise((resolve) => server.close(resolve));
  return isGood ? { setup, steps } : null;
}

const runs = [];
for (let index = 0; runs.length < count; index += 1) {
  const run = await makeRun(index, false);
  if (run) runs.push(run);
}
for (let index = 0; runs.length < 1.5 * count; index += 1) {
  const run = await makeRun(`talk-${index}`, true);
  if (run) runs.push(run);
}
console.log(`{"contents":${JSON.stringify(contents)},"cases":[\n${runs.map((run) => JSON.stringify(run)).join(',\n')}\n]}`);
process.exit();
