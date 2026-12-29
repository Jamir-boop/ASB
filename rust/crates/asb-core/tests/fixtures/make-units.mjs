// Makes units.json: the results of Node.js and of the baseline modules for texts that a cut by UTF-16 units splits.
// Use: ASB_BASELINE=<baseline folder> node make-units.mjs > units.json
// A cut text is in the file as its JSON text, so that a lone surrogate is an ASCII escape (`\ud83d`).
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const { typedAsOne } = await load('kitty-paste.mjs');
const { openCodeWindowTitle } = await load('opencode-kitty.mjs');
const json = JSON.stringify;

const sources = ['', 'plain', 'a😀b', '😀😀', '😀 b', '👨‍👩‍👧', '👍🏽', '🇩🇪x', ' \n😀\u00a0', '\ufeff\u0085é\u0085\ufeff', '\u3000 \u2028', '語"\\\u0001', '\ufdd0d83d😀'];
// The same as JSON of another program, with lone surrogates, two halves in the wrong order, and U+FDD0 before hex digits.
const lossless = ['"\\ud83d"', '"a\\ude00\\ud83db"', '"\\ud83d\\ud83d\\ude00"', '"\\ud83dd83d"', '"\\ufdd0d83d\\ud83d"', '"\ufdd0\ufdd0fdd0\\udfff"', '" \\ude00 \\ufeff"', '"\\uD83D\\u0041é"'];

const slices = [];
for (const text of [...sources.map(json), ...lossless]) {
  const value = JSON.parse(text), length = value.length;
  const starts = [...new Set([-length - 1, -length, -3, -2, -1, 0, 1, 2, 3, length - 1, length, length + 1])];
  for (const start of starts) {
    for (const end of [null, ...starts]) slices.push([text, start, end, json(end === null ? value.slice(start) : value.slice(start, end))]);
  }
}
const ascii = String.fromCharCode(...Array(128).keys());
const cuts = [...new Set([json(ascii), ...slices.map((row) => row[3])])];

const encoded = (value) => { try { return encodeURIComponent(value); } catch (error) { return [error.message]; } };
const texts = cuts.map((cut) => {
  const value = JSON.parse(cut);
  return [cut, value.length, value.toWellFormed(), value.isWellFormed(), json(value.trim()), json(`OC | ${value}…`), encoded(value)];
});

// U+1F601 has the high half of U+1F600, and U+1FA00 has its low half.
const screens = ['', '😀', 'a😀b', 'a😁b', 'a🨀b', '😁', '🨀', 'a\ufffdb', '\ufffd', '😀😀', 'b a😀'];
const searches = ['""', '"a"', '"a\\ud83d"', '"\\ude00b"', '"\\ud83d"', '"\\ude00"', '"\\ude00\\ud83d"', '"😀"', '"a😀b"', '"a😀b "', '"\ufffd"'].flatMap((cut) => {
  const value = JSON.parse(cut);
  return screens.map((screen) => [cut, screen, screen.includes(value), screen.startsWith(value), screen.endsWith(value), screen === value]);
});

// Whole places of the baseline. `shown` is the expression of src/machine-relay.mjs:568 after its control characters.
const at = (count, tail) => `${'x'.repeat(count)}😀${tail}`;
const windowTitles = ['', at(35, 'yyyy'), at(36, 'yyy'), at(37, 'yy'), at(38, ''), at(38, 'y'), at(36, '')].map((title) => [title, json(openCodeWindowTitle(title))]);
const relayNames = [at(125, ''), at(126, ' '), at(127, 'y'), ` ${at(127, '')}`, `${'x'.repeat(126)}  😀`, ' '].map((name) => [name, json(name.trim().slice(0, 128).trim() || 'claude')]);
// src/kitty-paste.mjs:55 cuts inside a pair, but the screen never has a half: the port needs no `Units` there.
const pasted = ['tail', '😀tail', '\ufffdtail'].flatMap((rest) => [2047, 2048, 2049].map((count) => {
  const text = at(2047, 'tail'), zone = [`[paste #1 ${count} chars]${rest}`];
  return [text, zone, typedAsOne(text, zone)];
}));

// A lone surrogate of a phone text: it is not equal to U+FFFD on the screen, and it counts as one unit, one character, and three bytes.
const pastedHalves = [['a\ud800b', 'a\ufffdb'], ['a\ud800b', 'ab'], ['\ud800ab', '↑ 1 more line', 'ab'], ['\ud800ab', '↑ 1 more line', '\ufffdab'], [`${'x'.repeat(3000)}\ud800`, '[paste #1 3001 chars]'], [`${'x'.repeat(3000)}\ud800`, '[paste #1 3003 chars]'],
  [`${'x'.repeat(3000)}\ud800`, '[paste #1 3006 chars]'], [`${'\ud800'.repeat(10)}tail`, '[paste #1 10 chars]tail'], [`${'\ud800'.repeat(10)}tail`, '[paste #1 30 chars]tail'], [`${'\ud800'.repeat(10)}tail`, '[paste #1 20 chars]tail'],
  ['a\n\ud800\nb', '[Pasted text #1 +3 lines]'], ['a\n\ud800\nb', '[Pasted text #1 +2 lines]\ufffd'], ['a😀b', 'a😀b']].map(([text, ...zone]) => [json(text), zone, typedAsOne(text, zone)]);

const tables = { slices, texts, searches, windowTitles, relayNames, pasted, pastedHalves };
console.log(`{\n${Object.entries(tables).map(([name, rows]) => `${json(name)}: [\n${rows.map((row) => json(row)).join(',\n')}\n]`).join(',\n')}\n}`);
