//! The marks of the board, the board sync, the store of phone requests, and the sounds (part 2B). All data is made up, the clocks are made up, and each test
//! has its own temporary folder.

use std::cell::RefCell;
use std::fs;
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use asb_core::claude::desktop::{ClaudeReader, DesktopLoad};
use asb_core::codex::signals::{RolloutSignals, parse_rollout_signals};
use asb_core::js::{self, Lossless};
use asb_core::reader::{FileScan, ReaderSource};
use asb_core::row::{DiscardTask, Row, key};
use asb_core::thread::{Thread, Threads};
use asb_engine::HttpError;
use asb_engine::board::{Board, BuildOptions, RowState, build_switchboard_dashboard};
use asb_engine::pending::{Mark, PendingTracker, PinMove};
use asb_engine::sounds::{Sound, SoundBaseline, sound_events};
use asb_engine::usage::Clock;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::part_rows::thread;

mod board_sync;
mod claude_data;
mod claude_questions;
mod drawer;
mod oracle;
mod pending_tracker;
mod pipeline;
mod process_ended;
mod sounds;
mod switchboard;
mod switchboard_discard;

pub(crate) const ID: &str = "123e4567-e89b-12d3-a456-426614174000";
/// 2026-10-07T14:00:00Z
const NOW: i64 = 1_791_381_600_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const A: &str = "aaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccc";

/// Runs a test with made-up tokio time: a sleep takes no real time.
fn run<T>(test: impl Future<Output = T>) -> T {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    let runtime = builder.enable_all().start_paused(true).build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

async fn sleep_ms(ms: i64) {
    tokio::time::sleep(Duration::from_millis(ms.try_into().unwrap())).await;
}

/// Lets the other tasks go on until they wait.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// A clock that a test sets.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn at(ms: i64) -> Self {
        Self(Arc::new(AtomicI64::new(ms)))
    }

    fn now(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }

    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::Relaxed);
    }

    fn clock(&self) -> Clock {
        self.with_skew(0)
    }

    fn with_skew(&self, skew: i64) -> Clock {
        let clock = self.clone();
        Arc::new(move || clock.now() + skew)
    }
}

/// `folder/part` as a text path.
fn at(folder: &TempDir, part: &str) -> String {
    folder.path().join(part).to_str().unwrap().to_owned()
}

fn temp() -> TempDir {
    tempfile::tempdir().unwrap()
}

fn parse(file: &str) -> Value {
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
}

/// `base` with the fields of `extra`.
fn with(base: &Value, extra: &Value) -> Value {
    let mut base = base.clone();
    base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    base
}

/// A row from its JSON fields. A field with `@` stands for a Symbol: `@question`, `@action`, `@offline`, and
/// `@task` with `[atMs, kind, rootStart, rootEnd]`.
fn row(fields: &Value) -> Row {
    let mut row = Row::default();
    for (name, value) in fields.as_object().unwrap() {
        let ms = || value.as_f64().unwrap();
        match name.as_str() {
            "@question" => row.hidden.question_at_ms = ms(),
            "@action" => row.hidden.action_at_ms = ms(),
            "@offline" => row.hidden.offline_member = value == true,
            "@task" => {
                let ms = |index: usize| value[index].as_f64().unwrap();
                let kind = value[1].as_str().unwrap().to_owned();
                row.hidden.discard_task =
                    Some(DiscardTask { at_ms: ms(0), kind, root_start_ms: ms(2), root_end_ms: ms(3) });
            }
            _ => row.set(name, value.clone()),
        }
    }
    row
}

fn rows(fields: &[Value]) -> Vec<Row> {
    fields.iter().map(row).collect()
}

/// `{ generatedAtMs, providers: [], threads }`
fn board_of(generated_at_ms: i64, fields: &[Value]) -> Board {
    Board { generated_at_ms: generated_at_ms as f64, threads: rows(fields), ..Board::default() }
}

/// `buildSwitchboardDashboard(threads, [], now)`
fn built(threads: &[Value], now_ms: i64) -> Board {
    built_of(&threads.iter().map(|fields| Arc::new(thread(fields))).collect(), now_ms)
}

fn built_of(threads: &Threads, now_ms: i64) -> Board {
    let machine = asb_core::activity::messages::Machine { machine_id: String::new(), name: "Made-up".to_owned() };
    let options = BuildOptions {
        now_ms: now_ms as f64,
        machine: &machine,
        has_open_code_programs: false,
        rune_scheme: None,
        next_step: &|_| None,
    };
    build_switchboard_dashboard(threads, vec![], &options, &mut RowState::default())
}

/// The sounds of a row that was not there before: `soundBits(row)`.
fn sounds_of(row: &Row) -> Vec<Sound> {
    sound_events(Some(&SoundBaseline::new()), [row]).into_iter().map(|event| event.sound).collect()
}

pub(crate) fn iso(at_ms: i64) -> String {
    js::to_iso_string(at_ms as f64).unwrap()
}

pub(crate) fn jsonl(records: &[Value]) -> String {
    records.iter().map(|record| format!("{}\n", js::stringify(record))).collect()
}

/// `{ id, provider: 'codex', nativeUnread: null, ...signals, lifecycleRunning: signals.agentRunning }` of these rollout records
pub(crate) fn codex(records: &[Value]) -> Value {
    let RolloutSignals { lifecycle, questions, latest_user_message_at_ms, latest_agent_final_at_ms, .. } =
        parse_rollout_signals(&jsonl(records)).unwrap();
    json!({
        "id": ID, "provider": "codex", "nativeUnread": null,
        "lifecycleRunning": lifecycle.agent_running,
        "agentStartedAtMs": lifecycle.agent_started_at_ms,
        "agentActivityAtMs": lifecycle.agent_activity_at_ms,
        "latestLifecycleAtMs": lifecycle.latest_lifecycle_at_ms,
        "latestLifecycleKind": lifecycle.latest_lifecycle_kind,
        "latestTaskStartedAtMs": lifecycle.latest_task_started_at_ms,
        "latestTaskEndedAtMs": lifecycle.latest_task_ended_at_ms,
        "latestTaskEndKind": lifecycle.latest_task_end_kind,
        "latestUserMessageAtMs": latest_user_message_at_ms,
        "latestAgentFinalAtMs": latest_agent_final_at_ms,
        "awaitingUserInput": questions.awaiting_user_input,
        "userQuestionBlocking": questions.user_question_blocking,
        "latestUserQuestionAtMs": questions.latest_user_question_at_ms,
        "latestBlockingQuestionAtMs": questions.latest_blocking_question_at_ms,
    })
}

/// A record of a Codex rollout, `offset` ms after `NOW`.
pub(crate) fn codex_event(kind: &str, offset: i64) -> Value {
    json!({ "timestamp": iso(NOW + offset), "payload": { "type": kind } })
}

pub(crate) fn codex_question(name: &str, call_id: &str) -> Value {
    let arguments = json!({ "questions": [{ "title": "PRIVATE QUESTION BODY" }] }).to_string();
    let payload = json!({ "type": "function_call", "name": name, "call_id": call_id, "arguments": arguments });
    json!({ "timestamp": iso(NOW), "type": "response_item", "payload": payload })
}

/// The folders of a made-up Claude app with one session, and its reader.
struct ClaudeHome {
    folder: TempDir,
    source: ReaderSource,
    reader: ClaudeReader,
    session: &'static str,
}

impl ClaudeHome {
    fn new(session: &'static str) -> Self {
        let folder = temp();
        let source = ReaderSource {
            data_dir: at(&folder, "app"),
            projects_dir: at(&folder, "projects"),
            cache_scope: folder.path().to_str().unwrap().to_owned(),
            ..ReaderSource::default()
        };
        let home = Self { folder, source, reader: ClaudeReader::default(), session };
        fs::create_dir_all(home.folder.path().join("app/claude-code-sessions")).unwrap();
        fs::create_dir_all(home.folder.path().join(format!("projects/project/{session}/subagents"))).unwrap();
        let metadata = json!({ "sessionId": format!("local_{session}"), "cliSessionId": session });
        fs::write(at(&home.folder, &format!("app/claude-code-sessions/local_{session}.json")), metadata.to_string())
            .unwrap();
        home
    }

    fn append(&self, part: &str, records: &[Value]) {
        let file = self.folder.path().join("projects/project").join(part);
        let is_new = !file.exists();
        fs::File::options()
            .create(true)
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(jsonl(records).as_bytes())
            .unwrap();
        if is_new && cfg!(unix) {
            // Two changes in one tick of the file clock keep the time of the folder, and the reader then sees no new file.
            let folder = file.parent().unwrap().to_str().unwrap();
            asb_core::safe_file::set_file_time(folder, NOW + 1000).unwrap();
        }
    }

    fn append_root(&self, records: &[Value]) {
        self.append(&format!("{}.jsonl", self.session), records);
    }

    fn append_child(&self, agent_id: &str, records: &[Value]) {
        self.append(&format!("{}/subagents/agent-{agent_id}.jsonl", self.session), records);
    }

    /// One scan of the reader, the board, and the tracker.
    async fn scan(&self, marks: &Marks, now_ms: i64) -> (Arc<Thread>, Row) {
        let scan = FileScan::default();
        let loaded = self.reader.load_desktop_code_threads(&DesktopLoad::new(&self.source, &scan, now_ms as f64));
        let threads = loaded.unwrap().threads;
        let mut board = marks.scan_board(built_of(&threads, now_ms)).await;
        (threads[0].clone(), board.threads.remove(0))
    }
}

/// The fields of a row by their JSON names. A field that the row does not have is the text `absent`.
fn fields(row: &Row, names: &[&str]) -> Value {
    names.iter().map(|name| row.fields.get(*name).cloned().unwrap_or_else(|| "absent".into())).collect()
}

/// `[row.drawer, row.unread, row.pending]`
fn view(row: &Row) -> Value {
    fields(row, &["drawer", "unread", "pending"])
}

fn find<'a>(board: &'a Board, id: &str) -> &'a Row {
    board.threads.iter().find(|row| row.text(key::ID) == id).unwrap_or_else(|| panic!("no row {id}"))
}

fn pins_of(board: &Board) -> Vec<&str> {
    board.pinned_order.iter().flatten().map(String::as_str).collect()
}

fn state_warning(board: &Board) -> Option<&str> {
    board.providers.iter().find(|provider| provider.id == "asb-state").map(|provider| provider.message.as_str())
}

/// The end time of a mark that is on, or `None` for off. 0 is no end.
const OFF: Option<i64> = None;
const ALWAYS: Option<i64> = Some(0);

fn ms(until: Option<i64>) -> Option<f64> {
    until.map(|until| until as f64)
}

/// A tracker with the methods of the baseline: each one loads, changes, saves, and applies.
#[derive(Clone)]
struct Marks {
    tracker: PendingTracker,
    clock: TestClock,
}

impl std::ops::Deref for Marks {
    type Target = PendingTracker;

    fn deref(&self) -> &PendingTracker {
        &self.tracker
    }
}

impl Marks {
    fn at(file: &str) -> Self {
        let clock = TestClock::at(NOW);
        Self { tracker: PendingTracker::new(file, clock.clock()), clock }
    }

    /// `new PendingTracker(false)`
    fn memory() -> Self {
        Self::at("")
    }

    async fn scan_board(&self, mut board: Board) -> Board {
        self.tracker.observe(&mut board, None).await;
        board
    }

    /// One scan of one row with the ID `ID`.
    async fn scan(&self, state: &str, extra: Value) -> Row {
        self.scan_at(0, state, extra).await
    }

    async fn scan_at(&self, at_ms: i64, state: &str, extra: Value) -> Row {
        let base = json!({ "id": ID, "state": state, "nativeUnread": null, "completionAtMs": 0 });
        self.scan_board(board_of(at_ms, &[with(&base, &extra)])).await.threads.remove(0)
    }

    async fn mark(&self, row: &mut Row, mark: Mark, at_ms: i64, apply_at_ms: i64) -> Result<(), HttpError> {
        self.tracker.load().await;
        self.tracker.mark(row, mark, at_ms as f64)?;
        self.tracker.save().await;
        self.tracker.apply(row, apply_at_ms as f64);
        Ok(())
    }

    /// `setMuted(row, enabled, until, at)`
    async fn mute(&self, row: &mut Row, until: Option<i64>, at_ms: i64) {
        self.mark(row, Mark::Mute { until_ms: ms(until) }, at_ms, self.clock.now()).await.unwrap();
    }

    /// `setDrawer(row, enabled, until, at)`
    async fn drawer(&self, row: &mut Row, until: Option<i64>) -> Result<(), HttpError> {
        self.drawer_at(row, until, self.clock.now()).await
    }

    async fn drawer_at(&self, row: &mut Row, until: Option<i64>, at_ms: i64) -> Result<(), HttpError> {
        self.mark(row, Mark::Drawer { until_ms: ms(until) }, at_ms, at_ms).await
    }

    /// `setDiscard(row, enabled, next)`
    async fn discard(&self, row: &mut Row, is_on: bool, is_next: bool) -> Result<(), HttpError> {
        let now = self.clock.now();
        self.mark(row, Mark::Discard { is_on, is_next }, now, now).await
    }

    async fn mark_id(&self, id: &str, mark: Mark) {
        self.mark(&mut row(&json!({ "id": id })), mark, 0, 0).await.unwrap();
    }

    /// `acknowledge(id)`
    async fn read(&self, id: &str) {
        self.mark_id(id, Mark::Read).await;
    }

    /// `markUnread(id)`
    async fn unread(&self, id: &str) {
        self.mark_id(id, Mark::Unread).await;
    }

    async fn persistent(&self, is_on: bool, board: &mut Board) {
        self.tracker.load().await;
        self.tracker.set_persistent_unread(is_on, board);
        self.tracker.save().await;
    }

    async fn persistent_only(&self, is_on: bool) {
        self.persistent(is_on, &mut Board::default()).await;
    }

    async fn pin(&self, id: &str, is_pinned: bool) -> Result<Vec<String>, HttpError> {
        self.tracker.load().await;
        self.tracker.set_pinned(id, is_pinned)?;
        self.tracker.save().await;
        Ok(self.tracker.pinned_order())
    }

    async fn move_pin(&self, id: &str, place: PinMove<'_>) -> Result<Vec<String>, HttpError> {
        self.tracker.load().await;
        self.tracker.move_pin(id, place)?;
        self.tracker.save().await;
        Ok(self.tracker.pinned_order())
    }

    fn state(&self) -> Value {
        js::parse(&self.tracker.saved_text()).unwrap()
    }

    /// The IDs of the records, sorted.
    fn ids(&self) -> Vec<String> {
        sorted_ids(&self.state())
    }

    /// The fields of a record. One that holds its default is not in the saved text: it is 0.
    fn record_of(&self, id: &str, names: &[&str]) -> Value {
        record_fields(&self.state(), id, names)
    }

    fn record(&self, names: &[&str]) -> Value {
        self.record_of(ID, names)
    }
}

fn record_fields(state: &Value, id: &str, names: &[&str]) -> Value {
    let record = state["records"].get(id).unwrap_or_else(|| panic!("no record {id}"));
    names.iter().map(|name| record.get(*name).cloned().unwrap_or(json!(0))).collect()
}

fn sorted_ids(state: &Value) -> Vec<String> {
    let mut ids: Vec<String> = state["records"].as_object().unwrap().keys().cloned().collect();
    ids.sort();
    ids
}

fn saved_ids(file: &str) -> Vec<String> {
    sorted_ids(&parse(file))
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

/// `[message, statusCode, expose]` of a refused action.
fn refusal<T: std::fmt::Debug>(result: Result<T, HttpError>) -> (String, u16, bool) {
    let error = result.unwrap_err();
    (error.message, error.status_code, error.expose)
}

/// Lines that a made-up part wrote.
#[derive(Clone, Default)]
struct Lines(Rc<RefCell<Vec<String>>>);

impl Lines {
    fn push(&self, line: impl Into<String>) {
        self.0.borrow_mut().push(line.into());
    }

    fn take(&self) -> Vec<String> {
        self.0.take()
    }
}

/// `JSON.parse(text)` that keeps each lone surrogate.
fn lossless(text: &str) -> Lossless {
    js::parse_lossless(text).unwrap()
}
