//! `test/usage-claude.test.mjs`. Cases from T3 Code's claudeUsage.test.ts (MIT, Copyright (c) 2026 T3 Tools Inc.), and the one count per
//! message and request.

use std::fs;

use asb_core::js;
use asb_core::usage::buckets::{HourRecord, aggregate_hourly};
use asb_core::usage::format_claude::parse_claude_line;
use asb_core::usage::scan::FileApp;
use asb_core::usage::{Tokens, UsageRecord};
use serde_json::{Value, json};

use super::{counts, entry_parts, ms, scan, tokens};
use crate::support::at;

const TIME: &str = "2026-08-07T04:05:13.944Z";

fn claude_line(message_id: &str, request_id: Option<&str>, content_type: &str, output_tokens: i64) -> String {
    let mut line = json!({
        "type": "assistant", "timestamp": TIME, "sessionId": "session-a",
        "message": { "id": message_id, "role": "assistant", "model": "claude-test-5", "content": [{ "type": content_type, "text": "SECRETTEXT" }],
            "usage": { "input_tokens": 2, "cache_creation_input_tokens": 66818, "cache_read_input_tokens": 1000, "output_tokens": output_tokens } },
    });
    if let Some(request_id) = request_id {
        line["requestId"] = request_id.into();
    }
    line.to_string()
}

fn one(line: &str, tiers_from_ms: Option<f64>) -> UsageRecord {
    let records = parse_claude_line(line, tiers_from_ms);
    assert_eq!(records.len(), 1, "{line}");
    records[0].clone()
}

#[test]
fn extracts_the_token_parts_with_the_cache_parts_and_a_dedupe_key() {
    let wanted = UsageRecord {
        app: "claude",
        timestamp_ms: ms(TIME),
        model: "claude-test-5".into(),
        tokens: tokens(2, 1000, 66818, 286),
        dedupe_key: Some("msg_1:".into()),
        session: None,
    };
    assert_eq!(one(&claude_line("msg_1", None, "text", 286), None), wanted);
    assert_eq!(one(&claude_line("msg_1", Some("req_1"), "text", 286), None).dedupe_key.unwrap(), "msg_1:req_1");
}

#[test]
fn gives_every_content_block_of_one_message_the_same_dedupe_key() {
    let text = one(&claude_line("msg_2", None, "text", 286), None);
    assert_eq!(one(&claude_line("msg_2", None, "tool_use", 286), None), text);
}

#[test]
fn skips_local_placeholders_but_keeps_real_zero_token_responses() {
    let mut zero = json!({
        "type": "assistant", "timestamp": TIME,
        "message": { "model": "claude-test-5", "usage": { "input_tokens": 0, "output_tokens": 0 } },
    });
    assert_eq!(one(&zero.to_string(), None).tokens, Tokens::default());
    zero["type"] = "user".into();
    assert_eq!(parse_claude_line(&zero.to_string(), None), []);
    zero["type"] = "assistant".into();
    zero["message"]["model"] = "<synthetic>".into();
    assert_eq!(parse_claude_line(&zero.to_string(), None), []);
}

#[test]
fn duplicate_lines_of_one_message_and_request_count_once_with_the_final_output_count_in_a_file_and_across_files() {
    let dir = tempfile::tempdir().unwrap();
    // The lines of one streamed reply: the early lines have a partial output count.
    let lines = [
        claude_line("msg_a", Some("req_a"), "thinking", 5),
        claude_line("msg_a", Some("req_a"), "text", 40),
        claude_line("msg_a", Some("req_a"), "tool_use", 120),
        json!({ "type": "user", "message": { "content": "SECRETTEXT" } }).to_string(),
        claude_line("msg_b", Some("req_b"), "text", 14),
    ];
    let first = at(&dir, "first.jsonl");
    fs::write(&first, format!("{}\n", lines.join("\n"))).unwrap();
    let (entry, _) = scan(&first, None, FileApp::Claude, None);
    assert_eq!(counts(&entry), [tokens(2, 1000, 66818, 120), tokens(2, 1000, 66818, 14)]);
    // A resumed transcript copies msg_a: the whole scan counts it once.
    let copy = at(&dir, "copy.jsonl");
    fs::write(&copy, format!("{}\n", lines[1])).unwrap();
    let (copied, _) = scan(&copy, None, FileApp::Claude, None);
    let parts = [entry_parts(&entry), entry_parts(&copied)].concat();
    let wanted = HourRecord {
        app: "claude".into(),
        model: "claude-test-5".into(),
        hour_ms: ms("2026-08-07T04:00:00Z"),
        tokens: tokens(4, 2000, 133_636, 134),
    };
    assert_eq!(aggregate_hourly(&parts, 0.0, ms("2026-09-01T00:00:00Z")), [wanted]);
}

fn tier_line(usage: &Value, has_ids: bool) -> String {
    let mut line = json!({
        "type": "assistant", "timestamp": TIME, "message": { "model": "claude-test-5", "usage": usage },
    });
    if has_ids {
        line["requestId"] = "req_t".into();
        line["message"]["id"] = "msg_t".into();
    }
    line.to_string()
}

fn with(usage: &Value, name: &str, value: impl Into<Value>) -> Value {
    let mut usage = usage.clone();
    usage[name] = value.into();
    usage
}

#[test]
fn a_prompt_above_200000_or_272000_tokens_gets_its_size_tag_at_or_after_the_tier_start_and_none_before_it() {
    let from = ms(TIME);
    let usage = json!({ "input_tokens": 1000, "cache_read_input_tokens": 240_000, "cache_creation_input_tokens": 9000, "output_tokens": 7 });
    let model = |usage: &Value, from: Option<f64>| one(&tier_line(usage, true), from).model;
    assert_eq!(model(&usage, Some(from)), "claude-test-5[200k+]");
    assert_eq!(model(&with(&usage, "cache_read_input_tokens", 262_001), Some(from)), "claude-test-5[272k+]");
    assert_eq!(model(&with(&usage, "cache_read_input_tokens", 190_000), Some(from)), "claude-test-5");
    assert_eq!(model(&usage, Some(from + 1.0)), "claude-test-5");
    assert_eq!(model(&usage, None), "claude-test-5");
}

#[test]
fn one_hour_cache_writes_are_a_part_of_their_own_with_the_1h_tag_and_their_own_key() {
    let from = Some(ms(TIME));
    let usage = json!({
        "input_tokens": 10, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 1000, "output_tokens": 5,
        "cache_creation": { "ephemeral_5m_input_tokens": 400, "ephemeral_1h_input_tokens": 600 },
    });
    let record = |model: &str, tokens: Tokens, key: Option<&str>| UsageRecord {
        app: "claude",
        timestamp_ms: ms(TIME),
        model: model.into(),
        tokens,
        dedupe_key: key.map(str::to_owned),
        session: None,
    };
    assert_eq!(
        parse_claude_line(&tier_line(&usage, true), from),
        [
            record("claude-test-5", tokens(10, 0, 400, 5), Some("msg_t:req_t")),
            record("claude-test-5[1h]", tokens(0, 0, 600, 0), Some("msg_t:req_t:1h")),
        ]
    );
    // With a size tag, the 1-hour part has both tags.
    let long = parse_claude_line(&tier_line(&with(&usage, "cache_read_input_tokens", 280_000), true), from);
    let models: Vec<_> = long.iter().map(|record| record.model.as_str()).collect();
    assert_eq!(models, ["claude-test-5[272k+]", "claude-test-5[272k+,1h]"]);
    // A base part with no tokens is left out, and a record with no key keeps a null key.
    let only_hour =
        json!({ "cache_creation_input_tokens": 600, "cache_creation": { "ephemeral_1h_input_tokens": 600 } });
    assert_eq!(
        parse_claude_line(&tier_line(&only_hour, false), from),
        [record("claude-test-5[1h]", tokens(0, 0, 600, 0), None)]
    );
    // More 1-hour tokens than cache writes, or none: no split.
    let hours = |count: i64| with(&usage, "cache_creation", json!({ "ephemeral_1h_input_tokens": count }));
    assert_eq!(one(&tier_line(&hours(1001), true), from).tokens.cache_write, 1000.0);
    assert_eq!(one(&tier_line(&hours(0), true), from).model, "claude-test-5");
    // Before the tier start, or with no start: one untagged record.
    assert_eq!(one(&tier_line(&usage, true), Some(ms(TIME) + 1.0)).tokens, tokens(10, 0, 1000, 5));
    assert_eq!(one(&tier_line(&usage, true), None).tokens, tokens(10, 0, 1000, 5));
}

#[test]
fn the_scan_tags_claude_records_at_or_after_its_tier_start_and_keeps_the_1_hour_part_across_repeated_lines() {
    let dir = tempfile::tempdir().unwrap();
    let usage = json!({
        "input_tokens": 10, "cache_creation_input_tokens": 1000, "output_tokens": 5, "cache_creation": { "ephemeral_1h_input_tokens": 600 },
    });
    let file = at(&dir, "tiers.jsonl");
    let lines = [tier_line(&usage, true), tier_line(&with(&usage, "output_tokens", 90), true)];
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
    let rows = |tiers: Option<f64>| {
        let (entry, _) = scan(&file, None, FileApp::Claude, tiers);
        entry.records.iter().map(|record| (record.model.to_string(), record.tokens)).collect::<Vec<_>>()
    };
    let row = |model: &str, tokens: Tokens| (model.to_owned(), tokens);
    let tagged = [row("claude-test-5", tokens(10, 0, 400, 90)), row("claude-test-5[1h]", tokens(0, 0, 600, 0))];
    assert_eq!(rows(Some(ms(TIME))), tagged);
    assert_eq!(rows(None), [row("claude-test-5", tokens(10, 0, 1000, 90))]);
}

#[test]
fn a_time_that_is_no_text_or_no_time_gives_no_record() {
    let line = claude_line("msg_1", None, "text", 1);
    for time in ["\"bad\"", "5", "null", "\"\""] {
        assert_eq!(parse_claude_line(&line.replace(&js::stringify(&TIME.into()), time), None), []);
    }
}
