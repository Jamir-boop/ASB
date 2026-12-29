//! Claude Code gets only the skill: it has its own messages between sessions.

use std::io;

use asb_core::path;
use asb_core::safe_file::remove_all;

use super::skill::{check_skill, copy_skill, skill_files};
use super::{BridgeOptions, CLAUDE_SKILL, absolute};

pub(super) fn check_claude(home: &str, force: bool) -> io::Result<()> {
    check_skill(&path::join(&[&absolute(home)?, "skills/bridge"]), force)
}

/// The home folder that has the skill now.
pub(super) fn install_claude(home: &str, options: &BridgeOptions) -> io::Result<String> {
    let root = options.checked_root()?;
    let home = absolute(home)?;
    let files = skill_files(&path::join(&[&root, CLAUDE_SKILL]))?;
    copy_skill(&files, &path::join(&[&home, "skills/bridge"]), options.force)?;
    Ok(home)
}

pub(super) fn uninstall_claude(home: &str, options: &BridgeOptions) -> io::Result<String> {
    let home = absolute(home)?;
    check_claude(&home, options.force)?;
    remove_all(path::join(&[&home, "skills/bridge"]))?;
    Ok(home)
}
