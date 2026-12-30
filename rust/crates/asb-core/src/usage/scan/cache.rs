//! The scan cache and the session sums on disk: private gzip files of JSON. A file with another version or form gives nothing, and the next scan
//! makes it again.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::sync::Arc;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use indexmap::{IndexMap, IndexSet};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{QUARTER_HOUR_MS, ScanEntry};
use crate::platform::Platform;
use crate::safe_file::{open_private_file, write_private_file};
use crate::usage::{Part, Tokens};

/// A new version reads all transcripts again: raise it when the form of an entry or the rules of a reader change.
const USAGE_CACHE_VERSION: u32 = 4;
pub const MAX_CACHE_FILES: usize = 10_000;

/// The entries by `path_key`, in the order of the scan.
pub type ScanCache = IndexMap<String, Arc<ScanEntry>>;

#[derive(Serialize, Deserialize)]
struct SavedCache<T> {
    version: u32,
    /// The tier start of the records: a cache of another start has other model names.
    tiers_from_ms: Option<f64>,
    files: Vec<T>,
}

/// `None` for a missing, damaged, or not private file.
fn read_gzip<T: DeserializeOwned>(file: &str, platform: Platform) -> Option<T> {
    let handle = open_private_file(file, platform).ok()??;
    serde_json::from_reader(BufReader::new(GzDecoder::new(handle))).ok()
}

fn write_gzip(
    file: &str,
    platform: Platform,
    write: impl FnOnce(&mut BufWriter<GzEncoder<&mut File>>) -> io::Result<()>,
) -> io::Result<()> {
    write_private_file(file, platform, |handle| {
        let mut output = BufWriter::new(GzEncoder::new(handle, Compression::default()));
        write(&mut output)?;
        output.into_inner()?.finish().map(drop)
    })
}

/// The cache on disk. An unusable file gives an empty cache.
pub fn load_usage_cache(file: &str, platform: Platform, tiers_from_ms: Option<f64>) -> ScanCache {
    let saved = read_gzip::<SavedCache<(String, ScanEntry)>>(file, platform)
        .filter(|saved| saved.version == USAGE_CACHE_VERSION && saved.tiers_from_ms == tiers_from_ms);
    // Many records have the same model: keep its name once.
    let mut models: HashSet<Arc<str>> = HashSet::new();
    let share = |(key, mut entry): (String, ScanEntry)| {
        for record in &mut entry.records {
            if let Some(known) = models.get(&record.model) {
                record.model = known.clone();
            } else {
                models.insert(record.model.clone());
            }
        }
        (key, Arc::new(entry))
    };
    saved.map_or_else(ScanCache::new, |saved| saved.files.into_iter().map(share).collect())
}

pub fn save_usage_cache(
    file: &str,
    cache: &ScanCache,
    platform: Platform,
    tiers_from_ms: Option<f64>,
) -> io::Result<()> {
    let files = cache.iter().map(|(key, entry)| (key, &**entry)).collect();
    let saved = SavedCache { version: USAGE_CACHE_VERSION, tiers_from_ms, files };
    write_gzip(file, platform, |output| Ok(serde_json::to_writer(output, &saved)?))
}

const USAGE_SESSIONS_VERSION: u32 = 1;

/// The indexes of the app, model, and session, the quarter hour, and the token counts.
type SavedPart = (usize, usize, usize, u64, f64, f64, f64, f64);

#[derive(Serialize, Deserialize)]
struct SavedSessions {
    version: u32,
    apps: Vec<Arc<str>>,
    models: Vec<Arc<str>>,
    sessions: Vec<Arc<str>>,
    parts: Vec<SavedPart>,
}

/// The JSON text of the session parts of the last completed scan. It has no title, path, or transcript text. The engine compares it with the last
/// saved text. A part with no session is left out.
pub fn encode_usage_sessions(parts: &[Part]) -> String {
    let (mut apps, mut models, mut sessions) = (IndexSet::new(), IndexSet::new(), IndexSet::new());
    let row = |part: &Part| {
        let session = part.session.clone()?;
        let Tokens { uncached, cache_read, cache_write, output } = part.tokens;
        Some((
            apps.insert_full(part.app.clone()).0,
            models.insert_full(part.model.clone()).0,
            sessions.insert_full(session).0,
            (part.at_ms / QUARTER_HOUR_MS) as u64,
            uncached,
            cache_read,
            cache_write,
            output,
        ))
    };
    let parts = parts.iter().filter_map(row).collect();
    let [apps, models, sessions] = [apps, models, sessions].map(|texts| texts.into_iter().collect());
    let saved = SavedSessions { version: USAGE_SESSIONS_VERSION, apps, models, sessions, parts };
    serde_json::to_string(&saved).expect("texts and numbers")
}

/// Saves the text of `encode_usage_sessions`.
pub fn save_usage_sessions(file: &str, encoded_sessions: &str, platform: Platform) -> io::Result<()> {
    write_gzip(file, platform, |output| output.write_all(encoded_sessions.as_bytes()))
}

/// A missing, damaged, or invalid file gives `None`.
pub fn load_usage_sessions(file: &str, platform: Platform) -> Option<Vec<Part>> {
    let saved: SavedSessions = read_gzip(file, platform)?;
    let (apps, models, sessions) = (saved.apps, saved.models, saved.sessions);
    let part = |(app, model, session, quarter, uncached, cache_read, cache_write, output): SavedPart| {
        Some(Part {
            app: apps.get(app)?.clone(),
            model: models.get(model)?.clone(),
            session: Some(sessions.get(session)?.clone()),
            at_ms: quarter as f64 * QUARTER_HOUR_MS,
            tokens: Tokens { uncached, cache_read, cache_write, output },
            key: None,
        })
    };
    let parts = saved.parts.into_iter().map(part);
    if saved.version == USAGE_SESSIONS_VERSION { parts.collect() } else { None }
}
