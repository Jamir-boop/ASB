//! The start of the tests, the main loop, and the pictures.

use std::cell::{Cell, RefCell};
use std::io::Write as _;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::process::{Command, ExitCode};
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use asb_board::activity::ActivityWindows;
use asb_board::activity::window::ActivityApp;
use asb_board::board::filters::FilterRow;
use asb_board::board::window::{BoardHooks, BoardStart, SwitchboardWindow};
use asb_board::logic::cards::times::now_ms;
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::row::Row;
use asb_board::net::request::set_source_token;
use asb_board::ui::host::Card;
use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk};
use serde_json::{Value, json};

pub type Test = (&'static str, fn());

/// The wall clock of this program in ms, or 0 for the real one
static CLOCK_MS: AtomicI64 = AtomicI64::new(0);

/// The wall clock stands still until its end. The monotonic clock of the timers goes on.
pub struct FixedClock(());

impl FixedClock {
    pub fn new(milliseconds: i64) -> Self {
        CLOCK_MS.store(milliseconds, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for FixedClock {
    fn drop(&mut self) {
        CLOCK_MS.store(0, Ordering::Relaxed);
    }
}

/// What the monotonic clock of this program is ahead, in ns
static AHEAD_NS: AtomicI64 = AtomicI64::new(0);

/// The timers that end in this time end now.
pub fn advance_clock(time: Duration) {
    AHEAD_NS.fetch_add(time.as_nanos() as i64, Ordering::Relaxed);
}

/// Takes the place of the function of the C library in this program, so that a test can set the time of `SystemTime::now` and of the
/// timers of GLib.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
unsafe extern "C" fn clock_gettime(clock: libc::clockid_t, time: *mut libc::timespec) -> libc::c_int {
    let fixed = CLOCK_MS.load(Ordering::Relaxed);
    if clock != libc::CLOCK_REALTIME || fixed == 0 {
        let result = unsafe { libc::syscall(libc::SYS_clock_gettime, clock, time) } as libc::c_int;
        if clock == libc::CLOCK_MONOTONIC && result == 0 {
            // The system wrote the time.
            let time = unsafe { &mut *time };
            let nanoseconds = time.tv_sec * 1_000_000_000 + time.tv_nsec + AHEAD_NS.load(Ordering::Relaxed);
            time.tv_sec = nanoseconds / 1_000_000_000;
            time.tv_nsec = nanoseconds % 1_000_000_000;
        }
        return result;
    }
    // The caller gives a place for the time.
    unsafe { *time = libc::timespec { tv_sec: fixed / 1000, tv_nsec: fixed % 1000 * 1_000_000 } };
    0
}

#[macro_export]
macro_rules! tests {
    ($($test:path),+ $(,)?) => { &[$((stringify!($test), $test as fn())),+] };
}

const HOME: &str = "ASB_WIDGET_TEST_HOME";

/// The folder with `assets`
pub fn program_folder() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

fn is_disposable_display() -> bool {
    let is_hidden = |name: String| (9..=13).any(|number| name == format!(":{number}"));
    cfg!(unix)
        && std::env::var("DISPLAY").is_ok_and(|name| {
            is_hidden(name) || std::env::var("ASB_TEST_DISPOSABLE_DISPLAY").is_ok_and(|yes| yes == "1")
        })
}

/// The displays for real keys and clicks. The others can show a test that must not get them.
pub fn is_input_display() -> bool {
    std::env::var("DISPLAY").is_ok_and(|name| name == ":9" || name == ":10")
}

pub fn run(without_display: &[Test], with_display: &[Test], with_input: &[Test]) -> ExitCode {
    if std::env::var_os(HOME).is_none() {
        return run_isolated();
    }
    count_warnings();
    let mut is_ok = run_all(without_display);
    if is_disposable_display() {
        start();
        is_ok &= run_all(with_display);
        if is_input_display() {
            is_ok &= run_all(with_input);
        } else {
            println!("skipped: the tests with real keys and clicks need the display :9 or :10");
        }
    } else {
        println!("skipped: the other tests need a hidden display (:9 to :13) or ASB_TEST_DISPOSABLE_DISPLAY=1");
    }
    if is_ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `ASB_WIDGET_TEST_SHARE=2/3` runs the second third of the tests, so three programs on three displays run all of them.
fn share() -> (usize, usize) {
    let Ok(text) = std::env::var("ASB_WIDGET_TEST_SHARE") else { return (1, 1) };
    let numbers = text.split_once('/').and_then(|(share, shares)| Some((share.parse().ok()?, shares.parse().ok()?)));
    numbers.filter(|(share, shares)| (1..=*shares).contains(share)).expect("ASB_WIDGET_TEST_SHARE is like 1/3")
}

/// Tests that look at a time limit or at the time of a frame. On a busy computer they can fail, so they play one more time, alone.
const NEED_TIME: [&str; 2] = [
    "cards::an_open_tag_prints_the_line_of_python_when_its_card_becomes_compact",
    "usage_parts::the_animations_have_their_time_and_their_curve",
];
const SECOND_PLAY: &str = "ASB_WIDGET_TEST_SECOND_PLAY";

fn run_all(tests: &[Test]) -> bool {
    let filter = std::env::args().skip(1).find(|argument| !argument.starts_with('-')).unwrap_or_default();
    let mut failed = 0;
    // A test that starts this program again names one test, and the child must run it.
    let (share, shares) = if filter.is_empty() { share() } else { (1, 1) };
    let chosen = tests.iter().filter(|(name, _)| name.contains(&filter)).skip(share - 1).step_by(shares);
    let chosen: Vec<_> = chosen.collect();
    for (name, test) in &chosen {
        let (begin, warnings) = (Instant::now(), WARNINGS.load(Ordering::Relaxed));
        let is_done = catch_unwind(AssertUnwindSafe(test)).is_ok();
        let warnings = WARNINGS.load(Ordering::Relaxed) - warnings;
        let mut is_ok = is_done && warnings == 0;
        if !is_ok && NEED_TIME.iter().any(|start| name.starts_with(start)) && std::env::var_os(SECOND_PLAY).is_none() {
            println!("test {name} ... the first play failed, the second one:");
            let mut second = Command::new(std::env::current_exe().unwrap());
            is_ok = second.arg(name).env(SECOND_PLAY, "1").status().unwrap().success();
        }
        failed += usize::from(!is_ok);
        let word = if is_ok { "ok" } else { "FAILED" };
        println!("test {name} ... {word} ({} ms, {warnings} warnings)", begin.elapsed().as_millis());
    }
    println!("test result: {} passed; {failed} failed", chosen.len() - failed);
    failed == 0
}

/// The settings, the theme, and the portal of the user do not reach the tests.
fn run_isolated() -> ExitCode {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(std::env::args_os().skip(1)).env(HOME, home.path()).env("HOME", home.path());
    for name in ["XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR"] {
        command.env(name, home.path());
    }
    for name in ["DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "GTK_THEME", "GTK_DEBUG", "GDK_SCALE", "GDK_DPI_SCALE"]
    {
        command.env_remove(name);
    }
    command.envs([("GTK_A11Y", "test"), ("GSK_RENDERER", "cairo"), ("GSETTINGS_BACKEND", "memory")]);
    command.envs([("ADW_DISABLE_PORTAL", "1"), ("LC_ALL", "C.UTF-8"), ("TZ", "America/New_York")]);
    if command.status().unwrap().success() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

static WARNINGS: AtomicUsize = AtomicUsize::new(0);

fn count_warnings() {
    glib::log_set_writer_func(|level, fields| {
        if matches!(level, glib::LogLevel::Error | glib::LogLevel::Critical | glib::LogLevel::Warning) {
            WARNINGS.fetch_add(1, Ordering::Relaxed);
        }
        glib::log_writer_default(level, fields)
    });
}

fn start() {
    gdk::set_allowed_backends("x11");
    adw::init().unwrap();
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    asb_board::ui::start(program_folder()).unwrap();
}

/// Runs the main loop until the condition is true.
#[track_caller]
pub fn wait_until(mut is_done: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(20);
    // The loop must also look at the condition when no event comes.
    let tick = glib::timeout_add_local(Duration::from_millis(5), || glib::ControlFlow::Continue);
    while !is_done() {
        assert!(Instant::now() < limit, "the condition did not become true");
        glib::MainContext::default().iteration(true);
    }
    tick.remove();
}

/// Runs the main loop for this time.
pub fn run_for(milliseconds: u64) {
    let end = Instant::now() + Duration::from_millis(milliseconds);
    wait_until(|| Instant::now() >= end);
}

/// The work needs a limit that only Linux has.
#[cfg(not(target_os = "linux"))]
pub fn without_new_threads<T>(_work: impl FnOnce() -> T) -> Option<T> {
    None
}

/// Runs the work while the system gives this user no new thread. `None`, and no work, when the limit does not count (for root).
#[cfg(target_os = "linux")]
pub fn without_new_threads<T>(work: impl FnOnce() -> T) -> Option<T> {
    let mut before = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    let set = |limit: &libc::rlimit| {
        // The call only reads `limit`.
        #[allow(unsafe_code)]
        let result = unsafe { libc::setrlimit(libc::RLIMIT_NPROC, limit) };
        assert_eq!(result, 0);
    };
    // The call only writes `before`.
    #[allow(unsafe_code)]
    unsafe {
        libc::getrlimit(libc::RLIMIT_NPROC, &mut before)
    };
    set(&libc::rlimit { rlim_cur: 1, ..before });
    let has_threads = std::thread::Builder::new().spawn(|| ()).is_ok();
    let result = (!has_threads).then(|| catch_unwind(AssertUnwindSafe(work)));
    set(&before);
    if has_threads {
        println!("skipped: the limit of threads does not count for this user");
    }
    result.map(|result| result.unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
}

/// Draws some frames, so all layout and idle work ends.
#[track_caller]
pub fn settle(window: &impl IsA<gtk::Widget>) {
    draw_frames(window, 6);
}

#[track_caller]
pub fn draw_frames(window: &impl IsA<gtk::Widget>, wanted: i32) {
    let frames = Rc::new(Cell::new(0));
    let count = frames.clone();
    window.add_tick_callback(move |window, _| {
        count.set(count.get() + 1);
        if count.get() >= wanted {
            return glib::ControlFlow::Break;
        }
        window.queue_draw();
        glib::ControlFlow::Continue
    });
    wait_until(|| frames.get() >= wanted);
}

/// Waits for the idle work that is there now. Slow frames that follow each other leave no time for it, so `settle` alone can end before it.
#[track_caller]
pub fn run_idle_work() {
    let has_run = Rc::new(Cell::new(false));
    let end = has_run.clone();
    glib::idle_add_local_once(move || end.set(true));
    wait_until(|| has_run.get());
}

/// The drawing of a widget as it is in its parent
pub fn node(widget: &impl IsA<gtk::Widget>) -> Option<gsk::RenderNode> {
    let snapshot = gtk::Snapshot::new();
    widget.parent().unwrap().snapshot_child(widget, &snapshot);
    snapshot.to_node()
}

thread_local! {
    // GTK does not allow the end of a renderer that is in use, so this one has no end.
    static RENDERER: ManuallyDrop<gsk::CairoRenderer> = {
        let renderer = gsk::CairoRenderer::new();
        renderer.realize_for_display(&gdk::Display::default().unwrap()).unwrap();
        ManuallyDrop::new(renderer)
    };
}

/// The PNG of a drawing at a place
pub fn png(node: Option<gsk::RenderNode>, [x, y, width, height]: [f32; 4]) -> glib::Bytes {
    let Some(node) = node else { return glib::Bytes::from_static(b"") };
    let view = graphene::Rect::new(x, y, width, height);
    RENDERER.with(|renderer| renderer.render_texture(node, Some(&view)).save_to_png_bytes())
}

/// The PNG of a widget with 10 px around its allocation
pub fn picture(widget: &impl IsA<gtk::Widget>) -> glib::Bytes {
    let place = widget.compute_bounds(&widget.parent().unwrap()).unwrap();
    let size = [widget.width() as f32 + 20.0, widget.height() as f32 + 20.0];
    png(node(widget), [place.x().floor() - 10.0, place.y().floor() - 10.0, size[0], size[1]])
}

thread_local! {
    static PROVIDER: gtk::CssProvider = {
        let provider = gtk::CssProvider::new();
        let priority = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
        gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(), &provider, priority);
        provider
    };
}

pub fn show_style() {
    use asb_board::logic::board_css::{BoardColors, BoardCss};
    let colors = ThemeColors {
        background: "#242424".into(),
        text: "#ffffff".into(),
        accent: "#3584e4".into(),
        muted: "#9a9996".into(),
        divider: "#383838".into(),
    };
    let style = BoardCss {
        colors: BoardColors::Gnome { colors: &colors, popover: &["#383838".into(), "#ffffff".into()] },
        text_scale: 1.0,
        zoom: 100,
        card_heights: [28, 42],
        pocket_bottom: 2,
        caption_px: Some(11.0),
    }
    .style();
    PROVIDER.with(|provider| provider.load_from_string(&style.css));
}

/// The next tests have a window with its own CSS.
pub fn clear_style() {
    PROVIDER.with(|provider| provider.load_from_string(""));
}

/// The accessible label or description of a widget
pub fn accessible_text(widget: &gtk::Widget, property: gtk::ffi::GtkAccessibleProperty) -> Option<String> {
    use glib::translate::{ToGlibPtr, from_glib_full};
    // A text that no widget has gives the real name back.
    #[allow(unsafe_code)]
    let name: Option<glib::GString> = unsafe {
        from_glib_full(gtk::ffi::gtk_test_accessible_check_property(
            widget.upcast_ref::<gtk::Accessible>().to_glib_none().0,
            property,
            c"\x01".as_ptr(),
        ))
    };
    name.map(String::from).filter(|name| name != "undefined")
}

pub const NOW: i64 = 1_790_000_000_000 + 125 * 60_000;

pub const TOKEN: &str = "abababababababababababababababababababababababababababababababab";

/// The Messages and Usage windows, which only write their calls
#[derive(Default)]
pub struct Activity(pub RefCell<Vec<String>>);

impl ActivityWindows for Activity {
    fn show_activity(&self, kind: &str, session: Option<&str>, title: Option<&str>) {
        let of_session = session.zip(title).map(|(session, title)| format!(" {session} {title}"));
        self.0.borrow_mut().push(format!("show {kind}{}", of_session.unwrap_or_default()));
    }

    fn set_palette(&self, colors: Option<&ThemeColors>) -> bool {
        self.0.borrow_mut().push(colors.map_or("GNOME".into(), |colors| colors.accent.clone()));
        true
    }

    fn destroy_hidden(&self) {
        self.0.borrow_mut().push("destroy hidden".into());
    }
}

thread_local! {
    static APPLICATION: adw::Application = {
        let flags = gio::ApplicationFlags::NON_UNIQUE;
        let application = adw::Application::builder().application_id("local.asb.WindowScenes").flags(flags).build();
        application.register(gio::Cancellable::NONE).unwrap();
        application
    };
}

pub fn application() -> adw::Application {
    APPLICATION.with(Clone::clone)
}

pub fn board_start(base: &str, folder: &Path) -> BoardStart {
    BoardStart {
        base: base.into(),
        theme_path: folder.join("theme.json"),
        layout_path: folder.join("layout.json"),
        dashboard: None,
        first_load: None,
        launcher: None,
        activity: Rc::new(Activity::default()),
        hooks: BoardHooks::default(),
    }
}

/// No request runs or waits.
pub fn is_idle(window: &SwitchboardWindow) -> bool {
    let state = window.state();
    let queue = &state.refresh.queue;
    let flags = [&queue.is_loading, &queue.is_queued, &state.palette.share.is_sending, &state.report.is_sending];
    let cards = &state.cards;
    let is_filling = cards.side_fill_tick.borrow().is_some()
        || cards.side_fill_frame.borrow().is_some()
        || cards.side_fill_idle.is_set();
    !is_filling && !flags.iter().any(|flag| flag.get())
}

pub fn dashboard(fields: Value) -> Value {
    let mut dashboard = json!({
        "generatedAtMs": 1_790_000_000_000_u64,
        "persistentUnread": true,
        "providers": [{ "id": "codex", "provider": "codex", "label": "Codex", "message": "" }],
        "threads": [],
        "messages": [],
        "sourcesRevision": TOKEN,
        "refreshIntervalMs": 5000,
    });
    dashboard.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    dashboard
}

pub fn account([label, app, app_name, title]: [&str; 4], waiting: i32, age_ms: f64, senders: &[&str]) -> Value {
    let oldest = (now_ms() - age_ms) as i64;
    json!({ "label": label, "app": app, "appName": app_name, "title": title, "waiting": waiting, "oldestAtMs": oldest, "from": senders })
}

pub fn custom_theme(changes: Value) -> String {
    let mut colors = json!({ "background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372" });
    colors.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    json!({ "mode": "custom", "colors": colors }).to_string()
}

/// The settings for a test
pub struct Settings(bool);

impl Settings {
    pub fn new() -> Self {
        let settings = gtk::Settings::default().unwrap();
        let had_animations = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(false);
        settings.set_gtk_cursor_blink(false);
        set_source_token(TOKEN);
        clear_style();
        Self(had_animations)
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        gtk::Settings::default().unwrap().set_gtk_enable_animations(self.0);
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        set_source_token("");
        let _ = std::env::set_current_dir("/");
    }
}

const STATES: [&str; 4] = ["working", "waiting", "idle", "blocked"];

pub fn animate(is_on: bool) {
    gtk::Settings::default().unwrap().set_gtk_enable_animations(is_on);
}

pub fn focus(window: &SwitchboardWindow) -> Option<gtk::Widget> {
    gtk::prelude::GtkWindowExt::focus(window)
}

pub fn clear_focus(window: &SwitchboardWindow) {
    gtk::prelude::GtkWindowExt::set_focus(window, gtk::Widget::NONE);
}

pub fn threads(count: usize) -> Vec<Value> {
    let thread = |index: usize| {
        let provider = ["codex", "claude-desktop-code"][index % 2];
        json!({
            "id": format!("s{index}"),
            "provider": provider,
            "title": format!("Session {index} with a title that needs a second line"),
            "state": STATES[index % 4],
            "pending": index.is_multiple_of(3),
            "drawer": index % 5 == 1,
            "archived": index % 7 == 6,
            "canOpen": index % 4 != 3,
            "updatedAtMs": 1_790_000_000_000_u64 - index as u64 * 1000,
        })
    };
    (0..count).map(thread).collect()
}

pub fn three_machines() -> Value {
    let remote = [
        ["laptop", "Laptop", "codex", "codex", "Codex", "#8296b4"],
        ["laptop", "Laptop", "claude-desktop-code", "work", "Work", "#d97757"],
        [
            "laptop",
            "Laptop",
            "claude-desktop-code",
            "home",
            "A profile with a long name",
            "#000; } window { opacity: 0; } .x {",
        ],
        ["laptop", "Laptop", "opencode", "opencode", "OpenCode", ""],
        ["studio", "Studio", "codex", "codex", "Codex", "#10a37f"],
    ];
    let mut rows = threads(8);
    rows.extend(remote.iter().enumerate().map(|(index, [machine, name, provider, source, label, color])| {
        json!({
            "id": format!("r{index}"), "provider": provider, "title": format!("Remote {index}"), "state": "idle",
            "updatedAtMs": 1_790_000_000_000_u64 - index as u64, "remote": true, "machineId": machine, "machineName": name,
            "sourceId": source, "sourceLabel": label, "sourceColor": color,
        })
    }));
    let providers = json!([
        { "id": "codex", "provider": "codex", "label": "Codex", "color": "#8296b4", "message": "" },
        { "id": "claude", "provider": "claude-desktop-code", "label": "Claude", "message": "" },
        { "id": "second", "provider": "claude-desktop-code", "label": "Second", "color": "#abcdef", "message": "" },
    ]);
    json!({ "providers": providers, "threads": rows })
}

pub fn popover(window: &SwitchboardWindow) -> gtk::Popover {
    window.state().filters.popover.borrow().clone().unwrap()
}

pub fn filter_row(window: &SwitchboardWindow, action: &str) -> Option<gtk::Widget> {
    let row = match action.split_once(':') {
        None if action == "archive" => FilterRow::Archive,
        None => FilterRow::Pending,
        Some(("state", state)) => FilterRow::State(STATES.iter().find(|known| **known == state).unwrap()),
        Some(("profile", key)) => FilterRow::Profile(key.into()),
        Some((_, app)) => FilterRow::App(app.into()),
    };
    let rows = window.state().filters.popover_rows.borrow();
    rows.iter().find(|(known, _)| *known == row).map(|(_, widget)| widget.clone())
}

pub fn chip(window: &SwitchboardWindow, key: &str) -> gtk::Button {
    let chips = window.state().filters.chip_widgets.borrow();
    chips.iter().find(|chip| chip.key == key).unwrap().button.clone()
}

pub fn within_seconds(seconds: u64, work: impl FnOnce()) {
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    let watch = std::thread::Builder::new().spawn(move || {
        if is_done.recv_timeout(Duration::from_secs(seconds)) == Err(RecvTimeoutError::Timeout) {
            // The reader of the output can be gone.
            let _ = writeln!(std::io::stdout(), "the work did not end in {seconds} s");
            std::process::abort();
        }
    });
    work();
    drop(done);
    watch.unwrap().join().unwrap();
}

pub fn pinned(ids: impl IntoIterator<Item = usize>) -> Value {
    let rows = threads(200);
    let pinned = ids.into_iter().enumerate().map(|(place, index)| {
        let mut row = rows[index].clone();
        // The board shows no blocked session.
        if row["state"] == "blocked" {
            row["state"] = json!("unknown");
        }
        row["archived"] = json!(false);
        row["drawer"] = json!(false);
        row["pinned"] = json!(true);
        row["pinIndex"] = json!(place);
        row
    });
    json!({ "threads": pinned.collect::<Vec<_>>() })
}

pub fn card(window: &SwitchboardWindow, id: &str) -> gtk::Widget {
    window.state().cards.row_cache.borrow()[id].clone()
}

pub fn context_menu(window: &SwitchboardWindow) -> Option<gtk::Popover> {
    window.state().actions.context_menu.borrow().clone()
}

pub fn close_panel(window: &SwitchboardWindow) {
    if let Some(popover) = context_menu(window) {
        popover.popdown();
    }
    // The pointer of the display leaves the panel now, and not in a later step.
    gtk::prelude::WidgetExt::display(window).sync();
    settle(window);
    run_idle_work();
    clear_focus(window);
}

pub fn show_panel(window: &SwitchboardWindow, name: &str, place: Option<(f64, f64)>) -> gtk::Popover {
    window.show_context(&window.card_for(name).unwrap(), place, None);
    context_menu(window).unwrap()
}

pub fn title_of(card: &gtk::Widget) -> String {
    use asb_board::ui::titles::{CardTitle, CompactTitle};
    let title = Card::of(card).unwrap().parts.borrow().title.clone().unwrap();
    match title.downcast::<CardTitle>() {
        Ok(title) => title.label(),
        Err(title) => title.downcast::<CompactTitle>().unwrap().label(),
    }
}

pub fn change_row(rows: &mut [Value], name: &str, fields: Value) {
    let row = rows.iter_mut().find(|row| row["id"] == name).unwrap();
    row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
}

/// Runs the test in a process of its own. `false` in that process. The timed waits of the standard library give the kernel an end on the clock of the
/// tests, so after `advance_clock` each later wait of the process is too long.
fn runs_in_own_process(name: &str) -> bool {
    const CHILD: &str = "ASB_TEST_CLOCK_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    assert!(command.arg(name).env(CHILD, "1").status().unwrap().success());
    true
}

/// The clock of the tests moves the timers of GLib.
pub fn the_clock_of_the_timers_goes_on() {
    if runs_in_own_process("the_clock_of_the_timers_goes_on") {
        return;
    }
    let has_ended = Rc::new(std::cell::Cell::new(false));
    let end = has_ended.clone();
    glib::timeout_add_local_once(Duration::from_secs(5), move || end.set(true));
    advance_clock(Duration::from_millis(4900));
    run_idle_work();
    assert!(!has_ended.get());
    advance_clock(Duration::from_millis(100));
    run_idle_work();
    assert!(has_ended.get());
}

pub const NOW_MS: i64 = 1_784_028_600_000;

pub struct NoBoard;

impl ActivityApp for NoBoard {
    fn has_open_board(&self) -> bool {
        false
    }
    fn trim_heap_later(&self) {}
    fn forget(&self, _kind: &str, _window: &adw::Window) {}
}

pub fn map_of(value: Value) -> Row {
    let Value::Object(map) = value else { panic!("not an object") };
    map
}

pub fn buttons(widget: &gtk::Widget) -> Vec<gtk::Button> {
    let (mut found, mut child) = (Vec::new(), widget.first_child());
    while let Some(widget) = child {
        if widget.get_visible() && widget.is_child_visible() {
            found.extend(widget.downcast_ref::<gtk::Button>().filter(|button| button.get_sensitive()).cloned());
            found.extend(buttons(&widget));
        }
        child = widget.next_sibling();
    }
    found
}

const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;
const MIDNIGHT: i64 = NOW_MS - 11 * HOUR - 30 * 60_000;
const PARTS: [&str; 4] = ["cacheRead", "cacheWrite", "uncached", "output"];
const APPS: [&str; 8] = ["codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode", "mystery"];
const MAKERS: [Option<&str>; 8] = [
    Some("OpenAI"),
    Some("Anthropic"),
    Some("Google"),
    Some("MiniMax"),
    Some("Z.ai & <co>"),
    Some("Other"),
    Some(""),
    None,
];
const MODELS: [&str; 7] = [
    "gpt-6.1-codex",
    "claude-opus-5-5",
    "vendor/model:free",
    "a-very-long-model-name-that-does-not-fit-its-column",
    "gemini-3.5-pro",
    "<b>model</b>",
    "x",
];
const TITLES: [&str; 8] = [
    "docs",
    "release-plan",
    "a very long session title that no column can hold in one line",
    "emoji \u{1f600} title",
    "<b>markup</b> & more",
    "",
    "two  spaces",
    "日本語のセッション",
];

/// The numbers of the generator
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = (self.0 * 1_103_515_245 + 12_345) % (1 << 31);
        (self.0 >> 8) % limit
    }
}

fn reply_starts(reply: &Value, period: &str) -> (Value, Vec<i64>) {
    let (unit, count, size) = match period {
        "all" => return (reply["unit"].clone(), serde_json::from_value(reply["startsMs"].clone()).unwrap()),
        "24h" => {
            let last = NOW_MS - NOW_MS % HOUR;
            return (json!("hour"), (0..24).map(|index| last - (23 - index) * HOUR).collect());
        }
        "7d" => ("day", 7, DAY),
        "30d" => ("day", 30, DAY),
        _ => ("week", 13, 7 * DAY),
    };
    (json!(unit), (0..count).map(|index| MIDNIGHT - (count - 1 - index) * size).collect())
}

/// The tokens and the cost of a record or a session
fn make_amount(numbers: &mut Numbers, model: u64, is_priced: bool, size: u64) -> (Value, Value) {
    let tokens = PARTS.map(|_| {
        let digits = numbers.below(size);
        numbers.below(10_u64.pow(digits as u32))
    });
    let row = |values: [Value; 4]| Row::from_iter(PARTS.map(String::from).into_iter().zip(values));
    let token_row = Value::Object(row(tokens.map(Value::from)));
    if !is_priced {
        return (token_row, if model % 13 == 5 { json!({}) } else { Value::Null });
    }
    let rate = model % 7 + 1;
    let savings = (tokens[0] * 3) as f64 / 1_000_000.0;
    let mut cost;
    if model % 11 == 1 {
        let costs = tokens.map(|count| count * rate);
        cost = row(costs.map(Value::from));
        cost.insert("total".into(), json!(costs.iter().sum::<u64>()));
    } else {
        let costs = tokens.map(|count| (count * rate) as f64 / 100_000.0);
        cost = row(costs.map(Value::from));
        cost.insert("total".into(), json!(costs[0] + costs[1] + costs[2] + costs[3]));
    }
    cost.insert("savings".into(), json!(savings));
    (token_row, Value::Object(cost))
}

/// The reply of the made-up engine
pub fn make_reply(reply: &Value, period: &str, later: i64) -> Row {
    let count = |key: &str| reply[key].as_u64().unwrap();
    let (unit, starts) = reply_starts(reply, period);
    let mut ids: Vec<&str> =
        reply["machines"].as_array().unwrap().iter().map(|machine| machine["machineId"].as_str().unwrap()).collect();
    ids.push("ffffffffffffffff");
    let mut numbers = Numbers(count("seed"));
    let keep = match period {
        "24h" => 30,
        "7d" => 60,
        "30d" => 80,
        "90d" => 95,
        _ => 100,
    };
    let is_priced = |model: u64| (model * 37 + count("seed")) % 100 < count("priced");
    let (mut records, mut sessions) = (Vec::new(), Vec::new());
    for index in 0..count("records") {
        let model = if index < count("models") { index } else { numbers.below(count("models")) };
        let machine = ids[numbers.below(ids.len() as u64) as usize];
        let bucket = numbers.below(1 << 20) % (starts.len() as u64 + 1);
        let app = APPS[numbers.below(count("apps")) as usize];
        let maker = MAKERS[numbers.below(8) as usize];
        let (tokens, cost) = make_amount(&mut numbers, model, is_priced(model), count("size"));
        if numbers.below(100) < keep {
            let name = format!("{}-{model}", MODELS[(model % 7) as usize]);
            records.push(json!({
                "machineId": machine, "bucket": bucket, "app": app, "model": name, "maker": maker, "tokens": tokens, "cost": cost,
            }));
        }
    }
    if reply["hasBadRecord"] == true
        && let Some(record) = records.last_mut()
    {
        record["tokens"]["output"] = Value::Null;
    }
    for index in 0..count("sessions") {
        let model = numbers.below(50);
        let machine = ids[numbers.below(ids.len() as u64) as usize];
        let app = APPS[numbers.below(8) as usize];
        let (tokens, cost) = make_amount(&mut numbers, model, is_priced(model), count("size"));
        let end = if index % 5 == 0 { String::new() } else { format!(" {index}") };
        let title = format!("{}{end}", TITLES[numbers.below(8) as usize]);
        let total = cost.get("total").cloned().unwrap_or_default();
        let mut row = json!({
            "id": format!("s{index}"), "machineId": machine, "app": app, "title": title, "tokens": tokens, "cost": total,
        });
        if total.is_null() {
            row["unpriced"] = json!(true);
        }
        if numbers.below(100) < keep {
            sessions.push(row);
        }
    }
    let of_machine = |id: &str| sessions.iter().filter(|row| row["machineId"] == id).count() as u64;
    let counts = ids.iter().map(|id| (String::from(*id), json!(of_machine(id) + count("moreSessions"))));
    let counts = Value::Object(counts.collect());
    let mut data = json!({
        "period": period, "nowMs": reply["nowMs"].as_i64().unwrap() + later, "buckets": {"unit": unit, "startsMs": starts},
        "machines": reply["machines"], "records": records, "sessions": {"rows": sessions, "counts": counts}, "scan": reply["scan"],
        "prices": reply["prices"],
    });
    if period == "all" {
        data["buckets"]["firstMs"] = reply["firstMs"].clone();
    }
    if reply["hasUntied"] == true {
        data["sessions"]["none"] = json!({ids[0]: {"tokens": {"cacheRead": 5, "output": 7}}});
    }
    let mut data = map_of(data);
    if count("sessions") == 0 {
        data.remove("sessions");
    }
    data
}

pub mod preferences;
pub mod table;
