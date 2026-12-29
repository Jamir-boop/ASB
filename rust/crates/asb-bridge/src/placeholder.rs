//! One placeholder process for each registered session: a registry row of Claude needs its own living PID.

use std::io;
use std::process::Stdio;

use asb_core::path::{basename, join};
use asb_core::platform::{Env, Platform};
use asb_core::process::start_with;
use asb_core::runtime_text::bun::spawn_message;
use tokio::process::{Child, Command};

/// Each of these programs ends at the end of its stdin, so it ends with this process.
pub fn placeholder_command(platform: Platform, env: &Env) -> Vec<String> {
    if platform.is_windows() {
        let system = env.get("SystemRoot").map_or("C:\\Windows", String::as_str);
        return vec![join(&[system, "System32", "findstr.exe"]), "x".into()];
    }
    // From PATH: NixOS has no `/usr/bin/cat`, and macOS has it only in `/bin`.
    vec!["cat".into()]
}

/// Starts a placeholder with the environment `env`. Its stdin stays open as long as the result.
pub fn spawn_placeholder(command: &[String], env: &Env) -> io::Result<Child> {
    let (program, arguments) = command.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    let mut start = Command::new(program);
    start.args(arguments).env_clear().envs(env);
    start.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    // A parent with no console gives a console program its own window, and the user would end the placeholder with it.
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
        start.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    start_with(&mut start, Command::as_std_mut, Command::spawn).map_err(|error| {
        // The search on PATH found no file: an error with no number of the system.
        let is_search = error.kind() == io::ErrorKind::NotFound && basename(program) == program;
        let error = if is_search { io::ErrorKind::NotFound.into() } else { error };
        io::Error::new(error.kind(), spawn_message(&error, program))
    })
}
