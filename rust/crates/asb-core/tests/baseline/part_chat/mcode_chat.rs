//! `test/mcode-chat.test.mjs`: the reader. The second test, the chat routes of an mcode row, is in a later part.

use std::fs;

use asb_core::chat::mcode::read_mcode_chat;
use serde_json::{Value, json};

use super::{PLAIN, TOOLS, assert_hidden, iso, jsonl, limit, ms, roles, valid};
use crate::support::at;

#[test]
fn mcode_chat_reads_the_nested_pi_format_messages_and_ignores_compaction_and_a_broken_tail() {
    let folder = tempfile::tempdir().unwrap();
    let file = at(&folder, "messages.jsonl");
    let entry = |second, mut message: Value| {
        message["timestamp"] = iso(second).into();
        json!({ "message_id": "m", "turn_id": "turn-1", "message": message })
    };
    let records = [
        entry(1, json!({ "role": "user", "content": "Check the build." })),
        entry(
            2,
            json!({ "role": "assistant", "stopReason": "toolUse", "content": [
            { "type": "thinking", "thinking": "NO_THINK" }, { "type": "text", "text": "Running it." },
            { "type": "toolCall", "id": "t1", "name": "bash", "arguments": { "command": "NO_ARGS" } }] }),
        ),
        entry(
            3,
            json!({ "role": "toolResult", "toolCallId": "t1", "toolName": "bash",
            "content": [{ "type": "text", "text": "NO_OUTPUT" }], "isError": true }),
        ),
        entry(4, json!({ "role": "compactionSummary", "summary": "NO_SUMMARY" })),
        entry(
            5,
            json!({ "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "It passes." }] }),
        ),
    ];
    fs::write(&file, jsonl(records) + "{\"message_id\":\"broken\",\"mes").unwrap();
    let plain = valid(read_mcode_chat(&file, &PLAIN).unwrap());
    assert_eq!(roles(&plain), ["user: Check the build.", "assistant: Running it.", "assistant: It passes."]);
    let times: Vec<_> = plain.turns.iter().map(|turn| turn["atMs"].as_i64().unwrap()).collect();
    assert_eq!(times, [ms(1), ms(2), ms(5)]);
    let with_tools = valid(read_mcode_chat(&file, &TOOLS).unwrap());
    let tools: Vec<_> = with_tools.turns.iter().filter(|turn| turn["role"] == "tool").cloned().collect();
    let tool =
        |state, second| json!({ "role": "tool", "name": "bash", "label": "bash", "state": state, "atMs": ms(second) });
    assert_eq!(tools, [tool("done", 2), tool("failed", 3)]);
    assert_hidden(&with_tools, &["NO_THINK", "NO_ARGS", "NO_OUTPUT", "NO_SUMMARY"]);
    assert_eq!(read_mcode_chat(&file, &limit(1)).unwrap().turns.len(), 1);
    assert!(read_mcode_chat("relative.jsonl", &PLAIN).is_err());
    assert!(read_mcode_chat(&at(&folder, "missing.jsonl"), &PLAIN).is_err());
}
