//! The Claude Code hook (`src/claude-hook.mjs`): questions and approvals on the phone.

use indexmap::IndexSet;

use super::{PermissionRequestHook, resolved};
use crate::path;
use crate::sources::AppSource;

/// In seconds.
pub const HOOK_TIMEOUT: u32 = 21_600;

/// The entry from before phone approvals still answers questions, so an install replaces it in place.
pub const HOOK: PermissionRequestHook = PermissionRequestHook {
    file_name: "settings.json",
    matcher: "*",
    timeout: HOOK_TIMEOUT,
    suffix: " agent claude-wait",
    questions_matcher: Some("AskUserQuestion"),
    has_powershell: true,
};

/// The config folder of each enabled Claude profile that ASB reads: the parent of its `projects` folder. The engine and the command use this list.
pub fn hook_targets(sources: &[AppSource]) -> Vec<String> {
    let claude = sources.iter().filter(|source| source.is_enabled() && source.provider() == "claude-desktop-code");
    let folders = claude
        .map(AppSource::projects_dir)
        .filter(|folder| path::is_absolute(folder) && path::basename(folder) == "projects")
        .map(|folder| path::dirname(&resolved(&folder)).to_owned());
    folders.collect::<IndexSet<_>>().into_iter().collect()
}
