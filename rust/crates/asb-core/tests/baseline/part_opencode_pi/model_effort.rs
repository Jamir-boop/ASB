//! `test/model-effort.test.mjs`: the two OpenCode tests, up to the thread. The row and its cut (`rowModelValue`) are part 2A and
//! `asb_core::row`.

use asb_core::js;
use asb_core::opencode::rows::{OpenCodeReader, open_code_model};
use asb_core::row::row_model_value;
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;

use crate::support::at;

const NOW: i64 = 1_797_508_800_000;

#[test]
fn an_open_code_row_takes_the_session_model_column_and_no_model_when_the_column_is_absent() {
    let model_of = |model_column: &str, model_value: &str| {
        let folder = TempDir::new().unwrap();
        let sql = format!(
            "create table session_v2 (id text, project_id text, parent_id text, slug text, directory text, title text, time_created integer,
               time_updated integer, time_archived integer, time_suspended integer, time_idle integer, time_viewed integer,
               idle_outcome text{model_column});
             create table session_message (session_id text, type text, time_created integer, data text);
             insert into session_v2 values ('ses_model', null, null, null, '/work/app', 'Made-up OpenCode task', {}, {}, null, null, null,
               null, null{model_value});",
            NOW - 120_000,
            NOW - 60_000
        );
        Connection::open(at(&folder, "opencode.db")).unwrap().execute_batch(&sql).unwrap();
        let loaded = OpenCodeReader::new("").load_sessions(folder.path().to_str().unwrap(), "", NOW, 0).unwrap();
        assert_eq!(loaded.threads.len(), 1);
        assert_eq!((&*loaded.threads[0].id, &*loaded.threads[0].reasoning_effort), ("ses_model", ""));
        loaded.threads[0].model.clone()
    };
    assert_eq!(model_of(", model text", ", 'anthropic/claude-sonnet-5-5'"), "anthropic/claude-sonnet-5-5");
    // An older OpenCode without the column: the row has no model, and the scan still reads the session.
    assert_eq!(model_of("", ""), "");
}

#[test]
fn an_open_code_model_column_in_json_gives_its_id_a_plain_string_stays_and_anything_else_gives_no_model() {
    for (value, model) in [
        (r#"{"id":"kimi-k3","providerID":"opencode-go","variant":"made-up"}"#, "kimi-k3"),
        ("anthropic/claude-sonnet-5-5", "anthropic/claude-sonnet-5-5"),
        (r#"{"providerID":"made-up"}"#, ""),
        (r#"{"id":42}"#, ""),
        ("{not json", ""),
        ("", ""),
    ] {
        assert_eq!(open_code_model(value), model, "{value}");
    }
    // The row cut still applies to a long id.
    assert_eq!(row_model_value(&open_code_model(&js::stringify(&json!({ "id": "m".repeat(65) })))), "");
}
