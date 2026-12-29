//! `test/switchboard.test.mjs`: Mark read when done (Discard) of the current task and of the next one.

use super::switchboard::{launch, prompt, result, thinking};
use super::*;

/// The scan of a Codex chat with these records.
async fn scan(marks: &Marks, events: &[Value], extra: Value) -> Row {
    marks.scan_board(discard_board(events, &extra, &[])).await.threads.remove(0)
}

fn discard_board(events: &[Value], extra: &Value, children: &[Value]) -> Board {
    let threads: Vec<Value> = [with(&codex(events), extra)].iter().chain(children).cloned().collect();
    built(&threads, NOW + 1000)
}

fn started(offset: i64) -> Value {
    codex_event("task_started", offset)
}

fn completed(offset: i64) -> Value {
    codex_event("task_complete", offset)
}

fn failed(offset: i64) -> Value {
    let error = json!({ "type": "task_complete", "error": { "message": "Synthetic error" } });
    json!({ "timestamp": iso(NOW + offset), "payload": error })
}

fn idle_events() -> Vec<Value> {
    vec![started(-100), completed(-50)]
}

/// Arms the next task of an Idle chat.
async fn arm_next(marks: &Marks, events: &[Value]) -> Row {
    let mut row = scan(marks, events, json!({})).await;
    assert_eq!(fields(&row, &["state"]), json!(["idle"]));
    marks.discard(&mut row, true, true).await.unwrap();
    row
}

#[test]
fn discard_is_one_shot_and_suppresses_only_the_armed_successful_end_including_persistent_unread() {
    run(async {
        for persistent in [false, true] {
            for native_unread in [json!(null), json!(false), json!(true)] {
                let marks = Marks::memory();
                let extra = || json!({ "nativeUnread": native_unread });
                let mut events = vec![started(0)];
                let mut working = marks.scan_board(discard_board(&events, &extra(), &[])).await;
                marks.persistent(persistent, &mut working).await;
                let row = &mut working.threads[0];
                marks.discard(row, true, false).await.unwrap();
                assert_eq!(fields(row, &["discardResult", "unread", "pending"]), json!([true, false, false]));
                events.push(completed(10));
                assert_eq!(
                    fields(
                        &scan(&marks, &events, extra()).await,
                        &["state", "discardResult", "unread", "pending", "retainedUnread", "nativeUnread"]
                    ),
                    json!(["idle", false, false, false, false, native_unread])
                );
                events.push(started(20));
                assert_eq!(fields(&scan(&marks, &events, extra()).await, &["discardResult"]), json!([false]));
                events.push(completed(30));
                assert_eq!(
                    fields(&scan(&marks, &events, extra()).await, &["pending"]),
                    json!([native_unread != false || persistent])
                );
            }
        }
    });
}

#[test]
fn discard_preserves_failed_question_and_manual_attention_and_cancellation_stays_passive() {
    run(async {
        for persistent in [false, true] {
            let marks = Marks::memory();
            let mut events = vec![started(-100)];
            let mut working = marks.scan_board(discard_board(&events, &json!({}), &[])).await;
            marks.persistent(persistent, &mut working).await;
            marks.discard(&mut working.threads[0], true, false).await.unwrap();
            events.push(codex_question("request_user_input_async", "discard-question"));
            assert_eq!(
                fields(
                    &scan(&marks, &events, json!({})).await,
                    &["discardResult", "questionAttention", "pending", "unread"]
                ),
                json!([true, true, true, false])
            );
            events.push(failed(10));
            assert_eq!(
                fields(
                    &scan(&marks, &events, json!({})).await,
                    &["discardResult", "failedAttention", "pending", "lastOutcome"]
                ),
                json!([false, true, true, "failed"])
            );
            events.push(started(20));
            let mut again = scan(&marks, &events, json!({})).await;
            marks.discard(&mut again, true, false).await.unwrap();
            events.push(completed(30));
            let kept = scan(&marks, &events, json!({})).await;
            assert_eq!(fields(&kept, &["failedAttention", "pending"]), json!([true, true]));
            marks.read(ID).await;
            events.push(started(40));
            let mut manual = scan(&marks, &events, json!({})).await;
            marks.unread(ID).await;
            marks.discard(&mut manual, true, false).await.unwrap();
            events.push(completed(50));
            assert_eq!(
                fields(
                    &scan(&marks, &events, json!({})).await,
                    &["manualUnread", "unread", "pending", "discardResult"]
                ),
                json!([true, true, true, false])
            );
            marks.read(ID).await;
            events.push(started(60));
            let mut stop = scan(&marks, &events, json!({})).await;
            marks.discard(&mut stop, true, false).await.unwrap();
            events.push(codex_event("turn_aborted", 70));
            assert_eq!(
                fields(&scan(&marks, &events, json!({})).await, &["lastOutcome", "pending", "unread", "discardResult"]),
                json!(["stopped", false, false, false])
            );
        }
    });
}

#[test]
fn discard_survives_reload_waiting_and_unknown_validates_numeric_state_and_clears_on_untimestamped_idle() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let mut working = scan(&marks, &[started(-100)], json!({})).await;
        marks.discard(&mut working, true, false).await.unwrap();
        let restart = Marks::at(&file);
        let events = [started(-100), codex_question("request_user_input", "blocking-discard")];
        assert_eq!(fields(&scan(&restart, &events, json!({})).await, &["state"]), json!(["waiting"]));
        assert_eq!(restart.record(&["discard"]), json!([1]));
        let unknown = restart.scan_board(built(&[codex(&[started(-100)])], NOW + 7 * HOUR)).await;
        assert_eq!(fields(&unknown.threads[0], &["state"]), json!(["unknown"]));
        assert_eq!(restart.record(&["discard"]), json!([1]));
        let idle = restart.scan("idle", json!({ "nativeUnread": true })).await;
        assert_eq!(restart.record(&["discard"]), json!([0]));
        assert_eq!(fields(&idle, &["discardResult", "pending"]), json!([false, true]));
        let mut saved = parse(&file);
        assert_eq!(saved["version"], 1);
        let names = ["discard", "discardedAt", "discardStart", "discardNative"];
        for name in names.iter().chain(&["discardEnd"]) {
            assert!(saved["records"][ID].get(*name).is_none_or(Value::is_number), "{name}");
        }
        for (name, value) in names.iter().zip([json!("1"), json!(-1), json!("private"), json!(3)]) {
            saved["records"][ID][*name] = value;
        }
        fs::write(&file, js::stringify(&saved)).unwrap();
        let invalid = Marks::at(&file);
        invalid.load().await;
        assert_eq!(invalid.record(&names), json!([0, 0, 0, 0]));
    });
}

#[test]
fn discard_follows_the_linked_group_keeps_a_late_first_child_and_does_not_carry_through_an_end_start_gap() {
    run(async {
        let child_id = ID.replace("4000", "4001");
        let child = |events: &[Value], created_at: i64| {
            let extra = json!({ "id": child_id, "isSubagent": true, "parentThreadId": ID, "threadSource": "subagent",
                "createdAtMs": created_at });
            with(&codex(events), &extra)
        };
        let scan = async |marks: &Marks, root: &[Value], child: &Value| {
            let board = discard_board(root, &json!({}), std::slice::from_ref(child));
            marks.scan_board(board).await.threads.remove(0)
        };
        let marks = Marks::memory();
        let mut root = vec![started(-100)];
        let mut children = vec![started(-90)];
        let mut working = scan(&marks, &root, &child(&children, NOW - 95)).await;
        marks.discard(&mut working, true, false).await.unwrap();
        root.push(completed(-80));
        assert_eq!(
            fields(
                &scan(&marks, &root, &child(&children, NOW - 95)).await,
                &["state", "workingSinceMs", "discardResult"]
            ),
            json!(["working", NOW - 90, true])
        );
        children.extend([completed(-70), started(-60)]);
        assert_eq!(
            fields(&scan(&marks, &root, &child(&children, NOW - 95)).await, &["state", "discardResult", "pending"]),
            json!(["working", false, false])
        );
        children.push(completed(-50));
        let ended = scan(&marks, &root, &child(&children, NOW - 95)).await;
        assert_eq!(fields(&ended, &["completionAttention"]), json!([true]));

        let late = Marks::memory();
        let mut root = vec![started(0)];
        let missing = child(&[], NOW + 1);
        let mut initial = scan(&late, &root, &missing).await;
        late.discard(&mut initial, true, false).await.unwrap();
        root.push(completed(10));
        assert_eq!(fields(&scan(&late, &root, &missing).await, &["state"]), json!(["unknown"]));
        for created_at in [NOW + 1, 0] {
            let row = scan(&late, &root, &child(&[started(20)], created_at)).await;
            assert_eq!(fields(&row, &["discardResult"]), json!([true]), "{created_at}");
        }
        root.push(started(30));
        let row = scan(&late, &root, &child(&[started(20)], 0)).await;
        assert_eq!(fields(&row, &["discardResult"]), json!([false]));

        let gap = Marks::memory();
        let mut first = super::switchboard_discard::scan(&gap, &[started(0)], json!({})).await;
        gap.discard(&mut first, true, false).await.unwrap();
        let events = [started(0), completed(10), started(20)];
        assert_eq!(
            fields(
                &super::switchboard_discard::scan(&gap, &events, json!({})).await,
                &["state", "discardResult", "pending"]
            ),
            json!(["working", false, false])
        );
    });
}

#[test]
fn an_old_discard_native_mask_cannot_hide_a_same_time_or_later_failed_end() {
    run(async {
        for offset in [10, 30] {
            let marks = Marks::memory();
            let native = |is_unread: bool| json!({ "nativeUnread": is_unread });
            let mut events = vec![started(0)];
            let mut working = scan(&marks, &events, native(false)).await;
            marks.discard(&mut working, true, false).await.unwrap();
            events.push(completed(10));
            scan(&marks, &events, native(false)).await;
            assert_eq!(marks.record(&["discardNative"]), json!([0]));
            events.extend([started(20), failed(offset)]);
            assert_eq!(
                fields(
                    &scan(&marks, &events, native(true)).await,
                    &["lastOutcome", "nativeAttention", "pending", "unread"]
                ),
                json!(["failed", true, true, true])
            );
            if offset > 10 {
                assert_eq!(marks.record(&["discardedAt"]), json!([0]));
            }
        }
    });
}

#[test]
fn claude_cached_root_end_and_start_evidence_clears_discard_across_a_missed_idle_without_changing_native_fields() {
    run(async {
        let home = ClaudeHome::new(ID);
        let marks = Marks::memory();
        home.append_root(&[prompt(0)]);
        let (_, mut first) = home.scan(&marks, NOW + 100).await;
        marks.discard(&mut first, true, false).await.unwrap();
        home.append_root(&[result(10), prompt(20)]);
        assert_eq!(
            fields(&home.scan(&marks, NOW + 100).await.1, &["state", "discardResult", "pending", "nativeUnread"]),
            json!(["working", false, false, null])
        );
        home.append_root(&[result(30)]);
        assert_eq!(fields(&home.scan(&marks, NOW + 100).await.1, &["completionAttention"]), json!([true]));
    });
}

#[test]
fn claude_late_linked_starts_and_child_only_gaps_retain_the_timer_and_one_shot_discard_semantics() {
    run(async {
        let home = ClaudeHome::new(ID);
        let marks = Marks::memory();
        home.append_root(&[&[prompt(0)][..], &launch(1, "linked")].concat());
        let (_, mut first) = home.scan(&marks, NOW + 100).await;
        marks.discard(&mut first, true, false).await.unwrap();
        home.append_root(&[result(10)]);
        assert_eq!(fields(&home.scan(&marks, NOW + 100).await.1, &["state"]), json!(["unknown"]));
        assert_eq!(marks.record_of(first.text(key::ID), &["discard"]), json!([1]));
        home.append_child("linked", &[thinking(20)]);
        assert_eq!(
            fields(&home.scan(&marks, NOW + 100).await.1, &["state", "discardResult", "workingSinceMs"]),
            json!(["working", true, NOW])
        );
        home.append_child("linked", &[result(30), prompt(40)]);
        assert_eq!(
            fields(&home.scan(&marks, NOW + 100).await.1, &["state", "discardResult", "pending", "workingSinceMs"]),
            json!(["working", false, false, NOW])
        );
        home.append_child("linked", &[result(50)]);
        // The child log ended without a task notification: the group ends after 10 s.
        assert_eq!(fields(&home.scan(&marks, NOW + 100).await.1, &["state"]), json!(["working"]));
        assert_eq!(fields(&home.scan(&marks, NOW + 10_051).await.1, &["completionAttention"]), json!([true]));
    });
}

#[test]
fn claude_cached_evidence_a_next_task_arm_survives_idle_scans_follows_the_new_task_and_discards_its_result() {
    run(async {
        let home = ClaudeHome::new(ID);
        let marks = Marks::memory();
        let scan = async |records: &[Value]| {
            home.append_root(records);
            home.scan(&marks, NOW + 100).await.1
        };
        let mut first = scan(&[prompt(0), result(10)]).await;
        assert_eq!(fields(&first, &["state"]), json!(["idle"]));
        marks.discard(&mut first, true, true).await.unwrap();
        assert_eq!(fields(&scan(&[]).await, &["discardResult"]), json!([true]));
        assert_eq!(fields(&scan(&[prompt(20)]).await, &["state", "discardResult"]), json!(["working", true]));
        assert_eq!(
            fields(&scan(&[result(30)]).await, &["state", "discardResult", "completionAttention", "pending"]),
            json!(["idle", false, false, false])
        );
        // The next task after the discarded one is normal.
        assert_eq!(fields(&scan(&[prompt(40)]).await, &["discardResult"]), json!([false]));
        assert_eq!(fields(&scan(&[result(50)]).await, &["completionAttention"]), json!([true]));
    });
}

#[test]
fn a_task_that_starts_and_ends_between_two_scans_is_the_armed_task_of_a_next_task_arm() {
    run(async {
        let marks = Marks::memory();
        let mut events = idle_events();
        arm_next(&marks, &events).await;
        events.extend([started(0), completed(10)]);
        assert_eq!(
            fields(&scan(&marks, &events, json!({})).await, &["state", "discardResult", "unread", "pending"]),
            json!(["idle", false, false, false])
        );
        assert_eq!(marks.record(&["discard", "discardNext", "discardedAt"]), json!([0, 0, NOW + 10]));

        // A second task that runs when ASB scans again is not armed.
        let second = Marks::memory();
        let mut events = idle_events();
        arm_next(&second, &events).await;
        events.extend([started(0), completed(10), started(20)]);
        assert_eq!(
            fields(&scan(&second, &events, json!({})).await, &["state", "discardResult", "pending"]),
            json!(["working", false, false])
        );
        events.push(completed(30));
        assert_eq!(fields(&scan(&second, &events, json!({})).await, &["completionAttention"]), json!([true]));
    });
}

#[test]
fn a_next_task_arm_keeps_its_failed_dot_and_its_stop_square_and_the_arm_clears_in_each_case() {
    run(async {
        for seen_working in [true, false] {
            for (kind, end) in [("failed", failed(10)), ("stopped", codex_event("turn_aborted", 10))] {
                let marks = Marks::memory();
                let mut events = idle_events();
                arm_next(&marks, &events).await;
                events.push(started(0));
                if seen_working {
                    assert_eq!(fields(&scan(&marks, &events, json!({})).await, &["discardResult"]), json!([true]));
                }
                events.push(end);
                let is_failed = kind == "failed";
                assert_eq!(
                    fields(
                        &scan(&marks, &events, json!({})).await,
                        &["lastOutcome", "discardResult", "failedAttention", "pending"]
                    ),
                    json!([kind, false, is_failed, is_failed]),
                    "{seen_working}"
                );
                assert_eq!(marks.record(&["discard", "discardNext"]), json!([0, 0]));
            }
        }
        // A muted row keeps a failed end that a next-task arm covers: it shows when the mute ends.
        let muted = Marks::memory();
        let mut events = idle_events();
        let mut idle = arm_next(&muted, &events).await;
        muted.mute(&mut idle, ALWAYS, NOW).await;
        events.extend([started(0), failed(10)]);
        let mut failed = scan(&muted, &events, json!({})).await;
        assert_eq!(fields(&failed, &["failedAttention"]), json!([false]));
        assert_eq!(muted.record(&["discard"]), json!([0]));
        muted.mute(&mut failed, OFF, NOW).await;
        assert_eq!(fields(&failed, &["failedAttention", "pending"]), json!([true, true]));
    });
}

#[test]
fn a_late_native_unread_mark_after_a_discarded_next_task_end_is_acknowledged_and_a_later_read_to_unread_cycle_is_kept()
{
    run(async {
        let marks = Marks::memory();
        let native = |is_unread: bool| json!({ "nativeUnread": is_unread });
        let mut events = idle_events();
        let mut first = marks.scan_board(discard_board(&events, &native(false), &[])).await;
        marks.persistent(true, &mut first).await;
        marks.discard(&mut first.threads[0], true, true).await.unwrap();
        events.extend([started(0), completed(10)]);
        assert_eq!(fields(&scan(&marks, &events, native(false)).await, &["pending"]), json!([false]));
        assert_eq!(
            fields(
                &scan(&marks, &events, native(true)).await,
                &["nativeUnread", "nativeAttention", "unread", "pending", "retainedUnread"]
            ),
            json!([true, false, false, false, false])
        );
        scan(&marks, &events, native(false)).await;
        let again = scan(&marks, &events, native(true)).await;
        assert_eq!(fields(&again, &["nativeAttention", "pending"]), json!([true, true]));
    });
}

#[test]
fn a_next_task_arm_stays_through_idle_waiting_and_unknown_shows_only_on_idle_and_keep_clears_both_kinds() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let mut idle = marks.scan("idle", json!({})).await;
        marks.discard(&mut idle, true, true).await.unwrap();
        assert_eq!(fields(&idle, &["discardResult", "pending"]), json!([true, false]));
        let restart = Marks::at(&file);
        let arm = || restart.record(&["discard", "discardNext"]);
        for (state, is_shown) in [("idle", true), ("waiting", false), ("unknown", false), ("idle", true)] {
            let row = restart.scan(state, json!({})).await;
            assert_eq!(fields(&row, &["state", "discardResult"]), json!([state, is_shown]));
            assert_eq!(arm(), json!([1, 1]));
        }
        // Keep clears a next-task arm, and Keep clears a current-task arm.
        restart.discard(&mut restart.scan("idle", json!({})).await, false, false).await.unwrap();
        assert_eq!(arm(), json!([0, 0]));
        let mut working = restart.scan("working", json!({})).await;
        restart.discard(&mut working, true, true).await.unwrap();
        assert_eq!(fields(&working, &["discardResult"]), json!([true]));
        assert_eq!(arm(), json!([1, 0]));
        // A current-task arm does not show on an Idle row.
        let mut stale = working.clone();
        stale.set(key::STATE, "idle");
        restart.apply(&mut stale, NOW as f64);
        assert_eq!(fields(&stale, &["discardResult"]), json!([false]));
        restart.discard(&mut working, false, false).await.unwrap();
        assert_eq!(fields(&working, &["discardResult"]), json!([false]));
        assert_eq!(arm(), json!([0, 0]));
        // A Waiting or Unknown row cannot take a new arm, with `next` or without. An Idle row takes an arm only with `next`.
        let current = "Mark read when done requires a Working task.";
        let next = "Mark next result read requires a Working or Idle task.";
        let cases = [
            ("waiting", false, current),
            ("waiting", true, next),
            ("unknown", false, current),
            ("unknown", true, next),
            ("idle", false, current),
        ];
        for (state, is_next, message) in cases {
            let mut row = restart.scan(state, json!({})).await;
            let refused = refusal(restart.discard(&mut row, true, is_next).await);
            assert_eq!((refused.0.as_str(), refused.1), (message, 400), "{state}");
        }
        assert_eq!(arm(), json!([0, 0]));
    });
}

#[test]
fn limit_failures_stay_unread_through_discard_and_through_mute_until_unmute_until_read() {
    run(async {
        for mode in ["plain", "discard", "mute"] {
            let marks = Marks::memory();
            let mut events = vec![started(-100)];
            let mut working = scan(&marks, &events, json!({})).await;
            match mode {
                "discard" => marks.discard(&mut working, true, false).await.unwrap(),
                "mute" => marks.mute(&mut working, ALWAYS, NOW).await,
                _ => {}
            }
            events.push(completed(10));
            let limited = || scan(&marks, &events, json!({ "limitResetsAtMs": NOW + 60_000 }));
            let names = ["failedAttention", "unread", "alert", "pending", "pendingSource"];
            let mut failed = limited().await;
            assert_eq!(
                fields(&failed, &["lastOutcome", "failedAtMs", "completionAtMs"]),
                json!(["limit", NOW + 10, 0])
            );
            if mode == "mute" {
                // A muted failure is hidden until Unmute.
                assert_eq!(fields(&failed, &names), json!([false, false, false, false, ""]));
                marks.mute(&mut failed, OFF, NOW).await;
                failed = limited().await;
            }
            assert_eq!(fields(&failed, &names), json!([true, true, true, true, "observed-failure"]), "{mode}");
            marks.read(ID).await;
            assert_eq!(fields(&limited().await, &["unread", "alert", "lastOutcome"]), json!([false, false, "limit"]));
        }
    });
}
