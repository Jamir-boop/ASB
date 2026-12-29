//! The ASB tray icon.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    use asb_core::program;

    program::start_as_python();
    asb_client::logic::program_start::use_locale();
    let code = if std::env::args_os().skip(1).eq(["--probe"]) {
        program::log(&asb_tray::probe::probe());
        0
    } else {
        asb_tray::tray::run()
    };
    program::python_exit_code(code, asb_client::net::request::os_error_text).into()
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use asb_core::platform::Runtime;
    use asb_core::program;

    program::start(Runtime::Node);
    let code = asb_tray::windows::run();
    program::finish();
    code.into()
}
