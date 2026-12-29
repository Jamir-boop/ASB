//! `asb-tray --probe`

use super::bus::*;
use std::process::Command;

#[test]
fn versions_and_watcher() {
    let home = tempfile::tempdir().unwrap();
    let bus = Bus::new(home.path(), "");
    let client = bus.connect();
    for expected in [None, Some(false), Some(true)] {
        let mut cmd = Command::new(program());
        cmd.env_clear().env("HOME", home.path()).env("XDG_RUNTIME_DIR", home.path());
        if expected.is_some() {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", &bus.address);
        }
        if expected == Some(true) {
            Bus::own(&client, WATCHER);
        }
        let output = cmd.arg("--probe").output().unwrap();
        assert!(output.status.success() && output.stderr.is_empty());
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result.as_object().unwrap().keys().collect::<Vec<_>>(), ["gtk", "adw", "glib", "trayHost"]);
        assert_eq!(result["trayHost"], serde_json::json!(expected));
        assert_eq!(result["glib"].as_array().unwrap().len(), 3);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn tray_starts_without_gtk() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new("ldd")
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_RUNTIME_DIR", home.path())
        .arg(program())
        .output()
        .unwrap();
    assert!(output.status.success());
    let libs = String::from_utf8(output.stdout).unwrap();
    for name in ["libgtk", "libadwaita", "libgdk", "libgsk", "libpango", "libcairo"] {
        assert!(!libs.contains(name), "{libs}");
    }
    for name in ["libgtk-4.so.1", "libadwaita-1.so.0"] {
        std::fs::write(home.path().join(name), b"not a library").unwrap();
    }
    let output = Command::new(program())
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_RUNTIME_DIR", home.path())
        .env("LD_LIBRARY_PATH", home.path())
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .arg("--probe")
        .output()
        .unwrap();
    assert!(output.status.success() && output.stderr.is_empty());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for key in ["gtk", "adw", "trayHost"] {
        assert!(result[key].is_null());
    }
}

/// As in Python, a text that stdout does not take gives the exit code 120 and two lines on stderr.
#[cfg(target_os = "linux")]
#[test]
fn a_full_or_closed_stdout_gives_the_exit_code_120_and_the_error() {
    let home = tempfile::tempdir().unwrap();
    let full = std::fs::File::options().write(true).open("/dev/full").unwrap();
    let (_, closed) = std::io::pipe().unwrap();
    for (stdout, error) in [
        (std::process::Stdio::from(full), "OSError: [Errno 28] No space left on device"),
        (closed.into(), "BrokenPipeError: [Errno 32] Broken pipe"),
    ] {
        let mut command = Command::new(program());
        command.env_clear().env("HOME", home.path()).env("XDG_RUNTIME_DIR", home.path()).arg("--probe").stdout(stdout);
        let output = command.stderr(std::process::Stdio::piped()).spawn().unwrap().wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(120));
        let expected = format!("Exception ignored on flushing sys.stdout:\n{error}\n");
        assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    }
}
