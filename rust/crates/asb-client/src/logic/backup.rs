//! The daily backup, the export, and the import of the usage: the engine status, the texts, and the files.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use asb_core::js::LocalFields;
use asb_core::process::random_hex;
use asb_core::safe_file::TemporaryFile;
use serde_json::{Value, json};

use super::cards::times::local_time;
use super::layout_file::system_number;
use super::py;
use super::py::time::{datetime_at, local_day, next_midnight_ms};
use super::row::{BadReply, Row};
use super::usage::number::Number;

const USAGE_IMPORT_LIMIT: u64 = 64 * 1024 * 1024;
const NOT_AN_EXPORT: &str = "This file is not an ASB usage export.";
const TOO_LARGE: &str = "The file is too large for an ASB usage export.";

#[derive(Clone, Debug, PartialEq)]
pub struct BackupFile {
    pub name: String,
    pub date: String,
    /// The size of a damaged file, as the engine writes it, can be larger than an `i64`.
    pub bytes: i128,
    /// So can its time.
    pub modified_at_ms: f64,
}

/// The backup that `POST /api/usage/backup` made
#[derive(Clone, Debug, PartialEq)]
pub struct BackupMade {
    pub name: String,
    pub path: String,
    pub machines: i128,
    pub hours: i128,
}

/// The status of `GET /api/usage/backup`
#[derive(Clone, Debug, PartialEq)]
pub struct BackupStatus {
    pub enabled: bool,
    /// `HH:MM`
    pub time: String,
    /// The number of files that ASB keeps, 1 to 30
    pub keep: i64,
    pub folder: String,
    pub path: String,
    pub default_path: String,
    pub next_at_ms: Option<i128>,
    pub is_running: bool,
    pub files: Vec<BackupFile>,
    pub last_error: Option<String>,
    pub made: Option<BackupMade>,
}

/// The object when it has these keys and no other one
fn exact<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Row> {
    value.as_object().filter(|row| row.len() == keys.len() && keys.iter().all(|key| row.contains_key(*key)))
}

fn text(row: &Row, key: &str) -> Option<String> {
    row.get(key)?.as_str().map(str::to_owned)
}

fn whole(row: &Row, key: &str) -> Option<i128> {
    match Number::of(row.get(key)?)? {
        Number::Int(whole) => Some(whole),
        Number::Float(_) => None,
    }
}

fn whole_ms(row: &Row, key: &str) -> Option<f64> {
    row.get(key).filter(|value| py::is_int(value)).and_then(py::float_of)
}

/// `null` is `Some(None)`, and a value of another kind is `None`.
fn nullable<T>(value: &Value, read: impl FnOnce(&Value) -> Option<T>) -> Option<Option<T>> {
    if value.is_null() { Some(None) } else { read(value).map(Some) }
}

fn is_clock(text: &str) -> bool {
    let [h1, h2, b':', m1, m2] = text.as_bytes() else { return false };
    let is_hour = matches!((h1, h2), (b'0' | b'1', b'0'..=b'9') | (b'2', b'0'..=b'3'));
    is_hour && matches!((m1, m2), (b'0'..=b'5', b'0'..=b'9'))
}

impl BackupStatus {
    /// `None` for each other object, for example the error of an engine without backups.
    pub fn read(value: &Value) -> Option<Self> {
        let status = value.as_object()?;
        let known =
            ["enabled", "time", "keep", "folder", "path", "defaultPath", "nextAtMs", "running", "files", "lastError"];
        if status.keys().any(|key| key != "made" && !known.contains(&key.as_str())) {
            return None;
        }
        let file = |value: &Value| {
            let file = exact(value, &["name", "date", "bytes", "modifiedAtMs"])?;
            Some(BackupFile {
                name: text(file, "name")?,
                date: text(file, "date")?,
                bytes: whole(file, "bytes")?,
                modified_at_ms: whole_ms(file, "modifiedAtMs")?,
            })
        };
        let error = |value: &Value| {
            let error = exact(value, &["atMs", "message"])?;
            whole_ms(error, "atMs")?;
            text(error, "message")
        };
        let made = |value: &Value| {
            let made = exact(value, &["name", "path", "machines", "hours"])?;
            Some(BackupMade {
                name: text(made, "name")?,
                path: text(made, "path")?,
                machines: whole(made, "machines")?,
                hours: whole(made, "hours")?,
            })
        };
        Some(Self {
            enabled: status.get("enabled")?.as_bool()?,
            time: text(status, "time").filter(|time| is_clock(time))?,
            keep: whole(status, "keep").filter(|keep| (1..=30).contains(keep))? as i64,
            folder: text(status, "folder")?,
            path: text(status, "path")?,
            default_path: text(status, "defaultPath")?,
            next_at_ms: nullable(status.get("nextAtMs")?, |_| whole(status, "nextAtMs"))?,
            is_running: status.get("running")?.as_bool()?,
            files: status.get("files")?.as_array()?.iter().map(file).collect::<Option<_>>()?,
            last_error: nullable(status.get("lastError")?, error)?,
            made: match status.get("made") {
                Some(value) => Some(made(value)?),
                None => None,
            },
        })
    }
}

fn date_text(at: &LocalFields) -> String {
    py::strftime("%Y-%m-%d", at)
}

fn clock_text(at: &LocalFields) -> String {
    py::strftime("%H:%M", at)
}

/// The time of a backup file. An error for an impossible one.
pub fn backup_when(ms: f64, now_ms: f64) -> Result<String, BadReply> {
    let at = datetime_at(ms)?;
    let clock = clock_text(&at);
    Ok(match local_day(now_ms)? - local_day(ms)? {
        0 => format!("Today at {clock}"),
        1 => format!("Yesterday at {clock}"),
        _ => format!("{} {clock}", date_text(&at)),
    })
}

pub fn backup_size(bytes: i128) -> String {
    const MIB: i128 = 1024 * 1024;
    match bytes {
        ..1024 => format!("{bytes} bytes"),
        1024..MIB => format!("{} KB", py::round_half_even(bytes as f64 / 1024.0)),
        _ => format!("{:.1} MB", bytes as f64 / MIB as f64),
    }
}

pub fn backup_next_text(status: &BackupStatus, now_ms: f64) -> Result<String, BadReply> {
    if !status.enabled {
        return Ok("Daily backup is off.".into());
    }
    if status.is_running {
        return Ok("A backup is running…".into());
    }
    let Some(next) = status.next_at_ms.map(|next| next as f64).filter(|next| *next > now_ms) else {
        return Ok("Next backup: in a few minutes.".into());
    };
    let at = datetime_at(next)?;
    let day = match local_day(next)? - local_day(now_ms)? {
        0 => "today at".into(),
        1 => "tomorrow at".into(),
        _ => date_text(&at),
    };
    Ok(format!("Next backup: {day} {}.", clock_text(&at)))
}

/// Milliseconds until the Usage page reads the backup status again: 5 s after the next backup, or 1 s after local midnight. A late backup (the
/// engine was off, or the backup failed) is read again every 60 s, not every second.
pub fn backup_refresh_delay(next_at_ms: f64, now_ms: f64) -> Result<i64, BadReply> {
    let midnight = next_midnight_ms(&datetime_at(now_ms)?)?;
    let after = if next_at_ms + 5000.0 > now_ms { next_at_ms + 5000.0 } else { now_ms + 60_000.0 };
    Ok(((midnight + 1000.0).min(after) - now_ms).max(1000.0) as i64)
}

pub fn backup_error_text(status: &BackupStatus) -> String {
    status.last_error.as_ref().map_or(String::new(), |message| format!("Last backup failed: {message}"))
}

/// `1 machine`, `1,234 machines`
pub fn count_text(count: i128, word: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{} {word}{plural}", py::group_thousands(&count.to_string()))
}

pub fn backup_made_text(machines: i128, hours: i128, file_name: &str) -> String {
    format!("Saved the usage of {} ({}) to {file_name}.", count_text(machines, "machine"), count_text(hours, "hour"))
}

/// A machine that an import changed: its name and the count of its hours
type ImportedMachine = (String, i128);

fn usage_import_text(machines: &[ImportedMachine]) -> String {
    if machines.is_empty() {
        return "Imported the usage of 0 machines.".into();
    }
    let names = machines.iter().map(|(name, hours)| format!("{name} ({})", count_text(*hours, "hour")));
    let names = names.collect::<Vec<_>>().join(", ");
    format!("Imported the usage of {}: {names}.", count_text(machines.len() as i128, "machine"))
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

/// Saves the usage export of the engine to the path. An error is the text for the user. `request` sends the route and gives the reply in the form
/// of [`py::json_loads_lossless`]: the file has each number and text of the engine. It runs in a background thread.
pub fn export_usage_file(request: impl FnOnce(&str) -> Result<Value, String>, path: &Path) -> Result<String, String> {
    let document = request("/api/usage/export")?;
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
    write_export(path, temporary.into(), &py::json_dumps_compact_lossless(&document))
        .map_err(|error| format!("Cannot save {name}: {}.", system_text(&error)))?;
    Ok(backup_made_text(hours.len() as i128, hours.iter().sum::<usize>() as i128, &name))
}

/// The folder is one of the user, so ASB deletes a temporary file only when it made it. `safe_file::write_atomic` always deletes that name.
fn write_export(path: &Path, temporary: PathBuf, document: &str) -> io::Result<()> {
    TemporaryFile::create(temporary, 0o600, |file| file.write_all(document.as_bytes()))?.rename_to(path)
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
    // A number that `serde_json` cannot hold is an object too.
    let is_object = |document: &Value| document.is_object() && py::float_of(document).is_none();
    let document = py::json_loads_bytes_lossless(&data).ok().filter(is_object).ok_or(NOT_AN_EXPORT)?;
    drop(data);
    let result = request("/api/usage/import", py::json_dumps_lossless(&document).into_bytes())?;
    let machine = |machine: &Value| {
        let machine = machine.as_object()?;
        text(machine, "machineId")?;
        Some((text(machine, "name")?, whole(machine, "hours")?))
    };
    let machines = result.get("machines").and_then(Value::as_array);
    let machines: Option<Vec<ImportedMachine>> = machines.and_then(|machines| machines.iter().map(machine).collect());
    machines
        .map(|machines| usage_import_text(&machines))
        .ok_or_else(|| "The usage import response is not valid.".into())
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
        let error = write_export(&path, temporary.clone(), "{}").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&temporary).unwrap(), "keep this file");
        assert!(!path.exists());
        fs::remove_file(&temporary).unwrap();
        write_export(&path, temporary.clone(), "{}").unwrap();
        assert!(!temporary.exists() && fs::read_to_string(&path).unwrap() == "{}");
    }
}
