//! Shared parts of the Codex tests: made-up logs, state databases, and saved positions in memory.

use std::collections::HashMap;
use std::fs::{self, File, FileTimes};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use asb_core::codex::rollout::{RolloutOptions, RolloutReader};
use asb_core::codex::rows::{CodexReader, DashboardOptions};
use asb_core::codex::signals::{RolloutSignals, parse_rollout_signals};
use asb_core::js;
use asb_core::positions_api::{PositionRecord, PositionSection, PositionSource};
use asb_core::reader::{FileScan, Loaded, WatchState};
use asb_core::thread::Thread;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::support::at;

/// The `threads` table of Codex 0.17x, as the baseline tests make it.
pub const THREADS_SCHEMA: &str = "create table threads (
    id text primary key, rollout_path text, created_at integer, updated_at integer,
    created_at_ms integer, updated_at_ms integer, source text, model_provider text,
    cwd text, title text, sandbox_policy text, approval_mode text, tokens_used integer,
    archived integer, git_sha text, git_branch text, git_origin_url text, cli_version text,
    first_user_message text, agent_nickname text, agent_role text, memory_mode text,
    model text, reasoning_effort text, name text, is_pinned integer, thread_source text,
    originator text, agent_path text, creator_account_id text, creator_user_id text
  );";

pub fn uuid(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

pub fn ms(time: &str) -> i64 {
    js::date_parse(time).unwrap()
}

pub fn iso(at_ms: i64) -> String {
    js::to_iso_string(at_ms as f64).unwrap()
}

/// A log entry in the form of Codex.
pub fn event(at_ms: i64, payload: Value) -> String {
    json!({ "timestamp": iso(at_ms), "type": "event_msg", "payload": payload }).to_string()
}

/// The lines, each with a line feed.
pub fn jsonl(lines: &[impl AsRef<str>]) -> String {
    lines.iter().map(|line| format!("{}\n", line.as_ref())).collect()
}

pub fn append(file: &str, content: impl AsRef<[u8]>) {
    File::options().append(true).open(file).unwrap().write_all(content.as_ref()).unwrap();
}

pub fn set_file_time(file: impl AsRef<Path>, at_ms: i64) {
    let time = UNIX_EPOCH + Duration::from_millis(at_ms.try_into().unwrap());
    let file = File::options().write(true).open(file).unwrap();
    file.set_times(FileTimes::new().set_accessed(time).set_modified(time)).unwrap();
}

pub fn file_size(file: &str) -> u64 {
    fs::metadata(file).unwrap().len()
}

pub fn parse(text: &str) -> RolloutSignals {
    parse_rollout_signals(text).unwrap()
}

/// `readRolloutSignals(path, { initialBytes, maxBytes })`
pub fn read(reader: &RolloutReader, path: &str, initial_bytes: u64, max_bytes: u64) -> RolloutSignals {
    let options = RolloutOptions { initial_bytes, max_bytes, ..RolloutOptions::default() };
    RolloutSignals::clone(&reader.read(path, &options, &FileScan::untrusted()))
}

/// A scan that trusts a watch on this folder.
pub fn trusted(folder: &str) -> FileScan {
    let state = WatchState { directories: vec![folder.to_owned()], ..WatchState::default() };
    FileScan::trusted(state, asb_core::platform::Platform::CURRENT)
}

/// A Codex home with `state_5.sqlite`.
pub fn codex_home(sql: &str) -> (TempDir, Connection) {
    let folder = TempDir::new().unwrap();
    let database = Connection::open(at(&folder, "state_5.sqlite")).unwrap();
    database.execute_batch(sql).unwrap();
    (folder, database)
}

pub fn options(folder: &TempDir) -> DashboardOptions {
    DashboardOptions::new(folder.path().to_str().unwrap(), &at(folder, "state_5.sqlite"))
}

pub fn load(reader: &CodexReader, options: &DashboardOptions, now_ms: i64) -> Loaded {
    reader.load_dashboard(options, &FileScan::untrusted(), now_ms).unwrap()
}

pub fn thread<'a>(loaded: &'a Loaded, id: &str) -> &'a Thread {
    loaded.threads.iter().find(|thread| thread.id == id).unwrap()
}

/// The signals as the JSON of the baseline, with its key order.
pub fn signals_value(signals: &RolloutSignals) -> Value {
    let time = |value: Option<f64>| value.map_or(Value::Null, js::number);
    let RolloutSignals { lifecycle, questions, .. } = signals;
    let windows = lifecycle.limit_windows.iter();
    let windows: Vec<Value> =
        windows.map(|window| json!([js::number(window.used_percent), js::number(window.resets_at_ms)])).collect();
    json!({
        "latestAgentFinalAtMs": time(signals.latest_agent_final_at_ms),
        "latestUserMessageAtMs": time(signals.latest_user_message_at_ms),
        "agentRunning": lifecycle.agent_running,
        "agentStartedAtMs": time(lifecycle.agent_started_at_ms),
        "agentActivityAtMs": time(lifecycle.agent_activity_at_ms),
        "latestLifecycleAtMs": time(lifecycle.latest_lifecycle_at_ms),
        "latestLifecycleKind": lifecycle.latest_lifecycle_kind,
        "latestTaskStartedAtMs": js::number(lifecycle.latest_task_started_at_ms),
        "latestTaskEndedAtMs": js::number(lifecycle.latest_task_ended_at_ms),
        "latestTaskEndKind": lifecycle.latest_task_end_kind,
        "limitStopped": lifecycle.limit_stopped,
        "limitStoppedAtMs": js::number(lifecycle.limit_stopped_at_ms),
        "limitWindowAtMs": js::number(lifecycle.limit_window_at_ms),
        "limitWindows": windows,
        "limitResetsAtMs": js::number(lifecycle.limit_resets_at_ms),
        "latestEventAtMs": time(signals.latest_event_at_ms),
        "awaitingUserInput": questions.awaiting_user_input,
        "userQuestionBlocking": questions.user_question_blocking,
        "latestUserQuestionAtMs": js::number(questions.latest_user_question_at_ms),
        "latestBlockingQuestionAtMs": js::number(questions.latest_blocking_question_at_ms),
    })
}

pub fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The records of one section as the positions file gives them to a new reader, without the file.
pub struct MemoryPositions {
    records: Mutex<HashMap<String, Value>>,
    is_valid: Box<dyn Fn(&Value) -> bool + Send + Sync>,
}

/// A record with `k` and the digest of its guard. The key of this memory is the path, so `k` has only its form.
pub fn saved_record(record: &PositionRecord) -> Value {
    let mut entry = record.entry.clone();
    entry.insert("guard".into(), digest(&record.guard).into());
    entry.shift_insert(0, "k".into(), "0".repeat(32).into());
    Value::Object(entry)
}

/// What the positions file has after a save of this reader: the valid records of the sections `codex` and `codexTail`.
pub fn save(reader: &Arc<RolloutReader>) -> [HashMap<String, Value>; 2] {
    reader.position_sections().map(|section| {
        let records = section.records().into_iter().map(|record| (record.file_path.clone(), saved_record(&record)));
        records.filter(|(_, record)| section.valid(record)).collect()
    })
}

/// A new engine with these records.
pub fn restart(saved: [HashMap<String, Value>; 2]) -> Arc<RolloutReader> {
    let reader = Arc::new(RolloutReader::default());
    use_positions(&reader, saved);
    reader
}

pub fn use_positions(reader: &Arc<RolloutReader>, saved: [HashMap<String, Value>; 2]) {
    for (section, records) in reader.position_sections().into_iter().zip(saved) {
        let check = section.clone();
        let is_valid = Box::new(move |record: &Value| check.valid(record));
        section.use_positions(Some(Arc::new(MemoryPositions { records: Mutex::new(records), is_valid })));
    }
}

impl PositionSource for MemoryPositions {
    fn take(&self, file_path: &str) -> Option<Value> {
        self.records.lock().unwrap().remove(file_path).filter(|record| (self.is_valid)(record))
    }

    fn digest(&self, bytes: &[u8]) -> String {
        digest(bytes)
    }
}

/// The same as `Vec<PositionRecord>` of each section, for the checks of the records themselves.
pub fn sections(reader: &Arc<RolloutReader>) -> [Arc<dyn PositionSection>; 2] {
    reader.position_sections()
}
