//! Usage lines of the Pi sessions (port of `src/usage-pi.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), packages/provider-pi/src/server/usage.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.

use serde_json::{Value, json};

use super::format_claude::token_count;
use super::format_codex::parse_timestamp_ms;
use super::pricing::tier_model;
use super::types::is_object;
use super::{Tokens, UsageRecord};
use crate::js;

pub const PI_SUMMARY_MODEL: &str = "Tools/summaries";

/// The model of the newest attributed message of the file, for the compaction and branch summary entries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PiScanState {
    pub model: String,
}

impl PiScanState {
    /// The state of the disk cache.
    pub fn from_value(state: &Value) -> Option<Self> {
        let model = state.as_object().filter(|state| state.len() == 1)?.get("model")?.as_str()?;
        (js::utf16_len(model) <= 300).then(|| Self { model: model.to_owned() })
    }

    pub fn to_value(&self) -> Value {
        json!({ "model": self.model })
    }
}

fn nonempty(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

pub fn parse_pi_line(line: &str, state: &mut PiScanState) -> Option<UsageRecord> {
    let entry = js::parse(line).ok()?;
    let id = nonempty(entry.get("id"))?;
    let timestamp_ms = parse_timestamp_ms(entry.get("timestamp"))?;
    let entry_type = entry.get("type")?.as_str()?;
    let is_message = entry_type == "message";
    let is_summary = ["compaction", "branch_summary"].contains(&entry_type);
    let source = if is_message { entry.get("message")? } else { &entry };
    let is_attributed = match entry_type {
        "message" => match source.get("role")?.as_str()? {
            "assistant" => true,
            "toolResult" => false,
            _ => return None,
        },
        "usage" => true,
        _ if is_summary => false,
        _ => return None,
    };
    // The provider and the model. LiteLLM prices the bare model name, as T3 Code does; the provider stays in the dedupe key only.
    let own = if is_attributed {
        let provider = nonempty(source.get("provider"))?;
        let model = nonempty(source.get("model"))?;
        let response_model = source.get("responseModel").filter(|_| is_message);
        Some((provider, if response_model.is_some() { nonempty(response_model)? } else { model }))
    } else {
        None
    };
    if let Some((_, model)) = own {
        state.model = model.to_owned();
    }
    let usage = source.get("usage").filter(|usage| is_object(usage))?;
    if usage.get("cost").is_some_and(|cost| !is_object(cost)) {
        return None;
    }
    // A summary entry takes its own provider and model, else the model of the newest earlier attributed message.
    let summary_model = || {
        let own_model = nonempty(entry.get("provider")).and(nonempty(entry.get("model")));
        own_model.or(Some(state.model.as_str()).filter(|model| !model.is_empty())).filter(|_| is_summary)
    };
    let model = own.map(|(_, model)| model).or_else(summary_model).unwrap_or(PI_SUMMARY_MODEL);
    let key_model = own.map_or_else(|| PI_SUMMARY_MODEL.to_owned(), |(provider, _)| format!("{provider}/{model}"));
    let tokens = Tokens {
        uncached: token_count(usage.get("input")),
        cache_read: token_count(usage.get("cacheRead")),
        cache_write: token_count(usage.get("cacheWrite")),
        output: token_count(usage.get("output")),
    };
    if !tokens.any() {
        return None;
    }
    // A message, usage, or branch summary entry is one model call; a compaction can join two, and a tool result is no model call.
    let is_one_call = model != PI_SUMMARY_MODEL && entry_type != "compaction";
    Some(UsageRecord {
        app: "pi",
        timestamp_ms,
        model: if is_one_call { tier_model(model, tokens.prompt(), false) } else { model.to_owned() },
        tokens,
        dedupe_key: Some(js::stringify(&json!(["pi", id, entry["timestamp"], key_model]))),
        session: None,
    })
}
