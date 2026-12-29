//! The row panel, the actions, the opens, and the toast over time, ported from test/asb_native_test.py and test/asb_native_logic_test.py.
//! `panel_scenes` compares the looks and the texts of the panel with the baseline.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use asb_board::board::panel_rows::RowPanel;
use asb_board::board::window::SwitchboardWindow;
use asb_board::logic::cards::times::{MUTE_CHOICES, drawer_caption_text, mute_end_text, now_ms};
use asb_board::logic::layout_file::read_layout;
use asb_board::logic::tooltip::tooltip_model;
use asb_board::ui::host::{Card, CardParts};
use gtk::{gdk, glib, graphene};
use serde_json::{Value, json};

use crate::cards::{board_of, parts, point, session, small_board, without};
use crate::comparison::accessible_text;
use crate::control_scenes::{animate, card, clear_focus, focus};
use crate::controls::{HELD_KEYS, children, ink, name_of, order};
use crate::harness::{FixedClock, run_for, settle, wait_until};
use crate::panel_scenes::{close_panel, context_menu, show_panel, title_of};
use crate::window::{Board, DASHBOARD, NOW, assert_window_ends, row, sessions};
use crate::window_scenes::dashboard;

const NONE: gdk::ModifierType = gdk::ModifierType::empty();

/// The requests for sessions since the last call, with their bodies
pub fn sent(board: &Board) -> Vec<(String, Value)> {
    let requests = board.engine.take_requests();
    let requests = requests.iter().filter_map(|line| line.strip_prefix("POST /api/threads/")?.split_once(" ["));
    let body = |rest: &str| serde_json::from_str(rest.split_once("] ").unwrap().1).unwrap();
    requests.map(|(route, rest)| (route.to_owned(), body(rest))).collect()
}

/// Waits until the requests for sessions have their answers.
pub fn wait_for_answers(board: &Board) {
    let state = board.window.state();
    wait_until(|| state.actions.running.borrow().is_empty() && state.opening.sessions.borrow().is_empty());
    board.wait();
}

pub fn wait_for_requests(board: &Board, count: usize) {
    let is_action = |line: &String| line.starts_with("POST /api/threads/");
    wait_until(|| board.engine.requests().iter().filter(|line| is_action(line)).count() == count);
}

pub fn say_list(board: &Board, threads: &[Value]) {
    board.engine.say(DASHBOARD, &dashboard(json!({ "threads": threads, "persistentUnread": false })));
}

fn change(threads: &mut [Value], id: &str, fields: Value) {
    crate::card_scenes::change_row(threads, id, fields);
}

fn thread(threads: &[Value], id: &str) -> Value {
    json!({ "changed": true, "marked": true, "thread": threads.iter().find(|row| row["id"] == id).unwrap() })
}

/// Opens the panel of a card and waits until it is on the screen.
pub fn open(window: &SwitchboardWindow, id: &str) -> (gtk::Popover, Rc<RowPanel>) {
    let popover = show_panel(window, id, None);
    // The pointer of the display can be over the panel.
    popover.set_can_target(false);
    wait_until(|| popover.is_mapped());
    settle(&popover);
    let panel = RowPanel::of(&popover).unwrap();
    (popover, panel)
}

/// The visible action rows: slot and label
fn actions(panel: &RowPanel) -> Vec<(&'static str, String)> {
    use asb_board::logic::cards::panel::PANEL_SLOTS;
    let rows = PANEL_SLOTS.into_iter().zip(&panel.actions).filter(|(_, row)| row.button.get_visible());
    rows.map(|(slot, row)| (slot, row.label.label().into())).collect()
}

fn caption(row: &asb_board::board::panel_rows::PanelRow) -> String {
    row.caption.as_ref().unwrap().label()
}

fn description(widget: &impl IsA<gtk::Widget>) -> String {
    accessible_text(widget.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION).unwrap_or_default()
}

fn is_focused(window: &SwitchboardWindow, widget: &impl IsA<gtk::Widget>) -> bool {
    focus(window).as_ref() == Some(widget.upcast_ref())
}

fn layout_of(board: &Board) -> asb_board::logic::layout_file::BoardLayout {
    read_layout(&board.folder.path().join("layout.json")).unwrap()
}

/// The sessions of `FIXTURE`, with the second one pinned and one in the drawer
fn mixed_sessions() -> Vec<Value> {
    let claude =
        json!({ "provider": "claude-desktop-code", "providerLabel": "Claude Desktop Code", "cwd": "/example/Notes" });
    let with = |id: &str, fields: Value| {
        let mut row = session(id, claude.clone());
        row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        row
    };
    vec![
        session(
            "first",
            json!({ "title": "Verify native session switching", "state": "working", "updatedAtMs": NOW,
            "reason": "The local log has an open task.", "nativeUnread": true, "nativeAttention": true }),
        ),
        session(
            "second",
            json!({ "title": "Check keyboard focus after refresh", "pending": true, "unread": true,
            "pendingSource": "observed-completion", "pinned": true, "pinIndex": 0 }),
        ),
        session(
            "unknown",
            json!({ "title": "A session without a desktop link", "cwd": "/example/Tools", "state": "unknown",
            "canOpen": false, "updatedAtMs": NOW - 300_000 }),
        ),
        with(
            "claude:local_mock",
            json!({ "title": "Choose the folder for the next check", "state": "waiting", "pending": true,
            "updatedAtMs": NOW - 120_000, "pendingSource": "user-action", "actionRequired": true, "actionAttention": true }),
        ),
        with(
            "drawer",
            json!({ "title": "A result kept out of the way", "updatedAtMs": NOW - 240_000, "drawer": true,
            "manualUnread": true }),
        ),
    ]
}

// The panel

/// `test_native_context_menu_keyboard_and_disabled_open`, without the looks that `panel_scenes` compares
pub fn the_row_panel_opens_with_the_keys_and_follows_its_session() {
    let mut threads = mixed_sessions();
    let board = board_of(&threads, 0, (900, 700));
    let window = &board.window;
    let state = window.state();
    let unknown = card(window, "unknown");
    assert!(!unknown.downcast_ref::<gtk::ListBoxRow>().unwrap().is_activatable() && unknown.get_sensitive());
    assert!(!description(&card(window, "first")).contains("Unread in the original app."));
    let data = Card::of(&unknown).unwrap();
    let is_right_click = |controller: &gtk::EventController| {
        controller.downcast_ref::<gtk::GestureClick>().is_some_and(|gesture| gesture.button() == 3)
    };
    assert_eq!(data.controllers.borrow().iter().filter(|(controller, _)| is_right_click(controller)).count(), 1);
    for (key, modifiers) in [(gdk::Key::Menu, NONE), (gdk::Key::F10, gdk::ModifierType::SHIFT_MASK)] {
        assert!(window.row_key(key, modifiers, "unknown"));
        let popover = context_menu(window).unwrap();
        wait_until(|| popover.is_mapped());
        let panel = RowPanel::of(&popover).unwrap();
        assert!(!popover.is::<gtk::PopoverMenu>() && !popover.has_arrow() && popover.has_css_class("asb-row-panel"));
        assert_eq!(name_of(&popover), "A session without a desktop link");
        assert_eq!(panel.title.tooltip_text().unwrap(), "/example/Tools");
        assert_eq!(panel.open.label.label(), "Opens only in Codex");
        assert!(!panel.open.button.get_sensitive());
        assert_eq!(
            actions(&panel),
            [("read", "Mark unread"), ("mute", "Mute"), ("pin", "Pin")].map(|(a, b)| (a, b.into()))
        );
        assert_eq!(caption(&panel.open), "ASB cannot open this session.");
        assert_eq!(description(&panel.open.button), "ASB cannot open this session.");
        assert!(!window.row_key(gdk::Key::Down, NONE, "unknown"));
        popover.popdown();
        settle(window);
        assert!(context_menu(window).is_none());
        assert!(is_focused(window, &unknown));
    }

    let (popover, panel) = open(window, "second");
    // A failed action shows its error in the panel, which covers the card tooltip.
    assert!(!panel.error.get_visible());
    state.actions.errors.borrow_mut().insert("second".into(), "The server did not answer.".into());
    window.sync_row_panel();
    assert!(panel.error.get_visible() && panel.error.label() == "The server did not answer.");
    state.actions.errors.borrow_mut().clear();
    window.sync_row_panel();
    assert!(!panel.error.get_visible());
    // Earlier and Later at the ends of the pins send nothing.
    sent(&board);
    panel.action("pin-up").button.emit_clicked();
    panel.action("pin-down").button.emit_clicked();
    assert!(state.actions.running.borrow().is_empty() && sent(&board).is_empty());
    panel.action("drawer").button.emit_clicked();
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("second/drawer-in".into(), json!({}))]);
    assert_eq!(context_menu(window).as_ref(), Some(&popover));

    // While an action runs, every control stays sensitive and keeps the focus and its label, but is busy and does nothing.
    let read = &panel.action("read").button;
    read.grab_focus();
    board.engine.hold(true);
    read.emit_clicked();
    change(&mut threads, "second", json!({ "unread": false, "pending": false, "pendingSource": "" }));
    board.take_list(json!({ "threads": threads }));
    let rows = [&panel.open, panel.action("mute"), panel.action("pin"), panel.action("drawer"), panel.action("read")];
    let buttons: Vec<_> = rows.into_iter().chain(&panel.copies).map(|row| &row.button).collect();
    assert!(buttons.iter().all(|button| button.get_sensitive() && button.has_css_class("asb-action-pending")));
    assert_eq!(panel.action("read").label.label(), "Mark read");
    assert!(panel.action("drawer").button.get_visible() && is_focused(window, read));
    buttons.iter().for_each(|button| button.emit_clicked());
    assert_eq!(context_menu(window).as_ref(), Some(&popover));
    assert!(panel.copied.get().is_none() && state.opening.sessions.borrow().is_empty());
    say_list(&board, &threads);
    board.engine.say("/api/threads/second/mark-read", &thread(&threads, "second"));
    board.engine.hold(false);
    wait_for_answers(&board);
    settle(window);
    assert_eq!(sent(&board), [("second/mark-read".into(), json!({}))]);
    assert_eq!((panel.action("read").label.label().as_str(), name_of(read).as_str()), ("Mark unread", "Mark unread"));
    assert!(is_focused(window, read) && !read.has_css_class("asb-action-pending"));
    // The drawer is not offered now: its row keeps its place and its label, and does nothing.
    let drawer = panel.action("drawer");
    assert!(drawer.button.get_visible() && drawer.button.has_css_class("asb-action-pending"));
    assert_eq!(drawer.label.label(), "Put in drawer");
    drawer.button.emit_clicked();
    assert!(state.actions.running.borrow().is_empty());

    // Another panel closes the shown one, and a closed panel is freed: its handlers hold no reference to it.
    let weak = popover.downgrade();
    drop((popover, panel));
    // A clock tick that changes no shown data keeps the data of the panel, and does not write equal data again.
    let (popover, panel) = open(window, "first");
    let shown_data = || panel.data.borrow().as_ref().unwrap().title.as_ptr();
    let shown = shown_data();
    let clock = FixedClock::new(now_ms() as i64 + 2 * 86_400_000);
    window.update_clock();
    drop(clock);
    assert_eq!(shown_data(), shown);
    popover.popdown();
    let (popover, panel) = open(window, "drawer");
    wait_until(|| weak.upgrade().is_none());
    assert_eq!(actions(&panel)[0].1, "Mark read");
    assert_eq!(actions(&panel)[3], ("drawer", "Take out of drawer".into()));
    popover.popdown();
    let (popover, panel) = open(window, "claude:local_mock");
    assert_eq!(
        (caption(&panel.open).as_str(), panel.open.button.has_css_class("asb-panel-captioned")),
        ("Waits for your permission.", true)
    );
    let main = children(&panel.pages.child_by_name("main").unwrap());
    assert_eq!((&main[0], &main[1]), (panel.open.button.upcast_ref(), panel.messages.button.upcast_ref()));
    assert!(main[2].is::<gtk::Separator>() && main[3] == *panel.action("read").button.upcast_ref::<gtk::Widget>());
    // Open runs the card open path and closes the panel.
    panel.open.button.emit_clicked();
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("claude%3Alocal_mock/open".into(), json!({}))]);
    settle(window);
    assert!(context_menu(window).is_none() && !popover.get_visible());

    // A repack keeps the panel open on its row while the row stays on the board.
    let (popover, _) = open(window, "second");
    window.widgets().search.set_text("keyboard focus");
    wait_until(|| order(window) == ["second"]);
    settle(window);
    assert!(context_menu(window).as_ref() == Some(&popover) && popover.is_mapped());
    // A row that leaves the board closes its panel.
    window.widgets().search.set_text("no session has this title");
    wait_until(|| context_menu(window).is_none());
    window.widgets().search.set_text("");
    wait_until(|| order(window).len() > 1);
    let _ = WidgetExt::activate_action(window, "win.mark-unread", Some(&"unknown".to_variant()));
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("unknown/mark-unread".into(), json!({}))]);
    clear_focus(window);
}

/// `test_row_panel_no_grab_escape_focus_inactive_unmap_and_close`: the Escape is in `real_input`
pub fn the_row_panel_closes_when_the_focus_or_the_window_goes() {
    let board = board_of(&sessions(8), 1, (1000, 700));
    let window = &board.window;
    let show = || {
        window.present();
        wait_until(|| window.is_active());
        settle(window);
        let popover = open(window, "s2").0;
        assert!(!popover.is_autohide());
        popover
    };
    let popover = show();
    window.widgets().menu_button.grab_focus();
    wait_until(|| !popover.get_visible());
    assert!(!is_focused(window, &card(window, "s2")));
    let popover = show();
    let other = gtk::Window::new();
    other.present();
    wait_until(|| !popover.get_visible());
    other.destroy();
    let popover = show();
    window.set_visible(false);
    wait_until(|| !popover.get_visible());
    let popover = show();
    window.close();
    assert!(!popover.get_visible());
}

pub fn with_pins(threads: &mut [Value], order: &[&str]) -> Value {
    for row in threads.iter_mut() {
        let index = order.iter().position(|id| row["id"] == *id);
        row["pinned"] = json!(index.is_some());
        row["pinIndex"] = json!(index.map_or(-1, |index| index as i64));
    }
    json!({ "changed": true, "pinnedOrder": order })
}

/// `test_actual_menu_activation_multistate_and_pin_drag`: the unread setting is in `cards`
pub fn an_action_of_the_panel_keeps_the_panel_and_the_pins_move() {
    let mut threads = sessions(40);
    let board = board_of(&threads, 0, (1000, 700));
    let window = &board.window;
    let activate = |threads: &[Value], id: &str, slot: &str, labels: [&str; 2], (action, reply): (&str, Value)| {
        say_list(&board, threads);
        board.engine.say(&format!("/api/threads/{id}/{action}"), &reply);
        let (popover, panel) = open(window, id);
        let row = panel.action(slot);
        assert_eq!(row.label.label(), labels[0]);
        row.button.grab_focus();
        sent(&board);
        row.button.emit_clicked();
        for row in [row, &panel.open, panel.copy("absolute")] {
            assert!(row.button.get_sensitive() && row.button.has_css_class("asb-action-pending"));
        }
        assert_eq!(row.label.label(), labels[0]);
        wait_for_answers(&board);
        settle(window);
        // The panel stays open on its row, with the new row data, and the same slot keeps the focus.
        assert_eq!(context_menu(window).as_ref(), Some(&popover));
        assert!(popover.is_mapped() && popover.parent().as_ref() == Some(&card(window, id)));
        assert_eq!((row.label.label().as_str(), name_of(&row.button).as_str()), (labels[1], labels[1]));
        assert!(row.button.get_sensitive() && !row.button.has_css_class("asb-action-pending"));
        assert!(is_focused(window, &row.button));
        close_panel(window);
        sent(&board)
    };
    let thread_of = |id: &str| Card::of(&card(window, id)).unwrap().row.borrow().clone();
    change(
        &mut threads,
        "s30",
        json!({ "manualUnread": true, "unread": true, "pending": true, "pendingSource": "manual-unread" }),
    );
    let reply = ("mark-unread", thread(&threads, "s30"));
    let requests = activate(&threads, "s30", "read", ["Mark unread", "Mark read"], reply);
    assert_eq!(requests, [("s30/mark-unread".into(), json!({}))]);
    assert_eq!(thread_of("s30")["manualUnread"], true);
    let dot = parts(window, "s30").dot.unwrap();
    assert!(dot.has_css_class("asb-dot") && dot.width() == 7);
    change(
        &mut threads,
        "s30",
        json!({ "manualUnread": false, "unread": false, "pending": false, "pendingSource": "" }),
    );
    let reply = ("mark-read", thread(&threads, "s30"));
    let requests = activate(&threads, "s30", "read", ["Mark read", "Mark unread"], reply);
    assert_eq!(requests, [("s30/mark-read".into(), json!({}))]);
    assert_eq!((&thread_of("s30")["manualUnread"], &thread_of("s30")["state"]), (&json!(false), &json!("idle")));

    let mut pins: Vec<&str> = Vec::new();
    for id in ["s30", "s31", "s32"] {
        pins.push(id);
        let reply = ("pin", with_pins(&mut threads, &pins));
        activate(&threads, id, "pin", ["Pin", "Unpin"], reply);
    }
    wait_until(|| order(window)[..3] == ["s30", "s31", "s32"]);
    // Only the pin that the board drags can drop, and only on another pin.
    assert!(window.pin_drag_prepare("s1", (0.0, 0.0)).is_none());
    assert!(window.pin_drag_prepare("s30", (0.0, 0.0)).is_some());
    for (value, target) in
        [("unrelated", "s32"), ("asb-pin:unknown", "s32"), ("asb-pin:s30", "s39"), ("asb-pin:s30", "s30")]
    {
        assert!(!window.pin_drop(value, 0.0, target), "{value} {target}");
    }
    let reply = with_pins(&mut threads, &["s31", "s32", "s30"]);
    say_list(&board, &threads);
    board.engine.say("/api/threads/s30/move-pin", &reply);
    assert!(window.pin_drop("asb-pin:s30", 100.0, "s32"));
    assert!(!window.pin_drop("asb-pin:s30", 100.0, "s31"));
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("s30/move-pin".into(), json!({ "targetId": "s32", "placement": "after" }))]);
    wait_until(|| order(window)[..3] == ["s31", "s32", "s30"]);
    let reply = ("move-pin", with_pins(&mut threads, &["s31", "s30", "s32"]));
    let requests = activate(&threads, "s30", "pin-up", ["Move pin earlier", "Move pin earlier"], reply);
    assert_eq!(requests, [("s30/move-pin".into(), json!({ "targetId": "s32", "placement": "before" }))]);
    let reply = ("unpin", with_pins(&mut threads, &["s31", "s32"]));
    activate(&threads, "s30", "pin", ["Unpin", "Pin"], reply);
    wait_until(|| order(window)[..2] == ["s31", "s32"]);
    clear_focus(window);
}

thread_local! {
    static COPIED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The copied texts go in a list and not in a real clipboard.
fn keep_copies(window: &SwitchboardWindow) {
    COPIED.take();
    window.state().copy.set_clipboard.set(|_, text| {
        COPIED.with_borrow_mut(|texts| texts.push(text.into()));
        Ok(())
    });
}

fn icon_of(widget: &gtk::Widget) -> String {
    widget.downcast_ref::<gtk::Image>().unwrap().icon_name().unwrap().into()
}

/// `test_row_panel_copy_name_and_has_the_raised_surface`: the colors, also of a row under the pointer, a pressed row, and a row with the key focus,
/// are in `panel_scenes`
pub fn a_copy_in_the_row_panel_shows_its_check_and_its_error() {
    let id = "claude-proxy-1:local_aa";
    let mut threads = vec![session(id, json!({ "externalId": "local_aa" }))];
    let name = threads[0]["title"].as_str().unwrap().to_owned();
    let board = board_of(&threads, 1, (680, 600));
    let (window, state) = (&board.window, board.window.state());
    keep_copies(window);
    let (popover, panel) = open(window, id);
    let (full, button) = (panel.copy("absolute"), panel.copy("name"));
    assert_eq!(full.button.next_sibling().as_ref(), Some(button.button.upcast_ref()));
    assert_eq!(button.button.next_sibling().as_ref(), Some(panel.error.upcast_ref()));
    assert!(full.button.prev_sibling().unwrap().is::<gtk::Separator>());
    assert_eq!((name_of(&button.button).as_str(), description(&button.button)), ("Copy name", name.clone()));
    assert_eq!(panel.title.tooltip_text().unwrap().split('\n').nth(1), Some("local_aa"));
    // This session is from an old engine: the first row says why, has no action, and stays sensitive and focusable.
    let older = "The ASB engine is older. Quit ASB and start it again.";
    assert_eq!((caption(full).as_str(), description(&full.button).as_str()), (older, older));
    assert!(full.button.get_sensitive() && full.button.is_focusable());
    full.button.emit_clicked();
    assert!(COPIED.with_borrow(Vec::is_empty));
    assert_eq!(state.copy.feedback_ms.get(), 1600);
    state.copy.feedback_ms.set(300);
    // The button copies the exact name, and the panel stays open.
    button.button.emit_clicked();
    button.button.emit_clicked();
    assert_eq!(COPIED.take(), [name.clone(), name.clone()]);
    assert!(context_menu(window).as_ref() == Some(&popover) && popover.get_visible());
    assert_eq!(
        (icon_of(&button.icon).as_str(), button.label.label().as_str()),
        ("object-select-symbolic", "Copy name")
    );
    assert_eq!(description(&button.button), "Name copied");
    wait_until(|| !panel.copy_timer.is_set());
    assert_eq!((icon_of(&button.icon), description(&button.button)), ("edit-copy-symbolic".into(), name));
    // A refresh with a new title and ID updates the tooltips and ends the feedback of the old copy.
    button.button.emit_clicked();
    change(&mut threads, id, json!({ "title": "New title", "externalId": "local_bb" }));
    board.take_list(json!({ "threads": threads }));
    assert_eq!((icon_of(&button.icon), description(&button.button)), ("edit-copy-symbolic".into(), "New title".into()));
    assert_eq!(panel.title.tooltip_text().unwrap().split('\n').nth(1), Some("local_bb"));
    // A failed copy keeps the copy icon and shows its error below the list, also after an action error clears.
    state.copy.set_clipboard.set(|_, _| Err("no clipboard".into()));
    button.button.emit_clicked();
    let shown_error = || panel.error.get_visible().then(|| panel.error.label().to_string());
    let copy_error = Some("Cannot copy the name: no clipboard".to_owned());
    assert_eq!((shown_error(), icon_of(&button.icon)), (copy_error.clone(), "edit-copy-symbolic".into()));
    state.actions.errors.borrow_mut().insert(id.into(), "The server did not answer.".into());
    window.sync_row_panel();
    assert_eq!(shown_error().as_deref(), Some("The server did not answer."));
    state.actions.errors.borrow_mut().clear();
    window.sync_row_panel();
    assert_eq!(shown_error(), copy_error);
    keep_copies(window);
    button.button.emit_clicked();
    assert_eq!(shown_error(), None);
    close_panel(window);
}

/// The rest of `test_card_copy_kind_switch_tag_wheel_keys_click_and_feedback`: the keys, the click, and the feedback
pub fn a_copy_of_a_card_shows_its_check_and_its_line() {
    let absolute = "asb:1/0123456789abcdef/codex/one";
    let row = |id: &str, more: Value| {
        let mut row = session(id, json!({ "reference": absolute, "title": format!("Summarize {id}") }));
        row.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        row
    };
    let remote = json!({ "remote": true, "machineName": "Desk", "canOpen": false });
    let board = small_board(&[row("local", json!({})), row("remote", remote)]);
    let (window, state) = (&board.window, board.window.state());
    keep_copies(window);
    let local = parts(window, "local");
    let copy = local.copy_button.clone().unwrap();
    gtk::prelude::GtkWindowExt::set_focus(window, Some(&copy));
    gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
    window.key_focus_changed();
    let kind = || state.layout.borrow().copy_kind;
    for (key, choice) in [(gdk::Key::Up, "name"), (gdk::Key::Down, "absolute")] {
        assert!(window.row_key(key, gdk::ModifierType::ALT_MASK, "local"));
        assert_eq!((kind(), layout_of(&board).copy_kind), (choice, choice));
    }
    state.copy.feedback_ms.set(300);
    let page = || local.footer_stack.as_ref().unwrap().visible_child_name().unwrap();
    let line = |id: &str| parts(window, id).feedback.unwrap().label();
    let has_timer = |id: &str| Card::of(&card(window, id)).unwrap().copy_timer.is_set();
    assert_eq!(page(), "line");
    copy.emit_clicked();
    assert_eq!(COPIED.with_borrow(|texts| texts.last().cloned()).as_deref(), Some(absolute));
    assert_eq!((page().as_str(), line("local").as_str()), ("copied", "Absolute session copied"));
    // The footer shows the copied text, so the tooltip and the state stay.
    assert!(local.state.as_ref().unwrap().get_visible());
    assert_eq!(copy.tooltip_text().unwrap(), "Copy absolute reference. Scroll to change the kind.");
    assert_eq!(description(&copy), "Absolute session copied");
    wait_until(|| !has_timer("local"));
    assert_eq!(page(), "line");
    // Name copies the title.
    assert!(window.row_key(gdk::Key::Up, gdk::ModifierType::ALT_MASK, "local"));
    copy.emit_clicked();
    assert_eq!(
        (line("local").as_str(), copy.tooltip_text().unwrap().as_str()),
        ("Name copied", "Copy name. Scroll to change the kind.")
    );
    let far = parts(window, "remote").copy_button.unwrap();
    far.emit_clicked();
    assert_eq!(line("remote"), "Name copied");
    assert_eq!(COPIED.take()[1..], ["Summarize local", "Summarize remote"]);
    wait_until(|| !has_timer("local") && !has_timer("remote"));
    let (_, panel) = open(window, "local");
    panel.copy("name").button.emit_clicked();
    assert_eq!(caption(panel.copy("name")), "Name copied");
    wait_until(|| !panel.copy_timer.is_set());
    assert_eq!(caption(panel.copy("name")), "Name: the session title");
    // 1.26.0 shows no check on the card after a copy in the panel, but Alt+C in the panel shows it on both.
    assert!(!has_timer("local"));
    assert!(window.panel_key(&context_menu(window).unwrap(), gdk::Key::c, gdk::ModifierType::ALT_MASK));
    assert!(has_timer("local") && panel.copied.get() == Some("name"));
    wait_until(|| !has_timer("local"));
    assert!(sent(&board).is_empty());
    close_panel(window);
}

pub fn clipboard_text(window: &SwitchboardWindow) -> String {
    let text = WidgetExt::clipboard(window).read_text_future();
    glib::MainContext::default().block_on(text).unwrap().unwrap().into()
}

/// The part of `test_real_pointer_click_on_a_corner_button_does_not_open_the_session` with the keys: Up goes from the card `one` to the card
/// `two`, Tab goes through its buttons, and Space and Return on Copy only copy. `press` gives a key.
pub fn check_keys_on_the_buttons(board: &Board, press: impl Fn(&str)) {
    let window = &board.window;
    let [one, two] = ["one", "two"].map(|id| card(window, id));
    for card in [&one, &two] {
        window.ensure_card_controls(card);
    }
    let [first, second] = ["one", "two"].map(|id| parts(window, id));
    // The dot, the check in the Read button, and the drawer button
    let shown = |parts: &CardParts| {
        let read = parts.read_button.as_ref().unwrap().child().unwrap().first_child().unwrap().next_sibling().unwrap();
        let [dot, read, drawer] =
            [parts.dot.clone().unwrap().upcast(), read, parts.drawer_button.clone().unwrap().upcast()]
                .map(|widget| ink(&widget, &widget));
        (dot, read > 0, drawer)
    };
    let pin = |parts: &CardParts| parts.pin_button.clone().unwrap().upcast::<gtk::Widget>();
    settle(window);
    // The focus from a click does not change the card: the dot stays, and no drawer button shows.
    assert_eq!(window.focus_key().as_deref(), Some("one"));
    let flags = one.state_flags();
    assert!(flags.contains(gtk::StateFlags::FOCUS_WITHIN) && !flags.contains(gtk::StateFlags::PRELIGHT));
    assert!(!gtk::prelude::GtkWindowExt::gets_focus_visible(window) && !one.has_css_class("asb-key-focus"));
    assert_eq!(shown(&first), (255, false, 0));
    assert!(ink(&pin(&first), &pin(&first)) > 0);
    press("Up");
    settle(window);
    assert_eq!(focus(window).as_ref(), Some(&two));
    assert!(gtk::prelude::GtkWindowExt::gets_focus_visible(window));
    assert!(two.has_css_class("asb-key-focus") && !one.has_css_class("asb-key-focus"));
    assert_eq!((shown(&first), shown(&second)), ((255, false, 0), (255, false, 255)));
    let copy = second.copy_button.clone().unwrap();
    for button in
        [&second.drawer_button, &second.mute_button, &second.copy_button, &second.read_button, &second.pin_button]
    {
        press("Tab");
        settle(window);
        assert_eq!(focus(window).as_ref(), button.as_ref().map(Cast::upcast_ref));
        let is_read = *button == second.read_button;
        assert_eq!(shown(&second), if is_read { (0, true, 255) } else { (255, false, 255) });
        assert!(ink(copy.upcast_ref(), copy.upcast_ref()) > 0);
    }
    sent(board);
    let has_check = || {
        let icon = copy.child().and_downcast::<gtk::Image>().unwrap().icon_name();
        icon.as_deref() == Some("object-select-symbolic")
    };
    window.state().copy.feedback_ms.set(300);
    for key in ["space", "Return"] {
        copy.grab_focus();
        settle(window);
        WidgetExt::clipboard(window).set_text("old");
        press(key);
        // GTK shows the pressed button for a moment before it clicks.
        wait_until(has_check);
        assert_eq!(clipboard_text(window), "asb:0123/abcdefg2");
        assert!(sent(board).is_empty() && window.state().opening.sessions.borrow().is_empty());
        wait_until(|| !has_check());
    }
}

/// The sessions of that test
pub fn sessions_with_buttons() -> Vec<Value> {
    let unread =
        json!({ "unread": true, "pending": true, "completionAttention": true, "pendingSource": "observed-completion" });
    let mut threads = vec![
        session("one", unread.clone()),
        session("two", unread),
        session("three", json!({ "state": "working" })),
        session("four", json!({ "compactReference": "asb:0123/abcdefgh" })),
    ];
    change(&mut threads, "two", json!({ "compactReference": "asb:0123/abcdefg2" }));
    for (row, minutes) in threads.iter_mut().zip(1..) {
        row["updatedAtMs"] = json!(NOW - minutes * 60_000);
    }
    threads
}

/// The same keys from the display are in `real_input`.
pub fn the_keys_go_through_the_buttons_of_a_card() {
    let mut threads = sessions_with_buttons();
    with_pins(&mut threads, &["two"]);
    let board = board_of(&threads, 1, (700, 420));
    let window = &board.window;
    let read = parts(window, "one").read_button.unwrap();
    read.grab_focus();
    gtk::prelude::GtkWindowExt::set_focus_visible(window, false);
    check_keys_on_the_buttons(&board, |key| {
        gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
        let identity = window.focus_key().unwrap();
        match key {
            "Tab" => window.emit_move_focus(gtk::DirectionType::TabForward),
            _ => assert!(window.row_key(gdk::Key::from_name(key).unwrap(), NONE, &identity)),
        }
    });
    clear_focus(window);
}

// The toast

pub fn no_open_toast_says_why_a_card_does_not_open_and_offers_show_messages() {
    let titled = |id: &str, more: Value| {
        let mut row = session(id, json!({ "title": format!("Check the {id}"), "canOpen": false }));
        row.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        row
    };
    let threads = [
        titled("remote", json!({ "remote": true, "machineName": "studio", "surface": "app" })),
        titled("nameless", json!({ "remote": true, "surface": "cli" })),
        titled(
            "cli",
            json!({ "surface": "cli", "provider": "claude-desktop-code", "providerLabel": "Claude Code CLI" }),
        ),
        titled("opencode", json!({ "provider": "opencode", "providerLabel": "OpenCode" })),
        titled("other", json!({})),
        session("opens", json!({})),
    ];
    let board = board_of(&threads, 1, (1400, 600));
    let (window, state) = (&board.window, board.window.state());
    sent(&board);
    let toast = || state.opening.no_open_toast.borrow().clone();
    for (id, text) in [
        ("remote", "Runs on studio. Open it on studio."),
        ("nameless", "Runs on another machine. Open it on another machine."),
        ("cli", "Runs in a terminal. ASB does not open CLI sessions."),
        ("opencode", "ASB cannot open OpenCode sessions. Open it in OpenCode."),
        ("other", "ASB cannot open this session. Open it in Codex."),
    ] {
        let widget = card(window, id);
        assert!(!widget.downcast_ref::<gtk::ListBoxRow>().unwrap().is_activatable());
        // A card that cannot open has no number key (Ctrl+1 to Ctrl+9 number only cards that open).
        window.update_number_keys();
        assert!(!state.keys.number_keys.borrow().iter().any(|number| number == id));
        let mut previous: Option<adw::Toast> = None;
        let dismissed = Rc::new(RefCell::new(Vec::new()));
        for key in [None, Some(gdk::Key::Return), Some(gdk::Key::space), Some(gdk::Key::KP_Enter)] {
            widget.grab_focus();
            match key {
                Some(key) => assert!(window.row_key(key, NONE, id)),
                None => window.open_row(&widget, None),
            }
            let (shown, session) = toast().unwrap();
            let title = shown.custom_title().and_downcast::<gtk::Label>().unwrap();
            assert_eq!((session.as_str(), title.label().as_str()), (id, text));
            assert_eq!((shown.button_label().unwrap().as_str(), shown.timeout()), ("Show messages", 4));
            // A new toast first dismisses the shown one, so toasts never queue.
            assert_ne!(Some(&shown), previous.as_ref());
            if let Some(previous) = &previous {
                // At once: a toast that waits in the queue goes too, after its time.
                assert!(dismissed.borrow().contains(previous));
            }
            let kept = dismissed.clone();
            shown.connect_dismissed(move |toast| kept.borrow_mut().push(toast.clone()));
            previous = Some(shown);
        }
        // Show messages opens Messages for that session, as the row panel row does.
        board.activity.0.take();
        previous.unwrap().emit_by_name::<()>("button-clicked", &[]);
        assert_eq!(*board.activity.0.borrow(), [format!("show messages {id} Check the {id}")]);
        assert!(window.dismiss_no_open_toast(None));
        wait_until(|| toast().is_none());
    }
    // A card button and the row panel show no toast.
    board.engine.say_with("/api/threads/cli/pin", 500, &json!({ "error": "Cannot change this session." }), None);
    window.ensure_card_controls(&card(window, "cli"));
    parts(window, "cli").pin_button.unwrap().emit_clicked();
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("cli/pin".into(), json!({}))]);
    assert!(toast().is_none());
    open(window, "cli");
    assert!(toast().is_none());
    close_panel(window);
    // A card with an action in flight shows no toast, and a card that opens shows none.
    state.actions.running.borrow_mut().insert("cli".into());
    window.open_row(&card(window, "cli"), None);
    assert!(toast().is_none());
    state.actions.running.borrow_mut().clear();
    window.open_row(&card(window, "opens"), None);
    assert!(toast().is_none());
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("opens/open".into(), json!({}))]);
    clear_focus(window);
}

/// The popovers take their Escape before the window: `real_input` has it with real keys.
pub fn no_open_toast_escape_keeps_board_state_and_popovers_keep_the_toast() {
    let board = small_board(&[session("cli", json!({ "canOpen": false, "surface": "cli" }))]);
    let (window, state) = (&board.window, board.window.state());
    let (widgets, card) = (window.widgets(), card(window, "cli"));
    let escape = || window.window_key(gdk::Key::Escape, NONE).is_stop();
    let has_toast = || state.opening.no_open_toast.borrow().is_some();
    let show = || {
        window.open_row(&card, None);
        settle(window);
        assert!(has_toast());
    };
    let pin = parts(window, "cli").pin_button.unwrap();
    let targets: [Option<&gtk::Widget>; 5] = [
        None,
        Some(&card),
        Some(pin.upcast_ref()),
        Some(widgets.search_button.upcast_ref()),
        Some(widgets.drawer_only.upcast_ref()),
    ];
    for target in targets {
        widgets.search.set_text("release");
        settle(window);
        gtk::prelude::GtkWindowExt::set_focus(window, target);
        let _ = window.restore_card_controls(Some(&card));
        show();
        assert!(escape() && !has_toast());
        assert_eq!(widgets.search.text(), "release");
        assert!(!window.card_dismissed(&card));
        assert!(escape());
        assert_eq!(widgets.search.text(), "");
    }
    gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
    card.grab_focus();
    show();
    assert!(escape() && !has_toast() && !window.card_dismissed(&card));
    assert!(escape() && window.card_dismissed(&card));
    let _ = window.restore_card_controls(Some(&card));
    // An open panel leaves its Escape to the popover, and the toast stays.
    let (popover, _) = open(window, "cli");
    show();
    assert!(!window.panel_key(&popover, gdk::Key::Escape, NONE) && !escape() && has_toast());
    close_panel(window);
    // Escape in the search field clears the search and keeps the toast.
    widgets.search.set_text("release");
    widgets.search.grab_focus();
    settle(window);
    assert!(focus(window).unwrap().is_ancestor(&widgets.search) && has_toast());
    assert!(escape() && has_toast());
    assert_eq!(widgets.search.text(), "");
    // Preferences opens and closes with Escape with no change of the toast.
    let shown = state.opening.no_open_toast.borrow().clone();
    window.open_preferences();
    let preferences = window.preferences().unwrap();
    settle(preferences.window());
    assert!(preferences.window_key(gdk::Key::Escape, NONE).is_stop());
    wait_until(|| !preferences.is_open());
    assert!(shown.is_some() && *state.opening.no_open_toast.borrow() == shown);
    // A press on the same card keeps its toast, and one on the board ends it.
    assert!(!window.dismiss_no_open_toast(Some("cli")) && has_toast());
    assert!(window.dismiss_no_open_toast(Some("another")));
    wait_until(|| !has_toast());
    clear_focus(window);
}

// The ways to open a session

pub fn the_chips_and_the_open_rows_of_the_panel_open_the_session() {
    let mut rune = json!({ "provider": "opencode", "providerLabel": "OpenCode", "opensInRune": true });
    let live = {
        let mut live = rune.clone();
        live["inRune"] = json!(true);
        session("live", live)
    };
    rune["openChoice"] = json!(true);
    let resume = json!({ "surface": "cli", "canOpen": false, "canResume": true });
    let board = small_board(&[session("choice", rune), live, session("cli", resume)]);
    let window = &board.window;
    sent(&board);
    let _ = window.set_row_hover(&card(window, "choice"), true);
    for (chip, via) in children(&parts(window, "choice").open_chips.unwrap()).iter().zip(["cli", "rune"]) {
        chip.downcast_ref::<gtk::Button>().unwrap().emit_clicked();
        wait_for_answers(&board);
        assert_eq!(sent(&board), [("choice/open".into(), json!({ "via": via }))]);
    }
    for view in [1, 0] {
        window.pages().view_filter.set_selected(view);
        board.rest();
        let (_, panel) = open(window, "live");
        assert!(!panel.cli.button.get_visible());
        assert_eq!(caption(&panel.open), "Open in Rune now.");
        let (popover, panel) = open(window, "choice");
        assert!(panel.cli.button.get_visible());
        assert_eq!(
            (panel.cli.label.label().as_str(), caption(&panel.cli).as_str()),
            ("Open on the CLI", "Starts it in kitty.")
        );
        assert_eq!(panel.open.button.next_sibling().as_ref(), Some(panel.cli.button.upcast_ref()));
        panel.cli.button.emit_clicked();
        assert!(!popover.get_visible());
        wait_for_answers(&board);
        assert_eq!(sent(&board), [("choice/open".into(), json!({ "via": "cli" }))]);
    }
    assert!(card(window, "cli").downcast_ref::<gtk::ListBoxRow>().unwrap().is_activatable());
    let (_, panel) = open(window, "cli");
    assert!(panel.open.button.get_sensitive());
    assert_eq!(panel.open.label.label(), "Resume in kitty");
    assert_eq!(caption(&panel.open), "CLI session. Resumes in a new kitty window.");
    panel.open.button.emit_clicked();
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("cli/open".into(), json!({ "via": "resume" }))]);
    clear_focus(window);
}

/// `test_opencode_rune_row_opens_in_rune_with_its_panel_label_and_caption`, `test_agy_question_caption_shows_why_it_cannot_answer`, and
/// `test_focusable_agy_row_opens_and_says_it_opens_its_kitty_window`
pub fn the_open_row_of_the_panel_says_how_the_session_opens() {
    let rune = json!({ "provider": "opencode", "providerLabel": "OpenCode", "opensInRune": true });
    let agy = json!({ "provider": "antigravity", "providerLabel": "Antigravity CLI", "surface": "cli" });
    let with = |id: &str, base: &Value, more: Value| {
        let mut row = session(id, base.clone());
        row.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        row
    };
    let no_form = "agy shows no answer form. Answer or press Esc in the agy window on the PC.";
    let asks = json!({ "canFocus": true, "questionPending": true, "state": "waiting" });
    let mut has_no_form = asks.clone();
    has_no_form["questionUnavailable"] = json!(no_form);
    let threads = [
        with("rune", &rune, json!({})),
        with("kitty", &rune, json!({ "opensInKitty": true })),
        with("question", &rune, json!({ "inRune": true, "questionPending": true, "state": "waiting" })),
        with("asks", &agy, asks),
        with("no-form", &agy, has_no_form),
        with("focus", &agy, json!({ "canFocus": true })),
        with("plain", &agy, json!({ "canOpen": false })),
    ];
    let board = small_board(&threads);
    let window = &board.window;
    let (app, cli) = ("Open in the OpenCode app", "Open in Antigravity CLI");
    for (id, label, text, can_open) in [
        ("rune", app, "Opens in the OpenCode app.", true),
        ("kitty", app, "Opens in kitty.", true),
        ("question", app, "Waits for your answer.", true),
        ("asks", cli, "Waits for your answer.", true),
        ("no-form", cli, no_form, true),
        ("focus", cli, "CLI session. Opens its kitty window.", true),
        ("plain", "Runs in a terminal", "ASB does not open CLI sessions.", false),
    ] {
        assert_eq!(card(window, id).downcast_ref::<gtk::ListBoxRow>().unwrap().is_activatable(), can_open, "{id}");
        let (_, panel) = open(window, id);
        let button = &panel.open.button;
        assert_eq!((panel.open.label.label().as_str(), caption(&panel.open).as_str()), (label, text), "{id}");
        assert_eq!((button.get_sensitive(), button.has_css_class("asb-panel-where")), (can_open, !can_open), "{id}");
    }
    close_panel(window);
    assert!(name_of(&card(window, "focus")).ends_with(" CLI session. Opens its kitty window."));
    assert!(name_of(&card(window, "plain")).ends_with(" CLI session. View only."));
    let tooltip = tooltip_model(&row(threads[0].clone()), NOW as f64, "/home/test", "", false, true);
    assert_eq!(tooltip.flags, "Opens in the OpenCode app.");
}

// The times of Mute and of the drawer

/// The board of `mute_wheel_board`
fn times_board() -> Board {
    let rows = [("read", false), ("unread", true), ("other", false)].into_iter().zip(0..);
    let rows = rows.map(|((name, is_unread), index)| {
        session(name, json!({ "title": format!("Plan {name}"), "updatedAtMs": NOW - index * 1000, "unread": is_unread, "pending": is_unread }))
    });
    let board = small_board(&rows.collect::<Vec<_>>());
    sent(&board);
    board
}

fn scroll_of(widget: &impl IsA<gtk::Widget>) -> gtk::EventControllerScroll {
    let controllers = widget.observe_controllers();
    let mut found = (0..controllers.n_items()).filter_map(|index| controllers.item(index).and_downcast());
    found.next().unwrap()
}

/// A press and a release on a widget of the panel, through the click of the main page. Gives what the gesture does with the press.
fn click_tag(panel: &RowPanel, tag: &impl IsA<gtk::Widget>) -> Option<gtk::EventSequenceState> {
    let main = panel.pages.child_by_name("main").unwrap();
    let controllers = main.observe_controllers();
    let mut clicks = (0..controllers.n_items()).filter_map(|index| controllers.item(index).and_downcast());
    let gesture: gtk::GestureClick = clicks.next().unwrap();
    assert_eq!(gesture.propagation_phase(), gtk::PropagationPhase::Capture);
    let middle = graphene::Point::new(tag.width() as f32 / 2.0, tag.height() as f32 / 2.0);
    let place = tag.compute_point(&main, &middle).unwrap();
    let (x, y) = (f64::from(place.x()), f64::from(place.y()));
    GESTURE_STATE.take();
    gesture.emit_by_name::<()>("pressed", &[&1, &x, &y]);
    let state = GESTURE_STATE.take();
    gesture.emit_by_name::<()>("released", &[&1, &x, &y]);
    state
}

thread_local! {
    /// The last state that a handler gave to a gesture
    static GESTURE_STATE: Cell<Option<gtk::EventSequenceState>> = const { Cell::new(None) };
}

/// Notes the state and calls the function of GTK, which it hides in this program: a press from a test has no sequence in GTK that could keep a state.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
unsafe extern "C" fn gtk_gesture_set_state(
    gesture: *mut gtk::ffi::GtkGesture,
    state: gtk::ffi::GtkEventSequenceState,
) -> glib::ffi::gboolean {
    type SetState =
        unsafe extern "C" fn(*mut gtk::ffi::GtkGesture, gtk::ffi::GtkEventSequenceState) -> glib::ffi::gboolean;
    // The caller gives a gesture and a state, and the next library with this name is GTK.
    unsafe {
        GESTURE_STATE.set(Some(glib::translate::from_glib(state)));
        let function = libc::dlsym(libc::RTLD_NEXT, c"gtk_gesture_set_state".as_ptr());
        assert!(!function.is_null());
        std::mem::transmute::<*mut libc::c_void, SetState>(function)(gesture, state)
    }
}

pub fn drawer_panel_wheel_tag_and_pick() {
    let board = times_board();
    let window = &board.window;
    let (popover, panel) = open(window, "unread");
    let row = panel.action("drawer");
    assert_eq!((panel.drawer_tag.dots.len(), window.state().layout.borrow().drawer_for), (4, "always"));
    // Ctrl+wheel zooms the board one time, also in the panel.
    HELD_KEYS.set(gdk::ModifierType::CONTROL_MASK.bits());
    let is_taken = scroll_of(&popover).emit_by_name::<bool>("scroll", &[&0.0, &-1.0]);
    HELD_KEYS.set(0);
    assert!(is_taken);
    assert_eq!((window.state().board_zoom(), window.state().layout.borrow().drawer_for), (110, "always"));
    let wheel = scroll_of(&row.button);
    for _ in 0..2 {
        assert!(wheel.emit_by_name::<bool>("scroll", &[&0.0, &-1.0]));
        run_for(300);
    }
    assert_eq!(layout_of(&board).drawer_for, "8h");
    assert_eq!(panel.drawer_tag.words.visible_child_name().unwrap(), "8h");
    for part in [row.button.upcast_ref::<gtk::Widget>(), panel.drawer_tag.root.upcast_ref()] {
        assert_eq!(part.tooltip_text().unwrap(), "Put in drawer for 8 hours");
    }
    row.button.emit_clicked();
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("unread/drawer-in".into(), json!({ "durationMs": 28_800_000 }))]);
    // The other rows of the panel are open again with the next answer of the engine.
    board.rest();
    close_panel(window);
    drop((popover, panel));
    board.take_list(json!({ "threads": [session("unread", json!({ "unread": true, "pending": true }))] }));
    let (popover, panel) = open(window, "unread");
    click_tag(&panel, &panel.drawer_tag.root);
    settle(&popover);
    assert!(panel.shows_times());
    assert_eq!(
        (name_of(&panel.times_back.button), name_of(&panel.time_group)),
        ("Back to Put in drawer".into(), "Drawer time".into())
    );
    let shown: Vec<_> = MUTE_CHOICES.iter().map(|choice| panel.time(choice.name).button.get_visible()).collect();
    assert_eq!(shown, [false, true, true, true, true]);
    assert!(panel.time("8h").icon.has_css_class("asb-radio-on"));
    for choice in &MUTE_CHOICES[1..] {
        let row = panel.time(choice.name);
        assert_eq!(row.button.accessible_role(), gtk::AccessibleRole::Radio);
        assert_eq!(row.end.as_ref().unwrap().label().is_empty(), choice.name == "always");
    }
    panel.time("1h").button.emit_clicked();
    assert!(!popover.get_visible());
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("unread/drawer-in".into(), json!({ "durationMs": 3_600_000 }))]);
    assert_eq!(layout_of(&board).drawer_for, "1h");
    clear_focus(window);
}

pub fn drawer_corner_wheel_click_and_alt_d() {
    let board = times_board();
    let window = &board.window;
    let _ = window.set_row_hover(&card(window, "unread"), true);
    settle(window);
    let button = parts(window, "unread").drawer_button.unwrap();
    point(&button, true);
    wait_until(|| window.state().copy.is_tag_shown.get());
    crate::controls::wheel(window, -1.0);
    let expected = [("unread/drawer-in".to_owned(), json!({ "durationMs": 86_400_000 }))];
    button.emit_clicked();
    wait_for_answers(&board);
    assert_eq!(sent(&board), expected);
    board.take_list(json!({ "threads": [session("unread", json!({ "unread": true, "pending": true }))] }));
    assert!(window.card_key(gdk::Key::d, gdk::ModifierType::ALT_MASK, Some("unread")));
    wait_for_answers(&board);
    assert_eq!(sent(&board), expected);
    clear_focus(window);
}

pub fn drawer_card_clock_and_take_out_caption() {
    let now = NOW + 600_000;
    let clock = FixedClock::new(now);
    let stored = |fields: Value| {
        let mut row = session(
            "stored",
            json!({ "drawer": true, "muted": true, "mutedUntilMs": now + 3_600_000, "updatedAtMs": now }),
        );
        row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        vec![row]
    };
    let threads = stored(json!({ "drawerUntilMs": now + 432 * 60_000 }));
    let board = small_board(&threads);
    let window = &board.window;
    let mut clock = Some(clock);
    for view in [1, 0] {
        drop(clock.take());
        clock = Some(FixedClock::new(now));
        window.pages().view_filter.set_selected(view);
        board.rest();
        board.take_list(json!({ "threads": threads }));
        window.update_clock();
        let parts = parts(window, "stored");
        let (place, time) = parts.drawer_time.unwrap();
        assert_eq!(parts.mute_box.unwrap().next_sibling().as_ref(), Some(place.upcast_ref()));
        assert_eq!(time.label(), "7h12m");
        drop(clock.take());
        clock = Some(FixedClock::new(now + 60_000));
        window.update_clock();
        assert_eq!(time.label(), "7h11m");
        board.take_list(json!({ "threads": stored(json!({ "drawerUntilMs": 0 })) }));
        assert!(place.get_visible() && !time.get_visible());
    }
    let (_, panel) = open(window, "stored");
    assert!(!panel.drawer_tag.root.get_visible());
    assert_eq!(caption(panel.action("drawer")), "Until you take it out");
    let threads = stored(json!({ "drawerUntilMs": now + 3_600_000 }));
    board.take_list(json!({ "threads": threads }));
    window.sync_row_panel();
    let expected = drawer_caption_text(&row(threads[0].clone()), now_ms());
    assert_eq!(caption(panel.action("drawer")), expected);
    close_panel(window);
}

/// `test_row_panel_mute_tag_opens_a_list_of_times`: the sizes of the pages are in `panel_scenes`
pub fn row_panel_mute_tag_opens_a_list_of_times() {
    let board = times_board();
    let (window, state) = (&board.window, board.window.state());
    window.change_mute_for("1h", false);
    let widget = card(window, "read");
    let top = widget.compute_point(window, &graphene::Point::zero()).unwrap().y();
    let header = |panel: &RowPanel| {
        let place = panel.title.compute_point(window, &graphene::Point::zero()).unwrap();
        (place.x().round() as i32, place.y().round() as i32)
    };
    for (side, y) in [(gtk::PositionType::Bottom, 20.0), (gtk::PositionType::Top, window.height() as f32 - 30.0)] {
        let place = (f64::from(widget.width()) / 2.0, f64::from(y - top));
        let popover = show_panel(window, "read", Some(place));
        popover.set_can_target(false);
        wait_until(|| popover.is_mapped());
        settle(&popover);
        let panel = RowPanel::of(&popover).unwrap();
        assert_eq!(popover.position(), side);
        let (before, height) = (header(&panel), popover.child().unwrap().height());
        let main_row = &panel.action("mute").button;
        let press = |key| window.panel_key(&popover, key, NONE);
        let open_list = || {
            // The main page takes only a press on the tag. One on the label goes on to the Mute button.
            let label = &panel.action("mute").label;
            let is = |state, expected| !cfg!(target_os = "linux") || state == Some(expected);
            assert!(is(click_tag(&panel, label), gtk::EventSequenceState::Denied));
            assert!(!panel.shows_times());
            assert!(is(click_tag(&panel, &panel.mute_tag.root), gtk::EventSequenceState::Claimed));
            wait_until(|| !panel.pages.is_transition_running());
            settle(&popover);
            assert!(panel.shows_times() && is_focused(window, &panel.time("1h").button));
        };
        open_list();
        assert!(sent(&board).is_empty());
        // The header keeps its place, and the panel fits the shorter time list.
        assert_eq!(header(&panel), before);
        assert!(popover.child().unwrap().height() < height);
        for choice in &MUTE_CHOICES {
            let row = panel.time(choice.name);
            let end = mute_end_text(choice.name, now_ms());
            assert_eq!(
                (row.label.label().as_str(), row.end.as_ref().unwrap().label().as_str()),
                (choice.word, end.as_str())
            );
            assert_eq!(description(&row.button), end);
            assert_eq!(row.icon.has_css_class("asb-radio-on"), choice.name == "1h");
            assert!(!row.label.layout().is_ellipsized());
        }
        // Up and Down move in the list. The back row and Escape go back with no change; Escape on the main page is left to the popover.
        assert!(press(gdk::Key::Down) && is_focused(window, &panel.time("8h").button));
        assert!(press(gdk::Key::Up) && is_focused(window, &panel.time("1h").button));
        let is_back = || {
            settle(&popover);
            !panel.shows_times() && is_focused(window, main_row) && state.layout.borrow().mute_for == "1h"
        };
        panel.times_back.button.emit_clicked();
        assert!(is_back());
        wait_until(|| header(&panel) == before);
        open_list();
        assert!(press(gdk::Key::Escape) && is_back() && !press(gdk::Key::Escape));
        // With animations off the page changes with no motion.
        animate(false);
        click_tag(&panel, &panel.mute_tag.root);
        assert!(panel.shows_times() && !panel.pages.is_transition_running());
        panel.times_back.button.emit_clicked();
        assert!(!panel.pages.is_transition_running());
        animate(true);
        // A pick saves the time, mutes for it, and closes the panel.
        open_list();
        panel.time("8h").button.emit_clicked();
        assert!(!popover.get_visible());
        wait_for_answers(&board);
        assert_eq!(sent(&board), [("read/mute".into(), json!({ "durationMs": 28_800_000 }))]);
        assert_eq!((state.layout.borrow().mute_for, layout_of(&board).mute_for), ("8h", "8h"));
        window.change_mute_for("1h", false);
        // The answer of the engine for the list is the old one.
        board.rest();
    }
    // A click on the rest of the Mute row still mutes for the saved time and closes the panel.
    let (popover, panel) = open(window, "read");
    panel.action("mute").button.emit_clicked();
    assert!(!popover.get_visible());
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("read/mute".into(), json!({ "durationMs": 3_600_000 }))]);
    // Alt+M in the panel also closes it first.
    board.rest();
    let (popover, _) = open(window, "read");
    assert!(window.panel_key(&popover, gdk::Key::m, gdk::ModifierType::ALT_MASK) && !popover.get_visible());
    wait_for_answers(&board);
    assert_eq!(sent(&board).len(), 1);
    clear_focus(window);
}

/// The panel half of `test_row_panel_show_messages_opens_the_thread_of_that_session`
pub fn row_panel_show_messages_opens_the_thread_of_that_session() {
    let remote = json!({ "title": "Review   the parser changes", "state": "working", "canOpen": false, "remote": true, "machineName": "Laptop" });
    let board =
        board_of(&[session("docs", json!({ "unread": true })), session("parser-review", remote)], 1, (680, 600));
    let window = &board.window;
    let (popover, panel) = open(window, "docs");
    let root: Vec<gtk::Widget> =
        vec![panel.title.clone().upcast(), panel.background.clone().upcast(), panel.pages.clone().upcast()];
    assert_eq!(children(&panel.root), root);
    assert!(!panel.background.get_visible());
    panel.open.button.grab_focus();
    let press = |key| window.panel_key(&popover, key, NONE);
    assert!(press(gdk::Key::Down) && is_focused(window, &panel.messages.button));
    assert!(press(gdk::Key::Down) && is_focused(window, &panel.action("read").button));
    assert!(press(gdk::Key::Up) && is_focused(window, &panel.messages.button));
    // The row is sensitive for every session, also for one that only another machine opens.
    let (popover, panel) = open(window, "parser-review");
    assert!(panel.messages.button.get_sensitive() && !panel.open.button.get_sensitive());
    assert_eq!(panel.title.label(), "Review the parser changes");
    panel.messages.button.emit_clicked();
    assert_eq!(*board.activity.0.borrow().last().unwrap(), "show messages parser-review Review the parser changes");
    assert!(!popover.get_visible());
    wait_until(|| context_menu(window).is_none());
    clear_focus(window);
}

// The order of the requests and of the renders

fn renders(board: &Board) -> u64 {
    board.window.state().cards.renders.get()
}

/// The render of the answer, and the one of the next list when the list differs from the rows that the cards had. A list with no change gives new
/// rows with no render, so the pins of the next answer are only in the session list.
pub fn a_new_list_renders_again_when_it_differs_from_the_rows_of_the_cards() {
    let mut threads = vec![session("one", json!({ "unread": true, "pending": true })), session("two", json!({}))];
    let board = small_board(&threads);
    let window = &board.window;
    let act = |threads: &[Value], id: &str, name: &'static str, route: &str, reply: Value| {
        say_list(&board, threads);
        board.engine.say(&format!("/api/threads/{id}/{route}"), &reply);
        let count = renders(&board);
        window.row_action(name, id);
        wait_for_answers(&board);
        settle(window);
        renders(&board) - count
    };
    change(&mut threads, "one", json!({ "unread": false, "pending": false }));
    let reply = thread(&threads, "one");
    assert_eq!(act(&threads, "one", "mark-read", "mark-read", reply), 2);
    let card_data = Card::of(&card(window, "one")).unwrap();
    assert!(card_data.read_timer.is_set());
    let reply = with_pins(&mut threads, &["one"]);
    assert_eq!(act(&threads, "one", "pin", "pin", reply), 1);
    let reply = with_pins(&mut threads, &["two", "one"]);
    assert_eq!(act(&threads, "two", "pin", "pin", reply), 2);
    let reply = with_pins(&mut threads, &["one", "two"]);
    assert_eq!(act(&threads, "one", "pin-up", "move-pin", reply), 1);
}

/// Another device takes a pin back before the board reads its list. As in 1.26.0, a card then keeps the wrong pin until its list changes.
pub fn a_pin_that_another_device_takes_back_stays_on_the_card_until_the_list_changes() {
    let is_pinned = |window: &SwitchboardWindow, id: &str| {
        Card::of(&card(window, id)).unwrap().row.borrow().get("pinned") == Some(&json!(true))
    };
    let mut threads = vec![session("one", json!({})), session("two", json!({}))];
    with_pins(&mut threads, &[]);
    // The pins of the answers and the pins of the list after each of them, and the renders and the pinned cards after each list
    type Step =
        (&'static str, &'static str, &'static [&'static str], &'static [&'static str], u64, &'static [&'static str]);
    let ways: [(bool, &[Step]); 4] = [
        (
            false,
            &[
                ("one", "pin", &["one"], &["one"], 1, &["one"]),
                ("two", "pin", &["one", "two"], &["one"], 1, &["one", "two"]),
            ],
        ),
        (false, &[("one", "pin", &["one"], &[], 2, &[])]),
        (true, &[("one", "pin", &["one"], &[], 1, &["one"])]),
        (false, &[("one", "pin", &["one"], &["one"], 1, &["one"]), ("one", "unpin", &[], &["one"], 1, &[])]),
    ];
    for (has_equal_list, steps) in ways {
        let board = small_board(&threads);
        let window = &board.window;
        // A list with another title and back: the cards have the rows of the last list.
        let mut other = threads.clone();
        change(&mut other, "two", json!({ "title": "Old" }));
        for list in [&other, &threads] {
            board.take_list(json!({ "threads": list, "persistentUnread": false }));
        }
        if has_equal_list {
            let count = renders(&board);
            board.take_list(json!({ "threads": threads, "persistentUnread": false }));
            assert_eq!(renders(&board), count);
        }
        for (id, action, answer, listed, expected, pinned) in steps {
            let mut list = threads.clone();
            let reply = with_pins(&mut list, answer);
            with_pins(&mut list, listed);
            say_list(&board, &list);
            board.engine.say(&format!("/api/threads/{id}/{action}"), &reply);
            let count = renders(&board);
            window.row_action(action, id);
            wait_for_answers(&board);
            settle(window);
            assert_eq!(renders(&board) - count, *expected, "{id} {action} {listed:?}");
            let shown: Vec<_> = ["one", "two"].into_iter().filter(|id| is_pinned(window, id)).collect();
            assert_eq!(shown, *pinned, "{id} {action} {listed:?}");
            // The next equal list changes nothing.
            board.take_list(json!({ "threads": list, "persistentUnread": false }));
            assert_eq!(renders(&board) - count, *expected);
        }
        let mut list = threads.clone();
        change(&mut list, "two", json!({ "title": "New" }));
        board.take_list(json!({ "threads": list, "persistentUnread": false }));
        assert!(!is_pinned(window, "one") && !is_pinned(window, "two"));
    }
}

pub fn a_read_of_a_card_that_changed_keeps_the_new_state() {
    let mut threads = vec![session("one", json!({ "unread": true, "pending": true, "title": "Old" }))];
    let board = small_board(&threads);
    let window = &board.window;
    let is_unread = || Card::of(&card(window, "one")).unwrap().row.borrow()["unread"].clone();
    change(&mut threads, "one", json!({ "unread": false, "pending": false }));
    board.engine.say("/api/threads/one/mark-read", &thread(&threads, "one"));
    board.engine.hold(true);
    window.row_action("mark-read", "one");
    wait_for_requests(&board, 1);
    // A new result comes before the answer.
    change(
        &mut threads,
        "one",
        json!({ "unread": true, "pending": true, "completionAttention": true, "title": "New" }),
    );
    board.take_list(json!({ "threads": threads }));
    say_list(&board, &threads);
    board.engine.hold(false);
    wait_for_answers(&board);
    assert_eq!(is_unread(), true);
    assert!(!Card::of(&card(window, "one")).unwrap().read_timer.is_set());
    assert_eq!(title_of(&card(window, "one")), "New");
}

pub fn two_actions_run_at_once_and_each_session_has_one() {
    let threads = vec![session("one", json!({})), session("two", json!({}))];
    let board = small_board(&threads);
    let (window, state) = (&board.window, board.window.state());
    sent(&board);
    board.engine.hold(true);
    window.row_action("pin", "one");
    window.row_action("mute", "two");
    window.row_action("mute", "one");
    window.open_row(&card(window, "one"), None);
    assert_eq!(state.actions.running.borrow().len(), 2);
    assert!(state.opening.sessions.borrow().is_empty());
    wait_for_requests(&board, 2);
    // One session goes away before its answer, and the error stays for its next card.
    board.engine.say_with("/api/threads/two/mute", 500, &json!({ "error": "Cannot change this session." }), None);
    board.take_list(json!({ "threads": without(&threads, &["two"]) }));
    say_list(&board, &without(&threads, &["two"]));
    board.engine.hold(false);
    wait_for_answers(&board);
    let mut routes: Vec<_> = sent(&board).into_iter().map(|(route, _)| route).collect();
    routes.sort();
    assert_eq!(routes, ["one/pin", "two/mute"]);
    let error = state.actions.errors.borrow().get("two").cloned();
    assert!(error.as_deref().is_some_and(|error| error.contains("Cannot change this session.")), "{error:?}");
    board.take_list(json!({ "threads": threads }));
    assert!(description(&card(window, "two")).contains("Cannot change this session."));
}

/// The `session_action` half of `test_unchanged_poll_changes_no_state_and_replaced_dashboard_drops_the_tag`, and the focus after an error
pub fn a_failed_action_keeps_the_tag_and_gives_the_focus_back() {
    let board = small_board(&[session("a", json!({}))]);
    let (window, state) = (&board.window, board.window.state());
    let reads = || board.engine.count(DASHBOARD);
    state.refresh.etag.replace(Some("\"four\"".into()));
    board.engine.say_with("/api/threads/a/pin", 500, &json!({ "error": "Cannot change this session." }), None);
    let count = reads();
    let pin = parts(window, "a").pin_button.unwrap();
    gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
    pin.grab_focus();
    board.engine.hold(true);
    window.row_action("pin", "a");
    clear_focus(window);
    board.engine.hold(false);
    wait_for_answers(&board);
    assert_eq!((board.etag().as_deref(), reads()), (Some("\"four\""), count));
    assert!(is_focused(window, &pin));
    board.engine.say("/api/threads/a/pin", &json!({ "changed": true, "pinnedOrder": [] }));
    window.row_action("pin", "a");
    wait_for_answers(&board);
    assert_eq!((board.etag(), reads()), (None, count + 1));
    assert!(state.actions.errors.borrow().is_empty());
    clear_focus(window);
}

pub fn idle_discard_and_keep_wait_half_a_second_after_a_read_and_send_next() {
    let mut threads = vec![session("a", json!({ "unread": true, "pending": true }))];
    let board = small_board(&threads);
    let window = &board.window;
    let running = || !window.state().actions.running.borrow().is_empty();
    change(&mut threads, "a", json!({ "unread": false, "pending": false }));
    board.engine.say("/api/threads/a/mark-read", &thread(&threads, "a"));
    say_list(&board, &threads);
    window.row_action("mark-read", "a");
    wait_until(|| !running());
    let data = Card::of(&card(window, "a")).unwrap();
    // The Read of an Idle card shows the check, then the card has no mark.
    let read_at = data.last_read_at.get().unwrap();
    assert!(data.read_timer.is_set());
    for name in ["discard-result", "keep-result"] {
        window.row_action(name, "a");
        assert!(!running());
    }
    board.wait();
    sent(&board);
    data.last_read_at.set(Some(read_at - 0.5));
    window.row_action("discard-result", "a");
    wait_for_answers(&board);
    data.last_read_at.set(Some(read_at - 0.5));
    window.row_action("keep-result", "a");
    wait_for_answers(&board);
    let expected = [("a/discard-result".into(), json!({ "next": true })), ("a/keep-result".into(), json!({}))];
    assert_eq!(sent(&board), expected);
    // A card that is gone has no state, so its late click sends no body.
    window.row_action("discard-result", "gone");
    wait_for_answers(&board);
    assert_eq!(sent(&board), [("gone/discard-result".into(), json!({}))]);
}

/// A mute shows its line on the card, and the line goes after its time.
pub fn a_mute_shows_its_line_on_the_card() {
    let mut threads = vec![session("a", json!({}))];
    let board = small_board(&threads);
    let (window, state) = (&board.window, board.window.state());
    state.copy.feedback_ms.set(300);
    let line = || {
        let parts = parts(window, "a");
        let is_shown = parts.footer_stack.unwrap().visible_child_name().unwrap() == "copied";
        is_shown.then(|| parts.feedback.unwrap().label().to_string())
    };
    for (name, is_muted, text) in [("mute", true, "Muted for 30 minutes"), ("unmute", false, "Unmuted")] {
        change(&mut threads, "a", json!({ "muted": is_muted }));
        say_list(&board, &threads);
        board.engine.say(&format!("/api/threads/a/{name}"), &thread(&threads, "a"));
        window.row_action(name, "a");
        wait_until(|| state.actions.running.borrow().is_empty());
        assert_eq!((line().as_deref(), description(&card(window, "a")).as_str()), (Some(text), text));
        wait_until(|| !Card::of(&card(window, "a")).unwrap().copy_timer.is_set());
        assert!(line().is_none() && description(&card(window, "a")) != text);
        board.wait();
    }
}

pub fn an_open_shows_its_state_and_its_error() {
    let board = small_board(&[session("a", json!({ "title": "Plan" }))]);
    let (window, state) = (&board.window, board.window.state());
    let widget = card(window, "a");
    let name = name_of(&widget);
    let failed = "Cannot open this session. Check the app link handler, then try again.";
    board.engine.say_with("/api/threads/a/open", 500, &json!({ "error": "The app did not start." }), None);
    board.engine.hold(true);
    sent(&board);
    window.open_row(&widget, None);
    window.open_row(&widget, None);
    assert_eq!((title_of(&widget), name_of(&widget)), ("Opening…".into(), name.replacen("Open ", "Opening ", 1)));
    wait_for_requests(&board, 1);
    board.engine.hold(false);
    wait_for_answers(&board);
    assert_eq!((title_of(&widget), sent(&board).len()), ("Plan".into(), 1));
    assert!(description(&widget).contains(failed));
    assert!(state.actions.errors.borrow().contains_key("a"));
    // The next open takes the error away.
    board.engine.say("/api/threads/a/open", &json!({ "opened": true }));
    window.open_row(&widget, None);
    assert!(state.actions.errors.borrow().is_empty());
    wait_for_answers(&board);
    assert!(!description(&widget).contains(failed));
}

// The life of the panel

pub fn many_row_panels_are_freed() {
    let board = board_of(&sessions(12), 1, (700, 600));
    let window = &board.window;
    let mut weak = Vec::new();
    for index in 0..100 {
        let popover = show_panel(window, &format!("s{}", index % 12), None);
        if index % 10 == 0 {
            popover.set_can_target(false);
            wait_until(|| popover.is_mapped());
            settle(&popover);
            window.show_mute_times(&popover, Some(false));
        }
        weak.push((popover.downgrade(), Rc::downgrade(&RowPanel::of(&popover).unwrap())));
        if index % 3 == 0 {
            popover.popdown();
        }
    }
    close_panel(window);
    wait_until(|| weak.iter().all(|(popover, panel)| popover.upgrade().is_none() && panel.upgrade().is_none()));
    board.take_list(json!({}));
    wait_until(|| window.state().cards.row_cache.borrow().is_empty());
}

pub fn a_card_that_goes_with_an_open_panel_is_freed() {
    let threads = sessions(4);
    let board = board_of(&threads, 1, (700, 600));
    let window = &board.window;
    let (popover, panel) = open(window, "s2");
    keep_copies(window);
    window.show_mute_times(&popover, Some(false));
    panel.copy("name").button.emit_clicked();
    assert!(panel.end_timer.is_set() && panel.copy_timer.is_set());
    let weak = (popover.downgrade(), Rc::downgrade(&panel), card(window, "s2").downgrade());
    drop((popover, panel));
    board.take_list(json!({ "threads": without(&threads, &["s2"]) }));
    wait_until(|| weak.0.upgrade().is_none() && weak.1.upgrade().is_none() && weak.2.upgrade().is_none());
}

pub fn a_closed_window_goes_with_an_open_time_list() {
    assert_window_ends(|board| {
        let threads = vec![session("one", json!({ "unread": true })), session("two", json!({ "canOpen": false }))];
        board.window.state().refresh.timer.stop();
        board.take_list(json!({ "threads": threads }));
        board.rest();
        let window = &board.window;
        let (popover, panel) = open(window, "one");
        window.show_mute_times(&popover, Some(true));
        window.open_row(&card(window, "two"), None);
        assert!(panel.end_timer.is_set() && window.state().opening.no_open_toast.borrow().is_some());
    });
}

pub fn a_closed_window_goes_during_an_action_and_an_open() {
    assert_window_ends(|board| {
        board.window.state().refresh.timer.stop();
        board.take_list(json!({ "threads": [session("one", json!({})), session("two", json!({}))] }));
        board.rest();
        board.engine.hold(true);
        board.window.row_action("mute", "one");
        board.window.open_row(&card(&board.window, "two"), None);
        wait_for_requests(board, 2);
    });
}

/// The panel of a pointer closes 400 ms after the pointer left, and a pointer that comes back keeps it.
pub fn the_panel_of_a_pointer_closes_after_the_pointer_left() {
    let board = board_of(&sessions(4), 1, (700, 600));
    let window = &board.window;
    let gesture = gtk::GestureClick::new();
    let widget = card(window, "s1");
    widget.add_controller(gesture.clone());
    window.show_context(&widget, Some((20.0, 20.0)), Some(gesture.upcast_ref()));
    let popover = context_menu(window).unwrap();
    popover.set_can_target(false);
    wait_until(|| popover.is_mapped());
    settle(&popover);
    let panel = RowPanel::of(&popover).unwrap();
    assert!(panel.is_from_pointer && window.state().actions.is_panel_pointer_watched.get());
    let controllers = popover.observe_controllers();
    let mut motions = (0..controllers.n_items()).filter_map(|index| controllers.item(index).and_downcast());
    let motion: gtk::EventControllerMotion = motions.next().unwrap();
    let content = popover.child().unwrap().parent().unwrap().compute_bounds(&popover).unwrap();
    let (right, middle) = (f64::from(content.x() + content.width()), f64::from(content.y() + content.height() / 2.0));
    let go = |x: f64| motion.emit_by_name::<()>("motion", &[&x, &middle]);
    // 24 px around the panel belong to it.
    go(right + 24.0);
    assert!(!panel.close_timer.is_set());
    go(right + 25.0);
    assert!(panel.close_timer.is_set());
    go(right - 5.0);
    assert!(!panel.close_timer.is_set());
    go(right + 25.0);
    let started = std::time::Instant::now();
    wait_until(|| !popover.get_visible());
    assert!(started.elapsed().as_millis() >= 390, "{:?}", started.elapsed());
    widget.remove_controller(&gesture);
}
