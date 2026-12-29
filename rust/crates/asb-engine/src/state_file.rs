//! The writes of the state files with a fixed temporary name (`pending.json`, `board-sync.json`).

use std::io;
use std::rc::Rc;

pub use asb_core::machine_update::{rename, replace_state_file};
use asb_core::program::for_thread;
use tokio::sync::Mutex;
use tokio::task::{spawn_blocking, spawn_local};

/// `<file>.<process ID>.tmp`
pub fn temporary_of(file: &str) -> String {
    format!("{file}.{}.tmp", std::process::id())
}

/// The writes of one file: one after the other, in the order of the calls. A write that fails does not stop the next one.
#[derive(Clone, Default)]
pub(crate) struct Writes(Rc<Mutex<()>>);

impl Writes {
    /// Runs `write` on a blocking thread, then `done`, also when the caller goes away.
    pub(crate) async fn run(
        &self,
        write: impl FnOnce() -> io::Result<()> + Send + 'static,
        done: impl FnOnce(io::Result<()>) + 'static,
    ) {
        let (turns, write) = (self.0.clone(), for_thread(write));
        let task = spawn_local(async move {
            let _turn = turns.lock().await;
            done(spawn_blocking(write).await.unwrap_or_else(|error| Err(io::Error::other(error))));
        });
        // An error here is a `done` that panicked or the end of the program.
        let _ = task.await;
    }
}
