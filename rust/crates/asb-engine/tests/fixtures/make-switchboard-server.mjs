// Makes switchboard-server.json: whole lives of the switchboard of the baseline. Each life is one process with a made-up home (all seven apps, their
// registries, hook records, the wake files), a machine group with a made-up member, a relay that only writes down its calls, and shell scripts in place of
// each program. The steps change files, records, switches, and the member, and send requests; after each step comes a forced scan and what everybody can
// see then. The clock is made up. Always the same input.
// Use: ASB_BASELINE=<baseline folder> node make-switchboard-server.mjs [<random lives>] > switchboard-server.json
// A larger count or another SEED gives a longer check: `ASB_SWITCHBOARD_VALUES=<file> cargo test -p asb-engine --test baseline part_wiring::oracle`. With FULL=1,
// the file has the texts and not only their hashes, so a failure shows the difference.
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';

const NOW = 1_791_381_600_000, HOUR = 3_600_000;
const FIXED_LIVES = 4;
if (process.argv[2] !== '--life') {
  const say = (text) => { const data = Buffer.from(text); for (let at = 0; at < data.length;) at += fs.writeSync(1, data, at); };
  const total = FIXED_LIVES + Number(process.argv[2] ?? 24);
  for (let index = 0; index < total; index += 1) {
    const home = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-life-'));
    const at = (name) => path.join(home, name);
    const { ASB_BASELINE, SEED = '20261228', FULL = '' } = process.env;
    const run = spawnSync(process.execPath, [fileURLToPath(import.meta.url), '--life', String(index)], { encoding: 'utf8', maxBuffer: 1 << 30, stdio: ['ignore', 'pipe', 'inherit'],
      env: { ASB_BASELINE: path.resolve(ASB_BASELINE), SEED, FULL, HOME: home, PATH: at('bin'), XDG_CONFIG_HOME: at('.config'), XDG_STATE_HOME: at('.local/state'), XDG_DATA_HOME: at('.local/share'),
        XDG_CACHE_HOME: at('.cache'), XDG_RUNTIME_DIR: at('run'), XDG_DATA_DIRS: at('share'), LANG: 'C.UTF-8' } });
    fs.rmSync(home, { recursive: true, force: true });
    if (run.status !== 0) throw new Error(`life ${index} ended with ${run.status}`);
    say(`${index ? ',' : '['}\n${run.stdout.trim()}`);
  }
  say('\n]\n');
  process.exit(0);
}

process.umask(0o022);
const number = Number(process.argv[3]);
const home = process.env.HOME;
let clock = NOW;
const RealDate = Date;
globalThis.Date = class extends RealDate { constructor(...args) { super(...(args.length ? args : [clock])); } static now() { return clock; } };
const { ASB_BASELINE, SEED, FULL } = process.env;
// No program gets them.
for (const name of ['ASB_BASELINE', 'SEED', 'FULL']) delete process.env[name];
const load = (name) => import(pathToFileURL(path.join(ASB_BASELINE, 'src', `${name}.mjs`)));
const { buildSwitchboardDashboard, createSwitchboardServer, loadSwitchboardDashboard } = await load('switchboard');
const { AppSourceRegistry } = await load('app-sources');
const { createDesktopWake } = await load('desktop-wake');
const { createMachineGroup } = await load('machine-group');
const { exportBody, exportLocalSessions } = await load('machine-peers');
const { DashboardSnapshot } = await load('dashboard-snapshot');
const { createClaudeQuestions } = await load('claude-questions');
const { opencodeBridgeId } = await load('opencode-data');
const { mcodeBridgeId } = await load('mcode-live');
const { soundFile } = await load('asb-sounds');
const { useClaudeQuestionText } = await load('claude-data');

// A small fixed random source (mulberry32).
let seed = Number(SEED) + number * 7919;
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const iso = (atMs) => new RealDate(atMs).toISOString();
const lines = (records) => records.map((record) => `${JSON.stringify(record)}\n`).join('');
const SELF = 'a'.repeat(16), MEMBER = 'b'.repeat(16), PIN = (letter) => letter.repeat(64);
const TOKEN = 'window-token', PHONE = [['x-asb-phone-device-id', 'a1b2c3d4e5f6'], ['x-asb-phone-device-name', 'Pixel']];
const isFixed = number < FIXED_LIVES;

// 1. The made-up home. `<home>` is its folder, and `<pid:N>` and `<start:N>` are those of the process N that the test holds.
const quoted = (value) => value === null ? 'null' : typeof value === 'number' ? String(value) : `'${String(value).replaceAll("'", "''")}'`;
const insert = (table, row) => `insert into ${table} (${Object.keys(row).join(', ')}) values (${Object.values(row).map(quoted).join(', ')});`;
const ago = () => clock - pick([1000, 30_000, 60_000, HOUR, 5 * HOUR]);
const cwd = () => pick(['<home>/work/app', '<home>/work/app', '<home>/work/app', '<home>/work/gone']);
const setup = [];
const put = (name, text, atMs = clock, mode = 0o600) => setup.push({ do: 'put', name, text, atMs, mode });
const sql = (name, text) => setup.push({ do: 'sql', name, text });
const claudeRecord = (id, atMs, type, extra) => ({ type, timestamp: iso(atMs), sessionId: id, cwd: '<home>/work/app', ...extra });
const ENDS = {
  none: () => [], done: (id, at) => [claudeRecord(id, at, 'assistant', { message: { role: 'assistant', stop_reason: 'end_turn', content: [{ type: 'text', text: 'Done.' }] } })],
  question: (id, at) => [claudeRecord(id, at, 'assistant', { message: { role: 'assistant', content: [{ type: 'tool_use', id: 'q', name: 'AskUserQuestion', input: { questions: [{ question: 'Q?', options: [{ label: 'A' }, { label: 'B' }] }] } }] } })],
  failed: (id, at) => [claudeRecord(id, at, 'result', { is_error: true, terminal_reason: 'failed' })],
  // The question at the end of a turn of the app.
  next: (id, at) => [claudeRecord(id, at - 20, 'assistant', { message: { role: 'assistant', content: [{ type: 'tool_use', id: `w${at}`, name: 'mcp__ccd_turn__wrap_up', input: { recap: 'r', ask: 'Go on?', actions: [{ label: 'Yes' }, { label: 'No' }] } }] } }),
    claudeRecord(id, at - 10, 'user', { message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: `w${at}`, content: 'ok' }] } }),
    claudeRecord(id, at, 'assistant', { message: { role: 'assistant', stop_reason: 'end_turn', content: [{ type: 'text', text: 'Done.' }] } })],
};
const APP = '<home>/.config/Claude', PROFILE = '<home>/.claude';
const transcript = (id) => `${PROFILE}/projects/-work-app/${id}.jsonl`;
const claudeSession = (n, { isApp, end, atMs = ago(), folder = cwd(), permissionMode = 'acceptEdits', isArchived = false }) => {
  const id = uuid(500 + n), entrypoint = isApp ? 'claude-desktop' : 'cli';
  put(transcript(id), lines([claudeRecord(id, atMs - 5000, 'user', { entrypoint, message: { role: 'user', content: 'Made up' } }), ...ENDS[end](id, atMs)]), atMs);
  if (isApp) put(`${APP}/claude-code-sessions/a/b/local_${uuid(n)}.json`, JSON.stringify({ sessionId: `local_${uuid(n)}`, cliSessionId: id, title: `Claude ${n}`, cwd: folder, model: 'claude-x',
    createdAt: atMs - HOUR, lastActivityAt: atMs, isArchived, permissionMode }), atMs);
};
const CODEX = `create table threads (id text primary key, rollout_path text, cwd text, title text, source text, created_at_ms integer, updated_at_ms integer, archived integer, model text, reasoning_effort text,
  thread_source text, agent_nickname text);`;
const rollout = (n, folder = '.codex') => `<home>/${folder}/sessions/rollout-${n}.jsonl`;
const codexEvent = (atMs, payload) => ({ timestamp: iso(atMs), type: 'event_msg', payload });
const codexStore = (count, folder = '.codex', first = 1) => {
  const text = [CODEX];
  for (let n = first; n < first + count; n += 1) {
    const atMs = ago();
    put(rollout(n, folder), lines([codexEvent(atMs - 5000, { type: 'user_message', message: 'Made up' }), codexEvent(atMs - 4000, { type: 'task_started' }), ...(chance(0.7) ? [codexEvent(atMs, { type: 'task_complete' })] : [])]), atMs);
    text.push(insert('threads', { id: uuid(n), rollout_path: rollout(n, folder), cwd: cwd(), title: `Codex ${n}`, source: pick(['vscode', 'cli', 'cli']), created_at_ms: atMs - HOUR, updated_at_ms: atMs, archived: chance(0.1) ? 1 : 0,
      model: 'model-x', reasoning_effort: 'high', thread_source: null, agent_nickname: null }));
  }
  sql(`<home>/${folder}/state_5.sqlite`, text.join('\n'));
};
const OPENCODE = `create table session_v2 (id text, project_id text, parent_id text, slug text, directory text, title text, time_created integer, time_updated integer, time_archived integer, time_suspended integer, time_idle integer,
  time_viewed integer, idle_outcome text); create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text);`;
const MCODE = `create table local_runtime_sessions (session_id text primary key, workspace_dir text, title text, status text, archived integer, visibility text, session_kind text, session_type text, parent_session_id text,
  created_at_ms integer, updated_at_ms integer, extra_data_json text, history_relative_dir text, columnar_version integer, record_json text);
  create table local_runtime_session_locks (session_id text primary key, owner_id text, owner_kind text, acquired_at_ms integer, expires_at_ms integer);
  create table questionnaire_requests (request_id text primary key, session_id text, status text, created_at integer, request_json text);`;
const mcodeId = (n) => `mvs_${String(n).padStart(32, '0')}`;
const agyRecord = (n, state, atMs) => JSON.stringify({ conversationId: uuid(700 + n), workspace: '<home>/work/app', state, stateAtMs: atMs, createdAtMs: atMs - HOUR, ...(n === 2 ? { parentConversationId: uuid(700), agentName: 'Helper' } : {}) });
const agyFile = (n) => `<home>/.local/state/asb/agy/${uuid(700 + n)}.json`;
const piFile = (n) => `<home>/.pi/agent/sessions/--work-pi--/2026_${uuid(800 + n)}.jsonl`;
const piLine = (atMs, value) => ({ type: 'message', id: `a${atMs}`, parentId: null, timestamp: iso(atMs), message: value });
const mcodeDatabase = '<home>/.minimax/v2/sqlite/runtime-state.sqlite', openCodeDatabase = '<home>/.local/share/opencode/opencode.db';

// Each program writes its name, its arguments, and the names of its variables on one line.
const TOOLS = ['kitty', 'claude', 'codex', 'opencode', 'agy', 'mcode', 'pi', 'xdg-open', 'gio', 'gtk-launch'];
const names = `$(/usr/bin/env | /usr/bin/sed -n 's/^\\([A-Za-z_][A-Za-z0-9_]*\\)=.*/\\1/p' | /usr/bin/sort | /usr/bin/tr '\\n' ' ')`;
const written = (more = '') => `out="\${0##*/}"; for value in "$@"; do out="$out | $value"; done\n${more}printf '%s\\n' "$out || ${names}" >> '<home>/programs.log'\n`;
const tools = (list) => list.forEach((name) => put(`<home>/bin/${name}`, `#!/bin/sh\n${name === 'kitty' ? `case "$*" in *' ls'*) /usr/bin/cat '<home>/kitty.json' 2>/dev/null; exit;; esac\n` : ''}${written()}`, clock, 0o755));
// The Claude Code of the app: it writes its own record, and ends with its input.
const HIDDEN = `#!/bin/sh\n${written()}session=\nwhile [ $# -gt 0 ]; do [ "$1" = --resume ] && session="$2"; shift; done
read -r stat < "/proc/$$/stat"; set -- \${stat##*) }; shift 19
printf '{"pid":%s,"procStart":"%s","sessionId":"%s","name":"made-up hidden","entrypoint":"sdk-cli","kind":"interactive","status":"idle","statusUpdatedAt":%s,"peerProtocol":1,"messagingSocketPath":"%s"}' \\
  "$$" "$1" "$session" ${NOW} '<home>/run/hidden.sock' > "${PROFILE}/sessions/$$.new"
/usr/bin/chmod 600 "${PROFILE}/sessions/$$.new"; /usr/bin/mv "${PROFILE}/sessions/$$.new" "${PROFILE}/sessions/$$.json"
while read -r _; do :; done
/usr/bin/rm -f "${PROFILE}/sessions/$$.json"\n`;
const wakeFiles = (configDir = PROFILE) => {
  put('<home>/.config/asb/wake.json', JSON.stringify({ baseUrl: 'http://127.0.0.1:9', configDir }));
  put('<home>/.config/asb/wake-key', 'made-up-key\n');
  put(`${APP}/claude-code/2.1.10/abc123/claude`, HIDDEN, clock, 0o755);
};
const counts = { claude: 6, codex: 0, agy: 0, pi: 0, mcode: 0, opencode: 0 };
const makeHome = () => {
  for (const name of ['work/app', '.local/share/opencode', 'run', 'proc', '.claude/projects', '.pi/agent/sessions']) setup.push({ do: 'folder', name: `<home>/${name}`, mode: 0o755 });
  setup.push({ do: 'folder', name: `${PROFILE}/sessions`, mode: 0o700 });
  tools(TOOLS.filter(() => isFixed || chance(0.93)));
  for (let n = 1; n <= counts.claude; n += 1) claudeSession(n, { isApp: n <= 3 || chance(0.3), ...(isFixed ? { folder: '<home>/work/app' } : {}), end: pick(['none', 'done', 'done', 'question', 'failed', 'next', 'next']), isArchived: !isFixed && chance(0.08) });
  counts.codex = 1 + int(3);
  codexStore(counts.codex);
  counts.opencode = 1 + int(3);
  sql(openCodeDatabase, [OPENCODE, ...Array.from({ length: counts.opencode }, (_, n) => { const atMs = ago(); return insert('session_v2', { id: `ses_open${n}`, parent_id: null, slug: 'quiet-moth', directory: cwd(), title: `Open ${n}`, time_created: atMs - HOUR, time_updated: atMs,
    time_archived: chance(0.1) ? atMs : null, time_suspended: null, time_idle: pick([null, atMs]), idle_outcome: pick([null, 'succeeded', 'failed']), time_viewed: pick([null, atMs + 1]) }); })].join('\n'));
  counts.agy = 1 + int(3);
  for (let n = 0; n < counts.agy; n += 1) { const atMs = ago(); put(agyFile(n), agyRecord(n, pick(['working', 'done', 'failed', 'waiting']), atMs), atMs); }
  counts.pi = 1 + int(2);
  for (let n = 0; n < counts.pi; n += 1) { const atMs = ago(); put(piFile(n), lines([{ type: 'session', version: 3, id: uuid(800 + n), timestamp: iso(atMs - HOUR), cwd: cwd() }, piLine(atMs - 1000, { role: 'user', content: [{ type: 'text', text: 'Made up' }] }),
    ...(chance(0.7) ? [piLine(atMs, { role: 'assistant', content: [{ type: 'text', text: 'Done.' }], provider: 'p', model: 'm', stopReason: pick(['stop', 'error']) })] : [])]), atMs); }
  counts.mcode = 1 + int(3);
  sql(mcodeDatabase, [MCODE, ...Array.from({ length: counts.mcode }, (_, n) => { const atMs = ago(); return insert('local_runtime_sessions', { session_id: mcodeId(n), workspace_dir: cwd(), title: `Mcode ${n}`, status: pick(['idle', 'running', 'failed']), archived: 0, visibility: 'visible',
    session_kind: 'conversation', session_type: 'main', parent_session_id: null, created_at_ms: atMs - HOUR, updated_at_ms: atMs, extra_data_json: '{}', history_relative_dir: `x/${n}` }); })].join('\n'));
  // The records of the hooks and the plugins of ASB Bridge.
  if (chance(0.5)) put('<home>/.codex/config.toml', pick(['[plugins."asb-bridge@asb"]\nenabled = true\n', '[plugins."asb-bridge@asb"]\nenabled = false\n', "x = 1\n [plugins.'asb-bridge@asb'] # note\n  enabled = true # yes\n[other]\n", '[plugins."asb-bridge@asb".settings]\nenabled = true\n']));
  if (chance(0.5)) { put('<home>/.config/opencode/plugins/asb-bridge/asb-bridge.json', chance(0.3) ? JSON.stringify({ claudeConfigDir: '<home>/.claude-open' }) : '{}'); put('<home>/.config/opencode/plugins/asb-bridge/index.js', ''); }
  setup.push({ do: 'folder', name: '<home>/.claude-open/sessions', mode: 0o700 });
  if (chance(0.6)) put('<home>/share/applications/opencode.desktop', pick(['StartupWMClass=ai.opencode.desktop\nMimeType=x-scheme-handler/opencode;\n', 'MimeType=x-scheme-handler/opencode-rune-stable;\n']));
  if (chance(0.3)) {
    codexStore(1, 'codex-two', 30);
    put('<home>/.config/asb/sources.json', JSON.stringify({ version: 1, sources: [{ id: 'codex', provider: 'codex', label: 'Codex', enabled: true, builtin: true, launcher: '', dataDir: '<home>/.codex' },
      { id: 'claude-desktop-code', provider: 'claude-desktop-code', label: 'Claude Desktop Code', enabled: true, builtin: true, launcher: '', dataDir: APP, projectsDir: `${PROFILE}/projects` },
      { id: 'codex-two', provider: 'codex', label: 'Codex Two', enabled: true, builtin: false, launcher: pick(['', '<home>/bin/codex']), dataDir: '<home>/codex-two' }] }));
  }
};

// 2. The engine of the baseline with its made-up parts.
let snapshot;
Object.defineProperty(DashboardSnapshot.prototype, 'attach', { set(value) { snapshot = this; Object.defineProperty(this, 'attach', { value }); } });
const real = (text) => text.replaceAll('<home>', home).replace(/<(pid|start):(\d)>/g, (_, kind, index) => holders[index][kind]);
const holders = [];
const statStart = (pid) => { const stat = fs.readFileSync(`/proc/${pid}/stat`, 'utf8'); return stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]; };
for (let index = 0; index < 5; index += 1) { const child = spawn('/usr/bin/sleep', ['600'], { stdio: 'ignore', env: {} }); holders.push({ child, pid: child.pid, start: statStart(child.pid) }); }
const isWoken = isFixed || chance(0.5), hasGroup = isFixed || chance(0.8);
makeHome();
if (isWoken) wakeFiles(chance(0.1) && !isFixed ? '<home>/other' : PROFILE);
const files = {
  put: ({ name, text, atMs, mode }) => { const file = real(name); fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, real(text)); fs.chmodSync(file, mode); fs.utimesSync(file, atMs / 1000, atMs / 1000); },
  append: ({ name, text, atMs }) => { fs.appendFileSync(real(name), real(text)); fs.utimesSync(real(name), atMs / 1000, atMs / 1000); },
  folder: ({ name, mode }) => { fs.mkdirSync(real(name), { recursive: true }); fs.chmodSync(real(name), mode); },
  sql: ({ name, text }) => { fs.mkdirSync(path.dirname(real(name)), { recursive: true }); const database = new DatabaseSync(real(name)); database.exec(real(text)); database.close(); },
  remove: ({ name }) => fs.rmSync(real(name), { recursive: true, force: true }),
};

const switches = { answer: false, approve: false, message: false, sendText: false, running: true, paired: true, seenAtMs: NOW };
const relayCalls = [];
const called = (name, ...values) => relayCalls.push([name, ...values]);
let replies = { homes: true, openOnDemand: true, sendExact: { outcome: 'submitted' }, deliver: { outcome: 'submitted' }, homeError: false };
const relay = {
  running: () => switches.running, status: () => ({ running: switches.running }), remotePeers: () => ({ peers: [] }),
  homes: async (sources) => { called('homes', sources.map((source) => source.id)); return { homes: [{ path: PROFILE.replace('<home>', home) }] }; },
  openOnDemand: async (session) => { called('openOnDemand', session); return replies.openOnDemand; },
  sendExact: async (send) => { called('sendExact', send); return replies.sendExact; },
  deliverBoundPhone: async (binding, sender, message, input) => { called('deliver', binding, sender, message, input); return replies.deliver; },
};
const member = { mode: 'up', tag: 0, body: null, reply: { status: 200, body: { sent: true, answered: true } }, calls: [] };
const pendingTimers = [];
const timers = { setTimeout: (run, ms) => { const timer = { run, ms, unref() {} }; pendingTimers.push(timer); return timer; }, clearTimeout: (timer) => { const at = pendingTimers.indexOf(timer); if (at >= 0) pendingTimers.splice(at, 1); } };
const request = async ({ path: route, method = 'GET', body, etag = '' }) => {
  if (!/^\/peer\/(v1\/(hello|sessions|group|activity)|v2\/board\?)/.test(route)) member.calls.push([method, route, body ?? null]);
  await new Promise(setImmediate);
  if (member.mode === 'down') throw Object.assign(new Error('down'), { code: 'ECONNREFUSED' });
  const answer = (status, value, tag = '') => ({ status, etag: tag, address: '', body: structuredClone(value) });
  const name = route.split('?')[0];
  if (name === '/peer/v1/hello') return answer(200, { api: 1, machineId: MEMBER, asbVersion: '1.26.0' });
  if (name === '/peer/v1/group') { const { self: _, ...group } = JSON.parse(fs.readFileSync(path.join(home, 'group.json'), 'utf8')); return answer(200, group); }
  if (name === '/peer/v1/sessions') return etag === `t${member.tag}` ? answer(304, null, etag) : answer(200, JSON.parse(member.body), `t${member.tag}`);
  if (name === '/peer/v2/board') return answer(404, { error: 'Route is not available.' });
  if (name === '/peer/v1/activity') return answer(404, { error: 'Route is not available.' });
  return answer(member.reply.status, member.reply.body);
};
const groupMember = (letter, name) => ({ machineId: letter.repeat(16), name, certFingerprint: PIN(letter), addresses: [{ kind: 'lan', address: `10.0.0.${letter === 'a' ? 1 : 2}` }], port: 4630, addedBy: SELF, addedAtMs: 10 });
if (hasGroup) put('<home>/group.json', `${JSON.stringify({ schema: 1, groupId: '0123456789abcdef', self: { machineId: SELF, name: 'desk' }, members: [groupMember('a', 'desk'), groupMember('b', 'studio')], removed: [], phones: [], removedPhones: [] }, null, 2)}\n`);
for (const step of setup) files[step.do](step);
const gateway = { credentials: async () => ({ key: '', cert: '', fingerprint: PIN('a') }), identity: async () => SELF, status: async () => ({ running: true, listening: [{ kind: 'lan', address: '10.0.0.1' }], port: 4630 }), devices: async () => [], refreshPeerListener: async () => {},
  answerReady: () => switches.answer, approveReady: () => switches.approve, sendTextReady: () => switches.sendText, messageReady: () => switches.message, filesReady: () => false };
const logs = [];
const group = hasGroup ? createMachineGroup({ file: path.join(home, 'group.json'), gateway: () => gateway, server: () => server, asbVersion: '1.26.0', log: (line) => logs.push(line), request, hostName: 'desk', timers,
  onChange: () => server.invalidateDashboard('peer-sessions', { hard: false }) }) : null;
const procDir = path.join(home, 'proc');
const wake = createDesktopWake({ procDir, pollMs: 1e9, idleMs: 1e9, graceMs: 1e9, stallMs: 1e9, log: (line) => logs.push(line) });
const tags = new Map();
const sounds = [];
useClaudeQuestionText(true);
const claudeQuestions = createClaudeQuestions();
const server = createSwitchboardServer({ sourceToken: TOKEN, sourceRegistry: new AppSourceRegistry(), procDir, asbVersion: '1.26.0',
  loadDashboard: (input) => loadSwitchboardDashboard({ ...input, procDir }), sessionResume: { procDir }, desktopWake: wake, wakeWaitMs: 8000, claudeQuestions, playSound: (kind, inputChange) => sounds.push(soundFile(kind, inputChange)),
  pendingStatePath: path.join(home, '.local/state/asb/pending.json'), dashboardWatch: () => { throw new Error('no watches'); }, dashboardWatchPaths: [],
  machineIdentity: () => ({ machineId: SELF, machineName: 'desk' }),
  referenceScopes: () => tagger, ...(hasGroup ? { machineGroup: group } : {}), machineRelay: relay, usageFetch: async () => { throw new Error('no network'); }, usageLedgerFile: path.join(home, 'usage', 'ledger.json'), usageCacheDir: path.join(home, '.cache', 'asb'),
  phoneGateway: { devices: async () => switches.paired ? [{ lastSeenAtMs: switches.seenAtMs }] : [], sendTextReady: () => switches.sendText },
  answerEnabled: () => switches.answer, approveEnabled: () => switches.approve, messageReady: () => switches.message });
function tagger(source) { const tag = createHash('sha256').update(source.id).digest('hex').slice(0, 32); tags.set(tag, `<tag ${source.id}>`); return tag; }
await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
const base = `http://127.0.0.1:${server.address().port}`;

// The events of a window, up to the mark of the step.
let streamed = '', marks = 0;
const stream = (await fetch(`${base}/api/events?ui=11111111-1111-4111-8111-111111111111`)).body;
(async () => { const decoder = new TextDecoder(); for await (const part of stream) streamed += decoder.decode(part, { stream: true }); })();
const events = async () => {
  const mark = `event: mark\ndata: ${marks += 1}\n\n`;
  snapshot.broadcastEvent('mark', marks);
  while (!streamed.includes(mark)) await delay(1);
  const [text, rest] = streamed.split(mark);
  streamed = rest;
  // The time of these startup and watch events depends on the speed of the PC.
  return text.split('\n\n').filter((event) => event && !/"reason":"(?:status-check|file-change|connector-inbox)"/.test(event)).join('\n\n');
};
await events();

// 3. What the steps do.
let board = { threads: [] };
// The rows that a phone sees have the open requests.
let phoneRows = [];
const requestIds = [];
const digest = (text) => FULL === '1' ? text : `#${createHash('sha256').update(text).digest('hex').slice(0, 16)}`;
// The text without what is another one in each run.
const plain = (text) => {
  let result = text.replaceAll(home, '<home>');
  for (const [tag, word] of tags) result = result.replaceAll(tag, word);
  for (const row of board.threads) if (row.compactReference) result = result.replaceAll(row.compactReference, `<compact ${row.id}>`);
  requestIds.forEach((id, index) => { result = result.replaceAll(id, `<request ${index}>`); });
  return result.replace(/[0-9a-f]{64}/g, '<hash>').replace(/((?:pid|Pid)\\?":|PID )\d+/g, '$1<pid>').replace(/((?:procStart|ProcStart)\\?":\\?")\d+/g, '$1<start>').replace(/(remainingMs\\?":)\d+/g, '$1<ms>').replace(/(msgId\\?":\\?")([0-9a-f-]{36})/g, (all, start, id) => id.startsWith('00000000-') ? all : `${start}<random>`);
};
const referenceOf = (text) => text.replace(/<(ref|compact) ([^>]+)>/g, (_, kind, id) => { const row = board.threads.find((item) => item.id === id); return (kind === 'ref' ? row?.reference : row?.compactReference) ?? 'asb:v1:none'; })
  .replace(/<request (\d+)>/g, (_, index) => requestIds[index] ?? '0'.repeat(32));
const send = async ({ method, path: route, headers = [], body }) => {
  const response = await fetch(base + referenceOf(route), { method, headers: { 'accept-encoding': 'identity', 'x-asb-source-token': TOKEN, ...(method === 'POST' ? { origin: base } : {}), ...Object.fromEntries(headers.map(([name, value]) => [name, value.replace('<revision>', board.sourcesRevision)])) }, ...(body === undefined ? {} : { body: real(referenceOf(body)) }) });
  const text = await response.text();
  if (route === '/api/agent/wait' && response.status === 200) { const { requestId } = JSON.parse(text); if (requestId && !requestIds.includes(requestId)) requestIds.push(requestId); }
  return [response.status, text];
};
const idle = async () => {
  for (const end = performance.now() + 10_000; pendingTimers.length !== 3 * group.peerStates().length;) { if (performance.now() > end) throw new Error('the polls do not end'); await delay(2); }
};
const outcome = async (work) => { try { return await work(); } catch (error) { return { error: error.message }; } };
const perform = {
  ...Object.fromEntries(Object.entries(files).map(([name, run]) => [name, (step) => { run(step); return null; }])),
  clock: ({ ms }) => { clock += ms; return null; },
  switch: ({ change }) => { Object.assign(switches, change); return null; },
  replies: ({ change }) => { replies = { ...replies, ...change }; return null; },
  record: ({ holder, folder, fields }) => { files.put({ name: `${folder}/sessions/<pid:${holder}>.json`, text: JSON.stringify({ pid: holders[holder].pid, procStart: holders[holder].start, ...fields }), atMs: clock, mode: 0o600 }); return null; },
  request: send,
  member: ({ mode, body, reply }) => { if (mode) member.mode = mode; if (reply) member.reply = reply; if (body) { member.body = body; member.tag += 1; } return null; },
  poll: async () => { if (!group) return null; await idle(); for (const { run } of pendingTimers.splice(0)) run(); await idle(); return null; },
  // The relay takes only these of a bind.
  bind: ({ request: value }) => outcome(async () => { const { ok, wakeReady, binding, code } = await server.bindMemberTarget(JSON.parse(referenceOf(JSON.stringify(value)))); return ok ? wakeReady ? 'ready' : binding : { code }; }),
  push: ({ value }) => outcome(async () => { const { status, body } = await group.peer.board(value, PIN('b')); return { status, body }; }),
  pull: ({ sinceMs }) => outcome(async () => { const { status, body } = await group.peer.boardPull(sinceMs); return { status, body }; }),
  peerMessage: ({ value }) => outcome(async () => { const { status, body } = await group.peer.message(value, PIN('b')); return { status, body }; }),
  peerAnswer: ({ value }) => outcome(async () => { const { status, body } = await group.peer.answer(JSON.parse(referenceOf(JSON.stringify(value)))); return { status, body }; }),
};
const logFile = path.join(home, 'programs.log');
const started = () => { try { return fs.readFileSync(logFile, 'utf8').split('\n').filter(Boolean); } catch { return []; } };
const read = (name) => { try { return fs.readFileSync(path.join(home, '.local/state/asb', name), 'utf8'); } catch { return ''; } };
let last = {};
const act = async (step) => {
  let reply;
  if (step.do === "clock") reply = perform.clock(step);
  else {
    // Wake deadlines need to expire even when the simulated clock is stationary.
    const before = clock;
    const deadline = setTimeout(() => { clock += 8000; }, 8000);
    try { reply = await perform[step.do](step); } finally { clearTimeout(deadline); clock = before; }
  }
  const canStart = /open|message|answer/.test(step.path ?? '') || step.do === 'bind';
  if (canStart) await delay(150);
  const seen = { reply: reply === undefined ? null : reply };
  // A timer of the engine does it too, at another time in each run.
  claudeQuestions.sweep();
  const [, text] = await send({ method: 'GET', path: '/api/dashboard?force=1' });
  const parsed = JSON.parse(text);
  if (!Array.isArray(parsed.threads)) throw new Error(text);
  board = parsed;
  Object.assign(seen, { board: text, phone: (await send({ method: 'GET', path: '/api/dashboard?text=1', headers: PHONE }))[1], panel: (await send({ method: 'GET', path: '/api/panel' }))[1],
    member: group ? ((reply) => [reply.status, reply.body])(await group.peer.sessions(undefined)) : null, pending: read('pending.json'), sync: read('board-sync.json'), relay: relayCalls.splice(0), sent: member.calls.splice(0), sounds: sounds.splice(0),
    logs: logs.splice(0), programs: started(), events: await events() });
  phoneRows = JSON.parse(seen.phone).threads ?? [];
  const wanted = {};
  for (const [name, value] of Object.entries(seen)) {
    const text = plain(typeof value === 'string' && name !== 'reply' ? value : JSON.stringify(value));
    if (name === 'reply' || last[name] !== text) wanted[name] = name === 'programs' ? text : name === 'reply' && text.length < 400 ? text : digest(text);
    last[name] = text;
  }
  return { ...step, wanted };
};

// 4. The steps.
const rows = () => board.threads;
const local = () => rows().filter((row) => !row.remote);
const someRow = () => pick(rows())?.id ?? 'gone';
const threadPath = (id, action) => `/api/threads/${encodeURIComponent(id)}/${action}`;
const post = (route, body, headers = []) => ({ do: 'request', method: 'POST', path: route, headers, body: JSON.stringify(body) });
const cliIdOf = (row) => row.surface === 'app' ? uuid(500 + Number(row.externalId.slice(-12))) : row.externalId;
const recordOf = (row, more = {}) => {
  const [entrypoint, sessionId] = { 'claude-desktop-code': row.surface === 'app' ? [pick(['claude-desktop', 'claude-desktop', 'claude-desktop-3p', 'sdk-cli']), cliIdOf(row)] : ['cli', row.externalId], codex: ['codex-asb-bridge', row.externalId], opencode: ['opencode-asb-bridge', opencodeBridgeId(row.externalId)],
    antigravity: ['agy-asb-bridge', row.externalId], pi: ['pi-asb-bridge', row.externalId], mcode: ['mcode-asb-bridge', mcodeBridgeId(row.externalId)] }[row.provider];
  return { sessionId, entrypoint, ...(row.surface === 'app' && entrypoint.startsWith('claude') ? { hostSessionId: row.externalId } : {}), name: pick(['made-up one', 'made-up two']), kind: 'interactive', status: pick(['idle', 'idle', 'busy', 'waiting']), statusUpdatedAt: clock,
    cwd: '<home>/work/app', ...(chance(0.9) ? { peerProtocol: 1, messagingSocketPath: `<home>/run/${int(3)}.sock` } : {}), ...more };
};
const folderOf = (row) => row.provider === 'opencode' && chance(0.5) ? '<home>/.claude-open' : PROFILE;
const CALLER = uuid(900);
const callerRecord = { do: 'record', holder: 4, folder: PROFILE, fields: { sessionId: CALLER, entrypoint: 'codex-asb-bridge', name: 'made-up caller', kind: 'interactive', status: 'idle', statusUpdatedAt: NOW, peerProtocol: 1, messagingSocketPath: '<home>/run/caller.sock' } };
const caller = { runtimeSessionId: CALLER, configDir: PROFILE };
const ref = () => { const row = pick(rows()); return row ? chance(0.75) ? `<ref ${row.id}>` : chance(0.5) ? `<compact ${row.id}>` : row.sessionReference ?? 'x' : 'x'; };
const QUESTIONS = [{ question: 'Which one?', header: 'Kind', options: [{ label: 'One' }, { label: 'Two' }], multiSelect: false }];
const FOLDERS = { codex: '<home>/.codex', opencode: '<home>/.local/share/opencode', pi: '<home>/.pi/agent/sessions', antigravity: '<home>/.local/state/asb/agy', 'claude-desktop-code': APP };
const sourceOf = (id) => ({ id, provider: id, label: chance(0.6) ? 'Codex' : 'My App', enabled: chance(0.7), launcher: '', dataDir: FOLDERS[id], ...(id === 'claude-desktop-code' ? { projectsDir: `${PROFILE}/projects` } : {}) });
const APPROVAL = { kind: 'tool', title: 'Run a command', display: [{ label: 'Command', text: 'echo made-up', mono: true }], note: true };
const providerKey = (row) => row.provider === 'claude-desktop-code' ? ['claude', cliIdOf(row)] : [row.provider, row.externalId];
const memberRow = (n) => {
  const [provider, externalId, surface] = pick([['claude-desktop-code', `local_${uuid(40 + n)}`, 'app'], ['claude-desktop-code', uuid(540 + n), 'cli'], ['codex', uuid(40 + n), 'app'], ['opencode', `ses_${n}asbMemberOpen0`, 'app'], ['antigravity', uuid(740 + n), 'cli'], ['pi', uuid(840 + n), 'cli'], ['mcode', mcodeId(40 + n), 'cli']]);
  return { title: `Member ${n}`, id: `${provider}:${externalId}`, externalId, provider, surface, cwd: '/work/a', projectName: 'a', updatedAtMs: clock - pick([1000, 60_000, HOUR]), state: pick(['working', 'waiting', 'idle', 'idle']), reason: 'Made up.', nativeUnread: pick([null, true, false]), questionPending: chance(0.3),
    actionRequired: chance(0.2), completionAtMs: clock - 60_000, sourceId: provider, sourceLabel: 'Main', referenceScope: 'e'.repeat(32) };
};
const memberBody = () => {
  const threads = Array.from({ length: 1 + int(4) }, (_, n) => memberRow(n));
  const dashboard = buildSwitchboardDashboard([], [], clock, { machineId: MEMBER, machineName: 'studio' });
  dashboard.threads = threads;
  const value = { ...exportLocalSessions(dashboard, { machineId: MEMBER, name: 'studio' }, clock), ...(chance(0.8) ? { phoneMessages: { api: 1, device: true, chat: chance(0.7), message: chance(0.7) }, boardChat: true, phoneAnswers: { approve: chance(0.7), recent: true }, phoneFiles: chance(0.5) } : {}) };
  value.rows = value.rows.map((row) => ({ ...row, referenceScope: 'e'.repeat(32), ...(chance(0.6) ? { chat: true } : {}), ...(chance(0.8) ? { canMessage: chance(0.6) } : {}), ...(chance(0.3) ? { messageReason: pick(['not-live', 'relay', 'unsupported']) } : {}),
    ...(chance(0.3) ? { phoneRequest: pick([{ kind: 'question', requestId: '1'.repeat(32), questions: QUESTIONS }, { kind: 'approval', requestId: '2'.repeat(32), approval: APPROVAL }]) } : {}) }));
  value.keys = Object.fromEntries(value.rows.map((row, n) => [row.id, [uuid(540 + n)]]));
  return JSON.stringify(value);
};
const message = () => ({ messageId: String(int(3)).repeat(32), text: pick(['Hi', 'Line one\nline two']) });
const syncValue = (name) => ({ value: name === 'read' ? pick(['read', 'unread']) : chance(0.5), atMs: clock - int(5000), origin: MEMBER, ...(['drawer', 'mute'].includes(name) ? { untilMs: chance(0.5) ? 0 : clock + HOUR } : {}), ...(name === 'mute' ? { mutedAtMs: clock - 5000 } : {}) });
// The requests of this life that somebody answered: their waits end at once.
const answered = [];
const answerTo = (row) => {
  const request = row.approval ?? row.question;
  const index = requestIds.indexOf(request.requestId);
  const requestId = index < 0 ? request.requestId : `<request ${index}>`;
  return post(threadPath(row.id, 'answer'), { requestId, ...(row.approval ? { decision: pick(['allow', 'deny']) } : { answers: row.question.questions.map(({ options }) => ({ selected: [chance(0.9) ? pick(options).label : 'x'] })) }) }, PHONE);
};
const STEPS = [
  [5, () => ({ do: 'clock', ms: pick([1000, 5000, 60_000, 61_000, HOUR]) })],
  [6, () => { const row = pick(local().filter((item) => item.provider === 'claude-desktop-code')); if (!row) return null; const id = cliIdOf(row);
    return { do: 'append', name: transcript(id), text: lines(pick([[claudeRecord(id, clock, 'user', { message: { role: 'user', content: 'More' } })], ENDS[pick(['done', 'question', 'failed', 'next'])](id, clock)])), atMs: clock }; }],
  [2, () => { const n = 1 + int(counts.codex); return { do: 'append', name: rollout(n), text: lines([codexEvent(clock, pick([{ type: 'task_started' }, { type: 'task_complete' }]))]), atMs: clock }; }],
  [2, () => ({ do: 'sql', name: `<home>/.codex/state_5.sqlite`, text: `update threads set updated_at_ms = ${clock}, title = 'Codex later' where id = '${uuid(1 + int(counts.codex))}';` })],
  [2, () => ({ do: 'sql', name: openCodeDatabase, text: `update session_v2 set time_updated = ${clock}, time_idle = ${pick([clock, 'null'])}, idle_outcome = ${pick(["'succeeded'", "'failed'", 'null'])} where id = 'ses_open${int(counts.opencode)}';` })],
  [2, () => { const n = int(counts.mcode), id = mcodeId(n); return { do: 'sql', name: mcodeDatabase, text: pick([`update local_runtime_sessions set updated_at_ms = ${clock}, status = '${pick(['idle', 'running', 'failed'])}' where session_id = '${id}';`,
    `insert or replace into questionnaire_requests values ('q${n}', '${id}', '${pick(['pending', 'answered'])}', ${clock}, '{"questions":[{"question":"Q?"}]}');`]) }; }],
  [3, () => { const n = int(counts.agy); return { do: 'put', name: agyFile(n), text: agyRecord(n, pick(['working', 'done', 'failed', 'waiting', 'question']), clock), atMs: clock, mode: 0o600 }; }],
  [1, () => ({ do: 'append', name: piFile(int(counts.pi)), text: lines([piLine(clock, { role: 'user', content: [{ type: 'text', text: 'More' }] })]), atMs: clock })],
  [2, () => ({ do: 'put', name: `<home>/.local/state/asb/mcode/${mcodeId(0)}.json`, text: JSON.stringify({ conversationId: mcodeId(0), workspace: '<home>/work/app', state: pick(['question', 'working', 'done']), stateAtMs: clock - pick([0, 1]), createdAtMs: clock - HOUR }), atMs: clock, mode: 0o600 })],
  [11, () => { const row = pick(local()); return row ? { do: 'record', holder: int(4), folder: folderOf(row), fields: recordOf(row) } : null; }],
  [2, () => ({ do: 'remove', name: `${PROFILE}/sessions/<pid:${int(4)}>.json` })],
  [6, () => ({ do: 'switch', change: pick([{ answer: chance(0.8) }, { approve: chance(0.8) }, { message: chance(0.8) }, { sendText: chance(0.8) }, { running: chance(0.7) }, { answer: true, approve: true, message: true, sendText: true }, { paired: chance(0.7) }, { seenAtMs: clock - pick([0, HOUR, 200_000]) }]) })],
  [2, () => ({ do: 'replies', change: pick([{ openOnDemand: chance(0.5) }, { deliver: pick([{ outcome: 'submitted' }, { outcome: 'not-sent', reason: 'target-changed' }]) }, { sendExact: pick([{ outcome: 'submitted' }, { outcome: 'not-sent', reason: 'rate-limited' }, { outcome: 'unknown' }]) }]) })],
  [9, () => post(threadPath(someRow(), pick(['mark-unread', 'mark-read', 'pin', 'pin', 'unpin', 'keep-result', 'drawer-out', 'unmute'])), {})],
  [2, () => post(threadPath(someRow(), 'move-pin'), pick([{ direction: 'up' }, { direction: 'down' }, { targetId: someRow(), placement: 'before' }]))],
  [4, () => post(...pick([() => [threadPath(someRow(), 'discard-result'), pick([{}, { next: true }])], () => [threadPath(someRow(), 'drawer-in'), pick([{}, { durationMs: HOUR }])], () => [threadPath(someRow(), 'mute'), pick([{}, { durationMs: 1_800_000 }])]])())],
  [2, () => post('/api/settings/unread', { persistentUnread: chance(0.5) })],
  [9, () => post(threadPath(someRow(), 'open'), pick([{}, {}, { via: 'resume' }, { via: 'resume' }, { via: 'cli' }, { activationToken: 'token_1' }]))],
  [6, () => post('/api/agent/open-session', { reference: ref(), ...(chance(0.6) ? { configDir: PROFILE } : {}) })],
  [3, () => post('/api/agent/resolve-session', { reference: ref(), ...(chance(0.7) ? { configDir: PROFILE } : {}) })],
  [6, () => post('/api/agent/resolve-bound', { reference: ref(), caller, msgId: uuid(960), remainingMs: pick([0, 20_000]), ...(chance(0.8) ? { hostCheck: true } : {}) })],
  [2, () => post('/api/agent/list-references', { caller, hostCheck: true, ...(chance(0.5) ? { compact: true } : {}) })],
  [3, () => post('/api/agent/send-member', { reference: ref(), caller, mode: 'prompting', message: { msgId: uuid(961), text: 'Made up' }, remainingMs: 5000 })],
  [1, () => ({ ...callerRecord })],
  [8, () => { const row = pick(local()); if (!row) return null; const [provider, sessionKey] = providerKey(row); return post('/api/agent/wait', { provider, sessionKey, ...(chance(0.5) ? { question: { questions: QUESTIONS } } : { approval: APPROVAL }) }); }],
  [9, () => { const row = pick(phoneRows.filter((item) => item.question || item.approval)); return row ? answerTo(row) : null; }],
  [2, () => answered.length ? post(`/api/agent/wait/${answered.pop()}`, {}) : null],
  [3, () => post(threadPath(someRow(), 'answer'), { requestId: `<request ${int(requestIds.length + 1)}>`, ...pick([{ answers: [{ selected: ['One'] }] }, { decision: pick(['allow', 'deny']) }]) }, PHONE)],
  [9, () => { const good = rows().filter((row) => row.canMessage); return post(threadPath(pick(good.length && chance(0.8) ? good : rows())?.id ?? 'gone', 'message'), message(), pick([PHONE, []])); }],
  [4, () => ({ do: 'bind', request: { reference: ref(), msgId: uuid(962), ...pick([{ remainingMs: 0, wakeReady: true }, { remainingMs: 20_000, wakeWithinMs: pick([100, 6000]) }]) } })],
  ...(hasGroup ? [[5, () => ({ do: 'member', body: memberBody() })], [2, () => ({ do: 'member', mode: pick(['up', 'up', 'down']) })], [1, () => ({ do: 'member', reply: pick([{ status: 200, body: { sent: true, answered: true } }, { status: 409, body: { error: 'This question is closed.' } }]) })], [8, () => ({ do: 'poll' })],
    [3, () => ({ do: 'push', value: { api: 1, entries: Object.fromEntries(rows().filter(() => chance(0.3)).map((row) => [row.remote ? row.id.slice(2) : `${SELF}:${row.id}`, Object.fromEntries(['pin', 'drawer', 'mute', 'read'].filter(() => chance(0.5)).map((name) => [name, syncValue(name)]))]).filter(([, entry]) => Object.keys(entry).length)) } })],
    [1, () => ({ do: 'pull', sinceMs: 0 })],
    [2, () => ({ do: 'peerMessage', value: { threadId: pick(local())?.id ?? 'x', ...message(), device: { id: 'phone-1', name: 'Pixel' }, ...(chance(0.3) ? { board: true } : {}) } })],
    [2, () => { const row = pick(phoneRows.filter((item) => !item.remote && (item.question || item.approval))); return row ? { do: 'peerAnswer', value: { threadId: row.id, answer: JSON.parse(answerTo(row).body), device: { id: 'phone-1', name: 'Pixel' } } } : null; }]] : []),
  [3, () => chance(0.8) ? { do: 'request', method: 'POST', path: '/api/sources', headers: [['if-match', '"<revision>"']], body: JSON.stringify({ source: sourceOf(pick(['codex', 'opencode', 'pi', 'claude-desktop-code', 'antigravity'])) }) } : { do: 'request', method: 'GET', path: '/api/sources' }],
  [1, () => ({ do: 'request', method: 'GET', path: '/api/group' })],
];
const nextStep = () => {
  for (;;) {
    let place = random() * STEPS.reduce((sum, [weight]) => sum + weight, 0);
    const step = STEPS.find(([weight]) => (place -= weight) < 0)[1]();
    if (step) return step;
  }
};
const FIXED = [
  // The wake: a resume, an open by an agent, a send, and a bind for a member, and what each one says when the session is live.
  function* () {
    yield callerRecord;
    yield { do: 'switch', change: { answer: true, approve: true, message: true, sendText: true } };
    const ids = [1, 2, 3].map((n) => `claude-desktop-code:local_${uuid(n)}`);
    yield { do: 'bind', request: { reference: `<ref ${ids[0]}>`, msgId: uuid(1), remainingMs: 0, wakeReady: true } };
    yield { do: 'bind', request: { reference: `<ref ${ids[0]}>`, msgId: uuid(1), remainingMs: 5000, wakeWithinMs: 100 } };
    yield post(threadPath(ids[0], 'message'), { messageId: '2'.repeat(32), text: 'Wake up' }, PHONE);
    yield post(threadPath(ids[0], 'message'), { messageId: '3'.repeat(32), text: 'Again' }, PHONE);
    yield post('/api/agent/open-session', { reference: `<ref ${ids[0]}>`, configDir: PROFILE });
    yield post('/api/agent/open-session', { reference: `<ref ${ids[1]}>`, configDir: PROFILE });
    yield post(threadPath(ids[1], 'open'), { via: 'resume' });
    yield { do: 'bind', request: { reference: `<ref ${ids[2]}>`, msgId: uuid(4), remainingMs: 20_000, wakeWithinMs: 6000 } };
    yield post(threadPath(ids[2], 'open'), { via: 'resume' });
    yield post('/api/agent/resolve-bound', { reference: `<ref ${ids[2]}>`, caller, msgId: uuid(5), remainingMs: 20_000, hostCheck: true });
  },
  // Each app with a live receiver, and the same row with no socket, twice, and with another entry point.
  function* () {
    yield callerRecord;
    yield { do: 'switch', change: { message: true } };
    for (const row of local()) {
      yield { do: 'record', holder: 0, folder: PROFILE, fields: { ...recordOf(row), peerProtocol: 1, messagingSocketPath: '<home>/run/0.sock' } };
      yield post('/api/agent/open-session', { reference: `<ref ${row.id}>`, configDir: PROFILE });
      yield { do: 'record', holder: 1, folder: PROFILE, fields: recordOf(row) };
      yield { do: 'remove', name: `${PROFILE}/sessions/<pid:1>.json` };
    }
  },
  // An open question and an open approval of each app, their answers, and what the scan closes.
  function* () {
    yield { do: 'switch', change: { answer: true, approve: true, message: true, sendText: true } };
    for (const row of local()) {
      const [provider, sessionKey] = providerKey(row);
      for (const body of [{ question: { questions: QUESTIONS } }, { approval: APPROVAL }]) {
        yield post('/api/agent/wait', { provider, sessionKey, ...body });
        const shown = phoneRows.find((item) => item.id === row.id && (item.question || item.approval));
        if (shown) yield answerTo(shown);
        if (answered.length) yield post(`/api/agent/wait/${answered.pop()}`, {});
        yield post('/api/agent/wait', { provider, sessionKey, ...body });
        yield { do: 'clock', ms: 1000 };
        if (row.provider === 'claude-desktop-code') yield { do: 'append', name: transcript(cliIdOf(row)), text: lines(ENDS[pick(['question', 'done'])](cliIdOf(row), clock)), atMs: clock };
        yield { do: 'clock', ms: 31_000 };
      }
    }
  },
  // A member with sessions of each app.
  function* () {
    yield callerRecord;
    yield { do: 'switch', change: { answer: true, approve: true, message: true, sendText: true } };
    for (let round = 0; round < 3; round += 1) {
      yield { do: 'member', body: memberBody() };
      yield { do: 'poll' };
      for (const row of rows().filter((item) => item.remote)) {
        yield post('/api/agent/open-session', { reference: `<ref ${row.id}>`, configDir: PROFILE });
        yield post('/api/agent/send-member', { reference: `<ref ${row.id}>`, caller, mode: 'prompting', message: { msgId: uuid(961), text: 'Made up' }, remainingMs: 5000 });
        yield post(threadPath(row.id, 'message'), message(), PHONE);
        yield post(threadPath(row.id, 'pin'), {});
      }
      yield { do: 'member', mode: 'down' };
      yield { do: 'poll' };
      yield { do: 'clock', ms: 60_000 };
      yield { do: 'poll' };
      yield { do: 'member', mode: 'up' };
    }
  },
];
member.body = memberBody();
const firstBody = member.body;
if (group) { await group.start(); await idle(); await events(); }
const steps = [];
const go = async (step) => {
  const result = await act(step);
  steps.push(result);
  const id = /<request \d+>/.exec(step.body ?? '');
  if (/\/answer$/.test(step.path ?? '') && id && result.wanted.reply.startsWith('[200')) answered.push(id[0]);
};
await go({ do: 'clock', ms: 0 });
if (isFixed) for (const step of FIXED[number]()) await go(step);
else {
  if (chance(0.7)) await go({ ...callerRecord });
  if (chance(0.7)) await go({ do: 'switch', change: { answer: true, approve: true, message: true, sendText: true } });
  for (let index = 0; index < 22; index += 1) await go(nextStep());
}
for (const { child } of holders) child.kill('SIGKILL');
wake.close?.();
await new Promise((resolve) => process.stdout.write(`${JSON.stringify({ hasGroup, setup, member: firstBody, steps })}\n`, resolve));
process.exit(0);
