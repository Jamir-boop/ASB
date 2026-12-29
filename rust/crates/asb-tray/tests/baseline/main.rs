//! `test/asb_tray_test.py` of ASB 1.26.0 and the rules of `scripts/asb-board.py`, in files by subject. The tests of the `Tray` class run the program on a
//! private bus. `tray::private_bus_programs` holds these ones, with each request, started program, and exit code of 1.26.0:
//! `test_run_watches_the_panel_name_and_updates_status_from_its_callbacks`, `test_run_adds_the_5_s_engine_check_only_without_a_parent_death_signal_from_the_engine`,
//! `test_run_returns_0_without_the_loop_when_the_engine_is_gone`, `test_the_parent_death_signal_sends_sigterm_to_the_tray_when_its_parent_is_killed`,
//! `test_show_window_opens_a_board_only_when_no_board_shows_the_window`, `test_open_asb_returns_false_and_never_passes_the_tray_open_window`, and
//! `test_request_posts_the_json_body_with_the_token_header`. `test_a_passive_item_reads_no_tooltip_and_the_change_to_active_reads_once` is in
//! `tray::panel_status_changes_emit_once_and_update_the_item_property`.
//!
//! Its rows with `refused` hold the refused call of `test_set_parent_death_signal_returns_false_off_linux_and_on_errors`: a seccomp filter makes
//! `prctl(PR_SET_PDEATHSIG)` fail, and the tray ends by its 5 s check. The non-Linux branch has a unit test in `tray.rs`,
//! and a missing C library is impossible because it is linked.
//!
//! `test_signal_helper_*` (four tests) has no port: the port has one form of this call of GLib.
#![cfg(unix)]

mod bus;
mod logic;
mod probe;
mod start;
mod tray;

use std::sync::LazyLock;

use serde_json::Value;

static TABLE: LazyLock<Value> = LazyLock::new(|| {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-start-tray.json");
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});
