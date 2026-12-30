//! The permanent usage ledger (port of `src/usage-ledger.mjs`): the hourly token counts of this machine and of imported machines, kept after the
//! transcripts are gone. Every merge takes the larger count per hour, app, model, and token type, so a second merge of the same data adds nothing.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::{fs, io};

use indexmap::IndexMap;
use serde_json::Value;

use super::Tokens;
use super::buckets::HourRecord;
use super::types::compare_numbers;
use crate::js;
use crate::names::valid_name;
use crate::path;
use crate::platform::{Env, Platform};
use crate::platform_paths::config_dir;
use crate::process::error_code;
use crate::runtime_text::{read_text, uninterrupted};
use crate::safe_file::set_mode;

pub const LEDGER_VERSION: i64 = 1;
pub const EXPORT_FORMAT: &str = "asb-usage-export";
pub(super) const HOUR_MS: f64 = 60.0 * 60.0 * 1000.0;
pub(super) const DAY_MS: f64 = 24.0 * HOUR_MS;
/// 2020-01-01. No coding agent has usage before it: an earlier time is a bad value, and it must not make thousands of month bars.
pub(super) const FIRST_USAGE_MS: f64 = 1_577_836_800_000.0;
const MAX_EXPORT_MACHINES: usize = 64;
const MAX_EXPORT_RECORDS: usize = 500_000;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn push_number(text: &mut String, value: f64) {
    if value.is_finite() {
        text.push_str(&js::number_text(value));
    } else {
        text.push_str("null");
    }
}

fn push_counts(text: &mut String, tokens: Tokens) {
    for count in tokens.to_array() {
        text.push(',');
        push_number(text, count);
    }
}

fn json_text(text: &str) -> String {
    js::stringify(&Value::from(text))
}

pub(super) fn safe_count(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| (0.0..=MAX_SAFE_INTEGER).contains(value) && value.fract() == 0.0)
}

pub fn usage_ledger_path(env: &Env, platform: Platform, home: &str) -> String {
    let join = if platform.is_windows() { path::win32::join } else { path::posix::join };
    join(&[&config_dir(env, platform, home), "usage", "usage-ledger.json"])
}

/// `/^[0-9a-f]{16}$/`
pub fn is_machine_id(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// One record for each hour, app, and model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecordKey {
    hour_bits: u64,
    pub app: Arc<str>,
    pub model: Arc<str>,
}

impl RecordKey {
    pub fn new(hour_ms: f64, app: Arc<str>, model: Arc<str>) -> Self {
        // -0 and 0 are the same hour.
        Self { hour_bits: (hour_ms + 0.0).to_bits(), app, model }
    }

    pub fn hour_ms(&self) -> f64 {
        f64::from_bits(self.hour_bits)
    }

    /// The order in the files: by code units, so the same records give the same file on every machine.
    fn compare(&self, other: &Self) -> Ordering {
        compare_numbers(self.hour_ms(), other.hour_ms())
            .then_with(|| js::utf16_compare(&self.app, &other.app))
            .then_with(|| js::utf16_compare(&self.model, &other.model))
    }
}

/// Records in the order in which they came.
pub type Records = IndexMap<RecordKey, Tokens>;

impl From<HourRecord> for (RecordKey, Tokens) {
    fn from(record: HourRecord) -> Self {
        (RecordKey::new(record.hour_ms, record.app, record.model), record.tokens)
    }
}

fn valid_app(app: &str) -> bool {
    (1..=64).contains(&app.len())
        && app.starts_with(|char: char| char.is_ascii_lowercase())
        && app.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// 1 to 200 code points with no control character below U+0020.
fn valid_model(model: &str) -> bool {
    (1..=200).contains(&model.chars().count()) && !model.bytes().any(|byte| byte < 0x20)
}

/// A whole UTC hour from 2020 to one day after `now_ms`, plain names, and whole counts.
pub fn valid_record(key: &RecordKey, tokens: &Tokens, now_ms: f64) -> bool {
    let is_whole = |value: f64| safe_count(&js::number(value)).is_some();
    let hour_ms = key.hour_ms();
    is_whole(hour_ms)
        && hour_ms % HOUR_MS == 0.0
        && hour_ms >= FIRST_USAGE_MS
        && hour_ms <= now_ms + DAY_MS
        && valid_app(&key.app)
        && valid_model(&key.model)
        && tokens.to_array().into_iter().all(is_whole)
}

/// `Math.max(a, b)`: a NaN stays, and `f64::max` drops it.
pub(super) fn larger(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// `Math.min(a, b)`
fn smaller(a: f64, b: f64) -> f64 {
    -larger(-a, -b)
}

/// Per token type the larger value. Returns whether anything grew.
pub fn merge_record(records: &mut Records, key: &RecordKey, tokens: &Tokens) -> bool {
    let Some(old) = records.get_mut(key) else {
        records.insert(key.clone(), *tokens);
        return true;
    };
    let merged = tokens.zip(*old, |new, old| if new > old { new } else { old });
    let grew = tokens.to_array().iter().zip(old.to_array()).any(|(new, old)| *new > old);
    *old = merged;
    grew
}

pub fn merge_records<'a>(records: &mut Records, list: impl IntoIterator<Item = (&'a RecordKey, &'a Tokens)>) -> bool {
    list.into_iter().fold(false, |grew, (key, tokens)| merge_record(records, key, tokens) || grew)
}

/// The apps whose record models changed: tier tags, and the models of Antigravity and Pi summary records.
pub fn is_renamed_app(app: &str) -> bool {
    ["opencode", "pi", "mcode", "antigravity"].contains(&app)
}

/// The records of one hour and app in `rekey_records`.
#[derive(Default)]
struct RekeyGroup<'a> {
    fresh: HashMap<&'a str, Tokens>,
    /// The tokens of the old records that the fresh ones do not have.
    left: Tokens,
    /// The indexes of the old records.
    old: Vec<usize>,
}

/// For each (hour, app) of a renamed app in `fresh` (a complete view of those hours): the larger total of `records` keeps only what `fresh` does
/// not have, on the keys whose own count is above `fresh`, in model order. Each such key becomes its `fresh` count plus its share. Without a
/// rename this equals the merge by the larger value per key, except when a key grew while another lost tokens in the same hour; with a rename
/// the old model does not count two times. Returns whether anything changed; shared records are copied only then.
pub fn rekey_records<'a>(
    records: &mut Arc<Records>,
    fresh: impl IntoIterator<Item = (&'a RecordKey, &'a Tokens)>,
) -> bool {
    let mut groups: HashMap<(u64, &str), RekeyGroup> = HashMap::new();
    for (key, tokens) in fresh.into_iter().filter(|(key, _)| is_renamed_app(&key.app)) {
        let group = groups.entry((key.hour_bits, &key.app)).or_default();
        group.fresh.insert(&key.model, *tokens);
        group.left = group.left.zip(*tokens, |left, count| left - count);
    }
    if groups.is_empty() {
        return false;
    }
    for (index, (key, tokens)) in records.iter().enumerate() {
        if let Some(group) = groups.get_mut(&(key.hour_bits, &*key.app)) {
            group.old.push(index);
            group.left.add(*tokens);
        }
    }
    let mut changes = HashMap::new();
    for RekeyGroup { fresh, left, mut old } in groups.into_values() {
        old.sort_by(|a, b| js::utf16_compare(&records.keys()[*a].model, &records.keys()[*b].model));
        let mut left = left.to_array();
        for index in old {
            let now = fresh.get(&*records.keys()[index].model).copied().unwrap_or_default().to_array();
            let old = records[index].to_array();
            let new = std::array::from_fn(|at| {
                let share = larger(0.0, smaller(old[at] - now[at], left[at]));
                left[at] -= share;
                now[at] + share
            });
            if new != old {
                changes.insert(index, Tokens::from_array(new));
            }
        }
    }
    if changes.is_empty() {
        return false;
    }
    let mut index = 0;
    Arc::make_mut(records).retain(|_, tokens| {
        let change = changes.get(&index);
        index += 1;
        *tokens = change.copied().unwrap_or(*tokens);
        change.is_none_or(|tokens| tokens.any())
    });
    true
}

/// A saved copy of another machine: from an export file or from the replies of a group member.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedMachine {
    pub machine_id: String,
    pub name: String,
    pub exported_at_ms: f64,
    pub records: Arc<Records>,
}

/// The records of this machine, and the saved copies of others by their ID. A clone shares the records until one of the two changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ledger {
    pub machine_id: String,
    pub name: String,
    pub records: Arc<Records>,
    pub machines: IndexMap<String, SavedMachine>,
}

/// The records in their file form, `[hourMs, app, model, uncached, cacheRead, cacheWrite, output]`, sorted.
fn push_records(text: &mut String, records: &Records) {
    let mut sorted: Vec<_> = records.iter().collect();
    sorted.sort_by(|(a, _), (b, _)| a.compare(b));
    text.push('[');
    for (index, (key, tokens)) in sorted.into_iter().enumerate() {
        text.push_str(if index > 0 { ",[" } else { "[" });
        push_number(text, key.hour_ms());
        let _ = write!(text, ",{},{}", json_text(&key.app), json_text(&key.model));
        push_counts(text, *tokens);
        text.push(']');
    }
    text.push(']');
}

/// The start of a machine, up to its records.
fn push_machine(text: &mut String, machine_id: &str, name: &str) {
    let _ = write!(text, "{{\"machineId\":{},\"name\":{}", json_text(machine_id), json_text(name));
}

/// The JSON text of the ledger file.
pub fn encode_ledger(ledger: &Ledger) -> String {
    let mut text = format!("{{\"version\":{LEDGER_VERSION},\"self\":");
    push_machine(&mut text, &ledger.machine_id, &ledger.name);
    text.push_str(",\"records\":");
    push_records(&mut text, &ledger.records);
    text.push_str("},\"machines\":[");
    for (index, machine) in ledger.machines.values().enumerate() {
        if index > 0 {
            text.push(',');
        }
        push_machine(&mut text, &machine.machine_id, &machine.name);
        text.push_str(",\"exportedAtMs\":");
        push_number(&mut text, machine.exported_at_ms);
        text.push_str(",\"records\":");
        push_records(&mut text, &machine.records);
        text.push('}');
    }
    text.push_str("]}");
    text
}

/// The members of an object with exactly these keys, in this order.
pub fn exact_members<'a, const COUNT: usize>(value: &'a Value, names: [&str; COUNT]) -> Option<[&'a Value; COUNT]> {
    let map = value.as_object().filter(|map| map.len() == COUNT)?;
    let mut members = [&Value::Null; COUNT];
    for (member, name) in members.iter_mut().zip(names) {
        *member = map.get(name)?;
    }
    Some(members)
}

fn decode_record(value: &Value, now_ms: f64) -> Option<(RecordKey, Tokens)> {
    let [hour_ms, app, model, counts @ ..] = value.as_array().filter(|items| items.len() == 7)?.as_slice() else {
        return None;
    };
    let mut tokens = [0.0; 4];
    for (count, value) in tokens.iter_mut().zip(counts) {
        *count = safe_count(value)?;
    }
    let key = RecordKey::new(hour_ms.as_f64()?, app.as_str()?.into(), model.as_str()?.into());
    let tokens = Tokens::from_array(tokens);
    valid_record(&key, &tokens, now_ms).then_some((key, tokens))
}

/// The records of a list; `None` when one of them is not valid.
fn decode_records(value: &Value, now_ms: f64) -> Option<Records> {
    let mut records = Records::new();
    for item in value.as_array()? {
        let (key, tokens) = decode_record(item, now_ms)?;
        merge_record(&mut records, &key, &tokens);
    }
    Some(records)
}

fn is_version(value: &Value) -> bool {
    value.as_f64() == Some(LEDGER_VERSION as f64)
}

/// The own part of a ledger file, and its other machines.
fn decode_own(value: &Value) -> Option<(Ledger, &[Value])> {
    let [version, own, machines] = exact_members(value, ["version", "self", "machines"])?;
    let [machine_id, name, records] = exact_members(own, ["machineId", "name", "records"])?;
    let ledger = Ledger {
        machine_id: machine_id.as_str()?.to_owned(),
        name: name.as_str()?.to_owned(),
        records: decode_records(records, f64::INFINITY)?.into(),
        machines: IndexMap::new(),
    };
    is_version(version).then_some((ledger, machines.as_array()?))
}

/// The ledger of the value of a ledger file; `None` when one part is not valid. A record has no upper time bound here: a clock that is wrong at
/// load time must not set the history aside. An error where the baseline throws: it then leaves the file as it is.
pub fn decode_ledger(value: &Value) -> Result<Option<Ledger>, js::NoPrimitive> {
    let Some((mut ledger, machines)) = decode_own(value) else { return Ok(None) };
    for item in machines {
        let Some([machine_id, name, exported_at_ms, records]) =
            exact_members(item, ["machineId", "name", "exportedAtMs", "records"])
        else {
            return Ok(None);
        };
        // ASB 1.26 tests the text of any value here, so a number with 16 digits passes: the ledger must not be set aside for it.
        let machine_id = js::try_string_of(machine_id)?;
        let machine = || {
            Some(SavedMachine {
                machine_id: Some(&*machine_id).filter(|id| is_machine_id(id))?.to_owned(),
                name: name.as_str().filter(|name| valid_name(name))?.to_owned(),
                exported_at_ms: safe_count(exported_at_ms)?,
                records: decode_records(records, f64::INFINITY)?.into(),
            })
        };
        let Some(machine) = machine() else { return Ok(None) };
        match ledger.machines.get_mut(&*machine_id) {
            Some(old) => {
                merge_records(Arc::make_mut(&mut old.records), machine.records.iter());
                old.exported_at_ms = old.exported_at_ms.max(machine.exported_at_ms);
            }
            None => drop(ledger.machines.insert(machine_id.into_owned(), machine)),
        }
    }
    Ok(Some(ledger))
}

/// The ledger at the start of a run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadedLedger {
    pub ledger: Ledger,
    /// Nothing is saved in this run, because the file holds a history that ASB could not read.
    pub is_blocked: bool,
    /// The line for the log.
    pub log: Option<String>,
}

impl LoadedLedger {
    /// An empty ledger for a file that stays as it is.
    pub fn unreadable() -> Self {
        let log = "ASB cannot read its usage ledger. It saves no usage history now.".to_owned();
        Self { is_blocked: true, log: Some(log), ..Self::default() }
    }
}

/// A missing file gives an empty ledger. A broken file is never overwritten: it is set aside, or, if that fails, nothing is saved. A file that
/// cannot be read (or a link) is kept as it is, and nothing is saved. The mode alone never sets a file aside.
pub fn load_ledger(file: &str, platform: Platform, now_ms: impl Fn() -> i64) -> LoadedLedger {
    let read = || -> io::Result<Option<String>> {
        let is_file = uninterrupted(|| fs::symlink_metadata(file))?.is_file();
        is_file.then(|| read_text(file)).transpose()
    };
    let text = match read() {
        Ok(Some(text)) => text,
        Err(error) if error_code(&error) == "ENOENT" => return LoadedLedger::default(),
        _ => return LoadedLedger::unreadable(),
    };
    match js::parse(&text).ok().as_ref().map(decode_ledger) {
        Some(Ok(Some(ledger))) => {
            if !platform.is_windows() {
                let _ = uninterrupted(|| set_mode(file, 0o600));
            }
            return LoadedLedger { ledger, ..LoadedLedger::default() };
        }
        Some(Err(_)) => return LoadedLedger::unreadable(),
        _ => {}
    }
    let name = format!("usage-ledger.{}.bad.json", now_ms());
    let aside = path::join(&[path::dirname(file), &name]);
    let (is_blocked, log) = match uninterrupted(|| fs::rename(file, &aside)) {
        Ok(()) => (false, format!("ASB set aside an unreadable usage ledger: {name}.")),
        Err(_) => (true, "ASB cannot set aside its unreadable usage ledger. It saves no usage history now.".to_owned()),
    };
    LoadedLedger { is_blocked, log: Some(log), ..LoadedLedger::default() }
}

/// A machine of an export file.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportMachine {
    pub machine_id: String,
    pub name: String,
    pub records: Records,
}

/// The export file of `asb usage export` and of the backups.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportDocument {
    pub exported_at_ms: f64,
    pub machines: Vec<ExportMachine>,
}

impl ExportDocument {
    /// The JSON text, with the records in the order of the ledger file.
    pub fn to_text(&self) -> String {
        let mut text = format!("{{\"format\":\"{EXPORT_FORMAT}\",\"version\":{LEDGER_VERSION},\"exportedAtMs\":");
        push_number(&mut text, self.exported_at_ms);
        text.push_str(",\"machines\":[");
        for (index, machine) in self.machines.iter().enumerate() {
            if index > 0 {
                text.push(',');
            }
            push_machine(&mut text, &machine.machine_id, &machine.name);
            text.push_str(",\"records\":");
            push_records(&mut text, &machine.records);
            text.push('}');
        }
        text.push_str("]}");
        text
    }

    /// All or nothing: the machines of an export file, each with its records merged by key. `None` for a file that is not valid
    /// (`NOT_AN_EXPORT`).
    pub fn read(document: &Value, now_ms: f64) -> Option<Self> {
        let [format, version, exported_at_ms, machines] =
            exact_members(document, ["format", "version", "exportedAtMs", "machines"])?;
        let exported_at_ms = safe_count(exported_at_ms).filter(|at_ms| *at_ms > 0.0)?;
        let machines = machines.as_array().filter(|machines| (1..=MAX_EXPORT_MACHINES).contains(&machines.len()))?;
        if format != EXPORT_FORMAT || !is_version(version) {
            return None;
        }
        let machine = |item: &Value| {
            let [machine_id, name, records] = exact_members(item, ["machineId", "name", "records"])?;
            let has_place = records.as_array().is_some_and(|records| records.len() <= MAX_EXPORT_RECORDS);
            has_place.then_some(ExportMachine {
                machine_id: machine_id.as_str().filter(|id| is_machine_id(id))?.to_owned(),
                name: name.as_str().filter(|name| valid_name(name))?.to_owned(),
                records: decode_records(records, now_ms)?,
            })
        };
        let machines = machines.iter().map(machine).collect::<Option<_>>()?;
        Some(Self { exported_at_ms, machines })
    }
}

pub const NOT_AN_EXPORT: &str = "This file is not an ASB usage export.";
