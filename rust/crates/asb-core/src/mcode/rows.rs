//! The rows of the MiniMax Code sessions, from the SQLite store of mcode (`src/mcode-data.mjs`), and the focus of a live one. Reads only
//! session metadata, turn locks, question times, and background task owners, never question text or task text.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;

use serde_json::Value;

use super::kitty::mcode_target;
use super::live::{
    MCODE_ENDED, is_mcode_session_id, mcode_records_dir, mcode_store_file, mcode_windows_sessions, read_mcode_records,
    read_mcode_wt,
};
use crate::agy::records::AgyRecord;
use crate::agy::rows::next_live_check;
use crate::agy::screen::{KittyTools, session_start};
use crate::focus::{KittyFocus, focus_kitty_target};
use crate::js;
use crate::opener::OpenError;
use crate::path;
use crate::platform::{Env, Platform, current_env};
use crate::platform_paths::find_executable;
use crate::process::{Runner, error_code, pid_alive, run_command};
use crate::reader::{
    FileChange, FileScan, LoadError, Loaded, ProviderState, ProviderStatus, ReaderSource, SourceReader,
};
use crate::resume::{FindExecutable, StartProgram, program_args, start_detached};
use crate::runtime_text::{SystemCall as _, uninterrupted};
use crate::sqlite::{Row, query_sqlite_json};
use crate::text::{claude_title, project_name_from_cwd};
use crate::thread::{Thread, ThreadStatus};

pub const MCODE_WT_FOCUS_ERROR: &str = "ASB could not focus this MiniMax Code session in Windows Terminal.";
pub const MCODE_KITTY_FOCUS_ERROR: &str = "ASB could not focus this MiniMax Code session in kitty.";
const RECENT_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_THREADS: usize = 500;

/// A function of `McodeTools`.
type Tool<'a, I, O> = Box<dyn Fn(I) -> O + Send + Sync + 'a>;
type Query<'a> = Box<dyn Fn(&str, &str) -> rusqlite::Result<Vec<Row>> + Send + Sync + 'a>;

/// What the reader and the open check take from the system. Tests give their own functions.
pub struct McodeTools<'a> {
    pub platform: Platform,
    pub proc_dir: String,
    /// The folder of the ASB hook records.
    pub records_dir: String,
    /// The rows of one statement on this database.
    pub query: Query<'a>,
    pub is_alive: Tool<'a, u32, bool>,
    pub hook_records: Tool<'a, (), Vec<AgyRecord>>,
    /// The start ticks of a live process.
    pub start_of: Tool<'a, u32, Option<String>>,
    /// The lower-case session IDs in the command lines of the live mcode processes; `None` for a failed read.
    pub live_sessions: Tool<'a, (), Option<HashSet<String>>>,
    pub find_executable: FindExecutable<'a>,
    pub start: StartProgram<'a>,
}

impl McodeTools<'_> {
    pub fn system(home: &str, env: &Env) -> Self {
        let (platform, home, search_env) = (Platform::CURRENT, home.to_owned(), env.clone());
        let records_dir = mcode_records_dir(env, &home, platform);
        let hook_records_dir = records_dir.clone();
        Self {
            platform,
            proc_dir: "/proc".to_owned(),
            records_dir,
            query: Box::new(|database, sql| query_sqlite_json(database, sql)),
            is_alive: Box::new(pid_alive),
            hook_records: Box::new(move |()| read_mcode_records(&hook_records_dir, &home)),
            start_of: Box::new(move |pid| session_start(pid, platform)),
            live_sessions: Box::new(move |()| live_sessions(platform, "/proc", &run_command)),
            find_executable: Box::new(move |name| find_executable(name, platform, &search_env)),
            start: Box::new(start_detached),
        }
    }

    /// The hook record of a session whose mcode process runs now and has not switched to another session since (`/resume`).
    fn live_record<'r>(&self, records: &'r [AgyRecord], id: &str) -> Option<&'r AgyRecord> {
        let record = records.iter().find(|record| record.conversation_id == id)?;
        let is_newer = |other: &AgyRecord| other.process == record.process && other.state_at_ms > record.state_at_ms;
        (record.process.is_some() && !records.iter().any(is_newer) && record.is_live(&self.start_of)).then_some(record)
    }

    /// The Windows Terminal window name of a live session that ASB opened there.
    fn windows_terminal(&self, records: &[AgyRecord], id: &str) -> Option<String> {
        let process = self.live_record(records, id)?.process.as_ref()?;
        read_mcode_wt(&self.records_dir, id, process, Platform::Windows)?.window
    }
}

/// The value of `McodeTools::live_sessions`: on Windows one Win32_Process scan, else the arguments of the live mcode processes.
pub fn live_sessions(platform: Platform, proc_dir: &str, run: Runner) -> Option<HashSet<String>> {
    if platform.is_windows() {
        return mcode_windows_sessions(run).ok();
    }
    Some(program_args("mcode", proc_dir).ok()?.iter().flatten().map(|arg| arg.to_lowercase()).collect())
}

/// Tells if a live mcode has a session open: its argv has `--session <id>`, or its newest ASB hook record is for the session. One mcode
/// process can switch sessions (`/resume`), so an older record of the same process does not count. Each check reads the hook records and the
/// process list at most once.
pub struct McodeOpenCheck<'a> {
    tools: &'a McodeTools<'a>,
    records: OnceCell<Vec<AgyRecord>>,
    sessions: OnceCell<HashSet<String>>,
}

impl<'a> McodeOpenCheck<'a> {
    pub fn new(tools: &'a McodeTools<'a>) -> Self {
        Self { tools, records: OnceCell::new(), sessions: OnceCell::new() }
    }

    pub fn is_open(&self, id: &str) -> bool {
        let records = self.records.get_or_init(|| (self.tools.hook_records)(()));
        if self.tools.live_record(records, id).is_some() {
            return true;
        }
        // A failed process scan is not kept: the next session asks again.
        if self.sessions.get().is_none()
            && let Some(sessions) = (self.tools.live_sessions)(())
        {
            let _ = self.sessions.set(sessions);
        }
        self.sessions.get().is_some_and(|sessions| sessions.contains(&id.to_lowercase()))
    }
}

/// As Pi: a command on the named window that ASB opened the session in brings that window to the front (no tab lookup).
pub fn focus_mcode_in_windows_terminal(id: &str, tools: &McodeTools) -> Result<(), OpenError> {
    let focus = || {
        if !is_mcode_session_id(id) {
            return None;
        }
        let window = tools.windows_terminal(&(tools.hook_records)(()), id)?;
        let terminal = (tools.find_executable)("wt").ok()??;
        (tools.start)(&terminal, &["-w", &window, "focus-tab", "--target", "0"], &current_env()).ok()
    };
    focus().ok_or_else(|| OpenError(MCODE_WT_FOCUS_ERROR.to_owned()))
}

/// As Pi on Linux: the hook record is read and its process start checked again now; any failure is the one open error. `exec` is
/// `default_kitty` outside tests.
pub fn focus_mcode_in_kitty<E>(
    records_dir: &str,
    id: &str,
    tools: &KittyTools,
    exec: impl Fn(&[&str]) -> Result<String, E>,
) -> Result<KittyFocus, OpenError> {
    let focus = || {
        let (record, target) = mcode_target(records_dir, id, tools)?;
        let title = focus_kitty_target(&target, exec).ok()?;
        let kitty_pid = record.kitty_pid.and_then(|pid| pid.parse().ok()).filter(|pid| *pid != 0);
        Some(KittyFocus { kitty_pid, title })
    };
    focus().ok_or_else(|| OpenError(MCODE_KITTY_FOCUS_ERROR.to_owned()))
}

fn text<'r>(row: &'r Row, column: &str) -> &'r str {
    row.get(column).and_then(Value::as_str).unwrap_or_default()
}

/// `Number(row.column)` when it is finite. An empty column is 0.
fn finite(row: &Row, column: &str) -> Option<f64> {
    Some(js::number_of(row.get(column)?)).filter(|number| number.is_finite())
}

fn history_file(data_dir: &str, value: &str) -> Option<String> {
    let is_inside = !value.is_empty()
        && !value.contains('\0')
        && !path::is_absolute(value)
        && !path::win32::is_absolute(value)
        && !value.split('/').any(|part| part == "..");
    is_inside.then(|| path::join(&[data_dir, "v2", "sessions", value, "messages.jsonl"]))
}

fn mcode_thread(data_dir: &str, row: &Row) -> Option<Thread> {
    let id = Some(text(row, "session_id")).filter(|id| is_mcode_session_id(id))?;
    let cwd = row.get("workspace_dir")?.as_str()?;
    let updated_at_ms = finite(row, "updated_at_ms")?;
    let title = Some(claude_title(text(row, "title"))).filter(|title| !title.is_empty());
    // A bad model value does not hide the session.
    let extra = js::parse(text(row, "extra_data_json")).unwrap_or_default();
    Some(Thread {
        id: format!("mcode:{id}"),
        external_id: id.to_owned(),
        provider: "mcode".to_owned(),
        provider_label: "MiniMax Code".to_owned(),
        source: "mcode".to_owned(),
        surface: "cli".to_owned(),
        title: title.unwrap_or_else(|| format!("MiniMax Code session {}", &id[4..12])),
        cwd: cwd.to_owned(),
        project_name: project_name_from_cwd(cwd, "MiniMax Code").to_owned(),
        model: extra.get("effectiveModel").and_then(Value::as_str).unwrap_or_default().to_owned(),
        archived: row.get("archived").and_then(Value::as_f64) == Some(1.0),
        created_at_ms: finite(row, "created_at_ms").unwrap_or(updated_at_ms),
        updated_at_ms,
        transcript_activity_at_ms: updated_at_ms,
        mcode_history_file: history_file(data_dir, text(row, "history_relative_dir")),
        ..Thread::default()
    })
}

fn status(state: &'static str, reason: &str) -> Option<ThreadStatus> {
    Some(ThreadStatus { state, reason: reason.to_owned() })
}

/// `lock_at_ms` is the start of a turn whose process lives, and `question_at_ms` the time of a question in an open session.
fn apply_status(thread: &mut Thread, state: &str, lock_at_ms: Option<f64>, question_at_ms: Option<f64>, now_ms: f64) {
    if let Some(at_ms) = question_at_ms {
        thread.lifecycle_running = Some(true);
        thread.agent_activity_at_ms = Some(at_ms.max(0.0));
        thread.latest_lifecycle_at_ms = at_ms;
        thread.user_question_blocking = true;
        thread.latest_blocking_question_at_ms = at_ms;
        thread.awaiting_user_input = true;
        thread.latest_user_question_at_ms = at_ms;
        thread.mcode_status = status("waiting", "The current tool is waiting for an answer.");
        return;
    }
    if let Some(at_ms) = lock_at_ms.filter(|_| state == "started") {
        thread.live = true;
        thread.updated_at_ms = thread.updated_at_ms.max(at_ms);
        thread.transcript_activity_at_ms = thread.transcript_activity_at_ms.max(at_ms);
        thread.cli_process_check_at_ms = next_live_check(now_ms);
        thread.lifecycle_running = Some(true);
        thread.agent_started_at_ms = at_ms;
        thread.agent_activity_at_ms = Some(at_ms);
        thread.latest_lifecycle_at_ms = at_ms;
        thread.mcode_status = status("working", "The MiniMax Code session works on a task.");
        return;
    }
    if state == "started" {
        let reason = "The last turn did not end, and no live MiniMax Code process holds it.";
        thread.mcode_status = status("unknown", reason);
        return;
    }
    if !MCODE_ENDED.contains(&state) {
        thread.mcode_status = status("unknown", "The MiniMax Code session state is not known.");
        return;
    }
    thread.lifecycle_running = Some(false);
    thread.mcode_status =
        status("idle", if state == "error" { "The last task failed." } else { "The last task ended." });
    if matches!(state, "idle" | "error") {
        thread.latest_lifecycle_kind = if state == "idle" { "task_complete" } else { "failed" }.to_owned();
        thread.latest_lifecycle_at_ms = thread.updated_at_ms;
        thread.latest_task_ended_at_ms = thread.updated_at_ms;
    }
}

/// The background work of one session.
#[derive(Default)]
struct Background {
    commands: u32,
    agents: u32,
}

/// The subagents of a root session that the store keeps as sessions of their own.
struct Subagents {
    count: u32,
    updated_at_ms: f64,
}

/// The reader of the mcode store.
pub struct McodeReader<'a> {
    tools: McodeTools<'a>,
}

impl<'a> McodeReader<'a> {
    pub fn new(tools: McodeTools<'a>) -> Self {
        Self { tools }
    }

    pub fn load_store(&self, data_dir: &str, now_ms: i64) -> Result<Loaded, LoadError> {
        let database = mcode_store_file(data_dir);
        let is_store = match uninterrupted(|| fs::metadata(&database)).with_path("stat", &database) {
            Ok(info) => info.is_file(),
            Err(error) if error_code(&error) == "ENOENT" => false,
            Err(error) => return Err(error.into()),
        };
        if !is_store {
            let provider = ProviderState {
                installed: false,
                status: ProviderStatus::Missing,
                thread_count: Some(0),
                ..ProviderState::default()
            };
            return Ok(Loaded { provider, threads: Vec::new() });
        }
        let query = |sql: &str| (self.tools.query)(&database, sql);
        let since = now_ms - RECENT_MS;
        let sessions = query(&format!(
            "select session_id, workspace_dir, title, status, archived, created_at_ms, updated_at_ms,
      extra_data_json, history_relative_dir from local_runtime_sessions
      where parent_session_id is null and session_kind not in ('task', 'peek', 'cron') and visibility = 'visible'
      and updated_at_ms >= {since} order by updated_at_ms desc limit {MAX_THREADS};"
        ))?;
        let locks = query(&format!(
            "select session_id, owner_id, acquired_at_ms from local_runtime_session_locks
      where owner_kind = 'turn' and expires_at_ms > {now_ms};"
        ))?;
        let questions = query(
            "select session_id, max(created_at) as created_at from questionnaire_requests
      where status = 'pending' group by session_id;",
        )?;
        let live_locks: HashMap<&str, &Row> = locks
            .iter()
            .filter(|row| is_mcode_session_id(text(row, "session_id")) && self.owner_lives(row, "turn-lease"))
            .map(|row| (text(row, "session_id"), row))
            .collect();
        let questions: HashMap<&str, Option<f64>> =
            questions.iter().map(|row| (text(row, "session_id"), finite(row, "created_at"))).collect();
        let ids: Vec<&str> =
            sessions.iter().map(|row| text(row, "session_id")).filter(|id| is_mcode_session_id(id)).collect();
        let (background, subagents) = self.children(&ids, query)?;

        // The TUI ask_user tool ends the turn, so a waiting question often has no turn lock: check the hook record, then argv.
        let open_check = McodeOpenCheck::new(&self.tools);
        let focus_check = self.focus_check()?;
        let mut threads = Vec::new();
        for row in &sessions {
            let Some(mut thread) = mcode_thread(data_dir, row) else { continue };
            let id = thread.external_id.clone();
            if let Some(counts) = background.get(&id) {
                (thread.background_commands, thread.background_agents) = (counts.commands, counts.agents);
            }
            if let Some(children) = subagents.get(&id) {
                thread.embedded_subagent_count = children.count;
                thread.embedded_subagent_updated_at_ms = children.updated_at_ms;
            }
            let lock = live_locks.get(id.as_str());
            // A question row stays pending after mcode was killed, so only a session open in a live mcode shows it.
            let is_open = || lock.is_some() || open_check.is_open(&id);
            let question_at_ms =
                questions.get(id.as_str()).copied().flatten().filter(|_| !thread.archived && is_open());
            let updated_at_ms = thread.updated_at_ms;
            let lock_at_ms = lock.map(|lock| {
                let at_ms = lock.get("acquired_at_ms").map_or(0.0, js::number_of);
                if at_ms == 0.0 || at_ms.is_nan() { updated_at_ms } else { at_ms }
            });
            apply_status(&mut thread, text(row, "status"), lock_at_ms, question_at_ms, now_ms as f64);
            thread.can_focus = !thread.archived && focus_check(&id);
            threads.push(Arc::new(thread));
        }
        let provider = ProviderState { thread_count: Some(threads.len()), ..ProviderState::default() };
        Ok(Loaded { provider, threads })
    }

    /// The process in an owner ID `<kind>:<pid>:...` lives.
    fn owner_lives(&self, row: &Row, kind: &str) -> bool {
        let pid = || text(row, "owner_id").strip_prefix(kind)?.strip_prefix(':')?.split_once(':').map(|(pid, _)| pid);
        let pid = pid().filter(|pid| pid.bytes().all(|byte| byte.is_ascii_digit()));
        pid.and_then(|pid| pid.parse().ok()).is_some_and(|pid| (self.tools.is_alive)(pid))
    }

    /// The background work and the subagents of these root sessions.
    #[allow(clippy::type_complexity)]
    fn children(
        &self,
        ids: &[&str],
        query: impl Fn(&str) -> rusqlite::Result<Vec<Row>>,
    ) -> rusqlite::Result<(HashMap<String, Background>, HashMap<String, Subagents>)> {
        let (mut background, mut subagents) = (HashMap::<_, Background>::new(), HashMap::new());
        if ids.is_empty() {
            return Ok((background, subagents));
        }
        let roots = ids.iter().map(|id| format!("'{id}'")).collect::<Vec<_>>().join(", ");
        const RECORD: &str = "case when json_valid(record_json) then record_json end";
        // Only the owner ID leaves SQLite: record_json also holds the task description and the command. An older mcode has no background task
        // table.
        let tasks = query(&format!(
            "select owner_session_id, kind, json_extract({RECORD}, '$.metadata.runtimeOwnerId') as owner_id
        from local_runtime_background_tasks where is_deleted = 0 and status in ('queued', 'running', 'stopping')
        and kind in ('bash', 'subagent') and json_extract({RECORD}, '$.metadata.executionMode') is not 'foreground'
        and owner_session_id in ({roots});"
        ))
        .unwrap_or_default();
        let children = query(&format!(
            "with recursive tree(root_id, session_id) as (
          select parent_session_id, session_id from local_runtime_sessions where session_kind = 'task' and parent_session_id in ({roots})
          union all select tree.root_id, child.session_id from local_runtime_sessions child
          join tree on child.parent_session_id = tree.session_id where child.session_kind = 'task')
        select tree.root_id, count(*) as count, max(session.updated_at_ms) as updated_at_ms
        from tree join local_runtime_sessions session on session.session_id = tree.session_id group by tree.root_id;"
        ))?;
        // A killed mcode leaves its tasks running in the table, so only a task of a live owner process counts.
        for row in tasks.iter().filter(|row| self.owner_lives(row, "background-task")) {
            let counts = background.entry(text(row, "owner_session_id").to_owned()).or_default();
            *(if text(row, "kind") == "bash" { &mut counts.commands } else { &mut counts.agents }) += 1;
        }
        for row in &children {
            let number = |column| finite(row, column).unwrap_or(0.0);
            let children = Subagents { count: number("count") as u32, updated_at_ms: number("updated_at_ms") };
            subagents.insert(text(row, "root_id").to_owned(), children);
        }
        Ok((background, subagents))
    }

    /// Tells if a live session can come to the front: on Linux its kitty window (kitty remote control), on Windows the named Windows Terminal
    /// window that ASB opened it in.
    fn focus_check(&self) -> Result<impl Fn(&str) -> bool, LoadError> {
        let tools = &self.tools;
        let can_focus = match tools.platform {
            Platform::Linux => true,
            Platform::Windows => (tools.find_executable)("wt")?.is_some(),
            Platform::MacOs => false,
        };
        let records = OnceCell::new();
        Ok(move |id: &str| {
            if !can_focus {
                return false;
            }
            let records: &Vec<AgyRecord> = records.get_or_init(|| (tools.hook_records)(()));
            if tools.platform.is_windows() {
                return tools.windows_terminal(records, id).is_some();
            }
            tools.live_record(records, id).is_some_and(|record| record.focus_target(&tools.proc_dir).is_some())
        })
    }
}

impl SourceReader for McodeReader<'_> {
    fn load(&self, source: &ReaderSource, _scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        self.load_store(&source.data_dir, now_ms)
    }

    /// Nothing is cached.
    fn invalidate(&self, _change: Option<&FileChange>) {}

    fn retain_sources(&self, _sources: &[ReaderSource]) {}
}
