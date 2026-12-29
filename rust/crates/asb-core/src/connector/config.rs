//! `connector.json`: schema 2, one entry for each label (`scripts/asb-connector.mjs`).

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;

use crate::connector_accounts::{check_connector_title, valid_connector_app};
use crate::js::{self, Lossless, NoPrimitive, Units};
use crate::node_url::NodeUrl;
use crate::path::{posix, win32};
use crate::platform::{Env, Platform};
use crate::platform_paths::config_dir;
use crate::process::error_code;
use crate::runtime_text;
use crate::safe_file::create_private_dir;

use super::store::write_exclusive;

const LABEL: &str = r"^[a-z0-9-]{1,32}$";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    pub message: String,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

fn failure(message: impl Into<String>) -> ConfigError {
    ConfigError { message: message.into() }
}

pub fn connector_path(env: &Env, platform: Platform, home: &str) -> String {
    join(platform, &config_dir(env, platform, home), "connector.json")
}

pub(crate) fn join(platform: Platform, dir: &str, name: &str) -> String {
    if platform.is_windows() { win32::join(&[dir, name]) } else { posix::join(&[dir, name]) }
}

/// An https origin with no path, query, fragment, or user. The text is checked before `new URL`, which would turn
/// `https://host/..` into `https://host/`.
pub fn https_origin(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let rest = text.get(8..).filter(|_| bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://"))?;
    let (body, slash) = rest.strip_suffix('/').map_or((rest, false), |body| (body, true));
    if body.is_empty() || !slash && rest.contains('/') {
        return None;
    }
    // The class is JS `\s` (no `u` flag): U+FEFF counts, U+0085 does not.
    if body.chars().any(|char| js::is_white_space(char) || matches!(char, '/' | '?' | '#' | '@' | '\\')) {
        return None;
    }
    let parsed = NodeUrl::parse(text, None)?;
    if parsed.url.scheme() != "https" {
        return None;
    }
    let host = parsed.text(parsed.url.host_str()?);
    let origin = match parsed.url.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    };
    Some(parsed.text(&origin))
}

fn label_ok(label: &str) -> bool {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(LABEL).expect("a constant pattern"));
    PATTERN.is_match(label)
}

fn hex_ok(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn token_ok(text: &str) -> bool {
    text.len() == 43 && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(crate) fn valid_port(port: f64) -> bool {
    port.fract() == 0.0 && (1024.0..=65535.0).contains(&port)
}

fn lossy(units: &Units) -> String {
    units.to_string_lossy()
}

fn text_of(value: &Lossless) -> Option<String> {
    match value {
        Lossless::String(units) => Some(lossy(units)),
        _ => None,
    }
}

fn number_of(value: &Lossless) -> Option<f64> {
    match value {
        Lossless::Number(value) => Some(*value),
        _ => None,
    }
}

fn record(value: &Lossless) -> Option<&IndexMap<Units, Lossless>> {
    match value {
        Lossless::Object(map) => Some(map),
        _ => None,
    }
}

pub(crate) fn field<'a>(map: &'a IndexMap<Units, Lossless>, name: &str) -> Option<&'a Lossless> {
    map.get(&Units::from(name))
}

/// `String(value)`: what a pattern of the baseline tests. So a number, or a list with one text, passes as its text does.
pub fn tested_text(value: Option<&Lossless>) -> Result<String, NoPrimitive> {
    value.map_or(Ok("undefined".into()), |value| js::try_string_of(&value.to_value()).map(|text| text.into_owned()))
}

/// One pairing. `app` and `title` may be absent; `message` is `null` or a boolean.
pub fn valid_entry(value: &Lossless) -> Result<bool, NoPrimitive> {
    let Some(map) = record(value) else { return Ok(false) };
    let passes = |name: &str, test: &dyn Fn(&str) -> bool| tested_text(field(map, name)).map(|text| test(&text));
    if !(passes("deviceId", &|text| hex_ok(text, 12))?
        && passes("token", &token_ok)?
        && passes("secret", &token_ok)?
        && passes("fingerprint", &|text| hex_ok(text, 64))?)
    {
        return Ok(false);
    }
    let optional = |name: &str, test: &dyn Fn(&str) -> bool| {
        field(map, name).is_none_or(|value| text_of(value).is_some_and(|text| test(&text)))
    };
    let addresses_ok = match field(map, "addresses") {
        Some(Lossless::Array(items)) if !items.is_empty() => {
            items.iter().all(|item| matches!(item, Lossless::String(_)))
        }
        _ => false,
    };
    Ok(optional("app", &valid_connector_app)
        && optional("title", &|title| check_connector_title(title).is_some())
        && field(map, "gatewayPort").and_then(number_of).is_some_and(valid_port)
        && addresses_ok
        && matches!(field(map, "message"), Some(Lossless::Null | Lossless::Bool(_))))
}

/// Schema 2. Each secret and each device belongs to one label. A `publicUrl` must already be an origin; `null` is none.
pub fn valid_config(value: &Lossless) -> Result<bool, NoPrimitive> {
    let Some(map) = record(value) else { return Ok(false) };
    let public_url_ok = match field(map, "publicUrl") {
        None | Some(Lossless::Null) => true,
        Some(url) => text_of(url).is_some_and(|text| https_origin(&text).as_deref() == Some(text.as_str())),
    };
    let Some(Lossless::Object(entries)) = field(map, "connectors") else { return Ok(false) };
    if field(map, "schema").and_then(number_of) != Some(2.0)
        || !field(map, "port").and_then(number_of).is_some_and(valid_port)
        || !public_url_ok
    {
        return Ok(false);
    }
    for (label, entry) in entries {
        if !label_ok(&lossy(label)) || !valid_entry(entry)? {
            return Ok(false);
        }
    }
    // A `Set`: two lists are never the same value.
    let is_unique = |name: &str| {
        let mut seen = HashSet::new();
        entries.values().filter_map(|entry| entry.get(name)).all(|value| match value {
            Lossless::Array(_) => true,
            value => seen.insert(js::stringify_lossless(value)),
        })
    };
    Ok(is_unique("secret") && is_unique("deviceId"))
}

fn object(entries: Vec<(&str, Lossless)>) -> Lossless {
    Lossless::Object(entries.into_iter().map(|(key, value)| (Units::from(key), value)).collect())
}

/// A schema 1 file becomes the label `default` and keeps its secret. It never saved the message right, so that stays `null`.
pub fn upgrade_config(value: Lossless) -> Lossless {
    let Some(map) = record(&value) else { return value };
    if field(map, "schema").and_then(number_of) != Some(1.0) {
        return value;
    }
    let take = |name: &str| field(map, name).cloned().unwrap_or(Lossless::Null);
    let entry = object(vec![
        ("deviceId", take("deviceId")),
        ("token", take("token")),
        ("secret", take("secret")),
        ("message", Lossless::Null),
        ("addresses", take("addresses")),
        ("gatewayPort", take("gatewayPort")),
        ("fingerprint", take("fingerprint")),
    ]);
    object(vec![
        ("schema", Lossless::Number(2.0)),
        ("port", take("port")),
        ("connectors", object(vec![("default", entry)])),
    ])
}

/// `None` when there is no file. A file that is there but not valid is an error, so no command writes over the secrets in it.
/// The error names the file and never a part of it.
pub fn read_config(env: &Env, platform: Platform, home: &str) -> Result<Option<Lossless>, ConfigError> {
    let file = connector_path(env, platform, home);
    let raw = match runtime_text::read_text(&file) {
        Ok(raw) => raw,
        Err(error) if error_code(&error) == "ENOENT" => return Ok(None),
        Err(error) => return Err(failure(format!("Cannot read {file}: {error}"))),
    };
    let value = js::parse_lossless(&raw).map(upgrade_config).unwrap_or(Lossless::Null);
    if !valid_config(&value).map_err(|error| failure(error.to_string()))? {
        return Err(failure(format!("{file} is not a valid connector file. Fix it or remove it.")));
    }
    Ok(Some(value))
}

/// Pretty JSON, owner-only, through `<file>.<pid>.tmp`.
pub fn write_config(file: &str, value: &Lossless) -> Result<(), ConfigError> {
    let path = Path::new(file);
    let parent = path.parent().unwrap_or(Path::new("."));
    create_private_dir(parent).map_err(|error| failure(error.to_string()))?;
    let text = format!("{}\n", js::stringify_pretty_lossless(value));
    write_exclusive(path, text.as_bytes(), true).map_err(|error| failure(error.to_string()))
}

/// The file stays while it holds a label or the public address, and goes when it holds neither.
pub fn save_config(env: &Env, platform: Platform, home: &str, value: &Lossless) -> Result<(), ConfigError> {
    let file = connector_path(env, platform, home);
    let map = record(value);
    let connectors = map.and_then(|map| field(map, "connectors")).and_then(record);
    let has_label = connectors.is_some_and(|entries| !entries.is_empty());
    // `value.publicUrl`: a missing key, null, false, 0, and "" are not enough to keep the file.
    let has_url = map.and_then(|map| field(map, "publicUrl")).is_some_and(|url| match url {
        Lossless::Null | Lossless::Bool(false) => false,
        Lossless::String(units) => !units.is_empty(),
        Lossless::Number(number) => *number != 0.0 && !number.is_nan(),
        Lossless::Bool(true) | Lossless::Array(_) | Lossless::Object(_) => true,
    });
    if has_label || has_url {
        write_config(&file, value)
    } else {
        runtime_text::remove_file(&file).map_err(|error| failure(error.to_string()))
    }
}
