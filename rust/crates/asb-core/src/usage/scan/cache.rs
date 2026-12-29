//! The scan cache and the session sums on disk: the files of ASB 1.26 stay valid here, and the files of this module stay valid there.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::sync::Arc;

use flate2::Compression;
use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use indexmap::{IndexMap, IndexSet};
use serde_json::Value;

use super::json_items::json_items;
use super::{CHUNK_BYTES, FileApp, GUARD_LENGTH, QUARTER_HOUR_MS, ScanEntry, ScanRecord, TailGuard};
use crate::js;
use crate::platform::Platform;
use crate::runtime_text::{MAX_TEXT_LENGTH, buffer_text, read_text_of, remove_file, too_long};
use crate::safe_file::{open_private_file, write_private_file};
use crate::usage::{Part, Tokens};

/// Version 2 keeps all history; version 3 keeps the larger counts of a repeated key. Older caches are read again once.
pub const USAGE_CACHE_VERSION: i64 = 3;
pub const MAX_CACHE_FILES: usize = 10_000;
/// The usage cache text goes to gzip in slices of this number of UTF-16 units.
pub const CACHE_SLICE_CHARS: usize = 1024 * 1024;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The entries by `path_key`, in the order of the scan.
pub type ScanCache = IndexMap<String, Arc<ScanEntry>>;

pub(in crate::usage) fn push_number(text: &mut String, value: f64) {
    if value.is_finite() {
        text.push_str(&js::number_text(value));
    } else {
        text.push_str("null");
    }
}

pub(in crate::usage) fn push_counts(text: &mut String, tokens: Tokens) {
    for count in tokens.to_array() {
        text.push(',');
        push_number(text, count);
    }
}

fn json_texts(texts: &IndexSet<&Arc<str>>) -> String {
    let texts: Vec<_> = texts.iter().map(|text| json_text(text)).collect();
    format!("[{}]", texts.join(","))
}

pub(in crate::usage) fn json_text(text: &str) -> String {
    js::stringify(&Value::from(text))
}

/// The JSON text of the cache. It keeps the tier start of its records: a cache of another start has other model names.
pub fn encode_scan_cache(cache: &ScanCache, tiers_from_ms: Option<f64>) -> String {
    let models: IndexSet<&Arc<str>> =
        cache.values().flat_map(|entry| &entry.records).map(|record| &record.model).collect();
    let mut text = format!("{{\"version\":{USAGE_CACHE_VERSION}");
    if let Some(from_ms) = tiers_from_ms {
        text.push_str(",\"t\":");
        push_number(&mut text, from_ms);
    }
    let versions = FileApp::ALL.map(|app| format!("\"{}\":{}", app.name(), app.cache_version()));
    let _ = write!(text, ",\"fv\":{{{}}},\"models\":{},\"files\":{{", versions.join(","), json_texts(&models));
    for (index, (key, entry)) in cache.iter().enumerate() {
        let comma = if index > 0 { "," } else { "" };
        let _ = write!(text, "{comma}{}:{{\"s\":", json_text(key));
        push_number(&mut text, entry.size);
        text.push_str(",\"m\":");
        push_number(&mut text, entry.mtime_ms);
        let (offset, guard_length, guard_hash) = (entry.offset, entry.guard_length, &entry.guard_hash);
        let app = entry.app.name();
        let _ = write!(text, ",\"o\":{offset},\"gl\":{guard_length},\"gh\":\"{guard_hash}\",\"a\":\"{app}\"");
        if let Some(TailGuard { length, hash }) = &entry.tail {
            let _ = write!(text, ",\"tl\":{length},\"th\":\"{hash}\"");
        }
        let _ = write!(text, ",\"cs\":{},\"r\":[", js::stringify(&entry.state.to_value()));
        for (index, record) in entry.records.iter().enumerate() {
            text.push_str(if index > 0 { ",[" } else { "[" });
            push_number(&mut text, record.quarter);
            let _ = write!(text, ",{}", models.get_index_of(&record.model).unwrap_or_default());
            push_counts(&mut text, record.tokens);
            if let Some(key) = &record.key {
                let _ = write!(text, ",{}", json_text(key));
            }
            text.push(']');
        }
        text.push_str("]}");
    }
    text.push_str("}}");
    text
}

pub(in crate::usage) fn safe_count(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| (0.0..=MAX_SAFE_INTEGER).contains(value) && value.fract() == 0.0)
}

fn hex32(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    (text.len() == 32 && is_hex(text)).then(|| text.to_owned())
}

fn is_hex(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `None` for the whole entry when one part is not valid: a partial survivor would look warm and hide usage until the file changes.
fn decode_entry(raw: &Value, versions: Option<&Value>, models: &[Arc<str>]) -> Option<ScanEntry> {
    let app = FileApp::from_name(raw.get("a")?.as_str()?)?;
    let version = versions.and_then(|versions| versions.get(app.name())).filter(|version| !version.is_null());
    if version.map_or(Some(1.0), Value::as_f64) != Some(app.cache_version() as f64) {
        return None;
    }
    let offset = safe_count(raw.get("o")?)?;
    let guard_length =
        safe_count(raw.get("gl")?).filter(|length| *length <= GUARD_LENGTH as f64 && *length <= offset)?;
    let tail = if raw.get("th").is_some() || raw.get("tl").is_some() {
        let length = raw.get("tl")?.as_f64().filter(|length| *length == offset.min(GUARD_LENGTH as f64))?;
        Some(TailGuard { length: length as usize, hash: hex32(raw.get("th"))? })
    } else {
        None
    };
    let decode_record = |row: &Value| {
        let row = row.as_array().filter(|row| row.len() == 6 || row.len() == 7)?;
        let count = |index: usize| safe_count(&row[index]);
        Some(ScanRecord {
            quarter: count(0)?,
            model: models.get(count(1)? as usize)?.clone(),
            tokens: Tokens { uncached: count(2)?, cache_read: count(3)?, cache_write: count(4)?, output: count(5)? },
            key: match row.get(6) {
                Some(key) => Some(key.as_str()?.into()),
                None => None,
            },
        })
    };
    Some(ScanEntry {
        app,
        size: raw.get("s")?.as_f64()?,
        mtime_ms: raw.get("m")?.as_f64()?,
        offset: offset as u64,
        guard_length: guard_length as usize,
        guard_hash: hex32(raw.get("gh"))?,
        tail,
        state: app.state_from_value(raw.get("cs")?)?,
        records: raw.get("r")?.as_array()?.iter().map(decode_record).collect::<Option<_>>()?,
    })
}

/// The JSON texts of the values of an object. The last value of a repeated key counts, but each value before it must be JSON too. The caller
/// must parse the values that it gets.
fn object_items(text: &str) -> Option<IndexMap<String, &str>> {
    let (_, items) = json_items(text).filter(|(is_object, _)| *is_object)?;
    let mut values = IndexMap::with_capacity(items.len());
    for (key, value) in items {
        if let Some(replaced) = values.insert(key, value) {
            js::parse(replaced).ok()?;
        }
    }
    Some(values)
}

/// The cache of a JSON text. A text that is no JSON, or a document of another version or tier start, gives an empty cache. An entry that is
/// not valid is left out, but a `null` entry is an error, as in ASB 1.26.
pub fn decode_scan_cache(text: &str, tiers_from_ms: Option<f64>) -> io::Result<ScanCache> {
    decode_document(text, tiers_from_ms).unwrap_or_else(|| Ok(ScanCache::new()))
}

fn decode_document(text: &str, tiers_from_ms: Option<f64>) -> Option<io::Result<ScanCache>> {
    let mut document = object_items(text)?;
    let files = document.shift_remove("files");
    let document: HashMap<String, Value> =
        document.into_iter().map(|(key, value)| Some((key, js::parse(value).ok()?))).collect::<Option<_>>()?;
    let tiers = document.get("t").map(Value::as_f64);
    let models: Vec<Arc<str>> =
        document.get("models")?.as_array()?.iter().map(|model| model.as_str().map(Arc::from)).collect::<Option<_>>()?;
    if document.get("version")?.as_f64()? != USAGE_CACHE_VERSION as f64 || tiers != tiers_from_ms.map(Some) {
        return None;
    }
    let mut cache = ScanCache::new();
    let mut has_null = false;
    // One entry at a time: the values of the whole file would take many times the memory of the text.
    for (key, value) in object_items(files?)? {
        let raw = js::parse(value).ok()?;
        has_null |= raw.is_null();
        let is_key = key.len() == 64 && is_hex(&key);
        if let Some(entry) = decode_entry(&raw, document.get("fv"), &models).filter(|_| is_key) {
            cache.insert(key, Arc::new(entry));
        }
    }
    let empty_entry = || io::Error::new(ErrorKind::InvalidData, "The usage cache has an empty entry.");
    Some(if has_null { Err(empty_entry()) } else { Ok(cache) })
}

/// The bytes of a text that has the length limit of Node.js, so that a damaged file does not fill the memory.
#[derive(Default)]
struct TextBytes {
    bytes: Vec<u8>,
    /// The bytes that are no continuation byte: the text has at least this number of UTF-16 units.
    starts: usize,
}

impl TextBytes {
    fn read(&mut self, source: &mut impl Read) -> io::Result<()> {
        loop {
            let from = self.bytes.len();
            source.by_ref().take(CHUNK_BYTES as u64).read_to_end(&mut self.bytes)?;
            if self.bytes.len() == from {
                return Ok(());
            }
            self.starts += self.bytes[from..].iter().filter(|byte| **byte & 0xc0 != 0x80).count();
            if self.starts > MAX_TEXT_LENGTH || self.bytes.len() > 3 * MAX_TEXT_LENGTH {
                return Err(too_long());
            }
        }
    }

    fn into_text(self) -> io::Result<String> {
        buffer_text(&self.bytes)?;
        Ok(String::from_utf8(self.bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
    }
}

/// The text of a private gzip file. As in Node.js, a next member after the first one also counts, but nothing after a zero byte.
fn read_private_gzip(file: &str, platform: Platform) -> io::Result<Option<String>> {
    let Some(handle) = open_private_file(file, platform)? else { return Ok(None) };
    let mut rest = BufReader::with_capacity(CHUNK_BYTES, handle);
    let mut text = TextBytes::default();
    loop {
        let mut member = GzDecoder::new(rest);
        text.read(&mut member)?;
        rest = member.into_inner();
        if matches!(rest.fill_buf()?.first(), None | Some(0)) {
            return text.into_text().map(Some);
        }
    }
}

/// `file.replace(/\.gz$/, '')`: the file of an older ASB.
fn plain_file(file: &str) -> &str {
    file.strip_suffix(".gz").unwrap_or(file)
}

/// The cache on disk. A missing gzip file gives the plain file of an older ASB. An unusable file gives an empty cache; only a plain file with
/// a `null` entry is an error.
pub fn load_usage_cache(file: &str, platform: Platform, tiers_from_ms: Option<f64>) -> io::Result<ScanCache> {
    match read_private_gzip(file, platform) {
        Ok(text) => Ok(text.and_then(|text| decode_scan_cache(&text, tiers_from_ms).ok()).unwrap_or_default()),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let handle = open_private_file(plain_file(file), platform).ok().flatten();
            let text = handle.and_then(|handle| read_text_of(handle).ok()).unwrap_or_default();
            decode_scan_cache(&text, tiers_from_ms)
        }
        Err(_) => Ok(ScanCache::new()),
    }
}

/// Writes the text as gzip in slices of `CACHE_SLICE_CHARS` UTF-16 units. A pair of surrogates on the border of two slices becomes two
/// U+FFFD, as in ASB 1.26, which encodes each slice alone: both then read the same model name.
fn write_gzip(text: &str, output: &mut impl Write) -> io::Result<()> {
    let mut encoder = GzEncoder::new(output, Compression::default());
    let (mut start, mut units) = (0, 0);
    for (at, char) in text.char_indices() {
        units += char.len_utf16();
        if units < CACHE_SLICE_CHARS {
            continue;
        }
        let is_split = units > CACHE_SLICE_CHARS;
        let end = if is_split { at } else { at + char.len_utf8() };
        encoder.write_all(&text.as_bytes()[start..end])?;
        if is_split {
            encoder.write_all("\u{fffd}\u{fffd}".as_bytes())?;
        }
        start = at + char.len_utf8();
        units -= CACHE_SLICE_CHARS;
    }
    encoder.write_all(&text.as_bytes()[start..])?;
    encoder.finish().map(drop)
}

/// The plain file of an older ASB goes only after a successful save.
pub fn save_usage_cache(
    file: &str,
    cache: &ScanCache,
    platform: Platform,
    tiers_from_ms: Option<f64>,
) -> io::Result<()> {
    let text = encode_scan_cache(cache, tiers_from_ms);
    write_private_file(file, platform, |handle| write_gzip(&text, handle))?;
    remove_file(plain_file(file))
}

pub const USAGE_SESSIONS_VERSION: i64 = 1;
pub const MAX_SESSION_PARTS: usize = 500_000;
const DATABASE_APPS: [&str; 3] = ["opencode", "antigravity", "mcode"];

/// The JSON text of the session parts of the last completed scan: the app, model, and session ID strings once each, then per part their indexes,
/// the quarter hour, and the four token counts. No title, path, or transcript text. The engine compares it with the last saved text.
/// A part with no session is left out.
pub fn encode_usage_sessions(parts: &[Part]) -> String {
    let parts: Vec<_> = parts.iter().filter_map(|part| Some((part, part.session.as_ref()?))).collect();
    let apps: IndexSet<&Arc<str>> = parts.iter().map(|(part, _)| &part.app).collect();
    let models: IndexSet<&Arc<str>> = parts.iter().map(|(part, _)| &part.model).collect();
    let sessions: IndexSet<&Arc<str>> = parts.iter().map(|(_, session)| *session).collect();
    let index = |list: &IndexSet<&Arc<str>>, text: &Arc<str>| list.get_index_of(text).unwrap_or_default();
    let mut text = format!(
        "{{\"version\":{USAGE_SESSIONS_VERSION},\"apps\":{},\"models\":{},\"sessions\":{},\"parts\":[",
        json_texts(&apps),
        json_texts(&models),
        json_texts(&sessions)
    );
    for (at, (part, session)) in parts.iter().enumerate() {
        let comma = if at > 0 { "," } else { "" };
        let (app, model) = (index(&apps, &part.app), index(&models, &part.model));
        let _ = write!(text, "{comma}[{app},{model},{},", index(&sessions, session));
        push_number(&mut text, (part.at_ms / QUARTER_HOUR_MS).floor());
        push_counts(&mut text, part.tokens);
        text.push(']');
    }
    text.push_str("]}");
    text
}

/// The parts of a valid file, else `None`.
pub fn decode_usage_sessions(text: &str) -> Option<Vec<Part>> {
    let mut document = object_items(text)?;
    let rows = document.shift_remove("parts")?;
    let document: HashMap<String, Value> =
        document.into_iter().map(|(key, value)| Some((key, js::parse(value).ok()?))).collect::<Option<_>>()?;
    if document.get("version")?.as_f64()? != USAGE_SESSIONS_VERSION as f64 {
        return None;
    }
    let list = |name: &str, is_valid: fn(&str) -> bool| -> Option<Vec<Arc<str>>> {
        let items = document.get(name)?.as_array().filter(|items| items.len() <= MAX_SESSION_PARTS)?;
        items.iter().map(|item| item.as_str().filter(|text| is_valid(text)).map(Arc::from)).collect()
    };
    let apps = list("apps", |app| FileApp::from_name(app).is_some() || DATABASE_APPS.contains(&app))?;
    let models = list("models", |model| js::utf16_len(model) <= 300)?;
    let sessions = list("sessions", |session| js::utf16_len(session) <= 300 && !session.is_empty())?;
    let (_, rows) = json_items(rows).filter(|(is_object, rows)| !is_object && rows.len() <= MAX_SESSION_PARTS)?;
    let decode_part = |row: &str| {
        let row = js::parse(row).ok()?;
        let row = row.as_array().filter(|row| row.len() == 8)?;
        let item = |list: &[Arc<str>], at: usize| list.get(safe_count(&row[at])? as usize).cloned();
        let count = |at: usize| row[at].as_f64().filter(|count| *count >= 0.0);
        Some(Part {
            app: item(&apps, 0)?,
            model: item(&models, 1)?,
            session: Some(item(&sessions, 2)?),
            at_ms: safe_count(&row[3])? * QUARTER_HOUR_MS,
            tokens: Tokens { uncached: count(4)?, cache_read: count(5)?, cache_write: count(6)?, output: count(7)? },
            key: None,
        })
    };
    rows.into_iter().map(|(_, row)| decode_part(row)).collect()
}

/// Saves the text of `encode_usage_sessions`.
pub fn save_usage_sessions(file: &str, encoded_sessions: &str, platform: Platform) -> io::Result<()> {
    write_private_file(file, platform, |handle| write_gzip(encoded_sessions, handle))
}

/// A missing, damaged, or invalid file gives `None`.
pub fn load_usage_sessions(file: &str, platform: Platform) -> Option<Vec<Part>> {
    decode_usage_sessions(&read_private_gzip(file, platform).ok()??)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_has_the_length_limit_of_node_and_a_source_without_an_end_is_an_error() {
        let read = |mut source: io::Take<io::Repeat>| {
            let mut text = TextBytes::default();
            text.read(&mut source).and_then(|()| text.into_text()).map(|text| text.len())
        };
        assert_eq!(read(io::repeat(b' ').take(MAX_TEXT_LENGTH as u64)).unwrap(), MAX_TEXT_LENGTH);
        assert!(read(io::repeat(b' ').take(MAX_TEXT_LENGTH as u64 + 1)).is_err());
        assert!(read(io::repeat(b' ').take(u64::MAX)).is_err());
    }
}
