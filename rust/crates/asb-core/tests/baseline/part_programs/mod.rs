//! The installers of the agent hooks. `write_target` has its tests in `claude_hook.rs` next to this folder.

#[cfg(unix)]
mod agent_hook_files;
#[cfg(unix)]
mod agy_hook;
#[cfg(unix)]
mod claude_hook;
#[cfg(unix)]
mod codex_hook;
mod mcode_hook;
#[cfg(unix)]
mod oracle;
mod windows_phone_hooks;

use std::fs;
use std::path::Path;

use asb_core::hook_install::{HookAction, HookResult, PermissionRequestHook};
use asb_core::js;
use asb_core::platform::Platform;
use serde_json::Value;

/// One change of one profile, with no step before the rename.
fn change_with(
    hook: &PermissionRequestHook,
    action: HookAction,
    folder: &str,
    launcher: &str,
    platform: Platform,
) -> &'static str {
    let results = hook.change(action, &[folder.to_owned()], launcher, platform, &|_| Ok(()));
    let [HookResult { dir, state }] = &results[..] else { panic!("{results:?}") };
    assert_eq!(dir, folder);
    state
}

fn read_json(file: impl AsRef<Path>) -> Value {
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
}

/// Each entry of a folder with its inode, mode, size, time, and text: a run that changes nothing leaves them all.
#[cfg(unix)]
fn tree(folder: impl AsRef<Path>) -> Vec<(String, u64, u32, u64, i64, i64, String)> {
    use std::os::unix::fs::MetadataExt;
    let folder = folder.as_ref();
    let rows = asb_core::folder::read_dir_sorted(folder).unwrap().into_iter().map(|name| {
        let info = fs::symlink_metadata(folder.join(&name)).unwrap();
        let text = if info.is_file() { fs::read_to_string(folder.join(&name)).unwrap() } else { String::new() };
        (name, info.ino(), info.mode(), info.len(), info.mtime(), info.mtime_nsec(), text)
    });
    rows.collect()
}

#[cfg(unix)]
fn file_mode(file: impl AsRef<Path>) -> u32 {
    asb_core::safe_file::mode(&fs::metadata(file).unwrap()) & 0o777
}
