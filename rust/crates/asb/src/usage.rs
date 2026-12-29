//! `asb usage export|import|backup` CLI (port of `scripts/asb-usage.mjs`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::process::error_code;
use asb_core::program;
use asb_core::runtime_text::{self, SystemCall as _, uninterrupted};
use asb_core::safe_file::close_file;
use asb_engine::instance::{RequestOptions, read_service_runtime, request_instance};
use indexmap::IndexMap;

const USAGE: &str = "Usage: asb usage export <file> | import <file> | backup [now | on | off] [--time HH:MM] [--keep N] [--folder <path>|default]";
const NO_BACKUPS: &str = "This ASB engine has no usage backups. Update ASB, then start it again.";
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
const MINUTE: Duration = Duration::from_secs(60);

/// Options for `main` of `asb usage`.
pub struct UsageOptions<'a> {
    pub env: &'a Env,
    /// Its error counts only when a command asks the engine.
    pub home: Result<&'a str, &'a str>,
    pub platform: Platform,
    pub print: &'a dyn Fn(&str),
    pub print_error: &'a dyn Fn(&str),
    /// Optional clock override (`Date.now()`) for deterministic tests.
    pub now_ms: Option<i64>,
    /// Optional working directory override for resolving relative `--folder` paths.
    pub cwd: Option<&'a str>,
}

impl<'a> UsageOptions<'a> {
    pub fn new(env: &'a Env, home: &'a str, platform: Platform) -> Self {
        Self {
            env,
            home: Ok(home),
            platform,
            print: &|line| program::write_stdout(&format!("{line}\n")),
            print_error: &|line| program::write_stderr(&format!("{line}\n")),
            now_ms: None,
            cwd: None,
        }
    }
}

/// Formats an integer with `en-US` thousands commas (`value.toLocaleString('en-US')`).
pub fn format_number_en_us(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(negative));
    if negative {
        out.push('-');
    }
    let len = digits.len();
    for (index, byte) in digits.bytes().enumerate() {
        if index > 0 && (len - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(char::from(byte));
    }
    out
}

fn format_f64_en_us(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value >= i64::MIN as f64 && value <= i64::MAX as f64 {
        return format_number_en_us(value as i64);
    }
    js::number_text(value)
}

fn plural(value: f64, word: &str) -> String {
    let suffix = if value == 1.0 { "" } else { "s" };
    format!("{} {word}{suffix}", format_f64_en_us(value))
}

/// Formats a Unix millisecond timestamp in local time as `YYYY-MM-DD HH:MM`.
pub fn format_stamp(ms: f64) -> String {
    if !ms.is_finite() {
        return "NaN-NaN-NaN NaN:NaN".to_owned();
    }
    let Some(fields) = js::local_fields(ms.trunc() as i64) else {
        return "NaN-NaN-NaN NaN:NaN".to_owned();
    };
    format!("{}-{:02}-{:02} {:02}:{:02}", fields.year, fields.month + 1, fields.day, fields.hours, fields.minutes)
}

/// Formats a byte count matching `scripts/asb-usage.mjs:49` (keeping the 1024 KB boundary fault and JS `toFixed(1)` half-up).
pub fn format_size(bytes: f64) -> String {
    if bytes < 1024.0 {
        return plural(bytes, "byte");
    }
    if bytes < (1024 * 1024) as f64 {
        let kb = (bytes / 1024.0 + 0.5).floor() as i64;
        return format!("{kb} KB");
    }
    // `toFixed(1)` rounds a half up.
    let tenths = (bytes as u64 * 10 + 524_288) / 1_048_576;
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

async fn request_json(
    options: &UsageOptions<'_>,
    route: &str,
    request: RequestOptions,
    not_found: Option<&str>,
) -> Result<Lossless, String> {
    let runtime = read_service_runtime(options.env, options.platform, options.home?);
    let runtime = runtime.ok_or("ASB is not running. Start it: asb engine start.")?;
    let reply = request_instance(&runtime, route, request).await.map_err(|error| error.message)?;
    match (reply.status_code, not_found, reply.body.get("error")) {
        (200, ..) => Ok(reply.body),
        (404, Some(message), _) => Err(message.into()),
        (_, _, Some(Lossless::String(message))) => Err(message.to_string_lossy()),
        (status, ..) => Err(format!("ASB returned HTTP {status}.")),
    }
}

fn write_new_file(file: &str, bytes: &[u8]) -> io::Result<()> {
    let mut open = OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut handle = open.open(file).with_path("open", file)?;
    let written = handle.write_all(bytes).with_call("write");
    let closed = close_file(handle);
    written.and(closed)
}

// shortcut: export and import hold the document as values, about 1.4 GB for 60 MB (900,000 hours); read it as a stream when a ledger comes near that.
async fn export_usage(file: &str, options: &UsageOptions<'_>) -> Result<(), String> {
    // Baseline bug (`scripts/asb-usage.mjs:27`): any stat error other than ENOENT prints `<file> exists. Choose a new file name.`.
    let exists_or_other_error = match uninterrupted(|| fs::metadata(file)) {
        Ok(_) => true,
        Err(error) => error_code(&error) != "ENOENT",
    };
    if exists_or_other_error {
        return Err(format!("{file} exists. Choose a new file name."));
    }
    let request = RequestOptions { timeout: MINUTE, max_bytes: MAX_BYTES, ..RequestOptions::default() };
    let document = request_json(options, "/api/usage/export", request, None).await?;
    write_new_file(file, js::stringify_lossless(&document).as_bytes()).map_err(|error| error.to_string())?;
    let Some(Lossless::Array(machines)) = document.get("machines") else {
        return Err("Cannot read properties of undefined (reading 'reduce')".into());
    };
    let mut hours = 0;
    for machine in machines {
        let Some(Lossless::Array(records)) = machine.get("records") else {
            return Err("Cannot read properties of undefined (reading 'length')".into());
        };
        hours += records.len();
    }
    (options.print)(&format!(
        "Saved the usage of {} ({}) to {file}.",
        plural(machines.len() as f64, "machine"),
        plural(hours as f64, "hour"),
    ));
    Ok(())
}

async fn import_usage(file: &str, options: &UsageOptions<'_>) -> Result<(), String> {
    let info = uninterrupted(|| fs::metadata(file)).map_err(|_| format!("Cannot read {file}."))?;
    if info.len() > MAX_BYTES as u64 {
        return Err("The file is too large for an ASB usage export.".into());
    }
    // The user names the file, so a pipe is right too: `asb usage import <(zcat usage.json.gz)`.
    let document = runtime_text::read_text(file).ok().and_then(|text| js::parse_lossless(&text).ok());
    let document = document.ok_or("This file is not an ASB usage export.")?;
    let request = RequestOptions { method: "POST", body: Some(document), timeout: MINUTE, ..RequestOptions::default() };
    let reply = request_json(options, "/api/usage/import", request, None).await?;
    let Some(Lossless::Array(machines)) = reply.get("machines") else {
        return Err("Cannot read properties of undefined (reading 'length')".into());
    };
    let mut parts = Vec::with_capacity(machines.len());
    for machine in machines {
        let name = match machine.get("name") {
            Some(Lossless::String(units)) => units.to_string_lossy(),
            _ => String::new(),
        };
        let hours = match machine.get("hours") {
            Some(Lossless::Number(value)) => *value,
            _ => 0.0,
        };
        parts.push(format!("{name} ({})", plural(hours, "hour")));
    }
    (options.print)(&format!(
        "Imported the usage of {}: {}.",
        plural(machines.len() as f64, "machine"),
        parts.join(", "),
    ));
    Ok(())
}

fn lossy_str(value: Option<&Lossless>) -> String {
    match value {
        Some(Lossless::String(units)) => units.to_string_lossy(),
        _ => String::new(),
    }
}

fn number_val(value: Option<&Lossless>) -> f64 {
    match value {
        Some(Lossless::Number(value)) => *value,
        _ => f64::NAN,
    }
}

fn bool_val(value: Option<&Lossless>) -> bool {
    match value {
        Some(Lossless::Bool(value)) => *value,
        Some(Lossless::Number(value)) => *value != 0.0 && !value.is_nan(),
        Some(Lossless::String(units)) => !units.is_empty(),
        Some(Lossless::Array(_) | Lossless::Object(_)) => true,
        Some(Lossless::Null) | None => false,
    }
}

fn print_status(status: &Lossless, now_ms: i64, print: &dyn Fn(&str)) {
    let keep = number_val(status.get("keep"));
    let keeps = if keep == 1.0 {
        "Keeps 1 file.".to_owned()
    } else {
        format!("Keeps the last {} files.", js::number_text(keep))
    };
    let enabled = bool_val(status.get("enabled"));
    let time = lossy_str(status.get("time"));
    let state = if enabled { format!("on, at {time}") } else { "off".to_owned() };
    print(&format!("Daily backup: {state}. {keeps}"));
    let folder = lossy_str(status.get("folder"));
    let path_text = lossy_str(status.get("path"));
    let default_tag = if folder.is_empty() { " (default)" } else { "" };
    print(&format!("Folder: {path_text}{default_tag}"));
    if enabled {
        let next_at = number_val(status.get("nextAtMs"));
        if next_at > now_ms as f64 {
            print(&format!("Next backup: {}.", format_stamp(next_at)));
        } else {
            print("Next backup: in a few minutes.");
        }
    }
    if bool_val(status.get("running")) {
        print("A backup is running.");
    }
    let files = match status.get("files") {
        Some(Lossless::Array(items)) => items.as_slice(),
        _ => &[],
    };
    if files.is_empty() {
        print("Backups: none yet.");
    } else {
        print("Backups:");
        for file in files {
            let name = lossy_str(file.get("name"));
            let modified = number_val(file.get("modifiedAtMs"));
            let bytes = number_val(file.get("bytes"));
            print(&format!("  {name}  {}  {}", format_stamp(modified), format_size(bytes)));
        }
    }
    if let Some(last_error) = status.get("lastError").filter(|value| !matches!(value, Lossless::Null)) {
        let at = number_val(last_error.get("atMs"));
        let message = lossy_str(last_error.get("message"));
        print(&format!("Last backup failed ({}): {message}", format_stamp(at)));
    }
}

fn valid_time(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let hour_ok = matches!((bytes[0], bytes[1]), (b'0' | b'1', b'0'..=b'9') | (b'2', b'0'..=b'3'));
    let min_ok = matches!(bytes[3], b'0'..=b'5') && bytes[4].is_ascii_digit();
    hour_ok && min_ok
}

fn valid_keep(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u32>().is_ok_and(|number| (1..=30).contains(&number))
}

fn parse_backup_options<'a>(rest: &'a [&'a str]) -> Option<BTreeMap<&'a str, &'a str>> {
    let mut options = BTreeMap::new();
    let mut index = 0;
    while index < rest.len() {
        let name = rest[index];
        if !matches!(name, "--time" | "--keep" | "--folder")
            || options.contains_key(name)
            || index + 1 >= rest.len()
            || rest[index + 1].is_empty()
            || rest[index + 1].starts_with("--")
        {
            return None;
        }
        options.insert(name, rest[index + 1]);
        index += 2;
    }
    Some(options)
}

async fn backup_command(
    action: Option<&str>,
    parsed_options: &BTreeMap<&str, &str>,
    options: &UsageOptions<'_>,
) -> Result<(), String> {
    if action == Some("now") {
        let reply = request_json(
            options,
            "/api/usage/backup/now",
            RequestOptions {
                method: "POST",
                body: Some(Lossless::Object(IndexMap::new())),
                timeout: Duration::from_secs(120),
                ..RequestOptions::default()
            },
            Some(NO_BACKUPS),
        )
        .await?;
        // Baseline bug (`scripts/asb-usage.mjs:78-79`): `made == null` prints V8's TypeError text.
        let made = match reply.get("made") {
            Some(Lossless::Null) => return Err("Cannot read properties of null (reading 'machines')".into()),
            None => return Err("Cannot read properties of undefined (reading 'machines')".into()),
            Some(value) => value,
        };
        let machines = number_val(made.get("machines"));
        let hours = number_val(made.get("hours"));
        let saved_path = lossy_str(made.get("path"));
        (options.print)(&format!(
            "Saved the usage of {} ({}) to {saved_path}.",
            plural(machines, "machine"),
            plural(hours, "hour"),
        ));
        return Ok(());
    }
    let mut status = request_json(
        options,
        "/api/usage/backup",
        RequestOptions { timeout: MINUTE, ..RequestOptions::default() },
        Some(NO_BACKUPS),
    )
    .await?;
    if let Some(action_name) = action {
        let mut body = IndexMap::new();
        body.insert("enabled".into(), Lossless::Bool(action_name == "on"));
        let time_value = match parsed_options.get("--time") {
            Some(time) => Lossless::String((*time).into()),
            None => status.get("time").cloned().unwrap_or(Lossless::Null),
        };
        body.insert("time".into(), time_value);
        let keep_value = match parsed_options.get("--keep") {
            Some(keep) => Lossless::Number(keep.parse::<f64>().unwrap_or(f64::NAN)),
            None => status.get("keep").cloned().unwrap_or(Lossless::Null),
        };
        body.insert("keep".into(), keep_value);
        let folder_value = match parsed_options.get("--folder") {
            None => status.get("folder").cloned().unwrap_or(Lossless::Null),
            Some(&"default") => Lossless::String("".into()),
            Some(folder) => {
                let resolved = match options.cwd {
                    Some(cwd) => path::resolve(cwd, &[folder]),
                    None => path::resolve_here(folder).map_err(|error| error.to_string())?,
                };
                Lossless::String(resolved.as_str().into())
            }
        };
        body.insert("folder".into(), folder_value);
        status = request_json(
            options,
            "/api/usage/backup/settings",
            RequestOptions {
                method: "POST",
                body: Some(Lossless::Object(body)),
                timeout: MINUTE,
                ..RequestOptions::default()
            },
            Some(NO_BACKUPS),
        )
        .await?;
    }
    let now_ms = options.now_ms.unwrap_or_else(js::now_ms);
    print_status(&status, now_ms, options.print);
    Ok(())
}

/// `main(args, options)` of `scripts/asb-usage.mjs`.
pub async fn main(args: &[&str], options: &UsageOptions<'_>) -> i32 {
    let command = args.first().copied();
    let result = if command == Some("backup") {
        let action = args.get(1).copied().filter(|word| matches!(*word, "now" | "on" | "off"));
        let words = &args[if action.is_some() { 2 } else { 1 }..];
        let Some(parsed) = parse_backup_options(words) else {
            (options.print_error)(USAGE);
            return 2;
        };
        if !matches!(action, Some("on" | "off")) && !words.is_empty() {
            (options.print_error)(USAGE);
            return 2;
        }
        if let Some(time) = parsed.get("--time")
            && !valid_time(time)
        {
            (options.print_error)("asb usage: Use --time as HH:MM, for example 03:00.");
            return 2;
        }
        if let Some(keep) = parsed.get("--keep")
            && !valid_keep(keep)
        {
            (options.print_error)("asb usage: Use --keep with a number from 1 to 30.");
            return 2;
        }
        backup_command(action, &parsed, options).await
    } else {
        let file = args.get(1).copied().filter(|value| !value.is_empty());
        if !matches!(command, Some("export" | "import")) || file.is_none() || args.len() > 2 {
            (options.print_error)(USAGE);
            return 2;
        }
        let file = file.unwrap_or("");
        if command == Some("export") { export_usage(file, options).await } else { import_usage(file, options).await }
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            (options.print_error)(&format!("asb usage: {message}"));
            1
        }
    }
}
