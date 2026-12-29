//! The start of the ASB board. Its order is the one of `scripts/asb-board.py` and of `main` in `scripts/asb-native.py`.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use adw::prelude::*;
use asb_board::app::{ApplicationStart, SwitchboardApplication};
use asb_board::board::window::{BoardHooks, Launcher};
use asb_board::logic::cards::address::local_base_url;
use asb_board::logic::layout_file::{LAYOUT_FILE, THEME_FILE, config_dir};
use asb_board::logic::program_start::{limits_malloc_arenas, renderer_variables};
use asb_board::net::cli::follow_engine;
use asb_board::net::launcher::{FOLLOW_WAIT, LauncherHooks, LauncherStart};
use asb_board::net::request::{Method, Request, os_error_text, set_source_token};
use asb_board::ui;
use asb_core::platform::{Platform, home_dir};
use asb_core::program;

static PROGRAM_START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn main() -> ExitCode {
    LazyLock::force(&PROGRAM_START);
    program::start_as_python();
    let code = run().unwrap_or_else(|error| {
        program::log_error(&error);
        1
    });
    program::python_exit_code(code, os_error_text).into()
}

/// The exit code, or the line of the error that ends the board.
fn run() -> Result<u8, String> {
    let open_window = change_environment();
    let home = std::env::var_os("HOME").filter(|_| cfg!(unix)).or_else(|| home_dir().ok().map(Into::into));
    let home = home.ok_or("RuntimeError: Could not determine home directory.")?;
    let folder = config_dir(|name| std::env::var_os(name), Platform::CURRENT, home.as_ref());
    // The wait for the engine and the first request run during the start of GTK, which takes most of the time on Windows.
    let arguments: Vec<_> =
        std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned()).collect();
    let launcher = (arguments == ["-"]).then(start_launcher).transpose()?;
    let has_display = gtk::init().is_ok();
    ui::start(program::package_root().map_err(|error| error.to_string())?)?;
    let base = match &launcher {
        Some(launcher) => launcher.address()?,
        None => local_base_url(if let [address] = &arguments[..] { address } else { "" })?,
    };
    gtk::glib::set_application_name("ASB · Agent Switch Board");
    if !has_display {
        // The error of the first window in 1.26.0. The application then ends without one.
        let text = "Gtk couldn't be initialized. Use Gtk.init_check() if you want to handle this case.";
        program::log_error(&format!("RuntimeError: {text}"));
        return Ok(0);
    }
    let application = SwitchboardApplication::new(ApplicationStart {
        launcher,
        open_window,
        board_hooks: || BoardHooks { program_start: *PROGRAM_START, ..BoardHooks::default() },
        ..ApplicationStart::new(base, folder.join(THEME_FILE), folder.join(LAYOUT_FILE))
    });
    #[cfg(unix)]
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let application = application.clone();
        ui::on_unix_signal(signal, move || {
            application.close_windows();
            gtk::glib::ControlFlow::Break
        });
    }
    // GTK gets only the name of the program.
    let name: Vec<String> = std::env::args_os().take(1).map(|name| name.to_string_lossy().into_owned()).collect();
    Ok(application.application().run_with_args(&name).get())
}

/// Each change of the environment, before the first thread. It gives the value of `ASB_OPEN_WINDOW`, which no started program gets.
#[allow(unsafe_code)]
fn change_environment() -> String {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            // `libc` does not have it for each system.
            fn tzset();
        }
        // The board keeps the time zone of its start. Only one call: a second one changes a rule with no dates (`CET-1CEST`) by hours in glibc.
        unsafe { tzset() };
        asb_board::logic::program_start::use_locale();
    }
    let open_window = std::env::var_os("ASB_OPEN_WINDOW").unwrap_or_default().to_string_lossy().into_owned();
    let env = |name: &str| std::env::var_os(name);
    let has_nvidia = || std::path::Path::new("/proc/driver/nvidia/version").exists();
    // Only this thread runs.
    unsafe {
        std::env::remove_var("ASB_OPEN_WINDOW");
        for (name, value) in renderer_variables(env, Platform::CURRENT, has_nvidia) {
            std::env::set_var(name, value);
        }
    }
    #[cfg(windows)]
    ui::start_on_windows();
    if limits_malloc_arenas(env, Platform::CURRENT) {
        // No used crate has this call. It only changes a setting of the C library; the one of musl has none.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, 2)
        };
    }
    open_window
}

/// The launcher starts the board before the engine is ready, and writes the address of the engine to stdin later.
fn start_launcher() -> Result<Launcher, String> {
    let hooks = LauncherHooks {
        set_token: Box::new(set_source_token),
        fetch: Box::new(|base, route| {
            let mut tag = None;
            let reply = Request::new(base, route, Method::GET).send(Some(&mut tag));
            reply.map(|reply| (reply, tag)).map_err(|error| error.text)
        }),
        follow: Box::new(|program, request| follow_engine(&[program.to_owned()], request)),
        follow_wait: FOLLOW_WAIT,
    };
    LauncherStart::from_stdin(hooks).map(Arc::new).map_err(|error| error.to_string())
}
