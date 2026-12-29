//! The chat of one Pi session file (`src/pi-chat.mjs`), with the parser of all Pi messages, which mcode has too.

use serde_json::Value;

use super::ChatError;
use super::page::{
    ChatItem, ChatOptions, ChatPage, RawTurn, ToolItem, Turn, clean_tool_name, own_jsonl_file, read_file_page,
    text_lines, time_of,
};
use crate::js;

/// `readPiChat`
pub fn read_pi_chat(file: &str, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    read_message_file(file, options, |entry| if entry["type"] == "message" { &entry["message"] } else { &Value::Null })
}

/// The chat of a file with one Pi message in each line. `message_of` gives the message of a line.
pub(super) fn read_message_file(
    file: &str,
    options: &ChatOptions,
    message_of: impl Fn(&Value) -> &Value,
) -> Result<ChatPage, ChatError> {
    let stat = own_jsonl_file(file)?;
    read_file_page(file, &stat, options, |bytes, offset| Ok((parse(bytes, offset, options.tools, &message_of)?, false)))
}

fn parse(
    bytes: &[u8],
    offset: u64,
    tools: bool,
    message_of: impl Fn(&Value) -> &Value,
) -> Result<Vec<ChatItem>, ChatError> {
    let mut items = Vec::new();
    for (start, line) in text_lines(bytes, offset) {
        let Ok(entry) = js::parse(&line) else { continue };
        let message = message_of(&entry);
        if !js::truthy(message) {
            continue;
        }
        let at_ms = match time_of(entry.get("timestamp"))? {
            0.0 => time_of(message.get("timestamp"))?,
            at_ms => at_ms,
        };
        let tool = |name: &Value, state| {
            let name = clean_tool_name(name.as_str().unwrap_or_default());
            (!name.is_empty()).then(|| ChatItem::Tool(ToolItem { label: name.clone(), name, state, at_ms }))
        };
        let role = message["role"].as_str();
        if tools && role == Some("toolResult") && message["isError"] == true {
            items.extend(tool(&message["toolName"], "failed"));
        }
        let turn = match role {
            Some("user") => RawTurn::user,
            Some("assistant") => RawTurn::assistant,
            _ => continue,
        };
        let blocks = message["content"].as_array().map_or(&[][..], Vec::as_slice);
        let texts = blocks.iter().filter(|block| block["type"] == "text").filter_map(|block| block["text"].as_str());
        let body = match message["content"].as_str() {
            Some(text) => text.to_owned(),
            None => texts.collect::<Vec<_>>().join("\n"),
        };
        let body = js::trim(&body);
        if !body.is_empty() {
            // No attachment lines here: the baseline shows them as they are.
            items.push(ChatItem::Turn(Turn { cut_first: true, ..turn(body, at_ms).unattached(start.to_string()) }));
        }
        if tools && role == Some("assistant") {
            let calls = blocks.iter().filter(|block| block["type"] == "toolCall");
            items.extend(calls.filter_map(|block| tool(&block["name"], "done")));
        }
    }
    Ok(items)
}
