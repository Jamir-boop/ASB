// Makes opencode-pi.json: the results of the baseline readers of OpenCode and Pi for fixed and random made-up folders (always the same input).
// The Rust test makes the same folders from the input in each case.
// Use: HOME=<empty folder> TZ=UTC ASB_BASELINE=<baseline folder> node make-opencode-pi.mjs [<random cases for each table>] > opencode-pi.json
// A longer check: a larger count or another SEED, then `ASB_OPENCODE_PI=<file> cargo test -p asb-core --test baseline part_opencode_pi`.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { pathToFileURL } from 'node:url';

const baseline = process.env.ASB_BASELINE;
if (!baseline) throw new Error('Set ASB_BASELINE to the baseline folder.');
const count = Number(process.argv[2] ?? 10);
const load = (name) => import(pathToFileURL(path.resolve(baseline, name)));
const { querySqliteJson } = await load('src/codex-data.mjs');
const openCode = await load('src/opencode-data.mjs');
const kitty = await load('src/opencode-kitty.mjs');
const pi = await load('src/pi-data.mjs');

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
const many = (make, times = count) => Array.from({ length: times }, make);
const some = (list, chance = 0.5) => list.filter(() => random() < chance);

const NOW = Date.parse('2026-12-17T12:00:00Z');
const MINUTE = 60_000, HOUR = 60 * MINUTE, DAY = 24 * HOUR;
const temporary = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-make-opencode-pi-'));
process.on('exit', () => fs.rmSync(temporary, { recursive: true, force: true }));
let folders = 0;
const folder = () => { const dir = path.join(temporary, String(folders += 1)); fs.mkdirSync(dir); return dir; };
// Each use of a time is `Number(time || 0)`, so NaN is 0.
const plain = (value) => JSON.parse(JSON.stringify(value, (key, item) => (Number.isNaN(item) ? 0 : item)));
const attempt = async (work) => { try { return await work(); } catch (error) { return { error: error.code ?? 'error' }; } };

// OpenCode: the SQL text of a database, the loads, and for each one the result and the statements.
const SESSION = ['id', 'project_id', 'parent_id', 'slug', 'directory', 'title', 'time_created', 'time_updated', 'time_archived', 'time_suspended', 'time_idle',
  'time_viewed', 'idle_outcome'];
const MESSAGE = ['id', 'session_id', 'type', 'seq', 'time_created', 'time_updated', 'data'];
const PART = ['message_id', 'session_id', 'ordinal', 'type', 'call_id', 'time_created', 'time_updated', 'data'];
const raw = (sql) => ({ sql });
const literal = (value) => value == null ? 'null' : typeof value === 'number' ? String(value) : typeof value === 'object' ? value.sql
  : `'${value.replaceAll("'", "''")}'`;
const table = (name, columns) => `create table ${name} (${columns.map((column) => `${column} ${/^time_|^seq$|^ordinal$/.test(column) ? 'integer' : 'text'}`).join(', ')});`;
const insert = (name, row) => `insert into ${name} (${Object.keys(row).join(', ')}) values (${Object.values(row).map(literal).join(', ')});`;
const json = (value) => (typeof value === 'string' ? value : JSON.stringify(value));

// Each statement is a number in this list, with `<since>` for the start of the background window.
const statementTexts = [];
const statementIndex = (text) => { const index = statementTexts.indexOf(text); return index < 0 ? statementTexts.push(text) - 1 : index; };

async function openCodeCase({ session = [...SESSION, 'model'], message = MESSAGE, part = null, typed = true, sessions = [], messages = [], parts = [], loads = [[NOW, 5000]] }) {
  const known = (columns, row) => Object.fromEntries(Object.entries(row).filter(([key]) => columns.includes(key)));
  let sql = [...(session ? [table('session_v2', session)] : []), ...(message ? [table('session_message', message)] : []),
    ...(part ? [table('session_part', part)] : []), ...(session ? sessions.map((row) => insert('session_v2', known(session, row))) : []),
    ...(message ? messages.map((row) => insert('session_message', known(message, row))) : []),
    ...(part ? parts.map((row) => insert('session_part', known(part, row))) : [])].join('\n');
  // Without a type, SQLite keeps a number as a number.
  if (!typed) sql = sql.replace(/ text\b/g, '');
  const dataDir = folder();
  const database = new DatabaseSync(path.join(dataDir, 'opencode.db'));
  database.exec(sql);
  database.close();
  openCode.invalidateOpenCodeData();
  const results = [];
  let last = '';
  for (const [nowMs, maxCount] of loads) {
    const statements = [];
    const query = (file, text) => { statements.push(statementIndex(text.replaceAll(String(Math.floor(nowMs - DAY)), '<since>'))); return querySqliteJson(file, text); };
    // A message content that is a text and not a list of parts fails the load, because its JSON functions get that text.
    const { provider, threads = [], error } = await attempt(() => openCode.loadOpenCodeDashboard({ dataDir, nowMs, maxCount, query }));
    // Without `threads`, they are the ones of the load before.
    const same = JSON.stringify(plain(threads));
    results.push({ nowMs, maxCount, provider, error, ...(same === last ? {} : { threads: plain(threads) }), statements });
    last = same;
  }
  return { sql, results };
}

const session = (id, extra = {}) => ({ id, directory: '/work/app', title: `Title ${id}`, slug: `slug-${id}`, time_created: NOW - 2 * HOUR,
  time_updated: NOW - HOUR, ...extra });
let sequence = 0;
const message = (session_id, type, data, atMs = NOW - MINUTE) => ({ id: `msg_${sequence += 1}`, session_id, type, seq: sequence, time_created: atMs,
  time_updated: atMs, data: json(data) });
const part = (session_id, data, atMs = NOW - MINUTE, type = 'tool') => ({ message_id: `msg_${sequence += 1}`, session_id, ordinal: sequence, type,
  call_id: 'c', time_created: atMs, time_updated: atMs, data: json(data) });
const shell = (shellID, { status = 'completed', meta = 'running', name = 'shell' } = {}) => ({ type: 'tool', name, state: { status, input: {},
  metadata: { ...(shellID === undefined ? {} : { shellID }), status: meta } } });
const agent = (sessionID, { status = 'completed', meta = 'running', background } = {}) => ({ type: 'tool', name: 'subagent',
  state: { status, input: { ...(background === undefined ? {} : { background }) }, metadata: { sessionID, status: meta } } });
const end = (session_id, shellID, source = 'shell', atMs = NOW - MINUTE) => message(session_id, 'synthetic', { metadata: { source, shellID } }, atMs);

const MODELS = ['', null, 'plain/model', '[1]', '{', '{}', '{"id":"m-1","providerID":"p"}', '{"id":7}', '{"id":""}', ' {"id":"x"}', '{"id":"a\\ud83d"}', '{"id":null}', '{"id":"x"} y'];
const TIMES = [null, 0, 1, -5, NOW - DAY, NOW - DAY - 1, NOW - DAY + 1, NOW - 5 * MINUTE, NOW - MINUTE, NOW, NOW + MINUTE, NOW - 0.5, raw("'soon'"), raw("' 12 '"),
  raw("'0x10'"), raw("x'3530'"), raw("x''"), raw("''")];
const TITLES = [null, '', 'Plain', '  spaces  ', 'emoji 😀 end', "quote ' and \"", '日本語', raw("cast(x'61ff62' as text)"), 'x'.repeat(400)];
const OUTCOMES = [null, '', 'succeeded', 'failed', 'failed', 'interrupted', 'other', 'FAILED'];
const randomSessions = () => {
  const roots = Array.from({ length: int(4) + 1 }, (_, index) => `ses_${index}`);
  const children = roots.flatMap((root) => Array.from({ length: int(3) }, (_, index) => [`${root}_c${index}`, root]));
  const deep = children.slice(0, 2).map(([child]) => [`${child}_d`, child]);
  const extra = (child) => ({ title: pick(TITLES), slug: pick(TITLES), directory: pick([null, '', '/work/x', '/']), model: pick(MODELS), idle_outcome: pick(OUTCOMES),
    time_created: pick(TIMES), time_updated: pick(TIMES), time_idle: pick(TIMES), time_viewed: pick(TIMES), time_suspended: random() < (child ? 0.2 : 0.7) ? null : pick(TIMES),
    time_archived: pick([null, null, 0, NOW]) });
  return [...roots.map((id) => [id, null]), ...children, ...deep].map(([id, parent_id]) => session(id, { parent_id, ...extra(parent_id) }));
};
const randomCase = () => {
  const sessions = randomSessions();
  const ids = [...sessions.map(({ id }) => id), 'ses_gone'];
  const at = () => pick([NOW - MINUTE, NOW - HOUR, NOW - DAY, NOW - DAY - 1, NOW - DAY + 1, NOW + HOUR, NOW - 23 * HOUR, ...(random() < 0.1 ? [raw("'soon'"), null] : [])]);
  const states = { status: ['completed', 'completed', 'completed', 'completed', 'running', undefined], meta: ['running', 'running', 'running', 'running', 'completed', undefined],
    name: ['shell', 'shell', 'shell', 'shell', 'read'] };
  const tool = () => random() < 0.5
    ? shell(pick(['sh_1', 'sh_2', 'sh_3', 4, null, undefined, '😀']), { status: pick(states.status), meta: pick(states.meta), name: pick(states.name) })
    : agent(pick(ids.filter((id) => id.includes('_c'))) ?? 'ses_gone', { status: pick(states.status), meta: pick(states.meta), background: pick([undefined, true, false, 1, 'true']) });
  const broken = (value) => { const text = json(value); return random() < 0.08 ? text.slice(0, int(text.length)) : text; };
  const content = () => pick([Array.from({ length: int(4) }, tool), Array.from({ length: int(3) }, tool), null, [1, null, tool()], ...(random() < 0.05 ? [tool(), 'text "shellID"', ['x', tool()]] : [])]);
  const quota = { type: 'provider.quota', message: 'x' };
  const errors = [undefined, null, 'provider.quota', quota, quota, quota, quota, quota, quota, { type: 'aborted' }, { type: 5 }];
  return {
    sessions,
    session: random() < 0.2 ? SESSION : [...SESSION, 'model'],
    part: pick([null, PART, PART]),
    messages: Array.from({ length: int(20) }, () => random() < 0.25 ? end(pick(ids), pick(['sh_1', 'sh_2', 4]), pick(['shell', 'shell', 'other']), at())
      : message(pick(ids), pick(['assistant', 'assistant', 'assistant', 'user']), broken({ content: content(), error: pick(errors) }), at())),
    parts: Array.from({ length: int(8) }, () => part(pick(ids), broken(tool()), at(), pick(['tool', 'tool', 'text']))),
    loads: [[NOW, 5000], [NOW, 5000], [NOW + pick([1, HOUR - 1, HOUR, HOUR + 1, HOUR + 2, DAY]), 5000], [NOW + pick([0, 2 * DAY]), 5000]],
  };
};
const without = (columns, name) => columns.filter((column) => column !== name);
const openCodeCases = [
  { session: null }, { message: null }, { session: null, message: null },
  ...[...SESSION].map((name) => ({ session: without(SESSION, name), sessions: [session('ses_1')] })),
  ...MESSAGE.map((name) => ({ message: without(MESSAGE, name), sessions: [session('ses_1')], messages: [message('ses_1', 'assistant', {})] })),
  ...PART.map((name) => ({ part: without(PART, name), sessions: [session('ses_1')], parts: [part('ses_1', shell('sh_1'))] })),
  { sessions: Array.from({ length: 5 }, (_, index) => session(`ses_${index}`, { time_updated: NOW - (index % 3) })), loads: [[NOW, 1], [NOW, 5]] },
  ...[0, -1, 2, 5000, 5001, 9999, '2x', 'x'].map((maxCount) => ({ sessions: Array.from({ length: 4 }, (_, index) => session(`ses_${index}`, { time_updated: index })), loads: [[NOW, maxCount]] })),
  // Two newest messages with one time: the later row wins.
  { sessions: [session('ses_1', { idle_outcome: 'failed', time_idle: NOW }), session('ses_2', { idle_outcome: 'failed', time_idle: null })],
    messages: [message('ses_1', 'assistant', { error: { type: 'other' } }, 5), message('ses_1', 'assistant', { error: { type: 'provider.quota' } }, 5),
      message('ses_2', 'assistant', { error: { type: 'provider.quota' } }, 5)] },
  { sessions: [session('ses_1')], messages: [message('ses_1', 'assistant', { content: [shell('sh_1')] }, NOW - DAY + 5)],
    loads: [[NOW, 5000], [NOW + 5, 5000], [NOW + 6, 5000], [NOW + 7, 5000]] },
  { sessions: [session('ses_1')], messages: [message('ses_1', 'assistant', { content: [shell('sh_1')] }, raw("'soon'"))], loads: [[NOW, 5000], [NOW, 5000]] },
  ...many(randomCase, count * 6),
];

// A fake /proc: each process has only the files that are not null.
const makeProc = (processes) => {
  const dir = folder();
  for (const { name, stat, cmdline, environ, padding = 0, cwd } of processes) {
    fs.mkdirSync(path.join(dir, name));
    if (stat != null) fs.writeFileSync(path.join(dir, name, 'stat'), stat);
    if (cmdline != null) fs.writeFileSync(path.join(dir, name, 'cmdline'), Buffer.from(cmdline, 'base64'));
    if (environ != null) fs.writeFileSync(path.join(dir, name, 'environ'), Buffer.concat([Buffer.alloc(padding, 'x'), Buffer.from(environ, 'base64')]));
    if (cwd != null) fs.symlinkSync(cwd, path.join(dir, name, 'cwd'));
  }
  return dir;
};
const base64 = (text, encoding = 'utf8') => Buffer.from(text, encoding).toString('base64');
const proc = (pid, comm, parent, state = 'S') => ({ name: String(pid), stat: `${pid} (${comm}) ${state} ${parent} 1 1 0 -1 0 0\n` });
const words = (args) => base64(args.map((arg) => `${arg}\0`).join(''));
const kittyEnv = (windowId, listenOn, extra = []) => base64([...extra, ...(windowId == null ? [] : [`KITTY_WINDOW_ID=${windowId}`]),
  ...(listenOn == null ? [] : [`KITTY_LISTEN_ON=${listenOn}`]), 'SECRET_TOKEN=nope'].map((entry) => `${entry}\0`).join(''));

// The kitty window of an OpenCode TUI: the scan of the board, and the search for one session.
const WINDOW_TITLES = ['OC | A', 'OC | Fix the parser', `OC | ${'x'.repeat(37)}…`, 'OC | ', 'zsh', null, 5];
const kittyReply = () => pick([
  ...Array(3).fill(() => JSON.stringify([{ id: 1, tabs: [{ windows: Array.from({ length: 4 }, (_, index) => ({ id: index + 1, title: pick(WINDOW_TITLES) })) }] }, { id: 2 }])),
  () => JSON.stringify([{ tabs: [] }, { tabs: [{}, { windows: [{ id: '2', title: 'OC | A' }, { title: 'no ID' }] }] }]),
  () => JSON.stringify(pick([null, {}, [], [null], [{ tabs: [null] }], [{ tabs: [{ windows: [null] }] }], 5])),
  () => pick(['', 'not JSON', '[']), () => null,
])();
const ARGUMENTS = [[], ['--session', 'ses_a'], ['--session=ses_a'], ['-s', 'ses_a'], ['-s=ses_b'], ['--session'], ['--session', '-s', 'ses_c'], ['--session', 'bad', '-s', 'ses_a'],
  ['serve'], ['', 'serve'], ['run', 'serve'], ['--session', 'ses_'], ['--session', `ses_${'a'.repeat(64)}`], ['--session', `ses_${'a'.repeat(65)}`], ['--session', 'ses_é'], ['--session=']];
const randomTuis = () => {
  const kitties = [200, 210].map((pid) => proc(pid, random() < 0.9 ? 'kitty' : 'foot', 1));
  const shells = [proc(300, 'bash', 200), proc(301, 'bash (x) y', 210), proc(302, 'bash', 1), proc(303, 'bash', 999)];
  const tuis = Array.from({ length: int(6) }, (_, index) => ({
    ...proc(400 + index, random() < 0.9 ? 'opencode' : 'opencode2', pick([300, 300, 300, 301, 302, 303, 200]), random() < 0.9 ? 'S' : 'Z'),
    cmdline: random() < 0.05 ? null : words(['/usr/bin/opencode', ...pick(random() < 0.6 ? [[]] : ARGUMENTS)]),
    environ: random() < 0.05 ? null : kittyEnv(pick(random() < 0.8 ? ['1', '2', '3'] : ['9', '', '1a', '12345678901', null]), pick(random() < 0.8 ? ['unix:@kitty-200', 'unix:@kitty-200', 'unix:@kitty-210', 'unix:@kitty-210-x']
      : ['tcp:1', 'unix:@kitty-2000', 'unix:@kitty-200\u00e9', null]), pick([[], ['KITTY_WINDOW_ID=2'], ['XKITTY_WINDOW_ID=3']])),
    cwd: pick(['/work/a', '/work/b', '/', null]),
  }));
  return [...kitties, ...shells, ...tuis, { name: 'self', stat: '1 (opencode) S 1' }, { name: '12x', stat: '12 (opencode) S 1' }];
};
const searches = [...['ses_a', 'ses_b', 'ses_none'].flatMap((id) => ['A', 'Fix the parser', 'x'.repeat(50), ''].map((title) => ({ id, title, cwd: '/work/a' }))),
  { id: 'ses_none', title: 'A', cwd: '' }, ...[null, 400, 401, 999].map((matchedPid) => ({ id: 'ses_none', title: 'A', cwd: '/work/z', matchedPid }))];
async function kittyCase(processes) {
  const procDir = makeProc(processes);
  const replies = Object.fromEntries(['unix:@kitty-200', 'unix:@kitty-210', 'unix:@kitty-210-x'].map((socket) => [socket, kittyReply()]));
  const calls = [];
  const exec = async (args) => { calls.push(args.join(' ')); if (replies[args[2]] == null) throw new Error('no kitty'); return replies[args[2]]; };
  const { ids, shown } = await kitty.openCodeTerminalSessions({ procDir, exec });
  const scan = { ids: [...ids].sort(), shown: shown.map(({ pid, cwd, title }) => ({ pid, cwd, title: typeof title === 'string' ? title : '' })), calls: calls.splice(0) };
  const found = [];
  for (const search of searches) {
    const window = await kitty.findOpenCodeKittyWindow({ ...search, procDir, exec });
    found.push({ ...search, window, calls: calls.splice(0) });
  }
  return { processes, replies, scan, found };
}
// 65 processes: only 64 count. Kitty 8 and 9 levels up.
const crowd = Array.from({ length: 65 }, (_, index) => ({ ...proc(1000 + index, 'opencode', 1), cmdline: words(['opencode', '-s', `ses_${index}`]), environ: '' }));
const chain = (levels) => [proc(200, 'kitty', 1), ...Array.from({ length: levels - 1 }, (_, index) => proc(300 + index, 'sh', index === 0 ? 200 : 299 + index)),
  { ...proc(500, 'opencode', levels === 1 ? 200 : 298 + levels), cmdline: words(['opencode', '-s', 'ses_a']), environ: kittyEnv('1', 'unix:@kitty-200') }];
// Only the first 256 KiB of the environment count: the two variables end there, or one byte after it.
const far = (extra) => [proc(200, 'kitty', 1), proc(300, 'bash', 200), { ...proc(400, 'opencode', 300), cmdline: words(['opencode', '-s', 'ses_a']), cwd: '/work/a',
  padding: 256 * 1024 - 51 + extra, environ: base64('\0KITTY_WINDOW_ID=1\0KITTY_LISTEN_ON=unix:@kitty-200\0') }];
const windowTitles = ['', 'A', 'x'.repeat(39), 'x'.repeat(40), 'x'.repeat(41), `${'x'.repeat(36)}😀${'y'.repeat(9)}`, `${'x'.repeat(35)}😀${'y'.repeat(9)}`, '😀'.repeat(20),
  '😀'.repeat(21), 'é'.repeat(41), ...many(() => Array.from({ length: int(60) }, () => pick(['a', '😀', 'é', ' ', '日'])).join(''))];

// Pi: the session files, the live records, the processes, and the loads.
const at = (minute) => new Date(NOW - HOUR + minute * MINUTE).toISOString();
const PI_IDS = ['0f1e2d3c-4b5a-4697-8877-665544332211', 'custom_ID-1', ' b ', 'abcdefg😀tail', 'x', 'a/b', 'a'.repeat(128), 'a'.repeat(129), '日本語'];
const header = (id, extra = {}) => ({ type: 'session', version: 3, id, timestamp: at(0), cwd: '/work/demo', ...extra });
const answer = (minute, stopReason, extra = {}) => ({ type: 'message', timestamp: at(minute), message: { role: 'assistant', stopReason, provider: 'synthetic', model: 'model-1', ...extra } });
const STAMPS = [at(1), at(5), at(59), '2026-12-17', '2026-12-17T10:00:00+05:30', '2026-12-17T10:00:00.123456Z', 'bad', '', null, true, 2026, [at(3)], [], { a: 1 }, undefined, '1970-01-01T00:00:00Z'];
const lines = [
  () => ({ type: 'session_info', timestamp: pick(STAMPS), name: pick(['Name', '  a \t b\u00a0 ', '', '   ', 7, null, undefined, 'x'.repeat(141), '😀'.repeat(140), `${'y'.repeat(136)}😀${'z'.repeat(9)}`, 'half \ud83d']) }),
  () => ({ type: 'message', timestamp: pick(STAMPS), message: pick([undefined, null, '', 'text', 5, true, {}, [], { role: 'user', content: 'secret prompt' }, { role: 'toolResult' }]) }),
  () => ({ ...answer(3, pick(['stop', 'length', 'error', 'aborted', 'toolUse', undefined, 'STOP']), pick([{}, {}, { provider: undefined }, { model: 5 }, { provider: '' }])), timestamp: pick(STAMPS) }),
  () => pick([null, 0, false, '', 'text', 5, [], [1], true, { timestamp: at(7) }, { type: 'model_change' }, { type: 5, timestamp: at(8) }]),
];
const piText = (entries, tail = '\n') => entries.map((entry) => (typeof entry === 'string' && entry.startsWith('!') ? entry.slice(1) : JSON.stringify(entry))).join('\n') + tail;
const randomText = () => piText([random() < 0.9 ? header(pick(PI_IDS), pick([{}, {}, {}, { timestamp: pick(STAMPS) }, { cwd: pick(['/', '/x/', 'relative', '', null, '/日本/語']) }]))
  : pick([null, {}, [], 5, 'x', '!', '!{"type":"session"', '!\ufeff{}', header('  '), header(''), header(7), header('x', { type: 'message' }), header('x', { cwd: 5 })]),
...Array.from({ length: int(8) }, () => (random() < 0.08 ? pick(['!{"type":"message","mess', '!', '!\r', '!{"type":"session_info","timestamp":{"toString":1}}']) : pick(lines)()))],
pick(['\n', '', '\n\n', '{"type":"message","mess']));
const record = (sessionId, extra = {}) => ({ sessionId, sessionFile: '/x.jsonl', cwd: '/work/demo', state: 'idle', lastOutcome: '', stateAtMs: NOW - 30_000, piPid: 4242, piStartTicks: '777',
  kittyWindowId: '7', kittyListenOn: 'unix:@kitty-300', receiver: true, ...extra });
const RECORD_CHANGES = [{}, {}, {}, { state: 'working' }, { state: 'working' }, { lastOutcome: 'done' }, { lastOutcome: 'failed' }, { state: 'working', lastOutcome: 'failed' }, { state: 'other' }, { state: null },
  { lastOutcome: 'other' }, { lastOutcome: undefined }, { stateAtMs: 0 }, { stateAtMs: 0.5 }, { stateAtMs: -1 }, { stateAtMs: '5' }, { stateAtMs: NOW + 5000 }, { stateAtMs: null }, { piPid: 1 }, { piPid: 2 }, { piPid: 2.5 },
  { piPid: 4242.0 }, { piPid: '4242' }, { piPid: 1e300 }, { piPid: 4294967296 + 4242 }, { piStartTicks: '778' }, { piStartTicks: 777 }, { piStartTicks: '' }, { piStartTicks: '1'.repeat(20) }, { piStartTicks: '1'.repeat(21) },
  { piStartTicks: '777\n' }, { kittyWindowId: undefined }, { kittyWindowId: null }, { kittyWindowId: '1'.repeat(10) }, { kittyWindowId: '1'.repeat(11) }, { kittyWindowId: 7 }, { kittyWindowId: '' }, { kittyListenOn: undefined },
  { kittyListenOn: 'tcp:1' }, { kittyListenOn: 'unix:@' }, { kittyListenOn: 'unix:@kitty-3000' }, { kittyListenOn: 'unix:@kitty-300\u0001' }, { kittyListenOn: `unix:@kitty-300${'x'.repeat(285)}` },
  { kittyListenOn: `unix:@kitty-300${'x'.repeat(286)}` }, { kittyListenOn: `unix:@kitty-300${'😀'.repeat(142)}x` }, { kittyListenOn: `unix:@kitty-300${'😀'.repeat(143)}` }, { wtSession: undefined },
  { wtSession: '0f1E2d3C-4b5A-6978-8a9b-0c1d2e3f4a5b' }, { wtSession: '0f1e2d3c' }, { wtSession: null }, { wtWindow: 'asb-pi-1' }, { wtWindow: 'asb-pi-Ab_-1234' }, { wtWindow: 'asb-pi-' }, { wtWindow: 'asb-pi-123456789' },
  { wtWindow: 'asb-pi-a\n' }, { wtWindow: null }, { wtWindow: 'other-1' }, { sessionId: 'other' }, { sessionId: undefined }];
const validRecords = [...[null, 5, 'x', [], [record('x')], {}, true].map((value) => [value, 'x']), ...RECORD_CHANGES.map((change) => [record('x', change), 'x']),
  ...many(() => [record('x', { ...pick(RECORD_CHANGES), ...pick(RECORD_CHANGES) }), 'x'])].map(([value, id]) => [value, id, pi.validPiRecord(JSON.parse(JSON.stringify(value)), id)]);

const PI_PROC = [proc(4242, 'pi', 300), proc(300, 'kitty', 1), proc(2, 'pi', 1)];
const STARTS = { 4242: '777', 2: '777' };
async function piCase({ files = [], links = [], records = [], platform = 'linux', wt = null, loads = [[NOW, 500]] }) {
  const dir = folder();
  const dataDir = path.join(dir, 'sessions'), recordsDir = path.join(dir, 'records');
  fs.mkdirSync(dataDir);
  fs.mkdirSync(recordsDir);
  const write = (root, [name, data, mtimeMs]) => {
    const file = path.join(root, name);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, typeof data === 'string' ? data : Buffer.from(data[0], 'base64'));
    fs.utimesSync(file, mtimeMs / 1000, mtimeMs / 1000);
  };
  for (const file of files) write(dataDir, file);
  for (const file of records) write(recordsDir, file);
  for (const [name, target] of links) fs.symlinkSync(target, path.join(dataDir, name));
  const procDir = makeProc(PI_PROC);
  const results = [];
  for (const [nowMs, maxCount] of loads) {
    let searches = 0;
    const { provider, threads } = await pi.loadPiDashboard({ dataDir, recordsDir, nowMs, maxCount, platform, procDir, startOf: async (pid) => STARTS[pid] ?? null,
      findExecutable: async (name) => { searches += 1; return name === 'wt' && wt; } });
    results.push({ nowMs, maxCount, provider, searches, threads: plain(threads.map((thread) => ({ ...thread, sessionFile: path.relative(dataDir, thread[pi.PI_SESSION_FILE]) }))) });
  }
  return { files, links, records, platform, wt, results };
}
// The data is a text, or base64 in a list.
const file = (name, data, mtimeMs = NOW - MINUTE) => [name, Buffer.isBuffer(data) ? [data.toString('base64')] : data.toWellFormed(), mtimeMs];
const simple = (id, extra) => piText([header(id, extra), answer(2, 'stop')]);
const WEEK = 7 * DAY;
const piCases = [
  {}, { files: ['a.jsonl', 's/b.jsonl', 's/t/deep.jsonl', '.hidden/.c.jsonl', 's/d.json', 's/e.JSONL'].map((name) => file(name, simple(name))), links: [['link.jsonl', 'a.jsonl'], ['linked', 's']] },
  { files: [WEEK, WEEK + 250, WEEK - 250, -HOUR, 5000, 5000].map((age, index) => file(`${index}.jsonl`, simple(`id-${index}`), NOW - age)), loads: [[NOW, 500], [NOW, 3], [NOW, 0], [NOW + 250, 500]] },
  // Files that give no row do not count.
  { files: [file('bad.jsonl', 'x', NOW), file('b.jsonl', simple('b'), NOW - 1000), file('a.jsonl', simple('a'), NOW - 2000)], loads: [[NOW, 1], [NOW, 2]] },
  { files: [file('empty.jsonl', ''), file('line.jsonl', '\n'), file('cr.jsonl', piText([header('cr'), answer(2, 'stop')]).replaceAll('\n', '\r\n')),
    file('bytes.jsonl', Buffer.concat([Buffer.from(simple('bytes')), Buffer.from('{"type":"session_info","name":"a'), Buffer.from([0xff, 0xf0, 0x9f, 0x98]), Buffer.from('b"}\n')])),
    file('separator.jsonl', piText([header('separator'), { type: 'session_info', name: 'a\u2028b\u0085c' }])), file('nul.jsonl', `${simple('nul')}\0`)] },
  // Two files of one session, and one record for both.
  { files: [file('a.jsonl', simple('same')), file('b.jsonl', simple('same'), NOW - 5000)], records: [file('same.json', JSON.stringify(record('same', { state: 'working' })))] },
  ...['linux', 'win32'].flatMap((platform) => ['C:\\wt.exe', null].map((wt) => ({ platform, wt, files: RECORD_CHANGES.map((_, index) => file(`${index}.jsonl`, simple(`r${index}`))),
    records: RECORD_CHANGES.map((change, index) => file(`r${index}.json`, JSON.stringify(record(`r${index}`, change)))) }))),
  ...['', 'null', '[]', '{', JSON.stringify(record('one', { pad: 'x'.repeat(17000) }))].map((text) => ({ files: [file('a.jsonl', simple('one'))], records: [file('one.json', text)] })),
  // The limits of a record: 16384 bytes, and the newest 500 files.
  ...[16384, 16385].map((size) => ({ files: [file('a.jsonl', simple('one'))], records: [file('one.json', JSON.stringify(record('one')).padEnd(size))] })),
  { files: ['r0', 'r1', 'r500'].map((id) => file(`${id}.jsonl`, simple(id))), records: Array.from({ length: 501 }, (_, index) => file(`r${index}.json`, JSON.stringify(record(`r${index}`)), NOW - 500_000 + index * 1000)) },
  ...[NOW, NOW + 29_999, NOW + 30_000, NOW + 30_001].map((nowMs) => ({ files: [file('a.jsonl', simple('one'))], records: [file('one.json', JSON.stringify(record('one')))], loads: [[nowMs, 500]] })),
  // The entry D-37: a lone surrogate. The Rust test reads the wanted ID with U+FFFD.
  { files: [file('a.jsonl', simple('x\ud83d')), file('b.jsonl', simple('x\ud83e'), NOW - 5000), file('c.jsonl', simple('x😀'), NOW - 9000)] },
  ...many(() => ({ platform: pick(['linux', 'win32']), wt: pick([null, 'C:\\wt.exe']),
    files: Array.from({ length: int(7) }, (_, index) => file(`${pick(['', 's/', 't/'])}${index}.jsonl`, randomText(), NOW - int(40) * 6 * HOUR - int(4) * 250)),
    records: PI_IDS.flatMap((id) => (id.includes('/') || id.length > 128 || random() < 0.5 ? [] : [file(`${id}.json`, JSON.stringify(record(id, pick(RECORD_CHANGES))))])),
    loads: [[NOW, 500], [NOW + MINUTE, pick([1, 2, 500])]] }), count * 5),
];
const folderEnvs = ['PI_CODING_AGENT_DIR', 'PI_CODING_AGENT_SESSION_DIR', 'XDG_STATE_HOME'];
const FOLDERS = ['', ' ', '~', '~/x', ' ~/s ', '~x', '~\\y', '/abs/../b', '/abs/', '\ufeff/abs', '/a b'];
const HOME = '/home/someone';
// `<cwd>` is the working folder of the program.
const folderCases = [{}, ...folderEnvs.flatMap((name) => FOLDERS.map((value) => ({ [name]: value }))), ...many(() => Object.fromEntries(some(folderEnvs).map((name) => [name, pick(FOLDERS)])))]
  .map((env) => [env, pi.piAgentDir({ env, homeDir: HOME }), pi.piSessionsDir({ env, homeDir: HOME }), pi.piRecordsDir(env, HOME, 'linux'), openCode.defaultOpenCodeStateDir({ env, homeDir: HOME })]
    .map((value) => (typeof value === 'string' && value.startsWith(process.cwd()) ? `<cwd>${value.slice(process.cwd().length)}` : value)));

const result = {
  statements: statementTexts,
  bridgeIds: ['', 'ses_a', 'ses_asbTestOpenCode01', 'é😀', ...many(() => `ses_${int(2 ** 31).toString(36)}`)].map((id) => [id, openCode.opencodeBridgeId(id)]),
  models: [...MODELS.filter(Boolean), '{"id":["x"]}', '{"id":"\\u0001"}', '{"id":"a","id":"b"}'].map((value) => [value, openCode.openCodeModel(value)]),
  openCode: [], windowTitles: windowTitles.map((title) => [title, JSON.stringify(kitty.openCodeWindowTitle(title))]), kitty: [], validRecords, folders: folderCases, pi: [],
};
for (const input of openCodeCases) result.openCode.push(await openCodeCase(input));
for (const processes of [crowd, chain(8), chain(9), ...[-1, 0, 1, 2, 3].map(far), ...many(randomTuis, count * 4)]) result.kitty.push(await kittyCase(processes));
for (const input of piCases) result.pi.push(await piCase(input));
// The entry D-35: a column that is not a text. The threads are the ones of the other sessions, with `null` in the place of this one.
result.openCodeDamaged = [];
for (const column of ['id', 'title', 'slug', 'directory']) {
  for (const value of [null, raw("x'6161'"), 5, 1.5]) {
    const sessions = [session('ses_a', { idle_outcome: 'failed', time_idle: NOW }), session('ses_a_c', { parent_id: 'ses_a' }),
      session('ses_x', { time_updated: NOW - HOUR + 1, [column]: value, ...(column === 'slug' ? { title: '' } : {}) }), session('ses_b', { time_updated: NOW - 3 * HOUR })];
    const { sql, results } = await openCodeCase({ typed: false, sessions, messages: [message('ses_a', 'assistant', { content: [shell('sh_1')] })] });
    result.openCodeDamaged.push([column, literal(value), sql, results[0].provider, results[0].threads.map((thread) => (['ses_a', 'ses_b'].includes(thread.externalId) ? thread : null))]);
  }
}
result.errors = [];
for (const kind of ['openCode', 'pi']) {
  const dir = folder();
  fs.writeFileSync(path.join(dir, 'file'), '');
  for (const name of ['none', 'file']) {
    const dataDir = path.join(dir, name);
    try {
      const loaded = await (kind === 'pi' ? pi.loadPiDashboard({ dataDir, recordsDir: dir, nowMs: NOW }) : openCode.loadOpenCodeDashboard({ dataDir, nowMs: NOW }));
      result.errors.push([kind, name, loaded.provider]);
    } catch (error) { result.errors.push([kind, name, [error.code, error.message.replaceAll(dir, '<d>')]]); }
  }
}
process.stdout.write(`{\n${Object.entries(result).map(([key, rows]) => `${JSON.stringify(key)}:[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',\n')}\n}\n`);
