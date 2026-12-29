//! `test/codex-data.test.mjs`, without the board rows of part 2A. In other places: the statements of one Bridge read (`bridge_rows`) and of one
//! thread read (`codex::database`). There is no `sqlite3` command here.

use std::fs;
use std::time::Instant;

use asb_core::codex::database::{StateFiles, parse_session_index};
use asb_core::codex::rollout::RolloutReader;
use asb_core::codex::rows::CodexReader;
use asb_core::insights::{SessionTitles, enrich_threads};
use asb_core::sqlite::Row;
use serde_json::json;
use tempfile::TempDir;

use super::support::{append, codex_home, event, jsonl, load, ms, options, parse, read, thread, uuid};
use crate::support::at;

const FINAL_AT_MS: f64 = 1_777_444_508_583.0;

#[test]
fn reads_the_full_codex_thread_window_by_default_for_the_dashboard() {
    let rows: String =
        (1..=181).map(|number| format!("insert into threads values ('thread-{number}', {number});")).collect();
    let (folder, _) = codex_home(&format!("create table threads (id text primary key, updated_at_ms integer); {rows}"));
    let database = at(&folder, "state_5.sqlite");
    let count = |limit| StateFiles::default().read_thread_rows(&database, limit).unwrap().len();
    // The limit is held between 1 and 5000.
    assert_eq!([0, 1, 2, 5000, 5001, usize::MAX].map(count), [1, 1, 2, 181, 181, 181]);
}

#[test]
fn keeps_completion_signals_and_ignores_token_count_events_in_rollout_jsonl() {
    let signals = parse(&jsonl(&[
        json!({ "type": "event_msg", "payload": { "type": "task_started" } }).to_string(),
        json!({ "type": "event_msg", "payload": { "type": "token_count",
            "info": { "total_token_usage": { "total_tokens": 112 }, "model_context_window": 258_400 },
            "rate_limits": { "limit_id": "codex", "primary": { "used_percent": 6, "window_minutes": 300, "resets_at": 1_777_373_828 } } } })
        .to_string(),
        event(FINAL_AT_MS as i64, json!({ "type": "agent_message", "text": "Done. Ready for review.", "phase": "final_answer" })),
    ]));
    assert_eq!(signals.lifecycle.agent_running, Some(true));
    assert_eq!(signals.latest_agent_final_at_ms, Some(FINAL_AT_MS));
}

#[test]
fn tracks_a_later_user_message_after_an_agent_final_answer() {
    let signals = parse(&jsonl(&[
        event(FINAL_AT_MS as i64, json!({ "type": "agent_message", "message": "Done.", "phase": "final_answer" })),
        event(1_777_444_560_000, json!({ "type": "user_message", "message": "再改一下" })),
    ]));
    assert_eq!(signals.latest_agent_final_at_ms, Some(FINAL_AT_MS));
    assert_eq!(signals.latest_user_message_at_ms, Some(1_777_444_560_000.0));
}

#[test]
fn parses_codex_session_index_titles_used_by_the_sidebar() {
    let id = "123e4567-e89b-42d3-a456-426614174003";
    let titles = parse_session_index(&jsonl(&[
        json!({ "id": id, "thread_name": "调研 /goal 新命令", "updated_at": "2026-05-08T14:04:31.849624Z" })
            .to_string(),
        "{bad json}".into(),
        json!({ "id": "empty", "thread_name": "" }).to_string(),
    ]));
    assert_eq!(titles, SessionTitles::from([(id.into(), "调研 /goal 新命令".into())]));
}

#[test]
fn takes_the_titles_of_the_codex_sidebar_index_and_the_own_name_of_a_thread_wins() {
    let rows = [
        json!({ "id": "visible-thread", "title": "Stored title" }),
        json!({ "id": "hidden-thread", "title": "Old title" }),
        json!({ "id": "named-thread", "name": "Own name", "title": "Stored title" }),
    ]
    .map(|row| Row(row.as_object().unwrap().clone()));
    let titles = ["visible-thread", "named-thread"].map(|id| (id.into(), "Sidebar title".into())).into();
    let threads = enrich_threads(&rows, Some(&titles)).unwrap();
    let titles: Vec<&str> = threads.iter().map(|thread| &*thread.title).collect();
    assert_eq!(titles, ["Sidebar title", "Old title", "Own name"]);
}

#[test]
fn keeps_a_thread_in_progress_when_commentary_follows_the_latest_user_message() {
    let signals = parse(&jsonl(&[
        event(FINAL_AT_MS as i64, json!({ "type": "agent_message", "message": "Done.", "phase": "final_answer" })),
        event(1_777_446_052_131, json!({ "type": "user_message", "message": "增加运行状态" })),
        event(1_777_446_073_213, json!({ "type": "agent_message", "message": "我先看一下。", "phase": "commentary" })),
    ]));
    assert_eq!(signals.latest_agent_final_at_ms, Some(FINAL_AT_MS));
    assert_eq!(signals.latest_user_message_at_ms, Some(1_777_446_052_131.0));
}

#[test]
fn ignores_malformed_rollout_jsonl_lines() {
    let signals = parse("{bad json}\n{\"type\":\"event_msg\",\"payload\":{\"type\":\"message\"}}");
    assert_eq!(signals.lifecycle.agent_running, None);
}

#[test]
fn skips_rollout_jsonl_lines_that_parse_to_a_non_object() {
    let started_at = ms("2026-04-29T07:00:00.000Z");
    let started = event(started_at, json!({ "type": "task_started" }));
    let junk = "null\n5\n\"text\"\ntrue\n[]";
    assert_eq!(parse(&format!("{junk}\n{started}\n{junk}")).lifecycle.agent_running, Some(true));

    // The start is before the bounded tail, so the lifecycle scan must also skip the lines.
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout.jsonl");
    let filler =
        json!({ "type": "response_item", "payload": { "type": "reasoning", "encrypted_content": "x".repeat(4096) } });
    fs::write(&path, format!("{junk}\n{started}\n{junk}\n{filler}\n{junk}")).unwrap();
    let signals = read(&RolloutReader::default(), &path, 128, 512);
    assert_eq!(signals.lifecycle.agent_running, Some(true));
    assert_eq!(signals.lifecycle.agent_started_at_ms, Some(started_at as f64));
}

#[test]
fn a_long_user_message_of_paths_resolves_questions_without_the_path_scan() {
    let paths: Vec<String> = (0..8000).map(|index| format!("/tmp/synthetic/folder-{index}/file")).collect();
    let message = paths.join(" ");
    assert!(message.len() > 200 * 1024);
    let text = jsonl(&[
        json!({ "payload": { "type": "task_started" } }).to_string(),
        json!({ "payload": { "type": "function_call", "name": "request_user_input", "call_id": "synthetic-question",
            "arguments": json!({ "questions": [{ "id": "one" }] }).to_string() } })
        .to_string(),
        json!({ "payload": { "type": "user_message", "message": message } }).to_string(),
    ]);
    // A first call compiles the patterns, which takes most of the time in a debug build.
    parse(&text);
    // The limit of 1.26.0 is for optimized code. A debug build on a slow PC needs about 300 ms.
    let limit = if cfg!(debug_assertions) { 1000 } else { 200 };
    let started = Instant::now();
    assert!(!parse(&text).questions.awaiting_user_input);
    assert!(started.elapsed().as_millis() < limit, "parse took {:?}", started.elapsed());
}

#[test]
fn expands_the_rollout_tail_when_bulky_output_hides_the_latest_user_turn() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout.jsonl");
    let lines = [
        event(FINAL_AT_MS as i64, json!({ "type": "agent_message", "message": "Done.", "phase": "final_answer" })),
        event(1_777_446_052_131, json!({ "type": "user_message", "message": "继续改状态" })),
        event(1_777_446_060_000, json!({ "type": "reasoning", "encrypted_content": "x".repeat(2048) })),
        event(1_777_446_073_213, json!({ "type": "agent_message", "message": "我先看一下。", "phase": "commentary" })),
    ];
    fs::write(&path, lines.join("\n")).unwrap();
    let signals = read(&RolloutReader::default(), &path, 128, 8192);
    assert_eq!(signals.latest_agent_final_at_ms, Some(FINAL_AT_MS));
    assert_eq!(signals.latest_user_message_at_ms, Some(1_777_446_052_131.0));
}

#[test]
fn finds_an_active_task_lifecycle_before_the_bounded_rollout_tail() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, "rollout.jsonl");
    let started_at = ms("2026-04-29T07:00:00.000Z");
    let lines = [
        event(started_at, json!({ "type": "task_started" })),
        event(started_at + 60_000, json!({ "type": "reasoning", "encrypted_content": "x".repeat(4096) })),
        event(
            started_at + 120_000,
            json!({ "type": "token_count", "info": { "total_token_usage": { "total_tokens": 1600 } } }),
        ),
    ];
    fs::write(&path, lines.join("\n")).unwrap();
    let lifecycle = read(&RolloutReader::default(), &path, 128, 512).lifecycle;
    assert_eq!(lifecycle.agent_running, Some(true));
    assert_eq!(lifecycle.agent_started_at_ms, Some(started_at as f64));
    assert_eq!(lifecycle.agent_activity_at_ms, Some((started_at + 120_000) as f64));
}

#[test]
fn reads_codex_threads_when_the_threads_table_lacks_selected_columns() {
    let (folder, _) = codex_home(
        "create table threads (id text primary key, rollout_path text, title text, updated_at_ms integer);
         insert into threads values ('thread-1', '/tmp/missing-rollout.jsonl', 'Minimal thread', 1800000000000);",
    );
    let rows = StateFiles::default().read_thread_rows(&at(&folder, "state_5.sqlite"), 5000).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((&rows[0]["id"], &rows[0]["title"]), (&json!("thread-1"), &json!("Minimal thread")));
    assert!(rows[0]["tokens_used"].is_null() && rows[0]["updated_at"].is_null());

    let loaded = load(&CodexReader::default(), &options(&folder), 1_800_000_001_000);
    assert_eq!(thread(&loaded, "thread-1").title, "Minimal thread");
}

#[test]
fn reads_codex_threads_without_goals_when_thread_goals_lacks_a_goal_column() {
    let (folder, _) = codex_home(
        "create table threads (id text primary key, rollout_path text, title text, updated_at_ms integer);
         insert into threads values ('thread-1', '/tmp/a.jsonl', 'First', 2), ('thread-2', '/tmp/b.jsonl', 'Second', 1);
         create table thread_goals (thread_id text, goal_id text, status text, tokens_used integer,
           time_used_seconds integer, created_at_ms integer, updated_at_ms integer);
         insert into thread_goals values ('thread-1', 'goal-1', 'active', 5, 6, 7, 8);",
    );
    let rows = StateFiles::default().read_thread_rows(&at(&folder, "state_5.sqlite"), 5000).unwrap();
    assert_eq!(rows.iter().map(|row| &row["id"]).collect::<Vec<_>>(), ["thread-1", "thread-2"]);
    assert!(rows.iter().all(|row| row["goal_id"].is_null() && row["goal_status"].is_null()));
}

#[test]
fn rollout_entries_that_an_open_writes_with_no_turn_are_not_activity() {
    let start = ms("2026-10-08T12:00:00.000Z");
    let entry = |offset: i64, kind: &str, payload| {
        json!({ "timestamp": super::support::iso(start + offset), "type": kind, "payload": payload }).to_string()
    };
    let mut lines = vec![
        entry(0, "session_meta", json!({ "id": "thread-1" })),
        entry(1000, "event_msg", json!({ "type": "task_started" })),
        entry(2000, "turn_context", json!({ "turn_id": "turn-1" })),
        entry(3000, "event_msg", json!({ "type": "agent_message", "message": "Done.", "phase": "final_answer" })),
        entry(4000, "event_msg", json!({ "type": "task_complete" })),
    ];
    let turn_end = Some((start + 4000) as f64);
    assert_eq!(parse(&lines.join("\n")).latest_event_at_ms, turn_end);
    lines.extend([
        entry(
            60_000,
            "event_msg",
            json!({ "type": "thread_settings_applied", "thread_id": "thread-1", "thread_settings": {} }),
        ),
        entry(120_000, "session_meta", json!({ "id": "thread-1" })),
        entry(180_000, "turn_context", json!({ "turn_id": "turn-2" })),
        // The flat form has the type at the top.
        json!({ "timestamp": "2026-10-08T13:00:00.000Z", "type": "thread_settings_applied" }).to_string(),
    ]);
    let signals = parse(&lines.join("\n"));
    assert_eq!((signals.latest_event_at_ms, signals.lifecycle.latest_lifecycle_at_ms), (turn_end, turn_end));
    assert_eq!(signals.lifecycle.agent_running, Some(false));
    // A rollout with no turn entry has no activity time.
    assert_eq!(parse(&lines[5..].join("\n")).latest_event_at_ms, None);
}

#[test]
fn opening_a_codex_thread_keeps_the_time_and_the_place_of_its_row_until_a_new_turn() {
    let now = ms("2026-10-08T12:00:00.000Z");
    let ago = |minutes: f64| now - (minutes * 60_000.0) as i64;
    let entry = |minutes, payload| event(ago(minutes), payload);
    let turn = |start, end| {
        jsonl(&[
            entry(start, json!({ "type": "task_started" })),
            entry(end + 0.1, json!({ "type": "agent_message", "message": "Done.", "phase": "final_answer" })),
            entry(end, json!({ "type": "task_complete" })),
        ])
    };
    let settings = jsonl(&[entry(
        1.0,
        json!({ "type": "thread_settings_applied", "thread_id": "synthetic", "thread_settings": {} }),
    )]);
    let (folder, database) = codex_home(
        "create table threads (id text primary key, rollout_path text, title text, source text, created_at_ms integer,
           updated_at_ms integer, archived integer);",
    );
    let meta =
        json!({ "timestamp": super::support::iso(ago(120.0)), "type": "session_meta", "payload": { "id": "bare" } });
    fs::write(at(&folder, "opened"), turn(110.0, 100.0)).unwrap();
    fs::write(at(&folder, "other"), turn(60.0, 50.0)).unwrap();
    fs::write(at(&folder, "bare"), format!("{meta}\n{settings}")).unwrap();
    for (id, minutes) in [("opened", 100.0), ("other", 50.0), ("bare", 1.0), ("missing", 7.0)] {
        let values = (id, at(&folder, id), ago(120.0), ago(minutes));
        database.execute("insert into threads values (?, ?, 'Title', 'vscode', ?, ?, 0)", values).unwrap();
    }
    let move_time = |minutes| {
        database.execute("update threads set updated_at_ms = ? where id = 'opened'", [ago(minutes)]).unwrap();
    };
    let reader = CodexReader::default();
    let time = |id: &str| thread(&load(&reader, &options(&folder), now), id).updated_at_ms as i64;
    // A rollout with no turn entry and a missing rollout keep the database time.
    assert_eq!(["opened", "other", "bare", "missing"].map(time), [100.0, 50.0, 1.0, 7.0].map(ago));

    // The app opens the old thread: it writes a settings entry, and Codex moves the database time.
    append(&at(&folder, "opened"), settings);
    move_time(1.0);
    assert_eq!(["opened", "other"].map(time), [100.0, 50.0].map(ago));

    // A new turn is activity: the time and the place move.
    append(&at(&folder, "opened"), turn(0.5, 0.2));
    move_time(0.2);
    assert_eq!(["opened", "other"].map(time), [0.2, 50.0].map(ago));
}

/// The loader half of `a Codex root counts its unarchived running subagents ...`: the board counts the agents, not the loader.
#[test]
fn the_loader_gives_the_state_of_each_subagent_and_no_count() {
    let now = ms("2026-10-08T12:00:00.000Z");
    let (folder, database) = codex_home(
        "create table threads (id text primary key, rollout_path text, title text, source text, created_at_ms integer,
           updated_at_ms integer, archived integer);",
    );
    let entry = |kind: &str| format!("{}\n", event(now - 60_000, json!({ "type": kind })));
    let running = entry("task_started");
    let ended = format!("{running}{}", entry("task_complete"));
    let spawn = |parent| json!({ "subagent": { "thread_spawn": { "parent_thread_id": uuid(parent) } } }).to_string();
    let rows = [
        (1, &ended, "vscode".to_owned(), 0),
        (2, &running, spawn(1), 0),
        (3, &ended, spawn(1), 0),
        (4, &running, spawn(3), 0),
        (5, &running, spawn(1), 1),
        (6, &ended, "cli".into(), 0),
    ];
    for (number, text, source, archived) in &rows {
        let path = at(&folder, &format!("rollout-{number}.jsonl"));
        fs::write(&path, text).unwrap();
        let values = (uuid(*number), path, source, now - 60_000 + *number as i64, archived);
        database.execute("insert into threads values (?, ?, 'Synthetic', ?, 0, ?, ?)", values).unwrap();
    }
    let loaded = load(&CodexReader::default(), &options(&folder), now);
    assert!(loaded.threads.iter().all(|thread| thread.background_agents == 0 && thread.background_commands == 0));
    let running = |number| thread(&loaded, &uuid(number)).lifecycle_running;
    assert_eq!(
        [1, 2, 3, 4, 5, 6].map(running),
        [Some(false), Some(true), Some(false), Some(true), Some(true), Some(false)]
    );
    assert_eq!(
        (&*thread(&loaded, &uuid(6)).provider, &*thread(&loaded, &uuid(4)).parent_thread_id),
        ("codex-cli", &*uuid(3))
    );

    // The board reads no log of an archived child.
    let options = asb_core::codex::rows::DashboardOptions { board_roots_only: true, ..options(&folder) };
    let loaded = load(&CodexReader::default(), &options, now);
    assert_eq!(thread(&loaded, &uuid(4)).lifecycle_running, Some(true));
    assert_eq!(thread(&loaded, &uuid(5)).lifecycle_running, None);
}
