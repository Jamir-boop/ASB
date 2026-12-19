import test from 'node:test';
import assert from 'node:assert/strict';
import { typedAsOne } from '../src/kitty-paste.mjs';

// Made-up texts only. The markers copy the folded pastes of agy and mcode 0.8.9.
const linesText = (count) => Array.from({ length: count }, (_, at) => `synthetic line ${at + 1}`).join('\n');

test('typedAsOne accepts the agy and mcode paste markers only when the count and the tail fit the text', () => {
  const long = 'x'.repeat(2048) + 'y'.repeat(2048) + ' synthetic tail';
  const cases = [
    ['plain text, wrapped', 'a synthetic answer', ['a synthetic', 'answer'], true],
    ['plain text, other words', 'a synthetic answer', ['another answer'], false],
    ['agy lines', linesText(13), ['[Pasted text #1 +12 lines]'], true],
    ['mcode lines, no tail', linesText(12), ['[paste #1 +12 lines]'], true],
    ['mcode lines with the last line', linesText(25), ['[paste #1 +24 lines]synthetic line 25'], true],
    ['mcode chars with a tail', long, ['[paste #1 2048 chars][paste #2 2048 chars] synthetic tail'], true],
    ['wrong tail', linesText(25), ['[paste #1 +24 lines]synthetic line 24'], false],
    ['wrong line count', linesText(14), ['[paste #1 +9 lines]'], false],
    ['wrong char count', long, ['[paste #1 2048 chars][paste #2 1000 chars] synthetic tail'], false],
    ['empty field', 'a synthetic answer', [''], false],
  ];
  for (const [name, text, zone, expected] of cases) assert.equal(typedAsOne(text, zone), expected, name);
});
