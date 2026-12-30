//! The application of the board, ported from `SwitchboardApplication` in test/asb_native_test.py and test/asb_native_logic_test.py.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use asb_board::activity::messages::MessagesWindow;
use asb_board::activity::window::{ActivityStart, ActivityWindow};
use asb_board::app::{ACTIVITY_WINDOWS, Activity, ApplicationStart, SwitchboardApplication};
use asb_board::board::window::{BoardHooks, SwitchboardWindow};
use asb_board::logic::layout_file::{WINDOW_SIZES_FILE, WindowSize, read_layout, read_window_sizes, write_window_size};
use asb_board::logic::messages::threads::Thread;
use asb_board::net::events::{BoardEvent, EventTimes};
use asb_board::net::request::source_token;
use asb_board::usage::window::UsageWindow;
use gtk::{gdk, gio};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::engine::Engine;
use crate::harness::{Settings, dashboard, run_for, run_idle_work, settle, wait_until};
use crate::messages_window::Sample;
use crate::usage_window;
use crate::window::DASHBOARD;

const REPORT: &str = "/api/activity/messages";

thread_local! {
    static SAMPLE: Sample = Sample::new();
    static USAGE_SAMPLE: usage_window::Sample = usage_window::Sample::new();
    /// The Messages windows that the application made. A test can hold one.
    static MADE: RefCell<Vec<Rc<MessagesWindow>>> = const { RefCell::new(Vec::new()) };
    static PROGRAMS: Cell<usize> = const { Cell::new(0) };
    static TRIMS: Cell<usize> = const { Cell::new(0) };
}

fn times() -> EventTimes {
    EventTimes { reply: Duration::from_secs(10), retry: Duration::from_secs(10) }
}

fn hooks() -> BoardHooks {
    BoardHooks { events: times(), trim_heap: None, ..BoardHooks::default() }
}

/// The made-up messages and usage, never the network
fn with_sample(start: &mut ActivityStart) {
    let messages = SAMPLE.with(Sample::fetch);
    start.fetch = Some(Rc::new(move |route| {
        if route.starts_with(usage_window::REPORT) {
            Ok(USAGE_SAMPLE.with(|sample| sample.read(route)))
        } else {
            messages(route)
        }
    }));
}

fn with_engine(start: &mut ActivityStart) {
    start.event_times = times();
}

fn make_messages(start: ActivityStart) -> Rc<dyn Activity> {
    let window = MessagesWindow::new(start);
    MADE.with_borrow_mut(|made| made.push(window.clone()));
    window
}

pub(crate) struct Program {
    application: Rc<SwitchboardApplication>,
    engine: Rc<Engine>,
    folder: TempDir,
    _settings: Settings,
}

impl std::ops::Deref for Program {
    type Target = SwitchboardApplication;
    fn deref(&self) -> &SwitchboardApplication {
        &self.application
    }
}

impl Program {
    fn new(change: impl FnOnce(&mut ApplicationStart)) -> Self {
        let settings = Settings::new();
        let (engine, folder) = (Rc::new(Engine::new()), TempDir::new().unwrap());
        engine.say(DASHBOARD, &dashboard(json!({})));
        SAMPLE.with(|sample| {
            sample.take_routes();
            engine.say(REPORT, &sample.reply("/api/activity/messages?period=24h"));
            engine.say("/api/activity/thread", &sample.reply("/api/activity/thread?period=24h&seat=docs"));
        });
        let path = |name: &str| folder.path().join(name);
        let mut start = ApplicationStart::new(engine.base.clone(), path("theme.json"), path("layout.json"));
        start.board_hooks = hooks;
        start.change_activity = with_sample;
        start.activity_windows = vec![("messages", make_messages), ("usage", |start| UsageWindow::new(start))];
        start.trim_heap = Some(|| TRIMS.set(TRIMS.get() + 1));
        change(&mut start);
        let application = SwitchboardApplication::new(start);
        // The bus keeps the name of an application until the end of the process.
        let number = PROGRAMS.with(|count| count.replace(count.get() + 1));
        application.application().set_application_id(Some(&format!("local.asb.Program{number}")));
        application.application().register(gio::Cancellable::NONE).unwrap();
        Self { application, engine, folder, _settings: settings }
    }

    /// With a board on the screen
    pub(crate) fn with_board(change: impl FnOnce(&mut ApplicationStart)) -> Self {
        let program = Self::new(change);
        program.activate();
        settle(&program.board());
        program
    }

    fn boards(&self) -> Vec<SwitchboardWindow> {
        self.application().windows().into_iter().filter_map(|window| window.downcast().ok()).collect()
    }

    pub(crate) fn board(&self) -> SwitchboardWindow {
        self.boards().pop().unwrap()
    }

    pub(crate) fn window_of(&self, kind: &str) -> Rc<ActivityWindow> {
        self.activity_window(kind).unwrap().base().clone()
    }

    pub(crate) fn messages(&self) -> Rc<ActivityWindow> {
        self.window_of("messages")
    }

    pub(crate) fn is_kind_shown(&self, kind: &str) -> bool {
        self.activity_window(kind).is_some_and(|window| window.base().window.get_visible())
    }

    pub(crate) fn is_shown(&self) -> bool {
        self.is_kind_shown("messages")
    }

    /// The palettes that the engine got, when no request is on its way
    fn sizes_file(&self) -> std::path::PathBuf {
        self.folder.path().join(WINDOW_SIZES_FILE)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        for window in self.activity_windows() {
            window.base().window.destroy();
        }
        for board in self.boards() {
            board.close();
            board.on_close();
            board.destroy();
        }
        MADE.take();
        run_idle_work();
    }
}

fn thread_of_last_window() -> Option<(Thread, String)> {
    let window = MADE.with_borrow(|made| made.last().cloned())?;
    window.thread().map(|open| (open.thread, open.title))
}

pub fn show_activity_keeps_one_window_per_kind() {
    let program = Program::new(|_| ());
    program.show_activity("messages", None, None);
    let first = program.messages();
    program.show_activity("messages", Some("docs"), None);
    assert!(Rc::ptr_eq(&first, &program.messages()));
    // An unknown kind only prints its error.
    program.show_activity("nope", None, None);
    assert_eq!((program.activity_windows().len(), MADE.with_borrow(Vec::len)), (1, 1));
    first.refresh();
    assert_eq!(thread_of_last_window(), Some((Thread::Session("docs".into()), String::new())));
    let token = source_token();
    program.reconnect("http://127.0.0.1:3", &token);
    assert_eq!(first.base(), "http://127.0.0.1:3");
    first.window.close();
    run_idle_work();
    assert!(program.activity_window("messages").is_none());
    // Reopening makes a new window, which has the new engine; a window destroyed without a close request is forgotten too.
    program.show_activity("messages", None, None);
    let third = program.messages();
    assert!(!Rc::ptr_eq(&first, &third));
    assert_eq!(third.base(), "http://127.0.0.1:3");
    third.window.destroy();
    run_idle_work();
    assert!(third.is_closed());
    assert!(program.activity_window("messages").is_none());
}

pub fn signal_shutdown_closes_all_windows() {
    let program = Program::with_board(|_| ());
    program.show_activity("messages", None, None);
    settle(&program.messages().window);
    let (board, messages) = (program.board(), program.messages());
    program.close_windows();
    run_idle_work();
    assert!(board.state().is_closed.get() && messages.is_closed());
    assert!(program.application().windows().is_empty() && program.activity_windows().is_empty());
}

pub fn the_keys_and_the_actions_open_the_windows() {
    let program = Program::with_board(|_| ());
    let application = program.application();
    for (action, key) in
        [("app.messages", "<Control>m"), ("app.usage", "<Control>u"), ("win.preferences", "<Control>comma")]
    {
        assert_eq!(application.accels_for_action(action), [key], "{action}");
    }
    application.activate_action("messages", None);
    settle(&program.messages().window);
    let messages = program.messages();
    assert!(program.is_shown());
    application.activate_action("messages", None);
    run_idle_work();
    assert!(Rc::ptr_eq(&messages, &program.messages()));
    assert_eq!(program.activity_windows().len(), 1);
    messages.window.close();
    run_idle_work();
    assert!(!program.is_shown() && !messages.is_closed());
    application.activate_action("usage", None);
    settle(&program.window_of("usage").window);
    assert!(program.is_kind_shown("usage") && !program.is_shown());
}

pub fn a_messages_window_with_an_error_stops_no_theme_or_zoom() {
    let program = Program::with_board(|start| start.change_activity = with_engine);
    program.engine.say_with(REPORT, 500, &json!({ "error": "Read failed" }), None);
    program.show_activity("messages", None, None);
    let window = program.messages();
    wait_until(|| window.stack.visible_child_name().as_deref() == Some("error"));
    let (board, path) = (program.board(), program.folder.path());
    board.pages().color_buttons[2].set_rgba(&gdk::RGBA::new(0.0, 1.0, 0.0, 1.0));
    board.apply_theme();
    assert_eq!(board.pages().theme_error.label(), "Custom theme saved.");
    assert!(path.join("theme.json").is_file() && window.has_custom_colors());
    board.reset_theme();
    assert_eq!(board.pages().theme_error.label(), "Reset to GNOME colors.");
    assert!(!path.join("theme.json").exists() && !window.has_custom_colors());
    board.set_board_zoom(125);
    assert_eq!(read_layout(&path.join("layout.json")).unwrap().zoom, 125);
}

pub fn closing_a_window_hides_it_and_the_next_open_shows_it_again() {
    let program = Program::with_board(|start| start.change_activity = with_engine);
    let count = |route: &str| program.engine.count(route);
    program.show_activity("messages", Some("docs"), Some("Update the install guide"));
    let window = program.messages();
    wait_until(|| count("/api/activity/thread") == 1);
    assert_eq!(count(REPORT), 1);
    let route = program.engine.routes().into_iter().find(|route| route.contains("/thread")).unwrap();
    assert_eq!(route, "GET /api/activity/thread?period=24h&seat=docs");
    assert_eq!(window.stack.visible_child_name().as_deref(), Some("data"));
    assert_eq!(thread_of_last_window().unwrap().0, Thread::Session("docs".into()));
    window.window.close();
    run_idle_work();
    // Hidden, not closed: no stream, no timers, and the thread is closed.
    assert!(!window.window.get_visible() && !window.is_closed());
    assert!(Rc::ptr_eq(&window, &program.messages()));
    assert!(program.application().windows().contains(window.window.upcast_ref()));
    assert!(!window.has_events() && !window.has_poll_timer());
    assert_eq!(thread_of_last_window(), None);
    assert!(program.has_heap_trim());
    // The menu opens the same window: live again, one read, and its last data until the reply.
    program.application().activate_action("messages", None);
    wait_until(|| count(REPORT) == 2);
    assert!(Rc::ptr_eq(&window, &program.messages()));
    assert!(program.is_shown() && window.has_events() && window.has_poll_timer());
    assert_eq!(window.stack.visible_child_name().as_deref(), Some("data"));
    assert_eq!(thread_of_last_window(), None);
    // The board close destroys a hidden window; no request runs after it.
    window.window.close();
    run_idle_work();
    program.board().close();
    run_idle_work();
    assert!(window.is_closed());
    assert!(program.activity_window("messages").is_none());
    assert!(!program.application().windows().contains(window.window.upcast_ref()));
    window.refresh();
    run_for(100);
    assert_eq!(count(REPORT), 2);
}

pub fn a_window_without_a_board_closes_for_good() {
    for kind in ["messages", "usage"] {
        let program = Program::with_board(|_| ());
        program.show_activity(kind, None, None);
        let window = program.window_of(kind);
        settle(&window.window);
        program.board().close();
        run_idle_work();
        // A shown window stays when the board closes; its own close then destroys it.
        assert!(program.is_kind_shown(kind) && !window.is_closed());
        window.window.close();
        run_idle_work();
        assert!(window.is_closed());
        assert!(program.activity_window(kind).is_none());
    }
}

/// The window half of `test_row_panel_show_messages_opens_the_thread_of_that_session`: the panel is in `panels.rs`.
pub fn show_messages_opens_the_thread_of_that_session() {
    let program = Program::with_board(|_| ());
    let title = "Review the parser changes";
    program.board().fixed().activity.show_activity("messages", Some("parser-review"), Some(title));
    let window = program.messages();
    window.refresh();
    settle(&window.window);
    assert_eq!(thread_of_last_window(), Some((Thread::Session("parser-review".into()), title.into())));
    let routes = SAMPLE.with(Sample::take_routes);
    assert!(routes.contains(&"/api/activity/thread?period=24h&seat=parser-review".into()), "{routes:?}");
}

pub fn a_tray_event_opens_the_window_only_on_the_board_that_reported_last() {
    let program = Program::with_board(|_| ());
    let board = program.board();
    let own = board.fixed().ui_client_id.clone();
    let send = |window: &str, client_id: &str| {
        board.take_event(BoardEvent::ShowWindow { window: window.into(), client_id: client_id.into() });
    };
    send("messages", "another-board");
    send("board", &own);
    send("messages", "");
    assert!(program.activity_windows().is_empty());
    send("usage", &own);
    assert!(program.is_kind_shown("usage") && !program.is_shown());
    send("messages", &own);
    assert!(program.is_shown());
}

pub fn open_window_variable_opens_the_board_then_the_window() {
    for value in ["messages", "usage", "x", "", "search", "board"] {
        let kinds: Vec<&str> = ["messages", "usage"].into_iter().filter(|kind| *kind == value).collect();
        let program = Program::new(|start| start.open_window = value.into());
        program.activate();
        assert_eq!(program.boards().len(), 1, "{value}");
        assert!(program.activity_windows().is_empty(), "{value}");
        run_idle_work();
        settle(&program.board());
        assert_eq!(program.activity_windows().len(), kinds.len(), "{value}");
        assert!(kinds.iter().all(|kind| program.is_kind_shown(kind)), "{value}");
        let board = program.board();
        assert!(board.get_visible());
        let is_open = board.widgets().search_row.reveals_child();
        assert_eq!(is_open, value == "search", "{value}");
        if value == "board" {
            assert!(gtk::prelude::GtkWindowExt::focus(&board).is_none());
        }
        // The value counts one time. The next start shows the same board.
        program.activate();
        run_idle_work();
        assert_eq!((program.boards().len(), program.activity_windows().len()), (1, kinds.len()));
    }
}

pub fn messages_and_usage_keep_their_own_size() {
    let program = Program::with_board(|_| ());
    let open_kind = |kind: &str| {
        program.show_activity(kind, None, None);
        let window = program.window_of(kind);
        settle(&window.window);
        window
    };
    let open = || open_kind("messages");
    let close = |window: Rc<ActivityWindow>| {
        window.window.close();
        run_idle_work();
        // The next window reads the file.
        window.window.destroy();
        run_idle_work();
    };
    let size = |window: &ActivityWindow| (window.window.width(), window.window.height());
    let window = open();
    assert_eq!(window.window.default_size(), (968, 760));
    window.window.set_default_size(1000, 700);
    wait_until(|| size(&window) == (1000, 700));
    close(window);
    let read = || serde_json::from_slice::<Value>(&std::fs::read(program.sizes_file()).unwrap()).unwrap();
    assert_eq!(read(), json!({"version": 1, "messages": {"width": 1000, "height": 700, "maximized": false}}));
    let window = open();
    assert_eq!((window.window.default_size(), size(&window)), ((1000, 700), (1000, 700)));
    close(window);
    let window = open_kind("usage");
    assert_eq!(window.window.default_size(), (948, 760));
    close(window);
    let size_of = |width, height, is_maximized| WindowSize { width, height, is_maximized };
    let saved = read_window_sizes(&program.sizes_file());
    assert_eq!(saved, [("messages", size_of(1000, 700, false)), ("usage", size_of(948, 760, false))]);
    // A broken file gives the defaults; the next close writes a valid file.
    std::fs::write(program.sizes_file(), "{").unwrap();
    let window = open();
    assert_eq!(window.window.default_size(), (968, 760));
    close(window);
    let saved = read_window_sizes(&program.sizes_file());
    assert_eq!(saved, [("messages", size_of(968, 760, false))]);
    write_window_size(&program.sizes_file(), "usage", size_of(900, 600, true)).unwrap();
    let window = open_kind("usage");
    assert_eq!(window.window.default_size(), (900, 600));
    wait_until(|| window.window.is_maximized());
}

pub fn the_heap_is_trimmed_some_time_after_the_last_close() {
    let program = Program::with_board(|_| ());
    TRIMS.set(0);
    for _ in 0..2 {
        program.show_activity("messages", None, None);
        settle(&program.messages().window);
        program.messages().window.close();
        run_idle_work();
        assert!(program.has_heap_trim());
    }
    assert_eq!(TRIMS.get(), 0);
    crate::harness::advance_clock(Duration::from_secs(10));
    wait_until(|| !program.has_heap_trim());
    assert_eq!(TRIMS.get(), 1);
}

pub fn program_start_without_a_free_thread_waits_for_shutdown() {
    // The first window can start threads of GTK.
    drop(Program::with_board(|_| ()));
    let program = Program::new(|_| ());
    let shutdown = Rc::new(Cell::new(false));
    let called = shutdown.clone();
    let application = program.application.clone();
    gtk::glib::timeout_add_local_once(Duration::from_millis(150), move || {
        called.set(true);
        application.close_windows();
    });
    let run = || program.application().run_with_args(&["asb-board"]);
    if let Some(code) = crate::harness::without_new_threads(run) {
        assert!(shutdown.get());
        assert_eq!(code, gtk::glib::ExitCode::SUCCESS);
        assert!(program.engine.requests().is_empty());
    }
}
