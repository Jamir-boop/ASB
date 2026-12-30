//! Real keys, clicks, and wheel events from `xdotool`, on the popovers with no autohide and on the controls of the board. They run only on `:9` and
//! `:10`.

use std::cell::Cell;
use std::process::Command;
use std::rc::Rc;

use asb_board::board::filters::FilterRow;
use asb_board::board::panel_rows::RowPanel;
use asb_board::board::render::RenderOptions;
use asb_board::ui::host::{Card, CardParts};
use gtk::prelude::*;
use serde_json::{Value, json};

use crate::cards::{board_of, session};
use crate::chat::{approval_card, approval_request, open, page, remote, say, wait};
use crate::controls::order;
use crate::harness::{
    animate, chip, clear_focus, close_panel, context_menu, filter_row, focus, is_input_display, pinned, popover,
    run_for, settle, three_machines, wait_until, within_seconds,
};
use crate::panels::{
    check_keys_on_the_buttons, clipboard_text, say_list, sent, sessions_with_buttons, wait_for_answers,
    wait_for_requests, with_pins,
};
use crate::popovers::{Scene, scene};
use crate::window::{Board, sessions};

fn xdotool(arguments: &[&str]) -> String {
    assert!(is_input_display());
    let output = Command::new("xdotool").args(arguments).output().unwrap();
    assert!(output.status.success(), "xdotool {arguments:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

pub struct Pointer {
    window: gtk::Window,
    id: String,
}

impl Pointer {
    /// The pointer over a window, which also gets the keys
    pub fn new(window: &gtk::Window) -> Self {
        let title = format!("asb-real-input-{}", std::process::id());
        window.set_title(Some(&title));
        settle(window);
        let id = xdotool(&["search", "--onlyvisible", "--name", &title]);
        let pointer = Self { window: window.clone(), id: id.trim().into() };
        xdotool(&["windowfocus", &pointer.id]);
        run_for(200);
        pointer
    }

    /// The arguments that move the pointer to the middle of a widget
    fn way(&self, widget: &impl IsA<gtk::Widget>) -> [String; 5] {
        self.way_to(widget, [widget.width() as f32 / 2.0, widget.height() as f32 / 2.0])
    }

    /// The arguments that move the pointer to a point of a widget
    fn way_to(&self, widget: &impl IsA<gtk::Widget>, [x, y]: [f32; 2]) -> [String; 5] {
        let point = widget.compute_point(&self.window, &gtk::graphene::Point::new(x, y)).unwrap();
        let (left, top) = self.window.surface_transform();
        let place = [f64::from(point.x()) + left, f64::from(point.y()) + top].map(|side| side.round().to_string());
        let [x, y] = place;
        ["mousemove".into(), "--window".into(), self.id.clone(), x, y]
    }

    /// Moves to a point of a widget, and then does this.
    fn act(&self, widget: &impl IsA<gtk::Widget>, point: [f32; 2], action: &[&str]) {
        let way = self.way_to(widget, point);
        xdotool(&way.iter().map(String::as_str).collect::<Vec<_>>());
        run_for(100);
        if !action.is_empty() {
            xdotool(action);
        }
        run_for(200);
    }

    pub fn held_click(&self, widget: &impl IsA<gtk::Widget>) {
        let way = self.way(widget);
        let mut arguments: Vec<_> = way.iter().map(String::as_str).collect();
        arguments.extend(["mousedown", "1"]);
        xdotool(&arguments);
        run_for(150);
        xdotool(&["mouseup", "1"]);
        run_for(300);
    }
}

fn count_clicks(button: &impl IsA<gtk::Button>) -> Rc<Cell<u32>> {
    let clicks = Rc::new(Cell::new(0));
    let count = clicks.clone();
    button.connect_clicked(move |_| count.set(count.get() + 1));
    clicks
}

/// The two rows in the popover of a scene
fn rows(scene: &Scene) -> [gtk::Button; 2] {
    let first = scene.popover.child().unwrap().first_child().unwrap();
    let second = first.next_sibling().unwrap();
    [first, second].map(|row| row.downcast().unwrap())
}

pub fn escape_closes_and_gives_the_focus_back() {
    for is_menu in [true, false] {
        let scene = scene(is_menu);
        let _pointer = Pointer::new(&scene.host.window);
        let owner = if is_menu { scene.anchor.first_child().unwrap() } else { scene.anchor.clone() };
        owner.grab_focus();
        scene.open();
        xdotool(&["key", "Escape"]);
        run_for(300);
        assert!(!scene.popover.get_visible());
        let focus = scene.focus().unwrap();
        assert!(focus == scene.anchor || focus.is_ancestor(&scene.anchor), "the focus is on {focus:?}");
    }
}

pub fn a_held_click_outside_closes_and_clicks_once() {
    for is_menu in [true, false] {
        let scene = scene(is_menu);
        let pointer = Pointer::new(&scene.host.window);
        let clicks = count_clicks(&scene.outside);
        scene.open();
        pointer.held_click(&scene.outside);
        assert!(!scene.popover.get_visible());
        assert_eq!(clicks.get(), 1);
    }
}

pub fn a_click_on_the_menu_button_toggles_its_popover() {
    let scene = scene(true);
    let pointer = Pointer::new(&scene.host.window);
    for is_open in [true, false, true, false] {
        pointer.held_click(&scene.anchor);
        assert_eq!(scene.popover.get_visible(), is_open);
    }
}

pub fn a_held_click_on_a_row_goes_to_the_row() {
    let scene = scene(false);
    let pointer = Pointer::new(&scene.host.window);
    let [first, second] = rows(&scene).each_ref().map(count_clicks);
    scene.open();
    pointer.held_click(&rows(&scene)[1]);
    assert!(scene.popover.get_visible());
    assert_eq!((first.get(), second.get()), (0, 1));
}

/// A button of the window below the place of the popover
fn add_button_below(scene: &Scene) -> Rc<Cell<u32>> {
    let content = scene.host.window.child().and_downcast::<gtk::Box>().unwrap();
    content.set_spacing(0);
    let below = gtk::Button::builder().label("Below").vexpand(true).build();
    content.insert_child_after(&below, content.first_child().as_ref());
    count_clicks(&below)
}

pub fn a_press_in_the_place_of_a_popover_that_has_not_mapped_is_not_for_the_window() {
    let scene = scene(false);
    let below = add_button_below(&scene);
    let (click, popover) = (gtk::GestureClick::new(), scene.popover.downgrade());
    click.connect_released(move |_, _, _, _| popover.upgrade().unwrap().popup());
    scene.anchor.add_controller(click);
    let pointer = Pointer::new(&scene.host.window);
    scene.open();
    let row = pointer.way(&rows(&scene)[1]);
    scene.popover.popdown();
    settle(&scene.host.window);
    // One call: the press into the place of the popover reaches the X server before the popover maps.
    let open = pointer.way(&scene.anchor);
    let arguments = open.iter().map(String::as_str).chain(["click", "1"]);
    let arguments = arguments.chain(row.iter().map(String::as_str)).chain(["mousedown", "1"]);
    xdotool(&arguments.collect::<Vec<_>>());
    run_for(300);
    xdotool(&["mouseup", "1"]);
    run_for(300);
    assert_eq!(below.get(), 0);
    assert!(scene.popover.get_visible());
}

/// GTK gives the next press of a still pointer to the window after the widget under the pointer hides.
pub fn a_press_that_gtk_gives_to_the_window_goes_to_the_popover() {
    let scene = scene(false);
    let below = add_button_below(&scene);
    let pointer = Pointer::new(&scene.host.window);
    let [first, second] = rows(&scene);
    let row = count_clicks(&second);
    let host = scene.host.clone();
    let next = second.clone();
    first.connect_clicked(move |first| {
        // As in the row panel: the popover closes when it has no focus.
        next.grab_focus();
        first.set_visible(false);
        host.is_misrouted.set(true);
        host.has_forward.set(true);
    });
    scene.open();
    pointer.held_click(&first);
    assert!(!first.get_visible() && scene.popover.get_visible());
    xdotool(&["mousedown", "1"]);
    run_for(150);
    xdotool(&["mouseup", "1"]);
    run_for(300);
    let log = scene.host.take_log();
    println!("    the press went to the {}", if row.get() == 1 { "row" } else { "window" });
    // A GTK without this fault gives the press to the row itself.
    assert!(log == "press release" || row.get() == 1, "log {log:?}, {} clicks on the row", row.get());
    assert!(scene.popover.get_visible());
    assert_eq!(below.get(), 0);
}

// The controls of the board

/// The first popover of a board window maps late, so a test waits for its state.
fn open_filters(board: &Board) {
    board.window.open_filters_popover();
    wait_until(|| popover(&board.window).is_mapped());
    settle(&board.window);
}

pub fn the_filters_popover_takes_escape_tab_and_the_click_on_its_pill() {
    let board = Board::shown();
    let (window, pill) = (&board.window, &board.window.widgets().filters_pill);
    let pointer = Pointer::new(window.upcast_ref());
    open_filters(&board);
    xdotool(&["key", "Escape"]);
    wait_until(|| !popover(window).get_visible());
    assert_eq!(focus(window).as_ref(), Some(pill.upcast_ref()));
    // Tab at the last control leaves the popover.
    open_filters(&board);
    filter_row(window, "state:working").and_downcast::<gtk::CheckButton>().unwrap().set_active(true);
    assert!(window.state().filters.clear_button.borrow().as_ref().unwrap().grab_focus());
    xdotool(&["key", "Tab"]);
    wait_until(|| !popover(window).get_visible());
    assert_ne!(focus(window).as_ref(), Some(pill.upcast_ref()));
    for is_open in [true, false, true, false] {
        pointer.held_click(pill);
        assert_eq!(popover(window).get_visible(), is_open);
    }
}

/// 1.26.0 does not end at this Tab.
pub fn a_tab_and_a_click_to_a_chip_that_goes_end_with_no_animations() {
    let board = Board::shown();
    let window = &board.window;
    animate(false);
    let pointer = Pointer::new(window.upcast_ref());
    for is_key in [true, false] {
        window.set_filter(&FilterRow::State("idle"), true);
        settle(window);
        open_filters(&board);
        filter_row(window, "state:idle").and_downcast::<gtk::CheckButton>().unwrap().set_active(false);
        assert!(filter_row(window, "archive").unwrap().grab_focus());
        let going = chip(window, "state:idle");
        within_seconds(20, || {
            if is_key {
                xdotool(&["key", "Tab"]);
                run_for(300);
            } else {
                pointer.held_click(&going);
            }
        });
        assert!(!popover(window).get_visible() && !window.filters_active());
        assert!(window.widgets().chip_box.first_child().is_none());
    }
}

pub fn a_held_click_outside_the_filters_popover_clicks_once() {
    let board = Board::shown();
    let (window, button) = (&board.window, &board.window.widgets().search_button);
    let pointer = Pointer::new(window.upcast_ref());
    let clicks = count_clicks(button);
    open_filters(&board);
    pointer.held_click(button);
    assert!(!popover(window).get_visible());
    assert_eq!(clicks.get(), 1);
    assert_ne!(focus(window).as_ref(), Some(window.widgets().filters_pill.upcast_ref()));
}

/// `test_click_into_a_just_opened_filters_popover_opens_no_card`, with a button in the place of the cards
pub fn a_press_in_the_place_of_the_filters_popover_before_it_maps_is_not_for_the_window() {
    let board = Board::shown();
    let (window, widgets) = (&board.window, board.window.widgets());
    window.set_default_size(700, 600);
    let below = gtk::Button::builder().label("Below").vexpand(true).build();
    let content = widgets.scroll.parent().and_downcast::<gtk::Box>().unwrap();
    content.insert_child_after(&below, widgets.scroll.prev_sibling().as_ref());
    let clicks = count_clicks(&below);
    let pointer = Pointer::new(window.upcast_ref());
    open_filters(&board);
    let middle = popover(window).compute_bounds(&below).unwrap().center();
    let place = pointer.way_to(&below, [middle.x(), middle.y()]);
    window.close_filters_popover();
    settle(window);
    let picked = below.pick(middle.x().into(), middle.y().into(), gtk::PickFlags::DEFAULT);
    assert!(picked.is_some(), "the button is not below the popover");
    // One call: the press into the place of the popover reaches the X server before the popover maps.
    let open = pointer.way(&widgets.filters_pill);
    let arguments = open.iter().map(String::as_str).chain(["click", "1"]);
    let arguments = arguments.chain(place.iter().map(String::as_str)).chain(["mousedown", "1"]);
    xdotool(&arguments.collect::<Vec<_>>());
    run_for(100);
    xdotool(&["mouseup", "1"]);
    run_for(300);
    assert!(popover(window).get_visible());
    assert_eq!(clicks.get(), 0);
}

pub fn a_click_on_a_filter_and_its_name_changes_the_filter_once() {
    let board = Board::shown();
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    open_filters(&board);
    pointer.held_click(&filter_row(window, "state:working").unwrap());
    let switch = filter_row(window, "archive").unwrap();
    pointer.held_click(&switch.prev_sibling().unwrap());
    let filter = window.state().filters.filter.borrow().clone();
    assert!(popover(window).get_visible());
    assert_eq!((filter.states.into_iter().collect::<Vec<_>>(), filter.archived), (vec!["working"], true));
}

pub fn the_clear_icon_resets_the_search_and_all_filters() {
    let board = Board::shown();
    let (window, widgets) = (&board.window, board.window.widgets());
    board.take_list(three_machines());
    let pointer = Pointer::new(window.upcast_ref());
    window.set_filter(&FilterRow::Archive, true);
    window.set_filter(&FilterRow::Pending, true);
    window.open_search();
    widgets.search.set_text("ac");
    settle(window);
    let icon = widgets.search.last_child().unwrap();
    assert!(icon.is::<gtk::Image>() && icon.is_mapped());
    let renders = window.state().cards.renders.get();
    pointer.held_click(&icon);
    // One render for the filters, and one when the hidden search row gives its height back to the cards.
    assert_eq!(window.state().cards.renders.get(), renders + 2);
    assert!(widgets.search.text().is_empty() && !widgets.search_row.reveals_child() && !window.filters_active());
    assert_eq!(focus(window).as_ref(), Some(widgets.search_button.upcast_ref()));
}

fn board_with_cards() -> Board {
    let board = Board::shown();
    // The next read of the list gives the empty one of the engine.
    board.window.state().refresh.timer.stop();
    board.take_list(pinned(0..100));
    settle(&board.window);
    board
}

pub fn a_held_control_key_shows_the_numbers() {
    let board = board_with_cards();
    let (window, keys) = (&board.window, &board.window.state().keys);
    let _pointer = Pointer::new(window.upcast_ref());
    clear_focus(window);
    xdotool(&["keydown", "Control_L"]);
    wait_until(|| keys.are_numbers_shown.get());
    xdotool(&["keyup", "Control_L"]);
    wait_until(|| !keys.are_numbers_shown.get());
    xdotool(&["key", "ctrl+equal"]);
    wait_until(|| window.state().board_zoom() == 110);
    xdotool(&["key", "ctrl+0"]);
    wait_until(|| window.state().board_zoom() == 100);
    // A letter starts the search.
    xdotool(&["key", "a", "c"]);
    wait_until(|| window.widgets().search.text() == "ac");
}

pub fn the_wheel_scrolls_the_chips_and_the_cards_and_zooms_with_control() {
    let board = board_with_cards();
    let (window, widgets) = (&board.window, board.window.widgets());
    let pointer = Pointer::new(window.upcast_ref());
    for state in ["working", "waiting", "idle", "unknown"] {
        window.set_filter(&FilterRow::State(state), true);
    }
    window.set_filter(&FilterRow::Archive, true);
    settle(window);
    let chips = widgets.toolbar_scroll.hadjustment();
    assert!(chips.upper() > chips.page_size());
    chips.set_value(0.0);
    pointer.act(&widgets.toolbar_scroll, [10.0, 10.0], &["click", "5"]);
    assert_eq!(chips.value(), 40.0_f64.min(chips.upper() - chips.page_size()));
    let cards = widgets.scroll.hadjustment();
    pointer.act(&widgets.scroll, [20.0, 20.0], &["click", "5"]);
    assert!(cards.value() > 0.0);
    let place = cards.value();
    pointer.act(&widgets.scroll, [20.0, 20.0], &["keydown", "Control_L", "click", "4", "keyup", "Control_L"]);
    assert_eq!((window.state().board_zoom(), cards.value()), (110, place));
}

pub fn a_drag_of_a_divider_changes_and_saves_the_width() {
    let board = board_with_cards();
    let window = &board.window;
    // The first width has one column in the view, so the divider would be outside the window.
    window.set_default_size(1000, 800);
    wait_until(|| window.width() == 1000);
    settle(window);
    let pointer = Pointer::new(window.upcast_ref());
    let strip = &window.widgets().list_body;
    let divider = window.state().geometry.column_pixel_width.get() as f32 + 6.0;
    pointer.act(strip, [divider, 10.0], &["mousedown", "1"]);
    pointer.act(strip, [divider + 15.0, 10.0], &[]);
    pointer.act(strip, [divider + 30.0, 10.0], &["mouseup", "1"]);
    assert_eq!(window.pages().width_control.value_as_int(), 270);
    let saved = std::fs::read_to_string(board.folder.path().join("layout.json")).unwrap();
    assert!(saved.contains("\"columnWidth\":270"), "{saved}");
    // A drag that starts on a card changes nothing.
    pointer.act(strip, [divider - 60.0, 10.0], &["mousedown", "1"]);
    pointer.act(strip, [divider, 10.0], &["mouseup", "1"]);
    assert_eq!(window.pages().width_control.value_as_int(), 270);
}

// The buttons in the corner of a card

/// A Comfortable board whose cards count their activations
fn board_with_corners() -> (Board, Rc<Cell<u32>>) {
    let board = board_with_cards();
    let window = &board.window;
    window.pages().view_filter.set_selected(1);
    board.rest();
    let opened = Rc::new(Cell::new(0));
    for column in window.state().cards.list_columns.borrow().iter() {
        let count = opened.clone();
        column.upcast_ref::<gtk::ListBox>().connect_row_activated(move |_, _| count.set(count.get() + 1));
    }
    (board, opened)
}

fn parts_of(card: &gtk::Widget) -> CardParts {
    Card::of(card).unwrap().parts.borrow().clone()
}

const MIDDLE: [f32; 2] = [12.0, 12.0];

pub fn the_hover_of_a_card_shows_its_buttons_and_a_click_on_one_does_not_open_it() {
    let (board, opened) = board_with_corners();
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    let [first, second] = ["s0", "s1"].map(|id| window.card_for(id).unwrap());
    pointer.act(&first, [30.0, 60.0], &[]);
    assert!(first.has_css_class("asb-hovered") && !first.has_css_class("asb-unhovered"));
    let parts = parts_of(&first);
    let buttons = [parts.copy_button.unwrap(), parts.mute_button.unwrap(), parts.pin_button.unwrap()];
    assert!(buttons.iter().all(|button| button.is_mapped() && button.width() > 0));
    pointer.act(&second, [30.0, 60.0], &[]);
    assert!(second.has_css_class("asb-hovered") && first.has_css_class("asb-unhovered"));
    assert_eq!(window.state().cards.hovered_card.borrow().as_ref(), Some(&second));
    for button in &buttons {
        let clicks = count_clicks(button);
        pointer.act(button, MIDDLE, &["click", "1"]);
        assert_eq!((clicks.get(), opened.get()), (1, 0));
    }
    pointer.act(&first, [60.0, 45.0], &["click", "1"]);
    assert_eq!(opened.get(), 1);
}

pub fn the_rest_on_a_corner_button_opens_its_tag_and_the_wheel_changes_the_choice() {
    let (board, opened) = board_with_corners();
    let (window, state) = (&board.window, board.window.state());
    let pointer = Pointer::new(window.upcast_ref());
    let card = window.card_for("s0").unwrap();
    pointer.act(&card, [30.0, 60.0], &[]);
    let parts = parts_of(&card);
    let adjustment = window.widgets().scroll.hadjustment();
    for button in [parts.copy_button.unwrap(), parts.mute_button.unwrap()] {
        pointer.act(&button, MIDDLE, &[]);
        wait_until(|| state.copy.is_tag_shown.get());
        assert_eq!(state.copy.choice_button.borrow().as_ref(), Some(&button));
        run_for(300);
        xdotool(&["click", "5"]);
        run_for(200);
    }
    let layout = state.layout.borrow().clone();
    assert_eq!((layout.copy_kind, layout.mute_for, adjustment.value(), opened.get()), ("name", "1h", 0.0, 0));
    pointer.act(&card, [30.0, 60.0], &[]);
    assert!(!state.copy.is_tag_shown.get());
}

pub fn the_right_button_counts_at_its_release() {
    let (board, opened) = board_with_corners();
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    let card = window.card_for("s0").unwrap();
    let data = Card::of(&card).unwrap();
    let controllers = data.controllers.borrow();
    let mut gestures = controllers.iter().filter_map(|(controller, _)| controller.downcast_ref::<gtk::GestureClick>());
    let releases = Rc::new(Cell::new(0));
    let count = releases.clone();
    gestures
        .find(|gesture| gesture.button() == 3)
        .unwrap()
        .connect_released(move |_, _, _, _| count.set(count.get() + 1));
    pointer.act(&card, [60.0, 45.0], &["mousedown", "3"]);
    assert_eq!(releases.get(), 0);
    pointer.act(&card, [60.0, 45.0], &["mouseup", "3"]);
    assert_eq!((releases.get(), opened.get()), (1, 0));
}

pub fn round_table_tab_and_arrow_keys() {
    use asb_board::activity::table::RoundTable;
    use asb_board::logic::messages::round_table::ProxyKey;
    use asb_board::logic::messages::{MESSAGE_SEATS, MessagesReply, messages_view};

    use crate::harness::table::{SceneTableHost, make_rich_reply};

    let host = SceneTableHost::new(None, 1.0);
    let reply = MessagesReply::read(&make_rich_reply(false));
    host.set_messages(reply.messages.clone());
    let before = gtk::Button::with_label("Before");
    let after = gtk::Button::with_label("After");
    let table = RoundTable::new(Rc::downgrade(&host) as _);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
    vbox.append(&before);
    vbox.append(&table);
    vbox.append(&after);
    host.window.set_child(Some(&vbox));
    host.window.set_default_size(680, 680);
    host.window.present();
    let _pointer = Pointer::new(&host.window);
    table.update(Rc::new(messages_view(&reply, &[], MESSAGE_SEATS)), false, Vec::new(), false);
    settle(&host.window);

    let g = table.geometry().unwrap();
    let first_id = g.ids[0].clone();
    let second_id = g.ids[1].clone();
    before.grab_focus();
    settle(&host.window);

    // Tab enters the table as a single Tab stop on the first seat.
    xdotool(&["key", "Tab"]);
    run_for(200);
    assert_eq!(table.hover().focus.as_deref(), Some(first_id.as_str()));

    // Arrow Right moves to the second seat; Down moves into its widest chord; Up returns.
    xdotool(&["key", "Right"]);
    run_for(200);
    assert_eq!(table.hover().focus.as_deref(), Some(second_id.as_str()));
    xdotool(&["key", "Down"]);
    run_for(200);
    let widest = table.seat_chords(&second_id)[0].clone();
    assert_eq!(table.hover().chord_focus.as_ref(), Some(&widest));
    xdotool(&["key", "Up"]);
    run_for(200);
    assert_eq!(table.hover().focus.as_deref(), Some(second_id.as_str()));

    // Tab leaves the table in one step to `after`; Shift+Tab re-enters at `second_id` (`last_focus`).
    xdotool(&["key", "Tab"]);
    run_for(200);
    assert!(after.has_focus());
    xdotool(&["key", "ISO_Left_Tab"]);
    run_for(200);
    assert!(table.proxy(&ProxyKey::Pin(second_id)).unwrap().has_focus());

    host.window.destroy();
}

pub fn round_table_clicks_pin_chord_and_empty() {
    use asb_board::activity::table::{RoundTable, TableHost};
    use asb_board::logic::messages::threads::Thread;
    use asb_board::logic::messages::{MESSAGE_SEATS, MessagesReply, messages_view};

    use crate::harness::table::{SceneTableHost, make_rich_reply};

    let host = SceneTableHost::new(None, 1.0);
    let reply = MessagesReply::read(&make_rich_reply(false));
    host.set_messages(reply.messages.clone());
    let table = RoundTable::new(Rc::downgrade(&host) as _);
    host.window.set_child(Some(&table));
    host.window.set_default_size(680, 620);
    host.window.present();
    let pointer = Pointer::new(&host.window);
    table.update(Rc::new(messages_view(&reply, &[], MESSAGE_SEATS)), false, Vec::new(), false);
    settle(&host.window);

    let g = table.geometry().unwrap();
    let s3_idx = g.ids.iter().position(|id| id == "s3").unwrap();
    let (px, py) = g.point(g.seat_radius, g.angles[s3_idx]);
    pointer.act(&table, [px as f32, py as f32], &["click", "1"]);
    assert_eq!(host.thread(), Some(Thread::Session("s3".into())));

    let pair = ("s0".to_string(), "s6".to_string());
    let (mx, my) = table.chord_midpoint(&pair).unwrap();
    pointer.act(&table, [mx as f32, my as f32], &["click", "1"]);
    assert_eq!(host.thread(), Some(Thread::Pair(pair)));

    pointer.act(&table, [g.cx as f32, g.cy as f32], &["click", "1"]);
    assert_eq!(host.thread(), None);

    host.window.destroy();
}

pub fn activity_window_escape_twice_and_held() {
    use asb_board::activity::window::{ActivityApp, ActivitySpec, ActivityStart, ActivityWindow, ActivityWindowImpl};
    use asb_board::logic::activity_text::MESSAGE_PERIODS;
    use asb_board::logic::row::Row;
    use tempfile::TempDir;

    const SPEC: ActivitySpec = ActivitySpec {
        kind: "messages",
        title: "Escape test",
        route: "/api/activity/messages",
        periods: &MESSAGE_PERIODS,
        default_period: "7d",
        default_size: (680, 540),
        poll_seconds: 15,
    };
    struct App;
    impl ActivityApp for App {
        fn has_open_board(&self) -> bool {
            true
        }
        fn trim_heap_later(&self) {}
        fn forget(&self, _kind: &str, _window: &adw::Window) {}
    }
    struct Del {
        open: Cell<bool>,
        window: std::rc::Weak<ActivityWindow>,
    }
    impl ActivityWindowImpl for Del {
        fn render(&self, _data: &Rc<Row>, _previous: Option<&Rc<Row>>) {}
        fn escape_back(&self) -> bool {
            if self.open.get() {
                self.open.set(false);
                self.window.upgrade().unwrap().set_thread_closed_now();
                true
            } else {
                false
            }
        }
    }

    let dir = TempDir::new().unwrap();
    let mut start = ActivityStart::new(None, Rc::new(App), "http://127.0.0.1:1".into(), dir.path().join("t.json"));
    start.fetch = Some(Rc::new(|_| Ok(Row::new())));
    start.windows_icon = None;
    let win = ActivityWindow::new(SPEC, start);
    let del = Rc::new(Del { open: Cell::new(true), window: Rc::downgrade(&win) });
    win.set_delegate(Rc::downgrade(&del) as _);
    // The two windows bind Escape themselves.
    let escape = gtk::EventControllerKey::new();
    let base = Rc::downgrade(&win);
    escape.connect_key_pressed(move |_, key, _, _| {
        let is_used = key == gtk::gdk::Key::Escape && base.upgrade().is_some_and(|window| window.escape_pressed());
        if is_used { gtk::glib::Propagation::Stop } else { gtk::glib::Propagation::Proceed }
    });
    win.window.add_controller(escape);
    win.window.present();
    let _pointer = Pointer::new(win.window.upcast_ref());

    // First Escape closes the thread and leaves the window open.
    xdotool(&["key", "Escape"]);
    run_for(120);
    assert!(!del.open.get());
    assert!(win.window.get_visible());

    // An Escape in the 400 ms after the close of the thread does not close the window, and its key repeats after that time do not, too.
    xdotool(&["keydown", "Escape"]);
    run_for(1200);
    assert!(win.window.get_visible());
    xdotool(&["keyup", "Escape"]);

    // After 450ms pause, a fresh Escape hides the window.
    run_for(450);
    xdotool(&["key", "Escape"]);
    run_for(200);
    assert!(!win.window.get_visible());

    win.finish();
    win.window.destroy();
}

// The row panel, and the ways to open a session

fn routes(board: &Board) -> Vec<String> {
    wait_for_answers(board);
    sent(board).into_iter().map(|(route, _)| route).collect()
}

/// One held click opens the card once: over an open popover, with a search, and with no popover.
pub fn a_held_click_on_a_card_opens_it_once() {
    let board = board_of(&sessions(60), 1, (1000, 700));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    let far = window.card_for("s30").unwrap();
    let close = || {
        close_panel(window);
        run_for(200);
    };
    for way in ["nothing", "the menu", "the filters", "the row panel"] {
        match way {
            "the menu" => window.widgets().menu_button.popup(),
            "the filters" => window.open_filters_popover(),
            "the row panel" => window.show_context(&window.card_for("s0").unwrap(), None, None),
            _ => {}
        }
        run_for(400);
        sent(&board);
        pointer.held_click(&far);
        assert_eq!(routes(&board), ["s30/open"], "{way}");
        assert!(window.widgets().menu_button.popover().is_none_or(|popover| !popover.get_visible()));
        assert!(context_menu(window).is_none());
        close();
    }
    clear_focus(window);
    xdotool(&["key", "s", "e", "s"]);
    run_for(400);
    assert_eq!(window.widgets().search.text(), "ses");
    let first = window.state().cards.row_order.borrow()[0].clone();
    sent(&board);
    pointer.held_click(&window.card_for(&first).unwrap());
    assert_eq!(routes(&board), [format!("{first}/open")]);
    assert_eq!(window.widgets().search.text(), "ses");
    assert!(window.widgets().search_row.reveals_child());
}

pub fn a_click_into_a_just_opened_filters_popover_opens_no_card() {
    let board = board_of(&sessions(60), 1, (700, 600));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    // Also in 1.26.0, GTK gives warnings at the next press after a popover opened and closed under the pointer.
    pointer.act(window, [680.0, 580.0], &[]);
    open_filters(&board);
    run_for(300);
    let middle = popover(window).compute_bounds(window).unwrap().center();
    window.close_filters_popover();
    run_for(300);
    let picked = window.pick(middle.x().into(), middle.y().into(), gtk::PickFlags::DEFAULT).unwrap();
    assert!(picked.ancestor(gtk::ListBoxRow::static_type()).is_some(), "no card is below the popover");
    sent(&board);
    let (open, place) = (pointer.way(&window.widgets().filters_pill), pointer.way_to(window, [middle.x(), middle.y()]));
    let arguments = open.iter().map(String::as_str).chain(["click", "1"]);
    let arguments = arguments.chain(place.iter().map(String::as_str)).chain(["mousedown", "1"]);
    xdotool(&arguments.collect::<Vec<_>>());
    run_for(100);
    xdotool(&["mouseup", "1"]);
    run_for(300);
    assert!(popover(window).get_visible());
    assert!(routes(&board).is_empty());
}

/// The right button opens the panel at the pointer, and the panel goes 400 ms after the pointer left.
pub fn the_right_button_opens_the_row_panel() {
    let board = board_of(&sessions(12), 1, (1000, 700));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    let card = window.card_for("s8").unwrap();
    sent(&board);
    pointer.act(&card, [60.0, 45.0], &["click", "3"]);
    let shown = context_menu(window).unwrap();
    wait_until(|| shown.is_mapped());
    let panel = RowPanel::of(&shown).unwrap();
    assert!(panel.is_from_pointer && panel.identity == "s8");
    pointer.act(&panel.title, [40.0, 8.0], &[]);
    run_for(600);
    assert!(shown.get_visible());
    pointer.act(window, [990.0, 690.0], &[]);
    run_for(600);
    assert!(!shown.get_visible());
    assert!(routes(&board).is_empty());
}

/// `test_a_held_right_click_opens_a_row_panel_that_takes_the_next_click`: a hand holds the button for a moment. A panel that opened under the
/// held button lost the next click to GDK.
pub fn a_held_right_click_opens_a_panel_that_takes_the_next_click() {
    // A short window moves the panel of a card in the middle up, so the panel opens with the pointer well inside it.
    let board = board_of(&sessions(12), 1, (900, 300));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    let card = window.card_for("s10").unwrap();
    sent(&board);
    let middle = [card.width() as f32 / 2.0, card.height() as f32 / 2.0];
    pointer.act(&card, middle, &["mousedown", "3"]);
    xdotool(&["mouseup", "3"]);
    run_for(300);
    let shown = context_menu(window).unwrap();
    assert!(shown.is_mapped());
    let place = card.compute_point(&shown, &gtk::graphene::Point::new(middle[0], middle[1])).unwrap();
    assert!(shown.contains(place.x().into(), place.y().into()), "the pointer is not in the panel");
    let panel = RowPanel::of(&shown).unwrap();
    let mute = &panel.action("mute").button;
    pointer.act(mute, [40.0, mute.height() as f32 / 2.0], &["click", "1"]);
    assert_eq!(routes(&board), ["s10/mute"]);
    assert!(context_menu(window).is_none());
}

fn open_times(window: &asb_board::board::window::SwitchboardWindow, pointer: &Pointer) -> (gtk::Popover, Rc<RowPanel>) {
    window.show_context(&window.card_for("read").unwrap(), Some((20.0, 20.0)), None);
    let shown = context_menu(window).unwrap();
    wait_until(|| shown.is_mapped());
    run_for(300);
    let panel = RowPanel::of(&shown).unwrap();
    // The tag slides away under a still pointer; the panel stays open and nothing mutes.
    pointer.held_click(&panel.mute_tag.root);
    assert!(shown.get_visible() && panel.shows_times());
    (shown, panel)
}

pub fn a_click_on_the_mute_tag_shows_the_times_and_a_pick_mutes() {
    let board = board_of(&[session("read", json!({})), session("other", json!({}))], 1, (520, 700));
    let window = &board.window;
    let mute_for = || window.state().layout.borrow().mute_for;
    let pointer = Pointer::new(window.upcast_ref());
    let expect = |milliseconds: i64, choice: &str| {
        wait_for_answers(&board);
        assert_eq!(sent(&board), [("read/mute".to_owned(), json!({ "durationMs": milliseconds }))]);
        assert_eq!(mute_for(), choice);
        assert!(context_menu(window).is_none());
        // The next click is not a part of a double click.
        run_for(600);
    };
    sent(&board);
    // Enter and Space pick a time.
    for (key, milliseconds, choice) in [("Return", 3_600_000, "1h"), ("space", 28_800_000, "8h")] {
        open_times(window, &pointer);
        xdotool(&["key", "Down", key]);
        run_for(400);
        expect(milliseconds, choice);
    }
    // Escape first goes back with no change, then closes the main page.
    let (shown, panel) = open_times(window, &pointer);
    xdotool(&["key", "Escape"]);
    run_for(400);
    assert!(shown.get_visible() && !panel.shows_times() && mute_for() == "8h");
    xdotool(&["key", "Escape"]);
    run_for(300);
    assert!(!shown.get_visible() && routes(&board).is_empty());
    let focus = focus(window).unwrap();
    assert_eq!(focus, window.card_for("read").unwrap());
    // A held click, and both presses of a double click: the second one does not open the card below the closed panel.
    let (_, panel) = open_times(window, &pointer);
    pointer.held_click(&panel.time("1d").button);
    expect(86_400_000, "1d");
    let (_, panel) = open_times(window, &pointer);
    pointer.act(&panel.time("30m").button, MIDDLE, &["click", "--repeat", "2", "--delay", "80", "1"]);
    expect(1_800_000, "30m");
    // The second press of a double click on the tag does nothing on the time list below it.
    window.show_context(&window.card_for("read").unwrap(), Some((20.0, 20.0)), None);
    let shown = context_menu(window).unwrap();
    wait_until(|| shown.is_mapped());
    run_for(300);
    let panel = RowPanel::of(&shown).unwrap();
    pointer.act(&panel.mute_tag.root, [10.0, 8.0], &["click", "--repeat", "2", "--delay", "80", "1"]);
    assert!(shown.get_visible() && panel.shows_times() && routes(&board).is_empty());
    close_panel(window);
}

pub fn the_wheel_on_the_mute_row_changes_the_time() {
    let board = board_of(&[session("read", json!({}))], 1, (520, 700));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    window.show_context(&window.card_for("read").unwrap(), Some((20.0, 20.0)), None);
    let shown = context_menu(window).unwrap();
    wait_until(|| shown.is_mapped());
    run_for(300);
    let panel = RowPanel::of(&shown).unwrap();
    // Also in 1.26.0, GTK gives the first motion from the window onto an open panel to no row.
    pointer.act(&panel.action("mute").button, [40.0, 14.0], &[]);
    pointer.act(&panel.action("mute").button, MIDDLE, &["click", "5"]);
    assert_eq!(window.state().layout.borrow().mute_for, "1h");
    assert!(shown.get_visible());
    // Ctrl+wheel zooms the board, and the row does not get it.
    pointer.act(&panel.action("mute").button, MIDDLE, &["keydown", "Control_L", "click", "4", "keyup", "Control_L"]);
    assert_eq!((window.state().board_zoom(), window.state().layout.borrow().mute_for), (110, "1h"));
    pointer.act(&panel.action("mute").button, MIDDLE, &["click", "1"]);
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("read/mute".to_owned(), json!({ "durationMs": 3_600_000 }))]);
    assert!(!shown.get_visible());
}

/// A narrow card has each button too. The wheel on Drawer and on Mute shows the time that it sets: in the tag, or in
/// the footer line when the tag has no room.
pub fn a_narrow_card_has_all_buttons_and_the_wheel_shows_the_time() {
    for (zoom, width, has_tag) in [(150, 348, true), (150, 308, false), (100, 190, false)] {
        let board = board_of(&sessions_with_buttons(), 1, (3 * width + 32, 420));
        let window = &board.window;
        {
            let mut layout = window.state().layout.borrow_mut();
            (layout.column_width, layout.drawer_for, layout.mute_for) = (190, "1h", "1h");
        }
        window.set_board_zoom(zoom);
        window.render(RenderOptions::default());
        board.rest();
        let pointer = Pointer::new(window.upcast_ref());
        let card = window.card_for("two").unwrap();
        assert_eq!(card.width(), width);
        pointer.act(&card, [30.0, 60.0], &[]);
        let parts = parts_of(&card);
        let footer = || {
            let parts = parts_of(&card);
            let is_shown = parts.footer_stack?.visible_child_name()? == "copied";
            parts.feedback.filter(|_| is_shown).map(|line| line.label())
        };
        for (button, tag, name) in
            [(parts.drawer_button, parts.drawer_tag, "Drawer"), (parts.mute_button, parts.mute_tag, "Mute")]
        {
            let (button, tag) = (button.unwrap(), tag.unwrap());
            pointer.act(&button, MIDDLE, &[]);
            run_for(600);
            pointer.act(&button, MIDDLE, &["click", "5"]);
            run_for(300);
            let layout = window.state().layout.borrow().clone();
            assert_eq!(if name == "Mute" { layout.mute_for } else { layout.drawer_for }, "8h", "{name} {width}");
            assert_eq!(tag.root.is_mapped(), has_tag, "{name} {width}");
            assert_eq!(tag.words.visible_child_name().as_deref(), Some("8h"));
            let text = (!has_tag).then(|| format!("{name}: 8 hours"));
            assert_eq!(footer().map(String::from), text, "{name} {width}");
        }
        pointer.act(&card, [30.0, 60.0], &[]);
        run_for(100);
        assert_eq!(footer(), None);
    }
}

/// A click on a corner button sends only its action, and a click on the card after it opens the session once.
pub fn a_click_on_a_corner_button_does_not_open_the_session() {
    let mut threads = sessions_with_buttons();
    let board = board_of(&threads, 1, (700, 420));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    // Each error of the engine keeps the card as it was.
    for route in ["four/mute", "two/drawer-in", "two/mark-read", "three/discard-result", "one/mark-read"] {
        let error = json!({ "error": "Cannot change this session." });
        board.engine.say_with(&format!("/api/threads/{route}"), 500, &error, None);
    }
    sent(&board);
    let press = |id: &str, name: &str| {
        let card = window.card_for(id).unwrap();
        pointer.act(&card, [30.0, 60.0], &[]);
        let parts = parts_of(&card);
        let button = match name {
            "copy" => parts.copy_button,
            "mute" => parts.mute_button,
            "drawer" => parts.drawer_button,
            "read" => parts.read_button,
            _ => parts.pin_button,
        };
        pointer.act(&button.unwrap(), MIDDLE, &["click", "1"]);
    };
    let click = |id: &str, name: &str| {
        press(id, name);
        routes(&board)
    };
    // Copy is local: no request, no open, and the clipboard has the exact reference.
    assert!(click("four", "copy").is_empty());
    assert_eq!(clipboard_text(window), "asb:0123/abcdefgh");
    assert_eq!(click("four", "mute"), ["four/mute"]);
    // The card does not open while its action runs.
    board.engine.hold(true);
    press("two", "drawer");
    pointer.act(&window.card_for("two").unwrap(), [60.0, 45.0], &["click", "1"]);
    board.engine.hold(false);
    assert_eq!(routes(&board), ["two/drawer-in"]);
    assert_eq!(click("two", "read"), ["two/mark-read"]);
    assert_eq!(click("three", "read"), ["three/discard-result"]);
    // A pin moves its card only after the pointer was still for a second.
    let reply = with_pins(&mut threads, &["two"]);
    say_list(&board, &threads);
    board.engine.say("/api/threads/two/pin", &reply);
    assert_eq!(click("two", "pin"), ["two/pin"]);
    assert_ne!(order(window)[0], "two");
    run_for(1100);
    assert_eq!(order(window)[0], "two");
    // Directly after an action, a click on the card opens the session once.
    for id in ["two", "four"] {
        pointer.act(&window.card_for(id).unwrap(), [60.0, 45.0], &["click", "1"]);
        assert_eq!(routes(&board), [format!("{id}/open")]);
    }
    assert_eq!(click("one", "read"), ["one/mark-read"]);
    pointer.act(window, [3.0, window.height() as f32 - 3.0], &[]);
    check_keys_on_the_buttons(&board, |key| {
        xdotool(&["key", key]);
        run_for(200);
    });
}

pub fn a_drag_of_a_pin_moves_it() {
    let pin = |id: &str, index: i32| session(id, json!({ "pinned": true, "pinIndex": index }));
    let board = board_of(&[pin("one", 0), pin("two", 1), pin("three", 2)], 1, (520, 500));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    let [first, last] = ["one", "three"].map(|id| window.card_for(id).unwrap());
    sent(&board);
    pointer.act(&first, [60.0, 45.0], &["mousedown", "1"]);
    pointer.act(&first, [60.0, 60.0], &[]);
    pointer.act(&last, [60.0, 20.0], &[]);
    pointer.act(&last, [60.0, 60.0], &["mouseup", "1"]);
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("one/move-pin".to_owned(), json!({ "targetId": "three", "placement": "after" }))]);
}

pub fn the_keys_of_a_card_act_with_alt() {
    let unread = json!({ "unread": true, "pending": true });
    let board = board_of(&[session("one", unread), session("two", json!({}))], 1, (520, 500));
    let window = &board.window;
    let _pointer = Pointer::new(window.upcast_ref());
    window.state().copy.set_clipboard.set(|_, _| Ok(()));
    let card = window.card_for("one").unwrap();
    sent(&board);
    for (key, route, body) in [
        ("alt+p", Some("one/pin"), json!({})),
        ("alt+m", Some("one/mute"), json!({ "durationMs": 1_800_000 })),
        ("alt+d", Some("one/drawer-in"), json!({})),
        ("alt+c", None, Value::Null),
        ("alt+r", Some("one/mark-read"), json!({})),
    ] {
        card.grab_focus();
        run_for(100);
        xdotool(&["key", key]);
        if route.is_some() {
            wait_for_requests(&board, 1);
        }
        run_for(300);
        wait_for_answers(&board);
        let expected: Vec<_> = route.map(|route| (route.to_owned(), body)).into_iter().collect();
        assert_eq!(sent(&board), expected, "{key}");
    }
    card.grab_focus();
    xdotool(&["key", "Menu"]);
    run_for(400);
    let shown = context_menu(window).unwrap();
    assert!(shown.is_mapped());
    xdotool(&["key", "Escape"]);
    run_for(300);
    assert!(!shown.get_visible());
    assert_eq!(focus(window).as_ref(), Some(&card));
}

/// The toast goes with Escape on the board. An open popover takes its Escape first, and the toast stays.
pub fn the_escape_of_a_popover_keeps_the_toast() {
    let threads = [session("cli", json!({ "canOpen": false, "surface": "cli" })), session("two", json!({}))];
    let board = board_of(&threads, 1, (700, 500));
    let window = &board.window;
    let pointer = Pointer::new(window.upcast_ref());
    let card = window.card_for("cli").unwrap();
    let has_toast = || window.state().opening.no_open_toast.borrow().is_some();
    sent(&board);
    pointer.act(&card, [60.0, 45.0], &["click", "1"]);
    assert!(has_toast());
    // A click on the same card shows a new one.
    pointer.act(&card, [60.0, 45.0], &["click", "1"]);
    assert!(has_toast());
    xdotool(&["key", "Escape"]);
    run_for(300);
    assert!(!has_toast());
    for way in ["the menu", "the filters", "the row panel"] {
        match way {
            "the menu" => window.widgets().menu_button.popup(),
            "the filters" => window.open_filters_popover(),
            _ => window.show_context(&card, None, None),
        }
        run_for(400);
        window.open_row(&card, None);
        xdotool(&["key", "Escape"]);
        run_for(300);
        assert!(has_toast(), "{way}");
        let filters = window.state().filters.popover.borrow().clone();
        assert!(context_menu(window).is_none() && filters.is_none_or(|popover| !popover.get_visible()));
        xdotool(&["key", "Escape"]);
        run_for(300);
        assert!(!has_toast(), "{way}");
    }
    assert!(routes(&board).is_empty());
    // Escape in the search field clears the search and keeps the toast.
    let search = &window.widgets().search;
    window.open_row(&card, None);
    search.set_text("release");
    search.grab_focus();
    run_for(200);
    xdotool(&["key", "Escape"]);
    run_for(300);
    assert!(search.text().is_empty() && has_toast());
    assert!(window.dismiss_no_open_toast(None));
    // A click on a button of the card and the right button show no toast.
    board.engine.say_with("/api/threads/cli/pin", 500, &json!({ "error": "Cannot change this session." }), None);
    pointer.act(&card, [30.0, 60.0], &[]);
    pointer.act(&parts_of(&card).pin_button.unwrap(), MIDDLE, &["click", "1"]);
    assert_eq!(routes(&board), ["cli/pin"]);
    assert!(!has_toast());
    pointer.act(&card, [60.0, 45.0], &["click", "3"]);
    run_for(300);
    assert!(context_menu(window).unwrap().get_visible() && !has_toast());
    close_panel(window);
}

// The chat pane

pub fn the_enter_key_sends_a_message_and_shift_enter_gives_a_new_line() {
    let board = board_of(&[remote("one", json!({}))], 1, (900, 600));
    say(&board, "one", "chat", 200, &page(&[]));
    let chat = open(&board, "one");
    let pointer = Pointer::new(board.window.upcast_ref());
    // The open gives the text field the focus, and a click on it keeps it there.
    pointer.held_click(&chat.parts.entry);
    sent(&board);
    xdotool(&["type", "--delay", "30", "first"]);
    xdotool(&["key", "shift+Return"]);
    xdotool(&["type", "--delay", "30", "second"]);
    run_for(300);
    assert_eq!(chat.draft(), "first\nsecond");
    assert!(sent(&board).is_empty());
    xdotool(&["key", "Return"]);
    wait_for_requests(&board, 1);
    run_for(300);
    let messages = sent(&board);
    assert_eq!((messages[0].0.as_str(), &messages[0].1["text"]), ("one/message", &json!("first\nsecond")));
    assert_eq!(chat.draft(), "");
}

/// A vertical wheel over a code block scrolls the chat and not the block.
pub fn the_wheel_over_a_code_block_scrolls_the_chat() {
    let board = board_of(&[remote("one", json!({}))], 1, (900, 600));
    let code = format!("```\n{}```", format!("{}\n", "a long line ".repeat(20)).repeat(20));
    let turns: Vec<_> = (0..6).map(|index| json!({ "role": "assistant", "text": code, "atMs": index })).collect();
    say(&board, "one", "chat", 200, &page(&turns));
    let chat = open(&board, "one");
    let pointer = Pointer::new(board.window.upcast_ref());
    let (scroll, adjustment) = (&chat.parts.scroll, chat.adjustment());
    let end = adjustment.value();
    pointer.act(scroll, [150.0, 100.0], &[]);
    pointer.act(scroll, [150.0, 110.0], &["click", "4"]);
    run_for(500);
    assert!(end > 0.0 && adjustment.value() < end, "{} of {end}", adjustment.value());
}

/// The buttons of an approval do not work in the first second.
pub fn a_click_on_allow_counts_only_after_one_second() {
    let row = remote("one", json!({ "approval": approval_request("b", json!({})) }));
    let board = board_of(&[row], 1, (900, 600));
    say(&board, "one", "chat", 200, &page(&[]));
    let chat = open(&board, "one");
    let pointer = Pointer::new(board.window.upcast_ref());
    let card = approval_card(&chat);
    let allow = card.buttons[1].clone();
    run_for(1200);
    sent(&board);
    card.arm();
    pointer.held_click(&allow);
    assert!(sent(&board).is_empty());
    wait_until(|| card.is_armed.get());
    run_for(300);
    pointer.held_click(&allow);
    wait_for_requests(&board, 1);
    wait(&board, &chat);
    let body = json!({ "requestId": "b".repeat(32), "decision": "allow" });
    assert_eq!(sent(&board), [("one/answer".into(), body)]);
}

/// Tab goes from the note through the buttons of the card to the text field.
pub fn the_tab_key_goes_through_an_approval_card() {
    let row =
        remote("one", json!({ "approval": approval_request("b", json!({ "allowAlwaysLabel": "Always allow" })) }));
    let board = board_of(&[row], 1, (900, 600));
    say(&board, "one", "chat", 200, &page(&[]));
    let chat = open(&board, "one");
    let _pointer = Pointer::new(board.window.upcast_ref());
    let card = approval_card(&chat);
    wait_until(|| card.is_armed.get());
    card.entry.as_ref().unwrap().grab_focus();
    let mut stops: Vec<gtk::Widget> = card.buttons.iter().map(|button| button.clone().upcast()).collect();
    stops.push(chat.parts.entry.clone().upcast());
    for stop in stops {
        xdotool(&["key", "Tab"]);
        run_for(200);
        assert_eq!(focus(&board.window), Some(stop));
    }
}

/// The editors of Preferences
pub mod preferences_input {
    use adw::prelude::*;
    use asb_board::logic::cards::source_form::SOURCE_COLOR_PRESETS;

    use super::{Pointer, xdotool};
    use crate::harness::run_for;
    use crate::preferences::{Phone, Profiles, all};

    fn press(key: &str) {
        xdotool(&["key", key]);
        run_for(300);
    }

    /// The dialog of the first profile, opened with a click on its row
    fn open_dialog() -> (Profiles, Pointer) {
        let editor = Profiles::open();
        editor.dialog().cancel_button.emit_clicked();
        editor.page.settle();
        let pointer = Pointer::new(editor.page.window());
        pointer.held_click(&editor.row("Main").row);
        run_for(300);
        assert!(editor.is_editing.get() && editor.dialog().dialog.is_mapped());
        (editor, pointer)
    }

    pub fn the_app_list_opens_and_escape_closes_the_list_and_then_the_dialog() {
        let (editor, pointer) = open_dialog();
        let dialog = editor.dialog();
        let list = all::<gtk::Popover>(&dialog.provider).remove(0);
        pointer.held_click(&dialog.provider);
        run_for(300);
        assert!(list.is_mapped());
        press("Escape");
        assert!(!list.is_mapped() && dialog.dialog.is_mapped());
        press("Escape");
        assert!(!editor.is_editing.get() && !dialog.dialog.is_mapped());
        // The row of the profile has the focus again.
        let focus = gtk::prelude::GtkWindowExt::focus(editor.page.window());
        assert_eq!(focus.as_ref(), Some(editor.row("Main").row.upcast_ref()));
    }

    pub fn tab_goes_through_the_buttons_and_the_fields_of_the_dialog() {
        let (editor, _pointer) = open_dialog();
        let dialog = editor.dialog();
        dialog.cancel_button.grab_focus();
        let fields: [&gtk::Widget; 3] =
            [dialog.save_button.upcast_ref(), dialog.name.upcast_ref(), dialog.provider.upcast_ref()];
        for field in fields {
            press("Tab");
            let focus = gtk::prelude::GtkWindowExt::focus(editor.page.window()).unwrap();
            assert!(focus == *field || focus.is_ancestor(field), "{focus:?}");
        }
    }

    pub fn a_click_on_a_color_swatch_sets_the_color() {
        let (editor, pointer) = open_dialog();
        let dialog = editor.dialog();
        let swatch = dialog.preset_markers[1].parent().unwrap();
        // The page of the dialog scrolls to the focus.
        swatch.grab_focus();
        run_for(300);
        pointer.held_click(&swatch);
        run_for(300);
        assert_eq!(dialog.color_row.subtitle().unwrap(), SOURCE_COLOR_PRESETS[1].1);
        assert!(editor.is_dirty());
    }

    pub fn a_click_on_a_phone_switch_changes_it() {
        let phone = Phone::with_text_off();
        phone.page.settle();
        let pointer = Pointer::new(phone.page.window());
        pointer.held_click(&phone.send_text);
        run_for(300);
        assert!(phone.send_text.is_active() && phone.answer.get_sensitive());
    }

    pub fn preferences_window_narrow_list_back_escape_and_choice_list() {
        let board = super::Board::shown();
        board.window.open_preferences();
        let preferences = board.window.preferences().unwrap();
        let pointer = Pointer::new(preferences.window().upcast_ref());

        // Choice list popover opens on click and closes on Escape without closing Preferences.
        let choice = &board.window.pages().card_limit_setting;
        let popover = all::<gtk::Popover>(choice).remove(0);
        pointer.held_click(choice);
        run_for(300);
        assert!(popover.is_mapped());
        press("Escape");
        assert!(!popover.is_mapped() && preferences.is_open());

        // Wide Escape hides Preferences.
        press("Escape");
        assert!(!preferences.is_open());

        // Narrow layout: section list click opens section, Back returns to list, Escape goes back then hides.
        board.window.open_preferences();
        preferences.window().set_default_size(420, 560);
        run_for(400);
        assert!(preferences.is_narrow() && preferences.pages.visible_child_name().as_deref() == Some("list"));
        let pointer = Pointer::new(preferences.window().upcast_ref());
        let first_row = preferences.section_list.row_at_index(0).unwrap();
        pointer.held_click(&first_row);
        run_for(300);
        assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("section"));
        assert!(preferences.back.get_visible());
        pointer.held_click(&preferences.back);
        run_for(300);
        assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("list"));
        pointer.held_click(&first_row);
        run_for(300);
        assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("section"));
        press("Escape");
        assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("list"));
        press("Escape");
        assert!(!preferences.is_open());
        board.window.close();
    }
}

/// The Messages window
pub mod messages_input {
    use adw::prelude::*;
    use asb_board::logic::messages::threads::Thread;

    use super::{Pointer, xdotool};
    use crate::harness::buttons;
    use crate::harness::run_for;
    use crate::messages_window::{Live, Sample, Shown};

    pub(super) fn press(keys: &str) {
        xdotool(&["key", keys]);
        run_for(300);
    }

    pub fn board_and_search_shortcuts_open_the_application_windows() {
        let program = crate::application::Program::with_board(|_| ());
        let board = program.board();
        let focus = || Pointer::new(board.upcast_ref());
        for search in [false, true] {
            focus();
            if search {
                board.open_search();
                crate::harness::settle(&board);
                assert!(board.widgets().search_focus.contains_focus());
            }
            press("ctrl+m");
            assert!(program.is_shown());
            assert!(board.widgets().search.text().is_empty());
            program.messages().window.close();
            crate::harness::settle(&board);
        }
        for search in [true, false] {
            focus();
            if search {
                board.open_search();
                crate::harness::settle(&board);
                assert!(board.widgets().search_focus.contains_focus());
            }
            press("ctrl+comma");
            let preferences = board.preferences().unwrap();
            assert!(preferences.is_open());
            assert!(board.widgets().search.text().is_empty());
            preferences.window().set_visible(false);
            crate::harness::clear_focus(&board);
        }
        focus();
        press("ctrl+w");
        assert!(board.get_visible() && !board.state().is_closed.get());
    }

    fn shown() -> (Shown, Pointer) {
        let shown = Shown::with(Sample::new(), "7d");
        let pointer = Pointer::new(shown.base().window.upcast_ref());
        // Out of the table, where the pointer lights a seat
        xdotool(&["mousemove", "--window", &pointer.id, "4", "4"]);
        run_for(300);
        (shown, pointer)
    }

    pub fn a_click_on_a_recent_row_opens_its_thread_and_two_escapes_close_the_window() {
        let (shown, pointer) = shown();
        let row = shown.stats.recent_rows.borrow()[0].clone();
        pointer.held_click(&row);
        run_for(500);
        assert!(matches!(shown.kind(), Some(Thread::Pair(_))));
        assert_eq!(shown.page_name(), "thread");
        press("Escape");
        assert_eq!(shown.kind(), None);
        assert!(shown.base().window.get_visible());
        run_for(500);
        press("Escape");
        assert!(shown.base().is_closed());
    }

    pub fn alt_left_goes_back_and_alt_up_and_down_step_through_the_time_threads() {
        let (shown, _pointer) = shown();
        shown.open_thread(Thread::All);
        shown.rest();
        shown.show_session("docs", "");
        shown.rest();
        // The seat has the focus now. It takes each arrow key, also with Alt, and moves the focus.
        let focus = || gtk::prelude::GtkWindowExt::focus(&shown.base().window);
        let seat = focus();
        press("alt+Left");
        assert_eq!(shown.kind(), Some(Thread::Session("docs".into())));
        assert_ne!(focus(), seat);
        shown.page.back.grab_focus();
        press("alt+Left");
        assert_eq!(shown.kind(), Some(Thread::All));
        press("alt+Up");
        assert_eq!(shown.kind(), Some(Thread::All));
        press("alt+Left");
        assert_eq!(shown.kind(), None);
        let buckets = shown.stats.count_strip.state().buckets;
        let full: Vec<usize> = (0..buckets.len()).filter(|index| buckets[*index].count > 0).collect();
        shown.open_bucket(full[full.len() - 1], false);
        shown.rest();
        let newest = shown.kind();
        press("alt+Up");
        assert_ne!(shown.kind(), newest);
        assert!(shown.stack().is_empty());
        press("alt+Down");
        assert_eq!(shown.kind(), newest);
    }

    pub fn the_wheel_at_the_pinned_day_line_scrolls_the_list() {
        let (shown, pointer) = shown();
        shown.open_thread(Thread::All);
        shown.rest();
        let scroll = shown.page.scroll.vadjustment();
        let before = scroll.value();
        assert!(before > 0.0 && shown.page.sticky_day.is_mapped());
        let middle = |length: i32| length as f32 / 2.0;
        let day = &shown.page.sticky_day;
        pointer.act(day, [middle(day.width()), middle(day.height())], &["click", "4"]);
        run_for(500);
        assert!(scroll.value() < before);
        assert!(!shown.page.is_at_bottom());
    }

    pub fn the_tab_key_goes_through_the_links_and_shows_each_one() {
        let (shown, _pointer) = shown();
        shown.open_thread(Thread::All);
        shown.rest();
        shown.page.back.grab_focus();
        let (list, scroll) = (&shown.page.list, &shown.page.scroll);
        let mut links = Vec::new();
        for _ in 0..12 {
            press("Tab");
            let focus = gtk::prelude::GtkWindowExt::focus(&shown.base().window);
            let Some(link) = focus.filter(|widget| widget.has_css_class("asb-msg-route-link")) else { continue };
            assert!(link.is_ancestor(list));
            let place = link.compute_bounds(scroll).unwrap();
            assert!(place.y() >= 0.0 && place.y() + place.height() <= scroll.height() as f32, "{place:?}");
            links.push(link);
        }
        assert!(links.len() >= 2);
    }

    /// The window with a thread that needs several steps, and All messages opened by a click
    fn all_messages(width: i32, height: i32) -> (Live, Pointer) {
        let live = Live::new();
        live.say_long_messages(30);
        live.present();
        let window = &live.window;
        window.base().window.set_default_size(width, height);
        let pointer = Pointer::new(window.base().window.upcast_ref());
        let row = window.stats.recent_rows.borrow()[0].parent().unwrap().last_child().unwrap();
        let outer = window.layout.narrow_scroll.vadjustment();
        if window.layout.narrow_scroll.is_mapped() {
            let place = row.compute_point(&window.layout.narrow_box, &gtk::graphene::Point::zero()).unwrap();
            outer.set_value(f64::from(place.y()) - 200.0);
            run_for(200);
        }
        pointer.held_click(&row);
        live.wait_for_list();
        assert_eq!(window.thread().unwrap().thread, Thread::All);
        (live, pointer)
    }

    pub fn the_back_button_of_a_narrow_window_returns_to_the_place_of_the_reader() {
        let (live, pointer) = all_messages(480, 640);
        let window = &live.window;
        let (outer, scroll) = (window.layout.narrow_scroll.vadjustment(), &window.layout.narrow_scroll);
        for _ in 0..3 {
            let place = outer.value();
            assert!(place > 0.0);
            let is_in_view = |link: &gtk::Button| {
                let bounds = link.compute_bounds(scroll).unwrap();
                bounds.y() > 0.0 && bounds.y() + bounds.height() < scroll.height() as f32
            };
            let links = buttons(window.page.list.upcast_ref());
            let link = links.iter().find(|link| link.has_css_class("asb-msg-route-link") && is_in_view(link)).unwrap();
            pointer.held_click(link);
            live.wait_for_list();
            assert!(matches!(window.thread().unwrap().thread, Thread::Pair(_)));
            pointer.held_click(&window.page.back);
            live.wait_for_list();
            assert_eq!(window.thread().unwrap().thread, Thread::All);
            assert_eq!(outer.value(), place);
        }
    }

    pub fn enter_on_a_link_opens_its_thread_at_the_end_with_no_focus() {
        let (live, _pointer) = all_messages(968, 760);
        let window = &live.window;
        let focus = || gtk::prelude::GtkWindowExt::focus(&window.base().window);
        for _ in 0..6 {
            while !focus().is_some_and(|widget| widget.has_css_class("asb-msg-route-link")) {
                press("Tab");
            }
            press("Return");
            live.wait_for_list();
            assert!(matches!(window.thread().unwrap().thread, Thread::Pair(_)));
            assert_eq!(focus(), None);
            let place = window.page.scroll.vadjustment();
            assert!(window.page.is_at_bottom());
            assert_eq!(place.value(), place.upper() - place.page_size());
            window.back_thread();
            live.wait_for_list();
        }
    }
}

/// The Usage window
pub mod usage_input {
    use adw::prelude::*;
    use asb_board::logic::usage::Metric;
    use asb_board::logic::usage::window::Split;

    use super::messages_input::press;
    use super::{Pointer, xdotool};
    use crate::application::Program;
    use crate::harness::{run_for, settle};
    use crate::preferences::all;
    use crate::usage_window::Shown;

    fn shown() -> (Shown, Pointer) {
        let shown = Shown::new();
        let pointer = Pointer::new(shown.base().window.upcast_ref());
        // Out of the charts, where the pointer has a cursor
        xdotool(&["mousemove", "--window", &pointer.id, "4", "4"]);
        run_for(300);
        (shown, pointer)
    }

    fn focus(shown: &Shown) -> gtk::Widget {
        gtk::prelude::GtkWindowExt::focus(&shown.base().window).unwrap()
    }

    pub fn a_held_click_on_cost_closes_the_period_menu_and_sets_cost() {
        let (shown, pointer) = shown();
        shown.set_metric(Metric::Tokens);
        run_for(100);
        let menu = all::<gtk::Popover>(&shown.base().period_menu).remove(0);
        pointer.held_click(&shown.base().period_menu);
        assert!(menu.is_mapped());
        pointer.held_click(&shown.toolbar.metrics[0]);
        assert!(!menu.get_visible());
        assert_eq!(shown.metric(), Metric::Cost);
    }

    pub fn a_check_in_the_machine_filter_changes_the_numbers_and_keeps_the_filter_open() {
        let (shown, pointer) = shown();
        let filter = &shown.toolbar.filter;
        pointer.held_click(filter);
        let popover = filter.popover().unwrap();
        assert!(popover.is_mapped());
        assert_eq!(shown.machine_rows().len(), 3);
        pointer.held_click(&shown.check("studio"));
        assert_eq!(shown.machine_rows(), ["Desk", "Laptop"]);
        assert!(popover.is_mapped());
        // The focus is on the check, so the space key puts it on again.
        press("space");
        assert_eq!(shown.machine_rows().len(), 3);
        press("Escape");
        assert!(!popover.get_visible() && shown.base().window.get_visible());
        let focus = focus(&shown);
        assert!(focus == *filter || focus.is_ancestor(filter), "the focus is on {focus:?}");
    }

    pub fn escape_closes_the_open_menu_and_then_the_usage_window() {
        let (shown, _pointer) = shown();
        let menu = all::<gtk::Popover>(&shown.base().period_menu).remove(0);
        shown.base().period_menu.grab_focus();
        press("space");
        assert!(menu.get_visible());
        press("Escape");
        assert!(!menu.get_visible() && shown.base().window.get_visible());
        let filter = &shown.toolbar.filter;
        filter.popup();
        run_for(200);
        assert!(filter.popover().unwrap().get_visible());
        press("Escape");
        assert!(!filter.popover().unwrap().get_visible() && shown.base().window.get_visible());
        press("ctrl+Escape");
        assert!(shown.base().window.get_visible());
        press("Escape");
        assert!(!shown.base().window.get_visible() && shown.base().is_closed());
    }

    pub fn ctrl_t_and_ctrl_b_change_the_metric_and_the_split() {
        let (shown, _pointer) = shown();
        let state = || (shown.metric(), shown.split());
        assert_eq!(state(), (Metric::Cost, Split::App));
        press("ctrl+t");
        assert_eq!(state(), (Metric::Tokens, Split::App));
        press("ctrl+b");
        assert_eq!(state(), (Metric::Tokens, Split::Machine));
        press("ctrl+t");
        press("ctrl+b");
        assert_eq!(state(), (Metric::Cost, Split::App));
    }

    /// The two key handlers of 1.26.0 do not read the modifiers, so an arrow with Alt moves the cursor too.
    pub fn the_arrow_keys_move_the_cursors_of_the_ring_and_the_chart() {
        let (shown, _pointer) = shown();
        let (ring, chart) = (&shown.page.round, &shown.page.chart);
        let last = chart.state().bars.len() - 1;
        ring.grab_focus();
        for (key, arc) in [("Right", 0), ("Right", 1), ("alt+Right", 2), ("Left", 1), ("Home", 0), ("Left", 0)] {
            press(key);
            assert_eq!(ring.hover(), Some(arc), "{key}");
        }
        press("Escape");
        assert_eq!(ring.hover(), None);
        chart.grab_focus();
        let steps =
            [("Right", last), ("Left", last - 1), ("alt+Left", last - 2), ("End", last), ("Right", last), ("Home", 0)];
        for (key, bucket) in steps {
            press(key);
            assert_eq!(chart.state().hover, Some(bucket), "{key}");
        }
        press("Escape");
        assert_eq!(chart.state().hover, None);
        assert!(shown.base().window.get_visible());
        press("Escape");
        assert!(shown.base().is_closed());
    }

    pub fn the_space_and_enter_keys_on_other_sessions_show_more() {
        let (shown, _pointer) = shown();
        let count = || shown.tables.sessions.observe_children().n_items();
        shown.tables.more_button().unwrap().grab_focus();
        settle(&shown.base().window);
        for key in ["space", "Return"] {
            let (rows, button) = (count(), shown.tables.more_button().unwrap());
            assert!(button.has_focus());
            press(key);
            assert!(count() > rows, "{key}");
            assert!(shown.tables.more_button().is_none_or(|next| next != button));
        }
        assert!(focus(&shown).is_mapped());
    }

    /// The Usage steps of `test_menu_actions_and_keys_open_the_windows_in_every_asb_window`
    pub fn the_keys_open_the_usage_window_in_every_window_of_the_application() {
        let program = Program::with_board(|_| ());
        let board = program.board();
        let point_at = |window: &gtk::Window| {
            let title = window.title();
            Pointer::new(window);
            window.set_title(title.as_deref());
        };
        let close = |kind: &str| {
            program.window_of(kind).window.close();
            settle(&board);
            assert!(!program.is_kind_shown(kind));
        };
        point_at(board.upcast_ref());
        press("ctrl+u");
        assert!(program.is_kind_shown("usage"));
        let usage = program.window_of("usage");
        point_at(usage.window.upcast_ref());
        press("ctrl+m");
        assert!(program.is_kind_shown("messages"));
        point_at(usage.window.upcast_ref());
        press("ctrl+w");
        assert!(!program.is_kind_shown("usage"));
        point_at(program.messages().window.upcast_ref());
        press("ctrl+u");
        assert!(program.is_kind_shown("usage"));
        close("usage");
        close("messages");

        for (key, is_open) in [("ctrl+u", true), ("ctrl+shift+u", false)] {
            point_at(board.upcast_ref());
            board.open_search();
            settle(&board);
            assert!(board.widgets().search_focus.contains_focus());
            press(key);
            assert_eq!(program.is_kind_shown("usage"), is_open, "{key}");
            if is_open {
                assert!(board.widgets().search.text().is_empty());
                close("usage");
            }
        }
        press("Escape");
        press("Escape");
        assert!(!program.is_kind_shown("usage"));

        board.open_preferences();
        let preferences = board.preferences().unwrap();
        point_at(preferences.window().upcast_ref());
        press("ctrl+u");
        assert!(program.is_kind_shown("usage"));
        close("usage");
        preferences.window().set_visible(false);
    }
}
