//! The relay program: where it is, its start, and its first line.

use std::any::Any;
use std::io;
use std::process::Stdio;
use std::time::Duration;

use asb_core::js::{self, Lossless, utf16_len};
use asb_core::machine_group::text_of;
use asb_core::platform::Env;
use asb_core::process::start_with;
use asb_core::program::own_program;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::unbounded_channel;

use super::checks::has_keys;
use crate::usage::LocalFuture;

const MAX_FIRST_LINE: usize = 4_096;

/// The relay program of an install (R-16: 2.0.0 runs its own binary and never reports `no-bun`).
pub(super) enum RelayProgram {
    Missing,
    Found { program: String, args: Vec<String> },
}

/// The program, its arguments, and if it is there. Runs the own `asb` binary with `bridge-process relay`.
pub(super) fn relay_program(has_placeholder: impl FnOnce() -> io::Result<bool>) -> io::Result<RelayProgram> {
    if !has_placeholder()? {
        return Ok(RelayProgram::Missing);
    }
    let program = own_program()?
        .to_str()
        .ok_or_else(|| io::Error::other("The path of this program is not valid UTF-8."))?
        .to_owned();
    Ok(RelayProgram::Found { program, args: vec!["bridge-process".into(), "relay".into()] })
}

/// What the supervisor starts. The environment has the source token of the engine, so it has no `Debug`.
pub struct RelayCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Env,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndSignal {
    Term,
    Kill,
}

/// A relay that runs.
pub struct RelayProcess {
    /// The input. It closes when this goes away.
    pub input: Box<dyn Any>,
    pub output: Box<dyn AsyncRead + Unpin>,
    /// The exit code; `None` when a signal ended the process.
    pub exit: LocalFuture<Option<i32>>,
    /// Nothing happens after the exit.
    pub signal: Box<dyn Fn(EndSignal)>,
}

/// `spawn` with `stdio: ['pipe', 'pipe', 'inherit']`
pub fn start_relay(relay: &RelayCommand) -> io::Result<RelayProcess> {
    let mut command = Command::new(&relay.program);
    command.args(&relay.args).env_clear().envs(&relay.env);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    let mut child = start_with(&mut command, Command::as_std_mut, Command::spawn)?;
    let pipes = child.stdin.take().zip(child.stdout.take());
    let (input, output) = pipes.ok_or_else(|| io::Error::other("The relay has no pipes."))?;
    let (sender, mut signals) = unbounded_channel();
    let exit = Box::pin(async move {
        loop {
            tokio::select! {
                status = child.wait() => return status.ok().and_then(|status| status.code()),
                Some(signal) = signals.recv() => send_signal(&mut child, signal),
            }
        }
    });
    // The task of the exit is gone only after the exit.
    let signal = Box::new(move |signal| sender.send(signal).unwrap_or_default());
    Ok(RelayProcess { input: Box::new(input), output: Box::new(output), exit, signal })
}

/// The process still has its ID, because nobody took its exit status yet.
fn send_signal(child: &mut Child, signal: EndSignal) {
    #[cfg(unix)]
    if signal == EndSignal::Term {
        let pid = child.id().and_then(|pid| rustix::process::Pid::from_raw(pid.cast_signed()));
        if let Some(pid) = pid {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
        return;
    }
    // Windows has only this way to end a process.
    let _ = (signal, child.start_kill());
}

/// The first line of the output, or empty after the time limit or the end of the output.
pub(super) async fn first_line(output: &mut (impl AsyncRead + Unpin), limit: Duration) -> String {
    let line = async {
        let (mut text, mut part) = (Vec::new(), vec![0; 64 * 1024]);
        loop {
            match output.read(&mut part).await {
                Ok(count @ 1..) => text.extend_from_slice(&part[..count]),
                _ => return String::new(),
            }
            if let Some(end) = text.iter().position(|byte| *byte == b'\n') {
                return String::from_utf8_lossy(&text[..end]).into_owned();
            }
            if utf16_len(&String::from_utf8_lossy(&text)) > MAX_FIRST_LINE {
                return String::new();
            }
        }
    };
    tokio::time::timeout(limit, line).await.unwrap_or_default()
}

/// Where the relay listens. The token never goes into a log or an error, so it has no `Debug`.
#[derive(Clone)]
pub(super) struct RelayServer {
    pub port: u16,
    pub token: String,
}

/// `{ port, token }` of the first line.
pub(super) fn parse_line(line: &str) -> Option<RelayServer> {
    let value = js::read_lossless(line).ok().filter(|value| has_keys(value, &["port", "token"], &[]))?;
    let port = match value.get("port") {
        Some(Lossless::Number(port)) if port.fract() == 0.0 && (1.0..=65_535.0).contains(port) => *port as u16,
        _ => return None,
    };
    let is_token =
        |token: &String| token.len() == 64 && token.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    Some(RelayServer { port, token: text_of(value.get("token")).filter(is_token)? })
}
