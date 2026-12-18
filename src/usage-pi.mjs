// Ported from T3 Code (https://github.com/pingdotgg/t3code), packages/provider-pi/src/server/usage.ts, commit 3cb16cf. MIT License, Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
import { tokenCount } from './usage-claude.mjs';
import { parseTimestampMs } from './usage-codex.mjs';
import { tierModel } from './usage-pricing.mjs';

const object = (value) => typeof value === 'object' && value !== null && !Array.isArray(value);
const nonempty = (value) => typeof value === 'string' && value.length > 0;
export const PI_SUMMARY_MODEL = 'Tools/summaries';

// The state keeps the model of the newest attributed message of the file, for the compaction and branch summary entries.
export function parsePiLine(line, state = { model: '' }) {
  let entry;
  try { entry = JSON.parse(line); } catch { return []; }
  if (!object(entry) || !nonempty(entry.id)) return [];
  const timestampMs = parseTimestampMs(entry.timestamp);
  if (timestampMs === null) return [];
  const source = entry.type === 'message' ? entry.message : entry;
  let attributed = false;
  if (entry.type === 'message') {
    if (!object(source) || !['assistant', 'toolResult'].includes(source.role)) return [];
    attributed = source.role === 'assistant';
  } else if (entry.type === 'usage') attributed = true;
  else if (!['compaction', 'branch_summary'].includes(entry.type)) return [];
  if (attributed && (!nonempty(source.provider) || !nonempty(source.model)
    || (entry.type === 'message' && Object.hasOwn(source, 'responseModel') && !nonempty(source.responseModel)))) return [];
  // LiteLLM prices the bare model name, as T3 Code does; the provider stays in the dedupe key only.
  const own = attributed ? (entry.type === 'message' ? source.responseModel ?? source.model : source.model) : null;
  if (own !== null) state.model = own;
  const usage = source.usage;
  if (!object(usage)) return [];
  if (Object.hasOwn(usage, 'cost') && !object(usage.cost)) return [];
  const summary = ['compaction', 'branch_summary'].includes(entry.type);
  // A summary entry takes its own provider and model, else the model of the newest earlier attributed message.
  const summaryModel = summary && nonempty(entry.provider) && nonempty(entry.model) ? entry.model : summary && state.model;
  const model = own ?? (summaryModel || PI_SUMMARY_MODEL);
  const keyModel = attributed ? `${source.provider}/${model}` : PI_SUMMARY_MODEL;
  const tokens = { uncached: tokenCount(usage.input), cacheRead: tokenCount(usage.cacheRead),
    cacheWrite: tokenCount(usage.cacheWrite), output: tokenCount(usage.output) };
  if (!Object.values(tokens).some((count) => count > 0)) return [];
  // A message, usage, or branch summary entry is one model call; a compaction can join two, and a tool result is no model call.
  const oneCall = model !== PI_SUMMARY_MODEL && entry.type !== 'compaction';
  return [{ app: 'pi', timestampMs, model: oneCall ? tierModel(model, tokens.uncached + tokens.cacheRead + tokens.cacheWrite) : model, tokens,
    dedupeKey: JSON.stringify(['pi', entry.id, entry.timestamp, keyModel]) }];
}

const validState = (state) => object(state) && Object.keys(state).join() === 'model' && typeof state.model === 'string' && state.model.length <= 300;

// Version 2: summaries take a model and calls take tier tags, so older cache entries are read again.
export const piUsageFormat = {
  app: 'pi', markers: ['"usage"'], cacheVersion: 2, initialState: () => ({ model: '' }), validState, parseLine: parsePiLine,
};
