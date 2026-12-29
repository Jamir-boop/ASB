// Makes usage.json: the results of the baseline usage modules (src/usage-*.mjs) for fixed and random made-up input (always the same input).
// Use: LANG=en_US.UTF-8 ASB_BASELINE=<baseline folder> node make-usage.mjs [<cases for each table>] > usage.json
// A larger count or another SEED gives a longer check: `ASB_USAGE_VALUES=<file> cargo test -p asb-core --test baseline usage_values`.
import { promises as fs } from 'node:fs';
import { createHash } from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { pathToFileURL } from 'node:url';
import zlib from 'node:zlib';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const count = Number(process.argv[2] ?? 20);
const { aggregateBuckets, aggregateHourly, memberSessions, periodBuckets, priceSessions, sessionSums, splitHours, topSessions, USAGE_PERIODS, validSessions } = await load('usage-aggregation.mjs');
const { readAntigravityUsage } = await load('usage-antigravity.mjs');
const { parseClaudeLine } = await load('usage-claude.mjs');
const { initialCodexScanState, parseCodexLine } = await load('usage-codex.mjs');
const { parseGrokLine } = await load('usage-grok.mjs');
const { readMcodeUsage } = await load('usage-mcode.mjs');
const { readOpenCodeUsage } = await load('usage-opencode.mjs');
const { parsePiLine } = await load('usage-pi.mjs');
const { modelMaker, lookupRate, parseRateTable, priceTokens, rateTableFromModels, rateTableModels, roundUsd, tierModel } = await load('usage-pricing.mjs');
const { decodeScanCache, decodeUsageSessions, encodeScanCache, encodeUsageSessions, loadUsageCache, pathKey, saveUsageCache, saveUsageSessions, scanFile } = await load('usage-scan-cache.mjs');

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
const words = (list, max) => many(() => pick(list), int(max + 1)).join('');
const chance = (part) => random() < part;

const work = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-usage-values-'));
const AT = Date.parse('2026-10-20T10:00:00Z');
const iso = (offset = 0) => new Date(AT + offset).toISOString();
const sha = (value) => createHash('sha256').update(value).digest('hex');

// JSON text can hold what JSON.stringify cannot write: @INF becomes a number that is too large.
const NASTY = [null, undefined, '', 'x', '12', -1, 0, -0, 0.5, 1, 7.9, '@INF', '@-INF', 2 ** 53, 2 ** 53 - 1, 1e300, true, false, [], {}, [1], { a: 1 }];
const json = (value) => (JSON.stringify(value) ?? 'null').replaceAll('"@INF"', '1e999').replaceAll('"@-INF"', '-1e999');
function mutate(value, part = 0.04) {
  if (chance(part)) return pick(NASTY);
  if (Array.isArray(value)) return value.map((item) => mutate(item, part));
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, mutate(item, part)]));
  return value;
}
const TIMES = ['2026-10-20T10:00:00Z', '2026-10-20T10:00:00.999Z', '2026-10-20', '2026-10-20 10:00', 'Tue, 20 Oct 2026 10:00:00 GMT', '1', '', 'bad', '1969-12-31T23:59:59Z', '+275760-09-13T00:00:00.001Z', 5, null];
const time = () => chance(0.15) ? pick(TIMES) : iso(int(20) * 400 - 500);
const TIERS = [null, null, 0, AT, AT + 1, AT + 3000];
const MODELS = ['gpt-test-1', 'claude-test-5', 'claude-x[1m]', 'mod\u00e9le-\ud83d\ude00', 'half-\ud83d', '<synthetic>', '', 'a'.repeat(300), 'a'.repeat(301), 'Model "q" \\ \u0001'];
const COUNTS = [0, 1, 5, 100, 4000, 66_818, 200_000, 200_001, 272_000, 272_001, 300_000];
const amount = () => pick(COUNTS);

// ---- The lines of each app. ----
const claudeRecord = () => ({ type: 'assistant', timestamp: time(), requestId: pick(['r1', 'r2', undefined]), message: { id: pick(['m1', 'm2', undefined]), model: pick(MODELS),
  usage: { input_tokens: amount(), cache_read_input_tokens: amount(), cache_creation_input_tokens: amount(), output_tokens: amount(),
    cache_creation: pick([undefined, null, { ephemeral_1h_input_tokens: amount() }, { ephemeral_1h_input_tokens: 5 }]) } } });
const list = (record) => record === null ? [] : Array.isArray(record) ? record : [record];
const option = (tiers) => tiers === null ? {} : { tiersFromMs: tiers };
const BROKEN = ['', 'null', '1', '"usage"', '[]', '{', '{"usage":1}', '[{"type":"assistant"}]', '1e999'];
const claude = [...BROKEN, ...many(() => json(mutate(claudeRecord())), count * 6)].map((line) => { const tiers = pick(TIERS); return [line, tiers, list(parseClaudeLine(line, null, option(tiers)))]; });

const grokRecord = () => {
  const usage = () => ({ inputTokens: amount(), cachedReadTokens: pick([0, 5, 100]), cacheCreationTokens: pick([0, 5.5]), outputTokens: pick([0, 0, 20]) });
  return { timestamp: pick([AT / 1000, AT, 1e12, 1e12 + 1, 0, -5, 1.5]), params: { sessionId: 's1', _meta: pick([undefined, null, { agentTimestampMs: AT + 0.5 }, { agentTimestampMs: AT }]),
    update: { sessionUpdate: 'turn_completed', prompt_id: pick(['p', undefined, '']), usage: { ...usage(), modelUsage: pick([undefined, null, [], {}, { b: usage(), 10: usage(), 2: usage(), '': usage() }, { [pick(MODELS)]: usage() }]) } } } };
};
const grok = [...BROKEN, ...many(() => json(mutate(grokRecord())), count * 4)].map((line) => [line, parseGrokLine(line)]);

const piUsage = () => ({ input: amount(), cacheRead: amount(), cacheWrite: pick([0, 3]), output: pick([0, 8]), ...(chance(0.2) ? { cost: pick([{}, null, [], { total: 1 }]) } : {}) });
const piEntry = () => {
  const type = pick(['message', 'message', 'message', 'usage', 'compaction', 'branch_summary', 'other']);
  const named = () => ({ provider: pick(['p', 'p\u00e9', '']), model: pick(MODELS), ...(chance(0.3) ? { responseModel: pick([...MODELS, null]) } : {}) });
  return { type, id: pick(['e1', 'e2', 'e"3', '\ud83d\ude00', '']), timestamp: time(), ...(type === 'message' ? { message: { role: pick(['assistant', 'assistant', 'toolResult', 'user']), ...named(), usage: piUsage() } } : { ...(chance(0.6) ? named() : {}), usage: piUsage() }) };
};
const pi = many(() => {
  const state = { model: '' };
  // A lone surrogate is no part of the key here: ASB 1.26 hashes the escape of JSON.stringify, and Rust hashes U+FFFD.
  const lines = [...many(() => json(mutate(piEntry(), 0.02)), 1 + int(8)), pick(BROKEN)].map((line) => line.replaceAll(/\\ud83d(?!\\)/g, 'x'));
  return [lines, lines.map((line) => parsePiLine(line, state)), state];
}, count * 2);

const counters = (input, cached, write, output, reasoning, total = input + output) => ({ input_tokens: input, cached_input_tokens: cached, cache_write_input_tokens: write,
  output_tokens: output, reasoning_output_tokens: reasoning, total_tokens: total });
function codexLines(length) {
  let total = counters(0, 0, 0, 0, 0);
  let offset = 0;
  return many(() => {
    offset += pick([1, 40, 999, 1000, 1001, 5000]);
    const timestamp = chance(0.05) ? pick(TIMES) : iso(offset);
    const kind = int(20);
    if (kind === 0) return json(mutate({ type: 'session_meta', timestamp, payload: { id: 'x', forked_from_id: pick(['parent', undefined, 5]), source: pick([undefined, 'cli', { subagent: { thread_spawn: { parent_thread_id: 'p' } } }, { subagent: null }]) } }));
    if (kind < 4) return json({ type: 'turn_context', timestamp, payload: pick([{ model: pick(MODELS) }, { model: 'gpt-test-1' }, {}, [], { model: 5 }]) });
    if (kind === 4) return pick(BROKEN);
    const cached = pick([0, 3, 10]), write = pick([0, 2]), input = cached + write + pick([0, 1, 100, 199_995, 272_001]), output = pick([0, 5, 20]);
    const last = counters(input, cached, write, output, pick([0, output]), chance(0.08) ? 1000 : undefined);
    const previous = total;
    if (!chance(0.1)) total = Object.fromEntries(Object.keys(total).map((key) => [key, total[key] + last[key]]));
    if (chance(0.05)) total = pick([last, counters(0, 0, 0, 0, 0)]);
    const trim = (usage) => chance(0.1) ? { input_tokens: usage.input_tokens, output_tokens: usage.output_tokens } : usage;
    return json(mutate({ type: 'event_msg', timestamp, payload: { type: 'token_count', info: { last_token_usage: trim(last), total_token_usage: pick([total, total, total, previous, undefined, null]) } } }, chance(0.1) ? 0.05 : 0));
  }, length);
}
const codex = many(() => {
  const state = initialCodexScanState();
  const tiers = pick(TIERS);
  const lines = codexLines(4 + int(20));
  if (chance(0.8)) lines.unshift(json({ type: 'turn_context', payload: { model: 'gpt-test-1' } }));
  return [lines, tiers, lines.map((line) => parseCodexLine(line, state, option(tiers))), state];
}, count * 3);

// ---- Files that grow, shrink, and change, and their entries of the disk cache. ----
const encoded = (entry, tiers) => JSON.stringify(encodeScanCache(new Map([['0'.repeat(64), entry]]), option(tiers)));
const lineOf = { codex: () => codexLines(1)[0], claude: () => json(mutate(claudeRecord(), 0.01)), grok: () => json(mutate(grokRecord(), 0.01)), pi: () => json(mutate(piEntry(), 0.01)).replaceAll(/\\ud83d(?!\\)/g, 'x') };
const files = [];
for (let at = 0; at < count * 2; at += 1) {
  const app = pick(Object.keys(lineOf));
  const file = path.join(work, `file-${at}.jsonl${chance(0.2) ? '.zst' : ''}`);
  const tiers = pick(TIERS);
  let bytes = Buffer.alloc(0);
  let entry;
  const steps = [];
  for (let step = 0; step < 1 + int(5); step += 1) {
    const kind = int(12);
    const text = many(lineOf[app], int(6)).map((line) => `${line}${pick(['\n', '\n', '\n', '\r\n', '\n\n', '\nplain "usage" text\n'])}`).join('');
    const added = Buffer.concat([Buffer.from(text), Buffer.from(chance(0.3) ? lineOf[app]() : ''), Buffer.from(chance(0.1) ? [0xff, 0xc3, 0x28, 0xf0, 0x9f, 10] : [])]);
    if (kind === 0) bytes = bytes.subarray(0, int(bytes.length + 1));
    else if (kind === 1) bytes = added;
    else if (kind === 2 && bytes.length) { bytes = Buffer.from(bytes); bytes[int(bytes.length)] = 32; } else bytes = Buffer.concat([bytes, added]);
    const content = file.endsWith('.zst') ? zlib.zstdCompressSync(bytes) : bytes;
    await fs.writeFile(file, content);
    const stats = {};
    entry = await scanFile(file, { size: content.length, mtimeMs: AT + step + 0.25 }, entry, app, { stats, ...option(tiers) });
    steps.push([content.toString('base64'), stats.bytesRead ?? 0, encoded(entry, tiers)]);
  }
  files.push([path.basename(file), app, tiers, steps]);
}

// ---- Cache documents of other versions, and damaged ones. ----
const documents = [];
for (const [, , tiers, steps] of files) {
  const text = steps.at(-1)[2];
  const document = JSON.parse(text);
  const [entry] = Object.values(document.files);
  const change = pick([() => {}, () => { document.files['0'.repeat(64)] = mutate(entry, 0.03); }, () => { document.files['1'.repeat(64)] = mutate(entry, 0.01); document.files.short = entry; },
    () => { document.version = pick([2, 3, '3', undefined]); }, () => { document.t = pick([null, undefined, 0, AT]); }, () => { document.fv = pick([undefined, null, {}, { codex: 2 }, { pi: null }, [], 'x']); },
    () => { document.models = pick([null, [], ['a'], [1], 'x']); }, () => { document.files['2'.repeat(64)] = pick([null, 5, 'x', [], {}]); }, () => { Object.assign(entry, pick([{ o: 0, gl: 0 }, { gl: 65 }, { gl: entry.o + 1 }, { tl: 9 }, { th: undefined }, { th: undefined, tl: undefined }, { o: 2 ** 53 }, { s: 0.5, m: -1 }, { gh: 'A'.repeat(32) }, { r: {} }, { cs: 1 }])); },
    () => { entry.r = [[0, 0, 1, 1, 1, 1], pick([[2, 0, 1, 1, 1, 1, ''], [2, 0, 1, 1, 1, 1, null], [2, 0, 1, 1, 1], [2, 9, 1, 1, 1, 1], [-1, 0, 1, 1, 1, 1], [1.5, 0, 1, 1, 1, 1], [2, 0, 1, 1, 1, '1'], [2 ** 53, 0, 1, 1, 1, 1], [2 ** 53 - 1, 0, 1, 1, 1, 1], [2, 0, 1, 1, 1, 1, 'k', 1]])]; }]);
  change();
  const changed = pick([(value) => value, (value) => value, (value) => value, (value) => value.replaceAll(':', ' : '), (value) => `${value}x`, (value) => value.slice(0, -1), (value) => value.replace(',', ',,')])(json(document));
  let result;
  try { result = JSON.stringify(encodeScanCache(decodeScanCache(JSON.parse(changed), option(tiers)), option(tiers))); }
  catch (error) { result = error instanceof SyntaxError ? JSON.stringify(encodeScanCache(new Map(), option(tiers))) : 'error'; }
  documents.push([changed, tiers, result]);
}
// A text that ends after the backslash of a text: the plain file of an old version with a `lastUsageSignature`, and one of this version.
for (const version of [1, 3]) {
  const document = { version, fv: { codex: 2 }, models: ['m'], files: { ['3'.repeat(64)]: { a: 'codex', cs: { lastUsageSignature: '{"input":1}' } } } };
  documents.push([json(document).split('{\\"')[0] + '{\\', null, JSON.stringify(encodeScanCache(new Map()))]);
}
// A key that occurs two times: the last value counts, but the text is JSON only when each earlier value is JSON too.
const fixedState = (usage) => ({ model: 'm', lastUsageSignature: null, lastCumulativeUsage: usage, malformedRecords: 0, sawSessionMeta: true, suppressingForkCopies: false, forkCopyAnchorMs: 0 });
const fixedText = (state) => JSON.stringify(encodeScanCache(new Map([['4'.repeat(64), { app: 'codex', size: 9, mtimeMs: 1.5, offset: 9, guardLength: 9, guardHash: 'a'.repeat(32), tailLength: 9, tailHash: 'b'.repeat(32),
  state, records: [[1, 'm', 1, 2, 3, 4, null]] }]])));
const decodedText = (text) => {
  let document = null;
  try { document = JSON.parse(text); } catch { /* No JSON: an empty cache. */ }
  return JSON.stringify(encodeScanCache(decodeScanCache(document)));
};
const plainText = fixedText(fixedState(null));
for (const [key, from] of [['version', '"version":'], ['fv', '"fv":'], ['models', '"models":'], ['files', '"files":'], ['4'.repeat(64), `"${'4'.repeat(64)}":`], ['cs', '"cs":']]) {
  for (const value of ['', '}', 'x', '01', '[1,]', '{"a":}', '{"a":1,"a":}', '"\\x"', '"\t"', '-', '1 2', 'null', '[]', '{"a":[{}]}', '1e999']) {
    const text = plainText.replace(from, `"${key}":${value},${from}`);
    documents.push([text, null, decodedText(text)]);
  }
}

// ---- The saved state of a Codex rollout whose cumulative counters lost a field or have another one, and the next events of the rollout. ----
const codexStates = [];
const savedUsage = counters(100, 40, 10, 20, 5);
const event = (last, total, offset) => json({ type: 'event_msg', timestamp: iso(offset), payload: { type: 'token_count', info: { last_token_usage: last, total_token_usage: total } } });
const sumOf = (a, b) => Object.fromEntries(Object.keys(a).map((key) => [key, a[key] + b[key]]));
const nextUsage = counters(50, 5, 1, 7, 2);
const grown = [event(nextUsage, sumOf(savedUsage, nextUsage), 1000), event(nextUsage, sumOf(sumOf(savedUsage, nextUsage), nextUsage), 2000)];
const legacy = [event(nextUsage, undefined, 1000), event(nextUsage, undefined, 2000), event(nextUsage, sumOf(savedUsage, nextUsage), 3000)];
const withoutField = (name) => Object.fromEntries(Object.entries(savedUsage).filter(([key]) => key !== name));
const renamed = (name) => Object.fromEntries(Object.entries(savedUsage).map(([key, value]) => [key === name ? `${key.slice(0, -1)}r` : key, value]));
const savedUsages = [null, savedUsage, {}, [], 5, { ...savedUsage, other: [1, 'x'] }, Object.fromEntries(Object.entries(savedUsage).reverse()), { input_tokens: 100, output_tokens: 20 }, { ...savedUsage, total_tokens: null },
  ...Object.keys(savedUsage).flatMap((name) => [withoutField(name), renamed(name)])];
for (const usage of savedUsages) {
  for (const lines of [grown, legacy, [event(savedUsage, savedUsage, 1000)], [event(nextUsage, savedUsage, 1000)], [event(counters(0, 0, 0, 0, 0), savedUsage, 1000)], []]) {
    for (const fork of [false, true]) {
      // Damage can also give the state another field or another order.
      const state = { ...fixedState(usage), suppressingForkCopies: fork, forkCopyAnchorMs: fork ? AT + 500 : 0 };
      const text = fixedText(usage?.other ? { tl: 9, ...Object.fromEntries(Object.entries(state).reverse()), th: ['x'] } : state);
      const [entry] = decodeScanCache(JSON.parse(text)).values();
      const records = entry ? lines.map((line) => parseCodexLine(line, entry.state)) : [];
      codexStates.push([text, lines, records, entry ? fixedText(entry.state) : null]);
    }
  }
}

// ---- The gzip files, with a surrogate pair on the border of two slices. ----
const gunzipped = async (file) => sha(zlib.gunzipSync(await fs.readFile(file)));
const savedCaches = [];
for (const shift of [0, 1]) {
  const emptyEntry = { app: 'claude', size: 1, mtimeMs: 1.5, offset: 0, guardLength: 0, guardHash: 'a'.repeat(32), state: null, records: [] };
  const cacheOf = (model) => new Map([['0'.repeat(64), { ...emptyEntry, records: [[1, model, 1, 2, 3, 4, null], [2, 'plain', 1, 0, 0, 5, 'key']] }]]);
  const before = JSON.stringify(encodeScanCache(cacheOf('@'))).indexOf('@');
  const cache = cacheOf(`${'x'.repeat(1024 * 1024 - 1 - before - shift)}\ud83d\ude00 end \ud83d\ude00`);
  const file = path.join(work, 'usage', 'usage-cache.json.gz');
  await saveUsageCache(file, cache);
  savedCaches.push([(await fs.readFile(file)).toString('base64'), await gunzipped(file), sha(JSON.stringify(encodeScanCache(cache))), sha(JSON.stringify(encodeScanCache(await loadUsageCache(file))))]);
}

const sessionPart = () => ({ app: pick(['codex', 'claude', 'opencode', 'antigravity', 'mcode']), model: pick(MODELS), session: pick(['s1', 's2', 's\ud83d\ude00', 'x'.repeat(300)]), atMs: AT + int(100) * 100_000,
  tokens: { uncached: int(100), cacheRead: 0.1 * int(9), cacheWrite: 0, output: int(5) } });
const sessionTexts = many(() => {
  const document = encodeUsageSessions(many(sessionPart, int(5)));
  pick([() => {}, () => {}, () => { document.version = 2; }, () => { document.parts.push(pick([null, [], [0, 0, 0, 1, 1, 1, 1, 1], [0, 0, 0, -1, 1, 1, 1, 1], [0, 0, 0, 1, 1, 1, 1, -1], [9, 0, 0, 1, 1, 1, 1, 1], [0, 0, 0, 1, 1, 1, 1, '1'], [0, 0, 0, 1.5, 1, 1, 1, 1], [0, 0, 0, 1, 1, 1, 1, 1, 1]])); },
    () => { document.sessions.push(pick(['', 'x'.repeat(301), 5])); }, () => { document.apps.push('other'); }, () => { document.parts = {}; }, () => { document.models = null; }])();
  const text = json(document);
  const parts = decodeUsageSessions(JSON.parse(text));
  return [text, parts, parts && JSON.stringify(encodeUsageSessions(parts))];
});
sessionTexts.push(['{"version":1,"apps":["codex"],"models":["a\\', null, null], ['{"version":1,"parts":[["\\', null, null], ['{"\\', null, null], ['["\\', null, null]);
for (const [text] of sessionTexts.slice(-4)) try { JSON.parse(text); throw new Error('This text must not be JSON.'); } catch (error) { if (!(error instanceof SyntaxError)) throw error; }
const fixedTokens = { uncached: 1, cacheRead: 2, cacheWrite: 3, output: 4 };
for (const name of ['version', 'apps', 'models', 'sessions', 'parts']) {
  for (const value of ['', 'x', '[1,]', '{"a":}', '2', '[null]']) {
    const text = json(encodeUsageSessions([{ app: 'codex', model: 'm', session: 's1', atMs: AT, tokens: fixedTokens }])).replace(`"${name}":`, `"${name}":${value},"${name}":`);
    let parts = null;
    try { parts = decodeUsageSessions(JSON.parse(text)); } catch { /* No JSON: no sessions. */ }
    sessionTexts.push([text, parts, parts && JSON.stringify(encodeUsageSessions(parts))]);
  }
}
const sessionsFile = path.join(work, 'usage', 'usage-sessions.json.gz');
const fixedParts = many(sessionPart, 20).map((part) => ({ ...part, model: 'gpt-test-1' }));
await saveUsageSessions(sessionsFile, fixedParts);
const savedSessions = [[(await fs.readFile(sessionsFile)).toString('base64'), await gunzipped(sessionsFile)]];

// ---- Prices. ----
const RATE_NAMES = ['input_cost_per_token', 'output_cost_per_token', 'cache_read_input_token_cost', 'cache_creation_input_token_cost', 'cache_creation_input_token_cost_above_1hr',
  'input_cost_per_token_above_200k_tokens', 'output_cost_per_token_above_200k_tokens', 'cache_read_input_token_cost_above_200k_tokens', 'cache_creation_input_token_cost_above_200k_tokens', 'cache_creation_input_token_cost_above_1hr_above_200k_tokens',
  'input_cost_per_token_above_272k_tokens', 'output_cost_per_token_above_272k_tokens', 'cache_read_input_token_cost_above_272k_tokens', 'cache_creation_input_token_cost_above_272k_tokens'];
const rates = () => Object.fromEntries(RATE_NAMES.flatMap((name, index) => index < 2 ? [[name, pick([1e-6, 3e-6, 1.25e-7])]] : chance(0.4) ? [[name, pick([1e-7, 3.75e-6, 0, 2e-6])]] : []));
const NAMES = ['glm-5.2', 'claude-test-4', 'maker-3', 'x-test', 'opus', 'Gemini-3', 'deepseek-test', 'caf\u00e9'];
const ENDINGS = ['', '', '', '-20250514', '-2025-06-01', '-20250601', '-2025060', '-preview', '-latest', '-thinking', '-free', ':free', '-latest-thinking', '-free-latest'];
const PREFIXES = ['', '', '', 'zai/', 'gemini/', 'deepseek/', 'r1/', 'r2/', 'r3/x/', '\uff5e/', '\ud83d\ude00/'];
const TAGS = ['', '', '', '[1m]', '[200k+]', '[272k+]', '[1h]', '[200k+,1h]', '[272k+,1h]', '[1h][1m]', '[1m][200k+]', '[300k+]'];
const name = () => pick(PREFIXES) + pick(NAMES) + pick(ENDINGS);
const priced = many(() => {
  const document = chance(0.05) ? pick([null, [], [rates()], 5, 'x', { ' ': rates() }]) : Object.fromEntries(many(() => [chance(0.1) ? ` ${name().toUpperCase()} ` : name(), mutate(rates(), 0.02)], 2 + int(14)));
  const text = json(document);
  const table = parseRateTable(JSON.parse(text));
  const models = json(mutate(rateTableModels(table), 0.01));
  const saved = rateTableFromModels(JSON.parse(models));
  return [text, JSON.stringify(rateTableModels(table)), many(() => {
    const model = pick(['', ' ']) + pick(PREFIXES) + pick(NAMES) + pick(ENDINGS) + pick(TAGS) + pick(['', ' ']);
    const tokens = { uncached: pick([amount(), random() * 1e6, 1e300]), cacheRead: amount(), cacheWrite: amount(), output: amount() };
    const rate = lookupRate(table, model);
    return [model, rate && [rate.input, rate.output, rate.cacheRead, rate.cacheWrite], tokens, priceTokens(table, model, tokens)];
  }, 12), models, JSON.stringify(rateTableModels(saved))];
});
const rounded = [0, 0.5e-6, 1.5e-6, -0.5e-6, -1.5e-6, 2.5e-6, 1e-20, -1e-20, 0.49999999999999994e-6, 1e300, 123456.7890125, ...many(() => (random() - 0.3) * 10 ** (int(12) - 8))].map((value) => [value, roundUsd(value)]);
const tiers = [0, 200_000, 200_001, 272_000, 272_001].flatMap((prompt) => [false, true].map((hour) => ['m', prompt, hour, tierModel('m', prompt, hour)]));
const makers = [...['claude', 'opus', 'opus-1', 'gpt-', 'gpt', 'o1', 'o1x', 'o1-x', 'o2', 'o3[1m]', 'chatgpt', 'codex-', 'codex', 'gemma', 'gemini', 'grok', 'mimo', 'kimi', 'moonshot', 'glm', 'qwen', 'deepseek', 'minimax', 'llama', 'muse-spark', 'mistral',
  'codestral', 'devstral', 'magistral', 'x/ GPT-1 ', 'a/b/claude', '\ufeffqwen', '[x]claude', ''], ...many(name)].map((model) => [model, modelMaker(model)]);

// ---- Buckets in four zones, on the days of a clock change and at the limits of each unit. ----
const bucketRows = [];
const starts = (values) => values.length <= 25 ? values : sha(values.join());
// Havana in 2025: the newer time zone data of a system has another rule for Cuba in 2026 than the data in Node.js 24.
const CLOCK = { 'America/Havana': ['2025-03-09T05:00:00Z', '2025-11-02T05:00:00Z'], 'Europe/Madrid': ['2026-03-29T01:00:00Z', '2026-10-25T01:00:00Z'], 'Asia/Kolkata': ['2026-06-01T18:30:00Z'], UTC: ['2026-01-01T00:00:00Z'] };
for (const [zone, changes] of Object.entries(CLOCK)) {
  process.env.TZ = zone;
  for (const change of changes) for (const shift of [-86_400_000, -3_600_000, -1, 0, 1, 1_799_999, 3_599_999, 3_600_000, 7_200_000, 90_061_001]) {
    const nowMs = Date.parse(change) + shift;
    for (const period of Object.keys(USAGE_PERIODS)) {
      const day = 86_400_000;
      const firsts = period !== 'all' ? [null] : [null, nowMs + 1, nowMs, nowMs - 1, ...[118, 119, 120, 121, 200, 729, 730, 731, 732].map((days) => nowMs - days * day), nowMs - int(2000) * day - int(day), nowMs - int(300) * day - int(day)];
      for (const firstMs of firsts) {
        const { unit, startsMs, endMs } = periodBuckets(period, nowMs, firstMs);
        bucketRows.push([zone, period, nowMs, firstMs, unit, startsMs.length, starts(startsMs), endMs]);
      }
    }
  }
}

// ---- Totals: the last digit of a sum depends on the order. ----
const APPS = ['codex', 'claude', 'opencode', 'Pi', 'pi', 'mcode'];
const PART_MODELS = ['claude-test-5', 'Claude-test-5', 'claude-test-5[1h]', 'gpt-test-1', 'gpt_test-1', 'caf\u00e9', 'cafe', '\ud83d\ude00', 'unknown', 'z-ai/glm'];
const tokenValue = () => pick([0, 0, 1, int(1000), int(1e6), random() * 1000, 0.1, 0.2]);
const tokensOf = () => ({ uncached: tokenValue(), cacheRead: tokenValue(), cacheWrite: tokenValue(), output: tokenValue() });
const totals = many(() => {
  const table = { 'claude-test-5': rates(), 'gpt-test-1': rates(), 'zai/glm': rates(), cafe: rates() };
  const rateTable = parseRateTable(table);
  const parts = many(() => ({ app: pick(APPS), model: pick(PART_MODELS), atMs: AT + int(80) * 900_000, tokens: tokensOf(), key: pick([null, null, 'k1', 'k2', '']), ...(chance(0.7) ? { session: pick(['s1', 's2', 's3', 'S1', '\ud83d\ude00', '\uff5e', '']) } : {}) }), int(40));
  const startsMs = [0, 1, 2, 3].map((index) => AT + index * 6 * 3_600_000 + pick([0, 0, 1_800_000]));
  const endMs = pick([AT + 24 * 3_600_000, Infinity]);
  const { sessions, none } = sessionSums(parts, startsMs[0], endMs);
  const named = sessions.map((session) => ({ ...session, title: pick(['Same', 'same', 'Title \ud83d\ude00', 'Title \uff5e']) }));
  const pricedSessions = priceSessions(named, rateTable);
  return [table, parts, startsMs, endMs === Infinity ? null : endMs, aggregateBuckets(parts, { startsMs, endMs, rates: rateTable }), aggregateHourly(parts, startsMs[0], endMs), splitHours(parts, startsMs, endMs),
    none, named, pricedSessions, topSessions(pricedSessions, 2), memberSessions(named)];
});
const memberTexts = many(() => {
  const model = () => ({ model: pick(['m', 'x'.repeat(300), 'x'.repeat(301), '', 'half-\ud83d']), tokens: tokensOf() });
  const sessions = many(() => ({ id: pick(['s1', 'x'.repeat(301), '', 's2']), app: 'codex', title: pick(['T', '', '\ud83d\ude00'.repeat(150), `${'\ud83d\ude00'.repeat(150)}x`]), models: many(model, pick([0, 1, 1, 2, 16, 17])), extra: 1 }), int(5));
  const text = json(chance(0.1) ? pick([null, {}, 'x', [null, [], 5]]) : mutate(sessions, 0.02));
  return [text, validSessions(JSON.parse(text))];
});

// ---- The databases: each row has the SQL text that makes them. ----
const sqlText = (value) => value === null ? 'null' : typeof value === 'number' ? String(value) : `'${value.replaceAll("'", "''")}'`;
async function databases(folder, scripts) {
  for (const [file, sql] of Object.entries(scripts)) {
    const target = path.join(folder, file);
    await fs.mkdir(path.dirname(target), { recursive: true });
    const database = new DatabaseSync(target);
    database.exec(sql);
    database.close();
    await fs.utimes(target, 1_790_000_000, 1_790_000_000);
  }
}
const openCode = [];
for (let at = 0; at < count; at += 1) {
  const scripts = {};
  const since = pick([0, AT, AT + 5.5]);
  for (const file of ['opencode.db', 'opencode-beta.db', 'opencode-A.db', 'other.db', 'opencode-.db'].filter(() => chance(0.5))) {
    const tables = [];
    for (const table of ['session_message', 'message'].filter(() => chance(0.7))) {
      const columns = ['id', 'data', ...(table === 'session_message' ? ['type'] : []), ...['time_created', 'session_id'].filter(() => chance(0.6))];
      tables.push(`create table ${table} (${columns.join()});`);
      let rowid = int(30) - 10;
      for (let row = 0; row < int(20); row += 1) {
        rowid += pick([1, 1, 1, 8, 20]);
        const data = { role: pick(['assistant', 'assistant', 'user']), sessionID: pick(['ses_1', undefined, '', 5]), time: pick([undefined, { created: AT + int(9) }, { created: `${AT}` }]),
          model: pick([undefined, 'text-model', { modelID: 'a', id: 'b' }, { id: 'b' }, 5]), modelID: pick([undefined, 'c', '']), tokens: { input: amount(), output: pick([0, 5, '7', 2.9]), reasoning: pick([0, 3, undefined, null]), cache: { read: amount(), write: pick([0, 1, 'x']) } } };
        const values = { id: pick([`'m${int(9)}'`, String(int(9)), 'null', "''", "x'31'", '1.0', '0.5']), data: chance(0.01) ? "'{broken'" : sqlText(json(mutate(data, 0.02))), type: pick(["'assistant'", "'assistant'", "'compaction'", "'user'"]),
          time_created: pick([String(AT + int(9)), 'null', `'${AT + 7}'`, "'x'", chance(0.05) ? '9007199254740992' : '1.5']), session_id: pick(["'ses_2'", 'null', "''", '7']) };
        tables.push(`insert into ${table} (rowid, ${columns.join()}) values (${rowid}, ${columns.map((column) => values[column]).join()});`);
      }
    }
    scripts[file] = tables.join('\n');
  }
  const folder = path.join(work, `opencode-${at}`);
  await databases(folder, scripts);
  const stats = {};
  openCode.push([scripts, since, await readOpenCodeUsage(folder, since, { stats }), stats.openCodePages ?? 0]);
}
// Gaps of more than 1,000 pages with no row, where the port goes on at the next row.
const openCodeGaps = [];
for (const rowids of [[-20_003, -5, 1, 2], [1, 8000, 8001, 16_100, 16_101], [1, 8008, 8009, 8010], [1, 8009, 8010, 8017, 8018], [3, 90_000, 90_009, 200_000], [5, 60_000]]) {
  const row = (table) => (rowid) => `insert into ${table} (rowid, ${table === 'message' ? 'id, data' : 'id, type, data'}) values (${rowid}, '${table}${rowid}', ${table === 'message' ? '' : `'${rowid % 5 ? 'assistant' : 'user'}', `}${sqlText(json({ role: rowid % 5 ? 'assistant' : 'user', modelID: `m${rowid}`, time: { created: AT }, tokens: { input: 1 } }))});`;
  const scripts = { 'opencode.db': ['create table session_message (id, type, data);', 'create table message (id, data);', ...rowids.map(row('session_message')), ...rowids.map(row('message'))].join('\n') };
  const folder = path.join(work, `opencode-gaps-${openCodeGaps.length}`);
  await databases(folder, scripts);
  openCodeGaps.push([scripts, await readOpenCodeUsage(folder, 0)]);
}
const mcode = [];
for (let at = 0; at < count; at += 1) {
  const rows = many(() => `insert into local_runtime_token_usage values (null, ${pick(["'s1'", "''", 'null', '5'])}, ${pick(["'m'", "'m/x'", "''", 'null', '5'])}, ${pick([AT, AT + 1.5, `'${AT + 3}'`, 'null', AT - 1])}, ${pick([amount(), "'12'", "'x'", 'null', "x'31'", -5])}, ${amount()}, ${pick([0, 2.5])}, ${amount()}, ${pick([0, 9e999, chance(0.05) ? 9007199254740992 : 4]).toString().replace('Infinity', '9e999')});`, int(8));
  const scripts = { 'v2/sqlite/runtime-state.sqlite': [`create table local_runtime_token_usage (id integer primary key, session_id, model, ts, input_tokens, output_tokens, reasoning_tokens, cache_read_tokens, cache_write_tokens${chance(0.05) ? '_other' : ''});`, ...rows].join('\n') };
  const folder = path.join(work, `mcode-${at}`);
  await databases(folder, scripts);
  const since = pick([0, AT, AT + 0.5]);
  mcode.push([scripts, since, await readMcodeUsage(folder, since)]);
}

const varint = (value) => { let rest = BigInt(value); const bytes = []; do { const byte = Number(rest & 127n); rest >>= 7n; bytes.push(byte + (rest > 0n ? 128 : 0)); } while (rest > 0n); return bytes; };
const num = (field, value) => [...varint(field * 8), ...varint(value)];
const bytes = (field, value) => [...varint(field * 8 + 2), ...varint(value.length), ...value];
const text = (field, value) => bytes(field, [...Buffer.from(value)]);
const stamp = () => [...num(1, pick([0, 1_790_000_000, 1_790_000_005])), ...num(2, pick([0, 999_999, 123_456_789]))];
const maybe = (part, make) => chance(part) ? make() : [];
const modelId = () => pick([0, 246, 312, 313, 329, 330, 281, 290, 333, 340, 1026, 1035, 1016, 1036, 1018, 1084, 777, 9999, 1532, 2 ** 53]);
const AGY_NAMES = ['Gemini Test (High)', 'Gemini Test Low', 'Claude 4.5 Sonnet (Thinking)', 'Claude Opus 4.6', 'claude-4.x-sonnet', 'claude-4-haiku-medium', 'antigravity-model-777', 'antigravity-model-0777', 'A (b) (c)', '(all)', 'a (b', 'a ()) ', ' \u00a0Padded\u2003Name\ufeff', '\ud83d\ude00 X', '', 'x) (y)', 'x-low-high'];
const agyUsage = () => [...maybe(0.4, () => num(1, modelId())), ...num(2, pick([0, 0, 10, 199_993, 272_000, 2n ** 53n, 2n ** 64n - 1n])), ...maybe(0.6, () => num(3, 20)), ...maybe(0.4, () => num(4, 3)), ...maybe(0.4, () => num(5, 4)), ...maybe(0.3, () => num(9, 15)), ...maybe(0.3, () => num(10, 9)),
  ...maybe(0.6, () => text(11, pick(['a', 'b', 'c', ' a ', '']))), ...maybe(0.3, () => text(12, pick(['a', 'b', 'd']))), ...maybe(0.2, () => text(7, pick(['a', 'e']))), ...maybe(0.1, () => [...varint(6 * 8 + 1), 1, 2, 3, 4, 5, 6, 7, 8, ...varint(8 * 8 + 5), 1, 2, 3, 4])];
const nameFields = (first, second) => [...maybe(0.6, () => text(first, pick(AGY_NAMES))), ...maybe(0.3, () => text(second, pick(AGY_NAMES)))];
const DAMAGE = [[10, 100], [0x80], [...Array(9).fill(0x80), 2], [...Array(9).fill(0x80), 1], Array(10).fill(0x80), [0, 1], [3], [4], [0x0d, 1], [9, 1, 2], [...text(19, 'x').slice(0, 3), 0xff], [0xa2, 1, 1, 0xff], [0x5a, 1, 0xff]];
const damaged = (blob) => chance(0.02) ? [...blob, ...pick(DAMAGE)] : chance(0.01) ? blob.slice(0, int(blob.length)) : blob;
const retries = (field) => maybe(0.2, () => many(() => bytes(field, chance(0.9) ? bytes(2, agyUsage()) : num(1, 1)), 1 + int(2)).flat());
const generation = () => damaged(chance(0.01) ? num(2, 1) : bytes(1, damaged([...bytes(4, damaged(agyUsage())), ...retries(17), ...nameFields(19, 21), ...maybe(0.4, () => num(3, modelId())), ...maybe(0.7, () => bytes(9, bytes(4, stamp())))])));
const step = () => damaged([...bytes(9, damaged(agyUsage())), ...retries(28), ...maybe(0.8, () => bytes(24, [...nameFields(12, 8), ...maybe(0.5, () => num(1, modelId()))])), ...maybe(0.6, () => bytes(8, stamp())), ...maybe(0.4, () => bytes(1, stamp()))]);
const blob = (value) => `x'${Buffer.from(value).toString('hex')}'`;
const antigravity = [];
for (let at = 0; at < count * 2; at += 1) {
  const scripts = {};
  for (const file of ['b.db', 'A.db', 'nested/a.db', '\u00e9.db', 'z.txt'].filter(() => chance(0.6))) {
    const index = () => pick([int(4), int(4), int(4), 1.5, chance(0.03) ? "'x'" : 2]);
    const sql = [];
    if (chance(0.95)) sql.push('create table gen_metadata (idx, data);', ...many(() => `insert into gen_metadata values (${index()}, ${chance(0.01) ? 'null' : blob(generation())});`, int(4)));
    if (chance(0.9)) sql.push('create table steps (idx, metadata);', ...many(() => `insert into steps values (${chance(0.03) ? "'x', null" : `${index()}, ${chance(0.1) ? 'null' : chance(0.01) ? "'text'" : blob(step())}`});`, int(5)));
    if (chance(0.5)) sql.push('create table trajectory_metadata_blob (data);', ...many(() => `insert into trajectory_metadata_blob values (${blob(maybe(0.8, () => bytes(2, stamp())))});`, int(3)));
    scripts[file] = sql.join('\n');
  }
  const folder = path.join(work, `antigravity-${at}`);
  await fs.mkdir(folder, { recursive: true });
  await databases(folder, scripts);
  const since = pick([0, 1_790_000_000_001]);
  antigravity.push([scripts, since, await readAntigravityUsage([folder], since)]);
}
// The smallest integer goes through node:sqlite, and another one above 2^53 is an error, also in a row that the reader needs no more.
const plainStep = blob(bytes(9, [...num(2, 10), ...text(11, 'a')]));
for (const [index, trajectory] of [['-9223372036854775808', '5'], ['-9223372036854775807', blob([])], ['1', '9007199254740991'], ['1', '9007199254740992']]) {
  const scripts = { 'a.db': `create table steps (idx, metadata); insert into steps values (${index}, ${plainStep}); create table trajectory_metadata_blob (data); insert into trajectory_metadata_blob values (${blob(bytes(2, num(1, 1_790_000_000)))});${trajectory === '5' ? '' : ` insert into trajectory_metadata_blob values (${trajectory});`}` };
  const folder = path.join(work, `antigravity-integers-${antigravity.length}`);
  await fs.mkdir(folder);
  await databases(folder, scripts);
  antigravity.push([scripts, 0, await readAntigravityUsage([folder], 0)]);
}

// ---- Antigravity databases with damaged table pages, as the gzip of the file. ----
const PAGE = 4096;
const damagedAntigravity = [];
async function damagedDatabase(stepCount, damage) {
  const folder = path.join(work, `damaged-${damagedAntigravity.length}`);
  const file = path.join(folder, 'a.db');
  await fs.mkdir(folder);
  const database = new DatabaseSync(file);
  database.exec(`pragma page_size = ${PAGE}; create table gen_metadata (idx integer, data blob); create table steps (idx integer, metadata blob); begin;`);
  for (let row = 0; row < 40; row += 1) database.prepare('insert into gen_metadata values (?, ?)').run(row, Uint8Array.from(bytes(1, [...bytes(4, [...num(2, row + 1), ...text(11, `g${row}`)]), ...text(19, `Model ${row % 3}`)])));
  for (let row = 0; row < stepCount; row += 1) database.prepare('insert into steps values (?, ?)').run(row, Uint8Array.from(bytes(9, [...num(2, 100 + row), ...text(11, `s${row}`)])));
  database.exec('commit');
  const roots = Object.fromEntries(database.prepare("select name, rootpage from sqlite_master where type = 'table'").all().map((row) => [row.name, row.rootpage]));
  database.close();
  const content = await fs.readFile(file);
  damage(content, roots);
  await fs.writeFile(file, content);
  await fs.utimes(file, 1_790_000_000, 1_790_000_000);
  // In a damaged table the baseline can go back to a row ID before it and read the same rows without an end. This stop makes the database fail.
  let pauses = 0;
  const pause = async () => { pauses += 1; if (pauses === 1000) throw new Error('This read has no end.'); };
  const records = await readAntigravityUsage([folder], 0, { pause });
  damagedAntigravity.push([zlib.gzipSync(content).toString('base64'), pauses >= 1000, records]);
}
const pointer = (content, page, cell) => (page - 1) * PAGE + 8 + 2 * cell;
// Each payload has fewer than 128 bytes, so the row ID is the second byte of its cell.
const setRowId = (content, page, cell, id) => { content[(page - 1) * PAGE + content.readUInt16BE(pointer(content, page, cell)) + 1] = id; };
await damagedDatabase(40, (content, { gen_metadata: page }) => setRowId(content, page, 22, 31));
await damagedDatabase(40, (content, { gen_metadata: page }) => content.writeUInt16BE(PAGE - 4, pointer(content, page, 10)));
await damagedDatabase(40, (content, { steps: page }) => content.writeUInt16BE(PAGE - 4, pointer(content, page, 10)));
await damagedDatabase(40, (content, { gen_metadata: page }) => { setRowId(content, page, 19, 100); setRowId(content, page, 20, 5); });
for (let at = 0; at < count * 2; at += 1) {
  await damagedDatabase(pick([40, 100]), (content, roots) => {
    for (let change = 0; change <= int(3); change += 1) {
      const page = pick([roots.gen_metadata, roots.gen_metadata, roots.steps]);
      // 13: a page with rows. A table with more than one page has other pages below its root.
      const cells = content[(page - 1) * PAGE] === 13 ? content.readUInt16BE((page - 1) * PAGE + 3) : 0;
      if (!cells || chance(0.1)) content[PAGE + int(content.length - PAGE)] = int(256);
      else if (chance(0.7)) setRowId(content, page, int(cells), int(128));
      else content.writeUInt16BE(pick([PAGE - 4, content.readUInt16BE(pointer(content, page, int(cells)))]), pointer(content, page, int(cells)));
    }
  });
}

await fs.rm(work, { recursive: true, force: true });
const tables = { claude, grok, pi, codex, codexStates, files, documents, savedCaches, sessionTexts, savedSessions, pathKeys: [['/made-up/caf\u00e9', pathKey('/made-up/caf\u00e9')]], priced, rounded, tiers, makers, buckets: bucketRows, totals, memberTexts, openCode, openCodeGaps, mcode, antigravity, damagedAntigravity };
// One row on each line.
process.stdout.write(`{\n${Object.entries(tables).map(([name, rows]) => `"${name}":[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',\n')}\n}\n`);
