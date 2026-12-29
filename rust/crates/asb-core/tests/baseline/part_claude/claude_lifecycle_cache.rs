//! `test/claude-lifecycle-cache.test.mjs`. The row states go with the dashboard; here, `lifecycle_running` stands for them.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use asb_core::reader::FileScan;
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::fixture::*;

fn result(offset: i64, reason: &str) -> Value {
    event("result", offset, json!({ "terminal_reason": reason }))
}

fn log(index: usize) -> String {
    format!("projects/session-{index}.jsonl")
}

fn sessions(count: usize, records: &Value) -> Fixture {
    let fixture = Fixture { max_bytes: 256, ..Fixture::new() };
    for index in 0..count {
        fixture.session(&index.to_string(), json!({ "cliSessionId": format!("session-{index}") }));
        fixture.write(&log(index), jsonl(records));
    }
    fixture
}

fn started() -> Value {
    json!([prompt(-1000), padding(-500, 2048)])
}

/// The last end of the group: its kind and its time.
fn end_of(thread: &Thread) -> (Option<bool>, &str, f64) {
    let kind = thread.group_task_end_kind.as_deref().unwrap();
    (thread.lifecycle_running, kind, thread.group_task_ended_at_ms.unwrap())
}

#[test]
fn claude_index_invalidation_keeps_rows_and_finds_a_changed_lifecycle() {
    let fixture = sessions(3, &started());
    let load = || fixture.load_all(ms(1000)).threads;
    let all_work = |threads: &[Arc<Thread>]| threads.iter().all(|thread| thread.lifecycle_running == WORKING);
    assert!(all_work(&load()));
    load();
    fixture.reader.invalidate(None);
    assert!(all_work(&load()));

    fixture.append_records(&log(0), &result(100, "completed"));
    fixture.reader.invalidate(None);
    let threads = load();
    let changed = threads.iter().find(|thread| thread.external_id == "local_0").unwrap();
    assert_eq!(end_of(changed), (IDLE, "task_complete", ms(100)));
}

#[test]
fn claude_lifecycle_recovery_detects_same_size_rewrites_and_targeted_invalidation() {
    let records = json!([prompt(-1000), result(-900, "completed"), padding(-500, 2048)]);
    let rewritten = jsonl(&records).replace("completed", "cancelled");
    assert_eq!(rewritten.len(), jsonl(&records).len());
    // The baseline freezes the stat. The change time needs a new tick of the clock of the file system, and a trusted scan keeps the stat
    // of a file that no watcher saw change.
    for changed in ["mtime", "ctime", "invalidated"] {
        let fixture = sessions(1, &records);
        fixture.set_time(&log(0), NOW);
        let is_trusted = changed == "invalidated";
        let load = |now_ms| {
            let scan = if is_trusted { fixture.trusted_scan(&[]) } else { FileScan::untrusted() };
            fixture.load_scan(&scan, now_ms).threads.remove(0)
        };
        let completed = (IDLE, "task_complete", ms(-900));
        assert_eq!(end_of(&load(ms(1000))), completed, "{changed}");
        std::thread::sleep(Duration::from_millis(20));
        fs::write(fixture.path(&log(0)), &rewritten).unwrap();
        fixture.set_time(&log(0), if changed == "mtime" { ms(1) } else { NOW });
        if is_trusted {
            // A time before the last load makes a kept load useless, so the transcript cache answers.
            assert_eq!(end_of(&load(ms(999))), completed, "{changed}");
            fixture.invalidate(&log(0), false);
            let thread = fixture.load_scan(&fixture.trusted_scan(&[&log(0)]), ms(1000)).threads.remove(0);
            assert_eq!(end_of(&thread).1, "cancelled", "{changed}");
        } else {
            let thread = load(ms(1000));
            assert_eq!((end_of(&thread).0, end_of(&thread).1), (IDLE, "cancelled"), "{changed}");
        }
    }
}

#[test]
fn claude_append_checkpoints_recover_from_truncation_replacement_and_a_changed_append_boundary() {
    let records = json!([prompt(-1000), padding(-950, 2048), result(-900, "completed")]);
    let cancelled = jsonl(&records).replace("completed", "cancelled");
    for change in ["truncation", "replacement", "rewrite-and-grow"] {
        let fixture = sessions(1, &records);
        let load = || fixture.load_at(ms(1000));
        assert_eq!(end_of(&load()), (IDLE, "task_complete", ms(-900)));
        match change {
            "truncation" => fixture.write(&log(0), jsonl(&prompt(-800))),
            "replacement" => fixture.replace(&log(0), &cancelled),
            _ => fixture.write(&log(0), cancelled.clone() + &jsonl(&padding(-700, 10))),
        }
        fixture.invalidate(&log(0), false);
        let recovered = load();
        let wanted = if change == "truncation" { (WORKING, "", 0.0) } else { (IDLE, "cancelled", ms(-900)) };
        assert_eq!(end_of(&recovered), wanted, "{change}");
    }
}

#[test]
fn claude_local_command_records_after_a_completed_turn_do_not_start_work() {
    let user = |content: &str| event("user", -800, json!({ "isMeta": false, "message": { "content": content } }));
    let ended = json!([prompt(-1000), end(-900)]);
    for content in [
        "<local-command-caveat>Caveat: local command.</local-command-caveat>",
        "<command-name>/status</command-name>",
        "<local-command-stdout>Ready.</local-command-stdout>",
    ] {
        let signals = parse(&json!([ended, user(content)]), false);
        assert_eq!(signals.lifecycle.running, IDLE, "{content}");
        assert_eq!(signals.latest_user_message_at_ms, Some(ms(-1000)), "{content}");
        assert_eq!(signals.lifecycle.ended_at_ms, ms(-900), "{content}");

        let active = parse(&json!([ended, user(content), thinking(-700)]), false).lifecycle;
        assert_eq!((active.running, active.started_at_ms), (WORKING, ms(-700)), "{content}");
    }
    for content in ["Run the next task.", "ok", "okay", "y", "1", ".", "继续"] {
        let reply = parse(&json!([ended, user(content)]), false);
        assert_eq!((reply.lifecycle.running, reply.lifecycle.started_at_ms), (WORKING, ms(-800)), "{content}");
        assert_eq!(reply.latest_user_message_at_ms, Some(ms(-800)), "{content}");
    }
    for content in ["", "  "] {
        assert_eq!(parse(&json!([ended, user(content)]), false).lifecycle.running, IDLE, "{content:?}");
    }
}
