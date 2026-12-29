//! The reader of the Claude sessions: its caches, the kept loads, and the load of the Desktop Code sessions (port of `src/claude-data.mjs`).

use std::collections::HashSet;
use std::io;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;

use super::approvals::ApprovalLogs;
use super::group::{BackgroundWork, RootSignals};
use super::index::{ClaudeFiles, IndexedFile, ProjectIndex, sessions_folder};
use super::question::NextStep;
use super::registry::{ClaudeRegistry, LiveRecord, RegistryReads};
use super::rows::{
    apply_claude_app_approval, apply_claude_background, apply_live_claude_status, dedupe_threads, live_claude_record,
    live_record_of, mark_ended_claude_process, normalize_claude_desktop_code_session, session_ids,
};
use super::signals::{Signals, parse_jsonl};
use super::transcript::{ReadOptions, TailText, Transcripts};
use crate::concurrency::map_with_concurrency;
use crate::data_cache::{StatSignature, path_signature};
use crate::js::{self, NoPrimitive};
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::reader::{
    FileChange, FileScan, KeptBySource, LoadError, Loaded, ProviderState, ProviderStatus, ReaderSource, SeenFiles,
    Stage,
};
use crate::thread::Thread;

const DEFAULT_MAX_COUNT: usize = 80;
pub const DEFAULT_MAX_JSONL_BYTES: u64 = 8 * 1024 * 1024;
pub const SIGNAL_CONCURRENCY: usize = 6;
/// The entries of one source: the mark of its app folder, the desktop load, and the last CLI loads (each new desktop session gives another key).
const MAX_KEPT_LOADS: usize = 4;
/// The key of the mark that a load found the app folder of the source good.
const CHECKED_FOLDER: &str = "source-options";
const HOUR_MS: f64 = 60.0 * 60.0 * 1000.0;
const APPROVAL_FORMAT_WARNING: &str = "ASB cannot read the approvals in the Claude app log. Update ASB.";

/// Windows: the classic installer uses `%APPDATA%\Claude`; the Store (MSIX) app keeps its store in its package folder.
pub fn default_claude_app_dir(
    platform: Platform,
    home: &str,
    env: &Env,
    exists: impl Fn(&str) -> bool,
    list: impl Fn(&str) -> io::Result<Vec<String>>,
) -> String {
    use path::{posix, win32};
    let folder_of = |name: &str, fallback: String| match env_text(env, name) {
        "" => fallback,
        folder => folder.to_owned(),
    };
    match platform {
        Platform::Linux => posix::join(&[&folder_of("XDG_CONFIG_HOME", posix::join(&[home, ".config"])), "Claude"]),
        Platform::MacOs => posix::join(&[home, "Library", "Application Support", "Claude"]),
        Platform::Windows => {
            let app_data = |name: &str, folder: &str| folder_of(name, win32::join(&[home, "AppData", folder]));
            let roaming = win32::join(&[&app_data("APPDATA", "Roaming"), "Claude"]);
            if exists(&roaming) {
                return roaming;
            }
            let packages = win32::join(&[&app_data("LOCALAPPDATA", "Local"), "Packages"]);
            let mut names = list(&packages).unwrap_or_default();
            names.sort_by(|a, b| js::utf16_compare(a, b));
            names
                .iter()
                .filter(|name| name.starts_with("Claude_"))
                .map(|name| win32::join(&[&packages, name, "LocalCache", "Roaming", "Claude"]))
                .find(|store| exists(store))
                .unwrap_or(roaming)
        }
    }
}

pub fn default_claude_projects_dir(home: &str) -> String {
    path::join(&[home, ".claude", "projects"])
}

/// The registry folder of the Claude config folder that has this projects folder.
pub fn registry_folder(projects_dir: &str) -> String {
    path::join(&[path::dirname(projects_dir), "sessions"])
}

/// The hits and misses of the caches (`getClaudeCacheStats`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClaudeCacheStats {
    pub project_index_hits: u64,
    pub signal_hits: u64,
    pub signal_misses: u64,
    pub signal_bytes_read: u64,
}

/// What one load of the Desktop Code sessions reads.
#[derive(Clone, Copy)]
pub struct DesktopLoad<'a> {
    pub source: &'a ReaderSource,
    pub scan: &'a FileScan,
    pub now_ms: f64,
    pub max_count: usize,
    pub max_bytes: u64,
    /// A session file that cannot be read counts as an error, and a missing store is one.
    pub strict_metadata_read: bool,
    pub platform: Platform,
}

impl<'a> DesktopLoad<'a> {
    pub fn new(source: &'a ReaderSource, scan: &'a FileScan, now_ms: f64) -> Self {
        Self {
            source,
            scan,
            now_ms,
            max_count: DEFAULT_MAX_COUNT,
            max_bytes: DEFAULT_MAX_JSONL_BYTES,
            strict_metadata_read: false,
            platform: Platform::CURRENT,
        }
    }

    /// The key of the kept load.
    fn key(&self) -> String {
        let Self { source, max_count, max_bytes, strict_metadata_read, platform, .. } = self;
        let ReaderSource { data_dir, projects_dir, .. } = source;
        format!("{:?}", ("desktop", data_dir, projects_dir, max_count, max_bytes, strict_metadata_read, platform))
    }
}

/// A result that the next trusted scan can use again, with what its scan looked at.
struct KeptLoad {
    loaded: Loaded,
    at_ms: f64,
    /// The first time at which a row changes with no file change.
    until_ms: f64,
    files: SeenFiles,
    /// The registry reads of its scan until `stage`.
    registry: Arc<RegistryReads>,
    stage: Stage,
}

/// The kept loads of a source by loader and options. The mark of the app folder has no result, but it counts for the limit. As in the baseline,
/// a change with no file name drops none of them: the next scan is then a full one, and when it fails, a later trusted scan gives the last good
/// rows again.
type KeptLoads = IndexMap<String, Option<Arc<KeptLoad>>>;

/// The reader of the Claude sessions with its caches. One engine has one, and the readers of the CLI sessions and of the chat use it too.
#[derive(Default)]
pub struct ClaudeReader {
    pub(super) files: ClaudeFiles,
    pub(super) transcripts: Transcripts,
    pub registry: ClaudeRegistry,
    approvals: ApprovalLogs,
    loads: KeptBySource<KeptLoads>,
}

/// A session file that a load could read, with its transcript.
struct DesktopSession {
    session: Arc<Value>,
    root: RootSignals,
    file_time_ms: f64,
}

impl ClaudeReader {
    pub fn cache_stats(&self) -> ClaudeCacheStats {
        let (signal_hits, signal_misses, signal_bytes_read) = self.transcripts.counts();
        ClaudeCacheStats { project_index_hits: self.files.index_hits(), signal_hits, signal_misses, signal_bytes_read }
    }

    /// The phone text switch. Returns true when the value changed: then the next scan must be a full one, because the rows of a kept load have the
    /// text of the old value.
    pub fn use_question_text(&self, is_on: bool) -> bool {
        self.transcripts.use_question_text(is_on)
    }

    /// The open next-step question of a thread, only while the phone text switch is on.
    pub fn next_step_question(&self, thread: &Thread) -> Option<NextStep> {
        self.transcripts.questions.next_step(thread)
    }

    /// The signals of a transcript text (`parseClaudeJsonlSignals`).
    pub fn parse_signals(&self, text: &str) -> Result<Signals, NoPrimitive> {
        parse_jsonl(text, &self.transcripts.questions)
    }

    pub fn read_tail_text(&self, file_path: &str, max_bytes: u64) -> io::Result<TailText> {
        self.transcripts.read_tail_text(file_path, max_bytes, None)
    }

    /// The transcripts of a projects folder, checked once for each scan.
    pub fn project_index(&self, projects_dir: &str, scan: &FileScan, cache_scope: &str) -> Arc<ProjectIndex> {
        self.files.project_index(projects_dir, scan, cache_scope)
    }

    /// The transcript of a session in its newest copy.
    pub fn current_root(
        &self,
        index: &ProjectIndex,
        session_id: &str,
        scan: &FileScan,
        cache_scope: &str,
    ) -> Option<Arc<IndexedFile>> {
        self.files.current_root(index, session_id, scan, cache_scope)
    }

    /// The current stat of a file of this reader.
    pub fn file_stat(&self, file_path: &str, scan: &FileScan, cache_scope: &str) -> io::Result<StatSignature> {
        self.files.stat(file_path, scan, cache_scope)
    }

    /// A watched file changed, or `None` when it is not known which one.
    pub fn invalidate(&self, change: Option<&FileChange>) {
        let change = change.filter(|change| !change.file_path.is_empty());
        if let Some(change) = change {
            self.transcripts.invalidate(&change.file_path);
        }
        self.files.invalidate(change);
    }

    /// Drops the cached reads of every source that is not in `sources`.
    pub fn retain_sources(&self, sources: &[ReaderSource]) {
        let scopes: Vec<String> = sources.iter().map(|source| source.cache_scope.clone()).collect();
        let roots: HashSet<String> = sources
            .iter()
            .flat_map(|source| [sessions_folder(&source.data_dir), source.projects_dir.clone()])
            .collect();
        self.transcripts.retain_scopes(scopes.iter().cloned());
        self.files.retain(&scopes, roots);
    }

    /// Drops the kept loads of every source that is not in `source_ids`.
    pub fn retain_kept_loads(&self, source_ids: &[String]) {
        self.loads.retain(source_ids);
    }

    fn kept_loads<R>(&self, source: &ReaderSource, use_kept: impl FnOnce(&mut KeptLoads) -> R) -> R {
        self.loads.of(&source.id, &source.settings, use_kept)
    }

    /// The last result of a loader, when no file in `roots` changed since and no row changes by the time alone. `key` names the loader and
    /// its options, and `ignore` is a change that does not count.
    pub(super) fn reuse_load(
        &self,
        source: &ReaderSource,
        key: &str,
        roots: &[&str],
        scan: &FileScan,
        now_ms: f64,
        ignore: impl Fn(&FileChange) -> bool,
    ) -> Option<Loaded> {
        let kept = self.kept_loads(source, |loads| loads.get(key).cloned().flatten())?;
        let is_current = now_ms >= kept.at_ms && now_ms < kept.until_ms;
        if !is_current || !roots.iter().all(|root| scan.unchanged_except(root, &ignore)) {
            return None;
        }
        for (file_path, signature) in kept.files.files() {
            scan.note_kept_status_file(&file_path, signature);
        }
        scan.shared::<RegistryReads>().note_live_records(&kept.registry.live_records_until(kept.stage), scan);
        Some(kept.loaded.clone())
    }

    /// Keeps the result of a loader for the next scan.
    pub(super) fn remember_load(
        &self,
        source: &ReaderSource,
        key: &str,
        loaded: &Loaded,
        scan: &FileScan,
        now_ms: f64,
    ) {
        let times = loaded.threads.iter().flat_map(|thread| change_times(thread));
        let kept = KeptLoad {
            loaded: loaded.clone(),
            at_ms: now_ms,
            until_ms: times.map(|at_ms| at_ms + 1.0).filter(|at_ms| *at_ms > now_ms).fold(f64::INFINITY, f64::min),
            files: scan.seen_files(),
            registry: scan.shared(),
            stage: scan.stage(),
        };
        self.kept_loads(source, |loads| {
            if loads.len() >= MAX_KEPT_LOADS && !loads.contains_key(key) {
                loads.shift_remove_index(0);
            }
            loads.insert(key.to_owned(), Some(Arc::new(kept)));
        });
    }

    /// The last check of the app folder still counts. Later loads can push its mark out.
    pub(super) fn is_folder_checked(&self, source: &ReaderSource) -> bool {
        self.kept_loads(source, |loads| loads.contains_key(CHECKED_FOLDER))
    }

    /// Marks the app folder of a source as good. As in the baseline, the mark itself pushes nothing out.
    pub(super) fn mark_folder_checked(&self, source: &ReaderSource) {
        self.kept_loads(source, |loads| loads.insert(CHECKED_FOLDER.to_owned(), None));
    }

    /// The Desktop Code sessions of one source (`loadClaudeDesktopCodeThreads`).
    pub fn load_desktop_code_threads(&self, load: &DesktopLoad) -> Result<Loaded, LoadError> {
        self.kept_desktop_code_threads(load).map_or_else(|| self.read_desktop_code_threads(load), Ok)
    }

    /// The last load, when nothing changed since.
    pub(super) fn kept_desktop_code_threads(&self, load: &DesktopLoad) -> Option<Loaded> {
        let ReaderSource { data_dir: app_dir, projects_dir, .. } = load.source;
        let roots = [
            &sessions_folder(app_dir),
            projects_dir.as_str(),
            &registry_folder(projects_dir),
            &path::join(&[app_dir, "logs"]),
        ];
        self.reuse_load(load.source, &load.key(), &roots, load.scan, load.now_ms, |_| false)
    }

    pub(super) fn read_desktop_code_threads(&self, load: &DesktopLoad) -> Result<Loaded, LoadError> {
        let load = &DesktopLoad { scan: &load.scan.at_stage(Stage::Read), ..*load };
        let DesktopLoad { source, scan, now_ms, max_count, strict_metadata_read, platform, .. } = *load;
        let ReaderSource { data_dir: app_dir, projects_dir, cache_scope, .. } = source;
        let root = sessions_folder(app_dir);
        let registry_root = registry_folder(projects_dir);
        if strict_metadata_read {
            path_signature(&root)?;
        }
        let (files, walk_errors) = self.files.recent_sessions(&root, max_count, scan, cache_scope);
        let index = self.project_index(projects_dir, scan, cache_scope);
        let windows = platform.is_windows();
        // The registry is best effort: a read failure keeps the transcript state. It is read once, before the transcripts, because the
        // start of a live process bounds which ended subagent logs are read for background shells.
        let registry = self.registry.read_folder(&registry_root, windows, scan).ok();
        let live = registry.as_deref().map_or(&[][..], Vec::as_slice);
        let sessions = map_with_concurrency(&files, SIGNAL_CONCURRENCY, |file, _| {
            self.read_desktop_session(file, load, &index, live).ok()
        });
        let read_errors = sessions.iter().filter(|session| session.is_none()).count();
        let approvals = self.approvals.read(app_dir, windows, scan);
        let threads: Vec<(Thread, BackgroundWork)> = sessions
            .into_iter()
            .flatten()
            .map(|DesktopSession { session, root, file_time_ms }| {
                let thread = normalize_claude_desktop_code_session(&session, &root, file_time_ms, now_ms)?;
                Ok((thread, root.background))
            })
            .collect::<Result<_, NoPrimitive>>()
            .map_err(|error| LoadError::new(error.to_string()))?;
        let threads = dedupe_threads(threads.into_iter().filter(|(thread, _)| !thread.external_id.is_empty()));
        let knows_processes = platform != Platform::MacOs;
        let threads = threads.into_iter().map(|(mut thread, background)| {
            let record = live_record_of(&thread, live);
            apply_live_claude_status(&mut thread, record, now_ms);
            if knows_processes && registry.is_some() {
                mark_ended_claude_process(&mut thread, record, now_ms);
            }
            apply_claude_background(&mut thread, &background, record);
            // An approval counts only while the chat's Claude Code process runs.
            if !knows_processes || record.is_some() {
                let live_since_ms = record.map_or(0.0, |record| record.started_at);
                apply_claude_app_approval(&mut thread, &approvals, now_ms, live_since_ms);
            }
            Arc::new(thread)
        });
        let threads: Vec<Arc<Thread>> = threads.collect();
        let errors = read_errors + if strict_metadata_read { walk_errors } else { 0 };
        let provider = provider_state(files.len(), threads.len(), errors, approvals.format_changed);
        let loaded = Loaded { provider, threads };
        self.remember_load(source, &load.key(), &loaded, scan, now_ms);
        Ok(loaded)
    }

    fn read_desktop_session(
        &self,
        file: &IndexedFile,
        load: &DesktopLoad,
        index: &ProjectIndex,
        live: &[LiveRecord],
    ) -> Result<DesktopSession, Box<dyn std::error::Error + Send + Sync>> {
        let cache_scope = load.source.cache_scope.as_str();
        let session = self.files.read_session(&file.file_path, file.stat, cache_scope)?;
        if session.is_null() {
            return Err("a session file with no session".into());
        }
        let (external_id, cli_session_id) = session_ids(&session)?;
        let root = self.current_root(index, &cli_session_id, load.scan, cache_scope).map(|transcript| {
            let prior = session.get("priorCliSessionIds").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
            let cli_session_ids: Vec<&str> =
                prior.iter().filter_map(Value::as_str).chain([cli_session_id.as_str()]).collect();
            let record = live_claude_record(&external_id, &cli_session_ids, live);
            let options = ReadOptions {
                max_bytes: load.max_bytes,
                cache_scope,
                scan: load.scan,
                now_ms: load.now_ms,
                live_started_at_ms: record.map(|record| record.started_at),
            };
            self.read_root_signals(&transcript, index, &options)
        });
        Ok(DesktopSession { session, root: root.unwrap_or_default(), file_time_ms: file.stat.mtime_ms })
    }
}

fn provider_state(files: usize, threads: usize, errors: usize, format_changed: bool) -> ProviderState {
    let status = match (errors, threads, files) {
        (1.., 0, _) => ProviderStatus::Error,
        (1.., ..) => ProviderStatus::Warning,
        (0, _, 0) => ProviderStatus::Missing,
        _ => ProviderStatus::Desktop,
    };
    let warns_of_format = format_changed && status != ProviderStatus::Error;
    ProviderState {
        installed: files > 0,
        status: if warns_of_format { ProviderStatus::Warning } else { status },
        message: if warns_of_format {
            APPROVAL_FORMAT_WARNING.to_owned()
        } else if files > 0 {
            format!("已读取 {threads} 个 Claude Desktop Code 任务")
        } else {
            "未检测到 Claude Desktop Code 任务".to_owned()
        },
        thread_count: Some(threads),
        metadata_read_errors: Some(errors),
    }
}

/// The times after which a row can change with no file change.
fn change_times(thread: &Thread) -> Vec<f64> {
    let mut times = vec![
        thread.approval_check_at_ms,
        thread.child_end_grace_at_ms,
        thread.cli_process_check_at_ms,
        thread.background_check_at_ms,
    ];
    // The activity window of the status.
    let activity = [
        thread.agent_activity_at_ms.unwrap_or(0.0),
        thread.latest_lifecycle_at_ms,
        thread.pending_tool_at_ms,
        thread.latest_blocking_question_at_ms,
    ];
    times.extend(activity.iter().map(|at_ms| at_ms + 6.0 * HOUR_MS));
    if thread.source == "claude-cli" {
        let activity = [thread.transcript_activity_at_ms, thread.updated_at_ms];
        let last = activity.into_iter().find(|at_ms| *at_ms != 0.0).unwrap_or(0.0);
        times.push(last + 7.0 * 24.0 * HOUR_MS);
    }
    times.extend(
        thread.incoming_messages.iter().flat_map(|message| [message.at_ms - 5_000.0, message.at_ms + 120_000.0]),
    );
    times
}
