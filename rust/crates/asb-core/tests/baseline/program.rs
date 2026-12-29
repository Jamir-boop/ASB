//! No baseline test: the process rules COM-003 to COM-005, with the results of Node.js 24 and Bun 1.4.2. Each case runs in its own process.

#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

use asb_core::js;
use asb_core::path::{current_dir, resolve_dir};
use asb_core::platform::{Runtime, home_dir};
use asb_core::process::{ErrorForm, RunOptions, error_code, run_command, start};
use asb_core::program::{self, Origin, Stream};
use asb_core::runtime_text::bun;
use rustix::event::{PollFd, PollFlags, poll};

use crate::support::{at, block_signal, ignore_signal, output_of};

const TEST: &str = "program::a_program_ends_as_in_node";

/// The part of a case that runs in the new process. A case that goes on after its output ends with exit code 7.
fn act(case: &str) {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    if case.ends_with("signals") {
        ignore_signal(1);
        block_signal(15);
    } else if case.ends_with("folder") {
        std::env::set_current_dir(&folder).unwrap();
    }
    // The test writes the end of stdin when the pipe is closed.
    let wait_for_test = || {
        fs::write(std::env::var("ASB_TEST_READY").unwrap(), "").unwrap();
        io::stdin().read_to_end(&mut Vec::new()).unwrap();
    };
    if case.contains("start_in_a_gone") {
        // `start` can end the process.
        wait_for_test();
        fs::remove_dir(&folder).unwrap();
    }
    program::start(if case.starts_with("bun_") { Runtime::Bun } else { Runtime::Node });
    wait_for_test();
    match case {
        "limit" => {
            let output = output_of(Command::new("/bin/sh").args(["-c", "ulimit -Sn; ulimit -Hn"])).unwrap();
            program::log_error(String::from_utf8_lossy(&output.stdout).trim());
        }
        "signals" | "bun_signals" => {
            let status = fs::read_to_string("/proc/thread-self/status").unwrap();
            for line in status.lines().filter(|line| line.starts_with("SigBlk") || line.starts_with("SigIgn")) {
                program::log_error(line);
            }
        }
        // The start folder has another name after the start, or it is gone. The search for the program also looks into a relative folder.
        "folder" | "bun_folder" | "gone_folder" | "bun_gone_folder" => {
            let start = folder.to_str().unwrap();
            let moved = format!("{start}-moved");
            let args = if case.contains("gone") { vec!["rmdir", start] } else { vec!["mv", start, &moved] };
            let errors = if case.starts_with("bun_") { ErrorForm::BunExecFile } else { ErrorForm::ExecFile };
            let env = [("PATH".to_owned(), "none:/usr/bin:/bin".to_owned())].into_iter().collect();
            let options = RunOptions { env: Some(&env), errors, ..RunOptions::default() };
            run_command(args[0], &args[1..], &options).unwrap();
            for folder in [current_dir(), resolve_dir(), current_dir()] {
                let text = folder.unwrap_or_else(|error| error_code(&error));
                program::log_error(&text.replace(start, "<start>"));
            }
            let _ = fs::remove_dir(&moved);
        }
        "start_in_a_gone_folder" | "bun_start_in_a_gone_folder" => program::log_error("runs"),
        "home" | "bun_home" => {
            let account = run_command("sh", &["-c", "eval echo ~$(id -un)"], &RunOptions::default()).unwrap().stdout;
            program::log_error(&home_dir().unwrap().replace(account.trim(), "<account>"));
        }
        "log" => (0..50).for_each(|line| program::log(&format!("line {line}"))),
        "log_error" | "bun_log_error" => program::log_error("line"),
        "bun_log" => program::log("line"),
        "write_stdout" => program::write_stdout("line\n"),
        "bun_write_stdout" => bun::write_stdout("line\n"),
        "write_stderr" => program::write_stderr("line\n"),
        // The timer of the hook clients: `write(text); exit(0);`
        "write_and_exit" => {
            program::write(Stream::Stdout, "line\n");
            program::exit(0);
        }
        // The test reads or closes the pipe only after the ready file is there again.
        "finish" | "bun_finish" => {
            for line in ["a", "b"] {
                let text = format!("{}\n", line.repeat(100_000));
                if case == "finish" { program::write_stdout(&text) } else { bun::write_stdout(&text) }
            }
            fs::write(std::env::var("ASB_TEST_READY").unwrap(), "").unwrap();
            program::finish();
        }
        "panic" => panic!("two\n{}", "lines"),
        "panic_in_a_thread" => {
            let _ = std::thread::spawn(|| panic!("in a thread")).join();
        }
        "uncaught" | "bun_uncaught" => program::uncaught(Origin::Rejection, "SyntaxError", "made up"),
        "uncaught_json" => uncaught_json(),
        "log_file_json" => {
            program::set_log_file(File::create(std::env::var("ASB_TEST_LOG").unwrap()).unwrap());
            uncaught_json();
        }
        "log_file" => {
            program::set_log_file(File::create(std::env::var("ASB_TEST_LOG").unwrap()).unwrap());
            program::log("one");
            program::log_error("two");
            program::write_stdout("three");
            program::write_stderr("four\n");
            panic!("made up");
        }
        other => unreachable!("{other}"),
    }
    program::exit(7);
}

/// The damaged `package.json` of CME-319 and SWB-511.
fn uncaught_json() -> ! {
    let text = "{\n\t\"version\": x\n}";
    program::uncaught_json(Origin::Exception, text, &js::parse(text).unwrap_err())
}

enum Output {
    Kept,
    ClosedPipe,
    /// A pipe that nobody reads, with no room for one byte.
    FullPipe(Blocking),
    FullSocket,
    File(&'static str),
}

type Blocking = bool;

/// Fills a pipe, and gives it the state that the program finds.
fn fill(writer: &OwnedFd, blocking: Blocking) {
    rustix::io::ioctl_fionbio(writer, true).unwrap();
    for size in [4096, 1] {
        while rustix::io::write(writer, &vec![b'x'; size]).is_ok() {}
    }
    rustix::io::ioctl_fionbio(writer, !blocking).unwrap();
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

/// Runs a case, and gives its exit code and what it wrote on stderr.
fn run(case: &str, before: &str, stdout: Output, stderr: Output) -> (Option<i32>, String) {
    let folder = tempfile::tempdir().unwrap();
    let ready = at(&folder, "ready");
    let (mut readers, mut full) = (Vec::new(), Vec::new());
    let mut stdio = |output: &Output, name: &str| -> Stdio {
        match output {
            Output::Kept => File::create(folder.path().join(name)).unwrap().into(),
            Output::File(file) => File::options().write(true).open(file).unwrap().into(),
            Output::ClosedPipe => {
                let (reader, writer) = io::pipe().unwrap();
                readers.push((reader, writer.try_clone().unwrap()));
                writer.into()
            }
            Output::FullPipe(blocking) => {
                let (reader, writer) = io::pipe().unwrap();
                full.push((OwnedFd::from(reader), OwnedFd::from(writer.try_clone().unwrap()), *blocking));
                writer.into()
            }
            Output::FullSocket => {
                let (reader, writer) = UnixStream::pair().unwrap();
                full.push((reader.into(), writer.try_clone().unwrap().into(), true));
                OwnedFd::from(writer).into()
            }
        }
    };
    let (stdout, stderr) = (stdio(&stdout, "stdout"), stdio(&stderr, "stderr"));
    let mut command = Command::new("/bin/sh");
    command.args(["-c", &format!("{before} exec \"$0\" --exact {TEST} --nocapture")]);
    command.arg(std::env::current_exe().unwrap()).stdin(Stdio::piped()).stdout(stdout).stderr(stderr);
    command.env("ASB_TEST_CASE", case).env("ASB_TEST_READY", &ready).env("ASB_TEST_LOG", at(&folder, "log"));
    let mut child = start(&mut command).unwrap();
    // The test program writes its own lines first, so the pipe closes or fills after them.
    while !fs::exists(&ready).unwrap() {
        assert_eq!(child.try_wait().unwrap(), None, "{case}");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    for (reader, writer) in readers {
        drop(reader);
        // A program that another test starts now can have the pipe open until its `exec`: wait for the end of the last reader.
        poll(&mut [PollFd::new(&writer, PollFlags::empty())], None).unwrap();
    }
    full.iter().for_each(|(_, writer, blocking)| fill(writer, *blocking));
    drop(child.stdin.take());
    let code = code_of(&mut child);
    for (_, writer, blocking) in &full {
        let flags = rustix::fs::fcntl_getfl(writer).unwrap();
        assert_eq!(!flags.contains(rustix::fs::OFlags::NONBLOCK), *blocking, "{case}: the state of the pipe");
    }
    let read = |name: &str| fs::read_to_string(folder.path().join(name)).unwrap_or_default();
    (code, format!("{}{}", read("stderr"), read("log")))
}

#[test]
fn a_program_ends_as_in_node() {
    if let Ok(case) = std::env::var("ASB_TEST_CASE") {
        return act(&case);
    }
    use Output::{ClosedPipe, File, FullPipe, FullSocket, Kept};
    let result = |code: i32, text: &str| (Some(code), text.to_owned());
    // COM-003: also a program that it starts has the hard limit.
    assert_eq!(run("limit", "ulimit -Sn 100 && ulimit -Hn 300 &&", Kept, Kept), result(7, "300\n300\n"));
    // C-15 and P10: both runtimes unblock signals blocked by the parent (Node.js at startup, Bun while waiting),
    // Node.js also resets ignored signals (SIGHUP) while Bun keeps them, and both ignore SIGPIPE and SIGXFSZ.
    let signals =
        |blocked: &str, ignored: &str| result(7, &format!("SigBlk:\t{blocked:0>16}\nSigIgn:\t{ignored:0>16}\n"));
    assert_eq!(run("signals", "", Kept, Kept), signals("", "1001000"));
    assert_eq!(run("bun_signals", "", Kept, Kept), signals("", "1001001"));
    // Node.js reads the folder at its start. In Bun, `process.cwd()` reads it at the first use, a search for a program is no use, and `path.resolve`
    // has the one of the start.
    assert_eq!(run("folder", "", Kept, Kept), result(7, "<start>\n<start>\n<start>\n"));
    assert_eq!(run("gone_folder", "", Kept, Kept), result(7, "<start>\n<start>\n<start>\n"));
    assert_eq!(run("bun_folder", "", Kept, Kept), result(7, "<start>-moved\n<start>\n<start>-moved\n"));
    assert_eq!(run("bun_gone_folder", "", Kept, Kept), result(7, "ENOENT\n<start>\nENOENT\n"));
    // Node.js needs the folder of its start for a relative home folder.
    let gone = "Error: ENOENT: process.cwd failed with error no such file or directory, the current working directory was likely removed without changing the working directory, uv_cwd\n";
    assert_eq!(run("start_in_a_gone_folder", "export HOME=rel;", Kept, Kept), result(1, gone));
    assert_eq!(run("bun_start_in_a_gone_folder", "export HOME=rel;", Kept, Kept), result(7, "runs\n"));
    for home in ["unset HOME;", "export HOME=;", "export HOME=/made-up;"] {
        assert_eq!(run("start_in_a_gone_folder", home, Kept, Kept), result(7, "runs\n"), "{home}");
    }
    assert_eq!(run("home", "export HOME=;", Kept, Kept), result(7, "\n"));
    assert_eq!(run("bun_home", "export HOME=;", Kept, Kept), result(7, "<account>\n"));
    // COM-004
    assert_eq!(run("log", "", ClosedPipe, Kept), result(7, ""));
    assert_eq!(run("log_error", "", Kept, ClosedPipe), result(7, ""));
    assert_eq!(run("log_error", "", Kept, File("/dev/full")), result(7, ""));
    assert_eq!(run("write_stdout", "", Kept, Kept), result(7, ""));
    assert_eq!(run("write_stdout", "", ClosedPipe, Kept), result(1, "Error: write EPIPE\n"));
    assert_eq!(run("bun_write_stdout", "", Kept, Kept), result(7, ""));
    assert_eq!(run("bun_write_stdout", "", ClosedPipe, Kept), result(1, "EPIPE: broken pipe, write\n"));
    assert_eq!(run("write_stderr", "", Kept, ClosedPipe), result(1, ""));
    assert_eq!(run("write_stderr", "", Kept, File("/dev/full")), result(1, ""));
    assert_eq!(run("write_and_exit", "", ClosedPipe, Kept), result(0, ""));
    // The results of Node.js 24.20.0 and Bun 1.4.2: the program goes on, and an exit or a crash loses the text. Only a crash and a `console.log` in
    // Bun wait for a blocking pipe that is full.
    for full in [|| FullPipe(true), || FullPipe(false), || FullSocket] {
        for case in ["log", "write_stdout", "bun_write_stdout"] {
            assert_eq!(run(case, "", full(), Kept), result(7, ""), "{case}");
        }
        for case in ["log_error", "write_stderr"] {
            assert_eq!(run(case, "", Kept, full()), result(7, ""), "{case}");
        }
    }
    for blocking in [true, false] {
        assert_eq!(run("uncaught", "", Kept, FullPipe(blocking)), result(1, ""), "{blocking}");
        assert_eq!(run("uncaught_json", "", Kept, FullPipe(blocking)), result(1, ""), "{blocking}");
        assert_eq!(run("panic_in_a_thread", "", Kept, FullPipe(blocking)), result(1, ""), "{blocking}");
        assert_eq!(run("write_and_exit", "", FullPipe(blocking), Kept), result(0, ""), "{blocking}");
    }
    assert_eq!(run("bun_uncaught", "", Kept, FullPipe(false)), result(1, ""));
    assert_eq!(run("bun_log", "", FullPipe(false), Kept), result(7, ""));
    assert_eq!(run("bun_log_error", "", Kept, FullPipe(false)), result(7, ""));
    // COM-005
    assert_eq!(run("panic", "", Kept, Kept), result(1, "Error: two\nlines\n"));
    assert_eq!(run("panic_in_a_thread", "", Kept, Kept), result(1, "Error: in a thread\n"));
    assert_eq!(run("uncaught", "", Kept, Kept), result(1, "SyntaxError: made up\n"));
    let error = "SyntaxError: Unexpected token 'x', \"{\n\t\"version\": x\n}\" is not valid JSON\n";
    let block = "<anonymous_script>:2\n\t\"version\": x\n\t           ^\n\n";
    assert_eq!(run("uncaught_json", "", Kept, Kept), result(1, &format!("{block}{error}")));
    assert_eq!(run("log_file_json", "", Kept, Kept), result(1, &format!("{block}{error}uncaughtException: {error}")));
    assert_eq!(
        run("log_file", "", Kept, Kept),
        result(1, "Error: made up\none\ntwo\nthreefour\nuncaughtException: Error: made up\n")
    );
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
