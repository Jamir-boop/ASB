//! The saved results of the log reads (`src/reader-positions.mjs`): numbers, booleans, fixed kinds, and IDs, never text or paths.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::rollout::{ActivityEntry, RolloutReader, SignalEntry};
use super::signals::{LIFECYCLE_KINDS, Lifecycle, LimitWindow, Question, QuestionSignals, Questions, RolloutSignals};
use crate::data_cache::{StatSignature, finite_number};
use crate::js;
use crate::positions_api::{PositionRecord, PositionSection, PositionSource};

/// The most bytes of a log that prove that the bytes before a position are the same.
pub(super) const GUARD_BYTES: u64 = 64;

const POSITION_KEYS: [&str; 13] = [
    "k",
    "atMs",
    "dev",
    "ino",
    "size",
    "mtimeMs",
    "ctimeMs",
    "offset",
    "guard",
    "guardBytes",
    "full",
    "lifecycle",
    "questions",
];
const TAIL_POSITION_KEYS: [&str; 14] = [
    "k",
    "atMs",
    "compressed",
    "dev",
    "ino",
    "size",
    "mtimeMs",
    "ctimeMs",
    "guard",
    "guardBytes",
    "initialBytes",
    "maxBytes",
    "lifecycle",
    "tail",
];
const LIFECYCLE_KEYS: [&str; 13] = [
    "agentRunning",
    "agentStartedAtMs",
    "agentActivityAtMs",
    "latestLifecycleAtMs",
    "latestLifecycleKind",
    "latestTaskStartedAtMs",
    "latestTaskEndedAtMs",
    "latestTaskEndKind",
    "limitStopped",
    "limitStoppedAtMs",
    "limitWindowAtMs",
    "limitWindows",
    "limitResetsAtMs",
];
const TAIL_KEYS: [&str; 7] = [
    "awaitingUserInput",
    "latestAgentFinalAtMs",
    "latestBlockingQuestionAtMs",
    "latestEventAtMs",
    "latestUserMessageAtMs",
    "latestUserQuestionAtMs",
    "userQuestionBlocking",
];

/// The section `codex`: the lifecycle checkpoints of the whole-log scans.
pub(super) struct ActivityPositions(pub Arc<RolloutReader>);

/// The section `codexTail`: the signals of a plain log, or of a whole compressed log, that has not changed.
pub(super) struct TailPositions(pub Arc<RolloutReader>);

impl PositionSection for ActivityPositions {
    fn name(&self) -> &'static str {
        "codex"
    }

    /// Raise this when the meaning of a saved field or the reader rules that produced it change; a code edit that keeps both does not raise
    /// it.
    fn version(&self) -> &'static str {
        "codex-1"
    }

    fn records(&self) -> Vec<PositionRecord> {
        self.0.activity_entries().iter().filter_map(|(path, entry)| activity_record(path, entry)).collect()
    }

    fn valid(&self, record: &Value) -> bool {
        valid_activity_record(record)
    }

    fn use_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        self.0.use_activity_positions(source);
    }
}

impl PositionSection for TailPositions {
    fn name(&self) -> &'static str {
        "codexTail"
    }

    /// The rule of `ActivityPositions::version`.
    fn version(&self) -> &'static str {
        "codex-tail-1"
    }

    /// One record for each log, the newest.
    fn records(&self) -> Vec<PositionRecord> {
        let mut newest = indexmap::IndexMap::new();
        for entry in self.0.signal_entries() {
            let Some(saved) = &entry.saved else { continue };
            let is_older = |kept: &Arc<SignalEntry>| kept.saved.as_ref().is_some_and(|kept| kept.at_ms >= saved.at_ms);
            if !newest.get(&entry.rollout_path).is_some_and(is_older) {
                newest.insert(entry.rollout_path.clone(), entry);
            }
        }
        newest.into_values().filter_map(|entry| tail_record(&entry)).collect()
    }

    fn valid(&self, record: &Value) -> bool {
        valid_tail_record(record)
    }

    fn use_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        self.0.use_tail_positions(source);
    }
}

fn object(fields: Value) -> Map<String, Value> {
    match fields {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

fn time(value: Option<f64>) -> Value {
    value.map_or(Value::Null, js::number)
}

fn lifecycle_value(lifecycle: &Lifecycle) -> Value {
    let windows = lifecycle.limit_windows.iter();
    let windows: Vec<Value> =
        windows.map(|window| json!([js::number(window.used_percent), js::number(window.resets_at_ms)])).collect();
    json!({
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
    })
}

fn activity_record(file_path: &str, entry: &ActivityEntry) -> Option<PositionRecord> {
    let saved = entry.saved.as_ref()?;
    let StatSignature { size, mtime_ms, dev, ino, ctime_ms } = entry.signature;
    let questions: Vec<Value> = entry.questions.0.iter().map(|(id, question)| question_value(id, question)).collect();
    let fields = json!({
        "atMs": saved.at_ms,
        "dev": js::number(dev),
        "ino": js::number(ino),
        "size": js::number(size),
        "mtimeMs": js::number(mtime_ms),
        "ctimeMs": js::number(ctime_ms),
        "offset": entry.offset,
        "guard": null,
        "guardBytes": saved.guard.len(),
        "full": entry.full,
        "lifecycle": lifecycle_value(&entry.lifecycle),
        "questions": questions,
    });
    Some(PositionRecord { file_path: file_path.to_owned(), entry: object(fields), guard: saved.guard.clone() })
}

fn question_value(id: &str, question: &Question) -> Value {
    let remaining: Vec<u64> = question.remaining.iter().copied().collect();
    json!([id, u8::from(question.is_async), js::number(question.at_ms), remaining])
}

fn tail_record(entry: &SignalEntry) -> Option<PositionRecord> {
    let saved = entry.saved.as_ref()?;
    let StatSignature { size, mtime_ms, dev, ino, ctime_ms } = entry.signature;
    let RolloutSignals { questions, .. } = &*entry.signals;
    let fields = json!({
        "atMs": saved.at_ms,
        "compressed": entry.is_compressed(),
        "dev": js::number(dev),
        "ino": js::number(ino),
        "size": js::number(size),
        "mtimeMs": js::number(mtime_ms),
        "ctimeMs": js::number(ctime_ms),
        "guard": null,
        "guardBytes": saved.guard.len(),
        "initialBytes": entry.initial_bytes,
        "maxBytes": entry.max_bytes,
        "lifecycle": lifecycle_value(&entry.signals.lifecycle),
        "tail": {
            "awaitingUserInput": questions.awaiting_user_input,
            "latestAgentFinalAtMs": time(entry.signals.latest_agent_final_at_ms),
            "latestBlockingQuestionAtMs": js::number(questions.latest_blocking_question_at_ms),
            "latestEventAtMs": time(entry.signals.latest_event_at_ms),
            "latestUserMessageAtMs": time(entry.signals.latest_user_message_at_ms),
            "latestUserQuestionAtMs": js::number(questions.latest_user_question_at_ms),
            "userQuestionBlocking": questions.user_question_blocking,
        },
    });
    Some(PositionRecord { file_path: entry.rollout_path.clone(), entry: object(fields), guard: saved.guard.clone() })
}

/// The object with exactly these keys.
fn exact<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    value.as_object().filter(|map| map.len() == keys.len() && keys.iter().all(|key| map.contains_key(*key)))
}

/// A whole number from 0.
fn is_count(value: &Value) -> bool {
    value.as_f64().is_some_and(|value| value >= 0.0 && value.fract() == 0.0)
}

fn is_time(value: &Value) -> bool {
    value.is_null() || finite_number(value)
}

fn is_kind(value: &Value) -> bool {
    value.as_str().is_some_and(|kind| LIFECYCLE_KINDS.contains(&kind))
}

/// The guard is the last 64 bytes of the file, or the whole file.
fn is_guard_size(record: &Map<String, Value>) -> bool {
    record["size"].as_f64().is_some_and(|size| record["guardBytes"].as_f64() == Some(size.min(GUARD_BYTES as f64)))
}

/// The 13 lifecycle fields of a checkpoint or of a tail result: numbers, booleans, and fixed kinds.
fn valid_lifecycle(value: &Value) -> bool {
    let Some(life) = exact(value, &LIFECYCLE_KEYS) else { return false };
    let is_window =
        |window: &Value| window.as_array().is_some_and(|pair| pair.len() == 2 && pair.iter().all(finite_number));
    (life["agentRunning"].is_null() || life["agentRunning"].is_boolean())
        && ["agentStartedAtMs", "agentActivityAtMs", "latestLifecycleAtMs"].iter().all(|key| is_time(&life[*key]))
        && ["latestTaskStartedAtMs", "latestTaskEndedAtMs", "limitStoppedAtMs", "limitWindowAtMs", "limitResetsAtMs"]
            .iter()
            .all(|key| finite_number(&life[*key]))
        && is_kind(&life["latestLifecycleKind"])
        && is_kind(&life["latestTaskEndKind"])
        && life["limitStopped"].is_boolean()
        && life["limitWindows"].as_array().is_some_and(|windows| windows.len() <= 2 && windows.iter().all(is_window))
}

/// The checks of one saved record at save and at load. The store checks `k`, `guard`, and `atMs`.
fn valid_activity_record(value: &Value) -> bool {
    let Some(record) = exact(value, &POSITION_KEYS) else { return false };
    let counts = ["dev", "ino", "size", "offset", "guardBytes"].iter().all(|key| is_count(&record[*key]));
    let is_in_file = || record["offset"].as_f64() <= record["size"].as_f64() && is_guard_size(record);
    let has_times = || finite_number(&record["mtimeMs"]) && finite_number(&record["ctimeMs"]);
    let has_questions = || {
        let mut ids = HashSet::new();
        record["questions"]
            .as_array()
            .is_some_and(|questions| questions.iter().all(|question| valid_question(question, &mut ids)))
    };
    counts
        && is_in_file()
        && has_times()
        && record["full"].is_boolean()
        && valid_lifecycle(&record["lifecycle"])
        && has_questions()
}

/// `[<call ID>, <1 for async, else 0>, <time>, [<open indexes>]]`, with a plain ID that no other question has.
fn valid_question<'a>(value: &'a Value, ids: &mut HashSet<&'a str>) -> bool {
    let Some([Value::String(id), is_async, at_ms, Value::Array(remaining)]) = value.as_array().map(Vec::as_slice)
    else {
        return false;
    };
    let is_plain_id = (1..=160).contains(&id.len())
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'));
    is_plain_id
        && matches!(is_async.as_f64(), Some(0.0 | 1.0))
        && finite_number(at_ms)
        && remaining.iter().all(is_count)
        && ids.insert(id)
}

/// The checks of one saved tail result: the lifecycle and the other fields of the signals, with no text. The record is used only for a log with
/// the same file signature, the same tail limits, and the same guard bytes.
fn valid_tail_record(value: &Value) -> bool {
    let Some(record) = exact(value, &TAIL_POSITION_KEYS) else { return false };
    let counts = ["dev", "ino", "size", "guardBytes", "initialBytes", "maxBytes"];
    counts.iter().all(|key| is_count(&record[*key]))
        && record["size"].as_f64() >= Some(1.0)
        && is_guard_size(record)
        && finite_number(&record["mtimeMs"])
        && finite_number(&record["ctimeMs"])
        && record["compressed"].is_boolean()
        && valid_lifecycle(&record["lifecycle"])
        && exact(&record["tail"], &TAIL_KEYS).is_some_and(|tail| {
            ["latestAgentFinalAtMs", "latestUserMessageAtMs", "latestEventAtMs"].iter().all(|key| is_time(&tail[*key]))
                && tail["awaitingUserInput"].is_boolean()
                && tail["userQuestionBlocking"].is_boolean()
                && finite_number(&tail["latestUserQuestionAtMs"])
                && finite_number(&tail["latestBlockingQuestionAtMs"])
        })
}

/// The file state of a valid record.
fn signature_of(record: &Value) -> StatSignature {
    let number = |key: &str| number_in(record, key);
    StatSignature {
        size: number("size"),
        mtime_ms: number("mtimeMs"),
        dev: number("dev"),
        ino: number("ino"),
        ctime_ms: number("ctimeMs"),
    }
}

fn number_in(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or_default()
}

fn lifecycle_of(value: &Value) -> Lifecycle {
    let kind =
        |key: &str| LIFECYCLE_KINDS.into_iter().find(|kind| value[key].as_str() == Some(kind)).unwrap_or_default();
    let windows = value["limitWindows"].as_array().into_iter().flatten();
    Lifecycle {
        agent_running: value["agentRunning"].as_bool(),
        agent_started_at_ms: value["agentStartedAtMs"].as_f64(),
        agent_activity_at_ms: value["agentActivityAtMs"].as_f64(),
        latest_lifecycle_at_ms: value["latestLifecycleAtMs"].as_f64(),
        latest_lifecycle_kind: kind("latestLifecycleKind"),
        latest_task_started_at_ms: number_in(value, "latestTaskStartedAtMs"),
        latest_task_ended_at_ms: number_in(value, "latestTaskEndedAtMs"),
        latest_task_end_kind: kind("latestTaskEndKind"),
        limit_stopped: value["limitStopped"] == true,
        limit_stopped_at_ms: number_in(value, "limitStoppedAtMs"),
        limit_window_at_ms: number_in(value, "limitWindowAtMs"),
        limit_windows: windows
            .map(|window| LimitWindow {
                used_percent: window[0].as_f64().unwrap_or_default(),
                resets_at_ms: window[1].as_f64().unwrap_or_default(),
            })
            .collect(),
        limit_resets_at_ms: number_in(value, "limitResetsAtMs"),
    }
}

/// A valid record of a scan, for the comparison with the log.
pub(super) struct SavedActivity {
    pub signature: StatSignature,
    pub guard_bytes: u64,
    pub guard_digest: String,
    pub offset: i64,
    pub full: bool,
    pub lifecycle: Lifecycle,
    pub questions: Questions,
}

impl SavedActivity {
    pub fn take(source: &dyn PositionSource, rollout_path: &str) -> Option<Self> {
        let record = source.take(rollout_path).filter(valid_activity_record)?;
        let questions = record["questions"].as_array().into_iter().flatten().map(|question| {
            let remaining = question[3].as_array().into_iter().flatten().filter_map(Value::as_f64);
            let question_state = Question {
                is_async: question[1].as_f64() == Some(1.0),
                at_ms: question[2].as_f64().unwrap_or_default(),
                remaining: remaining.map(|index| index as u64).collect(),
            };
            (question[0].as_str().unwrap_or_default().to_owned(), question_state)
        });
        Some(Self {
            signature: signature_of(&record),
            guard_bytes: number_in(&record, "guardBytes") as u64,
            guard_digest: record["guard"].as_str().unwrap_or_default().to_owned(),
            offset: number_in(&record, "offset") as i64,
            full: record["full"] == true,
            lifecycle: lifecycle_of(&record["lifecycle"]),
            questions: Questions(questions.collect()),
        })
    }
}

/// A valid record of the signals of a log.
pub(super) struct SavedTail {
    pub signature: StatSignature,
    pub guard_bytes: u64,
    pub guard_digest: String,
    pub compressed: bool,
    pub initial_bytes: f64,
    pub max_bytes: f64,
    pub signals: RolloutSignals,
}

impl SavedTail {
    pub fn take(source: &dyn PositionSource, rollout_path: &str) -> Option<Self> {
        let record = source.take(rollout_path).filter(valid_tail_record)?;
        let tail = &record["tail"];
        Some(Self {
            signature: signature_of(&record),
            guard_bytes: number_in(&record, "guardBytes") as u64,
            guard_digest: record["guard"].as_str().unwrap_or_default().to_owned(),
            compressed: record["compressed"] == true,
            initial_bytes: number_in(&record, "initialBytes"),
            max_bytes: number_in(&record, "maxBytes"),
            signals: RolloutSignals {
                latest_agent_final_at_ms: tail["latestAgentFinalAtMs"].as_f64(),
                latest_user_message_at_ms: tail["latestUserMessageAtMs"].as_f64(),
                lifecycle: lifecycle_of(&record["lifecycle"]),
                latest_event_at_ms: tail["latestEventAtMs"].as_f64(),
                questions: QuestionSignals {
                    awaiting_user_input: tail["awaitingUserInput"] == true,
                    user_question_blocking: tail["userQuestionBlocking"] == true,
                    latest_user_question_at_ms: number_in(tail, "latestUserQuestionAtMs"),
                    latest_blocking_question_at_ms: number_in(tail, "latestBlockingQuestionAtMs"),
                },
                unreadable: false,
            },
        })
    }
}
