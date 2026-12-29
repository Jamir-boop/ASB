//! `test/reader-positions.test.mjs`: the positions file itself and its section `remote`. The rest of the record tests of each reader are in
//! `part_codex` and `part_claude`, with their records in memory, and the tests of the board rows are in 2A.
//! A new `Engine` is a new engine: its caches are empty.

use std::fs;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asb_core::claude::desktop::ClaudeReader;
use asb_core::claude::positions::{ClaudeLifecyclePositions, ClaudeTailPositions};
use asb_core::claude::remote::{ClaudeSources, RemoteReader};
use asb_core::codex::rollout::RolloutReader;
use asb_core::codex::signals::RolloutSignals;
use asb_core::js;
use asb_core::platform::Platform::Linux;
use asb_core::positions::{
    MAX_POSITION_FILE_BYTES, MAX_POSITION_RECORD_BYTES, MAX_POSITION_RECORDS, POSITION_SAVE_INTERVAL_MS,
    PositionOptions, ReaderPositions,
};
use asb_core::positions_api::PositionSection;
use asb_core::process::random_hex;
use asb_core::reader::FileScan;
use asb_core::thread::Thread;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::TempDir;

use super::cache::{self, Cache, Header, header, row, watch_after};
use crate::part_claude::fixture as claude;
use crate::part_claude::fixture::Fixture;
use crate::part_codex::support::{append, event, file_size, jsonl, read};
use crate::support::at;

const KEY: [u8; 32] = [0xa1; 32];
const SECTIONS: [&str; 5] = ["codex", "claude", "codexTail", "claudeTail", "remote"];
#[cfg(unix)]
const UNSAFE: &str = "ASB does not use its reader positions: the cache folder is a link or belongs to another user.";
const MONTH_MS: i64 = 30 * 24 * 60 * 60 * 1000;

type NamedChange = (&'static str, fn(&mut Value));

struct Engine {
    rollouts: Arc<RolloutReader>,
    claude: ClaudeSources,
    positions: ReaderPositions,
    logs: Arc<Mutex<Vec<String>>>,
    clock: Arc<AtomicI64>,
}

fn sections(rollouts: &Arc<RolloutReader>, claude: &ClaudeSources) -> [Arc<dyn PositionSection>; 5] {
    let [codex, codex_tail] = rollouts.position_sections();
    [
        codex,
        Arc::new(ClaudeLifecyclePositions(claude.local.clone())),
        codex_tail,
        Arc::new(ClaudeTailPositions(claude.local.clone())),
        claude.remote.position_section(),
    ]
}

impl Engine {
    fn start(file: &str) -> Self {
        Self::with(file, |_| {})
    }

    fn with(file: &str, change: impl FnOnce(&mut PositionOptions)) -> Self {
        let (logs, clock) = (Arc::<Mutex<Vec<String>>>::default(), Arc::new(AtomicI64::new(js::now_ms())));
        let (log, now) = (logs.clone(), clock.clone());
        let mut options = PositionOptions::new(file, || Some(KEY.to_vec()));
        options.log = Box::new(move |line| log.lock().unwrap().push(line.to_owned()));
        options.now_ms = Box::new(move || now.load(Ordering::Relaxed));
        options.save_delay = Duration::ZERO;
        change(&mut options);
        let (rollouts, claude) = (Arc::<RolloutReader>::default(), ClaudeSources::default());
        let positions = ReaderPositions::new(options, sections(&rollouts, &claude));
        positions.ready();
        Self { rollouts, claude, positions, logs, clock }
    }

    /// The signals of each log, and the bytes that this read took.
    fn read(&self, logs: &[String]) -> Vec<(RolloutSignals, u64)> {
        let bytes = || self.rollouts.stats().bytes_read + self.rollouts.stats().lifecycle_bytes_read;
        let read_one = |log: &String| {
            let before = bytes();
            (read(&self.rollouts, log, 4096, 4096), bytes() - before)
        };
        logs.iter().map(read_one).collect()
    }

    /// The rows of the desktop sessions in the order of their IDs, and the bytes of their transcripts that this engine read.
    fn load(&self, fixture: &mut Fixture) -> (Vec<Arc<Thread>>, u64) {
        fixture.reader = self.claude.local.clone();
        let mut threads = fixture.load_all(claude::NOW).threads;
        threads.sort_by(|a, b| a.id.cmp(&b.id));
        (threads, fixture.bytes_read())
    }

    fn remote(&self, cache: &Cache) -> Vec<Arc<Thread>> {
        let scan = FileScan::untrusted();
        self.claude.remote.load(cache.app_dir(), Linux, &scan, cache::NOW as f64).unwrap().threads
    }

    fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }

    fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }
}

/// The folder of the tests, and the positions file in it.
fn folder() -> (TempDir, String) {
    let folder = TempDir::new().unwrap();
    let file = at(&folder, "readers/positions.json");
    (folder, file)
}

fn exists(file: &str) -> bool {
    fs::metadata(file).is_ok()
}

fn read_saved(file: &str) -> Value {
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
}

/// A private file with this content in the place of the old one.
fn write_saved(file: &str, text: &str) {
    drop(fs::remove_file(file));
    asb_core::safe_file::write_atomic(file, text.as_bytes(), 0o600).unwrap();
}

/// `text` with a change of its value.
fn edited(text: &str, change: impl FnOnce(&mut Value)) -> String {
    let mut value = js::parse(text).unwrap();
    change(&mut value);
    js::stringify(&value)
}

fn records<'a>(saved: &'a Value, section: &str) -> &'a Vec<Value> {
    saved[section]["records"].as_array().unwrap()
}

fn times(saved: &Value, section: &str) -> Vec<f64> {
    records(saved, section).iter().map(|record| record["atMs"].as_f64().unwrap()).collect()
}

fn keys(saved: &Value, section: &str) -> Vec<String> {
    let mut keys: Vec<String> =
        records(saved, section).iter().map(|record| record["k"].as_str().unwrap().to_owned()).collect();
    keys.sort();
    keys
}

/// The record key of the file format: the first 16 bytes of HMAC-SHA-256 of `<section>\0<path>`.
fn record_key(section: &str, file_path: &str) -> String {
    let digest = Hmac::<Sha256>::new_from_slice(&KEY).unwrap().chain_update(format!("{section}\0{file_path}"));
    digest.finalize().into_bytes()[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

fn filler(at_ms: i64, bytes: usize) -> String {
    let line = event(at_ms, json!({ "type": "tool_output", "text": format!("MARKEROUTPUT {}", "x".repeat(1024)) }));
    jsonl(&vec![line; bytes.div_ceil(1100)])
}

/// Rollouts whose tail has no lifecycle event, so each read scans the full log and each log gets a record.
fn rollouts(folder: &TempDir, count: usize, bytes: usize) -> Vec<String> {
    let write = |index| {
        let path = at(folder, &format!("plain-{index}.jsonl"));
        let head = jsonl(&[
            event(cache::NOW - 600_000, json!({ "type": "task_started" })),
            event(cache::NOW - 590_000, json!({ "type": "user_message", "message": "MARKERPROMPT" })),
        ]);
        fs::write(&path, head + &filler(cache::NOW - 500_000, bytes)).unwrap();
        path
    };
    (0..count).map(write).collect()
}

fn grow(log: &str) {
    let end = event(cache::NOW - 1000, json!({ "type": "task_complete" }));
    append(log, jsonl(&[end]) + &filler(cache::NOW, 2048));
}

fn signals(reads: &[(RolloutSignals, u64)]) -> Vec<&RolloutSignals> {
    reads.iter().map(|(signals, _)| signals).collect()
}

/// Sessions of the Claude app `p0`, `p1`, … with an open agent, a message, and a transcript larger than the tail of 4 KiB.
fn transcripts(count: usize) -> Fixture {
    let fixture = Fixture { max_bytes: 4096, ..Fixture::new() };
    for index in 0..count {
        fixture.session(&format!("p{index}"), json!({ "cliSessionId": format!("cli-p{index}") }));
        let sender = "<cross-session-message from-session=\"local_00000000-0000-4000-8000-000000000001\">MARKERPROMPT";
        let content = format!("MARKERPROMPT\n{sender}</cross-session-message>");
        let records = json!([
            claude::prompt(-600_000),
            claude::agent_launch(-590_000, "kid"),
            claude::event("user", -580_000, json!({ "isMeta": true, "message": { "content": content } })),
            claude::open_call(-570_000, "wrap", "mcp__ccd_turn__wrap_up"),
            claude::open_call(-560_000, "send", "SendMessage"),
            vec![claude::padding(-500_000, 1024); 100],
        ]);
        fixture.write(&transcript(index), claude::jsonl(&records));
    }
    fixture
}

fn transcript(index: usize) -> String {
    format!("projects/project/cli-p{index}.jsonl")
}

#[test]
fn a_missing_damaged_old_or_foreign_positions_file_gives_full_reads() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 3, 100 * 1024);
    let first = Engine::start(&file);
    first.read(&logs);
    first.positions.flush();
    let good = fs::read_to_string(&file).unwrap();
    logs.iter().for_each(|log| grow(log));
    let full = Engine::start(&at(&folder, "full/positions.json")).read(&logs);
    let resumed = Engine::start(&file).read(&logs);
    assert_eq!(signals(&resumed), signals(&full));
    assert!(resumed.iter().zip(&full).all(|((_, resumed), (_, full))| resumed * 4 < *full));
    let other_format = |copy: &mut Value| {
        copy["codex"]["version"] = "codex-0".into();
        copy["codexTail"]["version"] = "codex-tail-0".into();
    };
    let whole = [
        ("empty", String::new()),
        ("bad JSON", "{\"version\":1,".to_owned()),
        ("cut JSON", good[..good.len() / 2].to_owned()),
        ("version 1", edited(&good, |copy| copy["version"] = 1.into())),
        ("version 3", edited(&good, |copy| copy["version"] = 3.into())),
        ("other key check", edited(&good, |copy| copy["keyCheck"] = "0".repeat(32).into())),
        ("other format version", edited(&good, other_format)),
        ("too large", good.clone() + &" ".repeat(MAX_POSITION_FILE_BYTES as usize)),
    ];
    let check = |name: &str, engine: &Engine| {
        let run = engine.read(&logs);
        assert_eq!(run, full, "{name}");
        assert_eq!(engine.logs(), [""; 0], "{name}");
    };
    for (name, text) in whole {
        write_saved(&file, &text);
        check(name, &Engine::start(&file));
    }
    // The largest file that ASB reads.
    write_saved(&file, &(good.clone() + &" ".repeat(MAX_POSITION_FILE_BYTES as usize - good.len())));
    assert_eq!(Engine::start(&file).read(&logs), resumed);
    // With another key, the same file is foreign.
    write_saved(&file, &good);
    check("another key", &Engine::with(&file, |options| options.key = Box::new(|| Some(vec![0xb2; 32]))));
    fs::remove_file(&file).unwrap();
    check("missing", &Engine::start(&file));
}

#[test]
fn a_saved_record_that_fails_its_full_check_gives_a_full_read_and_is_not_carried_to_the_next_file() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 2, 100 * 1024);
    let first = Engine::start(&file);
    let full = first.read(&logs[..1]);
    first.read(&logs);
    first.positions.flush();
    let mut saved = read_saved(&file);
    for section in ["codex", "codexTail"] {
        assert_eq!(records(&saved, section).len(), 2);
        for record in saved[section]["records"].as_array_mut().unwrap() {
            record["note"] = "MARKERPROMPT".into();
        }
    }
    write_saved(&file, &js::stringify(&saved));
    let engine = Engine::start(&file);
    assert_eq!(engine.read(&logs[..1]), full);
    engine.positions.flush();
    assert!(!fs::read_to_string(&file).unwrap().contains("MARKERPROMPT"));
    for section in ["codex", "codexTail"] {
        assert_eq!(keys(&read_saved(&file), section), [record_key(section, &logs[0])]);
    }
}

/// `template` with another key and time.
fn copy(template: &Value, at_ms: f64) -> Value {
    let mut copy = template.clone();
    copy["k"] = random_hex(16).into();
    copy["atMs"] = js::number(at_ms);
    copy
}

fn newest(count: usize, first_ms: f64) -> Vec<f64> {
    (0..count).map(|index| first_ms - index as f64 * 1000.0).collect()
}

/// The file after a load and a save with no read.
fn carried(file: &str, saved: &Value) -> Value {
    let text = js::stringify(saved);
    assert!((text.len() as u64) < MAX_POSITION_FILE_BYTES - 256 * 1024);
    write_saved(file, &text);
    Engine::start(file).positions.flush();
    read_saved(file)
}

#[test]
fn the_positions_file_keeps_the_newest_5000_records_and_at_most_256_kib_for_one_record() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 1, 100 * 1024);
    let first = Engine::start(&file);
    first.read(&logs);
    first.load(&mut transcripts(1));
    first.positions.flush();
    let mut saved = read_saved(&file);
    let [template, claude_template] = ["codex", "claude"].map(|section| records(&saved, section)[0].clone());
    let at_ms = js::now_ms() as f64;
    let copies = |template: &Value, count: usize, first_ms: f64| -> Vec<Value> {
        newest(count, first_ms).into_iter().map(|at_ms| copy(template, at_ms)).collect()
    };
    let mut codex = copies(&template, 6000, at_ms);
    let mut big = copy(&template, at_ms + 1000.0);
    big["questions"] = json!([["call_big", 0, 1, (0..60_000).collect::<Vec<_>>()]]);
    codex.extend([big, copy(&template, at_ms - (MONTH_MS + 86_400_000) as f64)]);
    saved["codex"]["records"] = codex.into();
    // The Claude section has its own limit of records: its newest 5000 stay, also when they are older than the Codex records.
    saved["claude"]["records"] = copies(&claude_template, 5050, at_ms - 500.0).into();
    let value = carried(&file, &saved);
    assert_eq!(times(&value, "codex"), newest(MAX_POSITION_RECORDS, at_ms));
    assert!(records(&value, "codex").iter().all(|record| js::stringify(record).len() <= MAX_POSITION_RECORD_BYTES));
    assert_eq!(times(&value, "claude"), newest(MAX_POSITION_RECORDS, at_ms - 500.0));
    // The file is compact JSON in this section, key, and record order.
    for section in ["codex", "claude"] {
        saved[section]["records"].as_array_mut().unwrap().truncate(MAX_POSITION_RECORDS);
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), js::stringify(&saved));
}

#[test]
fn the_tail_results_and_the_cache_buckets_keep_their_newest_5000_records_each_and_records_older_than_30_days_go() {
    let (folder, file) = folder();
    let first = Engine::start(&file);
    first.read(&rollouts(&folder, 1, 100 * 1024));
    first.positions.flush();
    let mut saved = read_saved(&file);
    let template = records(&saved, "codexTail")[0].clone();
    let at_ms = js::now_ms() as f64;
    let old = at_ms - (MONTH_MS + 86_400_000) as f64;
    let bucket = json!({ "k": "", "atMs": 0, "guard": random_hex(16), "count": 1, "open": [] });
    let with_old = |template: &Value, first_ms: f64| -> Value {
        newest(5050, first_ms).into_iter().chain([old]).map(|at_ms| copy(template, at_ms)).collect()
    };
    saved["codexTail"]["records"] = with_old(&template, at_ms);
    saved["remote"]["records"] = with_old(&bucket, at_ms - 500.0);
    let value = carried(&file, &saved);
    assert_eq!(times(&value, "codexTail"), newest(5000, at_ms));
    assert_eq!(times(&value, "remote"), newest(5000, at_ms - 500.0));
    // The limit of the age, with the same clock at the load and the save.
    let clock = js::now_ms();
    let limits = [clock - MONTH_MS, clock - MONTH_MS - 1].map(|at_ms| copy(&bucket, at_ms as f64));
    saved["remote"]["records"] = limits.to_vec().into();
    write_saved(&file, &js::stringify(&saved));
    Engine::with(&file, |options| options.now_ms = Box::new(move || clock)).positions.flush();
    assert_eq!(times(&read_saved(&file), "remote"), [(clock - MONTH_MS) as f64]);
}

#[test]
fn the_file_limit_drops_the_oldest_records_first() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 30, 8 * 1024);
    let engine = Engine::with(&file, |options| options.max_file_bytes = 6000);
    engine.read(&logs);
    engine.positions.flush();
    let (size, saved) = (file_size(&file), read_saved(&file));
    let kept = times(&saved, "codex");
    assert!(size <= 6000 && kept.len() > 2 && kept.len() < 30, "{size} bytes, {} records", kept.len());
    assert!(kept.is_sorted_by(|a, b| a >= b));
    let (codex, tail) = (30 - kept.len(), 30 - records(&saved, "codexTail").len());
    assert!(codex > 0 && tail > 0);
    let count = codex + tail;
    let line = format!(
        "ASB reader positions: {count} records did not fit in the 0.0057220458984375 MiB file (codex {codex}, codexTail {tail})."
    );
    assert_eq!(engine.logs(), std::slice::from_ref(&line));
    // The same text is not written again, and the same total is not logged again.
    fs::remove_file(&file).unwrap();
    engine.positions.flush();
    assert_eq!(engine.logs(), [line]);
    assert!(!exists(&file));
}

#[test]
fn a_file_filled_to_the_limit_is_not_longer_than_the_limit() {
    let (folder, file) = folder();
    let engine = Engine::start(&file);
    engine.read(&rollouts(&folder, 12, 4 * 1024));
    // The head and the five section envelopes are about 500 bytes. Each limit from a few bytes above that to larger values must give a file
    // of at most that limit, also when only a few bytes of a record fit.
    let mut filled = 0;
    for limit in 520..=1400 {
        let mut options = PositionOptions::new(&file, || Some(KEY.to_vec()));
        options.max_file_bytes = limit;
        options.log = Box::new(|_| {});
        let positions = ReaderPositions::new(options, sections(&engine.rollouts, &engine.claude));
        drop(fs::remove_file(&file));
        positions.ready();
        positions.flush();
        let size = file_size(&file);
        assert!(size <= limit, "{size} bytes for a {limit}-byte limit");
        filled += usize::from(size > limit - 40);
    }
    assert!(filled > 10, "{filled} near-full files");
}

/// Each step removes the file, so a file after a step shows a write in that step.
fn wrote(file: &str) -> bool {
    fs::remove_file(file).is_ok()
}

#[test]
fn positions_are_saved_once_after_the_first_scan_then_at_most_once_in_10_minutes_when_they_changed_and_at_flush() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 2, 100 * 1024);
    let engine = Engine::start(&file);
    engine.read(&logs[..1]);
    engine.positions.scan_done();
    assert!(wrote(&file), "a write after the first scan");
    engine.read(&logs[1..]);
    engine.positions.scan_done();
    assert!(!wrote(&file), "no second write in 10 minutes");
    engine.advance(POSITION_SAVE_INTERVAL_MS + 1);
    engine.positions.scan_done();
    assert!(wrote(&file), "a write of the change after 10 minutes");
    engine.advance(POSITION_SAVE_INTERVAL_MS + 1);
    engine.positions.scan_done();
    assert!(!wrote(&file), "no write when the text did not change");
    grow(&logs[0]);
    engine.read(&logs[..1]);
    engine.positions.flush();
    let mut wanted: Vec<String> = logs.iter().map(|log| record_key("codex", log)).collect();
    wanted.sort();
    assert_eq!(keys(&read_saved(&file), "codex"), wanted, "flush writes a change at once");
}

#[test]
fn the_records_are_built_at_most_once_in_10_minutes_also_when_the_text_did_not_change_and_a_save_waits_for_its_delay() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 2, 100 * 1024);
    let engine = Engine::start(&file);
    engine.read(&logs[..1]);
    engine.positions.scan_done();
    assert!(wrote(&file), "the first scan");
    engine.advance(POSITION_SAVE_INTERVAL_MS + 1);
    engine.positions.scan_done();
    assert!(!wrote(&file), "the check of this window finds the same text");
    engine.read(&logs[1..]);
    engine.advance(1000);
    engine.positions.scan_done();
    assert!(!wrote(&file), "the change waits for the next window");
    engine.advance(POSITION_SAVE_INTERVAL_MS - 1001);
    engine.positions.scan_done();
    assert!(!wrote(&file), "one millisecond before the next window");
    engine.advance(1);
    engine.positions.scan_done();
    assert!(wrote(&file), "the change is saved in the next window");
    // A save after a scan starts after its delay, and a flush has none.
    let delayed = Engine::with(&file, |options| options.save_delay = Duration::from_millis(300));
    let start = std::time::Instant::now();
    delayed.positions.flush();
    assert!(wrote(&file) && start.elapsed() < Duration::from_millis(300));
    delayed.advance(POSITION_SAVE_INTERVAL_MS + 1);
    delayed.read(&logs);
    let start = std::time::Instant::now();
    delayed.positions.scan_done();
    assert!(wrote(&file) && start.elapsed() >= Duration::from_millis(300));
}

#[test]
fn a_failed_write_logs_one_line_and_keeps_the_reader_working_no_key_means_no_positions_and_no_file() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 1, 100 * 1024);
    asb_core::safe_file::create_private_dir(at(&file, "blocker")).unwrap();
    let engine = Engine::start(&file);
    engine.read(&logs);
    engine.positions.flush();
    assert_eq!(engine.logs(), ["ASB cannot save its reader positions. It keeps the old file."]);
    let names = asb_core::folder::read_dir_sorted(at(&folder, "readers")).unwrap();
    assert_eq!(names, ["positions.json"], "no temporary file stays");
    grow(&logs[0]);
    let other = at(&folder, "other/positions.json");
    // A key that never comes, no key, an empty key, and a key read that fails.
    let wait = || {
        std::thread::sleep(Duration::from_secs(20));
        None
    };
    let keys: [Box<dyn FnOnce() -> Option<Vec<u8>> + Send>; 3] =
        [Box::new(wait), Box::new(|| None), Box::new(|| Some(Vec::new()))];
    for key in keys {
        let no_key = Engine::with(&other, |options| {
            options.key = key;
            options.key_wait = Duration::from_millis(50);
        });
        assert_eq!(no_key.read(&logs)[0].0.lifecycle.agent_running, Some(false));
        no_key.positions.scan_done();
        no_key.positions.flush();
        assert!(!exists(&at(&folder, "other")) && no_key.logs().is_empty());
    }
    // No save before the load.
    let mut options = PositionOptions::new(&other, || Some(KEY.to_vec()));
    options.save_delay = Duration::ZERO;
    let positions = ReaderPositions::new(options, sections(&Arc::default(), &ClaudeSources::default()));
    positions.scan_done();
    positions.flush();
    assert!(!exists(&at(&folder, "other")));
}

/// No baseline test: Node.js needs no thread for the wait, so a process limit that is full does not stop the engine. Then ASB has no positions.
#[cfg(target_os = "linux")]
#[test]
fn a_system_that_gives_no_thread_gives_no_positions() {
    use rustix::process::{Resource, Rlimit, setrlimit};
    let test = "part_claude_cli::reader_positions::a_system_that_gives_no_thread_gives_no_positions";
    // With one test thread, the test runs on the first thread of its process.
    if crate::support::in_own_process(test, &[("RUST_TEST_THREADS", "1")]).is_none() {
        return;
    }
    let (folder, file) = folder();
    Engine::start(&file).positions.flush();
    let before = fs::read_to_string(&file).unwrap();
    fs::write(&file, before.replacen('{', "{ ", 1)).unwrap();
    setrlimit(Resource::Nproc, Rlimit { current: Some(1), maximum: Some(1) }).unwrap();
    if std::thread::Builder::new().spawn(|| ()).is_ok() {
        println!("skipped: the limit does not count for root");
        return;
    }
    let engine = Engine::start(&file);
    engine.positions.scan_done();
    engine.positions.flush();
    assert!(engine.logs().is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), before.replacen('{', "{ ", 1), "no save without a key");
    drop(folder);
}

/// Every text in a value.
fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        Value::Object(map) => map.values().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

fn is_digest(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_version(text: &str) -> bool {
    ["codex-1", "claude-3", "codex-tail-1", "claude-tail-3", "remote-1"].contains(&text)
}

#[test]
fn the_positions_file_has_no_message_text_path_folder_name_or_raw_guard_bytes() {
    let home = TempDir::new().unwrap();
    let folder = tempfile::Builder::new().prefix("MARKERFOLDER").tempdir_in(&home).unwrap();
    let logs = rollouts(&folder, 2, 100 * 1024);
    let question = |id: &str| {
        let arguments = json!({ "questions": [{ "id": "one", "question": "MARKERQUESTION" }] }).to_string();
        let name = "request_user_input_async";
        event(cache::NOW, json!({ "type": "function_call", "name": name, "call_id": id, "arguments": arguments }))
    };
    let output = json!({ "accepted": true, "text": "MARKEROUTPUT" }).to_string();
    let answer = json!({ "type": "function_call_output", "call_id": "call_ok", "output": output });
    let reply = event(cache::NOW, json!({ "type": "agent_message", "message": "MARKERREPLY" }));
    let lines = [question("call_ok"), event(cache::NOW, answer), reply];
    append(&logs[0], jsonl(&lines) + &filler(cache::NOW, 8192));
    // A question ID that is not a plain ID: this log gets no record.
    append(&logs[1], jsonl(&[question("call /MARKERFOLDER")]) + &filler(cache::NOW, 8192));
    let file = at(&home, "cache/readers/positions.json");
    let engine = Engine::start(&file);
    assert!(engine.read(&logs).iter().all(|(signals, _)| signals.questions.awaiting_user_input));
    engine.positions.flush();
    let text = fs::read_to_string(&file).unwrap();
    let home_name = home.path().file_name().unwrap().to_str().unwrap();
    for marker in ["MARKER", home_name, "/", "\\"] {
        assert!(!text.contains(marker), "{marker}");
    }
    for log in &logs {
        let bytes = fs::read(log).unwrap();
        let guard = &bytes[bytes.len() - 64..];
        assert!(!text.contains(std::str::from_utf8(guard).unwrap()));
        assert!(!text.contains(&guard.iter().map(|byte| format!("{byte:02x}")).collect::<String>()));
    }
    let value = read_saved(&file);
    assert_eq!(keys(&value, "codex"), [record_key("codex", &logs[0])]);
    // The tail result has no ID: both logs get one, also the log with the question ID that is not a plain ID.
    let mut wanted = logs.iter().map(|log| record_key("codexTail", log)).collect::<Vec<_>>();
    wanted.sort();
    assert_eq!(keys(&value, "codexTail"), wanted);
    let kinds = ["", "agent", "user", "task_started", "task_complete"];
    for text in strings(&value) {
        assert!(is_digest(text) || is_version(text) || kinds.contains(&text) || text == "call_ok", "{text}");
    }
    assert!(strings(&value).contains(&"call_ok"));
}

#[cfg(unix)]
#[test]
fn the_positions_folder_is_0700_and_the_file_0600_a_link_or_a_foreign_owner_turns_the_positions_off() {
    use asb_core::safe_file::{mode, set_mode};
    let (folder, file) = folder();
    let logs = rollouts(&folder, 1, 100 * 1024);
    let readers = at(&folder, "readers");
    let mode_of = |path: &str| mode(&fs::metadata(path).unwrap()) & 0o777;
    fs::create_dir(&readers).unwrap();
    set_mode(&readers, 0o755).unwrap();
    // A file that is not private is not used, and the next save replaces it.
    fs::write(&file, "{}").unwrap();
    set_mode(&file, 0o644).unwrap();
    let first = Engine::start(&file);
    first.read(&logs);
    first.positions.flush();
    assert_eq!((mode_of(&readers), mode_of(&file)), (0o700, 0o600));
    let good = fs::read_to_string(&file).unwrap();
    let carried = || {
        Engine::start(&file).positions.flush();
        records(&read_saved(&file), "codex").len()
    };
    assert_eq!(carried(), 1);
    set_mode(&file, 0o644).unwrap();
    assert_eq!(carried(), 0, "a file with mode 0644 is not loaded");
    write_saved(&file, &good);
    set_mode(&readers, 0o755).unwrap();
    assert_eq!(carried(), 0, "a folder with mode 0755 is not used at load");
    // A link in place of the file, and a file that is a folder.
    let real = at(&folder, "readers/real.json");
    write_saved(&real, &good);
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&real, &file).unwrap();
    assert_eq!(carried(), 0, "a link is not followed");
    // A link in place of the folder.
    let (elsewhere, linked) = (at(&folder, "elsewhere"), at(&folder, "linked"));
    asb_core::safe_file::create_private_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
    let is_off = |file: &str| {
        let engine = Engine::start(file);
        let full = engine.read(&logs);
        engine.positions.flush();
        engine.positions.scan_done();
        assert_eq!(full[0].1, first_bytes(&logs));
        assert_eq!(engine.logs(), [UNSAFE]);
    };
    is_off(&at(&linked, "positions.json"));
    assert!(asb_core::folder::read_dir_sorted(&elsewhere).unwrap().is_empty());
    // The folder becomes a link after the load.
    let later = Engine::start(&at(&folder, "later/positions.json"));
    later.read(&logs);
    std::os::unix::fs::symlink(&elsewhere, at(&folder, "later")).unwrap();
    later.positions.flush();
    later.positions.flush();
    assert_eq!(later.logs(), [UNSAFE]);
    assert!(asb_core::folder::read_dir_sorted(&elsewhere).unwrap().is_empty());
    // A foreign owner: a folder of root.
    if !rustix::process::getuid().is_root() {
        is_off("/usr/positions.json");
    }
}

/// The bytes of a full read of the first log.
#[cfg(unix)]
fn first_bytes(logs: &[String]) -> u64 {
    let reader = Arc::<RolloutReader>::default();
    read(&reader, &logs[0], 4096, 4096);
    reader.stats().bytes_read + reader.stats().lifecycle_bytes_read
}

#[test]
fn a_phase_1_file_loads_its_codex_records_a_bad_claude_section_or_record_drops_only_its_own_records() {
    let (folder, file) = folder();
    let logs = rollouts(&folder, 1, 100 * 1024);
    let mut fixture = transcripts(3);
    let first = Engine::start(&file);
    first.read(&logs);
    first.load(&mut fixture);
    first.positions.flush();
    let good = fs::read_to_string(&file).unwrap();
    assert_eq!(records(&read_saved(&file), "claude").len(), 3);
    grow(&logs[0]);
    for index in 0..3 {
        fixture.append_records(&transcript(index), &json!([claude::end(-1000), claude::padding(0, 2048)]));
    }
    let none = Engine::start(&at(&folder, "full/positions.json"));
    let (full, (full_threads, full_bytes)) = (none.read(&logs), none.load(&mut fixture));
    let mut check = |name: &str, text: &str| {
        write_saved(&file, text);
        let engine = Engine::start(&file);
        let run = engine.read(&logs);
        assert_eq!(signals(&run), signals(&full), "{name}");
        assert!(run[0].1 * 4 < full[0].1, "{name}: the Codex record is used");
        let (threads, bytes) = engine.load(&mut fixture);
        assert_eq!(threads, full_threads, "{name}");
        bytes
    };
    let resumed = check("good", &good);
    // A file of phase 1 has only the codex section.
    let whole: [NamedChange; 3] = [
        ("phase 1 file", |copy| drop(copy.as_object_mut().unwrap().shift_remove("claude"))),
        ("other Claude format version", |copy| copy["claude"]["version"] = "claude-0".into()),
        ("Claude records not a list", |copy| copy["claude"]["records"] = json!({})),
    ];
    for (name, change) in whole {
        assert_eq!(check(name, &edited(&good, change)), full_bytes, "{name}");
    }
    let target = records(&js::parse(&good).unwrap(), "claude")[1]["k"].clone();
    let bad: [NamedChange; 14] = [
        ("bad kind", |record| record["lifecycle"]["kind"] = "MARKERREPLY".into()),
        ("bad agent kind", |record| record["lifecycle"]["agents"][0][5] = "working".into()),
        ("negative offset", |record| record["offset"] = (-1).into()),
        ("offset after size", |record| record["offset"] = js::number(record["size"].as_f64().unwrap() + 1.0)),
        ("other guard size", |record| record["guardBytes"] = 63.into()),
        ("agent ID with a space", |record| record["lifecycle"]["agents"][0][0] = "kid one".into()),
        ("tool ID with a slash", |record| record["lifecycle"]["agentTools"][0][0] = "launch/x".into()),
        ("two agents with one ID", |record| {
            let agents = record["lifecycle"]["agents"].as_array_mut().unwrap();
            agents.push(agents[0].clone());
        }),
        ("short agent row", |record| drop(record["lifecycle"]["agents"][0].as_array_mut().unwrap().pop())),
        ("workflow not 0 or 1", |record| record["lifecycle"]["agentTools"][0][3] = true.into()),
        ("message sender with text", |record| record["lifecycle"]["messages"][0][0] = "MARKER text".into()),
        ("21 messages", |record| {
            let messages = (0..21).map(|index| json!([format!("local_{index}"), index]));
            record["lifecycle"]["messages"] = messages.collect();
        }),
        ("text field", |record| record["note"] = "MARKERPROMPT".into()),
        ("text in the lifecycle", |record| record["lifecycle"]["latestUserMessage"] = "MARKERPROMPT".into()),
    ];
    for (name, change) in bad {
        let text = edited(&good, |copy| {
            let records = copy["claude"]["records"].as_array_mut().unwrap();
            change(records.iter_mut().find(|record| record["k"] == target).unwrap());
        });
        let bytes = check(name, &text);
        assert!(resumed < bytes && bytes < full_bytes, "{name}: {resumed} {bytes} {full_bytes}");
    }
}

#[test]
fn a_raised_format_version_drops_only_its_section() {
    let (_folder, file) = folder();
    let mut fixture = transcripts(4);
    let first = Engine::start(&file);
    let (full, full_bytes) = first.load(&mut fixture);
    first.positions.flush();
    let good = fs::read_to_string(&file).unwrap();
    let mut check = |section: &str, version: &str| {
        write_saved(&file, &edited(&good, |copy| copy[section]["version"] = version.into()));
        let (threads, bytes) = Engine::start(&file).load(&mut fixture);
        assert_eq!(threads, full);
        bytes
    };
    let guards = 4 * 64;
    assert!(check("claudeTail", "claude-tail-3") <= guards);
    // The rows come from the tail, so a raised tail version reads the rows again, and a raised lifecycle version changes nothing.
    let raised = check("claudeTail", "claude-tail-0");
    assert!(raised > guards && raised <= full_bytes);
    assert!(check("claude", "claude-0") <= guards);
}

#[test]
fn the_utf_8_file_limit_holds_for_non_ascii_claude_row_fields_and_the_exact_strings_load_back() {
    let (_folder, file) = folder();
    let (cwd, title) = ("/work/carpeta-ñandú-项目-🦀", "Título de carpeta-ñandú-项目-🦀");
    let records_of = json!([
        claude::with(claude::prompt(-1000), json!({ "cwd": cwd })),
        claude::event("custom-title", 0, json!({ "customTitle": title })),
    ]);
    let mut fixture = Fixture::with_transcript(&records_of, 64 * 1024);
    let first = Engine::start(&file);
    first.load(&mut fixture);
    first.positions.flush();
    let full = fs::read_to_string(&file).unwrap();
    assert_eq!(records(&read_saved(&file), "claudeTail").len(), 1);
    let units = js::utf16_len(&full);
    assert!(full.len() > units + 1);
    // The range where counting code units instead of bytes could admit a record that does not fit.
    for limit in units..=full.len() + 1 {
        fs::remove_file(&file).unwrap();
        Engine::with(&file, |options| options.max_file_bytes = limit as u64).positions.flush();
        assert!(file_size(&file) <= limit as u64);
    }
    write_saved(&file, &full);
    let index = asb_core::claude::index::ProjectIndex::default();
    let scan = FileScan::untrusted();
    let options = asb_core::claude::transcript::ReadOptions {
        max_bytes: 64 * 1024,
        cache_scope: "",
        scan: &scan,
        now_ms: claude::NOW,
        live_started_at_ms: None,
    };
    let entry = asb_core::claude::index::IndexedFile {
        file_path: fixture.path(claude::ROOT),
        stat: asb_core::data_cache::StatSignature::default(),
    };
    let engine = Engine::with(&file, |options| options.max_file_bytes = full.len() as u64 + 1);
    let reader: &ClaudeReader = &engine.claude.local;
    let signals = reader.read_root_signals(&entry, &index, &options).signals;
    assert!(reader.cache_stats().signal_bytes_read <= 64, "only the saved guard is read");
    assert_eq!([signals.cwd.as_str(), &signals.custom_title], [cwd, title]);
}

fn remote_row(id: &str, title: &str) -> Value {
    row(id, json!({ "title": title }))
}

/// `body` of a watch: the event and the session of each frame.
fn watch_body(frames: &[(&str, Value)], at_ms: i64) -> String {
    let frames: String = frames.iter().map(|(event, row)| cache::frame(event, row, "")).collect();
    frames + &cache::sync(at_ms)
}

fn other_key(index: usize) -> String {
    if index % 2 == 1 {
        format!("1/0/https://claude.ai/api/organizations/{index}")
    } else {
        format!("1/0/https://cdn.example.com/asset-{index}.js")
    }
}

/// Entries that are not a session list or watch: other claude.ai URLs and other sites.
fn other_entries(cache: &Cache, indexes: std::ops::Range<usize>) {
    for key in indexes.map(other_key) {
        let bytes = [&header(&key, Header::default())[..], b"not read"].concat();
        fs::write(cache.path(&key), bytes).unwrap();
    }
}

fn titles(threads: &[Arc<Thread>]) -> Vec<(&str, &str)> {
    let mut titles: Vec<_> = threads.iter().map(|thread| (&*thread.external_id, &*thread.title)).collect();
    titles.sort_unstable();
    titles
}

/// `NOW` minus some seconds.
fn ago(seconds: i64) -> i64 {
    cache::NOW - seconds * 1000
}

/// The rows of a new engine with this file, which it then saves.
fn remote_engine(file: &str, cache: &Cache) -> Vec<Arc<Thread>> {
    let engine = Engine::start(file);
    let threads = engine.remote(cache);
    engine.positions.flush();
    threads
}

fn remote_full(cache: &Cache) -> Vec<Arc<Thread>> {
    let scan = FileScan::untrusted();
    RemoteReader::default().load(cache.app_dir(), Linux, &scan, cache::NOW as f64).unwrap().threads
}

#[test]
fn a_new_engine_with_saved_cache_buckets_shows_the_same_remote_rows_as_a_full_read_after_entries_change_grow_are_completed_and_go()
 {
    let (_folder, file) = folder();
    let cache = Cache::new();
    let rows = ["cse_s1", "cse_s2", "cse_s3"].map(|id| remote_row(id, id));
    // A list, then watches that follow it. The third is not complete, and the fourth has a bad header.
    cache.put(cache::LIST, &cache::list(&rows, ago(300)), ago(300));
    cache.put(
        &watch_after(ago(300)),
        &watch_body(&[("changed", remote_row("cse_s2", "Changed A"))], ago(200)),
        ago(200),
    );
    cache.put(&watch_after(ago(200)), &watch_body(&[("added", remote_row("cse_s4", "s4"))], ago(100)), ago(100));
    for (start, change) in
        [(100, Header { magic: 0, ..Header::default() }), (50, Header { version: 4, ..Header::default() })]
    {
        let key = watch_after(ago(start));
        cache.write(&key, &header(&key, change), ago(start - 30));
    }
    // A watch that no other response follows.
    let stale = watch_body(&[("added", remote_row("cse_old", "old"))], ago(4000));
    let stale = cache.put(&watch_after(ago(5000)), &stale, ago(4000));
    other_entries(&cache, 0..2500);
    let first = remote_engine(&file, &cache);
    assert_eq!(titles(&first), [("cse_s1", "cse_s1"), ("cse_s2", "Changed A"), ("cse_s3", "cse_s3"), ("cse_s4", "s4")]);
    // The same folder: the buckets agree, so the reader opens only the entries of a list or watch.
    #[cfg(target_os = "linux")]
    let opens = claude::Opens::of(&cache.root());
    assert_eq!(remote_engine(&file, &cache), first);
    #[cfg(target_os = "linux")]
    {
        let mut opened: Vec<String> =
            opens.take().into_iter().filter(|(_, is_open)| *is_open).map(|(name, _)| name).collect();
        opened.sort();
        opened.dedup();
        assert_eq!(opened.len(), 6, "{opened:?}");
    }
    // A watch that grew, an entry that is now complete, and an entry whose header is now good.
    let grown = [("changed", remote_row("cse_s2", "Changed B")), ("added", remote_row("cse_s7", "s7"))];
    cache.put(&watch_after(ago(300)), &watch_body(&grown, ago(200)), ago(190));
    cache.put(&watch_after(ago(100)), &watch_body(&[("added", remote_row("cse_s5", "s5"))], ago(50)), ago(40));
    cache.put(&watch_after(ago(50)), &watch_body(&[("added", remote_row("cse_s6", "s6"))], ago(20)), ago(15));
    // The off-chain watch goes. 60 other entries come, 60 go, and one is replaced by a new file.
    fs::remove_file(stale).unwrap();
    other_entries(&cache, 2500..2560);
    (0..60).for_each(|index| fs::remove_file(cache.path(&other_key(index))).unwrap());
    let replaced = cache.path(&other_key(100));
    fs::copy(&replaced, format!("{replaced}.new")).unwrap();
    fs::rename(format!("{replaced}.new"), &replaced).unwrap();
    let (saved, full) = (remote_engine(&file, &cache), remote_full(&cache));
    let ids: Vec<&str> = titles(&full).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["cse_s1", "cse_s2", "cse_s3", "cse_s4", "cse_s5", "cse_s6", "cse_s7"]);
    assert_eq!(titles(&full)[1].1, "Changed B");
    assert_eq!(saved, full);
}

#[test]
fn a_new_engine_with_saved_cache_buckets_gives_the_same_remote_rows_when_list_and_watch_entries_are_truncated_replaced_and_removed()
 {
    let (_folder, file) = folder();
    let cache = Cache::new();
    let rows = ["cse_s1", "cse_s2"].map(|id| remote_row(id, id));
    cache.put(cache::LIST, &cache::list(&rows, ago(300)), ago(300));
    let [cut, replaced, removed] =
        [(300, 200, "cse_s3"), (200, 100, "cse_s4"), (100, 50, "cse_s5")].map(|(start, end, id)| {
            cache.put(&watch_after(ago(start)), &watch_body(&[("added", remote_row(id, id))], ago(end)), ago(end))
        });
    other_entries(&cache, 0..600);
    assert_eq!(remote_engine(&file, &cache).len(), 5);
    // The last watch goes, the one before is replaced by a new file with the same bytes, and the first is cut inside its body.
    fs::remove_file(removed).unwrap();
    fs::copy(&replaced, format!("{replaced}.new")).unwrap();
    fs::rename(format!("{replaced}.new"), &replaced).unwrap();
    let bytes = fs::read(&cut).unwrap();
    fs::write(&cut, &bytes[..60]).unwrap();
    let (saved, full) = (remote_engine(&file, &cache), remote_full(&cache));
    assert_eq!(saved, full);
    // The first watch is cut and the last one is gone, so the chain has only the watch that was replaced.
    assert_eq!(titles(&full), [("cse_s4", "cse_s4")]);
}

#[test]
fn a_bad_cache_bucket_record_or_a_section_with_another_format_version_is_dropped_alone_and_gives_the_rows_of_a_full_read()
 {
    let (_folder, file) = folder();
    let cache = Cache::new();
    cache.put(cache::LIST, &cache::list(&[remote_row("cse_s1", "s1")], ago(300)), ago(300));
    other_entries(&cache, 0..400);
    remote_engine(&file, &cache);
    let good = fs::read_to_string(&file).unwrap();
    assert!(records(&read_saved(&file), "remote").len() > 300);
    let full = remote_full(&cache);
    assert_eq!(full.len(), 1);
    let check = |name: &str, change: fn(&mut Value)| {
        write_saved(&file, &edited(&good, change));
        assert_eq!(remote_engine(&file, &cache), full, "{name}");
        // The next file has every bucket again.
        assert_eq!(keys(&read_saved(&file), "remote"), keys(&js::parse(&good).unwrap(), "remote"), "{name}");
    };
    check("other remote format version", |copy| copy["remote"]["version"] = "remote-0".into());
    check("other Codex format version", |copy| copy["codex"]["version"] = "codex-0".into());
    check("a file with no remote section", |copy| drop(copy.as_object_mut().unwrap().shift_remove("remote")));
    check("records not a list", |copy| copy["remote"]["records"] = json!({}));
    let bad: [NamedChange; 11] = [
        ("count 0", |record| record["count"] = 0.into()),
        ("count over the entry limit", |record| record["count"] = 50_001.into()),
        ("open positions not in order", |record| {
            record["count"] = 3.into();
            record["open"] = json!([2, 1]);
        }),
        ("open position twice", |record| {
            record["count"] = 3.into();
            record["open"] = json!([1, 1]);
        }),
        ("open position out of range", |record| record["open"] = json!([1])),
        ("open not a list", |record| record["open"] = "MARKERNAME".into()),
        ("text field", |record| record["note"] = "MARKERNAME".into()),
        ("guard with text", |record| record["guard"] = "MARKERNAME".into()),
        ("no guard", |record| drop(record.as_object_mut().unwrap().shift_remove("guard"))),
        // A bucket that does not agree with the folder. Its names are read again, and no others.
        ("another count", |record| record["count"] = 2.into()),
        ("another guard digest", |record| record["guard"] = "0".repeat(32).into()),
    ];
    for (name, change) in bad {
        let text = edited(&good, |copy| {
            let records = copy["remote"]["records"].as_array_mut().unwrap();
            change(records.iter_mut().find(|record| record["count"] == 1).unwrap());
        });
        write_saved(&file, &text);
        assert_eq!(remote_engine(&file, &cache), full, "{name}");
        assert!(!fs::read_to_string(&file).unwrap().contains("MARKERNAME"), "{name}");
    }
}

#[test]
fn the_cache_bucket_records_have_no_url_entry_name_path_cursor_or_title() {
    let (folder, file) = folder();
    let cache = Cache::new();
    let list_key = format!("{}&MARKERPROMPT=1", cache::LIST);
    cache.put(&list_key, &cache::list(&[remote_row("cse_s1", "MARKERTITLE")], ago(300)), ago(300));
    let added = [("added", remote_row("cse_s2", "MARKERNAME"))];
    cache.put(&watch_after(ago(300)), &watch_body(&added, ago(100)), ago(100));
    other_entries(&cache, 0..300);
    assert_eq!(remote_engine(&file, &cache).len(), 2);
    let text = fs::read_to_string(&file).unwrap();
    let names = [&folder, &cache.folder].map(|folder| folder.path().file_name().unwrap().to_str().unwrap().to_owned());
    let cursor = cache::cursor(ago(300));
    for marker in ["MARKER", &names[0], &names[1], "claude.ai", "cdn.example", "resume_token", &cursor, "/", "\\"] {
        assert!(!text.contains(marker), "{marker}");
    }
    for name in asb_core::folder::read_dir_sorted(cache.root()).unwrap() {
        assert!(!text.contains(&name[..16]), "an entry name");
    }
    let value = read_saved(&file);
    let buckets = records(&value, "remote");
    assert!(buckets.len() > 250);
    assert!(strings(&value["remote"]).into_iter().all(|text| is_digest(text) || is_version(text)));
    // Every record is a count and the positions of the entries that are read again.
    for record in buckets {
        let keys: Vec<&String> = record.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["k", "atMs", "count", "open", "guard"]);
    }
    let open = buckets.iter().map(|record| record["open"].as_array().unwrap().len()).sum::<usize>();
    assert_eq!(open, 2);
    assert_eq!(value.as_object().unwrap().keys().skip(2).collect::<Vec<_>>(), SECTIONS);
}

/// One engine of 1.26.0 with this file: it reads the logs, the transcripts, and the cache folder, and saves.
#[cfg(target_os = "linux")]
const BASELINE_ENGINE: &str = r"
const config = JSON.parse(process.env.ASB_CONFIG), load = (name) => import(new URL(`file://${process.env.ASB_BASELINE}/src/${name}.mjs`));
const codex = await load('codex-data'), claude = await load('claude-data'), remote = await load('claude-remote-data');
const { createReaderPositions } = await load('reader-positions');
const logs = [], positions = createReaderPositions({ file: config.file, key: () => Buffer.from(config.key, 'hex'), log: (line) => logs.push(line) });
await positions.ready();
for (const file of config.logs) await codex.readRolloutSignals(file, { initialBytes: 4096, maxBytes: 4096 });
for (const filePath of config.transcripts) await claude.readClaudeRootSignals({ filePath }, [], { maxBytes: 4096, nowMs: config.nowMs });
const { threads } = await remote.loadClaudeRemoteThreads({ appDir: config.appDir, nowMs: config.remoteNowMs, platform: 'linux' });
await positions.flush();
await remote.shutdownClaudeRemoteParser();
const stats = codex.getCodexCacheStats().rolloutSignals;
process.stdout.write(JSON.stringify([stats.bytesRead + stats.lifecycleBytesRead, claude.getClaudeCacheStats().jsonlSignals.bytesRead, threads.length, logs]));
";

/// The bytes of a positions file, one record in each line. The time of a record is the clock of its reader, and it gives the order of the
/// records, so the times are left out and the lines are sorted.
#[cfg(target_os = "linux")]
fn records_without_clock(text: &str) -> Vec<String> {
    let clock = regex::Regex::new(r#""atMs":[0-9]+"#).unwrap();
    let text = clock.replace_all(text, r#""atMs":0"#).replace("},{\"k\":", "}\n{\"k\":");
    let text = text.replace("\"records\":[{", "\"records\":[\n{").replace("}]}", "}\n]}");
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    lines.sort_unstable();
    lines
}

/// A file of 1.26.0 works in the port, and a file of the port in 1.26.0: each engine reads only the guards, and both write the same bytes. It
/// needs Node.js and `ASB_BASELINE=<baseline folder>`; without this variable it does nothing.
#[cfg(target_os = "linux")]
#[test]
fn a_positions_file_works_in_both_directions_with_the_baseline() {
    if std::env::var_os("ASB_BASELINE").is_none() {
        return;
    }
    let (folder, file) = folder();
    let logs = rollouts(&folder, 6, 100 * 1024);
    let fixture = transcripts(5);
    let title = json!({ "customTitle": "Título 项目 🦀", "sessionId": "s", "cwd": "/work/ñ" });
    fixture.append_records(&transcript(1), &claude::event("custom-title", 0, title));
    fixture.append(&transcript(2), "{\"type\":\"user\"");
    let transcripts: Vec<String> = (0..5).map(|index| fixture.path(&transcript(index))).collect();
    let cache = Cache::new();
    cache.put(cache::LIST, &cache::list(&[remote_row("cse_s1", "s1")], ago(300)), ago(300));
    other_entries(&cache, 0..500);
    let baseline = || {
        let config = json!({
            "file": file, "key": "a1".repeat(32), "logs": logs, "transcripts": transcripts, "nowMs": claude::NOW,
            "appDir": cache.app_dir(), "remoteNowMs": cache::NOW,
        });
        let mut command = std::process::Command::new("node");
        command.args(["--input-type=module", "-e", BASELINE_ENGINE]).env("ASB_CONFIG", config.to_string());
        let output = crate::support::output_of(&mut command).unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        js::parse(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
    };
    let port = || {
        let engine = Engine::start(&file);
        let codex_bytes: u64 = engine.read(&logs).iter().map(|(_, bytes)| bytes).sum();
        let (index, scan) = (asb_core::claude::index::ProjectIndex::default(), FileScan::untrusted());
        for file_path in &transcripts {
            let options = asb_core::claude::transcript::ReadOptions {
                max_bytes: 4096,
                cache_scope: "",
                scan: &scan,
                now_ms: claude::NOW,
                live_started_at_ms: None,
            };
            let entry = asb_core::claude::index::IndexedFile {
                file_path: file_path.clone(),
                stat: asb_core::data_cache::StatSignature::default(),
            };
            engine.claude.local.read_root_signals(&entry, &index, &options);
        }
        let threads = engine.remote(&cache).len();
        engine.positions.flush();
        json!([codex_bytes, engine.claude.local.cache_stats().signal_bytes_read, threads, engine.logs()])
    };
    let runs: [(&str, &dyn Fn() -> Value); 2] = [("1.26.0", &baseline), ("the port", &port)];
    for (name, write_first) in runs {
        drop(fs::remove_file(&file));
        let first = write_first();
        let text = fs::read_to_string(&file).unwrap();
        let mut results = Vec::new();
        for (_, run) in runs {
            write_saved(&file, &text);
            let counts = run();
            assert!(counts[0].as_u64().unwrap() <= 6 * 64 && counts[1].as_u64().unwrap() <= 5 * 64, "{name}: {counts}");
            assert_eq!((&counts[2], &counts[3]), (&json!(1), &json!([])), "{name}");
            results.push((counts, fs::read_to_string(&file).unwrap()));
        }
        assert!(first[0].as_u64().unwrap() > 6 * 64 * 100, "{name}: {first}");
        assert_eq!(results[0].0, results[1].0, "{name}");
        assert_eq!(records_without_clock(&results[0].1), records_without_clock(&results[1].1), "{name}");
        let saved = js::parse(&results[0].1).unwrap();
        let counts = SECTIONS.map(|section| records(&saved, section).len());
        assert!(counts[..4] == [6, 5, 6, 5] && counts[4] > 400, "{name}: {counts:?}");
        println!("{name}: {} bytes, {counts:?}, reads {first}, then {}", text.len(), results[0].0);
    }
}
