//! `test/opencode-data.test.mjs`, up to the threads. The rows of `buildSwitchboardDashboard` in seven of these tests, and the
//! `nextStatusCheckAtMs` of "OpenCode background counts end 24 hours ...", are part 2A.

use std::fs;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use asb_core::js::{self, date_parse};
use asb_core::opencode::rows::{OpenCodeReader, default_open_code_state_dir, open_code_bridge_id};
use asb_core::reader::{FileChange, FileScan, Loaded, ProviderState, ProviderStatus, ReaderSource, SourceReader};
use asb_core::sqlite::query_sqlite_json;
use asb_core::thread::{IncomingMessage, Thread, ThreadWaits};
use rusqlite::{Connection, ToSql, params_from_iter};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{thread, write_file};
use crate::support::{at, env};

const MINUTE: i64 = 60 * 1000;
const HOUR: i64 = 60 * MINUTE;
const SESSION_COLUMNS: [&str; 13] = [
    "id",
    "project_id",
    "parent_id",
    "slug",
    "directory",
    "title",
    "time_created",
    "time_updated",
    "time_archived",
    "time_suspended",
    "time_idle",
    "time_viewed",
    "idle_outcome",
];
const PART_COLUMNS: [&str; 8] =
    ["message_id", "session_id", "ordinal", "type", "call_id", "time_created", "time_updated", "data"];
const SECRET: &str = "fake-token-do-not-read";
const PROMPT: &str = "private prompt text";

fn now() -> i64 {
    date_parse("2026-10-19T12:00:00Z").unwrap()
}

fn create_table(database: &Connection, name: &str, columns: &[&str]) {
    let kind = |column: &str| if column.starts_with("time_") { "integer" } else { "text" };
    let columns: Vec<String> = columns.iter().map(|column| format!("{column} {}", kind(column))).collect();
    database.execute_batch(&format!("create table {name} ({})", columns.join(", "))).unwrap();
}

/// The tables of OpenCode with no session, and a table with a token.
fn create_database(folder: &TempDir, session_columns: &[&str], part_columns: &[&str]) -> Connection {
    let database = Connection::open(at(folder, "opencode.db")).unwrap();
    if !session_columns.is_empty() {
        create_table(&database, "session_v2", session_columns);
    }
    let message = ["id", "session_id", "type", "seq", "time_created", "time_updated", "data"];
    create_table(&database, "session_message", &message);
    if !part_columns.is_empty() {
        create_table(&database, "session_part", part_columns);
    }
    create_table(&database, "account", &["id", "access_token"]);
    insert(&database, "account", &json!({ "id": "acc_1", "access_token": SECRET }));
    database
}

fn database(folder: &TempDir) -> Connection {
    create_database(folder, &SESSION_COLUMNS, &[])
}

fn insert(database: &Connection, table: &str, row: &Value) {
    let row = row.as_object().unwrap();
    let columns: Vec<&str> = row.keys().map(String::as_str).collect();
    let values = row.values().map(|value| -> Box<dyn ToSql> {
        match value {
            Value::Null => Box::new(None::<i64>),
            Value::Number(number) => Box::new(number.as_i64().unwrap()),
            value => Box::new(value.as_str().unwrap().to_owned()),
        }
    });
    let marks = vec!["?"; columns.len()].join(", ");
    let sql = format!("insert into {table} ({}) values ({marks})", columns.join(", "));
    database.execute(&sql, params_from_iter(values)).unwrap();
}

/// A session of two hours ago with these other columns.
fn add_session(database: &Connection, id: &str, columns: &Value) {
    let mut row = json!({ "id": id, "directory": "/work/app", "time_created": now() - 2 * HOUR, "time_updated": now() - 2 * HOUR });
    row.as_object_mut().unwrap().extend(columns.as_object().unwrap().clone());
    insert(database, "session_v2", &row);
}

/// A JSON value, or a text as it is.
fn data(value: &Value) -> String {
    value.as_str().map_or_else(|| js::stringify(value), str::to_owned)
}

fn add_message(database: &Connection, session_id: &str, kind: &str, value: &Value, at_ms: i64) {
    let row = json!({ "session_id": session_id, "type": kind, "time_created": at_ms, "time_updated": at_ms, "data": data(value) });
    insert(database, "session_message", &row);
}

fn add_part(database: &Connection, session_id: &str, value: &Value, at_ms: i64) {
    let row = json!({ "session_id": session_id, "type": "tool", "time_created": at_ms, "time_updated": at_ms, "data": data(value) });
    insert(database, "session_part", &row);
}

fn shell(shell_id: &str) -> Value {
    json!({ "type": "tool", "id": format!("call_{shell_id}"), "name": "shell", "state": { "status": "completed",
        "input": { "command": PROMPT }, "metadata": { "shellID": shell_id, "status": "running" } } })
}

/// A subagent call that runs, with its `background` input.
fn subagent(session_id: &str, background: bool) -> Value {
    json!({ "type": "tool", "id": format!("call_{session_id}"), "name": "subagent", "state": { "status": "running",
        "input": { "prompt": PROMPT, "background": background }, "metadata": { "sessionID": session_id } } })
}

fn shell_end(database: &Connection, session_id: &str, shell_id: &str) {
    let value = json!({ "text": PROMPT, "metadata": { "source": "shell", "shellID": shell_id, "state": "completed", "exit": 0 } });
    add_message(database, session_id, "synthetic", &value, now() - MINUTE);
}

fn dir(folder: &TempDir) -> &str {
    folder.path().to_str().unwrap()
}

fn load(reader: &OpenCodeReader, folder: &TempDir, now_ms: i64) -> Loaded {
    reader.load_sessions(dir(folder), "", now_ms, 0).unwrap()
}

/// A reader that keeps the text of each statement.
fn recording_reader(state_dir: &str) -> (OpenCodeReader, Arc<Mutex<Vec<String>>>) {
    let statements: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut reader = OpenCodeReader::new(state_dir);
    let kept = statements.clone();
    reader.query = Box::new(move |file, sql| {
        kept.lock().unwrap().push(sql.to_owned());
        query_sqlite_json(file, sql)
    });
    (reader, statements)
}

fn count(statements: &Mutex<Vec<String>>) -> usize {
    statements.lock().unwrap().len()
}

fn is_same(a: &Loaded, b: &Loaded) -> bool {
    a.provider == b.provider
        && a.threads.len() == b.threads.len()
        && a.threads.iter().zip(&b.threads).all(|(a, b)| Arc::ptr_eq(a, b))
}

#[test]
fn open_code_roots_map_to_threads_and_rows_with_states_outcomes_unread_archive_and_subagents() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    let now = now();
    let text = json!({ "text": PROMPT });
    let working = json!({ "title": "Working session", "slug": "brave-otter", "time_suspended": now - 10 * MINUTE, "time_idle": now - HOUR,
        "idle_outcome": "succeeded", "time_viewed": now - HOUR });
    add_session(&db, "ses_working", &working);
    add_message(&db, "ses_working", "assistant", &text, now - 2 * MINUTE);
    add_session(&db, "ses_child", &json!({ "parent_id": "ses_working", "title": "Child", "slug": "tiny-crab" }));
    add_message(&db, "ses_child", "assistant", &text, now - MINUTE);
    add_session(
        &db,
        "ses_stale",
        &json!({ "title": "Stale claim", "slug": "old-whale", "time_suspended": now - 9 * HOUR }),
    );
    add_message(&db, "ses_stale", "assistant", &text, now - 8 * HOUR);
    let done =
        json!({ "title": "Done", "slug": "calm-squid", "time_idle": now - 5 * MINUTE, "idle_outcome": "succeeded" });
    add_session(&db, "ses_done", &done);
    let failed = json!({ "title": "Failed", "slug": "red-fox", "time_idle": now - 6 * MINUTE, "idle_outcome": "failed",
        "time_viewed": now - MINUTE });
    add_session(&db, "ses_failed", &failed);
    let stopped = json!({ "title": "Stopped", "slug": "still-pond", "time_idle": now - 7 * MINUTE, "idle_outcome": "interrupted",
        "time_viewed": now - 8 * MINUTE });
    add_session(&db, "ses_stopped", &stopped);
    add_session(&db, "ses_new", &json!({ "title": "", "slug": "quiet-moth" }));
    let archived = json!({ "title": "Archived", "slug": "gray-owl", "time_idle": now - 3 * HOUR, "idle_outcome": "succeeded",
        "time_viewed": now - 2 * HOUR, "time_archived": now - HOUR });
    add_session(&db, "ses_archived", &archived);
    drop(db);

    let (reader, statements) = recording_reader("");
    let loaded = load(&reader, &folder, now);
    assert_eq!(loaded.provider, ProviderState { thread_count: Some(7), ..ProviderState::default() });
    assert!(loaded.threads.iter().all(|thread| thread.id != "ses_child"));
    let wanted = Thread {
        id: "ses_working".into(),
        external_id: "ses_working".into(),
        provider: "opencode".into(),
        source: "opencode-db".into(),
        title: "Working session".into(),
        cwd: "/work/app".into(),
        created_at_ms: (now - 2 * HOUR) as f64,
        updated_at_ms: (now - MINUTE) as f64,
        embedded_subagent_count: 1,
        lifecycle_running: Some(true),
        agent_started_at_ms: (now - 10 * MINUTE) as f64,
        agent_activity_at_ms: Some((now - MINUTE) as f64),
        latest_lifecycle_kind: "task_complete".into(),
        latest_lifecycle_at_ms: (now - HOUR) as f64,
        latest_task_ended_at_ms: (now - HOUR) as f64,
        native_unread: Some(false),
        read_status: "read".into(),
        ..Thread::default()
    };
    assert_eq!(*thread(&loaded, "ses_working"), wanted);
    let new = thread(&loaded, "ses_new");
    assert_eq!((&*new.title, new.native_unread, &*new.read_status), ("quiet-moth", None, "unknown"));
    assert_eq!(new.lifecycle_running, Some(false));
    assert_eq!(thread(&loaded, "ses_done").read_status, "unread");
    assert_eq!(thread(&loaded, "ses_stopped").native_unread, Some(true));
    assert_eq!(thread(&loaded, "ses_stopped").latest_lifecycle_kind, "turn_aborted");
    assert_eq!(thread(&loaded, "ses_failed").latest_lifecycle_kind, "failed");
    assert!(thread(&loaded, "ses_archived").archived);
    let text = format!("{loaded:?}");
    assert!(!text.contains(SECRET) && !text.contains(PROMPT));

    // Only the background count query and the quota query read message data, inside SQLite: they return IDs, kinds, counts, and one
    // error type.
    let word = |sql: &str, words: &[&str]| {
        let mut parts = sql.split(|char: char| !char.is_ascii_alphanumeric() && char != '_');
        parts.any(|part| words.contains(&part.to_ascii_lowercase().as_str()))
    };
    for sql in &*statements.lock().unwrap() {
        assert!(!word(sql, &["account", "control_account", "credential", "kv"]), "{sql}");
        let reads_data = sql.starts_with("with tool_parts as (")
            || sql.starts_with("select s.id as id, json_extract(case when json_valid(m.data) then m.data end, '$.error.type') as error_type");
        assert_eq!(word(sql, &["data"]), reads_data, "{sql}");
    }
    assert!(statements.lock().unwrap().iter().any(|sql| sql.contains("from session_message")));
}

#[test]
fn open_code_rows_count_open_background_shells_and_busy_background_subagents() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    let now = now();
    let message = |session_id: &str, value: Value| add_message(&db, session_id, "assistant", &value, now - MINUTE);
    // A foreground shell in progress has no shell ID.
    let foreground = json!({ "type": "tool", "name": "shell", "state": { "status": "running", "input": { "command": PROMPT },
        "metadata": {} } });
    let mut background = shell("sh_open1");
    background["state"]["input"]["background"] = json!(true);
    let mut error = shell("sh_error");
    error["state"]["status"] = json!("error");
    for id in ["ses_main", "ses_quiet", "ses_old"] {
        add_session(&db, id, &json!({ "title": id, "time_idle": now - HOUR }));
    }
    // Two open shells (one that OpenCode moved to the background with no input background), one ended shell, a shell in the foreground,
    // and a shell with an error in the root; one open shell in a child.
    let content =
        json!([{ "type": "text", "text": PROMPT }, background, shell("sh_auto"), shell("sh_ended"), foreground, error]);
    message("ses_main", json!({ "content": content }));
    shell_end(&db, "ses_main", "sh_ended");
    add_session(&db, "ses_busy", &json!({ "parent_id": "ses_main", "time_suspended": now - MINUTE }));
    add_session(&db, "ses_idle", &json!({ "parent_id": "ses_main", "time_idle": now - MINUTE }));
    // A foreground subagent call also suspends its child, so only a background call counts.
    add_session(&db, "ses_fore", &json!({ "parent_id": "ses_main", "time_suspended": now - MINUTE }));
    let calls = json!([subagent("ses_busy", true), subagent("ses_idle", true), subagent("ses_fore", false)]);
    message("ses_main", json!({ "content": calls }));
    message("ses_busy", json!({ "content": [shell("sh_open2")] }));
    // An end in another session does not end a shell; a shell or subagent call older than the 24-hour window does not count.
    message("ses_quiet", json!({ "content": [shell("sh_other")] }));
    shell_end(&db, "ses_main", "sh_other");
    add_message(&db, "ses_old", "assistant", &json!({ "content": [shell("sh_old")] }), now - 25 * HOUR);
    add_session(&db, "ses_old_child", &json!({ "parent_id": "ses_old", "time_suspended": now - MINUTE }));
    add_message(&db, "ses_old", "assistant", &json!({ "content": [subagent("ses_old_child", true)] }), now - 25 * HOUR);
    // A message that is not valid JSON does not fail the load.
    message(
        "ses_quiet",
        json!(r#"{"content": [{"type": "tool", "name": "shell", "state": {"metadata": {"shellID": "sh_bad""#),
    );
    add_message(
        &db,
        "ses_quiet",
        "synthetic",
        &json!(r#"{"metadata": {"source": "shell", "shellID": "sh_other""#),
        now - MINUTE,
    );
    drop(db);
    let loaded = load(&OpenCodeReader::new(""), &folder, now);
    let counts = |id: &str| (thread(&loaded, id).background_commands, thread(&loaded, id).background_agents);
    assert_eq!(loaded.threads.len(), 3);
    assert_eq!([counts("ses_main"), counts("ses_quiet"), counts("ses_old")], [(3, 1), (1, 0), (0, 0)]);
    assert!(!format!("{loaded:?}").contains(PROMPT));
}

#[test]
fn open_code_counts_background_agents_and_shells_from_session_part_tool_rows() {
    let folder = TempDir::new().unwrap();
    let db = create_database(&folder, &SESSION_COLUMNS, &PART_COLUMNS);
    let now = now();
    let subagent = |session_id: &str, status: &str| {
        json!({ "type": "tool", "name": "subagent", "state": { "status": status, "input": { "agent": "build", "prompt": PROMPT },
            "metadata": { "sessionID": session_id, "status": "running" } } })
    };
    for id in ["ses_main", "ses_shell", "ses_none", "ses_fg"] {
        add_session(&db, id, &json!({ "title": id, "time_idle": now - HOUR }));
    }
    add_session(&db, "ses_busy", &json!({ "parent_id": "ses_main", "time_suspended": now - MINUTE }));
    add_session(&db, "ses_idle", &json!({ "parent_id": "ses_none", "time_idle": now - MINUTE }));
    add_part(&db, "ses_main", &subagent("ses_busy", "completed"), now - MINUTE);
    // A resumed subagent: one child, two parts.
    add_part(&db, "ses_main", &subagent("ses_busy", "completed"), now - 2 * MINUTE);
    add_part(&db, "ses_main", &subagent("ses_idle", "completed"), now - MINUTE);
    // A foreground subagent that runs now, so its busy child does not count.
    add_session(&db, "ses_fg_child", &json!({ "parent_id": "ses_fg", "time_suspended": now - MINUTE }));
    add_part(&db, "ses_fg", &subagent("ses_fg_child", "running"), now - MINUTE);
    add_part(&db, "ses_shell", &shell("sh_open"), now - MINUTE);
    // The same shell also in the message content (a database that OpenCode moved to 2.4): it counts once.
    add_message(&db, "ses_shell", "assistant", &json!({ "content": [shell("sh_open")] }), now - MINUTE);
    add_part(&db, "ses_shell", &shell("sh_ended"), now - MINUTE);
    shell_end(&db, "ses_shell", "sh_ended");
    add_part(&db, "ses_shell", &shell("sh_old"), now - 25 * HOUR);
    let broken = json!(r#"{"type":"tool","name":"shell","state":{"metadata":{"shellID":"sh_bad""#);
    add_part(&db, "ses_shell", &broken, now - MINUTE);
    drop(db);
    let loaded = load(&OpenCodeReader::new(""), &folder, now);
    let counts = |id: &str| (thread(&loaded, id).background_commands, thread(&loaded, id).background_agents);
    let ids = ["ses_main", "ses_shell", "ses_none", "ses_fg"];
    assert_eq!(ids.map(counts), [(0, 1), (1, 0), (0, 0), (0, 0)]);
    assert!(!format!("{loaded:?}").contains(PROMPT));
}

#[test]
fn open_code_uses_old_message_parts_when_session_part_is_absent_or_lacks_a_used_column() {
    let lacks_a_column: Vec<&str> = PART_COLUMNS.into_iter().filter(|name| *name != "time_created").collect();
    for part_columns in [&[][..], &lacks_a_column] {
        let folder = TempDir::new().unwrap();
        let db = create_database(&folder, &SESSION_COLUMNS, part_columns);
        add_session(&db, "ses_main", &json!({ "title": "Main", "time_idle": now() - HOUR }));
        add_session(&db, "ses_busy", &json!({ "parent_id": "ses_main", "time_suspended": now() - MINUTE }));
        let content = json!({ "content": [subagent("ses_busy", true), shell("sh_old")] });
        add_message(&db, "ses_main", "assistant", &content, now() - MINUTE);
        drop(db);
        let loaded = load(&OpenCodeReader::new(""), &folder, now());
        assert_eq!((loaded.threads[0].background_agents, loaded.threads[0].background_commands), (1, 1));
    }
}

#[test]
fn open_code_background_counts_end_24_hours_after_the_earliest_counted_start_with_no_database_change() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    let now = now();
    add_session(&db, "ses_main", &json!({ "title": "Main", "time_idle": now - HOUR }));
    add_session(&db, "ses_busy", &json!({ "parent_id": "ses_main", "time_suspended": now - MINUTE }));
    // The subagent starts first, so its start sets the deadline for both counts.
    add_message(&db, "ses_main", "assistant", &json!({ "content": [subagent("ses_busy", true)] }), now - 23 * HOUR);
    add_message(&db, "ses_main", "assistant", &json!({ "content": [shell("sh_open")] }), now - 2 * HOUR);
    drop(db);
    let (reader, statements) = recording_reader("");
    // The next check of the engine is 1 ms after the third value.
    let counts = |now_ms: i64| {
        let loaded = load(&reader, &folder, now_ms);
        assert_eq!(loaded.threads.len(), 1);
        let Thread { background_commands, background_agents, background_check_at_ms, .. } = *loaded.threads[0];
        (background_commands, background_agents, background_check_at_ms as i64)
    };
    let deadline = now + HOUR + 1;
    assert_eq!(counts(now), (1, 1, deadline - 1));
    let queries = count(&statements);
    assert_eq!(counts(deadline - 1), (1, 1, deadline - 1), "the kept result shows before the deadline");
    assert_eq!(count(&statements), queries, "the kept result reads nothing");
    let later = now + 22 * HOUR + 1;
    assert_eq!(counts(deadline), (1, 0, later - 1), "the subagent call left the window; the shell counts");
    assert!(count(&statements) > queries, "the load at the deadline runs the query again");
    assert_eq!(counts(later), (0, 0, 0), "no next check");
}

#[test]
fn open_code_card_times_use_messages_and_idle_time_before_record_updates() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    let now = now();
    let text = json!({ "text": PROMPT });
    for (id, idle_at, message_at) in [
        ("message", Some(now - HOUR), Some(now - MINUTE)),
        ("idle", Some(now - MINUTE), Some(now - HOUR)),
        ("missing", None, None),
        ("zero", Some(0), Some(0)),
    ] {
        add_session(&db, id, &json!({ "time_updated": now, "time_idle": idle_at }));
        if let Some(message_at) = message_at {
            add_message(&db, id, "assistant", &text, message_at);
        }
    }
    add_session(&db, "child", &json!({ "parent_id": "message" }));
    add_message(&db, "child", "assistant", &text, now - 1000);
    drop(db);
    let loaded = load(&OpenCodeReader::new(""), &folder, now);
    let updated = ["message", "idle", "missing", "zero"].map(|id| thread(&loaded, id).updated_at_ms as i64);
    assert_eq!(updated, [now - 1000, now - MINUTE, now, now]);
}

#[test]
fn open_code_reports_a_missing_database_an_old_schema_and_a_missing_column_without_rows() {
    let folder = TempDir::new().unwrap();
    // Another file name is not the database.
    fs::write(at(&folder, "opencode-dev.db"), "").unwrap();
    let (reader, statements) = recording_reader("");
    let missing = ProviderState { installed: false, status: ProviderStatus::Missing, ..ProviderState::default() };
    assert_eq!(load(&reader, &folder, now()), Loaded { provider: missing, threads: Vec::new() });
    drop(create_database(&folder, &[], &[]));
    let warning = ProviderState {
        status: ProviderStatus::Warning,
        message: "ASB reads OpenCode 2 sessions only. Update OpenCode.".into(),
        ..ProviderState::default()
    };
    let warning = Loaded { provider: warning, threads: Vec::new() };
    assert_eq!(load(&reader, &folder, now()), warning);
    // The warning is kept in the same way.
    let queries = count(&statements);
    assert_eq!(load(&reader, &folder, now()), warning);
    assert_eq!(count(&statements), queries);

    let other = TempDir::new().unwrap();
    let columns: Vec<&str> = SESSION_COLUMNS.into_iter().filter(|name| *name != "time_viewed").collect();
    let db = create_database(&other, &columns, &[]);
    add_session(&db, "ses_one", &json!({ "title": "One" }));
    drop(db);
    let (reader, statements) = recording_reader("");
    assert_eq!(load(&reader, &other, now()), warning);
    assert!(!statements.lock().unwrap().iter().any(|sql| sql.contains("from session_v2")));
}

fn use_wal(database: &Connection) {
    database.query_row("pragma journal_mode = wal", [], |_| Ok(())).unwrap();
}

#[test]
fn open_code_reuses_its_result_until_the_database_or_its_wal_changes_and_never_writes_open_code_files() {
    let folder = TempDir::new().unwrap();
    let writer = Connection::open(at(&folder, "opencode.db")).unwrap();
    use_wal(&writer);
    let writer = {
        drop(writer);
        database(&folder)
    };
    add_session(&writer, "ses_one", &json!({ "title": "One" }));
    let (reader, statements) = recording_reader("");
    let load = |scope: &str| reader.load_sessions(dir(&folder), scope, now(), 0).unwrap();
    let first = load("scope");
    let queries = count(&statements);
    assert_eq!(first.threads.len(), 1);
    assert!(is_same(&load("scope"), &first));
    assert_eq!(count(&statements), queries);
    let read = |name: &str| fs::read(at(&folder, name)).unwrap();
    let main = read("opencode.db");
    add_session(&writer, "ses_two", &json!({ "title": "Two" }));
    assert_eq!(read("opencode.db"), main);
    let second = load("scope");
    let mut ids: Vec<&str> = second.threads.iter().map(|thread| &*thread.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["ses_one", "ses_two"]);
    reader.invalidate(None);
    let third = load("scope");
    assert!(!is_same(&third, &second));
    assert_eq!(third, second);
    fs::write(at(&folder, "auth.json"), SECRET).unwrap();
    let wal = read("opencode.db-wal");
    load("other");
    assert_eq!(read("opencode.db-wal"), wal);
    assert_eq!(read("opencode.db"), main);
}

const BRIDGE_IDS: [&str; 2] = ["18284f68-b2c6-5cca-8fb7-12d5973743f9", "73d74cef-fea1-5f25-8922-19bb70b05a69"];
const SESSION_IDS: [&str; 2] = ["ses_asbTestOpenCode01", "ses_asbTestOpenCode02"];

#[test]
fn open_code_bridge_ids_match_the_bridge_uuid_v5_vectors() {
    assert_eq!(SESSION_IDS.map(open_code_bridge_id), BRIDGE_IDS);
}

#[test]
fn open_code_state_defaults_follow_xdg_state_home_or_the_supplied_home() {
    let join = |parts: &[&str]| asb_core::path::join(parts);
    assert_eq!(default_open_code_state_dir(&env(&[]), "/h"), join(&["/h", ".local", "state", "opencode"]));
    assert_eq!(default_open_code_state_dir(&env(&[("XDG_STATE_HOME", "/x")]), "/h"), join(&["/x", "opencode"]));
}

fn peer_id(number: u32) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

/// Two sessions, and the open Bridge database of the first one in WAL mode.
struct Messages {
    folder: TempDir,
    state_dir: String,
    writer: Connection,
}

impl Messages {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let db = database(&folder);
        for id in SESSION_IDS {
            add_session(&db, id, &json!({ "title": id }));
        }
        drop(db);
        let state_dir = at(&folder, ".local/state/opencode");
        let file = at(&state_dir, &format!("plugin-state/asb-bridge/{}.sqlite", BRIDGE_IDS[0]));
        write_file(&file, "");
        let writer = Connection::open(file).unwrap();
        use_wal(&writer);
        let sql = "create table messages(id integer primary key, peer_id text, direction text, text text, status text, created_at integer,
            kind text);";
        writer.execute_batch(sql).unwrap();
        Self { folder, state_dir, writer }
    }

    fn add(&self, number: u32, direction: &str, status: &str, offset: i64, kind: &str) {
        let row = json!({ "peer_id": peer_id(number), "direction": direction, "text": PROMPT, "status": status,
            "created_at": now() / 1000 + offset, "kind": kind });
        insert(&self.writer, "messages", &row);
    }

    fn load(&self, reader: &OpenCodeReader) -> Loaded {
        load(reader, &self.folder, now())
    }
}

fn incoming(number: u32, offset: i64) -> IncomingMessage {
    IncomingMessage { from: peer_id(number), at_ms: (now() + offset * 1000) as f64 }
}

#[test]
fn open_code_attaches_only_delivered_incoming_bridge_messages_to_the_receiving_session() {
    let messages = Messages::new();
    messages.add(1, "in", "started", -20, "message");
    messages.add(2, "in", "steered", -10, "message");
    messages.add(3, "out", "started", -9, "message");
    messages.add(4, "in", "dropped", -8, "message");
    messages.add(5, "in", "started", -7, "idle-notice");
    messages.add(6, "in", "started", -121, "message");
    // A damaged database next to it, and another name, change nothing.
    fs::write(at(&messages.state_dir, &format!("plugin-state/asb-bridge/{}.sqlite", BRIDGE_IDS[1])), "bad").unwrap();
    fs::write(at(&messages.state_dir, "plugin-state/asb-bridge/notes.sqlite"), "bad").unwrap();
    let loaded = messages.load(&OpenCodeReader::new(&messages.state_dir));
    assert_eq!(thread(&loaded, SESSION_IDS[0]).incoming_messages, [incoming(1, -20), incoming(2, -10)]);
    assert_eq!(thread(&loaded, SESSION_IDS[1]).incoming_messages, []);
    assert!(!format!("{loaded:?}").contains(PROMPT));
}

#[test]
fn open_code_refreshes_bridge_messages_on_a_database_cache_hit_without_changing_earlier_results() {
    let messages = Messages::new();
    // The baseline gives the state folder to each load; here it is a value of the reader.
    let (mut reader, statements) = recording_reader("");
    let bare = messages.load(&reader);
    let queries = count(&statements);
    messages.add(1, "in", "started", -20, "message");
    reader.state_dir.clone_from(&messages.state_dir);
    let first = messages.load(&reader);
    assert_eq!(thread(&first, SESSION_IDS[0]).incoming_messages, [incoming(1, -20)]);
    messages.add(2, "in", "steered", -10, "message");
    let second = messages.load(&reader);
    assert_eq!(thread(&second, SESSION_IDS[0]).incoming_messages, [incoming(1, -20), incoming(2, -10)]);
    assert_eq!(count(&statements), queries);
    assert_eq!(thread(&first, SESSION_IDS[0]).incoming_messages, [incoming(1, -20)]);
    assert!(bare.threads.iter().all(|thread| thread.incoming_messages.is_empty()));
    assert!(std::ptr::eq(thread(&second, SESSION_IDS[1]), thread(&bare, SESSION_IDS[1])));
    reader.state_dir.clear();
    assert!(is_same(&messages.load(&reader), &bare));
}

#[test]
fn open_code_without_state_dir_ignores_a_plugin_database_under_the_temporary_home() {
    let messages = Messages::new();
    messages.add(1, "in", "started", -20, "message");
    let loaded = messages.load(&OpenCodeReader::new(""));
    assert!(loaded.threads.iter().all(|thread| thread.incoming_messages.is_empty()));
}

#[test]
fn open_code_shows_a_provider_quota_failure_as_a_usage_limit_stop_with_no_reset_until_a_later_run() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    let now = now();
    let add = |id: &str, suspended_at: Option<i64>, replies: &[(i64, &str)]| {
        let columns =
            json!({ "time_idle": now - 5 * MINUTE, "idle_outcome": "failed", "time_suspended": suspended_at });
        add_session(&db, id, &columns);
        for (minutes, error) in replies {
            let reply = json!({ "text": PROMPT, "error": { "type": error, "message": PROMPT } });
            add_message(&db, id, "assistant", &reply, now - minutes * MINUTE);
        }
    };
    add("ses_quota", None, &[(7, "provider.error"), (6, "provider.quota")]);
    // A newer reply with another error, a provider error, a broken newest reply, and a quota stop that a new run or turn follows do not
    // count.
    add("ses_old_quota", None, &[(7, "provider.quota"), (6, "aborted")]);
    add("ses_error", None, &[(6, "provider.error")]);
    add("ses_broken", None, &[(7, "provider.quota")]);
    add_message(&db, "ses_broken", "assistant", &json!(r#"{"error": {"type": "provider.quota""#), now - 6 * MINUTE);
    add("ses_running", Some(now - MINUTE), &[(6, "provider.quota")]);
    add_session(&db, "ses_done", &json!({ "time_idle": now - MINUTE, "idle_outcome": "succeeded" }));
    let quota = json!({ "error": { "type": "provider.quota" } });
    add_message(&db, "ses_done", "assistant", &quota, now - 6 * MINUTE);
    drop(db);
    let loaded = load(&OpenCodeReader::new(""), &folder, now);
    let limit = |id: &str| {
        let Thread { limit_stopped, limit_stopped_at_ms, limit_resets_at_ms, .. } = *thread(&loaded, id);
        (limit_stopped, limit_stopped_at_ms as i64, limit_resets_at_ms as i64)
    };
    assert_eq!(limit("ses_quota"), (true, now - 5 * MINUTE, 0));
    for id in ["ses_old_quota", "ses_error", "ses_broken", "ses_running", "ses_done"] {
        assert_eq!(limit(id), (false, 0, 0), "{id}");
    }
    assert!(!format!("{loaded:?}").contains(PROMPT));
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn open_code_shows_bridge_questions_and_approvals_only_for_a_live_receiver() {
    let messages = Messages::new();
    let now = now();
    // On Windows a receiver counts while its PID lives; the start time is a Linux /proc rule.
    let start =
        if cfg!(windows) { "start".to_owned() } else { asb_core::process::process_start(std::process::id()).unwrap() };
    let sql = |sql: &str| messages.writer.execute_batch(sql).unwrap();
    sql("create table receiver(singleton integer primary key, pid integer not null, proc_start text not null);
         create table runtime(singleton integer primary key, status text not null, mode text not null,
           approvals integer not null default 0, questions integer not null default 0, approval_at integer, question_at integer);");
    let receiver = json!({ "singleton": 1, "pid": std::process::id(), "proc_start": start });
    insert(&messages.writer, "receiver", &receiver);
    let runtime = json!({ "singleton": 1, "status": "busy", "mode": "prompting", "approvals": 2, "questions": 1,
        "approval_at": now - 2 * MINUTE, "question_at": now - MINUTE });
    insert(&messages.writer, "runtime", &runtime);
    let reader = OpenCodeReader::new(&messages.state_dir);

    let loaded = messages.load(&reader);
    let waiting = thread(&loaded, SESSION_IDS[0]);
    assert!(waiting.awaiting_permission && waiting.awaiting_user_input && waiting.user_question_blocking);
    let both = ThreadWaits { opencode_approval: true, opencode_question: true, ..ThreadWaits::default() };
    assert_eq!(waiting.waits, both);
    assert_eq!(waiting.pending_tool_at_ms as i64, now - 2 * MINUTE);
    assert_eq!(waiting.latest_blocking_question_at_ms as i64, now - MINUTE);
    assert_eq!(waiting.latest_user_question_at_ms as i64, now - MINUTE);
    let other = thread(&loaded, SESSION_IDS[1]);
    assert_eq!((other.awaiting_permission, other.waits), (false, ThreadWaits::default()));
    // An approval alone asks for an action.
    sql("update runtime set questions = 0, question_at = null");
    let loaded = messages.load(&reader);
    let approval = thread(&loaded, SESSION_IDS[0]);
    assert!(!approval.awaiting_user_input);
    assert_eq!((approval.waits.opencode_approval, approval.waits.opencode_question), (true, false));
    // A question alone gives no approval mark (the engine closes the phone approval).
    sql("update runtime set approvals = 0, approval_at = null, questions = 1, question_at = 1");
    let loaded = messages.load(&reader);
    let question = thread(&loaded, SESSION_IDS[0]);
    assert_eq!((question.waits.opencode_approval, question.waits.opencode_question), (false, true));
    sql("update runtime set approvals = 2, approval_at = 1, questions = 0, question_at = null");
    // A receiver process that ended, or a PID with another start time, gives no wait.
    if !cfg!(windows) {
        assert!(thread(&messages.load(&reader), SESSION_IDS[0]).awaiting_permission);
        messages.writer.execute("update receiver set proc_start = ?", [format!("{start}0")]).unwrap();
        assert!(!thread(&messages.load(&reader), SESSION_IDS[0]).awaiting_permission);
    }
}

// The next tests are not in the baseline.

/// A database in WAL mode with no writer: the first read makes the empty WAL file, which changes the signature, so the second load reads
/// again. Later loads use the kept result.
#[test]
fn a_wal_database_that_no_program_has_open_is_read_two_times() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    use_wal(&db);
    add_session(&db, "ses_one", &json!({}));
    drop(db);
    let names = || asb_core::folder::read_dir_sorted(folder.path()).unwrap();
    assert_eq!(names(), ["opencode.db"]);
    let main = fs::read(at(&folder, "opencode.db")).unwrap();
    let time = fs::metadata(at(&folder, "opencode.db")).unwrap().modified().unwrap();
    let (reader, statements) = recording_reader("");
    let queries = [0; 4].map(|_| {
        assert_eq!(load(&reader, &folder, now()).threads.len(), 1);
        count(&statements)
    });
    assert_eq!(queries, [8, 16, 16, 16]);
    assert_eq!(names(), ["opencode.db", "opencode.db-shm", "opencode.db-wal"]);
    let size = |name: &str| fs::metadata(at(&folder, name)).unwrap().len();
    assert_eq!((size("opencode.db-shm"), size("opencode.db-wal")), (32768, 0));
    assert_eq!(fs::read(at(&folder, "opencode.db")).unwrap(), main);
    assert_eq!(fs::metadata(at(&folder, "opencode.db")).unwrap().modified().unwrap(), time);
}

#[test]
fn the_kept_result_belongs_to_the_source_scope_and_not_to_the_count() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    add_session(&db, "ses_one", &json!({}));
    add_session(&db, "ses_two", &json!({}));
    drop(db);
    let (reader, statements) = recording_reader("");
    let load =
        |scope: &str, max_count| reader.load_sessions(dir(&folder), scope, now(), max_count).unwrap().threads.len();
    assert_eq!([load("a", 1), load("a", 5), load("b", 5)], [1, 1, 2]);
    // One changed file drops nothing: the signature of the database decides.
    reader.invalidate(Some(&FileChange::default()));
    let queries = count(&statements);
    assert_eq!([load("a", 5), load("b", 5)], [1, 2]);
    assert_eq!(count(&statements), queries);
    // A source that is off or removed loses its own result.
    let source = |scope: &str| ReaderSource {
        data_dir: dir(&folder).into(),
        cache_scope: scope.into(),
        ..ReaderSource::default()
    };
    reader.retain_sources(&[source("b")]);
    let loaded = SourceReader::load(&reader, &source("b"), &FileScan::untrusted(), now()).unwrap();
    assert_eq!((loaded.threads.len(), count(&statements)), (2, queries));
    assert_eq!(load("a", 5), 2);
    assert!(count(&statements) > queries);
}

/// `invalidate` during a load: its result is right for this scan, but a later one must read again.
#[test]
fn a_load_that_began_before_an_invalidate_is_not_kept() {
    let folder = TempDir::new().unwrap();
    add_session(&database(&folder), "ses_one", &json!({}));
    let queries = Arc::new(Mutex::new(0));
    let reader = Arc::new_cyclic(|this: &Weak<OpenCodeReader>| {
        let (this, queries) = (this.clone(), queries.clone());
        let mut reader = OpenCodeReader::new("");
        reader.query = Box::new(move |file, sql| {
            let first = {
                let mut queries = queries.lock().unwrap();
                *queries += 1;
                *queries == 1
            };
            if first {
                this.upgrade().unwrap().invalidate(None);
            }
            query_sqlite_json(file, sql)
        });
        reader
    });
    let counts = [0; 3].map(|_| {
        assert_eq!(load(&reader, &folder, now()).threads.len(), 1);
        *queries.lock().unwrap()
    });
    assert_eq!(counts, [8, 16, 16]);
}

#[test]
fn a_locked_or_damaged_database_fails_the_load_and_keeps_nothing() {
    let folder = TempDir::new().unwrap();
    let db = database(&folder);
    add_session(&db, "ses_one", &json!({}));
    let mut reader = OpenCodeReader::new("");
    // The time limit of the shared open is shorter here.
    reader.query = Box::new(|file, sql| {
        let database = asb_core::sqlite::open_read_only(file, Duration::from_millis(10))?;
        asb_core::sqlite::read_rows(&database, sql, [])
    });
    db.execute_batch("begin exclusive").unwrap();
    assert!(reader.load_sessions(dir(&folder), "", now(), 0).is_err());
    db.execute_batch("rollback").unwrap();
    drop(db);
    assert_eq!(load(&reader, &folder, now()).threads.len(), 1);
    fs::write(at(&folder, "opencode.db"), "x".repeat(5000)).unwrap();
    let error = reader.load_sessions(dir(&folder), "", now(), 0).unwrap_err();
    assert!(!error.is_missing());
}

/// No baseline test: two loads in `Promise.all` of Node.js have no error. The database is in WAL mode, and no program has it open.
#[test]
fn two_loads_of_one_closed_wal_database_have_all_sessions() {
    let folder = TempDir::new().unwrap();
    let writer = database(&folder);
    writer.query_row("pragma journal_mode=WAL", [], |_| Ok(())).unwrap();
    add_session(&writer, "ses_1", &json!({}));
    drop(writer);
    let start = std::sync::Barrier::new(2);
    let is_short = || {
        start.wait();
        let loaded = OpenCodeReader::new("").load_sessions(dir(&folder), "", now(), 0);
        loaded.map_or(1, |loaded| usize::from(loaded.threads.len() != 1))
    };
    let short: usize = std::thread::scope(|threads| {
        let other = threads.spawn(|| (0..200).map(|_| is_short()).sum::<usize>());
        (0..200).map(|_| is_short()).sum::<usize>() + other.join().unwrap()
    });
    assert_eq!(short, 0, "loads of 400 with a lost row");
}
