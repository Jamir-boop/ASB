//! `test/asb-runtime.test.mjs`: the Claude opener of "the Wayland token reaches each opener as both variables ...".

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use asb_core::claude::rows::open_claude_thread;
use asb_core::opener::run_opener;
use asb_core::platform::Platform::Linux;
use asb_core::thread::Thread;
use tempfile::TempDir;

use crate::support::{at, env};

#[test]
fn the_wayland_token_reaches_the_claude_opener_as_both_variables_in_a_copy_of_the_engine_environment() {
    let folder = TempDir::new().unwrap();
    let (script, probe) = (at(&folder, "opener"), at(&folder, "env.txt"));
    let print = "printf '%s|%s|%s\\n' \"$XDG_ACTIVATION_TOKEN\" \"$DESKTOP_STARTUP_ID\" \"$KEPT\"";
    fs::write(&script, format!("#!/bin/sh\n{print} > \"$1\"\n")).unwrap();
    fs::set_permissions(&script, PermissionsExt::from_mode(0o755)).unwrap();
    let local = "local_123e4567-e89b-12d3-a456-426614174000";
    let thread = Thread {
        provider: "claude-desktop-code".into(),
        external_id: local.into(),
        app_deep_link: format!("claude://code/continue?session={local}"),
        ..Thread::default()
    };
    let engine = env(&[("PATH", "/usr/bin:/bin"), ("KEPT", "yes")]);
    for (token, wanted) in [("asb_token-1:2", "asb_token-1:2|asb_token-1:2|yes\n"), ("", "||yes\n")] {
        // The opener runs the probe script, so it prints the environment that the opener would get.
        open_claude_thread(&thread, Linux, &|_, _, options| run_opener(&script, &[&probe], options, &engine), token)
            .unwrap();
        assert_eq!(fs::read_to_string(&probe).unwrap(), wanted);
    }
}
