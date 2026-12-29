//! `test/switchboard.test.mjs`: the rows. The reader tests are in `asb-core`; the pending marks, the server, and the opens are in later parts.

use asb_core::claude::rows::normalize_claude_desktop_code_session;
use asb_core::codex::rows::is_switchboard_root;
use asb_core::codex::signals::{RolloutSignals, parse_rollout_signals};
use asb_engine::board::resolve_session_messages;
use asb_engine::status::switchboard_status;

use super::*;

/// The thread of a session file with no transcript.
fn desktop(session: &Value) -> Thread {
    normalize_claude_desktop_code_session(session, &Default::default(), 0.0, NOW as f64).unwrap()
}

fn row_of(thread: Thread) -> Row {
    let threads = vec![Arc::new(thread)];
    let mut board =
        build_switchboard_dashboard(&threads, vec![], &options(&no_machine(), NOW), &mut RowState::default());
    board.threads.remove(0)
}

/// `{ id, provider: 'codex', lifecycleRunning: signals.agentRunning, ...signals }`
fn codex_thread(signals: &RolloutSignals) -> Value {
    let RolloutSignals { lifecycle, questions, .. } = signals;
    json!({
        "id": ID, "provider": "codex",
        "lifecycleRunning": lifecycle.agent_running,
        "agentStartedAtMs": lifecycle.agent_started_at_ms,
        "agentActivityAtMs": lifecycle.agent_activity_at_ms,
        "latestLifecycleAtMs": lifecycle.latest_lifecycle_at_ms,
        "latestLifecycleKind": lifecycle.latest_lifecycle_kind,
        "latestTaskStartedAtMs": lifecycle.latest_task_started_at_ms,
        "latestTaskEndedAtMs": lifecycle.latest_task_ended_at_ms,
        "latestTaskEndKind": lifecycle.latest_task_end_kind,
        "latestUserMessageAtMs": signals.latest_user_message_at_ms,
        "latestAgentFinalAtMs": signals.latest_agent_final_at_ms,
        "awaitingUserInput": questions.awaiting_user_input,
        "userQuestionBlocking": questions.user_question_blocking,
        "latestUserQuestionAtMs": questions.latest_user_question_at_ms,
        "latestBlockingQuestionAtMs": questions.latest_blocking_question_at_ms,
    })
}

fn codex_event(offset: i64, payload: Value) -> Value {
    json!({ "timestamp": iso(NOW + offset), "payload": payload })
}

/// The fields of the thread of these records.
fn codex(records: &[Value]) -> Value {
    codex_thread(&parse_rollout_signals(&jsonl(records)).unwrap())
}

fn state_of(thread: &Value) -> &'static str {
    switchboard_status(&super::thread(thread), NOW as f64).state
}

#[test]
fn linux_claude_opens_the_original_local_session() {
    let row = row_of(desktop(&json!({ "sessionId": LOCAL_ID, "cliSessionId": ID, "title": "One task" })));
    let link = format!("claude://code/continue?session={LOCAL_ID}");
    assert_eq!(fields(&row, &["canOpen", "appDeepLink"]), json!([true, link]));
    let legacy = row_of(desktop(&json!({ "sessionId": "local_legacy", "cliSessionId": ID })));
    assert_eq!(fields(&legacy, &["canOpen"]), json!([false]));
}

#[test]
fn the_board_keeps_claude_cli_ids_only_in_memory_for_its_reference_binder() {
    let cli_ids = [
        "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
    ];
    let ids = json!({ "cliSessionId": cli_ids[0], "priorCliSessionIds": cli_ids[1..] });
    let board = board(
        &json!([
            with(&ids, json!({ "id": "desktop-row", "externalId": LOCAL_ID, "provider": "claude-desktop-code" })),
            with(
                &ids,
                json!({
                    "id": "cache-row", "externalId": "cse_synthetic", "provider": "claude-desktop-code",
                    "source": "claude-remote-cache",
                })
            ),
            with(&ids, json!({ "id": ID, "provider": "codex" })),
        ]),
        NOW,
    );
    for row in &board.threads {
        let wanted = (row.text(key::ID) == "desktop-row").then(|| cli_ids.map(str::to_owned).to_vec());
        assert_eq!(row.hidden.cli_session_ids, wanted);
    }
    let json = board.to_json();
    assert!(cli_ids.iter().all(|id| !json.contains(id)));
}

#[test]
fn claude_recursively_reads_local_metadata_keeps_archives_and_deduplicates_cli_ids() {
    let home = Home::claude();
    for (name, extra) in [
        ("local_one", json!({ "title": "Older", "lastActivityAt": NOW - 1000 })),
        ("local_two", json!({ "title": "Newest", "isArchived": true, "lastActivityAt": NOW + 100_000 })),
    ] {
        let file = home.at(&format!("app/claude-code-sessions/nested/{name}.json"));
        write(&file, with(&json!({ "sessionId": LOCAL_ID, "cliSessionId": ID }), extra).to_string());
        set_file_time(&file, NOW);
    }
    assert_eq!(fields(&home.row(0), &["title", "archived", "state"]), json!(["Newest", true, "unknown"]));
}

#[test]
fn states_use_lifecycle_and_transcript_signals_never_archive_or_timestamp_alone() {
    assert_eq!(state_of(&codex(&[codex_event(-1000, json!({ "type": "task_started" }))])), "working");
    for kind in ["task_complete", "turn_aborted"] {
        let ended = codex(&[codex_event(0, json!({ "type": kind }))]);
        assert_eq!(state_of(&with(&ended, json!({ "latestUserMessageAtMs": NOW }))), "idle");
    }
    for (thread, state) in [
        (json!({ "lifecycleRunning": true, "agentActivityAtMs": NOW - 7 * HOUR }), "unknown"),
        (json!({ "archived": false, "updatedAtMs": NOW }), "unknown"),
        (json!({ "awaitingPermission": true }), "waiting"),
    ] {
        assert_eq!(state_of(&thread), state, "{thread}");
    }
    let home = Home::claude_session();
    let transcript = format!("projects/{ID}.jsonl");
    let prompt = json!({ "content": "Run the project checks" });
    home.append(&transcript, &[json!({ "type": "user", "timestamp": iso(NOW - 1000), "message": prompt })]);
    assert_eq!(home.state(0), "working");
    let answer = json!({ "stop_reason": "end_turn", "content": "Done." });
    home.append(&transcript, &[json!({ "type": "assistant", "timestamp": iso(NOW), "message": answer })]);
    assert_eq!(home.state(0), "idle");
}

#[test]
fn the_board_keeps_root_app_and_project_data_and_excludes_nested_or_internal_agents() {
    let board = board(
        &json!([
            { "id": ID, "provider": "codex", "title": "Root", "cwd": "/work/ASB", "pinned": true },
            { "id": "child", "provider": "codex", "isSubagent": true, "parentThreadId": ID },
            { "id": "nested", "provider": "codex", "isSubagent": true, "parentThreadId": "child" },
            { "id": "internal", "provider": "codex", "threadSource": "subagent" },
            { "id": "review", "provider": "codex", "threadSource": "guardian_review" },
        ]),
        NOW,
    );
    assert_eq!(ids(&board), [ID]);
    assert_eq!(fields(&board.threads[0], &["subagentCount", "projectName", "pinned"]), json!([2, "ASB", "absent"]));
}

#[test]
fn working_start_time_uses_the_current_task_and_stays_zero_without_that_signal() {
    let codex = with(&codex(&[codex_event(-5_000, json!({ "type": "task_started" }))]), json!({ "id": "codex" }));
    let threads = json!([
        with(&codex, json!({ "goalCreatedAtMs": NOW - 50_000 })),
        { "id": "claude", "provider": "claude-desktop-code", "externalId": LOCAL_ID, "lifecycleRunning": true,
          "agentStartedAtMs": NOW - 3_000, "agentActivityAtMs": NOW - 3_000 },
        { "id": "idle", "provider": "codex", "lifecycleRunning": false, "agentStartedAtMs": NOW - 5_000 },
        { "id": "unknown", "provider": "codex", "lifecycleRunning": true, "agentActivityAtMs": NOW - 7 * HOUR,
          "agentStartedAtMs": NOW - 7 * HOUR },
        { "id": "missing", "provider": "codex", "lifecycleRunning": true, "agentActivityAtMs": NOW,
          "goalCreatedAtMs": NOW - 50_000 },
    ]);
    let rows = board(&threads, NOW);
    for (id, state, since) in [
        ("codex", "working", NOW - 5_000),
        ("claude", "working", NOW - 3_000),
        ("idle", "idle", 0),
        ("unknown", "unknown", 0),
        ("missing", "working", 0),
    ] {
        assert_eq!(fields(find(&rows, id), &["state", "workingSinceMs"]), json!([state, since]), "{id}");
    }
    assert_eq!(row(&codex, NOW + 2_000).ms(key::WORKING_SINCE_MS), (NOW - 5_000) as f64);
}

#[test]
fn a_working_row_sends_its_turn_start_or_the_first_scan_time_and_other_states_keep_the_exact_time() {
    const UPDATED: i64 = 1_700_000_012_345;
    let threads = |updated: i64, no_start: Value| {
        json!([
            { "id": "working", "provider": "codex", "updatedAtMs": updated, "lifecycleRunning": true,
              "agentActivityAtMs": UPDATED, "agentStartedAtMs": UPDATED - 1000 },
            with(&json!({ "id": "no-start", "provider": "codex", "updatedAtMs": updated, "lifecycleRunning": true,
              "agentActivityAtMs": UPDATED }), no_start),
            { "id": "idle", "provider": "codex", "updatedAtMs": updated, "lifecycleRunning": false },
            { "id": "waiting", "provider": "codex", "updatedAtMs": updated, "awaitingPermission": true },
            { "id": "unknown", "provider": "codex", "updatedAtMs": updated },
        ])
    };
    let mut state = RowState::default();
    let mut scan_at = |at_ms, updated, no_start| super::scan(&threads(updated, no_start), at_ms, &mut state);
    let no_start = |board: &Board| fields(find(board, "no-start"), &["state", "updatedAtMs"]);
    let first = scan_at(UPDATED, UPDATED, json!({}));
    let names = ["state", "updatedAtMs", "workingSinceMs"];
    assert_eq!(fields(find(&first, "working"), &names), json!(["working", UPDATED - 1000, UPDATED - 1000]));
    assert_eq!(fields(find(&first, "no-start"), &names), json!(["working", UPDATED, 0]));
    for id in ["idle", "waiting", "unknown"] {
        assert_eq!(fields(find(&first, id), &names[..2]), json!([id, UPDATED]));
    }
    // A later scan keeps the first time; a row that stops working gets its real time, and the engine forgets the first one.
    let later = UPDATED + 25_000;
    assert_eq!(no_start(&scan_at(later, later, json!({}))), json!(["working", UPDATED]));
    let stopped = scan_at(later, later, json!({ "lifecycleRunning": false }));
    assert_eq!(no_start(&stopped), json!(["idle", later]));
    let again = UPDATED + 40_000;
    assert_eq!(no_start(&scan_at(again, later, json!({ "updatedAtMs": again }))), json!(["working", again]));
    // A scan with no session forgets every row.
    super::scan(&json!([]), again, &mut state);
    let new = super::scan(&threads(again + 1, json!({})), again, &mut state);
    assert_eq!(no_start(&new), json!(["working", again + 1]));
}

#[test]
fn the_session_list_keeps_its_bytes_while_only_the_last_event_times_of_working_rows_change() {
    // Three Working rows (one with no turn start) write at their own times and cross 10 s steps at different scans.
    let threads = |times: [i64; 3]| {
        let fields = |id: &str, updated: i64, extra| {
            let times = json!({ "updatedAtMs": NOW + updated, "agentActivityAtMs": NOW + updated });
            with(&with(&json!({ "id": id, "provider": "codex", "lifecycleRunning": true }), times), extra)
        };
        json!([
            fields("alpha", times[0], json!({ "agentStartedAtMs": NOW - 60_000 })),
            fields("beta", times[1], json!({ "agentStartedAtMs": NOW - 50_000 })),
            fields("gamma", times[2], json!({})),
            fields("delta", -600_000, json!({ "lifecycleRunning": false })),
        ])
    };
    let mut state = RowState::default();
    let first = scan(&threads([-1_000, -9_000, -15_000]), NOW, &mut state);
    let second = scan(&threads([12_000, 21_000, 33_000]), NOW + 33_000, &mut state);
    assert_eq!(second.to_json().replace(&(NOW + 33_000).to_string(), &NOW.to_string()), first.to_json());
    assert!(state.is_working());
    // Newest sent time first, then the ID: gamma has no turn start, so it sends the time of its first Working scan.
    let sent: Value = second.threads.iter().map(|row| fields(row, &["id", "updatedAtMs"])).collect();
    let times = [("gamma", 15_000), ("beta", 50_000), ("alpha", 60_000), ("delta", 600_000)];
    assert_eq!(sent, times.iter().map(|(id, ago)| json!([id, NOW - ago])).collect::<Value>());
    let tie = json!([
        { "id": "b", "provider": "codex", "updatedAtMs": 5 }, { "id": "a", "provider": "codex", "updatedAtMs": 5 },
        { "id": "c", "provider": "codex", "updatedAtMs": 6 },
    ]);
    assert_eq!(ids(&board(&tie, NOW)), ["c", "a", "b"]);
}

#[test]
fn asb_refreshes_claude_transcript_stats_and_discovers_newly_created_transcripts_on_each_scan() {
    let home = Home::claude_session();
    let transcript = format!("projects/{ID}.jsonl");
    assert_eq!(home.state(0), "unknown");
    let start = json!({ "type": "user", "timestamp": iso(NOW), "message": { "content": "Start" } });
    home.append(&transcript, &[start]);
    assert_eq!([home.state(999), home.state(1_000)], ["working"; 2]);
    home.append(&transcript, &[json!({ "type": "result", "timestamp": iso(NOW + 1_001) })]);
    assert_eq!([home.state(1_999), home.state(2_000)], ["idle"; 2]);
}

#[test]
fn the_board_excludes_only_marked_side_chats_from_its_roots() {
    for side_chat in [true, false] {
        assert_eq!(is_switchboard_root(&thread(&json!({ "sideChat": side_chat }))), !side_chat);
    }
}

#[test]
fn the_board_hides_active_and_archived_btw_chats_without_listing_their_cli_transcripts() {
    let home = Home::claude();
    let side = |extra: Value| {
        let parent = json!({ "sessionId": "local_parent", "taskId": "task_1", "title": "Parent" });
        json!({ "spawnedFrom": with(&parent, extra) })
    };
    let btw = side(json!({ "name": "parent", "sideSession": true, "userFork": true, "btw": true }));
    let sessions = [
        ("local_parent", json!({})),
        ("local_btw", btw.clone()),
        ("local_btw_archived", with(&btw, json!({ "isArchived": true }))),
        ("local_handoff", side(json!({ "sideSession": true, "handOff": true }))),
        ("local_shared_handoff", side(json!({ "sideSession": true, "handOff": true, "sharedFolder": true }))),
        ("local_user_fork", side(json!({ "sideSession": true, "userFork": true }))),
        ("local_spawned", side(json!({}))),
        ("local_forked", json!({ "forkedFromSessionId": "local_parent" })),
    ];
    for (index, (name, extra)) in sessions.iter().enumerate() {
        let cli_id = format!("123e4567-e89b-42d3-a456-{index:012}");
        let session = with(extra, json!({ "sessionId": name, "cliSessionId": cli_id, "title": name }));
        write(&home.at(&format!("app/claude-code-sessions/account/{name}.json")), session.to_string());
        let record = |kind: &str, ago: i64, message: Value| json!({ "type": kind, "timestamp": iso(NOW - ago), "sessionId": cli_id, "entrypoint": "cli", "message": message });
        home.append(
            &format!("projects/project/{cli_id}.jsonl"),
            &[
                record("user", 60_000, json!({ "role": "user", "content": "Synthetic prompt" })),
                record("assistant", 50_000, json!({ "stop_reason": "end_turn", "content": "Synthetic answer" })),
            ],
        );
    }
    let board = home.scan(NOW);
    let mut listed = ids(&board);
    listed.sort_unstable();
    let shown = sessions.iter().filter(|(name, _)| !name.starts_with("local_btw"));
    let mut wanted: Vec<String> = shown.map(|(name, _)| format!("claude-desktop-code:{name}")).collect();
    wanted.sort_unstable();
    assert_eq!(listed, wanted);
}

/// A record of a Claude transcript.
fn event(kind: &str, offset: i64, extra: Value) -> Value {
    with(&json!({ "type": kind, "timestamp": iso(NOW + offset) }), extra)
}

fn message(kind: &str, offset: i64, message: Value) -> Value {
    event(kind, offset, json!({ "message": message }))
}

fn tool_use(offset: i64, id: &str, name: &str) -> Value {
    message("assistant", offset, json!({ "content": [{ "type": "tool_use", "id": id, "name": name }] }))
}

fn tool_result(offset: i64, id: &str) -> Value {
    message("user", offset, json!({ "content": [{ "type": "tool_result", "tool_use_id": id }] }))
}

fn launch(offset: i64, agent_id: &str) -> [Value; 2] {
    let launched = json!({ "isAsync": true, "status": "async_launched", "agentId": agent_id });
    let result = with(&tool_result(offset + 1, agent_id), json!({ "toolUseResult": launched }));
    [tool_use(offset, agent_id, "Agent"), result]
}

fn last_answer(offset: i64) -> Value {
    message("assistant", offset, json!({ "stop_reason": "end_turn", "content": "Complete." }))
}

fn prompt(offset: i64) -> Value {
    message("user", offset, json!({ "content": "Start the work." }))
}

fn thinking(offset: i64) -> Value {
    let content = json!([{ "type": "thinking", "thinking": "private child body" }]);
    message("assistant", offset, json!({ "content": content }))
}

fn agent_log(id: &str) -> String {
    format!("projects/project/{ID}/subagents/agent-{id}.jsonl")
}

const ROOT: &str = "projects/project/123e4567-e89b-12d3-a456-426614174000.jsonl";

#[test]
fn claude_roots_include_only_explicitly_linked_child_work_and_observe_its_final_completion() {
    let home = Home::claude_session();
    home.append(ROOT, &[&[prompt(-10_000)][..], &launch(-9_000, "linked"), &[last_answer(-8_000)]].concat());
    home.append(&agent_log("linked"), &[thinking(-7_000), tool_result(-6_000, "child-tool")]);
    home.append(&agent_log("unrelated"), &[tool_use(-1_000, "other", "Bash")]);
    let state = |offset| home.state(offset);
    let active = home.scan(NOW);
    let names = ["subagentCount", "state", "workingSinceMs", "completionAtMs"];
    assert_eq!(fields(&active.threads[0], &names), json!([2, "working", NOW - 10_000, 0]));
    assert_eq!(next_check(&active), (6 * HOUR - 6_000 + 1) as f64);
    let json = active.to_json();
    assert!(["agent-linked", "private child body", "subagents"].iter().all(|text| !json.contains(text)));
    assert_eq!(state(7 * HOUR), "unknown");
    // The child log ended without a task notification: the group stays Working for 10 s, then the view is built again.
    home.append(&agent_log("linked"), &[last_answer(100)]);
    let grace = home.scan(NOW + 100);
    assert_eq!((grace.threads[0].text(key::STATE), next_check(&grace)), ("working", 10_101.0));
    assert_eq!(fields(&home.row(10_101), &["state", "completionAtMs"]), json!(["idle", NOW + 100]));
    assert_eq!(state(10_102), "idle");
    home.append(ROOT, &[&[prompt(20_200)][..], &launch(20_210, "later")].concat());
    assert_eq!(state(20_220), "working");
    home.append(ROOT, &[last_answer(20_230)]);
    assert_eq!(state(20_240), "unknown");
    home.append(&agent_log("later"), &[tool_use(20_250, "tool", "Bash")]);
    let names = ["state", "subagentCount", "workingSinceMs"];
    assert_eq!(fields(&home.row(20_250), &names), json!(["working", 3, NOW + 20_200]));
    for (end, outcome) in
        [(json!({ "terminal_reason": "interrupted" }), "stopped"), (json!({ "is_error": true }), "failed")]
    {
        write(&home.at(&agent_log("later")), jsonl(&[thinking(20_280)]));
        state(20_280);
        write(&home.at(&agent_log("later")), jsonl(&[event("result", 20_300, end)]));
        let names = ["state", "completionAtMs", "lastOutcome"];
        assert_eq!(fields(&home.row(30_301), &names), json!(["idle", 0, outcome]));
    }
}

#[test]
fn stale_claude_child_work_does_not_replace_a_fresh_root_start_or_keep_a_cancelled_request_waiting() {
    let home = Home::claude_session();
    let old = -7 * HOUR;
    home.append(ROOT, &[&[prompt(old - 100)][..], &launch(old, "old"), &[last_answer(old + 2), prompt(-100)]].concat());
    home.append(&agent_log("old"), &[thinking(old + 3)]);
    assert_eq!(fields(&home.row(0), &["state", "workingSinceMs"]), json!(["working", NOW - 100]));
    home.append(ROOT, &[last_answer(-50)]);
    assert_eq!(home.state(0), "unknown");
    home.append(&agent_log("old"), &[event("result", -20, json!({ "terminal_reason": "interrupted" }))]);
    assert_eq!([home.state(0), home.state(9_981)], ["working", "idle"]);
    let interrupted = message("user", -1, json!({ "content": "[Request interrupted by user]" }));
    home.append(ROOT, &[prompt(-10), tool_use(-5, "ask", "AskUserQuestion"), interrupted]);
    assert_eq!(fields(&home.row(9_981), &["state", "completionAtMs"]), json!(["idle", 0]));
}

#[test]
fn a_pending_claude_question_is_working_only_while_a_linked_child_works() {
    let home = Home::claude_session();
    let start = [&[prompt(-10_000)][..], &launch(-9_000, "linked"), &[tool_use(-5_000, "ask", "AskUserQuestion")]];
    home.append(ROOT, &start.concat());
    let state = || fields(&home.row(0), &["state", "questionPending", "actionRequired"]);
    assert_eq!(state(), json!(["waiting", true, false]));
    home.append(&agent_log("linked"), &[thinking(-4_000)]);
    assert_eq!(state(), json!(["working", true, false]));
    home.append(ROOT, &[tool_use(-3_000, "permission", "request_permission")]);
    assert_eq!(state(), json!(["waiting", true, true]));
    home.append(ROOT, &[tool_result(-2_800, "permission"), tool_use(-2_500, "plan", "ExitPlanMode")]);
    assert_eq!(state(), json!(["waiting", true, true]));
    home.append(ROOT, &[tool_result(-2_000, "plan"), tool_result(-1_000, "ask")]);
    assert_eq!(state(), json!(["working", false, false]));
}

#[test]
fn codex_group_timing_expires_each_open_member_and_preserves_root_question_and_read_signals() {
    let root = json!({
        "id": ID, "provider": "codex", "lifecycleRunning": true, "agentStartedAtMs": NOW - 100, "agentActivityAtMs": NOW,
        "latestLifecycleAtMs": NOW - 100, "latestLifecycleKind": "task_started", "nativeUnread": false, "readStatus": "read",
    });
    let child = json!({
        "id": "child", "provider": "codex", "isSubagent": true, "parentThreadId": ID, "lifecycleRunning": true,
        "agentStartedAtMs": NOW - 6 * HOUR, "agentActivityAtMs": NOW - 6 * HOUR + 100,
        "latestLifecycleAtMs": NOW - 6 * HOUR, "latestLifecycleKind": "task_started", "nativeUnread": true,
    });
    let before = board(&json!([root, child]), NOW);
    assert_eq!(fields(&before.threads[0], &["workingSinceMs"]), json!([NOW - 6 * HOUR]));
    assert_eq!(next_check(&before), 101.0);
    let after = board(&json!([root, child]), NOW + 101);
    let names = ["state", "workingSinceMs", "nativeUnread", "readStatus"];
    assert_eq!(fields(&after.threads[0], &names), json!(["working", NOW - 100, false, "read"]));
    let row = |root: &Value, child: &Value| {
        fields(&board(&json!([root, child]), NOW).threads[0], &["state", "questionPending", "completionAtMs"])
    };
    let question = |blocking: bool, ago: i64| {
        json!({
            "awaitingUserInput": true, "userQuestionBlocking": blocking, "latestUserQuestionAtMs": NOW - ago,
            "latestBlockingQuestionAtMs": NOW - ago,
        })
    };
    let ended =
        json!({ "lifecycleRunning": false, "latestLifecycleAtMs": NOW - 10, "latestLifecycleKind": "task_complete" });
    assert_eq!(row(&with(&root, question(true, 50)), &with(&child, ended)), json!(["waiting", true, 0]));
    assert_eq!(row(&with(&root, question(false, 50)), &child), json!(["working", true, 0]));
    let idle =
        json!({ "lifecycleRunning": false, "latestLifecycleAtMs": NOW - 30, "latestLifecycleKind": "task_complete" });
    let idle_root = with(&root, idle);
    let no_activity = json!({ "agentActivityAtMs": 0, "latestLifecycleAtMs": 0, "agentStartedAtMs": 0 });
    let missing = board(&json!([idle_root, with(&child, no_activity)]), NOW);
    assert_eq!(fields(&missing.threads[0], &["state", "workingSinceMs"]), json!(["unknown", 0]));
    assert_eq!(next_check(&missing), f64::INFINITY);
    let times = json!({ "agentStartedAtMs": NOW - 20, "agentActivityAtMs": NOW - 10, "latestLifecycleAtMs": NOW - 20 });
    let asking = |blocking| with(&with(&child, times.clone()), question(blocking, 10));
    assert_eq!(row(&idle_root, &asking(true)), json!(["waiting", true, 0]));
    assert_eq!(row(&root, &asking(true))[0], "working");
    assert_eq!(row(&idle_root, &asking(false)), json!(["working", true, 0]));
}

fn question_call(id: &str, name: &str, count: usize) -> Value {
    let questions: Vec<Value> = (0..count).map(|_| json!({ "title": "PRIVATE QUESTION BODY" })).collect();
    let arguments = json!({ "questions": questions }).to_string();
    let payload = json!({ "type": "function_call", "call_id": id, "name": name, "arguments": arguments });
    json!({ "timestamp": iso(NOW), "type": "response_item", "payload": payload })
}

fn question_output(id: &str) -> Value {
    let output = json!({ "accepted": true }).to_string();
    json!({ "type": "response_item", "payload": { "type": "function_call_output", "call_id": id, "output": output } })
}

fn lifecycle(kind: &str, offset: i64) -> Value {
    codex_event(offset, json!({ "type": kind }))
}

#[test]
fn a_codex_question_shows_on_its_row_without_its_text() {
    let events = [
        question_call("async", "request_user_input_async", 3),
        question_output("async"),
        lifecycle("task_complete", 1),
    ];
    let read = json!({ "nativeUnread": false, "readStatus": "read" });
    let board = board(&json!([with(&codex(&events), read)]), NOW);
    assert_eq!(fields(&board.threads[0], &["state", "questionPending"]), json!(["idle", true]));
    assert!(!board.to_json().contains("PRIVATE"));
}

#[test]
fn codex_human_resumption_supersedes_old_questions() {
    let state = |events: &[Value]| row(&codex(events), NOW).text(key::STATE).to_owned();
    let asked = [question_call("resume", "request_user_input_async", 3), question_output("resume")];
    let user = |text: &str, offset| codex_event(offset, json!({ "type": "user_message", "message": text }));
    for text in ["ok", "yes", "go"] {
        let resumed = [lifecycle("task_complete", 1), lifecycle("task_started", 2), user(text, 3)];
        assert_eq!(state(&[&asked[..], &resumed].concat()), "working");
        assert_eq!(state(&[&asked[..], &[user(text, 1), lifecycle("task_complete", 2)]].concat()), "idle");
    }
    let blocking = [lifecycle("task_started", -1), question_call("blocking", "functions.request_user_input", 1)];
    assert_eq!(state(&blocking), "waiting");
    assert_eq!(state(&[&blocking[..], &[lifecycle("task_complete", 1)]].concat()), "idle");
    let old = with(&question_call("old", "request_user_input", 1), json!({ "timestamp": iso(NOW - 1000) }));
    let next = [old, lifecycle("task_complete", -800), lifecycle("task_started", -600)];
    assert_eq!(state(&[&next[..], &asked].concat()), "working");
}

#[test]
fn terminal_codex_errors_give_a_failed_row() {
    let error = json!({ "message": "Synthetic failure text", "codex_error_info": "other" });
    let failed = codex_event(10, json!({ "type": "task_complete", "error": error }));
    let events = [lifecycle("task_started", -100), question_call("q", "request_user_input_async", 1), failed];
    let row = row(&codex(&events), NOW + 10);
    let names = ["state", "lastOutcome", "failedAtMs", "completionAtMs", "questionPending"];
    assert_eq!(fields(&row, &names), json!(["idle", "failed", NOW + 10, 0, false]));
}

#[test]
fn the_last_codex_group_end_sets_failure_or_stop_while_active_work_and_later_ends_take_priority() {
    let root = json!({
        "id": ID, "provider": "codex", "nativeUnread": null, "lifecycleRunning": false, "latestLifecycleKind": "task_complete",
        "latestLifecycleAtMs": NOW - 100,
    });
    let child = json!({
        "id": "child", "provider": "codex", "parentThreadId": ID, "isSubagent": true, "threadSource": "subagent",
        "lifecycleRunning": false, "latestLifecycleKind": "failed", "latestLifecycleAtMs": NOW,
    });
    let row = |extra: Value| {
        let board = board(&json!([with(&root, extra), child]), NOW + 100);
        fields(&board.threads[0], &["state", "lastOutcome", "failedAtMs", "completionAtMs", "questionPending"])
    };
    assert_eq!(row(json!({})), json!(["idle", "failed", NOW, 0, false]));
    let question = json!({ "awaitingUserInput": true, "latestUserQuestionAtMs": NOW - 10 });
    assert_eq!(row(question)[4], true);
    let running = json!({
        "lifecycleRunning": true, "agentActivityAtMs": NOW + 50, "latestLifecycleKind": "task_started",
        "latestLifecycleAtMs": NOW + 50,
    });
    assert_eq!(row(running), json!(["working", "", 0, 0, false]));
    assert_eq!(row(json!({ "latestLifecycleAtMs": NOW + 100 })), json!(["idle", "", 0, NOW + 100, false]));
    let stopped = json!({ "latestLifecycleKind": "turn_aborted", "latestLifecycleAtMs": NOW + 100 });
    assert_eq!(row(stopped), json!(["idle", "stopped", 0, 0, false]));
}

#[test]
fn fresh_remote_permission_waits_are_waiting_and_stale_ones_are_unknown() {
    let thread = json!({
        "id": "claude-desktop-code:cse_example", "externalId": "cse_example", "provider": "claude-desktop-code",
        "source": "claude-remote-cache", "remoteObservedAtMs": NOW, "remoteEnvironmentKind": "anthropic_cloud",
        "remoteSessionStatus": "active", "remoteWorkerStatus": "requires_action", "nativeUnread": true,
    });
    let state = |now_ms| fields(&row(&thread, now_ms), &["state", "actionRequired"]);
    assert_eq!(state(NOW), json!(["waiting", true]));
    assert_eq!(state(NOW + 7 * HOUR), json!(["unknown", false]));
}

#[test]
fn a_row_title_is_limited_to_300_characters_and_keeps_whole_code_points() {
    let title = |title: &str| {
        row(&json!({ "id": ID, "provider": "codex", "title": title, "updatedAtMs": NOW }), NOW)
            .text(key::TITLE)
            .to_owned()
    };
    let long = title(&format!("{}😀{}", "a".repeat(298), "b".repeat(20_000)));
    assert_eq!((long.chars().count(), long.ends_with("😀…")), (300, true));
    assert_eq!(title(&"😀".repeat(300)), "😀".repeat(300));
    assert_eq!(title(""), "Untitled session");
}

#[test]
fn opencode_rows_are_list_only_with_opencode_outcomes_and_unread() {
    let thread = |id: &str, extra| {
        let fields = json!({
            "id": id, "externalId": id, "provider": "opencode", "providerLabel": "OpenCode", "source": "opencode-db", "title": id,
            "cwd": "/work/app", "createdAtMs": NOW - 60_000, "updatedAtMs": NOW - 1_000, "lifecycleRunning": false,
        });
        with(&fields, extra)
    };
    let ended = |id: &str, kind: &str, ago: i64, unread: Value, read: &str| {
        thread(
            id,
            json!({
                "latestLifecycleKind": kind, "latestLifecycleAtMs": NOW - ago, "latestTaskEndedAtMs": NOW - ago,
                "nativeUnread": unread, "readStatus": read,
            }),
        )
    };
    let running =
        json!({ "lifecycleRunning": true, "agentStartedAtMs": NOW - 30_000, "agentActivityAtMs": NOW - 2_000 });
    let board = board(
        &json!([
            ended("ses_done", "task_complete", 5_000, json!(true), "unread"),
            ended("ses_failed", "failed", 6_000, json!(false), "read"),
            ended("ses_stopped", "turn_aborted", 7_000, Value::Null, "unknown"),
            thread("ses_working", running),
        ]),
        NOW,
    );
    for row in &board.threads {
        let names = ["provider", "providerLabel", "canOpen", "appDeepLink"];
        assert_eq!(fields(row, &names), json!(["opencode", "OpenCode", false, ""]));
    }
    let names =
        ["state", "lastOutcome", "failedAtMs", "completionAtMs", "nativeUnread", "readStatus", "workingSinceMs"];
    for (id, wanted) in [
        ("ses_done", json!(["idle", "", 0, NOW - 5_000, true, "unread", 0])),
        ("ses_failed", json!(["idle", "failed", NOW - 6_000, 0, false, "read", 0])),
        ("ses_stopped", json!(["idle", "stopped", 0, 0, null, "unknown", 0])),
        ("ses_working", json!(["working", "", 0, 0, null, "unknown", NOW - 30_000])),
    ] {
        assert_eq!(fields(find(&board, id), &names), wanted, "{id}");
    }
}

#[test]
fn a_local_opencode_row_opens_in_a_new_kitty_window_only_with_kitty_and_opencode_on_the_path() {
    let machine = no_machine();
    let flags = |extra: Value, has_open_code_programs| {
        let thread = json!({
            "id": "ses_open", "externalId": "ses_open", "provider": "opencode", "source": "opencode-db", "title": "Open me",
            "cwd": "/work/app", "updatedAtMs": NOW - 1_000, "lifecycleRunning": false,
        });
        let options = BuildOptions { has_open_code_programs, ..options(&machine, NOW) };
        let threads = threads_of(&json!([with(&thread, extra)]));
        let board = build_switchboard_dashboard(&threads, vec![], &options, &mut RowState::default());
        fields(&board.threads[0], &["canOpen", "opensInKitty"])
    };
    assert_eq!(flags(json!({}), true), json!([true, true]));
    for extra in [
        json!({ "remote": true }),
        json!({ "archived": true }),
        json!({ "externalId": "nope" }),
        json!({ "externalId": format!("ses_{}", "a".repeat(65)) }),
        json!({ "cwd": "relative/dir" }),
        json!({ "cwd": "" }),
    ] {
        assert_eq!(flags(extra.clone(), true), json!([false, "absent"]), "{extra}");
    }
    assert_eq!(flags(json!({}), false), json!([false, "absent"]));
}

#[test]
fn rows_carry_the_surface_and_machine_fields_and_cli_rows_are_view_only() {
    let codex_id = |end: &str| format!("019de5f1-9dc2-7f82-9e2d-5f0d4a7d2f{end}");
    let codex = |end: &str, source: &str| {
        json!({
            "id": codex_id(end), "externalId": codex_id(end), "provider": "codex", "source": source, "title": source,
            "updatedAtMs": NOW - 1000,
        })
    };
    let desktop_id = format!("local_{}", codex_id("12"));
    let threads = json!([
        codex("11", "vscode"), codex("20", "cli"), codex("21", "exec"), codex("22", "Terminal"), codex("23", "tui"),
        { "id": "claude-desktop-code:desktop", "externalId": desktop_id, "provider": "claude-desktop-code",
          "source": "claude-desktop-code", "title": "Desktop" },
        { "id": "cli:abc", "externalId": "abc", "provider": "claude-desktop-code", "source": "claude-cli", "surface": "cli",
          "title": "CLI", "cliNoTranscript": true },
        { "id": "ses_one", "externalId": "ses_one", "provider": "opencode", "source": "opencode-db", "title": "OpenCode" },
    ]);
    let machine = Machine { machine_id: MACHINE.to_owned(), name: "homeLP".to_owned() };
    let build = |machine: &Machine| {
        build_switchboard_dashboard(&threads_of(&threads), vec![], &options(machine, NOW), &mut RowState::default())
    };
    let board = build(&machine);
    let of_title = |title: &str| board.threads.iter().find(|row| row.text(key::TITLE) == title).unwrap();
    let names = ["surface", "providerLabel", "canOpen", "appDeepLink"];
    for (title, wanted) in [
        ("vscode", json!(["app", "Codex", true, format!("codex://threads/{}", codex_id("11"))])),
        (
            "Desktop",
            json!(["app", "Claude Desktop Code", true, format!("claude://code/continue?session={desktop_id}")]),
        ),
        ("CLI", json!(["cli", "Claude Code CLI", false, ""])),
        ("OpenCode", json!(["app", "OpenCode", false, ""])),
        ("cli", json!(["cli", "Codex CLI", false, ""])),
        ("exec", json!(["cli", "Codex CLI", false, ""])),
        ("Terminal", json!(["cli", "Codex CLI", false, ""])),
        ("tui", json!(["cli", "Codex CLI", false, ""])),
    ] {
        assert_eq!(fields(of_title(title), &names), wanted, "{title}");
    }
    assert_eq!(fields(of_title("CLI"), &["state", "reason"]), json!(["idle", "The CLI session has no task yet."]));
    let names = ["machineId", "machineName", "remote", "globalId", "remoteCache"];
    for row in &board.threads {
        let global_id = format!("{MACHINE}:{}", row.text(key::ID));
        assert_eq!(fields(row, &names), json!([MACHINE, "homeLP", false, global_id, false]));
    }
    // Without a machine ID (no gateway or no certificate) the global ID is empty.
    let plain = build(&Machine { machine_id: String::new(), name: "homeLP".to_owned() });
    assert_eq!(fields(&plain.threads[0], &names[..4]), json!(["", "homeLP", false, ""]));
}

#[test]
fn the_opencode_bridge_sender_resolves_to_its_row_and_exports_both_message_keys() {
    const SESSION: &str = "ses_asbTestOpenCode01";
    const BRIDGE_ID: &str = "18284f68-b2c6-5cca-8fb7-12d5973743f9";
    let threads = |opencode: Value, claude: Value| {
        json!([
            with(&json!({ "id": SESSION, "externalId": SESSION, "provider": "opencode" }), opencode),
            with(&json!({ "id": "claude", "externalId": "local_claude", "provider": "claude-desktop-code" }), claude),
        ])
    };
    let resolve = |threads: &Value| {
        let rows = board(threads, NOW).threads;
        let threads: Vec<Thread> = threads.as_array().unwrap().iter().map(thread).collect();
        let (messages, keys) = resolve_session_messages(&threads, rows.iter().map(|row| row.text(key::ID)), NOW as f64);
        (serde_json::to_value(messages).unwrap(), keys)
    };
    let incoming = |from: &str| json!({ "incomingMessages": [{ "from": from, "atMs": NOW }] });
    let (messages, keys) = resolve(&threads(json!({}), incoming(BRIDGE_ID)));
    assert_eq!(messages, json!([{ "from": SESSION, "to": "claude", "atMs": NOW }]));
    assert_eq!(keys.keys_by_row.get(SESSION).unwrap(), [SESSION, BRIDGE_ID]);

    // The other way: the receiver of OpenCode, and a Claude CLI session ID.
    let cli_id = "00000000-0000-4000-8000-000000000001";
    let (messages, _) = resolve(&threads(incoming(cli_id), json!({ "cliSessionId": cli_id })));
    assert_eq!(messages, json!([{ "from": "claude", "to": SESSION, "atMs": NOW }]));
}

#[test]
fn a_claude_app_approval_grace_schedules_its_own_status_check() {
    let thread = json!({
        "id": format!("claude-desktop-code:{LOCAL_ID}"), "externalId": LOCAL_ID, "provider": "claude-desktop-code",
        "lifecycleRunning": true, "transcriptActivityAtMs": NOW, "agentActivityAtMs": NOW, "approvalCheckAtMs": NOW + 5000,
    });
    assert_eq!(next_check(&board(&json!([thread]), NOW)), 5001.0);
}

#[test]
fn an_open_claude_app_approval_gives_a_waiting_row_with_a_required_permission_action() {
    let thread = json!({
        "id": format!("claude-desktop-code:{LOCAL_ID}"), "externalId": LOCAL_ID, "provider": "claude-desktop-code",
        "lifecycleRunning": true, "awaitingPermission": true, "questionNonBlocking": false, "pendingToolAtMs": NOW - 20_000,
        "liveWaitingFor": "permission prompt",
    });
    let wanted = json!(["waiting", "Claude waits for your permission.", true]);
    assert_eq!(fields(&row(&thread, NOW), &["state", "reason", "actionRequired"]), wanted);
}

#[test]
fn usage_limit_outcomes_are_failed_ends_while_user_stops_take_priority() {
    for (provider, kind, limit) in [
        ("claude-desktop-code", "task_complete", json!({ "limitResetsAtMs": NOW + 60_000 })),
        ("codex", "failed", json!({ "limitStoppedAtMs": NOW })),
    ] {
        let thread = json!({
            "id": ID, "provider": provider, "lifecycleRunning": false, "latestLifecycleAtMs": NOW, "latestLifecycleKind": kind,
        });
        let end = with(&thread, limit);
        let names = ["lastOutcome", "failedAtMs", "completionAtMs"];
        for now_ms in [NOW, NOW + 60_000] {
            assert_eq!(fields(&row(&end, now_ms), &names), json!(["limit", NOW, 0]), "{provider}");
        }
        let stopped = json!({ "latestLifecycleKind": "turn_aborted", "limitResetsAtMs": NOW + 60_000 });
        assert_eq!(fields(&row(&with(&end, stopped), NOW), &names), json!(["stopped", 0, 0]), "{provider}");
    }
}

#[test]
fn a_local_row_with_a_chat_reader_carries_chat() {
    let cli_id = "11111111-1111-4111-8111-111111111111";
    let claude =
        |extra| with(&json!({ "provider": "claude-desktop-code", "updatedAtMs": NOW, "cliSessionId": cli_id }), extra);
    for (thread, chat) in [
        (claude(json!({ "id": "cli:1", "externalId": cli_id, "source": "claude-cli", "surface": "cli" })), json!(true)),
        (
            claude(json!({ "id": "1", "externalId": cli_id, "source": "claude-desktop-code", "surface": "cli" })),
            json!(true),
        ),
        (claude(json!({ "id": "2", "externalId": LOCAL_ID, "surface": "app" })), json!(true)),
        (
            claude(json!({ "id": "3", "externalId": cli_id, "source": "claude-cli", "cliSharedSource": true })),
            json!(true),
        ),
        // This Codex row has no rollout.
        (json!({ "id": ID, "externalId": ID, "provider": "codex", "surface": "app" }), json!("absent")),
    ] {
        let row = row(&thread, NOW);
        assert_eq!(fields(&row, &["chat"]), json!([chat]), "{thread}");
        assert_eq!(row.hidden.shared_cli, thread["cliSharedSource"] == true);
    }
}
