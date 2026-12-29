//! The engine side of the message relay between machines (plan 9.6, 9.7, 16; `src/machine-relay.mjs`): the relay body checks, the supervisor of the
//! relay program, the peer lists of the members, and the handlers of the member and loopback relay routes.

pub mod checks;
pub mod homes;
pub mod outbox;
mod process;
mod routes;
mod supervisor;

pub use process::{EndSignal, RelayCommand, RelayProcess, start_relay};
pub use routes::{ExactSend, MemberRelay, OnDemandSession};
pub use supervisor::*;
