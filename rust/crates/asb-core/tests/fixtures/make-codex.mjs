// Makes codex.json: the results of the baseline modules codex-data.mjs and insights.mjs for fixed and random made-up input (always the same).
// Use: ASB_BASELINE=<baseline folder> node make-codex.mjs [<random cases for each table>] > codex.json
// A larger count or another SEED gives a longer check: `ASB_CODEX_VALUES=<file> cargo test -p asb-core --test baseline part_codex::oracle`.
import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { pathToFileURL } from 'node:url';
import zlib from 'node:zlib';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const codex = await load('codex-data.mjs');
const insights = await load('insights.mjs');
const { isSwitchboardRoot } = await load('switchboard.mjs');
const { reuseCheck } = await load('dashboard-snapshot.mjs');
const count = Number(process.argv[2] ?? 30);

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
const plain = (value) => JSON.parse(JSON.stringify(value).replace(/[\ud800-\udfff]/gu, '\ufffd'));

const NOW = Date.parse('2026-12-22T12:00:00Z');
const iso = (offset) => new Date(NOW + offset).toISOString();
const uuid = (number) => `00000000-0000-4000-8000-${String(number).padStart(12, '0')}`;
// `JSON.stringify` cannot write these two.
const raw = (value) => JSON.stringify(value).replaceAll('"@inf@"', '1e999').replaceAll('"@-inf@"', '-1e999');
const BAD = { toString: 1 };

const signalsOf = (signals) => {
  const marks = Object.getOwnPropertySymbols(signals).map((symbol) => symbol.description);
  return { ...plain(signals), unreadable: marks.includes('rollout log cannot be read') };
};
const parsed = (text) => { try { return signalsOf(codex.parseRolloutSignals(text)); } catch { return null; } };

// The lines of a log.
const times = [() => iso(-int(9e6)), () => iso(-int(9e6)), () => iso(-int(9e6)), () => '1960-05-05T00:00:00Z', () => '1970-01-01T00:00:00Z', () => '', () => null,
  () => undefined, () => 2026, () => 'soon', () => ['2026-12-20T00:00:00Z'], () => true, () => ({}), () => '2026-12-22T10:00:00+02:00'];
const oddTimes = [...times, () => BAD];
const numbers = [0, 5, 89.9, 90, 90.1, 98, 100, 101, '95', '', null, undefined, [], [97], {}, true, -3, 'x', '@inf@', '@-inf@'];
const resets = [NOW / 1000 - 1000, NOW / 1000 + 50, NOW / 1000 + 5000, NOW / 1000 + 5000, 0, -1, '1766500000', null, undefined, 'x', '@inf@', 1766500000.25, [1766500000]];
const window = () => pick([() => ({ used_percent: pick(numbers), resets_at: pick(resets) }), () => ({ used_percent: 95 + int(6), resets_at: NOW / 1000 + int(9000) }),
  () => null, () => undefined, () => [], () => ({}), () => 5, () => 'x', () => '@inf@'])();
const ids = ['a', 'b', 'call_1', 'x y'];
const names = ['request_user_input', 'request_user_input_async', 'functions.request_user_input', 'functions.request_user_input_async', 'functions.functions.request_user_input',
  'request_user_input_async2', 'exec', '', null, undefined, 5, ['request_user_input']];
const questions = () => pick([() => Array.from({ length: 1 + int(3) }, () => ({ id: 'q' })), () => [{}], () => [], () => ({}), () => null, () => 'abc', () => [1, 2]])();
const call = () => ({ type: 'function_call', name: pick(names), call_id: pick([...ids, ...ids, '', null, 5, undefined]),
  arguments: pick([(value) => JSON.stringify(value), (value) => JSON.stringify(value), (value) => value, () => '{bad', () => undefined, () => 'null', () => '5'])({ questions: questions() }) });
const goodCall = () => ({ type: 'function_call', name: pick(names.slice(0, 4)), call_id: pick(ids), arguments: JSON.stringify({ questions: [{}, {}].slice(int(2)) }) });
const output = () => ({ type: 'function_call_output', call_id: pick([...ids, ...ids, null, 5]),
  output: pick(['{"accepted":true}', '{"accepted":true}', '{"accepted":true,"error":""}', '{"accepted":true,"error":"x"}', '{"accepted":1}', '[]', 'text', { accepted: true }, null, undefined, 5]) });
const item = () => pick([() => JSON.stringify(['request_user_input_async', pick(ids), int(3)]), () => JSON.stringify(['request_user_input_async', pick(ids), int(3)]),
  () => JSON.stringify(['request_user_input_async', pick(ids), pick([1.5, '1', -1, null, 1e20])]), () => JSON.stringify(['other', 'a', 0]), () => '"text"', () => '""', () => '5', () => '{}',
  () => 'null', () => '{bad', () => null, () => undefined, () => 5, () => ['["request_user_input_async","a",0]'], () => BAD, () => '[]'])();
const reply = () => `<send_user_message_question_reply>${pick([() => JSON.stringify(Array.from({ length: 1 + int(3) }, () => pick([() => ({ questionItemId: item(), answer: 'x' }), () => null, () => 5, () => 'x'].slice(0, random() < 0.8 ? 1 : 4))())),
  () => '{}', () => '{bad', () => '[]', () => '"x"'].slice(0, random() < 0.8 ? 1 : 5))()}</send_user_message_question_reply>`;

const TAGS = ['codex_internal_context', 'environment_context', 'turn_context', 'user_instructions', 'instructions', 'system-reminder', 'external_codex_apps_open_page'];
// Messages whose effect on an open question has its own rule.
const messages = ['', ' ', '\n\t\u00a0\ufeff\u2028', '\u0085', 'ok', '再改一下', '😀', '\ud83d', '<image name="x">', '<image>', '<IMAGE path=\'/tmp/a.png\'>', '<image', '<images>', '<image_x>', '<image-x>', '</image>', '</IMAGE> ', '</image>x',
  ...TAGS.flatMap((tag) => [`<${tag}>x</${tag}>`, `<${tag} a="b">x\ny</${tag}>`, `<${tag.toUpperCase()}>x</${tag}>`, `<${tag}>x</${tag}`, `<${tag}x>y</${tag}x>`, `<${tag}>x</${tag}>y`, `\n <${tag}>x</${tag}>\n`]),
  '<turn_context>a</instructions>b</turn_context>', '<turn_context><turn_context>a</turn_context>', '<instructions>a</instructions></instructions>', '<turn_context\n>\na</turn_context >', '<turn_context>a</turn_context><turn_context>b</turn_context>',
  '<turn_context <instructions>x</instructions>', '<instructionſ>x</instructionſ>', 'x<codex_internal_context>', ' \u2003<codex_internal_context', '<codex_internal_contexts>a', '<codex_internal_context>unclosed', '\u0085<codex_internal_context>x',
  '# Files mentioned by the user:', '#Files mentioned by the user:', '#  FILES mentioned by the USER:  ', '# Files mentioned by the user: x', '# Files mentioned by the user:\n\n', '# Files mentioned by the user:\r\n', '#\n\nFiles mentioned by the user:\n', ' # Files mentioned by the user:',
  'x\n# Files mentioned by the user:', '# Files mentioned by the user:\u2028# Files mentioned by the user:', '## My request for Codex:', '## My request for Codex:\ngo', '## my REQUEST for codex:\t\n', '##\u00a0My request for Codex:', '## My request for Codex: go', '# My request for Codex:',
  '# Files mentioned by the uſer:', '## My requeſt for Codex:',
  ...['## a.pdf: /tmp/a.pdf', '## a.pdf: ~/a.pdf', '## a.pdf: C:\\a.pdf', '## a.pdf: C:/a.pdf', '## a.pdf: file:///tmp/a.pdf', '## a.pdf: FILE:///tmp/a.pdf', '## a.pdf: relative/a.pdf', '## a.pdf : /tmp/a.pdf', '##a.pdf: /tmp/a.pdf', '## a.pdf:/tmp/a.pdf',
    '## a: /tmp/a.pdf', '## a.b.c: /tmp/a', '## a.unknownextx: /tmp/a', '## a.unknownextxy: /tmp/a', '## a.unknownextxyz: /tmp/a', '## d.parquet: /tmp/d.parquet', '## d.parquet: /tmp/d.parquet\r\n', '## d.parquet: /tmp/d.parquet\n', '## notes.pdf: /tmp/a#b.pdf',
    '## notes.pdf: /tmp/a%23b.pdf', '## a.pdf: /tmp/a?b.pdf', '## a.pdf: //tmp/a.pdf', '## a.pdf: /', '## a.pdf: /%', '## a.pdf: /%e6%97%a5', '## 日本.pdf: /tmp/日本.pdf', '## a b.pdf: /tmp/a b.pdf ## c.pdf: /tmp/c.pdf', '## a.pdf: /tmp/a.pdf # x', '## a.pdf: \n/tmp/a.pdf',
    '## a.pdf: /tmp/a.pdf\u2028', '## a.pdf: /tmp/\u2028a.pdf', '## a\u2028b.pdf: /tmp/a.pdf', '## a\nb.pdf: /tmp/a.pdf', '## a.pdf: /tmp/a.pdf\n## My request for Codex:', '# Files mentioned by the user:\n\n## a.pdf: /tmp/a.pdf\n\n## My request for Codex:\n',
    '## d.parquet: /tmp/dir/', '## x.parquet: (/tmp/x.pdf)', '## .: /tmp/a', '## x.y: ~/', '## x.y: file:////etc/a.md', '## x.y: file://a.md', '## x.\u00e9: /tmp/a.md'].flatMap((text) => [text, `# Files mentioned by the user:\r\n${text}`])];
const pieces = ['# ', '## ', '#', '\n', '\n', '\r', '\r\n', '\u2028', '\u2029', ' ', ' ', '\u00a0', '\t', ':', ': ', 'a.pdf', 'b.MD', 'c.unknown', '/tmp/', '~/', 'C:\\', 'file://', 'FILE://', '/', '//', '.', 'Files mentioned by the user:', 'My request for Codex:', '</image>',
  '<turn_context>', '</turn_context>', '<instructions a>', '</INSTRUCTIONS>', '(', ')', '"', '\'', '`', '<', '>', '，', '。', '?', '#', '%23', '%', '%zz', '!', ';', 'x', 'é', '[', ']', '：'];
const randomMessage = () => { let text = ''; for (let index = int(12); index >= 0; index -= 1) text += pick(pieces); return text; };
const headings = () => pick(['', '# Files mentioned by the user:\n']) + Array.from({ length: 1 + int(3) }, () => `## ${pick(['a.pdf', 'b.unknown', 'c d.md', 'e', 'f.X1'])}${pick(['', ' '])}: ${pick(['/', '~/', 'C:\\', 'file://', 'file:///', 'File:///', '//'])}`
  + `${pick(['tmp/a.pdf', 'tmp/a', 'a?b', 'a#b.md', 'a#b', '%2e%2e/x.md', 'dir/', 'a.pdf).', 'q x.md', ''])}${pick(['\n', '\n', '\r\n', ' ', '\u2028', ''])}`).join('') + pick(['', '\n## My request for Codex:\n', '</image>']);

const kinds = [undefined, undefined, undefined, [], ['goal.internal_context'], ['goal.internal_context', 'additional_content.codex_apps_open_page'], ['goal.internal_context', 'x'], 'goal.internal_context', [null], {}];
const user = () => {
  const message = random() < 0.5 ? reply() : pick([() => pick(messages), randomMessage])();
  const shape = pick([() => ({ type: 'user_message', message }), () => ({ type: 'user_message', message }), () => ({ type: 'message', role: 'user', content: [{ type: 'input_text', text: message }] }), () => ({ type: 'message', role: 'assistant', content: message }),
    () => ({ type: 'user_message', message: null, text: message }), () => ({ type: 'user_message', content: message }), () => ({ type: 'message', role: 'user', content: [null, 5, message, { text: 7 }, { text: null }, { text: ['a', null] }, { text: {} }] }),
    () => ({ type: 'message', role: 'user', content: [{ text: '' }, {}, null] }), () => ({ type: 'message', role: 'user', content: { text: message } }), () => ({ type: 'message', role: 'user', content: [[message], true, { text: true }] })])();
  const kind = pick(kinds);
  return kind === undefined ? shape : { ...shape, internal_chat_message_metadata_passthrough: random() < 0.1 ? kind : { content_item_kinds: kind } };
};
const ends = ['task_complete', 'turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled'];
const end = () => ({ type: pick(ends), ...pick([{}, {}, {}, { error: null }, { error: 'usage_limit_exceeded' }, { error: { codex_error_info: 'usage_limit_exceeded' } }, { error: { codex_error_info: 'usage_limit_exceeded' } }, { error: false }, { error: { codex_error_info: ['usage_limit_exceeded'] } }]) });
const payload = () => pick([call, goodCall, goodCall, output, output, user, user, end, end, () => ({ type: 'task_started' }), () => ({ type: 'task_started' }), () => ({ type: 'token_count', rate_limits: { primary: window(), secondary: window() } }),
  () => ({ type: 'token_count', rate_limits: pick([null, undefined, 'x', [], {}]) }), () => ({ type: 'token_count', rate_limits: { primary: { used_percent: 95, resets_at: NOW / 1000 + 100 } } }), () => ({ type: 'agent_message', phase: pick(['final_answer', 'final_answer', 'commentary', null]), message: 'x' }),
  () => ({ type: 'tool_output', text: 'request_user_input' }), () => ({ type: pick(['thread_settings_applied', 'session_meta', 'turn_context']) }), () => ({ type: pick([null, 5, ['task_started'], '']) })])();
const entry = (odd = false) => {
  const value = payload();
  const timestamp = pick(odd ? oddTimes : times)();
  return raw(pick([() => ({ timestamp, type: 'event_msg', payload: value }), () => ({ timestamp, type: 'event_msg', payload: value }), () => ({ timestamp, type: 'event_msg', payload: value }), () => ({ timestamp, ...value }),
    () => ({ timestamp, type: pick(['session_meta', 'turn_context', 'x']), payload: value }), () => ({ timestamp, ...value, payload: pick([null, 0, '', 'x', 5, true, [], {}]) })])());
};
const broken = ['', ' ', 'null', '5', '"x"', '[]', '[{"type":"task_started"}]', 'true', '1e999', '{', '{"type":"task_started"', '\ufeff{"type":"task_started"}', '{"type":"task_started"}x', '{"type":"\\u0074ask_started"}', ' {"type":"task_started"}\r', '{"payload":{"type":"task_started"},"timestamp":"2026-12-22T00:00:00Z"}\u2028'];
const line = (odd) => (random() < 0.1 ? pick(broken) : entry(odd));
const lines = (length, odd) => Array.from({ length }, () => line(odd)).join('\n');

const opened = raw({ payload: { type: 'function_call', name: 'request_user_input', call_id: 'q', arguments: '{"questions":[{}]}' } });
const closes = (message) => !codex.parseRolloutSignals(`${opened}\n${raw({ payload: { type: 'user_message', message } })}`).awaitingUserInput;
const wellFormed = (text) => text.toWellFormed();
const humanTexts = [...new Set([...messages, ...many(randomMessage, count * 8), ...many(headings, count * 8)].map(wellFormed))];

const limitText = (used, reset, stop = 0) => [{ timestamp: iso(-9000), type: 'task_started' }, { timestamp: iso(-8000), type: 'token_count', rate_limits: { primary: { used_percent: used, resets_at: reset } } },
  { timestamp: iso(stop), type: 'task_complete', error: { codex_error_info: 'usage_limit_exceeded' } }].map(raw).join('\n');
const parseTexts = ['', '\n\n', ...broken, limitText(89.999, NOW / 1000 + 9), limitText(90, NOW / 1000 + 9), limitText(90.001, NOW / 1000 + 9), limitText(95, NOW / 1000), limitText(95, NOW / 1000 + 0.001), limitText(95, NOW / 1000 - 0.001), limitText(95, NOW / 1000 + 9, -8000), limitText(95, NOW / 1000 + 9, -8001),
  raw({ type: 'token_count', timestamp: iso(0), rate_limits: { primary: { used_percent: BAD } } }), raw({ type: 'function_call', name: BAD }), raw({ type: 'user_message', content: [{ text: BAD }] }), raw({ type: 'message', role: 'assistant', content: [{ text: BAD }] }),
  ...many(() => lines(1 + int(12)), count * 6), ...many(() => lines(1 + int(8), true), count)];

// Steps with one or two logs in a folder: each side does the file changes, reads, and compares.
const latin1 = (text) => Buffer.from(text).toString('latin1');
const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-make-codex-'));
const digest = (bytes) => createHash('sha256').update(bytes).digest('hex').slice(0, 32);
const bytesOf = (parts) => Buffer.concat(parts.map(([text, times]) => Buffer.alloc(text.length * times, Buffer.from(text, 'latin1'))));
const statsNow = () => { const { hits, misses, bytesRead, decompressions, lifecycleBytesRead } = codex.getCodexCacheStats().rolloutSignals; return [hits, misses, bytesRead, decompressions, lifecycleBytesRead]; };
const recordOf = ([file, { atMs, dev, ino, mtimeMs, ctimeMs, guard, ...entry }]) => [path.basename(file), { ...plain(entry), guard: digest(guard) }];
let scope = 0;
const source = (records, valid) => {
  const saved = new Map(records.map(([file, entry]) => [file, { k: '0'.repeat(32), ...entry, guard: digest(entry.guard) }]));
  return { digest, take: (file) => { const record = saved.get(file) ?? null; saved.delete(file); return record && valid(record) ? record : null; } };
};
async function run(steps) {
  const folder = path.join(directory, String(scope += 1));
  await fs.mkdir(folder);
  codex.useRolloutPositions(null);
  codex.useRolloutTailPositions(null);
  codex.retainCodexDataScopes([String(scope)]);
  const at = (name) => path.join(folder, name);
  const result = [];
  for (const [index, [op, name, ...args]] of steps.entries()) {
    let wanted;
    if (op === 'write') await fs.writeFile(at(name), bytesOf(args[0]));
    if (op === 'append') await fs.appendFile(at(name), bytesOf(args[0]));
    if (op === 'truncate') await fs.truncate(at(name), args[0]);
    if (op === 'touch') await fs.utimes(at(name), args[0], args[0]);
    if (op === 'remove') await fs.rm(at(name));
    // Two copies in one clock tick can have the same number, size, and times.
    if (op === 'replace') { await fs.copyFile(at(name), at('new')); await fs.utimes(at('new'), 1766100000 + index, 1766100000 + index); await fs.rename(at('new'), at(name)); }
    if (op === 'invalidate') codex.invalidateCodexData(name ? { filePath: at(name) } : {});
    if (op === 'positions' || op === 'restart') {
      const on = name;
      const [records, tails] = op === 'restart' ? [codex.rolloutPositionRecords(), codex.rolloutTailRecords()] : [[], []];
      if (op === 'restart') codex.retainCodexDataScopes([String(scope += 1)]);
      codex.useRolloutPositions(on ? source(records, codex.validRolloutRecord) : null);
      codex.useRolloutTailPositions(on ? source(tails, codex.validRolloutTailRecord) : null);
    }
    if (op === 'records') wanted = [codex.rolloutPositionRecords().map(recordOf), codex.rolloutTailRecords().map(recordOf)];
    if (op === 'read') {
      const [initialBytes, maxBytes, trusted, signalCacheLimit = 5000] = args;
      const before = statsNow();
      const files = new Map();
      const signals = await codex.readRolloutSignals(at(name), { initialBytes, maxBytes, signalCacheLimit, cacheScope: String(scope), fileScan: { canReuse: () => trusted, statusFiles: files } });
      wanted = [signalsOf(signals), statsNow().map((value, index) => value - before[index]), [...files.keys()].map((file) => path.basename(file))];
    }
    result.push([op, name, ...args, ...(wanted ? [wanted] : [])]);
  }
  return result;
}

const text = (value) => [[latin1(value), 1]];
const started = raw({ timestamp: iso(-9000), type: 'event_msg', payload: { type: 'task_started' } });
const completed = raw({ timestamp: iso(-8000), type: 'event_msg', payload: { type: 'task_complete' } });
const asked = raw({ timestamp: iso(-7000), type: 'event_msg', payload: { type: 'function_call', name: 'request_user_input_async', call_id: 'a', arguments: '{"questions":[{},{}]}' } });
const quiet = (size) => ['{"type":"tool_output","text":"', 'x', '"}'].map((part, index) => [part, index === 1 ? size : 1]);
const NL = ['\n', 1];
const long = (...values) => values.flatMap((value) => [...(typeof value === 'number' ? quiet(value) : [[latin1(value), 1]]), NL]);
const MIB = 1024 * 1024;

const randomSteps = () => {
  const name = 'a.jsonl';
  const block = () => {
    let value = lines(1 + int(10), random() < 0.1);
    if (random() < 0.3) value += `\n${JSON.stringify({ type: 'tool_output', text: 'x'.repeat(int(900)) })}`;
    value += pick(['\n', '\n', '\n', '', '\r', '\r\n', '\u2028', '\u2029\u2028']);
    const bytes = Buffer.from(value);
    // Sometimes the block ends inside a line or a character.
    return [[bytes.subarray(0, random() < 0.2 ? int(bytes.length) : bytes.length).toString('latin1'), 1]];
  };
  const tail = pick([64, 100, 256, 512, 1024]);
  // One pair of limits: with two, the newest record of a log depends on the clock.
  const most = tail * pick([1, 1, 2, 5, 8]);
  const read = () => ['read', name, tail, most, random() < 0.2];
  const steps = [['positions', random() < 0.5], ['write', name, block()], ['append', name, block()], read()];
  for (let index = 2 + int(5); index > 0; index -= 1) {
    steps.push(...pick([() => [['append', name, block()], read()], () => [['append', name, block()], read()], () => [read()], () => [['restart', random() < 0.8], read()], () => [['truncate', name, int(300)], read()],
      () => [['replace', name], read()], () => [['touch', name, 1766000000 + int(9999)], read()], () => [['invalidate', pick([null, name])], read()]])());
  }
  return [...steps, ['records', null]];
};

// Zstd frames of raw and repeated blocks, so that their sizes are exact.
const little = (value, size) => { const bytes = Buffer.alloc(size); bytes.writeUIntLE(value, 0, size); return bytes.toString('latin1'); };
const frame = (parts) => {
  const size = parts.reduce((sum, [value, times]) => sum + value.length * times, 0);
  const blocks = parts.flatMap(([value, times]) => {
    if (value.length > 1 || times < 9) return [[value.repeat(times), 0]];
    const result = [];
    for (let rest = times; rest > 0; rest -= 131072) result.push([value, Math.min(rest, 131072)]);
    return result;
  });
  return [[`\x28\xb5\x2f\xfd\xa0${little(size, 4)}`, 1], ...blocks.map(([value, times], index) =>
    [little(((times || value.length) << 3) | (times ? 2 : 0) | (index === blocks.length - 1 ? 1 : 0), 3) + value, 1])];
};
// A frame of one raw block with this whole length.
const frameOf = (value, length) => { const size = length - 12; return [[`\x28\xb5\x2f\xfd\xa0${little(size, 4)}${little((size << 3) | 1, 3)}${value}`, 1], ['\n', size - value.length]]; };
const packed = (steps) => steps.flatMap((parts, index) => [['write', 'z.jsonl.zst', parts], ['touch', 'z.jsonl.zst', 1766000000 + index], ['read', 'z.jsonl', 65536, 262144, false]]);
const compressed = (value) => zlib.zstdCompressSync(Buffer.from(value)).toString('latin1');
const zstdCases = [frame(text(`${started}\n`)), [...frame(text(`${started}\n`)), ...frame(text(`${completed}\n`))], [...frame(text(started)), ['junk', 1]], [...frame(text(started)), ['junk', 20000]], [['junk', 1]], [], [['\x28\xb5\x2f\xfd', 1]],
  frame([['', 1]]), [[compressed(`${started}\n${asked}`), 1]], [[compressed(`${started}\n${asked}`).slice(0, -3), 1]], [[compressed(started).slice(0, 9), 1]], [...frameOf(`${started}\n`, 65535), ...frame(text(completed))], [...frameOf(`${started}\n`, 65536), ...frame(text(completed))],
  [...frameOf(`${started}\n`, 65537), ...frame(text(completed))], [...frameOf(`${started}\n`, 65536), ['junk', 1]], frameOf(`${started}\n`, 65536), frameOf(started, 65537), frame([...text(`${started}\n`), ['\n', 16384 - started.length - 1]]), frame([...text(`${started}\n`), ['\n', 32768 - started.length - 1]]),
  [...frame([...text(`${started}\n`), ['\n', 16384 - started.length - 1]]), ...frame(text(completed))], [...frame([...text(`${started}\n`), ['\n', 16385 - started.length - 1]]), ...frame(text(completed))], [...frame([...text(`${started}\n`), ['\n', 16383 - started.length - 1]]), ...frame(text(completed))],
  // Junk after a frame that fills the output block of the stream (16384 bytes), and a frame that ends there with a block missing.
  [...frame([...text(`${started}\n`), ['\n', 16384 - started.length - 1]]), ['junk', 1]], frame([...text(`${started}\n`), ['\n', 16384 - started.length - 1], ['x', 20]]).slice(0, -1),
  ...[-1, 0, 1].map((more) => frame([['{"type":"task_started","text":"', 1], ['x', MIB - 33 + more], ['"}\n', 1]])), frame([['{"type":"tool_output","text":"', 1], ['x', 3 * MIB], [`"}\n${completed}`, 1]]), frame(text(`${started}\n${raw({ type: 'user_message', content: [{ text: BAD }] })}\n`)),
  frame([['\xff\n', 1], ...text(started)])];
// A block of 65536 bytes with the end of a frame in it, and more blocks: these are decoded, and only an error or more output there is unreadable.
// With a short last block, the output steps of the block race with the 2 file reads to the end of the file: 1 step and 3 or more steps give
// nearly always the same result (`settled` takes the most frequent one), 2 steps do not, so there is no case for these.
const skippable = (length) => [[`\x50\x2a\x4d\x18${little(length - 8, 4)}`, 1], ['\0', length - 8]];
const lengthOf = (parts) => parts.reduce((sum, [value, times]) => sum + value.length * times, 0);
const filled = (parts, blocks = 1) => [...parts, ...skippable(blocks * 65536 - lengthOf(parts))];
const cut = (parts, length) => [[bytesOf(parts).subarray(0, length).toString('latin1'), 1]];
const first = filled(frame(text(`${started}\n`)));
const second = frame(text(`${completed}\n`));
const stepped = (steps) => filled(frame([...text(`${started}\n`), ['\n', (steps - 1) * 16384]]));
zstdCases.push(first, ...[skippable(8), skippable(100), frame([['', 1]]), [...frame([['', 1]]), ['junk', 1]], [...skippable(100), ...second], second, [['junkjunk', 1]], skippable(65536), skippable(70000), [skippable(65544)[0], ['\0', 65528]], cut(skippable(200), 50),
  ...[1, 3, 5, 8, 9, 12, 13, 14, 20].map((length) => cut(second, length)), [...skippable(65536), ...cut(second, 5)], [...skippable(65536), ...second], [...skippable(65536), ['junkjunk', 1]], [...skippable(65536), ...skippable(65536), ...skippable(9)]].map((more) => [...first, ...more]),
  ...[skippable(9), skippable(65536), [...skippable(65536), ...cut(second, 5)], [...skippable(65536), ...second], second].flatMap((more) => [3, 4, 9].map((steps) => [...stepped(steps), ...more])),
  [...stepped(2), ...skippable(65536)],
  // The frame ends in the second block, with 1 and with 3 output steps there. The output of the first block leaves about 11000 free bytes.
  ...[20, 40000].map((rest) => [...filled(frame([...text(`${started}\n`), ['\n', 5000], ['a\n', 34000], ['\n', rest]]), 2), ...skippable(9)]));

const call128 = (space) => `{"type":"function_call","call_id":"a","arguments":"{\\"questions\\":[{}]}","name"${' '.repeat(space)}:"request_user_input"}`;
const tailText = [completed, '{"type":"tool_output"}'].join('\n');
const fixedSteps = [
  // The limits of the tail, at -1, 0, and +1.
  ...[-1, 0, 1].map((more) => [['write', 'a.jsonl', long(started, 300, completed)], ['read', 'a.jsonl', completed.length + 1 + more, completed.length + 1 + more, false]]),
  ...[0, 1, 2].map((size) => [['write', 'a.jsonl', long(completed)], ['read', 'a.jsonl', size, size, false], ['read', 'a.jsonl', 0, 512, false]]),
  [['write', 'a.jsonl', []], ['read', 'a.jsonl', 64, 64, false], ['read', 'a.jsonl', 64, 64, false]],
  [['read', 'a.jsonl', 64, 64, false], ['write', 'a.jsonl', long(started)], ['read', 'a.jsonl', 64, 640, false], ['remove', 'a.jsonl'], ['read', 'a.jsonl', 64, 640, true], ['read', 'a.jsonl', 64, 640, false]],
  // The cache limits: 0 keeps nothing, and 1 keeps the last log.
  [['write', 'a.jsonl', long(started)], ['write', 'b.jsonl', long(completed)], ...[0, 0, 1].map((limit) => ['read', 'a.jsonl', 64, 640, false, limit]), ['read', 'b.jsonl', 64, 640, false, 1], ['read', 'a.jsonl', 64, 640, false, 1]],
  // A mark by an event, and the event of a compressed file, which marks nothing.
  [['write', 'a.jsonl', long(started)], ['read', 'a.jsonl', 64, 640, true], ['append', 'a.jsonl', long(completed)], ['read', 'a.jsonl', 64, 640, true], ['invalidate', 'b.jsonl'], ['read', 'a.jsonl', 64, 640, true], ['invalidate', 'a.jsonl'], ['read', 'a.jsonl', 64, 640, true]],
  [['write', 'a.jsonl.zst', frame(text(started))], ['read', 'a.jsonl', 64, 640, true], ['write', 'a.jsonl.zst', frame(text(completed))], ['invalidate', 'a.jsonl.zst'], ['read', 'a.jsonl', 64, 640, true], ['invalidate', null], ['read', 'a.jsonl', 64, 640, true], ['write', 'a.jsonl', long(started)],
    ['read', 'a.jsonl', 64, 640, false], ['remove', 'a.jsonl'], ['read', 'a.jsonl', 64, 640, false]],
  // The search for a question call: its borders, its prefix window, and the white space rules.
  ...[MIB - 40, MIB - 18, MIB - 17, MIB - 1, MIB, MIB + 1].map((at) => [['write', 'a.jsonl', [...quiet(at - 32 - asked.indexOf('request_user')), NL, ...long(asked), ...long(tailText)]], ['read', 'a.jsonl', 160, 160, false]]),
  ...[0, 99, 100, 101, 119, 120, 121, 122, 123, 200].map((space) => [['write', 'a.jsonl', long(100, call128(space), tailText)], ['read', 'a.jsonl', 160, 160, false]]),
  [['write', 'a.jsonl', [...long(100), ['{"type":"function_call","call_id":"a","arguments":"{\\"questions\\":[{}]}","name":\xa0"request_user_input"}\n', 1], ...long(tailText)]], ['read', 'a.jsonl', 160, 160, false]],
  [['write', 'a.jsonl', long(100, asked.replace('"name"', '"n\\u0061me"'), tailText)], ['read', 'a.jsonl', 160, 160, false]],
  // Lines longer than one read, also a user message that closes a question.
  [['write', 'a.jsonl', [...long(started, asked), ['{"type":"user_message","message":"', 1], ['y', 3 * MIB], ['"}\n', 1], ...long(200, '{"type":"tool_output"}')]], ['read', 'a.jsonl', 64, 128, false]],
  [['write', 'a.jsonl', long(started, 3 * MIB, asked, 2 * MIB, '{"type":"tool_output"}')], ['read', 'a.jsonl', 64, 128, false], ['append', 'a.jsonl', long(completed, 50)], ['read', 'a.jsonl', 64, 256, false]],
  // Damaged text before the tail.
  [['write', 'a.jsonl', [['\xff\xfe\n', 1], ...long(started.replace('Z"', 'Z","x":"\u2028"'), asked), ['\xe6\x97', 1], NL, ...long(300)]], ['read', 'a.jsonl', 64, 64, false], ['records', null]],
  // The offset of a last line that ends inside a character (RCX-323, RCX-324).
  ...[['\xe6'], ['\xe6\x97'], ['\xf0'], ['\xf0\x9f'], ['\xf0\x9f\x98'], ['\xc3'], ['\xff\xff']].flatMap(([cut]) => [[], long('{"y":1}')].map((head) =>
    [['positions', true], ['write', 'a.jsonl', [...head, ['{"x":"', 1], ['z', 3000], [cut, 1]]], ['read', 'a.jsonl', 64, 64, false], ['records', null], ['append', 'a.jsonl', [['\x97\xa5"}\n', 1], ...long(started, 6000)]], ['read', 'a.jsonl', 64, 64, false], ['read', 'a.jsonl', 64, 64, false], ['records', null],
      ['append', 'a.jsonl', long(completed, 600)], ['read', 'a.jsonl', 64, 64, false], ['restart', true], ['read', 'a.jsonl', 64, 64, false]])),
  ...['{"a":1}\r{"b":2}', '{"a":1}\r', '{"a":1}\u2028', '{"a":1}\r\u2028', '\u2028\u2029', `${started}\r${completed}`].map((end) => [['positions', true], ['write', 'a.jsonl', [...long(started, 300), ...text(end)]], ['read', 'a.jsonl', 8, 8, false], ['records', null], ['append', 'a.jsonl', long('', completed, 300)], ['read', 'a.jsonl', 8, 8, false], ['records', null]]),
  // A log that is rewritten in place and becomes larger keeps its state (RCX-203).
  [['write', 'a.jsonl', long(started, 300)], ['read', 'a.jsonl', 64, 64, false], ['write', 'a.jsonl', long(completed, 400)], ['read', 'a.jsonl', 64, 64, false]],
  // A stop with its window before the tail, and a question-only scan before a lifecycle scan.
  [['write', 'a.jsonl', long(limitText(95, NOW / 1000 + 9).split('\n').slice(0, 2).join('\n'), 300, limitText(1, 1).split('\n')[2])], ['read', 'a.jsonl', 64, 256, false], ['append', 'a.jsonl', long(400)], ['read', 'a.jsonl', 64, 256, false]],
  [['positions', true], ...packed(zstdCases.slice(0, 10)), ['records', null], ['restart', true], ['read', 'z.jsonl', 65536, 262144, false]],
  [['positions', true], ['write', 'z.jsonl.zst', zstdCases[8]], ['read', 'z.jsonl', 65536, 262144, false], ['records', null], ['restart', true], ['read', 'z.jsonl', 65536, 262144, false], ['restart', true], ['read', 'z.jsonl', 65536, 262145, false], ['records', null]],
];
// The most frequent result of 5 runs.
const settled = async (steps) => {
  const seen = new Map();
  for (let index = 0; index < 5; index += 1) { const key = JSON.stringify(await run(steps)); seen.set(key, (seen.get(key) ?? 0) + 1); }
  return JSON.parse([...seen].sort((a, b) => b[1] - a[1])[0][0]);
};
const scans = [];
for (const value of zstdCases) scans.push(await settled(packed([value])));
for (const steps of [...fixedSteps, ...many(randomSteps, count * 2)]) scans.push(await run(steps));

// Saved records, right and wrong.
const life = { agentRunning: false, agentStartedAtMs: null, agentActivityAtMs: 5.5, latestLifecycleAtMs: -1, latestLifecycleKind: 'failed', latestTaskStartedAtMs: 0, latestTaskEndedAtMs: 5, latestTaskEndKind: 'failed', limitStopped: true, limitStoppedAtMs: 5,
  limitWindowAtMs: 4, limitWindows: [[95, 9], [1, -2]], limitResetsAtMs: 9 };
const activityRecord = { k: '0'.repeat(32), atMs: 1, dev: 1, ino: 2, size: 100, mtimeMs: 1.5, ctimeMs: 2.5, offset: 90, guard: '1'.repeat(32), guardBytes: 64, full: true, lifecycle: life, questions: [['a', 1, 5, [0, 2]], ['b:-_9', 0, 0, []]] };
const tailRecord = { k: '0'.repeat(32), atMs: 1, compressed: false, dev: 1, ino: 2, size: 100, mtimeMs: 1.5, ctimeMs: 2.5, guard: '1'.repeat(32), guardBytes: 64, initialBytes: 64, maxBytes: 128, lifecycle: life,
  tail: { awaitingUserInput: false, latestAgentFinalAtMs: null, latestBlockingQuestionAtMs: 0, latestEventAtMs: 5, latestUserMessageAtMs: null, latestUserQuestionAtMs: 0, userQuestionBlocking: false } };
const odd = [null, true, false, 0, 1, -1, 1.5, 2, 63, 64, 90, 99, 100, 101, 2 ** 64, '', 'a', '1', 'task_started', 'cancelled', 'done', [], {}, [1], [[1, 2]], [[1, 2, 3]], [[1]], [[1, 2], [3, 4], [5, 6]], [[1, null]], [['a', 1, 5, [0]], ['a', 0, 5, [0]]],
  [['a b', 1, 5, [0]]], [['', 1, 5, []]], [['x'.repeat(160), 1, 5, []]], [['x'.repeat(161), 1, 5, []]], [['é', 1, 5, []]], [['a', true, 5, []]], [['a', 2, 5, []]], [['a', 1, null, []]], [['a', 1, 5, [-1]]], [['a', 1, 5, [1.5]]], [['a', 1, 5, [1, 1]]], [['a', 1, 5]], [['a', 1, 5, [], 1]], [5], ['abcd'], [null]];
// Each change is a path in the record and its new value, or no value to delete it.
const changesOf = (record, at = []) => [...[null, 5, 'x', [], {}].map((value) => [at, value]), ...Object.keys(record).flatMap((key) => [[[...at, key]], [[...at, `${key}2`], 1], ...odd.map((value) => [[...at, key], value]),
  ...(record[key] && typeof record[key] === 'object' && !Array.isArray(record[key]) ? changesOf(record[key], [...at, key]) : [])])];
const changed = (record, [at, ...value]) => {
  if (!at.length) return value[0];
  const [key, ...rest] = at;
  const copy = { ...record };
  if (rest.length) copy[key] = changed(copy[key], [rest, ...value]);
  else if (value.length) [copy[key]] = value;
  else delete copy[key];
  return copy;
};
const sizes = [[0, 0, 0], [1, 1, 1], [64, 64, 64], [65, 65, 64], [63, 0, 63], [64, 65, 64], [63, 0, 64], [65, 0, 65]];
const recordTable = (record, valid) => [[record, [], valid(record)], ...changesOf(record).map((change) => [null, change, Boolean(valid(changed(record, change)))]),
  ...sizes.map(([size, offset, guardBytes]) => { const value = { ...record, size, guardBytes, ...('offset' in record ? { offset } : {}) }; return [value, [], valid(value)]; })];

// The rows, the titles, and the subagent tree.
const rowTimes = [null, 0, -5, 1, 999, 1766400000, 1e12, 1e12 + 1, NOW, NOW + 0.5, '1766400000', 'x', undefined];
const row = () => ({ id: pick([uuid(int(9)), 'abc', uuid(1).toUpperCase().replace('4', 'A'), '', null, 5]), rollout_path: pick(['/tmp/r.jsonl', '', null]), created_at: pick(rowTimes), updated_at: pick(rowTimes), created_at_ms: pick(rowTimes), updated_at_ms: pick(rowTimes),
  source: pick(['vscode', 'cli', 'CLI', 'Terminal', 'tui', '', null, 'subagent', '{"subagent":{"thread_spawn":{"parent_thread_id":"p","depth":2,"agent_nickname":"N","agent_role":"R"}}}', '{"subagent":"review"}', '{bad "parent_thread_id" : "q"']),
  cwd: pick(['/work/app', '/', '', null, '/work/日本 😀/', '\\\\?\\C:\\Users\\x', '\\\\?\\UNC\\s\\p', 'rel']), title: pick(['Title', '', null, ' x ', 7]), tokens_used: pick([null, 0, 5, 1.5, '7', 'x']), archived: pick([0, 1, null, 2, '0', '1', 'x']), git_branch: pick(['main', null]),
  agent_nickname: pick([null, '', 'Own']), agent_role: pick([null, 'Role']), model: pick(['gpt-synthetic', null]), reasoning_effort: pick(['high', null]), name: pick([null, null, '', 'Name', ' ']), thread_name: pick([undefined, undefined, 'Thread name']), thread_source: pick([null, 'user', 'subagent', 'guardian_review']),
  originator: pick([null, 'app']), creator_account_id: pick([null, 'account']), creator_user_id: pick([null, 'user']), goal_id: null, goal_status: pick([null, null, 'active', 'ACTIVE', 'done', '']), goal_created_at_ms: pick(rowTimes), goal_updated_at_ms: pick(rowTimes) });
const NUMBERS = ['createdAtMs', 'updatedAtMs', 'tokensUsed', 'agentStartedAtMs', 'latestLifecycleAtMs', 'latestTaskStartedAtMs', 'latestTaskEndedAtMs', 'latestUserMessageAtMs', 'latestAgentFinalAtMs', 'latestUserQuestionAtMs', 'latestBlockingQuestionAtMs', 'pendingToolAtMs', 'limitResetsAtMs', 'limitStoppedAtMs',
  'subagentCount', 'groupUpdatedAtMs'];
const FLAGS = ['archived', 'canOpen', 'isSubagent', 'activeGoal', 'agentRunning', 'awaitingUserInput', 'userQuestionBlocking', 'awaitingPermission', 'limitStopped'];
const TEXTS = ['id', 'externalId', 'provider', 'providerLabel', 'title', 'cwd', 'projectName', 'source', 'model', 'reasoningEffort', 'threadSource', 'originator', 'creatorAccountId', 'creatorUserId', 'rolloutPath', 'gitBranch', 'appDeepLink', 'parentThreadId', 'agentNickname', 'agentRole', 'latestLifecycleKind', 'latestTaskEndKind',
  'readStatus', 'parentThreadTitle', 'parentThreadProjectName', 'parentThreadProviderLabel', 'hostThreadId'];
// A field with no entry has its default value.
// The port keeps these only as a text: a row uses no other value of them (`typeof` checks in switchboard.mjs).
const ONLY_TEXT = ['model', 'reasoningEffort', 'rolloutPath'];
const threadOf = (thread) => Object.fromEntries([...NUMBERS.map((key) => [key, Number(thread[key] || 0)]), ...FLAGS.map((key) => [key, Boolean(thread[key])]), ...TEXTS.map((key) => [key, ONLY_TEXT.includes(key) && typeof thread[key] !== 'string' ? '' : String(thread[key] ?? '')]),
  ...['agentActivityAtMs', 'subagentDepth', 'lifecycleRunning', 'nativeUnread'].map((key) => [key, thread[key] ?? null]), ...['childThreadIds', 'descendantThreadIds', 'incomingMessages'].map((key) => [key, thread[key] ?? []])]
  .filter(([key, value]) => (key === 'agentActivityAtMs' || typeof value === 'boolean' && ['lifecycleRunning', 'nativeUnread'].includes(key) ? value !== null : value && value.length !== 0)));
const titles = new Map([[uuid(1), 'Index title'], [uuid(2), 'Other'], ['abc', 'Short']]);
const orError = (make) => { try { return make(); } catch (error) { return error.message; } };
// Objects of another program in `source`: the conversion fails only for the values that the baseline looks at.
const spawned = (value) => JSON.stringify({ subagent: { thread_spawn: value } });
const oddSources = [...['parent_thread_id', 'parentThreadId', 'depth', 'agent_nickname', 'agentNickname', 'agent_role', 'agentRole'].flatMap((key) => [BAD, [BAD], {}, { valueOf: 1 }].map((value) => spawned({ [key]: value }))),
  spawned({ parent_thread_id: 'p', parentThreadId: BAD }), spawned({ parent_thread_id: ' ', parentThreadId: BAD }), spawned({ parent_thread_id: null, parentThreadId: BAD }), spawned({ depth: 1, agent_nickname: 'N', agentNickname: BAD }), spawned(BAD), spawned({ other: BAD }),
  ...['parent_thread_id', 'depth', 'agent_nickname', 'agent_role'].flatMap((key) => [{ subagent: { [key]: BAD } }, { subagent: { thread_spawn: { [key]: 2 }, [key]: BAD } }, { [key]: BAD }].map((value) => JSON.stringify(value)))];
// `JSON.parse` gives an infinite number for `1e999`, which is truthy and no object.
const infiniteSources = ['1e999', '-1e999', '[1e999]', '{"depth":1e999}', '1e308'].flatMap((value) => ['threadSpawn', 'thread_spawn', 'subagent', 'subAgent'].map((key) => `{"${key}":${value}}`))
  .concat(['{"threadSpawn":1e999,"parentThreadId":"p","depth":2}', '{"thread_spawn":1e999,"threadSpawn":{"depth":2}}', '{"subagent":1e999,"subAgent":{"depth":2}}', '{"subagent":{"threadSpawn":1e999},"thread_spawn":{"depth":2}}', '{"subagent":1e999,"thread_spawn":{"depth":2}}', '{"depth":1e999}']);
// A BLOB is a list of its bytes in the table, and a Uint8Array for the baseline.
const sqliteRow = (value) => Object.fromEntries(Object.entries(value).map(([key, column]) => [key, Array.isArray(column) ? Uint8Array.from(column) : column]));
// Columns of a damaged or changed database that are no text, or no number.
const oddColumns = ['id', 'rollout_path', 'source', 'title', 'name', 'model', 'reasoning_effort', 'thread_source', 'originator', 'agent_nickname', 'agent_role', 'creator_account_id', 'creator_user_id',
  'goal_status', 'git_branch', 'created_at_ms', 'updated_at', 'tokens_used', 'archived'].flatMap((key) => [[], [84], [84, 105], [53], 5, 0, 1.5].map((column) =>
  ({ id: uuid(3), source: spawned({ parent_thread_id: 'p', agent_nickname: 'N', agent_role: 'R' }), title: 'Title', [key]: column })));
const rows = [...oddSources.map((source) => ({ id: uuid(1), source })), { id: uuid(1), source: oddSources[0], agent_nickname: 'Own', agent_role: 'Role' }, ...[7, 0, true, [47, 119], []].map((cwd) => ({ id: uuid(1), cwd, source: 'cli' })), ...many(() => plain(row()), count * 3)]
  .concat(oddColumns, infiniteSources.map((source) => ({ id: uuid(1), source })))
  .map((value) => [value, ...[titles, null].map((index) => orError(() => threadOf(insights.normalizeThread(sqliteRow(value), index)))),
    ...[titles, null].map((index) => { try { return { title: insights.normalizeThread(sqliteRow(value), index).title }; } catch { return null; } })]);
const trees = many(() => {
  const list = Array.from({ length: 1 + int(9) }, () => ({ id: pick(['a', 'b', 'c', 'd', 'e', 'f', '']), title: `T${int(9)}`, projectName: 'P', providerLabel: 'L', isSubagent: random() < 0.8, parentThreadId: pick(['a', 'b', 'c', 'd', 'e', 'x', '']), updatedAtMs: int(50), embeddedSubagentCount: int(3), embeddedSubagentUpdatedAtMs: int(80) }));
  const { descendantsFor } = insights.threadTree(list);
  const asked = many(() => pick(['a', 'b', 'c', 'd', 'e', 'f', 'x', '']), 6);
  return [list, asked.map((id) => [id, descendantsFor(id).map((thread) => list.indexOf(thread))]), insights.normalizeDashboardThreads(list).map(threadOf)];
}, count * 2);

// The state files.
const identity = createHash('sha256').update(JSON.stringify(['chatgpt', 'account"é', 'user'])).digest('hex');
const host = `local:${createHash('sha256').update(JSON.stringify(['local', 'local', null])).digest('hex')}`;
const id = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
const readState = (value) => ({ 'electron-thread-read-state-v1': value });
const states = [readState({ version: 1, unreadByIdentity: { [identity]: { [host]: [id] } } }), ...[2, '1', true, null, undefined, 1.5].map((version) => readState({ version, unreadByIdentity: { [identity]: { [host]: [id] } } })),
  ...[[], [id.toUpperCase()], [42], [null], ['x'], [[id]], [id, 'x'], [BAD], [id, BAD], [id, [BAD]], ['x', BAD], [id, {}], [{ valueOf: 1 }], {}, null, undefined, id, 5].map((list) => readState({ version: 1, unreadByIdentity: { [identity]: { [host]: list } } })), ...[null, [], {}, 'x', 5, { other: {} }, { [identity]: null }, { [identity]: {} }, { [identity]: { [host]: [id] }, other: {} }, [{ [host]: [id] }], [{ [host]: [id, BAD] }], [{ [host]: [BAD] }, {}], { '': { [host]: [BAD] } }, { other: { [host]: [BAD] } }, { [identity]: { other: [BAD] } }, { [identity]: { [host]: [BAD] }, other: {} }]
    .map((unreadByIdentity) => readState({ version: 1, unreadByIdentity })), readState(null), readState([]), readState('x'), {}, [], null, 5, 'x', true];
const readers = [[id, 'account"é', 'user'], [id.toUpperCase(), 'account"é', 'user'], [id, 'account"é', 'other'], [id, '', 'user'], [id, 'account"é', '']];
const stateTexts = [...states.map((state) => JSON.stringify(state)), JSON.stringify(states[0]).replace('"version":1', '"version":1.0'), `\ufeff${JSON.stringify(states[0])}`, `${JSON.stringify(states[0]).slice(0, -1)}`, ''];
const statuses = stateTexts.map((value) => { let state = {}; try { state = codex.parseCodexGlobalState(value); } catch { /* the load takes an empty state */ }
  return [value, readers.map(([threadId, creatorAccountId, creatorUserId]) => orError(() => { const { nativeUnread, readStatus } = codex.codexNativeReadStatus({ id: threadId, creatorAccountId, creatorUserId }, state); return [nativeUnread, readStatus]; }))]; });
const indexLines = [() => JSON.stringify({ id: pick([uuid(1), uuid(2), 5, 0, '', null, true, ['a', 1], {}, BAD]), thread_name: pick(['A', 'B', ' ', '\ufeff', '\u0085', '', null, 5, ' 日本 😀 ', ['x']]) }), () => '{bad', () => '', () => 'null', () => '[]', () => '\ufeff{"id":"b","thread_name":"x"}', () => ' {"id":"c","thread_name":"x"}\r'];
const indexes = many(() => { const value = Array.from({ length: int(8) }, () => pick([indexLines[0], ...indexLines])()).join('\n'); return [value, [...codex.parseSessionIndex(value)].sort(([a], [b]) => (a < b ? -1 : 1))]; }, count);

const discovered = [];
for (const list of [[], ['state_5.sqlite'], ['state_9.sqlite', 'state_10.sqlite', 'state_2.sqlite'], ['state_07.sqlite', 'state_7.sqlite'], ['state_7.sqlite', 'state_007.sqlite'], ['state_1.sqlite-wal', 'xstate_3.sqlite', 'state_4.sqlite2', 'state_.sqlite', 'state_a.sqlite', 'State_8.sqlite'],
  ['state_99999999999999999999.sqlite', 'state_100000000000000000000.sqlite', 'state_3.sqlite'], ['state_9007199254740993.sqlite', 'state_9007199254740992.sqlite']]) {
  const folder = await fs.mkdtemp(path.join(directory, 'home-'));
  for (const name of list) await fs.writeFile(path.join(folder, name), '');
  discovered.push([list, path.basename(await codex.discoverCodexStateDatabase(folder))]);
}
discovered.push([null, path.basename(await codex.discoverCodexStateDatabase(path.join(directory, 'none')))]);

// Whole loads: `{dir}` in the statements is the folder of the case.
const COLUMNS = ['id', 'rollout_path', 'created_at', 'updated_at', 'created_at_ms', 'updated_at_ms', 'source', 'model_provider', 'cwd', 'title', 'tokens_used', 'archived', 'git_sha', 'git_branch', 'git_origin_url', 'agent_nickname', 'agent_role', 'model', 'reasoning_effort', 'name', 'thread_source', 'originator', 'agent_path',
  'creator_account_id', 'creator_user_id'];
const sqlValue = (value) => (value == null ? 'null' : typeof value === 'number' ? String(value) : `'${String(value).replaceAll('\'', '\'\'')}'`);
const insertSql = (table, value) => `insert into ${table} (${Object.keys(value).join(', ')}) values (${Object.values(value).map(sqlValue).join(', ')});`;
const loadCase = () => {
  const dropped = random() < 0.3 ? pick(COLUMNS.slice(1)) : '';
  const columns = COLUMNS.filter((column) => column !== dropped);
  const total = 1 + int(6);
  const files = {};
  const threads = Array.from({ length: total }, (_, index) => {
    const log = `log-${index}.jsonl`;
    if (random() < 0.8) files[log] = random() < 0.2 ? lines(3, true) : lines(1 + int(12));
    const parent = random() < 0.4 ? JSON.stringify({ subagent: { thread_spawn: { parent_thread_id: uuid(int(total)) } } }) : 'vscode';
    const value = { ...plain(row()), id: uuid(index), title: pick(['Title', `${'😀'.repeat(150)}${'x'.repeat(200)}`, '', 'x']), rollout_path: pick([`{dir}/${log}`, `{dir}/${log}`, `{dir}/${log}`, '']), source: pick([parent, parent, 'cli', 'subagent']), archived: Number(random() < 0.2), creator_account_id: 'account"é', creator_user_id: 'user' };
    return Object.fromEntries(columns.filter((column) => column in value).map((column) => [column, value[column]]));
  });
  const goals = pick([[], ['create table thread_goals (thread_id text);'], ['create table thread_goals (thread_id text, goal_id text, status text, token_budget integer, tokens_used integer, time_used_seconds integer, created_at_ms integer, updated_at_ms integer);',
    ...threads.filter(() => random() < 0.4).map((thread) => insertSql('thread_goals', { thread_id: thread.id, goal_id: 'g', status: pick(['active', 'done']), created_at_ms: NOW - 5000, updated_at_ms: pick([null, NOW - 4000]) }))]]);
  if (random() < 0.7) files['session_index.jsonl'] = threads.filter(() => random() < 0.5).map((thread) => JSON.stringify({ id: thread.id, thread_name: `Index ${thread.id.slice(-1)}` })).join('\n');
  if (random() < 0.7) files['.codex-global-state.json'] = pick([JSON.stringify(readState({ version: 1, unreadByIdentity: { [identity]: { [host]: [uuid(0), uuid(2)] } } })), '{bad']);
  const statements = [...(random() < 0.5 ? ['pragma journal_mode=WAL;'] : []), `create table threads (${columns.map((column) => `${column} ${/_at|used|archived/.test(column) ? 'integer' : 'text'}`).join(', ')});`, ...goals, ...threads.map((thread) => insertSql('threads', thread))];
  return { statements, files, maxRollouts: pick([5000, 5000, 0, 1, 2]), nativeRead: random() < 0.7, boardRoots: random() < 0.7, initial: pick([64, 512]), max: pick([64, 512, 4096]) };
};
const loads = [];
// One damaged row or one damaged mark fails the whole load, but a mark only when a thread has an account and nothing else ends the check.
const damaged = (source, ids, creator, more = {}) => ({ statements: ['create table threads (id text, source text, cwd, creator_account_id text, creator_user_id text);', ...[source, 'vscode'].map((value, index) => insertSql('threads', { id: uuid(index), source: value, cwd: '/work/app', creator_account_id: creator, creator_user_id: 'user' }))],
  files: { '.codex-global-state.json': JSON.stringify(readState({ version: 1, unreadByIdentity: { other: { [host]: ids } } })) }, maxRollouts: 5000, nativeRead: true, boardRoots: true, initial: 64, max: 64, ...more });
// Columns with another type than Codex gives them: each value is an SQL expression.
const typed = (values, files) => ({ statements: ['create table threads (id text, source text, title, name, model, reasoning_effort, rollout_path, creator_account_id, creator_user_id);',
  `insert into threads (id, source, ${Object.keys(values).join(', ')}) values ('${uuid(0)}', 'vscode', ${Object.values(values).join(', ')});`], files, maxRollouts: 5000, nativeRead: true, boardRoots: true, initial: 64, max: 64 });
const creators = [['5', 5], ['\'5\'', '5'], ['x\'35\'', Uint8Array.of(53)], ['5.5', 5.5], ['-2', -2], ['9e999', Infinity], ['0', 0], ['x\'\'', new Uint8Array()]];
const typedCases = [...['cast(\'{dir}/log.jsonl\' as blob)', 'cast(\'{dir}/none.jsonl\' as blob)', '\'{dir}/log.jsonl\'', '\'{dir}/none.jsonl\'', 'x\'\'', 'x\'00\'', '5', '0', 'null'].map((value) => typed({ rollout_path: value }, { 'log.jsonl': started })),
  ...['title', 'name', 'model', 'reasoning_effort'].flatMap((key) => ['x\'54\'', 'x\'\'', '5', '\'text\''].map((value) => typed({ [key]: value }, {}))),
  ...creators.flatMap(([sql, value]) => [value, String(value)].flatMap((account) => [[account, 'user'], ['user', account]].map((creator, index) => typed(index ? { creator_account_id: '\'user\'', creator_user_id: sql } : { creator_account_id: sql, creator_user_id: '\'user\'' },
    { '.codex-global-state.json': JSON.stringify(readState({ version: 1, unreadByIdentity: { [createHash('sha256').update(JSON.stringify(['chatgpt', ...creator])).digest('hex')]: { [host]: [uuid(0)] } } })) }))))];
// A thread with such a source is a root thread, and its log is read.
const infiniteSpawns = ['1e999', '-1e999'].map((value) => typed({ rollout_path: '\'{dir}/log.jsonl\'' }, { 'log.jsonl': started }));
infiniteSpawns.forEach(({ statements }, index) => statements.push(`update threads set source = '{"threadSpawn":${index ? '-' : ''}1e999}';`));
const blobCwd = damaged('vscode', [], 'account');
blobCwd.statements.push('update threads set cwd = x\'2f77\' where rowid = 2;');
for (const value of [blobCwd, damaged('vscode', [uuid(0), BAD], 'account'), damaged('vscode', [uuid(0), BAD], null), damaged('vscode', [uuid(0), BAD], 'account', { nativeRead: false }), damaged('vscode', ['x', BAD], 'account'),
  ...['parent_thread_id', 'depth', 'agent_nickname', 'agent_role'].map((key) => damaged(spawned({ [key]: BAD }), [], 'account')),
  { statements: ['create table other (id text);'], files: {}, maxRollouts: 5000, nativeRead: true, boardRoots: true, initial: 64, max: 64 }, { statements: ['create table threads (title text);'], files: {}, maxRollouts: 5000, nativeRead: true, boardRoots: true, initial: 64, max: 64 },
  { statements: ['create table threads (id text, tokens_used integer);', 'insert into threads values (\'a\', 9007199254740992);'], files: {}, maxRollouts: 5000, nativeRead: true, boardRoots: true, initial: 64, max: 64 },
  { statements: ['create table threads (id text, tokens_used integer);', 'insert into threads values (\'a\', 9007199254740991);'], files: {}, maxRollouts: 5000, nativeRead: true, boardRoots: true, initial: 64, max: 64 }, ...typedCases, ...infiniteSpawns, ...many(loadCase, count)]) {
  const folder = await fs.mkdtemp(path.join(directory, 'load-'));
  const databasePath = path.join(folder, 'state_5.sqlite');
  // The writer stays open, so that the rows of a WAL database are in its WAL file.
  const database = new DatabaseSync(databasePath);
  for (const statement of value.statements) database.exec(statement.replaceAll('{dir}', folder));
  for (const [name, content] of Object.entries(value.files)) await fs.writeFile(path.join(folder, name), content);
  codex.retainCodexDataScopes([folder]);
  let wanted;
  try {
    const result = await codex.loadCodexDashboard({ databasePath, sessionIndexPath: path.join(folder, 'session_index.jsonl'), globalStatePath: path.join(folder, '.codex-global-state.json'), nowMs: NOW, cacheScope: folder, maxRollouts: value.maxRollouts, codexNativeReadEnabled: value.nativeRead,
      ...(value.boardRoots ? { rolloutThreadFilter: isSwitchboardRoot } : {}), initialRolloutBytes: value.initial, maxRolloutBytes: value.max });
    wanted = [result.provider?.message ?? '', JSON.parse(JSON.stringify(result.threads.map(threadOf)).replaceAll(folder, '{dir}'))];
  } catch (error) { wanted = error.message; }
  database.close();
  loads.push([plain(value), wanted]);
}
// Scans of two Codex homes. The Codex sources of one scan share its status files (`statusFiles` of switchboard.mjs): each side does the file
// changes, starts the loads of both homes together as the engine does, and compares the rows. Which loads are kept depends on the timing. The
// watcher can miss a change: only the ones in a `scan` step are reported.
const homeRows = (blobs) => [0, 1].map((index) => `insert into threads values ('${uuid(index)}', 'vscode', 'Title', ${blobs.includes(index) ? `cast('{dir}/log-${index}.jsonl' as blob)` : `'{dir}/log-${index}.jsonl'`}, ${2 - index});`);
async function scanHomes({ homes, steps }) {
  const root = await fs.mkdtemp(path.join(directory, 'homes-'));
  const at = (home, name) => path.join(root, home, name);
  const folders = Object.keys(homes).map((home) => path.join(root, home));
  codex.retainCodexDataScopes(folders);
  for (const [home, statements] of Object.entries(homes)) {
    await fs.mkdir(path.join(root, home));
    const database = new DatabaseSync(at(home, 'state_5.sqlite'));
    for (const statement of ['create table threads (id text, source text, title text, rollout_path, updated_at_ms integer);', ...statements]) database.exec(statement.replaceAll('{dir}', path.join(root, home)));
    database.close();
    await fs.writeFile(at(home, 'session_index.jsonl'), '');
    await fs.writeFile(at(home, '.codex-global-state.json'), '{}');
    // The caches do not trust a state file that changed a moment ago.
    for (const name of ['state_5.sqlite', 'session_index.jsonl', '.codex-global-state.json']) await fs.utimes(at(home, name), 1766000000, 1766000000);
  }
  const caches = Object.fromEntries(Object.keys(homes).map((home) => [home, new Map()]));
  const wanted = [];
  for (const [index, [op, ...args]] of steps.entries()) {
    // Two logs of one size in one clock tick can have the same signature, so each step has its own time.
    if (op === 'append') { await fs.appendFile(at(args[0], args[1]), bytesOf(args[2])); await fs.utimes(at(args[0], args[1]), 1766000000 + index, 1766000000 + index); }
    if (op === 'remove') await fs.rm(at(args[0], args[1]), { force: true });
    if (op !== 'scan') continue;
    const [offset, trusted, changes, order] = args;
    const changed = changes.map(([home, name]) => at(home, name));
    for (const filePath of changed) codex.invalidateCodexData({ filePath });
    const canReuse = reuseCheck({ changed, directories: folders });
    const unchanged = (folder) => canReuse(folder) && !changed.some((file) => file.startsWith(`${folder}${path.sep}`));
    const statusFiles = new Map();
    wanted.push(await Promise.all(order.map(async (home) => {
      try {
        const result = await codex.loadCodexDashboard({ databasePath: at(home, 'state_5.sqlite'), sessionIndexPath: at(home, 'session_index.jsonl'), globalStatePath: at(home, '.codex-global-state.json'), nowMs: NOW + offset, cacheScope: path.join(root, home),
          rolloutThreadFilter: isSwitchboardRoot, fileScan: { ...(trusted ? { canReuse, unchanged } : { canReuse: () => false }), statusFiles, loaderCache: caches[home] } });
        return [result.provider?.message ?? '', result.threads.map((thread) => thread.lifecycleRunning)];
      } catch (error) { return error.message; }
    })));
  }
  return wanted;
}
const homeLine = (index) => [[raw({ timestamp: iso(index * 1000 - 9e6), type: 'event_msg', payload: { type: pick(['task_started', 'task_complete']), text: 'x'.repeat(index) } }), 1], NL];
const twoHomes = (steps, blobs = []) => ({ homes: { a: homeRows([]), b: homeRows(blobs) }, steps });
const firstLogs = ['a', 'b'].flatMap((home, index) => [['append', home, 'log-0.jsonl', homeLine(index)], ['append', home, 'log-1.jsonl', homeLine(index + 2)]]);
const randomScans = () => {
  const steps = firstLogs.filter(() => random() < 0.8);
  let offset = 0;
  for (let index = 4; index < 10 + int(6); index += 1) {
    const changes = [];
    for (let rest = int(3); rest > 0; rest -= 1) {
      const [home, name] = [pick(['a', 'b']), pick(['log-0.jsonl', 'log-1.jsonl'])];
      steps.push(...pick([() => [['append', home, name, homeLine(index)]], () => [['append', home, name, homeLine(index)]], () => [['remove', home, name]],
        () => [['remove', home, name], ['remove', home, `${name}.zst`], ['append', home, `${name}.zst`, frame(homeLine(index))]]])());
      if (random() < 0.6) changes.push([home, name]);
    }
    steps.push(['scan', offset += pick([0, 1000, 5000]), index > 4 && random() < 0.9, changes, pick([['a', 'b'], ['a', 'b'], ['b', 'a']])]);
  }
  return twoHomes(steps);
};
const sharedScans = [];
const orders = [['a', 'b'], ['b', 'a']];
for (const value of [
  // A reported log of one home also ends the kept load of the home that was loaded after it.
  ...orders.flatMap((order) => ['a', 'b'].map((home) => twoHomes([...firstLogs, ['scan', 0, false, [], order], ['scan', 1000, true, [], order], ['append', home, 'log-0.jsonl', homeLine(5)], ['scan', 2000, true, [[home, 'log-0.jsonl']], order], ['scan', 3000, true, [], order]]))),
  // The logs of the home b come with no report.
  ...orders.map((order) => twoHomes([...firstLogs.slice(0, 2), ['scan', 0, false, [], order], ...firstLogs.slice(2), ['scan', 1000, true, [], order], ['append', 'a', 'log-1.jsonl', homeLine(6)], ['scan', 2000, true, [['a', 'log-1.jsonl']], order]])),
  // A path of the other home that is no text fails the check of both.
  ...orders.map((order) => twoHomes([...firstLogs, ['scan', 0, false, [], order], ['scan', 1000, true, [], order], ['scan', 2000, false, [], order]], [0])),
  ...many(randomScans, count * 2)]) sharedScans.push([value, await scanHomes(value)]);
await fs.rm(directory, { recursive: true });

const tables = { parse: parseTexts.map((value) => [wellFormed(value), parsed(wellFormed(value))]), human: humanTexts.map((value) => [value, closes(value)]), scans, activityRecords: recordTable(activityRecord, codex.validRolloutRecord), tailRecords: recordTable(tailRecord, codex.validRolloutTailRecord), rows, trees, statuses, indexes, discovered, loads, sharedScans };
process.stdout.write(`{\n${Object.entries(tables).map(([name, list]) => `${JSON.stringify(name)}: [\n${list.map((value) => JSON.stringify(value)).join(',\n')}\n]`).join(',\n')}\n}\n`, () => process.exit(0));
