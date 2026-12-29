//! The rows of made-up threads: the row parts of `process-ended`, `usage-limits`, `usage-sessions`, `session-messages`, `model-effort`, `opencode-rune`,
//! `scan-read-only`, `opencode-chat`, `agy-chat`, `codex-chat-wiring`, `mcode-chat`, `codex-data`, and `switchboard-refresh`. The loaders, the tracker of
//! read marks, the server, and the group are in other modules and parts.

use asb_core::claude::question::NextStep;
use asb_core::opencode_app::RUNE_SCHEMES;
use asb_core::row::sort_by_row_time;
use asb_engine::board::{resolve_session_messages, switchboard_refresh_interval};

use super::*;

const WINDOW: i64 = 6 * HOUR;

fn uuid(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

#[test]
fn a_claude_row_whose_process_ended_in_a_turn_is_unknown_and_counts_from_the_last_transcript_activity() {
    let claude = |extra: Value| {
        let thread = json!({
            "id": "c", "externalId": "c", "provider": "claude-desktop-code", "source": "claude-cli", "surface": "cli",
            "updatedAtMs": NOW - 1000, "lifecycleRunning": true, "agentStartedAtMs": NOW - 9000, "agentActivityAtMs": NOW - 1000,
            "transcriptActivityAtMs": NOW - 1000,
        });
        row(&with(&thread, extra), NOW)
    };
    let names = ["state", "reason", "processEnded", "lastOutcome", "failedAtMs", "completionAtMs"];
    let ended = claude(json!({ "cliProcessEnded": true }));
    let reason = "The Claude Code process ended during a task.";
    assert_eq!(fields(&ended, &names), json!(["unknown", reason, true, "", NOW - 1000, 0]));
    let no_activity = claude(json!({ "cliProcessEnded": true, "transcriptActivityAtMs": 0 }));
    assert_eq!(no_activity.ms(key::FAILED_AT_MS), 0.0);
    for extra in [
        json!({}),
        json!({ "agentActivityAtMs": NOW - 7 * HOUR }),
        json!({ "lifecycleRunning": null, "childWorkUnknown": true }),
        json!({ "lifecycleRunning": null }),
        json!({ "lifecycleRunning": false, "latestLifecycleKind": "failed", "latestLifecycleAtMs": NOW }),
    ] {
        assert!(!claude(extra).fields.contains_key(key::PROCESS_ENDED));
    }
}

#[test]
fn a_limited_row_has_its_reset_and_adds_it_to_the_status_check() {
    let reset = NOW + HOUR;
    let thread = |extra: Value| {
        let thread = json!({
            "id": ID, "externalId": ID, "provider": "codex", "title": "Synthetic", "cwd": "/work/ASB", "updatedAtMs": NOW - 60_000,
            "lifecycleRunning": false, "latestLifecycleKind": "task_complete", "latestLifecycleAtMs": NOW - 60_000,
            "latestTaskEndedAtMs": NOW - 60_000, "latestTaskEndKind": "task_complete", "limitResetsAtMs": reset,
        });
        json!([with(&thread, extra)])
    };
    let limited = board(&thread(json!({})), NOW);
    let plain = board(&thread(json!({ "limitResetsAtMs": 0 })), NOW);
    let reset_of = |board: &Board| board.threads[0].ms(key::LIMIT_RESETS_AT_MS);
    assert_eq!((reset_of(&limited), limited.hidden.next_status_check_at_ms), (reset as f64, reset as f64));
    assert_eq!((reset_of(&plain), plain.hidden.next_status_check_at_ms > reset as f64), (0.0, true));
    let names = "id externalId provider providerLabel surface machineId machineName remote globalId remoteCache title cwd projectName archived \
        updatedAtMs subagentCount state reason workingSinceMs nativeUnread readStatus questionPending actionRequired lastOutcome failedAtMs \
        completionAtMs canOpen appDeepLink limitResetsAtMs";
    for board in [&limited, &plain] {
        let keys: Vec<&str> = board.threads[0].fields.keys().map(String::as_str).collect();
        assert_eq!(keys, names.split_whitespace().collect::<Vec<_>>());
    }
    // A Working row and a row with a required action are not limited, and the reset ends at its time.
    let working = json!({ "lifecycleRunning": true, "agentActivityAtMs": NOW - 1000, "agentStartedAtMs": NOW - 5000 });
    assert_eq!(reset_of(&board(&thread(working), NOW)), 0.0);
    let action = json!({
        "provider": "claude-desktop-code", "externalId": LOCAL_ID, "awaitingPermission": true, "pendingToolCount": 1,
        "pendingToolAtMs": NOW - 1000, "pendingTools": [{ "tool": "Bash", "signalAtMs": NOW - 1000 }],
    });
    assert_eq!(reset_of(&board(&thread(action), NOW)), 0.0);
    assert_eq!(reset_of(&board(&thread(json!({})), reset)), 0.0);
}

#[test]
fn the_rows_sort_by_their_real_time_also_when_it_is_not_finite() {
    let threads = [("low", json!("-Infinity")), ("zero", json!(0)), ("now", json!(NOW)), ("high", json!("Infinity"))]
        .map(|(id, at_ms)| json!({ "id": id, "externalId": id, "provider": "opencode", "updatedAtMs": at_ms }));
    let (threads, mut state) = (json!(threads), RowState::default());
    // The second scan has the kept rows.
    for _ in 0..2 {
        assert_eq!(ids(&scan(&threads, NOW, &mut state)), ["high", "now", "zero", "low"]);
    }
}

#[test]
fn only_the_last_of_two_rows_with_one_id_gives_the_next_status_check() {
    let thread = |reset: i64| {
        json!({ "id": ID, "externalId": ID, "provider": "codex", "updatedAtMs": NOW - 60_000, "lifecycleRunning": false,
            "latestLifecycleKind": "task_complete", "latestLifecycleAtMs": NOW - 60_000, "limitResetsAtMs": reset })
    };
    for resets in [[HOUR, 2 * HOUR], [2 * HOUR, HOUR]] {
        let (threads, mut state) = (json!(resets.map(|reset| thread(NOW + reset))), RowState::default());
        for _ in 0..2 {
            let board = scan(&threads, NOW, &mut state);
            assert_eq!((board.threads.len(), next_check(&board)), (2, resets[1] as f64));
        }
    }
}

#[test]
fn a_session_takes_the_title_of_the_local_row_of_the_same_app_and_session_id() {
    let threads = json!([
        { "id": uuid(1), "externalId": uuid(1), "provider": "codex", "title": "release-plan", "updatedAtMs": NOW },
        { "id": "local-1", "externalId": "local-1", "provider": "claude-desktop-code", "cliSessionId": uuid(2),
          "priorCliSessionIds": [uuid(3)], "title": "docs", "updatedAtMs": NOW },
        { "id": "ses_test1", "externalId": "ses_test1", "provider": "opencode", "title": "notes", "updatedAtMs": NOW },
    ]);
    let titles = board(&threads, NOW).session_titles();
    let title = |app: &str, id: &str| titles.title_of(app, id);
    assert_eq!(title("codex", &uuid(1)), "release-plan");
    assert_eq!([title("claude", &uuid(2)), title("claude", &uuid(3))], ["docs", "docs"]);
    assert_eq!(title("opencode", "ses_test1"), "notes");
    // Another app with the same ID, an unknown ID, and no board give no title.
    assert_eq!([title("claude", &uuid(1)), title("codex", &uuid(9))], ["", ""]);
    assert_eq!(Board::default().session_titles().title_of("codex", &uuid(1)), "");
}

#[test]
fn session_messages_resolve_each_pair_type_to_dashboard_rows_and_drop_the_rest() {
    let local = |number: usize| format!("local_{}", uuid(number));
    let claude = |number: usize, extra: Value| {
        let id = local(number);
        let thread = json!({ "id": format!("claude-desktop-code:{id}"), "externalId": id, "provider": "claude-desktop-code",
            "source": "claude-desktop", "title": "Task", "updatedAtMs": NOW });
        with(&thread, extra)
    };
    let codex = |number: usize, extra: Value| {
        with(&json!({ "id": uuid(number), "externalId": uuid(number), "provider": "codex", "updatedAtMs": NOW }), extra)
    };
    let from = |id: &str, offset: i64| json!({ "from": id, "atMs": NOW + offset });
    let remote = "claude-desktop-code:session_Rem0te";
    let threads = json!([
        claude(1, json!({
            "cliSessionId": uuid(101), "priorCliSessionIds": [uuid(102), uuid(150)], "bridgeSessionIds": ["session_AbC1"],
            "incomingMessages": [
                from(&local(2), -1000), from(&local(2), -1000), from(&uuid(201), -2000), from("bridge:session_Rem0te", -3000),
                from(&local(1), -4000), from(&uuid(999), -4100), from(&local(9), -4200), from(&local(2), -120_001),
                from(&local(2), 5001),
            ],
        })),
        claude(2, json!({
            "cliSessionId": uuid(103), "priorCliSessionIds": [uuid(150)], "bridgeSessionIds": ["cse_Bb2"],
            "incomingMessages": [from("bridge:cse_AbC1", -9000), from(&local(1), 5000)],
        })),
        codex(201, json!({ "incomingMessages": [
            from(&uuid(101), -5000), from(&uuid(102), -6000), from(&uuid(202), -7000), from(&uuid(203), -7500), from(&uuid(150), -7600),
        ] })),
        codex(202, json!({})),
        codex(203, json!({ "isSubagent": true, "parentThreadId": uuid(202), "incomingMessages": [from(&local(2), -8000)] })),
        { "id": remote, "externalId": "session_Rem0te", "provider": "claude-desktop-code", "source": "claude-remote-cache",
          "title": "Remote", "updatedAtMs": NOW, "incomingMessages": [from(&local(1), -9500)] },
        // A subagent whose host is not on the board is not a row.
        claude(9, json!({ "isSubagent": true, "parentThreadId": "claude-desktop-code:missing", "incomingMessages": [from(&local(1), -100)] })),
    ]);
    let found = board(&threads, NOW);
    let (a, b) = (format!("claude-desktop-code:{}", local(1)), format!("claude-desktop-code:{}", local(2)));
    let (x, y) = (uuid(201), uuid(202));
    let wanted = [
        (&*a, remote, -9500),
        (&a, &b, -9000),
        (&b, &y, -8000),
        (&y, &x, -7500),
        (&y, &x, -7000),
        (&a, &x, -6000),
        (&a, &x, -5000),
        (remote, &a, -3000),
        (&x, &a, -2000),
        (&b, &a, -1000),
        (&a, &b, 5000),
    ];
    let messages: Vec<_> =
        found.messages.iter().map(|message| (&*message.from, &*message.to, message.at_ms as i64 - NOW)).collect();
    assert_eq!(messages, wanted);
    for row in &found.threads {
        assert_eq!(fields(row, &["incomingMessages", "priorCliSessionIds"]), json!(["absent", "absent"]));
    }
    assert!(board(&json!([codex(1, json!({}))]), NOW).messages.is_empty());
}

#[test]
fn session_messages_sort_by_time_sender_and_receiver_and_keep_the_newest_50() {
    let from = |number: usize, at_ms: i64| json!({ "from": uuid(number), "atMs": NOW + at_ms });
    let many: Vec<Value> = (0..60).map(|index| from(2, index - 1000)).collect();
    let threads = json!([
        { "id": "a", "externalId": uuid(1), "provider": "codex", "incomingMessages": many },
        { "id": "b", "externalId": uuid(2), "provider": "codex", "incomingMessages": [from(3, -941), from(1, -941)] },
        { "id": "c", "externalId": uuid(3), "provider": "codex", "incomingMessages": [from(1, -941)] },
    ]);
    let threads: Vec<Thread> = threads.as_array().unwrap().iter().map(thread).collect();
    let (messages, _) = resolve_session_messages(&threads, ["a", "b", "c"], NOW as f64);
    let messages: Vec<_> =
        messages.iter().map(|message| (&*message.from, &*message.to, message.at_ms as i64 - NOW)).collect();
    assert_eq!((messages.len(), messages[0]), (50, ("b", "a", -987)));
    assert_eq!(messages[46..], [("a", "b", -941), ("a", "c", -941), ("b", "a", -941), ("c", "b", -941)]);
}

#[test]
fn a_row_has_a_model_and_an_effort_only_when_its_thread_knows_them() {
    let row_of = |extra: Value| {
        let row = row(&with(&json!({ "id": "r", "provider": "codex", "updatedAtMs": NOW }), extra), NOW);
        fields(&row, &["model", "effort"])
    };
    assert_eq!(row_of(json!({ "model": "", "reasoningEffort": "" })), json!(["absent", "absent"]));
    assert_eq!(row_of(json!({})), json!(["absent", "absent"]));
    let known = json!({ "model": "gpt-5.5-codex", "reasoningEffort": "high" });
    assert_eq!(row_of(known), json!(["gpt-5.5-codex", "high"]));
}

fn open_code(extra: Value) -> Value {
    let thread = json!({ "id": "ses_one", "externalId": "ses_one", "provider": "opencode", "source": "opencode-db", "title": "One",
        "cwd": "/work/app", "updatedAtMs": NOW, "lifecycleRunning": false });
    with(&thread, extra)
}

/// The fields of an open: `canOpen`, `opensInKitty`, `opensInRune`, and `openChoice`.
fn opening(extra: Value, rune_scheme: Option<&str>, has_open_code_programs: bool) -> Value {
    let machine = no_machine();
    let options = BuildOptions { rune_scheme, has_open_code_programs, ..options(&machine, NOW) };
    let threads = threads_of(&json!([open_code(extra)]));
    let board = build_switchboard_dashboard(&threads, vec![], &options, &mut RowState::default());
    fields(&board.threads[0], &["canOpen", "opensInKitty", "opensInRune", "openChoice"])
}

#[test]
fn a_local_opencode_row_opens_in_rune_or_in_kitty_only_when_it_runs_in_a_terminal_now_or_rune_cannot_open_it() {
    let none = json!([false, "absent", "absent", "absent"]);
    let in_rune = json!([true, "absent", true, "absent"]);
    let in_kitty = json!([true, true, "absent", "absent"]);
    for scheme in RUNE_SCHEMES {
        assert_eq!(opening(json!({}), Some(scheme), false), in_rune);
    }
    // Without a handler and programs every OpenCode row only shows.
    for scheme in [None, Some("")] {
        assert_eq!(opening(json!({}), scheme, false), none);
    }
    let rune = Some("opencode-rune");
    // A remote row never opens; the kitty rule does not apply to an archived row.
    assert_eq!(opening(json!({ "remote": true }), rune, false), none);
    assert_eq!(opening(json!({ "archived": true }), rune, false), in_rune);
    // An ID that makes no link. (The ID of the row stands for an empty one.)
    for id in ["a".repeat(257), "ses_\u{1}".to_owned()] {
        assert_eq!(opening(json!({ "externalId": id }), rune, false), none);
    }
    assert_eq!(opening(json!({ "externalId": "" }), rune, false), none);
    // Both can open it: Rune does, and the user has the choice. A session in a terminal now focuses its kitty.
    assert_eq!(opening(json!({}), rune, true), json!([true, "absent", true, true]));
    assert_eq!(opening(json!({ "inTerminal": true }), rune, true), in_kitty);
    assert_eq!(opening(json!({}), None, true), in_kitty);
    // Kitty needs an absolute folder and a session that is not archived.
    assert_eq!(opening(json!({ "cwd": "relative" }), rune, true), in_rune);
    assert_eq!(opening(json!({ "inTerminal": true, "archived": true }), rune, true), in_rune);
    assert_eq!(opening(json!({ "inTerminal": true, "cwd": "relative" }), rune, true), in_rune);
    // A session that a GUI Rune shows is no CLI session.
    let row = row(&open_code(json!({ "inRune": true })), NOW);
    assert_eq!(fields(&row, &["surface", "inTerminal", "inRune"]), json!(["app", "absent", true]));
}

/// The parts of `chat` with the hidden file of each app. The JSON of the board never has the file.
#[test]
fn a_local_row_with_a_chat_file_carries_chat_and_never_its_path() {
    let file = "/private/logs/chat.jsonl";
    let agy = json!({ "id": "agy:1", "externalId": ID, "provider": "antigravity", "source": "agy-cli", "@agyTranscript": file });
    let mcode = json!({ "id": "mcode:1", "externalId": ID, "provider": "mcode", "source": "mcode", "surface": "cli", "@mcodeHistory": file,
        "mcodeStatus": { "state": "idle", "reason": "The last task ended." } });
    let codex = json!({ "id": ID, "externalId": ID, "provider": "codex", "source": "codex", "rolloutPath": file });
    let threads = json!([agy, mcode, codex, open_code(json!({ "archived": true, "sourceDataDir": "/private/logs" }))]);
    let board = board(&threads, NOW);
    assert!(board.threads.iter().all(|row| row.flag(key::CHAT)));
    assert!(!board.to_json().contains("/private/logs"));
    let hidden = |id: &str| find(&board, id).hidden.clone();
    assert_eq!(hidden("agy:1").agy_transcript_path.as_deref(), Some(file));
    assert_eq!(hidden("mcode:1").mcode_history_file.as_deref(), Some(file));
    assert_eq!(hidden("ses_one").source_dir.as_deref(), Some("/private/logs"));
    // No file, a cached row of another machine, an archived Codex row, and a Codex row with no log have none.
    let no_file = json!({ "@agyTranscript": null });
    for thread in [
        with(&agy, no_file),
        with(&agy, json!({ "remoteCache": true })),
        with(&codex, json!({ "archived": true })),
        with(&codex, json!({ "rolloutPath": "" })),
    ] {
        assert_eq!(fields(&row(&thread, NOW), &["chat"]), json!(["absent"]));
    }
}

#[test]
fn a_codex_background_agent_counts_only_while_its_activity_is_in_the_6_hour_window() {
    let activity = NOW - WINDOW + 60_000;
    let codex = |number: usize, extra: Value| {
        let thread = json!({ "id": uuid(number), "externalId": uuid(number), "provider": "codex", "source": "vscode", "updatedAtMs": activity,
            "createdAtMs": activity - 60_000, "latestLifecycleAtMs": activity, "agentActivityAtMs": activity });
        with(&thread, extra)
    };
    let ended = json!({ "lifecycleRunning": false, "latestLifecycleKind": "task_complete", "backgroundCommands": 3 });
    let child = |parent: usize| json!({ "lifecycleRunning": true, "isSubagent": true, "parentThreadId": uuid(parent) });
    let threads = json!([
        codex(1, ended.clone()),
        codex(2, child(1)),
        codex(3, with(&ended, json!({ "source": "cli" }))),
        codex(4, child(3)),
        // A child of a child counts for the root, and an archived one does not.
        codex(5, with(&child(4), json!({ "archived": true }))),
        codex(6, child(4)),
        codex(7, ended.clone()),
        codex(8, with(&child(7), json!({ "lifecycleRunning": false }))),
    ]);
    let counts = |now_ms: i64| {
        let board = board(&threads, now_ms);
        let names = ["surface", "state", "backgroundAgents", "backgroundCommands"];
        let rows = [1, 3, 7].map(|number| fields(find(&board, &uuid(number)), &names));
        (rows, board.hidden.next_status_check_at_ms)
    };
    let deadline = activity + WINDOW + 1;
    let none = json!(["app", "idle", "absent", "absent"]);
    let working = [json!(["app", "working", 1, "absent"]), json!(["cli", "working", 2, "absent"]), none.clone()];
    assert_eq!(counts(NOW), (working.clone(), deadline as f64));
    assert_eq!(counts(deadline - 1).0, working);
    let late = [json!(["app", "unknown", "absent", "absent"]), json!(["cli", "unknown", "absent", "absent"]), none];
    assert_eq!(counts(deadline).0, late);
}

/// The tracker of read marks sets an absent `actionRequired` in its place in the row, so the row has `null` there until then.
#[test]
fn only_claude_says_that_a_waiting_row_needs_no_action() {
    let waiting = json!({ "state": "waiting", "reason": "Made up." });
    let agy =
        json!({ "id": "a", "externalId": "a", "provider": "antigravity", "source": "agy-cli", "agyStatus": waiting });
    let names = ["state", "questionPending", "actionRequired"];
    assert_eq!(fields(&row(&agy, NOW), &names), json!(["waiting", false, null]));
    let approval = with(&agy, json!({ "awaitingPermission": true }));
    assert_eq!(fields(&row(&approval, NOW), &names), json!(["waiting", false, true]));
    let question = json!({ "id": "c", "externalId": "c", "provider": "claude-desktop-code", "source": "claude-desktop-code",
        "pendingToolCount": 1, "pendingToolAtMs": NOW, "awaitingUserInput": true, "pendingTools": [{ "id": "q", "tool": "AskUserQuestion" }] });
    assert_eq!(fields(&row(&question, NOW), &names), json!(["waiting", true, false]));
    let idle = with(&agy, json!({ "agyStatus": { "state": "idle", "reason": "" } }));
    assert_eq!(fields(&row(&idle, NOW), &names), json!(["idle", false, false]));
}

#[test]
fn the_scan_interval_is_short_only_while_a_row_on_the_board_works() {
    let working = json!({ "id": "w", "provider": "codex", "lifecycleRunning": true, "latestLifecycleAtMs": NOW });
    let interval = |threads: Value| board(&threads, NOW).refresh_interval_ms;
    assert_eq!(interval(json!([])), 5_000);
    assert_eq!(interval(json!([working])), 2_000);
    assert_eq!(interval(json!([with(&working, json!({ "archived": true }))])), 5_000);
    let child = with(&working, json!({ "id": "x", "isSubagent": true, "parentThreadId": "gone" }));
    assert_eq!(interval(json!([child])), 5_000);
    // A member row counts as a local one after the merge.
    let member =
        Row { fields: json!({ "id": "m", "state": "working" }).as_object().unwrap().clone(), ..Row::default() };
    assert_eq!(switchboard_refresh_interval(&[member]), 2_000);
}

#[test]
fn a_scan_changes_no_thread_and_gives_the_same_board_again() {
    let threads = threads_of(&json!([
        { "id": "root", "externalId": "root", "provider": "codex", "title": "Root", "updatedAtMs": NOW - 100, "lifecycleRunning": false },
        { "id": "child", "externalId": "child", "provider": "codex", "isSubagent": true, "parentThreadId": "root", "updatedAtMs": NOW,
          "lifecycleRunning": true, "agentActivityAtMs": NOW },
        { "id": "gone", "externalId": "gone", "provider": "codex", "threadSource": "subagent", "updatedAtMs": NOW },
    ]));
    let before: Vec<Thread> = threads.iter().map(|thread| Thread::clone(thread)).collect();
    let machine = no_machine();
    let build = || build_switchboard_dashboard(&threads, vec![], &options(&machine, NOW), &mut RowState::default());
    let first = build();
    assert_eq!((ids(&first), build().to_json()), (vec!["root"], first.to_json()));
    assert!(threads.iter().zip(&before).all(|(now, before)| **now == *before));
}

#[test]
fn rows_sort_by_time_and_then_by_id() {
    let thread = |id: &str, at_ms: i64| json!({ "id": id, "provider": "codex", "updatedAtMs": at_ms });
    let mut board = board(&json!([thread("b", 1), thread("a", 1), thread("c", 2)]), NOW);
    assert_eq!(ids(&board), ["c", "a", "b"]);
    board.threads.reverse();
    sort_by_row_time(&mut board.threads);
    assert_eq!(ids(&board), ["c", "a", "b"]);
}

/// A card holds a live flag that a scan reads again, so its row is made at each scan. While the thread has no card, the last row stays.
#[test]
fn a_row_with_a_next_step_card_is_made_at_each_scan() {
    let thread = json!({ "id": "c", "externalId": LOCAL_ID, "provider": "claude-desktop-code", "source": "claude-desktop-code",
        "awaitingUserInput": true, "pendingToolAtMs": NOW,
        "pendingTools": [{ "id": "wrap-up:w", "tool": "AskUserQuestion" }, { "id": "q", "tool": "AskUserQuestion" }] });
    let machine = no_machine();
    let mut state = RowState::default();
    let mut scan = |thread: &Value, ask: Option<&str>| {
        let next_step = |_: &Thread| {
            ask.map(|ask| NextStep {
                request_id: "r".to_owned(),
                ask: ask.into(),
                replies: vec![],
                app_actions: vec![],
            })
        };
        let options = BuildOptions { next_step: &next_step, ..options(&machine, NOW) };
        let mut board = build_switchboard_dashboard(&threads_of(&json!([thread])), vec![], &options, &mut state);
        let hidden = board.threads.remove(0).hidden;
        (hidden.next_step.map(|card| card.to_value()["ask"].clone()), hidden.real_question)
    };
    assert_eq!(scan(&thread, Some("One?")), (Some("One?".into()), true));
    assert_eq!(scan(&thread, Some("Two?")), (Some("Two?".into()), true));
    assert_eq!(scan(&thread, None), (Some("Two?".into()), true));
    // A CLI session and a session of the claude.ai cache have no card.
    for extra in
        [json!({ "surface": "cli" }), json!({ "source": "claude-remote-cache" }), json!({ "awaitingUserInput": false })]
    {
        assert_eq!(scan(&with(&thread, extra), Some("One?")), (None, false));
    }
}

/// `Board::to_json` writes most lists with `serde_json`, and the others as `JSON.stringify` does.
#[test]
fn the_json_text_of_a_list_is_that_of_json_stringify_for_each_kind_of_field() {
    let text = "a \"b\" \\ \n\t\u{8}\u{c}\r\u{1}\u{1f}\u{7f}\u{2028} é 😀";
    let numbers =
        [0.0, 1.5, -1.0, 1_791_381_600_000.25, 1e-7, 0.5, 1e21, 9_007_199_254_740_993.0, f64::NAN, f64::INFINITY];
    let mut values: Vec<Value> = numbers.into_iter().map(js::number).collect();
    values.extend([
        json!(text),
        json!(null),
        json!(true),
        json!([1, 2.0]),
        json!({ "b": 1, "2": 0.1 }),
        json!(u64::MAX),
        json!(-0.0),
        json!(3.0),
    ]);
    let mut lists: Vec<Vec<Row>> = Vec::new();
    for value in values {
        let mut row = Row::default();
        row.set("id", text);
        row.set("value", value);
        lists.push(vec![Row::default(), row]);
    }
    let mut row = Row::default();
    ["b", "10", "9"].into_iter().for_each(|key| row.set(key, 1));
    lists.push(vec![row]);
    for threads in lists {
        let board = Board { threads, generated_at_ms: NOW as f64 + 0.5, ..Board::default() };
        assert_eq!(board.to_json(), js::stringify(&serde_json::to_value(&board).unwrap()));
    }
}
