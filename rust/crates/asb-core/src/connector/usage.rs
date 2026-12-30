//! `<state>/connector-usage.json`: when each label was used, how often, and the last client name. No secret and no path.

use std::io;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::js;
use crate::platform::{Env, Platform};
use crate::platform_paths::state_dir;
use crate::runtime_text;
use crate::safe_file::create_private_dir;
use crate::text::compact_inline_text;

use super::config;
use super::inbox::{has_bad_char, is_safe_integer};
use super::store::write_exclusive;

pub fn usage_path(env: &Env, platform: Platform, home: &str) -> String {
    config::join(platform, &state_dir(env, platform, home), "connector-usage.json")
}

/// The `labels` object. A missing or bad file is a missing statistic, not an error.
pub fn read_usage(file: &Path) -> Map<String, Value> {
    let value = runtime_text::read_text(file).ok().and_then(|raw| js::parse(&raw).ok()).unwrap_or_default();
    value["labels"].as_object().filter(|_| value["schema"] == 1).cloned().unwrap_or_default()
}

/// The saved counts of one label: a missing or bad field is 0, and a client name that is not a string is null.
pub fn usage_of(labels: &Map<String, Value>, label: &str) -> (f64, f64, Option<String>) {
    let saved = labels.get(label).unwrap_or(&Value::Null);
    let count =
        |name: &str| saved[name].as_f64().filter(|value| is_safe_integer(*value) && *value >= 0.0).unwrap_or_default();
    (count("lastRequestAtMs"), count("requestCount"), saved["lastClient"].as_str().map(str::to_owned))
}

/// Removes these labels. Nothing is written when none of them is in the file.
pub fn forget_usage(
    env: &Env,
    platform: Platform,
    home: &str,
    labels_to_drop: &[String],
) -> Result<(), config::ConfigError> {
    let file = usage_path(env, platform, home);
    let mut labels = read_usage(Path::new(&file));
    let saved = labels.len();
    labels.retain(|label, _| !labels_to_drop.contains(label));
    if labels.len() == saved {
        return Ok(());
    }
    write_usage(Path::new(&file), &labels).map_err(|error| config::ConfigError { message: error.to_string() })
}

/// The client name the usage file may hold. Nothing that looks like a URL secret, and no control or format character.
pub fn client_name(value: &str) -> Option<String> {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_-]{43}").expect("a constant pattern"));
    let name = compact_inline_text(value);
    let is_good = !has_bad_char(value) && (1..=64).contains(&name.chars().count()) && !SECRET.is_match(&name);
    is_good.then_some(name)
}

/// One label's pending counts. `client` of `None` keeps the name already in the file.
pub struct UsageUpdate {
    pub count: f64,
    pub at_ms: Option<f64>,
    pub client: Option<String>,
}

/// Adds these counts to the file. The caller leaves out a label that is not paired any more; the write still happens.
pub fn record_use(file: &Path, updates: &[(String, UsageUpdate)]) -> io::Result<()> {
    let mut labels = read_usage(file);
    for (label, update) in updates {
        let (last, count, client) = usage_of(&labels, label);
        let entry = json!({ "lastRequestAtMs": js::number(update.at_ms.unwrap_or(last)),
            "requestCount": js::number(count + update.count), "lastClient": update.client.clone().or(client) });
        labels.insert(label.clone(), entry);
    }
    write_usage(file, &labels)
}

/// Writes `{ schema: 1, labels }` the way the service does. `labels` is the object, already merged.
fn write_usage(file: &Path, labels: &Map<String, Value>) -> io::Result<()> {
    create_private_dir(file.parent().unwrap_or(Path::new(".")))?;
    let text = format!("{}\n", js::stringify_pretty(&json!({ "schema": 1, "labels": labels })));
    write_exclusive(file, text.as_bytes(), true)
}
