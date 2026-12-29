//! The local connections of the board: the engine, its event stream, the launcher, and the `asb` command. No GTK here.

pub mod cli;
pub mod events;
pub mod launcher;
pub mod request;

use std::io;
use std::thread::{Builder, JoinHandle};

/// `str(error)` of Python when the system gives no thread
pub const NO_THREAD: &str = "can't start new thread";

/// `threading.Thread(...).start()`. The error has the line that Python prints for it.
pub fn start_thread(work: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
    Builder::new().spawn(work).map_err(|_| io::Error::other(format!("RuntimeError: {NO_THREAD}")))
}
