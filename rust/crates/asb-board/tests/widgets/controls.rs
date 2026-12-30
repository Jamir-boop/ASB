//! The controls of the board over time, ported from the tests of the toolbar, the filters, the zoom, the order hold, and the keys in
//! test/asb_native_test.py and test/asb_native_logic_test.py.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use adw::prelude::*;
use asb_board::board::copy::Copy;
use asb_board::board::filters::FilterRow;
use asb_board::board::geometry::{end_frame_sync, grown_card_heights};
use asb_board::board::render::RenderOptions;
use asb_board::board::window::SwitchboardWindow;
use asb_board::logic::layout_file::{BoardLayout, BoardView, read_layout};
use asb_board::logic::row::RowRead;
use asb_board::ui::columns::SessionColumn;
use asb_board::ui::host::Card;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::harness::{
    accessible_text, animate, card, chip, clear_focus, filter_row, focus, node, pinned, png, popover, run_for, settle,
    threads, three_machines, wait_until,
};
use crate::window::{Board, NOW, assert_window_ends, row, sessions, texts};

const NONE: gdk::ModifierType = gdk::ModifierType::empty();
const CONTROL: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;

pub fn name_of(widget: &impl IsA<gtk::Widget>) -> String {
    accessible_text(widget.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).unwrap_or_default()
}

fn is_expanded(widget: &gtk::Button, is_expanded: bool) -> bool {
    use glib::translate::{ToGlibPtr, from_glib_full};
    // The call only reads the widget. It gives the real value, or nothing when the value is this one.
    #[allow(unsafe_code)]
    let other: Option<glib::GString> = unsafe {
        from_glib_full(gtk::ffi::gtk_test_accessible_check_state(
            widget.upcast_ref::<gtk::Accessible>().to_glib_none().0,
            gtk::ffi::GTK_ACCESSIBLE_STATE_EXPANDED,
            i32::from(is_expanded),
        ))
    };
    other.is_none()
}

pub fn children(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    std::iter::successors(widget.first_child(), WidgetExt::next_sibling).collect()
}

fn resize(window: &SwitchboardWindow, width: i32) {
    window.set_default_size(width, 400);
    wait_until(|| window.width() == width);
    window.check_geometry();
    settle(window);
}

fn profiles(window: &SwitchboardWindow) -> Vec<String> {
    window.state().filters.filter.borrow().profiles.iter().cloned().collect()
}

fn states(window: &SwitchboardWindow) -> Vec<&'static str> {
    window.state().filters.filter.borrow().states.iter().copied().collect()
}

fn chip_keys(window: &SwitchboardWindow) -> Vec<String> {
    window.state().filters.chip_widgets.borrow().iter().map(|chip| chip.key.clone()).collect()
}

fn visible_ids(window: &SwitchboardWindow) -> Vec<String> {
    let mut ids: Vec<_> = window.visible_rows().iter().map(|row| row.text("id").to_owned()).collect();
    ids.sort();
    ids
}

fn check(window: &SwitchboardWindow, action: &str) -> gtk::CheckButton {
    filter_row(window, action).unwrap().downcast().unwrap()
}

// The toolbar

pub fn toolbar_c_one_row_corners_search_filters_and_no_counters() {
    let board = Board::shown();
    let (window, widgets) = (&board.window, board.window.widgets());
    board.take_list(json!({ "threads": threads(8) }));
    // Exactly two pills: Drawer and Filters. No app, Pending, or Working pills.
    let pills = [widgets.drawer_only.upcast_ref::<gtk::Widget>(), widgets.filters_pill.upcast_ref()];
    assert_eq!(children(&widgets.toolbar_strip).iter().collect::<Vec<_>>(), pills);
    assert!(window.state().filters.popover.borrow().is_none());
    window.open_filters_popover();
    settle(window);
    assert!(popover(window).child().is_some());
    // The end of the popover gives the focus back to the pill.
    popover(window).popdown();
    settle(window);
    assert_eq!(focus(window).as_ref(), Some(widgets.filters_pill.upcast_ref()));
    let end_place = || {
        let place = widgets.toolbar_end.compute_bounds(&widgets.tools).unwrap();
        (place.x().round(), place.y().round(), place.x() + place.width())
    };
    for width in [520, 680, 1182] {
        resize(window, width);
        let is_wide = width >= 680;
        let controls: [&gtk::Widget; 6] = [
            pills[0],
            pills[1],
            widgets.menu_button.upcast_ref(),
            widgets.window_controls.upcast_ref(),
            widgets.search_button.upcast_ref(),
            window.pages().refresh_button.upcast_ref(),
        ];
        let shown = controls.iter().take(if is_wide { 6 } else { 5 }).filter(|control| control.get_visible());
        let tallest = shown.map(|control| control.measure(gtk::Orientation::Vertical, -1).1).max().unwrap();
        let margins = widgets.tools.margin_top() + widgets.tools.margin_bottom();
        assert!(widgets.window_handle.height() <= tallest + margins, "{width}");
        let rows = pills.map(|pill| pill.compute_bounds(&widgets.toolbar_strip).unwrap().y().round());
        assert_eq!(rows[0], rows[1]);
        assert!(widgets.app_mark.get_visible() && widgets.search_button.get_visible());
        let is_in_toolbar = window.pages().refresh_button.parent().as_ref() == Some(widgets.toolbar_end.upcast_ref());
        assert_eq!(is_in_toolbar, is_wide);
        let before = end_place();
        assert!((before.2 - widgets.tools.width() as f32).abs() <= 1.0);
        window.open_search_from_preferences();
        settle(window);
        assert!(widgets.search.is_mapped() && focus(window).unwrap().is_ancestor(&widgets.search));
        widgets.search.set_text("cx: example");
        widgets.search.emit_stop_search();
        settle(window);
        assert_eq!(widgets.search.text(), "");
        assert_eq!(end_place(), before);
    }
    // Chips: Pending, states, and archived. No digits in the names.
    window.set_filter(&FilterRow::Pending, true);
    window.state().filters.filter.borrow_mut().states = ["idle", "waiting"].into();
    window.set_filter(&FilterRow::Archive, true);
    assert_eq!(chip_keys(window), ["pending", "state:waiting", "state:idle", "archive"]);
    for chip in window.state().filters.chip_widgets.borrow().iter() {
        assert!(!chip.name.text().contains(|letter: char| letter.is_ascii_digit()));
    }
    // A chip click removes only its value, and Delete too.
    chip(window, "state:idle").emit_clicked();
    assert_eq!((states(window), chip_keys(window).contains(&"state:idle".into())), (vec!["waiting"], false));
    chip(window, "state:waiting").grab_focus();
    assert!(window.chip_key(gdk::Key::Delete, "state:waiting").is_stop());
    assert_eq!(states(window), [""; 0]);
    // Pending turns Drawer off and the reverse.
    window.set_filter(&FilterRow::Pending, true);
    assert!(!widgets.drawer_only.is_active());
    widgets.drawer_only.set_active(true);
    assert!(!window.state().filters.filter.borrow().pending_only);
    assert!(!chip_keys(window).contains(&"pending".into()));
    // The search keeps its 240 px field at wide widths too.
    resize(window, 1040);
    assert!(window.state().geometry.is_wide.get());
    window.open_search();
    settle(window);
    assert!(widgets.search.width() >= 240);
    assert!(window.clear_search());
}

pub fn only_the_board_of_the_tray_opens_its_search() {
    let board = Board::shown();
    let widgets = board.window.widgets();
    board.window.set_visible(false);
    board.event("search", "another-board");
    assert!(!board.window.is_visible() && !widgets.search_row.reveals_child());
    board.event("search", &board.client());
    assert!(board.window.is_visible() && widgets.search_row.reveals_child());
    settle(&board.window);
    assert!(focus(&board.window).unwrap().is_ancestor(&widgets.search));
}

// The filters

/// The highest alpha of the button in the picture of its line: 0 when it does not show
pub fn ink(line: &gtk::Widget, button: &gtk::Widget) -> u8 {
    let Some(node) = node(line) else { return 0 };
    let place = button.compute_bounds(line).unwrap();
    let corner = line.compute_bounds(&line.parent().unwrap()).unwrap();
    let view = [corner.x() + place.x(), corner.y() + place.y(), place.width(), place.height()].map(f32::round);
    let texture = gdk::Texture::from_bytes(&png(Some(node), view)).unwrap();
    let mut pixels = vec![0; (texture.width() * texture.height() * 4) as usize];
    texture.download(&mut pixels, texture.width() as usize * 4);
    pixels.chunks(4).map(|pixel| pixel[3]).max().unwrap()
}

pub fn filter_only_button_shows_one_profile_and_keeps_the_popover_open() {
    let board = Board::shown();
    let window = &board.window;
    board.take_list(three_machines());
    {
        let mut filter = window.state().filters.filter.borrow_mut();
        filter.states = ["idle"].into();
        filter.archived = true;
        filter.profiles = ["|codex".to_owned(), "studio|codex".to_owned()].into();
    }
    window.filter_changed();
    window.open_filters_popover();
    settle(window);
    let work = check(window, "profile:laptop|work");
    let (line, only) = (work.parent().unwrap(), work.next_sibling().and_downcast::<gtk::Button>().unwrap());
    // The Only button is a sibling of the check, never inside it; it takes its width also while it is not shown.
    assert!(work.hexpands() && only.has_css_class("asb-filter-only") && only.has_css_class("flat") && only.width() > 0);
    assert_eq!(name_of(&only), "Show only Work");
    // The app row has no Only button; each profile row has one.
    assert!(
        !check(window, "app:laptop:claude-desktop-code").parent().unwrap().last_child().unwrap().is::<gtk::Button>()
    );
    for (row, widget) in window.state().filters.popover_rows.borrow().iter() {
        if matches!(row, FilterRow::Profile(_)) {
            assert!(widget.next_sibling().unwrap().has_css_class("asb-filter-only"));
        }
    }
    gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
    check(window, "profile:|codex").grab_focus();
    settle(window);
    assert_eq!(ink(&line, only.upcast_ref()), 0);
    // By keyboard: the Only button shows while its row has the focus, and is the next focus stop after its check.
    assert!(work.grab_focus());
    settle(window);
    assert!(ink(&line, only.upcast_ref()) > 0);
    assert!(window.filter_popover_key(gdk::Key::Down, NONE).is_stop());
    assert_eq!(focus(window).as_ref(), Some(only.upcast_ref()));
    let renders = window.state().cards.renders.get();
    only.emit_clicked();
    assert_eq!(window.state().cards.renders.get(), renders + 1);
    let is_archived = window.state().filters.filter.borrow().archived;
    assert_eq!((profiles(window), states(window), is_archived), (vec!["laptop|work".into()], vec!["idle"], true));
    assert!(popover(window).get_visible() && work.is_active());
    assert!(!check(window, "profile:|codex").is_active() && !check(window, "profile:studio|codex").is_active());
    assert!(check(window, "app:laptop:claude-desktop-code").is_inconsistent());
    assert_eq!(visible_ids(window), ["r1"]);
}

pub fn filter_machine_sections_fold_and_the_board_keeps_the_fold() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("layout.json");
    // A machine that left the group is dropped at the next save.
    std::fs::write(&path, r#"{"version": 1, "columnWidth": 240, "foldedMachines": ["gone"]}"#).unwrap();
    let open = || {
        let board = Board::new(false, |start| start.layout_path = path.clone());
        board.window.present();
        board.wait();
        board.take_list(three_machines());
        board.window.open_filters_popover();
        settle(&board.window);
        board
    };
    let saved = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap()["foldedMachines"].clone();
    let board = open();
    let window = &board.window;
    let heads = window.state().filters.machine_heads.borrow().clone();
    assert_eq!(heads.iter().map(|head| head.machine.as_str()).collect::<Vec<_>>(), ["", "laptop", "studio"]);
    let [_, laptop, studio] = &heads[..] else { panic!() };
    assert_eq!((name_of(&laptop.button), laptop.count.label().as_str()), ("Laptop".into(), "4"));
    assert_eq!(studio.count.label(), "1");
    assert_eq!(laptop.chevron.icon_name().unwrap(), "pan-down-symbolic");
    assert!(is_expanded(&laptop.button, true) && laptop.button.is_focusable());
    assert!(laptop.rows.iter().all(WidgetExt::get_visible));
    check(window, "profile:laptop|home").set_active(true);
    assert_eq!(laptop.count.label(), "1 of 4");
    laptop.button.emit_clicked();
    // Four profile rows and the row of the Claude Desktop Code app.
    assert_eq!(laptop.rows.len(), 5);
    assert!(!laptop.rows.iter().any(WidgetExt::get_visible) && studio.rows.iter().all(WidgetExt::get_visible));
    assert_eq!(laptop.chevron.icon_name().unwrap(), "pan-end-symbolic");
    assert!(is_expanded(&laptop.button, false));
    assert_eq!(saved(), json!(["laptop"]));
    assert_eq!(profiles(window), ["laptop|home"]);
    assert!(popover(window).get_visible());
    drop(board);
    // A new board with the same layout file starts with Laptop folded.
    let board = open();
    assert_eq!(board.window.state().layout.borrow().folded_machines, ["laptop"]);
    let laptop = board.window.state().filters.machine_heads.borrow()[1].clone();
    assert!(!laptop.rows.iter().any(WidgetExt::get_visible) && is_expanded(&laptop.button, false));
    laptop.button.emit_clicked();
    assert!(laptop.rows.iter().all(WidgetExt::get_visible) && is_expanded(&laptop.button, true));
    assert_eq!(saved(), Value::Null);
}

pub fn filter_popover_with_one_machine_has_no_fold_header() {
    let board = Board::shown();
    let window = &board.window;
    window.open_filters_popover();
    settle(window);
    assert!(window.state().filters.machine_heads.borrow().is_empty());
    assert!(check(window, "profile:|codex").next_sibling().unwrap().get_visible());
    let names = texts(popover(window).upcast_ref());
    assert!(!names.contains(&"This machine".into()), "{names:?}");
}

pub fn the_filters_popover_closes_when_the_focus_or_the_window_goes() {
    let board = Board::shown();
    let (window, pill) = (&board.window, &board.window.widgets().filters_pill);
    let open = || {
        window.present();
        wait_until(|| window.is_active());
        window.open_filters_popover();
        settle(window);
        let focused = focus(window).unwrap().ancestor(gtk::Popover::static_type());
        assert_eq!(focused.as_ref(), Some(popover(window).upcast_ref()));
        assert!(!pill.has_tooltip());
    };
    let wait_for_close = || {
        wait_until(|| !popover(window).get_visible());
        assert!(pill.has_tooltip());
    };
    open();
    window.widgets().menu_button.grab_focus();
    wait_for_close();
    assert_ne!(focus(window).as_ref(), Some(pill.upcast_ref()));
    open();
    let other = gtk::Window::new();
    other.present();
    wait_for_close();
    other.destroy();
    open();
    window.set_visible(false);
    wait_for_close();
    open();
    pill.emit_clicked();
    wait_for_close();
    assert_eq!(focus(window).as_ref(), Some(pill.upcast_ref()));
    open();
    window.close();
    assert!(!popover(window).get_visible());
}

/// The strip shows the newest chip after each way to close the popover, also when the move of the focus closes it.
pub fn the_newest_chip_is_in_view_after_each_close_of_the_filters_popover() {
    let board = Board::shown();
    let window = &board.window;
    resize(window, 420);
    window.present();
    wait_until(|| window.is_active());
    let ways: [(&str, &dyn Fn()); 4] = [
        ("close", &|| window.close_filters_popover()),
        ("search", &|| {
            window.widgets().search_button.grab_focus();
        }),
        ("menu", &|| {
            window.widgets().menu_button.grab_focus();
        }),
        ("chip", &|| {
            chip(window, "state:working").grab_focus();
        }),
    ];
    for has_old_chip in [false, true] {
        let places = ways.map(|(name, leave)| {
            animate(false);
            window.set_filter(&FilterRow::State("working"), true);
            window.set_filter(&FilterRow::Profile("|codex".into()), has_old_chip);
            settle(window);
            window.open_filters_popover();
            settle(window);
            check(window, "profile:|codex").set_active(false);
            for action in ["pending", "state:idle", "state:waiting"] {
                check(window, action).set_active(true);
            }
            // With no frame just before, the layout of the new chips comes before the scroll of the strip, as after a real click.
            run_for(100);
            leave();
            wait_until(|| !popover(window).get_visible());
            settle(window);
            let keys = chip_keys(window);
            assert_eq!(children(&window.widgets().chip_box).len(), keys.len(), "{name} {has_old_chip}");
            let place = window.widgets().toolbar_scroll.hadjustment().value();
            window.reset_view();
            clear_focus(window);
            settle(window);
            (keys, place)
        });
        assert!(places[0].1 > 0.0, "{places:?}");
        assert!(places.iter().all(|place| *place == places[0]), "{has_old_chip} {places:?}");
    }
}

/// A press at a point of the window with each gesture that takes it first
fn press(window: &SwitchboardWindow, [x, y]: [f32; 2]) {
    let controllers: Vec<_> = window.observe_controllers().iter::<glib::Object>().map(Result::unwrap).collect();
    for gesture in controllers.into_iter().filter_map(|controller| controller.downcast::<gtk::GestureClick>().ok()) {
        if gesture.button() == 0 && gesture.propagation_phase() == gtk::PropagationPhase::Capture {
            gesture.emit_by_name::<()>("pressed", &[&1i32, &f64::from(x), &f64::from(y)]);
        }
    }
}

pub fn a_press_closes_the_filters_popover_only_outside_its_body_and_its_pill() {
    let board = Board::shown();
    let (window, widgets) = (&board.window, board.window.widgets());
    let middle = |widget: &gtk::Widget| {
        let center = widget.compute_bounds(window).unwrap().center();
        [center.x(), center.y()]
    };
    window.open_filters_popover();
    wait_until(|| popover(window).is_mapped());
    settle(window);
    let body = children(&popover(window)).into_iter().find(|part| part.css_name() == "contents").unwrap();
    let inside = middle(&body);
    for place in [inside, middle(widgets.filters_pill.upcast_ref())] {
        press(window, place);
        assert!(popover(window).get_visible());
    }
    press(window, middle(widgets.search_button.upcast_ref()));
    assert!(!popover(window).get_visible());
    settle(window);
    // The popover opens, and its place gets a press before it maps again.
    window.open_filters_popover();
    press(window, inside);
    assert!(popover(window).get_visible());
}

pub fn escape_resets_filters_but_editing_and_popover_escape_do_not() {
    let board = Board::shown();
    let window = &board.window;
    let (widgets, filters) = (window.widgets(), &window.state().filters);
    let press = |key| window.window_key(key, NONE).is_stop();
    let renders = || window.state().cards.renders.get();
    let is_reset = || {
        let filter = filters.filter.borrow();
        !window.filters_active()
            && !filter.drawer_only
            && !filters.shows_all_cards.get()
            && !widgets.drawer_only.is_active()
    };
    // Filters alone, All cards alone, and Drawer alone also make Escape reset.
    let changes: [&dyn Fn(); 6] = [
        &|| filters.filter.borrow_mut().pending_only = true,
        &|| filters.filter.borrow_mut().states = ["working"].into(),
        &|| filters.filter.borrow_mut().profiles = ["|codex".to_owned()].into(),
        &|| filters.filter.borrow_mut().archived = true,
        &|| filters.shows_all_cards.set(true),
        &|| widgets.drawer_only.set_active(true),
    ];
    for change in changes {
        change();
        window.filter_changed();
        settle(window);
        assert!(widgets.search.text().is_empty() && !filters.is_search_expanded.get() && !is_reset());
        let count = renders();
        assert!(press(gdk::Key::Escape) && is_reset());
        settle(window);
        assert_eq!(renders(), count + 1);
    }
    let set_all = || {
        *filters.filter.borrow_mut() = Default::default();
        let mut filter = filters.filter.borrow_mut();
        filter.pending_only = true;
        filter.archived = true;
        filter.states = ["waiting"].into();
        filter.profiles = ["|codex".to_owned()].into();
        filters.shows_all_cards.set(true);
    };
    set_all();
    let kept = filters.filter.borrow().clone();
    let is_kept = || *filters.filter.borrow() == kept && filters.shows_all_cards.get();
    clear_focus(window);
    assert!(press(gdk::Key::a) && press(gdk::Key::c) == focus(window).is_none());
    assert_eq!(widgets.search.text(), "a");
    // The popovers take their Escape first, and the filters and the text stay.
    window.open_filters_popover();
    settle(window);
    assert!(!press(gdk::Key::Escape));
    assert!(window.filter_popover_key(gdk::Key::Escape, NONE).is_stop() && !popover(window).get_visible());
    assert!(widgets.search.text() == "a" && is_kept());
    widgets.menu_button.popup();
    settle(window);
    assert!(!press(gdk::Key::Escape));
    widgets.menu_button.popdown();
    settle(window);
    assert!(widgets.search.text() == "a" && is_kept());
    window.open_search();
    settle(window);
    let count = renders();
    assert!(press(gdk::Key::Escape) && is_reset());
    assert!(widgets.search.text().is_empty() && !widgets.search_row.reveals_child());
    settle(window);
    // One render for the filters, and one when the hidden search row gives its height back to the cards.
    assert_eq!(renders(), count + 2);
    assert!(!press(gdk::Key::Escape));
}

pub fn a_filter_dot_drops_a_peer_color_that_is_not_a_color() {
    let board = Board::shown();
    let window = &board.window;
    // A group member can send this color; the filter model has it.
    board.take_list(three_machines());
    let model = window.state().filters.model.borrow().clone();
    assert!(model[1].apps.iter().flat_map(|app| &app.profiles).any(|profile| profile.color.contains("window")));
    window.open_filters_popover();
    let dot = |action: &str| {
        let parts = children(&check(window, action).child().unwrap());
        parts.into_iter().find(|part| part.has_css_class("asb-chip-dot")).unwrap()
    };
    assert!(!dot("profile:laptop|home").get_visible());
    assert!(!dot("profile:laptop|home").css_classes().iter().any(|name| name.starts_with("asb-badge")));
    assert!(dot("profile:laptop|work").get_visible());
    assert!(dot("profile:laptop|work").css_classes().iter().any(|name| name.starts_with("asb-badge")));
}

pub fn pending_and_drawer_are_exclusive_and_states_need_no_pill_sync() {
    let board = Board::shown();
    let (window, drawer) = (&board.window, &board.window.widgets().drawer_only);
    board.take_list(json!({ "threads": [
        { "id": "codex-working", "provider": "codex", "state": "working", "pending": true },
        { "id": "claude-working", "provider": "claude-desktop-code", "state": "working", "pending": true },
        { "id": "codex-active", "provider": "codex", "state": "working" },
        { "id": "codex-idle", "provider": "codex", "state": "idle", "pending": true },
        { "id": "archived", "provider": "codex", "state": "working", "pending": true, "archived": true },
    ] }));
    let filters = &window.state().filters.filter;
    let set = |is_pending| window.set_filter(&FilterRow::Pending, is_pending);
    set(true);
    drawer.set_active(true);
    assert!(!filters.borrow().pending_only && filters.borrow().drawer_only);
    set(true);
    assert!(!drawer.is_active() && filters.borrow().pending_only && !filters.borrow().drawer_only);
    set(false);
    assert_eq!(visible_ids(window), ["claude-working", "codex-active", "codex-idle", "codex-working"]);
    set(true);
    assert_eq!(visible_ids(window), ["claude-working", "codex-idle", "codex-working"]);
    filters.borrow_mut().states = ["working"].into();
    assert_eq!(visible_ids(window), ["claude-working", "codex-active", "codex-idle", "codex-working"]);
    set(false);
    assert_eq!(visible_ids(window), ["claude-working", "codex-active", "codex-working"]);
    filters.borrow_mut().states = ["idle", "working"].into();
    assert_eq!(visible_ids(window), ["claude-working", "codex-active", "codex-idle", "codex-working"]);
}

// The sizes and the zoom

pub fn realize_disables_x11_frame_feedback_only_on_composited_displays() {
    for (has_api, is_composited) in [(true, true), (true, false), (false, true)] {
        let (ends, asked) = (Cell::new(0), Cell::new(0));
        let end = has_api.then_some(|| ends.set(ends.get() + 1));
        end_frame_sync(end, || {
            asked.set(asked.get() + 1);
            is_composited
        });
        assert_eq!((ends.get(), asked.get()), (i32::from(has_api && is_composited), i32::from(has_api)));
    }
    let board = Board::new(false, |_| {});
    let geometry = &board.window.state().geometry;
    assert!(geometry.surface.borrow().is_none());
    board.window.present();
    assert_eq!(geometry.surface.borrow().as_ref().map(|(surface, _)| surface), board.window.surface().as_ref());
    assert!(geometry.idle.is_set());
    // The surface of X11 has the call.
    assert_eq!(grown_card_heights(|size| size - 10), [22 + 3, 68 + 2 * 3 + 2]);
}

thread_local! {
    static ANNOUNCED: RefCell<Vec<(String, gtk::ffi::GtkAccessibleAnnouncementPriority)>> = RefCell::default();
}

/// Takes the place of the function of GTK in this program: GTK keeps no announcement that a test could read.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
unsafe extern "C" fn gtk_accessible_announce(
    _widget: *mut gtk::ffi::GtkAccessible,
    message: *const std::ffi::c_char,
    priority: gtk::ffi::GtkAccessibleAnnouncementPriority,
) {
    // The caller gives a text that ends with a NUL.
    let message = unsafe { std::ffi::CStr::from_ptr(message) }.to_string_lossy().into_owned();
    ANNOUNCED.with_borrow_mut(|announced| announced.push((message, priority)));
}

thread_local! {
    /// The keys that a test holds, for the events that it makes itself
    pub static HELD_KEYS: Cell<gtk::gdk::ffi::GdkModifierType> = const { Cell::new(0) };
}

/// Takes the place of the function of GTK in this program: an event from a test has no keys in GTK.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
unsafe extern "C" fn gtk_event_controller_get_current_event_state(
    controller: *mut gtk::ffi::GtkEventController,
) -> gtk::gdk::ffi::GdkModifierType {
    // The caller gives a controller, and its event lives until the end of the event.
    let state = unsafe {
        let event = gtk::ffi::gtk_event_controller_get_current_event(controller);
        if event.is_null() { 0 } else { gtk::gdk::ffi::gdk_event_get_modifier_state(event) }
    };
    state | HELD_KEYS.get()
}

pub fn zoom_badge_shows_the_level_rings_on_each_change_and_hides_after_a_reset() {
    ANNOUNCED.take();
    let board = Board::shown();
    let (window, badge) = (&board.window, &board.window.widgets().zoom_badge);
    resize(window, 900);
    let press = |key| window.window_key(key, CONTROL).is_stop();
    let is_ringed = || badge.has_css_class("asb-zoom-ring");
    // At 100% the badge hides; it is the first button of the toolbar end, left of Refresh, with the look of a toolbar button.
    assert!(!badge.get_visible() && badge.prev_sibling().is_none() && badge.has_css_class("asb-toolbar-button"));
    assert_eq!(badge.next_sibling().as_ref(), Some(window.pages().refresh_button.upcast_ref()));
    assert_eq!(badge.tooltip_text().unwrap(), "Reset zoom to 100% (Ctrl+0)");
    let assert_shown = |label: &str, has_ring: bool| {
        assert_eq!((badge.get_visible(), badge.label().unwrap().as_str(), is_ringed()), (true, label, has_ring));
        assert_eq!(name_of(badge), format!("Zoom {label}. Reset to 100%"));
    };
    let wait_for_ring_to_end = |started: Instant, milliseconds: u64| {
        wait_until(|| !is_ringed());
        let time = started.elapsed();
        assert!(time >= Duration::from_millis(milliseconds - 20), "the ring ended after {time:?}");
    };
    // Ctrl+plus shows 110% with the ring; a new step in that time starts the 400 ms again.
    assert!(press(gdk::Key::plus));
    assert_shown("110%", true);
    run_for(200);
    let started = Instant::now();
    assert!(press(gdk::Key::plus));
    assert_shown("125%", true);
    wait_for_ring_to_end(started, 400);
    assert_shown("125%", false);
    let medium = gtk::ffi::GTK_ACCESSIBLE_ANNOUNCEMENT_PRIORITY_MEDIUM;
    assert_eq!(ANNOUNCED.take(), ["Zoom 110%", "Zoom 125%"].map(|text| (text.to_owned(), medium)));
    // A click resets to 100%: 100% with the ring for 1.5 s, then the badge hides.
    let started = Instant::now();
    badge.emit_clicked();
    assert_eq!(window.state().board_zoom(), 100);
    assert_shown("100%", true);
    settle(window);
    let size = || (badge.width(), badge.height(), badge.pango_context().font_description().unwrap().size());
    let reset_size = size();
    wait_for_ring_to_end(started, 1500);
    assert!(!badge.get_visible());
    // Ctrl+0 also resets. A step before its end cancels the hide.
    window.state().geometry.zoom_reset_ms.set(100);
    assert!(press(gdk::Key::minus));
    wait_until(|| !is_ringed());
    assert_shown("90%", false);
    assert!(press(gdk::Key::_0));
    assert_shown("100%", true);
    let started = Instant::now();
    assert!(press(gdk::Key::plus));
    assert_shown("110%", true);
    wait_for_ring_to_end(started, 400);
    assert_shown("110%", false);
    assert!(press(gdk::Key::_0));
    wait_until(|| !badge.get_visible());
    window.state().geometry.zoom_reset_ms.set(1500);
    // Enter or Space on the badge activates it as a click.
    window.set_board_zoom(150);
    badge.activate();
    wait_until(|| window.state().board_zoom() == 100);
    assert_shown("100%", true);
    // The board zoom does not change the size of the badge.
    window.set_board_zoom(200);
    assert_shown("200%", true);
    settle(window);
    assert_eq!(size(), reset_size);
    // It never covers the window controls and still shows at the narrowest toolbar.
    for width in [900, 400, 300, 160] {
        window.set_default_size(width, 600);
        settle(window);
        window.check_geometry();
        settle(window);
        assert!(badge.is_mapped() && badge.width() > 0);
        let [badge, controls] = [badge.upcast_ref::<gtk::Widget>(), window.widgets().window_controls.upcast_ref()]
            .map(|widget| widget.compute_bounds(window).unwrap());
        assert!(badge.x() >= 0.0 && badge.x() + badge.width() <= controls.x(), "{width}");
        assert!(controls.x() + controls.width() <= window.width() as f32, "{width}");
    }
}

pub fn sounds_preference_is_on_by_default_and_saves_off() {
    let board = Board::new(false, |_| {});
    let (window, path) = (&board.window, board.folder.path().join("layout.json"));
    let pages = window.pages();
    let setting = &pages.sounds_setting;
    let saved = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap();
    let is_on = || window.state().layout.borrow().sounds;
    // The switch is the row after Background counts in the same list.
    assert_eq!(setting.prev_sibling().as_ref(), Some(pages.background_counts_setting.upcast_ref()));
    assert_eq!((setting.title().as_str(), setting.is_active(), is_on()), ("Sounds", true, true));
    setting.set_active(false);
    assert!(!is_on());
    assert_eq!(saved()["sounds"], json!(false));
    setting.set_active(true);
    assert!(is_on());
    assert!(saved().get("sounds").is_none());
}

pub fn each_save_keeps_the_other_options_and_a_reset_keeps_all_but_the_width() {
    let board = Board::new(false, |start| {
        let saved = r#"{"version": 1, "columnWidth": 320, "view": "comfortable", "cardLimit": 200, "copyKind": "name", "pet": "cat",
            "muteFor": "8h", "drawerFor": "1d", "backgroundCounts": true, "sounds": false, "foldedMachines": ["one"], "showAppPills": true}"#;
        std::fs::write(&start.layout_path, saved).unwrap();
    });
    let window = &board.window;
    let path = board.folder.path().join("layout.json");
    let read = || read_layout(&path).unwrap();
    let mut expected = BoardLayout { column_width: 320, ..read() };
    assert_eq!((expected.card_limit, expected.pet, expected.mute_for, expected.sounds), (200, "cat", "8h", false));
    window.save_width();
    assert_eq!(read(), expected);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("showAppPills"));
    window.reset_width();
    expected.column_width = 240;
    assert_eq!((read(), window.pages().width_control.value_as_int()), (expected.clone(), 240));
    window.change_copy_kind("absolute");
    expected.copy_kind = "absolute";
    assert!(window.change_pet("off"));
    expected.pet = "off";
    window.change_mute_for("1h", false);
    window.change_mute_for("8h", true);
    (expected.mute_for, expected.drawer_for) = ("1h", "8h");
    window.state().filters.shows_all_cards.set(true);
    window.pages().card_limit_setting.set_selected(1);
    expected.card_limit = 100;
    assert!(!window.state().filters.shows_all_cards.get());
    assert_eq!((read(), window.state().layout.borrow().clone()), (expected.clone(), expected.clone()));
    // A failed save keeps the old choice and shows the error.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    window.change_copy_kind("name");
    assert_eq!(window.state().layout.borrow().copy_kind, "absolute");
    let error = window.pages().layout_error.label();
    assert!(error.starts_with("[Errno 21] Is a directory"), "{error}");
    assert_eq!(window.widgets().notice.label(), error);
    window.pages().card_limit_setting.set_selected(4);
    assert_eq!((window.state().layout.borrow().card_limit, window.pages().card_limit_setting.selected()), (100, 1));
    assert!(window.pages().card_limit_error.label().starts_with("[Errno 21]"));
    std::fs::remove_dir(&path).unwrap();
    window.change_copy_kind("name");
    assert_eq!((read().copy_kind, window.pages().layout_error.label().as_str()), ("name", ""));
}

// The cards

/// A board with cards that need a horizontal scroll
fn board_with_cards(view: u32) -> Board {
    let board = Board::shown();
    resize(&board.window, 620);
    board.window.pages().view_filter.set_selected(view);
    place_cards(&board, 0);
    board.rest();
    board
}

/// 100 cards, that start with this one
fn place_cards(board: &Board, first: usize) {
    // The next read of the list gives the empty one of the engine.
    board.window.state().refresh.timer.stop();
    board.take_list(pinned((0..100).map(|index| (index + first) % 100)));
}

pub fn the_view_choice_changes_the_cards_and_is_saved() {
    let board = Board::shown();
    let window = &board.window;
    for (choice, view) in [(1, BoardView::Comfortable), (0, BoardView::Compact)] {
        window.pages().view_filter.set_selected(choice);
        assert_eq!(window.has_css_class("asb-comfortable"), view == BoardView::Comfortable);
        assert_eq!(read_layout(&board.folder.path().join("layout.json")).unwrap().view, view);
    }
}

pub fn the_pointer_on_the_drawer_pill_lights_the_cards_in_the_drawer() {
    let board = Board::shown();
    let window = &board.window;
    let row = |id: &str, drawer: bool| json!({ "id": id, "provider": "codex", "state": "idle", "drawer": drawer });
    board.take_list(json!({ "threads": [row("in", true), row("out", false)] }));
    let lit = || ["in", "out"].map(|id| card(window, id).has_css_class("asb-drawer-lit"));
    assert_eq!(lit(), [false, false]);
    window.set_drawer_peek(true);
    assert_eq!(lit(), [true, false]);
    window.set_drawer_peek(false);
    assert_eq!(lit(), [false, false]);
}

pub fn alt_n_moves_the_focus_to_the_next_pending_card_and_wraps() {
    let board = Board::shown();
    let window = &board.window;
    let row = |id: &str, pending: bool| json!({ "id": id, "provider": "codex", "state": "idle", "pending": pending });
    board.take_list(json!({ "threads": [row("one", true), row("two", false), row("three", true)] }));
    settle(window);
    let pending: Vec<_> = order(window).into_iter().filter(|id| id != "two").collect();
    clear_focus(window);
    for expected in [&pending[0], &pending[1], &pending[0]] {
        assert!(window.window_key(gdk::Key::n, gdk::ModifierType::ALT_MASK).is_stop());
        assert_eq!(window.focus_key().as_ref(), Some(expected));
    }
}

pub fn only_a_released_control_key_hides_the_numbers() {
    let board = board_with_cards(1);
    let (window, keys) = (&board.window, &board.window.state().keys);
    let _ = window.window_key(gdk::Key::Control_L, NONE);
    wait_until(|| keys.are_numbers_shown.get());
    window.window_key_released(gdk::Key::a);
    assert!(keys.are_numbers_shown.get());
    window.window_key_released(gdk::Key::Control_L);
    assert!(!keys.are_numbers_shown.get());
}

pub fn dragging_a_divider_saves_the_unzoomed_width_on_release() {
    let board = board_with_cards(1);
    let window = &board.window;
    window.set_board_zoom(125);
    board.rest();
    let drag = gtk::GestureDrag::new();
    let width = || read_layout(&board.folder.path().join("layout.json")).unwrap().column_width;
    let start = width();
    let divider = f64::from(window.state().geometry.column_pixel_width.get() + 6);
    window.column_drag_begin(&drag, 10.0, 10.0);
    window.column_drag_update(50.0);
    window.column_drag_end();
    assert_eq!(width(), start);
    window.column_drag_begin(&drag, divider, 10.0);
    for (offset, expected) in [(1000.0, 600), (-1000.0, 160), (50.0, start + 40)] {
        window.column_drag_update(offset);
        assert_eq!(window.pages().width_control.value_as_int(), expected);
        assert_eq!(width(), start);
    }
    window.column_drag_end();
    assert_eq!(width(), start + 40);
}

pub fn wheel(window: &SwitchboardWindow, delta: f64) {
    let controller = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    assert!(window.scroll_horizontal(&controller, 0.0, delta).is_stop());
}

pub fn the_wheel_changes_the_copy_kind_only_after_the_pointer_rests() {
    let board = board_with_cards(1);
    let window = &board.window;
    let (state, adjustment) = (window.state(), window.widgets().scroll.hadjustment());
    window.ensure_card_controls(&card(window, "s0"));
    let parts = Card::of(&card(window, "s0")).unwrap().parts.borrow().clone();
    let copy: &Copy = &state.copy;
    let hover = |button: Option<gtk::Button>, rested: f64| {
        copy.hovered.replace(button);
        copy.rested_at.set(Some(glib::monotonic_time() as f64 / 1e6 - rested));
        copy.wheel.set(Default::default());
    };
    let kind = || state.layout.borrow().copy_kind;
    animate(true);
    // Before the rest, the wheel goes to the columns and does not switch the kind.
    hover(parts.copy_button.clone(), 0.0);
    wheel(window, 1.0);
    assert!(kind() == "absolute" && state.scrolling.target.get().is_some());
    wait_until(|| state.scrolling.target.get().is_none());
    let place = adjustment.value();
    assert!(place > 0.0);
    // After the rest, the wheel switches the kind and counts as motion for the order hold.
    state.hold.motion_at.set(None);
    hover(parts.copy_button.clone(), 0.5);
    wheel(window, 1.0);
    assert_eq!((kind(), state.scrolling.target.get()), ("name", None));
    assert!(state.hold.motion_at.get().is_some());
    hover(parts.mute_button.clone(), 0.5);
    wheel(window, 1.0);
    assert_eq!((state.layout.borrow().mute_for, state.scrolling.target.get()), ("1h", None));
    // An active mute has no choice, so the wheel scrolls.
    let muted = row(json!({ "id": "s0", "muted": true }));
    Card::of(&card(window, "s0")).unwrap().row.replace(muted.into());
    hover(parts.mute_button.clone(), 0.5);
    wheel(window, 1.0);
    assert_eq!(state.layout.borrow().mute_for, "1h");
    assert!(state.scrolling.target.get().is_some());
    wait_until(|| state.scrolling.target.get().is_none());
    assert!(adjustment.value() > place);
    animate(false);
}

type ChangeBoard = fn(&SwitchboardWindow);

/// A board where a pointer can hold the order
fn board_with_hold() -> (Board, Value) {
    let board = Board::shown();
    resize(&board.window, 1000);
    board.window.state().refresh.timer.stop();
    let list = json!({ "threads": sessions(70) });
    board.take_list(list.clone());
    board.rest();
    (board, list)
}

pub fn order(window: &SwitchboardWindow) -> Vec<String> {
    window.state().cards.row_order.borrow().clone()
}

pub fn change(list: &mut Value, id: &str, fields: Value) {
    let rows = list["threads"].as_array_mut().unwrap();
    let row = rows.iter_mut().find(|row| row["id"] == id).unwrap().as_object_mut().unwrap();
    row.extend(fields.as_object().unwrap().clone());
}

/// A session at the end gets a question, so its card goes to the start.
fn order_change(window: &SwitchboardWindow, list: &Value) -> (Value, String) {
    let (mut list, moved) = (list.clone(), order(window).pop().unwrap());
    let question = json!({ "title": "New question content", "pending": true, "questionAttention": true, "updatedAtMs": NOW + 60_000 });
    change(&mut list, &moved, question);
    (list, moved)
}

pub fn column_ids(window: &SwitchboardWindow) -> Vec<Vec<String>> {
    let columns = window.state().cards.list_columns.borrow().clone();
    let ids = |column: &SessionColumn| -> Vec<_> {
        column.cards().iter().map(|card| Card::of(card).unwrap().focus_key.clone()).collect()
    };
    columns.iter().filter(|column| column.parent().is_some()).map(ids).collect()
}

pub fn order_hold_keeps_columns_and_updates_content_and_removed_rows() {
    let (board, list) = board_with_hold();
    let (window, hold) = (&board.window, &board.window.state().hold);
    hold.seconds.set(5.0);
    window.set_filter(&FilterRow::Pending, true);
    settle(window);
    let (columns, before) = (column_ids(window), order(window));
    let place = |id: &str| card(window, id).compute_bounds(&window.widgets().list_body).unwrap().y();
    let places: HashMap<_, _> = before.iter().map(|id| (id.clone(), place(id))).collect();
    let row_of = |id: &str| Card::of(&card(window, id)).unwrap().row.borrow().clone();
    let (mut list, moved) = order_change(window, &list);
    let leaving = &before[0];
    change(
        &mut list,
        leaving,
        json!({ "pending": false, "unread": false, "drawer": true, "title": "Now in the drawer" }),
    );
    window.board_pointer_motion(&gtk::EventControllerMotion::new(), 100.0, 100.0);
    board.take_list(list.clone());
    assert_eq!(column_ids(window), columns);
    assert!(row_of(leaving).truthy("drawer") && card(window, leaving).has_css_class("asb-drawer"));
    assert_eq!(
        (row_of(leaving).text("title"), row_of(&moved).text("title")),
        ("Now in the drawer", "New question content")
    );
    let dot = Card::of(&card(window, &moved)).unwrap().parts.borrow().dot.clone().unwrap();
    assert!(dot.has_css_class("asb-question"));
    let removed = &before[1];
    let rows = list["threads"].as_array_mut().unwrap();
    rows.retain(|row| row["id"] != json!(removed));
    let mut new = rows[0].clone();
    new["id"] = json!("new-session");
    new["pending"] = json!(true);
    rows.push(new);
    board.take_list(list.clone());
    assert!(!order(window).contains(removed) && !order(window).iter().any(|id| id == "new-session"));
    let kept = |part: &Vec<String>| part.iter().filter(|id| *id != removed).cloned().collect::<Vec<_>>();
    assert_eq!(column_ids(window), columns.iter().map(kept).collect::<Vec<_>>());
    settle(window);
    let assert_places = || {
        for id in order(window) {
            assert_eq!(place(&id), places[&id], "{id}");
        }
    };
    assert_places();
    // Another list keeps the gap of the deleted card and the first end of the hold.
    let started = hold.started.get();
    assert!(started.is_some());
    board.take_list(list);
    settle(window);
    assert_places();
    assert_eq!(hold.started.get(), started);
    window.board_pointer_leave();
    assert!(window.state().cards.focus_widgets.borrow().values().all(|card| card.margin_top() == 0));
    assert!(!order(window).contains(leaving) && order(window).iter().any(|id| id == "new-session"));
}

pub fn order_hold_ends_after_idle_and_real_motion_extends_it() {
    let (board, list) = board_with_hold();
    let (window, hold) = (&board.window, &board.window.state().hold);
    let (motion, before) = (gtk::EventControllerMotion::new(), order(window));
    hold.seconds.set(0.2);
    let (list, moved) = order_change(window, &list);
    window.board_pointer_motion(&motion, 50.0, 50.0);
    board.take_list(list);
    assert!(order(window) == before && hold.timer.is_set());
    let started = Instant::now();
    run_for(100);
    // The same place is no motion.
    window.board_pointer_motion(&motion, 50.0, 50.0);
    let moved_at = Instant::now();
    window.board_pointer_motion(&motion, 51.0, 50.0);
    wait_until(|| !hold.is_pending.get());
    assert!(started.elapsed() >= Duration::from_millis(300) && moved_at.elapsed() >= Duration::from_millis(200));
    assert!(!hold.timer.is_set() && hold.started.get().is_none());
    assert_eq!(order(window)[0], moved);
    window.board_pointer_motion(&motion, 52.0, 50.0);
    assert!(hold.press_guard.borrow().is_none());
}

pub fn order_hold_never_delays_explicit_layout_changes() {
    let changes: [(&str, ChangeBoard); 10] = [
        ("search", |window| window.widgets().search.set_text("Sample")),
        ("states", |window| window.state().filters.filter.borrow_mut().states = ["idle"].into()),
        ("profiles", |window| window.state().filters.filter.borrow_mut().profiles = ["|missing".to_owned()].into()),
        ("pending", |window| window.state().filters.filter.borrow_mut().pending_only = true),
        ("archived", |window| window.state().filters.filter.borrow_mut().archived = true),
        ("drawer", |window| window.state().filters.filter.borrow_mut().drawer_only = true),
        ("window size", |window| {
            let size = window.state().geometry.size.get().unwrap();
            window.state().geometry.size.set(Some((size.0 - 30, size.1)));
        }),
        ("column width", |window| window.state().layout.borrow_mut().column_width += 30),
        ("view", |window| {
            window.state().layout.borrow_mut().view = BoardView::Comfortable;
            window.state().geometry.row_height.set(68);
        }),
        ("show all", |window| window.state().filters.shows_all_cards.set(true)),
    ];
    for (name, change) in changes {
        let (board, list) = board_with_hold();
        let (window, hold) = (&board.window, &board.window.state().hold);
        let (list, _) = order_change(window, &list);
        window.board_pointer_motion(&gtk::EventControllerMotion::new(), 50.0, 50.0);
        let before = column_ids(window);
        board.take_list(list);
        assert!(hold.is_pending.get() && column_ids(window) == before, "{name}");
        change(window);
        window.render(RenderOptions::default());
        let rows: Vec<_> = window.visible_rows().iter().map(|row| row.text("id").to_owned()).collect();
        assert_eq!(order(window), rows, "{name}");
        assert!(!hold.is_pending.get() && !hold.timer.is_set(), "{name}");
    }
    // An open row panel holds the order with no timer.
    let (board, list) = board_with_hold();
    let (window, hold) = (&board.window, &board.window.state().hold);
    let panel = gtk::Popover::new();
    panel.set_parent(&window.widgets().scroll);
    panel.set_visible(true);
    window.state().actions.context_menu.replace(Some(panel.clone()));
    let before = order(window);
    board.take_list(order_change(window, &list).0);
    assert!(order(window) == before && hold.is_pending.get() && !hold.timer.is_set());
    window.state().actions.context_menu.take();
    panel.unparent();
}

pub fn a_press_after_a_held_change_goes_only_to_the_card_under_the_still_pointer() {
    let (board, list) = board_with_hold();
    let (window, hold) = (&board.window, &board.window.state().hold);
    let (motion, first) = (gtk::EventControllerMotion::new(), order(window)[0].clone());
    window.board_pointer_motion(&motion, 50.0, 10.0);
    let (list, moved) = order_change(window, &list);
    board.take_list(list.clone());
    assert!(hold.is_pending.get());
    window.release_order_hold();
    assert_eq!(hold.press_guard.borrow().as_deref(), Some(&*first));
    settle(window);
    assert_eq!(window.card_at((50.0, 10.0)), Some(moved));
    // No card: each card is another one.
    window.board_pointer_leave();
    let between = f64::from(window.state().geometry.column_pixel_width.get()) + 6.0;
    window.board_pointer_motion(&motion, between, 10.0);
    board.take_list(order_change(window, &list).0);
    assert!(hold.is_pending.get());
    window.release_order_hold();
    assert_eq!(hold.press_guard.borrow().as_deref(), Some(""));
    window.board_pointer_leave();
    assert!(hold.press_guard.borrow().is_none() && !hold.is_pointer_inside.get());
}

pub fn a_glide_and_a_scroll_play_to_their_ends() {
    let board = board_with_cards(1);
    let window = &board.window;
    let (state, strip) = (window.state(), &window.widgets().list_body);
    animate(true);
    let places = window.painted_places();
    place_cards(&board, 1);
    // The window of a hidden display is not active, so a render starts no glide of its own.
    state.scrolling.motion_from.replace(Some(Some(places)));
    wait_until(|| strip.motion_progress() > 0.0);
    assert!(!strip.motion().is_empty() && !state.scrolling.motion_columns.borrow().is_empty());
    wait_until(|| strip.motion_progress() == 0.0);
    assert!(strip.motion().is_empty() && state.scrolling.motion_bounds.borrow().is_empty());
    wheel(window, 1.0);
    let target = state.scrolling.target.get().unwrap();
    wait_until(|| state.scrolling.target.get().is_none());
    assert_eq!(window.widgets().scroll.hadjustment().value(), target);
    animate(false);
}

pub fn a_closed_window_goes_with_its_springs_and_holds() {
    assert_window_ends(|board| {
        let (window, state) = (&board.window, board.window.state());
        resize(window, 620);
        place_cards(board, 0);
        settle(window);
        window.open_filters_popover();
        window.set_filter(&FilterRow::Archive, true);
        settle(window);
        animate(true);
        window.close_filters_popover();
        wait_until(|| !popover(window).is_mapped());
        settle(window);
        window.board_pointer_motion(&gtk::EventControllerMotion::new(), 50.0, 50.0);
        place_cards(board, 2);
        state.scrolling.motion_from.replace(Some(Some(window.painted_places())));
        window.start_motion();
        wheel(window, 3.0);
        window.set_board_zoom(110);
        wheel(window, 3.0);
        window.queue_number_keys(true);
        window.queue_number_keys(false);
        clear_focus(window);
        let _ = window.window_key(gdk::Key::Control_L, NONE);
        state.keys.pressed_number.replace(Some(card(window, "s0")));
        state.keys.dismissed_cards.replace(vec![card(window, "s0")]);
        assert!(
            state.scrolling.target.get().is_some()
                && state.keys.number_scroll.is_set()
                && state.keys.number_idle.is_set()
        );
        assert!(state.keys.number_hold.is_set() && state.geometry.zoom_badge_timer.is_set());
        assert!(state.geometry.zoom_frame.borrow().is_some() && state.geometry.idle.is_set());
    });
    animate(false);
}

pub fn a_closed_window_goes_with_its_open_filters_popover_and_a_hold() {
    assert_window_ends(|board| {
        let window = &board.window;
        board.window.state().refresh.timer.stop();
        let list = json!({ "threads": sessions(70) });
        board.take_list(list.clone());
        settle(window);
        window.board_pointer_motion(&gtk::EventControllerMotion::new(), 50.0, 50.0);
        board.take_list(order_change(window, &list).0);
        assert!(window.state().hold.timer.is_set());
        window.open_filters_popover();
        settle(window);
        assert!(popover(window).is_mapped() && window.state().hold.timer.is_set());
    });
}
