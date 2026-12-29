//! `test/usage-pi.test.mjs`

use asb_core::js;
use asb_core::usage::UsageRecord;
use asb_core::usage::format_pi::{PiScanState, parse_pi_line};
use asb_core::usage::pricing::{parse_rate_table, price_tokens};
use serde_json::{Value, json};

use super::{ms, tokens};

const TIME: &str = "2026-10-20T12:00:00Z";

fn usage() -> Value {
    json!({ "input": 10.9, "cacheRead": 20, "cacheWrite": 3, "output": 8, "reasoning": 2, "cost": { "total": 50 } })
}

/// `base` with the fields of `changes`.
fn with(base: &Value, changes: Value) -> Value {
    let mut result = base.clone();
    result.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    result
}

fn message() -> Value {
    json!({ "role": "assistant", "provider": "provider-test", "model": "model-test", "usage": usage() })
}

fn message_entry(changes: Value) -> Value {
    json!({ "id": "entry-a", "timestamp": TIME, "type": "message", "message": with(&message(), changes) })
}

fn entry(id: &str, entry_type: &str, usage: Value) -> Value {
    json!({ "id": id, "timestamp": TIME, "type": entry_type, "usage": usage })
}

fn parse(entry: &Value) -> Option<UsageRecord> {
    parse_pi_line(&entry.to_string(), &mut PiScanState::default())
}

fn key(id: &str, model: &str) -> Option<String> {
    Some(js::stringify(&json!(["pi", id, TIME, model])))
}

/// The record model is the bare name that LiteLLM prices; the provider stays in the dedupe key only.
fn check(entry: &Value, model: &str, key_model: &str) {
    let wanted = UsageRecord {
        app: "pi",
        timestamp_ms: ms(TIME),
        model: model.into(),
        tokens: tokens(10, 20, 3, 8),
        dedupe_key: key("entry-a", key_model),
        session: None,
    };
    assert_eq!(parse(entry), Some(wanted));
}

#[test]
fn assistant_model_attribution_and_usage_records() {
    check(&message_entry(json!({ "responseModel": "actual-test" })), "actual-test", "provider-test/actual-test");
    check(&message_entry(json!({})), "model-test", "provider-test/model-test");
    let named =
        with(&entry("entry-a", "usage", usage()), json!({ "provider": "provider-test", "model": "model-test" }));
    check(&named, "model-test", "provider-test/model-test");
}

#[test]
fn pi_usage_is_priced_by_its_bare_model_name_and_two_providers_keep_two_dedupe_keys() {
    let record =
        |provider: &str| parse(&message_entry(json!({ "provider": provider, "model": "claude-sonnet-4-5" }))).unwrap();
    let first = record("anthropic");
    assert_eq!(first.model, "claude-sonnet-4-5");
    let table = parse_rate_table(
        &json!({ "claude-sonnet-4-5": { "input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6 } }),
    );
    assert_eq!(price_tokens(&table, &first.model, first.tokens).unwrap().total, 0.000_049);
    assert_ne!(record("openrouter").dedupe_key, first.dedupe_key);
}

#[test]
fn tool_results_have_no_model_and_a_summary_with_no_earlier_model_in_its_file_stays_tools_summaries() {
    let tool_result = json!({ "id": "entry-a", "timestamp": TIME, "type": "message", "message": { "role": "toolResult", "usage": usage() } });
    check(&tool_result, "Tools/summaries", "Tools/summaries");
    for entry_type in ["compaction", "branch_summary"] {
        check(&entry("entry-a", entry_type, usage()), "Tools/summaries", "Tools/summaries");
    }
}

#[test]
fn a_summary_takes_its_own_provider_and_model_else_the_model_of_the_newest_earlier_message_of_the_file() {
    let mut state = PiScanState::default();
    let mut read = |entry: Value| parse_pi_line(&entry.to_string(), &mut state).unwrap();
    assert_eq!(read(entry("c0", "compaction", usage())).model, "Tools/summaries");
    read(message_entry(json!({ "model": "model-old" })));
    read(message_entry(json!({ "model": "model-a", "responseModel": "model-b" })));
    read(
        json!({ "id": "t1", "timestamp": TIME, "type": "message", "message": { "role": "toolResult", "usage": usage() } }),
    );
    let compaction = read(entry("c1", "compaction", usage()));
    assert_eq!((compaction.model.as_str(), compaction.dedupe_key), ("model-b", key("c1", "Tools/summaries")));
    let own =
        with(&entry("b1", "branch_summary", usage()), json!({ "provider": "provider-test", "model": "model-own" }));
    let own = read(own);
    assert_eq!((own.model.as_str(), own.dedupe_key), ("model-own", key("b1", "Tools/summaries")));
    // The state is valid for the scan cache.
    assert_eq!(PiScanState::from_value(&state.to_value()), Some(state));
    assert_eq!(PiScanState::from_value(&Value::Null), None);
}

#[test]
fn messages_usage_entries_and_branch_summaries_are_one_model_call_each_and_get_the_tier_tag_and_a_compaction_can_join_two()
 {
    let big = json!({ "input": 250_000, "cacheRead": 60_000, "cacheWrite": 1, "output": 8 });
    let mut state = PiScanState::default();
    let mut read = |entry: Value| parse_pi_line(&entry.to_string(), &mut state).unwrap();
    let assistant = read(message_entry(json!({ "usage": big })));
    assert_eq!(assistant.model, "model-test[272k+]");
    assert_eq!(assistant.dedupe_key, key("entry-a", "provider-test/model-test"));
    let smaller = with(&big, json!({ "input": 140_000 }));
    let names = json!({ "provider": "provider-test", "model": "model-test" });
    assert_eq!(read(with(&entry("entry-a", "usage", smaller), names)).model, "model-test[200k+]");
    assert_eq!(read(entry("entry-a", "branch_summary", big.clone())).model, "model-test[272k+]");
    assert_eq!(read(entry("entry-a", "compaction", big.clone())).model, "model-test");
    assert_eq!(read(message_entry(json!({ "role": "toolResult", "usage": big }))).model, "Tools/summaries");
}

#[test]
fn only_the_entry_union_with_valid_identity_time_and_usage_is_accepted() {
    let valid = message_entry(json!({}));
    let mut no_id = valid.clone();
    no_id.as_object_mut().unwrap().remove("id");
    let mut invalid = vec![json!({ "type": "session", "id": "session-test" }), no_id, Value::Null];
    invalid.extend(
        [json!({ "id": "" }), json!({ "timestamp": "bad" }), json!({ "timestamp": 123 })]
            .map(|change| with(&valid, change)),
    );
    invalid.extend(
        [
            json!({ "usage": {} }),
            json!({ "usage": [] }),
            json!({ "role": "user" }),
            json!({ "provider": "" }),
            json!({ "model": "" }),
            json!({ "responseModel": "" }),
            json!({ "responseModel": null }),
            json!({ "usage": { "input": 2, "cost": [] } }),
        ]
        .map(message_entry),
    );
    assert!(parse(&valid).is_some());
    for entry in invalid {
        assert_eq!(parse(&entry), None, "{entry}");
    }
    assert_eq!(parse_pi_line("{broken", &mut PiScanState::default()), None);
}
