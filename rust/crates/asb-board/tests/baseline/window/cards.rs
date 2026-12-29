//! The corner buttons and the marks of the cards, and the plan of a render, against `tests/fixtures/make-board-cards-window.py`. Set
//! `ASB_BOARD_CARDS_WINDOW=<file>` for a longer check.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use asb_board::board::hold::ORDER_GAP;
use asb_board::logic::cards::RowMark;
use asb_board::logic::cards::corner::{card_mark, shows_discard_ring};
use asb_board::logic::cards::plan::{
    BoardShape, ColumnPlaces, LayoutChange, LayoutSignature, column_pixel_width, drawer_count, empty_text,
    first_columns, order_gap, pin_order, side_columns,
};
use asb_board::logic::filters::pack_columns;
use asb_board::logic::layout_file::BoardView;
use asb_board::logic::row::{Row, RowRead};
use serde_json::{Value, json};

static DATA: LazyLock<Value> = LazyLock::new(|| {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-cards-window.json");
    let file = std::env::var_os("ASB_BOARD_CARDS_WINDOW").unwrap_or(fixture.into());
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});

fn now() -> f64 {
    DATA["now"].as_f64().unwrap()
}

fn cases(name: &str) -> &'static [Value] {
    DATA[name].as_array().unwrap()
}

fn is_on(value: &Value) -> bool {
    value.as_bool().unwrap()
}

fn sorted(classes: &[(&'static str, bool)]) -> Vec<&'static str> {
    let mut shown: Vec<_> = classes.iter().filter(|(_, is_on)| *is_on).map(|(class, _)| *class).collect();
    shown.sort();
    shown
}

/// The tooltip of Mute has a local time, and the zone of a process never changes. Only Unix has it from `TZ`.
#[cfg(unix)]
mod corner {
    use asb_board::logic::cards::copy::COPY_KINDS;
    use asb_board::logic::cards::corner::{CornerButton, CornerState, corner_buttons};
    use asb_board::logic::cards::times::{DRAWER_CHOICES, MUTE_CHOICES, TimeChoice, limit_left};
    use serde_json::{Value, json};

    use super::{cases, is_on, now, sorted};

    fn choice(choices: &[TimeChoice], name: &Value) -> &'static str {
        choices.iter().find(|choice| *name == choice.name).unwrap().name
    }

    fn shown(button: &CornerButton, is_focusable: bool, keys: Option<&str>) -> Value {
        let mut properties = json!({ "name": button.name });
        if let Some(description) = button.description {
            properties["description"] = json!(description);
        }
        if let Some(keys) = keys {
            properties["keys"] = json!(keys);
        }
        let mut states = json!({ "disabled": button.is_disabled });
        if let Some(is_busy) = button.is_busy {
            states["busy"] = json!(is_busy);
        }
        json!({
            "visible": button.is_visible, "sensitive": button.is_sensitive, "focusable": is_focusable, "classes": sorted(&button.classes),
            "action": button.action, "icon": button.icon, "tooltip": button.tooltip, "properties": properties, "states": states,
        })
    }

    #[test]
    fn the_corner_buttons_are_equal() {
        let name = "window::cards::corner::the_corner_buttons_are_equal";
        if crate::activity::in_own_process(name, &[("TZ", "America/New_York")]).is_err() {
            return;
        }
        for case in cases("cards") {
            let (row, state) = (case["row"].as_object().unwrap(), &case["state"]);
            let state = CornerState {
                zoom: state["zoom"].as_i64().unwrap() as i32,
                column_width: state["width"].as_i64().unwrap() as i32,
                mute_for: choice(&MUTE_CHOICES, &state["muteFor"]),
                drawer_for: choice(&DRAWER_CHOICES, &state["drawerFor"]),
                copy_kind: COPY_KINDS.iter().find(|kind| state["copyKind"] == kind.name).unwrap().name,
                is_active: is_on(&state["active"]),
                is_pending: is_on(&state["pending"]),
                is_read_confirmed: is_on(&state["read"]),
                has_copy_timer: is_on(&state["copied"]),
                mute_done: state["muteDone"].as_str().map(str::to_owned),
                is_copy_tag_shown: is_on(&state["copyTag"]),
                drawer_button: state["drawer"].as_bool(),
                now_ms: now(),
            };
            let buttons = corner_buttons(row, &state);
            let read_key = (buttons.read.action == Some("win.mark-read")).then_some("Alt+R");
            let mut all = json!({
                "read": shown(&buttons.read, buttons.is_read_focusable, read_key),
                "pin": shown(&buttons.pin, true, None),
            });
            if let Some(hover) = &buttons.hover {
                all["copy"] = shown(&hover.copy, true, None);
                all["mute"] = shown(&hover.mute, true, None);
                all["drawer"] = shown(&hover.drawer, true, None);
                assert_eq!(json!(hover.copy.is_visible), case["wide"], "{case}");
            }
            assert_eq!(all, case["buttons"], "{case}");
            assert_eq!(json!(buttons.ends_read_check), case["ends"], "{case}");
            assert_eq!(json!(buttons.hover.and_then(|hover| hover.feedback)), case["feedback"], "{case}");
            if let Some(chips) = case["chips"].as_array() {
                let is_shown = state.is_active && !is_on(&case["state"]["dismissed"]);
                assert_eq!(*chips, [json!(is_shown), json!(!is_shown && limit_left(row, now()) == 0)], "{case}");
            }
        }
    }
}

#[test]
fn the_marks_of_the_cards_are_equal() {
    for case in cases("cards") {
        let row = case["row"].as_object().unwrap();
        for ((is_comfortable, is_lit), expected) in
            [(true, false), (true, true), (false, false)].into_iter().zip(case["marks"].as_array().unwrap())
        {
            let mark = card_mark(row, is_lit);
            let has_offer = is_comfortable && shows_discard_ring(row, now());
            let card = [
                ("asb-unread", mark.is_unread),
                ("asb-drawer", mark.is_stored),
                ("asb-drawer-wait", mark.is_stored_wait),
            ];
            let dot = [
                ("asb-alert", mark.mark == Some(RowMark::Alert)),
                ("asb-question", mark.mark == Some(RowMark::Question)),
                ("asb-stop", mark.mark == Some(RowMark::Stop)),
                ("asb-passive", mark.is_passive),
                ("asb-discard", mark.mark == Some(RowMark::Discard) || has_offer),
            ];
            let shown = json!({
                "card": sorted(&card), "dot": sorted(&dot), "visible": mark.mark.is_some() || has_offer, "glyph": mark.glyph(),
                "pin": row.truthy("pinned") && mark.mark.is_none(),
            });
            assert_eq!(shown, *expected, "{case}");
        }
    }
}

#[test]
fn the_columns_of_a_view_are_equal() {
    for case in cases("ranges") {
        let places = ColumnPlaces { width: case[0].as_i64().unwrap() as i32, start: 4, gap: 12 };
        let (first, end) = places.range(case[1].as_f64().unwrap(), case[2].as_f64().unwrap(), is_on(&case[3]));
        assert_eq!([json!(first), json!(end)], [case[4].clone(), case[5].clone()], "{case}");
    }
}

/// The same steps as in `render_board`
#[test]
fn the_plan_of_a_render_is_equal() {
    for steps in cases("plans") {
        let (mut old, mut filled): (Option<LayoutSignature>, _) = (None, BTreeSet::new());
        for step in steps.as_array().unwrap() {
            let thread = |row: &Value| json!({ "id": row[0], "pinned": row[1], "pinIndex": row[2], "drawer": row[3], "archived": row[4], ORDER_GAP: row[5] });
            let threads: Vec<Value> = step["threads"].as_array().unwrap().iter().map(thread).collect();
            let rows: Vec<Row> = threads.iter().map(|row| row.as_object().unwrap().clone()).collect();
            let rows = &rows[..step["rows"].as_u64().unwrap() as usize];
            let dashboard = json!({ "threads": threads });
            let dashboard = dashboard.as_object().unwrap();
            let number = |key: &str| step[key].as_f64().unwrap();
            let [width, height] = [0, 1].map(|index| step["size"][index].as_f64().unwrap());
            let view = if step["view"] == "compact" { BoardView::Compact } else { BoardView::Comfortable };
            let packed = pack_columns(rows, width, height, 240, number("rowHeight") as i32);
            let column_width = column_pixel_width(width as i32, packed.columns);
            let drawer = drawer_count(dashboard, is_on(&step["archived"]));
            let shape = BoardShape { columns: packed.columns, capacity: packed.capacity, column_width, view };
            let part = |part: &&[Row]| part.iter().map(|row| (row.text("id").to_owned(), order_gap(row))).collect();
            let signature = LayoutSignature {
                shape,
                empty_text: empty_text(dashboard, is_on(&step["drawerView"]), drawer),
                parts: packed.parts.iter().map(part).collect(),
            };
            let change = signature.change_from(old.as_ref());
            if change == LayoutChange::Repack {
                filled = BTreeSet::new();
            }
            let (page, count) = (number("page"), packed.parts.len());
            let places = ColumnPlaces { width: column_width, start: 4, gap: 12 };
            let restored = places.restored(number("position"), page, count);
            let shown = places.range(restored, page, false);
            let has_card = |part: &&[Row]| part.iter().any(|row| step["focused"] == row.text("id"));
            let has_two = view == BoardView::Comfortable && old.as_ref().is_none_or(|old| old.shape.view == view);
            filled =
                first_columns(shown, has_two, filled.into_iter().chain(packed.parts.iter().position(has_card)), count);
            let side = side_columns(shown, places.range(restored - page, 3.0 * page, false), &filled, count);
            let result = match change {
                LayoutChange::Repack => "repack",
                LayoutChange::Reorder => "reorder",
                LayoutChange::Nothing => "nothing",
            };
            let plan = json!({
                "result": result, "filled": filled, "side": side, "view columns": [shown.0, shown.1], "width": column_width,
                "columns": packed.columns, "pins": pin_order(dashboard), "drawer": drawer, "empty": signature.empty_text,
            });
            for (key, value) in plan.as_object().unwrap() {
                assert_eq!(*value, step[key], "{key}: {step}");
            }
            old = Some(signature);
        }
    }
}
