import test from 'node:test';
import assert from 'node:assert/strict';
import { parsePiLine, piUsageFormat } from '../src/usage-pi.mjs';
import { parseRateTable, priceTokens } from '../src/usage-pricing.mjs';

const timestamp = '2026-10-20T12:00:00Z';
const usage = { input: 10.9, cacheRead: 20, cacheWrite: 3, output: 8, reasoning: 2, cost: { total: 50 } };
const identity = { id: 'entry-a', timestamp };
const message = { role: 'assistant', provider: 'provider-test', model: 'model-test', usage };
const parse = (entry) => parsePiLine(JSON.stringify(entry));

// The record model is the bare name that LiteLLM prices; the provider stays in the dedupe key only.
function check(entry, model, keyModel = model) {
  assert.deepEqual(parse(entry), [{ app: 'pi', timestampMs: Date.parse(timestamp), model,
    tokens: { uncached: 10, cacheRead: 20, cacheWrite: 3, output: 8 },
    dedupeKey: JSON.stringify(['pi', identity.id, timestamp, keyModel]) }]);
}

test('assistant model attribution and usage records', () => {
  check({ ...identity, type: 'message', message: { ...message, responseModel: 'actual-test' } }, 'actual-test', 'provider-test/actual-test');
  check({ ...identity, type: 'message', message }, 'model-test', 'provider-test/model-test');
  check({ ...identity, type: 'usage', provider: 'provider-test', model: 'model-test', usage }, 'model-test', 'provider-test/model-test');
});

test('Pi usage is priced by its bare model name, and two providers keep two dedupe keys', () => {
  const entry = (provider) => ({ ...identity, type: 'message', message: { ...message, provider, model: 'claude-sonnet-4-5' } });
  const [record] = parse(entry('anthropic'));
  assert.equal(record.model, 'claude-sonnet-4-5');
  const table = parseRateTable({ 'claude-sonnet-4-5': { input_cost_per_token: 1e-6, output_cost_per_token: 2e-6 } });
  assert.equal(priceTokens(table, record.model, record.tokens).total, 0.000049);
  assert.notEqual(parse(entry('openrouter'))[0].dedupeKey, record.dedupeKey);
});

test('tool results have no model; a summary with no earlier model in its file stays Tools/summaries', () => {
  check({ ...identity, type: 'message', message: { role: 'toolResult', usage } }, 'Tools/summaries');
  for (const type of ['compaction', 'branch_summary']) check({ ...identity, type, usage }, 'Tools/summaries');
});

test('a summary takes its own provider and model, else the model of the newest earlier message of the file', () => {
  const state = piUsageFormat.initialState();
  const line = (entry) => parsePiLine(JSON.stringify(entry), state);
  const summaryKey = (id) => JSON.stringify(['pi', id, timestamp, 'Tools/summaries']);
  assert.deepEqual(line({ id: 'c0', timestamp, type: 'compaction', usage }).map((record) => record.model), ['Tools/summaries']);
  line({ id: 'm1', timestamp, type: 'message', message: { ...message, model: 'model-old' } });
  line({ id: 'm2', timestamp, type: 'message', message: { ...message, model: 'model-a', responseModel: 'model-b' } });
  line({ id: 't1', timestamp, type: 'message', message: { role: 'toolResult', usage } });
  const [compaction] = line({ id: 'c1', timestamp, type: 'compaction', usage });
  assert.deepEqual([compaction.model, compaction.dedupeKey], ['model-b', summaryKey('c1')]);
  const [own] = line({ id: 'b1', timestamp, type: 'branch_summary', provider: 'provider-test', model: 'model-own', usage });
  assert.deepEqual([own.model, own.dedupeKey], ['model-own', summaryKey('b1')]);
  // The state is valid for the scan cache.
  assert.ok(piUsageFormat.validState(JSON.parse(JSON.stringify(state))));
  assert.ok(!piUsageFormat.validState(null));
});

test('messages, usage entries, and branch summaries are one model call each and get the tier tag; a compaction can join two', () => {
  const big = { input: 250_000, cacheRead: 60_000, cacheWrite: 1, output: 8 };
  const state = piUsageFormat.initialState();
  const [assistant] = parsePiLine(JSON.stringify({ ...identity, type: 'message', message: { ...message, usage: big } }), state);
  assert.deepEqual([assistant.model, assistant.dedupeKey], ['model-test[272k+]', JSON.stringify(['pi', identity.id, timestamp, 'provider-test/model-test'])]);
  const [usageEntry] = parsePiLine(JSON.stringify({ ...identity, type: 'usage', provider: 'provider-test', model: 'model-test', usage: { ...big, input: 140_000 } }), state);
  assert.equal(usageEntry.model, 'model-test[200k+]');
  assert.equal(parsePiLine(JSON.stringify({ ...identity, type: 'branch_summary', usage: big }), state)[0].model, 'model-test[272k+]');
  assert.equal(parsePiLine(JSON.stringify({ ...identity, type: 'compaction', usage: big }), state)[0].model, 'model-test');
  assert.equal(parsePiLine(JSON.stringify({ ...identity, type: 'message', message: { role: 'toolResult', usage: big } }), state)[0].model, 'Tools/summaries');
});

test('only the Entry union with valid identity, time, and usage is accepted', () => {
  const valid = { ...identity, type: 'message', message };
  const invalid = [
    { ...valid, message: { ...message, usage: {} } }, { type: 'session', id: 'session-test' },
    { ...valid, id: undefined }, { ...valid, id: '' }, { ...valid, timestamp: 'bad' }, { ...valid, timestamp: 123 },
    { ...valid, message: { ...message, usage: [] } }, { ...valid, message: { ...message, role: 'user' } },
    { ...valid, message: { ...message, provider: '' } }, { ...valid, message: { ...message, model: '' } },
    { ...valid, message: { ...message, responseModel: '' } }, { ...valid, message: { ...message, responseModel: null } },
    { ...valid, message: { ...message, usage: { input: 2, cost: [] } } }, null,
  ];
  for (const entry of invalid) assert.deepEqual(parse(entry), []);
  assert.deepEqual(parsePiLine('{broken'), []);
});
