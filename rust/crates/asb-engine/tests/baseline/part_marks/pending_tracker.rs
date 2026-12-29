//! `test/pending-tracker.test.mjs`. The tests that need the server are in the parts with the routes.

use std::collections::HashSet;

use super::*;

const TASK_START: i64 = NOW - 900;

fn claude(extra: Value) -> Value {
    let base = json!({ "id": ID, "externalId": format!("local_{ID}"), "provider": "claude-desktop-code", "nativeUnread": null });
    with(&base, &extra)
}

async fn built_row(marks: &Marks, thread: Value, now_ms: i64) -> Row {
    marks.scan_board(built(&[claude(thread)], now_ms)).await.threads.remove(0)
}

fn record() -> Value {
    json!({ "seen": 0, "working": 0, "pending": 0, "ack": 0 })
}

fn write_state(file: &str, state: &Value) {
    fs::write(file, js::stringify(state)).unwrap();
}

/// `saved` with other fields in the record of the row.
fn write_record(file: &str, saved: &Value, extra: &Value) {
    let mut state = saved.clone();
    state["records"][ID] = with(&saved["records"][ID], extra);
    write_state(file, &state);
}

/// Idle rows with these IDs.
fn live(at_ms: i64, ids: &[&str]) -> Board {
    let row = |id: &&str| json!({ "id": id, "state": "idle", "nativeUnread": null, "completionAtMs": 0 });
    board_of(at_ms, &ids.iter().map(row).collect::<Vec<_>>())
}

async fn live_scan(marks: &Marks, at_ms: i64, ids: &[&str], members: Option<&[&str]>) -> Board {
    let mut board = live(at_ms, ids);
    let members: Option<HashSet<String>> = members.map(|ids| ids.iter().map(|id| (*id).to_owned()).collect());
    marks.observe(&mut board, members.as_ref()).await;
    board
}

fn names(ids: &[&str]) -> Vec<String> {
    sorted(ids.iter().map(|id| (*id).to_owned()).collect())
}

#[test]
fn persistent_unread_defaults_to_on_without_a_state_file() {
    run(async {
        let transient = Marks::memory();
        assert!(transient.has_persistent_unread());
        assert!(transient.scan_board(board_of(0, &[])).await.persistent_unread.unwrap());

        let folder = temp();
        let file = at(&folder, "pending.json");
        let fresh = Marks::at(&file);
        fresh.load().await;
        assert!(fresh.has_persistent_unread());
        assert_eq!(fresh.warning(), None);
        assert!(!fs::exists(&file).unwrap());
        assert!(live_scan(&fresh, 0, &[ID], None).await.persistent_unread.unwrap());
        assert_eq!(parse(&file)["persistentUnread"], true);
    });
}

#[test]
fn legacy_and_invalid_unread_settings_use_the_default_and_saved_booleans_keep_their_choice() {
    run(async {
        let folder = temp();
        let done = || board_of(0, &[json!({ "id": ID, "state": "idle", "nativeUnread": null, "completionAtMs": 10 })]);
        let settings = [
            (None, true),
            (Some(json!(null)), true),
            (Some(json!("false")), true),
            (Some(json!(0)), true),
            (Some(json!(1)), true),
            (Some(json!({})), true),
            (Some(json!([])), true),
            (Some(json!(false)), false),
            (Some(json!(true)), true),
        ];
        for (index, (setting, expected)) in settings.into_iter().enumerate() {
            let file = at(&folder, &format!("{index}.json"));
            let mut state = json!({ "version": 1, "pinnedOrder": [ID],
                "records": { ID: { "seen": 10, "working": 0, "pending": 10, "ack": 0 } } });
            if let Some(setting) = setting {
                state["persistentUnread"] = setting;
            }
            write_state(&file, &state);
            let marks = Marks::at(&file);
            let loaded = marks.scan_board(done()).await;
            assert_eq!(loaded.persistent_unread, Some(expected), "{index}");
            assert_eq!(state_warning(&loaded), None, "{index}");
            assert_eq!(pins_of(&loaded), [ID]);
            assert_eq!(fields(&loaded.threads[0], &["completionAttention", "unread"]), json!([true, true]));
            marks.unread(ID).await;
            assert_eq!(parse(&file)["persistentUnread"], expected);
            assert_eq!(Marks::at(&file).scan_board(done()).await.persistent_unread, Some(expected));
        }
    });
}

/// The tracker half: the routes call the same methods.
#[test]
fn the_default_preserves_attention_on_open_read_clears_it_and_settings_persist_both_choices() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let done = || json!({ "completionAtMs": 10 });
        marks.scan("working", json!({})).await;
        let first = marks.scan("idle", done()).await;
        assert!(marks.has_persistent_unread());
        assert_eq!(fields(&first, &["unread", "retainedUnread"]), json!([true, true]));
        assert_eq!(fields(&marks.scan("idle", done()).await, &["unread"]), json!([true]));
        marks.read(ID).await;
        assert_eq!(fields(&marks.scan("idle", done()).await, &["unread", "pending"]), json!([false, false]));
        for is_on in [false, true] {
            marks.persistent_only(is_on).await;
            assert_eq!(parse(&file)["persistentUnread"], is_on);
            let restarted = Marks::at(&file);
            restarted.scan("idle", done()).await;
            assert_eq!(restarted.has_persistent_unread(), is_on);
            marks.unread(ID).await;
            assert_eq!(fields(&marks.scan("idle", done()).await, &["unread"]), json!([true]));
        }
    });
}

fn running(start: i64, end: i64) -> Value {
    json!({ "lifecycleRunning": true, "agentActivityAtMs": NOW + start, "agentStartedAtMs": NOW + start,
        "latestTaskStartedAtMs": NOW + start, "latestTaskEndedAtMs": NOW + end, "latestTaskEndKind": "task_complete" })
}

fn finished(start: i64, end: i64) -> Value {
    json!({ "lifecycleRunning": false, "latestLifecycleKind": "task_complete", "latestLifecycleAtMs": NOW + end,
        "latestTaskStartedAtMs": NOW + start, "latestTaskEndedAtMs": NOW + end, "latestTaskEndKind": "task_complete" })
}

#[test]
fn a_follow_up_message_in_the_armed_claude_task_keeps_discard_and_a_new_task_after_an_end_clears_it() {
    run(async {
        let marks = Marks::memory();
        let scan = |thread| built_row(&marks, thread, NOW + 1000);
        let mut first = scan(running(0, -900)).await;
        assert_eq!(fields(&first, &["state"]), json!(["working"]));
        marks.discard(&mut first, true, false).await.unwrap();
        let follow_up = scan(running(50, -900)).await;
        assert_eq!(fields(&follow_up, &["state", "discardResult"]), json!(["working", true]));
        let ended = scan(finished(50, 100)).await;
        assert_eq!(
            fields(&ended, &["state", "discardResult", "unread", "pending"]),
            json!(["idle", false, false, false])
        );

        let mut again = scan(running(200, 100)).await;
        marks.discard(&mut again, true, false).await.unwrap();
        assert_eq!(fields(&scan(running(400, 300)).await, &["discardResult"]), json!([false]));
    });
}

#[test]
fn a_next_task_arm_on_an_idle_claude_chat_keeps_a_follow_up_message_in_its_task_and_a_new_task_after_an_end_clears_it()
{
    run(async {
        let marks = Marks::memory();
        let scan = |thread| built_row(&marks, thread, NOW + 1000);
        let mut idle = scan(finished(-1000, TASK_START - NOW)).await;
        assert_eq!(fields(&idle, &["state"]), json!(["idle"]));
        marks.discard(&mut idle, true, true).await.unwrap();
        assert_eq!(fields(&idle, &["discardResult"]), json!([true]));
        for start in [0, 50] {
            let row = scan(running(start, -900)).await;
            assert_eq!(fields(&row, &["state", "discardResult"]), json!(["working", true]), "{start}");
        }
        let next = scan(running(400, 300)).await;
        assert_eq!(fields(&next, &["state", "discardResult", "pending"]), json!(["working", false, false]));
    });
}

#[test]
fn a_claude_permission_or_question_wait_expires_after_six_hours() {
    run(async {
        for tool in ["ExitPlanMode", "AskUserQuestion"] {
            let is_question = tool == "AskUserQuestion";
            let wait = |age: i64| {
                claude(json!({ "lifecycleRunning": true, "agentActivityAtMs": NOW - age, "awaitingPermission": true,
                    "pendingToolCount": 1, "pendingTools": [{ "tool": tool }], "pendingToolAtMs": NOW - age,
                    "awaitingUserInput": is_question,
                    "latestUserQuestionAtMs": if is_question { NOW - age } else { 0 } }))
            };
            let stale = Marks::memory().scan_board(built(&[wait(72 * HOUR)], NOW)).await;
            assert_eq!(
                fields(&stale.threads[0], &["state", "actionRequired", "questionPending", "pending"]),
                json!(["unknown", false, false, false]),
                "{tool}"
            );
            let recent = Marks::memory().scan_board(built(&[wait(HOUR)], NOW)).await;
            assert_eq!(fields(&recent.threads[0], &["state", "pending"]), json!(["waiting", true]), "{tool}");
            assert_eq!(recent.hidden.next_status_check_at_ms, (NOW + 5 * HOUR + 1) as f64);
        }
        let untimed = built(&[claude(json!({ "awaitingPermission": true, "pendingToolCount": 1 }))], NOW);
        assert_eq!(fields(&untimed.threads[0], &["state", "actionRequired"]), json!(["waiting", true]));
    });
}

#[test]
fn a_state_file_that_asb_cannot_use_in_full_is_kept_as_bad_before_the_first_save() {
    run(async {
        let folder = temp();
        let bad_record = with(&record(), &json!({ "ack": null }));
        let record_case = js::stringify(&json!({ "version": 1, "records": { "one": record(), "two": bad_record },
            "pinnedOrder": ["one", "two"] }));
        let version_case =
            js::stringify(&json!({ "version": 2, "records": { "one": record() }, "pinnedOrder": ["one"] }));
        let cases = [
            ("cut", r#"{"version":1,"records":{"one":{"seen":0,"wor"#),
            ("version", &version_case),
            ("record", &record_case),
        ];
        for (name, content) in cases {
            fs::create_dir(folder.path().join(name)).unwrap();
            let file = at(&folder, &format!("{name}/pending.json"));
            fs::write(&file, content).unwrap();
            fs::write(format!("{file}.bad"), "older copy").unwrap();
            let marks = Marks::at(&file);
            let board = marks.scan_board(live(0, &[ID])).await;
            assert!(state_warning(&board).unwrap().contains("could not read its Pending state"), "{name}");
            assert_eq!(fs::read_to_string(format!("{file}.bad")).unwrap(), content, "{name}");
            assert_eq!(parse(&file)["version"], 1, "{name}");
            if name == "record" {
                assert_eq!(pins_of(&board), ["one"]);
            }
            assert!(state_warning(&marks.scan_board(live(0, &[ID])).await).is_some(), "{name}");
        }
        let valid = at(&folder, "valid.json");
        fs::write(&valid, record_case.replace("null", "0")).unwrap();
        let board = Marks::at(&valid).scan_board(live(0, &[ID])).await;
        assert_eq!(state_warning(&board), None);
        assert_eq!(pins_of(&board), ["one", "two"]);
        assert!(!fs::exists(format!("{valid}.bad")).unwrap());
        let absent = at(&folder, "absent.json");
        assert_eq!(state_warning(&Marks::at(&absent).scan_board(live(0, &[ID])).await), None);
        assert!(!fs::exists(format!("{absent}.bad")).unwrap());
    });
}

// SWB-147 and SWB-507: no test of the baseline has these files.
#[test]
fn numbers_count_by_value_the_last_of_equal_keys_wins_and_a_byte_order_mark_makes_the_file_unusable() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let text = format!(
            r#"{{"version":1.0,"records":{{"{ID}":{{"seen":9,"working":0,"pending":0,"ack":0}},"{ID}":{{"seen":0.5,"working":0,"pending":0,"ack":0,"muted":1.0}}}},"pinnedOrder":[],"pinnedOrder":["{ID}"]}}"#
        );
        fs::write(&file, &text).unwrap();
        let marks = Marks::at(&file);
        marks.load().await;
        assert_eq!(marks.warning(), None);
        assert_eq!(marks.pinned_order(), [ID]);
        let saved: Value = serde_json::from_str(&marks.saved_text()).unwrap();
        let saved = &saved["records"][ID];
        assert_eq!((&saved["seen"], &saved["muted"]), (&json!(0.5), &json!(1)));

        fs::write(&file, format!("\u{feff}{text}")).unwrap();
        let marks = Marks::at(&file);
        marks.load().await;
        assert!(marks.warning().is_some());
        assert!(marks.pinned_order().is_empty());

        fs::write(&file, r#"{"version":1,"records":[]}"#).unwrap();
        let marks = Marks::at(&file);
        marks.load().await;
        assert_eq!(marks.warning(), None);
    });
}

// SWB-506
#[cfg(unix)]
#[test]
fn the_state_file_can_be_a_link_and_the_first_save_replaces_the_link_but_not_its_target() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    run(async {
        let folder = temp();
        let (file, target) = (at(&folder, "state/pending.json"), at(&folder, "target.json"));
        fs::create_dir(folder.path().join("state")).unwrap();
        let is_link = |path: &str| fs::symlink_metadata(path).unwrap().is_symlink();
        let text = js::stringify(&json!({ "version": 1, "records": { ID: record() }, "pinnedOrder": [ID] }));
        fs::write(&target, &text).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, &file).unwrap();
        let marks = Marks::at(&file);
        marks.load().await;
        assert_eq!((marks.warning(), marks.pinned_order()), (None, vec![ID.to_owned()]));
        marks.set_pinned(ID, false).unwrap();
        marks.save().await;
        assert!(!is_link(&file));
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&target).unwrap(), text);
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o644);

        fs::remove_file(&file).unwrap();
        symlink(at(&folder, "missing.json"), &file).unwrap();
        let marks = Marks::at(&file);
        marks.load().await;
        assert_eq!(marks.warning(), None);

        fs::remove_file(&file).unwrap();
        fs::write(&target, "not JSON").unwrap();
        symlink(&target, &file).unwrap();
        let marks = Marks::at(&file);
        live_scan(&marks, NOW, &[ID], None).await;
        assert!(is_link(&format!("{file}.bad")) && !is_link(&file));
        assert_eq!(parse(&file)["version"], 1);
    });
}

#[test]
fn a_task_that_ends_after_a_waiting_scan_gets_its_completion_or_failure_dot() {
    run(async {
        for (end, attention) in [("completionAtMs", "completionAttention"), ("failedAtMs", "failedAttention")] {
            let marks = Marks::memory();
            for state in ["idle", "working", "waiting"] {
                marks.scan(state, json!({})).await;
            }
            let ended = marks.scan("idle", json!({ end: 10 })).await;
            assert_eq!(fields(&ended, &[attention, "unread", "pending"]), json!([true, true, true]), "{attention}");
        }
    });
}

#[test]
fn the_save_warning_clears_after_a_later_successful_save() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let blocker = format!("{file}.{}.tmp", std::process::id());
        fs::create_dir(&blocker).unwrap();
        let blocked = marks.scan_board(live(0, &[ID])).await;
        assert!(state_warning(&blocked).unwrap().contains("cannot save Pending state"));
        fs::remove_dir(&blocker).unwrap();
        assert_eq!(state_warning(&marks.scan_board(live(0, &[ID])).await), None);
        assert_eq!(parse(&file)["version"], 1);
    });
}

/// A session that is muted with no end.
async fn muted_marks(file: &str, before: Value) -> Marks {
    let marks = Marks::at(file);
    let mut row = marks.scan("idle", before).await;
    marks.mute(&mut row, ALWAYS, NOW).await;
    assert_eq!(fields(&row, &["muted"]), json!([true]));
    marks
}

const ATTENTION: [&str; 7] = [
    "unread",
    "pending",
    "completionAttention",
    "nativeAttention",
    "failedAttention",
    "questionAttention",
    "pendingSource",
];

#[test]
fn a_muted_session_stays_read_when_a_task_ends_with_success_also_with_a_late_native_unread() {
    run(async {
        let nothing = json!([false, false, false, false, false, false, ""]);
        for persistent in [true, false] {
            let marks = muted_marks("", json!({})).await;
            marks.persistent_only(persistent).await;
            marks.scan("working", json!({})).await;
            let ended = marks.scan("idle", json!({ "completionAtMs": 10 })).await;
            assert_eq!(fields(&ended, &ATTENTION), nothing, "persistent {persistent}");
            assert_eq!(fields(&ended, &["muted", "retainedUnread"]), json!([true, false]));
            assert_eq!(fields(&marks.scan("idle", json!({ "completionAtMs": 10 })).await, &ATTENTION), nothing);
            // The app sets its own unread for the same task in a later scan.
            let late = marks.scan("idle", json!({ "completionAtMs": 10, "nativeUnread": true })).await;
            assert_eq!(fields(&late, &ATTENTION), nothing, "late native, persistent {persistent}");
        }
        let marks = muted_marks("", json!({ "nativeUnread": false })).await;
        marks.scan("working", json!({ "nativeUnread": false })).await;
        for scan in 0..2 {
            let row = marks.scan("idle", json!({ "completionAtMs": 10, "nativeUnread": true })).await;
            assert_eq!(
                fields(&row, &["nativeAttention", "unread", "pending"]),
                json!([false, false, false]),
                "native in scan {scan}"
            );
        }
    });
}

#[test]
fn a_muted_failure_question_with_no_time_and_manual_unread_stay_hidden_until_unmute_and_then_show() {
    run(async {
        for end in [json!({ "failedAtMs": 10 }), json!({ "completionAtMs": 5, "failedAtMs": 10 })] {
            let names = ["failedAttention", "unread", "pendingSource"];
            let marks = muted_marks("", json!({})).await;
            marks.scan("working", json!({})).await;
            let mut failed = marks.scan("idle", end.clone()).await;
            assert_eq!(fields(&failed, &names), json!([false, false, ""]), "{end}");
            marks.mute(&mut failed, OFF, NOW).await;
            assert_eq!(fields(&failed, &names), json!([true, true, "observed-failure"]), "{end}");
        }
        let asked = muted_marks("", json!({})).await;
        let mut question = asked.scan("waiting", json!({ "questionPending": true })).await;
        assert_eq!(
            fields(&question, &["questionAttention", "pending", "questionPending", "state"]),
            json!([false, false, true, "waiting"])
        );
        asked.mute(&mut question, OFF, NOW).await;
        assert_eq!(fields(&question, &["questionAttention", "pending"]), json!([true, true]));
        let marked = muted_marks("", json!({})).await;
        marked.unread(ID).await;
        let names = ["manualUnread", "unread", "pendingSource"];
        let mut manual = marked.scan("idle", json!({})).await;
        assert_eq!(fields(&manual, &names), json!([false, false, ""]));
        marked.mute(&mut manual, OFF, NOW).await;
        assert_eq!(fields(&manual, &names), json!([true, true, "manual-unread"]));
    });
}

#[test]
fn mute_hides_an_older_dot_and_a_later_muted_success_clears_only_an_older_success_dot() {
    run(async {
        let kinds = [
            ("success", json!({ "completionAtMs": 10 })),
            ("failure", json!({ "failedAtMs": 10 })),
            ("manual", json!({})),
        ];
        for (name, same) in kinds {
            let marks = Marks::memory();
            marks.scan("idle", json!({})).await;
            if name == "manual" {
                marks.unread(ID).await;
            } else {
                marks.scan("working", json!({})).await;
            }
            let mut dot = marks.scan("idle", same.clone()).await;
            assert_eq!(fields(&dot, &["unread"]), json!([true]), "{name}");
            marks.mute(&mut dot, ALWAYS, NOW).await;
            assert_eq!(fields(&dot, &["muted", "unread"]), json!([true, false]), "{name} right after Mute");
            for scan in 0..2 {
                let row = marks.scan("idle", same.clone()).await;
                assert_eq!(fields(&row, &["unread"]), json!([false]), "{name} scan {scan}");
            }
            marks.scan("working", same.clone()).await;
            let ended = with(&same, &json!({ "completionAtMs": 20 }));
            let mut later = marks.scan("idle", ended.clone()).await;
            assert_eq!(fields(&later, &["completionAttention", "unread"]), json!([false, false]), "{name}");
            marks.mute(&mut later, OFF, NOW).await;
            let is_unread = json!([name != "success"]);
            assert_eq!(fields(&later, &["unread"]), is_unread, "{name} after a later muted success");
            assert_eq!(fields(&marks.scan("idle", ended).await, &["unread"]), is_unread, "{name} next scan");
        }
    });
}

#[test]
fn unmute_gives_the_next_completion_its_dot() {
    run(async {
        let marks = muted_marks("", json!({})).await;
        marks.scan("working", json!({})).await;
        let mut muted = marks.scan("idle", json!({ "completionAtMs": 10 })).await;
        marks.mute(&mut muted, OFF, NOW).await;
        assert_eq!(fields(&muted, &["muted", "unread"]), json!([false, false]));
        marks.scan("working", json!({ "completionAtMs": 10 })).await;
        let ended = marks.scan("idle", json!({ "completionAtMs": 20 })).await;
        assert_eq!(fields(&ended, &["muted", "unread", "completionAttention"]), json!([false, true, true]));
        let mark = Mark::Mute { until_ms: Some(0.0) };
        let unknown = Marks::memory().mark(&mut row(&json!({ "id": ID })), mark, NOW, NOW).await;
        assert_eq!(refusal(unknown), ("This session is not known to ASB.".to_owned(), 400, false));
    });
}

#[test]
fn pending_json_keeps_mute_across_save_and_load_and_a_bad_value_loads_as_0() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        muted_marks(&file, json!({})).await;
        let saved = parse(&file);
        assert_eq!(saved["records"][ID]["muted"], 1);
        assert_eq!(fields(&Marks::at(&file).scan("idle", json!({})).await, &["muted"]), json!([true]));
        for muted in [json!("1"), json!(7), json!(-1), json!(true), json!(null), json!(0)] {
            write_record(&file, &saved, &json!({ "muted": muted }));
            let invalid = Marks::at(&file);
            let loaded = invalid.scan("idle", json!({})).await;
            assert_eq!(invalid.record(&["muted"]), json!([0]), "{muted}");
            assert_eq!(fields(&loaded, &["muted"]), json!([false]), "{muted}");
            assert_eq!(invalid.warning(), None, "{muted}");
        }
        let fresh = Marks::memory();
        assert_eq!(fields(&fresh.scan("idle", json!({})).await, &["muted"]), json!([false]));
        assert_eq!(fresh.record(&["muted"]), json!([0]));
    });
}

/// A session with a mute from `NOW` until this time.
async fn timed_marks(until_ms: i64) -> Marks {
    let marks = Marks::memory();
    let mut row = marks.scan_at(NOW, "idle", json!({})).await;
    marks.mute(&mut row, Some(until_ms), NOW).await;
    marks
}

fn request(tool: &str, at_ms: i64) -> Value {
    let base = json!({ "lifecycleRunning": true, "agentActivityAtMs": at_ms, "awaitingPermission": true,
        "pendingToolCount": 1, "pendingTools": [{ "tool": tool }], "pendingToolAtMs": at_ms });
    if tool != "AskUserQuestion" {
        return base;
    }
    with(&base, &json!({ "awaitingUserInput": true, "latestUserQuestionAtMs": at_ms }))
}

#[test]
fn a_question_that_the_session_asks_after_the_start_of_a_mute_gets_through_and_the_rest_stays_hidden() {
    run(async {
        for (until, manual, is_read) in [NOW + HOUR, 0]
            .iter()
            .flat_map(|until| [(until, false), (until, true)])
            .flat_map(|(until, manual)| [(*until, manual, true), (*until, manual, false)])
        {
            let marks = Marks::memory();
            let mut row = marks.scan_at(NOW, "idle", json!({})).await;
            if manual {
                marks.unread(ID).await;
            }
            marks.mute(&mut row, Some(until), NOW).await;
            let scan = |asked_at, scan_at| built_row(&marks, request("AskUserQuestion", asked_at), scan_at);
            for asked_at in [NOW - 5, NOW] {
                assert_eq!(
                    fields(
                        &scan(asked_at, NOW + 10).await,
                        &["questionAttention", "pending", "pendingSource", "questionPending", "state"]
                    ),
                    json!([false, false, "", true, "waiting"])
                );
            }
            let mut asked = scan(NOW + 1, NOW + 10).await;
            let names = [
                "questionAttention",
                "pending",
                "pendingSource",
                "unread",
                "alert",
                "actionAttention",
                "manualUnread",
                "muted",
                "mutedAtMs",
                "mutedUntilMs",
            ];
            let through = json!([true, true, "user-question", false, false, false, false, true, NOW, until]);
            assert_eq!(fields(&asked, &names), through);
            let after = if is_read {
                marks.read(ID).await;
                scan(NOW + 1, NOW + 20).await
            } else {
                marks.mute(&mut asked, OFF, NOW).await;
                marks.mute(&mut asked, Some(until), NOW + 50).await;
                scan(NOW + 1, NOW + 60).await
            };
            assert_eq!(fields(&after, &["questionAttention", "pending", "muted"]), json!([false, false, true]));
        }
    });
}

#[test]
fn a_permission_request_that_the_session_makes_after_the_start_of_a_mute_gets_through_and_the_rest_stays_hidden() {
    run(async {
        for until in [NOW + HOUR, 0] {
            let marks = Marks::memory();
            let mut row = marks.scan_at(NOW, "idle", json!({})).await;
            marks.mute(&mut row, Some(until), NOW).await;
            let scan = |asked_at, scan_at| built_row(&marks, request("Bash", asked_at), scan_at);
            for asked_at in [NOW - 5, NOW] {
                assert_eq!(
                    fields(
                        &scan(asked_at, NOW + 10).await,
                        &["actionAttention", "pending", "pendingSource", "actionRequired", "state"]
                    ),
                    json!([false, false, "", true, "waiting"])
                );
            }
            let names = [
                "actionAttention",
                "pending",
                "pendingSource",
                "unread",
                "alert",
                "questionAttention",
                "questionPending",
                "muted",
                "mutedAtMs",
                "mutedUntilMs",
            ];
            assert_eq!(
                fields(&scan(NOW + 1, NOW + 10).await, &names),
                json!([true, true, "user-action", false, false, false, false, true, NOW, until])
            );
            marks.read(ID).await;
            assert_eq!(
                fields(&scan(NOW + 1, NOW + 20).await, &["actionAttention", "pending", "muted"]),
                json!([false, false, true])
            );
            marks.scan_at(NOW + 30, "idle", json!({})).await;
            let mut next = scan(NOW + 40, NOW + 50).await;
            assert_eq!(fields(&next, &["actionAttention", "pendingSource"]), json!([true, "user-action"]));
            marks.mute(&mut next, OFF, NOW).await;
            marks.mute(&mut next, Some(until), NOW + 60).await;
            assert_eq!(fields(&scan(NOW + 40, NOW + 70).await, &["actionAttention", "pending"]), json!([false, false]));
        }
    });
}

/// A mute of an older ASB, which saved no start.
async fn mute_with_no_start(extra: Value) -> Row {
    let folder = temp();
    let file = at(&folder, "pending.json");
    muted_marks(&file, json!({})).await;
    let mut saved = parse(&file);
    saved["records"][ID].as_object_mut().unwrap().remove("mutedAt").unwrap();
    write_state(&file, &saved);
    Marks::at(&file).scan("waiting", extra).await
}

#[test]
fn a_mute_without_muted_at_from_an_older_pending_json_lets_each_permission_request_through() {
    run(async {
        let row = mute_with_no_start(json!({})).await;
        assert_eq!(
            fields(&row, &["muted", "mutedAtMs", "actionAttention", "pending", "pendingSource"]),
            json!([true, 0, true, true, "user-action"])
        );
    });
}

#[test]
fn a_mute_without_muted_at_from_an_older_pending_json_lets_each_question_through() {
    run(async {
        let row = mute_with_no_start(json!({ "questionPending": true })).await;
        assert_eq!(
            fields(&row, &["muted", "mutedAtMs", "questionAttention", "pending", "pendingSource"]),
            json!([true, 0, true, true, "user-question"])
        );
    });
}

#[test]
fn a_timed_mute_silences_success_before_its_end_but_not_at_or_after_it() {
    run(async {
        let until = NOW + HOUR;
        for end in [until - 1, until, until + 1] {
            let marks = timed_marks(until).await;
            marks.scan_at(NOW, "working", json!({})).await;
            let row = marks.scan_at(end, "idle", json!({ "completionAtMs": end })).await;
            assert_eq!(fields(&row, &["unread", "completionAttention"]), json!([end >= until, end >= until]), "{end}");
            assert_eq!(marks.record(&["mutedUntil"]), json!([until]));
        }
    });
}

#[test]
fn a_success_first_seen_after_a_timed_mute_ends_is_still_read_when_it_ended_before_the_end() {
    run(async {
        let until = NOW + HOUR;
        for native_unread in [json!(null), json!(true)] {
            let marks = timed_marks(until).await;
            marks.scan_at(NOW, "working", json!({})).await;
            // A scan after expiry with no result must not clear the end time.
            marks.scan_at(until, "working", json!({})).await;
            let end = json!({ "completionAtMs": until - 1, "nativeUnread": native_unread });
            let row = marks.scan_at(until + HOUR, "idle", end).await;
            assert_eq!(fields(&row, &["muted", "mutedUntilMs", "unread", "pending"]), json!([false, 0, false, false]));
            assert_eq!(marks.record(&["discardedAt"]), json!([until - 1]));
            let late = json!({ "completionAtMs": until - 1, "nativeUnread": true });
            assert_eq!(fields(&marks.scan_at(until + 2 * HOUR, "idle", late).await, &["unread"]), json!([false]));
        }
    });
}

#[test]
fn timed_mute_row_fields_expire_by_the_clock_even_without_a_scan() {
    run(async {
        let names = ["muted", "mutedUntilMs"];
        let until = NOW + HOUR;
        let marks = timed_marks(until).await;
        let mut row = marks.scan_at(until - 1, "idle", json!({})).await;
        assert_eq!(fields(&row, &names), json!([true, until]));
        for at_ms in [until, until + 1] {
            marks.apply(&mut row, at_ms as f64);
            assert_eq!(fields(&row, &names), json!([false, 0]));
            assert_eq!(fields(&marks.scan_at(at_ms, "idle", json!({})).await, &names), json!([false, 0]));
            assert_eq!(marks.record(&["muted", "mutedUntil"]), json!([1, until]));
        }
        marks.mute(&mut row, ALWAYS, NOW).await;
        marks.apply(&mut row, (until + HOUR) as f64);
        assert_eq!(fields(&row, &names), json!([true, 0]));
        let mut unknown = super::row(&json!({ "id": "unknown" }));
        marks.apply(&mut unknown, NOW as f64);
        assert_eq!(fields(&unknown, &names), json!([false, 0]));
    });
}

#[test]
fn a_timed_muted_failure_question_with_no_time_and_manual_unread_stay_hidden_until_the_mute_ends() {
    run(async {
        let marks = timed_marks(NOW + HOUR).await;
        marks.scan_at(NOW, "working", json!({})).await;
        let end = || json!({ "failedAtMs": NOW + 10 });
        let names = ["muted", "failedAttention", "unread"];
        assert_eq!(fields(&marks.scan_at(NOW + 10, "idle", end()).await, &names), json!([true, false, false]));
        assert_eq!(fields(&marks.scan_at(NOW + HOUR, "idle", end()).await, &names), json!([false, true, true]));
        // A question that starts while the mute is on.
        let asked = timed_marks(NOW + HOUR).await;
        let question = || json!({ "questionPending": true });
        assert_eq!(
            fields(
                &asked.scan_at(NOW + 10, "waiting", question()).await,
                &["muted", "questionAttention", "pending", "questionPending"]
            ),
            json!([true, false, false, true])
        );
        assert_eq!(
            fields(
                &asked.scan_at(NOW + HOUR, "waiting", question()).await,
                &["muted", "questionAttention", "pending", "pendingSource"]
            ),
            json!([false, true, true, "user-question"])
        );
        let marked = timed_marks(NOW + HOUR).await;
        marked.unread(ID).await;
        let names = ["muted", "manualUnread", "unread"];
        assert_eq!(fields(&marked.scan_at(NOW + 10, "idle", json!({})).await, &names), json!([true, false, false]));
        assert_eq!(fields(&marked.scan_at(NOW + HOUR, "idle", json!({})).await, &names), json!([false, true, true]));
    });
}

const ATTENTION_FLAGS: [&str; 7] = [
    "manualUnread",
    "questionAttention",
    "actionAttention",
    "nativeAttention",
    "failedAttention",
    "completionAttention",
    "retainedUnread",
];
const REST: [&str; 8] = [
    "unread",
    "pending",
    "alert",
    "pendingSource",
    "retainedUnreadSource",
    "state",
    "questionPending",
    "actionRequired",
];

/// A source of attention: the scans that make it, and whether Persistent unread is on.
struct Source {
    flag: &'static str,
    is_persistent: bool,
    is_working_before: bool,
    is_manual: bool,
    state: &'static str,
    extra: Value,
}

async fn attention_marks(source: &Source) -> (Marks, Row) {
    let marks = Marks::memory();
    marks.persistent_only(source.is_persistent).await;
    marks.scan_at(NOW - 20, "idle", json!({})).await;
    if source.is_working_before {
        marks.scan_at(NOW - 10, "working", json!({})).await;
    }
    if source.is_manual {
        marks.unread(ID).await;
    }
    marks.scan_at(NOW - 5, source.state, source.extra.clone()).await;
    let row = marks.scan_at(NOW - 5, source.state, source.extra.clone()).await;
    (marks, row)
}

fn without_mute(marks: &Marks) -> Value {
    let mut record = marks.state()["records"][ID].clone();
    for name in ["muted", "mutedUntil", "mutedAt"] {
        record.as_object_mut().unwrap().remove(name);
    }
    record
}

#[test]
fn a_muted_row_asks_for_nothing_for_each_source_of_attention_its_records_do_not_change_and_the_end_gives_it_back() {
    let source = |flag, state, extra| Source {
        flag,
        is_persistent: flag == "retainedUnread",
        is_working_before: ["completionAttention", "failedAttention", "retainedUnread"].contains(&flag),
        is_manual: flag == "manualUnread",
        state,
        extra,
    };
    let sources = [
        source("questionAttention", "waiting", json!({ "questionPending": true })),
        source("actionAttention", "waiting", json!({})),
        source("completionAttention", "idle", json!({ "completionAtMs": NOW - 5 })),
        source("failedAttention", "idle", json!({ "failedAtMs": NOW - 5 })),
        source("nativeAttention", "idle", json!({ "nativeUnread": true })),
        source("manualUnread", "idle", json!({})),
        source("retainedUnread", "idle", json!({ "completionAtMs": NOW - 5 })),
    ];
    let mute_fields = ["muted", "mutedUntilMs", "mutedAtMs"];
    run(async {
        for (source, until) in sources.iter().flat_map(|source| [(source, NOW + HOUR), (source, 0)]) {
            let label = format!("{} until {until}", source.flag);
            let (marks, mut plain) = attention_marks(source).await;
            let shown = |row: &Row| [fields(row, &ATTENTION_FLAGS), fields(row, &REST)];
            assert_eq!(fields(&plain, &[source.flag, "pending"]), json!([true, true]), "{label}");
            let unmuted = shown(&plain);
            let record = without_mute(&marks);
            marks.mute(&mut plain, Some(until), NOW).await;
            let scan = |at_ms| marks.scan_at(at_ms, source.state, source.extra.clone());
            let mut muted = scan(NOW + 10).await;
            assert_eq!(fields(&muted, &mute_fields), json!([true, until, NOW]), "{label}");
            let [_, rest] = &unmuted;
            let hidden = json!([false, false, false, "", "", rest[5], rest[6], rest[7]]);
            assert_eq!(shown(&muted), [json!([false, false, false, false, false, false, false]), hidden], "{label}");
            assert_eq!(without_mute(&marks), record, "{label}");
            assert_eq!(marks.record(&["muted", "mutedUntil", "mutedAt"]), json!([1, until, NOW]), "{label}");
            // The end, by time or with Unmute, gives back what the row shows without a mute.
            let ends = if until == 0 {
                marks.mute(&mut muted, OFF, NOW).await;
                vec![NOW + 20]
            } else {
                vec![until, until + 1]
            };
            for at_ms in ends {
                let ended = scan(at_ms).await;
                assert_eq!(shown(&ended), unmuted, "{label} at {at_ms}");
                assert_eq!(fields(&ended, &mute_fields), json!([false, 0, 0]), "{label} at {at_ms}");
            }
        }
    });
}

#[test]
fn mute_saves_its_start_time_in_muted_at_unmute_clears_it_and_pending_json_keeps_only_a_valid_value() {
    run(async {
        let marks = Marks::memory();
        let mut row = marks.scan_at(NOW, "idle", json!({})).await;
        assert_eq!(marks.record(&["mutedAt"]), json!([0]));
        marks.mute(&mut row, ALWAYS, NOW + 3).await;
        assert_eq!(marks.record(&["mutedAt"]), json!([NOW + 3]));
        marks.mute(&mut row, Some(NOW + HOUR), NOW - 7).await;
        assert_eq!(marks.record(&["mutedAt"]), json!([NOW - 7]));
        marks.apply(&mut row, NOW as f64);
        assert_eq!(fields(&row, &["muted", "mutedAtMs", "mutedUntilMs"]), json!([true, NOW - 7, NOW + HOUR]));
        marks.apply(&mut row, (NOW + HOUR) as f64);
        assert_eq!(fields(&row, &["muted", "mutedAtMs"]), json!([false, 0]));
        marks.mute(&mut row, OFF, NOW).await;
        assert_eq!(marks.record(&["mutedAt"]), json!([0]));

        let folder = temp();
        let file = at(&folder, "pending.json");
        let saving = Marks::at(&file);
        let mut saving_row = saving.scan_at(NOW, "idle", json!({})).await;
        saving.mute(&mut saving_row, Some(NOW + HOUR), NOW - 7).await;
        let saved = parse(&file);
        assert_eq!(saved["records"][ID]["mutedAt"], NOW - 7);
        let loaded = Marks::at(&file);
        assert_eq!(fields(&loaded.scan_at(NOW, "idle", json!({})).await, &["mutedAtMs"]), json!([NOW - 7]));
        assert_eq!(loaded.record(&["mutedAt"]), json!([NOW - 7]));
        for (muted, muted_at) in
            [(1, json!(-1)), (1, json!(3.5)), (1, json!("5")), (1, json!(null)), (0, json!(NOW - 7))]
        {
            write_record(&file, &saved, &json!({ "muted": muted, "mutedAt": muted_at }));
            let invalid = Marks::at(&file);
            let row = invalid.scan_at(NOW, "idle", json!({})).await;
            assert_eq!(invalid.record(&["mutedAt"]), json!([0]), "{muted} {muted_at}");
            assert_eq!(fields(&row, &["mutedAtMs"]), json!([0]), "{muted} {muted_at}");
            assert_eq!(invalid.warning(), None, "{muted} {muted_at}");
        }
        saving.mute(&mut saving_row, OFF, NOW).await;
        assert_eq!(parse(&file)["records"][ID].get("mutedAt"), None);
    });
}

#[test]
fn observe_makes_the_end_of_the_earliest_active_timed_mute_the_next_status_check_when_it_is_earlier() {
    run(async {
        let marks = Marks::memory();
        let next = async |at_ms: i64, built: Option<i64>| {
            let mut board = live(at_ms, &["a", "b", "c"]);
            if let Some(built) = built {
                board.hidden.next_status_check_at_ms = built as f64;
            }
            marks.scan_board(board).await.hidden.next_status_check_at_ms
        };
        let mut first = marks.scan_board(live(NOW, &["a", "b", "c"])).await;
        assert_eq!(first.hidden.next_status_check_at_ms, f64::INFINITY);
        for (row, until) in first.threads.iter_mut().zip([NOW + 2 * HOUR, NOW + HOUR, 0]) {
            marks.mute(row, Some(until), NOW).await;
        }
        assert_eq!(next(NOW, None).await, (NOW + HOUR) as f64);
        assert_eq!(next(NOW, Some(NOW + 3 * HOUR)).await, (NOW + HOUR) as f64);
        assert_eq!(next(NOW, Some(NOW + 60_000)).await, (NOW + 60_000) as f64);
        // An expired end and an Always mute add nothing.
        assert_eq!(next(NOW + HOUR, None).await, (NOW + 2 * HOUR) as f64);
        assert_eq!(next(NOW + 2 * HOUR, None).await, f64::INFINITY);
    });
}

#[test]
fn pending_json_keeps_a_timed_mute_and_loads_invalid_end_times_as_0() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let mut row = marks.scan_at(NOW, "idle", json!({})).await;
        assert_eq!(marks.record(&["mutedUntil"]), json!([0]));
        marks.mute(&mut row, Some(NOW + HOUR), NOW).await;
        let saved = parse(&file);
        assert_eq!(saved["records"][ID]["mutedUntil"], NOW + HOUR);
        let loaded = Marks::at(&file);
        let active = loaded.scan_at(NOW, "idle", json!({})).await;
        assert_eq!(loaded.record(&["mutedUntil"]), json!([NOW + HOUR]));
        assert_eq!(fields(&active, &["muted", "mutedUntilMs"]), json!([true, NOW + HOUR]));
        let cases = [
            (1, json!(-1)),
            (1, json!("3600000")),
            (1, json!(3_600_000.5)),
            (1, json!(9_007_199_254_740_992_i64)),
            (1, json!(0)),
            (1, json!(null)),
            (0, json!(NOW + HOUR)),
        ];
        for (muted, until) in cases {
            write_record(&file, &saved, &json!({ "muted": muted, "mutedUntil": until }));
            let invalid = Marks::at(&file);
            let row = invalid.scan_at(NOW, "idle", json!({})).await;
            assert_eq!(invalid.record(&["mutedUntil"]), json!([0]), "{muted} {until}");
            assert_eq!(fields(&row, &["muted", "mutedUntilMs"]), json!([muted == 1, 0]), "{muted} {until}");
            assert_eq!(invalid.warning(), None, "{muted} {until}");
        }
        marks.mute(&mut row, OFF, NOW).await;
        assert_eq!(parse(&file)["records"][ID].get("mutedUntil"), None);
    });
}

#[test]
fn unmute_clears_a_timed_mute_and_a_new_mute_replaces_its_end() {
    run(async {
        let marks = timed_marks(NOW + HOUR).await;
        let mut row = marks.scan_at(NOW, "idle", json!({})).await;
        for end in [NOW + 8 * HOUR, NOW + HOUR, 0] {
            marks.mute(&mut row, Some(end), NOW).await;
            marks.apply(&mut row, NOW as f64);
            assert_eq!(marks.record(&["muted", "mutedUntil"]), json!([1, end]));
            assert_eq!(fields(&row, &["muted", "mutedUntilMs"]), json!([true, end]));
        }
        marks.mute(&mut row, Some(NOW + HOUR), NOW).await;
        marks.mute(&mut row, OFF, NOW).await;
        assert_eq!(marks.record(&["muted", "mutedUntil"]), json!([0, 0]));
        assert_eq!(fields(&row, &["muted", "mutedUntilMs"]), json!([false, 0]));
    });
}

#[test]
fn prune_keeps_an_unseen_active_timed_mute_but_drops_it_at_its_end() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let old = |until: i64| with(&record(), &json!({ "lastSeen": NOW - 31 * DAY, "muted": 1, "mutedUntil": until }));
        let records = json!({ "active": old(NOW + HOUR), "ended": old(NOW - 1), "boundary": old(NOW) });
        write_state(&file, &json!({ "version": 1, "records": records }));
        let marks = Marks::at(&file);
        live_scan(&marks, NOW, &[], None).await;
        assert_eq!(marks.ids(), ["active"]);
        assert_eq!(marks.record_of("active", &["mutedUntil"]), json!([NOW + HOUR]));
        live_scan(&marks, NOW + HOUR, &[], None).await;
        assert!(marks.ids().is_empty());
    });
}

#[test]
fn a_record_that_asb_did_not_see_for_30_days_goes_and_a_pin_a_mark_the_drawer_mute_or_a_discard_keeps_it() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let old = |extra: Value| with(&with(&record(), &json!({ "lastSeen": NOW - 31 * DAY })), &extra);
        let records = json!({
            "plain": old(json!({})),
            "working": old(json!({ "working": 1 })),
            "read": old(json!({ "seen": 9, "pending": 9, "ack": 9 })),
            "pinned": old(json!({})),
            "manual": old(json!({ "manual": 1 })),
            "drawer": old(json!({ "drawer": 1 })),
            "muted": old(json!({ "muted": 1 })),
            "discard": old(json!({ "discard": 1 })),
            "retained": old(json!({ "retained": "observed-completion" })),
            "unread": old(json!({ "seen": 5, "pending": 5 })),
            "question": old(json!({ "questionSeen": 3 })),
            "native": old(json!({ "nativeAt": 3 })),
            "recent": old(json!({ "lastSeen": NOW - 29 * DAY })),
        });
        write_state(
            &file,
            &json!({ "version": 1, "persistentUnread": true, "pinnedOrder": ["pinned"], "records": records }),
        );
        let marks = Marks::at(&file);
        let board = live_scan(&marks, NOW, &["live"], None).await;
        let mut kept = names(&[
            "discard", "drawer", "live", "manual", "muted", "native", "pinned", "question", "recent", "retained",
            "unread",
        ]);
        assert_eq!(saved_ids(&file), kept);
        assert_eq!(marks.ids(), kept);
        assert_eq!(pins_of(&board), ["pinned"]);
        assert_eq!(state_warning(&board), None);
        // A kept record keeps its marks and its old time of sight. A record that is 29 days old goes 2 days later.
        assert_eq!(
            record_fields(&parse(&file), "unread", &["seen", "pending", "ack", "lastSeen"]),
            json!([5, 5, 0, NOW - 31 * DAY])
        );
        live_scan(&marks, NOW + 2 * DAY, &["live"], None).await;
        kept.retain(|id| id != "recent");
        assert_eq!(saved_ids(&file), kept);
    });
}

#[test]
fn a_record_from_an_older_asb_with_no_time_of_sight_stays_for_30_days_from_the_first_load() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let legacy = with(&record(), &json!({ "seen": 1 }));
        write_state(
            &file,
            &json!({ "version": 1, "persistentUnread": true, "pinnedOrder": [], "records": { "legacy": legacy } }),
        );
        let marks = Marks::at(&file);
        live_scan(&marks, NOW, &["live"], None).await;
        assert_eq!(marks.record_of("legacy", &["lastSeen"]), json!([NOW]));
        live_scan(&marks, NOW + 29 * DAY, &["live"], None).await;
        assert_eq!(marks.ids(), ["legacy", "live"]);
        live_scan(&marks, NOW + 31 * DAY, &["live"], None).await;
        assert_eq!(saved_ids(&file), ["live"]);
    });
}

#[test]
fn a_scan_moves_the_time_of_sight_to_the_start_of_the_utc_day_at_most_once_a_day() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let midnight = NOW / DAY * DAY;
        live_scan(&marks, NOW, &["live"], None).await;
        let first = fs::read_to_string(&file).unwrap();
        assert_eq!(parse(&file)["records"]["live"]["lastSeen"], midnight);
        // `NOW` is 14:00 UTC: the UTC day goes on for 10 hours.
        for offset in [2_000, HOUR, 9 * HOUR] {
            live_scan(&marks, NOW + offset, &["live"], None).await;
            assert_eq!(fs::read_to_string(&file).unwrap(), first, "{offset}");
        }
        assert_eq!(marks.write_count(), 1);
        live_scan(&marks, NOW + 10 * HOUR, &["live"], None).await;
        assert_eq!(parse(&file)["records"]["live"]["lastSeen"], midnight + DAY);
        assert_eq!(marks.write_count(), 2);
        // 'daily' is seen each day, 'gap' only on the first day.
        let other = at(&folder, "other.json");
        let days = Marks::at(&other);
        live_scan(&days, NOW, &["daily", "gap"], None).await;
        for day in 1..=40 {
            live_scan(&days, NOW + day * DAY, &["daily"], None).await;
        }
        assert_eq!(saved_ids(&other), ["daily"]);
    });
}

#[test]
fn rows_that_appeared_at_different_times_move_their_time_of_sight_in_one_write_a_day() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        live_scan(&marks, NOW, &["a"], None).await;
        live_scan(&marks, NOW + 1000, &["a", "b"], None).await;
        live_scan(&marks, NOW + 5000, &["a", "b", "c"], None).await;
        assert_eq!(marks.write_count(), 3);
        for scan in 0..5 {
            live_scan(&marks, NOW + 10 * HOUR + scan * 2000, &["a", "b", "c"], None).await;
        }
        assert_eq!(marks.write_count(), 4);
        for id in ["a", "b", "c"] {
            assert_eq!(parse(&file)["records"][id]["lastSeen"], NOW / DAY * DAY + DAY);
        }
    });
}

#[test]
fn the_records_of_a_machine_that_left_the_group_go_with_their_pins_and_nothing_goes_while_the_members_are_not_known() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let [a_one, a_two, b_one, b_two, b_only] =
            [format!("m:{A}:one"), format!("m:{A}:two"), format!("m:{B}:one"), format!("m:{B}:two"), format!("m:{B}")];
        let marks = Marks::at(&file);
        live_scan(&marks, NOW, &[&a_one, &a_two, &b_one, "codex:local", &b_only], None).await;
        marks.pin(&b_one, true).await.unwrap();
        marks.pin(&a_one, true).await.unwrap();
        // A row with no record gets none.
        marks.unread(&b_two).await;
        let pins = || parse(&file)["pinnedOrder"].clone();
        // The rows are not in the next dashboards, so only the member rule can drop their records.
        live_scan(&marks, NOW + 1000, &["live"], None).await;
        let all = names(&[&a_one, &a_two, &b_one, &b_only, "codex:local", "live"]);
        assert_eq!(marks.ids(), all);
        let present = live_scan(&marks, NOW + 2000, &["live"], Some(&[A, C])).await;
        assert_eq!(marks.ids(), names(&[&a_one, &a_two, &b_only, "codex:local", "live"]));
        assert_eq!(pins_of(&present), [a_one.as_str()]);
        assert_eq!(pins(), json!([a_one]));
        // A row that is still in the scan keeps its record, also when its machine is not in the list.
        live_scan(&marks, NOW + 3000, &[&a_one], Some(&[B])).await;
        assert_eq!(saved_ids(&file), names(&[&a_one, &b_only, "codex:local", "live"]));
        assert_eq!(pins(), json!([a_one]));
        live_scan(&marks, NOW + 4000, &["live"], Some(&[B])).await;
        assert_eq!(saved_ids(&file), names(&[&b_only, "codex:local", "live"]));
        assert_eq!(pins(), json!([]));
    });
}

#[test]
fn with_no_group_the_records_and_pins_of_the_old_members_go_at_the_next_scan_and_before_the_group_loads_they_stay() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let member = format!("m:{A}:one");
        let marks = Marks::at(&file);
        live_scan(&marks, NOW, &[&member, "codex:local"], Some(&[A])).await;
        marks.pin(&member, true).await.unwrap();
        marks.pin("codex:local", true).await.unwrap();
        let both = names(&[&member, "codex:local"]);
        let before = live_scan(&marks, NOW + 1000, &["codex:local"], None).await;
        assert_eq!(marks.ids(), both);
        assert_eq!(names(&pins_of(&before)), both);
        assert_eq!(saved_ids(&file), both);
        let after = live_scan(&marks, NOW + 2000, &["codex:local"], Some(&[])).await;
        assert_eq!(marks.ids(), ["codex:local"]);
        assert_eq!(pins_of(&after), ["codex:local"]);
        assert_eq!(saved_ids(&file), ["codex:local"]);
        assert_eq!(parse(&file)["pinnedOrder"], json!(["codex:local"]));
    });
}

#[test]
fn a_scan_that_changes_nothing_writes_nothing() {
    run(async {
        let folder = temp();
        let marks = Marks::at(&at(&folder, "pending.json"));
        const STATES: [&str; 4] = ["idle", "working", "waiting", "unknown"];
        let row = |index: usize| {
            let id = if index.is_multiple_of(5) { format!("m:{A}:row-{index}") } else { format!("row-{index}") };
            let native = if index.is_multiple_of(3) { json!(index.is_multiple_of(2)) } else { json!(null) };
            json!({ "id": id, "state": STATES[index % 4], "nativeUnread": native,
                "archived": index.is_multiple_of(17), "completionAtMs": index * 1000, "questionPending": index.is_multiple_of(11) })
        };
        let rows: Vec<Value> = (0..200).map(row).collect();
        let members = HashSet::from([A.to_owned()]);
        marks.scan_board(board_of(NOW, &rows)).await;
        marks.observe(&mut board_of(NOW + 2000, &rows), Some(&members)).await;
        let writes = marks.write_count();
        marks.observe(&mut board_of(NOW + 4000, &rows), Some(&members)).await;
        assert_eq!(marks.write_count(), writes);
    });
}

/// What ASB 1.10.0 makes of one record in pending.json. This is its loader (`PendingTracker.load` in src/switchboard.mjs at the tag v1.10.0),
/// copied. It gives null for a record that this loader rejects, and a null `lastSeen` for a record that gets the time of the load.
fn load_as_v110(record: &Value) -> Value {
    let number =
        |name: &str| record.get(name).filter(|value| value.as_f64().is_some_and(|value| value >= 0.0)).cloned();
    let one = |name: &str| json!(i32::from(record[name] == 1));
    let mut loaded = serde_json::Map::new();
    for name in ["seen", "working", "pending", "ack"] {
        let Some(value) = number(name) else { return Value::Null };
        loaded.insert(name.into(), value);
    }
    let is_known =
        ["native-unread", "observed-completion", "observed-failure"].iter().any(|name| record["retained"] == *name);
    loaded.insert("retained".into(), if is_known { record["retained"].clone() } else { json!("") });
    loaded.insert("pendingKind".into(), json!(if record["pendingKind"] == "failed" { "failed" } else { "" }));
    for name in [
        "questionSeen",
        "questionAck",
        "nativeAt",
        "nativeAck",
        "nativeSeen",
        "discardedAt",
        "discardStart",
        "discardEnd",
        "drawerSeen",
    ] {
        loaded.insert(name.into(), number(name).unwrap_or(json!(0)));
    }
    for name in ["manual", "discard", "discardNative", "drawer", "muted"] {
        loaded.insert(name.into(), one(name));
    }
    loaded.insert("lastSeen".into(), number("lastSeen").unwrap_or(Value::Null));
    Value::Object(loaded)
}

/// The fields of a record that ASB 1.10.0 does not know.
const NEWER: [&str; 7] =
    ["discardNext", "actionSeen", "actionAck", "mutedUntil", "mutedAt", "drawerAsk", "drawerUntil"];

#[test]
fn pending_json_has_no_field_that_holds_its_default_and_it_keeps_the_fields_that_asb_1_10_0_needs() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let zero = json!({ "seen": 0, "working": 0, "pending": 0, "ack": 0, "manual": 0, "retained": "", "pendingKind": "",
            "questionSeen": 0, "questionAck": 0, "actionSeen": 0, "actionAck": 0, "nativeAt": 0, "nativeAck": 0,
            "nativeSeen": 0, "discard": 0, "discardNext": 0, "discardedAt": 0, "discardStart": 0, "discardEnd": 0,
            "discardNative": 0, "drawer": 0, "drawerSeen": 0, "drawerAsk": 0, "muted": 0, "lastSeen": 0 });
        let rich = json!({ "seen": 500, "working": 1, "pending": 400, "ack": 300, "manual": 1, "retained": "observed-failure",
            "pendingKind": "failed", "questionSeen": 7, "questionAck": 5, "actionSeen": 16, "actionAck": 15, "nativeAt": 9,
            "nativeAck": 8, "nativeSeen": 1, "discard": 1, "discardNext": 1, "discardedAt": 11, "discardStart": 12,
            "discardEnd": 13, "discardNative": 1, "drawer": 1, "drawerSeen": 14, "drawerAsk": 6, "muted": 1,
            "lastSeen": NOW });
        let some = with(&zero, &json!({ "seen": 20, "retained": "native-unread", "nativeAt": 3, "lastSeen": NOW }));
        // A file in the full form, as an older ASB wrote it.
        write_state(
            &file,
            &json!({ "version": 1, "persistentUnread": false, "pinnedOrder": ["some", "rich"],
                "records": { "rich": rich, "zero": zero, "some": some } }),
        );
        let marks = Marks::at(&file);
        marks.unread("zero").await;
        let state = parse(&file);
        let keys: Vec<&String> = state.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["version", "records", "pinnedOrder", "persistentUnread"]);
        assert_eq!(state["pinnedOrder"], json!(["some", "rich"]));
        assert_eq!(state["persistentUnread"], false);
        // The five fields stay also with the value 0. Every other field is there only with a value that is not its default.
        let records = &state["records"];
        assert_eq!(
            records["zero"],
            json!({ "seen": 0, "working": 0, "pending": 0, "ack": 0, "manual": 1, "lastSeen": 0 })
        );
        assert_eq!(
            records["some"],
            json!({ "seen": 20, "working": 0, "pending": 0, "ack": 0, "retained": "native-unread", "nativeAt": 3,
                "lastSeen": NOW })
        );
        assert_eq!(records["rich"], rich);
        assert!(!fs::read_to_string(&file).unwrap().contains(r#""""#));
        // This ASB and ASB 1.10.0 read the same records as from the full form (with the one change that the call made).
        let expected = json!({ "rich": rich, "zero": with(&zero, &json!({ "manual": 1 })), "some": some });
        let loaded = Marks::at(&file);
        loaded.load().await;
        assert_eq!(loaded.warning(), None);
        for (id, expected) in expected.as_object().unwrap() {
            assert_eq!(with(&zero, &loaded.state()["records"][id]), *expected, "{id}");
            assert_eq!(load_as_v110(&records[id]), load_as_v110(expected), "{id}");
            let mut known = expected.clone();
            known.as_object_mut().unwrap().retain(|name, _| !NEWER.contains(&&**name));
            assert_eq!(load_as_v110(&records[id]), known, "{id}");
        }
        // A file of 1300 idle records is under half of the full form.
        let many_file = at(&folder, "many.json");
        let many = Marks::at(&many_file);
        let ids: Vec<String> = (0..1300).map(|index| format!("0a1b2c3d-4e5f-4a6b-8c7d-{index:012}")).collect();
        live_scan(&many, NOW, &ids.iter().map(String::as_str).collect::<Vec<_>>(), None).await;
        let newest = with(&zero, &json!({ "mutedUntil": 0, "mutedAt": 0, "drawerUntil": 0 }));
        let mut full = many.state();
        for record in full["records"].as_object_mut().unwrap().values_mut() {
            *record = with(&newest, record);
        }
        let (small, full) = (fs::metadata(&many_file).unwrap().len(), js::stringify(&full).len());
        assert!(small < full as u64 / 2, "{small} of {full}");
    });
}

#[test]
fn a_waiting_drawer_card_keeps_drawer_ask_its_mute_and_its_discard_fields_apart_through_a_save_and_a_load() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let waiting = || json!({ "questionPending": true, "@question": 100 });
        marks.scan("working", json!({})).await;
        marks.discard(&mut marks.scan("working", json!({})).await, true, false).await.unwrap();
        let mut row = marks.scan("waiting", waiting()).await;
        marks.drawer(&mut row, ALWAYS).await.unwrap();
        marks.mute(&mut row, Some(NOW + HOUR), NOW).await;
        let names = ["drawer", "drawerAsk", "muted", "mutedUntil", "mutedAt", "discard", "questionSeen"];
        let saved = json!([1, 100, 1, NOW + HOUR, NOW, 1, 100]);
        assert_eq!(marks.record(&names), saved);
        let loaded = Marks::at(&file);
        let again = loaded.scan("waiting", waiting()).await;
        assert_eq!(loaded.record(&names), saved);
        // In the drawer and muted: no question attention, not Pending. Discard does not apply to a Waiting row.
        assert_eq!(
            fields(&again, &["drawer", "muted", "questionAttention", "pending", "discardResult"]),
            json!([true, true, false, false, false])
        );
    });
}
