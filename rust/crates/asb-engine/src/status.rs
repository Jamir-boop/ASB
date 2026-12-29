//! The state of a session, and the common task state of a Codex session with its subagents (`src/switchboard.mjs:207-340`).

use asb_core::claude::remote::claude_remote_status;
use asb_core::codex::rows::is_switchboard_root;
use asb_core::limits::ACTIVITY_WINDOW_MS;
use asb_core::thread::{Thread, ThreadStatus};

pub(crate) const WINDOW_MS: f64 = ACTIVITY_WINDOW_MS as f64;
pub(crate) const REMOTE_CACHE: &str = "claude-remote-cache";
pub(crate) const CLAUDE: &str = "claude-desktop-code";

/// The state and the reason of a row.
#[derive(Clone, Debug, PartialEq)]
pub struct RowStatus {
    /// `working`, `waiting`, `idle`, or `unknown`.
    pub state: &'static str,
    pub reason: String,
    /// The Claude Code process ended during a task.
    pub process_ended: bool,
}

impl RowStatus {
    fn new(state: &'static str, reason: &str) -> Self {
        Self { state, reason: reason.to_owned(), process_ended: false }
    }
}

impl From<ThreadStatus> for RowStatus {
    fn from(ThreadStatus { state, reason }: ThreadStatus) -> Self {
        Self { state, reason, process_ended: false }
    }
}

pub fn is_codex(thread: &Thread) -> bool {
    matches!(&*thread.provider, "codex" | "codex-cli")
}

/// `a || b` of two times: 0 and NaN fall back.
pub(crate) fn or(first: f64, second: f64) -> f64 {
    if first == 0.0 || first.is_nan() { second } else { first }
}

/// `Number(time || 0)`
pub(crate) fn time(value: f64) -> f64 {
    or(value, 0.0)
}

/// `Math.max(...)`, which gives NaN for a NaN and `start` for an empty list.
pub(crate) fn max_of(start: f64, values: impl IntoIterator<Item = f64>) -> f64 {
    values.into_iter().fold(start, |max, value| if max.is_nan() || value.is_nan() { f64::NAN } else { max.max(value) })
}

/// A pending Claude tool with a known time is current for six hours only.
pub(crate) fn is_pending_tool_stale(thread: &Thread, now_ms: f64) -> bool {
    let pending_at = time(thread.pending_tool_at_ms);
    pending_at > 0.0 && now_ms - pending_at > WINDOW_MS
}

/// The state of a session (`switchboardStatus`). The first rule that matches gives it.
pub fn switchboard_status(thread: &Thread, now_ms: f64) -> RowStatus {
    let of_reader = match &*thread.source {
        REMOTE_CACHE => return claude_remote_status(thread, now_ms).into(),
        "agy-cli" => &thread.agy_status,
        "pi" => &thread.pi_status,
        "mcode" => &thread.mcode_status,
        _ => &None,
    };
    if let Some(status) = of_reader {
        return status.clone().into();
    }
    let question_at = time(thread.latest_blocking_question_at_ms);
    if thread.user_question_blocking
        && question_at >= time(thread.latest_lifecycle_at_ms)
        && now_ms - question_at <= WINDOW_MS
    {
        return RowStatus::new("waiting", "The current tool is waiting for an answer.");
    }
    if (thread.awaiting_permission || thread.pending_tool_count > 0)
        && !thread.question_non_blocking
        && !is_pending_tool_stale(thread, now_ms)
    {
        return RowStatus::new(
            "waiting",
            match &*thread.live_waiting_for {
                "" => "A user action is required.",
                "input needed" => "Claude waits for your answer.",
                _ => "Claude waits for your permission.",
            },
        );
    }
    if thread.group_child_waiting {
        return RowStatus::new("waiting", "A linked child is waiting for an answer.");
    }
    if thread.cli_no_transcript {
        return RowStatus::new("idle", "The CLI session has no task yet.");
    }
    if thread.lifecycle_running == Some(false) {
        return RowStatus::new("idle", "The last task ended.");
    }
    if thread.lifecycle_running == Some(true) {
        if thread.cli_process_ended {
            let ended = RowStatus::new("unknown", "The Claude Code process ended during a task.");
            return RowStatus { process_ended: true, ..ended };
        }
        let activity_at_ms = thread.agent_activity_at_ms.unwrap_or(thread.latest_lifecycle_at_ms);
        return if activity_at_ms > 0.0 && now_ms - activity_at_ms <= WINDOW_MS {
            RowStatus::new("working", "The local log has an open task.")
        } else {
            RowStatus::new("unknown", "The last task has no recent signal.")
        };
    }
    if thread.child_work_unknown {
        return RowStatus::new("unknown", "A linked child has no current task signal.");
    }
    let (user_at, final_at) = (time(thread.latest_user_message_at_ms), time(thread.latest_agent_final_at_ms));
    if final_at != 0.0 && final_at >= user_at {
        return RowStatus::new("idle", "The last response ended.");
    }
    if thread.provider == CLAUDE && user_at > final_at && now_ms - time(thread.transcript_activity_at_ms) <= WINDOW_MS {
        return RowStatus::new("working", "The local transcript has an open request.");
    }
    RowStatus::new("unknown", "No current task signal is available.")
}

/// The kinds of a turn end that give no result.
pub(crate) fn is_stopped_kind(kind: &str) -> bool {
    matches!(kind, "turn_aborted" | "turn_cancelled" | "task_cancelled" | "cancelled")
}

/// A stop, or a failure.
pub(crate) fn is_no_completion(kind: &str) -> bool {
    is_stopped_kind(kind) || kind == "failed"
}

/// `agentActivityAtMs || latestLifecycleAtMs`: here a time of 0 also falls back.
fn activity_of(member: &Thread) -> f64 {
    time(or(member.agent_activity_at_ms.unwrap_or(0.0), member.latest_lifecycle_at_ms))
}

fn is_blocked(member: &Thread, now_ms: f64) -> bool {
    let question_at = time(member.latest_blocking_question_at_ms);
    member.user_question_blocking
        && question_at >= time(member.latest_lifecycle_at_ms)
        && now_ms - question_at <= WINDOW_MS
}

/// The item with the largest time, and the first one of equal times (`list.sort((a, b) => b.atMs - a.atMs)[0]`).
fn latest<T>(items: impl IntoIterator<Item = T>, time_of: impl Fn(&T) -> f64) -> Option<T> {
    items.into_iter().reduce(|best, item| if time_of(&item) > time_of(&best) { item } else { best })
}

/// The lifecycle kind and its time of a group.
fn group_lifecycle(thread: &Thread, latest_end: Option<&Thread>, is_open: bool) -> (String, f64) {
    match latest_end {
        _ if is_open => ("task_started".to_owned(), thread.latest_lifecycle_at_ms),
        Some(end) => (end.latest_lifecycle_kind.clone(), time(end.latest_lifecycle_at_ms)),
        None => (String::new(), 0.0),
    }
}

/// The task state of a Codex root is the one of its group: the root and its unarchived Codex descendants (`codexGroupLifecycle`). `by_id` gives a
/// thread as its reader made it. `None`: the thread stays as it is.
pub(crate) fn codex_group<'a>(
    thread: &'a Thread,
    by_id: impl Fn(&str) -> Option<&'a Thread>,
    now_ms: f64,
) -> Option<Thread> {
    if !is_codex(thread) {
        return None;
    }
    let children = thread.descendant_thread_ids.iter().filter_map(|id| by_id(id));
    let children: Vec<&Thread> = children.filter(|child| !child.archived && is_codex(child)).collect();
    if children.is_empty() {
        return None;
    }
    // The root comes first.
    let work: Vec<&Thread> = [thread].into_iter().chain(children.iter().copied()).collect();
    let active: Vec<&Thread> = work.iter().copied().filter(|member| member.lifecycle_running == Some(true)).collect();
    let is_recent = |member: &&Thread| {
        let activity_at_ms = activity_of(member);
        activity_at_ms > 0.0 && now_ms - activity_at_ms <= WINDOW_MS
    };
    let recent: Vec<&Thread> = active.iter().copied().filter(is_recent).collect();
    let blocked_children: Vec<&Thread> = children.iter().copied().filter(|child| is_blocked(child, now_ms)).collect();
    let unknown = children.iter().any(|child| child.lifecycle_running.is_none());
    let is_open = !active.is_empty() || unknown;

    let starts = recent.iter().map(|member| member.agent_started_at_ms).filter(|start| *start > 0.0);
    let expiry_signals = recent
        .iter()
        .map(|member| activity_of(member))
        .chain(blocked_children.iter().map(|child| time(child.latest_blocking_question_at_ms)));
    let ended = work.iter().copied().filter(|member| member.lifecycle_running == Some(false));
    let latest_end = latest(ended, |member| time(member.latest_lifecycle_at_ms));
    let ends = work.iter().map(|member| {
        let has_ended = member.lifecycle_running == Some(false);
        let lifecycle_at_ms = if has_ended { member.latest_lifecycle_at_ms } else { 0.0 };
        let kind = match &*member.latest_task_end_kind {
            "" if has_ended => &member.latest_lifecycle_kind,
            kind => kind,
        };
        (time(or(member.latest_task_ended_at_ms, lifecycle_at_ms)), kind)
    });
    let last_ended = latest(ends.filter(|(at_ms, _)| *at_ms != 0.0), |(at_ms, _)| *at_ms);
    let has_started_after = |member: &&Thread, end_ms: f64| {
        let start = time(or(member.latest_task_started_at_ms, member.agent_started_at_ms));
        let is_root = std::ptr::eq(*member, thread);
        let linked_start = if is_root || time(member.latest_task_ended_at_ms) != 0.0 {
            start
        } else {
            time(member.created_at_ms).min(start)
        };
        linked_start > end_ms
    };
    let group_end =
        last_ended.filter(|(end_ms, _)| !unknown && active.iter().all(|member| has_started_after(member, *end_ms)));

    let (latest_lifecycle_kind, latest_lifecycle_at_ms) = group_lifecycle(thread, latest_end, is_open);
    let working_children = recent.iter().filter(|member| !std::ptr::eq(**member, thread)).count();
    let questions = work.iter().filter(|member| member.awaiting_user_input);
    let has_no_completion = latest_end.is_some_and(|end| is_no_completion(&end.latest_lifecycle_kind));
    let completions = work.iter().flat_map(|member| [completed_at(member), time(member.latest_agent_final_at_ms)]);
    let lowest = |times: &mut dyn Iterator<Item = f64>| times.reduce(f64::min).unwrap_or(0.0);
    Some(Thread {
        lifecycle_running: match thread.lifecycle_running {
            _ if !active.is_empty() => Some(true),
            _ if unknown => None,
            running => running,
        },
        child_work_unknown: unknown,
        group_child_waiting: !blocked_children.is_empty() && recent.iter().all(|member| is_blocked(member, now_ms)),
        awaiting_user_input: work.iter().any(|member| member.awaiting_user_input),
        latest_user_question_at_ms: max_of(0.0, questions.map(|member| time(member.latest_user_question_at_ms))),
        // A Codex subagent is a child thread: count the unarchived descendants with a running turn and activity in the 6-hour window.
        // `group_status_activity_at_ms` rechecks the row when the oldest of them leaves the window.
        background_agents: if working_children > 0 { working_children as u32 } else { thread.background_agents },
        agent_started_at_ms: lowest(&mut { starts }),
        agent_activity_at_ms: Some(active.iter().map(|member| activity_of(member)).reduce(f64::max).unwrap_or(0.0)),
        group_status_activity_at_ms: lowest(&mut { expiry_signals }),
        group_task_ended_at_ms: Some(group_end.map_or(0.0, |(at_ms, _)| at_ms)),
        group_task_end_kind: Some(group_end.map(|(_, kind)| kind.to_owned()).unwrap_or_default()),
        latest_lifecycle_kind,
        latest_lifecycle_at_ms,
        group_completion_at_ms: Some(if is_open || has_no_completion { 0.0 } else { max_of(0.0, completions) }),
        ..thread.clone()
    })
}

/// The end of a complete task, or 0.
pub(crate) fn completed_at(thread: &Thread) -> f64 {
    if thread.latest_lifecycle_kind == "task_complete" { time(thread.latest_lifecycle_at_ms) } else { 0.0 }
}

/// The rows of the board: no subagent, side chat, or guardian review.
pub(crate) fn has_row(thread: &Thread) -> bool {
    is_switchboard_root(thread)
}
