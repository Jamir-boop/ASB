//! `test/asb-doctor.test.mjs`: the kitty line. The command that prints it is in a later part.

use std::fs;
use std::io;
use std::sync::Mutex;

use asb_core::agy::screen::{KittyDoctor, agy_kitty_doctor};
use asb_core::platform::Platform;
use asb_core::safe_file::set_mode;
use tempfile::TempDir;

use crate::support::{at, env};

#[test]
fn kitty_remote_control_reachable_with_kitty_on_path_and_the_two_kitty_conf_keys_else_not_set_up_with_the_advice_no_line_without_kitty()
 {
    let (bin, empty) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fs::write(at(&bin, "kitty"), "").unwrap();
    set_mode(at(&bin, "kitty"), 0o755).unwrap();
    let reads = Mutex::new(Vec::new());
    let doctor = |folder: &TempDir, text: &str| {
        let env = env(&[("HOME", "/home/made-up"), ("PATH", &at(folder, ""))]);
        let read = |file: &str| {
            reads.lock().unwrap().push(file.to_owned());
            if text == "no file" { Err(io::ErrorKind::NotFound.into()) } else { Ok(text.to_owned()) }
        };
        agy_kitty_doctor(&env, Platform::Linux, "/home/other", read).unwrap()
    };
    let ready = "font_family made-up-font-marker\nallow_remote_control socket-only\n# made-up comment marker\n\
                 listen_on unix:${XDG_RUNTIME_DIR}/kitty-{kitty_pid}\n";
    let good = KittyDoctor { status: "ok", text: "kitty remote control: reachable", advice: &[] };
    let not_ready = KittyDoctor {
        status: "info",
        text: "kitty remote control: not set up",
        advice: &[
            "In kitty.conf:",
            "  allow_remote_control socket-only",
            "  listen_on unix:${XDG_RUNTIME_DIR}/kitty-{kitty_pid}",
        ],
    };
    for (text, wanted) in [
        (ready, good),
        (&ready.replace("socket-only", "yes"), good),
        (&ready.replace("socket-only", "socket"), good),
        (&ready.replace("unix:${XDG_RUNTIME_DIR}/", "unix:@"), good),
        (&ready.replace("socket-only", "no"), not_ready),
        (&ready.replace("unix:", "tcp:"), not_ready),
        ("allow_remote_control socket-only\n", not_ready),
        ("", not_ready),
        ("no file", not_ready),
        (&format!("{ready}allow_remote_control no\n"), not_ready),
    ] {
        assert_eq!(doctor(&bin, text), Some(wanted), "{text}");
    }
    let mut files = std::mem::take(&mut *reads.lock().unwrap());
    files.dedup();
    assert_eq!(files, ["/home/made-up/.config/kitty/kitty.conf"]);
    // No kitty on PATH: no line, and kitty.conf is not read.
    assert_eq!(doctor(&empty, ready), None);
    assert!(reads.lock().unwrap().is_empty());
}
