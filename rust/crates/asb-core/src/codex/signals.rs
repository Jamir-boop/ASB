//! What the lines of a Codex session log say: the last turn, its open questions, and a usage limit (`src/codex-data.mjs`). No text of a
//! message goes out of this module.

use std::borrow::Cow;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::Value;

use crate::js::{self, NoPrimitive};
use crate::path;
use crate::uri;

/// Codex refused at 94-98 percent in the observed logs. A window below this level cannot explain a stop.
const LIMIT_STOP_USED_PERCENT: f64 = 90.0;

/// The most arguments of a call in Node.js: more (`Math.max(...list)`) end its stack. The exact number depends on what the stack has already:
/// between 123,283 and 123,468, and it changes with the process and the call.
pub(super) const MAX_ARGUMENTS: usize = 123_400;

/// The place where the baseline throws, which makes a log unreadable. No code looks at the cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

impl From<NoPrimitive> for Unreadable {
    fn from(_: NoPrimitive) -> Self {
        Self
    }
}

/// The kinds of a turn event that a lifecycle can have; empty for no event.
pub const LIFECYCLE_KINDS: [&str; 8] =
    ["", "task_started", "task_complete", "turn_aborted", "turn_cancelled", "task_cancelled", "cancelled", "failed"];

/// The last turn. `None` is "no such record", and a 0 in an `Option` is a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lifecycle {
    pub agent_running: Option<bool>,
    pub agent_started_at_ms: Option<f64>,
    pub agent_activity_at_ms: Option<f64>,
    pub latest_lifecycle_at_ms: Option<f64>,
    /// One of `LIFECYCLE_KINDS`.
    pub latest_lifecycle_kind: &'static str,
    pub latest_task_started_at_ms: f64,
    pub latest_task_ended_at_ms: f64,
    pub latest_task_end_kind: &'static str,
    /// A usage limit stopped the latest turn.
    pub limit_stopped: bool,
    pub limit_stopped_at_ms: f64,
    /// The newest token_count with a window: its time and its windows. Codex can stop a turn before a window shows 100 percent.
    pub limit_window_at_ms: f64,
    pub limit_windows: Vec<LimitWindow>,
    pub limit_resets_at_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LimitWindow {
    pub used_percent: f64,
    pub resets_at_ms: f64,
}

/// The open questions of a log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QuestionSignals {
    pub awaiting_user_input: bool,
    pub user_question_blocking: bool,
    pub latest_user_question_at_ms: f64,
    pub latest_blocking_question_at_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RolloutSignals {
    pub latest_agent_final_at_ms: Option<f64>,
    pub latest_user_message_at_ms: Option<f64>,
    pub lifecycle: Lifecycle,
    /// The last entry that is activity of a turn.
    pub latest_event_at_ms: Option<f64>,
    pub questions: QuestionSignals,
    /// The log cannot be read, so the card shows Unknown.
    pub unreadable: bool,
}

/// `object[key]` with a truthy value.
fn truthy<'a>(object: &'a Value, key: &str) -> Option<&'a Value> {
    object.get(key).filter(|value| js::truthy(value))
}

fn text<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str()
}

/// A time that is known, as `atMs || other`.
fn known(at_ms: f64) -> Option<f64> {
    (at_ms != 0.0).then_some(at_ms)
}

/// The payload of a log entry: the flat form has its fields at the top. `None` when the line is no entry.
pub(super) fn payload_of(event: &Value) -> Option<&Value> {
    js::is_object(event).then(|| truthy(event, "payload").unwrap_or(event))
}

/// The time of an entry, or 0. A time that is an object with its own `toString` makes the baseline throw.
pub(super) fn event_time_ms(event: &Value) -> Result<f64, NoPrimitive> {
    let Some(timestamp) = truthy(event, "timestamp") else { return Ok(0.0) };
    Ok(js::date_parse(&js::try_string_of(timestamp)?).unwrap_or(0) as f64)
}

impl Lifecycle {
    pub(super) fn apply(&mut self, payload: &Value, at_ms: f64) -> Result<(), NoPrimitive> {
        let Some(kind) = text(payload, "type") else { return Ok(()) };
        match kind {
            "task_started" => {
                self.agent_running = Some(true);
                self.agent_started_at_ms = known(at_ms);
                self.agent_activity_at_ms = known(at_ms).or(self.agent_activity_at_ms);
                self.latest_lifecycle_at_ms = known(at_ms).or(self.latest_lifecycle_at_ms);
                self.latest_lifecycle_kind = "task_started";
                self.latest_task_started_at_ms = known(at_ms).unwrap_or(self.latest_task_started_at_ms);
                self.limit_stopped = false;
                self.limit_stopped_at_ms = 0.0;
            }
            "token_count" => {
                let limits = payload.get("rate_limits");
                let windows = ["primary", "secondary"].into_iter().filter_map(|name| limits?.get(name));
                let windows: Vec<&Value> = windows.filter(|window| js::is_object(window)).collect();
                if !windows.is_empty() {
                    self.limit_window_at_ms = at_ms;
                    self.limit_windows = windows.into_iter().map(limit_window).collect::<Result<_, _>>()?;
                }
            }
            "task_complete" | "turn_aborted" | "turn_cancelled" | "task_cancelled" | "cancelled" => {
                let error = failure_of(payload);
                let completed = kind == "task_complete";
                let kind = if completed && error.is_some() { "failed" } else { kind };
                self.agent_running = Some(false);
                self.agent_started_at_ms = None;
                self.agent_activity_at_ms = known(at_ms).or(self.agent_activity_at_ms);
                self.latest_lifecycle_at_ms = known(at_ms).or(self.latest_lifecycle_at_ms);
                self.latest_lifecycle_kind =
                    LIFECYCLE_KINDS.into_iter().find(|known| *known == kind).unwrap_or_default();
                self.latest_task_ended_at_ms = known(at_ms).unwrap_or(self.latest_task_ended_at_ms);
                self.latest_task_end_kind = self.latest_lifecycle_kind;
                // Only the error kind is read, never the error message.
                self.limit_stopped = completed
                    && error.and_then(|error| text(error, "codex_error_info")) == Some("usage_limit_exceeded");
                self.limit_stopped_at_ms = if self.limit_stopped { at_ms } else { 0.0 };
            }
            _ => {}
        }
        Ok(())
    }

    /// The fields that need the whole result. `latest_event_at_ms` is the last activity of the log.
    pub(super) fn finalize(&mut self, latest_event_at_ms: Option<f64>) {
        // Only an ended turn can be stopped by a usage limit. The window record must be at or before the stop.
        let stopped = self.agent_running == Some(false) && self.limit_stopped;
        let has_window = self.limit_window_at_ms != 0.0 && self.limit_window_at_ms <= self.limit_stopped_at_ms;
        self.limit_resets_at_ms = if stopped && has_window {
            limit_stop_resets_at_ms(&self.limit_windows, self.limit_stopped_at_ms)
        } else {
            0.0
        };
        if self.agent_running == Some(true) {
            let times = [self.agent_started_at_ms, self.agent_activity_at_ms, latest_event_at_ms];
            self.agent_activity_at_ms =
                known(times.into_iter().map(Option::unwrap_or_default).fold(f64::NEG_INFINITY, f64::max));
        }
    }
}

/// `payload.error` when it is not `null`.
fn failure_of(payload: &Value) -> Option<&Value> {
    payload.get("error").filter(|error| !error.is_null())
}

/// `Number(value) || 0` for each number of the window.
fn limit_window(window: &Value) -> Result<LimitWindow, NoPrimitive> {
    let number = |key: &str, factor: f64| {
        let value = window.get(key).map_or(Ok(f64::NAN), js::try_number_of)? * factor;
        Ok(if value.is_nan() { 0.0 } else { value })
    };
    Ok(LimitWindow { used_percent: number("used_percent", 1.0)?, resets_at_ms: number("resets_at", 1000.0)? })
}

/// The reset of the most-used window (on a tie the later reset) among the windows that reset after the stop and are near the refusal level,
/// else 0.
pub(super) fn limit_stop_resets_at_ms(windows: &[LimitWindow], stopped_at_ms: f64) -> f64 {
    windows
        .iter()
        .filter(|window| window.used_percent >= LIMIT_STOP_USED_PERCENT && window.resets_at_ms > stopped_at_ms)
        .map(|window| (window.used_percent, window.resets_at_ms))
        .fold((0.0, 0.0), |best, window| if window > best { window } else { best })
        .1
}

/// An open question call: `remaining` has the indexes of its questions with no answer.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Question {
    pub is_async: bool,
    pub at_ms: f64,
    pub remaining: IndexSet<u64>,
}

/// The open question calls by call ID, in the order of the log.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Questions(pub IndexMap<String, Question>);

impl Questions {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The baseline gives the time of each question to `Math.max` as one argument.
    pub fn signals(&self) -> Result<QuestionSignals, Unreadable> {
        if self.0.len() > MAX_ARGUMENTS {
            return Err(Unreadable);
        }
        let latest = |blocking_only: bool| {
            let questions = self.0.values().filter(|question| !(blocking_only && question.is_async));
            questions.map(|question| question.at_ms).fold(0.0, f64::max)
        };
        Ok(QuestionSignals {
            awaiting_user_input: !self.is_empty(),
            user_question_blocking: self.0.values().any(|question| !question.is_async),
            latest_user_question_at_ms: latest(false),
            latest_blocking_question_at_ms: latest(true),
        })
    }

    /// `true` when the entry ends every earlier question, so that the history before it does not count.
    pub fn apply(&mut self, payload: &Value, at_ms: f64) -> Result<bool, NoPrimitive> {
        match text(payload, "type") {
            Some("turn_aborted" | "turn_cancelled" | "task_cancelled" | "cancelled") => {
                self.0.clear();
                return Ok(true);
            }
            Some("task_complete") if failure_of(payload).is_some() => {
                self.0.clear();
                return Ok(true);
            }
            Some("function_call") => self.open(payload, at_ms)?,
            Some("function_call_output") => self.close(payload),
            Some("user_message") => return self.apply_user_message(payload),
            Some("message") if text(payload, "role") == Some("user") => return self.apply_user_message(payload),
            _ => {}
        }
        Ok(false)
    }

    fn open(&mut self, call: &Value, at_ms: f64) -> Result<(), NoPrimitive> {
        // The baseline tests the text of the name before it looks at the type.
        if let Some(name) = truthy(call, "name") {
            js::try_string_of(name)?;
        }
        let name = text(call, "name").unwrap_or_default();
        let is_async = match name.strip_prefix("functions.").unwrap_or(name) {
            "request_user_input" => false,
            "request_user_input_async" => true,
            _ => return Ok(()),
        };
        let Some(call_id) = text(call, "call_id").filter(|id| !id.is_empty()) else { return Ok(()) };
        // Invalid calls are not proof of a pending question.
        let Some(arguments) = json_or_value(call.get("arguments")) else { return Ok(()) };
        let count = arguments.get("questions").and_then(Value::as_array).map_or(0, Vec::len) as u64;
        if count > 0 && !self.0.contains_key(call_id) {
            self.0.insert(call_id.to_owned(), Question { is_async, at_ms, remaining: (0..count).collect() });
        }
        Ok(())
    }

    fn close(&mut self, output: &Value) {
        let Some(call_id) = text(output, "call_id") else { return };
        let Some(question) = self.0.get(call_id) else { return };
        let result = json_or_value(output.get("output"));
        let accepted = result.is_some_and(|result| {
            result.get("accepted") == Some(&Value::Bool(true)) && truthy(&result, "error").is_none()
        });
        // An async call is accepted at once, and its answer comes in a later user message.
        if !question.is_async || !accepted {
            self.0.shift_remove(call_id);
        }
    }

    fn apply_user_message(&mut self, payload: &Value) -> Result<bool, NoPrimitive> {
        let message = payload_text(payload)?;
        let replies = reply_bodies(&message);
        if replies.is_empty() {
            let is_human = !is_internal_goal(payload, &message) && has_human_text(&message);
            if is_human {
                self.0.clear();
            }
            return Ok(is_human);
        }
        for reply in replies {
            if let Ok(Value::Array(answers)) = js::parse(reply) {
                self.apply_answers(&answers);
            }
        }
        Ok(false)
    }

    /// A damaged answer ends its list, and the answers before it stay.
    fn apply_answers(&mut self, answers: &[Value]) {
        for answer in answers {
            let item = answer.get("questionItemId").and_then(|id| js::try_string_of(id).ok());
            let parts = match item.and_then(|id| js::parse(&id).ok()) {
                Some(Value::Array(parts)) => parts,
                // The baseline takes the first three characters of a text, which name no question.
                Some(Value::String(_)) => continue,
                _ => return,
            };
            if parts.first().and_then(Value::as_str) != Some("request_user_input_async") {
                continue;
            }
            let Some(call_id) = parts.get(1).and_then(Value::as_str) else { continue };
            let Some(question) = self.0.get_mut(call_id).filter(|question| question.is_async) else { continue };
            let Some(index) = parts.get(2).and_then(Value::as_f64).filter(|index| index.fract() == 0.0) else {
                continue;
            };
            if index >= 0.0 {
                question.remaining.shift_remove(&(index as u64));
            }
            if question.remaining.is_empty() {
                self.0.shift_remove(call_id);
            }
        }
    }
}

/// `typeof value === 'string' ? JSON.parse(value) : value`, and `None` for a text that is no JSON or a missing value.
fn json_or_value(value: Option<&Value>) -> Option<Cow<'_, Value>> {
    match value? {
        Value::String(text) => js::parse(text).ok().map(Cow::Owned),
        value => Some(Cow::Borrowed(value)),
    }
}

fn payload_text(payload: &Value) -> Result<Cow<'_, str>, NoPrimitive> {
    if let Some(text) = ["message", "text", "content"].into_iter().find_map(|key| text(payload, key)) {
        return Ok(Cow::Borrowed(text));
    }
    let Some(items) = payload.get("content").and_then(Value::as_array) else { return Ok(Cow::Borrowed("")) };
    let texts = items.iter().map(|item| match item {
        Value::String(text) => Ok(Cow::Borrowed(text.as_str())),
        item => truthy(item, "text").map_or(Ok(Cow::Borrowed("")), js::try_string_of),
    });
    Ok(Cow::Owned(texts.collect::<Result<Vec<_>, _>>()?.join("\n")))
}

/// The answers of the phone or the app to async questions.
fn reply_bodies(message: &str) -> Vec<&str> {
    let mut bodies = Vec::new();
    let mut rest = message;
    while let Some((_, reply)) = rest.split_once("<send_user_message_question_reply>") {
        let Some((body, after)) = reply.split_once("</send_user_message_question_reply>") else { break };
        bodies.push(body);
        rest = after;
    }
    bodies
}

/// White space of a JavaScript pattern, in and outside a class.
macro_rules! pattern {
    ($($part:expr),+ $(,)?) => {
        LazyLock::new(|| {
            let text = [$($part),+].concat().replace("<s>", r"[\s\u{feff}--\u{85}]");
            Regex::new(&text).expect("a constant pattern")
        })
    };
}

/// A message that Codex writes itself to go on with a goal.
fn is_internal_goal(payload: &Value, message: &str) -> bool {
    static CONTEXT: LazyLock<Regex> = pattern!(r"^<s>*<codex_internal_context(?-u:\b)");
    let kinds =
        payload.get("internal_chat_message_metadata_passthrough").and_then(|data| data.get("content_item_kinds"));
    let is_internal = |kind: &Value| {
        matches!(kind.as_str(), Some("goal.internal_context" | "additional_content.codex_apps_open_page"))
    };
    kinds.and_then(Value::as_array).is_some_and(|kinds| !kinds.is_empty() && kinds.iter().all(is_internal))
        || CONTEXT.is_match(message)
}

/// The message has more than the context that the app adds: a text, an image, or a file.
fn has_human_text(message: &str) -> bool {
    static IMAGE: LazyLock<Regex> = pattern!(r"(?i-u:<image\b)");
    let message = without_context_blocks(message);
    IMAGE.is_match(&message) || !js::trim(&without_scaffold(&message)).is_empty() || has_local_artifact(&message)
}

fn without_context_blocks(message: &str) -> Cow<'_, str> {
    static BLOCK: LazyLock<Regex> = pattern!(
        r"(?i-u:<(codex_internal_context|environment_context|turn_context|user_instructions|instructions|system-reminder",
        r"|external_codex_apps_open_page)\b)[^>]*>",
    );
    if !BLOCK.is_match(message) {
        return Cow::Borrowed(message);
    }
    // The end tag can have other letter cases than the start tag.
    let lower = message.to_ascii_lowercase();
    let mut result = String::with_capacity(message.len());
    let (mut copied, mut from) = (0, 0);
    while let Some(block) = BLOCK.captures_at(&lower, from) {
        let whole = block.get_match();
        let end_tag = format!("</{}>", &block[1]);
        match lower[whole.end()..].find(&end_tag) {
            Some(length) => {
                result.push_str(&message[copied..whole.start()]);
                copied = whole.end() + length + end_tag.len();
                from = copied;
            }
            None => from = whole.start() + 1,
        }
    }
    result.push_str(&message[copied..]);
    Cow::Owned(result)
}

const LINE_BREAKS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];

/// The message without the headings that the app writes for attached files. The baseline also removes `<image>` tags here, but a message with
/// one never comes to this place.
fn without_scaffold(message: &str) -> String {
    static IMAGE_END: LazyLock<Regex> = pattern!(r"(?i-u:</image>)");
    static FILES: LazyLock<Regex> = pattern!(r"^#<s>+(?i-u:Files mentioned by the user:)");
    static REQUEST: LazyLock<Regex> = pattern!(r"^##<s>+(?i-u:My request for Codex:)");
    static FILE: LazyLock<Regex> = pattern!(
        r"^##<s>+[^:\n#]+?\.[A-Za-z0-9]{1,12}<s>*:<s>*(?:(?i-u:file)://|~/|/|[A-Za-z]:[\\/])",
        r"[^\n\r\u{2028}\u{2029}]*",
    );
    let text = IMAGE_END.replace_all(message, " ");
    let text = replace_headings(&text, |line| end_of_blank_line(line, FILES.find(line)?.end()));
    let text = replace_headings(&text, |line| FILE.find(line).map(|heading| heading.end()));
    replace_headings(&text, |line| end_of_blank_line(line, REQUEST.find(line)?.end()))
}

/// Puts a space in place of each heading: `length` gives the length of the heading at the start of a text, which begins at a line start.
fn replace_headings(text: &str, length: impl Fn(&str) -> Option<usize>) -> String {
    let mut result = String::with_capacity(text.len());
    let (mut copied, mut line) = (0, 0);
    loop {
        let heading = Some(&text[line..]).filter(|rest| rest.starts_with('#')).and_then(&length);
        if let Some(length) = heading {
            result.push_str(&text[copied..line]);
            result.push(' ');
            copied = line + length;
        }
        let from = line.max(copied);
        let Some((index, end)) = text[from..].match_indices(LINE_BREAKS).next() else { break };
        line = from + index + end.len();
    }
    result.push_str(&text[copied..]);
    result
}

/// `\s*$` of a multi-line pattern after `from`: the white space to the last line end in it. `None` when another character comes first.
fn end_of_blank_line(text: &str, from: usize) -> Option<usize> {
    let rest = &text[from..];
    let space = rest.len() - rest.trim_start_matches(js::is_white_space).len();
    if space == rest.len() { Some(text.len()) } else { Some(from + rest[..space].rfind(LINE_BREAKS)?) }
}

const ARTIFACT_EXTENSIONS: &str = "avif|bmp|gif|heic|jpeg|jpg|png|svg|tif|tiff|webp|html|htm|md|markdown|mdx|pdf|\
    doc|docx|pages|rtf|csv|numbers|xls|xlsx|key|ppt|pptx|mp4|mov|m4v|avi|mkv|webm|aac|aiff|flac|m4a|mp3|wav|\
    zip|gz|rar|tar|tgz|7z|txt|log|css|go|java|js|json|jsx|mjs|py|rs|sh|ts|tsx|xml|yaml|yml";

/// The message names a file of this PC: as a heading of the app, or as a path. The baseline also looks for `<image path="...">`, but a message
/// with an image never comes to this place.
fn has_local_artifact(message: &str) -> bool {
    static HEADING: LazyLock<Regex> = pattern!(
        r"##<s>+([^:\n#]+?\.[A-Za-z0-9]{1,12})<s>*:<s>*((?:file://|~/|/|[A-Za-z]:[\\/])[^#\n\r]*?)",
        r"(?:<s>+##<s>|<s>+#<s>|\n|$)",
    );
    static PATH: LazyLock<Regex> = pattern!(
        r#"(?:^|[<s>(\["'`:：])((?:(?i-u:file)://|~/|/|[A-Za-z]:[\\/])[^"'`<>\n\r]*?\.(?i-u:"#,
        ARTIFACT_EXTENSIONS,
        r#"))(?:$|[<s>)"'`<>，。；,;!?])"#,
    );
    // The baseline looks ahead at the text after a path, so the next search starts directly after the path.
    let mut from = 0;
    while let Some(heading) = HEADING.captures_at(message, from) {
        let (Some(name), Some(target)) = (heading.get(1), heading.get(2)) else { break };
        if is_artifact(name.as_str(), target.as_str()) {
            return true;
        }
        from = target.end();
    }
    from = 0;
    while let Some(target) = PATH.captures_at(message, from).and_then(|found| found.get(1)) {
        if is_artifact("", target.as_str()) {
            return true;
        }
        from = target.end();
    }
    false
}

/// The path is a local one, and it or the name has a file extension.
fn is_artifact(name: &str, target: &str) -> bool {
    let target = local_artifact_path(target);
    !target.is_empty() && (has_file_name(name) || has_file_name(&target))
}

/// A path without quotes, end marks, and URL encoding.
fn clean_artifact_target(value: &str) -> String {
    let text = js::trim(value).trim_start_matches(['"', '\'', '(', '<']).trim_end_matches([
        '>', '"', '\'', ')', ']', ',', '.', ';', '!', '?', '，', '。', '；', '！', '）', '】', '》',
    ]);
    js::trim(&uri::decode_component(text).unwrap_or_else(|| text.to_owned())).to_owned()
}

/// `file://` as a path, with slashes, and without a query.
fn plain_path(cleaned: &str) -> String {
    let path = match cleaned.strip_prefix("file:/") {
        Some(rest) => format!("/{}", rest.trim_start_matches('/')),
        None => cleaned.to_owned(),
    };
    let path = path.replace('\\', "/");
    path.split(['?', '#']).next().unwrap_or_default().to_owned()
}

fn local_artifact_path(value: &str) -> String {
    let cleaned = clean_artifact_target(value);
    let path = plain_path(&cleaned);
    let is_drive = matches!(path.as_bytes(), [letter, b':', b'/', ..] if letter.is_ascii_alphabetic());
    let is_local = path.starts_with("~/") || path.starts_with('/') || is_drive;
    if is_local && !cleaned.starts_with("//") { path } else { String::new() }
}

fn has_file_name(value: &str) -> bool {
    let path = plain_path(&clean_artifact_target(value));
    let name = clean_artifact_target(path::posix::basename(&path));
    let name = name.split(['?', '#']).next().unwrap_or_default();
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        (1..=12).contains(&extension.len()) && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

/// Entries that are not activity. The app writes `thread_settings_applied` when a chat opens, with no turn, and Codex moves
/// threads.updated_at with it. The meta and context records are also not a turn: a turn has its own start and end entries.
fn is_no_turn_entry(entry: &Value) -> bool {
    matches!(text(entry, "type"), Some("thread_settings_applied" | "session_meta" | "turn_context"))
}

/// The state of the parse of a whole text, one line at a time.
#[derive(Default)]
pub(super) struct SignalParser {
    signals: RolloutSignals,
    questions: Questions,
    /// An entry ended every earlier question.
    pub question_history_complete: bool,
}

impl SignalParser {
    /// A value that makes the baseline throw stops the parse of the whole text.
    pub fn line(&mut self, line: &str) -> Result<(), NoPrimitive> {
        let Ok(event) = js::parse(line) else { return Ok(()) };
        let Some(payload) = payload_of(&event) else { return Ok(()) };
        let at_ms = event_time_ms(&event)?;
        let signals = &mut self.signals;
        if at_ms != 0.0 && !is_no_turn_entry(&event) && !is_no_turn_entry(payload) {
            signals.latest_event_at_ms = Some(signals.latest_event_at_ms.unwrap_or(0.0).max(at_ms));
        }
        signals.lifecycle.apply(payload, at_ms)?;
        self.question_history_complete |= self.questions.apply(payload, at_ms)?;
        match text(payload, "type") {
            Some("agent_message") if text(payload, "phase") == Some("final_answer") => {
                signals.latest_agent_final_at_ms = known(at_ms).or(signals.latest_agent_final_at_ms);
            }
            Some("user_message") => {
                signals.latest_user_message_at_ms = known(at_ms).or(signals.latest_user_message_at_ms);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<RolloutSignals, Unreadable> {
        self.signals.questions = self.questions.signals()?;
        self.signals.lifecycle.finalize(self.signals.latest_event_at_ms);
        Ok(self.signals)
    }
}

/// The signals of a whole log text.
pub fn parse_rollout_signals(jsonl_text: &str) -> Result<RolloutSignals, Unreadable> {
    let mut parser = SignalParser::default();
    jsonl_text.split('\n').try_for_each(|line| parser.line(line))?;
    parser.finish()
}
