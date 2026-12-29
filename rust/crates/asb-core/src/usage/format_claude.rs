//! Usage lines of the Claude Code transcripts (port of `src/usage-claude.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/provider/Drivers/claudeUsage.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! ASB keeps message.usage and the key of one count per message and request ID. Records hold tokens only, never message text.

use serde_json::Value;

use super::format_codex::parse_timestamp_ms;
use super::pricing::tier_model;
use super::types::is_object_or_array;
use super::{Tokens, UsageRecord};
use crate::js;

/// Claude Code uses this model for local placeholders that never reached the API.
pub const CLAUDE_SYNTHETIC_MODEL: &str = "<synthetic>";

/// A token count of a transcript: a number above 0 without its fraction, else 0.
pub fn token_count(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).filter(|value| *value > 0.0).map_or(0.0, f64::trunc)
}

/// Claude Code writes one record per assistant content block, and every one of those records repeats the usage object of the parent message.
/// The early records are written while the reply still streams, so their output count is partial. Summing them overcounts, so the scan keeps one
/// record per dedupe key with the larger counts.
/// At or after `tiers_from_ms`, the model gets the size tag of the prompt, and the 1-hour cache writes are a part of their own.
pub fn parse_claude_line(line: &str, tiers_from_ms: Option<f64>) -> Vec<UsageRecord> {
    js::parse(line).ok().and_then(|record| parse_claude_record(&record, tiers_from_ms)).unwrap_or_default()
}

fn parse_claude_record(record: &Value, tiers_from_ms: Option<f64>) -> Option<Vec<UsageRecord>> {
    if record.get("type")? != "assistant" {
        return None;
    }
    let message = record.get("message")?;
    let usage = message.get("usage").filter(|usage| is_object_or_array(usage))?;
    let timestamp_ms = parse_timestamp_ms(record.get("timestamp"))?;
    let model = message.get("model")?.as_str().filter(|model| !model.is_empty() && *model != CLAUDE_SYNTHETIC_MODEL)?;
    let message_id = message.get("id").and_then(Value::as_str);
    let request_id = record.get("requestId").and_then(Value::as_str);
    let count = |name: &str| token_count(usage.get(name));
    let mut tokens = Tokens {
        uncached: count("input_tokens"),
        cache_read: count("cache_read_input_tokens"),
        cache_write: count("cache_creation_input_tokens"),
        // Anthropic folds thinking tokens into output.
        output: count("output_tokens"),
    };
    let dedupe_key = (message_id.is_some() || request_id.is_some())
        .then(|| format!("{}:{}", message_id.unwrap_or_default(), request_id.unwrap_or_default()));
    let part = |model: String, tokens: Tokens, dedupe_key: Option<String>| UsageRecord {
        app: "claude",
        timestamp_ms,
        model,
        tokens,
        dedupe_key,
        session: None,
    };
    if tiers_from_ms.is_none_or(|from_ms| timestamp_ms < from_ms) {
        return Some(vec![part(model.to_owned(), tokens, dedupe_key)]);
    }
    let prompt = tokens.prompt();
    let base_model = tier_model(model, prompt, false);
    let hour = token_count(usage.get("cache_creation").and_then(|creation| creation.get("ephemeral_1h_input_tokens")));
    if hour == 0.0 || hour > tokens.cache_write {
        return Some(vec![part(base_model, tokens, dedupe_key)]);
    }
    tokens.cache_write -= hour;
    let extra = part(
        tier_model(model, prompt, true),
        Tokens { cache_write: hour, ..Tokens::default() },
        dedupe_key.as_ref().map(|key| format!("{key}:1h")),
    );
    Some(if tokens.any() { vec![part(base_model, tokens, dedupe_key), extra] } else { vec![extra] })
}
