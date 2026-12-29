//! `test/drawer.test.mjs`. The tests that need the server are in the parts with the routes.

use super::*;

const DONE: i64 = 10;

fn done() -> Value {
    json!({ "completionAtMs": DONE })
}

fn native() -> Value {
    json!({ "nativeUnread": true })
}

async fn refused(marks: &Marks, row: &mut Row, until: Option<i64>) {
    assert_eq!(marks.drawer(row, until).await.unwrap_err().status_code, 400);
}

/// Makes an observed completion at 10 and puts it in the drawer.
async fn drawn(marks: &Marks) -> Row {
    marks.scan("idle", json!({})).await;
    marks.scan("working", json!({})).await;
    let mut row = marks.scan("idle", done()).await;
    assert_eq!(view(&row), json!([false, true, true]));
    marks.drawer(&mut row, ALWAYS).await.unwrap();
    row
}

#[test]
fn a_drawer_card_is_read_in_the_list_keeps_its_mark_fields_and_survives_a_scan_and_a_restart() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        marks.persistent_only(false).await;
        let row = drawn(&marks).await;
        let names = [
            "manualUnread",
            "nativeAttention",
            "completionAttention",
            "failedAttention",
            "retainedUnread",
            "retainedUnreadSource",
            "pendingSource",
        ];
        let in_drawer = json!([true, false, false]);
        for row in [row, marks.scan("idle", done()).await] {
            assert_eq!(view(&row), in_drawer);
            assert_eq!(fields(&row, &names), json!([false, false, true, false, false, "", "observed-completion"]));
        }
        let saved = parse(&file);
        assert_eq!(saved["version"], 1);
        let record = saved["records"][ID].as_object().unwrap();
        let drawer: Vec<_> = record.iter().filter(|(name, _)| name.starts_with("drawer")).collect();
        assert_eq!(drawer, [(&"drawer".to_owned(), &json!(1)), (&"drawerSeen".to_owned(), &json!(10))]);
        let restarted = Marks::at(&file);
        assert_eq!(view(&restarted.scan("idle", done()).await), in_drawer);
        assert_eq!(restarted.warning(), None);

        let write = |extra: Value| {
            let mut state = saved.clone();
            state["records"][ID] = with(&saved["records"][ID], &extra);
            fs::write(&file, js::stringify(&state)).unwrap();
        };
        // Values of the two fields that an unreleased build wrote are ignored.
        write(json!({ "drawerPending": "private", "drawerNative": -5 }));
        let older = Marks::at(&file);
        assert_eq!(view(&older.scan("idle", done()).await), in_drawer);
        assert_eq!(older.warning(), None);
        assert_eq!(older.record(&["drawerPending", "drawerNative"]), json!([0, 0]));

        let cases = [
            (json!("1"), json!(10)),
            (json!(7), json!(10)),
            (json!(-1), json!(10)),
            (json!(true), json!(10)),
            (json!(1), json!("10")),
            (json!(1), json!(-1)),
            (json!(1), json!(null)),
        ];
        for (drawer, seen) in cases {
            write(json!({ "drawer": drawer, "drawerSeen": seen }));
            let invalid = Marks::at(&file);
            invalid.load().await;
            let expected = if drawer == 1 { json!([1, 0]) } else { json!([0, 10]) };
            assert_eq!(invalid.record(&["drawer", "drawerSeen"]), expected, "{drawer} {seen}");
            assert_eq!(view(&invalid.scan("idle", done()).await), json!([false, true, true]), "{drawer} {seen}");
            assert_eq!(invalid.warning(), None, "{drawer} {seen}");
            assert_eq!(invalid.record(&["drawer"]), json!([0]), "{drawer} {seen}");
        }
    });
}

#[test]
fn put_and_take_out_write_the_state_file_at_once() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let stored = || record_fields(&parse(&file), ID, &["drawer", "drawerSeen"]);
        let mut row = drawn(&marks).await;
        assert_eq!(stored(), json!([1, 10]));
        marks.drawer(&mut row, OFF).await.unwrap();
        assert_eq!(stored(), json!([0, 10]));
    });
}

#[test]
fn only_a_stored_drawer_value_of_1_with_a_live_mark_loads_as_in_the_drawer() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        drawn(&Marks::at(&file)).await;
        let saved = parse(&file);
        assert_eq!(record_fields(&saved, ID, &["drawer", "drawerSeen"]), json!([1, 10]));
        for (drawer, expected) in [(1, json!([true, false, false])), (7, json!([false, true, true]))] {
            let mut state = saved.clone();
            state["records"][ID]["drawer"] = json!(drawer);
            fs::write(&file, js::stringify(&state)).unwrap();
            let loaded = Marks::at(&file);
            assert_eq!(view(&loaded.scan("idle", done()).await), expected, "{drawer}");
            assert_eq!(loaded.warning(), None, "{drawer}");
        }
    });
}

#[test]
fn a_card_with_an_observed_failure_mark_goes_in_the_drawer_and_stays_there() {
    run(async {
        let marks = Marks::memory();
        marks.scan("idle", json!({})).await;
        marks.scan("working", json!({})).await;
        let mut failed = marks.scan("idle", json!({ "failedAtMs": 10 })).await;
        assert_eq!(view(&failed), json!([false, true, true]));
        assert_eq!(fields(&failed, &["failedAttention", "pendingSource"]), json!([true, "observed-failure"]));
        marks.drawer(&mut failed, ALWAYS).await.unwrap();
        assert_eq!(view(&failed), json!([true, false, false]));
        for round in [1, 2] {
            let again = marks.scan("idle", json!({ "failedAtMs": 10 })).await;
            assert_eq!(view(&again), json!([true, false, false]), "{round}");
            assert_eq!(fields(&again, &["failedAttention"]), json!([true]), "{round}");
            assert_eq!(marks.record(&["drawer"]), json!([1]), "{round}");
        }
    });
}

#[test]
fn the_user_takes_a_card_out_of_the_drawer_as_a_normal_unread_card() {
    run(async {
        let marks = Marks::memory();
        let mut row = drawn(&marks).await;
        marks.drawer(&mut row, OFF).await.unwrap();
        assert_eq!(view(&row), json!([false, true, true]));
        assert_eq!(view(&marks.scan("idle", done()).await), json!([false, true, true]));
        refused(&marks, &mut row, OFF).await;
    });
}

#[test]
fn new_attention_takes_a_card_out_of_the_drawer() {
    run(async {
        let folder = temp();
        let marks_of = |name: &str| {
            let file = at(&folder, &format!("{name}.json"));
            (Marks::at(&file), move || record_fields(&parse(&file), ID, &["drawer"]))
        };
        let (is_in, is_out) = (json!([true, false, false]), json!([false, true, true]));
        let cases = [
            ("completion", json!({ "completionAtMs": 20 }), "completionAttention"),
            ("failure", json!({ "completionAtMs": 10, "failedAtMs": 20 }), "failedAttention"),
        ];
        for (name, end, attention) in cases {
            let (marks, flag) = marks_of(name);
            drawn(&marks).await;
            assert_eq!(view(&marks.scan("working", done()).await), json!([false, false, false]), "{name}");
            assert_eq!(flag(), json!([0]), "{name}");
            let ended = marks.scan("idle", end).await;
            assert_eq!(view(&ended), is_out, "{name}");
            assert_eq!(fields(&ended, &[attention]), json!([true]), "{name}");
            assert_eq!(flag(), json!([0]), "{name}");
        }

        let (marks, flag) = marks_of("native");
        let mut unread = marks.scan("idle", native()).await;
        assert_eq!(view(&unread), is_out);
        assert_eq!(fields(&unread, &["nativeAttention"]), json!([true]));
        marks.drawer(&mut unread, ALWAYS).await.unwrap();
        assert_eq!(view(&marks.scan("idle", native()).await), is_in);
        let raised = marks.scan("idle", json!({ "nativeUnread": true, "completionAtMs": 30 })).await;
        assert_eq!(view(&raised), is_out);
        assert_eq!(fields(&raised, &["nativeAttention"]), json!([true]));
        assert_eq!(flag(), json!([0]));

        // A task that starts and ends between two scans has no Working scan.
        for (name, end) in
            [("fast completion", json!({ "completionAtMs": 20 })), ("fast failure", json!({ "failedAtMs": 20 }))]
        {
            let (marks, flag) = marks_of(name);
            marks.scan("idle", json!({})).await;
            marks.unread(ID).await;
            marks.drawer(&mut marks.scan("idle", json!({})).await, ALWAYS).await.unwrap();
            assert_eq!(view(&marks.scan("idle", json!({})).await), is_in, "{name}");
            let ended = marks.scan("idle", end).await;
            assert_eq!(view(&ended), is_out, "{name}");
            assert_eq!(fields(&ended, &["manualUnread"]), json!([true]), "{name}");
            assert_eq!(flag(), json!([0]), "{name}");
        }

        let (marks, flag) = marks_of("question");
        drawn(&marks).await;
        let asked = marks.scan("waiting", json!({ "completionAtMs": 10, "questionPending": true })).await;
        assert_eq!(
            fields(&asked, &["drawer", "pending", "questionAttention", "pendingSource"]),
            json!([false, true, true, "user-question"])
        );
        assert_eq!(flag(), json!([0]));
    });
}

#[test]
fn a_card_that_starts_to_work_or_waits_for_the_user_leaves_the_drawer() {
    run(async {
        let drawer = |marks: &Marks| marks.record(&["drawer"]);
        // Working, then a new completion.
        let marks = Marks::memory();
        drawn(&marks).await;
        let working = marks.scan("working", done()).await;
        assert_eq!(view(&working), json!([false, false, false]));
        assert_eq!(drawer(&marks), json!([0]));
        let ended = marks.scan("idle", json!({ "completionAtMs": 20 })).await;
        assert_eq!(view(&ended), json!([false, true, true]));
        assert_eq!(fields(&ended, &["completionAttention", "pendingSource"]), json!([true, "observed-completion"]));
        assert_eq!(drawer(&marks), json!([0]));

        // Working, then no new result.
        let marks = Marks::memory();
        drawn(&marks).await;
        marks.scan("working", done()).await;
        for round in [1, 2] {
            assert_eq!(view(&marks.scan("idle", done()).await), json!([false, true, true]), "{round}");
            assert_eq!(drawer(&marks), json!([0]), "{round}");
        }

        // A permission wait, then a question while working.
        let cases = [
            ("waiting", false, "actionAttention", "user-action"),
            ("working", true, "questionAttention", "user-question"),
        ];
        for (state, is_question, attention, source) in cases {
            let marks = Marks::memory();
            drawn(&marks).await;
            let row = marks.scan(state, json!({ "completionAtMs": 10, "questionPending": is_question })).await;
            assert_eq!(
                fields(&row, &["drawer", "pending", attention, "pendingSource"]),
                json!([false, true, true, source])
            );
            assert_eq!(drawer(&marks), json!([0]));
        }

        // The saved drawer flag stays clear after a restart.
        let folder = temp();
        let file = at(&folder, "pending.json");
        let flag = || record_fields(&parse(&file), ID, &["drawer"]);
        let marks = Marks::at(&file);
        drawn(&marks).await;
        marks.scan("working", done()).await;
        assert_eq!(flag(), json!([0]));
        let restarted = Marks::at(&file);
        assert_eq!(view(&restarted.scan("idle", done()).await), json!([false, true, true]));
        assert_eq!([drawer(&restarted), flag()], [json!([0]), json!([0])]);
    });
}

#[test]
fn a_drawer_card_keeps_its_place_through_one_scan_that_cannot_show_its_mark() {
    run(async {
        for (state, is_archived) in [("unknown", false), ("idle", true)] {
            let marks = Marks::memory();
            drawn(&marks).await;
            let extra = json!({ "completionAtMs": 10, "questionPending": false, "archived": is_archived });
            let hidden = marks.scan(state, extra).await;
            assert_eq!(
                fields(&hidden, &["drawer", "unread", "completionAttention"]),
                json!([true, false, false]),
                "{state}"
            );
            assert_eq!(marks.record(&["drawer"]), json!([1]), "{state}");
            let back = marks.scan("idle", done()).await;
            assert_eq!(view(&back), json!([true, false, false]), "{state}");
            assert_eq!(fields(&back, &["completionAttention"]), json!([true]), "{state}");
        }
    });
}

#[test]
fn an_unknown_or_raised_native_read_state_with_no_new_result_keeps_a_card_in_the_drawer() {
    run(async {
        let marks = Marks::memory();
        marks.drawer(&mut marks.scan("idle", native()).await, ALWAYS).await.unwrap();
        let native_at = marks.record(&["nativeAt"]);
        for native_unread in [json!(null), json!(true), json!(null), json!(true)] {
            let row = marks.scan("idle", json!({ "nativeUnread": native_unread })).await;
            assert_eq!(view(&row), json!([true, false, false]), "{native_unread}");
            assert_eq!(marks.record(&["nativeAt"]), native_at, "{native_unread}");
        }

        let marks = Marks::memory();
        drawn(&marks).await;
        let raised = marks.scan("idle", json!({ "completionAtMs": 10, "nativeUnread": true })).await;
        assert_eq!(view(&raised), json!([true, false, false]));
        assert_eq!(fields(&raised, &["nativeAttention"]), json!([true]));
        assert_eq!(marks.record(&["drawer"]), json!([1]));
    });
}

#[test]
fn a_discarded_result_leaves_no_new_attention_after_a_drawer_card_starts_to_work() {
    run(async {
        for (name, extra) in [("manual", json!({})), ("completion", done()), ("native", native())] {
            let marks = Marks::memory();
            if name != "native" {
                marks.scan("idle", json!({})).await;
            }
            match name {
                "manual" => marks.unread(ID).await,
                "completion" => drop(marks.scan("working", json!({})).await),
                _ => {}
            }
            let mut unread = marks.scan("idle", extra.clone()).await;
            assert_eq!(view(&unread), json!([false, true, true]), "{name}");
            marks.drawer(&mut unread, ALWAYS).await.unwrap();
            let mut working = marks.scan("working", extra.clone()).await;
            assert_eq!(fields(&working, &["drawer", "unread"]), json!([false, false]), "{name}");
            marks.discard(&mut working, true, false).await.unwrap();
            let end = with(&extra, &json!({ "completionAtMs": 30 }));
            let is_unread = name == "manual";
            for _ in 0..2 {
                let ended = marks.scan("idle", end.clone()).await;
                assert_eq!(view(&ended), json!([false, is_unread, is_unread]), "{name}");
            }
        }
    });
}

#[test]
fn a_drawer_card_leaves_the_drawer_when_its_mark_is_gone_in_the_original_app() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        marks.persistent_only(false).await;
        marks.drawer(&mut marks.scan("idle", native()).await, ALWAYS).await.unwrap();
        assert_eq!(view(&marks.scan("idle", native()).await), json!([true, false, false]));
        let read = marks.scan("idle", json!({ "nativeUnread": false })).await;
        assert_eq!(view(&read), json!([false, false, false]));
        assert_eq!(record_fields(&parse(&file), ID, &["drawer"]), json!([0]));

        for persistent in [false, true] {
            let marks = Marks::memory();
            marks.persistent_only(persistent).await;
            drawn(&marks).await;
            let read = marks.scan("idle", json!({ "completionAtMs": 10, "nativeUnread": false })).await;
            assert_eq!(view(&read), json!([persistent, false, false]));
            assert_eq!(fields(&read, &["retainedUnread"]), json!([persistent]));
            assert_eq!(marks.record(&["drawer"]), json!([i32::from(persistent)]));
        }
    });
}

#[test]
fn read_and_unread_take_a_card_out_of_the_drawer() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let mut row = drawn(&marks).await;
        marks.read(ID).await;
        marks.apply(&mut row, NOW as f64);
        assert_eq!(view(&row), json!([false, false, false]));
        assert_eq!(record_fields(&parse(&file), ID, &["drawer"]), json!([0]));
        assert_eq!(view(&marks.scan("idle", done()).await), json!([false, false, false]));

        let marks = Marks::memory();
        let mut row = drawn(&marks).await;
        marks.unread(ID).await;
        marks.apply(&mut row, NOW as f64);
        assert_eq!(view(&row), json!([false, true, true]));
        assert_eq!(fields(&row, &["manualUnread"]), json!([true]));
        assert_eq!(marks.record(&["drawer"]), json!([0]));
    });
}

#[test]
fn the_drawer_takes_a_card_with_an_unread_dot_or_a_card_that_waits_for_an_answer() {
    run(async {
        let marks = Marks::memory();
        refused(&marks, &mut row(&json!({ "id": "absent", "unread": true })), ALWAYS).await;
        let mut read = marks.scan("idle", json!({})).await;
        assert_eq!(fields(&read, &["unread"]), json!([false]));
        refused(&marks, &mut read, ALWAYS).await;
        refused(&marks, &mut read, OFF).await;
        marks.unread(ID).await;
        let mut working = marks.scan("working", json!({})).await;
        assert_eq!(fields(&working, &["manualUnread", "unread"]), json!([true, false]));
        refused(&marks, &mut working, ALWAYS).await;
        // A Working question (for example while a linked child works) is not a Waiting card and cannot go in the drawer.
        let mut working_question = marks.scan("working", json!({ "questionPending": true, "@question": 1 })).await;
        assert_eq!(fields(&working_question, &["questionAttention"]), json!([true]));
        refused(&marks, &mut working_question, ALWAYS).await;
        let mut question = marks.scan("waiting", json!({ "questionPending": true })).await;
        assert_eq!(fields(&question, &["unread", "questionAttention"]), json!([true, true]));
        marks.drawer(&mut question, ALWAYS).await.unwrap();
        assert_eq!(marks.record(&["drawer"]), json!([1]));
        assert_eq!(view(&question), json!([true, false, false]));
        assert_eq!(fields(&question, &["questionAttention"]), json!([false]));
        marks.drawer(&mut question, OFF).await.unwrap();
        marks.read(ID).await;
        let mut action = marks.scan("waiting", json!({ "questionPending": false, "actionRequired": true })).await;
        assert_eq!(fields(&action, &["unread", "actionRequired", "actionAttention"]), json!([false, true, true]));
        marks.drawer(&mut action, ALWAYS).await.unwrap();
        assert_eq!(marks.record(&["drawer"]), json!([1]));
        assert_eq!(view(&action), json!([true, false, false]));
        assert_eq!(fields(&action, &["actionAttention"]), json!([false]));
        marks.drawer(&mut action, OFF).await.unwrap();
        marks.unread(ID).await;
        let mut unread = marks.scan("idle", json!({})).await;
        marks.drawer(&mut unread, ALWAYS).await.unwrap();
        marks.drawer(&mut unread, ALWAYS).await.unwrap();
        assert_eq!(marks.record(&["drawer"]), json!([1]));
        assert_eq!(view(&unread), json!([true, false, false]));
    });
}

#[test]
fn a_waiting_card_stays_in_the_drawer_until_it_works_or_asks_again() {
    run(async {
        let marks = Marks::memory();
        let question = |at_ms: i64| marks.scan("waiting", json!({ "questionPending": true, "@question": at_ms }));
        let request = |at_ms: i64| marks.scan("waiting", json!({ "actionRequired": true, "@action": at_ms }));
        marks.scan("idle", json!({})).await;
        let mut waiting = question(100).await;
        assert_eq!(view(&waiting), json!([false, false, true]));
        assert_eq!(fields(&waiting, &["questionAttention"]), json!([true]));
        marks.drawer(&mut waiting, ALWAYS).await.unwrap();
        assert_eq!(marks.record(&["drawerAsk"]), json!([100]));
        // The same question: the card looks read and keeps its place.
        let same = question(100).await;
        assert_eq!(view(&same), json!([true, false, false]));
        assert_eq!(fields(&same, &["questionAttention", "pendingSource"]), json!([false, ""]));
        // A new question brings it out with its mark.
        let mut asked = question(200).await;
        assert_eq!(view(&asked), json!([false, false, true]));
        assert_eq!(fields(&asked, &["questionAttention"]), json!([true]));
        // In again, then the answer starts a task: the card leaves the drawer.
        marks.drawer(&mut asked, ALWAYS).await.unwrap();
        assert_eq!(fields(&question(200).await, &["drawer"]), json!([true]));
        assert_eq!(view(&marks.scan("working", json!({})).await), json!([false, false, false]));
        assert_eq!(marks.record(&["drawer"]), json!([0]));
        // A permission request: the same wait stays, a new wait after the end of the first one brings the card out.
        marks.drawer(&mut request(300).await, ALWAYS).await.unwrap();
        assert_eq!(view(&request(300).await), json!([true, false, false]));
        let again = request(400).await;
        assert_eq!(view(&again), json!([false, false, true]));
        assert_eq!(fields(&again, &["actionAttention"]), json!([true]));
    });
}

#[test]
fn a_read_member_permission_wait_stays_in_the_drawer_through_an_offline_scan() {
    run(async {
        let marks = Marks::memory();
        let wait = json!({ "remote": true, "actionRequired": true, "@action": 100 });
        let mut row = marks.scan("waiting", wait.clone()).await;
        marks.read(ID).await;
        marks.apply(&mut row, NOW as f64);
        assert_eq!(fields(&row, &["pending", "actionAttention"]), json!([false, false]));
        marks.drawer(&mut row, ALWAYS).await.unwrap();
        let offline = marks.scan("unknown", with(&wait, &json!({ "@offline": true }))).await;
        assert_eq!(view(&offline), json!([true, false, false]));
        let back = marks.scan("waiting", wait).await;
        assert_eq!(view(&back), json!([true, false, false]));
        assert_eq!(fields(&back, &["actionAttention"]), json!([false]));
    });
}

#[test]
fn a_read_local_permission_wait_stays_in_the_drawer_on_the_next_scan() {
    run(async {
        let marks = Marks::memory();
        let wait = json!({ "actionRequired": true, "@action": 100 });
        let mut row = marks.scan("waiting", wait.clone()).await;
        marks.read(ID).await;
        marks.apply(&mut row, NOW as f64);
        assert_eq!(fields(&row, &["pending", "actionAttention"]), json!([false, false]));
        marks.drawer(&mut row, ALWAYS).await.unwrap();
        assert_eq!(view(&marks.scan("waiting", wait).await), json!([true, false, false]));
    });
}

/// A manual unread of a member that waits with no time, in the drawer.
async fn untimed_wait() -> (Marks, Value) {
    let marks = Marks::memory();
    marks.scan("idle", json!({})).await;
    marks.unread(ID).await;
    let wait = json!({ "remote": true, "actionRequired": true });
    marks.drawer(&mut marks.scan("waiting", wait.clone()).await, ALWAYS).await.unwrap();
    assert_eq!(marks.record(&["drawerAsk"]), json!([1]));
    (marks, wait)
}

#[test]
fn a_new_permission_wait_with_no_time_leaves_the_drawer_after_an_observed_wait_end() {
    run(async {
        let (marks, wait) = untimed_wait().await;
        let ended = marks.scan("idle", json!({ "remote": true })).await;
        assert_eq!(view(&ended), json!([true, false, false]));
        assert_eq!(fields(&ended, &["manualUnread"]), json!([true]));
        let again = marks.scan("waiting", wait).await;
        assert_eq!(view(&again), json!([false, true, true]));
        assert_eq!(fields(&again, &["actionAttention"]), json!([true]));
    });
}

#[test]
fn permission_waits_with_no_time_and_no_intervening_scan_stay_in_the_drawer() {
    run(async {
        let (marks, wait) = untimed_wait().await;
        let again = marks.scan("waiting", wait).await;
        assert_eq!(view(&again), json!([true, false, false]));
        assert_eq!(fields(&again, &["actionAttention"]), json!([false]));
        assert_eq!(marks.record(&["drawerAsk"]), json!([1]));
    });
}

#[test]
fn a_muted_waiting_card_in_the_drawer_a_new_question_takes_it_out_and_only_one_after_the_mute_start_shows() {
    run(async {
        let marks = Marks::memory();
        let question = |at_ms: i64| marks.scan("waiting", json!({ "questionPending": true, "@question": at_ms }));
        marks.scan("idle", json!({})).await;
        let mut waiting = question(100).await;
        marks.drawer(&mut waiting, ALWAYS).await.unwrap();
        marks.mute(&mut waiting, ALWAYS, 150).await;
        assert_eq!(marks.record(&["drawer", "drawerAsk", "mutedAt"]), json!([1, 100, 150]));
        // A question between the drawer-in and the mute start: out of the drawer, but the mute keeps it quiet.
        let early = question(120).await;
        assert_eq!(view(&early), json!([false, false, false]));
        assert_eq!(fields(&early, &["muted", "questionAttention"]), json!([true, false]));
        // A question after the mute start gets through.
        let mut late = question(200).await;
        assert_eq!(view(&late), json!([false, false, true]));
        assert_eq!(fields(&late, &["muted", "questionAttention"]), json!([true, true]));
        // Unmute changes no drawer field; drawer-in changes no mute field.
        marks.mute(&mut late, OFF, NOW).await;
        assert_eq!(marks.record(&["drawer", "drawerAsk"]), json!([0, 100]));
        marks.mute(&mut late, ALWAYS, 250).await;
        marks.drawer(&mut late, ALWAYS).await.unwrap();
        assert_eq!(marks.record(&["drawerAsk", "muted", "mutedAt"]), json!([200, 1, 250]));
    });
}

#[test]
fn a_waiting_card_in_the_drawer_that_starts_to_work_with_mark_read_when_done_leaves_the_drawer_and_gets_no_dot() {
    run(async {
        let marks = Marks::memory();
        marks.scan("idle", json!({})).await;
        let mut waiting = marks.scan("waiting", json!({ "questionPending": true, "@question": 100 })).await;
        marks.drawer(&mut waiting, ALWAYS).await.unwrap();
        let mut working = marks.scan("working", json!({})).await;
        assert_eq!(view(&working), json!([false, false, false]));
        assert_eq!(marks.record(&["drawer"]), json!([0]));
        marks.discard(&mut working, true, false).await.unwrap();
        assert_eq!(marks.record(&["drawerAsk"]), json!([0]));
        let done = marks.scan("idle", json!({ "completionAtMs": 300 })).await;
        assert_eq!(view(&done), json!([false, false, false]));
        assert_eq!(fields(&done, &["discardResult"]), json!([false]));
        assert_eq!(marks.record(&["drawer"]), json!([0]));
    });
}

#[test]
fn a_state_file_from_1_5_0_loads_with_no_warning_and_keeps_its_marks_pins_and_discard() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let record = json!({ "seen": 10, "working": 0, "pending": 0, "ack": 0, "manual": 0, "retained": "",
            "pendingKind": "", "questionSeen": 0, "questionAck": 0, "nativeAt": 0, "nativeAck": 0, "nativeSeen": 0,
            "discard": 0, "discardedAt": 0, "discardStart": 0, "discardEnd": 0, "discardNative": 0 });
        let state = json!({ "version": 1, "persistentUnread": false, "pinnedOrder": ["done", "manual"], "records": {
            "done": with(&record, &json!({ "pending": 10 })),
            "manual": with(&record, &json!({ "manual": 1 })),
            "armed": with(&record, &json!({ "working": 1, "discard": 1, "discardEnd": 10 })),
            "read": record } });
        fs::write(&file, js::stringify(&state)).unwrap();
        let marks = Marks::at(&file);
        let names = ["done", "manual", "armed", "read"];
        let row = |id: &&str| {
            let state = if *id == "armed" { "working" } else { "idle" };
            json!({ "id": id, "state": state, "nativeUnread": null, "completionAtMs": 10 })
        };
        let board = marks.scan_board(board_of(0, &names.iter().map(row).collect::<Vec<_>>())).await;
        assert_eq!(state_warning(&board), None);
        assert_eq!(pins_of(&board), ["done", "manual"]);
        let shown = ["id", "unread", "pending", "drawer", "pinned", "discardResult", "pendingSource"];
        let shown: Value = board.threads.iter().map(|row| fields(row, &shown)).collect();
        assert_eq!(
            shown,
            json!([
                ["done", true, true, false, true, false, "observed-completion"],
                ["manual", true, true, false, true, false, "manual-unread"],
                ["armed", false, false, false, false, true, ""],
                ["read", false, false, false, false, false, ""]
            ])
        );
        for id in names {
            assert_eq!(marks.record_of(id, &["drawer", "drawerSeen"]), json!([0, 0]), "{id}");
        }
        assert!(!fs::exists(format!("{file}.bad")).unwrap());
    });
}

#[test]
fn an_unread_drawer_timer_survives_restart_and_clears_at_exactly_one_hour() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let marks = Marks::at(&file);
        let mut row = marks.scan_at(NOW, "idle", native()).await;
        marks.drawer_at(&mut row, Some(NOW + HOUR), NOW).await.unwrap();
        let restarted = Marks::at(&file);
        let before = restarted.scan_at(NOW + HOUR - 1, "idle", native()).await;
        assert_eq!(view(&before), json!([true, false, false]));
        assert_eq!(fields(&before, &["drawerUntilMs"]), json!([NOW + HOUR]));
        let after = restarted.scan_at(NOW + HOUR, "idle", native()).await;
        assert_eq!(view(&after), json!([false, true, true]));
        assert_eq!(fields(&after, &["drawerUntilMs"]), json!([0]));
        assert_eq!(restarted.record(&["drawer", "drawerUntil"]), json!([0, 0]));
        let saved = &parse(&file)["records"][ID];
        assert_eq!([saved.get("drawer"), saved.get("drawerUntil")], [None, None]);
    });
}

#[test]
fn drawer_expiry_restores_a_question_or_permission_as_pending() {
    run(async {
        for (flag, attention, source) in [
            ("questionPending", "questionAttention", "user-question"),
            ("actionRequired", "actionAttention", "user-action"),
        ] {
            let marks = Marks::memory();
            let scan = |at_ms| marks.scan_at(at_ms, "waiting", json!({ flag: true }));
            let mut row = scan(NOW).await;
            marks.drawer_at(&mut row, Some(NOW + HOUR), NOW).await.unwrap();
            assert_eq!(fields(&row, &["pending", attention]), json!([false, false]));
            let back = scan(NOW + HOUR).await;
            assert_eq!(
                fields(&back, &["drawer", "drawerUntilMs", "pending", attention, "pendingSource"]),
                json!([false, 0, true, true, source])
            );
        }
    });
}

#[test]
fn drawer_timers_can_move_end_early_or_change_to_always() {
    run(async {
        let marks = Marks::memory();
        let mut row = marks.scan_at(NOW, "idle", native()).await;
        marks.drawer_at(&mut row, Some(NOW + HOUR), NOW).await.unwrap();
        marks.drawer_at(&mut row, Some(NOW + 2 * HOUR), NOW + 1000).await.unwrap();
        let mut kept = marks.scan_at(NOW + HOUR, "idle", native()).await;
        assert_eq!(fields(&kept, &["drawerUntilMs"]), json!([NOW + 2 * HOUR]));
        marks.drawer_at(&mut kept, OFF, NOW + HOUR).await.unwrap();
        assert_eq!(fields(&kept, &["drawer", "drawerUntilMs"]), json!([false, 0]));
        assert_eq!(marks.record(&["drawerUntil"]), json!([0]));
        marks.drawer_at(&mut kept, Some(NOW + 2 * HOUR), NOW + HOUR).await.unwrap();
        marks.drawer_at(&mut kept, ALWAYS, NOW + HOUR).await.unwrap();
        let always = marks.scan_at(NOW + 100 * HOUR, "idle", native()).await;
        assert_eq!(fields(&always, &["drawer", "drawerUntilMs", "pending"]), json!([true, 0, false]));
    });
}

#[test]
fn observe_wakes_at_the_earliest_drawer_end_unless_another_check_is_earlier() {
    run(async {
        let marks = Marks::memory();
        let waiting = || [json!({ "id": "a", "state": "waiting" }), json!({ "id": "b", "state": "waiting" })];
        let next = async |mut board: Board, built: Option<i64>| {
            if let Some(built) = built {
                board.hidden.next_status_check_at_ms = built as f64;
            }
            marks.scan_board(board).await.hidden.next_status_check_at_ms
        };
        let mut first = marks.scan_board(board_of(NOW, &waiting())).await;
        marks.drawer_at(&mut first.threads[0], Some(NOW + 8 * HOUR), NOW).await.unwrap();
        marks.drawer_at(&mut first.threads[1], Some(NOW + HOUR), NOW).await.unwrap();
        assert_eq!(next(board_of(NOW, &waiting()), Some(NOW + 1000)).await, (NOW + 1000) as f64);
        assert_eq!(next(board_of(NOW, &waiting()), None).await, (NOW + HOUR) as f64);
        assert_eq!(next(board_of(NOW + HOUR, &waiting()), None).await, (NOW + 8 * HOUR) as f64);
        assert_eq!(next(board_of(NOW + 8 * HOUR, &[]), None).await, f64::INFINITY);
        assert_eq!(marks.record_of("a", &["drawer", "drawerUntil"]), json!([0, 0]));
    });
}
