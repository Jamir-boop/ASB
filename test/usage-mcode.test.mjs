import test from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createActivityUsage } from '../src/activity-usage.mjs';
import { mcodeDatabases, mcodeUsageSql, readMcodeUsage } from '../src/usage-mcode.mjs';

const NOW = Date.UTC(2026, 11, 17, 12);
const ID = 'mvs_00000000000000000000000000000001';
const SELF = 'a'.repeat(16);

async function fixture(t) {
  const dataDir = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-mcode-usage-'));
  t.after(() => fs.rm(dataDir, { recursive: true, force: true }));
  const file = path.join(dataDir, 'v2', 'sqlite', 'runtime-state.sqlite');
  await fs.mkdir(path.dirname(file), { recursive: true });
  const database = new DatabaseSync(file);
  database.exec(`create table local_runtime_token_usage (
    id integer primary key, session_id text, model text, ts integer, input_tokens integer, output_tokens integer,
    reasoning_tokens integer, cache_read_tokens integer, cache_write_tokens integer, cost_usd real, raw text
  )`);
  const insert = database.prepare('insert into local_runtime_token_usage values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)');
  insert.run(1, ID, 'synthetic/model', NOW - 2000, 10, 4, 2, 20, 3, 0.1, 'PRIVATE_RAW');
  insert.run(2, ID, 'synthetic/model', NOW - 1000, 5, 1, 0, 0, 0, 0.2, 'PRIVATE_RAW');
  insert.run(3, ID, 'synthetic/model', NOW - 86_400_000, 50, 50, 0, 0, 0, 0, 'PRIVATE_RAW');
  insert.run(4, ID, '', NOW - 1000, 50, 50, 0, 0, 0, 0, 'PRIVATE_RAW');
  insert.run(5, ID, 'synthetic/model', NOW - 1000, 0, 0, 0, 0, 0, 0, 'PRIVATE_RAW');
  database.close();
  return { dataDir, file };
}

test('mcode usage selects token fields only and follows sinceMs', async (t) => {
  const { dataDir } = await fixture(t);
  assert.ok(!mcodeUsageSql(NOW - 3000).includes('raw'));
  const records = await readMcodeUsage(dataDir, NOW - 3000);
  assert.deepEqual(records, [
    { app: 'mcode', timestampMs: NOW - 2000, model: 'synthetic/model', dedupeKey: null, session: ID,
      tokens: { uncached: 10, cacheRead: 20, cacheWrite: 3, output: 6 } },
    { app: 'mcode', timestampMs: NOW - 1000, model: 'synthetic/model', dedupeKey: null, session: ID,
      tokens: { uncached: 5, cacheRead: 0, cacheWrite: 0, output: 1 } },
  ]);
  assert.ok(!JSON.stringify(records).includes('PRIVATE_RAW'));
});

test('one mcode session counts once in activity usage even with a duplicate source', async (t) => {
  const { dataDir } = await fixture(t);
  const usage = createActivityUsage({ homeDir: dataDir, env: {}, cacheDir: path.join(dataDir, 'cache'), now: () => NOW,
    refreshMs: Infinity, log: () => {}, fetch: async () => { throw new Error('offline'); }, machine: { machineId: SELF, name: 'desk' },
    readSources: async () => {
      const source = { enabled: true, provider: 'mcode', dataDir };
      return [source, { ...source }];
    } });
  t.after(() => Promise.all([usage.idle(), usage.pricesIdle()]));
  await usage.refresh();
  const report = usage.report('all');
  const tokens = report.records.filter((row) => row.app === 'mcode').reduce((sum, row) =>
    Object.fromEntries(Object.keys(row.tokens).map((key) => [key, (sum[key] || 0) + row.tokens[key]])), {});
  assert.deepEqual(tokens, { uncached: 65, cacheRead: 20, cacheWrite: 3, output: 57 });
  assert.equal(report.sessions.rows.length, 1);
  assert.equal(report.sessions.rows[0].app, 'mcode');
  assert.equal(report.sessions.rows[0].id, ID);
  assert.deepEqual(report.sessions.counts, { [SELF]: 1 });
});

test('a missing mcode database gives no files or records', async (t) => {
  const dataDir = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-mcode-usage-missing-'));
  t.after(() => fs.rm(dataDir, { recursive: true, force: true }));
  assert.deepEqual(await mcodeDatabases(dataDir), []);
  assert.deepEqual(await readMcodeUsage(dataDir, 0), []);
});

test('each mcode row is one model call: its prompt size gives the tier tag', async (t) => {
  const { dataDir, file } = await fixture(t);
  const database = new DatabaseSync(file);
  database.prepare('insert into local_runtime_token_usage values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)')
    .run(6, ID, 'synthetic/model', NOW - 500, 100_000, 10, 0, 150_000, 30_000, 0, 'PRIVATE_RAW');
  database.close();
  const records = await readMcodeUsage(dataDir, NOW - 3000);
  assert.deepEqual(records.map((record) => record.model), ['synthetic/model', 'synthetic/model', 'synthetic/model[272k+]']);
});
