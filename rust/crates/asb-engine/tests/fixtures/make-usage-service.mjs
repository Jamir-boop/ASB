// Makes usage-service.json: scripts of steps (write a transcript, scan, report, import, stop, start again, move the clock) and what the baseline usage
// service (src/activity-usage.mjs) and its backups (src/usage-backup.mjs) give after each step: the reply, the log lines, the counts, and the changed files.
// Use, on Linux: LANG=en_US.UTF-8 UV_THREADPOOL_SIZE=1 ASB_BASELINE=<baseline folder> node make-usage-service.mjs [<scripts>] > usage-service.json
// More scripts or another SEED give a longer check, and FULL=1 the whole texts: `ASB_USAGE_SERVICE_STEPS=<file> cargo test -p asb-engine usage_service_steps`.
import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { pathToFileURL } from 'node:url';
import { gunzipSync } from 'node:zlib';

if (process.env.UV_THREADPOOL_SIZE !== '1') throw new Error('UV_THREADPOOL_SIZE must be 1.');
const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const { createActivityUsage } = await load('activity-usage.mjs');
const { createUsageBackup } = await load('usage-backup.mjs');
const count = Number(process.argv[2] ?? 40);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261223);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const many = (make, times) => Array.from({ length: times }, make);
const chance = (part) => random() < part;

const MINUTE = 60_000, HOUR = 60 * MINUTE, DAY = 24 * HOUR;
const BASE = Date.parse('2026-10-20T12:30:00Z');
// The cache keys are hashes of absolute paths and decide the order of the parts, so the folder is always the same one.
const ROOT = '/tmp/asb-usage-service-steps';
const HOME = `${ROOT}/home`;
const LEDGER = 'config/usage/usage-ledger.json';
const TIERS = 'config/usage/usage-tiers.json';
const IDS = ['a', 'b', 'c', 'd'].map((letter) => letter.repeat(16));
const NAMES = ['engine-a', 'laptop', 'Laptop', 'home-LP', 'This PC'];
const ZONES = ['UTC', 'Europe/Madrid', 'Asia/Kolkata', 'America/New_York', 'Asia/Kathmandu'];
const PERIODS = ['24h', '7d', '30d', '90d', '91d', 'all'];
const uuid = (number) => `00000000-0000-4000-8000-${String(number).padStart(12, '0')}`;

// ---- Made-up files. ----
const COUNTS = [0, 1, 7, 130, 130_000, 250_000];
const time = (now) => now - pick([int(3 * HOUR), int(3 * HOUR), int(2 * DAY), int(100 * DAY), int(500 * DAY), -int(2 * HOUR), -30 * HOUR, 2500 * DAY]);
const iso = (ms) => new Date(ms).toISOString();
const claudeLine = (now) => {
  const id = int(12);
  const usage = { input_tokens: pick(COUNTS), cache_read_input_tokens: pick(COUNTS), cache_creation_input_tokens: 50, output_tokens: pick(COUNTS) };
  if (chance(0.3)) usage.cache_creation = { ephemeral_1h_input_tokens: 50, ephemeral_5m_input_tokens: 0 };
  return { type: 'assistant', timestamp: iso(time(now)), requestId: `r-${id}`, message: { id: `m-${id}`, model: pick(['claude-test-5', 'claude-test-5', 'claude-other-4']), content: [], usage } };
};
const codexLines = (now) => {
  const input = pick(COUNTS), usage = { input_tokens: input, cached_input_tokens: int(input + 1), output_tokens: pick(COUNTS) };
  return [{ type: 'turn_context', timestamp: iso(time(now)), payload: { model: pick(['gpt-test-1', 'gpt-test-2']) } },
    { type: 'event_msg', timestamp: iso(time(now)), payload: { type: 'token_count', info: { last_token_usage: usage, total_token_usage: usage } } }];
};
const grokLine = (now) => ({ timestamp: time(now), params: { sessionId: 'g', update: { sessionUpdate: 'turn_completed', prompt_id: `p-${int(9)}`, usage: { inputTokens: pick(COUNTS), outputTokens: 3 } } } });
const piLine = (now) => ({ type: 'message', id: `pi-${int(9)}`, timestamp: iso(time(now)), message: { role: 'assistant', provider: 'test', model: 'mimo-test', usage: { input: pick(COUNTS), output: 2 } } });
const text = (lines) => lines.map((line) => `${JSON.stringify(line)}\n`).join('');
const transcript = (now) => pick([
  () => [`home/claude/project/${uuid(int(4))}.jsonl`, text(many(() => claudeLine(now), 1 + int(4)))],
  () => [`home/claude/project/${uuid(int(4))}.jsonl`, text(many(() => claudeLine(now), 1 + int(4)))],
  () => [`home/claude/project/${uuid(int(4))}/subagents/agent-${int(2)}.jsonl`, text([claudeLine(now)])],
  () => [`home/codex/${pick(['sessions/2026/10', 'archived_sessions'])}/rollout-${uuid(int(3))}.jsonl`, text(many(() => codexLines(now), 1 + int(2)).flat())],
  () => [`home/.grok/sessions/g-${int(2)}/updates.jsonl`, text(many(() => grokLine(now), 1 + int(2)))],
  () => [`home/.pi/agent/sessions/w/x_${uuid(int(2))}.jsonl`, text(many(() => piLine(now), 1 + int(2)))],
])();

const varint = (value) => value < 128 ? [value] : [value % 128 + 128, ...varint(Math.floor(value / 128))];
const num = (field, value) => [...varint(field * 8), ...varint(value)];
const bytes = (field, value) => [...varint(field * 8 + 2), ...varint(value.length), ...value];
const word = (field, value) => bytes(field, [...Buffer.from(value)]);
const database = (now) => pick([
  () => ['home/opencode/opencode.db', ['create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text);',
    ...many(() => { const at = time(now); return `insert into session_message values ('o${int(5)}', 'ses_${int(3)}', 'assistant', 0, ${at}, ${at}, '${JSON.stringify({ model: 'oc-test', tokens: { input: pick(COUNTS), output: 4 } })}');`; }, 1 + int(3))]],
  () => ['home/mcode/v2/sqlite/runtime-state.sqlite', ['create table local_runtime_token_usage (id integer primary key, session_id text, model text, ts integer, input_tokens integer, output_tokens integer, reasoning_tokens integer, cache_read_tokens integer, cache_write_tokens integer);',
    ...many((_, id) => `insert into local_runtime_token_usage values (${id}, 'mvs_${int(3)}', 'made-up/model', ${time(now)}, ${pick(COUNTS)}, 4, 2, 20, 3);`, 1 + int(3))]],
  () => [`home/.gemini/antigravity-cli/conversations/${int(2)}.db`, ['create table gen_metadata (idx integer, data blob);', 'create table steps (idx integer, metadata blob);',
    ...many((_, id) => `insert into gen_metadata values (${id}, x'${Buffer.from(bytes(1, [...bytes(4, [...num(2, pick(COUNTS)), ...num(3, 20), ...num(4, 3), ...num(5, 4), ...word(11, `g${int(6)}`)]), ...word(19, 'Gemini Test High'), ...bytes(9, bytes(4, num(1, Math.floor(time(now) / 1000))))])).toString('hex')}');`, 1 + int(2))]],
])();

// ---- Made-up records of other machines. ----
const hourOf = (now) => Math.floor(time(now) / HOUR) * HOUR;
const counts = () => ({ uncached: pick(COUNTS), cacheRead: pick(COUNTS), cacheWrite: pick(COUNTS), output: 1 + int(9) });
const MODELS = { claude: ['claude-test-5', 'claude-test-5', 'claude-test-5[1h]', 'claude-test-5[200k+]', 'claude-other-4'], codex: ['gpt-test-1', 'gpt-test-2'], pi: ['mimo-test'], antigravity: ['gemini-test', 'Gemini Test'], opencode: ['oc-test'] };
const usageRecord = (now) => { const app = pick(Object.keys(MODELS)); return { app, model: pick(MODELS[app]), hourMs: hourOf(now), tokens: counts() }; };
const tuple = (now) => { const { app, model, hourMs, tokens } = usageRecord(now); return [Math.max(Date.UTC(2020, 0, 1), Math.min(hourMs, Math.floor(now / HOUR) * HOUR)), app, model, ...Object.values(tokens)]; };
const session = () => ({ id: `s${int(6)}`, app: pick(['claude', 'codex']), title: pick(['', 'made-up title']), models: many(() => ({ model: pick(MODELS.claude), tokens: counts() }), 1 + int(2)) });
const member = (now) => ({ machineId: pick(IDS), name: pick(NAMES), state: pick(['online', 'online', 'offline']), lastReportAtMs: pick([0, now - int(DAY)]),
  usage: many(() => usageRecord(now), int(6)), sessions: many(session, int(3)), ...(chance(0.8) ? { scan: { complete: chance(0.8), files: int(9), scannedFiles: int(9) } } : {}) });
const exportFile = (now) => ({ format: 'asb-usage-export', version: 1, exportedAtMs: now - int(9 * DAY), machines: many((_, at) => ({ machineId: IDS[at], name: pick(NAMES.slice(0, 4)), records: many(() => tuple(now), int(5)) }), 1 + int(4)) });
const ledgerFile = (now) => ({ version: 1, self: { machineId: IDS[0], name: 'engine-a', records: many(() => tuple(now), int(6)) }, machines: exportFile(now).machines.slice(1).map((machine) => ({ ...machine, exportedAtMs: now - DAY })) });

// ---- The steps. ----
const state = { vtime: 0, timers: new Map(), next: 1 };
let run = null;

/// The end of all work that is not a timer: with one thread in the pool, a `stat` ends after all work that came before it.
async function quiet() {
  for (let calm = 0; calm < 4;) {
    await run.usage?.idle();
    await run.usage?.pricesIdle();
    await fs.stat(ROOT);
    await new Promise(setImmediate);
    calm = process.getActiveResourcesInfo().some((name) => /^(FSReq|FileHandle)/.test(name)) ? 0 : calm + 1;
  }
}
async function wait(ms) {
  const end = state.vtime + ms;
  for (;;) {
    await quiet();
    const [id, due] = [...state.timers].filter(([, timer]) => timer.at <= end).sort((a, b) => a[1].at - b[1].at || a[0] - b[0])[0] ?? [];
    if (!due) break;
    state.vtime = due.at;
    state.timers.delete(id);
    due.run();
  }
  state.vtime = end;
}
const timers = {
  setTimeout: (callback, ms) => { state.timers.set(state.next, { at: state.vtime + ms, run: callback }); return state.next++; },
  clearTimeout: (id) => state.timers.delete(id),
};
const RATES = { 'claude-test-5': { input_cost_per_token: 5e-6, output_cost_per_token: 2.5e-5, cache_read_input_token_cost: 5e-7, cache_creation_input_token_cost: 6.25e-6, cache_creation_input_token_cost_above_1hr: 1e-5, input_cost_per_token_above_200k_tokens: 1e-5, output_cost_per_token_above_200k_tokens: 3.75e-5 }, 'gpt-test-1': { input_cost_per_token: 1e-6, output_cost_per_token: 8e-6 } };
const title = (app, id) => id.endsWith('1') ? `${app} title` : '';
const full = (name) => path.join(ROOT, name);

function start({ ledger, maxFiles, cache }) {
  state.timers.clear();
  const options = { machine: () => run.machine, now: () => run.now, homeDir: HOME, env: {}, platform: 'linux', cacheDir: full(cache), maxCacheFiles: maxFiles, timers, log: (line) => { run.logs.push(line); },
    readSources: async () => {
      if (run.sources === null) throw new Error('made up');
      return run.sources;
    },
    fetch: async () => run.rates === null ? new Response('no', { status: 500 }) : new Response(JSON.stringify(run.rates)),
    ...(ledger ? { ledgerFile: full(LEDGER), members: async () => run.members, busy: () => run.busy, changes: () => run.changes } : {}) };
  run.usage = createActivityUsage(options);
  run.backup = ledger ? createUsageBackup({ settingsFile: full('config/usage/usage-backup.json'), exportAll: () => run.usage.exportAll(run.members), machineId: () => run.machine.machineId,
    platform: 'linux', now: options.now, log: options.log, timers }) : null;
}
const touch = (file, seconds) => fs.utimes(file, seconds, seconds);
const members = (list) => list.map((at) => run.lists[at]);
const STEPS = {
  zone: (zone) => { process.env.TZ = zone; },
  write: async (name, content, seconds) => { await fs.mkdir(path.dirname(full(name)), { recursive: true }); await fs.writeFile(full(name), content); await touch(full(name), seconds); },
  append: async (name, content, seconds) => { await fs.appendFile(full(name), content); await touch(full(name), seconds); },
  // A file of the user or of ASB: a private one in a private folder.
  place: async (name, content) => { await fs.mkdir(path.dirname(full(name)), { recursive: true, mode: 0o700 }); await fs.rm(full(name), { recursive: true, force: true }); await fs.writeFile(full(name), content, { mode: 0o600 }); },
  folder: async (name) => { await fs.rm(full(name), { recursive: true, force: true }); await fs.mkdir(full(name), { recursive: true, mode: 0o700 }); },
  link: async (name, target) => { await fs.rm(full(name), { recursive: true, force: true }); await fs.symlink(target, full(name)); },
  mode: (name, mode) => fs.chmod(full(name), mode),
  remove: (name) => fs.rm(full(name), { recursive: true, force: true }),
  rename: (from, to) => fs.rename(full(from), full(to)),
  sql: async (name, script, seconds) => {
    await fs.mkdir(path.dirname(full(name)), { recursive: true });
    await fs.rm(full(name), { force: true });
    const made = new DatabaseSync(full(name));
    made.exec(script);
    made.close();
    await touch(full(name), seconds);
  },
  clock: (ms) => { run.now += ms; },
  pass: async (ms) => { run.now += ms; await wait(ms); },
  set: (name, value) => { run[name] = name === 'members' ? members(value) : value; },
  start,
  begin: () => run.usage.start(),
  ready: () => run.usage.ready(),
  refresh: () => run.usage.refresh(),
  report: (period, list, isTitled) => run.usage.report(period, members(list), isTitled ? { title } : undefined),
  hourly: (period, isTitled) => run.usage.localHourly(period, isTitled ? { title } : undefined),
  export: (list) => run.usage.exportAll(members(list)),
  import: (document) => run.usage.importAll(document),
  flush: () => run.usage.flush(),
  stop: () => run.usage.stop(),
  refreshAndStop: async () => { await Promise.all([run.usage.refresh(), run.usage.stop()]); },
  backupBegin: () => run.backup.start(),
  backupStatus: () => run.backup.status(),
  backupSave: (body) => run.backup.saveSettings(body),
  backupRun: () => run.backup.runNow(),
  backupTwice: () => Promise.all([run.backup.runNow(), run.backup.runNow()]),
  backupCheck: () => run.backup.check(),
  backupStop: () => run.backup.stop(),
};
const short = (value) => process.env.FULL || value.length < 100 ? value : createHash('sha256').update(value).digest('hex').slice(0, 16);
async function listFiles(folder, found = {}) {
  for (const entry of await fs.readdir(full(folder), { withFileTypes: true }).catch(() => [])) {
    const name = `${folder}/${entry.name}`, mode = ((await fs.lstat(full(name))).mode & 0o777).toString(8);
    if (entry.isSymbolicLink()) found[name] = 'link';
    else if (entry.isDirectory()) { found[name] = mode; await listFiles(name, found); } else {
      const content = await fs.readFile(full(name));
      found[name] = `${mode} ${short((name.endsWith('.gz') && content[0] === 0x1f ? gunzipSync(content) : content).toString())}`;
    }
  }
  return found;
}
async function step([name, ...args]) {
  let result;
  try { result = await STEPS[name](...args); } catch (error) { result = { error: error.statusCode ? [error.statusCode, error.message, Boolean(error.expose)] : [] }; if (!error.statusCode && !error.code) throw error; }
  await wait(1);
  const reply = JSON.stringify(result ?? null, (key, value) => key === 'modifiedAtMs' ? 0 : value);
  const files = { saved: ((await fs.stat(full('saved'))).mode & 0o777).toString(8), ...await listFiles('config'), ...await listFiles('cache'), ...await listFiles('other'), ...await listFiles('saved') };
  const changed = Object.fromEntries([...Object.entries(files).filter(([file, value]) => run.files[file] !== value), ...Object.keys(run.files).filter((file) => !(file in files)).map((file) => [file, null])].sort(([a], [b]) => a < b ? -1 : 1));
  run.files = files;
  return [short(reply), run.logs.splice(0), run.usage ? Object.values(run.usage.stats) : [], changed];
}

const source = (provider, dataDir, projectsDir = '') => ({ enabled: true, provider, dataDir: `${HOME}/${dataDir}`, projectsDir: projectsDir && `${HOME}/${projectsDir}` });
const SOURCES = [source('claude-desktop-code', 'claude-app', 'claude'), source('codex', 'codex'), source('opencode', 'opencode'), source('mcode', 'mcode')];
const DAMAGED = ['', '{', 'null', '{"version":1}', '{"version":2,"self":{"machineId":"","name":"","records":[]},"machines":[]}'];
const settings = () => ({ enabled: chance(0.85), time: pick(['03:00', '12:40', '23:59', '02:30', '00:00']), keep: 1 + int(3), folder: pick(['', '', '', `${ROOT}/saved`, `${ROOT}/saved/../saved/`, `${ROOT}/none`, 'saved']) });
const OPTIONS = () => ({ ledger: chance(0.85), maxFiles: pick([10_000, 10_000, 10_000, 3]), cache: pick(['cache', 'cache', 'cache', 'other']) });

/// The next step of a random script. `names` has the transcripts, and `now` is the time of the service.
function randomStep(names, hasLedger, listCount) {
  const { now } = run, seconds = Math.floor(now / 1000) - int(5000);
  const some = () => many(() => int(listCount), int(3)).filter((at, index, all) => all.findIndex((other) => run.lists[other].machineId === run.lists[at].machineId) === index);
  const old = names.length && chance(0.7) ? pick(names) : null;
  const local = [
    [5, () => { const [name, content] = transcript(now); return ['write', name, content, seconds]; }], [2, () => { const [name, script] = database(now); return ['sql', name, script.join('\n'), seconds]; }],
    [2, () => old && ['append', old, text([old.includes('claude') ? claudeLine(now) : old.includes('codex') ? codexLines(now)[1] : piLine(now)]), Math.floor(now / 1000)]],
    [1, () => old && ['remove', old]], [1, () => old?.includes('codex/sessions/') && ['write', old.replace('sessions/2026/10', 'archived_sessions'), text(codexLines(now)), seconds]],
    [2, () => ['clock', pick([30_000, 61_000, 5 * MINUTE, HOUR, DAY])]], [5, () => ['refresh']], [9, () => ['report', pick(PERIODS), some(), chance(0.5)]], [3, () => ['hourly', pick(PERIODS), chance(0.5)]],
    [1, () => ['ready']], [1, () => ['set', 'machine', { machineId: pick([IDS[0], IDS[0], IDS[1], '']), name: pick(NAMES) }]], [1, () => ['set', 'rates', pick([RATES, RATES, null, { 'claude-test-5': RATES['gpt-test-1'] }])]],
    [1, () => ['set', 'sources', pick([SOURCES, SOURCES, SOURCES.slice(0, 2), SOURCES.map((item, at) => ({ ...item, enabled: at > 1 })), null])]],
    // In a long run, a few steps after mode 0500 of `cache/usage` can differ: the save of the prices repairs the mode while the scan reads its cache.
    [3, () => { const folder = pick(['config/usage', 'cache/usage', 'config/usage/backups', 'saved']); return run.files[folder] && ['mode', folder, pick([0o500, 0o700])]; }],
    [1, () => ['place', `cache/usage/${pick(['usage-cache.json.gz', 'usage-sessions.json.gz', 'usage-model-rates.json'])}`, pick(DAMAGED)]], [3, () => ['start', OPTIONS()]],
  ];
  const withLedger = [
    [4, () => ['pass', pick([MINUTE, 2 * MINUTE, 10 * MINUTE, HOUR])]], [2, () => ['export', some()]], [3, () => ['import', chance(0.9) ? exportFile(now) : { format: 'asb-usage-export' }]], [1, () => ['flush']], [2, () => ['stop']], [1, () => ['refreshAndStop']], [3, () => ['begin']],
    [2, () => ['set', 'busy', chance(0.4)]], [2, () => ['set', 'changes', int(5)]], [2, () => ['set', 'members', some()]],
    [2, () => ['place', LEDGER, JSON.stringify(ledgerFile(now))]], [1, () => ['place', LEDGER, pick(DAMAGED)]], [1, () => ['folder', LEDGER]], [1, () => ['link', LEDGER, `${ROOT}/missing`]],
    [1, () => ['place', TIERS, pick([...DAMAGED, `{"version":1,"fromMs":${BASE - 100 * HOUR - 30 * MINUTE}}`, '{"version":1,"fromMs":1.5}'])]], [1, () => ['remove', TIERS]],
    [2, () => ['backupBegin']], [3, () => ['backupStatus']], [2, () => ['backupSave', chance(0.9) ? settings() : { enabled: true }]], [3, () => ['backupRun']], [1, () => ['backupTwice']], [2, () => ['backupCheck']], [1, () => ['backupStop']],
    [1, () => ['folder', 'config/usage/backups/asb-usage-engine-a-aaaaaaaa-2026-10-01.json']], [1, () => ['place', `config/usage/backups/asb-usage-x-aaaaaaaa-2026-10-${10 + int(20)}.json`, 'x']],
    [1, () => ['place', 'config/usage/usage-backup.json', pick([...DAMAGED, JSON.stringify({ version: 1, ...settings() })])]],
  ];
  const choices = hasLedger ? [...local, ...withLedger] : local;
  for (;;) {
    let at = random() * choices.reduce((sum, [weight]) => sum + weight, 0);
    const made = choices.find(([weight]) => (at -= weight) < 0)[1]();
    if (made) return made;
  }
}

const scripts = [];
/// Clears the folder and gives the function that runs a step and keeps its row.
async function begin(lists) {
  for (const name of ['config/usage/backups', 'config/usage', 'cache/usage', 'other/usage', 'saved']) await fs.chmod(full(name), 0o700).catch(() => {});
  await fs.rm(ROOT, { recursive: true, force: true });
  await fs.mkdir(ROOT, { recursive: true, mode: 0o700 });
  await fs.mkdir(full('saved'), { mode: 0o755 });
  state.timers.clear();
  run = { now: BASE, machine: { machineId: IDS[0], name: 'engine-a' }, members: [], busy: false, changes: 0, sources: SOURCES, rates: RATES, logs: [], files: {}, lists: lists.map((item) => structuredClone(item)), usage: null, backup: null };
  const rows = [];
  return { rows, add: async (made) => { rows.push([made, ...await step(made)]); } };
}
for (let script = 0; script < count; script += 1) {
  const lists = many(() => member(BASE), 4);
  const { rows, add } = await begin(lists);
  await add(['zone', pick(ZONES)]);
  for (let at = int(5); at >= 0; at -= 1) { const [name, content] = transcript(BASE); await add(['write', name, content, BASE / 1000 - int(9999)]); }
  if (chance(0.5)) await add(['place', LEDGER, JSON.stringify(ledgerFile(BASE))]);
  await add(['start', { ...OPTIONS(), ledger: chance(0.9) }]);
  for (let at = 0; at < 24; at += 1) {
    const names = rows.filter(([[name]]) => name === 'write').map(([[, name]]) => name);
    const present = [];
    for (const name of new Set(names)) if (await fs.stat(full(name)).catch(() => null)) present.push(name);
    await add(randomStep(present, rows.findLast(([[name]]) => name === 'start')[0][1].ledger, lists.length));
  }
  scripts.push(JSON.stringify([lists, rows]));
}

// ---- Fixed scripts. ----
const START = { ledger: true, maxFiles: 10_000, cache: 'cache' };
const NOTED = Math.floor(BASE / 1000) - 60;
const claudeText = (id) => text([{ type: 'assistant', timestamp: iso(BASE - HOUR), requestId: `r-${id}`, message: { id: `m-${id}`, model: 'claude-test-5', content: [], usage: { input_tokens: 7, output_tokens: 1 } } }]);
const openCode = (name, model) => ['sql', `home/${name}/opencode.db`, `create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text);
insert into session_message values ('${name}', 'ses_1', 'assistant', 0, ${BASE - HOUR}, ${BASE - HOUR}, '${JSON.stringify({ model, tokens: { input: 5, output: 4 } })}');`, NOTED];
const SHOW = [['report', '7d', [], false], ['hourly', '24h', false]];
const NESTED = [source('claude-desktop-code', 'claude-app', 'claude'), source('claude-desktop-code', 'claude-app', 'claude/project'), source('codex', 'codex'), source('codex', 'codex/sessions')];
const [ONE, TWO] = ['oc-one', 'oc-two'].map((name) => source('opencode', name));
const endless = { app: 'claude', model: 'free-test', tokens: { uncached: 1.7e308, cacheRead: 0, cacheWrite: 0, output: 0 } };
const FIXED = [
  // A folder in another one, in both orders, and one folder two times: a file that two sources list counts two times.
  ...[NESTED, NESTED.toReversed(), [NESTED[0], NESTED[0]]].map((sources) => [[], [['set', 'sources', sources], ['write', `home/claude/project/${uuid(1)}.jsonl`, claudeText(1), NOTED],
    ['write', `home/codex/sessions/sessions/rollout-${uuid(2)}.jsonl`, text(codexLines(BASE)), NOTED], ['start', START], ...SHOW, ['refresh'], ...SHOW,
    ['write', `home/claude/project/${uuid(3)}.jsonl`, claudeText(3), NOTED], ['refresh'], ...SHOW, ['start', { ...START, maxFiles: 1 }], ['refresh'], ...SHOW]]),
  // Another order of two databases with the same session: the models keep their order until a database changes.
  [[], [openCode('oc-one', 'm-one'), openCode('oc-two', 'm-two'), ['set', 'sources', [ONE, TWO, SOURCES[0]]], ['start', START], ['refresh'], ...SHOW, ['set', 'sources', [TWO, ONE, SOURCES[0]]],
    ['write', `home/claude/project/${uuid(1)}.jsonl`, claudeText(1), NOTED], ['clock', 6 * MINUTE], ['refresh'], ...SHOW, ['pass', 2 * MINUTE], openCode('oc-one', 'm-new'), ['clock', 6 * MINUTE], ['refresh'], ...SHOW]],
  // The scan of a report starts before its price load, whose save makes the cache folder private: the scan does not read the cache of an open folder.
  [[], [['write', `home/claude/project/${uuid(1)}.jsonl`, claudeText(1), NOTED], ['start', START], ['hourly', '24h', false], ['pass', 10 * MINUTE], ['mode', 'cache/usage', 0o755], ['report', '7d', [], false]]],
  // Endless tokens of a model with the price 0 have a NaN cost.
  [[{ machineId: IDS[1], name: 'laptop', state: 'online', lastReportAtMs: BASE, sessions: [], usage: [{ ...endless, hourMs: BASE - 30 * MINUTE - HOUR }, { ...endless, hourMs: BASE - 30 * MINUTE - 2 * HOUR },
    { app: 'claude', model: 'claude-test-5', hourMs: BASE - 30 * MINUTE - HOUR, tokens: { uncached: 5, cacheRead: 0, cacheWrite: 0, output: 0 } }] }],
  [['set', 'rates', { ...RATES, 'free-test': { input_cost_per_token: 0, output_cost_per_token: 0 } }], ['start', START], ['refresh'], ...['7d', '7d', '24h', 'all'].map((period) => ['report', period, [0], false])]],
];
for (const [lists, steps] of FIXED) {
  const { rows, add } = await begin(lists);
  for (const made of [['zone', 'UTC'], ...steps]) await add(made);
  scripts.push(JSON.stringify([lists, rows]));
}
for (const name of ['config/usage/backups', 'config/usage', 'cache/usage', 'other/usage', 'saved']) await fs.chmod(full(name), 0o700).catch(() => {});
await fs.rm(ROOT, { recursive: true, force: true });
process.stdout.write(`{ "base": ${BASE}, "sources": ${JSON.stringify(SOURCES)}, "rates": ${JSON.stringify(RATES)}, "scripts": [\n${scripts.join(',\n')}\n] }\n`);
