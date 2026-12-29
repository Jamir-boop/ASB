//! The cards and their columns against the baseline: the content, the hover, the corner buttons, the tooltips, and the order in which the columns
//! fill. The steps are the ones of `tests/fixtures/make-board-window-scenes.py`, and its file also has the sessions.
//! `ASB_SCENE_TREES=<folder>` writes the widgets of each card, here and in that program.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use asb_board::board::render::RenderOptions;
use asb_board::board::window::SwitchboardWindow;
use asb_board::logic::cards::MORE_ID;
use asb_board::logic::py;
use asb_board::logic::row::{Row, RowRead};
use asb_board::logic::tooltip::tooltip_model;
use asb_board::ui::helpers::rgba;
use asb_board::ui::host::Card;
use gtk::glib;
use serde_json::{Value, json};

use crate::comparison::{is_same_environment, short_hash};
use crate::control_scenes::{clear_focus, plain_error, rest_badge, truth};
use crate::harness::{run_idle_work, settle, wait_until};
use crate::window_scenes::{CUSTOM, NOW, SCENES, Scene, Settings, dashboard, picture, tree};

const LIST_TIME: u64 = 1_790_000_000_000;
/// These cards are taller than the others, because they have letters of another font.
const TALLER: [&str; 3] = ["odd letters", "a long title", "a permission in the drawer"];

pub fn cards() -> Vec<Value> {
    SCENES["cards"].as_array().unwrap().clone()
}

fn a_card(name: &str, updated_at: u64) -> Value {
    json!({
        "id": name, "provider": "codex", "providerLabel": "Codex", "title": format!("The card with {name}"), "cwd": "/example/field-notes",
        "projectName": "field-notes", "state": "idle", "canOpen": true, "reference": format!("asb:1/0123456789abcdef/codex/{name}"),
        "updatedAtMs": updated_at,
    })
}

pub fn numbered_cards(count: u64) -> Vec<Value> {
    (0..count).map(|index| a_card(&format!("s{index}"), LIST_TIME - index * 60_000)).collect()
}

pub fn id(row: &Value) -> &str {
    row["id"].as_str().unwrap()
}

pub fn digest(scene: &Scene, step: &str, name: &str, lines: &[String]) -> String {
    // A card can get a number for one frame of a new layout. The hidden label then keeps an empty name.
    let without_name = |line: &String| match line.contains("asb-number ") {
        true => line.replace(" visible=0 label=\"\"", " visible=0"),
        false => line.clone(),
    };
    let text = lines.iter().map(without_name).collect::<Vec<_>>().join("\n");
    if let Some(folder) = std::env::var_os("ASB_SCENE_TREES") {
        let name = format!("{} {step} {name}", scene.name);
        let words: Vec<_> = name.split(|letter: char| !letter.is_ascii_alphanumeric() && letter != '.').collect();
        let words: Vec<_> = words.into_iter().filter(|word| !word.is_empty()).collect();
        std::fs::write(PathBuf::from(folder).join(words.join("-")), &text).unwrap();
    }
    short_hash(text.as_bytes())
}

/// A line for each card on the board, or only for one
#[track_caller]
pub fn take_cards(scene: &mut Scene, name: &str, only: Option<&str>) {
    let window = scene.window().clone();
    let count = || window.state().cards.focus_widgets.borrow().iter().count();
    // A column can get its cards late.
    let mut known = None;
    while known != Some(count()) {
        wait_until(|| scene.is_idle());
        known = Some(count());
        settle(&window);
        wait_until(|| scene.is_idle());
    }
    window.state().refresh.timer.stop();
    let mut lines = scene.requests();
    for (number, column) in window.state().cards.list_columns.borrow().iter().enumerate() {
        let place = if column.parent().is_some() { "shown" } else { "hidden" };
        let ids: Vec<_> = column.cards().iter().map(|card| Card::of(card).unwrap().focus_key.clone()).collect();
        lines.push(format!("column {number} {place} {} {}", column.width(), ids.join(" | ")));
    }
    let shown: Vec<_> =
        window.state().cards.focus_widgets.borrow().iter().map(|(id, card)| (id.clone(), card.clone())).collect();
    for (identity, card) in shown {
        if only.is_none_or(|only| only == identity) {
            let widgets = digest(scene, name, &identity, &tree(&card));
            lines.push(format!("card {identity} {widgets} {}", picture(&card)));
        }
    }
    let pages = window.pages();
    let texts = [&pages.layout_error, &pages.unread_setting_error, &pages.quit_engine_error];
    lines.push(format!("texts {}", texts.map(|text| py::repr_text(&text.label())).join(" ")));
    if only.is_none() {
        // A card that gets the focus scrolls into the view, and the time then decides how much of the scrollbar shows.
        lines.push(format!("picture {}", picture(window.upcast_ref())));
    }
    scene.steps.push((name.into(), lines));
}

fn take(scene: &mut Scene, name: &str) {
    take_cards(scene, name, None);
}

pub fn say(scene: &mut Scene, name: &str, lines: impl IntoIterator<Item = String>) {
    scene.steps.push((name.into(), lines.into_iter().collect()));
}

pub fn open_board(name: &str, rows: &[Value], view: u32, (width, height): (i32, i32)) -> Scene {
    let mut scene = Scene::new(name);
    scene.say_dashboard(json!({ "threads": rows }), None);
    scene.open();
    let window = scene.window().clone();
    // The pointer of the display can be over a card.
    window.set_can_target(false);
    window.set_default_size(width, height);
    let has_cards = || !window.state().cards.row_order.borrow().is_empty();
    wait_until(|| window.width() == width && has_cards() && scene.is_idle());
    settle(&window);
    window.pages().view_filter.set_selected(view);
    scene
}

pub fn zoom_to(scene: &Scene, zoom: i32) {
    scene.window().set_board_zoom(zoom);
    rest_badge(scene.window());
}

pub fn scheme(scene: &Scene, scheme: adw::ColorScheme) {
    adw::StyleManager::default().set_color_scheme(scheme);
    wait_until(|| scene.engine().requests().iter().any(|line| line.contains("/api/palette")));
}

pub fn custom_theme(window: &SwitchboardWindow) {
    window.pages().theme_mode.set_selected(1);
    for (picker, color) in window.pages().color_buttons.iter().zip(CUSTOM) {
        picker.set_rgba(&rgba(color));
    }
    window.apply_theme();
}

pub fn the_content_of_the_cards_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    for view in [0, 1] {
        let mut scene = open_board(&format!("the content of the cards, view {view}"), &cards(), view, (1000, 800));
        let window = scene.window().clone();
        let pages = window.pages();
        take(&mut scene, "start");
        for zoom in [80, 125, 200, 100] {
            zoom_to(&scene, zoom);
            take(&mut scene, &format!("zoom {zoom}"));
        }
        for width in [160, 200, 330, 240] {
            pages.width_control.set_value(width.into());
            take(&mut scene, &format!("width {width}"));
        }
        pages.background_counts_setting.set_active(true);
        take(&mut scene, "background counts");
        zoom_to(&scene, 125);
        take(&mut scene, "background counts, zoom 125");
        zoom_to(&scene, 100);
        pages.background_counts_setting.set_active(false);
        take(&mut scene, "no background counts");
        scheme(&scene, adw::ColorScheme::ForceLight);
        take(&mut scene, "light");
        scheme(&scene, adw::ColorScheme::ForceDark);
        custom_theme(&window);
        take(&mut scene, "custom colors");
        window.reset_theme();
        window.widgets().drawer_only.set_active(true);
        take(&mut scene, "the drawer");
        window.widgets().drawer_only.set_active(false);
        window.set_drawer_peek(true);
        take(&mut scene, "a peek into the drawer");
        window.set_drawer_peek(false);
        window.state().filters.filter.borrow_mut().archived = true;
        window.filter_changed();
        take(&mut scene, "archived");
        scene.close();
    }
}

pub const BUTTONS: [&str; 5] = ["copy", "mute", "drawer", "read", "pin"];

pub fn button_of(card: &gtk::Widget, name: &str) -> Option<gtk::Button> {
    let parts = Card::of(card).unwrap().parts.borrow().clone();
    match name {
        "copy" => parts.copy_button,
        "mute" => parts.mute_button,
        "drawer" => parts.drawer_button,
        "read" => parts.read_button,
        _ => parts.pin_button,
    }
}

/// The hover of each card with each tag open, and then the key focus on the card and on its buttons
fn hover_scene(scene: &mut Scene, names: &[&str], tags: &[&str]) {
    let window = scene.window().clone();
    for name in names {
        let card = window.card_for(name).unwrap();
        let _ = window.set_row_hover(&card, true);
        take_cards(scene, &format!("hover {name}"), Some(name));
        for part in &tags[..3] {
            if let Some(button) = button_of(&card, part).filter(|button| button.get_visible()) {
                window.show_copy_tag(&button, true);
                take_cards(scene, &format!("hover {name}, {part}"), Some(name));
                window.show_copy_tag(&button, false);
            }
        }
        let _ = window.set_row_hover(&card, false);
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
        card.grab_focus();
        take_cards(scene, &format!("focus {name}"), Some(name));
        for part in tags {
            let button = button_of(&card, part);
            let can_focus =
                |button: &gtk::Button| button.get_visible() && button.get_sensitive() && button.is_focusable();
            if let Some(button) = button.filter(can_focus) {
                // GTK ends it after three seconds.
                gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
                button.grab_focus();
                take_cards(scene, &format!("focus {name}, {part}"), Some(name));
            }
        }
        clear_focus(&window);
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
    }
}

fn hover_board(name: &str, width: i32) -> Scene {
    // The baseline renders without an end when a taller card is not in the first columns of the view, so the board has no such cards.
    let rows: Vec<_> = cards().into_iter().filter(|row| !TALLER.contains(&id(row))).collect();
    let mut scene = open_board(name, &rows, 1, (700, 700));
    scene.window().pages().width_control.set_value(width.into());
    take(&mut scene, "start");
    scene
}

pub fn the_hover_and_the_key_focus_of_the_cards_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = hover_board("the hover and the key focus of the cards", 300);
    let names = [
        "an unread working task",
        "a read result",
        "a failed task",
        "a limit",
        "a permission",
        "a mute",
        "a pin",
        "a remote task",
        "an unread remote session",
        "a view-only CLI session",
        "Rune",
        "background work",
        "no reference",
        "nothing",
    ];
    hover_scene(&mut scene, &names, &BUTTONS[..3]);
    scene.close();
    for (width, zoom) in [(240, 125), (200, 100), (160, 100), (240, 80)] {
        let name = format!("the hover and the key focus at the width {width} and the zoom {zoom}");
        let mut scene = hover_board(&name, width);
        zoom_to(&scene, zoom);
        let names = ["an unread result", "a question", "a mute with an end", "a choice", "a remote session"];
        hover_scene(&mut scene, &names, &BUTTONS);
        scene.window().pages().view_filter.set_selected(0);
        hover_scene(&mut scene, &["an unread result", "a choice"], &BUTTONS);
        scene.close();
    }
}

pub fn long_timer() -> glib::SourceId {
    glib::timeout_add_local_once(Duration::from_secs(1000), || {})
}

pub fn the_feedback_on_the_cards_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_board("the feedback on the cards", &cards(), 1, (700, 700));
    let window = scene.window().clone();
    take(&mut scene, "start");
    let names =
        ["an unread result", "a read result", "a working task", "a remote session", "a question", "no reference"];
    let widgets = names.map(|name| window.card_for(name).unwrap());
    let shown = widgets.clone().map(|widget| Card::of(&widget).unwrap());
    let copy = button_of(&widgets[1], "copy").unwrap_or_else(|| {
        window.ensure_card_controls(&widgets[1]);
        button_of(&widgets[1], "copy").unwrap()
    });
    let update = |scene: &mut Scene, name: &str| {
        for card in &widgets {
            window.update_card_actions(card, false);
        }
        take(scene, name);
    };
    for (widget, card) in widgets.iter().zip(&shown) {
        let _ = window.set_row_hover(widget, true);
        card.read_timer.set(long_timer());
    }
    update(&mut scene, "the check of a Read");
    for (widget, card) in widgets.iter().zip(&shown) {
        window.clear_read_feedback(widget);
        card.copy_timer.set(long_timer());
    }
    update(&mut scene, "a copy");
    window.change_copy_kind("name");
    update(&mut scene, "a copy of the name");
    window.show_copy_tag(&copy, true);
    take(&mut scene, "the tag of the copy");
    window.change_copy_kind("absolute");
    take(&mut scene, "the other kind");
    window.show_copy_tag(&copy, false);
    for card in &shown {
        card.mute_done.replace(Some("Muted for 30 minutes".into()));
    }
    update(&mut scene, "a mute");
    for card in &shown {
        card.copy_timer.stop();
        card.mute_done.take();
        window.state().actions.running.borrow_mut().insert(card.focus_key.clone());
    }
    update(&mut scene, "requests that run");
    window.state().actions.running.borrow_mut().clear();
    update(&mut scene, "nothing");
    for choice in ["8h", "always"] {
        window.change_mute_for(choice, false);
        window.change_mute_for(choice, true);
        update(&mut scene, &format!("the time {choice}"));
    }
    // A new mark ends the check of a Read.
    for card in &shown {
        card.read_timer.set(long_timer());
    }
    let mut rows = cards();
    for row in &mut rows {
        row["title"] = json!(format!("{}!", row["title"].as_str().unwrap()));
        row["alert"] = json!(id(row) == "a read result");
    }
    scene.say_dashboard(json!({ "threads": rows }), None);
    scene.read();
    take(&mut scene, "a new list");
    let checks = shown.iter().map(|card| format!("{} {}", card.focus_key, truth(card.read_timer.is_set())));
    say(&mut scene, "the checks", checks.collect::<Vec<_>>());
    for widget in &widgets {
        window.clear_read_feedback(widget);
    }
    scene.close();
}

pub fn the_more_card_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_board("the More card", &numbered_cards(130), 1, (1000, 800));
    let window = scene.window().clone();
    for view in [1, 0] {
        window.pages().view_filter.set_selected(view);
        take(&mut scene, &format!("view {view}"));
        let more = window.card_for(MORE_ID).unwrap();
        let _ = window.set_row_hover(&more, true);
        take(&mut scene, &format!("hover, view {view}"));
        let _ = window.set_row_hover(&more, false);
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
        more.grab_focus();
        take(&mut scene, &format!("focus, view {view}"));
        clear_focus(&window);
        // Else GTK ends it after three seconds, and a later render can give the focus back.
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
    }
    window.pages().view_filter.set_selected(1);
    window.pages().card_limit_setting.set_selected(0);
    take(&mut scene, "another limit");
    window.state().filters.shows_all_cards.set(true);
    window.filter_changed();
    take(&mut scene, "all");
    scene.close();
}

pub fn the_tooltips_of_the_cards_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_board("the tooltips of the cards", &cards(), 1, (700, 300));
    let window = scene.window().clone();
    let host = gtk::Window::builder().decorated(false).build();
    host.present();
    let rows: Vec<Row> = cards().into_iter().map(|row| row.as_object().unwrap().clone()).collect();
    let take = |scene: &mut Scene, name: &str| {
        let mut lines = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let error = ["", "", "Could not open the session window. Try it again."][index % 3];
            let model = tooltip_model(row, NOW as f64, "/example", error, index % 4 == 1, index % 2 == 0);
            let content = window.tooltip_content(row, &model);
            host.set_child(Some(&content));
            settle(&host);
            let widgets = digest(scene, name, row.text("id"), &tree(&content));
            lines.push(format!("{} {widgets} {}", row.text("id"), picture(&content)));
        }
        say(scene, name, lines);
    };
    scene.step("start");
    take(&mut scene, "dark");
    for zoom in [80, 125, 200, 100] {
        zoom_to(&scene, zoom);
        take(&mut scene, &format!("zoom {zoom}"));
    }
    scheme(&scene, adw::ColorScheme::ForceLight);
    settle(&window);
    take(&mut scene, "light");
    scheme(&scene, adw::ColorScheme::ForceDark);
    custom_theme(&window);
    settle(&window);
    take(&mut scene, "custom colors");
    window.reset_theme();
    host.destroy();
    scene.step("end");
    scene.close();
}

pub fn change_row(rows: &mut [Value], name: &str, fields: Value) {
    let row = rows.iter_mut().find(|row| id(row) == name).unwrap();
    row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
}

/// The program can write in the folder of the scene, or it cannot. The scenes run only on Linux (`is_same_environment`).
#[cfg(unix)]
fn allow_writes(is_allowed: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::Permissions::from_mode(if is_allowed { 0o700 } else { 0o500 });
    std::fs::set_permissions(std::env::current_dir().unwrap(), mode).unwrap();
}

#[cfg(not(unix))]
fn allow_writes(_is_allowed: bool) {}

pub fn the_changes_of_the_cards_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    for view in [0, 1] {
        let is_shown = |row: &Value| row["drawer"] != json!(true) && row["archived"] != json!(true);
        let mut rows: Vec<_> = cards().into_iter().filter(is_shown).collect();
        let mut scene = open_board(&format!("the changes of the cards, view {view}"), &rows, view, (1000, 800));
        let window = scene.window().clone();
        let pages = window.pages();
        take(&mut scene, "start");
        let change = |scene: &mut Scene, rows: &[Value], name: &str| {
            let messages = if name == "the same again" { json!([{}]) } else { json!([]) };
            scene.say_dashboard(json!({ "threads": rows, "messages": messages }), None);
            scene.read();
            wait_until(|| scene.is_idle());
            take(scene, name);
        };
        change_row(&mut rows, "a view-only CLI session", json!({ "pinned": true, "pinIndex": 0 }));
        let news = json!({ "updatedAtMs": 1_790_000_900_000_u64, "unread": true, "pending": true });
        change_row(&mut rows, "a read result", news);
        change(&mut scene, &rows, "a new order");
        rows.retain(|row| id(row) != "a stopped task");
        rows.drain(3..5);
        change(&mut scene, &rows, "removed rows");
        rows.push(a_card("a new session", 1_790_001_000_000));
        change(&mut scene, &rows, "a new row");
        change_row(&mut rows, "a profile", json!({ "sourceColor": "#ff0000" }));
        change(&mut scene, &rows, "a new profile color");
        change_row(&mut rows, "a profile", json!({ "sourceCount": 1 }));
        change(&mut scene, &rows, "one profile");
        let question =
            json!({ "questionAttention": false, "questionPending": false, "state": "working", "pending": false });
        change_row(&mut rows, "a question", question);
        change_row(&mut rows, "a mute", json!({ "muted": false }));
        change_row(&mut rows, "a pin", json!({ "pinned": false }));
        change_row(&mut rows, "a CLI session", json!({ "surface": "", "canOpen": true }));
        change_row(&mut rows, "a choice", json!({ "openChoice": false }));
        change_row(&mut rows, "a remote session", json!({ "machineName": "Laptop" }));
        let limited = rows.iter_mut().find(|row| id(row) == "a limit").unwrap();
        limited.as_object_mut().unwrap().remove("limitResetsAtMs");
        change(&mut scene, &rows, "other states");
        change(&mut scene, &rows, "the same again");
        pages.view_filter.set_selected(1 - view);
        take(&mut scene, "the other view");
        pages.view_filter.set_selected(view);
        take(&mut scene, "back");
        zoom_to(&scene, 150);
        take(&mut scene, "zoom 150");
        zoom_to(&scene, 100);
        window.set_filter(&asb_board::board::filters::FilterRow::Pending, true);
        take(&mut scene, "only pending");
        window.set_filter(&asb_board::board::filters::FilterRow::Pending, false);
        let search = &window.widgets().search;
        let has_cards = || !window.state().cards.row_order.borrow().is_empty();
        search.set_text("no such session");
        wait_until(|| !has_cards());
        take(&mut scene, "nothing found");
        search.set_text("");
        wait_until(has_cards);
        take(&mut scene, "found again");
        pages.background_counts_setting.set_active(true);
        take(&mut scene, "background counts");
        allow_writes(false);
        pages.background_counts_setting.set_active(false);
        pages.sounds_setting.set_active(false);
        allow_writes(true);
        let folder = std::env::current_dir().unwrap();
        let error = plain_error(&pages.layout_error.label(), folder.to_str().unwrap());
        let values =
            [&pages.background_counts_setting, &pages.sounds_setting].map(|setting| truth(setting.is_active()));
        say(&mut scene, "a failed save", [vec![error], values.into()].concat());
        pages.sounds_setting.set_active(false);
        let saved = std::fs::read_to_string("layout.json").unwrap();
        say(&mut scene, "a good save", [saved, pages.layout_error.label().into()]);
        rows.clear();
        change(&mut scene, &rows, "no session");
        scene.close();
    }
}

pub fn the_settings_that_ask_the_engine_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let (all, rows) = (cards(), &cards()[..4]);
    let mut scene = open_board("the settings that ask the engine", rows, 1, (1000, 800));
    let window = scene.window().clone();
    let pages = window.pages();
    take(&mut scene, "start");
    let board = |fields: Value| dashboard(fields);
    let same = || board(json!({ "threads": rows }));
    let replies = [
        (
            "off",
            200,
            json!({ "changed": true, "persistentUnread": false,
            "dashboard": board(json!({ "threads": &all[4..7], "persistentUnread": false })) }),
        ),
        ("an error", 500, json!({ "error": "The setting does not change." })),
        ("no value", 200, json!({ "changed": true, "dashboard": same() })),
        ("no list", 200, json!({ "changed": true, "persistentUnread": true })),
        ("an odd value", 200, json!({ "changed": true, "persistentUnread": 0, "dashboard": same() })),
    ];
    let check = &pages.persistent_unread;
    for (name, status, reply) in replies {
        scene.engine().say_with("/api/settings/unread", status, &reply, None);
        check.set_active(!check.is_active());
        let is_sensitive = check.get_sensitive();
        wait_until(|| !pages.is_unread_loading.get());
        take(&mut scene, name);
        let values = [is_sensitive, check.get_sensitive(), check.is_active()].map(truth);
        say(&mut scene, &format!("{name}: state"), values);
    }
    let button = &pages.quit_engine_button;
    scene.engine().say_with("/api/engine/stop", 500, &json!({ "error": "The engine does not stop." }), None);
    window.quit_engine();
    say(&mut scene, "a stop", [truth(button.get_sensitive())]);
    wait_until(|| button.get_sensitive());
    take(&mut scene, "no stop");
    scene.engine().say("/api/engine/stop", &json!({ "stopping": true }));
    window.quit_engine();
    wait_until(|| window.state().is_closed.get());
    let error = py::repr_text(&pages.quit_engine_error.label());
    say(&mut scene, "stopped", [error, truth(button.get_sensitive())]);
    scene.close();
}

pub fn the_columns_that_fill_after_a_render_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_board("the columns that fill after a render", &numbered_cards(700), 1, (1000, 800));
    let window = scene.window().clone();
    let cards = &window.state().cards;
    window.pages().card_limit_setting.set_selected(4);
    // The tick would send more requests in a slow run.
    window.state().refresh.timer.stop();
    // The board is longer than the view at each place, also with no card in its columns: at its end, the time decides if the place moves before
    // a fill makes the board longer.
    let boards = [
        ("1 column", 1, 600, 1500),
        ("5 columns", 1, 180, 1500),
        ("12 columns", 1, 70, 1500),
        ("1 Compact column", 0, 600, 1500),
        ("5 Compact columns", 0, 180, 1500),
        ("12 Compact columns", 0, 70, 700),
    ];
    for (name, view, column, far) in boards {
        window.pages().view_filter.set_selected(view);
        window.state().layout.borrow_mut().column_width = column;
        window.render(RenderOptions::default());
        wait_until(|| scene.is_idle());
        settle(&window);
        // The render puts the board back to its old place in an idle.
        run_idle_work();
        for place in [0, far] {
            window.widgets().scroll.hadjustment().set_value(place.into());
            wait_until(|| scene.is_idle());
            cards.layout_signature.replace(None);
            window.render(RenderOptions::default());
            let clock = window.frame_clock().unwrap();
            let filled = |window: &SwitchboardWindow| {
                let filled = window.state().cards.filled_columns.borrow();
                filled.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")
            };
            let fills = Rc::new(RefCell::new(vec![filled(&window)]));
            let (kept, weak) = (fills.clone(), window.downgrade());
            let handler = clock.connect_after_paint(move |_| kept.borrow_mut().push(filled(&weak.upgrade().unwrap())));
            wait_until(|| scene.is_idle());
            // A second render can follow the first frame, and it starts the fill again.
            for _ in 0..2 {
                settle(&window);
                wait_until(|| cards.side_columns.borrow().is_empty());
            }
            settle(&window);
            clock.disconnect(handler);
            let mut fills = fills.take();
            fills.dedup();
            let view = cards.fill_view.get().unwrap();
            let count = cards.column_parts.borrow().len();
            fills.insert(0, format!("columns {count} in view {view:?} capacity {}", cards.capacity.get()));
            say(&mut scene, &format!("{name} at {place}"), fills);
        }
    }
    scene.close();
}
