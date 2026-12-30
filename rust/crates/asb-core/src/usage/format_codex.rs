//! Usage lines of the Codex rollouts (port of `src/usage-codex.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/provider/Drivers/codexUsage.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! ASB keeps the token_count deltas and the model carried forward from turn_context. It drops the service tiers (ASB prices them at the
//! standard rates), but tags a request above 200,000 or 272,000 input tokens. Records hold tokens only, never message text.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::pricing::tier_model;
use super::types::is_object_or_array;
use super::{Tokens, UsageRecord};
use crate::js;

/// `Number.isInteger(value) && value >= 0`
fn is_count(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value >= 0.0
}

pub fn parse_timestamp_ms(value: Option<&Value>) -> Option<f64> {
    js::date_parse(value?.as_str()?).map(|ms| ms as f64)
}

/// The input tokens, the cached and the cache write tokens of them, the output tokens, the reasoning tokens of them, and the total.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodexUsage([f64; 6]);

impl CodexUsage {
    fn new(counts: [f64; 6]) -> Option<Self> {
        let [input, cached, cache_write, output, reasoning, total] = counts;
        let is_valid = counts.into_iter().all(is_count)
            && cached + cache_write <= input
            && reasoning <= output
            && total >= input + output;
        is_valid.then_some(Self(counts))
    }

    fn from_value(value: &Value) -> Option<Self> {
        let count = |name: &str, missing: f64| value.get(name).map_or(Some(missing), Value::as_f64);
        let input = value.get("input_tokens")?.as_f64()?;
        let output = value.get("output_tokens")?.as_f64()?;
        Self::new([
            input,
            count("cached_input_tokens", 0.0)?,
            count("cache_write_input_tokens", 0.0)?,
            output,
            count("reasoning_output_tokens", 0.0)?,
            count("total_tokens", input + output)?,
        ])
    }

    fn advanced_by(previous: Option<Self>, last: Self) -> Option<Self> {
        previous.unwrap_or(Self([0.0; 6])).zip(last, |a, b| a + b)
    }

    fn zip(self, other: Self, combine: impl Fn(f64, f64) -> f64) -> Option<Self> {
        Self::new(std::array::from_fn(|index| combine(self.0[index], other.0[index])))
    }
}

/// `token_count` events carry no model, so the model comes from the most recent `turn_context`.
/// The disk cache keeps this state, so that a grown rollout resumes with the right model and counters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodexScanState {
    pub model: String,
    pub last_usage: Option<CodexUsage>,
    pub last_cumulative_usage: Option<CodexUsage>,
    pub malformed_records: f64,
    pub saw_session_meta: bool,
    pub suppressing_fork_copies: bool,
    pub fork_copy_anchor_ms: f64,
}

/// Forks copy and restamp parent history in a burst (0-40ms gaps); genuine child usage follows a model turn (5s+ observed).
const FORK_COPY_MAX_GAP_MS: f64 = 1000.0;

fn is_forked_session_meta(payload: &Value) -> bool {
    let parent = payload.pointer("/source/subagent/thread_spawn/parent_thread_id");
    payload.get("forked_from_id").is_some_and(Value::is_string) || parent.is_some_and(Value::is_string)
}

/// Cumulative counters validate request deltas. Older events without cumulative counters use normalized consecutive-request deduplication.
/// Records at or after `tiers_from_ms` get the size tag of their request in the model name.
pub fn parse_codex_line(line: &str, state: &mut CodexScanState, tiers_from_ms: Option<f64>) -> Option<UsageRecord> {
    parse_codex_record(&js::parse(line).ok()?, state, tiers_from_ms)
}

fn parse_codex_record(record: &Value, state: &mut CodexScanState, tiers_from_ms: Option<f64>) -> Option<UsageRecord> {
    let payload = record.get("payload").filter(|payload| is_object_or_array(payload))?;
    let record_type = record.get("type").and_then(Value::as_str);

    if record_type == Some("session_meta") {
        // Only the first meta identifies this session; copied ancestor metas would misattribute later records.
        if state.saw_session_meta {
            return None;
        }
        state.saw_session_meta = true;
        if let Some(meta_timestamp_ms) =
            parse_timestamp_ms(record.get("timestamp")).filter(|_| is_forked_session_meta(payload))
        {
            state.suppressing_fork_copies = true;
            state.fork_copy_anchor_ms = meta_timestamp_ms;
        }
        return None;
    }

    if record_type == Some("turn_context") {
        if let Some(model) = payload.get("model").and_then(Value::as_str) {
            model.clone_into(&mut state.model);
        }
        return None;
    }

    if payload.get("type")? != "token_count" {
        return None;
    }
    let info = payload.get("info").filter(|info| is_object_or_array(info))?;

    // Codex may re-emit these counters after the model or timestamp becomes available.
    let timestamp_ms = parse_timestamp_ms(record.get("timestamp")).filter(|_| !state.model.is_empty())?;

    let last = info.get("last_token_usage").and_then(CodexUsage::from_value);
    let raw_cumulative = info.get("total_token_usage").filter(|usage| !usage.is_null());
    let has_cumulative = raw_cumulative.is_some();
    let cumulative = raw_cumulative.and_then(CodexUsage::from_value);

    if state.suppressing_fork_copies {
        if timestamp_ms - state.fork_copy_anchor_ms < FORK_COPY_MAX_GAP_MS {
            state.fork_copy_anchor_ms = timestamp_ms;
            // Copied history is already billed in the parent, but establishes the child's baseline.
            if let Some(cumulative) = cumulative {
                state.last_cumulative_usage = Some(cumulative);
            } else if let Some(usage) = last.filter(|_| !has_cumulative && last != state.last_usage) {
                state.last_cumulative_usage = CodexUsage::advanced_by(state.last_cumulative_usage, usage);
            }
            state.last_usage = last;
            return None;
        }
        state.suppressing_fork_copies = false;
        state.last_usage = None;
    }

    let previous = state.last_cumulative_usage;
    // A valid snapshot remains the next baseline even when its paired request is malformed.
    if let Some(cumulative) = cumulative {
        state.last_cumulative_usage = Some(cumulative);
    }
    let Some(last) = last.filter(|_| !has_cumulative || cumulative.is_some()) else {
        state.malformed_records += 1.0;
        return None;
    };
    let [input, cached_input, cache_write_input, output, _, total] = last.0;

    // Zero-component counters report context size, not a request: fill_to_context_window, or the post-compaction marker whose total is the new
    // context size (its cumulative may reset to zero).
    if input + output == 0.0 {
        state.last_usage = None;
        return None;
    }

    if cumulative.is_some() && cumulative == previous {
        return None;
    }

    if total != input + output {
        state.malformed_records += 1.0;
        return None;
    }

    if let Some(cumulative) = cumulative {
        // A session resumed in a new Codex process restarts its cumulative counters at this request.
        let restarted = cumulative == last;
        // Forks and paginated continuations can inherit totals without copying a counter snapshot. Only bill the latest request, and require the
        // unseen prefix to be valid usage too.
        let reconciled = || match previous {
            None => cumulative.zip(last, |a, b| a - b).is_some(),
            Some(previous) => (0..6).all(|index| cumulative.0[index] - previous.0[index] == last.0[index]),
        };
        if !restarted && !reconciled() {
            state.malformed_records += 1.0;
            return None;
        }
    } else {
        if Some(last) == state.last_usage {
            return None;
        }
        // Advance expected totals for billed legacy requests so a cumulative re-emission is stale.
        let Some(advanced) = CodexUsage::advanced_by(previous, last) else {
            state.malformed_records += 1.0;
            return None;
        };
        state.last_cumulative_usage = Some(advanced);
    }
    state.last_usage = Some(last);

    // Codex reports input_tokens inclusive of the cached portion; output_tokens includes the reasoning tokens.
    let tokens = Tokens {
        uncached: input - cached_input - cache_write_input,
        cache_read: cached_input,
        cache_write: cache_write_input,
        output,
    };
    if tokens.sum() == 0.0 {
        return None;
    }
    let is_tagged = tiers_from_ms.is_some_and(|from_ms| timestamp_ms >= from_ms);
    let model = if is_tagged { tier_model(&state.model, input, false) } else { state.model.clone() };
    Some(UsageRecord { app: "codex", timestamp_ms, model, tokens, dedupe_key: None, session: None })
}
