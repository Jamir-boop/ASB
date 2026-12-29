//! `test/usage-grok.test.mjs`

use asb_core::usage::UsageRecord;
use asb_core::usage::format_grok::parse_grok_line;
use serde_json::{Value, json};

use super::tokens;

const AT: i64 = 1_790_000_000_123;

fn counts() -> Value {
    json!({ "inputTokens": 100.9, "cachedReadTokens": 30, "cacheCreationTokens": 10, "outputTokens": 20, "reasoningTokens": 9 })
}

fn turn(usage: Value) -> Value {
    json!({ "timestamp": 1_790_000_000, "params": { "sessionId": "s1", "_meta": { "agentTimestampMs": AT },
        "update": { "sessionUpdate": "turn_completed", "prompt_id": "p1", "usage": usage } } })
}

fn parse(line: &Value) -> Vec<UsageRecord> {
    parse_grok_line(&line.to_string())
}

fn record(model: &str, uncached: i64, key: Option<&str>) -> UsageRecord {
    UsageRecord {
        app: "grok",
        timestamp_ms: AT as f64,
        model: model.into(),
        tokens: tokens(uncached, 30, 10, 20),
        dedupe_key: key.map(str::to_owned),
        session: None,
    }
}

fn remove(value: &mut Value, name: &str) {
    value.as_object_mut().unwrap().remove(name).unwrap();
}

#[test]
fn a_completed_turn_returns_all_models_in_order_with_disjoint_tokens_and_keys() {
    let mut small = counts();
    small["inputTokens"] = 2.into();
    let usage =
        json!({ "modelUsage": { "grok-test-a": counts(), "grok-test-b": small, "": counts(), "invalid": null } });
    let wanted =
        [record("grok-test-a", 60, Some("s1:p1:grok-test-a")), record("grok-test-b", 0, Some("s1:p1:grok-test-b"))];
    assert_eq!(parse(&turn(usage)), wanted);
}

#[test]
fn top_level_fallback_timestamp_fallback_and_missing_prompt_id() {
    let mut line = turn(counts());
    remove(&mut line["params"]["update"], "prompt_id");
    assert_eq!(parse(&line), [record("grok", 60, None)]);
    remove(&mut line["params"], "_meta");
    assert_eq!(parse(&line)[0].timestamp_ms, 1_790_000_000_000.0);
    line["timestamp"] = AT.into();
    assert_eq!(parse(&line)[0].timestamp_ms, AT as f64);
    remove(&mut line, "timestamp");
    assert_eq!(parse(&line), []);
}

#[test]
fn invalid_incomplete_and_empty_turns_have_no_usage_and_costs_have_no_effect() {
    assert_eq!(parse_grok_line("{broken"), []);
    let mut started = turn(counts());
    started["params"]["update"]["sessionUpdate"] = "turn_started".into();
    assert_eq!(parse(&started), []);
    for usage in [json!({}), json!({ "inputTokens": -3, "outputTokens": "4", "cachedReadTokens": null }), json!([])] {
        assert_eq!(parse(&turn(usage)), []);
    }
    let with_cost = |cost: i64| {
        let mut usage = counts();
        usage["costUsdTicks"] = cost.into();
        usage
    };
    assert_eq!(parse(&turn(with_cost(900_000_000))), parse(&turn(counts())));
    let per_model = |cost: i64| parse(&turn(json!({ "modelUsage": { "grok-test": with_cost(cost) } })));
    assert_eq!(per_model(1), per_model(999));
}
