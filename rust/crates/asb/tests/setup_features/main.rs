//! `asb features` and `asb setup`: the tests of the baseline, and random cases that 1.26.0 played. No program starts and no file outside a
//! temporary folder changes, except in `programs.rs`, which starts `asb` itself with a made-up home.
#![cfg(target_os = "linux")]

#[path = "../setup_doctor/engine.rs"]
mod engine;
mod fake;
mod features;
mod oracle;
mod programs;
mod setup;
