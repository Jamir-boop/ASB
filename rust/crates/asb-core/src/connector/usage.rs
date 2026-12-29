//! `<state>/connector-usage.json`: when each label was used, how often, and the last client name. No secret and no path.

use std::io;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;

use crate::js::{self, Lossless, Units};
use crate::platform::{Env, Platform};
use crate::platform_paths::state_dir;
use crate::runtime_text;
use crate::safe_file::create_private_dir;

use super::config::{self, field};
use super::inbox::{code_points, collapse, is_safe_integer};
use super::store::write_exclusive;

pub fn usage_path(env: &Env, platform: Platform, home: &str) -> String {
    config::join(platform, &state_dir(env, platform, home), "connector-usage.json")
}

fn as_object(value: &Lossless) -> Option<&IndexMap<Units, Lossless>> {
    match value {
        Lossless::Object(map) => Some(map),
        _ => None,
    }
}

fn as_number(value: &Lossless) -> Option<f64> {
    match value {
        Lossless::Number(value) => Some(*value),
        _ => None,
    }
}

/// The `labels` object. A missing or bad file is a missing statistic, not an error.
pub fn read_usage(file: &Path) -> Lossless {
    let Ok(raw) = runtime_text::read_text(file) else { return Lossless::Object(IndexMap::new()) };
    let Ok(value) = js::parse_lossless(&raw) else { return Lossless::Object(IndexMap::new()) };
    let Some(map) = as_object(&value) else { return Lossless::Object(IndexMap::new()) };
    if as_number(field(map, "schema").unwrap_or(&Lossless::Null)) != Some(1.0) {
        return Lossless::Object(IndexMap::new());
    }
    match field(map, "labels") {
        Some(Lossless::Object(labels)) => Lossless::Object(labels.clone()),
        _ => Lossless::Object(IndexMap::new()),
    }
}

fn count(value: Option<&Lossless>) -> f64 {
    value.and_then(as_number).filter(|value| is_safe_integer(*value) && *value >= 0.0).unwrap_or(0.0)
}

/// The saved counts of one label: a missing or bad field is 0, and a client name that is not a string is null.
pub fn usage_of(labels: &Lossless, label: &str) -> (f64, f64, Option<Units>) {
    let saved = as_object(labels).and_then(|map| field(map, label)).and_then(as_object);
    let last = count(saved.and_then(|map| field(map, "lastRequestAtMs")));
    let requests = count(saved.and_then(|map| field(map, "requestCount")));
    let client = saved.and_then(|map| field(map, "lastClient")).and_then(|value| match value {
        Lossless::String(units) => Some(units.clone()),
        _ => None,
    });
    (last, requests, client)
}

/// Removes these labels. Nothing is written when none of them is in the file.
pub fn forget_usage(
    env: &Env,
    platform: Platform,
    home: &str,
    labels_to_drop: &[String],
) -> Result<(), config::ConfigError> {
    let file = usage_path(env, platform, home);
    let mut labels = match read_usage(Path::new(&file)) {
        Lossless::Object(map) => map,
        _ => IndexMap::new(),
    };
    if !labels_to_drop.iter().any(|label| labels.contains_key(&Units::from(label.as_str()))) {
        return Ok(());
    }
    for label in labels_to_drop {
        labels.shift_remove(&Units::from(label.as_str()));
    }
    write_usage(Path::new(&file), &Lossless::Object(labels))
        .map_err(|error| config::ConfigError { message: error.to_string() })
}

/// The client name the usage file may hold. Nothing that looks like a URL secret, and no control or format character.
pub fn client_name(value: &Units) -> Option<Units> {
    static BAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\u{2028}\u{2029}]").expect("a constant pattern"));
    static SECRET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_-]{43}").expect("a constant pattern"));
    if BAD.is_match(&value.to_string_lossy()) {
        return None;
    }
    let name = Units::from(collapse(value.as_slice())).trim();
    ((1..=64).contains(&code_points(name.as_slice())) && !SECRET.is_match(&name.to_string_lossy())).then_some(name)
}

/// One label's pending counts. `client` of `None` keeps the name already in the file.
pub struct UsageUpdate {
    pub count: f64,
    pub at_ms: Option<f64>,
    pub client: Option<Units>,
}

/// Adds these counts to the file. The caller leaves out a label that is not paired any more; the write still happens.
pub fn record_use(file: &Path, updates: &[(String, UsageUpdate)]) -> io::Result<()> {
    let mut labels = read_usage(file);
    for (label, update) in updates {
        let (last, count, client) = usage_of(&labels, label);
        let name = update.client.clone().or(client).map_or(Lossless::Null, Lossless::String);
        let entry = [
            ("lastRequestAtMs", Lossless::Number(update.at_ms.unwrap_or(last))),
            ("requestCount", Lossless::Number(count + update.count)),
            ("lastClient", name),
        ];
        if let Lossless::Object(labels) = &mut labels {
            let entry = entry.into_iter().map(|(key, value)| (Units::from(key), value)).collect();
            labels.insert(Units::from(label.as_str()), Lossless::Object(entry));
        }
    }
    write_usage(file, &labels)
}

/// Writes `{ schema: 1, labels }` the way the service does. `labels` is the object, already merged.
pub fn write_usage(file: &Path, labels: &Lossless) -> io::Result<()> {
    let value = Lossless::Object(
        [("schema", Lossless::Number(1.0)), ("labels", labels.clone())]
            .into_iter()
            .map(|(key, value)| (Units::from(key), value))
            .collect(),
    );
    create_private_dir(file.parent().unwrap_or(Path::new(".")))?;
    let text = format!("{}\n", js::stringify_pretty_lossless(&value));
    write_exclusive(file, text.as_bytes(), true)
}
