//! The chat of one Antigravity CLI (agy) transcript (`src/agy-chat.mjs`): the newest user requests, assistant replies, peer and phone messages, and,
//! with `tools`, one short line for each tool call.

use serde_json::Value;

use super::page::{
    ChatItem, ChatOptions, ChatPage, ChatReply, RawTurn, Scope, ToolItem, clean_tool_name, own_file, peer_turn,
    read_file_page, text_lines, time_of,
};
use super::{ChatError, NO_CHAT};
use crate::agy::records::agy_chat_transcript_path;
use crate::data_cache::StatSignature;
use crate::js;
use crate::platform::Platform;

/// The transcript of an agy row.
#[derive(Clone, Copy, Debug)]
pub struct AgyTranscript<'a> {
    pub path: &'a str,
    /// Without an ID, the one in the path counts.
    pub conversation_id: Option<&'a str>,
    pub home: &'a str,
    pub platform: Platform,
}

impl AgyTranscript<'_> {
    /// Checks the path rule, `lstat` (regular file, not symlink or directory), and POSIX owner before any read.
    fn file(&self) -> Result<(String, StatSignature), ChatError> {
        let file = agy_chat_transcript_path(self.path, self.conversation_id, self.home);
        if file.is_empty() {
            return Err(ChatError::new(NO_CHAT));
        }
        let stat = own_file(&file, self.platform)?;
        Ok((file, stat))
    }
}

/// `readAgyChat`
pub fn read_agy_chat(transcript: &AgyTranscript, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    let (file, stat) = transcript.file()?;
    transcript_page(&file, &stat, options)
}

/// `readAgyChatReply`: without a conversation ID, the one of the row ID `agy:<ID>` counts.
pub fn read_agy_chat_reply(
    transcript: &AgyTranscript,
    thread_id: &str,
    options: &ChatOptions,
    if_none_match: &str,
) -> Result<ChatReply, ChatError> {
    let conversation_id = transcript.conversation_id.or_else(|| thread_id.strip_prefix("agy:"));
    let (file, stat) = AgyTranscript { conversation_id, ..*transcript }.file()?;
    let etag = options.before.is_none().then(|| Scope::snapshot(&file, &stat).etag(options.count(), options.tools));
    match etag {
        Some(etag) if etag == if_none_match => Ok(ChatReply::NotModified { etag }),
        etag => Ok(ChatReply::Page { etag, page: transcript_page(&file, &stat, options)? }),
    }
}

fn transcript_page(file: &str, stat: &StatSignature, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    read_file_page(file, stat, options, |bytes, offset| Ok((parse(bytes, offset, options.tools)?, false)))
}

/// The trimmed text inside the first `<USER_REQUEST>...</USER_REQUEST>`, or an empty text when the tag is absent.
fn user_request_text(content: &str) -> &str {
    let request = content.split_once("<USER_REQUEST>").and_then(|(_, rest)| rest.split_once("</USER_REQUEST>"));
    js::trim(request.map_or("", |(text, _)| text))
}

fn tool_state(status: &Value) -> &'static str {
    match status.as_str() {
        Some("RUNNING") => "running",
        Some("ERROR") => "failed",
        Some("CANCELED") => "stopped",
        _ => "done",
    }
}

/// The turns of a part of a `transcript.jsonl`, oldest first (`parseAgyChat`).
fn parse(bytes: &[u8], offset: u64, tools: bool) -> Result<Vec<ChatItem>, ChatError> {
    let mut items = Vec::new();
    for (start, line) in text_lines(bytes, offset) {
        let Some(Value::Object(record)) = js::parse(&line).ok().filter(js::is_object) else { continue };
        let record = Value::Object(record);
        let at_ms = time_of(record.get("created_at"))?;
        let is_from = |source: &str| record.get("source").is_none_or(|value| value == source);
        if record["type"] == "USER_INPUT" && is_from("USER_EXPLICIT") {
            let prompt = user_request_text(record["content"].as_str().unwrap_or_default());
            if !prompt.is_empty() {
                let turn = peer_turn(prompt, at_ms).unwrap_or_else(|| RawTurn::user(prompt, at_ms));
                items.push(ChatItem::Turn(turn.shape(tools, start.to_string()).0));
            }
        } else if record["type"] == "PLANNER_RESPONSE" && is_from("MODEL") {
            // Never read `thinking` or `tool_calls[].args`.
            let reply = js::trim(record["content"].as_str().unwrap_or_default());
            if !reply.is_empty() {
                items.push(ChatItem::Turn(RawTurn::assistant(reply, at_ms).shape(tools, start.to_string()).0));
            }
            for call in record["tool_calls"].as_array().into_iter().flatten().filter(|_| tools) {
                let name = clean_tool_name(call["name"].as_str().unwrap_or_default());
                if !name.is_empty() {
                    let state = tool_state(&record["status"]);
                    items.push(ChatItem::Tool(ToolItem { label: name.clone(), name, state, at_ms }));
                }
            }
        }
    }
    Ok(items)
}
