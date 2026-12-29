//! The board as a program, ported from `BoardProcessCheck` in test/asb_native_test.py. It gets its own home and no session bus.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gtk::gdk;
use gtk::prelude::*;
use serde_json::json;

use crate::engine::Engine;
use crate::harness::{run_for, wait_until};
use crate::window_scenes::custom_theme;

/// The board in the folders of an installed package
fn program(package: &Path) -> PathBuf {
    let program = package.join("bin/asb-board");
    fs::create_dir_all(package.join("bin")).unwrap();
    // The copy of a temporary folder can be in memory.
    fs::hard_link(env!("CARGO_BIN_EXE_asb-board"), &program).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(crate::harness::program_folder().join("assets"), package.join("assets")).unwrap();
    program
}

/// `asb-board -` with its own home and no session bus
fn command(package: &Path, home: &Path) -> Command {
    command_with(&["-"], package, home)
}

fn command_with(arguments: &[&str], package: &Path, home: &Path) -> Command {
    let mut command = Command::new(program(package));
    command.args(arguments).env_clear().envs([("PATH", "/usr/bin:/bin"), ("LANG", "C.UTF-8")]);
    command.envs([("GTK_A11Y", "none"), ("GSETTINGS_BACKEND", "memory")]);
    command.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent").env("HOME", home).env("XDG_RUNTIME_DIR", home);
    for name in ["DISPLAY", "XAUTHORITY", "FONTCONFIG_FILE"] {
        command.envs(std::env::var_os(name).map(|value| (name, value)));
    }
    for name in ["CACHE", "CONFIG", "STATE", "DATA"] {
        command.env(format!("XDG_{name}_HOME"), home.join(name));
    }
    command
}

/// A board with a wrong address ends with the line `expected`. With an empty one, it gets the address of an engine, and `signal` ends it.
fn board(address: Option<&str>, expected: &str, signal: &str) {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let engine = Engine::new();
    engine.say("/api/dashboard", &json!({"threads":[],"sources":[],"messages":[],"refreshIntervalMs":30000}));
    engine.set_stream("");
    let snapshot = root.join("board.png");
    let token = "ab".repeat(32);
    let package = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut cmd = command(package.path(), root);
    cmd.env("ASB_SNAPSHOT", &snapshot);
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let valid = expected.is_empty();
    if valid {
        run_for(1500);
        assert!(child.try_wait().unwrap().is_none() && engine.requests().is_empty() && !snapshot.exists());
    }
    let mut input = child.stdin.take().unwrap();
    if let Some(url) = address {
        let url = if valid { &engine.base } else { url };
        writeln!(input, "{}", json!({"url":url,"token":token})).unwrap();
    }
    drop(input);
    if valid {
        wait_until(|| {
            child.try_wait().unwrap().is_some()
                || (fs::metadata(&snapshot).is_ok_and(|m| m.len() > 0) && engine.count("/api/palette") > 0)
        });
        assert!(Command::new("kill").args([signal, &child.id().to_string()]).status().unwrap().success());
    }
    wait_until(|| child.try_wait().unwrap().is_some());
    let result = child.wait_with_output().unwrap();
    let out = String::from_utf8(result.stdout).unwrap();
    let err = String::from_utf8(result.stderr).unwrap();
    assert!(!out.contains(&token) && !err.contains(&token));
    assert_eq!(result.status.code(), Some(i32::from(!valid)), "{err}");
    if valid {
        assert!(
            out.contains("Saved the native ASB window image.") && !err.contains("Cannot save the native GTK image"),
            "{err}"
        );
        assert_eq!(engine.count("/api/dashboard"), 1);
        assert!(
            engine
                .requests()
                .iter()
                .any(|line| line.starts_with("GET /api/dashboard?stale=1 ") && !line.contains(&token))
        );
        assert!(engine.requests().iter().any(
            |line| line.starts_with("POST /api/palette ") && line.contains(&format!("x-asb-source-token={token}"))
        ));
    } else {
        assert_eq!(err.trim(), expected);
        assert!(engine.requests().is_empty());
    }
}

pub fn the_board_gets_its_address_on_stdin_and_asks_for_the_first_dashboard_once() {
    board(Some(""), "", "-TERM");
}

pub fn the_board_ends_with_exit_code_1_and_a_message_when_the_launcher_sends_no_address() {
    board(None, "ASB did not get the engine address from its launcher.", "");
}

pub fn the_board_ends_with_exit_code_1_when_the_line_is_not_a_local_address() {
    board(Some("http://example.com:4629"), "Use the local ASB address: http://127.0.0.1:<port>.", "");
}

/// The two halves of `test_the_address_reading_starts_before_the_gtk_import_and_only_for_the_dash_argument`. With each other argument, the line of the
/// launcher stays in stdin.
pub fn only_the_dash_argument_reads_the_address_on_stdin() {
    let engine = Engine::new();
    engine.say("/api/dashboard", &json!({"threads":[],"sources":[],"messages":[],"refreshIntervalMs":30000}));
    engine.set_stream("");
    let token = "ab".repeat(32);
    let line = json!({ "url": engine.base, "token": token }).to_string() + "\n";
    let bad = "Use the local ASB address: http://127.0.0.1:<port>.\n";
    let starts: [(&[&str], &str); 5] =
        [(&[], bad), (&["-", "-"], bad), (&["- "], bad), (&["-", &engine.base], bad), (&[&engine.base], "")];
    for (arguments, expected) in starts {
        let home = tempfile::tempdir().unwrap();
        let package = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let mut command = command_with(arguments, package.path(), home.path());
        let (mut reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(line.as_bytes()).unwrap();
        drop(writer);
        let mut child = command.stdin(reader.try_clone().unwrap()).stderr(Stdio::piped()).spawn().unwrap();
        if expected.is_empty() {
            wait_until(|| child.try_wait().unwrap().is_some() || engine.count("/api/dashboard") > 0);
            assert!(Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap().success());
        }
        wait_until(|| child.try_wait().unwrap().is_some());
        let result = child.wait_with_output().unwrap();
        let error = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(i32::from(!expected.is_empty())), "{arguments:?}: {error}");
        if !expected.is_empty() {
            assert_eq!(error, expected, "{arguments:?}");
            assert!(engine.requests().is_empty());
        }
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, line, "{arguments:?}");
    }
    assert_eq!(engine.count("/api/dashboard"), 1);
    assert!(engine.requests().iter().all(|request| !request.contains(&token)));
}

/// GTK waits here for a display that takes the connection and never answers. The board reads its address and sends its first request all the same.
#[cfg(unix)]
pub fn the_board_reads_its_address_before_gtk_has_started() {
    let engine = Engine::new();
    let display = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    display.set_nonblocking(true).unwrap();
    // The display N of X11 has the port 6000 + N.
    let name = format!("127.0.0.1:{}", display.local_addr().unwrap().port() - 6000);
    let home = tempfile::tempdir().unwrap();
    let package = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut command = command(package.path(), home.path());
    let mut child = command.env("DISPLAY", name).stdin(Stdio::piped()).spawn().unwrap();
    let mut connection = None;
    wait_until(|| {
        connection = display.accept().ok();
        connection.is_some() || child.try_wait().unwrap().is_some()
    });
    assert!(connection.is_some() && engine.requests().is_empty());
    let line = json!({ "url": engine.base, "token": "ab".repeat(32) });
    writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
    wait_until(|| engine.count("/api/dashboard") > 0 || child.try_wait().unwrap().is_some());
    let is_running = child.try_wait().unwrap().is_none();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(is_running);
    assert_eq!(engine.count("/api/dashboard"), 1);
}

#[cfg(not(unix))]
pub fn the_board_reads_its_address_before_gtk_has_started() {}

/// The other signal of `test_main_registers_the_unix_signals_only_off_windows`
pub fn sigint_ends_the_board_as_a_normal_close() {
    board(Some(""), "", "-INT");
}

/// Ctrl-C while the board waits for its address: the last line of the traceback of 1.26.0, and the end by the signal.
#[cfg(unix)]
pub fn ctrl_c_before_the_address_ends_the_board_with_the_line_of_python() {
    use std::os::unix::process::ExitStatusExt;

    let home = tempfile::tempdir().unwrap();
    let package = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut command = command(package.path(), home.path());
    // A shell can start the tests with a SIGINT that is ignored, which the board would get too. The call installs no handler.
    #[allow(unsafe_code)]
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_DFL)
    };
    let mut child = command.stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    run_for(1500);
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    wait_until(|| child.try_wait().unwrap().is_some());
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.signal(), Some(libc::SIGINT));
    assert_eq!(String::from_utf8(result.stderr).unwrap(), "KeyboardInterrupt\n");
}

#[cfg(not(unix))]
pub fn ctrl_c_before_the_address_ends_the_board_with_the_line_of_python() {}

/// 1.26.0 also writes the warnings of GTK and GObject for its calls without a display.
#[cfg(unix)]
pub fn without_a_display_the_board_writes_the_error_of_its_window_and_ends() {
    let home = tempfile::tempdir().unwrap();
    let package = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut command = command(package.path(), home.path());
    let mut child = command.env_remove("DISPLAY").stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let line = json!({ "url": "http://127.0.0.1:1", "token": "ab".repeat(32) });
    writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
    wait_until(|| child.try_wait().unwrap().is_some());
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(0));
    let text = "Gtk couldn't be initialized. Use Gtk.init_check() if you want to handle this case.";
    assert_eq!(String::from_utf8(result.stderr).unwrap(), format!("RuntimeError: {text}\n"));
}

#[cfg(not(unix))]
pub fn without_a_display_the_board_writes_the_error_of_its_window_and_ends() {}

/// The programs that the board starts get the renderer of X11, and never the window that the board opens.
#[cfg(unix)]
pub fn a_started_program_gets_the_changed_environment_of_the_board() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let package = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (helper, found) = (home.path().join("follow"), home.path().join("environment"));
    let script =
        "#!/bin/sh\nenv > \"$HOME/part\"; mv \"$HOME/part\" \"$HOME/environment\"; echo '{\"state\":\"quit\"}'\n";
    fs::write(&helper, script).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = command(package.path(), home.path());
    command.env("ASB_OPEN_WINDOW", "usage").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn().unwrap();
    // No engine has the port 1, so the board looks for its engine with the helper.
    let line = json!({ "url": "http://127.0.0.1:1", "token": "ab".repeat(32), "pid": 1, "node": helper });
    writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
    wait_until(|| found.exists() || child.try_wait().unwrap().is_some());
    let _ = child.kill();
    child.wait().unwrap();
    let environment = fs::read_to_string(found).unwrap();
    assert!(environment.contains("GSK_RENDERER=cairo\n") && environment.contains("GDK_DISABLE=gl,vulkan\n"));
    assert!(!environment.contains("ASB_OPEN_WINDOW") && !environment.contains(&"ab".repeat(32)), "{environment}");
}

#[cfg(not(unix))]
pub fn a_started_program_gets_the_changed_environment_of_the_board() {}

/// The accent color that a started board gives to the engine, and its window image
fn start_board(home: &Path, change: impl FnOnce(&mut Command)) -> (String, gdk::Texture) {
    let engine = Engine::new();
    engine.say("/api/dashboard", &json!({"threads":[],"sources":[],"messages":[],"refreshIntervalMs":30000}));
    engine.set_stream("");
    let snapshot = home.join("board.png");
    let package = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut command = command_with(&[&engine.base], package.path(), home);
    change(command.env("ASB_SNAPSHOT", &snapshot).stdout(Stdio::null()));
    let mut child = command.spawn().unwrap();
    wait_until(|| {
        child.try_wait().unwrap().is_some()
            || (fs::metadata(&snapshot).is_ok_and(|file| file.len() > 0) && engine.count("/api/palette") > 0)
    });
    // The board has written the complete image before it takes the signal.
    assert!(Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap().success());
    wait_until(|| child.try_wait().unwrap().is_some());
    let palette = engine.bodies("/api/palette").remove(0);
    (palette["colors"]["accent"].as_str().unwrap().into(), gdk::Texture::from_filename(snapshot).unwrap())
}

/// The bytes B, G, R, and A of each pixel
fn pixels(image: &gdk::Texture) -> Vec<u8> {
    let line = image.width() as usize * 4;
    let mut pixels = vec![0; line * image.height() as usize];
    image.download(&mut pixels, line);
    pixels
}

/// The paths of `test_config_paths_use_home_when_xdg_config_home_is_empty` in the started program. The other folder has other files.
pub fn the_board_reads_its_layout_and_theme_from_the_config_folder() {
    let start = |variable: Option<&str>, folder: &str, other: &str, layout: &str| {
        let home = tempfile::tempdir().unwrap();
        for (folder, accent, layout) in [(folder, "#ff00fe", layout), (other, "#00ff00", r#"{"broken":1}"#)] {
            let folder = home.path().join(folder).join("asb");
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("theme.json"), custom_theme(json!({ "accent": accent }))).unwrap();
            fs::write(folder.join("layout.json"), layout).unwrap();
        }
        let (accent, image) = start_board(home.path(), |command| {
            command.env_remove("XDG_CONFIG_HOME");
            command.envs(
                variable.map(|folder| ("XDG_CONFIG_HOME", folder.replace("<home>", home.path().to_str().unwrap()))),
            );
        });
        assert_eq!(accent, "#ff00fe", "{variable:?}");
        pixels(&image)
    };
    let layout = r#"{"version":1,"columnWidth":300,"zoom":150}"#;
    let from_variable = start(Some("<home>/config"), "config", ".config", layout);
    assert!(from_variable != start(Some("<home>/config"), "config", ".config", r#"{"version":1,"columnWidth":300}"#));
    for variable in [None, Some("")] {
        assert!(from_variable == start(variable, ".config", "config", layout), "{variable:?}");
    }
}

/// The field has a line in the accent color only while it has the focus. GTK draws its own thin color over it.
pub fn the_search_field_has_the_focus_after_a_start_with_the_search() {
    let has_line = |window: &str| {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("CONFIG/asb")).unwrap();
        fs::write(home.path().join("CONFIG/asb/theme.json"), custom_theme(json!({ "accent": "#ff00fe" }))).unwrap();
        let (_, image) = start_board(home.path(), |command| _ = command.env("ASB_OPEN_WINDOW", window));
        let is_accent = |pixel: &&[u8]| pixel[0].min(pixel[2]) > pixel[1].saturating_add(64);
        pixels(&image).chunks(4).filter(is_accent).count() > image.width() as usize
    };
    assert!(has_line("search") && !has_line("board"));
}

/// `test_app_id_is_set_only_on_windows`: `main` calls this before the start of GTK.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn the_board_has_its_own_id_on_windows_before_it_has_a_window() {
    use windows_sys::Win32::UI::Shell::GetCurrentProcessExplicitAppUserModelID;

    let id = || {
        let mut text = std::ptr::null_mut();
        // The call writes only the pointer. Its text ends with a NUL and stays until the end of the program.
        let units = unsafe {
            if GetCurrentProcessExplicitAppUserModelID(&mut text) < 0 {
                return None;
            }
            std::slice::from_raw_parts(text, (0..).take_while(|place| *text.add(*place) != 0).count())
        };
        Some(String::from_utf16(units).unwrap())
    };
    assert_eq!(id(), None);
    asb_board::ui::start_on_windows();
    assert_eq!(id().as_deref(), Some("local.asb.AgentSwitchBoard"));
}

#[cfg(not(windows))]
pub fn the_board_has_its_own_id_on_windows_before_it_has_a_window() {}
