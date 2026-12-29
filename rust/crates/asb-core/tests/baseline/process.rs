//! `run_command` against the results of `execFile` of Node.js 24 for the same commands.

#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use asb_core::process::{
    ErrorForm, Input, RunError, RunOptions, RunOutput, pid_alive, random_hex, random_uuid, run_command, start,
    start_with,
};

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
    assert_eq!((error.exit_code, error.code, error.killed), (Some(3), None, false));
    assert_eq!((error.stdout.as_str(), error.stderr.as_str()), ("out\n", "err\n"));
    for (program, code) in [("/no/such", "ENOENT"), ("/etc/passwd", "EACCES"), ("/tmp", "EACCES")] {
        let error = run_command(program, &[], &default).unwrap_err();
        assert_eq!(error.message, format!("spawn {program} {code}"));
        assert_eq!(error.code.as_deref(), Some(code));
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
    assert_eq!((error.killed, error.exit_code, error.stdout.as_str()), (true, None, "a\n"));
    // Also after the program closed its output.
    assert!(sh_at_limit("echo a; exec >&- 2>&-; exec sleep 60", options).unwrap_err().killed);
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
        assert_eq!(error.code.as_deref(), Some("ERR_CHILD_PROCESS_STDIO_MAXBUFFER"));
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
        assert_eq!((error.killed, error.exit_code, error.signal), (true, None, Some(13)), "{script}");
        assert_eq!((error.stdout.as_str(), error.stderr.as_str()), ("a\n", ""), "{script}");
    }
    assert_eq!(sh_at_limit("trap '' TERM; echo a; sleep LATER; exit 0", options).unwrap(), output("a\n", ""));
}

/// `execFileSync` sends SIGTERM before it closes the pipes: `yes` ends with it in 15 of 15 runs, and `scripts/asb-package.mjs:608` gives the exit code
/// 143 of a `tar`.
#[test]
fn exec_file_sync_sends_the_signal_before_it_closes_the_output() {
    let options = RunOptions { errors: ErrorForm::ExecFileSync, ..RunOptions::default() };
    for _ in 0..10 {
        let error = run_command("yes", &[], &options).unwrap_err();
        assert_eq!((error.code.as_deref(), error.signal), (Some("ENOBUFS"), Some(15)));
    }
    let limit = RunOptions { timeout: Some(Duration::from_millis(50)), max_buffer: usize::MAX, ..options };
    let error = sh("exec yes >&2", limit).unwrap_err();
    assert_eq!((error.code.as_deref(), error.signal), (Some("ETIMEDOUT"), Some(15)));
    // The signal also reaches a program that ends directly after a little more than the limit: in 199 of 200 runs of Node.js, and in fewer on a busy
    // computer. The unit test of `process.rs` holds the order of the steps.
    let ends_with_the_signal = |_| {
        let error = sh("head -c 1048577 /dev/zero; true", options).unwrap_err();
        assert_eq!((error.code.as_deref(), error.stdout.len()), (Some("ENOBUFS"), 1_048_577));
        error.signal == Some(15)
    };
    assert!((0..1000).any(ends_with_the_signal));
    // Node.js reads into buffers of 64 KiB, so the text over the limit ends with the buffer in 57 of 60 runs. A read between two writes of `head` gets
    // less. A pipe of macOS can hold less.
    let ends_with_the_buffer = |_| {
        let script = "head -c 1000 /dev/zero; sleep 0.2; head -c 100000 /dev/zero; sleep 20";
        let length = sh(script, RunOptions { max_buffer: 2000, ..options }).unwrap_err().stdout.len();
        assert!((2001..=65_536).contains(&length), "{length}");
        length == 65_536 || cfg!(target_os = "macos")
    };
    assert!((0..100).any(ends_with_the_buffer));
    // An open input is closed at once there.
    let limit = RunOptions { timeout: Some(Duration::from_secs(20)), ..options };
    assert_eq!(run_command("cat", &[], &limit).unwrap(), output("", ""));
}

/// So does `execFile` of Bun, and a program that writes late fails.
#[test]
fn exec_file_of_bun_sends_the_signal_before_it_closes_the_output() {
    let options = RunOptions { errors: ErrorForm::BunExecFile, ..RunOptions::default() };
    let limit = RunOptions { timeout: Some(Duration::from_millis(20)), max_buffer: usize::MAX, ..options };
    for _ in 0..10 {
        let error = run_command("yes", &[], &limit).unwrap_err();
        assert_eq!((error.killed, error.signal), (true, Some(15)));
    }
    let slow = "trap 'sleep 0.05; echo late >&2; exit 0' TERM; echo a; sleep 60 >/dev/null 2>&1 & wait";
    let error = sh_at_limit(slow, options).unwrap_err();
    assert_eq!((error.killed, error.signal, error.stderr.as_str()), (true, Some(13), ""));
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
    assert!(run_command("cat", &[], &short).unwrap_err().killed);

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap();
    let path = path.to_str().unwrap();
    let options = RunOptions { cwd: Some(path), ..limit };
    assert_eq!(run_command("pwd", &[], &options).unwrap().stdout, format!("{path}\n"));
    let missing = at(&folder, "missing");
    let error = run_command("pwd", &[], &RunOptions { cwd: Some(&missing), ..limit }).unwrap_err();
    assert_eq!(error.message, "spawn pwd ENOENT");
}

#[test]
fn a_script_without_a_first_line_runs_with_the_shell() {
    // A program that another test starts now has the new script open for writing for a moment, and then the system refuses to run it.
    if crate::support::in_own_process("process::a_script_without_a_first_line_runs_with_the_shell", &[]).is_none() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let file = at(&folder, "noshebang");
    std::fs::write(&file, "echo \"hi $1 $0\"; exit $2").unwrap();
    asb_core::safe_file::set_mode(&file, 0o755).unwrap();
    let search = env(&[("PATH", &format!("/made-up:{}:/usr/bin:/bin", folder.path().to_str().unwrap()))]);
    let on_path = RunOptions { env: Some(&search), ..RunOptions::default() };
    let in_folder = RunOptions { cwd: folder.path().to_str(), ..RunOptions::default() };
    let expected = output(&format!("hi q {file}\n"), "");
    assert_eq!(run_command("noshebang", &["q", "0"], &on_path).unwrap(), expected);
    assert_eq!(run_command(&file, &["q", "0"], &RunOptions::default()).unwrap(), expected);
    assert_eq!(run_command("./noshebang", &["q", "0"], &in_folder).unwrap().stdout, "hi q ./noshebang\n");
    // The results of Node.js with a relative PATH: a program whose interpreter is missing is passed over, and `$0` is the name on PATH.
    std::fs::create_dir(at(&folder, "bad")).unwrap();
    std::fs::write(at(&folder, "bad/noshebang"), "#!/no/such/program\n").unwrap();
    asb_core::safe_file::set_mode(at(&folder, "bad/noshebang"), 0o755).unwrap();
    let relative = env(&[("PATH", "bad:./:/usr/bin:/bin")]);
    let options = RunOptions { env: Some(&relative), ..in_folder };
    assert_eq!(run_command("noshebang", &["q", "0"], &options).unwrap().stdout, "hi q .//noshebang\n");
    let error = run_command("noshebang", &["q", "3"], &on_path).unwrap_err();
    assert_eq!((error.message.as_str(), error.exit_code), ("Command failed: noshebang q 3\n", Some(3)));
}

#[test]
fn a_start_error_and_a_signal_have_the_form_of_node() {
    let default = RunOptions::default();
    for (program, argument, code) in [
        ("/etc/passwd/x".to_owned(), String::new(), "ENOTDIR"),
        ("x".repeat(300), String::new(), "ENAMETOOLONG"),
        ("sh".to_owned(), "a".repeat(2_000_000), "E2BIG"),
    ] {
        // macOS looks for such a name in PATH and finds nothing.
        if cfg!(target_os = "macos") && code == "ENAMETOOLONG" {
            continue;
        }
        let error = run_command(&program, &[&argument], &default).unwrap_err();
        assert_eq!((error.message, error.code.as_deref()), (format!("spawn {code}"), Some(code)));
    }
    for (name, number) in [("INT", 2), ("TERM", 15)] {
        let error = sh(&format!("kill -{name} $$"), default).unwrap_err();
        assert_eq!((error.signal, error.exit_code, error.code, error.killed), (Some(number), None, None, false));
    }
}

#[test]
fn random_names_have_the_form_of_node() {
    assert_eq!(random_hex(6).len(), 12);
    let uuid = random_uuid();
    let parts: Vec<usize> = uuid.split('-').map(str::len).collect();
    assert_eq!(parts, [8, 4, 4, 4, 12]);
    assert_eq!(&uuid[14..15], "4");
    assert!("89ab".contains(&uuid[19..20]));
    assert_ne!(uuid, random_uuid());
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
    assert_eq!((error.signal, error.killed), (Some(15), true));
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

/// The kernel then keeps no exit status. Only a program without `program::start` has this. `runtime_text` has the Bridge.
#[cfg(target_os = "linux")]
#[test]
fn an_ignored_sigchld_is_no_panic_and_no_endless_loop() {
    let name = "process::an_ignored_sigchld_is_no_panic_and_no_endless_loop";
    if crate::support::in_own_process(name, &[]).is_none() {
        return;
    }
    const SIGCHLD: i32 = 17;
    let default = RunOptions::default();
    crate::support::ignore_signal(SIGCHLD);
    assert_eq!(run_command("true", &[], &default).unwrap(), output("", ""));
    crate::support::ignore_signal(SIGCHLD);
    assert_eq!(run_command("nope", &[], &default).unwrap_err().code.as_deref(), Some("ENOENT"));
    crate::support::ignore_signal(SIGCHLD);
    assert!(start(Command::new("sh").args(["-c", "exit 0"])).unwrap().wait().unwrap().success());
    // Another part of the process ignores it while the program runs: ASB sees the end, and closes the input for the child.
    let folder = tempfile::tempdir().unwrap();
    let pipe = at(&folder, "pipe");
    run_command("mkfifo", &[&pipe], &default).unwrap();
    let script = format!("exec 3<&0; (cat <&3 3<&-; echo closed) & read line < {pipe}; exit 0");
    let error = std::thread::scope(|scope| {
        let run = scope.spawn(|| sh(&script, default));
        // This open waits for the one of the script.
        let mut writer = std::fs::File::options().write(true).open(&pipe).unwrap();
        crate::support::ignore_signal(SIGCHLD);
        std::io::Write::write_all(&mut writer, b"go\n").unwrap();
        run.join().unwrap().unwrap_err()
    });
    assert_eq!((error.stdout.as_str(), error.exit_code, error.signal), ("closed\n", None, None));
}

/// The three files are socket pairs in Node.js, and `open` does not take a socket. No other file goes to the program.
#[cfg(target_os = "linux")]
#[test]
fn a_program_gets_sockets_and_no_other_open_file() {
    use std::os::fd::AsRawFd;

    // libuv stops at the first closed file above 15, and the other tests open many files.
    if crate::support::in_own_process("process::a_program_gets_sockets_and_no_other_open_file", &[]).is_none() {
        return;
    }
    let default = RunOptions::default();
    sh("test -S /dev/stdin && test -S /dev/stdout && test -S /dev/stderr", default).unwrap();
    assert!(sh("echo x > /dev/stdout", default).is_err());
    sh("test -c /dev/stdin", RunOptions { input: Input::Empty, ..default }).unwrap();
    let file = std::fs::File::open("/dev/null").unwrap();
    rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).unwrap();
    sh(&format!("test ! -e /proc/self/fd/{}", file.as_raw_fd()), default).unwrap();
    // The files are blocking for the program.
    let flags = sh("for n in 0 1 2; do grep flags /proc/self/fdinfo/$n; done", default).unwrap().stdout;
    assert_eq!(flags, "flags:\t02\n".repeat(3));
}

/// Files above 15 that ASB got from its parent, with closed numbers between them: libuv stops at the first closed one (17, 20, 25, and 40 go to a
/// program of Node.js), and Bun gives none.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
#[allow(unsafe_code)]
fn a_program_of_a_bridge_process_gets_no_inherited_file() {
    use asb_core::platform::Runtime;
    use std::os::fd::AsRawFd;

    let name = "process::a_program_of_a_bridge_process_gets_no_inherited_file";
    for runtime in ["bun", "node"] {
        if crate::support::in_own_process(name, &[("ASB_TEST_RUNTIME", runtime)]).is_none() {
            continue;
        }
        let in_bun = std::env::var("ASB_TEST_RUNTIME").unwrap() == "bun";
        asb_core::program::start(if in_bun { Runtime::Bun } else { Runtime::Node });
        let file = std::fs::File::open("/dev/null").unwrap();
        for number in [9, 40, 45, 300] {
            // The test uses no file with this number.
            assert_eq!(unsafe { libc::dup2(file.as_raw_fd(), number) }, number);
        }
        let inherited = || {
            let folder = tempfile::tempdir().unwrap();
            let list = at(&folder, "list");
            let script = "for n in 9 40 45 300; do test -e /proc/self/fd/$n && echo $n; done > \"$0\"";
            let mut child = start(Command::new("sh").args(["-c", script, &list])).unwrap();
            child.wait().unwrap();
            let started = std::fs::read_to_string(&list).unwrap();
            let errors = if in_bun { ErrorForm::BunExecFile } else { ErrorForm::ExecFile };
            let script = script.replace(" > \"$0\"", "; true");
            let run = sh(&script, RunOptions { errors, ..RunOptions::default() }).unwrap().stdout;
            assert_eq!(run, started);
            run
        };
        let wanted = if in_bun { "" } else { "40\n45\n300\n" };
        assert_eq!(inherited(), wanted);
        // Linux before 5.11.
        assert_eq!(crate::support::with_refused_call("close_range", rustix::io::Errno::NOSYS, inherited), wanted);
        return;
    }
}

/// The parent of a Bridge process ignores SIGCHLD: the system can remove a program that has just ended before `kill`, which then gives ESRCH. Bun 1.4.2
/// gives ECHILD in each case.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn a_program_that_ends_at_the_limit_gives_no_error_of_kill() {
    use crate::support::with_refused_call;
    use asb_core::platform::Runtime;

    if crate::support::in_own_process("process::a_program_that_ends_at_the_limit_gives_no_error_of_kill", &[]).is_none()
    {
        return;
    }
    crate::support::ignore_signal(17); // SIGCHLD
    asb_core::program::start(Runtime::Bun);
    let options = RunOptions { errors: ErrorForm::BunExecFile, ..RunOptions::default() };
    let too_long = RunOptions { max_buffer: 5, ..options };
    let too_late = RunOptions { timeout: Some(Duration::from_millis(100)), ..options };
    for options in [too_long, too_late] {
        let run = || sh("echo 0123456789; exec sleep 0.5", options);
        let error = with_refused_call("kill", rustix::io::Errno::SRCH, run).unwrap_err();
        assert_eq!((error.message.as_str(), error.code.as_deref()), ("ECHILD: unknown error, waitpid", Some("ECHILD")));
    }
}

/// ASB may not signal a program that became one of another user. The results of Node.js 24.20.0 and Bun 1.4.2 under a filter with the same error.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn a_program_that_asb_may_not_end_gives_the_error_of_kill_at_once() {
    use crate::support::with_refused_call;
    use asb_core::opener::{OpenerOptions, run_opener};
    use rustix::io::Errno;
    use std::time::Instant;

    const PROGRAM: &str = "echo a; echo b >&2; exec sleep 90";
    const CLOSED: &str = "echo a; echo b >&2; exec >&- 2>&-; exec sleep 90";
    let start = Instant::now();
    for (errors, message) in
        [(ErrorForm::ExecFile, "kill EPERM"), (ErrorForm::BunExecFile, "EPERM: operation not permitted, kill")]
    {
        let limit = RunOptions { timeout: Some(Duration::from_secs(1)), errors, ..RunOptions::default() };
        let code = Some("EPERM".to_owned());
        let wanted = RunError {
            message: message.into(),
            code,
            stdout: "a\n".into(),
            stderr: "b\n".into(),
            ..RunError::default()
        };
        for script in [PROGRAM, CLOSED] {
            assert_eq!(with_refused_call("kill", Errno::PERM, || sh(script, limit)).unwrap_err(), wanted, "{script}");
        }
        let short = RunOptions { max_buffer: 1, errors, ..RunOptions::default() };
        let error = with_refused_call("kill", Errno::PERM, || sh("echo a; exec sleep 90", short)).unwrap_err();
        assert_eq!((error.message.as_str(), error.stdout.as_str()), (message, "a"));
    }
    // `execFileSync` then sends SIGKILL, and its error stays the one of the limit.
    let limit =
        RunOptions { timeout: Some(Duration::from_secs(1)), errors: ErrorForm::ExecFileSync, ..RunOptions::default() };
    let error = with_refused_call("SIGTERM", Errno::PERM, || sh("echo a; exec sleep 90", limit)).unwrap_err();
    assert_eq!(
        (error.message.as_str(), error.signal, error.stdout.as_str()),
        ("spawnSync /bin/sh ETIMEDOUT", Some(9), "a\n")
    );
    let options = OpenerOptions { timeout: Some(Duration::from_millis(200)), ..OpenerOptions::default() };
    let own = asb_core::platform::current_env();
    let error = with_refused_call("kill", Errno::PERM, || run_opener("sleep", &["90"], &options, &own)).unwrap_err();
    assert_eq!(error.0, "kill EPERM");
    // No call waited for the end of a `sleep`. A busy PC needs much more than the 5 s of the limits.
    assert!(start.elapsed() < Duration::from_secs(85));
}
