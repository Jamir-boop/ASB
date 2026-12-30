//! The `asb` commands that the board starts for Preferences and for a lost engine.
//!
//! `program` is the program with its first arguments, for example the path of `asb` from the launcher. An empty one is a board without that path.

#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(not(unix))]
use std::process::Stdio;
use std::process::{Child, ChildStdout, Command, ExitStatus};
#[cfg(unix)]
use std::sync::LazyLock;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use asb_core::platform::Platform;
use asb_core::process;
use serde_json::Value;

use super::NO_THREAD;
use super::request::{object_of, os_error_text, system_text};
use crate::logic::cards::address::local_base_url;
use crate::logic::py;
use crate::logic::row::RowRead;

const FOLLOW_TIMEOUT: Duration = Duration::from_secs(30);
/// The most bytes of the output of the follow helper, with one more to see that it is too long.
pub const FOLLOW_OUTPUT: u64 = 4097;
/// The most bytes of the JSON object of a command.
const COMMAND_OUTPUT: u64 = 65536;
/// How often to look for the end of a program that has closed its output.
const END_CHECK: Duration = Duration::from_millis(2);

/// The text of the `OSError` of `subprocess.Popen`.
fn start_error(program: &str, error: &io::Error) -> String {
    let text = system_text(error);
    match error.raw_os_error() {
        Some(code) if cfg!(windows) => format!("[WinError {code}] {text}"),
        Some(code) => format!("[Errno {code}] {text}: {}", py::repr_text(program)),
        None if error.kind() == io::ErrorKind::InvalidInput => "embedded null byte".into(),
        None => text,
    }
}

/// A program that is killed at a time limit. It also ends with this value.
struct TimedChild {
    child: Arc<Mutex<Child>>,
    /// The timer thread stops when this is closed.
    timer: Option<Sender<()>>,
    timer_thread: Option<thread::JoinHandle<bool>>,
}

/// `creationflags` of `subprocess.Popen`: on Windows, no started program has a console window.
pub fn creation_flags(platform: Platform) -> u32 {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if platform.is_windows() { CREATE_NO_WINDOW } else { 0 }
}

/// The pipes of a started program.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pipes {
    /// Of the follow helper, which has the stderr of the board
    InputAndOutput,
    /// Of a command, which has an empty input
    OutputAndError,
}

/// Starts the program with its pipes. As in `subprocess.Popen`, the empty input and the pipes come first, in this order, and their errors do not
/// name the program.
#[cfg(unix)]
fn spawn(command: &mut Command, pipes: Pipes) -> Result<Child, String> {
    use std::os::fd::OwnedFd;

    const NULL_DEVICE: &str = "/dev/null";
    let pipe = || io::pipe().map_err(|error| os_error_text(&error));
    let input = if pipes == Pipes::InputAndOutput {
        let (reader, writer) = pipe()?;
        command.stdin(reader);
        Some(OwnedFd::from(writer))
    } else {
        let empty = OpenOptions::new().read(true).write(true).open(NULL_DEVICE);
        command.stdin(empty.map_err(|error| start_error(NULL_DEVICE, &error))?);
        None
    };
    let (output, writer) = pipe()?;
    command.stdout(writer);
    let error_output = if pipes == Pipes::OutputAndError {
        let (reader, writer) = pipe()?;
        command.stderr(writer);
        Some(OwnedFd::from(reader))
    } else {
        None
    };
    let started = start(command).map_err(|error| match error.raw_os_error() {
        // shortcut: std needs a pipe of its own for the start, and Python does not for a path. With only one or two free file numbers after the
        // pipes above, the port fails here; a start with `posix_spawn` would need none.
        Some(libc::EMFILE | libc::ENFILE) => os_error_text(&error),
        _ => start_error(&command.get_program().to_string_lossy(), &error),
    });
    let mut child = started?;
    child.stdin = input.map(Into::into);
    child.stdout = Some(OwnedFd::from(output).into());
    child.stderr = error_output.map(Into::into);
    Ok(child)
}

#[cfg(not(unix))]
fn spawn(command: &mut Command, pipes: Pipes) -> Result<Child, String> {
    command.stdout(Stdio::piped());
    match pipes {
        Pipes::InputAndOutput => command.stdin(Stdio::piped()),
        Pipes::OutputAndError => command.stdin(Stdio::null()).stderr(Stdio::piped()),
    };
    process::start(command).map_err(|error| start_error(&command.get_program().to_string_lossy(), &error))
}

/// The parent of the board ignores SIGCHLD, so the system keeps no exit status. Python then takes 0 for each program, and a start here takes the
/// default action, because std panics without it.
#[cfg(unix)]
#[allow(unsafe_code)]
static KEEPS_NO_EXIT_STATUS: LazyLock<bool> = LazyLock::new(|| {
    // No used crate has a safe form of this call. A zero is a valid value for each field, and the call only writes `action`.
    let action = unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut action);
        action
    };
    action.sa_sigaction == libc::SIG_IGN
});

/// Starts the program itself or fails: the `execvp` of std gives a file with no valid format to the shell, and Python does not. A name without a
/// folder keeps the search of std, because the launcher gives a path.
#[cfg(unix)]
#[allow(unsafe_code)]
fn start(command: &mut Command) -> io::Result<Child> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;

    let mut file = None;
    if command.get_program().as_bytes().contains(&b'/') {
        let texts = [command.get_program()].into_iter().chain(command.get_args());
        let texts = texts.map(|text| CString::new(text.as_bytes())).collect::<Result<Vec<_>, _>>()?;
        // The addresses stay good, because the closure below also owns the texts.
        let list: Vec<usize> = texts.iter().map(|text| text.as_ptr() as usize).chain([0]).collect();
        file = Some((texts, list));
    }
    // A start gives SIGCHLD its default action.
    LazyLock::force(&KEEPS_NO_EXIT_STATUS);
    process::start_with(
        command,
        |command| command,
        |command| {
            process::give_no_files(command);
            if let Some((texts, list)) = file {
                // No used crate has a safe form of this call. `execv` is async-signal-safe, and the closure allocates nothing.
                unsafe {
                    command.pre_exec(move || {
                        libc::execv(texts[0].as_ptr(), list.as_ptr().cast());
                        Err(io::Error::last_os_error())
                    });
                }
            }
            command.spawn()
        },
    )
}

fn locked(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TimedChild {
    fn start(mut command: Command, pipes: Pipes, timeout: Duration) -> Result<Self, String> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(creation_flags(Platform::CURRENT));
        }
        let child = Arc::new(Mutex::new(spawn(&mut command, pipes)?));
        // It holds the ends of the program.
        drop(command);
        let (timer, stopped) = mpsc::channel::<()>();
        let timed = child.clone();
        let timer_thread = thread::Builder::new().spawn(move || {
            let is_expired = stopped.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout);
            if is_expired {
                // A program that has just ended is no error.
                let _ = locked(&timed).kill();
            }
            is_expired
        });
        let Ok(timer_thread) = timer_thread else {
            // As in the baseline, the program goes on with closed pipes. The board waits for a command, and not for the follow helper, which is
            // the only one with an input.
            let mut child = locked(&child);
            drop((child.stdout.take(), child.stderr.take()));
            if child.stdin.take().is_none() {
                let _ = child.wait();
            }
            return Err(NO_THREAD.into());
        };
        Ok(Self { child, timer: Some(timer), timer_thread: Some(timer_thread) })
    }

    fn take_stdout(&self) -> Result<ChildStdout, String> {
        locked(&self.child).stdout.take().ok_or_else(|| "The program has no output.".into())
    }

    fn kill(&self) {
        let _ = locked(&self.child).kill();
    }

    /// Waits for the end of the program. `None` when the timer ended it.
    fn wait(&mut self) -> Result<Option<ExitStatus>, String> {
        let status = loop {
            // The timer needs the lock between two checks.
            match locked(&self.child).try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => return Err(os_error_text(&error)),
            }
            thread::sleep(END_CHECK);
        };
        self.timer.take();
        let is_expired = self.timer_thread.take().is_some_and(|timer| timer.join().unwrap_or(false));
        Ok(if is_expired { None } else { Some(status) })
    }
}

/// `process.returncode`: the exit code, or the negative number of the signal that ended the program.
fn return_code(status: ExitStatus) -> i64 {
    #[cfg(unix)]
    if *KEEPS_NO_EXIT_STATUS {
        return 0;
    }
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return -i64::from(signal);
    }
    exit_code(status.code().unwrap_or(-1), Platform::CURRENT)
}

/// The exit codes of Windows have no sign: 0xC0000005 is a program that Windows ended.
pub fn exit_code(code: i32, platform: Platform) -> i64 {
    if platform.is_windows() { code.cast_unsigned().into() } else { code.into() }
}

fn command_of(program: &[String]) -> Result<Command, String> {
    let [name, first_arguments @ ..] = program else {
        return Err("ASB did not get the Node path from its launcher.".into());
    };
    let mut command = Command::new(name);
    command.args(first_arguments);
    Ok(command)
}

/// The engine address in the line of the launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineAddress {
    pub base: String,
    pub token: String,
    /// `None` when the line has no valid one (an older launcher).
    pub pid: Option<u32>,
    /// The program for `cli_json_command` and `follow_engine`, from the field `node`.
    pub program: Option<String>,
}

/// The address in a JSON line of the launcher. A person can also pipe the line in UTF-16 or with a byte order mark (Windows PowerShell).
pub fn launcher_address(line: &[u8]) -> Result<EngineAddress, String> {
    let value = py::json_loads_bytes(line).unwrap_or_default();
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let (Some(url), Some(token)) = (text("url"), text("token")) else {
        return Err("ASB did not get the engine address from its launcher.".into());
    };
    Ok(EngineAddress {
        base: local_base_url(url)?,
        token: token.into(),
        pid: process_id(&value),
        program: text("node").filter(|program| !program.is_empty()).map(str::to_owned),
    })
}

// A larger number is no PID on any system.
fn process_id(value: &Value) -> Option<u32> {
    let pid = value.get("pid").filter(|pid| py::is_int(pid))?.as_u64()?;
    u32::try_from(pid).ok().filter(|pid| *pid > 0)
}

/// What the follow helper found for the engine of this board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowReply {
    Alive,
    Quit,
    Moved { base: String, token: String, pid: u32 },
}

/// The state in the output of [`follow_engine`].
pub fn follow_reply(output: &[u8]) -> Result<FollowReply, String> {
    let is_short = (output.len() as u64) < FOLLOW_OUTPUT;
    let value = is_short.then_some(output).and_then(|output| py::json_loads_bytes(output).ok()).unwrap_or_default();
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    match (text("state"), text("url"), text("token"), process_id(&value)) {
        (Some("alive"), ..) => Ok(FollowReply::Alive),
        (Some("quit"), ..) => Ok(FollowReply::Quit),
        (Some("moved"), Some(url), Some(token), Some(pid)) => {
            Ok(FollowReply::Moved { base: local_base_url(url)?, token: token.into(), pid })
        }
        _ => Err("The follow helper sent no valid line.".into()),
    }
}

/// Runs `<program> --follow` once with the line of the old engine (its PID and token) as the input, and gives the start of its output for
/// `follow_reply`. The launcher has ended by now, so the engine discovery and its checks run in this short process.
pub fn follow_engine(program: &[String], request: &str) -> Result<Vec<u8>, String> {
    follow_engine_with_timeout(program, request, FOLLOW_TIMEOUT)
}

/// [`follow_engine`] with another time limit.
pub fn follow_engine_with_timeout(program: &[String], request: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut command = command_of(program)?;
    command.arg("--follow");
    let mut child = TimedChild::start(command, Pipes::InputAndOutput, timeout)?;
    let mut stdout = child.take_stdout()?;
    let stdin = locked(&child.child).stdin.take();
    if let Some(mut stdin) = stdin {
        // A helper that does not read its input is no error here: its output or its exit code tells more.
        let _ = stdin.write_all(format!("{request}\n").as_bytes());
    }
    let mut output = Vec::new();
    let read = (&mut stdout).take(FOLLOW_OUTPUT).read_to_end(&mut output);
    drop(stdout);
    let status = child.wait()?;
    read.map_err(|error| os_error_text(&error))?;
    match status.map(return_code) {
        None => Err(format!("The follow helper did not answer in {} s.", timeout.as_secs())),
        Some(0) => Ok(output),
        Some(code) => Err(format!("The follow helper ended with code {code}.")),
    }
}

/// Runs `<program> <area> <arguments> --json` and gives its one JSON object. `noun` names the command in the errors.
///
/// A reply can hold a secret (a URL): nothing here shows, logs, or puts it in an error. A failed command gives its one stderr line as the
/// error, unless `json_on_error` is true and its stdout is a JSON object: that object is the result.
pub fn cli_json_command(
    program: &[String],
    area: &str,
    arguments: &[&str],
    timeout: Duration,
    noun: &str,
    json_on_error: bool,
) -> Result<Value, String> {
    let mut command = command_of(program)?;
    command.arg(area).args(arguments).arg("--json");
    let mut child = TimedChild::start(command, Pipes::OutputAndError, timeout)?;
    let mut stdout = child.take_stdout()?;
    let stderr = locked(&child.child).stderr.take();
    let mut output = Vec::new();
    let read = (&mut stdout).take(COMMAND_OUTPUT + 1).read_to_end(&mut output);
    if output.len() as u64 > COMMAND_OUTPUT {
        child.kill();
        child.wait()?;
        return Err(format!("The {noun} response is too large."));
    }
    // shortcut: stderr is read after stdout, so a child with more than 64 KiB on stderr waits for the timeout; the CLI gives one line.
    let mut error = Vec::new();
    // The pipe stays open until the program ends, which can write more.
    let mut stderr = stderr.map(BufReader::new);
    if let Some(stderr) = &mut stderr {
        read.and_then(|_| stderr.take(300).read_until(b'\n', &mut error)).map_err(|error| os_error_text(&error))?;
    }
    let Some(status) = child.wait()? else {
        return Err(format!("The {noun} did not answer in {} s.", timeout.as_secs()));
    };
    let code = return_code(status);
    if let Some(result) = py::json_loads_bytes(&output).ok().and_then(object_of)
        && (json_on_error || code == 0)
    {
        return Ok(result.into());
    }
    if code == 0 {
        return Err(format!("The {noun} response is not valid."));
    }
    let error = String::from_utf8_lossy(&error);
    let error = py::strip(&error);
    Err(if error.is_empty() { format!("The {noun} command ended with code {code}.") } else { error.into() })
}

/// The time limit of `asb connector <arguments>`.
pub fn connector_timeout(arguments: &[&str]) -> Duration {
    // The CLI gives an install step up to 600 s and `tailscale funnel off` up to 30 s after its status reads.
    Duration::from_secs(match arguments {
        ["tunnel", "setup", ..] => 600,
        ["tunnel", "stop", ..] => 45,
        ["check", ..] => 15,
        _ => 10,
    })
}

/// Runs `asb connector <arguments> --json`.
pub fn connector_command(program: &[String], arguments: &[&str]) -> Result<Value, String> {
    cli_json_command(program, "connector", arguments, connector_timeout(arguments), "connector", false)
}

/// Runs `asb features <arguments> --json`. A command that fails still gives its object when it has one: the result of add or remove holds the
/// detail of the failure.
pub fn features_command(program: &[String], arguments: &[&str]) -> Result<Value, String> {
    cli_json_command(program, "features", arguments, Duration::from_secs(60), "features", true)
}

pub const FEATURE_STATES: [(&str, &str); 4] =
    [("on", "On"), ("partial", "Partly on"), ("off", "Off"), ("unavailable", "Not available")];

/// True only for the reply of `asb features list --json`: the id, name, state, detail, page, and switch of each feature.
pub fn features_valid(reply: &Value) -> bool {
    let is_feature = |item: &Value| {
        let Some(item) = item.as_object() else { return false };
        ["id", "name", "detail"].iter().all(|key| item.get(*key).is_some_and(Value::is_string))
            && FEATURE_STATES.iter().any(|(state, _)| *state == item.text("state"))
            && item.get("switch").is_some_and(Value::is_boolean)
            && item.get("page").is_some_and(|page| {
                page.is_null() || matches!(page.as_str(), Some("phone" | "ai-accounts" | "profiles" | "machines"))
            })
    };
    let Some(items) = reply.get("features").and_then(Value::as_array) else { return false };
    let has_double = |(index, item): (usize, &Value)| items[..index].iter().any(|other| other["id"] == item["id"]);
    items.iter().all(is_feature) && !items.iter().enumerate().any(has_double)
}
