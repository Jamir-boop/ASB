//! Widget and fake-engine tests for `ActivityWindow` (`asb_native_test.py:6209-6361` + P11 window rules).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use adw::prelude::*;
use asb_board::activity::window::{
    ActivityApp, ActivitySpec, ActivityStart, ActivityWindow, ActivityWindowImpl, EscapeCursor, SyncFetch,
};
use asb_board::logic::activity_text::MESSAGE_PERIODS;
use asb_board::logic::colors::{ThemeColors, validate_theme};
use asb_board::logic::layout_file::{WINDOW_SIZES_FILE, WindowSize, read_window_sizes, write_window_size};
use asb_board::logic::messages::MessagesReply;
use asb_board::logic::row::{BadReply, Row};
use asb_board::net::events::EventTimes;
use asb_board::net::request::{ACTIVITY_ENGINE_COMMAND, ACTIVITY_NO_ENGINE};
use gtk::gdk;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::comparison::accessible_text;
use crate::engine::Engine;
use crate::harness::{run_for, run_idle_work, settle, wait_until};

const TEST_SPEC: ActivitySpec = ActivitySpec {
    kind: "messages",
    title: "Test activity",
    route: "/api/activity/messages",
    periods: &MESSAGE_PERIODS,
    default_period: "7d",
    default_size: (968, 760),
    poll_seconds: 15,
};

struct TestApp {
    open_board: Cell<bool>,
    trims: Cell<usize>,
    forgotten: RefCell<Vec<String>>,
}

impl TestApp {
    fn new(open_board: bool) -> Rc<Self> {
        Rc::new(Self { open_board: Cell::new(open_board), trims: Cell::new(0), forgotten: RefCell::new(Vec::new()) })
    }
}

impl ActivityApp for TestApp {
    fn has_open_board(&self) -> bool {
        self.open_board.get()
    }
    fn trim_heap_later(&self) {
        self.trims.set(self.trims.get() + 1);
    }
    fn forget(&self, kind: &str, _window: &adw::Window) {
        self.forgotten.borrow_mut().push(kind.into());
    }
}

/// The data and the previous data of a render
type Render = (Rc<Row>, Option<Rc<Row>>);

struct ProbeDelegate {
    renders: RefCell<Vec<Render>>,
    /// The error of the next render
    fails: RefCell<Option<BadReply>>,
    /// The window, for what it shows when it calls this
    window: RefCell<Option<gtk::glib::WeakRef<adw::Window>>>,
    hidden_while_visible: Cell<bool>,
    time_changes: Cell<usize>,
    escape_back_steps: Cell<usize>,
    cursor_active: Rc<Cell<bool>>,
    cursor_mapped: Rc<Cell<bool>>,
    compact: Cell<bool>,
    hidden_count: Cell<usize>,
    finished_count: Cell<usize>,
}

impl ProbeDelegate {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            renders: RefCell::new(Vec::new()),
            fails: RefCell::new(None),
            window: RefCell::new(None),
            hidden_while_visible: Cell::new(false),
            time_changes: Cell::new(0),
            escape_back_steps: Cell::new(0),
            cursor_active: Rc::new(Cell::new(false)),
            cursor_mapped: Rc::new(Cell::new(true)),
            compact: Cell::new(false),
            hidden_count: Cell::new(0),
            finished_count: Cell::new(0),
        })
    }
}

struct DummyCursor {
    active: Rc<Cell<bool>>,
    mapped: Rc<Cell<bool>>,
}

impl EscapeCursor for DummyCursor {
    fn has_hover(&self) -> bool {
        self.active.get()
    }
    fn is_mapped(&self) -> bool {
        self.mapped.get()
    }
    fn clear_hover(&self) {
        self.active.set(false);
    }
}

impl ActivityWindowImpl for ProbeDelegate {
    fn render(&self, data: &Rc<Row>, previous: Option<&Rc<Row>>) -> Result<(), BadReply> {
        self.renders.borrow_mut().push((data.clone(), previous.cloned()));
        self.fails.take().map_or(Ok(()), Err)
    }
    fn time_changed(&self) -> Result<(), BadReply> {
        self.time_changes.set(self.time_changes.get() + 1);
        Ok(())
    }
    fn escape_cursors(&self) -> Vec<Box<dyn EscapeCursor>> {
        vec![Box::new(DummyCursor { active: self.cursor_active.clone(), mapped: self.cursor_mapped.clone() })]
    }
    fn escape_back(&self) -> bool {
        let steps = self.escape_back_steps.get();
        if steps > 0 {
            self.escape_back_steps.set(steps - 1);
            true
        } else {
            false
        }
    }
    fn on_close_to_hidden(&self) {
        self.hidden_count.set(self.hidden_count.get() + 1);
        let window = self.window.borrow().as_ref().and_then(|window| window.upgrade());
        self.hidden_while_visible.set(window.is_some_and(|window| window.get_visible()));
    }
    fn on_finish(&self) {
        self.finished_count.set(self.finished_count.get() + 1);
    }
    fn is_status_compact(&self) -> bool {
        self.compact.get()
    }
}

fn make_probe(
    dir: &TempDir,
    app: Rc<TestApp>,
    base: &str,
    fetch: Option<SyncFetch>,
    clock: Option<Rc<dyn Fn() -> i64>>,
) -> (Rc<ActivityWindow>, Rc<ProbeDelegate>) {
    let mut start = ActivityStart::new(None, app, base.into(), dir.path().join("theme.json"));
    start.fetch = fetch;
    start.clock = clock;
    start.event_times = EventTimes { reply: Duration::from_millis(200), retry: Duration::from_millis(50) };
    let win = ActivityWindow::new(TEST_SPEC, start);
    let delegate = ProbeDelegate::new();
    delegate.window.replace(Some(win.window().downgrade()));
    win.set_delegate(Rc::downgrade(&delegate) as _);
    win.apply_current_palette();
    (win, delegate)
}

fn row_of(value: Value) -> Row {
    value.as_object().unwrap().clone()
}

/// Port of `ActivityWindowCheck.test_window_title_periods_and_loading_page` (`asb_native_test.py:6209`).
pub fn window_title_periods_and_loading_page() {
    let dir = TempDir::new().unwrap();
    let routes: Rc<RefCell<Vec<String>>> = Rc::default();
    let r = routes.clone();
    let fetch: SyncFetch = Rc::new(move |route| {
        r.borrow_mut().push(route.into());
        Ok(row_of(json!({"nowMs": 100, "messages": []})))
    });
    let (win, _del) = make_probe(&dir, TestApp::new(false), "http://127.0.0.1:1", Some(fetch), None);
    win.window().present();
    settle(win.window());

    assert_eq!(win.window().title().as_deref(), Some("Test activity"));
    assert!(!win.window().is_modal());
    assert!(win.window().transient_for().is_none());
    let menu = win.period_menu();
    let model = menu.model().unwrap().downcast::<gtk::StringList>().unwrap();
    let items: Vec<String> = (0..model.n_items()).map(|i| model.string(i).unwrap().into()).collect();
    assert_eq!(items, ["24 hours", "7 days", "30 days"]);
    assert_eq!(menu.selected(), 1);
    assert_eq!(menu.tooltip_text().as_deref(), Some("Period"));
    assert_eq!(accessible_text(menu.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).as_deref(), Some("Period"));
    assert_eq!(win.period(), "7d");
    assert!(win.data().is_none());
    assert!(routes.borrow().is_empty());
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("loading"));
    let spinner = win.stack().visible_child().unwrap().downcast::<gtk::Spinner>().unwrap();
    assert!(spinner.is_spinning());

    win.window().close();
    run_idle_work();
}

/// Port of `ActivityWindowCheck.test_http_304_keeps_data_skips_render_and_advances_clock` (`asb_native_test.py:6223`).
pub fn http_304_keeps_data_skips_render_and_advances_clock() {
    let dir = TempDir::new().unwrap();
    let engine = Engine::new();
    engine.say_with("/api/activity/messages", 200, &json!({"nowMs": 100, "messages": []}), Some("\"first\""));
    let clock_val = Arc::new(AtomicI64::new(1234));
    let cv = clock_val.clone();
    let (win, del) =
        make_probe(&dir, TestApp::new(false), &engine.base, None, Some(Rc::new(move || cv.load(Ordering::Relaxed))));

    win.refresh();
    wait_until(|| win.data().is_some());
    assert_eq!(del.renders.borrow().len(), 1);
    assert_eq!(win.data().unwrap()["nowMs"], json!(100));

    // Second refresh sends If-None-Match: "first", engine returns 304 -> skips render, updates nowMs, calls time_changed.
    win.refresh();
    wait_until(|| del.time_changes.get() == 1);
    assert!(engine.requests().last().unwrap().contains("if-none-match=\"first\""));
    assert_eq!(del.renders.borrow().len(), 1);
    assert_eq!(win.data().unwrap()["nowMs"], json!(1234));

    win.finish();
}

/// Port of `ActivityWindowCheck.test_http_period_change_never_reuses_another_period_tag` (`asb_native_test.py:6244`).
pub fn http_period_change_never_reuses_another_period_tag() {
    let dir = TempDir::new().unwrap();
    let engine = Engine::new();
    engine.say_with("/api/activity/messages", 200, &json!({"nowMs": 100}), Some("\"tag-1\""));
    let (win, del) = make_probe(&dir, TestApp::new(false), &engine.base, None, None);

    win.refresh();
    wait_until(|| del.renders.borrow().len() == 1);
    win.set_period("30d").unwrap();
    wait_until(|| del.renders.borrow().len() == 2);
    win.set_period("7d").unwrap();
    wait_until(|| del.renders.borrow().len() == 3);

    assert_eq!(
        engine.routes(),
        [
            "GET /api/activity/messages?period=7d",
            "GET /api/activity/messages?period=30d",
            "GET /api/activity/messages?period=7d",
        ]
    );
    // Neither period change sent If-None-Match (data was cleared before refresh).
    for req in engine.requests() {
        assert!(!req.contains("if-none-match="), "unexpected If-None-Match in {req}");
    }
    win.finish();
}

/// Port of `ActivityWindowCheck.test_errors_before_and_after_data` (`asb_native_test.py:6260`).
pub fn errors_before_and_after_data() {
    let dir = TempDir::new().unwrap();
    let answers: Rc<RefCell<VecDeque<Result<Row, String>>>> = Rc::new(RefCell::new(VecDeque::from([
        Err("Cannot load the activity. Check that ASB is running, then try again.".into()),
        Ok(row_of(json!({"n": 1}))),
        Err("Later failure.".into()),
    ])));
    let routes: Rc<RefCell<Vec<String>>> = Rc::default();
    let a = answers.clone();
    let r = routes.clone();
    let fetch: SyncFetch = Rc::new(move |route| {
        r.borrow_mut().push(route.into());
        a.borrow_mut().pop_front().unwrap()
    });
    let (win, del) = make_probe(&dir, TestApp::new(false), "http://127.0.0.1:1", Some(fetch), None);

    win.refresh();
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("error"));
    assert_eq!(win.error_label().label(), "Cannot load the activity. Check that ASB is running, then try again.");
    assert!(win.error_label().wraps());
    assert_eq!(win.retry_button().label().as_deref(), Some("Try again"));
    let page = win.stack().child_by_name("error").unwrap().downcast::<gtk::Box>().unwrap();
    assert_eq!(page.spacing(), 12);
    assert!(!win.error_command_row().get_visible());
    assert!(!win.error_reason_clamp().get_visible());
    assert!(win.error_reason().is_selectable());
    assert_eq!(win.error_icon().icon_name().as_deref(), Some("computer-fail-symbolic"));
    assert_eq!(win.error_icon().pixel_size(), 128);
    assert!(win.error_icon().has_css_class("asb-dim"));
    assert_eq!(win.error_title().label(), "Cannot load test activity");
    assert!(win.error_title().has_css_class("asb-error-title"));
    assert!(win.retry_button().has_css_class("suggested-action"));
    assert!(win.retry_button().has_css_class("pill"));

    let custom = validate_theme(&json!({
        "background": "#171c22",
        "text": "#f0f2f5",
        "accent": "#f3c66b",
        "muted": "#b8c0cc",
        "divider": "#586372",
    }))
    .unwrap();
    win.set_palette(Some(custom));
    assert!(win.css_text().contains("button.suggested-action { background: #f3c66b; color: #171c22; }"));

    win.retry_button().emit_clicked();
    assert_eq!(routes.borrow().len(), 2);
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("data"));
    assert_eq!(del.renders.borrow().len(), 1);
    assert!(del.renders.borrow()[0].1.is_none());

    // Error while data shows keeps data and does not call render again.
    win.refresh();
    assert_eq!(routes.borrow().len(), 3);
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("data"));
    assert_eq!(win.data().unwrap()["n"], json!(1));
    assert_eq!(del.renders.borrow().len(), 1);

    win.finish();
}

/// Port of `ActivityWindowCheck.test_period_change_reads_the_new_period` (`asb_native_test.py:6303`).
pub fn period_change_reads_the_new_period() {
    let dir = TempDir::new().unwrap();
    let routes: Rc<RefCell<Vec<String>>> = Rc::default();
    let pages: Rc<RefCell<Vec<String>>> = Rc::default();
    let r = routes.clone();
    let p = pages.clone();
    let win_slot: Rc<RefCell<Option<Rc<ActivityWindow>>>> = Rc::default();
    let ws = win_slot.clone();
    let fetch: SyncFetch = Rc::new(move |route| {
        r.borrow_mut().push(route.into());
        if let Some(w) = ws.borrow().as_ref() {
            p.borrow_mut().push(w.stack().visible_child_name().unwrap().into());
        }
        Ok(row_of(json!({"nowMs": 100})))
    });
    let (win, del) = make_probe(&dir, TestApp::new(false), "http://127.0.0.1:1", Some(fetch), None);
    win_slot.replace(Some(win.clone()));

    win.refresh();
    win.set_period("30d").unwrap();
    assert_eq!(routes.borrow().last().unwrap(), "/api/activity/messages?period=30d");
    assert_eq!(pages.borrow().last().unwrap(), "loading");
    assert!(del.renders.borrow().last().unwrap().1.is_none());
    assert_eq!(win.period_menu().selected(), 2);

    assert_eq!(win.set_period("x").unwrap_err(), "Unknown period: x");
    assert_eq!(win.period(), "30d");

    let reads = routes.borrow().len();
    win.period_menu().set_selected(2);
    assert_eq!(routes.borrow().len(), reads);

    win.period_menu().set_selected(0);
    assert_eq!(win.period(), "24h");
    assert_eq!(routes.borrow().last().unwrap(), "/api/activity/messages?period=24h");
    assert_eq!(pages.borrow().last().unwrap(), "loading");
    assert_eq!(routes.borrow().len(), 3);
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("data"));

    win_slot.take();
    win.finish();
}

/// Port of `ActivityWindowCheck.test_live_refresh_runs_only_while_mapped` (`asb_native_test.py:6322`).
pub fn live_refresh_runs_only_while_mapped() {
    let dir = TempDir::new().unwrap();
    let engine1 = Engine::new();
    engine1.set_stream("event: connected\ndata: {}\n\n");
    engine1.say("/api/activity/messages", &json!({"n": 1}));
    let engine2 = Engine::new();
    engine2.set_stream("event: connected\ndata: {}\n\n");
    engine2.say("/api/activity/messages", &json!({"n": 2}));

    let (win, _del) = make_probe(&dir, TestApp::new(false), &engine1.base, None, None);
    assert!(!win.has_events());
    assert!(!win.has_poll_timer());
    assert_eq!(engine1.count("/api/activity/messages"), 0);

    win.window().present();
    wait_until(|| win.has_events() && win.has_poll_timer() && engine1.count("/api/activity/messages") >= 1);
    wait_until(|| engine1.open_streams() >= 1);

    // Reconnect while mapped switches stream and refreshes on engine2.
    win.reconnect(&engine2.base);
    wait_until(|| engine2.count("/api/activity/messages") >= 1 && engine2.open_streams() >= 1);

    // Hide stops stream and poll timer.
    win.window().set_visible(false);
    wait_until(|| !win.window().is_mapped());
    assert!(!win.has_events());
    assert!(!win.has_poll_timer());

    // Show again restarts stream and poll timer.
    win.window().present();
    wait_until(|| win.has_events() && win.has_poll_timer() && engine2.count("/api/activity/messages") >= 2);

    win.window().close();
    run_idle_work();
    assert!(win.is_closed());
    assert!(!win.has_events());
    assert!(!win.has_poll_timer());
}

/// Port of `ActivityWindowCheck.test_control_w_closes_and_forgets_the_window` (`asb_native_test.py:6353`).
pub fn control_w_closes_and_forgets_the_window() {
    let dir = TempDir::new().unwrap();
    let app = TestApp::new(false);
    let fetch: SyncFetch = Rc::new(|_| Ok(row_of(json!({"nowMs": 100}))));
    let (win, del) = make_probe(&dir, app.clone(), "http://127.0.0.1:1", Some(fetch), None);
    win.window().present();
    settle(win.window());

    let mut found = None;
    for i in 0..win.shortcuts().n_items() {
        let item = win.shortcuts().item(i).unwrap().downcast::<gtk::Shortcut>().unwrap();
        if item.trigger().is_some_and(|t| t.to_str() == "<Control>w") {
            found = Some(item);
        }
    }
    let shortcut = found.expect("<Control>w shortcut missing");
    shortcut.action().unwrap().activate(gtk::ShortcutActionFlags::EXCLUSIVE, win.window(), None);
    run_idle_work();
    assert!(win.is_closed());
    assert_eq!(del.finished_count.get(), 1);
    assert_eq!(*app.forgotten.borrow(), ["messages"]);
}

/// Engine-not-answering error page splits text/reason, shows command chip, copy button resets after 2 s, retry recovers.
pub fn no_engine_error_splits_reason_and_copy_command() {
    let dir = TempDir::new().unwrap();
    let msg = format!("{ACTIVITY_NO_ENGINE}\nConnection refused");
    let fetch: SyncFetch = Rc::new(move |_| Err(msg.clone()));
    let (win, _del) = make_probe(&dir, TestApp::new(false), "http://127.0.0.1:1", Some(fetch), None);
    win.window().present();
    win.refresh();
    settle(win.window());

    assert_eq!(win.stack().visible_child_name().as_deref(), Some("error"));
    assert_eq!(win.error_label().label(), ACTIVITY_NO_ENGINE);
    assert!(win.error_command().get_visible());
    assert!(win.error_command_row().get_visible());
    assert_eq!(win.error_command().label(), ACTIVITY_ENGINE_COMMAND);
    assert!(win.error_reason().get_visible());
    assert!(win.error_reason_clamp().get_visible());
    assert_eq!(win.error_reason().label(), "Connection refused");

    win.copy_command().emit_clicked();
    assert_eq!(win.copy_command().tooltip_text().as_deref(), Some("Copied"));
    assert_eq!(
        accessible_text(win.copy_command().upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).as_deref(),
        Some("Copy command")
    );
    win.window().close();
    run_idle_work();
}

/// Period change and reconnect during a held HTTP read drop the stale reply and start a fresh read.
pub fn period_change_and_reconnect_during_held_read_drop_old_reply() {
    let dir = TempDir::new().unwrap();
    let engine1 = Engine::new();
    engine1.say("/api/activity/messages", &json!({"from": 1}));
    engine1.hold(true);
    let engine2 = Engine::new();
    engine2.say("/api/activity/messages", &json!({"from": 2}));

    let (win, del) = make_probe(&dir, TestApp::new(false), &engine1.base, None, None);
    win.refresh();
    wait_until(|| engine1.count("/api/activity/messages") == 1);

    // Change period while 7d read is held: old reply must be dropped, 30d read runs next.
    win.set_period("30d").unwrap();
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("loading"));
    engine1.hold(false);
    wait_until(|| del.renders.borrow().len() == 1);
    assert_eq!(engine1.routes(), ["GET /api/activity/messages?period=7d", "GET /api/activity/messages?period=30d"]);

    // Now hold engine1 again, start a refresh, then reconnect to engine2 during the read.
    engine1.hold(true);
    win.refresh();
    wait_until(|| engine1.count("/api/activity/messages") == 3);
    win.reconnect(&engine2.base);
    engine1.hold(false);
    wait_until(|| win.data().is_some_and(|d| d["from"] == json!(2)));
    assert_eq!(engine2.routes(), ["GET /api/activity/messages?period=30d"]);

    win.finish();
}

/// The period changes and changes back during a read with a tag, and the engine answers 304: there is no data to keep. As in 1.26.0, the refresh in the
/// queue does not run at once, and the next one runs two times.
pub fn a_304_with_no_data_leaves_the_loading_page_until_the_next_refresh() {
    let dir = TempDir::new().unwrap();
    let engine = Engine::new();
    engine.say_with("/api/activity/messages", 200, &json!({"nowMs": 100}), Some("\"first\""));
    let (win, del) = make_probe(&dir, TestApp::new(false), &engine.base, None, None);
    win.refresh();
    wait_until(|| del.renders.borrow().len() == 1);

    engine.hold(true);
    win.refresh();
    wait_until(|| engine.count("/api/activity/messages") == 2);
    win.set_period("30d").unwrap();
    win.set_period("7d").unwrap();
    engine.hold(false);
    run_for(400);
    assert_eq!(engine.count("/api/activity/messages"), 2);
    assert!(win.data().is_none());
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("loading"));

    win.refresh();
    wait_until(|| engine.count("/api/activity/messages") == 4);
    assert_eq!(win.stack().visible_child_name().as_deref(), Some("data"));
    win.finish();
}

/// An error in the render of a window ends this refresh: the refresh in the queue waits for the next one.
pub fn an_error_in_a_render_keeps_the_queued_refresh_for_the_next_one() {
    let dir = TempDir::new().unwrap();
    let engine = Engine::new();
    engine.say("/api/activity/messages", &json!({"n": 1}));
    let (win, del) = make_probe(&dir, TestApp::new(false), &engine.base, None, None);
    let machine_without_id = row_of(json!({"machines": [{}]}));
    del.fails.replace(Some(MessagesReply::read(&machine_without_id).unwrap_err()));
    engine.hold(true);
    win.refresh();
    wait_until(|| engine.count("/api/activity/messages") == 1);
    win.refresh();
    engine.hold(false);
    run_for(400);
    assert_eq!((engine.count("/api/activity/messages"), del.renders.borrow().len()), (1, 1));

    win.refresh();
    wait_until(|| del.renders.borrow().len() == 3);
    win.finish();
}

/// Multiple dashboard events within 1,000 ms trigger exactly one refresh.
pub fn dashboard_events_debounce_to_one_refresh() {
    let dir = TempDir::new().unwrap();
    let engine = Engine::new();
    engine.set_stream("event: connected\ndata: {}\n\n");
    engine.say("/api/activity/messages", &json!({"n": 1}));

    let (win, _del) = make_probe(&dir, TestApp::new(false), &engine.base, None, None);
    win.window().present();
    wait_until(|| engine.count("/api/activity/messages") == 1 && engine.open_streams() >= 1);

    engine.send_event("dashboard", &json!({}));
    engine.send_event("dashboard", &json!({}));
    engine.send_event("dashboard", &json!({}));
    run_for(1250);
    assert_eq!(engine.count("/api/activity/messages"), 2);

    win.window().close();
    run_idle_work();
}

/// Close hides, saves size, and trims heap when a board is open; destroys and forgets when no board is open.
pub fn close_with_board_hides_and_saves_size_and_without_board_destroys() {
    let dir = TempDir::new().unwrap();
    let sizes_path = dir.path().join(WINDOW_SIZES_FILE);
    write_window_size(&sizes_path, "messages", WindowSize { width: 820, height: 640, is_maximized: false }).unwrap();

    let app = TestApp::new(true);
    let fetch: SyncFetch = Rc::new(|_| Ok(row_of(json!({"nowMs": 100}))));
    let (win, del) = make_probe(&dir, app.clone(), "http://127.0.0.1:1", Some(fetch), None);
    assert_eq!(win.window().default_size(), (820, 640));
    win.window().present();
    settle(win.window());

    win.window().set_default_size(900, 700);
    win.window().close();
    run_idle_work();
    assert!(!win.is_closed());
    assert!(!win.window().get_visible());
    assert_eq!((del.hidden_count.get(), del.hidden_while_visible.get()), (1, false));
    assert_eq!(app.trims.get(), 1);
    assert!(app.forgotten.borrow().is_empty());
    let saved = read_window_sizes(&sizes_path);
    assert_eq!(saved, [("messages", WindowSize { width: 900, height: 700, is_maximized: false })]);

    // Now with no open board: close destroys and calls finish/forget once.
    app.open_board.set(false);
    win.window().present();
    settle(win.window());
    win.window().close();
    run_idle_work();
    assert!(win.is_closed());
    assert_eq!(del.finished_count.get(), 1);
    assert_eq!(*app.forgotten.borrow(), ["messages"]);
}

/// Escape steps (mapped cursor -> back -> fresh press >=400 ms closes) and scroll edge + realize hook.
pub fn escape_steps_scroll_edge_and_realize_hook() {
    let dir = TempDir::new().unwrap();
    let app = TestApp::new(false);
    let fetch: SyncFetch = Rc::new(|_| Ok(row_of(json!({"nowMs": 100}))));
    let (win, del) = make_probe(&dir, app, "http://127.0.0.1:1", Some(fetch), None);

    // Add a scrolled window with tall content for scroll-edge check.
    let scroll = gtk::ScrolledWindow::builder().vexpand(true).build();
    let tall = gtk::Box::builder().height_request(1200).build();
    scroll.set_child(Some(&tall));
    win.data_page().append(&scroll);
    win.refresh();
    win.window().present();
    settle(win.window());

    // Dark window (#000000) + scrolled > 0 sets asb-scroll-edge.
    win.set_palette(Some(ThemeColors {
        background: "#000000".into(),
        text: "#ffffff".into(),
        accent: "#3584e4".into(),
        muted: "#9a9996".into(),
        divider: "#383838".into(),
    }));
    scroll.vadjustment().set_value(40.0);
    run_idle_work();
    assert!(win.window().has_css_class("asb-scroll-edge"));
    scroll.vadjustment().set_value(0.0);
    run_idle_work();
    assert!(!win.window().has_css_class("asb-scroll-edge"));

    // Escape step 1: mapped cursor clears first.
    del.cursor_active.set(true);
    del.escape_back_steps.set(1);
    assert!(win.escape_pressed());
    assert!(!del.cursor_active.get());
    assert!(!win.is_closed());

    // Escape step 2: escape_back runs next.
    assert!(win.escape_pressed());
    assert_eq!(del.escape_back_steps.get(), 0);
    assert!(!win.is_closed());

    // Repeat (without Escape key release) does not close.
    assert!(win.escape_pressed());
    assert!(!win.is_closed());

    // Fresh press <400 ms after thread_closed_at does not close.
    win.escape_key_released(gdk::Key::Escape);
    win.set_thread_closed_now();
    assert!(win.escape_pressed());
    assert!(!win.is_closed());

    // Fresh press >=400 ms after thread_closed_at closes.
    win.escape_key_released(gdk::Key::Escape);
    win.set_thread_closed_at_us(win.thread_closed_at_us() - 400_000);
    assert!(win.escape_pressed());
    run_idle_work();
    assert!(win.is_closed());

    // Windows realize hook check (only fires when windows_icon is Some).
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut start =
        ActivityStart::new(None, TestApp::new(false), "http://127.0.0.1:1".into(), dir.path().join("t.json"));
    start.fetch = Some(Rc::new(|_| Ok(row_of(json!({})))));
    start.windows_icon = Some(Rc::new(move |_| {
        c.fetch_add(1, Ordering::Relaxed);
    }));
    let win2 = ActivityWindow::new(TEST_SPEC, start);
    win2.window().present();
    settle(win2.window());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    win2.window().close();
    run_idle_work();
}

/// Closing an `ActivityWindow` during a held read and with an open period menu frees the window and its widgets.
pub fn activity_window_is_freed_during_read_and_with_open_menu() {
    let dir = TempDir::new().unwrap();
    let engine = Engine::new();
    engine.say("/api/activity/messages", &json!({"n": 1}));
    engine.hold(true);

    let (weak_rc, weak_gtk) = {
        let (win, _del) = make_probe(&dir, TestApp::new(false), &engine.base, None, None);
        win.window().present();
        settle(win.window());
        wait_until(|| engine.count("/api/activity/messages") >= 1);
        // Open the period menu popover.
        let mut child = win.period_menu().first_child();
        while let Some(w) = child {
            if let Some(pop) = w.downcast_ref::<gtk::Popover>() {
                pop.popup();
                break;
            }
            child = w.next_sibling();
        }
        settle(win.window());
        let weak_rc = Rc::downgrade(&win);
        let weak_gtk = win.window().downgrade();
        win.window().close();
        (weak_rc, weak_gtk)
    };
    engine.hold(false);
    run_for(100);
    run_idle_work();
    assert!(weak_rc.upgrade().is_none(), "ActivityWindow Rc leaked");
    assert!(weak_gtk.upgrade().is_none(), "AdwWindow leaked");
}
