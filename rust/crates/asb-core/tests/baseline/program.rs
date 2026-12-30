//! No baseline test: the process rules COM-003 to COM-005, with the results of Node.js 24 and Bun 1.4.2. Each case runs in its own process.

#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::{self, Read};
use std::process::{Command, Stdio};

use asb_core::platform::Runtime;
use asb_core::process::start;
use asb_core::program;
use asb_core::runtime_text::bun;
use rustix::event::{PollFd, PollFlags, poll};

use crate::support::{at, block_signal, ignore_signal};

const TEST: &str = "program::a_program_resets_its_signals_and_outlives_a_closed_log";

/// The part of a case that runs in the new process. A case that goes on after its output ends with exit code 7.
fn act(case: &str) {
    if case == "signals" {
        ignore_signal(1);
        block_signal(15);
    }
    program::start(Runtime::Node);
    // The test writes the end of stdin when the pipe is closed.
    fs::write(std::env::var("ASB_TEST_READY").unwrap(), "").unwrap();
    io::stdin().read_to_end(&mut Vec::new()).unwrap();
    match case {
        "signals" => {
            let status = fs::read_to_string("/proc/thread-self/status").unwrap();
            for line in status.lines().filter(|line| line.starts_with("SigBlk") || line.starts_with("SigIgn")) {
                program::log_error(line);
            }
        }
        "log" => (0..50).for_each(|line| program::log(&format!("line {line}"))),
        "log_error" => program::log_error("line"),
        "write_stdout" => program::write_stdout("line\n"),
        // The test reads or closes the pipe only after the ready file is there again.
        "finish" | "bun_finish" => {
            for line in ["a", "b"] {
                let text = format!("{}\n", line.repeat(100_000));
                if case == "finish" { program::write_stdout(&text) } else { bun::write_stdout(&text) }
            }
            fs::write(std::env::var("ASB_TEST_READY").unwrap(), "").unwrap();
            program::finish();
        }
        "log_file" => {
            program::set_log_file(File::create(std::env::var("ASB_TEST_LOG").unwrap()).unwrap());
            program::log("one");
            panic!("made up");
        }
        other => unreachable!("{other}"),
    }
    program::exit(7);
}

/// The exit code, or `None` for a program that still waits after 20 s.
fn code_of(child: &mut std::process::Child) -> Option<i32> {
    for _ in 0..10_000 {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    child.kill().unwrap();
    child.wait().unwrap().code()
}

/// Runs a case, and gives its exit code and what it wrote on stderr and in its log. `closed` is the output whose reader is gone.
fn run(case: &str, closed: &str) -> (Option<i32>, String) {
    let folder = tempfile::tempdir().unwrap();
    let ready = at(&folder, "ready");
    let (reader, writer) = io::pipe().unwrap();
    let stdio = |name: &str| -> Stdio {
        if name == closed {
            writer.try_clone().unwrap().into()
        } else {
            File::create(folder.path().join(name)).unwrap().into()
        }
    };
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .stdin(Stdio::piped())
        .stdout(stdio("stdout"))
        .stderr(stdio("stderr"));
    command.env("ASB_TEST_CASE", case).env("ASB_TEST_READY", &ready).env("ASB_TEST_LOG", at(&folder, "log"));
    let mut child = start(&mut command).unwrap();
    // The test program writes its own lines first, so the pipe closes after them.
    while !fs::exists(&ready).unwrap() {
        assert_eq!(child.try_wait().unwrap(), None, "{case}");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    drop(reader);
    // A program that another test starts now can have the pipe open until its `exec`: wait for the end of the last reader.
    poll(&mut [PollFd::new(&writer, PollFlags::empty())], None).unwrap();
    drop(child.stdin.take());
    let code = code_of(&mut child);
    let read = |name: &str| fs::read_to_string(folder.path().join(name)).unwrap_or_default();
    (code, format!("{}{}", read("stderr"), read("log")))
}

#[test]
fn a_program_resets_its_signals_and_outlives_a_closed_log() {
    if let Ok(case) = std::env::var("ASB_TEST_CASE") {
        return act(&case);
    }
    let result = |code: i32, text: &str| (Some(code), text.to_owned());
    // Only SIGPIPE and SIGXFSZ are ignored, and no signal is blocked.
    let signals = format!("SigBlk:\t{:0>16}\nSigIgn:\t{:0>16}\n", "", "1001000");
    assert_eq!(run("signals", ""), result(7, &signals));
    assert_eq!(run("log", "stdout"), result(7, ""));
    assert_eq!(run("log_error", "stderr"), result(7, ""));
    assert_eq!(run("write_stdout", "stdout"), result(1, "Error: write EPIPE\n"));
    let crash = "Error: made up\none\nuncaughtException: Error: made up\n";
    assert_eq!(run("log_file", ""), result(1, crash));
}

/// The end of `main` waits for a reader that comes late, and an error is still the end of the program. The results of Node.js 24.20.0 and Bun 1.4.2.
#[test]
fn the_end_of_a_program_waits_for_its_reader() {
    let end = |case: &str, is_read: bool| {
        let folder = tempfile::tempdir().unwrap();
        let ready = at(&folder, "ready");
        let (mut reader, writer) = io::pipe().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", TEST, "--nocapture"]).env("ASB_TEST_CASE", case).env("ASB_TEST_READY", &ready);
        command.stdin(Stdio::piped()).stdout(writer).stderr(Stdio::piped());
        let mut child = start(&mut command).unwrap();
        // The command has the other end of the pipe.
        drop(command);
        let mut wait = || {
            let start = std::time::Instant::now();
            while !fs::exists(&ready).unwrap() {
                assert_eq!(child.try_wait().unwrap(), None, "{case}");
                assert!(start.elapsed().as_secs() < 20, "{case} waits for its reader");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            fs::remove_file(&ready).unwrap();
            drop(child.stdin.take());
        };
        wait();
        // Now all text is printed, and the program goes on.
        wait();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(child.try_wait().unwrap(), None, "{case}");
        let mut text = String::new();
        if is_read {
            reader.read_to_string(&mut text).unwrap();
        }
        drop(reader);
        let code = code_of(&mut child);
        (code, text.contains(&format!("{}\n{}\n", "a".repeat(100_000), "b".repeat(100_000))))
    };
    for case in ["finish", "bun_finish"] {
        assert_eq!(end(case, true), (Some(7), true), "{case}");
        assert_eq!(end(case, false), (Some(1), false), "{case}");
    }
}
