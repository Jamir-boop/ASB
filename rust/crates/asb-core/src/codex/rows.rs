//! The threads of a Codex home with the state of their last turn (`loadCodexDashboard` of `src/codex-data.mjs`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;

use serde_json::Value;

use super::database::{StateFiles, THREAD_LIMIT, discover_codex_state_database};
use super::native_read::{GlobalState, codex_native_read_status};
use super::rollout::{
    BlobPaths, CodexCacheStats, DEFAULT_INITIAL_BYTES, DEFAULT_MAX_BYTES, LogPath, RolloutOptions, RolloutReader,
};
use super::signals::{MAX_ARGUMENTS, RolloutSignals, limit_stop_resets_at_ms};
use crate::bridge_rows::{BridgeView, apply_bridge_waits, invalidate_bridge_messages, read_bridge_messages};
use crate::concurrency::map_with_concurrency;
use crate::insights::{SessionTitles, ThreadTree, enrich_threads};
use crate::js;
use crate::limits::SESSION_MESSAGE_WINDOW_MS;
use crate::path;
use crate::positions_api::PositionSection;
use crate::reader::{
    FileChange, FileScan, KeptBySource, LoadError, Loaded, ProviderState, ProviderStatus, ReaderSource, SeenFiles,
    SourceReader,
};
use crate::runtime_text::uninterrupted;
use crate::sqlite::Row;
use crate::thread::{IncomingMessage, Thread, Threads};

const SIGNAL_CONCURRENCY: usize = 6;
const UNREADABLE_MESSAGE: &str = "ASB cannot read the Codex session logs, so Codex cards show Unknown.";
/// An incoming message shows from 5 s before its time. A receiver of ASB Bridge can end with no file change: a load with an open wait also ends
/// after this time.
const EARLY_MESSAGE_MS: f64 = 5_000.0;
const WAIT_CHECK_MS: f64 = 5_000.0;

/// The files and the limits of one load.
#[derive(Clone, Debug, PartialEq)]
pub struct DashboardOptions {
    pub database_path: String,
    pub session_index_path: String,
    pub global_state_path: String,
    /// The scope of the source, or empty.
    pub cache_scope: String,
    /// The ID and the settings of the source, which own its kept load.
    pub source_id: String,
    pub source_settings: String,
    /// The most threads whose log is read.
    pub max_rollouts: usize,
    pub signal_cache_limit: usize,
    pub initial_rollout_bytes: u64,
    pub max_rollout_bytes: u64,
    /// Reads the unread marks of the Codex app.
    pub codex_native_read_enabled: bool,
    /// Only the logs of the board rows and of their unarchived subagents (`rolloutThreadFilter: isSwitchboardRoot`), else all logs.
    pub board_roots_only: bool,
}

impl DashboardOptions {
    /// The files of a Codex home with the limits of the baseline for a caller that gives none.
    pub fn new(codex_dir: &str, database_path: &str) -> Self {
        Self {
            database_path: database_path.to_owned(),
            session_index_path: path::join(&[codex_dir, "session_index.jsonl"]),
            global_state_path: path::join(&[codex_dir, ".codex-global-state.json"]),
            cache_scope: String::new(),
            source_id: String::new(),
            source_settings: String::new(),
            max_rollouts: THREAD_LIMIT,
            signal_cache_limit: THREAD_LIMIT,
            initial_rollout_bytes: DEFAULT_INITIAL_BYTES,
            max_rollout_bytes: DEFAULT_MAX_BYTES,
            codex_native_read_enabled: false,
            board_roots_only: false,
        }
    }

    /// The limits of the board for a source.
    fn of_source(source: &ReaderSource, database_path: &str) -> Self {
        Self {
            cache_scope: source.cache_scope.clone(),
            source_id: source.id.clone(),
            source_settings: source.settings.clone(),
            initial_rollout_bytes: 64 * 1024,
            max_rollout_bytes: 256 * 1024,
            codex_native_read_enabled: true,
            board_roots_only: true,
            ..Self::new(&source.data_dir, database_path)
        }
    }

    fn reads_log_of(&self, thread: &Thread) -> bool {
        !self.board_roots_only || is_switchboard_root(thread)
    }
}

/// A thread that has its own row: no subagent, side chat, or guardian review.
pub fn is_switchboard_root(thread: &Thread) -> bool {
    !thread.is_subagent && !thread.side_chat && !["subagent", "guardian_review"].contains(&&*thread.thread_source)
}

/// The inputs of a load that come from caches keyed by file signatures: the same `Arc` means an unchanged file.
#[derive(Clone)]
struct Inputs {
    rows: Arc<Vec<Row>>,
    session_index: Arc<SessionTitles>,
    global_state: Arc<GlobalState>,
}

impl Inputs {
    fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.rows, &other.rows)
            && Arc::ptr_eq(&self.session_index, &other.session_index)
            && Arc::ptr_eq(&self.global_state, &other.global_state)
    }
}

/// The last load of a source.
struct KeptLoad {
    options: DashboardOptions,
    inputs: Inputs,
    loaded: Loaded,
    at_ms: f64,
    until_ms: f64,
    /// The logs of the scan, also the ones of the other Codex sources: the check of a receiver runs again when a log of another source changes.
    /// The baseline copies the list at the end of the load. All loads of a scan take turns on its one thread, so the other sources have noted their
    /// first logs by then. Here a source can end before another one has begun, so this is the list of the scan itself.
    files: SeenFiles,
    /// See `LogPath`.
    blobs: Arc<BlobPaths>,
}

impl KeptLoad {
    /// No log changed. The baseline fails for a path that is no text.
    fn can_reuse_files(&self, scan: &FileScan) -> Result<bool, LoadError> {
        for file in self.files.files().keys() {
            if self.blobs.contains(file) {
                return Err(LoadError::new("filePath.startsWith is not a function"));
            }
            if !scan.can_reuse(file) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[derive(Default)]
struct KeptSource {
    /// The state database of the last check of the Codex folder.
    database_path: Option<String>,
    load: Option<Arc<KeptLoad>>,
}

#[derive(Default)]
pub struct CodexReader {
    files: StateFiles,
    rollouts: Arc<RolloutReader>,
    kept: KeptBySource<KeptSource>,
}

/// The logs that a load read, by the index of their thread.
type LogReads = Vec<(usize, Arc<RolloutSignals>)>;

impl CodexReader {
    pub fn stats(&self) -> CodexCacheStats {
        self.rollouts.stats()
    }

    /// The sections `codex` and `codexTail` of the positions file.
    pub fn position_sections(&self) -> [Arc<dyn PositionSection>; 2] {
        self.rollouts.position_sections()
    }

    /// The database of a source. A folder with no change keeps its last answer.
    fn database_of(&self, source: &ReaderSource, scan: &FileScan) -> Result<String, LoadError> {
        let ReaderSource { id, settings, .. } = source;
        let kept = self.kept.of(id, settings, |kept| kept.database_path.clone());
        if let Some(kept) = kept.filter(|_| scan.unchanged(&source.data_dir)) {
            return Ok(kept);
        }
        if !uninterrupted(|| fs::metadata(&source.data_dir))?.is_dir() {
            return Err(LoadError::new("The source path is not a directory."));
        }
        let database_path = discover_codex_state_database(&source.data_dir);
        uninterrupted(|| fs::metadata(&database_path))?;
        self.kept.of(id, settings, |kept| kept.database_path = Some(database_path.clone()));
        Ok(database_path)
    }

    pub fn load_dashboard(
        &self,
        options: &DashboardOptions,
        scan: &FileScan,
        now_ms: i64,
    ) -> Result<Loaded, LoadError> {
        let now_ms = now_ms as f64;
        let generation = self.rollouts.generation();
        let inputs = Inputs {
            rows: self.files.read_thread_rows(&options.database_path, THREAD_LIMIT)?,
            session_index: self.files.read_session_index(&options.session_index_path, &options.cache_scope)?,
            global_state: self.files.read_global_state(&options.global_state_path, &options.cache_scope),
        };
        let codex_dir = path::dirname(&options.database_path);
        let DashboardOptions { source_id, source_settings, .. } = options;
        let kept = self.kept.of(source_id, source_settings, |kept| kept.load.clone());
        if let Some(kept) = kept.filter(|kept| {
            kept.options == *options
                && kept.inputs.is_same(&inputs)
                && (kept.at_ms..kept.until_ms).contains(&now_ms)
                && scan.unchanged(codex_dir)
        }) && kept.can_reuse_files(scan)?
        {
            kept.files.files().iter().for_each(|(file, signature)| scan.note_status_file(file, *signature));
            return Ok(kept.loaded.clone());
        }

        let rows = sorted_rows(&inputs.rows);
        let mut threads = enrich_threads(rows.iter().copied(), Some(&inputs.session_index))?;
        if options.codex_native_read_enabled {
            for (thread, row) in threads.iter_mut().zip(&rows) {
                let [account_id, user_id] = ["creator_account_id", "creator_user_id"].map(|name| column(row, name));
                let read = codex_native_read_status(&thread.id, account_id, user_id, &inputs.global_state)
                    .map_err(|error| LoadError::new(error.to_string()))?;
                thread.native_unread = read.native_unread;
                thread.read_status = read.read_status.to_owned();
            }
        }
        let reads = self.read_logs(&threads, &rows, options, scan);
        let provider = if are_logs_unreadable(&threads, &reads, options) {
            ProviderState {
                status: ProviderStatus::Warning,
                message: UNREADABLE_MESSAGE.to_owned(),
                ..ProviderState::default()
            }
        } else {
            ProviderState::default()
        };
        for (index, signals) in &reads {
            apply_signals(&mut threads[*index], signals);
        }
        apply_home_limit(&mut threads, &reads);
        let bridge = read_bridge_messages(codex_dir, now_ms - SESSION_MESSAGE_WINDOW_MS as f64, &options.cache_scope);
        apply_bridge(&mut threads, &bridge);

        let until_ms = end_of_load(&threads, &bridge, now_ms)?;
        let loaded = Loaded { provider, threads: threads.into_iter().map(Arc::new).collect::<Threads>() };
        // A change during this load can be missing in it. The older one does not have the change either, and no later scan reports it again.
        let load = (self.rollouts.generation() == generation).then(|| {
            Arc::new(KeptLoad {
                options: options.clone(),
                inputs,
                loaded: loaded.clone(),
                at_ms: now_ms,
                until_ms,
                files: scan.seen_files(),
                blobs: scan.shared(),
            })
        });
        self.kept.of(source_id, source_settings, |kept| kept.load = load);
        Ok(loaded)
    }

    /// The signals of the first `max_rollouts` threads with a log that has a row or belongs to one.
    fn read_logs(&self, threads: &[Thread], rows: &[&Row], options: &DashboardOptions, scan: &FileScan) -> LogReads {
        let mut tree = ThreadTree::new(threads);
        let mut linked = HashSet::new();
        for thread in threads.iter().filter(|thread| options.reads_log_of(thread)) {
            linked.extend(tree.descendants_of(&thread.id).iter().map(|&index| &*threads[index].id));
        }
        let is_shown =
            |thread: &Thread| options.reads_log_of(thread) || (!thread.archived && linked.contains(&*thread.id));
        let candidates: Vec<(usize, LogPath)> = (0..threads.len())
            .filter(|&index| is_shown(&threads[index]))
            .filter_map(|index| Some((index, LogPath::of_column(column(rows[index], "rollout_path"))?)))
            .take(options.max_rollouts)
            .collect();
        // The engine trusts a scan only while the watch of the Codex folder has no failure.
        let is_trusted = scan.unchanged_except(path::dirname(&options.database_path), |_| true);
        let rollout_options = RolloutOptions {
            initial_bytes: options.initial_rollout_bytes,
            max_bytes: options.max_rollout_bytes,
            signal_cache_limit: options.signal_cache_limit,
            cache_scope: &options.cache_scope,
        };
        map_with_concurrency(&candidates, SIGNAL_CONCURRENCY, |(index, path), _| {
            (*index, self.rollouts.read_log(path, &rollout_options, scan, is_trusted))
        })
    }
}

impl SourceReader for CodexReader {
    fn load(&self, source: &ReaderSource, scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        let database_path = self.database_of(source, scan)?;
        self.load_dashboard(&DashboardOptions::of_source(source, &database_path), scan, now_ms)
    }

    fn invalidate(&self, change: Option<&FileChange>) {
        let file_path = change.map(|change| &*change.file_path).filter(|path| !path.is_empty());
        self.rollouts.invalidate(file_path);
        self.files.invalidate(file_path);
        invalidate_bridge_messages(file_path);
    }

    /// The Bridge messages are not here: the OpenCode sources share their cache, so the engine calls `retain_bridge_scopes` for both.
    fn retain_sources(&self, sources: &[ReaderSource]) {
        let scopes: Vec<String> = sources.iter().map(|source| source.cache_scope.clone()).collect();
        self.rollouts.retain_scopes(&scopes);
        self.files.retain_scopes(&scopes);
    }

    fn retain_kept_loads(&self, source_ids: &[String]) {
        self.kept.retain(source_ids);
    }
}

/// The newest row first.
fn sorted_rows(rows: &[Row]) -> Vec<&Row> {
    let mut rows: Vec<(f64, &Row)> = rows.iter().map(|row| (row_updated_at_ms(row), row)).collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// A column with its own type, which a text field of `Thread` does not keep.
fn column<'a>(row: &'a Row, name: &str) -> &'a Value {
    row.get(name).unwrap_or(&Value::Null)
}

fn row_updated_at_ms(row: &Row) -> f64 {
    let time = |column: &str| row.get(column).map(js::number_of).filter(|time| time.is_finite() && *time > 0.0);
    time("updated_at_ms")
        .or_else(|| time("updated_at").map(|time| if time > 10_000_000_000.0 { time } else { time * 1000.0 }))
        .unwrap_or(0.0)
}

/// The logs of unarchived roots tell whether the reader works. An archived row can have a log that Codex moved.
fn are_logs_unreadable(threads: &[Thread], reads: &LogReads, options: &DashboardOptions) -> bool {
    let is_root = |index: usize| !threads[index].archived && options.reads_log_of(&threads[index]);
    let mut roots = reads.iter().filter(|(index, _)| is_root(*index)).peekable();
    roots.peek().is_some() && roots.all(|(_, signals)| signals.unreadable)
}

fn apply_signals(thread: &mut Thread, signals: &RolloutSignals) {
    let RolloutSignals { lifecycle, questions, .. } = signals;
    let known = |at_ms: Option<f64>| at_ms.filter(|at_ms| *at_ms != 0.0);
    // The row time is the last turn entry of the rollout. The database time stays when the rollout has no turn entry.
    if let Some(at_ms) = known(signals.latest_event_at_ms).or_else(|| known(lifecycle.latest_lifecycle_at_ms)) {
        thread.updated_at_ms = at_ms;
    }
    thread.latest_agent_final_at_ms = signals.latest_agent_final_at_ms.unwrap_or(0.0);
    thread.latest_user_message_at_ms = signals.latest_user_message_at_ms.unwrap_or(0.0);
    thread.latest_lifecycle_at_ms = lifecycle.latest_lifecycle_at_ms.unwrap_or(0.0);
    thread.latest_lifecycle_kind = lifecycle.latest_lifecycle_kind.to_owned();
    thread.latest_task_started_at_ms = lifecycle.latest_task_started_at_ms;
    thread.latest_task_ended_at_ms = lifecycle.latest_task_ended_at_ms;
    thread.latest_task_end_kind = lifecycle.latest_task_end_kind.to_owned();
    thread.awaiting_user_input = questions.awaiting_user_input;
    thread.user_question_blocking = questions.user_question_blocking;
    thread.latest_user_question_at_ms = questions.latest_user_question_at_ms;
    thread.latest_blocking_question_at_ms = questions.latest_blocking_question_at_ms;
    thread.lifecycle_running = lifecycle.agent_running;
    thread.limit_resets_at_ms = lifecycle.limit_resets_at_ms;
    thread.limit_stopped = lifecycle.agent_running == Some(false) && lifecycle.limit_stopped;
    thread.limit_stopped_at_ms = if thread.limit_stopped { lifecycle.limit_stopped_at_ms } else { 0.0 };
    match lifecycle.agent_running {
        Some(true) => {
            thread.agent_running = true;
            thread.agent_started_at_ms = lifecycle.agent_started_at_ms.unwrap_or(0.0);
            thread.agent_activity_at_ms = lifecycle.agent_activity_at_ms;
        }
        Some(false) if !thread.active_goal => {
            thread.agent_running = false;
            thread.agent_started_at_ms = 0.0;
            thread.agent_activity_at_ms = lifecycle.agent_activity_at_ms;
        }
        _ => {}
    }
}

/// A stop uses the newest window record at or before it, of any session of the same Codex home: a retry can fail with no record of its own.
fn apply_home_limit(threads: &mut [Thread], reads: &LogReads) {
    let mut records: Vec<(usize, &RolloutSignals)> =
        reads.iter().map(|(index, signals)| (*index, &**signals)).collect();
    records.retain(|(_, signals)| signals.lifecycle.limit_window_at_ms > 0.0);
    for (index, _) in reads {
        let thread = &mut threads[*index];
        if !thread.limit_stopped {
            continue;
        }
        // The own record comes first, so it wins a tie.
        let own = records.iter().filter(|(owner, _)| owner == index);
        let before_stop = own
            .chain(&records)
            .map(|(_, signals)| &signals.lifecycle)
            .filter(|record| record.limit_window_at_ms <= thread.limit_stopped_at_ms);
        let newest = before_stop
            .reduce(|best, record| if record.limit_window_at_ms > best.limit_window_at_ms { record } else { best });
        thread.limit_resets_at_ms =
            newest.map_or(0.0, |record| limit_stop_resets_at_ms(&record.limit_windows, thread.limit_stopped_at_ms));
    }
}

fn apply_bridge(threads: &mut [Thread], bridge: &BridgeView) {
    let mut incoming: HashMap<&str, Vec<IncomingMessage>> = HashMap::new();
    for message in &bridge.messages {
        let message_in = IncomingMessage { from: message.from.clone(), at_ms: message.at_ms };
        incoming.entry(&message.to).or_default().push(message_in);
    }
    for thread in threads {
        if let Some(messages) = incoming.get(&*thread.id) {
            thread.incoming_messages = messages.clone();
        }
        if let Some(waits) = bridge.waits.get(&thread.id) {
            apply_bridge_waits(thread, waits);
        }
    }
}

/// The first time after `now_ms` when the same files give another result: a message comes into its window or goes out of it, or a wait needs its
/// next check. The baseline gives each time to `Math.min` as one argument.
fn end_of_load(threads: &[Thread], bridge: &BridgeView, now_ms: f64) -> Result<f64, LoadError> {
    let messages = threads.iter().flat_map(|thread| &thread.incoming_messages);
    let times = messages
        .flat_map(|message| [message.at_ms - EARLY_MESSAGE_MS, message.at_ms + SESSION_MESSAGE_WINDOW_MS as f64])
        .map(|time| time + 1.0)
        .filter(|time| *time > now_ms);
    let wait_check = (!bridge.waits.is_empty()).then_some(now_ms + WAIT_CHECK_MS);
    let (count, end) =
        times.chain(wait_check).fold((0, f64::INFINITY), |(count, end), time| (count + 1, end.min(time)));
    if count > MAX_ARGUMENTS { Err(LoadError::new("Maximum call stack size exceeded")) } else { Ok(end) }
}
