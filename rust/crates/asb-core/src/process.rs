//! Other programs and processes: `execFile` of Node.js, the process start times, and PowerShell.

use std::collections::HashMap;
#[cfg(unix)]
use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::Builder;
use std::time::{Duration, Instant};

use base64::prelude::{BASE64_STANDARD, Engine as _};
#[cfg(unix)]
use indexmap::IndexMap;

use crate::js;
use crate::platform::{Env, Runtime, own_env, runtime};
use crate::program::for_thread;
use crate::runtime_text::{self, CodedError, FixedError, SystemError};
use crate::text::Utf8Decoder;

/// The stdin of a program.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Input<'a> {
    /// An open pipe with no data and no end, as `execFile` has it. `execFileSync` closes it at once.
    #[default]
    Open,
    /// No data and an end at once: `stdio: ['ignore', ...]` of `execFileSync`.
    Empty,
    /// `child.stdin.end(text)`
    Text(&'a str),
}

/// The options of `execFile` that ASB uses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RunOptions<'a> {
    /// The complete environment of the program; `None` for the environment of this process (`current_env`).
    pub env: Option<&'a Env>,
    /// The working folder; `None` for the one of this process, and for `execFile` also an empty text. `execFileSync` starts nothing in an empty one.
    pub cwd: Option<&'a str>,
    pub input: Input<'a>,
    /// `stdio: [..., 'ignore']`: stderr is not read, so it has no limit and keeps nothing waiting.
    pub ignore_stderr: bool,
    /// Zero is no limit, as in Node.js.
    pub timeout: Option<Duration>,
    /// The largest stdout and the largest stderr, in bytes of the decoded text. For `ErrorForm::ExecFileSync`, the largest sum of the two, in
    /// bytes of the output.
    pub max_buffer: usize,
    /// Windows: no console window.
    pub windows_hide: bool,
    pub errors: ErrorForm,
}

/// The call of the baseline, which decides the texts and codes of a `RunError`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ErrorForm {
    /// `execFile` of Node.js.
    #[default]
    ExecFile,
    /// `execFileSync` of Node.js: a time limit and too much output have the code of the system, and the time limit is also an error for a
    /// program that ends well after it. An output over the limit keeps its last chunk.
    ExecFileSync,
    /// `execFile` in a Bridge process.
    BunExecFile,
}

impl Default for RunOptions<'_> {
    fn default() -> Self {
        Self {
            env: None,
            cwd: None,
            input: Input::Open,
            ignore_stderr: false,
            timeout: None,
            max_buffer: 1024 * 1024,
            windows_hide: false,
            errors: ErrorForm::ExecFile,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunOutput {
    pub stdout: String,
    pub stderr: String,
}

/// The error that `execFile` gives, with the output until then.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunError {
    pub message: String,
    /// The start error, for example `ENOENT`, or `ERR_CHILD_PROCESS_STDIO_MAXBUFFER`. For an exit code, see `exit_code`.
    pub code: Option<String>,
    pub exit_code: Option<i32>,
    /// The number of the signal that ended the program: 2 is `SIGINT`, 15 is `SIGTERM`.
    pub signal: Option<i32>,
    /// ASB ended the program at the time limit.
    pub killed: bool,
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

/// `execFile(program, args, options)`: runs a program without a shell and waits for its output.
pub fn run_command(program: &str, args: &[&str], options: &RunOptions) -> Result<RunOutput, RunError> {
    if let Some(message) = refused_value(program, args, options) {
        return Err(RunError { message, code: Some("ERR_INVALID_ARG_VALUE".into()), ..RunError::default() });
    }
    let lost_status = keeps_no_exit_status();
    let mut child = start_with_pipes(program, args, options).map_err(|error| {
        let code = error_code(&error);
        let message = match options.errors {
            ErrorForm::ExecFile => runtime_text::spawn_message(&error, program),
            ErrorForm::ExecFileSync => format!("spawnSync {program} {code}"),
            ErrorForm::BunExecFile => runtime_text::bun::spawn_message(&error, program),
        };
        RunError { message, code: Some(code), ..RunError::default() }
    })?;
    let deadline = options.timeout.filter(|timeout| !timeout.is_zero()).map(|timeout| Instant::now() + timeout);
    let sync = options.errors == ErrorForm::ExecFileSync;
    // An open input stays open until the program ends: without `take`, a wait for the program closes it.
    let (mut open_input, text) = match options.input {
        Input::Text(text) => (None, Some(text)),
        Input::Open if sync => (None, Some("")),
        _ => (child.stdin.take(), None),
    };
    let mut output = Output::new(options.max_buffer, options.errors);
    let (end, pipes) = exchange(&mut child, &mut open_input, text, &mut output, deadline, lost_status);
    let mut killed = !matches!(end, End::Closed);
    // A program can close its output and go on: the time limit still applies.
    let ended = match deadline {
        _ if killed => None,
        Some(deadline) => wait_until(&mut child, deadline).transpose(),
        None => Some(child.wait()),
    };
    let status = match ended {
        Some(status) => status,
        None => {
            killed = true;
            match end_and_close(&mut child, pipes, options.errors) {
                Ok(()) => {}
                Err(error) => {
                    child.stdin = open_input.take();
                    leave_running(child);
                    let code = error_code(&error);
                    let message = match options.errors {
                        ErrorForm::BunExecFile => runtime_text::describe(error, "kill", None, None).to_string(),
                        _ => runtime_text::call_message(&error, "kill"),
                    };
                    let [stdout, stderr] = output.into_texts(&end);
                    return Err(RunError { message, code: Some(code), stdout, stderr, ..RunError::default() });
                }
            }
            child.wait()
        }
    };
    let [stdout, stderr] = output.into_texts(&end);
    if lost_status {
        let FixedError { code, message } = runtime_text::bun::NO_EXIT_STATUS;
        return Err(RunError {
            message: message.into(),
            code: Some(code.into()),
            stdout,
            stderr,
            ..RunError::default()
        });
    }
    let (exit_code, signal) = status.as_ref().map_or((None, None), |status| exit_of(status, killed));
    if sync && killed {
        let code = if matches!(end, End::TooLong(_)) { "ENOBUFS" } else { "ETIMEDOUT" };
        let message = format!("spawnSync {program} {code}");
        return Err(RunError { message, code: Some(code.into()), exit_code, signal, killed: false, stdout, stderr });
    }
    if let End::TooLong(pipe) = end {
        return Err(RunError {
            message: format!("{} maxBuffer length exceeded", ["stdout", "stderr"][pipe]),
            code: Some("ERR_CHILD_PROCESS_STDIO_MAXBUFFER".into()),
            stdout,
            stderr,
            ..RunError::default()
        });
    }
    // A program that ends well after the time limit is no error, as in Node.js.
    if exit_code == Some(0) {
        return Ok(RunOutput { stdout, stderr });
    }
    let line: Vec<&str> = [program].iter().chain(args).copied().collect();
    let line_break = if stderr.is_empty() && options.errors != ErrorForm::ExecFile { "" } else { "\n" };
    let message = format!("Command failed: {}{line_break}{stderr}", line.join(" "));
    Err(RunError { message, code: None, exit_code, signal, killed, stdout, stderr })
}

/// The signal, and the end of the pipes that are still open at a limit. A program that writes after it gets SIGPIPE.
fn end_and_close(child: &mut Child, pipes: Vec<File>, errors: ErrorForm) -> io::Result<()> {
    // Not between the signal and the close, because a start can take longer than the program.
    let _starts = hold_starts();
    match errors {
        ErrorForm::ExecFile => {
            drop(pipes);
            end_process(child)
        }
        ErrorForm::ExecFileSync => {
            // The second try, after which `execFileSync` waits for the program in each case.
            let _ = end_process(child).or_else(|_| child.kill());
            drop(pipes);
            Ok(())
        }
        ErrorForm::BunExecFile => {
            end_process(child)?;
            // Bun waits some 0.1 ms here, and often sends a second signal in this time. Its callers in the Bridge (`kitty`, `ss`, `tmux`) use only
            // the output of a program that ended well, so nothing shows this.
            drop(pipes);
            Ok(())
        }
    }
}

/// The text of the `TypeError` for an empty program name or a NUL, which no system call can take. The checks have the order of Node.js.
fn refused_value(program: &str, args: &[&str], options: &RunOptions) -> Option<String> {
    let refused = |name: &str, needs: &str, value: &str| Some(runtime_text::refused_value(name, needs, value));
    const TEXT: &str = "must be a string without null bytes";
    let has_nul = |text: &&str| text.contains('\0');
    if has_nul(&program) {
        return refused("file", TEXT, program);
    }
    if program.is_empty() {
        return refused("file", "cannot be empty", program);
    }
    if let Some(index) = args.iter().position(has_nul) {
        return refused(&format!("args[{index}]"), TEXT, args[index]);
    }
    if let Some(cwd) = options.cwd.filter(has_nul) {
        let types = if runtime() == Runtime::Bun { "string or Uint8Array" } else { "string, Uint8Array, or URL" };
        return refused("options.cwd", &format!("must be a {types} without null bytes"), cwd);
    }
    options.env.into_iter().flatten().find_map(|(name, value)| {
        let bad = [name.as_str(), value].into_iter().find(has_nul)?;
        refused(&format!("options.env['{name}']"), TEXT, bad)
    })
}

fn start_with_pipes(program: &str, args: &[&str], options: &RunOptions) -> io::Result<Child> {
    let env =
        options.env.map_or_else(own_env, |env| env.iter().map(|(name, value)| (name.into(), value.into())).collect());
    let mut command = Command::new(program);
    command.args(args).env_clear().envs(&env);
    if let Some(cwd) = options.cwd.filter(|cwd| !cwd.is_empty() || options.errors == ErrorForm::ExecFileSync) {
        command.current_dir(cwd);
    }
    #[cfg(unix)]
    if options.errors == ErrorForm::BunExecFile {
        // Bun looks for the file itself.
        let file = find_program(program, options).ok_or(io::ErrorKind::NotFound)?;
        run_file(&mut command, &file, program, args, &env)?;
    }
    #[cfg(windows)]
    if options.windows_hide {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    start_with(&mut command, |command| command, |command| spawn_with_pipes(command, options))
}

/// One start at a time, as in Node.js. A new process has a copy of each open file of ASB until its `exec`: without this lock, it could hold the end
/// of an output that ASB closes at a time limit, and the program there would write into it with no error.
static STARTS: Mutex<()> = Mutex::new(());

fn hold_starts() -> MutexGuard<'static, ()> {
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until no program is between its `fork` and its `exec`, where it has a copy of each open file and socket of ASB.
pub fn wait_for_starts() {
    drop(hold_starts());
}

/// Starts a program: the one place for each start, also of a detached one. It gets the signals and files that Node.js or Bun gives. `run_command` is
/// for a program with output; `start_with` is for tokio.
///
/// In a Bridge process whose parent ignores SIGCHLD, each wait for the program gives the error ECHILD when it ends, as in Bun. The text is
/// `runtime_text::bun::NO_EXIT_STATUS`.
///
/// A script without a `#!` line runs with the shell, as in Node.js. This step is in the `execvp` of glibc and not in the one of musl.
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
    // A Bridge process, or one without `program::start`, can have an ignored SIGCHLD from its parent. Then the system keeps no exit status, and std
    // panics for a program that does not start.
    #[cfg(unix)]
    let ignored = stop_ignoring(libc::SIGCHLD);
    let started = spawn(command);
    #[cfg(unix)]
    if ignored && runtime() == Runtime::Bun {
        ignore_children();
    }
    started
}

/// A Bridge process whose parent ignores SIGCHLD.
#[cfg(unix)]
fn keeps_no_exit_status() -> bool {
    // During a start, SIGCHLD is not ignored.
    runtime() == Runtime::Bun && {
        let _starts = hold_starts();
        action_of(libc::SIGCHLD) == Some(libc::SIG_IGN)
    }
}

#[cfg(not(unix))]
fn keeps_no_exit_status() -> bool {
    false
}

/// Ignores SIGCHLD again after a start, also for a program that ended before this. A handler that tokio installed at the start stays.
#[cfg(unix)]
#[allow(unsafe_code)]
fn ignore_children() {
    use rustix::process::{WaitOptions, wait};
    if action_of(libc::SIGCHLD) == Some(libc::SIG_DFL) {
        // It installs no handler.
        unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
        while let Ok(Some(_)) = wait(WaitOptions::NOHANG) {}
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn action_of(signal: libc::c_int) -> Option<libc::sighandler_t> {
    // No used crate has a safe form of this call. It only writes `action`.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        (libc::sigaction(signal, std::ptr::null(), &mut action) == 0).then_some(action.sa_sigaction)
    }
}

/// Gives an ignored signal its default action, and tells if it was ignored. A handler stays.
#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn stop_ignoring(signal: libc::c_int) -> bool {
    let ignored = action_of(signal) == Some(libc::SIG_IGN);
    if ignored {
        // It installs no handler.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    ignored
}

/// The file that Bun finds for a program name. An empty folder in `PATH` does not count.
#[cfg(unix)]
fn find_program(program: &str, options: &RunOptions) -> Option<String> {
    use crate::platform::{Platform, current_env};
    if program.contains('/') {
        return Some(program.to_owned());
    }
    let env = options.env.cloned().unwrap_or_else(current_env);
    let search_path = env.get("PATH").map(String::as_str).filter(|path| !path.is_empty()).unwrap_or("/bin:/usr/bin");
    // Bun does not make the path simple: a script sees `/x/./program` as its own name.
    let join = |folder: &str, name: &str| format!("{}/{name}", folder.strip_suffix('/').unwrap_or(folder));
    let folders = search_path.split(crate::path::DELIMITER).filter(|folder| !folder.is_empty());
    let mut files = folders.filter_map(|folder| {
        if folder.starts_with('/') {
            return Some(join(folder, program));
        }
        // Not `path::current_dir`, which keeps its first answer: this search is no `process.cwd()`.
        let cwd = match options.cwd {
            Some(cwd) if cwd.starts_with('/') => cwd.to_owned(),
            cwd => crate::path::resolve(&crate::path::system_dir().ok()?, cwd.as_slice()),
        };
        Some(join(&join(&cwd, folder), program))
    });
    files.find(|file| crate::platform_paths::executable_file(file, Platform::CURRENT).unwrap_or(false))
}

/// The start of `execFile` in Bun, which has no shell for a script without a `#!` line. The program gets `program` as its own name.
#[cfg(unix)]
#[allow(unsafe_code)]
fn run_file(
    command: &mut Command,
    file: &str,
    program: &str,
    args: &[&str],
    env: &IndexMap<OsString, OsString>,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;

    let file = CString::new(file)?;
    let args = [program].iter().chain(args).map(|arg| CString::new(*arg)).collect::<Result<Vec<_>, _>>()?;
    let env = env.iter().map(|(name, value)| CString::new([name.as_bytes(), b"=", value.as_bytes()].concat()));
    let env = env.collect::<Result<Vec<_>, _>>()?;
    // The lists of `execve`. The addresses stay good, because the closure also owns the texts.
    let list = |texts: &[CString]| texts.iter().map(|text| text.as_ptr() as usize).chain([0]).collect::<Vec<_>>();
    let lists = [list(&args), list(&env)];
    let runtime = runtime();
    let bun_mask = (runtime == Runtime::Bun).then(crate::program::inherited_signal_mask).flatten();
    // std has only `execvp`. `execve` is async-signal-safe, and the closure allocates nothing.
    unsafe {
        command.pre_exec(move || {
            let _texts = (&args, &env);
            prepare_process(runtime, bun_mask);
            libc::execve(file.as_ptr(), lists[0].as_ptr().cast(), lists[1].as_ptr().cast());
            Err(io::Error::last_os_error())
        });
    }
    Ok(())
}

/// `stdio: 'pipe'` of Node.js: a socket pair, and a program can see the difference in `/dev/stdout`. The first end is the one of ASB.
#[cfg(unix)]
pub fn pipe_of_node() -> io::Result<(std::os::unix::net::UnixStream, Stdio)> {
    let (own, child) = std::os::unix::net::UnixStream::pair()?;
    Ok((own, std::os::fd::OwnedFd::from(child).into()))
}

/// `stdio: 'ignore'` of Node.js for an output: a program can also read the null device there.
pub fn ignored_output() -> io::Result<Stdio> {
    #[cfg(unix)]
    return std::fs::File::options().read(true).write(true).open("/dev/null").map(Stdio::from);
    #[cfg(not(unix))]
    Ok(Stdio::null())
}

/// `spawn` with the three `pipe`s of Node.js.
#[cfg(unix)]
fn spawn_with_pipes(command: &mut Command, options: &RunOptions) -> io::Result<Child> {
    use std::os::fd::OwnedFd;

    let ((stdin, child_stdin), (stdout, child_stdout), (stderr, child_stderr)) =
        (pipe_of_node()?, pipe_of_node()?, pipe_of_node()?);
    let (empty_input, no_stderr) = (options.input == Input::Empty, options.ignore_stderr);
    command.stdin(if empty_input { Stdio::null() } else { child_stdin }).stdout(child_stdout);
    command.stderr(if no_stderr { ignored_output()? } else { child_stderr });
    let mut child = command.spawn()?;
    child.stdin = (!empty_input).then(|| OwnedFd::from(stdin).into());
    child.stdout = Some(OwnedFd::from(stdout).into());
    child.stderr = (!no_stderr).then(|| OwnedFd::from(stderr).into());
    // The end of `command` closes the ends of the program.
    Ok(child)
}

#[cfg(not(unix))]
fn spawn_with_pipes(command: &mut Command, options: &RunOptions) -> io::Result<Child> {
    let stdin = if options.input == Input::Empty { Stdio::null() } else { Stdio::piped() };
    let stderr = if options.ignore_stderr { Stdio::null() } else { Stdio::piped() };
    command.stdin(stdin).stdout(Stdio::piped()).stderr(stderr).spawn()
}

/// The signals and files of a new program. It also makes std use `execvp`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn prepare_child(command: &mut Command) {
    let runtime = runtime();
    let bun_mask = (runtime == Runtime::Bun).then(crate::program::inherited_signal_mask).flatten();
    // `prepare_process` is async-signal-safe.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, move || {
            prepare_process(runtime, bun_mask);
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn prepare_child(_command: &mut Command) {}

/// Runs in the new process between `fork` and `exec`, where only async-signal-safe calls are allowed. It allocates nothing and takes no lock.
#[cfg(unix)]
#[allow(unsafe_code)]
fn prepare_process(runtime: Runtime, bun_mask: Option<libc::sigset_t>) {
    // No used crate has a safe form of these calls for this moment.
    unsafe {
        // A signal that ASB ignores (`nohup`) or blocks would stay so. In Bun, a blocked one does. The numbers of libuv: the ones above belong to the
        // C library. The call fails for SIGKILL and SIGSTOP.
        for number in 1..32 {
            libc::signal(number, libc::SIG_DFL);
        }
        if runtime == Runtime::Node {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        } else if let Some(mask) = bun_mask {
            libc::pthread_sigmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut());
        }
    }
    // Files that ASB got from its own parent stay with ASB. The loop of libuv ends at the first closed number above 15. Bun gives no file at all.
    match runtime {
        Runtime::Node => close_files_at_exec(15),
        Runtime::Bun => close_each_file_at_exec(),
    }
}

/// The program gets no file above stderr: the rule of Bun, and of `subprocess.Popen` in the Python board.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn give_no_files(command: &mut Command) {
    // `close_each_file_at_exec` is async-signal-safe.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, || {
            close_each_file_at_exec();
            Ok(())
        });
    }
}

/// Runs between `fork` and `exec`, as `prepare_process`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn close_each_file_at_exec() {
    if close_all_at_exec() {
        return;
    }
    // It only writes `limit`.
    let limit = unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
        limit.rlim_cur
    };
    // shortcut: a file that ASB inherits with a number above 65,535 stays open on Linux before 5.11 and on macOS; walk to the limit if a parent has so
    // many files. The limit there can be 1,000 times larger.
    close_files_at_exec(limit.min(1 << 16) as libc::c_int);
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

/// Windows has no signals: Node.js gives the one of its own `kill`.
#[cfg(not(unix))]
fn exit_of(status: &ExitStatus, killed: bool) -> (Option<i32>, Option<i32>) {
    if killed { (None, Some(15)) } else { (status.code(), None) }
}

/// The text of stdout and of stderr.
struct Output {
    texts: [String; 2],
    lengths: [usize; 2],
    decoders: [Utf8Decoder; 2],
    limit: usize,
    /// `execFileSync` counts the bytes and decodes them only at the end.
    errors: ErrorForm,
    bytes: [Vec<u8>; 2],
    /// The chunk that is over the limit. Its copy waits until after the signal, which must reach a program that ends directly after its last write.
    last: Vec<u8>,
}

/// Why the read of the output ended.
enum End {
    /// The program closed both pipes and took its input.
    Closed,
    TimeLimit,
    /// The pipe with this index is over the limit.
    TooLong(usize),
}

impl Output {
    fn new(limit: usize, errors: ErrorForm) -> Self {
        Self {
            texts: Default::default(),
            lengths: [0; 2],
            decoders: Default::default(),
            limit,
            errors,
            bytes: Default::default(),
            last: Vec::new(),
        }
    }

    /// The most bytes of the next read of a pipe that gave `length` bytes until now. `execFileSync` fills one buffer after the other, so its last
    /// chunk over the limit is never longer than the rest of a buffer.
    fn room(&self) -> fn(usize) -> usize {
        if self.errors == ErrorForm::ExecFileSync { |length| CHUNK - length % CHUNK } else { |_| CHUNK }
    }

    /// Adds the first `size` bytes of `buffer`; 0 is the end of the pipe. At an error, `buffer` can be empty.
    fn add(&mut self, pipe: usize, buffer: &mut Vec<u8>, size: usize) -> Result<(), End> {
        if self.errors == ErrorForm::ExecFileSync {
            self.lengths[pipe] += size;
            if self.lengths.iter().sum::<usize>() > self.limit {
                buffer.truncate(size);
                self.last = std::mem::take(buffer);
                return Err(End::TooLong(pipe));
            }
            self.bytes[pipe].extend_from_slice(&buffer[..size]);
            return Ok(());
        }
        let chunk = &buffer[..size];
        let decoder = &mut self.decoders[pipe];
        let text = if chunk.is_empty() { decoder.finish() } else { decoder.push(chunk) };
        let room = self.limit - self.lengths[pipe];
        self.lengths[pipe] += text.len();
        if text.len() <= room {
            self.texts[pipe].push_str(&text);
            return Ok(());
        }
        // As in Node.js: the length is in bytes, and the cut is in UTF-16 units.
        self.texts[pipe].push_str(&js::utf16_slice(&text, 0, Some(room as isize)));
        Err(End::TooLong(pipe))
    }

    fn into_texts(mut self, end: &End) -> [String; 2] {
        if let End::TooLong(pipe) = end {
            self.bytes[*pipe].append(&mut self.last);
        }
        match self.errors {
            ErrorForm::ExecFileSync => self.bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            _ => self.texts,
        }
    }
}

/// The same size as a read of Node.js.
const CHUNK: usize = 64 * 1024;

/// How often to look for the end of the program where the system cannot tell it.
const END_CHECK: Duration = Duration::from_millis(10);

/// Reads both output pipes and writes the input at the same time, so that no full pipe stops the program. When the program ends, its input
/// closes at once: a child of the program can still wait for it, and keep an output open. With `lost_status`, the end of the program is also the end
/// of the read. It also gives the pipes that are still open.
#[cfg(unix)]
fn exchange(
    child: &mut Child,
    open_input: &mut Option<ChildStdin>,
    input: Option<&str>,
    output: &mut Output,
    deadline: Option<Instant>,
    lost_status: bool,
) -> (End, Vec<File>) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    #[cfg(target_os = "linux")]
    use rustix::process::Pid;
    use std::os::fd::OwnedFd;

    let mut pipes = [child.stdout.take().map(OwnedFd::from), child.stderr.take().map(OwnedFd::from)]
        .map(|pipe| pipe.map(File::from));
    let mut writer = input.and_then(|text| Some((child.stdin.take()?, text.as_bytes())));
    if let Some((stdin, _)) = &writer {
        // A write must not wait: the program can wait for a read of its output.
        let _ = rustix::io::ioctl_fionbio(stdin, true);
    }
    #[cfg(target_os = "linux")]
    let ended = rustix::process::pidfd_open(Pid::from_child(child), rustix::process::PidfdFlags::empty()).ok();
    // macOS, and Linux before 5.3.
    #[cfg(not(target_os = "linux"))]
    let ended: Option<OwnedFd> = None;
    let room = output.room();
    let mut buffer = vec![0; CHUNK];
    let mut has_ended = false;
    let end = 'exchange: loop {
        if pipes.iter().all(Option::is_none) && writer.is_none() {
            break End::Closed;
        }
        let mut left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        if left == Some(Duration::ZERO) {
            break End::TimeLimit;
        }
        let needs_end = lost_status || open_input.is_some() || writer.is_some();
        if needs_end && ended.is_none() {
            left = Some(left.map_or(END_CHECK, |left| left.min(END_CHECK)));
        }
        let mut waiting = Vec::with_capacity(4);
        waiting.extend(pipes.iter().flatten().map(|pipe| PollFd::new(pipe, PollFlags::IN)));
        waiting.extend(writer.iter().map(|(stdin, _)| PollFd::new(stdin, PollFlags::OUT)));
        waiting.extend(ended.iter().filter(|_| needs_end).map(|ended| PollFd::new(ended, PollFlags::IN)));
        let left = left.and_then(|left| Timespec::try_from(left).ok());
        match poll(&mut waiting, left.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(_) => break End::Closed,
        }
        let mut has_output = false;
        let mut ready = waiting.iter().map(|pipe| !pipe.revents().is_empty()).collect::<Vec<_>>().into_iter();
        for (index, place) in pipes.iter_mut().enumerate() {
            let Some(pipe) = place else { continue };
            if ready.next() != Some(true) {
                continue;
            }
            has_output = true;
            let size = match pipe.read(&mut buffer[..room(output.bytes[index].len())]) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result.unwrap_or(0),
            };
            if let Err(end) = output.add(index, &mut buffer, size) {
                break 'exchange end;
            }
            if size == 0 {
                *place = None;
            }
        }
        if let Some((stdin, rest)) = &mut writer
            && ready.next() == Some(true)
        {
            match stdin.write(rest) {
                Ok(size) => *rest = &rest[size..],
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                // The program does not read its input to the end.
                Err(_) => *rest = &[],
            }
            if rest.is_empty() {
                writer = None;
            }
        }
        // The program ended before this `poll`, so there is no later output of it.
        if lost_status && has_ended && !has_output {
            break End::Closed;
        }
        // An error is also an end: another part of the process took the exit status.
        if needs_end && !matches!(child.try_wait(), Ok(None)) {
            has_ended = true;
            // With `lost_status`, a child of the program must not answer to a closed input before the last read.
            if !lost_status {
                *open_input = None;
                writer = None;
            }
        }
    };
    if matches!(end, End::Closed) {
        return (end, Vec::new());
    }
    let input = writer.map(|(stdin, _)| File::from(OwnedFd::from(stdin)));
    (end, pipes.into_iter().flatten().chain(input).collect())
}

/// Windows cannot wait for several pipes at once, so each one has a thread, which also closes it.
#[cfg(not(unix))]
fn exchange(
    child: &mut Child,
    open_input: &mut Option<ChildStdin>,
    input: Option<&str>,
    output: &mut Output,
    deadline: Option<Instant>,
    _lost_status: bool,
) -> (End, Vec<File>) {
    use std::sync::mpsc;

    let room = output.room();
    let (sender, receiver) = mpsc::channel();
    // Without a thread, the program ends with an error as at its time limit.
    const NO_THREAD: (End, Vec<File>) = (End::TimeLimit, Vec::new());
    let pipes: [Option<Box<dyn Read + Send>>; 2] =
        [child.stdout.take().map(|pipe| Box::new(pipe) as _), child.stderr.take().map(|pipe| Box::new(pipe) as _)];
    for (index, pipe) in pipes.into_iter().enumerate() {
        let sender = sender.clone();
        let read = move || {
            let Some(mut pipe) = pipe else { return };
            let mut buffer = vec![0; CHUNK];
            let mut length = 0;
            loop {
                let size = pipe.read(&mut buffer[..room(length)]).unwrap_or(0);
                length += size;
                if sender.send((index, buffer[..size].to_vec())).is_err() || size == 0 {
                    return;
                }
            }
        };
        if Builder::new().spawn(for_thread(read)).is_err() {
            return NO_THREAD;
        }
    }
    drop(sender);
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        let text = text.to_owned();
        // A program that does not read its input to the end is no error.
        let write = move || drop(stdin.write_all(text.as_bytes()));
        if Builder::new().spawn(for_thread(write)).is_err() {
            return NO_THREAD;
        }
    }
    loop {
        let left = deadline.map_or(Duration::MAX, |deadline| deadline.saturating_duration_since(Instant::now()));
        if left.is_zero() {
            return (End::TimeLimit, Vec::new());
        }
        if open_input.is_some() && !matches!(child.try_wait(), Ok(None)) {
            *open_input = None;
        }
        match receiver.recv_timeout(if open_input.is_some() { left.min(END_CHECK) } else { left }) {
            Ok((index, mut chunk)) => {
                let size = chunk.len();
                if let Err(end) = output.add(index, &mut chunk, size) {
                    return (end, Vec::new());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return (End::Closed, Vec::new()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// SIGTERM, as `child.kill()` in Node.js. A program that has just ended is no error, also when the system has already removed it (ESRCH: the parent of
/// a Bridge process ignores SIGCHLD). With EPERM (an opener that became a program of another user), the
/// runtimes give the error of `kill` at once and do not wait: see `leave_running`.
#[cfg(unix)]
pub(crate) fn end_process(child: &mut Child) -> io::Result<()> {
    // The PID of a program that has ended can belong to another one.
    if !matches!(child.try_wait(), Ok(None)) {
        return Ok(());
    }
    match rustix::process::kill_process(rustix::process::Pid::from_child(child), rustix::process::Signal::TERM) {
        Err(rustix::io::Errno::SRCH) => Ok(()),
        result => Ok(result?),
    }
}

#[cfg(not(unix))]
pub(crate) fn end_process(child: &mut Child) -> io::Result<()> {
    child.kill()
}

/// For a program that ASB may not end: nobody waits for it, and a thread takes its exit status when it ends.
pub(crate) fn leave_running(child: Child) {
    let child = Arc::new(Mutex::new(child));
    let own = child.clone();
    let wait = move || {
        let mut child = own.lock().unwrap_or_else(PoisonError::into_inner);
        let input = child.stdin.take();
        let _ = child.wait();
        drop(input);
    };
    if Builder::new().spawn(for_thread(wait)).is_err() {
        // Its input stays open without a thread too, and the system takes the exit status when ASB ends.
        std::mem::forget(child);
    }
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
            .or_else(|| bun_errno_name(number).filter(|_| runtime() == Runtime::Bun))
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
    pid_error(pid).is_none()
}

/// The `error.code` of `process.kill(pid, 0)`: `ESRCH` when there is no such process, `EPERM` when it lives but this user may not signal it,
/// and `None` when it lives.
#[cfg(unix)]
pub fn pid_error(pid: u32) -> Option<String> {
    let Ok(number) = i32::try_from(pid) else { return Some("ERR_INVALID_ARG_TYPE".into()) };
    // PID 0 is the own process group, which can always get a signal.
    let pid = rustix::process::Pid::from_raw(number)?;
    rustix::process::test_kill_process(pid).err().map(|error| error_code(&error.into()))
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn pid_error(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_TERMINATE,
    };
    if pid == 0 {
        // The own process, as in libuv.
        return None;
    }
    // std has no call for a process that it did not start. The handle is checked, used once, and closed; these are the rights that
    // Node.js asks for.
    let alive = unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION, 0, pid);
        if handle.is_null() {
            let error = io::Error::last_os_error();
            let ended = error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
            return Some(if ended { "ESRCH".into() } else { error_code(&error) });
        }
        let mut code = 0;
        let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        CloseHandle(handle);
        alive
    };
    (!alive).then(|| "ESRCH".into())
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
    use super::{CHUNK, End, ErrorForm, Output, windows_error_name};

    /// `execFileSync` only counts the bytes before its signal: a copy or a decoding of the last chunk takes so long that a program that ends directly
    /// after its last write gets no signal.
    #[test]
    fn a_chunk_over_the_limit_of_exec_file_sync_is_not_copied_before_the_signal() {
        let mut output = Output::new(5, ErrorForm::ExecFileSync);
        let mut buffer = b"aa\xc3".to_vec();
        buffer.resize(CHUNK, b'x');
        assert!(output.add(0, &mut buffer, 3).is_ok());
        buffer[..3].copy_from_slice(b"\xa9bb");
        let place = buffer.as_ptr();
        let end = output.add(0, &mut buffer, 3).unwrap_err();
        assert_eq!((output.last.as_ptr(), output.last.len(), output.bytes[0].len()), (place, 3, 3));
        assert!(matches!(end, End::TooLong(0)));
        assert_eq!(output.into_texts(&end), ["aaébb", ""]);
    }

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
