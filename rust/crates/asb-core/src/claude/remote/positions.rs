//! Reader positions on disk (`crate::positions`): which cache entries are not a session list or watch. The names of the entries are digests of
//! their URLs, so they stay in memory. A record is a bucket of the names that start with the same three characters: the count, the keyed
//! digest of the sorted names, and the sorted positions of the names that are read again at the start (a list, a watch, an entry that is not
//! complete, or an entry with a bad header). Every other name of a bucket whose names are the same as at the save is known as not a source
//! entry, so a new engine opens none of these files.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::super::lock;
use super::{KnownKey, MAX_INDEX_ENTRIES, RemoteReader};
use crate::js;
use crate::positions_api::{PositionRecord, PositionSection, PositionSource};

const BUCKET_LENGTH: usize = 3;

struct RemotePositions(Arc<RemoteReader>);

impl RemoteReader {
    /// The section `remote`.
    pub fn position_section(self: &Arc<Self>) -> Arc<dyn PositionSection> {
        Arc::new(RemotePositions(self.clone()))
    }
}

struct Bucket {
    count: usize,
    open: Vec<usize>,
}

impl Bucket {
    /// Numbers only. The store checks `k`, `guard`, and `atMs`.
    fn of(record: &Value) -> Option<Self> {
        let record = record.as_object().filter(|record| record.len() == 5)?;
        if !["atMs", "count", "guard", "k", "open"].iter().all(|key| record.contains_key(*key)) {
            return None;
        }
        let whole = |value: &Value| value.as_f64().filter(|number| number.fract() == 0.0 && *number >= 0.0);
        let count = whole(&record["count"]).filter(|count| (1.0..=MAX_INDEX_ENTRIES as f64).contains(count))?;
        let open = record["open"].as_array()?.iter().map(whole).collect::<Option<Vec<f64>>>()?;
        let is_valid = open.is_sorted_by(|a, b| a < b) && open.last().is_none_or(|last| *last < count);
        is_valid.then(|| Self { count: count as usize, open: open.into_iter().map(|index| index as usize).collect() })
    }
}

fn bucket_key(root: &str, id: &str) -> String {
    format!("{root}\0{id}")
}

/// The names whose bucket agrees with a saved bucket and that are not a source entry. Only for a cache with no key in memory.
pub(super) fn known_entries(root: &str, names: &[String], source: &dyn PositionSource) -> Vec<String> {
    let mut buckets: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for name in names {
        buckets.entry(&name[..BUCKET_LENGTH]).or_default().push(name);
    }
    let mut known = Vec::new();
    for (id, mut bucket) in buckets {
        let Some(record) = source.take(&bucket_key(root, id)) else { continue };
        let Some(saved) = Bucket::of(&record).filter(|saved| saved.count == bucket.len()) else { continue };
        bucket.sort_unstable();
        if record["guard"].as_str() != Some(&source.digest(bucket.join("\n").as_bytes())) {
            continue;
        }
        let closed = bucket.iter().enumerate().filter(|(index, _)| saved.open.binary_search(index).is_err());
        known.extend(closed.map(|(_, name)| (*name).to_owned()));
    }
    known
}

impl PositionSection for RemotePositions {
    fn name(&self) -> &'static str {
        "remote"
    }

    /// Raise this when the meaning of a saved field or the reader rules that produced it change; a code edit that keeps both does not raise
    /// it.
    fn version(&self) -> &'static str {
        "remote-1"
    }

    /// The buckets of every cache that has entries. The time is the day of the last scan, so a day passes before the text changes.
    fn records(&self) -> Vec<PositionRecord> {
        let mut records = Vec::new();
        for (root, cache) in lock(&self.0.caches).iter() {
            let state = lock(&cache.state);
            if state.scanned_at_ms == 0 {
                continue;
            }
            let mut buckets: IndexMap<&str, Vec<(&str, bool)>> = IndexMap::new();
            for (name, key) in &state.keys {
                let is_open = !matches!(key, KnownKey::NoSource) || state.headerless.contains(name);
                buckets.entry(&name[..BUCKET_LENGTH]).or_default().push((name, is_open));
            }
            for (id, mut bucket) in buckets {
                bucket.sort_unstable();
                let open = bucket.iter().enumerate().filter(|(_, (_, is_open))| *is_open);
                let open: Vec<usize> = open.map(|(index, _)| index).collect();
                let names: Vec<&str> = bucket.iter().map(|(name, _)| *name).collect();
                let mut entry = Map::new();
                entry.insert("atMs".into(), js::number(state.scanned_at_ms as f64));
                entry.insert("count".into(), names.len().into());
                entry.insert("open".into(), json!(open));
                entry.insert("guard".into(), Value::Null);
                records.push(PositionRecord {
                    file_path: bucket_key(root, id),
                    entry,
                    guard: names.join("\n").into_bytes(),
                });
            }
        }
        records
    }

    fn valid(&self, record: &Value) -> bool {
        Bucket::of(record).is_some()
    }

    fn use_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        *lock(&self.0.positions) = source;
    }
}
