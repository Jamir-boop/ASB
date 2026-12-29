//! `test/switchboard.test.mjs`: what the tracker does with the rows. The rows are in `part_rows`; the server and the opens are in later parts, which call
//! the same methods.

use asb_engine::sounds::InputChange;

use super::*;

/// The IDs of the baseline board with some rows of one state.
fn plain_board(rows: &[Value]) -> Board {
    let base = json!({ "nativeUnread": null, "completionAtMs": 0, "updatedAtMs": NOW });
    board_of(0, &rows.iter().map(|row| with(&base, row)).collect::<Vec<_>>())
}

fn table(board: &Board, names: &[&str]) -> Value {
    board.threads.iter().map(|row| fields(row, names)).collect()
}

/// A Working Codex row that can have a question.
fn question_row(is_asking: bool) -> Row {
    let thread = json!({ "id": "question", "provider": "codex", "lifecycleRunning": true, "agentActivityAtMs": NOW,
        "awaitingUserInput": is_asking, "latestUserQuestionAtMs": NOW });
    built(&[thread], NOW).threads.remove(0)
}

#[test]
fn claude_child_work_gives_the_root_its_failed_attention_at_the_end_of_the_group() {
    let event = claude_event;
    run(async {
        let home = ClaudeHome::new(ID);
        let marks = Marks::memory();
        home.append_root(&[&[prompt(-10)][..], &launch(-9, "later"), &[event("result", -5, json!({}))]].concat());
        for (end, outcome, is_failed) in [
            (json!({ "terminal_reason": "interrupted" }), "stopped", false),
            (json!({ "is_error": true }), "failed", true),
        ] {
            home.append_child("later", &[thinking(280)]);
            assert_eq!(fields(&home.scan(&marks, NOW + 280).await.1, &["state"]), json!(["working"]), "{outcome}");
            home.append_child("later", &[event("result", 300, end)]);
            let (_, ended) = home.scan(&marks, NOW + 10_301).await;
            assert_eq!(
                fields(&ended, &["state", "completionAtMs", "lastOutcome", "pending", "failedAttention"]),
                json!(["idle", 0, outcome, is_failed, is_failed])
            );
            marks.read(ended.text(key::ID)).await;
        }
    });
}

#[test]
fn a_working_row_hides_stored_unread_marks_keeps_them_for_later_and_shows_only_question_attention() {
    run(async {
        let marks = Marks::memory();
        let board = |state: &str, is_asking: bool| {
            let completed_at = if state == "idle" { NOW } else { 0 };
            let mut board = board_of(
                0,
                &[
                    json!({ "id": "retained", "state": state, "nativeUnread": null, "completionAtMs": completed_at }),
                    json!({ "id": "native", "state": state, "nativeUnread": true }),
                    json!({ "id": "manual", "state": state, "nativeUnread": false }),
                ],
            );
            board.threads.push(question_row(is_asking));
            board
        };
        let mut first = marks.scan_board(board("working", false)).await;
        marks.persistent(true, &mut first).await;
        marks.scan_board(board("idle", false)).await;
        marks.unread("manual").await;
        let working = marks.scan_board(board("working", true)).await;
        assert_eq!(
            table(&working, &["id", "state", "unread", "pending", "pendingSource"]),
            json!([
                ["retained", "working", false, false, ""],
                ["native", "working", false, false, ""],
                ["manual", "working", false, false, ""],
                ["question", "working", false, true, "user-question"]
            ])
        );
        let mut stored = table(&working, &["retainedUnreadSource", "nativeAttention", "manualUnread"]);
        stored.as_array_mut().unwrap().truncate(3);
        assert_eq!(
            stored,
            json!([["observed-completion", false, false], ["native-unread", true, false], ["", false, true]])
        );
        let idle = marks.scan_board(board("idle", false)).await;
        let mut shown = table(&idle, &["unread", "pending", "pendingSource"]);
        shown.as_array_mut().unwrap().truncate(3);
        assert_eq!(
            shown,
            json!([[true, true, "observed-completion"], [true, true, "native-unread"], [true, true, "manual-unread"]])
        );
    });
}

fn claude_event(kind: &str, offset: i64, extra: Value) -> Value {
    with(&json!({ "type": kind, "timestamp": iso(NOW + offset) }), &extra)
}

fn message(kind: &str, offset: i64, content: Value) -> Value {
    claude_event(kind, offset, json!({ "message": { "content": content } }))
}

pub(super) fn prompt(offset: i64) -> Value {
    message("user", offset, json!("Start the synthetic task."))
}

pub(super) fn result(offset: i64) -> Value {
    claude_event("result", offset, json!({}))
}

pub(super) fn thinking(offset: i64) -> Value {
    message("assistant", offset, json!([{ "type": "thinking" }]))
}

fn tool_use(offset: i64, id: &str, name: &str) -> Value {
    message("assistant", offset, json!([{ "type": "tool_use", "id": id, "name": name }]))
}

fn tool_result(offset: i64, id: &str) -> Value {
    message("user", offset, json!([{ "type": "tool_result", "tool_use_id": id }]))
}

pub(super) fn launch(offset: i64, agent_id: &str) -> [Value; 2] {
    let launched = json!({ "toolUseResult": { "isAsync": true, "status": "async_launched", "agentId": agent_id } });
    [tool_use(offset, agent_id, "Agent"), with(&tool_result(offset + 1, agent_id), &launched)]
}

#[test]
fn a_pending_claude_ask_user_question_gives_question_attention_and_working_only_while_a_linked_child_works() {
    run(async {
        let home = ClaudeHome::new(ID);
        let marks = Marks::memory();
        marks.persistent_only(false).await;
        let scan = async |records: &[Value]| {
            home.append_root(records);
            home.scan(&marks, NOW).await
        };
        let attention = ["state", "questionPending", "questionAttention", "unread", "pending", "pendingSource"];
        let start = [&[prompt(-10_000)][..], &launch(-9_000, "linked"), &[tool_use(-5_000, "ask", "AskUserQuestion")]];
        let (thread, blocking) = scan(&start.concat()).await;
        assert_eq!(fields(&blocking, &attention), json!(["waiting", true, true, false, true, "user-question"]));
        assert!(thread.awaiting_permission && thread.awaiting_user_input);
        assert_eq!(thread.latest_user_question_at_ms, (NOW - 5_000) as f64);
        home.append_child("linked", &[thinking(-4_000)]);
        let (thread, non_blocking) = scan(&[]).await;
        assert_eq!(fields(&non_blocking, &attention), json!(["working", true, true, false, true, "user-question"]));
        assert!(thread.awaiting_permission);
        let (_, permission) = scan(&[tool_use(-3_000, "permission", "request_permission")]).await;
        let action = ["state", "actionRequired", "pending"];
        assert_eq!(fields(&permission, &action), json!(["waiting", true, true]));
        marks.read(permission.text(key::ID)).await;
        let (_, read) = scan(&[]).await;
        assert_eq!(
            fields(&read, &["state", "questionAttention", "actionRequired", "actionAttention", "pending"]),
            json!(["waiting", false, true, false, false])
        );
        let (_, plan) = scan(&[tool_result(-2_800, "permission"), tool_use(-2_500, "plan", "ExitPlanMode")]).await;
        assert_eq!(fields(&plan, &action), json!(["waiting", true, true]));
        let (thread, answered) = scan(&[tool_result(-2_000, "plan"), tool_result(-1_000, "ask")]).await;
        assert_eq!(fields(&answered, &attention), json!(["working", false, false, false, false, ""]));
        assert!(!thread.awaiting_user_input);
    });
}

#[test]
fn an_asynchronous_question_of_a_codex_group_gives_question_attention_while_the_group_works() {
    run(async {
        let root = json!({ "id": ID, "provider": "codex", "lifecycleRunning": true, "agentStartedAtMs": NOW - 100,
            "agentActivityAtMs": NOW, "latestLifecycleAtMs": NOW - 100, "latestLifecycleKind": "task_started",
            "nativeUnread": false, "readStatus": "read" });
        let child = json!({ "id": "child", "provider": "codex", "isSubagent": true, "parentThreadId": ID,
            "lifecycleRunning": true, "agentStartedAtMs": NOW - 20, "agentActivityAtMs": NOW - 10,
            "latestLifecycleAtMs": NOW - 20, "latestLifecycleKind": "task_started", "nativeUnread": true });
        let question = |is_blocking: bool| {
            json!({ "awaitingUserInput": true, "userQuestionBlocking": is_blocking,
                "latestUserQuestionAtMs": NOW - 10, "latestBlockingQuestionAtMs": NOW - 10 })
        };
        let idle = json!({ "lifecycleRunning": false, "latestLifecycleAtMs": NOW - 30, "latestLifecycleKind": "task_complete" });
        let idle_root = with(&root, &idle);
        let cases = [
            ([with(&root, &question(false)), child.clone()], "working"),
            ([idle_root.clone(), with(&child, &question(true))], "waiting"),
            ([idle_root, with(&child, &question(false))], "working"),
        ];
        for (threads, state) in cases {
            let board = Marks::memory().scan_board(built(&threads, NOW)).await;
            assert_eq!(
                fields(&board.threads[0], &["state", "pendingSource", "completionAtMs"]),
                json!([state, "user-question", 0])
            );
        }
    });
}

#[test]
fn pending_observes_complete_scans_preserves_native_truth_and_persists_completion_acknowledgments() {
    run(async {
        let folder = temp();
        let file = at(&folder, "asb/pending.json");
        let marks = Marks::at(&file);
        let first = marks
            .scan_board(plain_board(&[
                json!({ "id": "old", "state": "idle", "completionAtMs": 100 }),
                json!({ "id": "hidden", "state": "working" }),
                json!({ "id": "native-working", "state": "working", "nativeUnread": true }),
                json!({ "id": "native-unread", "state": "idle", "nativeUnread": true }),
                json!({ "id": "native-read", "state": "idle", "nativeUnread": false }),
                json!({ "id": "waiting", "state": "waiting" }),
                json!({ "id": "unknown", "state": "unknown", "nativeUnread": true }),
            ]))
            .await;
        assert_eq!(
            table(&first, &["id", "state", "pending", "unread", "nativeAttention", "pendingSource"]),
            json!([
                ["old", "idle", false, false, false, ""],
                ["hidden", "working", false, false, false, ""],
                ["native-working", "working", false, false, true, ""],
                ["native-unread", "idle", true, true, true, "native-unread"],
                ["native-read", "idle", false, false, false, ""],
                ["waiting", "waiting", true, false, false, "user-action"],
                ["unknown", "unknown", true, true, true, "native-unread"]
            ])
        );
        let done = || plain_board(&[json!({ "id": "hidden", "state": "idle", "completionAtMs": 200 })]);
        let completed = marks.scan_board(done()).await;
        assert_eq!(table(&completed, &["pendingSource", "unread"]), json!([["observed-completion", true]]));
        let restarted = Marks::at(&file);
        assert_eq!(table(&restarted.scan_board(done()).await, &["pending"]), json!([[true]]));
        restarted.read("hidden").await;
        assert_eq!(table(&Marks::at(&file).scan_board(done()).await, &["pending"]), json!([[false]]));
        // A record has no field that holds its default (0 or the empty string), except the five that ASB 1.10.0 needs or that have no default.
        let saved = parse(&file);
        let names = saved["records"]["hidden"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(sorted(names), ["ack", "lastSeen", "pending", "seen", "working"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        marks.scan_board(plain_board(&[json!({ "id": "aborted", "state": "working" })])).await;
        let aborted = marks.scan_board(plain_board(&[json!({ "id": "aborted", "state": "idle" })])).await;
        assert_eq!(table(&aborted, &["pending"]), json!([[false]]));
        let working = [json!({ "id": "archive", "state": "working" }), json!({ "id": "stale", "state": "working" })];
        marks.scan_board(plain_board(&working)).await;
        marks.scan_board(plain_board(&[json!({ "id": "stale", "state": "unknown" })])).await;
        let archived =
            json!({ "id": "archive", "state": "idle", "archived": true, "nativeUnread": true, "completionAtMs": 300 });
        let stale = json!({ "id": "stale", "state": "idle", "completionAtMs": 300 });
        let excluded = marks.scan_board(plain_board(&[archived, stale])).await;
        assert_eq!(
            table(&excluded, &["pending", "unread", "pendingSource"]),
            json!([[true, true, "native-unread"], [false, false, ""]])
        );
    });
}

/// The text of a file with its inode and time: a new write changes them.
fn file_state(file: &str) -> (String, std::time::SystemTime, u64) {
    let metadata = fs::metadata(file).unwrap();
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let inode = 0;
    (fs::read_to_string(file).unwrap(), metadata.modified().unwrap(), inode)
}

#[test]
fn working_activity_does_not_rewrite_pending_state_and_legacy_working_timestamps_still_track_completion() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let board = |state: &str, at_ms: i64| {
            let completed_at = if state == "idle" { at_ms } else { 0 };
            plain_board(&[json!({ "id": ID, "state": state, "updatedAtMs": at_ms, "completionAtMs": completed_at })])
        };
        let is_done = |board: &Board| fields(&board.threads[0], &["completionAttention"]) == json!([true]);
        marks.scan_board(board("working", NOW)).await;
        let before = file_state(&file);
        marks.scan_board(board("working", NOW + 2_000)).await;
        marks.scan_board(board("working", NOW + 4_000)).await;
        assert_eq!(file_state(&file), before);
        assert_eq!(parse(&file)["records"][ID]["working"], 1);
        assert!(is_done(&marks.scan_board(board("idle", NOW + 6_000)).await));
        let legacy_file = at(&folder, "legacy.json");
        let records = json!({ ID: { "seen": 0, "working": NOW, "pending": 0, "ack": 0 } });
        fs::write(&legacy_file, js::stringify(&json!({ "version": 1, "records": records }))).unwrap();
        let legacy = Marks::at(&legacy_file);
        assert!(is_done(&legacy.scan_board(board("idle", NOW + 6_000)).await));
        legacy.read(ID).await;
        assert!(!is_done(&Marks::at(&legacy_file).scan_board(board("idle", NOW + 6_000)).await));
    });
}

#[test]
fn persistent_unread_retains_native_and_observed_completion_dots_with_their_sources_through_restart_but_no_question_mark()
 {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        marks.persistent_only(false).await;
        let board = |is_native: bool, is_asking: bool, is_done: bool| {
            let status = if is_native { "unread" } else { "read" };
            let (state, completed_at) = if is_done { ("idle", NOW) } else { ("working", 0) };
            let native = json!({ "id": "native", "state": "working", "nativeUnread": is_native, "readStatus": status });
            let completion =
                json!({ "id": "completion", "state": state, "nativeUnread": false, "completionAtMs": completed_at });
            let mut board = board_of(0, &[native, completion]);
            board.threads.push(question_row(is_asking));
            board
        };
        let mut existing = marks.scan_board(board(true, true, false)).await;
        assert_eq!(existing.persistent_unread, Some(false));
        marks.pin("native", true).await.unwrap();
        marks.persistent(true, &mut existing).await;
        let completed = marks.scan_board(board(true, true, true)).await;
        let names = ["retainedUnreadSource", "retainedUnread", "manualUnread", "questionAttention"];
        assert_eq!(
            table(&completed, &names),
            json!([
                ["native-unread", true, false, false],
                ["observed-completion", true, false, false],
                ["", false, false, true]
            ])
        );
        assert_eq!(
            table(&completed, &["state", "unread", "pending", "pendingSource"]),
            json!([
                ["working", false, false, ""],
                ["idle", true, true, "observed-completion"],
                ["working", false, true, "user-question"]
            ])
        );
        let cleared = marks.scan_board(board(false, false, true)).await;
        assert_eq!(
            table(&cleared, &["unread", "pending", "retainedUnread"]),
            json!([[false, false, true], [true, true, true], [false, false, false]])
        );
        assert_eq!(fields(&cleared.threads[0], &["nativeUnread", "nativeAttention"]), json!([false, false]));
        assert_eq!(fields(&cleared.threads[2], &["questionAttention"]), json!([false]));
        let restarted = Marks::at(&file);
        let mut restored = restarted.scan_board(board(false, false, true)).await;
        assert_eq!(restored.persistent_unread, Some(true));
        assert_eq!(pins_of(&restored), ["native"]);
        assert_eq!(table(&restored, &["retainedUnread"]), json!([[true], [true], [false]]));
        let before = file_state(&file);
        for _ in 0..2 {
            restarted.scan_board(board(false, false, true)).await;
        }
        assert_eq!(file_state(&file), before);
        restarted.persistent(false, &mut restored).await;
        assert_eq!(table(&restored, &["retainedUnread"]), json!([[true], [true], [false]]));
        assert_eq!(Marks::at(&file).scan_board(board(false, false, true)).await.persistent_unread, Some(false));
    });
}

#[test]
fn persistent_native_attention_keeps_its_source_through_a_question_and_promotes_completion_without_relatching() {
    run(async {
        let marks = Marks::memory();
        let board = |extra: Value| {
            let base = json!({ "id": ID, "provider": "codex", "nativeUnread": true, "lifecycleRunning": true,
                "agentActivityAtMs": NOW, "awaitingUserInput": false, "latestUserQuestionAtMs": 0,
                "latestAgentFinalAtMs": 0 });
            built(&[with(&base, &extra)], NOW + 10)
        };
        let scan = async |extra: Value| marks.scan_board(board(extra)).await.threads.remove(0);
        let question = || json!({ "awaitingUserInput": true, "latestUserQuestionAtMs": NOW + 1 });
        let completion = |is_running: bool| json!({ "latestAgentFinalAtMs": NOW + 2, "lifecycleRunning": is_running });
        let mut first = marks.scan_board(board(json!({}))).await;
        marks.persistent(true, &mut first).await;
        assert_eq!(table(&first, &["retainedUnreadSource"]), json!([["native-unread"]]));
        assert_eq!(
            fields(&scan(question()).await, &["retainedUnreadSource", "questionAttention", "pendingSource"]),
            json!(["native-unread", true, "user-question"])
        );
        assert_eq!(
            fields(&scan(json!({})).await, &["state", "pending", "unread", "retainedUnreadSource"]),
            json!(["working", false, false, "native-unread"])
        );
        marks.read(ID).await;
        assert_eq!(fields(&scan(question()).await, &["unread", "pending"]), json!([false, false]));
        scan(json!({ "nativeUnread": false })).await;
        assert_eq!(fields(&scan(json!({})).await, &["retainedUnreadSource"]), json!(["native-unread"]));
        assert_eq!(fields(&scan(completion(false)).await, &["retainedUnreadSource"]), json!(["observed-completion"]));
        assert_eq!(fields(&scan(completion(true)).await, &["pending"]), json!([false]));
        assert_eq!(fields(&scan(completion(false)).await, &["pending"]), json!([true]));
    });
}

#[test]
fn read_clears_persistent_attention_without_changing_execution_and_only_new_source_events_add_it_again() {
    run(async {
        let marks = Marks::memory();
        let board = |is_native: bool, completion: i64, question_at: i64| {
            let thread = |id: &str, updated_at: i64, extra: Value| {
                with(
                    &json!({ "id": id, "provider": "codex", "nativeUnread": false, "lifecycleRunning": true,
                        "agentActivityAtMs": NOW, "updatedAtMs": updated_at }),
                    &extra,
                )
            };
            let native = json!({ "nativeUnread": is_native, "latestAgentFinalAtMs": completion });
            let question = json!({ "awaitingUserInput": true, "latestUserQuestionAtMs": question_at,
                "userQuestionBlocking": true, "latestBlockingQuestionAtMs": question_at });
            let done = json!({ "lifecycleRunning": completion == 0, "latestAgentFinalAtMs": completion });
            // The row times keep this order in the list.
            let threads = [
                thread("native", NOW - 1, native),
                thread("question", NOW - 2, question),
                thread("completion", NOW - 3, done),
            ];
            built(&threads, NOW + 10)
        };
        let mut existing = marks.scan_board(board(true, 0, NOW)).await;
        marks.persistent(true, &mut existing).await;
        marks.scan_board(board(true, NOW + 1, NOW)).await;
        for id in ["native", "question", "completion"] {
            marks.read(id).await;
        }
        let read = marks.scan_board(board(true, NOW + 1, NOW)).await;
        assert_eq!(
            table(&read, &["state", "unread", "retainedUnread", "questionAttention"]),
            json!([["working", false, false, false], ["waiting", false, false, false], ["idle", false, false, false]])
        );
        assert_eq!(fields(&read.threads[0], &["nativeUnread"]), json!([true]));
        assert_eq!(fields(&read.threads[1], &["questionPending"]), json!([true]));
        marks.scan_board(board(false, NOW + 1, NOW)).await;
        let native = marks.scan_board(board(true, NOW + 1, NOW)).await;
        assert_eq!(fields(&native.threads[0], &["retainedUnreadSource"]), json!(["native-unread"]));
        let question = marks.scan_board(board(true, NOW + 1, NOW + 2)).await;
        assert_eq!(fields(&question.threads[1], &["retainedUnreadSource", "questionAttention"]), json!(["", true]));
        marks.read("native").await;
        let later = marks.scan_board(board(true, NOW + 3, NOW + 2)).await;
        assert_eq!(fields(&later.threads[0], &["retainedUnread"]), json!([true]));
        marks.read("completion").await;
        marks.scan_board(board(true, 0, NOW + 2)).await;
        let last = marks.scan_board(board(true, NOW + 4, NOW + 2)).await;
        assert_eq!(fields(&last.threads[2], &["retainedUnreadSource"]), json!(["observed-completion"]));
    });
}

#[test]
fn persistent_unread_keeps_no_mark_after_a_claude_question_resolves_and_old_question_marks_load_as_none() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let claude_id = "claude-desktop-code:local_question";
        let old = json!({ "seen": NOW, "working": 0, "pending": 0, "ack": 0, "retained": "user-question" });
        fs::write(&file, js::stringify(&json!({ "version": 1, "records": { "old": old } }))).unwrap();
        let marks = Marks::at(&file);
        let scan = async |is_asking: bool| {
            let at_ms = if is_asking { NOW } else { 0 };
            let claude = json!({ "id": claude_id, "provider": "claude-desktop-code", "nativeUnread": false,
                "lifecycleRunning": is_asking, "agentActivityAtMs": NOW, "awaitingUserInput": is_asking,
                "latestUserQuestionAtMs": at_ms, "userQuestionBlocking": is_asking, "latestBlockingQuestionAtMs": at_ms });
            let old = json!({ "id": "old", "provider": "codex", "nativeUnread": false, "lifecycleRunning": true,
                "agentActivityAtMs": NOW });
            marks.scan_board(built(&[claude, old], NOW + 10)).await
        };
        let asked = scan(true).await;
        assert_eq!(
            fields(
                find(&asked, claude_id),
                &["state", "questionAttention", "pending", "pendingSource", "retainedUnreadSource"]
            ),
            json!(["waiting", true, true, "user-question", ""])
        );
        let answered = scan(false).await;
        assert_eq!(answered.persistent_unread, Some(true));
        let nothing = json!([false, false, false, ""]);
        assert_eq!(
            table(&answered, &["unread", "pending", "retainedUnread", "retainedUnreadSource"]),
            json!([nothing, nothing])
        );
    });
}

/// A successful open calls `acknowledge` when Persistent unread is off.
async fn open(marks: &Marks) {
    if !marks.has_persistent_unread() {
        marks.read(ID).await;
    }
}

/// The tracker half: the routes call the same methods.
#[test]
fn unread_settings_seed_cached_dots_preserve_them_on_open_and_restore_open_acknowledgments_when_disabled() {
    run(async {
        let marks = Marks::memory();
        marks.persistent_only(false).await;
        let board =
            |is_native: bool| board_of(0, &[json!({ "id": ID, "state": "unknown", "nativeUnread": is_native })]);
        let mut cached = marks.scan_board(board(true)).await;
        assert_eq!(table(&cached, &["unread"]), json!([[true]]));
        marks.persistent(true, &mut cached).await;
        assert_eq!(table(&cached, &["retainedUnread"]), json!([[true]]));
        open(&marks).await;
        assert_eq!(table(&marks.scan_board(board(false)).await, &["unread", "nativeUnread"]), json!([[true, false]]));
        marks.read(ID).await;
        let read = marks.scan_board(board(false)).await;
        assert_eq!(table(&read, &["unread", "state"]), json!([[false, "unknown"]]));
        marks.unread(ID).await;
        open(&marks).await;
        let mut manual = marks.scan_board(board(false)).await;
        assert_eq!(table(&manual, &["manualUnread"]), json!([[true]]));
        marks.persistent(false, &mut manual).await;
        assert_eq!(table(&manual, &["unread"]), json!([[true]]));
        open(&marks).await;
        assert_eq!(table(&marks.scan_board(board(false)).await, &["unread"]), json!([[false]]));
    });
}

/// The tracker half of "only successful stored-session opens" and of "manual unread has one stored-session action".
#[test]
fn manual_unread_persists_over_native_reads_and_clears_only_with_a_read() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        marks.persistent_only(false).await;
        let board = || {
            board_of(
                0,
                &[
                    json!({ "id": ID, "provider": "codex", "state": "idle", "nativeUnread": false }),
                    json!({ "id": "working", "state": "working", "nativeUnread": false }),
                    json!({ "id": "unknown", "state": "unknown", "nativeUnread": null }),
                ],
            )
        };
        marks.scan_board(board()).await;
        marks.unread(ID).await;
        let first = marks.scan_board(board()).await;
        assert_eq!(
            fields(&first.threads[0], &["pendingSource", "nativeUnread", "unread"]),
            json!(["manual-unread", false, true])
        );
        marks.unread("working").await;
        marks.unread("unknown").await;
        assert_eq!(
            table(&marks.scan_board(board()).await, &["state", "pending", "unread"]),
            json!([["idle", true, true], ["working", false, false], ["unknown", true, true]])
        );
        let restarted = Marks::at(&file).scan_board(board()).await;
        assert_eq!(table(&restarted, &["manualUnread"]), json!([[true], [true], [true]]));
        marks.read(ID).await;
        assert_eq!(fields(&marks.scan_board(board()).await.threads[0], &["unread"]), json!([false]));
        let read = Marks::at(&file).scan_board(board()).await;
        assert_eq!(fields(&read.threads[0], &["manualUnread"]), json!([false]));
        assert!(!fs::read_to_string(&file).unwrap().contains("provider"));
    });
}

/// The tracker half: the routes check the bodies.
#[test]
fn pins_persist_independently_use_the_full_order_and_reject_actions_on_other_rows() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let board = || {
            let row =
                |id: &&str| json!({ "id": id, "state": "idle", "nativeUnread": false, "pinned": *id == "native-pin" });
            board_of(0, &["a", "hidden", "b", "read", "native-pin"].iter().map(row).collect::<Vec<_>>())
        };
        let first = marks.scan_board(board()).await;
        assert!(first.threads.iter().all(|row| !row.flag(key::PINNED)));
        for id in ["a", "hidden", "b"] {
            marks.pin(id, true).await.unwrap();
        }
        assert_eq!(pins_of(&marks.scan_board(board()).await), ["a", "hidden", "b"]);
        assert_eq!(marks.move_pin("a", PinMove::After("b")).await.unwrap(), ["hidden", "b", "a"]);
        assert_eq!(marks.move_pin("a", PinMove::Up).await.unwrap(), ["hidden", "a", "b"]);
        assert_eq!(marks.pin("hidden", false).await.unwrap(), ["a", "b"]);
        let restarted = Marks::at(&file).scan_board(board()).await;
        assert_eq!(pins_of(&restarted), ["a", "b"]);
        let pinned: Value = restarted
            .threads
            .iter()
            .filter(|row| row.flag(key::PINNED))
            .map(|row| fields(row, &["id", "pinIndex"]))
            .collect();
        assert_eq!(pinned, json!([["a", 0], ["b", 1]]));
        for (id, place) in [("a", PinMove::Before("read")), ("read", PinMove::Up)] {
            assert_eq!(marks.move_pin(id, place).await.unwrap_err().status_code, 400, "{id}");
        }
        assert_eq!(pins_of(&marks.scan_board(board()).await), ["a", "b"]);
    });
}

/// The tracker half: a successful open acknowledges the row.
#[test]
fn opens_acknowledge_question_and_native_attention_without_changing_execution_also_after_a_restart() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let accepted = json!({ "type": "response_item", "payload": { "type": "function_call_output", "call_id": "attention",
            "output": r#"{"accepted":true}"# } });
        let mut events =
            vec![codex_question("request_user_input_async", "attention"), accepted, codex_event("task_started", 1)];
        let board = |is_native: bool, completion: i64| {
            let mut thread = with(&codex(&events), &json!({ "nativeUnread": is_native }));
            thread["latestAgentFinalAtMs"] = json!(completion);
            built(&[thread], NOW + 2)
        };
        let marks = Marks::at(&file);
        marks.persistent_only(false).await;
        let scan = async |is_native, completion| marks.scan_board(board(is_native, completion)).await.threads.remove(0);
        let names = ["state", "questionPending", "questionAttention", "nativeUnread", "nativeAttention"];
        assert_eq!(fields(&scan(true, 0).await, &names), json!(["working", true, true, true, true]));
        marks.read(ID).await;
        let read = scan(true, 0).await;
        assert_eq!(fields(&read, &names), json!(["working", true, false, true, false]));
        assert_eq!(fields(&read, &["unread", "pending"]), json!([false, false]));
        assert!(!js::stringify(&json!(read)).contains("latestUserQuestionAtMs"));
        let restarted = Marks::at(&file).scan_board(board(true, 0)).await;
        assert_eq!(fields(&restarted.threads[0], &["questionAttention", "nativeAttention"]), json!([false, false]));
        scan(false, 0).await;
        assert_eq!(fields(&scan(true, 0).await, &["nativeAttention"]), json!([true]));
        marks.read(ID).await;
        assert_eq!(fields(&scan(true, NOW + 3).await, &["nativeAttention"]), json!([true]));

        let sync = with(&codex(&[codex_question("request_user_input", "sync-ack")]), &json!({ "id": "sync" }));
        let sync_marks = Marks::memory();
        let mut sync_board = sync_marks.scan_board(built(&[sync], NOW)).await;
        sync_marks.read("sync").await;
        sync_marks.apply(&mut sync_board.threads[0], NOW as f64);
        assert_eq!(table(&sync_board, &["state", "questionAttention"]), json!([["waiting", false]]));

        let completion_marks = Marks::memory();
        completion_marks.scan_board(built(&[codex(&events)], NOW + 2)).await;
        completion_marks.read(ID).await;
        events.push(codex_event("task_complete", 4));
        let completed = completion_marks.scan_board(built(&[codex(&events)], NOW + 5)).await;
        assert_eq!(
            table(&completed, &["questionPending", "questionAttention", "state", "completionAttention", "unread"]),
            json!([[true, false, "idle", true, true]])
        );
    });
}

#[test]
fn observed_failed_attention_follows_native_read_truth_acknowledgment_and_persistent_unread() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let extra = |state: &str, native_unread: Value, at_ms: i64| {
            let (failed_at, outcome) = if state == "idle" { (at_ms, "failed") } else { (0, "") };
            json!({ "nativeUnread": native_unread, "failedAtMs": failed_at, "lastOutcome": outcome })
        };
        let scan = async |marks: &Marks, state: &str, native_unread: Value, at_ms: i64| {
            marks.scan(state, extra(state, native_unread, at_ms)).await
        };
        let marks = Marks::at(&file);
        scan(&marks, "working", json!(null), NOW).await;
        let failed = scan(&marks, "idle", json!(null), NOW).await;
        assert_eq!(
            fields(&failed, &["failedAttention", "completionAttention", "pendingSource"]),
            json!([true, false, "observed-failure"])
        );
        let restart = Marks::at(&file);
        assert_eq!(fields(&scan(&restart, "idle", json!(null), NOW).await, &["failedAttention"]), json!([true]));
        restart.persistent(true, &mut Board { threads: vec![failed], ..Board::default() }).await;
        assert_eq!(
            fields(&scan(&restart, "working", json!(null), NOW).await, &["retainedUnreadSource", "unread", "pending"]),
            json!(["observed-failure", false, false])
        );
        assert_eq!(fields(&scan(&restart, "idle", json!(null), NOW + 1).await, &["failedAttention"]), json!([true]));
        restart.read(ID).await;
        assert_eq!(fields(&scan(&restart, "idle", json!(null), NOW + 1).await, &["pending"]), json!([false]));
        let saved = fs::read_to_string(&file).unwrap();
        assert!(["title", "message", "rollout"].iter().all(|text| !saved.contains(text)));
        for native_unread in [true, false] {
            let native = Marks::memory();
            native.persistent_only(false).await;
            scan(&native, "working", json!(native_unread), NOW).await;
            let row = scan(&native, "idle", json!(native_unread), NOW).await;
            assert_eq!(fields(&row, &["failedAttention", "pending"]), json!([false, native_unread]));
        }
    });
}

#[test]
fn a_codex_group_that_the_user_stopped_gives_no_attention_at_its_first_scan() {
    run(async {
        let child_id = ID.replace("4000", "4001");
        let root = json!({ "id": ID, "provider": "codex", "nativeUnread": null, "lifecycleRunning": false,
            "latestLifecycleKind": "turn_aborted", "latestLifecycleAtMs": NOW + 100 });
        let child = json!({ "id": child_id, "provider": "codex", "parentThreadId": ID, "isSubagent": true,
            "threadSource": "subagent", "lifecycleRunning": false, "latestLifecycleKind": "failed",
            "latestLifecycleAtMs": NOW });
        let stopped = Marks::memory().scan_board(built(&[root, child], NOW + 100)).await;
        assert_eq!(
            table(&stopped, &["state", "lastOutcome", "completionAtMs", "failedAtMs", "unread", "pending"]),
            json!([["idle", "stopped", 0, 0, false, false]])
        );
    });
}

#[test]
fn fresh_remote_permission_waits_stay_waiting_after_read_a_new_wait_is_unread_again_and_stale_waits_give_unknown() {
    run(async {
        let thread = json!({ "id": "claude-desktop-code:cse_example", "externalId": "cse_example",
            "provider": "claude-desktop-code", "source": "claude-remote-cache", "remoteObservedAtMs": NOW,
            "remoteEnvironmentKind": "anthropic_cloud", "remoteSessionStatus": "active",
            "remoteWorkerStatus": "requires_action", "nativeUnread": true });
        let marks = Marks::memory();
        let scan = async |extra: Value, now_ms: i64| {
            marks.scan_board(built(&[with(&thread, &extra)], now_ms)).await.threads.remove(0)
        };
        let waiting = scan(json!({}), NOW).await;
        assert_eq!(fields(&waiting, &["state", "actionRequired", "pending"]), json!(["waiting", true, true]));
        marks.read(waiting.text(key::ID)).await;
        assert_eq!(
            fields(&scan(json!({}), NOW).await, &["state", "unread", "actionRequired", "actionAttention", "pending"]),
            json!(["waiting", false, true, false, false])
        );
        let idle = scan(json!({ "remoteWorkerStatus": "idle" }), NOW).await;
        assert_eq!(fields(&idle, &["pending"]), json!([false]));
        assert_eq!(fields(&scan(json!({}), NOW).await, &["actionAttention"]), json!([true]));
        assert_eq!(
            fields(&scan(json!({}), NOW + 7 * HOUR).await, &["state", "actionRequired", "pending"]),
            json!(["unknown", false, false])
        );
    });
}

#[test]
fn read_moves_a_required_action_down_it_stays_waiting_with_its_mark_until_a_new_wait() {
    run(async {
        let marks = Marks::memory();
        let base = json!({ "id": "claude-desktop-code:local_action", "externalId": "local_action",
            "provider": "claude-desktop-code", "lifecycleRunning": true, "awaitingPermission": true,
            "liveWaitingFor": "permission prompt", "pendingToolAtMs": NOW - 20_000, "agentActivityAtMs": NOW - 20_000,
            "latestTaskStartedAtMs": NOW - 30_000 });
        let other = json!({ "id": "claude-desktop-code:local_other", "externalId": "local_other",
            "provider": "claude-desktop-code", "lifecycleRunning": false, "latestLifecycleKind": "task_complete",
            "latestLifecycleAtMs": NOW - 40_000, "nativeUnread": false });
        let id = "claude-desktop-code:local_action";
        let scan = async |extra: Value| {
            let board = marks.scan_board(built(&[with(&base, &extra), other.clone()], NOW)).await;
            find(&board, id).clone()
        };
        let view = |row: &Row| {
            let shown = ["state", "actionRequired", "actionAttention", "pending", "pendingSource"];
            (fields(row, &shown), sounds_of(row))
        };
        let asks = || (json!(["waiting", true, true, true, "user-action"]), vec![Sound::Input(InputChange::Approval)]);
        let quiet = || (json!(["waiting", true, false, false, ""]), vec![]);
        assert_eq!(view(&scan(json!({})).await), asks());
        // An unread required action keeps its record.
        marks.scan_board(board_of(NOW + 40 * DAY, &[])).await;
        assert!(marks.ids().contains(&id.to_owned()));
        // In the drawer the wait looks read here and plays nothing; out of the drawer its mark is back.
        marks.drawer(&mut scan(json!({})).await, ALWAYS).await.unwrap();
        assert_eq!(view(&scan(json!({})).await), quiet());
        assert_eq!(marks.record_of(id, &["drawer"]), json!([1]));
        marks.drawer(&mut scan(json!({})).await, OFF).await.unwrap();
        assert_eq!(view(&scan(json!({})).await), asks());
        marks.read(id).await;
        let read = scan(json!({})).await;
        assert_eq!(view(&read), quiet());
        assert_eq!(fields(&read, &["reason"]), json!(["Claude waits for your permission."]));
        let later = || json!({ "pendingToolAtMs": NOW - 10_000 });
        assert_eq!(view(&scan(later()).await), asks());
        // Unread marks the read wait again, as for other rows.
        marks.read(id).await;
        marks.unread(id).await;
        let names = ["state", "actionRequired", "actionAttention", "pending"];
        assert_eq!(fields(&scan(later()).await, &names), json!(["waiting", true, false, true]));
        marks.read(id).await;
        assert_eq!(marks.record_of(id, &["actionAck"]), json!([NOW - 10_000]));
        // The mark lasts for one wait: an ended wait clears it.
        scan(json!({ "awaitingPermission": false, "liveWaitingFor": "" })).await;
        assert_eq!(marks.record_of(id, &["actionSeen", "actionAck"]), json!([0, 0]));
    });
}

#[test]
fn a_member_required_action_without_a_wait_time_is_unread_again_after_it_stopped_waiting_and_an_offline_row_keeps_its_mark()
 {
    run(async {
        let marks = Marks::memory();
        let id = format!("m:{A}:local_member");
        let scan = async |extra: Value| {
            let base = json!({ "id": id, "state": "waiting", "actionRequired": true, "questionPending": false,
                "nativeUnread": null });
            let row = marks.scan_board(board_of(NOW, &[with(&base, &extra)])).await.threads.remove(0);
            fields(&row, &["actionAttention", "pending"])
        };
        assert_eq!(scan(json!({})).await, json!([true, true]));
        marks.read(&id).await;
        assert_eq!(scan(json!({})).await, json!([false, false]));
        scan(json!({ "state": "unknown", "actionRequired": false, "@offline": true })).await;
        assert_eq!(scan(json!({})).await, json!([false, false]));
        scan(json!({ "state": "working", "actionRequired": false })).await;
        assert_eq!(scan(json!({})).await, json!([true, true]));
    });
}

#[test]
fn manual_unread_stays_a_dot_while_native_failed_and_limit_outcomes_use_alert() {
    run(async {
        let end = json!({ "id": ID, "provider": "codex", "lifecycleRunning": false, "latestLifecycleKind": "failed",
            "latestLifecycleAtMs": NOW });
        let marks = Marks::memory();
        marks.scan_board(built(std::slice::from_ref(&end), NOW)).await;
        marks.unread(ID).await;
        let manual = marks.scan_board(built(std::slice::from_ref(&end), NOW)).await;
        assert_eq!(table(&manual, &["unread", "alert", "pendingSource"]), json!([[true, false, "manual-unread"]]));
        let cases = [
            (json!({}), true),
            (json!({ "limitStoppedAtMs": NOW }), true),
            (json!({ "latestLifecycleKind": "task_complete" }), false),
        ];
        for (extra, is_alert) in cases {
            let thread = with(&with(&end, &json!({ "nativeUnread": true })), &extra);
            let native = Marks::memory().scan_board(built(&[thread], NOW)).await;
            assert_eq!(table(&native, &["unread", "alert"]), json!([[true, is_alert]]), "{extra}");
        }
    });
}

/// The tracker half of a test of `test/usage-limits.test.mjs`.
#[test]
fn a_limited_row_keeps_failed_attention_through_the_reset() {
    run(async {
        let reset_ms = NOW + HOUR;
        let thread = |extra: Value| {
            let base = json!({ "id": ID, "externalId": ID, "provider": "codex", "title": "Synthetic",
                "updatedAtMs": NOW - 60_000, "lifecycleRunning": false, "latestLifecycleKind": "task_complete",
                "latestLifecycleAtMs": NOW - 60_000, "latestTaskEndedAtMs": NOW - 60_000,
                "latestTaskEndKind": "task_complete", "limitResetsAtMs": reset_ms });
            [with(&base, &extra)]
        };
        let marks = Marks::memory();
        let started = json!({ "lifecycleRunning": true, "agentActivityAtMs": NOW - 70_000,
            "agentStartedAtMs": NOW - 90_000, "latestLifecycleKind": "task_started", "limitResetsAtMs": 0 });
        marks.scan_board(built(&thread(started), NOW - 65_000)).await;
        let names = ["unread", "alert", "pending", "pendingSource"];
        let limited = marks.scan_board(built(&thread(json!({})), NOW)).await;
        assert_eq!(
            table(&limited, &["state", "failedAttention", "completionAttention"]),
            json!([["idle", true, false]])
        );
        assert_eq!(table(&limited, &names), json!([[true, true, true, "observed-failure"]]));
        let after = marks.scan_board(built(&thread(json!({})), reset_ms)).await;
        assert_eq!(table(&after, &["limitResetsAtMs"]), json!([[0]]));
        assert_eq!(table(&after, &names), json!([[true, true, true, "observed-failure"]]));
    });
}

fn codex_failure(offset: i64) -> Value {
    let error = json!({ "message": "Made-up failure", "codex_error_info": "other" });
    with(&codex_event("task_complete", offset), &json!({ "payload": { "type": "task_complete", "error": error } }))
}

/// The tracker half of "Codex roots read linked nested lifecycle, hold completion, and ignore archived or unrelated work".
#[test]
fn a_codex_group_gets_attention_only_for_the_success_or_failure_that_ends_its_last_work() {
    run(async {
        let child_id = ID.replace("4000", "4001");
        let marks = Marks::memory();
        let scan = async |at_ms: i64, events: &[(&str, i64)]| {
            let record = |(kind, offset): &(&str, i64)| match *kind {
                "failed" => codex_failure(*offset),
                kind => codex_event(kind, *offset),
            };
            let link = json!({ "id": child_id, "parentThreadId": ID, "isSubagent": true, "threadSource": "subagent" });
            let child = with(&codex(&events.iter().map(record).collect::<Vec<_>>()), &link);
            let root = with(
                &codex(&[codex_event("task_started", -100), codex_event("task_complete", -80)]),
                &json!({ "id": ID, "nativeUnread": null }),
            );
            marks.scan_board(built(&[root, child], NOW + at_ms)).await.threads.remove(0)
        };
        let names = ["state", "completionAttention", "pending"];
        let start = ("task_started", -50);
        assert_eq!(fields(&scan(0, &[start]).await, &names), json!(["working", false, false]));
        let mut done = scan(100, &[start, ("task_complete", 100)]).await;
        assert_eq!(fields(&done, &names), json!(["idle", true, true]));
        marks.mark(&mut done, Mark::Read, NOW + 100, NOW + 100).await.unwrap();
        assert_eq!(fields(&scan(200, &[("task_started", 200)]).await, &names), json!(["working", false, false]));
        let stopped = scan(230, &[("task_started", 200), ("turn_cancelled", 230)]).await;
        assert_eq!(fields(&stopped, &names), json!(["idle", false, false]));
        scan(240, &[("task_started", 240)]).await;
        let mut again = scan(250, &[("task_started", 240), ("task_complete", 250)]).await;
        assert_eq!(fields(&again, &names), json!(["idle", true, true]));
        marks.mark(&mut again, Mark::Read, NOW + 250, NOW + 250).await.unwrap();
        scan(260, &[("task_started", 260)]).await;
        let failed = scan(270, &[("task_started", 260), ("failed", 270)]).await;
        assert_eq!(
            fields(&failed, &["state", "lastOutcome", "failedAttention", "pending"]),
            json!(["idle", "failed", true, true])
        );
    });
}

/// The tracker halves of "Codex user-question events ..." and "terminal Codex errors ...".
#[test]
fn an_idle_codex_question_is_read_by_the_user_and_an_old_failure_gives_no_attention() {
    run(async {
        let marks = Marks::memory();
        let events = [codex_question("request_user_input_async", "async"), codex_event("task_complete", 1)];
        let thread = with(&codex(&events), &json!({ "id": ID, "nativeUnread": false }));
        let mut asked = marks.scan_board(built(&[thread], NOW)).await.threads.remove(0);
        let names = ["state", "questionPending", "pending", "pendingSource"];
        assert_eq!(fields(&asked, &names), json!(["idle", true, true, "user-question"]));
        marks.mark(&mut asked, Mark::Read, NOW, NOW).await.unwrap();
        assert_eq!(fields(&asked, &names[..3]), json!(["idle", true, false]));

        let thread = with(
            &codex(&[codex_event("task_started", -100), codex_failure(10)]),
            &json!({ "id": ID, "nativeUnread": null }),
        );
        let old = Marks::memory().scan_board(built(&[thread], NOW + 10)).await.threads.remove(0);
        assert_eq!(
            fields(&old, &["state", "lastOutcome", "unread", "pending"]),
            json!(["idle", "failed", false, false])
        );
    });
}
