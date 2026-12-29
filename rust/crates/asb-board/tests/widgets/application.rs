//! The application of the board, ported from `SwitchboardApplication` in test/asb_native_test.py and test/asb_native_logic_test.py.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use asb_board::activity::messages::MessagesWindow;
use asb_board::activity::window::{ActivityStart, ActivityWindow};
use asb_board::app::{ACTIVITY_WINDOWS, Activity, ApplicationStart, SwitchboardApplication};
use asb_board::board::window::{BoardHooks, SwitchboardWindow};
use asb_board::logic::layout_file::{WINDOW_SIZES_FILE, WindowSize, read_window_sizes, write_window_size};
use asb_board::logic::messages::threads::Thread;
use asb_board::logic::zoom::zoom_step;
use asb_board::net::events::{BoardEvent, EventTimes};
use asb_board::net::request::source_token;
use asb_board::usage::window::UsageWindow;
use gtk::{gdk, gio};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::controls::HELD_KEYS;
use crate::engine::Engine;
use crate::harness::{run_for, run_idle_work, settle, wait_until};
use crate::messages_window::Sample;
use crate::usage_window;
use crate::window::DASHBOARD;
use crate::window_scenes::{Settings, dashboard};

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
        self.activity_window(kind).is_some_and(|window| window.base().window().get_visible())
    }

    pub(crate) fn is_shown(&self) -> bool {
        self.is_kind_shown("messages")
    }

    /// The palettes that the engine got, when no request is on its way
    fn sent_palettes(&self) -> usize {
        let is_sending = self.board().state().palette.share.is_sending.get();
        if is_sending { 0 } else { self.engine.count("/api/palette") }
    }

    fn sizes_file(&self) -> std::path::PathBuf {
        self.folder.path().join(WINDOW_SIZES_FILE)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        for window in self.activity_windows() {
            window.base().window().destroy();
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
    first.window().close();
    run_idle_work();
    assert!(program.activity_window("messages").is_none());
    // Reopening makes a new window, which has the new engine; a window destroyed without a close request is forgotten too.
    program.show_activity("messages", None, None);
    let third = program.messages();
    assert!(!Rc::ptr_eq(&first, &third));
    assert_eq!(third.base(), "http://127.0.0.1:3");
    third.window().destroy();
    run_idle_work();
    assert!(third.is_closed());
    assert!(program.activity_window("messages").is_none());
}

pub fn signal_shutdown_closes_all_windows() {
    let program = Program::with_board(|_| ());
    program.show_activity("messages", None, None);
    settle(program.messages().window());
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
    settle(program.messages().window());
    let messages = program.messages();
    assert!(program.is_shown());
    application.activate_action("messages", None);
    run_idle_work();
    assert!(Rc::ptr_eq(&messages, &program.messages()));
    assert_eq!(program.activity_windows().len(), 1);
    messages.window().close();
    run_idle_work();
    assert!(!program.is_shown() && !messages.is_closed());
    application.activate_action("usage", None);
    settle(program.window_of("usage").window());
    assert!(program.is_kind_shown("usage") && !program.is_shown());
}

/// A board that gave its colors to the engine, and an open Messages window with its data. With `is_failed`, the read of another period failed, so
/// the window has no data and cannot draw its center again.
fn with_messages(is_failed: bool) -> Program {
    let program = Program::with_board(|start| start.change_activity = with_engine);
    program.show_activity("messages", None, None);
    let window = program.messages();
    let page = |name| window.stack().visible_child_name().as_deref() == Some(name);
    wait_until(|| page("data"));
    if is_failed {
        program.engine.say_with(REPORT, 500, &json!({ "error": "Read failed" }), None);
        window.set_period("7d").unwrap();
        wait_until(|| page("error"));
    }
    settle(window.window());
    settle(&program.board());
    wait_until(|| program.sent_palettes() == 1);
    program
}

pub fn a_failed_redraw_ends_the_theme_callbacks() {
    for is_failed in [true, false] {
        let program = with_messages(is_failed);
        let (board, sent) = (program.board(), Cell::new(1));
        let pages = board.pages();
        // The wanted text and mode after a callback that comes to its end
        let check = |name: &str, label: &str, mode: u32, before: (String, u32)| {
            let is_sending = board.state().palette.share.is_sending.get();
            assert_eq!(is_sending, !is_failed, "{name}");
            sent.set(sent.get() + usize::from(!is_failed));
            wait_until(|| program.sent_palettes() == sent.get());
            let shown = (pages.theme_error.label().to_string(), pages.theme_mode.selected());
            assert_eq!(shown, if is_failed { before } else { (label.into(), mode) }, "{name}");
        };
        let state = || (pages.theme_error.label().to_string(), pages.theme_mode.selected());
        let is_saved = || std::fs::read_to_string(program.folder.path().join("theme.json")).is_ok();

        pages.color_buttons[2].set_rgba(&gdk::RGBA::new(0.0, 1.0, 0.0, 1.0));
        let before = state();
        assert_eq!(before, ("Colors changed. Select Apply theme to save.".into(), 1));
        board.apply_theme();
        assert!(is_saved());
        check("apply", "Custom theme saved.", 1, before);

        let before = state();
        board.reset_theme();
        check("reset", "Reset to GNOME colors.", 0, before);

        let before = state();
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
        run_idle_work();
        check("follow", "Reset to GNOME colors.", 0, before);
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    }
}

pub fn a_failed_redraw_ends_the_zoom_and_the_text_scale() {
    let settings = gtk::Settings::default().unwrap();
    for is_failed in [true, false] {
        let program = with_messages(is_failed);
        let board = program.board();
        let geometry = &board.state().geometry;
        let saved_zoom = || {
            let text = std::fs::read(program.folder.path().join("layout.json")).ok()?;
            serde_json::from_slice::<Value>(&text).unwrap()["zoom"].as_i64()
        };
        let old_height = geometry.row_height.get();
        assert_eq!(board.set_board_zoom(100), Some(false));
        let result = board.set_board_zoom(125);
        let is_new = |height: i32| (height != old_height, height == board.default_row_height());
        assert_eq!(board.widgets().zoom_badge.label().as_deref(), Some("125%"));
        // The geometry waits for the frame after the render.
        let waits = || (geometry.idle.is_set(), geometry.zoom_frame.borrow().is_some());
        let found = (result, saved_zoom(), is_new(geometry.row_height.get()), waits());
        let wanted = if is_failed {
            (None, None, (false, false), (false, false))
        } else {
            (Some(true), Some(125), (true, true), (true, true))
        };
        assert_eq!(found, wanted);
        // The key and the wheel are used only when their zoom comes to its end.
        board.present();
        wait_until(|| board.is_active());
        let control = gdk::ModifierType::CONTROL_MASK;
        let is_key_used = board.window_key(gdk::Key::plus, control).is_stop();
        HELD_KEYS.set(control.bits());
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let is_wheel_used = board.scroll_horizontal(&wheel, 0.0, -1.0).is_stop();
        HELD_KEYS.set(0);
        let zoom = zoom_step(zoom_step(125, 1), 1);
        assert_eq!((is_key_used, is_wheel_used, board.state().board_zoom()), (!is_failed, !is_failed, zoom));
        assert_eq!(saved_zoom(), (!is_failed).then_some(zoom.into()));

        settle(&board);
        run_idle_work();
        settings.set_gtk_xft_dpi(144 * 1024);
        assert_eq!(geometry.text_scale.get(), 1.5);
        assert_eq!(geometry.idle.is_set(), !is_failed, "the text scale asks for a new layout");

        // Lines that are taller than the estimate give the cards other heights, and so other colors.
        settle(&board);
        run_idle_work();
        geometry.card_heights.set([1, 1]);
        geometry.size.set(None);
        board.check_geometry();
        assert!(geometry.card_heights.get() != [1, 1]);
        assert_eq!(geometry.size.get().is_some(), !is_failed, "the new size is only kept with a render");
        settings.set_gtk_xft_dpi(-1);
        run_idle_work();
    }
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
    assert_eq!(window.stack().visible_child_name().as_deref(), Some("data"));
    assert_eq!(thread_of_last_window().unwrap().0, Thread::Session("docs".into()));
    window.window().close();
    run_idle_work();
    // Hidden, not closed: no stream, no timers, and the thread is closed.
    assert!(!window.window().get_visible() && !window.is_closed());
    assert!(Rc::ptr_eq(&window, &program.messages()));
    assert!(program.application().windows().contains(window.window().upcast_ref()));
    assert!(!window.has_events() && !window.has_poll_timer());
    assert_eq!(thread_of_last_window(), None);
    assert!(program.has_heap_trim());
    // The menu opens the same window: live again, one read, and its last data until the reply.
    program.application().activate_action("messages", None);
    wait_until(|| count(REPORT) == 2);
    assert!(Rc::ptr_eq(&window, &program.messages()));
    assert!(program.is_shown() && window.has_events() && window.has_poll_timer());
    assert_eq!(window.stack().visible_child_name().as_deref(), Some("data"));
    assert_eq!(thread_of_last_window(), None);
    // The board close destroys a hidden window; no request runs after it.
    window.window().close();
    run_idle_work();
    program.board().close();
    run_idle_work();
    assert!(window.is_closed());
    assert!(program.activity_window("messages").is_none());
    assert!(!program.application().windows().contains(window.window().upcast_ref()));
    window.refresh();
    run_for(100);
    assert_eq!(count(REPORT), 2);
}

pub fn a_window_without_a_board_closes_for_good() {
    for kind in ["messages", "usage"] {
        let program = Program::with_board(|_| ());
        program.show_activity(kind, None, None);
        let window = program.window_of(kind);
        settle(window.window());
        program.board().close();
        run_idle_work();
        // A shown window stays when the board closes; its own close then destroys it.
        assert!(program.is_kind_shown(kind) && !window.is_closed());
        window.window().close();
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
    settle(window.window());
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
        settle(window.window());
        window
    };
    let open = || open_kind("messages");
    let close = |window: Rc<ActivityWindow>| {
        window.window().close();
        run_idle_work();
        // The next window reads the file.
        window.window().destroy();
        run_idle_work();
    };
    let size = |window: &ActivityWindow| (window.window().width(), window.window().height());
    let window = open();
    assert_eq!(window.window().default_size(), (968, 760));
    window.window().set_default_size(1000, 700);
    wait_until(|| size(&window) == (1000, 700));
    close(window);
    let read = || serde_json::from_slice::<Value>(&std::fs::read(program.sizes_file()).unwrap()).unwrap();
    assert_eq!(read(), json!({"version": 1, "messages": {"width": 1000, "height": 700, "maximized": false}}));
    let window = open();
    assert_eq!((window.window().default_size(), size(&window)), ((1000, 700), (1000, 700)));
    close(window);
    let window = open_kind("usage");
    assert_eq!(window.window().default_size(), (948, 760));
    close(window);
    let size_of = |width, height, is_maximized| WindowSize { width, height, is_maximized };
    let saved = read_window_sizes(&program.sizes_file());
    assert_eq!(saved, [("messages", size_of(1000, 700, false)), ("usage", size_of(948, 760, false))]);
    // A broken file gives the defaults; the next close writes a valid file.
    std::fs::write(program.sizes_file(), "{").unwrap();
    let window = open();
    assert_eq!(window.window().default_size(), (968, 760));
    close(window);
    let saved = read_window_sizes(&program.sizes_file());
    assert_eq!(saved, [("messages", size_of(968, 760, false))]);
    write_window_size(&program.sizes_file(), "usage", size_of(900, 600, true)).unwrap();
    let window = open_kind("usage");
    assert_eq!(window.window().default_size(), (900, 600));
    wait_until(|| window.window().is_maximized());
}

pub fn the_heap_is_trimmed_some_time_after_the_last_close() {
    let program = Program::with_board(|_| ());
    TRIMS.set(0);
    for _ in 0..2 {
        program.show_activity("messages", None, None);
        settle(program.messages().window());
        program.messages().window().close();
        run_idle_work();
        assert!(program.has_heap_trim());
    }
    assert_eq!(TRIMS.get(), 0);
    crate::harness::advance_clock(Duration::from_secs(10));
    wait_until(|| !program.has_heap_trim());
    assert_eq!(TRIMS.get(), 1);
}

pub fn the_program_has_the_two_activity_windows() {
    let kinds: Vec<_> = ACTIVITY_WINDOWS.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, ["messages", "usage"]);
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
