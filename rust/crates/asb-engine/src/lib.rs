//! The ASB engine: HTTP server, switchboard, phone gateway, machine group, relay, and connector.

pub mod activity;
mod binder;
pub mod board;
pub mod board_sync;
pub mod connector;
pub mod coverage;
mod error;
pub mod gateway;
pub mod group;
pub mod http;
pub mod instance;
pub mod load;
pub mod open;
mod ordered;
pub mod pending;
pub mod questions;
pub mod relay;
pub mod saved_list;
pub mod server;
pub mod snapshot;
pub mod sounds;
pub mod sources;
pub mod state_file;
pub mod status;
pub mod targets;
mod tasks;
pub mod update;
pub mod usage;
pub mod wake;
pub mod watch_paths;
pub mod watchers;
pub mod wiring;

use asb_core::runtime_text::SystemCall as _;

pub use error::HttpError;

/// The runtime of each async program. tokio ends the program when it has no thread for `spawn_blocking` and the system gives none. So, as in Node.js,
/// the first threads start with the program and stay: at least one, and as many as Node.js has when the system is not slow.
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    const THREADS_OF_NODE: usize = 4;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_keep_alive(std::time::Duration::MAX)
        .build()
        .with_call("start of tokio")?;
    for _ in 0..THREADS_OF_NODE {
        runtime.spawn_blocking(|| ());
    }
    Ok(runtime)
}
