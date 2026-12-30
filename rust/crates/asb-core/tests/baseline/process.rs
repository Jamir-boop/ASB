//! `run_command` against the results of `execFile` of Node.js 24 for the same commands.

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
fn a_program_gives_its_output_or_the_error_of_exec_file() {
    let default = RunOptions::default();
    assert_eq!(sh("echo out; echo err >&2", default).unwrap(), output("out\n", "err\n"));
    assert_eq!(sh("printf 'a\\377b'", default).unwrap(), output("a\u{fffd}b", ""));
    let error = sh("echo out; echo err >&2; exit 3", default).unwrap_err();
    assert_eq!(error.message, "Command failed: /bin/sh -c echo out; echo err >&2; exit 3\nerr\n");
    assert_eq!((error.exit_code, error.end), (Some(3), RunEnd::Failed));
    assert_eq!((error.stdout.as_str(), error.stderr.as_str()), ("out\n", "err\n"));
    for (program, code, end) in [
        ("/no/such", "ENOENT", RunEnd::NotFound),
        ("/etc/passwd", "EACCES", RunEnd::NotStarted),
        ("/tmp", "EACCES", RunEnd::NotStarted),
    ] {
        let error = run_command(program, &[], &default).unwrap_err();
        assert_eq!(error.message, format!("spawn {program} {code}"));
        assert_eq!(error.end, end);
    }
    let only = env(&[("ONLY", "this")]);
    let options = RunOptions { env: Some(&only), ..default };
    assert_eq!(run_command("/usr/bin/env", &[], &options).unwrap().stdout, "ONLY=this\n");
}

#[test]
fn the_time_limit_ends_a_program_with_sigterm() {
    let options = RunOptions::default();
    let error = sh_at_limit("echo a; exec sleep 60", options).unwrap_err();
    assert_eq!(error.message, "Command failed: /bin/sh -c echo a; exec sleep 60\n");
    assert_eq!((error.end, error.exit_code, error.stdout.as_str()), (RunEnd::TimeLimit, None, "a\n"));
    // Also after the program closed its output.
    let closed = sh_at_limit("echo a; exec >&- 2>&-; exec sleep 60", options).unwrap_err();
    assert_eq!(closed.end, RunEnd::TimeLimit);
    // A program that ends well on SIGTERM is no error.
    assert_eq!(sh_at_limit("trap 'exit 0' TERM; echo a; sleep LATER & wait", options).unwrap(), output("a\n", ""));
}

#[test]
fn too_much_output_is_an_error_with_the_output_until_the_limit() {
    let options = RunOptions { max_buffer: 5, ..RunOptions::default() };
    assert_eq!(sh("printf 01234", options).unwrap(), output("01234", ""));
    for (redirect, pipe) in [("", "stdout"), (" >&2", "stderr")] {
        let error = sh(&format!("echo 0123456789{redirect}; exec sleep 5"), options).unwrap_err();
        assert_eq!(error.message, format!("{pipe} maxBuffer length exceeded"));
        assert_eq!(error.end, RunEnd::TooMuchOutput);
        assert_eq!(format!("{}{}", error.stdout, error.stderr), "01234");
    }
}

#[test]
fn a_program_that_writes_after_the_time_limit_fails() {
    let options = RunOptions::default();
    // The second program does not wait for the signal. On a busy computer it can end before ASB sees the time limit, and then there is no error.
    for (script, tries) in [(LATE_OUTPUT, 1), ("trap '' TERM; echo a; sleep LATER; echo b; exit 0", 5)] {
        let error =
            (0..tries).find_map(|turn| sh_from_limit(Duration::from_millis(200 << turn), script, options).err());
        let error = error.expect(script);
        // SIGPIPE.
        assert_eq!((error.end, error.exit_code, error.signal), (RunEnd::TimeLimit, None, Some(13)), "{script}");
        assert_eq!((error.stdout.as_str(), error.stderr.as_str()), ("a\n", ""), "{script}");
    }
    assert_eq!(sh_at_limit("trap '' TERM; echo a; sleep LATER; exit 0", options).unwrap(), output("a\n", ""));
}

/// It writes and ends well at SIGTERM. The closed output must stop it.
const LATE_OUTPUT: &str = "trap 'kill $! 2>/dev/null; echo late; exit 0' TERM; echo a; sleep 60 >/dev/null 2>&1 & wait";

/// Other starts at the same moment: between `fork` and `exec`, a new program has the output that ASB closes at the time limit.
#[test]
fn a_start_does_not_keep_the_output_of_another_program_open() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                while !stop.load(Relaxed) {
                    run_command("true", &[], &RunOptions::default()).unwrap();
                }
            });
        }
        let run = || (0..5).filter(|_| sh_at_limit(LATE_OUTPUT, RunOptions::default()).is_ok()).count();
        let runs: Vec<_> = (0..16).map(|_| scope.spawn(run)).collect();
        let late: usize = runs.into_iter().map(|run| run.join().unwrap()).sum();
        stop.store(true, Relaxed);
        assert_eq!(late, 0);
    });
}

#[test]
fn the_output_limit_counts_the_bytes_of_the_text_and_cuts_characters() {
    let options = RunOptions { max_buffer: 5, ..RunOptions::default() };
    for (script, stdout) in [
        ("printf 'éééééé'", "ééééé"),
        ("printf 'aaaaéé'", "aaaaé"),
        ("printf '\\377\\377\\377'", "\u{fffd}\u{fffd}\u{fffd}"),
        ("printf 'aaaa\\303'", "aaaa\u{fffd}"),
    ] {
        let error = sh(script, options).unwrap_err();
        assert_eq!(
            (error.message.as_str(), error.stdout.as_str()),
            ("stdout maxBuffer length exceeded", stdout),
            "{script}"
        );
    }
    assert_eq!(sh("printf 'aéé'", options).unwrap().stdout, "aéé");
    assert_eq!(sh("printf 'aa\\303'", options).unwrap().stdout, "aa\u{fffd}");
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
    // Without an input, the program waits for the open pipe.
    let short = RunOptions { timeout: Some(Duration::from_millis(200)), ..RunOptions::default() };
    assert_eq!(run_command("cat", &[], &short).unwrap_err().end, RunEnd::TimeLimit);

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap();
    let path = path.to_str().unwrap();
    let options = RunOptions { cwd: Some(path), ..limit };
    assert_eq!(run_command("pwd", &[], &options).unwrap().stdout, format!("{path}\n"));
    let missing = at(&folder, "missing");
    let error = run_command("pwd", &[], &RunOptions { cwd: Some(&missing), ..limit }).unwrap_err();
    assert_eq!(error.message, "spawn pwd ENOENT");
}

/// A child of the program that waits for the same input does not keep the caller: Node.js closes the input when the program ends.
#[test]
fn the_input_closes_when_the_program_ends() {
    check_the_input_closes();
}

/// Linux before 5.3, and macOS: ASB looks for the end of the program itself.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn the_input_closes_also_on_a_system_without_pidfd() {
    crate::support::with_refused_call("pidfd_open", rustix::io::Errno::NOSYS, check_the_input_closes);
}

fn check_the_input_closes() {
    // With an input that stays open, `cat` would write "closed" only after the limit.
    let options = RunOptions { timeout: Some(Duration::from_secs(10)), ..RunOptions::default() };
    let waiting_child = "exec 3<&0; (cat <&3 3<&-; echo closed) & echo parent";
    let expected = output("parent\nclosed\n", "");
    assert_eq!(sh(&format!("{waiting_child}; exit 0"), options).unwrap(), expected);
    let error = sh(&format!("{waiting_child}; exit 3"), options).unwrap_err();
    assert_eq!((error.exit_code, error.stdout), (Some(3), expected.stdout));
    // Text that nothing reads: the call ends before the child that holds the input.
    let large = "x".repeat(900_000);
    let options = RunOptions { input: Input::Text(&large), ..RunOptions::default() };
    let pid = sh("exec 3<&0; (exec sleep 10 <&3 3<&- >/dev/null 2>&1) & echo $!; exit 0", options).unwrap().stdout;
    assert!(pid_alive(pid.trim().parse().unwrap()));
    sh(&format!("kill {pid}"), RunOptions::default()).unwrap();
}

#[test]
fn an_empty_folder_and_a_time_limit_of_0_are_the_defaults() {
    let own = std::env::current_dir().unwrap();
    let options = RunOptions { cwd: Some(""), timeout: Some(Duration::ZERO), ..RunOptions::default() };
    let result = sh("sleep 0.2; pwd -P", options).unwrap();
    assert_eq!(result.stdout.trim_end(), own.canonicalize().unwrap().to_str().unwrap());
}

/// An engine that `nohup` started ignores SIGHUP, and its programs do not. A blocked signal is the same. `runtime_text` has the Bridge.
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
