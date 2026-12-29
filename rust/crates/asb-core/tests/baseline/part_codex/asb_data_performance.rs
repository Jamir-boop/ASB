//! `test/asb-data-performance.test.mjs`: the Codex tests and halves. The event test goes through the reader here, and part 2A has its server.

use std::fs;
use std::sync::Arc;

use asb_core::codex::rollout::RolloutReader;
use asb_core::codex::rows::CodexReader;
use asb_core::insights::normalize_dashboard_threads;
use asb_core::positions_api::PositionSource;
use asb_core::reader::{FileChange, FileScan, ReaderSource, SourceReader};
use asb_core::thread::Thread;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::support::{
    THREADS_SCHEMA, append, codex_home, event, jsonl, load, ms, options, read, set_file_time, thread, trusted, uuid,
};
use crate::support::at;

fn now() -> i64 {
    ms("2026-10-07T12:00:00Z")
}

fn ask(count: usize) -> Value {
    json!({ "type": "function_call", "name": "functions.request_user_input_async", "call_id": "ask",
        "arguments": json!({ "questions": vec![json!({ "id": "one" }); count] }).to_string() })
}

/// A Codex global state with an unread mark for this thread, for the creator of the test threads.
fn read_state(unread: usize) -> String {
    let digest = |value: Value| -> String {
        Sha256::digest(value.to_string()).iter().map(|byte| format!("{byte:02x}")).collect()
    };
    let host = format!("local:{}", digest(json!(["local", "local", null])));
    let identity = digest(json!(["chatgpt", "account", "user"]));
    json!({ "electron-thread-read-state-v1": { "version": 1, "unreadByIdentity": { identity: { host: [uuid(unread)] } } } }).to_string()
}

fn insert_owned(number: usize) -> String {
    let (id, now) = (uuid(number), now());
    format!(
        "insert into threads(id, title, updated_at_ms, creator_account_id, creator_user_id) values ('{id}', 'Old title', {now}, 'account', 'user');"
    )
}

#[test]
fn codex_parses_lifecycle_and_questions() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout.jsonl");
    let now = now();
    fs::write(
        &path,
        jsonl(&[
            event(now - 1000, json!({ "type": "user_message", "message": "Start this task." })),
            event(now - 900, json!({ "type": "task_started" })),
            event(now - 800, ask(1)),
            event(
                now - 700,
                json!({ "type": "function_call_output", "call_id": "ask", "output": "{\"accepted\":true}" }),
            ),
            event(now - 600, json!({ "type": "tool_output", "text": "x".repeat(4096) })),
            event(now, json!({ "type": "agent_message", "message": "Still working." })),
        ]),
    )
    .unwrap();
    let reader = RolloutReader::default();
    let signals = || read(&reader, &path, 256, 256);
    let first = signals();
    assert_eq!(first.lifecycle.agent_running, Some(true));
    assert_eq!(first.lifecycle.agent_started_at_ms, Some((now - 900) as f64));
    assert!(first.questions.awaiting_user_input && !first.questions.user_question_blocking);
    append(
        &path,
        jsonl(&[event(now + 100, json!({ "type": "user_message", "message": "Continue with this change." }))]),
    );
    let resumed = signals();
    assert!(!resumed.questions.awaiting_user_input);
    assert_eq!(resumed.lifecycle.agent_started_at_ms, first.lifecycle.agent_started_at_ms);
    append(&path, jsonl(&[event(now + 200, json!({ "type": "turn_aborted" }))]));
    let aborted = signals().lifecycle;
    assert_eq!((aborted.agent_running, aborted.latest_lifecycle_kind), (Some(false), "turn_aborted"));
}

#[test]
fn asb_keeps_incomplete_jsonl_and_partial_async_answers_across_lifecycle_append_scans() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "partial.jsonl");
    let now = now();
    let started = event(now - 1000, json!({ "type": "task_started" }));
    fs::write(&path, jsonl(&[started, event(now, json!({ "type": "tool_output", "text": "x".repeat(2048) }))]))
        .unwrap();
    let ask = jsonl(&[event(now, ask(2))]);
    let reader = RolloutReader::default();
    let signals = || read(&reader, &path, 512, 512);
    let (first_half, second_half) = ask.split_at(ask.len() / 2);
    append(&path, first_half);
    assert!(!signals().questions.awaiting_user_input);
    append(&path, second_half);
    assert!(signals().questions.awaiting_user_input);
    let reply = |index: usize| {
        let answers = json!([{ "questionItemId": json!(["request_user_input_async", "ask", index]).to_string(), "answer": "Yes" }]);
        let message = format!("<send_user_message_question_reply>{answers}</send_user_message_question_reply>");
        jsonl(&[event(now, json!({ "type": "user_message", "message": message }))])
    };
    append(&path, reply(0));
    assert!(signals().questions.awaiting_user_input);
    append(&path, reply(1));
    let finished = signals();
    assert!(!finished.questions.awaiting_user_input);
    assert_eq!(finished.lifecycle.agent_started_at_ms, Some((now - 1000) as f64));
}

#[test]
fn codex_metadata_fingerprints_detect_replacement_and_database_wal_writes() {
    let (folder, database) = codex_home(&format!("pragma journal_mode=WAL; {THREADS_SCHEMA} {}", insert_owned(1)));
    let index = at(&folder, "session_index.jsonl");
    let state = at(&folder, ".codex-global-state.json");
    let title = |title: &str| json!({ "id": uuid(1), "thread_name": title }).to_string();
    fs::write(&index, title("Sidebar title")).unwrap();
    fs::write(&state, read_state(1)).unwrap();
    let old = now() - 100_000;
    set_file_time(&index, old);
    set_file_time(&state, old);
    let options = asb_core::codex::rows::DashboardOptions { codex_native_read_enabled: true, ..options(&folder) };
    let reader = CodexReader::default();
    let first = load(&reader, &options, now());
    assert_eq!((&*first.threads[0].title, first.threads[0].native_unread), ("Sidebar title", Some(true)));
    // Another file with the same size and time.
    let replacement = at(&folder, "replacement.json");
    fs::write(&replacement, read_state(2)).unwrap();
    set_file_time(&replacement, old);
    fs::rename(&replacement, &state).unwrap();
    // The same size with another time.
    fs::write(&index, title("Renamed title")).unwrap();
    set_file_time(&index, old + 1000);
    database
        .execute("insert into threads(id, title, updated_at_ms) values (?, 'New from WAL', ?)", (uuid(3), now() + 1))
        .unwrap();
    let changed = load(&reader, &options, now());
    assert_eq!(changed.threads.len(), 2);
    let changed = thread(&changed, &uuid(1));
    assert_eq!((&*changed.title, changed.native_unread), ("Renamed title", Some(false)));
}

#[test]
fn the_codex_reader_keeps_no_prompt_or_answer_text_in_its_rows_or_cached_signals() {
    let (folder, database) = codex_home(THREADS_SCHEMA);
    let now = now();
    // Each long text has a marker: a copy of it in a row or in a cache entry is a leak.
    let text = |name: &str| format!("PRIVATE-{name} {}", "text ".repeat(1000));
    let path = at(&folder, "rollout.jsonl");
    fs::write(
        &path,
        jsonl(&[
            event(now - 5000, json!({ "type": "user_message", "message": text("first") })),
            event(now - 4900, json!({ "type": "task_started" })),
            event(now - 4000, json!({ "type": "agent_message", "message": text("answer"), "phase": "final_answer" })),
            event(now - 3900, json!({ "type": "task_complete" })),
            event(now - 1000, json!({ "type": "user_message", "message": text("latest") })),
        ]),
    )
    .unwrap();
    database
        .execute(
            "insert into threads(id, rollout_path, title, updated_at_ms) values ('a', ?, 'Title', ?)",
            (&path, now),
        )
        .unwrap();
    let loaded = load(&CodexReader::default(), &options(&folder), now);
    let times = [loaded.threads[0].latest_user_message_at_ms, loaded.threads[0].latest_agent_final_at_ms];
    assert_eq!(times, [now - 1000, now - 4000].map(|at_ms| at_ms as f64));
    assert!(!format!("{loaded:?}").contains("PRIVATE-"));
    assert!(!format!("{:?}", read(&RolloutReader::default(), &path, 4096, 1 << 20)).contains("PRIVATE-"));
}

/// The baseline freezes the file state with a mock. A file with the size and the time of the last one, in place, has another change time, so
/// here the event shows only that it does no harm; `metadata_cache_fields` shows that it drops the kept value.
#[test]
fn source_events_invalidate_codex_metadata() {
    let (folder, _) = codex_home(&format!("{THREADS_SCHEMA} {} {}", insert_owned(1), insert_owned(2)));
    let data_dir = folder.path().to_str().unwrap().to_owned();
    let state = at(&folder, ".codex-global-state.json");
    fs::write(&state, read_state(1)).unwrap();
    let source = ReaderSource { cache_scope: data_dir.clone(), data_dir, ..ReaderSource::default() };
    let reader = CodexReader::default();
    let unread = || {
        let loaded = reader.load(&source, &FileScan::untrusted(), now()).unwrap();
        let unread = loaded.threads.iter().filter(|thread| thread.native_unread == Some(true));
        unread.map(|thread| thread.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(unread(), [uuid(1)]);
    fs::write(&state, read_state(2)).unwrap();
    reader.invalidate(Some(&FileChange { file_path: state, index: false }));
    assert_eq!(unread(), [uuid(2)]);
    reader.invalidate(None);
    assert_eq!(unread(), [uuid(2)]);
}

/// No baseline test: an event during a load. The load is not kept, and the older one must not come back.
#[test]
fn an_event_during_a_load_also_drops_the_load_before_it() {
    struct InvalidateAtRead(Arc<CodexReader>, String);
    impl PositionSource for InvalidateAtRead {
        fn take(&self, _: &str) -> Option<Value> {
            self.0.invalidate(Some(&FileChange { file_path: self.1.clone(), index: false }));
            None
        }

        fn digest(&self, _: &[u8]) -> String {
            String::new()
        }
    }
    let (folder, database) = codex_home(THREADS_SCHEMA);
    let now = now();
    let logs = ["first", "second"].map(|name| at(&folder, &format!("{name}.jsonl")));
    for (index, log) in logs.iter().enumerate() {
        let sql = "insert into threads(id, rollout_path, title, updated_at_ms) values (?, ?, 'x', ?)";
        database.execute(sql, (uuid(index), log, now)).unwrap();
    }
    drop(database);
    fs::write(at(&folder, "session_index.jsonl"), "").unwrap();
    fs::write(at(&folder, ".codex-global-state.json"), "{}").unwrap();
    // A database that was just written is read again each time.
    set_file_time(at(&folder, "state_5.sqlite"), now - 60_000);
    let started = jsonl(&[event(now - 1000, json!({ "type": "task_started" }))]);
    fs::write(&logs[0], &started).unwrap();
    let reader = Arc::new(CodexReader::default());
    let is_running = |scan: &FileScan| {
        let loaded = reader.load_dashboard(&options(&folder), scan, now).unwrap();
        thread(&loaded, &uuid(0)).lifecycle_running
    };
    assert_eq!(is_running(&FileScan::untrusted()), Some(true));
    append(&logs[0], jsonl(&[event(now - 500, json!({ "type": "task_complete" }))]));
    // The first read of the second log is in the time of the next load.
    fs::write(&logs[1], &started).unwrap();
    let [_, tail] = reader.position_sections();
    tail.use_positions(Some(Arc::new(InvalidateAtRead(reader.clone(), logs[0].clone()))));
    assert_eq!(is_running(&FileScan::untrusted()), Some(false));
    tail.use_positions(None);
    assert_eq!(is_running(&trusted(folder.path().to_str().unwrap())), Some(false));
}

/// The Codex half of `two stores share rows and disabling one preserves the other`, with fewer rows.
#[test]
fn two_stores_share_a_log_and_disabling_one_preserves_the_other() {
    let logs = TempDir::new().unwrap();
    let now = now();
    let text = jsonl(&[
        event(now - 1000, json!({ "type": "task_started" })),
        event(now - 900, ask(1)),
        event(now, json!({ "type": "tool_output", "text": "x".repeat(300_000) })),
        event(now, json!({ "type": "agent_message", "message": "Working." })),
    ]);
    let shared = at(&logs, "shared.jsonl");
    let homes = [0, 1].map(|store| {
        let (folder, database) = codex_home(THREADS_SCHEMA);
        for index in 0..100 {
            let log = if index == 0 { shared.clone() } else { at(&logs, &format!("{store}-{index}.jsonl")) };
            fs::write(&log, &text).unwrap();
            let sql = "insert into threads(id, rollout_path, title, updated_at_ms) values (?, ?, ?, ?)";
            database.execute(sql, (uuid(store * 100 + index), log, format!("Task {index}"), now)).unwrap();
        }
        folder
    });
    let sources = homes.each_ref().map(|home| {
        let data_dir = home.path().to_str().unwrap().to_owned();
        ReaderSource { cache_scope: data_dir.clone(), data_dir, ..ReaderSource::default() }
    });
    let reader = CodexReader::default();
    let load = |source: &ReaderSource| reader.load(source, &FileScan::untrusted(), now).unwrap().threads;
    reader.retain_sources(&sources);
    assert!(sources.iter().all(|source| load(source).len() == 100));
    let first = reader.stats();
    assert_eq!((first.misses, first.hits), (199, 1));
    // The entries of the other source stay, also the shared one, and an append scans only the new bytes.
    reader.retain_sources(&sources[1..]);
    let end = jsonl(&[event(now + 100, json!({ "type": "task_complete" }))]);
    append(&shared, &end);
    let threads = load(&sources[1]);
    let row = threads.iter().find(|thread| thread.title == "Task 0").unwrap();
    assert_eq!((row.lifecycle_running, row.latest_task_ended_at_ms), (Some(false), (now + 100) as f64));
    let then = reader.stats();
    assert_eq!((then.misses - first.misses, then.hits - first.hits), (1, 99));
    assert_eq!(then.lifecycle_bytes_read - first.lifecycle_bytes_read, end.len() as u64);
    // A source that comes back reads its logs again.
    reader.retain_sources(&sources);
    load(&sources[0]);
    assert_eq!(reader.stats().misses - then.misses, 99);
}

/// The Claude half is `claude_asb_signals_skip_usage` of part 1A.
#[test]
fn normalization_attaches_relationships_and_claude_asb_signals_skip_usage() {
    let now = now() as f64;
    let host = Thread { id: "host".into(), updated_at_ms: now, ..Thread::default() };
    let child = Thread {
        id: "child".into(),
        parent_thread_id: "host".into(),
        is_subagent: true,
        updated_at_ms: now + 1.0,
        ..Thread::default()
    };
    let narrow = normalize_dashboard_threads(&vec![Arc::new(host), Arc::new(child)]);
    let shown = |thread: &Thread| {
        (thread.id.clone(), thread.host_thread_id.clone(), thread.subagent_count, thread.group_updated_at_ms)
    };
    let wanted = [("child".into(), "host".into(), 0, now + 1.0), ("host".into(), "host".into(), 1, now + 1.0)];
    assert_eq!(narrow.iter().map(shown).collect::<Vec<_>>(), wanted);
}
