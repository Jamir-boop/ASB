//! What the user did not see yet, and the marks of the user: read, unread, pins, the drawer, Mute, and Discard (`PendingTracker` of
//! `src/switchboard.mjs`).
//!
//! A user action is `load().await`, `mark` (or `set_pinned`, `move_pin`), `save().await`, then `apply` for its row: nobody holds the board during the
//! write. `set_persistent_unread` applies the rows itself, before the save.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use asb_core::agy::screen::AGY_QUIET_REASON;
use asb_core::js;
use asb_core::limits::{RECORD_KEEP_MS, RECORD_TOUCH_MS};
use asb_core::process::error_code;
use asb_core::row::{Row, key};
use asb_core::runtime_text::read_text;
use asb_core::sources::ProviderEntry;
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use crate::HttpError;
use crate::board::Board;
use crate::ordered::OrderedMap;
use crate::state_file::{Writes, rename, replace_state_file, temporary_of};
use crate::status::or;
use crate::tasks::spawn_blocking;
use crate::usage::Clock;

const READ_WARNING: &str = "ASB could not read its Pending state. New completions will still be tracked.";
const SAVE_WARNING: &str = "ASB cannot save Pending state. Check its local state folder.";

/// Why a chat stays unread while Persistent unread is on. The order is the rank: a mark only goes up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Retained {
    #[default]
    None,
    NativeUnread,
    ObservedCompletion,
    ObservedFailure,
}

impl Retained {
    fn name(self) -> &'static str {
        match self {
            Self::None => "",
            Self::NativeUnread => "native-unread",
            Self::ObservedCompletion => "observed-completion",
            Self::ObservedFailure => "observed-failure",
        }
    }

    fn of(value: &Value) -> Self {
        let known = [Self::NativeUnread, Self::ObservedCompletion, Self::ObservedFailure];
        known.into_iter().find(|source| value == source.name()).unwrap_or_default()
    }
}

/// What ASB knows of one row. Times in Unix milliseconds, 0 for none.
#[derive(Clone, Debug, Default)]
struct Record {
    /// A record of the file has another key order than a new one.
    is_loaded: bool,
    seen: f64,
    /// Not 0 while the row works.
    working: f64,
    pending: f64,
    ack: f64,
    manual: bool,
    retained: Retained,
    is_pending_failed: bool,
    question_seen: f64,
    question_ack: f64,
    action_seen: f64,
    action_ack: f64,
    native_at: f64,
    native_ack: f64,
    /// Not 0 after a scan in which the app showed the chat as unread.
    native_seen: f64,
    discard: bool,
    discard_next: bool,
    discarded_at: f64,
    discard_start: f64,
    discard_end: f64,
    discard_native: bool,
    drawer: bool,
    drawer_until: f64,
    drawer_seen: f64,
    drawer_ask: f64,
    muted: bool,
    muted_until: f64,
    muted_at: f64,
    last_seen: f64,
}

/// `Number.isFinite(value) && value >= 0`
fn time_of(value: &Value) -> Option<f64> {
    value.as_f64().filter(|time| *time >= 0.0)
}

/// `Number.isSafeInteger(value) && value > 0`, else 0.
fn end_of(value: &Value) -> f64 {
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    value.as_f64().filter(|time| time.fract() == 0.0 && *time > 0.0 && *time <= MAX_SAFE_INTEGER).unwrap_or_default()
}

impl Record {
    /// `None` for a record that ASB cannot use.
    fn of(value: &Value, now_ms: f64) -> Option<Self> {
        let time = |name: &str| time_of(&value[name]).unwrap_or_default();
        let is_one = |name: &str| value[name].as_f64() == Some(1.0);
        let end = |flag: &str, name: &str| if is_one(flag) { end_of(&value[name]) } else { 0.0 };
        Some(Self {
            is_loaded: true,
            seen: time_of(&value["seen"])?,
            working: time_of(&value["working"])?,
            pending: time_of(&value["pending"])?,
            ack: time_of(&value["ack"])?,
            manual: is_one("manual"),
            retained: Retained::of(&value["retained"]),
            is_pending_failed: value["pendingKind"] == "failed",
            question_seen: time("questionSeen"),
            question_ack: time("questionAck"),
            action_seen: time("actionSeen"),
            action_ack: time("actionAck"),
            native_at: time("nativeAt"),
            native_ack: time("nativeAck"),
            native_seen: time("nativeSeen"),
            discard: is_one("discard"),
            discard_next: is_one("discard") && is_one("discardNext"),
            discarded_at: time("discardedAt"),
            discard_start: time("discardStart"),
            discard_end: time("discardEnd"),
            discard_native: is_one("discardNative"),
            drawer: is_one("drawer"),
            drawer_until: end("drawer", "drawerUntil"),
            drawer_seen: time("drawerSeen"),
            drawer_ask: time("drawerAsk"),
            muted: is_one("muted"),
            muted_until: end("muted", "mutedUntil"),
            muted_at: end("muted", "mutedAt"),
            // A file from an older ASB has no time of sight: its records get the whole time from now.
            last_seen: time_of(&value["lastSeen"]).unwrap_or(now_ms),
        })
    }

    /// The record as pending.json has it: without the fields that hold their default (0 or the empty text), which the loader gives a missing field,
    /// also the loader of ASB 1.10.0. Five are always there: ASB 1.10.0 rejects a record that lacks one of the first four, and `lastSeen` has no default.
    fn to_json(&self) -> Value {
        let number = |name, value: f64| (name, js::number(value), value != 0.0);
        let flag = |name, value: bool| (name, json!(u8::from(value)), value);
        let text = |name, value: &'static str| (name, json!(value), !value.is_empty());
        let always = |name, value: f64| (name, js::number(value), true);
        let start = vec![
            always("seen", self.seen),
            always("working", self.working),
            always("pending", self.pending),
            always("ack", self.ack),
            flag("manual", self.manual),
            text("retained", self.retained.name()),
            text("pendingKind", if self.is_pending_failed { "failed" } else { "" }),
            number("questionSeen", self.question_seen),
            number("questionAck", self.question_ack),
            number("actionSeen", self.action_seen),
            number("actionAck", self.action_ack),
            number("nativeAt", self.native_at),
            number("nativeAck", self.native_ack),
            number("nativeSeen", self.native_seen),
            flag("discard", self.discard),
        ];
        let next = vec![flag("discardNext", self.discard_next)];
        let task = vec![
            number("discardedAt", self.discarded_at),
            number("discardStart", self.discard_start),
            number("discardEnd", self.discard_end),
            flag("discardNative", self.discard_native),
        ];
        let drawer = vec![flag("drawer", self.drawer), number("drawerUntil", self.drawer_until)];
        let drawer_start = vec![number("drawerSeen", self.drawer_seen), number("drawerAsk", self.drawer_ask)];
        let end = vec![
            flag("muted", self.muted),
            number("mutedUntil", self.muted_until),
            number("mutedAt", self.muted_at),
            always("lastSeen", self.last_seen),
        ];
        let fields = if self.is_loaded {
            [start, task, drawer_start, next, drawer, end]
        } else {
            [start, next, task, drawer, drawer_start, end]
        };
        let saved = fields.into_iter().flatten().filter(|(_, _, is_saved)| *is_saved);
        Value::Object(saved.map(|(name, value, _)| (name.to_owned(), value)).collect())
    }

    fn is_mute_active(&self, at_ms: f64) -> bool {
        self.muted && (self.muted_until == 0.0 || at_ms < self.muted_until)
    }

    fn has_ended_drawer(&self, now_ms: f64) -> bool {
        self.drawer_until > 0.0 && self.drawer_until <= now_ms
    }
}

/// A record whose changes mark the state as not saved, so that `save` compares nothing and a scan that changes nothing writes nothing.
struct Change<'a> {
    record: &'a mut Record,
    dirty: &'a mut bool,
}

impl Deref for Change<'_> {
    type Target = Record;

    fn deref(&self) -> &Record {
        self.record
    }
}

impl Change<'_> {
    // No time here is NaN: `JSON.parse` gives none, the group takes only finite numbers, and the board makes it 0.
    fn set<T: PartialEq>(&mut self, field: fn(&mut Record) -> &mut T, value: T) {
        let field = field(self.record);
        if *field != value {
            *field = value;
            *self.dirty = true;
        }
    }

    fn retain(&mut self, source: Retained) {
        if source > self.retained {
            self.set(|record| &mut record.retained, source);
        }
    }

    fn clear_drawer(&mut self) {
        self.set(|record| &mut record.drawer, false);
        self.set(|record| &mut record.drawer_until, 0.0);
    }

    fn acknowledge(&mut self) {
        self.set(|record| &mut record.ack, self.ack.max(self.pending).max(self.seen));
        self.set(|record| &mut record.manual, false);
        self.set(|record| &mut record.retained, Retained::None);
        self.set(|record| &mut record.question_ack, self.question_seen);
        self.set(|record| &mut record.action_ack, self.action_seen);
        self.set(|record| &mut record.native_ack, self.native_at);
        self.clear_drawer();
    }
}

/// `Number(row[key] || 0)`
fn number_of(row: &Row, key: &str) -> f64 {
    or(row.fields.get(key).map_or(0.0, js::number_of), 0.0)
}

/// `row[key]` of a field that the baseline reads as true or false.
fn is_set(row: &Row, key: &str) -> bool {
    row.fields.get(key).is_some_and(js::truthy)
}

fn is_waiting_action(row: &Row) -> bool {
    row.text(key::STATE) == "waiting" && !is_set(row, key::QUESTION_PENDING)
}

/// `row.actionRequired ?? (row.state === 'waiting' && !row.questionPending)`. The builder leaves a `null` for "not known".
fn is_action_required(row: &Row) -> bool {
    let known = row.fields.get(key::ACTION_REQUIRED).filter(|value| !value.is_null());
    known.map_or_else(|| is_waiting_action(row), js::truthy)
}

/// A Claude Code process that ended during a task is an Idle row with a failed result for the attention.
fn is_idle(row: &Row) -> bool {
    row.text(key::STATE) == "idle" || row.flag(key::PROCESS_ENDED)
}

/// The last task of a row. A member row has no root times.
struct Task<'a> {
    at_ms: f64,
    kind: &'a str,
    /// The start and the end of the last root task.
    root: Option<(f64, f64)>,
}

impl<'a> Task<'a> {
    fn of(row: &'a Row, completion: f64) -> Self {
        if let Some(task) = &row.hidden.discard_task {
            return Self { at_ms: task.at_ms, kind: &task.kind, root: Some((task.root_start_ms, task.root_end_ms)) };
        }
        let is_failed = row.text(key::LAST_OUTCOME) == "failed" || is_set(row, key::PROCESS_ENDED);
        let kind = match () {
            () if is_failed => "failed",
            () if completion != 0.0 => "task_complete",
            () => "",
        };
        Self { at_ms: completion, kind, root: None }
    }
}

/// The machine and the row ID of a row of a group member (`m:<16 hex digits>:<row ID>`).
pub(crate) fn member_of(row_id: &str) -> Option<(&str, &str)> {
    let (machine, rest) = row_id.strip_prefix("m:")?.split_at_checked(16)?;
    is_machine_id(machine).then_some((machine, rest.strip_prefix(':')?))
}

/// `/^[a-f0-9]{16}$/`
pub(crate) fn is_machine_id(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'))
}

/// An action of the user on one row. `until_ms` is 0 for no end, and `None` takes the row out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    Read,
    Unread,
    Drawer {
        until_ms: Option<f64>,
    },
    Mute {
        until_ms: Option<f64>,
    },
    /// `is_next` also accepts an Idle row: the arm is then for the next task, and it keeps until a task ends after it.
    Discard {
        is_on: bool,
        is_next: bool,
    },
}

/// A new place of a pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinMove<'a> {
    Up,
    Down,
    /// Before the pin with this row ID.
    Before(&'a str),
    After(&'a str),
}

/// The marks of a row that go to the board sync at its first start.
pub(crate) struct LocalMarks {
    pub(crate) id: String,
    pub(crate) is_unread: bool,
    pub(crate) drawer_until_ms: Option<f64>,
    /// The end and the start.
    pub(crate) mute: Option<(f64, f64)>,
}

struct State {
    records: OrderedMap<String, Record>,
    pinned_order: Vec<String>,
    persistent_unread: bool,
    /// The records, the pin order, or Persistent unread differ from the saved file.
    is_dirty: bool,
    write_count: u64,
    has_read_warning: bool,
    has_save_warning: bool,
}

struct Tracker {
    file: String,
    now: Clock,
    loading: OnceCell<()>,
    state: RefCell<State>,
    writes: Writes,
    /// ASB could not use the file in full: the next write keeps its bytes as `<file>.bad`.
    is_bad: Arc<AtomicBool>,
}

/// A clone is the same tracker.
#[derive(Clone)]
pub struct PendingTracker(Rc<Tracker>);

/// What a load found.
#[derive(Default)]
struct Saved {
    is_bad: bool,
    persistent_unread: Option<bool>,
    records: Vec<(String, Record)>,
    pinned_order: Vec<String>,
}

fn read_saved(file: &str, now_ms: f64) -> Saved {
    let bad = |is_bad| Saved { is_bad, ..Saved::default() };
    let text = match read_text(file) {
        Ok(text) => text,
        Err(error) => return bad(error_code(&error) != "ENOENT"),
    };
    let Ok(mut value) = js::parse(&text) else { return bad(true) };
    let entries: Vec<(String, Value)> = match value.get_mut("records").map(Value::take) {
        Some(records @ Value::Object(_)) if !js::is_object(&records) => return bad(true),
        Some(Value::Object(records)) => records.into_iter().collect(),
        // `Object.entries` of an array.
        Some(Value::Array(records)) => {
            records.into_iter().enumerate().map(|(index, item)| (index.to_string(), item)).collect()
        }
        _ => return bad(true),
    };
    if value["version"].as_f64() != Some(1.0) {
        return bad(true);
    }
    let count = entries.len();
    let good = |(id, record): (String, Value)| Some((id, Record::of(&record, now_ms)?));
    let records: Vec<(String, Record)> = entries.into_iter().filter_map(good).collect();
    let mut known: HashSet<&str> = records.iter().map(|(id, _)| id.as_str()).collect();
    let pins = value["pinnedOrder"].as_array().into_iter().flatten().filter_map(Value::as_str);
    // Only the first place of a pin, and none without a record.
    let pinned_order = pins.filter(|id| known.remove(id)).map(str::to_owned).collect();
    Saved {
        is_bad: records.len() != count,
        persistent_unread: Some(value["persistentUnread"] != Value::Bool(false)),
        records,
        pinned_order,
    }
}

impl State {
    fn change(&mut self, id: &str) -> Option<Change<'_>> {
        Some(Change { record: self.records.get_mut(id)?, dirty: &mut self.is_dirty })
    }

    fn known(&mut self, id: &str) -> Result<Change<'_>, HttpError> {
        self.change(id).ok_or_else(|| HttpError::new(400, "This session is not known to ASB."))
    }

    fn text(&self) -> String {
        // `js::stringify` puts a row ID that is an array index first, as JavaScript does.
        let records = self.records.ordered().into_iter().map(|(id, record)| (id.clone(), record.to_json()));
        js::stringify(&json!({
            "version": 1,
            "records": Value::Object(records.collect::<Map<_, _>>()),
            "pinnedOrder": self.pinned_order,
            "persistentUnread": self.persistent_unread,
        }))
    }

    /// The part of a scan for one row: what is new since the last scan goes into its record.
    fn observe_row(&mut self, row: &Row, now_ms: f64) {
        let today = now_ms - now_ms % RECORD_TOUCH_MS as f64;
        let completion = number_of(row, key::COMPLETION_AT_MS).max(number_of(row, key::FAILED_AT_MS));
        let id = row.text(key::ID);
        if !self.records.contains(id) {
            self.is_dirty = true;
        }
        let new_record = || Record { seen: completion, last_seen: today, ..Record::default() };
        let record = self.records.get_or_insert_with(id.to_owned(), new_record);
        let mut record = Change { record, dirty: &mut self.is_dirty };
        if record.last_seen < today {
            record.set(|record| &mut record.last_seen, today);
        }
        let task = Task::of(row, completion);
        let idle = is_idle(row);
        let working = row.text(key::STATE) == "working";
        let is_archived = is_set(row, key::ARCHIVED);
        let native_unread = row.fields.get(key::NATIVE_UNREAD).and_then(Value::as_bool);
        let has_later_failure = number_of(row, key::FAILED_AT_MS) > number_of(row, key::COMPLETION_AT_MS);
        // A quiet agy turn can still complete. The reason also identifies this case on a member row.
        let is_quiet_agy = row.text(key::PROVIDER) == "antigravity" && row.text(key::REASON) == AGY_QUIET_REASON;
        // A next-task arm is set on an Idle row. Only a task end after the arm ends it, also when a whole task ran between two scans.
        // When the row is Working, it becomes a current-task arm.
        let is_next = record.discard && record.discard_next;
        let has_ended = task.at_ms > record.discard_end;
        let has_new_root = working
            && task
                .root
                .is_some_and(|(start, end)| start > record.discard_start && end > record.discard_start && start > end);
        let is_discard_ended = record.discard
            && if is_next { (idle || working) && has_ended } else { idle || working && (has_ended || has_new_root) };
        // A muted success takes the discarded-success path, so it leaves no new attention. A timed mute counts at the task end, not at the scan.
        let is_muted_success = record.is_mute_active(or(task.at_ms, completion))
            && idle
            && !is_archived
            && completion > record.seen
            && task.kind != "failed"
            && !has_later_failure;
        let is_discarded = is_discard_ended && has_ended && task.kind == "task_complete" || is_muted_success;
        if is_discard_ended {
            record.set(|record| &mut record.discard, false);
            record.set(|record| &mut record.discard_next, false);
        } else if is_next && working {
            record.set(|record| &mut record.discard_next, false);
            record.set(|record| &mut record.discard_start, task.root.map_or(0.0, |(start, _)| start));
        }
        if is_discarded {
            record.set(|record| &mut record.discarded_at, or(task.at_ms, completion));
            record.set(|record| &mut record.discard_native, false);
            if !record.is_pending_failed {
                record.set(|record| &mut record.ack, record.ack.max(record.pending));
            }
            if matches!(record.retained, Retained::NativeUnread | Retained::ObservedCompletion) {
                record.set(|record| &mut record.retained, Retained::None);
            }
        }
        if !is_discarded && record.discarded_at != 0.0 && task.at_ms.max(completion) > record.discarded_at {
            record.set(|record| &mut record.discarded_at, 0.0);
            record.set(|record| &mut record.discard_native, false);
        }
        if is_set(row, key::QUESTION_PENDING) {
            let asked_at = or(row.hidden.question_at_ms, 1.0);
            record.set(|record| &mut record.question_seen, record.question_seen.max(asked_at));
        }
        // The read mark of a required action lasts for one wait: a member row has no wait time, so the mark goes when the wait ends.
        if is_action_required(row) {
            let asked_at = or(row.hidden.action_at_ms, 1.0);
            record.set(|record| &mut record.action_seen, record.action_seen.max(asked_at));
        } else if !row.hidden.offline_member {
            record.set(|record| &mut record.action_seen, 0.0);
            record.set(|record| &mut record.action_ack, 0.0);
            if row.text(key::STATE) != "waiting" && !is_set(row, key::QUESTION_PENDING) {
                record.set(|record| &mut record.drawer_ask, 0.0);
            }
        }
        if native_unread == Some(true) && (record.native_seen == 0.0 || completion > record.seen) {
            record.set(|record| &mut record.native_at, (record.native_at + 1.0).max(now_ms).max(completion));
        }
        if let Some(is_unread) = native_unread {
            record.set(|record| &mut record.native_seen, f64::from(u8::from(is_unread)));
        }
        // shortcut: The first late source-app manual Unread cannot be distinguished from completion unread, use a per-task read signal when one exists.
        if native_unread == Some(true)
            && record.discarded_at > 0.0
            && !record.discard_native
            && row.text(key::LAST_OUTCOME) != "failed"
            && !is_set(row, key::FAILED_AT_MS)
            && task.kind != "failed"
            && (task.at_ms == record.discarded_at || completion == record.discarded_at)
        {
            record.set(|record| &mut record.native_ack, record.native_at);
            record.set(|record| &mut record.discard_native, true);
            if record.retained == Retained::NativeUnread {
                record.set(|record| &mut record.retained, Retained::None);
            }
        }
        if is_archived {
            record.set(|record| &mut record.working, 0.0);
        } else if working {
            record.set(|record| &mut record.working, 1.0);
        } else if idle {
            if (record.working != 0.0 || is_discard_ended) && !is_discarded && completion > record.seen {
                record.set(|record| &mut record.pending, completion);
                let is_failed = is_set(row, key::PROCESS_ENDED) || has_later_failure;
                record.set(|record| &mut record.is_pending_failed, is_failed);
                if record.retained == Retained::ObservedFailure && !is_failed {
                    record.set(|record| &mut record.retained, Retained::ObservedCompletion);
                }
            }
            record.set(|record| &mut record.working, 0.0);
            if native_unread == Some(false) && !self.persistent_unread {
                record.set(|record| &mut record.ack, record.ack.max(record.pending));
            }
        } else if row.text(key::STATE) != "waiting" && !row.hidden.offline_member && !is_quiet_agy {
            record.set(|record| &mut record.working, 0.0);
        }
        let ended_at = if is_discarded { task.at_ms } else { 0.0 };
        record.set(|record| &mut record.seen, record.seen.max(completion).max(ended_at));
        // A result that the user discarded is not new attention for a drawer card.
        if is_discarded {
            record.set(|record| &mut record.drawer_seen, record.seen);
        }
    }

    /// Drops the record of a row that ASB did not see for 30 days, unless it has a pin, a mark (unread, an unacknowledged result, question or native
    /// unread, or an armed Discard), the drawer, or an active Mute. Also drops the records of the rows of a machine that is not in `members` (it left the
    /// group), with their pins, but not the record of a row that is in this scan.
    fn prune(&mut self, now_ms: f64, members: Option<&HashSet<String>>, rows: &[Row]) {
        let present: HashSet<&str> = rows.iter().map(|row| row.text(key::ID)).collect();
        let count = self.records.len();
        let Self { records, pinned_order, is_dirty, .. } = self;
        let pinned: HashSet<&str> = pinned_order.iter().map(String::as_str).collect();
        records.retain(|id, record| {
            // A row can be absent when its timer ends.
            if record.has_ended_drawer(now_ms) {
                Change { record, dirty: is_dirty }.clear_drawer();
            }
            let has_left = members
                .zip(member_of(id))
                .is_some_and(|(members, (machine, _))| !members.contains(machine) && !present.contains(id.as_str()));
            let is_kept = pinned.contains(id.as_str())
                || record.manual
                || record.drawer
                || record.is_mute_active(now_ms)
                || record.discard
                || record.retained != Retained::None
                || record.pending > record.ack
                || record.question_seen > record.question_ack
                || record.action_seen > record.action_ack
                || record.native_at > record.native_ack;
            !(has_left || now_ms - record.last_seen > RECORD_KEEP_MS as f64 && !is_kept)
        });
        // A pin always has a record, so only a dropped record can leave a pin without one.
        if records.len() != count {
            pinned_order.retain(|id| records.contains(id));
            *is_dirty = true;
        }
    }

    /// Gives the row the fields of its marks.
    fn apply(&mut self, row: &mut Row, now_ms: f64) {
        let action_required = is_action_required(row);
        if row.fields.get(key::ACTION_REQUIRED).is_none_or(Value::is_null) {
            row.set(key::ACTION_REQUIRED, action_required);
        }
        let id = row.text(key::ID);
        let pin_index = self.pinned_order.iter().position(|pin| pin == id);
        let has_persistent_unread = self.persistent_unread;
        let is_known = self.records.contains(id);
        // A row with no record has no marks: the empty one is never changed below.
        let (mut none, mut not_saved) = (Record::default(), false);
        let mut record = match self.records.get_mut(id) {
            Some(record) => Change { record, dirty: &mut self.is_dirty },
            None => Change { record: &mut none, dirty: &mut not_saved },
        };
        let state = row.text(key::STATE);
        let idle = is_idle(row);
        let working = state == "working";
        let native_unread = row.fields.get(key::NATIVE_UNREAD);
        let discard_result = record.discard && (working || state == "idle" && record.discard_next);
        let mut manual_unread = record.manual;
        // Every open question asks for attention, a wrap-up ask of a Working row too (with or without `blocked`).
        let mut question = is_set(row, key::QUESTION_PENDING) && record.question_seen > record.question_ack;
        let mut action = action_required && (!is_known || record.action_seen > record.action_ack);
        let mut native = native_unread == Some(&Value::Bool(true)) && record.native_at > record.native_ack;
        let has_result = !is_set(row, key::ARCHIVED) && idle && record.pending > record.ack;
        let observed = has_result && native_unread == Some(&Value::Null);
        let mut failed = observed && record.is_pending_failed;
        let mut completed = observed && !failed;
        if has_persistent_unread {
            record.retain(match () {
                () if has_result && record.is_pending_failed => Retained::ObservedFailure,
                () if has_result => Retained::ObservedCompletion,
                () if native => Retained::NativeUnread,
                () => Retained::None,
            });
        }
        let mut retained = record.retained;
        // A chat that works, or asks a new question or for a new permission, leaves the drawer. A chat that waits for the answer it waited
        // for when it went in keeps its place, and an unknown read state for a time keeps its place.
        let has_new_ask =
            question && record.question_seen > record.drawer_ask || action && record.action_seen > record.drawer_ask;
        let needs_drawer = record.manual
            || record.retained != Retained::None
            || record.pending > record.ack
            || row.hidden.offline_member
            || state == "waiting"
            || question
            || action
            || native_unread != Some(&Value::Bool(false)) && record.native_at > record.native_ack;
        if record.drawer
            && (record.has_ended_drawer(now_ms)
                || record.seen > record.drawer_seen
                || working
                || has_new_ask
                || !needs_drawer)
        {
            record.clear_drawer();
        }
        let drawer = record.drawer;
        let drawer_until = if drawer { record.drawer_until } else { 0.0 };
        // Clear the result bits in both notification baselines until the timer ends.
        if drawer_until != 0.0 {
            (native, failed, completed) = (false, false, false);
        }
        // A drawer chat looks read here: its open question or permission request is not Pending.
        if drawer {
            (question, action) = (false, false);
        }
        let muted = record.is_mute_active(now_ms);
        let (muted_until, muted_at) = if muted { (record.muted_until, record.muted_at) } else { (0.0, 0.0) };
        // A muted row asks for nothing until the mute ends, except a question or a permission request that the session makes after
        // the start of the mute. Its stored marks stay, so what still applies then comes back.
        if muted {
            question = question && record.question_seen > record.muted_at;
            action = action && record.action_seen > record.muted_at;
            (manual_unread, native, failed, completed) = (false, false, false, false);
            retained = Retained::None;
        }
        let is_retained = retained != Retained::None;
        // A Working row shows only question attention. Stored marks stay and show again after Working ends.
        let unread = !working && !drawer && (manual_unread || native || completed || failed || is_retained);
        let source = match () {
            () if action => "user-action",
            () if question => "user-question",
            () if working => "",
            () if manual_unread => "manual-unread",
            () if is_retained => retained.name(),
            () if native => "native-unread",
            () if failed => "observed-failure",
            () if completed => "observed-completion",
            () => "",
        };
        let has_bad_outcome = matches!(row.text(key::LAST_OUTCOME), "failed" | "limit");
        let alert = unread && (source == "observed-failure" || source == "native-unread" && has_bad_outcome);
        row.set(key::DISCARD_RESULT, discard_result);
        row.set(key::PIN_INDEX, pin_index.map_or(json!(-1), |index| json!(index)));
        row.set(key::PINNED, pin_index.is_some());
        row.set(key::MANUAL_UNREAD, manual_unread);
        row.set(key::QUESTION_ATTENTION, question);
        row.set(key::ACTION_ATTENTION, action);
        row.set(key::NATIVE_ATTENTION, native);
        row.set(key::FAILED_ATTENTION, failed);
        row.set(key::COMPLETION_ATTENTION, completed);
        row.set(key::RETAINED_UNREAD, is_retained);
        row.set(key::RETAINED_UNREAD_SOURCE, retained.name());
        row.set(key::DRAWER, drawer);
        row.set_ms(key::DRAWER_UNTIL_MS, drawer_until);
        row.set(key::MUTED, muted);
        row.set_ms(key::MUTED_UNTIL_MS, muted_until);
        row.set_ms(key::MUTED_AT_MS, muted_at);
        row.set(key::UNREAD, unread);
        row.set(key::PENDING, unread || question || action);
        row.set(key::PENDING_SOURCE, source);
        row.set(key::ALERT, alert);
    }

    fn mark(&mut self, row: &Row, mark: Mark, now_ms: f64) -> Result<(), HttpError> {
        let id = row.text(key::ID);
        match mark {
            Mark::Read => {
                if let Some(mut record) = self.change(id) {
                    record.acknowledge();
                }
            }
            Mark::Unread => {
                if let Some(mut record) = self.change(id) {
                    record.set(|record| &mut record.manual, true);
                    record.clear_drawer();
                }
            }
            Mark::Drawer { until_ms } => return self.mark_drawer(row, until_ms),
            Mark::Mute { until_ms } => {
                let mut record = self.known(id)?;
                record.set(|record| &mut record.muted, until_ms.is_some());
                record.set(|record| &mut record.muted_until, until_ms.unwrap_or_default());
                record.set(|record| &mut record.muted_at, if until_ms.is_some() { now_ms } else { 0.0 });
            }
            Mark::Discard { is_on, is_next } => return self.mark_discard(row, is_on, is_next),
        }
        Ok(())
    }

    fn mark_drawer(&mut self, row: &Row, until_ms: Option<f64>) -> Result<(), HttpError> {
        let state = row.text(key::STATE);
        let is_asking =
            state == "waiting" || is_set(row, key::QUESTION_ATTENTION) || is_set(row, key::ACTION_ATTENTION);
        let mut record = self.known(row.text(key::ID))?;
        let Some(until_ms) = until_ms else {
            if !record.drawer {
                return Err(HttpError::new(400, "This session is not in the drawer."));
            }
            record.clear_drawer();
            return Ok(());
        };
        if state == "working" || !record.drawer && !row.flag(key::UNREAD) && !is_asking {
            return Err(HttpError::new(400, "The drawer takes only unread or waiting sessions."));
        }
        record.set(|record| &mut record.drawer, true);
        record.set(|record| &mut record.drawer_until, until_ms);
        record.set(|record| &mut record.drawer_seen, record.seen);
        // The question or permission request open now stays in the drawer; a later one brings the chat out.
        let ask = if is_asking { record.question_seen.max(record.action_seen) } else { 0.0 };
        record.set(|record| &mut record.drawer_ask, ask);
        Ok(())
    }

    fn mark_discard(&mut self, row: &Row, is_on: bool, is_next: bool) -> Result<(), HttpError> {
        let state = row.text(key::STATE);
        if is_on && state != "working" && !(is_next && state == "idle") {
            return Err(if is_next {
                HttpError::new(400, "Mark next result read requires a Working or Idle task.").exposed()
            } else {
                HttpError::new(400, "Mark read when done requires a Working task.")
            });
        }
        let mut record = self.known(row.text(key::ID))?;
        record.set(|record| &mut record.discard, is_on);
        record.set(|record| &mut record.discard_next, is_on && state == "idle");
        if is_on {
            let task = row.hidden.discard_task.as_ref();
            record.set(|record| &mut record.discard_start, task.map_or(0.0, |task| task.root_start_ms));
            record.set(|record| &mut record.discard_end, task.map_or(0.0, |task| task.at_ms));
        }
        Ok(())
    }

    fn move_pin(&mut self, id: &str, place: PinMove) -> Result<(), HttpError> {
        let place_of = |order: &[String], id: &str| order.iter().position(|pin| pin == id);
        let mut order = self.pinned_order.clone();
        let index = place_of(&order, id).ok_or_else(|| HttpError::new(400, "Only ASB pins can be reordered."))?;
        match place {
            PinMove::Up if index > 0 => order.swap(index, index - 1),
            PinMove::Down if index + 1 < order.len() => order.swap(index, index + 1),
            PinMove::Up | PinMove::Down => {}
            PinMove::Before(target_id) | PinMove::After(target_id) => {
                let moved = order.remove(index);
                let target =
                    place_of(&order, target_id).ok_or_else(|| HttpError::new(400, "Drop on another ASB pin."))?;
                order.insert(target + usize::from(matches!(place, PinMove::After(_))), moved);
            }
        }
        if order != self.pinned_order {
            self.pinned_order = order;
            self.is_dirty = true;
        }
        Ok(())
    }
}

impl PendingTracker {
    /// `file` is `pending.json` in the state folder, or empty for a state that is only in memory.
    pub fn new(file: impl Into<String>, now: Clock) -> Self {
        let state = State {
            records: OrderedMap::default(),
            pinned_order: Vec::new(),
            persistent_unread: true,
            is_dirty: false,
            write_count: 0,
            has_read_warning: false,
            has_save_warning: false,
        };
        Self(Rc::new(Tracker {
            file: file.into(),
            now,
            loading: OnceCell::new(),
            state: RefCell::new(state),
            writes: Writes::default(),
            is_bad: Arc::default(),
        }))
    }

    pub fn file(&self) -> &str {
        &self.0.file
    }

    pub(crate) fn now(&self) -> f64 {
        (self.0.now)() as f64
    }

    /// One read for all callers: a caller during the read waits for it (board sync imports the records right after a load).
    pub async fn load(&self) {
        self.0.loading.get_or_init(|| self.read()).await;
    }

    async fn read(&self) {
        if self.0.file.is_empty() {
            return;
        }
        let (file, now_ms) = (self.0.file.clone(), self.now());
        let saved = spawn_blocking(move || read_saved(&file, now_ms)).await;
        let saved = saved.unwrap_or_else(|_| Saved { is_bad: true, ..Saved::default() });
        let mut state = self.0.state.borrow_mut();
        for (id, record) in saved.records {
            state.records.get_or_insert_with(id, || record);
        }
        state.pinned_order = saved.pinned_order;
        state.persistent_unread = saved.persistent_unread.unwrap_or(true);
        state.has_read_warning = saved.is_bad;
        self.0.is_bad.store(saved.is_bad, Ordering::Relaxed);
    }

    /// Writes the state when it changed. A write that fails is tried again at the next save, and the board shows a warning until then.
    pub async fn save(&self) {
        let file = self.0.file.clone();
        let text = {
            let mut state = self.0.state.borrow_mut();
            if file.is_empty() || !state.is_dirty {
                return;
            }
            state.is_dirty = false;
            state.text()
        };
        let is_bad = self.0.is_bad.clone();
        let write = move || {
            replace_state_file(&file, &temporary_of(&file), text.as_bytes(), || {
                // Keep the bytes of a state file that ASB could not use in full.
                if is_bad.load(Ordering::Relaxed) {
                    keep_bad_file(&file)?;
                }
                is_bad.store(false, Ordering::Relaxed);
                Ok(())
            })
        };
        let tracker = self.0.clone();
        let done = move |result: io::Result<()>| {
            let mut state = tracker.state.borrow_mut();
            state.has_save_warning = result.is_err();
            match result {
                Ok(()) => state.write_count += 1,
                Err(_) => state.is_dirty = true,
            }
        };
        self.0.writes.run(write, done).await;
    }

    /// The text that the next save writes.
    pub fn saved_text(&self) -> String {
        self.0.state.borrow().text()
    }

    /// The number of finished writes, for tests.
    pub fn write_count(&self) -> u64 {
        self.0.state.borrow().write_count
    }

    pub fn warning(&self) -> Option<&'static str> {
        let state = self.0.state.borrow();
        match (state.has_save_warning, state.has_read_warning) {
            (true, _) => Some(SAVE_WARNING),
            (_, true) => Some(READ_WARNING),
            _ => None,
        }
    }

    pub fn pinned_order(&self) -> Vec<String> {
        self.0.state.borrow().pinned_order.clone()
    }

    pub fn has_persistent_unread(&self) -> bool {
        self.0.state.borrow().persistent_unread
    }

    /// One scan: what is new in the rows, their marks, and the save. `members` has the machine IDs of the active group members; `None` while the group is
    /// not known.
    pub async fn observe(&self, board: &mut Board, members: Option<&HashSet<String>>) {
        self.load().await;
        self.observe_rows(board, members);
        self.save().await;
        board.pinned_order = Some(self.pinned_order());
        board.persistent_unread = Some(self.has_persistent_unread());
        if let Some(message) = self.warning() {
            board.providers.push(ProviderEntry {
                id: "asb-state".to_owned(),
                label: "ASB".to_owned(),
                status: "warning",
                provider: None,
                color: None,
                message: message.to_owned(),
            });
        }
    }

    fn observe_rows(&self, board: &mut Board, members: Option<&HashSet<String>>) {
        let now_ms = or(board.generated_at_ms, self.now());
        let mut state = self.0.state.borrow_mut();
        let mut next_end = f64::INFINITY;
        for row in &mut board.threads {
            state.observe_row(row, now_ms);
            state.apply(row, now_ms);
            // Rebuild when the first mute or drawer timer ends.
            for end in [row.ms(key::MUTED_UNTIL_MS), row.ms(key::DRAWER_UNTIL_MS)] {
                if end > now_ms {
                    next_end = next_end.min(end);
                }
            }
        }
        if next_end < or(board.hidden.next_status_check_at_ms, f64::INFINITY) {
            board.hidden.next_status_check_at_ms = next_end;
        }
        state.prune(now_ms, members, &board.threads);
    }

    /// Gives a row the fields of its marks. It can also change a mark that ends (the drawer) or starts to stay (Persistent unread): the next save writes
    /// that.
    pub fn apply(&self, row: &mut Row, now_ms: f64) {
        self.0.state.borrow_mut().apply(row, now_ms);
    }

    /// Needs `load` before it, and `save` and `apply` after it. `now_ms` is the start of a mute.
    pub fn mark(&self, row: &Row, mark: Mark, now_ms: f64) -> Result<(), HttpError> {
        self.0.state.borrow_mut().mark(row, mark, now_ms)
    }

    /// Needs `load` before it and `save` after it, but no `apply`.
    pub fn set_persistent_unread(&self, is_on: bool, board: &mut Board) {
        let mut state = self.0.state.borrow_mut();
        if state.persistent_unread != is_on {
            state.persistent_unread = is_on;
            state.is_dirty = true;
        }
        for row in &mut board.threads {
            if is_on && let Some(mut record) = state.change(row.text(key::ID)) {
                record.retain(match () {
                    () if is_set(row, key::FAILED_ATTENTION) => Retained::ObservedFailure,
                    () if is_set(row, key::COMPLETION_ATTENTION) => Retained::ObservedCompletion,
                    () if is_set(row, key::NATIVE_ATTENTION) => Retained::NativeUnread,
                    () => Retained::None,
                });
            }
            state.apply(row, self.now());
        }
        board.persistent_unread = Some(is_on);
    }

    /// Needs `load` before it, and `save` after it. The reply of the route is `pinned_order` after the save.
    pub fn set_pinned(&self, row_id: &str, is_pinned: bool) -> Result<(), HttpError> {
        let mut state = self.0.state.borrow_mut();
        state.known(row_id)?;
        if state.pinned_order.iter().any(|id| id == row_id) == is_pinned {
            return Ok(());
        }
        if is_pinned {
            state.pinned_order.push(row_id.to_owned());
        } else {
            state.pinned_order.retain(|id| id != row_id);
        }
        state.is_dirty = true;
        Ok(())
    }

    /// Needs `load` before it, and `save` after it. A move at the end of the list changes nothing.
    pub fn move_pin(&self, row_id: &str, place: PinMove) -> Result<(), HttpError> {
        self.0.state.borrow_mut().move_pin(row_id, place)
    }

    pub(crate) fn has_record(&self, row_id: &str) -> bool {
        self.0.state.borrow().records.contains(row_id)
    }

    pub(crate) fn is_in_drawer(&self, row_id: &str) -> bool {
        self.0.state.borrow().records.get(row_id).is_some_and(|record| record.drawer)
    }

    /// The time of the last thing that asked for attention.
    pub(crate) fn attention_at_ms(&self, row_id: &str) -> f64 {
        let state = self.0.state.borrow();
        let Some(record) = state.records.get(row_id) else { return 0.0 };
        let later = [record.pending, record.question_seen, record.action_seen, record.native_at];
        later.into_iter().fold(record.seen, f64::max)
    }

    pub(crate) fn local_marks(&self) -> Vec<LocalMarks> {
        let marks = |(id, record): (&String, &Record)| LocalMarks {
            id: id.clone(),
            is_unread: record.manual,
            drawer_until_ms: record.drawer.then_some(record.drawer_until),
            mute: record.muted.then_some((record.muted_until, record.muted_at)),
        };
        self.0.state.borrow().records.ordered().into_iter().map(marks).collect()
    }
}

fn keep_bad_file(file: &str) -> io::Result<()> {
    match rename(file, format!("{file}.bad")) {
        Err(error) if error_code(&error) != "ENOENT" => Err(error),
        _ => Ok(()),
    }
}
