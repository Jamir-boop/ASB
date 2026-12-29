//! The row panel, the actions of a session, the open of a session, and the toast against the baseline. The steps are the ones of
//! `tests/fixtures/make-board-window-scenes.py`.

use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use asb_board::board::panel_rows::{PanelRow, RowPanel};
use asb_board::board::window::SwitchboardWindow;
use asb_board::logic::cards::MORE_ID;
use asb_board::logic::cards::copy::COPY_KINDS;
use asb_board::logic::cards::panel::PANEL_SLOTS;
use asb_board::logic::cards::times::MUTE_CHOICES;
use asb_board::logic::py;
use asb_board::logic::row::{Row, RowRead};
use asb_board::ui::host::Card;
use gtk::glib::translate::IntoGlib;
use gtk::{gdk, graphene};
use serde_json::{Value, json};

use crate::card_scenes::{
    BUTTONS, button_of, cards, change_row, custom_theme, digest, id, long_timer, numbered_cards, open_board, say,
    scheme, take_cards, zoom_to,
};
use crate::comparison::{accessible_text, is_same_environment};
use crate::control_scenes::{clear_focus, focus, truth};
use crate::harness::{run_idle_work, settle, wait_until};
use crate::panels::with_pins;
use crate::window_scenes::{NOW, Scene, Settings, picture, quoted, tree};

/// The busy, disabled, and checked state
fn set_states(widget: &impl IsA<gtk::Widget>) -> String {
    use gtk::ffi::{GTK_ACCESSIBLE_STATE_BUSY, GTK_ACCESSIBLE_STATE_CHECKED, GTK_ACCESSIBLE_STATE_DISABLED};
    use gtk::glib::translate::{ToGlibPtr, from_glib_full};
    let is_set = |state, value: i32| {
        let widget = widget.upcast_ref::<gtk::Widget>().upcast_ref::<gtk::Accessible>();
        // The function gives the text of the real value when it is another one.
        #[allow(unsafe_code)]
        let other: Option<gtk::glib::GString> =
            unsafe { from_glib_full(gtk::ffi::gtk_test_accessible_check_state(widget.to_glib_none().0, state, value)) };
        other.is_none()
    };
    let states = [
        ("busy", GTK_ACCESSIBLE_STATE_BUSY, 2),
        ("disabled", GTK_ACCESSIBLE_STATE_DISABLED, 2),
        ("checked", GTK_ACCESSIBLE_STATE_CHECKED, 3),
    ];
    let values = states.into_iter().flat_map(|(name, state, count)| (1..count).map(move |value| (name, state, value)));
    let values = values.filter(|(_, state, value)| is_set(*state, *value));
    values.map(|(name, _, value)| format!("{name}={value}")).collect::<Vec<_>>().join(" ")
}

pub fn context_menu(window: &SwitchboardWindow) -> Option<gtk::Popover> {
    window.state().actions.context_menu.borrow().clone()
}

fn panel_buttons(panel: &RowPanel) -> Vec<(&'static str, &PanelRow)> {
    let first = [("open", &panel.open), ("cli", &panel.cli), ("messages", &panel.messages)];
    let actions = PANEL_SLOTS.into_iter().zip(&panel.actions);
    let copies = COPY_KINDS.iter().map(|kind| kind.name).zip(&panel.copies);
    let times = MUTE_CHOICES.iter().map(|choice| choice.name).zip(&panel.times);
    first.into_iter().chain(actions).chain(copies).chain([("back", &panel.times_back)]).chain(times).collect()
}

fn focused_rows(window: &SwitchboardWindow, panel: &RowPanel) -> String {
    let focus = focus(window);
    let rows = panel_buttons(panel).into_iter().filter(|(_, row)| focus.as_ref() == Some(row.button.upcast_ref()));
    rows.map(|(slot, _)| slot).collect::<Vec<_>>().join(" ")
}

/// The place of the panel, its rows, its widgets, and its picture
#[track_caller]
fn panel_lines(scene: &Scene, step: &str, name: &str) -> String {
    let window = scene.window();
    if let Some(popover) = context_menu(window) {
        // The pointer of the display can be over the panel.
        popover.set_can_target(false);
        wait_until(|| popover.is_mapped());
    }
    settle(window);
    let Some(popover) = context_menu(window) else { return format!("{name} no panel") };
    settle(&popover);
    let panel = RowPanel::of(&popover).unwrap();
    let (_, place) = popover.pointing_to();
    let row_line = |(slot, row): (&str, &PanelRow)| {
        let key = accessible_text(row.button.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_KEY_SHORTCUTS);
        let key = key.map(|key| format!(" shortcut={}", quoted(&key))).unwrap_or_default();
        format!("{slot}{} {}{key}", if row.button.is_mapped() { " shown" } else { "" }, set_states(&row.button))
    };
    let mut lines: Vec<_> = panel_buttons(&panel).into_iter().map(row_line).collect();
    lines.append(&mut tree(popover.upcast_ref()));
    let side = popover.position().into_glib();
    let (width, height) = (popover.width(), popover.height());
    let hashes = format!("{} {}", digest(scene, step, name, &lines), picture(popover.upcast_ref()));
    format!(
        "{name} at {},{} {side} size {width}x{height} focus {} {hashes}",
        place.x(),
        place.y(),
        focused_rows(window, &panel)
    )
}

#[track_caller]
fn take_panel(scene: &mut Scene, step: &str) {
    let lines = panel_lines(scene, step, "panel");
    say(scene, step, [lines]);
}

pub fn close_panel(window: &SwitchboardWindow) {
    if let Some(popover) = context_menu(window) {
        popover.popdown();
    }
    // The pointer of the display leaves the panel now, and not in a later step.
    gtk::prelude::WidgetExt::display(window).sync();
    settle(window);
    run_idle_work();
    clear_focus(window);
}

pub fn show_panel(window: &SwitchboardWindow, name: &str, place: Option<(f64, f64)>) -> gtk::Popover {
    window.show_context(&window.card_for(name).unwrap(), place, None);
    context_menu(window).unwrap()
}

/// The panel of each of these cards, one after the other
#[track_caller]
fn take_panels(scene: &mut Scene, step: &str, names: &[impl AsRef<str>]) {
    let mut lines = Vec::new();
    for name in names.iter().map(AsRef::as_ref) {
        show_panel(scene.window(), name, None);
        lines.push(panel_lines(scene, step, name));
        close_panel(scene.window());
    }
    say(scene, step, lines);
}

fn panel_board(name: &str, rows: &[Value], size: (i32, i32)) -> Scene {
    let mut scene = open_board(name, rows, 1, size);
    scene.step("start");
    scene
}

/// The requests and the closed panel. The cards have their own scenes: the pointer of the display can stay on a card when a panel closes.
fn end(mut scene: Scene) {
    wait_until(|| scene.is_idle());
    let mut lines = scene.requests();
    lines.push(format!("closed {}", truth(context_menu(scene.window()).is_none())));
    say(&mut scene, "end", lines);
    scene.close();
}

fn row_ids(window: &SwitchboardWindow) -> Vec<String> {
    window.visible_rows().iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect()
}

/// A row under the pointer, a pressed row, and a row with the key focus
#[track_caller]
fn take_row_states(scene: &mut Scene, step: &str) {
    let window = scene.window().clone();
    let panel = RowPanel::of(&show_panel(&window, "a pin", None)).unwrap();
    let row = &panel.copy("name").button;
    let mut lines = vec![panel_lines(scene, step, "rest")];
    for (name, flag) in [("hover", gtk::StateFlags::PRELIGHT), ("press", gtk::StateFlags::ACTIVE)] {
        row.set_state_flags(flag, false);
        lines.push(panel_lines(scene, step, name));
        row.unset_state_flags(flag);
    }
    gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
    panel.action("pin").button.grab_focus();
    lines.push(panel_lines(scene, step, "key focus"));
    gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
    close_panel(&window);
    let pictures: HashSet<_> = lines.iter().map(|line| line.rsplit(' ').next().unwrap()).collect();
    assert_eq!(pictures.len(), lines.len(), "each state has its own look");
    say(scene, step, lines);
}

const FEW: [&str; 11] = [
    "a working task",
    "a limit",
    "a permission in the drawer",
    "a mute with an end",
    "a pin",
    "an unread remote session",
    "a CLI session",
    "a choice",
    "background work",
    "a long title",
    "no reference",
];

fn cards_out_of_the_drawer() -> Vec<Value> {
    let mut rows = cards();
    rows.iter_mut().for_each(|row| row["drawer"] = json!(false));
    rows
}

pub fn the_row_panel_of_each_kind_of_card_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = panel_board("the row panel of each kind of card", &cards(), (1000, 800));
    let window = scene.window().clone();
    window.pages().background_counts_setting.set_active(true);
    take_panels(&mut scene, "the board", &row_ids(&window));
    window.change_copy_kind("name");
    window.change_mute_for("always", false);
    window.change_mute_for("1d", true);
    take_panels(&mut scene, "other choices", &row_ids(&window));
    window.widgets().drawer_only.set_active(true);
    settle(&window);
    take_panels(&mut scene, "the drawer", &row_ids(&window));
    window.widgets().drawer_only.set_active(false);
    window.state().filters.filter.borrow_mut().archived = true;
    window.filter_changed();
    settle(&window);
    take_panels(&mut scene, "archived", &["an archived row"]);
    end(scene);
}

pub fn the_row_panel_in_each_zoom_and_color_scheme_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let name = "the row panel in each zoom and color scheme";
    let mut rows = cards_out_of_the_drawer();
    rows.retain(|row| FEW.contains(&id(row)));
    let mut scene = panel_board(name, &rows, (1000, 800));
    let window = scene.window().clone();
    for zoom in [80, 200, 100] {
        zoom_to(&scene, zoom);
        settle(&window);
        wait_until(|| scene.is_idle());
        settle(&window);
        take_panels(&mut scene, &format!("zoom {zoom}"), &FEW);
    }
    scheme(&scene, adw::ColorScheme::ForceLight);
    settle(&window);
    take_panels(&mut scene, "light", &FEW);
    scheme(&scene, adw::ColorScheme::ForceDark);
    custom_theme(&window);
    settle(&window);
    take_panels(&mut scene, "custom colors", &FEW);
    take_row_states(&mut scene, "the rows in custom colors");
    window.reset_theme();
    settle(&window);
    take_row_states(&mut scene, "the rows in the colors of GNOME");
    // A zoom change fits an open panel again.
    show_panel(&window, "a mute with an end", None);
    for zoom in [125, 80, 100] {
        zoom_to(&scene, zoom);
        take_panel(&mut scene, &format!("open panel, zoom {zoom}"));
    }
    close_panel(&window);
    end(scene);
}

pub fn the_place_of_the_row_panel_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let rows: Vec<_> = cards().into_iter().filter(|row| row["drawer"] != json!(true)).collect();
    let mut scene = panel_board("the place of the row panel", &rows, (1000, 800));
    let window = scene.window().clone();
    for (width, height) in [(1000, 800), (420, 500), (300, 420)] {
        window.set_default_size(width, height);
        wait_until(|| window.width() == width && window.height() == height);
        settle(&window);
        wait_until(|| scene.is_idle());
        settle(&window);
        // The columns that are not in the view get their cards at different times.
        let ids: Vec<Vec<String>> = {
            let parts = window.state().cards.column_parts.borrow();
            let ids = parts.iter().map(|part| part.iter().map(|row| row.text("id").to_owned()).collect());
            ids.filter(|ids: &Vec<_>| !ids.is_empty()).collect()
        };
        let (first, last) = (&ids[0], &ids[ids.len() - 1]);
        let corners =
            [&first[0], &first[first.len() - 1], &last[0], &last[last.len() - 1], &ids[ids.len() / 2][first.len() / 2]];
        let mut names: Vec<&str> = Vec::new();
        for name in corners {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        for name in names {
            let card = window.card_for(name).unwrap();
            settle(&window);
            let end = (card.width(), card.height());
            let places = [
                (None, "None None".to_owned()),
                (Some((0.0, 0.0)), "0 0".into()),
                (Some((end.0.into(), end.1.into())), format!("{} {}", end.0, end.1)),
                (Some((30.4, 20.6)), "30.4 20.6".into()),
            ];
            let mut lines = Vec::new();
            for (place, words) in places {
                window.show_context(&card, place, None);
                lines.push(panel_lines(&scene, &format!("{width}x{height}"), &format!("{name} {words}")));
                close_panel(&window);
            }
            say(&mut scene, &format!("{width}x{height} {name}"), lines);
        }
    }
    end(scene);
}

pub fn the_time_list_of_the_row_panel_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = panel_board("the time list of the row panel", &cards_out_of_the_drawer(), (700, 900));
    let window = scene.window().clone();
    let slot = |is_drawer: bool| if is_drawer { "drawer" } else { "mute" };
    for name in ["an unread result", "a failed task"] {
        for above in ["None", "above"] {
            let card = window.card_for(name).unwrap();
            // A point near the bottom of the window opens the panel above it.
            let point = window.compute_point(&card, &graphene::Point::new(200.0, 870.0)).unwrap();
            let place = (above == "above").then(|| (point.x().into(), point.y().into()));
            let panel = show_panel(&window, name, place);
            take_panel(&mut scene, &format!("{name}, {above}: open"));
            for is_drawer in [false, true, false] {
                window.show_mute_times(&panel, Some(is_drawer));
                take_panel(&mut scene, &format!("{name}, {above}: the times of {}", slot(is_drawer)));
                window.show_mute_times(&panel, None);
                take_panel(&mut scene, &format!("{name}, {above}: back from {}", slot(is_drawer)));
            }
            for choice in ["1h", "always"] {
                window.change_mute_for(choice, false);
                window.change_mute_for(choice, true);
                window.show_mute_times(&panel, Some(true));
                take_panel(&mut scene, &format!("{name}, {above}: the time {choice}"));
                window.show_mute_times(&panel, None);
            }
            window.change_mute_for("30m", false);
            close_panel(&window);
        }
    }
    // A mute that comes while the list is open closes the list.
    let panel = show_panel(&window, "a read result", None);
    settle(&window);
    window.show_mute_times(&panel, Some(false));
    let mut rows = cards_out_of_the_drawer();
    change_row(&mut rows, "a read result", json!({ "muted": true }));
    scene.say_dashboard(json!({ "threads": rows }), None);
    scene.read();
    wait_until(|| scene.is_idle());
    take_panel(&mut scene, "a mute with an open list");
    for is_drawer in [false, true] {
        window.show_mute_times(&panel, Some(is_drawer));
        take_panel(&mut scene, &format!("no list for {}", slot(is_drawer)));
    }
    close_panel(&window);
    end(scene);
}

pub fn the_changes_of_an_open_row_panel_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut rows = cards_out_of_the_drawer();
    let mut scene = panel_board("the changes of an open row panel", &rows, (1000, 800));
    let window = scene.window().clone();
    let (state, set_clipboard) = (window.state(), window.state().copy.set_clipboard.get());
    state.copy.feedback_ms.set(1_000_000);
    let change = |scene: &mut Scene, name: &str| {
        window.sync_row_panel();
        take_panel(scene, name);
    };
    let read = |scene: &Scene, rows: &[Value]| {
        scene.say_dashboard(json!({ "threads": rows }), None);
        scene.read();
        wait_until(|| scene.is_idle());
    };
    let popover = show_panel(&window, "a pin", None);
    let panel = RowPanel::of(&popover).unwrap();
    for kind in COPY_KINDS {
        panel.copy(kind.name).button.emit_clicked();
        change(&mut scene, &format!("a copy of the {}", kind.name));
    }
    window.clear_copy_feedback(&popover);
    change(&mut scene, "the end of the check");
    state.copy.set_clipboard.set(|_, _| Err("the clipboard is away".into()));
    for kind in COPY_KINDS {
        panel.copy(kind.name).button.emit_clicked();
        change(&mut scene, &format!("no copy of the {}", kind.name));
    }
    state.copy.set_clipboard.set(set_clipboard);
    panel.copy("name").button.emit_clicked();
    change(&mut scene, "a copy after an error");
    let mut change_card = |scene: &mut Scene, name: &str, card: &str, fields: Value| {
        change_row(&mut rows, card, fields);
        read(scene, &rows);
        change(scene, name);
    };
    change_card(&mut scene, "a new title ends the check", "a pin", json!({ "title": "Another title" }));
    let (errors, running) = (&state.actions.errors, &state.actions.running);
    errors.borrow_mut().insert("a pin".into(), "Could not change this session. Try it again.".into());
    change(&mut scene, "an error of an action");
    running.borrow_mut().insert("a pin".into());
    change(&mut scene, "a running request");
    let question =
        json!({ "unread": true, "pending": true, "state": "waiting", "questionAttention": true, "reference": null });
    change_card(&mut scene, "a change during the request", "a pin", question);
    running.borrow_mut().clear();
    change(&mut scene, "the end of the request");
    // A row that gets insensitive loses the focus, and the panel closes with it.
    panel.messages.button.grab_focus();
    state.opening.sessions.borrow_mut().insert("a pin".into());
    change(&mut scene, "it opens");
    state.opening.sessions.borrow_mut().clear();
    errors.borrow_mut().remove("a pin");
    change(&mut scene, "it has opened");
    window.change_copy_kind("name");
    change(&mut scene, "another copy choice");
    window.change_mute_for("8h", false);
    change(&mut scene, "another time");
    let idle =
        json!({ "muted": false, "state": "working", "questionAttention": false, "unread": false, "pending": false });
    let choice = json!({ "canOpen": true, "provider": "opencode", "openChoice": true, "opensInRune": true });
    for (name, card, fields) in [
        ("a mute", "a pin", json!({ "muted": true, "mutedUntilMs": NOW + 125 * 60_000 })),
        ("the only pin", "an unread pin", json!({ "pinned": false })),
        ("the first pin", "a permission", json!({ "pinned": true, "pinIndex": 7 })),
        ("no pin", "a pin", json!({ "pinned": false })),
        ("a pin again", "a pin", json!({ "pinned": true })),
        ("it works", "a pin", idle),
        ("a result", "a pin", json!({ "state": "idle", "unread": true, "pending": true, "alert": true })),
        ("it goes in the drawer", "a pin", json!({ "discardResult": true })),
        ("it cannot open", "a pin", json!({ "canOpen": false, "provider": "pi" })),
        ("a choice", "a pin", choice),
        ("no choice", "a pin", json!({ "openChoice": false })),
    ] {
        change_card(&mut scene, name, card, fields);
    }
    rows.retain(|row| id(row) != "a pin");
    read(&scene, &rows);
    change(&mut scene, "the session is gone");
    end(scene);
}

pub fn the_keys_of_the_row_panel_are_equal() {
    use gdk::Key;
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = panel_board("the keys of the row panel", &cards_out_of_the_drawer(), (700, 900));
    let window = scene.window().clone();
    let none = gdk::ModifierType::empty();
    let (shift, control, alt) =
        (gdk::ModifierType::SHIFT_MASK, gdk::ModifierType::CONTROL_MASK, gdk::ModifierType::ALT_MASK);
    let popover = show_panel(&window, "a failed task", None);
    let panel = RowPanel::of(&popover).unwrap();
    let press = |scene: &mut Scene, name: &str, modifiers: gdk::ModifierType| {
        let key = match name {
            "back Tab" => Key::ISO_Left_Tab,
            name => Key::from_name(name).unwrap(),
        };
        let is_taken = window.panel_key(&popover, key, modifiers);
        let layout = window.state().layout.borrow().clone();
        let page = panel.pages.visible_child_name().unwrap();
        let line = format!(
            "{} {} {page} {} {}",
            truth(is_taken),
            focused_rows(&window, &panel),
            layout.mute_for,
            layout.drawer_for
        );
        say(scene, &format!("key {name} {}", modifiers.bits()), [line]);
    };
    settle(&window);
    press(&mut scene, "Up", none);
    for _ in 0..9 {
        press(&mut scene, "Down", none);
    }
    press(&mut scene, "Tab", shift);
    press(&mut scene, "back Tab", shift);
    press(&mut scene, "Tab", none);
    press(&mut scene, "Down", control);
    for slot in ["mute", "drawer"] {
        panel.action(slot).button.grab_focus();
        for name in ["Right", "Right", "Left"] {
            press(&mut scene, name, none);
        }
        press(&mut scene, "Left", alt);
    }
    press(&mut scene, "Escape", none);
    window.show_mute_times(&popover, Some(true));
    for name in ["Down", "Down", "Tab", "Up", "a", "Right"] {
        press(&mut scene, name, none);
    }
    press(&mut scene, "Escape", control);
    press(&mut scene, "Escape", none);
    take_panel(&mut scene, "the panel at the end");
    close_panel(&window);
    gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
    end(scene);
}

fn sorted_errors(window: &SwitchboardWindow) -> String {
    let errors = window.state().actions.errors.borrow();
    let mut errors: Vec<_> =
        errors.iter().map(|(id, error)| format!("({}, {})", py::repr_text(id), py::repr_text(error))).collect();
    errors.sort();
    format!("[{}]", errors.join(", "))
}

/// `quote(text, safe="")` for the names of the sessions here
fn quote(text: &str) -> String {
    text.replace(' ', "%20")
}

fn shown_card(window: &SwitchboardWindow, name: &str) -> Option<Rc<Card>> {
    window.state().cards.focus_widgets.borrow().get(name).and_then(Card::of)
}

/// The session in the list of the board and on its card, and all pins
fn session_state(window: &SwitchboardWindow, name: &str, renders: u64) -> String {
    let values = |row: &Row| {
        let keys = ["unread", "pending", "muted", "drawer", "discardResult", "pinned"];
        format!("{} {}", py::repr_text(row.text("title")), keys.map(|key| truth(row.truthy(key))).join(" "))
    };
    let list = window.state().refresh.dashboard.borrow().clone().unwrap();
    let rows: Vec<_> = list["threads"].as_array().unwrap().iter().filter_map(Value::as_object).collect();
    let pins = rows.iter().filter(|row| row.truthy("pinned"));
    let pins: Vec<_> = pins.map(|row| format!("{} {}", row.text("id"), row["pinIndex"])).collect();
    let card = shown_card(window, name);
    format!(
        "list {} card {} check {} pins {} renders {renders}",
        values(rows.iter().find(|row| row.text("id") == name).unwrap()),
        card.as_ref().map_or("None".into(), |card| values(&card.row.borrow())),
        truth(card.is_some_and(|card| card.read_timer.is_set())),
        pins.join(", ")
    )
}

pub fn the_actions_of_the_cards_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut rows = cards_out_of_the_drawer();
    rows.truncate(20);
    let mut scene = panel_board("the actions of the cards", &rows, (1000, 800));
    let window = scene.window().clone();
    let state = window.state();
    state.copy.feedback_ms.set(1_000_000);
    // `None` for the answer: the session as in the next list, with another title
    let act = |scene: &mut Scene, rows: &[Value], action: (&'static str, &str), focused: &str, reply: Option<Value>| {
        let (name, card) = action;
        let reply = reply.unwrap_or_else(|| {
            let mut thread = rows.iter().find(|row| id(row) == card).unwrap().clone();
            // The next list has the title without the mark, so the row of the answer shows only until then.
            thread["title"] = json!(format!("{}!", thread["title"].as_str().unwrap()));
            json!({ "changed": true, "marked": true, "thread": thread })
        });
        let route = if name.starts_with("pin-") { "move-pin" } else { name };
        let status = if reply.get("error").is_some() { 500 } else { 200 };
        scene.engine().say_with(&format!("/api/threads/{}/{route}", quote(card)), status, &reply, None);
        scene.say_dashboard(json!({ "threads": rows }), None);
        if !focused.is_empty() {
            let widget = window.card_for(card).unwrap();
            window.ensure_card_controls(&widget);
            gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
            button_of(&widget, focused).unwrap().grab_focus();
        }
        let renders = state.cards.renders.get();
        let session = || session_state(&window, card, state.cards.renders.get() - renders);
        window.row_action(name, card);
        let running: Vec<_> = state.actions.running.borrow().iter().map(|id| py::repr_text(id)).collect();
        wait_until(|| state.actions.running.borrow().is_empty());
        let answered = session();
        if let Some(card) = shown_card(&window, card).filter(|card| card.read_timer.is_set()) {
            card.read_timer.set(long_timer());
        }
        wait_until(|| scene.is_idle());
        settle(&window);
        run_idle_work();
        let place = state.actions.read_place.borrow().clone();
        let place = place.map_or("None".into(), |(id, place)| format!("({}, {place})", py::repr_text(&id)));
        let focus = focus(&window);
        let is_focused = |widget: &gtk::Widget, name: &&str| button_of(widget, name).map(Cast::upcast) == focus;
        let button = window
            .focus_key()
            .and_then(|key| window.card_for(&key))
            .and_then(|card| BUTTONS.into_iter().find(|name| focus.is_some() && is_focused(&card, name)));
        let lines = [
            format!("running [{}] errors {} place {place}", running.join(", "), sorted_errors(&window)),
            format!("answer: {answered}"),
            format!("next list: {}", session()),
            format!("focus {} {}", window.focus_key().unwrap_or("None".into()), button.unwrap_or("None")),
        ];
        say(scene, &format!("{name} {card}: state"), lines);
        clear_focus(&window);
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
        take_cards(scene, &format!("{name} {card}"), None);
    };
    let is_read = json!({ "unread": false, "pending": false });
    change_row(&mut rows, "an unread result", is_read.clone());
    act(&mut scene, &rows, ("mark-read", "an unread result"), "read", None);
    change_row(&mut rows, "a read result", json!({ "unread": true, "pending": true, "manualUnread": true }));
    act(&mut scene, &rows, ("mark-unread", "a read result"), "", None);
    // Only `marked` counts for this action.
    act(&mut scene, &rows, ("mark-unread", "a stopped task"), "", Some(json!({ "changed": true })));
    // Each next list has the order of the answer too.
    let reply = with_pins(&mut rows, &["an unread pin", "a pin", "a stopped task"]);
    act(&mut scene, &rows, ("pin", "a stopped task"), "pin", Some(reply));
    let reply = with_pins(&mut rows, &["an unread pin", "a stopped task", "a pin"]);
    act(&mut scene, &rows, ("pin-up", "a stopped task"), "", Some(reply));
    let reply = with_pins(&mut rows, &["a stopped task", "an unread pin", "a pin"]);
    act(&mut scene, &rows, ("pin-down", "an unread pin"), "pin", Some(reply));
    let error = json!({ "error": "The pin does not change." });
    act(&mut scene, &rows, ("unpin", "a pin"), "pin", Some(error));
    let reply = with_pins(&mut rows, &["a stopped task", "an unread pin"]);
    act(&mut scene, &rows, ("unpin", "a pin"), "pin", Some(reply));
    for (choice, drawer_choice) in [("30m", "8h"), ("always", "always")] {
        window.change_mute_for(choice, false);
        window.change_mute_for(drawer_choice, true);
        for (name, card, focused, fields) in [
            ("mute", "a working task", "mute", json!({ "muted": true })),
            ("drawer-in", "a failed task", "drawer", json!({ "drawer": true })),
            ("drawer-out", "a failed task", "", json!({ "drawer": false })),
            ("unmute", "a working task", "", json!({ "muted": false })),
        ] {
            change_row(&mut rows, card, fields);
            act(&mut scene, &rows, (name, card), focused, None);
        }
    }
    for (name, card, is_armed) in [
        ("discard-result", "a limit that is over", true),
        ("discard-result", "a working task", true),
        ("keep-result", "a working task", false),
    ] {
        change_row(&mut rows, card, json!({ "discardResult": is_armed }));
        act(&mut scene, &rows, (name, card), "", None);
    }
    // The card leaves the board with the answer.
    state.filters.filter.borrow_mut().pending_only = true;
    window.filter_changed();
    change_row(&mut rows, "a failed task", is_read);
    act(&mut scene, &rows, ("mark-read", "a failed task"), "read", None);
    let shown: Vec<_> = state.cards.focus_widgets.borrow().values().cloned().collect();
    for card in &shown {
        let data = Card::of(card).unwrap();
        data.copy_timer.stop();
        data.mute_done.take();
        window.clear_read_feedback(card);
    }
    scene.step("end");
    scene.close();
}

pub fn the_open_of_the_cards_and_the_toast_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let rows: Vec<_> = cards().into_iter().filter(|row| row["drawer"] != json!(true)).collect();
    let mut scene = panel_board("the open of the cards and the toast", &rows, (700, 700));
    let window = scene.window().clone();
    let state = window.state();
    for name in ["a CLI session", "Rune", "a read result", "odd letters"] {
        for via in [None, Some("cli")] {
            let (status, reply) = if via.is_some() {
                (200, json!({ "opened": true }))
            } else {
                (500, json!({ "error": "Could not open the session." }))
            };
            scene.engine().say_with(&format!("/api/threads/{}/open", quote(name)), status, &reply, None);
            let card = window.card_for(name).unwrap();
            window.open_row(&card, via);
            let title = title_of(&card);
            let busy = set_states(&card);
            wait_until(|| state.opening.sessions.borrow().is_empty());
            let via = via.unwrap_or("None");
            take_cards(&mut scene, &format!("open {name} {via}"), Some(name));
            let after = set_states(&window.card_for(name).unwrap());
            let line = format!("{} {busy} {after} errors {}", py::repr_text(&title), sorted_errors(&window));
            say(&mut scene, &format!("open {name} {via}: state"), [line]);
        }
    }
    let toast = || state.opening.no_open_toast.borrow().clone();
    for width in [700, 420, 300] {
        window.set_default_size(width, 700);
        wait_until(|| window.width() == width);
        for name in ["a remote session", "a view-only CLI session", "no state", "nothing"] {
            let widget = window.card_for(name).unwrap();
            let card = Card::of(&widget).unwrap();
            let mut row = (**card.row.borrow()).clone();
            row.insert("canOpen".into(), json!(false));
            card.row.replace(row.into());
            window.open_row(&widget, None);
            settle(&window);
            let (_, session) = toast().unwrap();
            let overlay: &gtk::Widget = window.widgets().toast_overlay.upcast_ref();
            let widgets = digest(&scene, &format!("toast {width}"), name, &tree(overlay));
            let line = format!("{session} {widgets} {}", picture(overlay));
            say(&mut scene, &format!("toast {name}, width {width}"), [line]);
            for identity in [Some(name), Some("a read result"), None] {
                let is_done = window.dismiss_no_open_toast(identity);
                say(&mut scene, "dismiss", [format!("{} {}", truth(is_done), truth(toast().is_none()))]);
            }
        }
    }
    window.open_row(&window.card_for("a remote session").unwrap(), None);
    toast().unwrap().0.emit_by_name::<()>("button-clicked", &[]);
    let popover = show_panel(&window, "a long title", None);
    RowPanel::of(&popover).unwrap().messages.button.emit_clicked();
    run_idle_work();
    let calls = scene.activity.0.borrow().clone();
    say(
        &mut scene,
        "messages",
        calls.iter().filter_map(|call| call.strip_prefix("show ")).map(str::to_owned).collect::<Vec<_>>(),
    );
    window.dismiss_no_open_toast(None);
    clear_focus(&window);
    scene.step("end");
    scene.close();
}

pub fn title_of(card: &gtk::Widget) -> String {
    use asb_board::ui::titles::{CardTitle, CompactTitle};
    let title = Card::of(card).unwrap().parts.borrow().title.clone().unwrap();
    match title.downcast::<CardTitle>() {
        Ok(title) => title.label(),
        Err(title) => title.downcast::<CompactTitle>().unwrap().label(),
    }
}

pub fn show_all_in_a_narrow_window_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_board("Show all in a narrow window", &numbered_cards(130), 1, (420, 500));
    let window = scene.window().clone();
    let place = window.widgets().scroll.hadjustment();
    for has_focus in [true, false] {
        window.state().filters.shows_all_cards.set(false);
        window.filter_changed();
        wait_until(|| scene.is_idle());
        let more = window.card_for(MORE_ID).unwrap();
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, has_focus);
        if has_focus {
            more.grab_focus();
        } else {
            clear_focus(&window);
            window.cancel_scroll();
            place.set_value(300.0);
        }
        settle(&window);
        window.open_row(&more, None);
        wait_until(|| scene.is_idle());
        settle(&window);
        run_idle_work();
        settle(&window);
        window.cancel_scroll();
        let focus = window.focus_key().unwrap_or("None".into());
        let count = window.state().cards.row_order.borrow().len();
        say(&mut scene, &format!("all, focus {}", truth(has_focus)), [format!("{focus} {:.4} {count}", place.value())]);
        clear_focus(&window);
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
    }
    scene.step("end");
    scene.close();
}
