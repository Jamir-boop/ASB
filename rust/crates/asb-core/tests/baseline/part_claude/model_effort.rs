use serde_json::{Value, json};

use super::fixture::*;

#[test]
fn a_claude_desktop_code_row_reads_its_record_model_and_effort_each_scan() {
    let fixture = Fixture::new();
    let values = |offset: i64, fields: Value| {
        fixture.session("one", with(json!({ "title": "Made-up session" }), fields));
        fixture.set_time("Claude/claude-code-sessions/local_one.json", ms(offset));
        let thread = fixture.load_at(ms(offset));
        (thread.model.clone(), thread.reasoning_effort.clone(), thread.multi_agent_mode_is_on)
    };
    let wanted = |model: &str, effort: &str, is_on: bool| (model.to_owned(), effort.to_owned(), is_on);
    let settings = json!({ "ultracode": true });
    let first = values(0, json!({ "model": "claude-opus-5-5", "effort": "max", "sessionSettings": settings }));
    assert_eq!(first, wanted("claude-opus-5-5", "max", true));
    // The record is read again at the next scan: changed values show.
    let second = values(5_000, json!({ "model": "claude-sonnet-5-5", "effort": "high" }));
    assert_eq!(second, wanted("claude-sonnet-5-5", "high", false));
    // No value in the record: no field on the row.
    assert_eq!(values(10_000, json!({})), wanted("", "", false));
}

/// The row removes the control characters, not the thread.
#[test]
fn a_proxy_alias_model_passes_through_unchanged() {
    let fixture = Fixture::new();
    for (model, effort) in [("claude-fable-5-dd-rekrow", "max"), ("claude\u{1}opus\u{9f}-5", "HIGH")] {
        fixture.session("alias", json!({ "model": model, "effort": effort }));
        let thread = fixture.load();
        assert_eq!((thread.model.as_str(), thread.reasoning_effort.as_str()), (model, effort));
    }
}
