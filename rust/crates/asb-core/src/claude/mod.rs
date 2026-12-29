//! The Claude sessions: Desktop Code and the CLI.

pub mod approvals;
pub mod cli;
pub mod desktop;
pub mod envelope;
pub mod group;
pub mod index;
pub mod lifecycle;
pub mod positions;
pub mod question;
pub mod registry;
pub mod remote;
pub mod rows;
pub mod signals;
pub mod transcript;

use std::sync::{Mutex, MutexGuard, PoisonError};

use regex::Regex;

use crate::path;

/// No code panics with these locks in a state that a later reader must not see.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a constant pattern")
}

/// `file_path` is `folder` or below it.
fn is_inside(file_path: &str, folder: &str) -> bool {
    file_path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with(path::SEP))
}
