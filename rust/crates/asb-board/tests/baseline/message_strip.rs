//! The count strip without widgets against `tests/fixtures/make-board-chat-parts.py`: the places, the steps of the cursor, and the name row with
//! made-up text widths.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asb_board::logic::messages::MessagesReply;
use asb_board::logic::messages::strip::{RowText, StripAction, StripKey, StripSize, StripState};
use asb_core::js;
use serde_json::{Value, json};

#[derive(Clone)]
struct Text {
    text: Rc<RefCell<String>>,
    width: Rc<Cell<i32>>,
}

impl RowText for Text {
    fn width(&self) -> i32 {
        self.width.get()
    }

    fn height(&self) -> i32 {
        0
    }

    fn cut(&self, units: i32) {
        self.width.set(self.width.get().min(units / 1024));
        self.text.borrow_mut().push_str(" (cut)");
    }
}

fn made_up_text(text: &str, scale: f64) -> Text {
    let width: u32 = text.chars().map(|character| 3 + character as u32 * 7 % 6).sum();
    let width = (f64::from(width) * (11.0 * scale) / 11.0).round_ties_even() as i32;
    Text { text: Rc::new(RefCell::new(text.into())), width: Rc::new(Cell::new(width)) }
}

fn placed(items: &[(Text, f64)]) -> Vec<Value> {
    items.iter().map(|(text, x)| json!([*text.text.borrow(), text.width(), x])).collect()
}

/// Python writes whole numbers of floats and of ints in two ways.
fn is_equal(found: &Value, expected: &Value) -> bool {
    match (found, expected) {
        (Value::Number(found), Value::Number(expected)) => found.as_f64() == expected.as_f64(),
        (Value::Array(found), Value::Array(expected)) => {
            found.len() == expected.len() && found.iter().zip(expected).all(|(one, other)| is_equal(one, other))
        }
        _ => found == expected,
    }
}

#[track_caller]
fn check(name: &str, case: &Value, found: Value, expected: &Value) {
    assert!(is_equal(&found, expected), "{name}\n  Rust     {found}\n  baseline {expected}\n  of {case}");
}

fn reply(case: &Value) -> MessagesReply {
    let counts = case["counts"].as_array().unwrap().iter().zip(case["starts"].as_array().unwrap());
    let messages: Vec<Value> = counts
        .flat_map(|(counts, start)| {
            let [count, not_sent] = [0, 1].map(|index| counts[index].as_u64().unwrap());
            (0..count).map(move |number| {
                let status = if number < not_sent { "not-sent" } else { "accepted" };
                json!({ "id": "m", "from": "a", "to": "b", "atMs": start, "status": status })
            })
        })
        .collect();
    let buckets = json!({ "unit": case["unit"], "startsMs": case["starts"] });
    let reply = json!({ "nowMs": case["now"], "messages": messages, "buckets": buckets });
    MessagesReply::read(reply.as_object().unwrap()).unwrap()
}

fn key(name: &str) -> Option<StripKey> {
    Some(match name {
        "Left" | "KP_Left" => StripKey::Previous,
        "Right" => StripKey::Next,
        "Home" => StripKey::First,
        "End" => StripKey::Last,
        "Return" | "space" | "KP_Enter" => StripKey::Open,
        "Tab" => return None,
        other => panic!("{other}"),
    })
}

/// What the widget does with the pointer, the keys, and the focus
fn play(state: &mut StripState, step: &Value, size: StripSize, reply: &MessagesReply, opened: &mut Vec<Value>) {
    let x = || step[1].as_f64().unwrap();
    match step[0].as_str().unwrap() {
        "move" => {
            state.is_keyboard = false;
            state.hover = state.bucket_at(x(), size);
        }
        "click" => {
            if let Some(index) = state.bucket_at(x(), size).filter(|index| state.is_target(*index)) {
                opened.push(json!([index, false]));
            }
        }
        "leave" => state.hover = None,
        "focus" => {
            if state.open.is_some() && state.hover.is_none() {
                (state.is_keyboard, state.hover) = (true, state.open);
            }
        }
        "update" => state.update(reply).unwrap(),
        "key" => {
            let action = key(step[1].as_str().unwrap()).map_or(StripAction::Unused, |key| state.key(key));
            match action {
                StripAction::Open(index) => opened.push(json!([index, false])),
                StripAction::Move(index) => (state.is_keyboard, state.hover) = (true, Some(index)),
                StripAction::Unused | StripAction::Nothing => {}
            }
            assert_eq!(step[2], action != StripAction::Unused, "{step}");
        }
        other => panic!("{other}"),
    }
}

fn check_case(case: &Value) {
    let size = StripSize {
        width: case["width"].as_i64().unwrap() as i32,
        text_scale: case["scale"].as_f64().unwrap(),
        factor: case["factor"].as_i64().unwrap() as i32,
    };
    let (mut state, reply) = (StripState::default(), reply(case));
    state.set_scale(size.text_scale);
    state.update(&reply).unwrap();
    state.open = case["open"].as_u64().map(|index| index as usize);
    let make = |text: &str| made_up_text(text, size.text_scale);
    check("height", case, state.height().into(), &case["height"]);
    check("label", case, state.accessible_label().into(), &case["label"]);
    if !state.buckets.is_empty() {
        let names = state.names(size, make).unwrap();
        check("names", case, json!([placed(&names.ends), placed(&names.caption), names.dot_x]), &case["names"]);
        check("radius", case, state.dot_radius(size).into(), &case["radius"]);
        let points = state.points(size);
        let points = state.buckets.iter().enumerate().map(|(index, bucket)| {
            let ((x, y), slot) = (points[index], state.slot(index, size));
            assert_eq!(state.point(index, size).unwrap(), (x, y));
            json!([state.x(index, size), state.y(bucket.count, size), x, y, slot.0, slot.1])
        });
        check("points", case, points.collect(), &case["points"]);
    }
    for line in case["steps"].as_array().unwrap() {
        let (step, expected, mut opened) = (&line[0], &line[1], Vec::new());
        play(&mut state, step, size, &reply, &mut opened);
        let description = state.hover.map(|index| state.description(index).unwrap());
        let tooltip = state.tooltip().unwrap();
        let mut found =
            vec![json!(state.hover), state.is_keyboard.into(), json!(description), json!(tooltip), opened.into()];
        if let Some(index) = state.hover {
            let readout = state.hover_names(index, size, make).unwrap();
            let text = readout.text.text.borrow().clone();
            found.extend([placed(&readout.ends).into(), text.into(), readout.text.width().into()]);
            found.extend([readout.x.into(), readout.icon_x.into(), readout.icon.into()]);
        }
        check(&step.to_string(), case, found.into(), expected);
    }
}

#[test]
fn the_count_strip_is_equal_in_300_replies() {
    let name = "message_strip::the_count_strip_is_equal_in_300_replies";
    if crate::activity::in_own_process(name, &[("TZ", "America/New_York")]).is_err() {
        return;
    }
    let data = js::parse(include_str!("../fixtures/board-chat-parts.json")).unwrap();
    let strips = data["strips"].as_array().unwrap();
    strips.iter().for_each(check_case);
    assert_eq!(strips.len(), 300);
}
