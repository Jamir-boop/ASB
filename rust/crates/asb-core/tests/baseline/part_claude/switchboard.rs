//! `test/switchboard.test.mjs`: what the Claude reader gives. The rows are in 2A, and the pending marks and Discard are in 2B.

use std::sync::Mutex;

use asb_core::claude::desktop::{DesktopLoad, default_claude_app_dir};
use asb_core::claude::group::RootSignals;
use asb_core::claude::rows::{normalize_claude_desktop_code_session, open_claude_thread};
use asb_core::opener::OpenerOptions;
use asb_core::platform::Platform::{Linux, MacOs};
use asb_core::reader::{FileScan, ProviderStatus};
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::fixture::*;
use crate::support::env;

const ID: &str = "123e4567-e89b-12d3-a456-426614174000";
const LOCAL_ID: &str = "local_123e4567-e89b-12d3-a456-426614174000";
fn result(offset: i64, extra: Value) -> Value {
    event("result", offset, extra)
}

/// The session with no transcript.
fn unread(session: &Value) -> Thread {
    normalize_claude_desktop_code_session(session, &RootSignals::default(), 0.0, NOW).unwrap()
}

/// The end of the last turn of the group: its kind and its time.
fn end_of(thread: &Thread) -> (Option<bool>, &str, f64) {
    (thread.lifecycle_running, thread.group_task_end_kind.as_deref().unwrap(), thread.group_task_ended_at_ms.unwrap())
}

#[test]
fn linux_claude_uses_the_xdg_directory_and_opens_the_original_local_session() {
    let folder = |platform, home: &str, config: &str| {
        let env = env(&[("XDG_CONFIG_HOME", config)]);
        default_claude_app_dir(platform, home, &env, |_| false, |_| Ok(vec![]))
    };
    assert_eq!(folder(Linux, "/home/test", ""), "/home/test/.config/Claude");
    assert_eq!(folder(Linux, "/home/test", "/config"), "/config/Claude");
    assert_eq!(folder(MacOs, "/Users/test", ""), "/Users/test/Library/Application Support/Claude");
    let link = format!("claude://code/continue?session={LOCAL_ID}");
    let thread = unread(&json!({ "sessionId": LOCAL_ID, "cliSessionId": ID, "title": "One task" }));
    assert_eq!(thread.app_deep_link, link);
    let calls = Mutex::new(Vec::new());
    let run = |command: &str, args: &[&str], _: &OpenerOptions| {
        calls.lock().unwrap().push((command.to_owned(), args.concat()));
        Ok(())
    };
    assert_eq!(open_claude_thread(&thread, Linux, &run, "").unwrap(), "claude-desktop-deeplink");
    assert_eq!(calls.into_inner().unwrap(), [("xdg-open".to_owned(), link)]);
    let legacy = unread(&json!({ "sessionId": "local_legacy", "cliSessionId": ID }));
    assert_eq!(legacy.app_deep_link, format!("claude://resume?session={ID}"));
}

#[test]
fn a_pending_claude_ask_user_question_waits_and_does_not_block_only_while_a_linked_child_works() {
    let blocked = json!([
        prompt(-10_000),
        open_call(-9_000, "linked", "Agent"),
        done(-8_999, "linked", launched("linked")),
        open_call(-5_000, "ask", "AskUserQuestion"),
    ]);
    let fixture = Fixture::with_transcript(&blocked, LIMITS[0]);
    let scan = |records: Value| {
        fixture.append_records(ROOT, &records);
        fixture.load()
    };
    let question = |thread: &Thread| (thread.awaiting_user_input, thread.question_non_blocking);
    let blocking = scan(json!([]));
    assert_eq!(question(&blocking), (true, false));
    assert_eq!((blocking.awaiting_permission, blocking.pending_tool_count), (true, 1));
    assert_eq!(blocking.latest_user_question_at_ms, ms(-5_000));
    fixture.write(&child_log("linked"), jsonl(&thinking(-4_000)));
    let non_blocking = scan(json!([]));
    assert_eq!(question(&non_blocking), (true, true));
    assert_eq!((non_blocking.awaiting_permission, non_blocking.lifecycle_running), (true, WORKING));
    let permission = scan(open_call(-3_000, "permission", "request_permission"));
    assert_eq!((permission.awaiting_permission, permission.question_non_blocking), (true, false));
    let plan = scan(json!([done(-2_800, "permission", json!({})), open_call(-2_500, "plan", "ExitPlanMode")]));
    assert_eq!((plan.awaiting_permission, plan.question_non_blocking), (true, false));
    let answered = scan(json!([done(-2_000, "plan", json!({})), done(-1_000, "ask", json!({}))]));
    assert_eq!(question(&answered), (false, false));
    assert_eq!((answered.awaiting_permission, answered.lifecycle_running), (false, WORKING));
}

#[test]
fn asb_reports_unavailable_or_corrupt_claude_metadata_without_a_ready_status() {
    let fixture = Fixture { strict: true, ..Fixture::new() };
    let scan = FileScan::untrusted();
    let load = DesktopLoad { strict_metadata_read: true, ..DesktopLoad::new(&fixture.source, &scan, NOW) };
    assert!(fixture.reader.load_desktop_code_threads(&load).is_err());
    fixture.write("Claude/claude-code-sessions/local_bad.json", "{");
    let status = || {
        let loaded = fixture.load_all(NOW);
        (loaded.provider.status, loaded.threads.len())
    };
    assert_eq!(status(), (ProviderStatus::Error, 0));
    fixture.session("good", json!({ "title": "Good" }));
    assert_eq!(status(), (ProviderStatus::Warning, 1));
    assert_eq!(fixture.load().lifecycle_running, UNKNOWN);
}

/// No baseline test: `readFile` gives an error for a read that the disk interrupts, and the next load reads the file again.
#[cfg(target_os = "linux")]
#[test]
fn a_session_file_with_an_interrupted_read_counts_as_an_error_until_the_next_load() {
    let name =
        "part_claude::switchboard::a_session_file_with_an_interrupted_read_counts_as_an_error_until_the_next_load";
    if crate::runtime_text::with_interrupts(name).is_none() {
        return;
    }
    let fixture = Fixture::new();
    let session = r#"{ "sessionId": "local_a" }"#;
    fixture.write("Claude/claude-code-sessions/state-eintr-read/local_a.json", session);
    let loads = [(); 2].map(|()| {
        let loaded = fixture.load_all(NOW);
        (loaded.provider.status, loaded.threads.len())
    });
    assert_eq!(loads, [(ProviderStatus::Error, 0), (ProviderStatus::Desktop, 1)]);
}

/// Discard follows the two last times of the turns.
#[test]
fn claude_cached_root_end_and_start_evidence_shows_a_missed_idle() {
    let fixture = Fixture::with_transcript(&prompt(0), LIMITS[0]);
    let turns = || {
        let thread = fixture.load_at(ms(100));
        (thread.lifecycle_running, thread.latest_task_started_at_ms, thread.latest_task_ended_at_ms)
    };
    assert_eq!(turns(), (WORKING, NOW, 0.0));
    fixture.append_records(ROOT, &json!([result(10, json!({})), prompt(20)]));
    assert_eq!(turns(), (WORKING, ms(20), ms(10)));
    fixture.append_records(ROOT, &result(30, json!({})));
    assert_eq!(turns(), (IDLE, ms(20), ms(30)));
}

#[test]
fn claude_late_linked_starts_and_child_only_end_and_start_gaps_retain_the_timer() {
    let records = json!([prompt(0), open_call(1, "agent-tool", "Agent"), done(2, "agent-tool", launched("linked"))]);
    let fixture = Fixture::with_transcript(&records, LIMITS[0]);
    let child = child_log("linked");
    let scan = || fixture.load_at(ms(100));
    assert_eq!(scan().lifecycle_running, WORKING);
    fixture.append_records(ROOT, &result(10, json!({})));
    assert_eq!(scan().lifecycle_running, UNKNOWN);
    fixture.write(&child, jsonl(&thinking(20)));
    let late = scan();
    assert_eq!((late.lifecycle_running, late.agent_started_at_ms), (WORKING, NOW));
    fixture.append_records(&child, &json!([result(30, json!({})), prompt(40)]));
    let next = scan();
    assert_eq!((next.lifecycle_running, next.agent_started_at_ms), (WORKING, NOW));
    assert_eq!(next.group_task_ended_at_ms, Some(ms(30)));
    fixture.append_records(&child, &result(50, json!({})));
    // The child log ended without a task notification: the group ends after 10 s.
    assert_eq!(scan().lifecycle_running, WORKING);
    assert_eq!(end_of(&fixture.load_at(ms(10_051))), (IDLE, "task_complete", ms(50)));
}
