//! A row of the board: the JSON fields in the order in which the engine sets them, which is part of the ETag, and the fields that no JSON
//! has (`src/switchboard.mjs`).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::mem;

use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use crate::js::{self, Lossless};
use crate::limits::TITLE_LIMIT;
use crate::thread::Field;

pub(crate) mod v8_sort;

/// The names of the JSON fields of a row, in the order of the engine.
pub mod key {
    macro_rules! keys {
        ($($name:ident = $text:literal;)*) => { $(pub const $name: &str = $text;)* };
    }
    // The build of a row.
    keys! {
        ID = "id";
        EXTERNAL_ID = "externalId";
        SOURCE_ID = "sourceId";
        SOURCE_LABEL = "sourceLabel";
        SOURCE_NAME = "sourceName";
        SOURCE_NUMBER = "sourceNumber";
        SOURCE_COUNT = "sourceCount";
        SOURCE_COLOR = "sourceColor";
        SOURCE_SHOW_MARKER = "sourceShowMarker";
        PROVIDER = "provider";
        PROVIDER_LABEL = "providerLabel";
        SURFACE = "surface";
        MACHINE_ID = "machineId";
        MACHINE_NAME = "machineName";
        REMOTE = "remote";
        GLOBAL_ID = "globalId";
        REMOTE_CACHE = "remoteCache";
        TITLE = "title";
        MODEL = "model";
        EFFORT = "effort";
        CWD = "cwd";
        PROJECT_NAME = "projectName";
        ARCHIVED = "archived";
        UPDATED_AT_MS = "updatedAtMs";
        SUBAGENT_COUNT = "subagentCount";
        BACKGROUND_COMMANDS = "backgroundCommands";
        BACKGROUND_AGENTS = "backgroundAgents";
        STATE = "state";
        REASON = "reason";
        PROCESS_ENDED = "processEnded";
        WORKING_SINCE_MS = "workingSinceMs";
        NATIVE_UNREAD = "nativeUnread";
        READ_STATUS = "readStatus";
        QUESTION_PENDING = "questionPending";
        ACTION_REQUIRED = "actionRequired";
        LAST_OUTCOME = "lastOutcome";
        FAILED_AT_MS = "failedAtMs";
        COMPLETION_AT_MS = "completionAtMs";
        CAN_OPEN = "canOpen";
        CAN_FOCUS = "canFocus";
        QUESTION_UNAVAILABLE = "questionUnavailable";
        OPENS_IN_KITTY = "opensInKitty";
        OPENS_IN_RUNE = "opensInRune";
        IN_TERMINAL = "inTerminal";
        IN_RUNE = "inRune";
        OPEN_CHOICE = "openChoice";
        APP_DEEP_LINK = "appDeepLink";
        LIMIT_RESETS_AT_MS = "limitResetsAtMs";
        CHAT = "chat";
    }
    // Each scan of the engine, and the replies of the server.
    keys! {
        CAN_RESUME = "canResume";
        CAN_WAKE = "canWake";
        REFERENCE = "reference";
        REFERENCE_UNAVAILABLE = "referenceUnavailable";
        COMPACT_REFERENCE = "compactReference";
        REFERENCE_SCOPE = "referenceScope";
        SESSION_REFERENCE = "sessionReference";
        CAN_MESSAGE = "canMessage";
        CAN_ATTACH = "canAttach";
        MESSAGE_REASON = "messageReason";
        QUESTION_TEXT = "questionText";
        QUESTION = "question";
        APPROVAL = "approval";
        UNDELIVERED = "undelivered";
    }
    // The tracker of read, pinned, and muted rows.
    keys! {
        DISCARD_RESULT = "discardResult";
        PIN_INDEX = "pinIndex";
        PINNED = "pinned";
        MANUAL_UNREAD = "manualUnread";
        QUESTION_ATTENTION = "questionAttention";
        ACTION_ATTENTION = "actionAttention";
        NATIVE_ATTENTION = "nativeAttention";
        FAILED_ATTENTION = "failedAttention";
        COMPLETION_ATTENTION = "completionAttention";
        RETAINED_UNREAD = "retainedUnread";
        RETAINED_UNREAD_SOURCE = "retainedUnreadSource";
        DRAWER = "drawer";
        DRAWER_UNTIL_MS = "drawerUntilMs";
        MUTED = "muted";
        MUTED_UNTIL_MS = "mutedUntilMs";
        MUTED_AT_MS = "mutedAtMs";
        UNREAD = "unread";
        PENDING = "pending";
        PENDING_SOURCE = "pendingSource";
        ALERT = "alert";
    }
    // Only in the export to group members.
    keys! {
        QUESTION_AT_MS = "questionAtMs";
        ACTION_AT_MS = "actionAtMs";
        PHONE_REQUEST = "phoneRequest";
        PHONE_QUESTION = "phoneQuestion";
    }
}

/// `clone` is the copy of the row cache (`{ ...row }` with `hiddenFields(row)`). `spread` is a plain `{ ...row }`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub fields: Map<String, Value>,
    pub hidden: RowHidden,
}

/// The Symbols and the non-enumerable properties of a row. No JSON has them.
///
/// Two copies exist. The object spread `{ ...row }` takes only enumerable Symbols: `terminal_pid`, `member_files`, and `offline_member`.
/// The copy of the row cache (`hiddenFields`) takes every Symbol, so `clone` takes every member. The row cache makes its copy before
/// the engine sets `can_message`, `message_reason`, and `member_requests`, so a kept row never has these.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowHidden {
    // Enumerable: the spread takes them too.
    /// `TERMINAL_PID`: the OpenCode TUI that shows this session. See `Thread::terminal_pid`.
    pub terminal_pid: Field<u32>,
    /// `MEMBER_FILES`: the member takes phone files. Only member rows.
    pub member_files: bool,
    /// `OFFLINE_MEMBER`: the row is Unknown only because its machine is offline, so the tracker and the sounds keep their last values.
    pub offline_member: bool,

    // Not enumerable: the spread drops them, the row cache keeps them.
    /// `QUESTION_AT`: the time of the latest question, or 0. Member rows have it too.
    pub question_at_ms: f64,
    /// `ACTION_AT`: the time of the permission request alone, or 0. The engine moves it for a held phone approval. Member rows have it too.
    pub action_at_ms: f64,
    /// `QUESTION_TEXT`: only while the phone text switch is on, and only `/api/dashboard?text=1` sends it.
    pub question_text: Option<String>,
    /// `DISCARD_TASK`: what a discard of the result stands for.
    pub discard_task: Option<DiscardTask>,
    /// `SOURCE_DIR`: the session store of the source.
    pub source_dir: Option<String>,
    /// `SHARED_CLI`: more than one source lists this CLI session, with no single source of origin.
    pub shared_cli: bool,
    /// `CLI_SESSION_IDS`: a local Claude row that is not from the claude.ai cache has a list, which can be empty.
    pub cli_session_ids: Option<Vec<String>>,
    /// `WAKE_LAUNCH`: a local Claude Desktop Code row.
    pub wake_launch: Option<WakeLaunch>,
    /// `AGY_TRANSCRIPT_PATH`, `PI_SESSION_FILE`, `MCODE_HISTORY_FILE`: the chat file of a local row.
    pub agy_transcript_path: Option<String>,
    pub pi_session_file: Option<String>,
    pub mcode_history_file: Option<String>,
    /// `PI_LIVE`: a Pi process has this session open.
    pub pi_live: bool,
    /// `NEXT_STEP`: the open next-step card, as it goes to the phone. The engine sets its `live` and `unavailable` at each scan, so a thread that
    /// has a card now gets a new row. A kept row can still have an old card: while the phone text switch is off, the thread has none, and the
    /// row cache gives the last row again. A lone surrogate stays in the export to group members (C-13).
    pub next_step: Option<Lossless>,
    /// `REAL_QUESTION`: the session also has a pending question that is not a next-step card, so the card is held.
    pub real_question: bool,
    /// `QUESTION_SESSIONS`, `APPROVAL_SESSIONS`, `QUESTION_WAIT_SESSIONS`: the CLI session IDs with an open question, an open permission
    /// dialog, and a live question wait. An absent list and an empty one are the same.
    pub question_sessions: Vec<String>,
    pub approval_sessions: Vec<String>,
    pub question_wait_sessions: Vec<String>,
    /// `OPENCODE_APPROVAL_SESSIONS`, `OPENCODE_QUESTION_SESSIONS`: the session ID, when ASB Bridge counts an open request.
    pub opencode_approval_sessions: Vec<String>,
    pub opencode_question_sessions: Vec<String>,
    /// `MEMBER_BOARD_CHAT`, `MEMBER_PHONE_CHAT`, `MEMBER_PHONE_MESSAGE`: what the machine of a member row lets the boards and phones do.
    pub member_board_chat: bool,
    pub member_phone_chat: bool,
    pub member_phone_message: bool,
    /// `CLAUDE_QUESTION` of a member row: its open requests. A local row has a getter that reads the store of open requests at each use, so
    /// for a local row ask that store. The labels keep a lone surrogate: the answer of a phone must have the same label (C-13).
    pub member_requests: Vec<Lossless>,
    /// `canMessage` and `messageReason` while no phone can send messages: not enumerable then, but the group export reads them. They are
    /// no Symbols, so `hiddenFields` does not copy them. Read them with `Row::can_message` and `Row::message_reason`.
    pub can_message: Option<bool>,
    pub message_reason: Option<String>,
}

/// The task that a discard of the row's result ends (`DISCARD_TASK`). Times in Unix milliseconds, 0 for none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscardTask {
    pub at_ms: f64,
    /// `failed`, `task_complete`, another end kind, or empty.
    pub kind: String,
    pub root_start_ms: f64,
    pub root_end_ms: f64,
}

/// How the app started the session (`WAKE_LAUNCH`), for a wake.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WakeLaunch {
    pub permission_mode: String,
    pub model: String,
}

impl Row {
    /// The text of a field; empty when it is absent or no text.
    pub fn text(&self, key: &str) -> &str {
        self.fields.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    /// The number of a field; 0 when it is absent or no number.
    pub fn ms(&self, key: &str) -> f64 {
        self.fields.get(key).and_then(Value::as_f64).unwrap_or_default()
    }

    /// `row[key] === true`
    pub fn flag(&self, key: &str) -> bool {
        self.fields.get(key) == Some(&Value::Bool(true))
    }

    /// A new field goes to the end, and an old one keeps its place, as in JavaScript.
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.fields.insert(key.to_owned(), value.into());
    }

    /// `set` for a number that JavaScript calculated: a whole number has no `.0`, and NaN is `null`.
    pub fn set_ms(&mut self, key: &str, value: f64) {
        self.set(key, js::number(value));
    }

    /// `delete row[key]`. The other fields keep their order (`Map::remove` would not keep it).
    pub fn remove(&mut self, key: &str) {
        self.fields.shift_remove(key);
    }

    /// `{ ...row }`
    pub fn spread(&self) -> Self {
        let RowHidden { terminal_pid, member_files, offline_member, .. } = self.hidden;
        Self {
            fields: self.fields.clone(),
            hidden: RowHidden { terminal_pid, member_files, offline_member, ..RowHidden::default() },
        }
    }

    /// `row.canMessage`, also when it is not in the JSON.
    pub fn can_message(&self) -> Option<bool> {
        self.fields.get(key::CAN_MESSAGE).and_then(Value::as_bool).or(self.hidden.can_message)
    }

    /// `row.messageReason`, also when it is not in the JSON.
    pub fn message_reason(&self) -> Option<&str> {
        self.fields.get(key::MESSAGE_REASON).and_then(Value::as_str).or(self.hidden.message_reason.as_deref())
    }

    /// Defines both fields on a row that has none of them; without a `reason` the row can take a message. `in_json` is the
    /// `enumerable` of the baseline.
    pub fn define_message_state(&mut self, reason: Option<&str>, in_json: bool) {
        if in_json {
            self.set(key::CAN_MESSAGE, reason.is_none());
            if let Some(reason) = reason {
                self.set(key::MESSAGE_REASON, reason);
            }
        } else {
            self.hidden.can_message = Some(reason.is_none());
            self.hidden.message_reason = reason.map(str::to_owned);
        }
    }

    /// Deletes `canMessage`, `canAttach`, and `messageReason`.
    pub fn clear_message_state(&mut self) {
        for key in [key::CAN_MESSAGE, key::CAN_ATTACH, key::MESSAGE_REASON] {
            self.remove(key);
        }
        self.hidden.can_message = None;
        self.hidden.message_reason = None;
    }
}

impl Serialize for Row {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.fields.serialize(serializer)
    }
}

/// `rows.sort(byRowTime)`: newest sent row time first, then the row ID. Two scans with the same sent values give the same order.
pub fn sort_by_row_time(rows: &mut [Row]) {
    if !rows.iter().any(|row| updated_at_ms(row).is_nan()) {
        return rows.sort_by(by_row_time);
    }
    // A member of another program can send a row with no time. Such a row compares only by its ID, which is no total order, and the sort of
    // std can panic then.
    let order = v8_sort::sorted_order(rows.len(), &|a, b| by_row_time(&rows[a], &rows[b]).is_lt());
    let mut sorted: Vec<Row> = order.into_iter().map(|index| mem::take(&mut rows[index])).collect();
    rows.swap_with_slice(&mut sorted);
}

fn by_row_time(a: &Row, b: &Row) -> Ordering {
    let difference = updated_at_ms(b) - updated_at_ms(a);
    let by_time = difference.partial_cmp(&0.0).unwrap_or(Ordering::Equal);
    by_time.then_with(|| js::utf16_compare(a.text(key::ID), b.text(key::ID)))
}

/// `Number(row.updatedAtMs)`: NaN when the row has no time.
fn updated_at_ms(row: &Row) -> f64 {
    row.fields.get(key::UPDATED_AT_MS).map_or(f64::NAN, js::number_of)
}

/// A stored title can hold a whole prompt; a row and its tooltip show only the start.
pub fn cap_title(title: &str) -> Cow<'_, str> {
    if title.chars().nth(TITLE_LIMIT).is_none() {
        return title.into();
    }
    title.chars().take(TITLE_LIMIT - 1).chain(['…']).collect::<String>().into()
}

/// The model of a session for its row: 1 to 64 code points after the control characters are gone, else empty (the row has no such field).
pub fn row_model_value(value: &str) -> String {
    let text: String = value.chars().filter(|char| !char.is_control()).collect();
    if (1..=64).contains(&text.chars().count()) { text } else { String::new() }
}

/// The effort of a session for its row: `^[a-z][a-z0-9-]*$` with at most 16 characters, else empty.
pub fn row_effort_value(value: &str) -> &str {
    let valid = value.len() <= 16
        && value.starts_with(|char: char| char.is_ascii_lowercase())
        && value.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'));
    if valid { value } else { "" }
}

/// The short host name, safe for a card label.
pub fn local_machine_name(host_name: &str) -> String {
    let short = host_name.split('.').next().unwrap_or_default();
    let name: String =
        short.chars().filter(|char| char.is_ascii_alphanumeric() || matches!(char, '_' | '-')).take(32).collect();
    if name.is_empty() { "This PC".to_owned() } else { name }
}

/// Which bridges are installed, for `phone_message_source`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BridgeCoverage {
    pub opencode: bool,
    pub codex: bool,
    pub agy: bool,
    pub pi: bool,
}

/// This PC can take a phone message with no member: a Desktop source is enabled, or a source whose Bridge is installed.
/// `enabled_providers` has the provider of each enabled source.
pub fn phone_message_source<'a>(
    enabled_providers: impl IntoIterator<Item = &'a str>,
    installed: BridgeCoverage,
) -> bool {
    enabled_providers.into_iter().any(|provider| match provider {
        "claude-desktop-code" => true,
        "opencode" => installed.opencode,
        "codex" => installed.codex,
        // An agy-only PC needs the installed agy Bridge bundle, and a Pi-only PC the installed ASB Pi extension.
        "antigravity" => installed.agy,
        "pi" => installed.pi,
        _ => false,
    })
}
