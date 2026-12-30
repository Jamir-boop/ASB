//! Board sync: pins, read marks, mutes, and the drawer are the same on every machine of the group. Last writer wins for each
//! field group of a card (pin, drawer, mute, read) and for the pin order, by the action time and then the origin machine ID.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use asb_core::js;
use asb_core::limits::BOARD_SYNC_MAX_ENTRIES;
use asb_core::local_http::exact_keys;
use asb_core::row::{Row, key};
use asb_core::runtime_text::read_text;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use tokio::task::{JoinHandle, spawn_local};

use crate::HttpError;
use crate::board::Board;
use crate::load::join_all;
use crate::ordered::OrderedMap;
use crate::pending::{Mark, PendingTracker, PinMove, is_machine_id, member_of};
use crate::state_file::{Writes, replace_state_file, temporary_of};
use crate::status::or;
use crate::tasks::spawn_blocking;
use crate::usage::{Clock, LocalFuture};

pub const BOARD_SYNC_FILE: &str = "board-sync.json";
pub const BOARD_SYNC_OFF: &str = "board-sync-off";
const KEEP_MS: f64 = 30.0 * 86_400_000.0;
/// A2: an action time from a peer is never later than this much after the receiver's clock (clamped, not dropped).
const FUTURE_MS: f64 = 5.0 * 60_000.0;
/// The waiting item of the pin order.
const PIN_ORDER: &str = "pinOrder";
/// The local fields of a stored value: when this machine stored it, and the sender's time of a clamped value.
const STORED_AT_MS: &str = "storedAtMs";
const RAW_AT_MS: &str = "rawAtMs";

/// The marks of a card that change together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Pin,
    Drawer,
    Mute,
    Read,
}

impl Group {
    const ALL: [Self; 4] = [Self::Pin, Self::Drawer, Self::Mute, Self::Read];

    fn name(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::Drawer => "drawer",
            Self::Mute => "mute",
            Self::Read => "read",
        }
    }

    fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.name() == name)
    }

    fn is_valid(self, value: &Value) -> bool {
        let state = &value["value"];
        match self {
            Self::Pin => exact_keys(value, &["value", "atMs", "origin"], &[]) && state.is_boolean(),
            Self::Drawer => {
                exact_keys(value, &["value", "untilMs", "atMs", "origin"], &[])
                    && state.is_boolean()
                    && is_time(&value["untilMs"])
            }
            Self::Mute => {
                exact_keys(value, &["value", "untilMs", "mutedAtMs", "atMs", "origin"], &[])
                    && state.is_boolean()
                    && is_time(&value["untilMs"])
                    && is_time(&value["mutedAtMs"])
            }
            Self::Read => {
                exact_keys(value, &["value", "atMs", "origin"], &[]) && (state == "read" || state == "unread")
            }
        }
    }
}

/// A user action that goes to the other machines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SyncMark {
    Pin { is_pinned: bool },
    Drawer { is_in: bool, until_ms: f64 },
    Mute { is_on: bool, until_ms: f64, muted_at_ms: f64 },
    Read { is_unread: bool },
}

impl SyncMark {
    fn group(self) -> Group {
        match self {
            Self::Pin { .. } => Group::Pin,
            Self::Drawer { .. } => Group::Drawer,
            Self::Mute { .. } => Group::Mute,
            Self::Read { .. } => Group::Read,
        }
    }

    /// `{ ...mark, atMs, origin, storedAtMs }`
    fn stored(self, at_ms: f64, origin: &str, stored_at_ms: f64) -> SyncValue {
        let state = match self {
            Self::Pin { is_pinned } => json!({ "value": is_pinned }),
            Self::Drawer { is_in, until_ms } => json!({ "value": is_in, "untilMs": js::number(until_ms) }),
            Self::Mute { is_on, until_ms, muted_at_ms } => {
                json!({ "value": is_on, "untilMs": js::number(until_ms), "mutedAtMs": js::number(muted_at_ms) })
            }
            Self::Read { is_unread } => json!({ "value": if is_unread { "unread" } else { "read" } }),
        };
        SyncValue(state).stamped(at_ms, origin, stored_at_ms)
    }
}

/// `Number.isSafeInteger(value) && value >= 0`
fn is_time(value: &Value) -> bool {
    value.as_u64().is_some_and(|time| time <= 9_007_199_254_740_991)
}

/// The time and the origin of a value.
fn has_source(value: &Value) -> bool {
    // `HEX16.test` takes the text of any value. A number of 16 digits passes, but it is the ID of no machine.
    is_time(&value["atMs"]) && is_machine_id(&js::string_of(&value["origin"]))
}

fn is_valid_pin_order(value: &Value) -> bool {
    let Some(keys) = value["value"].as_array() else { return false };
    let known: HashSet<&str> = keys.iter().filter_map(Value::as_str).collect();
    exact_keys(value, &["value", "atMs", "origin"], &[])
        && has_source(value)
        && keys.len() <= BOARD_SYNC_MAX_ENTRIES
        && known.len() == keys.len()
        && known.into_iter().all(|key| parse_key(key).is_some())
}

/// A value that this machine stored, or one from another machine: the JSON object with its keys in the order of the machine that made it.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncValue(pub Value);

impl SyncValue {
    fn ms(&self, name: &str) -> f64 {
        self.0[name].as_f64().unwrap_or_default()
    }

    fn at_ms(&self) -> f64 {
        self.ms("atMs")
    }

    /// Empty for an origin that is no text.
    fn origin(&self) -> &str {
        self.0["origin"].as_str().unwrap_or_default()
    }

    /// `this.origin > other.origin`. A damaged file can hold an origin that is no text (`has_source`): JavaScript compares a number as a number, and a list
    /// by its text.
    fn has_larger_origin(&self, other: &Self) -> bool {
        let [own, other] = [self, other].map(|value| &value.0["origin"]);
        if own.is_number() || other.is_number() {
            js::number_of(own) > js::number_of(other)
        } else {
            js::string_of(own) > js::string_of(other)
        }
    }

    /// The mark is there: pinned, in the drawer, muted, or unread.
    fn is_on(&self) -> bool {
        self.0["value"] == true || self.0["value"] == "unread"
    }

    /// The keys of a pin order.
    fn keys(&self) -> Vec<String> {
        self.0["value"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
    }

    /// A pin order of this machine.
    fn of_keys(keys: Vec<String>, at_ms: f64, origin: &str, stored_at_ms: f64) -> Self {
        Self(json!({ "value": keys })).stamped(at_ms, origin, stored_at_ms)
    }

    fn stamped(mut self, at_ms: f64, origin: &str, stored_at_ms: f64) -> Self {
        self.0["atMs"] = js::number(at_ms);
        self.0["origin"] = origin.into();
        self.with_time(STORED_AT_MS, stored_at_ms)
    }

    /// `{ ...value, [name]: ms }`
    fn with_time(mut self, name: &str, ms: f64) -> Self {
        self.0[name] = js::number(ms);
        self
    }

    /// The value for the other machines, without the local fields.
    fn wire(&self) -> Value {
        let mut value = self.0.clone();
        if let Some(fields) = value.as_object_mut() {
            fields.shift_remove(STORED_AT_MS);
            fields.shift_remove(RAW_AT_MS);
        }
        value
    }

    /// The value of the file, when it is good.
    fn stored(value: &Value, is_valid: impl Fn(&Value) -> bool) -> Option<Self> {
        let value = Self(value.clone());
        let is_good =
            is_valid(&value.wire()) && is_time(&value.0[STORED_AT_MS]) && value.0.get(RAW_AT_MS).is_none_or(is_time);
        is_good.then_some(value)
    }
}

/// `<machine ID>:<session ID>`: the session ID is a row ID of the owning machine (the export rule, at most 512 characters), never one of its member
/// rows (`m:`).
fn parse_key(key: &str) -> Option<(&str, &str)> {
    let (machine, session) = key.split_once(':')?;
    let is_good = is_machine_id(machine)
        && !session.starts_with("m:")
        && (1..=512).contains(&js::utf16_len(session))
        && !session.contains(|char: char| char.is_ascii_control());
    is_good.then_some((machine, session))
}

/// The canonical key of a row: a local row `X` of machine M is `M:X`, a member row `m:A:X` is `A:X`.
pub fn board_key(row_id: &str, self_id: &str) -> Option<String> {
    let key = match member_of(row_id) {
        Some((machine, session)) if !session.is_empty() => format!("{machine}:{session}"),
        _ => format!("{self_id}:{row_id}"),
    };
    (is_machine_id(self_id) && parse_key(&key).is_some()).then_some(key)
}

/// `None` also for a key with U+FFFD: it can be half an emoji of another ID.
pub fn board_row_id(key: &str, self_id: &str) -> Option<String> {
    let (machine, session) = parse_key(key).filter(|(_, session)| !session.contains('\u{fffd}'))?;
    Some(if machine == self_id { session.to_owned() } else { format!("m:{machine}:{session}") })
}

/// A1: at atMs 0 (the state of a machine at its first sync) the on value wins, so the first sync is a union of the machines.
pub fn wins(incoming: &SyncValue, current: Option<&SyncValue>) -> bool {
    let Some(current) = current else { return true };
    if incoming.at_ms() != current.at_ms() {
        return incoming.at_ms() > current.at_ms();
    }
    if incoming.at_ms() == 0.0 && incoming.is_on() != current.is_on() {
        return incoming.is_on();
    }
    incoming.has_larger_origin(current)
}

/// The values of one card, in the order in which they came.
type Values = Vec<(Group, SyncValue)>;

fn value_of(values: &Values, group: Group) -> Option<&SyncValue> {
    values.iter().find(|(name, _)| *name == group).map(|(_, value)| value)
}

fn set_value(values: &mut Values, group: Group, value: SyncValue) {
    match values.iter_mut().find(|(name, _)| *name == group) {
        Some((_, old)) => *old = value,
        None => values.push((group, value)),
    }
}

/// The JSON of the cards. `value_json` gives the one of each value.
fn cards_json<'a>(
    cards: impl IntoIterator<Item = (&'a String, &'a Values)>,
    value_json: impl Fn(&SyncValue) -> Value,
) -> Value {
    let card =
        |values: &Values| values.iter().map(|(group, value)| (group.name(), value_json(value))).collect::<Value>();
    cards.into_iter().map(|(key, values)| (key.as_str(), card(values))).collect()
}

/// A push body, or a pull reply.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardBody {
    entries: Vec<(String, Values)>,
    pin_order: Option<SyncValue>,
    /// The clock of the sender; 0 in a push body.
    now_ms: f64,
}

impl BoardBody {
    /// `{ api, entries, pinOrder? }`, or a pull reply (with `nowMs`), checked strictly: an unknown field refuses it all.
    pub fn of(value: &Value, is_pull: bool) -> Option<Self> {
        let names: &[&str] = if is_pull { &["api", "entries", "nowMs"] } else { &["api", "entries"] };
        let pin_order = value.get(PIN_ORDER);
        if !exact_keys(value, names, &[PIN_ORDER])
            || value["api"] != 1
            || (is_pull && !is_time(&value["nowMs"]))
            || pin_order.is_some_and(|value| !is_valid_pin_order(value))
        {
            return None;
        }
        let cards = value["entries"].as_object().filter(|cards| cards.len() <= BOARD_SYNC_MAX_ENTRIES)?;
        let entries = cards.iter().map(|(key, card)| {
            parse_key(key)?;
            let value = |(name, value): (&String, &Value)| {
                let group = Group::of(name)?;
                (group.is_valid(value) && has_source(value)).then(|| (group, SyncValue(value.clone())))
            };
            let values: Values = card.as_object()?.iter().map(value).collect::<Option<_>>()?;
            (!values.is_empty()).then(|| (key.clone(), values))
        });
        Some(Self {
            entries: entries.collect::<Option<_>>()?,
            pin_order: pin_order.cloned().map(SyncValue),
            now_ms: value["nowMs"].as_f64().unwrap_or_default(),
        })
    }

    fn origins(&self) -> impl Iterator<Item = &str> {
        let values = self.entries.iter().flat_map(|(_, values)| values).map(|(_, value)| value);
        values.chain(&self.pin_order).map(SyncValue::origin)
    }
}

/// A request to another machine of the group.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberCall {
    /// `None` is a GET, else the body of a POST.
    pub body: Option<Value>,
    pub timeout_ms: u64,
    /// `None`: the usual limit of a reply.
    pub max_bytes: Option<usize>,
}

/// A reply, of another machine or to one.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardReply {
    pub status: u16,
    pub body: Value,
}

impl BoardReply {
    fn error(status: u16, error: &str) -> Self {
        Self { status, body: json!({ "error": error }) }
    }
}

/// What the board sync needs of the machine group.
pub trait SyncGroup {
    /// The ID of this machine; empty when it is in no group.
    fn self_id(&self) -> String;
    /// The IDs of the active members, with this machine. Empty while the group is not known.
    fn member_ids(&self) -> HashSet<String>;
    fn is_board_sync_on(&self) -> bool;
    fn online_members(&self) -> Vec<String>;
    /// `None` when there is no reply.
    fn fetch_member(&self, machine_id: &str, path: &str, call: MemberCall) -> LocalFuture<Option<BoardReply>>;
}

pub struct BoardSyncOptions {
    /// Empty for a state that is only in memory.
    pub file: String,
    /// The tracker of the board.
    pub tracker: PendingTracker,
    pub group: Rc<dyn SyncGroup>,
    pub now: Clock,
    /// Another machine changed something: the board needs a scan.
    pub on_change: Box<dyn Fn()>,
    /// `program::log_error`, apart from tests.
    pub log: Box<dyn Fn(&str)>,
}

#[derive(Default)]
struct Store {
    entries: OrderedMap<String, Values>,
    pin_order: Option<SyncValue>,
    /// What waits for its row: `<key>\n<group>`, or `pinOrder`. The file can also have other texts.
    waiting: OrderedMap<String, ()>,
    is_dirty: bool,
    imported_for: String,
    /// The reply time of each member's last pull, in that member's clock: the next pull asks only for what it stored later.
    since: HashMap<String, f64>,
}

fn waiting_item(key: &str, group: Group) -> String {
    format!("{key}\n{}", group.name())
}

/// `const [key, name] = item.split('\n')`
fn split_item(item: &str) -> (&str, Option<Group>) {
    let mut parts = item.split('\n');
    (parts.next().unwrap_or_default(), parts.next().and_then(Group::of))
}

impl Store {
    fn read(file: &str) -> Self {
        let mut store = Self::default();
        let value = read_text(file).ok().and_then(|text| js::parse(&text).ok()).unwrap_or_default();
        let Some(cards) = value["entries"].as_object().filter(|_| value["version"] == 1) else { return store };
        for (key, card) in cards {
            let is_valid = |group: Group| move |value: &Value| group.is_valid(value) && has_source(value);
            let stored = |group: Group| Some((group, SyncValue::stored(card.get(group.name())?, is_valid(group))?));
            let values: Values = Group::ALL.into_iter().filter_map(stored).collect();
            if parse_key(key).is_some() && !values.is_empty() {
                store.entries.get_or_insert_with(key.clone(), || values);
            }
        }
        store.pin_order = value.get(PIN_ORDER).and_then(|value| SyncValue::stored(value, is_valid_pin_order));
        for item in value["waiting"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            store.wait_for(item.to_owned());
        }
        store
    }

    fn wait_for(&mut self, item: String) {
        self.waiting.get_or_insert_with(item, || ());
    }

    fn set(&mut self, key: &str, group: Group, value: SyncValue) {
        set_value(self.entries.get_or_insert_with(key.to_owned(), Vec::new), group, value);
    }

    fn get(&self, key: &str, group: Group) -> Option<&SyncValue> {
        value_of(self.entries.get(key)?, group)
    }

    /// Keeps the entries of the last 30 days (by the time this machine stored them), and only those of current members.
    fn drop_old(&mut self, members: &HashSet<String>, now_ms: f64) {
        // An unknown member list (before the group loads) drops nothing.
        let is_kept = |value: &SyncValue| {
            value.ms(STORED_AT_MS) >= now_ms - KEEP_MS && (members.is_empty() || members.contains(value.origin()))
        };
        let mut dropped = Vec::new();
        self.entries.retain(|key, values| {
            values.retain(|(group, value)| {
                let is_kept = is_kept(value);
                if !is_kept {
                    dropped.push(waiting_item(key, *group));
                }
                is_kept
            });
            !values.is_empty()
        });
        if self.pin_order.as_ref().is_some_and(|value| !is_kept(value)) {
            self.pin_order = None;
            dropped.push(PIN_ORDER.into());
        }
        self.is_dirty |= !dropped.is_empty();
        for item in dropped {
            self.waiting.remove(&item);
        }
    }

    fn text(&self) -> String {
        let waiting: Vec<&String> = self.waiting.ordered().into_iter().map(|(item, ())| item).collect();
        let entries = cards_json(self.entries.ordered(), |value| value.0.clone());
        let mut json = json!({ "version": 1, "entries": entries, "waiting": waiting });
        if let Some(value) = &self.pin_order {
            json[PIN_ORDER] = value.0.clone();
        }
        js::stringify(&json)
    }

    /// A1: the pins and marks that this machine has, as entries at atMs 0, only where no entry exists. The pin order keeps the local
    /// order first, then the keys of an atMs-0 order from the other machines.
    fn import(&mut self, tracker: &PendingTracker, self_id: &str, now_ms: f64) {
        let pinned_order = tracker.pinned_order();
        let pins = pinned_order.iter().map(|id| (id.clone(), SyncMark::Pin { is_pinned: true }));
        let is_ended = |until_ms: f64| until_ms > 0.0 && until_ms <= now_ms;
        let marks = tracker.local_marks().into_iter().flat_map(|marks| {
            let drawer = marks.drawer_until_ms.filter(|until_ms| !is_ended(*until_ms));
            let mute = marks.mute.filter(|(until_ms, _)| !is_ended(*until_ms));
            let marks_of_row = [
                drawer.map(|until_ms| SyncMark::Drawer { is_in: true, until_ms }),
                mute.map(|(until_ms, muted_at_ms)| SyncMark::Mute { is_on: true, until_ms, muted_at_ms }),
                marks.is_unread.then_some(SyncMark::Read { is_unread: true }),
            ];
            marks_of_row.into_iter().flatten().map(move |mark| (marks.id.clone(), mark))
        });
        for (row_id, mark) in pins.chain(marks) {
            let Some(key) = board_key(&row_id, self_id) else { continue };
            if self.get(&key, mark.group()).is_none() {
                self.set(&key, mark.group(), mark.stored(0.0, self_id, now_ms));
                self.is_dirty = true;
            }
        }
        let old = self.pin_order.as_ref().map(SyncValue::keys);
        if self.pin_order.as_ref().is_some_and(|value| value.at_ms() > 0.0) {
            return;
        }
        let own = pinned_order.iter().filter_map(|id| board_key(id, self_id));
        let mut known = HashSet::new();
        let keys = own.chain(old.iter().flatten().cloned()).filter(|key| known.insert(key.clone()));
        let keys: Vec<String> = keys.take(BOARD_SYNC_MAX_ENTRIES).collect();
        if old.as_ref() != Some(&keys) {
            self.pin_order = Some(SyncValue::of_keys(keys, 0.0, self_id, now_ms));
            self.is_dirty = true;
        }
    }

    /// Stores each entry that wins over the local one and marks it to apply at the next scan. Only entries of current members count.
    fn merge(&mut self, body: &BoardBody, members: &HashSet<String>, now_ms: f64) -> bool {
        let mut has_changed = false;
        for (key, values) in &body.entries {
            for (group, raw) in values {
                let current = self.get(key, *group);
                if !members.contains(raw.origin()) || is_same(raw, current) {
                    continue;
                }
                let incoming = clamped(raw, now_ms);
                if wins(&incoming, current) {
                    self.set(key, *group, incoming.with_time(STORED_AT_MS, now_ms));
                    self.wait_for(waiting_item(key, *group));
                    has_changed = true;
                }
            }
        }
        let raw = body.pin_order.as_ref();
        let raw = raw.filter(|raw| members.contains(raw.origin()) && !is_same(raw, self.pin_order.as_ref()));
        if let Some(value) = raw.and_then(|raw| self.merged_pin_order(clamped(raw, now_ms))) {
            self.pin_order = Some(value.with_time(STORED_AT_MS, now_ms));
            self.wait_for(PIN_ORDER.into());
            has_changed = true;
        }
        self.is_dirty |= has_changed;
        has_changed
    }

    /// The new pin order, or `None` when the one of this machine stays.
    fn merged_pin_order(&self, incoming: SyncValue) -> Option<SyncValue> {
        let Some(current) = &self.pin_order else { return Some(incoming) };
        let (new_at_ms, at_ms) = (incoming.at_ms(), current.at_ms());
        if new_at_ms > at_ms || (new_at_ms == at_ms && new_at_ms > 0.0 && incoming.has_larger_origin(current)) {
            return Some(incoming);
        }
        if new_at_ms != 0.0 || at_ms != 0.0 {
            return None;
        }
        let mut keys = current.keys();
        let known: HashSet<String> = keys.iter().cloned().collect();
        keys.extend(incoming.keys().into_iter().filter(|key| !known.contains(key)));
        let has_new = keys.len() > known.len();
        keys.truncate(BOARD_SYNC_MAX_ENTRIES);
        let mut merged = current.clone();
        merged.0["value"] = keys.into();
        has_new.then_some(merged)
    }

    /// The entries that this machine stored after `since_ms` (its own clock), of current members only.
    fn pull_body(&self, members: &HashSet<String>, since_ms: f64, now_ms: f64) -> Value {
        let is_new = |value: &&SyncValue| value.ms(STORED_AT_MS) > since_ms && members.contains(value.origin());
        let mut values: Vec<(&String, Group, &SyncValue)> = Vec::new();
        for (key, card) in self.entries.ordered() {
            values.extend(card.iter().map(|(group, value)| (key, *group, value)).filter(|(.., value)| is_new(value)));
        }
        values.sort_by(|(.., left), (.., right)| left.ms(STORED_AT_MS).total_cmp(&right.ms(STORED_AT_MS)));
        // One millisecond back: an entry stored later in this millisecond comes with the next pull (a repeat changes nothing).
        let mut end_ms = (now_ms - 1.0).max(0.0);
        let mut cards: OrderedMap<String, Values> = OrderedMap::default();
        for (key, group, value) in values {
            // shortcut: a reply ends before the entry that makes 5001 keys and the next pull starts at its time; more than 5000 keys
            // stored in the same millisecond would repeat, which needs a sequence number if it ever happens.
            if !cards.contains(key) && cards.len() >= BOARD_SYNC_MAX_ENTRIES {
                end_ms = (value.ms(STORED_AT_MS) - 1.0).max(0.0);
                break;
            }
            set_value(cards.get_or_insert_with(key.clone(), Vec::new), group, value.clone());
        }
        let entries = cards_json(cards.ordered(), SyncValue::wire);
        let mut body = json!({ "api": 1, "nowMs": js::number(end_ms), "entries": entries });
        if let Some(value) = self.pin_order.as_ref().filter(is_new) {
            body[PIN_ORDER] = value.wire();
        }
        body
    }
}

// shortcut: a clamped entry that comes again after a restart (a full pull) clamps to a later limit and can win again over a local
// action made between the two limits; keep the sender's time of each clamped entry when a peer clock is often that far ahead.
fn clamped(value: &SyncValue, now_ms: f64) -> SyncValue {
    let limit = now_ms + FUTURE_MS;
    let at_ms = value.at_ms();
    if at_ms <= limit {
        return value.clone();
    }
    let clamped = value.clone().with_time("atMs", limit).with_time(RAW_AT_MS, at_ms);
    if value.ms("mutedAtMs") > limit { clamped.with_time("mutedAtMs", limit) } else { clamped }
}

/// A clamped entry that comes again is the same entry: its clamp limit is later now, but it is not newer.
fn is_same(incoming: &SyncValue, current: Option<&SyncValue>) -> bool {
    current.is_some_and(|current| {
        let at_ms = current.0[RAW_AT_MS].as_f64().unwrap_or_else(|| current.at_ms());
        current.origin() == incoming.origin() && at_ms == incoming.at_ms()
    })
}

struct Sync {
    options: BoardSyncOptions,
    loading: OnceCell<()>,
    store: RefCell<Store>,
    writes: Writes,
}

/// A clone is the same board sync.
#[derive(Clone)]
pub struct BoardSync(Rc<Sync>);

impl BoardSync {
    pub fn new(options: BoardSyncOptions) -> Self {
        Self(Rc::new(Sync { options, loading: OnceCell::new(), store: RefCell::default(), writes: Writes::default() }))
    }

    fn now(&self) -> f64 {
        (self.0.options.now)() as f64
    }

    /// For tests and the group status.
    pub fn is_active(&self) -> bool {
        let group = &self.0.options.group;
        !group.self_id().is_empty() && group.is_board_sync_on()
    }

    /// Both files are loaded, and the marks of this machine are in the store.
    async fn ready(&self) {
        let read = async || {
            let file = self.0.options.file.clone();
            if !file.is_empty()
                && let Ok(store) = spawn_blocking(move || Store::read(&file)).await
            {
                *self.0.store.borrow_mut() = store;
            }
        };
        self.0.loading.get_or_init(read).await;
        let tracker = &self.0.options.tracker;
        tracker.load().await;
        let self_id = self.0.options.group.self_id();
        let mut store = self.0.store.borrow_mut();
        if !self_id.is_empty() && store.imported_for != self_id {
            store.import(tracker, &self_id, self.now());
            store.imported_for = self_id;
        }
    }

    async fn save(&self) {
        let file = self.0.options.file.clone();
        let text = {
            let mut store = self.0.store.borrow_mut();
            store.drop_old(&self.0.options.group.member_ids(), self.now());
            if !std::mem::take(&mut store.is_dirty) || file.is_empty() {
                return;
            }
            store.text()
        };
        let write = move || replace_state_file(&file, &temporary_of(&file), text.as_bytes(), || Ok(()));
        let sync = self.0.clone();
        let done = move |result: std::io::Result<()>| {
            if result.is_err() {
                sync.store.borrow_mut().is_dirty = true;
                (sync.options.log)("ASB cannot save the board sync state.");
            }
        };
        self.0.writes.run(write, done).await;
    }

    /// Takes what is new in the body of another machine.
    async fn take(&self, body: &BoardBody) {
        let members = self.0.options.group.member_ids();
        let has_changed = self.0.store.borrow_mut().merge(body, &members, self.now());
        if has_changed {
            self.save().await;
            (self.0.options.on_change)();
        }
    }

    /// Applies the waiting entries whose rows are on this board, through the tracker methods of the routes; it records and pushes nothing (only the route
    /// actions do). An entry whose row is not listed waits until the row appears. True when it applied one.
    pub async fn scan(&self, board: &mut Board) -> bool {
        if !self.is_active() {
            return false;
        }
        self.ready().await;
        let tracker = &self.0.options.tracker;
        let self_id = self.0.options.group.self_id();
        let indexes = board.threads.iter().enumerate().map(|(index, row)| (row.text(key::ID).to_owned(), index));
        let rows: HashMap<String, usize> = indexes.collect();
        let now_ms = self.now();
        let (mut has_applied, mut has_pins) = (false, false);
        let waiting: Vec<String> =
            self.0.store.borrow().waiting.ordered().into_iter().map(|(item, ())| item.clone()).collect();
        for item in waiting {
            // The item of the pin order is no key.
            let (key, group) = split_item(&item);
            let index = board_row_id(key, &self_id).and_then(|id| rows.get(&id));
            let Some(row) = index.and_then(|index| board.threads.get_mut(*index)) else { continue };
            if !tracker.has_record(row.text(key::ID)) {
                continue;
            }
            let value = {
                let mut store = self.0.store.borrow_mut();
                store.waiting.remove(&item);
                store.is_dirty = true;
                group.and_then(|group| Some((group, store.get(key, group)?.clone())))
            };
            let Some((group, value)) = value else { continue };
            has_applied = true;
            has_pins |= group == Group::Pin;
            // A tracker rule can refuse the action (a drawer-in for a card that is not unread or waiting, or a row that the tracker does
            // not know): the entry stays stored and changes nothing here.
            let _ = self.apply_value(row, group, &value, now_ms).await;
        }
        let pin_order = {
            let mut store = self.0.store.borrow_mut();
            let is_waiting = store.waiting.remove(PIN_ORDER);
            let pin_order = store.pin_order.as_ref().filter(|_| is_waiting || has_pins).map(SyncValue::keys);
            store.is_dirty |= pin_order.is_some();
            pin_order
        };
        if let Some(keys) = pin_order {
            has_applied = true;
            if self.order_pins(&keys, &self_id).await.is_err() {
                return false;
            }
        }
        self.save().await;
        has_applied
    }

    async fn apply_value(&self, row: &mut Row, group: Group, value: &SyncValue, now_ms: f64) -> Result<(), HttpError> {
        let tracker = &self.0.options.tracker;
        let row_id = row.text(key::ID).to_owned();
        let until_ms = value.ms("untilMs");
        // A drawer or mute whose end has passed applies as out or off.
        let until_ms = (value.is_on() && !(until_ms > 0.0 && until_ms <= now_ms)).then_some(until_ms);
        match group {
            Group::Pin => {
                tracker.set_pinned(&row_id, value.is_on())?;
                tracker.save().await;
            }
            Group::Read if value.is_on() => {
                tracker.mark(row, Mark::Unread, now_ms)?;
                tracker.save().await;
            }
            Group::Read => {
                // A3: a synced Read never hides a pending question or approval, nor a result, question, or request that came after it.
                let is_asking = row.flag(key::QUESTION_PENDING) || row.flag(key::ACTION_REQUIRED);
                if !is_asking && value.at_ms() > tracker.attention_at_ms(&row_id) {
                    tracker.mark(row, Mark::Read, now_ms)?;
                    tracker.save().await;
                }
            }
            Group::Mute => {
                tracker.mark(row, Mark::Mute { until_ms }, or(value.ms("mutedAtMs"), value.at_ms()))?;
                tracker.save().await;
                tracker.apply(row, tracker.now());
            }
            Group::Drawer => {
                if until_ms.is_some() || tracker.is_in_drawer(&row_id) {
                    tracker.mark(row, Mark::Drawer { until_ms }, now_ms)?;
                    tracker.save().await;
                    tracker.apply(row, now_ms);
                }
            }
        }
        Ok(())
    }

    /// The order of the pins that this machine has, by the synced order; pins that it does not list keep their order after them.
    async fn order_pins(&self, keys: &[String], self_id: &str) -> Result<(), HttpError> {
        let tracker = &self.0.options.tracker;
        let pinned_order = tracker.pinned_order();
        let known: HashSet<&String> = pinned_order.iter().collect();
        let wanted: Vec<String> =
            keys.iter().filter_map(|key| board_row_id(key, self_id)).filter(|id| known.contains(id)).collect();
        let listed: HashSet<&String> = wanted.iter().collect();
        let order: Vec<&String> = wanted.iter().chain(pinned_order.iter().filter(|id| !listed.contains(id))).collect();
        for (index, id) in order.iter().enumerate() {
            let current = tracker.pinned_order();
            if current.get(index) == Some(id) {
                continue;
            }
            let place = match index.checked_sub(1) {
                Some(before) => PinMove::After(order[before]),
                None => PinMove::Before(&current[0]),
            };
            tracker.move_pin(id, place)?;
            tracker.save().await;
        }
        Ok(())
    }

    /// A user action on this machine (board or phone route): store it and push it to the online members. The pushes are not retried; the pull of the hello
    /// cycle covers a member that missed one. `with_pin_order` adds the whole pin order. The action does not wait for the members: the handle is for tests.
    /// `None` when nothing was stored.
    pub async fn record(&self, row_id: &str, mark: Option<SyncMark>, with_pin_order: bool) -> Option<JoinHandle<()>> {
        if !self.is_active() {
            return None;
        }
        self.ready().await;
        let self_id = self.0.options.group.self_id();
        let key = board_key(row_id, &self_id)?;
        let at_ms = self.now();
        let mut body = json!({ "api": 1, "entries": {} });
        {
            let mut store = self.0.store.borrow_mut();
            if let Some(mark) = mark {
                let value = mark.stored(at_ms, &self_id, at_ms);
                body["entries"] = cards_json([(&key, &vec![(mark.group(), value.clone())])], SyncValue::wire);
                store.set(&key, mark.group(), value);
                store.waiting.remove(&waiting_item(&key, mark.group()));
            }
            if with_pin_order {
                let pins = self.0.options.tracker.pinned_order();
                let keys = pins.iter().filter_map(|id| board_key(id, &self_id)).take(BOARD_SYNC_MAX_ENTRIES);
                let value = SyncValue::of_keys(keys.collect(), at_ms, &self_id, at_ms);
                store.pin_order = Some(value);
                store.waiting.remove(PIN_ORDER);
            }
            store.is_dirty = true;
        }
        self.save().await;
        if with_pin_order {
            body[PIN_ORDER] = self.0.store.borrow().pin_order.as_ref()?.wire();
        }
        Some(self.push(body))
    }

    fn push(&self, body: Value) -> JoinHandle<()> {
        let group = &self.0.options.group;
        let call = MemberCall { body: Some(body), timeout_ms: 4_000, max_bytes: Some(4_096) };
        let push = |machine_id: String| group.fetch_member(&machine_id, "/peer/v2/board", call.clone());
        let pushes: Vec<_> = group.online_members().into_iter().map(push).collect();
        spawn_local(async move {
            join_all(pushes).await;
        })
    }

    /// Asks one member for what it stored since the last pull.
    pub async fn pull(&self, machine_id: &str) {
        if !self.is_active() {
            return;
        }
        self.ready().await;
        let since = self.0.store.borrow().since.get(machine_id).copied().unwrap_or_default();
        let path = format!("/peer/v2/board?since={}", since);
        let call = MemberCall { body: None, timeout_ms: 5_000, max_bytes: None };
        let reply = self.0.options.group.fetch_member(machine_id, &path, call).await;
        // Sync off there (409), or a bad reply: nothing to merge.
        let body = reply.filter(|reply| reply.status == 200).and_then(|reply| BoardBody::of(&reply.body, true));
        let Some(body) = body.filter(|_| self.is_active()) else { return };
        self.0.store.borrow_mut().since.insert(machine_id.to_owned(), body.now_ms);
        self.take(&body).await;
    }

    /// Sync turned on again: import the local state again and pull from each online member at once.
    pub async fn resume(&self) {
        {
            let mut store = self.0.store.borrow_mut();
            store.imported_for.clear();
            store.since.clear();
        }
        let members = self.0.options.group.online_members();
        join_all(members.iter().map(|machine_id| self.pull(machine_id))).await;
    }

    /// `POST /peer/v2/board`: the gateway already proved a member certificate and limited the body.
    pub async fn peer_push(&self, value: &Value, caller_id: &str) -> BoardReply {
        if !self.is_active() {
            return BoardReply::error(409, BOARD_SYNC_OFF);
        }
        let members = self.0.options.group.member_ids();
        // A5: each origin is the sender or a current member; a member that left gets nothing and its entries count for nothing.
        let is_known = |body: &BoardBody| body.origins().all(|origin| members.contains(origin));
        let body = BoardBody::of(value, false).filter(|body| members.contains(caller_id) && is_known(body));
        let Some(body) = body else { return BoardReply::error(400, "Invalid board state.") };
        self.ready().await;
        self.take(&body).await;
        BoardReply { status: 200, body: json!({ "api": 1 }) }
    }

    /// `GET /peer/v2/board?since=<ms>`
    pub async fn peer_pull(&self, since_ms: f64) -> BoardReply {
        if !self.is_active() {
            return BoardReply::error(409, BOARD_SYNC_OFF);
        }
        self.ready().await;
        self.save().await;
        let members = self.0.options.group.member_ids();
        let body = self.0.store.borrow().pull_body(&members, since_ms, self.now());
        BoardReply { status: 200, body }
    }
}
