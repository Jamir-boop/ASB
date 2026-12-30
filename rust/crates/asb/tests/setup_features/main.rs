//! `asb features` and `asb setup`: the tests of the baseline. No program starts and no file outside a
//! temporary folder changes, except in `programs.rs`, which starts `asb` itself with a made-up home.
#![cfg(target_os = "linux")]

// These tests need only a part of it.
#[allow(dead_code)]
#[path = "../setup_doctor/engine.rs"]
mod engine;
mod fake;
mod features;
mod programs;
mod setup;
