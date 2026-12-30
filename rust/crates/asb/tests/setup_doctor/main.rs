//! `asb doctor`, `asb group`, `asb network`, `asb phone`, and the Linux families: the tests of the baseline.
#![cfg(unix)]

mod distros;
mod docs;
mod doctor;
mod engine;
mod fake;
mod group;

use asb_core::js::Lossless;
use serde_json::Value;

fn lossless(value: Value) -> Lossless {
    value.into()
}
