//! The ported tests of `bridge/test`, one module for each baseline test file, and the comparisons with the baseline modules. One program for all of
//! them keeps the link time short.
// Many tests need Unix sockets, so their helpers have no use on Windows.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

mod support;

mod agy_host;
mod app_server;
mod approval;
#[cfg(unix)]
mod bridge;
mod bridge_db;
#[cfg(unix)]
mod bridge_oracle;
mod claude_input;
#[cfg(unix)]
mod codex_oracle;
mod delivery;
mod desktop;
mod engine;
mod guard;
mod manifest;
mod mcode;
mod mcp;
mod oracle;
#[cfg(unix)]
mod outbox;
mod pi_host;
mod platform;
mod protocol;
mod relay_pure;
mod skills;
#[cfg(unix)]
mod sockets;
#[cfg(unix)]
mod terminal_host_oracle;
#[cfg(unix)]
mod terminal_mcp;
mod tools;
#[cfg(unix)]
mod transport_cases;
#[cfg(unix)]
mod trust;
mod waits;
#[cfg(unix)]
mod wire;
