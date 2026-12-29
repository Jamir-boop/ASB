//! The state of the usage (port of `createActivityUsage` of `src/activity-usage.mjs`). It reads the Codex rollouts, the Claude transcripts, and
//! the databases of the enabled sources, read-only. The scan is lazy: the first call starts it in the background and gets the records found so far.
//! A refresh reads only the new bytes of a grown file, and a private disk cache keeps the results across engine restarts. Only `report` loads the
//! LiteLLM prices (24-hour disk cache).

use std::cell::{RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write as _};
use std::rc::{Rc, Weak as RcWeak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use asb_core::data_cache::path_signature;
use asb_core::js;
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::cache_dir;
use asb_core::program::log_error;
use asb_core::safe_file::{read_private_json, write_private_file, write_private_json};
use asb_core::usage::buckets::{HourRecord, Period};
use asb_core::usage::format_antigravity::{AntigravityCache, antigravity_roots, read_antigravity_usage};
use asb_core::usage::ledger::{
    ExportDocument, ExportMachine, Ledger, LoadedLedger, NOT_AN_EXPORT, Records, encode_ledger, load_ledger,
    merge_records, rekey_records, valid_record,
};
use asb_core::usage::rates::{MAX_RATES_BYTES, RATES_FETCH_TIMEOUT_MS, RateLoad, RateLoader};
use asb_core::usage::report::{
    DatabaseProvider, DatabaseRoot, LedgerViews, Machine, Member, ReportInput, ScanState, TimeZone, TitleOf,
    UsageRoots, UsageSource, adopt_self, all_parts, can_keep_member, export_name, first_tier_hour, import_machines,
    imported_only, keep_member, ledger_views, list_transcripts, live_records, local_hourly, member_records,
    select_transcripts, session_id_of, usage_report, usage_roots,
};
use asb_core::usage::scan::{
    MAX_CACHE_FILES, SCAN_REST_RATIO, ScanCache, ScanEntry, YieldTimers, Yielder, encode_usage_sessions,
    load_usage_cache, load_usage_sessions, path_key, save_usage_cache, save_usage_sessions, scan_file,
};
use asb_core::usage::sql_mcode::{mcode_databases, read_mcode_usage};
use asb_core::usage::sql_opencode::{open_code_databases, open_usage_database, read_open_code_usage};
use asb_core::usage::{Part, UsageRecord};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{spawn_blocking, spawn_local};

use super::{LocalFuture, Shared, Timer, blocking};
use crate::HttpError;
use crate::http::fetch;
use crate::http::tls::WebClient;

const MINUTE_MS: i64 = 60 * 1000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
pub const REFRESH_MS: i64 = 10_000;
/// Live transcripts change in almost every scan; a missed save costs only a read of the new bytes after a restart.
pub const SAVE_INTERVAL_MS: i64 = 5 * MINUTE_MS;
/// The ledger: the first background scan, the next ones, and the idle time after the last usage request that frees the scan cache.
pub const LEDGER_FIRST_MS: i64 = 10 * MINUTE_MS;
pub const LEDGER_REFRESH_MS: i64 = HOUR_MS;
pub const RELEASE_AFTER_MS: i64 = 2 * MINUTE_MS;

/// Milliseconds since 1970. The blocking jobs also ask for it.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
/// The body of a 2xx reply to a GET of (URL, `accept`), else `None`, in the limits of `asb_core::usage::rates`.
pub type FetchRates = Rc<dyn Fn(String, String) -> LocalFuture<Option<Vec<u8>>>>;

/// `FetchRates` over the network.
pub fn fetch_rates(web: Arc<WebClient>) -> FetchRates {
    Rc::new(move |url, accept| {
        let web = Arc::clone(&web);
        Box::pin(async move {
            let total = Duration::from_millis(RATES_FETCH_TIMEOUT_MS);
            let (status, body) = fetch(&url, &[("accept", accept)], &web, total, MAX_RATES_BYTES).await.ok()?;
            (200..300).contains(&status).then_some(body)
        })
    })
}

pub struct UsageOptions {
    pub read_sources: Rc<dyn Fn() -> LocalFuture<io::Result<Vec<UsageSource>>>>,
    pub machine: Rc<dyn Fn() -> Machine>,
    pub cache_dir: String,
    pub now: Clock,
    pub fetch: FetchRates,
    pub home: String,
    pub env: Env,
    pub platform: Platform,
    /// `None`: the time zone of the system.
    pub time_zone: Option<TimeZone>,
    pub refresh_ms: i64,
    pub log: Rc<dyn Fn(&str)>,
    pub max_cache_files: usize,
    pub ledger_file: Option<String>,
    /// The group members with their usage of all time, for the background refresh of the ledger.
    pub members: Option<Rc<dyn Fn() -> LocalFuture<Vec<Member>>>>,
    /// A local session works.
    pub busy: Rc<dyn Fn() -> bool>,
    /// A number that changes with the local rows.
    pub changes: Option<Rc<dyn Fn() -> u64>>,
    /// The clock, the CPU time, and the rests of the scan.
    pub yield_timers: fn() -> YieldTimers<'static>,
}

impl UsageOptions {
    pub fn new(env: Env, platform: Platform, home: String, fetch: FetchRates) -> Self {
        Self {
            read_sources: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
            machine: Rc::new(Machine::default),
            cache_dir: cache_dir(&env, platform, &home),
            now: Arc::new(js::now_ms),
            fetch,
            home,
            env,
            platform,
            time_zone: None,
            refresh_ms: REFRESH_MS,
            log: Rc::new(log_error),
            max_cache_files: MAX_CACHE_FILES,
            ledger_file: None,
            members: None,
            busy: Rc::new(|| false),
            changes: None,
            yield_timers: YieldTimers::default,
        }
    }
}

/// What the service did, for the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageStats {
    pub bytes_read: u64,
    pub scans: u64,
    pub saves: u64,
    pub open_code_queries: u64,
    pub mcode_queries: u64,
    pub open_code_pages: u64,
    pub part_builds: u64,
    pub parts: usize,
    pub ledger_saves: u64,
    pub releases: u64,
    pub member_builds: u64,
}

/// The records of the databases of a data folder at one time.
struct DatabaseRead {
    signature: String,
    records: Vec<UsageRecord>,
    read_at_ms: i64,
}

type DatabaseReads = Vec<(DatabaseRoot, Arc<DatabaseRead>)>;

/// The hourly records of the parts, and what they and the ledger give together.
struct Derived {
    parts: Arc<Vec<Part>>,
    live: Arc<Records>,
    /// With the ledger version of the views.
    views: Option<(u64, Rc<LedgerViews>)>,
}

/// The records of a member for the report, with the state that they came from.
struct MemberUsage {
    reply: Weak<Vec<HourRecord>>,
    ledger_version: u64,
    machine_id: String,
    name: String,
    records: Arc<Records>,
}

#[derive(Default)]
struct State {
    progress: ScanState,
    cache: Option<ScanCache>,
    /// The session ID of each cache key (`path_key` of the transcript), only in memory.
    session_of: HashMap<String, Arc<str>>,
    /// The parts with a session ID of the last completed scan. A release keeps them, and `ready` loads them from the sessions file, so the
    /// session sums need no scan cache in memory and no scan while a local session works.
    kept: Option<Arc<Vec<Part>>>,
    kept_text: Arc<str>,
    kept_saved: bool,
    kept_file: bool,
    kept_load: Option<Shared<()>>,
    database_reads: DatabaseReads,
    antigravity: Arc<Vec<UsageRecord>>,
    dirty: bool,
    last_saved_at_ms: Option<i64>,
    running: Option<Shared<()>>,
    last_scan_end_ms: Option<i64>,
    last_scan_start_ms: i64,
    scan_changes: Option<u64>,
    /// Tier tags start at this hour (`usage-tiers.json`); `None` until the ledger loads.
    tiers_from_ms: Option<f64>,
    /// It changes with each change of the usage in the scan state.
    version: u64,
    parts: Option<(u64, Arc<Vec<Part>>)>,
    ledger: Option<Ledger>,
    ledger_load: Option<Shared<()>>,
    ledger_blocked: bool,
    ledger_dirty: bool,
    ledger_saved_at_ms: Option<i64>,
    ledger_write: Option<Shared<()>>,
    /// It changes with each change of the ledger records.
    ledger_version: u64,
    derived: Option<Derived>,
    last_ask_ms: Option<i64>,
    timer: Option<Timer>,
    release_timer: Option<Timer>,
    is_started: bool,
    ticking: Option<Shared<()>>,
    waiting_since_ms: Option<i64>,
    price_load: Option<Shared<()>>,
    /// The member replies already in the ledger: the group returns the same list until a new reply comes.
    kept_replies: Vec<Weak<Vec<HourRecord>>>,
    member_usages: Vec<MemberUsage>,
    stats: UsageStats,
}

impl State {
    fn change_ledger(&mut self) {
        self.ledger_version += 1;
        self.ledger_dirty = true;
    }

    /// Returns whether the scan cache changed.
    fn take_step(&mut self, step: ScanStep) -> bool {
        match step {
            // The first scan shows its progress; a refresh keeps the counts of the last full scan until it ends.
            ScanStep::Found(count) if !self.progress.complete => {
                self.progress = ScanState { complete: false, files: count as f64, scanned_files: 0.0 };
            }
            ScanStep::Found(_) => {}
            ScanStep::Session { key, session } => {
                if self.session_of.get(&key) != Some(&session) {
                    self.session_of.insert(key, session);
                    self.version += 1;
                }
            }
            ScanStep::File { key, entry } => {
                if !self.progress.complete {
                    self.progress.scanned_files += 1.0;
                }
                let is_changed = match (entry, &mut self.cache) {
                    (FileEntry::New(entry), Some(cache)) => {
                        cache.insert(key, entry);
                        true
                    }
                    (FileEntry::UnreadableCompressed, Some(cache)) => cache.shift_remove(&key).is_some(),
                    _ => false,
                };
                self.version += u64::from(is_changed);
                return is_changed;
            }
            ScanStep::Databases { reads, is_changed, stats } => {
                // Without a change these are the same reads: another order of the sources must not change the order of the parts.
                if is_changed {
                    self.database_reads = reads;
                    self.version += 1;
                }
                self.stats.open_code_queries += stats.open_code_queries;
                self.stats.mcode_queries += stats.mcode_queries;
                self.stats.open_code_pages += stats.open_code_pages;
            }
            ScanStep::Antigravity(records) => {
                if !Arc::ptr_eq(&self.antigravity, &records) {
                    self.antigravity = records;
                    self.version += 1;
                }
            }
        }
        false
    }

    fn scan_state(&self) -> ScanState {
        ScanState { complete: self.running.is_none() || self.progress.complete, ..self.progress }
    }

    /// The parts of the scan, built once per change.
    fn all_parts(&mut self) -> Arc<Vec<Part>> {
        if let Some((version, parts)) = &self.parts
            && *version == self.version
        {
            return Arc::clone(parts);
        }
        let databases = self.database_reads.iter().flat_map(|(_, read)| &read.records);
        let empty = ScanCache::new();
        let cache = self.cache.as_ref().unwrap_or(&empty);
        let parts = Arc::new(all_parts(cache, &self.session_of, databases.chain(self.antigravity.iter())));
        self.stats.part_builds += 1;
        self.stats.parts = parts.len();
        self.parts = Some((self.version, Arc::clone(&parts)));
        parts
    }

    fn derived(&mut self) -> &mut Derived {
        let parts = self.all_parts();
        let old = self.derived.take().filter(|derived| Arc::ptr_eq(&derived.parts, &parts));
        self.derived.insert(old.unwrap_or_else(|| Derived { live: Arc::new(live_records(&parts)), parts, views: None }))
    }

    fn ledger_views(&mut self) -> Rc<LedgerViews> {
        let version = self.ledger_version;
        let own = self.ledger.as_ref().map(|ledger| Arc::clone(&ledger.records)).unwrap_or_default();
        let derived = self.derived();
        match &derived.views {
            Some((of_version, views)) if *of_version == version => Rc::clone(views),
            _ => {
                let views = Rc::new(ledger_views(&derived.live, &own));
                derived.views = Some((version, Rc::clone(&views)));
                views
            }
        }
    }

    fn session_parts(&mut self) -> Arc<Vec<Part>> {
        self.kept.clone().unwrap_or_else(|| self.all_parts())
    }

    fn member_records(&mut self, member: &Member) -> Arc<Records> {
        let name = member.name.to_lowercase();
        let is_reply = |usage: &MemberUsage| usage.reply.as_ptr() == Arc::as_ptr(&member.usage);
        // A `Weak` keeps the place of its list, so an equal address is the same list.
        let known = self.member_usages.iter().find(|usage| is_reply(usage)).filter(|usage| {
            usage.ledger_version == self.ledger_version && usage.machine_id == member.machine_id && usage.name == name
        });
        if let Some(usage) = known {
            return Arc::clone(&usage.records);
        }
        let records = Arc::new(member_records(self.ledger.as_ref(), member));
        self.member_usages.retain(|usage| usage.reply.strong_count() > 0 && !is_reply(usage));
        self.member_usages.push(MemberUsage {
            reply: Arc::downgrade(&member.usage),
            ledger_version: self.ledger_version,
            machine_id: member.machine_id.clone(),
            name,
            records: Arc::clone(&records),
        });
        self.stats.member_builds += 1;
        records
    }

    fn keep_members(&mut self, members: &[Member], own_id: &str, now_ms: i64) {
        for member in members.iter().filter(|member| can_keep_member(member, own_id)) {
            let Some(ledger) = &mut self.ledger else { return };
            if self.kept_replies.iter().any(|reply| reply.as_ptr() == Arc::as_ptr(&member.usage)) {
                continue;
            }
            self.kept_replies.retain(|reply| reply.strong_count() > 0);
            self.kept_replies.push(Arc::downgrade(&member.usage));
            if keep_member(ledger, member, now_ms as f64) {
                self.change_ledger();
            }
        }
    }
}

/// The usage of this machine and its group. All of it runs inside a `tokio::task::LocalSet`.
#[derive(Clone)]
pub struct UsageService(Rc<Inner>);

struct Inner {
    options: UsageOptions,
    cache_file: String,
    sessions_file: String,
    rates: Arc<RateLoader>,
    antigravity_cache: Arc<Mutex<AntigravityCache>>,
    /// The scan job also reads it.
    is_stopped: Arc<AtomicBool>,
    /// A fair lock.
    imports: tokio::sync::Mutex<()>,
    state: RefCell<State>,
}

/// What a scan job finds, in its order.
enum ScanStep {
    /// The number of transcripts.
    Found(usize),
    /// The session of the file that the scan reads next: a report during this read already shows it with the old records of the file.
    Session {
        key: String,
        session: Arc<str>,
    },
    File {
        key: String,
        entry: FileEntry,
    },
    Databases {
        reads: DatabaseReads,
        is_changed: bool,
        stats: UsageStats,
    },
    Antigravity(Arc<Vec<UsageRecord>>),
}

enum FileEntry {
    Same,
    New(Arc<ScanEntry>),
    /// Other unreadable transcripts keep their old entry, if any.
    UnreadableCompressed,
}

/// The input of a scan job.
struct ScanJob {
    sources: Vec<UsageSource>,
    home: String,
    env: Env,
    max_cache_files: usize,
    tiers_from_ms: Option<f64>,
    cache: ScanCache,
    database_reads: DatabaseReads,
    antigravity_cache: Arc<Mutex<AntigravityCache>>,
    is_stopped: Arc<AtomicBool>,
    now: Clock,
    yield_timers: fn() -> YieldTimers<'static>,
    steps: mpsc::UnboundedSender<(ScanStep, u64)>,
}

/// The size and change time of a database file; `null` for a missing one.
fn stat_text(file: &str) -> String {
    path_signature(file).map_or_else(
        |_| "null".to_owned(),
        |info| format!("{}:{}", js::number_text(info.size), js::number_text(info.mtime_ms)),
    )
}

impl ScanJob {
    fn is_stopped(&self) -> bool {
        self.is_stopped.load(Ordering::Relaxed)
    }

    /// The number of transcripts and their keys, or `None` after a stop. A file that two sources list counts two times. The number with each step
    /// is the count of the read bytes.
    fn run(mut self) -> io::Result<Option<(usize, HashSet<String>)>> {
        // The scan runs in the background (nobody waits for it), so it rests between its steps and leaves the CPU to other apps.
        let mut yielder = Yielder::new(SCAN_REST_RATIO, (self.yield_timers)());
        let mut pause = || yielder.pause();
        let UsageRoots { transcripts: roots, databases } = usage_roots(&self.sources, &self.home, &self.env)?;
        let mut transcripts = Vec::new();
        for root in &roots {
            list_transcripts(root, &mut transcripts, &mut pause);
        }
        let transcripts = select_transcripts(transcripts, self.max_cache_files);
        // The receiver goes away only at the end of the program.
        let steps = self.steps.clone();
        let send = |step: ScanStep, bytes_read: u64| drop(steps.send((step, bytes_read)));
        let count = transcripts.len();
        send(ScanStep::Found(count), 0);
        let mut keys = HashSet::with_capacity(count);
        for transcript in transcripts {
            // A stop must not wait for a long first scan; the stopped scan merges and saves nothing.
            if self.is_stopped() {
                return Ok(None);
            }
            let (file, app) = (&transcript.file, transcript.app);
            let key = path_key(file);
            // Only in memory: the disk cache keeps no session ID, and each scan visits every file again.
            send(ScanStep::Session { key: key.clone(), session: session_id_of(file, app).into() }, 0);
            let previous = self.cache.get(&key);
            let mut bytes_read = 0;
            let scanned =
                scan_file(file, &transcript.info, previous, app, self.tiers_from_ms, &mut bytes_read, &mut pause);
            let entry = match scanned {
                Ok(entry) if previous.is_some_and(|previous| Arc::ptr_eq(previous, &entry)) => FileEntry::Same,
                Ok(entry) => {
                    self.cache.insert(key.clone(), Arc::clone(&entry));
                    FileEntry::New(entry)
                }
                Err(_) if file.ends_with(".zst") => {
                    self.cache.shift_remove(&key);
                    FileEntry::UnreadableCompressed
                }
                Err(_) => FileEntry::Same,
            };
            keys.insert(key.clone());
            send(ScanStep::File { key, entry }, bytes_read);
        }
        if self.is_stopped() {
            return Ok(None);
        }
        send(self.read_databases(databases, &mut pause), 0);
        let mut cache = self.antigravity_cache.lock().unwrap_or_else(PoisonError::into_inner);
        let roots = antigravity_roots(&self.env, &self.home);
        let records = read_antigravity_usage(&roots, 0.0, &mut cache, &open_usage_database, &mut pause);
        send(ScanStep::Antigravity(records), 0);
        Ok(Some((count, keys)))
    }

    /// The databases are read again when a file changed, at most once a minute.
    fn read_databases(&self, roots: Vec<DatabaseRoot>, pause: &mut dyn FnMut()) -> ScanStep {
        let mut stats = UsageStats::default();
        let mut is_changed = roots.len() != self.database_reads.len();
        let mut reads = Vec::with_capacity(roots.len());
        for root in roots {
            let files = match root.provider {
                DatabaseProvider::Mcode => mcode_databases(&root.data_dir),
                DatabaseProvider::OpenCode => open_code_databases(&root.data_dir),
            };
            let signature = |file: &String| {
                format!("{}:{}|{}", path::basename(file), stat_text(file), stat_text(&format!("{file}-wal")))
            };
            let signature = files.iter().map(signature).collect::<Vec<_>>().join("/");
            let last = self.database_reads.iter().find(|(known, _)| *known == root).map(|(_, read)| read);
            let is_kept =
                |read: &&Arc<DatabaseRead>| read.signature == signature || (self.now)() - read.read_at_ms < MINUTE_MS;
            if let Some(last) = last.filter(is_kept) {
                reads.push((root, Arc::clone(last)));
                continue;
            }
            // No database or another schema: no usage.
            let records = match root.provider {
                DatabaseProvider::Mcode => {
                    stats.mcode_queries += 1;
                    read_mcode_usage(&root.data_dir, 0.0)
                }
                DatabaseProvider::OpenCode => {
                    stats.open_code_queries += 1;
                    let pages = &mut stats.open_code_pages;
                    read_open_code_usage(&root.data_dir, 0.0, &open_usage_database, pages, pause)
                }
            };
            reads.push((root, Arc::new(DatabaseRead { signature, records, read_at_ms: (self.now)() })));
            is_changed = true;
        }
        ScanStep::Databases { reads, is_changed, stats }
    }
}

/// The hour of the first tier tags, and whether the next run also has it.
fn load_tiers_from(
    file: &str,
    platform: Platform,
    own: &Records,
    is_blocked: bool,
    now: impl Fn() -> i64,
) -> (f64, bool) {
    let saved = read_private_json(file, platform).and_then(|saved| {
        let from_ms = saved.get("fromMs").and_then(Value::as_f64)?;
        let is_hour = (0.0..=MAX_SAFE_INTEGER).contains(&from_ms) && from_ms % HOUR_MS as f64 == 0.0;
        (is_hour && saved.get("version").and_then(Value::as_f64) == Some(1.0)).then_some(from_ms)
    });
    if let Some(from_ms) = saved {
        return (from_ms, true);
    }
    let from_ms = first_tier_hour(own, now() as f64);
    // A ledger that cannot be read now can still hold untagged hours for a later run.
    let value = json!({ "version": 1, "fromMs": js::number(from_ms) });
    (from_ms, is_blocked || write_private_json(file, &value, platform).is_ok())
}

impl UsageService {
    pub fn new(options: UsageOptions) -> Self {
        let file = |name: &str| path::join(&[&options.cache_dir, "usage", name]);
        let now = Arc::clone(&options.now);
        let rates = RateLoader::new(&file("usage-model-rates.json"), options.platform, move || now() as f64);
        let tiers_from_ms = if options.ledger_file.is_some() { None } else { Some(0.0) };
        Self(Rc::new(Inner {
            cache_file: file("usage-cache.json.gz"),
            sessions_file: file("usage-sessions.json.gz"),
            rates: Arc::new(rates),
            antigravity_cache: Arc::default(),
            is_stopped: Arc::default(),
            imports: tokio::sync::Mutex::default(),
            state: RefCell::new(State { tiers_from_ms, ..State::default() }),
            options,
        }))
    }

    /// Contract 2.3: this machine, then the group members (already sorted by name, each with its last hourly usage reply).
    /// `title_of(app, session_id)` gives the board title of a local session, or an empty text.
    pub fn report(&self, period: Period, members: &[Member], title_of: TitleOf) -> Value {
        let this = &self.0;
        this.ask();
        this.request_scan();
        let machine = (this.options.machine)();
        let now_ms = this.now();
        let mut state = this.state.borrow_mut();
        state.keep_members(members, &machine.machine_id, now_ms);
        let load = this.rates.ensure();
        // The load of another request can end between the two calls.
        let (rates, prices) = loop {
            let (table, prices) = (this.rates.table(), this.rates.pricing());
            if Arc::ptr_eq(&table, &this.rates.table()) {
                break (table, prices);
            }
        };
        if let Some(load) = load {
            state.price_load = Some(this.load_prices(load));
        }
        let views = if this.has_ledger() { state.ledger_views() } else { Rc::default() };
        let (parts, session_parts) = (state.all_parts(), state.session_parts());
        let member_records: Vec<_> = members.iter().map(|member| state.member_records(member)).collect();
        usage_report(&ReportInput {
            period,
            now_ms,
            time_zone: this.options.time_zone.as_ref(),
            machine: &machine,
            parts: &parts,
            session_parts: &session_parts,
            extras: &views.extras,
            ledger: state.ledger.as_ref(),
            members,
            member_records: &member_records,
            title_of,
            rates: &rates,
            prices,
            scan: state.scan_state(),
        })
    }

    /// The usage part of contract 4: the hours, the sessions, and the scan state of this machine.
    pub fn local_hourly(&self, period: Period, title_of: TitleOf) -> Value {
        let this = &self.0;
        this.ask();
        this.request_scan();
        let now_ms = this.now() as f64;
        let mut state = this.state.borrow_mut();
        let views = this.has_ledger().then(|| state.ledger_views());
        let (parts, session_parts) = (state.all_parts(), state.session_parts());
        let hourly = views.as_ref().map(|views| views.hourly.as_slice());
        local_hourly(period, now_ms, &parts, &session_parts, hourly, title_of, state.scan_state())
    }

    /// This machine, the members with records, then the imported-only machines: every hour, in the export file form. Only with a ledger.
    pub async fn export_all(&self, members: &[Member]) -> Result<ExportDocument, HttpError> {
        let this = &self.0;
        this.ask();
        this.start_scan().wait().await;
        this.ask();
        let Machine { machine_id, name } = (this.options.machine)();
        if machine_id.is_empty() {
            return Err(HttpError::new(409, "ASB has no machine ID yet. Start ASB again."));
        }
        let mut state = this.state.borrow_mut();
        state.keep_members(members, &machine_id, this.now());
        let now_ms = this.now() as f64;
        let valid = |records: &Records| -> Records {
            let valid = records.iter().filter(|(key, tokens)| valid_record(key, tokens, now_ms));
            valid.map(|(key, tokens)| (key.clone(), *tokens)).collect()
        };
        let hourly = state.ledger_views().hourly.iter().cloned().map(Into::into).collect();
        let own = ExportMachine { machine_id: machine_id.clone(), name: export_name(&name), records: valid(&hourly) };
        let mut machines = vec![own];
        for member in members {
            if machines.iter().any(|machine| machine.machine_id == member.machine_id) {
                continue;
            }
            let records = valid(&state.member_records(member));
            if !records.is_empty() {
                let (machine_id, name) = (member.machine_id.clone(), member.name.clone());
                machines.push(ExportMachine { machine_id, name, records });
            }
        }
        for copy in state.ledger.iter().flat_map(|ledger| imported_only(ledger, members, &machine_id)) {
            if machines.iter().all(|machine| machine.machine_id != copy.machine_id) {
                machines.push(ExportMachine {
                    machine_id: copy.machine_id,
                    name: copy.name,
                    records: valid(&copy.records),
                });
            }
        }
        Ok(ExportDocument { exported_at_ms: now_ms, machines })
    }

    /// Adds the machines of an export file to the ledger. Only with a ledger.
    pub async fn import_all(&self, document: Value) -> Result<Value, HttpError> {
        let this = &self.0;
        this.ask();
        let now_ms = this.now() as f64;
        // The newest call gives the name of a machine, so two imports go into the ledger in the order of their calls.
        let turn = this.imports.lock().await;
        let document = blocking(move || ExportDocument::read(&document, now_ms)).await.flatten();
        let document = document.ok_or_else(|| HttpError::new(400, NOT_AN_EXPORT))?;
        this.ensure_ledger().wait().await;
        let machine = |machine: &ExportMachine| json!({ "machineId": machine.machine_id, "name": machine.name, "hours": machine.records.len() });
        let machines: Vec<_> = document.machines.iter().map(machine).collect();
        let own_id = (this.options.machine)().machine_id;
        {
            let mut state = this.state.borrow_mut();
            if let Some(ledger) = &mut state.ledger
                && import_machines(ledger, document, &own_id)
            {
                state.change_ledger();
            }
            this.adopt_self(&mut state);
        }
        drop(turn);
        // The imports that wait for their turn also go into the ledger before the save, as in the baseline: a change during a save counts as not saved.
        drop(this.imports.lock().await);
        this.save_ledger().wait().await;
        let state = this.state.borrow();
        if state.ledger.is_none() || state.ledger_blocked || state.ledger_dirty {
            let message = "ASB could not save the usage ledger. Keep the export file and try again.";
            return Err(HttpError::new(500, message).exposed());
        }
        Ok(json!({ "machines": machines }))
    }

    /// The background ledger refresh waits for idle, at most an hour after it is due.
    pub fn start(&self) {
        let mut state = self.0.state.borrow_mut();
        if !self.0.has_ledger() || state.is_started {
            return;
        }
        state.is_started = true;
        self.0.schedule(&mut state, LEDGER_FIRST_MS);
    }

    pub async fn stop(&self) {
        let this = &self.0;
        if !this.has_ledger() {
            return;
        }
        this.is_stopped.store(true, Ordering::Relaxed);
        let ticking = {
            let mut state = this.state.borrow_mut();
            state.timer = None;
            state.release_timer = None;
            state.ticking.clone()
        };
        if let Some(ticking) = ticking {
            ticking.wait().await;
        }
        self.idle().await;
        this.save_ledger().wait().await;
    }

    /// Loads the kept session parts one time, before the first report (no scan, no scan cache).
    pub async fn ready(&self) {
        let this = &self.0;
        let load = {
            let mut state = this.state.borrow_mut();
            if state.kept.is_none() && state.kept_load.is_none() {
                state.kept_load = Some(Shared::spawn(Rc::clone(this).load_kept()));
            }
            state.kept_load.clone()
        };
        if let Some(load) = load {
            load.wait().await;
        }
        if this.has_ledger() {
            this.ensure_ledger().wait().await;
        }
    }

    pub async fn flush(&self) {
        if self.0.has_ledger() {
            self.0.save_ledger().wait().await;
        }
    }

    /// Starts a scan now (or joins the running one) and waits for it.
    pub async fn refresh(&self) {
        self.0.start_scan().wait().await;
    }

    /// Waits for the running scan, with its saves.
    pub async fn idle(&self) {
        let running = self.0.state.borrow().running.clone();
        if let Some(running) = running {
            running.wait().await;
        }
    }

    /// Waits for the running load of the prices.
    pub async fn prices_idle(&self) {
        let load = self.0.state.borrow().price_load.clone();
        if let Some(load) = load {
            load.wait().await;
        }
    }

    pub fn stats(&self) -> UsageStats {
        self.0.state.borrow().stats
    }
}

impl Inner {
    fn now(&self) -> i64 {
        (self.options.now)()
    }

    fn log(&self, text: &str) {
        (self.options.log)(text);
    }

    fn has_ledger(&self) -> bool {
        self.options.ledger_file.is_some()
    }

    fn is_stopped(&self) -> bool {
        self.is_stopped.load(Ordering::Relaxed)
    }

    async fn scan(self: &Rc<Self>) -> Option<()> {
        // The cache needs the tier start of the ledger.
        if self.has_ledger() {
            self.ensure_ledger().wait().await;
        }
        let platform = self.options.platform;
        let tiers_from_ms = self.state.borrow().tiers_from_ms;
        let has_cache = self.state.borrow().cache.is_some();
        if !has_cache {
            let file = self.cache_file.clone();
            let cache = blocking(move || load_usage_cache(&file, platform, tiers_from_ms)).await?.ok()?;
            let mut state = self.state.borrow_mut();
            state.cache = Some(cache);
            state.version += 1;
        }
        let sources = (self.options.read_sources)().await.ok()?;
        let (steps, mut received) = mpsc::unbounded_channel();
        let job = {
            let state = self.state.borrow();
            ScanJob {
                sources,
                home: self.options.home.clone(),
                env: self.options.env.clone(),
                max_cache_files: self.options.max_cache_files,
                tiers_from_ms,
                cache: state.cache.clone().unwrap_or_default(),
                database_reads: state.database_reads.clone(),
                antigravity_cache: Arc::clone(&self.antigravity_cache),
                is_stopped: Arc::clone(&self.is_stopped),
                now: Arc::clone(&self.options.now),
                yield_timers: self.options.yield_timers,
                steps,
            }
        };
        let job = spawn_blocking(move || job.run());
        let mut is_changed = false;
        while let Some((step, bytes_read)) = received.recv().await {
            let mut state = self.state.borrow_mut();
            state.stats.bytes_read += bytes_read;
            is_changed |= state.take_step(step);
        }
        let Some((count, keys)) = job.await.ok()?.ok()? else { return Some(()) };
        self.end_scan(count, keys, is_changed).await;
        Some(())
    }

    async fn end_scan(self: &Rc<Self>, count: usize, keys: HashSet<String>, mut is_changed: bool) {
        let must_save_cache = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            if let Some(cache) = &mut state.cache {
                let old_len = cache.len();
                cache.retain(|key, _| keys.contains(key));
                if cache.len() != old_len {
                    is_changed = true;
                    state.version += 1;
                }
            }
            state.session_of.retain(|key, _| keys.contains(key));
            let files = count as f64;
            state.progress = ScanState { complete: true, files, scanned_files: files };
            state.stats.scans += 1;
            let session_parts: Vec<_> =
                state.all_parts().iter().filter(|part| part.session.is_some()).cloned().collect();
            let text = encode_usage_sessions(&session_parts);
            if *text != *state.kept_text {
                state.kept = Some(Arc::new(session_parts));
                state.kept_text = text.into();
                state.kept_saved = false;
            }
            state.dirty |= is_changed;
            state.dirty && state.last_saved_at_ms.is_none_or(|at_ms| self.now() - at_ms >= SAVE_INTERVAL_MS)
        };
        if must_save_cache {
            self.save_cache().await;
            self.save_kept().await;
        }
        let has_kept_file = self.state.borrow().kept_file;
        if !has_kept_file {
            self.save_kept().await;
        }
        let must_save_ledger = {
            let mut state = self.state.borrow_mut();
            let live = Arc::clone(&state.derived().live);
            let Some(ledger) = &mut state.ledger else { return };
            let now_ms = self.now();
            let valid = || live.iter().filter(|(key, tokens)| valid_record(key, tokens, now_ms as f64));
            // A model that a new ASB version renamed (the apps of `is_renamed_app`) must not keep its old record in the hours of the scan.
            let is_renamed = rekey_records(&mut ledger.records, valid());
            if merge_records(Arc::make_mut(&mut ledger.records), valid()) || is_renamed {
                state.change_ledger();
            }
            self.adopt_self(&mut state);
            state.ledger_dirty && state.ledger_saved_at_ms.is_none_or(|at_ms| now_ms - at_ms >= SAVE_INTERVAL_MS)
        };
        if must_save_ledger {
            self.save_ledger().wait().await;
        }
    }

    fn ensure_ledger(self: &Rc<Self>) -> Shared<()> {
        let mut state = self.state.borrow_mut();
        state.ledger_load.get_or_insert_with(|| Shared::spawn(Rc::clone(self).load_ledger())).clone()
    }

    async fn load_ledger(self: Rc<Self>) {
        let Some(file) = self.options.ledger_file.clone() else { return };
        let platform = self.options.platform;
        let tiers_file = path::join(&[path::dirname(&file), "usage-tiers.json"]);
        let now = Arc::clone(&self.options.now);
        let loaded = blocking(move || load_ledger(&file, platform, || now())).await;
        let LoadedLedger { ledger, is_blocked, log } = loaded.unwrap_or_else(LoadedLedger::unreadable);
        if let Some(log) = log {
            self.log(&log);
        }
        let own = {
            let mut state = self.state.borrow_mut();
            state.ledger = Some(ledger);
            state.ledger_blocked = is_blocked;
            state.ledger_version += 1;
            self.adopt_self(&mut state);
            state.ledger.as_ref().map(|ledger| Arc::clone(&ledger.records)).unwrap_or_default()
        };
        let now = Arc::clone(&self.options.now);
        let tiers = blocking(move || load_tiers_from(&tiers_file, platform, &own, is_blocked, || now())).await;
        let Some((from_ms, is_kept)) = tiers else { return };
        if !is_kept {
            self.log("ASB cannot save the start of its usage price tiers. It keeps it for this run.");
        }
        self.state.borrow_mut().tiers_from_ms = Some(from_ms);
    }

    fn adopt_self(&self, state: &mut RefMut<State>) {
        let machine = (self.options.machine)();
        if state.ledger.as_mut().is_some_and(|ledger| adopt_self(ledger, &machine)) {
            state.change_ledger();
        }
    }

    /// Saves run one at a time. A failed save keeps the changes for the next one.
    fn save_ledger(self: &Rc<Self>) -> Shared<()> {
        let mut state = self.state.borrow_mut();
        let last = state.ledger_write.take();
        let this = Rc::clone(self);
        let write = Shared::spawn(async move {
            if let Some(last) = last {
                last.wait().await;
            }
            this.write_ledger().await;
        });
        state.ledger_write = Some(write.clone());
        write
    }

    async fn write_ledger(&self) {
        let (ledger, file) = {
            let mut state = self.state.borrow_mut();
            let (Some(ledger), Some(file)) = (state.ledger.clone(), self.options.ledger_file.clone()) else { return };
            if !state.ledger_dirty || state.ledger_blocked {
                return;
            }
            state.ledger_dirty = false;
            state.ledger_saved_at_ms = Some(self.now());
            (ledger, file)
        };
        let platform = self.options.platform;
        let write = move || {
            let text = encode_ledger(&ledger);
            write_private_file(&file, platform, |handle| handle.write_all(text.as_bytes()))
        };
        if matches!(blocking(write).await, Some(Ok(()))) {
            self.state.borrow_mut().stats.ledger_saves += 1;
        } else {
            self.state.borrow_mut().ledger_dirty = true;
            self.log("ASB cannot save its usage ledger. It keeps the old file.");
        }
    }

    /// Starts a scan when none runs. Returns the running scan.
    fn start_scan(self: &Rc<Self>) -> Shared<()> {
        let mut state = self.state.borrow_mut();
        if let Some(running) = &state.running {
            return running.clone();
        }
        state.last_scan_start_ms = self.now();
        state.scan_changes = self.options.changes.as_ref().map(|changes| changes());
        let this = Rc::clone(self);
        let running = Shared::spawn(async move {
            if this.scan().await.is_none() {
                this.log("ASB cannot read the token usage.");
            }
            let mut state = this.state.borrow_mut();
            state.running = None;
            state.last_scan_end_ms = Some(this.now());
        });
        state.running = Some(running.clone());
        running
    }

    /// Requests use the ledger while a local session works. Else they scan when local rows changed, or after 5 minutes, because Grok, Pi, and
    /// Antigravity have usage but no rows.
    fn request_scan(self: &Rc<Self>) {
        let is_needed = {
            let state = self.state.borrow();
            let has_scan = state.stats.scans > 0;
            let is_fresh = match &self.options.changes {
                Some(_) if self.has_ledger() && (self.options.busy)() => {
                    has_scan || state.ledger.as_ref().is_some_and(|ledger| !ledger.records.is_empty())
                }
                Some(changes) if self.has_ledger() => {
                    has_scan
                        && state.scan_changes == Some(changes())
                        && self.now() - state.last_scan_start_ms < 5 * MINUTE_MS
                }
                _ => false,
            };
            let is_due = state.last_scan_end_ms.is_none_or(|at_ms| self.now() - at_ms >= self.options.refresh_ms);
            !is_fresh && is_due
        };
        if is_needed {
            self.start_scan();
        }
    }

    /// With a ledger, each usage request (re)starts one release timer; it fires when no request came for `RELEASE_AFTER_MS`.
    fn ask(self: &Rc<Self>) {
        let mut state = self.state.borrow_mut();
        state.last_ask_ms = Some(self.now());
        if self.has_ledger() && !self.is_stopped() {
            state.release_timer = Some(self.timer(RELEASE_AFTER_MS, |this| {
                this.state.borrow_mut().release_timer = None;
                spawn_local(this.release_idle());
            }));
        }
    }

    /// A timer does not keep the service.
    fn timer(self: &Rc<Self>, delay_ms: i64, run: impl FnOnce(Rc<Self>) + 'static) -> Timer {
        let this: RcWeak<Self> = Rc::downgrade(self);
        let run = move || {
            if let Some(this) = this.upgrade() {
                run(this);
            }
        };
        Timer::new(Duration::from_millis(delay_ms.unsigned_abs()), run)
    }

    /// A running scan keeps the cache; the check runs again when the scan ends, unless a new request restarted the timer.
    async fn release_idle(self: Rc<Self>) {
        while !self.is_stopped() {
            let running = self.state.borrow().running.clone();
            let Some(running) = running else { return self.release().await };
            if running.wait().await.is_none() || self.state.borrow().release_timer.is_some() {
                return;
            }
        }
    }

    fn is_idle(&self, state: &State) -> bool {
        state.last_ask_ms.is_none_or(|at_ms| self.now() - at_ms >= RELEASE_AFTER_MS)
    }

    /// Saves the scan cache when it changed and drops it from memory. The ledger keeps the totals, so the next report shows them while a new scan
    /// reads the cache again.
    async fn release(&self) {
        let is_dirty = {
            let state = self.state.borrow();
            if state.running.is_some() || state.cache.is_none() {
                return;
            }
            state.dirty
        };
        if is_dirty {
            self.save_cache().await;
        }
        self.save_kept().await;
        let mut state = self.state.borrow_mut();
        if state.running.is_none() && state.cache.is_some() && self.is_idle(&state) {
            state.cache = None;
            state.parts = None;
            state.version += 1;
            state.stats.releases += 1;
        }
    }

    async fn save_cache(&self) {
        let (cache, tiers_from_ms) = {
            let mut state = self.state.borrow_mut();
            state.last_saved_at_ms = Some(self.now());
            state.dirty = false;
            (state.cache.clone().unwrap_or_default(), state.tiers_from_ms)
        };
        let (file, platform) = (self.cache_file.clone(), self.options.platform);
        let saved = blocking(move || save_usage_cache(&file, &cache, platform, tiers_from_ms)).await;
        if matches!(saved, Some(Ok(()))) {
            self.state.borrow_mut().stats.saves += 1;
        } else {
            self.log("ASB cannot save its usage cache. It keeps the old file.");
        }
    }

    /// Saves the kept session parts when the file does not hold them yet.
    async fn save_kept(&self) {
        let text = {
            let mut state = self.state.borrow_mut();
            if state.kept.is_none() || state.kept_saved {
                return;
            }
            state.kept_saved = true;
            Arc::clone(&state.kept_text)
        };
        let (file, platform) = (self.sessions_file.clone(), self.options.platform);
        let saved = blocking(move || save_usage_sessions(&file, &text, platform)).await;
        if matches!(saved, Some(Ok(()))) {
            self.state.borrow_mut().kept_file = true;
        } else {
            self.state.borrow_mut().kept_saved = false;
            self.log("ASB cannot save its usage sessions. It keeps the old file.");
        }
    }

    async fn load_kept(self: Rc<Self>) {
        let (file, platform) = (self.sessions_file.clone(), self.options.platform);
        let load = move || load_usage_sessions(&file, platform).map(|parts| (encode_usage_sessions(&parts), parts));
        let Some((text, parts)) = blocking(load).await.flatten() else { return };
        let mut state = self.state.borrow_mut();
        if state.kept.is_none() {
            state.kept = Some(Arc::new(parts));
            state.kept_text = text.into();
            state.kept_saved = true;
            state.kept_file = true;
        }
    }

    fn schedule(self: &Rc<Self>, state: &mut State, delay_ms: i64) {
        state.timer = Some(self.timer(delay_ms, Self::tick));
    }

    fn tick(self: Rc<Self>) {
        {
            let mut state = self.state.borrow_mut();
            state.timer = None;
            if self.is_stopped() {
                return;
            }
            let now_ms = self.now();
            if (self.options.busy)() && state.waiting_since_ms.is_none_or(|since_ms| now_ms - since_ms < HOUR_MS) {
                state.waiting_since_ms.get_or_insert(now_ms);
                self.schedule(&mut state, MINUTE_MS);
                return;
            }
            state.waiting_since_ms = None;
        }
        let scan = self.start_scan();
        let ticking = Shared::spawn(Rc::clone(&self).refresh_ledger(scan));
        self.state.borrow_mut().ticking = Some(ticking.clone());
        spawn_local(async move {
            ticking.wait().await;
            let mut state = self.state.borrow_mut();
            state.ticking = None;
            if !self.is_stopped() {
                self.schedule(&mut state, LEDGER_REFRESH_MS);
            }
        });
    }

    async fn refresh_ledger(self: Rc<Self>, scan: Shared<()>) {
        scan.wait().await;
        if self.is_stopped() {
            return;
        }
        // The newest usage of the online members, so the ledger and the backups keep it while a member is offline.
        if let Some(members) = &self.options.members {
            let replies = members().await;
            if self.is_stopped() {
                return;
            }
            let own_id = (self.options.machine)().machine_id;
            let is_dirty = {
                let mut state = self.state.borrow_mut();
                state.keep_members(&replies, &own_id, self.now());
                state.ledger_dirty
            };
            if is_dirty {
                self.save_ledger().wait().await;
            }
        }
        let is_idle = self.is_idle(&self.state.borrow());
        if is_idle {
            self.release().await;
        }
    }

    fn load_prices(&self, load: RateLoad) -> Shared<()> {
        let (requests, mut received) = mpsc::unbounded_channel::<(String, String, oneshot::Sender<Option<Vec<u8>>>)>();
        // The thread of the state has the HTTP client.
        let fetch_here = move |url: &str, accept: &str| {
            let (reply, body) = oneshot::channel();
            requests.send((url.to_owned(), accept.to_owned(), reply)).ok()?;
            body.blocking_recv().ok()?
        };
        let fetch = Rc::clone(&self.options.fetch);
        Shared::spawn(async move {
            // Not before this task runs: the scan of the same report starts first, and the save of the prices makes the cache folder private.
            let job = spawn_blocking(move || load.run(fetch_here));
            while let Some((url, accept, reply)) = received.recv().await {
                // The thread waits for the reply until the end of the program.
                let _ = reply.send(fetch(url, accept).await);
            }
            let _ = job.await;
        })
    }
}
