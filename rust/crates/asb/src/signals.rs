//! `process.once` for SIGTERM and SIGINT.

use std::future::pending;
use std::io;

#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};
#[cfg(windows)]
use tokio::signal::windows::{CtrlC as Signal, ctrl_c};

/// The signals that ask ASB to stop. Each comes one time; a second equal one ends the process by itself.
pub struct StopSignals {
    /// Windows has none.
    terminate: Option<Signal>,
    interrupt: Option<Signal>,
}

impl StopSignals {
    #[cfg(unix)]
    pub fn new() -> io::Result<Self> {
        let (terminate, interrupt) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
        Ok(Self { terminate: Some(terminate), interrupt: Some(interrupt) })
    }

    /// Windows ends the process at a Ctrl+C that has no receiver.
    #[cfg(windows)]
    pub fn new() -> io::Result<Self> {
        Ok(Self { terminate: None, interrupt: Some(ctrl_c()?) })
    }

    /// The name of the next signal.
    pub async fn next(&mut self) -> &'static str {
        tokio::select! {
            () = first(&mut self.terminate) => {
                #[cfg(unix)]
                use_default_action(libc::SIGTERM);
                "SIGTERM"
            }
            () = first(&mut self.interrupt) => {
                #[cfg(unix)]
                use_default_action(libc::SIGINT);
                "SIGINT"
            }
        }
    }
}

async fn first(signal: &mut Option<Signal>) {
    match signal {
        Some(receiver) => {
            receiver.recv().await;
            *signal = None;
        }
        None => pending().await,
    }
}

/// tokio keeps its handler until the process ends.
#[cfg(unix)]
#[allow(unsafe_code)]
fn use_default_action(signal: libc::c_int) {
    // It installs no handler, and no used crate has a safe form of this call.
    unsafe { libc::signal(signal, libc::SIG_DFL) };
}
