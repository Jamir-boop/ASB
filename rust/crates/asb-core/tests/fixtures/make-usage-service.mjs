// Makes usage-service.json: the results of the baseline usage ledger (src/usage-ledger.mjs) and of the pure parts of src/activity-usage.mjs for fixed and
// random made-up input (always the same input). The parts that are inside `createActivityUsage` run through it, with a ledger file and no transcripts.
// Use: LANG=en_US.UTF-8 ASB_BASELINE=<baseline folder> node make-usage-service.mjs [<cases for each table>] > usage-service.json
// A larger count or another SEED gives a longer check: `ASB_USAGE_SERVICE_VALUES=<file> cargo test -p asb-core --test baseline usage_service_values`.
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const count = Number(process.argv[2] ?? 60);
const { createActivityUsage, MAX_HOURLY_RECORDS, sessionIdOf } = await load('activity-usage.mjs');
const { encodeLedger, exportDocument, loadLedger, mergeRecords, readExport, rekeyRecords, validRecord } = await load('usage-ledger.mjs');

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
const many = (make, times = count) => Array.from({ length: times }, make);
const chance = (part) => random() < part;

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const NOW = Date.parse('2026-10-20T12:30:00Z');
const AT = Date.parse('2026-10-20T10:00:00Z');
const FIRST = Date.UTC(2020, 0, 1);
const work = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-usage-service-values-'));

const APPS = ['pi', 'pi', 'opencode', 'mcode', 'antigravity', 'codex', 'claude'];
const MODELS = ['m', 'm', 'm[1h]', 'm[200k+]', 'm[272k+,1h]', 'M', 'Tools/summaries', 'caf\u00e9', '\ud83d\ude00', '\uff5e', 'n'];
const COUNTS = [0, 0, 1, 2, 5, 100, 130, 250_000];
const counts = () => many(() => pick(COUNTS), 4);
const tuple = (hours = 2) => [AT - int(hours) * HOUR, pick(APPS), pick(MODELS), ...counts()];
const recordOf = ([hourMs, app, model, uncached, cacheRead, cacheWrite, output]) => ({ hourMs, app, model, tokens: { uncached, cacheRead, cacheWrite, output } });
const tupleOf = ({ hourMs, app, model, tokens }) => [hourMs, app, model, tokens.uncached, tokens.cacheRead, tokens.cacheWrite, tokens.output];
const mapOf = (tuples) => { const records = new Map(); mergeRecords(records, tuples.map(recordOf)); return records; };

// ---- The re-key and the merge, in the order of the map. ----
const rekey = many(() => {
  const old = many(tuple, int(12)), fresh = many(tuple, int(8));
  const records = mapOf(old);
  const changed = rekeyRecords(records, fresh.map(recordOf));
  const rekeyed = [...records.values()].map(tupleOf);
  const grew = mergeRecords(records, fresh.map(recordOf));
  return [old, fresh, changed, rekeyed, grew, [...records.values()].map(tupleOf)];
}, count * 10);

// ---- The ledger file and the export file: valid, mutated, and at each limit. ----
const NASTY = [null, '', 'x', '12', -1, 0, -0, 0.5, 1, '@INF', 2 ** 53, 2 ** 53 - 1, true, [], {}, [1], { a: 1 }];
const json = (value) => JSON.stringify(value).replaceAll('"@INF"', '1e999');
function mutate(value, part) {
  if (chance(part)) return pick(NASTY);
  if (Array.isArray(value)) return value.map((item) => mutate(item, part));
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, mutate(item, part)]));
  return value;
}
const SELF = 'a'.repeat(16);
const IDS = [SELF, 'b'.repeat(16), 'c'.repeat(16), '0123456789abcdef'];
const NAMES = ['desk', 'Desk', 'laptop', 'LAPTOP', 'home-LP', 'ThisPC', 'x'.repeat(32)];
const LIMIT_TUPLES = [
  ...[FIRST - HOUR, FIRST, FIRST + 1, AT + 1, AT - 0.5, NOW + DAY - 30 * 60_000, NOW + DAY - 30 * 60_000 + HOUR, 2 ** 53, 1e300, -HOUR, String(AT), null].map((hour) => [hour, 'pi', 'm', 1, 2, 3, 4]),
  ...['', 'a', '1', '-a', 'a-', 'A', 'a_b', 'a.b', `a${'b'.repeat(63)}`, `a${'b'.repeat(64)}`, 'a\n', '\u00e9', 5, null].map((app) => [AT, app, 'm', 1, 2, 3, 4]),
  ...['', ' ', '\u001f', '\u0020', '\u007f', '\u0085', 'a\nb', 'x'.repeat(200), 'x'.repeat(201), '\ud83d\ude00'.repeat(200), '\ud83d\ude00'.repeat(201), '\ud83d', '\ud83d'.repeat(200), 5, null].map((model) => [AT, 'pi', model, 1, 2, 3, 4]),
  ...[-1, 0, -0, 0.5, 1, 2 ** 53 - 1, 2 ** 53, '1', null, '@INF', [], true].flatMap((value) => [3, 4, 5, 6].map((at) => [AT, 'pi', 'm', 1, 2, 3, 4].with(at, value))),
  [], [AT, 'pi', 'm', 1, 2, 3], [AT, 'pi', 'm', 1, 2, 3, 4, 5], {}, null, 'x',
];
const NAME_LIMITS = ['', 'a', 'A1', '-a', '.a', '_a', 'a b', 'a-._', 'x'.repeat(32), 'x'.repeat(33), 'a\n', '\u00e9', 5, null];
const ID_LIMITS = ['', '0'.repeat(15), '0'.repeat(16), '0'.repeat(17), 'A'.repeat(16), 'g'.repeat(16), `${'a'.repeat(16)}\n`, null, true, {}];
const machineOf = (extra = {}) => ({ machineId: pick(IDS), name: pick(NAMES), exportedAtMs: pick([0, 1, AT, NOW]), records: many(tuple, int(4)), ...extra });
const ledgerOf = (records = many(tuple, int(8)), machines = many(() => machineOf(), int(4)), own = {}) => ({ version: 1, self: { machineId: SELF, name: 'desk', records, ...own }, machines });
const ledgerValues = [null, [], {}, 'x', 5, ledgerOf([], []), { ...ledgerOf(), version: 2 }, { ...ledgerOf(), version: '1' }, { ...ledgerOf(), extra: 1 }, { version: 1, self: ledgerOf().self }, ledgerOf([], {}), ledgerOf([], null), ledgerOf([], [null]),
  ...LIMIT_TUPLES.flatMap((record) => [ledgerOf([record], []), ledgerOf([], [machineOf({ records: [record] })])]),
  ...NAME_LIMITS.flatMap((name) => [ledgerOf([], [machineOf({ name })]), ledgerOf([], [], { name })]), ...ID_LIMITS.flatMap((machineId) => [ledgerOf([], [machineOf({ machineId })]), ledgerOf([], [], { machineId })]),
  ...[-1, -0, 0, 0.5, 2 ** 53 - 1, 2 ** 53, '1', null].map((exportedAtMs) => ledgerOf([], [machineOf({ exportedAtMs })])), ledgerOf([], [machineOf({ extra: 1 })]), ledgerOf([], [], { extra: 1 }),
  ...many(() => chance(0.4) ? ledgerOf() : mutate(ledgerOf(), 0.01), count * 4)];
const file = path.join(work, 'ledger.json');
const ledgers = [];
for (const text of ['', '{', '\ufeff{}', `${json(ledgerOf([], []))} `, ...ledgerValues.map(json)]) {
  await fs.writeFile(file, text);
  const lines = [];
  const { ledger } = await loadLedger(file, { now: () => NOW, log: (line) => lines.push(line) });
  ledgers.push([text, lines.length ? null : JSON.stringify(encodeLedger(ledger))]);
}
const exportOf = (machines = many(() => ({ machineId: pick(IDS), name: pick(NAMES), records: many(tuple, int(4)) }), 1 + int(4)), extra = {}) => ({ format: 'asb-usage-export', version: 1, exportedAtMs: AT, machines, ...extra });
const one = (extra = {}) => [{ machineId: SELF, name: 'desk', records: [], ...extra }];
const exports = [null, [], {}, 5, exportOf([]), exportOf({}), exportOf([null]), exportOf(many(() => one()[0], 64)), exportOf(many(() => one()[0], 65)), exportOf(one({ extra: 1 })), exportOf(one(), { extra: 1 }), exportOf(one(), { format: 'x' }), exportOf(one(), { version: 2 }), exportOf(one(), { version: 1.5 }),
  ...[-1, 0, 1, 1.5, 2 ** 53 - 1, 2 ** 53, '5', null].map((exportedAtMs) => exportOf(one(), { exportedAtMs })), ...LIMIT_TUPLES.map((record) => exportOf(one({ records: [record] }))), ...NAME_LIMITS.map((name) => exportOf(one({ name }))), ...ID_LIMITS.map((machineId) => exportOf(one({ machineId }))),
  exportOf(one({ machineId: [SELF] })), exportOf(one({ machineId: 1234567890123456 })), ...many(() => chance(0.4) ? exportOf() : mutate(exportOf(), 0.01), count * 3)].map((value) => {
  const text = json(value);
  let result = null;
  try { result = JSON.stringify(exportDocument(1, readExport(JSON.parse(text), NOW).map((machine) => ({ ...machine, records: [...machine.records.values()] })))); } catch (error) { if (error.statusCode !== 400) throw error; }
  return [text, NOW, result];
});

// ---- The ledger inside the service. ----
let folders = 0;
async function serviceOf(ledger, self) {
  const root = path.join(work, String(folders += 1));
  const ledgerFile = path.join(root, 'usage', 'usage-ledger.json');
  await fs.mkdir(path.dirname(ledgerFile), { recursive: true, mode: 0o700 });
  await fs.writeFile(ledgerFile, ledger, { mode: 0o600 });
  const usage = createActivityUsage({ machine: self, cacheDir: path.join(root, 'cache'), homeDir: root, env: {}, now: () => NOW, ledgerFile, fetch: async () => { throw new Error('offline'); },
    log: (line) => { throw new Error(line); }, timers: { setTimeout: () => null, clearTimeout: () => {} } });
  await usage.ready();
  return { usage, text: async () => { await usage.idle(); await usage.pricesIdle(); await usage.flush(); return fs.readFile(ledgerFile, 'utf8'); },
    tiers: async () => JSON.parse(await fs.readFile(path.join(path.dirname(ledgerFile), 'usage-tiers.json'), 'utf8')) };
}
async function canonical(value) {
  await fs.writeFile(file, JSON.stringify(value));
  return JSON.stringify(encodeLedger((await loadLedger(file)).ledger));
}
const SELF_NAMES = ['desk', 'Desk', 'This PC', 'THISPC', '', '\u00c4desk', '-.laptop', 'x'.repeat(40), '\ud83d\ude00'];

// The current ID and name of this machine: [ledger, ID, name, ledger after the load].
const adopt = [];
for (const machineId of [...many(() => pick(IDS), count), '']) {
  const ledger = await canonical(ledgerOf(undefined, undefined, { machineId: pick(['', SELF, pick(IDS)]), name: pick(SELF_NAMES) }));
  const name = pick(SELF_NAMES);
  adopt.push([ledger, machineId, name, await (await serviceOf(ledger, { machineId, name })).text()]);
}

// The start of the tier tags: [ledger, start].
const tiers = [];
const TAGS = ['', '', '[1h]', '[200k+]', '[1h][1m]', '[1h] ', '[272k+,1h]'];
for (const size of [0, ...many(() => int(4))]) {
  const ledger = await canonical(ledgerOf(many(() => [pick([FIRST, AT - int(50) * HOUR, AT + 5 * DAY]), pick(APPS), `m${pick(TAGS)}`, 1, 0, 0, 0], size), undefined));
  tiers.push([ledger, (await (await serviceOf(ledger, { machineId: '', name: '' })).tiers()).fromMs]);
}

// The replies of members in the saved ledger: [ledger, replies, ledger after them]. `fill` copies of the first record make a full reply.
const MEMBER_HOURS = [AT, AT, AT - HOUR, AT + 60_000, FIRST - HOUR, NOW + DAY - 30 * 60_000, NOW + DAY + 30 * 60_000, 0, -HOUR, 1e17, 0.5];
const memberRecord = () => {
  const record = recordOf([pick(MEMBER_HOURS), pick([...APPS, 'Bad App', '']), pick([...MODELS, '', 'a\nb']), ...counts()]);
  if (chance(0.05)) record.tokens[pick(['uncached', 'output'])] = pick([0.5, 2 ** 53, 1e300]);
  return record;
};
const memberOf = (extra = {}) => ({ machineId: pick([...IDS, 'C'.repeat(16), 'short', '']), name: pick([...NAMES, '-bad', '']), state: pick(['online', 'offline']), lastReportAtMs: pick([0, -5, 0.5, AT, AT, NOW, 2 ** 53]), usage: many(memberRecord, int(8)), ...extra });
const usageOf = ({ usage, fill = 0 }) => fill ? [...usage, ...Array(fill).fill(usage[0])] : usage;
const keep = [];
const full = (extra) => { const usage = [recordOf([AT, 'pi', 'm', 5, 0, 0, 0]), recordOf([AT - HOUR, 'pi', 'm', 5, 0, 0, 0]), recordOf([AT, 'claude', 'm', 1, 0, 0, 0])]; return { ...memberOf({ machineId: IDS[1], name: 'laptop', usage }), fill: MAX_HOURLY_RECORDS - 3 + extra }; };
const KEEP_OLD = [IDS[1]].map((machineId) => ({ machineId, name: 'laptop', exportedAtMs: 0, records: [[AT, 'pi', 'm[1h]', 5, 0, 0, 0], [AT - HOUR, 'pi', 'm[1h]', 5, 0, 0, 0]] }));
for (const fixed of [[full(0)], [full(-1)], ...many(() => null, count * 2)]) {
  const ledger = await canonical(fixed ? ledgerOf([], KEEP_OLD) : ledgerOf());
  const members = fixed ?? many(() => memberOf(), 1 + int(3));
  const service = await serviceOf(ledger, { machineId: SELF, name: 'desk' });
  service.usage.report('24h', members.map((member) => ({ ...member, usage: usageOf(member) })));
  keep.push([ledger, members, await service.text()]);
}

// The records of the members and the machines that only the ledger has: [ledger, members, their part of the export, the report machines].
const others = [];
for (const _ of many(() => null, count * 2)) {
  const ledger = await canonical(ledgerOf(undefined, many(() => machineOf(), int(6))));
  const members = IDS.slice(1).filter(() => chance(0.4)).map((machineId) => memberOf({ machineId }));
  const service = await serviceOf(ledger, { machineId: SELF, name: 'desk' });
  const document = await service.usage.exportAll(members);
  const { machines } = service.usage.report('all', members);
  others.push([ledger, members, JSON.stringify({ ...document, machines: document.machines.slice(1) }), machines.slice(1 + members.length)]);
  await service.text();
}

// An import: [ledger, export file, ledger after it].
const imports = [];
for (const _ of many(() => null, count * 2)) {
  const ledger = await canonical(ledgerOf());
  const document = exportOf(undefined, { exportedAtMs: pick([1, AT, NOW]) });
  const service = await serviceOf(ledger, { machineId: SELF, name: 'desk' });
  await service.usage.importAll(document);
  imports.push([ledger, document, await service.text()]);
}

const UUID = '01234567-89ab-cdef-0123-456789ABCDEF';
const sessionIds = ['codex', 'claude', 'grok', 'pi'].flatMap((app) => [`/r/s/rollout-${UUID}.jsonl`, `/r/s/${UUID}.jsonl.zst`, `/r/s/x${UUID}.jsonl`, `/r/s/${UUID}x.jsonl`, `/r/s/${UUID}.zst.jsonl`, `/r/s/${UUID}.jsonl.jsonl`, `/r/s/${UUID}`, `/r/s/${UUID.replace('-', 'x')}.jsonl`, `/r/s/${UUID.replace('a', 'g')}.jsonl`,
  '/r/s/subagents/agent-a.jsonl', '/r/s/subagents/x/agent-a.jsonl', '/r/s/Subagents/agent-a.jsonl', '/subagents/a.jsonl', '/a.jsonl', '/r/.jsonl', '/r/s/.zst', '/r/s/\u00e9\ud83d\ude00.jsonl', `/r/s/\u00e9${UUID.slice(1)}.jsonl`, '/r/s/updates.jsonl', '/r/a.zst/b.jsonl']
  .map((name) => [name, app, sessionIdOf(name, app)]));
const valid = LIMIT_TUPLES.filter((item) => Array.isArray(item) && item.length === 7 && typeof item[0] === 'number' && typeof item[1] === 'string' && typeof item[2] === 'string' && item.slice(3).every((value) => typeof value === 'number'))
  .flatMap((item) => [NOW, AT - 5 * HOUR].map((nowMs) => [item, nowMs, validRecord(recordOf(item), nowMs)]));

await fs.rm(work, { recursive: true, force: true });
const tables = { rekey, ledgers, exports, adopt, tiers, keep, others, imports, sessionIds, valid };
process.stdout.write(`{\n${Object.entries(tables).map(([name, rows]) => `${JSON.stringify(name)}: [\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',\n')}\n}\n`);
