//! The tests of the `Tray` class run the program on a private bus. A program with `refused` gets a seccomp filter that makes
//! `prctl(PR_SET_PDEATHSIG)` fail.
#![cfg(unix)]

mod bus;
mod logic;
mod probe;
mod start;
mod tray;

use std::sync::LazyLock;

use serde_json::Value;

static TABLE: LazyLock<Value> = LazyLock::new(|| {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-start-tray.json");
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});
