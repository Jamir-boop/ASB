//! The texts of Preferences > Phone and Preferences > AI accounts, and the QR code of both pairing pages.

use std::borrow::Cow;
use std::collections::BTreeSet;
#[cfg(unix)]
use std::ffi::CString;
use std::path::MAIN_SEPARATOR;
use std::sync::LazyLock;

use asb_core::platform;
use qrcode::{Color, EcLevel, QrCode};
use regex::Regex;
use serde_json::Value;

use super::cards::times::age_text;
use super::py;
use super::row::{Row, RowRead};

pub const PHONE_KINDS: [(&str, &str); 3] =
    [("lan", "Home network"), ("zerotier", "ZeroTier"), ("tailscale", "Tailscale")];
pub const PHONE_OVERLAY_NOTE: &str =
    "Install and join ZeroTier or Tailscale on this PC and the phone to use ASB away from home.";
pub const PHONE_FILES_SUBTITLE: &str = "Files sent from the phone are kept on this PC for 7 days, then deleted.";
const DEFAULT_PORT: i64 = 4630;

/// The value of a key in one of the fixed tables of the board.
pub fn table_text(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(name, _)| *name == key).map(|(_, text)| *text)
}

/// The objects of a list of the engine.
pub(super) fn objects(items: &[Value]) -> impl Iterator<Item = &Row> {
    items.iter().filter_map(Value::as_object)
}

/// The objects of a list below a key; a missing list is empty.
pub(super) fn list<'a>(row: &'a Row, key: &str) -> &'a [Value] {
    row.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `f"{row[key]}"`; a missing key is empty.
pub(super) fn shown<'a>(row: &'a Row, key: &str) -> Cow<'a, str> {
    row.get(key).map_or("".into(), py::str_of)
}

/// The name of an address kind; an unknown kind as it is.
pub(super) fn kind_name(item: &Row) -> Cow<'_, str> {
    table_text(&PHONE_KINDS, item.text("kind")).map_or_else(|| shown(item, "kind"), Cow::from)
}

pub fn group_fingerprint(value: &str) -> String {
    let mut result = String::with_capacity(value.len() * 5 / 4);
    for (index, char) in value.chars().enumerate() {
        if index > 0 && index % 4 == 0 {
            result.push(' ');
        }
        result.push(char);
    }
    result
}

pub fn connector_address(data: &Row) -> String {
    if !data.truthy("publicUrl") {
        return "Not set".into();
    }
    let source =
        if data.truthy("publicUrlSource") { format!(" ({})", shown(data, "publicUrlSource")) } else { String::new() };
    shown(data, "publicUrl").into_owned() + &source
}

pub fn connector_subtitle(account: &Row, now_ms: f64) -> String {
    let mut text = format!("Label {} · ", account.text("label"));
    let has_client = account.truthy("lastClient");
    let client = shown(account, "lastClient");
    if account.truthy("deviceMissing") {
        text += "Its device was removed. Remove this account or pair it again.";
    } else if !account.truthy("lastRequestAtMs") {
        text += "Waiting for the first request from ";
        text += account.text("title");
    } else {
        let age = age_text(account.millis("lastRequestAtMs"), now_ms);
        text += &format!("Last request {age} · {} requests", shown(account, "requestCount"));
        if has_client {
            text += &format!(" · {client}");
        }
    }
    if account.truthy("clientMismatch") && has_client {
        text += &format!(
            "\nRequests come from {client}, which is not {}. This account may use the URL of another account.",
            shown(account, "appName")
        );
    }
    text
}

/// The devices without the ones of connector accounts, which the engine names like this (`CONNECTOR_DEVICE` of the phone gateway). They are
/// not phones.
pub fn paired_phones(devices: &[Value]) -> Vec<&Row> {
    static CONNECTOR_DEVICE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\AClaude connector( \([a-z0-9-]{1,32}\))?\z").expect("a valid pattern"));
    objects(devices).filter(|device| !CONNECTOR_DEVICE.is_match(device.text("name"))).collect()
}

pub fn phone_files_size(num_bytes: f64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if num_bytes < 1024.0 {
        format!("{num_bytes} B")
    } else if num_bytes < MB {
        format!("{} KB", py::round_half_even(num_bytes / 1024.0))
    } else {
        format!("{:.1} MB", num_bytes / MB)
    }
}

/// The count and size of the phone files. Empty for a reply without them: then the engine does not support phone files.
pub fn phone_files_text(summary: &Value) -> String {
    let number = |key| summary.get(key).filter(|value| py::is_int(value)).and_then(Value::as_f64);
    match (number("count"), number("bytes")) {
        (Some(count), Some(size)) if count >= 0.0 && size >= 0.0 => {
            if count == 0.0 {
                return format!("No files ({})", phone_files_size(0.0));
            }
            let noun = if count == 1.0 { "file" } else { "files" };
            format!("{} {noun} ({})", py::str_of(&summary["count"]), phone_files_size(size))
        }
        _ => String::new(),
    }
}

pub fn phone_status_text(status: &Row) -> String {
    let error = status.text("error");
    if status.truthy("running") {
        let port = status.get("port").map_or_else(|| DEFAULT_PORT.to_string().into(), py::str_of);
        let addresses: Vec<String> = objects(list(status, "listening"))
            .map(|item| format!("https://{}:{port} ({})", shown(item, "address"), kind_name(item)))
            .collect();
        let running = format!("Running at {}", addresses.join(", "));
        return if error.is_empty() { running } else { format!("{running}\n{error}") };
    }
    if !error.is_empty() {
        error.into()
    } else if !status.truthy("enabled") {
        "Phone access is off.".into()
    } else {
        "Phone access is not running. Apply the settings to try again.".into()
    }
}

pub const CLAUDE_HOOK_STATES: [&str; 6] =
    ["installed", "installed (questions only)", "not installed", "other launcher", "invalid settings", "not found"];

/// `os.path.expanduser("~")` for the lines of the hooks. Python reads the variable in the encoding of the locale, and the engine gives UTF-8. A home
/// that is no text in this encoding has another text there than each folder of the engine: here it is a NUL, which no folder has.
#[cfg(unix)]
pub fn home_folder() -> String {
    use std::os::unix::ffi::OsStrExt;
    let home = std::env::var_os("HOME").or_else(|| platform::home_dir().ok().map(Into::into));
    let home = home.unwrap_or_else(|| "~".into());
    let home = CString::new(home.as_bytes())
        .ok()
        .and_then(|home| py::locale::locale_text(&home))
        .unwrap_or_else(|| "\0".into());
    let home = home.trim_end_matches('/');
    if home.is_empty() { "/".into() } else { home.into() }
}

#[cfg(not(unix))]
pub fn home_folder() -> String {
    platform::home_dir().unwrap_or_else(|_| "~".into())
}

fn hook_folder_form(folder: &str, home: &str) -> String {
    match folder.strip_prefix(home) {
        Some(rest) if rest.is_empty() || rest.starts_with(MAIN_SEPARATOR) => format!("~{rest}"),
        _ => folder.into(),
    }
}

/// The hook items of `/api/phone` that have a folder: the folder with `~`, and the state.
fn hook_items<'a>(items: Option<&'a Value>, home: &str) -> impl Iterator<Item = (String, &'a str)> {
    objects(items.and_then(Value::as_array).map_or(&[], Vec::as_slice)).filter_map(move |item| {
        let folder = item.get("dir")?.as_str()?;
        Some((hook_folder_form(folder, home), item.text("state")))
    })
}

/// One line for each Claude profile from the `claudeHook` field of `/api/phone`.
pub fn claude_hook_text(items: Option<&Value>, home: &str) -> String {
    let lines: Vec<String> = hook_items(items, home)
        .filter(|(_, state)| CLAUDE_HOOK_STATES.contains(state))
        .map(|(folder, state)| {
            let state = match state {
                "installed (questions only)" => {
                    "questions only (run asb agent claude-hook install for approvals)".into()
                }
                "not installed" | "other launcher" => format!("{state} (run asb agent claude-hook install)"),
                _ => state.to_owned(),
            };
            format!("Claude Code hook ({folder}): {state}")
        })
        .collect();
    lines.join("\n")
}

/// One line for each Codex home from the `codexHook` field of `/api/phone`.
pub fn codex_hook_text(items: Option<&Value>, home: &str) -> String {
    const CAPTIONS: [(&str, &str); 5] = [
        ("installed", "phone first (with Approve requests from phones on)"),
        ("not installed", "not installed (run asb agent codex-hook install)"),
        ("other launcher", "other launcher"),
        ("invalid settings", "invalid settings"),
        ("not found", "not found"),
    ];
    let lines: Vec<String> = hook_items(items, home)
        .filter_map(|(folder, state)| Some(format!("Codex hook ({folder}): {}", table_text(&CAPTIONS, state)?)))
        .collect();
    lines.join("\n")
}

/// A row of the address list in Preferences > Phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressRow {
    pub address: String,
    pub title: &'static str,
    pub subtitle: String,
}

pub fn phone_address_rows(addresses: &[Value], selected: &[String]) -> Vec<AddressRow> {
    let mut rows: Vec<AddressRow> = objects(addresses)
        .filter_map(|item| {
            let title = table_text(&PHONE_KINDS, item.text("kind"))?;
            let address = item.text("address").to_owned();
            let away = if item.text("kind") == "lan" { "" } else { " · Works away from home" };
            Some(AddressRow { subtitle: format!("{address}{away}"), address, title })
        })
        .collect();
    // A saved address that is absent now (ZeroTier is off) stays, so Apply does not drop it.
    let absent: Vec<AddressRow> = selected
        .iter()
        .filter(|address| !rows.iter().any(|row| row.address == **address))
        .map(|address| AddressRow {
            address: address.clone(),
            title: "Not on this PC now",
            subtitle: format!("{address} · ASB listens on it when it appears"),
        })
        .collect();
    rows.extend(absent);
    rows
}

/// The values of the form in Preferences > Phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneForm {
    pub enabled: bool,
    pub port: i64,
    /// The checked addresses.
    pub addresses: Vec<String>,
    pub send_text: bool,
    pub answer: bool,
    pub approve: bool,
    pub message: bool,
}

impl PhoneForm {
    fn of_status(status: &Row) -> Self {
        Self {
            enabled: status.truthy("enabled"),
            port: status.millis("port").map_or(DEFAULT_PORT, |port| port as i64),
            addresses: list(status, "bindAddresses").iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            send_text: status.truthy("sendText"),
            answer: status.truthy("answer"),
            approve: status.truthy("approve"),
            message: status.truthy("message"),
        }
    }

    /// The order of the addresses and doubles do not count.
    fn is_same(&self, other: &Self) -> bool {
        let addresses = |form: &Self| form.addresses.iter().cloned().collect::<BTreeSet<_>>();
        addresses(self) == addresses(other)
            && Self { addresses: Vec::new(), ..self.clone() } == Self { addresses: Vec::new(), ..other.clone() }
    }
}

/// The values to show after a status read. A form that differs from the last loaded values has unsaved edits, so it stays; otherwise the
/// form follows the server.
pub fn phone_form_values(loaded: Option<&PhoneForm>, form: Option<&PhoneForm>, status: &Row) -> PhoneForm {
    match (loaded, form) {
        (Some(loaded), Some(form)) if !form.is_same(loaded) => form.clone(),
        _ => PhoneForm::of_status(status),
    }
}

pub fn phone_address_note(addresses: &[Value]) -> String {
    if addresses.is_empty() {
        return format!("No private network address on this PC. {PHONE_OVERLAY_NOTE}");
    }
    let has_overlay = objects(addresses).any(|item| matches!(item.text("kind"), "zerotier" | "tailscale"));
    if has_overlay { String::new() } else { PHONE_OVERLAY_NOTE.into() }
}

/// The light modules around a QR code.
const QR_BORDER: usize = 4;

/// The QR code of a pairing link, with its border; `true` is a dark module. `None` for a text that is too long.
pub fn qr_matrix(uri: &str) -> Option<Vec<Vec<bool>>> {
    let code = QrCode::with_error_correction_level(uri, EcLevel::M).ok()?;
    let size = code.width() + 2 * QR_BORDER;
    let mut matrix = vec![vec![false; size]; size];
    for (line, colors) in matrix[QR_BORDER..].iter_mut().zip(code.to_colors().chunks(code.width())) {
        for (module, color) in line[QR_BORDER..].iter_mut().zip(colors) {
            *module = *color == Color::Dark;
        }
    }
    Some(matrix)
}
