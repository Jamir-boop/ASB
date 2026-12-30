//! The thread of a Claude session, and the live process, approvals, and background work that change it.

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;

use super::approvals::AppApprovals;
use super::group::{BackgroundWork, RootSignals};
use super::lifecycle::{first_truthy, first_truthy_text, is_true};
use super::pattern;
use super::question::is_claude_question_tool;
use super::registry::{LiveRecord, is_bridge_session};
use super::signals::{coerce_number, is_permission_tool_name, timestamp_to_ms};
use crate::js::{self, NoPrimitive};
use crate::opener::{OpenError, RunOpener, open_thread_in_codex};
use crate::platform::Platform;
use crate::references::is_uuid;
use crate::text::{claude_title, compact_inline_text, project_name_from_cwd};
use crate::thread::Thread;

pub const CLAUDE_DESKTOP_CODE: &str = "claude-desktop-code";
const DESKTOP_CODE_LABEL: &str = "Claude Desktop Code";
const DEFAULT_TITLE: &str = "General coding session";
pub const CLAUDE_APPROVAL_GRACE_MS: f64 = 10_000.0;
/// A new or switched session writes its transcript a moment before its registry record names it, so a turn this recent does not show that the
/// process ended.
const PROCESS_START_GRACE_MS: f64 = 10_000.0;
/// Only the log shows the answer of an approval, so check again after this time while the wait shows.
const APPROVAL_CHECK_MS: f64 = 5_000.0;
const PERMISSION_PROMPT: &str = "permission prompt";

static CLI_SESSION: LazyLock<Regex> = LazyLock::new(|| pattern("^[A-Za-z0-9_-]{1,128}$"));

/// The link that opens a session in the Claude app, or an empty text.
pub fn claude_desktop_code_deep_link(cli_session_id: &str, local_session_id: &str) -> String {
    let is_local = local_session_id
        .split_at_checked("local_".len())
        .is_some_and(|(start, id)| start.eq_ignore_ascii_case("local_") && is_uuid(id));
    if is_local {
        return format!("claude://code/continue?session={local_session_id}");
    }
    if is_uuid(cli_session_id) { format!("claude://resume?session={cli_session_id}") } else { String::new() }
}

/// Fills the fields of `thread` that its transcript gives. The loader sets the others: the identity, the title, the folder, the times, and a
/// model of its own (`baseClaudeThread`).
pub fn base_claude_thread(root: &RootSignals, thread: Thread) -> Thread {
    let signals = &root.signals;
    let questions = || signals.pending_tools.iter().filter(|tool| is_claude_question_tool(&tool.tool));
    let known = |at_ms: Option<f64>| at_ms.unwrap_or(0.0);
    Thread {
        created_at_ms: if thread.created_at_ms == 0.0 { thread.updated_at_ms } else { thread.created_at_ms },
        awaiting_permission: !signals.pending_tools.is_empty(),
        pending_tools: signals.pending_tools.clone(),
        pending_tool_count: signals.pending_tools.len(),
        pending_tool_at_ms: signals.pending_tool_at_ms,
        awaiting_user_input: questions().next().is_some(),
        latest_user_question_at_ms: questions().fold(0.0, |latest, tool| latest.max(tool.signal_at_ms)),
        question_non_blocking: root.question_non_blocking,
        latest_agent_final_at_ms: root.latest_agent_final_at_ms,
        latest_user_message_at_ms: known(signals.latest_user_message_at_ms),
        lifecycle_running: root.lifecycle_running,
        agent_running: root.lifecycle_running == Some(true),
        agent_started_at_ms: root.agent_started_at_ms,
        agent_activity_at_ms: Some(root.agent_activity_at_ms).filter(|at_ms| *at_ms != 0.0),
        latest_lifecycle_at_ms: root.latest_lifecycle_at_ms,
        latest_lifecycle_kind: root.latest_lifecycle_kind.name().to_owned(),
        latest_task_started_at_ms: root.latest_task_started_at_ms,
        latest_task_ended_at_ms: root.latest_task_ended_at_ms,
        latest_task_end_kind: root.latest_task_end_kind.name().to_owned(),
        group_task_ended_at_ms: Some(root.group_task_ended_at_ms),
        group_task_end_kind: Some(root.group_task_end_kind.name().to_owned()),
        child_work_unknown: root.child_work_unknown,
        child_end_grace_at_ms: root.child_end_grace_at_ms,
        child_wait_at_ms: root.child_wait_at_ms,
        git_branch: signals.git_branch.clone(),
        incoming_messages: signals.lifecycle.messages.clone(),
        limit_resets_at_ms: signals.lifecycle.limit_resets_at_ms,
        transcript_activity_at_ms: known(signals.latest_event_at_ms),
        embedded_subagent_count: root.subagent_count as u32,
        embedded_subagent_updated_at_ms: root.subagents_updated_at_ms,
        ..thread
    }
}

fn desktop_code_title(session: &Value) -> Result<String, NoPrimitive> {
    let metadata = session.get("metadata");
    let title = ["title", "name", "displayName", "conversationTitle"]
        .iter()
        .filter_map(|key| session.get(key))
        .chain(["title", "name"].iter().filter_map(|key| metadata?.get(key)))
        .find(|value| !value.is_null() && value.as_str() != Some(""));
    let title = title.map_or(Ok(String::new()), |title| Ok(compact_inline_text(&js::try_string_of(title)?)))?;
    Ok(claude_title(if title.is_empty() { DEFAULT_TITLE } else { &title }))
}

/// The texts of an array that `is_valid` takes.
fn id_list(session: &Value, key: &str, is_valid: impl Fn(&str) -> bool) -> Vec<String> {
    let ids = session.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    ids.iter().filter_map(Value::as_str).filter(|id| is_valid(id)).map(str::to_owned).collect()
}

/// The session ID in the Claude app and the one of Claude Code.
pub(super) fn session_ids(session: &Value) -> Result<(String, String), NoPrimitive> {
    Ok((first_truthy_text(session, &["sessionId", "id"])?, first_truthy_text(session, &["cliSessionId"])?))
}

/// The thread of a Desktop Code session file with its transcript (`normalizeClaudeDesktopCodeSession`). `file_time_ms` is the time of the
/// session file, 0 for none. An error is a value that JavaScript cannot make a text or a number of.
pub fn normalize_claude_desktop_code_session(
    session: &Value,
    root: &RootSignals,
    file_time_ms: f64,
    now_ms: f64,
) -> Result<Thread, NoPrimitive> {
    let signals = &root.signals;
    let (external_id, cli_session_id) = session_ids(session)?;
    let cwd = first_truthy(session, &["originCwd", "cwd"])
        .map_or(Ok(signals.cwd.as_str().into()), js::try_string_of)?
        .into_owned();
    // The app rewrites the metadata file when a chat opens, so its time is only the last fallback.
    let activity_at_ms = timestamp_to_ms(session.get("lastActivityAt"))?.max(signals.latest_event_at_ms.unwrap_or(0.0));
    let first_known = |times: &[f64]| times.iter().copied().find(|at_ms| *at_ms != 0.0).unwrap_or(0.0);
    let updated_at_ms = first_known(&[activity_at_ms, file_time_ms, now_ms]);
    let created_at_ms =
        first_known(&[timestamp_to_ms(session.get("createdAt"))?, signals.oldest_event_at_ms.unwrap_or(0.0)]);
    let text = |key: &str| first_truthy(session, &[key]).map(|value| value.as_str().unwrap_or("").to_owned());
    let thread = base_claude_thread(
        root,
        Thread {
            id: format!("{CLAUDE_DESKTOP_CODE}:{external_id}"),
            provider: CLAUDE_DESKTOP_CODE.to_owned(),
            provider_label: DESKTOP_CODE_LABEL.to_owned(),
            source: CLAUDE_DESKTOP_CODE.to_owned(),
            title: desktop_code_title(session)?,
            project_name: project_name_from_cwd(&cwd, DESKTOP_CODE_LABEL).to_owned(),
            cwd,
            // The row shows only a text. A value of another type still stands before the model of the transcript.
            model: text("model").unwrap_or_else(|| signals.model.clone()),
            reasoning_effort: text("effort").unwrap_or_default(),
            multi_agent_mode_is_on: session.get("sessionSettings").and_then(|settings| settings.get("ultracode"))
                == Some(&Value::Bool(true)),
            archived: is_true(session.get("isArchived")),
            created_at_ms,
            updated_at_ms,
            can_open: true,
            // The app session files mark /btw with spawnedFrom.btw; this is not a published API.
            side_chat: session.get("spawnedFrom").and_then(|spawned| spawned.get("btw")) == Some(&Value::Bool(true)),
            app_deep_link: claude_desktop_code_deep_link(&cli_session_id, &external_id),
            external_id,
            cli_session_id,
            prior_cli_session_ids: id_list(session, "priorCliSessionIds", |id| CLI_SESSION.is_match(id)),
            bridge_session_ids: id_list(session, "bridgeSessionIds", is_bridge_session),
            permission_mode: first_truthy_text(session, &["permissionMode"])?,
            completed_turns: coerce_number(session.get("completedTurns"))?,
            ..Thread::default()
        },
    );
    // A damaged reset time can be infinite in milliseconds. This row then has no limit; the row of a CLI session keeps the value.
    let limit_resets_at_ms = Some(thread.limit_resets_at_ms).filter(|at_ms| at_ms.is_finite()).unwrap_or(0.0);
    Ok(Thread { limit_resets_at_ms, ..thread })
}

/// The newest live registry record of a session: a record that the session hosts, else a record of one of its CLI session IDs.
pub fn live_claude_record<'a>(
    external_id: &str,
    cli_session_ids: &[&str],
    records: &'a [LiveRecord],
) -> Option<&'a LiveRecord> {
    let newest = |is_match: &dyn Fn(&LiveRecord) -> bool| {
        records
            .iter()
            .filter(|record| is_match(record))
            .reduce(|newest, record| if record.status_updated_at > newest.status_updated_at { record } else { newest })
    };
    newest(&|record| record.host_session_id.as_deref() == Some(external_id)).or_else(|| {
        newest(&|record| !record.session_id.is_empty() && cli_session_ids.contains(&record.session_id.as_str()))
    })
}

/// The live record of a thread.
pub fn live_record_of<'a>(thread: &Thread, records: &'a [LiveRecord]) -> Option<&'a LiveRecord> {
    let prior = thread.prior_cli_session_ids.iter().map(String::as_str);
    let cli_session_ids: Vec<&str> = prior.chain([thread.cli_session_id.as_str()]).collect();
    live_claude_record(&thread.external_id, &cli_session_ids, records)
}

/// An open task with no live process of the session (of any entrypoint) means that the process ended during the task. Call it only when the
/// registry shows which processes live.
pub fn mark_ended_claude_process(thread: &mut Thread, record: Option<&LiveRecord>, now_ms: f64) {
    if thread.lifecycle_running != Some(true) || record.is_some() {
        return;
    }
    let deadline = thread.transcript_activity_at_ms + PROCESS_START_GRACE_MS;
    if now_ms > deadline {
        thread.cli_process_ended = true;
    } else {
        thread.cli_process_check_at_ms = deadline;
    }
}

/// The background counts of a row: only while a live process of the session runs, and only the work that this process started, because an
/// ended or resumed process leaves no end record for its background work.
pub fn apply_claude_background(thread: &mut Thread, background: &BackgroundWork, record: Option<&LiveRecord>) {
    let Some(record) = record else { return };
    let is_of_process = |started_at_ms: f64| started_at_ms >= record.started_at;
    let shells = || background.shells.iter().filter(|shell| is_of_process(shell.started_at_ms));
    thread.background_commands = shells().count() as u32;
    thread.background_agents = background.agents.iter().filter(|started| is_of_process(**started)).count() as u32;
    // The next Monitor deadline of the counted shells: the loaders and the board check the row again then.
    let deadlines = shells().map(|shell| shell.deadline_ms).filter(|deadline| *deadline != 0.0);
    thread.background_check_at_ms = deadlines.reduce(f64::min).filter(|deadline| deadline.is_finite()).unwrap_or(0.0);
}

/// A permission prompt leaves no transcript signal, so a live registry record in the waiting status adds one.
/// Other statuses change nothing: the transcript stays the source for Working, Done, and questions.
pub fn apply_live_claude_status(thread: &mut Thread, record: Option<&LiveRecord>, now_ms: f64) {
    let Some(record) = record.filter(|record| record.status.as_deref() == Some("waiting")) else { return };
    let waiting_for = record.waiting_for.as_deref().unwrap_or("");
    let is_input = waiting_for == "input needed";
    thread.waits.permission |= waiting_for == PERMISSION_PROMPT;
    // Permission waits that the user answers at once must not flash Waiting or play the Needs input sound.
    let since_ms = record.status_updated_at;
    if !is_input && since_ms > 0.0 && now_ms - since_ms < CLAUDE_APPROVAL_GRACE_MS {
        thread.approval_check_at_ms = since_ms + CLAUDE_APPROVAL_GRACE_MS;
        return;
    }
    // Scan time is not a request start and would change on every read.
    let at_ms = since_ms.max(0.0);
    thread.awaiting_permission = true;
    thread.question_non_blocking = false;
    thread.pending_tool_at_ms = thread.pending_tool_at_ms.max(at_ms);
    thread.live_waiting_for = if waiting_for.is_empty() { PERMISSION_PROMPT } else { waiting_for }.to_owned();
    if is_input {
        thread.awaiting_user_input = true;
        thread.latest_user_question_at_ms = thread.latest_user_question_at_ms.max(at_ms);
    } else {
        thread.permission_at_ms = at_ms;
    }
}

/// The open approval that the app log has for the session. `live_since_ms` is the start of the live process of the chat: a request before it
/// belongs to an older process.
pub fn apply_claude_app_approval(thread: &mut Thread, approvals: &AppApprovals, now_ms: f64, live_since_ms: f64) {
    let Some(request) = approvals.by_session.get(&thread.external_id) else { return };
    let at_ms = request.at_ms;
    // The transcript already shows AskUserQuestion, ExitPlanMode, and the permission-named tools.
    if is_permission_tool_name(&request.tool) || live_since_ms >= at_ms + 1_000.0 {
        return;
    }
    // A turn end after the request means that it was answered; parallel tool results do not. A running child that wrote nothing
    // after the request can be the agent that waits: the turn end of the main chat does not answer it. Log times have whole seconds.
    let child_may_wait = thread.child_wait_at_ms > 0.0 && thread.child_wait_at_ms < at_ms + 1_000.0;
    let turn_end_at_ms =
        thread.latest_agent_final_at_ms.max(thread.latest_user_message_at_ms).max(thread.latest_task_ended_at_ms);
    if turn_end_at_ms >= at_ms + 2_000.0 && !child_may_wait {
        return;
    }
    thread.waits.permission = true;
    // Approvals that the user answers at once must not flash Waiting or play the Needs input sound.
    if now_ms - at_ms < CLAUDE_APPROVAL_GRACE_MS {
        thread.approval_check_at_ms = at_ms + CLAUDE_APPROVAL_GRACE_MS;
        return;
    }
    thread.awaiting_permission = true;
    thread.question_non_blocking = false;
    thread.approval_check_at_ms = now_ms + APPROVAL_CHECK_MS;
    thread.pending_tool_at_ms = thread.pending_tool_at_ms.max(at_ms);
    thread.permission_at_ms = thread.permission_at_ms.max(at_ms);
    PERMISSION_PROMPT.clone_into(&mut thread.live_waiting_for);
}

/// One thread for each CLI session, the newest one, and the newest session first.
pub(super) fn dedupe_threads(
    threads: impl IntoIterator<Item = (Thread, BackgroundWork)>,
) -> Vec<(Thread, BackgroundWork)> {
    let mut by_session: IndexMap<String, (Thread, BackgroundWork)> = IndexMap::new();
    for (thread, background) in threads {
        let key = if thread.cli_session_id.is_empty() { &thread.external_id } else { &thread.cli_session_id };
        if by_session.get(key).is_none_or(|(known, _)| thread.updated_at_ms > known.updated_at_ms) {
            by_session.insert(key.clone(), (thread, background));
        }
    }
    let mut threads: Vec<_> = by_session.into_values().collect();
    threads.sort_by(|(a, _), (b, _)| b.updated_at_ms.total_cmp(&a.updated_at_ms));
    threads
}

/// Opens a session in the Claude app, and gives the `method` of the result.
pub fn open_claude_thread(
    thread: &Thread,
    platform: Platform,
    run: RunOpener,
    activation_token: &str,
) -> Result<&'static str, OpenError> {
    let link = match (thread.provider.as_str(), thread.app_deep_link.as_str()) {
        (CLAUDE_DESKTOP_CODE, "") => claude_desktop_code_deep_link(&thread.cli_session_id, &thread.external_id),
        (CLAUDE_DESKTOP_CODE, link) => link.to_owned(),
        _ => String::new(),
    };
    if link.is_empty() {
        return Err(OpenError("This session has no direct desktop link.".to_owned()));
    }
    // The open of a link is the same for both apps: the opener of the system, its time limit, and the token on Linux.
    open_thread_in_codex(&link, platform, run, activation_token)?;
    Ok("claude-desktop-deeplink")
}
