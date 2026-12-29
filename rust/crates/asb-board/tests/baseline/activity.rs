//! `logic/{messages, usage, backup, curve}.rs` and `net/{launcher, events}.rs`, against `test/asb_native_logic_test.py` and the baseline.

mod backup;
mod events;
mod launcher;
mod messages;
#[cfg(unix)]
mod oracle;
mod usage;

use std::path::Path;
use std::time::{Duration, Instant};

use asb_board::logic::py;
use asb_board::logic::row::Row;
use serde_json::Value;

/// A file of the made-up data of the baseline tests
fn sample(name: &str) -> Value {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/activity");
    py::json_loads(&std::fs::read_to_string(folder.join(name)).unwrap()).unwrap()
}

fn row(value: &Value) -> &Row {
    value.as_object().unwrap()
}

/// Waits for something that another thread does.
fn wait_until(is_done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !is_done() {
        assert!(Instant::now() < end, "It did not come in 5 s.");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// For a test of something that a process has only once (its time zone, its stderr): the command that runs this test in a new process. There, the
/// result is `None`.
#[cfg(unix)]
fn own_process(test: &str) -> Option<std::process::Command> {
    const MARK: &str = "ASB_TEST_OWN_PROCESS";
    if std::env::var_os(MARK).is_some() {
        return None;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--nocapture"]).env(MARK, "1");
    Some(command)
}

/// Runs the test in a new process with these variables, and gives its stderr as an error. In that process, the result is `Ok`.
#[cfg(unix)]
pub fn in_own_process(test: &str, variables: &[(&str, &str)]) -> Result<(), String> {
    let Some(mut command) = own_process(test) else { return Ok(()) };
    let output = command.envs(variables.iter().copied()).output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr).into_owned();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && text.contains("1 passed"), "{variables:?}\n{text}{errors}");
    Err(errors)
}
