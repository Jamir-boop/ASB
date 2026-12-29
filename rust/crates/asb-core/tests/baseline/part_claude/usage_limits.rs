//! `test/usage-limits.test.mjs`: the Claude reader. The Codex limits are in 1C, and the limit of a row is in 2A.

use asb_core::claude::desktop::DEFAULT_MAX_JSONL_BYTES;
use serde_json::{Value, json};

use super::fixture::*;

const RESETS_AT: f64 = NOW / 1000.0 + 3600.0;

/// The shape follows the real usage-limit error record.
fn limit_error(offset: i64, quota_limits: Option<Value>) -> Value {
    let text = json!([{ "type": "text", "text": "You've hit your weekly limit · resets 4pm" }]);
    let error = json!({
        "isApiErrorMessage": true, "error": "rate_limit", "apiErrorStatus": 429,
        "message": { "model": "<synthetic>", "stop_reason": "stop_sequence", "content": text },
    });
    let quota_limits = quota_limits.map_or(json!({}), |limits| json!({ "quotaLimits": limits }));
    event("assistant", offset, with(error, quota_limits))
}

fn weekly_limit() -> Option<Value> {
    Some(json!({
        "status": "rejected", "rateLimitType": "seven_day", "resetsAt": RESETS_AT, "isUsingOverage": false,
        "overageStatus": "rejected", "overageDisabledReason": "org_level_disabled",
        "unifiedRateLimitFallbackAvailable": false,
    }))
}

#[test]
fn claude_transcripts_give_the_reset_only_from_a_usage_limit_error_record_with_quota_limits() {
    let limit = |records: Value| parse(&records, false).lifecycle.limit_resets_at_ms;
    let (start, error) = (prompt(-5000), limit_error(-4000, weekly_limit()));
    let reset = RESETS_AT * 1000.0;
    assert_eq!(limit(json!([start, error])), reset);
    assert_eq!(limit(json!([start, limit_error(-4000, None)])), 0.0);
    let as_text = json!({ "status": "rejected", "resetsAt": RESETS_AT.to_string() });
    assert_eq!(limit(json!([start, limit_error(-4000, Some(as_text))])), 0.0);
    assert_eq!(limit(json!([start, error, end(-3000)])), 0.0);
    assert_eq!(limit(json!([start, error, prompt(-3000)])), 0.0);
    assert_eq!(limit(json!([start, end(-4500), error])), reset);
}

#[test]
fn claude_desktop_threads_carry_the_limit_also_from_the_full_lifecycle_scan_of_a_large_transcript() {
    let filler = |offset| -> Value { (0..40).map(|_| padding(offset, 512)).collect() };
    let records = json!([prompt(-10_000), filler(-9000), limit_error(-4000, weekly_limit()), filler(-3000)]);
    for max_bytes in [DEFAULT_MAX_JSONL_BYTES, 256] {
        let fixture = Fixture::with_transcript(&records, max_bytes);
        let thread = fixture.load();
        assert_eq!(thread.limit_resets_at_ms, RESETS_AT * 1000.0, "{max_bytes}");
        assert_eq!(thread.lifecycle_running, IDLE, "{max_bytes}");
        fixture.append_records(ROOT, &prompt(-2000));
        assert_eq!(fixture.load().limit_resets_at_ms, 0.0, "{max_bytes}");
    }
}
