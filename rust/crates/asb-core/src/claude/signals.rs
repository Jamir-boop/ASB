//! What the records of a transcript say about its session: the row fields, the times, the pending tools, and the lifecycle.

use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;

use super::envelope::{cross_session_sender, is_phone_answer_text, is_phone_peer, parse_cross_session_envelope};
use super::lifecycle::{
    Lifecycle, MAX_ENTRIES, TurnKind, WRAP_UP_TOOL, content, content_items, content_text, first_truthy,
    first_truthy_text, has_type, is_final_stop, is_true, is_user_prompt_text, stop_reason, wrap_up_result_id,
};
use super::pattern;
use super::question::{OFFER_TOOL, QUESTION_TOOL, QuestionText, WRAP_UP_ID, is_claude_question_tool};
use crate::js::{self, NoPrimitive};
use crate::thread::PendingTool;

/// The names in small letters. `.` is the one of JavaScript.
static PERMISSION_TOOL: LazyLock<Regex> = LazyLock::new(|| {
    let any = r"[^\n\r\u{2028}\u{2029}]*";
    pattern(&format!(
        "^askuserquestion$|^exitplanmode$|permission|approval|request{any}directory|request{any}folder|allow_cowork_file_delete|ask{any}user"
    ))
});
/// The record rule of the chat reader: a record whose text starts with one of these makes no user turn.
const NOT_A_PROMPT: [&str; 10] = [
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

/// The signals of a transcript. A read of the cache shares them, so nobody changes them in place.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Signals {
    pub session_id: String,
    pub cwd: String,
    pub entrypoint: String,
    pub version: String,
    pub model: String,
    pub git_branch: String,
    pub custom_title: String,
    pub agent_name: String,
    pub latest_user_message_at_ms: Option<f64>,
    pub latest_agent_final_at_ms: Option<f64>,
    pub oldest_event_at_ms: Option<f64>,
    pub latest_event_at_ms: Option<f64>,
    /// The newest one first.
    pub pending_tools: Vec<PendingTool>,
    pub pending_tool_at_ms: f64,
    pub lifecycle: Arc<Lifecycle>,
}

/// The signals up to a record of the transcript: an append goes on from here.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SignalState {
    /// All fields but `pending_tools`.
    pub fields: Signals,
    /// In the order of their first call.
    pub pending_tools: IndexMap<String, PendingTool>,
}

/// `Number(value)` when it is finite, else 0 (`coerceNumber`).
pub(super) fn coerce_number(value: Option<&Value>) -> Result<f64, NoPrimitive> {
    let number = value.map_or(Ok(0.0), js::try_number_of)?;
    Ok(if number.is_finite() { number } else { 0.0 })
}

/// A record time: a number of seconds or milliseconds, or a text that JavaScript reads as a date. 0 for each other value.
pub(super) fn timestamp_to_ms(value: Option<&Value>) -> Result<f64, NoPrimitive> {
    let Some(value) = value.filter(|value| !value.is_null() && value.as_str() != Some("")) else { return Ok(0.0) };
    let number = js::try_number_of(value)?;
    if number.is_finite() {
        return Ok(match number {
            ..=0.0 => 0.0,
            ..=1e12 => number * 1000.0,
            _ => number,
        });
    }
    Ok(js::date_parse(&js::string_of(value)).map_or(0.0, |ms| ms as f64))
}

/// `undefined || old`: a record with no time keeps the old one.
fn known(at_ms: f64) -> Option<f64> {
    Some(at_ms).filter(|at_ms| *at_ms != 0.0)
}

/// A tool that waits for the user, by its name. The offer tool waits only with one initiation, which is in its input.
pub(super) fn is_permission_tool_name(name: &str) -> bool {
    name != OFFER_TOOL && PERMISSION_TOOL.is_match(&name.to_ascii_lowercase())
}

fn is_permission_tool_use(tool: &Value) -> Result<bool, NoPrimitive> {
    let name = first_truthy_text(tool, &["name", "tool"])?;
    if name == OFFER_TOOL {
        let initiation = tool.get("input").and_then(|input| input.get("initiation"));
        return Ok(initiation.and_then(Value::as_str) == Some("offer"));
    }
    Ok(is_permission_tool_name(&name))
}

pub(super) fn tool_use_title(name: &str) -> String {
    if name == QUESTION_TOOL {
        return "向用户提问".to_owned();
    }
    if name.contains("request_cowork_directory") {
        return "请求选择文件夹".to_owned();
    }
    if name.contains("allow_cowork_file_delete") {
        return "请求删除文件".to_owned();
    }
    name.strip_prefix("mcp__").unwrap_or(name).replace("__", " / ")
}

/// A user record that a peer message, a task notification, an envelope, or another non-human origin sent: its turn answers no question, so
/// it keeps the open wrap-up ask. The record kinds are the ones of the chat reader (`src/claude-chat.mjs`). A next-step answer from the
/// phone is a human answer; a free phone message is not.
fn is_peer_start(event: &Value) -> Result<bool, NoPrimitive> {
    let origin = event.get("origin");
    if let Some(kind) = origin.and_then(|origin| origin.get("kind")) {
        if kind.as_str() == Some("peer") {
            // `String(undefined)` is no phone name and no answer.
            let text = |key: &str| origin.and_then(|origin| origin.get(key)).map_or(Ok("".into()), js::try_string_of);
            return Ok(!(is_phone_peer(&text("name")?) && is_phone_answer_text(&text("body")?)));
        }
        return Ok(kind.as_str() != Some("human"));
    }
    let text = content_text(content(event));
    let text = js::trim(&text);
    if parse_cross_session_envelope(text, 199)
        .is_some_and(|envelope| is_phone_peer(&envelope.name) && is_phone_answer_text(&envelope.body))
    {
        return Ok(false);
    }
    let is_not_a_prompt =
        text.strip_prefix('<').is_some_and(|tag| NOT_A_PROMPT.iter().any(|start| tag.starts_with(start)));
    Ok(is_not_a_prompt || !cross_session_sender(text, 199).is_empty())
}

fn fill(field: &mut String, event: &Value, keys: &[&str]) -> Result<(), NoPrimitive> {
    if field.is_empty() {
        *field = first_truthy_text(event, keys)?;
    }
    Ok(())
}

fn set_text(field: &mut String, text: Option<&str>) {
    if let Some(text) = text {
        text.clone_into(field);
    }
}

impl SignalState {
    /// The state with the lifecycle of a saved or older read, for a scan of only the lifecycle.
    pub fn of_lifecycle(lifecycle: Arc<Lifecycle>) -> Self {
        Self { fields: Signals { lifecycle, ..Signals::default() }, pending_tools: IndexMap::new() }
    }

    /// Applies one line. A line that is no JSON object is skipped. An error is a value that JavaScript cannot make a text of.
    pub fn apply_line(
        &mut self,
        line: &str,
        lifecycle_only: bool,
        questions: &QuestionText,
    ) -> Result<(), NoPrimitive> {
        let Some(event) = js::parse(line).ok().filter(|event| js::is_object(event) || event.is_array()) else {
            return Ok(());
        };
        let at_ms = timestamp_to_ms(first_truthy(&event, &["timestamp", "_audit_timestamp"]))?;
        if lifecycle_only {
            return Arc::make_mut(&mut self.fields.lifecycle).apply(&event, line, at_ms, questions);
        }
        self.remember_timestamp(&event, at_ms);
        Arc::make_mut(&mut self.fields.lifecycle).apply(&event, line, at_ms, questions)?;
        self.apply_turn_change(&event, at_ms, questions)?;

        fill(&mut self.fields.session_id, &event, &["sessionId", "session_id"])?;
        fill(&mut self.fields.cwd, &event, &["cwd"])?;
        fill(&mut self.fields.entrypoint, &event, &["entrypoint", "client_platform"])?;
        fill(&mut self.fields.version, &event, &["version", "claude_code_version"])?;
        fill(&mut self.fields.git_branch, &event, &["gitBranch", "git_branch"])?;

        let text = |key: &str| event.get(key).and_then(Value::as_str);
        // Title records: only these two fields are read; the last one wins.
        match text("type") {
            Some("custom-title") => set_text(&mut self.fields.custom_title, text("customTitle")),
            Some("agent-name") => set_text(&mut self.fields.agent_name, text("agentName")),
            Some("user") => self.apply_user(&event, at_ms)?,
            Some("assistant") => self.apply_assistant(&event, at_ms, questions)?,
            Some("result") => {
                self.clear_pending_tools();
                if !is_true(event.get("is_error")) && text("terminal_reason") != Some("interrupted") {
                    self.remember_agent_completion(at_ms);
                }
            }
            Some("system") => match text("subtype") {
                Some("stop_hook_summary") => self.remember_agent_completion(at_ms),
                Some("init") => {
                    fill(&mut self.fields.cwd, &event, &["cwd"])?;
                    fill(&mut self.fields.model, &event, &["model"])?;
                    fill(&mut self.fields.version, &event, &["claude_code_version"])?;
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    /// Only a turn record is activity. When a chat opens or resumes, the app and Claude Code also write attachments, queue records,
    /// and links with a timestamp and no turn, so these must not move the time of a row.
    fn remember_timestamp(&mut self, event: &Value, at_ms: f64) {
        if at_ms == 0.0 {
            return;
        }
        let fields = &mut self.fields;
        fields.oldest_event_at_ms =
            Some(fields.oldest_event_at_ms.filter(|time| *time != 0.0).unwrap_or(at_ms).min(at_ms));
        if ["user", "assistant", "result"].iter().any(|name| has_type(event, name)) {
            fields.latest_event_at_ms = Some(fields.latest_event_at_ms.unwrap_or(0.0).max(at_ms));
        }
    }

    /// The pending tools that end or start with the turn state after this record.
    fn apply_turn_change(&mut self, event: &Value, at_ms: f64, questions: &QuestionText) -> Result<(), NoPrimitive> {
        let is_turn_event = self.fields.lifecycle.event_at_ms == at_ms;
        let kind = self.fields.lifecycle.kind;
        if is_turn_event && matches!(kind, TurnKind::Cancelled | TurnKind::Failed) {
            self.clear_pending_tools();
        }
        // A newer wrap-up replaces the next-step box: it clears the older ask, and a wrap-up with no ask replaces it with nothing.
        let is_wrap_up = has_type(event, "assistant")
            && content_items(event).unwrap_or_default().iter().any(|item| {
                has_type(item, "tool_use")
                    && item.get("name").and_then(Value::as_str) == Some(WRAP_UP_TOOL)
                    && is_true(item.get("id"))
            });
        if is_wrap_up {
            self.drop_wrap_ups(questions);
        }
        // A human prompt ends the wait: the pending wrap-ups and their texts go with it. A peer message or a task notification
        // starts a turn without an answer, so the app keeps its next-step box, and the ask stays.
        if has_type(event, "user") && is_turn_event && kind == TurnKind::Started && !is_peer_start(event)? {
            self.drop_wrap_ups(questions);
        }
        // A wrap-up with a question ends the turn, and the chat waits for the answer like a pending AskUserQuestion.
        // The key has a prefix, so no tool result deletes it: only the next turn, a cancel, a failure, or a result does.
        if is_turn_event && kind == TurnKind::Complete {
            let id = wrap_up_result_id(&self.fields.lifecycle, event)?;
            if !id.is_empty() && self.fields.lifecycle.wrap_ups.get(&id).is_some_and(|ask| *ask != 0) {
                let title = tool_use_title(QUESTION_TOOL);
                self.remember_pending_tool(PendingTool {
                    id: format!("{WRAP_UP_ID}{id}"),
                    tool: QUESTION_TOOL.to_owned(),
                    title,
                    signal_at_ms: at_ms,
                    question: None,
                });
            }
        }
        Ok(())
    }

    fn drop_wrap_ups(&mut self, questions: &QuestionText) {
        self.pending_tools.retain(|id, _| {
            let Some(tool_id) = id.strip_prefix(WRAP_UP_ID) else { return true };
            questions.drop_wrap_up(tool_id);
            false
        });
    }

    fn clear_pending_tools(&mut self) {
        self.pending_tools.clear();
        self.fields.pending_tool_at_ms = 0.0;
    }

    fn remember_agent_completion(&mut self, at_ms: f64) {
        self.fields.latest_agent_final_at_ms = known(at_ms).or(self.fields.latest_agent_final_at_ms);
    }

    fn remember_pending_tool(&mut self, tool: PendingTool) {
        self.fields.pending_tool_at_ms = self.fields.pending_tool_at_ms.max(tool.signal_at_ms);
        self.pending_tools.insert(tool.id.clone(), tool);
        // Retain the newest 5000 permission signals, so an append-only stream cannot grow this map without limit.
        if self.pending_tools.len() > MAX_ENTRIES {
            let oldest = self
                .pending_tools
                .values()
                .enumerate()
                .min_by(|(_, a), (_, b)| a.signal_at_ms.total_cmp(&b.signal_at_ms));
            if let Some((index, _)) = oldest {
                self.pending_tools.shift_remove_index(index);
            }
        }
    }

    fn apply_user(&mut self, event: &Value, at_ms: f64) -> Result<(), NoPrimitive> {
        if is_true(event.get("isMeta")) {
            return Ok(());
        }
        for item in content_items(event).unwrap_or_default().iter().filter(|item| has_type(item, "tool_result")) {
            // The text of an ID can be empty (`[]`).
            if let Some(id) = first_truthy(item, &["tool_use_id", "toolUseId"]) {
                self.pending_tools.shift_remove(&*js::try_string_of(id)?);
            }
        }
        if is_user_prompt_text(&content_text(content(event))) {
            self.fields.latest_user_message_at_ms = known(at_ms).or(self.fields.latest_user_message_at_ms);
        }
        Ok(())
    }

    fn apply_assistant(&mut self, event: &Value, at_ms: f64, questions: &QuestionText) -> Result<(), NoPrimitive> {
        let stop_reason = stop_reason(event)?;
        if let Some(model) = event.get("message").and_then(|message| first_truthy(message, &["model"])) {
            self.fields.model = js::try_string_of(model)?.into_owned();
        }
        for tool in content_items(event).unwrap_or_default().iter().filter(|item| has_type(item, "tool_use")) {
            let Some(id) = first_truthy(tool, &["id"]) else { continue };
            if !is_permission_tool_use(tool)? {
                continue;
            }
            let name = first_truthy_text(tool, &["name"])?;
            self.remember_pending_tool(PendingTool {
                id: js::try_string_of(id)?.into_owned(),
                tool: if name.is_empty() { "tool".to_owned() } else { name },
                title: tool_use_title(&first_truthy_text(tool, &["name", "tool"])?),
                signal_at_ms: at_ms,
                question: questions.of_tool(tool),
            });
        }
        if is_final_stop(&stop_reason) {
            self.remember_agent_completion(at_ms);
        }
        Ok(())
    }

    /// The signals that a reader sees.
    pub fn finish(&self) -> Signals {
        let mut pending_tools: Vec<PendingTool> = self.pending_tools.values().cloned().collect();
        pending_tools.sort_by(|a, b| b.signal_at_ms.total_cmp(&a.signal_at_ms));
        let pending_tool_at_ms = pending_tools.iter().fold(0.0, |latest: f64, tool| latest.max(tool.signal_at_ms));
        Signals { pending_tools, pending_tool_at_ms, ..self.fields.clone() }
    }

    pub fn has_question(&self) -> bool {
        self.pending_tools.values().any(|tool| is_claude_question_tool(&tool.tool))
    }
}

/// `parseClaudeJsonlSignals`
pub(super) fn parse_jsonl(text: &str, questions: &QuestionText) -> Result<Signals, NoPrimitive> {
    let mut state = SignalState::default();
    text.split('\n').try_for_each(|line| state.apply_line(line, false, questions))?;
    Ok(state.finish())
}
