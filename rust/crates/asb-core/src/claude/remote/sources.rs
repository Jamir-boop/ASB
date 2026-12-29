//! The rows of one Claude source (`loadSwitchboardClaudeThreads`): the desktop sessions, the CLI sessions, and the sessions of claude.ai.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;
use std::thread::Builder;

use super::{RemoteReader, claude_remote_deep_link};
use crate::claude::cli::CliLoad;
use crate::claude::desktop::{ClaudeReader, DesktopLoad};
use crate::claude::index::sessions_folder;
use crate::claude::rows::claude_desktop_code_deep_link;
use crate::program::for_thread;
use crate::reader::{
    FileChange, FileScan, LoadError, Loaded, ProviderState, ProviderStatus, ReaderSource, SourceReader, Stage,
};
use crate::runtime_text::uninterrupted;
use crate::thread::Threads;

/// The sessions of one source that the board reads.
const MAX_THREADS: usize = 5000;

/// The two readers of the Claude sources. One engine has one of each.
#[derive(Clone, Default)]
pub struct ClaudeSources {
    pub local: Arc<ClaudeReader>,
    pub remote: Arc<RemoteReader>,
}

impl ClaudeSources {
    /// A trusted scan with no change in the sessions folder keeps the last good answer.
    fn check_folder(&self, source: &ReaderSource, scan: &FileScan) -> Result<(), LoadError> {
        if self.local.is_folder_checked(source) && scan.unchanged(&sessions_folder(&source.data_dir)) {
            return Ok(());
        }
        // A Claude source also lists the Claude Code CLI sessions of its transcript folder, so its app folder can be absent (a PC with only the
        // CLI).
        match uninterrupted(|| fs::metadata(&source.data_dir)).map_err(LoadError::from) {
            Ok(info) if !info.is_dir() => return Err(LoadError::new("The source path is not a directory.")),
            Err(error) if !error.is_missing() => return Err(error),
            _ => {}
        }
        self.local.mark_folder_checked(source);
        Ok(())
    }
}

impl SourceReader for ClaudeSources {
    fn load(&self, source: &ReaderSource, scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        self.check_folder(source, scan)?;
        let load = DesktopLoad {
            max_count: MAX_THREADS,
            strict_metadata_read: true,
            ..DesktopLoad::new(source, scan, now_ms as f64)
        };
        self.load_threads(&load)
    }

    fn invalidate(&self, change: Option<&FileChange>) {
        self.local.invalidate(change);
        self.remote.invalidate(change);
    }

    /// The remote reader keeps its last caches, as many as it has room for.
    fn retain_sources(&self, sources: &[ReaderSource]) {
        self.local.retain_sources(sources);
    }

    fn retain_kept_loads(&self, source_ids: &[String]) {
        self.local.retain_kept_loads(source_ids);
    }
}

/// `cse_<token>` and `session_<token>` of one session have the same token.
fn bridge_token(id: &str) -> &str {
    id.strip_prefix("cse_").or_else(|| id.strip_prefix("session_")).unwrap_or(id)
}

/// The Remote Control IDs of the local rows. An ID of more than one row has `None`.
fn aliases_of(threads: &Threads) -> HashMap<String, Option<&str>> {
    let mut aliases: HashMap<String, Option<&str>> = HashMap::new();
    for thread in threads {
        if thread.source != "claude-cli" && claude_desktop_code_deep_link("", &thread.external_id).is_empty() {
            continue;
        }
        for alias in thread.bridge_session_ids.iter().filter(|alias| !claude_remote_deep_link(alias).is_empty()) {
            // Desktop stores session_<token>; bridge cache rows can use cse_<token>.
            for key in [alias.clone(), format!("bridge:{}", bridge_token(alias))] {
                let id = Some(thread.id.as_str());
                aliases.entry(key).and_modify(|owner| *owner = owner.filter(|owner| Some(*owner) == id)).or_insert(id);
            }
        }
    }
    aliases
}

impl ClaudeSources {
    pub fn load_threads(&self, load: &DesktopLoad) -> Result<Loaded, LoadError> {
        let DesktopLoad { source, scan, now_ms, .. } = *load;
        let kept = self.local.kept_desktop_code_threads(load);
        let is_kept = kept.is_some();
        let (local, remote) = std::thread::scope(|scope| {
            let load_remote = || self.remote.load(&source.data_dir, load.platform, scan, now_ms);
            let remote = Builder::new().spawn_scoped(scope, for_thread(load_remote));
            let local = kept.map_or_else(|| self.local.read_desktop_code_threads(load), Ok);
            // The system can give no thread.
            let remote = remote.map_or_else(
                |_| load_remote(),
                |remote| remote.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
            (local, remote)
        });
        // No app folder or no `claude-code-sessions` folder means no desktop sessions (a PC with only Claude Code CLI), not a read error.
        let has_local_error = local.as_ref().is_err_and(|error| !error.is_missing());
        let local_threads = local.as_ref().map(|loaded| loaded.threads.as_slice()).unwrap_or_default();
        // A desktop session can also be in the projects folder; it stays a desktop row.
        let desktop_session_ids: HashSet<String> = local_threads
            .iter()
            .flat_map(|thread| thread.prior_cli_session_ids.iter().chain([&thread.cli_session_id]))
            .filter(|id| !id.is_empty())
            .cloned()
            .collect();
        let scan = scan.at_stage(if is_kept || local.is_err() { Stage::AfterKept } else { Stage::AfterRead });
        let cli = CliLoad { platform: load.platform, ..CliLoad::new(source, &desktop_session_ids, &scan, now_ms) };
        let cli = self.local.load_cli_threads(&cli);
        let has_remote_error = remote.is_err();
        let remote = remote.unwrap_or_default();
        let has_other_rows = !remote.threads.is_empty() || !cli.threads.is_empty();
        let local = match local {
            Err(error) if !has_other_rows => return Err(error),
            Ok(loaded) if !has_other_rows && loaded.provider.status == ProviderStatus::Error => return Ok(loaded),
            local => local.ok(),
        };
        let provider = local.as_ref().map(|loaded| loaded.provider.clone());
        let mut threads = local.map(|loaded| loaded.threads).unwrap_or_default();
        threads.extend(cli.threads);
        let aliases = aliases_of(&threads);
        let is_local = |id: &str, environment: &str| {
            let owner = if environment == "bridge" {
                aliases.get(&format!("bridge:{}", bridge_token(id)))
            } else {
                aliases.get(id)
            };
            owner.is_some_and(Option::is_some)
        };
        let mut remote_threads = remote.threads;
        remote_threads.retain(|thread| !is_local(&thread.external_id, &thread.remote_environment_kind));
        drop(aliases);
        threads.extend(remote_threads);
        let status = provider.as_ref().map_or(ProviderStatus::Desktop, |provider| provider.status);
        let has_warning = has_local_error
            || matches!(status, ProviderStatus::Warning | ProviderStatus::Error)
            || has_remote_error
            || remote.is_partial
            || remote.is_unread;
        let message = if remote.is_unread {
            "Claude web sessions are not read on Windows."
        } else if remote.is_partial {
            "The remote cache contains only observed sessions. Claude has not cached a complete list."
        } else {
            ""
        };
        let provider = ProviderState {
            installed: !threads.is_empty(),
            status: if has_warning { ProviderStatus::Warning } else { status },
            message: message.to_owned(),
            ..provider.unwrap_or_default()
        };
        Ok(Loaded { provider, threads })
    }
}
