//! `test/mcode-data.test.mjs`, on made-up SQLite stores, with the states of the board read from the thread. The row of the board, the source
//! loader with its watch paths, and the open route are in the engine part. `maxCount` is not ported: only that test gives it.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::sync::{Arc, Mutex};

use asb_core::agy::records::AgyRecord;
use asb_core::focus::ProcessIdentity;
use asb_core::mcode::live::{mcode_data_dir, mcode_store_file};
use asb_core::mcode::rows::{McodeReader, McodeTools};
use asb_core::path;
use asb_core::platform::Platform;
use asb_core::reader::{Loaded, ProviderStatus};
use asb_core::sqlite::query_sqlite_json;
use asb_core::thread::{Thread, ThreadStatus};
use rusqlite::{Connection, params_from_iter, types::Value as Cell};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{at, env};

/// 2026-12-17T12:00:00Z
const NOW: i64 = 1_797_508_800_000;
const DAY: i64 = 86_400_000;

fn id(number: u32) -> String {
    format!("mvs_{number:032}")
}

/// The tools with no hook record, no live mcode, and no program; owner process 4242 lives.
pub fn closed_tools<'a>(platform: Platform) -> McodeTools<'a> {
    McodeTools {
        platform,
        proc_dir: "/none".to_owned(),
        records_dir: "/none".to_owned(),
        query: Box::new(|database, sql| query_sqlite_json(database, sql)),
        is_alive: Box::new(|pid| pid == 4242),
        hook_records: Box::new(|()| Vec::new()),
        start_of: Box::new(|_| None),
        live_sessions: Box::new(|()| Some(HashSet::new())),
        find_executable: Box::new(|_| Ok(None)),
        start: Box::new(|_, _, _| panic!("no program starts")),
    }
}

/// A made-up mcode store.
struct Store {
    folder: TempDir,
    database: Connection,
}

const TABLES: &str = "
    create table local_runtime_sessions (
      session_id text primary key, workspace_dir text, title text, status text, archived integer,
      visibility text, session_kind text, session_type text, parent_session_id text,
      created_at_ms integer, updated_at_ms integer, extra_data_json text,
      history_relative_dir text, columnar_version integer, record_json text
    );
    create table local_runtime_session_locks (
      session_id text primary key, owner_id text, owner_kind text, acquired_at_ms integer, expires_at_ms integer
    );
    create table questionnaire_requests (
      request_id text primary key, session_id text, status text, created_at integer, request_json text
    );";
const TASKS_TABLE: &str = "create table local_runtime_background_tasks (task_id integer primary key, owner_session_id text not null,
    kind text not null, status text not null, created_at_ms integer not null, updated_at_ms integer not null, ended_at_ms integer,
    record_json text not null, delivered_at_ms integer, is_deleted integer not null default 0);";

impl Store {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let file = mcode_store_file(folder.path().to_str().unwrap());
        fs::create_dir_all(path::dirname(&file)).unwrap();
        let database = Connection::open(file).unwrap();
        database.execute_batch(TABLES).unwrap();
        Self { folder, database }
    }

    fn insert(&self, table: &str, mut row: Value, changes: Value) {
        let row = row.as_object_mut().unwrap();
        row.extend(changes.as_object().unwrap().clone());
        let columns = row.keys().cloned().collect::<Vec<_>>().join(", ");
        let cells = row.values().map(|value| match value {
            Value::String(text) => Cell::Text(text.clone()),
            Value::Number(number) => Cell::Integer(number.as_i64().unwrap()),
            _ => Cell::Null,
        });
        let marks = vec!["?"; row.len()].join(", ");
        self.database
            .execute(&format!("insert into {table} ({columns}) values ({marks})"), params_from_iter(cells))
            .unwrap();
    }

    fn session(&self, number: u32, changes: Value) {
        let row = json!({
            "session_id": id(number), "workspace_dir": "/work/demo", "title": format!("Session {number}"), "status": "idle", "archived": 0,
            "visibility": "visible", "session_kind": "conversation", "session_type": "main", "parent_session_id": null,
            "created_at_ms": NOW - 60_000, "updated_at_ms": NOW - i64::from(number) * 1000, "extra_data_json": "{}",
            "history_relative_dir": format!("2026/12/17/session-{number}"), "columnar_version": 3, "record_json": "PRIVATE_RECORD",
        });
        self.insert("local_runtime_sessions", row, changes);
    }

    fn lock(&self, number: u32, changes: Value) {
        let row = json!({
            "session_id": id(number), "owner_id": "turn-lease:4242:instance.uuid", "owner_kind": "turn", "acquired_at_ms": NOW - 5000,
            "expires_at_ms": NOW + 60_000,
        });
        self.insert("local_runtime_session_locks", row, changes);
    }

    fn question(&self, number: u32) {
        let row = json!({
            "request_id": format!("question-{number}"), "session_id": id(number), "status": "pending", "created_at": NOW - 1000,
            "request_json": "PRIVATE_QUESTION",
        });
        self.insert("questionnaire_requests", row, json!({}));
    }

    /// A running task of the process `pid`.
    fn task(&self, number: u32, kind: &str, pid: u32, changes: Value) {
        let mut metadata =
            json!({ "command": "PRIVATE_COMMAND", "runtimeOwnerId": format!("background-task:{pid}:instance.uuid") });
        let mut changes = changes;
        if let Some(mode) = changes.as_object_mut().unwrap().remove("executionMode") {
            metadata["executionMode"] = mode;
        }
        let row = json!({
            "owner_session_id": id(number), "kind": kind, "status": "running", "created_at_ms": NOW - 9000, "updated_at_ms": NOW - 8000,
            "record_json": json!({ "description": "PRIVATE_TASK", "metadata": metadata }).to_string(), "is_deleted": 0,
        });
        self.insert("local_runtime_background_tasks", row, changes);
    }

    fn data_dir(&self) -> String {
        at(&self.folder, "")
    }

    fn load_with(&self, tools: McodeTools) -> BTreeMap<String, Arc<Thread>> {
        by_id(&McodeReader::new(tools).load_store(&self.data_dir(), NOW).unwrap())
    }

    fn load(&self) -> BTreeMap<String, Arc<Thread>> {
        self.load_with(closed_tools(Platform::Linux))
    }
}

pub fn by_id(loaded: &Loaded) -> BTreeMap<String, Arc<Thread>> {
    loaded.threads.iter().map(|thread| (thread.external_id.clone(), thread.clone())).collect()
}

fn state(thread: &Thread) -> &str {
    thread.mcode_status.as_ref().unwrap().state
}

#[test]
fn mcode_data_dir_follows_overrides_profiles_default_and_home_expansion() {
    let home = path::resolve(&path::current_dir().unwrap(), &["/home/someone"]);
    for (values, folder) in [
        (&[][..], ".minimax"),
        (&[("MINIMAX_PROFILE", "default")], ".minimax"),
        (&[("MINIMAX_PROFILE", "work")], ".minimax-work"),
        (&[("MINIMAX_PROFILE", "work"), ("MAVIS_DATA_DIR", " ~/legacy ")], "legacy"),
        (&[("MINIMAX_DATA_DIR", "~/current"), ("MAVIS_DATA_DIR", "/legacy"), ("MINIMAX_PROFILE", "work")], "current"),
    ] {
        assert_eq!(mcode_data_dir(&env(values), &home).unwrap(), path::join(&[&home, folder]), "{values:?}");
    }
}

#[test]
fn a_missing_database_is_not_installed_and_has_no_rows() {
    let folder = TempDir::new().unwrap();
    let loaded = McodeReader::new(closed_tools(Platform::Linux)).load_store(&at(&folder, ""), NOW).unwrap();
    let provider = &loaded.provider;
    assert_eq!((provider.installed, provider.status, &*provider.message), (false, ProviderStatus::Missing, ""));
    assert_eq!((provider.thread_count, loaded.threads.len()), (Some(0), 0));
}

#[test]
fn rows_use_only_main_visible_recent_sessions_and_safe_metadata() {
    let store = Store::new();
    store.session(
        1,
        json!({ "title": "  Fix the reader  ", "extra_data_json": "{\"effectiveModel\":\"moonshot/synthetic\"}" }),
    );
    store.session(2, json!({ "title": "", "history_relative_dir": "../outside" }));
    store.session(3, json!({ "title": "Child", "parent_session_id": id(1) }));
    store.session(4, json!({ "title": "Hidden", "visibility": "hidden" }));
    for (number, kind) in [(5, "peek"), (6, "task"), (7, "cron")] {
        store.session(number, json!({ "session_kind": kind }));
    }
    store.session(8, json!({ "title": "Old", "updated_at_ms": NOW - 7 * DAY - 1 }));
    store.session(9, json!({ "title": "Archived", "archived": 1, "extra_data_json": "{bad" }));
    store.session(10, json!({ "title": "Bad absolute history", "history_relative_dir": "/outside" }));
    let rows = store.load();
    assert_eq!(rows.keys().cloned().collect::<Vec<_>>(), [id(1), id(2), id(9), id(10)]);
    let ended_at_ms = (NOW - 1000) as f64;
    let wanted = Thread {
        id: format!("mcode:{}", id(1)),
        external_id: id(1),
        provider: "mcode".to_owned(),
        provider_label: "MiniMax Code".to_owned(),
        source: "mcode".to_owned(),
        surface: "cli".to_owned(),
        title: "Fix the reader".to_owned(),
        cwd: "/work/demo".to_owned(),
        project_name: "demo".to_owned(),
        model: "moonshot/synthetic".to_owned(),
        created_at_ms: (NOW - 60_000) as f64,
        updated_at_ms: ended_at_ms,
        transcript_activity_at_ms: ended_at_ms,
        lifecycle_running: Some(false),
        mcode_status: Some(ThreadStatus { state: "idle", reason: "The last task ended.".to_owned() }),
        latest_lifecycle_kind: "task_complete".to_owned(),
        latest_lifecycle_at_ms: ended_at_ms,
        latest_task_ended_at_ms: ended_at_ms,
        mcode_history_file: Some(path::join(&[&store.data_dir(), "v2/sessions/2026/12/17/session-1/messages.jsonl"])),
        ..Thread::default()
    };
    assert_eq!(*rows[&id(1)], wanted);
    assert_eq!(rows[&id(2)].title, "MiniMax Code session 00000000");
    assert_eq!((&rows[&id(2)].mcode_history_file, &rows[&id(10)].mcode_history_file), (&None, &None));
    assert_eq!((rows[&id(9)].archived, &*rows[&id(9)].model), (true, ""));
    assert!(!format!("{rows:?}").contains("PRIVATE_RECORD"));
}

#[test]
fn statuses_follow_live_locks_and_terminal_session_states() {
    let store = Store::new();
    for (number, status) in [
        (1, "started"),
        (2, "started"),
        (3, "started"),
        (4, "idle"),
        (5, "error"),
        (6, "aborted"),
        (7, "interrupted"),
        (8, "started"),
    ] {
        store.session(number, json!({ "status": status }));
    }
    store.lock(1, json!({}));
    store.lock(2, json!({ "owner_id": "turn-lease:4343:instance.uuid" }));
    store.lock(8, json!({ "owner_id": "not-a-turn-owner" }));
    let rows = store.load();
    let states: Vec<&str> = rows.values().map(|row| state(row)).collect();
    assert_eq!(states, ["working", "unknown", "unknown", "idle", "idle", "idle", "idle", "unknown"]);
    let working = &rows[&id(1)];
    let shown = (working.lifecycle_running, working.agent_started_at_ms, working.live);
    assert_eq!(shown, (Some(true), (NOW - 5000) as f64, true));
    for number in [2, 3, 8] {
        let row = &rows[&id(number)];
        let reason = "The last turn did not end, and no live MiniMax Code process holds it.";
        assert_eq!((row.lifecycle_running, &*row.mcode_status.as_ref().unwrap().reason), (None, reason));
    }
    let kinds: Vec<&str> = (4..=7).map(|number| rows[&id(number)].latest_lifecycle_kind.as_str()).collect();
    assert_eq!(kinds, ["task_complete", "failed", "", ""]);
    assert_eq!(rows[&id(5)].mcode_status.as_ref().unwrap().reason, "The last task failed.");
}

fn waiting() -> Option<ThreadStatus> {
    Some(ThreadStatus { state: "waiting", reason: "The current tool is waiting for an answer.".to_owned() })
}

#[test]
fn a_pending_question_with_a_live_turn_overrides_the_stored_terminal_state_without_reading_its_text() {
    let store = Store::new();
    store.session(1, json!({}));
    store.lock(1, json!({}));
    store.question(1);
    let answered =
        json!({ "request_id": "answered", "session_id": id(1), "status": "answered", "created_at": NOW + 1000 });
    store.insert("questionnaire_requests", answered, json!({ "request_json": "PRIVATE_QUESTION" }));
    let row = &store.load()[&id(1)];
    assert_eq!(row.mcode_status, waiting());
    let at_ms = (NOW - 1000) as f64;
    assert_eq!((row.user_question_blocking, row.awaiting_user_input, &*row.latest_lifecycle_kind), (true, true, ""));
    assert_eq!((row.latest_user_question_at_ms, row.latest_blocking_question_at_ms), (at_ms, at_ms));
    // The question state sets no process check.
    assert_eq!((row.live, row.cli_process_check_at_ms, row.agent_activity_at_ms), (false, 0.0, Some(at_ms)));
    assert!(!format!("{row:?}").contains("PRIVATE_QUESTION"));
}

#[test]
fn a_pending_question_without_a_live_turn_or_in_an_archived_session_does_not_wait() {
    let store = Store::new();
    store.session(1, json!({}));
    store.session(2, json!({ "status": "started", "archived": 1 }));
    store.lock(2, json!({}));
    store.session(3, json!({ "status": "started" }));
    store.lock(3, json!({ "owner_id": "turn-lease:4343:instance.uuid" }));
    for number in [1, 2, 3] {
        store.question(number);
    }
    let rows = store.load();
    assert_eq!(rows.values().map(|row| state(row)).collect::<Vec<_>>(), ["idle", "working", "unknown"]);
    assert!(!rows.values().any(|row| row.awaiting_user_input));
}

fn hook_record(number: u32, pid: u32, start_ticks: &str, state_at_ms: i64) -> AgyRecord {
    AgyRecord {
        conversation_id: id(number),
        process: Some(ProcessIdentity { pid, start_ticks: start_ticks.to_owned() }),
        state_at_ms: state_at_ms as f64,
        ..AgyRecord::default()
    }
}

/// The tools with these hook records, where mcode 5151 lives.
fn hook_tools<'a>(records: Vec<AgyRecord>, sessions: &[String]) -> McodeTools<'a> {
    let sessions: HashSet<String> = sessions.iter().cloned().collect();
    McodeTools {
        is_alive: Box::new(|_| false),
        hook_records: Box::new(move |()| records.clone()),
        start_of: Box::new(|pid| (pid == 5151).then(|| "777".to_owned())),
        live_sessions: Box::new(move |()| Some(sessions.clone())),
        ..closed_tools(Platform::Linux)
    }
}

#[test]
fn a_pending_question_waits_without_a_turn_lock_when_a_live_mcode_has_session_in_its_argv() {
    let store = Store::new();
    store.session(1, json!({}));
    store.question(1);
    assert_eq!(store.load_with(hook_tools(Vec::new(), &[id(1)]))[&id(1)].mcode_status, waiting());
}

#[test]
fn a_pending_question_waits_without_a_turn_lock_when_its_hook_record_matches_a_live_mcode() {
    let store = Store::new();
    store.session(1, json!({}));
    store.question(1);
    let rows = store.load_with(hook_tools(vec![hook_record(1, 5151, "777", 0)], &[]));
    assert_eq!((&rows[&id(1)].mcode_status, rows[&id(1)].awaiting_user_input), (&waiting(), true));
}

#[test]
fn a_pending_question_with_a_stale_hook_record_or_in_an_archived_session_does_not_wait() {
    let store = Store::new();
    for (number, archived) in [(1, 0), (2, 0), (3, 1)] {
        store.session(number, json!({ "archived": archived }));
        store.question(number);
    }
    let records = vec![hook_record(1, 6060, "777", 0), hook_record(2, 5151, "778", 0), hook_record(3, 5151, "777", 0)];
    let rows = store.load_with(hook_tools(records, &[id(3)]));
    assert!(rows.len() == 3 && rows.values().all(|row| state(row) == "idle" && !row.awaiting_user_input));
}

#[test]
fn of_two_records_of_one_mcode_process_only_the_newer_one_is_open_resume() {
    let store = Store::new();
    for number in [1, 2] {
        store.session(number, json!({}));
        store.question(number);
    }
    let records = vec![hook_record(1, 5151, "777", NOW - 9000), hook_record(2, 5151, "777", NOW - 2000)];
    let rows = store.load_with(hook_tools(records, &[]));
    assert_eq!((state(&rows[&id(1)]), state(&rows[&id(2)])), ("idle", "waiting"));
}

#[test]
fn only_a_pending_question_without_a_turn_lock_checks_processes_also_on_windows() {
    let store = Store::new();
    store.session(1, json!({}));
    store.session(2, json!({ "status": "started" }));
    store.lock(2, json!({}));
    store.session(3, json!({}));
    store.lock(3, json!({}));
    store.question(3);
    let calls = Mutex::new(Vec::new());
    let tools = |platform| McodeTools {
        hook_records: Box::new(|()| {
            calls.lock().unwrap().push("records");
            Vec::new()
        }),
        start_of: Box::new(|_| panic!("no record has a process")),
        live_sessions: Box::new(|()| {
            calls.lock().unwrap().push("sessions");
            Some(HashSet::new())
        }),
        ..closed_tools(platform)
    };
    let states = store.load_with(tools(Platform::Linux));
    assert_eq!(states.values().map(|row| state(row)).collect::<Vec<_>>(), ["idle", "working", "waiting"]);
    // The Linux kitty focus reads the hook records once per scan.
    assert_eq!(std::mem::take(&mut *calls.lock().unwrap()), ["records"]);
    store.session(4, json!({}));
    store.question(4);
    assert_eq!(state(&store.load_with(tools(Platform::Windows))[&id(4)]), "idle");
    assert_eq!(*calls.lock().unwrap(), ["records", "sessions"]);
}

#[test]
fn live_background_commands_and_subagents_count_on_the_root_row_without_their_text() {
    let store = Store::new();
    store.database.execute_batch(TASKS_TABLE).unwrap();
    for number in [1, 2, 3] {
        store.session(number, json!({}));
    }
    store.task(1, "bash", 4242, json!({}));
    store.task(1, "bash", 4242, json!({ "status": "queued" }));
    store.task(1, "subagent", 4242, json!({ "status": "stopping", "executionMode": "background" }));
    store.task(1, "subagent", 4242, json!({ "executionMode": "foreground" }));
    store.task(1, "bash", 4343, json!({}));
    store.task(1, "subagent", 4343, json!({}));
    for status in ["succeeded", "failed", "canceled", "lost"] {
        store.task(1, "bash", 4242, json!({ "status": status }));
    }
    store.task(1, "bash", 4242, json!({ "is_deleted": 1 }));
    store.task(1, "monitor", 4242, json!({}));
    store.task(1, "bash", 4242, json!({ "record_json": "{bad" }));
    let other_owner = json!({ "metadata": { "runtimeOwnerId": "turn-lease:4242:instance.uuid" } }).to_string();
    store.task(1, "bash", 4242, json!({ "record_json": other_owner }));
    store.task(2, "subagent", 4242, json!({}));
    store.task(3, "bash", 4343, json!({}));
    let rows = store.load();
    let counts: Vec<(u32, u32)> = rows.values().map(|row| (row.background_commands, row.background_agents)).collect();
    assert_eq!(counts, [(2, 1), (0, 1), (0, 0)]);
    let text = format!("{rows:?}");
    assert!(!text.contains("PRIVATE_") && !text.contains("instance.uuid"));
}

#[test]
fn subagent_sessions_nested_under_a_root_count_as_embedded_subagents() {
    let store = Store::new();
    store.session(1, json!({}));
    store.session(2, json!({}));
    for (number, kind, parent, age_ms) in [
        (11, "task", 1, 500),
        (12, "task", 11, 200),
        (13, "task", 12, 700),
        (14, "peek", 1, 100),
        (15, "cron", 1, 0),
        (16, "task", 14, 0),
    ] {
        store.session(
            number,
            json!({ "session_kind": kind, "parent_session_id": id(parent), "updated_at_ms": NOW - age_ms }),
        );
    }
    let rows = store.load();
    let children = |number| {
        let row = &rows[&id(number)];
        (row.embedded_subagent_count, row.embedded_subagent_updated_at_ms)
    };
    assert_eq!((children(1), children(2)), ((3, (NOW - 200) as f64), (0, 0.0)));
}

#[test]
fn a_database_without_the_background_task_table_has_no_counts_and_no_error() {
    let store = Store::new();
    store.session(1, json!({}));
    let loaded = McodeReader::new(closed_tools(Platform::Linux)).load_store(&store.data_dir(), NOW).unwrap();
    assert_eq!((loaded.provider.status, loaded.provider.thread_count), (ProviderStatus::Ready, Some(1)));
    let row = &loaded.threads[0];
    assert_eq!((row.background_commands, row.background_agents, row.embedded_subagent_count), (0, 0, 0));
}

/// "maxCount keeps the newest rows ...": the newest 500 rows of the statement, and a bad one of them is skipped.
#[test]
fn the_newest_500_rows_count_and_one_bad_row_is_skipped() {
    let store = Store::new();
    store.database.execute_batch("begin").unwrap();
    for number in 1..=501 {
        store.session(number, json!({}));
    }
    store.insert("local_runtime_sessions", json!({ "session_id": "bad-id" }), json!({
        "workspace_dir": "/work/demo", "status": "idle", "archived": 0, "visibility": "visible", "session_kind": "conversation",
        "updated_at_ms": NOW,
    }));
    store.database.execute_batch("commit").unwrap();
    let rows = McodeReader::new(closed_tools(Platform::Linux)).load_store(&store.data_dir(), NOW).unwrap().threads;
    let ids: Vec<&str> = rows.iter().map(|row| row.external_id.as_str()).collect();
    assert_eq!(ids, (1..=499).map(id).collect::<Vec<_>>());
}

/// Not in a baseline test: an empty question time is time 0, a text that is no number is no question, and a waiting row of a turn that works
/// keeps none of the turn fields (RAM-301, RAM-302).
#[test]
fn a_question_with_an_empty_time_waits_and_a_waiting_row_has_no_turn_fields() {
    let store = Store::new();
    for number in [1, 2] {
        store.session(number, json!({ "status": "started" }));
        store.lock(number, json!({}));
    }
    for (number, created_at) in [(1, Value::Null), (2, "2026-01-01".into())] {
        let row =
            json!({ "request_id": number, "session_id": id(number), "status": "pending", "created_at": created_at });
        store.insert("questionnaire_requests", row, json!({}));
    }
    let rows = store.load();
    let row = &rows[&id(1)];
    assert_eq!((state(row), row.latest_user_question_at_ms, row.updated_at_ms), ("waiting", 0.0, (NOW - 1000) as f64));
    assert_eq!((row.live, row.agent_started_at_ms, row.cli_process_check_at_ms), (false, 0.0, 0.0));
    assert_eq!((&*row.latest_lifecycle_kind, row.latest_task_ended_at_ms), ("", 0.0));
    assert_eq!((state(&rows[&id(2)]), rows[&id(2)].awaiting_user_input), ("working", false));
}

/// kitty is on Linux only.
#[cfg(unix)]
mod kitty {
    use asb_core::mcode::live::read_mcode_records;
    use asb_core::mcode::rows::{MCODE_KITTY_FOCUS_ERROR, focus_mcode_in_kitty};
    use asb_core::opener::OpenError;
    use asb_core::process::RunError;

    use super::*;
    use crate::part_agy_mcode::place::{Calls, Place, kitty_tools, live_record, start_of};

    /// Hook records of mcode 400 in kitty 300, and of mcode 500 without a kitty.
    fn kitty_place(records: &[(u32, Value)]) -> Place {
        let place = Place::new(&[(300, "kitty", 1), (400, "node", 300), (500, "node", 1)]);
        for (number, changes) in records {
            let mut record = live_record(&id(*number));
            record["state"] = "working".into();
            record["kittyWindowId"] = "7".into();
            place.put(&id(*number), record, changes.clone());
        }
        place
    }

    #[test]
    fn on_linux_a_live_session_with_a_kitty_window_can_focus_a_dead_process_or_a_bad_kitty_target_cannot() {
        let store = Store::new();
        for number in 1..=4 {
            store.session(number, json!({ "status": "started", "archived": u32::from(number == 4) }));
            store.lock(number, json!({}));
        }
        // 2: the process ended (other start ticks); 3: mcode 500 has no kitty ancestor; 4: archived.
        let place = kitty_place(&[
            (1, json!({})),
            (2, json!({ "agyStartTicks": "1" })),
            (3, json!({ "agyPid": 500, "agyStartTicks": "88" })),
            (4, json!({})),
        ]);
        let records = read_mcode_records(&place.records, &place.home());
        assert_eq!(records.len(), 4);
        let rows = store.load_with(McodeTools {
            records_dir: place.records.clone(),
            proc_dir: place.proc.clone(),
            hook_records: Box::new(move |()| records.clone()),
            start_of: Box::new(start_of),
            ..closed_tools(Platform::Linux)
        });
        assert_eq!(rows.values().map(|row| row.can_focus).collect::<Vec<_>>(), [true, false, false, false]);
        assert_eq!(state(&rows[&id(1)]), "working");
    }

    #[test]
    fn focus_mcode_in_kitty_checks_the_record_again_and_fails_with_one_error() {
        let place = kitty_place(&[(1, json!({}))]);
        let (calls, unused) = (Calls::default(), Calls::default());
        let tools = |start_of: fn(u32) -> Option<String>| {
            let mut tools =
                kitty_tools(&place.home(), &place.proc, &unused, || panic!("no screen"), |_, _| panic!("no key"));
            tools.start_of = Box::new(start_of);
            tools
        };
        let focus = |id: &str, start_of, exec: &dyn Fn(&[&str]) -> Result<String, RunError>| {
            focus_mcode_in_kitty(&place.records, id, &tools(start_of), exec)
        };
        let windows =
            json!([{ "id": 1, "wm_class": "kitty", "tabs": [{ "windows": [{ "id": 7, "title": "minimax-code" }] }] }])
                .to_string();
        let exec = |args: &[&str]| {
            calls.add(args, None);
            Ok(if args.contains(&"ls") { windows.clone() } else { String::new() })
        };
        let focused = focus(&id(1), start_of, &exec).unwrap();
        assert_eq!((focused.kitty_pid, focused.title.as_deref()), (Some(300), Some("minimax-code")));
        assert_eq!(calls.take()[0], ["@", "--to", "unix:@kitty-300", "focus-window", "--match", "id:7"]);
        let error = Err(OpenError(MCODE_KITTY_FOCUS_ERROR.to_owned()));
        assert_eq!(focus(&id(1), |_| Some("1".to_owned()), &exec), error);
        assert_eq!(focus(&id(2), start_of, &exec), error);
        assert_eq!(focus("../x", start_of, &exec), error);
        assert_eq!(calls.take().len(), 0);
        assert_eq!(focus(&id(1), start_of, &|_| Err(RunError::default())), error);
    }
}
