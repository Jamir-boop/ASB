//! The Codex hook (`src/codex-hook.mjs`): approvals on the phone.

use indexmap::IndexSet;

use super::{PermissionRequestHook, resolved};
use crate::path;
use crate::sources::AppSource;

pub const HOOK: PermissionRequestHook = PermissionRequestHook {
    file_name: "hooks.json",
    matcher: "^Bash$",
    timeout: 45,
    suffix: " agent codex-wait",
    questions_matcher: None,
    has_powershell: false,
};

/// The folder of each enabled Codex profile.
pub fn hook_targets(sources: &[AppSource]) -> Vec<String> {
    let codex = sources.iter().filter(|source| source.is_enabled() && source.provider() == "codex");
    let folders =
        codex.map(AppSource::data_dir).filter(|folder| path::is_absolute(folder)).map(|folder| resolved(&folder));
    folders.collect::<IndexSet<_>>().into_iter().collect()
}
