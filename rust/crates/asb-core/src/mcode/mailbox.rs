//! The mailbox of the mcode sessions (`src/mcode-mailbox.mjs`).

use std::io;

use super::live::is_mcode_session_id;
use crate::agy::mailbox::{StopHook, runtime_mailbox, take_mailbox};
use crate::js::Units;
use crate::platform::Env;

/// mcode strips XDG variables from hook environments, so Linux falls back to the standard runtime folder.
pub fn mcode_mailbox_dir(env: &Env) -> Option<String> {
    const NAME: &str = "asb-mcode-mailbox";
    runtime_mailbox(env, NAME).or_else(|| standard_runtime_dir().map(|runtime| crate::path::join(&[&runtime, NAME])))
}

#[cfg(unix)]
fn standard_runtime_dir() -> Option<String> {
    Some(format!("/run/user/{}", rustix::process::getuid().as_raw()))
}

#[cfg(not(unix))]
fn standard_runtime_dir() -> Option<String> {
    None
}

/// The mcode hook names its session `session_id`: the caller gives it as the conversation ID.
pub fn take_mcode_mailbox(hook: &StopHook, env: &Env) -> io::Result<Option<Units>> {
    take_mailbox(hook, mcode_mailbox_dir(env).as_deref(), is_mcode_session_id)
}
