//! `asb agent sources`: reads and changes the app sources of the running engine, and checks that the engine and its boards took a change.

use std::fs::OpenOptions;
use std::io::{self, Read as _};
use std::time::Duration;

use asb_core::js::{self, Units};
use asb_core::path;
use asb_core::sources::store_identity;
use asb_engine::instance::RequestOptions;
use serde_json::{Value, json};

use super::Failure;
use super::engine::{Engine, copy, is_revision, is_same, ui_evidence};
use crate::hook::read_input;

const FIELDS: &[&str] = &[
    "id",
    "provider",
    "label",
    "dataDir",
    "launcher",
    "enabled",
    "projectsDir",
    "remoteClaude",
    "color",
    "showMarker",
];
/// The fields that a user can change.
const EDITABLE: &[&str] = FIELDS.split_at(1).1;
const CLAUDE: &str = "claude-desktop-code";
const MAX_INPUT: usize = 64 * 1024;
/// The time for the engine and its boards to take a change.
const VERIFY_MS: i64 = 2_500;

pub(super) enum SourceCommand<'a> {
    List,
    Get(&'a str),
    Remove(&'a str),
    Add { file: &'a str },
    Update { id: &'a str, file: &'a str },
}

impl SourceCommand<'_> {
    fn name(&self) -> &'static str {
        match self {
            Self::List => "sources.list",
            Self::Get(_) => "sources.get",
            Self::Remove(_) => "sources.remove",
            Self::Add { .. } => "sources.add",
            Self::Update { .. } => "sources.update",
        }
    }

    /// The fields from the JSON file of the user, or from stdin.
    pub fn read_input(&self) -> Result<Option<Value>, Failure> {
        let (Self::Add { file } | Self::Update { file, .. }) = self else { return Ok(None) };
        let invalid = |message: &str| Failure::new("invalid_input", message);
        let text = if *file == "-" { read_input(MAX_INPUT).map_err(unreadable) } else { read_file(file) };
        let text = text.map_err(invalid)?;
        let text = text.ok_or_else(|| invalid("The source JSON must be at most 64 KiB."))?;
        let value = js::parse(&text);
        let value = value.map_err(|_| invalid("The source file must contain one JSON object."))?;
        match &value {
            Value::Object(fields)
                if !fields.is_empty() && fields.keys().all(|key| EDITABLE.contains(&key.as_str())) =>
            {
                Ok(Some(value))
            }
            _ => Err(invalid(&format!("Use only these editable source fields: {}.", EDITABLE.join(", ")))),
        }
    }
}

fn unreadable(_: io::Error) -> &'static str {
    "Cannot read the source JSON file."
}

/// `None` for a file that is too large. The error is the text for the user.
fn read_file(file: &str) -> Result<Option<String>, &'static str> {
    let mut options = OpenOptions::new();
    options.read(true);
    // No wait for the other end of a named pipe.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, rustix::fs::OFlags::NONBLOCK.bits().cast_signed());
    // FILE_FLAG_BACKUP_SEMANTICS: Node.js also opens a folder.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0200_0000);
    let handle = options.open(file).map_err(unreadable)?;
    if !handle.metadata().map_err(unreadable)?.is_file() {
        return Err("The source JSON path must be a regular file.");
    }
    let mut bytes = Vec::new();
    handle.take(MAX_INPUT as u64 + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    Ok((bytes.len() <= MAX_INPUT).then(|| String::from_utf8_lossy(&bytes).into_owned()))
}

/// The source with this ID, else the one with this name.
fn find_source<'a>(sources: &'a [Value], selector: &str) -> Result<Option<&'a Value>, Failure> {
    let with = |key: &'static str| sources.iter().filter(move |source| source[key] == selector);
    if let Some(source) = with("id").next() {
        return Ok(Some(source));
    }
    if with("name").count() > 1 {
        let message = format!("More than one app source uses the name {selector}. Use its id.");
        return Err(Failure::new("source_ambiguous", &message));
    }
    Ok(with("name").next())
}

fn is_equal_field(key: &str, left: Option<&Value>, right: Option<&Value>) -> bool {
    let (Some(Value::String(old)), Some(Value::String(new))) = (left, right) else {
        return is_same(left, right);
    };
    let resolved = |folder: &str| path::resolve_here(folder).unwrap_or_else(|_| folder.to_owned());
    match key {
        "color" => old.to_lowercase() == new.to_lowercase(),
        "label" => js::trim(old) == js::trim(new),
        "dataDir" | "projectsDir" | "launcher" if !old.is_empty() && !new.is_empty() => {
            path::is_absolute(old) && path::is_absolute(new) && resolved(old) == resolved(new)
        }
        _ => old == new,
    }
}

/// The source already has each field of the input. An input for the same store can name its folder in another way.
fn has_fields(source: &Value, input: &Value, is_same_store: bool) -> bool {
    input.as_object().is_some_and(|fields| {
        fields
            .iter()
            .all(|(key, value)| is_same_store && key == "dataDir" || is_equal_field(key, source.get(key), Some(value)))
    })
}

fn identity_of(source: &Value) -> io::Result<Option<Units>> {
    let (Some(provider), Some(folder)) = (source["provider"].as_str(), source["dataDir"].as_str()) else {
        return Ok(None);
    };
    store_identity(provider, &folder.into()).map(Some)
}

/// The registered source of the store that the input names.
fn source_of_store<'a>(sources: &'a [Value], input: &Value) -> Result<Option<&'a Value>, Failure> {
    if !input["provider"].is_string() || !input["dataDir"].as_str().is_some_and(path::is_absolute) {
        return Err(Failure::new("invalid_input", "A new source needs a provider and an absolute dataDir."));
    }
    let identity = identity_of(input)?;
    for source in sources {
        if identity_of(source)? == identity {
            return Ok(Some(source));
        }
    }
    Ok(None)
}

/// `{ ...left, ...right }`
fn merged(mut left: Value, right: &Value) -> Value {
    if let (Value::Object(fields), Value::Object(more)) = (&mut left, right) {
        fields.extend(more.iter().map(|(key, value)| (key.clone(), value.clone())));
    }
    left
}

/// The editable fields of a source with the ones of the input.
fn updated(source: &Value, input: &Value) -> Value {
    let mut next = merged(copy(source, FIELDS), input);
    if next["provider"] != CLAUDE
        && let Some(fields) = next.as_object_mut()
    {
        for key in ["projectsDir", "remoteClaude"] {
            if input.get(key).is_none() {
                fields.shift_remove(key);
            }
        }
    }
    next
}

pub(super) async fn run(
    engine: &Engine<'_>,
    command: SourceCommand<'_>,
    input: Option<Value>,
) -> Result<Value, Failure> {
    let (report, sources) = engine.sources().await?;
    let input = input.unwrap_or_default();
    let not_found = || Failure::new("source_not_found", "This app source is not registered.");
    let (current, change) = match command {
        SourceCommand::List => return Ok(merged(json!({ "ok": true, "command": command.name() }), &report)),
        SourceCommand::Get(selector) => {
            let source = find_source(&sources, selector)?.ok_or_else(not_found)?;
            return Ok(
                json!({ "ok": true, "command": command.name(), "revision": report["revision"], "source": source }),
            );
        }
        SourceCommand::Remove(selector) => {
            let current = find_source(&sources, selector)?;
            (current, current.map(|_| None))
        }
        SourceCommand::Add { .. } => match source_of_store(&sources, &input)? {
            Some(source) if has_fields(source, &input, true) => (Some(source), None),
            Some(source) => {
                let id = source["id"].as_str().unwrap_or_default();
                let message =
                    format!("This session store is registered as {id}. Use sources update {id} --file <json-file>.");
                return Err(Failure::new("source_exists", &message));
            }
            None => (None, Some(Some(merged(json!({ "enabled": true }), &input)))),
        },
        SourceCommand::Update { id, .. } => {
            let current = find_source(&sources, id)?.ok_or_else(not_found)?;
            (Some(current), (!has_fields(current, &input, false)).then(|| Some(updated(current, &input))))
        }
    };
    save(engine, command.name(), &report, &sources, current.cloned(), change).await
}

/// Writes a change, and checks the result. `change` is `None` for no change, `Some(None)` for a removal of `source`, and else the new settings.
async fn save(
    engine: &Engine<'_>,
    command: &str,
    report: &Value,
    sources: &[Value],
    mut source: Option<Value>,
    change: Option<Option<Value>>,
) -> Result<Value, Failure> {
    let is_changed = change.is_some();
    let acknowledged_after_ms = if is_changed { js::now_ms() as f64 } else { 0.0 };
    let mut target = report["revision"].clone();
    if let Some(next) = change {
        let revision = report["revision"].as_str().unwrap_or_default();
        let (route, body) = match &next {
            Some(next) => ("/api/sources".to_owned(), json!({ "source": next })),
            None => {
                let id = source.as_ref().and_then(|source| source["id"].as_str()).unwrap_or_default();
                (format!("/api/sources/{id}/remove"), json!({}))
            }
        };
        let options = RequestOptions {
            method: "POST",
            body: Some(body.into()),
            headers: vec![("If-Match", format!("\"{revision}\""))],
            timeout: Duration::from_secs(15),
            ..RequestOptions::default()
        };
        let saved = engine.api(&route, options).await?;
        let invalid = |message: &str| Err(Failure::new("invalid_response", message));
        if !is_revision(&saved["revision"]) {
            return invalid("ASB saved the request but did not return a source revision.");
        }
        if !is_revision(&saved["savedRevision"]) {
            return invalid("ASB saved the request but did not return its write revision.");
        }
        target = saved["savedRevision"].clone();
        if let (Some(next), Some(items)) = (next, saved["sources"].as_array()) {
            source = saved_source(&next, items, sources).cloned();
        }
    }
    let verification = verify(engine, &target, acknowledged_after_ms).await;
    let is_ok = ["saved", "backend"].iter().all(|part| verification[part]["status"] == "verified");
    let mut result = json!({ "ok": is_ok, "command": command, "changed": is_changed, "revision": target });
    if let Some(source) = source.filter(js::truthy) {
        result["source"] = source;
    }
    result["verification"] = verification;
    Ok(result)
}

/// The saved source in the reply: the one with the same ID, or for a new one the first with an ID that was not there before.
fn saved_source<'a>(next: &Value, items: &'a [Value], old_sources: &[Value]) -> Option<&'a Value> {
    let id = next.get("id").filter(|id| js::truthy(id));
    items.iter().find(|item| match id {
        Some(_) => is_same(item.get("id"), id),
        None => !old_sources.iter().any(|old| is_same(old.get("id"), item.get("id"))),
    })
}

/// `{ saved, backend, ui, error }`: what the engine and its boards have now. An error stays in the result.
async fn verify(engine: &Engine<'_>, target: &Value, acknowledged_after_ms: f64) -> Value {
    let mut result = json!({
        "saved": { "status": "unverified", "revision": target },
        "backend": { "status": "unverified" },
        "ui": { "status": "unverified", "clients": [] }
    });
    if let Err(failure) = check(engine, target, acknowledged_after_ms, &mut result).await {
        result["error"] = failure.into_json("verification_failed");
    }
    result
}

async fn check(
    engine: &Engine<'_>,
    target: &Value,
    acknowledged_after_ms: f64,
    result: &mut Value,
) -> Result<(), Failure> {
    let (report, _) = engine.sources().await?;
    let revision = &report["revision"];
    let status = if revision == target { "verified" } else { "changed-after-write" };
    result["saved"] = json!({ "status": status, "revision": revision });
    let end_ms = js::now_ms() + VERIFY_MS;
    let wait = |most_ms: i64| Duration::from_millis((end_ms - js::now_ms()).clamp(1, most_ms).unsigned_abs());
    loop {
        let instance = engine.status(wait(2_000)).await?;
        let revision = &instance["backendRevision"];
        let status = if revision == target { "verified" } else { "pending" };
        result["backend"] = json!({ "status": status, "sourcesRevision": revision });
        result["ui"] = ui_evidence(&instance, Some(target), acknowledged_after_ms);
        let is_pending = result["ui"]["status"] == "pending";
        if !is_pending || js::now_ms() >= end_ms {
            return Ok(());
        }
        tokio::time::sleep(wait(100)).await;
        if js::now_ms() >= end_ms {
            return Ok(());
        }
    }
}
