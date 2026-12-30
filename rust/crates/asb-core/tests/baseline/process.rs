//! `run_command` and `start` with real programs.

#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use asb_core::process::{Input, RunEnd, RunError, RunOptions, RunOutput, pid_alive, run_command, start, start_with};

use crate::support::{at, env};

fn sh(script: &str, options: RunOptions) -> Result<RunOutput, RunError> {
    run_command("/bin/sh", &["-c", script], &options)
}

fn output(stdout: &str, stderr: &str) -> RunOutput {
    RunOutput { stdout: stdout.into(), stderr: stderr.into() }
}

/// Runs a script that writes "a" and then waits, with a time limit. `LATER` is a time in seconds after the limit. When the computer is so busy that
/// the script or ASB is late, all times double.
fn sh_at_limit(script: &str, options: RunOptions) -> Result<RunOutput, RunError> {
    sh_from_limit(Duration::from_millis(200), script, options)
}

fn sh_from_limit(mut limit: Duration, script: &str, options: RunOptions) -> Result<RunOutput, RunError> {
    loop {
        let script = script.replace("LATER", &(limit * 3).as_secs_f64().to_string());
        let result = sh(&script, RunOptions { timeout: Some(limit), ..options });
        let stdout = result.as_ref().map_or_else(|error| &error.stdout, |output| &output.stdout);
        if stdout == "a\n" || limit > Duration::from_secs(10) {
            return result;
        }
        limit *= 2;
    }
}

#[test]
fn a_program_gives_its_output_or_an_error_without_its_arguments() {
    let default = RunOptions::default();
    assert_eq!(sh("echo out; echo err >&2", default).unwrap(), output("out\n", "err\n"));
    assert_eq!(sh("printf 'a\\377b'", default).unwrap(), output("a\u{fffd}b", ""));
    let error = sh("echo out; echo err >&2; exit 3", default).unwrap_err();
    assert_eq!(error.message, "/bin/sh failed: err");
    assert_eq!((error.exit_code, error.end), (Some(3), RunEnd::Failed));
    assert_eq!((error.stdout.as_str(), error.stderr.as_str()), ("out\n", "err\n"));
    assert_eq!(sh("exit 3", default).unwrap_err().message, "/bin/sh failed: exit code 3");
    assert_eq!(sh("kill -TERM $$", default).unwrap_err().message, "/bin/sh failed: signal 15");
    for (program, argument, end) in [
        ("/no/such", "a secret", RunEnd::NotFound),
        ("/etc/passwd", "a secret", RunEnd::NotStarted),
        ("true", "a secret\0", RunEnd::NotStarted),
    ] {
        let error = run_command(program, &[argument], &default).unwrap_err();
        assert_eq!(error.end, end, "{program}");
        assert!(error.message.starts_with(&format!("Cannot start {program}: ")), "{error}");
        assert!(!error.message.contains("secret"), "{error}");
    }
    let only = env(&[("ONLY", "this")]);
    let options = RunOptions { env: Some(&only), ..default };
    assert_eq!(run_command("/usr/bin/env", &[], &options).unwrap().stdout, "ONLY=this\n");
}

#[test]
fn the_time_limit_ends_a_program_with_sigterm() {
    let options = RunOptions::default();
    let error = sh_at_limit("echo a; exec sleep 60", options).unwrap_err();
    assert_eq!(error.message, "/bin/sh did not end in time.");
    assert_eq!((error.end, error.exit_code, error.stdout.as_str()), (RunEnd::TimeLimit, None, "a\n"));
    // Also after the program closed its output.
    let closed = sh_at_limit("echo a; exec >&- 2>&-; exec sleep 60", options).unwrap_err();
    assert_eq!(closed.end, RunEnd::TimeLimit);
}

/// An opener that became a program of another user. With a wait for its end, this would be a success.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn a_program_that_asb_may_not_end_goes_on_without_a_wait() {
    let run = || sh_at_limit("echo a; exec sleep 20", RunOptions::default());
    let error = crate::support::with_refused_call("SIGTERM", rustix::io::Errno::PERM, run).unwrap_err();
    assert_eq!((error.end, error.stdout.as_str()), (RunEnd::TimeLimit, "a\n"));
    assert!(error.message.starts_with("Cannot end /bin/sh: "), "{error}");
}

/// A second send would follow an error, but kitty can have typed the message.
#[test]
fn a_program_that_ends_well_after_the_time_limit_is_no_error() {
    let options = RunOptions::default();
    assert_eq!(sh_at_limit("trap 'exit 0' TERM; echo a; sleep LATER & wait", options).unwrap(), output("a\n", ""));
    // Its last writes have a reader.
    let late = "trap 'kill $! 2>/dev/null; echo b; echo c; exit 0' TERM; echo a; sleep 60 >/dev/null 2>&1 & wait";
    assert_eq!(sh_at_limit(late, options).unwrap(), output("a\nb\nc\n", ""));
}

#[test]
fn too_much_output_is_an_error_with_the_output_until_the_limit() {
    let options = RunOptions { max_buffer: 5, ..RunOptions::default() };
    assert_eq!(sh("printf 01234", options).unwrap(), output("01234", ""));
    for redirect in ["", " >&2"] {
        let error = sh(&format!("echo 0123456789{redirect}; exec sleep 5"), options).unwrap_err();
        assert_eq!(error.message, "/bin/sh gave too much output.");
        assert_eq!(error.end, RunEnd::TooMuchOutput);
        assert_eq!(format!("{}{}", error.stdout, error.stderr), "01234");
    }
}

#[test]
fn a_character_that_the_output_limit_cuts_is_a_replacement_character() {
    let options = RunOptions { max_buffer: 5, ..RunOptions::default() };
    assert_eq!(sh("printf 'aaéa'", options).unwrap().stdout, "aaéa");
    assert_eq!(sh("printf 'aaaaé'", options).unwrap_err().stdout, "aaaa\u{fffd}");
}

#[test]
fn a_program_gets_its_input_and_its_working_folder() {
    let limit = RunOptions { timeout: Some(Duration::from_secs(60)), max_buffer: 4_000_000, ..RunOptions::default() };
    let with = |input| RunOptions { input, ..limit };
    assert_eq!(run_command("cat", &[], &with(Input::Text("é text\n"))).unwrap().stdout, "é text\n");
    assert_eq!(run_command("cat", &[], &with(Input::Text(""))).unwrap().stdout, "");
    assert_eq!(run_command("cat", &[], &with(Input::Empty)).unwrap().stdout, "");
    // More than the pipes hold, to a program that gives it back, does not read it, or reads it after it closed its output.
    let large = "x".repeat(3_000_000);
    assert!(run_command("cat", &[], &with(Input::Text(&large))).unwrap().stdout == large);
    assert_eq!(run_command("true", &[], &with(Input::Text(&large))).unwrap(), output("", ""));
    assert!(sh("exec >&- 2>&-; n=$(wc -c); [ $n = 3000000 ]", with(Input::Text(&large))).is_ok());

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap();
    let path = path.to_str().unwrap();
    let options = RunOptions { cwd: Some(path), ..limit };
    assert_eq!(run_command("pwd", &[], &options).unwrap().stdout, format!("{path}\n"));
    let missing = at(&folder, "missing");
    let error = run_command("pwd", &[], &RunOptions { cwd: Some(&missing), ..limit }).unwrap_err();
    assert_eq!(error.end, RunEnd::NotFound);
}

/// Text that nothing reads: the call ends before the child of the program that holds the input.
#[test]
fn a_child_that_holds_the_input_does_not_keep_the_caller() {
    let large = "x".repeat(900_000);
    let options = RunOptions { input: Input::Text(&large), ..RunOptions::default() };
    let pid = sh("exec 3<&0; (exec sleep 10 <&3 3<&- >/dev/null 2>&1) & echo $!; exit 0", options).unwrap().stdout;
    assert!(pid_alive(pid.trim().parse().unwrap()));
    sh(&format!("kill {pid}"), RunOptions::default()).unwrap();
}

/// ASB can get an open file from its own parent, and it opens files itself.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
#[test]
fn a_program_has_only_its_three_streams_open() {
    let name = "process::a_program_has_only_its_three_streams_open";
    if crate::support::in_own_process(name, &[]).is_none() {
        return;
    }
    // Without FD_CLOEXEC, as a file from a parent. No other thread of this process uses the number.
    assert_eq!(unsafe { libc::dup2(1, 20) }, 20);
    let script = "for file in /proc/$$/fd/*; do [ -e \"$file\" ] && echo \"${file##*/}\"; done; exit 0";
    let files = sh(script, RunOptions::default()).unwrap().stdout;
    assert_eq!(files, "0\n1\n2\n");
}

#[test]
fn an_empty_folder_and_a_time_limit_of_0_are_the_defaults() {
    let own = std::env::current_dir().unwrap();
    let options = RunOptions { cwd: Some(""), timeout: Some(Duration::ZERO), ..RunOptions::default() };
    let result = sh("sleep 0.2; pwd -P", options).unwrap();
    assert_eq!(result.stdout.trim_end(), own.canonicalize().unwrap().to_str().unwrap());
}

/// An engine that `nohup` started ignores SIGHUP, and its programs do not. A blocked signal is the same.
#[cfg(target_os = "linux")]
#[test]
fn a_program_does_not_get_the_ignored_and_blocked_signals_of_asb() {
    let name = "process::a_program_does_not_get_the_ignored_and_blocked_signals_of_asb";
    if crate::support::in_own_process(name, &[]).is_none() {
        return;
    }
    for number in [1, 2, 15, 31] {
        crate::support::ignore_signal(number);
    }
    crate::support::block_signal(15);
    let default = RunOptions::default();
    let error = sh_at_limit("echo a; exec sleep 60", default).unwrap_err();
    assert_eq!((error.signal, error.end), (Some(15), RunEnd::TimeLimit));
    assert_eq!(sh("kill -HUP $$; echo alive", default).unwrap_err().signal, Some(1));
    // Not through a shell, because dash unblocks the signals of its programs.
    let status = run_command("grep", &["-E", "Sig(Blk|Ign)", "/proc/self/status"], &default).unwrap().stdout;
    assert_eq!(status, "SigBlk:\t0000000000000000\nSigIgn:\t0000000000000000\n");
    // A program that does not go through `run_command`, and one of a type that is not the one of std.
    struct Other(Command);
    let mut command = Command::new("sh");
    command.args(["-c", "kill -HUP $$; exit 7"]);
    let mut other = Other(Command::new("sh"));
    other.0.args(["-c", "kill -TERM $$; exit 7"]);
    let signal = |child: std::io::Result<std::process::Child>| {
        std::os::unix::process::ExitStatusExt::signal(&child.unwrap().wait().unwrap())
    };
    assert_eq!(signal(start(&mut command)), Some(1));
    assert_eq!(signal(start_with(&mut other, |other| &mut other.0, |other| other.0.spawn())), Some(15));
}
