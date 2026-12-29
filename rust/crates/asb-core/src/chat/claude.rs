//! The chat of one Claude transcript (`src/claude-chat.mjs`): the newest typed prompts, assistant text, peer messages, and, with `tools`, one short
//! line for each tool call.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use url::Url;

use super::ChatError;
use super::page::{
    ChatItem, ChatOptions, ChatPage, MAX_NAME, MAX_TOOL_LABEL, MAX_TOOL_NAME, RawTurn, ToolItem, first_points,
    read_file_page, text_lines, time_of, without_reminders,
};
use crate::agy::screen::pattern;
use crate::claude::desktop::ClaudeReader;
use crate::data_cache::path_signature;
use crate::js::{self, NoPrimitive};
use crate::node_url::NodeUrl;
use crate::reader::FileScan;

/// `readClaudeChat`
pub fn read_claude_chat(file: &str, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    let stat = path_signature(file)?;
    read_file_page(file, &stat, options, |bytes, offset| Ok((parse(bytes, offset, options.tools)?, false)))
}

/// The current transcript of the first session ID that has one (`claudeChatFile`).
pub fn claude_chat_file(reader: &ClaudeReader, projects_dir: &str, session_ids: &[impl AsRef<str>]) -> Option<String> {
    let scan = FileScan::untrusted();
    let index = reader.project_index(projects_dir, &scan, "");
    let mut files = session_ids.iter().filter_map(|id| reader.current_root(&index, id.as_ref(), &scan, ""));
    files.next().map(|file| file.file_path.clone())
}

/// `partsOf`: the text parts of a message content.
fn texts_of(content: Option<&Value>) -> Vec<&str> {
    match content {
        Some(Value::String(text)) => vec![text],
        Some(Value::Array(parts)) => parts.iter().filter_map(text_of_part).collect(),
        _ => Vec::new(),
    }
}

fn text_of_part(part: &Value) -> Option<&str> {
    part["text"].as_str().filter(|_| part["type"] == "text")
}

/// `String(value ?? '')`
fn text_or_empty(value: &Value) -> Result<std::borrow::Cow<'_, str>, NoPrimitive> {
    if value.is_null() { Ok("".into()) } else { js::try_string_of(value) }
}

fn record_at_ms(record: &Value) -> Result<f64, NoPrimitive> {
    time_of(record.get("timestamp"))
}

fn peer_of_origin(origin: &Value, record: &Value) -> Result<Option<RawTurn>, NoPrimitive> {
    let name = first_points(js::trim(&text_or_empty(&origin["name"])?), MAX_NAME);
    if name.is_empty() {
        return Ok(None);
    }
    Ok(Some(RawTurn::peer(name, text_or_empty(&origin["body"])?, record_at_ms(record)?)))
}

/// An older-shape peer envelope: the sender from `from-name` (else `from`) and only the body, never the envelope itself.
fn envelope_parts(prompt: &str) -> Option<(String, &str)> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| pattern(r"^<cross-session-message\b([^>]*)>"));
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| pattern(r#"([A-Za-z0-9_-]+)="([^"]*)""#));
    let tag = TAG.captures(prompt)?;
    let attributes: HashMap<&str, &str> = ATTRIBUTE
        .captures_iter(tag.get(1)?.as_str())
        .map(|found| found.extract())
        .map(|(_, [key, value])| (key, value))
        .collect();
    let sender = |key| attributes.get(key).copied().filter(|name| !name.is_empty());
    let name = first_points(js::trim(sender("from-name").or_else(|| sender("from"))?), MAX_NAME);
    let body = prompt[tag[0].len()..].rsplit_once("</cross-session-message>").map_or("", |(body, _)| js::trim(body));
    (!name.is_empty()).then_some((name, body))
}

/// The reader's own rule for a prompt that a person did not type.
fn is_no_prompt(prompt: &str) -> bool {
    const TAGS: [&str; 10] = [
        "task-notification",
        "bash-input",
        "bash-stdout",
        "bash-stderr",
        "scheduled-task",
        "side-sessions-event",
        "command-name",
        "command-message",
        "command-args",
        "local-command-",
    ];
    prompt.strip_prefix('<').is_some_and(|rest| TAGS.iter().any(|tag| rest.starts_with(tag)))
}

/// The user or peer turn of one record, or `None` when the record makes no turn.
fn prompt_of(record: &Value) -> Result<Option<RawTurn>, NoPrimitive> {
    if record["type"] == "attachment" {
        let attachment = &record["attachment"];
        let is_peer = attachment["type"] == "queued_command" && attachment["origin"]["kind"] == "peer";
        return if is_peer { peer_of_origin(&attachment["origin"], record) } else { Ok(None) };
    }
    if record["type"] != "user" {
        return Ok(None);
    }
    // A record with an origin: only a human origin is a user turn (the peer shape is the idle peer message; other kinds make no turn).
    let origin = Some(&record["origin"]).filter(|origin| js::truthy(origin));
    if let Some(origin) = origin.filter(|origin| origin["kind"] != "human") {
        return if origin["kind"] == "peer" { peer_of_origin(origin, record) } else { Ok(None) };
    }
    if record["isMeta"] == true || record["isCompactSummary"] == true {
        return Ok(None);
    }
    let content = &record["message"]["content"];
    if content.as_array().is_some_and(|parts| parts.iter().any(|part| part["type"] == "tool_result")) {
        return Ok(None);
    }
    let prompt = without_reminders(&texts_of(Some(content)).join("\n"));
    let prompt = js::trim(&prompt);
    if prompt.is_empty() || is_no_prompt(prompt) {
        return Ok(None);
    }
    if origin.is_none() && prompt.starts_with("<cross-session-message") {
        let Some((name, body)) = envelope_parts(prompt) else { return Ok(None) };
        // Only the sender identity of the app makes a phone turn.
        return Ok(Some(RawTurn { from_phone: false, ..RawTurn::peer(name, body, record_at_ms(record)?) }));
    }
    Ok(Some(RawTurn::user(prompt, record_at_ms(record)?)))
}

/// Contract T: the tool name, an MCP tool by its short name only, cut to 64 code points.
fn tool_name(name: &str) -> String {
    let short =
        name.rfind("__").filter(|index| name.starts_with("mcp__") && *index > 4).map(|index| &name[index + 2..]);
    first_points(short.unwrap_or(name), MAX_TOOL_NAME)
}

/// The last two parts of a path, with either separator, joined by `/`.
fn path_tail(file: &str) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).filter(|part| !part.is_empty()).collect();
    parts[parts.len().saturating_sub(2)..].join("/")
}

/// `new URL(text).host`; a URL that does not parse gives no label.
fn url_host(text: &str) -> String {
    let Some(found) = NodeUrl::parse(text, None) else { return String::new() };
    // The shared parser gives a `file:` URL with no host another one.
    let file = found.is_file.then(|| Url::parse(text).ok()).flatten();
    let url = file.as_ref().unwrap_or(&found.url);
    let port = url.port().map(|port| format!(":{port}")).unwrap_or_default();
    url.host_str().map(|host| found.text(host) + &port).unwrap_or_default()
}

/// Contract T: the label comes from the whitelisted input field of the tool only; every other tool and field gives an empty text. System reminders are
/// removed, only the first line stays, without control characters, cut to 120 code points.
fn tool_label(name: &str, input: &Value) -> String {
    let text = |key: &str| input[key].as_str().unwrap_or_default();
    let label = match name {
        "Bash" | "Agent" | "Task" => text("description").to_owned(),
        "Read" | "Edit" | "Write" => path_tail(text("file_path")),
        "NotebookEdit" => path_tail(text("notebook_path")),
        "Grep" | "Glob" => text("pattern").to_owned(),
        "WebFetch" => url_host(text("url")),
        "WebSearch" => text("query").to_owned(),
        "Skill" => text("skill").to_owned(),
        "SendMessage" => text("to").to_owned(),
        _ => return String::new(),
    };
    // Control characters go after the first line is taken.
    let label = without_reminders(&label);
    first_points(&label.split('\n').next().unwrap_or_default().replace(char::is_control, ""), MAX_TOOL_LABEL)
}

/// The text of a `SendMessage` to a phone: it is a reply of its own.
fn phone_message(part: &Value) -> Option<&str> {
    static PHONE_TARGET: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^(?:Phone(-[0-9a-z]+)?|user(-[0-9]+)?)( \[[0-9a-f]+\])?$"));
    let input = &part["input"];
    let is_send = part["type"] == "tool_use" && part["name"] == "SendMessage";
    input["message"].as_str().filter(|_| is_send && input["to"].as_str().is_some_and(|to| PHONE_TARGET.is_match(to)))
}

/// A turn or tool item at its place in the transcript: the index of the record, and a fraction for the part in it.
struct Entry {
    position: f64,
    item: EntryItem,
}

enum EntryItem {
    Turn(RawTurn),
    /// The state is not known before the end of the transcript.
    Tool {
        item: ToolItem,
        id: Option<String>,
        index: usize,
    },
}

/// Consecutive assistant records of one reply (same message.id), also across records that make no turn.
struct Reply {
    id: String,
    texts: Vec<String>,
    phone_messages: Vec<String>,
    at_ms: f64,
    first_index: usize,
    text_position: Option<f64>,
}

#[derive(Default)]
struct Parser {
    entries: Vec<Entry>,
    reply: Option<Reply>,
    /// The failed state of each tool call that has a result.
    results: HashMap<String, bool>,
    /// The last record that is a new prompt.
    last_prompt: Option<usize>,
}

/// The place of the part `part` in the record `index`. A part above 998 reaches the next record, as in the baseline.
fn part_position(index: usize, part: usize) -> f64 {
    index as f64 + (part + 1) as f64 / 1000.0
}

impl Parser {
    fn push(&mut self, position: f64, turn: RawTurn) {
        self.entries.push(Entry { position, item: EntryItem::Turn(turn) });
    }

    fn end_reply(&mut self) {
        let Some(reply) = self.reply.take() else { return };
        // The text turn of a reply sits at its first text part, so the tool items of the same reply keep their own order.
        let position = reply.text_position.unwrap_or(reply.first_index as f64);
        if !reply.texts.is_empty() {
            self.push(position, RawTurn::assistant(reply.texts.join("\n\n"), reply.at_ms));
        }
        for message in reply.phone_messages {
            self.push(position, RawTurn::assistant(message, reply.at_ms));
        }
    }

    fn assistant(&mut self, index: usize, record: &Value, tools: bool) -> Result<(), NoPrimitive> {
        let message = &record["message"];
        let content = &message["content"];
        let parts = content.as_array().map_or(&[][..], Vec::as_slice);
        let texts = texts_of(Some(content)).into_iter().map(str::to_owned);
        let phone_messages = parts.iter().filter_map(phone_message).map(str::to_owned);
        let id = message["id"].as_str().unwrap_or_default();
        let text_position =
            parts.iter().position(|part| text_of_part(part).is_some()).map(|part| part_position(index, part));
        match &mut self.reply {
            Some(reply) if !id.is_empty() && reply.id == id => {
                reply.texts.extend(texts);
                reply.phone_messages.extend(phone_messages);
                reply.text_position = reply.text_position.or(text_position);
            }
            _ => {
                let reply = Reply {
                    id: id.to_owned(),
                    texts: texts.collect(),
                    phone_messages: phone_messages.collect(),
                    at_ms: record_at_ms(record)?,
                    first_index: index,
                    text_position,
                };
                self.end_reply();
                self.reply = Some(reply);
            }
        }
        if !tools {
            return Ok(());
        }
        for (part_index, part) in parts.iter().enumerate() {
            let Some(name) = part["name"].as_str().filter(|_| part["type"] == "tool_use") else { continue };
            let item = ToolItem {
                name: tool_name(name),
                label: tool_label(name, &part["input"]),
                state: "",
                at_ms: record_at_ms(record)?,
            };
            let id = part["id"].as_str().map(str::to_owned);
            self.entries
                .push(Entry { position: part_position(index, part_index), item: EntryItem::Tool { item, id, index } });
        }
        Ok(())
    }

    fn record(&mut self, index: usize, record: &Value, tools: bool) -> Result<(), NoPrimitive> {
        if record["type"] == "assistant" {
            return self.assistant(index, record, tools);
        }
        if record["type"] == "user" {
            // Only the error flag of a result is read, never its content.
            for part in record["message"]["content"].as_array().into_iter().flatten() {
                if let Some(id) = part["tool_use_id"].as_str().filter(|_| part["type"] == "tool_result") {
                    self.results.entry(id.to_owned()).or_insert(part["is_error"] == true);
                }
            }
        } else if record["type"] != "attachment" {
            return Ok(());
        }
        let Some(turn) = prompt_of(record)? else { return Ok(()) };
        // A queued peer attachment comes in while the session works (a phone message to a busy session): it does not stop a call.
        if record["type"] == "user" {
            self.last_prompt = Some(index);
        }
        self.end_reply();
        self.push(index as f64, turn);
        Ok(())
    }

    /// The state of a tool call: a matching result is failed or done; without one, a later new prompt (a record that makes a user or peer turn, so not a
    /// tool result or a parallel-call record of the same reply) means the turn was interrupted (stopped), and none means it still runs.
    fn state(&self, index: usize, id: Option<&str>) -> &'static str {
        match id.and_then(|id| self.results.get(id)) {
            Some(true) => "failed",
            Some(false) => "done",
            None if self.last_prompt.is_some_and(|prompt| index < prompt) => "stopped",
            None => "running",
        }
    }
}

/// The turns of a part of a transcript, oldest first, before the limit and the size cut (`parseClaudeChat`). With `tools`, the tool items are in the same
/// list, in transcript order between the text turns.
fn parse(bytes: &[u8], offset: u64, tools: bool) -> Result<Vec<ChatItem>, ChatError> {
    let mut parser = Parser::default();
    let mut starts = Vec::new();
    for (start, line) in text_lines(bytes, offset) {
        // A sidechain record is a subagent turn, in every shape: no text turn and no tool item.
        let Ok(record) = js::parse(&line) else { continue };
        if js::is_object(&record) && record["isSidechain"] != true {
            parser.record(starts.len(), &record, tools)?;
            starts.push(start);
        }
    }
    parser.end_reply();
    let mut entries = std::mem::take(&mut parser.entries);
    entries.sort_by(|left, right| left.position.total_cmp(&right.position));
    let (mut last, mut count) = (None, 0);
    let items = entries.into_iter().map(|entry| match entry.item {
        EntryItem::Tool { item, id, index } => {
            ChatItem::Tool(ToolItem { state: parser.state(index, id.as_deref()), ..item })
        }
        EntryItem::Turn(turn) => {
            let index = entry.position as usize;
            count = if last == Some(index) { count + 1 } else { 0 };
            last = Some(index);
            let start = starts.get(index).map(u64::to_string).unwrap_or_default();
            ChatItem::Turn(turn.shape(tools, format!("{start}_{count}")).0)
        }
    });
    Ok(items.collect())
}
