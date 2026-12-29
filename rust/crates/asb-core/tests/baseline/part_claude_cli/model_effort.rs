//! `test/model-effort.test.mjs`: the CLI row. That the row of the board has no effort key is in 2A.

use std::collections::HashSet;

use asb_core::claude::cli::CliLoad;
use asb_core::reader::FileScan;
use serde_json::json;

use crate::part_claude::fixture::*;

#[test]
fn a_claude_code_cli_row_takes_the_newest_assistant_model_and_no_effort() {
    let fixture = Fixture::new();
    let reply = |offset: i64, model: &str, stop: &str| {
        event("assistant", offset, json!({ "message": { "model": model, "stop_reason": stop, "content": [] } }))
    };
    let records = json!([
        with(prompt(-60_000), json!({ "cwd": "/work/cli", "entrypoint": "cli" })),
        reply(-50_000, "claude-sonnet-4-6", "tool_use"),
        reply(-40_000, "claude-opus-4-7", "end_turn"),
    ]);
    fixture.write("projects/project/cli-one.jsonl", jsonl(&records));
    fixture.set_time("projects/project/cli-one.jsonl", NOW);
    let (desktop, scan) = (HashSet::new(), FileScan::untrusted());
    let load = CliLoad::new(&fixture.source, &desktop, &scan, NOW);
    let threads = fixture.reader.load_cli_threads(&load).threads;
    assert_eq!([&threads[0].model, &threads[0].reasoning_effort], ["claude-opus-4-7", ""]);
}
