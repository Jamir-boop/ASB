//! Widget tests, ported baseline table checks (`asb_native_test.py:6543, 6578, 6650, 6689, 6736`),
//! 24-seat speed benchmark, and freed-widget tests for `RoundTable`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use asb_board::activity::table::{RoundTable, TableHost};
use asb_board::activity::window::{ActivityApp, ActivitySpec, ActivityStart, ActivityWindow, ActivityWindowImpl};
use asb_board::logic::activity_text::MESSAGE_PERIODS;
use asb_board::logic::messages::round_table::{ProxyKey, TableStep};
use asb_board::logic::messages::threads::Thread;
use asb_board::logic::messages::{MESSAGE_SEATS, Message, MessagesReply, Status, messages_view};
use asb_board::logic::row::{BadReply, Row};
use gtk::glib::translate::IntoGlib;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::engine::Engine;
use crate::harness::table::{SceneTableHost, make_empty_reply, make_rich_reply};
use crate::harness::{accessible_text, node, run_for, run_idle_work, settle, wait_until};

const NOW_MS: f64 = 1_784_028_600_000.0;

fn setup_table(reply_row: &Row, w: i32, h: i32) -> (Rc<SceneTableHost>, RoundTable) {
    let host = SceneTableHost::new(None, 1.0);
    let reply = MessagesReply::read(reply_row).unwrap();
    host.set_messages(reply.messages.clone());
    let table = RoundTable::new(Rc::downgrade(&host) as _);
    table.add_overlay(&host.reader);
    host.window.set_child(Some(&table));
    host.window.set_default_size(w, h);
    host.window.present();
    settle(&host.window);
    let view = Rc::new(messages_view(&reply, &[], MESSAGE_SEATS));
    table.update(view, false, Vec::new(), false);
    settle(&host.window);
    (host, table)
}

/// Port of `MessagesWindowCheck.test_a_pair_thread_and_escape` table part (`asb_native_test.py:6543`).
pub fn pair_thread_and_empty_click_close() {
    let reply = make_rich_reply(false);
    let (host, table) = setup_table(&reply, 680, 620);
    let pair = ("s0".to_string(), "s6".to_string());
    let proxy = table.proxy(&ProxyKey::Chord(pair.clone())).unwrap();
    assert!(proxy.is_focusable());
    table.activate_item(&ProxyKey::Chord(pair.clone()));
    assert_eq!(host.thread(), Some(Thread::Pair(pair.clone())));

    // Second activation of the same chord goes back.
    table.activate_item(&ProxyKey::Chord(pair.clone()));
    assert_eq!(host.backs.get(), 1);
    assert_eq!(host.thread(), None);

    // Click on the empty center of the table closes the open thread.
    table.activate_item(&ProxyKey::Chord(pair));
    assert!(host.thread().is_some());
    let g = table.geometry().unwrap();
    table.clicked(1, g.cx, g.cy);
    assert_eq!(host.closes.get(), 1);
    assert_eq!(host.thread(), None);

    host.window.destroy();
    run_idle_work();
}

/// Port of `MessagesWindowCheck.test_show_session_opens_and_seats_the_session` table part (`asb_native_test.py:6578`).
pub fn reseating_updates_proxies_and_animates_move_callbacks() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
    let reply1 = make_rich_reply(false);
    let reply2 = make_rich_reply(true);
    let (host, table) = setup_table(&reply1, 680, 620);

    assert!(table.proxy(&ProxyKey::Pin("s2".into())).is_some());
    assert!(table.proxy(&ProxyKey::Pin("s12".into())).is_none());

    let after_ran = Rc::new(Cell::new(0));
    let ran_clone = after_ran.clone();
    table.set_test_clock(Some(50_000_000));
    let parsed2 = MessagesReply::read(&reply2).unwrap();
    let view2 = Rc::new(messages_view(&parsed2, &[], MESSAGE_SEATS));
    table.update(view2, true, vec![Box::new(move || ran_clone.set(ran_clone.get() + 1))], false);
    table.detach_tick_for_test();

    // New seat proxy exists and evicted seat proxy is removed.
    assert!(table.proxy(&ProxyKey::Pin("s12".into())).is_some());
    assert!(table.proxy(&ProxyKey::Pin("s2".into())).is_none());
    assert!(table.has_active_move());
    assert_eq!(after_ran.get(), 0);

    // Before 300ms: still moving, callback not yet run.
    table.set_test_clock(Some(50_000_000 + 200_000));
    assert!(table.step_motion());
    assert_eq!(after_ran.get(), 0);

    // At 300ms: callback runs once; move still fading in until 500ms.
    table.set_test_clock(Some(50_000_000 + 300_000));
    assert!(table.step_motion());
    assert_eq!(after_ran.get(), 1);
    assert!(table.has_active_move());

    // At 500ms: move finishes.
    table.set_test_clock(Some(50_000_000 + 500_000));
    assert!(!table.step_motion());
    assert!(!table.has_active_move());

    // Focusing the newly seated pin works.
    let pin = table.proxy(&ProxyKey::Pin("s12".into())).unwrap();
    assert!(pin.grab_focus());
    settle(&host.window);
    assert!(pin.has_focus());

    host.window.destroy();
    run_idle_work();
}

/// Port of `MessagesWindowCheck.test_the_window_opens_on_the_totals_and_reads_no_thread_before_a_click` table part (`asb_native_test.py:6650`).
pub fn focus_hover_and_update_open_no_thread() {
    let reply = make_rich_reply(false);
    let (host, table) = setup_table(&reply, 680, 620);

    let pin = table.proxy(&ProxyKey::Pin("s3".into())).unwrap();
    assert!(pin.grab_focus());
    settle(&host.window);
    assert_eq!(table.hover().focus.as_deref(), Some("s3"));

    let pair = ("s0".to_string(), "s6".to_string());
    let (mx, my) = table.chord_midpoint(&pair).unwrap();
    table.pointer_moved(mx, my);
    assert_eq!(table.hover().chord.as_ref(), Some(&pair));
    table.pointer_left();
    assert_eq!(table.hover().chord, None);
    assert_eq!(table.hover().seat, None);

    // Refreshing with a new view opens nothing.
    let parsed = MessagesReply::read(&reply).unwrap();
    table.update(Rc::new(messages_view(&parsed, &[], MESSAGE_SEATS)), false, Vec::new(), true);
    assert!(host.opened.borrow().is_empty());
    assert_eq!(host.thread(), None);

    host.window.destroy();
    run_idle_work();
}

/// Port of `MessagesWindowCheck.test_each_opener_shows_the_thread_and_escape_or_back_shows_the_totals` table part (`asb_native_test.py:6689`)
/// plus keyboard navigation (arrow keys, Home/End/Down/Up, one Tab stop).
pub fn every_opener_and_keyboard_step_works() {
    let reply = make_rich_reply(false);
    let (host, table) = setup_table(&reply, 680, 620);
    let g = table.geometry().unwrap();
    let pair = ("s0".to_string(), "s6".to_string());

    // 1. Chord click opens pair thread.
    let (mx, my) = table.chord_midpoint(&pair).unwrap();
    table.clicked(1, mx, my);
    assert_eq!(host.thread(), Some(Thread::Pair(pair.clone())));
    host.close_thread();

    // 2. Pin click opens session thread and focuses the pin.
    let s3_idx = g.ids.iter().position(|id| id == "s3").unwrap();
    let (px, py) = g.point(g.seat_radius, g.angles[s3_idx]);
    table.clicked(1, px, py);
    assert_eq!(host.thread(), Some(Thread::Session("s3".into())));
    assert!(table.proxy(&ProxyKey::Pin("s3".into())).unwrap().has_focus());
    host.close_thread();

    // 3. Seat label click opens that seat's session thread.
    let (label_id, label_rect) =
        table.labels_snapshot().into_iter().find_map(|(id, lbl)| lbl.map(|l| (id, l.area))).unwrap();
    table.clicked(1, (label_rect.left + label_rect.right) / 2.0, (label_rect.top + label_rect.bottom) / 2.0);
    assert_eq!(host.thread(), Some(Thread::Session(label_id)));
    host.close_thread();

    // 4. Arrow keys, Home/End, Down into chords (with "line 1 of N" accessible label), Up back to seat.
    let first_id = g.ids[0].clone();
    let last_id = g.ids[g.ids.len() - 1].clone();
    table.proxy(&ProxyKey::Pin(first_id.clone())).unwrap().grab_focus();
    settle(&host.window);

    table.step_focus(&ProxyKey::Pin(first_id.clone()), TableStep::Previous);
    settle(&host.window);
    assert_eq!(table.hover().focus.as_deref(), Some(last_id.as_str()));

    table.step_focus(&ProxyKey::Pin(last_id.clone()), TableStep::First);
    settle(&host.window);
    assert_eq!(table.hover().focus.as_deref(), Some(first_id.as_str()));

    table.step_focus(&ProxyKey::Pin(first_id.clone()), TableStep::Down);
    settle(&host.window);
    let chord_list = table.seat_chords(&first_id);
    assert!(!chord_list.is_empty());
    let first_chord = chord_list[0].clone();
    assert_eq!(table.hover().chord_focus.as_ref(), Some(&first_chord));
    let chord_proxy = table.proxy(&ProxyKey::Chord(first_chord.clone())).unwrap();
    let a11y = accessible_text(chord_proxy.upcast_ref(), gtk::AccessibleProperty::Label.into_glib()).unwrap();
    assert!(a11y.ends_with(&format!(", line 1 of {}", chord_list.len())), "got {a11y:?}");

    table.step_focus(&ProxyKey::Chord(first_chord), TableStep::Up);
    settle(&host.window);
    assert_eq!(table.hover().focus.as_deref(), Some(first_id.as_str()));

    host.window.destroy();
    run_idle_work();
}

/// Port of `MessagesWindowCheck.test_an_empty_period_shows_the_machines_and_a_way_to_a_longer_period` table part (`asb_native_test.py:6736`).
pub fn empty_period_shows_machines_and_thin_band() {
    let reply = make_empty_reply();
    let (host, table) = setup_table(&reply, 640, 600);

    assert!(table.proxy_order().is_empty());
    let g = table.geometry().unwrap();
    let ids: Vec<&str> = g.machines.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, vec!["desk", "laptop", "studio"]);
    assert!((g.outer - g.inner - 8.0).abs() < 1e-6);
    assert!((g.disc_radius - (g.inner - 24.0)).abs() < 1e-6);
    assert!(node(&table).is_some());

    host.window.destroy();
    run_idle_work();
}

struct DummyApp;
impl ActivityApp for DummyApp {
    fn has_open_board(&self) -> bool {
        false
    }
    fn trim_heap_later(&self) {}
    fn forget(&self, _kind: &str, _window: &adw::Window) {}
}

struct DummyDelegate;
impl ActivityWindowImpl for DummyDelegate {
    fn render(&self, _data: &Rc<Row>, _previous: Option<&Rc<Row>>) -> Result<(), BadReply> {
        Ok(())
    }
}

const TEST_SPEC: ActivitySpec = ActivitySpec {
    kind: "messages",
    title: "Test activity",
    route: "/api/activity/messages",
    periods: &MESSAGE_PERIODS,
    default_period: "7d",
    default_size: (968, 760),
    poll_seconds: 15,
};
