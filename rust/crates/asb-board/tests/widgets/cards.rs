//! The cards and their columns over time.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use asb_board::board::render::RenderOptions;
use asb_board::board::window::SwitchboardWindow;
use asb_board::logic::cards::motion::column_moves;
use asb_board::logic::cards::{MULTI_AGENT_MODE_TEXT, THREAD_STEP_MS};
use asb_board::logic::layout_file::read_layout;
use asb_board::logic::tooltip::{tooltip_description, tooltip_model};
use asb_board::ui::columns::SessionColumn;
use asb_board::ui::host::{Card, CardParts};
use asb_board::ui::labels::SentenceLabel;
use asb_board::ui::thread::CardThread;
use gtk::{glib, pango};
use serde_json::{Value, json};

use crate::controls::{change, children, name_of, order, wheel};
use crate::harness::{
    advance_clock, animate, card, clear_focus, context_menu, dashboard, picture, run_for, settle, wait_until,
    within_seconds,
};
use crate::window::{Board, DASHBOARD, NOW, row, sessions};

/// A board on the screen with these sessions
pub fn board_of(threads: &[Value], view: u32, (width, height): (i32, i32)) -> Board {
    let board = Board::new(false, |_| {});
    board.engine.say(DASHBOARD, &dashboard(json!({ "threads": threads, "persistentUnread": false })));
    let window = &board.window;
    window.set_default_size(width, height);
    window.present();
    board.wait();
    // The first read can have the list from before.
    window.state().refresh.timer.stop();
    window.refresh(false, false);
    board.wait();
    clear_focus(window);
    window.pages().view_filter.set_selected(view);
    board.rest();
    window.check_geometry();
    board.rest();
    board
}

/// A small board whose cards have all their buttons
pub fn small_board(threads: &[Value]) -> Board {
    let board = board_of(threads, 1, (680, 420));
    let cards: Vec<_> = board.window.state().cards.focus_widgets.borrow().values().cloned().collect();
    for card in &cards {
        board.window.ensure_card_controls(card);
    }
    settle(&board.window);
    board
}

pub fn session(id: &str, fields: Value) -> Value {
    let mut row = json!({
        "id": id, "provider": "codex", "providerLabel": "Codex", "title": "Write the release notes for the summer catalog",
        "cwd": "/example/docs-site", "projectName": "docs-site", "state": "idle", "canOpen": true, "updatedAtMs": NOW - 60_000,
    });
    row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    row
}

pub fn parts(window: &SwitchboardWindow, id: &str) -> CardParts {
    Card::of(&card(window, id)).unwrap().parts.borrow().clone()
}

fn columns(window: &SwitchboardWindow) -> Vec<SessionColumn> {
    window.state().cards.list_columns.borrow().clone()
}

fn filled(window: &SwitchboardWindow) -> BTreeSet<usize> {
    window.state().cards.filled_columns.borrow().clone()
}

/// The parts of a list of rows without these sessions
pub fn without(threads: &[Value], ids: &[&str]) -> Vec<Value> {
    threads.iter().filter(|row| !ids.contains(&row["id"].as_str().unwrap())).cloned().collect()
}

/// Each column on the board has its cards in their order, as children and in the internal list of GTK, with no empty slot between them.
fn assert_board_columns(window: &SwitchboardWindow) -> Vec<SessionColumn> {
    let state = window.state();
    let (shown, gone): (Vec<_>, Vec<_>) = columns(window).into_iter().partition(|column| column.parent().is_some());
    let filled = filled(window);
    let (order, capacity) = (order(window), state.cards.capacity.get());
    assert_eq!(shown.len(), state.cards.column_parts.borrow().len());
    let (first, last) = window.column_range(None, None, false);
    assert!((first.max(0) as usize..(last as usize).min(shown.len())).all(|number| filled.contains(&number)));
    for (number, column) in shown.iter().enumerate() {
        let ids = order.chunks(capacity).nth(number).unwrap_or_default();
        let target: Vec<_> =
            if filled.contains(&number) { ids } else { &[] }.iter().map(|id| card(window, id)).collect();
        assert_eq!(column.cards(), target);
        assert_eq!(column.listed_cards(), target);
        let mut bottom = 0;
        for card in &target {
            assert_eq!(card.compute_bounds(column).unwrap().y().round() as i32, bottom);
            bottom += card.height();
        }
    }
    assert!(gone.iter().all(|column| column.cards().is_empty() && column.listed_cards().is_empty()));
    shown
}

// The life of a card

pub fn cards_that_leave_the_board_are_freed() {
    let threads = sessions(100);
    let board = board_of(&threads, 1, (700, 600));
    let (window, state) = (&board.window, board.window.state());
    let (gone, hidden) = (["s1", "s2", "s3"], ["s40", "s41"]);
    // A card of a column far outside the view gets its content when its column fills.
    let weak: Vec<_> = gone
        .iter()
        .chain(&hidden)
        .map(|id| {
            let card = window.card_for(id).unwrap();
            window.ensure_card_controls(&card);
            assert!(Card::of(&card).unwrap().parts.borrow().copy_button.is_some());
            card.downgrade()
        })
        .collect();
    let has_card = |id: &str| state.cards.row_cache.borrow().contains_key(id);
    // Sessions that leave the list
    board.take_list(json!({ "threads": without(&threads, &gone) }));
    assert!(!gone.iter().any(|id| has_card(id)));
    // After a search, a trim of the cache frees the hidden cards.
    state.layout.borrow_mut().card_limit = 2;
    window.widgets().search.set_text("Sample session 88");
    wait_until(|| order(window) == ["s88"]);
    wait_until(|| !hidden.iter().any(|id| has_card(id)));
    window.widgets().search.set_text("");
    wait_until(|| order(window).len() > 1);
    board.rest();
    wait_until(|| weak.iter().all(|card| card.upgrade().is_none()));
}

pub fn the_cards_of_many_lists_and_views_are_freed() {
    let board = board_of(&[], 1, (900, 600));
    let (window, state) = (&board.window, board.window.state());
    state.layout.borrow_mut().card_limit = 0;
    let mut weak = Vec::new();
    for round in 0..3 {
        let named = |mut row: Value| {
            row["id"] = json!(format!("{round}-{}", row["id"].as_str().unwrap()));
            row
        };
        board.take_list(json!({ "threads": sessions(200).into_iter().map(named).collect::<Vec<_>>() }));
        for view in [0, 1, 0, 1] {
            window.pages().view_filter.set_selected(view);
            board.rest();
        }
        let last = window.card_for(&format!("{round}-s199")).unwrap();
        window.set_row_hover(&last, true);
        window.show_copy_tag(&Card::of(&last).unwrap().parts.borrow().copy_button.clone().unwrap(), true);
        board.rest();
        weak.extend(state.cards.row_cache.borrow().values().map(|card| card.downgrade()));
    }
    board.take_list(json!({}));
    assert_eq!(state.cards.row_cache.borrow().keys().collect::<Vec<_>>(), [""; 0]);
    // The hover goes after the next layout, when the pointer is on no card.
    wait_until(|| state.cards.hovered_card.borrow().is_none());
    wait_until(|| weak.iter().all(|card| card.upgrade().is_none()));
    assert!(weak.len() > 200, "{}", weak.len());
}

pub fn a_card_that_leaves_the_board_drops_its_row_panel_first() {
    for is_closing in [false, true] {
        let threads = sessions(8);
        let board = board_of(&threads, 0, (700, 500));
        board.window.show_context(&card(&board.window, "s2"), None, None);
        let panel = context_menu(&board.window).unwrap();
        wait_until(|| panel.is_mapped());
        if is_closing {
            panel.popdown();
        }
        board.take_list(json!({ "threads": without(&threads, &["s2"]) }));
        settle(&board.window);
        assert!(!board.window.state().cards.row_cache.borrow().contains_key("s2"));
        assert!(context_menu(&board.window).is_none());
        assert!(panel.parent().is_none() && !panel.is_mapped());
        let focus = gtk::prelude::GtkWindowExt::focus(&board.window);
        assert!(focus.is_none_or(|focus| focus.root().as_ref() == Some(board.window.upcast_ref())));
    }
}

// The columns

/// Renders all columns again. Gives the filled columns at each paint until all are filled, with the number of its frame.
fn paints_of_a_render(board: &Board) -> Vec<(i64, BTreeSet<usize>)> {
    let window = &board.window;
    window.state().cards.layout_signature.replace(None);
    window.render(RenderOptions::default());
    let paints = Rc::new(RefCell::new(Vec::new()));
    let (clock, kept, weak) = (window.frame_clock().unwrap(), paints.clone(), window.downgrade());
    let handler = clock.connect_after_paint(move |clock| {
        kept.borrow_mut().push((clock.frame_counter(), filled(&weak.upgrade().unwrap())));
    });
    board.wait();
    settle(window);
    clock.disconnect(handler);
    paints.take()
}

/// The columns in the order in which they got their cards. Each one has its own frame.
fn fill_order(paints: &[(i64, BTreeSet<usize>)]) -> Vec<usize> {
    let mut order = Vec::new();
    for pair in paints.windows(2) {
        let new: Vec<_> = pair[1].1.difference(&pair[0].1).copied().collect();
        assert!(new.len() <= 1, "{new:?} came in one frame");
        assert!(new.is_empty() || pair[0].0 < pair[1].0);
        order.extend(new);
    }
    order
}

pub fn five_columns_in_view_fill_two_now_then_one_per_painted_frame() {
    let board = board_of(&sessions(300), 1, (1000, 700));
    let window = &board.window;
    window.pages().card_limit_setting.set_selected(4);
    window.pages().width_control.set_value(180.0);
    board.rest();
    let paints = paints_of_a_render(&board);
    let (first, last) = window.column_range(None, None, false);
    assert_eq!((first, last), (0, 5));
    assert_eq!(paints[0].1, BTreeSet::from([0, 1]));
    let order = fill_order(&paints);
    assert_eq!(order[..3], [2, 3, 4]);
    board.rest();
    assert_board_columns(window);
}

pub fn side_columns_fill_one_at_a_time_after_the_first_paint() {
    let board = board_of(&sessions(300), 0, (700, 500));
    let window = &board.window;
    window.pages().card_limit_setting.set_selected(4);
    board.rest();
    let paints = paints_of_a_render(&board);
    let count = window.state().cards.column_parts.borrow().len();
    let known = |(first, last): (i64, i64)| (first.max(0) as usize)..(last.max(0) as usize).min(count);
    let touching = known(window.column_range(None, None, false));
    let page = window.widgets().scroll.hadjustment().page_size();
    let nearby = known(window.column_range(Some(-page), Some(3.0 * page), false));
    assert!(touching.len() > 1 && nearby.end > touching.end);
    // The Compact board starts with one column.
    assert_eq!(paints[0].1, BTreeSet::from([0]));
    assert_eq!(filled(window), nearby.clone().collect());
    assert_eq!(fill_order(&paints), nearby.skip(1).collect::<Vec<_>>());
    let cards = &window.state().cards;
    assert!(cards.side_fill_tick.borrow().is_none() && cards.side_fill_frame.borrow().is_none());
    assert!(!cards.side_fill_idle.is_set());
}

pub fn a_session_that_is_twice_in_the_list_has_one_card() {
    within_seconds(60, || {
        let mut threads = sessions(70);
        let board = board_of(&threads, 0, (1000, 500));
        let window = &board.window;
        for place in [3, 30] {
            let mut twice = threads[20].clone();
            twice["updatedAtMs"] = json!(NOW + 60_000);
            twice["pending"] = json!(true);
            threads.insert(place, twice);
            board.take_list(json!({ "threads": threads }));
            board.rest();
            let shown: Vec<_> = columns(window).iter().flat_map(SessionColumn::cards).collect();
            let listed: Vec<_> = columns(window).iter().flat_map(SessionColumn::listed_cards).collect();
            assert_eq!(shown, listed);
            assert_eq!(shown.iter().filter(|shown| **shown == card(window, "s20")).count(), 1);
        }
    });
}

pub fn board_never_inserts_a_card_twice_or_with_a_parent() {
    within_seconds(60, || {
        let mut list = json!({ "threads": sessions(70) });
        let board = Board::new(false, |start| {
            // The same card twice in the moves of one column, as one card twice in a column target gives.
            start.hooks.column_moves = |current, target| {
                let (removals, mut inserts) = column_moves(current, target);
                inserts.extend(inserts.first().cloned());
                (removals, inserts)
            };
        });
        let window = &board.window;
        window.set_default_size(1000, 500);
        window.present();
        board.wait();
        window.state().refresh.timer.stop();
        board.take_list(list.clone());
        board.rest();
        let (old, before) = (columns(window), order(window));
        assert!(old.len() >= 3);
        let moved = &before[window.state().cards.capacity.get() * 2];
        change(&mut list, moved, json!({ "pending": true, "unread": true, "updatedAtMs": NOW + 60_000 }));
        board.take_list(list);
        board.rest();
        assert_eq!(&order(window)[0], moved);
        // The same columns stay.
        assert_eq!(assert_board_columns(window), old);
        assert!(window.state().cards.retired_columns.borrow().is_empty());
    });
}

pub fn board_replaces_the_columns_when_the_internal_list_of_one_has_a_stale_entry() {
    // A column that lost a card from its internal list loops without an end when GTK frees it.
    within_seconds(60, || {
        let mut list = json!({ "threads": sessions(70) });
        let board = board_of(list["threads"].as_array().unwrap(), 0, (1000, 500));
        let (window, state) = (&board.window, board.window.state());
        let (old, capacity, before) = (columns(window), state.cards.capacity.get(), order(window));
        assert!(old.len() >= 3);
        // GTK gives no warning when a card of a column is inserted into the same column again: the internal list has it twice. The first column
        // then keeps a stale entry for a card that left the widget tree, and the second column lists a card twice.
        let moved = old[0].cards()[1].clone();
        old[0].insert(&moved, 0);
        old[0].upcast_ref::<gtk::ListBox>().remove(&moved);
        // The last card of a column is the one that a card at the top pushes into the next column.
        old[1].insert(&old[1].cards()[capacity - 1], 2);
        assert!(old[..2].iter().all(|column| column.listed_cards() != column.cards()));
        card(window, &before[capacity + 3]).grab_focus();
        let focused = window.focus_key();
        assert_eq!(focused.as_ref(), Some(&before[capacity + 3]));
        // A pending card goes to the top: it moves from the third column to the first.
        let moved = &before[2 * capacity + 2];
        change(&mut list, moved, json!({ "pending": true, "unread": true, "updatedAtMs": NOW + 60_000 }));
        board.take_list(list);
        board.rest();
        assert_eq!(&order(window)[0], moved);
        let shown = assert_board_columns(window);
        // All columns are new. The old ones stay alive with no card, because a card can still point into their internal list.
        assert!(old.iter().all(|column| !shown.contains(column)));
        let retired = state.cards.retired_columns.borrow().clone();
        assert_eq!(retired[..old.len()], old[..]);
        assert!(retired.iter().all(|column| column.cards().is_empty()));
        assert_eq!(window.focus_key(), focused);
        // The window closes with the old columns.
        window.close();
        run_for(100);
        assert!(columns(window).is_empty());
    });
}

pub fn a_card_that_its_column_lists_twice_can_leave_the_board() {
    within_seconds(60, || {
        // One session, and then two sessions in a row of many
        for (count, places) in [(1, 0..1), (70, 1..3)] {
            let threads = sessions(count);
            let board = board_of(&threads, 0, (1000, 500));
            let (window, state) = (&board.window, board.window.state());
            let (old, before) = (columns(window), order(window));
            let gone: Vec<_> = before[places].iter().map(String::as_str).collect();
            let weak: Vec<_> = gone.iter().map(|id| card(window, id).downgrade()).collect();
            for id in &gone {
                old[0].insert(&card(window, id), 0);
            }
            assert_ne!(old[0].listed_cards(), old[0].cards());
            board.take_list(json!({ "threads": without(&threads, &gone) }));
            board.rest();
            let shown = assert_board_columns(window);
            assert_eq!(order(window).len(), before.len() - gone.len());
            assert!(old.iter().all(|column| !shown.contains(column)));
            assert_eq!(state.cards.retired_columns.borrow()[..old.len()], old[..]);
            wait_until(|| weak.iter().all(|card| card.upgrade().is_none()));
            window.close();
            run_for(100);
            assert!(columns(window).is_empty());
        }
    });
}

// The corner buttons and the marks

/// The pointer comes on a button, or leaves it.
pub fn point(button: &gtk::Button, is_inside: bool) {
    let controllers = button.observe_controllers();
    let mut controllers = controllers.iter::<glib::Object>().flatten();
    let motion = controllers.find_map(|controller| controller.downcast::<gtk::EventControllerMotion>().ok()).unwrap();
    if is_inside {
        motion.emit_by_name::<()>("enter", &[&0.0, &0.0]);
    } else {
        motion.emit_by_name::<()>("leave", &[]);
    }
}

pub fn is_revealed(tag: &gtk::Widget) -> bool {
    tag.downcast_ref::<gtk::Revealer>().unwrap().reveals_child()
}

pub fn opencode_open_chips_show_with_the_hover_and_the_key_focus() {
    let rune = json!({ "provider": "opencode", "providerLabel": "OpenCode", "opensInRune": true, "openChoice": true });
    let live = json!({ "provider": "opencode", "providerLabel": "OpenCode", "opensInRune": true, "inRune": true });
    let board = small_board(&[session("choice", rune), session("live", live)]);
    let window = &board.window;
    let choice = card(window, "choice");
    assert!(parts(window, "live").open_chips.is_none());
    let (chips, age) = (parts(window, "choice").open_chips.unwrap(), parts(window, "choice").age.unwrap());
    window.set_row_hover(&choice, false);
    assert!(!chips.get_visible() && age.get_visible());
    window.set_row_hover(&choice, true);
    assert!(chips.get_visible() && !age.get_visible());
    let buttons = children(&chips);
    for (button, text, tip) in
        [(&buttons[0], "CLI", "Open on the CLI"), (&buttons[1], "App", "Open in the OpenCode app")]
    {
        let label = button.first_child().unwrap().last_child().and_downcast::<gtk::Label>().unwrap();
        assert_eq!((label.text().as_str(), button.tooltip_text().unwrap().as_str()), (text, tip));
        assert_eq!(name_of(button), tip);
    }
    window.set_row_hover(&choice, false);
    assert!(!chips.get_visible());
    gtk::prelude::GtkWindowExt::set_focus(window, Some(&choice));
    gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
    window.key_focus_changed();
    assert!(chips.get_visible() && !age.get_visible());
    window.pages().view_filter.set_selected(0);
    board.rest();
    assert!(parts(window, "choice").open_chips.is_none());
}

pub fn a_dismissed_card_that_becomes_compact_stops_no_later_restore() {
    let board = small_board(&[session("one", json!({})), session("two", json!({}))]);
    let window = &board.window;
    let (one, two) = (card(window, "one"), card(window, "two"));
    window.set_row_hover(&one, true);
    assert!(window.dismiss_card_controls() && window.card_dismissed(&one));
    window.pages().view_filter.set_selected(0);
    board.rest();
    assert!(!window.card_dismissed(&one) && !one.has_css_class("asb-dismissed"));
    window.set_row_hover(&two, true);
    assert_eq!(window.state().cards.hovered_card.borrow().as_ref(), Some(&two));
    window.pages().view_filter.set_selected(1);
    board.rest();
    window.set_row_hover(&two, true);
    let pin = parts(window, "two").pin_button.unwrap();
    assert!(window.dismiss_card_controls() && window.card_dismissed(&two) && !pin.can_target());
    window.set_row_hover(&one, true);
    assert!(!window.card_dismissed(&two) && !two.has_css_class("asb-dismissed") && pin.can_target());
}

pub fn card_copy_kind_switches_with_the_wheel_after_the_rest() {
    let remote = json!({ "remote": true, "machineName": "Desk", "canOpen": false, "updatedAtMs": NOW - 3000 });
    let mut threads = vec![
        session("local", json!({ "updatedAtMs": NOW - 1000 })),
        session("local-2", json!({ "updatedAtMs": NOW - 2000 })),
        session("remote", remote),
    ];
    // More columns, so that the wheel before the rest has a way to go.
    threads
        .extend((0..12).map(|index| session(&format!("fill-{index}"), json!({ "updatedAtMs": NOW - 10_000 - index }))));
    let board = small_board(&threads);
    let (window, state) = (&board.window, board.window.state());
    let (local, second, far) = (parts(window, "local"), parts(window, "local-2"), parts(window, "remote"));
    let [copy, far_copy] = [&local, &far].map(|parts| parts.copy_button.clone().unwrap());
    let tag = |parts: &CardParts| parts.copy_tag.clone().unwrap();
    let word = |parts: &CardParts| tag(parts).words.visible_child_name().unwrap();
    let kind = || state.layout.borrow().copy_kind;
    let has_tag = |button: &gtk::Button| {
        state.copy.is_tag_shown.get() && state.copy.choice_button.borrow().as_ref() == Some(button)
    };
    assert!(!has_tag(&copy) && !is_revealed(&tag(&local).root));
    point(&copy, true);
    assert!(!has_tag(&copy));
    // Before the rest, the wheel goes to the columns and does not switch the kind.
    animate(true);
    let adjustment = window.widgets().scroll.hadjustment();
    let before = adjustment.value();
    wheel(window, 1.0);
    assert!(kind() == "absolute" && state.scrolling.target.get().is_some());
    wait_until(|| state.scrolling.target.get().is_none());
    animate(false);
    assert!(adjustment.value() > before && kind() == "absolute");
    // After the rest, the tag slides out with the whole word, and the wheel switches each card.
    wait_until(|| has_tag(&copy));
    assert!(is_revealed(&tag(&local).root));
    assert_eq!((word(&local).as_str(), tag(&local).dots.len()), ("absolute", 2));
    for (name, text) in [("name", "Name"), ("absolute", "Absolute")] {
        let child = tag(&local).words.child_by_name(name).and_downcast::<gtk::Label>().unwrap();
        assert_eq!(child.text(), text);
    }
    wheel(window, 1.0);
    assert_eq!((kind(), word(&local).as_str(), word(&second).as_str()), ("name", "name", "name"));
    let path = board.folder.path().join("layout.json");
    assert_eq!(read_layout(&path).unwrap().copy_kind, "name");
    // The card of another machine has the same two kinds, and its tag takes the place of the first one.
    point(&far_copy, true);
    assert!(!has_tag(&copy) && !is_revealed(&tag(&local).root));
    wait_until(|| has_tag(&far_copy));
    assert_eq!(word(&far), "name");
    wheel(window, 1.0);
    assert_eq!(kind(), "absolute");
    point(&far_copy, false);
    assert!(!state.copy.is_tag_shown.get() && !is_revealed(&tag(&far).root));
    // The key focus shows the tag with no rest, and the pointer on another button takes it only for its time there.
    gtk::prelude::GtkWindowExt::set_focus(window, Some(&copy));
    gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
    window.key_focus_changed();
    assert!(has_tag(&copy));
    point(&far_copy, true);
    wait_until(|| has_tag(&far_copy));
    point(&far_copy, false);
    assert!(has_tag(&copy));
    clear_focus(window);
}

pub fn drawer_corner_wheel_changes_the_time() {
    let rows: Vec<_> = ["read", "unread", "other"].iter().zip(0..).collect();
    let rows = rows.iter().map(|(name, index)| {
        session(
            name,
            json!({ "title": format!("Plan {name}"), "updatedAtMs": NOW - index * 1000, "unread": **name == "unread" }),
        )
    });
    let board = small_board(&rows.collect::<Vec<_>>());
    let (window, state) = (&board.window, board.window.state());
    window.set_row_hover(&card(window, "unread"), true);
    settle(window);
    let parts = parts(window, "unread");
    let button = parts.drawer_button.clone().unwrap();
    point(&button, true);
    wait_until(|| state.copy.is_tag_shown.get());
    assert_eq!(state.copy.choice_button.borrow().as_ref(), Some(&button));
    wheel(window, -1.0);
    assert_eq!(parts.drawer_tag.unwrap().words.visible_child_name().unwrap(), "1d");
    assert_eq!(state.layout.borrow().drawer_for, "1d");
    assert!(button.tooltip_text().unwrap().contains("1 day"), "{:?}", button.tooltip_text());
}

pub fn the_dot_of_a_card_follows_the_unread_state() {
    let board = small_board(&[session("one", json!({}))]);
    let window = &board.window;
    let shown = card(window, "one");
    let dot = || parts(window, "one").dot.unwrap();
    for is_unread in [true, false, true] {
        let fields = json!({ "unread": is_unread, "manualUnread": is_unread, "pending": is_unread });
        board.take_list(json!({ "threads": [session("one", fields)] }));
        board.rest();
        // The card stays; only its content changes.
        assert_eq!(card(window, "one"), shown);
        assert_eq!(Card::of(&shown).unwrap().row.borrow().get("manualUnread"), Some(&json!(is_unread)));
        assert!(dot().has_css_class("asb-dot"));
        // With no mark, the ring that offers a Discard is in the place of the dot.
        assert_eq!((dot().has_css_class("asb-discard"), dot().width() == 7), (!is_unread, is_unread));
    }
}

// The line of the multi-agent mode

pub fn the_line_of_the_multi_agent_mode_goes_from_the_icon_to_the_footer() {
    let long = "Write the release notes for the summer catalog and check each link in the example pages";
    let rows = |state: &str| {
        let row = |id: &str, title: &str, fields: Value| {
            let mut row = session(id, json!({ "state": state, "title": title }));
            row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            row
        };
        let on = json!({ "multiAgentModeIsOn": true });
        [
            row("short", "Notes", on.clone()),
            row("short-off", "Notes", json!({})),
            row("long", long, on.clone()),
            row("long-off", long, json!({})),
            row("idle", "Notes", json!({ "multiAgentModeIsOn": true, "state": "idle" })),
        ]
    };
    let board = board_of(&rows("working"), 1, (900, 600));
    let window = &board.window;
    let line_of = |id: &str| parts(window, id).thread;
    for zoom in [100, 150] {
        window.set_board_zoom(zoom);
        board.rest();
        let heights = ["short", "long"].map(|id| {
            let (shown, parts, line) = (card(window, id), parts(window, id), line_of(id).unwrap());
            assert!(line.is_mapped());
            let place = |widget: &gtk::Widget| widget.compute_bounds(&shown).unwrap();
            let (mark, footer) = (parts.mark.unwrap(), parts.footer_stack.unwrap());
            let (icon, words, line) = (place(mark.upcast_ref()), place(footer.upcast_ref()), place(line.upcast_ref()));
            assert_eq!(line.width(), 1.0);
            assert!((line.center().x() - icon.center().x()).abs() <= 0.5, "{line:?} {icon:?}");
            assert!(line.y() > icon.center().y() + mark.pixel_size() as f32 / 2.0, "{line:?} {icon:?}");
            assert!((line.y() + line.height() - words.center().y()).abs() <= 0.5, "{line:?} {words:?}");
            assert_eq!(shown.height(), card(window, &format!("{id}-off")).height());
            line.height()
        });
        assert!(0.0 < heights[0] && heights[0] < heights[1], "{heights:?}");
        assert!(["short-off", "long-off", "idle"].iter().all(|id| line_of(id).is_none()));
    }
    let shown = card(window, "short");
    let row = Card::of(&shown).unwrap().row.borrow().clone();
    let content = window.tooltip_content(&row, &tooltip_model(&row, NOW as f64, "/home/example", "", false, false));
    assert!(with_text(&content, MULTI_AGENT_MODE_TEXT).has_css_class("asb-tooltip-muted"));
    window.pages().view_filter.set_selected(0);
    board.rest();
    assert!(order(window).iter().all(|id| line_of(id).is_none()));
    window.pages().view_filter.set_selected(1);
    board.rest();
    assert!(line_of("short").unwrap().is_mapped());
    board.take_list(json!({ "threads": rows("idle") }));
    board.rest();
    assert_eq!(card(window, "short"), shown);
    assert!(!line_of("short").unwrap().is_visible());
}

pub fn the_line_of_the_multi_agent_mode_has_a_timer_only_while_it_moves_in_the_view() {
    let threads = |state: &str| {
        let first = json!({ "state": state, "multiAgentModeIsOn": true, "pinned": true, "updatedAtMs": NOW });
        let others = (0..40).map(|index| session(&format!("other-{index}"), json!({ "updatedAtMs": NOW - 1 - index })));
        [session("line", first)].into_iter().chain(others).collect::<Vec<_>>()
    };
    let board = board_of(&threads("working"), 1, (680, 420));
    let window = &board.window;
    assert_eq!(order(window)[0], "line");
    let line = parts(window, "line").thread.unwrap();
    let some_steps = || {
        advance_clock(Duration::from_millis(10 * THREAD_STEP_MS));
        settle(window);
        picture(&line)
    };
    let stays_still = |line: &CardThread| {
        run_for(2 * THREAD_STEP_MS);
        !line.is_moving()
    };
    let still = some_steps();
    assert!(!line.is_moving());
    animate(true);
    wait_until(|| line.is_moving());
    let moving = some_steps();
    assert!(line.is_moving() && moving != still && some_steps() != moving);
    animate(false);
    assert!(stays_still(&line));
    assert_eq!(some_steps(), still);
    animate(true);
    wait_until(|| line.is_moving());
    board.take_list(json!({ "threads": threads("idle") }));
    assert!(stays_still(&line));
    board.take_list(json!({ "threads": threads("working") }));
    wait_until(|| line.is_moving());
    // The column goes out of the view, and comes back.
    let adjustment = window.widgets().scroll.hadjustment();
    adjustment.set_value(adjustment.upper() - adjustment.page_size());
    assert!(stays_still(&line) && columns(window)[0].is_snapshot_skipped());
    adjustment.set_value(0.0);
    wait_until(|| line.is_moving());
}

// The tooltip

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = vec![widget.clone()];
    for child in children(widget) {
        found.extend(descendants(&child));
    }
    found
}

fn labels(content: &gtk::Widget) -> Vec<gtk::Label> {
    descendants(content).into_iter().filter_map(|widget| widget.downcast().ok()).collect()
}

fn with_class(content: &gtk::Widget, class: &str) -> gtk::Label {
    labels(content).into_iter().find(|label| label.has_css_class(class)).unwrap_or_else(|| panic!("no {class}"))
}

fn with_text(content: &gtk::Widget, text: &str) -> gtk::Label {
    labels(content).into_iter().find(|label| label.label().contains(text)).unwrap_or_else(|| panic!("no {text}"))
}

/// The left and the top of a widget in the tooltip
fn place(content: &gtk::Widget, widget: &impl IsA<gtk::Widget>) -> (f32, f32) {
    let bounds = widget.compute_bounds(content).unwrap();
    (bounds.x(), bounds.y())
}

/// The first sentence of a note has its own line when the note has two lines.
fn assert_sentence_break(note: &gtk::Label) {
    let layout = note.layout();
    if layout.line_count() == 2 {
        let first = layout.line_readonly(0).unwrap();
        let end = (first.start_index() + first.length()) as usize;
        assert!(layout.text()[..end].trim_end().ends_with('.'), "{}", layout.text());
    }
}

fn assert_question_tooltip(content: &gtk::Widget, description: &str) {
    let (title, path) = (with_class(content, "asb-tooltip-title"), with_class(content, "asb-tooltip-path"));
    let (state, age) = (with_class(content, "asb-tooltip-state-word"), with_class(content, "asb-tooltip-state-age"));
    // The title is above the state and the path, and the state starts below the title.
    let ys = [place(content, &title).1, place(content, &state).1, place(content, &path).1];
    assert!(ys.is_sorted_by(|a, b| a < b), "{ys:?}");
    assert!((place(content, &state).0 - place(content, &title).0).abs() <= 1.0);
    // Only the state word has the color of the state.
    assert!(state.has_css_class("asb-state"));
    assert!(
        age.has_css_class("asb-tooltip-muted") && !age.has_css_class("asb-state") && age.label().starts_with(" · ")
    );
    let hyphens: Vec<_> = path.attributes().unwrap().attributes().iter().map(|part| part.type_()).collect();
    assert_eq!(hyphens, [pango::AttrType::InsertHyphens]);
    assert!(path.label().contains('\u{2060}'));
    // The note is above the path with a space that does not break before its last word, and there is no divider.
    let note = with_text(content, "Open the chat");
    assert!(place(content, &note).1 < place(content, &path).1 && note.label().contains('\u{a0}'));
    assert!(!description.contains(['\u{2060}', '\u{a0}']));
    assert!(!descendants(content).iter().any(|widget| widget.is::<gtk::Separator>()));
}

fn assert_full_tooltip(content: &gtk::Widget) {
    let widgets = descendants(content);
    let notes = ["Open the chat", "out of usage", "Could not open"].map(|text| with_text(content, text));
    let line = widgets.iter().find_map(|widget| widget.downcast_ref::<gtk::Separator>()).unwrap();
    // The note, the limit, the error, the path, the divider with no margin, and the flags
    let mut ys: Vec<_> = notes.iter().map(|note| place(content, note).1).collect();
    ys.push(place(content, &with_class(content, "asb-tooltip-path")).1);
    ys.push(place(content, line).1);
    ys.push(place(content, &with_class(content, "asb-tooltip-flags")).1);
    assert!(ys.is_sorted_by(|a, b| a < b), "{ys:?}");
    assert_eq!((line.margin_top(), line.margin_bottom()), (0, 0));
    assert!(widgets.iter().any(|widget| widget.has_css_class("asb-alert")));
    assert!(notes.iter().all(|note| note.is::<SentenceLabel>()));
    assert_sentence_break(&notes[1]);
}

pub fn card_tooltips_have_one_width_across_zooms_and_long_paths() {
    let board = Board::shown();
    let window = &board.window;
    let long_name =
        "Refactor the distributed cache invalidation pipeline across every worker node and test suite in detail";
    let question = json!({
        "id": "long", "provider": "claude", "providerLabel": "Claude Desktop Code", "title": long_name, "state": "waiting",
        "cwd": "/example/workspaces/deep/nested/project/directory/subcomponent", "projectName": "subcomponent", "questionPending": true,
        "questionAttention": true, "pending": true, "canOpen": true, "updatedAtMs": NOW - 120_000,
    });
    let mut full = question.clone();
    let more = json!({ "limitResetsAtMs": NOW + 7_200_000, "lastOutcome": "limit", "pinned": true });
    full.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let short = session("short", json!({ "title": "Hi", "cwd": "/a", "projectName": "a" }));
    let unbroken =
        session("unbroken", json!({ "cwd": format!("/{}", "a".repeat(200)), "projectName": "a".repeat(200) }));
    let rows = [
        ("short", row(short), ""),
        ("question", row(question), ""),
        ("unbroken", row(unbroken), ""),
        ("full", row(full), "Could not open the session."),
    ];
    let host = gtk::Window::builder().decorated(false).build();
    host.present();
    for zoom in [100, 80, 125, 150, 200] {
        window.set_board_zoom(zoom);
        settle(window);
        let mut widths = BTreeSet::new();
        for (name, row, error) in &rows {
            let model = tooltip_model(row, NOW as f64, "/home/example", error, false, false);
            let content = window.tooltip_content(row, &model);
            host.set_child(Some(&content));
            settle(&host);
            widths.insert(content.width());
            match *name {
                "question" => assert_question_tooltip(&content, &tooltip_description(&model)),
                "full" => assert_full_tooltip(&content),
                "short" => {
                    let state = with_class(&content, "asb-tooltip-state-word");
                    assert!(!state.has_css_class("dim-label") && !state.has_css_class("asb-tooltip-muted"));
                }
                _ => {}
            }
        }
        // The width does not follow the text.
        assert_eq!(widths.len(), 1, "{zoom}: {widths:?}");
    }
    host.destroy();
}

/// GTK asks the card for its tooltip.
fn ask_tooltip(card: &gtk::Widget) -> bool {
    let tooltip = glib::Object::new::<gtk::Tooltip>();
    card.emit_by_name("query-tooltip", &[&1, &1, &false, &tooltip])
}

pub fn the_tooltip_of_a_card_stays_until_its_content_changes() {
    let board = small_board(&[session("one", json!({ "state": "idle" }))]);
    let window = &board.window;
    let shown = card(window, "one");
    let data = Card::of(&shown).unwrap();
    assert!(ask_tooltip(&shown));
    let first = data.tooltip.borrow().clone().unwrap();
    assert!(ask_tooltip(&shown));
    assert_eq!(data.tooltip.borrow().as_ref(), Some(&first));
    board.take_list(json!({ "threads": [session("one", json!({ "title": "Another title" }))] }));
    assert!(ask_tooltip(&shown));
    let second = data.tooltip.borrow().clone().unwrap();
    assert!(second != first && with_class(&second, "asb-tooltip-title").label() == "Another title");
    window.set_board_zoom(125);
    assert!(ask_tooltip(&shown));
    assert_ne!(data.tooltip.borrow().as_ref(), Some(&second));
    window.on_close();
    assert!(!ask_tooltip(&shown));
}

// Values from the engine

pub fn bad_card_values_do_not_stop_the_render() {
    // A session of another machine with no provider, and a reset time past the largest date of JavaScript
    let mut threads = vec![
        json!({ "id": "m:a:1", "remote": true, "state": "idle" }),
        json!({ "id": "late", "state": "idle", "limitResetsAtMs": 1e20, "mutedUntilMs": 1e300, "muted": true, "drawer": true }),
    ];
    let fields = [
        "provider",
        "providerLabel",
        "title",
        "cwd",
        "projectName",
        "state",
        "canOpen",
        "reference",
        "updatedAtMs",
        "sourceColor",
        "sourceCount",
        "machineName",
        "backgroundCommands",
        "backgroundAgents",
        "pinIndex",
        "mutedUntilMs",
        "drawerUntilMs",
        "limitResetsAtMs",
        "lastOutcome",
        "unread",
        "pending",
        "asbOrderGap",
        "surface",
    ];
    let values = [json!(null), json!([1]), json!({ "a": 1 }), json!("\0text"), json!(-1.5), json!(1e300), json!(true)];
    for (index, value) in values.iter().enumerate() {
        for field in fields {
            // The gap comes only from the board.
            if field != "asbOrderGap" {
                threads.push(session(&format!("{field}-{index}"), json!({ field: value })));
            }
        }
    }
    for view in [0, 1] {
        let board = board_of(&threads, view, (900, 700));
        let window = &board.window;
        window.pages().card_limit_setting.set_selected(4);
        window.pages().background_counts_setting.set_active(true);
        board.rest();
        assert!(order(window).len() > threads.len() / 2, "{}", order(window).len());
        for id in order(window) {
            let shown = window.card_for(&id).unwrap();
            window.set_row_hover(&shown, true);
            // GTK can have the content already, for the card under the pointer.
            Card::of(&shown).unwrap().tooltip.take();
            ask_tooltip(&shown);
        }
        board.rest();
    }
}

pub fn persistent_unread_missing_or_invalid_is_on_and_saved_false_stays_off() {
    let board = Board::shown();
    let (window, pages) = (&board.window, board.window.pages());
    window.state().refresh.timer.stop();
    let values =
        [(json!(null), true), (json!(0), true), (json!("false"), true), (json!(true), true), (json!(false), false)];
    for (value, is_on) in values {
        pages.is_syncing_unread.set(true);
        pages.persistent_unread.set_active(!is_on);
        pages.is_syncing_unread.set(false);
        board.take_list(json!({ "persistentUnread": value }));
        assert_eq!(pages.persistent_unread.is_active(), is_on, "{value}");
        assert!(!pages.is_syncing_unread.get());
    }
    board.wait();
    assert_eq!(board.engine.count("/api/settings/unread"), 0);
}

pub fn a_new_unread_setting_drops_the_tag_and_reads_the_list_again() {
    let board = Board::shown();
    let (window, pages) = (&board.window, board.window.pages());
    window.state().refresh.timer.stop();
    board.engine.say_with(DASHBOARD, 200, &dashboard(json!({ "persistentUnread": false })), Some("\"one\""));
    window.refresh(false, false);
    board.wait();
    assert_eq!((board.etag().as_deref(), pages.persistent_unread.is_active()), (Some("\"one\""), false));
    // While the engine saves the choice, the check does not follow a list, and a second change sends nothing.
    board.engine.take_requests();
    board.engine.hold(true);
    pages.persistent_unread.set_active(true);
    assert!(!pages.persistent_unread.get_sensitive());
    window.sync_unread_setting(false);
    assert!(pages.persistent_unread.is_active());
    wait_until(|| board.engine.count("/api/settings/unread") == 1);
    let posted = dashboard(json!({ "threads": sessions(3), "persistentUnread": true }));
    // The answer of the engine does not say that the setting changed, so the check goes back to the value of the list.
    board.engine.hold(false);
    wait_until(|| !pages.is_unread_loading.get());
    assert_eq!((pages.persistent_unread.get_sensitive(), pages.persistent_unread.is_active()), (true, false));
    assert_ne!(pages.unread_setting_error.label(), "");
    assert_eq!(board.engine.bodies("/api/settings/unread"), [json!({ "persistentUnread": true })]);
    board.engine.take_requests();
    board
        .engine
        .say("/api/settings/unread", &json!({ "changed": true, "persistentUnread": true, "dashboard": posted }));
    board.engine.say_with(DASHBOARD, 200, &posted, None);
    pages.persistent_unread.set_active(true);
    wait_until(|| !pages.is_unread_loading.get());
    assert_eq!(pages.unread_setting_error.label(), "");
    assert_eq!(order(window).len(), 3);
    board.wait();
    assert_eq!(board.last_read(), ("/api/dashboard?force=1".into(), None));
    assert_eq!(board.etag(), None);
}

pub fn quit_engine_posts_the_stop_and_closes_only_on_success() {
    const STOP: &str = "/api/engine/stop";
    let board = Board::shown();
    let (window, pages) = (&board.window, board.window.pages());
    let button = &pages.quit_engine_button;
    board.engine.say_with(STOP, 500, &json!({ "error": "Cannot load or change ASB." }), None);
    window.quit_engine();
    assert!(!button.get_sensitive());
    wait_until(|| button.get_sensitive());
    assert_eq!(pages.quit_engine_error.label(), "Cannot load or change ASB.");
    assert!(!window.state().is_closed.get());
    window.quit_engine();
    assert_eq!(pages.quit_engine_error.label(), "");
    wait_until(|| button.get_sensitive());
    board.engine.say(STOP, &json!({ "stopping": true }));
    window.quit_engine();
    wait_until(|| window.state().is_closed.get());
    assert!(!button.get_sensitive());
    assert_eq!(board.engine.bodies(STOP), vec![json!({}); 3]);
    // An answer after the close changes nothing.
    let late = Board::shown();
    late.engine.say_with(STOP, 500, &json!({ "error": "late" }), None);
    late.engine.hold(true);
    late.window.quit_engine();
    wait_until(|| late.engine.count(STOP) == 1);
    late.window.on_close();
    late.engine.hold(false);
    run_for(100);
    assert_eq!(late.window.pages().quit_engine_error.label(), "");
    assert!(!late.window.pages().quit_engine_button.get_sensitive());
}

// The end of the window
