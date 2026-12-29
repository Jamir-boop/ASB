//! The baseline tests of the usage service and its backups. The clock of the service and the time of tokio are made up, so no test waits.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use asb_core::folder::read_dir_sorted;
use asb_core::js;
use asb_core::platform::{Env, Platform};
use asb_core::reader::ReaderSource;
use asb_core::usage::Tokens;
use asb_core::usage::buckets::{HourRecord, Period};
use asb_core::usage::report::{Machine, Member, TimeZone, UsageSource};
use asb_core::usage::scan::YieldTimers;
use asb_engine::usage::{UsageOptions, UsageService};
use serde_json::{Value, json};
use tempfile::TempDir;

mod usage_all;
mod usage_audit;
mod usage_backup;
mod usage_kept_sessions;
mod usage_ledger;
mod usage_ledger_timers;
mod usage_parts;
mod usage_roots;
mod usage_service;
#[cfg(target_os = "linux")]
mod usage_service_steps;
mod usage_sessions;
mod usage_tiers;
mod usage_zstd;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// 2026-10-20T12:30:00Z
const BASE: i64 = 1_792_499_400_000;
const SELF: &str = "aaaaaaaaaaaaaaaa";
const MEMBER: &str = "bbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccc";

fn run<T>(test: impl Future<Output = T>) -> T {
    run_with_threads(4, test)
}

fn run_with_threads<T>(blocking_threads: usize, test: impl Future<Output = T>) -> T {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().start_paused(true).max_blocking_threads(blocking_threads).build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

/// Waits until all tasks and blocking jobs wait for something: only then the paused time goes on. It takes 1 ms of the paused time.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

/// A clock that stands still: the scan never rests.
fn still_yield_timers() -> YieldTimers<'static> {
    YieldTimers { now_ms: Box::new(|| 0.0), cpu_ms: Box::new(|| 0.0), sleep_ms: Box::new(|_| {}) }
}

fn iso(at_ms: i64) -> String {
    js::to_iso_string(at_ms as f64).unwrap()
}

fn hour_of(at_ms: i64) -> i64 {
    at_ms / HOUR * HOUR
}

fn tokens(uncached: i64, cache_read: i64, cache_write: i64, output: i64) -> Tokens {
    Tokens::from_array([uncached, cache_read, cache_write, output].map(|count| count as f64))
}

fn token_value(uncached: i64, cache_read: i64, cache_write: i64, output: i64) -> Value {
    tokens(uncached, cache_read, cache_write, output).to_value()
}

fn record(app: &str, model: &str, hour_ms: i64, tokens: Tokens) -> HourRecord {
    HourRecord { app: app.into(), model: model.into(), hour_ms: hour_ms as f64, tokens }
}

fn member(machine_id: &str, name: &str, last_report_at_ms: i64, usage: Vec<HourRecord>) -> Member {
    Member {
        machine_id: machine_id.into(),
        name: name.into(),
        is_online: true,
        last_report_at_ms: last_report_at_ms as f64,
        usage: usage.into(),
        ..Member::default()
    }
}

fn offline(machine_id: &str, name: &str, last_report_at_ms: i64) -> Member {
    Member { is_online: false, ..member(machine_id, name, last_report_at_ms, Vec::new()) }
}

fn usage_line(at_ms: i64, id: &str, model: &str, usage: &Value) -> String {
    js::stringify(&json!({
        "type": "assistant",
        "timestamp": iso(at_ms),
        "requestId": format!("r-{id}"),
        "message": { "id": format!("m-{id}"), "model": model, "content": [], "usage": usage },
    }))
}

fn claude_line(at_ms: i64, id: impl ToString, output: i64) -> String {
    let usage = json!({ "input_tokens": 10, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 50, "output_tokens": output });
    usage_line(at_ms, &id.to_string(), "claude-test-5", &usage)
}

fn codex_rollout(at_ms: i64, input: i64, cached: i64, output: i64) -> String {
    let usage = json!({ "input_tokens": input, "cached_input_tokens": cached, "output_tokens": output, "total_tokens": input + output });
    let info = json!({ "last_token_usage": usage, "total_token_usage": usage });
    let lines = [
        json!({ "type": "turn_context", "timestamp": iso(at_ms), "payload": { "model": "gpt-test-1" } }),
        json!({ "type": "event_msg", "timestamp": iso(at_ms), "payload": { "type": "token_count", "info": info } }),
    ];
    lines.iter().map(js::stringify).collect::<Vec<_>>().join("\n")
}

fn export_file(exported_at_ms: i64, machines: Value) -> Value {
    json!({ "format": "asb-usage-export", "version": 1, "exportedAtMs": exported_at_ms, "machines": machines })
}

/// The `names` of each item.
fn rows(items: &Value, names: &[&str]) -> Value {
    let row = |item: &Value| names.iter().map(|name| item[*name].clone()).collect::<Value>();
    items.as_array().unwrap().iter().map(row).collect()
}

/// The items of a machine.
fn of(items: &Value, machine_id: &str) -> Value {
    items.as_array().unwrap().iter().filter(|item| item["machineId"] == machine_id).cloned().collect()
}

/// The records of one machine without the price fields, for exact token checks.
fn sums(report: &Value, machine_id: &str) -> Value {
    rows(&of(&report["records"], machine_id), &["app", "model", "bucket", "tokens"])
}

fn output_sum(records: &Value) -> i64 {
    records.as_array().unwrap().iter().map(|record| record["tokens"]["output"].as_i64().unwrap()).sum()
}

fn sorted(items: &Value) -> Vec<String> {
    let mut texts: Vec<_> = items.as_array().unwrap().iter().map(js::stringify).collect();
    texts.sort();
    texts
}

fn length(items: &Value) -> usize {
    items.as_array().unwrap().len()
}

fn read_json(file: &str) -> Value {
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
}

fn read_gzip(file: &str) -> String {
    let mut text = String::new();
    flate2::read::MultiGzDecoder::new(fs::File::open(file).unwrap()).read_to_string(&mut text).unwrap();
    text
}

fn write_gzip(file: &str, text: &str) {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, text.as_bytes()).unwrap();
    write_private(file, &encoder.finish().unwrap());
}

/// A file with mode 0600 in a 0700 folder.
fn write_private(file: &str, bytes: &[u8]) {
    asb_core::safe_file::create_private_dir(Path::new(file).parent().unwrap()).unwrap();
    asb_core::safe_file::write_atomic(file, bytes, 0o600).unwrap();
}

#[cfg(unix)]
fn mode(file: &str) -> u32 {
    asb_core::safe_file::mode(&fs::metadata(file).unwrap()) & 0o777
}

fn untitled(_app: &str, _id: &str) -> String {
    String::new()
}

/// One table for all databases of OpenCode, and one row for each (ID, session, time, data).
fn write_open_code(file: &str, rows: &[(&str, &str, i64, Value)]) -> rusqlite::Connection {
    fs::create_dir_all(Path::new(file).parent().unwrap()).unwrap();
    let database = rusqlite::Connection::open(file).unwrap();
    let table = "create table if not exists session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text)";
    database.execute(table, []).unwrap();
    for (id, session, at_ms, data) in rows {
        let insert = "insert into session_message values (?1, ?2, 'assistant', 0, ?3, ?3, ?4)";
        database.execute(insert, (id, session, at_ms, js::stringify(data))).unwrap();
    }
    database
}

/// A home with made-up transcripts, the options of a service, and what the service did outside.
struct Bench {
    root: TempDir,
    clock: Arc<AtomicI64>,
    logs: Rc<RefCell<Vec<String>>>,
    /// The number of downloads of the price list.
    fetches: Rc<Cell<usize>>,
    sources: Rc<RefCell<Vec<UsageSource>>>,
    busy: Rc<Cell<bool>>,
    changes: Rc<Cell<u64>>,
}

impl Bench {
    /// With the Claude source and the folder of its transcripts.
    fn new() -> Self {
        Self::in_folder(tempfile::tempdir().unwrap())
    }

    fn in_folder(root: TempDir) -> Self {
        let bench = Self {
            root,
            clock: Arc::new(AtomicI64::new(BASE)),
            logs: Rc::default(),
            fetches: Rc::default(),
            sources: Rc::default(),
            busy: Rc::default(),
            changes: Rc::default(),
        };
        fs::create_dir_all(bench.path("claude/projects/project")).unwrap();
        bench.add_source("claude-desktop-code", "claude-app", "claude/projects");
        bench
    }

    fn add_source(&self, provider: &str, data_dir: &str, projects_dir: &str) {
        let projects_dir = if projects_dir.is_empty() { String::new() } else { self.path(projects_dir) };
        let source = ReaderSource { data_dir: self.path(data_dir), projects_dir, ..ReaderSource::default() };
        self.sources.borrow_mut().push(UsageSource { is_enabled: true, provider: provider.into(), source });
    }

    fn path(&self, name: &str) -> String {
        name.split('/').fold(self.root.path().to_owned(), |path, part| path.join(part)).to_str().unwrap().to_owned()
    }

    fn write(&self, name: &str, lines: &[String]) {
        let file = self.path(name);
        fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
        fs::write(file, format!("{}\n", lines.join("\n"))).unwrap();
    }

    /// Writes a Claude transcript.
    fn claude(&self, name: &str, lines: &[String]) {
        self.write(&format!("claude/projects/project/{name}.jsonl"), lines);
    }

    fn remove_claude(&self, name: &str) {
        fs::remove_file(self.path(&format!("claude/projects/project/{name}.jsonl"))).unwrap();
    }

    fn ledger_file(&self) -> String {
        self.path("config/asb/usage/usage-ledger.json")
    }

    fn tiers_file(&self) -> String {
        self.path("config/asb/usage/usage-tiers.json")
    }

    fn ledger_names(&self) -> Vec<String> {
        read_dir_sorted(self.path("config/asb/usage")).unwrap()
    }

    fn write_ledger(&self, own_records: Value, machines: Value) {
        let own = json!({ "machineId": SELF, "name": "engine-a", "records": own_records });
        let text = js::stringify(&json!({ "version": 1, "self": own, "machines": machines }));
        write_private(&self.ledger_file(), text.as_bytes());
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::Relaxed)
    }

    fn set_clock(&self, at_ms: i64) {
        self.clock.store(at_ms, Ordering::Relaxed);
    }

    /// Moves only the clock.
    fn move_clock(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }

    /// Moves the clock and the timers, and waits for the work of the timers.
    async fn pass(&self, ms: i64) {
        self.move_clock(ms);
        tokio::time::sleep(Duration::from_millis(ms.unsigned_abs())).await;
        settle().await;
    }

    fn take_logs(&self) -> Vec<String> {
        self.logs.take()
    }

    fn options(&self) -> UsageOptions {
        let clock = Arc::clone(&self.clock);
        let (logs, fetches) = (Rc::clone(&self.logs), Rc::clone(&self.fetches));
        let sources = Rc::clone(&self.sources);
        let busy = Rc::clone(&self.busy);
        let fetch = Rc::new(move |_url, _accept| {
            fetches.set(fetches.get() + 1);
            let rates = json!({ "claude-test-5": {
                "input_cost_per_token": 5e-6,
                "output_cost_per_token": 2.5e-5,
                "cache_read_input_token_cost": 5e-7,
                "cache_creation_input_token_cost": 6.25e-6,
            } });
            Box::pin(async move { Some(js::stringify(&rates).into_bytes()) }) as asb_engine::usage::LocalFuture<_>
        });
        let home = self.root.path().to_str().unwrap().to_owned();
        UsageOptions {
            read_sources: Rc::new(move || {
                let sources = sources.borrow().clone();
                Box::pin(async move { Ok(sources) })
            }),
            machine: Rc::new(|| Machine { machine_id: SELF.into(), name: "engine-a".into() }),
            cache_dir: self.path("cache"),
            now: Arc::new(move || clock.load(Ordering::Relaxed)),
            log: Rc::new(move |line| logs.borrow_mut().push(line.to_owned())),
            ledger_file: Some(self.ledger_file()),
            busy: Rc::new(move || busy.get()),
            time_zone: Some(TimeZone::UTC),
            yield_timers: still_yield_timers,
            ..UsageOptions::new(Env::new(), Platform::CURRENT, home, fetch)
        }
    }

    /// The function of local row changes for `UsageOptions::changes`.
    fn changes(&self) -> Option<Rc<dyn Fn() -> u64>> {
        let changes = Rc::clone(&self.changes);
        Some(Rc::new(move || changes.get()))
    }

    fn service(&self) -> UsageService {
        UsageService::new(self.options())
    }

    /// A service with another cache folder.
    fn service_with_cache(&self, cache: &str) -> UsageService {
        UsageService::new(UsageOptions { cache_dir: self.path(cache), ..self.options() })
    }

    fn service_without_ledger(&self) -> UsageService {
        UsageService::new(UsageOptions { ledger_file: None, ..self.options() })
    }
}

/// One full scan and a fresh price table.
async fn load(usage: &UsageService) {
    usage.refresh().await;
    report(usage, "30d", &[]);
    usage.prices_idle().await;
}

fn report(usage: &UsageService, period: &str, members: &[Member]) -> Value {
    usage.report(Period::from_name(period).unwrap(), members, &untitled)
}

fn hourly(usage: &UsageService, period: &str) -> Value {
    usage.local_hourly(Period::from_name(period).unwrap(), &untitled)
}

async fn export(usage: &UsageService, members: &[Member]) -> Value {
    js::parse(&usage.export_all(members).await.unwrap().to_text()).unwrap()
}
