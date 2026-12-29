//! The board (part 2A): the rows, the loader, the watched folders, and the session references. All data is made up, and the home of each test is a temporary
//! folder.

use std::cell::Cell;
use std::fs::{self, File, FileTimes};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use asb_core::activity::messages::Machine;
use asb_core::claude::remote::ClaudeSources;
use asb_core::codex::rows::CodexReader;
use asb_core::js;
use asb_core::path::dirname;
use asb_core::platform::{Env, Platform};
use asb_core::process::RunError;
use asb_core::reader::{FileChange, FileScan, LoadError, Loaded, ReaderSource, SourceReader, WatchState};
use asb_core::row::{Row, key};
use asb_core::sources::AppSource;
use asb_core::thread::{Thread, Threads};
use asb_engine::board::{Board, BuildOptions, RowState, build_switchboard_dashboard};
use asb_engine::load::{LoadInput, LoadTools, Loader, OpenApprovals, OpenCodePrograms, Readers};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{at, set_modified};

#[cfg(unix)]
mod agent_rows;
mod oracle;
mod rows_of_threads;
#[cfg(unix)]
pub(crate) mod stores;
mod switchboard;
mod switchboard_kept_rows;
mod switchboard_load;
mod targets;
mod thread_json;
#[cfg(unix)]
mod trusted_scans;

pub use thread_json::thread;

/// 2026-10-07T14:00:00Z
const NOW: i64 = 1_791_381_600_000;
const HOUR: i64 = 3_600_000;
const ID: &str = "123e4567-e89b-12d3-a456-426614174000";
const LOCAL_ID: &str = "local_123e4567-e89b-12d3-a456-426614174000";
const MACHINE: &str = "0123456789abcdef";

fn iso(at_ms: i64) -> String {
    js::to_iso_string(at_ms as f64).unwrap()
}

/// `base` with the fields of `extra`.
fn with(base: &Value, extra: Value) -> Value {
    let (mut base, Value::Object(extra)) = (base.clone(), extra) else { panic!("no object") };
    base.as_object_mut().unwrap().extend(extra);
    base
}

fn jsonl(records: &[Value]) -> String {
    records.iter().map(|record| format!("{}\n", js::stringify(record))).collect()
}

fn write(file: &str, data: impl AsRef<[u8]>) {
    fs::create_dir_all(dirname(file)).unwrap();
    fs::write(file, data).unwrap();
}

fn append(file: &str, data: impl AsRef<[u8]>) {
    fs::create_dir_all(dirname(file)).unwrap();
    File::options().create(true).append(true).open(file).unwrap().write_all(data.as_ref()).unwrap();
}

fn set_file_time(file: &str, at_ms: i64) {
    let time = UNIX_EPOCH + Duration::from_millis(at_ms.try_into().unwrap());
    let times = FileTimes::new().set_accessed(time).set_modified(time);
    File::options().write(true).open(file).unwrap().set_times(times).unwrap();
}

fn run<T>(test: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

fn no_machine() -> Machine {
    Machine { machine_id: String::new(), name: "Made-up".to_owned() }
}

fn threads_of(threads: &Value) -> Threads {
    threads.as_array().unwrap().iter().map(|fields| Arc::new(thread(fields))).collect()
}

fn no_next_step(_: &Thread) -> Option<asb_core::claude::question::NextStep> {
    None
}

fn options(machine: &Machine, now_ms: i64) -> BuildOptions<'_> {
    BuildOptions {
        now_ms: now_ms as f64,
        machine,
        has_open_code_programs: false,
        rune_scheme: None,
        next_step: &no_next_step,
    }
}

/// `buildSwitchboardDashboard(threads, [], now)` with nothing kept.
fn board(threads: &Value, now_ms: i64) -> Board {
    scan(threads, now_ms, &mut RowState::default())
}

/// One more scan with what the last one kept.
fn scan(threads: &Value, now_ms: i64, state: &mut RowState) -> Board {
    build_switchboard_dashboard(&threads_of(threads), vec![], &options(&no_machine(), now_ms), state)
}

/// The row of one thread.
fn row(thread: &Value, now_ms: i64) -> Row {
    let mut board = board(&json!([thread]), now_ms);
    assert_eq!(board.threads.len(), 1);
    board.threads.remove(0)
}

fn find<'a>(board: &'a Board, id: &str) -> &'a Row {
    board.threads.iter().find(|row| row.text(key::ID) == id).unwrap_or_else(|| panic!("no row {id}"))
}

/// The fields of a row by the names of the JSON. A field that the row does not have is the text `absent`.
fn fields(row: &Row, names: &[&str]) -> Value {
    names.iter().map(|name| row.fields.get(*name).cloned().unwrap_or_else(|| "absent".into())).collect()
}

/// `ids` of the rows in their order.
fn ids(board: &Board) -> Vec<&str> {
    board.threads.iter().map(|row| row.text(key::ID)).collect()
}

/// The next status check in milliseconds after `NOW`.
fn next_check(board: &Board) -> f64 {
    board.hidden.next_status_check_at_ms - NOW as f64
}

type Load = dyn Fn(&ReaderSource, i64) -> Result<Loaded, LoadError> + Send + Sync;

/// A reader that is one function.
struct FakeReader(Box<Load>);

impl FakeReader {
    fn new(load: impl Fn(&ReaderSource, i64) -> Result<Loaded, LoadError> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self(Box::new(load)))
    }

    /// The same threads at each load.
    fn of(threads: &Value) -> Arc<Self> {
        let threads = threads_of(threads);
        Self::new(move |_, _| Ok(loaded(threads.clone())))
    }
}

impl SourceReader for FakeReader {
    fn load(&self, source: &ReaderSource, _: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        (self.0)(source, now_ms)
    }

    fn invalidate(&self, _: Option<&FileChange>) {}

    fn retain_sources(&self, _: &[ReaderSource]) {}

    fn retain_kept_loads(&self, _: &[String]) {}
}

fn loaded(threads: Threads) -> Loaded {
    Loaded { threads, ..Loaded::default() }
}

/// Readers with no session.
fn no_readers() -> Readers {
    let none: Arc<dyn SourceReader> = FakeReader::of(&json!([]));
    Readers {
        codex: none.clone(),
        claude: none.clone(),
        opencode: none.clone(),
        agy: none.clone(),
        pi: none.clone(),
        mcode: none,
        next_step: Box::new(no_next_step),
    }
}

/// The tools of a system with no program and no process.
fn no_tools(home: &str) -> LoadTools {
    LoadTools {
        home: home.to_owned(),
        env: Env::new(),
        platform: Platform::Linux,
        proc_dir: at(home, "no-proc"),
        kitty: Arc::new(|_| Err(RunError::default())),
        find_rune: Arc::new(|| None),
        find_programs: Arc::new(|| Ok(None)),
    }
}

fn both_programs() -> OpenCodePrograms {
    OpenCodePrograms { kitty: "/usr/bin/kitty".to_owned(), opencode: "/usr/bin/opencode".to_owned() }
}

/// A default source of this app.
fn source(provider: &str, data_dir: &str) -> AppSource {
    let label = asb_core::sources::source_name(provider, provider);
    AppSource::from_fields(&json!({
        "id": provider, "provider": provider, "label": label, "enabled": true, "builtin": true, "dataDir": data_dir,
        "projectsDir": at(Path::new(data_dir).parent().unwrap(), "projects"),
    }))
}

/// A full scan.
async fn load(loader: &Loader, sources: &[AppSource], now_ms: i64) -> Board {
    load_with(loader, sources, now_ms, None).await
}

/// A scan that trusts these watchers.
async fn load_with(loader: &Loader, sources: &[AppSource], now_ms: i64, watch: Option<&WatchState>) -> Board {
    let machine = no_machine();
    let (codex_watch, other_watch) = (watch.cloned(), watch.cloned());
    let input = LoadInput { sources, machine: &machine, codex_watch, other_watch, now_ms };
    loader.load(input, OpenApprovals::default).await.unwrap()
}

/// A home with the real readers of Codex and Claude: `app` is the Claude app folder, `projects` its transcripts, and `codex` the Codex home.
struct Home {
    folder: TempDir,
    loader: Loader,
    sources: Vec<AppSource>,
    changes: Cell<i64>,
}

impl Home {
    fn new(sources: &[(&str, &str)]) -> Self {
        let folder = TempDir::new().unwrap();
        let home = folder.path().to_str().unwrap().to_owned();
        let sources = sources.iter().map(|(provider, folder)| source(provider, &at(&home, folder))).collect();
        let claude = ClaudeSources::default();
        let readers = Readers { codex: Arc::new(CodexReader::default()), claude: Arc::new(claude), ..no_readers() };
        Self { loader: Loader::new(readers, no_tools(&home)), folder, sources, changes: Cell::default() }
    }

    /// One Claude source with an app folder and a transcript folder.
    fn claude() -> Self {
        let home = Self::new(&[("claude-desktop-code", "app")]);
        fs::create_dir_all(home.at("app/claude-code-sessions")).unwrap();
        fs::create_dir_all(home.at("projects")).unwrap();
        home
    }

    /// The Claude source with the session `ID`.
    fn claude_session() -> Self {
        let home = Self::claude();
        let session = json!({ "sessionId": LOCAL_ID, "cliSessionId": ID });
        write(&home.at(&format!("app/claude-code-sessions/{LOCAL_ID}.json")), session.to_string());
        home
    }

    fn at(&self, part: &str) -> String {
        at(&self.folder, part)
    }

    fn append(&self, part: &str, records: &[Value]) {
        let file = self.at(part);
        append(&file, jsonl(records));
        // A file that comes in the clock tick of the last look at its folder is not seen, also in 1.26.0. So the folder gets a time of its own.
        self.changes.set(self.changes.get() + 1);
        let time = UNIX_EPOCH + Duration::from_millis((NOW + self.changes.get()).try_into().unwrap());
        set_modified(dirname(&file), time).unwrap();
    }

    fn scan(&self, now_ms: i64) -> Board {
        run(load(&self.loader, &self.sources, now_ms))
    }

    /// The scan `offset` ms after `NOW`, with one row.
    fn row(&self, offset: i64) -> Row {
        let mut board = self.scan(NOW + offset);
        assert_eq!(board.threads.len(), 1);
        board.threads.remove(0)
    }

    fn state(&self, offset: i64) -> String {
        self.row(offset).text(key::STATE).to_owned()
    }
}

/// The calls that a fake got.
#[derive(Clone, Default)]
struct Calls(Arc<Mutex<Vec<String>>>);

impl Calls {
    fn add(&self, call: impl Into<String>) {
        self.0.lock().unwrap().push(call.into());
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}
