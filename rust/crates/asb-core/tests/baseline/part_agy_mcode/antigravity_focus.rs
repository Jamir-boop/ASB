//! The parts of `test/antigravity-focus.test.mjs` that `tests/baseline/antigravity_focus.rs` leaves open: the loader, and the `kitty` program
//! with its limits. The only kitty here is a stub script on the `PATH` of a process of its own.

use std::fs;
use std::time::{Duration, Instant};

use asb_core::agy::rows::AgyReader;
use asb_core::agy::screen::run_kitty;
use asb_core::kitty_window::default_kitty;
use asb_core::platform::Platform;
use asb_core::safe_file::set_mode;
use serde_json::json;
use tempfile::TempDir;

use super::antigravity_data::id;
use super::place::{Calls, Place, kitty_tools, live_record};
use crate::support::{at, in_own_process};

#[test]
fn the_loader_gives_can_focus_only_to_a_live_record_that_passes_rule_2_and_no_kitty_field() {
    let place = Place::new(&[(300, "kitty", 1), (400, "agy", 300)]);
    for (number, changes) in [
        (1, json!({})),
        (2, json!({ "agyStartTicks": "999" })),
        (3, json!({ "kittyListenOn": "unix:@kitty-77" })),
        (4, json!({ "kittyWindowId": null })),
    ] {
        place.put(&id(number), live_record(&id(number)), changes);
    }
    let calls = Calls::default();
    let tools = kitty_tools(&place.home(), &place.proc, &calls, || panic!("no kitty call"), |_, _| panic!("no key"));
    let mut threads = AgyReader::new(Platform::Linux, tools).load_folder(&place.records, 1000).unwrap().threads;
    threads.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    assert_eq!(threads.iter().map(|thread| thread.can_focus).collect::<Vec<_>>(), [true, false, false, false]);
    assert!(!format!("{threads:?}").contains("kitty-300"));
}

/// Logs its arguments and its stdin, and then acts on the mode file.
const STUB: &str = "#!/bin/sh
dir=${0%/*}
printf '%s\\n' \"$@\" >> \"$dir/argv.log\"
case \"$(cat \"$dir/mode\")\" in
  fail) exit 3 ;;
  sleep) exec sleep 10 ;;
  input) exec cat ;;
esac
";

#[test]
fn the_kitty_program_gets_the_exact_argv_and_its_text_on_stdin_and_a_failure_or_the_time_limit_is_an_error() {
    const NAME: &str = "part_agy_mcode::antigravity_focus::the_kitty_program_gets_the_exact_argv_and_its_text_on_stdin_and_a_failure_or_the_time_limit_is_an_error";
    let stub = TempDir::new().unwrap();
    fs::write(at(&stub, "kitty"), STUB).unwrap();
    set_mode(at(&stub, "kitty"), 0o755).unwrap();
    let path = format!("{}:/usr/bin:/bin", at(&stub, ""));
    if in_own_process(NAME, &[("PATH", &path), ("ASB_TEST_STUB", &at(&stub, ""))]).is_none() {
        return;
    }
    let stub = std::env::var("ASB_TEST_STUB").unwrap();
    let mode = |mode: &str| fs::write(at(&stub, "mode"), mode).unwrap();
    let argv = || {
        let text = fs::read_to_string(at(&stub, "argv.log")).unwrap();
        fs::remove_file(at(&stub, "argv.log")).unwrap();
        text.lines().map(str::to_owned).collect::<Vec<_>>()
    };
    let args = ["@", "--to", "unix:@kitty-300", "focus-window", "--match", "id:7"];
    mode("");
    assert_eq!(default_kitty(&args).unwrap(), "");
    assert_eq!(argv(), args);
    mode("input");
    assert_eq!(run_kitty(&args, Some("typed \\e text\n")).unwrap(), "typed \\e text\n");
    assert_eq!(argv(), args);
    mode("fail");
    assert_eq!(default_kitty(&args).unwrap_err().exit_code, Some(3));
    assert_eq!(run_kitty(&args, None).unwrap_err().exit_code, Some(3));
    mode("sleep");
    let started = Instant::now();
    let (focus, text) = std::thread::scope(|scope| {
        let focus = scope.spawn(|| default_kitty(&args).unwrap_err());
        (run_kitty(&args, None).unwrap_err(), focus.join().unwrap())
    });
    assert!(focus.killed && text.killed);
    assert!(
        (Duration::from_millis(2900)..Duration::from_secs(8)).contains(&started.elapsed()),
        "{:?}",
        started.elapsed()
    );
}
