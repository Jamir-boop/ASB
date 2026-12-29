//! Claude Code CLI sessions (port of `src/claude-cli-data.mjs`): running sessions from the live registry, plus CLI transcripts with activity in
//! the last 7 days. They are view-only cards. Titles come from the registry name or the title records, never from prompt text.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::desktop::{ClaudeReader, DEFAULT_MAX_JSONL_BYTES, SIGNAL_CONCURRENCY, registry_folder};
use super::group::RootSignals;
use super::index::{IndexedFile, ProjectIndex, transcript_name};
use super::registry::LiveRecord;
use super::rows::{
    CLAUDE_DESKTOP_CODE, apply_claude_background, apply_live_claude_status, base_claude_thread, live_claude_record,
    live_record_of, mark_ended_claude_process,
};
use super::transcript::ReadOptions;
use crate::concurrency::map_with_concurrency;
use crate::js;
use crate::path;
use crate::platform::Platform;
use crate::reader::{FileChange, FileScan, Loaded, ProviderState, ReaderSource, Stage};
use crate::text::{claude_title, project_name_from_cwd};
use crate::thread::Thread;

const RECENT_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const DEFAULT_MAX_COUNT: usize = 500;
const CLI_LABEL: &str = "Claude Code CLI";

/// What one load of the CLI sessions reads.
#[derive(Clone, Copy)]
pub struct CliLoad<'a> {
    pub source: &'a ReaderSource,
    /// The CLI sessions of the desktop rows, which get no row here.
    pub desktop_session_ids: &'a HashSet<String>,
    pub scan: &'a FileScan,
    pub now_ms: f64,
    pub max_count: usize,
    pub max_bytes: u64,
    pub platform: Platform,
}

impl<'a> CliLoad<'a> {
    pub fn new(
        source: &'a ReaderSource,
        desktop_session_ids: &'a HashSet<String>,
        scan: &'a FileScan,
        now_ms: f64,
    ) -> Self {
        Self {
            source,
            desktop_session_ids,
            scan,
            now_ms,
            max_count: DEFAULT_MAX_COUNT,
            max_bytes: DEFAULT_MAX_JSONL_BYTES,
            platform: Platform::CURRENT,
        }
    }

    /// A write to a transcript of a desktop session does not change a CLI row.
    fn is_desktop_change(&self, change: &FileChange) -> bool {
        let file = &change.file_path;
        let is_of = |id: &String| transcript_name(file) == id || file.contains(&format!("{0}{id}{0}", path::SEP));
        !change.index && self.desktop_session_ids.iter().any(is_of)
    }
}

/// A session with its transcript, or a live process with none.
struct CliSession {
    session_id: String,
    mtime_ms: f64,
    root: Option<RootSignals>,
}

impl ClaudeReader {
    /// The CLI sessions of one projects folder (`loadClaudeCliThreads`).
    pub fn load_cli_threads(&self, load: &CliLoad) -> Loaded {
        let CliLoad { source, desktop_session_ids, scan, now_ms, .. } = *load;
        let ReaderSource { projects_dir, cache_scope, .. } = source;
        let registry_root = registry_folder(projects_dir);
        let mut desktop_ids: Vec<&String> = desktop_session_ids.iter().collect();
        desktop_ids.sort();
        let key = format!("{:?}", ("cli", projects_dir, load.max_count, load.max_bytes, load.platform, desktop_ids));
        let ignore = |change: &FileChange| load.is_desktop_change(change);
        if let Some(kept) = self.reuse_load(source, &key, &[projects_dir, &registry_root], scan, now_ms, ignore) {
            return kept;
        }
        let load = &CliLoad { scan: &scan.at_stage(scan.stage().max(Stage::Read)), ..*load };
        let scan = load.scan;
        // `registry` is `None` when no registry shows which processes live: an old CLI has no folder, macOS has no reader, and a read can fail.
        let registry = match load.platform {
            Platform::MacOs => None,
            platform => self.registry.read_folder(&registry_root, platform.is_windows(), scan).ok(),
        };
        let records = registry.as_deref().map_or(&[][..], Vec::as_slice);
        let live: Vec<LiveRecord> =
            records.iter().filter(|record| record.entrypoint.as_deref() == Some("cli")).cloned().collect();
        let live_by_id: HashMap<&str, &LiveRecord> =
            live.iter().map(|record| (record.session_id.as_str(), record)).collect();
        let index = self.project_index(projects_dir, scan, cache_scope);
        let mut sessions = self.recent_sessions(load, &index, &live, &live_by_id);
        // Root transcripts only: subagent and workflow logs are deeper in the project folder.
        let transcript_ids: HashSet<&str> = root_transcripts(&index, projects_dir).map(|(id, _)| id).collect();
        for record in &live {
            if !transcript_ids.contains(record.session_id.as_str()) && !desktop_session_ids.contains(&record.session_id)
            {
                sessions.push(CliSession { session_id: record.session_id.clone(), mtime_ms: 0.0, root: None });
            }
        }
        let threads = sessions.into_iter().map(|session| {
            let record = live_by_id.get(session.session_id.as_str()).copied();
            let mut thread = cli_thread(&session, record, now_ms);
            let live_record = live_record_of(&thread, &live);
            if let Some(root) = &session.root {
                apply_claude_background(&mut thread, &root.background, live_record);
            }
            apply_live_claude_status(&mut thread, live_record, now_ms);
            if registry.is_some() {
                let any_record = live_record_of(&thread, records);
                mark_ended_claude_process(&mut thread, any_record, now_ms);
            }
            thread.into()
        });
        let loaded = Loaded { provider: ProviderState::default(), threads: threads.collect() };
        self.remember_load(source, &key, &loaded, scan, now_ms);
        loaded
    }

    /// The CLI transcripts that are live or had a turn in the last 7 days, the newest file first.
    fn recent_sessions(
        &self,
        load: &CliLoad,
        index: &ProjectIndex,
        live: &[LiveRecord],
        live_by_id: &HashMap<&str, &LiveRecord>,
    ) -> Vec<CliSession> {
        let CliLoad { source: ReaderSource { projects_dir, cache_scope, .. }, scan, now_ms, .. } = *load;
        let is_live = |session_id: &str| live_by_id.contains_key(session_id);
        let is_recent = |at_ms: f64| now_ms - at_ms <= RECENT_MS;
        let roots = root_transcripts(index, projects_dir).filter(|(id, _)| !load.desktop_session_ids.contains(*id));
        let mut candidates: Vec<_> = roots
            .filter_map(|(session_id, entry)| {
                // A session with a copy in more than one project folder uses the newest copy, which has a current stat.
                let copy = index
                    .root_copies
                    .contains_key(session_id)
                    .then(|| self.current_root(index, session_id, scan, cache_scope))
                    .flatten();
                let (entry, mtime_ms) = match copy {
                    Some(copy) => (copy.clone(), copy.stat.mtime_ms),
                    // Each candidate gets a current stat, or the cached one when the watchers saw no change.
                    None => (entry.clone(), self.file_stat(&entry.file_path, scan, cache_scope).ok()?.mtime_ms),
                };
                let is_wanted = mtime_ms >= 0.0 && (is_recent(mtime_ms) || is_live(session_id));
                is_wanted.then_some((session_id, entry, mtime_ms))
            })
            .collect();
        candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
        candidates.truncate(load.max_count);
        let read = map_with_concurrency(&candidates, SIGNAL_CONCURRENCY, |(session_id, entry, mtime_ms), _| {
            // The start of the live process bounds which ended subagent logs are read for background shells.
            let record = live_claude_record(session_id, &[session_id], live);
            let options = ReadOptions {
                max_bytes: load.max_bytes,
                cache_scope,
                scan,
                now_ms,
                live_started_at_ms: record.map(|record| record.started_at),
            };
            let root = self.read_root_signals(entry, index, &options);
            // A resume or copy can refresh the file time without a turn in the last 7 days.
            let last_at_ms = first_known(&[root.signals.latest_event_at_ms.unwrap_or(0.0), *mtime_ms]);
            let has_row = root.signals.entrypoint == "cli" && (is_live(session_id) || is_recent(last_at_ms));
            has_row.then(|| CliSession { session_id: (*session_id).to_owned(), mtime_ms: *mtime_ms, root: Some(root) })
        });
        read.into_iter().flatten().collect()
    }
}

/// `a || b || …`
fn first_known(times: &[f64]) -> f64 {
    times.iter().copied().find(|at_ms| *at_ms != 0.0).unwrap_or(0.0)
}

/// The transcripts that are directly in a project folder, with their session IDs.
fn root_transcripts<'a>(
    index: &'a ProjectIndex,
    projects_dir: &'a str,
) -> impl Iterator<Item = (&'a str, &'a Arc<IndexedFile>)> {
    let is_root = move |file_path: &str| path::dirname(path::dirname(file_path)) == projects_dir;
    let roots = index.files.values().filter(move |entry| is_root(&entry.file_path));
    roots.map(|entry| (transcript_name(&entry.file_path), entry))
}

fn cli_thread(session: &CliSession, record: Option<&LiveRecord>, now_ms: f64) -> Thread {
    let CliSession { session_id, mtime_ms, root } = session;
    let no_transcript = RootSignals::default();
    let root_signals = root.as_ref().unwrap_or(&no_transcript);
    let signals = &root_signals.signals;
    let started_at_ms = record.map_or(0.0, |record| record.started_at);
    let cwd = record.and_then(|record| record.cwd.as_deref()).filter(|cwd| !cwd.is_empty()).unwrap_or(&signals.cwd);
    // The name can have a lone surrogate, which a text of the row cannot.
    let name = record.map(|record| record.name.to_string_lossy()).unwrap_or_default();
    let fallback = format!("Claude Code session {}", js::utf16_slice(session_id, 0, Some(8)));
    let titles = [&name, &signals.custom_title, &signals.agent_name, &fallback];
    let title = titles.into_iter().find(|title| !title.is_empty()).map_or("", String::as_str);
    // A resume writes records with no turn, so the file time and the process start are only fallbacks.
    let updated_at_ms = [signals.latest_event_at_ms.unwrap_or(0.0), mtime_ms.max(started_at_ms), now_ms];
    let created_at_ms = [signals.oldest_event_at_ms.unwrap_or(0.0), started_at_ms, now_ms];
    let thread = Thread {
        id: format!("cli:{session_id}"),
        external_id: session_id.clone(),
        provider: CLAUDE_DESKTOP_CODE.to_owned(),
        provider_label: CLI_LABEL.to_owned(),
        source: "claude-cli".to_owned(),
        surface: "cli".to_owned(),
        title: claude_title(title),
        cwd: cwd.to_owned(),
        project_name: project_name_from_cwd(cwd, CLI_LABEL).to_owned(),
        model: signals.model.clone(),
        created_at_ms: first_known(&created_at_ms),
        updated_at_ms: first_known(&updated_at_ms),
        cli_session_id: session_id.clone(),
        bridge_session_ids: record.and_then(|record| record.bridge_session_id.clone()).into_iter().collect(),
        cli_no_transcript: root.is_none(),
        ..Thread::default()
    };
    base_claude_thread(root_signals, thread)
}
