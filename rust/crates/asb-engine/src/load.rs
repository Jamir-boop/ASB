//! One scan of all sources: the sessions of every reader, the waits that only the engine knows, the terminals of the OpenCode sessions, and then the
//! board (`loadSwitchboardDashboard`).

use std::cell::{Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Poll;

use crate::tasks::scan_work;
use asb_core::activity::messages::Machine;
use asb_core::agy::rows::AgyReader;
use asb_core::bridge_rows::{BridgeWaits, apply_bridge_waits, retain_bridge_scopes};
use asb_core::claude::question::NextStep;
use asb_core::claude::registry::{LiveRecords, RegistryFolder, RegistryIo, RegistryReads, live_processes_changed};
use asb_core::claude::remote::ClaudeSources;
use asb_core::codex::rows::CodexReader;
use asb_core::data_cache::{StatSignature, path_signature};
use asb_core::js::{self, Units};
use asb_core::kitty_window::default_kitty;
use asb_core::mcode::rows::{McodeReader, McodeTools};
use asb_core::opencode::kitty::{TerminalSessions, open_code_terminal_sessions, open_code_window_title};
use asb_core::opencode::rows::{OpenCodeReader, default_open_code_state_dir};
use asb_core::opencode_app::{cached_open_code_rune_handler, invalidate_open_code_rune, open_code_rune_sessions};
use asb_core::path;
use asb_core::pi::PiReader;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::find_executable;
use asb_core::process::RunError;
use asb_core::reader::{
    FileChange, FileScan, LoadError, Loaded, ProviderStatus, ReaderSource, SourceReader, WatchState,
};
use asb_core::row::key;
use asb_core::sources::{AppSource, ProviderEntry, check_source_folder, number_app_sources, source_name};
use asb_core::thread::{Field, Thread, Threads};
use tokio::sync::OnceCell;

use crate::board::{Board, BuildOptions, RowState, build_switchboard_dashboard};
use crate::status::{CLAUDE, has_row, switchboard_status};

/// One OpenCode terminal scan for this time, so a dashboard build does not scan `/proc` more often.
const OPEN_CODE_TERMINAL_MS: i64 = 5_000;

/// The open next-step question of a thread.
pub type NextStepOf = Box<dyn Fn(&Thread) -> Option<NextStep>>;

/// The session readers of the engine, one for each app.
pub struct Readers {
    pub codex: Arc<dyn SourceReader>,
    pub claude: Arc<dyn SourceReader>,
    pub opencode: Arc<dyn SourceReader>,
    pub agy: Arc<dyn SourceReader>,
    pub pi: Arc<dyn SourceReader>,
    pub mcode: Arc<dyn SourceReader>,
    /// `ClaudeReader::next_step_question`: it reads a live flag, so the board asks for it at each scan.
    pub next_step: NextStepOf,
}

impl Readers {
    /// The readers of this system. Other parts of the engine use the readers of Codex and Claude too.
    pub fn system(codex: Arc<CodexReader>, claude: &ClaudeSources, home: &str, env: &Env) -> Self {
        let local = claude.local.clone();
        Self {
            codex,
            claude: Arc::new(claude.clone()),
            opencode: Arc::new(OpenCodeReader::new(default_open_code_state_dir(env, home))),
            agy: Arc::new(AgyReader::system(home)),
            pi: Arc::new(PiReader::new(env, home, Platform::CURRENT)),
            mcode: Arc::new(McodeReader::new(McodeTools::system(home, env))),
            next_step: Box::new(move |thread| local.next_step_question(thread)),
        }
    }

    fn all(&self) -> [&Arc<dyn SourceReader>; 6] {
        [&self.codex, &self.claude, &self.opencode, &self.agy, &self.pi, &self.mcode]
    }

    fn of(&self, provider: &str) -> &Arc<dyn SourceReader> {
        match provider {
            "codex" => &self.codex,
            "opencode" => &self.opencode,
            "antigravity" => &self.agy,
            "pi" => &self.pi,
            "mcode" => &self.mcode,
            _ => &self.claude,
        }
    }

    /// A watched file changed. Only Codex and Claude keep reads that need this.
    pub fn invalidate(&self, source: &str, change: &FileChange) {
        if source == "codex" { &self.codex } else { &self.claude }.invalidate(Some(change));
    }

    /// The sources changed.
    pub fn invalidate_all(&self) {
        for reader in [&self.codex, &self.claude, &self.opencode] {
            reader.invalidate(None);
        }
        invalidate_open_code_rune();
    }

    /// Drops the cached reads of the sources that are off or gone (`retainSourceCaches`).
    pub fn retain(&self, sources: &[AppSource], home: &str) {
        let enabled = |provider: &str| -> Vec<ReaderSource> {
            let sources = sources.iter().filter(|source| source.is_enabled() && source.provider() == provider);
            sources.map(|source| source.reader_source(home)).collect()
        };
        let (codex, opencode) = (enabled("codex"), enabled("opencode"));
        // OpenCode rows read their receiver databases through the Codex bridge message cache, with the OpenCode source scope.
        retain_bridge_scopes(codex.iter().chain(&opencode).map(|source| source.cache_scope.clone()));
        self.codex.retain_sources(&codex);
        self.opencode.retain_sources(&opencode);
        self.claude.retain_sources(&enabled(CLAUDE));
    }
}

/// `kitty` and `opencode` on the PATH of a Linux system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodePrograms {
    pub kitty: String,
    pub opencode: String,
}

/// `kitty` with these arguments, and its output.
pub type Kitty = Arc<dyn Fn(&[&str]) -> Result<String, RunError> + Send + Sync>;

/// What a scan takes from the system besides the session stores. Tests give their own.
pub struct LoadTools {
    pub home: String,
    pub env: Env,
    pub platform: Platform,
    pub proc_dir: String,
    pub kitty: Kitty,
    /// The link type of the installed OpenCode app or Rune.
    pub find_rune: Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
    pub find_programs: Arc<dyn Fn() -> io::Result<Option<OpenCodePrograms>> + Send + Sync>,
}

impl LoadTools {
    pub fn system(home: &str, env: &Env) -> Self {
        let platform = Platform::CURRENT;
        let (rune_home, rune_env, search_env) = (home.to_owned(), env.clone(), env.clone());
        Self {
            home: home.to_owned(),
            env: env.clone(),
            platform,
            proc_dir: "/proc".to_owned(),
            kitty: Arc::new(default_kitty),
            find_rune: Arc::new(move || cached_open_code_rune_handler(&rune_env, &rune_home, platform, js::now_ms())),
            find_programs: Arc::new(move || {
                let find = |name| find_executable(name, platform, &search_env);
                let (kitty, opencode) = (find("kitty")?, find("opencode")?);
                Ok(kitty.zip(opencode).map(|(kitty, opencode)| OpenCodePrograms { kitty, opencode }))
            }),
        }
    }
}

/// What the engine gives one scan.
pub struct LoadInput<'a> {
    pub sources: &'a [AppSource],
    pub machine: &'a Machine,
    /// The state of the watchers, for a scan that trusts them; `None` for a full scan. All apps but Codex share the second one.
    pub codex_watch: Option<WatchState>,
    pub other_watch: Option<WatchState>,
    pub now_ms: i64,
}

/// The time of each open approval that only the engine knows, by session ID. The scan asks for them after its file reads.
#[derive(Clone, Debug, Default)]
pub struct OpenApprovals {
    pub codex: HashMap<String, f64>,
    pub agy: HashMap<String, f64>,
}

struct TerminalScan {
    at_ms: i64,
    /// Empty while the scan runs; `Some(None)` when it failed.
    result: Rc<OnceCell<Option<Arc<TerminalSessions>>>>,
}

type Programs = Rc<OnceCell<Result<Option<Rc<OpenCodePrograms>>, LoadError>>>;

/// The scans of one engine, with everything that one scan keeps for the next. It stays on the thread of the engine; the files are read on blocking
/// threads.
pub struct Loader {
    pub readers: Readers,
    tools: LoadTools,
    /// The settings of each source whose folder a load found good (`source-options`). The readers of Codex and Claude check their folders themselves.
    checked_folders: RefCell<HashMap<String, String>>,
    terminals: RefCell<Option<TerminalScan>>,
    programs: Programs,
    rows: RefCell<RowState>,
}

/// A blocking task that panicked, which counts as a failed load.
fn stopped(error: tokio::task::JoinError) -> LoadError {
    LoadError::new(error.to_string())
}

impl Loader {
    pub fn new(readers: Readers, tools: LoadTools) -> Self {
        Self {
            readers,
            tools,
            checked_folders: RefCell::default(),
            terminals: RefCell::default(),
            programs: Rc::default(),
            rows: RefCell::default(),
        }
    }

    /// What the last scan kept of the rows.
    pub fn rows(&self) -> Ref<'_, RowState> {
        self.rows.borrow()
    }

    /// The next scan makes each row again.
    pub fn forget_rows(&self) {
        self.rows.borrow_mut().forget_rows();
    }

    /// `kitty` and `opencode`, when both are on the PATH of this Linux system. One lookup for each engine, also when it fails.
    pub async fn open_code_programs(&self) -> Result<Option<Rc<OpenCodePrograms>>, LoadError> {
        if self.tools.platform != Platform::Linux {
            return Ok(None);
        }
        let find = || async {
            let find_programs = self.tools.find_programs.clone();
            let found = scan_work(move || find_programs()).await.map_err(stopped)?;
            Ok(found?.map(Rc::new))
        };
        self.programs.get_or_init(find).await.clone()
    }

    /// The live OpenCode terminals from one scan in 5 s; a second caller waits for the scan that runs. `None`: no scan.
    async fn open_code_terminals(&self, now_ms: i64) -> Option<Arc<TerminalSessions>> {
        if self.tools.platform != Platform::Linux {
            return None;
        }
        let result = {
            let mut kept = self.terminals.borrow_mut();
            let is_fresh =
                |scan: &&TerminalScan| !scan.result.initialized() || now_ms - scan.at_ms < OPEN_CODE_TERMINAL_MS;
            match kept.as_ref().filter(is_fresh) {
                Some(scan) => scan.result.clone(),
                None => kept.insert(TerminalScan { at_ms: now_ms, result: Rc::default() }).result.clone(),
            }
        };
        let scan = || async {
            let (proc_dir, kitty) = (self.tools.proc_dir.clone(), self.tools.kitty.clone());
            let scan = scan_work(move || open_code_terminal_sessions(&proc_dir, |args| kitty(args)));
            scan.await.ok().map(Arc::new)
        };
        result.get_or_init(scan).await.clone()
    }

    /// The link type of the OpenCode app, and the sessions that a running app shows. The first needs an OpenCode session of this PC, and the second a
    /// terminal scan.
    async fn open_code_app(
        &self,
        has_local_session: bool,
        has_scan: bool,
        now_ms: i64,
    ) -> Result<(Option<&'static str>, Arc<HashSet<String>>), LoadError> {
        if !has_local_session && !has_scan {
            return Ok(Default::default());
        }
        let LoadTools { home, env, platform, proc_dir, find_rune, .. } = &self.tools;
        let (home, env, platform, proc_dir) = (home.clone(), env.clone(), *platform, proc_dir.clone());
        let find_rune = find_rune.clone();
        let read = scan_work(move || {
            let scheme = if has_local_session { find_rune() } else { None };
            let shown = has_scan.then(|| open_code_rune_sessions(platform, &proc_dir, &env, &home, now_ms));
            (scheme, shown.unwrap_or_default())
        });
        read.await.map_err(stopped)
    }

    /// The load of one source on a blocking thread. `None` for a source that is off.
    async fn load_source(&self, source: &AppSource, scan: FileScan, now_ms: i64) -> Option<Result<Loaded, LoadError>> {
        if !source.is_enabled() {
            return None;
        }
        let provider = source.provider();
        let reader = self.readers.of(&provider).clone();
        let source = source.reader_source(&self.tools.home);
        let checks_itself = matches!(&*provider, "codex" | CLAUDE);
        let is_checked = self.checked_folders.borrow().get(&source.id) == Some(&source.settings);
        let (id, settings) = (source.id.clone(), source.settings.clone());
        let load = scan_work(move || {
            let mut is_folder_good = checks_itself;
            if !checks_itself {
                // A trusted scan with no change in this folder keeps the last good answer.
                let folder = path::join(&[&source.data_dir, "claude-code-sessions"]);
                if !(is_checked && scan.unchanged(&folder))
                    && let Err(error) = check_source_folder(&source.data_dir)
                {
                    return (false, Err(error));
                }
                is_folder_good = true;
            }
            (is_folder_good, reader.load(&source, &scan, now_ms))
        });
        let (is_folder_good, loaded) = match load.await {
            Ok(result) => result,
            Err(error) => return Some(Err(stopped(error))),
        };
        if is_folder_good && !checks_itself {
            self.checked_folders.borrow_mut().insert(id, settings);
        }
        Some(loaded)
    }

    /// Reads all sources and makes the board. A source that fails has only its own state in the board.
    pub async fn load(
        &self,
        input: LoadInput<'_>,
        open_approvals: impl FnOnce() -> OpenApprovals,
    ) -> Result<Board, LoadError> {
        let LoadInput { sources, machine, codex_watch, other_watch, now_ms } = input;
        let sources = number_app_sources(sources);
        self.start_scan(&sources);
        let scan_of = |watch: Option<WatchState>| {
            watch.map_or_else(FileScan::untrusted, |state| FileScan::trusted(state, self.tools.platform))
        };
        let (codex_scan, other_scan) = (scan_of(codex_watch), scan_of(other_watch));
        let loads = sources.iter().enumerate().map(|(index, source)| {
            let scan = if source.provider() == "codex" { &codex_scan } else { &other_scan };
            self.load_source(source, scan.of_source(index), now_ms)
        });
        let results = join_all(loads).await;
        let providers = sources.iter().zip(&results).map(|(source, result)| provider_entry(source, result.as_ref()));
        let providers = providers.collect();
        // Apply the current waits after the cached file reads, without changing any cached thread.
        let approvals = open_approvals();
        let mut threads = Threads::new();
        for (source, result) in sources.iter().zip(results) {
            let Some(Ok(loaded)) = result else { continue };
            let mark = SourceMark::new(source, &approvals);
            threads.extend(loaded.threads.iter().map(|thread| Arc::new(mark.thread(thread))));
        }
        let threads = one_row_for_each_cli_session(threads);
        let is_open_code = |thread: &&Arc<Thread>| thread.provider == "opencode";
        let has_open_code = threads.iter().any(|thread| is_open_code(&thread));
        let terminals = if has_open_code { self.open_code_terminals(now_ms).await } else { None };
        let has_local = threads.iter().filter(is_open_code).any(|thread| !thread.remote);
        let (rune_scheme, shown) = self.open_code_app(has_local, terminals.is_some(), now_ms).await?;
        let marked = terminals.map(|scan| mark_open_code_terminals(&threads, &scan, &shown));
        let options = BuildOptions {
            now_ms: now_ms as f64,
            machine,
            has_open_code_programs: self.open_code_programs().await?.is_some(),
            rune_scheme,
            next_step: &*self.readers.next_step,
        };
        let mut rows = self.rows.borrow_mut();
        let mut board =
            build_switchboard_dashboard(marked.as_ref().unwrap_or(&threads), providers, &options, &mut rows);
        board.hidden.source_check = Some(SourceCheck::new(&board, &threads, &codex_scan, &other_scan, options.now_ms));
        Ok(board)
    }

    /// Drops what the sources that are off or gone kept.
    fn start_scan(&self, sources: &[AppSource]) {
        let home = &self.tools.home;
        self.readers.retain(sources, home);
        // The baseline has one place for the kept loads of a source ID: a scan of a source that is on with other settings, also of another app, drops
        // the old ones. A source that is off keeps its place.
        for reader in self.readers.all() {
            let is_kept =
                |source: &&AppSource| !source.is_enabled() || Arc::ptr_eq(self.readers.of(&source.provider()), reader);
            let ids: Vec<String> = sources.iter().filter(is_kept).map(AppSource::id).collect();
            reader.retain_kept_loads(&ids);
        }
        self.checked_folders.borrow_mut().retain(|id, settings| {
            let mut sources = sources.iter().filter(|source| source.id() == *id);
            sources.any(|source| !source.is_enabled() || source.reader_source(home).settings == *settings)
        });
    }
}

/// `Promise.all`: every future starts at once, and the results have the order of the futures.
pub(crate) async fn join_all<T>(futures: impl IntoIterator<Item = impl Future<Output = T>>) -> Vec<T> {
    let mut futures: Vec<_> = futures.into_iter().map(|future| (Box::pin(future), None)).collect();
    poll_fn(|context| {
        let mut is_ready = true;
        for (future, result) in &mut futures {
            if result.is_none() {
                match future.as_mut().poll(context) {
                    Poll::Ready(value) => *result = Some(value),
                    Poll::Pending => is_ready = false,
                }
            }
        }
        if is_ready { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
    futures.into_iter().filter_map(|(_, result)| result).collect()
}

/// The state of a source in the board.
fn provider_entry(source: &AppSource, result: Option<&Result<Loaded, LoadError>>) -> ProviderEntry {
    let label = source.label();
    let state = result.and_then(|result| result.as_ref().ok()).map(|loaded| &loaded.provider);
    let error = result.and_then(|result| result.as_ref().err());
    let cannot_read = || ("error", format!("Cannot read {label} sessions. Check the local session store."));
    let (status, message) = if !source.is_enabled() {
        ("disabled", String::new())
    } else if !source.is_builtin() && source.launcher().is_empty() {
        ("error", format!("Select an installed app launcher for {label}."))
    } else if let Some(error) = error {
        if error.is_missing() { ("missing", String::new()) } else { cannot_read() }
    } else {
        match state {
            Some(state) if state.status == ProviderStatus::Error => cannot_read(),
            Some(state) if state.status == ProviderStatus::Warning => {
                let of_reader = Some(state.message.clone()).filter(|message| !message.is_empty());
                ("warning", of_reader.unwrap_or_else(|| format!("Some {label} session files cannot be read.")))
            }
            Some(state) if !state.installed => ("missing", String::new()),
            _ => ("ready", String::new()),
        }
    };
    ProviderEntry {
        id: source.id(),
        label,
        status,
        provider: Some(source.provider()),
        color: Some(source.color()),
        message,
    }
}

/// What each thread gets from its source.
struct SourceMark<'a> {
    /// The template of the source fields.
    fields: Thread,
    /// Before the IDs of an added source, with a colon; empty for a default one.
    scope: String,
    approvals: Option<&'a HashMap<String, f64>>,
}

impl<'a> SourceMark<'a> {
    fn new(source: &AppSource, approvals: &'a OpenApprovals) -> Self {
        let (id, label) = (source.id(), source.label());
        Self {
            scope: if source.is_builtin() { String::new() } else { format!("{id}:") },
            approvals: match &*source.provider() {
                "codex" => Some(&approvals.codex),
                "antigravity" => Some(&approvals.agy),
                _ => None,
            },
            fields: Thread {
                source_name: source_name(&label, &id),
                source_id: id,
                source_label: label,
                source_number: source.source_number(),
                source_count: source.source_count(),
                source_color: Some(source.color()),
                source_show_marker: source.shows_marker(),
                source_can_open: Some(source.is_builtin() || !source.launcher().is_empty()),
                source_data_dir: source.data_dir(),
                ..Thread::default()
            },
        }
    }

    /// A copy of the thread with the open approval, the source, and the ID of the board.
    fn thread(&self, thread: &Thread) -> Thread {
        let mut thread = thread.clone();
        if thread.external_id.is_empty() {
            thread.external_id.clone_from(&thread.id);
        }
        let approval_at_ms = self.approvals.and_then(|approvals| approvals.get(&thread.external_id));
        if let Some(approval_at_ms) = approval_at_ms.filter(|_| !thread.remote && has_row(&thread)) {
            let waits = BridgeWaits { approvals: 1, approval_at_ms: *approval_at_ms, ..BridgeWaits::default() };
            apply_bridge_waits(&mut thread, &waits);
        }
        for id in [&mut thread.id, &mut thread.parent_thread_id] {
            if !id.is_empty() {
                id.insert_str(0, &self.scope);
            }
        }
        let fields = &self.fields;
        thread.source_id.clone_from(&fields.source_id);
        thread.source_label.clone_from(&fields.source_label);
        thread.source_name.clone_from(&fields.source_name);
        thread.source_number = fields.source_number;
        thread.source_count = fields.source_count;
        thread.source_color.clone_from(&fields.source_color);
        thread.source_show_marker = fields.source_show_marker;
        thread.source_can_open = fields.source_can_open;
        thread.source_data_dir.clone_from(&fields.source_data_dir);
        thread
    }
}

/// Two Claude sources that share a registry folder (`asb bridge link-claude`) both list a live CLI session: keep one row, the one with a transcript, else
/// the first in source order.
fn one_row_for_each_cli_session(threads: Threads) -> Threads {
    struct Listed {
        kept: usize,
        listings: u32,
        transcripts: u32,
    }
    let is_cli = |thread: &Thread| thread.source == "claude-cli";
    let mut sessions: HashMap<String, Listed> = HashMap::new();
    for (index, thread) in threads.iter().enumerate().filter(|(_, thread)| is_cli(thread)) {
        let first = Listed { kept: index, listings: 0, transcripts: 0 };
        let listed = sessions.entry(thread.external_id.clone()).or_insert(first);
        if threads[listed.kept].cli_no_transcript && !thread.cli_no_transcript {
            listed.kept = index;
        }
        listed.listings += 1;
        listed.transcripts += u32::from(!thread.cli_no_transcript);
    }
    let unique = threads.into_iter().enumerate().filter_map(|(index, mut thread)| {
        if is_cli(&thread)
            && let Some(listed) = sessions.get(&thread.external_id)
        {
            if listed.kept != index {
                return None;
            }
            // The origin is known only when exactly one listing has a transcript; the first displayed source is not evidence.
            if listed.listings > 1 && listed.transcripts != 1 {
                Arc::make_mut(&mut thread).cli_shared_source = true;
            }
        }
        Some(thread)
    });
    unique.collect()
}

/// Marks each local OpenCode session with the terminal or the OpenCode app that shows it now (`markOpenCodeTerminals`).
fn mark_open_code_terminals(threads: &Threads, scan: &TerminalSessions, in_app: &HashSet<String>) -> Threads {
    let is_local = |thread: &Thread| thread.provider == "opencode" && !thread.remote && !thread.archived;
    let mut by_title: HashMap<Units, Option<usize>> = HashMap::new();
    let mut by_folder: HashMap<(&str, Units), Option<usize>> = HashMap::new();
    // An ambiguous key never selects a session.
    for (index, thread) in threads.iter().enumerate().filter(|(_, thread)| is_local(thread)) {
        let title = open_code_window_title(&thread.title);
        by_folder.entry((&thread.cwd, title.clone())).and_modify(|found| *found = None).or_insert(Some(index));
        by_title.entry(title).and_modify(|found| *found = None).or_insert(Some(index));
    }
    let mut pids = HashMap::new();
    for shown in &scan.shown {
        let title = Units::from(&*shown.title);
        let of_title = by_title.get(&title).copied().flatten();
        if let Some(index) = by_folder.get(&(&*shown.cwd, title)).copied().flatten().or(of_title) {
            pids.insert(index, shown.pid);
        }
    }
    let marked = threads.iter().enumerate().map(|(index, thread)| {
        if !is_local(thread) {
            return thread.clone();
        }
        let mut thread = Thread::clone(thread);
        let pid = pids.get(&index);
        thread.terminal_pid = pid.map_or(Field::Null, |pid| Field::Value(*pid));
        if pid.is_some() || scan.ids.contains(&thread.external_id) {
            thread.in_terminal = true;
        } else if in_app.contains(&thread.external_id) {
            thread.in_rune = true;
        }
        Arc::new(thread)
    });
    marked.collect()
}

/// A change that the check of the active sessions found with no event of a watcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceHint {
    /// `codex` or `claude`, for `Readers::invalidate`.
    pub source: &'static str,
    /// An empty path is a process that ended. As after an event with no name, the next scan of the source must then be a full one.
    pub change: FileChange,
}

/// The files and processes of the active sessions of a scan (`checkSourceStatus`).
#[derive(Clone, Debug)]
pub struct SourceCheck {
    files: Vec<(&'static str, String, StatSignature)>,
    processes: Vec<(RegistryFolder, LiveRecords)>,
}

impl SourceCheck {
    fn new(board: &Board, threads: &Threads, codex_scan: &FileScan, other_scan: &FileScan, now_ms: f64) -> Self {
        let is_active = |state: &str| matches!(state, "working" | "waiting");
        let rows = board.threads.iter().filter(|row| is_active(row.text(key::STATE)) && !row.flag(key::ARCHIVED));
        let active: HashSet<&str> = rows.map(|row| row.text(key::ID)).collect();
        let mut session_ids = HashSet::new();
        let mut rollouts = HashSet::new();
        for thread in threads {
            let has_active_row = active.contains(&*thread.id);
            if has_active_row {
                session_ids.extend([&thread.cli_session_id].into_iter().chain(&thread.prior_cli_session_ids));
            }
            if has_active_row || (thread.is_subagent && is_active(switchboard_status(thread, now_ms).state)) {
                rollouts.insert(&*thread.rollout_path);
            }
        }
        session_ids.retain(|id| !id.is_empty());
        rollouts.remove("");
        let is_of_active = |file: &str| {
            let name = path::basename(file);
            let session = name.strip_suffix(".jsonl").unwrap_or(name);
            name == "main.log"
                || session_ids.iter().any(|id| session == **id || file.contains(&format!("{0}{id}{0}", path::SEP)))
        };
        let codex = codex_scan.status_files().into_iter().filter(|(file, _)| rollouts.contains(&**file));
        let claude = other_scan.status_files().into_iter().filter(|(file, _)| is_of_active(file));
        Self {
            files: codex
                .map(|(file, info)| ("codex", file, info))
                .chain(claude.map(|(file, info)| ("claude", file, info)))
                .collect(),
            processes: other_scan.shared::<RegistryReads>().live_records().into_iter().collect(),
        }
    }

    /// Looks at the files and the processes again. It reads files, so call it on a blocking thread.
    pub fn run(&self) -> Vec<SourceHint> {
        let mut hints = Vec::new();
        for (source, file_path, last) in &self.files {
            let current = path_signature(file_path).ok();
            if !current.is_some_and(|now| now.size == last.size && now.mtime_ms == last.mtime_ms) {
                let change = FileChange { file_path: file_path.clone(), index: current.is_none() };
                hints.push(SourceHint { source, change });
            }
        }
        let has_ended = |(folder, records): &(RegistryFolder, LiveRecords)| {
            live_processes_changed(records, folder.1, &RegistryIo::system())
        };
        if self.processes.iter().any(has_ended) {
            let change = FileChange { file_path: String::new(), index: true };
            hints.push(SourceHint { source: "claude", change });
        }
        hints
    }
}
