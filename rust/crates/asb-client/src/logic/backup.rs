//! The daily backup, the export, and the import of the usage: the engine status, the texts, and the files.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use asb_core::js::{self, LocalFields};
use asb_core::process::random_hex;
use asb_core::safe_file::TemporaryFile;
use serde::Deserialize;
use serde_json::{Value, json};

use super::layout_file::system_number;
use super::py;
use super::py::time::{local_day, local_time, next_midnight_ms};

const USAGE_IMPORT_LIMIT: u64 = 64 * 1024 * 1024;
const NOT_AN_EXPORT: &str = "This file is not an ASB usage export.";
const TOO_LARGE: &str = "The file is too large for an ASB usage export.";

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupFile {
    pub name: String,
    pub bytes: u64,
    pub modified_at_ms: f64,
}

/// The backup that `POST /api/usage/backup/now` made
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct BackupMade {
    pub name: String,
    pub machines: u64,
    pub hours: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct BackupError {
    pub message: String,
}

/// The status of `GET /api/usage/backup`
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupStatus {
    pub enabled: bool,
    /// `HH:MM`
    pub time: String,
    /// The number of files that ASB keeps, 1 to 30
    pub keep: u32,
    pub folder: String,
    pub path: String,
    pub default_path: String,
    pub next_at_ms: Option<f64>,
    #[serde(rename = "running")]
    pub is_running: bool,
    pub files: Vec<BackupFile>,
    pub last_error: Option<BackupError>,
    pub made: Option<BackupMade>,
}

fn date_text(at: &LocalFields) -> String {
    py::strftime("%Y-%m-%d", at)
}

fn clock_text(at: &LocalFields) -> String {
    py::strftime("%H:%M", at)
}

/// The time of a backup file
pub fn backup_when(ms: f64, now_ms: f64) -> String {
    let at = local_time(ms);
    let clock = clock_text(&at);
    match local_day(now_ms) - local_day(ms) {
        0 => format!("Today at {clock}"),
        1 => format!("Yesterday at {clock}"),
        _ => format!("{} {clock}", date_text(&at)),
    }
}

pub fn backup_size(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    match bytes {
        ..1024 => format!("{bytes} bytes"),
        1024..MIB => format!("{} KB", py::round_half_even(bytes as f64 / 1024.0)),
        _ => format!("{:.1} MB", bytes as f64 / MIB as f64),
    }
}

pub fn backup_next_text(status: &BackupStatus, now_ms: f64) -> String {
    if !status.enabled {
        return "Daily backup is off.".into();
    }
    if status.is_running {
        return "A backup is running…".into();
    }
    let Some(next) = status.next_at_ms.filter(|next| *next > now_ms) else {
        return "Next backup: in a few minutes.".into();
    };
    let at = local_time(next);
    let day = match local_day(next) - local_day(now_ms) {
        0 => "today at".into(),
        1 => "tomorrow at".into(),
        _ => date_text(&at),
    };
    format!("Next backup: {day} {}.", clock_text(&at))
}

/// Milliseconds until the Usage page reads the backup status again: 5 s after the next backup, or 1 s after local midnight. A late backup (the
/// engine was off, or the backup failed) is read again every 60 s, not every second.
pub fn backup_refresh_delay(next_at_ms: f64, now_ms: f64) -> u64 {
    let midnight = next_midnight_ms(now_ms);
    let after = if next_at_ms + 5000.0 > now_ms { next_at_ms + 5000.0 } else { now_ms + 60_000.0 };
    ((midnight + 1000.0).min(after) - now_ms).max(1000.0) as u64
}

pub fn backup_error_text(status: &BackupStatus) -> String {
    status.last_error.as_ref().map_or(String::new(), |error| format!("Last backup failed: {}", error.message))
}

/// `1 machine`, `1,234 machines`
pub fn count_text(count: u64, word: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{} {word}{plural}", py::group_thousands(&count.to_string()))
}

pub fn backup_made_text(machines: u64, hours: u64, file_name: &str) -> String {
    format!("Saved the usage of {} ({}) to {file_name}.", count_text(machines, "machine"), count_text(hours, "hour"))
}

/// The reply of `POST /api/usage/import`
#[derive(Deserialize)]
struct ImportReply {
    machines: Vec<ImportedMachine>,
}

/// A machine that an import changed
#[derive(Deserialize)]
struct ImportedMachine {
    name: String,
    /// The count of its hours
    hours: u64,
}

fn usage_import_text(machines: &[ImportedMachine]) -> String {
    if machines.is_empty() {
        return "Imported the usage of 0 machines.".into();
    }
    let names = machines.iter().map(|machine| format!("{} ({})", machine.name, count_text(machine.hours, "hour")));
    let names = names.collect::<Vec<_>>().join(", ");
    format!("Imported the usage of {}: {names}.", count_text(machines.len() as u64, "machine"))
}

/// The body of `POST /api/usage/backup` that saves the settings
pub fn backup_settings_body(enabled: bool, hour: u32, minute: u32, keep: u32, folder: &str) -> Value {
    json!({ "enabled": enabled, "time": format!("{hour:02}:{minute:02}"), "keep": keep, "folder": folder })
}

pub fn usage_export_name(now_ms: f64) -> String {
    format!("asb-usage-{}.json", date_text(&local_time(now_ms)))
}

/// `os.path.basename(path)`: empty for a path with a separator at its end
fn file_name(path: &Path) -> String {
    path.to_string_lossy().rsplit(std::path::is_separator).next().unwrap_or_default().into()
}

/// `error.strerror or "an error"`
fn system_text(error: &io::Error) -> String {
    let Some(number) = system_number(error) else { return "an error".into() };
    // Python shows the texts of the C library when it cannot open a file on Windows.
    match io::Error::from_raw_os_error(number).kind() {
        io::ErrorKind::NotFound if cfg!(windows) => "No such file or directory".into(),
        io::ErrorKind::PermissionDenied if cfg!(windows) => "Permission denied".into(),
        _ => py::locale::strerror(number),
    }
}

/// Saves the usage export of the engine to the path. An error is the text for the user. `request` sends the route and gives the bytes of the reply,
/// and the file gets the same bytes. It runs in a background thread.
pub fn export_usage_file(request: impl FnOnce(&str) -> Result<Vec<u8>, String>, path: &Path) -> Result<String, String> {
    let data = request("/api/usage/export")?;
    let document = py::json_of_bytes(&data).unwrap_or_default();
    let records = |machine: &Value| machine.as_object()?.get("records")?.as_array().map(Vec::len);
    let machines = document.get("machines").and_then(Value::as_array);
    let hours: Option<Vec<usize>> = machines.and_then(|machines| machines.iter().map(records).collect());
    let Some(hours) = hours.filter(|_| document.get("format").and_then(Value::as_str) == Some("asb-usage-export"))
    else {
        return Err("This ASB engine gave an invalid usage export.".into());
    };
    let name = file_name(path);
    let mut temporary = OsString::from(path);
    temporary.push(format!(".{}.tmp", random_hex(6)));
    write_export(path, temporary.into(), &data)
        .map_err(|error| format!("Cannot save {name}: {}.", system_text(&error)))?;
    Ok(backup_made_text(hours.len() as u64, hours.iter().sum::<usize>() as u64, &name))
}

/// The folder is one of the user, so ASB deletes a temporary file only when it made it. `safe_file::write_atomic` always deletes that name.
fn write_export(path: &Path, temporary: PathBuf, data: &[u8]) -> io::Result<()> {
    TemporaryFile::create(temporary, 0o600, |file| file.write_all(data))?.rename_to(path)
}

/// Sends the usage export at the path to the engine. An error is the text for the user. `request` posts the body to the route and gives the reply.
/// It runs in a background thread.
pub fn import_usage_file(
    request: impl FnOnce(&str, Vec<u8>) -> Result<Value, String>,
    path: &Path,
) -> Result<String, String> {
    let unreadable = |_| format!("Cannot read {}.", file_name(path));
    let mut data = Vec::new();
    if fs::metadata(path).map_err(unreadable)?.len() > USAGE_IMPORT_LIMIT {
        return Err(TOO_LARGE.into());
    }
    let file = File::open(path).map_err(unreadable)?;
    file.take(USAGE_IMPORT_LIMIT + 1).read_to_end(&mut data).map_err(unreadable)?;
    if data.len() as u64 > USAGE_IMPORT_LIMIT {
        return Err(TOO_LARGE.into());
    }
    // The engine gets the bytes of the file, without a byte order mark.
    if data.starts_with(b"\xef\xbb\xbf") {
        data.drain(..3);
    }
    let document = std::str::from_utf8(&data).ok().and_then(|text| js::parse(text).ok());
    // A number that `serde_json` cannot hold (1e400) is an object of `js::parse` too.
    if !document.is_some_and(|document| document.is_object() && js::is_object(&document)) {
        return Err(NOT_AN_EXPORT.into());
    }
    let result = request("/api/usage/import", data)?;
    let reply = serde_json::from_value::<ImportReply>(result);
    reply.map(|reply| usage_import_text(&reply.machines)).map_err(|_| "The usage import response is not valid.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A part of `test_export_usage_file_writes_through_a_private_temporary_file`
    #[test]
    fn a_file_with_the_temporary_name_stays() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("collision.json");
        let temporary = folder.path().join("collision.json.abcdef123456.tmp");
        fs::write(&temporary, "keep this file").unwrap();
        let error = write_export(&path, temporary.clone(), b"{}").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&temporary).unwrap(), "keep this file");
        assert!(!path.exists());
        fs::remove_file(&temporary).unwrap();
        write_export(&path, temporary.clone(), b"{}").unwrap();
        assert!(!temporary.exists() && fs::read_to_string(&path).unwrap() == "{}");
    }
}
