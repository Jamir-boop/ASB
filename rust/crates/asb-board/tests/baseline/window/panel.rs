//! The texts of the cards, the keys on the cards and in the row panel, and the requests of their actions.

use asb_board::board::panel::{CardMove, PanelKey, RowFocus, RowKey, card_key_slot, panel_key_action, row_key_action};
use asb_board::logic::cards::actions::{
    ActionInputs, OpenWay, action_request, activation_body, dragged_pin, drop_body, open_way, thread_route,
};
use asb_board::logic::cards::row_text::{RowTimes, spoken_name};
use asb_board::logic::row::Row;
use gtk::gdk::{Key, ModifierType};
use serde_json::{Value, json};

const NOW: f64 = 1_790_000_000_000.0;
const NONE: ModifierType = ModifierType::empty();

fn row(value: Value) -> Row {
    value.as_object().unwrap().clone()
}

#[test]
fn a_card_says_its_state_its_times_and_its_marks() {
    let mut one = row(json!({
        "id": "one", "state": "working", "title": "Größe 😀", "providerLabel": "Claude", "canOpen": true, "muted": true, "pinned": true,
        "updatedAtMs": NOW - 10_800_000.0, "workingSinceMs": NOW - 300_000.0,
    }));
    let times = RowTimes::new(&one, NOW);
    assert_eq!(times.state_text(&one), "Working");
    assert_eq!((times.comfortable_age(), times.compact_time().as_str()), ("5m", " · 5m"));
    let name = times.accessible_name(&one, NOW);
    assert_eq!(name, "Open Größe 😀 in Claude. Working. Pinned in ASB. Muted.");
    assert_eq!(spoken_name(&name, &one, &times.duration, false, NOW), format!("{name} Working time 5 minutes."));
    assert_eq!(spoken_name(&name, &one, "", true, NOW), "Opening Größe 😀 in Claude. Working. Pinned in ASB. Muted.");

    // A usage limit takes the place of the state and of the times.
    one.insert("limitResetsAtMs".into(), json!(NOW + 7_200_000.0));
    let times = RowTimes::new(&one, NOW);
    assert_eq!(times.state_text(&one), "Resets in 2h00m");
    assert_eq!((times.comfortable_age(), times.compact_time().as_str()), ("", ""));
    assert!(times.accessible_name(&one, NOW).contains(" Usage limit. Resets in 2 hours."));

    let far = row(json!({
        "id": "far", "state": "idle", "title": "Plan", "providerLabel": "Codex", "remote": true, "machineName": "Studio",
        "surface": "cli", "unread": true, "completionAttention": true, "updatedAtMs": NOW - 10_800_000.0,
    }));
    let times = RowTimes::new(&far, NOW);
    assert_eq!((times.comfortable_age(), times.comfortable_where(&far).as_deref()), ("3h ago", Some("Studio ·")));
    assert_eq!(
        times.accessible_name(&far, NOW),
        "Session Plan in Codex. Idle. Task completed. On Studio. CLI session. View only."
    );
}

#[test]
fn the_card_after_the_limit_counts_the_other_sessions() {
    let more = json!({ "id": "asb:more", "asbMore": 190, "asbLimit": 120, "updatedAtMs": NOW - 10_800_000.0 });
    let more = row(more);
    let times = RowTimes::new(&more, NOW);
    let card = times.more_card(&more, true).unwrap();
    assert_eq!(card.age, "from 3h ago");
    assert_eq!(card.accessible_name, "More sessions. 190 sessions after the first 120. Activate to show all cards.");
    assert_eq!(times.more_card(&more, false).unwrap().age, "· 3h ago");
    assert_eq!(times.more_card(&row(json!({ "id": "one" })), true), None);
}

/// The local times need a known zone, and the zone of a process never changes. Only Unix has it from `TZ`.
#[cfg(unix)]
#[test]
fn the_time_list_says_when_each_time_ends() {
    use asb_board::logic::cards::panel::{time_end_text, time_end_wait_ms};
    use asb_board::logic::cards::times::MUTE_CHOICES;

    let name = "window::panel::the_time_list_says_when_each_time_ends";
    if crate::activity::in_own_process(name, &[("TZ", "America/New_York")]).is_err() {
        return;
    }
    for (now_ms, is_drawer, ends, wait_ms) in [
        (1_790_011_159_999.0, true, ["1:49 PM", "2:19 PM", "9:19 PM", "Tuesday 1:19 PM", ""], 40_021),
        // The clocks change in the night: the summer time starts, and then it ends.
        (1_772_957_759_999.0, true, ["4:45 AM", "5:15 AM", "12:15 PM", "Monday 4:15 AM", ""], 21),
        (1_793_528_130_000.75, false, ["5:45 AM", "6:15 AM", "1:15 PM", "Monday 5:15 AM", "Until you unmute"], 30_020),
    ] {
        assert_eq!(MUTE_CHOICES.map(|choice| time_end_text(is_drawer, choice.name, now_ms)), ends, "{now_ms}");
        assert_eq!(json!(time_end_wait_ms(now_ms)), json!(wait_ms), "{now_ms}");
    }
}

#[test]
fn a_card_key_needs_alt_alone() {
    let alt = ModifierType::ALT_MASK;
    for (key, slot) in [(Key::r, "read"), (Key::D, "drawer"), (Key::m, "mute"), (Key::P, "pin"), (Key::c, "copy")] {
        assert_eq!(card_key_slot(key, alt), Some(slot));
        for other in [NONE, alt | ModifierType::CONTROL_MASK, alt | ModifierType::SHIFT_MASK, ModifierType::SUPER_MASK]
        {
            assert_eq!(card_key_slot(key, other), None, "{key:?} {other:?}");
        }
        // Caps Lock changes nothing.
        assert_eq!(card_key_slot(key, alt | ModifierType::LOCK_MASK), Some(slot));
    }
    assert_eq!(card_key_slot(Key::x, alt), None);
}

#[test]
fn the_keys_on_a_card_move_press_and_open_the_panel() {
    let card = RowFocus::default();
    let press = |key, modifiers| row_key_action(key, modifiers, card);
    for (key, step) in [
        (Key::Up, CardMove::Rows(-1)),
        (Key::Down, CardMove::Rows(1)),
        (Key::Left, CardMove::Columns(-1)),
        (Key::Right, CardMove::Columns(1)),
        (Key::Home, CardMove::First),
        (Key::End, CardMove::Last),
    ] {
        assert_eq!(press(key, NONE), RowKey::Move(step));
        assert_eq!(press(key, ModifierType::CONTROL_MASK), RowKey::Pass);
        assert_eq!(row_key_action(key, NONE, RowFocus { has_open_panel: true, ..card }), RowKey::Pass);
    }
    assert_eq!((press(Key::Menu, NONE), press(Key::F10, ModifierType::SHIFT_MASK)), (RowKey::Panel, RowKey::Panel));
    assert_eq!(press(Key::F10, NONE), RowKey::Pass);
    for key in [Key::space, Key::Return, Key::KP_Enter] {
        // GTK activates the card itself.
        assert_eq!(press(key, NONE), RowKey::Pass);
        assert_eq!(row_key_action(key, NONE, RowFocus { is_on_refused_card: true, ..card }), RowKey::Refuse);
        assert_eq!(row_key_action(key, NONE, RowFocus { is_on_action: true, ..card }), RowKey::Press);
    }
    let choice = RowFocus { has_choice: true, is_on_action: true, ..card };
    assert_eq!(row_key_action(Key::Down, ModifierType::ALT_MASK, choice), RowKey::Choice(1));
    assert_eq!(row_key_action(Key::Up, ModifierType::ALT_MASK, choice), RowKey::Choice(-1));
    assert_eq!(press(Key::Down, ModifierType::ALT_MASK), RowKey::Pass);
}

#[test]
fn the_keys_in_the_panel_move_turn_the_time_and_go_back() {
    for (key, modifiers, is_forward) in [
        (Key::Down, NONE, true),
        (Key::Tab, NONE, true),
        (Key::Up, NONE, false),
        (Key::Tab, ModifierType::SHIFT_MASK, false),
        (Key::ISO_Left_Tab, ModifierType::SHIFT_MASK, false),
    ] {
        assert_eq!(panel_key_action(key, modifiers, false, false), PanelKey::Move(is_forward), "{key:?}");
        assert_eq!(panel_key_action(key, ModifierType::CONTROL_MASK, false, false), PanelKey::Pass, "{key:?}");
    }
    for (key, step) in [(Key::Right, 1), (Key::Left, -1)] {
        assert_eq!(panel_key_action(key, NONE, true, false), PanelKey::Time(step));
        assert_eq!(panel_key_action(key, NONE, false, false), PanelKey::Pass);
    }
    // Escape on the main page belongs to the popover.
    assert_eq!(panel_key_action(Key::Escape, NONE, false, true), PanelKey::Back);
    assert_eq!(panel_key_action(Key::Escape, NONE, false, false), PanelKey::Pass);
}

#[test]
fn an_action_sends_its_route_and_its_body() {
    assert_eq!(thread_route("a/b", "pin"), "/api/threads/a%2Fb/pin");
    assert_eq!(thread_route("50%", "pin"), "/api/threads/50%25/pin");
    assert_eq!(thread_route("../up", "pin"), "/api/threads/..%2Fup/pin");
    let rows = [("one", 0), ("two", 1)].map(|(id, index)| row(json!({ "id": id, "pinned": true, "pinIndex": index })));
    let inputs = ActionInputs { rows: &rows, mute_for: "8h", drawer_for: "always", is_idle: true };
    for (name, sent) in [
        ("mark-read", Some(("mark-read", None))),
        ("mute", Some(("mute", Some(json!({ "durationMs": 28_800_000 }))))),
        ("unmute", Some(("unmute", Some(json!({}))))),
        ("drawer-in", Some(("drawer-in", Some(json!({}))))),
        ("discard-result", Some(("discard-result", Some(json!({ "next": true }))))),
        ("pin-up", Some(("move-pin", Some(json!({ "targetId": "one", "placement": "before" }))))),
        // The last pin has no later place.
        ("pin-down", None),
    ] {
        assert_eq!(action_request(name, "two", &inputs), sent, "{name}");
    }
    let working = ActionInputs { is_idle: false, ..inputs };
    assert_eq!(action_request("discard-result", "two", &working), Some(("discard-result", None)));
}

#[test]
fn an_open_goes_to_the_chat_the_app_or_nowhere() {
    let way = |value: Value| open_way(&row(value), Some("cli"));
    assert_eq!(way(json!({ "remote": true, "chat": true, "canOpen": true })), OpenWay::Chat);
    assert_eq!(way(json!({ "remote": true, "canOpen": false })), OpenWay::Refused);
    assert_eq!(way(json!({ "canResume": true, "canOpen": false })), OpenWay::App(Some("resume")));
    assert_eq!(way(json!({ "canOpen": true, "chat": true })), OpenWay::App(Some("cli")));
    assert_eq!(activation_body(None, None), None);
    assert_eq!(activation_body(Some("cli"), Some("abc")), Some(json!({ "via": "cli", "activationToken": "abc" })));
    for token in ["", "two\nlines", "é", &"x".repeat(257)] {
        assert_eq!(activation_body(None, Some(token)), None);
    }
}

#[test]
fn a_dropped_pin_goes_before_or_after_the_other_one() {
    assert_eq!(dragged_pin("asb-pin:one"), Some("one"));
    assert_eq!((dragged_pin("asb-pin:"), dragged_pin("one")), (None, None));
    assert_eq!(drop_body("two", 49.9, 100), json!({ "targetId": "two", "placement": "before" }));
    assert_eq!(drop_body("two", 50.0, 100), json!({ "targetId": "two", "placement": "after" }));
}
