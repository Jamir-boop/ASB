//! `GET /api/relay/homes`: the Claude config homes that get the proxy rows of the relay.

use std::collections::HashSet;
use std::{fs, io};

use asb_core::claude::registry::{ClaudeRegistry, RegistryIo};
use asb_core::folder::is_folder;
use asb_core::js::Lossless;
use asb_core::machine_group::{object, text};
use asb_core::path::{dirname, is_absolute, join};
use asb_core::platform::{Env, env_text};
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::runtime_text::{SystemCall as _, uninterrupted};
use asb_core::sources::AppSource;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayHome {
    pub path: String,
    /// `auto`, `bridge`, or `native`.
    pub remote_claude: String,
    /// A session of this home has Remote Control on. Always false on another system than Linux, as in 1.26.0.
    pub has_remote_control: bool,
}

impl RelayHome {
    pub(super) fn to_json(&self) -> Lossless {
        object([
            ("path", text(&self.path)),
            ("remoteClaude", text(&self.remote_claude)),
            ("hasRemoteControl", Lossless::Bool(self.has_remote_control)),
        ])
    }
}

pub(crate) fn real_path(folder: &str) -> io::Result<String> {
    let real = uninterrupted(|| fs::canonicalize(folder)).with_path("realpath", folder)?;
    let real = real.to_string_lossy();
    Ok(if cfg!(windows) { strip_windows_verbatim_path(&real) } else { real.into_owned() })
}

/// The Claude config homes of the enabled Claude sources, then `~/.claude` and `CLAUDE_CONFIG_DIR`.
/// The first home of each real sessions folder wins (a profile's sessions can link to another home's). A folder that does not exist gets no proxy rows.
pub fn relay_homes(
    sources: &[AppSource],
    env: &Env,
    home_dir: &str,
    registry: &ClaudeRegistry,
) -> io::Result<Vec<RelayHome>> {
    let auto = || "auto".to_owned();
    let is_claude = |source: &&AppSource| {
        source.is_enabled() && source.provider() == "claude-desktop-code" && !source.projects_dir().is_empty()
    };
    let of_source = |source: &AppSource| {
        let remote_claude = source.remote_claude();
        (dirname(&source.projects_dir()).to_owned(), if remote_claude.is_empty() { auto() } else { remote_claude })
    };
    let config_dir = Some(env_text(env, "CLAUDE_CONFIG_DIR")).filter(|folder| is_absolute(folder));
    let own = [Some(join(&[home_dir, ".claude"])), config_dir.map(str::to_owned)];
    let candidates =
        sources.iter().filter(is_claude).map(of_source).chain(own.into_iter().flatten().map(|path| (path, auto())));
    let mut seen = HashSet::new();
    let mut homes = Vec::new();
    for (path, remote_claude) in candidates {
        if !is_folder(&path) {
            continue;
        }
        let real = real_path(&path)?;
        let sessions = join(&[&real, "sessions"]);
        if !seen.insert(real_path(&sessions).unwrap_or_else(|_| sessions.clone())) {
            continue;
        }
        let records = registry.read_live(&[&sessions], false, &RegistryIo::system()).unwrap_or_default();
        let has_remote_control = records.iter().any(|record| {
            record.bridge_session_id.as_deref().is_some_and(|id| !id.is_empty())
                && record.entrypoint.as_deref() != Some("asb-relay")
        });
        homes.push(RelayHome { path: real, remote_claude, has_remote_control });
    }
    Ok(homes)
}
