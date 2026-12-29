//! `test/asb-data-performance.test.mjs`: the Claude reader. "two stores share rows and disabling one preserves the other" goes through the
//! dashboard load (2A).

use std::sync::Arc;

use asb_core::claude::desktop::DEFAULT_MAX_JSONL_BYTES;
use asb_core::reader::{FileScan, ProviderStatus, ReaderSource};
use serde_json::json;

use super::fixture::*;

/// Adds the session `local_<index>` with a transcript in its own project folder.
fn add_session(fixture: &Fixture, index: &str) {
    let session = json!({
        "sessionId": format!("local_{index}"), "cliSessionId": format!("session-{index}"),
        "title": format!("Task {index}"), "cwd": "/tmp/work",
    });
    fixture.write(&metadata(index), session.to_string());
    let text = json!([{ "type": "text", "text": "In progress." }]);
    let message = json!({ "message": { "id": "message", "usage": { "input_tokens": 123 }, "content": text } });
    fixture.write(&log(index), jsonl(&json!([prompt(-1000), event("assistant", 0, message)])));
}

fn metadata(index: &str) -> String {
    format!("Claude/claude-code-sessions/account/local_{index}.json")
}

fn log(index: &str) -> String {
    format!("projects/project-{index}/session-{index}.jsonl")
}

#[test]
fn the_claude_reader_keeps_no_prompt_or_answer_text_in_its_rows_or_cached_signals() {
    // Each long text has a marker: a copy of it in a row or in a cache entry is a leak.
    let text = |name: &str| format!("PRIVATE-{name} {}", "text ".repeat(1000));
    let user = |offset, name: &str| event("user", offset, json!({ "message": { "content": text(name) } }));
    let answer = json!([{ "type": "text", "text": text("answer") }]);
    let records = json!([
        user(-5000, "first"),
        event("assistant", -4000, json!({ "message": { "stop_reason": "end_turn", "content": answer } })),
        event("result", -3900, json!({ "result": text("result") })),
        user(-1000, "latest"),
    ]);
    let thread = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES).load();
    // The state, the row time, and the sounds still come from the times of the messages.
    assert_eq!((thread.latest_user_message_at_ms, thread.lifecycle_running), (ms(-1000), WORKING));
    // The signals are what the caches keep.
    for kept in [format!("{thread:?}"), format!("{:?}", parse(&records, false))] {
        assert!(!kept.contains("PRIVATE-"));
    }
}

/// The baseline freezes the stats. Here, a trusted scan keeps the stat of a file that no watcher saw change.
#[test]
fn backend_source_events_invalidate_claude_metadata_with_identical_file_stats() {
    let fixture = Fixture::new();
    add_session(&fixture, "1");
    let title =
        |changes: &[&str], now_ms| fixture.load_scan(&fixture.trusted_scan(changes), now_ms).threads[0].title.clone();
    assert_eq!(title(&[], NOW), "Task 1");
    let file = metadata("1");
    let renamed = std::fs::read_to_string(fixture.path(&file)).unwrap().replace("Task 1", "Task 2");
    fixture.write(&file, renamed);
    // Once from the kept load, and once from the caches of the files.
    assert_eq!(title(&[], NOW), "Task 1");
    assert_eq!(title(&[], ms(-1)), "Task 1");
    fixture.invalidate(&file, true);
    assert_eq!(title(&[&file], NOW), "Task 2");
}

#[test]
fn claude_asb_caches_unchanged_metadata_and_indices_detects_new_and_renamed_sessions() {
    let fixture = Fixture { strict: true, ..Fixture::new() };
    add_session(&fixture, "1");
    let first = fixture.load();
    assert_eq!(first.latest_user_message_at_ms, ms(-1000));
    let (hits, bytes) = (fixture.reader.cache_stats().project_index_hits, fixture.bytes_read());
    assert_eq!(fixture.load_at(ms(1000)).latest_user_message_at_ms, first.latest_user_message_at_ms);
    assert_eq!((fixture.reader.cache_stats().project_index_hits, fixture.bytes_read()), (hits + 1, bytes));
    fixture.append_records(&log("1"), &end(100));
    fixture.invalidate(&log("1"), false);
    assert_eq!(fixture.load().latest_agent_final_at_ms, ms(100));
    let renamed = metadata("renamed");
    std::fs::rename(fixture.path(&metadata("1")), fixture.path(&renamed)).unwrap();
    let session = json!({ "sessionId": "local_1", "cliSessionId": "session-1", "title": "New title" });
    fixture.write(&renamed, session.to_string());
    add_session(&fixture, "2");
    let added = fixture.load_all(NOW).threads;
    assert_eq!(added.len(), 2);
    assert_eq!(added.iter().find(|thread| thread.external_id == "local_1").unwrap().title, "New title");
    fixture.write(&renamed, "{invalid");
    let broken = fixture.load_all(NOW);
    assert_eq!(broken.provider.status, ProviderStatus::Warning);
    assert_eq!(broken.provider.metadata_read_errors, Some(1));
    assert_eq!(broken.threads.len(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn claude_asb_bounds_parse_concurrency() {
    // The start of a program in another test holds the open files for a moment, and their close then comes late.
    let test = "part_claude::asb_data_performance::claude_asb_bounds_parse_concurrency";
    let Some(()) = crate::support::in_own_process(test, &[]) else { return };
    let fixture = Fixture::new();
    for index in 0..520 {
        let id = format!("session-{index}");
        fixture.session(&index.to_string(), json!({ "cliSessionId": id }));
        fixture.write(&format!("projects/project/{id}.jsonl"), jsonl(&prompt(-1000)));
    }
    let opens = Opens::of(&fixture.path("projects/project"));
    assert_eq!(fixture.load_all(NOW).threads.len(), 520);
    let (mut active, mut most, mut opened) = (0_usize, 0, 0);
    for (_, is_open) in opens.take() {
        if is_open {
            active += 1;
            opened += 1;
        } else {
            active -= 1;
        }
        most = most.max(active);
    }
    assert_eq!((opened, active), (520, 0));
    assert!(most <= asb_core::claude::desktop::SIGNAL_CONCURRENCY, "{most}");
}

#[test]
fn claude_recovers_linked_child_lifecycle_outside_the_tail_and_reuses_append_checkpoints() {
    let records = json!([
        prompt(-1000),
        open_call(-900, "launch", "Agent"),
        done(-899, "launch", launched("background")),
        end(-800),
        padding(-700, 2048),
    ]);
    let child = json!([thinking(-600), padding(-500, 2048)]);
    let fixture = Fixture::with_agent("background", &records, &child, 256);
    let child = child_log("background");
    let running = |now_ms| fixture.load_at(now_ms).lifecycle_running;
    // A child end without a task notification keeps the group Working for 10 s.
    let after_grace = ms(100 + 10_001);
    assert_eq!(running(NOW), WORKING);
    assert_eq!(fixture.load().agent_started_at_ms, ms(-1000));
    let terminal = jsonl(&event("result", 100, json!({ "terminal_reason": "completed" })));
    let (start, rest) = terminal.split_at(terminal.len() / 2);
    fixture.append(&child, start);
    assert_eq!(running(NOW), WORKING);
    fixture.append(&child, rest);
    assert_eq!(running(NOW), WORKING);
    assert_eq!(fixture.load().child_end_grace_at_ms, after_grace - 1.0);
    let end_of = |scan: &FileScan, now_ms| {
        let thread = Arc::unwrap_or_clone(fixture.load_scan(scan, now_ms).threads.remove(0));
        (thread.lifecycle_running, thread.group_task_end_kind.unwrap(), thread.group_task_ended_at_ms.unwrap())
    };
    let completed = (IDLE, "task_complete".to_owned(), ms(100));
    assert_eq!(end_of(&fixture.trusted_scan(&[]), after_grace), completed);
    // A change that no watcher saw keeps the old result; the kept load ends with the older time.
    let contents = std::fs::read_to_string(fixture.path(&child)).unwrap();
    fixture.write(&child, contents.replace("completed", "cancelled"));
    assert_eq!(end_of(&fixture.trusted_scan(&[]), after_grace - 0.5), completed);
    fixture.invalidate(&child, false);
    assert_eq!(end_of(&fixture.trusted_scan(&[&child]), after_grace).1, "cancelled");
}

#[test]
fn claude_asb_signals_skip_usage() {
    let message = json!({ "usage": { "input_tokens": 123 }, "stop_reason": "end_turn", "content": "Done." });
    let signals = parse(&event("assistant", 0, json!({ "message": message })), false);
    assert_eq!(signals.latest_agent_final_at_ms, Some(NOW));
    assert!(!format!("{signals:?}").contains("123"));
}

/// The baseline counts the stats of the 2001 folders. Here, two profiles of one scan get one index of the projects folder.
#[test]
fn claude_profiles_share_directory_checks_and_derived_indices_through_source_invalidation() {
    let fixture = Fixture::new();
    for index in 0..1000 {
        std::fs::create_dir_all(fixture.path(&format!("projects/folder-{index}/subagents"))).unwrap();
    }
    fixture.write("projects/folder-0/shared.jsonl", jsonl(&prompt(-1000)));
    let sources = [0, 1].map(|index| ReaderSource {
        id: format!("claude-{index}"),
        data_dir: fixture.path(&format!("app-{index}")),
        cache_scope: format!("claude-{index}"),
        ..fixture.source.clone()
    });
    let session = |index: usize, id: &str| {
        let file = format!("app-{index}/claude-code-sessions/local_{id}.json");
        let session = json!({ "sessionId": format!("local_{id}"), "cliSessionId": id });
        fixture.write(&file, session.to_string());
    };
    session(0, "shared");
    session(1, "shared");
    fixture.reader.retain_sources(&sources);
    // The `lifecycle_running` of each session of both sources.
    let scan = || -> Vec<(String, Option<bool>)> {
        let scan = FileScan::untrusted();
        let indexes = sources
            .each_ref()
            .map(|source| fixture.reader.project_index(&source.projects_dir, &scan, &source.cache_scope));
        assert!(Arc::ptr_eq(&indexes[0], &indexes[1]));
        let load = |source| {
            let load = asb_core::claude::desktop::DesktopLoad::new(source, &scan, NOW);
            fixture.reader.load_desktop_code_threads(&load).unwrap().threads
        };
        let threads = sources.iter().flat_map(load);
        threads.map(|thread| (thread.external_id.clone(), thread.lifecycle_running)).collect()
    };
    let shared = || ("local_shared".to_owned(), WORKING);
    let new = |running| ("local_new".to_owned(), running);
    assert_eq!(scan(), [shared(), shared()]);
    let hits = fixture.reader.cache_stats().project_index_hits;
    scan();
    assert!(fixture.reader.cache_stats().project_index_hits > hits);

    fixture.write("projects/added/new.jsonl", jsonl(&prompt(0)));
    session(0, "new");
    fixture.invalidate("projects/added/new.jsonl", true);
    let find = |rows: Vec<(String, Option<bool>)>| rows.into_iter().find(|(id, _)| id == "local_new").unwrap();
    assert_eq!(find(scan()), new(WORKING));
    std::fs::rename(fixture.path("projects/added"), fixture.path("projects/renamed")).unwrap();
    fixture.invalidate("projects/added", true);
    assert_eq!(find(scan()), new(WORKING));
    std::fs::remove_dir_all(fixture.path("projects/renamed")).unwrap();
    fixture.invalidate("projects/renamed", true);
    assert_eq!(find(scan()), new(UNKNOWN));
}

/// The baseline stops the first folder read in the middle. Here, changes and loads run at the same time, and the next load after them must
/// see the last state of the folder.
#[test]
fn a_delayed_claude_index_walk_cannot_restore_a_removed_or_invalidated_source_root() {
    let fixture = Fixture::new();
    add_session(&fixture, "1");
    let source = std::slice::from_ref(&fixture.source);
    fixture.reader.retain_sources(source);
    for round in 0..200 {
        let is_there = round % 2 == 0;
        std::thread::scope(|scope| {
            scope.spawn(|| fixture.load_all(NOW));
            scope.spawn(|| {
                let log = fixture.path(&log("1"));
                if is_there {
                    std::fs::remove_file(log).unwrap()
                } else {
                    std::fs::write(log, jsonl(&prompt(0))).unwrap()
                }
                match round % 3 {
                    0 => fixture.reader.retain_sources(&[]),
                    1 => fixture.reader.invalidate(None),
                    _ => fixture.invalidate("projects", true),
                }
            });
        });
        fixture.reader.retain_sources(source);
        let wanted = if is_there { UNKNOWN } else { WORKING };
        assert_eq!(fixture.load().lifecycle_running, wanted, "{round}");
    }
}
