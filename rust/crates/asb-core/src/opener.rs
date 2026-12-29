//! Opens a session link with the opener of the system (`src/session-opener.mjs`).

use std::borrow::Cow;
use std::fmt;
use std::io;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::opencode_app::open_code_rune_link;
use crate::platform::{Env, Platform, env_text};
use crate::process::{end_process, ignored_output, leave_running, start, wait_until};
use crate::runtime_text::{call_message, spawn_message};

/// An open that failed, with the text for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenError(pub String);

impl fmt::Display for OpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for OpenError {}

/// A program and its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramCall {
    pub command: String,
    pub args: Vec<String>,
}

impl ProgramCall {
    fn new(command: &str, args: &[&str]) -> Self {
        Self { command: command.to_owned(), args: args.iter().map(|arg| (*arg).to_owned()).collect() }
    }
}

/// `^[A-Za-z][A-Za-z0-9+.-]*:[A-Za-z0-9/?=._:~-]*$`. cmd parses & | ^ % < > and quotes in its command line, so a Windows link may use only
/// plain URL characters.
fn is_windows_safe_url(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.starts_with(|char: char| char.is_ascii_alphabetic())
            && scheme.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
            && rest.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/?=._:~-".contains(&byte))
    })
}

pub fn open_command_for_url(url: &str, platform: Platform) -> Result<ProgramCall, OpenError> {
    match platform {
        Platform::MacOs => Ok(ProgramCall::new("open", &[url])),
        Platform::Windows if !is_windows_safe_url(url) => {
            Err(OpenError("This session link cannot open on Windows.".to_owned()))
        }
        Platform::Windows => Ok(ProgramCall::new("cmd", &["/c", "start", "", url])),
        Platform::Linux => Ok(ProgramCall::new("xdg-open", &[url])),
    }
}

/// Under systemd, a started app gets its own scope, so it does not keep asb.service running.
pub fn scoped_command(command: &str, args: &[&str], env: &Env, platform: Platform) -> ProgramCall {
    if platform != Platform::Linux || env_text(env, "INVOCATION_ID").is_empty() {
        return ProgramCall::new(command, args);
    }
    let scope = ["--user", "--scope", "--collect", "--quiet", "--", command];
    ProgramCall::new("systemd-run", &[&scope, args].concat())
}

/// The Linux opener environment of one open: `env` without a token, or a copy of it plus the xdg-activation token in both variables. The
/// app switches its window with this token.
pub fn opener_env<'a>(activation_token: &str, env: &'a Env, platform: Platform) -> Cow<'a, Env> {
    let mut env = Cow::Borrowed(env);
    if platform == Platform::Linux && !activation_token.is_empty() {
        for name in ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"] {
            env.to_mut().insert(name.to_owned(), activation_token.to_owned());
        }
    }
    env
}

/// The options of one opener call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenerOptions<'a> {
    /// Zero is no limit, as in Node.js.
    pub timeout: Option<Duration>,
    /// Empty for none, and always empty on another system than Linux.
    pub activation_token: &'a str,
}

/// Starts an opener. `run_opener` is the real one; tests give their own.
pub type RunOpener<'a> = &'a (dyn Fn(&str, &[&str], &OpenerOptions) -> Result<(), OpenError> + Sync);

/// Runs an opener with `env` (`current_env()` outside tests) and waits for its end. An opener can start a long-running app that inherits
/// its stdio: ignored output has no pipe to keep the open waiting. The scope keeps the environment of the caller.
pub fn run_opener(command: &str, args: &[&str], options: &OpenerOptions, env: &Env) -> Result<(), OpenError> {
    let env = opener_env(options.activation_token, env, Platform::CURRENT);
    let scoped = scoped_command(command, args, &env, Platform::CURRENT);
    let mut process = Command::new(&scoped.command);
    process.args(&scoped.args).env_clear().envs(&*env);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let failed = |error: io::Error| OpenError(spawn_message(&error, &scoped.command));
    process.stdin(Stdio::null()).stdout(ignored_output().map_err(failed)?).stderr(ignored_output().map_err(failed)?);
    let child = start(&mut process).map_err(failed)?;
    let (status, killed) = wait(child, options.timeout).map_err(|(call, error)| match call {
        "kill" => OpenError(call_message(&error, call)),
        _ => failed(error),
    })?;
    end_text(status, killed, Platform::CURRENT)
        .map_or(Ok(()), |end| Err(OpenError(format!("{command} failed ({end})."))))
}

/// Waits for the end. At the time limit the process gets SIGTERM once; the flag tells if it got it. An error has the name of its call.
fn wait(mut child: Child, timeout: Option<Duration>) -> Result<(ExitStatus, bool), (&'static str, io::Error)> {
    let failed = |error| ("wait", error);
    let Some(timeout) = timeout.filter(|timeout| !timeout.is_zero()) else {
        return Ok((child.wait().map_err(failed)?, false));
    };
    if let Some(status) = wait_until(&mut child, Instant::now() + timeout).map_err(failed)? {
        return Ok((status, false));
    }
    if let Err(error) = end_process(&mut child) {
        leave_running(child);
        return Err(("kill", error));
    }
    Ok((child.wait().map_err(failed)?, true))
}

/// The signal or the exit code of a failed opener, as Node.js names them. Windows has no signals: Node.js gives the one of its own `kill`.
fn end_text(status: ExitStatus, killed: bool, platform: Platform) -> Option<String> {
    if killed && platform.is_windows() {
        return Some("SIGTERM".to_owned());
    }
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return signal_name(signal).map(str::to_owned);
    }
    status.code().filter(|code| *code != 0).map(|code| format!("exit code {code}"))
}

/// The name of a signal that can end a process. For one without a name (a real-time signal) Node.js gives the exit code 0, so the open
/// counts as done.
#[cfg(unix)]
fn signal_name(signal: i32) -> Option<&'static str> {
    use rustix::process::Signal;
    Some(match Signal::from_named_raw(signal)? {
        Signal::HUP => "SIGHUP",
        Signal::INT => "SIGINT",
        Signal::QUIT => "SIGQUIT",
        Signal::ILL => "SIGILL",
        Signal::TRAP => "SIGTRAP",
        Signal::ABORT => "SIGABRT",
        Signal::BUS => "SIGBUS",
        Signal::FPE => "SIGFPE",
        Signal::KILL => "SIGKILL",
        Signal::USR1 => "SIGUSR1",
        Signal::SEGV => "SIGSEGV",
        Signal::USR2 => "SIGUSR2",
        Signal::PIPE => "SIGPIPE",
        Signal::ALARM => "SIGALRM",
        Signal::TERM => "SIGTERM",
        #[cfg(target_os = "linux")]
        Signal::STKFLT => "SIGSTKFLT",
        Signal::XCPU => "SIGXCPU",
        Signal::XFSZ => "SIGXFSZ",
        Signal::VTALARM => "SIGVTALRM",
        Signal::PROF => "SIGPROF",
        Signal::IO => "SIGIO",
        #[cfg(target_os = "linux")]
        Signal::POWER => "SIGPWR",
        Signal::SYS => "SIGSYS",
        _ => return None,
    })
}

/// The token goes to the one opener call (Linux only).
fn open_link(link: &str, platform: Platform, run: RunOpener, activation_token: &str) -> Result<(), OpenError> {
    let call = open_command_for_url(link, platform)?;
    let args: Vec<&str> = call.args.iter().map(String::as_str).collect();
    let activation_token = if platform == Platform::Linux { activation_token } else { "" };
    run(&call.command, &args, &OpenerOptions { timeout: Some(Duration::from_secs(5)), activation_token })
}

/// Opens an OpenCode session in the app of `scheme` (empty for no app), and gives the `method` of the result. The only link that a system
/// opener gets from an OpenCode row is the session link of the ID on the found OpenCode app scheme. `external_id` is as in
/// `open_code_rune_link`.
pub fn open_thread_in_rune(
    external_id: &str,
    scheme: &str,
    platform: Platform,
    run: RunOpener,
    activation_token: &str,
) -> Result<&'static str, OpenError> {
    let link = open_code_rune_link(scheme, external_id)
        .ok_or_else(|| OpenError("OpenCode cannot open one session from a link.".to_owned()))?;
    open_link(&link, platform, run, activation_token)?;
    Ok("opencode-rune")
}

/// Opens a Codex session with its link, and gives the `method` of the result.
pub fn open_thread_in_codex(
    app_deep_link: &str,
    platform: Platform,
    run: RunOpener,
    activation_token: &str,
) -> Result<&'static str, OpenError> {
    if app_deep_link.is_empty() {
        return Err(OpenError("Thread is missing a Codex deep link".to_owned()));
    }
    open_link(app_deep_link, platform, run, activation_token)?;
    Ok("codex-deeplink")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TerminateProcess` of libuv gives the exit code 1, and Node.js then gives its own signal. This status is the exit code 1 on both.
    #[test]
    fn an_opener_that_asb_ends_on_windows_has_the_signal_of_node_and_not_its_exit_code() {
        #[cfg(unix)]
        let status: ExitStatus = std::os::unix::process::ExitStatusExt::from_raw(1 << 8);
        #[cfg(windows)]
        let status: ExitStatus = std::os::windows::process::ExitStatusExt::from_raw(1);
        let end = |killed, platform| end_text(status, killed, platform).unwrap();
        assert_eq!(end(true, Platform::Windows), "SIGTERM");
        assert_eq!(end(false, Platform::Windows), "exit code 1");
        // A Linux opener that takes the signal and ends in its own way.
        assert_eq!(end(true, Platform::Linux), "exit code 1");
    }
}
