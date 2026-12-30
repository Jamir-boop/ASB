//! Other programs and processes: the start of each one, `run_command`, the process start times, and PowerShell.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::Builder;
use std::time::{Duration, Instant};

use base64::prelude::{BASE64_STANDARD, Engine as _};

use crate::platform::{Env, own_env};
use crate::program::for_thread;
use crate::runtime_text::{CodedError, SystemError, uninterrupted};

/// The stdin of a program.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Input<'a> {
    /// No data and an end at once.
    #[default]
    Empty,
    Text(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RunOptions<'a> {
    /// The complete environment of the program; `None` for the environment of this process (`current_env`).
    pub env: Option<&'a Env>,
    /// The working folder; `None` or an empty text for the one of this process.
    pub cwd: Option<&'a str>,
    pub input: Input<'a>,
    /// stderr is not read, so it has no limit and keeps nothing waiting.
    pub ignore_stderr: bool,
    /// `None` or zero is no limit.
    pub timeout: Option<Duration>,
    /// The largest stdout and the largest stderr, in bytes.
    pub max_buffer: usize,
    /// Windows: no console window.
    pub windows_hide: bool,
}

impl Default for RunOptions<'_> {
    fn default() -> Self {
        Self {
            env: None,
            cwd: None,
            input: Input::Empty,
            ignore_stderr: false,
            timeout: None,
            max_buffer: 1024 * 1024,
            windows_hide: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunOutput {
    pub stdout: String,
    pub stderr: String,
}

/// How a program that did not end well ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunEnd {
    /// With an exit code other than 0, or with a signal.
    #[default]
    Failed,
    /// There is no such program or folder.
    NotFound,
    NotStarted,
    /// ASB ended it.
    TimeLimit,
    /// ASB ended it, because its output was over the limit.
    TooMuchOutput,
}

/// The error of `run_command`, with the output until then. The message never has the arguments or the input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunError {
    pub message: String,
    pub end: RunEnd,
    pub exit_code: Option<i32>,
    /// The number of the signal that ended the program: 2 is `SIGINT`, 15 is `SIGTERM`. Windows has none.
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl fmt::Display for RunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RunError {}

/// Runs a program. `run_command` is the real one; tests give their own.
pub type Runner<'a> = &'a (dyn Fn(&str, &[&str], &RunOptions) -> Result<RunOutput, RunError> + Sync);

/// The text for a program that did not start.
pub fn start_text(program: &str, error: &io::Error) -> String {
    format!("Cannot start {program}: {error}")
}

/// Runs a program without a shell and waits for its output.
///
/// A program that ends well after the time limit is no error: kitty can have typed a message, and an error would send it a second time.
pub fn run_command(program: &str, args: &[&str], options: &RunOptions) -> Result<RunOutput, RunError> {
    let not_started = |error: io::Error| {
        let end = if error.kind() == io::ErrorKind::NotFound { RunEnd::NotFound } else { RunEnd::NotStarted };
        RunError { message: start_text(program, &error), end, ..RunError::default() }
    };
    let mut child = start_with_pipes(program, args, options).map_err(not_started)?;
    let deadline = options.timeout.filter(|timeout| !timeout.is_zero()).map(|timeout| Instant::now() + timeout);
    let chunks = match exchange(&mut child, options.input) {
        Ok(chunks) => chunks,
        Err(error) => {
            let _ = end_process(&mut child);
            leave_running(child);
            return Err(not_started(error));
        }
    };
    let mut output = [Vec::new(), Vec::new()];
    let mut limit = collect(&chunks, &mut output, deadline, options.max_buffer);
    // A program can close its output and go on: the time limit still applies.
    let ended = match deadline {
        _ if limit.is_some() => None,
        Some(deadline) => wait_until(&mut child, deadline).transpose(),
        None => Some(child.wait()),
    };
    let status = match ended {
        Some(status) => status,
        None => {
            let end = *limit.get_or_insert(RunEnd::TimeLimit);
            // Too much output closes the pipes. The time limit does not: a last write to a closed pipe would end the program with a signal.
            let late_chunks = (end == RunEnd::TimeLimit).then_some(chunks);
            if let Err(error) = end_process(&mut child) {
                leave_running(child);
                let message = format!("Cannot end {program}: {error}");
                let [stdout, stderr] = output.map(text_of);
                return Err(RunError { message, end, stdout, stderr, ..RunError::default() });
            }
            let status = child.wait();
            if let Some(chunks) = late_chunks {
                // The pipes are at their end now, unless a child of the program still has them.
                let end = Instant::now() + Duration::from_millis(100);
                collect(&chunks, &mut output, Some(end), options.max_buffer);
            }
            status
        }
    };
    let [stdout, stderr] = output.map(text_of);
    let end = limit.unwrap_or_default();
    let (exit_code, signal) = status.as_ref().map_or((None, None), |status| exit_of(status, limit.is_some()));
    if exit_code == Some(0) && end != RunEnd::TooMuchOutput {
        return Ok(RunOutput { stdout, stderr });
    }
    let message = match end {
        RunEnd::TimeLimit => format!("{program} did not end in time."),
        RunEnd::TooMuchOutput => format!("{program} gave too much output."),
        _ => {
            let reason = match (stderr.trim(), exit_code, signal) {
                ("", Some(code), _) => format!("exit code {code}"),
                ("", _, Some(signal)) => format!("signal {signal}"),
                ("", ..) => status.map_or_else(|error| error.to_string(), |status| status.to_string()),
                (text, ..) => text.to_owned(),
            };
            format!("{program} failed: {reason}")
        }
    };
    Err(RunError { message, end, exit_code, signal, stdout, stderr })
}

fn text_of(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

fn start_with_pipes(program: &str, args: &[&str], options: &RunOptions) -> io::Result<Child> {
    let mut command = Command::new(program);
    command.args(args).env_clear();
    match options.env {
        Some(env) => command.envs(env),
        None => command.envs(own_env()),
    };
    if let Some(cwd) = options.cwd.filter(|cwd| !cwd.is_empty()) {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    if options.windows_hide {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.stdin(if options.input == Input::Empty { Stdio::null() } else { Stdio::piped() });
    command.stdout(Stdio::piped()).stderr(if options.ignore_stderr { Stdio::null() } else { Stdio::piped() });
    start(&mut command)
}

/// One start at a time. A new process has a copy of each open file and socket of ASB until its `exec` (`wait_for_starts`).
static STARTS: Mutex<()> = Mutex::new(());

fn hold_starts() -> MutexGuard<'static, ()> {
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until no program is between its `fork` and its `exec`, where it has a copy of each open file and socket of ASB.
pub fn wait_for_starts() {
    drop(hold_starts());
}

/// Starts a program: the one place for each start, also of a detached one. It gets the usual signals and none of the open files of ASB. `run_command`
/// is for a program with output; `start_with` is for tokio.
///
/// A script without a `#!` line runs with the shell. This step is in the `execvp` of glibc and not in the one of musl.
pub fn start(command: &mut Command) -> io::Result<Child> {
    start_with(command, |command| command, Command::spawn)
}

/// `start` for another type: `start_with(&mut command, tokio::process::Command::as_std_mut, tokio::process::Command::spawn)`.
pub fn start_with<C, T>(
    command: &mut C,
    as_std: impl FnOnce(&mut C) -> &mut Command,
    spawn: impl FnOnce(&mut C) -> io::Result<T>,
) -> io::Result<T> {
    prepare_child(as_std(command));
    let _starts = hold_starts();
    // ASB can have an ignored SIGCHLD from its parent. Then the system keeps no exit status, and std panics for a program that does not start.
    #[cfg(unix)]
    stop_ignoring(libc::SIGCHLD);
    spawn(command)
}

/// Gives an ignored signal its default action. A handler stays.
#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn stop_ignoring(signal: libc::c_int) {
    // No used crate has a safe form of these calls. The first one only writes `action`, and the second one installs no handler.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(signal, std::ptr::null(), &mut action) == 0 && action.sa_sigaction == libc::SIG_IGN {
            libc::signal(signal, libc::SIG_DFL);
        }
    }
}

/// The signals and files of a new program. It also makes std use `execvp`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn prepare_child(command: &mut Command) {
    // `prepare_process` is async-signal-safe.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, || {
            prepare_process();
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn prepare_child(_command: &mut Command) {}

/// Runs in the new process between `fork` and `exec`, where only async-signal-safe calls are allowed. It allocates nothing and takes no lock.
#[cfg(unix)]
#[allow(unsafe_code)]
fn prepare_process() {
    // No used crate has a safe form of these calls for this moment.
    unsafe {
        // A signal that ASB ignores (`nohup`) or blocks would stay so. The numbers above 31 belong to the C library. The call fails for SIGKILL and
        // SIGSTOP.
        for number in 1..32 {
            libc::signal(number, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
    }
    // Files that ASB got from its own parent stay with ASB.
    if !close_all_at_exec() {
        close_files_at_exec(15);
    }
}

/// The files from 3 to `last`, and the open ones directly after it.
#[cfg(unix)]
#[allow(unsafe_code)]
fn close_files_at_exec(last: libc::c_int) {
    let mut file = 3;
    // It only changes flags.
    while unsafe { libc::fcntl(file, libc::F_SETFD, libc::FD_CLOEXEC) } == 0 || file <= last {
        file += 1;
    }
}

/// `close_range` for each file above stderr. False on a system without it: Linux before 5.11, and macOS.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn close_all_at_exec() -> bool {
    const CLOEXEC: libc::c_uint = 4; // CLOSE_RANGE_CLOEXEC
    // Not the function of glibc, which is newer than the oldest system of ASB. It only changes flags.
    unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOEXEC) == 0 }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn close_all_at_exec() -> bool {
    false
}

/// The exit code, or the signal that ended the program.
#[cfg(unix)]
fn exit_of(status: &ExitStatus, _killed: bool) -> (Option<i32>, Option<i32>) {
    use std::os::unix::process::ExitStatusExt;
    (status.code(), status.signal())
}

/// Windows gives a program that ASB ended the exit code 1, which is not its own one.
#[cfg(not(unix))]
fn exit_of(status: &ExitStatus, killed: bool) -> (Option<i32>, Option<i32>) {
    (status.code().filter(|code| !killed || *code == 0), None)
}

/// Reads both output pipes and writes the input at the same time, so that no full pipe stops the program. Each pipe has a thread, which also closes it.
/// The result gives the parts of stdout (0) and stderr (1), and its end is the end of both.
fn exchange(child: &mut Child, input: Input) -> io::Result<Receiver<(usize, Vec<u8>)>> {
    let (sender, chunks) = channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] =
        [child.stdout.take().map(|pipe| Box::new(pipe) as _), child.stderr.take().map(|pipe| Box::new(pipe) as _)];
    for (index, pipe) in pipes.into_iter().enumerate() {
        let (Some(mut pipe), sender) = (pipe, sender.clone()) else { continue };
        let read = move || {
            let mut buffer = vec![0; 64 * 1024];
            while let Ok(size @ 1..) = uninterrupted(|| pipe.read(&mut buffer)) {
                if sender.send((index, buffer[..size].to_vec())).is_err() {
                    return;
                }
            }
        };
        Builder::new().spawn(for_thread(read))?;
    }
    if let Input::Text(text) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        let text = text.to_owned();
        // A program that does not read its input to the end is no error.
        Builder::new().spawn(for_thread(move || drop(stdin.write_all(text.as_bytes()))))?;
    }
    Ok(chunks)
}

/// Fills `output` until both pipes end (`None`) or until a limit, with at most `largest` bytes of each one.
fn collect(
    chunks: &Receiver<(usize, Vec<u8>)>,
    output: &mut [Vec<u8>; 2],
    deadline: Option<Instant>,
    largest: usize,
) -> Option<RunEnd> {
    loop {
        let left = deadline.map_or(Duration::MAX, |deadline| deadline.saturating_duration_since(Instant::now()));
        if left.is_zero() {
            return Some(RunEnd::TimeLimit);
        }
        match chunks.recv_timeout(left) {
            Ok((index, chunk)) => {
                let bytes = &mut output[index];
                let room = largest - bytes.len();
                bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if chunk.len() > room {
                    return Some(RunEnd::TooMuchOutput);
                }
            }
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// SIGTERM. A program that has just ended is no error. With EPERM (an opener that became a program of another user), do not wait: see `leave_running`.
#[cfg(unix)]
pub(crate) fn end_process(child: &mut Child) -> io::Result<()> {
    // The PID of a program that has ended can belong to another one.
    if !matches!(child.try_wait(), Ok(None)) {
        return Ok(());
    }
    Ok(rustix::process::kill_process(rustix::process::Pid::from_child(child), rustix::process::Signal::TERM)?)
}

#[cfg(not(unix))]
pub(crate) fn end_process(child: &mut Child) -> io::Result<()> {
    child.kill()
}

/// For a program that ASB may not end: nobody waits for it, and a thread takes its exit status when it ends. Without a thread, the system takes it
/// when ASB ends.
pub(crate) fn leave_running(mut child: Child) {
    let _ = Builder::new().spawn(for_thread(move || child.wait()));
}

pub(crate) fn wait_until(child: &mut Child, deadline: Instant) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// `error.code` of Node.js, and an empty text for an error that has none (`io::Error::other` with a text of ASB). An error of the system that libuv
/// does not name gives `Unknown system error -122` (here EDQUOT), which is also the code in the message of Node.js. Bun has its name.
pub fn error_code(error: &io::Error) -> String {
    if let Some(inner) = error.get_ref() {
        if let Some(error) = inner.downcast_ref::<SystemError>() {
            return error.code.clone();
        }
        if let Some(error) = inner.downcast_ref::<CodedError>() {
            return error.code.into();
        }
    }
    if let Some(number) = error.raw_os_error() {
        #[cfg(unix)]
        return errno_name(number)
            .or_else(|| bun_errno_name(number).filter(|_| crate::platform::runtime() == crate::platform::Runtime::Bun))
            // An account or name service module can give each number: -5 is `Unknown system error 5`.
            .map_or_else(|| format!("Unknown system error {}", -i64::from(number)), str::to_owned);
        #[cfg(not(unix))]
        return windows_error_name(number).into();
    }
    use io::ErrorKind;
    // An error that Rust code made.
    let code = match error.kind() {
        ErrorKind::NotFound => "ENOENT",
        ErrorKind::InvalidFilename => "ENAMETOOLONG",
        ErrorKind::PermissionDenied => "EACCES",
        ErrorKind::AlreadyExists => "EEXIST",
        ErrorKind::NotADirectory => "ENOTDIR",
        ErrorKind::IsADirectory => "EISDIR",
        ErrorKind::DirectoryNotEmpty => "ENOTEMPTY",
        ErrorKind::StorageFull => "ENOSPC",
        ErrorKind::ReadOnlyFilesystem => "EROFS",
        ErrorKind::ConnectionRefused => "ECONNREFUSED",
        ErrorKind::ConnectionReset => "ECONNRESET",
        ErrorKind::AddrInUse => "EADDRINUSE",
        ErrorKind::BrokenPipe => "EPIPE",
        ErrorKind::TimedOut => "ETIMEDOUT",
        ErrorKind::WouldBlock => "EAGAIN",
        // A socket path that is too long.
        ErrorKind::InvalidInput => "EINVAL",
        _ if error.get_ref().is_some() => "",
        _ => "UNKNOWN",
    };
    code.into()
}

/// The names of libuv (`util.getSystemErrorName`).
#[cfg(unix)]
fn errno_name(number: i32) -> Option<&'static str> {
    macro_rules! names {
        ($($(#[$system:meta])* $errno:ident $name:literal,)*) => {
            &[$($(#[$system])* (rustix::io::Errno::$errno, $name),)*]
        };
    }
    const NAMES: &[(rustix::io::Errno, &str)] = names! {
        TOOBIG "E2BIG",
        ACCESS "EACCES",
        ADDRINUSE "EADDRINUSE",
        ADDRNOTAVAIL "EADDRNOTAVAIL",
        AFNOSUPPORT "EAFNOSUPPORT",
        AGAIN "EAGAIN",
        ALREADY "EALREADY",
        BADF "EBADF",
        BUSY "EBUSY",
        CANCELED "ECANCELED",
        CONNABORTED "ECONNABORTED",
        CONNREFUSED "ECONNREFUSED",
        CONNRESET "ECONNRESET",
        DESTADDRREQ "EDESTADDRREQ",
        EXIST "EEXIST",
        FAULT "EFAULT",
        FBIG "EFBIG",
        #[cfg(target_os = "macos")]
        FTYPE "EFTYPE",
        HOSTDOWN "EHOSTDOWN",
        HOSTUNREACH "EHOSTUNREACH",
        ILSEQ "EILSEQ",
        INTR "EINTR",
        INVAL "EINVAL",
        IO "EIO",
        ISCONN "EISCONN",
        ISDIR "EISDIR",
        LOOP "ELOOP",
        MFILE "EMFILE",
        MLINK "EMLINK",
        MSGSIZE "EMSGSIZE",
        NAMETOOLONG "ENAMETOOLONG",
        NETDOWN "ENETDOWN",
        NETUNREACH "ENETUNREACH",
        NFILE "ENFILE",
        NOBUFS "ENOBUFS",
        NODATA "ENODATA",
        NODEV "ENODEV",
        NOENT "ENOENT",
        NOEXEC "ENOEXEC",
        NOMEM "ENOMEM",
        #[cfg(target_os = "linux")]
        NONET "ENONET",
        NOPROTOOPT "ENOPROTOOPT",
        NOSPC "ENOSPC",
        NOSYS "ENOSYS",
        NOTCONN "ENOTCONN",
        NOTDIR "ENOTDIR",
        NOTEMPTY "ENOTEMPTY",
        NOTSOCK "ENOTSOCK",
        NOTSUP "ENOTSUP",
        NOTTY "ENOTTY",
        NXIO "ENXIO",
        OVERFLOW "EOVERFLOW",
        PERM "EPERM",
        PIPE "EPIPE",
        PROTO "EPROTO",
        PROTONOSUPPORT "EPROTONOSUPPORT",
        PROTOTYPE "EPROTOTYPE",
        RANGE "ERANGE",
        #[cfg(target_os = "linux")]
        REMOTEIO "EREMOTEIO",
        ROFS "EROFS",
        SHUTDOWN "ESHUTDOWN",
        SOCKTNOSUPPORT "ESOCKTNOSUPPORT",
        SPIPE "ESPIPE",
        SRCH "ESRCH",
        TIMEDOUT "ETIMEDOUT",
        TXTBSY "ETXTBSY",
        #[cfg(target_os = "linux")]
        UNATCH "EUNATCH",
        XDEV "EXDEV",
    };
    NAMES.iter().find(|(errno, _)| errno.raw_os_error() == number).map(|(_, name)| *name)
}

/// The names of Bun that libuv does not have, for the errors that a file call or a wait for a program can give.
#[cfg(unix)]
fn bun_errno_name(number: i32) -> Option<&'static str> {
    use rustix::io::Errno;
    // shortcut: Bun also names 64 errors that no file system and no wait gives; add one here if its number shows up.
    match Errno::try_from_raw_os_error(number)? {
        Errno::CHILD => Some("ECHILD"),
        Errno::DQUOT => Some("EDQUOT"),
        Errno::STALE => Some("ESTALE"),
        #[cfg(target_os = "linux")]
        Errno::UCLEAN => Some("EUCLEAN"),
        _ => None,
    }
}

/// The names of libuv for the error numbers of Windows (`uv_translate_sys_error`).
#[cfg(any(windows, test))]
fn windows_error_name(number: i32) -> &'static str {
    match number {
        208 => "E2BIG",
        // An app execution alias, and a program that needs elevation.
        740 | 1920 | 10013 => "EACCES",
        1227 | 10048 => "EADDRINUSE",
        10049 => "EADDRNOTAVAIL",
        10047 => "EAFNOSUPPORT",
        10035 => "EAGAIN",
        10037 => "EALREADY",
        6 | 1004 => "EBADF",
        32 | 33 | 231 => "EBUSY",
        995 | 10004 => "ECANCELED",
        1113 => "ECHARSET",
        1236 | 10053 => "ECONNABORTED",
        1225 | 10061 => "ECONNREFUSED",
        64 | 10054 => "ECONNRESET",
        80 | 183 => "EEXIST",
        998 | 10014 => "EFAULT",
        193 => "EFTYPE",
        1232 | 10065 => "EHOSTUNREACH",
        13 | 87 | 122 | 10022 | 10046 => "EINVAL",
        23 | 31 | 110 | 156 | 205 | 1101..=1104 | 1106 | 1111 | 1117 | 1129 | 1165 | 1166 | 1393 => "EIO",
        10056 => "EISCONN",
        1 => "EISDIR",
        1921 => "ELOOP",
        4 | 10024 => "EMFILE",
        10040 => "EMSGSIZE",
        206 => "ENAMETOOLONG",
        1231 | 10051 => "ENETUNREACH",
        10055 => "ENOBUFS",
        2 | 3 | 15 | 123 | 126 | 161 | 203 | 4392 | 11001 | 11004 => "ENOENT",
        8 | 14 => "ENOMEM",
        39 | 82 | 112 | 277 | 1100 => "ENOSPC",
        2250 | 10057 => "ENOTCONN",
        // A folder read of a file, where libuv has its own check.
        267 => "ENOTDIR",
        145 => "ENOTEMPTY",
        10038 => "ENOTSOCK",
        50 | 10045 => "ENOTSUP",
        109 => "EOF",
        5 | 1314 => "EPERM",
        230 | 232 | 233 | 10058 => "EPIPE",
        10043 => "EPROTONOSUPPORT",
        19 => "EROFS",
        10044 => "ESOCKTNOSUPPORT",
        121 | 10060 => "ETIMEDOUT",
        17 => "EXDEV",
        _ => "UNKNOWN",
    }
}

/// The process exists and this user may signal it: `process.kill(pid, 0)` does not throw.
pub fn pid_alive(pid: u32) -> bool {
    pid_state(pid) == PidState::Lives
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PidState {
    /// This user may signal it.
    Lives,
    /// It lives, but it is not for this user.
    Denied,
    Gone,
}

#[cfg(unix)]
pub fn pid_state(pid: u32) -> PidState {
    let Ok(number) = i32::try_from(pid) else { return PidState::Gone };
    // PID 0 is the own process group, which can always get a signal.
    let Some(pid) = rustix::process::Pid::from_raw(number) else { return PidState::Lives };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => PidState::Lives,
        Err(rustix::io::Errno::SRCH) => PidState::Gone,
        Err(_) => PidState::Denied,
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn pid_state(pid: u32) -> PidState {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_TERMINATE,
    };
    if pid == 0 {
        // The own process, as on the other systems.
        return PidState::Lives;
    }
    // std has no call for a process that it did not start. The handle is checked, used once, and closed.
    let lives = unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION, 0, pid);
        if handle.is_null() {
            let error = io::Error::last_os_error();
            let ended = error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
            return if ended { PidState::Gone } else { PidState::Denied };
        }
        let mut code = 0;
        let lives = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        CloseHandle(handle);
        lives
    };
    if lives { PidState::Lives } else { PidState::Gone }
}

/// `process.ppid` at this moment: the parent can end before this process.
#[cfg(unix)]
pub fn parent_pid() -> u32 {
    std::os::unix::process::parent_id()
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn parent_pid() -> u32 {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    // std has no call for the parent. As libuv does it: the list of the processes has the parent of each one. The list is checked and closed.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut parent = 0;
        let mut has_entry = Process32FirstW(list, &mut entry) != 0;
        while has_entry {
            if entry.th32ProcessID == std::process::id() {
                parent = entry.th32ParentProcessID;
                break;
            }
            has_entry = Process32NextW(list, &mut entry) != 0;
        }
        CloseHandle(list);
        parent
    }
}

/// The kernel start time (field 22 of `/proc/<pid>/stat`) of a process of this user that is not a zombie. `None` on a system
/// without `/proc`.
#[cfg(unix)]
pub fn process_start(pid: u32) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let folder = format!("/proc/{pid}");
    if std::fs::metadata(&folder).ok()?.uid() != rustix::process::getuid().as_raw() {
        return None;
    }
    let text = std::fs::read(format!("{folder}/stat")).ok()?;
    let text = String::from_utf8_lossy(&text);
    let mut fields = text.rsplit(") ").next()?.split(' ');
    match fields.next() {
        Some("Z") => None,
        _ => fields.nth(18).map(str::to_owned),
    }
}

#[cfg(not(unix))]
pub fn process_start(_pid: u32) -> Option<String> {
    None
}

/// Runs a PowerShell script. PowerShell 5.1 drops the double quotes of a native argument, so the script goes as UTF-16LE base64.
pub fn powershell(script: &str, run: Runner) -> Result<String, RunError> {
    let script = format!("$ProgressPreference='SilentlyContinue';{script}");
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let options = RunOptions {
        timeout: Some(Duration::from_secs(2)),
        max_buffer: 4096,
        windows_hide: true,
        ..RunOptions::default()
    };
    let command = BASE64_STANDARD.encode(bytes);
    run("powershell.exe", &["-NoProfile", "-NonInteractive", "-EncodedCommand", &command], &options)
        .map(|output| output.stdout)
}

const START_CHECK_MS: i64 = 60_000;

#[derive(Clone)]
struct KnownStart {
    at_ms: i64,
    /// Empty while the first caller asks PowerShell; the others wait for its answer.
    ticks: Arc<OnceLock<Option<String>>>,
}

impl KnownStart {
    fn is_pending_or_new(&self, now_ms: i64) -> bool {
        self.ticks.get().is_none() || now_ms - self.at_ms < START_CHECK_MS
    }
}

static WINDOWS_STARTS: LazyLock<Mutex<HashMap<u32, KnownStart>>> = LazyLock::new(Mutex::default);

fn windows_starts() -> MutexGuard<'static, HashMap<u32, KnownStart>> {
    WINDOWS_STARTS.lock().expect("no code panics with this lock")
}

/// Drops each old answer of `windows_process_start`, so that it does not count again after the clock went back.
pub fn drop_old_windows_starts(now_ms: i64) {
    windows_starts().retain(|_, known| known.is_pending_or_new(now_ms));
}

/// The creation time (FILETIME) of a live Windows process, asked at most once in 60 s for each PID.
/// `is_alive` is `pid_alive` and `run` is `run_command` outside tests.
pub fn windows_process_start(pid: u32, is_alive: impl Fn(u32) -> bool, run: Runner, now_ms: i64) -> Option<String> {
    if pid <= 1 || !is_alive(pid) {
        return None;
    }
    // shortcut: a PID reused within 60 s can show a dead process as live; check the start each scan if that shows up.
    let known = {
        let mut starts = windows_starts();
        match starts.get(&pid).filter(|known| known.is_pending_or_new(now_ms)) {
            Some(known) => known.clone(),
            None => {
                let known = KnownStart { at_ms: now_ms, ticks: Arc::default() };
                starts.insert(pid, known.clone());
                known
            }
        }
    };
    let ticks = known.ticks.get_or_init(|| {
        let script = format!(
            "$x = Get-CimInstance Win32_Process -Filter \"ProcessId={pid}\" -ErrorAction Stop\nif ($x) {{ $x.CreationDate.ToFileTimeUtc() }}"
        );
        let stdout = powershell(&script, run).ok()?;
        let ticks = crate::js::trim(&stdout);
        let valid = stdout.starts_with(ticks)
            && (1..=20).contains(&ticks.len())
            && ticks.bytes().all(|byte| byte.is_ascii_digit());
        valid.then(|| ticks.to_owned())
    });
    if ticks.is_none() {
        // A failed or slow lookup is not kept: the next scan asks again.
        let mut starts = windows_starts();
        if starts.get(&pid).is_some_and(|current| Arc::ptr_eq(&current.ticks, &known.ticks)) {
            starts.remove(&pid);
        }
    }
    ticks.clone()
}

/// `randomBytes(size).toString('hex')`
pub fn random_hex(size: usize) -> String {
    let mut bytes = vec![0; size];
    getrandom::fill(&mut bytes).expect("the system has a random source");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `randomUUID()`
pub fn random_uuid() -> String {
    let mut hex = random_hex(16).into_bytes();
    hex[12] = b'4';
    hex[16] = b"89ab"[usize::from(hex[16] % 4)];
    let hex = String::from_utf8_lossy(&hex);
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

#[cfg(test)]
mod tests {
    use super::windows_error_name;

    /// No baseline test: some rows of the table of libuv that callers of the baseline compare.
    #[test]
    fn a_windows_error_has_the_name_of_libuv() {
        for (number, name) in [
            (2, "ENOENT"),
            (3, "ENOENT"),
            (5, "EPERM"),
            // A PATH folder with a quote, and a network folder that is not there.
            (123, "ENOENT"),
            (161, "ENOENT"),
            (53, "UNKNOWN"),
            (67, "UNKNOWN"),
            (32, "EBUSY"),
            (145, "ENOTEMPTY"),
            (183, "EEXIST"),
            (1920, "EACCES"),
            (10061, "ECONNREFUSED"),
            (99_999, "UNKNOWN"),
        ] {
            assert_eq!(windows_error_name(number), name, "{number}");
        }
    }
}
