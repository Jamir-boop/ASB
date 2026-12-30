//! `test/claude-data.test.mjs`. `a Claude title cut keeps whole emoji` is in `tests/baseline/claude_data.rs`. The parts of these tests about
//! rows, marks, sounds, and the panel go with those modules: here, `lifecycle_running` stands for Working, Idle, and Unknown.

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asb_core::claude::approvals::{AppApproval, AppApprovals};
use asb_core::claude::desktop::{ClaudeReader, DEFAULT_MAX_JSONL_BYTES};
use asb_core::claude::group::RootSignals;
use asb_core::claude::positions::ClaudeLifecyclePositions;
use asb_core::claude::registry::LiveRecord;
use asb_core::claude::rows::{
    apply_claude_app_approval, apply_live_claude_status, normalize_claude_desktop_code_session, open_claude_thread,
};
use asb_core::claude::signals::Signals;
use asb_core::opener::{OpenError, OpenerOptions};
use asb_core::platform::Platform::{Linux, MacOs, Windows};
use asb_core::positions_api::PositionSection;
use asb_core::reader::FileScan;
#[cfg(target_os = "linux")]
use asb_core::reader::ProviderStatus;
use asb_core::thread::Thread;
use indexmap::IndexMap;
use serde_json::{Value, json};

use super::fixture::*;

const CLI: &str = "123e4567-e89b-12d3-a456-426614174000";
const OFFER_TOOL: &str = "mcp__ccd_session__start_session";

fn normalize(session: &Value, signals: Signals, file_time_ms: f64, now_ms: f64) -> Thread {
    let root = RootSignals { signals: Arc::new(signals), ..RootSignals::default() };
    normalize_claude_desktop_code_session(session, &root, file_time_ms, now_ms).unwrap()
}

fn tool_names(signals: &Signals) -> Vec<&str> {
    let mut names: Vec<&str> = signals.pending_tools.iter().map(|tool| tool.tool.as_str()).collect();
    names.sort_unstable();
    names
}

#[test]
fn parses_claude_jsonl_session_fields_and_pending_user_prompts() {
    let user = event(
        "user",
        0,
        json!({
            "sessionId": "ses_cli", "cwd": "/Users/example/work", "entrypoint": "cli",
            "message": { "role": "user", "content": "帮我检查这个项目" },
        }),
    );
    let ask = event(
        "assistant",
        60_000,
        json!({ "message": { "id": "msg_1", "role": "assistant", "model": "claude-sonnet-4-6", "content": [
            { "type": "tool_use", "id": "tool_ask", "name": "AskUserQuestion", "input": { "question": "可以运行测试吗？" } },
        ] } }),
    );
    let signals = parse(&json!([user, ask]), false);
    assert_eq!(signals.session_id, "ses_cli");
    assert_eq!(signals.cwd, "/Users/example/work");
    assert_eq!(signals.model, "claude-sonnet-4-6");
    assert_eq!(signals.latest_agent_final_at_ms, None);
    assert_eq!(signals.pending_tools.len(), 1);
    assert_eq!(signals.pending_tools[0].title, "向用户提问");
}

#[test]
fn ignores_ordinary_unresolved_claude_tool_uses_as_user_pending_work() {
    let input = json!({ "command": "npm test", "description": "Run test suite" });
    let signals = parse(&json!([prompt(0), call(60_000, "tool_bash", "Bash", input)]), false);
    assert_eq!(signals.latest_agent_final_at_ms, None);
    assert_eq!(signals.pending_tool_at_ms, 0.0);
    assert!(signals.pending_tools.is_empty());
}

/// The Claude Desktop card "Start this in its own session?": a `start_session` call with `initiation: 'offer'` gets its result only after the
/// user clicks, so it waits like a question.
fn offer(initiation: Option<&str>) -> Value {
    let initiation = initiation.map_or(json!({}), |initiation| json!({ "initiation": initiation }));
    call(60_000, "tool_offer", OFFER_TOOL, with(initiation, json!({ "title": "Synthetic side task" })))
}

fn offer_thread(signals: Signals) -> Thread {
    let session = json!({ "sessionId": "local_offer", "cliSessionId": CLI, "lastActivityAt": ms(240_000) });
    normalize(&session, signals, 0.0, ms(300_000))
}

#[test]
fn a_claude_desktop_offer_card_waits_as_a_question_that_keeps_its_own_tool_name() {
    let signals = parse(&json!([prompt(0), offer(Some("offer"))]), false);
    assert_eq!(tool_names(&signals), [OFFER_TOOL]);
    let thread = offer_thread(signals);
    assert!(thread.awaiting_user_input);
    assert_eq!(thread.latest_user_question_at_ms, ms(60_000));
}

#[test]
fn the_result_of_a_claude_desktop_offer_card_ends_its_wait_and_other_initiations_never_wait() {
    let text = json!([{ "type": "text", "text": "The user chose \"Do it here\"." }]);
    let content = json!([{ "tool_use_id": "tool_offer", "type": "tool_result", "content": text }]);
    let result = event("user", 180_000, json!({ "message": { "role": "user", "content": content } }));
    for records in [
        json!([prompt(0), offer(Some("offer")), result]),
        json!([prompt(0), offer(Some("user_asked"))]),
        json!([prompt(0), offer(Some("own_initiative"))]),
        json!([prompt(0), offer(None)]),
    ] {
        let signals = parse(&records, false);
        assert!(signals.pending_tools.is_empty(), "{records}");
        assert!(!offer_thread(signals).awaiting_user_input, "{records}");
    }
}

#[test]
fn a_claude_desktop_offer_card_keeps_its_card_text_and_title_only_while_the_question_text_switch_is_on() {
    let records = json!([prompt(0), offer(Some("offer"))]);
    let off = parse(&records, false);
    assert_eq!(off.pending_tools[0].question, None);
    assert!(!format!("{off:?}").contains("Synthetic side task"));
    let on = parse(&records, true);
    assert_eq!(on.pending_tools[0].question.as_deref(), Some("Start this in its own session? Synthetic side task"));
    // The title is cut as a question text is: at most 300 characters, at a word, with `...`.
    let words = "word ".repeat(80);
    let long = jsonl(&records).replace("Synthetic side task", words.trim());
    let reader = ClaudeReader::default();
    reader.use_question_text(true);
    let long = reader.parse_signals(&long).unwrap().pending_tools[0].question.clone().unwrap();
    assert!(long.chars().count() <= 300, "{long}");
    assert!(long.starts_with("Start this in its own session? word") && long.ends_with("word..."), "{long}");
}

#[test]
fn a_wrap_up_ask_and_an_offer_card_in_one_claude_chat_both_count_as_questions() {
    let reader = ClaudeReader::default();
    reader.use_question_text(true);
    let records = json!([prompt(0), offer(Some("offer")), wrap_up_ask(120_000, "wrap")]);
    let signals = reader.parse_signals(&jsonl(&records)).unwrap();
    assert_eq!(tool_names(&signals), ["AskUserQuestion", OFFER_TOOL]);
    let thread = offer_thread(signals);
    assert!(thread.awaiting_user_input);
    assert_eq!(thread.latest_user_question_at_ms, ms(120_100));
    assert_eq!(reader.next_step_question(&thread).unwrap().ask.to_string_lossy(), "SYNTHETIC_ASK?");
}

#[test]
fn keeps_ordinary_claude_tool_results_out_of_user_pending_work() {
    let bash = call(0, "tool_bash", "Bash", json!({ "description": "Run test suite" }));
    for end in [answer(60_000, "tool_bash"), event("result", 120_000, json!({ "terminal_reason": "completed" }))] {
        let signals = parse(&json!([bash, end]), false);
        assert!(signals.pending_tools.is_empty());
        assert_eq!(signals.pending_tool_at_ms, 0.0);
    }
}

#[test]
fn does_not_treat_intermediate_claude_text_before_tool_work_as_a_completed_turn() {
    let text = json!([{ "type": "text", "text": "我会先拆分任务，然后继续改代码。" }]);
    let signals = parse(
        &json!([
            prompt(0),
            event("assistant", 60_000, json!({ "message": { "stop_reason": "tool_use", "content": text } })),
            open_call(120_000, "tool_edit", "Edit"),
            answer(180_000, "tool_edit"),
        ]),
        false,
    );
    assert_eq!(signals.latest_agent_final_at_ms, None);
    assert_eq!(signals.lifecycle.running, WORKING);
}

#[test]
fn uses_claude_assistant_end_turn_events_as_completed_turn_markers() {
    let signals = parse(&json!([prompt(0), end(180_000)]), false);
    assert_eq!(signals.latest_agent_final_at_ms, Some(ms(180_000)));
    assert_eq!(signals.lifecycle.running, IDLE);
}

#[test]
fn uses_claude_stop_hook_summaries_as_completed_turn_markers() {
    let text = json!([{ "type": "text", "text": "报告已生成。" }]);
    let signals = parse(
        &json!([
            prompt(0),
            event("assistant", 120_000, json!({ "message": { "role": "assistant", "content": text } })),
            event("system", 180_000, json!({ "subtype": "stop_hook_summary" })),
        ]),
        false,
    );
    assert_eq!(signals.latest_agent_final_at_ms, Some(ms(180_000)));
}

#[test]
fn folds_claude_subagent_transcripts_into_their_desktop_code_host() {
    let fixture = Fixture::new();
    fixture.session("host", json!({ "cliSessionId": CLI }));
    fixture.write(&format!("projects/-Users-example-project/{CLI}.jsonl"), jsonl(&prompt(0)));
    let child = with(prompt(300_000), json!({ "sessionId": CLI, "isSidechain": true, "agentId": "reviewer" }));
    let child_file = format!("projects/-Users-example-project/{CLI}/subagents/agent-reviewer.jsonl");
    fixture.write(&child_file, jsonl(&child));
    let threads = fixture.load_all(ms(3_600_000)).threads;
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, "claude-desktop-code:local_host");
    assert_eq!(threads[0].embedded_subagent_count, 1);
    // The file time of a child log is not a time: the log has no link from the root, and the group has no child turn time.
    assert_eq!(threads[0].embedded_subagent_updated_at_ms, 0.0);
}

#[test]
fn deduplicates_claude_desktop_code_metadata_that_points_at_the_same_cli_session() {
    let fixture = Fixture::new();
    fixture.write("projects/-Users-example-project/cli_shared.jsonl", jsonl(&work(720_000)));
    for (id, title, at_ms) in [("old", "Older duplicate", ms(300_000)), ("new", "Newer duplicate", ms(600_000))] {
        let file = format!("Claude/claude-code-sessions/account/workspace/local_{id}.json");
        let session = json!({
            "sessionId": format!("local_{id}"), "cliSessionId": "cli_shared", "createdAt": NOW,
            "lastActivityAt": at_ms, "title": title,
        });
        fixture.write(&file, session.to_string());
        fixture.set_time(&file, at_ms);
    }
    let threads = fixture.load_all(ms(7_200_000)).threads;
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, "claude-desktop-code:local_new");
    assert_eq!(threads[0].pending_tool_count, 0);
}

#[test]
fn reads_no_claude_desktop_waiting_input_record_as_a_second_session() {
    let fixture = Fixture::new();
    let folder = "Claude/claude-code-sessions/account/workspace";
    let busy = json!({ "sessionId": "local_busy", "cliSessionId": "cli_busy", "createdAt": NOW, "title": "Busy task" });
    fixture.write(&format!("{folder}/local_busy.json"), busy.to_string());
    // Claude Desktop keeps the messages that wait for a busy session in waiting-input/, in a file with the session ID.
    let waiting = json!({ "v": 1, "sessionId": "local_busy", "savedAt": ms(60_000), "entries": [] });
    fixture.write(&format!("{folder}/waiting-input/local_busy.json"), waiting.to_string());
    let threads = fixture.load_all(ms(7_200_000)).threads;
    let rows: Vec<_> = threads.iter().map(|thread| (thread.id.as_str(), thread.title.as_str())).collect();
    assert_eq!(rows, [("claude-desktop-code:local_busy", "Busy task")]);
}

#[test]
fn normalizes_claude_desktop_code_sessions_with_a_desktop_resume_deep_link() {
    let session = json!({
        "sessionId": "local_123", "cliSessionId": CLI, "originCwd": "/Users/example/project", "createdAt": NOW,
        "lastActivityAt": ms(600_000), "title": "桌面 Code 任务", "model": "claude-sonnet-4-6",
    });
    let thread = normalize(&session, Signals::default(), 0.0, ms(7_200_000));
    assert_eq!(thread.provider, "claude-desktop-code");
    assert_eq!(thread.app_deep_link, format!("claude://resume?session={CLI}"));
    assert_eq!(thread.cli_session_id, CLI);
}

#[test]
fn uses_claude_desktop_code_panel_default_title_for_untitled_task_notification_sessions() {
    let text = "<task-notification><task-id>abc</task-id><output-file>/tmp/out</output-file></task-notification>";
    let signals = parse(&event("user", 0, json!({ "message": { "role": "user", "content": text } })), false);
    let session =
        json!({ "sessionId": "local_untitled", "cliSessionId": CLI, "createdAt": NOW, "lastActivityAt": NOW });
    assert_eq!(normalize(&session, signals, 0.0, ms(3_600_000)).title, "General coding session");
}

/// The calls of an opener: the program, its arguments, the time limit, and the token.
type OpenerCall = (String, Vec<String>, Option<Duration>, String);

fn opener_calls(open: impl FnOnce(asb_core::opener::RunOpener)) -> Vec<OpenerCall> {
    let calls = Mutex::new(Vec::new());
    open(&|program: &str, args: &[&str], options: &OpenerOptions| {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        calls.lock().unwrap().push((program.to_owned(), args, options.timeout, options.activation_token.to_owned()));
        Ok(())
    });
    calls.into_inner().unwrap()
}

fn desktop_thread(app_deep_link: &str) -> Thread {
    Thread {
        provider: "claude-desktop-code".into(),
        external_id: "local_123".into(),
        app_deep_link: app_deep_link.into(),
        ..Thread::default()
    }
}

#[test]
fn open_claude_thread_passes_a_wayland_token_to_the_one_opener_call_and_keeps_todays_options_without_one() {
    let link = format!("claude://resume?session={CLI}");
    let thread = desktop_thread(&link);
    let limit = Some(Duration::from_secs(5));
    // Another platform keeps its command and takes no token in the options.
    for (platform, token, program, wanted) in
        [(Linux, "tok", "xdg-open", "tok"), (Linux, "", "xdg-open", ""), (MacOs, "tok", "open", "")]
    {
        let calls = opener_calls(|run| assert!(open_claude_thread(&thread, platform, run, token).is_ok()));
        assert_eq!(calls, [(program.to_owned(), vec![link.clone()], limit, wanted.to_owned())]);
    }
}

#[test]
fn opens_claude_desktop_code_sessions_through_the_registered_resume_deep_link() {
    let link = format!("claude://resume?session={CLI}");
    let thread = Thread { cli_session_id: CLI.into(), ..desktop_thread(&link) };
    let calls = opener_calls(|run| {
        assert_eq!(open_claude_thread(&thread, MacOs, run, "").unwrap(), "claude-desktop-deeplink");
    });
    assert_eq!((calls[0].0.as_str(), &calls[0].1), ("open", &vec![link]));
}

#[test]
fn rejects_a_claude_thread_that_has_no_desktop_deep_link_and_runs_no_command() {
    let legacy =
        Thread { cli_session_id: "not-a-uuid".into(), external_id: "local_legacy".into(), ..desktop_thread("") };
    let cli = Thread {
        provider: "claude-code-cli".into(),
        external_id: "ses_cli".into(),
        ..desktop_thread("claude://resume?session=ses_cli")
    };
    for thread in [legacy, cli] {
        let calls = opener_calls(|run| {
            let OpenError(text) = open_claude_thread(&thread, Linux, run, "").unwrap_err();
            assert_eq!(text, "This session has no direct desktop link.");
        });
        assert!(calls.is_empty());
    }
}

#[test]
fn skips_claude_jsonl_lines_that_parse_to_a_non_object() {
    let user = with(prompt(0), json!({ "sessionId": "ses_cli" }));
    let signals = parse(&json!([null, 7, "text", user, open_call(60_000, "ask", "AskUserQuestion")]), false);
    assert_eq!(signals.session_id, "ses_cli");
    assert_eq!(signals.lifecycle.running, WORKING);
    assert_eq!(signals.pending_tools.len(), 1);
}

#[test]
fn a_linked_async_agent_child_ends_through_a_task_notification() {
    let load = |records: Value| {
        // The child transcript has no end record: only the notification can close its work.
        let fixture = Fixture::with_agent("background", &records, &thinking(-8500), DEFAULT_MAX_JSONL_BYTES);
        let thread = Arc::unwrap_or_clone(fixture.load());
        let group_end = (thread.group_task_end_kind.unwrap(), thread.group_task_ended_at_ms.unwrap());
        (thread.lifecycle_running, thread.latest_lifecycle_kind, group_end)
    };
    let launched =
        json!([prompt(-10_000), open_call(-9000, "launch", "Agent"), done(-8900, "launch", launched("background")),]);
    let working = || (WORKING, "task_started".to_owned(), (String::new(), 0.0));
    let ended = |kind: &str, offset| (IDLE, kind.to_owned(), (kind.to_owned(), ms(offset)));
    assert_eq!(load(json!([launched, end(-8000)])), working());
    for (status, kind) in
        [("completed", "task_complete"), ("failed", "failed"), ("cancelled", "cancelled"), ("aborted", "cancelled")]
    {
        let notice = notice(-7000, "background", status);
        // The root ended before the child: the delivered notification starts a turn, and the reply sets the group outcome.
        assert_eq!(load(json!([launched, end(-8000), notice])), working(), "{status}");
        assert_eq!(load(json!([launched, end(-8000), notice, end(-6500)])), ended("task_complete", -6500), "{status}");
        // A queued notification starts no turn: the child end is the group end.
        let queued = queued_notice(-7000, "background", status);
        assert_eq!(load(json!([launched, end(-8000), queued])), ended(kind, -7000), "{status}");
        // The root continues after the notification: the group has open work and no end.
        assert_eq!(load(json!([launched, notice, thinking(-6000)])), working(), "{status}");
        // The root ends after the notification: the later root end sets the group outcome.
        let later = json!([launched, notice, thinking(-6000), end(-5000)]);
        assert_eq!(load(later), ended("task_complete", -5000), "{status}");
    }
}

#[test]
fn appended_claude_signals_match_a_full_read_for_questions_child_links_compaction_and_terminal_events() {
    let mut records =
        vec![prompt(-100_000), event("system", -99_900, json!({ "subtype": "init", "model": "synthetic-model" }))];
    let [incremental, full] = [(); 2].map(|()| Fixture::with_transcript(&json!(records), DEFAULT_MAX_JSONL_BYTES));
    for fixture in [&incremental, &full] {
        let workflow = "projects/project/cli_root/subagents/workflows/wf_run1/journal.jsonl";
        fixture.write(&child_log("kid"), jsonl(&json!([message(-96_800), work(-96_500)])));
        fixture.write(workflow, "{}\n");
        fixture.set_time(&child_log("kid"), ms(-96_500));
        fixture.set_time(workflow, ms(-90_000));
    }
    incremental.load();
    let refusal = event(
        "assistant",
        -97_000,
        json!({ "message": { "stop_reason": "refusal", "content": [{ "type": "tool_use", "id": "launch", "name": "Agent" }] } }),
    );
    let run = json!({ "status": "async_launched", "taskId": "flow-task", "runId": "wf_run1" });
    let summary = json!({ "isCompactSummary": true, "message": { "content": "A compact summary." } });
    let steps = [
        open_call(-99_000, "ask", "AskUserQuestion"),
        answer(-98_000, "ask"),
        json!([refusal, done(-96_900, "launch", launched("kid")), end(-96_000)]),
        open_call(-95_000, "child-ask", "AskUserQuestion"),
        queued_notice(-94_000, "kid", "failed"),
        answer(-93_500, "child-ask"),
        json!([open_call(-93_000, "flow", "Workflow"), done(-92_900, "flow", run), end(-92_000)]),
        queued_notice(-91_000, "flow-task", "completed"),
        send_message(-90_000, resumed("kid")),
        notice(-88_000, "kid", "stopped"),
        prompt(-87_000),
        json!([
            event("system", -40_000, json!({ "subtype": "compact_boundary" })),
            event("user", -40_000, summary),
            work(-86_000),
        ]),
        open_call(-85_000, "permission", "ExitPlanMode"),
        answer(-84_000, "permission"),
        event("result", -83_000, json!({ "is_error": true, "result": "Synthetic failure." })),
        json!([prompt(-82_000), event("system", -81_000, json!({ "subtype": "turn_aborted" }))]),
        json!([prompt(-80_000), end(-79_000)]),
    ];
    for (index, appended) in steps.iter().enumerate() {
        records.push(appended.clone());
        incremental.append_records(ROOT, appended);
        incremental.invalidate(ROOT, false);
        full.replace(ROOT, jsonl(&json!(records)));
        let actual = incremental.load();
        assert_eq!(actual, full.load(), "step {index}");
        if index == 3 {
            assert!(actual.question_non_blocking);
        }
        if index == 12 {
            assert_eq!(actual.pending_tools[0].tool, "ExitPlanMode");
        }
    }
}

#[test]
fn claude_retains_a_loaded_question_beyond_the_tail_until_its_result_and_unchanged_files_read_no_bytes() {
    let records = json!([prompt(-50_000), open_call(-49_000, "ask", "AskUserQuestion")]);
    let fixture = Fixture::with_transcript(&records, 256);
    assert_eq!(fixture.load().pending_tool_count, 1);
    for offset in [-48_000, -47_000, -46_000] {
        let appended = jsonl(&padding(offset, 4096));
        fixture.append(ROOT, &appended);
        fixture.invalidate(ROOT, false);
        let before = fixture.bytes_read();
        let thread = fixture.load();
        assert_eq!(thread.pending_tool_count, 1);
        assert_eq!(thread.pending_tool_at_ms, ms(-49_000));
        assert_eq!(fixture.bytes_read() - before, 64 + appended.len() as u64);
    }
    let before = fixture.bytes_read();
    fixture.load();
    fixture.reader.invalidate(None);
    fixture.load();
    assert_eq!(fixture.bytes_read(), before);
    fixture.append_records(ROOT, &answer(-45_000, "ask"));
    assert_eq!(fixture.load().pending_tool_count, 0);
}

#[test]
fn claude_keeps_valid_newline_free_final_records_visible_and_finishes_partial_utf_8_records_once() {
    for max_bytes in [256, DEFAULT_MAX_JSONL_BYTES] {
        let records = jsonl(&json!([prompt(-50_000), open_call(-49_000, "ask", "AskUserQuestion")]));
        let fixture = Fixture::with_transcript(&json!([]), max_bytes);
        fixture.write(ROOT, records.trim_end());
        let pending = || fixture.load().pending_tool_count;
        assert_eq!(pending(), 1, "first record {max_bytes}");
        let before = fixture.bytes_read();
        fixture.load();
        assert_eq!(fixture.bytes_read(), before);
        fixture.append(ROOT, "  ");
        assert_eq!(pending(), 1, "valid uncommitted record {max_bytes}");
        fixture.append(ROOT, "\n");
        assert_eq!(pending(), 1, "committed record {max_bytes}");
        let answer = jsonl(&answer(-48_000, "ask")).replace("Yes.", "好");
        let (start, rest) = answer.as_bytes().split_at(answer.find('好').unwrap() + 1);
        fixture.append(ROOT, start);
        assert_eq!(pending(), 1, "partial result {max_bytes}");
        fixture.append(ROOT, rest);
        assert_eq!(pending(), 0, "complete result {max_bytes}");
        fixture.append(ROOT, end(-47_000).to_string());
        assert_eq!(fixture.load().latest_agent_final_at_ms, ms(-47_000), "newline-free end {max_bytes}");
        fixture.append(ROOT, format!("\n{}", jsonl(&prompt(-46_000))));
        let running = fixture.load();
        assert_eq!(running.lifecycle_running, WORKING);
        assert_eq!(running.latest_task_started_at_ms, ms(-46_000));
    }
}

#[test]
fn claude_bounds_retained_permissions_and_keeps_the_latest_question_when_old_events_arrive_later() {
    let ask = |offset, id: &str| open_call(offset, id, "AskUserQuestion");
    let records = json!([prompt(-100_000), ask(-1000, "latest")]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    fixture.load();
    fixture.append_records(ROOT, &(0..5005).map(|index| ask(-90_000 + index, &format!("old-{index}"))).collect());
    let retained = fixture.load();
    assert_eq!(retained.pending_tool_count, 5000);
    assert_eq!(retained.pending_tools[0].id, "latest");
    assert_eq!(retained.pending_tool_at_ms, ms(-1000));
    fixture.append_records(ROOT, &answer(-500, "latest"));
    let resolved = fixture.load();
    assert_eq!(resolved.pending_tool_count, 4999);
    assert_eq!(resolved.pending_tool_at_ms, ms(-90_000 + 5004));
}

/// The log of a child that works.
fn working_child() -> Value {
    json!([prompt(-48_800), work(-48_500)])
}

#[test]
fn a_resumed_async_agent_child_makes_its_chat_working_again_until_the_next_task_notification() {
    for max_bytes in LIMITS {
        let fixture = Fixture::with_agent("kid", &launch("kid"), &working_child(), max_bytes);
        let step = |records: Value, child: Value| fixture.step(&records, Some(("kid", &child)));
        assert_eq!(step(json!([]), json!([])), WORKING, "launch {max_bytes}");
        // The delivered notification starts a turn of the main chat; its reply ends the turn.
        assert_eq!(step(notice(-44_000, "kid", "completed"), end(-45_000)), WORKING, "notice {max_bytes}");
        assert_eq!(step(end(-43_500), json!([])), IDLE, "end {max_bytes}");

        let others = [
            json!({ "message": "Queued.", "pin": null, "success": true }),
            json!({ "display": "Sent.", "message": "Hello.", "msg_id": "msg_1", "success": true }),
            json!({ "display": "Sent.", "message": "Hello.", "success": true }),
            with(resumed("kid"), json!({ "success": false })),
            resumed("kid.x"),
            resumed("kid/../kid"),
            with(resumed("kid"), json!({ "resumedAgentId": 7 })),
            with(resumed("kid"), json!({ "success": "true" })),
        ];
        for (index, result) in others.into_iter().enumerate() {
            let text = result.to_string();
            let sent = send_message(-43_000 + index as i64 * 1000, result);
            assert_eq!(step(sent, json!([])), IDLE, "{text} {max_bytes}");
        }

        // Until the child writes its first new event, its work is unknown.
        assert_eq!(step(send_message(-30_000, resumed("kid")), json!([])), UNKNOWN, "resume {max_bytes}");
        // The message record alone starts the task of the child.
        assert_eq!(step(json!([]), message(-29_950)), WORKING, "message {max_bytes}");
        assert_eq!(step(json!([]), work(-27_000)), WORKING, "resumed {max_bytes}");
        let ended = json!([notice(-24_000, "kid", "completed"), end(-23_500)]);
        assert_eq!(step(ended, end(-25_000)), IDLE, "second end {max_bytes}");
        // In the main transcript, a meta record starts no task.
        let note = event("user", -23_000, json!({ "isMeta": true, "message": { "content": "A note." } }));
        assert_eq!(step(note, json!([])), IDLE, "meta {max_bytes}");
        let again = send_message(-20_000, resumed("kid"));
        assert_eq!(step(again, message(-19_950)), WORKING, "second resume {max_bytes}");
        let before = fixture.bytes_read();
        let failed = json!([notice(-15_000, "kid", "failed"), end(-14_500)]);
        assert_eq!(step(failed.clone(), json!([])), IDLE, "third end {max_bytes}");
        // Only the guard and the appended part of the main transcript are read.
        if max_bytes == 256 {
            assert_eq!(fixture.bytes_read() - before, 64 + jsonl(&failed).len() as u64);
        }
    }
}

/// The app moved the session into a worktree: it copied the transcript and its subagent logs into a new project folder.
/// The old copy ends idle; only the new copy has the resume of the background Agent child.
fn moved_session() -> Fixture {
    let fixture = Fixture::new();
    fixture.session("root", json!({ "cliSessionId": "cli_root" }));
    let ended = json!([launch("kid"), notice(-44_000, "kid", "completed"), end(-43_500)]);
    let child_ended = json!([working_child(), end(-45_000)]);
    let current = json!([ended, send_message(-20_000, resumed("kid"))]);
    let child_current = json!([child_ended, message(-19_950), work(-19_000)]);
    for (folder, records, child_records, offset) in
        [("z-old", ended, child_ended, -40_000), ("a-new", current, child_current, -18_000)]
    {
        let file = format!("projects/{folder}/cli_root.jsonl");
        fixture.write(&file, jsonl(&records));
        fixture.write(&format!("projects/{folder}/cli_root/subagents/agent-kid.jsonl"), jsonl(&child_records));
        fixture.set_time(&file, ms(offset));
    }
    fixture
}

#[test]
fn a_claude_desktop_session_with_a_transcript_copy_in_more_than_one_project_folder_reads_the_newest_copy() {
    assert_eq!(moved_session().load().lifecycle_running, WORKING);
}

#[test]
fn the_newest_transcript_copy_comes_from_a_current_stat_not_from_the_cached_project_index() {
    let fixture = moved_session();
    assert_eq!(fixture.load().lifecycle_running, WORKING);
    fixture.set_time("projects/z-old/cli_root.jsonl", ms(-1000));
    let hits = fixture.reader.cache_stats().project_index_hits;
    assert_eq!(fixture.load().lifecycle_running, IDLE);
    assert_eq!(fixture.reader.cache_stats().project_index_hits, hits + 1);
}

/// The baseline counts the stats. Here, the file of the index comes back as it is, and a new stat makes a new one.
#[test]
fn a_claude_desktop_session_with_one_transcript_copy_gets_no_extra_stat_of_its_transcript() {
    let root_is_the_indexed_file = |fixture: &Fixture| {
        let (scan, scope) = (FileScan::untrusted(), &fixture.source.cache_scope);
        let index = fixture.reader.project_index(&fixture.source.projects_dir, &scan, scope);
        let root = fixture.reader.current_root(&index, "cli_root", &scan, scope).unwrap();
        index.files.values().any(|file| Arc::ptr_eq(file, &root))
    };
    let records = json!([launch("kid"), send_message(-20_000, resumed("kid"))]);
    let child = json!([message(-19_950), work(-19_000)]);
    let fixture = Fixture::with_agent("kid", &records, &child, DEFAULT_MAX_JSONL_BYTES);
    assert_eq!(fixture.load().lifecycle_running, WORKING);
    assert!(root_is_the_indexed_file(&fixture));
    assert!(!root_is_the_indexed_file(&moved_session()));
}

#[test]
fn a_resume_of_an_agent_child_whose_launch_is_not_in_the_transcript_makes_its_chat_working() {
    for has_call in [true, false] {
        let mut sent = send_message(-49_000, resumed("old"));
        if !has_call {
            sent.as_array_mut().unwrap().remove(0);
        }
        let child = json!([end(-55_000), working_child()]);
        let records = json!([prompt(-50_000), sent]);
        let fixture = Fixture::with_agent("old", &records, &child, DEFAULT_MAX_JSONL_BYTES);
        assert_eq!(fixture.load().lifecycle_running, WORKING, "{has_call}");
        // A stopped child writes no end record: only the notification ends its link. A stopped notification starts no turn.
        let (records, child) = if has_call {
            (json!([notice(-40_000, "old", "completed"), end(-39_500)]), end(-41_000))
        } else {
            (notice(-40_000, "old", "stopped"), json!([]))
        };
        assert_eq!(fixture.step(&records, Some(("old", &child))), IDLE, "{has_call}");
    }
}

#[test]
fn a_queued_task_notification_ends_the_link_of_its_agent_child() {
    for max_bytes in LIMITS {
        for status in ["completed", "failed", "stopped", "killed"] {
            // The child log gets no end record: only the notification can end the link.
            let fixture = Fixture::with_agent("kid", &launch("kid"), &working_child(), max_bytes);
            assert_eq!(fixture.load().lifecycle_running, WORKING, "launch {status} {max_bytes}");
            let mut other_type = queued_notice(-43_000, "kid", status);
            other_type["attachment"]["type"] = "queued_note".into();
            let mut list = queued_notice(-42_000, "kid", status);
            list["attachment"]["prompt"] = json!([notice_text("kid", status)]);
            for record in [queued_notice(-44_000, "kid", ""), other_type, list] {
                assert_eq!(fixture.step(&record, None), WORKING, "{record} {max_bytes}");
            }
            let queued = queued_notice(-40_000, "kid", status);
            assert_eq!(fixture.step(&queued, None), IDLE, "{status} {max_bytes}");
        }
    }
}

#[test]
fn a_delivered_task_notification_at_an_idle_chat_starts_a_turn_and_its_text_only_reply_ends_it_with_a_completion() {
    for max_bytes in LIMITS {
        let child = json!([working_child(), end(-45_000)]);
        let fixture = Fixture::with_agent("kid", &launch("kid"), &child, max_bytes);
        assert_eq!(fixture.load().lifecycle_running, IDLE, "before {max_bytes}");
        assert_eq!(fixture.step(&notice(-44_000, "kid", "completed"), None), WORKING, "notice {max_bytes}");
        let working = fixture.load();
        assert_eq!(working.agent_started_at_ms, ms(-44_000), "start {max_bytes}");
        // The delivered notification is no prompt: an armed Discard and a mute compare with this time.
        assert_eq!(working.latest_task_started_at_ms, ms(-50_000), "prompt {max_bytes}");
        assert_eq!(fixture.step(&end(-43_000), None), IDLE, "reply {max_bytes}");
        let ended = fixture.load();
        assert_eq!(ended.group_task_end_kind.as_deref(), Some("task_complete"), "{max_bytes}");
        assert_eq!(ended.group_task_ended_at_ms, Some(ms(-43_000)), "completion {max_bytes}");
    }
}

#[test]
fn a_stopped_killed_queued_or_transcript_only_task_notification_starts_no_turn() {
    for max_bytes in LIMITS {
        let idle = || Fixture::with_agent("kid", &launch("kid"), &working_child(), max_bytes);
        for status in ["stopped", "killed"] {
            // These usually get no reply, so they must not leave the chat Working.
            assert_eq!(idle().step(&notice(-44_000, "kid", status), None), IDLE, "{status} {max_bytes}");
        }
        let copy = with(notice(-44_000, "kid", "completed"), json!({ "queueTranscriptOnly": true }));
        assert_eq!(idle().step(&copy, None), IDLE, "copy {max_bytes}");
        // A queued notification arrives while the chat runs: the turn and its start time continue.
        let records = json!([launch("kid"), prompt(-30_000), work(-29_000)]);
        let busy = Fixture::with_agent("kid", &records, &working_child(), max_bytes);
        assert_eq!(busy.step(&queued_notice(-28_000, "kid", "completed"), None), WORKING, "queued {max_bytes}");
        assert_eq!(busy.load().latest_task_started_at_ms, ms(-30_000), "queued start {max_bytes}");
    }
}

const SENDER: &str = "local_00000000-0000-4000-8000-000000000001";

fn session_message(offset: i64, body: &str) -> Value {
    let text = format!(
        "Another session sent a message.\n<cross-session-message from-session=\"{SENDER}\">{body}</cross-session-message>"
    );
    event("user", offset, json!({ "isMeta": true, "message": { "content": text } }))
}

#[test]
fn a_message_from_another_session_starts_a_turn_only_in_an_idle_chat() {
    let records = json!([prompt(-50_000), end(-49_000)]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    fixture.load();
    fixture.append_records(ROOT, &session_message(-40_000, "Hello."));
    let working = fixture.load();
    assert_eq!((working.lifecycle_running, working.latest_task_started_at_ms), (WORKING, ms(-40_000)));
    fixture.append_records(ROOT, &end(-39_000));
    let ended = fixture.load();
    assert_eq!((ended.lifecycle_running, ended.group_task_ended_at_ms), (IDLE, Some(ms(-39_000))));
    // During a running turn the message does not move the start time.
    fixture.append_records(ROOT, &json!([prompt(-30_000), work(-29_000), session_message(-28_000, "Hello.")]));
    let busy = fixture.load();
    assert_eq!(busy.lifecycle_running, WORKING);
    assert_eq!((busy.latest_task_started_at_ms, busy.agent_started_at_ms), (ms(-30_000), ms(-30_000)));
}

#[test]
fn a_scanned_cross_session_message_keeps_the_exact_sender_id_string() {
    let records = json!([prompt(-50_000), end(-49_000), session_message(-40_000, &"x".repeat(2048))]);
    let thread = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES).load();
    assert_eq!(thread.incoming_messages.len(), 1);
    assert_eq!(thread.incoming_messages[0].from, SENDER);
}

#[cfg(target_os = "linux")]
#[test]
fn a_live_claude_registry_record_in_the_waiting_status_shows_a_permission_prompt_or_a_question_as_waiting() {
    let records = json!([prompt(-50_000), work(-49_000)]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    fs::create_dir(fixture.path("sessions")).unwrap();
    let write = |peer: &Peer, offset: i64, fields: Value| {
        let waiting = json!({
            "sessionId": "other-cli", "status": "waiting", "waitingFor": "permission prompt", "statusUpdatedAt": ms(offset),
        });
        peer.write(&fixture, with(waiting, fields));
    };
    // The two waits, and whether the process ended.
    let view = || {
        let thread = fixture.load();
        (thread.awaiting_permission, thread.awaiting_user_input, thread.cli_process_ended)
    };
    let (working, permission, question) = ((false, false, false), (true, false, false), (true, true, false));
    // The open task is older than the start grace, so with no live record of the session its process ended.
    let ended = (false, false, true);
    // An ordinary Bash call leaves no transcript wait signal; the empty registry has no live record.
    assert_eq!(view(), ended);
    let live = Peer::new();
    write(&live, -21_000, json!({}));
    assert_eq!(view(), permission);
    let thread = fixture.load();
    assert_eq!((thread.live_waiting_for.as_str(), thread.pending_tool_at_ms), ("permission prompt", ms(-21_000)));
    // Each load starts from the transcript, so a later status leaves no stale overlay.
    write(&live, -20_900, json!({ "status": "busy" }));
    assert_eq!(view(), working);
    write(&live, -21_000, json!({ "procStart": "1" }));
    assert_eq!(view(), ended);
    let mut dead = Peer::new();
    dead.end();
    write(&dead, -21_000, json!({}));
    assert_eq!(view(), ended);
    write(&live, -20_800, json!({ "waitingFor": "input needed" }));
    assert_eq!(view(), question);
    assert_eq!(fixture.load().latest_user_question_at_ms, ms(-20_800));
    // Without a host match, the CLI session id selects records, and the newest one wins.
    let other = Peer::new();
    let by_cli = json!({ "hostSessionId": null, "sessionId": "cli_root" });
    write(&live, -20_500, by_cli.clone());
    write(&other, -20_400, with(by_cli.clone(), json!({ "status": "busy" })));
    assert_eq!(view(), working);
    write(&live, -20_300, by_cli);
    assert_eq!(view(), permission);
    // A host match wins over a newer CLI session match.
    write(&other, -21_000, json!({ "status": "busy" }));
    assert_eq!(view(), working);
}

#[cfg(target_os = "linux")]
#[test]
fn a_desktop_code_chat_with_an_open_task_shows_unknown_when_no_live_process_has_its_session_after_the_start_grace() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::getuid().is_root() {
        return;
    }
    let records = json!([prompt(-50_000), work(-49_000)]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    // The only live record belongs to another session.
    let peer = Peer::new();
    peer.write(&fixture, json!({ "sessionId": "other-cli", "hostSessionId": "local_other", "status": "busy" }));
    let view = |now_ms| {
        let thread = fixture.load_at(now_ms);
        (thread.lifecycle_running, thread.cli_process_ended, thread.cli_process_check_at_ms)
    };
    assert_eq!(view(NOW), (WORKING, true, 0.0));
    // A turn of the last seconds can come before the registry record that names its session.
    assert_eq!(view(ms(-44_000)), (WORKING, false, ms(-39_000)));
    // A registry that cannot be read marks nothing.
    let set_mode = |mode| fs::set_permissions(fixture.path("sessions"), PermissionsExt::from_mode(mode)).unwrap();
    set_mode(0o000);
    let unreadable = view(NOW);
    set_mode(0o700);
    assert_eq!(unreadable, (WORKING, false, 0.0));
}

#[test]
fn a_claude_wrap_up_with_a_question_waits_for_the_answer_and_the_next_prompt_clears_it() {
    let records = json!([prompt(-50_000), work(-49_000), wrap_up_ask(-40_000, "wrap")]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    let asked = fixture.load();
    assert_eq!((asked.lifecycle_running, asked.latest_lifecycle_kind.as_str()), (IDLE, "task_complete"));
    assert_eq!(asked.latest_lifecycle_at_ms, ms(-39_900));
    assert!(asked.awaiting_permission && asked.awaiting_user_input && !asked.question_non_blocking);
    assert_eq!(asked.pending_tool_at_ms, ms(-39_900));
    assert!(!format!("{asked:?}").contains("SYNTHETIC_"));
    fixture.append_records(ROOT, &prompt(-30_000));
    let answered = fixture.load();
    assert_eq!((answered.lifecycle_running, answered.pending_tool_count), (WORKING, 0));
}

#[test]
fn a_claude_wrap_up_ask_keeps_its_card_while_a_linked_child_works_and_asks_for_attention_with_or_without_blocked() {
    let ask = |fixture: &Fixture| fixture.reader.next_step_question(&fixture.load()).unwrap().ask.to_string_lossy();
    // A linked child works through the end of the root turn.
    for blocked in [false, true] {
        let child = json!([message(-48_900), work(-48_500)]);
        let fixture = Fixture::with_agent("kid", &launch("kid"), &child, DEFAULT_MAX_JSONL_BYTES);
        fixture.reader.use_question_text(true);
        let blocked_input = if blocked { json!({ "blocked": true }) } else { json!({}) };
        let input = with(json!({ "ask": "SYNTHETIC_ASK?" }), blocked_input);
        assert_eq!(fixture.step(&wrap_up(-40_000, "wrap", input), None), WORKING);
        let thread = fixture.load();
        assert_eq!(thread.question_non_blocking, !blocked);
        assert!(thread.awaiting_user_input);
        assert_eq!(thread.group_task_ended_at_ms, Some(0.0));
        assert_eq!(ask(&fixture), "SYNTHETIC_ASK?");
        let text = format!("{thread:?}");
        assert!(!text.contains("SYNTHETIC_ASK") && !text.contains("SYNTHETIC_RECAP"));
    }
    // No child: the same ask waits.
    let records = json!([prompt(-50_000), work(-49_000), wrap_up_ask(-40_000, "wrap")]);
    let idle = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    idle.reader.use_question_text(true);
    let thread = idle.load();
    assert_eq!((thread.lifecycle_running, thread.question_non_blocking), (IDLE, false));
    assert_eq!(ask(&idle), "SYNTHETIC_ASK?");
}

/// The wrap-ups of "a wrap-up ask after the mute start breaks the mute, blocked or not, and a prompt after it clears it".
#[test]
fn a_wrap_up_ask_after_the_mute_start_has_its_time_and_a_prompt_after_it_clears_it() {
    let child = json!([message(-48_900), work(-48_500)]);
    let fixture = Fixture::with_agent("kid", &launch("kid"), &child, DEFAULT_MAX_JSONL_BYTES);
    fixture.reader.use_question_text(true);
    assert_eq!(fixture.step(&wrap_up_ask(4_000, "wrap"), None), WORKING);
    let deferred = fixture.load_at(ms(5_000));
    assert_eq!((deferred.question_non_blocking, deferred.latest_user_question_at_ms), (true, ms(4_100)));
    let blocked = wrap_up(9_000, "wrap2", json!({ "ask": "SYNTHETIC_ASK?", "blocked": true }));
    assert_eq!(fixture.step(&blocked, None), WORKING);
    let blocked = fixture.load_at(ms(10_000));
    assert_eq!((blocked.question_non_blocking, blocked.latest_user_question_at_ms), (false, ms(9_100)));
    assert_eq!(fixture.step(&prompt(14_000), None), WORKING);
    assert_eq!(fixture.load_at(ms(15_000)).pending_tool_count, 0);
}

#[test]
fn a_claude_wrap_up_without_a_question_is_a_completion() {
    for input in [json!({}), json!({ "ask": "" }), json!({ "ask": "  " })] {
        let records = json!([prompt(-50_000), work(-49_000)]);
        let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
        fixture.load();
        fixture.append_records(ROOT, &wrap_up(-40_000, "wrap", input.clone()));
        let ended = fixture.load();
        assert_eq!((ended.lifecycle_running, ended.pending_tool_count), (IDLE, 0), "{input}");
        assert_eq!(ended.group_task_ended_at_ms, Some(ms(-39_900)), "{input}");
    }
}

#[test]
fn a_claude_wrap_up_ends_the_turn_in_the_lifecycle_only_scan_of_a_large_file_and_in_appended_reads() {
    let start = json!([prompt(-50_000), work(-49_000), padding(-45_000, 4096)]);
    let ask = wrap_up_ask(-40_000, "wrap");
    let [big, full] = [256, DEFAULT_MAX_JSONL_BYTES].map(|max_bytes| {
        let thread = Arc::unwrap_or_clone(Fixture::with_transcript(&json!([start, ask]), max_bytes).load());
        let ends = (thread.latest_task_ended_at_ms, thread.latest_task_end_kind, thread.latest_agent_final_at_ms);
        (thread.lifecycle_running, thread.latest_lifecycle_kind, thread.latest_lifecycle_at_ms, ends)
    });
    assert_eq!(big, full);
    assert_eq!(big.0, IDLE);
    let appended = Fixture::with_transcript(&start, 256);
    appended.load();
    appended.append_records(ROOT, &ask);
    let thread = appended.load();
    assert_eq!((thread.lifecycle_running, thread.awaiting_user_input), (IDLE, true));
}

#[test]
fn a_real_ask_user_question_next_to_an_unblocked_wrap_up_ask_waits_while_the_turn_runs() {
    let real_ask = |offset| open_call(offset, "real", "AskUserQuestion");
    let view = |records: Value| {
        let thread = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES).load();
        (thread.lifecycle_running, thread.pending_tool_count, thread.question_non_blocking)
    };
    let asked = json!([prompt(-50_000), wrap_up_ask(-40_000, "wrap"), peer(-30_000, "assistant", "Hello.")]);
    // The wrap-up ask alone while a peer turn runs: Working, as before.
    assert_eq!(view(asked.clone()), (WORKING, 1, true));
    // A real AskUserQuestion of that turn next to it: the owner must answer, so Waiting.
    assert_eq!(view(json!([asked, real_ask(-20_000)])), (WORKING, 2, false));
    // The linked-child rule is unchanged: a real question next to the wrap-up ask while a child works keeps the group Working.
    let child = json!([message(-48_900), work(-48_500)]);
    let fixture = Fixture::with_agent("kid", &launch("kid"), &child, DEFAULT_MAX_JSONL_BYTES);
    assert_eq!(fixture.step(&json!([wrap_up_ask(-40_000, "wrap"), real_ask(-39_000)]), None), WORKING);
    let thread = fixture.load();
    assert_eq!((thread.pending_tool_count, thread.question_non_blocking), (2, true));
}

#[test]
fn a_wake_after_a_claude_wrap_up_question_starts_a_turn_and_keeps_the_open_ask() {
    // Rule (d1): a peer message or a task notification starts a turn without an answer, so the app keeps its next-step box.
    for wake in
        [peer(-30_000, "assistant", "Hello."), notice(-30_000, "kid", "completed"), session_message(-30_000, "Hello.")]
    {
        let records = json!([prompt(-50_000), wrap_up_ask(-40_000, "wrap")]);
        let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
        assert_eq!(fixture.load().pending_tool_count, 1, "{wake}");
        fixture.append_records(ROOT, &wake);
        let thread = fixture.load();
        assert_eq!((thread.lifecycle_running, thread.pending_tool_count), (WORKING, 1), "{wake}");
        assert!(thread.question_non_blocking, "{wake}");
    }
}

#[test]
fn a_human_prompt_a_phone_answer_and_a_newer_wrap_up_clear_the_open_ask_and_a_cancel_or_a_failure_clears_it() {
    let line = "[Sent from the owner's phone (Synthetic) through ASB.";
    let phone_answer = peer(-20_000, "Phone", &format!("{line} It answers your question: \"x\"]\nGo on"));
    let phone_name_only = peer(-20_000, "Phone", "A plain peer message.");
    let user_peer_fallback = peer(-20_000, "user", "Go on");
    let phone_message = peer(-20_000, "Phone", &format!("{line}]\nA free message."));
    let human = with(prompt(-20_000), json!({ "origin": { "kind": "human" } }));
    for (name, after, wanted) in [
        ("a peer turn keeps it", json!([]), Some("wrap-up:wrap")),
        ("a free phone message clears it", phone_message, None),
        ("an unlabeled peer turn from Phone clears it", phone_name_only, None),
        ("an unlabeled peer-fallback turn from user clears it", user_peer_fallback, None),
        ("a Phone answer clears it", phone_answer, None),
        ("a human origin prompt clears it", human, None),
        ("a plain prompt clears it (older transcripts)", prompt(-19_000), None),
        ("a newer wrap-up with an ask replaces it", wrap_up_ask(-18_000, "wrap2"), Some("wrap-up:wrap2")),
        ("a newer wrap-up with no ask clears it", wrap_up(-18_000, "wrap2", json!({})), None),
        ("a cancel clears it", event("system", -17_000, json!({ "subtype": "turn_aborted" })), None),
        ("a failure clears it", event("result", -16_000, json!({ "is_error": true, "result": "x" })), None),
    ] {
        let records = json!([prompt(-50_000), wrap_up_ask(-40_000, "wrap")]);
        let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
        assert_eq!(fixture.load().pending_tool_count, 1, "{name}");
        fixture.append_records(ROOT, &json!([peer(-30_000, "assistant", "Hello."), after]));
        let thread = fixture.load();
        let ids: Vec<&str> = thread.pending_tools.iter().map(|tool| tool.id.as_str()).collect();
        assert_eq!(ids, wanted.into_iter().collect::<Vec<_>>(), "{name}");
    }
}

#[test]
fn a_kept_ask_on_a_peer_turn_keeps_its_card_while_the_turn_works_and_after_it() {
    let fixture = Fixture::with_transcript(&prompt(-50_000), DEFAULT_MAX_JSONL_BYTES);
    fixture.reader.use_question_text(true);
    fixture.load_at(ms(-45_000));
    fixture.append_records(ROOT, &json!([wrap_up_ask(-40_000, "wrap"), peer(-30_000, "assistant", "Hello.")]));
    let observed = fixture.load();
    assert_eq!((observed.lifecycle_running, observed.question_non_blocking), (WORKING, true));
    assert_eq!(fixture.reader.next_step_question(&observed).unwrap().ask.to_string_lossy(), "SYNTHETIC_ASK?");
    // The turn ends with no wrap_up: the row waits again with the same ask, of the same time.
    fixture.append_records(ROOT, &end(-25_000));
    let ended = fixture.load();
    assert_eq!((ended.lifecycle_running, ended.question_non_blocking), (IDLE, false));
    assert_eq!(ended.pending_tools, observed.pending_tools);
    assert_eq!(ended.latest_user_question_at_ms, observed.latest_user_question_at_ms);
}

#[test]
fn a_human_prompt_with_only_images_starts_a_turn() {
    let image = json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AA==" } });
    let user = |offset, content: Value| event("user", offset, json!({ "message": { "content": content } }));
    let records = json!([prompt(-50_000), end(-49_000)]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    // An image in a tool result is not a prompt.
    fixture.append_records(ROOT, &user(-45_000, json!([{ "type": "tool_result", "tool_use_id": "x" }, image])));
    assert_eq!(fixture.load().lifecycle_running, IDLE);
    fixture.append_records(ROOT, &user(-40_000, json!([image])));
    let thread = fixture.load();
    assert_eq!((thread.lifecycle_running, thread.latest_task_started_at_ms), (WORKING, ms(-40_000)));
}

#[test]
fn a_linked_child_log_that_ended_without_a_task_notification_keeps_the_chat_working_for_10_s() {
    for max_bytes in LIMITS {
        let child = json!([working_child(), end(-5_000)]);
        let fixture = Fixture::with_agent("kid", &launch("kid"), &child, max_bytes);
        let grace = fixture.load();
        assert_eq!(grace.lifecycle_running, WORKING, "grace {max_bytes}");
        assert_eq!(grace.agent_activity_at_ms, Some(ms(-5_000)), "grace {max_bytes}");
        assert_eq!(grace.group_task_ended_at_ms, Some(0.0), "grace {max_bytes}");
        assert_eq!(grace.child_end_grace_at_ms, ms(5_000), "check {max_bytes}");
        assert_eq!(fixture.load_at(ms(5_000)).lifecycle_running, WORKING, "last {max_bytes}");
        let ended = fixture.load_at(ms(5_001));
        assert_eq!((ended.lifecycle_running, ended.group_task_ended_at_ms), (IDLE, Some(ms(-5_000))), "{max_bytes}");
    }
}

#[test]
fn a_late_queued_task_notification_of_an_earlier_run_does_not_end_a_resumed_agent_child() {
    for max_bytes in LIMITS {
        let child = json!([working_child(), end(-45_000)]);
        let fixture = Fixture::with_agent("kid", &launch("kid"), &child, max_bytes);
        let sent = send_message(-30_000, resumed("kid"));
        let child = json!([message(-29_950), work(-29_000)]);
        assert_eq!(fixture.step(&sent, Some(("kid", &child))), WORKING, "resume {max_bytes}");
        // The record is after the resume result in the file, but its time is the end of the first run.
        assert_eq!(fixture.step(&queued_notice(-45_000, "kid", "completed"), None), WORKING, "late {max_bytes}");
        assert_eq!(fixture.step(&queued_notice(-20_000, "kid", "completed"), None), IDLE, "end {max_bytes}");
    }
}

#[test]
fn a_linked_agent_child_log_in_another_session_folder_of_the_same_project_folder_sets_the_chat_state() {
    let (open, ended) = (working_child(), json!([working_child(), end(-45_000)]));
    let log = |folder: &str| format!("projects/{folder}/subagents/agent-kid.jsonl");
    let running = |fixture: &Fixture| fixture.load().lifecycle_running;
    for max_bytes in LIMITS {
        let old = log("project/cli_old");
        let fixture = Fixture::with_far_agent(&old, &launch("kid"), &open, max_bytes);
        assert_eq!(running(&fixture), WORKING, "open {max_bytes}");
        fixture.append_records(&old, &end(-45_000));
        assert_eq!(running(&fixture), IDLE, "end {max_bytes}");

        // Two other session folders have the log: the newest mtime decides.
        let (file_a, file_b) = (log("project/cli_a"), log("project/cli_b"));
        let two = Fixture::with_far_agent(&file_a, &launch("kid"), &ended, max_bytes);
        two.set_time(&file_a, 1_000_000.0);
        two.write(&file_b, jsonl(&open));
        two.set_time(&file_b, 2_000_000.0);
        assert_eq!(running(&two), WORKING, "newest open {max_bytes}");
        // The file index is not cleared here: the reader must get the current mtime.
        two.set_time(&file_a, 3_000_000.0);
        assert_eq!(running(&two), IDLE, "newest ended {max_bytes}");
        two.set_time(&file_b, 4_000_000.0);
        assert_eq!(running(&two), WORKING, "newest open again {max_bytes}");

        // The own log of the root decides, also when another log is newer.
        for (own, other, wanted) in [(&ended, &open, IDLE), (&open, &ended, WORKING)] {
            let both = Fixture::with_agent("kid", &launch("kid"), own, max_bytes);
            both.set_time(&child_log("kid"), 1_000_000.0);
            both.write(&log("project/cli_new"), jsonl(other));
            both.set_time(&log("project/cli_new"), 2_000_000.0);
            assert_eq!(running(&both), wanted, "own {max_bytes}");
        }

        // A log in a different project folder is not used.
        let far = Fixture::with_far_agent(&log("other-project/cli_old"), &launch("kid"), &open, max_bytes);
        assert_eq!(running(&far), UNKNOWN, "other project {max_bytes}");
        // A log that the root does not link cannot change the chat.
        let loose = "projects/project/cli_old/subagents/agent-loose.jsonl";
        let loose = Fixture::with_far_agent(loose, &json!([prompt(-50_000), end(-48_000)]), &open, max_bytes);
        assert_eq!(running(&loose), IDLE, "not linked {max_bytes}");
    }
}

#[test]
fn a_context_compaction_keeps_the_task_its_start_time_and_the_agent_calls_that_follow_it() {
    let summary = json!({
        "isCompactSummary": true, "isVisibleInTranscriptOnly": true,
        "message": { "content": "This session continues an earlier conversation." },
    });
    let boundary =
        json!([event("system", -40_000, json!({ "subtype": "compact_boundary" })), event("user", -40_000, summary)]);
    for max_bytes in LIMITS {
        // As in a real transcript, the records of the open turn come after the summary and are older than the summary.
        let records = json!([
            prompt(-90_000),
            work(-89_000),
            boundary,
            thinking(-60_000),
            open_call(-59_000, "launch", "Agent"),
            done(-58_900, "launch", launched("kid")),
        ]);
        let child = json!([prompt(-58_800), work(-58_500)]);
        let busy = Fixture::with_agent("kid", &records, &child, max_bytes);
        assert_eq!(busy.load().lifecycle_running, WORKING, "compaction {max_bytes}");
        assert_eq!(busy.load().agent_started_at_ms, ms(-90_000), "start {max_bytes}");
        assert_eq!(busy.step(&end(-30_000), None), WORKING, "child after compaction {max_bytes}");
        assert_eq!(busy.load().agent_started_at_ms, ms(-90_000), "child start {max_bytes}");
        let ended = json!([notice(-20_000, "kid", "completed"), end(-19_500)]);
        assert_eq!(busy.step(&ended, Some(("kid", &end(-21_000)))), IDLE, "end {max_bytes}");

        let records = json!([prompt(-90_000), end(-80_000), boundary]);
        let idle = Fixture::with_agent("none", &records, &json!([]), max_bytes);
        assert_eq!(idle.load().lifecycle_running, IDLE, "idle {max_bytes}");
    }
}

#[test]
fn an_assistant_record_with_a_tool_call_does_not_end_the_turn_also_with_the_stop_reason_refusal() {
    let refusal = |content: Value| {
        let message = json!({ "message": { "stop_reason": "refusal", "content": content } });
        json!([prompt(-50_000), event("assistant", -49_000, message)])
    };
    let call = refusal(json!([{ "type": "tool_use", "id": "launch", "name": "Agent" }]));
    let records = json!([call, done(-48_900, "launch", launched("kid"))]);
    let fixture = Fixture::with_agent("kid", &records, &working_child(), DEFAULT_MAX_JSONL_BYTES);
    assert_eq!(fixture.load().lifecycle_running, WORKING);
    // The main turn ends; the call of the refusal record made the link, so the child keeps the chat Working.
    assert_eq!(fixture.step(&end(-48_000), None), WORKING);
    assert_eq!(fixture.step(&json!([notice(-40_000, "kid", "completed"), end(-39_500)]), None), IDLE);
    let plain = refusal(json!([{ "type": "text", "text": "No." }]));
    assert_eq!(Fixture::with_transcript(&plain, DEFAULT_MAX_JSONL_BYTES).load().lifecycle_running, IDLE);
}

fn run_result(task_id: &str, run_id: &str) -> Value {
    json!({ "status": "async_launched", "taskId": task_id, "runId": run_id, "taskType": "local_workflow" })
}

fn workflow_launch(result: Value, name: &str) -> Value {
    let flow = call(-49_000, "flow", name, json!({ "script": "x" }));
    json!([prompt(-50_000), flow, done(-48_900, "flow", result), end(-48_000)])
}

/// A chat with the workflow run `wf_run1` and no other log.
fn workflow_chat(max_bytes: u64) -> Fixture {
    let records = workflow_launch(run_result("wtask0001", "wf_run1"), "Workflow");
    Fixture::with_agent("none", &records, &json!([]), max_bytes)
}

/// The two logs of a run in a session folder, with this file time.
fn run_logs(fixture: &Fixture, folder: &str, run_id: &str, offset: i64) {
    for name in ["agent-a1", "journal"] {
        let file = format!("projects/{folder}/subagents/workflows/{run_id}/{name}.jsonl");
        fixture.write(&file, jsonl(&json!({ "type": "started" })));
        fixture.set_time(&file, ms(offset));
    }
}

#[test]
fn a_background_workflow_keeps_its_chat_working_until_the_task_notification() {
    for max_bytes in LIMITS {
        for status in ["completed", "failed", "stopped"] {
            for is_queued in [false, true] {
                let name = format!("{status} {is_queued} {max_bytes}");
                let fixture = workflow_chat(max_bytes);
                // No folder of the run.
                assert_eq!(fixture.load().lifecycle_running, UNKNOWN, "no folder {name}");
                // All files are older than the launch call.
                run_logs(&fixture, "project/cli_root", "wf_run1", -49_500);
                assert_eq!(fixture.load().lifecycle_running, UNKNOWN, "old files {name}");
                run_logs(&fixture, "project/cli_root", "wf_run1", -20_000);
                let run = fixture.load();
                assert_eq!(run.lifecycle_running, WORKING, "run {name}");
                assert_eq!(run.agent_started_at_ms, ms(-50_000), "start {name}");
                assert_eq!(run.agent_activity_at_ms, Some(ms(-20_000)), "activity {name}");
                let others =
                    json!([notice(-15_000, "wf_run1", "completed"), notice(-14_000, "a1", "completed"), end(-13_500)]);
                assert_eq!(fixture.step(&others, None), WORKING, "other ID {name}");
                // A delivered completed or failed notification gets a reply; a stopped one and a queued one start no turn.
                let ended = match (is_queued, status) {
                    (true, _) => queued_notice(-10_000, "wtask0001", status),
                    (false, "stopped") => notice(-10_000, "wtask0001", status),
                    _ => json!([notice(-10_000, "wtask0001", status), end(-9_500)]),
                };
                assert_eq!(fixture.step(&ended, None), IDLE, "end {name}");
            }
        }
    }
}

fn stopped(task_id: &str, task_type: &str) -> Value {
    let message = format!("Successfully stopped task: {task_id} (SYNTHETIC_COMMAND)");
    json!({ "message": message, "task_id": task_id, "task_type": task_type, "command": "SYNTHETIC_COMMAND" })
}

fn task_stop(offset: i64, task_id: &str, task_type: &str) -> Value {
    let id = format!("stop{offset}");
    let stop = call(offset, &id, "TaskStop", json!({ "task_id": task_id }));
    json!([stop, done(offset + 100, &id, stopped(task_id, task_type))])
}

#[test]
fn a_task_stop_result_ends_a_background_workflow_or_agent_of_the_chat() {
    for max_bytes in LIMITS {
        let fixture = workflow_chat(max_bytes);
        run_logs(&fixture, "project/cli_root", "wf_run1", -20_000);
        assert_eq!(fixture.load().lifecycle_running, WORKING, "run {max_bytes}");
        // Another task, a failed stop, and a stopped shell do not end the run.
        let not_found = json!({ "message": "No task found with ID: wtask0001" });
        let others = json!([
            task_stop(-18_000, "wtask0002", "local_workflow"),
            done(-17_000, "stop", with(stopped("wtask0001", "local_workflow"), not_found)),
            task_stop(-16_000, "wtask0001", "local_bash"),
            end(-15_500),
        ]);
        assert_eq!(fixture.step(&others, None), WORKING, "other stops {max_bytes}");
        let stop = json!([task_stop(-12_000, "wtask0001", "local_workflow"), end(-11_500)]);
        assert_eq!(fixture.step(&stop, None), IDLE, "stopped {max_bytes}");
    }
    // A background agent with no notification after its stop.
    let agent = Fixture::with_agent("none", &launch("kid"), &json!([]), DEFAULT_MAX_JSONL_BYTES);
    assert_ne!(agent.load().lifecycle_running, IDLE);
    let stop = json!([task_stop(-12_000, "kid", "local_agent"), end(-11_500)]);
    assert_eq!(agent.step(&stop, None), IDLE);
}

#[test]
fn the_folder_of_a_workflow_run_in_another_session_folder_of_the_same_project_folder_sets_the_chat_state() {
    for max_bytes in LIMITS {
        let other = workflow_chat(max_bytes);
        run_logs(&other, "project/cli_old", "wf_run1", -20_000);
        assert_eq!(other.load().lifecycle_running, WORKING, "other folder {max_bytes}");
        // The file index is not cleared here: the reader must get the current file time.
        for name in ["agent-a1", "journal"] {
            let file = format!("projects/project/cli_old/subagents/workflows/wf_run1/{name}.jsonl");
            other.set_time(&file, ms(-49_500));
        }
        assert_eq!(other.load().lifecycle_running, UNKNOWN, "current time {max_bytes}");

        // The own folder of the root decides, also when another folder is newer.
        for (own, far, wanted) in [(-49_500, -20_000, UNKNOWN), (-20_000, -49_500, WORKING)] {
            let both = workflow_chat(max_bytes);
            run_logs(&both, "project/cli_root", "wf_run1", own);
            run_logs(&both, "project/cli_new", "wf_run1", far);
            assert_eq!(both.load().lifecycle_running, wanted, "own {own} {max_bytes}");
        }

        let different = workflow_chat(max_bytes);
        run_logs(&different, "other-project/cli_old", "wf_run1", -20_000);
        run_logs(&different, "project/cli_old", "wf_run2", -20_000);
        // A `workflows` folder that is not directly in a `subagents` folder is not the folder of a run.
        let stray = "projects/project/cli_old/other/workflows/wf_run1/agent-a1.jsonl";
        different.write(stray, jsonl(&json!({ "type": "started" })));
        assert_eq!(different.load().lifecycle_running, UNKNOWN, "other project or run {max_bytes}");

        // A folder of a run that the root did not launch cannot change the chat.
        let records = json!([prompt(-50_000), end(-48_000)]);
        let loose = Fixture::with_agent("none", &records, &json!([]), max_bytes);
        run_logs(&loose, "project/cli_root", "wf_run1", -20_000);
        assert_eq!(loose.load().lifecycle_running, IDLE, "not linked {max_bytes}");
    }
}

#[test]
fn a_launch_result_that_is_not_a_valid_workflow_launch_makes_no_link() {
    let valid = run_result("wtask0001", "wf_run1");
    let changed = |change: Value| with(valid.clone(), change);
    let without = |key: &str| {
        let mut result = valid.clone();
        result.as_object_mut().unwrap().shift_remove(key);
        result
    };
    for (result, name) in [
        (changed(json!({ "taskId": "w/task" })), "Workflow"),
        (changed(json!({ "taskId": 7 })), "Workflow"),
        (without("taskId"), "Workflow"),
        (changed(json!({ "runId": "wf.run1" })), "Workflow"),
        (changed(json!({ "runId": "../wf_run1" })), "Workflow"),
        (without("runId"), "Workflow"),
        (changed(json!({ "status": "completed" })), "Workflow"),
        (valid.clone(), "Bash"),
        (valid.clone(), "Agent"),
    ] {
        let text = format!("{result} {name}");
        let fixture = Fixture::with_agent("none", &workflow_launch(result, name), &json!([]), DEFAULT_MAX_JSONL_BYTES);
        run_logs(&fixture, "project/cli_root", "wf_run1", -20_000);
        assert_eq!(fixture.load().lifecycle_running, IDLE, "{text}");
    }
    // A resumed run is a new launch result: it has its own link.
    let records = json!([
        workflow_launch(valid, "Workflow"),
        notice(-40_000, "wtask0001", "stopped"),
        prompt(-30_000),
        open_call(-29_000, "again", "Workflow"),
        done(-28_900, "again", run_result("wtask0002", "wf_run2")),
        end(-28_000),
    ]);
    let fixture = Fixture::with_agent("none", &records, &json!([]), DEFAULT_MAX_JSONL_BYTES);
    run_logs(&fixture, "project/cli_root", "wf_run1", -41_000);
    run_logs(&fixture, "project/cli_root", "wf_run2", -20_000);
    assert_eq!(fixture.load().lifecycle_running, WORKING, "resumed run");
    assert_eq!(fixture.step(&notice(-10_000, "wtask0001", "completed"), None), WORKING, "old task ID");
    let ended = json!([notice(-9_000, "wtask0002", "completed"), end(-8_500)]);
    assert_eq!(fixture.step(&ended, None), IDLE, "new task ID");
}

#[test]
fn the_time_of_a_claude_desktop_code_row_is_its_last_turn_record_and_the_session_file_time_is_only_the_last_fallback() {
    let later = 10_800_000;
    let session = json!({ "sessionId": "local_clock", "cliSessionId": CLI });
    let signals = parse(
        &json!([
            prompt(-60_000),
            end(0),
            // Records that an open or a resume writes with a timestamp and no turn.
            event("attachment", later, json!({ "attachment": { "type": "hook_success" } })),
            event("queue-operation", later, json!({ "operation": "enqueue" })),
            event("pr-link", later, json!({})),
            { "type": "last-prompt", "sessionId": "local_clock" },
        ]),
        false,
    );
    assert_eq!((signals.latest_event_at_ms, signals.oldest_event_at_ms), (Some(NOW), Some(ms(-60_000))));
    let time = |fields: Value, signals: &Signals, file_time_ms| {
        normalize(&with(session.clone(), fields), signals.clone(), file_time_ms, ms(later + 1000)).updated_at_ms
    };
    // The file time does not count while the transcript has a turn, and the focus and index times never count.
    assert_eq!(time(json!({}), &signals, ms(later)), NOW);
    let focus = json!({ "lastActivityAt": ms(-5000), "lastFocusedAt": ms(later), "indexedAt": ms(later) });
    assert_eq!(time(focus, &signals, ms(later)), NOW);
    // The app time can be newer than the transcript.
    assert_eq!(time(json!({ "lastActivityAt": ms(5000) }), &signals, ms(later)), ms(5000));
    // The file time is the last fallback, and the clock is the fallback of the fallback.
    assert_eq!(time(json!({}), &Signals::default(), ms(later)), ms(later));
    assert_eq!(time(json!({}), &Signals::default(), 0.0), ms(later + 1000));
}

#[test]
fn opening_a_claude_desktop_code_session_keeps_the_time_and_the_place_of_its_row_until_a_new_turn() {
    let at = |minutes: f64| (-minutes * 60_000.0) as i64;
    let fixture = Fixture::new();
    let turn = |minutes: f64| json!([prompt(at(minutes + 1.0)), end(at(minutes))]);
    let session = |name: &str, minutes: f64, extra: Value| {
        let times = json!({ "cliSessionId": name, "createdAt": ms(at(600.0)), "lastActivityAt": ms(at(minutes)) });
        fixture.session(name, with(times, extra));
    };
    let log = |name: &str| format!("projects/project/{name}.jsonl");
    for (name, minutes) in [("old", 300.0), ("recent", 60.0)] {
        fixture.write(&log(name), jsonl(&turn(minutes)));
        session(name, minutes, json!({}));
        fixture.set_time(&format!("Claude/claude-code-sessions/local_{name}.json"), ms(at(minutes)));
    }
    let rows = || -> Vec<(String, f64)> {
        fixture.load_all(NOW).threads.iter().map(|row| (row.external_id.clone(), row.updated_at_ms)).collect()
    };
    let row = |name: &str, minutes| (format!("local_{name}"), ms(at(minutes)));
    assert_eq!(rows(), [row("recent", 60.0), row("old", 300.0)]);

    // The app opens the old session: it rewrites the session file and the transcript gets records with no turn.
    let opened = json!({ "lastFocusedAt": NOW, "indexedAt": NOW });
    session("old", 300.0, opened.clone());
    fixture.append_records(
        &log("old"),
        &json!([
            event("attachment", at(1.0), json!({ "attachment": { "type": "hook_success" } })),
            event("queue-operation", at(1.0), json!({ "operation": "enqueue" })),
            { "type": "last-prompt", "sessionId": "old" },
        ]),
    );
    assert_eq!(rows(), [row("recent", 60.0), row("old", 300.0)], "the read row keeps its time and place");

    // A new turn is activity: the time and the place move.
    fixture.append_records(&log("old"), &turn(0.5));
    session("old", 300.0, opened);
    assert_eq!(rows(), [row("old", 0.5), row("recent", 60.0)], "a new turn moves the time and the card");
}

#[test]
fn the_group_time_of_a_claude_row_follows_the_turn_records_of_a_linked_child_not_the_file_time_of_a_child_log() {
    // The linked child works until 30 seconds before the load. An unlinked child log has an older turn.
    let child = json!([message(-40_000), work(-30_000)]);
    let fixture = Fixture::new();
    fixture.session("root", json!({ "cliSessionId": "cli_root" }));
    fixture.write(ROOT, jsonl(&launch("kid")));
    fixture.write(&child_log("kid"), jsonl(&child));
    fixture.write(&child_log("other"), jsonl(&json!([message(-45_000), end(-44_000)])));
    // The app copies or opens the logs: all file times are now.
    for name in ["kid", "other"] {
        fixture.set_time(&child_log(name), NOW);
    }
    let times = || {
        let thread = fixture.load();
        (
            thread.updated_at_ms,
            thread.embedded_subagent_updated_at_ms,
            thread.lifecycle_running,
            thread.agent_started_at_ms,
        )
    };
    assert_eq!(times(), (ms(-48_000), ms(-30_000), WORKING, ms(-50_000)));
    // A turn record of the child moves the time.
    fixture.append_records(&child_log("kid"), &end(-10_000));
    assert_eq!(times(), (ms(-48_000), ms(-10_000), WORKING, ms(-50_000)));
}

fn app_approvals(tool: &str, at_ms: f64) -> AppApprovals {
    let approval = AppApproval { tool: tool.to_owned(), at_ms };
    let by_session = IndexMap::from([("local_approval".to_owned(), approval)]);
    AppApprovals { by_session, ..AppApprovals::default() }
}

#[test]
fn app_approval_tool_process_start_turn_end_and_grace_rules() {
    let thread = Thread {
        id: "claude-desktop-code:local_approval".into(),
        external_id: "local_approval".into(),
        provider: "claude-desktop-code".into(),
        transcript_activity_at_ms: NOW,
        pending_tool_at_ms: ms(-1000),
        lifecycle_running: WORKING,
        ..Thread::default()
    };
    let applied = |thread: &Thread, tool: &str, now: i64, live_since: Option<i64>| {
        let mut thread = thread.clone();
        let live_since_ms = live_since.map_or(0.0, ms);
        apply_claude_app_approval(&mut thread, &app_approvals(tool, NOW), ms(now), live_since_ms);
        thread
    };
    let click = "browser:left_click";
    let mut unchanged = thread.clone();
    apply_claude_app_approval(&mut unchanged, &AppApprovals::default(), ms(20_000), 0.0);
    assert_eq!(unchanged, thread);
    // The transcript already shows these tools.
    for tool in ["AskUserQuestion", "ExitPlanMode", "mcp__synthetic__request_permission"] {
        assert_eq!(applied(&thread, tool, 20_000, None), thread, "{tool}");
    }
    // A live process that started after the request is a newer process.
    assert_eq!(applied(&thread, click, 20_000, Some(1000)), thread);
    assert!(applied(&thread, click, 20_000, Some(999)).awaiting_permission);
    // A parallel tool result moves the transcript but does not end the turn.
    let parallel = Thread { transcript_activity_at_ms: ms(5000), ..thread.clone() };
    assert!(applied(&parallel, click, 20_000, None).awaiting_permission);
    let turn_ends: [fn(&mut Thread) -> &mut f64; 3] = [
        |thread| &mut thread.latest_agent_final_at_ms,
        |thread| &mut thread.latest_user_message_at_ms,
        |thread| &mut thread.latest_task_ended_at_ms,
    ];
    for (index, field) in turn_ends.into_iter().enumerate() {
        let ended = |offset| {
            let mut thread = thread.clone();
            *field(&mut thread) = ms(offset);
            thread
        };
        assert_eq!(applied(&ended(2000), click, 20_000, None), ended(2000), "{index}");
        assert!(applied(&ended(1999), click, 20_000, None).awaiting_permission, "{index}");
        // The wait of a child.
        for (offset, is_waiting) in [(Some(-10_000), true), (Some(999), true), (Some(1000), false), (None, false)] {
            let ended = Thread { child_wait_at_ms: offset.map_or(0.0, ms), ..ended(5000) };
            let actual = applied(&ended, click, 20_000, None);
            assert_eq!(actual.awaiting_permission, is_waiting, "{index} {offset:?}");
            assert_eq!(actual == ended, !is_waiting, "{index} {offset:?}");
        }
    }
    // The raw wait shows also in the grace, for the phone approvals.
    let mut grace = Thread { approval_check_at_ms: ms(10_000), ..thread.clone() };
    grace.waits.permission = true;
    assert_eq!(applied(&thread, click, 9999, None), grace);
    let waiting = applied(&thread, click, 10_000, None);
    assert!(waiting.waits.permission && waiting.awaiting_permission && !waiting.question_non_blocking);
    assert_eq!(waiting.pending_tool_at_ms, NOW);
    assert_eq!(waiting.live_waiting_for, "permission prompt");
    // The status clock checks again every 5 s while the wait shows.
    assert_eq!(waiting.approval_check_at_ms, ms(15_000));
    assert_eq!(applied(&thread, click, 30_000, None).approval_check_at_ms, ms(35_000));
    let newer_tool = Thread { pending_tool_at_ms: ms(1000), ..thread };
    assert_eq!(applied(&newer_tool, click, 20_000, None).pending_tool_at_ms, ms(1000));
}

#[test]
fn a_live_registry_permission_wait_gets_the_10_s_grace_and_a_question_does_not() {
    let thread = Thread {
        external_id: "local_grace".into(),
        provider: "claude-desktop-code".into(),
        lifecycle_running: WORKING,
        ..Thread::default()
    };
    let applied = |status: &str, waiting_for: Option<&str>, status_updated_at| {
        let record = LiveRecord {
            host_session_id: Some("local_grace".into()),
            status: Some(status.into()),
            waiting_for: waiting_for.map(str::to_owned),
            status_updated_at,
            ..live_record()
        };
        let mut thread = thread.clone();
        apply_live_claude_status(&mut thread, Some(&record), NOW);
        thread
    };
    // The raw wait (for the phone approvals) has no grace.
    let prompt = Some("permission prompt");
    let mut grace = Thread { approval_check_at_ms: ms(1), ..thread.clone() };
    grace.waits.permission = true;
    assert_eq!(applied("waiting", prompt, ms(-9999)), grace);
    let late = applied("waiting", prompt, ms(-10_000));
    assert!(late.awaiting_permission && late.waits.permission);
    assert_eq!((late.pending_tool_at_ms, late.approval_check_at_ms), (ms(-10_000), 0.0));
    let question = applied("waiting", Some("input needed"), ms(-1000));
    assert!(question.awaiting_permission && question.awaiting_user_input && !question.waits.permission);
    assert!(!applied("busy", None, 0.0).waits.permission);
    let no_time = applied("waiting", prompt, 0.0);
    assert_eq!((no_time.awaiting_permission, no_time.pending_tool_at_ms), (true, 0.0));
}

const APP_SESSION: &str = "local_aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const APP_CLI: &str = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";
const APP_LOG: &str = "Claude/logs/main.log";
const REQUEST: &str = "11111111-2222-4333-8444-555555555555";

/// A chat with an open browser tool, and an approval request for it in the log of the app at NOW.
fn approval_chat() -> Fixture {
    let fixture = Fixture::new();
    let session = json!({ "sessionId": APP_SESSION, "cliSessionId": APP_CLI });
    let file = format!("Claude/claude-code-sessions/account/organization/{APP_SESSION}.json");
    fixture.write(&file, session.to_string());
    let records = json!([prompt(-1000), open_call(0, "synthetic_browser", "mcp__Claude_Browser__browser_batch")]);
    fixture.write(&format!("projects/synthetic-project/{APP_CLI}.jsonl"), jsonl(&records));
    fixture.write(
        APP_LOG,
        log_line(
            0,
            &format!("Emitted tool permission request {REQUEST} for browser:left_click in session {APP_SESSION}"),
        ),
    );
    fixture
}

fn log_line(offset: i64, text: &str) -> String {
    format!("{} [info] {text}\n", local_time(ms(offset)))
}

/// A live record of the chat above for this process.
fn write_own_record(fixture: &Fixture, fields: Value) {
    let pid = std::process::id();
    let record =
        json!({ "pid": pid, "name": "synthetic-approval", "sessionId": APP_CLI, "hostSessionId": APP_SESSION });
    fixture.write(&format!("sessions/{pid}.json"), with(record, fields).to_string());
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_claude_loads_an_app_approval_for_an_open_browser_tool() {
    let mut fixture = approval_chat();
    let now_ms = ms(20_000);
    // With no live record, an approval does not count on Windows or Linux.
    for platform in [Windows, Linux] {
        fixture.platform = platform;
        assert!(!fixture.load_at(now_ms).awaiting_permission, "{platform:?}");
    }
    let start = asb_core::process::process_start(std::process::id()).unwrap();
    let write = |extra: Value| {
        write_own_record(&fixture, with(json!({ "procStart": start, "status": "busy" }), extra));
    };
    write(json!({}));
    let thread = fixture.load_at(now_ms);
    assert!(thread.awaiting_permission);
    assert_eq!(thread.live_waiting_for, "permission prompt");
    // A request of an older process does not count.
    write(json!({ "startedAt": ms(1000) }));
    assert!(!fixture.load_at(now_ms).awaiting_permission);
    write(json!({ "startedAt": ms(-1000) }));
    assert!(fixture.load_at(now_ms).awaiting_permission);
    fs::remove_file(fixture.path(&format!("sessions/{}.json", std::process::id()))).unwrap();
    assert!(!fixture.load_at(now_ms).awaiting_permission, "a lost live record clears the app approval wait");
    assert_eq!(fixture.load_all(now_ms).provider.status, ProviderStatus::Desktop);
    // Responses with no request line mean that the app changed the request form.
    let received = |id: &str| log_line(1000, &format!("Received permission response for {id}: once (tool: Bash)"));
    let text = [REQUEST, "22222222-3333-4444-8555-666666666666", "33333333-4444-4555-8666-777777777777"].map(received);
    fixture.replace(APP_LOG, text.concat());
    let warned = fixture.load_all(now_ms).provider;
    assert_eq!(warned.status, ProviderStatus::Warning);
    assert_eq!(warned.message, "ASB cannot read the approvals in the Claude app log. Update ASB.");
}

#[cfg(target_os = "linux")]
#[test]
fn an_approval_of_a_background_child_that_waits_stays_after_the_main_turn_ends() {
    let session = "local_cccccccc-dddd-4eee-8fff-aaaaaaaaaaaa";
    let root = json!([launch("kid"), notice(4000, "other", "completed"), prompt(5000), end(6000)]);
    let child = json!([message(-47_000), open_call(-10_000, "preview", "mcp__Claude_Browser__preview_start")]);
    let fixture = Fixture::with_agent("kid", &root, &child, DEFAULT_MAX_JSONL_BYTES);
    fixture.session("root", json!({ "sessionId": session, "cliSessionId": "cli_root" }));
    fixture.write(
        APP_LOG,
        log_line(0, &format!("Emitted tool permission request {REQUEST} for browser:open_site in session {session}")),
    );
    let peer = Peer::new();
    peer.write(&fixture, json!({ "hostSessionId": session, "status": "busy", "startedAt": ms(-60_000) }));
    let load = || fixture.load_at(ms(20_000));
    let thread = load();
    assert!(thread.awaiting_permission);
    assert_eq!(thread.child_wait_at_ms, ms(-10_000));
    assert_eq!(thread.live_waiting_for, "permission prompt");
    fixture.append_records(&child_log("kid"), &json!([answer(3000, "preview"), end(3000)]));
    assert!(!load().awaiting_permission, "the child finished after the approval");
    fixture.write(&child_log("kid"), jsonl(&child));
    assert!(load().awaiting_permission, "the restored child still waits");
    let received = format!("Received permission response for {REQUEST}: once (tool: browser:open_site)");
    fixture.append(APP_LOG, log_line(3000, &received));
    assert!(!load().awaiting_permission, "the app logged the approval response");
}

#[test]
fn on_windows_an_app_approval_counts_only_with_a_live_registry_record_and_the_registry_statuses_apply_as_on_linux() {
    let mut fixture = approval_chat();
    fixture.platform = Windows;
    fs::create_dir(fixture.path("sessions")).unwrap();
    // (b) With no record file, the chat keeps its transcript state.
    assert!(!fixture.load_at(ms(20_000)).awaiting_permission);
    // (a) With the record, the approval shows Waiting after the 10 s grace. The next app-log check in 5 s shows that the approval gave it.
    let waiting = json!({
        "procStart": "133000000000000000", "status": "waiting", "waitingFor": "permission prompt",
        "statusUpdatedAt": ms(-5000), "startedAt": ms(-5000),
    });
    write_own_record(&fixture, waiting);
    let waiting = fixture.load_at(ms(10_000));
    assert!(waiting.awaiting_permission);
    assert_eq!(waiting.live_waiting_for, "permission prompt");
    assert_eq!(waiting.approval_check_at_ms, ms(15_000));
    // (c) With the record but no app-log request, the registry `waiting` status shows after its 10 s grace, as on Linux.
    fixture.write(APP_LOG, "");
    assert!(!fixture.load_at(ms(4_999)).awaiting_permission);
    let registry_wait = fixture.load_at(ms(5_000));
    assert!(registry_wait.awaiting_permission);
    assert_eq!(registry_wait.live_waiting_for, "permission prompt");
}

// Background work: a Bash in the background, a Ctrl+B or message move to the background, a Monitor, a background agent, and a workflow.
fn shell_start(offset: i64, id: &str, extra: Value) -> Value {
    let tool = format!("call-{id}");
    let result = json!({ "stdout": "", "stderr": "", "interrupted": false, "backgroundTaskId": id });
    json!([call(offset, &tool, "Bash", json!({ "command": "x" })), done(offset + 100, &tool, with(result, extra))])
}

#[cfg(target_os = "linux")]
fn monitor_start(offset: i64, id: &str) -> Value {
    let tool = format!("call-{id}");
    let result = json!({ "taskId": id, "timeoutMs": 300_000, "persistent": false });
    json!([call(offset, &tool, "Monitor", json!({ "command": "x" })), done(offset + 100, &tool, result)])
}

#[cfg(target_os = "linux")]
fn flow_launch(offset: i64, task_id: &str) -> Value {
    let tool = format!("call-{task_id}");
    let flow = call(offset, &tool, "Workflow", json!({ "script": "x" }));
    json!([flow, done(offset + 100, &tool, run_result(task_id, "wf_run1"))])
}

#[cfg(target_os = "linux")]
fn counts(thread: &Thread) -> (u32, u32) {
    (thread.background_commands, thread.background_agents)
}

#[cfg(target_os = "linux")]
#[test]
fn a_claude_row_counts_its_background_shells_monitors_agents_and_workflows_while_its_process_runs() {
    for max_bytes in LIMITS {
        let records = json!([
            prompt(-50_000),
            shell_start(-49_000, "bash0001", json!({})),
            shell_start(-48_000, "bash0002", json!({ "backgroundedByUser": true })),
            shell_start(-47_500, "bash0003", json!({ "backgroundedToDeliverMessage": true })),
            monitor_start(-47_000, "mon00001"),
            agent_launch(-46_000, "kid"),
            flow_launch(-45_000, "wtask0001"),
            end(-44_000),
        ]);
        let fixture = Fixture::with_transcript(&records, max_bytes);
        run_logs(&fixture, "project/cli_root", "wf_run1", -20_000);
        let count = || counts(&fixture.load());
        // With no live process of the session, nothing counts.
        assert_eq!(count(), (0, 0), "no process {max_bytes}");
        let peer = Peer::of(&fixture, -60_000);
        assert_eq!(count(), (4, 2), "start {max_bytes}");
        // A Monitor event with no status, a notification of another ID, and a stop of another task end nothing.
        fixture.append_records(
            ROOT,
            &json!([
                queued_notice(-40_000, "mon00001", ""),
                notice(-39_500, "bash9999", "completed"),
                task_stop(-39_000, "bash9998", "local_bash"),
            ]),
        );
        assert_eq!(count(), (4, 2), "no end {max_bytes}");
        // Each end form ends one task, in reads of the appended records: a delivered notification, a queued one, and a TaskStop result.
        let ends = json!([notice(-38_000, "bash0001", "completed"), queued_notice(-37_000, "bash0002", "failed")]);
        fixture.append_records(ROOT, &ends);
        assert_eq!(count(), (2, 2), "two ends {max_bytes}");
        let stop = task_stop(-36_000, "mon00001", "local_bash");
        fixture.append_records(ROOT, &json!([stop, notice(-35_000, "kid", "completed"), end(-34_000)]));
        assert_eq!(count(), (1, 1), "stop and agent {max_bytes}");
        // The process ended: no counts. A new process does not count the work of the old one.
        peer.remove(&fixture);
        assert_eq!(count(), (0, 0), "ended {max_bytes}");
        peer.write(&fixture, json!({ "startedAt": ms(-30_000) }));
        assert_eq!(count(), (0, 0), "new process {max_bytes}");
        peer.write(&fixture, json!({ "startedAt": ms(-60_000) }));
        assert_eq!(count(), (1, 1), "same process {max_bytes}");
        let ends = json!([notice(-33_000, "bash0003", "stopped"), queued_notice(-32_000, "wtask0001", "killed")]);
        fixture.append_records(ROOT, &ends);
        assert_eq!(count(), (0, 0), "all ended {max_bytes}");
    }
}

// Background shells of subagents. A subagent log has no toolUseResult: the start, the TaskStop, and the end are only text.
// The shapes copy the real records with synthetic IDs and text.
fn child_result(offset: i64, content: &str) -> Value {
    let content = json!([{ "type": "tool_result", "tool_use_id": "call-x", "content": content }]);
    event("user", offset, json!({ "isSidechain": true, "message": { "role": "user", "content": content } }))
}

fn child_bash(offset: i64, id: &str) -> Value {
    child_result(
        offset,
        &format!("Command running in background with ID: {id}. Output is being written to: /tmp/x/{id}"),
    )
}

fn child_monitor(offset: i64, id: &str, expires: &str) -> Value {
    let text = "unless the source ends first; you get one notice at expiry). Synthetic text.";
    child_result(offset, &format!("Monitor started (task {id}, {expires} {text}"))
}

fn child_stop(offset: i64, id: &str, task_type: &str) -> Value {
    child_result(offset, &stopped(id, task_type).to_string())
}

fn notice_body(id: &str, status: &str, event: &str) -> String {
    let status = if status.is_empty() { String::new() } else { format!("<status>{status}</status>\n") };
    let event = if event.is_empty() { String::new() } else { format!("<event>{event}</event>\n") };
    let summary = "<summary>Synthetic summary</summary>\n";
    format!("<task-notification>\n<task-id>{id}</task-id>\n{status}{summary}{event}</task-notification>")
}

const EXPIRED: &str = "[Monitor expired after 5m]";

fn child_notice(offset: i64, kind: &str, body: &str) -> Value {
    let content = format!("[SYSTEM NOTIFICATION - NOT USER INPUT] Synthetic prefix.\n\n{body}");
    let message = json!({ "role": "user", "content": content });
    let origin = json!({ "kind": kind });
    event("user", offset, json!({ "isMeta": true, "isSidechain": true, "origin": origin, "message": message }))
}

/// The real queue record shape: type, operation, timestamp, sessionId, and string content.
fn queue_operation(offset: i64, operation: &str, content: &str) -> Value {
    event("queue-operation", offset, json!({ "operation": operation, "sessionId": "cli_root", "content": content }))
}

#[test]
fn the_start_and_end_texts_of_subagent_shells_keep_their_format() {
    let shells = |records: Value| -> Vec<(String, f64, f64)> {
        let life = parse(&records, false).lifecycle;
        life.shells.iter().map(|(id, shell)| (id.clone(), shell.started_at_ms, shell.deadline_ms)).collect()
    };
    let shell = |id: &str, offset, deadline_ms| (id.to_owned(), ms(offset), deadline_ms);
    let life = shells(json!([
        child_bash(-9000, "kbash001"),
        child_monitor(-8000, "kmon0001", "expires in 5m"),
        child_monitor(-7000, "kmon0002", "expires in 2m 30s"),
        child_monitor(-6000, "kmon0003", "expires in 45s"),
        child_monitor(-5000, "kmon0004", "expires soon"),
    ]));
    let wanted = [
        shell("kbash001", -9000, 0.0),
        shell("kmon0001", -8000, ms(-8000 + 300_000)),
        shell("kmon0002", -7000, ms(-7000 + 150_000)),
        shell("kmon0003", -6000, ms(-6000 + 45_000)),
        shell("kmon0004", -5000, ms(-5000 + 3_600_000)),
    ];
    assert_eq!(life, wanted);
    let task = "task-notification";
    // Each end form ends one shell: a prefixed notification, a Monitor expiry with no status, and a TaskStop text result.
    let ended = shells(json!([
        child_bash(-9000, "kbash001"),
        child_monitor(-8000, "kmon0001", "expires in 5m"),
        child_bash(-7000, "kbash002"),
        child_notice(-4000, task, &notice_body("kbash001", "completed", "")),
        child_notice(-3000, task, &notice_body("kmon0001", "", EXPIRED)),
        child_stop(-2000, "kbash002", "local_bash"),
    ]));
    assert_eq!(ended, []);
    // A mid-text pattern, a pattern in a text item, a quoted notification (origin peer), a running Monitor event, a TaskStop of
    // an agent, and copies in api-request-blob and queue-operation records start and end nothing.
    let text = json!([{ "type": "text", "text": "Command running in background with ID: ktext001. Synthetic." }]);
    let blob =
        json!([{ "type": "tool_result", "content": "Command running in background with ID: kblob001. Synthetic." }]);
    let completed = notice_body("kbash001", "completed", "");
    let quiet = shells(json!([
        child_bash(-9000, "kbash001"),
        child_monitor(-8000, "kmon0001", "expires in 5m"),
        child_result(-7000, "Synthetic output. Command running in background with ID: kmid0001. More text."),
        event("user", -6900, json!({ "message": { "content": text } })),
        child_notice(-6000, "peer", &completed),
        child_notice(-5900, task, &notice_body("kmon0001", "", "Synthetic event line")),
        child_stop(-5800, "kbash001", "local_agent"),
        event("api-request-blob", -5000, json!({ "message": { "content": blob }, "content": completed })),
        event("api-request-blob", -4900, json!({ "message": { "content": notice_body("kmon0001", "", EXPIRED) } })),
        queue_operation(-4800, "enqueue", &notice_body("kbash001", "killed", "")),
    ]));
    assert_eq!(quiet.iter().map(|(id, ..)| id.as_str()).collect::<Vec<_>>(), ["kbash001", "kmon0001"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_claude_row_counts_the_shells_of_its_subagents_also_after_the_agent_ended_and_copies_change_nothing() {
    let records = json!([
        prompt(-50_000),
        shell_start(-49_000, "bash0001", json!({})),
        agent_launch(-48_000, "kid"),
        end(-47_000),
        notice(-30_000, "kid", "completed"),
        end(-29_000),
    ]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    let kid = child_log("kid");
    let child = json!([
        message(-47_800),
        work(-47_500),
        child_bash(-47_000, "kbash001"),
        child_monitor(-46_000, "kmon0001", "expires in 60m"),
        child_bash(-45_000, "kbash002"),
        end(-31_000),
    ]);
    fixture.write(&kid, jsonl(&child));
    let count = || counts(&fixture.load());
    assert_eq!(count(), (0, 0), "no process");
    let _peer = Peer::of(&fixture, -60_000);
    assert_eq!(count(), (4, 0), "ended agent");
    let blob =
        json!([{ "type": "tool_result", "content": "Command running in background with ID: kblob001. Synthetic." }]);
    let completed = notice_body("kbash001", "completed", "");
    let copies = json!([
        event("api-request-blob", -20_000, json!({ "message": { "content": blob }, "content": completed })),
        queue_operation(-19_000, "enqueue", &notice_body("kbash002", "completed", "")),
        child_notice(-18_000, "peer", &completed),
    ]);
    fixture.append_records(&kid, &copies);
    assert_eq!(count(), (4, 0), "copies");
    let ends = json!([
        child_notice(-10_000, "task-notification", &completed),
        child_notice(-9000, "task-notification", &notice_body("kmon0001", "", EXPIRED)),
        child_stop(-8000, "kbash002", "local_bash"),
    ]);
    fixture.append_records(&kid, &ends);
    fixture.append_records(ROOT, &notice(-7000, "bash0001", "completed"));
    assert_eq!(count(), (0, 0), "all ended");
}

#[cfg(target_os = "linux")]
/// A chat with a transcript and child logs, by the folder of the session and the ID of the agent.
fn chat_with_logs(records: Value, logs: &[(&str, &str, Value)]) -> Fixture {
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    for (folder, id, records) in logs {
        fixture.write(&format!("projects/project/{folder}/subagents/agent-{id}.jsonl"), jsonl(records));
    }
    fixture
}

#[cfg(target_os = "linux")]
#[test]
fn subagent_shells_monitor_deadlines_live_process_bounds_candidates_resumes_and_two_agents() {
    // A Monitor with no end stops counting at its deadline, and the row asks for a check then.
    let child = json!([message(-47_800), work(-47_500), child_monitor(-30_000, "kmon0001", "expires in 1m")]);
    let fixture = chat_with_logs(json!([prompt(-50_000), agent_launch(-48_000, "kid")]), &[("cli_root", "kid", child)]);
    let _peer = Peer::of(&fixture, -60_000);
    let open = fixture.load();
    assert_eq!(counts(&open), (1, 1));
    assert_eq!(open.background_check_at_ms, ms(30_000));
    assert_eq!(fixture.load_at(ms(30_000)).background_commands, 0);

    // An ended link with no log in its own folder is read through the candidates of the project folder.
    let ended = |offset| {
        json!([prompt(-50_000), agent_launch(-48_000, "kid"), end(-47_000), notice(offset, "kid", "completed")])
    };
    let child = json!([message(-47_800), child_bash(-47_000, "kbash001"), end(-31_000)]);
    let fixture = chat_with_logs(ended(-30_000), &[("old_session", "kid", child)]);
    let peer = Peer::of(&fixture, -60_000);
    assert_eq!(counts(&fixture.load()), (1, 0), "candidate");
    // A live process that started after the shells gives 0.
    peer.write(&fixture, json!({ "startedAt": ms(-40_000) }));
    assert_eq!(counts(&fixture.load()), (0, 0), "later process");

    // A link that ended before the start of the live process is not read (synthetic: its log has a shell after that start).
    let child = json!([message(-47_800), child_bash(-20_000, "kbash001")]);
    let fixture = chat_with_logs(ended(-40_000), &[("cli_root", "kid", child)]);
    let late = Peer::of(&fixture, -30_000);
    assert_eq!(counts(&fixture.load()), (0, 0), "ended before the process");
    late.write(&fixture, json!({ "startedAt": ms(-45_000) }));
    assert_eq!(counts(&fixture.load()), (1, 0), "ended in the process");
    // With no live record, no ended child log is read: only the root bytes are read.
    late.remove(&fixture);
    assert_eq!(counts(&fixture.load()), (0, 0), "no record");

    // A resumed agent writes to the same log: each shell counts once. Two agents add up.
    let records = json!([
        prompt(-50_000),
        agent_launch(-48_000, "kid"),
        agent_launch(-47_900, "kid2"),
        end(-47_000),
        notice(-40_000, "kid", "completed"),
        send_message(-35_000, resumed("kid")),
    ]);
    let kid = json!([
        message(-47_800),
        child_bash(-47_000, "kbash001"),
        end(-41_000),
        message(-34_800),
        child_bash(-34_000, "kbash002"),
        work(-33_000),
    ]);
    let kid2 = json!([message(-47_700), child_bash(-46_000, "kbash003"), work(-45_000)]);
    let fixture = chat_with_logs(records, &[("cli_root", "kid", kid), ("cli_root", "kid2", kid2)]);
    let _peer = Peer::of(&fixture, -60_000);
    assert_eq!(counts(&fixture.load()), (3, 2), "resume and two agents");

    // A Monitor expiry in a root log ends the shell (no real root sample).
    let fixture = chat_with_logs(json!([prompt(-50_000), monitor_start(-49_000, "mon00001"), end(-48_000)]), &[]);
    let _peer = Peer::of(&fixture, -60_000);
    assert_eq!(counts(&fixture.load()), (1, 0), "root Monitor");
    let expiry = json!({ "message": { "content": notice_body("mon00001", "", EXPIRED) } });
    fixture.append_records(ROOT, &event("user", -40_000, expiry));
    assert_eq!(counts(&fixture.load()), (0, 0), "root expiry");
}

#[cfg(target_os = "linux")]
#[test]
fn a_task_stop_of_an_agent_ends_the_shells_of_its_log_also_after_the_agent_completed() {
    let setup = |records: Value, child: Value| {
        let child = json!([message(-47_800), child_bash(-47_000, "kbash001"), child]);
        let records = json!([prompt(-50_000), agent_launch(-48_000, "kid"), end(-46_000), records]);
        let fixture = chat_with_logs(records, &[("cli_root", "kid", child)]);
        let peer = Peer::of(&fixture, -60_000);
        (fixture, peer)
    };
    // (1) The agent completes: its shell runs on. Then a TaskStop of the agent: 0. (4) The link kind stays task_complete.
    let (fixture, _peer) = setup(json!([notice(-40_000, "kid", "completed"), end(-39_000)]), end(-41_000));
    assert_eq!(counts(&fixture.load()), (1, 0), "completed");
    fixture.append_records(ROOT, &json!([task_stop(-30_000, "kid", "local_agent"), end(-29_000)]));
    let stopped = fixture.load();
    assert_eq!(counts(&stopped), (0, 0), "stopped after completion");
    assert_eq!(stopped.group_task_end_kind.as_deref(), Some("task_complete"));
    assert!(stopped.latest_agent_final_at_ms > 0.0);
    // (3) A resume after the stop and a new shell: only the new shell counts.
    fixture.append_records(ROOT, &send_message(-20_000, resumed("kid")));
    let resumed = json!([message(-19_800), child_bash(-19_000, "kbash002"), work(-18_000)]);
    fixture.append_records(&child_log("kid"), &resumed);
    assert_eq!(counts(&fixture.load()), (1, 1), "resumed");
    // (2) A TaskStop of a running agent: 0.
    let stop = json!([task_stop(-30_000, "kid", "local_agent"), end(-29_000)]);
    let (fixture, _peer) = setup(stop, work(-46_500));
    assert_eq!(counts(&fixture.load()), (0, 0), "stopped while running");
    // (5) A root TaskStop of the child shell ID: 0.
    let stop = json!([task_stop(-30_000, "kbash001", "local_bash"), end(-29_000)]);
    let (fixture, _peer) = setup(stop, work(-46_500));
    assert_eq!(counts(&fixture.load()), (0, 1), "root stop of a child shell");
}

#[test]
fn a_saved_claude_position_of_the_old_version_with_no_shell_deadlines_or_stop_times_is_dropped() {
    let section = ClaudeLifecyclePositions(Arc::default());
    let is_valid = |agent: Value, shell: Value, shell_ends: Value| {
        let life = json!({
            "running": false, "startedAtMs": 1, "promptStartedAtMs": 1, "activityAtMs": 1, "eventAtMs": 1,
            "kind": "task_complete", "finalAtMs": 1, "endedAtMs": 1, "endKind": "task_complete", "limitResetsAtMs": 0,
            "agents": [agent], "agentTools": [], "wrapUps": [], "messages": [], "shells": [shell],
        });
        section.valid(&json!({
            "atMs": 1, "ctimeMs": 1, "dev": 1, "guard": "x", "guardBytes": 64, "ino": 1, "k": "x", "mtimeMs": 1,
            "offset": 64, "size": 64, "lifecycle": with(life, shell_ends),
        }))
    };
    let ends = json!({ "shellEnds": [["kbash002", 2]] });
    let agent = json!(["kid", 1, 1, 1, 2, "task_complete", null, 3]);
    assert!(is_valid(agent, json!(["kbash001", 1, 0]), ends));
    let old_agent = json!(["kid", 1, 1, 1, 2, "task_complete", null]);
    assert!(!is_valid(old_agent, json!(["kbash001", 1]), json!({})));
}

#[cfg(target_os = "linux")]
#[test]
fn a_root_queue_enqueue_of_an_end_ends_a_child_shell_and_other_records_do_not() {
    let count = |records: Value, child: Value| {
        let records = json!([
            prompt(-50_000),
            agent_launch(-48_000, "kid"),
            end(-47_000),
            notice(-40_000, "kid", "completed"),
            end(-39_000),
            records,
        ]);
        let child = json!([
            message(-47_800),
            child_bash(-47_000, "kbash001"),
            child_monitor(-46_500, "kmon0001", "expires in 60m"),
            end(-41_000),
            child,
        ]);
        let fixture = chat_with_logs(records, &[("cli_root", "kid", child)]);
        let _peer = Peer::of(&fixture, -60_000);
        fixture.load().background_commands
    };
    let completed = notice_body("kbash001", "completed", "");
    let enqueue = |offset, content: &str| queue_operation(offset, "enqueue", content);
    let expiry = notice_body("kmon0001", "", "[Monitor expired after 60m]");
    let none = || json!([]);
    assert_eq!(count(none(), none()), 2, "open");
    assert_eq!(count(enqueue(-30_000, &completed), none()), 1, "enqueue end");
    assert_eq!(count(enqueue(-30_000, &expiry), none()), 1, "enqueue expiry");
    let monitor_event = notice_body("kmon0001", "", "Synthetic event line");
    assert_eq!(count(enqueue(-30_000, &monitor_event), none()), 2, "Monitor event");
    let others =
        json!([queue_operation(-30_000, "remove", &completed), queue_operation(-29_000, "dequeue", &completed)]);
    assert_eq!(count(others, none()), 2, "remove and dequeue");
    assert_eq!(count(enqueue(-30_000, &format!("Synthetic typed text {completed}")), none()), 2, "mid-text");
    let blob = event("api-request-blob", -30_000, json!({ "content": completed }));
    assert_eq!(count(blob, none()), 2, "blob copy");
    assert_eq!(count(enqueue(-47_500, &completed), none()), 2, "before the start");
    assert_eq!(count(none(), enqueue(-30_000, &completed)), 2, "child queue");
    // The end stays after many later enqueues of other IDs (the map keeps the newest 5000 IDs).
    let later = |index: i64| enqueue(-29_000 + index, &notice_body(&format!("kother{index}"), "completed", ""));
    let many: Value = (0..200).map(later).collect();
    assert_eq!(count(json!([enqueue(-30_000, &completed), many]), none()), 1, "many later");
}

#[test]
fn a_root_queue_enqueue_changes_no_agent_status_or_other_signal() {
    let records = json!([
        prompt(-50_000),
        agent_launch(-48_000, "kid"),
        shell_start(-47_500, "bash0001", json!({})),
        end(-47_000),
    ]);
    // The records of a real root log already hold the session ID, so it is left out here.
    let enqueue = |offset, id: &str, status: &str| {
        event("queue-operation", offset, json!({ "operation": "enqueue", "content": notice_body(id, status, "") }))
    };
    let queued = json!([records, enqueue(-40_000, "kid", "completed"), enqueue(-39_000, "bash0001", "killed")]);
    let (plain, mut queued) = (parse(&records, false), parse(&queued, false));
    // An agent ID is not kept: agent ends are not shell ends.
    assert_eq!(queued.lifecycle.shell_ends.keys().collect::<Vec<_>>(), ["bash0001"]);
    Arc::make_mut(&mut queued.lifecycle).shell_ends.clear();
    assert_eq!(queued, plain);
}

// Background shells of workflow runs. A run log has the same text forms as a subagent log. Synthetic IDs and text.
#[cfg(target_os = "linux")]
fn run_log(name: &str) -> String {
    format!("projects/project/cli_root/subagents/workflows/wf_run1/{name}.jsonl")
}

#[cfg(target_os = "linux")]
#[test]
fn workflow_run_shells_two_logs_end_forms_copies_quoted_notices_and_monitor_deadlines() {
    let count = |records: Value, a1_records: Value, now_ms| {
        let records = json!([prompt(-50_000), flow_launch(-48_000, "wtask0001"), end(-47_000), records]);
        let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
        let a1 = json!([message(-47_800), child_bash(-47_000, "kbash001"), a1_records]);
        let a2 = json!([message(-47_700), child_monitor(-46_000, "kmon0001", "expires in 20s")]);
        fixture.write(&run_log("agent-a1"), jsonl(&a1));
        fixture.write(&run_log("agent-a2"), jsonl(&a2));
        let _peer = Peer::of(&fixture, -60_000);
        fixture.load_at(now_ms).background_commands
    };
    let none = || json!([]);
    // Before the Monitor deadline (-46 s + 20 s).
    let before = ms(-30_000);
    assert_eq!(count(none(), none(), before), 2, "Bash and Monitor");
    assert_eq!(count(none(), queued_notice(-40_000, "kbash001", "completed"), before), 1, "attachment end");
    let killed = queue_operation(-40_000, "enqueue", &notice_body("kbash001", "killed", ""));
    assert_eq!(count(killed, none(), before), 1, "root queue end");
    let completed = notice_body("kbash001", "completed", "");
    let blob =
        json!([{ "type": "tool_result", "content": "Command running in background with ID: kblob001. Synthetic." }]);
    let blob = event("api-request-blob", -40_000, json!({ "content": completed, "message": { "content": blob } }));
    assert_eq!(count(none(), blob, before), 2, "blob copy");
    let quoted = json!({ "role": "user", "content": format!("Synthetic quoted prompt.\n\n{completed}") });
    let quoted = event("user", -40_000, json!({ "isSidechain": true, "message": quoted }));
    assert_eq!(count(none(), quoted, before), 2, "quoted notice");
    // The Monitor has no end: it stops counting at its deadline.
    assert_eq!(count(none(), none(), NOW), 1, "Monitor deadline");
}

#[cfg(target_os = "linux")]
#[test]
fn workflow_run_shells_a_task_stop_ends_them_and_a_relaunch_with_the_same_run_id_counts_only_its_new_shells() {
    let records = json!([prompt(-50_000), flow_launch(-48_000, "wtask0001"), end(-47_000)]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    let log = run_log("agent-a1");
    fixture.write(&log, jsonl(&json!([message(-47_800), child_bash(-47_000, "kbash001")])));
    let _peer = Peer::of(&fixture, -60_000);
    assert_eq!(fixture.load().background_commands, 1, "open");
    fixture.append_records(ROOT, &json!([task_stop(-40_000, "wtask0001", "local_workflow"), end(-39_000)]));
    let stopped = fixture.load();
    assert_eq!((stopped.background_commands, stopped.lifecycle_running), (0, IDLE), "a stopped run ends");
    fixture.append_records(ROOT, &json!([flow_launch(-30_000, "wtask0002"), end(-29_000)]));
    fixture.append_records(&log, &json!([message(-29_800), child_bash(-29_000, "kbash002")]));
    // The old shell stays ended, and the new one counts.
    assert_eq!(fixture.load().background_commands, 1, "relaunch");
}

#[test]
fn only_proxy_names_in_unquoted_envelopes_identify_phone_messages() {
    use asb_core::claude::envelope::{is_phone_peer, parse_cross_session_envelope};
    for (prefix, name, expected) in [
        ("", "user", Some(true)),
        (" ", "Phone", Some(true)),
        ("", "user-2", Some(true)),
        ("", "Phone-x", Some(false)),
        ("", "user2", Some(false)),
        ("", "peer", Some(false)),
        ("<quote>", "user", None),
        ("  ", "Phone", None),
    ] {
        let text = format!(
            r#"{prefix}<cross-session-message from="bridge:session_123" from-name="{name}"> hi </cross-session-message>"#
        );
        let envelope = parse_cross_session_envelope(&text, 1);
        assert_eq!(
            envelope.map(|message| {
                assert_eq!(message.sender, "bridge:session_123");
                assert_eq!(message.body, "hi");
                is_phone_peer(&message.name)
            }),
            expected,
            "{text}"
        );
    }
}

#[test]
fn a_bounded_transcript_tail_skips_the_first_cut_line_when_a_newline_is_present() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("log");
    fs::write(&file, "old\nnew").unwrap();
    let reader = ClaudeReader::default();
    for (limit, expected) in [(0, ""), (1, "w"), (3, "new"), (5, "new"), (7, "old\nnew"), (8, "old\nnew")] {
        assert_eq!(reader.read_tail_text(file.to_str().unwrap(), limit).unwrap().text, expected);
    }
}
