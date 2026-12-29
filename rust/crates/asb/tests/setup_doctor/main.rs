//! `asb doctor`, `asb group`, `asb network`, `asb phone`, and the Linux families: the tests of the baseline, and random cases that 1.26.0 played.
#![cfg(unix)]

mod distros;
mod docs;
mod doctor;
mod engine;
mod fake;
mod group;
mod locale_time;
mod oracle;

use asb_core::js::Lossless;
use asb_core::platform::Env;
use serde_json::Value;

fn env_of(value: &Value) -> Env {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    value.as_object().unwrap().iter().map(|(name, value)| (name.clone(), text(value))).collect()
}

fn lossless(value: Value) -> Lossless {
    value.into()
}
