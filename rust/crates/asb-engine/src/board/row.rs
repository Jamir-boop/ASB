//! The row of one session (the inner part of `buildSwitchboardDashboard`).

use asb_core::claude::question::{NextStep, is_claude_question_tool};
use asb_core::claude::remote::claude_remote_deep_link;
use asb_core::opencode_app::open_code_rune_link;
use asb_core::path;
use asb_core::references::is_uuid;
use asb_core::row::{DiscardTask, Row, WakeLaunch, cap_title, key, row_effort_value, row_model_value};
use asb_core::thread::{PendingTool, Thread};
use asb_core::uri::encode_component;
use serde_json::{Map, Value};

use super::BuildOptions;
use crate::status::{
    CLAUDE, REMOTE_CACHE, RowStatus, WINDOW_MS, completed_at, is_codex, is_no_completion, is_pending_tool_stale,
    is_stopped_kind, max_of, or, switchboard_status, time,
};

/// The times at which the rules of one row can change with no input change: the six-hour windows, the child end grace, the approval check, the
/// next Monitor deadline, and the limit reset. The next status check of the board is the earliest of all rows.
pub(super) type StatusTimes = [f64; 11];

fn status_times(thread: &Thread, limit_resets_at_ms: f64) -> StatusTimes {
    let when = |condition: bool, at_ms: f64| if condition { at_ms } else { 0.0 };
    let is_running = thread.lifecycle_running == Some(true);
    let has_no_task_state = thread.provider == CLAUDE && thread.lifecycle_running.is_none();
    let window_end = |at_ms: f64| time(at_ms) + WINDOW_MS + 1.0;
    let after = |at_ms: f64| time(at_ms) + 1.0;
    [
        window_end(thread.latest_blocking_question_at_ms),
        window_end(thread.group_status_activity_at_ms),
        window_end(thread.pending_tool_at_ms),
        window_end(when(thread.source == REMOTE_CACHE, thread.remote_observed_at_ms)),
        window_end(when(is_running, thread.agent_activity_at_ms.unwrap_or(thread.latest_lifecycle_at_ms))),
        window_end(when(has_no_task_state, thread.transcript_activity_at_ms)),
        after(thread.child_end_grace_at_ms),
        after(thread.approval_check_at_ms),
        after(thread.cli_process_check_at_ms),
        after(thread.background_check_at_ms),
        limit_resets_at_ms,
    ]
}

/// The first text that is not empty.
fn first(texts: [&str; 2]) -> &str {
    texts.into_iter().find(|text| !text.is_empty()).unwrap_or_default()
}

/// How a row opens.
#[derive(Default)]
struct Opening {
    /// The link of the app that made the session, also for a row that only shows.
    app_deep_link: String,
    /// A CLI session shows as a card but never opens from ASB by its link. Nor does a session on another machine.
    view_only: bool,
    /// A live agy, Pi, or mcode session opens by a focus of its terminal window.
    focusable: bool,
    /// A local OpenCode session that can open in a new kitty window.
    kitty_row: bool,
    in_kitty: bool,
    in_rune: bool,
}

/// `^ses_[A-Za-z0-9]{1,64}$`
fn is_open_code_id(id: &str) -> bool {
    id.strip_prefix("ses_")
        .is_some_and(|id| (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

impl Opening {
    fn of(thread: &Thread, external_id: &str, is_cli: bool, options: &BuildOptions) -> Self {
        let is_local_id = |id: &str| id.strip_prefix("local_").is_some_and(is_uuid);
        let app_deep_link = if is_codex(thread) {
            if is_uuid(external_id) { format!("codex://threads/{external_id}") } else { String::new() }
        } else if thread.provider != CLAUDE {
            String::new()
        } else if is_local_id(&thread.external_id) {
            format!("claude://code/continue?session={}", encode_component(&thread.external_id))
        } else if thread.source == REMOTE_CACHE {
            claude_remote_deep_link(&thread.external_id)
        } else {
            String::new()
        };
        let is_open_code = thread.provider == "opencode";
        let kitty_row = is_open_code
            && options.has_open_code_programs
            && !thread.remote
            && !thread.archived
            && is_open_code_id(&thread.external_id)
            && path::is_absolute(&thread.cwd);
        // The OpenCode app or Rune, for a session ID that makes a link. It can also be an archived row.
        let rune_row = is_open_code
            && !thread.remote
            && options.rune_scheme.is_some_and(|scheme| open_code_rune_link(scheme, &thread.external_id).is_some());
        // A session that runs in a terminal now focuses its kitty window. Every other local row opens in the OpenCode app (or Rune) when a handler
        // exists, and a new kitty window only when no app can open it.
        let in_kitty = kitty_row && (thread.in_terminal || !rune_row);
        Self {
            app_deep_link,
            view_only: is_cli || thread.remote,
            focusable: matches!(&*thread.provider, "antigravity" | "pi" | "mcode")
                && thread.can_focus
                && !thread.remote,
            kitty_row,
            in_kitty,
            in_rune: rune_row && !in_kitty,
        }
    }

    fn can_open(&self, thread: &Thread) -> bool {
        self.focusable
            || self.in_kitty
            || self.in_rune
            || (!self.view_only && !self.app_deep_link.is_empty() && thread.source_can_open != Some(false))
    }
}

fn provider_label(thread: &Thread, is_cli: bool) -> &'static str {
    match &*thread.provider {
        _ if is_codex(thread) => {
            if is_cli {
                "Codex CLI"
            } else {
                "Codex"
            }
        }
        "opencode" => "OpenCode",
        "antigravity" => "Antigravity CLI",
        "pi" => "Pi",
        "mcode" => "MiniMax Code",
        _ if is_cli => "Claude Code CLI",
        _ => "Claude Desktop Code",
    }
}

fn project_name(thread: &Thread) -> &str {
    if !thread.cwd.is_empty() {
        return first([path::basename(&thread.cwd), &thread.cwd]);
    }
    first([if thread.source == REMOTE_CACHE { &thread.project_name } else { "" }, "No project"])
}

/// Codex names the sources of its terminal tasks; `insights` also treats `terminal` and `tui` as CLI.
fn is_cli(thread: &Thread) -> bool {
    if is_codex(thread) {
        ["cli", "exec", "terminal", "tui"].contains(&&*thread.source.to_lowercase())
    } else {
        thread.surface == "cli"
    }
}

/// Writes the fields of a row in their order.
struct Fields(Row);

impl Fields {
    fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.0.set(key, value);
    }

    /// `...(condition ? { [key]: true } : {})`
    fn flag(&mut self, key: &str, is_set: bool) {
        if is_set {
            self.set(key, true);
        }
    }

    /// A field that is absent, never empty, when the source does not know it.
    fn text(&mut self, key: &str, text: &str) {
        if !text.is_empty() {
            self.set(key, text);
        }
    }

    fn count(&mut self, key: &str, count: u32) {
        if count > 0 {
            self.set(key, count);
        }
    }
}

/// The result of the last turn of an idle row.
fn last_outcome(thread: &Thread, status: &RowStatus) -> &'static str {
    if status.state != "idle" {
        ""
    } else if is_stopped_kind(&thread.latest_lifecycle_kind) {
        "stopped"
    } else if thread.limit_stopped_at_ms > 0.0 || thread.limit_resets_at_ms > 0.0 {
        "limit"
    } else if thread.latest_lifecycle_kind == "failed" {
        "failed"
    } else {
        ""
    }
}

/// The time at which the turn of a row that works began, or 0.
fn working_since(thread: &Thread, status: &RowStatus) -> f64 {
    let started_at_ms = match thread.lifecycle_running {
        Some(true) => thread.agent_started_at_ms,
        _ if thread.provider == CLAUDE => thread.latest_user_message_at_ms,
        _ => 0.0,
    };
    if status.state == "working" && started_at_ms.is_finite() { started_at_ms.max(0.0) } else { 0.0 }
}

fn is_ask(tool: &PendingTool) -> bool {
    tool.tool == "AskUserQuestion"
}

/// The task that a discard of the result of this row ends.
fn discard_task(
    thread: &Thread,
    status: &RowStatus,
    outcome: &str,
    failed_at_ms: f64,
    completion_at_ms: f64,
) -> DiscardTask {
    let root_start_ms = time(or(thread.latest_task_started_at_ms, thread.agent_started_at_ms));
    if status.process_ended {
        return DiscardTask {
            at_ms: failed_at_ms,
            kind: "failed".to_owned(),
            root_start_ms,
            root_end_ms: failed_at_ms,
        };
    }
    let has_ended = thread.lifecycle_running == Some(false);
    let ended_at_ms = or(thread.latest_task_ended_at_ms, if has_ended { thread.latest_lifecycle_at_ms } else { 0.0 });
    let kind = || {
        let ended_kind = if has_ended { &*thread.latest_lifecycle_kind } else { "" };
        let of_result = if time(failed_at_ms) != 0.0 {
            "failed"
        } else if time(completion_at_ms) != 0.0 {
            "task_complete"
        } else {
            ""
        };
        first([&thread.latest_task_end_kind, first([ended_kind, of_result])]).to_owned()
    };
    DiscardTask {
        at_ms: thread
            .group_task_ended_at_ms
            .unwrap_or_else(|| time(or(or(ended_at_ms, completion_at_ms), failed_at_ms))),
        kind: if outcome == "limit" {
            "failed".to_owned()
        } else {
            thread.group_task_end_kind.clone().unwrap_or_else(kind)
        },
        root_start_ms,
        root_end_ms: time(ended_at_ms),
    }
}

/// A row with what the build needs of it.
pub(super) struct NewRow {
    pub row: Row,
    pub status_times: StatusTimes,
    /// The time of the row for the order of the list. The JSON has `null` for a time that is not finite, from a damaged OpenCode database.
    pub at_ms: f64,
}

/// The row of a thread. `first_working` gives the row time of the first scan in which the row was Working, and keeps `updated_at_ms` for it.
pub(super) fn build_row(
    thread: &Thread,
    next_step: Option<&NextStep>,
    options: &BuildOptions,
    first_working: impl FnOnce(f64) -> f64,
) -> NewRow {
    let now_ms = options.now_ms;
    let external_id = first([&thread.external_id, &thread.id]);
    let (is_codex, is_cli) = (is_codex(thread), is_cli(thread));
    let is_remote_cache = thread.source == REMOTE_CACHE;
    let opening = Opening::of(thread, external_id, is_cli, options);
    let status = switchboard_status(thread, now_ms);
    let is_working = status.state == "working";
    let outcome = last_outcome(thread, &status);
    let updated_at_ms = time(or(thread.group_updated_at_ms, thread.updated_at_ms));
    let working_since_ms = working_since(thread, &status);
    let first_working_at_ms = if is_working { first_working(updated_at_ms) } else { 0.0 };

    let mut fields = Fields(Row { fields: Map::with_capacity(52), ..Row::default() });
    fields.set(key::ID, &*thread.id);
    fields.set(key::EXTERNAL_ID, external_id);
    if !thread.source_id.is_empty() {
        fields.set(key::SOURCE_ID, &*thread.source_id);
        fields.set(key::SOURCE_LABEL, &*thread.source_label);
        fields.set(key::SOURCE_NAME, &*thread.source_name);
        fields.set(key::SOURCE_NUMBER, thread.source_number);
        fields.set(key::SOURCE_COUNT, thread.source_count);
        if let Some(color) = thread.source_color.as_deref() {
            fields.set(key::SOURCE_COLOR, color);
        }
        fields.set(key::SOURCE_SHOW_MARKER, thread.source_show_marker);
    }
    fields.set(key::PROVIDER, if is_codex { "codex" } else { &*thread.provider });
    fields.set(key::PROVIDER_LABEL, provider_label(thread, is_cli));
    fields.set(key::SURFACE, if is_cli { "cli" } else { "app" });
    let machine_id = &options.machine.machine_id;
    fields.set(key::MACHINE_ID, &**machine_id);
    fields.set(key::MACHINE_NAME, &*options.machine.name);
    fields.set(key::REMOTE, false);
    fields
        .set(key::GLOBAL_ID, if machine_id.is_empty() { String::new() } else { format!("{machine_id}:{}", thread.id) });
    fields.set(key::REMOTE_CACHE, is_remote_cache);
    fields.set(key::TITLE, cap_title(first([&thread.title, "Untitled session"])));
    // Absent, never empty, when the source does not know them: the phone shows them in the chat bar only.
    fields.text(key::MODEL, &row_model_value(&thread.model));
    fields.text(key::EFFORT, row_effort_value(&thread.reasoning_effort));
    fields.set(key::CWD, &*thread.cwd);
    fields.set(key::PROJECT_NAME, project_name(thread));
    fields.set(key::ARCHIVED, thread.archived);
    // A working row changes its last event time each scan; its turn start keeps the list tag.
    let at_ms = if !is_working {
        updated_at_ms
    } else if working_since_ms > 0.0 {
        working_since_ms
    } else {
        first_working_at_ms
    };
    fields.0.set_ms(key::UPDATED_AT_MS, at_ms);
    fields.set(key::SUBAGENT_COUNT, thread.subagent_count);
    // Counts only, present only when 1 or more: the shell commands and subagents that the session runs in the background now.
    fields.count(key::BACKGROUND_COMMANDS, if is_codex { 0 } else { thread.background_commands });
    fields.count(key::BACKGROUND_AGENTS, thread.background_agents);
    fields.flag(key::MULTI_AGENT_MODE_IS_ON, thread.multi_agent_mode_is_on);
    fields.set(key::STATE, status.state);
    fields.set(key::REASON, &*status.reason);
    fields.flag(key::PROCESS_ENDED, status.process_ended);
    fields.0.set_ms(key::WORKING_SINCE_MS, working_since_ms);
    let has_no_native_state = is_remote_cache && status.state == "unknown";
    fields.set(key::NATIVE_UNREAD, thread.native_unread.filter(|_| !has_no_native_state));
    fields.set(key::READ_STATUS, first([if has_no_native_state { "" } else { &thread.read_status }, "unknown"]));
    let question_pending = thread.awaiting_user_input && !is_pending_tool_stale(thread, now_ms);
    fields.set(key::QUESTION_PENDING, question_pending);
    let mut actions = thread.pending_tools.iter().filter(|tool| !is_claude_question_tool(&tool.tool));
    // A permission wait that the reader knows (past its grace) asks for action also while a question is pending.
    let action_required = status.state == "waiting"
        && (is_remote_cache
            || actions.next().is_some()
            || (thread.awaiting_permission && (!thread.awaiting_user_input || thread.waits.permission)));
    // Only Claude always says whether a permission is open. A waiting row of another app with no action has `undefined` in the baseline: no JSON has
    // the field, and the tracker of read marks then sets it in this place. `null` stands for that here.
    let is_unknown =
        status.state == "waiting" && !action_required && !thread.awaiting_permission && thread.provider != CLAUDE;
    fields.set(key::ACTION_REQUIRED, if is_unknown { Value::Null } else { action_required.into() });
    fields.set(key::LAST_OUTCOME, outcome);
    // A process end counts from the last transcript activity, as the process check does.
    let failed_at_ms = match outcome {
        _ if status.process_ended => time(thread.transcript_activity_at_ms),
        "failed" | "limit" => time(thread.latest_lifecycle_at_ms),
        _ => 0.0,
    };
    fields.0.set_ms(key::FAILED_AT_MS, failed_at_ms);
    let completion_at_ms = match thread.group_completion_at_ms {
        _ if outcome == "limit" => 0.0,
        Some(at_ms) => at_ms,
        None if is_no_completion(&thread.latest_lifecycle_kind) => 0.0,
        None => max_of(completed_at(thread), [time(thread.latest_agent_final_at_ms)]),
    };
    fields.0.set_ms(key::COMPLETION_AT_MS, completion_at_ms);
    fields.set(key::CAN_OPEN, opening.can_open(thread));
    fields.flag(key::CAN_FOCUS, opening.focusable);
    // A local agy question with no answer form on its kitty screen: the phone and the board show why it cannot answer.
    if let Some(reason) = thread.question_unavailable.as_deref()
        && thread.provider == "antigravity"
        && !thread.remote
    {
        fields.set(key::QUESTION_UNAVAILABLE, reason);
    }
    fields.flag(key::OPENS_IN_KITTY, opening.in_kitty);
    fields.flag(key::OPENS_IN_RUNE, opening.in_rune);
    fields.flag(key::IN_TERMINAL, thread.in_terminal);
    let shows_in_app = thread.in_rune && !thread.in_terminal && !thread.archived && !thread.remote;
    fields.flag(key::IN_RUNE, thread.provider == "opencode" && shows_in_app);
    fields.flag(key::OPEN_CHOICE, opening.kitty_row && opening.in_rune && !thread.in_rune);
    fields.set(key::APP_DEEP_LINK, if opening.view_only { "" } else { &*opening.app_deep_link });
    // A usage limit stopped the session, and its reset is still in the future.
    let limit = time(thread.limit_resets_at_ms);
    let shows_limit = limit > now_ms && !is_working && !(status.state == "waiting" && action_required);
    let limit_resets_at_ms = if shows_limit { limit } else { 0.0 };
    fields.0.set_ms(key::LIMIT_RESETS_AT_MS, limit_resets_at_ms);

    let mut row = fields.0;
    row.hidden.terminal_pid = thread.terminal_pid;
    row.hidden.discard_task = Some(discard_task(thread, &status, outcome, failed_at_ms, completion_at_ms));
    set_request_fields(&mut row, thread, question_pending);
    set_session_fields(&mut row, thread);
    if let Some(next_step) = next_step {
        row.hidden.next_step = Some(next_step.to_json());
        row.hidden.real_question =
            thread.pending_tools.iter().any(|tool| is_ask(tool) && !tool.id.starts_with("wrap-up:"));
    }
    NewRow { row, status_times: status_times(thread, limit_resets_at_ms), at_ms }
}

/// The hidden fields of an open question and an open permission request.
fn set_request_fields(row: &mut Row, thread: &Thread, question_pending: bool) {
    let hidden = &mut row.hidden;
    hidden.question_at_ms = time(thread.latest_user_question_at_ms);
    // The first pending question with a kept text; a wrap-up question has none.
    let mut questions = thread.pending_tools.iter().filter(|tool| is_claude_question_tool(&tool.tool));
    hidden.question_text =
        questions.find_map(|tool| tool.question.clone().filter(|text| !text.is_empty() && question_pending));
    // With a question pending too, the time of the action alone (its permission wait or other pending tools), so a mute and the read mark judge
    // each kind by its own time.
    let action_at_ms = if thread.awaiting_user_input {
        let actions = thread.pending_tools.iter().filter(|tool| !is_claude_question_tool(&tool.tool));
        max_of(time(thread.permission_at_ms), actions.map(|tool| time(tool.signal_at_ms)))
    } else {
        0.0
    };
    hidden.action_at_ms = time(or(action_at_ms, thread.pending_tool_at_ms));
    if thread.provider == "opencode" {
        let session = |is_open: bool| if is_open { vec![thread.external_id.clone()] } else { Vec::new() };
        hidden.opencode_approval_sessions = session(thread.waits.opencode_approval);
        hidden.opencode_question_sessions = session(thread.waits.opencode_question);
    }
    if thread.provider == CLAUDE && thread.source != REMOTE_CACHE {
        let ids = [&thread.cli_session_id].into_iter().chain(&thread.prior_cli_session_ids);
        let ids: Vec<String> = ids.filter(|id| !id.is_empty()).cloned().collect();
        let sessions = |is_open: bool| if is_open { ids.clone() } else { Vec::new() };
        hidden.question_sessions = sessions(question_pending && thread.pending_tools.iter().any(is_ask));
        hidden.approval_sessions = sessions(thread.waits.permission);
        // The registry has one wait field, so a question wait can hide an open permission dialog of the same session.
        hidden.question_wait_sessions = sessions(thread.live_waiting_for == "input needed");
        // Only this engine's reference binder reads these IDs; no row JSON has them.
        hidden.cli_session_ids = Some(ids);
    }
}

/// The hidden fields of the session store, and `chat`: whether a reader exists for the chat of the row. A shared CLI row has one, because its
/// transcript is one file. A member row is set by the merge of the group.
fn set_session_fields(row: &mut Row, thread: &Thread) {
    let is_local = !thread.remote && !thread.remote_cache;
    let file_of = |provider: &str, file: &Option<String>| {
        file.clone().filter(|file| thread.provider == provider && is_local && !file.is_empty())
    };
    let hidden = &mut row.hidden;
    hidden.source_dir = Some(thread.source_data_dir.clone()).filter(|folder| !folder.is_empty());
    hidden.shared_cli = thread.cli_shared_source;
    if thread.source == CLAUDE {
        let (permission_mode, model) = (thread.permission_mode.clone(), thread.model.clone());
        hidden.wake_launch = Some(WakeLaunch { permission_mode, model });
    }
    hidden.agy_transcript_path =
        file_of("antigravity", &thread.agy_transcript_path).filter(|_| thread.source != REMOTE_CACHE);
    hidden.pi_session_file = file_of("pi", &thread.pi_session_file);
    hidden.pi_live = hidden.pi_session_file.is_some() && thread.live;
    hidden.mcode_history_file = file_of("mcode", &thread.mcode_history_file);
    let has_rollout = is_codex(thread)
        && !thread.remote
        && !thread.archived
        && thread.source != REMOTE_CACHE
        && !thread.rollout_path.is_empty();
    let has_chat = hidden.cli_session_ids.as_ref().is_some_and(|ids| !ids.is_empty())
        || (thread.provider == "opencode" && !thread.remote)
        || has_rollout
        || hidden.agy_transcript_path.is_some()
        || hidden.pi_session_file.is_some()
        || hidden.mcode_history_file.is_some();
    if has_chat {
        row.set(key::CHAT, true);
    }
}
