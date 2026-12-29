// Makes node-values.json: the results of Node.js and of the baseline modules for fixed and random input (always the same input).
// Use: LANG=en_US.UTF-8 TZ=America/New_York node make-node-values.mjs <baseline folder> [<cases for each function>] > node-values.json
// A larger count, another zone, or another SEED gives a longer check: `ASB_NODE_VALUES=<file> cargo test -p asb-core --test baseline node_values`.
import { execFile } from 'node:child_process';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import util from 'node:util';
import zlib from 'node:zlib';

if (!process.env.TZ) throw new Error('Run with TZ=<time zone>.');
const [baseline, count = '60'] = process.argv.slice(2);
const load = (name) => import(pathToFileURL(path.resolve(baseline, 'src', name)));
const { claudeTitle, projectNameFromCwd } = await load('claude-data.mjs');
const { typedAsOne } = await load('kitty-paste.mjs');
const { kittyWindowTitle } = await load('kitty-window.mjs');
const { shellText } = await load('linux-system.mjs');
const { rememberBounded, SourceCache } = await load('data-cache.mjs');
const { acceptsGzip } = await load('local-http.mjs');
const { stripWindowsVerbatimPath } = await load('platform-paths.mjs');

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
const many = (make) => Array.from({ length: Number(count) }, make);
const words = (list, max, separator = '') => Array.from({ length: int(max + 1) }, () => pick(list)).join(separator);

const bits = (value) => { const view = new DataView(new ArrayBuffer(8)); view.setFloat64(0, value); return view.getBigUint64(0).toString(16); };
const number = () => pick([
  () => int(2 ** 32) - 2 ** 31, () => random(), () => random() * 10 ** (int(60) - 30), () => -random() * 10 ** int(25),
  () => int(1000) / 8, () => 2 ** (int(200) - 100), () => { const view = new DataView(new ArrayBuffer(8)); view.setUint32(0, int(2 ** 32)); view.setUint32(4, int(2 ** 32)); return view.getFloat64(0); },
])();
const numbers = [0, -0, 1, -1, 0.1, 1e21, 1e20, 123456789012345680000, 1.5e21, 1e-6, 1e-7, 1.25e-7, 5e-324, 1.7976931348623157e308, 2 ** 53, 2 ** 53 + 2,
  -(2 ** 53), 1766400000123.4567, 1766400000123.456, NaN, Infinity, -Infinity, ...many(number)];
const numberTexts = ['', ' ', '\n5\t', '\ufeff7', '\u00857', '+5', '-5', '+-5', '5.', '.5', '.', 'e5', '1e5', '1E+5', '1e', '1_000', '1,000', '0x1F', '0XfF', '-0x1f', '0x', '0b101', '0b2',
  '0o17', '0o8', 'Infinity', '-Infinity', '+Infinity', 'infinity', 'inf', 'nan', 'NaN', '12px', '007', '1e400', '-0', '9007199254740993', `0x${'f'.repeat(40)}`,
  '0x20000000000001', '0x20000000000003', `0x1${'0'.repeat(12)}8${'0'.repeat(20)}1`, 'é', '5é', '1 2',
  ...many(() => words(['0', '1', '9', '.', 'e', '-', '+', ' ', 'x', '12', '345'], 6))];

const texts = ['', 'plain', 'a😀b', '😀😀', 'é', 'e\u0301', '日本語', ' a \t\n b ', '\ufeffx\ufeff', '\u0085x\u0085', '\u00a0x\u2003y\u2028z\u3000',
  ...many(() => words(['a', 'b', ' ', '\n', '😀', 'é', '\u00a0', '\u0085', '\ufeff', '語', '"', '\\', '\u0001', '\u007f', '\u2028'], 12))];
const slices = texts.flatMap((text) => Array.from({ length: 3 }, () => {
  const [start, end] = [int(16) - 6, random() < 0.3 ? null : int(16) - 6];
  return [text, start, end, (end === null ? text.slice(start) : text.slice(start, end)).toWellFormed()];
}));
const titles = [`${'x'.repeat(136)}😀${'y'.repeat(9)}`, 'x'.repeat(140), 'x'.repeat(141), '😀'.repeat(71), '😀'.repeat(140), '😀'.repeat(141), ...texts];

const jsonTexts = ['{"b":1,"2":2,"1":3,"a":4}', '{"01":1,"4294967294":2,"4294967295":3,"0":4}', '{"a":1,"b":2,"a":3}', '[1.0,-0,1e400,-1e400,12345678901234567890,0.1e1]',
  '"\\ud83d\\ude00"', '"\\u00e9\\u0007\\/"', '[]', '{}', '[[],{}]', ' [1 , 2 ] ', '\ufeff1', '01', '1.', '.5', '-', '+1', '[1,]', '{"a":1,}', "{'a':1}", '"\t"', '"\\x"', '"\\u12"',
  'nul', 'null x', '', ' ', '"a', '{"a"}', '{"a":}', '{1:2}', '[1 2]', 'NaN', 'Infinity', 'undefined', '\u00a01', '9999999999999999', '-999999999999999', '1E5', '1e+5', '1e', '"\u2028"',
  '{"__proto__":1,"constructor":{"x":null}}', '1766400000123.4567',
  ...many(() => { const value = (depth) => pick([() => number(), () => pick(texts), () => null, () => random() < 0.5, () => (depth ? Array.from({ length: int(4) }, () => value(depth - 1)) : 1),
    () => (depth ? Object.fromEntries(Array.from({ length: int(4) }, () => [pick(['a', 'b', '1', '10', '2', '-1', 'x y', 'é"']), value(depth - 1)])) : {})])(); return JSON.stringify(value(3)); }),
  ...many(() => words(['{', '}', '[', ']', ',', ':', '"a"', '1', '-', '0', '.5', 'e3', 'true', 'null', ' ', '"\\u0041"'], 7))];
const jsonRow = (text) => { try { const value = JSON.parse(text); return [text, JSON.stringify(value), JSON.stringify(value, null, 2)]; } catch { return [text, null, null]; } };

const dates = ['2026-12-22T10:20:30.123Z', '2026-12-22T10:20:30Z', '2026-12-22T10:20:30', '2026-12-22', '2026-12', '2026', '2026-12-22T10:20Z', '2026-12-22 10:20:30', '2026-12-22T10:20:30.123456Z',
  '2026-12-22T10:20:30.123456789Z', '2026-12-22T10:20:30.1234567891Z', '2026-12-22T10:20:30.000123456789Z', '2026-12-22T10:20:30.1Z', '2026-12-22T10:20:30+02:00', '2026-12-22T10:20:30+0200', '2026-12-22T10:20:30+02',
  '2026-12-22T24:00:00Z', '2026-12-22T24:00:01Z', '2026-12-22T25:00:00Z', '2026-02-31', '2026-02-31T00:00:00Z', '2026-13-01', '2026-00-10', '+002026-12-22T00:00:00Z', '-000001-01-01T00:00:00Z', '-000000-01-01T00:00:00Z',
  '+275760-09-13T00:00:00.000Z', '+275760-09-13T00:00:00.001Z', '-271821-04-20T00:00:00.000Z', '-271821-04-19T23:59:59.999Z', '+275760-09-13T00:00:00', 'Tue, 22 Dec 2026 10:20:30 GMT', 'Tue Dec 22 2026 10:20:30 GMT+0100 (CET)', 'Dec 22, 2026',
  '22 December 2026 5:06 pm', '12/22/2026', '12/22/26 12:00 AM', '2026/12/22', '5', '13', '1760000000000', '', ' ', 'garbage', 'null', 'undefined', '2026-12-22T10:20:30.Z', '2026-12-22t10:20:30z', '2026-12-22T10:20:30 Z',
  ' 2026-12-22T10:20:30Z', '2026-12-22T10:20:30Z ', '2026-03-08T02:30:00', '2026-11-01T01:30:00', '2026-03-08 02:30', '2026-12-22T10:20:60Z', '1:2:3', '2026-1-2', '1.2.2026', '2026-12-22T1:02:03Z', '0099-01-01', '99-01-01', '1/1/0', '1/1/49', '1/1/50',
  // V8 ends the text at a NUL, and takes a line separator as a letter.
  '2026-11-04\0', '2026-11-04\0x', '1\u00002', '\0', '2026-11-04(\0)1', '\u20289', '1\u2029', '9 \u2028', '\u2028 9', 'jan\u2028 5', 'jan \u20285', '\u2028jan 5', '2026-11-04\u2028', '9\u00a0', '\u20009', '1 GMT+596523:', '1 GMT+596524:', '1 GMT+1193047:',
  ...many(() => words(['2026', '12', '22', '1', '05', '99', '2026-12-22', 'T', '10:20', ':30', '.5', '.123', 'Z', 'GMT', 'UTC', 'EST', '+0200', '-08:00', '+3', 'Dec', 'march', 'pm', 'AM', ' ', ' ', '-', '/', ',', '(x)', ')', ':', 'foo', '10:20:30'], 7)),
  ...many(() => new Date(int(4e9) * 1000 + int(1000)).toISOString()), ...many(() => new Date(int(4e9) * 1000).toString()), ...many(() => new Date(int(4e9) * 1000).toISOString().slice(0, 19))];
const times = [0, -1, 1.9, -1.9, 8.64e15, 8.64e15 + 1, -8.64e15, NaN, 253402300799999, 253402300800000, -62167219200000, -62167219200001, 951782400000, 1766400000123.4567,
  ...many(() => (int(8e12) - 4e12) + random()), ...many(() => (random() - 0.5) * 1.7e16)];
const fields = many(() => int(8e9) * 1000 - 2e12 + int(1000)).map((ms) => { const d = new Date(ms);
  return [ms, [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds()]]; });
const locals = [[2026, 2, 8, 2, 30, 0, 0], [2026, 10, 1, 1, 30, 0, 0], [2026, 12, 1, 0, 0, 0, 0], [2026, -1, 0, -5, 90, 61, 1500],
  ...many(() => [1950 + int(120), int(40) - 14, int(90) - 30, int(60) - 20, int(100) - 20, int(100), int(2000)])].map((args) => [args, new Date(...args).getTime()]);

const names = ['', 'a', 'A', 'b', 'B', 'á', 'a\u0301', 'ä', 'z', 'Z', 'ñ', 'n', 'o', '1', '2', '10', 'a-b', 'a b', 'ab', 'a_b', '/a/b', '/a-b', '/a/b.json', 'claude-opus-4', 'claude-opus-4-1', 'claude-opus-4.1', 'gpt-5', 'gpt-5.5', 'gpt-5-codex',
  'gemini 3 pro', '日本', '中文', 'фон', '😀', 'ß', 'ss', 'æ', 'I', 'ı', 'İ', 'İx', '1.2.10', '1.2.9', '01', '\u0000', '\u200b',
  ...many(() => words(['a', 'B', 'é', '-', '_', '.', ' ', '/', '1', '20', '3', 'Z', 'ñ', '語', '~', '[', '(', '$', '+'], 6))];
const pairs = [...many(() => 0), ...many(() => 0), ...many(() => 0), ...many(() => 0)].map(() => [pick(names), pick(names)]).map(([a, b]) => [a, b, a.localeCompare(b, 'en-US'), a.localeCompare(b, 'en-US', { numeric: true }), a.localeCompare(b, 'es'), a.localeCompare(b, 'sv'), a < b ? -1 : Number(a > b)]);

const part = ['a', 'b.txt', '..', '.', '/', '//', '\\', '\\\\', 'C:', 'c:', 'D:\\', 'C:/', '', 'x y', '.hid', 'n.', 'CON', 'con:', 'COM1:', 'LPT¹:', '?', '\\\\?\\', '\\\\.\\', 'srv', '\\\\srv\\share', ':', 'a:b', 'é'];
const pathText = () => words(part, 5, pick(['', '/', '\\', '']));
const paths = many(() => 0).flatMap(() => ['posix', 'win32'].flatMap((flavor) => {
  const p = path[flavor], one = pathText(), list = Array.from({ length: 1 + int(3) }, pathText), cwd = flavor === 'posix' ? '/work/dir' : pick(['C:\\work\\dir', 'D:\\', '/work/dir']);
  // The cwd goes first as an argument, because the cwd of this process is another one. An absolute first part has the same effect.
  return [[flavor, 'join', list, p.join(...list)], [flavor, 'normalize', [one], p.normalize(one)], [flavor, 'basename', [one], p.basename(one)], [flavor, 'dirname', [one], p.dirname(one)],
    [flavor, 'extname', [one], p.extname(one)], [flavor, 'isAbsolute', [one], String(p.isAbsolute(one))], ...(/^[a-z]:(?![\\/])|[\\/ ][a-z]:/i.test(list.join(' ')) || cwd[0] === '/' && flavor === 'win32' ? [] : [[flavor, 'resolve', [cwd, ...list], p.resolve(cwd, ...list)]])];
}));

const pasteParts = ['[Pasted text #1 +2 lines]', '[Pasted  text #2 +1 line]', '[paste #1 5 chars]', '[paste #2 3 chars]', '[paste #3 0 chars]', 'abc', '😀b', ' ', '│', '>', '↑ 2 more lines', '↑ 1 more line', 'line é', '\ufeff'];
const pastes = [...many(() => 0), ...many(() => 0), ...many(() => 0), ...many(() => 0), ...many(() => 0)].map(() => {
  const text = words(['abc', '😀b', ' ', '\n', 'line é', 'abcde', '>'], 7);
  const cut = int(text.length + 1);
  const zone = random() < 0.5 ? [`[paste #1 ${pick([cut, cut + 1, [...text.slice(0, cut)].length, Buffer.byteLength(text.slice(0, cut))])} chars]${text.slice(cut).toWellFormed()}`]
    : random() < 0.5 ? [`[Pasted text #1 +${text.slice(0, cut).split('\n').length} lines]${text.slice(cut).toWellFormed()}`] : Array.from({ length: int(4) }, () => words(pasteParts, 3));
  return [text, zone, typedAsOne(text, zone)];
});
const commandWords = many(() => Array.from({ length: 1 + int(3) }, () => words(['--a-b=', '--x', 'a', ' ', "'", '"', '=', '\n', '$', '\u0085', '\ufeff', '--'], 4)));
const headers = many(() => words(['gzip', '*', 'br', ';', 'q=', '0', '0.5', '1', ',', ' ', 'GZIP', ';q=0', ',gzip', 'x'], 7));
const verbatim = ['\\\\?\\C:\\x', '\\\\?\\c:\\', '\\\\?\\UNC\\server\\share', '\\\\?\\C:', '\\\\?\\Volume{1}\\x', 'C:\\x', '\\\\?\\unc\\a', '/a', ''];

const sourceCache = new SourceCache(3), bounded = new Map();
const cacheSteps = [...many(() => 0), ...many(() => 0)].map((_, index) => {
  const name = pick(['remember', 'remember', 'remember', 'remember', 'get', 'get', 'get', 'delete', 'dropScope', 'retainScopes', 'clear']);
  const key = `k${int(12)}`, scope = pick(['', ...Array.from({ length: 11 }, (_, at) => `s${at}`)]), limit = pick([null, null, 0, 1, 2, 5]);
  const extra = limit === null ? [] : [limit];
  const result = { get: () => sourceCache.get(key, scope, ...extra) ?? null, delete: () => sourceCache.delete(key),
    remember: () => { sourceCache.remember(key, index, scope, ...extra); return null; }, dropScope: () => { sourceCache.dropScope(scope); return null; },
    retainScopes: () => { sourceCache.retainScopes(['', scope, 's1']); return null; }, clear: () => { sourceCache.clear(); return null; } }[name]();
  const keys = [...sourceCache.keys()];
  rememberBounded(bounded, key, index, limit ?? 3);
  return [name, key, scope, limit, result, keys, [...bounded.keys()]];
});

// The tables below have no random part, so the rows above stay as they are.
const surrogates = ['"\\ud83d"', '"\\uDE00"', '"a\\ud83dx"', '"\\ud83d\\ud83d\\ude00"', '"\\ude00\\ud83d"', '"\\ud83d\\n"', '"\\ud83d\\u0041"', '"\\ud83d\\u00"', '"\\ud83d\\x"', '"\ud83d\ude00\\udfff"',
  '"\ufdd0"', '"\\ufdd0"', '"\\uFDD0d83d"', '"\ufdd0d83d"', '"\ufdd0fdd0\\ud800\ufdd0"', '"\ufdd0\ufdd0"', '"\ufdd0Infinity"', '"\ufffd\ufdd1"', '{"\\ud83d":1,"\\ud83e":2,"\ufffd":3}', '{"b":"\\udc00","1":["\\ud800"],"\ufdd0":{}}',
  '{"\ufdd0Infinity":true}', '{"tool_input":{"command":"printf \'\\ud83d\'","timeout":1e400,"n":1.0,"big":12345678901234567890}}', '{"a":[],"b":{},"c":"\\u0000\\u001f\\u007f\\u2028/\\/"}'];
const converted = ['null', 'true', 'false', '""', '" 5 "', '"x"', '1.50', '0', '-0.0', '[]', '[7]', '[1,null,[2,3],"a"]', '{"a":1}', '1e400', '-1e400', '[-1e400]', '[1e400,1]', '{"a":1e400}'].map((text) => {
  const value = JSON.parse(text);
  return [text, String(value), bits(Number(value) + 0), Boolean(value), Number.isFinite(value), JSON.stringify(value)];
});
const zoneTexts = ['2026-07-01T12:00:00', '2026-01-01T12:00:00', '1995-06-15 08:30'];
const ownZone = process.env.TZ;
const zones = ['US/Eastern', 'EST5EDT', 'CST6CDT', 'MST7MDT', 'PST8PDT', 'Asia/Calcutta', 'America/Buenos_Aires', 'US/Pacific', 'GB', 'America/New_York', 'Europe/Madrid',
  'posix/America/Bogota', 'right/Europe/Madrid', ':posix/US/Eastern', 'US/Pacific-New', 'posix/US/Pacific-New', 'Canada/East-Saskatchewan', 'SystemV/AST4', 'SystemV/EST5', 'SystemV/CST6',
  'SystemV/MST7', 'SystemV/PST8', 'SystemV/YST9', 'SystemV/HST10',
  ':UTC-3', ':GMT+3', ':GMT-5', ':EST5', ':PET5', ':JST-9', ':HST10', 'posix/EST5', 'right/UTC-3', 'Made/Up'].map((name) => {
  process.env.TZ = name;
  return [name, zoneTexts.map((text) => [text, Date.parse(text)])];
});
process.env.TZ = ownZone;
// `null`: a TypeError.
const attempt = (run) => { try { return run(); } catch (error) { if (error.message !== 'Cannot convert object to primitive value') throw error; return null; } };
const primitives = ['{"toString":1}', '{"toString":null,"valueOf":2}', '{"toString":{}}', '{"valueOf":1}', '[{"toString":1}]', '[1,[[{"a":1,"toString":"x"}]]]', '[{"valueOf":1},2]', '{"a":{"toString":1}}',
  '[{"a":{"toString":1}}]', '{"tostring":1}', '"toString"', '["toString"]', 'null', '5', '[7]', '{"\ufdd0Infinity":true}', '{"\ufdd0Infinity":1}', '{"\ufdd0Infinity":0}', '{"\ufdd0Infinity":1.0}', '{"\ufdd0Infinity":0.5}', '{"\ufdd0Infinity":1e300}'].map((text) => {
  const value = JSON.parse(text);
  return [text, attempt(() => String(value)), attempt(() => bits(Number(value))), JSON.stringify(value)];
});
const kittyReply = (...ids) => JSON.stringify([{ tabs: [{ windows: ids.map((id, index) => ({ id, title: `t${index}` })) }] }]);
const kittyIds = [[kittyReply(undefined, 2), 'undefined'], [kittyReply(undefined, 2), '2'], ['[{"tabs":[{"windows":[5]}],"wm_name":"w"}]', 'undefined'], [kittyReply({ toString: 1 }, 2), '2'], [kittyReply([{ toString: 1 }], 2), '2'],
  [kittyReply(2, { toString: 1 }), '2'], [kittyReply({ valueOf: 1 }, 2), '[object Object]'], [kittyReply({ '\ufdd0Infinity': true }, 2), 'Infinity'], [kittyReply(null, [3]), '3'], [kittyReply(null), 'null']]
  .map(([reply, id]) => [reply, id, attempt(() => kittyWindowTitle(JSON.parse(reply), id))]);
// The zone is `marker` many times, and then `last`.
const pasteSums = [['a\nb\nc', '[paste #1 +9007199254740991 lines]', 2048, '[paste #1 +2051 lines]'], ['abc', '[paste #1 9007199254740991 chars]', 2048, '[paste #1 2051 chars]'], ['abcdef', '[paste #1 9007199254740991 chars]', 2048, '[paste #1 2051 chars]def'],
  ['abc', '[paste #1 9007199254740991 chars]', 2049, ''], ['abc', '[paste #1 9007199254740992 chars]', 1, ''], ['abc', '[paste #1 99999999999999999999999 chars]', 1, ''], ['abc', '[paste #1 1 chars]', 3, ''], ['a\nb\nc', '[paste #1 +1 lines]', 3, 'c']]
  .map(([text, marker, count, last]) => [text, marker, count, last, typedAsOne(text, [marker.repeat(count) + last])]);
const refusals = [['echo', ['a', 'b\0c']], ['ec\0ho', ['a\0']], ['', ['a\0']], ['echo', ["it's \0\b\t\n\v\f\r\x1b\x7f\x9f é 😀 \\"]], ['echo', ["it's \"\0\""]], ['echo', ["it's \"\0\"`"]], ['echo', ["it's \"\0\"${a}"]],
  ['echo', [`${'x'.repeat(150)}\0`]], ['echo', [`\0${'x'.repeat(122)}😀yy`]], ['echo', [`\0${'x'.repeat(123)}😀yy`]], ['echo', [`\0a\nb${'x'.repeat(13)}\n${'x'.repeat(58)}`]], ['echo', [`\0a\nb${'x'.repeat(13)}\n${'x'.repeat(59)}`]],
  ['echo', [`it's ${'a'.repeat(75)}\nb\0`]], ['echo', [`\0it's\n${'x'.repeat(80)}`]], ['echo', [`\0it's "x"\nit's\n"\n${'x'.repeat(60)}`]], ['echo', [`\0${'a'.repeat(9_998)}'`]], ['echo', [`\0${'a'.repeat(9_999)}'`]],
  ['echo', ['a'], { cwd: '/a\0' }], ['echo', ['a'], { cwd: '\0', env: { A: '\0' } }], ['echo', ['a'], { env: { A: 'x\0' } }], ['echo', ['a'], { env: { B: '', 'A\0': '\0' } }]].map(([program, args, options = {}]) => {
  try { execFile(program, args, options); } catch (error) { return [program, args, options, error.code, error.message]; }
  throw new Error('Node.js took a bad value.');
});
// The order of a Mexican user, for pairs of the table `collate`, and for pairs that have another order in English: `ñ` is a letter after `nz`.
const spanish = [['ñ', 'nz'], ['nz', 'ñ'], ['Ñ', 'nz'], ['añ', 'anz'], ['año', 'anzuelo'], ['mañana 2', 'manzana 10'], ['n\u0303', 'nz']];
if (spanish.some(([a, b]) => a.localeCompare(b, 'es-MX') === a.localeCompare(b, 'en-US'))) throw new Error('A pair has the order of English.');
const mexican = [...pairs.slice(0, 60), ...spanish].map(([a, b]) => [a, b, a.localeCompare(b, 'es-MX'), a.localeCompare(b, 'es-MX', { numeric: true })]);
const compressed = [1, 200, 2000].map((count) => {
  const text = JSON.stringify({ threads: Array.from({ length: count }, (_, index) => ({ id: `row-${index}`, title: `Made-up ${index * 7919 % 1000} ${index}`, cwd: `/made-up/${index % 13}`, updatedAtMs: 1766400000000 + index * 7919 })) });
  return [count, text.length, zlib.deflateRawSync(text, { level: 1 }).length];
});

const tables = {
  zone: [[process.env.TZ]],
  numberText: numbers.map((value) => [bits(value), String(value)]),
  parseNumber: numberTexts.map((text) => [text, bits(Number(text)), bits(Number.parseInt(text, 10))]),
  slice: slices, text: texts.map((text) => [text, text.length, text.trim(), text.replace(/\s+/g, ' ')]),
  title: titles.map((text) => [text, claudeTitle(text)]), project: paths.filter(([flavor, name]) => flavor === 'posix' && name === 'basename').map(([, , [cwd]]) => [cwd, projectNameFromCwd(cwd, 'Fallback')]),
  json: jsonTexts.map(jsonRow), dateParse: dates.map((text) => { const ms = Date.parse(text); return [text, Number.isNaN(ms) ? null : ms]; }),
  isoString: times.map((ms) => { let text = null; try { text = new Date(ms).toISOString(); } catch { /* Out of range. */ } return [bits(ms), text]; }),
  fields, locals, collate: pairs, collateMexican: mexican, paths, pastes, shellText: commandWords.map((list) => [list, shellText(list)]), gzip: headers.map((text) => [text, acceptsGzip(text)]),
  cache: cacheSteps, verbatim: verbatim.map((text) => [text, stripWindowsVerbatimPath(text)]),
  lossless: [...jsonTexts, ...surrogates].map(jsonRow), converted, zones, deflated: compressed, primitives, kittyIds, pasteSums, refusals,
  // Linux only: the name of each errno, also of those that libuv does not name.
  errno: Array.from({ length: 140 }, (_, index) => [index + 1, util.getSystemErrorName(-index - 1)]),
};
// One row on each line.
process.stdout.write(`{\n${Object.entries(tables).map(([name, rows]) => `"${name}":[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',\n')}\n}\n`);
