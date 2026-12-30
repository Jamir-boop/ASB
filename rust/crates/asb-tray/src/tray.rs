//! The icon on the session bus.

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use asb_client::logic::py;
use asb_client::net::request::{Method, open_json};
use asb_core::{process, program};
use gio::prelude::*;
use gio::{Cancellable, DBusCallFlags, DBusConnection, DBusMethodInvocation, DBusNodeInfo};
use glib::translate::ToGlibPtr;
use glib::variant::ObjectPath;
use glib::{Closure, ControlFlow, SpawnFlags, Variant};
use serde_json::{Value, json};

use crate::menu::{Action, Item, layout_reply, menu_action, menu_items, properties};
use crate::settings::{Env, Settings, env_value, launch_argv, launch_env};

pub const BUS: &str = "org.freedesktop.DBus";
pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
/// The ASB top-bar extension owns this name while it runs.
pub const PANEL_NAME: &str = "local.asb.AgentSwitchBoard.Panel";

const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const INTERFACES: [(&str, &str); 2] =
    [(ITEM_PATH, include_str!("status-notifier-item.xml")), (MENU_PATH, include_str!("dbusmenu.xml"))];

const RUNS: &str = "Running.";

pub fn tooltip_text(phone: &Value) -> &'static str {
    if phone.get("running") == Some(&Value::Bool(true)) { "Running. Phone access on." } else { RUNS }
}

/// The kernel sends SIGTERM to the tray when the thread that started it ends.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn set_parent_death_signal() -> bool {
    // No used crate has this call. It takes only numbers.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0) == 0 }
}

#[cfg(not(target_os = "linux"))]
fn set_parent_death_signal() -> bool {
    false
}

#[cfg(all(test, not(target_os = "linux")))]
#[test]
fn set_parent_death_signal_returns_false_off_linux() {
    assert!(!set_parent_death_signal());
}

/// SIGTERM ends the main loop, one time: as in 1.26.0, a second one ends the process.
#[allow(unsafe_code)]
fn quit_on_sigterm(main_loop: &glib::MainLoop) {
    use glib::ffi::{GFALSE, GSourceFunc, gboolean, gpointer};
    use glib::translate::IntoGlibPtr;

    unsafe extern "C" {
        // `glib-sys` has this function only for its own Unix crate. GLib is already linked.
        fn g_unix_signal_add(signal: libc::c_int, handler: GSourceFunc, data: gpointer) -> libc::c_uint;
    }
    unsafe extern "C" fn quit(main_loop: gpointer) -> gboolean {
        unsafe { glib::ffi::g_main_loop_quit(main_loop.cast()) };
        GFALSE
    }
    // The source gets a reference of its own, which lives until the end of the program.
    let main_loop: *mut glib::ffi::GMainLoop = main_loop.clone().into_glib_ptr();
    unsafe { g_unix_signal_add(libc::SIGTERM, Some(quit), main_loop.cast()) };
}

/// The last line of the traceback of a `GLib.Error` that 1.26.0 does not catch
fn uncaught_text(error: &glib::Error) -> String {
    let code = error.code();
    format!("gi.repository.GLib.GError: {}: {} ({code})", error.domain().as_str(), error.message())
}

/// The work of a watched name, which needs no argument.
fn own_closure(work: impl Fn() + 'static) -> Closure {
    Closure::new_local(move |_| {
        work();
        None
    })
}

struct Tray {
    connection: DBusConnection,
    settings: Settings,
    env: Env,
    main_loop: glib::MainLoop,
    bus_name: String,
    icon_theme_path: String,
    has_board: bool,
    items: &'static [Item],
    tooltip: Mutex<&'static str>,
    /// The host of the icons hides a passive item.
    is_passive: AtomicBool,
    is_registered: AtomicBool,
}

/// Runs the tray until its end, and gives the exit code.
pub fn run() -> u8 {
    let env: Env = std::env::vars_os().collect();
    let Some(settings) = Settings::of_env(&env) else {
        program::log_error(
            "ASB tray needs valid ASB_ENGINE_PID, ASB_ENGINE_URL, ASB_SOURCE_TOKEN, and ASB_LAUNCHER values.",
        );
        return 2;
    };
    let connection = match gio::bus_get_sync(gio::BusType::Session, Cancellable::NONE) {
        Ok(connection) => connection,
        Err(error) => {
            program::log_error(&format!("ASB tray cannot connect to the session bus: {}", error.message()));
            return 1;
        }
    };
    let has_board = env_value(&env, "ASB_BOARD") != "0";
    let icons = program::package_root().unwrap_or(Path::new("/")).join("assets").join("icons");
    let tray = Arc::new(Tray {
        connection,
        settings,
        env,
        main_loop: glib::MainLoop::new(None, false),
        bus_name: format!("{ITEM}-{}-1", std::process::id()),
        icon_theme_path: icons.to_string_lossy().into_owned(),
        has_board,
        items: menu_items(has_board),
        tooltip: Mutex::new(RUNS),
        is_passive: AtomicBool::new(false),
        is_registered: AtomicBool::new(false),
    });
    tray.run().unwrap_or_else(|error| {
        program::log_error(&uncaught_text(&error));
        1
    })
}

impl Tray {
    fn run(self: Arc<Self>) -> Result<u8, glib::Error> {
        // The flag 4: do not wait in the queue of the name.
        let reply = self.connection.call_sync(
            Some(BUS),
            "/org/freedesktop/DBus",
            BUS,
            "RequestName",
            Some(&(self.bus_name.as_str(), 4u32).to_variant()),
            None,
            DBusCallFlags::NONE,
            -1,
            Cancellable::NONE,
        )?;
        if reply.get::<(u32,)>() != Some((1,)) {
            program::log_error(&format!("ASB tray cannot own {}.", self.bus_name));
            return Ok(1);
        }
        for (path, xml) in INTERFACES {
            self.register_object(path, xml)?;
        }
        self.watch_names();
        let tray = self.clone();
        glib::timeout_add_seconds(60, move || tray.give_up());
        let tray = self.clone();
        glib::timeout_add_seconds(30, move || {
            tray.refresh_tooltip();
            ControlFlow::Continue
        });
        // Only the engine as the parent makes its SIGTERM on exit sure; an engine that ended before prctl leaves another parent.
        let has_death_signal = set_parent_death_signal();
        if !has_death_signal || u64::from(process::parent_pid()) != self.settings.engine_pid {
            let tray = self.clone();
            glib::timeout_add_seconds(5, move || {
                if tray.is_engine_gone() {
                    tray.main_loop.quit();
                }
                ControlFlow::Continue
            });
        }
        quit_on_sigterm(&self.main_loop);
        self.refresh_tooltip();
        if i32::try_from(self.settings.engine_pid).is_err() {
            program::log_error("OverflowError: signed integer is greater than maximum");
            return Ok(1);
        }
        // GLib forgets a quit that comes before run, so an engine that is gone already ends the tray here.
        if !self.is_engine_gone() {
            self.main_loop.run();
        }
        Ok(0)
    }

    fn register_object(self: &Arc<Self>, path: &str, xml: &str) -> Result<(), glib::Error> {
        let node = DBusNodeInfo::for_xml(xml)?;
        for interface in node.interfaces() {
            let (caller, reader) = (self.clone(), self.clone());
            self.connection
                .register_object(path, interface)
                .method_call(move |_, _, _, _, method, arguments, invocation| {
                    caller.method_call(method, &arguments, invocation);
                })
                .property(move |_, _, path, _, name| reader.property(path, name))
                .build()?;
        }
        Ok(())
    }

    fn watch_names(self: &Arc<Self>) {
        let tray = self.clone();
        self.watch_name(WATCHER, own_closure(move || tray.register_item()), None);
        let (shown, gone) = (self.clone(), self.clone());
        let gone = own_closure(move || gone.show_status(false));
        self.watch_name(PANEL_NAME, own_closure(move || shown.show_status(true)), Some(gone));
    }

    /// Not `gio::bus_watch_name_on_connection`: it panics when the bus ends, because GLib then gives the closure `gone` no connection.
    #[allow(unsafe_code)]
    fn watch_name(&self, name: &str, appeared: Closure, gone: Option<Closure>) {
        // The three objects and the text live during the call, and GLib takes its own references and its own copy.
        unsafe {
            gio::ffi::g_bus_watch_name_on_connection_with_closures(
                self.connection.to_glib_none().0,
                name.to_glib_none().0,
                gio::ffi::G_BUS_NAME_WATCHER_FLAGS_NONE,
                appeared.to_glib_none().0,
                gone.to_glib_none().0,
            )
        };
    }

    fn register_item(self: &Arc<Self>) {
        let tray = self.clone();
        self.connection.call(
            Some(WATCHER),
            "/StatusNotifierWatcher",
            WATCHER,
            "RegisterStatusNotifierItem",
            Some(&(self.bus_name.as_str(),).to_variant()),
            None,
            DBusCallFlags::NONE,
            -1,
            Cancellable::NONE,
            move |reply| match reply {
                Ok(_) => tray.is_registered.store(true, Ordering::Relaxed),
                Err(error) => {
                    program::log_error(&format!("ASB tray cannot register its icon: {}", error.message()));
                }
            },
        );
    }

    /// Without a tray host after 60 s (for example stock GNOME), the engine runs without an icon.
    fn give_up(&self) -> ControlFlow {
        if !self.is_registered.load(Ordering::Relaxed) {
            self.main_loop.quit();
        }
        ControlFlow::Break
    }

    fn is_engine_gone(&self) -> bool {
        u32::try_from(self.settings.engine_pid).is_ok_and(|pid| process::pid_error(pid).as_deref() == Some("ESRCH"))
    }

    fn request(&self, method: Method, route: &str, seconds: u64, body: &Value) -> Result<Value, String> {
        let is_post = method == Method::POST;
        let mut headers = vec![("x-asb-source-token", self.settings.token.as_str()), ("accept", "application/json")];
        if is_post {
            headers.extend([("origin", self.settings.url.as_str()), ("content-type", "application/json")]);
        }
        let body = is_post.then(|| py::json_dumps(body).into_bytes());
        let url = format!("{}{route}", self.settings.url);
        open_json(&url, method, &headers, body, Duration::from_secs(seconds))
    }

    fn in_background(self: &Arc<Self>, work: impl FnOnce(Arc<Self>) + Send + 'static) {
        let tray = self.clone();
        if thread::Builder::new().spawn(move || work(tray)).is_err() {
            program::log_error("RuntimeError: can't start new thread");
        }
    }

    fn run_action(self: &Arc<Self>, action: Option<Action>) {
        match action {
            Some(Action::Show(kind)) => self.show_window(kind),
            Some(Action::Quit) => self.quit_engine(),
            None => {}
        }
    }

    /// An open board shows the window itself; without one, a new board opens with it.
    fn show_window(self: &Arc<Self>, kind: &'static str) {
        self.in_background(move |tray| {
            let reply = tray.request(Method::POST, "/api/engine/show-window", 5, &json!({ "window": kind }));
            if !reply.is_ok_and(|reply| reply.get("shown") == Some(&Value::Bool(true))) {
                glib::idle_add_once(move || tray.open_asb(Some(kind).filter(|kind| *kind != "board")));
            }
        });
    }

    /// GLib does here what 1.26.0 does with it: the search in `PATH`, no file above stderr, no process that waits for its end, and the text of an error. No
    /// other program of the tray runs, so none can hold an output of another one open.
    fn open_asb(&self, kind: Option<&str>) {
        let env = launch_env(&self.env, kind)
            .into_iter()
            .map(|(name, value)| [name, value].join(OsString::from("=").as_os_str()));
        let env: Vec<OsString> = env.collect();
        let env: Vec<&Path> = env.iter().map(Path::new).collect();
        let flags = SpawnFlags::SEARCH_PATH | SpawnFlags::STDOUT_TO_DEV_NULL | SpawnFlags::STDERR_TO_DEV_NULL;
        let argv = launch_argv(&self.settings.launcher, &self.env);
        if let Err(error) = glib::spawn_async(None::<&Path>, &argv, &env, flags, None) {
            program::log_error(&format!("ASB tray cannot open ASB: {}", error.message()));
        }
    }

    fn quit_engine(self: &Arc<Self>) {
        self.in_background(|tray| match tray.request(Method::POST, "/api/engine/stop", 5, &json!({})) {
            Ok(_) => {
                glib::idle_add_once(move || tray.main_loop.quit());
            }
            Err(error) => program::log_error(&format!("ASB tray cannot stop ASB: {error}")),
        });
    }

    fn refresh_tooltip(self: &Arc<Self>) {
        // A passive item is hidden; the change to active reads the tooltip again.
        if self.is_passive.load(Ordering::Relaxed) {
            return;
        }
        self.in_background(|tray| {
            let text =
                tray.request(Method::GET, "/api/phone", 2, &Value::Null).map_or(RUNS, |phone| tooltip_text(&phone));
            glib::idle_add_once(move || tray.show_tooltip(text));
        });
    }

    fn show_tooltip(&self, text: &'static str) {
        let old = std::mem::replace(&mut *self.tooltip.lock().unwrap_or_else(PoisonError::into_inner), text);
        if text != old {
            self.emit("NewToolTip", None);
        }
    }

    fn show_status(self: &Arc<Self>, is_passive: bool) {
        if self.is_passive.swap(is_passive, Ordering::Relaxed) != is_passive {
            // As in 1.26.0, the error of a closed connection ends this work.
            if self.emit("NewStatus", Some(&(self.status(),).to_variant())) {
                self.refresh_tooltip();
            }
        }
    }

    fn status(&self) -> &'static str {
        if self.is_passive.load(Ordering::Relaxed) { "Passive" } else { "Active" }
    }

    /// False after an error
    fn emit(&self, signal: &str, parameters: Option<&Variant>) -> bool {
        let result = self.connection.emit_signal(None, ITEM_PATH, ITEM, signal, parameters);
        if let Err(error) = &result {
            program::log_error(&uncaught_text(error));
        }
        result.is_ok()
    }

    /// GDBus asks only for the names of the interfaces.
    fn property(&self, path: &str, name: &str) -> Variant {
        match (path, name) {
            (MENU_PATH, "Version") => 3u32.to_variant(),
            (MENU_PATH, "TextDirection") => "ltr".to_variant(),
            (MENU_PATH, "Status") => "normal".to_variant(),
            (MENU_PATH, _) => Vec::<String>::new().to_variant(),
            (_, "Category") => "ApplicationStatus".to_variant(),
            (_, "Id") => "asb".to_variant(),
            (_, "Title") => "ASB".to_variant(),
            (_, "Status") => self.status().to_variant(),
            (_, "IconName") => "local.asb.AgentSwitchBoard".to_variant(),
            (_, "IconThemePath") => self.icon_theme_path.to_variant(),
            (_, "ToolTip") => {
                let tooltip = *self.tooltip.lock().unwrap_or_else(PoisonError::into_inner);
                ("", Vec::<(i32, i32, Vec<u8>)>::new(), "ASB", tooltip).to_variant()
            }
            (_, "Menu") => ObjectPath::try_from(MENU_PATH.to_owned()).map_or(().to_variant(), |path| path.to_variant()),
            // `ItemIsMenu`
            _ => false.to_variant(),
        }
    }

    /// GDBus calls only the methods of the interfaces, with arguments of their types.
    fn method_call(self: &Arc<Self>, method: &str, arguments: &Variant, invocation: DBusMethodInvocation) {
        let reply = match method {
            "Activate" => {
                if self.has_board {
                    self.show_window("board");
                }
                None
            }
            "GetLayout" => Some(layout_reply(self.items)),
            "GetGroupProperties" => {
                let ids: Vec<i32> = arguments.child_get(0);
                let ids = if ids.is_empty() { self.items.iter().map(|item| item.0).collect() } else { ids };
                let items = ids.iter().filter_map(|id| self.items.iter().find(|item| item.0 == *id));
                Some((items.map(|item| (item.0, properties(item))).collect::<Vec<_>>(),).to_variant())
            }
            "GetProperty" => {
                let (id, name): (i32, String) = (arguments.child_get(0), arguments.child_get(1));
                let Some((_, _, value)) = self.items.iter().find(|item| item.0 == id && item.1 == name) else {
                    return invocation.return_dbus_error("com.canonical.dbusmenu.Error", "Unknown menu property.");
                };
                Some((value.to_variant(),).to_variant())
            }
            "Event" => {
                self.run_action(menu_action(arguments.child_get(0), &arguments.child_get::<String>(1), self.has_board));
                None
            }
            "EventGroup" => {
                for event in arguments.child_value(0).iter() {
                    self.run_action(menu_action(event.child_get(0), &event.child_get::<String>(1), self.has_board));
                }
                Some((Vec::<i32>::new(),).to_variant())
            }
            "AboutToShow" => Some((false,).to_variant()),
            "AboutToShowGroup" => Some((Vec::<i32>::new(), Vec::<i32>::new()).to_variant()),
            // `ContextMenu`, `SecondaryActivate`, `Scroll`
            _ => None,
        };
        invocation.return_value(reply.as_ref());
    }
}
