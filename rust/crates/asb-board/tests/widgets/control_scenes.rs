//! The controls of the board against the baseline: the sizes, the zoom, the saved options, the filters, the wheel, the glide, the keys, the pointer, and
//! the hold of the order. The steps are the ones of `tests/fixtures/make-board-window-scenes.py`; `window_scenes` has the scene and its lines.

use std::fmt::Write;
use std::io::Write as _;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use adw::prelude::*;
use asb_board::board::filters::FilterRow;
use asb_board::board::hold::{BoardOrder, ORDER_GAP, OrderInputs};
use asb_board::board::scroll::CardPlaces;
use asb_board::board::window::SwitchboardWindow;
use asb_board::logic::filters::BoardFilter;
use asb_board::logic::row::{Row, RowRead};
use asb_board::ui::columns::SessionColumn;
use asb_board::ui::host::{Card, CardParts};
use gtk::gdk;
use serde_json::{Value, json};

use crate::comparison::{accessible_text, is_same_environment};
use crate::harness::{settle, wait_until};
use crate::window_scenes::{Scene, Settings, quoted};

const STATES: [&str; 4] = ["working", "waiting", "idle", "blocked"];
const CONTROL: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;
const NONE: gdk::ModifierType = gdk::ModifierType::empty();

pub fn animate(is_on: bool) {
    gtk::Settings::default().unwrap().set_gtk_enable_animations(is_on);
}

fn numbers(values: impl IntoIterator<Item = f64>) -> String {
    values.into_iter().map(|value| format!("{value:.4}")).collect::<Vec<_>>().join(" ")
}

fn words<T: ToString>(words: impl IntoIterator<Item = T>) -> String {
    words.into_iter().map(|word| word.to_string()).collect::<Vec<_>>().join(" ")
}

/// A truth value as Python writes it
pub fn truth(is_true: bool) -> String {
    if is_true { "True" } else { "False" }.into()
}

fn css_name(widget: &gtk::Widget) -> String {
    let mut classes: Vec<_> = widget.css_classes().iter().map(ToString::to_string).collect();
    classes.sort();
    classes.insert(0, widget.css_name().into());
    classes.join(".")
}

pub fn focus(window: &SwitchboardWindow) -> Option<gtk::Widget> {
    gtk::prelude::GtkWindowExt::focus(window)
}

pub fn clear_focus(window: &SwitchboardWindow) {
    gtk::prelude::GtkWindowExt::set_focus(window, gtk::Widget::NONE);
}

/// The text of an error with no name of the test: a file in work has a random name.
pub fn plain_error(error: &str, folder: &str) -> String {
    let error = error.replace(folder, "<folder>");
    match error.split_once(".asb-") {
        Some((start, rest)) => {
            let end = rest.trim_start_matches(|letter: char| letter.is_ascii_alphanumeric() || letter == '_');
            format!("{start}<new>{end}")
        }
        None => error,
    }
}

/// What the window keeps, without its widgets
fn note(scene: &mut Scene, name: &str) {
    let window = scene.window().clone();
    let (state, geometry, pages) = (window.state(), &window.state().geometry, window.pages());
    let (layout, filters) = (state.layout.borrow(), &state.filters);
    let filter = filters.filter.borrow();
    let folder = std::env::current_dir().unwrap();
    let mut folded = layout.folded_machines.clone();
    folded.sort();
    let size = geometry.size.get().map_or(Vec::new(), |(width, height)| vec![width, height]);
    let mut lines = vec![
        format!(
            "card heights {:?} pocket {} row {} geometry {size:?}",
            geometry.card_heights.get(),
            geometry.pocket_bottom.get(),
            geometry.row_height.get()
        ),
        format!(
            "width {} view {} limit {} copy {} pet {} mute {} drawer {} zoom {} folded {}",
            layout.column_width,
            if window.is_comfortable_view() { "comfortable" } else { "compact" },
            layout.card_limit,
            layout.copy_kind,
            layout.pet,
            layout.mute_for,
            layout.drawer_for,
            layout.zoom,
            folded.join(" ")
        ),
        format!(
            "pending {} states {} profiles {} archived {} drawer {} all {}",
            i32::from(filter.pending_only),
            words(&filter.states),
            words(&filter.profiles),
            i32::from(filter.archived),
            i32::from(filter.drawer_only),
            i32::from(filters.shows_all_cards.get())
        ),
    ];
    drop(filter);
    lines.push(format!("rows {}", words(window.visible_rows().iter().map(|row| row.text("id").to_owned()))));
    for error in [&pages.layout_error, &pages.card_limit_error, &window.widgets().notice] {
        lines.push(format!("error {}", plain_error(&error.label(), folder.to_str().unwrap())));
    }
    let label = |focus: &gtk::Widget| {
        let text = accessible_text(focus, gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL);
        css_name(focus) + &text.map_or(String::new(), |text| format!(" label={}", quoted(&text)))
    };
    let card = window.focus_key().unwrap_or("None".into());
    lines.push(format!("focus {} card {card}", focus(&window).as_ref().map_or(String::new(), label)));
    lines.push(format!("layout.json {}", std::fs::read_to_string("layout.json").unwrap_or_default()));
    scene.steps.push((name.into(), lines));
}

fn say(scene: &mut Scene, name: &str, lines: impl IntoIterator<Item = String>) {
    scene.steps.push((name.into(), lines.into_iter().collect()));
}

pub fn threads(count: usize) -> Vec<Value> {
    let thread = |index: usize| {
        let provider = ["codex", "claude-desktop-code"][index % 2];
        json!({
            "id": format!("s{index}"),
            "provider": provider,
            "title": format!("Session {index} with a title that needs a second line"),
            "state": STATES[index % 4],
            "pending": index.is_multiple_of(3),
            "drawer": index % 5 == 1,
            "archived": index % 7 == 6,
            "canOpen": index % 4 != 3,
            "updatedAtMs": 1_790_000_000_000_u64 - index as u64 * 1000,
        })
    };
    (0..count).map(thread).collect()
}

fn one_machine() -> Value {
    json!({ "threads": threads(8) })
}

pub fn three_machines() -> Value {
    let remote = [
        ["laptop", "Laptop", "codex", "codex", "Codex", "#8296b4"],
        ["laptop", "Laptop", "claude-desktop-code", "work", "Work", "#d97757"],
        [
            "laptop",
            "Laptop",
            "claude-desktop-code",
            "home",
            "A profile with a long name",
            "#000; } window { opacity: 0; } .x {",
        ],
        ["laptop", "Laptop", "opencode", "opencode", "OpenCode", ""],
        ["studio", "Studio", "codex", "codex", "Codex", "#10a37f"],
    ];
    let mut rows = threads(8);
    rows.extend(remote.iter().enumerate().map(|(index, [machine, name, provider, source, label, color])| {
        json!({
            "id": format!("r{index}"), "provider": provider, "title": format!("Remote {index}"), "state": "idle",
            "updatedAtMs": 1_790_000_000_000_u64 - index as u64, "remote": true, "machineId": machine, "machineName": name,
            "sourceId": source, "sourceLabel": label, "sourceColor": color,
        })
    }));
    let providers = json!([
        { "id": "codex", "provider": "codex", "label": "Codex", "color": "#8296b4", "message": "" },
        { "id": "claude", "provider": "claude-desktop-code", "label": "Claude", "message": "" },
        { "id": "second", "provider": "claude-desktop-code", "label": "Second", "color": "#abcdef", "message": "" },
    ]);
    json!({ "providers": providers, "threads": rows })
}

/// A new scene whose board has this list
fn open(name: &str, fields: Value) -> Scene {
    let mut scene = Scene::new(name);
    scene.say_dashboard(fields, None);
    scene.open();
    scene
}

fn resize(scene: &mut Scene, width: i32) {
    let window = scene.window().clone();
    window.set_default_size(width, 500);
    wait_until(|| window.width() == width);
    scene.step(&format!("width {width}"));
}

/// Ends the time of the zoom badge: it is not the work of a scene.
pub fn rest_badge(window: &SwitchboardWindow) {
    let timer = &window.state().geometry.zoom_badge_timer;
    if timer.is_set() {
        timer.stop();
        window.rest_zoom_badge();
    }
}

pub fn the_sizes_and_the_zoom_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open("the sizes of the window", one_machine());
    scene.window().set_filter(&FilterRow::Pending, true);
    for width in [300, 600, 900, 679, 319] {
        resize(&mut scene, width);
        note(&mut scene, "state");
    }
    scene.close();

    let mut scene = open("the zoom and the text scale", one_machine());
    resize(&mut scene, 900);
    let window = scene.window().clone();
    let settings = gtk::Settings::default().unwrap();
    let dpi = settings.gtk_xft_dpi();
    for view in [0, 1] {
        window.pages().view_filter.set_selected(view);
        for scale in ["1", "1.25"] {
            settings.set_gtk_xft_dpi((96.0 * 1024.0 * scale.parse::<f64>().unwrap()) as i32);
            scene.step(&format!("scale {scale}, view {view}"));
            note(&mut scene, "state");
            for zoom in [80, 125, 200, 100] {
                assert_eq!([(); 2].map(|()| window.set_board_zoom(zoom)), [Some(true), Some(false)]);
                window.state().geometry.zoom_badge_timer.stop();
                scene.step(&format!("zoom {zoom}, scale {scale}, view {view}"));
                note(&mut scene, "state");
                window.rest_zoom_badge();
                scene.step("rest");
            }
        }
    }
    window.set_board_zoom(110);
    window.widgets().zoom_badge.emit_clicked();
    window.widgets().zoom_badge.grab_focus();
    rest_badge(&window);
    scene.step("reset with the focus");
    note(&mut scene, "state");
    settings.set_gtk_xft_dpi(dpi);
    drop(window);
    scene.close();
}

fn card_with(row: Value) -> Rc<Card> {
    let card = Card::attach(&gtk::Box::default(), "", CardParts::default());
    card.row.replace(row.as_object().unwrap().clone().into());
    card
}

/// Each saved option, with the state after it
fn change_options(scene: &mut Scene) {
    let window = scene.window().clone();
    let pages = window.pages();
    let mut change = |name: &str, change: &dyn Fn()| {
        change();
        settle(&window);
        note(scene, name);
    };
    let (mute, muted) = (card_with(json!({})), card_with(json!({ "muted": true })));
    let drawer = card_with(
        json!({ "id": "s0", "state": "idle", "unread": true, "alert": true, "drawer": false, "pending": true }),
    );
    change("width", &|| pages.width_control.set_value(300.0));
    change("reset", &|| window.reset_width());
    change("view", &|| pages.view_filter.set_selected(1));
    change("limit", &|| pages.card_limit_setting.set_selected(3));
    change("same limit", &|| pages.card_limit_setting.set_selected(3));
    change("pet", &|| {
        window.change_pet("cat");
    });
    change("same pet", &|| {
        window.change_pet("cat");
    });
    change("copy", &|| window.change_copy_kind("name"));
    change("copy step", &|| window.step_copy_kind(1));
    change("copy step back", &|| window.step_copy_kind(-1));
    change("mute", &|| window.change_mute_for("8h", false));
    change("mute step", &|| window.step_mute_for(&mute, 1));
    change("drawer", &|| window.change_mute_for("1h", true));
    change("drawer step", &|| window.step_drawer_for(&drawer, 1));
    change("no mute step", &|| window.step_mute_for(&muted, 1));
    change("no drawer step", &|| window.step_drawer_for(&mute, 1));
    change("zoom", &|| {
        window.set_board_zoom(125);
    });
    change("reset again", &|| window.reset_width());
}

fn set_writable(folder: &Path, is_writable: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_writable { 0o700 } else { 0o500 };
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    // The scenes run only on the hidden X11 displays.
    #[cfg(not(unix))]
    let _ = (folder, is_writable);
}

pub fn the_saved_options_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open("the saved options", one_machine());
    scene.step("start");
    change_options(&mut scene);
    rest_badge(scene.window());
    scene.step("end");
    scene.close();

    let mut scene = open("a folder that takes no file", three_machines());
    // The path of a file in work is on one line of the notice.
    resize(&mut scene, 900);
    let window = scene.window().clone();
    window.state().filters.shows_all_cards.set(true);
    scene.step("start");
    set_writable(scene.folder.path(), false);
    change_options(&mut scene);
    window.open_filters_popover();
    let laptop = window.state().filters.machine_heads.borrow()[1].button.clone();
    laptop.emit_clicked();
    settle(&window);
    note(&mut scene, "fold");
    window.close_filters_popover();
    set_writable(scene.folder.path(), true);
    drop(window);
    scene.close();
}

// The filters

pub fn popover(window: &SwitchboardWindow) -> gtk::Popover {
    window.state().filters.popover.borrow().clone().unwrap()
}

fn open_popover(scene: &mut Scene, name: &str) {
    scene.window().open_filters_popover();
    let popover = popover(scene.window());
    wait_until(|| popover.is_mapped());
    show_popover(scene, name);
}

fn show_popover(scene: &mut Scene, name: &str) {
    scene.step(name);
    let popover = popover(scene.window());
    scene.take("popover", popover.upcast_ref());
    note(scene, "state");
}

/// Waits for the end of the slide of the chips, and ends the animations: a picture must not have the time in it.
fn chips_settle(window: &SwitchboardWindow) {
    wait_until(|| {
        let (mut next, mut count) = (window.widgets().chip_box.first_child(), 0);
        while let Some(child) = next {
            count += 1;
            if child.downcast_ref::<gtk::Revealer>().is_some_and(|chip| !chip.is_child_revealed()) {
                return false;
            }
            next = child.next_sibling();
        }
        count == window.state().filters.chip_widgets.borrow().len()
    });
    animate(false);
    settle(window);
}

pub fn filter_row(window: &SwitchboardWindow, action: &str) -> Option<gtk::Widget> {
    let row = match action.split_once(':') {
        None if action == "archive" => FilterRow::Archive,
        None => FilterRow::Pending,
        Some(("state", state)) => FilterRow::State(STATES.iter().find(|known| **known == state).unwrap()),
        Some(("profile", key)) => FilterRow::Profile(key.into()),
        Some((_, app)) => FilterRow::App(app.into()),
    };
    let rows = window.state().filters.popover_rows.borrow();
    rows.iter().find(|(known, _)| *known == row).map(|(_, widget)| widget.clone())
}

fn check(window: &SwitchboardWindow, action: &str) -> gtk::CheckButton {
    filter_row(window, action).unwrap().downcast().unwrap()
}

pub fn chip(window: &SwitchboardWindow, key: &str) -> gtk::Button {
    let chips = window.state().filters.chip_widgets.borrow();
    chips.iter().find(|chip| chip.key == key).unwrap().button.clone()
}

fn filters_scene(is_group: bool, is_animated: bool) {
    let machines = if is_group { "three machines" } else { "one machine" };
    let has_animations = if is_animated { "with" } else { "without" };
    let name = format!("the Filters popover, {machines}, {has_animations} animations");
    let mut scene = open(&name, if is_group { three_machines() } else { one_machine() });
    resize(&mut scene, 700);
    let window = scene.window().clone();
    open_popover(&mut scene, "open");
    let laptop_app = "app:laptop:claude-desktop-code";
    let actions = [
        "pending",
        "state:working",
        "state:idle",
        "profile:|codex",
        "profile:laptop|work",
        laptop_app,
        laptop_app,
        "profile:laptop|home",
        "app::claude-desktop-code",
        "profile:|second",
        "state:idle",
    ];
    for action in actions {
        if let Some(row) = filter_row(&window, action).and_downcast::<gtk::CheckButton>() {
            row.set_active(!row.is_active());
            settle(&window);
            show_popover(&mut scene, action);
        }
    }
    filter_row(&window, "archive").and_downcast::<gtk::Switch>().unwrap().set_active(true);
    show_popover(&mut scene, "archive");
    animate(is_animated);
    window.close_filters_popover();
    chips_settle(&window);
    scene.step("chips");
    note(&mut scene, "chips state");
    let adjustment = window.widgets().toolbar_scroll.hadjustment();
    for (name, dx, dy) in [
        ("0 -1", 0.0, -1.0),
        ("0 -100", 0.0, -100.0),
        ("0 0.5", 0.0, 0.5),
        ("1 -5", 1.0, -5.0),
        ("0 100", 0.0, 100.0),
        ("0 1", 0.0, 1.0),
    ] {
        let is_scrolled = window.scroll_toolbar(dx, dy).is_stop();
        say(&mut scene, &format!("wheel {name}"), [truth(is_scrolled), numbers([adjustment.value()])]);
    }
    animate(is_animated);
    chip(&window, "state:working").emit_clicked();
    chips_settle(&window);
    scene.step("a click on a chip");
    let first = window.state().filters.chip_widgets.borrow()[0].clone();
    first.button.grab_focus();
    animate(is_animated);
    assert!(window.chip_key(gdk::Key::a, &first.key).is_proceed());
    assert!(window.chip_key(gdk::Key::Delete, &first.key).is_stop());
    chips_settle(&window);
    scene.step("a key on a chip");
    note(&mut scene, "state after the key");
    if is_group {
        open_popover(&mut scene, "open again");
        let only = check(&window, "profile:studio|codex").next_sibling().and_downcast::<gtk::Button>().unwrap();
        only.emit_clicked();
        show_popover(&mut scene, "only");
        for index in [1, 2, 1] {
            let head = window.state().filters.machine_heads.borrow()[index].button.clone();
            head.emit_clicked();
            show_popover(&mut scene, &format!("fold {index}"));
        }
        // A profile that left the model stays in the open popover, and adds nothing.
        scene.say_dashboard(one_machine(), None);
        scene.read();
        scene.step("a smaller model");
        note(&mut scene, "state of the smaller model");
        check(&window, "profile:laptop|home").set_active(true);
        show_popover(&mut scene, "a gone profile");
        check(&window, laptop_app).set_active(false);
        show_popover(&mut scene, "a gone app");
        window.close_filters_popover();
    }
    open_popover(&mut scene, "the last open");
    scene.say_dashboard(three_machines(), None);
    animate(is_animated);
    let clear = window.state().filters.clear_button.borrow().clone().unwrap();
    clear.emit_clicked();
    chips_settle(&window);
    scene.step("clear");
    note(&mut scene, "cleared");
    drop(window);
    scene.close();
}

/// Ends the test program when this work does not end: a loop of GTK writes warnings until the disk is full.
pub fn within_seconds(seconds: u64, work: impl FnOnce()) {
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    let watch = std::thread::Builder::new().spawn(move || {
        if is_done.recv_timeout(Duration::from_secs(seconds)) == Err(RecvTimeoutError::Timeout) {
            // The reader of the output can be gone.
            let _ = writeln!(std::io::stdout(), "the work did not end in {seconds} s");
            std::process::abort();
        }
    });
    work();
    drop(done);
    watch.unwrap().join().unwrap();
}

/// 1.26.0 does not end with no animations, so its steps with animations count for both.
fn chip_that_goes_scene(is_animated: bool) {
    let mut scene = open("the focus leaves the Filters popover for a chip that goes", one_machine());
    resize(&mut scene, 700);
    let window = scene.window().clone();
    let tab = || {
        for _ in 0..20 {
            if popover(&window).get_visible() {
                popover(&window).emit_move_focus(gtk::DirectionType::TabForward);
            }
        }
    };
    let focus_chip = || {
        chip(&window, "state:idle").grab_focus();
    };
    let ways: [(&str, &dyn Fn()); 2] = [("Tab", &tab), ("a focus on the chip", &focus_chip)];
    for (name, leave) in ways {
        for is_on in [true, false] {
            animate(is_animated);
            window.open_filters_popover();
            wait_until(|| popover(&window).is_mapped());
            settle(&window);
            check(&window, "state:idle").set_active(is_on);
            if is_on {
                window.close_filters_popover();
                chips_settle(&window);
            }
        }
        within_seconds(5, leave);
        say(&mut scene, &format!("{name}: open"), [truth(popover(&window).get_visible())]);
        note(&mut scene, &format!("{name}: state"));
        chips_settle(&window);
        scene.step(&format!("{name}: the chip is gone"));
        note(&mut scene, &format!("{name}: state with no chip"));
    }
    drop(window);
    scene.close();
}

pub fn the_focus_leaves_the_filters_popover_for_a_chip_that_goes() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    for is_animated in [true, false] {
        chip_that_goes_scene(is_animated);
    }
}

pub fn the_filters_popover_and_the_chips_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    for is_group in [false, true] {
        for is_animated in [false, true] {
            filters_scene(is_group, is_animated);
        }
    }

    let mut scene = open("the keys of the Filters popover", three_machines());
    resize(&mut scene, 700);
    let window = scene.window().clone();
    open_popover(&mut scene, "open");
    for (name, key, modifiers) in [
        ("down", gdk::Key::Down, NONE),
        ("down", gdk::Key::Down, NONE),
        ("up", gdk::Key::Up, NONE),
        ("up", gdk::Key::Up, NONE),
        ("up", gdk::Key::Up, NONE),
        ("control", gdk::Key::Down, CONTROL),
        ("other", gdk::Key::a, NONE),
    ] {
        let is_taken = window.filter_popover_key(key, modifiers).is_stop();
        say(&mut scene, name, [truth(is_taken)]);
        note(&mut scene, &format!("after {name}"));
    }
    // The focus is not in the popover.
    clear_focus(&window);
    say(&mut scene, "no focus", [truth(window.filter_popover_key(gdk::Key::Down, NONE).is_stop())]);
    note(&mut scene, "after no focus");
    popover(&window).popup();
    let is_taken = window.filter_popover_key(gdk::Key::Escape, NONE).is_stop();
    say(&mut scene, "Escape", [truth(is_taken), truth(popover(&window).get_visible())]);
    note(&mut scene, "after Escape");
    window.open_filters_popover();
    window.open_filters_popover();
    note(&mut scene, "after two clicks");
    scene.step("closed");
    drop(window);
    scene.close();
}

pub fn the_search_and_the_drawer_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open("the search and the drawer", three_machines());
    resize(&mut scene, 700);
    let window = scene.window().clone();
    let widgets = window.widgets();
    let mut change = |is_animated, work: &dyn Fn(), name: &str| {
        animate(is_animated);
        work();
        chips_settle(&window);
        wait_until(|| widgets.search_row.is_child_revealed() == widgets.search_row.reveals_child());
        scene.step(name);
        note(&mut scene, &format!("{name}: state"));
    };
    for is_animated in [false, true] {
        change(is_animated, &|| window.open_search(), "open");
        change(
            is_animated,
            &|| {
                widgets.search.set_text("session");
                window.set_filter(&FilterRow::Pending, true);
            },
            "a text",
        );
        change(is_animated, &|| clear_focus(&window), "no focus");
        change(is_animated, &|| widgets.drawer_only.set_active(true), "the drawer");
        change(
            is_animated,
            &|| {
                window.set_filter(&FilterRow::Pending, true);
                window.state().filters.filter.borrow_mut().states.insert("waiting");
                window.state().filters.shows_all_cards.set(true);
                window.filter_changed();
            },
            "pending again",
        );
        change(is_animated, &|| assert!(window.clear_search() && !window.clear_search()), "clear");
    }
    window.make_preferences().window().present();
    window.open_search_from_preferences();
    let is_shown = window.preferences().unwrap().window().get_visible();
    say(&mut scene, "preferences", [truth(is_shown)]);
    note(&mut scene, "from Preferences");
    widgets.search.set_text("");
    clear_focus(&window);
    window.sync_search_visibility();
    window.set_drawer_peek(true);
    window.state().geometry.is_tiny.set(true);
    window.clear_search();
    note(&mut scene, "tiny");
    widgets.drawer_only.set_active(true);
    window.set_drawer_peek(false);
    scene.step("end");
    drop(window);
    scene.close();
}

// The cards

/// The scroll, the glide, and the numbers
fn cards_note(scene: &mut Scene, name: &str) {
    let window = scene.window().clone();
    let (state, scrolling, strip) = (window.state(), &window.state().scrolling, &window.widgets().list_body);
    let (spring, glide) = (scrolling.animation.get().unwrap(), scrolling.motion_animation.get().unwrap());
    let target = scrolling.target.get().map_or(String::new(), |target| {
        let [target, direction, from, to, speed] =
            [target, scrolling.direction.get(), spring.value_from(), spring.value_to(), spring.initial_velocity()]
                .map(|value| numbers([value]));
        let end = spring.epsilon();
        format!("{target} direction {direction} from {from} to {to} speed {speed} end {end:.8}")
    });
    let columns = state.cards.list_columns.borrow();
    let index = |column: &SessionColumn| columns.iter().position(|known| known == column).unwrap();
    let mut moving: Vec<_> = scrolling.motion_columns.borrow().iter().map(index).collect();
    moving.sort();
    let mut lines = vec![
        format!("scroll {} target {target}", numbers([window.widgets().scroll.hadjustment().value()])),
        format!("glide {} end {:.8} columns {moving:?}", numbers([strip.motion_progress()]), glide.epsilon()),
    ];
    let sorted = |places: &CardPlaces, kind: &str| {
        let mut lines: Vec<_> =
            places.iter().map(|(id, (x, y, fade))| format!("{kind} {id} {}", numbers([*x, *y, *fade]))).collect();
        lines.sort();
        lines
    };
    lines.extend(sorted(&strip.motion(), "motion"));
    let mut bounds: Vec<_> =
        scrolling.motion_bounds.borrow().iter().map(|(column, place)| (index(column), numbers(*place))).collect();
    bounds.sort();
    lines.extend(bounds.iter().map(|(index, place)| format!("bounds {index} {place}")));
    lines.extend(sorted(&window.painted_places(), "place"));
    lines.push(format!("numbers {}", words(state.keys.number_keys.borrow().iter())));
    for (identity, card) in state.cards.focus_widgets.borrow().iter() {
        let mut classes: Vec<_> = card.css_classes().iter().map(ToString::to_string).collect();
        classes.sort();
        let mut line = format!("card {identity}");
        if let Some(text) = accessible_text(card, gtk::ffi::GTK_ACCESSIBLE_PROPERTY_KEY_SHORTCUTS) {
            write!(line, " shortcut={}", quoted(&text)).unwrap();
        }
        lines.push(format!("{line} {}", classes.join(".")));
    }
    let (place, alpha) = strip.hover();
    lines.push(format!("hover {} {}", place.map_or(String::new(), numbers), numbers([alpha])));
    let guard = state.hold.press_guard.borrow().clone().unwrap_or("None".into());
    lines.push(format!("blocked {} press {guard}", i32::from(scrolling.is_hover_blocked.get())));
    scene.steps.push((name.into(), lines));
}

/// These sessions in this order
pub fn pinned(ids: impl IntoIterator<Item = usize>) -> Value {
    let rows = threads(200);
    let pinned = ids.into_iter().enumerate().map(|(place, index)| {
        let mut row = rows[index].clone();
        // The board shows no blocked session.
        if row["state"] == "blocked" {
            row["state"] = json!("unknown");
        }
        row["archived"] = json!(false);
        row["drawer"] = json!(false);
        row["pinned"] = json!(true);
        row["pinIndex"] = json!(place);
        row
    });
    json!({ "threads": pinned.collect::<Vec<_>>() })
}

fn place_cards(scene: &Scene, ids: impl IntoIterator<Item = usize>) {
    scene.say_dashboard(pinned(ids), None);
    scene.read();
    wait_until(|| scene.is_idle());
    settle(scene.window());
    settle(scene.window());
}

pub fn card(window: &SwitchboardWindow, id: &str) -> gtk::Widget {
    window.state().cards.row_cache.borrow()[id].clone()
}

fn open_cards(name: &str, view: u32, count: usize) -> Scene {
    let mut scene = open(name, pinned(0..count));
    resize(&mut scene, 620);
    scene.window().pages().view_filter.set_selected(view);
    scene.step("cards");
    scene
}

pub fn the_wheel_over_the_cards_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_cards("the wheel over the cards", 0, 100);
    let window = scene.window().clone();
    let scrolling = &window.state().scrolling;
    let controller = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    let turn = |scene: &mut Scene, name: &str, dx: f64, delta: f64| {
        assert!(window.scroll_horizontal(&controller, dx, delta).is_stop());
        scrolling.animation.get().unwrap().pause();
        cards_note(scene, name);
    };
    let wheel = |scene: &mut Scene, name: &str, delta: f64| turn(scene, name, 0.0, delta);
    animate(true);
    wheel(&mut scene, "one", 1.0);
    wheel(&mut scene, "two", 1.0);
    window.advance_scroll(20.0);
    cards_note(&mut scene, "on the way");
    wheel(&mut scene, "three", 1.0);
    wheel(&mut scene, "back", -0.5);
    window.advance_scroll(scrolling.target.get().unwrap());
    cards_note(&mut scene, "there");
    wheel(&mut scene, "nothing", 0.0);
    turn(&mut scene, "sideways", 2.0, 1.0);
    for index in 0..40 {
        wheel(&mut scene, &format!("to the end {index}"), 3.0);
    }
    window.advance_scroll(scrolling.target.get().unwrap());
    wheel(&mut scene, "at the end", 1.0);
    let adjustment = window.widgets().scroll.hadjustment();
    adjustment.set_value(adjustment.value() - 0.3);
    wheel(&mut scene, "less than half a pixel", 1.0);
    wheel(&mut scene, "to the start", -200.0);
    window.cancel_scroll();
    cards_note(&mut scene, "cancel");
    animate(false);
    wheel(&mut scene, "a jump", -4.0);
    wheel(&mut scene, "a far jump", -400.0);
    wheel(&mut scene, "no way", -1.0);
    wait_until(|| !window.state().keys.number_scroll.is_set());
    scene.step("the end of the scroll");
    cards_note(&mut scene, "numbers after the scroll");
    drop(window);
    scene.close();
}

pub fn the_glide_of_the_cards_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    for (view, count) in [(0, 50), (1, 12)] {
        let mut scene = open_cards(&format!("a glide of the cards, view {view}"), view, count);
        let window = scene.window().clone();
        let scrolling = &window.state().scrolling;
        let mut old = window.painted_places();
        old.remove("s9");
        place_cards(&scene, (0..count).map(|index| index * 7 % count));
        cards_note(&mut scene, "no motion");
        window.state().cards.late_cards.replace(["s8".to_owned()].into());
        animate(true);
        for name in ["glide", "again"] {
            scrolling.motion_from.replace(Some(Some(old)));
            window.start_motion();
            scrolling.motion_animation.get().unwrap().pause();
            cards_note(&mut scene, name);
            for value in [0.75, 0.2] {
                window.advance_motion(value);
                settle(&window);
                scene.take(&format!("{name} {value}"), window.upcast_ref());
                cards_note(&mut scene, &format!("{name} {value}"));
            }
            old = window.painted_places();
            old.insert("s8".into(), (700.0, 0.0, 0.0));
        }
        window.cancel_motion();
        cards_note(&mut scene, "cancel");
        scrolling.motion_from.replace(Some(Some(window.painted_places())));
        window.start_motion();
        cards_note(&mut scene, "no way to go");
        animate(false);
        scene.step("end");
        drop(window);
        scene.close();
    }
}

pub fn the_numbers_and_the_keys_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_cards("the numbers and the keys on the cards", 1, 12);
    let window = scene.window().clone();
    let (state, widgets) = (window.state(), window.widgets());
    let press = |scene: &mut Scene, name: &str, key: gdk::Key, modifiers: gdk::ModifierType| {
        let is_taken = window.window_key(key, modifiers).is_stop();
        rest_badge(&window);
        // GTK hides the focus some seconds after the last key.
        let is_focus_visible = window.gets_focus_visible();
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, is_focus_visible);
        say(scene, &format!("key {name}"), [truth(is_taken)]);
        settle(&window);
        cards_note(scene, &format!("after {name}"));
        note(scene, &format!("state after {name}"));
    };
    let shift = gdk::ModifierType::SHIFT_MASK;
    let alt = gdk::ModifierType::ALT_MASK;
    let button = |id: &str| Card::of(&card(&window, id)).unwrap().parts.borrow().clone();
    card(&window, "s2").grab_focus();
    press(&mut scene, "control", gdk::Key::Control_L, NONE);
    assert!(state.keys.number_hold.is_set() && !state.keys.are_numbers_shown.get());
    wait_until(|| state.keys.are_numbers_shown.get());
    scene.step("numbers");
    cards_note(&mut scene, "shown numbers");
    press(&mut scene, "control 2", gdk::Key::_2, CONTROL);
    scene.step("a pressed number");
    press(&mut scene, "control 9", gdk::Key::_9, CONTROL);
    window.window_key_released(gdk::Key::a);
    cards_note(&mut scene, "another key up");
    window.window_key_released(gdk::Key::Control_R);
    scene.step("control up");
    press(&mut scene, "plus", gdk::Key::plus, CONTROL | shift);
    press(&mut scene, "minus", gdk::Key::minus, CONTROL);
    press(&mut scene, "zero", gdk::Key::_0, CONTROL);
    press(&mut scene, "pending", gdk::Key::n, alt);
    press(&mut scene, "pending again", gdk::Key::n, alt);
    press(&mut scene, "a letter", gdk::Key::a, alt);
    gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
    card(&window, "s2").grab_focus();
    scene.step("key focus");
    let mute = button("s2").mute_button.unwrap();
    mute.grab_focus();
    scene.step("the focus on a button");
    let has_tag = state.copy.focused.borrow().as_ref() == Some(&mute);
    say(&mut scene, "focus key", [window.focus_key().unwrap(), truth(has_tag)]);
    press(&mut scene, "escape", gdk::Key::Escape, NONE);
    scene.step("a card with no controls");
    card(&window, "s3").grab_focus();
    scene.step("another card");
    card(&window, "s2").grab_focus();
    press(&mut scene, "escape again", gdk::Key::Escape, NONE);
    button("s2").copy_button.unwrap().grab_focus();
    scene.step("a button of a card with no controls");
    window.set_drawer_peek(true);
    scene.step("the drawer");
    window.set_drawer_peek(false);
    press(&mut scene, "x", gdk::Key::x, NONE);
    press(&mut scene, "space", gdk::Key::space, NONE);
    scene.step("typed");
    widgets.menu_button.popup();
    settle(&window);
    press(&mut scene, "control in a popover", gdk::Key::Control_L, NONE);
    press(&mut scene, "zoom in a popover", gdk::Key::plus, CONTROL);
    press(&mut scene, "number in a popover", gdk::Key::_1, CONTROL);
    press(&mut scene, "escape in a popover", gdk::Key::Escape, NONE);
    window.close_window_popovers();
    wait_until(|| !widgets.menu_button.popover().unwrap().get_visible());
    clear_focus(&window);
    press(&mut scene, "the last escape", gdk::Key::Escape, NONE);
    gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
    scene.step("end");
    drop((mute, window));
    scene.close();
}

/// The focus, the cards that Escape dismissed, and the corner buttons of the first cards
fn controls_note(scene: &mut Scene, name: &str) {
    let window = scene.window().clone();
    let keys = &window.state().keys;
    let identity = |card: &gtk::Widget| Card::of(card).unwrap().focus_key.clone();
    let mut dismissed: Vec<_> = keys.dismissed_cards.borrow().iter().map(identity).collect();
    dismissed.sort();
    let focus = keys.key_focus_row.borrow().as_ref().map_or("None".into(), identity);
    let mut lines = vec![format!("key focus {focus} dismissed {}", words(dismissed))];
    for id in ["s0", "s1", "s2", "s3"] {
        let card = card(&window, id);
        let mut classes: Vec<_> = card.css_classes().iter().map(ToString::to_string).collect();
        classes.sort();
        let parts = Card::of(&card).unwrap().parts.borrow().clone();
        let corner = [parts.copy_button, parts.mute_button, parts.drawer_button, parts.pin_button];
        let can_target = corner.iter().flatten().map(|button| truth(button.can_target()));
        lines.push(format!("{id} {} {}", classes.join("."), words(can_target)));
    }
    scene.steps.push((name.into(), lines));
}

pub fn cards_with_no_controls_that_become_compact_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_cards("cards with no controls that become Compact", 1, 12);
    let window = scene.window().clone();
    let change_view = |view: u32| {
        window.pages().view_filter.set_selected(view);
        settle(&window);
    };
    let focus = |scene: &mut Scene, id: &str| {
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
        card(&window, id).grab_focus();
        controls_note(scene, &format!("focus {id}"));
    };
    let escape = |scene: &mut Scene, name: &str| {
        let is_taken = window.window_key(gdk::Key::Escape, NONE).is_stop();
        say(scene, &format!("escape {name}"), [truth(is_taken)]);
        controls_note(scene, &format!("after escape {name}"));
    };
    let restore = |scene: &mut Scene, name: &str, id: Option<&str>| {
        let is_done = window.restore_card_controls(id.map(|id| card(&window, id)).as_ref());
        say(scene, &format!("restore {name}"), [truth(is_done)]);
        controls_note(scene, &format!("after restore {name}"));
    };
    focus(&mut scene, "s0");
    escape(&mut scene, "in Comfortable");
    change_view(0);
    controls_note(&mut scene, "Compact");
    focus(&mut scene, "s1");
    focus(&mut scene, "s2");
    restore(&mut scene, "another card", Some("s1"));
    restore(&mut scene, "the card", Some("s0"));
    restore(&mut scene, "each card", None);
    escape(&mut scene, "in Compact");
    change_view(1);
    controls_note(&mut scene, "Comfortable");
    escape(&mut scene, "in Comfortable again");
    escape(&mut scene, "for the second time");
    change_view(0);
    focus(&mut scene, "s3");
    change_view(1);
    focus(&mut scene, "s2");
    escape(&mut scene, "on another card");
    Card::of(&card(&window, "s2")).unwrap().parts.borrow().mute_button.as_ref().unwrap().grab_focus();
    controls_note(&mut scene, "a button");
    focus(&mut scene, "s0");
    scene.step("end");
    drop(window);
    scene.close();
}

pub fn the_pointer_over_the_cards_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_cards("the pointer over the cards", 1, 12);
    let window = scene.window().clone();
    let state = window.state();
    let (motion, drag) = (gtk::EventControllerMotion::new(), gtk::GestureDrag::new());
    for (x, y) in [(20, 10), (20, 90), (300, 20), (246, 20), (30, 480)] {
        window.hover_motion(&motion, x.into(), y.into());
        cards_note(&mut scene, &format!("hover {x} {y}"));
        let found = window.card_at((x.into(), y.into())).unwrap_or("None".into());
        say(&mut scene, &format!("card {x} {y}"), [found, truth(window.divider_at(x.into()))]);
        if !state.scrolling.is_hover_blocked.get() {
            settle(&window);
            scene.take("hover", window.upcast_ref());
        }
    }
    state.scrolling.is_hover_blocked.set(false);
    for (x, y, name) in [(20.0, 10.0, "hover without a scroll"), (246.0, 20.0, "no hover")] {
        window.hover_motion(&motion, x, y);
        settle(&window);
        scene.take(name, window.upcast_ref());
    }
    for zoom in [100, 125] {
        window.set_board_zoom(zoom);
        rest_badge(&window);
        scene.step(&format!("zoom {zoom}"));
        place_cards(&scene, 0..5);
        let divider = state.geometry.column_pixel_width.get() + 12 - 6;
        let places = (0..1000).filter(|x| window.divider_at(f64::from(*x)));
        let places = words(places);
        say(&mut scene, &format!("dividers {zoom}"), [places]);
        window.column_drag_begin(&drag, 10.0, 10.0);
        window.column_drag_update(50.0);
        window.column_drag_end();
        note(&mut scene, "no drag");
        window.column_drag_begin(&drag, divider.into(), 10.0);
        for offset in [33.0, 47.5, 1000.0, -1000.0, 12.5] {
            window.column_drag_update(offset);
            note(&mut scene, &format!("drag {offset}"));
        }
        window.hover_motion(&motion, 20.0, 10.0);
        cards_note(&mut scene, "no hover in a drag");
        window.column_drag_end();
        note(&mut scene, "end");
        scene.step("after the drag");
        window.reset_width();
    }
    drop(window);
    scene.close();
}

/// The order of these columns, with the empty space above each card
fn show_order(
    scene: &mut Scene,
    rows: &[Rc<Row>],
    name: &str,
    parts: &[&[&str]],
    order: &(&[&'static str], &[&str]),
    order_now: bool,
) {
    let window = scene.window().clone();
    let filter = BoardFilter { states: order.0.iter().copied().collect(), ..BoardFilter::default() };
    let inputs = OrderInputs { filter, ..OrderInputs::default() };
    let order = BoardOrder { inputs, pins: order.1.iter().map(ToString::to_string).collect() };
    let parts: Vec<_> = parts.iter().map(|part| rows_of(rows, part)).collect();
    let held = window.hold_board_parts(&parts.concat(), parts, order, order_now);
    let gap = |row: &Row| row.get(ORDER_GAP).and_then(Value::as_i64).unwrap_or(0);
    let mut lines: Vec<_> =
        held.iter().map(|part| words(part.iter().map(|row| format!("{}+{}", row.text("id"), gap(row))))).collect();
    window.state().cards.column_parts.replace(held);
    let hold = &window.state().hold;
    let [is_pending, has_timer, is_started] =
        [hold.is_pending.get(), hold.timer.is_set(), hold.started.get().is_some()].map(i32::from);
    lines.push(format!("pending {is_pending} timer {has_timer} started {is_started}"));
    say(scene, name, lines);
}

/// The sessions of the first list: a session that goes away later is still in the new order.
fn rows_of(rows: &[Rc<Row>], ids: &[&str]) -> Vec<Rc<Row>> {
    ids.iter().map(|id| rows.iter().find(|row| row.text("id") == *id).unwrap().clone()).collect()
}

fn python_guard(window: &SwitchboardWindow) -> String {
    window.state().hold.press_guard.borrow().clone().unwrap_or("None".into())
}

pub fn the_hold_of_the_order_is_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = open_cards("the hold of the order", 0, 5);
    let window = scene.window().clone();
    let hold = &window.state().hold;
    let rows: Vec<_> = window.state().cards.column_parts.borrow().iter().flatten().cloned().collect();
    let motion = gtk::EventControllerMotion::new();
    let first: &[&[&str]] = &[&["s0", "s1", "s2"], &["s3", "s4"]];
    let other: &[&[&str]] = &[&["s4", "s0", "s1"], &["s2", "s3"]];
    let all: (&[&str], &[&str]) = (&[], &[]);
    let idle: &[&str] = &["idle"];
    let moved: (&[&str], &[&str]) = (idle, &["s2", "s0"]);
    show_order(&mut scene, &rows, "first", first, &all, false);
    show_order(&mut scene, &rows, "no pointer", other, &all, false);
    window.board_pointer_motion(&motion, 50.0, 10.0);
    show_order(&mut scene, &rows, "held", first, &all, false);
    let mut list = Row::clone(window.state().refresh.dashboard.borrow().as_ref().unwrap());
    list["threads"].as_array_mut().unwrap().retain(|row| !["s4", "s1"].contains(&row["id"].as_str().unwrap()));
    window.state().refresh.dashboard.replace(Some(list.into()));
    show_order(&mut scene, &rows, "held with gaps", first, &all, false);
    show_order(&mut scene, &rows, "a second gap", first, &all, false);
    show_order(&mut scene, &rows, "now", first, &all, true);
    show_order(&mut scene, &rows, "changed filter", first, &(idle, &[]), false);
    show_order(&mut scene, &rows, "a new pin", other, &(idle, &["s0"]), false);
    show_order(&mut scene, &rows, "two pins", first, &(idle, &["s0", "s2"]), false);
    show_order(&mut scene, &rows, "a pin move", first, &moved, false);
    let _ = window.window_key(gdk::Key::F5, NONE);
    show_order(&mut scene, &rows, "after a key", other, &moved, false);
    window.board_pointer_motion(&motion, 60.0, 10.0);
    show_order(&mut scene, &rows, "held again", first, &moved, false);
    window.release_order_hold();
    say(&mut scene, "released", [python_guard(&window), truth(hold.is_pending.get())]);
    window.board_pointer_motion(&motion, 60.0, 10.0);
    say(&mut scene, "the same place", [python_guard(&window)]);
    window.board_pointer_motion(&motion, 246.0, 10.0);
    show_order(&mut scene, &rows, "held at a divider", other, &moved, false);
    hold.seconds.set(0.05);
    window.cancel_order_hold();
    let shown = window.state().cards.column_parts.borrow().clone();
    let is_first = shown == first.iter().map(|part| rows_of(&rows, part)).collect::<Vec<_>>();
    show_order(&mut scene, &rows, "a short hold", if is_first { other } else { first }, &moved, false);
    wait_until(|| !hold.timer.is_set());
    say(&mut scene, "over", [format!("'{}'", python_guard(&window)), truth(hold.is_pending.get())]);
    window.board_pointer_leave();
    say(&mut scene, "left", [python_guard(&window), truth(hold.is_pointer_inside.get())]);
    drop(window);
    scene.close();
}
