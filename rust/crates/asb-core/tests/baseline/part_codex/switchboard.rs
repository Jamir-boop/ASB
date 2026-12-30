//! `test/switchboard.test.mjs`: the reader halves of the Codex tests. Part 2A has the rows, the Pending rules, and the server.

use asb_core::codex::rollout::DEFAULT_MAX_BYTES;
use std::fs;

use asb_core::codex::database::{StateFiles, discover_codex_state_database};
use asb_core::codex::rollout::RolloutReader;
use asb_core::codex::rows::{CodexReader, DashboardOptions};
use asb_core::reader::{FileScan, ReaderSource, SourceReader};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::support::{THREADS_SCHEMA, append, codex_home, event, jsonl, load, ms, options, parse, read, thread, uuid};
use crate::support::at;

fn now() -> i64 {
    ms("2026-10-07T14:00:00Z")
}

fn lifecycle(kind: &str, offset: i64) -> String {
    event(now() + offset, json!({ "type": kind }))
}

fn question_call(name: &str, call_id: &str, count: usize) -> String {
    let questions = json!({ "questions": vec![json!({ "id": "one", "question": "PRIVATE" }); count] }).to_string();
    event(now(), json!({ "type": "function_call", "name": name, "call_id": call_id, "arguments": questions }))
}

fn question_output(call_id: &str, output: Value) -> String {
    event(now(), json!({ "type": "function_call_output", "call_id": call_id, "output": output.to_string() }))
}

fn question_reply(call_id: &str, index: usize) -> String {
    let item = json!(["request_user_input_async", call_id, index]).to_string();
    let answers = json!([{ "questionItemId": item, "answer": "PRIVATE" }]);
    let message = format!("<send_user_message_question_reply>{answers}</send_user_message_question_reply>");
    event(now(), json!({ "type": "user_message", "message": message }))
}

fn user(message: &str, offset: i64) -> String {
    event(now() + offset, json!({ "type": "user_message", "message": message }))
}

fn awaits(lines: &[String]) -> bool {
    parse(&jsonl(lines)).questions.awaiting_user_input
}

#[test]
fn native_sqlite_preserves_the_desktop_name_and_reads_only() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "state_7.sqlite");
    let log = at(&folder, "rollout.jsonl");
    fs::write(&log, lifecycle("task_complete", 0)).unwrap();
    let database = rusqlite::Connection::open(&path).unwrap();
    database.execute_batch(THREADS_SCHEMA).unwrap();
    let sql = "insert into threads (id, source, title, name, archived, updated_at_ms, rollout_path, creator_account_id, creator_user_id)
        values ('a', 'vscode', 'Old prompt', 'Desktop name', 0, ?, ?, 'test-account', 'test-user')";
    database.execute(sql, (now(), &log)).unwrap();
    drop(database);
    fs::write(at(&folder, "state_2.sqlite"), "not a database").unwrap();
    assert_eq!(discover_codex_state_database(folder.path().to_str().unwrap()), path);
    let before = (fs::read(&path).unwrap(), fs::metadata(&path).unwrap().modified().unwrap());
    let rows = StateFiles::default().read_thread_rows(&path, 5000).unwrap();
    assert_eq!((&rows[0]["name"], &rows[0]["creator_account_id"]), (&json!("Desktop name"), &json!("test-account")));
    let options = DashboardOptions::new(folder.path().to_str().unwrap(), &path);
    let loaded = load(&CodexReader::default(), &options, now());
    assert_eq!((&*loaded.threads[0].title, loaded.threads[0].lifecycle_running), ("Desktop name", Some(false)));
    assert_eq!(before, (fs::read(&path).unwrap(), fs::metadata(&path).unwrap().modified().unwrap()));
    let missing = at(&folder, "missing.sqlite");
    assert!(StateFiles::default().read_thread_rows(&missing, 5000).unwrap_err().is_missing());
    assert!(!fs::exists(missing).unwrap());
}

#[test]
fn codex_roots_read_linked_nested_lifecycle_and_ignore_archived_or_unrelated_work() {
    let (folder, database) = codex_home(THREADS_SCHEMA);
    let log = |number| at(&folder, &format!("rollout-{number}.jsonl"));
    let child_of = |parent: &str| json!({ "subagent": { "thread_spawn": { "parent_thread_id": parent } } }).to_string();
    let [root, child, nested, archived, unrelated, internal] = [0, 1, 2, 3, 4, 6];
    for (number, source, thread_source, is_archived) in [
        (root, "vscode".to_owned(), "user", 0),
        (child, child_of(&uuid(root)), "subagent", 0),
        (nested, child_of(&uuid(child)), "subagent", 0),
        (archived, child_of(&uuid(root)), "subagent", 1),
        (unrelated, child_of("absent-root"), "subagent", 0),
        (internal, "subagent".into(), "subagent", 0),
    ] {
        let sql = "insert into threads (id, source, title, thread_source, archived, updated_at_ms, rollout_path) values (?, ?, 'Title', ?, ?, ?, ?)";
        database.execute(sql, (uuid(number), source, thread_source, is_archived, now(), log(number))).unwrap();
        fs::write(log(number), jsonl(&[lifecycle("task_started", -1000)])).unwrap();
    }
    fs::write(log(root), jsonl(&[lifecycle("task_started", -10_000), lifecycle("task_complete", -8000)])).unwrap();
    fs::write(log(child), jsonl(&[lifecycle("task_started", -7000), lifecycle("task_complete", -6000)])).unwrap();
    let call = event(
        now() - 4000,
        json!({ "type": "function_call", "name": "exec_command", "arguments": "private child prompt" }),
    );
    fs::write(log(nested), jsonl(&[lifecycle("task_started", -5000), call])).unwrap();

    let reader = CodexReader::default();
    let options = DashboardOptions { board_roots_only: true, ..options(&folder) };
    let loaded = load(&reader, &options, now());
    let running = |number| thread(&loaded, &uuid(number)).lifecycle_running;
    assert_eq!([root, child, nested].map(running), [Some(false), Some(false), Some(true)]);
    assert_eq!([archived, unrelated, internal].map(running), [None; 3]);
    assert_eq!(thread(&loaded, &uuid(nested)).agent_started_at_ms, (now() - 5000) as f64);
    assert_eq!(thread(&loaded, &uuid(nested)).agent_activity_at_ms, Some((now() - 4000) as f64));
    assert_eq!(reader.stats().misses, 3);
    // The next scan reads no log.
    let before = reader.stats();
    load(&reader, &options, now() + 2000);
    assert_eq!((reader.stats().bytes_read, reader.stats().hits), (before.bytes_read, before.hits + 3));
    append(&log(nested), jsonl(&[lifecycle("task_complete", 100)]));
    assert_eq!(thread(&load(&reader, &options, now() + 100), &uuid(nested)).lifecycle_running, Some(false));
}

/// The checks of `loadSwitchboardDashboard` before the loader.
#[test]
fn a_source_must_be_a_folder_with_a_database() {
    let folder = TempDir::new().unwrap();
    let reader = CodexReader::default();
    let load = |name: &str| {
        let data_dir = at(&folder, name);
        let source = ReaderSource { cache_scope: data_dir.clone(), data_dir, ..ReaderSource::default() };
        reader.load(&source, &FileScan::untrusted(), now())
    };
    assert!(load("missing").unwrap_err().is_missing());
    fs::write(at(&folder, "file"), "").unwrap();
    let error = load("file").unwrap_err();
    assert_eq!((&*error.message, error.code), ("The source path is not a directory.", None));
    fs::create_dir(at(&folder, "home")).unwrap();
    assert!(load("home").unwrap_err().is_missing());
    // A database that is no database is an error, and not a missing source.
    fs::write(at(&folder, "home/state_3.sqlite"), "not a database, and long enough for a header of SQLite").unwrap();
    assert!(!load("home").unwrap_err().is_missing());
}

#[test]
fn codex_user_question_events_track_sync_resolution_and_all_async_answers_never_ordinary_prose() {
    let sync = question_call("functions.request_user_input", "sync", 1);
    assert!(awaits(std::slice::from_ref(&sync)));
    assert!(!awaits(&[sync.clone(), question_output("sync", json!({ "answers": {} }))]));
    let mut events = vec![
        question_call("request_user_input_async", "async", 3),
        question_output("async", json!({ "accepted": true })),
        lifecycle("task_complete", 1),
    ];
    assert!(awaits(&events));
    events.extend([question_reply("async", 0), question_reply("async", 1)]);
    assert!(awaits(&events));
    events.push(question_reply("async", 2));
    assert!(!awaits(&events));
    for kind in ["turn_aborted", "turn_cancelled", "task_cancelled", "cancelled"] {
        assert!(!awaits(&[sync.clone(), json!({ "payload": { "type": kind } }).to_string()]));
    }
    assert!(!awaits(&[
        question_call("request_user_input_async", "failed", 1),
        question_output("failed", json!({ "accepted": false }))
    ]));
    let prose = json!({ "payload": { "type": "agent_message", "message": "Can you answer this?" } }).to_string();
    assert!(!awaits(&[prose, question_call("functions.exec", "ordinary", 1)]));

    let folder = TempDir::new().unwrap();
    let path = at(&folder, "questions.jsonl");
    let filler = json!({ "payload": { "type": "agent_message", "message": "x".repeat(1000) } }).to_string();
    fs::write(&path, jsonl(&[events[..3].to_vec(), vec![filler; 200]].concat())).unwrap();
    let reader = RolloutReader::default();
    let awaits = || read(&reader, &path, 1024, 2048).questions.awaiting_user_input;
    assert!(awaits());
    append(&path, jsonl(&[question_reply("async", 0), question_reply("async", 1)]));
    assert!(awaits());
    append(&path, question_reply("async", 2));
    assert!(!awaits());
}

#[test]
fn codex_human_resumption_supersedes_old_questions_while_goal_work_and_partial_replies_preserve_attention() {
    let ask = [
        question_call("request_user_input_async", "resume", 3),
        question_output("resume", json!({ "accepted": true })),
    ];
    let with = |lines: &[String]| [&ask, lines].concat();
    for message in ["ok", "yes", "go"] {
        let signals =
            parse(&jsonl(&with(&[lifecycle("task_complete", 1), lifecycle("task_started", 2), user(message, 3)])));
        assert!(!signals.questions.awaiting_user_input);
        assert_eq!(signals.lifecycle.agent_running, Some(true));
    }
    let goal = event(
        now() + 3,
        json!({ "type": "user_message",
        "message": "<codex_internal_context source=\"goal\">Continue working toward the active thread goal.</codex_internal_context>",
        "internal_chat_message_metadata_passthrough": { "content_item_kinds": ["goal.internal_context"] } }),
    );
    let automatic =
        with(&[lifecycle("task_complete", 1), lifecycle("task_started", 2), goal, question_reply("resume", 0)]);
    let then = |lines: &[String]| awaits(&[&automatic, lines].concat());
    assert!(then(&[]));
    assert!(then(&[question_reply("resume", 1)]));
    assert!(!then(&[question_reply("resume", 1), question_reply("resume", 2)]));
    let ambient = json!({ "payload": { "type": "message", "role": "user",
        "content": [{ "type": "input_text", "text": "<external_codex_apps_open_page>{\"page_id\":null}</external_codex_apps_open_page>" }],
        "internal_chat_message_metadata_passthrough": { "content_item_kinds": ["additional_content.codex_apps_open_page"] } } });
    assert!(then(&[ambient.to_string(), question_reply("resume", 1)]));

    let folder = TempDir::new().unwrap();
    let path = at(&folder, "resume.jsonl");
    let filler = json!({ "payload": { "type": "agent_message", "message": "x".repeat(1000) } }).to_string();
    let lines = with(&[lifecycle("task_complete", 1), lifecycle("task_started", 2), user("ok", 3)]);
    fs::write(&path, jsonl(&[lines, vec![filler; 100]].concat())).unwrap();
    let signals = read(&RolloutReader::default(), &path, 1024, 2048);
    assert!(!signals.questions.awaiting_user_input);
    assert_eq!(signals.lifecycle.agent_running, Some(true));
}

#[test]
fn terminal_codex_errors_survive_cached_lifecycle_reads_and_resolve_questions() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout-synthetic.jsonl");
    let end = |offset: i64, error: Value| event(now() + offset, json!({ "type": "task_complete", "error": error }));
    let failure = json!({ "message": "Synthetic failure text", "codex_error_info": "other" });
    let lines = [
        lifecycle("task_started", -100),
        question_call("request_user_input_async", "terminal-question", 1),
        end(10, failure),
    ];
    let parsed = parse(&jsonl(&lines));
    assert_eq!((parsed.lifecycle.latest_lifecycle_kind, parsed.questions.awaiting_user_input), ("failed", false));
    fs::write(&path, jsonl(&lines)).unwrap();
    let reader = RolloutReader::default();
    let lifecycle_now = || read(&reader, &path, 32, DEFAULT_MAX_BYTES).lifecycle;
    let kind_and_time = |lifecycle: &asb_core::codex::signals::Lifecycle| {
        (lifecycle.latest_lifecycle_kind, lifecycle.latest_lifecycle_at_ms.unwrap() as i64 - now())
    };
    assert_eq!(kind_and_time(&lifecycle_now()), ("failed", 10));
    append(&path, jsonl(&[lifecycle("task_started", 20), end(30, Value::Null)]));
    assert_eq!(kind_and_time(&lifecycle_now()), ("task_complete", 30));
    append(&path, jsonl(&[lifecycle("task_started", 40)]));
    let next = lifecycle_now();
    assert_eq!(
        [next.latest_task_started_at_ms, next.latest_task_ended_at_ms].map(|at_ms| at_ms as i64 - now()),
        [40, 30]
    );
    assert_eq!(next.latest_task_end_kind, "task_complete");
}
