import { promises as fs } from 'node:fs';
import path from 'node:path';
import { querySqliteJson } from './codex-data.mjs';
import { tierModel } from './usage-pricing.mjs';

const number = (value) => Number.isFinite(Number(value)) && Number(value) > 0 ? Math.trunc(Number(value)) : 0;

export async function mcodeDatabases(dataDir) {
  const file = path.join(dataDir, 'v2', 'sqlite', 'runtime-state.sqlite');
  return (await fs.lstat(file).catch(() => null))?.isFile() ? [file] : [];
}

export function mcodeUsageSql(sinceMs) {
  return `select id, session_id as session, model, ts as at, input_tokens as input, output_tokens as output,
    reasoning_tokens as reasoning, cache_read_tokens as cache_read, cache_write_tokens as cache_write
    from local_runtime_token_usage where ts >= ${Math.trunc(sinceMs)} order by ts, id;`;
}

export async function readMcodeUsage(dataDir, sinceMs, { query = querySqliteJson } = {}) {
  const records = [];
  for (const file of await mcodeDatabases(dataDir)) {
    try {
      for (const row of await query(file, mcodeUsageSql(sinceMs))) {
        const timestampMs = Number(row.at);
        if (!Number.isFinite(timestampMs) || timestampMs < sinceMs || typeof row.model !== 'string' || !row.model) continue;
        const tokens = { uncached: number(row.input), cacheRead: number(row.cache_read), cacheWrite: number(row.cache_write),
          output: number(row.output) + number(row.reasoning) };
        if (!Object.values(tokens).some((count) => count > 0)) continue;
        // A row is one model call.
        records.push({ app: 'mcode', timestampMs, model: tierModel(row.model, tokens.uncached + tokens.cacheRead + tokens.cacheWrite), tokens, dedupeKey: null,
          ...(typeof row.session === 'string' && row.session ? { session: row.session } : {}) });
      }
    } catch { /* An unreadable database gives no usage. */ }
  }
  return records;
}
