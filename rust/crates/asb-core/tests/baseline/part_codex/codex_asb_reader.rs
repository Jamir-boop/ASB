//! `test/codex-asb-reader.test.mjs`, without the board rows of part 2A. The read marks and the attachment texts are also in `oracle`.

use std::fs;
use std::sync::Arc;

use asb_core::codex::database::{StateFiles, parse_session_index};
use asb_core::codex::native_read::{GlobalState, codex_native_read_status, parse_codex_global_state};
use asb_core::codex::rows::{CodexReader, DashboardOptions};
use asb_core::js::now_ms;
use asb_core::reader::ProviderStatus;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::support::{THREADS_SCHEMA, codex_home, event, jsonl, load, ms, options, parse, set_file_time, thread, uuid};
use crate::support::at;

#[test]
fn asb_keeps_raw_codex_titles_and_desktop_name_priority_without_first_user_message() {
    let (folder, database) = codex_home(THREADS_SCHEMA);
    let now = ms("2026-08-01T12:00:00.000Z");
    let cases = [
        ("https://example.test/report?view=1\n\nReview the report.", "", ""),
        ("/tmp/synthetic-report.pdf", "", ""),
        ("synthetic-image.png", "", ""),
        ("Stored title with a later image request", "", ""),
        ("", "", ""),
        ("Stored title", "Sidebar title", "  Desktop name\nwith spacing  "),
        ("Stored fallback", "  https://example.test/sidebar\nRaw name  ", ""),
    ];
    let mut index = Vec::new();
    for (number, (title, sidebar, name)) in cases.into_iter().enumerate() {
        let id = uuid(number + 1);
        let path = at(&folder, &format!("rollout-{id}.jsonl"));
        let sql = "insert into threads (id, rollout_path, title, name, source, updated_at_ms, archived) values (?, ?, ?, ?, 'vscode', ?, 0)";
        database.execute(sql, (&id, &path, title, name, now)).unwrap();
        if !sidebar.is_empty() {
            index.push(json!({ "id": id, "thread_name": sidebar }).to_string());
        }
        let image =
            "Later synthetic image request.\n<image name=\"example\" path=\"/tmp/synthetic-image.png\"></image>";
        let lines = [("First synthetic user request.", 2000), (image, 1000)]
            .map(|(message, ago)| event(now - ago, json!({ "type": "user_message", "message": message })));
        fs::write(path, lines.join("\n")).unwrap();
    }
    fs::write(at(&folder, "session_index.jsonl"), index.join("\n")).unwrap();
    let rows = StateFiles::default().read_thread_rows(&at(&folder, "state_5.sqlite"), 5000).unwrap();
    assert_eq!(rows.len(), cases.len());
    for column in ["first_user_message", "sandbox_policy", "approval_mode", "cli_version", "memory_mode"] {
        assert!(rows.iter().all(|row| !row.contains_key(column)));
    }
    let loaded = load(&CodexReader::default(), &options(&folder), now);
    for (number, (title, sidebar, name)) in cases.into_iter().enumerate() {
        let wanted = [name, sidebar, title].into_iter().find(|text| !text.is_empty()).unwrap_or_default();
        assert_eq!(thread(&loaded, &uuid(number + 1)).title, wanted);
    }
}

#[test]
fn the_thread_query_reads_at_most_301_characters_of_a_title() {
    let (folder, database) =
        codex_home("create table threads (id text primary key, title text, updated_at_ms integer, archived integer);");
    // A character outside the BMP is one character for SQLite and for the row cut, not two.
    let titles = ["a".repeat(299), "😀".repeat(300), "a".repeat(301), "😀".repeat(5000), "b".repeat(2_000_000)];
    for (index, title) in titles.iter().enumerate() {
        database.execute("insert into threads values (?, ?, ?, 0)", (uuid(index), title, 1000 + index as i64)).unwrap();
    }
    let rows = StateFiles::default().read_thread_rows(&at(&folder, "state_5.sqlite"), 5000).unwrap();
    // The newest one comes first.
    let lengths: Vec<usize> = rows.iter().rev().map(|row| row["title"].as_str().unwrap().chars().count()).collect();
    assert_eq!(lengths, [299, 300, 301, 301, 301]);
}

#[test]
fn the_codex_source_warns_only_when_no_unarchived_root_can_read_its_session_log() {
    let logs = TempDir::new().unwrap();
    let now = ms("2026-08-01T12:00:00.000Z");
    // A log with a turn, a log with no event that ASB reads, and an empty log. `gone` has no file.
    fs::write(at(&logs, "turn"), event(now, json!({ "type": "task_complete" }))).unwrap();
    fs::write(at(&logs, "quiet"), json!({ "payload": { "type": "token_count" } }).to_string()).unwrap();
    fs::write(at(&logs, "empty"), "").unwrap();
    let child = json!({ "subagent": { "thread_spawn": { "parent_thread_id": uuid(1) } } }).to_string();
    let reader = CodexReader::default();
    // A row is the log, the archived mark, and the subagent mark.
    let is_warning = |rows: &[(&str, bool, bool)]| {
        let (folder, database) = codex_home(
            "create table threads (id text primary key, rollout_path text, source text, thread_source text, updated_at_ms integer, archived integer);",
        );
        for (index, (log, archived, is_child)) in rows.iter().enumerate() {
            let (source, thread_source) = if *is_child { (&*child, "subagent") } else { ("vscode", "user") };
            let values = (uuid(index + 1), at(&logs, log), source, thread_source, now, archived);
            database.execute("insert into threads values (?, ?, ?, ?, ?, ?)", values).unwrap();
        }
        let options = DashboardOptions { board_roots_only: true, ..options(&folder) };
        let loaded = load(&reader, &options, now);
        // The threads of an unreadable log stay.
        assert_eq!(loaded.threads.len(), rows.len());
        assert!(loaded.provider.installed);
        match loaded.provider.status {
            ProviderStatus::Warning => {
                assert_eq!(
                    loaded.provider.message,
                    "ASB cannot read the Codex session logs, so Codex cards show Unknown."
                );
                true
            }
            status => {
                assert_eq!((status, &*loaded.provider.message), (ProviderStatus::Ready, ""));
                false
            }
        }
    };
    let root = |log| (log, false, false);
    assert!(is_warning(&[root("gone"), root("gone")]));
    assert!(is_warning(&[root("gone")]));
    // A readable log, with or without an event, shows that the reader works. A broken log then shows only its own card.
    for log in ["turn", "quiet", "empty"] {
        assert!(!is_warning(&[root("gone"), root(log)]));
    }
    assert!(!is_warning(&[root("turn"), root("quiet")]));
    // No unarchived root: no rows, an archived row, or a child with no log.
    assert!(!is_warning(&[]));
    assert!(!is_warning(&[("gone", true, false)]));
    assert!(!is_warning(&[root("turn"), ("gone", false, true)]));
    assert!(is_warning(&[root("gone"), ("turn", false, true)]));
}

#[test]
fn codex_titles_keep_the_raw_session_index_name() {
    let title = "  https://example.test/title\nRaw name  ";
    let index = parse_session_index(&json!({ "id": "synthetic-thread", "thread_name": title }).to_string());
    assert_eq!(index["synthetic-thread"], title);
}

#[test]
fn raw_codex_attachment_text_resolves_questions_while_scaffold_and_internal_context_keep_them_pending() {
    let signals = |message: &str| {
        let arguments = json!({ "questions": [{ "id": "one" }] }).to_string();
        parse(&jsonl(&[
            json!({ "payload": { "type": "task_started" } }).to_string(),
            json!({ "payload": { "type": "function_call", "name": "request_user_input", "call_id": "synthetic-question", "arguments": arguments } })
                .to_string(),
            json!({ "payload": { "type": "user_message", "message": message } }).to_string(),
        ]))
    };
    for (message, awaiting) in [
        ("https://example.test/report", false),
        ("<image name=\"example\" path=\"/tmp/synthetic.png\"></image>", false),
        ("# Files mentioned by the user:\n## synthetic.pdf: /tmp/synthetic.pdf", false),
        ("# Files mentioned by the user:\n## My request for Codex:", true),
        ("<environment_context>Synthetic context.</environment_context>", true),
        ("<codex_internal_context source=\"goal\">Synthetic continuation.</codex_internal_context>", true),
    ] {
        assert_eq!(signals(message).questions.awaiting_user_input, awaiting, "{message}");
        assert_eq!(signals(message).lifecycle.agent_running, Some(true));
    }
}

fn digest(value: &Value) -> String {
    Sha256::digest(value.to_string()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `switchboard.test.mjs: Codex native read status matches one metadata identity and the exact local host only` has the same cases.
#[test]
fn codex_cached_native_read_status_keeps_identity_local_host_uuid_and_exact_matching_rules() {
    let identity = digest(&json!(["chatgpt", "synthetic-account", "synthetic-user"]));
    let local_host = format!("local:{}", digest(&json!(["local", "local", null])));
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let state = |version: u32, identities: Value| -> GlobalState {
        let state = json!({ "electron-thread-read-state-v1": { "version": version, "unreadByIdentity": identities } });
        parse_codex_global_state(&state.to_string()).unwrap()
    };
    let with_hosts = |hosts: Value| state(1, json!({ &identity: hosts }));
    let status = |id: &str, user: &str, state: &GlobalState| {
        let read = codex_native_read_status(id, &"synthetic-account".into(), &user.into(), state).unwrap();
        (read.native_unread, read.read_status)
    };
    let (read, unread, unknown) = ((Some(false), "read"), (Some(true), "unread"), (None, "unknown"));
    let good = with_hosts(json!({ &local_host: [id] }));
    assert_eq!(status(id, "synthetic-user", &good), unread);
    assert_eq!(status(&id.to_uppercase(), "synthetic-user", &good), read);
    assert_eq!(status(id, "synthetic-user", &with_hosts(json!({ &local_host: [], "durable:remote": [id] }))), read);
    for invalid in [
        with_hosts(json!({ "durable:remote": [id] })),
        with_hosts(json!({ "local:other": [id] })),
        with_hosts(json!({ &local_host: [42] })),
        with_hosts(json!({ &local_host: ["not-a-uuid"] })),
        state(1, json!({ &identity: { &local_host: [id] }, "other-identity": { &local_host: [id] } })),
        state(2, json!({ &identity: { &local_host: [id] } })),
        GlobalState::default(),
        parse_codex_global_state("null").unwrap(),
    ] {
        assert_eq!(status(id, "synthetic-user", &invalid), unknown);
    }
    assert_eq!(status(id, "other-user", &good), unknown);
    assert_eq!(status(id, "", &good), unknown);
}

#[test]
fn the_thread_query_runs_again_only_when_the_database_signature_changes_or_is_too_recent() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "state_5.sqlite");
    let write = |sql: &str, at_ms| {
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        set_file_time(&path, at_ms);
    };
    let old = (now_ms() / 1000 - 60) * 1000;
    write(
        "create table threads (id text primary key, title text, updated_at_ms integer); insert into threads values ('a', 'One', 1);",
        old,
    );
    let files = StateFiles::default();
    let rows = || files.read_thread_rows(&path, 5000).unwrap();
    let title = || rows()[0]["title"].as_str().unwrap().to_owned();
    // Same length titles keep the file size, and the file time goes back: only the query can see the change.
    let retitle = |title: &str, at_ms| write(&format!("update threads set title = '{title}'"), at_ms);
    let first = rows();
    assert_eq!(title(), "One");
    retitle("Two", old);
    assert_eq!(title(), "One");
    assert!(Arc::ptr_eq(&first, &rows()));
    // Another limit, or a changed time, runs the query again.
    assert_eq!(files.read_thread_rows(&path, 4999).unwrap()[0]["title"], "Two");
    set_file_time(&path, old + 1000);
    assert_eq!(title(), "Two");
    // A source event for the database or its WAL file drops the kept result.
    retitle("Six", old + 1000);
    assert_eq!(title(), "Two");
    files.invalidate(Some(&format!("{path}-wal")));
    assert_eq!(title(), "Six");
    // A file changed less than 1 s before the stat is not a stable signature. A time ahead of the clock counts the same, and a slow test machine
    // cannot make it older than 1 s.
    let recent = now_ms() + 30_000;
    retitle("Ten", recent);
    assert_eq!(title(), "Ten");
    retitle("Two", recent);
    assert_eq!(title(), "Two");
}
