// Cases from T3 Code's usagePricing.test.ts (MIT, Copyright (c) 2026 T3 Tools Inc.) that apply to the standard rates.
import test from 'node:test';
import assert from 'node:assert/strict';
import { modelMaker, lookupRate, parseRateTable, priceTokens, rateTableFromModels, rateTableModels } from '../src/usage-pricing.mjs';

const rate = (input, cacheRead) => ({ input_cost_per_token: input, output_cost_per_token: input * 5,
  ...(cacheRead === undefined ? {} : { cache_read_input_token_cost: cacheRead }) });
const tokens = { uncached: 1200, cacheRead: 54000, cacheWrite: 3000, output: 900 };

test('the cost formula on fixed rates, with the savings', () => {
  const table = parseRateTable({ 'claude-test-5': { input_cost_per_token: 5e-6, output_cost_per_token: 2.5e-5,
    cache_read_input_token_cost: 5e-7, cache_creation_input_token_cost: 6.25e-6, mode: 'chat' } });
  assert.deepEqual(priceTokens(table, 'claude-test-5', tokens),
    { uncached: 0.006, cacheRead: 0.027, cacheWrite: 0.01875, output: 0.0225, total: 0.07425, savings: 0.243 });
});

test('a missing cache rate is null and falls back to the input rate', () => {
  const table = parseRateTable({ 'gpt-test-1': rate(1e-6) });
  assert.deepEqual(lookupRate(table, 'gpt-test-1'), { input: 1e-6, output: 1e-6 * 5, cacheRead: null, cacheWrite: null, cacheWrite1h: null,
    above200k: null, above272k: null });
  const cost = priceTokens(table, 'gpt-test-1', tokens);
  assert.equal(cost.cacheRead, 0.054);
  assert.equal(cost.cacheWrite, 0.003);
  assert.equal(cost.savings, 0);
});

test('an unknown model, a bare family name, a synthetic model, and a model with no output rate are Unpriced', () => {
  const table = parseRateTable({ 'claude-test-5': rate(1e-6), opus: rate(1e-6), broken: { input_cost_per_token: 1e-6 },
    sample_spec: { input_cost_per_token: 'one', output_cost_per_token: 'two' } });
  assert.equal(priceTokens(table, 'kimi-test', tokens), null);
  assert.equal(priceTokens(table, 'opus', tokens), null);
  assert.equal(priceTokens(table, '<synthetic>', tokens), null);
  assert.equal(priceTokens(table, 'broken', tokens), null);
  assert.equal(table.size, 2);
});

test('matches the model name case-insensitively, trimmed, and without a bracketed variant', () => {
  const table = parseRateTable({ 'claude-test-5-1': rate(1e-5, 2.5e-7) });
  assert.deepEqual(lookupRate(table, 'claude-test-5-1[1m]'), lookupRate(table, 'claude-test-5-1'));
  assert.deepEqual(lookupRate(table, ' Claude-Test-5-1 '), lookupRate(table, 'claude-test-5-1'));
  // ASB, not T3 Code: a prefix that LiteLLM does not know takes the rate of the bare name.
  assert.deepEqual(lookupRate(table, 'anthropic/Claude-Test-5-1[1m]'), lookupRate(table, 'claude-test-5-1'));
});

test('keeps the canonical rate separate from a reseller in either order', () => {
  const canonical = ['claude-test-5', rate(1e-5, 1e-6)];
  const reseller = ['deepinfra/anthropic/claude-test-5', rate(1e-5)];
  for (const entries of [[canonical, reseller], [reseller, canonical]]) {
    const table = parseRateTable(Object.fromEntries(entries));
    assert.equal(lookupRate(table, 'claude-test-5').cacheRead, 1e-6);
    assert.equal(lookupRate(table, 'deepinfra/anthropic/claude-test-5').cacheRead, null);
    assert.equal(lookupRate(table, 'other/claude-test-5').cacheRead, 1e-6);
  }
});

test('adds a bare alias when every qualified entry has the same rate, and the lower median rate of resellers that differ', () => {
  const same = parseRateTable({ 'provider-a/example-model': rate(1), 'provider-b/example-model': rate(1) });
  assert.deepEqual(lookupRate(same, 'example-model'), lookupRate(same, 'provider-a/example-model'));
  const ambiguous = parseRateTable({ 'provider-a/example-model': rate(1), 'provider-b/example-model': rate(3) });
  assert.equal(lookupRate(ambiguous, 'provider-a/example-model').input, 1);
  assert.equal(lookupRate(ambiguous, 'provider-b/example-model').input, 3);
  assert.equal(lookupRate(ambiguous, 'example-model').input, 1);
});

test('the disk form of a table gives the same table, and bad entries are dropped', () => {
  const table = parseRateTable({ 'gpt-test-1': rate(1e-6, 1e-7), 'claude-test-5': rate(2e-6) });
  const models = JSON.parse(JSON.stringify(rateTableModels(table)));
  assert.deepEqual(rateTableFromModels(models), table);
  assert.equal(rateTableFromModels({ ...models, bad: { input: 1, output: 'x', cacheRead: null, cacheWrite: null } }).size, 2);
});


test('model makers follow every contract example and family rule', () => {
  const examples = {
    'claude-opus-5-5': 'Anthropic', opus: 'Anthropic', 'claude-opus-4-6[1m]': 'Anthropic',
    sonnet: 'Anthropic', haiku: 'Anthropic', fable: 'Anthropic', 'gpt-6.1-sol': 'OpenAI',
    'codex-auto-review': 'OpenAI', 'o3-mini': 'OpenAI', o4: 'OpenAI', o1: 'OpenAI', 'chatgpt-test': 'OpenAI',
    'omni-x': 'Other', 'anthropic/claude-sonnet-4-5': 'Anthropic', 'gemini-3.1-pro': 'Google', gemma: 'Google',
    grok: 'xAI', 'mimo-v2.6-pro': 'Xiaomi MiMo', 'kimi-k3': 'Moonshot AI', moonshot: 'Moonshot AI',
    'glm-5.3-flash-free': 'Z.ai', 'qwen3.7-plus': 'Qwen', 'deepseek-v4.1-flash-free': 'DeepSeek',
    'minimax-m3.1-flash-free': 'MiniMax', 'muse-spark-1.3-contributor-free': 'Meta', llama: 'Meta',
    'devstral-small': 'Mistral AI', mistral: 'Mistral AI', codestral: 'Mistral AI', magistral: 'Mistral AI',
    'space-bunny-free': 'Other', 'Tools/summaries': 'Other', '': 'Other', 'route/  GPT-Test[large]': 'OpenAI',
  };
  for (const [model, maker] of Object.entries(examples)) assert.equal(modelMaker(model), maker, model);
});

test('first-party aliases resolve reseller differences, including old cached tables', () => {
  const document = { 'xiaomi_mimo/mimo-v2.6-pro': rate(1e-7, 3.6e-9), 'opencode_go/mimo-v2.6-pro': rate(1e-7, 3.625e-9) };
  const table = parseRateTable(document);
  assert.deepEqual(table.get('mimo-v2.6-pro'), table.get('xiaomi_mimo/mimo-v2.6-pro'));
  const cached = Object.fromEntries([...table].filter(([key]) => key.includes('/')));
  assert.deepEqual(rateTableFromModels(cached).get('mimo-v2.6-pro'), table.get('xiaomi_mimo/mimo-v2.6-pro'));
  // Resellers that differ: no alias in the table, and the lookup takes their lower median rate.
  for (const document of [{ 'x/test': rate(2), 'y/test': rate(1) }, { 'gemini/test': rate(1), 'xai/test': rate(2) }, { 'route/xai/test': rate(1), 'y/test': rate(2) }]) {
    const resellers = parseRateTable(document);
    assert.equal(resellers.has('test'), false);
    assert.equal(lookupRate(resellers, 'test').input, 1);
  }
  assert.equal(parseRateTable({ 'x/test': rate(1), 'y/test': rate(1) }).get('test').input, 1);
  assert.equal(parseRateTable({ test: rate(3), 'gemini/test': rate(1), 'y/test': rate(2) }).get('test').input, 3);
});

test('the entry of the model maker gives the rate when the qualified entries differ', () => {
  const glm = parseRateTable({ 'dashscope/glm-5.2': rate(2), 'zai/glm-5.2': rate(1), 'y/glm-5.2': rate(3) });
  assert.equal(glm.get('glm-5.2').input, 1);
  const mimo = parseRateTable({ 'opencode_go/mimo-v2.6-pro': rate(1e-7, 3.625e-9), 'xiaomi_mimo/mimo-v2.6-pro': rate(1e-7, 3.6e-9) });
  assert.equal(mimo.get('mimo-v2.6-pro').cacheRead, 3.6e-9);
  // DashScope is not DeepSeek, so a DeepSeek model with only resellers takes their lower median rate.
  assert.equal(lookupRate(parseRateTable({ 'dashscope/deepseek-test': rate(2), 'y/deepseek-test': rate(1) }), 'deepseek-test').input, 1);
  assert.equal(parseRateTable({ 'dashscope/glm-test': rate(1), 'y/glm-test': rate(1) }).get('glm-test').input, 1);
});

test('a prefix that LiteLLM does not know takes the rate of the bare name, with the maker rule', () => {
  const table = parseRateTable({ 'dashscope/glm-5.2': rate(2), 'zai/glm-5.2': rate(1), 'openrouter/z-ai/glm-5.2': rate(4),
    'deepseek/deepseek-test': rate(1), 'together/deepseek-ai/deepseek-test': rate(1.5), 'a/x-test': rate(1), 'b/x-test': rate(2) });
  assert.equal(lookupRate(table, 'z-ai/glm-5.2').input, 1);
  assert.equal(lookupRate(table, 'Z-AI/GLM-5.2').input, 1);
  // A key of the table wins over the bare name.
  assert.equal(lookupRate(table, 'openrouter/z-ai/glm-5.2').input, 4);
  assert.equal(lookupRate(table, 'deepseek-ai/deepseek-test').input, 1);
  // Resellers that differ give the lower median rate; unknown and bare family names stay Unpriced.
  assert.equal(lookupRate(table, 'vendor/x-test').input, 1);
  assert.equal(lookupRate(table, 'vendor/kimi-test'), null);
  assert.equal(priceTokens(parseRateTable({ opus: rate(1) }), 'vendor/opus', tokens), null);
});

// A LiteLLM entry with the long-request bands and the 1-hour cache write rates.
const TIERED = { input_cost_per_token: 1e-6, output_cost_per_token: 4e-6, cache_read_input_token_cost: 1e-7, cache_creation_input_token_cost: 1.25e-6,
  cache_creation_input_token_cost_above_1hr: 2e-6,
  input_cost_per_token_above_200k_tokens: 2e-6, output_cost_per_token_above_200k_tokens: 6e-6, cache_read_input_token_cost_above_200k_tokens: 2e-7,
  cache_creation_input_token_cost_above_200k_tokens: 2.5e-6, cache_creation_input_token_cost_above_1hr_above_200k_tokens: 4e-6,
  input_cost_per_token_above_272k_tokens: 3e-6, output_cost_per_token_above_272k_tokens: 8e-6 };
const effective = (rate) => rate && { input: rate.input, output: rate.output, cacheRead: rate.cacheRead, cacheWrite: rate.cacheWrite };

test('the tier fields of a LiteLLM entry are read, and a band needs its input and output rates', () => {
  const table = parseRateTable({ m: TIERED, half: { ...rate(1e-6), input_cost_per_token_above_200k_tokens: 2e-6 } });
  assert.deepEqual(table.get('m'), { input: 1e-6, output: 4e-6, cacheRead: 1e-7, cacheWrite: 1.25e-6, cacheWrite1h: 2e-6,
    above200k: { input: 2e-6, output: 6e-6, cacheRead: 2e-7, cacheWrite: 2.5e-6, cacheWrite1h: 4e-6 },
    above272k: { input: 3e-6, output: 8e-6, cacheRead: null, cacheWrite: null, cacheWrite1h: null } });
  assert.equal(table.get('half').above200k, null);
});

test('a tagged model takes the rates of its band and its 1-hour cache write rate', () => {
  const table = parseRateTable({ m: TIERED, p: { ...rate(1e-6), input_cost_per_token_above_200k_tokens: 2e-6, output_cost_per_token_above_200k_tokens: 6e-6 },
    n: rate(1e-6, 1e-7) });
  assert.deepEqual(effective(lookupRate(table, 'm')), { input: 1e-6, output: 4e-6, cacheRead: 1e-7, cacheWrite: 1.25e-6 });
  assert.deepEqual(effective(lookupRate(table, 'm[272k+]')), { input: 3e-6, output: 8e-6, cacheRead: 1e-7, cacheWrite: 1.25e-6 });
  assert.deepEqual(effective(lookupRate(table, 'm[200k+]')), { input: 2e-6, output: 6e-6, cacheRead: 2e-7, cacheWrite: 2.5e-6 });
  assert.deepEqual(effective(lookupRate(table, 'm[1h]')), { input: 1e-6, output: 4e-6, cacheRead: 1e-7, cacheWrite: 2e-6 });
  assert.deepEqual(effective(lookupRate(table, 'm[200k+,1h]')), { input: 2e-6, output: 6e-6, cacheRead: 2e-7, cacheWrite: 4e-6 });
  // The 272k band has no 1-hour rate: the base one.
  assert.deepEqual(effective(lookupRate(table, 'm[272k+,1h]')), { input: 3e-6, output: 8e-6, cacheRead: 1e-7, cacheWrite: 2e-6 });
  // With no 272k band, the 200k band.
  assert.equal(lookupRate(table, 'p[272k+]').input, 2e-6);
  // A variant that is not a tag, and a tag that is not the last group, are the base rate.
  assert.deepEqual(lookupRate(table, 'm[1m]'), lookupRate(table, 'm'));
  assert.deepEqual(lookupRate(table, 'm[1h][1m]'), lookupRate(table, 'm'));
  assert.equal(lookupRate(table, 'm[1m][200k+]').input, 2e-6);
  // A model without tier fields: every tag has the base prices.
  for (const tag of ['[200k+]', '[272k+]', '[1h]', '[200k+,1h]', '[272k+,1h]']) {
    assert.deepEqual(priceTokens(table, `n${tag}`, tokens), priceTokens(table, 'n', tokens), tag);
  }
  assert.equal(priceTokens(table, 'unknown[1h]', tokens), null);
  assert.deepEqual(priceTokens(table, 'm[200k+,1h]', tokens), { uncached: 0.0024, cacheRead: 0.0108, cacheWrite: 0.012, output: 0.0054, total: 0.0306, savings: 0.0972 });
});

test('the disk form keeps the tier fields, an old entry gets null tier fields, and a bad tier field drops the model', () => {
  const table = parseRateTable({ m: TIERED, n: rate(1e-6) });
  const models = JSON.parse(JSON.stringify(rateTableModels(table)));
  assert.deepEqual(rateTableFromModels(models), table);
  const old = rateTableFromModels({ n: { input: 1e-6, output: 5e-6, cacheRead: null, cacheWrite: null } });
  assert.deepEqual(old.get('n'), { input: 1e-6, output: 5e-6, cacheRead: null, cacheWrite: null, cacheWrite1h: null, above200k: null, above272k: null });
  for (const bad of [{ cacheWrite1h: 'x' }, { above200k: { input: 1 } }, { above272k: { input: 1, output: 2, cacheRead: 'x', cacheWrite: null, cacheWrite1h: null } }, { above200k: 5 }]) {
    assert.equal(rateTableFromModels({ ...models, bad: { ...models.m, ...bad } }).size, 2, JSON.stringify(bad));
  }
});

test('a bare alias needs the same tier rates too, else resellers with the same base rates go by key', () => {
  const ambiguous = parseRateTable({ 'provider-b/tiered-model': { ...TIERED, output_cost_per_token_above_272k_tokens: 9e-6 }, 'provider-a/tiered-model': TIERED });
  assert.deepEqual(lookupRate(ambiguous, 'tiered-model'), lookupRate(ambiguous, 'provider-a/tiered-model'));
  const same = parseRateTable({ 'provider-a/tiered-model': TIERED, 'provider-b/tiered-model': { ...TIERED } });
  assert.deepEqual(lookupRate(same, 'tiered-model'), lookupRate(same, 'provider-a/tiered-model'));
});

test('a bare name sold only by resellers at different rates takes the lower median rate, with its bands', () => {
  const band = { input_cost_per_token_above_200k_tokens: 9, output_cost_per_token_above_200k_tokens: 10 };
  const table = parseRateTable({ 'r1/maker-flash-1': rate(4), 'r2/maker-flash-1': { ...rate(2), ...band }, 'r3/maker-flash-1': rate(1),
    'r4/maker-flash-1': rate(3), 'r5/maker/maker-flash-1': rate(2, 0.5), 'deepseek/deepseek-test': rate(8), 'r1/deepseek-test': rate(1) });
  // Sorted by input, then output, then key: r3 (1), r2 (2), r5 (2), r4 (3), r1 (4); the lower median is index floor(4 / 2) = 2, r5.
  // r5 has no band, and r2 has the same input and output rates: item 5 fills the band from r2.
  const median = lookupRate(table, 'maker-flash-1');
  assert.deepEqual(median, { ...table.get('r5/maker/maker-flash-1'), above200k: table.get('r2/maker-flash-1').above200k });
  assert.deepEqual(lookupRate(table, 'Other-Org/Maker-Flash-1'), median);
  const even = parseRateTable({ 'a/even-model': rate(1), 'b/even-model': { ...rate(2), ...band }, 'c/even-model': rate(3), 'd/even-model': rate(4) });
  assert.deepEqual(lookupRate(even, 'even-model').above200k, { input: 9, output: 10, cacheRead: null, cacheWrite: null, cacheWrite1h: null });
  // The maker's own entry still wins.
  assert.equal(lookupRate(table, 'deepseek-test').input, 8);
  // A tier tag uses the band of the median rate.
  assert.equal(lookupRate(even, 'even-model[200k+]').input, 9);
});

test('a free variant has the rate of its paid model, else it stays Unpriced', () => {
  const table = parseRateTable({ 'maker-pro': rate(2, 0.2), 'a/maker-flash-1017': rate(1), 'b/maker-flash-1017': rate(3), 'zero-free': rate(0) });
  assert.deepEqual(lookupRate(table, 'vendor/maker-pro:free'), table.get('maker-pro'));
  assert.deepEqual(lookupRate(table, 'maker-pro-free'), table.get('maker-pro'));
  assert.equal(lookupRate(table, 'vendor/maker-flash-1017-free').input, 1);
  assert.equal(lookupRate(table, 'hungerg-free'), null);
  assert.equal(lookupRate(table, 'opus:free'), null);
  // A free model that has its own rate keeps it.
  assert.equal(lookupRate(table, 'zero-free').input, 0);
});

test('a name with no rate tries -latest and -thinking off, -preview on, then its newest dated bare key', () => {
  const table = parseRateTable({ 'maker-3': rate(1), 'maker-3.1-pro-preview': rate(2), 'maker-3.1-pro-preview-latest': rate(9),
    'claude-test-4-20250514': rate(3), 'claude-test-4-20250201': rate(4), 'claude-test-4-2025-06-01': rate(5), 'claude-test-4-2025060': rate(6),
    'opus-20240229': rate(7), 'r1/maker-3.1-pro': rate(8), 'r2/maker-3.1-pro': rate(9) });
  assert.equal(lookupRate(table, 'maker-3-latest').input, 1);
  assert.equal(lookupRate(table, 'maker-3-thinking').input, 1);
  // A -preview key wins over the reseller median of the bare name.
  assert.equal(lookupRate(table, 'maker-3.1-pro').input, 2);
  assert.equal(lookupRate(table, 'vendor/maker-3.1-pro').input, 2);
  // The largest date of the bare keys: 2025-06-01 beats 20250514; 7 digits are no date.
  assert.equal(lookupRate(table, 'claude-test-4').input, 5);
  // A key of the table is never replaced by a variant.
  assert.equal(lookupRate(table, 'claude-test-4-20250201').input, 4);
  for (const family of ['opus', 'sonnet', 'haiku', 'fable', 'synthetic', 'opus-latest']) assert.equal(lookupRate(table, family), null, family);
});

test('a missing cache rate or band of a bare name comes from same-priced keys of that name that agree', () => {
  const band = (input) => ({ input_cost_per_token_above_200k_tokens: input, output_cost_per_token_above_200k_tokens: input * 2 });
  const table = parseRateTable({ 'claude-test-4-5': rate(3), 'vertex/claude-test-4-5': { ...rate(3, 0.3), ...band(6), cache_creation_input_token_cost: 4 },
    'bedrock/claude-test-4-5': { ...rate(3), ...band(6) }, 'cheap/claude-test-4-5': { ...rate(2, 0.1), ...band(5) },
    'gem-3-pro': rate(2), 'a/gem-3-pro': rate(2, 0.2), 'b/gem-3-pro': rate(2, 0.25),
    'set-model': rate(1, 0.5), 'a/set-model': rate(1, 0.1) });
  const filled = lookupRate(table, 'claude-test-4-5');
  assert.deepEqual([filled.cacheRead, filled.cacheWrite, filled.above200k.input], [0.3, 4, 6]);
  // The source keys do not change.
  assert.equal(table.get('bedrock/claude-test-4-5').cacheRead, null);
  // Same-priced keys that disagree fill nothing; a set field never changes.
  assert.equal(lookupRate(table, 'gem-3-pro').cacheRead, null);
  assert.equal(lookupRate(table, 'set-model').cacheRead, 0.5);
  // The disk form keeps the filled rates.
  assert.deepEqual(rateTableFromModels(JSON.parse(JSON.stringify(rateTableModels(table)))), table);
});
