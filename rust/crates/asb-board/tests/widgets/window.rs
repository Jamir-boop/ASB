//! What the board window does over time, ported from the tests of `SwitchboardWindow` in test/asb_native_test.py and
//! test/asb_native_logic_test.py. The engine is `engine.rs`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Cursor};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use adw::prelude::*;
use asb_board::board::window::{BoardHooks, BoardStart, Launcher, SetIcon, SwitchboardWindow, windows_icon};
use asb_board::logic::cards::times::now_ms;
use asb_board::logic::light::{MESSAGE_FLIGHT_LIMIT, MessageKey};
use asb_board::logic::row::Row;
use asb_board::net::events::BoardEvent;
use asb_board::net::launcher::{LauncherEvent, LauncherHooks, LauncherStart};
use asb_board::net::request::{Reply, set_source_token, source_token};
use asb_board::ui::callback::to_main_thread;
use asb_board::ui::helpers::{native_colors, rgba};
use asb_board::ui::host::Card;
use asb_core::platform::Platform;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::comparison::accessible_text;
use crate::engine::Engine;
use crate::harness::{run_for, settle, wait_until, without_new_threads};
use crate::real_input::Pointer;
use crate::window_scenes::{Activity, Settings, TOKEN, account, application, board_start, dashboard, is_idle};

const REPORT: &str = "/api/agent/ui";
pub const DASHBOARD: &str = "/api/dashboard";
const SHORT: Duration = Duration::from_millis(40);

/// A board window with its engine, until the end of the test
pub struct Board {
    pub window: SwitchboardWindow,
    pub engine: Rc<Engine>,
    pub activity: Rc<Activity>,
    pub folder: tempfile::TempDir,
    _settings: Settings,
}

impl Board {
    /// The window is not on the screen yet. The engine answers all requests, or holds them.
    pub fn new(is_held: bool, change: impl FnOnce(&mut BoardStart)) -> Self {
        let settings = Settings::new();
        let (engine, folder) = (Rc::new(Engine::new()), tempfile::tempdir().unwrap());
        engine.say(DASHBOARD, &dashboard(json!({})));
        engine.hold(is_held);
        let mut start = board_start(&engine.base, folder.path());
        let activity = Rc::new(Activity::default());
        start.activity = activity.clone();
        change(&mut start);
        let window = SwitchboardWindow::new(&application(), start).unwrap();
        Self { window, engine, activity, folder, _settings: settings }
    }

    /// The window is on the screen and has the first list.
    pub fn shown() -> Self {
        let board = Self::new(false, |_| {});
        board.window.present();
        board.wait();
        settle(&board.window);
        board
    }

    pub fn wait(&self) {
        wait_until(|| is_idle(&self.window) && self.engine.open_streams() > 0);
    }

    /// Waits until each column has its cards at their places.
    pub fn rest(&self) {
        for _ in 0..2 {
            settle(&self.window);
            self.wait();
        }
        settle(&self.window);
    }

    pub fn take_list(&self, fields: Value) {
        self.window.apply_dashboard(Some(row(dashboard(fields))), None, None, false);
    }

    /// The path of the last read of the list, and the tag that it sent
    pub fn last_read(&self) -> (String, Option<String>) {
        let requests = self.engine.requests();
        let line = requests.iter().rfind(|line| line.contains(" /api/dashboard")).unwrap();
        let tag = line.split_once("if-none-match=").map(|(_, rest)| rest.split([' ', ']']).next().unwrap().to_owned());
        (line.split(' ').nth(1).unwrap().into(), tag)
    }

    pub fn etag(&self) -> Option<String> {
        self.window.state().refresh.etag.borrow().clone()
    }

    pub fn event(&self, name: &str, client_id: &str) {
        let (window, client_id) = (name.into(), client_id.into());
        self.window.take_event(BoardEvent::ShowWindow { window, client_id });
    }

    pub fn client(&self) -> String {
        self.window.fixed().ui_client_id.clone()
    }

    fn shown_windows(&self) -> Vec<String> {
        self.activity.0.borrow().iter().filter(|call| call.starts_with("show")).cloned().collect()
    }

    /// The cards of these idle sessions
    fn add_cards(&self, names: &[&str]) -> Vec<gtk::Widget> {
        // The next read of the list gives the empty one of the engine.
        self.window.state().refresh.timer.stop();
        self.take_list(json!({ "threads": idle_sessions(names) }));
        self.rest();
        names.iter().map(|name| self.window.card_for(name).unwrap()).collect()
    }
}

fn idle_sessions(names: &[&str]) -> Value {
    names.iter().map(|name| json!({ "id": name, "state": "idle", "title": name })).collect()
}

impl Drop for Board {
    fn drop(&mut self) {
        self.window.close();
        // GTK does not close a window that was never on the screen.
        self.window.on_close();
        self.window.destroy();
    }
}

pub fn row(value: Value) -> Row {
    value.as_object().unwrap().clone()
}

pub fn texts(widget: &gtk::Widget) -> Vec<String> {
    let mut found: Vec<_> = widget.downcast_ref::<gtk::Label>().map(|label| label.text().into()).into_iter().collect();
    let mut next = widget.first_child();
    while let Some(child) = next {
        found.append(&mut texts(&child));
        next = child.next_sibling();
    }
    found
}

/// The time of the made-up sessions in ms
pub const NOW: i64 = 1_790_000_000_000;

/// The sessions of `board_rows` in test/asb_native_test.py: six work, and 14 wait for the user.
pub fn sessions(count: i64) -> Vec<Value> {
    let session = |index: i64| {
        let (is_working, is_pending) = (index < 6, (6..20).contains(&index));
        json!({
            "id": format!("s{index}"), "provider": "codex", "providerLabel": "Codex", "title": format!("Sample session {index}"),
            "cwd": format!("/example/project-{}", index % 9), "projectName": format!("project-{}", index % 9),
            "state": if is_working { "working" } else { "idle" }, "canOpen": true, "updatedAtMs": NOW - index * 600_000,
            "readStatus": "unknown", "workingSinceMs": if is_working { NOW - index * 900_000 } else { 0 },
            "pending": is_pending, "unread": is_pending,
        })
    };
    (0..count).map(session).collect()
}

fn hour_old(hours: f64) -> f64 {
    now_ms() - hours * 3_600_000.0
}

pub fn realize_handler_is_connected_only_on_windows() {
    for platform in [Platform::Windows, Platform::Linux, Platform::MacOs] {
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        let board = Board::new(false, |start| {
            let set_icon = move |surface: Option<&gdk::Surface>| {
                assert!(surface.is_some());
                count.set(count.get() + 1);
            };
            start.hooks.windows_icon = windows_icon(platform).map(|_| Rc::new(set_icon) as SetIcon);
        });
        assert_eq!(calls.get(), 0);
        board.window.present();
        assert_eq!(calls.get(), u32::from(platform == Platform::Windows), "{platform:?}");
    }
    assert_eq!(BoardHooks::default().windows_icon.is_some(), cfg!(windows));
}

// Close

pub fn close_reports_once_and_stops_ticks_and_inflight_callbacks() {
    let board = Board::new(true, |_| {});
    let window = &board.window;
    window.present();
    window.report_ui();
    wait_until(|| board.engine.count(REPORT) == 1);
    assert!(window.state().report.is_sending.get());
    assert!(window.state().refresh.timer.is_set());
    let start = Instant::now();
    window.close();
    // The last report waits for a slow engine, but not for long.
    let waited = start.elapsed();
    assert!((Duration::from_millis(740)..Duration::from_millis(2000)).contains(&waited), "{waited:?}");
    assert!(window.state().is_closed.get());
    board.engine.hold(false);
    run_for(100);
    assert!(window.tick().is_break());
    window.report_ui();
    window.on_close();
    window.refresh(true, true);
    window.refresh_inbox();
    run_for(50);
    let reports = board.engine.bodies(REPORT);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1], json!({ "clientId": board.client(), "closed": true }));
    assert!(!window.state().refresh.timer.is_set() && !window.state().refresh.heap_trim.is_set());
    assert!(window.state().refresh.dashboard.borrow().is_none());
    assert!(window.pages().refresh_button.is_sensitive());
}

pub fn a_board_with_no_token_sends_no_report() {
    let board = Board::new(false, |_| set_source_token(""));
    board.window.present();
    board.wait();
    board.window.report_ui();
    board.window.close();
    assert_eq!(board.engine.count(REPORT), 0);
}

/// Closes the window during some work. Nothing may keep it.
pub fn assert_window_ends(prepare: impl FnOnce(&Board)) {
    let board = Board::shown();
    prepare(&board);
    let (engine, window) = (board.engine.clone(), board.window.downgrade());
    let widgets = board.window.widgets();
    let parts: [&gtk::Widget; 4] = [
        widgets.list_body.upcast_ref(),
        widgets.menu_button.upcast_ref(),
        widgets.scroll.upcast_ref(),
        board.window.pages().appearance.upcast_ref(),
    ];
    let parts = parts.map(ObjectExt::downgrade);
    drop(board);
    wait_until(|| window.upgrade().is_none() && parts.iter().all(|part| part.upgrade().is_none()));
    // The answers that come now find no window.
    engine.hold(false);
    run_for(50);
}

pub fn a_closed_window_goes() {
    assert_window_ends(|_| {});
}

pub fn a_closed_window_goes_during_a_request() {
    assert_window_ends(|board| {
        board.engine.hold(true);
        board.window.refresh(true, false);
        board.window.refresh_inbox();
        board.window.state().palette.share.sent.take();
        board.window.publish_palette();
        assert!(!is_idle(&board.window));
    });
}

pub fn a_closed_window_goes_with_its_timers_and_popovers() {
    assert_window_ends(|board| {
        let (window, state) = (&board.window, board.window.state());
        let cards = board.add_cards(&["one", "two"]);
        window.sync_tick();
        board.take_list(json!({ "providers": [{ "message": "One" }], "threads": idle_sessions(&["one", "two"]) }));
        window.show_inbox(&[account(["work", "chatgpt", "ChatGPT", "Work"], 1, 0.0, &["one"])]);
        window.widgets().menu_button.popup();
        window.widgets().inbox.button.popup();
        window.light_row(&cards[0], 60_000);
        window.start_messages(vec![MessageKey::new("one", "two", 1.0)]);
        assert!(state.notice.timer.is_set() && state.refresh.timer.is_set());
    });
}

pub fn a_closed_window_goes_with_its_preferences() {
    assert_window_ends(|board| {
        board.window.open_preferences();
        settle(board.window.preferences().unwrap().window());
    });
}

// The list

pub fn the_loading_line_shows_from_the_first_frame_and_hides_with_a_list() {
    let board = Board::new(true, |_| {});
    let window = &board.window;
    let (line, scroll) = (&window.widgets().loading_line, &window.widgets().scroll);
    window.present();
    settle(window);
    // No list yet: the content area shows one centered dim line; the list is empty and hidden.
    assert!(window.state().refresh.dashboard.borrow().is_none());
    assert!(line.is_visible() && line.has_css_class("dim-label"));
    assert_eq!((line.label().as_str(), line.xalign()), ("Reading sessions…", 0.5));
    assert!(!scroll.get_visible());
    // The first list hides the line and shows the list; a saved list shows it again above the rows.
    board.take_list(json!({}));
    assert!(!line.is_visible() && scroll.get_visible());
    board.take_list(json!({ "stale": true, "savedAtMs": now_ms() - 1000.0 }));
    assert!(line.is_visible() && scroll.get_visible());
    assert_eq!(line.label(), "Reading sessions…");
    // A fresh list after the saved one hides the line again.
    board.take_list(json!({}));
    assert!(!line.is_visible());
}

pub fn the_loading_line_shows_with_no_list_and_hides_with_the_first_list() {
    let board = Board::new(true, |_| {});
    let line = &board.window.widgets().loading_line;
    board.take_list(json!({ "stale": true, "savedAtMs": now_ms() }));
    assert!(board.window.has_saved_dashboard() && line.get_visible());
    assert!(!line.label().contains("list from"));
    board.take_list(json!({ "threads": [{ "id": "fresh", "state": "idle" }] }));
    assert!(!board.window.has_saved_dashboard() && !line.get_visible());
}

pub fn loading_line_stays_visible_after_a_saved_list_refresh_error() {
    let board = Board::new(true, |_| {});
    let (window, line) = (&board.window, &board.window.widgets().loading_line);
    let saved = row(dashboard(json!({ "stale": true, "savedAtMs": now_ms() })));
    window.apply_dashboard(Some(saved.clone()), None, Some("\"saved\"".into()), false);
    assert_eq!(board.etag().unwrap(), "\"saved\"");
    window.apply_dashboard(None, Some("Cannot load sessions"), None, false);
    assert_eq!(**window.state().refresh.dashboard.borrow().as_ref().unwrap(), saved);
    assert_eq!(board.etag(), None);
    assert!(line.get_visible());
    assert_eq!(window.widgets().notice.label(), "Cannot load sessions");
    board.take_list(json!({}));
    assert!(!line.get_visible());
}

pub fn unchanged_poll_changes_no_state_and_replaced_dashboard_drops_the_tag() {
    let (one, two) = (Some("\"one\""), Some("\"two\""));
    let board = Board::new(false, |_| {});
    let (window, state) = (&board.window, board.window.state());
    let list = |id: &str| dashboard(json!({ "threads": [{ "id": id, "state": "idle" }] }));
    let read = || {
        window.refresh(false, false);
        board.wait();
        let (route, tag) = board.last_read();
        (route, tag, board.etag())
    };
    let text = |tag: Option<&str>| tag.map(str::to_owned);
    board.wait();
    state.refresh.timer.stop();
    board.engine.say_with(DASHBOARD, 200, &list("a"), one);
    assert_eq!(read(), (DASHBOARD.into(), None, text(one)));
    let first = state.refresh.dashboard.borrow().clone().unwrap();
    let is_first = || Rc::ptr_eq(&first, state.refresh.dashboard.borrow().as_ref().unwrap());
    // A 304 changes nothing.
    let notices = state.notice.generation.get();
    assert_eq!(read(), (DASHBOARD.into(), text(one), text(one)));
    assert!(is_first() && state.notice.generation.get() == notices);
    // An error keeps the list and drops the tag.
    board.engine.say_with(DASHBOARD, 500, &json!({ "error": "Cannot load sessions" }), None);
    assert_eq!(read(), (DASHBOARD.into(), text(one), None));
    assert!(is_first() && window.widgets().notice.get_visible());
    board.engine.say_with(DASHBOARD, 200, &list("b"), two);
    assert_eq!(read(), (DASHBOARD.into(), None, text(two)));
    assert!(!is_first() && !window.widgets().notice.get_visible());
    board.engine.say(DASHBOARD, &list("b"));
    assert_eq!(read(), (DASHBOARD.into(), text(two), None));
    // The answer of a changed list that is on its way does not stop the next read.
    board.engine.hold(true);
    window.refresh(false, false);
    window.take_event(BoardEvent::Dashboard);
    assert!(state.refresh.queue.is_loading.get() && state.refresh.queue.is_queued.get());
    let count = board.engine.count(DASHBOARD);
    board.engine.hold(false);
    board.wait();
    assert_eq!(board.engine.count(DASHBOARD), count.max(1) + 1);
}

pub fn a_late_dashboard_from_the_previous_engine_cannot_set_the_new_etag() {
    for is_forced in [false, true] {
        let board = Board::shown();
        let window = &board.window;
        board.engine.say_with(DASHBOARD, 200, &dashboard(json!({})), Some("\"old\""));
        board.engine.hold(true);
        board.engine.take_requests();
        window.refresh(is_forced, false);
        assert_eq!(window.pages().refresh_button.is_sensitive(), !is_forced);
        wait_until(|| board.engine.count(DASHBOARD) == 1);
        board.engine.say_with(DASHBOARD, 200, &dashboard(json!({})), Some("\"new\""));
        // A replacement engine can use the same port and URL.
        window.reconnect(&board.engine.base);
        assert_eq!(board.etag(), None);
        board.engine.hold(false);
        wait_until(|| board.engine.count(DASHBOARD) >= 2 && is_idle(window));
        let requests = board.engine.requests();
        let reads: Vec<_> = requests.iter().filter(|line| line.contains(" /api/dashboard")).collect();
        // A forced refresh asks the new engine with force too, so that its answer enables the refresh button again.
        assert_eq!(reads[1].contains("?force=1"), is_forced);
        assert!(!reads[1].contains("if-none-match"));
        assert_eq!(board.etag().unwrap(), "\"new\"");
        assert!(window.pages().refresh_button.is_sensitive());
    }
}

pub fn a_list_reply_trims_the_heap_once_a_minute_on_linux() {
    let trims = Rc::new(Cell::new(0));
    let count = trims.clone();
    let board = Board::new(true, |start| {
        start.hooks.trim_heap = Some(Rc::new(move || count.set(count.get() + 1)));
        start.hooks.heap_trim = SHORT;
    });
    let timer = &board.window.state().refresh.heap_trim;
    // A 304 (no list) and an error start no timer.
    board.window.apply_dashboard(None, None, None, false);
    board.window.apply_dashboard(None, Some("Cannot load sessions"), None, false);
    assert!(!timer.is_set());
    // Two lists in one minute start one timer.
    board.take_list(json!({}));
    board.take_list(json!({}));
    assert!(timer.is_set());
    wait_until(|| trims.get() == 1);
    assert!(!timer.is_set());
    board.window.apply_dashboard(None, None, None, false);
    assert!(!timer.is_set());
    board.take_list(json!({}));
    assert!(timer.is_set());
    // Closing the window removes the pending timer.
    board.window.on_close();
    assert!(!timer.is_set());
    run_for(2 * SHORT.as_millis() as u64);
    assert_eq!(trims.get(), 1);
    // Another system or C library
    let board = Board::new(true, |start| start.hooks.trim_heap = None);
    board.take_list(json!({}));
    assert!(!board.window.state().refresh.heap_trim.is_set());
}

// The stream and the tick

pub fn a_stream_connection_after_the_first_scan_refreshes_a_saved_list_at_once() {
    let board = Board::shown();
    let (window, state) = (&board.window, board.window.state());
    for (stale, route) in [(true, "/api/dashboard?stale=1"), (false, DASHBOARD)] {
        let list = dashboard(json!({ "stale": stale }));
        window.apply_dashboard(Some(row(list)), None, Some("\"tag\"".into()), false);
        board.engine.take_requests();
        window.take_event(BoardEvent::Connected);
        // The read goes out at once. A fresh list keeps its tag and takes the usual read of a connection.
        assert_eq!(state.messages.seen.borrow().is_none(), stale);
        assert_eq!(board.etag().is_none(), stale);
        board.wait();
        assert_eq!(board.last_read(), (route.into(), (!stale).then(|| "\"tag\"".into())));
    }
}

pub fn tick_reads_the_list_unless_the_connected_stream_sends_every_list_change() {
    let connected = |list_events: bool| {
        let data =
            json!({ "version": 0, "reason": "connected", "sources": {}, "uiClient": true, "listEvents": list_events });
        format!("event: connected\ndata: {data}\n\n")
    };
    for has_list_events in [true, false] {
        let board = Board::new(true, |_| {});
        let (window, timer) = (&board.window, &board.window.state().refresh.timer);
        assert!(timer.is_set());
        board.engine.set_stream(&connected(has_list_events));
        board.engine.hold(false);
        // The first stream had no headers.
        window.reconnect(&board.engine.base);
        // The stream is connected when it asks for the inbox.
        wait_until(|| board.engine.count("/api/connector/inbox") > 0 && is_idle(window));
        assert_eq!(timer.is_set(), !has_list_events);
        let count = board.engine.count(DASHBOARD);
        let is_over = window.tick().is_break();
        assert_eq!(is_over, has_list_events);
        board.wait();
        // A desktop server or an older engine can have a connected stream but no timer-scan events: keep the poll.
        assert_eq!(board.engine.count(DASHBOARD) - count, usize::from(!has_list_events));
        // A stream that ends starts the tick again.
        board.engine.end_streams();
        wait_until(|| timer.is_set());
        run_for(50);
        let count = board.engine.count(DASHBOARD);
        assert!(window.tick().is_continue());
        wait_until(|| is_idle(window));
        assert_eq!(board.engine.count(DASHBOARD), count + 1);
        window.on_close();
        assert!(window.tick().is_break() && !timer.is_set());
    }
}

pub fn a_lost_stream_follows_a_moved_engine_and_closes_the_board_on_a_quit() {
    let (first, second) = (Rc::new(Engine::new()), Engine::new());
    for engine in [&*first, &second] {
        engine.set_stream("");
        engine.say(DASHBOARD, &dashboard(json!({})));
    }
    let moved = json!({ "state": "moved", "url": second.base, "token": "token-b", "pid": 5151 }).to_string();
    let answers = Arc::new(Mutex::new(vec![json!({ "state": "quit" }).to_string(), moved]));
    let asked = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (given, requests) = (answers.clone(), asked.clone());
    let line = json!({ "url": first.base, "token": TOKEN, "pid": 4242, "node": "/opt/asb" });
    let list = row(dashboard(json!({ "sourcesRevision": "early" })));
    let hooks = LauncherHooks {
        set_token: Box::new(set_source_token),
        fetch: Box::new(move |_, _| Ok((Reply::Data(list), Some("\"early\"".into())))),
        follow: Box::new(move |program, request| {
            assert_eq!(program, "/opt/asb");
            requests.lock().unwrap().push(serde_json::from_str(request).unwrap());
            Ok(given.lock().unwrap().pop().unwrap().into_bytes())
        }),
        follow_wait: Duration::ZERO,
    };
    let start: Launcher = Arc::new(LauncherStart::start(Cursor::new(format!("{line}\n")), hooks).unwrap());
    assert_eq!(start.address().unwrap(), first.base);
    let board = Board::new(false, |options| {
        options.base = first.base.clone();
        options.launcher = Some(start.clone());
        options.first_load = Some(start.clone());
    });
    let window = &board.window;
    // The first list is the one of the launcher start, so the board sends no request for it.
    assert!(window.state().refresh.queue.is_loading.get());
    // What the application does with the news of the launcher start
    let quits = Rc::new(Cell::new(0));
    let (count, weak) = (quits.clone(), window.downgrade());
    start.reconnect(to_main_thread(glib::Priority::DEFAULT_IDLE, move |event| match event {
        LauncherEvent::Moved { base, token } => {
            set_source_token(&token);
            weak.upgrade().unwrap().reconnect(&base);
        }
        LauncherEvent::Quit => count.set(count.get() + 1),
    }));
    wait_until(|| window.state().refresh.dashboard.borrow().is_some());
    wait_until(|| first.open_streams() > 0 && is_idle(window));
    first.end_streams();
    wait_until(|| second.open_streams() > 0 && is_idle(window) && !start.is_following());
    assert_eq!(*asked.lock().unwrap(), [json!({ "pid": 4242, "token": TOKEN })]);
    assert_eq!((window.state().base.borrow().clone(), source_token()), (second.base.clone(), "token-b".into()));
    // The new stream reports its loss too, and the next helper gets the new engine.
    second.end_streams();
    wait_until(|| quits.get() == 1);
    assert_eq!(asked.lock().unwrap()[1], json!({ "pid": 5151, "token": "token-b" }));
    assert_eq!(*window.state().base.borrow(), second.base);
    // Another window of the program finds the first list taken.
    let other = Board::new(false, |options| options.first_load = Some(start.clone()));
    other.wait();
    assert_eq!(other.engine.count(DASHBOARD), 1);
}

pub fn a_failed_early_request_gives_a_normal_refresh() {
    let line = json!({ "url": "http://127.0.0.1:1", "token": TOKEN });
    let hooks = LauncherHooks {
        set_token: Box::new(|_| {}),
        fetch: Box::new(|_, _| Err("The engine does not answer.".into())),
        follow: Box::new(|_, _| Err("no program".into())),
        follow_wait: Duration::ZERO,
    };
    let start: Launcher = Arc::new(LauncherStart::start(Cursor::new(format!("{line}\n")), hooks).unwrap());
    let board = Board::new(false, |options| options.first_load = Some(start));
    assert_eq!(board.engine.count(DASHBOARD), 0);
    wait_until(|| board.window.state().refresh.dashboard.borrow().is_some());
    assert_eq!(board.engine.count(DASHBOARD), 1);
    assert!(!board.window.widgets().notice.get_visible());
}

pub fn reconnect_keeps_the_board_and_preferences_and_uses_the_new_engine() {
    let board = Board::shown();
    let window = &board.window;
    window.open_preferences();
    let preferences = window.preferences().unwrap();
    board.take_list(json!({ "messages": [{ "from": "a", "to": "b", "atMs": now_ms() }] }));
    let seen = window.state().messages.seen.borrow().clone();
    assert_eq!(seen.as_ref().unwrap().len(), 1);
    let second = Engine::new();
    second.say(DASHBOARD, &dashboard(json!({ "messages": [{ "from": "a", "to": "b", "atMs": now_ms() }] })));
    let generation = window.state().engine_generation.get();
    set_source_token("token-b");
    window.reconnect(&second.base);
    wait_until(|| second.open_streams() > 0 && second.count(REPORT) > 0 && second.count(DASHBOARD) > 0);
    wait_until(|| is_idle(window));
    let reports: Vec<_> = second.requests().into_iter().filter(|line| line.contains(REPORT)).collect();
    assert!(reports.iter().all(|line| line.contains("x-asb-source-token=token-b")), "{reports:?}");
    assert_eq!(*window.state().base.borrow(), second.base);
    assert_eq!(window.state().engine_generation.get(), generation + 1);
    assert!(Rc::ptr_eq(&preferences, &window.preferences().unwrap()) && preferences.is_open());
    assert!(!window.state().is_closed.get());
    assert!(window.state().messages.seen.borrow().is_some());
    window.close();
    window.reconnect(&board.engine.base);
    assert_eq!(*window.state().base.borrow(), second.base);
}

pub fn a_reconnect_with_no_free_thread_reads_the_new_engine_at_the_next_tick() {
    let board = Board::shown();
    let (window, state) = (&board.window, board.window.state());
    let second = Engine::new();
    second.say(DASHBOARD, &dashboard(json!({ "sourcesRevision": "second" })));
    if without_new_threads(|| window.reconnect(&second.base)).is_none() {
        return;
    }
    assert!(!state.refresh.queue.is_loading.get() && state.refresh.timer.is_set());
    let _ = window.tick();
    wait_until(|| second.count(DASHBOARD) > 0 && is_idle(window));
    // A report that gets no thread ends the tick before its read.
    state.report.last.take();
    let _ = without_new_threads(|| window.tick());
    assert!(!state.refresh.queue.is_loading.get());
}

pub fn a_tick_that_fails_does_not_run_again_until_the_next_event() {
    let board = Board::shown();
    let (window, refresh) = (&board.window, &board.window.state().refresh);
    refresh.timer.stop();
    refresh.interval_ms.set(20);
    // The report reads this value.
    let held = refresh.sources_revision.borrow_mut();
    window.sync_tick();
    assert!(refresh.timer.is_set());
    println!("The next panic is a part of the test.");
    wait_until(|| !refresh.timer.is_set());
    drop(held);
    let count = board.engine.count(DASHBOARD);
    run_for(100);
    assert_eq!(board.engine.count(DASHBOARD), count);
    window.sync_tick();
    wait_until(|| board.engine.count(DASHBOARD) > count);
}

pub fn a_window_that_gets_no_thread_is_not_made() {
    // The first window of a program can start threads of GTK.
    let board = Board::shown();
    let start = board_start(&board.engine.base, board.folder.path());
    let windows = application().windows().len();
    board.engine.take_requests();
    let Some(made) = without_new_threads(|| SwitchboardWindow::new(&application(), start)) else { return };
    assert!(made.is_none());
    assert_eq!(application().windows().len(), windows);
    run_for(100);
    assert_eq!(board.engine.requests(), [""; 0]);
}

pub fn board_opens_a_tray_window_only_for_its_own_client_id() {
    let board = Board::new(true, |_| {});
    let client = board.client();
    for other in ["another-board", "", &client.to_uppercase()] {
        board.event("usage", other);
    }
    assert_eq!(board.shown_windows(), [""; 0]);
    board.event("usage", &client);
    assert_eq!(board.shown_windows(), ["show usage"]);
    assert!(!board.window.is_visible());
    board.event("board", &client);
    assert!(board.window.is_visible());
    board.window.close();
    board.event("messages", &client);
    assert_eq!(board.shown_windows(), ["show usage"]);
}

pub fn tray_event_opens_the_window_only_on_the_board_that_reported_last() {
    let board = Board::new(false, |_| {});
    wait_until(|| board.engine.open_streams() > 0);
    board.engine.end_streams();
    board.engine.set_stream("");
    board.window.reconnect(&board.engine.base);
    wait_until(|| board.engine.open_streams() > 0);
    let client = board.client();
    for data in [
        json!({ "window": "messages", "clientId": "another-board" }),
        json!({ "window": "board", "clientId": client }),
        json!(["usage"]),
        json!({ "window": "messages" }),
        json!({ "window": "usage", "clientId": client }),
    ] {
        board.engine.send_event("show-window", &data);
    }
    wait_until(|| !board.shown_windows().is_empty());
    assert_eq!(board.shown_windows(), ["show usage"]);
    assert!(board.window.is_visible());
}

pub fn board_plays_a_sound_only_for_its_own_client_id() {
    let played = Rc::new(RefCell::new(Vec::new()));
    let sounds = played.clone();
    let board = Board::new(true, |start| {
        start.hooks.play_sound = Rc::new(move |file| sounds.borrow_mut().push(file.to_owned()))
    });
    let play = |client_id: &str| {
        let (file, client_id) = ("opencode_nope_03.wav".into(), client_id.into());
        board.window.take_event(BoardEvent::Sound { file, client_id });
        played.take().len()
    };
    let client = board.client();
    for other in ["another-board", "", &client.to_uppercase()] {
        assert_eq!(play(other), 0);
    }
    assert_eq!(play(&client), 1);
    // A saved list plays no sound.
    board.take_list(json!({ "stale": true }));
    assert_eq!(play(&client), 0);
    board.take_list(json!({}));
    assert_eq!(play(&client), 1);
    // With Sounds off in Preferences > Appearance, this board plays nothing.
    board.window.state().layout.borrow_mut().sounds = false;
    assert_eq!(play(&client), 0);
    board.window.state().layout.borrow_mut().sounds = true;
    board.window.on_close();
    assert_eq!(play(&client), 0);
}

// The notice

pub fn a_notice_of_a_provider_goes_after_its_time() {
    let board = Board::new(true, |start| start.hooks.notice = SHORT);
    let (window, line) = (&board.window, &board.window.widgets().notice);
    let (state, shows) = (&window.state().notice, || line.get_visible().then(|| line.label().to_string()));
    window.set_notice("One", true);
    let generation = state.generation.get();
    // The same text again changes nothing while its timer runs, and does not come back after that.
    window.set_notice("One", true);
    assert_eq!((shows(), state.generation.get()), (Some("One".into()), generation));
    wait_until(|| shows().is_none());
    assert!(!state.timer.is_set());
    window.set_notice("One", true);
    assert_eq!(shows(), None);
    window.set_notice("Two", true);
    assert_eq!(shows(), Some("Two".into()));
    // An error stays, and the timer of the old text does not hide it.
    window.set_notice("Cannot load sessions", false);
    assert!(!state.timer.is_set());
    run_for(2 * SHORT.as_millis() as u64);
    assert_eq!(shows(), Some("Cannot load sessions".into()));
    // The text of the provider that was there before the error does not show again.
    window.set_notice("Two", true);
    assert_eq!(shows(), None);
    window.set_notice("Three", true);
    window.set_notice("", true);
    assert_eq!(shows(), None);
    assert!(!state.timer.is_set());
}

pub fn a_notice_is_compared_with_its_text_after_a_nul() {
    let board = Board::new(true, |start| start.hooks.notice = SHORT);
    let (window, line) = (&board.window, &board.window.widgets().notice);
    // GTK shows the text up to the NUL. Another text after it is another notice, and a NUL alone is not an empty text.
    for (text, shown) in [("a\0b", "a"), ("a\0c", "a"), ("\0", "")] {
        window.set_notice(text, true);
        assert!(line.get_visible() && line.label() == shown, "{text:?}");
        wait_until(|| !line.get_visible());
        window.set_notice(text, true);
        assert!(!line.get_visible(), "{text:?}");
    }
}

// The messages

fn message(source: &str, target: &str) -> MessageKey {
    MessageKey::new(source, target, 1.0)
}

fn is_lit(card: &gtk::Widget) -> bool {
    card.has_css_class("asb-message-lit")
}

pub fn a_card_is_lit_until_its_newest_timer_ends() {
    let board = Board::shown();
    let card = &board.add_cards(&["one"])[0];
    board.window.light_row(card, 30);
    board.window.light_row(card, 150);
    run_for(80);
    assert!(is_lit(card), "the timer of the first light does not end the second one");
    wait_until(|| !is_lit(card));
    assert!(Card::of(card).unwrap().light_timer.borrow().is_none());
    board.window.light_row(card, 30);
    board.window.clear_message_light(card);
    assert!(!is_lit(card));
    run_for(60);
}

pub fn the_messages_light_the_rows_wait_for_the_motion_and_fly() {
    let board = Board::shown();
    let (window, strip, pending) =
        (&board.window, &board.window.widgets().list_body, &board.window.state().messages.pending);
    let cards = board.add_cards(&["one", "two", "three"]);
    // While cards glide, the messages wait: each one time, and only the newest.
    strip.set_motion(HashMap::from([("one".to_owned(), (0.0, 0.0, 1.0))]));
    let many: Vec<_> = (0..MESSAGE_FLIGHT_LIMIT + 2).map(|number| message("one", &number.to_string())).collect();
    window.start_messages(many[..2].to_vec());
    window.start_messages(many.clone());
    assert_eq!(*pending.borrow(), many[2..]);
    assert!(cards.iter().all(|card| !is_lit(card)));
    strip.set_motion(HashMap::new());
    // With animations off, both rows light. A card that is not there gives nothing.
    window.start_messages(vec![message("one", "gone"), message("one", "two")]);
    assert_eq!([is_lit(&cards[0]), is_lit(&cards[1]), is_lit(&cards[2])], [true, true, false]);
    assert!(strip.flights().is_empty());
    cards.iter().for_each(|card| window.clear_message_light(card));
    // With animations, a light goes from card to card, and there is room for six.
    gtk::Settings::default().unwrap().set_gtk_enable_animations(true);
    window.start_messages(vec![message("one", "two"); MESSAGE_FLIGHT_LIMIT + 1]);
    assert_eq!(strip.flights().len(), MESSAGE_FLIGHT_LIMIT);
    assert_eq!([is_lit(&cards[0]), is_lit(&cards[1])], [true, false]);
    strip.clear_flights();
    gtk::Settings::default().unwrap().set_gtk_enable_animations(false);
    // A board that is not on the screen plays nothing, and forgets the messages that wait.
    pending.borrow_mut().push(message("one", "two"));
    window.set_visible(false);
    cards.iter().for_each(|card| window.clear_message_light(card));
    window.start_messages(vec![message("one", "two")]);
    assert!(pending.borrow().is_empty() && !is_lit(&cards[0]));
}

pub fn a_new_message_plays_once_and_a_saved_list_plays_none() {
    let board = Board::shown();
    let (window, seen) = (&board.window, &board.window.state().messages.seen);
    let cards = board.add_cards(&["one", "two"]);
    let list = |stale: bool, at_ms: f64| {
        let message = json!({ "from": "one", "to": "two", "atMs": at_ms });
        board.take_list(json!({ "stale": stale, "messages": [message], "threads": idle_sessions(&["one", "two"]) }));
        run_for(100);
        let was_lit = is_lit(&cards[1]);
        cards.iter().for_each(|card| window.clear_message_light(card));
        was_lit
    };
    assert!(list(false, now_ms()));
    let sent_at = now_ms() - 1000.0;
    assert!(list(false, sent_at));
    assert!(!list(false, sent_at), "a message plays only once");
    // No light plays while a saved list shows or when it leaves, and the first fresh list is the new baseline.
    seen.take();
    assert!(!list(true, now_ms()));
    assert!(seen.borrow().is_none());
    let sent_at = now_ms();
    assert!(!list(false, sent_at));
    assert_eq!(seen.borrow().as_ref().unwrap().len(), 1);
    assert!(!list(false, sent_at));
    assert!(list(false, now_ms() - 500.0));
    // A hidden board counts a message as seen.
    window.set_visible(false);
    let sent_at = now_ms();
    assert!(!list(false, sent_at));
    window.present();
    settle(window);
    assert!(!list(false, sent_at));
}

// The colors

pub fn invalid_theme_and_write_or_reset_failure_keep_saved_and_applied_colors() {
    let board = Board::shown();
    let (window, pages) = (&board.window, board.window.pages());
    let path = board.folder.path().join("theme.json");
    let valid = ["#171c22", "#f0f2f5", "#f3c66b", "#b8c0cc", "#586372"];
    let choose = |colors: [&str; 5]| {
        for (picker, color) in pages.color_buttons.iter().zip(colors) {
            picker.set_rgba(&rgba(color));
        }
    };
    let error = || (pages.theme_error.has_css_class("warning"), pages.theme_error.label().to_string());
    choose(valid);
    assert_eq!(pages.theme_mode.selected(), 1);
    assert_eq!(error(), (false, "Colors changed. Select Apply theme to save.".into()));
    window.apply_theme();
    assert_eq!(error(), (false, "Custom theme saved.".into()));
    let (saved, applied) = (std::fs::read(&path).unwrap(), window.hover_colors().unwrap());
    let is_kept = || std::fs::read(&path).unwrap() == saved && Rc::ptr_eq(&applied, &window.hover_colors().unwrap());
    for (index, color) in [(0, "#ffffff"), (1, "#333333"), (3, "#333333"), (2, "#333333")] {
        let mut colors = valid;
        colors[index] = color;
        choose(colors);
        window.apply_theme();
        assert!(is_kept() && error().0 && !error().1.is_empty());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let set_mode = |mode| std::fs::set_permissions(board.folder.path(), PermissionsExt::from_mode(mode)).unwrap();
        choose(["#121212", valid[1], valid[2], valid[3], valid[4]]);
        set_mode(0o500);
        window.apply_theme();
        assert!(is_kept() && error().0 && error().1.starts_with("[Errno 13] "), "{:?}", error());
        window.reset_theme();
        assert_eq!(error(), (true, "Cannot reset the ASB theme. Check its config folder.".into()));
        assert_eq!(pages.theme_mode.selected(), 1);
        assert!(is_kept());
        set_mode(0o700);
        assert_eq!(asb_core::folder::read_dir_sorted(board.folder.path()).unwrap().len(), 1);
    }
    window.reset_theme();
    assert_eq!(error(), (false, "Reset to GNOME colors.".into()));
    assert!(!path.exists() && window.hover_colors().is_none());
}

pub fn palette_publish_sends_changes_once_and_retries_after_failure() {
    let route = "/api/palette";
    let board = Board::new(false, |_| {});
    board.engine.say_with(route, 500, &json!({ "error": "Cannot change this session." }), None);
    let window = &board.window;
    let share = &window.state().palette.share;
    board.wait();
    wait_until(|| !share.is_sending.get());
    // The first request can be faster than the error above.
    share.sent.take();
    window.publish_palette();
    wait_until(|| !share.is_sending.get());
    let count = board.engine.count(route);
    // An error is no reason to try again before the next apply of the colors.
    assert!(count >= 1 && share.sent.borrow().is_none());
    board.engine.say(route, &json!({ "changed": true }));
    window.publish_palette();
    window.publish_palette();
    wait_until(|| !share.is_sending.get());
    window.publish_palette();
    assert_eq!(board.engine.count(route), count + 1);
    assert_eq!(*share.sent.borrow(), *share.wanted.borrow());
    // The newest colors go after the ones that are on their way.
    board.engine.hold(true);
    for accent in ["#ffffff", "#f3c66b", "#aabbcc"] {
        let mut colors = native_colors(window);
        colors.accent = accent.into();
        assert!(window.set_palette(Some(Rc::new(colors))));
        window.publish_palette();
    }
    board.engine.hold(false);
    wait_until(|| !share.is_sending.get());
    let accents: Vec<_> =
        board.engine.bodies(route)[count + 1..].iter().map(|body| body["colors"]["accent"].clone()).collect();
    assert_eq!(accents, ["#ffffff", "#aabbcc"]);
}

pub fn a_failed_palette_request_prints_its_line_after_the_close() {
    const CHILD: &str = "ASB_TEST_PALETTE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert_window_ends(|board| {
            board.engine.say_with("/api/palette", 500, &json!({ "error": "Made-up error." }), None);
            board.engine.hold(true);
            board.window.state().palette.share.sent.take();
            board.window.publish_palette();
        });
        // The test ends this process when it has the line.
        run_for(10_000);
        return;
    }
    // Only another process gives its stderr.
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.arg("a_failed_palette_request_prints_its_line_after_the_close").env(CHILD, "1");
    let mut child = command.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines().map_while(Result::ok);
    let has_line = lines.any(|line| line == "ASB cannot share its palette with the phone: Made-up error.");
    let _ = child.kill();
    child.wait().unwrap();
    assert!(has_line);
}

pub fn the_preferences_window_is_made_once_on_first_use_and_a_closed_window_makes_none() {
    let board = Board::new(true, |_| {});
    assert!(board.window.preferences().is_none());
    board.window.open_preferences();
    let made = board.window.preferences().unwrap();
    assert!(!made.window().has_css_class("asb-custom"));
    board.window.open_preferences();
    assert!(Rc::ptr_eq(&made, &board.window.preferences().unwrap()) && made.window().is_visible());
    let closed = Board::new(true, |_| {});
    closed.window.on_close();
    closed.window.open_preferences();
    assert!(closed.window.preferences().is_none());
}

// The snapshot

pub fn the_snapshot_waits_for_a_drawn_frame_and_saves_one_image() {
    let mut image = PathBuf::new();
    let board = Board::new(true, |start| {
        image = start.theme_path.with_file_name("board.png");
        start.hooks.snapshot = Some(image.clone());
        start.dashboard = Some(row(dashboard(json!({}))));
    });
    assert!(!board.window.state().is_snapshot_pending.get());
    // A window that is not mapped draws no frame, so no save is tried.
    run_for(400);
    assert!(!image.exists());
    board.window.present();
    wait_until(|| image.exists());
    assert!(std::fs::metadata(&image).unwrap().len() > 0);
    // Later frames and lists must not save it again.
    std::fs::remove_file(&image).unwrap();
    board.take_list(json!({}));
    run_for(400);
    assert!(!image.exists());
    let board = Board::new(true, |start| start.hooks.snapshot = None);
    assert!(!board.window.state().is_snapshot_pending.get());
}

// The inbox

pub fn connector_inbox_button_rows_prompt_and_preferences() {
    let board = Board::shown();
    let (window, inbox) = (&board.window, &board.window.widgets().inbox);
    assert!(!inbox.button.get_visible());
    let duet = json!({ "label": "duet", "app": "claude-duet", "appName": "Claude Duet", "title": "Team", "waiting": 1,
        "oldestAtMs": hour_old(3.0), "from": ["one", "two"] });
    let work = |waiting: i32, hours| {
        json!({ "label": "work", "app": "chatgpt", "appName": "ChatGPT", "title": "Work", "waiting": waiting,
            "oldestAtMs": hour_old(hours), "from": ["one", "two"] })
    };
    let empty = json!({ "label": "empty", "app": "chatgpt", "appName": "ChatGPT", "title": "Empty", "waiting": 0 });
    board.engine.say("/api/connector/inbox", &json!({ "accounts": [duet, work(2, 0.2), empty] }));
    window.refresh_inbox();
    wait_until(|| inbox.button.get_visible());
    assert_eq!(inbox.count.text(), "3");
    let name = accessible_text(inbox.button.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL);
    assert_eq!(name.unwrap(), "3 messages wait for AI accounts");
    inbox.button.popup();
    settle(window);
    let panel = inbox.button.popover().unwrap();
    assert!(panel.is_mapped() && !panel.is_autohide());
    let rows = ["Claude Duet · Team", "from one, two", "1 · 3h", "Copy prompt"];
    let more = ["ChatGPT · Work", "from one, two", "2 · 12m", "Copy prompt"];
    assert_eq!(texts(inbox.rows.upcast_ref()), [rows, more].concat());
    let prompt = inbox.rows.first_child().unwrap().last_child().unwrap().downcast::<gtk::Button>().unwrap();
    let caption = || texts(prompt.upcast_ref()).concat();
    prompt.emit_clicked();
    let copied = Rc::new(RefCell::new(None));
    let copy = copied.clone();
    window.clipboard().read_text_async(gtk::gio::Cancellable::NONE, move |text| {
        copy.replace(text.unwrap());
    });
    wait_until(|| copied.borrow().is_some());
    assert_eq!(copied.take().unwrap(), "Check your ASB inbox.");
    assert_eq!(caption(), "Copied");
    run_for(2100);
    assert_eq!(caption(), "Copy prompt");
    assert!(window.inbox_key(gdk::Key::a).is_proceed());
    assert!(window.inbox_key(gdk::Key::Escape).is_stop());
    assert!(!panel.get_visible());
    let focus = gtk::prelude::GtkWindowExt::focus(window).unwrap();
    assert!(focus.is_ancestor(&inbox.button));
    inbox.button.popup();
    window.show_inbox(&[work(1, 0.0)]);
    assert_eq!(texts(inbox.rows.upcast_ref())[2], "1 · now");
    window.show_inbox(&[]);
    assert!(!inbox.button.get_visible() && !panel.get_visible());
}

pub fn only_the_newest_answer_of_the_inbox_counts() {
    let board = Board::shown();
    let route = "/api/connector/inbox";
    let count = &board.window.widgets().inbox.count;
    let say = |waiting| {
        let accounts = [account(["work", "chatgpt", "ChatGPT", "Work"], waiting, 0.0, &["one"])];
        board.engine.say(route, &json!({ "accounts": accounts }));
    };
    let ask = || {
        let asked = board.engine.count(route);
        board.window.refresh_inbox();
        wait_until(|| board.engine.count(route) > asked);
    };
    board.engine.hold(true);
    say(5);
    ask();
    // The answer is there, but a newer request or another engine makes it old.
    board.window.state().inbox.generation.set(100);
    board.engine.hold(false);
    run_for(100);
    assert_eq!(count.text(), "");
    say(2);
    ask();
    wait_until(|| count.text() == "2");
    // An answer with no accounts changes nothing.
    board.engine.say(route, &json!({}));
    ask();
    run_for(100);
    assert_eq!(count.text(), "2");
}

// The main menu

pub fn main_menu_no_grab_focus_inactive_unmap_and_close() {
    let board = Board::shown();
    let window = &board.window;
    let (button, outside) = (&window.widgets().menu_button, &window.widgets().search_button);
    let popover = button.popover().unwrap();
    let open = || {
        window.present();
        button.popup();
        settle(window);
        assert!(popover.is_mapped() && !popover.is_autohide());
        assert!(gtk::prelude::GtkWindowExt::focus(window).unwrap().is_ancestor(&popover));
        assert_eq!(texts(popover.upcast_ref()).join(" "), "Messages Usage Preferences");
    };
    open();
    outside.grab_focus();
    wait_until(|| !popover.get_visible());
    assert_eq!(gtk::prelude::GtkWindowExt::focus(window).as_ref(), Some(outside.upcast_ref()));
    open();
    window.set_visible(false);
    wait_until(|| !popover.get_visible());
    open();
    window.close();
    wait_until(|| !popover.get_visible());
}

fn find_label(widget: &gtk::Widget, text: &str) -> Option<gtk::Label> {
    let label = widget.downcast_ref::<gtk::Label>().filter(|label| label.text() == text);
    let mut next = widget.first_child();
    let mut found = label.cloned();
    while let Some(child) = next.filter(|_| found.is_none()) {
        found = find_label(&child, text);
        next = child.next_sibling();
    }
    found
}

/// A test with a real pointer
pub fn main_menu_items_accept_one_held_click() {
    let board = Board::shown();
    let window = &board.window;
    let opened = Rc::new(RefCell::new(Vec::new()));
    for name in ["messages", "usage"] {
        let (action, opened) = (gtk::gio::SimpleAction::new(name, None), opened.clone());
        action.connect_activate(move |action, _| opened.borrow_mut().push(action.name().to_string()));
        application().add_action(&action);
    }
    let (button, pointer) = (&window.widgets().menu_button, Pointer::new(window.upcast_ref()));
    let popover = button.popover().unwrap();
    for name in ["Messages", "Usage", "Preferences"] {
        button.popup();
        run_for(300);
        pointer.held_click(&find_label(popover.upcast_ref(), name).unwrap());
        assert!(!popover.get_visible());
    }
    assert_eq!(*opened.borrow(), ["messages", "usage"]);
    assert!(window.preferences().unwrap().is_open());
    for name in ["messages", "usage"] {
        application().remove_action(name);
    }
}
