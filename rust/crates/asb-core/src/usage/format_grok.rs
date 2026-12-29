//! Usage lines of the Grok sessions (port of `src/usage-grok.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), packages/provider-grok/src/server/usage.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.

use serde_json::Value;

use super::format_claude::token_count;
use super::types::is_object;
use super::{Tokens, UsageRecord};
use crate::js;

pub fn parse_grok_line(line: &str) -> Vec<UsageRecord> {
    js::parse(line).ok().and_then(|record| parse_grok_record(&record)).unwrap_or_default()
}

fn parse_grok_record(record: &Value) -> Option<Vec<UsageRecord>> {
    let params = record.get("params")?;
    let update = params.get("update")?;
    let usage = update.get("usage").filter(|usage| is_object(usage))?;
    if update.get("sessionUpdate")? != "turn_completed" {
        return None;
    }
    let agent_ms = params.get("_meta").and_then(|meta| meta.get("agentTimestampMs")).and_then(Value::as_f64);
    let timestamp_ms = match agent_ms {
        Some(at) => at,
        None => {
            let at = record.get("timestamp")?.as_f64()?;
            if at > 1e12 { at } else { at * 1000.0 }
        }
    };
    let session_id = params.get("sessionId").and_then(Value::as_str).unwrap_or_default();
    let prompt_id = update.get("prompt_id").and_then(Value::as_str);
    let mut entries: Vec<(&str, &Value)> = match usage.get("modelUsage") {
        Some(Value::Object(models)) => models
            .iter()
            .filter(|(model, usage)| !model.is_empty() && is_object(usage))
            .map(|(model, usage)| (model.as_str(), usage))
            .collect(),
        _ => Vec::new(),
    };
    if entries.is_empty() {
        entries.push(("grok", usage));
    }
    let part = |(model, usage): (&str, &Value)| {
        let cache_read = token_count(usage.get("cachedReadTokens"));
        let cache_write = token_count(usage.get("cacheCreationTokens"));
        let tokens = Tokens {
            uncached: (token_count(usage.get("inputTokens")) - cache_read - cache_write).max(0.0),
            cache_read,
            cache_write,
            output: token_count(usage.get("outputTokens")),
        };
        tokens.any().then(|| UsageRecord {
            app: "grok",
            timestamp_ms,
            model: model.to_owned(),
            tokens,
            dedupe_key: prompt_id.map(|prompt_id| format!("{session_id}:{prompt_id}:{model}")),
            session: None,
        })
    };
    Some(entries.into_iter().filter_map(part).collect())
}
