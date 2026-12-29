//! Tests with the real `asb` as a program: whole lives of the engine, the window launcher, and the commands. Each has a temporary home, a free
//! port, and made-up programs.

#![cfg(target_os = "linux")]

mod command;
mod connector;
mod connector_command;
// The tests of the launcher need only a part of it.
#[allow(dead_code)]
#[path = "../setup_doctor/engine.rs"]
mod engine;
mod launcher;
mod oracle;
mod service;
mod support;
