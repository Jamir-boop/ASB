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

use crate::activity_scenes::{SceneTableHost, make_empty_reply, make_rich_reply};
use crate::comparison::accessible_text;
use crate::engine::Engine;
use crate::harness::{node, run_for, run_idle_work, settle, wait_until};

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

fn make_24_seat_reply() -> Row {
    let machines: Vec<Value> = (0..4)
        .map(|i| json!({"machineId": format!("m{i}"), "name": format!("Machine {}", i + 1), "state": if i == 3 { "offline" } else { "online" }}))
        .collect();
    let apps = ["codex", "claude", "opencode", "antigravity", "pi", "mcode"];
    let seats: Vec<Value> = (0..24)
        .map(|i| {
            let title = if i % 3 != 0 {
                format!("session-{i:02}-worker")
            } else {
                format!("long-session-name-number-{i:02}-extra")
            };
            json!({"id": format!("s{i}"), "title": title, "app": apps[i % apps.len()], "machineId": format!("m{}", i / 6), "order": i})
        })
        .collect();
    let mut msgs: Vec<Value> = Vec::new();
    let mut mid = 0usize;
    for i in 0..24 {
        for step in [1, 5, 11] {
            let j = (i + step) % 24;
            if i < j {
                let status = if (i + j) % 9 == 0 { "not-sent" } else { "accepted" };
                for k in 0..(1 + ((i * 7 + j * 3) % 12)) {
                    let st = if k == 0 && (i + j) % 5 == 0 { "not-sent" } else { status };
                    msgs.push(json!({
                        "id": format!("b{mid}"),
                        "from": format!("s{i}"),
                        "to": format!("s{j}"),
                        "atMs": NOW_MS as i64 - 3_600_000 + mid as i64 * 100,
                        "status": st,
                        "reason": "",
                        "fromLabel": "",
                        "toLabel": "",
                    }));
                    mid += 1;
                }
            }
        }
    }
    let starts: Vec<Value> = (0..24).map(|i| json!(NOW_MS as i64 - (24 - i) * 3_600_000)).collect();
    json!({
        "nowMs": NOW_MS as i64,
        "machines": machines,
        "seats": seats,
        "messages": msgs,
        "buckets": {"unit": "hour", "startsMs": starts},
    })
    .as_object()
    .unwrap()
    .clone()
}

/// Benchmarks 24-seat layout + draw speed next to Python (`make-board-activity-window-scenes.py` stderr).
pub fn round_table_speed_24_seats() {
    let reply_row = make_24_seat_reply();
    let host = SceneTableHost::new(None, 1.0);
    let reply = MessagesReply::read(&reply_row).unwrap();
    host.set_messages(reply.messages.clone());
    let table = RoundTable::new(Rc::downgrade(&host) as _);
    table.add_overlay(&host.reader);
    host.window.set_child(Some(&table));
    host.window.set_default_size(800, 760);
    host.window.present();
    settle(&host.window);
    let view = messages_view(&reply, &[], 24);
    table.update(Rc::new(view), false, Vec::new(), false);
    settle(&host.window);

    assert_eq!(table.geometry().unwrap().ids.len(), 24);
    for _ in 0..3 {
        table.layout_table(false);
        let snap = gtk::Snapshot::new();
        table.draw(&snap);
        let _ = snap.to_node();
    }
    let t0 = Instant::now();
    for _ in 0..30 {
        table.layout_table(false);
    }
    let layout_ms = t0.elapsed().as_secs_f64() * 1000.0 / 30.0;
    let t1 = Instant::now();
    for _ in 0..60 {
        let snap = gtk::Snapshot::new();
        table.draw(&snap);
        let _ = snap.to_node();
    }
    let draw_ms = t1.elapsed().as_secs_f64() * 1000.0 / 60.0;
    println!("rust_24seat_layout_ms={layout_ms:.3} rust_24seat_draw_ms={draw_ms:.3}");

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

/// Verifies `ActivityWindow` and `RoundTable` are completely freed when closed during a live read,
/// an active seat move, an active flight light, and an open period menu popover.
pub fn table_and_window_are_freed_during_read_move_flight_and_menu() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
    let dir = TempDir::new().unwrap();
    let engine = Engine::new();
    engine.say("/api/activity/messages", &json!({"ok": true}));
    engine.hold(true);

    let (weak_win, weak_table, weak_canvas) = {
        let mut start = ActivityStart::new(None, Rc::new(DummyApp), engine.base.clone(), dir.path().join("t.json"));
        start.windows_icon = None;
        let win = ActivityWindow::new(TEST_SPEC, start);
        let del = Rc::new(DummyDelegate);
        win.set_delegate(Rc::downgrade(&del) as _);

        let host = SceneTableHost::new(None, 1.0);
        let reply1 = MessagesReply::read(&make_rich_reply(false)).unwrap();
        let reply2 = MessagesReply::read(&make_rich_reply(true)).unwrap();
        host.set_messages(reply1.messages.clone());
        let table = RoundTable::new(Rc::downgrade(&host) as _);
        win.data_page().append(&table);
        win.stack().set_visible_child_name("data");

        win.window().present();
        settle(win.window());
        wait_until(|| engine.count("/api/activity/messages") >= 1);

        // Start a seat move AND a flight light AND open the period menu popover.
        table.update(Rc::new(messages_view(&reply1, &[], MESSAGE_SEATS)), false, Vec::new(), false);
        settle(win.window());
        table.update(Rc::new(messages_view(&reply2, &[], MESSAGE_SEATS)), true, Vec::new(), false);
        table.fly(&[Message {
            id: "f1".into(),
            from: "s0".into(),
            to: "s6".into(),
            at_ms: NOW_MS,
            status: Status::Accepted,
            ..Default::default()
        }]);
        assert!(table.has_tick_callback());
        let mut child = win.period_menu().first_child();
        while let Some(w) = child {
            if let Some(pop) = w.downcast_ref::<gtk::Popover>() {
                pop.popup();
                break;
            }
            child = w.next_sibling();
        }
        settle(win.window());

        let ww = win.window().downgrade();
        let wt = table.downgrade();
        let wc = table.canvas().downgrade();
        win.finish();
        win.window().destroy();
        host.window.destroy();
        (ww, wt, wc)
    };
    engine.hold(false);

    run_for(80);
    run_idle_work();
    assert!(weak_win.upgrade().is_none(), "ActivityWindow was not freed");
    assert!(weak_table.upgrade().is_none(), "RoundTable was not freed");
    assert!(weak_canvas.upgrade().is_none(), "TableCanvas was not freed");
}
