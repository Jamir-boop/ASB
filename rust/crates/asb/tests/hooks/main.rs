//! The hook programs of the agents (`asb agent …`): the tests of 1.26.0.

mod agy;
mod approval;
mod mcode;
#[cfg(unix)]
mod programs;

use std::io;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asb::hook::{RecordTools, Reply};
use asb_core::js::{self, Lossless};
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput};
use serde_json::Value;

/// `/proc/<pid>/stat`
fn stat_line(pid: u32, name: &str, parent: u32, ticks: &str) -> String {
    format!("{pid} ({name}) S {parent} {}{ticks} 0 0\n", "0 ".repeat(17))
}

fn no_process() -> io::Error {
    io::ErrorKind::NotFound.into()
}

/// A program start that must not happen.
fn no_run(_: &str, _: &[&str], _: &RunOptions) -> Result<RunOutput, RunError> {
    panic!("a program starts")
}

fn tools<'a>(
    env: &'a Env,
    home: &'a str,
    platform: Platform,
    read: &'a dyn Fn(u32, &str) -> io::Result<String>,
) -> RecordTools<'a> {
    RecordTools {
        env,
        home: Some(home),
        platform,
        dir: None,
        now_ms: Some(1_000),
        start_pid: Some(500),
        read,
        run: &no_run,
        is_alive: &|_| true,
    }
}

fn lossless(value: &Value) -> Lossless {
    js::parse_lossless(&value.to_string()).unwrap()
}

/// What the hook wrote to stdout.
fn output() -> (Arc<Mutex<Vec<String>>>, Reply) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let write = lines.clone();
    (lines, Reply::new(move |text| write.lock().unwrap().push(text.to_owned())))
}

/// A PowerShell that needs some time and fails. It keeps the time of its start: a record has an earlier time or the same one.
fn slow_lookup(started_ms: &AtomicI64) -> Result<RunOutput, RunError> {
    started_ms.store(js::now_ms(), Relaxed);
    std::thread::sleep(Duration::from_millis(50));
    Err(RunError { message: "timeout".to_owned(), ..RunError::default() })
}

/// The PowerShell runs of a process search: each script, and one output for all.
struct Walk {
    scripts: Mutex<Vec<String>>,
    stdout: Mutex<String>,
}

impl Walk {
    fn new(stdout: &str) -> Self {
        Self { scripts: Mutex::default(), stdout: Mutex::new(stdout.to_owned()) }
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<RunOutput, RunError> {
        use base64::Engine as _;
        assert_eq!(program, "powershell.exe");
        let bytes = base64::engine::general_purpose::STANDARD.decode(args.last().unwrap()).unwrap();
        let units: Vec<_> = bytes.as_chunks().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        self.scripts.lock().unwrap().push(String::from_utf16(&units).unwrap());
        Ok(RunOutput { stdout: self.stdout.lock().unwrap().clone(), ..RunOutput::default() })
    }
}
