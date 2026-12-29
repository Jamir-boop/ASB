//! What the keys, the wheel, the order hold, and the filters of the board do, against the baseline (`controls` of `make-board-window.py`).

use std::rc::Rc;
use std::sync::LazyLock;

use asb_board::board::filters::{
    FilterRow, app_profile_keys, chip_name, chip_row, filter_row_state, set_filter_row, toggled_fold,
};
use asb_board::board::geometry::grown_card_heights;
use asb_board::board::hold::{BoardOrder, OrderInputs, held_columns, hold_wait_ms, is_order_changed};
use asb_board::board::keys::{NumberKey, number_key_action};
use asb_board::board::scroll::{WheelScroll, spring_start, wheel_scroll};
use asb_board::logic::cards::STATES;
use asb_board::logic::filters::{BoardFilter, filter_chips, filter_profiles};
use asb_board::logic::row::Row;
use gtk::gdk;
use gtk::glib::translate::from_glib;
use serde_json::{Value, json};

static CASES: LazyLock<Value> = LazyLock::new(|| {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-window.json");
    let mut cases: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    cases["controls"].take()
});

fn cases(name: &str) -> &'static [Value] {
    CASES[name].as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn numbers<const N: usize>(value: &Value) -> [f64; N] {
    std::array::from_fn(|index| value[index].as_f64().unwrap())
}

#[test]
fn each_key_with_each_modifier_state_does_the_same() {
    let modifiers: Vec<_> = cases("modifiers").iter().map(|value| value.as_u64().unwrap() as u32).collect();
    for case in cases("keys") {
        let code = case[0].as_u64().unwrap() as u32;
        // The type only wraps the number.
        #[allow(unsafe_code)]
        let key: gdk::Key = unsafe { from_glib(code) };
        for (state, expected) in modifiers.iter().zip(text(&case[1]).chars()) {
            let letter = match number_key_action(key, gdk::ModifierType::from_bits_retain(*state)) {
                NumberKey::Hold(is_alone) => {
                    if is_alone {
                        'H'
                    } else {
                        'h'
                    }
                }
                NumberKey::Open(number) => char::from_digit(number, 10).unwrap(),
                NumberKey::Zoom(0) => '0',
                NumberKey::Zoom(steps) => {
                    if steps > 0 {
                        '+'
                    } else {
                        '-'
                    }
                }
                NumberKey::Other(has_control) => {
                    if has_control {
                        'c'
                    } else {
                        '.'
                    }
                }
            };
            assert_eq!(letter, expected, "key {code:#x}, modifiers {state:#x}");
        }
    }
}

/// The same values. The JSON library reads some numbers with another last digit.
fn is_near(value: &Value, expected: &Value) -> bool {
    match (value, expected) {
        (Value::Array(values), Value::Array(expected)) => {
            values.len() == expected.len()
                && values.iter().zip(expected).all(|(value, expected)| is_near(value, expected))
        }
        _ => match (value.as_f64(), expected.as_f64()) {
            (Some(value), Some(expected)) => (value - expected).abs() <= expected.abs() * 1e-14,
            _ => value == expected,
        },
    }
}

#[test]
fn each_wheel_event_scrolls_to_the_same_place_with_the_same_speed() {
    for case in cases("wheel") {
        let range @ [_, _, current] = numbers(&case["range"]);
        let running = case["running"].as_array().map(|_| numbers::<2>(&case["running"]).into());
        let [distance, delta, velocity] = ["distance", "delta", "velocity"].map(|key| case[key].as_f64().unwrap());
        let done = match wheel_scroll(range, distance, delta, running, case["spring"].as_bool().unwrap()) {
            WheelScroll::Stop => json!([["stop"]]),
            WheelScroll::Jump(place) => json!([["stop"], ["jump", place]]),
            WheelScroll::Keep => json!([]),
            WheelScroll::Glide(target) => {
                let (speed, end) = spring_start(velocity, target - current);
                json!([["speed", speed], ["end", end], ["glide", target]])
            }
        };
        assert!(is_near(&done, &case["done"]), "{done} {case}");
    }
}

fn rows(value: &Value) -> Vec<Rc<Row>> {
    value.as_array().unwrap().iter().map(|row| Rc::new(row.as_object().unwrap().clone())).collect()
}

#[test]
fn the_held_order_has_the_same_cards_and_gaps() {
    for steps in cases("hold") {
        let (mut shown, mut last): (Vec<Vec<Rc<Row>>>, Option<BoardOrder>) = (Vec::new(), None);
        for step in steps.as_array().unwrap() {
            let all = rows(&step["rows"]);
            let mut rest = &all[..];
            let parts = step["parts"].as_array().unwrap().iter().map(|size| {
                let (part, others) = rest.split_at(size.as_u64().unwrap() as usize);
                rest = others;
                part.to_vec()
            });
            let parts: Vec<_> = parts.collect();
            // The number of the filters is the card limit here: a change of one input is a change of all.
            let inputs =
                OrderInputs { card_limit: step["inputs"].as_u64().unwrap() as usize, ..OrderInputs::default() };
            let pins = step["pins"].as_array().unwrap().iter().map(|pin| text(pin).to_owned()).collect();
            let order = BoardOrder { inputs, pins };
            let is_applied = order.is_applied_at_once(last.as_ref()) || step["now"].as_bool().unwrap();
            let is_held = !is_applied && is_order_changed(&shown, &parts);
            assert_eq!(is_held, step["pending"].as_bool().unwrap(), "{step}");
            shown = if is_held { held_columns(&shown, step["threads"].as_array().unwrap(), &all) } else { parts };
            let columns: Vec<Vec<&Row>> = shown.iter().map(|part| part.iter().map(|row| &**row).collect()).collect();
            assert_eq!(json!(columns), step["shown"], "{step}");
            last = Some(order);
        }
    }
}

#[test]
fn a_hold_waits_whole_milliseconds() {
    let waits = [(1.0, 0.0), (1.0, 0.25), (0.5, 0.4999), (1.0, 0.9999999), (1.0, 1.0), (1.0, 3.0)];
    assert_eq!(
        waits.map(|(hold, elapsed)| hold_wait_ms(hold, elapsed)),
        [Some(1000), Some(750), Some(1), Some(1), None, None]
    );
}

fn filter_row(action: &str) -> FilterRow {
    match action.strip_prefix("app:") {
        Some(app) => FilterRow::App(app.into()),
        None => chip_row(action).unwrap(),
    }
}

#[test]
fn each_filter_change_gives_the_same_filters_checks_and_chips() {
    for case in cases("filters") {
        let models = [0, 1].map(|index| filter_profiles(case["lists"][index].as_object().unwrap()));
        let mut filter = BoardFilter::default();
        let first = &case["steps"][0];
        let is_gone_folded = first["folded"].as_array().unwrap().iter().any(|machine| machine == "gone");
        let mut folded: Vec<String> = Vec::from_iter(is_gone_folded.then(|| "gone".into()));
        for step in case["steps"].as_array().unwrap() {
            let model = &models[step["list"].as_u64().unwrap() as usize];
            let keys = |model: &[_]| -> Vec<String> {
                let apps = model.iter().flat_map(|machine: &asb_board::logic::filters::MachineProfiles| &machine.apps);
                apps.flat_map(|app| &app.profiles).map(|profile| profile.key.clone()).collect()
            };
            let known = keys(model);
            filter.profiles.retain(|key| known.contains(key));
            let (action, is_on) = (text(&step["action"]), step["on"].as_bool().unwrap());
            let is_changed = match text(&step["kind"]) {
                "row" => set_filter_row(&mut filter, model, &filter_row(action), is_on),
                "archive" => set_filter_row(&mut filter, model, &FilterRow::Archive, is_on),
                // A chip exists only for a state, a profile, or a switch.
                "chip" => chip_row(action).is_some_and(|row| set_filter_row(&mut filter, model, &row, false)),
                "only" => {
                    let key = action.strip_prefix("profile:").unwrap();
                    let is_known = known.iter().any(|known| known == key);
                    if is_known {
                        filter.profiles = [key.to_owned()].into();
                    }
                    is_known
                }
                _ => {
                    folded = toggled_fold(&folded, model, action);
                    false
                }
            };
            folded.sort();
            assert_eq!(is_changed, step["changed"].as_bool().unwrap(), "{step}");
            let mut states: Vec<_> = filter.states.iter().collect();
            states.sort();
            let checks = case["actions"].as_array().unwrap().iter().map(|action| {
                match filter_row_state(&filter, model, &filter_row(text(action))) {
                    (_, true) => 'm',
                    (is_on, false) => {
                        if is_on {
                            '1'
                        } else {
                            '0'
                        }
                    }
                }
            });
            let chips = filter_chips(&filter, model, None);
            let chips: Vec<_> = chips.iter().map(|chip| json!([chip.key, chip_name(&chip.label)])).collect();
            assert_eq!(
                json!([
                    filter.pending_only,
                    filter.archived,
                    states,
                    filter.profiles,
                    folded,
                    checks.collect::<String>(),
                    chips
                ]),
                json!(["pending", "archived", "states", "profiles", "folded", "checks", "chips"].map(|key| &step[key])),
                "{step}"
            );
        }
    }
}

#[test]
fn a_row_of_an_app_that_left_the_model_is_on_and_has_no_keys() {
    let row = filter_row("app:m1:codex");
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
    for case in cases("growth") {
        let [title, small] = numbers::<2>(case).map(|growth| growth as i32);
        assert_eq!(json!(grown_card_heights(|size| if size == 13 { title } else { small })), case[2]);
    }
    for case in cases("chips") {
        assert_eq!(chip_name(text(&case[0])), text(&case[1]));
    }
}
