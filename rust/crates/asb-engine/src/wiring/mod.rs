//! The switchboard: the server of the board with everything behind it (`createSwitchboardServer` of `src/switchboard.mjs`), and `Engine`, the whole
//! engine with the phone gateway, the machine group, and the relay (`runEngine` of `scripts/asb-engine.mjs`).
//!
//! Everything is on the thread of the `LocalSet`; files and programs are on blocking threads. No borrow of a board lives over an `await`.

mod engine;
mod inboxes;
mod opens;
mod scan;
mod services;
mod terminals;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use asb_core::activity::ActivitySource;
use asb_core::activity::claude_messages::{ClaudeMessages, ClaudeMessagesOptions};
use asb_core::activity::messages::{LocalMessages, Machine};
use asb_core::agy::screen::KittyTools;
use asb_core::claude::desktop::default_claude_projects_dir;
use asb_core::claude::registry::ClaudeRegistry;
use asb_core::claude::remote::ClaudeSources;
use asb_core::codex::rows::CodexReader;
use asb_core::js;
use asb_core::machine_group::AsbVersion;
use asb_core::mcode::rows::McodeTools;
use asb_core::opencode::rows::default_open_code_state_dir;
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::{cache_dir, find_executable, state_dir};
use asb_core::positions::ReaderPositions;
use asb_core::reader::LoadError;
use asb_core::resume::{OpenLimit, ResumeTools};
use asb_core::row::local_machine_name;
use asb_core::sources::{AppSource, AppSourceRegistry, RegistryOptions, app_sources_revision};
use asb_core::usage::buckets::Period;
use asb_core::usage::report::UsageSource;

use crate::activity::{ActivityMessages, ActivityServices};
use crate::board::Board;
use crate::board_sync::{BOARD_SYNC_FILE, BoardSync, BoardSyncOptions};
use crate::coverage::{CliCall, CliRun, Coverage, CoverageOptions, OwnMachine};
use crate::gateway::{Device, ReferenceScopes, host_name};
use crate::group::MachineGroup;
use crate::load::{LoadTools, Loader, Readers};
use crate::open::{OpenTools, Opener};
use crate::pending::PendingTracker;
use crate::questions::{RequestStore, SOCKET_GRACE};
use crate::relay::{ExactSend, OnDemandSession, RelaySupervisor};
use crate::server::{AsbServer, Outcome, PhoneActions, RelayActions, ServerOptions};
use crate::snapshot::{Invalidation, SnapshotOptions};
use crate::sounds::{Sound, SoundWatcher, sounds_on};
use crate::sources::SourceRegistry;
use crate::targets::{GroupMember, ReferenceContext};
use crate::usage::{BackupOptions, Clock, FetchRates, LocalFuture, UsageBackup, UsageOptions, UsageService};
use crate::wake::{DesktopWake, WakeOptions};
use crate::watch_paths::{WatchOptions, source_watch_paths};
use crate::watchers::{FileWatch, SystemWatch, WatchedPath};

pub use engine::{Engine, EngineOptions};
pub(crate) use inboxes::{claude_config_home, open_code_bridge_home};
pub use opens::WAKE_WAIT;

/// The time after a file event before its scan.
const WATCH_DEBOUNCE_MS: f64 = 250.0;

/// The message relay for the board.
pub trait BoardRelay: RelayActions {
    /// The paths of the Claude homes with a proxy row.
    fn home_paths(&self, sources: Vec<AppSource>) -> Outcome<Vec<String>>;
    fn open_on_demand(&self, session: OnDemandSession) -> LocalFuture<bool>;
    fn send_exact(&self, send: ExactSend) -> LocalFuture<crate::relay::checks::Outcome>;
}

impl BoardRelay for RelaySupervisor {
    fn home_paths(&self, sources: Vec<AppSource>) -> Outcome<Vec<String>> {
        let relay = self.clone();
        Box::pin(async move { Ok(relay.homes_of(sources).await?.into_iter().map(|home| home.path).collect()) })
    }

    fn open_on_demand(&self, session: OnDemandSession) -> LocalFuture<bool> {
        self.open_on_demand(session)
    }

    fn send_exact(&self, send: ExactSend) -> LocalFuture<crate::relay::checks::Outcome> {
        self.send_exact(send)
    }
}

/// Makes the board of a scan in place of the readers, for tests.
pub type LoadRows = Rc<dyn Fn() -> LocalFuture<Result<Board, LoadError>>>;
pub type RunBridge = Rc<dyn Fn(CliCall) -> LocalFuture<io::Result<CliRun>>>;

/// What the switchboard gets. `new` has the values of an engine with no phones, no group, and no relay; the engine sets the rest, and tests change
/// single members.
pub struct SwitchboardOptions {
    pub env: Env,
    pub home: String,
    pub platform: Platform,
    pub now: Clock,
    /// The folder of the ASB package.
    pub root: String,
    pub asb: AsbVersion,
    pub source_token: String,
    /// The engine scans also when nobody reads.
    pub is_service: bool,
    pub registry: SourceRegistry,
    pub claude_registry: Arc<ClaudeRegistry>,
    pub codex: Arc<CodexReader>,
    pub claude: ClaudeSources,
    pub load_rows: Option<LoadRows>,
    pub watch: Rc<dyn FileWatch>,
    /// `pending.json`; empty for marks in memory only. `board-sync.json` is next to it.
    pub pending_file: String,
    pub palette_file: String,
    /// `last-list.json`; empty for none.
    pub saved_list_file: String,
    /// `layout.json` with the Sounds switch; empty for none.
    pub layout_file: String,
    /// Empty for no ledger, and then there are no message cache and no backups.
    pub usage_ledger_file: String,
    pub usage_backup_file: String,
    pub usage_cache_dir: String,
    pub fetch_rates: FetchRates,
    pub load_tools: LoadTools,
    pub open_tools: OpenTools,
    pub resume_tools: ResumeTools<'static>,
    pub mcode_tools: McodeTools<'static>,
    pub kitty_tools: KittyTools<'static>,
    pub play_sound: Option<Rc<dyn Fn(Sound)>>,
    /// The machine ID is empty for a machine with no identity, whose rows get no full reference.
    pub machine: Rc<dyn Fn() -> Machine>,
    pub reference_scopes: Rc<dyn Fn() -> Option<ReferenceScopes>>,
    pub positions: Option<Arc<ReaderPositions>>,
    pub on_scan_done: Box<dyn Fn()>,
    pub requests: RequestStore,
    pub wake: DesktopWake,
    /// The longest wait of a send for a session that it wakes.
    pub wake_wait: Duration,
    pub group: Option<MachineGroup>,
    pub relay: Option<Rc<dyn BoardRelay>>,
    pub phone: Option<Rc<dyn PhoneActions>>,
    /// The paired phones.
    pub devices: Rc<dyn Fn() -> Outcome<Vec<Rc<Device>>>>,
    pub answer_ready: Rc<dyn Fn() -> bool>,
    pub approve_ready: Rc<dyn Fn() -> bool>,
    pub message_ready: Rc<dyn Fn() -> bool>,
    pub send_text_ready: Rc<dyn Fn() -> bool>,
    /// Runs `asb bridge`.
    pub run_bridge: Option<RunBridge>,
    pub on_stop: Option<Rc<dyn Fn()>>,
}

impl SwitchboardOptions {
    pub fn new(env: &Env, home: &str, root: &str, asb: AsbVersion) -> io::Result<Self> {
        let platform = Platform::CURRENT;
        let registry = AppSourceRegistry::new(&RegistryOptions::new(home, env, platform))?;
        let claude_registry = Arc::new(ClaudeRegistry::default());
        let state = state_dir(env, platform, home);
        let now: Clock = Arc::new(js::now_ms);
        let search_env = env.clone();
        let resume_tools = ResumeTools {
            env: env.clone(),
            find_executable: Box::new(move |name| find_executable(name, platform, &search_env)),
            ..ResumeTools::system(home)
        };
        let machine_name = local_machine_name(&host_name().unwrap_or_default());
        Ok(Self {
            env: env.clone(),
            home: home.to_owned(),
            platform,
            root: root.to_owned(),
            asb,
            source_token: String::new(),
            is_service: false,
            registry: SourceRegistry::new(Arc::new(registry)),
            wake: DesktopWake::new(WakeOptions::new(env, home, claude_registry.clone())),
            claude_registry,
            codex: Arc::default(),
            claude: ClaudeSources::default(),
            load_rows: None,
            watch: Rc::<SystemWatch>::default(),
            pending_file: path::join(&[&state, "pending.json"]),
            palette_file: path::join(&[&state, "palette.json"]),
            saved_list_file: String::new(),
            layout_file: String::new(),
            usage_ledger_file: String::new(),
            usage_backup_file: String::new(),
            usage_cache_dir: cache_dir(env, platform, home),
            fetch_rates: Rc::new(|_, _| Box::pin(async { None })),
            load_tools: LoadTools::system(home, env),
            open_tools: OpenTools::system(home, env),
            resume_tools,
            mcode_tools: McodeTools::system(home, env),
            kitty_tools: KittyTools::system(home),
            play_sound: None,
            machine: Rc::new(move || Machine { machine_id: String::new(), name: machine_name.clone() }),
            reference_scopes: Rc::new(|| None),
            positions: None,
            on_scan_done: Box::new(|| {}),
            requests: RequestStore::new(now.clone(), SOCKET_GRACE),
            now,
            wake_wait: WAKE_WAIT,
            group: None,
            relay: None,
            phone: None,
            devices: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
            answer_ready: Rc::new(|| false),
            approve_ready: Rc::new(|| false),
            message_ready: Rc::new(|| false),
            send_text_ready: Rc::new(|| false),
            run_bridge: None,
            on_stop: None,
        })
    }
}

/// The server comes last, and the services before it use it only at a request.
type ServerCell = Rc<OnceCell<AsbServer>>;

fn server_in(cell: &OnceCell<AsbServer>) -> &AsbServer {
    cell.get().expect("the server is set at the end of `Switchboard::new`")
}

struct Inner {
    options: SwitchboardOptions,
    readers: Rc<Loader>,
    /// Each program is searched one time.
    resume: Arc<ResumeTools<'static>>,
    mcode: Arc<McodeTools<'static>>,
    kitty: Arc<KittyTools<'static>>,
    opener: Opener,
    open_limit: OpenLimit,
    tracker: PendingTracker,
    board_sync: Option<BoardSync>,
    usage: UsageService,
    backup: Option<UsageBackup>,
    messages: Rc<ActivityMessages>,
    coverage: Option<Coverage>,
    sounds: RefCell<Option<SoundWatcher>>,
    /// The state, the time, and the archive mark of each local row of the last scan.
    local_rows: RefCell<HashMap<String, scan::RowMark>>,
    /// Goes up when `local_rows` changed.
    local_changes: Rc<Cell<u64>>,
    server: ServerCell,
}

/// The switchboard. A copy is the same one. Its server and it keep each other, so it stays until the program ends.
#[derive(Clone)]
pub struct Switchboard(Rc<Inner>);

/// What the engine knows at a request, for `targets::ReferenceContext`.
pub(crate) struct Context {
    pub sources: Vec<AppSource>,
    tags: HashMap<String, String>,
    pub machine: Machine,
    members: Vec<GroupMember>,
}

impl Context {
    pub fn with<'a>(&'a self, threads: &'a [asb_core::row::Row]) -> ReferenceContext<'a> {
        ReferenceContext {
            threads,
            sources: &self.sources,
            tags: &self.tags,
            machine: &self.machine,
            members: &self.members,
        }
    }
}

/// The Claude folder of a source: the parent of its transcripts.
pub(crate) fn claude_home_of(source: &AppSource, home: &str) -> String {
    let projects_dir = Some(source.projects_dir()).filter(|folder| !folder.is_empty());
    let projects_dir = projects_dir.unwrap_or_else(|| default_claude_projects_dir(home));
    path::dirname(&projects_dir).to_owned()
}

fn activity_source(source: &AppSource) -> ActivitySource {
    ActivitySource {
        enabled: source.is_enabled(),
        provider: source.provider(),
        data_dir: source.data_dir(),
        projects_dir: source.projects_dir(),
    }
}

fn usage_source(source: &AppSource, home: &str) -> UsageSource {
    UsageSource { is_enabled: source.is_enabled(), provider: source.provider(), source: source.reader_source(home) }
}

/// Keeps the answer for each program name: a scan asks for the same few programs again and again.
fn search_once(tools: ResumeTools<'static>) -> ResumeTools<'static> {
    let find = tools.find_executable;
    let found: Mutex<HashMap<String, Option<String>>> = Mutex::default();
    let find_executable = move |name: &str| {
        let kept = found.lock().unwrap_or_else(PoisonError::into_inner).get(name).cloned();
        if let Some(kept) = kept {
            return Ok(kept);
        }
        let program = find(name)?;
        found.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_owned(), program.clone());
        Ok(program)
    };
    ResumeTools { find_executable: Box::new(find_executable), ..tools }
}

impl Switchboard {
    pub fn new(mut options: SwitchboardOptions) -> Self {
        let (env, home) = (options.env.clone(), options.home.clone());
        let server: ServerCell = Rc::default();
        let tracker = PendingTracker::new(options.pending_file.clone(), options.now.clone());
        let readers = Readers::system(options.codex.clone(), &options.claude, &home, &env);
        let load_tools = std::mem::replace(&mut options.load_tools, LoadTools::system(&home, &env));
        let readers = Rc::new(Loader::new(readers, load_tools));
        let programs = readers.clone();
        let find_programs = Box::new(move || -> LocalFuture<_> {
            let programs = programs.clone();
            Box::pin(async move { programs.open_code_programs().await })
        });
        let open_tools = std::mem::replace(&mut options.open_tools, OpenTools::system(&home, &env));
        let resume_tools = std::mem::replace(&mut options.resume_tools, ResumeTools::system(&home));
        let mcode_tools = std::mem::replace(&mut options.mcode_tools, McodeTools::system(&home, &env));
        let kitty_tools = std::mem::replace(&mut options.kitty_tools, KittyTools::system(&home));
        let local_changes = Rc::default();
        let usage = usage_service(&options, &readers, &local_changes);
        let inner = Inner {
            board_sync: board_sync(&options, &tracker, &server),
            backup: usage_backup(&options, &usage),
            messages: Rc::new(ActivityMessages::new(activity_services(
                &options,
                &readers,
                &local_changes,
                &usage,
                &server,
            ))),
            coverage: coverage(&options, &server),
            sounds: RefCell::new(sound_watcher(&options, &server)),
            readers,
            resume: Arc::new(search_once(resume_tools)),
            mcode: Arc::new(mcode_tools),
            kitty: Arc::new(kitty_tools),
            opener: Opener::new(open_tools, find_programs),
            open_limit: OpenLimit::default(),
            tracker,
            usage,
            local_rows: RefCell::default(),
            local_changes,
            server: server.clone(),
            options,
        };
        let board = Self(Rc::new(inner));
        let _ = server.set(AsbServer::new(board.snapshot_options(), board.server_options()));
        board
    }

    pub fn server(&self) -> &AsbServer {
        server_in(&self.0.server)
    }

    pub fn tracker(&self) -> &PendingTracker {
        &self.0.tracker
    }

    pub fn board_sync(&self) -> Option<&BoardSync> {
        self.0.board_sync.as_ref()
    }

    pub fn usage(&self) -> &UsageService {
        &self.0.usage
    }

    /// The Bridge coverage: the member route, and the updates after a machine update.
    pub fn coverage(&self) -> Option<&Coverage> {
        self.0.coverage.as_ref()
    }

    pub fn wake(&self) -> &DesktopWake {
        &self.0.options.wake
    }

    pub(crate) fn options(&self) -> &SwitchboardOptions {
        &self.0.options
    }

    pub(crate) fn now(&self) -> i64 {
        (self.0.options.now)()
    }

    pub(crate) async fn sources(&self) -> io::Result<Vec<AppSource>> {
        self.0.options.registry.read().await
    }

    /// Stops the scans and the event streams now, then closes the open questions, and gives up the reads of the Claude app cache. The result waits for
    /// the requests that run.
    pub fn close(&self) -> impl Future<Output = ()> + use<> {
        let closed = self.server().close();
        self.0.options.requests.close_all(None);
        self.0.options.claude.remote.stop();
        closed
    }

    /// The ledger and the backups start after the group.
    pub fn start_usage(&self) {
        self.0.usage.start();
        if let Some(backup) = &self.0.backup {
            let backup = backup.clone();
            // The read of its settings starts now, so its log line comes before the one of the engine that runs.
            drop(crate::tasks::run_from_now(async move { backup.start().await }));
        }
    }

    pub async fn stop_usage(&self) {
        if let Some(backup) = &self.0.backup {
            backup.stop().await;
        }
        self.0.usage.stop().await;
    }

    /// The identity for the references: the ID is empty without a tagger, and then no row gets a full reference.
    fn identity(&self) -> (Machine, Option<ReferenceScopes>) {
        let machine = (self.0.options.machine)();
        let tagger = if machine.machine_id.is_empty() { None } else { (self.0.options.reference_scopes)() };
        (machine, tagger)
    }

    fn scope_tags(&self, sources: &[AppSource], tagger: Option<&ReferenceScopes>) -> HashMap<String, String> {
        let tag = |scopes: &ReferenceScopes, source: &AppSource| {
            scopes.tag(&source.provider(), &source.units("dataDir"), &source.units("projectsDir"), &self.0.options.home)
        };
        let tagger = tagger.into_iter();
        tagger.flat_map(|scopes| sources.iter().map(move |source| (source.id(), tag(scopes, source)))).collect()
    }

    /// Read-only: the registered sources with their tags, and the member list that the engine already has.
    pub(crate) async fn context(&self) -> io::Result<Context> {
        let sources = self.sources().await?;
        let (machine, tagger) = self.identity();
        let members = match &self.0.options.group {
            Some(group) => group.status().await.map_err(io::Error::other)?.members,
            None => Vec::new(),
        };
        Ok(Context {
            tags: self.scope_tags(&sources, tagger.as_ref()),
            sources,
            machine: Machine { machine_id: tagger.map(|_| machine.machine_id).unwrap_or_default(), name: machine.name },
            members: members.into_iter().filter(|member| !member.is_self).collect(),
        })
    }

    async fn watched_paths(&self) -> Result<Vec<WatchedPath>, LoadError> {
        let sources = self.sources().await?;
        let options = &self.0.options;
        self.0.readers.readers.retain(&sources, &options.home);
        let paths = source_watch_paths(
            &sources,
            &WatchOptions {
                config_path: options.registry.registry.config_path(),
                home: &options.home,
                env: &options.env,
                platform: options.platform,
                remote: &options.claude.remote,
            },
        );
        Ok(paths.into_iter().map(WatchedPath::from).collect())
    }

    fn snapshot_options(&self) -> SnapshotOptions {
        let options = &self.0.options;
        let (board, reader, paths, revision) = (self.clone(), self.clone(), self.clone(), self.clone());
        let load = Rc::new(move |scans| -> LocalFuture<_> { Box::pin(board.clone().scan(scans)) });
        let machine = options.machine.clone();
        SnapshotOptions {
            source_changed: Box::new(move |source, change| reader.0.readers.readers.invalidate(source, change)),
            watch_paths: Some(Rc::new(move || {
                let board = paths.clone();
                Box::pin(async move { board.watched_paths().await })
            })),
            platform: options.platform,
            debounce_ms: WATCH_DEBOUNCE_MS,
            is_service: options.is_service,
            saved_list_file: options.saved_list_file.clone(),
            machine_id: Rc::new(move || machine().machine_id),
            sources_revision: Rc::new(move || {
                let board = revision.clone();
                Box::pin(async move { Ok(Some(app_sources_revision(&board.sources().await?))) })
            }),
            ..SnapshotOptions::new(&options.env, options.watch.clone(), options.now.clone(), load)
        }
    }

    fn server_options(&self) -> ServerOptions {
        let options = &self.0.options;
        let services = Rc::new(self.clone());
        let (open, read, panel) = (self.clone(), self.clone(), self.clone());
        let (paired, seen, now) = (options.devices.clone(), options.devices.clone(), options.now.clone());
        let machine = options.machine.clone();
        ServerOptions {
            source_token: options.source_token.clone(),
            app_version: options.asb.version.clone(),
            root_dir: options.root.clone(),
            sources_path: options.registry.registry.config_path().to_owned(),
            palette_path: options.palette_file.clone(),
            on_stop: options.on_stop.clone(),
            panel_machines: Some(Rc::new(move || {
                let board = panel.clone();
                Box::pin(async move { Ok(board.panel_machines().await) })
            })),
            rows: Some(services.clone()),
            open_row: Rc::new(move |row, request| {
                let board = open.clone();
                Box::pin(async move { board.open_row(row, request).await })
            }),
            sources: Some(services.clone()),
            read_sources: Rc::new(move || {
                let board = read.clone();
                Box::pin(async move { board.sources().await })
            }),
            phone: options.phone.clone(),
            claude_hook_status: Some(
                self.hook_status(&asb_core::hook_install::claude::HOOK, asb_core::hook_install::claude::hook_targets),
            ),
            codex_hook_status: Some(
                self.hook_status(&asb_core::hook_install::codex::HOOK, asb_core::hook_install::codex::hook_targets),
            ),
            group: options.group.clone().map(|group| Rc::new(group) as _),
            relay: options.relay.clone().map(|relay| relay as _),
            bridge: self.0.coverage.clone().map(|coverage| Rc::new(coverage) as _),
            messages: Some(Rc::new(self.0.messages.clone())),
            usage: Some(services.clone()),
            usage_backup: self.0.backup.clone().map(|backup| Rc::new(backup) as _),
            agent: Some(services),
            requests: Some(options.requests.clone()),
            answer_ready: options.answer_ready.clone(),
            approve_ready: options.approve_ready.clone(),
            message_ready: options.message_ready.clone(),
            send_text_ready: options.send_text_ready.clone(),
            phone_paired: Rc::new(move || {
                let devices = paired();
                Box::pin(async move { Ok(!devices.await?.is_empty()) })
            }),
            phone_seen_within: Rc::new(move |ms| {
                let (devices, since_ms) = (seen(), now() - ms);
                let was_seen = move |device: &Rc<Device>| {
                    let seen_at_ms = device.last_seen_at_ms.get();
                    seen_at_ms > 0 && seen_at_ms >= since_ms
                };
                Box::pin(async move { Ok(devices.await?.iter().any(was_seen)) })
            }),
            watch_agy: Some(self.agy_watcher()),
            bind_row: Some(self.row_binder()),
            type_answer: Some(self.answer_typer()),
            machine_id: Rc::new(move || machine().machine_id),
            claude_reader: options.claude.local.clone(),
            ..ServerOptions::new(&options.env, options.platform, &options.home)
        }
    }
}

/// `None` with no player, so tests are silent.
fn sound_watcher(options: &SwitchboardOptions, server: &ServerCell) -> Option<SoundWatcher> {
    let play_here = options.play_sound.clone()?;
    // On Windows, the board that runs plays: a PowerShell player costs about 60 MB for 5 minutes after each sound.
    let board_plays = options.is_service && options.platform.is_windows();
    let (player, window) = (server.clone(), server.clone());
    let play = move |sound: Sound| {
        if board_plays {
            server_in(&player).play_board_sound(sound.file());
        } else {
            play_here(sound);
        }
    };
    let (is_service, layout_file) = (options.is_service, options.layout_file.clone());
    // The switch is read at each sound, so a change needs no restart.
    let can_play = move || {
        (!is_service || server_in(&window).is_board_open()) && (layout_file.is_empty() || sounds_on(&layout_file))
    };
    Some(SoundWatcher::new(play, can_play))
}

fn board_sync(options: &SwitchboardOptions, tracker: &PendingTracker, server: &ServerCell) -> Option<BoardSync> {
    let group = options.group.clone()?;
    let file = match tracker.file() {
        "" => String::new(),
        file => path::join(&[path::dirname(file), BOARD_SYNC_FILE]),
    };
    let server = server.clone();
    Some(BoardSync::new(BoardSyncOptions {
        file,
        tracker: tracker.clone(),
        group: Rc::new(group),
        now: options.now.clone(),
        on_change: Box::new(move || server_in(&server).invalidate_dashboard("board-sync", Invalidation::SOFT)),
        log: Box::new(asb_core::program::log_error),
    }))
}

/// The token usage of the registered sources and the group. It scans and downloads only when asked.
fn usage_service(options: &SwitchboardOptions, readers: &Rc<Loader>, changes: &Rc<Cell<u64>>) -> UsageService {
    let ledger_file = Some(options.usage_ledger_file.clone()).filter(|file| !file.is_empty());
    let (registry, home, machine) = (options.registry.clone(), options.home.clone(), options.machine.clone());
    let (loader, changes) = (readers.clone(), changes.clone());
    let members = options.group.clone().map(|group| -> Rc<dyn Fn() -> LocalFuture<Vec<_>>> {
        Rc::new(move || {
            let group = group.clone();
            Box::pin(async move { group.activity(Period::All).await.iter().map(|member| member.usage()).collect() })
        })
    });
    UsageService::new(UsageOptions {
        read_sources: Rc::new(move || {
            let (registry, home) = (registry.clone(), home.clone());
            Box::pin(
                async move { Ok(registry.read().await?.iter().map(|source| usage_source(source, &home)).collect()) },
            )
        }),
        machine: Rc::new(move || {
            let Machine { machine_id, name } = machine();
            asb_core::usage::report::Machine { machine_id, name }
        }),
        cache_dir: options.usage_cache_dir.clone(),
        now: options.now.clone(),
        members,
        busy: Rc::new(move || loader.rows().is_working()),
        changes: ledger_file.is_some().then(|| Rc::new(move || changes.get()) as _),
        ledger_file,
        ..UsageOptions::new(options.env.clone(), options.platform, options.home.clone(), options.fetch_rates.clone())
    })
}

/// The document of an export has every member of the group.
async fn export_all(
    group: Option<MachineGroup>,
    usage: UsageService,
) -> Result<asb_core::usage::ledger::ExportDocument, crate::HttpError> {
    let members = match group {
        Some(group) => group.activity(Period::All).await,
        None => Vec::new(),
    };
    usage.export_all(&members.iter().map(|member| member.usage()).collect::<Vec<_>>()).await
}

/// The daily backups exist only with a ledger.
fn usage_backup(options: &SwitchboardOptions, usage: &UsageService) -> Option<UsageBackup> {
    if options.usage_ledger_file.is_empty() || options.usage_backup_file.is_empty() {
        return None;
    }
    let (group, usage, machine) = (options.group.clone(), usage.clone(), options.machine.clone());
    Some(UsageBackup::new(BackupOptions {
        now: options.now.clone(),
        ..BackupOptions::new(
            options.usage_backup_file.clone(),
            options.platform,
            Rc::new(move || machine().machine_id),
            Rc::new(move || Box::pin(export_all(group.clone(), usage.clone()))),
        )
    }))
}

/// The Messages window: the bridge databases of the registered sources, the cached rows (never a forced scan), and the group.
fn activity_services(
    options: &SwitchboardOptions,
    readers: &Rc<Loader>,
    changes: &Rc<Cell<u64>>,
    usage: &UsageService,
    server: &ServerCell,
) -> ActivityServices {
    let has_ledger = !options.usage_ledger_file.is_empty();
    let cache_file = path::join(&[&options.usage_cache_dir, "usage", "claude-message-cache.json"]);
    let claude = ClaudeMessages::new(ClaudeMessagesOptions::new(
        &*options.home,
        if has_ledger { cache_file } else { String::new() },
    ));
    let state_dir = default_open_code_state_dir(&options.env, &options.home);
    let local = Arc::new(LocalMessages::new(state_dir, Some(Box::new(claude))));
    let (registry, machine, now) = (options.registry.clone(), options.machine.clone(), options.now.clone());
    let (rows, titles, loader, changes) = (server.clone(), server.clone(), readers.clone(), changes.clone());
    let usage = usage.clone();
    let group = options.group.clone().map(|group| -> crate::activity::LoadingPeriod<Vec<_>> {
        Box::new(move |period| {
            let group = group.clone();
            Box::pin(async move { Ok(group.activity(period).await.iter().map(|member| member.messages()).collect()) })
        })
    });
    ActivityServices {
        group,
        local_hourly: Some(Box::new(move |period| {
            let (usage, titles) = (usage.clone(), titles.clone());
            Box::pin(async move {
                usage.ready().await;
                let titles = session_titles(&titles).await;
                Ok(usage.local_hourly(period, &|app, id| titles.title_of(app, id)))
            })
        })),
        now: Box::new(move || now()),
        busy: Box::new(move || loader.rows().is_working()),
        changes: has_ledger.then(|| Box::new(move || changes.get()) as _),
        ..ActivityServices::new(
            local,
            Box::new(move || {
                let registry = registry.clone();
                Box::pin(async move { Ok(registry.read().await?.iter().map(activity_source).collect()) })
            }),
            Box::new(move || {
                let board = server_in(&rows).dashboard(false);
                Box::pin(async move { Ok(board.await?.borrow().message_board()) })
            }),
            Box::new(move || machine()),
        )
    }
}

/// A board that cannot be read gives no titles.
async fn session_titles(server: &OnceCell<AsbServer>) -> crate::board::SessionTitles {
    match server_in(server).dashboard(false).await {
        Ok(board) => board.borrow().session_titles(),
        Err(_) => Default::default(),
    }
}

fn coverage(options: &SwitchboardOptions, server: &ServerCell) -> Option<Coverage> {
    let run_bridge = options.run_bridge.clone()?;
    let (registry, machine, server) = (options.registry.clone(), options.machine.clone(), server.clone());
    let asb_version = options.asb.version.clone();
    let relay = options.relay.clone();
    Some(Coverage::new(CoverageOptions {
        group: options.group.clone().map(|group| Rc::new(group) as _),
        remote_peers: relay.map(|relay| Box::new(move || relay.remote_peers()) as _),
        now: options.now.clone(),
        ..CoverageOptions::new(
            Box::new(move |call| run_bridge(call)),
            Box::new(move || {
                let registry = registry.clone();
                Box::pin(async move { registry.read().await.unwrap_or_default() })
            }),
            Box::new(move || Box::pin(server_in(&server).dashboard(false))),
            Box::new(move || {
                let Machine { machine_id, name } = machine();
                OwnMachine { machine_id, name, asb_version: asb_version.clone() }
            }),
            options.platform,
            &options.home,
        )
    }))
}
