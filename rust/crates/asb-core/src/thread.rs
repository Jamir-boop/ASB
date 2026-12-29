//! A session as a reader gives it to the engine, before it is a row. The baseline uses a plain object with about 120 keys; this struct has
//! the ones that code or a test outside the reader reads.
//!
//! "All" readers are Codex, Claude Desktop Code, Claude Code CLI, the claude.ai cache ("remote"), OpenCode, agy, Pi, and mcode. "Claude" is
//! Desktop Code and the CLI. Each time is in Unix milliseconds, and 0 is "not known": every use in the baseline is `Number(time || 0)`.
//! An `Option` marks a key whose absence has its own meaning.

use std::sync::Arc;

/// A value that can be absent (`undefined`) or `null`, where the two differ.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Field<T> {
    #[default]
    Absent,
    Null,
    Value(T),
}

/// The state and the reason of a row, from a reader that knows them (`agyStatus`, `piStatus`, `mcodeStatus`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadStatus {
    /// `working`, `waiting`, `idle`, or `unknown`.
    pub state: &'static str,
    pub reason: String,
}

/// An open permission or question tool of a Claude transcript. The baseline also gives each one `status: 'pending'` and
/// `kind: 'permission'`, which nothing reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PendingTool {
    pub id: String,
    pub tool: String,
    pub title: String,
    /// When the session asked.
    pub signal_at_ms: f64,
    /// The question text, only while the phone text switch is on.
    pub question: Option<String>,
}

/// A message that this session received from another session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IncomingMessage {
    /// The session ID of the sender in its own app.
    pub from: String,
    pub at_ms: f64,
}

/// The waits that are Symbols in the baseline. `sameRowThread` does not compare them: see `Thread::same_row`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ThreadWaits {
    /// `PERMISSION_WAIT`: a permission dialog is open now, with no grace time. Claude.
    pub permission: bool,
    /// `OPENCODE_APPROVAL_WAIT`: ASB Bridge counts an open permission request. OpenCode.
    pub opencode_approval: bool,
    /// `OPENCODE_QUESTION_WAIT`: ASB Bridge counts an open question. OpenCode.
    pub opencode_question: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thread {
    // Identity. All readers.
    /// The row ID. The loader puts the source ID before it for an added source.
    pub id: String,
    /// The session ID in its app.
    pub external_id: String,
    /// `codex`, `codex-cli`, `claude-desktop-code`, `opencode`, `antigravity`, `pi`, or `mcode`.
    pub provider: String,
    /// The kind of the session in its reader, for example `claude-cli` or `claude-remote-cache`; for Codex the raw `source` column.
    pub source: String,
    /// `cli` or empty. Claude Code CLI, agy, Pi, mcode.
    pub surface: String,
    /// All but OpenCode.
    pub provider_label: String,
    pub title: String,
    pub cwd: String,
    /// All but OpenCode and agy.
    pub project_name: String,
    pub archived: bool,
    pub created_at_ms: f64,
    pub updated_at_ms: f64,
    /// All but OpenCode (only when known) and agy.
    pub model: String,
    /// Codex, Claude Desktop Code.
    pub reasoning_effort: String,
    /// Codex and Claude; false for agy, Pi, and mcode.
    pub can_open: bool,
    /// Codex, Claude, remote.
    pub app_deep_link: String,

    // The last turn.
    /// A turn runs (`true`), the last one ended (`false`), or there is no signal (`undefined` and `null`). All but remote.
    pub lifecycle_running: Option<bool>,
    /// The missing `lifecycle_running` is `null` in the baseline and not `undefined`: the transcript has no turn. Only `same_row` needs it. Claude.
    pub is_lifecycle_null: bool,
    /// Codex and Claude.
    pub agent_running: bool,
    /// The start of the current turn. Codex, Claude, OpenCode, Pi, mcode.
    pub agent_started_at_ms: f64,
    /// The last sign of work in the turn. `None` falls back to `latest_lifecycle_at_ms`; a 0 of the Codex group does not. All but remote.
    pub agent_activity_at_ms: Option<f64>,
    /// The kind of the last turn event: `task_started`, `task_complete`, `turn_aborted`, `turn_cancelled`, `task_cancelled`, `cancelled`,
    /// `failed`, or empty. All.
    pub latest_lifecycle_kind: String,
    /// The time of that event. All.
    pub latest_lifecycle_at_ms: f64,
    /// Codex, Claude.
    pub latest_task_started_at_ms: f64,
    /// All but remote.
    pub latest_task_ended_at_ms: f64,
    /// Codex, Claude.
    pub latest_task_end_kind: String,
    /// The last user message. Codex, Claude.
    pub latest_user_message_at_ms: f64,
    /// The last final answer. Codex, Claude, remote.
    pub latest_agent_final_at_ms: f64,
    /// The last event of the transcript. Claude, agy, Pi, mcode.
    pub transcript_activity_at_ms: f64,

    // What the session waits for.
    /// Claude, and each session with a counted Bridge approval.
    pub awaiting_permission: bool,
    /// The newest one first. Claude.
    pub pending_tools: Vec<PendingTool>,
    /// The count of `pending_tools`. Claude.
    pub pending_tool_count: usize,
    /// The newest request. Claude, and Bridge approvals.
    pub pending_tool_at_ms: f64,
    /// The start of the permission wait alone, so that a question does not move it. Claude.
    pub permission_at_ms: f64,
    /// Codex, Claude, OpenCode, agy, mcode.
    pub awaiting_user_input: bool,
    /// Codex, Claude, OpenCode, agy, mcode.
    pub latest_user_question_at_ms: f64,
    /// The turn goes on while the question is open. Claude; Bridge waits set it to false.
    pub question_non_blocking: bool,
    /// The turn stops until the answer. Codex, agy, mcode, and Bridge questions.
    pub user_question_blocking: bool,
    /// The same readers.
    pub latest_blocking_question_at_ms: f64,
    /// `permission prompt`, `input needed`, or empty: the live registry record of the session. Claude.
    pub live_waiting_for: String,
    /// The end of the grace time of a permission wait, when the row must be checked again. Claude.
    pub approval_check_at_ms: f64,
    /// Why the phone cannot answer the question. agy.
    pub question_unavailable: Option<String>,
    pub waits: ThreadWaits,

    // Processes and background work.
    /// The process ended during a turn. Claude.
    pub cli_process_ended: bool,
    /// When the process must be checked again. Claude, agy, Pi, mcode.
    pub cli_process_check_at_ms: f64,
    /// The session has no turn yet. Claude Code CLI, agy.
    pub cli_no_transcript: bool,
    /// A process of the session runs now. Pi, mcode.
    pub live: bool,
    /// ASB can focus the window of the session. agy, Pi, mcode.
    pub can_focus: bool,
    /// Shell commands in the background. Claude, OpenCode, mcode.
    pub background_commands: u32,
    /// Subagents in the background. Claude, OpenCode, agy, mcode, and the Codex group.
    pub background_agents: u32,
    /// When these counts can change with no file change. Claude, OpenCode.
    pub background_check_at_ms: f64,
    pub agy_status: Option<ThreadStatus>,
    pub pi_status: Option<ThreadStatus>,
    pub mcode_status: Option<ThreadStatus>,

    // Subagents.
    /// Codex, agy.
    pub is_subagent: bool,
    /// The row ID of the parent. Codex, agy.
    pub parent_thread_id: String,
    /// Codex.
    pub subagent_depth: Option<f64>,
    /// Codex, agy.
    pub agent_nickname: String,
    /// Codex.
    pub agent_role: String,
    /// Subagents that have no thread of their own. Claude, OpenCode, mcode.
    pub embedded_subagent_count: u32,
    /// Their last change. Claude, mcode.
    pub embedded_subagent_updated_at_ms: f64,
    /// A child has no current signal. Claude, the Codex group.
    pub child_work_unknown: bool,
    /// The end of the grace time after a child ended. Claude.
    pub child_end_grace_at_ms: f64,
    /// The last write of a child that runs. Claude.
    pub child_wait_at_ms: f64,

    // Messages, limits, and unread marks.
    /// Codex, Claude, OpenCode.
    pub incoming_messages: Vec<IncomingMessage>,
    /// When the usage limit of the session ends. Codex, Claude.
    pub limit_resets_at_ms: f64,
    /// The last turn stopped at a usage limit. Codex, OpenCode.
    pub limit_stopped: bool,
    pub limit_stopped_at_ms: f64,
    /// The unread mark of the app; `None` when it is not known. Codex, OpenCode, remote.
    pub native_unread: Option<bool>,
    /// `read`, `unread`, `unknown`, or empty. The same readers.
    pub read_status: String,

    // Claude.
    /// A side chat has no row.
    pub side_chat: bool,
    /// The session ID of Claude Code, and the earlier ones after a resume.
    pub cli_session_id: String,
    pub prior_cli_session_ids: Vec<String>,
    /// The Remote Control IDs.
    pub bridge_session_ids: Vec<String>,
    /// Desktop Code: the permission mode of the session, as the app saved it.
    pub permission_mode: String,
    /// Desktop Code.
    pub completed_turns: f64,
    /// Codex, Claude.
    pub git_branch: String,

    // The claude.ai cache.
    pub remote_worker_status: String,
    pub remote_session_status: String,
    pub remote_connection_status: String,
    pub remote_environment_kind: String,
    /// When the app got the cached reply.
    pub remote_observed_at_ms: f64,

    // Codex.
    pub tokens_used: f64,
    /// `subagent` and `guardian_review` have no row.
    pub thread_source: String,
    pub originator: String,
    pub creator_account_id: String,
    pub creator_user_id: String,
    pub rollout_path: String,
    pub active_goal: bool,

    // Files, which are Symbols in the baseline.
    /// `AGY_TRANSCRIPT_PATH`
    pub agy_transcript_path: Option<String>,
    /// `PI_SESSION_FILE`
    pub pi_session_file: Option<String>,
    /// `MCODE_HISTORY_FILE`
    pub mcode_history_file: Option<String>,

    // The subagent tree and the Codex group, which the engine sets.
    pub parent_thread_title: String,
    pub parent_thread_project_name: String,
    pub parent_thread_provider_label: String,
    pub child_thread_ids: Vec<String>,
    pub descendant_thread_ids: Vec<String>,
    pub subagent_count: u32,
    /// The thread at the top of the tree.
    pub host_thread_id: String,
    /// The newest change in the tree.
    pub group_updated_at_ms: f64,
    /// A linked child waits for an answer, and nothing else works.
    pub group_child_waiting: bool,
    /// The oldest signal that a status of the group still counts.
    pub group_status_activity_at_ms: f64,
    /// The end of the last task of the group. `Some(0)` is "no end"; `None` uses the fields of the thread. Claude, the Codex group.
    pub group_task_ended_at_ms: Option<f64>,
    /// The same rule, with an empty text. Claude, the Codex group.
    pub group_task_end_kind: Option<String>,
    /// The same rule. The Codex group.
    pub group_completion_at_ms: Option<f64>,

    // The source and the terminal, which the loader sets.
    pub source_id: String,
    pub source_label: String,
    pub source_name: String,
    pub source_number: u32,
    pub source_count: u32,
    pub source_color: Option<String>,
    pub source_show_marker: bool,
    /// Only `Some(false)` stops an open.
    pub source_can_open: Option<bool>,
    pub source_data_dir: String,
    /// More than one source lists this CLI session, and none of them is known as its origin.
    pub cli_shared_source: bool,
    /// OpenCode: the session runs in a terminal, or shows in the OpenCode app.
    pub in_terminal: bool,
    pub in_rune: bool,
    /// `terminalPid` of an OpenCode thread. `Absent`: there was no scan. `Null`: the scan found no TUI of this session.
    pub terminal_pid: Field<u32>,
    /// Set only by tests of the baseline: a row of another machine, and a cached row.
    pub remote: bool,
    pub remote_cache: bool,
}

impl Thread {
    /// `sameRowThread`: the row cache gives the row of `other` again. A change of a wait alone makes no new row, as in the baseline: when the
    /// registry record of a session gets `waitingFor: permission prompt` with no other change, the row stays. `==` also compares the waits.
    pub fn same_row(&self, other: &Self) -> bool {
        if self.waits == other.waits { self == other } else { Self { waits: other.waits, ..self.clone() } == *other }
    }
}

/// The threads of one load. A kept load is given again, so nobody changes a thread in place: copy it first.
pub type Threads = Vec<Arc<Thread>>;
