//! The start and the end of an ASB program, and its output, as in Node.js.

use std::fs::File;
use std::io::{self, Write};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use crate::js::JsonSyntaxError;
use crate::platform::{Runtime, home_dir, runtime, set_runtime};
#[cfg(unix)]
use crate::process::stop_ignoring;
use crate::runtime_text::{call_message, describe};

#[cfg(unix)]
mod pipe;

/// The first call of `main` in the engine, each command, and each Bridge process, before another thread starts: what the runtime of the baseline does
/// before the first line of a script. `README.md` has the list. A panic on any thread then ends the process as an uncaught error. The last call of
/// `main` is `finish`.
///
/// Not for the board: it goes on after an error in a callback.
pub fn start(runtime: Runtime) {
    set_runtime(runtime);
    match runtime {
        // An error comes back at the next call. But Node.js itself needs the folder for a relative home folder, and ends.
        Runtime::Node => {
            if let Err(error) = crate::path::current_dir()
                && home_dir().is_ok_and(|home| !home.is_empty() && !crate::path::is_absolute(&home))
            {
                uncaught(Origin::Exception, "Error", &error.to_string());
            }
        }
        // Bun reads the one of `process.cwd()` later, at its first use.
        Runtime::Bun => crate::path::keep_start_dir(),
    }
    #[cfg(unix)]
    {
        set_signals(runtime);
        raise_open_file_limit();
    }
    #[cfg(windows)]
    keep_own_output();
    // Its error comes back at the next call.
    let _ = own_program();
    let _ = package_root();
    std::panic::set_hook(Box::new(|info| {
        let text = panic_text(info);
        if !CAUGHT.get() {
            uncaught(Origin::Exception, "Error", &text);
        }
        // The only sign of this fault: the caller of `caught` goes on.
        log_error(&format!("Error: {text}"));
    }));
}

/// The first call of `main` in the board and the tray, which were Python programs, before another thread starts: what Python does before the first line of
/// a script. The limit of open files and the other signals stay as the parent gave them, and a panic has no handler, because these programs go on after an
/// error in a callback. The last call of `main` is `python_exit_code`.
pub fn start_as_python() {
    #[cfg(unix)]
    {
        ignore_write_signals();
        end_by_interrupt();
    }
    #[cfg(windows)]
    keep_own_output();
    // Its error comes back at the next call.
    let _ = own_program();
    let _ = package_root();
    let _ = UNWRITTEN.set(Mutex::default());
}

/// Original signal mask inherited from the parent before `set_signals` clears it for this process.
#[cfg(unix)]
static INHERITED_SIGNAL_MASK: OnceLock<libc::sigset_t> = OnceLock::new();

#[cfg(unix)]
pub(crate) fn inherited_signal_mask() -> Option<libc::sigset_t> {
    INHERITED_SIGNAL_MASK.get().copied()
}

/// Both runtimes ignore SIGPIPE and SIGXFSZ, and unblock signals that their parent blocked
/// (Node.js at startup, Bun while waiting in its event loop). Node.js also resets ignored signals.
#[cfg(unix)]
#[allow(unsafe_code)]
fn set_signals(runtime: Runtime) {
    if runtime == Runtime::Node {
        for signal in 1..32 {
            stop_ignoring(signal);
        }
    }
    // No used crate has a safe form of these calls. They install no handler, and only this thread runs.
    unsafe {
        let mut none: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        if libc::pthread_sigmask(libc::SIG_SETMASK, &none, &mut old) == 0 {
            let _ = INHERITED_SIGNAL_MASK.set(old);
        }
    }
    ignore_write_signals();
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn ignore_write_signals() {
    for signal in [libc::SIGPIPE, libc::SIGXFSZ] {
        // No used crate has a safe form of this call. It installs no handler.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
}

/// Ctrl-C writes the last line of the traceback of Python, and then ends the program by its signal. A SIGINT that the parent ignores stays ignored.
#[cfg(unix)]
#[allow(unsafe_code)]
fn end_by_interrupt() {
    extern "C" fn end(signal: libc::c_int) {
        let line = b"KeyboardInterrupt\n";
        // Both calls are allowed in a handler. SA_RESETHAND brought the default action back, so the raised signal ends the program when this one returns.
        unsafe {
            libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len());
            libc::raise(signal);
        }
    }
    // No used crate has a safe form of these calls. `action` is a complete value of the system, and only its handler and its flags change.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGINT, std::ptr::null(), &mut action) == 0 && action.sa_sigaction == libc::SIG_DFL {
            action.sa_sigaction = end as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESETHAND;
            libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        }
    }
}

/// The file of this program for a new start of ASB: `process.execPath` with the path of the script. The path stays the same after an update replaced
/// the file. `current_exe` then gives a name with ` (deleted)` on Linux.
pub fn own_program() -> io::Result<&'static Path> {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    if let Some(file) = FILE.get() {
        return Ok(file);
    }
    let file = std::env::current_exe()?;
    Ok(FILE.get_or_init(|| file))
}

/// The ASB package folder: two levels above the real path of the running program (`<root>/bin/<program>`), read once at start.
/// Tests pass the root as a value.
pub fn package_root() -> io::Result<&'static Path> {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    if let Some(root) = ROOT.get() {
        return Ok(root);
    }
    let root = package_root_of(own_program()?)?;
    Ok(ROOT.get_or_init(|| root))
}

/// Two levels above the real path of `program`.
pub fn package_root_of(program: &Path) -> io::Result<PathBuf> {
    #[cfg(unix)]
    let real = std::fs::canonicalize(program).unwrap_or_else(|_| program.to_path_buf());
    #[cfg(not(unix))]
    let real = program.to_path_buf();
    real.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other("Cannot determine the ASB package root."))
}

/// Both runtimes do this. A program that ASB starts gets its own files, but Windows also gives it each other handle that it can inherit: the output of
/// ASB then stays open until a detached program ends, and the reader of that output waits.
#[cfg(windows)]
#[allow(unsafe_code)]
fn keep_own_output() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let handles = [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()];
    for handle in handles {
        // std has no call for this flag. A missing or closed handle gives an error, and nothing else.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

/// The normal end of a program, before `main` returns its exit code: waits until the readers of stdout and stderr took all text.
pub fn finish() {
    #[cfg(unix)]
    [Stream::Stdout, Stream::Stderr].into_iter().for_each(pipe::finish);
}

/// `process.exit(code)`: does not wait for a reader. Not `std::process::exit`, which can leave a shared pipe nonblocking.
pub fn exit(code: i32) -> ! {
    #[cfg(unix)]
    pipe::exit(code);
    #[cfg(not(unix))]
    std::process::exit(code)
}

fn panic_text(info: &PanicHookInfo) -> String {
    let payload = info.payload();
    let text = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    text.unwrap_or("panic").to_owned()
}

/// The soft limit of open files becomes the hard limit. The programs that ASB starts get it too.
#[cfg(unix)]
fn raise_open_file_limit() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let Rlimit { current: Some(soft), maximum } = getrlimit(Resource::Nofile) else { return };
    let set = |soft| setrlimit(Resource::Nofile, Rlimit { current: Some(soft), maximum }).is_ok();
    if let Some(hard) = maximum {
        if soft != hard {
            set(hard);
        }
        return;
    }
    // Without a hard limit, the system still has a largest value: search it.
    let (mut good, mut bad) = (soft, 1 << 20);
    while good + 1 < bad {
        let middle = good + (bad - good) / 2;
        *(if set(middle) { &mut good } else { &mut bad }) = middle;
    }
}

/// The event that ended the process, in the log of the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Exception,
    /// An error that async code gave, and that nothing took.
    Rejection,
}

/// An error that no code catches: `<name>: <message>` on stderr and exit code 1. After `set_log_file`, the log gets it too. `name` is `Error`
/// or the name of the class of the baseline; `uncaught_json` is for a `JsonSyntaxError`.
pub fn uncaught(origin: Origin, name: &str, message: &str) -> ! {
    end(origin, "", &format!("{name}: {message}"))
}

/// A `JSON.parse(text)` that no code catches: stderr also has the line of the fault, and the log does not.
pub fn uncaught_json(origin: Origin, text: &str, error: &JsonSyntaxError) -> ! {
    end(origin, &error.source_block(text), &format!("SyntaxError: {error}"))
}

/// `text` is the name and the message.
pub(crate) fn end(origin: Origin, source_block: &str, text: &str) -> ! {
    if let Some(log) = log_file().as_mut() {
        let origin = if origin == Origin::Exception { "uncaughtException" } else { "unhandledRejection" };
        let _ = log.write_all(format!("{origin}: {text}\n").as_bytes());
    }
    let text = format!("{source_block}{text}\n");
    let _ = match runtime() {
        Runtime::Node => write_at_crash(&text),
        Runtime::Bun => write_to(Stream::Stderr, &text, FullPipe::Drop),
    };
    exit(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

static LOG: Mutex<Option<File>> = Mutex::new(None);

fn log_file() -> MutexGuard<'static, Option<File>> {
    LOG.lock().unwrap_or_else(PoisonError::into_inner)
}

/// All output of this module goes to this file from now on, and a write that fails is no error (`logToFile` of `scripts/asb-engine.mjs`).
pub fn set_log_file(file: File) {
    *log_file() = Some(file);
}

/// `console.log(text)`, also directly before an exit: text for a closed pipe or a full disk is dropped with no error. In Node.js, a full pipe does
/// not stop the program (`write_or_else`). Bun waits for a blocking pipe, and drops the text that a full nonblocking one does not take.
pub fn log(text: &str) {
    write_line(Stream::Stdout, text);
}

/// `console.error(text)` and `console.warn(text)`
pub fn log_error(text: &str) {
    write_line(Stream::Stderr, text);
}

fn write_line(stream: Stream, text: &str) {
    let text = format!("{text}\n");
    if UNWRITTEN.get().is_some() {
        return write_or_keep(stream, &text);
    }
    match runtime() {
        Runtime::Node => write(stream, &text),
        Runtime::Bun if write_log_file(&text) => {}
        Runtime::Bun => drop(write_to(stream, &text, FullPipe::Drop)),
    }
}

/// The texts that stdout and stderr did not take, in a program with `start_as_python`. As in Python, a text comes again before the next one and at the end.
static UNWRITTEN: OnceLock<Mutex<[Unwritten; 2]>> = OnceLock::new();
/// The size of the buffer of Python.
const UNWRITTEN_LIMIT: usize = 8192;

#[derive(Default)]
struct Unwritten {
    text: String,
    /// Why the last write failed
    error: Option<io::Error>,
}

fn unwritten() -> MutexGuard<'static, [Unwritten; 2]> {
    UNWRITTEN.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

fn write_or_keep(stream: Stream, text: &str) {
    let text = std::mem::take(&mut unwritten()[stream as usize]).text + text;
    let kept = text.clone();
    write_or_else(stream, &text, move |error| {
        let unwritten = &mut unwritten()[stream as usize];
        if unwritten.text.len() < UNWRITTEN_LIMIT {
            unwritten.text.push_str(&kept);
        }
        unwritten.error = Some(error);
    });
}

/// The exit code of the board or the tray. Python ends with 120 when its outputs do not take the last text, for example on a full disk, and stderr then has
/// the error of stdout. `os_error_text` is `str(error)` of Python.
pub fn python_exit_code(code: u8, os_error_text: fn(&io::Error) -> String) -> u8 {
    finish();
    for stream in [Stream::Stdout, Stream::Stderr] {
        if !unwritten()[stream as usize].text.is_empty() {
            write_or_keep(stream, "");
            finish();
        }
        let error = unwritten()[stream as usize].error.take();
        if let (Stream::Stdout, Some(error)) = (stream, error) {
            let class = match error.kind() {
                io::ErrorKind::BrokenPipe => "BrokenPipeError",
                io::ErrorKind::ConnectionReset => "ConnectionResetError",
                _ => "OSError",
            };
            log_error(&format!("Exception ignored on flushing sys.stdout:\n{class}: {}", os_error_text(&error)));
        }
    }
    finish();
    if unwritten().iter().all(|unwritten| unwritten.text.is_empty()) { code } else { 120 }
}

/// `process.stdout.write(text)`: a closed pipe or a full disk ends the process with exit code 1. `runtime_text::bun` has the one of the Bridge.
///
/// The process ends inside this call, but 1.26.0 runs on to its next wait. So a caller does first what comes between the write and that wait there: a
/// write or a delete of a file, a request, or the start of a program.
pub fn write_stdout(text: &str) {
    write_or_end(Stream::Stdout, text);
}

/// `process.stderr.write(text)`
pub fn write_stderr(text: &str) {
    write_or_end(Stream::Stderr, text);
}

fn write_or_end(stream: Stream, text: &str) {
    write_or_else(stream, text, move |error| {
        // Node.js writes to a file with another call than to a pipe or a terminal.
        let message = if is_file(stream) {
            describe(error, "write", None, None).to_string()
        } else {
            call_message(&error, "write")
        };
        uncaught(Origin::Exception, "Error", &message)
    });
}

/// `process.stdout.write(text)` directly before `process.exit`, and not a `console.log` there (`log`): both runtimes exit there before they see an error, and drop the text that a full pipe
/// does not take.
pub fn write(stream: Stream, text: &str) {
    write_or_else(stream, text, |_| {});
}

/// `process.stdout.write(text)` with an own handler for the `error` event. A full pipe or socket does not stop the program: the rest of the text goes
/// out when there is room, and `on_error` can run later in another thread. A full terminal, and on Windows also a full pipe, stops it.
pub fn write_or_else(stream: Stream, text: &str, on_error: impl FnOnce(io::Error) + Send + 'static) {
    if write_log_file(text) {
        return;
    }
    #[cfg(unix)]
    if is_pipe(stream) {
        return pipe::write(stream, text, Box::new(on_error));
    }
    if let Err(error) = write_to(stream, text, FullPipe::Wait) {
        on_error(error);
    }
}

/// False without a log file.
fn write_log_file(text: &str) -> bool {
    log_file().as_mut().map(|log| log.write_all(text.as_bytes())).is_some()
}

/// What to do with the text that a full nonblocking pipe does not take. A write to a blocking one always waits.
#[derive(Clone, Copy, PartialEq)]
enum FullPipe {
    Wait,
    Drop,
}

#[cfg(unix)]
fn write_to(stream: Stream, text: &str, full_pipe: FullPipe) -> io::Result<()> {
    // The text of one call stays together, also with other threads.
    match stream {
        Stream::Stdout => write_fd(io::stdout().lock(), text.as_bytes(), full_pipe),
        Stream::Stderr => write_fd(io::stderr().lock(), text.as_bytes(), full_pipe),
    }
}

#[cfg(unix)]
fn write_at_crash(text: &str) -> io::Result<()> {
    if is_pipe(Stream::Stderr) {
        return pipe::write_at_once(Stream::Stderr, text);
    }
    pipe::with_output(Stream::Stderr, |output| write_fd(output, text.as_bytes(), FullPipe::Wait))
}

/// Not through the buffer of std, which would keep the text of a failed write for the next one.
#[cfg(unix)]
fn write_fd(output: impl std::os::fd::AsFd, mut bytes: &[u8], full_pipe: FullPipe) -> io::Result<()> {
    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::io::Errno;
    while !bytes.is_empty() {
        match rustix::io::write(&output, bytes) {
            Ok(size) => bytes = &bytes[size..],
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) if full_pipe == FullPipe::Drop => return Ok(()),
            // Another program made the pipe or the terminal nonblocking.
            Err(Errno::AGAIN) => match poll(&mut [PollFd::new(&output, PollFlags::OUT)], None) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            },
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_file(stream: Stream) -> bool {
    use std::io::IsTerminal;
    let terminal = match stream {
        Stream::Stdout => io::stdout().is_terminal(),
        Stream::Stderr => io::stderr().is_terminal(),
    };
    !terminal && !is_pipe(stream)
}

/// A pipe or a socket.
#[cfg(unix)]
fn is_pipe(stream: Stream) -> bool {
    use rustix::fs::{FileType, fstat};
    let info = match stream {
        Stream::Stdout => fstat(io::stdout()),
        Stream::Stderr => fstat(io::stderr()),
    };
    info.is_ok_and(|info| matches!(FileType::from_raw_mode(info.st_mode), FileType::Fifo | FileType::Socket))
}

/// std writes to a Windows console in UTF-16.
#[cfg(not(unix))]
fn write_to(stream: Stream, text: &str, _full_pipe: FullPipe) -> io::Result<()> {
    let mut output: Box<dyn Write> = match stream {
        Stream::Stdout => Box::new(io::stdout().lock()),
        Stream::Stderr => Box::new(io::stderr().lock()),
    };
    output.write_all(text.as_bytes())?;
    output.flush()
}

#[cfg(not(unix))]
fn write_at_crash(text: &str) -> io::Result<()> {
    write_to(Stream::Stderr, text, FullPipe::Wait)
}

// shortcut: Windows does not tell a file from a pipe here, so a full disk gives the text of a pipe; use GetFileType if that text shows up.
#[cfg(not(unix))]
fn is_file(_stream: Stream) -> bool {
    false
}

thread_local! { static CAUGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Runs work whose panic is a failed work, and not the end of the program. The hook of `start` runs before the unwinding, so this thread has a mark
/// for it during the work.
pub fn caught<T>(work: impl FnOnce() -> T) -> std::thread::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| with_mark(true, work)))
}

/// This thread does the work of a `caught` call now.
pub fn is_caught() -> bool {
    CAUGHT.get()
}

/// Runs `work` with this answer of `is_caught`, and brings the one of before back, also after a panic.
pub fn with_mark<T>(is_caught: bool, work: impl FnOnce() -> T) -> T {
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            CAUGHT.set(self.0);
        }
    }
    let _before = Before(CAUGHT.replace(is_caught));
    work()
}

/// `work` for another thread, as a part of the work that this thread does now. Each thread that a scan or an open starts needs it.
pub fn for_thread<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let is_caught = is_caught();
    move || with_mark(is_caught, work)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_write_that_fails_gives_its_error_at_once() {
        let full = File::options().write(true).open("/dev/full");
        if let Ok(full) = full {
            let error = write_fd(&full, b"text", FullPipe::Wait).unwrap_err();
            assert_eq!(describe(error, "write", None, None).to_string(), "ENOSPC: no space left on device, write");
        }
        let (reader, writer) = io::pipe().unwrap();
        rustix::io::ioctl_fionbio(&writer, true).unwrap();
        let text = vec![b'x'; 1_000_000];
        let count = std::thread::spawn(move || io::copy(&mut { reader }, &mut io::sink()).unwrap());
        write_fd(&writer, &text, FullPipe::Wait).unwrap();
        drop(writer);
        assert_eq!(count.join().unwrap(), 1_000_000);
    }

    #[test]
    fn package_root_resolves_two_levels_above_real_program_path() {
        let dir = tempfile::tempdir().unwrap();
        let real_bin = dir.path().join("pkg").join("bin");
        std::fs::create_dir_all(&real_bin).unwrap();
        let real_exe = real_bin.join("asb");
        std::fs::write(&real_exe, b"bin").unwrap();
        let link_dir = dir.path().join("links");
        std::fs::create_dir_all(&link_dir).unwrap();
        let link_exe = link_dir.join("asb");
        std::os::unix::fs::symlink(&real_exe, &link_exe).unwrap();

        let expected = std::fs::canonicalize(dir.path().join("pkg")).unwrap();
        assert_eq!(package_root_of(&real_exe).unwrap(), expected);
        assert_eq!(package_root_of(&link_exe).unwrap(), expected);

        let deleted = real_bin.join("asb (deleted)");
        assert_eq!(package_root_of(&deleted).unwrap(), dir.path().join("pkg"));
        assert!(package_root_of(Path::new("/asb")).is_err());
    }
}
