//! The made-up claude.ai cache of the Claude app, as the baseline tests write it.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};

use asb_core::claude::remote::{RemoteLoad, RemoteReader};
use asb_core::js;
use asb_core::platform::Platform::Linux;
use asb_core::reader::FileScan;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};
use tempfile::TempDir;

use crate::part_claude::fixture::{set_file_time, with};
use crate::support::at;

/// 2026-10-07T14:00:00Z
pub const NOW: i64 = 1_791_381_600_000;
pub const LIST: &str = "1/0/https://claude.ai/v1/code/sessions?limit=100";
pub const WATCH: &str = "1/0/https://claude.ai/v1/code/sessions/watch";
const FINAL_MAGIC: u64 = 0xf4fa_6f45_970d_41d8;

pub fn iso(at_ms: i64) -> String {
    js::to_iso_string(at_ms as f64).unwrap()
}

pub fn cursor(at_ms: i64) -> String {
    BASE64_STANDARD.encode((i128::from(at_ms) * 1_000_000).to_string())
}

/// The key of a watch that goes on from this cursor.
pub fn watch_after(at_ms: i64) -> String {
    format!("{WATCH}?resume_token={}", asb_core::uri::encode_component(&cursor(at_ms)))
}

pub fn row(id: &str, extra: Value) -> Value {
    let row = json!({
        "id": id, "title": "Remote task", "created_at": iso(NOW - 10_000), "updated_at": iso(NOW),
        "last_event_at": iso(NOW), "environment_kind": "bridge", "connection_status": "connected",
        "status": "active", "worker_status": "running", "unread": true,
    });
    with(row, extra)
}

pub fn frame(event: &str, data: &Value, id: &str) -> String {
    let id = if id.is_empty() { String::new() } else { format!("id: {id}\n") };
    format!("event: {event}\n{id}data: {data}\n\n")
}

pub fn sync(at_ms: i64) -> String {
    frame("sync", &json!({}), &cursor(at_ms))
}

pub fn watch(rows: &[Value], at_ms: i64) -> String {
    let rows: String = rows.iter().map(|row| frame("added", row, "")).collect();
    rows + &sync(at_ms)
}

pub fn list(rows: &[Value], at_ms: i64) -> String {
    json!({ "data": rows, "resume_token": cursor(at_ms) }).to_string()
}

pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// The parts of the header that a test changes.
#[derive(Clone, Copy)]
pub struct Header {
    pub magic: u64,
    pub version: u32,
}

impl Default for Header {
    fn default() -> Self {
        Self { magic: 0xfcfb_6d1b_a772_5c30, version: 5 }
    }
}

pub fn header(key: &str, Header { magic, version }: Header) -> Vec<u8> {
    let mut bytes = magic.to_le_bytes().to_vec();
    bytes.extend(version.to_le_bytes());
    bytes.extend((key.len() as u32).to_le_bytes());
    bytes.extend([0; 8]);
    bytes.extend(key.as_bytes());
    bytes
}

/// An entry that the app closed.
pub fn closed_entry(key: &str, body: &str) -> Vec<u8> {
    let headers = b"HTTP/1.1 200 OK\0set-cookie: forbidden-cookie\0authorization: forbidden-token\0";
    let mut bytes = header(key, Header::default());
    bytes.extend(gzip(body.as_bytes()));
    bytes.extend(FINAL_MAGIC.to_le_bytes());
    bytes.extend([0; 16]);
    bytes.extend(headers);
    bytes.extend([7; 32]);
    bytes.extend(FINAL_MAGIC.to_le_bytes());
    bytes.extend(2_u32.to_le_bytes());
    bytes.extend([0; 4]);
    bytes.extend((headers.len() as u32).to_le_bytes());
    bytes.extend([0; 4]);
    bytes
}

/// An entry to which the app still writes.
pub fn open_entry(key: &str, body: &str) -> Vec<u8> {
    let body = gzip(body.as_bytes());
    let mut bytes = header(key, Header::default());
    bytes.extend(&body[..body.len() - 8]);
    bytes.extend([0; 4096]);
    bytes
}

pub fn entry_name(key: &str) -> String {
    let digest = Sha1::digest(key);
    let name: String = digest[..8].iter().rev().map(|byte| format!("{byte:02x}")).collect();
    format!("{name}_0")
}

/// Gives a folder a time that it did not have before: two changes in one clock tick of the file system keep the time, and a reader then sees no new file.
pub fn mark_folder_change(folder: &str) {
    static CHANGES: AtomicI64 = AtomicI64::new(1);
    let at_ms = NOW + 1000 * CHANGES.fetch_add(1, Ordering::Relaxed);
    crate::support::set_modified(folder, crate::support::time_from_ms(at_ms as f64)).unwrap();
}

/// `write` makes or replaces `file`. A new file changes the folder.
pub fn write_in_folder(file: &str, write: impl FnOnce()) {
    let is_new = !Path::new(file).exists();
    write();
    if is_new {
        mark_folder_change(asb_core::path::dirname(file));
    }
}

/// An app folder with a claude.ai cache, and one reader.
pub struct Cache {
    pub folder: TempDir,
    pub reader: RemoteReader,
}

impl Cache {
    pub fn new() -> Self {
        let cache = Self { folder: TempDir::new().unwrap(), reader: RemoteReader::default() };
        fs::create_dir_all(cache.root()).unwrap();
        cache
    }

    pub fn app_dir(&self) -> &str {
        self.folder.path().to_str().unwrap()
    }

    pub fn root(&self) -> String {
        at(&self.folder, "Cache/Cache_Data")
    }

    pub fn path(&self, key: &str) -> String {
        at(self.root(), &entry_name(key))
    }

    pub fn write(&self, key: &str, bytes: &[u8], mtime_ms: i64) -> String {
        let file = self.path(key);
        write_in_folder(&file, || fs::write(&file, bytes).unwrap());
        set_file_time(&file, mtime_ms as f64);
        file
    }

    pub fn put(&self, key: &str, body: &str, mtime_ms: i64) -> String {
        self.write(key, &closed_entry(key, body), mtime_ms)
    }

    pub fn load_scan(&self, scan: &FileScan, now_ms: i64) -> RemoteLoad {
        self.reader.load(self.app_dir(), Linux, scan, now_ms as f64).unwrap()
    }

    pub fn load(&self, now_ms: i64) -> RemoteLoad {
        self.load_scan(&FileScan::untrusted(), now_ms)
    }
}

pub fn ids(load: &RemoteLoad) -> Vec<&str> {
    load.threads.iter().map(|thread| thread.external_id.as_str()).collect()
}
