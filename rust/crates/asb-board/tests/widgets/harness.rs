//! The start of the tests, the main loop, and the pictures.

use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::process::{Command, ExitCode};
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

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

/// The monotonic clock of this program while it stands still, or 0
static STILL_NS: AtomicI64 = AtomicI64::new(0);

/// The time in µs that each turn of the main loop with work takes for the timers, so a slow PC gives the same. 0 for the real time.
static WORK_US: AtomicU64 = AtomicU64::new(0);

pub fn set_work_time(time: Duration) {
    WORK_US.store(time.as_micros() as u64, Ordering::Relaxed);
}

/// The timers that end in this time end now.
pub fn advance_clock(time: Duration) {
    AHEAD_NS.fetch_add(time.as_nanos() as i64, Ordering::Relaxed);
}

/// Not before the exact time: the clock must never go back.
fn monotonic_ns() -> i64 {
    (glib::monotonic_time() + 1) * 1000
}

/// The monotonic clock stands still during the work, which must not wait for a timer.
pub fn with_still_clock<T>(work: impl FnOnce() -> T) -> T {
    let start = monotonic_ns();
    STILL_NS.store(start, Ordering::Relaxed);
    let result = work();
    STILL_NS.store(0, Ordering::Relaxed);
    AHEAD_NS.fetch_sub(monotonic_ns() - start, Ordering::Relaxed);
    result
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
            let nanoseconds = match STILL_NS.load(Ordering::Relaxed) {
                0 => time.tv_sec * 1_000_000_000 + time.tv_nsec + AHEAD_NS.load(Ordering::Relaxed),
                still => still,
            };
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
const NEED_TIME: [&str; 8] = [
    "window_scenes::the_engine_events_are_equal",
    "card_scenes::the_tooltips_of_the_cards_are_equal",
    "card_scenes::the_columns_that_fill_after_a_render_are_equal",
    "cards::an_open_tag_prints_the_line_of_python_when_its_card_becomes_compact",
    "usage_parts::the_animations_have_their_time_and_their_curve",
    "panel_scenes::",
    "chat_parts::the_strip_the_status_bar_and_the_layouts_are_equal",
    "chat_programs::the_programs_of_the_pane_are_equal",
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
        let work_time = WORK_US.load(Ordering::Relaxed);
        if work_time > 0 {
            if with_still_clock(|| glib::MainContext::default().iteration(false)) {
                advance_clock(Duration::from_micros(work_time));
            } else {
                // The threads of the requests need real time, and the next frame needs time of the clock.
                std::thread::sleep(Duration::from_micros(200));
                advance_clock(Duration::from_millis(1));
            }
        } else {
            glib::MainContext::default().iteration(true);
        }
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
