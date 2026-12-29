//! The texts of the cards and of the row panel, the keys on them, and the requests of their actions, against `tests/fixtures/make-board-panel.py`.
//! Set `ASB_BOARD_PANEL=<file>` for a longer check.

use std::rc::Rc;
use std::sync::LazyLock;

use asb_board::board::dashboard::take_list;
use asb_board::board::panel::{CardMove, PanelKey, RowFocus, RowKey, card_key_slot, panel_key_action, row_key_action};
use asb_board::logic::cards::actions::{
    ActionInputs, OpenWay, ShownList, action_request, activation_body, answered_list, dragged_pin, drop_body, open_way,
    thread_route,
};
use asb_board::logic::cards::row_panel_controls;
use asb_board::logic::row::Row;
use gtk::gdk;
use serde_json::{Value, json};

static DATA: LazyLock<Value> = LazyLock::new(|| {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-panel.json");
    let file = std::env::var_os("ASB_BOARD_PANEL").unwrap_or(fixture.into());
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});

fn cases(name: &str) -> &'static [Value] {
    DATA[name].as_array().unwrap()
}

fn is_on(value: &Value) -> bool {
    value.as_bool().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn map(value: &Value) -> &Row {
    value.as_object().unwrap()
}

fn rows(value: &Value) -> Vec<Row> {
    value.as_array().unwrap().iter().map(|row| map(row).clone()).collect()
}

/// The local times need the zone of the baseline, and the zone of a process never changes. Only Unix has it from `TZ`.
#[cfg(unix)]
mod local_time {
    use asb_board::logic::cards::copy::COPY_KINDS;
    use asb_board::logic::cards::ellipsis::card_title;
    use asb_board::logic::cards::panel::{
        PANEL_SLOTS, PanelData, PanelState, PanelView, time_end_text, time_end_wait_ms,
    };
    use asb_board::logic::cards::row_text::{RowTimes, spoken_name};
    use asb_board::logic::cards::times::{DRAWER_CHOICES, MUTE_CHOICES, TimeChoice};
    use asb_board::logic::tooltip::{tooltip_description, tooltip_model};

    use super::*;

    fn choice(choices: &[TimeChoice], name: &Value) -> &'static str {
        choices.iter().find(|choice| *name == choice.name).unwrap().name
    }

    fn in_new_york(test: &str) -> bool {
        let name = format!("window::panel::local_time::{test}");
        crate::activity::in_own_process(&name, &[("TZ", "America/New_York")]).is_ok()
    }

    /// The text of a part of the card. The fixture has only the parts with a text.
    fn part<'a>(case: &'a Value, name: &str) -> &'a str {
        case.get(name).map_or("", text)
    }

    #[test]
    fn the_texts_of_the_cards_are_equal() {
        if !in_new_york("the_texts_of_the_cards_are_equal") {
            return;
        }
        let mut more_cards = 0;
        for case in cases("texts") {
            let (row, now) = (map(&case["row"]), case["now"].as_f64().unwrap());
            let is_comfortable = case["view"] == "comfortable";
            let times = RowTimes::new(row, now);
            let signature = json!([
                times.duration,
                times.meta,
                times.countdown,
                times.is_muted,
                times.mute_time,
                times.mute_flag,
                times.is_in_drawer,
                times.drawer_time
            ]);
            assert_eq!(signature, case["times"], "{case}");
            if let Some(more) = times.more_card(row, is_comfortable) {
                more_cards += 1;
                let age = if is_comfortable { "age_label" } else { "where_label" };
                assert_eq!((more.age.as_str(), &json!(more.accessible_name)), (part(case, age), &case["name"]));
                continue;
            }
            assert_eq!(times.state_text(row), part(case, "state_label"), "{case}");
            assert_eq!(times.is_limited(), is_on(&case["limited"]), "{case}");
            assert_eq!(
                (times.mute_time.as_str(), times.drawer_time.as_str()),
                (part(case, "mute_time"), part(case, "drawer_time"))
            );
            if is_comfortable {
                assert_eq!(times.comfortable_age(), part(case, "age_label"), "{case}");
                assert_eq!(times.comfortable_where(row).unwrap_or_default(), part(case, "where_label"), "{case}");
            } else {
                assert_eq!(times.compact_time(), part(case, "working_time"), "{case}");
            }
            let is_opening = is_on(&case["opening"]);
            let title = if is_opening {
                "Opening…".into()
            } else {
                card_title(row.get("title").map_or("", |title| text(title)))
            };
            assert_eq!(title, part(case, "title_label"), "{case}");
            let name = spoken_name(&times.accessible_name(row, now), row, &times.duration, is_opening, now);
            assert_eq!(name, text(&case["name"]), "{case}");
            let tooltip = tooltip_model(row, now, "/home/person", text(&case["error"]), false, false);
            assert_eq!(tooltip_description(&tooltip), text(&case["description"]), "{case}");
        }
        assert!(more_cards > 10 && cases("texts").len() > 700);
    }

    /// What a row of the panel shows: the update of `board/panel_rows.rs` on plain data
    #[derive(Clone, Default)]
    struct Line {
        label: String,
        name: Option<String>,
        icon: Option<String>,
        caption: String,
        tooltip: Option<String>,
        description: Option<String>,
        is_hidden: bool,
        is_insensitive: bool,
        classes: Vec<&'static str>,
        is_busy: bool,
        is_disabled: bool,
    }

    impl Line {
        fn set_label(&mut self, text: &str) {
            (self.label, self.name) = (text.into(), Some(text.into()));
        }

        fn set_class(&mut self, class: &'static str, is_on: bool) {
            self.classes.retain(|known| *known != class);
            if is_on {
                self.classes.push(class);
            }
        }

        fn set_caption(&mut self, text: &str) {
            self.caption = text.into();
            self.set_class("asb-panel-captioned", !text.is_empty());
        }

        fn set_off(&mut self, is_off: bool, is_pending: bool) {
            self.set_class("asb-action-pending", is_off);
            self.set_class("asb-panel-off", is_off && !is_pending);
            (self.is_busy, self.is_disabled) = (is_pending, is_off || self.is_insensitive);
        }

        fn json(&self) -> Vec<Value> {
            let mut classes = self.classes.clone();
            classes.sort();
            vec![
                json!(self.label),
                json!(self.name),
                json!(self.icon),
                json!(self.caption),
                json!(self.tooltip),
                json!(self.description),
                json!(!self.is_hidden),
                json!(!self.is_insensitive),
                json!(classes.join(" ")),
                json!(self.is_busy),
                json!(self.is_disabled),
            ]
        }
    }

    #[derive(Default)]
    struct Panel {
        data: Option<PanelData>,
        first_slots: Vec<&'static str>,
        open: Line,
        actions: [Line; PANEL_SLOTS.len()],
        copies: [Line; COPY_KINDS.len()],
    }

    impl Panel {
        fn update(&mut self, step: &Value) {
            let (row, now_ms) = (map(&step["row"]), step["now"].as_f64().unwrap());
            let known: Vec<Row> = step["rows"].as_array().unwrap().iter().map(|id| self.listed(id, row)).collect();
            let is_pending = is_on(&step["pending"]);
            let kind = |value: &Value| COPY_KINDS.iter().find(|kind| *value == kind.name).map(|kind| kind.name);
            let state = PanelState {
                mute_for: choice(&MUTE_CHOICES, &step["muteFor"]),
                drawer_for: choice(&DRAWER_CHOICES, &step["drawerFor"]),
                copy_kind: kind(&step["copyKind"]).unwrap(),
                is_drawer_times: step["slot"] == "drawer",
                is_pending,
                is_opening: is_on(&step["opening"]),
                open_error: text(&step["error"]).into(),
                copied: kind(&step["copied"]),
                copy_error: text(&step["copyError"]).into(),
            };
            let mut copied = state.copied;
            let view = PanelView {
                now_ms,
                home_folder: "/home/person",
                is_drawer_view: is_on(&step["drawerView"]),
                has_background_counts: is_on(&step["counts"]),
            };
            let data = PanelData::new(row, &known, state, self.data.as_ref().map(|old| &old.controls), view);
            assert_eq!(self.data.as_ref() != Some(&data), is_on(&step["changed"]), "{step}");
            if self.data.as_ref() == Some(&data) {
                return;
            }
            if self.data.is_none() {
                self.first_slots = data.controls.0.iter().map(|control| control.slot).collect();
            }
            if !self.data.as_ref().is_some_and(|old| old.has_same_copies(&data)) {
                copied = None;
            }
            let shown = data.open_row(row);
            self.open.set_label(&shown.label);
            self.open.icon = Some(shown.icon.into());
            self.open.is_insensitive = !shown.is_sensitive;
            self.open.set_class("asb-panel-where", shown.has_where_look);
            self.open.set_caption(&data.open_caption);
            self.open.description = Some(data.open_caption.clone()).filter(|caption| !caption.is_empty());
            self.open.set_off(is_pending, is_pending);
            for (line, slot) in self.actions.iter_mut().zip(PANEL_SLOTS) {
                let shown = data.action_row(slot, &self.first_slots);
                line.is_hidden = !shown.is_visible;
                if let Some((label, icon)) = shown.label {
                    line.set_label(label);
                    line.icon = Some(icon.into());
                }
                line.name = shown.accessible_name.map(Into::into).or(line.name.take());
                if let Some(caption) = &shown.caption {
                    line.set_caption(caption);
                }
                line.tooltip = shown.tooltip.map(Into::into);
                line.set_off(shown.is_off, is_pending);
                line.description = shown.description;
            }
            for (line, kind) in self.copies.iter_mut().zip(COPY_KINDS) {
                let shown = data.copy_row(kind.name, copied);
                line.set_caption(&shown.note);
                line.set_class("asb-panel-captioned", true);
                line.set_class("asb-copy-off", !shown.is_available);
                line.set_class("asb-copy-done", shown.is_copied);
                line.set_off(!shown.is_available || is_pending, is_pending);
                line.set_class("asb-action-pending", is_pending);
                line.icon = Some(if shown.is_copied { "object-select-symbolic" } else { "edit-copy-symbolic" }.into());
                line.description = Some(shown.description);
            }
            self.data = Some(data);
        }

        /// A session of the list: the one of the panel, or a pin
        fn listed(&self, identity: &Value, row: &Row) -> Row {
            match text(identity).strip_prefix("pin") {
                Some(index) => {
                    map(&json!({ "id": identity, "pinned": true, "pinIndex": index.parse::<i32>().unwrap() })).clone()
                }
                None => row.clone(),
            }
        }

        fn check(&self, step: &Value) {
            let (row, data) = (map(&step["row"]), self.data.as_ref().unwrap());
            assert_eq!(
                json!([data.title_line(), data.title_tooltip(row), data.title]),
                json!([step["title"], step["titleTip"], step["name"]])
            );
            assert_eq!(json!([data.background, data.error()]), json!([step["background"], step["shownError"]]));
            assert_eq!(json!(self.open.json()), step["open"], "{step}");
            for (line, slot) in self.actions.iter().zip(PANEL_SLOTS) {
                assert_eq!(json!(line.json()), step["actions"][slot], "{slot} {step}");
            }
            for (line, kind) in self.copies.iter().zip(COPY_KINDS) {
                let tip = data.copy_row(kind.name, None);
                let mut all = line.json();
                all.push(json!(kind.name == data.state.copy_kind));
                all.push(json!(tip.tip));
                all.push(json!(if tip.is_available { 1 } else { 2 }));
                assert_eq!(json!(all), step["copies"][kind.name], "{step}");
            }
            let drawer_tip = data.action_row("drawer", &self.first_slots).tooltip;
            assert_eq!(json!([data.mute_caption.is_empty(), data.has_drawer_offer(), drawer_tip]), step["tags"]);
            assert_eq!(json!([data.selected_time()]), step["time"], "{step}");
        }
    }

    #[test]
    fn the_row_panels_are_equal() {
        if !in_new_york("the_row_panels_are_equal") {
            return;
        }
        for steps in cases("panels") {
            let mut panel = Panel::default();
            for step in steps.as_array().unwrap() {
                panel.update(step);
                panel.check(step);
                let is_closed = is_on(&step["changed"]) && !panel.data.as_ref().unwrap().can_pick_time();
                assert_eq!(is_closed, is_on(&step["back"]), "{step}");
            }
        }
        assert!(cases("panels").len() * 3 > 700);
    }

    #[test]
    fn the_ends_of_the_time_list_are_equal() {
        if !in_new_york("the_ends_of_the_time_list_are_equal") {
            return;
        }
        for case in cases("ends") {
            let now_ms = case["now"].as_f64().unwrap();
            let ends = MUTE_CHOICES.map(|choice| time_end_text(case["slot"] == "drawer", choice.name, now_ms));
            assert_eq!(json!(ends), case["ends"], "{case}");
            assert_eq!(json!(time_end_wait_ms(now_ms)), case["wait"], "{case}");
        }
    }
}

/// Calls the check for each key with each group of modifiers.
fn each_key(table: &Value, check: impl Fn(gdk::Key, gdk::ModifierType, &str, &str)) {
    for (name, words) in map(table) {
        for (word, modifiers) in words.as_array().unwrap().iter().zip(cases("modifiers")) {
            let modifiers = gdk::ModifierType::from_bits_truncate(modifiers.as_u64().unwrap() as u32);
            check(gdk::Key::from_name(name).unwrap(), modifiers, text(word), &format!("{name} {modifiers:?}"));
        }
    }
}

#[test]
fn the_card_keys_are_equal() {
    let row = json!({ "id": "one", "state": "working", "canOpen": true, "pinned": false, "reference": "asb:1/0", "title": "One" });
    let controls = row_panel_controls(map(&row), 1_790_000_000_000.0);
    each_key(&DATA["cardKeys"], |key, modifiers, word, name| {
        let action = match card_key_slot(key, modifiers) {
            None => String::new(),
            Some("copy") => "copy taken".into(),
            Some(slot) => controls.get(slot).map_or("taken".into(), |control| format!("win.{} taken", control.name)),
        };
        assert_eq!(action, word, "{name}");
    });
}

#[test]
fn the_keys_on_a_card_are_equal() {
    for (focus, table) in map(&DATA["rowKeys"]) {
        let (place, has_open_panel) =
            focus.strip_suffix(" panel").map_or((focus.as_str(), false), |place| (place, true));
        let focus = RowFocus {
            has_choice: ["copy", "mute", "drawer"].contains(&place),
            is_on_action: !["card", "refused"].contains(&place),
            is_on_refused_card: place == "refused",
            has_open_panel,
        };
        each_key(table, |key, modifiers, word, name| {
            // The card is the one at place 50 of 100, with 10 cards in a column.
            let action = match row_key_action(key, modifiers, focus) {
                RowKey::Choice(step) => format!("choice {step} taken"),
                RowKey::Press => "press taken".into(),
                RowKey::Refuse => "refuse taken".into(),
                RowKey::Panel => "panel taken".into(),
                RowKey::Move(CardMove::First) => "move -50 taken".into(),
                RowKey::Move(CardMove::Last) => "move 49 taken".into(),
                RowKey::Move(CardMove::Rows(step)) => format!("move {step} taken"),
                RowKey::Move(CardMove::Columns(step)) => format!("move {} taken", step * 10),
                RowKey::Pass => String::new(),
            };
            assert_eq!(action, word, "{place} {has_open_panel} {name}");
        });
    }
}

#[test]
fn the_keys_in_the_panel_are_equal() {
    for (place, table) in map(&DATA["panelKeys"]) {
        let (shows_times, is_on_time_row) = (place.starts_with("times"), place.ends_with("mute"));
        each_key(table, |key, modifiers, word, name| {
            let action = match panel_key_action(key, modifiers, is_on_time_row, shows_times) {
                PanelKey::Time(step) => format!("time {step} taken"),
                PanelKey::Back => "back taken".into(),
                PanelKey::Move(is_forward) => format!("{} taken", if is_forward { "next" } else { "last" }),
                PanelKey::Pass => String::new(),
            };
            assert_eq!(action, word, "{place} {name}");
        });
    }
}

#[test]
fn the_requests_of_the_actions_are_equal() {
    const ACTIONS: [&str; 12] = [
        "mark-read",
        "mark-unread",
        "mute",
        "unmute",
        "pin",
        "unpin",
        "pin-up",
        "pin-down",
        "drawer-in",
        "drawer-out",
        "discard-result",
        "keep-result",
    ];
    for case in cases("requests") {
        let (identity, listed) = (text(&case["identity"]), rows(&case["rows"]));
        let inputs = ActionInputs {
            rows: &listed,
            mute_for: text(&case["muteFor"]),
            drawer_for: text(&case["drawerFor"]),
            is_idle: case["state"] == "idle",
        };
        let name = ACTIONS.into_iter().find(|name| case["name"] == *name).unwrap();
        let request = action_request(name, identity, &inputs)
            .map(|(action, body)| json!(["POST", thread_route(identity, action), body]));
        assert_eq!(json!(request.into_iter().collect::<Vec<_>>()), case["sent"], "{case}");
    }
    for case in cases("tokens") {
        assert_eq!(json!(activation_body(case[0].as_str(), case[1].as_str())), case[2], "{case}");
    }
}

#[test]
fn the_answers_of_the_actions_are_equal() {
    for case in cases("answers") {
        let list = |rows: &Value| map(&json!({ "threads": rows, "other": 1 })).clone();
        let (old, reply) = (list(&case["rows"]), map(&case["reply"]));
        let mut shown = ShownList::new(old.clone().into());
        let after = answered_list(&old, Some(&mut shown), text(&case["identity"]), reply, is_on(&case["takes"]));
        assert_eq!(after, list(&case["after"]), "{case}");
        assert_eq!(*shown.list, list(&case["shown"]), "{case}");
    }
}

/// Lists and answers after each other, with the number of their renders
#[test]
fn the_lists_that_render_the_cards_are_equal() {
    for case in cases("lists") {
        let (mut listed, mut shown) = (Rc::new(Row::new()), None);
        for step in case.as_array().unwrap() {
            // The answer of an action always renders the cards.
            let must_render = if let Some(threads) = step.get("threads") {
                listed = Rc::new(map(&json!({ "threads": threads })).clone());
                take_list(&mut shown, &listed)
            } else {
                let (identity, reply) = (text(&step["identity"]), map(&step["reply"]));
                listed = Rc::new(answered_list(&listed, shown.as_mut(), identity, reply, true));
                true
            };
            assert_eq!(json!(u8::from(must_render)), step["renders"], "{case}");
            assert_eq!(listed["threads"], step["after"], "{case}");
            assert_eq!(shown.as_ref().unwrap().list["threads"], step["shown"], "{case}");
        }
    }
}

#[test]
fn the_opens_and_the_drops_are_equal() {
    for case in cases("opens") {
        let (row, via) = (map(&case["row"]), ["cli", "rune"].into_iter().find(|via| case["via"] == *via));
        let sent = match open_way(row, via) {
            OpenWay::Chat => json!(["chat"]),
            OpenWay::Refused => json!(["refused"]),
            OpenWay::App(via) => {
                json!([["POST", thread_route(text(&row["id"]), "open"), activation_body(via, None)]])
            }
        };
        assert_eq!(sent, case["sent"], "{case}");
    }
    for case in cases("drops") {
        // The board started a drag of the pin `one`, and `two` is another pin.
        let source = dragged_pin(text(&case["value"])).filter(|source| *source == "one");
        let body = drop_body("two", case["y"].as_f64().unwrap(), case["height"].as_i64().unwrap() as i32);
        let sent: Vec<_> = source.map(|source| json!([source, "move-pin", body])).into_iter().collect();
        assert_eq!(json!(sent), case["sent"], "{case}");
    }
}
