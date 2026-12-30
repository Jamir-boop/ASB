//! One program for the Bridge tests keeps the link time short.
// Many tests need Unix sockets, so their helpers have no use on Windows.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

mod support;

mod agy_host;
mod app_server;
mod approval;
#[cfg(unix)]
mod bridge;
mod bridge_db;
mod claude_input;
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
mod terminal_host;
#[cfg(unix)]
mod terminal_mcp;
mod tools;
#[cfg(unix)]
mod transport_cases;
#[cfg(unix)]
mod trust;
mod waits;
