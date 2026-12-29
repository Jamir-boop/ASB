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
const HOUR: i64 = 3_600_000;

fn final_answer(offset: i64) -> Value {
    event("assistant", offset, json!({ "message": { "stop_reason": "end_turn", "content": "Complete." } }))
}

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
fn claude_recursively_reads_local_metadata_keeps_archives_and_deduplicates_cli_ids() {
    let fixture = Fixture::new();
    for (name, session) in [
        ("local_one", json!({ "title": "Older", "lastActivityAt": ms(-1000) })),
        ("local_two", json!({ "title": "Newest", "isArchived": true, "lastActivityAt": ms(100_000) })),
    ] {
        let file = format!("Claude/claude-code-sessions/nested/{name}.json");
        fixture.write(&file, with(json!({ "sessionId": LOCAL_ID, "cliSessionId": ID }), session).to_string());
        fixture.set_time(&file, NOW);
    }
    let ignored = json!({ "sessionId": "private", "cliSessionId": "other" });
    fixture.write("Claude/claude-code-sessions/nested/ignored.json", ignored.to_string());
    let threads = fixture.load_all(NOW).threads;
    assert_eq!(threads.len(), 1);
    assert_eq!((threads[0].title.as_str(), threads[0].archived), ("Newest", true));
    assert_eq!(threads[0].lifecycle_running, UNKNOWN);
}

#[test]
fn working_start_time_uses_the_current_claude_request() {
    let fixture = Fixture::with_transcript(&prompt(-3_000), LIMITS[0]);
    let thread = fixture.load();
    assert_eq!((thread.lifecycle_running, thread.agent_started_at_ms), (WORKING, ms(-3_000)));
}

#[test]
fn asb_refreshes_claude_transcript_stats_and_discovers_newly_created_transcripts_on_each_scan() {
    let fixture = Fixture::new();
    fixture.session("root", json!({ "cliSessionId": "cli_root" }));
    let running = |offset| fixture.load_at(ms(offset)).lifecycle_running;
    assert_eq!(running(0), UNKNOWN);
    fixture.write(ROOT, jsonl(&prompt(0)));
    assert_eq!([running(999), running(1_000)], [WORKING; 2]);
    fixture.append_records(ROOT, &result(1_001, json!({})));
    assert_eq!([running(1_999), running(2_000)], [IDLE; 2]);
}

/// The board hides the side chats. No thread comes from the CLI transcript of one: the Desktop loader reads only session files.
#[test]
fn active_and_archived_btw_chats_are_side_chats() {
    let fixture = Fixture::new();
    let spawned = |extra: Value| {
        let parent = json!({ "sessionId": "local_parent", "taskId": "task_1", "title": "Parent", "name": "parent" });
        json!({ "spawnedFrom": with(parent, extra) })
    };
    let btw = || spawned(json!({ "sideSession": true, "userFork": true, "btw": true }));
    let sessions = [
        ("parent", json!({})),
        ("btw", btw()),
        ("btw_archived", with(btw(), json!({ "isArchived": true }))),
        ("handoff", spawned(json!({ "sideSession": true, "handOff": true }))),
        ("shared_handoff", spawned(json!({ "sideSession": true, "handOff": true, "sharedFolder": true }))),
        ("user_fork", spawned(json!({ "sideSession": true, "userFork": true }))),
        ("spawned", spawned(json!({}))),
        ("forked", json!({ "forkedFromSessionId": "local_parent" })),
    ];
    for (name, session) in &sessions {
        fixture.session(name, with(session.clone(), json!({ "cliSessionId": format!("cli-{name}"), "title": name })));
        fixture.write(&format!("projects/project/cli-{name}.jsonl"), jsonl(&json!([prompt(-60_000), end(-50_000)])));
    }
    let threads = fixture.load_all(NOW).threads;
    assert_eq!(threads.len(), sessions.len());
    for thread in threads {
        assert_eq!(thread.side_chat, thread.external_id.starts_with("local_btw"), "{}", thread.external_id);
    }
}

#[test]
fn claude_roots_include_only_explicitly_linked_child_work_and_observe_its_final_completion() {
    let launch = |id: &str, offset| {
        let input = json!({ "run_in_background": true });
        let content = json!([{ "type": "tool_use", "id": id, "name": "Agent", "input": input }]);
        json!([
            event("assistant", offset, json!({ "message": { "content": content } })),
            done(offset + 1, id, launched(id))
        ])
    };
    let root = json!([prompt(-10_000), launch("linked", -9_000), final_answer(-8_000)]);
    let fixture = Fixture::with_transcript(&root, LIMITS[0]);
    let thinking = json!([{ "type": "thinking", "thinking": "private child body" }]);
    let extra =
        json!({ "sessionId": ID, "isSidechain": true, "agentId": "linked", "message": { "content": thinking } });
    let answer = json!([{ "type": "tool_result", "tool_use_id": "child-tool", "content": "private result" }]);
    let child =
        json!([event("assistant", -7_000, extra), event("user", -6_000, json!({ "message": { "content": answer } }))]);
    fixture.write(&child_log("linked"), jsonl(&child));
    fixture.write(&child_log("unrelated"), jsonl(&work(-1_000)));
    let other = "projects/other-project/cli_root/subagents/agent-linked.jsonl";
    fixture.write(other, jsonl(&super::fixture::thinking(-1_000)));
    // `UNKNOWN` also stands for work with no activity for 6 hours: the status of the row looks at the time of the activity.
    let active = fixture.load();
    assert_eq!(active.embedded_subagent_count, 2);
    assert_eq!((active.lifecycle_running, active.agent_started_at_ms), (WORKING, ms(-10_000)));
    assert_eq!(active.agent_activity_at_ms, Some(ms(-6_000)));
    let text = format!("{active:?}");
    for private in ["agent-linked", "private child body", "private result", "subagents"] {
        assert!(!text.contains(private), "{private}");
    }
    fixture.append_records(&child_log("linked"), &final_answer(100));
    // The child log ended without a task notification: the group stays Working for 10 s.
    let grace = fixture.load_at(ms(100));
    assert_eq!((grace.lifecycle_running, grace.child_end_grace_at_ms + 1.0), (WORKING, ms(100 + 10_001)));
    for offset in [10_101, 10_102] {
        assert_eq!(end_of(&fixture.load_at(ms(offset))), (IDLE, "task_complete", ms(100)));
    }
    fixture.append_records(ROOT, &json!([prompt(20_200), launch("later", 20_210)]));
    assert_eq!(fixture.load_at(ms(20_220)).lifecycle_running, WORKING);
    fixture.append_records(ROOT, &final_answer(20_230));
    let unknown = fixture.load_at(ms(20_240));
    assert_eq!((unknown.lifecycle_running, unknown.child_work_unknown), (UNKNOWN, true));
    let later = child_log("later");
    fixture.write(&later, jsonl(&call(20_250, "later-tool", "Bash", json!({}))));
    let discovered = fixture.load_at(ms(20_250));
    assert_eq!((discovered.lifecycle_running, discovered.embedded_subagent_count), (WORKING, 3));
    assert_eq!(discovered.agent_started_at_ms, ms(20_200));
    for (terminal, kind) in
        [(json!({ "terminal_reason": "interrupted" }), "cancelled"), (json!({ "is_error": true }), "failed")]
    {
        fixture.write(&later, jsonl(&super::fixture::thinking(20_280)));
        fixture.load_at(ms(20_280));
        fixture.write(&later, jsonl(&result(20_300, terminal)));
        assert_eq!(end_of(&fixture.load_at(ms(30_301))), (IDLE, kind, ms(20_300)));
    }
}

#[test]
fn stale_claude_child_work_does_not_replace_a_fresh_root_start_or_keep_a_cancelled_request_waiting() {
    let old = -7 * HOUR;
    let records = json!([
        prompt(old - 100),
        open_call(old, "old-launch", "Agent"),
        done(old + 1, "old-launch", launched("old")),
        final_answer(old + 2),
        prompt(-100),
    ]);
    let fixture = Fixture::with_transcript(&records, LIMITS[0]);
    let child = child_log("old");
    fixture.write(&child, jsonl(&thinking(old + 3)));
    let active = fixture.load();
    assert_eq!((active.lifecycle_running, active.agent_started_at_ms), (WORKING, ms(-100)));
    fixture.append_records(ROOT, &final_answer(-50));
    // Work whose last activity is older than 6 hours is Unknown on the row.
    let stale = fixture.load();
    let last_activity_ms = stale.agent_activity_at_ms.unwrap_or(0.0);
    assert!(stale.lifecycle_running == UNKNOWN || last_activity_ms < ms(-6 * HOUR), "{last_activity_ms}");
    fixture.append_records(&child, &result(-20, json!({ "terminal_reason": "interrupted" })));
    assert_eq!(fixture.load().lifecycle_running, WORKING);
    assert_eq!(fixture.load_at(ms(9_981)).lifecycle_running, IDLE);
    let interrupt = event("user", -1, json!({ "message": { "content": "[Request interrupted by user]" } }));
    fixture.append_records(ROOT, &json!([prompt(-10), open_call(-5, "ask", "AskUserQuestion"), interrupt]));
    let cancelled = fixture.load_at(ms(9_981));
    assert_eq!((end_of(&cancelled).0, end_of(&cancelled).1), (IDLE, "cancelled"));
    assert!(!cancelled.awaiting_user_input && !cancelled.awaiting_permission);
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
