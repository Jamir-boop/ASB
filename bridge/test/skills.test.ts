import { test, expect } from 'bun:test';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const skills = join(import.meta.dir, '../agent-skills');
// A Windows checkout has CRLF line ends.
const text = (path: string) => readFileSync(join(skills, path), 'utf8').replace(/\r\n/g, '\n');
const claude = text('claude/bridge/SKILL.md');
const codex = text('codex/bridge/SKILL.md');
const opencode = text('opencode/bridge/SKILL.md');
const policy = text('codex/bridge/agents/openai.yaml');

// Every frontmatter key of the skill, so an extra key such as disable-model-invocation fails the test.
const frontmatter = (text: string) => Object.fromEntries(text.match(/^---\n([\s\S]*?)\n---\n/)![1]!.split('\n')
  .map(line => [line.slice(0, line.indexOf(': ')), line.slice(line.indexOf(': ') + 2)]));
const bytes = (text: string) => Buffer.byteLength(text);

test('the model can load the Claude skill, and its list entry is the short description', () => {
  expect(frontmatter(claude)).toEqual({ name: 'bridge',
    description: 'Use for asb: session references, messages to Codex tasks or other machines, and messages to Claude Duet or other connector accounts.' });
});

test('the model can load the Codex skill, and its list entry is the short description', () => {
  expect(frontmatter(codex)).toEqual({ name: 'bridge',
    description: 'Use for asb: session references, messages to Claude Code or Codex sessions, and messages to Claude Duet or other connector accounts.' });
});

test('Codex allows implicit invocation of its skill', () => {
  expect(policy).toContain('  allow_implicit_invocation: true\n');
  expect(policy).not.toContain('false');
});

// No tokenizer package is a dependency, so a byte budget (the size on 2026-12-12 plus 10%, after the connector and open-session rules) stands in for a token budget for each.
test('each skill file stays under its byte budget', () => {
  expect(bytes(claude)).toBeLessThanOrEqual(2057);
  expect(bytes(codex)).toBeLessThanOrEqual(1936);
  expect(bytes(opencode)).toBeLessThanOrEqual(1927);
});

test('the model can load the OpenCode skill, and its list entry is the short description', () => {
  expect(frontmatter(opencode)).toEqual({ name: 'bridge',
    description: 'Use for asb: session references, messages to Codex tasks or other machines, and messages to Claude Duet or other connector accounts.' });
});
