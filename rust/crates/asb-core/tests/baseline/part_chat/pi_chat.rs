//! `test/pi-chat.test.mjs`: the reader. The second test, the chat route of a Pi row, is in a later part.

use std::fs;
use std::path::Path;

use asb_core::chat::pi::read_pi_chat;
use serde_json::json;

use super::{PLAIN, TOOLS, assert_hidden, field, iso, jsonl, limit, ms, roles, valid};
use crate::support::at;

fn fixture(folder: &Path) -> String {
    let message = |second, message: serde_json::Value| json!({ "type": "message", "id": "m", "parentId": null, "timestamp": iso(second), "message": message });
    let file = at(folder, "2026_0f1e2d3c-4b5a-4697-8877-665544332211.jsonl");
    let records = [
        json!({ "type": "session", "version": 3, "id": "s", "timestamp": iso(0), "cwd": "/work" }),
        message(1, json!({ "role": "user", "content": "Check the build." })),
        message(
            2,
            json!({ "role": "assistant", "stopReason": "toolUse", "content": [
            { "type": "thinking", "thinking": "NO_THINK" }, { "type": "text", "text": "Running it." },
            { "type": "toolCall", "id": "t1", "name": "bash", "arguments": { "command": "NO_ARGS" } }] }),
        ),
        message(
            3,
            json!({ "role": "toolResult", "toolCallId": "t1", "toolName": "bash", "content": [{ "type": "text", "text": "NO_OUTPUT" }], "isError": true }),
        ),
        json!({ "type": "compaction", "summary": "NO_SUMMARY" }),
        message(
            4,
            json!({ "role": "user", "content": [{ "type": "text", "text": "Try again." }, { "type": "image", "data": "NO_IMAGE" }] }),
        ),
        message(
            5,
            json!({ "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "It passes." }] }),
        ),
    ];
    fs::write(&file, jsonl(records) + "{\"type\":\"message\",\"mes").unwrap();
    file
}

#[test]
fn the_pi_chat_has_user_and_assistant_text_and_with_tools_a_line_per_tool_call_and_tool_error_no_thinking_or_arguments()
{
    let folder = tempfile::tempdir().unwrap();
    let file = fixture(folder.path());
    let plain = valid(read_pi_chat(&file, &PLAIN).unwrap());
    assert_eq!(
        roles(&plain),
        ["user: Check the build.", "assistant: Running it.", "user: Try again.", "assistant: It passes."]
    );
    let times: Vec<_> = plain.turns.iter().map(|turn| turn["atMs"].as_i64().unwrap()).collect();
    assert_eq!(times, [ms(1), ms(2), ms(4), ms(5)]);
    let with_tools = valid(read_pi_chat(&file, &TOOLS).unwrap());
    let tools: Vec<_> = with_tools.turns.iter().filter(|turn| turn["role"] == "tool").cloned().collect();
    let tool =
        |state, second| json!({ "role": "tool", "name": "bash", "label": "bash", "state": state, "atMs": ms(second) });
    assert_eq!(tools, [tool("done", 2), tool("failed", 3)]);
    assert_hidden(&with_tools, &["NO_THINK", "NO_ARGS", "NO_OUTPUT", "NO_SUMMARY", "NO_IMAGE"]);
    assert_eq!(field(&read_pi_chat(&file, &limit(1)).unwrap(), "text"), ["It passes."]);
    for refused in ["relative.jsonl", &at(&folder, "missing.jsonl"), folder.path().to_str().unwrap()] {
        assert!(read_pi_chat(refused, &PLAIN).is_err(), "{refused}");
    }
}
