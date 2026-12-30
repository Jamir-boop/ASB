//! What the keys, the wheel, the order hold, and the filters of the board do.

use std::rc::Rc;

use asb_board::board::filters::{
    FilterRow, app_profile_keys, chip_name, chip_row, filter_row_state, set_filter_row, toggled_fold,
};
use asb_board::board::geometry::grown_card_heights;
use asb_board::board::hold::{BoardOrder, ORDER_GAP, OrderInputs, held_columns, hold_wait_ms, is_order_changed};
use asb_board::board::keys::{NumberKey, number_key_action};
use asb_board::board::scroll::{WheelScroll, spring_start, wheel_scroll};
use asb_board::logic::cards::STATES;
use asb_board::logic::cards::plan::order_gap;
use asb_board::logic::filters::{BoardFilter, filter_profiles};
use asb_board::logic::row::{Row, RowRead};
use gtk::gdk::{Key, ModifierType};
use serde_json::{Value, json};

#[test]
fn control_with_a_number_opens_a_card_and_with_plus_or_minus_zooms() {
    let (none, control, shift) = (ModifierType::empty(), ModifierType::CONTROL_MASK, ModifierType::SHIFT_MASK);
    for (key, modifiers, expected) in [
        (Key::Control_L, none, NumberKey::Hold(true)),
        (Key::Control_R, shift, NumberKey::Hold(false)),
        (Key::_1, control, NumberKey::Open(1)),
        (Key::KP_9, control, NumberKey::Open(9)),
        (Key::_1, none, NumberKey::Other(false)),
        (Key::_1, control | shift, NumberKey::Other(true)),
        (Key::_0, control, NumberKey::Zoom(0)),
        (Key::plus, control | shift, NumberKey::Zoom(1)),
        (Key::equal, control, NumberKey::Zoom(1)),
        (Key::KP_Subtract, control, NumberKey::Zoom(-1)),
        (Key::minus, control | ModifierType::ALT_MASK, NumberKey::Other(true)),
        // Caps Lock and Num Lock change nothing.
        (Key::_2, control | ModifierType::LOCK_MASK | ModifierType::from_bits_retain(16), NumberKey::Open(2)),
        (Key::a, control, NumberKey::Other(true)),
    ] {
        assert_eq!(number_key_action(key, modifiers), expected, "{key:?} {modifiers:?}");
    }
}

#[test]
fn a_wheel_event_scrolls_from_the_target_of_the_last_one() {
    let range = [0.0, 1000.0, 100.0];
    let glide = |running| wheel_scroll(range, 32.0, 2.0, running, true);
    assert_eq!(wheel_scroll([0.0, 0.0, 0.0], 32.0, 1.0, None, true), WheelScroll::Stop);
    assert_eq!(wheel_scroll(range, 32.0, 2.0, None, false), WheelScroll::Jump(164.0));
    assert_eq!(glide(None), WheelScroll::Glide(164.0));
    assert_eq!(glide(Some((200.0, 1.0))), WheelScroll::Glide(264.0));
    // The other direction starts at the shown place.
    assert_eq!(glide(Some((200.0, -1.0))), WheelScroll::Glide(164.0));
    assert_eq!(glide(Some((1000.0, 1.0))), WheelScroll::Keep);
    assert_eq!(wheel_scroll([0.0, 1000.0, 999.8], 32.0, 2.0, None, true), WheelScroll::Jump(1000.0));
    // The spring starts at most 20 times the distance fast, and stops less than half a pixel before its end.
    assert_eq!(spring_start(5000.0, 100.0), (2000.0, 0.0005));
    assert_eq!((spring_start(500.0, 100.0).0, spring_start(-5000.0, -100.0).0), (500.0, -2000.0));
}

fn rows(ids: &[&str]) -> Vec<Rc<Row>> {
    ids.iter().map(|id| Rc::new(json!({ "id": id }).as_object().unwrap().clone())).collect()
}

#[test]
fn a_held_order_keeps_the_places_and_leaves_a_gap_for_a_deleted_card() {
    let shown = vec![rows(&["a", "b", "c"]), rows(&["d", "e"])];
    assert!(!is_order_changed(&shown, &shown.clone()));
    assert!(is_order_changed(&shown, &[rows(&["b", "a", "c"]), rows(&["d", "e"])]));
    let threads = [json!({ "id": "e" }), json!({ "id": "c", "title": "New" }), json!({ "id": "a" })];
    let held = held_columns(&shown, &threads, &[]);
    let places = |part: &Vec<Rc<Row>>| -> Vec<(String, i64)> {
        part.iter().map(|row| (row.text("id").to_owned(), order_gap(row))).collect()
    };
    let places: Vec<_> = held.iter().map(places).collect();
    assert_eq!(places, [vec![("a".into(), 0), ("c".into(), 1)], vec![("e".into(), 1)]]);
    assert_eq!(held[0][1].text("title"), "New");
    // The gap goes with the next order.
    assert!(held[0][1].contains_key(ORDER_GAP) && is_order_changed(&held, &held.clone()));
}

#[test]
fn a_change_of_the_filters_or_of_the_pin_order_applies_at_once() {
    let order = |card_limit, pins: &[&str]| BoardOrder {
        inputs: OrderInputs { card_limit, ..OrderInputs::default() },
        pins: pins.iter().map(|&pin| pin.into()).collect(),
    };
    let last = order(120, &["a", "b"]);
    assert!(last.is_applied_at_once(None) && !last.is_applied_at_once(Some(&last)));
    assert!(order(50, &["a", "b"]).is_applied_at_once(Some(&last)));
    assert!(order(120, &["b", "a"]).is_applied_at_once(Some(&last)));
    // A pin and an unpin wait.
    assert!(!order(120, &["a"]).is_applied_at_once(Some(&last)));
    assert!(!order(120, &["a", "b", "c"]).is_applied_at_once(Some(&last)));
}

#[test]
fn a_hold_waits_whole_milliseconds() {
    let waits = [(1.0, 0.0), (1.0, 0.25), (0.5, 0.4999), (1.0, 0.9999999), (1.0, 1.0), (1.0, 3.0)];
    assert_eq!(
        waits.map(|(hold, elapsed)| hold_wait_ms(hold, elapsed)),
        [Some(1000), Some(750), Some(1), Some(1), None, None]
    );
}

#[test]
fn an_app_row_changes_its_profiles_and_a_profile_makes_it_mixed() {
    let profile = |id: &str, label: &str| json!({ "id": id, "provider": "codex", "label": label, "color": "#d97757" });
    let providers: Value = json!([profile("codex", "Work"), profile("codex-two", "Home")]);
    let model = filter_profiles(json!({ "providers": providers, "threads": [] }).as_object().unwrap());
    let machine = model[0].machine.clone();
    let app = FilterRow::App(format!("{machine}:codex"));
    let profile = FilterRow::Profile(model[0].apps[0].profiles[0].key.clone());
    let mut filter = BoardFilter::default();
    let change = |filter: &mut BoardFilter, row: &FilterRow, is_on| {
        let is_changed = set_filter_row(filter, &model, row, is_on);
        (is_changed, filter.profiles.len(), filter_row_state(filter, &model, &app))
    };
    assert_eq!(change(&mut filter, &app, true), (true, 2, (true, false)));
    assert_eq!(change(&mut filter, &profile, false), (true, 1, (false, true)));
    assert_eq!(change(&mut filter, &app, false), (true, 0, (false, false)));
    // A profile that left the model is not added.
    assert_eq!(change(&mut filter, &FilterRow::Profile("gone|codex".into()), true).1, 0);
    // Pending says if it changed.
    assert!(set_filter_row(&mut filter, &model, &FilterRow::Pending, true) && filter.pending_only);
    assert!(!set_filter_row(&mut filter, &model, &FilterRow::Pending, true));
    // A machine that left the group goes out of the folded ones.
    let folded = toggled_fold(&["gone".into()], &model, &machine);
    assert_eq!(folded, std::slice::from_ref(&machine));
    assert!(toggled_fold(&folded, &model, &machine).is_empty());
}

#[test]
fn a_row_of_an_app_that_left_the_model_is_on_and_has_no_keys() {
    let row = FilterRow::App("m1:codex".into());
    let mut filter = BoardFilter::default();
    assert_eq!(filter_row_state(&filter, &[], &row), (true, false));
    assert!(app_profile_keys(&[], "m1:codex").is_empty() && !set_filter_row(&mut filter, &[], &row, true));
    assert_eq!(chip_row("all"), None);
    assert_eq!(
        STATES.map(|state| chip_row(&format!("state:{state}"))),
        STATES.map(|state| Some(FilterRow::State(state)))
    );
}

#[test]
fn the_card_heights_grow_with_their_lines_and_a_chip_name_is_cut_at_18_letters() {
    for (title, small, heights) in [(0, 0, [22, 68]), (3, 2, [25, 78]), (4, 3, [26, 82])] {
        assert_eq!(json!(grown_card_heights(|size| if size == 13 { title } else { small })), json!(heights));
    }
    assert_eq!(chip_name(&"é".repeat(18)), "é".repeat(18));
    assert_eq!(chip_name(&"é".repeat(19)), "é".repeat(17) + "…");
}
