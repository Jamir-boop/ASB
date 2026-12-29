//! `test/usage-codex.test.mjs`. Cases from T3 Code's codexUsage.test.ts (MIT, Copyright (c) 2026 T3 Tools Inc.), without the service tiers.

use asb_core::usage::UsageRecord;
use asb_core::usage::format_codex::{CodexScanState, parse_codex_line};
use serde_json::{Value, json};

use super::{ms, tokens};

const TIME: &str = "2026-08-01T05:17:49.919Z";
const FORK_TIME: &str = "2026-08-01T05:00:00.000Z";

/// A reader with its state and tier start.
#[derive(Default)]
struct Reader {
    state: CodexScanState,
    tiers_from_ms: Option<f64>,
}

impl Reader {
    fn line(&mut self, line: &Value) -> Option<UsageRecord> {
        self.text(&line.to_string())
    }

    fn text(&mut self, line: &str) -> Option<UsageRecord> {
        parse_codex_line(line, &mut self.state, self.tiers_from_ms)
    }

    fn with_model() -> Self {
        let mut reader = Self::default();
        assert_eq!(reader.line(&turn_context("gpt-test-1", TIME)), None);
        reader
    }

    fn output(&mut self, line: &Value) -> Option<f64> {
        self.line(line).map(|record| record.tokens.output)
    }
}

fn turn_context(model: &str, time: &str) -> Value {
    json!({ "type": "turn_context", "timestamp": time, "payload": { "type": "turn_context", "model": model } })
}

fn counters(input: i64, output: i64) -> Value {
    json!({
        "input_tokens": input, "cached_input_tokens": 0, "cache_write_input_tokens": 0, "output_tokens": output,
        "reasoning_output_tokens": 0, "total_tokens": input + output,
    })
}

fn with(counters: &Value, name: &str, value: impl Into<Value>) -> Value {
    let mut counters = counters.clone();
    counters[name] = value.into();
    counters
}

fn cached(input: i64, output: i64, cached: i64) -> Value {
    with(&counters(input, output), "cached_input_tokens", cached)
}

fn counted_at(last: &Value, total: Option<&Value>, time: &str) -> Value {
    let mut info = json!({ "last_token_usage": last });
    if let Some(total) = total {
        info["total_token_usage"] = total.clone();
    }
    json!({ "type": "event_msg", "timestamp": time, "payload": { "type": "token_count", "info": info } })
}

fn counted(last: &Value, total: &Value) -> Value {
    counted_at(last, Some(total), TIME)
}

fn legacy(last: &Value) -> Value {
    counted_at(last, None, TIME)
}

fn token_count(input: i64, cached: i64, output: i64, reasoning: i64) -> Value {
    legacy(&json!({
        "input_tokens": input, "cached_input_tokens": cached, "cache_write_input_tokens": 0, "output_tokens": output,
        "reasoning_output_tokens": reasoning,
    }))
}

#[test]
fn cumulative_token_count_totals_become_per_request_deltas_with_the_turn_context_model() {
    let mut reader = Reader::with_model();
    let wanted = UsageRecord {
        app: "codex",
        timestamp_ms: ms(TIME),
        model: "gpt-test-1".into(),
        tokens: tokens(400, 600, 0, 100),
        dedupe_key: None,
        session: None,
    };
    assert_eq!(reader.line(&counted(&cached(1000, 100, 600), &cached(1000, 100, 600))), Some(wanted));
    // The second request: the totals grow by exactly the request.
    let second = counted(&cached(500, 50, 300), &cached(1500, 150, 900));
    assert_eq!(reader.line(&second).unwrap().tokens, tokens(200, 300, 0, 50));
    // A re-emitted snapshot with the same totals is not a new request.
    assert_eq!(reader.line(&second), None);
}

#[test]
fn a_model_change_mid_file_carries_the_new_model_forward() {
    let mut reader = Reader::with_model();
    assert_eq!(reader.line(&counted(&counters(100, 20), &counters(100, 20))).unwrap().model, "gpt-test-1");
    reader.line(&turn_context("gpt-test-2", TIME));
    let after = reader.line(&counted(&counters(10, 2), &counters(110, 22))).unwrap();
    assert_eq!((after.model.as_str(), after.tokens.output), ("gpt-test-2", 2.0));
    // A turn_context with no model keeps the last one.
    reader.line(&json!({ "type": "turn_context", "payload": { "type": "turn_context" } }));
    assert_eq!(reader.line(&counted(&counters(5, 1), &counters(115, 23))).unwrap().model, "gpt-test-2");
}

#[test]
fn attributes_usage_and_keeps_reasoning_inside_output() {
    let record = Reader::with_model().line(&token_count(19239, 11008, 299, 116)).unwrap();
    assert_eq!(record.tokens, tokens(19239 - 11008, 11008, 0, 299));
}

#[test]
fn skips_a_repeated_token_count_so_deltas_are_not_double_counted() {
    let mut reader = Reader::with_model();
    assert!(reader.line(&token_count(100, 0, 10, 0)).is_some());
    assert_eq!(reader.line(&token_count(100, 0, 10, 0)), None);
}

#[test]
fn does_not_consume_counters_before_the_model_and_timestamp_are_valid() {
    let mut reader = Reader::default();
    assert_eq!(reader.line(&token_count(100, 0, 10, 0)), None);
    reader.line(&turn_context("gpt-test-1", TIME));
    assert!(reader.line(&token_count(100, 0, 10, 0)).is_some());
    let mut reader = Reader::default();
    let line = counted(&counters(100, 20), &counters(100, 20));
    assert_eq!(reader.line(&line), None);
    reader.line(&turn_context("gpt-test-1", TIME));
    assert_eq!(reader.text(&line.to_string().replace(TIME, "invalid")), None);
    assert_eq!(reader.output(&line), Some(20.0));
    assert_eq!(reader.state.malformed_records, 0.0);
}

#[test]
fn does_not_rebill_legacy_requests_or_drop_the_next_cumulative_delta() {
    for has_initial_cumulative in [false, true] {
        let mut reader = Reader::with_model();
        let first = counters(100, 20);
        let first_line = if has_initial_cumulative { counted(&first, &first) } else { legacy(&first) };
        assert_eq!(reader.output(&first_line), Some(20.0));
        assert_eq!(reader.line(&legacy(&first)), None);
        assert_eq!(reader.output(&legacy(&counters(20, 5))), Some(5.0));
        assert_eq!(reader.line(&counted(&counters(20, 5), &counters(120, 25))), None);
        assert_eq!(reader.output(&counted(&counters(10, 2), &counters(130, 27))), Some(2.0));
        assert_eq!(reader.state.malformed_records, 0.0);
    }
}

#[test]
fn does_not_bill_a_context_window_estimate_or_a_post_compaction_marker() {
    let mut reader = Reader::with_model();
    reader.line(&counted(&counters(100, 20), &counters(100, 20)));
    let empty = |total: i64| with(&counters(0, 0), "total_tokens", total);
    assert_eq!(reader.line(&counted(&empty(880), &empty(1000))), None);
    let after = counted(&counters(10, 2), &with(&counters(10, 2), "total_tokens", 1012));
    assert_eq!(reader.output(&after), Some(2.0));
    assert_eq!(reader.line(&counted(&empty(26387), &counters(0, 0))), None);
    assert_eq!(reader.output(&counted(&counters(30, 5), &counters(30, 5))), Some(5.0));
    assert_eq!(reader.state.malformed_records, 0.0);
}

#[test]
fn bills_the_first_request_after_a_resume_restarts_the_cumulative_counters() {
    let mut reader = Reader::with_model();
    reader.line(&counted(&counters(100, 20), &counters(100, 20)));
    assert_eq!(reader.output(&counted(&counters(30, 5), &counters(30, 5))), Some(5.0));
    assert_eq!(reader.output(&counted(&counters(10, 2), &counters(40, 7))), Some(2.0));
}

#[test]
fn skips_malformed_request_or_cumulative_counters_and_recovers() {
    let request = counters(100, 20);
    for (bad_line, next_total) in [
        (counted(&with(&request, "cached_input_tokens", -1), &counters(200, 40)), counters(300, 60)),
        (counted(&request, &with(&counters(200, 40), "output_tokens", "40")), counters(200, 40)),
    ] {
        let mut reader = Reader::with_model();
        reader.line(&counted(&request, &request));
        assert_eq!(reader.line(&bad_line), None);
        assert_eq!(reader.state.malformed_records, 1.0);
        assert_eq!(reader.output(&counted(&request, &next_total)), Some(20.0));
    }
}

#[test]
fn drops_the_re_stamped_copied_burst_of_a_forked_rollout_and_keeps_the_first_real_event() {
    let mut reader = Reader::default();
    let meta = |payload: Value| json!({ "type": "session_meta", "timestamp": FORK_TIME, "payload": payload });
    reader.line(&meta(json!({ "type": "session_meta", "id": "child", "forked_from_id": "parent" })));
    reader.line(&meta(json!({ "type": "session_meta", "id": "parent" })));
    reader.line(&turn_context("gpt-test-1", FORK_TIME));
    let mut counted = |last: Value, total: Value, time: &str| {
        reader.output(&counted_at(&last, Some(&total), &format!("2026-08-01T05:00:{time}Z")))
    };
    assert_eq!(counted(counters(100, 10), counters(100, 10), "00.001"), None);
    assert_eq!(counted(counters(200, 20), counters(300, 30), "00.002"), None);
    assert_eq!(counted(counters(200, 20), counters(500, 50), "06.000"), Some(20.0));
    assert!(counted(counters(400, 40), counters(900, 90), "06.100").is_some());
    assert_eq!(reader.state.malformed_records, 0.0);
}

#[test]
fn recognizes_subagent_spawns_without_forked_from_id() {
    let mut reader = Reader::default();
    let source = json!({ "subagent": { "thread_spawn": { "parent_thread_id": "parent" } } });
    reader.line(
        &json!({ "type": "session_meta", "timestamp": FORK_TIME, "payload": { "id": "child", "source": source } }),
    );
    reader.line(&turn_context("gpt-test-1", FORK_TIME));
    assert_eq!(reader.line(&counted_at(&counters(100, 10), None, "2026-08-01T05:00:00.001Z")), None);
}

#[test]
fn a_request_above_272000_or_200000_input_tokens_gets_its_size_tag_at_or_after_the_tier_start_and_none_before_it() {
    let parse = |input: i64, tiers_from_ms: Option<f64>| {
        let mut reader = Reader { tiers_from_ms, ..Reader::with_model() };
        reader.line(&counted(&cached(input, 10, 1000), &cached(input, 10, 1000))).unwrap()
    };
    let from = ms(TIME);
    // The size counts the cached input too.
    let record = parse(272_001, Some(from));
    assert_eq!((record.model.as_str(), record.tokens), ("gpt-test-1[272k+]", tokens(271_001, 1000, 0, 10)));
    assert_eq!(parse(272_000, Some(from)).model, "gpt-test-1[200k+]");
    assert_eq!(parse(200_001, Some(0.0)).model, "gpt-test-1[200k+]");
    assert_eq!(parse(200_000, Some(0.0)).model, "gpt-test-1");
    assert_eq!(parse(300_000, Some(from + 1.0)).model, "gpt-test-1");
    assert_eq!(parse(300_000, None).model, "gpt-test-1");
}
