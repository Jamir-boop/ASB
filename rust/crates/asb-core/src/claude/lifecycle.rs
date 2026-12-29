//! The turns, background agents, background shells, and incoming messages of one transcript.

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;

use super::envelope::cross_session_sender;
use super::pattern;
use super::question::QuestionText;
use crate::data_cache::remember_bounded;
use crate::js::{self, NoPrimitive};
use crate::thread::IncomingMessage;

/// The limit of each map of a lifecycle.
pub(super) const MAX_ENTRIES: usize = 5000;
const MAX_INCOMING_MESSAGES: usize = 20;
/// The Desktop app can end a turn with this tool. Its result ends the turn; the app can write more records after it.
pub(super) const WRAP_UP_TOOL: &str = "mcp__ccd_turn__wrap_up";
const TASK_NOTIFICATION: &str = "<task-notification>";
const TASK_STOPPED: &str = "Successfully stopped task";
const MONITOR_EXPIRED: &str = "<event>[Monitor expired";
const SHELL_END_STATUSES: [&str; 6] = ["completed", "failed", "cancelled", "aborted", "stopped", "killed"];
/// The Monitor tool maximum, for a start text whose expiry time does not parse.
// shortcut: a start text with no `expires in` (a persistent Monitor) gets 60 min, so it stops counting then while it can still run;
// read the persistent flag if subagent logs ever show it.
const MONITOR_MAX_MS: f64 = 60.0 * 60.0 * 1000.0;

// shortcut: these patterns copy the Claude Code wording of the tool results in a subagent log, which has no toolUseResult;
// a wording change makes the format tests fail, update them together.
static BASH_START: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^Command running in background with ID: ([A-Za-z0-9_-]{1,128})\."));
static MONITOR_START: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^Monitor started \(task ([A-Za-z0-9_-]{1,128})(?:, expires in (?:([0-9]+)m)?(?: ?([0-9]+)s)?)?")
});
static TASK_ID: LazyLock<Regex> = LazyLock::new(|| pattern("<task-id>([^<]+)</task-id>"));
static SHELL_TASK_ID: LazyLock<Regex> = LazyLock::new(|| pattern("<task-id>([A-Za-z0-9_-]{1,128})</task-id>"));
static STATUS: LazyLock<Regex> = LazyLock::new(|| pattern("<status>([^<]+)</status>"));

/// The kind of the last turn event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnKind {
    #[default]
    None,
    Started,
    Complete,
    Failed,
    Cancelled,
}

impl TurnKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Started => "task_started",
            Self::Complete => "task_complete",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The link of a turn to a background agent or a workflow run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentLink {
    pub launched_at_ms: f64,
    pub started_at_ms: f64,
    pub request_started_at_ms: f64,
    pub ended_at_ms: f64,
    pub kind: TurnKind,
    /// A stop of the agent also kills its shells, with no end record.
    pub stopped_at_ms: f64,
    /// Only for a workflow, whose logs are in the folder of the run.
    pub run_id: Option<String>,
}

/// A tool call that can start a background agent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AgentTool {
    pub started_at_ms: f64,
    pub request_started_at_ms: f64,
    pub workflow: bool,
}

/// A background shell or Monitor. Only its times are kept, never the command.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shell {
    pub started_at_ms: f64,
    /// 0 for none.
    pub deadline_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lifecycle {
    pub running: Option<bool>,
    pub started_at_ms: f64,
    pub prompt_started_at_ms: f64,
    pub activity_at_ms: f64,
    pub event_at_ms: f64,
    pub kind: TurnKind,
    pub final_at_ms: f64,
    pub ended_at_ms: f64,
    pub end_kind: TurnKind,
    pub limit_resets_at_ms: f64,
    /// By agent ID, or by task ID for a workflow. The key is the JSON value, because JavaScript does not take `5` for `"5"`.
    pub agents: IndexMap<Value, AgentLink>,
    /// By tool use ID.
    pub agent_tools: IndexMap<Value, AgentTool>,
    /// By tool use ID: 2 for an ask with `blocked: true`, 1 for an ask, 0 for no ask.
    pub wrap_ups: IndexMap<String, u8>,
    pub shells: IndexMap<String, Shell>,
    /// The ends that the root log has for a shell of a subagent.
    // shortcut: the map keeps the newest 5000 ended IDs of a chat; after 5000 newer ends, an evicted end lets a child shell count
    // again until a restart. Keep the ends per child if a chat ever ends that many tasks.
    pub shell_ends: IndexMap<String, f64>,
    pub messages: Vec<IncomingMessage>,
}

/// `value[key]`, and `undefined` (`None`) for a value that is no object.
fn text<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a str> {
    value?.get(key)?.as_str()
}

pub(super) fn is_true(value: Option<&Value>) -> bool {
    value.is_some_and(js::truthy)
}

/// `a || b || …` of these keys: the first truthy value.
pub(super) fn first_truthy<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|key| value.get(key)).find(|value| js::truthy(value))
}

/// `String(a || b || '')`
pub(super) fn first_truthy_text(value: &Value, keys: &[&str]) -> Result<String, NoPrimitive> {
    first_truthy(value, keys).map_or(Ok(String::new()), |value| Ok(js::try_string_of(value)?.into_owned()))
}

pub(super) fn content(event: &Value) -> Option<&Value> {
    event.get("message")?.get("content")
}

/// The items of an array content.
pub(super) fn content_items(event: &Value) -> Option<&[Value]> {
    content(event)?.as_array().map(Vec::as_slice)
}

pub(super) fn has_type(value: &Value, name: &str) -> bool {
    text(Some(value), "type") == Some(name)
}

pub(super) fn has_item(event: &Value, name: &str) -> bool {
    content_items(event).is_some_and(|items| items.iter().any(|item| has_type(item, name)))
}

/// The texts of a record, without its tool results.
pub(super) fn content_text(content: Option<&Value>) -> String {
    let item_text = |item: &Value| match item {
        Value::String(text) => Some(text.clone()),
        _ if has_type(item, "tool_result") => None,
        _ => text(Some(item), "text").or_else(|| text(Some(item), "content")).map(str::to_owned),
    };
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => {
            items.iter().filter_map(item_text).filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// Each non-empty user text is a prompt, except the local command records that Claude Code writes itself.
pub(super) fn is_user_prompt_text(text: &str) -> bool {
    let text = js::trim(text);
    !text.is_empty()
        && !["<local-command-caveat>", "<command-name>", "<local-command-stdout>"]
            .iter()
            .any(|tag| text.starts_with(tag))
}

/// The stop reason of an assistant record in lower case.
pub(super) fn stop_reason(event: &Value) -> Result<String, NoPrimitive> {
    let message = event.get("message");
    let present = |value: &&Value| !value.is_null() && value.as_str() != Some("");
    let reason = ["stop_reason", "stopReason"]
        .iter()
        .filter_map(|key| message?.get(key))
        .chain(["stop_reason", "stopReason"].iter().filter_map(|key| event.get(key)))
        .find(present)
        .filter(|value| js::truthy(value));
    reason.map_or(Ok(String::new()), |reason| Ok(js::try_string_of(reason)?.to_lowercase()))
}

pub(super) fn is_final_stop(reason: &str) -> bool {
    ["end_turn", "stop_sequence", "max_tokens", "refusal"].contains(&reason)
}

/// `^[A-Za-z0-9_-]+$`
fn is_plain_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn is_shell_id(id: &str) -> bool {
    id.len() <= 128 && is_plain_id(id)
}

fn is_stop_message(message: Option<&str>) -> bool {
    message.is_some_and(|message| message.starts_with(TASK_STOPPED))
}

/// The background shell start or TaskStop result in the text of a subagent log.
#[derive(Default)]
struct TextShell {
    start: Option<(String, f64)>,
    stop_id: Option<String>,
}

/// The text of a tool result, when the result is text: a string, or a first text item.
fn tool_result_text(item: &Value) -> &str {
    match item.get("content") {
        Some(Value::String(text)) => text,
        Some(Value::Array(items)) => {
            items.first().filter(|item| has_type(item, "text")).and_then(|item| text(Some(item), "text")).unwrap_or("")
        }
        _ => "",
    }
}

/// The shell signal of a user record with no toolUseResult (a subagent log): only the ID and the Monitor deadline, never the command.
fn text_shell(event: &Value, at_ms: f64) -> TextShell {
    if !has_type(event, "user") || event.get("toolUseResult").is_some() {
        return TextShell::default();
    }
    for item in content_items(event).unwrap_or_default().iter().filter(|item| has_type(item, "tool_result")) {
        let text = tool_result_text(item);
        if let Some(bash) = BASH_START.captures(text) {
            return TextShell { start: Some((bash[1].to_owned(), 0.0)), stop_id: None };
        }
        if let Some(monitor) = MONITOR_START.captures(text) {
            let time = |index: usize| monitor.get(index).map(|digits| js::parse_number(digits.as_str()));
            let (minutes, seconds) = (time(2), time(3));
            let ms = if minutes.is_some() || seconds.is_some() {
                (minutes.unwrap_or(0.0) * 60.0 + seconds.unwrap_or(0.0)) * 1000.0
            } else {
                MONITOR_MAX_MS
            };
            return TextShell { start: Some((monitor[1].to_owned(), at_ms + ms)), stop_id: None };
        }
        if let Some(stop_id) = stopped_shell_of_text(text) {
            return TextShell { start: None, stop_id: Some(stop_id) };
        }
    }
    TextShell::default()
}

fn stopped_shell_of_text(text: &str) -> Option<String> {
    if !text.starts_with('{') || !text.contains(TASK_STOPPED) {
        return None;
    }
    stopped_task(Some(&js::parse(text).ok()?), &["local_bash"]).map(str::to_owned)
}

/// The task ID of a TaskStop result for one of these task types.
fn stopped_task<'a>(result: Option<&'a Value>, types: &[&str]) -> Option<&'a str> {
    let is_stop =
        text(result, "task_type").is_some_and(|name| types.contains(&name)) && is_stop_message(text(result, "message"));
    text(result, "task_id").filter(|_| is_stop)
}

/// The shell of a tool result: a Bash result with a background task ID (also a command that the user or a message moved to the background),
/// or a Monitor result.
fn result_shell(result: &Value) -> Option<&str> {
    if let Some(id) = text(Some(result), "backgroundTaskId") {
        return Some(id);
    }
    let is_monitor = result.get("persistent").is_some_and(Value::is_boolean)
        && result.get("timeoutMs").is_some_and(Value::is_number);
    text(Some(result), "taskId").filter(|_| is_monitor)
}

fn task_id_of(notice: &str) -> Option<&str> {
    TASK_ID.captures(notice)?.get(1).map(|id| id.as_str())
}

fn status_of(notice: &str) -> Option<&str> {
    STATUS.captures(notice)?.get(1).map(|status| status.as_str())
}

/// A Monitor also sends notifications with no status while it runs; only an end status or its expiry ends a shell.
fn ends_shell(notice: &str) -> bool {
    status_of(notice).is_some_and(|status| SHELL_END_STATUSES.contains(&status)) || notice.contains(MONITOR_EXPIRED)
}

/// The remembered wrap-up call that this user record answers, or an empty text.
pub(super) fn wrap_up_result_id(lifecycle: &Lifecycle, event: &Value) -> Result<String, NoPrimitive> {
    if has_type(event, "user") {
        for item in content_items(event).unwrap_or_default().iter().filter(|item| has_type(item, "tool_result")) {
            let id = first_truthy_text(item, &["tool_use_id", "toolUseId"])?;
            if !id.is_empty() && lifecycle.wrap_ups.contains_key(&id) {
                return Ok(id);
            }
        }
    }
    Ok(String::new())
}

impl Lifecycle {
    /// Applies one record. An error is a value that JavaScript cannot make a text of; the baseline then gives up the whole read.
    /// `line` is the text of the record.
    pub(super) fn apply(
        &mut self,
        event: &Value,
        line: &str,
        at_ms: f64,
        questions: &QuestionText,
    ) -> Result<(), NoPrimitive> {
        if at_ms == 0.0 {
            return Ok(());
        }
        let is_user = has_type(event, "user");
        let full_text = content_text(content(event));
        let text = js::trim(&full_text);
        self.apply_shells(event, at_ms);
        if is_user {
            self.apply_launch(event, at_ms)?;
            self.apply_task_stop(event, at_ms);
        }
        self.apply_queued_end(event, at_ms);
        let notice = notice_of(event, text);
        self.apply_shell_notice(event, notice, at_ms);
        // A delivered notification is a prompt: the app runs the model on it. A stopped or killed task usually gets no reply,
        // and a queued attachment or a transcript-only copy arrives while the chat runs.
        if notice.starts_with(TASK_NOTIFICATION) {
            self.apply_agent_notice(notice, at_ms);
            if !is_user
                || event.get("queueTranscriptOnly") == Some(&Value::Bool(true))
                || matches!(status_of(notice), Some("stopped" | "killed"))
            {
                return Ok(());
            }
        }
        let has_sender = self.apply_message(event, text, notice, at_ms);
        if at_ms < self.event_at_ms {
            return Ok(());
        }
        self.apply_turn(event, text, has_sender, notice, at_ms)?;
        self.remember_tools(event, line, at_ms, questions)
    }

    fn apply_shells(&mut self, event: &Value, at_ms: f64) {
        let result = event.get("toolUseResult").filter(|_| has_type(event, "user"));
        let text_shell = text_shell(event, at_ms);
        let (shell_id, deadline_ms) = match (result, &text_shell.start) {
            (Some(result), _) => (result_shell(result), 0.0),
            (None, Some((id, deadline_ms))) => (Some(id.as_str()), *deadline_ms),
            (None, None) => (None, 0.0),
        };
        if let Some(id) = shell_id.filter(|id| is_shell_id(id)) {
            let shell = Shell { started_at_ms: at_ms, deadline_ms };
            remember_bounded(&mut self.shells, id.to_owned(), shell, MAX_ENTRIES);
        }
        let stopped = stopped_task(result, &["local_bash"]).or(text_shell.stop_id.as_deref());
        if let Some(id) = stopped.filter(|id| is_shell_id(id)) {
            self.end_shell(id, at_ms);
            // The root can stop a shell that a subagent started: the group read ends it in the child too.
            remember_bounded(&mut self.shell_ends, id.to_owned(), at_ms, MAX_ENTRIES);
        }
    }

    fn end_shell(&mut self, id: &str, at_ms: f64) {
        if self.shells.get(id).is_some_and(|shell| at_ms >= shell.started_at_ms) {
            self.shells.shift_remove(id);
        }
    }

    /// The launch result of a background agent or workflow, or the resume of an ended agent.
    fn apply_launch(&mut self, event: &Value, at_ms: f64) -> Result<(), NoPrimitive> {
        let Some(result) = event.get("toolUseResult") else { return Ok(()) };
        let is_launched = text(Some(result), "status") == Some("async_launched");
        let plain_text = |key: &str| text(Some(result), key).filter(|id| is_plain_id(id));
        let launched = result.get("isAsync") == Some(&Value::Bool(true))
            && is_launched
            && is_plain_id(&first_truthy_text(result, &["agentId"])?);
        // A message to an ended subagent starts it again in the background, with the same ID and transcript.
        let resumed = plain_text("resumedAgentId").filter(|_| result.get("success") == Some(&Value::Bool(true)));
        // A background workflow has no agent ID. Its notification has the task ID, and its logs are in the folder of the run ID.
        let run = plain_text("taskId").zip(plain_text("runId")).filter(|_| is_launched);
        let (agent_id, run_id) = match (launched, resumed, run) {
            (true, None, _) => (result.get("agentId").cloned().unwrap_or_default(), None),
            (_, Some(resumed), _) => (Value::from(resumed), None),
            (false, None, Some((task_id, run_id))) => (Value::from(task_id), Some(run_id.to_owned())),
            (false, None, None) => return Ok(()),
        };
        let tool = content_items(event)
            .and_then(|items| items.iter().find(|item| has_type(item, "tool_result")))
            .and_then(|item| item.get("tool_use_id"))
            // An object is never the same as another one.
            .filter(|id| !js::is_object(id) && !id.is_array())
            .and_then(|id| self.agent_tools.get(id));
        let is_known =
            if run_id.is_some() { tool.is_some_and(|tool| tool.workflow) } else { tool.is_some() || resumed.is_some() };
        if is_known {
            let link = AgentLink {
                launched_at_ms: at_ms,
                started_at_ms: tool.map(|tool| tool.started_at_ms).filter(|time| *time != 0.0).unwrap_or(at_ms),
                request_started_at_ms: tool.map_or(self.started_at_ms, |tool| tool.request_started_at_ms),
                ended_at_ms: 0.0,
                kind: TurnKind::None,
                // A resume keeps the stop time of the agent: the shells of the stopped run stay ended.
                stopped_at_ms: self.agents.get(&agent_id).map_or(0.0, |link| link.stopped_at_ms),
                run_id,
            };
            remember_bounded(&mut self.agents, agent_id, link, MAX_ENTRIES);
        }
        Ok(())
    }

    /// A TaskStop result ends a background agent or workflow at once: a stopped workflow gets no task notification.
    fn apply_task_stop(&mut self, event: &Value, at_ms: f64) {
        let Some(id) = stopped_task(event.get("toolUseResult"), &["local_agent", "local_workflow"]) else { return };
        let Some(agent) = self.agents.get_mut(&Value::from(id)).filter(|agent| at_ms >= agent.launched_at_ms) else {
            return;
        };
        if agent.ended_at_ms == 0.0 {
            agent.ended_at_ms = at_ms;
            agent.kind = TurnKind::Cancelled;
        }
        // A TaskStop of an agent or workflow also kills its background shells, with no end record, also when it already ended.
        // shortcut: the workflow case rests on one real case (a run Bash open at a workflow stop, no end record after it), no
        // experiment; read the run logs for end records after a stop if a stopped run shell is seen to run on.
        agent.stopped_at_ms = at_ms;
    }

    /// A shell of an ended subagent can end with only this queue record in the root log. It is never a prompt, so only its ID and time are
    /// kept; the text is read only when it starts with the tag (it can be a typed message).
    fn apply_queued_end(&mut self, event: &Value, at_ms: f64) {
        if !has_type(event, "queue-operation") || text(Some(event), "operation") != Some("enqueue") {
            return;
        }
        let queued = js::trim(text(Some(event), "content").unwrap_or(""));
        let Some(id) = queued.strip_prefix(TASK_NOTIFICATION).and_then(|queued| SHELL_TASK_ID.captures(queued)) else {
            return;
        };
        // An agent end is not a shell end; it would only fill the bound.
        if !self.agents.contains_key(&Value::from(&id[1])) && ends_shell(queued) {
            remember_bounded(&mut self.shell_ends, id[1].to_owned(), at_ms, MAX_ENTRIES);
        }
    }

    /// A subagent log gets a notification with a prefix before the tag. Only the origin marks it as one: a quoted notification,
    /// for example in a message from another session, ends nothing. Only shells read this form, so status and sounds do not change.
    fn apply_shell_notice(&mut self, event: &Value, notice: &str, at_ms: f64) {
        let is_notification = has_type(event, "user") && text(event.get("origin"), "kind") == Some("task-notification");
        let start = notice.find(TASK_NOTIFICATION).filter(|start| *start == 0 || is_notification);
        let Some(notice) = start.map(|start| &notice[start..]) else { return };
        if let Some(id) = task_id_of(notice).filter(|_| ends_shell(notice)) {
            self.end_shell(id, at_ms);
        }
    }

    fn apply_agent_notice(&mut self, notice: &str, at_ms: f64) {
        let Some(status) = status_of(notice).filter(|status| SHELL_END_STATUSES.contains(status)) else { return };
        let agent = task_id_of(notice).and_then(|id| self.agents.get_mut(&Value::from(id)));
        if let Some(agent) = agent.filter(|agent| at_ms >= agent.launched_at_ms) {
            agent.ended_at_ms = at_ms;
            agent.kind = match status {
                "completed" => TurnKind::Complete,
                "failed" => TurnKind::Failed,
                _ => TurnKind::Cancelled,
            };
        }
    }

    /// Each incoming message has one delivery record: a meta user record, or a queued prompt of a busy chat.
    fn apply_message(&mut self, event: &Value, text: &str, notice: &str, at_ms: f64) -> bool {
        let from = if !has_type(event, "user") {
            cross_session_sender(notice, 0)
        } else if event.get("isMeta") == Some(&Value::Bool(true)) {
            cross_session_sender(text, 199)
        } else {
            String::new()
        };
        if from.is_empty() {
            return false;
        }
        self.messages.push(IncomingMessage { from, at_ms });
        if self.messages.len() > MAX_INCOMING_MESSAGES {
            self.messages.remove(0);
        }
        true
    }

    fn apply_turn(
        &mut self,
        event: &Value,
        text: &str,
        has_sender: bool,
        notice: &str,
        at_ms: f64,
    ) -> Result<(), NoPrimitive> {
        let (is_user, is_assistant) = (has_type(event, "user"), has_type(event, "assistant"));
        let kind = event_kind(event);
        let stop_reason = stop_reason(event)?;
        // Only the usage-limit error record with a reset time gives a limited state. Model limits and the old text form have no quotaLimits.
        if is_assistant {
            self.limit_resets_at_ms = limit_resets_at_ms(event);
        }
        if let Some(end) = self.turn_end(event, text, kind, &stop_reason)? {
            self.running = Some(false);
            self.event_at_ms = at_ms;
            self.kind = end;
            self.ended_at_ms = at_ms;
            self.end_kind = end;
            self.final_at_ms = if end == TurnKind::Complete { at_ms } else { 0.0 };
            return Ok(());
        }
        let is_running = self.running == Some(true);
        let is_human_start = is_user && is_human_start(event, text, has_sender, is_running);
        let is_task_start = kind == Some("task_started");
        let is_active_assistant =
            is_assistant && (stop_reason == "tool_use" || has_item(event, "thinking") || has_item(event, "tool_use"));
        if is_human_start || is_task_start || is_active_assistant {
            if is_human_start || !is_running {
                self.started_at_ms = at_ms;
                // The reply to a task notification continues the task of the prompt, so it keeps a Discard of that task.
                if !(is_human_start && notice.starts_with(TASK_NOTIFICATION)) {
                    self.prompt_started_at_ms = at_ms;
                }
            }
            if is_human_start || is_task_start {
                self.limit_resets_at_ms = 0.0;
            }
            self.running = Some(true);
            self.kind = TurnKind::Started;
            self.event_at_ms = at_ms;
        }
        if (self.running == Some(true) && (is_user || is_assistant)) || is_task_start {
            self.activity_at_ms = at_ms;
        }
        Ok(())
    }

    /// How this record ends the turn, if it does.
    fn turn_end(
        &self,
        event: &Value,
        text: &str,
        kind: Option<&str>,
        stop_reason: &str,
    ) -> Result<Option<TurnKind>, NoPrimitive> {
        let is_result = has_type(event, "result");
        let is_interrupt = has_type(event, "user")
            && matches!(text, "[Request interrupted by user]" | "[Request interrupted by user for tool use]");
        let is_cancel_kind = matches!(
            kind,
            Some("turn_aborted" | "turn_cancelled" | "task_cancelled" | "cancelled" | "aborted" | "interrupted")
        );
        let is_cancelled_result = is_result
            && matches!(self::text(Some(event), "terminal_reason"), Some("interrupted" | "cancelled" | "aborted"));
        // Before the first return: a tool ID that has no text ends the whole read, also in the record of an interrupt.
        let is_wrap_up_result = !wrap_up_result_id(self, event)?.is_empty();
        if is_interrupt || is_cancel_kind || is_cancelled_result {
            return Ok(Some(TurnKind::Cancelled));
        }
        if is_result && is_true(event.get("is_error")) {
            return Ok(Some(TurnKind::Failed));
        }
        // The app runs a tool call also after a stop reason such as refusal, so a record with a tool call is not the end of a turn.
        let is_complete = is_result
            || matches!(kind, Some("stop_hook_summary" | "task_complete"))
            || is_wrap_up_result
            || (has_type(event, "assistant") && is_final_stop(stop_reason) && !has_item(event, "tool_use"));
        Ok(is_complete.then_some(TurnKind::Complete))
    }

    fn remember_tools(
        &mut self,
        event: &Value,
        line: &str,
        at_ms: f64,
        questions: &QuestionText,
    ) -> Result<(), NoPrimitive> {
        if !has_type(event, "assistant") {
            return Ok(());
        }
        let items = content_items(event).unwrap_or_default().iter().enumerate();
        for (index, tool) in items.filter(|(_, tool)| has_type(tool, "tool_use")) {
            let Some(id) = tool.get("id").filter(|id| js::truthy(id)) else { continue };
            let name = text(Some(tool), "name").unwrap_or("");
            if ["Agent", "Task", "SendMessage", "Workflow"].contains(&name) {
                let workflow = name == "Workflow";
                let call = AgentTool { started_at_ms: at_ms, request_started_at_ms: self.started_at_ms, workflow };
                remember_bounded(&mut self.agent_tools, id.clone(), call, MAX_ENTRIES);
            }
            // Only a flag, never the text. It goes into the saved lifecycle, so a restored read keeps its `blocked` value.
            if name == WRAP_UP_TOOL {
                let id = js::try_string_of(id)?.into_owned();
                let input = tool.get("input");
                let asks = text(input, "ask").is_some_and(|ask| !js::trim(ask).is_empty());
                let is_blocked = input.and_then(|input| input.get("blocked")) == Some(&Value::Bool(true));
                questions.note_wrap_up(&id, line, index);
                remember_bounded(&mut self.wrap_ups, id, u8::from(asks) + u8::from(asks && is_blocked), MAX_ENTRIES);
            }
        }
        Ok(())
    }
}

/// The text of a user record or of a queued prompt. A busy chat gets a task notification as a queued attachment. Its timestamp is the end
/// of the task, not the delivery.
fn notice_of<'a>(event: &'a Value, user_text: &'a str) -> &'a str {
    if has_type(event, "user") {
        return user_text;
    }
    let attachment = event.get("attachment").filter(|_| has_type(event, "attachment"));
    if text(attachment, "type") != Some("queued_command") {
        return "";
    }
    js::trim(text(attachment, "prompt").unwrap_or(""))
}

/// The subtype of a system record, else the type.
fn event_kind(event: &Value) -> Option<&str> {
    text(Some(event), if has_type(event, "system") { "subtype" } else { "type" })
}

fn limit_resets_at_ms(event: &Value) -> f64 {
    let is_limit =
        event.get("isApiErrorMessage") == Some(&Value::Bool(true)) && text(Some(event), "error") == Some("rate_limit");
    let resets_at = event.get("quotaLimits").and_then(|limits| limits.get("resetsAt")).and_then(Value::as_f64);
    resets_at.filter(|_| is_limit).map_or(0.0, |seconds| seconds * 1000.0)
}

/// A message that starts an ended subagent again is a meta record in the transcript of that subagent.
/// The summary of a context compaction is not a prompt: the task and its start time continue.
/// A message from another session is a meta record; it starts a task only in an idle chat. A prompt can have only images.
fn is_human_start(event: &Value, text: &str, has_sender: bool, is_running: bool) -> bool {
    let is_side_chain = event.get("isSidechain") == Some(&Value::Bool(true));
    !is_true(event.get("isCompactSummary"))
        && (!is_true(event.get("isMeta")) || ((has_sender || is_side_chain) && !is_running))
        && (is_user_prompt_text(text)
            || (text.is_empty() && has_item(event, "image") && !has_item(event, "tool_result")))
}
