//! Usage of the Antigravity conversation databases (port of `src/usage-antigravity.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/provider/Drivers/antigravityUsageReader.ts and
//! AntigravityUsage.ts, commit 3cb16cf. MIT License, Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::sync::{Arc, LazyLock};

use indexmap::IndexSet;
use regex::Regex;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, params};

use super::pricing::tier_model;
use super::sql_opencode::OpenDatabase;
use super::types::compare_numbers;
use super::{Tokens, UsageRecord};
use crate::data_cache::path_signature;
use crate::folder::{is_folder, read_dir_sorted};
use crate::js;
use crate::path;
use crate::platform::Env;
use crate::platform_paths::{expand_home, strip_windows_verbatim_path};
use crate::runtime_text::uninterrupted;

const UNKNOWN_MODEL: &str = "antigravity-unknown";
const ID_MODEL: &str = "antigravity-model-";
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

fn real_path(file: &str) -> io::Result<String> {
    fs::canonicalize(file).map(|file| strip_windows_verbatim_path(&file.to_string_lossy()))
}

/// The folders with conversations: of `ANTIGRAVITY_DATA_DIR`, else the usual ones. Missing roots have no usage.
pub fn antigravity_roots(env: &Env, home_dir: &str) -> Vec<String> {
    let configured = env.get("ANTIGRAVITY_DATA_DIR").map(String::as_str).unwrap_or_default();
    let mut roots: Vec<String> =
        configured.split(',').map(js::trim).filter(|root| !root.is_empty()).map(str::to_owned).collect();
    if roots.is_empty() {
        let names = ["antigravity", "antigravity-cli", "antigravity-ide", "antigravity-backup"];
        roots.extend(names.iter().map(|name| path::join(&[home_dir, ".gemini", name])));
        roots.push(path::join(&[home_dir, ".config", "antigravity"]));
    }
    let current_dir = path::current_dir().unwrap_or_default();
    let conversations_of = |root: &String| {
        let canonical = real_path(&path::resolve(&current_dir, &[&expand_home(root, home_dir)])).ok()?;
        let conversations = path::join(&[&canonical, "conversations"]);
        if !is_folder(&canonical) {
            None
        } else if is_folder(&conversations) {
            real_path(&conversations).ok()
        } else {
            Some(canonical)
        }
    };
    roots.iter().filter_map(conversations_of).collect::<IndexSet<_>>().into_iter().collect()
}

// Each `None` of the functions below that read a blob is a damaged blob, and it makes the whole database fail.

enum FieldValue<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

/// The fields of a protobuf message in file order.
#[derive(Default)]
struct Fields<'a>(Vec<(u64, FieldValue<'a>)>);

fn read_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = bytes.split_first()?;
        *bytes = rest;
        if shift == 63 && *byte > 1 {
            return None;
        }
        value |= u64::from(byte & 127) << shift;
        if *byte < 128 {
            return Some(value);
        }
    }
    None
}

impl<'a> Fields<'a> {
    fn read(mut bytes: &'a [u8]) -> Option<Self> {
        let safe = |value: &u64| *value <= MAX_SAFE_INTEGER;
        let mut fields = Vec::new();
        while !bytes.is_empty() {
            let tag = read_varint(&mut bytes).filter(safe)?;
            let (number, wire) = (tag / 8, tag % 8);
            if number == 0 {
                return None;
            }
            let length = match wire {
                0 => {
                    fields.push((number, FieldValue::Number(read_varint(&mut bytes)?)));
                    continue;
                }
                1 => 8,
                5 => 4,
                2 => read_varint(&mut bytes).filter(safe)?,
                _ => return None,
            };
            let (value, rest) = bytes.split_at_checked(usize::try_from(length).ok()?)?;
            bytes = rest;
            if wire == 2 {
                fields.push((number, FieldValue::Bytes(value)));
            }
        }
        Some(Self(fields))
    }

    fn all(&self, key: u64) -> impl Iterator<Item = &FieldValue<'a>> {
        self.0.iter().filter(move |(number, _)| *number == key).map(|(_, value)| value)
    }

    /// The first value; 0 for another type and for a value above 2^53 - 1.
    fn number(&self, key: u64) -> f64 {
        match self.all(key).next() {
            Some(FieldValue::Number(value)) if *value <= MAX_SAFE_INTEGER => *value as f64,
            _ => 0.0,
        }
    }

    fn bytes(&self, key: u64) -> Option<&'a [u8]> {
        match self.all(key).next() {
            Some(FieldValue::Bytes(bytes)) => Some(bytes),
            _ => None,
        }
    }

    fn nested(&self, key: u64) -> Option<Self> {
        self.bytes(key).map_or_else(|| Some(Self::default()), Self::read)
    }

    fn text(&self, key: u64) -> Option<&'a str> {
        std::str::from_utf8(self.bytes(key).unwrap_or_default()).ok().map(js::trim)
    }

    fn timestamp_ms(&self) -> Option<f64> {
        let seconds = self.number(1);
        (seconds > 0.0).then(|| seconds * 1000.0 + (self.number(2) / 1_000_000.0).floor())
    }
}

fn known_model(id: f64) -> &'static str {
    match id as u64 {
        246 => "gemini-2.5-pro",
        312 => "gemini-2.5-flash",
        313 | 329 => "gemini-2.5-flash-thinking",
        330 => "gemini-2.5-flash-lite",
        281 | 282 => "claude-sonnet-4",
        290 | 291 => "claude-opus-4",
        333 | 334 => "claude-sonnet-4-5",
        340 | 341 => "claude-haiku-4-5",
        1026 => "claude-opus-4-6",
        1035 => "claude-sonnet-4-6",
        1016 | 1036 | 1037 => "gemini-3.1-pro",
        1018 | 1084 | 1047 => "gemini-3-flash-preview",
        _ => "",
    }
}

/// The name without one part in round brackets at its end.
fn without_bracket_end(name: &str) -> &str {
    let Some(body) = name.strip_suffix(')') else { return name };
    let from = body.rfind(')').map_or(0, |bracket| bracket + 1);
    body[from..].find('(').map_or(name, |bracket| js::trim(&name[..from + bracket]))
}

fn model_name(name: &str, id: f64) -> String {
    static CLAUDE_VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^claude-(4(?:\.[0-9]+)?)-(sonnet|opus|haiku)").expect("a valid pattern"));
    if name.is_empty() {
        return known_model(id).to_owned();
    }
    let normalized = without_bracket_end(&name.to_lowercase()).replace(' ', "-");
    if normalized.starts_with("claude-") {
        CLAUDE_VERSION.replace(&normalized, "claude-${2}-${1}").replace('.', "-")
    } else {
        normalized
    }
}

fn unknown_model(id: f64) -> String {
    if id > 0.0 { format!("{ID_MODEL}{}", js::number_text(id)) } else { String::new() }
}

/// A usage message with tokens.
struct Usage {
    model_id: f64,
    tokens: Tokens,
    /// `antigravity:<field>:<ID>`: usages with a common key are one call.
    keys: Vec<String>,
}

impl Usage {
    /// The inner `None` is a usage with no tokens.
    fn read(bytes: &[u8]) -> Option<Option<Self>> {
        let usage = Fields::read(bytes)?;
        let tokens = Tokens {
            uncached: usage.number(2),
            cache_read: usage.number(5),
            cache_write: usage.number(4),
            output: usage.number(3).max(usage.number(9) + usage.number(10)),
        };
        if !tokens.any() {
            return Some(None);
        }
        let mut keys = Vec::new();
        for key in [11, 12, 7] {
            let id = usage.text(key)?;
            if !id.is_empty() {
                keys.push(format!("antigravity:{key}:{id}"));
            }
        }
        Some(Some(Self { model_id: usage.number(1), tokens, keys }))
    }
}

/// The two tables with usage, with the field numbers of their blobs.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Step,
    Generation,
}

struct Metadata {
    index: f64,
    model: String,
    model_id: f64,
    timestamp_ms: Option<f64>,
    usages: Vec<Usage>,
}

impl Metadata {
    fn read(source: Source, index: f64, blob: &[u8]) -> Option<Self> {
        let root = Fields::read(blob)?;
        let is_step = source == Source::Step;
        let data = if is_step { root } else { Fields::read(root.bytes(1)?)? };
        let nested_model = if is_step { data.nested(24)? } else { Fields::default() };
        let model = if is_step { &nested_model } else { &data };
        let (name_fields, id_field) = if is_step { ([12, 8], 1) } else { ([19, 21], 3) };
        let mut usages = Vec::new();
        if let Some(usage) = data.bytes(if is_step { 9 } else { 4 }) {
            usages.extend(Usage::read(usage)?);
        }
        for retry in data.all(if is_step { 28 } else { 17 }) {
            let FieldValue::Bytes(retry) = retry else { return None };
            if let Some(usage) = Fields::read(retry)?.bytes(2) {
                usages.extend(Usage::read(usage)?);
            }
        }
        let mut name = model.text(name_fields[0])?;
        if name.is_empty() {
            name = model.text(name_fields[1])?;
        }
        let model_id = model.number(id_field);
        let timestamp_ms = if is_step {
            match data.nested(8)?.timestamp_ms() {
                Some(at) => Some(at),
                None => data.nested(1)?.timestamp_ms(),
            }
        } else {
            data.nested(9)?.nested(4)?.timestamp_ms()
        };
        Some(Self { index, model: model_name(name, model_id), model_id, timestamp_ms, usages })
    }
}

/// One usage of a database, before the merge with its copies.
#[derive(Clone, Debug)]
struct Candidate {
    timestamp_ms: f64,
    /// 2: its own time, 1: the time of the trajectory, 0: the time of the file.
    timestamp_quality: u8,
    model: Arc<str>,
    tokens: Tokens,
    keys: Vec<String>,
    /// A generation names its own model ID; `read_antigravity_usage` gives that name to the calls with only that ID.
    id_name: Option<(u64, Arc<str>)>,
}

fn usage_candidates(
    steps: Vec<Metadata>,
    generations: Vec<Metadata>,
    trajectory_ms: Option<f64>,
    fallback_ms: f64,
) -> Vec<Candidate> {
    let generation_models: HashMap<u64, String> =
        generations.iter().map(|entry| (index_key(entry.index), entry.model.clone())).collect();
    let mut candidates = Vec::new();
    let sources = [(Source::Step, steps), (Source::Generation, generations)];
    for (source, entry) in
        sources.into_iter().flat_map(|(source, entries)| entries.into_iter().map(move |entry| (source, entry)))
    {
        let entry_model: Arc<str> = entry.model.as_str().into();
        let is_generation = source == Source::Generation;
        let id_name = (is_generation && !entry.model.is_empty() && entry.model_id > 0.0)
            .then(|| (entry.model_id as u64, entry_model.clone()));
        let (timestamp_ms, timestamp_quality) = match (entry.timestamp_ms, trajectory_ms) {
            (Some(at), _) => (at, 2),
            (None, Some(at)) => (at, 1),
            (None, None) => (fallback_ms, 0),
        };
        for Usage { model_id, tokens, keys } in entry.usages {
            let generation_model = generation_models.get(&index_key(entry.index)).filter(|_| !is_generation);
            let model = [
                known_model(model_id),
                &entry.model,
                generation_model.map(String::as_str).unwrap_or_default(),
                &unknown_model(entry.model_id),
                &unknown_model(model_id),
                UNKNOWN_MODEL,
            ]
            .into_iter()
            .find(|model| !model.is_empty())
            .unwrap_or_default()
            .into();
            candidates.push(Candidate {
                timestamp_ms,
                timestamp_quality,
                model,
                tokens,
                keys,
                id_name: id_name.clone(),
            });
        }
    }
    candidates
}

/// The key of an `idx` in a map: `-0` and `0` are one index.
fn index_key(index: f64) -> u64 {
    (index + 0.0).to_bits()
}

/// A number of a column as `node:sqlite` gives it: the outer `None` is an integer that JavaScript cannot hold, the inner one another type.
fn column_number(value: ValueRef) -> Option<Option<f64>> {
    match value {
        // The smallest integer goes through, as in `sqlite::read_rows`.
        ValueRef::Integer(value) => (value.wrapping_abs() < 1 << 53).then_some(Some(value as f64)),
        ValueRef::Real(value) => Some(Some(value)),
        _ => Some(None),
    }
}

/// The usage blobs of a table by `idx`. `pause` runs after each full page of `page_rows` rows. Each page has its own search for a row ID: in
/// a damaged table, one read of all rows gives other rows, or fails where the pages go past the damage.
fn read_metadata(
    database: &Connection,
    source: Source,
    page_rows: usize,
    pause: &mut dyn FnMut(),
) -> Option<Vec<Metadata>> {
    let (table, column) = match source {
        Source::Step => ("steps", "metadata"),
        Source::Generation => ("gen_metadata", "data"),
    };
    let sql = format!("SELECT rowid, idx, {column} FROM {table} WHERE rowid > ? ORDER BY rowid LIMIT ?");
    let mut statement = database.prepare(&sql).ok()?;
    let mut entries = Vec::new();
    let mut after = f64::NEG_INFINITY;
    let mut returns = HashSet::new();
    loop {
        let mut rows = statement.query(params![after, page_rows as f64]).ok()?;
        let (mut count, mut last) = (0, after);
        while let Some(row) = rows.next().ok()? {
            last = column_number(row.get_ref(0).ok()?)??;
            let index = column_number(row.get_ref(1).ok()?)?;
            match row.get_ref(2).ok()? {
                ValueRef::Null if source == Source::Step => {}
                ValueRef::Blob(blob) => entries.push(Metadata::read(source, index?, blob)?),
                _ => return None,
            }
            count += 1;
        }
        if count < page_rows {
            break;
        }
        // A damaged table can lead back to a row ID before this page. The second time at the same one is a circle: ASB 1.26 reads it without
        // an end, and here the database fails.
        if last <= after && !returns.insert(last.to_bits()) {
            return None;
        }
        after = last;
        pause();
    }
    entries.sort_by(|a, b| compare_numbers(a.index, b.index));
    Some(entries)
}

/// The first time of the trajectory table; the blobs after it are not read.
fn read_trajectory_ms(database: &Connection) -> Option<Option<f64>> {
    let mut statement = database.prepare("SELECT data FROM trajectory_metadata_blob").ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut timestamp_ms = None;
    while let Some(row) = rows.next().ok()? {
        let value = row.get_ref(0).ok()?;
        column_number(value)?;
        if timestamp_ms.is_none() {
            let ValueRef::Blob(blob) = value else { return None };
            timestamp_ms = Fields::read(blob)?.nested(2)?.timestamp_ms();
        }
    }
    Some(timestamp_ms)
}

fn read_tables(database: &Connection, fallback_ms: f64, pause: &mut dyn FnMut()) -> Option<Vec<Candidate>> {
    let mut statement = database.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").ok()?;
    let names = statement.query_map([], |row| {
        Ok(String::from_utf8_lossy(row.get_ref(0)?.as_bytes_or_null()?.unwrap_or_default()).into_owned())
    });
    let tables: HashSet<String> = names.ok()?.collect::<Result<_, _>>().ok()?;
    let has_table = |name: &str| tables.contains(name);
    if !has_table("gen_metadata") && !has_table("steps") {
        return None;
    }
    let mut read = |table: &str, source: Source, page_rows: usize| {
        if has_table(table) { read_metadata(database, source, page_rows, pause) } else { Some(Vec::new()) }
    };
    let generations = read("gen_metadata", Source::Generation, 1)?;
    let steps = read("steps", Source::Step, 64)?;
    let trajectory_ms = if has_table("trajectory_metadata_blob") { read_trajectory_ms(database)? } else { None };
    Some(usage_candidates(steps, generations, trajectory_ms, fallback_ms))
}

/// All usages of a database in one read transaction; `None` when a part of it is damaged.
fn read_database(database: &Connection, fallback_ms: f64, pause: &mut dyn FnMut()) -> Option<Vec<Candidate>> {
    database.execute_batch("BEGIN").ok()?;
    let candidates = read_tables(database, fallback_ms, pause);
    if candidates.is_some() && database.execute_batch("COMMIT").is_ok() {
        return candidates;
    }
    let _ = database.execute_batch("ROLLBACK");
    None
}

/// The size and the times of a file.
type FileStamp = [f64; 3];

fn file_stamp(file: &str) -> io::Result<FileStamp> {
    path_signature(file).map(|info| [info.size, info.mtime_ms, info.ctime_ms])
}

struct CachedDatabase {
    /// Of the database and of its `-wal` file.
    fingerprint: (FileStamp, Option<FileStamp>),
    candidates: Arc<Vec<Candidate>>,
}

struct LastResult {
    since_ms: f64,
    files: Vec<String>,
    records: Arc<Vec<UsageRecord>>,
}

/// The usages of each database by its real path, and the last result.
#[derive(Default)]
pub struct AntigravityCache {
    databases: HashMap<String, CachedDatabase>,
    last: Option<LastResult>,
}

struct Walk<'a> {
    cache: &'a mut AntigravityCache,
    open: OpenDatabase<'a>,
    pause: &'a mut dyn FnMut(),
    visited: IndexSet<String>,
    files: Vec<Arc<Vec<Candidate>>>,
    changed: bool,
}

impl Walk<'_> {
    fn folder(&mut self, directory: &str) {
        let mut names = read_dir_sorted(directory).unwrap_or_default();
        names.sort_by(|a, b| js::locale_compare(a, b));
        for name in names {
            let file = path::join(&[directory, &name]);
            match uninterrupted(|| fs::symlink_metadata(&file)) {
                Ok(info) if info.is_dir() => self.folder(&file),
                Ok(info) if info.is_file() && name.ends_with(".db") => {
                    if let Ok(canonical) = real_path(&file) {
                        if !self.visited.insert(canonical.clone()) {
                            continue;
                        }
                        // A broken database gives no records; the other files are still read.
                        let candidates = self.database(&canonical);
                        self.files.extend(candidates);
                    }
                }
                _ => {}
            }
            (self.pause)();
        }
    }

    fn database(&mut self, canonical: &str) -> Option<Arc<Vec<Candidate>>> {
        let stamp = file_stamp(canonical).ok()?;
        // shortcut: a write with no size change in the same file-time tick as the last read is seen only at the next change of the file.
        let fingerprint = (stamp, file_stamp(&format!("{canonical}-wal")).ok());
        let cached = self.cache.databases.get(canonical).filter(|cached| cached.fingerprint == fingerprint);
        if let Some(cached) = cached {
            return Some(cached.candidates.clone());
        }
        self.changed = true;
        self.cache.databases.remove(canonical);
        let database = (self.open)(canonical).ok()?;
        let candidates = Arc::new(read_database(&database, stamp[1], self.pause)?);
        let cached = CachedDatabase { fingerprint, candidates: candidates.clone() };
        self.cache.databases.insert(canonical.to_owned(), cached);
        Some(candidates)
    }
}

/// The merged copies of one call: a node of a union-find tree.
struct Group {
    timestamp_ms: f64,
    timestamp_quality: u8,
    model: Arc<str>,
    tokens: Tokens,
    parent: usize,
    size: usize,
    /// The copy that was read first.
    owner: usize,
}

fn find(groups: &mut [Group], mut index: usize) -> usize {
    let mut root = index;
    while groups[root].parent != root {
        root = groups[root].parent;
    }
    while index != root {
        index = std::mem::replace(&mut groups[index].parent, root);
    }
    root
}

fn merge(groups: &mut [Group], left: usize, right: usize) {
    let (mut a, mut b) = (find(groups, left), find(groups, right));
    if groups[a].size < groups[b].size {
        std::mem::swap(&mut a, &mut b);
    }
    // The two copies can already have the same root.
    let Ok([target, source]) = groups.get_disjoint_mut([a, b]) else { return };
    let is_target_first = target.owner < source.owner;
    let is_model_of_target =
        if is_target_first { *target.model != *UNKNOWN_MODEL } else { *source.model == *UNKNOWN_MODEL };
    if !is_model_of_target {
        target.model = source.model.clone();
    }
    if source.timestamp_quality > target.timestamp_quality
        || (source.timestamp_quality == target.timestamp_quality && source.timestamp_ms < target.timestamp_ms)
    {
        target.timestamp_ms = source.timestamp_ms;
        target.timestamp_quality = source.timestamp_quality;
    }
    target.tokens = target.tokens.zip(source.tokens, f64::max);
    target.owner = target.owner.min(source.owner);
    target.size += source.size;
    source.parent = a;
}

/// The usage of all databases below the roots. When no database changed, the result is the last one (the same `Arc`), so that the usage
/// engine keeps its summed parts.
pub fn read_antigravity_usage(
    roots: &[String],
    since_ms: f64,
    cache: &mut AntigravityCache,
    open: OpenDatabase,
    pause: &mut dyn FnMut(),
) -> Arc<Vec<UsageRecord>> {
    let mut walk = Walk { cache, open, pause, visited: IndexSet::new(), files: Vec::new(), changed: false };
    for root in roots {
        walk.folder(root);
    }
    let Walk { visited, files, changed, .. } = walk;
    let count = cache.databases.len();
    cache.databases.retain(|file, _| visited.contains(file));
    let changed = changed || cache.databases.len() != count;
    if let Some(last) =
        cache.last.as_ref().filter(|last| !changed && last.since_ms == since_ms && visited.iter().eq(&last.files))
    {
        return last.records.clone();
    }
    let records = Arc::new(merged_records(&files, since_ms, pause));
    cache.last = Some(LastResult { since_ms, files: visited.into_iter().collect(), records: records.clone() });
    records
}

fn merged_records(files: &[Arc<Vec<Candidate>>], since_ms: f64, pause: &mut dyn FnMut()) -> Vec<UsageRecord> {
    let mut groups: Vec<Group> = Vec::new();
    let mut identities: HashMap<&str, usize> = HashMap::new();
    // A step with no generation of its own has only a model ID: it takes the name that a generation gives that ID, in any file.
    let mut id_names: HashMap<u64, &str> = HashMap::new();
    for candidate in files.iter().flat_map(|candidates| candidates.iter()) {
        let index = groups.len();
        let Candidate { timestamp_ms, timestamp_quality, model, tokens, keys, id_name } = candidate;
        groups.push(Group {
            timestamp_ms: *timestamp_ms,
            timestamp_quality: *timestamp_quality,
            model: model.clone(),
            tokens: *tokens,
            parent: index,
            size: 1,
            owner: index,
        });
        for key in keys {
            if let Some(other) = identities.insert(key, index) {
                merge(&mut groups, index, other);
            }
        }
        if let Some((id, name)) = id_name {
            id_names.entry(*id).or_insert(name);
        }
        if index % 256 == 255 {
            pause();
        }
    }
    let name_of = |model: &'_ str| -> Option<&str> {
        let digits = model.strip_prefix(ID_MODEL).filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))?;
        id_names.get(&(js::parse_number(digits) as u64)).copied()
    };
    let is_call = |(index, group): &(usize, Group)| group.parent == *index && group.timestamp_ms >= since_ms;
    // Each usage is one model call: the tier tag comes from its prompt size, after the merge of its copies.
    let record = |(_, group): (usize, Group)| {
        let model = name_of(&group.model).unwrap_or(&group.model);
        let base = ["-low", "-medium", "-high"].iter().find_map(|ending| model.strip_suffix(ending)).unwrap_or(model);
        UsageRecord {
            app: "antigravity",
            timestamp_ms: group.timestamp_ms,
            model: tier_model(base, group.tokens.prompt(), false),
            tokens: group.tokens,
            dedupe_key: None,
            session: None,
        }
    };
    groups.into_iter().enumerate().filter(is_call).map(record).collect()
}
