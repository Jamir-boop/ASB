//! `connector.json`: schema 2, one entry for each label.

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use crate::connector_accounts::{check_connector_title, valid_connector_app};
use crate::js;
use crate::path::{posix, win32};
use crate::platform::{Env, Platform};
use crate::platform_paths::config_dir;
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

/// An https origin with no path, query, fragment, or user. The text is checked before the parser, which would turn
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
    Some(Url::parse(text).ok()?.origin().ascii_serialization())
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

/// One pairing. `app` and `title` may be absent; `message` is `null` or a boolean.
pub fn valid_entry(value: &Value) -> bool {
    let is = |name: &str, test: &dyn Fn(&str) -> bool| value[name].as_str().is_some_and(test);
    let optional = |name: &str, test: &dyn Fn(&str) -> bool| value.get(name).is_none() || is(name, test);
    is("deviceId", &|text| hex_ok(text, 12))
        && is("token", &token_ok)
        && is("secret", &token_ok)
        && is("fingerprint", &|text| hex_ok(text, 64))
        && optional("app", &valid_connector_app)
        && optional("title", &|title| check_connector_title(title).is_some())
        && value["gatewayPort"].as_f64().is_some_and(valid_port)
        && value["addresses"].as_array().is_some_and(|items| !items.is_empty() && items.iter().all(Value::is_string))
        && matches!(value.get("message"), Some(Value::Null | Value::Bool(_)))
}

/// Schema 2. Each secret and each device belongs to one label. A `publicUrl` must already be an origin; `null` is none.
pub fn valid_config(value: &Value) -> bool {
    let public_url = &value["publicUrl"];
    let Some(entries) = value["connectors"].as_object() else { return false };
    let is_unique = |name: &str| {
        let mut seen = HashSet::new();
        entries.values().all(|entry| seen.insert(entry[name].as_str()))
    };
    value["schema"] == 2
        && value["port"].as_f64().is_some_and(valid_port)
        && (public_url.is_null() || public_url.as_str().is_some_and(|text| https_origin(text).as_deref() == Some(text)))
        && entries.iter().all(|(label, entry)| label_ok(label) && valid_entry(entry))
        && is_unique("secret")
        && is_unique("deviceId")
}

/// A schema 1 file becomes the label `default` and keeps its secret. It never saved the message right, so that stays `null`.
pub fn upgrade_config(value: Value) -> Value {
    if value["schema"] != 1 {
        return value;
    }
    let entry = json!({ "deviceId": value["deviceId"], "token": value["token"], "secret": value["secret"], "message": null,
        "addresses": value["addresses"], "gatewayPort": value["gatewayPort"], "fingerprint": value["fingerprint"] });
    json!({ "schema": 2, "port": value["port"], "connectors": { "default": entry } })
}

/// `None` when there is no file. A file that is there but not valid is an error, so no command writes over the secrets in it.
/// The error names the file and never a part of it.
pub fn read_config(env: &Env, platform: Platform, home: &str) -> Result<Option<Value>, ConfigError> {
    let file = connector_path(env, platform, home);
    let raw = match runtime_text::read_text(&file) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failure(format!("Cannot read {file}: {error}"))),
    };
    let value = js::parse(&raw).map(upgrade_config).unwrap_or_default();
    if !valid_config(&value) {
        return Err(failure(format!("{file} is not a valid connector file. Fix it or remove it.")));
    }
    Ok(Some(value))
}

/// Pretty JSON, owner-only, through `<file>.<pid>.tmp`.
pub fn write_config(file: &str, value: &Value) -> Result<(), ConfigError> {
    let path = Path::new(file);
    let parent = path.parent().unwrap_or(Path::new("."));
    create_private_dir(parent).map_err(|error| failure(error.to_string()))?;
    let text = format!("{}\n", js::stringify_pretty(value));
    write_exclusive(path, text.as_bytes(), true).map_err(|error| failure(error.to_string()))
}

/// The file stays while it holds a label or the public address, and goes when it holds neither.
pub fn save_config(env: &Env, platform: Platform, home: &str, value: &Value) -> Result<(), ConfigError> {
    let file = connector_path(env, platform, home);
    let has_label = value["connectors"].as_object().is_some_and(|entries| !entries.is_empty());
    if has_label || js::truthy(&value["publicUrl"]) {
        write_config(&file, value)
    } else {
        runtime_text::remove_file(&file).map_err(|error| failure(error.to_string()))
    }
}
