//! Usage lines of the Codex rollouts (port of `src/usage-codex.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/provider/Drivers/codexUsage.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! ASB keeps the token_count deltas and the model carried forward from turn_context. It drops the service tiers (ASB prices them at the
//! standard rates), but tags a request above 200,000 or 272,000 input tokens. Records hold tokens only, never message text.

use serde_json::{Map, Value, json};

use super::pricing::tier_model;
use super::types::is_object_or_array;
use super::{Tokens, UsageRecord};
use crate::js;

const USAGE_FIELDS: [&str; 6] = [
    "input_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "output_tokens",
    "reasoning_output_tokens",
    "total_tokens",
];

/// `Number.isInteger(value) && value >= 0`
fn is_count(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value >= 0.0
}

pub fn parse_timestamp_ms(value: Option<&Value>) -> Option<f64> {
    js::date_parse(value?.as_str()?).map(|ms| ms as f64)
}

/// The counts of `USAGE_FIELDS`. All instances are valid.
#[derive(Clone, Copy, Debug, PartialEq)]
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

    fn to_value(self) -> Value {
        USAGE_FIELDS
            .iter()
            .zip(self.0)
            .map(|(name, count)| ((*name).to_owned(), js::number(count)))
            .collect::<Map<_, _>>()
            .into()
    }

    fn zip(self, other: Self, combine: impl Fn(f64, f64) -> f64) -> Option<Self> {
        Self::new(std::array::from_fn(|index| combine(self.0[index], other.0[index])))
    }
}

/// The cumulative counters of the last event.
#[derive(Clone, Debug, PartialEq)]
pub struct CumulativeUsage {
    /// The counts of `USAGE_FIELDS`. A field that a saved object does not have is NaN: it is equal to no count, and no difference with it is a count.
    counts: [f64; 6],
    /// A saved object with other fields, from a damaged cache file. The next save writes it again.
    saved: Option<Box<Value>>,
}

impl CumulativeUsage {
    /// The object must be valid as counts, where a missing field is 0 or the sum, but it keeps its fields.
    fn from_value(value: &Value) -> Option<Self> {
        CodexUsage::from_value(value)?;
        let counts = USAGE_FIELDS.map(|name| value.get(name).and_then(Value::as_f64).unwrap_or(f64::NAN));
        let has_all_fields = value.as_object()?.keys().eq(USAGE_FIELDS);
        Some(Self { counts, saved: (!has_all_fields).then(|| Box::new(value.clone())) })
    }

    fn to_value(&self) -> Value {
        self.saved.as_deref().cloned().unwrap_or_else(|| CodexUsage(self.counts).to_value())
    }

    fn advanced_by(previous: Option<&Self>, last: CodexUsage) -> Option<Self> {
        let previous =
            previous.map_or([0.0; 6], |previous| previous.counts.map(|count| if count.is_nan() { 0.0 } else { count }));
        CodexUsage(previous).zip(last, |a, b| a + b).map(Self::from)
    }
}

impl From<CodexUsage> for CumulativeUsage {
    fn from(usage: CodexUsage) -> Self {
        Self { counts: usage.0, saved: None }
    }
}

/// `token_count` events carry no model, so the model comes from the most recent `turn_context`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexScanState {
    pub model: String,
    pub last_usage_signature: Option<String>,
    pub last_cumulative_usage: Option<CumulativeUsage>,
    pub malformed_records: f64,
    pub saw_session_meta: bool,
    pub suppressing_fork_copies: bool,
    pub fork_copy_anchor_ms: f64,
    /// A saved state with other fields, from a damaged cache file. The next save writes them again.
    pub saved: Option<Box<Map<String, Value>>>,
}

const STATE_FIELDS: [&str; 7] = [
    "model",
    "lastUsageSignature",
    "lastCumulativeUsage",
    "malformedRecords",
    "sawSessionMeta",
    "suppressingForkCopies",
    "forkCopyAnchorMs",
];

impl CodexScanState {
    /// The disk cache keeps this state so that a grown rollout resumes with the right model and counters.
    pub fn from_value(state: &Value) -> Option<Self> {
        let optional = |name: &str| state.get(name).map(|value| Some(value).filter(|value| !value.is_null()));
        Some(Self {
            model: state.get("model")?.as_str()?.to_owned(),
            last_usage_signature: match optional("lastUsageSignature")? {
                Some(signature) => Some(signature.as_str()?.to_owned()),
                None => None,
            },
            last_cumulative_usage: match optional("lastCumulativeUsage")? {
                Some(usage) => Some(CumulativeUsage::from_value(usage)?),
                None => None,
            },
            malformed_records: state.get("malformedRecords")?.as_f64().filter(|count| is_count(*count))?,
            saw_session_meta: state.get("sawSessionMeta")?.as_bool()?,
            suppressing_fork_copies: state.get("suppressingForkCopies")?.as_bool()?,
            fork_copy_anchor_ms: state.get("forkCopyAnchorMs")?.as_f64()?,
            saved: state.as_object().filter(|state| !state.keys().eq(STATE_FIELDS)).cloned().map(Box::new),
        })
    }

    pub fn to_value(&self) -> Value {
        let values = [
            json!(self.model),
            json!(self.last_usage_signature),
            json!(self.last_cumulative_usage.as_ref().map(CumulativeUsage::to_value)),
            js::number(self.malformed_records),
            json!(self.saw_session_meta),
            json!(self.suppressing_fork_copies),
            js::number(self.fork_copy_anchor_ms),
        ];
        let mut state = self.saved.as_deref().cloned().unwrap_or_default();
        state.extend(STATE_FIELDS.map(str::to_owned).into_iter().zip(values));
        state.into()
    }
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
    let signature = last.map(|last| js::stringify(&last.to_value()));

    if state.suppressing_fork_copies {
        if timestamp_ms - state.fork_copy_anchor_ms < FORK_COPY_MAX_GAP_MS {
            state.fork_copy_anchor_ms = timestamp_ms;
            // Copied history is already billed in the parent, but establishes the child's baseline.
            if let Some(cumulative) = cumulative {
                state.last_cumulative_usage = Some(cumulative.into());
            } else if let Some(last) = last.filter(|_| !has_cumulative && signature != state.last_usage_signature) {
                state.last_cumulative_usage = CumulativeUsage::advanced_by(state.last_cumulative_usage.as_ref(), last);
            }
            state.last_usage_signature = signature;
            return None;
        }
        state.suppressing_fork_copies = false;
        state.last_usage_signature = None;
    }

    let previous = state.last_cumulative_usage.clone();
    // A valid snapshot remains the next baseline even when its paired request is malformed.
    if let Some(cumulative) = cumulative {
        state.last_cumulative_usage = Some(cumulative.into());
    }
    let Some(last) = last.filter(|_| !has_cumulative || cumulative.is_some()) else {
        state.malformed_records += 1.0;
        return None;
    };
    let [input, cached_input, cache_write_input, output, _, total] = last.0;

    // Zero-component counters report context size, not a request: fill_to_context_window, or the post-compaction marker whose total is the new
    // context size (its cumulative may reset to zero).
    if input + output == 0.0 {
        state.last_usage_signature = None;
        return None;
    }

    if cumulative.zip(previous.as_ref()).is_some_and(|(cumulative, previous)| cumulative.0 == previous.counts) {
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
        let reconciled = || match &previous {
            None => cumulative.zip(last, |a, b| a - b).is_some(),
            Some(previous) => (0..6).all(|index| cumulative.0[index] - previous.counts[index] == last.0[index]),
        };
        if !restarted && !reconciled() {
            state.malformed_records += 1.0;
            return None;
        }
    } else {
        if signature == state.last_usage_signature {
            return None;
        }
        // Advance expected totals for billed legacy requests so a cumulative re-emission is stale.
        let Some(advanced) = CumulativeUsage::advanced_by(previous.as_ref(), last) else {
            state.malformed_records += 1.0;
            return None;
        };
        state.last_cumulative_usage = Some(advanced);
    }
    state.last_usage_signature = signature;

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
