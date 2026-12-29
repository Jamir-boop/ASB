//! `test/process-ended.test.mjs`: a Claude Code process that ends during a task gives an Unknown row with the attention of a failed Idle row. The test of the
//! member export is in the part of the machine group.

use asb_engine::sounds::sound_baseline;

use super::*;

const REASON: &str = "The Claude Code process ended during a task.";

fn board(extra: Value) -> Board {
    let base = json!({ "id": ID, "externalId": format!("local_{ID}"), "provider": "claude-desktop-code",
        "nativeUnread": null, "title": "Synthetic task", "lifecycleRunning": true, "agentStartedAtMs": NOW - 5000,
        "agentActivityAtMs": NOW - 1000, "transcriptActivityAtMs": NOW - 1000 });
    built(&[with(&base, &extra)], NOW)
}

async fn scan(marks: &Marks, is_ended: bool) -> Row {
    marks.scan_board(board(json!({ "cliProcessEnded": is_ended }))).await.threads.remove(0)
}

fn attention(row: &Row) -> Value {
    let names = ["failedAttention", "completionAttention", "unread", "pending", "pendingSource", "alert"];
    fields(row, &names)
}

fn asks() -> Value {
    json!([true, false, true, true, "observed-failure", true])
}

fn nothing() -> Value {
    json!([false, false, false, false, "", false])
}

fn baseline_of(row: &Row) -> SoundBaseline {
    let mut baseline = SoundBaseline::new();
    sound_baseline(&mut baseline, [row]);
    baseline
}

fn new_sounds(baseline: &SoundBaseline, row: &Row) -> Vec<Sound> {
    sound_events(Some(baseline), [row]).into_iter().map(|event| event.sound).collect()
}

#[test]
fn a_working_claude_row_whose_process_ends_gets_the_failed_attention_and_its_sound_once_and_read_clears_it() {
    run(async {
        let marks = Marks::memory();
        let working = scan(&marks, false).await;
        assert_eq!(fields(&working, &["state"]), json!(["working"]));
        let mut baseline = baseline_of(&working);
        let row = scan(&marks, true).await;
        assert_eq!(fields(&row, &["state", "processEnded", "lastOutcome"]), json!(["unknown", true, ""]));
        assert_eq!(attention(&row), asks());
        assert_eq!(sounds_of(&row), [Sound::Failed]);
        assert_eq!(new_sounds(&baseline, &row), [Sound::Failed]);
        let again = scan(&marks, true).await;
        assert_eq!(attention(&again), asks());
        sound_baseline(&mut baseline, [&row]);
        assert!(new_sounds(&baseline, &again).is_empty());
        marks.read(ID).await;
        let read = scan(&marks, true).await;
        assert_eq!(fields(&read, &["state", "reason", "retainedUnread"]), json!(["unknown", REASON, false]));
        assert_eq!(attention(&read), nothing());
    });
}

#[test]
fn a_row_that_is_process_ended_at_the_first_scan_gets_no_attention() {
    run(async {
        let first = scan(&Marks::memory(), true).await;
        assert_eq!(fields(&first, &["processEnded"]), json!([true]));
        assert!(sounds_of(&first).is_empty());
        assert_eq!(attention(&first), nothing());
    });
}

#[test]
fn a_muted_row_gets_no_process_end_attention_until_the_mute_ends_then_it_shows_as_a_failure() {
    run(async {
        let marks = Marks::memory();
        let mut working = scan(&marks, false).await;
        marks.mute(&mut working, ALWAYS, NOW - 2000).await;
        let mut muted = scan(&marks, true).await;
        assert_eq!(fields(&muted, &["muted"]), json!([true]));
        assert!(sounds_of(&muted).is_empty());
        assert_eq!(attention(&muted), nothing());
        marks.mute(&mut muted, OFF, NOW).await;
        assert_eq!(attention(&muted), asks());
    });
}

#[test]
fn a_discard_armed_on_the_working_row_does_not_hide_a_process_end_and_the_drawer_takes_the_row() {
    run(async {
        let marks = Marks::memory();
        let mut working = scan(&marks, false).await;
        marks.discard(&mut working, true, false).await.unwrap();
        let mut row = scan(&marks, true).await;
        assert_eq!(fields(&row, &["discardResult"]), json!([false]));
        assert_eq!(attention(&row), asks());
        marks.drawer(&mut row, ALWAYS).await.unwrap();
        assert_eq!(fields(&row, &["drawer", "unread", "alert"]), json!([true, false, false]));
    });
}

#[test]
fn a_process_end_card_in_the_drawer_stays_there_through_scans_asks_for_nothing_and_comes_out_with_its_mark() {
    run(async {
        let marks = Marks::memory();
        scan(&marks, false).await;
        let mut row = scan(&marks, true).await;
        marks.drawer(&mut row, ALWAYS).await.unwrap();
        // It does not wait for an answer, so the drawer keeps no ask.
        assert_eq!(marks.record(&["drawer", "drawerAsk"]), json!([1, 0]));
        let mut baseline = baseline_of(&row);
        for _ in 0..2 {
            let kept = scan(&marks, true).await;
            assert_eq!(
                fields(&kept, &["drawer", "processEnded", "unread", "pending", "alert"]),
                json!([true, true, false, false, false])
            );
            // No new sound: the failed sound played once, at the process end.
            assert!(new_sounds(&baseline, &kept).is_empty());
            sound_baseline(&mut baseline, [&kept]);
        }
        marks.drawer(&mut row, OFF).await.unwrap();
        assert_eq!(fields(&row, &["drawer"]), json!([false]));
        assert_eq!(attention(&row), asks());
        // A mute changes no drawer or process-end field.
        marks.mute(&mut row, ALWAYS, NOW).await;
        assert_eq!(fields(&row, &["processEnded", "muted", "alert"]), json!([true, true, false]));
        assert_eq!(marks.record(&["drawer", "pendingKind"]), json!([0, "failed"]));
    });
}
